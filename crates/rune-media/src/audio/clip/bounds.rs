//! Sample-accurate frame bounds ([`AudioLoopBounds`]) and zero-allocation gapless looping render
//! cursor ([`PlaybackCursor`]).

use super::gain::GainEnvelope;
use super::{AudioClip, AudioClipError};
use crate::audio::AudioRenderInfo;
use std::ops::Range;
use std::time::Duration;

/// Minimum supported playback speed multiplier (matching [`Player::set_rate`](crate::Player::set_rate)).
pub(super) const MIN_RATE: f32 = 0.01;
/// Maximum supported playback speed multiplier (matching [`Player::set_rate`](crate::Player::set_rate)).
pub(super) const MAX_RATE: f32 = 64.0;

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

/// Converts any finite playback speed in `MIN_RATE..=MAX_RATE` to an exact reduced integer
/// rational `(num, den)`. Every IEEE-754 `f32` in `0.01..=64.0` has binary exponent `>= -7`,
/// so `rate * 2^30` is an exact integer (<= 37 bits).
fn rate_to_rational(rate: f32) -> (u64, u64) {
    let clamped = rate.clamp(MIN_RATE, MAX_RATE);
    let scaled = (f64::from(clamped) * ((1u64 << 30) as f64)).round() as u64;
    let shift = scaled.trailing_zeros().min(30);
    ((scaled >> shift).max(1), 1u64 << (30 - shift))
}

/// Computes the exact reduced rational `(step_num, step_den)` source frames per output frame for
/// `(clip_rate / out_sample_rate) * rate` with zero rounding error (e.g. `44_100 / 48_000` at
/// `1.0x` reduces cleanly to `147 / 160`).
fn compute_step_rational(clip_rate: u32, out_sample_rate: u32, rate: f32) -> (u64, u64) {
    let out_rate = u64::from(out_sample_rate.max(1));
    let (r_num, r_den) = rate_to_rational(rate);
    let num = u64::from(clip_rate) * r_num;
    let den = out_rate * r_den;
    let g = gcd_u64(num, den);
    ((num / g).max(1), (den / g).max(1))
}

/// Frame-accurate playable window and optional loop sub-range for an [`AudioClip`], measured in
/// **decoded PCM frames** (`Range<u64>`).
///
/// - When [`playable_range`](Self::playable_range) is `None`, the full decoded clip
///   `0..total_frames` is playable. Set it to manually crop leading/trailing encoder margins or
///   address a slice of a longer clip without copying PCM.
/// - When [`loop_range`](Self::loop_range) is `None`, looping wraps across the full active
///   playable window (`playable.start..playable.end`).
/// - When [`loop_range`](Self::loop_range) is `Some(loop_start..loop_end)`:
///   - Playback starts at `playable.start`, playing any one-shot intro `playable.start..loop_start`
///     once before entering the loop body seamlessly.
///   - While looping is enabled, playback wraps strictly at `loop_end` back to `loop_start` inside
///     the audio render callback (including ultra-short and 1-frame loops).
///   - Turning looping off mid-loop continues seamlessly past `loop_end` through any outro tail
///     `loop_end..playable.end` and stops cleanly at `playable.end`.
///   - Explicitly seeking into the outro tail (`loop_end..playable.end`) plays through to
///     `playable.end` and ends even when looping is enabled.
///
/// ```
/// use rune_media::AudioLoopBounds;
///
/// let bounds = AudioLoopBounds::new()
///     .with_playable_range(512..48_000)
///     .with_loop_range(8_000..32_000);
/// assert_eq!(bounds.playable_range(), Some(512..48_000));
/// assert_eq!(bounds.loop_range(), Some(8_000..32_000));
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct AudioLoopBounds {
    playable: Option<Range<u64>>,
    loop_range: Option<Range<u64>>,
}

impl AudioLoopBounds {
    /// Creates default bounds covering the entire decoded clip (`0..total_frames`).
    pub const fn new() -> Self {
        Self { playable: None, loop_range: None }
    }

    /// Sets the explicit playable window (`[start, end)` in decoded PCM frames).
    pub fn with_playable_range(mut self, range: Range<u64>) -> Self {
        self.playable = Some(range);
        self
    }

    /// Sets the gapless loop sub-range (`[loop_start, loop_end)` in decoded PCM frames).
    pub fn with_loop_range(mut self, range: Range<u64>) -> Self {
        self.loop_range = Some(range);
        self
    }

    /// Updates or clears the explicit playable window (`None` means `0..total_frames`).
    pub fn set_playable_range(&mut self, range: Option<Range<u64>>) {
        self.playable = range;
    }

    /// Updates or clears the gapless loop sub-range (`None` means the active playable window).
    pub fn set_loop_range(&mut self, range: Option<Range<u64>>) {
        self.loop_range = range;
    }

    /// Configured explicit playable window, or `None` when using `0..total_frames`.
    pub fn playable_range(&self) -> Option<Range<u64>> {
        self.playable.clone()
    }

    /// Configured explicit loop sub-range, or `None` when wrapping across the playable window.
    pub fn loop_range(&self) -> Option<Range<u64>> {
        self.loop_range.clone()
    }

    /// Validates these bounds against a clip of `total_frames` decoded PCM frames and returns the
    /// resolved `(playable_range, loop_range)`.
    pub fn validate(&self, total_frames: u64) -> Result<(Range<u64>, Range<u64>), AudioClipError> {
        let resolved = self.resolve(total_frames)?;
        Ok((resolved.playable_range(), resolved.loop_range()))
    }

    pub(crate) fn resolve(&self, total_frames: u64) -> Result<ResolvedBounds, AudioClipError> {
        if total_frames == 0 {
            return Err(AudioClipError::InvalidRange("audio clip has zero frames".into()));
        }
        let playable = self.playable.clone().unwrap_or(0..total_frames);
        if playable.start >= playable.end || playable.end > total_frames {
            return Err(AudioClipError::InvalidRange(format!(
                "playable_range {}..{} must satisfy start < end <= {total_frames}",
                playable.start, playable.end
            )));
        }
        let loop_r = self.loop_range.clone().unwrap_or_else(|| playable.clone());
        if loop_r.start >= loop_r.end
            || loop_r.start < playable.start
            || loop_r.end > playable.end
        {
            return Err(AudioClipError::InvalidRange(format!(
                "loop_range {}..{} must be non-empty and inside playable_range {}..{}",
                loop_r.start, loop_r.end, playable.start, playable.end
            )));
        }
        Ok(ResolvedBounds {
            playable_start: playable.start,
            playable_end: playable.end,
            loop_start: loop_r.start,
            loop_end: loop_r.end,
        })
    }
}

/// Validated, concrete frame bounds (`playable_start <= loop_start < loop_end <= playable_end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedBounds {
    pub(crate) playable_start: u64,
    pub(crate) playable_end: u64,
    pub(crate) loop_start: u64,
    pub(crate) loop_end: u64,
}

impl ResolvedBounds {
    pub(crate) fn full(total_frames: u64) -> Self {
        Self {
            playable_start: 0,
            playable_end: total_frames,
            loop_start: 0,
            loop_end: total_frames,
        }
    }

    pub(crate) fn playable_range(self) -> Range<u64> {
        self.playable_start..self.playable_end
    }

    pub(crate) fn loop_range(self) -> Range<u64> {
        self.loop_start..self.loop_end
    }
}

/// Piecewise playback anchor mapping monotonic output stream frames (`>= stream_start`) onto exact
/// decoded source PCM frames without cumulative floating-point drift.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Segment {
    stream_start: u64,
    clip_start: u64,
    clip_frac_q32: u32,
    out_sample_rate: u32,
    rate: f32,
    step_num: u64,
    step_den: u64,
    bounds: ResolvedBounds,
    looping: bool,
    base_loops: u64,
}

impl Segment {
    /// Maps an integer source-frame offset `src_step` from `self.clip_start` to
    /// `Some((clip_frame, total_loop_wraps))`, or `None` once past `playable_end`.
    fn map_src_step(self, src_step: u64) -> Option<(u64, u64)> {
        if self.looping && self.clip_start < self.bounds.loop_end {
            let to_end = self.bounds.loop_end - self.clip_start;
            if src_step < to_end {
                Some((self.clip_start + src_step, self.base_loops))
            } else {
                let rem = src_step - to_end;
                let loop_len = (self.bounds.loop_end - self.bounds.loop_start).max(1);
                let wraps = 1u64.saturating_add(rem / loop_len);
                let frame = self.bounds.loop_start + (rem % loop_len);
                Some((frame, self.base_loops.saturating_add(wraps)))
            }
        } else {
            if self.clip_start >= self.bounds.playable_end {
                return None;
            }
            let remaining = self.bounds.playable_end - self.clip_start;
            if src_step < remaining {
                Some((self.clip_start + src_step, self.base_loops))
            } else {
                None
            }
        }
    }

    /// Evaluates exact rational `(src_step, frac_q32, frac_f32)` from `self.clip_start` (including
    /// any initial `self.clip_frac_q32`) at output `stream_frame >= self.stream_start`.
    fn src_pos(self, stream_frame: u64) -> (u64, u32, f32) {
        let delta = stream_frame.saturating_sub(self.stream_start);
        if self.step_num == 1 && self.step_den == 1 && self.clip_frac_q32 == 0 {
            return (delta, 0, 0.0);
        }
        let num = u128::from(delta).saturating_mul(u128::from(self.step_num));
        let den = u128::from(self.step_den);
        let whole_step = num / den;
        let rem = num % den;
        if self.clip_frac_q32 == 0 {
            let whole = whole_step.min(u128::from(u64::MAX)) as u64;
            let frac_q32 = ((rem << 32) / den) as u32;
            let frac = (rem as f64 / den as f64) as f32;
            (whole, frac_q32, frac)
        } else {
            let common_den = den << 32;
            let frac_sum = (rem << 32) + u128::from(self.clip_frac_q32) * den;
            let (whole_u128, frac_rem) = if frac_sum >= common_den {
                (whole_step.saturating_add(1), frac_sum - common_den)
            } else {
                (whole_step, frac_sum)
            };
            let whole = whole_u128.min(u128::from(u64::MAX)) as u64;
            let frac_q32 = (frac_rem / den) as u32;
            let frac = (frac_rem as f64 / common_den as f64) as f32;
            (whole, frac_q32, frac)
        }
    }

    /// Evaluates the anchor `(clip_pos, clip_frac_q32, base_loops)` at `stream_frame`.
    fn anchor_at(self, stream_frame: u64) -> (u64, u32, u64) {
        let (src_step, frac_q32, _) = self.src_pos(stream_frame);
        match self.map_src_step(src_step) {
            Some((frame, loops)) => (frame, frac_q32, loops),
            None => (self.bounds.playable_end, 0, self.base_loops),
        }
    }

    /// Maps an output `stream_frame >= self.stream_start` to `Some((clip_frame, total_loops))`.
    fn map_stream_frame(self, stream_frame: u64) -> Option<(u64, u64)> {
        let (src_step, _, _) = self.src_pos(stream_frame);
        self.map_src_step(src_step)
    }
}

fn fold_pos_for_bounds(
    mut clip_pos: u64,
    mut clip_frac_q32: u32,
    old_bounds: ResolvedBounds,
    new_bounds: ResolvedBounds,
    looping: bool,
) -> (u64, u32) {
    let was_before_old_loop_end = clip_pos < old_bounds.loop_end;
    if clip_pos < new_bounds.playable_start || clip_pos >= new_bounds.playable_end {
        clip_pos = new_bounds.playable_start;
        clip_frac_q32 = 0;
    } else if looping && was_before_old_loop_end && clip_pos >= new_bounds.loop_end {
        // Active loop was tightened below the playhead: fold immediately into the new loop
        // body so a looping track does not unexpectedly fall through into the outro and stop.
        clip_pos = new_bounds.loop_start;
        clip_frac_q32 = 0;
    }
    (clip_pos, clip_frac_q32)
}

/// Pure, steady-state zero-allocation playback cursor shared between
/// [`AudioClipPlayer`](super::AudioClipPlayer) and its pull-mode render callback.
pub(crate) struct PlaybackCursor {
    clip_rate: u32,
    configured: AudioLoopBounds,
    segments: Vec<Segment>,
    pending_rate: Option<f32>,
    gain: GainEnvelope,
    /// Set before calling `AudioOutput::flush()` on seek/stop/restart so any concurrent pre-flush
    /// callback carrying a stale `info.frame_index() > 0` returns `0` without triggering EOF.
    awaiting_flush: bool,
}

impl PlaybackCursor {
    #[cfg(test)]
    pub(crate) fn new(total_frames: u64, clip_rate: u32, out_sample_rate: u32) -> Self {
        Self::with_gain(total_frames, clip_rate, out_sample_rate, 1.0, false)
    }

    pub(crate) fn with_gain(
        total_frames: u64,
        clip_rate: u32,
        out_sample_rate: u32,
        volume: f32,
        muted: bool,
    ) -> Self {
        let (step_num, step_den) = compute_step_rational(clip_rate, out_sample_rate, 1.0);
        let initial = Segment {
            stream_start: 0,
            clip_start: 0,
            clip_frac_q32: 0,
            out_sample_rate,
            rate: 1.0,
            step_num,
            step_den,
            bounds: ResolvedBounds::full(total_frames),
            looping: false,
            base_loops: 0,
        };
        Self {
            clip_rate,
            configured: AudioLoopBounds::new(),
            segments: vec![initial],
            pending_rate: None,
            gain: GainEnvelope::new(volume, muted),
            awaiting_flush: false,
        }
    }

    fn latest(&self) -> Segment {
        *self.segments.last().expect("PlaybackCursor always holds at least one segment")
    }

    pub(crate) fn looping(&self) -> bool {
        self.latest().looping
    }

    pub(crate) fn rate(&self) -> f32 {
        self.pending_rate.unwrap_or_else(|| self.latest().rate)
    }

    pub(crate) fn volume(&self) -> f32 {
        self.gain.volume()
    }

    pub(crate) fn muted(&self) -> bool {
        self.gain.muted()
    }

    pub(crate) fn queue_volume(
        &mut self,
        volume: f32,
        duration: Duration,
        immediate: bool,
        heard: u64,
    ) {
        self.gain.queue_volume(volume, duration, immediate, heard);
    }

    pub(crate) fn queue_muted(
        &mut self,
        muted: bool,
        duration: Duration,
        immediate: bool,
        heard: u64,
    ) {
        self.gain.queue_muted(muted, duration, immediate, heard);
    }

    /// Queues a live playback speed change so `render()` anchors it at the exact post-acceptance
    /// `stream_start` of the next render quantum without racing in-flight OS writes.
    pub(crate) fn queue_rate(&mut self, rate: f32, heard: u64) {
        self.prune_before(heard);
        self.segments.reserve(1);
        self.pending_rate = Some(rate);
    }

    pub(crate) fn bounds(&self) -> AudioLoopBounds {
        self.configured.clone()
    }

    pub(crate) fn resolved(&self) -> ResolvedBounds {
        self.latest().bounds
    }

    /// Resets playback to `clip_frame` starting at stream frame `0` (paired with `flush()`).
    pub(crate) fn reset_to(&mut self, clip_frame: u64, out_sample_rate: u32, awaiting_flush: bool) {
        let looping = self.latest().looping;
        self.reset_with_looping(clip_frame, looping, 0, out_sample_rate, awaiting_flush);
    }

    /// Resets playback to `clip_frame` with an explicit `looping` flag (used when re-enabling
    /// looping while the output is already draining).
    pub(crate) fn reset_with_looping(
        &mut self,
        clip_frame: u64,
        looping: bool,
        base_loops: u64,
        out_sample_rate: u32,
        awaiting_flush: bool,
    ) {
        let bounds = self.latest().bounds;
        let rate = self.rate();
        self.pending_rate = None;
        let clamped = clip_frame.clamp(bounds.playable_start, bounds.playable_end);
        let (step_num, step_den) = compute_step_rational(self.clip_rate, out_sample_rate, rate);
        self.segments.clear();
        self.segments.push(Segment {
            stream_start: 0,
            clip_start: clamped,
            clip_frac_q32: 0,
            out_sample_rate,
            rate,
            step_num,
            step_den,
            bounds,
            looping,
            base_loops,
        });
        self.awaiting_flush = awaiting_flush;
        self.gain.snap_to_target();
    }

    /// Applies a new playback speed while the output is `Draining`. If unheard clip frames remain
    /// at `heard`, resets to the exact heard frame and sub-frame phase and rebases any active gain
    /// ramp cleanly (returning `true` so the caller flushes and restarts playback); otherwise
    /// records the new rate without restarting.
    pub(crate) fn reset_for_rate_while_draining(
        &mut self,
        rate: f32,
        heard: u64,
        out_sample_rate: u32,
    ) -> bool {
        self.pending_rate = None;
        let stream_frame = if self.awaiting_flush { 0 } else { heard };
        let seg = self.segments[self.segment_index_for(stream_frame)];
        let (src_step, frac_q32, _) = seg.src_pos(stream_frame);
        if let Some((clip_pos, base_loops)) = seg.map_src_step(src_step) {
            let cur = self.latest();
            let (step_num, step_den) =
                compute_step_rational(self.clip_rate, out_sample_rate, rate);
            self.segments.clear();
            self.segments.push(Segment {
                stream_start: 0,
                clip_start: clip_pos,
                clip_frac_q32: frac_q32,
                out_sample_rate,
                rate,
                step_num,
                step_den,
                bounds: cur.bounds,
                looping: cur.looping,
                base_loops,
            });
            self.awaiting_flush = true;
            self.gain.rebase_to_zero_from(stream_frame, out_sample_rate);
            true
        } else {
            let cur = self.latest();
            self.rebase_rate(rate, heard.max(cur.stream_start), heard);
            false
        }
    }

    /// Updates playback speed seamlessly at stream frame `accepted` while preserving sub-frame
    /// `clip_frac_q32` so live rate changes produce zero phase jump or dropped samples.
    pub(crate) fn rebase_rate(&mut self, rate: f32, accepted: u64, heard: u64) {
        self.pending_rate = None;
        let latest = self.latest();
        if latest.rate == rate {
            return;
        }
        let anchor = accepted.max(latest.stream_start);
        let (clip_start, clip_frac_q32, base_loops) = latest.anchor_at(anchor);
        let (step_num, step_den) =
            compute_step_rational(self.clip_rate, latest.out_sample_rate, rate);
        self.push_segment(
            Segment { stream_start: anchor, clip_start, clip_frac_q32, rate, step_num, step_den, base_loops, ..latest },
            heard,
        );
    }

    fn apply_rate_at(&mut self, rate: f32, stream_start: u64, out_rate: u32) {
        let latest = self.latest();
        let idx = self.segment_index_for(stream_start);
        let old = self.segments[idx];
        if old.rate == rate && old.out_sample_rate == out_rate && idx + 1 == self.segments.len() {
            return;
        }
        let (raw_pos, raw_frac, base_loops) = old.anchor_at(stream_start);
        let (clip_start, clip_frac_q32) = if latest.bounds != old.bounds {
            fold_pos_for_bounds(raw_pos, raw_frac, old.bounds, latest.bounds, latest.looping)
        } else {
            (raw_pos, raw_frac)
        };
        self.segments.truncate(idx + 1);
        let (step_num, step_den) = compute_step_rational(self.clip_rate, out_rate, rate);
        let next = Segment {
            stream_start,
            clip_start,
            clip_frac_q32,
            out_sample_rate: out_rate,
            rate,
            step_num,
            step_den,
            bounds: latest.bounds,
            looping: latest.looping,
            base_loops,
        };
        if let Some(last) = self.segments.last_mut()
            && last.stream_start == stream_start
        {
            *last = next;
        } else {
            self.segments.push(next);
        }
    }

    /// Toggles looping seamlessly at stream frame `accepted` without flushing already-queued audio.
    pub(crate) fn rebase_looping(&mut self, looping: bool, accepted: u64, heard: u64) {
        let latest = self.latest();
        if latest.looping == looping {
            return;
        }
        let anchor = accepted.max(latest.stream_start);
        let (clip_start, clip_frac_q32, base_loops) = latest.anchor_at(anchor);
        self.push_segment(
            Segment { stream_start: anchor, clip_start, clip_frac_q32, looping, base_loops, ..latest },
            heard,
        );
    }

    /// Validates and applies new [`AudioLoopBounds`] seamlessly at stream frame `accepted`.
    pub(crate) fn rebase_bounds(
        &mut self,
        bounds: AudioLoopBounds,
        total_frames: u64,
        accepted: u64,
        heard: u64,
    ) -> Result<(), AudioClipError> {
        let resolved = bounds.resolve(total_frames)?;
        let latest = self.latest();
        let anchor = accepted.max(latest.stream_start);
        let (raw_pos, raw_frac, base_loops) = latest.anchor_at(anchor);
        let (clip_start, clip_frac_q32) =
            fold_pos_for_bounds(raw_pos, raw_frac, latest.bounds, resolved, latest.looping);
        self.configured = bounds;
        self.push_segment(
            Segment {
                stream_start: anchor,
                clip_start,
                clip_frac_q32,
                bounds: resolved,
                base_loops,
                ..latest
            },
            heard,
        );
        Ok(())
    }

    fn prune_before(&mut self, heard: u64) {
        // Keep the latest segment whose `stream_start <= heard` so rollbacks back to `heard` stay
        // valid, dropping anything strictly older without ever evicting unheard segments.
        let mut keep_from = 0usize;
        for (i, seg) in self.segments.iter().enumerate() {
            if seg.stream_start <= heard {
                keep_from = i;
            } else {
                break;
            }
        }
        if keep_from > 0 {
            self.segments.drain(..keep_from);
        }
        self.gain.prune_before(heard);
    }

    fn push_segment(&mut self, next: Segment, heard: u64) {
        self.prune_before(heard);
        // Overwrite the tail in place if it starts at the exact same stream frame.
        if let Some(last) = self.segments.last_mut()
            && last.stream_start == next.stream_start
        {
            *last = next;
            return;
        }
        self.segments.push(next);
    }

    fn segment_index_for(&self, stream_frame: u64) -> usize {
        let mut idx = 0usize;
        for (i, seg) in self.segments.iter().enumerate().skip(1) {
            if seg.stream_start <= stream_frame {
                idx = i;
            } else {
                break;
            }
        }
        idx
    }

    /// Current heard position in decoded PCM frames (`playable_start..=playable_end`).
    pub(crate) fn frame_position(&self, heard: u64) -> u64 {
        let stream_frame = if self.awaiting_flush { 0 } else { heard };
        let seg = self.segments[self.segment_index_for(stream_frame)];
        seg.map_stream_frame(stream_frame)
            .map_or(seg.bounds.playable_end, |(frame, _)| frame)
    }

    /// Number of completed gapless loop wraps heard at `heard`.
    pub(crate) fn loop_count(&self, heard: u64) -> u64 {
        let stream_frame = if self.awaiting_flush { 0 } else { heard };
        let seg = self.segments[self.segment_index_for(stream_frame)];
        seg.map_stream_frame(stream_frame)
            .map_or(seg.base_loops, |(_, loops)| loops)
    }

    /// Renders up to `dst.len() / info.channels()` interleaved `f32` frames at `info.frame_index()`.
    ///
    /// Returns `(frames_rendered, reached_eof)`. `reached_eof` is only `true` when
    /// `frames_rendered == 0` because the non-looping playable window (or outro tail) has been
    /// completely accepted by the OS output device — never on a partial tail quantum or while
    /// awaiting a flush.
    pub(crate) fn render(
        &mut self,
        clip: &AudioClip,
        dst: &mut [f32],
        info: AudioRenderInfo,
    ) -> (usize, bool) {
        let out_ch = usize::from(info.channels());
        if out_ch == 0 {
            return (0, false);
        }
        let frames_wanted = dst.len() / out_ch;
        if frames_wanted == 0 {
            return (0, false);
        }
        let stream_start = info.frame_index();
        if self.awaiting_flush {
            if stream_start == 0 {
                self.awaiting_flush = false;
            } else {
                return (0, false);
            }
        }

        // Commit any queued live rate or gain transitions at the exact post-acceptance
        // `stream_start` so in-flight OS writes never skip samples or gain ramps.
        let out_rate = info.sample_rate().max(1);
        if let Some(rate) = self.pending_rate.take() {
            self.apply_rate_at(rate, stream_start, out_rate);
        }
        self.gain.apply_pending(stream_start, out_rate);

        // If a default-device handoff changed the negotiated output sample rate, rebase cleanly at
        // the rolled-back `stream_start` frame so playback continues from the exact clip frame.
        let cur_idx = self.segment_index_for(stream_start);
        if self.segments[cur_idx].out_sample_rate != out_rate {
            let (clip_start, clip_frac_q32, base_loops) =
                self.segments[cur_idx].anchor_at(stream_start);
            let latest = self.latest();
            let (step_num, step_den) =
                compute_step_rational(self.clip_rate, out_rate, latest.rate);
            self.segments.clear();
            self.segments.push(Segment {
                stream_start,
                clip_start,
                clip_frac_q32,
                out_sample_rate: out_rate,
                step_num,
                step_den,
                base_loops,
                ..latest
            });
        }

        let clip_ch = usize::from(clip.channels());
        let samples = clip.samples();
        let mut written = 0usize;

        while written < frames_wanted {
            let cur_stream = stream_start.saturating_add(written as u64);
            let idx = self.segment_index_for(cur_stream);
            let seg = self.segments[idx];
            let seg_limit = if idx + 1 < self.segments.len() {
                self.segments[idx + 1]
                    .stream_start
                    .saturating_sub(cur_stream)
                    .min(usize::MAX as u64) as usize
            } else {
                frames_wanted - written
            };
            let budget = (frames_wanted - written).min(seg_limit);
            if budget == 0 {
                break;
            }

            if seg.step_num == 1 && seg.step_den == 1 && seg.clip_frac_q32 == 0 {
                let src_step = cur_stream.saturating_sub(seg.stream_start);
                let Some((clip_frame, _)) = seg.map_src_step(src_step) else {
                    break;
                };
                let run_end = if seg.looping && clip_frame < seg.bounds.loop_end {
                    seg.bounds.loop_end
                } else {
                    seg.bounds.playable_end
                };
                let avail = (run_end - clip_frame).min(budget as u64) as usize;
                if out_ch == clip_ch {
                    let src_off = (clip_frame as usize) * clip_ch;
                    let dst_off = written * out_ch;
                    let count = avail * clip_ch;
                    dst[dst_off..dst_off + count]
                        .copy_from_slice(&samples[src_off..src_off + count]);
                } else {
                    for i in 0..avail {
                        let src_off = ((clip_frame as usize) + i) * clip_ch;
                        let dst_off = (written + i) * out_ch;
                        adapt_channels(
                            &samples[src_off..src_off + clip_ch],
                            &mut dst[dst_off..dst_off + out_ch],
                        );
                    }
                }
                written += avail;
            } else {
                let (src_step, _, frac) = seg.src_pos(cur_stream);
                let Some((frame_a, _)) = seg.map_src_step(src_step) else {
                    break;
                };
                let dst_off = written * out_ch;
                let a_off = (frame_a as usize) * clip_ch;
                let a_slice = &samples[a_off..a_off + clip_ch];
                if frac > 0.0
                    && let Some((fb, _)) = seg.map_src_step(src_step.saturating_add(1))
                {
                    let b_off = (fb as usize) * clip_ch;
                    let b_slice = &samples[b_off..b_off + clip_ch];
                    let mut interp = [0.0f32; 8];
                    for c in 0..clip_ch {
                        interp[c] = a_slice[c] + (b_slice[c] - a_slice[c]) * frac;
                    }
                    adapt_channels(&interp[..clip_ch], &mut dst[dst_off..dst_off + out_ch]);
                } else {
                    adapt_channels(a_slice, &mut dst[dst_off..dst_off + out_ch]);
                }
                written += 1;
            }
        }

        if written > 0 {
            self.gain.apply_frames(dst, stream_start, written, out_ch);
        }

        (written, written == 0)
    }
}

/// Adapts one interleaved source frame (`src.len() == clip_ch`) to one output frame
/// (`dst.len() == out_ch`) with zero heap allocations.
fn adapt_channels(src: &[f32], dst: &mut [f32]) {
    if src.len() == dst.len() {
        dst.copy_from_slice(src);
        return;
    }
    match (src.len(), dst.len()) {
        (1, _) => dst.fill(src[0]),
        (n, 1) if n > 0 => {
            let sum: f32 = src.iter().copied().sum();
            dst[0] = sum / (n as f32);
        }
        (m, n) => {
            let copy = m.min(n);
            dst[..copy].copy_from_slice(&src[..copy]);
            dst[copy..].fill(0.0);
        }
    }
}

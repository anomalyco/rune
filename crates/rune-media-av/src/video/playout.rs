//! Pure-Rust audio playout queue, retention window, raised-cosine de-click ramps, and clock-drift
//! math for Windows video/audio playback.
//!
//! Kept platform-independent so pause/resume continuity, de-click smoothing, seek/flush eviction,
//! device-reopen recovery, and drift estimation compile and test on every target.

pub(super) mod fade;
mod stretch;

use self::stretch::{StretchStep, TimeStretch};
use crate::audio::scrub::sanitize_sample;
use std::collections::VecDeque;
use std::time::Duration;

/// Sound decoded ahead of the write cursor; the decoder waits beyond it.
pub(super) const AHEAD: f64 = 1.0;
/// Minimum WASAPI buffer padding (seconds) kept before writing underrun silence past the last
/// queued chunk, so a brief decoder stall or loop wrap does not lock in premature silence.
pub(super) const LOW_WATER_SECS: f64 = 0.04;
/// Sound retained behind the currently heard media time so pausing (which holds at the displayed
/// video frame, up to ~1–2 frames behind the audio clock) or switching output devices mid-clip
/// can re-queue exact unheard samples without skipping.
pub(super) const RETAIN_TAIL: f64 = 0.30;
/// How far written sound may be from the clock before it jumps back in line (start, seek, stall).
pub(super) const SLOP: f64 = 0.04;
/// How far the sound may run from the clock, on average, before the clock moves to the sound:
/// a quarter of a picture at 60 fps, so one move never crosses a picture's boundary.
pub(super) const NUDGE: f64 = 0.004;
/// Each write's weight in the smoothed drift average.
pub(super) const SMOOTH: f64 = 0.1;
/// Nudges this soon after `Start()` also refine the start-latency bias.
pub(super) const SETTLE: Duration = Duration::from_secs(1);
/// The device clock's wait is trusted only this far past the buffer estimate.
pub(super) const POSITION_SLACK: f64 = 0.5;
/// Default upper bound (seconds) returned by [`heard_wait`] so `Duration::try_from_secs_f64` and
/// `Instant::checked_add` always succeed even for tiny sample rates.
pub(super) const MAX_HEARD_WAIT_SECS: f64 = 3_600.0;
/// Hard ceiling (seconds) applied when reported device latency exceeds [`MAX_HEARD_WAIT_SECS`].
pub(super) const MAX_LATENCY_WAIT_SECS: f64 = 86_400.0;
/// Raised-cosine de-click ramp duration (~8 ms: 384 frames at 48 kHz).
pub(super) const RAMP_DURATION: Duration = Duration::from_millis(8);
/// Lowest playback speed multiplier rendered with audible pitch-preserved audio (1/16x).
pub(super) const MIN_AUDIBLE_RATE: f64 = 0.0625;
/// Highest playback speed multiplier rendered with audible pitch-preserved audio (4x).
pub(super) const MAX_AUDIBLE_RATE: f64 = 4.0;

/// Whether a playback speed multiplier is within the audible range rendered by Windows audio.
pub(super) fn is_audible_rate(speed: f64) -> bool {
    speed.is_finite() && (MIN_AUDIBLE_RATE..=MAX_AUDIBLE_RATE).contains(&speed)
}

/// Whether a playback speed multiplier uses the exact, unstretched 1x fast path.
fn is_unity_rate(speed: f64) -> bool {
    (speed - 1.0).abs() < 1e-6
}

/// Clamps a user gain into `[0.0, 1.0]`, sanitizing non-finite values to `0.0`.
pub(super) fn sanitize_gain(gain: f32) -> f32 {
    if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 0.0 }
}

/// Frame count for a smooth de-click ramp at `rate` Hz (~8 ms, at least 1 frame).
pub(super) fn ramp_frames(rate: f64) -> usize {
    if !rate.is_finite() || rate <= 0.0 {
        return 1;
    }
    (rate * RAMP_DURATION.as_secs_f64()).round().max(1.0) as usize
}

/// Smooth raised-cosine weight in `(0.0, 1.0]` for 1-based `step` in `1..=len`.
fn raised_cosine(step: usize, len: usize) -> f32 {
    if len == 0 || step >= len {
        return 1.0;
    }
    let t = step as f32 / len as f32;
    0.5 * (1.0 - (std::f32::consts::PI * t).cos())
}

/// Per-frame smooth raised-cosine gain ramp eliminating start/resume, device-switch, and
/// `set_gain` step discontinuities.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct GainRamp {
    current: f32,
    start: f32,
    target: f32,
    pos: usize,
    len: usize,
}

impl GainRamp {
    pub(super) fn current(&self) -> f32 {
        self.current
    }

    pub(super) fn is_active(&self) -> bool {
        self.pos < self.len
    }

    /// Resets the ramp to silence (`0.0`) so the next audible write fades in smoothly.
    pub(super) fn reset_to_zero(&mut self) {
        self.current = 0.0;
        self.start = 0.0;
        self.target = 0.0;
        self.pos = 0;
        self.len = 0;
    }

    /// Arms a smooth raised-cosine transition from `self.current` to `target` over `ramp_len`
    /// frames. No-op when `target` already matches `self.target`.
    pub(super) fn set_target(&mut self, target: f32, ramp_len: usize) {
        let target = sanitize_gain(target);
        if (target - self.target).abs() <= f32::EPSILON {
            return;
        }
        if (target - self.current).abs() <= f32::EPSILON {
            self.current = target;
            self.start = target;
            self.target = target;
            self.pos = 0;
            self.len = 0;
            return;
        }
        self.start = self.current;
        self.target = target;
        self.pos = 0;
        self.len = ramp_len.max(1);
    }

    /// Advances one frame and returns its smoothed linear gain.
    pub(super) fn next_frame(&mut self) -> f32 {
        if self.pos >= self.len {
            self.current = self.target;
            return self.current;
        }
        self.pos += 1;
        let w = raised_cosine(self.pos, self.len);
        self.current = if self.pos >= self.len {
            self.target
        } else {
            self.start + (self.target - self.start) * w
        };
        self.current
    }
}

/// Per-stream de-click playout state owned by the audio worker thread across buffer writes.
#[derive(Clone, Debug)]
pub(super) struct Playout {
    channels: usize,
    ramp_len: usize,
    ramp: GainRamp,
    /// Last rendered post-gain frame, used to crossfade smoothly across discontinuities or fade
    /// out into underrun silence without step clicks.
    last_frame: Vec<f32>,
    xfade_from: Vec<f32>,
    xfade_pos: usize,
    xfade_len: usize,
    /// Whether the immediately preceding rendered frame was silent (before start or in underrun).
    in_silence: bool,
    /// Lazily allocated WSOLA time stretcher for non-1x playback speeds (unused at 1x).
    stretch: Option<Box<TimeStretch>>,
}

impl Playout {
    pub(super) fn new(channels: usize, rate: f64) -> Self {
        Self {
            channels,
            ramp_len: ramp_frames(rate),
            ramp: GainRamp::default(),
            last_frame: vec![0.0; channels],
            xfade_from: vec![0.0; channels],
            xfade_pos: 0,
            xfade_len: 0,
            in_silence: true,
            stretch: None,
        }
    }

    /// Resets to silence for a fresh stream start, resume after pause, seek/flush, or device
    /// switch so the next audible samples fade in smoothly from `0.0`.
    pub(super) fn reset_for_start(&mut self) {
        self.ramp.reset_to_zero();
        self.last_frame.fill(0.0);
        self.xfade_from.fill(0.0);
        self.xfade_pos = 0;
        self.xfade_len = 0;
        self.in_silence = true;
        self.reset_stretch();
    }

    fn is_stretched(&self) -> bool {
        self.stretch.as_ref().is_some_and(|s| s.is_primed())
    }

    fn reset_stretch(&mut self) {
        if let Some(stretch) = self.stretch.as_mut() {
            stretch.reset();
        }
    }

    /// Arms a smooth crossfade (when already playing audio) or a zero-anchored fade-in (when
    /// starting from silence) across a cursor discontinuity.
    fn arm_discontinuity(&mut self) {
        if !self.in_silence {
            self.xfade_from.copy_from_slice(&self.last_frame);
            self.xfade_pos = 0;
            self.xfade_len = self.ramp_len;
        } else {
            self.ramp.reset_to_zero();
        }
    }

    fn write_silence(&mut self, dst: &mut [f32]) {
        let ch = self.channels;
        if ch == 0 || dst.is_empty() {
            return;
        }
        let frames = dst.len() / ch;
        if frames == 0 {
            return;
        }
        if !self.in_silence {
            self.xfade_from.copy_from_slice(&self.last_frame);
            self.xfade_pos = 0;
            self.xfade_len = self.ramp_len;
            self.in_silence = true;
            self.ramp.reset_to_zero();
        }
        if self.xfade_pos >= self.xfade_len {
            dst[..frames * ch].fill(0.0);
            self.last_frame.fill(0.0);
            return;
        }
        let fade_frames = frames.min(self.xfade_len - self.xfade_pos);
        for f in 0..fade_frames {
            self.xfade_pos += 1;
            let decay = 1.0 - raised_cosine(self.xfade_pos, self.xfade_len);
            let base = f * ch;
            for c in 0..ch {
                let v = self.xfade_from[c] * decay;
                dst[base + c] = v;
                self.last_frame[c] = v;
            }
        }
        if fade_frames < frames {
            dst[fade_frames * ch..frames * ch].fill(0.0);
            self.last_frame.fill(0.0);
        }
    }

    fn write_audio(&mut self, dst: &mut [f32], src: &[f32], target_gain: f32) {
        let ch = self.channels;
        if ch == 0 || dst.is_empty() {
            return;
        }
        let frames = (dst.len() / ch).min(src.len() / ch);
        if frames == 0 {
            return;
        }
        if self.in_silence {
            self.in_silence = false;
            if self.xfade_pos < self.xfade_len {
                self.xfade_from.copy_from_slice(&self.last_frame);
                self.xfade_pos = 0;
                self.xfade_len = self.ramp_len;
            }
        }
        self.ramp.set_target(target_gain, self.ramp_len);

        let need_ramp = self.ramp.is_active();
        let need_xfade = self.xfade_pos < self.xfade_len;
        if !need_ramp && !need_xfade {
            let gain = self.ramp.current();
            let total = frames * ch;
            for (o, &s) in dst[..total].iter_mut().zip(&src[..total]) {
                *o = sanitize_sample(s) * gain;
            }
            let last_base = (frames - 1) * ch;
            self.last_frame.copy_from_slice(&dst[last_base..last_base + ch]);
            return;
        }

        for f in 0..frames {
            let gain = self.ramp.next_frame();
            let base = f * ch;
            if self.xfade_pos < self.xfade_len {
                self.xfade_pos += 1;
                let w = raised_cosine(self.xfade_pos, self.xfade_len);
                let inv = 1.0 - w;
                for c in 0..ch {
                    dst[base + c] = sanitize_sample(
                        sanitize_sample(self.xfade_from[c]) * inv
                            + (sanitize_sample(src[base + c]) * gain) * w,
                    );
                }
            } else {
                for c in 0..ch {
                    dst[base + c] = sanitize_sample(src[base + c]) * gain;
                }
            }
        }
        let last_base = (frames - 1) * ch;
        self.last_frame.copy_from_slice(&dst[last_base..last_base + ch]);
    }
}

pub(super) struct Chunk {
    pub(super) pts: f64,
    pub(super) samples: Vec<f32>,
}

/// Shared decoded PCM queue between the decoder and the active sound output thread.
#[derive(Default)]
pub(super) struct Feed {
    pub(super) chunks: VecDeque<Chunk>,
    /// Total interleaved samples currently stored in `chunks` (including the retained tail).
    pub(super) samples: usize,
    pub(super) gain: f32,
    /// Identifies the active WASAPI stream; bumped on open and drop so an older stream exits
    /// without touching chunks kept across mute and unmute.
    pub(super) stream: u64,
    /// Bumped on every [`Self::flush`] (seek) so the sound thread always discards pre-seek
    /// samples even if the clock transitioned `Some -> None -> Some` before it woke.
    pub(super) flush_gen: u64,
    /// Media time of the next sample the device gets, once it's writing in line with the clock.
    pub(super) cursor: Option<f64>,
    /// Multiplier applied to [`AHEAD`] so fast playback (> 1x) keeps ~1 wall-clock second queued.
    ahead_scale: f64,
}

impl Feed {
    pub(super) fn new() -> Self {
        Self { gain: 1.0, ahead_scale: 1.0, ..Self::default() }
    }

    pub(super) fn push_pcm(
        &mut self,
        pts: f64,
        mut samples: Vec<f32>,
        channels: usize,
        rate: f64,
        skip_before: f64,
    ) -> Option<f64> {
        if channels == 0 || !rate.is_finite() || rate <= 0.0 || !pts.is_finite() {
            return None;
        }
        samples.truncate((samples.len() / channels) * channels);
        let end = pts + (samples.len() / channels) as f64 / rate;
        if !end.is_finite()
            || skip_before == f64::INFINITY
            || (skip_before.is_finite() && end <= skip_before)
        {
            return None;
        }
        for s in &mut samples {
            *s = sanitize_sample(*s);
        }
        self.samples += samples.len();
        self.chunks.push_back(Chunk { pts, samples });
        Some(end)
    }

    /// Forgets all queued sound (a seek) and bumps `flush_gen`.
    pub(super) fn flush(&mut self) {
        self.chunks.clear();
        self.samples = 0;
        self.cursor = None;
        self.flush_gen = self.flush_gen.wrapping_add(1);
    }

    /// Drops buffered chunks that end at or before `pos`.
    pub(super) fn discard_before(&mut self, pos: f64, channels: usize, rate: f64) {
        if channels == 0 || !rate.is_finite() || rate <= 0.0 || !pos.is_finite() {
            return;
        }
        while let Some(c) = self.chunks.front() {
            let end = c.pts + (c.samples.len() / channels) as f64 / rate;
            if end > pos {
                break;
            }
            self.samples -= c.samples.len();
            self.chunks.pop_front();
        }
    }

    pub(super) fn set_gain(&mut self, gain: f32) {
        self.gain = sanitize_gain(gain);
    }

    /// Unwritten interleaved samples remaining at or after `cursor` (or all buffered samples when
    /// `cursor` is `None`), so retained already-written history never throttles the decoder.
    pub(super) fn ahead_samples(&self, channels: usize, rate: f64) -> usize {
        if channels == 0 || !rate.is_finite() || rate <= 0.0 {
            return 0;
        }
        let Some(cursor) = self.cursor.filter(|c| c.is_finite()) else {
            return self.samples;
        };
        let mut total = 0usize;
        for c in &self.chunks {
            if !c.pts.is_finite() {
                continue;
            }
            let frames = c.samples.len() / channels;
            if frames == 0 {
                continue;
            }
            let end = c.pts + frames as f64 / rate;
            if end <= cursor {
                continue;
            }
            if c.pts >= cursor {
                total += frames * channels;
            } else {
                let used = ((cursor - c.pts) * rate).round().clamp(0.0, frames as f64) as usize;
                total += frames.saturating_sub(used) * channels;
            }
        }
        total
    }

    /// Drops pre-queued next-loop chunks from the back of the queue while preserving chunks of the
    /// current pass ending at or before `prev_end`.
    pub(super) fn discard_staged(&mut self, prev_end: Option<f64>, first_pts: f64, channels: usize, rate: f64) {
        if channels == 0 || !rate.is_finite() || rate <= 0.0 || !first_pts.is_finite() {
            return;
        }
        while let Some(c) = self.chunks.back() {
            let end = c.pts + (c.samples.len() / channels) as f64 / rate;
            if c.pts < first_pts || prev_end.is_some_and(|p| p.is_finite() && end <= p) {
                break;
            }
            self.samples = self.samples.saturating_sub(c.samples.len());
            self.chunks.pop_back();
        }
    }

    /// Output frames a running stream should write this tick (at most `free`). When no decoded
    /// audio remains past `cursor`, holds back silence while `padding` stays at or above
    /// [`LOW_WATER_SECS`] so an arriving loop wrap or delayed packet is not overwritten.
    pub(super) fn writable_frames(&self, channels: usize, rate: f64, speed: f64, padding: u32, free: u32) -> u32 {
        if channels == 0 || !rate.is_finite() || rate <= 0.0 || !is_audible_rate(speed) {
            return free;
        }
        let Some(cursor) = self.cursor.filter(|c| c.is_finite()) else { return free };
        let tail_end = self.chunks.iter().rev().find_map(|c| {
            let frames = c.samples.len() / channels;
            (c.pts.is_finite() && frames > 0).then_some(c.pts + frames as f64 / rate)
        });
        let avail = match tail_end.filter(|&end| end > cursor + 0.5 / rate) {
            Some(end) if is_unity_rate(speed) => ((end - cursor) * rate).round().clamp(0.0, f64::from(free)) as u32,
            Some(_) => return free,
            None => 0,
        };
        let low_water = (rate * LOW_WATER_SECS).round().clamp(0.0, f64::from(u32::MAX)) as u32;
        avail.max(low_water.saturating_sub(padding)).min(free)
    }

    /// Whether enough future audio is buffered that the decoder may wait.
    pub(super) fn is_full(&self, channels: usize, rate: f64) -> bool {
        let per_second = rate * channels as f64;
        let ahead = AHEAD * self.ahead_scale.clamp(1.0, MAX_AUDIBLE_RATE);
        per_second > 0.0 && self.ahead_samples(channels, rate) as f64 >= ahead * per_second
    }

    /// Returns the start PTS (clamped up to `from_pts`) of the earliest buffered chunk ending after
    /// `from_pts`, or `None` when no buffered audio remains at or after `from_pts`.
    fn next_audio_pts(&self, from_pts: f64, channels: usize, rate: f64) -> Option<f64> {
        if channels == 0 || !rate.is_finite() || rate <= 0.0 || !from_pts.is_finite() {
            return None;
        }
        for c in &self.chunks {
            if !c.pts.is_finite() {
                continue;
            }
            let frames = c.samples.len() / channels;
            if frames == 0 {
                continue;
            }
            let end = c.pts + frames as f64 / rate;
            if end > from_pts + 0.5 / rate {
                return Some(c.pts.max(from_pts));
            }
        }
        None
    }

    /// Copies `dst.len() / channels` interleaved frames starting at `start_pts` into `dst`,
    /// zero-filling any gaps or unbuffered regions. Returns `true` if at least one frame came from
    /// a buffered chunk.
    fn read_window(&self, start_pts: f64, dst: &mut [f32], channels: usize, rate: f64) -> bool {
        dst.fill(0.0);
        if channels == 0 || !rate.is_finite() || rate <= 0.0 || !start_pts.is_finite() {
            return false;
        }
        let frames = dst.len() / channels;
        let mut cursor = start_pts;
        let mut written = 0usize;
        let mut idx = 0usize;
        let mut copied_any = false;
        while written < frames {
            while let Some(c) = self.chunks.get(idx) {
                if c.pts.is_finite() {
                    let end = c.pts + (c.samples.len() / channels) as f64 / rate;
                    if end > cursor + 0.5 / rate {
                        break;
                    }
                }
                idx += 1;
            }
            let Some(chunk) = self.chunks.get(idx) else {
                break;
            };
            let delta_frames = (cursor - chunk.pts) * rate;
            if !delta_frames.is_finite() {
                break;
            }
            let start_f = delta_frames.round();
            let n = if start_f < 0.0 {
                let gap = (-start_f).min((frames - written) as f64) as usize;
                gap.min(frames - written)
            } else {
                let chunk_frames = chunk.samples.len() / channels;
                if start_f >= chunk_frames as f64 {
                    idx += 1;
                    continue;
                }
                let start = start_f as usize;
                let n = (chunk_frames - start).min(frames - written);
                let src = &chunk.samples[start * channels..(start + n) * channels];
                dst[written * channels..(written + n) * channels].copy_from_slice(src);
                copied_any |= n > 0;
                n
            };
            if n == 0 {
                break;
            }
            written += n;
            cursor += n as f64 / rate;
        }
        copied_any
    }

    /// Convenience 1x wrapper around [`Self::fill_at_rate`] for unit tests.
    #[cfg(test)]
    pub(super) fn fill(
        &mut self,
        playout: &mut Playout,
        out: &mut [f32],
        channels: usize,
        rate: f64,
        want: f64,
        heard_pos: f64,
    ) -> Option<f64> {
        self.fill_at_rate(playout, out, channels, rate, want, heard_pos, 1.0)
    }

    /// Writes `out` with the sound from media time `want` on at playback multiplier `speed`,
    /// applying `playout`'s smooth de-click ramps and retaining chunks until they fall more than
    /// [`RETAIN_TAIL`] behind `heard_pos`. Non-1x speeds in
    /// `MIN_AUDIBLE_RATE..=MAX_AUDIBLE_RATE` are pitch-preserved with WSOLA overlap-add.
    ///
    /// Within [`SLOP`] wall-clock seconds of the last write's end, continues seamlessly and
    /// returns `Some((cursor - want) / speed)` (wall-clock seconds); further off (start, resume,
    /// seek, stall, device rebind, or large speed jump), jumps to `want` and returns `None`.
    pub(super) fn fill_at_rate(
        &mut self,
        playout: &mut Playout,
        out: &mut [f32],
        channels: usize,
        rate: f64,
        want: f64,
        heard_pos: f64,
        speed: f64,
    ) -> Option<f64> {
        if channels == 0 || !rate.is_finite() || rate <= 0.0 {
            out.fill(0.0);
            return None;
        }
        let frames = out.len() / channels;
        if !want.is_finite() || !is_audible_rate(speed) {
            playout.reset_stretch();
            playout.write_silence(&mut out[..frames * channels]);
            return None;
        }
        let unity = is_unity_rate(speed);
        let speed = if unity { 1.0 } else { speed };
        self.ahead_scale = speed.clamp(1.0, MAX_AUDIBLE_RATE);
        let (cursor, drift) = match self.cursor {
            Some(c) if c.is_finite() => {
                let off_wall = (c - want) / speed;
                if off_wall.is_finite() && off_wall.abs() < SLOP {
                    (c, Some(off_wall))
                } else {
                    (want, None)
                }
            }
            _ => (want, None),
        };
        let start_pts = cursor;
        if drift.is_none() || (unity && playout.is_stretched()) {
            playout.reset_stretch();
            playout.arm_discontinuity();
        }
        let cursor = if unity {
            self.fill_unity(playout, out, channels, rate, cursor, frames, self.gain)
        } else {
            self.fill_stretched(playout, out, channels, rate, cursor, frames, speed, self.gain)
        };
        if cursor.is_finite() {
            self.cursor = Some(cursor);
        }

        // Only evict chunks safely behind what has actually been heard so pause/resume and
        // mid-clip output-device switches can re-queue exact unheard samples without skipping.
        let prune_before = heard_pos.min(start_pts) - RETAIN_TAIL;
        if prune_before.is_finite() {
            self.discard_before(prune_before, channels, rate);
        }
        drift
    }

    fn fill_unity(
        &self,
        playout: &mut Playout,
        out: &mut [f32],
        channels: usize,
        rate: f64,
        mut cursor: f64,
        frames: usize,
        target_gain: f32,
    ) -> f64 {
        let mut idx = 0usize;
        let mut written = 0usize;
        while written < frames {
            while let Some(c) = self.chunks.get(idx) {
                let end = c.pts + (c.samples.len() / channels) as f64 / rate;
                if end > cursor + 0.5 / rate {
                    break;
                }
                idx += 1;
            }
            let Some(chunk) = self.chunks.get(idx) else {
                playout.write_silence(&mut out[written * channels..frames * channels]);
                cursor += (frames - written) as f64 / rate;
                break;
            };
            let delta_frames = (cursor - chunk.pts) * rate;
            if !delta_frames.is_finite() {
                playout.write_silence(&mut out[written * channels..frames * channels]);
                break;
            }
            let start_f = delta_frames.round();
            let n = if start_f < 0.0 {
                let gap = (-start_f).min((frames - written) as f64) as usize;
                let gap = gap.min(frames - written);
                playout.write_silence(&mut out[written * channels..(written + gap) * channels]);
                gap
            } else {
                let chunk_frames = chunk.samples.len() / channels;
                if start_f >= chunk_frames as f64 {
                    idx += 1;
                    continue;
                }
                let start = start_f as usize;
                let n = (chunk_frames - start).min(frames - written);
                let src = &chunk.samples[start * channels..(start + n) * channels];
                let dst = &mut out[written * channels..(written + n) * channels];
                playout.write_audio(dst, src, target_gain);
                n
            };
            written += n;
            cursor += n as f64 / rate;
        }
        cursor
    }

    fn fill_stretched(
        &self,
        playout: &mut Playout,
        out: &mut [f32],
        channels: usize,
        rate: f64,
        mut cursor: f64,
        frames: usize,
        speed: f64,
        target_gain: f32,
    ) -> f64 {
        let mut stretch = match playout.stretch.take() {
            Some(s) if s.matches(channels, rate) => s,
            _ => Box::new(TimeStretch::new(channels, rate)),
        };
        let mut written = 0usize;
        while written < frames {
            let remaining = frames - written;
            let n = match stretch.next_step(self, cursor, remaining, speed) {
                StretchStep::Audio(src) => {
                    let n = src.len() / channels;
                    let dst = &mut out[written * channels..(written + n) * channels];
                    playout.write_audio(dst, src, target_gain);
                    n
                }
                StretchStep::Silence(n) => {
                    let n = n.min(remaining);
                    playout.write_silence(&mut out[written * channels..(written + n) * channels]);
                    n
                }
            };
            if n == 0 {
                break;
            }
            written += n;
            cursor += (n as f64 * speed) / rate;
            if !cursor.is_finite() {
                if written < frames {
                    playout.write_silence(&mut out[written * channels..frames * channels]);
                }
                break;
            }
        }
        playout.stretch = Some(stretch);
        cursor
    }
}

/// Smoothed audio-vs-clock drift and learned start-latency bias.
#[derive(Default)]
pub(super) struct Drift {
    /// Exponentially smoothed `cursor - want` offset, in seconds.
    pub(super) avg: f64,
    /// Start-latency correction learned during the first `SETTLE` after `Start()`.
    pub(super) bias: f64,
}

impl Drift {
    pub(super) fn reset(&mut self) {
        self.avg = 0.0;
    }

    /// Folds one write's offset (`Some(cursor - want)` within `SLOP`, or `None` on jump).
    /// Returns `Some(nudge)` once the smoothed offset passes `NUDGE`, updating `bias` while
    /// `since_start` is within `SETTLE`.
    pub(super) fn observe(&mut self, off: Option<f64>, since_start: Option<Duration>) -> Option<f64> {
        let Some(off) = off.filter(|v| v.is_finite()) else {
            self.avg = 0.0;
            return None;
        };
        self.avg += (off - self.avg) * SMOOTH;
        if self.avg.abs() > NUDGE {
            let nudge = self.avg;
            if since_start.is_some_and(|d| d < SETTLE) {
                let bias = if self.bias.is_finite() { self.bias } else { 0.0 };
                self.bias = (bias - nudge).clamp(-POSITION_SLACK, POSITION_SLACK);
            }
            self.avg = 0.0;
            return Some(nudge);
        }
        None
    }
}

/// Seconds until the next sample written to the device buffer is heard. Running, computes
/// `written / rate - position / frequency - age` from `IAudioClock::GetPosition`
/// (`qpc_100ns` is in 100 ns units) and QPC; falls back to `(latency + padding / rate + bias).max(0)`
/// when stopped, unavailable, or outside `[0, buffered + POSITION_SLACK]`, clamped to a safe
/// finite ceiling so `Duration::try_from_secs_f64` always succeeds.
pub(super) fn heard_wait(
    latency: Duration,
    padding: u32,
    rate: f64,
    bias: f64,
    written: u64,
    reading: Option<(u64, u64, u64)>,
    qpc: Option<(i64, i64)>,
) -> f64 {
    let max_wait = MAX_HEARD_WAIT_SECS.max(latency.as_secs_f64().min(MAX_LATENCY_WAIT_SECS));
    if !rate.is_finite() || rate <= 0.0 {
        return latency.as_secs_f64().clamp(0.0, max_wait);
    }
    let bias = if bias.is_finite() { bias } else { 0.0 };
    let buffered = latency.as_secs_f64() + f64::from(padding) / rate + bias;
    let buffered = if buffered.is_finite() && buffered > 0.0 { buffered.min(max_wait) } else { 0.0 };
    let (Some((position, frequency, qpc_100ns)), Some((qpc_now, qpc_freq))) = (reading, qpc) else {
        return buffered;
    };
    if frequency == 0 || qpc_freq <= 0 {
        return buffered;
    }
    let played = position as f64 / frequency as f64;
    let now_100ns = (i128::from(qpc_now) * 10_000_000) / i128::from(qpc_freq);
    let age = (now_100ns - i128::from(qpc_100ns)) as f64 / 1e7;
    let wait = written as f64 / rate - played - age;
    if (0.0..=buffered + POSITION_SLACK).contains(&wait) { wait.min(max_wait) } else { buffered }
}

#[cfg(test)]
#[path = "playout_tests.rs"]
mod tests;
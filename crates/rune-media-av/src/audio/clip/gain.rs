//! Zero-allocation steady-state, stream-frame-indexed gain envelopes (linear, exponential, and
//! exponential target decay) for [`AudioClipPlayer`](super::AudioClipPlayer).

use std::time::Duration;

/// Default linear de-click ramp duration applied to live
/// [`AudioClipPlayer::set_volume`](super::AudioClipPlayer::set_volume) and
/// [`AudioClipPlayer::set_muted`](super::AudioClipPlayer::set_muted) transitions while playing.
pub(super) const DEFAULT_DECLICK_RAMP: Duration = Duration::from_millis(5);

/// `-80 dBFS` floor used when mapping exponential ramps whose start or end gain is `0.0` (or
/// below `-80 dBFS`) so the curve stays perceptually logarithmic while still hitting exact `0.0`
/// endpoints with zero DC leak.
const EXP_FLOOR: f64 = 1e-4;

/// Minimum difference between floored endpoints before an exponential ramp falls back to linear
/// interpolation to avoid division-by-zero / catastrophic cancellation.
const EXP_LINEAR_EPS: f64 = 1e-9;

/// Requested curve shape and timing for a queued gain transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GainTransition {
    /// Linear amplitude interpolation over `Duration`.
    Linear(Duration),
    /// Perceptually constant dB/s exponential interpolation over `Duration`, mapped cleanly
    /// through a `-80 dBFS` floor so exact `0.0` endpoints work without DC leak.
    Exponential(Duration),
    /// Exponential RC approach `to + (from - to) * exp(-t / tau)` with time constant `Duration`,
    /// settling to exact `to` after `ceil(ln(1e6) * tau_frames)` frames (`-120 dBFS`).
    Target(Duration),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum GainCurve {
    Linear { ramp_frames: u64 },
    Exponential { ramp_frames: u64 },
    Target { tau_frames: f64, settle_frames: u64 },
}

impl GainCurve {
    fn total_frames(self) -> u64 {
        match self {
            Self::Linear { ramp_frames } | Self::Exponential { ramp_frames } => ramp_frames,
            Self::Target { settle_frames, .. } => settle_frames,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GainSegment {
    start_frame: u64,
    from_gain: f32,
    to_gain: f32,
    /// Number of curve steps already elapsed before `start_frame` (non-zero after rebasing an
    /// active non-linear curve to stream frame `0` during `Draining`, preserving exact curve
    /// continuity without restarting or re-approximating the segment).
    step_offset: u64,
    curve: GainCurve,
}

impl GainSegment {
    fn constant(start_frame: u64, gain: f32) -> Self {
        Self {
            start_frame,
            from_gain: gain,
            to_gain: gain,
            step_offset: 0,
            curve: GainCurve::Linear { ramp_frames: 0 },
        }
    }

    fn total_frames(self) -> u64 {
        self.curve.total_frames()
    }

    fn remaining_frames(self) -> u64 {
        self.total_frames().saturating_sub(self.step_offset)
    }

    fn settle_frame(self) -> u64 {
        self.start_frame.saturating_add(self.remaining_frames())
    }

    fn gain_at_step(self, step: u64) -> f32 {
        let total = self.total_frames();
        if total == 0 || self.from_gain == self.to_gain || step >= total {
            return self.to_gain;
        }
        if step == 0 {
            return self.from_gain;
        }
        let from = f64::from(self.from_gain);
        let to = f64::from(self.to_gain);
        match self.curve {
            GainCurve::Linear { ramp_frames } => {
                let t = (step as f64) / (ramp_frames as f64);
                (from + (to - from) * t) as f32
            }
            GainCurve::Exponential { ramp_frames } => {
                let t = (step as f64) / (ramp_frames as f64);
                let a = from.max(EXP_FLOOR);
                let b = to.max(EXP_FLOOR);
                if (b - a).abs() < EXP_LINEAR_EPS {
                    (from + (to - from) * t) as f32
                } else {
                    let ratio = b / a;
                    (from + (to - from) * (ratio.powf(t) - 1.0) / (ratio - 1.0)) as f32
                }
            }
            GainCurve::Target { tau_frames, .. } => {
                let decay = (-(step as f64) / tau_frames).exp();
                (to + (from - to) * decay) as f32
            }
        }
    }

    fn gain_at(self, stream_frame: u64) -> f32 {
        if self.remaining_frames() == 0 || self.from_gain == self.to_gain {
            return self.to_gain;
        }
        if stream_frame < self.start_frame {
            return self.gain_at_step(self.step_offset);
        }
        let step = self
            .step_offset
            .saturating_add(stream_frame - self.start_frame)
            .saturating_add(1);
        self.gain_at_step(step)
    }

    fn constant_gain_for_run(self, stream_start: u64, frames: usize) -> Option<f32> {
        let remaining = self.remaining_frames();
        if remaining == 0 || self.from_gain == self.to_gain {
            return Some(self.to_gain);
        }
        let stream_end = stream_start.saturating_add(frames as u64);
        if stream_end <= self.start_frame {
            return Some(self.gain_at_step(self.step_offset));
        }
        let ramp_end = self.start_frame.saturating_add(remaining);
        if stream_start >= ramp_end {
            return Some(self.to_gain);
        }
        None
    }
}

/// Independent piecewise gain timeline indexed by monotonic output stream frame.
#[derive(Clone, Debug, PartialEq)]
struct GainTrack {
    target: f32,
    /// Gain strictly preceding `segments[0].start_frame`, preserved across pruning and rebasing
    /// so querying `gain_before(heard)` at an unheard transition boundary (`start_frame == heard`)
    /// returns the true last audible gain rather than the unheard future snap.
    prior_gain: f32,
    segments: Vec<GainSegment>,
    pending: Option<GainTransition>,
}

impl GainTrack {
    fn new(initial: f32) -> Self {
        Self {
            target: initial,
            prior_gain: initial,
            segments: vec![GainSegment::constant(0, initial)],
            pending: None,
        }
    }

    fn target(&self) -> f32 {
        self.target
    }

    fn prune_before(&mut self, heard: u64) {
        let keep_from = self.segment_index_for(heard);
        if keep_from > 0 {
            let first_kept_start = self.segments[keep_from].start_frame;
            self.prior_gain = self.gain_before(first_kept_start);
            self.segments.drain(..keep_from);
        }
    }

    fn snap_to_target(&mut self) {
        let target = self.target;
        self.pending = None;
        self.prior_gain = target;
        self.segments.clear();
        self.segments.push(GainSegment::constant(0, target));
    }

    fn rebase_to_zero_from(&mut self, old_stream_frame: u64, sample_rate: u32) {
        let prior_before_rebase = self.gain_before(old_stream_frame);
        if let Some(transition) = self.pending.take() {
            let target = self.target;
            self.retarget_at(target, old_stream_frame, transition, sample_rate);
        }
        let idx = self.segment_index_for(old_stream_frame);
        let seg = self.segments[idx];
        let shifted_first = if seg.remaining_frames() == 0 || seg.from_gain == seg.to_gain {
            GainSegment::constant(0, seg.to_gain)
        } else if old_stream_frame <= seg.start_frame {
            GainSegment { start_frame: seg.start_frame - old_stream_frame, ..seg }
        } else {
            let elapsed = old_stream_frame - seg.start_frame;
            let new_offset = seg.step_offset.saturating_add(elapsed);
            if new_offset >= seg.total_frames() {
                GainSegment::constant(0, seg.to_gain)
            } else {
                GainSegment { start_frame: 0, step_offset: new_offset, ..seg }
            }
        };

        self.prior_gain = prior_before_rebase;
        if idx > 0 {
            self.segments.drain(..idx);
        }
        self.segments[0] = shifted_first;
        for later in &mut self.segments[1..] {
            later.start_frame = later.start_frame.saturating_sub(old_stream_frame);
        }
    }

    fn queue(&mut self, target: f32, transition: GainTransition, immediate: bool, heard: u64) {
        self.target = target;
        if immediate {
            self.snap_to_target();
            return;
        }
        self.prune_before(heard);
        self.segments.reserve(1);
        self.pending = Some(transition);
    }

    fn apply_pending(&mut self, stream_start: u64, sample_rate: u32) {
        let Some(transition) = self.pending.take() else {
            return;
        };
        let target = self.target;
        self.retarget_at(target, stream_start, transition, sample_rate);
    }

    fn retarget_at(
        &mut self,
        target: f32,
        anchor: u64,
        transition: GainTransition,
        sample_rate: u32,
    ) {
        let idx = self.segment_index_for(anchor);
        self.segments.truncate(idx + 1);

        let curve = transition_to_curve(transition, sample_rate);
        let next = if curve.total_frames() == 0 {
            GainSegment::constant(anchor, target)
        } else {
            let current = self.gain_before(anchor);
            if current == target {
                GainSegment::constant(anchor, target)
            } else {
                GainSegment {
                    start_frame: anchor,
                    from_gain: current,
                    to_gain: target,
                    step_offset: 0,
                    curve,
                }
            }
        };

        if let Some(last) = self.segments.last_mut()
            && last.start_frame == anchor
        {
            *last = next;
        } else {
            self.segments.push(next);
        }
    }

    fn segment_index_for(&self, stream_frame: u64) -> usize {
        self.segments.partition_point(|seg| seg.start_frame <= stream_frame).saturating_sub(1)
    }

    fn segment_and_limit(&self, cur_stream: u64, max_frames: usize) -> (GainSegment, usize) {
        if cur_stream < self.segments[0].start_frame {
            let limit = self.segments[0]
                .start_frame
                .saturating_sub(cur_stream)
                .min(max_frames as u64) as usize;
            return (GainSegment::constant(0, self.prior_gain), limit);
        }
        let idx = self.segment_index_for(cur_stream);
        let seg = self.segments[idx];
        let limit = if idx + 1 < self.segments.len() {
            self.segments[idx + 1]
                .start_frame
                .saturating_sub(cur_stream)
                .min(max_frames as u64) as usize
        } else {
            max_frames
        };
        (seg, limit)
    }

    fn gain_before(&self, anchor: u64) -> f32 {
        if anchor <= self.segments[0].start_frame {
            self.prior_gain
        } else {
            self.gain_at(anchor - 1)
        }
    }

    fn gain_at(&self, stream_frame: u64) -> f32 {
        if stream_frame < self.segments[0].start_frame {
            return self.prior_gain;
        }
        let idx = self.segment_index_for(stream_frame);
        self.segments[idx].gain_at(stream_frame)
    }
}

/// Deterministic per-sample gain envelope indexed by monotonic output stream frame.
///
/// Separates volume automation (`volume_track`) from mute de-clicking (`mute_track`) so volume
/// ramps always advance silently in `stream_frame` coordinates while muted and unmuting resumes
/// seamlessly at the true envelope level. Retains unheard segments ahead of `heard_frames()` so
/// pause/underrun rollbacks replay the exact historical envelope, and anchors live transitions at
/// the exact `stream_start` of the next render quantum without racing in-flight OS writes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct GainEnvelope {
    muted: bool,
    volume_track: GainTrack,
    mute_track: GainTrack,
}

impl GainEnvelope {
    /// Creates a settled gain envelope at the initial `(volume, muted)` state.
    pub(super) fn new(volume: f32, muted: bool) -> Self {
        let volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
        let mute_gain = if muted { 0.0 } else { 1.0 };
        Self {
            muted,
            volume_track: GainTrack::new(volume),
            mute_track: GainTrack::new(mute_gain),
        }
    }

    pub(super) fn volume(&self) -> f32 {
        self.volume_track.target()
    }

    pub(super) fn muted(&self) -> bool {
        self.muted
    }

    /// Current heard gain of the volume envelope track in `0.0..=1.0`, independent of mute state.
    pub(super) fn envelope_gain_at(&self, heard: u64) -> f32 {
        self.volume_track.gain_before(heard)
    }

    /// Current heard effective output gain in `0.0..=1.0` (`envelope_gain * mute_gain`).
    pub(super) fn effective_gain_at(&self, heard: u64) -> f32 {
        let mute = self.mute_track.gain_before(heard);
        if mute == 0.0 {
            0.0
        } else {
            let vol = self.volume_track.gain_before(heard);
            if mute == 1.0 { vol } else { vol * mute }
        }
    }

    /// Prunes historical segments strictly behind `heard` on both tracks, always keeping the
    /// segment covering `heard` and all later unheard segments.
    pub(super) fn prune_before(&mut self, heard: u64) {
        self.volume_track.prune_before(heard);
        self.mute_track.prune_before(heard);
    }

    /// Snaps both tracks immediately to their targets (used when flushing / resetting the output
    /// stream frame index back to `0` on `stop`, `seek_frame`, or restart from `Ended`).
    pub(super) fn snap_to_target(&mut self) {
        self.volume_track.snap_to_target();
        self.mute_track.snap_to_target();
    }

    /// Rebases both tracks so `old_stream_frame` maps to stream frame `0` (used when a live rate
    /// change during `Draining` flushes unheard device audio and restarts from the heard frame),
    /// preserving any active or queued fade seamlessly without clicking.
    pub(super) fn rebase_to_zero_from(&mut self, old_stream_frame: u64, sample_rate: u32) {
        self.volume_track.rebase_to_zero_from(old_stream_frame, sample_rate);
        self.mute_track.rebase_to_zero_from(old_stream_frame, sample_rate);
    }

    /// Updates linear volume target in `0.0..=1.0` (ignoring non-finite values).
    ///
    /// Always updates `volume_track` even while muted so active volume ramps advance silently in
    /// `stream_frame` coordinates. When `immediate` is `true` (paused / ended), snaps `volume_track`
    /// synchronously so a subsequent `play(); set_volume_ramped(...)` ramps from the snapped level;
    /// otherwise queues the transition to anchor at the next render quantum's `stream_start` with
    /// capacity pre-reserved on the caller thread.
    pub(super) fn queue_volume(
        &mut self,
        volume: f32,
        transition: GainTransition,
        immediate: bool,
        heard: u64,
    ) {
        if !volume.is_finite() {
            return;
        }
        self.volume_track.queue(volume.clamp(0.0, 1.0), transition, immediate, heard);
    }

    /// Updates mute state on the independent mute track, snapping synchronously when `immediate`
    /// is `true` (paused / ended) or queueing a linear de-click transition to anchor at the next
    /// render quantum's `stream_start`.
    pub(super) fn queue_muted(
        &mut self,
        muted: bool,
        duration: Duration,
        immediate: bool,
        heard: u64,
    ) {
        if self.muted == muted {
            if immediate {
                self.mute_track.snap_to_target();
            }
            return;
        }
        self.muted = muted;
        let target = if muted { 0.0 } else { 1.0 };
        self.mute_track.queue(target, GainTransition::Linear(duration), immediate, heard);
    }

    /// Commits any queued volume and mute transitions at the exact `stream_start` of the current
    /// render quantum.
    pub(super) fn apply_pending(&mut self, stream_start: u64, sample_rate: u32) {
        self.volume_track.apply_pending(stream_start, sample_rate);
        self.mute_track.apply_pending(stream_start, sample_rate);
    }

    /// Applies the combined volume and mute gain tracks in place to `frames` interleaved output
    /// frames starting at `stream_start`, crossing any historical segment boundaries cleanly on
    /// rollback and bulk-zeroing settled muted runs in `O(1)`.
    pub(super) fn apply_frames(
        &self,
        dst: &mut [f32],
        stream_start: u64,
        frames: usize,
        channels: usize,
    ) {
        if frames == 0 || channels == 0 {
            return;
        }
        let mut offset = 0usize;
        while offset < frames {
            let cur_stream = stream_start.saturating_add(offset as u64);
            let remaining = frames - offset;
            let (mute_seg, mut mute_limit) = self.mute_track.segment_and_limit(cur_stream, remaining);
            if mute_limit == 0 {
                break;
            }

            // Check settled mute FIRST: bulk-zero straight through to the next mute boundary in
            // O(1) without splitting on or scanning volume_track segment boundaries.
            if mute_seg.constant_gain_for_run(cur_stream, mute_limit) == Some(0.0) {
                let start = offset * channels;
                let end = (offset + mute_limit) * channels;
                dst[start..end].fill(0.0);
                offset += mute_limit;
                continue;
            }

            // If an active mute-out ramp settles to 0.0 mid-run, cap the active portion at its
            // settle frame so the settled muted tail immediately hits the O(1) bulk-zero path.
            let mute_settle = mute_seg.settle_frame();
            if mute_seg.to_gain == 0.0 && cur_stream < mute_settle {
                let until_settle =
                    mute_settle.saturating_sub(cur_stream).min(mute_limit as u64) as usize;
                if until_settle > 0 && until_settle < mute_limit {
                    mute_limit = until_settle;
                }
            }

            let (vol_seg, vol_limit) = self.volume_track.segment_and_limit(cur_stream, mute_limit);
            let run = mute_limit.min(vol_limit);
            if run == 0 {
                break;
            }
            let start = offset * channels;
            let end = (offset + run) * channels;
            apply_joint_run(vol_seg, mute_seg, &mut dst[start..end], cur_stream, run, channels);
            offset += run;
        }
    }
}

fn apply_joint_run(
    vol_seg: GainSegment,
    mute_seg: GainSegment,
    slice: &mut [f32],
    stream_start: u64,
    frames: usize,
    channels: usize,
) {
    let vol_const = vol_seg.constant_gain_for_run(stream_start, frames);
    let mute_const = mute_seg.constant_gain_for_run(stream_start, frames);

    // Bulk-zero O(1) fast path whenever either track is identically 0.0 across the run
    // (including while muted with an active volume ramp advancing silently in the background).
    if mute_const == Some(0.0) || vol_const == Some(0.0) {
        slice.fill(0.0);
        return;
    }

    match (vol_const, mute_const) {
        (Some(v), Some(m)) => {
            let gain = v * m;
            if gain == 1.0 {
                return;
            }
            if gain == 0.0 {
                slice.fill(0.0);
                return;
            }
            for s in slice {
                *s *= gain;
            }
        }
        (None, Some(m)) => {
            for i in 0..frames {
                let v = vol_seg.gain_at(stream_start.saturating_add(i as u64));
                let gain = if m == 1.0 { v } else { v * m };
                scale_frame(&mut slice[i * channels..(i + 1) * channels], gain);
            }
        }
        (Some(v), None) => {
            for i in 0..frames {
                let m = mute_seg.gain_at(stream_start.saturating_add(i as u64));
                let gain = if v == 1.0 { m } else { v * m };
                scale_frame(&mut slice[i * channels..(i + 1) * channels], gain);
            }
        }
        (None, None) => {
            for i in 0..frames {
                let frame = stream_start.saturating_add(i as u64);
                let gain = vol_seg.gain_at(frame) * mute_seg.gain_at(frame);
                scale_frame(&mut slice[i * channels..(i + 1) * channels], gain);
            }
        }
    }
}

#[inline]
fn scale_frame(frame: &mut [f32], gain: f32) {
    if gain == 0.0 {
        frame.fill(0.0);
    } else if gain != 1.0 {
        for s in frame {
            *s *= gain;
        }
    }
}

fn transition_to_curve(transition: GainTransition, sample_rate: u32) -> GainCurve {
    match transition {
        GainTransition::Linear(duration) => {
            GainCurve::Linear { ramp_frames: duration_to_frames(duration, sample_rate) }
        }
        GainTransition::Exponential(duration) => {
            GainCurve::Exponential { ramp_frames: duration_to_frames(duration, sample_rate) }
        }
        GainTransition::Target(time_constant) => {
            if time_constant.is_zero() || sample_rate == 0 {
                GainCurve::Linear { ramp_frames: 0 }
            } else {
                let tau_frames = time_constant.as_secs_f64() * f64::from(sample_rate);
                let settle_frames = target_settle_frames(tau_frames);
                if settle_frames == 0 {
                    GainCurve::Linear { ramp_frames: 0 }
                } else {
                    GainCurve::Target { tau_frames, settle_frames }
                }
            }
        }
    }
}

fn duration_to_frames(duration: Duration, sample_rate: u32) -> u64 {
    if duration.is_zero() || sample_rate == 0 {
        return 0;
    }
    let frames = duration.as_nanos().saturating_mul(u128::from(sample_rate)) / 1_000_000_000;
    frames.clamp(1, u128::from(u64::MAX)) as u64
}

fn target_settle_frames(tau_frames: f64) -> u64 {
    if !tau_frames.is_finite() || tau_frames <= 0.0 {
        return 0;
    }
    let settle = (1_000_000.0_f64.ln() * tau_frames).ceil();
    if !settle.is_finite() || settle >= (u64::MAX as f64) {
        u64::MAX
    } else {
        (settle as u64).max(1)
    }
}

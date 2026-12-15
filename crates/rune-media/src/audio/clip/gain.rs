//! Zero-allocation steady-state, stream-frame-indexed linear gain ramping for
//! [`AudioClipPlayer`](super::AudioClipPlayer).

use std::time::Duration;

/// Default linear de-click ramp duration applied to live
/// [`AudioClipPlayer::set_volume`](super::AudioClipPlayer::set_volume) and
/// [`AudioClipPlayer::set_muted`](super::AudioClipPlayer::set_muted) transitions while playing.
pub(super) const DEFAULT_DECLICK_RAMP: Duration = Duration::from_millis(5);

#[derive(Clone, Copy, Debug, PartialEq)]
struct GainSegment {
    start_frame: u64,
    from_gain: f32,
    to_gain: f32,
    ramp_frames: u64,
}

impl GainSegment {
    fn gain_at(self, stream_frame: u64) -> f32 {
        if self.ramp_frames == 0 || self.from_gain == self.to_gain {
            return self.to_gain;
        }
        if stream_frame < self.start_frame {
            return self.from_gain;
        }
        let step = (stream_frame - self.start_frame).saturating_add(1);
        if step >= self.ramp_frames {
            return self.to_gain;
        }
        let t = (step as f64) / (self.ramp_frames as f64);
        let from = f64::from(self.from_gain);
        let to = f64::from(self.to_gain);
        (from + (to - from) * t) as f32
    }

    fn apply_run(self, slice: &mut [f32], stream_start: u64, frames: usize, channels: usize) {
        let ramp_end = self.start_frame.saturating_add(self.ramp_frames);
        let stream_end = stream_start.saturating_add(frames as u64);
        let constant_gain = if self.ramp_frames == 0 || self.from_gain == self.to_gain {
            Some(self.to_gain)
        } else if stream_end <= self.start_frame {
            Some(self.from_gain)
        } else if stream_start >= ramp_end {
            Some(self.to_gain)
        } else {
            None
        };

        if let Some(gain) = constant_gain {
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
            return;
        }

        for i in 0..frames {
            let gain = self.gain_at(stream_start.saturating_add(i as u64));
            let off = i * channels;
            if gain == 0.0 {
                slice[off..off + channels].fill(0.0);
            } else if gain != 1.0 {
                for s in &mut slice[off..off + channels] {
                    *s *= gain;
                }
            }
        }
    }
}

/// Deterministic per-sample linear gain envelope indexed by monotonic output stream frame.
///
/// Retains unheard gain segments strictly ahead of `heard_frames()` so pause/underrun rollbacks
/// across rapid live retargets replay the exact historical envelope, and queues live transitions
/// so they anchor at the exact `stream_start` of the next render quantum without racing in-flight
/// OS writes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct GainEnvelope {
    volume: f32,
    muted: bool,
    segments: Vec<GainSegment>,
    pending: Option<Duration>,
}

impl GainEnvelope {
    /// Creates a settled gain envelope at the initial `(volume, muted)` state.
    pub(super) fn new(volume: f32, muted: bool) -> Self {
        let volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
        let gain = if muted { 0.0 } else { volume };
        Self {
            volume,
            muted,
            segments: vec![GainSegment {
                start_frame: 0,
                from_gain: gain,
                to_gain: gain,
                ramp_frames: 0,
            }],
            pending: None,
        }
    }

    pub(super) fn volume(&self) -> f32 {
        self.volume
    }

    pub(super) fn muted(&self) -> bool {
        self.muted
    }

    fn effective_target(&self) -> f32 {
        if self.muted { 0.0 } else { self.volume }
    }

    /// Prunes historical segments strictly behind `heard`, always keeping the segment covering
    /// `heard` and all later unheard segments.
    pub(super) fn prune_before(&mut self, heard: u64) {
        let mut keep_from = 0usize;
        for (i, seg) in self.segments.iter().enumerate() {
            if seg.start_frame <= heard {
                keep_from = i;
            } else {
                break;
            }
        }
        if keep_from > 0 {
            self.segments.drain(..keep_from);
        }
    }

    /// Snaps the envelope immediately to its effective target gain (used when flushing / resetting
    /// the output stream frame index back to `0` on `stop`, `seek_frame`, or restart from `Ended`).
    pub(super) fn snap_to_target(&mut self) {
        let target = self.effective_target();
        self.pending = None;
        self.segments.clear();
        self.segments.push(GainSegment {
            start_frame: 0,
            from_gain: target,
            to_gain: target,
            ramp_frames: 0,
        });
    }

    /// Rebases the gain timeline so `old_stream_frame` maps to stream frame `0` (used when a live
    /// rate change during `Draining` flushes unheard device audio and restarts from the heard
    /// frame), preserving any active or queued fade seamlessly without clicking.
    pub(super) fn rebase_to_zero_from(&mut self, old_stream_frame: u64, sample_rate: u32) {
        if let Some(duration) = self.pending.take() {
            let target = self.effective_target();
            self.retarget_at(target, old_stream_frame, duration, sample_rate);
        }
        let idx = self.segment_index_for(old_stream_frame);
        let seg = self.segments[idx];
        let shifted_first = if seg.ramp_frames == 0 || seg.from_gain == seg.to_gain {
            GainSegment {
                start_frame: 0,
                from_gain: seg.to_gain,
                to_gain: seg.to_gain,
                ramp_frames: 0,
            }
        } else if old_stream_frame <= seg.start_frame {
            GainSegment {
                start_frame: seg.start_frame - old_stream_frame,
                from_gain: seg.from_gain,
                to_gain: seg.to_gain,
                ramp_frames: seg.ramp_frames,
            }
        } else {
            let elapsed = old_stream_frame - seg.start_frame;
            if elapsed >= seg.ramp_frames {
                GainSegment {
                    start_frame: 0,
                    from_gain: seg.to_gain,
                    to_gain: seg.to_gain,
                    ramp_frames: 0,
                }
            } else {
                GainSegment {
                    start_frame: 0,
                    from_gain: seg.gain_at(old_stream_frame - 1),
                    to_gain: seg.to_gain,
                    ramp_frames: seg.ramp_frames - elapsed,
                }
            }
        };

        if idx > 0 {
            self.segments.drain(..idx);
        }
        self.segments[0] = shifted_first;
        for later in &mut self.segments[1..] {
            later.start_frame = later.start_frame.saturating_sub(old_stream_frame);
        }
    }

    /// Updates linear volume gain in `0.0..=1.0` (ignoring non-finite values).
    ///
    /// When `immediate` is `true` (paused / ended), applies synchronously to the active gain
    /// envelope so a subsequent `play(); set_volume_ramped(...)` before the first callback ramps
    /// from the snapped level rather than overwriting it. Otherwise queues the transition to
    /// anchor at the next render quantum's `stream_start` with capacity pre-reserved on the caller
    /// thread.
    pub(super) fn queue_volume(
        &mut self,
        volume: f32,
        duration: Duration,
        immediate: bool,
        heard: u64,
    ) {
        if !volume.is_finite() {
            return;
        }
        self.volume = volume.clamp(0.0, 1.0);
        if self.muted {
            return;
        }
        if immediate {
            self.snap_to_target();
            return;
        }
        self.prune_before(heard);
        self.segments.reserve(1);
        self.pending = Some(duration);
    }

    /// Updates mute state, snapping synchronously when `immediate` is `true` (paused / ended) or
    /// queueing a live transition to anchor at the next render quantum's `stream_start`.
    pub(super) fn queue_muted(
        &mut self,
        muted: bool,
        duration: Duration,
        immediate: bool,
        heard: u64,
    ) {
        if self.muted == muted {
            return;
        }
        self.muted = muted;
        if immediate {
            self.snap_to_target();
            return;
        }
        self.prune_before(heard);
        self.segments.reserve(1);
        self.pending = Some(duration);
    }

    /// Commits any queued volume/mute transition at the exact `stream_start` of the current render
    /// quantum.
    pub(super) fn apply_pending(&mut self, stream_start: u64, sample_rate: u32) {
        let Some(duration) = self.pending.take() else {
            return;
        };
        let target = self.effective_target();
        self.retarget_at(target, stream_start, duration, sample_rate);
    }

    fn retarget_at(&mut self, target: f32, anchor: u64, duration: Duration, sample_rate: u32) {
        let idx = self.segment_index_for(anchor);
        self.segments.truncate(idx + 1);

        let ramp_frames = duration_to_frames(duration, sample_rate);
        let next = if ramp_frames == 0 {
            GainSegment {
                start_frame: anchor,
                from_gain: target,
                to_gain: target,
                ramp_frames: 0,
            }
        } else {
            let current = self.gain_before(anchor);
            if current == target {
                GainSegment {
                    start_frame: anchor,
                    from_gain: target,
                    to_gain: target,
                    ramp_frames: 0,
                }
            } else {
                GainSegment {
                    start_frame: anchor,
                    from_gain: current,
                    to_gain: target,
                    ramp_frames,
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
        let mut idx = 0usize;
        for (i, seg) in self.segments.iter().enumerate().skip(1) {
            if seg.start_frame <= stream_frame {
                idx = i;
            } else {
                break;
            }
        }
        idx
    }

    fn gain_before(&self, anchor: u64) -> f32 {
        if anchor == 0 {
            self.segments[0].from_gain
        } else {
            self.gain_at(anchor - 1)
        }
    }

    fn gain_at(&self, stream_frame: u64) -> f32 {
        let idx = self.segment_index_for(stream_frame);
        self.segments[idx].gain_at(stream_frame)
    }

    /// Applies the gain envelope in place to `frames` interleaved output frames starting at
    /// `stream_start`, crossing any historical segment boundaries cleanly on rollback.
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
            let idx = self.segment_index_for(cur_stream);
            let seg = self.segments[idx];
            let seg_limit = if idx + 1 < self.segments.len() {
                self.segments[idx + 1]
                    .start_frame
                    .saturating_sub(cur_stream)
                    .min(usize::MAX as u64) as usize
            } else {
                frames - offset
            };
            let run = (frames - offset).min(seg_limit);
            if run == 0 {
                break;
            }
            let start = offset * channels;
            let end = (offset + run) * channels;
            seg.apply_run(&mut dst[start..end], cur_stream, run, channels);
            offset += run;
        }
    }
}

fn duration_to_frames(duration: Duration, sample_rate: u32) -> u64 {
    if duration.is_zero() || sample_rate == 0 {
        return 0;
    }
    let frames =
        duration.as_nanos().saturating_mul(u128::from(sample_rate)) / 1_000_000_000;
    frames.clamp(1, u128::from(u64::MAX)) as u64
}

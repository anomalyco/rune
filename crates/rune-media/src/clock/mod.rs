//! Rational frame clock (`fps_num / fps_den`) with audio-slaved realtime playback and
//! deterministic integer-stepped seek barriers.
//!
//! Nonlinear video editors, contact-sheet builders, and deterministic exporters require exact
//! integer-ratio timing so fractional NTSC rates (`24000 / 1001`, `30000 / 1001`) never drift:
//!
//! - **Realtime mode ([`ClockMode::Realtime`]):** slaves video frame selection directly to the
//!   audio clock (`frame = floor(audio_time * fps_num / fps_den)`). Under load, intermediate video
//!   frames are dropped rather than stretching or drifting audio, keeping A/V offset strictly
//!   within `[0, 1 frame)` over arbitrary playback durations.
//! - **Stepped mode ([`ClockMode::Stepped`]):** steps and seeks by exact signed integer
//!   [`FrameIndex`] values, issuing a [`FrameBarrier`] and [`SeekReceipt`] per seek so callers
//!   wait until all active video decoders, images, and fonts for frame `f` have settled.

mod barrier;
mod rational;
#[cfg(test)]
mod rational_tests;
#[cfg(test)]
mod tests;

pub use barrier::BarrierFailure;
pub use barrier::BarrierStatus;
pub use barrier::FrameBarrier;
pub use barrier::ReadinessKind;
pub use barrier::ReadinessToken;
pub use barrier::SeekReceipt;
pub use barrier::TokenResolution;
pub use rational::AudioPosition;
pub use rational::FrameIndex;
pub use rational::FrameRate;
pub use rational::RationalTime;
#[doc(hidden)]
pub use rational::frames_to_duration;

use std::fmt;
use std::time::Duration;

/// Operating mode of a [`FrameClock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClockMode {
    /// Video frame selection slaved to an external audio playback clock.
    Realtime,
    /// Deterministic integer frame stepping with a per-seek readiness barrier.
    Stepped,
}

impl fmt::Display for ClockMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Realtime => f.write_str("realtime"),
            Self::Stepped => f.write_str("stepped"),
        }
    }
}

/// Error returned when a [`FrameClock`] operation cannot run in the current mode or with the
/// supplied timing inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClockError {
    /// The called operation requires a different [`ClockMode`].
    WrongMode {
        /// Mode required by the operation.
        expected: ClockMode,
        /// Mode currently active on the clock.
        actual: ClockMode,
    },
    /// Audio sample rate was zero.
    ZeroSampleRate,
    /// Rational timestamp arithmetic overflowed 128-bit bounds.
    TimeOverflow,
}

impl fmt::Display for ClockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongMode { expected, actual } => {
                write!(
                    f,
                    "frame clock is in {actual} mode, but operation requires {expected} mode"
                )
            }
            Self::ZeroSampleRate => f.write_str("audio sample rate must be non-zero"),
            Self::TimeOverflow => f.write_str("rational time arithmetic overflowed"),
        }
    }
}

impl std::error::Error for ClockError {}

/// Video frame selection produced by synchronizing a realtime [`FrameClock`] against the audio
/// clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RealtimeStep {
    /// Selected integer video frame index.
    pub frame: FrameIndex,
    /// Exact rational presentation timestamp of [`frame`](Self::frame).
    pub presentation_time: RationalTime,
    /// Audio clock timestamp supplied to this synchronization step.
    pub audio_time: RationalTime,
    /// Exact A/V phase offset (`media_time - presentation_time`), always in
    /// `[0, frame_duration)` for drift-free audio-slaved playback.
    pub av_offset: RationalTime,
    /// Number of intermediate video frames dropped on this step to remain locked to audio.
    pub dropped_frames: u64,
    /// Cumulative video frames dropped since entering realtime mode.
    pub total_dropped_frames: u64,
    /// `true` when [`frame`](Self::frame) differs from the previously selected frame (or this is
    /// the first sync after entering realtime mode).
    pub frame_changed: bool,
}

#[derive(Clone, Debug)]
enum ClockState {
    Realtime {
        origin_frame: FrameIndex,
        origin_audio: RationalTime,
        last_frame: Option<FrameIndex>,
        last_audio: RationalTime,
        total_dropped_frames: u64,
    },
    Stepped {
        barrier: FrameBarrier,
    },
}

/// Rational timeline frame clock supporting both audio-slaved realtime playback and deterministic
/// integer-stepped seeking.
#[derive(Clone, Debug)]
pub struct FrameClock {
    rate: FrameRate,
    next_generation: u64,
    state: ClockState,
}

impl FrameClock {
    /// Creates a new clock in [`ClockMode::Realtime`] anchored at frame `0` and audio time `0`.
    #[must_use]
    pub const fn realtime(rate: FrameRate) -> Self {
        Self {
            rate,
            next_generation: 1,
            state: ClockState::Realtime {
                origin_frame: FrameIndex::ZERO,
                origin_audio: RationalTime::ZERO,
                last_frame: None,
                last_audio: RationalTime::ZERO,
                total_dropped_frames: 0,
            },
        }
    }

    /// Creates a new clock in [`ClockMode::Realtime`] anchored at `origin_frame` when the audio
    /// clock reads `origin_audio`.
    #[must_use]
    pub const fn realtime_anchored(
        rate: FrameRate,
        origin_frame: FrameIndex,
        origin_audio: RationalTime,
    ) -> Self {
        Self {
            rate,
            next_generation: 1,
            state: ClockState::Realtime {
                origin_frame,
                origin_audio,
                last_frame: None,
                last_audio: origin_audio,
                total_dropped_frames: 0,
            },
        }
    }

    /// Creates a new clock in [`ClockMode::Stepped`] positioned at frame `0`.
    #[must_use]
    pub const fn stepped(rate: FrameRate) -> Self {
        Self::stepped_at(rate, FrameIndex::ZERO)
    }

    /// Creates a new clock in [`ClockMode::Stepped`] positioned at `frame`.
    #[must_use]
    pub const fn stepped_at(rate: FrameRate, frame: FrameIndex) -> Self {
        let presentation_time = rate.frame_time(frame);
        Self {
            rate,
            next_generation: 2,
            state: ClockState::Stepped {
                barrier: FrameBarrier::new(frame, presentation_time, 1),
            },
        }
    }

    /// Exact rational frame rate of this clock.
    #[must_use]
    pub const fn rate(&self) -> FrameRate {
        self.rate
    }

    /// Current operating mode.
    #[must_use]
    pub const fn mode(&self) -> ClockMode {
        match &self.state {
            ClockState::Realtime { .. } => ClockMode::Realtime,
            ClockState::Stepped { .. } => ClockMode::Stepped,
        }
    }

    /// Current integer frame index.
    #[must_use]
    pub const fn current_frame(&self) -> FrameIndex {
        match &self.state {
            ClockState::Realtime {
                origin_frame,
                last_frame,
                ..
            } => match *last_frame {
                Some(frame) => frame,
                None => *origin_frame,
            },
            ClockState::Stepped { barrier } => barrier.frame(),
        }
    }

    /// Exact rational presentation timestamp of [`current_frame`](Self::current_frame).
    #[must_use]
    pub const fn presentation_time(&self) -> RationalTime {
        self.rate.frame_time(self.current_frame())
    }

    /// Cumulative video frames dropped while in [`ClockMode::Realtime`] (always `0` in stepped
    /// mode).
    #[must_use]
    pub const fn total_dropped_frames(&self) -> u64 {
        match &self.state {
            ClockState::Realtime {
                total_dropped_frames,
                ..
            } => *total_dropped_frames,
            ClockState::Stepped { .. } => 0,
        }
    }

    /// Switches the clock into [`ClockMode::Realtime`], anchoring `origin_frame` to
    /// `origin_audio` and resetting the dropped-frame counter.
    pub fn enter_realtime(&mut self, origin_frame: FrameIndex, origin_audio: RationalTime) {
        self.state = ClockState::Realtime {
            origin_frame,
            origin_audio,
            last_frame: None,
            last_audio: origin_audio,
            total_dropped_frames: 0,
        };
    }

    /// Switches into [`ClockMode::Realtime`] starting from [`current_frame`](Self::current_frame)
    /// at `origin_audio`.
    pub fn enter_realtime_from_current(&mut self, origin_audio: RationalTime) {
        self.enter_realtime(self.current_frame(), origin_audio);
    }

    /// Switches the clock into [`ClockMode::Stepped`] at `frame`, creating a fresh
    /// [`FrameBarrier`] with a new monotonic generation.
    #[must_use]
    pub fn enter_stepped(&mut self, frame: FrameIndex) -> SeekReceipt {
        let generation = self.alloc_generation();
        let presentation_time = self.rate.frame_time(frame);
        let barrier = FrameBarrier::new(frame, presentation_time, generation);
        let receipt = barrier.receipt();
        self.state = ClockState::Stepped { barrier };
        receipt
    }

    /// Switches into [`ClockMode::Stepped`] at [`current_frame`](Self::current_frame).
    #[must_use]
    pub fn enter_stepped_at_current(&mut self) -> SeekReceipt {
        self.enter_stepped(self.current_frame())
    }

    /// Updates the clock's [`FrameRate`] while preserving [`current_frame`](Self::current_frame).
    ///
    /// In [`ClockMode::Stepped`], this supersedes the active barrier with a fresh generation so
    /// frames decoded at the old rate cannot satisfy the new timestamp.
    pub fn set_rate(&mut self, rate: FrameRate) {
        self.rate = rate;
        let current = self.current_frame();
        match &mut self.state {
            ClockState::Realtime {
                origin_frame,
                origin_audio,
                last_frame,
                last_audio,
                ..
            } => {
                *origin_frame = current;
                *origin_audio = *last_audio;
                *last_frame = None;
            }
            ClockState::Stepped { barrier } => {
                let generation = self.next_generation;
                self.next_generation = self.next_generation.saturating_add(1);
                let presentation_time = rate.frame_time(current);
                *barrier = FrameBarrier::new(current, presentation_time, generation);
            }
        }
    }

    /// Slaves video frame selection to an exact [`RationalTime`] audio clock reading.
    ///
    /// Computes `frame = origin_frame + floor((audio_time - origin_audio) * fps_num / fps_den)`.
    /// When the audio clock has advanced by more than one video frame since the previous sync,
    /// intermediate video frames are dropped instead of drifting audio.
    pub fn sync_audio(&mut self, audio_time: RationalTime) -> Result<RealtimeStep, ClockError> {
        let rate = self.rate;
        let ClockState::Realtime {
            origin_frame,
            origin_audio,
            last_frame,
            last_audio,
            total_dropped_frames,
        } = &mut self.state
        else {
            return Err(ClockError::WrongMode {
                expected: ClockMode::Realtime,
                actual: ClockMode::Stepped,
            });
        };

        let delta_audio = audio_time
            .checked_sub(*origin_audio)
            .ok_or(ClockError::TimeOverflow)?;
        let delta_frames = rate.frame_at_time(delta_audio);
        let frame = origin_frame.saturating_add(delta_frames.get());
        let presentation_time = rate.frame_time(frame);
        let delta_frame_time = rate.frame_time(delta_frames);
        let av_offset = delta_audio
            .checked_sub(delta_frame_time)
            .ok_or(ClockError::TimeOverflow)?;

        let (dropped_frames, frame_changed) = match *last_frame {
            None => (0, true),
            Some(prev) => {
                if frame == prev {
                    (0, false)
                } else if frame > prev {
                    let span = frame.diff(prev) as u128;
                    let dropped = (span - 1).min(u64::MAX as u128) as u64;
                    (dropped, true)
                } else {
                    (0, true)
                }
            }
        };

        *total_dropped_frames = total_dropped_frames.saturating_add(dropped_frames);
        *last_frame = Some(frame);
        *last_audio = audio_time;

        Ok(RealtimeStep {
            frame,
            presentation_time,
            audio_time,
            av_offset,
            dropped_frames,
            total_dropped_frames: *total_dropped_frames,
            frame_changed,
        })
    }

    /// Slaves video frame selection to an audio playback [`Duration`].
    pub fn sync_audio_duration(&mut self, audio_time: Duration) -> Result<RealtimeStep, ClockError> {
        self.sync_audio(RationalTime::from_duration(audio_time))
    }

    /// Slaves video frame selection to an exact audio sample counter and sample rate
    /// (`samples / sample_rate` seconds), avoiding nanosecond rounding.
    pub fn sync_audio_samples(
        &mut self,
        samples: u64,
        sample_rate: u32,
    ) -> Result<RealtimeStep, ClockError> {
        let time =
            RationalTime::from_audio_samples(samples, sample_rate).ok_or(ClockError::ZeroSampleRate)?;
        self.sync_audio(time)
    }

    /// Slaves video frame selection directly to an [`AudioPosition`] snapshot.
    pub fn sync_audio_position(&mut self, pos: AudioPosition) -> Result<RealtimeStep, ClockError> {
        self.sync_audio(RationalTime::from_audio_position(pos))
    }

    /// Seeks deterministically to an exact integer `target` frame in [`ClockMode::Stepped`],
    /// superseding any previous barrier with a new monotonic generation.
    pub fn seek_frame(&mut self, target: FrameIndex) -> Result<SeekReceipt, ClockError> {
        if !matches!(self.state, ClockState::Stepped { .. }) {
            return Err(ClockError::WrongMode {
                expected: ClockMode::Stepped,
                actual: ClockMode::Realtime,
            });
        }
        let generation = self.alloc_generation();
        let presentation_time = self.rate.frame_time(target);
        let barrier = FrameBarrier::new(target, presentation_time, generation);
        let receipt = barrier.receipt();
        self.state = ClockState::Stepped { barrier };
        Ok(receipt)
    }

    /// Steps by a signed integer `delta` frames from [`current_frame`](Self::current_frame) in
    /// [`ClockMode::Stepped`] (saturating on `i64` bounds).
    pub fn step_by(&mut self, delta: i64) -> Result<SeekReceipt, ClockError> {
        let target = self.current_frame().saturating_add(delta);
        self.seek_frame(target)
    }

    /// Steps forward by `+1` frame in [`ClockMode::Stepped`].
    pub fn step_next(&mut self) -> Result<SeekReceipt, ClockError> {
        self.step_by(1)
    }

    /// Steps backward by `-1` frame in [`ClockMode::Stepped`].
    pub fn step_prev(&mut self) -> Result<SeekReceipt, ClockError> {
        self.step_by(-1)
    }

    /// Active [`FrameBarrier`] when in [`ClockMode::Stepped`], or `None` in realtime mode.
    #[must_use]
    pub const fn barrier(&self) -> Option<&FrameBarrier> {
        match &self.state {
            ClockState::Stepped { barrier } => Some(barrier),
            ClockState::Realtime { .. } => None,
        }
    }

    /// Active [`SeekReceipt`] when in [`ClockMode::Stepped`], or `None` in realtime mode.
    #[must_use]
    pub const fn receipt(&self) -> Option<SeekReceipt> {
        match &self.state {
            ClockState::Stepped { barrier } => Some(barrier.receipt()),
            ClockState::Realtime { .. } => None,
        }
    }

    /// Current [`BarrierStatus`] when in [`ClockMode::Stepped`], or `None` in realtime mode.
    #[must_use]
    pub const fn barrier_status(&self) -> Option<BarrierStatus> {
        match &self.state {
            ClockState::Stepped { barrier } => Some(barrier.status()),
            ClockState::Realtime { .. } => None,
        }
    }

    /// Registers a decoder, image, or font resource on the active stepped [`FrameBarrier`].
    pub fn register_readiness(&mut self, kind: ReadinessKind) -> Result<ReadinessToken, ClockError> {
        match &mut self.state {
            ClockState::Stepped { barrier } => Ok(barrier.register(kind)),
            ClockState::Realtime { .. } => Err(ClockError::WrongMode {
                expected: ClockMode::Stepped,
                actual: ClockMode::Realtime,
            }),
        }
    }

    /// Registers multiple resources on the active stepped [`FrameBarrier`].
    pub fn register_readiness_many(
        &mut self,
        kinds: &[ReadinessKind],
    ) -> Result<Vec<ReadinessToken>, ClockError> {
        match &mut self.state {
            ClockState::Stepped { barrier } => Ok(barrier.register_many(kinds)),
            ClockState::Realtime { .. } => Err(ClockError::WrongMode {
                expected: ClockMode::Stepped,
                actual: ClockMode::Realtime,
            }),
        }
    }

    /// Reports a [`ReadinessToken`] as ready on the active stepped [`FrameBarrier`].
    pub fn mark_ready(&mut self, token: ReadinessToken) -> Result<TokenResolution, ClockError> {
        match &mut self.state {
            ClockState::Stepped { barrier } => Ok(barrier.mark_ready(token)),
            ClockState::Realtime { .. } => Err(ClockError::WrongMode {
                expected: ClockMode::Stepped,
                actual: ClockMode::Realtime,
            }),
        }
    }

    /// Reports a [`ReadinessToken`] as failed on the active stepped [`FrameBarrier`].
    pub fn mark_failed(
        &mut self,
        token: ReadinessToken,
        reason: impl Into<String>,
    ) -> Result<TokenResolution, ClockError> {
        match &mut self.state {
            ClockState::Stepped { barrier } => Ok(barrier.mark_failed(token, reason)),
            ClockState::Realtime { .. } => Err(ClockError::WrongMode {
                expected: ClockMode::Stepped,
                actual: ClockMode::Realtime,
            }),
        }
    }

    /// Returns `true` when the active stepped barrier is [`BarrierStatus::Ready`] (always `false`
    /// in realtime mode).
    #[must_use]
    pub const fn is_stepped_frame_ready(&self) -> bool {
        match &self.state {
            ClockState::Stepped { barrier } => barrier.is_ready(),
            ClockState::Realtime { .. } => false,
        }
    }

    fn alloc_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        generation
    }
}

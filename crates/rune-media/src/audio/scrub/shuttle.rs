//! Explicit JKL shuttle state machine, pure-Rust WSOLA/overlap-add pitch-preserved `±2x`
//! time-scaling, raised-cosine de-click crossfades, and single-frame `K+J` / `K+L` scrub audio
//! blips.

use super::{DEFAULT_SCRUB_SAMPLE_RATE, ScrubError, validate_pcm_format};
use crate::clock::{FrameIndex, FrameRate};
use std::fmt;

/// Default de-click crossfade duration (~4 ms at 48 kHz).
const DEFAULT_DECLICK_MS: u32 = 4;
/// Default minimum scrub blip length (~25 ms at 48 kHz).
const DEFAULT_BLIP_MIN_MS: u32 = 25;
/// Default maximum scrub blip length (~50 ms at 48 kHz).
const DEFAULT_BLIP_MAX_MS: u32 = 50;
/// Default Hann overlap-add grain size (~21.3 ms at 48 kHz, even).
const DEFAULT_OLA_WINDOW_FRAMES: usize = 1_024;

/// Discrete JKL shuttle playback speed and direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShuttleRate {
    /// Reverse 8x shuttle (audio muted).
    Rev8x,
    /// Reverse 4x shuttle (audio muted).
    Rev4x,
    /// Reverse 2x shuttle (pitch-preserved audible).
    Rev2x,
    /// Reverse 1x shuttle (normal-pitch audible).
    Rev1x,
    /// Stopped (`0x`, silent).
    #[default]
    Paused,
    /// Forward 1x playback (normal-pitch audible).
    Fwd1x,
    /// Forward 2x shuttle (pitch-preserved audible).
    Fwd2x,
    /// Forward 4x shuttle (audio muted).
    Fwd4x,
    /// Forward 8x shuttle (audio muted).
    Fwd8x,
}

impl ShuttleRate {
    /// Signed integer speed multiplier (`-8, -4, -2, -1, 0, 1, 2, 4, 8`).
    #[must_use]
    pub const fn speed_multiplier(self) -> i32 {
        match self {
            Self::Rev8x => -8,
            Self::Rev4x => -4,
            Self::Rev2x => -2,
            Self::Rev1x => -1,
            Self::Paused => 0,
            Self::Fwd1x => 1,
            Self::Fwd2x => 2,
            Self::Fwd4x => 4,
            Self::Fwd8x => 8,
        }
    }

    /// Signed floating-point speed multiplier.
    #[must_use]
    pub const fn speed_f64(self) -> f64 {
        self.speed_multiplier() as f64
    }

    /// Whether this rate produces audible playback (`±1x` and `±2x`).
    #[must_use]
    pub const fn is_audible(self) -> bool {
        matches!(self, Self::Rev2x | Self::Rev1x | Self::Fwd1x | Self::Fwd2x)
    }

    /// Whether this rate is a high-speed muted shuttle (`±4x` and `±8x`).
    #[must_use]
    pub const fn is_muted_shuttle(self) -> bool {
        matches!(self, Self::Rev8x | Self::Rev4x | Self::Fwd4x | Self::Fwd8x)
    }

    /// Whether this rate uses pitch-preserved time-scaling (`±2x`).
    #[must_use]
    pub const fn is_pitch_preserved(self) -> bool {
        matches!(self, Self::Rev2x | Self::Fwd2x)
    }

    /// Whether this rate moves backward through the timeline.
    #[must_use]
    pub const fn is_reverse(self) -> bool {
        self.speed_multiplier() < 0
    }

    /// Whether this rate moves forward through the timeline.
    #[must_use]
    pub const fn is_forward(self) -> bool {
        self.speed_multiplier() > 0
    }

    /// Whether this rate is [`ShuttleRate::Paused`].
    #[must_use]
    pub const fn is_paused(self) -> bool {
        matches!(self, Self::Paused)
    }

    /// Next rate after pressing `L` (forward shuttle: `1x -> 2x -> 4x -> 8x`; reverses immediately
    /// to `1x` from any reverse rate).
    #[must_use]
    pub const fn step_l(self) -> Self {
        match self {
            Self::Rev8x | Self::Rev4x | Self::Rev2x | Self::Rev1x | Self::Paused => Self::Fwd1x,
            Self::Fwd1x => Self::Fwd2x,
            Self::Fwd2x => Self::Fwd4x,
            Self::Fwd4x | Self::Fwd8x => Self::Fwd8x,
        }
    }

    /// Next rate after pressing `J` (reverse shuttle: `-1x -> -2x -> -4x -> -8x`; reverses
    /// immediately to `-1x` from any forward rate).
    #[must_use]
    pub const fn step_j(self) -> Self {
        match self {
            Self::Fwd8x | Self::Fwd4x | Self::Fwd2x | Self::Fwd1x | Self::Paused => Self::Rev1x,
            Self::Rev1x => Self::Rev2x,
            Self::Rev2x => Self::Rev4x,
            Self::Rev4x | Self::Rev8x => Self::Rev8x,
        }
    }
}

impl fmt::Display for ShuttleRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rev8x => f.write_str("-8x (muted)"),
            Self::Rev4x => f.write_str("-4x (muted)"),
            Self::Rev2x => f.write_str("-2x"),
            Self::Rev1x => f.write_str("-1x"),
            Self::Paused => f.write_str("0x"),
            Self::Fwd1x => f.write_str("+1x"),
            Self::Fwd2x => f.write_str("+2x"),
            Self::Fwd4x => f.write_str("+4x (muted)"),
            Self::Fwd8x => f.write_str("+8x (muted)"),
        }
    }
}

/// Explicit state of the JKL shuttle and single-frame scrub transport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShuttleState {
    /// Stopped at `position_frames` (silent after any de-click fade-out completes).
    Paused {
        /// Playhead position in fractional PCM frames.
        position_frames: f64,
    },
    /// Continuous JKL shuttle at a non-zero [`ShuttleRate`].
    Shuttling {
        /// Active non-paused shuttle rate (`±1x`, `±2x`, `±4x`, or `±8x`).
        rate: ShuttleRate,
        /// Playhead position in fractional PCM frames.
        position_frames: f64,
    },
    /// Playing a short Hann-windowed single-frame scrub blip (`K+J` or `K+L`), then settling into
    /// [`ShuttleState::Paused`] at `target_frame`.
    FrameBlip {
        /// Timeline PCM frame of the stepped video frame.
        target_frame: u64,
        /// Start PCM frame of the scrub blip snippet.
        blip_start_frame: u64,
        /// Total PCM frames in the scrub blip snippet.
        blip_len_frames: usize,
        /// Blip frames already rendered (`0..=blip_len_frames`).
        emitted_frames: usize,
        /// Step direction (`-1` for `K+J`, `+1` for `K+L`).
        direction: i8,
    },
}

impl ShuttleState {
    /// Current playhead position in fractional PCM frames.
    #[must_use]
    pub const fn position_frames(self) -> f64 {
        match self {
            Self::Paused { position_frames } | Self::Shuttling { position_frames, .. } => {
                position_frames
            }
            Self::FrameBlip { target_frame, .. } => target_frame as f64,
        }
    }

    /// Current continuous [`ShuttleRate`] (`ShuttleRate::Paused` when paused or emitting a blip).
    #[must_use]
    pub const fn rate(self) -> ShuttleRate {
        match self {
            Self::Paused { .. } | Self::FrameBlip { .. } => ShuttleRate::Paused,
            Self::Shuttling { rate, .. } => rate,
        }
    }

    /// Whether the current state emits audible PCM (either `±1x`/`±2x` or an active frame blip).
    #[must_use]
    pub const fn is_audible(self) -> bool {
        match self {
            Self::Paused { .. } => false,
            Self::Shuttling { rate, .. } => rate.is_audible(),
            Self::FrameBlip {
                emitted_frames,
                blip_len_frames,
                ..
            } => emitted_frames < blip_len_frames,
        }
    }

    /// Whether the transport is paused.
    #[must_use]
    pub const fn is_paused(self) -> bool {
        matches!(self, Self::Paused { .. })
    }

    /// Whether the transport is actively emitting a single-frame scrub blip.
    #[must_use]
    pub const fn is_frame_blip(self) -> bool {
        matches!(self, Self::FrameBlip { .. })
    }
}

/// Input events driving [`step_shuttle`] and [`ShuttleTransport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShuttleEvent {
    /// `J` key: start or escalate reverse shuttle (`-1x -> -2x -> -4x -> -8x`).
    PressJ,
    /// `K` key: stop shuttle cleanly to `Paused`.
    PressK,
    /// `L` key: start or escalate forward shuttle (`+1x -> +2x -> +4x -> +8x`).
    PressL,
    /// `K+J` chord: step backward one rational video frame and emit a Hann-windowed scrub blip.
    StepBackFrame,
    /// `K+L` chord: step forward one rational video frame and emit a Hann-windowed scrub blip.
    StepForwardFrame,
    /// Set an explicit [`ShuttleRate`] directly.
    SetRate(ShuttleRate),
    /// Seek to an explicit PCM frame index while preserving play/pause mode.
    SeekFrame(u64),
    /// Scrub directly to a rational video [`FrameIndex`] and emit a short scrub blip.
    ScrubVideoFrame(FrameIndex),
}

/// Side-effect emitted by [`step_shuttle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShuttleEffect {
    /// Arm a short raised-cosine de-click crossfade over the audio transition.
    DeclickRamp,
    /// Update the bounded PCM window streamer cursor and direction.
    Prefetch {
        /// Target PCM frame to warm in the streaming ring.
        frame: u64,
        /// `true` when reverse lookahead should be prioritized.
        reverse: bool,
    },
    /// Transport hit timeline start (`0`) or end (`total_frames`) and clamped to `Paused`.
    ReachedBoundary,
}

/// Fixed-capacity stack collection of [`ShuttleEffect`] values emitted by [`step_shuttle`] (zero
/// heap allocations).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShuttleEffects {
    items: [ShuttleEffect; 3],
    len: usize,
}

impl ShuttleEffects {
    const fn empty() -> Self {
        Self {
            items: [ShuttleEffect::DeclickRamp; 3],
            len: 0,
        }
    }

    fn push(&mut self, effect: ShuttleEffect) {
        if self.len < self.items.len() {
            self.items[self.len] = effect;
            self.len += 1;
        }
    }

    /// Returns the emitted effects as a slice.
    #[must_use]
    pub fn as_slice(&self) -> &[ShuttleEffect] {
        &self.items[..self.len]
    }

    /// Number of emitted effects.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether zero effects were emitted.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns `true` if `effect` is present in this effect list.
    #[must_use]
    pub fn contains(&self, effect: ShuttleEffect) -> bool {
        self.as_slice().contains(&effect)
    }

    /// Iterates over emitted effects.
    pub fn iter(&self) -> std::slice::Iter<'_, ShuttleEffect> {
        self.as_slice().iter()
    }
}

/// Configuration for [`step_shuttle`] and [`ShuttleTransport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShuttleConfig {
    sample_rate: u32,
    channels: u16,
    frame_rate: FrameRate,
    total_frames: u64,
    declick_frames: usize,
    blip_min_frames: usize,
    blip_max_frames: usize,
    ola_window_frames: usize,
}

impl ShuttleConfig {
    /// Creates a shuttle configuration for `sample_rate`, `channels`, and `total_frames` with
    /// default 24 fps timing, 4 ms de-click crossfade, 25–50 ms scrub blips, and 1,024-frame OLA
    /// pitch-preservation window.
    pub fn new(sample_rate: u32, channels: u16, total_frames: u64) -> Result<Self, ScrubError> {
        validate_pcm_format(sample_rate, channels)?;
        let declick_frames = ((sample_rate as usize * DEFAULT_DECLICK_MS as usize) / 1_000)
            .clamp(16, 2_048);
        let blip_min_frames = ((sample_rate as usize * DEFAULT_BLIP_MIN_MS as usize) / 1_000)
            .clamp(32, 8_192);
        let blip_max_frames = ((sample_rate as usize * DEFAULT_BLIP_MAX_MS as usize) / 1_000)
            .clamp(blip_min_frames, 16_384);
        Ok(Self {
            sample_rate,
            channels,
            frame_rate: FrameRate::FPS_24,
            total_frames,
            declick_frames,
            blip_min_frames,
            blip_max_frames,
            ola_window_frames: DEFAULT_OLA_WINDOW_FRAMES,
        })
    }

    /// Convenience constructor for 48 kHz stereo timelines.
    #[must_use]
    pub fn stereo_48k(total_frames: u64) -> Self {
        Self {
            sample_rate: DEFAULT_SCRUB_SAMPLE_RATE,
            channels: 2,
            frame_rate: FrameRate::FPS_24,
            total_frames,
            declick_frames: 192,
            blip_min_frames: 1_200,
            blip_max_frames: 2_400,
            ola_window_frames: DEFAULT_OLA_WINDOW_FRAMES,
        }
    }

    /// Sets the rational timeline [`FrameRate`] used for `K+J` / `K+L` single-frame stepping.
    #[must_use]
    pub const fn frame_rate(mut self, rate: FrameRate) -> Self {
        self.frame_rate = rate;
        self
    }

    /// Sets the raised-cosine de-click crossfade length in PCM frames (clamped `0..=2_048`).
    #[must_use]
    pub const fn declick_frames(mut self, frames: usize) -> Self {
        self.declick_frames = if frames > 2_048 { 2_048 } else { frames };
        self
    }

    /// Sets the minimum and maximum single-frame scrub blip length in PCM frames.
    #[must_use]
    pub const fn blip_bounds_frames(mut self, min_frames: usize, max_frames: usize) -> Self {
        let min_clamped = if min_frames < 16 {
            16
        } else if min_frames > 16_384 {
            16_384
        } else {
            min_frames
        };
        let max_clamped = if max_frames < min_clamped {
            min_clamped
        } else if max_frames > 16_384 {
            16_384
        } else {
            max_frames
        };
        self.blip_min_frames = min_clamped;
        self.blip_max_frames = max_clamped;
        self
    }

    /// Sets the Hann overlap-add grain window length for pitch-preserved `±2x` shuttle (rounded
    /// down to an even number in `64..=4_096`).
    #[must_use]
    pub const fn ola_window_frames(mut self, frames: usize) -> Self {
        let clamped = if frames < 64 {
            64
        } else if frames > 4_096 {
            4_096
        } else {
            frames
        };
        self.ola_window_frames = clamped & !1;
        self
    }

    /// Configured sample rate in Hz.
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Configured interleaved channel count.
    #[must_use]
    pub const fn channels(&self) -> u16 {
        self.channels
    }

    /// Configured rational timeline frame rate.
    #[must_use]
    pub const fn rational_frame_rate(&self) -> FrameRate {
        self.frame_rate
    }

    /// Total timeline length in PCM frames.
    #[must_use]
    pub const fn total_frames(&self) -> u64 {
        self.total_frames
    }

    /// Configured de-click crossfade duration in PCM frames.
    #[must_use]
    pub const fn declick_len(&self) -> usize {
        self.declick_frames
    }

    /// Configured Hann overlap-add window duration in PCM frames.
    #[must_use]
    pub const fn ola_window_len(&self) -> usize {
        self.ola_window_frames
    }

    /// Exact number of PCM frames corresponding to one rational video frame (at least `1`).
    #[must_use]
    pub const fn video_frame_pcm_len(&self) -> usize {
        let num = (self.sample_rate as u128) * (self.frame_rate.den() as u128);
        let den = self.frame_rate.num() as u128;
        let frames = num / den;
        if frames == 0 {
            1
        } else if frames > usize::MAX as u128 {
            usize::MAX
        } else {
            frames as usize
        }
    }

    /// Converts a rational video [`FrameIndex`] to a clamped PCM frame offset.
    #[must_use]
    pub const fn video_frame_to_pcm(&self, frame: FrameIndex) -> u64 {
        if frame.get() <= 0 {
            return 0;
        }
        let f = frame.get() as u128;
        let num = f * (self.sample_rate as u128) * (self.frame_rate.den() as u128);
        let den = self.frame_rate.num() as u128;
        let pcm = num / den;
        let total = self.total_frames as u128;
        if pcm >= total {
            self.total_frames
        } else {
            pcm as u64
        }
    }

    /// Converts a PCM frame offset to the corresponding rational video [`FrameIndex`].
    #[must_use]
    pub const fn pcm_to_video_frame(&self, pcm_frame: u64) -> FrameIndex {
        match self
            .frame_rate
            .frame_at_audio_samples(pcm_frame, self.sample_rate)
        {
            Some(idx) => idx,
            None => FrameIndex::ZERO,
        }
    }
}

/// Pure JKL shuttle state transition function.
///
/// Updates `state` according to `event` and returns zero-allocation [`ShuttleEffects`] describing
/// de-click ramps, streaming window prefetch hints, and timeline boundary clamps.
pub fn step_shuttle(
    state: &mut ShuttleState,
    event: ShuttleEvent,
    config: &ShuttleConfig,
) -> ShuttleEffects {
    let mut effects = ShuttleEffects::empty();
    let total_f = config.total_frames as f64;
    let pos = state.position_frames();
    let cur_pos = if pos.is_finite() {
        pos.clamp(0.0, total_f)
    } else {
        0.0
    };

    match event {
        ShuttleEvent::PressK => {
            if !state.is_paused() {
                effects.push(ShuttleEffect::DeclickRamp);
            }
            *state = ShuttleState::Paused {
                position_frames: cur_pos,
            };
        }
        ShuttleEvent::PressL => {
            let next_rate = state.rate().step_l();
            apply_rate(state, next_rate, cur_pos, config, &mut effects);
        }
        ShuttleEvent::PressJ => {
            let next_rate = state.rate().step_j();
            apply_rate(state, next_rate, cur_pos, config, &mut effects);
        }
        ShuttleEvent::SetRate(rate) => {
            apply_rate(state, rate, cur_pos, config, &mut effects);
        }
        ShuttleEvent::SeekFrame(target) => {
            let clamped = target.min(config.total_frames);
            effects.push(ShuttleEffect::DeclickRamp);
            match *state {
                ShuttleState::Shuttling { rate, .. } => {
                    *state = ShuttleState::Shuttling {
                        rate,
                        position_frames: clamped as f64,
                    };
                    effects.push(ShuttleEffect::Prefetch {
                        frame: clamped,
                        reverse: rate.is_reverse(),
                    });
                }
                ShuttleState::Paused { .. } | ShuttleState::FrameBlip { .. } => {
                    *state = ShuttleState::Paused {
                        position_frames: clamped as f64,
                    };
                    effects.push(ShuttleEffect::Prefetch {
                        frame: clamped,
                        reverse: false,
                    });
                }
            }
        }
        ShuttleEvent::StepForwardFrame => {
            let cur_video = config.pcm_to_video_frame(cur_pos.round() as u64);
            let target_video = cur_video.saturating_add(1);
            trigger_blip(state, target_video, 1, config, &mut effects);
        }
        ShuttleEvent::StepBackFrame => {
            let cur_video = config.pcm_to_video_frame(cur_pos.round() as u64);
            let target_video = cur_video.saturating_sub(1).clamp_non_negative();
            trigger_blip(state, target_video, -1, config, &mut effects);
        }
        ShuttleEvent::ScrubVideoFrame(video_frame) => {
            let clamped_video = video_frame.clamp_non_negative();
            let target_pcm = config.video_frame_to_pcm(clamped_video);
            let dir = if (target_pcm as f64) < cur_pos { -1 } else { 1 };
            trigger_blip(state, clamped_video, dir, config, &mut effects);
        }
    }
    effects
}

fn apply_rate(
    state: &mut ShuttleState,
    rate: ShuttleRate,
    cur_pos: f64,
    config: &ShuttleConfig,
    effects: &mut ShuttleEffects,
) {
    let total_f = config.total_frames as f64;
    if rate.is_paused() {
        if !state.is_paused() {
            effects.push(ShuttleEffect::DeclickRamp);
        }
        *state = ShuttleState::Paused {
            position_frames: cur_pos,
        };
        return;
    }
    if config.total_frames == 0
        || (rate.is_forward() && cur_pos >= total_f)
        || (rate.is_reverse() && cur_pos <= 0.0)
    {
        if !state.is_paused() {
            effects.push(ShuttleEffect::DeclickRamp);
        }
        *state = ShuttleState::Paused {
            position_frames: cur_pos.clamp(0.0, total_f),
        };
        effects.push(ShuttleEffect::ReachedBoundary);
        return;
    }
    let changed = match *state {
        ShuttleState::Shuttling { rate: prev, .. } => prev != rate,
        ShuttleState::Paused { .. } | ShuttleState::FrameBlip { .. } => true,
    };
    if changed {
        effects.push(ShuttleEffect::DeclickRamp);
    }
    *state = ShuttleState::Shuttling {
        rate,
        position_frames: cur_pos,
    };
    effects.push(ShuttleEffect::Prefetch {
        frame: cur_pos.clamp(0.0, total_f) as u64,
        reverse: rate.is_reverse(),
    });
}

fn trigger_blip(
    state: &mut ShuttleState,
    target_video: FrameIndex,
    direction: i8,
    config: &ShuttleConfig,
    effects: &mut ShuttleEffects,
) {
    if config.total_frames == 0 {
        *state = ShuttleState::Paused {
            position_frames: 0.0,
        };
        effects.push(ShuttleEffect::ReachedBoundary);
        return;
    }
    let target_pcm = config.video_frame_to_pcm(target_video);
    let desired_len = config
        .video_frame_pcm_len()
        .clamp(config.blip_min_frames, config.blip_max_frames);
    let max_total = usize::try_from(config.total_frames).unwrap_or(usize::MAX);
    let blip_len = desired_len.min(max_total).max(1);
    let blip_start = target_pcm.min(config.total_frames.saturating_sub(blip_len as u64));
    *state = ShuttleState::FrameBlip {
        target_frame: target_pcm,
        blip_start_frame: blip_start,
        blip_len_frames: blip_len,
        emitted_frames: 0,
        direction,
    };
    effects.push(ShuttleEffect::DeclickRamp);
    effects.push(ShuttleEffect::Prefetch {
        frame: blip_start,
        reverse: direction < 0,
    });
}

//! Public value types, events, playback position snapshots, and error types for
//! [`AudioOutput`](super::AudioOutput).

use super::machine::frames_to_duration;
use std::fmt;
use std::time::Duration;

/// Sample encoding for interleaved PCM frames in an [`AudioOutput`](super::AudioOutput).
///
/// ```
/// use rune_media::SampleFormat;
///
/// assert_eq!(SampleFormat::I16.bytes_per_sample(), 2);
/// assert_eq!(SampleFormat::F32.bytes_per_sample(), 4);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SampleFormat {
    /// Interleaved signed 16-bit little-endian PCM (`i16`).
    I16,
    /// Interleaved 32-bit IEEE 754 float little-endian PCM in `[-1.0, 1.0]` (`f32`).
    F32,
}

impl SampleFormat {
    /// Size in bytes of one channel sample.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::F32 => 4,
        }
    }
}

/// Which platform audio backend drives an [`AudioOutput`](super::AudioOutput).
///
/// ```
/// use rune_media::{AudioBackend, AudioOutput, AudioOutputSpec, SampleFormat};
///
/// let audio = AudioOutput::open_silent(AudioOutputSpec::new(SampleFormat::I16, 48_000, 2))?;
/// assert_eq!(audio.backend(), AudioBackend::Silent);
/// # Ok::<(), rune_media::AudioOutputError>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioBackend {
    /// PulseAudio (including PipeWire via `pipewire-pulse`).
    PulseAudio,
    /// Advanced Linux Sound Architecture (ALSA).
    Alsa,
    /// Windows Audio Session API (shared-mode WASAPI).
    Wasapi,
    /// macOS and iOS Core Audio (`AudioToolbox` / `CoreAudio`).
    CoreAudio,
    /// Silent clock-paced virtual sink (no OS audio device).
    Silent,
}

/// Lifecycle state of an [`AudioOutput`](super::AudioOutput).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioOutputState {
    /// Output is paused; no audio is being written and the worker is parked.
    Paused,
    /// Actively streaming PCM to the output device.
    Playing,
    /// [`AudioOutput::finish`](super::AudioOutput::finish) was called; draining queued and
    /// device-buffered audio.
    Draining,
    /// Playback was suspended by an operating-system audio-session interruption (for example an
    /// incoming phone call, Siri, alarm, or another app reclaiming the iOS `AVAudioSession`).
    /// The playback clock is frozen and unheard buffered audio is preserved (exact render-cursor
    /// rollback in pull mode; bounded by the ring buffer's retained tail history in push mode)
    /// until the system
    /// resumes playback or the caller invokes [`AudioOutput::play`](super::AudioOutput::play),
    /// [`AudioOutput::pause`](super::AudioOutput::pause), or
    /// [`AudioOutput::flush`](super::AudioOutput::flush).
    Interrupted,
    /// All queued and device-buffered audio finished playing cleanly.
    Ended,
    /// The output device disconnected or failed unrecoverably.
    DeviceLost(String),
}

/// Discrete state-transition events delivered via
/// [`AudioOutput::take_events`](super::AudioOutput::take_events).
///
/// ```
/// use rune_media::{AudioEvent, AudioOutput, AudioOutputSpec, SampleFormat};
///
/// let audio = AudioOutput::open_silent(AudioOutputSpec::new(SampleFormat::I16, 48_000, 2))?;
/// audio.finish();
/// assert_eq!(audio.take_events(), vec![AudioEvent::Ended]);
/// # Ok::<(), rune_media::AudioOutputError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioEvent {
    /// Playback starved because the buffer and device ran dry while playing. Reported once per
    /// underrun transition until new samples arrive and play again.
    Underrun,
    /// The stream transparently rebound to a new default output device after a device handoff.
    /// Reports the active negotiated `sample_rate` and `channels` on the new device.
    DeviceChanged {
        /// Active sample rate in Hz after rebinding.
        sample_rate: u32,
        /// Active interleaved channel count after rebinding.
        channels: u16,
    },
    /// Playback was suspended by an operating-system audio-session interruption (such as an
    /// incoming iOS call or another app reclaiming `AVAudioSession`). State transitions to
    /// [`AudioOutputState::Interrupted`] until the interruption ends or the caller intervenes.
    Interrupted,
    /// Playback resumed after an operating-system audio-session interruption (either
    /// automatically when the system signals resume or after an explicit
    /// [`AudioOutput::play`](super::AudioOutput::play)).
    Resumed,
    /// A [`finish`](super::AudioOutput::finish) drain completed cleanly.
    Ended,
    /// The output device was lost unrecoverably (or rebinding failed).
    DeviceLost(String),
}

/// Monotonic playback position snapshot reported by
/// [`AudioOutput::position`](super::AudioOutput::position).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioPosition {
    pub(crate) heard_frames: u64,
    pub(crate) accepted_frames: u64,
    pub(crate) sample_rate: u32,
    pub(crate) queued_frames: u64,
    pub(crate) latency: Duration,
}

impl AudioPosition {
    /// Monotonic count of frames heard at the speakers since open or the last
    /// [`flush`](super::AudioOutput::flush).
    pub fn heard_frames(&self) -> u64 {
        self.heard_frames
    }

    /// Cumulative frames confirmed accepted by the OS output device since open or the last
    /// [`flush`](super::AudioOutput::flush). Distinct from app-ring acceptance in push mode; rolls
    /// back to [`heard_frames`](Self::heard_frames) on pause or default output device handoff.
    pub fn accepted_frames(&self) -> u64 {
        self.accepted_frames
    }

    /// Playback time corresponding to [`heard_frames`](Self::heard_frames).
    pub fn duration(&self) -> Duration {
        frames_to_duration(self.heard_frames, self.sample_rate)
    }

    /// Unread frames still buffered in the app push ring waiting to be written to the device
    /// (always `0` in pull / render callback mode).
    pub fn queued_frames(&self) -> u64 {
        self.queued_frames
    }

    /// Estimated latency of audio already accepted by the device and not yet heard.
    pub fn latency(&self) -> Duration {
        self.latency
    }
}

/// Error returned when opening an [`AudioOutput`](super::AudioOutput) fails.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioOutputError {
    /// Sample rate or channel count is outside the supported range (`8_000..=192_000` Hz, `1..=8`
    /// channels).
    InvalidSpec(String),
    /// No real audio output backend is available on this platform yet.
    Unsupported,
    /// Opening the platform audio device failed.
    OpenFailed(String),
}

impl fmt::Display for AudioOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(msg) => write!(f, "invalid audio output spec: {msg}"),
            Self::Unsupported => write!(f, "audio output isn't supported on this platform yet"),
            Self::OpenFailed(msg) => write!(f, "couldn't open audio output: {msg}"),
        }
    }
}

impl std::error::Error for AudioOutputError {}

/// Error returned when pushing PCM into an [`AudioOutput`](super::AudioOutput) cannot accept any
/// frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioPushError {
    /// The ring buffer has no room for a whole frame right now; wait for capacity and retry.
    Full,
    /// [`AudioOutput::finish`](super::AudioOutput::finish) has already been called; call
    /// [`flush`](super::AudioOutput::flush) to reset before pushing again.
    Draining,
    /// The output device was lost unrecoverably.
    DeviceLost,
    /// Typed push (`push_i16` / `push_f32`) did not match the stream's [`SampleFormat`].
    FormatMismatch,
    /// Input slice length was not a whole multiple of one interleaved frame.
    Unaligned,
    /// The stream was opened in pull / render callback mode via
    /// [`AudioOutputSpec::on_render`](super::AudioOutputSpec::on_render) and does not accept
    /// pushed PCM buffers.
    PullMode,
}

impl fmt::Display for AudioPushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => write!(f, "audio output buffer is full"),
            Self::Draining => write!(f, "audio output is draining or ended"),
            Self::DeviceLost => write!(f, "audio output device was lost"),
            Self::FormatMismatch => write!(f, "sample format mismatch"),
            Self::Unaligned => write!(f, "PCM slice length is not aligned to whole frames"),
            Self::PullMode => write!(f, "cannot push PCM into a pull-mode audio output stream"),
        }
    }
}

impl std::error::Error for AudioPushError {}

//! Streaming PCM windowing, bounded scrub ring buffers, and JKL shuttle transport with
//! pitch-preserved `±2x` time-scaling and single-frame scrub audio blips.
//!
//! Video and audio editors cannot decode entire long-form media files into memory just to scrub a
//! timeline. This module provides composable, bounded-memory streaming primitives:
//!
//! - [`PcmWindowSource`]: random-access interleaved `f32` PCM window reader implemented for
//!   [`AudioClip`](super::AudioClip), `Arc<T>`, and custom callback-backed decoders
//!   ([`CallbackPcmSource`]).
//! - [`StreamingPcmRing`]: fixed-capacity circular PCM sample buffer with strict frame/byte caps
//!   and zero steady-state heap allocations, supporting forward and reverse rolling updates.
//! - [`PcmWindowStreamer`]: off-UI-thread window prefetch worker (with `wasm32` inline fallback)
//!   that keeps a bounded window around the active playhead warm without full-file decodes.
//! - [`ShuttleTransport`] and [`step_shuttle`]: explicit JKL shuttle state machine supporting
//!   `±1x` normal-pitch, `±2x` pitch-preserved WSOLA/overlap-add, `±4x` / `±8x` muted shuttle,
//!   de-click crossfade envelopes, and single-frame `K+J` / `K+L` Hann-windowed scrub blips.

mod ring;
mod shuttle;
mod streamer;
#[cfg(test)]
mod tests;
mod transport;
mod worker;

pub use ring::StreamingPcmRing;
pub use shuttle::ShuttleConfig;
pub use shuttle::ShuttleEffect;
pub use shuttle::ShuttleEffects;
pub use shuttle::ShuttleEvent;
pub use shuttle::ShuttleRate;
pub use shuttle::ShuttleState;
pub use shuttle::step_shuttle;
pub use streamer::PcmWindowStreamer;
pub use streamer::WindowStreamConfig;
pub use transport::ShuttleTransport;

use super::{AudioClip, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE};
use std::fmt;
use std::sync::Arc;

/// Default timeline scrub sample rate (48 kHz).
pub(crate) const DEFAULT_SCRUB_SAMPLE_RATE: u32 = 48_000;

/// Error returned when configuring or reading from a streaming PCM scrub buffer or shuttle
/// transport.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScrubError {
    /// Sample rate (`8_000..=192_000` Hz), channel count (`1..=8`), or slice alignment is invalid.
    InvalidFormat(String),
    /// Ring buffer size, window chunk size, or shuttle parameter is outside supported bounds.
    InvalidConfig(String),
    /// Underlying [`PcmWindowSource`] failed while decoding or reading a window.
    Source(String),
}

impl fmt::Display for ScrubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat(msg) => write!(f, "invalid scrub audio format: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid scrub audio config: {msg}"),
            Self::Source(msg) => write!(f, "PCM window source error: {msg}"),
        }
    }
}

impl std::error::Error for ScrubError {}

pub(crate) fn validate_pcm_format(sample_rate: u32, channels: u16) -> Result<(), ScrubError> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(sample_rate_err(sample_rate));
    }
    if !(MIN_CHANNELS..=MAX_CHANNELS).contains(&channels) {
        return Err(channel_count_err(channels));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn sample_rate_err(sample_rate: u32) -> ScrubError {
    ScrubError::InvalidFormat(format!(
        "sample rate {sample_rate} Hz outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE}"
    ))
}

#[cold]
#[inline(never)]
fn channel_count_err(channels: u16) -> ScrubError {
    ScrubError::InvalidFormat(format!(
        "channel count {channels} outside {MIN_CHANNELS}..={MAX_CHANNELS}"
    ))
}

#[cold]
#[inline(never)]
fn misaligned_dst_err(len: usize, channels: usize) -> ScrubError {
    ScrubError::InvalidFormat(format!(
        "destination length {len} is not a multiple of {channels} channels"
    ))
}

#[inline]
pub(crate) fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

/// Random-access streaming source of interleaved `f32` PCM windows.
///
/// Implementations decode or copy only the requested `[start_frame, start_frame + frames)` window
/// rather than buffering entire media files in memory.
pub trait PcmWindowSource: Send + Sync {
    /// Source sample rate in Hz (`8_000..=192_000`).
    fn sample_rate(&self) -> u32;

    /// Interleaved channel count per frame (`1..=8`).
    fn channels(&self) -> u16;

    /// Total number of PCM frames available in the source.
    fn total_frames(&self) -> u64;

    /// Reads interleaved `f32` PCM frames starting at `start_frame` into `dst`.
    ///
    /// `dst.len()` must be a whole multiple of `channels()`. Returns the number of whole frames
    /// written into `dst` (at most `dst.len() / channels()`, and `0` at or past
    /// [`total_frames`](Self::total_frames)).
    fn read_window(&self, start_frame: u64, dst: &mut [f32]) -> Result<usize, ScrubError>;
}

impl PcmWindowSource for AudioClip {
    fn sample_rate(&self) -> u32 {
        AudioClip::sample_rate(self)
    }

    fn channels(&self) -> u16 {
        AudioClip::channels(self)
    }

    fn total_frames(&self) -> u64 {
        AudioClip::total_frames(self)
    }

    fn read_window(&self, start_frame: u64, dst: &mut [f32]) -> Result<usize, ScrubError> {
        let ch = usize::from(self.channels());
        if ch == 0 || !dst.len().is_multiple_of(ch) {
            return Err(misaligned_dst_err(dst.len(), ch));
        }
        let total = self.total_frames();
        if dst.is_empty() || start_frame >= total {
            return Ok(0);
        }
        let want_frames = (dst.len() / ch) as u64;
        let frames = (total - start_frame).min(want_frames) as usize;
        let Ok(start_idx) = usize::try_from(start_frame) else {
            return Ok(0);
        };
        let Some(sample_start) = start_idx.checked_mul(ch) else {
            return Ok(0);
        };
        let sample_count = frames.saturating_mul(ch);
        let Some(sample_end) = sample_start.checked_add(sample_count) else {
            return Ok(0);
        };
        let Some(src) = self.samples().get(sample_start..sample_end) else {
            return Ok(0);
        };
        dst[..sample_count].copy_from_slice(src);
        Ok(frames)
    }
}

impl<T: PcmWindowSource + ?Sized> PcmWindowSource for Arc<T> {
    fn sample_rate(&self) -> u32 {
        (**self).sample_rate()
    }

    fn channels(&self) -> u16 {
        (**self).channels()
    }

    fn total_frames(&self) -> u64 {
        (**self).total_frames()
    }

    fn read_window(&self, start_frame: u64, dst: &mut [f32]) -> Result<usize, ScrubError> {
        (**self).read_window(start_frame, dst)
    }
}

type WindowReadFn = Arc<dyn Fn(u64, &mut [f32]) -> Result<usize, ScrubError> + Send + Sync>;

/// Callback-backed [`PcmWindowSource`] for custom streaming decoders, procedural generators, and
/// seekable file readers.
#[derive(Clone)]
pub struct CallbackPcmSource {
    sample_rate: u32,
    channels: u16,
    total_frames: u64,
    reader: WindowReadFn,
}

impl fmt::Debug for CallbackPcmSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallbackPcmSource")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("total_frames", &self.total_frames)
            .finish()
    }
}

impl CallbackPcmSource {
    /// Creates a validated callback-backed [`PcmWindowSource`].
    pub fn new(
        sample_rate: u32,
        channels: u16,
        total_frames: u64,
        reader: impl Fn(u64, &mut [f32]) -> Result<usize, ScrubError> + Send + Sync + 'static,
    ) -> Result<Self, ScrubError> {
        validate_pcm_format(sample_rate, channels)?;
        Ok(Self {
            sample_rate,
            channels,
            total_frames,
            reader: Arc::new(reader),
        })
    }
}

impl PcmWindowSource for CallbackPcmSource {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn total_frames(&self) -> u64 {
        self.total_frames
    }

    fn read_window(&self, start_frame: u64, dst: &mut [f32]) -> Result<usize, ScrubError> {
        let ch = usize::from(self.channels);
        if !dst.len().is_multiple_of(ch) {
            return Err(misaligned_dst_err(dst.len(), ch));
        }
        if dst.is_empty() || start_frame >= self.total_frames {
            return Ok(0);
        }
        let max_frames = (self.total_frames - start_frame).min((dst.len() / ch) as u64) as usize;
        let written = (self.reader)(start_frame, &mut dst[..max_frames * ch])?;
        Ok(written.min(max_frames))
    }
}

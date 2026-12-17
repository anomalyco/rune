//! Error types, decode resource limits, and fallible allocation helpers.

use alloc::vec::Vec;
use core::fmt;
use core::mem::size_of;

/// Default maximum decoded PCM frames accepted by [`DecodeLimits::default`] (64 Mi frames).
pub const DEFAULT_MAX_FRAMES: u64 = 64 * 1024 * 1024;
/// Default maximum interleaved channel count accepted by [`DecodeLimits::default`].
pub const DEFAULT_MAX_CHANNELS: u16 = 32;
/// Default maximum sample rate in hertz accepted by [`DecodeLimits::default`] (768 kHz).
pub const DEFAULT_MAX_SAMPLE_RATE: u32 = 768_000;
/// Default maximum decoded buffer allocation in bytes accepted by [`DecodeLimits::default`] (256 MiB).
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024 * 1024;

/// Error returned when probing, demuxing, or decoding an audio stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioError {
    /// Input ended before the container, chunk, frame, or bitstream completed.
    UnexpectedEof,
    /// Input did not begin with the expected format signature.
    InvalidSignature,
    /// Container, chunk, or stream header was malformed or used a reserved value.
    InvalidHeader,
    /// Container chunk, page framing, alignment, or size was invalid.
    InvalidChunk,
    /// Encoded payload or bitstream data was malformed or out of range.
    InvalidData,
    /// A required metadata or payload chunk was absent.
    MissingData,
    /// Checksum verification failed (FLAC CRC-8/CRC-16 or Ogg CRC-32).
    ChecksumMismatch,
    /// Format, codec, sample encoding, or stream feature is not supported.
    UnsupportedFormat,
    /// Sample rate exceeded [`DecodeLimits::max_sample_rate`].
    SampleRateExceeded {
        /// Sample rate reported by the stream, in hertz.
        sample_rate: u32,
        /// Configured maximum sample rate, in hertz.
        max: u32,
    },
    /// Channel count exceeded [`DecodeLimits::max_channels`].
    ChannelsExceeded {
        /// Channel count reported by the stream.
        channels: u16,
        /// Configured maximum channel count.
        max: u16,
    },
    /// Frame count exceeded [`DecodeLimits::max_frames`].
    FramesExceeded {
        /// Frame count reported or reached by the stream.
        frames: u64,
        /// Configured maximum frame count.
        max: u64,
    },
    /// Required allocation exceeded [`DecodeLimits::max_bytes`] or overflowed `usize`.
    MemoryLimitExceeded {
        /// Required allocation size in bytes, when representable in `usize`.
        needed: Option<usize>,
        /// Configured maximum byte budget.
        max: usize,
    },
    /// Global allocator failed to satisfy a fallible reservation.
    OutOfMemory,
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::UnexpectedEof => f.write_str("unexpected end of audio data"),
            Self::InvalidSignature => f.write_str("invalid audio format signature"),
            Self::InvalidHeader => f.write_str("invalid audio header"),
            Self::InvalidChunk => f.write_str("invalid audio container chunk or page framing"),
            Self::InvalidData => f.write_str("malformed or out-of-range audio payload"),
            Self::MissingData => f.write_str("missing required audio metadata or payload"),
            Self::ChecksumMismatch => f.write_str("audio checksum mismatch"),
            Self::UnsupportedFormat => f.write_str("unsupported audio format or encoding"),
            Self::SampleRateExceeded { sample_rate, max } => {
                write!(f, "audio sample rate {sample_rate} Hz exceeds limit {max} Hz")
            }
            Self::ChannelsExceeded { channels, max } => {
                write!(f, "audio channel count {channels} exceeds limit {max}")
            }
            Self::FramesExceeded { frames, max } => {
                write!(f, "audio frame count {frames} exceeds limit {max}")
            }
            Self::MemoryLimitExceeded { needed: Some(needed), max } => {
                write!(f, "audio allocation ({needed} bytes) exceeds limit ({max} bytes)")
            }
            Self::MemoryLimitExceeded { needed: None, max } => {
                write!(f, "audio allocation overflowed usize (limit {max} bytes)")
            }
            Self::OutOfMemory => f.write_str("out of memory while allocating audio buffer"),
        }
    }
}

impl core::error::Error for AudioError {}

#[cfg(feature = "std")]
impl From<AudioError> for std::io::Error {
    fn from(err: AudioError) -> Self {
        let kind = match err {
            AudioError::UnexpectedEof => std::io::ErrorKind::UnexpectedEof,
            AudioError::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            AudioError::UnsupportedFormat => std::io::ErrorKind::Unsupported,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, err)
    }
}

/// Resource limits enforced before allocating decoded sample or packet buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum allowed decoded PCM frame count (inclusive).
    pub max_frames: u64,
    /// Maximum allowed interleaved channel count (inclusive).
    pub max_channels: u16,
    /// Maximum allowed sample rate in hertz (inclusive).
    pub max_sample_rate: u32,
    /// Maximum allowed byte length of decoded sample or buffered packet allocations (inclusive).
    pub max_bytes: usize,
}

impl Default for DecodeLimits {
    #[inline]
    fn default() -> Self {
        Self {
            max_frames: DEFAULT_MAX_FRAMES,
            max_channels: DEFAULT_MAX_CHANNELS,
            max_sample_rate: DEFAULT_MAX_SAMPLE_RATE,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

impl DecodeLimits {
    /// Validates `sample_rate` and `channels` against non-zero minimums and configured bounds.
    #[inline]
    pub fn validate_stream(&self, sample_rate: u32, channels: u16) -> Result<(), AudioError> {
        if sample_rate == 0 || channels == 0 {
            return Err(AudioError::InvalidHeader);
        }
        if sample_rate > self.max_sample_rate {
            return Err(AudioError::SampleRateExceeded {
                sample_rate,
                max: self.max_sample_rate,
            });
        }
        if channels > self.max_channels {
            return Err(AudioError::ChannelsExceeded {
                channels,
                max: self.max_channels,
            });
        }
        Ok(())
    }

    /// Validates `frames` and computes the total interleaved `f32` sample count if within limits.
    #[inline]
    pub fn checked_sample_count(&self, frames: u64, channels: u16) -> Result<usize, AudioError> {
        if frames > self.max_frames {
            return Err(AudioError::FramesExceeded {
                frames,
                max: self.max_frames,
            });
        }
        let samples_u64 = frames
            .checked_mul(u64::from(channels))
            .ok_or(AudioError::MemoryLimitExceeded {
                needed: None,
                max: self.max_bytes,
            })?;
        let samples = usize::try_from(samples_u64).map_err(|_| {
            AudioError::MemoryLimitExceeded {
                needed: None,
                max: self.max_bytes,
            }
        })?;
        let bytes = samples
            .checked_mul(size_of::<f32>())
            .ok_or(AudioError::MemoryLimitExceeded {
                needed: None,
                max: self.max_bytes,
            })?;
        self.check_bytes(bytes)?;
        Ok(samples)
    }

    /// Ensures `bytes` does not exceed [`Self::max_bytes`].
    #[inline]
    pub const fn check_bytes(&self, bytes: usize) -> Result<(), AudioError> {
        if bytes > self.max_bytes {
            return Err(AudioError::MemoryLimitExceeded {
                needed: Some(bytes),
                max: self.max_bytes,
            });
        }
        Ok(())
    }
}

/// Fallibly reserves exact capacity for `additional` extra elements in `buf`.
#[inline]
pub fn try_reserve_exact<T>(buf: &mut Vec<T>, additional: usize) -> Result<(), AudioError> {
    if additional == 0 {
        return Ok(());
    }
    buf.try_reserve_exact(additional)
        .map_err(|_| AudioError::OutOfMemory)
}

/// Fallibly reserves capacity for `additional` extra elements in `buf` using `try_reserve_exact`,
/// growing geometrically while clamping the target capacity to `max_elements`.
#[inline]
pub(crate) fn try_reserve_bounded<T>(
    buf: &mut Vec<T>,
    additional: usize,
    max_elements: usize,
) -> Result<(), AudioError> {
    let max_bytes = max_elements.saturating_mul(size_of::<T>());
    let needed_len = buf.len().checked_add(additional).ok_or(
        AudioError::MemoryLimitExceeded {
            needed: None,
            max: max_bytes,
        },
    )?;
    if needed_len > max_elements {
        return Err(AudioError::MemoryLimitExceeded {
            needed: needed_len.checked_mul(size_of::<T>()),
            max: max_bytes,
        });
    }
    if needed_len <= buf.capacity() {
        return Ok(());
    }
    let target_cap = buf.capacity().saturating_mul(2).max(needed_len).min(max_elements);
    buf.try_reserve_exact(target_cap - buf.len())
        .map_err(|_| AudioError::OutOfMemory)
}

impl From<crate::aac::AacError> for AudioError {
    fn from(err: crate::aac::AacError) -> Self {
        use crate::aac::AacError;
        match err {
            AacError::UnexpectedEof => Self::UnexpectedEof,
            AacError::InvalidSync => Self::InvalidSignature,
            AacError::InvalidHeader => Self::InvalidHeader,
            AacError::InvalidData => Self::InvalidData,
            AacError::UnsupportedFormat => Self::UnsupportedFormat,
            AacError::OutOfMemory => Self::OutOfMemory,
        }
    }
}

impl From<crate::mp3::Mp3Error> for AudioError {
    fn from(err: crate::mp3::Mp3Error) -> Self {
        map_mp3_err(err, &DecodeLimits::default())
    }
}

impl From<crate::mp4::Mp4Error> for AudioError {
    fn from(err: crate::mp4::Mp4Error) -> Self {
        map_mp4_err(err, &DecodeLimits::default())
    }
}

impl From<crate::vorbis::VorbisError> for AudioError {
    fn from(err: crate::vorbis::VorbisError) -> Self {
        map_vorbis_err(err, &DecodeLimits::default())
    }
}

impl From<crate::opus::OpusError> for AudioError {
    fn from(err: crate::opus::OpusError) -> Self {
        use crate::opus::OpusError;
        match err {
            OpusError::EmptyPacket | OpusError::TruncatedPacket => Self::UnexpectedEof,
            OpusError::InvalidFrameCount
            | OpusError::InvalidFrameLength
            | OpusError::FrameTooLarge
            | OpusError::PacketTooLong => Self::InvalidData,
        }
    }
}

impl From<crate::opus::SilkError> for AudioError {
    fn from(err: crate::opus::SilkError) -> Self {
        use crate::opus::SilkError;
        match err {
            SilkError::InvalidChannels
            | SilkError::InvalidFrameDuration
            | SilkError::InvalidHybridConfig => Self::InvalidHeader,
            SilkError::BufferTooSmall => Self::InvalidData,
        }
    }
}

impl From<crate::opus::CeltError> for AudioError {
    fn from(err: crate::opus::CeltError) -> Self {
        use crate::opus::CeltError;
        match err {
            CeltError::InvalidChannels
            | CeltError::InvalidFrameSize
            | CeltError::InvalidBandRange => Self::InvalidHeader,
            CeltError::FrameTooLarge
            | CeltError::OutputTooSmall
            | CeltError::BitReaderOverrun => Self::InvalidData,
            CeltError::OutOfMemory => Self::OutOfMemory,
        }
    }
}

#[inline]
pub(crate) fn map_mp3_err(err: crate::mp3::Mp3Error, limits: &DecodeLimits) -> AudioError {
    use crate::mp3::Mp3Error;
    match err {
        Mp3Error::UnexpectedEof => AudioError::UnexpectedEof,
        Mp3Error::InvalidHeader => AudioError::InvalidHeader,
        Mp3Error::InvalidData => AudioError::InvalidData,
        Mp3Error::UnsupportedFormat => AudioError::UnsupportedFormat,
        Mp3Error::FramesExceeded => AudioError::FramesExceeded {
            frames: limits.max_frames.saturating_add(1),
            max: limits.max_frames,
        },
        Mp3Error::MemoryLimitExceeded => AudioError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        },
        Mp3Error::OutOfMemory => AudioError::OutOfMemory,
    }
}

#[inline]
pub(crate) fn map_mp4_err(err: crate::mp4::Mp4Error, limits: &DecodeLimits) -> AudioError {
    use crate::mp4::Mp4Error;
    match err {
        Mp4Error::UnexpectedEof => AudioError::UnexpectedEof,
        Mp4Error::InvalidSignature => AudioError::InvalidSignature,
        Mp4Error::InvalidBox | Mp4Error::NestingTooDeep => AudioError::InvalidChunk,
        Mp4Error::MissingBox | Mp4Error::NoAudioTrack => AudioError::MissingData,
        Mp4Error::Unsupported => AudioError::UnsupportedFormat,
        Mp4Error::LimitExceeded => AudioError::FramesExceeded {
            frames: limits.max_frames.saturating_add(1),
            max: limits.max_frames,
        },
        Mp4Error::OutOfMemory => AudioError::OutOfMemory,
    }
}

#[inline]
pub(crate) fn map_vorbis_err(err: crate::vorbis::VorbisError, limits: &DecodeLimits) -> AudioError {
    use crate::vorbis::VorbisError;
    match err {
        VorbisError::UnexpectedEof => AudioError::UnexpectedEof,
        VorbisError::InvalidSignature => AudioError::InvalidSignature,
        VorbisError::InvalidHeader | VorbisError::InvalidCodebook => AudioError::InvalidHeader,
        VorbisError::InvalidPacket => AudioError::InvalidData,
        VorbisError::Unsupported => AudioError::UnsupportedFormat,
        VorbisError::LimitExceeded => AudioError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        },
        VorbisError::OutOfMemory => AudioError::OutOfMemory,
    }
}

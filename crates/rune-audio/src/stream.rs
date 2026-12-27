//! Bounded, incremental (`#![no_std]` + `alloc`) pull decoding and seeking over a caller-provided
//! random-access [`AudioSource`].
//!
//! Supports `WAV`/`RF64`, `AIFF`/`AIFC`, and native `FLAC` (including `SEEKTABLE`-backed
//! sample-accurate seeking). Other formats currently return
//! `Err(StreamError::Audio(AudioError::UnsupportedFormat))`.

use alloc::vec::Vec;
use core::convert::Infallible;
use core::fmt;
use core::mem::size_of;

use crate::aiff::{self, AiffInfo};
use crate::error::{AudioError, DecodeLimits, try_reserve_exact};
use crate::flac::FlacStreamInfo;
use crate::probe::{AudioFormat, probe};
use crate::wav::{self, WavInfo};
use crate::AudioInfo;

mod open;
use open::{next_flac_chunk, open_aiff, open_flac, open_wav, read_exact_at, read_up_to_at};

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;

const DEFAULT_PCM_CHUNK_FRAMES: usize = 4_096;

/// Random-access byte source backing [`StreamDecoder`], keeping file I/O outside `rune-audio`.
pub trait AudioSource {
    /// Caller-defined error returned when a read fails.
    type Error;

    /// Reads up to `dst.len()` bytes starting at byte `offset`, returning the number of bytes
    /// copied into `dst`. Returning `Ok(0)` indicates end of stream.
    fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<usize, Self::Error>;

    /// Total byte length of the source, when known.
    fn len(&self) -> Option<u64>;

    /// Returns `true` when the source reports a known length of zero.
    fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }
}

impl AudioSource for &[u8] {
    type Error = Infallible;

    fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<usize, Self::Error> {
        let Ok(start) = usize::try_from(offset) else {
            return Ok(0);
        };
        let slice = *self;
        if start >= slice.len() || dst.is_empty() {
            return Ok(0);
        }
        let avail = &slice[start..];
        let n = avail.len().min(dst.len());
        dst[..n].copy_from_slice(&avail[..n]);
        Ok(n)
    }

    fn len(&self) -> Option<u64> {
        Some((*self).len() as u64)
    }
}

/// Error returned by [`StreamDecoder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamError<E> {
    /// The underlying [`AudioSource`] returned an error.
    Source(E),
    /// Container parsing, decoding, or [`DecodeLimits`] validation failed.
    Audio(AudioError),
    /// Seeking to a non-zero frame is not supported for this stream (for example a native FLAC
    /// stream without a `SEEKTABLE` metadata block).
    SeekUnsupported,
    /// Requested seek target is past the stream's known total frame count.
    SeekOutOfRange {
        /// Requested PCM frame index per channel.
        target: u64,
        /// Known total PCM frames per channel.
        total: u64,
    },
}

impl<E> From<AudioError> for StreamError<E> {
    #[inline]
    fn from(err: AudioError) -> Self {
        Self::Audio(err)
    }
}

impl<E: fmt::Display> fmt::Display for StreamError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(err) => write!(f, "audio source read failed: {err}"),
            Self::Audio(err) => fmt::Display::fmt(err, f),
            Self::SeekUnsupported => f.write_str("seeking is not supported for this audio stream"),
            Self::SeekOutOfRange { target, total } => {
                write!(f, "seek target frame {target} exceeds stream length {total}")
            }
        }
    }
}

impl<E: core::error::Error + 'static> core::error::Error for StreamError<E> {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Source(err) => Some(err),
            Self::Audio(err) => Some(err),
            Self::SeekUnsupported | Self::SeekOutOfRange { .. } => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct FlacSeekPoint {
    pub(super) sample_number: u64,
    pub(super) stream_offset: u64,
}

pub(super) enum Backend {
    Wav {
        info: WavInfo,
        data_offset: u64,
        cur_frame: u64,
        raw_buf: Vec<u8>,
    },
    Aiff {
        info: AiffInfo,
        data_offset: u64,
        cur_frame: u64,
        raw_buf: Vec<u8>,
    },
    Flac {
        info: FlacStreamInfo,
        data_start: u64,
        file_pos: u64,
        seek_table: Vec<FlacSeekPoint>,
        buf: Vec<u8>,
        buf_pos: usize,
        scratch: Vec<i64>,
        cur_frame: u64,
        skip_frames: u64,
        src_eof: bool,
        eof: bool,
    },
}

/// Bounded incremental pull decoder producing interleaved `f32` PCM chunks from an [`AudioSource`].
///
/// Opening inspects only container and metadata headers (skipping audio payloads and irrelevant
/// FLAC metadata blocks such as `PICTURE` or `PADDING`). Each call to [`next_chunk`](Self::next_chunk)
/// clears and reuses the caller's `out` buffer and enforces [`DecodeLimits`] per decoded chunk.
pub struct StreamDecoder<S> {
    source: S,
    limits: DecodeLimits,
    info: AudioInfo,
    backend: Backend,
}

impl<S: AudioSource> StreamDecoder<S> {
    /// Opens `source` with [`DecodeLimits::default`].
    pub fn open(source: S) -> Result<Self, StreamError<S::Error>> {
        Self::open_with_limits(source, DecodeLimits::default())
    }

    /// Opens `source`, probing its format and reading only bounded header metadata.
    pub fn open_with_limits(
        mut source: S,
        limits: DecodeLimits,
    ) -> Result<Self, StreamError<S::Error>> {
        let mut head = [0u8; 12];
        let n = read_up_to_at(&mut source, 0, &mut head)?;
        let format = probe(&head[..n]);
        let (info, backend) = match format {
            AudioFormat::Wav => open_wav(&mut source, &limits)?,
            AudioFormat::Aiff => open_aiff(&mut source, &limits)?,
            AudioFormat::Flac => open_flac(&mut source, &limits)?,
            _ => return Err(StreamError::Audio(AudioError::UnsupportedFormat)),
        };
        Ok(Self {
            source,
            limits,
            info,
            backend,
        })
    }

    /// Returns stream metadata parsed from the container header.
    #[inline]
    pub const fn info(&self) -> AudioInfo {
        self.info
    }

    /// Returns the next PCM frame index (per channel) that [`next_chunk`](Self::next_chunk) will
    /// emit.
    #[inline]
    pub const fn position(&self) -> u64 {
        match &self.backend {
            Backend::Wav { cur_frame, .. } | Backend::Aiff { cur_frame, .. } => *cur_frame,
            Backend::Flac {
                cur_frame,
                skip_frames,
                ..
            } => cur_frame.saturating_add(*skip_frames),
        }
    }

    /// Returns `true` when arbitrary non-zero [`seek`](Self::seek) is supported (`WAV`/`RF64`,
    /// `AIFF`/`AIFC`, and native `FLAC` with a non-empty `SEEKTABLE`). Seeking to frame `0` is
    /// always supported.
    #[inline]
    pub fn can_seek(&self) -> bool {
        match &self.backend {
            Backend::Wav { .. } | Backend::Aiff { .. } => true,
            Backend::Flac { seek_table, .. } => !seek_table.is_empty(),
        }
    }

    /// Decodes the next bounded chunk of interleaved `f32` PCM samples into `out` (clearing `out`
    /// first while reusing its capacity). Returns the number of PCM frames per channel written, or
    /// `0` at end of stream.
    pub fn next_chunk(&mut self, out: &mut Vec<f32>) -> Result<usize, StreamError<S::Error>> {
        out.clear();
        match &mut self.backend {
            Backend::Wav {
                info,
                data_offset,
                cur_frame,
                raw_buf,
            } => {
                if *cur_frame >= info.total_frames {
                    return Ok(0);
                }
                let stride = usize::from(info.block_align);
                let channels = usize::from(info.channels);
                let take = pcm_chunk_frames(
                    info.total_frames - *cur_frame,
                    stride,
                    channels,
                    &self.limits,
                )?;
                let byte_len = take * stride;
                resize_bounded(raw_buf, byte_len, &self.limits)?;
                let offset = data_offset
                    .checked_add(cur_frame.saturating_mul(stride as u64))
                    .ok_or(AudioError::UnexpectedEof)?;
                read_exact_at(&mut self.source, offset, &mut raw_buf[..byte_len])?;
                let samples = take * channels;
                self.limits.check_bytes(samples * size_of::<f32>())?;
                try_reserve_exact(out, samples)?;
                wav::decode_wav_pcm_chunk(info, &raw_buf[..byte_len], out)?;
                *cur_frame += take as u64;
                Ok(take)
            }
            Backend::Aiff {
                info,
                data_offset,
                cur_frame,
                raw_buf,
            } => {
                if *cur_frame >= info.total_frames {
                    return Ok(0);
                }
                let channels = usize::from(info.channels);
                let stride = channels * usize::from(info.bits_per_sample / 8);
                let take = pcm_chunk_frames(
                    info.total_frames - *cur_frame,
                    stride,
                    channels,
                    &self.limits,
                )?;
                let byte_len = take * stride;
                resize_bounded(raw_buf, byte_len, &self.limits)?;
                let offset = data_offset
                    .checked_add(cur_frame.saturating_mul(stride as u64))
                    .ok_or(AudioError::UnexpectedEof)?;
                read_exact_at(&mut self.source, offset, &mut raw_buf[..byte_len])?;
                let samples = take * channels;
                self.limits.check_bytes(samples * size_of::<f32>())?;
                try_reserve_exact(out, samples)?;
                aiff::decode_aiff_pcm_chunk(info, &raw_buf[..byte_len], out)?;
                *cur_frame += take as u64;
                Ok(take)
            }
            Backend::Flac {
                info,
                file_pos,
                buf,
                buf_pos,
                scratch,
                cur_frame,
                skip_frames,
                src_eof,
                eof,
                ..
            } => next_flac_chunk(
                &mut self.source,
                &self.limits,
                info,
                file_pos,
                buf,
                buf_pos,
                scratch,
                cur_frame,
                skip_frames,
                src_eof,
                eof,
                out,
            ),
        }
    }

    /// Seeks to `target_frame` (PCM frames per channel) and returns the landed frame index.
    ///
    /// For `WAV`/`RF64` and `AIFF`/`AIFC`, seeking is an O(1) offset update. For native `FLAC`,
    /// seeking jumps to the nearest preceding `SEEKTABLE` entry and discards leading samples on the
    /// next [`next_chunk`](Self::next_chunk) call so playback resumes at the exact `target_frame`.
    /// Returns [`StreamError::SeekUnsupported`] when a FLAC stream lacks a `SEEKTABLE` and
    /// `target_frame` is non-zero (and not equal to a known `total_frames`).
    pub fn seek(&mut self, target_frame: u64) -> Result<u64, StreamError<S::Error>> {
        match &mut self.backend {
            Backend::Wav {
                info, cur_frame, ..
            } => {
                if target_frame > info.total_frames {
                    return Err(StreamError::SeekOutOfRange {
                        target: target_frame,
                        total: info.total_frames,
                    });
                }
                *cur_frame = target_frame;
                Ok(target_frame)
            }
            Backend::Aiff {
                info, cur_frame, ..
            } => {
                if target_frame > info.total_frames {
                    return Err(StreamError::SeekOutOfRange {
                        target: target_frame,
                        total: info.total_frames,
                    });
                }
                *cur_frame = target_frame;
                Ok(target_frame)
            }
            Backend::Flac {
                info,
                data_start,
                file_pos,
                seek_table,
                buf,
                buf_pos,
                cur_frame,
                skip_frames,
                src_eof,
                eof,
                ..
            } => {
                if info.total_samples > 0 && target_frame > info.total_samples {
                    return Err(StreamError::SeekOutOfRange {
                        target: target_frame,
                        total: info.total_samples,
                    });
                }
                if target_frame == 0 {
                    *file_pos = *data_start;
                    buf.clear();
                    *buf_pos = 0;
                    *cur_frame = 0;
                    *skip_frames = 0;
                    *src_eof = false;
                    *eof = false;
                    return Ok(0);
                }
                if info.total_samples > 0 && target_frame == info.total_samples {
                    buf.clear();
                    *buf_pos = 0;
                    *cur_frame = target_frame;
                    *skip_frames = 0;
                    *eof = true;
                    return Ok(target_frame);
                }
                if seek_table.is_empty() {
                    return Err(StreamError::SeekUnsupported);
                }
                let idx = seek_table.partition_point(|sp| sp.sample_number <= target_frame);
                let (sample_number, stream_offset) = if idx == 0 {
                    (0, 0)
                } else {
                    let sp = seek_table[idx - 1];
                    (sp.sample_number, sp.stream_offset)
                };
                let new_pos = data_start
                    .checked_add(stream_offset)
                    .ok_or(AudioError::InvalidData)?;
                *file_pos = new_pos;
                buf.clear();
                *buf_pos = 0;
                *cur_frame = sample_number;
                *skip_frames = target_frame - sample_number;
                *src_eof = false;
                *eof = false;
                Ok(target_frame)
            }
        }
    }

    /// Consumes the decoder and returns the underlying [`AudioSource`].
    #[inline]
    pub fn into_source(self) -> S {
        self.source
    }
}

fn pcm_chunk_frames(
    remaining: u64,
    stride: usize,
    channels: usize,
    limits: &DecodeLimits,
) -> Result<usize, AudioError> {
    if limits.max_frames == 0 {
        return Err(AudioError::FramesExceeded { frames: 1, max: 0 });
    }
    let out_per_frame = channels
        .checked_mul(size_of::<f32>())
        .ok_or(AudioError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        })?;
    let per_frame = stride.max(out_per_frame).max(1);
    let max_by_bytes = limits.max_bytes / per_frame;
    if max_by_bytes == 0 {
        return Err(AudioError::MemoryLimitExceeded {
            needed: Some(per_frame),
            max: limits.max_bytes,
        });
    }
    let max_by_frames = usize::try_from(limits.max_frames).unwrap_or(usize::MAX);
    let rem = usize::try_from(remaining).unwrap_or(usize::MAX);
    Ok(DEFAULT_PCM_CHUNK_FRAMES
        .min(max_by_bytes)
        .min(max_by_frames)
        .min(rem))
}

fn resize_bounded(buf: &mut Vec<u8>, len: usize, limits: &DecodeLimits) -> Result<(), AudioError> {
    limits.check_bytes(len)?;
    if buf.len() < len {
        try_reserve_exact(buf, len - buf.len())?;
    }
    buf.resize(len, 0);
    Ok(())
}

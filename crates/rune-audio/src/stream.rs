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
use crate::flac::{self, FlacStreamInfo};
use crate::probe::{AudioFormat, probe};
use crate::wav::{self, WavInfo};
use crate::AudioInfo;

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;

const DEFAULT_PCM_CHUNK_FRAMES: usize = 4_096;
const MAX_HEADER_CHUNK_BYTES: usize = 64 * 1024;
const MAX_METADATA_BLOCKS: usize = 4_096;
const MAX_SEEKPOINTS: usize = 16_384;
const SEEKPOINT_LEN: usize = 18;
const STREAMINFO_LEN: usize = 34;
const INITIAL_FLAC_BUF: usize = 64 * 1024;
const MAX_FLAC_FRAME_BUF: usize = 16 * 1024 * 1024;
const RF64_SENTINEL: u32 = 0xFFFF_FFFF;
const DS64_HEADER_LEN: usize = 28;
const DS64_ENTRY_LEN: usize = 12;
const SSND_HEADER_LEN: u64 = 8;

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
struct FlacSeekPoint {
    sample_number: u64,
    stream_offset: u64,
}

enum Backend {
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

fn read_up_to_at<S: AudioSource>(
    src: &mut S,
    mut offset: u64,
    dst: &mut [u8],
) -> Result<usize, StreamError<S::Error>> {
    let mut filled = 0usize;
    while filled < dst.len() {
        let n = src
            .read_at(offset, &mut dst[filled..])
            .map_err(StreamError::Source)?;
        if n == 0 {
            break;
        }
        let n = n.min(dst.len() - filled);
        filled += n;
        offset = offset.saturating_add(n as u64);
    }
    Ok(filled)
}

fn read_exact_at<S: AudioSource>(
    src: &mut S,
    offset: u64,
    dst: &mut [u8],
) -> Result<(), StreamError<S::Error>> {
    let n = read_up_to_at(src, offset, dst)?;
    if n < dst.len() {
        return Err(StreamError::Audio(AudioError::UnexpectedEof));
    }
    Ok(())
}

fn read_vec_exact_at<S: AudioSource>(
    src: &mut S,
    offset: u64,
    len: usize,
    limits: &DecodeLimits,
) -> Result<Vec<u8>, StreamError<S::Error>> {
    limits.check_bytes(len)?;
    let mut buf = Vec::new();
    try_reserve_exact(&mut buf, len)?;
    buf.resize(len, 0);
    read_exact_at(src, offset, &mut buf)?;
    Ok(buf)
}

fn open_wav<S: AudioSource>(
    src: &mut S,
    limits: &DecodeLimits,
) -> Result<(AudioInfo, Backend), StreamError<S::Error>> {
    let mut head = [0u8; 12];
    read_exact_at(src, 0, &mut head)?;
    let is_rf64 = match &head[..4] {
        b"RIFF" => false,
        b"RF64" => true,
        _ => return Err(AudioError::InvalidSignature.into()),
    };
    if &head[8..12] != b"WAVE" {
        return Err(AudioError::InvalidSignature.into());
    }
    let header_size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
    let mut pos = 12u64;
    let mut ds64_riff = None;
    let mut ds64_data = None;
    let mut ds64_table: Vec<([u8; 4], u64)> = Vec::new();

    if is_rf64 {
        let mut ch = [0u8; 8];
        read_exact_at(src, pos, &mut ch)?;
        if &ch[..4] != b"ds64" {
            return Err(AudioError::InvalidChunk.into());
        }
        let size = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as usize;
        if !(DS64_HEADER_LEN..=MAX_HEADER_CHUNK_BYTES).contains(&size) {
            return Err(AudioError::InvalidChunk.into());
        }
        let payload = read_vec_exact_at(src, pos + 8, size, limits)?;
        ds64_riff = Some(u64::from_le_bytes([
            payload[0], payload[1], payload[2], payload[3], payload[4], payload[5], payload[6],
            payload[7],
        ]));
        ds64_data = Some(u64::from_le_bytes([
            payload[8], payload[9], payload[10], payload[11], payload[12], payload[13],
            payload[14], payload[15],
        ]));
        let table_len =
            u32::from_le_bytes([payload[24], payload[25], payload[26], payload[27]]) as usize;
        let table_bytes = table_len
            .checked_mul(DS64_ENTRY_LEN)
            .ok_or(AudioError::InvalidChunk)?;
        if DS64_HEADER_LEN
            .checked_add(table_bytes)
            .is_none_or(|n| n > payload.len())
        {
            return Err(AudioError::InvalidChunk.into());
        }
        try_reserve_exact(&mut ds64_table, table_len)?;
        for entry in payload[DS64_HEADER_LEN..DS64_HEADER_LEN + table_bytes].chunks_exact(DS64_ENTRY_LEN) {
            let id = [entry[0], entry[1], entry[2], entry[3]];
            let sz = u64::from_le_bytes([
                entry[4], entry[5], entry[6], entry[7], entry[8], entry[9], entry[10], entry[11],
            ]);
            ds64_table.push((id, sz));
        }
        pos = pos
            .saturating_add(8)
            .saturating_add(size as u64)
            .saturating_add((size & 1) as u64);
    }

    let container_size = match ds64_riff {
        Some(rs) if header_size == RF64_SENTINEL => rs,
        _ => u64::from(header_size),
    };
    let mut end = container_size.saturating_add(8);
    if let Some(total) = src.len() {
        end = end.min(total);
    }

    let mut fmt_buf: Option<Vec<u8>> = None;
    let mut data_span: Option<(u64, u64)> = None;
    let mut ds64_next = 0usize;

    for _ in 0..MAX_METADATA_BLOCKS {
        if pos.saturating_add(8) > end {
            break;
        }
        let mut ch = [0u8; 8];
        let got = read_up_to_at(src, pos, &mut ch)?;
        if got == 0 {
            break;
        }
        if got < 8 {
            return Err(AudioError::UnexpectedEof.into());
        }
        let id = [ch[0], ch[1], ch[2], ch[3]];
        let raw_size = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]);
        let size_u64 = if raw_size == RF64_SENTINEL {
            if !is_rf64 {
                return Err(AudioError::UnexpectedEof.into());
            }
            if id == *b"data" {
                ds64_data.take().ok_or(AudioError::InvalidChunk)?
            } else {
                let Some(rel) = ds64_table[ds64_next..].iter().position(|(k, _)| *k == id) else {
                    return Err(AudioError::InvalidChunk.into());
                };
                let idx = ds64_next + rel;
                let sz = ds64_table[idx].1;
                ds64_next = idx + 1;
                sz
            }
        } else {
            u64::from(raw_size)
        };

        let payload_start = pos + 8;
        if size_u64 > end.saturating_sub(payload_start) {
            return Err(AudioError::UnexpectedEof.into());
        }
        if id == *b"fmt " {
            if size_u64 > MAX_HEADER_CHUNK_BYTES as u64 {
                return Err(AudioError::InvalidChunk.into());
            }
            fmt_buf = Some(read_vec_exact_at(src, payload_start, size_u64 as usize, limits)?);
        } else if id == *b"data" {
            data_span = Some((payload_start, size_u64));
        }
        if fmt_buf.is_some() && data_span.is_some() {
            break;
        }
        pos = payload_start
            .saturating_add(size_u64)
            .saturating_add(size_u64 & 1);
    }

    let fmt_payload = fmt_buf.ok_or(AudioError::MissingData)?;
    let (data_offset, data_len) = data_span.ok_or(AudioError::MissingData)?;
    let info = wav::parse_fmt_info(&fmt_payload, is_rf64, data_len)?;
    limits.validate_stream(info.sample_rate, info.channels)?;
    Ok((
        info.to_audio_info(),
        Backend::Wav {
            info,
            data_offset,
            cur_frame: 0,
            raw_buf: Vec::new(),
        },
    ))
}

fn open_aiff<S: AudioSource>(
    src: &mut S,
    limits: &DecodeLimits,
) -> Result<(AudioInfo, Backend), StreamError<S::Error>> {
    let mut head = [0u8; 12];
    read_exact_at(src, 0, &mut head)?;
    if &head[..4] != b"FORM" {
        return Err(AudioError::InvalidSignature.into());
    }
    let is_aifc = match &head[8..12] {
        b"AIFF" => false,
        b"AIFC" => true,
        _ => return Err(AudioError::InvalidSignature.into()),
    };
    let form_size = u64::from(u32::from_be_bytes([head[4], head[5], head[6], head[7]]));
    if form_size < 4 {
        return Err(AudioError::InvalidChunk.into());
    }
    let mut end = form_size.saturating_add(8);
    if let Some(total) = src.len() {
        end = end.min(total);
    }

    let mut pos = 12u64;
    let mut comm: Option<AiffInfo> = None;
    let mut ssnd: Option<(u64, u64)> = None;

    for _ in 0..MAX_METADATA_BLOCKS {
        if pos.saturating_add(8) > end {
            break;
        }
        let mut ch = [0u8; 8];
        let got = read_up_to_at(src, pos, &mut ch)?;
        if got == 0 {
            break;
        }
        if got < 8 {
            return Err(AudioError::UnexpectedEof.into());
        }
        let id = [ch[0], ch[1], ch[2], ch[3]];
        let size_u64 = u64::from(u32::from_be_bytes([ch[4], ch[5], ch[6], ch[7]]));
        let payload_start = pos + 8;
        if size_u64 > end.saturating_sub(payload_start) {
            return Err(AudioError::UnexpectedEof.into());
        }
        if id == *b"COMM" {
            if size_u64 > MAX_HEADER_CHUNK_BYTES as u64 {
                return Err(AudioError::InvalidChunk.into());
            }
            let payload = read_vec_exact_at(src, payload_start, size_u64 as usize, limits)?;
            comm = Some(aiff::parse_comm_info(&payload, is_aifc)?);
        } else if id == *b"SSND" {
            if size_u64 < SSND_HEADER_LEN {
                return Err(AudioError::InvalidChunk.into());
            }
            let mut sh = [0u8; 8];
            read_exact_at(src, payload_start, &mut sh)?;
            let skip = u64::from(u32::from_be_bytes([sh[0], sh[1], sh[2], sh[3]]));
            let avail = size_u64 - SSND_HEADER_LEN;
            if skip > avail {
                return Err(AudioError::InvalidChunk.into());
            }
            ssnd = Some((payload_start + SSND_HEADER_LEN + skip, avail - skip));
        }
        if comm.is_some() && ssnd.is_some() {
            break;
        }
        pos = payload_start
            .saturating_add(size_u64)
            .saturating_add(size_u64 & 1);
    }

    let info = comm.ok_or(AudioError::MissingData)?;
    let (data_offset, data_len) = match ssnd {
        Some(span) => span,
        None if info.total_frames == 0 => (0, 0),
        None => return Err(AudioError::MissingData.into()),
    };
    let required = info
        .total_frames
        .checked_mul(u64::from(info.channels))
        .and_then(|s| s.checked_mul(u64::from(info.bits_per_sample / 8)))
        .ok_or(AudioError::UnexpectedEof)?;
    if required > data_len {
        return Err(AudioError::UnexpectedEof.into());
    }
    limits.validate_stream(info.sample_rate, info.channels)?;
    Ok((
        info.to_audio_info(),
        Backend::Aiff {
            info,
            data_offset,
            cur_frame: 0,
            raw_buf: Vec::new(),
        },
    ))
}

fn open_flac<S: AudioSource>(
    src: &mut S,
    limits: &DecodeLimits,
) -> Result<(AudioInfo, Backend), StreamError<S::Error>> {
    let mut magic = [0u8; 4];
    read_exact_at(src, 0, &mut magic)?;
    if &magic != b"fLaC" {
        return Err(AudioError::InvalidSignature.into());
    }
    let src_len = src.len();
    let mut pos = 4u64;
    let mut stream_info: Option<FlacStreamInfo> = None;
    let mut seek_table: Vec<FlacSeekPoint> = Vec::new();
    let mut saw_last = false;

    for _ in 0..MAX_METADATA_BLOCKS {
        let mut bh = [0u8; 4];
        read_exact_at(src, pos, &mut bh)?;
        let is_last = (bh[0] & 0x80) != 0;
        let block_type = bh[0] & 0x7F;
        if block_type == 127 {
            return Err(AudioError::InvalidHeader.into());
        }
        let len = u32::from_be_bytes([0, bh[1], bh[2], bh[3]]) as usize;
        pos = pos.checked_add(4).ok_or(AudioError::UnexpectedEof)?;
        let payload_end = pos
            .checked_add(len as u64)
            .ok_or(AudioError::UnexpectedEof)?;
        if src_len.is_some_and(|total| payload_end > total) {
            return Err(AudioError::UnexpectedEof.into());
        }

        match (stream_info.is_none(), block_type) {
            (true, 0) => {
                if len != STREAMINFO_LEN {
                    return Err(AudioError::InvalidHeader.into());
                }
                let mut si = [0u8; STREAMINFO_LEN];
                read_exact_at(src, pos, &mut si)?;
                stream_info = Some(flac::parse_stream_info(&si)?);
            }
            (true, _) | (false, 0) => return Err(AudioError::InvalidHeader.into()),
            (false, 3) => {
                if !len.is_multiple_of(SEEKPOINT_LEN) {
                    return Err(AudioError::InvalidHeader.into());
                }
                if len <= MAX_SEEKPOINTS * SEEKPOINT_LEN && len <= limits.max_bytes {
                    let raw = read_vec_exact_at(src, pos, len, limits)?;
                    seek_table.clear();
                    try_reserve_exact(&mut seek_table, len / SEEKPOINT_LEN)?;
                    for rec in raw.chunks_exact(SEEKPOINT_LEN) {
                        let sample_number = u64::from_be_bytes([
                            rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7],
                        ]);
                        if sample_number == u64::MAX {
                            continue;
                        }
                        let stream_offset = u64::from_be_bytes([
                            rec[8], rec[9], rec[10], rec[11], rec[12], rec[13], rec[14], rec[15],
                        ]);
                        seek_table.push(FlacSeekPoint {
                            sample_number,
                            stream_offset,
                        });
                    }
                    seek_table.sort_unstable_by_key(|sp| sp.sample_number);
                }
            }
            (false, _) => {}
        }

        pos = payload_end;
        if is_last {
            saw_last = true;
            break;
        }
    }

    if !saw_last {
        return Err(AudioError::InvalidHeader.into());
    }
    let info = stream_info.ok_or(AudioError::MissingData)?;
    limits.validate_stream(info.sample_rate, info.channels)?;
    Ok((
        info.to_audio_info(),
        Backend::Flac {
            info,
            data_start: pos,
            file_pos: pos,
            seek_table,
            buf: Vec::new(),
            buf_pos: 0,
            scratch: Vec::new(),
            cur_frame: 0,
            skip_frames: 0,
            src_eof: false,
            eof: false,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn next_flac_chunk<S: AudioSource>(
    src: &mut S,
    limits: &DecodeLimits,
    info: &FlacStreamInfo,
    file_pos: &mut u64,
    buf: &mut Vec<u8>,
    buf_pos: &mut usize,
    scratch: &mut Vec<i64>,
    cur_frame: &mut u64,
    skip_frames: &mut u64,
    src_eof: &mut bool,
    eof: &mut bool,
    out: &mut Vec<f32>,
) -> Result<usize, StreamError<S::Error>> {
    if *eof {
        return Ok(0);
    }
    let max_buf = MAX_FLAC_FRAME_BUF.min(limits.max_bytes);
    let initial = if info.max_frame_size > 0 {
        (info.max_frame_size as usize).clamp(4_096, INITIAL_FLAC_BUF)
    } else {
        INITIAL_FLAC_BUF
    };

    loop {
        if *buf_pos >= buf.len() {
            buf.clear();
            *buf_pos = 0;
            if *src_eof {
                *eof = true;
                return Ok(0);
            }
            let want = initial.min(max_buf);
            if want == 0 {
                return Err(AudioError::MemoryLimitExceeded {
                    needed: Some(1),
                    max: max_buf,
                }
                .into());
            }
            let n = append_from_source(src, file_pos, buf, want)?;
            if n == 0 {
                *src_eof = true;
                *eof = true;
                return Ok(0);
            }
        }

        out.clear();
        match flac::decode_flac_frame_prefix(&buf[*buf_pos..], info, limits, scratch, out) {
            Ok((block_size, consumed)) => {
                *buf_pos += consumed;
                let bs = block_size as u64;
                *cur_frame = cur_frame.saturating_add(bs);
                if *skip_frames >= bs {
                    *skip_frames -= bs;
                    continue;
                }
                if *skip_frames > 0 {
                    let drop_frames = *skip_frames as usize;
                    let drop_samples = drop_frames * usize::from(info.channels);
                    out.drain(..drop_samples);
                    *skip_frames = 0;
                    return Ok(block_size - drop_frames);
                }
                return Ok(block_size);
            }
            Err(AudioError::UnexpectedEof) => {
                if *src_eof {
                    return Err(AudioError::UnexpectedEof.into());
                }
                if *buf_pos > 0 {
                    buf.drain(..*buf_pos);
                    *buf_pos = 0;
                }
                if buf.len() >= max_buf {
                    return Err(AudioError::MemoryLimitExceeded {
                        needed: None,
                        max: max_buf,
                    }
                    .into());
                }
                let grow = buf.len().max(initial).min(max_buf - buf.len());
                let n = append_from_source(src, file_pos, buf, grow)?;
                if n == 0 {
                    *src_eof = true;
                    return Err(AudioError::UnexpectedEof.into());
                }
            }
            Err(err) => return Err(err.into()),
        }
    }
}

fn append_from_source<S: AudioSource>(
    src: &mut S,
    file_pos: &mut u64,
    buf: &mut Vec<u8>,
    want: usize,
) -> Result<usize, StreamError<S::Error>> {
    let start = buf.len();
    try_reserve_exact(buf, want)?;
    buf.resize(start + want, 0);
    let n = read_up_to_at(src, *file_pos, &mut buf[start..])?;
    buf.truncate(start + n);
    *file_pos = file_pos.saturating_add(n as u64);
    Ok(n)
}
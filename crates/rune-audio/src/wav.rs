//! RIFF `WAVE` and EBU Tech 3306 `RF64` decoder.
//!
//! Supports unsigned 8-bit and signed 16/24/32-bit little-endian PCM, 32/64-bit IEEE 754 float,
//! ITU-T G.711 A-law and µ-law, and `WAVE_FORMAT_EXTENSIBLE` (with PCM, IEEE float, A-law, and
//! µ-law subformat GUIDs). Unknown chunks are skipped with RIFF's even-byte pad handling, and
//! `data` chunks may appear before `fmt `.

#[cfg(test)]
#[path = "pcm_fast_tests.rs"]
mod pcm_fast_tests;

use alloc::vec::Vec;
use core::mem::size_of;

use crate::error::{AudioError, DecodeLimits, try_reserve_exact};
use crate::probe::AudioFormat;
use crate::{AudioInfo, DecodedAudio};

const WAVE_FORMAT_PCM: u16 = 0x0001;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
const WAVE_FORMAT_ALAW: u16 = 0x0006;
const WAVE_FORMAT_MULAW: u16 = 0x0007;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

const RF64_SENTINEL: u32 = 0xFFFF_FFFF;
const DS64_HEADER_LEN: usize = 28;
const DS64_ENTRY_LEN: usize = 12;
const MAX_DS64_ENTRIES: usize = 65_536;
/// Stack-tile size in samples and minimum 8-bit sample count to populate a stack LUT.
const PCM_TILE: usize = 256;

/// `KSDATAFORMAT_SUBTYPE_PCM` (`00000001-0000-0010-8000-00aa00389b71`).
const SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (`00000003-0000-0010-8000-00aa00389b71`).
const SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
/// `KSDATAFORMAT_SUBTYPE_ALAW` (`00000006-0000-0010-8000-00aa00389b71`).
const SUBTYPE_ALAW: [u8; 16] = [
    0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
/// `KSDATAFORMAT_SUBTYPE_MULAW` (`00000007-0000-0010-8000-00aa00389b71`).
const SUBTYPE_MULAW: [u8; 16] = [
    0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Sample encoding declared by a WAV `fmt ` chunk (or its `WAVE_FORMAT_EXTENSIBLE` subformat).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WavEncoding {
    /// Linear PCM (8-bit unsigned, or 16/24/32-bit signed little-endian).
    Pcm,
    /// IEEE 754 floating-point PCM (32-bit or 64-bit little-endian).
    IeeeFloat,
    /// ITU-T G.711 A-law companded 8-bit PCM.
    Alaw,
    /// ITU-T G.711 µ-law companded 8-bit PCM.
    Mulaw,
}

/// Parsed metadata for a `RIFF`/`WAVE` or `RF64`/`WAVE` stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WavInfo {
    /// Sample encoding.
    pub encoding: WavEncoding,
    /// Number of interleaved channels.
    pub channels: u16,
    /// Sample rate in hertz.
    pub sample_rate: u32,
    /// Container bit width per sample (`8`, `16`, `24`, `32`, or `64`).
    pub bits_per_sample: u16,
    /// Significant bits per sample (`bits_per_sample` when not specified via extensible header).
    pub valid_bits_per_sample: u16,
    /// Byte stride between consecutive interleaved frames.
    pub block_align: u16,
    /// Speaker-position bitmask from `WAVE_FORMAT_EXTENSIBLE`, or `0` for basic headers.
    pub channel_mask: u32,
    /// Whether the container used the 64-bit `RF64` header with a `ds64` chunk.
    pub is_rf64: bool,
    /// Total number of complete interleaved frames present in the `data` chunk.
    pub total_frames: u64,
}

impl WavInfo {
    /// Converts this WAV header into a format-neutral [`AudioInfo`].
    #[inline]
    pub const fn to_audio_info(self) -> AudioInfo {
        AudioInfo {
            format: AudioFormat::Wav,
            sample_rate: self.sample_rate,
            channels: self.channels,
            bits_per_sample: Some(self.bits_per_sample),
            total_frames: Some(self.total_frames),
        }
    }
}

enum Ds64Table<'a> {
    Sequential {
        table: &'a [u8],
        next: usize,
    },
    Indexed {
        table: &'a [u8],
        order: Vec<u32>,
        groups: Vec<([u8; 4], u32, u32)>,
    },
}

impl Ds64Table<'_> {
    fn take_chunk(&mut self, id: &[u8; 4], limits: &DecodeLimits) -> Result<Option<u64>, AudioError> {
        let (table, start) = match self {
            Self::Sequential { table, next } => {
                let count = table.len() / DS64_ENTRY_LEN;
                if *next >= count {
                    return Ok(None);
                }
                if ds64_entry_id(table, *next) == *id {
                    let size = ds64_entry_size(table, *next);
                    *next += 1;
                    return Ok(Some(size));
                }
                (*table, *next)
            }
            Self::Indexed { table, order, groups } => {
                return Ok(take_indexed(table, order, groups, id));
            }
        };

        let count = table.len() / DS64_ENTRY_LEN;
        let remaining = count - start;
        let order_bytes = remaining.saturating_mul(size_of::<u32>());
        limits.check_bytes(order_bytes)?;
        let mut order = Vec::new();
        try_reserve_exact(&mut order, remaining)?;
        for idx in start..count {
            order.push(idx as u32);
        }
        order.sort_unstable_by_key(|&i| (ds64_entry_id(table, i as usize), i));

        let mut distinct = 0usize;
        let mut prev: Option<[u8; 4]> = None;
        for &idx in &order {
            let cur = ds64_entry_id(table, idx as usize);
            if prev != Some(cur) {
                distinct += 1;
                prev = Some(cur);
            }
        }
        let group_bytes = distinct.saturating_mul(size_of::<([u8; 4], u32, u32)>());
        let total_bytes = order_bytes
            .checked_add(group_bytes)
            .ok_or(AudioError::MemoryLimitExceeded {
                needed: None,
                max: limits.max_bytes,
            })?;
        limits.check_bytes(total_bytes)?;
        let mut groups = Vec::new();
        try_reserve_exact(&mut groups, distinct)?;
        let mut run_start = 0usize;
        while run_start < order.len() {
            let cur = ds64_entry_id(table, order[run_start] as usize);
            let mut run_end = run_start + 1;
            while run_end < order.len() && ds64_entry_id(table, order[run_end] as usize) == cur {
                run_end += 1;
            }
            groups.push((cur, run_start as u32, run_end as u32));
            run_start = run_end;
        }
        let found = take_indexed(table, &order, &mut groups, id);
        *self = Self::Indexed { table, order, groups };
        Ok(found)
    }
}

fn take_indexed(
    table: &[u8],
    order: &[u32],
    groups: &mut [([u8; 4], u32, u32)],
    id: &[u8; 4],
) -> Option<u64> {
    let pos = groups.binary_search_by_key(id, |entry| entry.0).ok()?;
    let (_, cursor, end) = &mut groups[pos];
    if *cursor >= *end {
        return None;
    }
    let entry_idx = order[*cursor as usize] as usize;
    *cursor += 1;
    Some(ds64_entry_size(table, entry_idx))
}

#[inline]
fn ds64_entry_id(table: &[u8], idx: usize) -> [u8; 4] {
    let off = idx * DS64_ENTRY_LEN;
    [table[off], table[off + 1], table[off + 2], table[off + 3]]
}

#[inline]
fn ds64_entry_size(table: &[u8], idx: usize) -> u64 {
    let off = idx * DS64_ENTRY_LEN + 4;
    read_u64_le(&table[off..off + 8])
}

struct Ds64<'a> {
    riff_size: u64,
    data_size: Option<u64>,
    table: Ds64Table<'a>,
}

#[derive(Clone, Copy)]
struct WavFmt {
    encoding: WavEncoding,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    valid_bits_per_sample: u16,
    block_align: u16,
    channel_mask: u32,
}

struct ParsedWav<'a> {
    info: WavInfo,
    data: &'a [u8],
}

/// Probes a `RIFF`/`WAVE` or `RF64`/`WAVE` stream without decoding sample data.
pub fn probe_wav(bytes: &[u8]) -> Result<WavInfo, AudioError> {
    Ok(parse_container(bytes, &DecodeLimits::default())?.info)
}

/// Decodes a `RIFF`/`WAVE` or `RF64`/`WAVE` stream to interleaved `f32` samples in `[-1.0, 1.0]`
/// using [`DecodeLimits::default`].
pub fn decode_wav(bytes: &[u8]) -> Result<DecodedAudio, AudioError> {
    decode_wav_with_limits(bytes, &DecodeLimits::default())
}

/// Decodes a `RIFF`/`WAVE` or `RF64`/`WAVE` stream to interleaved `f32` samples in `[-1.0, 1.0]`,
/// enforcing `limits` before allocating output storage.
pub fn decode_wav_with_limits(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<DecodedAudio, AudioError> {
    let mut samples = Vec::new();
    let wav_info = decode_wav_into(bytes, limits, &mut samples)?;
    Ok(DecodedAudio {
        info: wav_info.to_audio_info(),
        samples,
    })
}

/// Decodes a `RIFF`/`WAVE` or `RF64`/`WAVE` stream into `out`, clearing any previous contents and
/// reusing capacity when sufficient.
pub fn decode_wav_into(
    bytes: &[u8],
    limits: &DecodeLimits,
    out: &mut Vec<f32>,
) -> Result<WavInfo, AudioError> {
    let parsed = parse_container(bytes, limits)?;
    let info = parsed.info;
    limits.validate_stream(info.sample_rate, info.channels)?;
    let total_samples = limits.checked_sample_count(info.total_frames, info.channels)?;

    out.clear();
    try_reserve_exact(out, total_samples)?;

    decode_wav_pcm_chunk(&info, parsed.data, out)?;
    Ok(info)
}

/// Appends decoded interleaved `f32` samples for a slice of whole WAV frames into `out`.
pub(crate) fn decode_wav_pcm_chunk(
    info: &WavInfo,
    data: &[u8],
    out: &mut Vec<f32>,
) -> Result<(), AudioError> {
    let stride = usize::from(info.block_align);
    let channels = usize::from(info.channels);
    let total_samples = (data.len() / stride) * channels;
    match (info.encoding, info.bits_per_sample) {
        (WavEncoding::Pcm, 8) => decode_wav_u8(data, stride, channels, total_samples, out, |b| (f32::from(b) - 128.0) * (1.0 / 128.0)),
        (WavEncoding::Pcm, 16) => decode_wav_samples(data, stride, channels, out, sample_i16_le),
        (WavEncoding::Pcm, 24) => decode_wav_samples(data, stride, channels, out, sample_i24_le),
        (WavEncoding::Pcm, 32) => decode_wav_samples(data, stride, channels, out, sample_i32_le),
        (WavEncoding::IeeeFloat, 32) => decode_wav_samples(data, stride, channels, out, |s| sanitize_f32(f32::from_le_bytes(s))),
        (WavEncoding::IeeeFloat, 64) => decode_wav_samples(data, stride, channels, out, |s| sanitize_f64(f64::from_le_bytes(s))),
        (WavEncoding::Alaw, 8) => decode_wav_u8(data, stride, channels, total_samples, out, |b| f32::from(decode_alaw(b)) * (1.0 / 32_768.0)),
        (WavEncoding::Mulaw, 8) => decode_wav_u8(data, stride, channels, total_samples, out, |b| f32::from(decode_mulaw(b)) * (1.0 / 32_768.0)),
        _ => return Err(AudioError::UnsupportedFormat),
    }
    Ok(())
}

/// Parses a `fmt ` chunk payload and validates frame alignment against `data_len`.
pub(crate) fn parse_fmt_info(
    payload: &[u8],
    is_rf64: bool,
    data_len: u64,
) -> Result<WavInfo, AudioError> {
    let fmt = parse_fmt(payload)?;
    let bytes_per_sample = usize::from(fmt.bits_per_sample / 8);
    let min_align = bytes_per_sample
        .checked_mul(usize::from(fmt.channels))
        .ok_or(AudioError::InvalidHeader)?;
    let stride = usize::from(fmt.block_align);
    if fmt.channels == 0 || fmt.sample_rate == 0 || stride == 0 || stride < min_align {
        return Err(AudioError::InvalidHeader);
    }
    Ok(WavInfo {
        encoding: fmt.encoding,
        channels: fmt.channels,
        sample_rate: fmt.sample_rate,
        bits_per_sample: fmt.bits_per_sample,
        valid_bits_per_sample: fmt.valid_bits_per_sample,
        block_align: fmt.block_align,
        channel_mask: fmt.channel_mask,
        is_rf64,
        total_frames: data_len / (stride as u64),
    })
}

/// Decodes contiguous `N`-byte samples into `out` in `PCM_TILE`-sample stack tiles.
pub(crate) fn decode_flat_tiled<const N: usize, F: FnMut([u8; N]) -> f32>(
    data: &[u8],
    out: &mut Vec<f32>,
    mut decode: F,
) {
    let chunks = data.as_chunks::<N>().0;
    if chunks.is_empty() {
        return;
    }
    let mut tile = [0.0f32; PCM_TILE];
    for block in chunks.chunks(PCM_TILE) {
        for (dst, &bytes) in tile.iter_mut().zip(block) {
            *dst = decode(bytes);
        }
        out.extend_from_slice(&tile[..block.len()]);
    }
}

/// Decodes contiguous 8-bit samples via a stack LUT (zero static `.rodata`) when `>= PCM_TILE`.
pub(crate) fn decode_flat_u8<F: Fn(u8) -> f32>(data: &[u8], out: &mut Vec<f32>, decode: F) {
    if data.len() >= PCM_TILE {
        let lut = build_u8_lut(decode);
        decode_flat_u8_lut(data, &lut, out);
    } else {
        decode_flat_tiled(data, out, |[b]: [u8; 1]| decode(b));
    }
}

fn decode_wav_samples<const N: usize, F: FnMut([u8; N]) -> f32>(
    data: &[u8], stride: usize, channels: usize, out: &mut Vec<f32>, decode: F,
) {
    let frame_bytes = channels * N;
    if stride == frame_bytes {
        decode_flat_tiled(&data[..(data.len() / stride) * stride], out, decode);
    } else {
        decode_strided_tiled(data, stride, frame_bytes, out, decode);
    }
}

fn decode_wav_u8<F: Fn(u8) -> f32>(
    data: &[u8], stride: usize, channels: usize, total: usize, out: &mut Vec<f32>, decode: F,
) {
    if stride == channels {
        decode_flat_u8(&data[..(data.len() / stride) * stride], out, decode);
    } else if total >= PCM_TILE {
        let lut = build_u8_lut(decode);
        decode_strided_u8_lut(data, stride, channels, &lut, out);
    } else {
        decode_strided_tiled(data, stride, channels, out, |[b]: [u8; 1]| decode(b));
    }
}

fn decode_strided_tiled<const N: usize, F: FnMut([u8; N]) -> f32>(
    data: &[u8], stride: usize, frame_bytes: usize, out: &mut Vec<f32>, mut decode: F,
) {
    if data.len() < stride {
        return;
    }
    let mut tile = [0.0f32; PCM_TILE];
    let mut filled = 0usize;
    for frame in data.chunks_exact(stride) {
        let mut rem = frame[..frame_bytes].as_chunks::<N>().0;
        while !rem.is_empty() {
            let take = rem.len().min(PCM_TILE - filled);
            let (head, tail) = rem.split_at(take);
            for (dst, &bytes) in tile[filled..filled + take].iter_mut().zip(head) {
                *dst = decode(bytes);
            }
            filled += take;
            rem = tail;
            if filled == PCM_TILE {
                out.extend_from_slice(&tile);
                filled = 0;
            }
        }
    }
    if filled > 0 {
        out.extend_from_slice(&tile[..filled]);
    }
}

fn build_u8_lut<F: Fn(u8) -> f32>(decode: F) -> [f32; 256] {
    let mut lut = [0.0f32; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = decode(i as u8);
    }
    lut
}

fn decode_flat_u8_lut(data: &[u8], lut: &[f32; 256], out: &mut Vec<f32>) {
    decode_flat_tiled(data, out, |[b]: [u8; 1]| lut[usize::from(b)]);
}

fn decode_strided_u8_lut(data: &[u8], stride: usize, frame_bytes: usize, lut: &[f32; 256], out: &mut Vec<f32>) {
    decode_strided_tiled(data, stride, frame_bytes, out, |[b]: [u8; 1]| lut[usize::from(b)]);
}

fn parse_container<'a>(bytes: &'a [u8], limits: &DecodeLimits) -> Result<ParsedWav<'a>, AudioError> {
    if bytes.len() < 12 {
        if bytes.len() >= 4 && &bytes[..4] != b"RIFF" && &bytes[..4] != b"RF64" {
            return Err(AudioError::InvalidSignature);
        }
        return Err(AudioError::UnexpectedEof);
    }
    let is_rf64 = match &bytes[..4] {
        b"RIFF" => false,
        b"RF64" => true,
        _ => return Err(AudioError::InvalidSignature),
    };
    if &bytes[8..12] != b"WAVE" {
        return Err(AudioError::InvalidSignature);
    }

    let header_size = read_u32_le(&bytes[4..8]);
    let mut pos = 12usize;
    let mut ds64 = if is_rf64 {
        let (parsed_ds64, next_pos) = parse_ds64(bytes, pos)?;
        pos = next_pos;
        Some(parsed_ds64)
    } else {
        None
    };

    let container_size = match &ds64 {
        Some(d) if header_size == RF64_SENTINEL => d.riff_size,
        _ => u64::from(header_size),
    };
    let end = container_size.saturating_add(8).min(bytes.len() as u64) as usize;

    let mut fmt: Option<WavFmt> = None;
    let mut data: Option<&[u8]> = None;

    while pos.saturating_add(8) <= end {
        let id = [bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]];
        let raw_size = read_u32_le(&bytes[pos + 4..pos + 8]);
        let size_u64 = if raw_size == RF64_SENTINEL {
            let Some(d) = ds64.as_mut() else {
                return Err(AudioError::UnexpectedEof);
            };
            if id == *b"data" {
                d.data_size.take().ok_or(AudioError::InvalidChunk)?
            } else {
                d.table.take_chunk(&id, limits)?.ok_or(AudioError::InvalidChunk)?
            }
        } else {
            u64::from(raw_size)
        };

        let payload_start = pos + 8;
        let avail = (end - payload_start) as u64;
        if size_u64 > avail {
            return Err(AudioError::UnexpectedEof);
        }
        let size = size_u64 as usize;
        let payload_end = payload_start + size;
        let payload = &bytes[payload_start..payload_end];

        if id == *b"fmt " {
            fmt = Some(parse_fmt(payload)?);
        } else if id == *b"data" {
            data = Some(payload);
        }
        if fmt.is_some() && data.is_some() {
            break;
        }
        // RIFF chunks are padded to an even byte boundary when their payload length is odd.
        pos = payload_end.saturating_add(size & 1);
    }

    let fmt = fmt.ok_or(AudioError::MissingData)?;
    let data = data.ok_or(AudioError::MissingData)?;

    let bytes_per_sample = usize::from(fmt.bits_per_sample / 8);
    let min_align = bytes_per_sample
        .checked_mul(usize::from(fmt.channels))
        .ok_or(AudioError::InvalidHeader)?;
    let stride = usize::from(fmt.block_align);
    if fmt.channels == 0 || fmt.sample_rate == 0 || stride == 0 || stride < min_align {
        return Err(AudioError::InvalidHeader);
    }
    let total_frames = (data.len() / stride) as u64;

    let info = WavInfo {
        encoding: fmt.encoding,
        channels: fmt.channels,
        sample_rate: fmt.sample_rate,
        bits_per_sample: fmt.bits_per_sample,
        valid_bits_per_sample: fmt.valid_bits_per_sample,
        block_align: fmt.block_align,
        channel_mask: fmt.channel_mask,
        is_rf64,
        total_frames,
    };
    Ok(ParsedWav { info, data })
}

fn parse_ds64(bytes: &[u8], pos: usize) -> Result<(Ds64<'_>, usize), AudioError> {
    if bytes.len().saturating_sub(pos) < 8 {
        return Err(AudioError::UnexpectedEof);
    }
    if &bytes[pos..pos + 4] != b"ds64" {
        return Err(AudioError::InvalidChunk);
    }
    let size = usize::try_from(read_u32_le(&bytes[pos + 4..pos + 8]))
        .map_err(|_| AudioError::UnexpectedEof)?;
    if size < DS64_HEADER_LEN {
        return Err(AudioError::InvalidChunk);
    }
    let payload_start = pos + 8;
    let payload_end = payload_start.checked_add(size).ok_or(AudioError::UnexpectedEof)?;
    if payload_end > bytes.len() {
        return Err(AudioError::UnexpectedEof);
    }
    let payload = &bytes[payload_start..payload_end];
    let riff_size = read_u64_le(&payload[0..8]);
    let data_size = read_u64_le(&payload[8..16]);
    let table_len = usize::try_from(read_u32_le(&payload[24..28]))
        .map_err(|_| AudioError::InvalidChunk)?;
    if table_len > MAX_DS64_ENTRIES {
        return Err(AudioError::InvalidChunk);
    }
    let table_bytes = table_len
        .checked_mul(DS64_ENTRY_LEN)
        .ok_or(AudioError::InvalidChunk)?;
    if DS64_HEADER_LEN
        .checked_add(table_bytes)
        .is_none_or(|n| n > payload.len())
    {
        return Err(AudioError::InvalidChunk);
    }
    let table = &payload[DS64_HEADER_LEN..DS64_HEADER_LEN + table_bytes];
    let next_pos = payload_end.saturating_add(size & 1);
    Ok((
        Ds64 {
            riff_size,
            data_size: Some(data_size),
            table: Ds64Table::Sequential { table, next: 0 },
        },
        next_pos,
    ))
}

fn parse_fmt(payload: &[u8]) -> Result<WavFmt, AudioError> {
    if payload.len() < 16 {
        return Err(AudioError::InvalidHeader);
    }
    let tag = read_u16_le(&payload[0..2]);
    let channels = read_u16_le(&payload[2..4]);
    let sample_rate = read_u32_le(&payload[4..8]);
    let block_align = read_u16_le(&payload[12..14]);
    let bits_per_sample = read_u16_le(&payload[14..16]);

    let (encoding, valid_bits_per_sample, channel_mask) = match tag {
        WAVE_FORMAT_PCM => (WavEncoding::Pcm, bits_per_sample, 0),
        WAVE_FORMAT_IEEE_FLOAT => (WavEncoding::IeeeFloat, bits_per_sample, 0),
        WAVE_FORMAT_ALAW => (WavEncoding::Alaw, bits_per_sample, 0),
        WAVE_FORMAT_MULAW => (WavEncoding::Mulaw, bits_per_sample, 0),
        WAVE_FORMAT_EXTENSIBLE => {
            if payload.len() < 40 {
                return Err(AudioError::InvalidHeader);
            }
            let cb_size = read_u16_le(&payload[16..18]);
            if cb_size < 22 {
                return Err(AudioError::InvalidHeader);
            }
            let valid_raw = read_u16_le(&payload[18..20]);
            if valid_raw > bits_per_sample {
                return Err(AudioError::InvalidHeader);
            }
            let valid = if valid_raw == 0 { bits_per_sample } else { valid_raw };
            let mask = read_u32_le(&payload[20..24]);
            let sub = &payload[24..40];
            let enc = if sub == SUBTYPE_PCM {
                WavEncoding::Pcm
            } else if sub == SUBTYPE_IEEE_FLOAT {
                WavEncoding::IeeeFloat
            } else if sub == SUBTYPE_ALAW {
                WavEncoding::Alaw
            } else if sub == SUBTYPE_MULAW {
                WavEncoding::Mulaw
            } else {
                return Err(AudioError::UnsupportedFormat);
            };
            (enc, valid, mask)
        }
        _ => return Err(AudioError::UnsupportedFormat),
    };

    let supported_bits = match encoding {
        WavEncoding::Pcm => matches!(bits_per_sample, 8 | 16 | 24 | 32),
        WavEncoding::IeeeFloat => matches!(bits_per_sample, 32 | 64),
        WavEncoding::Alaw | WavEncoding::Mulaw => bits_per_sample == 8,
    };
    if !supported_bits {
        return Err(AudioError::UnsupportedFormat);
    }

    Ok(WavFmt {
        encoding,
        channels,
        sample_rate,
        bits_per_sample,
        valid_bits_per_sample,
        block_align,
        channel_mask,
    })
}

#[inline]
pub(crate) fn sample_i16_le(s: [u8; 2]) -> f32 {
    f32::from(i16::from_le_bytes(s)) * (1.0 / 32_768.0)
}

#[inline]
pub(crate) fn sample_i24_le(s: [u8; 3]) -> f32 {
    let raw = i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8;
    (raw as f32) * (1.0 / 8_388_608.0)
}

#[inline]
pub(crate) fn sample_i32_le(s: [u8; 4]) -> f32 {
    (f64::from(i32::from_le_bytes(s)) * (1.0 / 2_147_483_648.0)) as f32
}

#[inline]
pub(crate) fn sanitize_f32(v: f32) -> f32 {
    if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 }
}

#[inline]
fn sanitize_f64(v: f64) -> f32 {
    if v.is_finite() {
        v.clamp(-1.0, 1.0) as f32
    } else {
        0.0
    }
}

/// Decodes one ITU-T G.711 A-law byte into signed 16-bit linear PCM.
#[inline]
fn decode_alaw(byte: u8) -> i16 {
    let a = byte ^ 0x55;
    let sign = a & 0x80;
    let exponent = (a >> 4) & 0x07;
    let mut sample = i32::from(a & 0x0F) << 4;
    sample += if exponent == 0 { 0x08 } else { 0x108 };
    if exponent > 1 {
        sample <<= exponent - 1;
    }
    if sign != 0 { sample as i16 } else { (-sample) as i16 }
}

/// Decodes one ITU-T G.711 µ-law byte into signed 16-bit linear PCM.
#[inline]
fn decode_mulaw(byte: u8) -> i16 {
    let u = !byte;
    let sign = u & 0x80;
    let exponent = (u >> 4) & 0x07;
    let mantissa = i32::from(u & 0x0F);
    let sample = (((mantissa << 3) + 0x84) << exponent) - 0x84;
    if sign != 0 { (-sample) as i16 } else { sample as i16 }
}

#[inline]
fn read_u16_le(s: &[u8]) -> u16 {
    u16::from_le_bytes([s[0], s[1]])
}

#[inline]
fn read_u32_le(s: &[u8]) -> u32 {
    u32::from_le_bytes([s[0], s[1], s[2], s[3]])
}

#[inline]
fn read_u64_le(s: &[u8]) -> u64 {
    u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
}

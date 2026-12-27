//! Native RFC 9639 FLAC decoder.
//!
//! Parses `fLaC` metadata headers (`STREAMINFO` and arbitrary skipped metadata blocks), validates
//! UTF-8 coded frame/sample numbers, CRC-8 frame headers, and CRC-16 frame footers, and decodes
//! `CONSTANT`, `VERBATIM`, `FIXED` (orders `0..=4`), and `LPC` (orders `1..=32`) subframes with
//! Rice/Rice2 residual coding, wasted-bit shifting, and `INDEPENDENT`, `LEFT_SIDE`, `RIGHT_SIDE`,
//! and `MID_SIDE` stereo decorrelation using overflow-safe 64-bit integer arithmetic.

mod bits;
#[cfg(test)]
#[path = "flac/fast_decode_tests.rs"]
mod fast_decode_tests;
mod subframe;

use alloc::vec::Vec;
use core::mem::size_of;

use crate::error::{AudioError, DecodeLimits, try_reserve_bounded, try_reserve_exact};
use crate::probe::AudioFormat;
use crate::{AudioInfo, DecodedAudio};

use self::bits::{BitReader, crc8, crc16, sample_bounds};
use self::subframe::decode_subframe;

const STREAMINFO_LEN: usize = 34;
const MIN_BLOCK_SIZE: u16 = 16;
const MAX_FRAME_HEADER_SAMPLE_RATE: u32 = 655_350;
/// Cap initial output pre-reservation relative to input length so tiny crafted `STREAMINFO`
/// headers cannot trigger a huge upfront allocation before frames are decoded.
const MAX_INITIAL_PREALLOC_SAMPLES: usize = 65_536;

/// Parsed RFC 9639 `STREAMINFO` metadata block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FlacStreamInfo {
    /// Minimum block size in interchannel samples (`16..=65_535`).
    pub min_block_size: u16,
    /// Maximum block size in interchannel samples (`min_block_size..=65_535`).
    pub max_block_size: u16,
    /// Minimum frame size in bytes, or `0` if unknown.
    pub min_frame_size: u32,
    /// Maximum frame size in bytes, or `0` if unknown.
    pub max_frame_size: u32,
    /// Sample rate in hertz (`1..=1_048_575`).
    pub sample_rate: u32,
    /// Number of audio channels (`1..=8`).
    pub channels: u16,
    /// Bits per sample (`4..=32`).
    pub bits_per_sample: u16,
    /// Total interchannel samples in the stream, or `0` if unknown.
    pub total_samples: u64,
    /// Unencoded audio MD5 signature, or all zeros if unset.
    pub md5: [u8; 16],
}

impl FlacStreamInfo {
    /// Converts this `STREAMINFO` block into a format-neutral [`AudioInfo`].
    #[inline]
    pub const fn to_audio_info(self) -> AudioInfo {
        AudioInfo {
            format: AudioFormat::Flac,
            sample_rate: self.sample_rate,
            channels: self.channels,
            bits_per_sample: Some(self.bits_per_sample),
            total_frames: if self.total_samples == 0 {
                None
            } else {
                Some(self.total_samples)
            },
        }
    }
}

#[derive(Clone, Copy)]
enum ChannelAssignment {
    Independent(u16),
    LeftSide,
    RightSide,
    MidSide,
}

impl ChannelAssignment {
    #[inline]
    const fn channels(self) -> u16 {
        match self {
            Self::Independent(n) => n,
            Self::LeftSide | Self::RightSide | Self::MidSide => 2,
        }
    }

    #[inline]
    const fn is_side_channel(self, channel: usize) -> bool {
        match self {
            Self::Independent(_) => false,
            Self::LeftSide | Self::MidSide => channel == 1,
            Self::RightSide => channel == 0,
        }
    }
}

struct FrameHeader {
    variable_block_size: bool,
    coded_number: u64,
    block_size: usize,
    sample_rate: u32,
    assignment: ChannelAssignment,
    bits_per_sample: u16,
}

#[derive(Clone, Copy)]
enum FrameCursor {
    Start,
    Fixed { next_frame: u64 },
    Variable { next_sample: u64 },
}

/// Probes a native FLAC stream's `STREAMINFO` block without decoding audio frames.
pub fn probe_flac(bytes: &[u8]) -> Result<FlacStreamInfo, AudioError> {
    Ok(parse_headers(bytes)?.0)
}

/// Decodes a native FLAC stream to interleaved `f32` samples in `[-1.0, 1.0]` using
/// [`DecodeLimits::default`].
pub fn decode_flac(bytes: &[u8]) -> Result<DecodedAudio, AudioError> {
    decode_flac_with_limits(bytes, &DecodeLimits::default())
}

/// Decodes a native FLAC stream to interleaved `f32` samples in `[-1.0, 1.0]`, enforcing `limits`
/// before allocating decoded sample storage.
pub fn decode_flac_with_limits(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<DecodedAudio, AudioError> {
    let mut samples = Vec::new();
    let flac_info = decode_flac_into(bytes, limits, &mut samples)?;
    let channels = usize::from(flac_info.channels);
    let mut info = flac_info.to_audio_info();
    info.total_frames = Some((samples.len() / channels) as u64);
    Ok(DecodedAudio { info, samples })
}

/// Decodes a native FLAC stream into `out`, clearing any previous contents and reusing capacity
/// when sufficient.
pub fn decode_flac_into(
    bytes: &[u8],
    limits: &DecodeLimits,
    out: &mut Vec<f32>,
) -> Result<FlacStreamInfo, AudioError> {
    let (info, data_start) = parse_headers(bytes)?;
    limits.validate_stream(info.sample_rate, info.channels)?;

    out.clear();
    let initial_out_cap = out.capacity();
    let expected_samples = if info.total_samples > 0 {
        Some(limits.checked_sample_count(info.total_samples, info.channels)?)
    } else {
        None
    };

    let mut reader = BitReader::new(bytes, data_start);
    let mut scratch: Vec<i64> = Vec::new();
    let mut decoded_frames = 0u64;
    let mut cursor = FrameCursor::Start;

    while !reader.is_at_end() {
        let frame_start = reader.byte_pos();
        let header = parse_frame_header(&mut reader, bytes, frame_start, &info)?;
        validate_frame_header(&header, &info)?;
        let next_cursor = advance_frame_cursor(cursor, &header)?;
        let next_frames = decoded_frames
            .checked_add(header.block_size as u64)
            .ok_or(AudioError::MemoryLimitExceeded {
                needed: None,
                max: limits.max_bytes,
            })?;
        let _samples = limits.checked_sample_count(next_frames, info.channels)?;
        if info.total_samples > 0 && next_frames > info.total_samples {
            return Err(AudioError::InvalidData);
        }
        decode_frame_body(
            &mut reader,
            bytes,
            frame_start,
            &info,
            &header,
            limits,
            decoded_frames,
            initial_out_cap,
            expected_samples,
            false,
            &mut scratch,
            out,
        )?;
        decoded_frames = next_frames;
        cursor = next_cursor;
    }

    if info.total_samples > 0 && decoded_frames != info.total_samples {
        return Err(AudioError::UnexpectedEof);
    }
    Ok(info)
}

/// Decodes a single raw RFC 9639 FLAC frame payload (as carried in Ogg-FLAC, Matroska `A_FLAC`,
/// or ISO BMFF `fLaC` packets) and appends interleaved `f32` samples in `[-1.0, 1.0]` to `out`.
///
/// Reuses `scratch` across calls to avoid per-frame allocations. Returns the number of decoded
/// PCM frames per channel appended (`block_size`).
pub fn decode_flac_frame(
    frame: &[u8],
    info: &FlacStreamInfo,
    limits: &DecodeLimits,
    scratch: &mut Vec<i64>,
    out: &mut Vec<f32>,
) -> Result<usize, AudioError> {
    limits.validate_stream(info.sample_rate, info.channels)?;
    let channels = usize::from(info.channels);
    if !out.len().is_multiple_of(channels) {
        return Err(AudioError::InvalidData);
    }
    let decoded_frames = (out.len() / channels) as u64;
    decode_flac_frame_with_offset(frame, info, limits, decoded_frames, scratch, out)
}

/// Decodes a single FLAC frame while checking `raw_frames_decoded + block_size` against
/// `limits.max_frames` independently of discarded samples removed from `out`.
pub(crate) fn decode_flac_frame_with_offset(
    frame: &[u8],
    info: &FlacStreamInfo,
    limits: &DecodeLimits,
    raw_frames_decoded: u64,
    scratch: &mut Vec<i64>,
    out: &mut Vec<f32>,
) -> Result<usize, AudioError> {
    limits.validate_stream(info.sample_rate, info.channels)?;
    let channels = usize::from(info.channels);
    if !out.len().is_multiple_of(channels) {
        return Err(AudioError::InvalidData);
    }
    if frame.is_empty() {
        return Err(AudioError::UnexpectedEof);
    }
    let mut reader = BitReader::new(frame, 0);
    let header = parse_frame_header(&mut reader, frame, 0, info)?;
    validate_frame_header(&header, info)?;
    decode_frame_body(
        &mut reader,
        frame,
        0,
        info,
        &header,
        limits,
        raw_frames_decoded,
        out.len(),
        None,
        true,
        scratch,
        out,
    )?;
    Ok(header.block_size)
}

/// Decodes one FLAC frame from the start of a streaming prefix buffer, returning
/// `(block_size, bytes_consumed)` and leaving `out` unchanged on error.
pub(crate) fn decode_flac_frame_prefix(
    bytes: &[u8],
    info: &FlacStreamInfo,
    limits: &DecodeLimits,
    scratch: &mut Vec<i64>,
    out: &mut Vec<f32>,
) -> Result<(usize, usize), AudioError> {
    if bytes.is_empty() {
        return Err(AudioError::UnexpectedEof);
    }
    let mut reader = BitReader::new(bytes, 0);
    let header = parse_frame_header(&mut reader, bytes, 0, info)?;
    validate_frame_header(&header, info)?;
    let prev_len = out.len();
    if let Err(err) = decode_frame_body(
        &mut reader, bytes, 0, info, &header, limits, 0, prev_len, None, false, scratch, out,
    ) {
        out.truncate(prev_len);
        return Err(err);
    }
    Ok((header.block_size, reader.byte_pos()))
}

/// Decodes a sequence of raw RFC 9639 FLAC frame payloads into `out`, clearing any previous
/// contents. Returns the total number of decoded PCM frames per channel.
pub fn decode_flac_packets<'a, I>(
    packets: I,
    info: &FlacStreamInfo,
    limits: &DecodeLimits,
    out: &mut Vec<f32>,
) -> Result<u64, AudioError>
where
    I: IntoIterator<Item = &'a [u8]>,
{
    limits.validate_stream(info.sample_rate, info.channels)?;
    out.clear();
    let mut scratch = Vec::new();
    let mut total = 0u64;
    for packet in packets {
        let frames = decode_flac_frame(packet, info, limits, &mut scratch, out)?;
        total = total.checked_add(frames as u64).ok_or(AudioError::FramesExceeded {
            frames: u64::MAX,
            max: limits.max_frames,
        })?;
    }
    Ok(total)
}

#[inline]
fn validate_frame_header(header: &FrameHeader, info: &FlacStreamInfo) -> Result<(), AudioError> {
    if header.assignment.channels() != info.channels
        || header.sample_rate != info.sample_rate
        || header.block_size > usize::from(info.max_block_size)
    {
        return Err(AudioError::InvalidHeader);
    }
    Ok(())
}

fn decode_frame_body(
    reader: &mut BitReader<'_>,
    bytes: &[u8],
    frame_start: usize,
    info: &FlacStreamInfo,
    header: &FrameHeader,
    limits: &DecodeLimits,
    decoded_frames: u64,
    initial_out_cap: usize,
    expected_samples: Option<usize>,
    single_packet: bool,
    scratch: &mut Vec<i64>,
    out: &mut Vec<f32>,
) -> Result<(), AudioError> {
    let channels = usize::from(info.channels);
    let next_frames = decoded_frames
        .checked_add(header.block_size as u64)
        .ok_or(AudioError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        })?;
    if next_frames > limits.max_frames {
        return Err(AudioError::FramesExceeded {
            frames: next_frames,
            max: limits.max_frames,
        });
    }
    let frame_samples = header.block_size * channels;
    let next_total_samples = out
        .len()
        .checked_add(frame_samples)
        .ok_or(AudioError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        })?;
    let scratch_samples = scratch.len().max(frame_samples);
    let scratch_bytes = scratch_samples
        .checked_mul(size_of::<i64>())
        .ok_or(AudioError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        })?;
    let out_bytes = next_total_samples
        .checked_mul(size_of::<f32>())
        .ok_or(AudioError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        })?;
    let combined_bytes = out_bytes
        .checked_add(scratch_bytes)
        .ok_or(AudioError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        })?;
    limits.check_bytes(combined_bytes)?;
    if scratch.len() < frame_samples {
        let min_keep = out.len().max(initial_out_cap);
        if out.capacity() > min_keep
            && out
                .capacity()
                .saturating_mul(size_of::<f32>())
                .saturating_add(scratch_bytes)
                > limits.max_bytes
        {
            out.shrink_to(min_keep);
        }
        let extra = frame_samples - scratch.len();
        try_reserve_exact(scratch, extra)?;
        scratch.resize(frame_samples, 0);
    }

    for ch in 0..channels {
        let extra_bit = u32::from(header.assignment.is_side_channel(ch));
        let subframe_bps = u32::from(header.bits_per_sample) + extra_bit;
        let start = ch * header.block_size;
        decode_subframe(
            reader,
            header.block_size,
            subframe_bps,
            &mut scratch[start..start + header.block_size],
        )?;
    }

    reader.align_to_byte_zero()?;
    let body_end = reader.byte_pos();
    let expected_crc16 = reader.read_u16_be()?;
    if crc16(&bytes[frame_start..body_end]) != expected_crc16 {
        return Err(AudioError::ChecksumMismatch);
    }
    if single_packet {
        if !reader.is_at_end() {
            return Err(AudioError::InvalidData);
        }
    } else if !reader.is_at_end() && header.block_size < usize::from(info.min_block_size) {
        // RFC 9639 §8.2: only the final frame may be shorter than min_block_size.
        return Err(AudioError::InvalidHeader);
    }

    decorrelate(
        header.assignment,
        header.block_size,
        header.bits_per_sample,
        &mut scratch[..frame_samples],
    )?;

    let mut max_out = limits.max_bytes.saturating_sub(scratch_bytes) / size_of::<f32>();
    if let Some(exp) = expected_samples {
        max_out = max_out.min(exp);
    }
    if out.is_empty()
        && let Some(exp) = expected_samples
    {
        let initial = exp
            .min(MAX_INITIAL_PREALLOC_SAMPLES)
            .min(max_out)
            .max(next_total_samples);
        try_reserve_exact(out, initial)?;
    }
    try_reserve_bounded(out, frame_samples, max_out)?;

    interleave_samples(scratch, header.block_size, channels, header.bits_per_sample, out);
    Ok(())
}

/// Interleaves planar `scratch` channels (`channels * block_size` validated samples in
/// `sample_bounds(bps)`) into `out`, staging mono and stereo through a 128-sample stack buffer.
///
/// For `bps <= 24`, every validated sample satisfies `|sample| <= 2^23` (exact in `f32`'s 24-bit
/// significand and lossless under `as i32`) and `2^-(bps - 1)` is an exact power of two, matching
/// the `f64` conversion bit-for-bit.
fn interleave_samples(
    scratch: &[i64],
    block_size: usize,
    channels: usize,
    bps: u16,
    out: &mut Vec<f32>,
) {
    let scale64 = 1.0f64 / ((1u64 << (bps - 1)) as f64);
    let mut buf = [0.0f32; 128];
    match (channels, bps <= 24) {
        (1, true) => {
            let scale = scale64 as f32;
            for chunk in scratch[..block_size].chunks(128) {
                for (dst, &sample) in buf.iter_mut().zip(chunk) {
                    debug_assert!(sample >= -8_388_608 && sample < 8_388_608);
                    *dst = ((sample as i32 as f32) * scale).clamp(-1.0, 1.0);
                }
                out.extend_from_slice(&buf[..chunk.len()]);
            }
        }
        (2, true) => {
            let scale = scale64 as f32;
            let (left, right) = scratch[..block_size * 2].split_at(block_size);
            for (lc, rc) in left.chunks(64).zip(right.chunks(64)) {
                for (pair, (&l, &r)) in buf.as_chunks_mut::<2>().0.iter_mut().zip(lc.iter().zip(rc))
                {
                    debug_assert!(l >= -8_388_608 && l < 8_388_608);
                    debug_assert!(r >= -8_388_608 && r < 8_388_608);
                    pair[0] = ((l as i32 as f32) * scale).clamp(-1.0, 1.0);
                    pair[1] = ((r as i32 as f32) * scale).clamp(-1.0, 1.0);
                }
                out.extend_from_slice(&buf[..lc.len() * 2]);
            }
        }
        (1, false) => {
            for chunk in scratch[..block_size].chunks(128) {
                for (dst, &sample) in buf.iter_mut().zip(chunk) {
                    *dst = (((sample as f64) * scale64) as f32).clamp(-1.0, 1.0);
                }
                out.extend_from_slice(&buf[..chunk.len()]);
            }
        }
        (2, false) => {
            let (left, right) = scratch[..block_size * 2].split_at(block_size);
            for (lc, rc) in left.chunks(64).zip(right.chunks(64)) {
                for (pair, (&l, &r)) in buf.as_chunks_mut::<2>().0.iter_mut().zip(lc.iter().zip(rc))
                {
                    pair[0] = (((l as f64) * scale64) as f32).clamp(-1.0, 1.0);
                    pair[1] = (((r as f64) * scale64) as f32).clamp(-1.0, 1.0);
                }
                out.extend_from_slice(&buf[..lc.len() * 2]);
            }
        }
        _ => {
            for i in 0..block_size {
                for ch in 0..channels {
                    let sample = scratch[ch * block_size + i];
                    let norm = ((sample as f64) * scale64) as f32;
                    out.push(norm.clamp(-1.0, 1.0));
                }
            }
        }
    }
}

/// Parses a 34-byte `STREAMINFO` metadata block payload.
pub fn parse_stream_info(payload: &[u8]) -> Result<FlacStreamInfo, AudioError> {
    if payload.len() != STREAMINFO_LEN {
        return Err(AudioError::InvalidHeader);
    }
    let min_block_size = u16::from_be_bytes([payload[0], payload[1]]);
    let max_block_size = u16::from_be_bytes([payload[2], payload[3]]);
    if min_block_size < MIN_BLOCK_SIZE || max_block_size < min_block_size {
        return Err(AudioError::InvalidHeader);
    }
    let min_frame_size = u32::from_be_bytes([0, payload[4], payload[5], payload[6]]);
    let max_frame_size = u32::from_be_bytes([0, payload[7], payload[8], payload[9]]);
    let packed = u64::from_be_bytes([
        payload[10],
        payload[11],
        payload[12],
        payload[13],
        payload[14],
        payload[15],
        payload[16],
        payload[17],
    ]);
    let sample_rate = ((packed >> 44) & 0xF_FFFF) as u32;
    let channels = (((packed >> 41) & 0x07) as u16) + 1;
    let bits_per_sample = (((packed >> 36) & 0x1F) as u16) + 1;
    let total_samples = packed & 0x0F_FFFF_FFFF;

    // 20-bit STREAMINFO sample rate spans 1..=1_048_575 Hz (checked against DecodeLimits on decode).
    if sample_rate == 0 {
        return Err(AudioError::InvalidHeader);
    }
    if !(4..=32).contains(&bits_per_sample) {
        return Err(AudioError::InvalidHeader);
    }
    let mut md5 = [0u8; 16];
    md5.copy_from_slice(&payload[18..34]);

    Ok(FlacStreamInfo {
        min_block_size,
        max_block_size,
        min_frame_size,
        max_frame_size,
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
        md5,
    })
}

fn parse_headers(bytes: &[u8]) -> Result<(FlacStreamInfo, usize), AudioError> {
    if bytes.len() < 4 {
        return Err(AudioError::UnexpectedEof);
    }
    if &bytes[..4] != b"fLaC" {
        return Err(AudioError::InvalidSignature);
    }
    let (info, consumed) = parse_metadata_blocks(&bytes[4..])?;
    Ok((info, 4 + consumed))
}

/// Parses a sequence of RFC 9639 metadata blocks starting at `bytes[0]` (without `fLaC` magic).
pub(crate) fn parse_metadata_blocks(bytes: &[u8]) -> Result<(FlacStreamInfo, usize), AudioError> {
    let mut pos = 0usize;
    let mut stream_info: Option<FlacStreamInfo> = None;

    loop {
        if bytes.len().saturating_sub(pos) < 4 {
            return Err(AudioError::UnexpectedEof);
        }
        let head = bytes[pos];
        let is_last = (head & 0x80) != 0;
        let block_type = head & 0x7F;
        if block_type == 127 {
            return Err(AudioError::InvalidHeader);
        }
        let len = u32::from_be_bytes([0, bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        pos += 4;
        let payload_end = pos.checked_add(len).ok_or(AudioError::UnexpectedEof)?;
        if payload_end > bytes.len() {
            return Err(AudioError::UnexpectedEof);
        }
        let payload = &bytes[pos..payload_end];
        pos = payload_end;

        match (stream_info.is_none(), block_type) {
            (true, 0) => stream_info = Some(parse_stream_info(payload)?),
            (true, _) | (false, 0) => return Err(AudioError::InvalidHeader),
            (false, _) => {}
        }
        if is_last {
            break;
        }
    }

    let info = stream_info.ok_or(AudioError::MissingData)?;
    Ok((info, pos))
}

fn parse_frame_header(
    reader: &mut BitReader<'_>,
    bytes: &[u8],
    frame_start: usize,
    info: &FlacStreamInfo,
) -> Result<FrameHeader, AudioError> {
    let b0 = reader.read_byte()?;
    let b1 = reader.read_byte()?;
    // 14-bit sync code 0x3FFE followed by mandatory reserved 0 bit and blocking-strategy bit.
    if b0 != 0xFF || (b1 & 0xFE) != 0xF8 {
        return Err(AudioError::InvalidHeader);
    }
    let variable_block_size = (b1 & 0x01) != 0;

    let b2 = reader.read_byte()?;
    let b3 = reader.read_byte()?;
    if (b3 & 0x01) != 0 {
        return Err(AudioError::InvalidHeader);
    }
    let block_code = b2 >> 4;
    let rate_code = b2 & 0x0F;
    let chan_code = b3 >> 4;
    let bps_code = (b3 >> 1) & 0x07;

    let assignment = match chan_code {
        0..=7 => ChannelAssignment::Independent(u16::from(chan_code) + 1),
        8 => ChannelAssignment::LeftSide,
        9 => ChannelAssignment::RightSide,
        10 => ChannelAssignment::MidSide,
        _ => return Err(AudioError::InvalidHeader),
    };

    let bits_per_sample = match bps_code {
        0 => info.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return Err(AudioError::InvalidHeader),
    };

    let max_utf8 = if variable_block_size { 7 } else { 6 };
    let coded_number = reader.read_utf8_u64(max_utf8)?;

    let block_size = match block_code {
        1 => 192,
        2..=5 => 576usize << (block_code - 2),
        6 => usize::from(reader.read_byte()?) + 1,
        7 => {
            let raw = reader.read_u16_be()?;
            // RFC 9639 §9.1.1 forbids raw 65535 (block size 65536).
            if raw == u16::MAX {
                return Err(AudioError::InvalidHeader);
            }
            usize::from(raw) + 1
        }
        8..=15 => 256usize << (block_code - 8),
        _ => return Err(AudioError::InvalidHeader),
    };

    let sample_rate = match rate_code {
        0 => info.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => u32::from(reader.read_byte()?) * 1_000,
        13 => u32::from(reader.read_u16_be()?),
        14 => u32::from(reader.read_u16_be()?) * 10,
        _ => return Err(AudioError::InvalidHeader),
    };
    if sample_rate == 0 || (rate_code != 0 && sample_rate > MAX_FRAME_HEADER_SAMPLE_RATE) {
        return Err(AudioError::InvalidHeader);
    }

    let header_end = reader.byte_pos();
    let expected_crc8 = reader.read_byte()?;
    if crc8(&bytes[frame_start..header_end]) != expected_crc8 {
        return Err(AudioError::ChecksumMismatch);
    }

    Ok(FrameHeader {
        variable_block_size,
        coded_number,
        block_size,
        sample_rate,
        assignment,
        bits_per_sample,
    })
}

fn advance_frame_cursor(cursor: FrameCursor, header: &FrameHeader) -> Result<FrameCursor, AudioError> {
    match (cursor, header.variable_block_size) {
        (FrameCursor::Start, false) if header.coded_number == 0 => Ok(FrameCursor::Fixed { next_frame: 1 }),
        (FrameCursor::Start, true) if header.coded_number == 0 => Ok(FrameCursor::Variable {
            next_sample: header.block_size as u64,
        }),
        (FrameCursor::Fixed { next_frame }, false) if header.coded_number == next_frame => {
            Ok(FrameCursor::Fixed {
                next_frame: next_frame.checked_add(1).ok_or(AudioError::InvalidHeader)?,
            })
        }
        (FrameCursor::Variable { next_sample }, true) if header.coded_number == next_sample => {
            let advanced = next_sample
                .checked_add(header.block_size as u64)
                .ok_or(AudioError::InvalidHeader)?;
            Ok(FrameCursor::Variable {
                next_sample: advanced,
            })
        }
        _ => Err(AudioError::InvalidHeader),
    }
}

fn decorrelate(
    assignment: ChannelAssignment,
    block_size: usize,
    bits_per_sample: u16,
    scratch: &mut [i64],
) -> Result<(), AudioError> {
    let (min_val, max_val) = sample_bounds(u32::from(bits_per_sample));
    match assignment {
        ChannelAssignment::Independent(_) => {}
        ChannelAssignment::LeftSide => {
            let (left, side) = scratch.split_at_mut(block_size);
            for (l, s) in left.iter().zip(side.iter_mut()) {
                let r = *l - *s;
                if r < min_val || r > max_val {
                    return Err(AudioError::InvalidData);
                }
                *s = r;
            }
        }
        ChannelAssignment::RightSide => {
            let (side, right) = scratch.split_at_mut(block_size);
            for (s, r) in side.iter_mut().zip(right.iter()) {
                let l = *s + *r;
                if l < min_val || l > max_val {
                    return Err(AudioError::InvalidData);
                }
                *s = l;
            }
        }
        ChannelAssignment::MidSide => {
            let (mid, side) = scratch.split_at_mut(block_size);
            for (m, s) in mid.iter_mut().zip(side.iter_mut()) {
                let sv = *s;
                let mv = (*m << 1) | (sv & 1);
                let l = (mv + sv) >> 1;
                let r = (mv - sv) >> 1;
                if l < min_val || l > max_val || r < min_val || r > max_val {
                    return Err(AudioError::InvalidData);
                }
                *m = l;
                *s = r;
            }
        }
    }
    Ok(())
}

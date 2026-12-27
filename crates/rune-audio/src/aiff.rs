//! IFF `AIFF` and `AIFF-C` uncompressed PCM and IEEE 754 float decoder.
//!
//! Supports standard `AIFF` and `AIFF-C` (`NONE`, `twos` big-endian, `sowt` little-endian) with
//! signed 8/16/24/32-bit PCM, plus `AIFF-C` 32-bit big-endian IEEE 754 float (`fl32` / `FL32`),
//! decoded directly to interleaved `f32` in `[-1.0, 1.0]`. Unknown chunks are skipped with
//! IFF-85 even-byte pad handling, `SSND` may precede `COMM`, and non-zero `SSND` offsets are
//! honored.

#[cfg(test)]
mod tests;

use alloc::vec::Vec;

use crate::error::{AudioError, DecodeLimits, try_reserve_exact};
use crate::probe::AudioFormat;
use crate::wav::{
    decode_flat_tiled, decode_flat_u8, sample_i16_le, sample_i24_le, sample_i32_le, sanitize_f32,
};
use crate::{AudioInfo, DecodedAudio};

const COMM_MIN_LEN: usize = 18;
const AIFC_COMM_MIN_LEN: usize = 22;
const SSND_HEADER_LEN: usize = 8;

/// Sample encoding declared by an `AIFF` or `AIFF-C` `COMM` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AiffEncoding {
    /// Signed big-endian linear PCM (`NONE` or `twos`, 8/16/24/32-bit).
    PcmBe,
    /// Signed little-endian linear PCM (`sowt`, 8/16/24/32-bit).
    PcmLe,
    /// 32-bit big-endian IEEE 754 floating-point PCM (`fl32` or `FL32`).
    IeeeFloatBe,
}

/// Parsed metadata for a `FORM`/`AIFF` or `FORM`/`AIFC` stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AiffInfo {
    /// Sample encoding.
    pub encoding: AiffEncoding,
    /// Number of interleaved audio channels.
    pub channels: u16,
    /// Sample rate in hertz decoded from the 80-bit IEEE 754 extended field.
    pub sample_rate: u32,
    /// Bit width per sample (`8`, `16`, `24`, or `32`).
    pub bits_per_sample: u16,
    /// Whether the container used the `AIFC` form type rather than `AIFF`.
    pub is_aifc: bool,
    /// Four-byte `compressionType` tag (`b"NONE"` for classic `AIFF`).
    pub compression: [u8; 4],
    /// Total number of interleaved PCM frames declared in `COMM`.
    pub total_frames: u64,
}

impl AiffInfo {
    /// Converts this AIFF header into a format-neutral [`AudioInfo`].
    #[inline]
    pub const fn to_audio_info(self) -> AudioInfo {
        AudioInfo {
            format: AudioFormat::Aiff,
            sample_rate: self.sample_rate,
            channels: self.channels,
            bits_per_sample: Some(self.bits_per_sample),
            total_frames: Some(self.total_frames),
        }
    }
}

#[derive(Clone, Copy)]
struct AiffComm {
    encoding: AiffEncoding,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    compression: [u8; 4],
    total_frames: u32,
}

struct ParsedAiff<'a> {
    info: AiffInfo,
    data: &'a [u8],
}

/// Decodes a big-endian 80-bit IEEE 754 extended-precision sample rate to the nearest positive
/// `u32` (round half to even) using exact `#![no_std]` integer arithmetic.
///
/// Rejects negative values, zero, subnormals/unnormals, `NaN`, infinities, values `< 1.0`, and
/// values that overflow `u32`.
pub fn parse_extended_f80(bytes: [u8; 10]) -> Result<u32, AudioError> {
    let sign = (bytes[0] & 0x80) != 0;
    let exp = u16::from_be_bytes([bytes[0] & 0x7F, bytes[1]]);
    let mant = u64::from_be_bytes([
        bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
    ]);
    if sign || exp == 0 || exp == 0x7FFF || (mant & (1u64 << 63)) == 0 {
        return Err(AudioError::InvalidHeader);
    }
    let unbiased = i32::from(exp) - 16_383;
    if !(0..=31).contains(&unbiased) {
        return Err(AudioError::InvalidHeader);
    }
    let rshift = (63 - unbiased) as u32;
    let int_part = (mant >> rshift) as u32;
    let half = 1u64 << (rshift - 1);
    let rem = mant & ((1u64 << rshift) - 1);
    let round_up = rem > half || (rem == half && (int_part & 1) == 1);
    let rate = int_part
        .checked_add(u32::from(round_up))
        .ok_or(AudioError::InvalidHeader)?;
    if rate == 0 {
        return Err(AudioError::InvalidHeader);
    }
    Ok(rate)
}

/// Probes a `FORM`/`AIFF` or `FORM`/`AIFC` stream without decoding sample data.
pub fn probe_aiff(bytes: &[u8]) -> Result<AiffInfo, AudioError> {
    Ok(parse_container(bytes)?.info)
}

/// Decodes a `FORM`/`AIFF` or `FORM`/`AIFC` stream to interleaved `f32` samples in `[-1.0, 1.0]`
/// using [`DecodeLimits::default`].
pub fn decode_aiff(bytes: &[u8]) -> Result<DecodedAudio, AudioError> {
    decode_aiff_with_limits(bytes, &DecodeLimits::default())
}

/// Decodes a `FORM`/`AIFF` or `FORM`/`AIFC` stream to interleaved `f32` samples in `[-1.0, 1.0]`,
/// enforcing `limits` before allocating output storage.
pub fn decode_aiff_with_limits(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<DecodedAudio, AudioError> {
    let mut samples = Vec::new();
    let info = decode_aiff_into(bytes, limits, &mut samples)?;
    Ok(DecodedAudio {
        info: info.to_audio_info(),
        samples,
    })
}

/// Decodes a `FORM`/`AIFF` or `FORM`/`AIFC` stream into `out`, clearing any previous contents and
/// reusing capacity when sufficient.
pub fn decode_aiff_into(
    bytes: &[u8],
    limits: &DecodeLimits,
    out: &mut Vec<f32>,
) -> Result<AiffInfo, AudioError> {
    let parsed = parse_container(bytes)?;
    let info = parsed.info;
    limits.validate_stream(info.sample_rate, info.channels)?;
    let total_samples = limits.checked_sample_count(info.total_frames, info.channels)?;

    out.clear();
    try_reserve_exact(out, total_samples)?;

    decode_aiff_pcm_chunk(&info, parsed.data, out)?;
    Ok(info)
}

/// Appends decoded interleaved `f32` samples for a slice of whole AIFF/AIFC frames into `out`.
pub(crate) fn decode_aiff_pcm_chunk(
    info: &AiffInfo,
    data: &[u8],
    out: &mut Vec<f32>,
) -> Result<(), AudioError> {
    match (info.encoding, info.bits_per_sample) {
        (AiffEncoding::PcmBe | AiffEncoding::PcmLe, 8) => {
            decode_flat_u8(data, out, sample_i8_pcm);
        }
        (AiffEncoding::PcmBe, 16) => decode_flat_tiled(data, out, sample_i16_be),
        (AiffEncoding::PcmLe, 16) => decode_flat_tiled(data, out, sample_i16_le),
        (AiffEncoding::PcmBe, 24) => decode_flat_tiled(data, out, sample_i24_be),
        (AiffEncoding::PcmLe, 24) => decode_flat_tiled(data, out, sample_i24_le),
        (AiffEncoding::PcmBe, 32) => decode_flat_tiled(data, out, sample_i32_be),
        (AiffEncoding::PcmLe, 32) => decode_flat_tiled(data, out, sample_i32_le),
        (AiffEncoding::IeeeFloatBe, 32) => decode_flat_tiled(data, out, sample_f32_be),
        _ => return Err(AudioError::UnsupportedFormat),
    }
    Ok(())
}

/// Parses a `COMM` chunk payload into [`AiffInfo`].
pub(crate) fn parse_comm_info(payload: &[u8], is_aifc: bool) -> Result<AiffInfo, AudioError> {
    let comm = parse_comm(payload, is_aifc)?;
    Ok(AiffInfo {
        encoding: comm.encoding,
        channels: comm.channels,
        sample_rate: comm.sample_rate,
        bits_per_sample: comm.bits_per_sample,
        is_aifc,
        compression: comm.compression,
        total_frames: u64::from(comm.total_frames),
    })
}

#[inline]
fn sample_i8_pcm(b: u8) -> f32 {
    f32::from(b as i8) * (1.0 / 128.0)
}

#[inline]
fn sample_i16_be(s: [u8; 2]) -> f32 {
    f32::from(i16::from_be_bytes(s)) * (1.0 / 32_768.0)
}

#[inline]
fn sample_i24_be(s: [u8; 3]) -> f32 {
    let raw = i32::from_be_bytes([s[0], s[1], s[2], 0]) >> 8;
    (raw as f32) * (1.0 / 8_388_608.0)
}

#[inline]
fn sample_i32_be(s: [u8; 4]) -> f32 {
    (f64::from(i32::from_be_bytes(s)) * (1.0 / 2_147_483_648.0)) as f32
}

#[inline]
fn sample_f32_be(s: [u8; 4]) -> f32 {
    sanitize_f32(f32::from_be_bytes(s))
}

fn parse_container(bytes: &[u8]) -> Result<ParsedAiff<'_>, AudioError> {
    if bytes.len() < 12 {
        if bytes.len() >= 4 && &bytes[..4] != b"FORM" {
            return Err(AudioError::InvalidSignature);
        }
        return Err(AudioError::UnexpectedEof);
    }
    if &bytes[..4] != b"FORM" {
        return Err(AudioError::InvalidSignature);
    }
    let is_aifc = match &bytes[8..12] {
        b"AIFF" => false,
        b"AIFC" => true,
        _ => return Err(AudioError::InvalidSignature),
    };
    let form_size = u64::from(read_u32_be(&bytes[4..8]));
    if form_size < 4 {
        return Err(AudioError::InvalidChunk);
    }
    let end = form_size.saturating_add(8).min(bytes.len() as u64) as usize;

    let mut pos = 12usize;
    let mut comm: Option<AiffComm> = None;
    let mut ssnd: Option<&[u8]> = None;

    while pos.saturating_add(8) <= end {
        let id = [bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]];
        let size_u64 = u64::from(read_u32_be(&bytes[pos + 4..pos + 8]));
        let payload_start = pos + 8;
        let avail = (end - payload_start) as u64;
        if size_u64 > avail {
            return Err(AudioError::UnexpectedEof);
        }
        let size = size_u64 as usize;
        let payload_end = payload_start + size;
        let payload = &bytes[payload_start..payload_end];

        if id == *b"COMM" {
            comm = Some(parse_comm(payload, is_aifc)?);
        } else if id == *b"SSND" {
            ssnd = Some(parse_ssnd(payload)?);
        }
        if comm.is_some() && ssnd.is_some() {
            break;
        }
        // IFF-85 pads odd-length chunk payloads with one trailing byte excluded from `ckSize`.
        pos = payload_end.saturating_add(size & 1);
    }

    let comm = comm.ok_or(AudioError::MissingData)?;
    let sound = match ssnd {
        Some(data) => data,
        None if comm.total_frames == 0 => &[],
        None => return Err(AudioError::MissingData),
    };

    let bytes_per_sample = u64::from(comm.bits_per_sample / 8);
    let total_frames = u64::from(comm.total_frames);
    let required = total_frames
        .checked_mul(u64::from(comm.channels))
        .and_then(|s| s.checked_mul(bytes_per_sample))
        .ok_or(AudioError::UnexpectedEof)?;
    if required > sound.len() as u64 {
        return Err(AudioError::UnexpectedEof);
    }

    let info = AiffInfo {
        encoding: comm.encoding,
        channels: comm.channels,
        sample_rate: comm.sample_rate,
        bits_per_sample: comm.bits_per_sample,
        is_aifc,
        compression: comm.compression,
        total_frames,
    };
    Ok(ParsedAiff {
        info,
        data: &sound[..required as usize],
    })
}

fn parse_comm(payload: &[u8], is_aifc: bool) -> Result<AiffComm, AudioError> {
    let min_len = if is_aifc {
        AIFC_COMM_MIN_LEN
    } else {
        COMM_MIN_LEN
    };
    if payload.len() < min_len {
        return Err(AudioError::InvalidHeader);
    }
    let channels = u16::from_be_bytes([payload[0], payload[1]]);
    let total_frames = read_u32_be(&payload[2..6]);
    let bits_per_sample = u16::from_be_bytes([payload[6], payload[7]]);
    if channels == 0 {
        return Err(AudioError::InvalidHeader);
    }
    let sample_rate = parse_extended_f80([
        payload[8],
        payload[9],
        payload[10],
        payload[11],
        payload[12],
        payload[13],
        payload[14],
        payload[15],
        payload[16],
        payload[17],
    ])?;

    let (compression, encoding) = if is_aifc {
        let tag = [payload[18], payload[19], payload[20], payload[21]];
        let enc = match &tag {
            b"NONE" | b"twos" => AiffEncoding::PcmBe,
            b"sowt" => AiffEncoding::PcmLe,
            b"fl32" | b"FL32" => AiffEncoding::IeeeFloatBe,
            _ => return Err(AudioError::UnsupportedFormat),
        };
        (tag, enc)
    } else {
        (*b"NONE", AiffEncoding::PcmBe)
    };

    let valid_bits = match encoding {
        AiffEncoding::PcmBe | AiffEncoding::PcmLe => matches!(bits_per_sample, 8 | 16 | 24 | 32),
        AiffEncoding::IeeeFloatBe => bits_per_sample == 32,
    };
    if !valid_bits {
        return Err(AudioError::UnsupportedFormat);
    }

    Ok(AiffComm {
        encoding,
        channels,
        sample_rate,
        bits_per_sample,
        compression,
        total_frames,
    })
}

fn parse_ssnd(payload: &[u8]) -> Result<&[u8], AudioError> {
    if payload.len() < SSND_HEADER_LEN {
        return Err(AudioError::InvalidChunk);
    }
    let offset =
        usize::try_from(read_u32_be(&payload[0..4])).map_err(|_| AudioError::InvalidChunk)?;
    payload[SSND_HEADER_LEN..]
        .get(offset..)
        .ok_or(AudioError::InvalidChunk)
}

#[inline]
fn read_u32_be(s: &[u8]) -> u32 {
    u32::from_be_bytes([s[0], s[1], s[2], s[3]])
}

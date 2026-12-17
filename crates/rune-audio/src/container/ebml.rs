//! EBML / Matroska / WebM audio decoding (Opus, Vorbis, FLAC, and raw PCM) with `CodecDelay` and
//! `DiscardPadding` trimming.

use alloc::vec::Vec;
use core::mem::size_of;

use crate::AudioInfo;
use crate::ebml::{EbmlCodec, EbmlReader, EbmlTrack, parse_xiph_laced_headers};
use crate::error::{AudioError, DecodeLimits, map_vorbis_err, try_reserve_bounded};
use crate::flac;
use crate::ogg::{parse_opus_head, parse_vorbis_head};
use crate::opus::{self, OpusDecoder};
use crate::probe::AudioFormat;
use crate::vorbis::VorbisDecoder;

use super::{
    NS_PER_SEC, checked_add_frames, max_samples_for, opus_packet_frames, reserve_audio_samples,
    scale_ticks,
};

#[inline]
fn validate_pcm_format(codec: EbmlCodec, bit_depth: Option<u16>) -> Result<usize, AudioError> {
    let bits = bit_depth.ok_or(AudioError::InvalidHeader)?;
    match (codec, bits) {
        (EbmlCodec::PcmIntLit, 8) => Ok(1),
        (EbmlCodec::PcmIntLit, 16) => Ok(2),
        (EbmlCodec::PcmIntLit, 24) => Ok(3),
        (EbmlCodec::PcmIntLit, 32) | (EbmlCodec::PcmFloatIeee, 32) => Ok(4),
        (EbmlCodec::PcmFloatIeee, 64) => Ok(8),
        _ => Err(AudioError::UnsupportedFormat),
    }
}

/// Decodes one `A_PCM/INT/LIT` (8/16/24/32-bit, matching WAV unsigned 8-bit / signed 16–32-bit
/// little-endian normalization) or `A_PCM/FLOAT/IEEE` (32/64-bit little-endian IEEE 754 float)
/// packet into interleaved `f32` samples in `[-1.0, 1.0]`, appending to `out`.
///
/// Returns the number of decoded PCM frames per channel appended.
pub fn decode_pcm_packet(
    codec: EbmlCodec,
    data: &[u8],
    channels: u16,
    bit_depth: Option<u16>,
    limits: &DecodeLimits,
    out: &mut Vec<f32>,
) -> Result<usize, AudioError> {
    if channels == 0 {
        return Err(AudioError::InvalidHeader);
    }
    if channels > limits.max_channels {
        return Err(AudioError::ChannelsExceeded {
            channels,
            max: limits.max_channels,
        });
    }
    let bps = validate_pcm_format(codec, bit_depth)?;
    let ch = usize::from(channels);
    let bytes_per_frame = ch.checked_mul(bps).ok_or(AudioError::InvalidHeader)?;
    if !data.len().is_multiple_of(bytes_per_frame) {
        return Err(AudioError::InvalidData);
    }
    let frames = data.len() / bytes_per_frame;
    if frames == 0 {
        return Ok(0);
    }
    let existing_frames = (out.len() / ch) as u64;
    let next_frames = checked_add_frames(existing_frames, frames as u64, limits)?;
    let _total_samples = limits.checked_sample_count(next_frames, channels)?;
    let max_samples = limits.max_bytes / size_of::<f32>();
    try_reserve_bounded(out, frames * ch, max_samples)?;

    match (codec, bps) {
        (EbmlCodec::PcmIntLit, 1) => {
            out.extend(data.iter().map(|&b| (f32::from(b) - 128.0) * (1.0 / 128.0)));
        }
        (EbmlCodec::PcmIntLit, 2) => {
            for s in data.chunks_exact(2) {
                out.push(f32::from(i16::from_le_bytes([s[0], s[1]])) * (1.0 / 32_768.0));
            }
        }
        (EbmlCodec::PcmIntLit, 3) => {
            for s in data.chunks_exact(3) {
                let raw = i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8;
                out.push((raw as f32) * (1.0 / 8_388_608.0));
            }
        }
        (EbmlCodec::PcmIntLit, 4) => {
            for s in data.chunks_exact(4) {
                let v = i32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                out.push((f64::from(v) * (1.0 / 2_147_483_648.0)) as f32);
            }
        }
        (EbmlCodec::PcmFloatIeee, 4) => {
            for s in data.chunks_exact(4) {
                let v = f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                out.push(if v.is_finite() {
                    v.clamp(-1.0, 1.0)
                } else {
                    0.0
                });
            }
        }
        (EbmlCodec::PcmFloatIeee, 8) => {
            for s in data.chunks_exact(8) {
                let v = f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
                out.push(if v.is_finite() {
                    v.clamp(-1.0, 1.0) as f32
                } else {
                    0.0
                });
            }
        }
        _ => return Err(AudioError::UnsupportedFormat),
    }
    Ok(frames)
}

pub(super) fn decode_ebml(
    bytes: &[u8],
    limits: &DecodeLimits,
    apply_trim: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let mut reader = EbmlReader::with_limits(bytes, *limits)?;
    let track = *reader
        .info()
        .default_track()
        .ok_or(AudioError::MissingData)?;
    match track.codec {
        EbmlCodec::Opus => decode_ebml_opus(&mut reader, track, limits, apply_trim, out),
        EbmlCodec::Vorbis => decode_ebml_vorbis(&mut reader, track, limits, apply_trim, out),
        EbmlCodec::Flac => decode_ebml_flac(&mut reader, track, limits, apply_trim, out),
        EbmlCodec::PcmIntLit | EbmlCodec::PcmFloatIeee => {
            decode_ebml_pcm(&mut reader, track, limits, apply_trim, out)
        }
        EbmlCodec::Unknown => Err(AudioError::UnsupportedFormat),
    }
}

fn decode_ebml_opus(
    reader: &mut EbmlReader<'_>,
    track: EbmlTrack<'_>,
    limits: &DecodeLimits,
    apply_trim: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let head = parse_opus_head(track.codec_private)?;
    let ch_u16 = u16::from(head.channels);
    let ch = usize::from(head.channels);
    limits.validate_stream(opus::SAMPLE_RATE_HZ, ch_u16)?;
    let mut dec = OpusDecoder::from_head(head)?;
    out.clear();

    let mut leading_skip = if apply_trim {
        let raw = if track.codec_delay > 0 {
            scale_ticks(track.codec_delay, opus::SAMPLE_RATE_HZ, NS_PER_SEC)
        } else {
            u64::from(head.pre_skip)
        };
        usize::try_from(raw).unwrap_or(usize::MAX)
    } else {
        0
    };
    let max_samples = max_samples_for(limits, ch_u16);
    let mut pkt_buf = Vec::new();
    let mut decoded_frames = 0u64;
    let mut leading_trimmed = 0u64;
    let mut trailing_trimmed = 0u64;

    while let Some(pkt) = reader.next_packet()? {
        if pkt.track_number != track.track_number {
            continue;
        }
        let pkt_frames = opus_packet_frames(pkt.data, dec.last_frame_size())?;
        decoded_frames = checked_add_frames(decoded_frames, pkt_frames as u64, limits)?;
        pkt_buf.clear();
        let n = dec.decode_packet(pkt.data, &mut pkt_buf)?;
        append_ebml_trimmed(
            &pkt_buf,
            n,
            ch,
            opus::SAMPLE_RATE_HZ,
            apply_trim,
            &mut leading_skip,
            pkt.discard_padding,
            &mut leading_trimmed,
            &mut trailing_trimmed,
            limits,
            max_samples,
            out,
        )?;
    }

    let info = AudioInfo {
        format: AudioFormat::Ebml,
        sample_rate: opus::SAMPLE_RATE_HZ,
        channels: ch_u16,
        bits_per_sample: None,
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, leading_trimmed, trailing_trimmed))
}

fn decode_ebml_vorbis(
    reader: &mut EbmlReader<'_>,
    track: EbmlTrack<'_>,
    limits: &DecodeLimits,
    apply_trim: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let headers = parse_xiph_laced_headers(track.codec_private)?;
    if headers.len() != 3 {
        return Err(AudioError::InvalidHeader);
    }
    let head = parse_vorbis_head(headers[0])?;
    let ch_u16 = u16::from(head.channels);
    let ch = usize::from(head.channels);
    limits.validate_stream(head.sample_rate, ch_u16)?;
    let mut dec = VorbisDecoder::from_headers(headers[0], headers[1], headers[2])
        .map_err(|e| map_vorbis_err(e, limits))?;
    out.clear();

    let mut leading_skip = if apply_trim && track.codec_delay > 0 {
        usize::try_from(scale_ticks(track.codec_delay, head.sample_rate, NS_PER_SEC))
            .unwrap_or(usize::MAX)
    } else {
        0
    };
    let max_samples = max_samples_for(limits, ch_u16);
    let mut pkt_buf = Vec::new();
    let mut decoded_frames = 0u64;
    let mut leading_trimmed = 0u64;
    let mut trailing_trimmed = 0u64;

    while let Some(pkt) = reader.next_packet()? {
        if pkt.track_number != track.track_number {
            continue;
        }
        pkt_buf.clear();
        let n = dec
            .decode_packet(pkt.data, &mut pkt_buf)
            .map_err(|e| map_vorbis_err(e, limits))?;
        decoded_frames = checked_add_frames(decoded_frames, n as u64, limits)?;
        append_ebml_trimmed(
            &pkt_buf,
            n,
            ch,
            head.sample_rate,
            apply_trim,
            &mut leading_skip,
            pkt.discard_padding,
            &mut leading_trimmed,
            &mut trailing_trimmed,
            limits,
            max_samples,
            out,
        )?;
    }

    let info = AudioInfo {
        format: AudioFormat::Ebml,
        sample_rate: head.sample_rate,
        channels: ch_u16,
        bits_per_sample: None,
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, leading_trimmed, trailing_trimmed))
}

fn decode_ebml_flac(
    reader: &mut EbmlReader<'_>,
    track: EbmlTrack<'_>,
    limits: &DecodeLimits,
    apply_trim: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let flac_info = flac::probe_flac(track.codec_private)?;
    let ch = usize::from(flac_info.channels);
    limits.validate_stream(flac_info.sample_rate, flac_info.channels)?;
    out.clear();
    let mut scratch = Vec::new();
    let mut leading_trimmed = 0u64;
    let mut trailing_trimmed = 0u64;

    while let Some(pkt) = reader.next_packet()? {
        if pkt.track_number != track.track_number {
            continue;
        }
        let before = out.len();
        let n = flac::decode_flac_frame(pkt.data, &flac_info, limits, &mut scratch, out)?;
        if apply_trim && let Some(dp) = pkt.discard_padding {
            apply_inline_discard(
                out,
                before,
                n,
                ch,
                flac_info.sample_rate,
                dp,
                &mut leading_trimmed,
                &mut trailing_trimmed,
            );
        }
    }

    let info = AudioInfo {
        format: AudioFormat::Ebml,
        sample_rate: flac_info.sample_rate,
        channels: flac_info.channels,
        bits_per_sample: Some(flac_info.bits_per_sample),
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, leading_trimmed, trailing_trimmed))
}

fn decode_ebml_pcm(
    reader: &mut EbmlReader<'_>,
    track: EbmlTrack<'_>,
    limits: &DecodeLimits,
    apply_trim: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    limits.validate_stream(track.sample_rate, track.channels)?;
    let _bps = validate_pcm_format(track.codec, track.bit_depth)?;
    let ch = usize::from(track.channels);
    out.clear();
    let mut leading_trimmed = 0u64;
    let mut trailing_trimmed = 0u64;

    while let Some(pkt) = reader.next_packet()? {
        if pkt.track_number != track.track_number {
            continue;
        }
        let before = out.len();
        let n = decode_pcm_packet(
            track.codec,
            pkt.data,
            track.channels,
            track.bit_depth,
            limits,
            out,
        )?;
        if apply_trim && let Some(dp) = pkt.discard_padding {
            apply_inline_discard(
                out,
                before,
                n,
                ch,
                track.sample_rate,
                dp,
                &mut leading_trimmed,
                &mut trailing_trimmed,
            );
        }
    }

    let info = AudioInfo {
        format: AudioFormat::Ebml,
        sample_rate: track.sample_rate,
        channels: track.channels,
        bits_per_sample: track.bit_depth,
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, leading_trimmed, trailing_trimmed))
}

fn append_ebml_trimmed(
    pkt_buf: &[f32],
    frames: usize,
    ch: usize,
    sample_rate: u32,
    apply_trim: bool,
    leading_skip: &mut usize,
    discard_padding: Option<i64>,
    leading_trimmed: &mut u64,
    trailing_trimmed: &mut u64,
    limits: &DecodeLimits,
    max_samples: usize,
    out: &mut Vec<f32>,
) -> Result<(), AudioError> {
    let (mut start, mut end) = (0usize, frames);
    if apply_trim {
        let skip = (*leading_skip).min(end - start);
        start += skip;
        *leading_skip -= skip;
        *leading_trimmed = leading_trimmed.saturating_add(skip as u64);
        if let Some(dp) = discard_padding {
            let count = usize::try_from(scale_ticks(dp.unsigned_abs(), sample_rate, NS_PER_SEC))
                .unwrap_or(usize::MAX)
                .min(end - start);
            if dp > 0 {
                end -= count;
                *trailing_trimmed = trailing_trimmed.saturating_add(count as u64);
            } else if dp < 0 {
                start += count;
                *leading_trimmed = leading_trimmed.saturating_add(count as u64);
            }
        }
    }
    let slice = &pkt_buf[start * ch..end * ch];
    if !slice.is_empty() {
        reserve_audio_samples(out, slice.len(), limits, max_samples)?;
        out.extend_from_slice(slice);
    }
    Ok(())
}

fn apply_inline_discard(
    out: &mut Vec<f32>,
    before_len: usize,
    frames: usize,
    ch: usize,
    sample_rate: u32,
    discard_padding: i64,
    leading_trimmed: &mut u64,
    trailing_trimmed: &mut u64,
) {
    let count = usize::try_from(scale_ticks(
        discard_padding.unsigned_abs(),
        sample_rate,
        NS_PER_SEC,
    ))
    .unwrap_or(usize::MAX)
    .min(frames);
    if count == 0 {
        return;
    }
    if discard_padding > 0 {
        out.truncate(before_len + (frames - count) * ch);
        *trailing_trimmed = trailing_trimmed.saturating_add(count as u64);
    } else {
        drop(out.drain(before_len..before_len + count * ch));
        *leading_trimmed = leading_trimmed.saturating_add(count as u64);
    }
}

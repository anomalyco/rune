//! Unified container probing, packet routing, `DecodeLimits` enforcement, and gapless trimming.

mod ebml;
mod ogg;

use alloc::vec::Vec;
use core::mem::size_of;

use crate::aac::{self, AacDecoder, AacError, AdtsHeader, AudioSpecificConfig};
use crate::error::{AudioError, DecodeLimits, map_mp3_err, map_mp4_err, try_reserve_bounded};
use crate::flac;
use crate::mp3::{self, Mp3Limits};
use crate::mp4::{self, Mp4AudioInfo, Mp4AudioReader, Mp4Codec};
use crate::opus::{self, OpusDecoder, parse_dops};
use crate::probe::AudioFormat;
use crate::{AudioInfo, aiff, wav};

pub use self::ebml::decode_pcm_packet;

const NS_PER_SEC: u32 = 1_000_000_000;
const AOT_AAC_LC: u8 = 2;

pub(crate) fn probe_mp3_info(bytes: &[u8]) -> Result<AudioInfo, AudioError> {
    let info = mp3::probe_mp3(bytes).map_err(|e| map_mp3_err(e, &DecodeLimits::default()))?;
    Ok(AudioInfo {
        format: AudioFormat::Mp3,
        sample_rate: info.sample_rate,
        channels: info.channels,
        bits_per_sample: None,
        total_frames: info.total_frames,
    })
}

pub(crate) fn probe_aac_info(bytes: &[u8]) -> Result<AudioInfo, AudioError> {
    let hdr = AdtsHeader::parse(bytes)?;
    if hdr.object_type != AOT_AAC_LC {
        return Err(AudioError::UnsupportedFormat);
    }
    let ch = hdr.channels().ok_or(AudioError::UnsupportedFormat)?;
    if ch > aac::MAX_CHANNELS {
        return Err(AudioError::UnsupportedFormat);
    }
    Ok(AudioInfo {
        format: AudioFormat::Aac,
        sample_rate: hdr.sample_rate,
        channels: u16::from(ch),
        bits_per_sample: None,
        total_frames: None,
    })
}

pub(crate) fn probe_mp4_info(bytes: &[u8]) -> Result<AudioInfo, AudioError> {
    let info = mp4::probe_mp4(bytes).map_err(|e| map_mp4_err(e, &DecodeLimits::default()))?;
    let (sample_rate, channels, bits_per_sample, total_frames) = inspect_mp4_codec(info.codec)?;
    Ok(AudioInfo {
        format: AudioFormat::Mp4,
        sample_rate,
        channels,
        bits_per_sample,
        total_frames,
    })
}

fn inspect_mp4_codec(
    codec: Mp4Codec<'_>,
) -> Result<(u32, u16, Option<u16>, Option<u64>), AudioError> {
    match codec {
        Mp4Codec::Aac { asc } => {
            let cfg = AudioSpecificConfig::parse(asc)?;
            Ok((cfg.sample_rate, u16::from(cfg.channels), None, None))
        }
        Mp4Codec::Opus { dops } => {
            let head = parse_dops(dops)?;
            Ok((opus::SAMPLE_RATE_HZ, u16::from(head.channels), None, None))
        }
        Mp4Codec::Flac { dfla } => {
            let (si, _) = flac::parse_metadata_blocks(dfla)?;
            let total = (si.total_samples != 0).then_some(si.total_samples);
            Ok((si.sample_rate, si.channels, Some(si.bits_per_sample), total))
        }
        Mp4Codec::Alac { .. } | Mp4Codec::Other(_) => Err(AudioError::UnsupportedFormat),
    }
}

pub(crate) fn decode_container(
    format: AudioFormat,
    bytes: &[u8],
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    match format {
        AudioFormat::Wav => Ok((
            wav::decode_wav_into(bytes, limits, out)?.to_audio_info(),
            0,
            0,
        )),
        AudioFormat::Aiff => Ok((
            aiff::decode_aiff_into(bytes, limits, out)?.to_audio_info(),
            0,
            0,
        )),
        AudioFormat::Flac => {
            let flac_info = flac::decode_flac_into(bytes, limits, out)?;
            let mut info = flac_info.to_audio_info();
            info.total_frames = Some((out.len() / usize::from(flac_info.channels)) as u64);
            Ok((info, 0, 0))
        }
        AudioFormat::Ogg => self::ogg::decode_ogg(bytes, limits, apply_trim, skip_corrupt, out),
        AudioFormat::Ebml => self::ebml::decode_ebml(bytes, limits, apply_trim, skip_corrupt, out),
        AudioFormat::Mp3 => decode_mp3(bytes, limits, apply_trim, skip_corrupt, out),
        AudioFormat::Aac => decode_aac_adts(bytes, limits, skip_corrupt, out),
        AudioFormat::Mp4 => decode_mp4(bytes, limits, apply_trim, skip_corrupt, out),
        AudioFormat::Unknown => Err(AudioError::UnsupportedFormat),
    }
}

fn decode_mp3(
    bytes: &[u8],
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let probed = mp3::probe_mp3(bytes).map_err(|e| map_mp3_err(e, limits))?;
    limits.validate_stream(probed.sample_rate, probed.channels)?;
    let mp3_limits = Mp3Limits {
        max_frames: limits.max_frames,
        max_bytes: limits.max_bytes,
    };
    let (mp3_info, truncated_tail_frames) = mp3::Mp3Decoder::with_limits(mp3_limits)
        .decode_all_into_with_options(bytes, skip_corrupt, out)
        .map_err(|e| map_mp3_err(e, limits))?;
    let ch = usize::from(mp3_info.channels);
    let (leading, trailing) = if apply_trim
        && (mp3_info.gapless.encoder_delay > 0 || mp3_info.gapless.encoder_padding > 0)
    {
        let total = (out.len() / ch) as u64;
        let delay = u64::from(mp3_info.gapless.effective_delay());
        let missing_tail = if truncated_tail_frames > 0 {
            mp3_info
                .gapless
                .total_frames
                .map_or(truncated_tail_frames, |expected| {
                    expected.saturating_sub(total).max(truncated_tail_frames)
                })
        } else {
            0
        };
        let padding =
            u64::from(mp3_info.gapless.effective_padding()).saturating_sub(missing_tail);
        if delay.saturating_add(padding) < total {
            trim_frame_range(out, ch, delay, total - padding)
        } else {
            (0, 0)
        }
    } else {
        (0, 0)
    };
    let info = AudioInfo {
        format: AudioFormat::Mp3,
        sample_rate: mp3_info.sample_rate,
        channels: mp3_info.channels,
        bits_per_sample: None,
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, leading, trailing))
}

fn decode_aac_adts(
    bytes: &[u8],
    limits: &DecodeLimits,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let first = probe_aac_info(bytes)?;
    limits.validate_stream(first.sample_rate, first.channels)?;
    let aac_scratch = AacDecoder::scratch_bytes(first.channels as u8);
    limits.check_bytes(aac_scratch)?;
    let ch = usize::from(first.channels);
    let max_samples = max_samples_for(limits, first.channels);
    let initial_out_cap = out.capacity();
    out.clear();

    let mut dec = AacDecoder::new_adts();
    let mut decoded_frames = 0u64;
    let mut offset = 0usize;
    while offset < bytes.len() {
        let tail = &bytes[offset..];
        if (tail.len() == 128 && tail.starts_with(b"TAG")) || tail.iter().all(|&b| b == 0) {
            break;
        }
        let header = match AdtsHeader::parse(tail) {
            Ok(hdr) => hdr,
            Err(AacError::UnexpectedEof) => {
                if tail[0] != 0xFF || (tail.len() >= 2 && (tail[1] & 0xF0) != 0xF0) {
                    return Err(AudioError::InvalidData);
                }
                if skip_corrupt && decoded_frames > 0 {
                    break;
                }
                return Err(AudioError::UnexpectedEof);
            }
            Err(AacError::InvalidSync) => return Err(AudioError::InvalidData),
            Err(e) => return Err(e.into()),
        };
        if header.object_type != AOT_AAC_LC {
            return Err(AudioError::UnsupportedFormat);
        }
        let frame_ch = header.channels().ok_or(AudioError::UnsupportedFormat)?;
        if frame_ch > aac::MAX_CHANNELS
            || header.sample_rate != first.sample_rate
            || u16::from(frame_ch) != first.channels
        {
            return Err(AudioError::UnsupportedFormat);
        }
        let frame_len = usize::from(header.frame_len);
        let end = offset
            .checked_add(frame_len)
            .ok_or(AudioError::UnexpectedEof)?;
        if end > bytes.len() {
            if skip_corrupt && decoded_frames > 0 {
                break;
            }
            return Err(AudioError::UnexpectedEof);
        }
        let expected = u64::from(header.raw_data_blocks) * (aac::SAMPLES_PER_FRAME as u64);
        let next_frames = checked_add_frames(decoded_frames, expected, limits)?;
        let add_samples = (expected as usize)
            .checked_mul(ch)
            .ok_or_else(|| overflow_err(limits))?;
        let temp_bytes = AacDecoder::multi_block_temp_bytes(frame_ch, header.raw_data_blocks)
            .ok_or_else(|| overflow_err(limits))?;
        let overhead_bytes = aac_scratch
            .checked_add(temp_bytes)
            .ok_or_else(|| overflow_err(limits))?;
        if temp_bytes > 0 {
            let needed_len = out
                .len()
                .checked_add(add_samples)
                .ok_or_else(|| overflow_err(limits))?;
            let capped =
                max_samples.min(limits.max_bytes.saturating_sub(overhead_bytes) / size_of::<f32>());
            if needed_len <= capped {
                let target_cap = capped.max(initial_out_cap);
                if out.capacity() > target_cap {
                    out.shrink_to(target_cap);
                }
            }
        }
        reserve_audio_samples(out, add_samples, overhead_bytes, limits, max_samples)?;
        match dec.decode_frame(&bytes[offset..end], out) {
            Ok(_n) => decoded_frames = next_frames,
            Err(e) if skip_corrupt && is_skippable_aac_err(e) => {}
            Err(e) => return Err(e.into()),
        }
        offset = end;
    }
    if decoded_frames == 0 {
        return Err(AudioError::UnexpectedEof);
    }
    let info = AudioInfo {
        format: AudioFormat::Aac,
        sample_rate: dec.sample_rate(),
        channels: u16::from(dec.channels()),
        bits_per_sample: None,
        total_frames: Some(decoded_frames),
    };
    Ok((info, 0, 0))
}

fn decode_mp4(
    bytes: &[u8],
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let probed = mp4::probe_mp4(bytes).map_err(|e| map_mp4_err(e, limits))?;
    let (probed_sr, probed_ch, _, _) = inspect_mp4_codec(probed.codec)?;
    limits.validate_stream(probed_sr, probed_ch)?;
    let codec_scratch = if matches!(probed.codec, Mp4Codec::Aac { .. }) {
        let expected = u64::from(probed.sample_count)
            .checked_mul(aac::SAMPLES_PER_FRAME as u64)
            .ok_or(AudioError::FramesExceeded {
                frames: u64::MAX,
                max: limits.max_frames,
            })?;
        let _total = limits.checked_sample_count(expected, probed_ch)?;
        let aac_scratch = AacDecoder::scratch_bytes(probed_ch as u8);
        limits.check_bytes(aac_scratch)?;
        aac_scratch
    } else if u64::from(probed.sample_count) > limits.max_frames {
        return Err(AudioError::FramesExceeded {
            frames: u64::from(probed.sample_count),
            max: limits.max_frames,
        });
    } else if let Mp4Codec::Opus { dops } = probed.codec {
        let head = parse_dops(dops)?;
        let opus_scratch = OpusDecoder::scratch_bytes(head.channels);
        limits.check_bytes(opus_scratch)?;
        opus_scratch
    } else {
        0
    };

    let (mut reader, table_bytes) = Mp4AudioReader::new_with_max_bytes(bytes, limits.max_bytes)?;
    let overhead_bytes = codec_scratch
        .checked_add(table_bytes)
        .ok_or_else(|| overflow_err(limits))?;
    limits.check_bytes(overhead_bytes)?;
    let mp4_info = *reader.info();
    out.clear();

    let (sample_rate, channels, bits_per_sample, opus_pre_skip) = match mp4_info.codec {
        Mp4Codec::Aac { asc } => {
            let mut dec = AacDecoder::from_asc(asc)?;
            let ch_u16 = u16::from(dec.channels());
            let ch = usize::from(ch_u16);
            let max_samples = max_samples_for(limits, ch_u16);
            while let Some(sample) = reader.next_sample().map_err(|e| map_mp4_err(e, limits))? {
                reserve_audio_samples(
                    out,
                    aac::SAMPLES_PER_FRAME * ch,
                    overhead_bytes,
                    limits,
                    max_samples,
                )?;
                match dec.decode_frame(sample.data, out) {
                    Ok(_n) => {}
                    Err(e) if skip_corrupt && is_skippable_aac_err(e) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            (dec.sample_rate(), ch_u16, None, 0u16)
        }
        Mp4Codec::Opus { dops } => {
            let head = parse_dops(dops)?;
            let mut dec = OpusDecoder::from_head(head)?;
            let ch_u16 = u16::from(dec.channels());
            let ch = usize::from(ch_u16);
            let max_samples = max_samples_for(limits, ch_u16);
            let mut decoded_frames = 0u64;
            while let Some(sample) = reader.next_sample().map_err(|e| map_mp4_err(e, limits))? {
                let pkt_frames = match opus_packet_frames(sample.data, dec.last_frame_size()) {
                    Ok(n) => n,
                    Err(e) if skip_corrupt && is_skippable_opus_err(e) => continue,
                    Err(e) => return Err(e),
                };
                let next_frames = checked_add_frames(decoded_frames, pkt_frames as u64, limits)?;
                let add = pkt_frames
                    .checked_mul(ch)
                    .ok_or_else(|| overflow_err(limits))?;
                reserve_audio_samples(out, add, overhead_bytes, limits, max_samples)?;
                match dec.decode_packet(sample.data, out) {
                    Ok(_n) => decoded_frames = next_frames,
                    Err(e) if skip_corrupt && is_skippable_opus_err(e) => {}
                    Err(e) => return Err(e),
                }
            }
            (opus::SAMPLE_RATE_HZ, ch_u16, None, dec.pre_skip())
        }
        Mp4Codec::Flac { dfla } => {
            let (flac_info, _) = flac::parse_metadata_blocks(dfla)?;
            let flac_limits = DecodeLimits {
                max_bytes: limits.max_bytes.saturating_sub(table_bytes),
                ..*limits
            };
            let mut scratch = Vec::new();
            while let Some(sample) = reader.next_sample().map_err(|e| map_mp4_err(e, limits))? {
                match flac::decode_flac_frame(
                    sample.data,
                    &flac_info,
                    &flac_limits,
                    &mut scratch,
                    out,
                ) {
                    Ok(_n) => {}
                    Err(e) if skip_corrupt && is_skippable_flac_packet_err(e) => {}
                    Err(e) => return Err(e),
                }
            }
            (
                flac_info.sample_rate,
                flac_info.channels,
                Some(flac_info.bits_per_sample),
                0u16,
            )
        }
        Mp4Codec::Alac { .. } | Mp4Codec::Other(_) => return Err(AudioError::UnsupportedFormat),
    };

    let ch = usize::from(channels);
    let (leading, trailing) = if apply_trim {
        if !mp4_info.trim.is_empty() {
            apply_mp4_trim(out, ch, sample_rate, &mp4_info)
        } else if opus_pre_skip > 0 {
            let total = (out.len() / ch) as u64;
            trim_frame_range(out, ch, u64::from(opus_pre_skip), total)
        } else {
            (0, 0)
        }
    } else {
        (0, 0)
    };
    let info = AudioInfo {
        format: AudioFormat::Mp4,
        sample_rate,
        channels,
        bits_per_sample,
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, leading, trailing))
}

#[inline]
const fn is_skippable_opus_err(err: AudioError) -> bool {
    matches!(err, AudioError::InvalidData | AudioError::UnexpectedEof)
}

#[inline]
const fn is_skippable_vorbis_err(err: crate::vorbis::VorbisError) -> bool {
    use crate::vorbis::VorbisError;
    matches!(err, VorbisError::InvalidPacket | VorbisError::UnexpectedEof)
}

#[inline]
const fn is_skippable_aac_err(err: AacError) -> bool {
    matches!(err, AacError::InvalidData | AacError::UnexpectedEof)
}

#[inline]
const fn is_skippable_flac_packet_err(err: AudioError) -> bool {
    matches!(
        err,
        AudioError::InvalidData
            | AudioError::ChecksumMismatch
            | AudioError::InvalidHeader
            | AudioError::InvalidSignature
            | AudioError::UnexpectedEof
    )
}

#[inline]
fn opus_packet_frames(packet: &[u8], last_frame_size: usize) -> Result<usize, AudioError> {
    if packet.is_empty() {
        Ok(last_frame_size)
    } else {
        Ok(usize::from(opus::parse_packet(packet)?.total_samples_48k()))
    }
}

#[inline]
fn checked_add_frames(current: u64, add: u64, limits: &DecodeLimits) -> Result<u64, AudioError> {
    let next = current.checked_add(add).ok_or(AudioError::FramesExceeded {
        frames: u64::MAX,
        max: limits.max_frames,
    })?;
    if next > limits.max_frames {
        return Err(AudioError::FramesExceeded {
            frames: next,
            max: limits.max_frames,
        });
    }
    Ok(next)
}

#[inline]
fn max_samples_for(limits: &DecodeLimits, channels: u16) -> usize {
    let by_bytes = limits.max_bytes / size_of::<f32>();
    let by_frames = limits
        .max_frames
        .checked_mul(u64::from(channels))
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(usize::MAX);
    by_bytes.min(by_frames)
}

#[inline]
fn overflow_err(limits: &DecodeLimits) -> AudioError {
    AudioError::MemoryLimitExceeded {
        needed: None,
        max: limits.max_bytes,
    }
}

#[inline]
fn reserve_audio_samples(
    out: &mut Vec<f32>,
    additional: usize,
    overhead_bytes: usize,
    limits: &DecodeLimits,
    max_samples: usize,
) -> Result<(), AudioError> {
    let needed_len = out
        .len()
        .checked_add(additional)
        .ok_or_else(|| overflow_err(limits))?;
    let needed_bytes = needed_len
        .checked_mul(size_of::<f32>())
        .and_then(|b| b.checked_add(overhead_bytes))
        .ok_or_else(|| overflow_err(limits))?;
    limits.check_bytes(needed_bytes)?;
    let capped =
        max_samples.min(limits.max_bytes.saturating_sub(overhead_bytes) / size_of::<f32>());
    try_reserve_bounded(out, additional, capped)
}

#[inline]
fn reserve_temp_samples(
    pkt_buf: &mut Vec<f32>,
    pkt_samples: usize,
    out_len: usize,
    overhead_bytes: usize,
    limits: &DecodeLimits,
) -> Result<(), AudioError> {
    let used_bytes = out_len
        .checked_mul(size_of::<f32>())
        .and_then(|b| b.checked_add(overhead_bytes))
        .ok_or_else(|| overflow_err(limits))?;
    let pkt_bytes = pkt_samples
        .checked_mul(size_of::<f32>())
        .ok_or_else(|| overflow_err(limits))?;
    let combined = used_bytes
        .checked_add(pkt_bytes)
        .ok_or_else(|| overflow_err(limits))?;
    limits.check_bytes(combined)?;
    pkt_buf.clear();
    let max_temp = limits.max_bytes.saturating_sub(used_bytes) / size_of::<f32>();
    try_reserve_bounded(pkt_buf, pkt_samples, max_temp)
}

#[inline]
fn scale_ticks(ticks: u64, sample_rate: u32, timescale: u32) -> u64 {
    let ts = u128::from(timescale);
    let num = u128::from(ticks)
        .saturating_mul(u128::from(sample_rate))
        .saturating_add(ts / 2);
    (num / ts).min(u128::from(u64::MAX)) as u64
}

fn apply_mp4_trim(
    out: &mut Vec<f32>,
    channels: usize,
    sample_rate: u32,
    info: &Mp4AudioInfo<'_>,
) -> (u64, u64) {
    if channels == 0 || out.is_empty() {
        return (0, 0);
    }
    let total_frames = (out.len() / channels) as u64;
    let trim = info.trim;
    let range = if trim.has_itunsmpb() {
        let delay = trim.encoder_delay;
        let padding = trim.encoder_padding;
        match trim.total_samples {
            Some(n) if n > 0 && delay.saturating_add(n) <= total_frames => Some((delay, delay + n)),
            _ if delay.saturating_add(padding) < total_frames => {
                Some((delay, total_frames - padding))
            }
            _ => None,
        }
    } else if let Some(raw_mt) = trim.elst_media_time
        && raw_mt >= 0
        && info.media_timescale > 0
    {
        let delay = scale_ticks(raw_mt as u64, sample_rate, info.media_timescale);
        if delay >= total_frames {
            None
        } else {
            let end = match trim.elst_segment_duration {
                Some(seg) if seg > 0 && info.movie_timescale > 0 => {
                    let keep = scale_ticks(seg, sample_rate, info.movie_timescale);
                    if keep > 0 {
                        delay.saturating_add(keep).min(total_frames)
                    } else {
                        total_frames
                    }
                }
                _ => total_frames,
            };
            Some((delay, end))
        }
    } else {
        None
    };
    let Some((start, end)) = range else {
        return (0, 0);
    };
    trim_frame_range(out, channels, start, end)
}

fn trim_frame_range(out: &mut Vec<f32>, channels: usize, start: u64, end: u64) -> (u64, u64) {
    let total_frames = (out.len() / channels) as u64;
    if start >= end || end > total_frames {
        return (0, 0);
    }
    let trailing = total_frames - end;
    out.truncate((end as usize) * channels);
    if start > 0 {
        drop(out.drain(..(start as usize) * channels));
    }
    (start, trailing)
}

//! Ogg container audio decoding (Opus, Vorbis, and FLAC-in-Ogg) with granule-position trimming.

use alloc::vec::Vec;
use core::mem::size_of;

use crate::AudioInfo;
use crate::error::{AudioError, DecodeLimits, map_vorbis_err};
use crate::flac;
use crate::ogg::{
    self, OggCodec, OggPacketReader, parse_ogg_flac_head, parse_opus_head, parse_vorbis_head,
};
use crate::opus::{self, OpusDecoder};
use crate::probe::AudioFormat;
use crate::vorbis::VorbisDecoder;

use super::{
    checked_add_frames, is_skippable_flac_packet_err, is_skippable_opus_err,
    is_skippable_vorbis_err, max_samples_for, opus_packet_frames, overflow_err,
    reserve_audio_samples, reserve_temp_samples,
};

pub(super) fn decode_ogg(
    bytes: &[u8],
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let probed = ogg::probe_ogg_with_limits(bytes, limits)?;
    if probed.codec == OggCodec::Unknown {
        return Err(AudioError::UnsupportedFormat);
    }
    let mut reader = OggPacketReader::with_limits(bytes, *limits);
    let mut bos = None;
    while let Some(pkt) = reader.next_packet()? {
        if pkt.is_bos && pkt.serial == probed.serial {
            bos = Some(pkt);
            break;
        }
    }
    let bos = bos.ok_or(AudioError::MissingData)?;
    out.clear();
    match probed.codec {
        OggCodec::Opus => decode_ogg_opus(
            &mut reader,
            bos.serial,
            &bos.data,
            bos.is_eos,
            limits,
            apply_trim,
            skip_corrupt,
            out,
        ),
        OggCodec::Vorbis => decode_ogg_vorbis(
            &mut reader,
            bos.serial,
            bos.data,
            bos.is_eos,
            limits,
            apply_trim,
            skip_corrupt,
            out,
        ),
        OggCodec::Flac => decode_ogg_flac(
            &mut reader,
            bos.serial,
            &bos.data,
            bos.is_eos,
            limits,
            apply_trim,
            skip_corrupt,
            out,
        ),
        OggCodec::Unknown => Err(AudioError::UnsupportedFormat),
    }
}

fn decode_ogg_opus(
    reader: &mut OggPacketReader<'_>,
    serial: u32,
    bos: &[u8],
    bos_is_eos: bool,
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let head = parse_opus_head(bos)?;
    let ch_u16 = u16::from(head.channels);
    let ch = usize::from(head.channels);
    limits.validate_stream(opus::SAMPLE_RATE_HZ, ch_u16)?;
    let scratch_bytes = OpusDecoder::scratch_bytes(head.channels);
    limits.check_bytes(scratch_bytes)?;
    let mut dec = OpusDecoder::from_head(head)?;
    if bos_is_eos {
        return Err(AudioError::MissingData);
    }
    let max_samples = max_samples_for(limits, ch_u16);
    let mut saw_tags = false;
    let mut decoded_frames = 0u64;
    let mut leading_trimmed = 0u64;
    let mut initial_offset: Option<u64> = None;
    let mut last_granule: Option<u64> = None;

    while let Some(pkt) = reader.next_packet()? {
        if pkt.serial != serial {
            continue;
        }
        if !saw_tags {
            if !pkt.data.starts_with(b"OpusTags") {
                return Err(AudioError::InvalidHeader);
            }
            saw_tags = true;
            if pkt.is_eos {
                break;
            }
            continue;
        }
        let mut decoded_ok = false;
        match opus_packet_frames(&pkt.data, dec.last_frame_size()) {
            Ok(pkt_frames) => {
                let next_decoded = checked_add_frames(decoded_frames, pkt_frames as u64, limits)?;
                let write_frames = if apply_trim {
                    pkt_frames.saturating_sub(dec.skip_remaining())
                } else {
                    pkt_frames
                };
                let add_samples = write_frames
                    .checked_mul(ch)
                    .ok_or_else(|| overflow_err(limits))?;
                reserve_audio_samples(out, add_samples, scratch_bytes, limits, max_samples)?;
                let res = if apply_trim {
                    dec.decode_packet_with_skip(&pkt.data, out)
                        .map(|(_written, skipped)| skipped)
                } else {
                    dec.decode_packet(&pkt.data, out).map(|_written| 0)
                };
                match res {
                    Ok(skipped) => {
                        decoded_ok = true;
                        decoded_frames = next_decoded;
                        leading_trimmed = leading_trimmed.saturating_add(skipped as u64);
                    }
                    Err(e) if skip_corrupt && is_skippable_opus_err(e) => {}
                    Err(e) => return Err(e),
                }
            }
            Err(e) if skip_corrupt && is_skippable_opus_err(e) => {}
            Err(e) => return Err(e),
        }
        if let Some(granule) = pkt.granule_position {
            if decoded_ok && initial_offset.is_none() {
                // RFC 7845 §4.5: account for streams starting at a nonzero granule offset.
                initial_offset = Some(granule.saturating_sub(decoded_frames));
            }
            last_granule = Some(granule);
        }
        if pkt.is_eos {
            break;
        }
    }
    if !saw_tags {
        return Err(AudioError::MissingData);
    }
    let mut trailing_trimmed = 0u64;
    if apply_trim && let Some(end_granule) = last_granule {
        let start_offset = initial_offset.unwrap_or(0);
        let span = end_granule.saturating_sub(start_offset);
        let keep = span.saturating_sub(u64::from(head.pre_skip));
        let kept = (out.len() / ch) as u64;
        if keep < kept {
            trailing_trimmed = kept - keep;
            out.truncate((keep as usize) * ch);
        }
    }
    let info = AudioInfo {
        format: AudioFormat::Ogg,
        sample_rate: opus::SAMPLE_RATE_HZ,
        channels: ch_u16,
        bits_per_sample: None,
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, leading_trimmed, trailing_trimmed))
}

fn decode_ogg_vorbis(
    reader: &mut OggPacketReader<'_>,
    serial: u32,
    ident: Vec<u8>,
    bos_is_eos: bool,
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let head = parse_vorbis_head(&ident)?;
    let ch_u16 = u16::from(head.channels);
    let ch = usize::from(head.channels);
    limits.validate_stream(head.sample_rate, ch_u16)?;
    let min_pkt_frames = usize::from(head.blocksize_0) / 2;
    let max_pkt_samples = (usize::from(head.blocksize_1) / 2)
        .checked_mul(ch)
        .ok_or_else(|| overflow_err(limits))?;
    limits.check_bytes(
        max_pkt_samples
            .checked_mul(size_of::<f32>())
            .ok_or_else(|| overflow_err(limits))?,
    )?;
    if bos_is_eos {
        return Err(AudioError::MissingData);
    }

    let mut comment: Option<Vec<u8>> = None;
    let mut setup: Option<Vec<u8>> = None;
    let mut headers_ended = false;
    let mut header_bytes = ident.len();
    limits.check_bytes(header_bytes)?;
    while let Some(pkt) = reader.next_packet()? {
        if pkt.serial != serial {
            continue;
        }
        header_bytes = header_bytes.saturating_add(pkt.data.len());
        limits.check_bytes(header_bytes)?;
        if comment.is_none() {
            comment = Some(pkt.data);
            if pkt.is_eos {
                return Err(AudioError::MissingData);
            }
        } else {
            headers_ended = pkt.is_eos;
            setup = Some(pkt.data);
            break;
        }
    }
    let (Some(comment), Some(setup)) = (comment, setup) else {
        return Err(AudioError::MissingData);
    };
    let dec_budget = limits.max_bytes.saturating_sub(header_bytes);
    let mut dec = VorbisDecoder::from_headers_with_limit(&ident, &comment, &setup, dec_budget)?;
    drop(comment);
    drop(setup);
    drop(ident);
    let max_samples = max_samples_for(limits, ch_u16);
    let mut pkt_buf = Vec::new();
    let mut decoded_frames = 0u64;
    let mut primed = false;
    let mut last_granule: Option<u64> = None;

    if !headers_ended {
        while let Some(pkt) = reader.next_packet()? {
            if pkt.serial != serial {
                continue;
            }
            if primed {
                let _min = checked_add_frames(decoded_frames, min_pkt_frames as u64, limits)?;
                let scratch_bytes = dec.scratch_bytes();
                reserve_temp_samples(
                    &mut pkt_buf,
                    max_pkt_samples,
                    out.len(),
                    scratch_bytes,
                    limits,
                )?;
            } else {
                pkt_buf.clear();
            }
            let buf_bytes = out
                .len()
                .saturating_add(pkt_buf.capacity())
                .saturating_mul(size_of::<f32>());
            dec.set_max_bytes(limits.max_bytes.saturating_sub(buf_bytes));
            match dec.decode_packet(&pkt.data, &mut pkt_buf) {
                Ok(frames) => {
                    primed = true;
                    decoded_frames = checked_add_frames(decoded_frames, frames as u64, limits)?;
                    if !pkt_buf.is_empty() {
                        let temp_bytes = pkt_buf.capacity().saturating_mul(size_of::<f32>());
                        let overhead = dec.scratch_bytes().saturating_add(temp_bytes);
                        reserve_audio_samples(out, pkt_buf.len(), overhead, limits, max_samples)?;
                        out.extend_from_slice(&pkt_buf);
                    }
                }
                Err(e) if skip_corrupt && is_skippable_vorbis_err(e) => {
                    pkt_buf.clear();
                }
                Err(e) => return Err(map_vorbis_err(e, limits)),
            }
            if pkt.granule_position.is_some() {
                last_granule = pkt.granule_position;
            }
            if pkt.is_eos {
                break;
            }
        }
    }

    let trailing_trimmed = truncate_end_granule(out, ch, apply_trim, last_granule);
    let info = AudioInfo {
        format: AudioFormat::Ogg,
        sample_rate: head.sample_rate,
        channels: ch_u16,
        bits_per_sample: None,
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, 0, trailing_trimmed))
}

fn decode_ogg_flac(
    reader: &mut OggPacketReader<'_>,
    serial: u32,
    bos: &[u8],
    bos_is_eos: bool,
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let flac_info = parse_ogg_flac_head(bos)?;
    let ch = usize::from(flac_info.channels);
    limits.validate_stream(flac_info.sample_rate, flac_info.channels)?;
    let mut skip_headers = u16::from_be_bytes([bos[7], bos[8]]);
    let mut scan_until_last = skip_headers == 0 && (bos[13] & 0x80) == 0;
    let mut scratch = Vec::new();
    let mut last_granule: Option<u64> = None;

    if !bos_is_eos {
        while let Some(pkt) = reader.next_packet()? {
            if pkt.serial != serial {
                continue;
            }
            if skip_headers > 0 {
                let _is_last = validate_ogg_flac_meta(&pkt.data)?;
                skip_headers -= 1;
            } else if scan_until_last {
                if validate_ogg_flac_meta(&pkt.data)? {
                    scan_until_last = false;
                }
            } else {
                match flac::decode_flac_frame(&pkt.data, &flac_info, limits, &mut scratch, out) {
                    Ok(_frames) => {}
                    Err(e) if skip_corrupt && is_skippable_flac_packet_err(e) => {}
                    Err(e) => return Err(e),
                }
                if pkt.granule_position.is_some() {
                    last_granule = pkt.granule_position;
                }
            }
            if pkt.is_eos {
                break;
            }
        }
    }
    if skip_headers > 0 || scan_until_last {
        return Err(AudioError::MissingData);
    }
    let trailing_trimmed = truncate_end_granule(out, ch, apply_trim, last_granule);
    let info = AudioInfo {
        format: AudioFormat::Ogg,
        sample_rate: flac_info.sample_rate,
        channels: flac_info.channels,
        bits_per_sample: Some(flac_info.bits_per_sample),
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, 0, trailing_trimmed))
}

#[inline]
fn truncate_end_granule(
    out: &mut Vec<f32>,
    ch: usize,
    apply_trim: bool,
    last_granule: Option<u64>,
) -> u64 {
    if apply_trim && let Some(end_granule) = last_granule {
        let kept = (out.len() / ch) as u64;
        if end_granule > 0 && end_granule < kept {
            out.truncate((end_granule as usize) * ch);
            return kept - end_granule;
        }
    }
    0
}

#[inline]
fn validate_ogg_flac_meta(packet: &[u8]) -> Result<bool, AudioError> {
    let &head = packet.first().ok_or(AudioError::InvalidHeader)?;
    let block_type = head & 0x7F;
    if block_type == 0 || block_type == 127 {
        return Err(AudioError::InvalidHeader);
    }
    Ok((head & 0x80) != 0)
}

//! Ogg container audio decoding (Opus, Vorbis, and FLAC-in-Ogg) with granule-position trimming.

use alloc::vec::Vec;
use core::mem::size_of;

use crate::AudioInfo;
use crate::error::{AudioError, DecodeLimits, map_vorbis_err};
use crate::flac;
use crate::ogg::{
    self, OggCodec, OggPacketReader, OggPageIter, parse_ogg_flac_head, parse_opus_head,
    parse_vorbis_head,
};

use crate::opus::{self, OpusDecoder};
use crate::probe::AudioFormat;
use crate::vorbis::VorbisDecoder;

use super::{
    checked_add_frames, is_skippable_flac_packet_err, is_skippable_opus_err,
    is_skippable_vorbis_err, max_samples_for, opus_packet_frames, overflow_err,
    reserve_audio_samples, reserve_temp_samples,
};

const EMPTY_VORBIS_COMMENT: &[u8; 16] = b"\x03vorbis\0\0\0\0\0\0\0\0\x01";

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
    let bos = reader
        .next_packet_matching(|pkt| pkt.is_bos && pkt.serial == probed.serial)?
        .ok_or(AudioError::MissingData)?;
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
            bytes,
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
    let tags_eos = loop {
        let Some(pkt) = reader.next_packet_borrowed()? else {
            return Err(AudioError::MissingData);
        };
        if pkt.serial != serial {
            continue;
        }
        if !pkt.data.starts_with(b"OpusTags") {
            return Err(AudioError::InvalidHeader);
        }
        break pkt.is_eos;
    };
    reader.release_idle_buffers();
    let mut decoded_frames = 0u64;
    let mut leading_trimmed = 0u64;
    let mut initial_offset: Option<u64> = None;
    let mut last_granule: Option<u64> = None;

    if !tags_eos {
        while let Some(pkt) = reader.next_packet_borrowed()? {
            if pkt.serial != serial {
                continue;
            }
            let mut decoded_ok = false;
            match opus_packet_frames(pkt.data, dec.last_frame_size()) {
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
                        dec.decode_packet_with_skip(pkt.data, out)
                            .map(|(_written, skipped)| skipped)
                    } else {
                        dec.decode_packet(pkt.data, out).map(|_written| 0)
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
    bytes: &[u8],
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
    let mut ident_buf = [0u8; 30];
    ident_buf.copy_from_slice(&ident);
    let ident_len = ident.len();
    drop(ident);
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

    // Verify cumulative header and buffered Ogg bytes without allocating before reading comment
    // and setup; ident is on the stack and comment is borrowed then released so no idle assembly
    // buffer stays live while allocating setup and initializing `VorbisDecoder`.
    let trailing_buffered = check_vorbis_header_budget(bytes, serial, limits)?;
    let mut header_bytes = ident_len;
    limits.check_bytes(header_bytes)?;
    let comment_err = loop {
        let Some(pkt) = reader.next_packet_borrowed()? else {
            return Err(AudioError::MissingData);
        };
        if pkt.serial != serial {
            continue;
        }
        header_bytes = header_bytes
            .checked_add(pkt.data.len())
            .ok_or_else(|| overflow_err(limits))?;
        limits.check_bytes(header_bytes)?;
        if pkt.is_eos {
            return Err(AudioError::MissingData);
        }
        break validate_vorbis_comment(pkt.data).err();
    };
    reader.release_idle_buffers();
    let Some(setup) = reader.next_packet_matching(|pkt| pkt.serial == serial)? else {
        return Err(AudioError::MissingData);
    };
    header_bytes = header_bytes
        .checked_add(setup.data.len())
        .ok_or_else(|| overflow_err(limits))?;
    limits.check_bytes(header_bytes)?;
    if let Some(err) = comment_err {
        return Err(err);
    }
    reader.release_idle_buffers();
    let headers_ended = setup.is_eos;
    let held_setup = setup.data.capacity().saturating_add(trailing_buffered);
    let dec_budget = limits.max_bytes.saturating_sub(held_setup);
    let mut dec = VorbisDecoder::from_headers_with_limit(
        &ident_buf,
        EMPTY_VORBIS_COMMENT,
        &setup.data,
        dec_budget,
    )?;
    drop(setup);
    let max_samples = max_samples_for(limits, ch_u16);
    let mut pkt_buf = Vec::new();
    let mut decoded_frames = 0u64;
    let mut primed = false;
    let mut last_granule: Option<u64> = None;

    if !headers_ended {
        while let Some(pkt) = reader.next_packet_borrowed()? {
            if pkt.serial != serial {
                continue;
            }
            if primed {
                let _min = checked_add_frames(decoded_frames, min_pkt_frames as u64, limits)?;
                let scratch_bytes = dec.scratch_bytes();
                reserve_temp_samples(
                    &mut pkt_buf,
                    max_pkt_samples,
                    out.capacity(),
                    scratch_bytes,
                    limits,
                )?;
            } else {
                pkt_buf.clear();
            }
            let buf_bytes = out
                .capacity()
                .checked_add(pkt_buf.capacity())
                .and_then(|n| n.checked_mul(size_of::<f32>()))
                .ok_or_else(|| overflow_err(limits))?;
            dec.set_max_bytes(limits.max_bytes.saturating_sub(buf_bytes));
            match dec.decode_packet(pkt.data, &mut pkt_buf) {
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

    let mut stream_ended = bos_is_eos;
    while !stream_ended && (skip_headers > 0 || scan_until_last) {
        let Some(pkt) = reader.next_packet_borrowed()? else {
            return Err(AudioError::MissingData);
        };
        if pkt.serial != serial {
            continue;
        }
        let is_last = validate_ogg_flac_meta(pkt.data)?;
        if skip_headers > 0 {
            skip_headers -= 1;
        } else if is_last {
            scan_until_last = false;
        }
        stream_ended = pkt.is_eos;
    }
    if skip_headers > 0 || scan_until_last {
        return Err(AudioError::MissingData);
    }
    reader.release_idle_buffers();
    if !stream_ended {
        while let Some(pkt) = reader.next_packet_borrowed()? {
            if pkt.serial != serial {
                continue;
            }
            match flac::decode_flac_frame(pkt.data, &flac_info, limits, &mut scratch, out) {
                Ok(_frames) => {}
                Err(e) if skip_corrupt && is_skippable_flac_packet_err(e) => {}
                Err(e) => return Err(e),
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

fn check_vorbis_header_budget(
    bytes: &[u8],
    serial: u32,
    limits: &DecodeLimits,
) -> Result<usize, AudioError> {
    let mut held = 0usize;
    let mut buffered = 0usize;
    let mut seen_target = 0u8;
    let mut streams = [(0u32, 0u32, 0usize); 64];
    let mut n_streams = 0usize;

    for page_res in OggPageIter::new(bytes) {
        let Ok(page) = page_res else {
            return Ok(0);
        };
        if page.is_continued() && page.is_bos() {
            return Ok(0);
        }
        let slot = match streams[..n_streams]
            .iter()
            .position(|&(s, _, _)| s == page.serial)
        {
            Some(i) => {
                if page.is_bos() || streams[i].1 != page.sequence_number {
                    return Ok(0);
                }
                streams[i].1 = streams[i].1.wrapping_add(1);
                i
            }
            None => {
                if !page.is_bos() || page.sequence_number != 0 || n_streams >= streams.len() {
                    return Ok(0);
                }
                let i = n_streams;
                streams[i] = (page.serial, 1, 0);
                n_streams += 1;
                i
            }
        };
        if page.is_continued() != (streams[slot].2 > 0) {
            return Ok(0);
        }

        let mut page_pkts = [0usize; 255];
        let mut n_pkts = 0usize;
        let mut seg_idx = 0usize;
        while seg_idx < page.segment_table.len() {
            let mut chunk_len = 0usize;
            let mut terminated = false;
            while let Some(&lacing) = page.segment_table.get(seg_idx) {
                seg_idx += 1;
                chunk_len += usize::from(lacing);
                if lacing < 255 {
                    terminated = true;
                    break;
                }
            }
            buffered = buffered
                .checked_add(chunk_len)
                .ok_or_else(|| overflow_err(limits))?;
            let total = held
                .checked_add(buffered)
                .ok_or_else(|| overflow_err(limits))?;
            limits.check_bytes(total)?;
            streams[slot].2 += chunk_len;
            if terminated {
                page_pkts[n_pkts] = streams[slot].2;
                n_pkts += 1;
                streams[slot].2 = 0;
            }
        }
        if page.is_eos() {
            if streams[slot].2 != 0 {
                return Ok(0);
            }
            n_streams -= 1;
            streams[slot] = streams[n_streams];
        }

        let is_target = page.serial == serial;
        for &pkt_len in &page_pkts[..n_pkts] {
            buffered -= pkt_len;
            if is_target {
                seen_target += 1;
                held = held
                    .checked_add(pkt_len)
                    .ok_or_else(|| overflow_err(limits))?;
                if seen_target == 3 {
                    return Ok(buffered);
                }
            }
        }
        if is_target && page.is_eos() {
            return Ok(0);
        }
    }
    Ok(0)
}

fn validate_vorbis_comment(comment: &[u8]) -> Result<(), AudioError> {
    if comment.len() < 7 {
        return Err(AudioError::UnexpectedEof);
    }
    if !comment.starts_with(b"\x03vorbis") {
        return Err(AudioError::InvalidSignature);
    }
    let read_len = |pos: &mut usize| -> Result<usize, AudioError> {
        let end = pos.checked_add(4).ok_or(AudioError::UnexpectedEof)?;
        let raw = comment.get(*pos..end).ok_or(AudioError::UnexpectedEof)?;
        *pos = end;
        let n = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        usize::try_from(n).map_err(|_| AudioError::UnexpectedEof)
    };
    let skip = |pos: usize, len: usize| -> Result<usize, AudioError> {
        let next = pos.checked_add(len).ok_or(AudioError::UnexpectedEof)?;
        if next > comment.len() {
            Err(AudioError::UnexpectedEof)
        } else {
            Ok(next)
        }
    };
    let mut pos = 7usize;
    let vendor_len = read_len(&mut pos)?;
    pos = skip(pos, vendor_len)?;
    let user_count = read_len(&mut pos)?;
    if user_count > (comment.len() - pos) / 4 {
        return Err(AudioError::UnexpectedEof);
    }
    for _ in 0..user_count {
        let len = read_len(&mut pos)?;
        pos = skip(pos, len)?;
    }
    let framing = *comment.get(pos).ok_or(AudioError::UnexpectedEof)?;
    if (framing & 1) == 0 {
        return Err(AudioError::InvalidHeader);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINE_VORBIS_OGG: &[u8] = include_bytes!("../../../rune/tests/fixtures/sine-vorbis.ogg");

    fn push_pkt(
        out: &mut Vec<u8>,
        seq: &mut u32,
        bos: bool,
        eos: bool,
        payload: &[u8],
        page_segs: usize,
    ) {
        let mut off = 0usize;
        let mut first = true;
        loop {
            let rem = payload.len() - off;
            let full = rem / 255;
            let tail = rem % 255;
            let (take, done) = if full + 1 <= page_segs { (rem, true) } else { (page_segs * 255, false) };
            let n_segs = if done { full + 1 } else { page_segs };
            let mut flags = 0u8;
            if !first { flags |= 0x01; }
            if bos && first { flags |= 0x02; }
            if eos && done { flags |= 0x04; }
            let granule = if done { 0u64 } else { u64::MAX };
            let mut page = Vec::with_capacity(27 + n_segs + take);
            page.extend_from_slice(&[b'O', b'g', b'g', b'S', 0, flags]);
            page.extend_from_slice(&granule.to_le_bytes());
            page.extend_from_slice(&1u32.to_le_bytes());
            page.extend_from_slice(&seq.to_le_bytes());
            page.extend_from_slice(&[0, 0, 0, 0, n_segs as u8]);
            if done {
                page.resize(27 + full, 255);
                page.push(tail as u8);
            } else {
                page.resize(27 + page_segs, 255);
            }
            page.extend_from_slice(&payload[off..off + take]);
            let crc = ogg::crc32(&page);
            page[22..26].copy_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&page);
            *seq += 1;
            off += take;
            first = false;
            if done { break; }
        }
    }

    #[test]
    fn vorbis_releases_multipage_comment_and_shrinks_setup_within_max_bytes() {
        let mut pkts = Vec::new();
        let mut src = OggPacketReader::new(SINE_VORBIS_OGG);
        while let Some(p) = src.next_packet().unwrap() {
            pkts.push(p.data);
        }
        let (ident, setup) = (&pkts[0], &pkts[2]);
        let vendor_len = 16_384u32;
        let mut comment = Vec::with_capacity(16 + vendor_len as usize);
        comment.extend_from_slice(b"\x03vorbis");
        comment.extend_from_slice(&vendor_len.to_le_bytes());
        comment.resize(11 + vendor_len as usize, b'x');
        comment.extend_from_slice(&[0, 0, 0, 0, 1]);

        let build = |setup_segs: usize| {
            let (mut s, mut seq) = (Vec::new(), 0u32);
            push_pkt(&mut s, &mut seq, true, false, ident, 255);
            push_pkt(&mut s, &mut seq, false, false, &comment, 32);
            push_pkt(&mut s, &mut seq, false, true, setup, setup_segs);
            s
        };
        let stream_single = build(255);
        let stream_multi = build(4);

        let mut r = OggPacketReader::new(&stream_single);
        assert_eq!(r.next_packet_borrowed().unwrap().unwrap().data.len(), 30);
        assert_eq!(r.next_packet_borrowed().unwrap().unwrap().data.len(), comment.len());
        assert!(r.retained_capacity() >= comment.len());
        r.release_idle_buffers();
        assert_eq!(r.retained_capacity(), 0);
        assert_eq!(r.next_packet_borrowed().unwrap().unwrap().data, setup.as_slice());
        assert_eq!(r.retained_capacity(), 0);

        let sb = VorbisDecoder::from_headers(ident, EMPTY_VORBIS_COMMENT, setup)
            .unwrap()
            .scratch_bytes();
        let exact = (setup.len() + sb).max(ident.len() + comment.len() + setup.len());
        let lim = |max_bytes| DecodeLimits { max_bytes, ..DecodeLimits::default() };
        let mut out = Vec::new();
        for stream in [&stream_single, &stream_multi] {
            assert!(matches!(
                decode_ogg(stream, &lim(exact - 1), false, false, &mut out),
                Err(AudioError::MemoryLimitExceeded { .. })
            ));
            let (info, lead, trail) = decode_ogg(stream, &lim(exact), false, false, &mut out).unwrap();
            assert_eq!((info.sample_rate, info.channels, info.total_frames, lead, trail), (22_050, 2, Some(0), 0, 0));
        }
    }
}

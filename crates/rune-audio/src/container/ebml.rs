//! EBML / Matroska / WebM audio decoding (Opus, Vorbis, FLAC, and raw PCM) with `CodecDelay` and
//! `DiscardPadding` trimming across single-frame and multi-lace blocks.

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
    NS_PER_SEC, checked_add_frames, is_skippable_flac_packet_err, is_skippable_opus_err,
    is_skippable_vorbis_err, max_samples_for, opus_packet_frames, overflow_err,
    reserve_audio_samples, reserve_temp_samples, scale_ticks,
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
    if !out.len().is_multiple_of(ch) {
        return Err(AudioError::InvalidData);
    }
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
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let mut reader = EbmlReader::with_limits(bytes, *limits)?;
    let track = *reader
        .info()
        .default_track()
        .ok_or(AudioError::MissingData)?;
    match track.codec {
        EbmlCodec::Opus => {
            decode_ebml_opus(&mut reader, track, limits, apply_trim, skip_corrupt, out)
        }
        EbmlCodec::Vorbis => {
            decode_ebml_vorbis(&mut reader, track, limits, apply_trim, skip_corrupt, out)
        }
        EbmlCodec::Flac => {
            decode_ebml_flac(&mut reader, track, limits, apply_trim, skip_corrupt, out)
        }
        EbmlCodec::PcmIntLit | EbmlCodec::PcmFloatIeee => {
            decode_ebml_pcm(&mut reader, track, limits, apply_trim, skip_corrupt, out)
        }
        EbmlCodec::Unknown => Err(AudioError::UnsupportedFormat),
    }
}

fn decode_ebml_opus(
    reader: &mut EbmlReader<'_>,
    track: EbmlTrack<'_>,
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let head = parse_opus_head(track.codec_private)?;
    let ch_u16 = u16::from(head.channels);
    let ch = usize::from(head.channels);
    limits.validate_stream(opus::SAMPLE_RATE_HZ, ch_u16)?;
    let scratch_bytes = OpusDecoder::scratch_bytes(head.channels);
    limits.check_bytes(scratch_bytes)?;
    let mut dec = OpusDecoder::from_head(head)?;
    out.clear();

    let leading_skip = if apply_trim {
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
    let mut raw_frames = 0u64;
    let mut trim = BlockTrim::new(leading_skip, apply_trim);

    while let Some(pkt) = reader.next_packet()? {
        if pkt.track_number != track.track_number {
            continue;
        }
        let block_id = reader.current_block_id();
        let pkt_frames = match opus_packet_frames(pkt.data, dec.last_frame_size()) {
            Ok(n) => n,
            Err(e) if skip_corrupt && is_skippable_opus_err(e) => {
                trim.begin_packet(block_id, out.len(), None, opus::SAMPLE_RATE_HZ);
                continue;
            }
            Err(e) => return Err(e),
        };
        let next_raw = checked_add_frames(raw_frames, pkt_frames as u64, limits)?;
        let pkt_samples = pkt_frames
            .checked_mul(ch)
            .ok_or_else(|| overflow_err(limits))?;
        reserve_temp_samples(&mut pkt_buf, pkt_samples, out.len(), scratch_bytes, limits)?;
        let n = match dec.decode_packet(pkt.data, &mut pkt_buf) {
            Ok(n) => n,
            Err(e) if skip_corrupt && is_skippable_opus_err(e) => {
                trim.begin_packet(block_id, out.len(), None, opus::SAMPLE_RATE_HZ);
                continue;
            }
            Err(e) => return Err(e),
        };
        raw_frames = next_raw;
        trim.begin_packet(
            block_id,
            out.len(),
            pkt.discard_padding,
            opus::SAMPLE_RATE_HZ,
        );
        trim.append_buffered(
            &pkt_buf,
            n,
            ch,
            opus::SAMPLE_RATE_HZ,
            pkt.discard_padding,
            scratch_bytes,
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
    Ok((info, trim.leading_trimmed, trim.trailing_trimmed))
}

fn decode_ebml_vorbis(
    reader: &mut EbmlReader<'_>,
    track: EbmlTrack<'_>,
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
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
    let min_pkt_frames = usize::from(head.blocksize_0) / 2;
    let max_pkt_samples = (usize::from(head.blocksize_1) / 2)
        .checked_mul(ch)
        .ok_or_else(|| overflow_err(limits))?;
    limits.check_bytes(
        max_pkt_samples
            .checked_mul(size_of::<f32>())
            .ok_or_else(|| overflow_err(limits))?,
    )?;
    let mut dec = VorbisDecoder::from_headers_with_limit(
        headers[0],
        headers[1],
        headers[2],
        limits.max_bytes,
    )?;
    out.clear();

    let leading_skip = if apply_trim && track.codec_delay > 0 {
        usize::try_from(scale_ticks(track.codec_delay, head.sample_rate, NS_PER_SEC))
            .unwrap_or(usize::MAX)
    } else {
        0
    };
    let max_samples = max_samples_for(limits, ch_u16);
    let mut pkt_buf = Vec::new();
    let mut raw_frames = 0u64;
    let mut primed = false;
    let mut trim = BlockTrim::new(leading_skip, apply_trim);

    while let Some(pkt) = reader.next_packet()? {
        if pkt.track_number != track.track_number {
            continue;
        }
        let block_id = reader.current_block_id();
        if primed {
            let _min = checked_add_frames(raw_frames, min_pkt_frames as u64, limits)?;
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
        let n = match dec.decode_packet(pkt.data, &mut pkt_buf) {
            Ok(n) => n,
            Err(e) if skip_corrupt && is_skippable_vorbis_err(e) => {
                pkt_buf.clear();
                trim.begin_packet(block_id, out.len(), None, head.sample_rate);
                continue;
            }
            Err(e) => return Err(map_vorbis_err(e, limits)),
        };
        primed = true;
        raw_frames = checked_add_frames(raw_frames, n as u64, limits)?;
        trim.begin_packet(block_id, out.len(), pkt.discard_padding, head.sample_rate);
        trim.append_buffered(
            &pkt_buf,
            n,
            ch,
            head.sample_rate,
            pkt.discard_padding,
            dec.scratch_bytes(),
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
    Ok((info, trim.leading_trimmed, trim.trailing_trimmed))
}

fn decode_ebml_flac(
    reader: &mut EbmlReader<'_>,
    track: EbmlTrack<'_>,
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    let flac_info = flac::probe_flac(track.codec_private)?;
    let ch = usize::from(flac_info.channels);
    limits.validate_stream(flac_info.sample_rate, flac_info.channels)?;
    out.clear();
    let mut scratch = Vec::new();
    let mut raw_frames = 0u64;
    let mut trim = BlockTrim::new(0, apply_trim);

    while let Some(pkt) = reader.next_packet()? {
        if pkt.track_number != track.track_number {
            continue;
        }
        let block_id = reader.current_block_id();
        let before = out.len();
        let n = match flac::decode_flac_frame_with_offset(
            pkt.data,
            &flac_info,
            limits,
            raw_frames,
            &mut scratch,
            out,
        ) {
            Ok(n) => n,
            Err(e) if skip_corrupt && is_skippable_flac_packet_err(e) => {
                trim.begin_packet(block_id, before, None, flac_info.sample_rate);
                continue;
            }
            Err(e) => return Err(e),
        };
        raw_frames = checked_add_frames(raw_frames, n as u64, limits)?;
        trim.begin_packet(block_id, before, pkt.discard_padding, flac_info.sample_rate);
        trim.apply_inline(
            out,
            before,
            n,
            ch,
            flac_info.sample_rate,
            pkt.discard_padding,
        );
    }

    let info = AudioInfo {
        format: AudioFormat::Ebml,
        sample_rate: flac_info.sample_rate,
        channels: flac_info.channels,
        bits_per_sample: Some(flac_info.bits_per_sample),
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, trim.leading_trimmed, trim.trailing_trimmed))
}

fn decode_ebml_pcm(
    reader: &mut EbmlReader<'_>,
    track: EbmlTrack<'_>,
    limits: &DecodeLimits,
    apply_trim: bool,
    skip_corrupt: bool,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    limits.validate_stream(track.sample_rate, track.channels)?;
    let bps = validate_pcm_format(track.codec, track.bit_depth)?;
    let ch = usize::from(track.channels);
    let bytes_per_frame = ch.checked_mul(bps).ok_or(AudioError::InvalidHeader)?;
    out.clear();
    let mut raw_frames = 0u64;
    let mut trim = BlockTrim::new(0, apply_trim);

    while let Some(pkt) = reader.next_packet()? {
        if pkt.track_number != track.track_number {
            continue;
        }
        if !pkt.data.len().is_multiple_of(bytes_per_frame) {
            if skip_corrupt {
                trim.begin_packet(reader.current_block_id(), out.len(), None, track.sample_rate);
                continue;
            }
            return Err(AudioError::InvalidData);
        }
        let pkt_frames = pkt.data.len() / bytes_per_frame;
        raw_frames = checked_add_frames(raw_frames, pkt_frames as u64, limits)?;
        let block_id = reader.current_block_id();
        let before = out.len();
        let n = decode_pcm_packet(
            track.codec,
            pkt.data,
            track.channels,
            track.bit_depth,
            limits,
            out,
        )?;
        trim.begin_packet(block_id, before, pkt.discard_padding, track.sample_rate);
        trim.apply_inline(out, before, n, ch, track.sample_rate, pkt.discard_padding);
    }

    let info = AudioInfo {
        format: AudioFormat::Ebml,
        sample_rate: track.sample_rate,
        channels: track.channels,
        bits_per_sample: track.bit_depth,
        total_frames: Some((out.len() / ch) as u64),
    };
    Ok((info, trim.leading_trimmed, trim.trailing_trimmed))
}

/// Tracks stream-level `CodecDelay` and per-block `DiscardPadding` across multi-lace EBML blocks.
struct BlockTrim {
    apply: bool,
    leading_skip: usize,
    block_id: u64,
    block_start_len: usize,
    block_leading: usize,
    leading_trimmed: u64,
    trailing_trimmed: u64,
}

impl BlockTrim {
    #[inline]
    const fn new(leading_skip: usize, apply: bool) -> Self {
        Self {
            apply,
            leading_skip,
            block_id: 0,
            block_start_len: 0,
            block_leading: 0,
            leading_trimmed: 0,
            trailing_trimmed: 0,
        }
    }

    #[inline]
    fn begin_packet(
        &mut self,
        block_id: u64,
        out_len_before: usize,
        discard_padding: Option<i64>,
        sample_rate: u32,
    ) {
        if !self.apply {
            return;
        }
        if block_id != self.block_id {
            self.block_id = block_id;
            self.block_start_len = out_len_before;
            self.block_leading = 0;
        }
        if let Some(dp) = discard_padding
            && dp < 0
        {
            self.block_leading =
                usize::try_from(scale_ticks(dp.unsigned_abs(), sample_rate, NS_PER_SEC))
                    .unwrap_or(usize::MAX);
        }
    }

    fn append_buffered(
        &mut self,
        pkt_buf: &Vec<f32>,
        frames: usize,
        ch: usize,
        sample_rate: u32,
        discard_padding: Option<i64>,
        overhead_bytes: usize,
        limits: &DecodeLimits,
        max_samples: usize,
        out: &mut Vec<f32>,
    ) -> Result<(), AudioError> {
        let (mut start, mut end) = (0usize, frames);
        if self.apply {
            let skip_codec = self.leading_skip.min(end - start);
            start += skip_codec;
            self.leading_skip -= skip_codec;
            self.leading_trimmed = self.leading_trimmed.saturating_add(skip_codec as u64);

            let skip_block = self.block_leading.min(end - start);
            start += skip_block;
            self.block_leading -= skip_block;
            self.leading_trimmed = self.leading_trimmed.saturating_add(skip_block as u64);

            if let Some(dp) = discard_padding
                && dp > 0
            {
                let mut drop_trail =
                    usize::try_from(scale_ticks(dp as u64, sample_rate, NS_PER_SEC))
                        .unwrap_or(usize::MAX);
                let from_pkt = drop_trail.min(end - start);
                end -= from_pkt;
                drop_trail -= from_pkt;
                self.trailing_trimmed = self.trailing_trimmed.saturating_add(from_pkt as u64);

                if drop_trail > 0 {
                    let prev_in_block = out.len().saturating_sub(self.block_start_len) / ch;
                    let from_prev = drop_trail.min(prev_in_block);
                    out.truncate(out.len() - from_prev * ch);
                    self.trailing_trimmed = self.trailing_trimmed.saturating_add(from_prev as u64);
                }
            }
        }
        let slice = &pkt_buf[start * ch..end * ch];
        if !slice.is_empty() {
            let temp_bytes = pkt_buf.capacity().saturating_mul(size_of::<f32>());
            let total_overhead = overhead_bytes.saturating_add(temp_bytes);
            reserve_audio_samples(out, slice.len(), total_overhead, limits, max_samples)?;
            out.extend_from_slice(slice);
        }
        Ok(())
    }

    fn apply_inline(
        &mut self,
        out: &mut Vec<f32>,
        before_len: usize,
        frames: usize,
        ch: usize,
        sample_rate: u32,
        discard_padding: Option<i64>,
    ) {
        if !self.apply {
            return;
        }
        let skip_block = self.block_leading.min(frames);
        if skip_block > 0 {
            drop(out.drain(before_len..before_len + skip_block * ch));
            self.block_leading -= skip_block;
            self.leading_trimmed = self.leading_trimmed.saturating_add(skip_block as u64);
        }
        if let Some(dp) = discard_padding
            && dp > 0
        {
            let block_emitted = out.len().saturating_sub(self.block_start_len) / ch;
            let drop_trail = usize::try_from(scale_ticks(dp as u64, sample_rate, NS_PER_SEC))
                .unwrap_or(usize::MAX)
                .min(block_emitted);
            if drop_trail > 0 {
                out.truncate(out.len() - drop_trail * ch);
                self.trailing_trimmed = self.trailing_trimmed.saturating_add(drop_trail as u64);
            }
        }
    }
}

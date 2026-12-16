//! Low-level EBML element IDs, VINT/scalar readers, lacing size decoders, and element parsers.

use alloc::vec::Vec;
use core::mem::size_of;

use crate::error::{AudioError, DecodeLimits, try_reserve_bounded};

use super::{
    DEFAULT_TIMESTAMP_SCALE, EbmlCodec, EbmlTrack, MAX_EBML_DEPTH, MAX_EBML_LACED_FRAMES,
    MAX_EBML_TRACKS,
};

const TRACK_TYPE_AUDIO: u64 = 2;
pub(super) const DEFAULT_SAMPLE_RATE: u32 = 8_000;
const DEFAULT_CHANNELS: u16 = 1;

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_EBML_READ_VERSION: u32 = 0x42F7;
const ID_EBML_MAX_ID_LENGTH: u32 = 0x42F2;
const ID_EBML_MAX_SIZE_LENGTH: u32 = 0x42F3;
const ID_DOC_TYPE: u32 = 0x4282;
pub(super) const ID_VOID: u32 = 0xEC;
pub(super) const ID_CRC32: u32 = 0xBF;
pub(super) const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
pub(super) const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const ID_DURATION: u32 = 0x4489;
pub(super) const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_UID: u32 = 0x73C5;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_FLAG_DEFAULT: u32 = 0x88;
const ID_DEFAULT_DURATION: u32 = 0x23_E383;
const ID_CODEC_ID: u32 = 0x86;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_CODEC_DELAY: u32 = 0x56AA;
const ID_SEEK_PRE_ROLL: u32 = 0x56BB;
const ID_AUDIO: u32 = 0xE1;
const ID_SAMPLING_FREQUENCY: u32 = 0xB5;
const ID_CHANNELS: u32 = 0x9F;
const ID_BIT_DEPTH: u32 = 0x6264;
pub(super) const ID_CLUSTER: u32 = 0x1F43_B675;
pub(super) const ID_CLUSTER_TIMESTAMP: u32 = 0xE7;
pub(super) const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_BLOCK_DURATION: u32 = 0x9B;
const ID_REFERENCE_BLOCK: u32 = 0xFB;
pub(super) const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_DISCARD_PADDING: u32 = 0x75A2;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_ATTACHMENTS: u32 = 0x1941_A469;
const ID_CHAPTERS: u32 = 0x1043_A770;
const ID_TAGS: u32 = 0x1254_C367;

fn for_each_child<'a>(
    data: &'a [u8],
    depth: usize,
    mut f: impl FnMut(u32, &'a [u8], usize) -> Result<(), AudioError>,
) -> Result<(), AudioError> {
    let child_depth = enter_depth(depth)?;
    let mut pos = 0usize;
    while pos < data.len() {
        let (id, size, len) = read_element_header(&data[pos..])?;
        let start = pos + len;
        let end = checked_slice_end(start, size, data.len())?;
        f(id, &data[start..end], child_depth)?;
        pos = end;
    }
    Ok(())
}

pub(super) fn parse_ebml_header(data: &[u8], depth: usize) -> Result<&str, AudioError> {
    let mut doc_type = "";
    for_each_child(data, depth, |id, payload, _| {
        match id {
            ID_EBML_READ_VERSION if read_uint(payload)? > 1 => {
                return Err(AudioError::UnsupportedFormat);
            }
            ID_EBML_MAX_ID_LENGTH if read_uint(payload)? > 4 => {
                return Err(AudioError::UnsupportedFormat);
            }
            ID_EBML_MAX_SIZE_LENGTH if read_uint(payload)? > 8 => {
                return Err(AudioError::UnsupportedFormat);
            }
            ID_DOC_TYPE => doc_type = read_ebml_str(payload)?,
            _ => {}
        }
        Ok(())
    })?;
    if !matches!(doc_type, "webm" | "matroska") {
        return Err(AudioError::UnsupportedFormat);
    }
    Ok(doc_type)
}

pub(super) fn parse_info(data: &[u8], depth: usize) -> Result<(u64, Option<u64>), AudioError> {
    let mut scale = DEFAULT_TIMESTAMP_SCALE;
    let mut raw_duration = None;
    for_each_child(data, depth, |id, payload, _| {
        match id {
            ID_TIMESTAMP_SCALE => scale = read_uint(payload)?,
            ID_DURATION => raw_duration = Some(read_float(payload)?),
            _ => {}
        }
        Ok(())
    })?;
    if scale == 0 {
        return Err(AudioError::InvalidHeader);
    }
    let duration_ns = match raw_duration {
        Some(t) if !t.is_finite() || t < 0.0 => return Err(AudioError::InvalidHeader),
        Some(t) if t > 0.0 => {
            let ns = t * (scale as f64);
            (ns.is_finite() && ns < (u64::MAX as f64)).then_some((ns + 0.5) as u64)
        }
        _ => None,
    };
    Ok((scale, duration_ns))
}

pub(super) fn parse_tracks<'a>(
    data: &'a [u8],
    depth: usize,
    limits: &DecodeLimits,
    tracks: &mut Vec<EbmlTrack<'a>>,
) -> Result<(), AudioError> {
    for_each_child(data, depth, |id, payload, d| {
        if id == ID_TRACK_ENTRY {
            if let Some(track) = parse_track_entry(payload, d, limits)? {
                if tracks.len() >= MAX_EBML_TRACKS {
                    return Err(AudioError::UnsupportedFormat);
                }
                let track_size = size_of::<EbmlTrack<'_>>();
                let needed = tracks.len().saturating_add(1).saturating_mul(track_size);
                limits.check_bytes(needed)?;
                let max_tracks = MAX_EBML_TRACKS.min(limits.max_bytes / track_size);
                try_reserve_bounded(tracks, 1, max_tracks)?;
                tracks.push(track);
            }
        }
        Ok(())
    })
}

fn parse_track_entry<'a>(
    data: &'a [u8],
    depth: usize,
    limits: &DecodeLimits,
) -> Result<Option<EbmlTrack<'a>>, AudioError> {
    let mut track = EbmlTrack {
        track_number: 0,
        track_uid: None,
        track_type: 0,
        codec_id: "",
        codec: EbmlCodec::Unknown,
        codec_private: &[],
        is_default: true,
        sample_rate: DEFAULT_SAMPLE_RATE,
        channels: DEFAULT_CHANNELS,
        bit_depth: None,
        codec_delay: 0,
        seek_pre_roll: 0,
        default_duration: None,
    };
    for_each_child(data, depth, |id, payload, d| {
        match id {
            ID_TRACK_NUMBER => track.track_number = read_uint(payload)?,
            ID_TRACK_UID => track.track_uid = Some(read_uint(payload)?),
            ID_TRACK_TYPE => track.track_type = read_uint(payload)?,
            ID_FLAG_DEFAULT => track.is_default = read_uint(payload)? != 0,
            ID_DEFAULT_DURATION => track.default_duration = Some(read_uint(payload)?),
            ID_CODEC_ID => track.codec_id = read_ebml_str(payload)?,
            ID_CODEC_PRIVATE => track.codec_private = payload,
            ID_CODEC_DELAY => track.codec_delay = read_uint(payload)?,
            ID_SEEK_PRE_ROLL => track.seek_pre_roll = read_uint(payload)?,
            ID_AUDIO => {
                (track.sample_rate, track.channels, track.bit_depth) = parse_audio(payload, d)?;
            }
            _ => {}
        }
        Ok(())
    })?;
    if track.track_type != TRACK_TYPE_AUDIO {
        return Ok(None);
    }
    if track.track_number == 0 || track.codec_id.is_empty() {
        return Err(AudioError::InvalidHeader);
    }
    track.codec = EbmlCodec::from_id(track.codec_id);
    limits.validate_stream(track.sample_rate, track.channels)?;
    Ok(Some(track))
}

fn parse_audio(data: &[u8], depth: usize) -> Result<(u32, u16, Option<u16>), AudioError> {
    let (mut rate, mut channels, mut bit_depth) = (DEFAULT_SAMPLE_RATE, DEFAULT_CHANNELS, None);
    for_each_child(data, depth, |id, payload, _| {
        match id {
            ID_SAMPLING_FREQUENCY => {
                let v = read_float(payload)?;
                if !v.is_finite() || v <= 0.0 || v >= f64::from(u32::MAX) + 0.5 {
                    return Err(AudioError::InvalidHeader);
                }
                let rounded = (v + 0.5) as u32;
                if rounded == 0 {
                    return Err(AudioError::InvalidHeader);
                }
                rate = rounded;
            }
            ID_CHANNELS => {
                channels =
                    u16::try_from(read_uint(payload)?).map_err(|_| AudioError::InvalidHeader)?;
            }
            ID_BIT_DEPTH => {
                let bd =
                    u16::try_from(read_uint(payload)?).map_err(|_| AudioError::InvalidHeader)?;
                if bd == 0 {
                    return Err(AudioError::InvalidHeader);
                }
                bit_depth = Some(bd);
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok((rate, channels, bit_depth))
}

pub(super) fn parse_block_group(
    data: &[u8],
    depth: usize,
) -> Result<(&[u8], bool, Option<u64>, Option<i64>), AudioError> {
    let (mut block, mut has_ref, mut duration, mut discard) = (None, false, None, None);
    for_each_child(data, depth, |id, payload, _| {
        match id {
            ID_BLOCK => block = Some(payload),
            ID_BLOCK_DURATION => duration = Some(read_uint(payload)?),
            ID_DISCARD_PADDING => discard = Some(read_sint(payload)?),
            ID_REFERENCE_BLOCK => has_ref = true,
            _ => {}
        }
        Ok(())
    })?;
    Ok((
        block.ok_or(AudioError::InvalidChunk)?,
        has_ref,
        duration,
        discard,
    ))
}

pub(super) fn read_xiph_sizes(
    data: &[u8],
    sizes: &mut [usize; MAX_EBML_LACED_FRAMES - 1],
) -> Result<(usize, usize), AudioError> {
    let &n_minus_1 = data.first().ok_or(AudioError::UnexpectedEof)?;
    let count = usize::from(n_minus_1) + 1;
    let (mut pos, mut sum) = (1usize, 0usize);
    for slot in &mut sizes[..count - 1] {
        let mut len = 0usize;
        loop {
            let &b = data.get(pos).ok_or(AudioError::UnexpectedEof)?;
            pos += 1;
            len = len
                .checked_add(usize::from(b))
                .ok_or(AudioError::InvalidChunk)?;
            if sum.checked_add(len).is_none_or(|t| t > data.len() - pos) {
                return Err(AudioError::UnexpectedEof);
            }
            if b < 255 {
                break;
            }
        }
        sum += len;
        *slot = len;
    }
    Ok((count, pos))
}

pub(super) fn read_ebml_sizes(
    data: &[u8],
    sizes: &mut [usize; MAX_EBML_LACED_FRAMES - 1],
) -> Result<(usize, usize), AudioError> {
    let &n_minus_1 = data.first().ok_or(AudioError::UnexpectedEof)?;
    let count = usize::from(n_minus_1) + 1;
    let mut pos = 1usize;
    if count > 1 {
        let (first_u64, consumed) = read_vint_u64(&data[pos..])?;
        pos += consumed;
        let mut prev = i64::try_from(first_u64).map_err(|_| AudioError::InvalidChunk)?;
        let first_len = usize::try_from(first_u64).map_err(|_| AudioError::UnexpectedEof)?;
        if first_len > data.len() - pos {
            return Err(AudioError::UnexpectedEof);
        }
        sizes[0] = first_len;
        let mut sum = first_len;
        for slot in &mut sizes[1..count - 1] {
            let (delta, consumed) = read_vint_i64(&data[pos..])?;
            pos += consumed;
            let next = prev.checked_add(delta).ok_or(AudioError::InvalidChunk)?;
            let len = usize::try_from(next).map_err(|_| {
                if next < 0 {
                    AudioError::InvalidChunk
                } else {
                    AudioError::UnexpectedEof
                }
            })?;
            sum = sum.checked_add(len).ok_or(AudioError::UnexpectedEof)?;
            if sum > data.len() - pos {
                return Err(AudioError::UnexpectedEof);
            }
            prev = next;
            *slot = len;
        }
    }
    Ok((count, pos))
}

#[inline]
pub(super) fn enter_depth(depth: usize) -> Result<usize, AudioError> {
    let next = depth.checked_add(1).ok_or(AudioError::InvalidChunk)?;
    if next > MAX_EBML_DEPTH {
        return Err(AudioError::InvalidChunk);
    }
    Ok(next)
}

#[inline]
pub(super) fn is_level0_id(id: u32) -> bool {
    matches!(id, ID_EBML | ID_SEGMENT)
}

#[inline]
pub(super) fn is_segment_child_id(id: u32) -> bool {
    matches!(
        id,
        ID_SEEK_HEAD
            | ID_INFO
            | ID_TRACKS
            | ID_CLUSTER
            | ID_CUES
            | ID_ATTACHMENTS
            | ID_CHAPTERS
            | ID_TAGS
    )
}

#[inline]
pub(super) fn read_element_header(data: &[u8]) -> Result<(u32, Option<u64>, usize), AudioError> {
    let (id, id_len) = read_element_id(data)?;
    let (size, size_len) = read_vint_size(&data[id_len..])?;
    Ok((id, size, id_len + size_len))
}

#[inline]
pub(super) fn checked_slice_end(
    start: usize,
    size: Option<u64>,
    limit: usize,
) -> Result<usize, AudioError> {
    let sz = size.ok_or(AudioError::InvalidChunk)?;
    if sz > (limit - start) as u64 {
        return Err(AudioError::UnexpectedEof);
    }
    Ok(start + sz as usize)
}

pub(super) fn read_element_id(data: &[u8]) -> Result<(u32, usize), AudioError> {
    let &first = data.first().ok_or(AudioError::UnexpectedEof)?;
    let zeros = first.leading_zeros() as usize;
    if zeros >= 4 {
        return Err(AudioError::InvalidChunk);
    }
    let len = zeros + 1;
    let slice = data.get(..len).ok_or(AudioError::UnexpectedEof)?;
    let mut id = 0u32;
    for &b in slice {
        id = (id << 8) | u32::from(b);
    }
    let mask = (1u32 << (7 * len)) - 1;
    let vdata = id & mask;
    if vdata == 0 || vdata == mask {
        return Err(AudioError::InvalidChunk);
    }
    Ok((id, len))
}

fn read_vint_raw(data: &[u8]) -> Result<(u64, u64, usize), AudioError> {
    let &first = data.first().ok_or(AudioError::UnexpectedEof)?;
    if first == 0 {
        return Err(AudioError::InvalidChunk);
    }
    let zeros = first.leading_zeros() as usize;
    let len = zeros + 1;
    let slice = data.get(..len).ok_or(AudioError::UnexpectedEof)?;
    let first_mask = (0x80u8 >> zeros) - 1;
    let (mut val, mut all_ones) = (u64::from(first & first_mask), u64::from(first_mask));
    for &b in &slice[1..] {
        val = (val << 8) | u64::from(b);
        all_ones = (all_ones << 8) | 0xFF;
    }
    Ok((val, all_ones, len))
}

#[inline]
pub(super) fn read_vint_size(data: &[u8]) -> Result<(Option<u64>, usize), AudioError> {
    let (val, all_ones, len) = read_vint_raw(data)?;
    Ok((if val == all_ones { None } else { Some(val) }, len))
}

#[inline]
pub(super) fn read_vint_u64(data: &[u8]) -> Result<(u64, usize), AudioError> {
    let (val, _, len) = read_vint_raw(data)?;
    Ok((val, len))
}

#[inline]
fn read_vint_i64(data: &[u8]) -> Result<(i64, usize), AudioError> {
    let (val, all_ones, len) = read_vint_raw(data)?;
    Ok(((val as i64) - ((all_ones >> 1) as i64), len))
}

pub(super) fn read_uint(data: &[u8]) -> Result<u64, AudioError> {
    if data.len() > 8 {
        return Err(AudioError::InvalidChunk);
    }
    let mut v = 0u64;
    for &b in data {
        v = (v << 8) | u64::from(b);
    }
    Ok(v)
}

pub(super) fn read_sint(data: &[u8]) -> Result<i64, AudioError> {
    let Some(&first) = data.first() else {
        return Ok(0);
    };
    if data.len() > 8 {
        return Err(AudioError::InvalidChunk);
    }
    let mut v = if (first & 0x80) != 0 { u64::MAX } else { 0 };
    for &b in data {
        v = (v << 8) | u64::from(b);
    }
    Ok(v as i64)
}

fn read_float(data: &[u8]) -> Result<f64, AudioError> {
    match data.len() {
        0 => Ok(0.0),
        4 => Ok(f64::from(f32::from_be_bytes([
            data[0], data[1], data[2], data[3],
        ]))),
        8 => Ok(f64::from_be_bytes([
            data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
        ])),
        _ => Err(AudioError::InvalidChunk),
    }
}

fn read_ebml_str(data: &[u8]) -> Result<&str, AudioError> {
    let mut end = data.len();
    while end > 0 && data[end - 1] == 0 {
        end -= 1;
    }
    core::str::from_utf8(&data[..end]).map_err(|_| AudioError::InvalidHeader)
}

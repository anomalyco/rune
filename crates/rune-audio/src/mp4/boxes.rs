//! ISO BMFF box framing, bounds-checked readers, `stsd`/`esds`, `elst`, and `iTunSMPB` parsing.

use core::str;

use super::tables::MAX_TABLE_ENTRIES;
use super::{Mp4Codec, Mp4Error};

/// Maximum allowed container box nesting depth (top-level boxes are at depth 0).
pub const MAX_BOX_DEPTH: usize = 16;

/// Parsed ISO BMFF box header paired with its borrowed payload slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mp4Box<'a> {
    /// Four-character box type code.
    pub(super) kind: [u8; 4],
    /// Borrowed payload immediately following the box header (and 16-byte `uuid` usertype, if any).
    pub(super) payload: &'a [u8],
}

/// Sequential iterator over sibling ISO BMFF boxes within a single parent slice.
#[derive(Clone, Copy, Debug)]
pub(super) struct BoxIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BoxIter<'a> {
    #[inline]
    pub(super) const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub(super) fn next_box(&mut self) -> Result<Option<Mp4Box<'a>>, Mp4Error> {
        match read_box(self.data, self.pos)? {
            Some((item, next)) => {
                self.pos = next;
                Ok(Some(item))
            }
            None => Ok(None),
        }
    }
}

/// Decoded audio track configuration from the first `stsd` sample entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ParsedStsd<'a> {
    pub(super) codec: Mp4Codec<'a>,
    pub(super) sample_rate: u32,
    pub(super) channels: u16,
    pub(super) sample_size: u16,
}

/// Parsed `iTunSMPB` gapless trim values (`delay`, `padding`, optional non-zero `total_samples`).
pub(super) type ParsedItunSmpb = (u64, u64, Option<u64>);

/// Reads one ISO BMFF box starting at `pos`, handling 32-bit, 64-bit `largesize` (`size == 1`),
/// to-EOF (`size == 0`), and `uuid` extended-type headers.
pub(super) fn read_box(data: &[u8], pos: usize) -> Result<Option<(Mp4Box<'_>, usize)>, Mp4Error> {
    if pos == data.len() {
        return Ok(None);
    }
    let rem = data.get(pos..).ok_or(Mp4Error::UnexpectedEof)?;
    if rem.len() < 8 {
        return Err(Mp4Error::UnexpectedEof);
    }
    let raw_size = u32::from_be_bytes([rem[0], rem[1], rem[2], rem[3]]);
    let kind = [rem[4], rem[5], rem[6], rem[7]];
    let (size, mut hdr) = match raw_size {
        0 => (rem.len(), 8usize),
        1 => {
            if rem.len() < 16 {
                return Err(Mp4Error::UnexpectedEof);
            }
            let large = u64::from_be_bytes([
                rem[8], rem[9], rem[10], rem[11], rem[12], rem[13], rem[14], rem[15],
            ]);
            let size = usize::try_from(large).map_err(|_| Mp4Error::UnexpectedEof)?;
            (size, 16usize)
        }
        n => {
            let size = usize::try_from(n).map_err(|_| Mp4Error::UnexpectedEof)?;
            (size, 8usize)
        }
    };
    if kind == *b"uuid" {
        hdr += 16;
    }
    if size < hdr {
        return Err(Mp4Error::InvalidBox);
    }
    if size > rem.len() {
        return Err(Mp4Error::UnexpectedEof);
    }
    let payload = &rem[hdr..size];
    Ok(Some((Mp4Box { kind, payload }, pos + size)))
}

/// Advances container nesting depth by one level, rejecting depth above [`MAX_BOX_DEPTH`].
#[inline]
pub(super) const fn enter_depth(depth: usize) -> Result<usize, Mp4Error> {
    let next = depth + 1;
    if next > MAX_BOX_DEPTH {
        Err(Mp4Error::NestingTooDeep)
    } else {
        Ok(next)
    }
}

/// Returns `true` for standard headerless ISO BMFF / QuickTime container boxes whose children are
/// direct sibling boxes.
///
/// FullBoxes such as `meta`, `dref`, and `stsd` carry extra prefix bytes and are handled
/// explicitly by their callers rather than included here.
#[inline]
pub(super) fn is_plain_container(kind: [u8; 4]) -> bool {
    matches!(
        &kind,
        b"moov"
            | b"trak"
            | b"edts"
            | b"mdia"
            | b"minf"
            | b"stbl"
            | b"dinf"
            | b"udta"
            | b"wave"
            | b"mvex"
            | b"moof"
            | b"traf"
    )
}

/// Validates box framing and enforces [`MAX_BOX_DEPTH`] recursively across known container boxes.
pub(super) fn check_container_depth(data: &[u8], depth: usize) -> Result<(), Mp4Error> {
    let mut iter = BoxIter::new(data);
    while let Some(item) = iter.next_box()? {
        if is_plain_container(item.kind) {
            let child_depth = enter_depth(depth)?;
            check_container_depth(item.payload, child_depth)?;
        } else if item.kind == *b"meta" {
            let child_depth = enter_depth(depth)?;
            let body = require_full_box_v0(item.payload)?;
            check_container_depth(body, child_depth)?;
        }
    }
    Ok(())
}

/// Returns the first sibling box matching `target`, validating framing up to and including it.
pub(super) fn find_box<'a>(data: &'a [u8], target: &[u8; 4]) -> Result<Option<&'a [u8]>, Mp4Error> {
    let mut iter = BoxIter::new(data);
    while let Some(item) = iter.next_box()? {
        if &item.kind == target {
            return Ok(Some(item.payload));
        }
    }
    Ok(None)
}

/// Validates a 4-byte FullBox header and returns its version byte alongside the remaining body.
#[inline]
pub(super) fn read_full_box(payload: &[u8]) -> Result<(u8, &[u8]), Mp4Error> {
    if payload.len() < 4 {
        return Err(Mp4Error::UnexpectedEof);
    }
    Ok((payload[0], &payload[4..]))
}

/// Validates a version-0 FullBox header and returns the slice after the 4-byte version and flags.
#[inline]
pub(super) fn require_full_box_v0(payload: &[u8]) -> Result<&[u8], Mp4Error> {
    let (version, body) = read_full_box(payload)?;
    if version != 0 {
        return Err(Mp4Error::Unsupported);
    }
    Ok(body)
}

#[inline]
fn require_full_box_v0_flags0(payload: &[u8]) -> Result<&[u8], Mp4Error> {
    let body = require_full_box_v0(payload)?;
    if payload[1..4] != [0, 0, 0] {
        return Err(Mp4Error::InvalidBox);
    }
    Ok(body)
}

#[inline]
pub(super) fn checked_advance(pos: usize, delta: usize, limit: usize) -> Result<usize, Mp4Error> {
    pos.checked_add(delta)
        .filter(|&end| end <= limit)
        .ok_or(Mp4Error::UnexpectedEof)
}

#[inline]
pub(super) fn read_u16_be(data: &[u8], off: usize) -> Result<u16, Mp4Error> {
    let end = checked_advance(off, 2, data.len())?;
    let b = data.get(off..end).ok_or(Mp4Error::UnexpectedEof)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}

#[inline]
pub(super) fn read_i16_be(data: &[u8], off: usize) -> Result<i16, Mp4Error> {
    let end = checked_advance(off, 2, data.len())?;
    let b = data.get(off..end).ok_or(Mp4Error::UnexpectedEof)?;
    Ok(i16::from_be_bytes([b[0], b[1]]))
}

#[inline]
pub(super) fn read_u32_be(data: &[u8], off: usize) -> Result<u32, Mp4Error> {
    let end = checked_advance(off, 4, data.len())?;
    let b = data.get(off..end).ok_or(Mp4Error::UnexpectedEof)?;
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
pub(super) fn read_i32_be(data: &[u8], off: usize) -> Result<i32, Mp4Error> {
    let end = checked_advance(off, 4, data.len())?;
    let b = data.get(off..end).ok_or(Mp4Error::UnexpectedEof)?;
    Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
pub(super) fn read_u64_be(data: &[u8], off: usize) -> Result<u64, Mp4Error> {
    let end = checked_advance(off, 8, data.len())?;
    let b = data.get(off..end).ok_or(Mp4Error::UnexpectedEof)?;
    Ok(u64::from_be_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[inline]
pub(super) fn read_i64_be(data: &[u8], off: usize) -> Result<i64, Mp4Error> {
    let end = checked_advance(off, 8, data.len())?;
    let b = data.get(off..end).ok_or(Mp4Error::UnexpectedEof)?;
    Ok(i64::from_be_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

/// Parses `(timescale, duration)` from a version-0 or version-1 `mvhd` or `mdhd` box payload.
pub(super) fn parse_timescale_duration(payload: &[u8]) -> Result<(u32, u64), Mp4Error> {
    let (version, _) = read_full_box(payload)?;
    match version {
        0 => {
            let timescale = read_u32_be(payload, 12)?;
            let duration = u64::from(read_u32_be(payload, 16)?);
            Ok((timescale, duration))
        }
        1 => {
            let timescale = read_u32_be(payload, 20)?;
            let duration = read_u64_be(payload, 24)?;
            Ok((timescale, duration))
        }
        _ => Err(Mp4Error::Unsupported),
    }
}

/// Parses the 1-based `entry_index` audio sample entry in `stsd` and validates entry framing.
pub(super) fn parse_stsd(
    payload: &[u8],
    entry_index: u32,
    media_timescale: u32,
    depth: usize,
) -> Result<ParsedStsd<'_>, Mp4Error> {
    let (stsd_version, body) = read_full_box(payload)?;
    if stsd_version > 1 {
        return Err(Mp4Error::Unsupported);
    }
    let entry_count = read_u32_be(body, 0)?;
    if entry_count == 0 {
        return Err(Mp4Error::MissingBox);
    }
    if entry_index == 0 || entry_index > entry_count {
        return Err(Mp4Error::InvalidBox);
    }
    let entries_data = body.get(4..).ok_or(Mp4Error::UnexpectedEof)?;
    let mut iter = BoxIter::new(entries_data);
    let mut seen = 0u32;
    let mut selected = None;
    while let Some(entry) = iter.next_box()? {
        seen = seen.saturating_add(1);
        if seen == entry_index && selected.is_none() {
            selected = Some(entry);
        }
    }
    if seen < entry_count {
        return Err(Mp4Error::UnexpectedEof);
    }
    let entry = selected.ok_or(Mp4Error::UnexpectedEof)?;
    parse_audio_sample_entry(entry, stsd_version, media_timescale, enter_depth(depth)?)
}

fn parse_audio_sample_entry(
    entry: Mp4Box<'_>,
    stsd_version: u8,
    media_timescale: u32,
    depth: usize,
) -> Result<ParsedStsd<'_>, Mp4Error> {
    let p = entry.payload;
    if p.len() < 28 {
        return Err(Mp4Error::UnexpectedEof);
    }
    let entry_version = read_u16_be(p, 8)?;
    let channels_v0 = read_u16_be(p, 16)?;
    let sample_size_v0 = read_u16_be(p, 18)?;
    let sr_v0 = read_u32_be(p, 24)? >> 16;
    let is_iso_v1 = stsd_version == 1 && entry_version == 1;

    // ISO 14496-12:2015 `AudioSampleEntryV1` keeps 28 bytes; QuickTime v1 adds 16 bytes.
    let (children, mut stsd_sr, mut channels, sample_size) = match (stsd_version, entry_version) {
        (_, 0) | (1, 1) => (
            p.get(28..).ok_or(Mp4Error::UnexpectedEof)?,
            sr_v0,
            channels_v0,
            sample_size_v0,
        ),
        (0, 1) => (
            p.get(44..).ok_or(Mp4Error::UnexpectedEof)?,
            sr_v0,
            channels_v0,
            sample_size_v0,
        ),
        (_, 2) => {
            let sz = usize::try_from(read_u32_be(p, 28)?).map_err(|_| Mp4Error::InvalidBox)?;
            if sz < 72 {
                return Err(Mp4Error::InvalidBox);
            }
            let kids = p.get(sz - 8..).ok_or(Mp4Error::UnexpectedEof)?;
            let sr_f = f64::from_bits(read_u64_be(p, 32)?);
            let sr = if sr_f.is_finite() && sr_f >= 1.0 && sr_f <= f64::from(u32::MAX) {
                (sr_f + 0.5) as u32
            } else {
                0
            };
            let ch = u16::try_from(read_u32_be(p, 40)?).map_err(|_| Mp4Error::InvalidBox)?;
            let bits = match u16::try_from(read_u32_be(p, 48)?) {
                Ok(v) if v > 0 => v,
                _ => sample_size_v0,
            };
            (kids, sr, ch, bits)
        }
        _ => return Err(Mp4Error::Unsupported),
    };

    check_container_depth(children, depth)?;
    if is_iso_v1 && let Some(srat_raw) = find_box(children, b"srat")? {
        let rate = read_u32_be(require_full_box_v0_flags0(srat_raw)?, 0)?;
        if rate == 0 {
            return Err(Mp4Error::InvalidBox);
        }
        stsd_sr = rate;
    }

    let codec = match &entry.kind {
        b"mp4a" => {
            let esds = find_codec_box(children, b"esds", depth)?.ok_or(Mp4Error::MissingBox)?;
            parse_esds_codec(esds)?
        }
        b"Opus" => {
            let dops = find_box(children, b"dOps")?.ok_or(Mp4Error::MissingBox)?;
            if dops.len() < 11 {
                return Err(Mp4Error::InvalidBox);
            }
            if dops[0] != 0 {
                return Err(Mp4Error::Unsupported);
            }
            let (ch_count, family) = (dops[1], dops[10]);
            if ch_count == 0
                || (family == 0 && ch_count > 2)
                || (family != 0 && dops.len() < 13 + usize::from(ch_count))
            {
                return Err(Mp4Error::InvalidBox);
            }
            if channels == 0 {
                channels = u16::from(ch_count);
            }
            Mp4Codec::Opus { dops }
        }
        b"fLaC" => {
            let raw = find_box(children, b"dfLa")?.ok_or(Mp4Error::MissingBox)?;
            let dfla = require_full_box_v0_flags0(raw)?;
            // First block must be `STREAMINFO` (type 0, 24-bit length 34; FLAC-in-ISOBMFF §3.3.2).
            if dfla.len() < 38
                || (dfla[0] & 0x7F) != 0
                || u32::from_be_bytes([0, dfla[1], dfla[2], dfla[3]]) != 34
            {
                return Err(Mp4Error::InvalidBox);
            }
            Mp4Codec::Flac { dfla }
        }
        b"alac" => {
            let raw = find_codec_box(children, b"alac", depth)?.ok_or(Mp4Error::MissingBox)?;
            let magic = require_full_box_v0(raw)?;
            if magic.len() < 24 {
                return Err(Mp4Error::InvalidBox);
            }
            Mp4Codec::Alac { magic }
        }
        _ => Mp4Codec::Other(entry.kind),
    };

    let sample_rate = if stsd_sr != 0 || is_iso_v1 {
        stsd_sr
    } else {
        media_timescale
    };
    Ok(ParsedStsd {
        codec,
        sample_rate,
        channels,
        sample_size,
    })
}

fn find_codec_box<'a>(
    data: &'a [u8],
    target: &[u8; 4],
    depth: usize,
) -> Result<Option<&'a [u8]>, Mp4Error> {
    let mut iter = BoxIter::new(data);
    while let Some(item) = iter.next_box()? {
        if &item.kind == target {
            return Ok(Some(item.payload));
        }
        if item.kind == *b"wave" {
            let child_depth = enter_depth(depth)?;
            if let Some(found) = find_codec_box(item.payload, target, child_depth)? {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

/// Extracts the audio codec (AAC `asc` or `Other(*b"mp4a")`) from an `esds` FullBox.
fn parse_esds_codec(payload: &[u8]) -> Result<Mp4Codec<'_>, Mp4Error> {
    let desc = require_full_box_v0(payload)?;
    let mut pos = 0usize;
    while pos < desc.len() {
        let (tag, body, next) = read_descriptor(desc, pos)?;
        pos = next;
        let found = match tag {
            0x03 => parse_es_descriptor(body)?,
            0x04 => parse_decoder_config(body)?,
            _ => None,
        };
        if let Some(codec) = found {
            return Ok(codec);
        }
    }
    Err(Mp4Error::MissingBox)
}

fn parse_es_descriptor(body: &[u8]) -> Result<Option<Mp4Codec<'_>>, Mp4Error> {
    if body.len() < 3 {
        return Err(Mp4Error::UnexpectedEof);
    }
    let flags = body[2];
    let mut pos = 3usize;
    if (flags & 0x80) != 0 {
        pos = checked_advance(pos, 2, body.len())?;
    }
    if (flags & 0x40) != 0 {
        let url_len = usize::from(*body.get(pos).ok_or(Mp4Error::UnexpectedEof)?);
        pos = checked_advance(pos + 1, url_len, body.len())?;
    }
    if (flags & 0x20) != 0 {
        pos = checked_advance(pos, 2, body.len())?;
    }
    while pos < body.len() {
        let (tag, inner, next) = read_descriptor(body, pos)?;
        pos = next;
        if tag == 0x04
            && let Some(codec) = parse_decoder_config(inner)?
        {
            return Ok(Some(codec));
        }
    }
    Ok(None)
}

fn parse_decoder_config(body: &[u8]) -> Result<Option<Mp4Codec<'_>>, Mp4Error> {
    if body.len() < 13 {
        return Err(Mp4Error::UnexpectedEof);
    }
    // `streamType` (upper 6 bits of byte 1) must be `0x05` (AudioStream).
    if (body[1] >> 2) != 0x05 {
        return Err(Mp4Error::InvalidBox);
    }
    // `0x40` is MPEG-4 Audio (AAC); `0x66..=0x68` are MPEG-2 AAC profiles.
    if !matches!(body[0], 0x40 | 0x66 | 0x67 | 0x68) {
        return Ok(Some(Mp4Codec::Other(*b"mp4a")));
    }
    let mut pos = 13usize;
    while pos < body.len() {
        let (tag, inner, next) = read_descriptor(body, pos)?;
        pos = next;
        if tag == 0x05 {
            if inner.is_empty() {
                return Err(Mp4Error::InvalidBox);
            }
            return Ok(Some(Mp4Codec::Aac { asc: inner }));
        }
    }
    Ok(None)
}

/// Reads an ISO 14496-1 expandable-class descriptor with a 1- to 4-byte VLQ size.
fn read_descriptor(data: &[u8], mut pos: usize) -> Result<(u8, &[u8], usize), Mp4Error> {
    let tag = *data.get(pos).ok_or(Mp4Error::UnexpectedEof)?;
    pos += 1;
    let mut len = 0usize;
    let mut done = false;
    for _ in 0..4 {
        let byte = *data.get(pos).ok_or(Mp4Error::UnexpectedEof)?;
        pos += 1;
        len = (len << 7) | usize::from(byte & 0x7F);
        if (byte & 0x80) == 0 {
            done = true;
            break;
        }
    }
    if !done {
        return Err(Mp4Error::InvalidBox);
    }
    let end = checked_advance(pos, len, data.len())?;
    let body = data.get(pos..end).ok_or(Mp4Error::UnexpectedEof)?;
    Ok((tag, body, end))
}

/// Parses a single normal-rate (`media_rate_integer == 1`) non-empty `elst` entry, skipping
/// leading or trailing empty edits (`media_time < 0`, including `-1`).
///
/// Matches `rune-media`'s `parse_sound_trak_elst` semantics: returns `Ok(None)` when the edit
/// list is empty, contains only empty edits, uses a non-unit rate, or holds multiple non-empty
/// edits.
pub(super) fn parse_elst(payload: &[u8]) -> Result<Option<(i64, u64)>, Mp4Error> {
    let (version, body) = read_full_box(payload)?;
    let entry_size = match version {
        0 => 12usize,
        1 => 20usize,
        _ => return Err(Mp4Error::Unsupported),
    };
    let raw_count = read_u32_be(body, 0)?;
    let count = usize::try_from(raw_count).map_err(|_| Mp4Error::LimitExceeded)?;
    if count > MAX_TABLE_ENTRIES {
        return Err(Mp4Error::LimitExceeded);
    }
    let entries = body.get(4..).ok_or(Mp4Error::UnexpectedEof)?;
    let needed = count.checked_mul(entry_size).ok_or(Mp4Error::InvalidBox)?;
    if needed > entries.len() {
        return Err(Mp4Error::UnexpectedEof);
    }

    let mut found: Option<(i64, u64)> = None;
    for chunk in entries.chunks_exact(entry_size).take(count) {
        let (seg_dur, media_time, rate_int) = if version == 0 {
            (
                u64::from(read_u32_be(chunk, 0)?),
                i64::from(read_i32_be(chunk, 4)?),
                read_i16_be(chunk, 8)?,
            )
        } else {
            (
                read_u64_be(chunk, 0)?,
                read_i64_be(chunk, 8)?,
                read_i16_be(chunk, 16)?,
            )
        };
        if media_time < 0 {
            continue;
        }
        if rate_int != 1 || found.is_some() {
            return Ok(None);
        }
        found = Some((media_time, seg_dur));
    }
    Ok(found)
}

/// Searches a `udta` container for `meta/ilst/----` carrying `com.apple.iTunes` `iTunSMPB`.
pub(super) fn find_itunsmpb_in_udta(
    udta: &[u8],
    depth: usize,
) -> Result<Option<ParsedItunSmpb>, Mp4Error> {
    let mut found = None;
    let mut iter = BoxIter::new(udta);
    while let Some(item) = iter.next_box()? {
        if item.kind == *b"meta" {
            let child_depth = enter_depth(depth)?;
            let body = require_full_box_v0(item.payload)?;
            let parsed = find_itunsmpb_in_meta(body, child_depth)?;
            if found.is_none() {
                found = parsed;
            }
        } else if is_plain_container(item.kind) {
            let child_depth = enter_depth(depth)?;
            check_container_depth(item.payload, child_depth)?;
        }
    }
    Ok(found)
}

/// Searches the body of a version-0 `meta` FullBox for `ilst/----` `iTunSMPB` gapless trim data.
pub(super) fn find_itunsmpb_in_meta(
    meta_body: &[u8],
    depth: usize,
) -> Result<Option<ParsedItunSmpb>, Mp4Error> {
    let mut found = None;
    let mut iter = BoxIter::new(meta_body);
    while let Some(item) = iter.next_box()? {
        if item.kind == *b"ilst" {
            let ilst_depth = enter_depth(depth)?;
            let parsed = find_itunsmpb_in_ilst(item.payload, ilst_depth)?;
            if found.is_none() {
                found = parsed;
            }
        } else if is_plain_container(item.kind) {
            let child_depth = enter_depth(depth)?;
            check_container_depth(item.payload, child_depth)?;
        } else if item.kind == *b"meta" {
            let child_depth = enter_depth(depth)?;
            let body = require_full_box_v0(item.payload)?;
            check_container_depth(body, child_depth)?;
        }
    }
    Ok(found)
}

fn find_itunsmpb_in_ilst(ilst: &[u8], depth: usize) -> Result<Option<ParsedItunSmpb>, Mp4Error> {
    let mut found = None;
    let mut iter = BoxIter::new(ilst);
    while let Some(item) = iter.next_box()? {
        if item.kind != *b"----" {
            continue;
        }
        let item_depth = enter_depth(depth)?;
        let parsed = parse_freeform_itunsmpb(item.payload, item_depth)?;
        if found.is_none() {
            found = parsed;
        }
    }
    Ok(found)
}

fn parse_freeform_itunsmpb(atom: &[u8], depth: usize) -> Result<Option<ParsedItunSmpb>, Mp4Error> {
    let mut mean: Option<&[u8]> = None;
    let mut name: Option<&[u8]> = None;
    let mut data: Option<&[u8]> = None;

    let mut iter = BoxIter::new(atom);
    while let Some(child) = iter.next_box()? {
        match &child.kind {
            b"mean" => {
                if mean.is_none()
                    && let Some(bytes) = child.payload.get(4..)
                {
                    mean = Some(bytes);
                }
            }
            b"name" => {
                if name.is_none()
                    && let Some(bytes) = child.payload.get(4..)
                {
                    name = Some(bytes);
                }
            }
            b"data" => {
                if data.is_none()
                    && let Some(bytes) = child.payload.get(8..)
                {
                    data = Some(bytes);
                }
            }
            _ if is_plain_container(child.kind) => {
                let child_depth = enter_depth(depth)?;
                check_container_depth(child.payload, child_depth)?;
            }
            _ => {}
        }
    }

    // When `mean` is present, enforce the `com.apple.iTunes` namespace; when omitted, match
    // `rune-media`'s `find_itunsmpb_in_udta` compatibility.
    if mean.is_some_and(|d| !d.eq_ignore_ascii_case(b"com.apple.iTunes")) {
        return Ok(None);
    }
    let Some(name_bytes) = name else {
        return Ok(None);
    };
    if !name_bytes.eq_ignore_ascii_case(b"iTunSMPB") {
        return Ok(None);
    }
    let Some(text_bytes) = data else {
        return Ok(None);
    };
    let Ok(text) = str::from_utf8(text_bytes) else {
        return Ok(None);
    };
    Ok(parse_itunsmpb_str(text))
}

/// Parses `" 00000000 <delay_hex> <padding_hex> <num_samples_hex> ..."` matching `rune-media`.
fn parse_itunsmpb_str(value: &str) -> Option<ParsedItunSmpb> {
    let mut parts = value.split_whitespace();
    let _reserved = u64::from_str_radix(parts.next()?, 16).ok()?;
    let delay = u64::from_str_radix(parts.next()?, 16).ok()?;
    let padding = u64::from_str_radix(parts.next()?, 16).ok()?;
    let num_samples = u64::from_str_radix(parts.next()?, 16).ok()?;
    if delay == 0 && padding == 0 && num_samples == 0 {
        return None;
    }
    Some((delay, padding, (num_samples > 0).then_some(num_samples)))
}

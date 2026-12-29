//! Matroska/WebM (EBML) and Ogg (Vorbis comment) chapter parsers.

use super::{Budgeted, Chapter, MAX_CHAPTERS, MAX_TABLE_BYTES, ReadAt};
use std::collections::BTreeMap;

/// Maximum size of a Matroska `Chapters` element loaded into memory.
const MAX_CHAPTERS_BOX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of top-level Matroska `Segment` children inspected before `Cluster`.
const MAX_MKV_SEGMENT_ELEMENTS: usize = 64;
/// Maximum number of Ogg pages scanned for comment headers.
const MAX_OGG_PAGES: usize = 64;
/// Maximum size of one reassembled Ogg header packet.
const MAX_OGG_PACKET_BYTES: usize = 256 * 1024;
/// Maximum number of Vorbis comment entries inspected in one header packet.
const MAX_VORBIS_COMMENTS: usize = 16_384;

const EBML_HEADER: u32 = 0x1A45_DFA3;
const MKV_SEGMENT: u32 = 0x1853_8067;
const MKV_SEEK_HEAD: u32 = 0x114D_9B74;
const MKV_SEEK: u32 = 0x4DBB;
const MKV_SEEK_ID: u32 = 0x53AB;
const MKV_SEEK_POSITION: u32 = 0x53AC;
const MKV_CHAPTERS: u32 = 0x1043_A770;
const MKV_CLUSTER: u32 = 0x1F43_B675;
const MKV_EDITION_ENTRY: u32 = 0x45B9;
const MKV_EDITION_HIDDEN: u32 = 0x45BD;
const MKV_EDITION_DEFAULT: u32 = 0x45DB;
const MKV_CHAPTER_ATOM: u32 = 0xB6;
const MKV_CHAPTER_START: u32 = 0x91;
const MKV_CHAPTER_END: u32 = 0x92;
const MKV_CHAPTER_HIDDEN: u32 = 0x98;
const MKV_CHAPTER_ENABLED: u32 = 0x4598;
const MKV_CHAPTER_DISPLAY: u32 = 0x80;
const MKV_CHAP_STRING: u32 = 0x85;

fn decode_ebml_id(bytes: &[u8]) -> Option<(u32, usize)> {
    let b0 = *bytes.first()?;
    let width = b0.leading_zeros() as usize + 1;
    if !(1..=4).contains(&width) || bytes.len() < width {
        return None;
    }
    let mut id = 0u32;
    for &b in &bytes[..width] {
        id = (id << 8) | u32::from(b);
    }
    Some((id, width))
}

fn decode_ebml_size(bytes: &[u8]) -> Option<(Option<u64>, usize)> {
    let b0 = *bytes.first()?;
    let width = b0.leading_zeros() as usize + 1;
    if !(1..=8).contains(&width) || bytes.len() < width {
        return None;
    }
    let mask = (1u8 << (8 - width)) - 1;
    let mut val = u64::from(b0 & mask);
    for &b in &bytes[1..width] {
        val = (val << 8) | u64::from(b);
    }
    let unknown = (1u64 << (7 * width)) - 1;
    Some(((val != unknown).then_some(val), width))
}

fn read_ebml_header<R: ReadAt>(
    r: &mut Budgeted<R>,
    offset: u64,
    limit: u64,
) -> Option<(u32, u64, Option<u64>)> {
    let avail = limit.checked_sub(offset)?;
    let take = avail.min(12) as usize;
    if take < 2 {
        return None;
    }
    let mut buf = [0u8; 12];
    if !r.read_exact(offset, &mut buf[..take]) {
        return None;
    }
    let (id, id_len) = decode_ebml_id(&buf[..take])?;
    let (size, sz_len) = decode_ebml_size(&buf[id_len..take])?;
    let data_start = offset.checked_add((id_len + sz_len) as u64)?;
    (data_start <= limit).then_some((id, data_start, size))
}

fn ebml_uint(bytes: &[u8]) -> Option<u64> {
    if bytes.len() > 8 {
        return None;
    }
    Some(bytes.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b)))
}

fn next_ebml_slice<'a>(buf: &'a [u8], pos: &mut usize) -> Option<(u32, &'a [u8])> {
    let rest = buf.get(*pos..)?;
    let (id, id_len) = decode_ebml_id(rest)?;
    let (size, sz_len) = decode_ebml_size(rest.get(id_len..)?)?;
    let start = (*pos).checked_add(id_len + sz_len)?;
    let end = match size {
        Some(s) => start.checked_add(usize::try_from(s).ok()?)?,
        None => buf.len(),
    };
    let payload = buf.get(start..end)?;
    *pos = end;
    Some((id, payload))
}

pub(super) fn parse_matroska<R: ReadAt>(r: &mut Budgeted<R>) -> Vec<Chapter> {
    let limit = r.len;
    let Some((EBML_HEADER, hdr_data, Some(hdr_size))) = read_ebml_header(r, 0, limit) else {
        return Vec::new();
    };
    let Some(seg_off) = hdr_data.checked_add(hdr_size) else { return Vec::new() };
    let Some((MKV_SEGMENT, seg_start, seg_size)) = read_ebml_header(r, seg_off, limit) else {
        return Vec::new();
    };
    let seg_end = seg_size.map_or(limit, |s| seg_start.saturating_add(s).min(limit));

    let mut cur = seg_start;
    let mut seek_chapters_off = None;
    for _ in 0..MAX_MKV_SEGMENT_ELEMENTS {
        let Some((id, data, size)) = read_ebml_header(r, cur, seg_end) else { break };
        if id == MKV_CLUSTER {
            break;
        }
        let Some(sz) = size else { break };
        let Some(end) = data.checked_add(sz).filter(|&e| e <= seg_end) else { break };
        if id == MKV_CHAPTERS {
            return r
                .read_vec(data, sz, MAX_CHAPTERS_BOX_BYTES)
                .map_or_else(Vec::new, |buf| parse_mkv_chapters(&buf));
        }
        if id == MKV_SEEK_HEAD
            && seek_chapters_off.is_none()
            && let Some(buf) = r.read_vec(data, sz, MAX_TABLE_BYTES)
        {
            seek_chapters_off = find_mkv_seek_chapters(&buf).and_then(|rel| seg_start.checked_add(rel));
        }
        cur = end;
    }

    if let Some(off) = seek_chapters_off.filter(|&o| o < seg_end)
        && let Some((MKV_CHAPTERS, data, Some(sz))) = read_ebml_header(r, off, seg_end)
        && data.checked_add(sz).is_some_and(|e| e <= seg_end)
        && let Some(buf) = r.read_vec(data, sz, MAX_CHAPTERS_BOX_BYTES)
    {
        return parse_mkv_chapters(&buf);
    }
    Vec::new()
}

fn find_mkv_seek_chapters(buf: &[u8]) -> Option<u64> {
    let mut pos = 0;
    while let Some((id, payload)) = next_ebml_slice(buf, &mut pos) {
        if id != MKV_SEEK {
            continue;
        }
        let (mut spos, mut is_chapters, mut seek_pos) = (0, false, None);
        while let Some((sid, sp)) = next_ebml_slice(payload, &mut spos) {
            match sid {
                MKV_SEEK_ID => is_chapters = sp == [0x10, 0x43, 0xA7, 0x70],
                MKV_SEEK_POSITION => seek_pos = ebml_uint(sp),
                _ => {}
            }
        }
        if is_chapters && let Some(rel) = seek_pos {
            return Some(rel);
        }
    }
    None
}

fn parse_mkv_chapters(buf: &[u8]) -> Vec<Chapter> {
    let mut pos = 0;
    let mut first_visible: Option<Vec<Chapter>> = None;
    while let Some((id, payload)) = next_ebml_slice(buf, &mut pos) {
        if id != MKV_EDITION_ENTRY {
            continue;
        }
        let (mut epos, mut hidden, mut is_default) = (0, false, false);
        let mut atoms = Vec::new();
        while let Some((eid, ep)) = next_ebml_slice(payload, &mut epos) {
            match eid {
                MKV_EDITION_HIDDEN => hidden = ebml_uint(ep).is_some_and(|v| v != 0),
                MKV_EDITION_DEFAULT => is_default = ebml_uint(ep).is_some_and(|v| v != 0),
                MKV_CHAPTER_ATOM if atoms.len() < MAX_CHAPTERS => {
                    if let Some(ch) = parse_mkv_atom(ep) {
                        atoms.push(ch);
                    }
                }
                _ => {}
            }
        }
        if hidden {
            continue;
        }
        if is_default {
            return atoms;
        }
        if first_visible.is_none() && !atoms.is_empty() {
            first_visible = Some(atoms);
        }
    }
    first_visible.unwrap_or_default()
}

fn parse_mkv_atom(buf: &[u8]) -> Option<Chapter> {
    let (mut pos, mut start_ns, mut end_ns) = (0, None, None);
    let (mut hidden, mut enabled, mut title) = (false, true, None);
    while let Some((id, payload)) = next_ebml_slice(buf, &mut pos) {
        match id {
            MKV_CHAPTER_START => start_ns = ebml_uint(payload),
            MKV_CHAPTER_END => end_ns = ebml_uint(payload),
            MKV_CHAPTER_HIDDEN => hidden = ebml_uint(payload).is_some_and(|v| v != 0),
            MKV_CHAPTER_ENABLED => enabled = ebml_uint(payload).is_none_or(|v| v != 0),
            MKV_CHAPTER_DISPLAY if title.is_none() => {
                let mut dpos = 0;
                while let Some((did, dp)) = next_ebml_slice(payload, &mut dpos) {
                    if did == MKV_CHAP_STRING && !dp.is_empty() {
                        title = Some(String::from_utf8_lossy(dp).into_owned());
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    if hidden || !enabled {
        return None;
    }
    let start = start_ns? as f64 / 1_000_000_000.0;
    let end = end_ns.map(|ns| ns as f64 / 1_000_000_000.0);
    Some(Chapter { start, end, title: title.unwrap_or_default() })
}

#[derive(Default)]
struct OggStream {
    buf: Vec<u8>,
    packets: u8,
    overflow: bool,
    is_flac: bool,
}

pub(super) fn parse_ogg<R: ReadAt>(r: &mut Budgeted<R>) -> Vec<Chapter> {
    let mut streams: BTreeMap<u32, OggStream> = BTreeMap::new();
    let mut pos = 0u64;
    for _ in 0..MAX_OGG_PAGES {
        let mut hdr = [0u8; 27];
        if !r.read_exact(pos, &mut hdr) || &hdr[..4] != b"OggS" || hdr[4] != 0 {
            break;
        }
        let serial = u32::from_le_bytes([hdr[14], hdr[15], hdr[16], hdr[17]]);
        let seg_count = usize::from(hdr[26]);
        let mut lacing = [0u8; 255];
        if !r.read_exact(pos + 27, &mut lacing[..seg_count]) {
            break;
        }
        let body_len: usize = lacing[..seg_count].iter().map(|&b| usize::from(b)).sum();
        let body_off = pos + 27 + seg_count as u64;
        let Some(next_pos) = body_off.checked_add(body_len as u64) else { break };
        pos = next_pos;

        if !streams.contains_key(&serial) && streams.len() >= 8 {
            continue;
        }
        let state = streams.entry(serial).or_default();
        if state.packets >= 4 {
            continue;
        }
        let Some(body) = r.read_vec(body_off, body_len as u64, MAX_OGG_PACKET_BYTES) else { break };
        let mut cursor = 0usize;
        for &seg in &lacing[..seg_count] {
            let n = usize::from(seg);
            if !state.overflow {
                if state.buf.len() + n <= MAX_OGG_PACKET_BYTES {
                    state.buf.extend_from_slice(&body[cursor..cursor + n]);
                } else {
                    state.buf.clear();
                    state.overflow = true;
                }
            }
            cursor += n;
            if seg < 255 {
                if !state.overflow && state.packets < 4 {
                    if state.packets == 0 && state.buf.starts_with(b"\x7fFLAC") {
                        state.is_flac = true;
                    } else if let Some(comments) = ogg_comment_payload(&state.buf, state.is_flac) {
                        let found = parse_vorbis_chapters(comments);
                        if !found.is_empty() {
                            return found;
                        }
                    }
                }
                state.buf.clear();
                state.overflow = false;
                state.packets = state.packets.saturating_add(1);
            }
        }
    }
    Vec::new()
}

fn ogg_comment_payload(pkt: &[u8], is_flac: bool) -> Option<&[u8]> {
    if let Some(rest) = pkt.strip_prefix(b"\x03vorbis") {
        return Some(rest);
    }
    if let Some(rest) = pkt.strip_prefix(b"OpusTags") {
        return Some(rest);
    }
    if let Some(rest) = pkt.strip_prefix(b"\x81theora") {
        return Some(rest);
    }
    if is_flac && pkt.len() >= 4 && (pkt[0] & 0x7F) == 4 {
        let len = (usize::from(pkt[1]) << 16) | (usize::from(pkt[2]) << 8) | usize::from(pkt[3]);
        return pkt.get(4..4 + len);
    }
    None
}

fn parse_vorbis_chapters(data: &[u8]) -> Vec<Chapter> {
    let Some(vendor_len) = le_u32(data, 0).map(|v| v as usize) else { return Vec::new() };
    let Some(count_off) = 4usize.checked_add(vendor_len) else { return Vec::new() };
    let Some(count) = le_u32(data, count_off).map(|v| v as usize) else { return Vec::new() };
    let mut pos = count_off + 4;
    let mut map: BTreeMap<u32, (Option<f64>, Option<String>)> = BTreeMap::new();
    for _ in 0..count.min(MAX_VORBIS_COMMENTS) {
        let Some(len) = le_u32(data, pos).map(|v| v as usize) else { break };
        let start = pos + 4;
        let Some(end) = start.checked_add(len) else { break };
        let Some(raw) = data.get(start..end) else { break };
        pos = end;
        let Ok(entry) = std::str::from_utf8(raw) else { continue };
        let Some((key, val)) = entry.split_once('=') else { continue };
        if key.len() <= 7 || !key.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("CHAPTER")) {
            continue;
        }
        let suffix = &key[7..];
        let digits_len = suffix.bytes().take_while(u8::is_ascii_digit).count();
        if !(1..=6).contains(&digits_len) {
            continue;
        }
        let Ok(idx) = suffix[..digits_len].parse::<u32>() else { continue };
        let tail = &suffix[digits_len..];
        if map.len() >= MAX_CHAPTERS && !map.contains_key(&idx) {
            continue;
        }
        if tail.is_empty() {
            if let Some(secs) = parse_ogg_timestamp(val.trim()) {
                map.entry(idx).or_default().0 = Some(secs);
            }
        } else if tail.eq_ignore_ascii_case("NAME") {
            map.entry(idx).or_default().1 = Some(val.to_owned());
        }
    }
    map.into_values()
        .filter_map(|(start, title)| {
            Some(Chapter { start: start?, end: None, title: title.unwrap_or_default() })
        })
        .collect()
}

fn parse_ogg_timestamp(s: &str) -> Option<f64> {
    let mut parts = s.split(':');
    let h: u64 = parts.next()?.parse().ok()?;
    let m: u64 = parts.next()?.parse().ok()?;
    let sec_str = parts.next()?;
    if parts.next().is_some() || m >= 60 {
        return None;
    }
    let (whole_str, frac_str) = sec_str.split_once('.').unwrap_or((sec_str, ""));
    if whole_str.is_empty() || !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sec: u64 = whole_str.parse().ok()?;
    if sec >= 60 || !frac_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let frac = if frac_str.is_empty() {
        0.0
    } else {
        let trimmed = &frac_str[..frac_str.len().min(9)];
        let num: u64 = trimmed.parse().ok()?;
        num as f64 / 10f64.powi(trimmed.len() as i32)
    };
    let total = (h as f64) * 3600.0 + (m as f64) * 60.0 + (sec as f64) + frac;
    total.is_finite().then_some(total)
}

fn le_u32(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

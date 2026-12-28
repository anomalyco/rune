//! Safe `.rs` `core::panic::Location` and source-path scrubbing plus zero-run compaction for
//! `rune strip-panics`.

use rune_core::fx::FxHashSet;

use crate::split::patch::{write_sleb128_i64, write_uleb128_u32};

const MIN_ZERO_SPLIT_RUN: usize = 16;
const MAX_COMPACTED_DATA_SEGMENTS: usize = 50_000;
const MAX_SOURCE_PATH_LEN: usize = 256;

const SOURCE_PATH_ROOT_PREFIXES: &[&[u8]] = &[
    b"/rustc/",
    b"/cargo/",
    b"/rune/",
    b"/home/",
    b"crates/",
    b"examples/",
    b"tools/",
    b"library/",
];

#[derive(Clone)]
pub(super) struct DataSeg {
    pub(super) kind: SegKind,
    pub(super) data: Vec<u8>,
}

#[derive(Clone)]
pub(super) enum SegKind {
    Passive,
    Active {
        memory_index: u32,
        offset_expr_raw: Vec<u8>,
        offset_i32: Option<u32>,
    },
}

fn is_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'\\' | b'+')
}

fn is_file_stem_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn is_valid_rs_path(slice: &[u8]) -> bool {
    if slice.len() < 5 || slice.len() > MAX_SOURCE_PATH_LEN || !slice.ends_with(b".rs") {
        return false;
    }
    if slice.starts_with(b"//") || !is_file_stem_byte(slice[slice.len() - 4]) {
        return false;
    }
    let mut has_sep = false;
    for &b in slice {
        if !is_path_byte(b) {
            return false;
        }
        if b == b'/' || b == b'\\' {
            has_sep = true;
        }
    }
    has_sep
}

fn resolve_mem0_span(
    mem0: &[(u32, u32, usize)],
    ptr: u32,
    len: u32,
) -> Option<(usize, usize, usize)> {
    let end = ptr.checked_add(len)?;
    let idx = mem0.partition_point(|&(base, _, _)| base <= ptr).checked_sub(1)?;
    let (base, seg_end, seg_idx) = mem0[idx];
    (end <= seg_end).then_some((seg_idx, (ptr - base) as usize, (end - base) as usize))
}

fn read_u32_le(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

/// Zeroes embedded `.rs` `core::panic::Location` paths (plus `len`/`line`/`col` fields) and
/// remaining root-anchored `.rs` source paths in place without shifting any linear-memory offset.
///
/// Returns `(locations_scrubbed, paths_scrubbed, bytes_zeroed)`.
pub(super) fn scrub_data_segments(segs: &mut [DataSeg]) -> (u32, u32, usize) {
    let mut mem0: Vec<(u32, u32, usize)> = segs
        .iter()
        .enumerate()
        .filter_map(|(i, seg)| match seg.kind {
            SegKind::Active { memory_index: 0, offset_i32: Some(base), .. } => {
                let end = base.checked_add(u32::try_from(seg.data.len()).ok()?)?;
                Some((base, end, i))
            }
            _ => None,
        })
        .collect();
    mem0.sort_unstable_by_key(|&(base, _, _)| base);

    // Pass A: 4-byte-aligned `core::panic::Location` `(ptr, len, line, col)` structs and
    // `(ptr, len)` `&'static str` descriptors pointing to `.rs` paths in memory 0.
    let mut path_spans: FxHashSet<(usize, usize, usize)> = FxHashSet::default();
    let mut loc_zero_spans: Vec<(usize, usize)> = Vec::new();
    for &(base, _, seg_idx) in &mem0 {
        let data = &segs[seg_idx].data;
        let mut off = (4 - (base as usize & 3)) & 3;
        while off + 8 <= data.len() {
            let ptr = read_u32_le(data, off);
            let len = read_u32_le(data, off + 4);
            if (5..=MAX_SOURCE_PATH_LEN as u32).contains(&len)
                && let Some((t_seg, s, e)) = resolve_mem0_span(&mem0, ptr, len)
                && is_valid_rs_path(&segs[t_seg].data[s..e])
            {
                if off + 16 <= data.len() {
                    let line = read_u32_le(data, off + 8);
                    let col = read_u32_le(data, off + 12);
                    if (1..1_000_000).contains(&line) && (1..100_000).contains(&col) {
                        path_spans.insert((t_seg, s, e));
                        loc_zero_spans.push((seg_idx, off + 4));
                        off += 16;
                        continue;
                    }
                }
                if starts_with_known_root(&segs[t_seg].data[s..e]) {
                    path_spans.insert((t_seg, s, e));
                }
            }
            off += 4;
        }
    }

    let mut paths_scrubbed = 0u32;
    let mut zeroed = 0usize;
    for &(seg_idx, s, e) in &path_spans {
        let mut touched = false;
        for b in &mut segs[seg_idx].data[s..e] {
            if *b != 0 {
                *b = 0;
                zeroed += 1;
                touched = true;
            }
        }
        if touched {
            paths_scrubbed += 1;
        }
    }
    let locations_scrubbed = loc_zero_spans.len() as u32;
    for (seg_idx, off) in loc_zero_spans {
        // Zero (len, line, col) while keeping `ptr` non-null so `Location::file()` reads as `""`.
        for b in &mut segs[seg_idx].data[off..off + 12] {
            if *b != 0 {
                *b = 0;
                zeroed += 1;
            }
        }
    }

    // Pass B: remaining packed `.rs` source paths anchored at a known root prefix, leaving any
    // adjacent packed non-path literal and `scheme://...` URLs untouched.
    for seg in segs.iter_mut() {
        let chunk = &mut seg.data;
        let mut prev_end = 0usize;
        let mut pos = 0usize;
        while pos + 3 <= chunk.len() {
            let Some(rel) = chunk[pos..].windows(3).position(|w| w == b".rs") else {
                break;
            };
            let i = pos + rel;
            if i <= prev_end || !is_file_stem_byte(chunk[i - 1]) {
                pos = i + 1;
                continue;
            }
            let mut start = i;
            let mut has_sep = false;
            while start > prev_end
                && (i - start) < MAX_SOURCE_PATH_LEN
                && is_path_byte(chunk[start - 1])
            {
                start -= 1;
                if chunk[start] == b'/' || chunk[start] == b'\\' {
                    has_sep = true;
                }
            }
            let end = i + 3;
            if !has_sep {
                pos = i + 1;
                continue;
            }
            if start > 0 && chunk[start - 1] == b':' && chunk[start..end].starts_with(b"//") {
                pos = end;
                continue;
            }
            if let Some(trim) = find_root_prefix_offset(&chunk[start..end]) {
                for b in &mut chunk[start + trim..end] {
                    if *b != 0 {
                        *b = 0;
                        zeroed += 1;
                    }
                }
                paths_scrubbed += 1;
                prev_end = end;
            }
            pos = end;
        }
    }

    (locations_scrubbed, paths_scrubbed, zeroed)
}

fn starts_with_known_root(slice: &[u8]) -> bool {
    SOURCE_PATH_ROOT_PREFIXES.iter().any(|p| slice.starts_with(p))
}

fn find_root_prefix_offset(cand: &[u8]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for prefix in SOURCE_PATH_ROOT_PREFIXES {
        if let Some(idx) = cand.windows(prefix.len()).position(|w| {
            w.iter().zip(*prefix).all(|(&a, &b)| (if a == b'\\' { b'/' } else { a }) == b)
        }) && best.is_none_or(|cur| idx < cur)
        {
            best = Some(idx);
        }
    }
    best
}

pub(super) fn active_segments_disjoint(segs: &[DataSeg]) -> bool {
    let mut ranges: Vec<(u32, u32, u32)> = Vec::new();
    for seg in segs {
        if let SegKind::Active { memory_index, offset_i32, .. } = seg.kind {
            let Some(base) = offset_i32 else {
                return false;
            };
            let Ok(len) = u32::try_from(seg.data.len()) else {
                return false;
            };
            let Some(end) = base.checked_add(len) else {
                return false;
            };
            ranges.push((memory_index, base, end));
        }
    }
    ranges.sort_unstable();
    ranges.windows(2).all(|w| w[0].0 != w[1].0 || w[0].2 <= w[1].1)
}

/// Trims leading/trailing zeros and splits around interior zero runs of at least
/// [`MIN_ZERO_SPLIT_RUN`] bytes on active `i32.const` segments (defined memories are
/// zero-initialized on instantiation). Falls back to `segs` if the segment count would exceed
/// [`MAX_COMPACTED_DATA_SEGMENTS`].
pub(super) fn compact_zero_runs(segs: &[DataSeg]) -> Vec<DataSeg> {
    let mut out = Vec::with_capacity(segs.len());
    for seg in segs {
        let SegKind::Active { memory_index, offset_i32: Some(base), .. } = seg.kind else {
            out.push(seg.clone());
            continue;
        };
        let data = &seg.data;
        let mut i = 0usize;
        while i < data.len() {
            while i < data.len() && data[i] == 0 {
                i += 1;
            }
            if i >= data.len() {
                break;
            }
            let start = i;
            let mut end = i;
            while i < data.len() {
                if data[i] != 0 {
                    i += 1;
                    end = i;
                } else {
                    let z_start = i;
                    while i < data.len() && data[i] == 0 {
                        i += 1;
                    }
                    if i - z_start >= MIN_ZERO_SPLIT_RUN || i == data.len() {
                        break;
                    }
                }
            }
            let seg_off = base + start as u32;
            let mut expr = Vec::with_capacity(7);
            expr.push(0x41); // i32.const
            write_sleb128_i64(i64::from(seg_off as i32), &mut expr);
            expr.push(0x0B); // end
            out.push(DataSeg {
                kind: SegKind::Active {
                    memory_index,
                    offset_expr_raw: expr,
                    offset_i32: Some(seg_off),
                },
                data: data[start..end].to_vec(),
            });
            if out.len() > MAX_COMPACTED_DATA_SEGMENTS {
                return segs.to_vec();
            }
        }
    }
    out
}

pub(super) fn encode_data_section(segs: &[DataSeg]) -> Vec<u8> {
    let mut out = Vec::new();
    write_uleb128_u32(segs.len() as u32, &mut out);
    for seg in segs {
        match &seg.kind {
            SegKind::Passive => out.push(0x01),
            SegKind::Active { memory_index: 0, offset_expr_raw, .. } => {
                out.push(0x00);
                out.extend_from_slice(offset_expr_raw);
            }
            SegKind::Active { memory_index, offset_expr_raw, .. } => {
                out.push(0x02);
                write_uleb128_u32(*memory_index, &mut out);
                out.extend_from_slice(offset_expr_raw);
            }
        }
        write_uleb128_u32(seg.data.len() as u32, &mut out);
        out.extend_from_slice(&seg.data);
    }
    out
}

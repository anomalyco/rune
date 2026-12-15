//! Compact visual-row storage, two-tier document fingerprinting, and streaming SWAR line scanning.

use std::ops::Range;
use std::rc::Rc;

use super::WRAP_ROWS_BUDGET;

const K1: u64 = 0x9E37_79B9_7F4A_7C15;
const K2: u64 = 0xBF58_476D_1CE4_E5B9;
const K3: u64 = 0x94D0_49BB_1331_11EB;
const BLOCK_HASH_SEED: u64 = 0x517C_C1B7_2722_0A95;

pub(super) const OVERFLOW_SENTINEL: u8 = u8::MAX;
const PER_LINE_BUDGET_LIMIT: usize = WRAP_ROWS_BUDGET / 2;
const INITIAL_BLOCK_LINES: u32 = 32;
const LEAF_BLOCK_LINES: usize = INITIAL_BLOCK_LINES as usize;
pub(super) const MAX_BLOCKS_BEFORE_DOUBLE: usize = 8192;

const LO_BYTES: u64 = 0x0101_0101_0101_0101;
const HI_BYTES: u64 = 0x8080_8080_8080_8080;
const NL_MASK: u64 = 0x0A0A_0A0A_0A0A_0A0A;

/// Compact per-logical-line visual row counts.
///
/// - `UniformOne`: 0 heap bytes whenever every logical line occupies 1 visual row.
/// - `Sparse`: sorted `(line_idx, rows)` pairs when `0 < wrapped_count` and
///   `wrapped_count * 8 < line_count`.
/// - `Packed`: 1 byte/line (`1..=254` inline, `255` sentinel binary-searched in `overflow`) when
///   `wrapped_count * 8 >= line_count`.
#[derive(Clone)]
pub(super) enum VisualRowCounts {
    UniformOne { line_count: usize },
    Sparse { line_count: usize, non_one: Rc<[(u32, u32)]>, total_rows: usize },
    Packed { packed: Rc<[u8]>, overflow: Rc<[(u32, u32)]>, total_rows: usize },
}

impl VisualRowCounts {
    #[inline]
    pub(super) fn uniform_one(line_count: usize) -> Self { Self::UniformOne { line_count } }

    pub(super) fn from_rows_fn(line_count: usize, mut get: impl FnMut(usize) -> u32) -> Self {
        let mut total_rows = line_count;
        let mut non_one: Vec<(u32, u32)> = Vec::new();
        let mut packed: Vec<u8> = Vec::new();
        let mut overflow: Vec<(u32, u32)> = Vec::new();

        for idx in 0..line_count {
            let r = get(idx).max(1);
            if r <= 1 {
                continue;
            }
            total_rows = total_rows.saturating_add((r - 1) as usize);
            if packed.is_empty() {
                if non_one.len().saturating_add(1).saturating_mul(8) < line_count
                    && let Ok(i32_u) = u32::try_from(idx)
                {
                    non_one.push((i32_u, r));
                    continue;
                }
                packed.resize(line_count, 1u8);
                for (pi, pr) in non_one.drain(..) {
                    if pr < u32::from(OVERFLOW_SENTINEL) {
                        packed[pi as usize] = pr as u8;
                    } else {
                        packed[pi as usize] = OVERFLOW_SENTINEL;
                        overflow.push((pi, pr));
                    }
                }
            }
            if r < u32::from(OVERFLOW_SENTINEL) {
                packed[idx] = r as u8;
            } else {
                packed[idx] = OVERFLOW_SENTINEL;
                if let Ok(i32_u) = u32::try_from(idx) {
                    overflow.push((i32_u, r));
                }
            }
        }

        if !packed.is_empty() {
            Self::Packed { packed: packed.into(), overflow: overflow.into(), total_rows }
        } else if non_one.is_empty() {
            Self::UniformOne { line_count }
        } else {
            Self::Sparse { line_count, non_one: non_one.into(), total_rows }
        }
    }

    #[inline]
    pub(super) fn is_uniform_one(&self) -> bool { matches!(self, Self::UniformOne { .. }) }

    #[inline]
    pub(super) fn line_count(&self) -> usize {
        match self {
            Self::UniformOne { line_count } | Self::Sparse { line_count, .. } => *line_count,
            Self::Packed { packed, .. } => packed.len(),
        }
    }

    #[inline]
    pub(super) fn total_rows(&self) -> usize {
        match self {
            Self::UniformOne { line_count } => *line_count,
            Self::Sparse { total_rows, .. } | Self::Packed { total_rows, .. } => *total_rows,
        }
    }

    #[inline]
    pub(super) fn get(&self, idx: usize) -> u32 {
        match self {
            Self::UniformOne { .. } => 1,
            Self::Sparse { non_one, .. } => u32::try_from(idx)
                .ok()
                .and_then(|k| non_one.binary_search_by_key(&k, |&(i, _)| i).ok().map(|p| non_one[p].1))
                .unwrap_or(1),
            Self::Packed { packed, overflow, .. } => match packed[idx] {
                OVERFLOW_SENTINEL => u32::try_from(idx)
                    .ok()
                    .and_then(|k| overflow.binary_search_by_key(&k, |&(i, _)| i).ok().map(|p| overflow[p].1))
                    .unwrap_or(u32::from(OVERFLOW_SENTINEL)),
                v => u32::from(v.max(1)),
            },
        }
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        match self {
            Self::UniformOne { .. } => 0,
            Self::Sparse { non_one, .. } => non_one.len().saturating_mul(size_of::<(u32, u32)>()),
            Self::Packed { packed, overflow, .. } => {
                packed.len().saturating_add(overflow.len().saturating_mul(size_of::<(u32, u32)>()))
            }
        }
    }

    pub(super) fn same_counts(&self, other: &Self) -> bool {
        if self.line_count() != other.line_count() || self.total_rows() != other.total_rows() {
            return false;
        }
        match (self, other) {
            (Self::UniformOne { .. }, Self::UniformOne { .. }) => true,
            (Self::Sparse { non_one: a, .. }, Self::Sparse { non_one: b, .. }) => Rc::ptr_eq(a, b) || a == b,
            (Self::Packed { packed: pa, overflow: oa, .. }, Self::Packed { packed: pb, overflow: ob, .. }) => {
                (Rc::ptr_eq(pa, pb) || pa == pb) && (Rc::ptr_eq(oa, ob) || oa == ob)
            }
            _ => (0..self.line_count()).all(|i| self.get(i) == other.get(i)),
        }
    }

    /// Splices `mid_rows` between `self[..prefix]` and `self[old_len - suffix..]`.
    pub(super) fn splice_range(
        &self,
        prefix: usize,
        suffix: usize,
        new_line_count: usize,
        mid_rows: &[u32],
    ) -> Self {
        let old_len = self.line_count();
        let old_tail_start = old_len.saturating_sub(suffix);
        let new_tail_start = new_line_count.saturating_sub(suffix);
        if self.is_uniform_one() && mid_rows.iter().all(|&r| r <= 1) {
            return Self::UniformOne { line_count: new_line_count };
        }
        if let Self::UniformOne { .. } | Self::Sparse { .. } = self {
            let old_non_one: &[(u32, u32)] = match self {
                Self::Sparse { non_one, .. } => non_one,
                _ => &[],
            };
            let mut non_one = Vec::new();
            let mut total_rows = new_line_count;
            for &(oi, r) in old_non_one {
                if (oi as usize) < prefix {
                    non_one.push((oi, r));
                    total_rows = total_rows.saturating_add((r - 1) as usize);
                } else {
                    break;
                }
            }
            for (off, &raw_r) in mid_rows.iter().enumerate() {
                let r = raw_r.max(1);
                if r > 1
                    && let Ok(idx_u32) = u32::try_from(prefix + off)
                {
                    non_one.push((idx_u32, r));
                    total_rows = total_rows.saturating_add((r - 1) as usize);
                }
            }
            let tail_pos = old_non_one.partition_point(|&(oi, _)| (oi as usize) < old_tail_start);
            for &(oi, r) in &old_non_one[tail_pos..] {
                if let Ok(idx_u32) = u32::try_from(new_tail_start + (oi as usize - old_tail_start)) {
                    non_one.push((idx_u32, r));
                    total_rows = total_rows.saturating_add((r - 1) as usize);
                }
            }
            return Self::from_sparse_entries(new_line_count, non_one, total_rows);
        }

        Self::from_rows_fn(new_line_count, |idx| {
            if idx < prefix {
                self.get(idx)
            } else if idx < new_tail_start {
                mid_rows.get(idx - prefix).copied().unwrap_or(1)
            } else {
                self.get(old_tail_start + (idx - new_tail_start))
            }
        })
    }

    /// Patches sorted, non-overlapping same-length dirty spans `(lo, rows)`.
    pub(super) fn patch_spans(&self, spans: &[(usize, &[u32])]) -> Self {
        let line_count = self.line_count();
        if spans.is_empty() {
            return self.clone();
        }
        if self.is_uniform_one() && spans.iter().all(|(_, rs)| rs.iter().all(|&r| r <= 1)) {
            return self.clone();
        }
        if let Self::UniformOne { .. } | Self::Sparse { .. } = self {
            let old_non_one: &[(u32, u32)] = match self {
                Self::Sparse { non_one, .. } => non_one,
                _ => &[],
            };
            let mut non_one = Vec::with_capacity(old_non_one.len());
            let mut total_rows = line_count;
            let mut ov_pos = 0usize;
            for &(lo, rs) in spans {
                let hi = lo + rs.len();
                while ov_pos < old_non_one.len() && (old_non_one[ov_pos].0 as usize) < lo {
                    let entry = old_non_one[ov_pos];
                    non_one.push(entry);
                    total_rows = total_rows.saturating_add((entry.1 - 1) as usize);
                    ov_pos += 1;
                }
                while ov_pos < old_non_one.len() && (old_non_one[ov_pos].0 as usize) < hi {
                    ov_pos += 1;
                }
                for (off, &raw_r) in rs.iter().enumerate() {
                    let r = raw_r.max(1);
                    if r > 1
                        && let Ok(idx_u32) = u32::try_from(lo + off)
                    {
                        non_one.push((idx_u32, r));
                        total_rows = total_rows.saturating_add((r - 1) as usize);
                    }
                }
            }
            for &entry in &old_non_one[ov_pos..] {
                non_one.push(entry);
                total_rows = total_rows.saturating_add((entry.1 - 1) as usize);
            }
            return Self::from_sparse_entries(line_count, non_one, total_rows);
        }

        let mut span_idx = 0usize;
        Self::from_rows_fn(line_count, |idx| {
            while span_idx < spans.len() && idx >= spans[span_idx].0 + spans[span_idx].1.len() {
                span_idx += 1;
            }
            if let Some(&(lo, rs)) = spans.get(span_idx)
                && idx >= lo
            {
                rs[idx - lo]
            } else {
                self.get(idx)
            }
        })
    }

    fn from_sparse_entries(line_count: usize, non_one: Vec<(u32, u32)>, total_rows: usize) -> Self {
        if non_one.is_empty() {
            Self::UniformOne { line_count }
        } else if non_one.len().saturating_mul(8) < line_count {
            Self::Sparse { line_count, non_one: non_one.into(), total_rows }
        } else {
            let mut packed = vec![1u8; line_count];
            let mut overflow = Vec::new();
            for (idx, r) in non_one {
                if r < u32::from(OVERFLOW_SENTINEL) {
                    packed[idx as usize] = r as u8;
                } else {
                    packed[idx as usize] = OVERFLOW_SENTINEL;
                    overflow.push((idx, r));
                }
            }
            Self::Packed { packed: packed.into(), overflow: overflow.into(), total_rows }
        }
    }
}

/// Two-tier document fingerprints for incremental gutter wrap diffing.
///
/// Adaptive Tier 2 fingerprint tables stay `<= 96 KiB` even past 1M+ lines (`<= 8,192` blocks at
/// 12 B/block), while complete cache entries (including any `Packed` row counts or sparse
/// `height_overrides`) remain capped by `WRAP_ROWS_BUDGET` (512 KiB).
#[derive(Clone)]
pub(super) enum DocFingerprints {
    /// Tier 1 (12 B/line) when `line_count * 12 <= WRAP_ROWS_BUDGET / 2` (~21,845 lines).
    PerLine { hashes: Rc<[u64]>, byte_lens: Rc<[u32]> },
    /// Tier 2 (12 B/block) above 256 KiB with adaptive power-of-two `block_lines` starting at 32.
    Grouped { block_lines: u32, hashes: Rc<[u64]>, byte_lens: Rc<[u32]> },
}

impl DocFingerprints {
    pub(super) fn estimated_bytes(&self) -> usize {
        let len = match self {
            Self::PerLine { hashes, .. } | Self::Grouped { hashes, .. } => hashes.len(),
        };
        len.saturating_mul(size_of::<u64>() + size_of::<u32>())
    }
}

/// Selects Tier 1 (`None`) or Tier 2 (`Some(block_lines)`) for `line_count` logical lines.
#[inline]
pub(super) fn choose_block_lines(line_count: usize) -> Option<u32> {
    let per_line_bytes = line_count.saturating_mul(size_of::<u64>() + size_of::<u32>());
    if per_line_bytes <= PER_LINE_BUDGET_LIMIT {
        return None;
    }
    let mut block_lines = INITIAL_BLOCK_LINES;
    while line_count.div_ceil(block_lines as usize) > MAX_BLOCKS_BEFORE_DOUBLE {
        let Some(next) = block_lines.checked_mul(2) else { break };
        block_lines = next;
    }
    Some(block_lines)
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(K2);
    x = (x ^ (x >> 27)).wrapping_mul(K3);
    x ^ (x >> 31)
}

/// Safe 16-byte-chunked multiplicative hash for fast per-line and whole-document fingerprinting.
#[inline]
pub(super) fn fast_hash_bytes(bytes: &[u8]) -> u64 {
    let mut h1 = (bytes.len() as u64).wrapping_mul(K1) ^ K2;
    let mut h2 = (bytes.len() as u64).wrapping_mul(K3) ^ K1;
    let mut chunks = bytes.chunks_exact(16);
    for c in &mut chunks {
        let lo = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        let hi = u64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]);
        h1 = (h1 ^ lo).wrapping_mul(K1).rotate_left(27);
        h2 = (h2 ^ hi).wrapping_mul(K3).rotate_left(31);
    }
    let rem = chunks.remainder();
    if rem.len() >= 8 {
        let lo = u64::from_le_bytes([rem[0], rem[1], rem[2], rem[3], rem[4], rem[5], rem[6], rem[7]]);
        h1 = (h1 ^ lo).wrapping_mul(K1).rotate_left(27);
        let tail = &rem[8..];
        if !tail.is_empty() {
            let mut buf = [0u8; 8];
            buf[..tail.len()].copy_from_slice(tail);
            h2 = (h2 ^ u64::from_le_bytes(buf)).wrapping_mul(K3).rotate_left(31);
        }
    } else if !rem.is_empty() {
        let mut buf = [0u8; 8];
        buf[..rem.len()].copy_from_slice(rem);
        h1 = (h1 ^ u64::from_le_bytes(buf)).wrapping_mul(K1).rotate_left(27);
    }
    mix64(h1 ^ h2.rotate_left(17))
}

#[inline]
pub(super) fn mix_line_into_block(acc: u64, line_hash: u64, line_byte_len: u32) -> u64 {
    let step = line_hash ^ (u64::from(line_byte_len).wrapping_mul(K2));
    acc.rotate_left(13).wrapping_mul(K1) ^ step
}

#[inline]
fn combine_blocks(a: (u64, u32), b: (u64, u32)) -> (u64, u32) {
    let h = mix64(a.0.rotate_left(17).wrapping_mul(K1) ^ b.0.wrapping_mul(K3) ^ u64::from(a.1).wrapping_mul(K2));
    (h, a.1.saturating_add(b.1))
}

fn reduce_block_slice(mut len: usize, buf: &mut [(u64, u32)]) -> (u64, u32) {
    if len == 0 { return (BLOCK_HASH_SEED, 0); }
    while len > 1 {
        let (mut out, mut i) = (0usize, 0usize);
        while i + 1 < len {
            buf[out] = combine_blocks(buf[i], buf[i + 1]);
            out += 1;
            i += 2;
        }
        if i < len { buf[out] = buf[i]; out += 1; }
        len = out;
    }
    buf[0]
}

struct BlockLeafAcc {
    leaf_h: u64,
    leaf_l: u32,
    leaf_count: usize,
    stack: [(u64, u32); 64],
    stack_len: usize,
    spill: Vec<(u64, u32)>,
}

impl BlockLeafAcc {
    #[inline]
    fn new() -> Self {
        Self { leaf_h: BLOCK_HASH_SEED, leaf_l: 0, leaf_count: 0, stack: [(0, 0); 64], stack_len: 0, spill: Vec::new() }
    }

    #[inline]
    fn push_line(&mut self, line_hash: u64, line_len: u32) {
        self.leaf_h = mix_line_into_block(self.leaf_h, line_hash, line_len);
        self.leaf_l = self.leaf_l.saturating_add(line_len);
        self.leaf_count += 1;
        if self.leaf_count == LEAF_BLOCK_LINES { self.flush_leaf(); }
    }

    #[inline]
    fn flush_leaf(&mut self) {
        let pair = (self.leaf_h, self.leaf_l);
        if self.spill.is_empty() && self.stack_len < 64 {
            self.stack[self.stack_len] = pair;
            self.stack_len += 1;
        } else {
            if self.spill.is_empty() { self.spill.extend_from_slice(&self.stack[..self.stack_len]); }
            self.spill.push(pair);
        }
        (self.leaf_h, self.leaf_l, self.leaf_count) = (BLOCK_HASH_SEED, 0, 0);
    }

    #[inline]
    fn finish(&mut self) -> (u64, u32) {
        if self.leaf_count > 0 {
            if self.stack_len == 0 && self.spill.is_empty() {
                let res = (self.leaf_h, self.leaf_l);
                (self.leaf_h, self.leaf_l, self.leaf_count) = (BLOCK_HASH_SEED, 0, 0);
                return res;
            }
            self.flush_leaf();
        }
        let res = if !self.spill.is_empty() {
            let n = self.spill.len();
            let r = reduce_block_slice(n, &mut self.spill);
            self.spill.clear();
            r
        } else {
            reduce_block_slice(self.stack_len, &mut self.stack)
        };
        self.stack_len = 0;
        res
    }
}

#[inline]
pub(super) fn doc_identity_hash(display_text: &str, line_count: usize, line_starts_hash: u64) -> u64 {
    mix64(fast_hash_bytes(display_text.as_bytes()) ^ (line_count as u64).wrapping_mul(K1) ^ line_starts_hash)
}

pub(super) fn hash_line_starts(line_starts: Option<&[usize]>) -> u64 {
    match line_starts {
        None => 0,
        Some(starts) => {
            let base = starts[0];
            let mut h = (starts.len() as u64).wrapping_mul(K1) ^ K3;
            for &s in starts {
                h = h.rotate_left(13).wrapping_mul(K1) ^ (s.saturating_sub(base) as u64);
            }
            mix64(h) | 1
        }
    }
}

#[inline]
pub(super) fn text_edges(bytes: &[u8]) -> [u64; 2] {
    let mut head = [0u8; 8];
    let mut tail = [0u8; 8];
    let n = bytes.len().min(8);
    head[..n].copy_from_slice(&bytes[..n]);
    tail[..n].copy_from_slice(&bytes[bytes.len() - n..]);
    [u64::from_le_bytes(head), u64::from_le_bytes(tail)]
}

#[inline]
fn find_next_newline(bytes: &[u8], mut pos: usize) -> Option<usize> {
    let len = bytes.len();
    while pos + 8 <= len {
        let b = &bytes[pos..pos + 8];
        let word = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        let x = word ^ NL_MASK;
        let has_zero = x.wrapping_sub(LO_BYTES) & !x & HI_BYTES;
        if has_zero != 0 { return Some(pos + (has_zero.trailing_zeros() as usize >> 3)); }
        pos += 8;
    }
    while pos < len {
        if bytes[pos] == b'\n' { return Some(pos); }
        pos += 1;
    }
    None
}

#[inline]
fn strip_line_ending(bytes: &[u8], start: usize, raw_end: usize) -> usize {
    let mut e = raw_end.max(start);
    if e > start && bytes[e - 1] == b'\n' {
        e -= 1;
        if e > start && bytes[e - 1] == b'\r' {
            e -= 1;
        }
    }
    e
}

/// Scans `display_text` into Tier 1 per-line `(hashes, lens)` and `ranges`.
/// Returns `false` if explicit `line_starts` land mid-UTF-8-codepoint.
pub(super) fn scan_per_line_into(
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    hashes: &mut Vec<u64>,
    lens: &mut Vec<u32>,
    ranges: &mut Vec<Range<usize>>,
) -> bool {
    let bytes = display_text.as_bytes();
    let len = bytes.len();
    hashes.clear();
    lens.clear();
    ranges.clear();
    hashes.reserve(line_count.saturating_sub(hashes.capacity()));
    lens.reserve(line_count.saturating_sub(lens.capacity()));
    ranges.reserve(line_count.saturating_sub(ranges.capacity()));

    if let Some(starts) = line_starts {
        let base = starts[0];
        for i in 0..line_count {
            let s = starts[i].saturating_sub(base).min(len);
            let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
            let e = strip_line_ending(bytes, s, raw_e);
            if !display_text.is_char_boundary(s) || !display_text.is_char_boundary(e) {
                return false;
            }
            hashes.push(fast_hash_bytes(&bytes[s..e]));
            lens.push((e - s).min(u32::MAX as usize) as u32);
            ranges.push(s..e);
        }
        return true;
    }

    let mut start = 0usize;
    while hashes.len() < line_count {
        if let Some(nl) = find_next_newline(bytes, start) {
            let e = if nl > start && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
            hashes.push(fast_hash_bytes(&bytes[start..e]));
            lens.push((e - start).min(u32::MAX as usize) as u32);
            ranges.push(start..e);
            start = nl + 1;
        } else {
            hashes.push(fast_hash_bytes(&bytes[start..len]));
            lens.push((len - start).min(u32::MAX as usize) as u32);
            ranges.push(start..len);
            break;
        }
    }
    let empty_hash = fast_hash_bytes(&[]);
    while hashes.len() < line_count {
        hashes.push(empty_hash);
        lens.push(0);
        ranges.push(len..len);
    }
    true
}

/// Streams `display_text` into Tier 2 block fingerprints using only `O(num_blocks)` scratch.
/// Returns `false` if explicit `line_starts` land mid-UTF-8-codepoint.
pub(super) fn scan_grouped_into(
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_lines: u32,
    block_hashes: &mut Vec<u64>,
    block_lens: &mut Vec<u32>,
    block_byte_starts: &mut Vec<usize>,
) -> bool {
    let bytes = display_text.as_bytes();
    let len = bytes.len();
    let bs = block_lines as usize;
    let num_blocks = line_count.div_ceil(bs);
    block_hashes.clear();
    block_lens.clear();
    block_byte_starts.clear();
    block_hashes.reserve(num_blocks.saturating_sub(block_hashes.capacity()));
    block_lens.reserve(num_blocks.saturating_sub(block_lens.capacity()));
    block_byte_starts.reserve((num_blocks + 1).saturating_sub(block_byte_starts.capacity()));

    let mut acc = BlockLeafAcc::new();
    if let Some(starts) = line_starts {
        let base = starts[0];
        for b in 0..num_blocks {
            let lo = b * bs;
            let hi = (lo + bs).min(line_count);
            block_byte_starts.push(starts[lo].saturating_sub(base).min(len));
            for i in lo..hi {
                let s = starts[i].saturating_sub(base).min(len);
                let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
                let e = strip_line_ending(bytes, s, raw_e);
                if !display_text.is_char_boundary(s) || !display_text.is_char_boundary(e) {
                    return false;
                }
                acc.push_line(fast_hash_bytes(&bytes[s..e]), (e - s).min(u32::MAX as usize) as u32);
            }
            let (bh, bl) = acc.finish();
            block_hashes.push(bh);
            block_lens.push(bl);
        }
        block_byte_starts.push(len);
        return true;
    }

    let empty_hash = fast_hash_bytes(&[]);
    let mut start = 0usize;
    let mut eof = false;
    let mut line_idx = 0usize;
    while line_idx < line_count {
        block_byte_starts.push(if eof { len } else { start });
        let hi = (line_idx + bs).min(line_count);
        while line_idx < hi {
            if eof {
                acc.push_line(empty_hash, 0);
            } else if let Some(nl) = find_next_newline(bytes, start) {
                let e = if nl > start && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
                acc.push_line(fast_hash_bytes(&bytes[start..e]), (e - start).min(u32::MAX as usize) as u32);
                start = nl + 1;
            } else {
                acc.push_line(fast_hash_bytes(&bytes[start..len]), (len - start).min(u32::MAX as usize) as u32);
                eof = true;
            }
            line_idx += 1;
        }
        let (bh, bl) = acc.finish();
        block_hashes.push(bh);
        block_lens.push(bl);
    }
    block_byte_starts.push(len);
    true
}

/// Folds a contiguous range of smaller block fingerprints into their parent power-of-two block.
pub(super) fn fold_block_tree(hashes: &[u64], lens: &[u32], lo: usize, hi: usize) -> (u64, u32) {
    match hi.saturating_sub(lo) {
        0 => (BLOCK_HASH_SEED, 0),
        1 => (hashes[lo], lens[lo]),
        2 => combine_blocks((hashes[lo], lens[lo]), (hashes[lo + 1], lens[lo + 1])),
        n if n <= 64 => {
            let mut buf = [(0u64, 0u32); 64];
            for i in 0..n { buf[i] = (hashes[lo + i], lens[lo + i]); }
            reduce_block_slice(n, &mut buf)
        }
        n => {
            let mut buf: Vec<(u64, u32)> = (0..n).map(|i| (hashes[lo + i], lens[lo + i])).collect();
            reduce_block_slice(n, &mut buf)
        }
    }
}

/// Folds a slice of Tier 1 per-line `(hashes, lens)` into a canonical 32-line-leaf block fingerprint.
pub(super) fn fold_per_line_range(hashes: &[u64], lens: &[u32], lo: usize, hi: usize) -> (u64, u32) {
    let mut acc = BlockLeafAcc::new();
    for i in lo..hi {
        acc.push_line(hashes[i], lens[i]);
    }
    acc.finish()
}

/// Locates the starting byte offset of logical line `target` using `block_byte_starts`.
fn locate_line_byte_start(
    bytes: &[u8],
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_byte_starts: &[usize],
    block_lines: u32,
    target: usize,
) -> Option<usize> {
    let len = bytes.len();
    if let Some(starts) = line_starts {
        let base = starts[0];
        return Some(if target < line_count { starts[target].saturating_sub(base).min(len) } else { len });
    }
    let bs = block_lines as usize;
    let b = target / bs;
    let rem = target % bs;
    let mut pos = *block_byte_starts.get(b)?;
    for _ in 0..rem {
        if let Some(nl) = find_next_newline(bytes, pos) {
            pos = nl + 1;
        } else {
            return None;
        }
    }
    Some(pos)
}

/// Computes the canonical 32-line-leaf block fingerprint of logical lines `[lo..hi)`.
pub(super) fn hash_line_span_direct(
    bytes: &[u8],
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_byte_starts: &[usize],
    block_lines: u32,
    lo: usize,
    hi: usize,
) -> (u64, u32) {
    let len = bytes.len();
    let mut acc = BlockLeafAcc::new();
    if let Some(starts) = line_starts {
        let base = starts[0];
        for i in lo..hi {
            let s = starts[i].saturating_sub(base).min(len);
            let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
            let e = strip_line_ending(bytes, s, raw_e);
            acc.push_line(fast_hash_bytes(&bytes[s..e]), (e - s).min(u32::MAX as usize) as u32);
        }
        return acc.finish();
    }

    let empty_hash = fast_hash_bytes(&[]);
    let Some(mut pos) = locate_line_byte_start(bytes, line_count, None, block_byte_starts, block_lines, lo) else {
        for _ in lo..hi { acc.push_line(empty_hash, 0); }
        return acc.finish();
    };
    let mut eof = false;
    for _ in lo..hi {
        if eof {
            acc.push_line(empty_hash, 0);
        } else if let Some(nl) = find_next_newline(bytes, pos) {
            let e = if nl > pos && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
            acc.push_line(fast_hash_bytes(&bytes[pos..e]), (e - pos).min(u32::MAX as usize) as u32);
            pos = nl + 1;
        } else {
            acc.push_line(fast_hash_bytes(&bytes[pos..len]), (len - pos).min(u32::MAX as usize) as u32);
            eof = true;
        }
    }
    acc.finish()
}

/// Extracts byte ranges for only the dirty logical lines `[lo..hi)` using `block_byte_starts`.
pub(super) fn extract_line_ranges_into(
    bytes: &[u8],
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_byte_starts: &[usize],
    block_lines: u32,
    lo: usize,
    hi: usize,
    out: &mut Vec<Range<usize>>,
) {
    out.clear();
    let count = hi.saturating_sub(lo);
    if count == 0 {
        return;
    }
    out.reserve(count.saturating_sub(out.capacity()));
    let len = bytes.len();
    if let Some(starts) = line_starts {
        let base = starts[0];
        for i in lo..hi {
            let s = starts[i].saturating_sub(base).min(len);
            let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
            out.push(s..strip_line_ending(bytes, s, raw_e));
        }
        return;
    }

    let Some(mut pos) = locate_line_byte_start(bytes, line_count, None, block_byte_starts, block_lines, lo) else {
        out.resize(count, len..len);
        return;
    };
    let mut eof = false;
    for _ in lo..hi {
        if eof {
            out.push(len..len);
        } else if let Some(nl) = find_next_newline(bytes, pos) {
            let e = if nl > pos && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
            out.push(pos..e);
            pos = nl + 1;
        } else {
            out.push(pos..len);
            eof = true;
        }
    }
}
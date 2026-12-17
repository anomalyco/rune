//! Compact visual-row storage and two-tier document fingerprinting for incremental gutter layout.

use std::rc::Rc;

use super::WRAP_ROWS_BUDGET;
pub(super) use super::scan::extract_line_ranges_into;

const K1: u64 = 0x9E37_79B9_7F4A_7C15;
const K2: u64 = 0xBF58_476D_1CE4_E5B9;
const K3: u64 = 0x94D0_49BB_1331_11EB;
const BLOCK_HASH_SEED: u64 = 0x517C_C1B7_2722_0A95;

pub(super) const OVERFLOW_SENTINEL: u8 = u8::MAX;
const PER_LINE_BUDGET_LIMIT: usize = WRAP_ROWS_BUDGET / 2;
const INITIAL_BLOCK_LINES: u32 = 32;
const LEAF_BLOCK_LINES: usize = INITIAL_BLOCK_LINES as usize;
pub(super) const MAX_BLOCKS_BEFORE_DOUBLE: usize = 8192;
/// Number of consecutive Tier 2 blocks bundled into one content-verified superblock.
pub(super) const SUPERBLOCK_GROUPS: usize = 16;

/// Content-verified 96-bit digest and exact raw byte span of one full [`SUPERBLOCK_GROUPS`]-block
/// window of uniform newline-terminated lines (16 bytes/entry).
///
/// `raw_len == 0` marks an ineligible window (mixed LF/CRLF line endings, EOF-terminated window,
/// or byte span exceeding `u32::MAX`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SuperblockDigest {
    pub(super) hash_lo: u64,
    pub(super) hash_hi: u32,
    pub(super) raw_len: u32,
}

impl SuperblockDigest {
    pub(super) const INELIGIBLE: Self = Self { hash_lo: 0, hash_hi: 0, raw_len: 0 };

    #[inline]
    pub(super) const fn is_valid(self) -> bool {
        self.raw_len != 0
    }
}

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

    #[inline]
    pub(super) fn shares_storage(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::UniformOne { .. }, Self::UniformOne { .. }) => true,
            (Self::Sparse { non_one: a, .. }, Self::Sparse { non_one: b, .. }) => Rc::ptr_eq(a, b),
            (Self::Packed { packed: pa, overflow: oa, .. }, Self::Packed { packed: pb, overflow: ob, .. }) => {
                Rc::ptr_eq(pa, pb) && Rc::ptr_eq(oa, ob)
            }
            _ => false,
        }
    }

    /// Appends sorted, non-overlapping half-open spans `[lo, hi)` of logical lines with `> 1` rows.
    pub(super) fn push_wrapped_spans(&self, out: &mut Vec<(usize, usize)>) {
        match self {
            Self::UniformOne { .. } => {}
            Self::Sparse { non_one, .. } => {
                for &(idx_u32, _) in non_one.iter() {
                    let idx = idx_u32 as usize;
                    if let Some(last) = out.last_mut()
                        && last.1 == idx
                    {
                        last.1 = idx + 1;
                    } else {
                        out.push((idx, idx + 1));
                    }
                }
            }
            Self::Packed { packed, .. } => {
                let mut i = 0usize;
                while i < packed.len() {
                    if packed[i] > 1 {
                        let lo = i;
                        i += 1;
                        while i < packed.len() && packed[i] > 1 {
                            i += 1;
                        }
                        out.push((lo, i));
                    } else {
                        i += 1;
                    }
                }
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
/// 12 B/block), optionally paired with `<= 8 KiB` of 16-block content-verified superblock digests
/// (16 B/superblock). Complete cache entries remain capped by `WRAP_ROWS_BUDGET` (512 KiB).
#[derive(Clone)]
pub(super) enum DocFingerprints {
    /// Tier 1 (12 B/line) when `line_count * 12 <= WRAP_ROWS_BUDGET / 2` (~21,845 lines).
    PerLine { hashes: Rc<[u64]>, byte_lens: Rc<[u32]> },
    /// Tier 2 (12 B/block) above 256 KiB with adaptive power-of-two `block_lines` starting at 32.
    Grouped {
        block_lines: u32,
        hashes: Rc<[u64]>,
        byte_lens: Rc<[u32]>,
        superblocks: Option<Rc<[SuperblockDigest]>>,
    },
}

impl DocFingerprints {
    #[inline]
    pub(super) fn shares_storage(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::PerLine { hashes: a, byte_lens: al }, Self::PerLine { hashes: b, byte_lens: bl }) => {
                Rc::ptr_eq(a, b) && Rc::ptr_eq(al, bl)
            }
            (
                Self::Grouped { block_lines: ab, hashes: a, byte_lens: al, superblocks: asb },
                Self::Grouped { block_lines: bb, hashes: b, byte_lens: bl, superblocks: bsb },
            ) => {
                ab == bb
                    && Rc::ptr_eq(a, b)
                    && Rc::ptr_eq(al, bl)
                    && match (asb, bsb) {
                        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
                        (None, None) => true,
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        match self {
            Self::PerLine { hashes, .. } => hashes.len().saturating_mul(size_of::<u64>() + size_of::<u32>()),
            Self::Grouped { hashes, superblocks, .. } => {
                let base = hashes.len().saturating_mul(size_of::<u64>() + size_of::<u32>());
                let sb = superblocks
                    .as_ref()
                    .map_or(0, |s| s.len().saturating_mul(size_of::<SuperblockDigest>()));
                base.saturating_add(sb)
            }
        }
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

pub(super) struct BlockLeafAcc {
    leaf_h: u64,
    leaf_l: u32,
    leaf_count: usize,
    stack: [(u64, u32); 64],
    stack_len: usize,
    spill: Vec<(u64, u32)>,
}

impl BlockLeafAcc {
    #[inline]
    pub(super) fn new() -> Self {
        Self { leaf_h: BLOCK_HASH_SEED, leaf_l: 0, leaf_count: 0, stack: [(0, 0); 64], stack_len: 0, spill: Vec::new() }
    }

    #[inline]
    pub(super) fn push_line(&mut self, line_hash: u64, line_len: u32) {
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
    pub(super) fn finish(&mut self) -> (u64, u32) {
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

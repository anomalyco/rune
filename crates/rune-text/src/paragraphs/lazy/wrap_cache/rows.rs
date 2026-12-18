//! Persistent 16-row copy-on-write storage and shared `WrapLineage` accounting for
//! [`super::FixedWrapCache`] (`Part of #7351`).

#![forbid(unsafe_code)]

#[cfg(test)]
use std::any::Any;
#[cfg(test)]
use std::cell::Cell;
use std::cmp::Ordering;
use std::rc::Rc;
#[cfg(test)]
use std::rc::Weak;

use crate::layout::cache::CacheLease;

use super::groups::{FlatGroups, FlatGroupsBuilder, GroupBlock, WrapLineage, group_block_bytes, lineage_box_bytes};
use super::builder::ChunkBuilder;
use super::stage::{SlabStage, StagedRows, StagedSlab, from_slabs_to_flat, note_merge_peak};
use super::{FixedWrapRow, WrapShiftSpan};

#[cfg(test)]
thread_local! { static ROW_CHUNK_ALLOCS: Cell<usize> = const { Cell::new(0) }; }
#[cfg(test)]
pub(in crate::paragraphs) fn take_row_chunk_allocs() -> usize { ROW_CHUNK_ALLOCS.with(|c| c.replace(0)) }

pub(super) const CHUNK_ROWS: usize = 16;
const CHUNK_MIN_ROWS: usize = 512;
pub(super) const CHUNK_MIN_BUDGET: usize = 64 * 1024;
const ROW_BYTES: usize = size_of::<FixedWrapRow>();


/// Fixed-capacity immutable-when-shared page of up to [`CHUNK_ROWS`] cached wrap rows.
pub(super) struct RowChunk {
    pub(super) rows: [FixedWrapRow; CHUNK_ROWS],
    pub(super) groups: Option<Rc<GroupBlock>>,
    lineage: Rc<WrapLineage>,
    #[cfg_attr(not(test), allow(dead_code))]
    lease: CacheLease,
    pub(super) len: u8,
}

#[inline] pub(super) const fn row_chunk_box_bytes() -> usize { (2 * size_of::<usize>()).saturating_add(size_of::<RowChunk>()) }

const PER_CHUNK_BYTES: usize = size_of::<Rc<RowChunk>>().saturating_add(row_chunk_box_bytes());

impl RowChunk {
    pub(super) fn alloc(rows: [FixedWrapRow; CHUNK_ROWS], len: u8, groups: Option<Rc<GroupBlock>>, lineage: &Rc<WrapLineage>) -> Rc<Self> {
        debug_assert!(len > 0 && (len as usize) <= CHUNK_ROWS);
        #[cfg(test)]
        ROW_CHUNK_ALLOCS.with(|c| c.set(c.get().saturating_add(1)));
        let (bytes, mut lease) = (row_chunk_box_bytes(), CacheLease::default());
        lease.set(bytes);
        lineage.add(bytes);
        Rc::new(Self { rows, groups, lineage: Rc::clone(lineage), lease, len })
    }
    pub(super) fn from_slice(slice: &[FixedWrapRow], groups: Option<Rc<GroupBlock>>, lineage: &Rc<WrapLineage>) -> Rc<Self> {
        debug_assert!(!slice.is_empty() && slice.len() <= CHUNK_ROWS);
        let mut rows = [FixedWrapRow::ZERO; CHUNK_ROWS];
        rows[..slice.len()].copy_from_slice(slice);
        Self::alloc(rows, slice.len() as u8, groups, lineage)
    }
    #[inline] fn as_slice(&self) -> &[FixedWrapRow] { &self.rows[..self.len as usize] }
    #[inline] pub(super) fn row_groups(&self, ri: usize) -> &[u16] { self.groups.as_deref().map_or(&[], |g| g.row_words(ri)) }
    #[inline] pub(super) fn group_bytes(&self) -> usize { self.groups.as_ref().map_or(0, |g| g.heap_bytes()) }
}
impl Drop for RowChunk { fn drop(&mut self) { self.lineage.sub(row_chunk_box_bytes()); } }
#[inline]
fn replace_chunk(slot: &mut Rc<RowChunk>, rows: [FixedWrapRow; CHUNK_ROWS], len: usize, lineage: &Rc<WrapLineage>) {
    if let Some(chunk) = Rc::get_mut(slot) { chunk.rows[..len].copy_from_slice(&rows[..len]); }
    else { *slot = RowChunk::alloc(rows, len as u8, slot.groups.clone(), lineage); }
}

#[inline]
pub(super) fn alloc_groups_box(offs: [u16; CHUNK_ROWS + 1], words: Box<[u16]>, budget: usize, lineage: &Rc<WrapLineage>) -> (Option<Rc<GroupBlock>>, usize) {
    if words.is_empty() { return (None, 0); }
    let need = group_block_bytes(words.len());
    if need > budget { return (None, 0); }
    (Some(GroupBlock::alloc(offs, words, lineage)), need)
}

pub(super) fn alloc_groups_vec(mut offs: [u16; CHUNK_ROWS + 1], len: usize, mut words: Vec<u16>, budget: usize, lineage: &Rc<WrapLineage>) -> (Option<Rc<GroupBlock>>, usize) {
    if words.is_empty() || group_block_bytes(words.len()) > budget { return (None, 0); }
    let end = words.len() as u16;
    for slot in &mut offs[len + 1..] { *slot = end; }
    words.shrink_to_fit();
    alloc_groups_box(offs, words.into_boxed_slice(), budget, lineage)
}

fn from_slabs_chunked(mut sb: SlabStage, target: usize, row_budget: usize, rc_box: usize) -> RowStorage {
    sb.truncate(target);
    let mut n = sb.slabs.len();
    while n > 0 && lineage_box_bytes().saturating_add(n.saturating_mul(size_of::<Rc<RowChunk>>())).saturating_add(sb.allocated_bytes()) > row_budget {
        if !(0..n).rev().any(|ci| sb.strip_slab_words(ci)) { n -= 1; sb.drop_slab(n); sb.slabs.pop(); }
    }
    if n == 0 { return RowStorage::empty(); }
    let (lineage, mut chunks) = (WrapLineage::new(), Vec::new());
    chunks.reserve_exact(n);
    let ptr_b = chunks.capacity().saturating_mul(size_of::<Rc<RowChunk>>());
    let g_budget = row_budget.saturating_sub(lineage_box_bytes().saturating_add(ptr_b).saturating_add(n.saturating_mul(row_chunk_box_bytes())));
    let (mut total_len, mut g_bytes) = (0usize, 0usize);
    note_merge_peak(rc_box.saturating_add(lineage_box_bytes()).saturating_add(ptr_b).saturating_add(sb.allocated_bytes()));
    for ci in 0..n {
        let StagedSlab { rows, offs, len, words, .. } = *sb.take_slab(ci);
        let built = lineage_box_bytes().saturating_add(ptr_b).saturating_add((ci + 1).saturating_mul(row_chunk_box_bytes())).saturating_add(g_bytes);
        if built.saturating_add(sb.allocated_bytes()) > row_budget { break; }
        let gb_cap = g_budget.saturating_sub(g_bytes).min(row_budget.saturating_sub(built).saturating_sub(sb.allocated_bytes()));
        let (gb, added) = alloc_groups_box(offs, words, gb_cap, &lineage);
        g_bytes = g_bytes.saturating_add(added);
        chunks.push(RowChunk::alloc(rows, len, gb, &lineage));
        total_len += len as usize;
        note_merge_peak(rc_box.saturating_add(built).saturating_add(added).saturating_add(sb.allocated_bytes()));
    }
    if total_len == 0 { return RowStorage::empty(); }
    let cr = ChunkedRows { chunks, len: total_len, group_bytes: g_bytes, lineage, accounted_own: 0 };
    if total_len <= CHUNK_MIN_ROWS { downgrade_to_flat(&cr, total_len, row_budget) } else { RowStorage::Chunked(cr) }
}

#[inline] fn shift_u32(raw: u32, delta: isize) -> Option<u32> { (raw as usize).checked_add_signed(delta).and_then(|v| u32::try_from(v).ok()) }

/// Uniform-page persistent row vector (`chunks[0..n-1]` hold [`CHUNK_ROWS`]; final holds `1..=16`).
pub(super) struct ChunkedRows {
    pub(super) chunks: Vec<Rc<RowChunk>>,
    pub(super) len: usize,
    pub(super) group_bytes: usize,
    pub(super) lineage: Rc<WrapLineage>,
    pub(super) accounted_own: usize,
}

impl Drop for ChunkedRows { fn drop(&mut self) { if self.accounted_own != 0 { self.lineage.sub(self.accounted_own); } } }

impl ChunkedRows {
    #[inline] fn get_at(&self, idx: usize) -> FixedWrapRow { self.chunks[idx / CHUNK_ROWS].rows[idx % CHUNK_ROWS] }
    #[inline] fn row_groups(&self, idx: usize) -> &[u16] { if idx < self.len { self.chunks[idx / CHUNK_ROWS].row_groups(idx % CHUNK_ROWS) } else { &[] } }
    #[inline] fn recompute_group_bytes(&mut self) { self.group_bytes = self.chunks.iter().map(|c| c.group_bytes()).sum(); }

    #[inline]
    fn sync_own(&mut self, own: usize) {
        match own.cmp(&self.accounted_own) {
            Ordering::Greater => self.lineage.add(own - self.accounted_own),
            Ordering::Less => self.lineage.sub(self.accounted_own - own),
            Ordering::Equal => return,
        }
        self.accounted_own = own;
    }
}

#[inline] const fn max_chunks_for(row_budget: usize) -> usize { row_budget.saturating_sub(lineage_box_bytes()) / PER_CHUNK_BYTES }
#[inline] const fn max_chunked_rows(row_budget: usize) -> usize { max_chunks_for(row_budget).saturating_mul(CHUNK_ROWS) }
#[inline] const fn chunked_bytes_for(rows: usize) -> usize { lineage_box_bytes().saturating_add(rows.div_ceil(CHUNK_ROWS).saturating_mul(PER_CHUNK_BYTES)) }
#[inline] pub(super) const fn should_chunk(rows: usize, max_bytes: usize) -> bool { max_bytes >= CHUNK_MIN_BUDGET && rows > CHUNK_MIN_ROWS }

fn downgrade_to_flat(cr: &ChunkedRows, keep: usize, row_budget: usize) -> RowStorage {
    if keep == 0 { return RowStorage::empty(); }
    let mut flat = Vec::new();
    flat.reserve_exact(keep);
    push_chunked_to_vec(cr, 0, keep, &mut flat);
    let g_budget = row_budget.saturating_sub(flat.capacity().saturating_mul(ROW_BYTES));
    let fg = if cr.group_bytes == 0 { FlatGroups::empty() } else { FlatGroups::from_rows_exact(keep, |i| cr.row_groups(i), g_budget) };
    RowStorage::Flat(flat, fg)
}

fn push_chunked_to_vec(src: &ChunkedRows, mut lo: usize, hi: usize, out: &mut Vec<FixedWrapRow>) {
    while lo < hi {
        let (ci, off) = (lo / CHUNK_ROWS, lo % CHUNK_ROWS);
        let chunk = &src.chunks[ci];
        let take = ((chunk.len as usize) - off).min(hi - lo);
        out.extend_from_slice(&chunk.rows[off..off + take]);
        lo += take;
    }
}


/// Inline `Vec` + [`FlatGroups`] for small or tight-cap caches; persistent 16-row `Rc<RowChunk>`
/// pages (each with optional `Rc<GroupBlock>`) once above [`CHUNK_MIN_ROWS`] under `>= 64 KiB`.
pub(super) enum RowStorage {
    Flat(Vec<FixedWrapRow>, FlatGroups),
    Chunked(ChunkedRows),
}

impl RowStorage {
    #[inline] pub(super) const fn empty() -> Self { Self::Flat(Vec::new(), FlatGroups::empty()) }
    #[inline] pub(super) fn is_empty(&self) -> bool { self.len() == 0 }
    #[inline] pub(super) fn len(&self) -> usize { match self { Self::Flat(v, _) => v.len(), Self::Chunked(cr) => cr.len } }
    #[inline] pub(super) fn last(&self) -> Option<FixedWrapRow> { self.len().checked_sub(1).and_then(|i| self.get(i)) }
    #[inline] pub(super) fn allocated_bytes(&self) -> usize { self.pointer_vec_bytes().saturating_add(self.external_chunk_bytes()) }
    #[inline] pub(super) fn sync_lineage_own(&mut self, own: usize) { if let Self::Chunked(cr) = self { cr.sync_own(own); } }
    #[inline] pub(super) fn shrink_to_fit(&mut self) { match self { Self::Flat(v, g) => { v.shrink_to_fit(); g.shrink_to_fit(); } Self::Chunked(cr) => cr.chunks.shrink_to_fit() } }

    #[inline]
    pub(super) fn row_groups(&self, idx: usize) -> &[u16] {
        match self { Self::Flat(v, g) => if idx < v.len() { g.row_words(idx) } else { &[] }, Self::Chunked(cr) => cr.row_groups(idx) }
    }

    fn merged_row_count(&self, staged: &StagedRows, limit: usize) -> usize {
        let (mut i, mut j, mut count) = (0usize, 0usize, 0usize);
        while count < limit && i < self.len() && j < staged.len() {
            let Some(o) = self.get(i) else { break };
            let n = staged.get(j);
            if o.end_u32() <= n.raw_start { count += 1; i += 1; }
            else if o.raw_start < n.end_u32() { i += 1; }
            else { count += 1; j += 1; }
        }
        count.saturating_add(self.len() - i).saturating_add(staged.len() - j).min(limit)
    }

    #[inline]
    fn lineage_or_new(&self) -> Rc<WrapLineage> {
        match self { Self::Chunked(cr) => Rc::clone(&cr.lineage), Self::Flat(_, _) => WrapLineage::new() }
    }

    #[inline]
    pub(super) fn get(&self, idx: usize) -> Option<FixedWrapRow> {
        match self {
            Self::Flat(v, _) => v.get(idx).copied(),
            Self::Chunked(cr) => (idx < cr.len).then(|| cr.get_at(idx)),
        }
    }

    #[inline]
    pub(super) fn set_row_keep(&mut self, idx: usize, row: FixedWrapRow) {
        match self {
            Self::Flat(v, _) => v[idx] = row,
            Self::Chunked(cr) => {
                debug_assert!(idx < cr.len);
                let (ci, ri) = (idx / CHUNK_ROWS, idx % CHUNK_ROWS);
                if let Some(chunk) = Rc::get_mut(&mut cr.chunks[ci]) {
                    chunk.rows[ri] = row;
                } else {
                    let mut rows = cr.chunks[ci].rows;
                    rows[ri] = row;
                    let groups = cr.chunks[ci].groups.clone();
                    cr.chunks[ci] = RowChunk::alloc(rows, cr.chunks[ci].len, groups, &cr.lineage);
                }
            }
        }
    }

    #[inline]
    pub(super) fn pointer_vec_bytes(&self) -> usize {
        match self {
            Self::Flat(v, g) => v.capacity().saturating_mul(ROW_BYTES).saturating_add(g.heap_bytes()),
            Self::Chunked(cr) => cr.chunks.capacity().saturating_mul(size_of::<Rc<RowChunk>>()),
        }
    }

    #[inline]
    pub(super) fn external_chunk_bytes(&self) -> usize {
        match self {
            Self::Flat(_, _) => 0,
            Self::Chunked(cr) => lineage_box_bytes()
                .saturating_add(cr.chunks.len().saturating_mul(row_chunk_box_bytes()))
                .saturating_add(cr.group_bytes),
        }
    }

    #[inline]
    pub(super) fn visit_allocs(&self, mut f: impl FnMut(usize, usize)) {
        if let Self::Chunked(cr) = self {
            f(Rc::as_ptr(&cr.lineage).addr(), lineage_box_bytes());
            let chunk_bytes = row_chunk_box_bytes();
            for ch in &cr.chunks {
                f(Rc::as_ptr(ch).addr(), chunk_bytes);
                if let Some(gb) = ch.groups.as_ref() {
                    f(Rc::as_ptr(gb).addr(), gb.heap_bytes());
                }
            }
        }
    }

    pub(super) fn clone_cow(&self) -> Self {
        match self {
            Self::Flat(v, g) => Self::Flat(v.clone(), g.clone_exact()),
            Self::Chunked(cr) => {
                let mut chunks = Vec::new();
                chunks.reserve_exact(cr.chunks.len());
                chunks.extend(cr.chunks.iter().map(Rc::clone));
                Self::Chunked(ChunkedRows { chunks, len: cr.len, group_bytes: cr.group_bytes, lineage: Rc::clone(&cr.lineage), accounted_own: 0 })
            }
        }
    }

    pub(super) fn partition_point_from(&self, start: usize, mut pred: impl FnMut(FixedWrapRow) -> bool) -> usize {
        match self {
            Self::Flat(v, _) => { let s = start.min(v.len()); s + v[s..].partition_point(|&r| pred(r)) }
            Self::Chunked(cr) => {
                if start >= cr.len { return cr.len; }
                let (first_ci, first_off) = (start / CHUNK_ROWS, start % CHUNK_ROWS);
                let first = cr.chunks[first_ci].as_slice();
                if !pred(first[first.len() - 1]) { return start + first[first_off..].partition_point(|&r| pred(r)); }
                let (mut lo, mut hi) = (first_ci + 1, cr.chunks.len());
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let sl = cr.chunks[mid].as_slice();
                    if pred(sl[sl.len() - 1]) { lo = mid + 1; } else { hi = mid; }
                }
                if lo == cr.chunks.len() { cr.len } else { lo * CHUNK_ROWS + cr.chunks[lo].as_slice().partition_point(|&r| pred(r)) }
            }
        }
    }

    pub(super) fn add_delta_from(&mut self, from_idx: usize, delta: isize) -> bool {
        if delta == 0 { return true; }
        match self {
            Self::Flat(v, _) => {
                for r in v.get_mut(from_idx..).into_iter().flatten() {
                    let Some(ns) = shift_u32(r.raw_start, delta) else { return false };
                    r.raw_start = ns;
                }
            }
            Self::Chunked(cr) => {
                if from_idx >= cr.len { return true; }
                let (first_ci, first_off) = (from_idx / CHUNK_ROWS, from_idx % CHUNK_ROWS);
                for ci in first_ci..cr.chunks.len() {
                    let (off, len) = (if ci == first_ci { first_off } else { 0 }, cr.chunks[ci].len as usize);
                    let mut tmp = cr.chunks[ci].rows;
                    for r in &mut tmp[off..len] {
                        let Some(ns) = shift_u32(r.raw_start, delta) else { return false };
                        r.raw_start = ns;
                    }
                    replace_chunk(&mut cr.chunks[ci], tmp, len, &cr.lineage);
                }
            }
        }
        true
    }

    pub(super) fn apply_shifts(&mut self, shifts: &[WrapShiftSpan]) -> bool {
        if shifts.is_empty() { return true; }
        let (mut si, mut cur) = (0usize, 0i32);
        match self {
            Self::Flat(v, _) => {
                for (i, r) in v.iter_mut().enumerate() {
                    while si < shifts.len() && (shifts[si].from_row as usize) <= i { cur = shifts[si].d_byte; si += 1; }
                    if cur != 0 {
                        let Some(ns) = r.raw_start.checked_add_signed(cur) else { return false };
                        r.raw_start = ns;
                    }
                }
            }
            Self::Chunked(cr) => {
                for ci in 0..cr.chunks.len() {
                    let (base, len) = (ci * CHUNK_ROWS, cr.chunks[ci].len as usize);
                    while si < shifts.len() && (shifts[si].from_row as usize) <= base { cur = shifts[si].d_byte; si += 1; }
                    if cur == 0 && !(si < shifts.len() && (shifts[si].from_row as usize) < base + len) { continue; }
                    let (mut tmp, mut changed) = (cr.chunks[ci].rows, false);
                    for (off, r) in tmp[..len].iter_mut().enumerate() {
                        while si < shifts.len() && (shifts[si].from_row as usize) <= base + off { cur = shifts[si].d_byte; si += 1; }
                        if cur != 0 {
                            let Some(ns) = r.raw_start.checked_add_signed(cur) else { return false };
                            r.raw_start = ns;
                            changed = true;
                        }
                    }
                    if changed { replace_chunk(&mut cr.chunks[ci], tmp, len, &cr.lineage); }
                }
            }
        }
        true
    }

    fn strip_groups_to_fit(&mut self, limit: usize) {
        match self {
            Self::Flat(v, g) => {
                if v.capacity().saturating_mul(ROW_BYTES).saturating_add(g.heap_bytes()) > limit && !g.is_empty() {
                    *g = FlatGroups::empty();
                }
                if v.capacity() > v.len() && v.capacity().saturating_mul(ROW_BYTES) > limit { v.shrink_to_fit(); }
            }
            Self::Chunked(cr) => {
                let mut live = cr.chunks.capacity().saturating_mul(size_of::<Rc<RowChunk>>())
                    .saturating_add(lineage_box_bytes())
                    .saturating_add(cr.chunks.len().saturating_mul(row_chunk_box_bytes()))
                    .saturating_add(cr.group_bytes);
                for ch in cr.chunks.iter_mut().rev() {
                    if live <= limit { break; }
                    if let Some(m) = Rc::get_mut(ch) && let Some(gb) = m.groups.take() {
                        let b = gb.heap_bytes();
                        cr.group_bytes = cr.group_bytes.saturating_sub(b);
                        live = live.saturating_sub(b);
                    }
                }
            }
        }
    }

    /// Returns `true` when normalized `staged` is a non-empty, strictly disjoint prefix before
    /// `first_old_start` whose length is not a multiple of [`CHUNK_ROWS`], `merge_sorted` would stay
    /// on the chunked path without entering its pre-build trim/strip branch, and the minimum new
    /// chunk-pointer + [`RowChunk`] storage needed to keep `self.len()` rows exceeds the remaining
    /// scratch budget `row_budget - self.allocated_bytes()`.
    pub(super) fn misaligned_prefix_cannot_fit(
        &self,
        first_old_start: usize,
        staged: &StagedRows,
        row_budget: usize,
        max_bytes: usize,
    ) -> bool {
        let Self::Chunked(old) = self else { return false };
        let (old_len, staged_len) = (old.len, staged.len());
        if old_len == 0 || staged_len == 0 || staged_len.is_multiple_of(CHUNK_ROWS) {
            return false;
        }
        let last = staged.get(staged_len - 1);
        let last_start = last.raw_start as usize;
        let last_end = last_start.saturating_add(last.byte_len());
        if !(last_start < first_old_start && last_end <= first_old_start) {
            return false;
        }
        let max_chunked = if max_bytes >= CHUNK_MIN_BUDGET { max_chunked_rows(row_budget) } else { 0 };
        let raw_sum = old_len.saturating_add(staged_len);
        if max_chunked <= CHUNK_MIN_ROWS || raw_sum <= CHUNK_MIN_ROWS {
            return false;
        }
        let old_live = self.allocated_bytes();
        let target = raw_sum.min(max_chunked);
        if target < old_len {
            return false;
        }
        let ptr_bytes = target.div_ceil(CHUNK_ROWS).saturating_mul(size_of::<Rc<RowChunk>>());
        let est_req = ptr_bytes.saturating_add(PER_CHUNK_BYTES);
        // Exclude cases where `merge_sorted` could truncate or strip either input (releasing
        // group bytes into scratch or trimming `staged` to a multiple of `CHUNK_ROWS`).
        if old_live.saturating_add(staged.allocated_bytes()).saturating_add(est_req) > row_budget {
            return false;
        }
        let min_chunks = old_len.div_ceil(CHUNK_ROWS);
        let min_replacement = ptr_bytes.saturating_add(min_chunks.saturating_mul(row_chunk_box_bytes()));
        min_replacement > row_budget.saturating_sub(old_live)
    }

    pub(super) fn merge_sorted(&mut self, mut staged: StagedRows, row_budget: usize, max_bytes: usize) {
        let fixed = max_bytes.saturating_sub(row_budget);
        note_merge_peak(fixed.saturating_add(self.allocated_bytes()).saturating_add(staged.allocated_bytes()));
        staged.flush_slabs();
        let raw_sum = self.len().saturating_add(staged.len());
        let max_chunked = if max_bytes >= CHUNK_MIN_BUDGET { max_chunked_rows(row_budget) } else { 0 };
        let use_chunked = max_chunked > CHUNK_MIN_ROWS && raw_sum > CHUNK_MIN_ROWS && self.merged_row_count(&staged, CHUNK_MIN_ROWS + 1) > CHUNK_MIN_ROWS;
        let keep_old = |s: &StagedRows, j: usize, old_g: &[u16]| s.tag_is_keep(j) || (!s.tag_is_none(j) && !old_g.is_empty());
        if !use_chunked {
            let mut max_rows = row_budget / ROW_BYTES;
            if max_bytes >= CHUNK_MIN_BUDGET { max_rows = max_rows.min(CHUNK_MIN_ROWS); }
            if max_rows == 0 { *self = Self::empty(); return; }
            if self.is_empty() {
                let (rows, fg) = match staged {
                    StagedRows::Flat(mut rows, groups) => {
                        rows.truncate(max_rows);
                        if rows.capacity() > rows.len() { rows.shrink_to_fit(); }
                        let rb = rows.capacity().saturating_mul(ROW_BYTES);
                        let fg = FlatGroups::from_staged_packed(groups, rows.len(), row_budget.saturating_sub(rb), |gp| note_merge_peak(fixed.saturating_add(rb).saturating_add(gp)));
                        (rows, fg)
                    }
                    StagedRows::Slabs(sb) => from_slabs_to_flat(*sb, max_rows, row_budget, fixed),
                };
                *self = Self::Flat(rows, fg);
                return;
            }
            let mut target = self.merged_row_count(&staged, max_rows);
            let need = target.saturating_mul(ROW_BYTES);
            if self.allocated_bytes().saturating_add(staged.allocated_bytes()).saturating_add(need) > row_budget {
                if self.allocated_bytes() > row_budget { self.truncate_to_budget(row_budget, max_bytes); }
                staged.strip_words_to_fit(row_budget.saturating_sub(self.allocated_bytes()).saturating_sub(need));
                if self.allocated_bytes().saturating_add(staged.allocated_bytes()).saturating_add(need) > row_budget {
                    self.strip_groups_to_fit(row_budget.saturating_sub(staged.allocated_bytes()).saturating_sub(need));
                }
                staged.trim_to_bytes(row_budget.saturating_sub(self.allocated_bytes()));
                let avail_rows = row_budget.saturating_sub(self.allocated_bytes()).saturating_sub(staged.allocated_bytes()) / ROW_BYTES;
                if staged.is_empty() || avail_rows == 0 {
                    drop(staged);
                    note_merge_peak(fixed.saturating_add(self.allocated_bytes()));
                    return;
                }
                let full_target = self.merged_row_count(&staged, max_rows);
                target = full_target.min(avail_rows);
                if target == 0 || (target < full_target && target < self.len()) {
                    drop(staged);
                    note_merge_peak(fixed.saturating_add(self.allocated_bytes()));
                    return;
                }
            }
            let old_live = self.allocated_bytes();
            let mut merged = Vec::new();
            merged.reserve_exact(target);
            let rb = merged.capacity().saturating_mul(ROW_BYTES);
            let mut fgb = FlatGroupsBuilder::new(target, row_budget.saturating_sub(rb));
            note_merge_peak(fixed.saturating_add(old_live).saturating_add(staged.allocated_bytes()).saturating_add(rb));
            let push_fg = |fgb: &mut FlatGroupsBuilder, idx: usize, w: &[u16], s_live: usize| {
                let avail = row_budget.saturating_sub(old_live).saturating_sub(s_live).saturating_sub(rb);
                fgb.push_bounded(idx, w, avail);
                note_merge_peak(fixed.saturating_add(old_live).saturating_add(s_live).saturating_add(rb).saturating_add(fgb.heap_bytes()));
            };
            let (mut i, mut j) = (0usize, 0usize);
            while merged.len() < target && i < self.len() && j < staged.len() {
                let Some(o) = self.get(i) else { break };
                let (n, s_live) = (staged.get(j), staged.allocated_bytes());
                if o.end_u32() <= n.raw_start { push_fg(&mut fgb, merged.len(), self.row_groups(i), s_live); merged.push(o); i += 1; }
                else if o.raw_start == n.raw_start && o.byte_len() == n.byte_len() && keep_old(&staged, j, self.row_groups(i)) { push_fg(&mut fgb, merged.len(), self.row_groups(i), s_live); merged.push(n); i += 1; j += 1; staged.release_before(j); }
                else if o.raw_start < n.end_u32() { i += 1; }
                else { push_fg(&mut fgb, merged.len(), staged.row_words(j), s_live); merged.push(n); j += 1; staged.release_before(j); }
            }
            while merged.len() < target && let Some(o) = self.get(i) { push_fg(&mut fgb, merged.len(), self.row_groups(i), staged.allocated_bytes()); merged.push(o); i += 1; }
            while merged.len() < target && j < staged.len() { push_fg(&mut fgb, merged.len(), staged.row_words(j), staged.allocated_bytes()); merged.push(staged.get(j)); j += 1; staged.release_before(j); }
            if merged.capacity() > merged.len() { merged.shrink_to_fit(); }
            let (final_n, gb_final) = (merged.len(), row_budget.saturating_sub(merged.capacity().saturating_mul(ROW_BYTES)));
            *self = Self::Flat(merged, fgb.finish(final_n, gb_final));
            return;
        }
        let mut target = self.merged_row_count(&staged, max_chunked);
        if target == 0 { *self = Self::empty(); return; }
        let mut staged = match staged { StagedRows::Slabs(sb) if self.is_empty() => { *self = from_slabs_chunked(*sb, target, row_budget, fixed); return; } other => other };
        let ptr_sz = size_of::<Rc<RowChunk>>();
        let est_req = |this: &Self, t: usize| {
            let lin = if matches!(this, Self::Chunked(_)) { 0 } else { lineage_box_bytes() };
            let est_new = if matches!(this, Self::Chunked(_)) { PER_CHUNK_BYTES } else { this.len().div_ceil(CHUNK_ROWS).max(1).saturating_mul(row_chunk_box_bytes()) };
            lin.saturating_add(t.div_ceil(CHUNK_ROWS).saturating_mul(ptr_sz)).saturating_add(est_new.max(PER_CHUNK_BYTES))
        };
        if self.allocated_bytes().saturating_add(staged.allocated_bytes()).saturating_add(est_req(self, target)) > row_budget {
            if self.allocated_bytes() > row_budget { self.truncate_to_budget(row_budget, max_bytes); }
            let req = est_req(self, target);
            staged.strip_words_to_fit(row_budget.saturating_sub(self.allocated_bytes()).saturating_sub(req));
            if self.allocated_bytes().saturating_add(staged.allocated_bytes()).saturating_add(req) > row_budget {
                self.strip_groups_to_fit(row_budget.saturating_sub(staged.allocated_bytes()).saturating_sub(req));
            }
            let lin_new = if matches!(self, Self::Chunked(_)) { 0 } else { lineage_box_bytes() };
            let headroom = row_budget.saturating_sub(self.allocated_bytes()).saturating_sub(lin_new);
            if staged.allocated_bytes().saturating_add(PER_CHUNK_BYTES) > headroom {
                staged.trim_to_bytes(headroom.saturating_sub(PER_CHUNK_BYTES));
            }
            let ptr_avail = row_budget.saturating_sub(self.allocated_bytes()).saturating_sub(staged.allocated_bytes()).saturating_sub(lin_new);
            let max_ptr_chunks = ptr_avail.saturating_sub(row_chunk_box_bytes()) / ptr_sz;
            if staged.is_empty() || max_ptr_chunks == 0 || ptr_avail < PER_CHUNK_BYTES {
                drop(staged);
                note_merge_peak(fixed.saturating_add(self.allocated_bytes()));
                return;
            }
            let full_target = self.merged_row_count(&staged, max_chunked);
            target = full_target.min(max_ptr_chunks.saturating_mul(CHUNK_ROWS));
            if target == 0 || (target < full_target && target < self.len()) {
                drop(staged);
                note_merge_peak(fixed.saturating_add(self.allocated_bytes()));
                return;
            }
        }
        let old_live = self.allocated_bytes();
        let base_limit = row_budget.saturating_sub(old_live);
        let mut b = ChunkBuilder::new(self.lineage_or_new(), matches!(self, Self::Chunked(_)), target.div_ceil(CHUNK_ROWS), row_budget, max_bytes);
        b.note(base_limit.saturating_sub(staged.allocated_bytes()));
        let (mut i, mut j) = (0usize, 0usize);
        match self {
            Self::Flat(old, old_g) => {
                while !b.full && b.len < target && i < old.len() && j < staged.len() {
                    let (o, n, lim) = (old[i], staged.get(j), base_limit.saturating_sub(staged.allocated_bytes()));
                    if o.end_u32() <= n.raw_start { b.push_row(o, old_g.row_words(i), lim); i += 1; }
                    else if o.raw_start == n.raw_start && o.byte_len() == n.byte_len() && keep_old(&staged, j, old_g.row_words(i)) { b.push_row(n, old_g.row_words(i), lim); i += 1; j += 1; staged.release_before(j); }
                    else if o.raw_start < n.end_u32() { i += 1; }
                    else { b.push_row(n, staged.row_words(j), lim); j += 1; staged.release_before(j); }
                }
                let take = (target - b.len).min(old.len() - i);
                if !b.full && take > 0 { b.push_flat_range(old, old_g, i, i + take, base_limit.saturating_sub(staged.allocated_bytes())); }
            }
            Self::Chunked(old) => {
                while !b.full && b.len < target && i < old.len && j < staged.len() {
                    let (ci, off, lim) = (i / CHUNK_ROWS, i % CHUNK_ROWS, base_limit.saturating_sub(staged.allocated_bytes()));
                    let chunk = &old.chunks[ci];
                    let clen = chunk.len as usize;
                    if off == 0 && b.tail_len == 0 && clen <= target - b.len && (clen == CHUNK_ROWS || i + clen == old.len) {
                        let (mut new_rows, mut jj, mut ok, mut changed) = (chunk.rows, j, true, false);
                        for (ri, &o) in chunk.as_slice().iter().enumerate() {
                            if jj < staged.len() {
                                let nr = staged.get(jj);
                                if nr.raw_start == o.raw_start && nr.byte_len() == o.byte_len() && keep_old(&staged, jj, chunk.row_groups(ri)) {
                                    new_rows[ri] = nr; jj += 1; changed |= !nr.bits_eq(o); continue;
                                }
                                if nr.raw_start < o.end_u32() { ok = false; break; }
                            }
                            new_rows[ri] = o;
                        }
                        if ok && (clen == CHUNK_ROWS || jj == staged.len()) {
                            if changed { b.push_replaced_chunk(new_rows, chunk.len, chunk.groups.as_ref(), lim); } else { b.push_whole_chunk(chunk, lim); }
                            (i, j) = (i + clen, jj);
                            staged.release_before(j);
                            continue;
                        }
                    }
                    let (o, n) = (chunk.rows[off], staged.get(j));
                    if o.end_u32() <= n.raw_start { b.push_row(o, chunk.row_groups(off), lim); i += 1; }
                    else if o.raw_start == n.raw_start && o.byte_len() == n.byte_len() && keep_old(&staged, j, chunk.row_groups(off)) { b.push_row(n, chunk.row_groups(off), lim); i += 1; j += 1; staged.release_before(j); }
                    else if o.raw_start < n.end_u32() { i += 1; }
                    else { b.push_row(n, staged.row_words(j), lim); j += 1; staged.release_before(j); }
                }
                let take = (target - b.len).min(old.len - i);
                if !b.full && take > 0 { b.push_chunked_range(old, i, i + take, true, base_limit.saturating_sub(staged.allocated_bytes())); }
            }
        }
        let end = j + (target - b.len).min(staged.len() - j);
        if !b.full && end > j { b.push_staged_range(&mut staged, j, end, true, base_limit); }
        let res = b.finish(base_limit.saturating_sub(staged.allocated_bytes()));
        if !res.is_empty() && (res.len() == target || res.len() >= self.len()) { *self = res; }
    }

    pub(super) fn plan_splice_budget(&self, kept_rows: usize, ins_len: usize, row_data_budget: usize, max_bytes: usize) -> (usize, usize) {
        let cur_gb = match self { Self::Flat(_, g) => g.heap_bytes(), Self::Chunked(cr) => cr.group_bytes };
        let max_chunked = if max_bytes >= CHUNK_MIN_BUDGET { max_chunked_rows(row_data_budget) } else { 0 };
        let cur_flat = match self { Self::Flat(v, _) => v.capacity().saturating_mul(ROW_BYTES), Self::Chunked(_) => 0 };
        if !should_chunk(kept_rows.saturating_add(ins_len), max_bytes) || max_chunked <= CHUNK_MIN_ROWS {
            let mut flat_cap = row_data_budget / ROW_BYTES;
            if max_bytes >= CHUNK_MIN_BUDGET { flat_cap = flat_cap.min(CHUNK_MIN_ROWS); }
            let allowed = ins_len.min(flat_cap.saturating_sub(kept_rows));
            let base = cur_flat.max(kept_rows.saturating_add(allowed).saturating_mul(ROW_BYTES));
            return (allowed, base.saturating_add(cur_gb).min(row_data_budget.max(base)));
        }
        let allowed = ins_len.min(max_chunked.saturating_sub(kept_rows));
        let total = kept_rows.saturating_add(allowed);
        if total <= CHUNK_MIN_ROWS {
            let base = cur_flat.max(total.saturating_mul(ROW_BYTES));
            return (allowed, base.saturating_add(cur_gb).min(row_data_budget.max(base)));
        }
        let cur_ptr = match self { Self::Chunked(_) => self.pointer_vec_bytes(), Self::Flat(_, _) => 0 };
        let retained = lineage_box_bytes().saturating_add(cur_ptr).saturating_add(total.div_ceil(CHUNK_ROWS).saturating_mul(row_chunk_box_bytes()));
        let base = chunked_bytes_for(total).max(retained);
        (allowed, base.saturating_add(cur_gb).min(row_data_budget.max(base)))
    }

    fn replace_same_len(&mut self, r_lo: usize, new_rows: &StagedRows, row_budget: usize) {
        let ins = new_rows.len();
        match self {
            Self::Flat(v, g) => {
                for off in 0..ins { v[r_lo + off] = new_rows.get(off); }
                if (0..ins).any(|j| !new_rows.tag_is_keep(j) && (!new_rows.tag_is_none(j) || !g.is_empty())) {
                    let gb = row_budget.saturating_sub(v.capacity().saturating_mul(ROW_BYTES));
                    let rebuilt = FlatGroups::from_rows_exact(v.len(), |i| if i >= r_lo && i < r_lo + ins {
                        let j = i - r_lo;
                        if new_rows.tag_is_keep(j) { g.row_words(i) } else { new_rows.row_words(j) }
                    } else { g.row_words(i) }, gb);
                    *g = rebuilt;
                }
            }
            Self::Chunked(cr) => {
                let (end, base) = (r_lo + ins, lineage_box_bytes().saturating_add(cr.chunks.capacity().saturating_mul(size_of::<Rc<RowChunk>>())).saturating_add(cr.chunks.len().saturating_mul(row_chunk_box_bytes())));
                for ci in (r_lo / CHUNK_ROWS)..=((end - 1) / CHUNK_ROWS) {
                    let (chunk_start, clen, had_gb) = (ci * CHUNK_ROWS, cr.chunks[ci].len as usize, cr.chunks[ci].groups.is_some());
                    let (lo_ri, hi_ri, mut rows, mut changed) = (r_lo.saturating_sub(chunk_start), (end - chunk_start).min(clen), cr.chunks[ci].rows, false);
                    for ri in lo_ri..hi_ri {
                        let j = chunk_start + ri - r_lo;
                        rows[ri] = new_rows.get(j);
                        if !new_rows.tag_is_keep(j) && (had_gb || !new_rows.tag_is_none(j)) { changed = true; }
                    }
                    if !changed { replace_chunk(&mut cr.chunks[ci], rows, clen, &cr.lineage); continue; }
                    let (mut offs, mut words) = ([0u16; CHUNK_ROWS + 1], Vec::new());
                    for ri in 0..clen {
                        let w = if ri >= lo_ri && ri < hi_ri { let j = chunk_start + ri - r_lo; if new_rows.tag_is_keep(j) { cr.chunks[ci].row_groups(ri) } else { new_rows.row_words(j) } } else { cr.chunks[ci].row_groups(ri) };
                        words.extend_from_slice(w);
                        offs[ri + 1] = words.len() as u16;
                    }
                    let other_gb = cr.group_bytes.saturating_sub(cr.chunks[ci].group_bytes());
                    let (new_groups, new_gb) = alloc_groups_vec(offs, clen, words, row_budget.saturating_sub(base.saturating_add(other_gb)), &cr.lineage);
                    cr.group_bytes = other_gb.saturating_add(new_gb);
                    if let Some(chunk) = Rc::get_mut(&mut cr.chunks[ci]) { chunk.rows[..clen].copy_from_slice(&rows[..clen]); chunk.groups = new_groups; }
                    else { cr.chunks[ci] = RowChunk::alloc(rows, clen as u8, new_groups, &cr.lineage); }
                }
            }
        }
    }

    pub(super) fn splice_rows(&mut self, r_lo: usize, r_hi: usize, mut new_rows: StagedRows, row_budget: usize, max_bytes: usize) {
        new_rows.flush_slabs();
        let ins = new_rows.len();
        if r_lo == r_hi && ins == 0 && !matches!(self, Self::Chunked(cr) if cr.len <= CHUNK_MIN_ROWS) { return; }
        let new_len = self.len() - (r_hi - r_lo) + ins;
        if new_len == 0 { *self = Self::empty(); return; }
        let want_chunked = should_chunk(new_len, max_bytes);
        if r_hi - r_lo == ins && ins > 0 && want_chunked == matches!(self, Self::Chunked(_)) { self.replace_same_len(r_lo, &new_rows, row_budget); return; }
        if !want_chunked {
            if let Self::Flat(v, g) = self {
                let (had_g, new_has_g) = (!g.is_empty(), new_rows.has_group_words());
                let old_g = if had_g || new_has_g { std::mem::take(g) } else { FlatGroups::empty() };
                if r_lo != r_hi || ins != 0 {
                    if new_len > v.capacity() { v.reserve_exact(new_len - v.len()); }
                    v.splice(r_lo..r_hi, (0..ins).map(|j| new_rows.get(j)));
                }
                if had_g || new_has_g {
                    let gb = row_budget.saturating_sub(v.capacity().saturating_mul(ROW_BYTES));
                    *g = FlatGroups::from_rows_exact(v.len(), |i| if i < r_lo { old_g.row_words(i) } else if i < r_lo + ins { new_rows.row_words(i - r_lo) } else { old_g.row_words(r_hi + i - r_lo - ins) }, gb);
                }
                return;
            }
            let keep = new_len.min(row_budget / ROW_BYTES);
            if keep == 0 { *self = Self::empty(); return; }
            let mut flat = Vec::new();
            flat.reserve_exact(keep);
            let gb = row_budget.saturating_sub(flat.capacity().saturating_mul(ROW_BYTES));
            let mut fg = FlatGroupsBuilder::new(keep, gb);
            if let Self::Chunked(old) = self {
                for i in 0..r_lo.min(keep) { fg.push(flat.len(), old.row_groups(i)); flat.push(old.get_at(i)); }
                for j in 0..ins.min(keep - flat.len()) { fg.push(flat.len(), new_rows.row_words(j)); flat.push(new_rows.get(j)); new_rows.release_before(j + 1); }
                for off in 0..(old.len - r_hi).min(keep - flat.len()) { let i = r_hi + off; fg.push(flat.len(), old.row_groups(i)); flat.push(old.get_at(i)); }
            }
            let n = flat.len();
            *self = Self::Flat(flat, fg.finish(n, gb));
            return;
        }
        let mut b = ChunkBuilder::new(self.lineage_or_new(), matches!(self, Self::Chunked(_)), new_len.div_ceil(CHUNK_ROWS), row_budget, 0);
        let (lim, s_lim) = (row_budget, row_budget.saturating_add(new_rows.allocated_bytes()));
        match self {
            Self::Flat(old, old_g) => { b.push_flat_range(old, old_g, 0, r_lo, lim); b.push_staged_range(&mut new_rows, 0, ins, r_hi == old.len(), s_lim); b.push_flat_range(old, old_g, r_hi, old.len(), lim); }
            Self::Chunked(old) => { b.push_chunked_range(old, 0, r_lo, ins == 0 && r_hi == old.len, lim); b.push_staged_range(&mut new_rows, 0, ins, r_hi == old.len, s_lim); b.push_chunked_range(old, r_hi, old.len, true, lim); }
        }
        *self = b.finish(lim);
    }

    pub(super) fn truncate_to_budget(&mut self, row_budget: usize, max_bytes: usize) {
        match self {
            Self::Flat(v, g) => {
                let max_rows = row_budget / ROW_BYTES;
                if v.len() > max_rows { v.truncate(max_rows); *g = FlatGroups::empty(); }
                if v.capacity().saturating_mul(ROW_BYTES).saturating_add(g.heap_bytes()) > row_budget { v.shrink_to_fit(); g.shrink_to_fit(); }
                if v.capacity().saturating_mul(ROW_BYTES).saturating_add(g.heap_bytes()) > row_budget {
                    let r = FlatGroups::from_rows_exact(v.len(), |i| g.row_words(i), row_budget.saturating_sub(v.capacity().saturating_mul(ROW_BYTES))); *g = r;
                }
            }
            Self::Chunked(cr) if max_bytes < CHUNK_MIN_BUDGET => *self = downgrade_to_flat(cr, cr.len.min(row_budget / ROW_BYTES), row_budget),
            Self::Chunked(cr) => {
                let max_chunks = max_chunks_for(row_budget);
                if max_chunks == 0 { *self = Self::empty(); return; }
                if cr.chunks.len() > max_chunks { cr.chunks.truncate(max_chunks); cr.len = cr.chunks.len() * CHUNK_ROWS; cr.recompute_group_bytes(); }
                if cr.len <= CHUNK_MIN_ROWS { *self = downgrade_to_flat(cr, cr.len, row_budget); return; }
                if cr.chunks.capacity() > cr.chunks.len() { cr.chunks.shrink_to_fit(); }
                let base = lineage_box_bytes().saturating_add(cr.chunks.capacity().saturating_mul(size_of::<Rc<RowChunk>>())).saturating_add(cr.chunks.len().saturating_mul(row_chunk_box_bytes()));
                let target_gb = row_budget.saturating_sub(base);
                for ch in cr.chunks.iter_mut().rev() {
                    if cr.group_bytes <= target_gb { break; }
                    let gb_bytes = ch.group_bytes();
                    if gb_bytes == 0 { continue; }
                    if let Some(m) = Rc::get_mut(ch) { m.groups = None; } else { *ch = RowChunk::alloc(ch.rows, ch.len, None, &cr.lineage); }
                    cr.group_bytes = cr.group_bytes.saturating_sub(gb_bytes);
                }
            }
        }
    }

    #[inline] pub(super) fn is_chunked(&self) -> bool { matches!(self, Self::Chunked(_)) }
    #[cfg(test)] #[inline] pub(super) fn lineage_live_bytes(&self) -> Option<usize> { match self { Self::Chunked(cr) => Some(cr.lineage.live_bytes()), Self::Flat(_, _) => None } }
    #[cfg(test)] #[inline] pub(super) fn lineage_weak(&self) -> Option<Weak<dyn Any>> { match self { Self::Chunked(cr) => Some(Rc::downgrade(&cr.lineage) as Weak<dyn Any>), Self::Flat(_, _) => None } }
    #[cfg(test)] #[inline] pub(super) fn reserve(&mut self, extra_rows: usize) { match self { Self::Flat(v, _) => v.reserve(extra_rows), Self::Chunked(cr) => cr.chunks.reserve(extra_rows.div_ceil(CHUNK_ROWS)) } }
    #[cfg(test)] #[inline] pub(super) fn capacity(&self) -> usize { match self { Self::Flat(v, _) => v.capacity(), Self::Chunked(cr) => cr.chunks.capacity().saturating_mul(CHUNK_ROWS) } }

    #[cfg(test)] pub(super) fn gauge_bytes(&self) -> usize { match self { Self::Flat(_, _) => 0, Self::Chunked(cr) => cr.chunks.iter().fold(cr.lineage.header_lease_bytes(), |a, c| a.saturating_add(c.lease.bytes()).saturating_add(c.groups.as_ref().map_or(0, |g| g.lease_bytes()))) } }
    #[cfg(test)] pub(super) fn group_block_count(&self) -> usize { match self { Self::Flat(_, _) => 0, Self::Chunked(cr) => cr.chunks.iter().filter(|c| c.groups.is_some()).count() } }
    #[cfg(test)] pub(super) fn collect_gauge_bytes(&self, sl: &mut rune_core::fx::FxHashSet<usize>, sc: &mut rune_core::fx::FxHashSet<usize>, sg: &mut rune_core::fx::FxHashSet<usize>, total: &mut usize) {
        if let Self::Chunked(cr) = self {
            if sl.insert(Rc::as_ptr(&cr.lineage).addr()) { *total = total.saturating_add(cr.lineage.header_lease_bytes()); }
            for c in &cr.chunks {
                if sc.insert(Rc::as_ptr(c).addr()) { *total = total.saturating_add(c.lease.bytes()); }
                if let Some(gb) = c.groups.as_ref() && sg.insert(Rc::as_ptr(gb).addr()) { *total = total.saturating_add(gb.lease_bytes()); }
            }
        }
    }
    #[cfg(test)] pub(super) fn shared_chunk_count(&self, other: &Self) -> usize {
        let (Self::Chunked(a), Self::Chunked(b)) = (self, other) else { return 0 };
        let set: rune_core::fx::FxHashSet<usize> = a.chunks.iter().map(|c| Rc::as_ptr(c).addr()).collect();
        let mut seen = rune_core::fx::FxHashSet::default();
        b.chunks.iter().filter(|c| { let p = Rc::as_ptr(c).addr(); set.contains(&p) && seen.insert(p) }).count()
    }
    #[cfg(test)] pub(super) fn shared_group_block_count(&self, other: &Self) -> usize {
        let (Self::Chunked(a), Self::Chunked(b)) = (self, other) else { return 0 };
        let set: rune_core::fx::FxHashSet<usize> = a.chunks.iter().filter_map(|c| c.groups.as_ref().map(|g| Rc::as_ptr(g).addr())).collect();
        let mut seen = rune_core::fx::FxHashSet::default();
        b.chunks.iter().filter_map(|c| c.groups.as_ref()).filter(|g| { let p = Rc::as_ptr(g).addr(); set.contains(&p) && seen.insert(p) }).count()
    }
}

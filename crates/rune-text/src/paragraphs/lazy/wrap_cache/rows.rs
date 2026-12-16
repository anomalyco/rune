//! Persistent 16-row copy-on-write storage and shared `WrapLineage` accounting for
//! [`super::FixedWrapCache`] (`Part of #7351`).

#![forbid(unsafe_code)]

#[cfg(test)]
use std::any::Any;
use std::cell::Cell;
use std::cmp::Ordering;
use std::rc::Rc;
#[cfg(test)]
use std::rc::Weak;

use crate::layout::cache::CacheLease;

use super::mutate::splice_exact;
use super::{FixedWrapRow, WrapShiftSpan};

const CHUNK_ROWS: usize = 16;
const CHUNK_MIN_ROWS: usize = 512;
const CHUNK_MIN_BUDGET: usize = 64 * 1024;
const ROW_BYTES: usize = size_of::<FixedWrapRow>();

/// Shared accounting root for a lineage of copy-on-write [`ChunkedRows`] siblings.
struct WrapLineage {
    live_bytes: Cell<usize>,
    #[cfg_attr(not(test), allow(dead_code))]
    lease: CacheLease,
}

#[inline]
const fn lineage_box_bytes() -> usize {
    (2 * size_of::<usize>()).saturating_add(size_of::<WrapLineage>())
}

impl WrapLineage {
    fn new() -> Rc<Self> {
        let base = lineage_box_bytes();
        let mut lease = CacheLease::default();
        lease.set(base);
        Rc::new(Self { live_bytes: Cell::new(base), lease })
    }

    #[inline] fn add(&self, delta: usize) { self.live_bytes.set(self.live_bytes.get().saturating_add(delta)); }
    #[cfg(test)] #[inline] fn live_bytes(&self) -> usize { self.live_bytes.get() }

    #[inline]
    fn sub(&self, delta: usize) {
        let cur = self.live_bytes.get();
        debug_assert!(cur >= delta, "WrapLineage live_bytes underflow: cur={cur}, delta={delta}");
        self.live_bytes.set(cur.saturating_sub(delta));
    }

    #[cfg(test)]
    #[inline]
    fn header_lease_bytes(&self) -> usize { self.lease.bytes() }
}

/// Fixed-capacity immutable-when-shared page of up to [`CHUNK_ROWS`] cached wrap rows.
struct RowChunk {
    rows: [FixedWrapRow; CHUNK_ROWS],
    lineage: Rc<WrapLineage>,
    #[cfg_attr(not(test), allow(dead_code))]
    lease: CacheLease,
    len: u8,
}

#[inline]
const fn row_chunk_box_bytes() -> usize {
    (2 * size_of::<usize>()).saturating_add(size_of::<RowChunk>())
}

const PER_CHUNK_BYTES: usize = size_of::<Rc<RowChunk>>().saturating_add(row_chunk_box_bytes());

impl RowChunk {
    fn alloc(rows: [FixedWrapRow; CHUNK_ROWS], len: u8, lineage: &Rc<WrapLineage>) -> Rc<Self> {
        debug_assert!(len > 0 && (len as usize) <= CHUNK_ROWS);
        let bytes = row_chunk_box_bytes();
        let mut lease = CacheLease::default();
        lease.set(bytes);
        lineage.add(bytes);
        Rc::new(Self { rows, lineage: Rc::clone(lineage), lease, len })
    }

    fn from_slice(slice: &[FixedWrapRow], lineage: &Rc<WrapLineage>) -> Rc<Self> {
        debug_assert!(!slice.is_empty() && slice.len() <= CHUNK_ROWS);
        let mut rows = [FixedWrapRow::ZERO; CHUNK_ROWS];
        rows[..slice.len()].copy_from_slice(slice);
        Self::alloc(rows, slice.len() as u8, lineage)
    }

    #[inline] fn as_slice(&self) -> &[FixedWrapRow] { &self.rows[..self.len as usize] }
}

impl Drop for RowChunk {
    fn drop(&mut self) { self.lineage.sub(row_chunk_box_bytes()); }
}

#[inline]
fn replace_chunk(slot: &mut Rc<RowChunk>, rows: [FixedWrapRow; CHUNK_ROWS], len: usize, lineage: &Rc<WrapLineage>) {
    if let Some(chunk) = Rc::get_mut(slot) {
        chunk.rows[..len].copy_from_slice(&rows[..len]);
    } else {
        *slot = RowChunk::alloc(rows, len as u8, lineage);
    }
}

#[inline]
fn shift_u32(raw: u32, delta: isize) -> Option<u32> {
    (raw as usize).checked_add_signed(delta).and_then(|v| u32::try_from(v).ok())
}

/// Uniform-page persistent row vector (`chunks[0..n-1]` hold [`CHUNK_ROWS`]; final holds `1..=16`).
pub(super) struct ChunkedRows {
    chunks: Vec<Rc<RowChunk>>,
    len: usize,
    lineage: Rc<WrapLineage>,
    accounted_own: usize,
}

impl Drop for ChunkedRows {
    fn drop(&mut self) {
        if self.accounted_own != 0 {
            self.lineage.sub(self.accounted_own);
        }
    }
}

impl ChunkedRows {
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
#[inline] const fn should_chunk(rows: usize, max_bytes: usize) -> bool { max_bytes >= CHUNK_MIN_BUDGET && rows > CHUNK_MIN_ROWS }

fn downgrade_to_flat(cr: &ChunkedRows, keep: usize) -> RowStorage {
    if keep == 0 { return RowStorage::empty(); }
    let mut flat = Vec::new();
    flat.reserve_exact(keep);
    push_chunked_to_vec(cr, 0, keep, &mut flat);
    RowStorage::Flat(flat)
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

struct ChunkBuilder {
    chunks: Vec<Rc<RowChunk>>,
    tail: [FixedWrapRow; CHUNK_ROWS],
    tail_len: usize,
    len: usize,
    lineage: Rc<WrapLineage>,
}

impl ChunkBuilder {
    fn new(lineage: Rc<WrapLineage>, max_chunks: usize) -> Self {
        let mut chunks = Vec::new();
        chunks.reserve_exact(max_chunks);
        Self { chunks, tail: [FixedWrapRow::ZERO; CHUNK_ROWS], tail_len: 0, len: 0, lineage }
    }

    #[inline]
    fn push_row(&mut self, row: FixedWrapRow) {
        self.tail[self.tail_len] = row;
        self.tail_len += 1;
        self.len += 1;
        if self.tail_len == CHUNK_ROWS { self.flush(); }
    }

    fn push_slice(&mut self, mut slice: &[FixedWrapRow]) {
        while !slice.is_empty() {
            if self.tail_len == 0 && slice.len() >= CHUNK_ROWS {
                self.chunks.push(RowChunk::from_slice(&slice[..CHUNK_ROWS], &self.lineage));
                self.len += CHUNK_ROWS;
                slice = &slice[CHUNK_ROWS..];
                continue;
            }
            let take = (CHUNK_ROWS - self.tail_len).min(slice.len());
            self.tail[self.tail_len..self.tail_len + take].copy_from_slice(&slice[..take]);
            self.tail_len += take;
            self.len += take;
            slice = &slice[take..];
            if self.tail_len == CHUNK_ROWS { self.flush(); }
        }
    }

    fn push_chunked_range(&mut self, src: &ChunkedRows, mut lo: usize, hi: usize, is_final: bool) {
        while lo < hi {
            let (ci, off) = (lo / CHUNK_ROWS, lo % CHUNK_ROWS);
            let chunk = &src.chunks[ci];
            let clen = chunk.len as usize;
            let take = (clen - off).min(hi - lo);
            if off == 0 && take == clen && self.tail_len == 0 && (clen == CHUNK_ROWS || is_final) {
                self.chunks.push(Rc::clone(chunk));
                self.len += clen;
            } else {
                self.push_slice(&chunk.rows[off..off + take]);
            }
            lo += take;
        }
    }

    fn flush(&mut self) {
        if self.tail_len > 0 {
            self.chunks.push(RowChunk::from_slice(&self.tail[..self.tail_len], &self.lineage));
            self.tail_len = 0;
        }
    }

    fn finish(mut self) -> RowStorage {
        self.flush();
        if self.len == 0 { return RowStorage::empty(); }
        if self.chunks.capacity() > self.chunks.len() { self.chunks.shrink_to_fit(); }
        RowStorage::Chunked(ChunkedRows { chunks: self.chunks, len: self.len, lineage: self.lineage, accounted_own: 0 })
    }
}

/// Inline `Vec` for small or tight-cap caches; persistent 16-row `Rc<RowChunk>` pages once above
/// [`CHUNK_MIN_ROWS`] under `>= 64 KiB` budgets.
pub(super) enum RowStorage {
    Flat(Vec<FixedWrapRow>),
    Chunked(ChunkedRows),
}

impl RowStorage {
    #[inline] pub(super) const fn empty() -> Self { Self::Flat(Vec::new()) }
    #[inline] pub(super) fn is_empty(&self) -> bool { self.len() == 0 }
    #[inline] pub(super) fn len(&self) -> usize { match self { Self::Flat(v) => v.len(), Self::Chunked(cr) => cr.len } }
    #[inline] pub(super) fn last(&self) -> Option<FixedWrapRow> { self.len().checked_sub(1).and_then(|i| self.get(i)) }
    #[inline] pub(super) fn allocated_bytes(&self) -> usize { self.pointer_vec_bytes().saturating_add(self.external_chunk_bytes()) }
    #[inline] pub(super) fn sync_lineage_own(&mut self, own: usize) { if let Self::Chunked(cr) = self { cr.sync_own(own); } }
    #[inline] pub(super) fn shrink_to_fit(&mut self) { match self { Self::Flat(v) => v.shrink_to_fit(), Self::Chunked(cr) => cr.chunks.shrink_to_fit() } }

    fn merged_row_count(&self, staged: &[FixedWrapRow], limit: usize) -> usize {
        let (mut i, mut j, mut count) = (0usize, 0usize, 0usize);
        while count < limit && i < self.len() && j < staged.len() {
            let Some(o) = self.get(i) else { break };
            let n = staged[j];
            if o.end_u32() <= n.raw_start { count += 1; i += 1; }
            else if o.raw_start < n.end_u32() { i += 1; }
            else { count += 1; j += 1; }
        }
        count.saturating_add(self.len() - i).saturating_add(staged.len() - j).min(limit)
    }

    #[inline]
    fn lineage_or_new(&self) -> Rc<WrapLineage> {
        match self { Self::Chunked(cr) => Rc::clone(&cr.lineage), Self::Flat(_) => WrapLineage::new() }
    }

    #[inline]
    pub(super) fn get(&self, idx: usize) -> Option<FixedWrapRow> {
        match self {
            Self::Flat(v) => v.get(idx).copied(),
            Self::Chunked(cr) => (idx < cr.len).then(|| cr.chunks[idx / CHUNK_ROWS].rows[idx % CHUNK_ROWS]),
        }
    }

    #[inline]
    pub(super) fn set(&mut self, idx: usize, row: FixedWrapRow) {
        match self {
            Self::Flat(v) => v[idx] = row,
            Self::Chunked(cr) => {
                debug_assert!(idx < cr.len);
                let (ci, ri) = (idx / CHUNK_ROWS, idx % CHUNK_ROWS);
                if let Some(chunk) = Rc::get_mut(&mut cr.chunks[ci]) {
                    chunk.rows[ri] = row;
                } else {
                    let mut rows = cr.chunks[ci].rows;
                    rows[ri] = row;
                    cr.chunks[ci] = RowChunk::alloc(rows, cr.chunks[ci].len, &cr.lineage);
                }
            }
        }
    }

    #[inline]
    pub(super) fn pointer_vec_bytes(&self) -> usize {
        match self {
            Self::Flat(v) => v.capacity().saturating_mul(ROW_BYTES),
            Self::Chunked(cr) => cr.chunks.capacity().saturating_mul(size_of::<Rc<RowChunk>>()),
        }
    }

    #[inline]
    pub(super) fn external_chunk_bytes(&self) -> usize {
        match self {
            Self::Flat(_) => 0,
            Self::Chunked(cr) => lineage_box_bytes().saturating_add(cr.chunks.len().saturating_mul(row_chunk_box_bytes())),
        }
    }

    #[inline]
    pub(super) fn visit_allocs(&self, mut f: impl FnMut(usize, usize)) {
        if let Self::Chunked(cr) = self {
            f(Rc::as_ptr(&cr.lineage).addr(), lineage_box_bytes());
            let chunk_bytes = row_chunk_box_bytes();
            for ch in &cr.chunks {
                f(Rc::as_ptr(ch).addr(), chunk_bytes);
            }
        }
    }

    pub(super) fn clone_cow(&self) -> Self {
        match self {
            Self::Flat(v) => Self::Flat(v.clone()),
            Self::Chunked(cr) => {
                let mut chunks = Vec::new();
                chunks.reserve_exact(cr.chunks.len());
                chunks.extend(cr.chunks.iter().map(Rc::clone));
                Self::Chunked(ChunkedRows { chunks, len: cr.len, lineage: Rc::clone(&cr.lineage), accounted_own: 0 })
            }
        }
    }

    /// Returns the absolute index in `start..=self.len()` of the first row where `pred` is `false`.
    pub(super) fn partition_point_from(&self, start: usize, mut pred: impl FnMut(FixedWrapRow) -> bool) -> usize {
        match self {
            Self::Flat(v) => {
                let s = start.min(v.len());
                s + v[s..].partition_point(|&r| pred(r))
            }
            Self::Chunked(cr) => {
                if start >= cr.len { return cr.len; }
                let (first_ci, first_off) = (start / CHUNK_ROWS, start % CHUNK_ROWS);
                let first = cr.chunks[first_ci].as_slice();
                if !pred(first[first.len() - 1]) {
                    return start + first[first_off..].partition_point(|&r| pred(r));
                }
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
            Self::Flat(v) => {
                for r in v.get_mut(from_idx..).into_iter().flatten() {
                    let Some(ns) = shift_u32(r.raw_start, delta) else { return false };
                    r.raw_start = ns;
                }
                true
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
                true
            }
        }
    }

    pub(super) fn apply_shifts(&mut self, shifts: &[WrapShiftSpan]) -> bool {
        if shifts.is_empty() { return true; }
        let (mut si, mut cur) = (0usize, 0i32);
        match self {
            Self::Flat(v) => {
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
                    let mut tmp = cr.chunks[ci].rows;
                    let mut changed = false;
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

    pub(super) fn merge_sorted(&mut self, mut staged: Vec<FixedWrapRow>, row_budget: usize, max_bytes: usize) {
        let raw_sum = self.len().saturating_add(staged.len());
        let max_chunked = if max_bytes >= CHUNK_MIN_BUDGET { max_chunked_rows(row_budget) } else { 0 };
        let use_chunked = max_chunked > CHUNK_MIN_ROWS
            && raw_sum > CHUNK_MIN_ROWS
            && self.merged_row_count(&staged, CHUNK_MIN_ROWS + 1) > CHUNK_MIN_ROWS;
        if !use_chunked {
            let mut max_rows = row_budget / ROW_BYTES;
            if max_bytes >= CHUNK_MIN_BUDGET { max_rows = max_rows.min(CHUNK_MIN_ROWS); }
            if max_rows == 0 { *self = Self::empty(); return; }
            if self.is_empty() {
                staged.truncate(max_rows);
                if staged.capacity() > staged.len() { staged.shrink_to_fit(); }
                *self = Self::Flat(staged);
                return;
            }
            let target = self.len().saturating_add(staged.len()).min(max_rows);
            let mut merged = Vec::new();
            merged.reserve_exact(target);
            let (mut i, mut j) = (0usize, 0usize);
            while merged.len() < target && i < self.len() && j < staged.len() {
                let Some(o) = self.get(i) else { break };
                let n = staged[j];
                if o.end_u32() <= n.raw_start { merged.push(o); i += 1; }
                else if o.raw_start < n.end_u32() { i += 1; }
                else { merged.push(n); j += 1; }
            }
            while merged.len() < target && let Some(o) = self.get(i) { merged.push(o); i += 1; }
            let take = (target - merged.len()).min(staged.len() - j);
            if take > 0 { merged.extend_from_slice(&staged[j..j + take]); }
            if merged.capacity() > merged.len() { merged.shrink_to_fit(); }
            *self = Self::Flat(merged);
            return;
        }
        let max_rows = max_chunked_rows(row_budget);
        if max_rows == 0 { *self = Self::empty(); return; }
        let target = self.len().saturating_add(staged.len()).min(max_rows);
        let mut b = ChunkBuilder::new(self.lineage_or_new(), target.div_ceil(CHUNK_ROWS));
        let (mut i, mut j) = (0usize, 0usize);
        match self {
            Self::Flat(old) => {
                while b.len < target && i < old.len() && j < staged.len() {
                    let (o, n) = (old[i], staged[j]);
                    if o.end_u32() <= n.raw_start { b.push_row(o); i += 1; }
                    else if o.raw_start < n.end_u32() { i += 1; }
                    else { b.push_row(n); j += 1; }
                }
                let take = (target - b.len).min(old.len() - i);
                if take > 0 { b.push_slice(&old[i..i + take]); }
            }
            Self::Chunked(old) => {
                while b.len < target && i < old.len && j < staged.len() {
                    let (ci, off) = (i / CHUNK_ROWS, i % CHUNK_ROWS);
                    let chunk = &old.chunks[ci];
                    let (clen, n) = (chunk.len as usize, staged[j]);
                    if off == 0 && clen <= target - b.len && chunk.rows[clen - 1].end_u32() <= n.raw_start {
                        if b.tail_len == 0 && clen == CHUNK_ROWS {
                            b.chunks.push(Rc::clone(chunk));
                            b.len += CHUNK_ROWS;
                        } else {
                            b.push_slice(&chunk.rows[..clen]);
                        }
                        i += clen;
                        continue;
                    }
                    let o = chunk.rows[off];
                    if o.end_u32() <= n.raw_start { b.push_row(o); i += 1; }
                    else if o.raw_start < n.end_u32() { i += 1; }
                    else { b.push_row(n); j += 1; }
                }
                let take = (target - b.len).min(old.len - i);
                if take > 0 { b.push_chunked_range(old, i, i + take, true); }
            }
        }
        let take = (target - b.len).min(staged.len() - j);
        if take > 0 { b.push_slice(&staged[j..j + take]); }
        *self = b.finish();
    }

    pub(super) fn plan_splice_budget(
        &self, kept_rows: usize, ins_len: usize, row_data_budget: usize, max_bytes: usize,
    ) -> (usize, usize) {
        let max_chunked = if max_bytes >= CHUNK_MIN_BUDGET { max_chunked_rows(row_data_budget) } else { 0 };
        let cur_flat = match self { Self::Flat(v) => v.capacity().saturating_mul(ROW_BYTES), Self::Chunked(_) => 0 };
        if !should_chunk(kept_rows.saturating_add(ins_len), max_bytes) || max_chunked <= CHUNK_MIN_ROWS {
            let mut flat_cap = row_data_budget / ROW_BYTES;
            if max_bytes >= CHUNK_MIN_BUDGET { flat_cap = flat_cap.min(CHUNK_MIN_ROWS); }
            let allowed = ins_len.min(flat_cap.saturating_sub(kept_rows));
            return (allowed, cur_flat.max(kept_rows.saturating_add(allowed).saturating_mul(ROW_BYTES)));
        }
        let allowed = ins_len.min(max_chunked.saturating_sub(kept_rows));
        let total = kept_rows.saturating_add(allowed);
        if total <= CHUNK_MIN_ROWS {
            return (allowed, cur_flat.max(total.saturating_mul(ROW_BYTES)));
        }
        let cur_ptr = match self { Self::Chunked(_) => self.pointer_vec_bytes(), Self::Flat(_) => 0 };
        let retained = lineage_box_bytes()
            .saturating_add(cur_ptr)
            .saturating_add(total.div_ceil(CHUNK_ROWS).saturating_mul(row_chunk_box_bytes()));
        (allowed, chunked_bytes_for(total).max(retained))
    }

    pub(super) fn splice_rows(&mut self, r_lo: usize, r_hi: usize, new_rows: Vec<FixedWrapRow>, max_bytes: usize) {
        if r_lo == r_hi && new_rows.is_empty() && !matches!(self, Self::Chunked(cr) if cr.len <= CHUNK_MIN_ROWS) { return; }
        let new_len = self.len() - (r_hi - r_lo) + new_rows.len();
        if new_len == 0 { *self = Self::empty(); return; }
        let want_chunked = should_chunk(new_len, max_bytes);
        if r_hi - r_lo == new_rows.len() && want_chunked == matches!(self, Self::Chunked(_)) {
            for (off, row) in new_rows.into_iter().enumerate() { self.set(r_lo + off, row); }
            return;
        }
        if !want_chunked {
            if let Self::Flat(v) = self { splice_exact(v, r_lo, r_hi, new_rows); return; }
            let keep = new_len.min(max_bytes / ROW_BYTES);
            let mut flat = Vec::new();
            flat.reserve_exact(keep);
            if let Self::Chunked(old) = self {
                push_chunked_to_vec(old, 0, r_lo.min(keep), &mut flat);
                let mid = new_rows.len().min(keep - flat.len());
                flat.extend_from_slice(&new_rows[..mid]);
                let suf = (old.len - r_hi).min(keep - flat.len());
                push_chunked_to_vec(old, r_hi, r_hi + suf, &mut flat);
            }
            *self = Self::Flat(flat);
            return;
        }
        let mut b = ChunkBuilder::new(self.lineage_or_new(), new_len.div_ceil(CHUNK_ROWS));
        match self {
            Self::Flat(old) => { b.push_slice(&old[..r_lo]); b.push_slice(&new_rows); b.push_slice(&old[r_hi..]); }
            Self::Chunked(old) => {
                b.push_chunked_range(old, 0, r_lo, new_rows.is_empty() && r_hi == old.len);
                b.push_slice(&new_rows);
                b.push_chunked_range(old, r_hi, old.len, true);
            }
        }
        *self = b.finish();
    }

    pub(super) fn truncate_to_budget(&mut self, row_budget: usize, max_bytes: usize) {
        match self {
            Self::Flat(v) => {
                let max_rows = row_budget / ROW_BYTES;
                if v.len() > max_rows { v.truncate(max_rows); }
                if v.capacity() > max_rows { v.shrink_to_fit(); }
            }
            Self::Chunked(cr) if max_bytes < CHUNK_MIN_BUDGET => {
                *self = downgrade_to_flat(cr, cr.len.min(row_budget / ROW_BYTES));
            }
            Self::Chunked(cr) => {
                let max_chunks = max_chunks_for(row_budget);
                if max_chunks == 0 { *self = Self::empty(); return; }
                if cr.chunks.len() > max_chunks {
                    cr.chunks.truncate(max_chunks);
                    cr.len = cr.chunks.len() * CHUNK_ROWS;
                }
                if cr.len <= CHUNK_MIN_ROWS { *self = downgrade_to_flat(cr, cr.len); return; }
                if cr.chunks.capacity() > max_chunks { cr.chunks.shrink_to_fit(); }
            }
        }
    }

    #[cfg(test)] #[inline] pub(super) fn is_chunked(&self) -> bool { matches!(self, Self::Chunked(_)) }
    #[cfg(test)] #[inline] pub(super) fn lineage_live_bytes(&self) -> Option<usize> {
        match self { Self::Chunked(cr) => Some(cr.lineage.live_bytes()), Self::Flat(_) => None }
    }
    #[cfg(test)] #[inline] pub(super) fn lineage_weak(&self) -> Option<Weak<dyn Any>> {
        match self { Self::Chunked(cr) => Some(Rc::downgrade(&cr.lineage) as Weak<dyn Any>), Self::Flat(_) => None }
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn reserve(&mut self, extra_rows: usize) {
        match self { Self::Flat(v) => v.reserve(extra_rows), Self::Chunked(cr) => cr.chunks.reserve(extra_rows.div_ceil(CHUNK_ROWS)) }
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn capacity(&self) -> usize {
        match self { Self::Flat(v) => v.capacity(), Self::Chunked(cr) => cr.chunks.capacity().saturating_mul(CHUNK_ROWS) }
    }

    #[cfg(test)]
    pub(super) fn gauge_bytes(&self) -> usize {
        match self {
            Self::Flat(_) => 0,
            Self::Chunked(cr) => cr.chunks.iter().fold(cr.lineage.header_lease_bytes(), |acc, c| acc.saturating_add(c.lease.bytes())),
        }
    }

    #[cfg(test)]
    pub(super) fn collect_gauge_bytes(
        &self,
        seen_lineage: &mut rune_core::fx::FxHashSet<usize>,
        seen_chunks: &mut rune_core::fx::FxHashSet<usize>,
        total: &mut usize,
    ) {
        if let Self::Chunked(cr) = self {
            if seen_lineage.insert(Rc::as_ptr(&cr.lineage).addr()) {
                *total = total.saturating_add(cr.lineage.header_lease_bytes());
            }
            for c in &cr.chunks {
                if seen_chunks.insert(Rc::as_ptr(c).addr()) {
                    *total = total.saturating_add(c.lease.bytes());
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn shared_chunk_count(&self, other: &Self) -> usize {
        let (Self::Chunked(a), Self::Chunked(b)) = (self, other) else { return 0 };
        let set: rune_core::fx::FxHashSet<usize> = a.chunks.iter().map(|c| Rc::as_ptr(c).addr()).collect();
        let mut seen: rune_core::fx::FxHashSet<usize> = rune_core::fx::FxHashSet::default();
        b.chunks.iter().filter(|c| { let p = Rc::as_ptr(c).addr(); set.contains(&p) && seen.insert(p) }).count()
    }
}

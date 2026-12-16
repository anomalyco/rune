//! Pass-local staging buffers (flat for small caps, 16-row slabs for `>= CHUNK_MIN_BUDGET`) for
//! [`super::FixedWrapCache`] so merging releases slabs progressively within `max_bytes` (`Part of #7351`).

#![forbid(unsafe_code)]

#[cfg(test)]
use std::cell::Cell;

use super::groups::{FlatGroups, FlatGroupsBuilder, MAX_ROW_GROUP_WORDS, group_block_bytes, lineage_box_bytes};
use super::rows::{CHUNK_MIN_BUDGET, CHUNK_ROWS, row_chunk_box_bytes};
use super::FixedWrapRow;

#[cfg(test)]
thread_local! { static MERGE_PEAK_BYTES: Cell<usize> = const { Cell::new(0) }; }
#[cfg(test)]
pub(super) fn take_wrap_cache_merge_peak_bytes() -> usize { MERGE_PEAK_BYTES.with(|c| c.replace(0)) }
#[inline]
pub(super) fn note_merge_peak(_bytes: usize) {
    #[cfg(test)]
    MERGE_PEAK_BYTES.with(|c| if _bytes > c.get() { c.set(_bytes); });
}

/// Compact per-staged-row tag parallel to `WrapStage::rows` (`0` = none, `u64::MAX` = keep).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GroupTag(u64);

impl GroupTag {
    pub(super) const NONE: Self = Self(0);
    pub(super) const KEEP: Self = Self(u64::MAX);

    #[inline]
    pub(super) fn from_range(start: usize, len: usize) -> Option<Self> {
        if len == 0 || len > MAX_ROW_GROUP_WORDS { return None; }
        let packed = u64::from(u32::try_from(start).ok()?) | ((len as u64) << 32);
        debug_assert!(packed != 0 && packed != u64::MAX);
        Some(Self(packed))
    }

    #[inline] pub(super) const fn is_keep(self) -> bool { self.0 == u64::MAX }
    #[inline] pub(super) const fn is_none(self) -> bool { self.0 == 0 }
    #[inline] pub(super) const fn raw(self) -> u64 { self.0 }

    #[inline]
    pub(super) fn slice(self, words: &[u16]) -> &[u16] {
        if self.0 == 0 || self.0 == u64::MAX { &[] } else { &words[self.0 as u32 as usize..(self.0 as u32 as usize) + (self.0 >> 32) as usize] }
    }
}

/// Pass-local break-group staging buffer parallel to `WrapStage::rows` (`0` bytes when unused).
#[derive(Default)]
pub(super) struct GroupStage {
    pub(super) tags: Vec<GroupTag>,
    pub(super) words: Vec<u16>,
}

impl GroupStage {
    #[inline] pub(super) const fn new() -> Self { Self { tags: Vec::new(), words: Vec::new() } }

    #[inline]
    pub(super) fn allocated_bytes(&self) -> usize {
        self.tags.capacity().saturating_mul(size_of::<GroupTag>())
            .saturating_add(self.words.capacity().saturating_mul(size_of::<u16>()))
    }

    #[inline] pub(super) fn tag(&self, idx: usize) -> GroupTag { self.tags.get(idx).copied().unwrap_or(GroupTag::NONE) }
    #[inline] pub(super) fn row_words(&self, idx: usize) -> &[u16] { self.tag(idx).slice(&self.words) }
}

/// Fixed-page staging slab holding up to [`CHUNK_ROWS`] rows and packed break-group words without
/// touching `CACHES_GAUGE`, released page-by-page while building `RowChunk`s or `Flat`.
pub(super) struct StagedSlab {
    pub(super) rows: [FixedWrapRow; CHUNK_ROWS],
    pub(super) offs: [u16; CHUNK_ROWS + 1],
    pub(super) keep_mask: u16,
    pub(super) len: u8,
    pub(super) words: Box<[u16]>,
}

const SLAB_PTR_BYTES: usize = size_of::<Option<Box<StagedSlab>>>();
#[inline] const fn slab_heap_bytes(w: usize) -> usize { size_of::<StagedSlab>().saturating_add(w.saturating_mul(size_of::<u16>())) }
#[inline] const fn slab_charge_bytes(w: usize) -> usize {
    let (sh, fh) = (slab_heap_bytes(w), row_chunk_box_bytes().saturating_add(if w == 0 { 0 } else { group_block_bytes(w) }));
    (if sh > fh { sh } else { fh }).saturating_add(size_of::<usize>())
}

impl StagedSlab {
    fn empty() -> Box<Self> { Box::new(Self { rows: [FixedWrapRow::ZERO; CHUNK_ROWS], offs: [0u16; CHUNK_ROWS + 1], keep_mask: 0, len: 0, words: Box::default() }) }
    #[inline] pub(super) fn row_words(&self, ri: usize) -> &[u16] { &self.words[usize::from(self.offs[ri])..usize::from(self.offs[ri + 1])] }
    #[inline] fn is_keep(&self, ri: usize) -> bool { (self.keep_mask & (1u16 << ri)) != 0 }
    #[inline] fn is_none(&self, ri: usize) -> bool { !self.is_keep(ri) && self.offs[ri] == self.offs[ri + 1] }
}

/// Chunk-aligned staging buffer used when `max_bytes >= CHUNK_MIN_BUDGET` so each 16-row slab is
/// freed/moved into `RowChunk` + `GroupBlock` immediately, keeping `staging + built <= max_bytes`.
pub(super) struct SlabStage {
    pub(super) slabs: Vec<Option<Box<StagedSlab>>>,
    tail: Option<Box<StagedSlab>>,
    tail_words: Vec<u16>,
    pub(super) len: usize,
    live_slabs: usize,
    charged_slabs: usize,
    released_up_to: usize,
    has_groups: bool,
}

impl SlabStage {
    fn new() -> Self { Self { slabs: Vec::new(), tail: None, tail_words: Vec::new(), len: 0, live_slabs: 0, charged_slabs: 0, released_up_to: 0, has_groups: false } }
    #[inline] const fn fixed_overhead() -> usize { size_of::<Self>().saturating_add(lineage_box_bytes()) }
    #[inline] fn vec_bytes(&self) -> usize { self.slabs.capacity().saturating_mul(SLAB_PTR_BYTES) }
    #[inline] fn tail_alloc(&self) -> usize { self.tail.as_ref().map_or(0, |_| size_of::<StagedSlab>()).saturating_add(self.tail_words.capacity().saturating_mul(size_of::<u16>())) }
    #[inline] pub(super) fn allocated_bytes(&self) -> usize { size_of::<Self>().saturating_add(self.vec_bytes()).saturating_add(self.live_slabs).saturating_add(self.tail_alloc()) }
    #[inline] fn charged_bytes(&self) -> usize {
        let tc = if self.tail.is_some() { slab_charge_bytes(self.tail_words.len()).max(self.tail_alloc()) } else { self.tail_words.capacity().saturating_mul(size_of::<u16>()) };
        Self::fixed_overhead().saturating_add(self.vec_bytes()).saturating_add(self.charged_slabs).saturating_add(tc)
    }

    fn can_stage_groups(&self, rem: usize) -> bool {
        let cur_w = if self.tail.is_some() { self.tail_words.len() } else { 0 };
        let nw = cur_w.saturating_add(1);
        let vec_b = self.slabs.capacity().max(self.slabs.len().saturating_add(1)).saturating_mul(SLAB_PTR_BYTES);
        let need = slab_charge_bytes(nw).max(size_of::<StagedSlab>().saturating_add(nw.max(self.tail_words.capacity()).saturating_mul(size_of::<u16>())));
        Self::fixed_overhead().saturating_add(self.charged_slabs).saturating_add(vec_b).saturating_add(need) <= rem
    }

    fn try_push(&mut self, row: FixedWrapRow, ws: Option<&[u16]>, keep: bool, rem: usize, peak_base: usize) -> bool {
        let (base, cur_tlen) = (Self::fixed_overhead().saturating_add(self.charged_slabs), self.tail.as_ref().map_or(0, |t| t.len as usize));
        let (ws_len, need_slots) = (ws.map_or(0, |w| w.len()), self.slabs.len().saturating_add(1));
        let next_w = self.tail_words.len().saturating_add(ws_len);
        let sc_min = slab_charge_bytes(next_w);
        let min_tw = next_w.max(self.tail_words.capacity()).saturating_mul(size_of::<u16>());
        let min_tail = sc_min.max(size_of::<StagedSlab>().saturating_add(min_tw));
        let Some(next_sc) = grow_cap_bounded(self.slabs.capacity(), need_slots, 8, SLAB_PTR_BYTES, rem.saturating_sub(base).saturating_sub(min_tail)) else { return false };
        let avail_tail = rem.saturating_sub(base).saturating_sub(next_sc.saturating_mul(SLAB_PTR_BYTES));
        if sc_min > avail_tail { return false; }
        let next_tw_cap = if ws_len == 0 {
            self.tail_words.capacity()
        } else {
            grow_cap_bounded(self.tail_words.capacity(), next_w, 32, size_of::<u16>(), avail_tail.saturating_sub(size_of::<StagedSlab>())).unwrap_or(next_w.max(self.tail_words.capacity()))
        };
        if size_of::<StagedSlab>().saturating_add(next_tw_cap.saturating_mul(size_of::<u16>())) > avail_tail { return false; }
        reserve_to(&mut self.slabs, next_sc);
        if ws_len > 0 { reserve_to(&mut self.tail_words, next_tw_cap); }
        let tail = self.tail.get_or_insert_with(StagedSlab::empty);
        tail.rows[cur_tlen] = row;
        if let Some(w) = ws { self.tail_words.extend_from_slice(w); self.has_groups = true; }
        if keep { tail.keep_mask |= 1u16 << cur_tlen; }
        tail.offs[cur_tlen + 1] = self.tail_words.len() as u16;
        tail.len = (cur_tlen + 1) as u8;
        self.len += 1;
        note_merge_peak(peak_base.saturating_add(self.allocated_bytes()));
        if cur_tlen + 1 == CHUNK_ROWS { self.flush_tail(); }
        true
    }

    fn push(&mut self, row: FixedWrapRow, words: Option<&[u16]>, keep: bool, rem: usize, peak_base: usize) {
        let cur_w = self.tail_words.len();
        if let Some(ws) = words.filter(|w| !w.is_empty() && w.len() <= MAX_ROW_GROUP_WORDS && cur_w.saturating_add(w.len()) <= u16::MAX as usize)
            && self.try_push(row, Some(ws), false, rem, peak_base)
        {
            return;
        }
        let _ = self.try_push(row, None, keep, rem, peak_base);
    }

    pub(super) fn flush_tail(&mut self) {
        let Some(mut tail) = self.tail.take() else { return };
        let n = tail.len as usize;
        if n == 0 { self.tail_words = Vec::new(); return; }
        let end = tail.offs[n];
        for slot in &mut tail.offs[n + 1..] { *slot = end; }
        self.tail_words.truncate(usize::from(end));
        tail.words = if self.tail_words.is_empty() { self.tail_words = Vec::new(); Box::default() } else { std::mem::take(&mut self.tail_words).into_boxed_slice() };
        let wl = tail.words.len();
        self.live_slabs = self.live_slabs.saturating_add(slab_heap_bytes(wl));
        self.charged_slabs = self.charged_slabs.saturating_add(slab_charge_bytes(wl));
        if self.slabs.len() == self.slabs.capacity() { self.slabs.reserve_exact(1); }
        self.slabs.push(Some(tail));
    }

    #[inline] fn slab_at(&self, ci: usize) -> &StagedSlab { self.slabs.get(ci).and_then(Option::as_deref).unwrap_or_else(|| self.tail.as_deref().expect("staged tail")) }

    pub(super) fn take_slab(&mut self, ci: usize) -> Box<StagedSlab> {
        let slab = self.slabs[ci].take().expect("staged slab live");
        let wl = slab.words.len();
        self.live_slabs = self.live_slabs.saturating_sub(slab_heap_bytes(wl));
        self.charged_slabs = self.charged_slabs.saturating_sub(slab_charge_bytes(wl));
        slab
    }

    pub(super) fn drop_slab(&mut self, ci: usize) {
        if let Some(slab) = self.slabs.get_mut(ci).and_then(Option::take) {
            let wl = slab.words.len();
            self.live_slabs = self.live_slabs.saturating_sub(slab_heap_bytes(wl));
            self.charged_slabs = self.charged_slabs.saturating_sub(slab_charge_bytes(wl));
        }
    }

    fn release_before(&mut self, row_idx: usize) {
        let end = if row_idx >= self.len { self.slabs.len() } else { (row_idx / CHUNK_ROWS).min(self.slabs.len()) };
        while self.released_up_to < end { let ci = self.released_up_to; self.drop_slab(ci); self.released_up_to += 1; }
    }

    pub(super) fn strip_slab_words(&mut self, ci: usize) -> bool {
        let Some(slab) = self.slabs.get_mut(ci).and_then(Option::as_deref_mut) else { return false };
        if slab.words.is_empty() { return false; }
        let wl = slab.words.len();
        self.live_slabs = self.live_slabs.saturating_sub(slab_heap_bytes(wl) - slab_heap_bytes(0));
        self.charged_slabs = self.charged_slabs.saturating_sub(slab_charge_bytes(wl) - slab_charge_bytes(0));
        slab.words = Box::default();
        slab.offs = [0u16; CHUNK_ROWS + 1];
        true
    }

    pub(super) fn truncate(&mut self, n: usize) {
        if n >= self.len { return; }
        self.flush_tail();
        let keep = n.div_ceil(CHUNK_ROWS);
        while self.slabs.len() > keep { let ci = self.slabs.len() - 1; self.drop_slab(ci); self.slabs.pop(); }
        let rem = n % CHUNK_ROWS;
        if rem != 0 && let Some(slab) = self.slabs.last_mut().and_then(Option::as_deref_mut) {
            let (new_wl, old_wl) = (usize::from(slab.offs[rem]), slab.words.len());
            if new_wl < old_wl {
                let mut v = std::mem::take(&mut slab.words).into_vec();
                v.truncate(new_wl);
                v.shrink_to_fit();
                slab.words = v.into_boxed_slice();
                self.live_slabs = self.live_slabs.saturating_sub(slab_heap_bytes(old_wl) - slab_heap_bytes(new_wl));
                self.charged_slabs = self.charged_slabs.saturating_sub(slab_charge_bytes(old_wl) - slab_charge_bytes(new_wl));
            }
            for slot in &mut slab.offs[rem + 1..] { *slot = new_wl as u16; }
            slab.len = rem as u8;
            slab.keep_mask &= (1u16 << rem) - 1;
        }
        self.len = n;
    }

    fn rollback(&mut self, (ms, mt, mw): (usize, usize, usize)) {
        if self.slabs.len() > ms {
            let target = ms + usize::from(mt > 0);
            while self.slabs.len() > target { let ci = self.slabs.len() - 1; self.drop_slab(ci); self.slabs.pop(); }
            self.tail = None;
            self.tail_words = Vec::new();
            if mt > 0 && let Some(mut s) = self.slabs.pop().flatten() {
                let wl = s.words.len();
                self.live_slabs = self.live_slabs.saturating_sub(slab_heap_bytes(wl));
                self.charged_slabs = self.charged_slabs.saturating_sub(slab_charge_bytes(wl));
                let mut tw = std::mem::take(&mut s.words).into_vec();
                tw.truncate(mw);
                if tw.is_empty() { tw = Vec::new(); } else { tw.shrink_to_fit(); }
                s.len = mt as u8;
                s.keep_mask &= (1u16 << mt) - 1;
                (self.tail, self.tail_words) = (Some(s), tw);
            }
        } else if mt == 0 {
            self.tail = None;
            self.tail_words = Vec::new();
        } else if let Some(t) = self.tail.as_mut() {
            t.len = mt as u8;
            t.keep_mask &= (1u16 << mt) - 1;
            self.tail_words.truncate(mw);
        }
        self.len = ms * CHUNK_ROWS + mt;
    }

    #[inline] fn row_at(&self, idx: usize) -> FixedWrapRow { self.slab_at(idx / CHUNK_ROWS).rows[idx % CHUNK_ROWS] }

    #[inline] fn get_row_keep(&self, idx: usize) -> (FixedWrapRow, bool) { let (s, ri) = (self.slab_at(idx / CHUNK_ROWS), idx % CHUNK_ROWS); (s.rows[ri], s.is_keep(ri)) }
    #[inline] fn set_row_keep(&mut self, idx: usize, (row, keep): (FixedWrapRow, bool)) {
        let (s, ri) = (self.slabs[idx / CHUNK_ROWS].as_deref_mut().expect("staged slab live"), idx % CHUNK_ROWS);
        s.rows[ri] = row;
        if keep { s.keep_mask |= 1u16 << ri; } else { s.keep_mask &= !(1u16 << ri); }
    }

    pub(super) fn strip_words_to_fit(&mut self, limit: usize) {
        self.flush_tail();
        if self.allocated_bytes() > limit && self.slabs.capacity() > self.slabs.len() { self.slabs.shrink_to_fit(); }
        for ci in (0..self.slabs.len()).rev() { if self.allocated_bytes() <= limit { break; } self.strip_slab_words(ci); }
        if self.has_groups && !self.slabs.iter().flatten().any(|s| !s.words.is_empty()) { self.has_groups = false; }
    }

    pub(super) fn trim_to_bytes(&mut self, limit: usize) {
        self.strip_words_to_fit(limit);
        while self.allocated_bytes() > limit && let Some(slab) = self.slabs.pop() {
            if let Some(s) = slab {
                let wl = s.words.len();
                self.live_slabs = self.live_slabs.saturating_sub(slab_heap_bytes(wl));
                self.charged_slabs = self.charged_slabs.saturating_sub(slab_charge_bytes(wl));
                self.len = self.len.saturating_sub(s.len as usize);
            }
        }
        if self.allocated_bytes() > limit && self.slabs.capacity() > self.slabs.len() { self.slabs.shrink_to_fit(); }
    }

    fn sort_and_dedup_in_place(&mut self) {
        let len = self.len;
        merge_sort_in_place(self, 0, len);
        let mut w = 0usize;
        for r in 0..len {
            let (row, keep) = self.get_row_keep(r);
            if r + 1 < len && row.raw_start == self.row_at(r + 1).raw_start { continue; }
            while w > 0 && self.row_at(w - 1).end_u32() > row.raw_start { w -= 1; }
            if w != r { self.set_row_keep(w, (row, keep)); }
            w += 1;
        }
        self.truncate(w);
    }

    fn normalize(&mut self, budget: usize, fixed_live: usize) -> bool {
        self.flush_tail();
        if self.len <= 1 { return false; }
        let (mut prev_end, mut clean) = (0u32, true);
        'chk: for s in self.slabs.iter().flatten() {
            for &r in &s.rows[..s.len as usize] {
                if r.raw_start < prev_end { clean = false; break 'chk; }
                prev_end = r.end_u32();
            }
        }
        if clean { return false; }
        let m = self.slabs.len();
        let mut any_words = self.has_groups && self.slabs.iter().flatten().any(|s| !s.words.is_empty());
        type WordEntry = ([u16; CHUNK_ROWS + 1], Box<[u16]>);
        let aux_bytes = self.len.saturating_mul(size_of::<u32>()).saturating_add(m.saturating_mul(size_of::<WordEntry>() + 1));
        if any_words && self.allocated_bytes().saturating_add(aux_bytes) > budget && self.slabs.capacity() > m {
            self.slabs.shrink_to_fit();
        }
        while any_words && self.allocated_bytes().saturating_add(aux_bytes) > budget {
            if !(0..m).rev().any(|ci| self.strip_slab_words(ci)) { any_words = false; }
        }
        if !any_words || self.len > (u32::MAX >> 1) as usize || self.allocated_bytes().saturating_add(aux_bytes) > budget {
            if any_words { for ci in 0..m { self.strip_slab_words(ci); } }
            self.has_groups = false;
            self.sort_and_dedup_in_place();
            return true;
        }
        let (mut order, mut old_words, mut rem) = (Vec::<u32>::new(), Vec::<WordEntry>::new(), Vec::<u8>::new());
        order.reserve_exact(self.len); order.extend(0..self.len as u32);
        old_words.reserve_exact(m); rem.reserve_exact(m);
        let mut old_words_heap = 0usize;
        for ci in 0..m {
            let s = self.slabs[ci].as_deref_mut().expect("staged slab live");
            let (wl, words, offs) = (s.words.len(), std::mem::take(&mut s.words), std::mem::replace(&mut s.offs, [0u16; CHUNK_ROWS + 1]));
            if wl > 0 {
                self.live_slabs = self.live_slabs.saturating_sub(slab_heap_bytes(wl) - slab_heap_bytes(0));
                self.charged_slabs = self.charged_slabs.saturating_sub(slab_charge_bytes(wl) - slab_charge_bytes(0));
                old_words_heap = old_words_heap.saturating_add(wl.saturating_mul(size_of::<u16>()));
            }
            old_words.push((offs, words)); rem.push(0u8);
        }
        let aux_cap = order.capacity().saturating_mul(size_of::<u32>())
            .saturating_add(old_words.capacity().saturating_mul(size_of::<WordEntry>())).saturating_add(rem.capacity());
        note_merge_peak(fixed_live.saturating_add(self.allocated_bytes()).saturating_add(aux_cap).saturating_add(old_words_heap));
        rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| (self.row_at(a as usize).raw_start, a) < (self.row_at(b as usize).raw_start, b));
        let mut w = 0usize;
        for r in 0..order.len() {
            let row = self.row_at(order[r] as usize);
            if r + 1 < order.len() && row.raw_start == self.row_at(order[r + 1] as usize).raw_start { continue; }
            while w > 0 && self.row_at(order[w - 1] as usize).end_u32() > row.raw_start { w -= 1; }
            order.swap(w, r); w += 1;
        }
        const VISITED: u32 = 1 << 31;
        for start in 0..order.len() {
            if order[start] & VISITED != 0 { continue; }
            let (mut cur, mut src) = (start, order[start] as usize);
            if src == cur { order[cur] |= VISITED; continue; }
            let saved = self.get_row_keep(cur);
            loop {
                order[cur] |= VISITED;
                if src == start { self.set_row_keep(cur, saved); break; }
                let v = self.get_row_keep(src); self.set_row_keep(cur, v);
                cur = src; src = (order[cur] & !VISITED) as usize;
            }
        }
        let clear_entry = |e: &mut WordEntry, heap: &mut usize| if !e.1.is_empty() {
            *heap = heap.saturating_sub(e.1.len().saturating_mul(size_of::<u16>()));
            *e = ([0u16; CHUNK_ROWS + 1], Box::default());
        };
        self.truncate(w);
        for &enc in &order[..w] { rem[((enc & !VISITED) as usize) / CHUNK_ROWS] += 1; }
        for (ci, &cnt) in rem.iter().enumerate() { if cnt == 0 { clear_entry(&mut old_words[ci], &mut old_words_heap); } }
        self.has_groups = false;
        let mut tail_k = w;
        for dst_ci in 0..self.slabs.len() {
            let (base, fixed) = (dst_ci * CHUNK_ROWS, self.allocated_bytes().saturating_add(aux_cap));
            let (n, mut new_offs, mut new_words) = ((w - base).min(CHUNK_ROWS), [0u16; CHUNK_ROWS + 1], Vec::<u16>::new());
            for ri in 0..n {
                let (k, src) = (base + ri, (order[base + ri] & !VISITED) as usize);
                let (src_ci, src_ri) = (src / CHUNK_ROWS, src % CHUNK_ROWS);
                let (s_lo, s_hi) = (usize::from(old_words[src_ci].0[src_ri]), usize::from(old_words[src_ci].0[src_ri + 1]));
                if s_hi > s_lo {
                    let need = new_words.len().saturating_add(s_hi - s_lo);
                    while tail_k > k + 1 && fixed.saturating_add(old_words_heap).saturating_add(need.max(new_words.capacity()).saturating_mul(size_of::<u16>())) > budget {
                        tail_k -= 1;
                        let t_ci = ((order[tail_k] & !VISITED) as usize) / CHUNK_ROWS;
                        if t_ci != src_ci { clear_entry(&mut old_words[t_ci], &mut old_words_heap); }
                    }
                    let avail = budget.saturating_sub(fixed).saturating_sub(old_words_heap);
                    if let Some(cap) = grow_cap_bounded(new_words.capacity(), need, 16, size_of::<u16>(), avail) {
                        reserve_to(&mut new_words, cap);
                        new_words.extend_from_slice(&old_words[src_ci].1[s_lo..s_hi]);
                        note_merge_peak(fixed_live.saturating_add(fixed).saturating_add(old_words_heap).saturating_add(new_words.capacity().saturating_mul(size_of::<u16>())));
                    }
                }
                new_offs[ri + 1] = new_words.len() as u16;
                rem[src_ci] -= 1;
                if rem[src_ci] == 0 { clear_entry(&mut old_words[src_ci], &mut old_words_heap); }
            }
            if !new_words.is_empty() {
                let end = new_words.len() as u16;
                for slot in &mut new_offs[n + 1..] { *slot = end; }
                let boxed = new_words.into_boxed_slice();
                let wl = boxed.len();
                let s = self.slabs[dst_ci].as_deref_mut().expect("staged slab live");
                (s.offs, s.words) = (new_offs, boxed);
                self.live_slabs = self.live_slabs.saturating_add(slab_heap_bytes(wl) - slab_heap_bytes(0));
                self.charged_slabs = self.charged_slabs.saturating_add(slab_charge_bytes(wl) - slab_charge_bytes(0));
                self.has_groups = true;
            }
        }
        true
    }
}

/// Drains a flushed [`SlabStage`] into `(Vec<FixedWrapRow>, FlatGroups)` while keeping transient
/// `staging + built <= row_budget` (stripping tail slab words before allocating `flat` if needed).
pub(super) fn from_slabs_to_flat(mut sb: SlabStage, max_rows: usize, row_budget: usize, rc_box: usize) -> (Vec<FixedWrapRow>, FlatGroups) {
    let mut keep = sb.len.min(max_rows);
    if keep == 0 { return (Vec::new(), FlatGroups::empty()); }
    sb.truncate(keep);
    let flat_bytes = keep.saturating_mul(size_of::<FixedWrapRow>());
    for ci in (0..sb.slabs.len()).rev() {
        if flat_bytes.saturating_add(sb.allocated_bytes()) <= row_budget { break; }
        sb.strip_slab_words(ci);
    }
    if flat_bytes.saturating_add(sb.allocated_bytes()) > row_budget && sb.slabs.capacity() > sb.slabs.len() { sb.slabs.shrink_to_fit(); }
    while keep > 0 && keep.saturating_mul(size_of::<FixedWrapRow>()).saturating_add(sb.allocated_bytes()) > row_budget {
        keep = keep.saturating_sub(CHUNK_ROWS);
        sb.truncate(keep);
        if sb.slabs.capacity() > sb.slabs.len() { sb.slabs.shrink_to_fit(); }
    }
    if keep == 0 { return (Vec::new(), FlatGroups::empty()); }
    let mut flat = Vec::new();
    flat.reserve_exact(keep);
    let rb = flat.capacity().saturating_mul(size_of::<FixedWrapRow>());
    let gb = row_budget.saturating_sub(rb);
    let mut fgb = FlatGroupsBuilder::new(keep, gb);
    note_merge_peak(rc_box.saturating_add(rb).saturating_add(sb.allocated_bytes()));
    for ci in 0..sb.slabs.len() {
        let StagedSlab { rows, offs, len, words, .. } = *sb.take_slab(ci);
        let w_bytes = words.len().saturating_mul(size_of::<u16>());
        for ri in 0..len as usize {
            let live_other = rb.saturating_add(sb.allocated_bytes()).saturating_add(w_bytes);
            fgb.push_bounded(flat.len(), &words[usize::from(offs[ri])..usize::from(offs[ri + 1])], row_budget.saturating_sub(live_other));
            flat.push(rows[ri]);
        }
        note_merge_peak(rc_box.saturating_add(rb).saturating_add(fgb.heap_bytes()).saturating_add(sb.allocated_bytes()).saturating_add(w_bytes));
    }
    let n = flat.len();
    (flat, fgb.finish(n, gb))
}

/// Staged rows paired with optional break-group metadata (flat for small caps, 16-row slabs above
/// `CHUNK_MIN_BUDGET` so merging releases slabs progressively without exceeding `max_bytes`).
pub(super) enum StagedRows {
    Flat(Vec<FixedWrapRow>, GroupStage),
    Slabs(Box<SlabStage>),
}

impl StagedRows {
    #[inline] pub(super) const fn empty() -> Self { Self::Flat(Vec::new(), GroupStage::new()) }
    #[inline] pub(super) fn len(&self) -> usize { match self { Self::Flat(r, _) => r.len(), Self::Slabs(s) => s.len } }
    #[inline] pub(super) fn is_empty(&self) -> bool { self.len() == 0 }
    #[inline] pub(super) fn has_group_words(&self) -> bool { match self { Self::Flat(_, g) => !g.words.is_empty(), Self::Slabs(s) => s.has_groups } }
    #[inline] pub(super) fn flush_slabs(&mut self) { if let Self::Slabs(s) = self { s.flush_tail(); } }
    #[inline] pub(super) fn release_before(&mut self, row_idx: usize) { if let Self::Slabs(s) = self { s.release_before(row_idx); } }
    #[inline] pub(super) fn get(&self, i: usize) -> FixedWrapRow { match self { Self::Flat(r, _) => r[i], Self::Slabs(s) => s.slab_at(i / CHUNK_ROWS).rows[i % CHUNK_ROWS] } }
    #[inline] pub(super) fn tag_is_keep(&self, i: usize) -> bool { match self { Self::Flat(_, g) => g.tag(i).is_keep(), Self::Slabs(s) => s.slab_at(i / CHUNK_ROWS).is_keep(i % CHUNK_ROWS) } }
    #[inline] pub(super) fn tag_is_none(&self, i: usize) -> bool { match self { Self::Flat(_, g) => g.tag(i).is_none(), Self::Slabs(s) => s.slab_at(i / CHUNK_ROWS).is_none(i % CHUNK_ROWS) } }
    #[inline] pub(super) fn row_words(&self, i: usize) -> &[u16] { match self { Self::Flat(_, g) => g.row_words(i), Self::Slabs(s) => s.slab_at(i / CHUNK_ROWS).row_words(i % CHUNK_ROWS) } }

    #[inline]
    pub(super) fn allocated_bytes(&self) -> usize {
        match self {
            Self::Flat(r, g) => r.capacity().saturating_mul(size_of::<FixedWrapRow>()).saturating_add(g.allocated_bytes()),
            Self::Slabs(s) => s.allocated_bytes(),
        }
    }

    #[inline]
    pub(super) fn budget_bytes(&self) -> usize {
        match self {
            Self::Flat(r, g) => {
                let offs_res = if g.words.is_empty() { 0 } else { r.len().saturating_add(1).saturating_mul(size_of::<u32>()) };
                self.allocated_bytes().saturating_add(offs_res)
            }
            Self::Slabs(s) => s.charged_bytes(),
        }
    }

    #[inline]
    pub(super) fn can_stage_groups(&self, rem: usize, max_bytes: usize) -> bool {
        match self {
            Self::Flat(r, g) if max_bytes >= CHUNK_MIN_BUDGET && r.capacity() == 0 && g.tags.capacity() == 0 && g.words.capacity() == 0 => {
                SlabStage::fixed_overhead().saturating_add(SLAB_PTR_BYTES).saturating_add(slab_charge_bytes(1)) <= rem
            }
            Self::Flat(r, g) => {
                let nr = r.len().saturating_add(1);
                nr.saturating_mul(size_of::<FixedWrapRow>())
                    .saturating_add(nr.saturating_mul(size_of::<GroupTag>()))
                    .saturating_add(g.words.len().saturating_add(1).saturating_mul(size_of::<u16>()))
                    .saturating_add(nr.saturating_add(1).saturating_mul(size_of::<u32>())) <= rem
            }
            Self::Slabs(s) => s.can_stage_groups(rem),
        }
    }

    #[inline]
    pub(super) fn push(&mut self, row: FixedWrapRow, words: Option<&[u16]>, keep: bool, rem: usize, max_bytes: usize, peak_base: usize) {
        if max_bytes >= CHUNK_MIN_BUDGET && matches!(self, Self::Flat(r, g) if r.capacity() == 0 && g.tags.capacity() == 0 && g.words.capacity() == 0) {
            if SlabStage::fixed_overhead().saturating_add(SLAB_PTR_BYTES).saturating_add(slab_charge_bytes(0)) > rem { return; }
            *self = Self::Slabs(Box::new(SlabStage::new()));
        }
        match self { Self::Flat(r, g) => push_staged_row(r, g, row, words, keep, rem), Self::Slabs(s) => s.push(row, words, keep, rem, peak_base) }
    }

    #[inline]
    pub(super) fn truncate(&mut self, n: usize) {
        match self {
            Self::Flat(r, g) => { r.truncate(n); if !g.tags.is_empty() { g.tags.truncate(n); } }
            Self::Slabs(s) => s.truncate(n),
        }
    }

    #[inline]
    pub(super) fn mark(&self) -> (usize, usize, usize, bool) {
        match self {
            Self::Flat(r, g) => (r.len(), g.words.len(), 0, !g.tags.is_empty()),
            Self::Slabs(s) => (s.slabs.len(), s.tail.as_ref().map_or(0, |t| t.len as usize), s.tail_words.len(), true),
        }
    }

    #[inline]
    pub(super) fn rollback(&mut self, (a, b, c, had_tags): (usize, usize, usize, bool)) {
        match self {
            Self::Flat(r, g) => { r.truncate(a); if had_tags { g.tags.truncate(a); } else { g.tags.clear(); } g.words.truncate(b); }
            Self::Slabs(s) => s.rollback((a, b, c)),
        }
    }

    pub(super) fn strip_words_to_fit(&mut self, limit: usize) {
        if self.allocated_bytes() <= limit { return; }
        match self {
            Self::Flat(r, g) => {
                if g.words.capacity() > 0 { g.words = Vec::new(); }
                for t in &mut g.tags { if !t.is_keep() { *t = GroupTag::NONE; } }
                if g.tags.iter().all(|t| t.is_none()) { g.tags = Vec::new(); }
                if r.capacity() > r.len() && r.capacity().saturating_mul(size_of::<FixedWrapRow>()).saturating_add(g.allocated_bytes()) > limit { r.shrink_to_fit(); }
                if g.tags.capacity() > g.tags.len() && r.capacity().saturating_mul(size_of::<FixedWrapRow>()).saturating_add(g.allocated_bytes()) > limit { g.tags.shrink_to_fit(); }
            }
            Self::Slabs(s) => s.strip_words_to_fit(limit),
        }
    }

    pub(super) fn trim_to_bytes(&mut self, limit: usize) {
        self.strip_words_to_fit(limit);
        if self.allocated_bytes() <= limit { return; }
        let drop_slabs = match self {
            Self::Flat(r, g) => {
                let keep_tags = !g.tags.is_empty();
                let stride = size_of::<FixedWrapRow>() + if keep_tags { size_of::<GroupTag>() } else { 0 };
                let max_n = limit / stride;
                if max_n == 0 {
                    *r = Vec::new();
                    *g = GroupStage::new();
                } else {
                    if r.len() > max_n {
                        r.truncate(max_n);
                        if keep_tags { g.tags.truncate(max_n); }
                    }
                    if r.capacity() > r.len() { r.shrink_to_fit(); }
                    if g.tags.capacity() > g.tags.len() { g.tags.shrink_to_fit(); }
                }
                false
            }
            Self::Slabs(s) => {
                s.trim_to_bytes(limit);
                s.len == 0 || s.allocated_bytes() > limit
            }
        };
        if drop_slabs { *self = Self::empty(); }
    }

    pub(super) fn normalize(&mut self, budget: usize, fixed_live: usize) {
        note_merge_peak(fixed_live.saturating_add(self.allocated_bytes()));
        let dirty = match self {
            Self::Flat(rows, groups) => normalize_flat_in_place(rows, &mut groups.tags),
            Self::Slabs(s) => s.normalize(budget, fixed_live),
        };
        if dirty {
            if self.allocated_bytes() > budget { self.trim_to_bytes(budget); }
            note_merge_peak(fixed_live.saturating_add(self.allocated_bytes()));
        }
    }

    pub(super) fn all_inside(&self, lo: usize, hi: usize) -> bool {
        let ok = |r: &FixedWrapRow| { let s = r.raw_start as usize; s >= lo && s.saturating_add(r.byte_len()) <= hi };
        match self {
            Self::Flat(rows, _) => rows.iter().all(ok),
            Self::Slabs(sb) => sb.slabs.iter().flatten().chain(sb.tail.iter()).all(|s| s.rows[..s.len as usize].iter().all(ok)),
        }
    }
}

#[inline]
pub(super) fn grow_cap_bounded(cur: usize, needed: usize, min_init: usize, elem: usize, max_bytes: usize) -> Option<usize> {
    if needed <= cur { return Some(cur); }
    let max_cap = max_bytes / elem;
    if needed > max_cap { return None; }
    Some(if cur == 0 { min_init.max(needed) } else { cur.saturating_mul(2).max(needed) }.min(max_cap))
}

#[inline]
pub(super) fn reserve_to<T>(vec: &mut Vec<T>, target_cap: usize) {
    if target_cap > vec.capacity() { vec.reserve_exact(target_cap - vec.len()); }
}

/// Pushes one row with optional break-group words or `keep_existing` into `(rows, groups)` while
/// keeping `rows + groups` (plus `FlatGroups` `offs` headroom when words are present) in `rem_bytes`.
fn push_staged_row(
    rows: &mut Vec<FixedWrapRow>, groups: &mut GroupStage, row: FixedWrapRow,
    words: Option<&[u16]>, keep_existing: bool, rem_bytes: usize,
) {
    const RB: usize = size_of::<FixedWrapRow>();
    const TB: usize = size_of::<GroupTag>();
    const WB: usize = size_of::<u16>();
    let (next_r, tags_active) = (rows.len().saturating_add(1), !groups.tags.is_empty());
    let (rc, tc, wc) = (rows.capacity(), groups.tags.capacity(), groups.words.capacity());
    let offs_res = next_r.saturating_add(1).saturating_mul(size_of::<u32>());

    if let Some(ws) = words.filter(|w| !w.is_empty() && w.len() <= MAX_ROW_GROUP_WORDS)
        && let Some(next_w) = groups.words.len().checked_add(ws.len())
        && u32::try_from(groups.words.len()).is_ok()
    {
        let (min_r, min_t, min_w) = (next_r.max(rc).saturating_mul(RB), next_r.max(tc).saturating_mul(TB), next_w.max(wc).saturating_mul(WB));
        if min_r.saturating_add(min_t).saturating_add(min_w).saturating_add(offs_res) <= rem_bytes {
            let avail = rem_bytes - offs_res;
            let nrc = grow_cap_bounded(rc, next_r, 16, RB, avail - min_t - min_w).unwrap_or(next_r.max(rc));
            let ntc = grow_cap_bounded(tc, next_r, 16, TB, avail - nrc * RB - min_w).unwrap_or(next_r.max(tc));
            let nwc = grow_cap_bounded(wc, next_w, 64, WB, avail - nrc * RB - ntc * TB).unwrap_or(next_w.max(wc));
            reserve_to(rows, nrc);
            reserve_to(&mut groups.tags, ntc);
            reserve_to(&mut groups.words, nwc);
            if !tags_active && !rows.is_empty() { groups.tags.resize(rows.len(), GroupTag::NONE); }
            let start = groups.words.len();
            groups.words.extend_from_slice(ws);
            groups.tags.push(GroupTag::from_range(start, ws.len()).expect("checked range"));
            rows.push(row);
            return;
        }
    }

    let word_bytes = wc.saturating_mul(WB);
    if tags_active || keep_existing {
        let keep_offs = if groups.words.is_empty() { 0 } else { offs_res };
        let (min_r, min_t) = (next_r.max(rc).saturating_mul(RB), next_r.max(tc).saturating_mul(TB));
        if min_r.saturating_add(min_t).saturating_add(word_bytes).saturating_add(keep_offs) > rem_bytes { return; }
        let avail = rem_bytes - keep_offs;
        let nrc = grow_cap_bounded(rc, next_r, 16, RB, avail - min_t - word_bytes).unwrap_or(next_r.max(rc));
        let ntc = grow_cap_bounded(tc, next_r, 16, TB, avail - nrc * RB - word_bytes).unwrap_or(next_r.max(tc));
        reserve_to(rows, nrc);
        reserve_to(&mut groups.tags, ntc);
        if !tags_active && !rows.is_empty() { groups.tags.resize(rows.len(), GroupTag::NONE); }
        groups.tags.push(if keep_existing { GroupTag::KEEP } else { GroupTag::NONE });
        rows.push(row);
        return;
    }

    let max_row_bytes = rem_bytes.saturating_sub(tc.saturating_mul(TB)).saturating_sub(word_bytes);
    if let Some(nrc) = grow_cap_bounded(rc, next_r, 16, RB, max_row_bytes) {
        reserve_to(rows, nrc);
        rows.push(row);
    }
}

trait SortableRows {
    fn key(&self, i: usize) -> u32;
    fn swap_at(&mut self, i: usize, j: usize);
}

fn reverse_range<S: SortableRows + ?Sized>(s: &mut S, mut lo: usize, mut hi: usize) {
    while lo + 1 < hi { hi -= 1; s.swap_at(lo, hi); lo += 1; }
}

fn merge_in_place<S: SortableRows + ?Sized>(s: &mut S, lo: usize, mid: usize, hi: usize) {
    if lo >= mid || mid >= hi || s.key(mid - 1) <= s.key(mid) { return; }
    if mid - lo == 1 && hi - mid == 1 { s.swap_at(lo, mid); return; }
    let (fc, sc) = if mid - lo >= hi - mid {
        let (fc, mut l, mut r) = (lo + (mid - lo) / 2, mid, hi);
        let key = s.key(fc);
        while l < r { let m = l + (r - l) / 2; if s.key(m) < key { l = m + 1; } else { r = m; } }
        (fc, l)
    } else {
        let (sc, mut l, mut r) = (mid + (hi - mid) / 2, lo, mid);
        let key = s.key(sc);
        while l < r { let m = l + (r - l) / 2; if s.key(m) <= key { l = m + 1; } else { r = m; } }
        (l, sc)
    };
    let new_mid = fc + (sc - mid);
    if fc < mid && mid < sc {
        reverse_range(s, fc, mid);
        reverse_range(s, mid, sc);
        reverse_range(s, fc, sc);
    }
    merge_in_place(s, lo, fc, new_mid);
    merge_in_place(s, new_mid, sc, hi);
}

fn merge_sort_in_place<S: SortableRows + ?Sized>(s: &mut S, lo: usize, hi: usize) {
    if hi - lo <= 1 { return; }
    let mid = lo + (hi - lo) / 2;
    merge_sort_in_place(s, lo, mid);
    merge_sort_in_place(s, mid, hi);
    merge_in_place(s, lo, mid, hi);
}

impl SortableRows for SlabStage {
    #[inline] fn key(&self, i: usize) -> u32 { self.row_at(i).raw_start }
    #[inline]
    fn swap_at(&mut self, i: usize, j: usize) {
        if i == j { return; }
        let (a, b) = (self.get_row_keep(i), self.get_row_keep(j));
        self.set_row_keep(i, b);
        self.set_row_keep(j, a);
    }
}

struct RowsWithTags<'a>(&'a mut [FixedWrapRow], &'a mut [GroupTag]);
impl SortableRows for RowsWithTags<'_> {
    #[inline] fn key(&self, i: usize) -> u32 { self.0[i].raw_start }
    #[inline]
    fn swap_at(&mut self, i: usize, j: usize) {
        self.0.swap(i, j);
        if !self.1.is_empty() { self.1.swap(i, j); }
    }
}

/// Stable-sorts and overlap-deduplicates `rows` (and parallel `tags` if non-empty) in place with
/// zero heap allocation, returning `true` when reordering or deduplication ran.
fn normalize_flat_in_place(rows: &mut Vec<FixedWrapRow>, tags: &mut Vec<GroupTag>) -> bool {
    if rows.len() <= 1 { return false; }
    let (mut prev_end, mut clean) = (0u32, true);
    for &r in rows.iter() {
        if r.raw_start < prev_end { clean = false; break; }
        prev_end = r.end_u32();
    }
    if clean { return false; }
    let has_tags = !tags.is_empty();
    if !rows.is_sorted_by_key(|r| r.raw_start) {
        let n = rows.len();
        let mut pair = RowsWithTags(rows.as_mut_slice(), tags.as_mut_slice());
        merge_sort_in_place(&mut pair, 0, n);
    }
    let mut w = 0usize;
    for r in 0..rows.len() {
        if r + 1 < rows.len() && rows[r].raw_start == rows[r + 1].raw_start { continue; }
        while w > 0 && rows[w - 1].end_u32() > rows[r].raw_start { w -= 1; }
        rows[w] = rows[r];
        if has_tags { tags[w] = tags[r]; }
        w += 1;
    }
    rows.truncate(w);
    if has_tags { tags.truncate(w); }
    true
}

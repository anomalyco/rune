//! Byte-bounded single-owner `BrokenParagraph` recycle pool accounted to `LAYOUTS_GAUGE`.

use std::collections::VecDeque;
use std::rc::Rc;

use rune_core::HashMap;

use std::sync::Arc;

use super::retire::{EvictScratch, RETIRE_SYNC_SHAPED_CAP, RetiredEntryMode};
use super::tracker::{apply_cost_delta, shaped_heap_bytes, stage2_heap_bytes};
#[cfg(test)]
use super::layout_heap_bytes;
use super::{Cache, CacheValue, Entry, KeyMap, LAYOUTS_GAUGE, LayoutTracker, ShapeIndex};
use crate::{BrokenParagraph, ParagraphLayout, ShapedParagraph};

/// Maximum single-owner `Rc<BrokenParagraph>` boxes held in the recycle pool.
pub(super) const RECYCLE_POOL_MAX_SLOTS: usize = 256;
/// Total retained capacity byte ceiling for `BrokenParagraphPool`, accounted to `LAYOUTS_GAUGE`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) const RECYCLE_POOL_MAX_BYTES: usize = 512 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(super) const RECYCLE_POOL_MAX_BYTES: usize = 128 << 10;
/// Floor used when rejecting disproportionate recycled buffers (`cap > 4 * est.max(4096)`).
const RECYCLE_MIN_EST_BYTES: usize = 5120;
/// Bound on tracked oversized `Keep::Owned` retained capacities so standalone owned drops never grow unbounded.
const OWNED_CAPS_MAX: usize = 512;

#[derive(Clone, Copy)]
enum PoolSlots<'a> { Broken(&'a VecDeque<(Rc<BrokenParagraph>, usize)>), Shaped(&'a VecDeque<(Arc<ShapedParagraph>, usize)>) }

#[inline(never)]
fn select_slot_index(slots: PoolSlots<'_>, want: usize) -> Option<usize> {
    let len = match slots { PoolSlots::Broken(s) => s.len(), PoolSlots::Shaped(s) => s.len() };
    if len == 0 { return None; }
    let max_cap = want.max(RECYCLE_MIN_EST_BYTES).saturating_mul(4);
    let (mut best_ge, mut best_lt): (Option<(usize, usize)>, Option<(usize, usize)>) = (None, None);
    for i in 0..len {
        let c = match slots { PoolSlots::Broken(s) => s[i].1, PoolSlots::Shaped(s) => s[i].1 };
        if c > max_cap { continue; }
        if c >= want { if best_ge.is_none_or(|(_, bc)| c < bc) { best_ge = Some((i, c)); } }
        else if best_lt.is_none_or(|(_, bc)| c >= bc) { best_lt = Some((i, c)); }
    }
    best_ge.or(best_lt).map(|(i, _)| i)
}

/// Byte-bounded scratch pool of single-owner `BrokenParagraph` and `ShapedParagraph` backing
/// buffers recycled from superseded/evicted layouts and paragraphs, accounted to `LAYOUTS_GAUGE`
/// and cleared on `ColdTrim` / `IdleRest`.
pub(super) struct BrokenParagraphPool {
    slots: VecDeque<(Rc<BrokenParagraph>, usize)>,
    shaped_slots: VecDeque<(Arc<ShapedParagraph>, usize)>,
    bytes: usize,
    gauge: procwatch::Lease,
    /// Retained capacity overrides for `Keep::Owned` layouts (e.g. `ParagraphLayout` lines) that
    /// reused a larger recycled buffer, keyed by `Rc::as_ptr(&l).addr()`.
    owned_caps: HashMap<usize, usize>,
}

impl BrokenParagraphPool {
    fn new() -> Self {
        Self {
            slots: VecDeque::new(),
            shaped_slots: VecDeque::new(),
            bytes: 0,
            gauge: procwatch::Lease::empty(&LAYOUTS_GAUGE),
            owned_caps: HashMap::default(),
        }
    }

    fn remember_owned_cap(
        pool: &mut Option<Box<Self>>,
        rc: &Rc<BrokenParagraph>,
        _text_len: usize,
        cap: usize,
    ) {
        let est = stage2_heap_bytes(rc);
        if cap <= est {
            return;
        }
        let p = pool.get_or_insert_with(|| Box::new(Self::new()));
        if p.owned_caps.len() >= OWNED_CAPS_MAX {
            p.owned_caps.clear();
        }
        p.owned_caps.insert(Rc::as_ptr(rc).addr(), cap);
    }

    pub(super) fn take_owned_cap(pool: &mut Option<Box<Self>>, rc: &Rc<BrokenParagraph>) -> usize {
        pool.as_mut()
            .and_then(|p| p.owned_caps.remove(&Rc::as_ptr(rc).addr()))
            .unwrap_or(0)
    }

    #[inline]
    pub(super) fn has_owned_caps(&self) -> bool {
        !self.owned_caps.is_empty()
    }

    /// Combined Stage-1 and Stage-2 slot count tracked against `RECYCLE_POOL_MAX_SLOTS`.
    #[inline]
    pub(super) fn len_slots(&self) -> usize {
        self.slots.len().saturating_add(self.shaped_slots.len())
    }

    /// Like [`Self::push_rc_deferred`], admitting a uniquely-owned `Rc<BrokenParagraph>` only
    /// when its retained Stage-2 heap capacity fits inside `max_bytes` and returning the exact
    /// retained byte count admitted (`0` if rejected).
    pub(super) fn push_rc_within_budget(
        pool: &mut Option<Box<Self>>,
        mut rc: Rc<BrokenParagraph>,
        max_bytes: usize,
    ) -> usize {
        if rc.redacted.get() {
            return 0;
        }
        let Some(layout) = Rc::get_mut(&mut rc) else {
            return 0;
        };
        let shaped = layout.clear_taking_shaped();
        let retained = stage2_heap_bytes(layout);
        if retained == 0 || retained > max_bytes || retained > RECYCLE_POOL_MAX_BYTES {
            return 0;
        }
        let p = pool.get_or_insert_with(|| Box::new(Self::new()));
        p.push_deferred(rc, retained);
        let shaped_added = p.push_shaped_deferred(shaped, max_bytes - retained);
        retained.saturating_add(shaped_added)
    }

    /// Clears a uniquely-owned `Rc<BrokenParagraph>` (`strong_count == 1 && weak_count == 0`) via
    /// `Rc::get_mut` + `clear_taking_shaped()` while preserving both the `RcBox` allocation and
    /// backing `Vec` capacities (plus its uniquely-owned `Arc<ShapedParagraph>` when available),
    /// admitting them into the byte-bounded pool without bumping `gauge` yet so the caller can
    /// release active-cache gauge bytes first (zero double-counting).
    pub(super) fn push_rc_deferred(
        pool: &mut Option<Box<Self>>,
        mut rc: Rc<BrokenParagraph>,
        _cost: usize,
    ) -> bool {
        if rc.redacted.get() {
            return false;
        }
        let Some(layout) = Rc::get_mut(&mut rc) else {
            return false;
        };
        let shaped = layout.clear_taking_shaped();
        let retained = stage2_heap_bytes(layout);
        if retained == 0 || retained > RECYCLE_POOL_MAX_BYTES {
            return false;
        }
        let p = pool.get_or_insert_with(|| Box::new(Self::new()));
        p.push_deferred(rc, retained);
        let _ = p.push_shaped_deferred(shaped, RECYCLE_POOL_MAX_BYTES);
        true
    }

    /// Unwraps an evicted single-owner `Rc<ParagraphLayout>` and recycles up to
    /// `RECYCLE_POOL_MAX_SLOTS` / `RECYCLE_POOL_MAX_BYTES` of its single-owner inner
    /// `Rc<BrokenParagraph>` boxes without bumping `gauge` yet.
    pub(super) fn push_paragraph_deferred(
        pool: &mut Option<Box<Self>>,
        para: Rc<ParagraphLayout>,
    ) {
        let Ok(para_layout) = Rc::try_unwrap(para) else {
            return;
        };
        let Ok(paragraphs) = Rc::try_unwrap(para_layout.paragraphs) else {
            return;
        };
        let mut budget = RECYCLE_POOL_MAX_BYTES;
        let mut count = 0usize;
        for p in paragraphs {
            if !p.is_shaped() || Rc::strong_count(&p.layout) != 1 {
                continue;
            }
            let retained = Self::take_owned_cap(pool, &p.layout);
            if count >= RECYCLE_POOL_MAX_SLOTS || budget == 0 {
                continue;
            }
            let cost = stage2_heap_bytes(&p.layout).max(retained);
            if cost <= budget && Self::push_rc_deferred(pool, p.layout, cost) {
                budget -= cost;
                count += 1;
            }
        }
    }

    fn push_deferred(&mut self, rc: Rc<BrokenParagraph>, cost: usize) {
        while self.len_slots() >= RECYCLE_POOL_MAX_SLOTS
            || self.bytes.saturating_add(cost) > RECYCLE_POOL_MAX_BYTES
        {
            if self.shaped_slots.len() > self.slots.len()
                && let Some((_, dropped_cost)) = self.shaped_slots.pop_front()
            {
                self.bytes = self.bytes.saturating_sub(dropped_cost);
            } else if let Some((_, dropped_cost)) = self.slots.pop_front() {
                self.bytes = self.bytes.saturating_sub(dropped_cost);
            } else if let Some((_, dropped_cost)) = self.shaped_slots.pop_front() {
                self.bytes = self.bytes.saturating_sub(dropped_cost);
            } else {
                break;
            }
        }
        self.slots.push_back((rc, cost));
        self.bytes = self.bytes.saturating_add(cost);
    }

    fn push_shaped_deferred(&mut self, mut shaped: Arc<ShapedParagraph>, max_bytes: usize) -> usize {
        let Some(inner) = Arc::get_mut(&mut shaped) else {
            return 0;
        };
        inner.clear();
        let retained = shaped_heap_bytes(inner);
        if retained == 0 || retained > max_bytes || retained > RECYCLE_POOL_MAX_BYTES {
            return 0;
        }
        while self.len_slots() >= RECYCLE_POOL_MAX_SLOTS
            || self.bytes.saturating_add(retained) > RECYCLE_POOL_MAX_BYTES
        {
            let Some((_, dropped_cost)) = self.shaped_slots.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(dropped_cost);
        }
        if self.len_slots() >= RECYCLE_POOL_MAX_SLOTS
            || self.bytes.saturating_add(retained) > RECYCLE_POOL_MAX_BYTES
        {
            return 0;
        }
        self.shaped_slots.push_back((shaped, retained));
        self.bytes = self.bytes.saturating_add(retained);
        retained
    }

    #[inline]
    pub(super) fn sync_gauge(&mut self) {
        self.gauge.set(self.bytes);
    }

    /// Takes a pooled `Rc<BrokenParagraph>` whose retained capacity estimate fits within
    /// `4 * want.max(RECYCLE_MIN_EST_BYTES)` so tiny labels never hijack oversized buffers,
    /// returning `(rc, retained_capacity_bytes)`.
    pub(super) fn take(&mut self, want: usize) -> Option<(Rc<BrokenParagraph>, usize)> {
        let idx = select_slot_index(PoolSlots::Broken(&self.slots), want)?;
        let (rc, cap) = self.slots.swap_remove_front(idx)?;
        self.bytes = self.bytes.saturating_sub(cap);
        self.gauge.set(self.bytes);
        Some((rc, cap))
    }

    /// Takes a pooled `Arc<ShapedParagraph>` whose retained capacity estimate fits within
    /// `4 * want.max(RECYCLE_MIN_EST_BYTES)` so tiny labels never hijack oversized buffers.
    pub(super) fn take_shaped(&mut self, want: usize) -> Option<Arc<ShapedParagraph>> {
        let idx = select_slot_index(PoolSlots::Shaped(&self.shaped_slots), want)?;
        let (shaped, cap) = self.shaped_slots.swap_remove_front(idx)?;
        self.bytes = self.bytes.saturating_sub(cap);
        self.gauge.set(self.bytes);
        Some(shaped)
    }

    #[inline]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }
}

impl Cache<Rc<BrokenParagraph>> {
    /// Clears a uniquely-owned `Rc<BrokenParagraph>` in place and parks it in the scoped single-slot
    /// ephemeral scratch buffer for the next streaming chunk. Pair with an RAII guard calling
    /// [`Self::clear_ephemeral`] so the slot is always `None` outside an active streaming pass.
    #[inline]
    pub(crate) fn put_ephemeral(&mut self, mut rc: Rc<BrokenParagraph>) {
        if rc.redacted.get() {
            return;
        }
        if let Some(layout) = Rc::get_mut(&mut rc) {
            layout.clear();
            self.ephemeral = Some(rc);
        }
    }

    #[inline]
    pub(crate) fn clear_ephemeral(&mut self) {
        self.ephemeral = None;
    }

    #[inline]
    pub(crate) fn remember_owned_cap(&mut self, rc: &Rc<BrokenParagraph>, text_len: usize, cap: usize) {
        BrokenParagraphPool::remember_owned_cap(&mut self.recycle, rc, text_len, cap);
    }

    #[inline]
    pub(crate) fn take_owned_cap(&mut self, rc: &Rc<BrokenParagraph>) -> usize {
        BrokenParagraphPool::take_owned_cap(&mut self.recycle, rc)
    }

    /// Recycles a single-owner `Keep::Owned` paragraph `BrokenParagraph`
    /// (such as a superseded paragraph during an in-place splice) into the bounded `BrokenParagraphPool`.
    #[inline]
    pub(crate) fn recycle_owned_layout(
        &mut self,
        rc: Rc<BrokenParagraph>,
    ) {
        if Rc::strong_count(&rc) != 1 {
            return;
        }
        let retained = BrokenParagraphPool::take_owned_cap(&mut self.recycle, &rc);
        let cost = stage2_heap_bytes(&rc).max(retained);
        if BrokenParagraphPool::push_rc_deferred(&mut self.recycle, rc, cost) {
            self.sync_recycled_gauge();
        }
    }

    #[inline]
    pub(super) fn sync_recycled_gauge(&mut self) {
        if let Some(pool) = self.recycle.as_mut() {
            pool.sync_gauge();
        }
    }

    /// Adjusts `Entry::cost`, `Cache::bytes`, SLRU counters, and `LayoutTracker` after lazy
    /// Stage-2 inline glyph allocation or oversized shrink. Returns `true` when `layout` matched
    /// an entry in this cache.
    #[cold]
    #[inline(never)]
    pub(crate) fn note_stage2_delta(&mut self, layout: &Rc<BrokenParagraph>, delta: isize) -> bool {
        if delta == 0 {
            return false;
        }
        let key = layout.cache_key.get();
        let Some(entry) = self.map.get_mut(&key) else {
            return false;
        };
        if !Rc::ptr_eq(&entry.value, layout) {
            return false;
        }
        let (next, diff_bytes, grew) = apply_cost_delta(entry.cost, delta as i64);
        if diff_bytes > 0 {
            entry.cost = next;
            let is_used = entry.used == self.used_gen;
            let is_prob = !entry.is_promoted();
            if grew {
                self.bytes = self.bytes.saturating_add(diff_bytes);
                if is_used {
                    self.used_gen_bytes = self.used_gen_bytes.saturating_add(diff_bytes);
                }
                if is_prob {
                    self.prob_bytes = self.prob_bytes.saturating_add(diff_bytes);
                }
            } else {
                self.bytes = self.bytes.saturating_sub(diff_bytes);
                if is_used {
                    self.used_gen_bytes = self.used_gen_bytes.saturating_sub(diff_bytes);
                }
                if is_prob {
                    self.prob_bytes = self.prob_bytes.saturating_sub(diff_bytes);
                }
            }
            let applied = if grew { diff_bytes as i64 } else { -(diff_bytes as i64) };
            self.adjust_tracker_delta(layout, applied);
            self.sync_gauge();
        }
        true
    }

    /// Adjusts the shared `LayoutTracker` (`active` or `detached`) directly for a layout outside
    /// `layouts` and `grid_layouts` (such as paragraph-owned, elision, run, or detached layouts).
    #[inline]
    pub(crate) fn adjust_tracker_delta(&mut self, layout: &Rc<BrokenParagraph>, delta: i64) {
        if delta == 0 || !procwatch::gauges_enabled() {
            return;
        }
        let addr = Rc::as_ptr(layout).addr();
        self.tracker.with_mut(|tr| tr.adjust_ptr(addr, delta));
    }

    /// Splits a removed entry's `cost` into `(stage2_floor, owned_s1)` for `target_shaped`.
    /// When `old` owns Stage-1 bytes for a different `Arc<ShapedParagraph>` (hash collision),
    /// transfers that ownership to a surviving sibling instead of carrying it onto `target_shaped`.
    #[inline]
    pub(crate) fn split_moved_stage1(
        &mut self,
        old: &Entry<Rc<BrokenParagraph>>,
        target_shaped: &Arc<crate::ShapedParagraph>,
    ) -> (usize, usize) {
        if old.value.has_styles_or_lines() {
            let s_cost = shaped_heap_bytes(&old.value.shaped).min(u32::MAX as usize) as u32;
            let l_base = stage2_heap_bytes(&old.value).min(u32::MAX as usize) as u32;
            if s_cost > 0 && old.cost >= l_base.saturating_add(s_cost) {
                let floor = (old.cost - s_cost) as usize;
                if Arc::ptr_eq(&old.value.shaped, target_shaped) {
                    return (floor, s_cost as usize);
                }
                self.transfer_stage1_if_owned(&old.value, old.cost, old.shape, None);
                return (floor, 0);
            }
        }
        (old.cost as usize, 0)
    }

    /// Transfers Stage-1 `Arc<ShapedParagraph>` byte ownership from an evicted owner entry to a
    /// surviving sibling width sharing the same `Arc<ShapedParagraph>` so SLRU / `Cache::bytes`
    /// never undercounts live Stage-1 heap memory.
    pub(super) fn transfer_stage1_if_owned(
        &mut self,
        evicted: &BrokenParagraph,
        evicted_cost: u32,
        shape_key: u64,
        hint_key: Option<u64>,
    ) {
        if !evicted.has_styles_or_lines() || Arc::strong_count(&evicted.shaped) <= 1 {
            return;
        }
        let s_cost = shaped_heap_bytes(&evicted.shaped).min(u32::MAX as usize) as u32;
        let l_base = stage2_heap_bytes(evicted).min(u32::MAX as usize) as u32;
        if s_cost == 0 || evicted_cost < l_base.saturating_add(s_cost) {
            return;
        }
        let target_key = hint_key
            .filter(|k| self.map.get(k).is_some_and(|e| Arc::ptr_eq(&e.value.shaped, &evicted.shaped)))
            .or_else(|| {
                self.map.iter().find_map(|(&k, e)| {
                    (e.shape == shape_key && Arc::ptr_eq(&e.value.shaped, &evicted.shaped)).then_some(k)
                })
            });
        if let Some(tk) = target_key {
            self.credit_stage1_sibling(tk, s_cost);
        }
    }

    #[inline]
    fn credit_stage1_sibling(&mut self, tk: u64, s_cost: u32) {
        if let Some(sib) = self.map.get_mut(&tk) {
            let sib_l = stage2_heap_bytes(&sib.value).min(u32::MAX as usize) as u32;
            if sib.cost < sib_l.saturating_add(s_cost) {
                let next = sib.cost.max(sib_l).saturating_add(s_cost);
                let delta = u64::from(next - sib.cost);
                sib.cost = next;
                self.bytes = self.bytes.saturating_add(delta);
                if sib.used == self.used_gen {
                    self.used_gen_bytes = self.used_gen_bytes.saturating_add(delta);
                }
                if !sib.is_promoted() {
                    self.prob_bytes = self.prob_bytes.saturating_add(delta);
                }
            }
        }
    }

    /// Transfers evicted Stage-1 ownership via `shapes`, indexing shared survivors after one miss.
    fn credit_shared_evicted(&mut self, shapes: &ShapeIndex, mut s: Box<EvictScratch>) {
        let (mut fallback, mut scanned): (Option<HashMap<(u64, usize), u64>>, bool) = (None, false);
        for (shaped, s_cost, shape_key) in s.shared_evicted.drain(..) {
            if Arc::strong_count(&shaped) <= 1 || self.map.is_empty() { continue; }
            let key = (shape_key, Arc::as_ptr(&shaped).addr());
            let target_key = shapes.get(&shape_key).copied()
                .filter(|k| self.map.get(k).is_some_and(|e| Arc::ptr_eq(&e.value.shaped, &shaped)))
                .or_else(|| if let Some(fb) = fallback.as_ref() {
                    fb.get(&key).copied()
                } else if !scanned {
                    scanned = true;
                    self.map.iter().find(|(_, e)| e.shape == shape_key && Arc::ptr_eq(&e.value.shaped, &shaped)).map(|(&k, _)| k)
                } else {
                    fallback.get_or_insert_with(|| self.map.iter()
                        .filter(|(_, e)| Arc::strong_count(&e.value.shaped) > 1)
                        .map(|(&k, e)| ((e.shape, Arc::as_ptr(&e.value.shaped).addr()), k))
                        .collect()).get(&key).copied()
                });
            if let Some(tk) = target_key { self.credit_stage1_sibling(tk, s_cost); }
        }
        self.restore_evict_scratch(s);
    }

    /// Like [`Self::retain`], transferring Stage-1 byte ownership to surviving sibling widths
    /// sharing the same `Arc<ShapedParagraph>`.
    #[inline]
    pub(super) fn retain_broken(&mut self, shapes: &ShapeIndex, mut f: impl FnMut(&u64, &mut Entry<Rc<BrokenParagraph>>) -> bool) { self.retain_broken_inner(shapes, &mut f); }

    #[inline(never)]
    fn retain_broken_inner(&mut self, shapes: &ShapeIndex, f: &mut dyn FnMut(&u64, &mut Entry<Rc<BrokenParagraph>>) -> bool) {
        let mut scratch = self.evict_scratch.take();
        let tracker = &self.tracker;
        let bytes = &mut self.bytes;
        let used_gen = self.used_gen;
        let used_gen_bytes = &mut self.used_gen_bytes;
        let prob_bytes = &mut self.prob_bytes;
        let map = &mut self.map;
        let mut drop_one = |e: Entry<Rc<BrokenParagraph>>, tr: Option<&mut LayoutTracker>| {
            *bytes -= e.cost as u64;
            if e.used == used_gen { *used_gen_bytes = used_gen_bytes.saturating_sub(e.cost as u64); }
            if !e.is_promoted() { *prob_bytes = prob_bytes.saturating_sub(e.cost as u64); }
            if e.value.has_styles_or_lines() && Arc::strong_count(&e.value.shaped) > 1 {
                let s_cost = shaped_heap_bytes(&e.value.shaped).min(u32::MAX as usize) as u32;
                let l_base = stage2_heap_bytes(&e.value).min(u32::MAX as usize) as u32;
                if s_cost > 0 && e.cost >= l_base.saturating_add(s_cost) {
                    scratch.get_or_insert_with(Box::default).shared_evicted.push((Arc::clone(&e.value.shaped), s_cost, e.shape));
                }
            }
            if let Some(tr) = tr { e.release_from_tracker(tr); }
        };
        if procwatch::gauges_enabled() && tracker.0.is_some() {
            tracker.with_mut(|tr| {
                for (_, e) in map.extract_if(|k, e| !f(k, e)) { drop_one(e, Some(tr)); }
                tr.prune_detached();
            });
        } else {
            for (_, e) in map.extract_if(|k, e| !f(k, e)) { drop_one(e, None); }
        }
        if let Some(s) = scratch { self.credit_shared_evicted(shapes, s); }
        if let Some(l1) = self.l1.as_deref_mut() { l1.invalidate_all(); }
        self.l1_len = self.map.len();
        self.clear_prob_if_empty();
        self.sync_gauge();
    }

    #[inline]
    pub(super) fn remove_recycling_deferred(
        &mut self,
        k: &u64,
        shapes: &mut ShapeIndex,
    ) -> bool {
        let Some(e) = self.map.remove(k) else {
            return false;
        };
        if let Some(l1) = self.l1.as_deref_mut() {
            l1.evict_slot(*k);
        }
        self.l1_len = self.map.len();
        self.note_removed_entry(e.used, e.cost, e.is_promoted());
        self.bytes -= e.cost as u64;
        shapes.note_evicted(e.shape, *k);
        self.tracker.with_mut(|tr| e.value.tracker_release(tr));
        let hint = shapes.get(&e.shape).copied();
        self.transfer_stage1_if_owned(&e.value, e.cost, e.shape, hint);
        BrokenParagraphPool::push_rc_deferred(&mut self.recycle, e.value, e.cost as usize);
        true
    }

    #[inline]
    pub(super) fn finish_recycling_batch(
        &mut self,
    ) {
        self.prune_detached();
        self.sync_gauge();
        self.sync_recycled_gauge();
    }

    pub(super) fn remove_recycling(
        &mut self,
        k: &u64,
        shapes: &mut ShapeIndex,
    ) {
        if self.remove_recycling_deferred(k, shapes) {
            self.sync_gauge();
            self.sync_recycled_gauge();
            }
    }

    #[inline]
    pub(super) fn retain_evicting(&mut self, shapes: &mut ShapeIndex, recycle: bool, mut keep: impl FnMut(&u64, &mut Entry<Rc<BrokenParagraph>>) -> bool) { self.retain_evicting_dyn(shapes, recycle, false, &mut keep); }

    #[inline]
    pub(super) fn retain_evicting_with_ghost(&mut self, shapes: &mut ShapeIndex, recycle: bool, record_ghost: bool, mut keep: impl FnMut(&u64, &mut Entry<Rc<BrokenParagraph>>) -> bool) { self.retain_evicting_dyn(shapes, recycle, record_ghost, &mut keep); }

    #[inline(never)]
    fn retain_evicting_dyn(&mut self, shapes: &mut ShapeIndex, recycle: bool, record_ghost: bool, keep: &mut dyn FnMut(&u64, &mut Entry<Rc<BrokenParagraph>>) -> bool) {
        self.evict_with_ghost_dyn(shapes, recycle, record_ghost, &mut |map: &mut KeyMap<Entry<Rc<BrokenParagraph>>>, on_evict: &mut dyn FnMut(u64, Entry<Rc<BrokenParagraph>>)| {
            for (k, e) in map.extract_if(|k, e| !keep(k, e)) { on_evict(k, e); }
        });
    }

    #[inline]
    pub(super) fn evict_with_ghost_inner(&mut self, shapes: &mut ShapeIndex, recycle: bool, record_ghost: bool, extract: impl FnOnce(&mut KeyMap<Entry<Rc<BrokenParagraph>>>, &mut dyn FnMut(u64, Entry<Rc<BrokenParagraph>>))) -> bool {
        let mut extract = Some(extract);
        self.evict_with_ghost_dyn(shapes, recycle, record_ghost, &mut |map: &mut KeyMap<Entry<Rc<BrokenParagraph>>>, on_evict: &mut dyn FnMut(u64, Entry<Rc<BrokenParagraph>>)| {
            if let Some(f) = extract.take() { f(map, on_evict); }
        })
    }

    #[inline(never)]
    fn evict_with_ghost_dyn(&mut self, shapes: &mut ShapeIndex, recycle: bool, record_ghost: bool, extract: &mut dyn FnMut(&mut KeyMap<Entry<Rc<BrokenParagraph>>>, &mut dyn FnMut(u64, Entry<Rc<BrokenParagraph>>))) -> bool {
        let mut evicted = false;
        let mut recorded_ghost = false;
        let mut scratch = self.evict_scratch.take();
        let tracker = &self.tracker;
        let map = &mut self.map;
        let bytes = &mut self.bytes;
        let used_gen = self.used_gen;
        let used_gen_bytes = &mut self.used_gen_bytes;
        let prob_bytes = &mut self.prob_bytes;
        let pool = &mut self.recycle;
        let ghost = &mut self.ghost;
        let l1 = &mut self.l1;
        let mut release = |mut tr: Option<&mut LayoutTracker>| {
            extract(map, &mut |k, e| {
                *bytes -= e.cost as u64;
                if e.used == used_gen {
                    *used_gen_bytes = used_gen_bytes.saturating_sub(e.cost as u64);
                }
                if !e.is_promoted() {
                    *prob_bytes = prob_bytes.saturating_sub(e.cost as u64);
                }
                evicted = true;
                if record_ghost && e.shape != 0 {
                    ghost.get_or_insert_with(Box::default).push_unsynced(e.shape);
                    recorded_ghost = true;
                }
                if let Some(l1) = l1.as_deref_mut() {
                    l1.evict_slot(k);
                }
                shapes.note_evicted(e.shape, k);
                if let Some(tr) = tr.as_deref_mut() {
                    e.value.tracker_release(tr);
                }
                if e.value.has_styles_or_lines() && Arc::strong_count(&e.value.shaped) > 1 {
                    let s_cost = shaped_heap_bytes(&e.value.shaped).min(u32::MAX as usize) as u32;
                    let l_base = stage2_heap_bytes(&e.value).min(u32::MAX as usize) as u32;
                    if s_cost > 0 && e.cost >= l_base.saturating_add(s_cost) {
                        scratch.get_or_insert_with(Box::default).shared_evicted.push((Arc::clone(&e.value.shaped), s_cost, e.shape));
                    }
                }
                if recycle {
                    BrokenParagraphPool::push_rc_deferred(pool, e.value, e.cost as usize);
                }
            });
            if let Some(tr) = tr {
                tr.prune_detached();
            }
        };
        if let Some(rc) = &tracker.0 {
            release(Some(&mut *rc.borrow_mut()));
        } else {
            release(None);
        }
        if let Some(s) = scratch { self.credit_shared_evicted(shapes, s); }
        if evicted {
            self.l1_len = self.map.len();
            self.clear_prob_if_empty();
            self.sync_gauge();
            if recorded_ghost && let Some(g) = self.ghost.as_deref_mut() { g.sync_gauge(); }
            if recycle { self.sync_recycled_gauge(); }
        }
        evicted
    }
}

impl Cache<Rc<ParagraphLayout>> {
    #[inline]
    pub(super) fn retain_evicting(&mut self, layouts: &mut Cache<Rc<BrokenParagraph>>, recycle: bool, mut keep: impl FnMut(&u64, &mut Entry<Rc<ParagraphLayout>>) -> bool) { self.retain_evicting_dyn(layouts, recycle, false, &mut keep); }

    #[inline]
    pub(super) fn retain_evicting_with_ghost(&mut self, layouts: &mut Cache<Rc<BrokenParagraph>>, recycle: bool, record_ghost: bool, mut keep: impl FnMut(&u64, &mut Entry<Rc<ParagraphLayout>>) -> bool) { self.retain_evicting_dyn(layouts, recycle, record_ghost, &mut keep); }

    #[inline(never)]
    fn retain_evicting_dyn(&mut self, layouts: &mut Cache<Rc<BrokenParagraph>>, recycle: bool, record_ghost: bool, keep: &mut dyn FnMut(&u64, &mut Entry<Rc<ParagraphLayout>>) -> bool) {
        self.evict_with_ghost_dyn(layouts, recycle, record_ghost, &mut |map: &mut KeyMap<Entry<Rc<ParagraphLayout>>>, on_evict: &mut dyn FnMut(u64, Entry<Rc<ParagraphLayout>>)| {
            for (k, e) in map.extract_if(|k, e| !keep(k, e)) { on_evict(k, e); }
        });
    }

    #[inline]
    pub(super) fn evict_with_ghost_inner(&mut self, layouts: &mut Cache<Rc<BrokenParagraph>>, recycle: bool, record_ghost: bool, extract: impl FnOnce(&mut KeyMap<Entry<Rc<ParagraphLayout>>>, &mut dyn FnMut(u64, Entry<Rc<ParagraphLayout>>))) -> bool {
        let mut extract = Some(extract);
        self.evict_with_ghost_dyn(layouts, recycle, record_ghost, &mut |map: &mut KeyMap<Entry<Rc<ParagraphLayout>>>, on_evict: &mut dyn FnMut(u64, Entry<Rc<ParagraphLayout>>)| {
            if let Some(f) = extract.take() { f(map, on_evict); }
        })
    }

    #[inline(never)]
    fn evict_with_ghost_dyn(&mut self, layouts: &mut Cache<Rc<BrokenParagraph>>, recycle: bool, record_ghost: bool, extract: &mut dyn FnMut(&mut KeyMap<Entry<Rc<ParagraphLayout>>>, &mut dyn FnMut(u64, Entry<Rc<ParagraphLayout>>))) -> bool {
        let mut scratch = self.evict_scratch.take();
        let mut recorded_ghost = false;
        let tracker = &self.tracker;
        let map = &mut self.map;
        let bytes = &mut self.bytes;
        let used_gen = self.used_gen;
        let used_gen_bytes = &mut self.used_gen_bytes;
        let prob_bytes = &mut self.prob_bytes;
        let ghost = &mut self.ghost;
        let mut release = |mut tr: Option<&mut LayoutTracker>| {
            extract(map, &mut |_, e| {
                *bytes -= e.cost as u64;
                if e.used == used_gen {
                    *used_gen_bytes = used_gen_bytes.saturating_sub(e.cost as u64);
                }
                if !e.is_promoted() {
                    *prob_bytes = prob_bytes.saturating_sub(e.cost as u64);
                }
                if record_ghost && e.shape != 0 {
                    ghost.get_or_insert_with(Box::default).push_unsynced(e.shape);
                    recorded_ghost = true;
                }
                let defer = Rc::strong_count(&e.value) == 1
                    && Rc::strong_count(&e.value.paragraphs) == 1
                    && e.value.shaped_record_hint() > RETIRE_SYNC_SHAPED_CAP;
                if defer {
                    let vec_addr = Rc::as_ptr(&e.value.paragraphs).addr();
                    let released = tr
                        .as_deref_mut()
                        .map_or(0, |tr| tr.release_active_for_retire(vec_addr));
                    let mode = if e.is_tracked_whole() {
                        RetiredEntryMode::WholeLease {
                            released_bytes: released,
                        }
                    } else {
                        RetiredEntryMode::ActivePerParagraph {
                            released_meta: released,
                        }
                    };
                    scratch.get_or_insert_with(Box::default).to_retire.push((e.value, mode));
                } else {
                    if let Some(tr) = tr.as_deref_mut() {
                        e.release_from_tracker(tr);
                    }
                    scratch.get_or_insert_with(Box::default).evicted.push(e.value);
                }
            });
            if let Some(tr) = tr {
                tr.prune_detached();
            }
        };
        if let Some(rc) = &tracker.0 {
            release(Some(&mut *rc.borrow_mut()));
        } else {
            release(None);
        }
        let Some(mut s) = scratch else { return false; };
        if s.evicted.is_empty() && s.to_retire.is_empty() { self.evict_scratch = Some(s); return false; }
        self.clear_prob_if_empty();
        // Active paragraph gauge bytes are already released above before admitting recycled inner
        // `Rc<BrokenParagraph>` boxes into `BrokenParagraphPool` so `LAYOUTS_GAUGE` never double-counts.
        self.sync_gauge();
        if recorded_ghost
            && let Some(g) = self.ghost.as_deref_mut()
        {
            g.sync_gauge();
        }
        for (para, mode) in s.to_retire.drain(..) {
            layouts.enqueue_retired_entry(para, mode, recycle);
        }
        if !s.evicted.is_empty() {
            if recycle {
                for para in s.evicted.drain(..) {
                    if Rc::strong_count(&para) == 1
                        && Rc::strong_count(&para.paragraphs) == 1
                        && para.shaped_record_hint() > RETIRE_SYNC_SHAPED_CAP
                    {
                        layouts.retire_standalone_paragraph(para, true);
                    } else {
                        BrokenParagraphPool::push_paragraph_deferred(&mut layouts.recycle, para);
                    }
                }
                layouts.sync_recycled_gauge();
            } else {
                for para in s.evicted.drain(..) {
                    if Rc::strong_count(&para) == 1
                        && Rc::strong_count(&para.paragraphs) == 1
                        && para.shaped_record_hint() > RETIRE_SYNC_SHAPED_CAP
                    {
                        layouts.retire_standalone_paragraph(para, false);
                    } else if layouts
                        .recycle
                        .as_deref()
                        .is_some_and(BrokenParagraphPool::has_owned_caps)
                        && let Ok(para_layout) = Rc::try_unwrap(para)
                        && let Ok(paragraphs) = Rc::try_unwrap(para_layout.paragraphs)
                    {
                        for p in paragraphs {
                            if p.is_shaped() && Rc::strong_count(&p.layout) == 1 {
                                let _ =
                                    BrokenParagraphPool::take_owned_cap(&mut layouts.recycle, &p.layout);
                            }
                        }
                    }
                }
            }
        }
        self.restore_evict_scratch(s);
        self.prune_detached();
        true
    }
}

impl Entry<Rc<BrokenParagraph>> {
    /// Ensures `self.cost` includes `stage2_floor` plus any carried `owned_s1` bytes after a
    /// re-break, even while another cached or external handle shares `Arc<ShapedParagraph>`.
    #[inline]
    pub(crate) fn with_owned_stage1(self, stage2_floor: usize, owned_s1: usize) -> Self {
        if owned_s1 > 0 && self.value.has_styles_or_lines() {
            let min_cost = stage2_heap_bytes(&self.value)
                .max(stage2_floor)
                .saturating_add(owned_s1);
            self.with_min_cost(min_cost)
        } else {
            self
        }
    }
}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;
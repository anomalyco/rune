//! Byte-bounded single-owner `parley::Layout<Ink>` recycle pool accounted to `LAYOUTS_GAUGE`.

use std::collections::VecDeque;
use std::rc::Rc;

use rune_core::HashMap;

use super::{Cache, CacheValue, Entry, LAYOUTS_GAUGE, LayoutTracker, ShapeIndex, layout_heap_bytes};
use crate::{Ink, Layout, ParagraphLayout};

/// Maximum single-owner `Rc<parley::Layout<Ink>>` boxes held in the recycle pool.
pub(super) const RECYCLE_POOL_MAX_SLOTS: usize = 256;
/// Total retained capacity byte ceiling for `LayoutPool`, accounted to `LAYOUTS_GAUGE`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) const RECYCLE_POOL_MAX_BYTES: usize = 512 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(super) const RECYCLE_POOL_MAX_BYTES: usize = 128 << 10;
/// Floor used when rejecting disproportionate recycled buffers (`cap > 4 * est.max(4096)`).
const RECYCLE_MIN_EST_BYTES: usize = 4096;
/// Bound on tracked oversized `Keep::Owned` retained capacities so standalone owned drops never grow unbounded.
const OWNED_CAPS_MAX: usize = 512;

/// Byte-bounded scratch pool of single-owner `parley::Layout<Ink>` backing buffers recycled from
/// superseded/evicted layouts and paragraphs, accounted to `LAYOUTS_GAUGE` and cleared on
/// `ColdTrim` / `IdleRest`.
pub(super) struct LayoutPool {
    slots: VecDeque<(Rc<Layout<Ink>>, usize)>,
    bytes: usize,
    gauge: procwatch::Lease,
    /// Retained capacity overrides for `Keep::Owned` layouts (e.g. `ParagraphLayout` lines) that
    /// reused a larger recycled buffer, keyed by `Rc::as_ptr(&l).addr()`.
    owned_caps: HashMap<usize, usize>,
}

impl LayoutPool {
    fn new() -> Self {
        Self {
            slots: VecDeque::new(),
            bytes: 0,
            gauge: procwatch::Lease::empty(&LAYOUTS_GAUGE),
            owned_caps: HashMap::default(),
        }
    }

    fn remember_owned_cap(
        pool: &mut Option<Box<Self>>,
        rc: &Rc<Layout<Ink>>,
        _text_len: usize,
        cap: usize,
    ) {
        let est = layout_heap_bytes(rc);
        if cap <= est {
            return;
        }
        let p = pool.get_or_insert_with(|| Box::new(Self::new()));
        if p.owned_caps.len() >= OWNED_CAPS_MAX {
            p.owned_caps.clear();
        }
        p.owned_caps.insert(Rc::as_ptr(rc).addr(), cap);
    }

    fn take_owned_cap(pool: &mut Option<Box<Self>>, rc: &Rc<Layout<Ink>>) -> usize {
        pool.as_mut()
            .and_then(|p| p.owned_caps.remove(&Rc::as_ptr(rc).addr()))
            .unwrap_or(0)
    }

    /// Clears a uniquely-owned `Rc<Layout<Ink>>` (`strong_count == 1 && weak_count == 0`) via
    /// `Rc::get_mut` + `Layout::clear()` while preserving both the `RcBox` allocation and backing
    /// `Vec` capacities, admitting it into the byte-bounded pool without bumping `gauge` yet so
    /// the caller can release active-cache gauge bytes first (zero double-counting).
    ///
    /// Callers MUST forget `layout_ids` and `glyph_cache` entries for `rc` BEFORE calling this so
    /// reusing the same `Rc` pointer address can never hit stale pointer-keyed cache entries.
    pub(super) fn push_rc_deferred(
        pool: &mut Option<Box<Self>>,
        mut rc: Rc<Layout<Ink>>,
        cost: usize,
    ) -> bool {
        if cost == 0 || cost > RECYCLE_POOL_MAX_BYTES {
            return false;
        }
        let Some(layout) = Rc::get_mut(&mut rc) else {
            return false;
        };
        layout.clear();
        pool.get_or_insert_with(|| Box::new(Self::new()))
            .push_deferred(rc, cost);
        true
    }

    /// Unwraps an evicted single-owner `Rc<ParagraphLayout>`, forgets each exclusively owned
    /// shaped paragraph's `LayoutId` and `GlyphCache` entries, and recycles up to
    /// `RECYCLE_POOL_MAX_SLOTS` / `RECYCLE_POOL_MAX_BYTES` of its single-owner inner
    /// `Rc<Layout<Ink>>` boxes without bumping `gauge` yet.
    pub(super) fn push_paragraph_deferred(
        pool: &mut Option<Box<Self>>,
        para: Rc<ParagraphLayout>,
        layout_ids: &mut crate::layout::id::LayoutIds,
        glyph_cache: &mut crate::atlas::glyph_cache::GlyphCache,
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
            layout_ids.forget(&p.layout);
            glyph_cache.forget_deferred(&p.layout);
            if count >= RECYCLE_POOL_MAX_SLOTS || budget == 0 {
                continue;
            }
            let cost = layout_heap_bytes(&p.layout).max(retained);
            if cost <= budget && Self::push_rc_deferred(pool, p.layout, cost) {
                budget -= cost;
                count += 1;
            }
        }
    }

    fn push_deferred(&mut self, rc: Rc<Layout<Ink>>, cost: usize) {
        while self.slots.len() >= RECYCLE_POOL_MAX_SLOTS
            || self.bytes.saturating_add(cost) > RECYCLE_POOL_MAX_BYTES
        {
            let Some((_, dropped_cost)) = self.slots.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(dropped_cost);
        }
        self.slots.push_back((rc, cost));
        self.bytes = self.bytes.saturating_add(cost);
    }

    #[inline]
    pub(super) fn sync_gauge(&mut self) {
        self.gauge.set(self.bytes);
    }

    /// Takes a pooled `Rc<Layout<Ink>>` whose retained capacity estimate fits within
    /// `4 * want.max(RECYCLE_MIN_EST_BYTES)` so tiny labels never hijack oversized buffers,
    /// returning `(rc, retained_capacity_bytes)`.
    pub(super) fn take(&mut self, want: usize) -> Option<(Rc<Layout<Ink>>, usize)> {
        if self.slots.is_empty() {
            return None;
        }
        let max_cap = want.max(RECYCLE_MIN_EST_BYTES).saturating_mul(4);
        let idx = self
            .slots
            .iter()
            .enumerate()
            .filter(|&(_, (_, c))| *c <= max_cap && *c >= want)
            .min_by_key(|&(_, (_, c))| *c)
            .or_else(|| {
                self.slots
                    .iter()
                    .enumerate()
                    .filter(|&(_, (_, c))| *c <= max_cap)
                    .max_by_key(|&(_, (_, c))| *c)
            })
            .map(|(i, _)| i)?;
        let (rc, cap) = self.slots.swap_remove_front(idx)?;
        self.bytes = self.bytes.saturating_sub(cap);
        self.gauge.set(self.bytes);
        Some((rc, cap))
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

impl Cache<Rc<Layout<Ink>>> {
    /// Clears a uniquely-owned `Rc<Layout<Ink>>` in place and parks it in the scoped single-slot
    /// ephemeral scratch buffer for the next streaming chunk. Pair with an RAII guard calling
    /// [`Self::clear_ephemeral`] so the slot is always `None` outside an active streaming pass.
    #[inline]
    pub(crate) fn put_ephemeral(&mut self, mut rc: Rc<Layout<Ink>>) {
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
    pub(crate) fn remember_owned_cap(&mut self, rc: &Rc<Layout<Ink>>, text_len: usize, cap: usize) {
        LayoutPool::remember_owned_cap(&mut self.recycle, rc, text_len, cap);
    }

    #[inline]
    pub(crate) fn take_owned_cap(&mut self, rc: &Rc<Layout<Ink>>) -> usize {
        LayoutPool::take_owned_cap(&mut self.recycle, rc)
    }

    /// Forgets `layout_ids` and recycles a single-owner `Keep::Owned` paragraph `Layout<Ink>`
    /// (such as a superseded paragraph during an in-place splice) into the bounded `LayoutPool`.
    #[inline]
    pub(crate) fn recycle_owned_layout(
        &mut self,
        rc: Rc<Layout<Ink>>,
        layout_ids: &mut crate::layout::id::LayoutIds,
    ) {
        if Rc::strong_count(&rc) != 1 {
            return;
        }
        let retained = LayoutPool::take_owned_cap(&mut self.recycle, &rc);
        layout_ids.forget(&rc);
        let cost = layout_heap_bytes(&rc).max(retained);
        if LayoutPool::push_rc_deferred(&mut self.recycle, rc, cost) {
            self.sync_recycled_gauge();
        }
    }

    #[inline]
    pub(super) fn sync_recycled_gauge(&mut self) {
        if let Some(pool) = self.recycle.as_mut() {
            pool.sync_gauge();
        }
    }

    #[inline]
    pub(super) fn remove_recycling_deferred(
        &mut self,
        k: &u64,
        shapes: &mut ShapeIndex,
        layout_ids: &mut crate::layout::id::LayoutIds,
        glyph_cache: &mut crate::atlas::glyph_cache::GlyphCache,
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
        layout_ids.forget(&e.value);
        if Rc::strong_count(&e.value) == 1 {
            glyph_cache.forget_deferred(&e.value);
        }
        self.tracker.with_mut(|tr| e.value.tracker_release(tr));
        LayoutPool::push_rc_deferred(&mut self.recycle, e.value, e.cost as usize);
        true
    }

    #[inline]
    pub(super) fn finish_recycling_batch(
        &mut self,
        glyph_cache: &mut crate::atlas::glyph_cache::GlyphCache,
    ) {
        self.prune_detached();
        self.sync_gauge();
        self.sync_recycled_gauge();
        glyph_cache.sync_gauge();
    }

    pub(super) fn remove_recycling(
        &mut self,
        k: &u64,
        shapes: &mut ShapeIndex,
        layout_ids: &mut crate::layout::id::LayoutIds,
        glyph_cache: &mut crate::atlas::glyph_cache::GlyphCache,
    ) {
        if self.remove_recycling_deferred(k, shapes, layout_ids, glyph_cache) {
            self.sync_gauge();
            self.sync_recycled_gauge();
            glyph_cache.sync_gauge();
        }
    }

    pub(super) fn retain_evicting(
        &mut self,
        shapes: &mut ShapeIndex,
        layout_ids: &mut crate::layout::id::LayoutIds,
        glyph_cache: &mut crate::atlas::glyph_cache::GlyphCache,
        recycle: bool,
        keep: impl FnMut(&u64, &mut Entry<Rc<Layout<Ink>>>) -> bool,
    ) {
        self.retain_evicting_with_ghost(shapes, layout_ids, glyph_cache, recycle, false, keep);
    }

    pub(super) fn retain_evicting_with_ghost(
        &mut self,
        shapes: &mut ShapeIndex,
        layout_ids: &mut crate::layout::id::LayoutIds,
        glyph_cache: &mut crate::atlas::glyph_cache::GlyphCache,
        recycle: bool,
        record_ghost: bool,
        mut keep: impl FnMut(&u64, &mut Entry<Rc<Layout<Ink>>>) -> bool,
    ) {
        let mut evicted = false;
        let mut recorded_ghost = false;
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
            for (k, e) in map.extract_if(|k, e| !keep(k, e)) {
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
                layout_ids.forget(&e.value);
                if Rc::strong_count(&e.value) == 1 {
                    glyph_cache.forget_deferred(&e.value);
                }
                if let Some(tr) = tr.as_deref_mut() {
                    e.value.tracker_release(tr);
                }
                if recycle {
                    LayoutPool::push_rc_deferred(pool, e.value, e.cost as usize);
                }
            }
            if let Some(tr) = tr {
                tr.prune_detached();
            }
        };
        if let Some(rc) = &tracker.0 {
            release(Some(&mut *rc.borrow_mut()));
        } else {
            release(None);
        }
        if evicted {
            self.sync_gauge();
            if recorded_ghost
                && let Some(g) = self.ghost.as_deref_mut()
            {
                g.sync_gauge();
            }
            if recycle {
                self.sync_recycled_gauge();
            }
            glyph_cache.sync_gauge();
        }
    }
}

impl Cache<Rc<ParagraphLayout>> {
    pub(super) fn retain_evicting(
        &mut self,
        layouts: &mut Cache<Rc<Layout<Ink>>>,
        layout_ids: &mut crate::layout::id::LayoutIds,
        glyph_cache: &mut crate::atlas::glyph_cache::GlyphCache,
        recycle: bool,
        keep: impl FnMut(&u64, &mut Entry<Rc<ParagraphLayout>>) -> bool,
    ) {
        self.retain_evicting_with_ghost(layouts, layout_ids, glyph_cache, recycle, false, keep);
    }

    pub(super) fn retain_evicting_with_ghost(
        &mut self,
        layouts: &mut Cache<Rc<Layout<Ink>>>,
        layout_ids: &mut crate::layout::id::LayoutIds,
        glyph_cache: &mut crate::atlas::glyph_cache::GlyphCache,
        recycle: bool,
        record_ghost: bool,
        mut keep: impl FnMut(&u64, &mut Entry<Rc<ParagraphLayout>>) -> bool,
    ) {
        let mut evicted = Vec::new();
        let mut recorded_ghost = false;
        let tracker = &self.tracker;
        let map = &mut self.map;
        let bytes = &mut self.bytes;
        let used_gen = self.used_gen;
        let used_gen_bytes = &mut self.used_gen_bytes;
        let prob_bytes = &mut self.prob_bytes;
        let ghost = &mut self.ghost;
        let mut release = |mut tr: Option<&mut LayoutTracker>| {
            for (_, e) in map.extract_if(|k, e| !keep(k, e)) {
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
                if let Some(tr) = tr.as_deref_mut() {
                    e.release_from_tracker(tr);
                }
                evicted.push(e.value);
            }
            if let Some(tr) = tr {
                tr.prune_detached();
            }
        };
        if let Some(rc) = &tracker.0 {
            release(Some(&mut *rc.borrow_mut()));
        } else {
            release(None);
        }
        if evicted.is_empty() {
            return;
        }
        // Active paragraph gauge bytes are already released above before admitting recycled inner
        // `Rc<Layout<Ink>>` boxes into `LayoutPool` so `LAYOUTS_GAUGE` never double-counts.
        self.sync_gauge();
        if recorded_ghost
            && let Some(g) = self.ghost.as_deref_mut()
        {
            g.sync_gauge();
        }
        if recycle {
            for para in evicted {
                LayoutPool::push_paragraph_deferred(
                    &mut layouts.recycle,
                    para,
                    layout_ids,
                    glyph_cache,
                );
            }
            layouts.sync_recycled_gauge();
        } else {
            for para in evicted {
                if let Ok(para_layout) = Rc::try_unwrap(para)
                    && let Ok(paragraphs) = Rc::try_unwrap(para_layout.paragraphs)
                {
                    for p in paragraphs {
                        if p.is_shaped() && Rc::strong_count(&p.layout) == 1 {
                            let _ = LayoutPool::take_owned_cap(&mut layouts.recycle, &p.layout);
                            layout_ids.forget(&p.layout);
                            glyph_cache.forget_deferred(&p.layout);
                        }
                    }
                }
            }
        }
        glyph_cache.sync_gauge();
        self.prune_detached();
    }
}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;
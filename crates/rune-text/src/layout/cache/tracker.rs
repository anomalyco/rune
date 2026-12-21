//! Unified pointer-keyed `LAYOUTS_GAUGE` ownership tracker, amortized detached-`Rc`/`Arc` pruning,
//! and exact `Vec::capacity()` byte accounting for `ShapedParagraph` and `BrokenParagraph`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Weak as ArcWeak};

use rune_core::HashMap;

mod paragraphs;

use super::{Cache, CachedElision, Entry, LAYOUTS_GAUGE, PROMOTED_BIT, estimate_layout_bytes};
use crate::{BrokenParagraph, Paragraph, RunLayout, ShapedParagraph};

/// Minimum entry count in `LayoutTracker::detached` before `track_detached` runs an amortized
/// prune pass (preventing unbounded dead-`Weak` growth under `layout_live()` churn with no
/// intervening `end_commit()` / `rest()`).
const DETACHED_PRUNE_FLOOR: usize = 64;

/// Applies a signed byte delta to a `u32` entry cost without overflow, returning
/// `(new_cost, magnitude_applied, grew)`.
#[inline]
pub(super) fn apply_cost_delta(cost: u32, delta: i64) -> (u32, u64, bool) {
    if delta > 0 {
        let add = delta.min(i64::from(u32::MAX)) as u32;
        let next = cost.saturating_add(add);
        (next, u64::from(next - cost), true)
    } else {
        let sub = delta.unsigned_abs().min(u64::from(u32::MAX)) as u32;
        let next = cost.saturating_sub(sub);
        (next, u64::from(cost - next), false)
    }
}

/// Exact Rust heap bytes owned by a Stage-2 [`BrokenParagraph`] alone (excluding Stage-1).
#[inline]
pub(crate) fn stage2_heap_bytes(layout: &BrokenParagraph) -> usize {
    layout
        .heap_bytes()
        .saturating_add(2 * std::mem::size_of::<usize>())
}

/// Exact Rust heap bytes owned by a [`BrokenParagraph`] including its Stage-1 [`ShapedParagraph`].
#[inline]
pub(crate) fn layout_heap_bytes(layout: &BrokenParagraph) -> usize {
    let base = stage2_heap_bytes(layout);
    if layout.has_styles_or_lines() {
        base.saturating_add(shaped_heap_bytes(&layout.shaped))
    } else {
        base
    }
}

/// Exact Rust heap bytes owned by a Stage-1 [`ShapedParagraph`].
#[inline]
pub(crate) fn shaped_heap_bytes(shaped: &ShapedParagraph) -> usize {
    shaped
        .heap_bytes()
        .saturating_add(2 * std::mem::size_of::<usize>())
}

/// Container-only Rust-heap bytes for a [`RunLayout`] (excluding `self.layout`, which is tracked
/// by pointer in [`LayoutTracker`]).
#[inline]
fn run_meta_bytes(r: &RunLayout) -> u32 {
    let coords_bytes: usize = r
        .faces
        .iter()
        .map(|f| f.coords.capacity().saturating_mul(std::mem::size_of::<i16>()))
        .sum();
    std::mem::size_of::<RunLayout>()
        .saturating_add(2 * std::mem::size_of::<usize>())
        .saturating_add(
            r.graphemes
                .capacity()
                .saturating_mul(std::mem::size_of::<(u32, f32, u32)>()),
        )
        .saturating_add(
            r.faces
                .capacity()
                .saturating_mul(std::mem::size_of::<crate::layout::run::RunFace>()),
        )
        .saturating_add(
            r.glyphs
                .capacity()
                .saturating_mul(std::mem::size_of::<crate::layout::run::RunGlyph>()),
        )
        .saturating_add(coords_bytes)
        .min(u32::MAX as usize) as u32
}

/// Type-erased weak liveness probe for an evicted `Rc` layout still held externally
/// (`Rc::strong_count > 1`) after its active cache refcount reaches zero.
pub(crate) enum DetachedWeak {
    Shaped(ArcWeak<ShapedParagraph>),
    Layout(Weak<BrokenParagraph>),
    Paragraph(Weak<Vec<Paragraph>>),
    Run(Weak<RunLayout>),
}

impl DetachedWeak {
    #[inline]
    fn is_alive(&self) -> bool {
        match self {
            Self::Shaped(w) => w.strong_count() > 0,
            Self::Layout(w) => w.strong_count() > 0,
            Self::Paragraph(w) => w.strong_count() > 0,
            Self::Run(w) => w.strong_count() > 0,
        }
    }
}

struct ActiveEntry {
    active_refs: u32,
    cost: u32,
}

struct DetachedEntry {
    weak: DetachedWeak,
    cost: u32,
}

/// Shared pointer-keyed `LAYOUTS_GAUGE` tracker owned via `Rc<RefCell<LayoutTracker>>` across a
/// `TextSystem`'s `layouts`, `elisions`, `paragraphs`, and `runs` caches.
///
/// Each unique `Rc<Layout<Ink>>` pointer (plus `ParagraphLayout` / `RunLayout` containers) is
/// charged to `LAYOUTS_GAUGE` at most once across all caches. Only when a pointer's active cache
/// refcount reaches `0` does it either release its gauge charge (if `strong_count == 1`) or
/// transfer once into the amortized-pruning detached map (if an external owner still pins it).
pub(crate) struct LayoutTracker {
    active: HashMap<usize, ActiveEntry>,
    active_bytes: u64,
    active_gauge: procwatch::Lease,
    detached: HashMap<usize, DetachedEntry>,
    detached_bytes: u64,
    next_prune_at: usize,
    detached_gauge: procwatch::Lease,
}

/// Shared handle to a [`LayoutTracker`], or an inert allocation-free empty sentinel for
/// [`crate::TextSystem::empty`].
#[derive(Clone)]
pub(crate) struct LayoutTrackerHandle(pub(super) Option<Rc<RefCell<LayoutTracker>>>);

impl LayoutTrackerHandle {
    #[inline]
    pub(crate) fn with_mut(&self, f: impl FnOnce(&mut LayoutTracker)) {
        if let Some(rc) = &self.0 {
            f(&mut rc.borrow_mut());
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn with_or_default<R: Default>(&self, f: impl FnOnce(&LayoutTracker) -> R) -> R {
        self.0.as_ref().map_or_else(R::default, |rc| f(&rc.borrow()))
    }
}

impl LayoutTracker {
    pub(crate) fn shared() -> LayoutTrackerHandle {
        LayoutTrackerHandle(Some(Rc::new(RefCell::new(Self {
            active: HashMap::default(),
            active_bytes: 0,
            active_gauge: procwatch::Lease::empty(&LAYOUTS_GAUGE),
            detached: HashMap::default(),
            detached_bytes: 0,
            next_prune_at: DETACHED_PRUNE_FLOOR,
            detached_gauge: procwatch::Lease::empty(&LAYOUTS_GAUGE),
        }))))
    }

    /// Inert allocation-free tracker sentinel for [`crate::TextSystem::empty`].
    #[inline]
    pub(crate) const fn empty() -> LayoutTrackerHandle {
        LayoutTrackerHandle(None)
    }

    #[inline]
    fn sync_active_gauge(&mut self) {
        self.active_gauge
            .set(self.active_bytes.min(usize::MAX as u64) as usize);
    }

    #[inline]
    fn sync_detached_gauge(&mut self) {
        self.detached_gauge
            .set(self.detached_bytes.min(usize::MAX as u64) as usize);
    }

    #[inline] pub(super) fn detached_cost(&self, addr: usize) -> Option<u32> { self.detached.get(&addr).map(|e| e.cost) }
    #[inline] pub(super) fn active_refs(&self, addr: usize) -> u32 { self.active.get(&addr).map_or(0, |e| e.active_refs) }
    #[inline] pub(super) fn is_tracked(&self, addr: usize) -> bool { self.active.contains_key(&addr) || self.detached.contains_key(&addr) }
    #[inline] pub(super) fn remove_active_exact(&mut self, addr: usize) -> u32 {
        match self.active.remove(&addr) { Some(e) => { self.active_bytes = self.active_bytes.saturating_sub(u64::from(e.cost)); e.cost } None => 0 }
    }

    /// Releases `addr` from `active` without detaching and returns the byte cost released when
    /// `active_refs` reached `0` (used before `Rc::try_unwrap` during incremental retirement).
    #[inline]
    pub(super) fn release_active_for_retire(&mut self, addr: usize) -> u32 {
        if !procwatch::gauges_enabled() {
            return 0;
        }
        let cost = match self.active.entry(addr) {
            std::collections::hash_map::Entry::Occupied(mut occ) => {
                let e = occ.get_mut();
                if e.active_refs > 1 {
                    e.active_refs -= 1;
                    return 0;
                }
                let cost = e.cost;
                occ.remove();
                cost
            }
            std::collections::hash_map::Entry::Vacant(_) => return 0,
        };
        self.active_bytes = self.active_bytes.saturating_sub(u64::from(cost));
        self.sync_active_gauge();
        cost
    }

    /// Decrements `active[addr]`'s recorded byte cost in O(1) after an in-place `Vec<Paragraph>`
    /// shrink without releasing or detaching inner shaped `Rc<Layout<Ink>>`s.
    #[inline]
    pub(super) fn shrink_active_paragraph(
        &mut self,
        addr: usize,
        old_meta: u32,
        new_meta: u32,
        is_whole: bool,
    ) {
        if !procwatch::gauges_enabled() || new_meta >= old_meta {
            return;
        }
        let Some(e) = self.active.get_mut(&addr) else {
            return;
        };
        let delta = old_meta - new_meta;
        let new_cost = if is_whole {
            e.cost.saturating_sub(delta).max(e.cost.min(new_meta))
        } else {
            e.cost.min(new_meta)
        };
        if new_cost < e.cost {
            self.active_bytes = self.active_bytes.saturating_sub(u64::from(e.cost - new_cost));
            e.cost = new_cost;
            self.sync_active_gauge();
        }
    }

    /// Temporarily removes a detached `Paragraph` weak entry for `addr` so `Rc::weak_count`
    /// drops to `0` before attempting an in-place `Vec<Paragraph>` shrink.
    #[inline]
    pub(super) fn take_detached_paragraph(&mut self, addr: usize) -> Option<u32> {
        let entry = self.detached.remove(&addr)?;
        if !matches!(entry.weak, DetachedWeak::Paragraph(_)) {
            self.detached.insert(addr, entry);
            return None;
        }
        self.detached_bytes = self.detached_bytes.saturating_sub(u64::from(entry.cost));
        self.sync_detached_gauge();
        Some(entry.cost)
    }

    /// Re-inserts a detached `Paragraph` weak entry removed by [`Self::take_detached_paragraph`]
    /// with its updated (or original) byte cost.
    #[inline]
    pub(super) fn restore_detached_paragraph(
        &mut self,
        addr: usize,
        weak: DetachedWeak,
        cost: u32,
    ) {
        if !procwatch::gauges_enabled() || cost == 0 {
            return;
        }
        self.track_detached(addr, weak, cost);
    }
    /// Adjusts an `active` or `detached` entry's recorded cost in `O(1)` after lazy inline glyph
    /// allocation or oversized shrink.
    #[inline]
    pub(super) fn adjust_ptr(&mut self, addr: usize, delta: i64) {
        if !procwatch::gauges_enabled() || delta == 0 {
            return;
        }
        if let Some(e) = self.active.get_mut(&addr) {
            let (next, diff_bytes, grew) = apply_cost_delta(e.cost, delta);
            if diff_bytes > 0 {
                e.cost = next;
                if grew {
                    self.active_bytes = self.active_bytes.saturating_add(diff_bytes);
                } else {
                    self.active_bytes = self.active_bytes.saturating_sub(diff_bytes);
                }
                self.sync_active_gauge();
            }
            return;
        }
        if let Some(e) = self.detached.get_mut(&addr) {
            let (next, diff_bytes, grew) = apply_cost_delta(e.cost, delta);
            if diff_bytes > 0 {
                e.cost = next;
                if grew {
                    self.detached_bytes = self.detached_bytes.saturating_add(diff_bytes);
                } else {
                    self.detached_bytes = self.detached_bytes.saturating_sub(diff_bytes);
                }
                self.sync_detached_gauge();
            }
        }
    }

    /// Charges `addr` once across all caches sharing this tracker, moving it out of `detached` if
    /// it was previously evicted while externally pinned.
    pub(super) fn acquire_ptr(&mut self, addr: usize, cost: u32) {
        if !procwatch::gauges_enabled() || cost == 0 {
            return;
        }
        if let Some(prev_detached) = self.detached.remove(&addr) {
            self.detached_bytes = self.detached_bytes.saturating_sub(prev_detached.cost as u64);
            self.sync_detached_gauge();
        }
        match self.active.entry(addr) {
            std::collections::hash_map::Entry::Occupied(mut occ) => {
                let e = occ.get_mut();
                e.active_refs = e.active_refs.saturating_add(1);
                if cost > e.cost {
                    self.active_bytes = self.active_bytes.saturating_add((cost - e.cost) as u64);
                    e.cost = cost;
                    self.sync_active_gauge();
                }
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                vac.insert(ActiveEntry {
                    active_refs: 1,
                    cost,
                });
                self.active_bytes = self.active_bytes.saturating_add(cost as u64);
                self.sync_active_gauge();
            }
        }
    }

    /// Decrements `addr`'s active cache refcount; only when it reaches `0` does it release its
    /// active gauge charge and, if `detach()` yields a live weak handle, transfer once into
    /// `detached`.
    pub(super) fn release_ptr(&mut self, addr: usize, detach: impl FnOnce() -> Option<DetachedWeak>) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let cost = match self.active.entry(addr) {
            std::collections::hash_map::Entry::Occupied(mut occ) => {
                let e = occ.get_mut();
                if e.active_refs > 1 {
                    e.active_refs -= 1;
                    return;
                }
                let cost = e.cost;
                occ.remove();
                cost
            }
            std::collections::hash_map::Entry::Vacant(_) => return,
        };
        self.active_bytes = self.active_bytes.saturating_sub(cost as u64);
        self.sync_active_gauge();
        if let Some(weak) = detach() {
            self.track_detached(addr, weak, cost);
        }
    }

    /// Records a detached externally-pinned layout and triggers amortized pruning whenever
    /// `detached.len() >= next_prune_at` so unreferenced `layout_live()` misses stay bounded.
    fn track_detached(&mut self, addr: usize, weak: DetachedWeak, cost: u32) {
        if cost == 0 {
            return;
        }
        if let Some(prev) = self.detached.insert(addr, DetachedEntry { weak, cost }) {
            self.detached_bytes = self.detached_bytes.saturating_sub(prev.cost as u64);
        }
        self.detached_bytes = self.detached_bytes.saturating_add(cost as u64);
        if self.detached.len() >= self.next_prune_at {
            self.prune_detached();
        } else {
            self.sync_detached_gauge();
        }
    }

    pub(crate) fn prune_detached(&mut self) {
        if !procwatch::gauges_enabled() || self.detached.is_empty() {
            return;
        }
        let bytes = &mut self.detached_bytes;
        self.detached.retain(|_, e| {
            if e.weak.is_alive() {
                true
            } else {
                *bytes = bytes.saturating_sub(e.cost as u64);
                false
            }
        });
        if self.detached.is_empty() {
            self.detached.shrink_to(0);
        }
        self.next_prune_at = self
            .detached
            .len()
            .saturating_mul(2)
            .max(DETACHED_PRUNE_FLOOR);
        self.sync_detached_gauge();
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn active_gauge_bytes(&self) -> usize {
        self.active_gauge.bytes()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn detached_bytes(&self) -> usize {
        self.detached_bytes.min(usize::MAX as u64) as usize
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn detached_len(&self) -> usize {
        self.detached
            .values()
            .filter(|e| !matches!(e.weak, DetachedWeak::Shaped(_)))
            .count()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn detached_gauge_bytes(&self) -> usize {
        self.detached_gauge.bytes()
    }
}

/// Structural byte-cost and pointer-deduplicated `LAYOUTS_GAUGE` hooks for values cached in
/// [`Cache`].
pub(crate) trait CacheValue {
    /// Structural/estimated heap byte cost stored on `Entry::cost` for SLRU budgeting.
    fn layout_cost(&self, text_len: usize) -> usize;

    /// Non-tracker per-entry bytes accounted directly on `Cache::gauge` (`0` for refcounted
    /// layouts accounted through `LayoutTracker`; `entry_cost` for plain test scalars).
    #[inline]
    fn direct_gauge_bytes(&self, _entry_cost: u32) -> usize {
        0
    }

    #[inline] fn tracker_acquire(&self, _tracker: &mut LayoutTracker, _entry_cost: u32) {}
    #[inline] fn tracker_release(&self, _tracker: &mut LayoutTracker) {}
    #[inline] fn tracker_acquire_whole(&self, tracker: &mut LayoutTracker, entry_cost: u32) -> bool { self.tracker_acquire(tracker, entry_cost); false }
    #[inline] fn tracker_release_whole(&self, tracker: &mut LayoutTracker) { self.tracker_release(tracker); }
    #[inline] fn stamp_shape_key(&self, _shape: u64) {}
    #[inline] fn stamp_cache_key(&self, _key: u64) {}
}

impl<T: CacheValue> Entry<T> {
    #[inline] pub(super) fn acquire_in_tracker(&mut self, tr: &mut LayoutTracker) { if self.is_tracked_whole() { if !self.value.tracker_acquire_whole(tr, self.cost) { self.prepared &= !super::TRACKED_WHOLE_BIT; } } else { self.value.tracker_acquire(tr, self.cost); } }
    #[inline] pub(super) fn release_from_tracker(&self, tr: &mut LayoutTracker) { if self.is_tracked_whole() { self.value.tracker_release_whole(tr); } else { self.value.tracker_release(tr); } }
}

impl CacheValue for Arc<ShapedParagraph> {
    fn layout_cost(&self, text_len: usize) -> usize {
        if self.runs.is_empty() && self.span_metrics.is_empty() && self.text_len == 0 && text_len > 0 {
            return estimate_layout_bytes(text_len);
        }
        shaped_heap_bytes(self)
    }

    #[inline]
    fn tracker_acquire(&self, tracker: &mut LayoutTracker, entry_cost: u32) {
        tracker.acquire_ptr(Arc::as_ptr(self).addr(), entry_cost);
    }

    #[inline]
    fn tracker_release(&self, tracker: &mut LayoutTracker) {
        tracker.release_ptr(Arc::as_ptr(self).addr(), || {
            (Arc::strong_count(self) > 1).then(|| DetachedWeak::Shaped(Arc::downgrade(self)))
        });
    }
}

impl CacheValue for Rc<BrokenParagraph> {
    fn layout_cost(&self, text_len: usize) -> usize {
        // Synthetic unit tests construct `Entry::new(Rc::new(BrokenParagraph::default()), g, 500, ..)`
        // with an unshaped empty layout and non-zero synthetic `text_len`.
        if !self.has_styles_or_lines() && text_len > 0 {
            return estimate_layout_bytes(text_len);
        }
        // When an alternate width shares an already-cached Stage-1 `Arc<ShapedParagraph>`,
        // charge only the incremental Stage-2 `BrokenParagraph` bytes so `Cache::bytes` matches
        // `LayoutTracker`'s deduplicated physical RAM footprint.
        if self.has_styles_or_lines() && Arc::strong_count(&self.shaped) > 1 {
            return stage2_heap_bytes(self);
        }
        layout_heap_bytes(self)
    }

    #[inline]
    fn stamp_shape_key(&self, shape: u64) {
        if shape != 0 {
            self.cache_shape_key.set(shape);
        }
    }

    #[inline]
    fn stamp_cache_key(&self, key: u64) {
        self.cache_key.set(key);
    }

    #[inline]
    fn tracker_acquire(&self, tracker: &mut LayoutTracker, entry_cost: u32) {
        if self.has_styles_or_lines() {
            let s_cost = shaped_heap_bytes(&self.shaped).min(u32::MAX as usize) as u32;
            let l_base = stage2_heap_bytes(self).min(u32::MAX as usize) as u32;
            let l_cost = if entry_cost >= l_base.saturating_add(s_cost) {
                entry_cost - s_cost
            } else {
                entry_cost.max(l_base)
            };
            tracker.acquire_ptr(Rc::as_ptr(self).addr(), l_cost);
            tracker.acquire_ptr(Arc::as_ptr(&self.shaped).addr(), s_cost);
        } else {
            tracker.acquire_ptr(Rc::as_ptr(self).addr(), entry_cost);
        }
    }

    #[inline]
    fn tracker_release(&self, tracker: &mut LayoutTracker) {
        let pinned = Rc::strong_count(self) > 1;
        tracker.release_ptr(Rc::as_ptr(self).addr(), || {
            pinned.then(|| DetachedWeak::Layout(Rc::downgrade(self)))
        });
        if self.has_styles_or_lines() {
            let s_pinned = pinned || Arc::strong_count(&self.shaped) > 1;
            tracker.release_ptr(Arc::as_ptr(&self.shaped).addr(), || {
                s_pinned.then(|| DetachedWeak::Shaped(Arc::downgrade(&self.shaped)))
            });
        }
    }
}

impl CacheValue for CachedElision {
    fn layout_cost(&self, text_len: usize) -> usize {
        if !self.layout.has_styles_or_lines() && text_len > 0 {
            return estimate_layout_bytes(text_len);
        }
        layout_heap_bytes(&self.layout)
    }

    #[inline]
    fn tracker_acquire(&self, tracker: &mut LayoutTracker, entry_cost: u32) {
        self.layout.tracker_acquire(tracker, entry_cost);
    }

    #[inline]
    fn tracker_release(&self, tracker: &mut LayoutTracker) {
        self.layout.tracker_release(tracker);
    }
}

impl CacheValue for Rc<RunLayout> {
    fn layout_cost(&self, text_len: usize) -> usize {
        estimate_layout_bytes(text_len)
    }

    fn tracker_acquire(&self, tracker: &mut LayoutTracker, _entry_cost: u32) {
        tracker.acquire_ptr(Rc::as_ptr(self).addr(), run_meta_bytes(self));
        let l_cost = layout_heap_bytes(&self.layout).min(u32::MAX as usize) as u32;
        self.layout.tracker_acquire(tracker, l_cost);
    }

    fn tracker_release(&self, tracker: &mut LayoutTracker) {
        let run_pinned = Rc::strong_count(self) > 1;
        tracker.release_ptr(Rc::as_ptr(self).addr(), || {
            run_pinned.then(|| DetachedWeak::Run(Rc::downgrade(self)))
        });
        self.layout.tracker_release(tracker);
    }
}

#[cfg(test)]
impl CacheValue for u32 {
    #[inline] fn layout_cost(&self, text_len: usize) -> usize { estimate_layout_bytes(text_len) }
    #[inline] fn direct_gauge_bytes(&self, entry_cost: u32) -> usize { entry_cost as usize }
}

#[cfg(test)]
impl CacheValue for () {
    #[inline] fn layout_cost(&self, text_len: usize) -> usize { estimate_layout_bytes(text_len) }
    #[inline] fn direct_gauge_bytes(&self, entry_cost: u32) -> usize { entry_cost as usize }
}

impl<T: CacheValue> Cache<T> {
    #[inline]
    pub(crate) fn insert(&mut self, k: u64, mut v: Entry<T>) -> Option<Entry<T>> {
        if !v.is_promoted()
            && v.shape != 0
            && self.ghost.as_deref().is_some_and(|g| g.contains(v.shape))
        {
            v.prepared |= PROMOTED_BIT;
        }
        v.value.stamp_shape_key(v.shape);
        v.value.stamp_cache_key(k);
        let (v_used, v_cost, v_promoted) = (v.used, v.cost, v.is_promoted());
        let added = v_cost as u64;
        let added_direct = v.value.direct_gauge_bytes(v_cost) as u64;
        if procwatch::gauges_enabled() {
            self.tracker.with_mut(|tr| v.acquire_in_tracker(tr));
        }
        let prev = self.map.insert(k, v);
        if let Some(l1) = self.l1.as_deref_mut() { l1.evict_slot(k); }
        self.l1_len = self.map.len();
        if let Some(old) = &prev {
            self.note_removed_entry(old.used, old.cost, old.is_promoted());
            self.bytes -= old.cost as u64;
            self.direct_bytes -= old.value.direct_gauge_bytes(old.cost) as u64;
            if procwatch::gauges_enabled() {
                self.tracker.with_mut(|tr| old.release_from_tracker(tr));
            }
        }
        self.note_used_after_insert(v_used, v_cost);
        if !v_promoted {
            self.note_prob_entry(k, v_used, v_cost);
        }
        self.bytes += added;
        self.direct_bytes += added_direct;
        self.sync_gauge();
        prev
    }

    #[inline]
    pub(crate) fn remove(&mut self, k: &u64) -> Option<Entry<T>> {
        let prev = self.map.remove(k)?;
        if let Some(l1) = self.l1.as_deref_mut() {
            l1.evict_slot(*k);
        }
        self.l1_len = self.map.len();
        self.note_removed_entry(prev.used, prev.cost, prev.is_promoted());
        self.bytes -= prev.cost as u64;
        self.direct_bytes -= prev.value.direct_gauge_bytes(prev.cost) as u64;
        self.sync_gauge();
        if procwatch::gauges_enabled() {
            self.tracker.with_mut(|tr| prev.release_from_tracker(tr));
        }
        Some(prev)
    }

    #[inline]
    pub(crate) fn retain(&mut self, mut f: impl FnMut(&u64, &mut Entry<T>) -> bool) {
        let tracker = &self.tracker;
        let bytes = &mut self.bytes;
        let direct_bytes = &mut self.direct_bytes;
        let used_gen = self.used_gen;
        let used_gen_bytes = &mut self.used_gen_bytes;
        let prob_bytes = &mut self.prob_bytes;
        let map = &mut self.map;
        if procwatch::gauges_enabled() && tracker.0.is_some() {
            tracker.with_mut(|tr| {
                for (_, e) in map.extract_if(|k, e| !f(k, e)) {
                    *bytes -= e.cost as u64;
                    *direct_bytes -= e.value.direct_gauge_bytes(e.cost) as u64;
                    if e.used == used_gen { *used_gen_bytes = used_gen_bytes.saturating_sub(e.cost as u64); }
                    if !e.is_promoted() { *prob_bytes = prob_bytes.saturating_sub(e.cost as u64); }
                    e.release_from_tracker(tr);
                }
                tr.prune_detached();
            });
        } else {
            for (_, e) in map.extract_if(|k, e| !f(k, e)) {
                *bytes -= e.cost as u64;
                *direct_bytes -= e.value.direct_gauge_bytes(e.cost) as u64;
                if e.used == used_gen { *used_gen_bytes = used_gen_bytes.saturating_sub(e.cost as u64); }
                if !e.is_promoted() { *prob_bytes = prob_bytes.saturating_sub(e.cost as u64); }
            }
        }
        if let Some(l1) = self.l1.as_deref_mut() {
            l1.invalidate_all();
        }
        self.l1_len = self.map.len();
        self.clear_prob_if_empty();
        self.sync_gauge();
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.hints = None;
        self.recycle = None;
        self.ephemeral = None;
        if let Some(mut retired) = self.retired.take() {
            retired.flush_all(None);
        }
        self.clear_culled_shapes();
        self.ghost = None;
        self.l1 = None;
        self.l1_len = 0;
        self.evict_scratch = None;
        self.reset_prob_ring();
        self.has_probationary = false;
        self.used_gen = 0;
        self.used_gen_bytes = 0;
        self.oldest_prob_gen = 0;
        self.prob_bytes = 0;
        if procwatch::gauges_enabled() && self.tracker.0.is_some() {
            let map = &mut self.map;
            self.tracker.with_mut(|tr| { for (_, e) in map.drain() { e.release_from_tracker(tr); } tr.prune_detached(); });
        } else { self.map.clear(); }
        self.bytes = 0;
        self.direct_bytes = 0;
        self.sync_gauge();
    }
}

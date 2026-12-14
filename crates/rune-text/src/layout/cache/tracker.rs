//! Unified pointer-keyed `LAYOUTS_GAUGE` ownership tracker, amortized detached-`Rc` pruning,
//! and O(lines + runs) structural byte estimation for `parley::Layout<Ink>`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use rune_core::HashMap;

use super::{Cache, CachedElision, Entry, LAYOUTS_GAUGE, PROMOTED_BIT, estimate_layout_bytes};
use crate::{Ink, Layout, Paragraph, ParagraphLayout, RunLayout};

/// Minimum entry count in `LayoutTracker::detached` before `track_detached` runs an amortized
/// prune pass (preventing unbounded dead-`Weak` growth under `layout_live()` churn with no
/// intervening `end_commit()` / `rest()`).
const DETACHED_PRUNE_FLOOR: usize = 64;

/// Power-of-two capacity heuristic for `Vec::push`-grown backing arrays inside
/// `parley::LayoutData` (`0` when empty, else `len.next_power_of_two().max(4)`).
#[inline]
fn vec_growth_cap(len: usize) -> usize {
    if len == 0 {
        0
    } else {
        len.checked_next_power_of_two().unwrap_or(len).max(4)
    }
}

/// Capacity heuristic for `ShapedText::runs` / `ShapedText::fonts`, which `parley_engine`
/// reserves with `reserve_exact(1)` on the first entry and grows by powers of two afterwards.
#[inline]
fn exact_one_or_growth_cap(len: usize) -> usize {
    match len {
        0 => 0,
        1 => 1,
        n => n.checked_next_power_of_two().unwrap_or(n).max(4),
    }
}

/// Conservative per-element sizes for `parley::LayoutData` internal structs whose fields are
/// `pub(crate)` in `parley` 0.12 (paired with exact `size_of` for public `parley` /
/// `parley_engine` types in [`layout_heap_bytes`]).
const STYLE_METRICS_SIZE: usize = 32;
const RUN_DATA_SIZE: usize = 80;
const LAYOUT_ITEM_SIZE: usize = 2 * std::mem::size_of::<usize>();
const LINE_DATA_SIZE: usize = std::mem::size_of::<parley::LineMetrics>() + 64;
const LINE_ITEM_DATA_SIZE: usize = 5 * std::mem::size_of::<usize>();
const LAYOUT_INLINE_BOX_SIZE: usize = std::mem::size_of::<parley::InlineBox>() + 8;

/// Computes an **O(lines + runs)** structural heap-byte estimate for a shaped
/// `Rc<parley::Layout<Ink>>` from its public accessors (`text_len`, `styles`, `inline_boxes`,
/// `lines`, `runs`, distinct fonts, and variation coordinates) plus `RcInner<Layout<Ink>>` and
/// power-of-two `Vec` growth assumptions—without traversing clusters or glyphs.
///
/// Because `parley::Layout`'s inner `Vec` capacities are `pub(crate)` inside `parley`, this is a
/// structural size estimate (unlike [`crate::CustomTextLayout::heap_bytes`], which measures exact
/// `Vec::capacity()`).
pub(crate) fn layout_heap_bytes(layout: &Layout<Ink>) -> usize {
    let rc_base =
        std::mem::size_of::<Layout<Ink>>().saturating_add(2 * std::mem::size_of::<usize>());
    let text_len = layout.text_len();
    let styles_len = layout.styles().len();
    let inline_boxes_len = layout.inline_boxes().len();
    let lines_len = layout.len();

    let mut line_items_len = 0usize;
    let mut shaped_runs = 0usize;
    let mut coords_len = 0usize;

    let mut seen_fonts = [(0u64, 0u32); 8];
    let mut distinct_fonts = 0usize;

    let mut prev_run_end = usize::MAX;
    let mut prev_font_key = (0u64, 0u32);
    let mut prev_size_bits = 0u32;
    let mut prev_rtl = false;

    for line in layout.lines() {
        line_items_len = line_items_len.saturating_add(line.len());
        for run in line.runs() {
            let font = run.font();
            let font_key = (font.data.id(), font.index);
            let size_bits = run.font_size().to_bits();
            let rtl = run.is_rtl();
            let range = run.text_range();
            let is_continuation = run.index() == 0
                && range.start == prev_run_end
                && font_key == prev_font_key
                && size_bits == prev_size_bits
                && rtl == prev_rtl;
            if !is_continuation {
                shaped_runs = shaped_runs.saturating_add(1);
                coords_len = coords_len.saturating_add(run.normalized_coords().len());
            }
            prev_run_end = range.end;
            prev_font_key = font_key;
            prev_size_bits = size_bits;
            prev_rtl = rtl;

            let checked = distinct_fonts.min(seen_fonts.len());
            if !seen_fonts[..checked].contains(&font_key) {
                if distinct_fonts < seen_fonts.len() {
                    seen_fonts[distinct_fonts] = font_key;
                }
                distinct_fonts = distinct_fonts.saturating_add(1);
            }
        }
    }

    // `ShapedText::reserve` allocates exact capacity for `characters` and `shaped_clusters`.
    let characters_bytes =
        text_len.saturating_mul(std::mem::size_of::<parley_engine::shape::Character>());
    let clusters_bytes =
        text_len.saturating_mul(std::mem::size_of::<parley_engine::shape::ShapedCluster>());
    let shaped_runs_bytes = exact_one_or_growth_cap(shaped_runs)
        .saturating_mul(std::mem::size_of::<parley_engine::ShapedRun>());
    let run_data_bytes = vec_growth_cap(shaped_runs).saturating_mul(RUN_DATA_SIZE);
    let items_bytes = vec_growth_cap(shaped_runs.saturating_add(inline_boxes_len))
        .saturating_mul(LAYOUT_ITEM_SIZE);
    let fonts_bytes = exact_one_or_growth_cap(distinct_fonts)
        .saturating_mul(std::mem::size_of::<parley_engine::FontInstance>());
    let coords_bytes = vec_growth_cap(coords_len)
        .saturating_mul(std::mem::size_of::<parley_engine::NormalizedCoord>());
    let styles_bytes =
        vec_growth_cap(styles_len).saturating_mul(std::mem::size_of::<parley::Style<Ink>>());
    let style_metrics_bytes = vec_growth_cap(styles_len).saturating_mul(STYLE_METRICS_SIZE);
    let inline_boxes_bytes =
        vec_growth_cap(inline_boxes_len).saturating_mul(LAYOUT_INLINE_BOX_SIZE);
    let lines_bytes = vec_growth_cap(lines_len).saturating_mul(LINE_DATA_SIZE);
    let line_items_bytes = vec_growth_cap(line_items_len).saturating_mul(LINE_ITEM_DATA_SIZE);

    rc_base
        .saturating_add(characters_bytes)
        .saturating_add(clusters_bytes)
        .saturating_add(shaped_runs_bytes)
        .saturating_add(run_data_bytes)
        .saturating_add(items_bytes)
        .saturating_add(fonts_bytes)
        .saturating_add(coords_bytes)
        .saturating_add(styles_bytes)
        .saturating_add(style_metrics_bytes)
        .saturating_add(inline_boxes_bytes)
        .saturating_add(lines_bytes)
        .saturating_add(line_items_bytes)
}

/// Container-only Rust-heap bytes for a [`ParagraphLayout`] (excluding its inner shaped
/// `Rc<Layout<Ink>>`s, which are tracked individually by pointer in [`LayoutTracker`]).
#[inline]
fn paragraph_meta_bytes(pl: &ParagraphLayout) -> u32 {
    std::mem::size_of::<ParagraphLayout>()
        .saturating_add(2 * std::mem::size_of::<usize>())
        .saturating_add(
            pl.paragraphs
                .capacity()
                .saturating_mul(std::mem::size_of::<Paragraph>()),
        )
        .min(u32::MAX as usize) as u32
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
    Layout(Weak<Layout<Ink>>),
    Paragraph(Weak<ParagraphLayout>),
    Run(Weak<RunLayout>),
}

impl DetachedWeak {
    #[inline]
    fn is_alive(&self) -> bool {
        match self {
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
    #[inline] pub(super) fn remove_active_exact(&mut self, addr: usize) -> u32 {
        match self.active.remove(&addr) { Some(e) => { self.active_bytes = self.active_bytes.saturating_sub(u64::from(e.cost)); e.cost } None => 0 }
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
        self.detached.len()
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
    #[inline] fn tracker_acquire_whole(&self, tracker: &mut LayoutTracker, entry_cost: u32) { self.tracker_acquire(tracker, entry_cost); }
    #[inline] fn tracker_release_whole(&self, tracker: &mut LayoutTracker) { self.tracker_release(tracker); }
}

impl<T: CacheValue> Entry<T> {
    #[inline] pub(super) fn acquire_in_tracker(&self, tr: &mut LayoutTracker) { if self.is_tracked_whole() { self.value.tracker_acquire_whole(tr, self.cost); } else { self.value.tracker_acquire(tr, self.cost); } }
    #[inline] pub(super) fn release_from_tracker(&self, tr: &mut LayoutTracker) { if self.is_tracked_whole() { self.value.tracker_release_whole(tr); } else { self.value.tracker_release(tr); } }
}

impl CacheValue for Rc<Layout<Ink>> {
    fn layout_cost(&self, text_len: usize) -> usize {
        // Synthetic unit tests construct `Entry::new(Rc::new(Layout::default()), g, 500, ..)`
        // with an unshaped empty layout and non-zero synthetic `text_len`. Real shaped layouts
        // carry at least one style, line, or non-zero `text_len()`.
        if self.styles().is_empty() && self.is_empty() && self.text_len() == 0 && text_len > 0 {
            return estimate_layout_bytes(text_len);
        }
        layout_heap_bytes(self)
    }

    #[inline]
    fn tracker_acquire(&self, tracker: &mut LayoutTracker, entry_cost: u32) {
        tracker.acquire_ptr(Rc::as_ptr(self).addr(), entry_cost);
    }

    #[inline]
    fn tracker_release(&self, tracker: &mut LayoutTracker) {
        tracker.release_ptr(Rc::as_ptr(self).addr(), || {
            (Rc::strong_count(self) > 1).then(|| DetachedWeak::Layout(Rc::downgrade(self)))
        });
    }
}

impl CacheValue for CachedElision {
    fn layout_cost(&self, text_len: usize) -> usize {
        if self.layout.styles().is_empty()
            && self.layout.is_empty()
            && self.layout.text_len() == 0
            && text_len > 0
        {
            return estimate_layout_bytes(text_len);
        }
        // `CachedElision`'s own fields sit inline inside `elisions.map_bytes()`; only its
        // refcounted `Layout<Ink>` allocation is tracked separately.
        layout_heap_bytes(&self.layout)
    }

    #[inline]
    fn tracker_acquire(&self, tracker: &mut LayoutTracker, entry_cost: u32) {
        tracker.acquire_ptr(Rc::as_ptr(&self.layout).addr(), entry_cost);
    }

    #[inline]
    fn tracker_release(&self, tracker: &mut LayoutTracker) {
        tracker.release_ptr(Rc::as_ptr(&self.layout).addr(), || {
            (Rc::strong_count(&self.layout) > 1)
                .then(|| DetachedWeak::Layout(Rc::downgrade(&self.layout)))
        });
    }
}

impl CacheValue for Rc<ParagraphLayout> {
    fn layout_cost(&self, text_len: usize) -> usize {
        // `ParagraphLayout::cache_cost` packs shaped text bytes, per-paragraph base cost, and
        // metadata into `LAYOUT_PER_BYTE` units for SLRU budgeting.
        estimate_layout_bytes(text_len)
    }

    fn tracker_acquire(&self, tracker: &mut LayoutTracker, _entry_cost: u32) {
        let meta = paragraph_meta_bytes(self);
        tracker.acquire_ptr(Rc::as_ptr(self).addr(), meta);
        let (mut total, mut blank_buf, mut blank_len) = (u64::from(meta), [0usize; 4], 0usize);
        let mut blank_overflow: Option<rustc_hash::FxHashSet<usize>> = None;
        for p in self.paragraphs.iter() {
            if p.is_shaped() {
                let addr = Rc::as_ptr(&p.layout).addr();
                let cost = layout_heap_bytes(&p.layout).min(u32::MAX as usize) as u32;
                tracker.acquire_ptr(addr, cost);
                if p.start == p.end {
                    if blank_buf[..blank_len].contains(&addr) { continue; }
                    if blank_len < blank_buf.len() { blank_buf[blank_len] = addr; blank_len += 1; }
                    else if !blank_overflow.get_or_insert_with(rustc_hash::FxHashSet::default).insert(addr) { continue; }
                }
                total = total.saturating_add(u64::from(cost));
            }
        }
        self.set_tracked_bytes(total.min(u32::MAX as u64) as u32);
    }
    fn tracker_acquire_whole(&self, tracker: &mut LayoutTracker, _entry_cost: u32) {
        let full = match self.tracked_bytes() { 0 => paragraph_meta_bytes(self), b => b };
        tracker.acquire_ptr(Rc::as_ptr(self).addr(), full);
    }
    fn tracker_release_whole(&self, tracker: &mut LayoutTracker) {
        let pinned = Rc::strong_count(self) > 1;
        tracker.release_ptr(Rc::as_ptr(self).addr(), || pinned.then(|| DetachedWeak::Paragraph(Rc::downgrade(self))));
    }
    fn tracker_release(&self, tracker: &mut LayoutTracker) {
        let pinned = Rc::strong_count(self) > 1;
        if pinned && try_release_standalone_paragraph(self, tracker) { return; }
        tracker.release_ptr(Rc::as_ptr(self).addr(), || pinned.then(|| DetachedWeak::Paragraph(Rc::downgrade(self))));
        release_paragraph_layouts(self, tracker, pinned);
    }
}

impl CacheValue for Rc<RunLayout> {
    fn layout_cost(&self, text_len: usize) -> usize {
        estimate_layout_bytes(text_len)
    }

    fn tracker_acquire(&self, tracker: &mut LayoutTracker, _entry_cost: u32) {
        tracker.acquire_ptr(Rc::as_ptr(self).addr(), run_meta_bytes(self));
        let cost = layout_heap_bytes(&self.layout).min(u32::MAX as usize) as u32;
        tracker.acquire_ptr(Rc::as_ptr(&self.layout).addr(), cost);
    }

    fn tracker_release(&self, tracker: &mut LayoutTracker) {
        let run_pinned = Rc::strong_count(self) > 1;
        tracker.release_ptr(Rc::as_ptr(self).addr(), || run_pinned.then(|| DetachedWeak::Run(Rc::downgrade(self))));
        let layout_pinned = run_pinned || Rc::strong_count(&self.layout) > 1;
        tracker.release_ptr(Rc::as_ptr(&self.layout).addr(), || layout_pinned.then(|| DetachedWeak::Layout(Rc::downgrade(&self.layout))));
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
            self.note_prob_entry(v_used, v_cost);
        }
        self.bytes += added;
        self.direct_bytes += added_direct;
        self.sync_gauge();
        prev
    }

    /// Replaces the value inside an existing entry at `k` while preserving its SLRU metadata and
    /// routing pointer ownership cleanly through `LayoutTracker` (acquiring shared inner `Rc`s
    /// before releasing the displaced value so shared lines never transiently detach).
    #[inline]
    pub(crate) fn replace_value(&mut self, k: &u64, new_value: T) {
        let Some(e) = self.map.get_mut(k) else {
            return;
        };
        let (cost, was_whole) = (e.cost, e.is_tracked_whole());
        let new_direct = new_value.direct_gauge_bytes(cost) as u64;
        if procwatch::gauges_enabled() {
            self.tracker.with_mut(|tr| new_value.tracker_acquire(tr, cost));
        }
        e.prepared &= !super::TRACKED_WHOLE_BIT;
        let old = std::mem::replace(&mut e.value, new_value);
        if let Some(l1) = self.l1.as_deref_mut() { l1.evict_slot(*k); }
        let old_direct = old.direct_gauge_bytes(cost) as u64;
        self.direct_bytes = self.direct_bytes.saturating_sub(old_direct).saturating_add(new_direct);
        if procwatch::gauges_enabled() {
            self.tracker.with_mut(|tr| if was_whole { old.tracker_release_whole(tr); } else { old.tracker_release(tr); });
        }
        self.sync_gauge();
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
                    if e.used == used_gen {
                        *used_gen_bytes = used_gen_bytes.saturating_sub(e.cost as u64);
                    }
                    if !e.is_promoted() {
                        *prob_bytes = prob_bytes.saturating_sub(e.cost as u64);
                    }
                    e.release_from_tracker(tr);
                }
                tr.prune_detached();
            });
        } else {
            for (_, e) in map.extract_if(|k, e| !f(k, e)) {
                *bytes -= e.cost as u64;
                *direct_bytes -= e.value.direct_gauge_bytes(e.cost) as u64;
                if e.used == used_gen {
                    *used_gen_bytes = used_gen_bytes.saturating_sub(e.cost as u64);
                }
                if !e.is_promoted() {
                    *prob_bytes = prob_bytes.saturating_sub(e.cost as u64);
                }
            }
        }
        if let Some(l1) = self.l1.as_deref_mut() {
            l1.invalidate_all();
        }
        self.l1_len = self.map.len();
        self.sync_gauge();
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.hints = None;
        self.recycle = None;
        self.ghost = None;
        self.l1 = None;
        self.l1_len = 0;
        self.has_probationary = false;
        self.used_gen = 0;
        self.used_gen_bytes = 0;
        self.oldest_prob_gen = 0;
        self.prob_bytes = 0;
        if procwatch::gauges_enabled() && self.tracker.0.is_some() {
            let map = &mut self.map;
            self.tracker.with_mut(|tr| {
                for (_, e) in map.drain() {
                    e.release_from_tracker(tr);
                }
                tr.prune_detached();
            });
        } else {
            self.map.clear();
        }
        self.bytes = 0;
        self.direct_bytes = 0;
        self.sync_gauge();
    }
}

impl Cache<Rc<ParagraphLayout>> {
    /// Removes `k` when the caller holds the sole remaining reference outside the cache and is
    /// about to mutate or unwrap the `ParagraphLayout` in place. Releases `LayoutTracker`
    /// accounting without creating a `DetachedWeak::Paragraph` (keeping `Rc::weak_count == 0`
    /// so `Rc::get_mut` succeeds) and without detaching single-owner inner `Layout<Ink>`s.
    #[inline]
    pub(crate) fn remove_for_inplace(&mut self, k: &u64) -> Option<Entry<Rc<ParagraphLayout>>> {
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
            self.tracker.with_mut(|tr| {
                tr.release_ptr(Rc::as_ptr(&prev.value).addr(), || None);
                if !prev.is_tracked_whole() { release_paragraph_layouts(&prev.value, tr, false); }
            });
        }
        Some(prev)
    }
    pub(crate) fn insert_promoted_o1(&mut self, k: u64, mut v: Entry<Rc<ParagraphLayout>>) -> Option<Entry<Rc<ParagraphLayout>>> {
        let (addr, full) = (Rc::as_ptr(&v.value).addr(), v.value.tracked_bytes());
        if full > 0 && self.tracker.with_or_default(|tr| tr.detached_cost(addr).is_none_or(|c| c == full)) { v = v.with_tracked_whole(); }
        self.insert(k, v)
    }
    pub(crate) fn replace_value_shared_paragraphs(&mut self, k: &u64, new_value: Rc<ParagraphLayout>) {
        let Some(e) = self.map.get_mut(k) else { return };
        let was_whole = e.is_tracked_whole();
        let old = std::mem::replace(&mut e.value, new_value);
        if let Some(l1) = self.l1.as_deref_mut() { l1.evict_slot(*k); }
        if procwatch::gauges_enabled() {
            let (new_ref, cost) = (&e.value, e.cost);
            self.tracker.with_mut(|tr| {
                if was_whole { new_ref.tracker_acquire_whole(tr, cost); old.tracker_release_whole(tr); } else {
                    tr.acquire_ptr(Rc::as_ptr(new_ref).addr(), paragraph_meta_bytes(new_ref));
                    let pinned = Rc::strong_count(&old) > 1;
                    tr.release_ptr(Rc::as_ptr(&old).addr(), || pinned.then(|| DetachedWeak::Paragraph(Rc::downgrade(&old))));
                }
            });
        }
    }
}

fn try_release_standalone_paragraph(pl: &Rc<ParagraphLayout>, tracker: &mut LayoutTracker) -> bool {
    let pl_addr = Rc::as_ptr(pl).addr();
    if !procwatch::gauges_enabled() || tracker.active_refs(pl_addr) != 1 { return false; }
    let (mut blank_buf, mut blank_len) = ([(0usize, 0u32); 4], 0usize);
    let mut blank_overflow: Option<rustc_hash::FxHashMap<usize, u32>> = None;
    for p in pl.paragraphs.iter() {
        if !p.is_shaped() { continue; }
        let addr = Rc::as_ptr(&p.layout).addr();
        if p.start == p.end {
            if let Some((_, c)) = blank_buf[..blank_len].iter_mut().find(|(a, _)| *a == addr) { *c += 1; }
            else if blank_len < blank_buf.len() { blank_buf[blank_len] = (addr, 1); blank_len += 1; }
            else { *blank_overflow.get_or_insert_with(rustc_hash::FxHashMap::default).entry(addr).or_insert(0) += 1; }
        } else if tracker.active_refs(addr) != 1 { return false; }
    }
    if blank_buf[..blank_len].iter().any(|&(a, c)| tracker.active_refs(a) != c)
        || blank_overflow.as_ref().is_some_and(|m| m.iter().any(|(&a, &c)| tracker.active_refs(a) != c)) { return false; }
    let mut total = u64::from(tracker.remove_active_exact(pl_addr));
    for p in pl.paragraphs.iter() { if p.is_shaped() { total = total.saturating_add(u64::from(tracker.remove_active_exact(Rc::as_ptr(&p.layout).addr()))); } }
    tracker.sync_active_gauge();
    tracker.track_detached(pl_addr, DetachedWeak::Paragraph(Rc::downgrade(pl)), total.min(u32::MAX as u64) as u32);
    true
}

fn release_paragraph_layouts(pl: &ParagraphLayout, tracker: &mut LayoutTracker, para_pinned: bool) {
    let (mut blank_buf, mut blank_len) = ([(0usize, 0usize); 4], 0usize);
    let mut blank_overflow: Option<rustc_hash::FxHashMap<usize, usize>> = None;
    if !para_pinned && procwatch::gauges_enabled() {
        for p in pl.paragraphs.iter() {
            if p.is_shaped() && p.start == p.end {
                let addr = Rc::as_ptr(&p.layout).addr();
                if let Some((_, c)) = blank_buf[..blank_len].iter_mut().find(|(a, _)| *a == addr) { *c += 1; }
                else if blank_len < blank_buf.len() { blank_buf[blank_len] = (addr, 1); blank_len += 1; }
                else { *blank_overflow.get_or_insert_with(rustc_hash::FxHashMap::default).entry(addr).or_insert(0) += 1; }
            }
        }
    }
    for p in pl.paragraphs.iter() {
        if !p.is_shaped() { continue; }
        let addr = Rc::as_ptr(&p.layout).addr();
        tracker.release_ptr(addr, || {
            let pinned = if para_pinned { true } else if p.start < p.end { Rc::strong_count(&p.layout) > 1 } else {
                let self_refs = blank_buf[..blank_len].iter().find_map(|&(a, c)| (a == addr).then_some(c))
                    .or_else(|| blank_overflow.as_ref().and_then(|m| m.get(&addr).copied())).unwrap_or(1);
                Rc::strong_count(&p.layout) > self_refs
            };
            pinned.then(|| DetachedWeak::Layout(Rc::downgrade(&p.layout)))
        });
    }
}
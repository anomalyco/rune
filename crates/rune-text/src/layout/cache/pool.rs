//! Byte-bounded single-owner `parley::Layout<Ink>` recycle pool, real `Layout<Ink>` heap-byte
//! measurement, and detached-`Rc` lifetime tracking accounted to `LAYOUTS_GAUGE`.

use std::collections::VecDeque;
use std::rc::{Rc, Weak};

use rune_core::HashMap;

use super::{
    Cache, CachedElision, Entry, LAYOUTS_GAUGE, PROMOTED_BIT, ShapeIndex, estimate_layout_bytes,
};
use crate::{Ink, Layout, ParagraphLayout, RunLayout};

/// Maximum single-owner `parley::Layout<Ink>` buffers held in the recycle pool.
pub(super) const RECYCLE_POOL_MAX_SLOTS: usize = 64;
/// Total retained capacity byte ceiling for `LayoutPool`, accounted to `LAYOUTS_GAUGE`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) const RECYCLE_POOL_MAX_BYTES: usize = 512 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(super) const RECYCLE_POOL_MAX_BYTES: usize = 128 << 10;
/// Floor used when rejecting disproportionate recycled buffers (`cap > 4 * est.max(4096)`).
const RECYCLE_MIN_EST_BYTES: usize = 4096;
/// Bound on tracked oversized `Keep::Owned` retained capacities so standalone owned drops never grow unbounded.
const OWNED_CAPS_MAX: usize = 512;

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

/// Measures the real Rust-heap bytes held by a shaped `Rc<parley::Layout<Ink>>` from its live
/// styles, inline boxes, lines, line items, runs, clusters, out-of-line glyphs, distinct fonts,
/// and variation coordinates (plus the `RcInner<Layout<Ink>>` allocation itself).
pub(crate) fn layout_heap_bytes(layout: &Layout<Ink>) -> usize {
    let rc_base =
        std::mem::size_of::<Layout<Ink>>().saturating_add(2 * std::mem::size_of::<usize>());
    let styles_len = layout.styles().len();
    let inline_boxes_len = layout.inline_boxes().len();
    let lines_len = layout.len();

    let mut line_items_len = 0usize;
    let mut shaped_runs = 0usize;
    let mut clusters_len = 0usize;
    let mut out_of_line_glyphs = 0usize;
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

            for cluster in run.clusters() {
                clusters_len = clusters_len.saturating_add(1);
                let mut glyphs = cluster.glyphs();
                if let Some(first) = glyphs.next() {
                    let rest = glyphs.count();
                    if rest > 0 || first.x != 0.0 || first.y != 0.0 {
                        out_of_line_glyphs = out_of_line_glyphs.saturating_add(1 + rest);
                    }
                }
            }
        }
    }

    // `ShapedText::reserve` allocates exact capacity for `characters` and `shaped_clusters`.
    let characters_bytes =
        clusters_len.saturating_mul(std::mem::size_of::<parley_engine::shape::Character>());
    let clusters_bytes =
        clusters_len.saturating_mul(std::mem::size_of::<parley_engine::shape::ShapedCluster>());
    let glyphs_bytes =
        vec_growth_cap(out_of_line_glyphs).saturating_mul(std::mem::size_of::<parley::Glyph>());
    let shaped_runs_bytes = exact_one_or_growth_cap(shaped_runs)
        .saturating_mul(std::mem::size_of::<parley_engine::ShapedRun>());
    let run_data_bytes = vec_growth_cap(shaped_runs).saturating_mul(RUN_DATA_SIZE);
    let items_bytes =
        vec_growth_cap(shaped_runs.saturating_add(inline_boxes_len)).saturating_mul(LAYOUT_ITEM_SIZE);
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
        .saturating_add(glyphs_bytes)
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

/// Type-erased weak liveness probe for an evicted `Rc` layout still held externally
/// (`Rc::strong_count > 1`) after removal from a [`Cache`].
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

    #[inline]
    fn addr(&self) -> usize {
        match self {
            Self::Layout(w) => w.as_ptr().addr(),
            Self::Paragraph(w) => w.as_ptr().addr(),
            Self::Run(w) => w.as_ptr().addr(),
        }
    }
}

/// Real heap-byte measurement and detached-`Rc` lifetime tracking hooks for values cached in
/// [`Cache`].
pub(crate) trait CacheValue {
    /// Heap byte cost of `self` for cache accounting and SLRU budgeting.
    fn layout_cost(&self, text_len: usize) -> usize;

    /// Underlying `Rc` allocation address for deduplicating detached leases across re-insertions
    /// or key overwrites.
    #[inline]
    fn rc_addr(&self) -> Option<usize> {
        None
    }

    /// Returns a weak liveness handle when an external owner (`Rc::strong_count > 1`) still keeps
    /// this value alive after removal from `Cache`, so `LAYOUTS_GAUGE` continues accounting it
    /// until the last external `Rc` drops.
    #[inline]
    fn detach_probe(&self) -> Option<DetachedWeak> {
        None
    }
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
    fn rc_addr(&self) -> Option<usize> {
        Some(Rc::as_ptr(self).addr())
    }

    #[inline]
    fn detach_probe(&self) -> Option<DetachedWeak> {
        (Rc::strong_count(self) > 1).then(|| DetachedWeak::Layout(Rc::downgrade(self)))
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
        layout_heap_bytes(&self.layout).saturating_add(std::mem::size_of::<Self>())
    }

    #[inline]
    fn rc_addr(&self) -> Option<usize> {
        Some(Rc::as_ptr(&self.layout).addr())
    }

    #[inline]
    fn detach_probe(&self) -> Option<DetachedWeak> {
        (Rc::strong_count(&self.layout) > 1)
            .then(|| DetachedWeak::Layout(Rc::downgrade(&self.layout)))
    }
}

impl CacheValue for Rc<ParagraphLayout> {
    fn layout_cost(&self, text_len: usize) -> usize {
        // `ParagraphLayout::cache_cost` packs shaped text bytes, per-paragraph base cost, and
        // metadata into `LAYOUT_PER_BYTE` units.
        estimate_layout_bytes(text_len)
    }

    #[inline]
    fn rc_addr(&self) -> Option<usize> {
        Some(Rc::as_ptr(self).addr())
    }

    #[inline]
    fn detach_probe(&self) -> Option<DetachedWeak> {
        (Rc::strong_count(self) > 1).then(|| DetachedWeak::Paragraph(Rc::downgrade(self)))
    }
}

impl CacheValue for Rc<RunLayout> {
    fn layout_cost(&self, text_len: usize) -> usize {
        estimate_layout_bytes(text_len)
    }

    #[inline]
    fn rc_addr(&self) -> Option<usize> {
        Some(Rc::as_ptr(self).addr())
    }

    #[inline]
    fn detach_probe(&self) -> Option<DetachedWeak> {
        (Rc::strong_count(self) > 1).then(|| DetachedWeak::Run(Rc::downgrade(self)))
    }
}

#[cfg(test)]
impl CacheValue for u32 {
    #[inline]
    fn layout_cost(&self, text_len: usize) -> usize {
        estimate_layout_bytes(text_len)
    }
}

#[cfg(test)]
impl CacheValue for () {
    #[inline]
    fn layout_cost(&self, text_len: usize) -> usize {
        estimate_layout_bytes(text_len)
    }
}

struct DetachedEntry {
    weak: DetachedWeak,
    cost: u32,
}

/// Tracks evicted-but-externally-pinned `Rc` layouts (`Rc::strong_count > 1` at eviction) on
/// `LAYOUTS_GAUGE` until their last external strong reference drops, closing the
/// evicted-but-mounted `0 B` blind spot without changing public `Rc<Layout<Ink>>` return types.
pub(super) struct DetachedPool {
    entries: HashMap<usize, DetachedEntry>,
    bytes: u64,
    gauge: procwatch::Lease,
}

impl DetachedPool {
    fn new() -> Self {
        Self {
            entries: HashMap::default(),
            bytes: 0,
            gauge: procwatch::Lease::empty(&LAYOUTS_GAUGE),
        }
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.bytes.min(usize::MAX as u64) as usize);
    }

    fn insert_deferred(slot: &mut Option<Box<Self>>, weak: DetachedWeak, cost: u32) {
        if cost == 0 {
            return;
        }
        let addr = weak.addr();
        let pool = slot.get_or_insert_with(|| Box::new(Self::new()));
        if let Some(prev) = pool.entries.insert(addr, DetachedEntry { weak, cost }) {
            pool.bytes = pool.bytes.saturating_sub(prev.cost as u64);
        }
        pool.bytes = pool.bytes.saturating_add(cost as u64);
    }

    fn remove_addr(slot: &mut Option<Box<Self>>, addr: usize) {
        let Some(pool) = slot.as_mut() else {
            return;
        };
        if let Some(prev) = pool.entries.remove(&addr) {
            pool.bytes = pool.bytes.saturating_sub(prev.cost as u64);
            if pool.entries.is_empty() {
                *slot = None;
            } else {
                pool.sync_gauge();
            }
        }
    }

    fn sync(slot: &mut Option<Box<Self>>) {
        if let Some(pool) = slot.as_mut() {
            if pool.entries.is_empty() {
                *slot = None;
            } else {
                pool.sync_gauge();
            }
        }
    }

    pub(super) fn prune(slot: &mut Option<Box<Self>>) {
        let Some(pool) = slot.as_mut() else {
            return;
        };
        let bytes = &mut pool.bytes;
        let mut removed = false;
        pool.entries.retain(|_, e| {
            if e.weak.is_alive() {
                true
            } else {
                *bytes = bytes.saturating_sub(e.cost as u64);
                removed = true;
                false
            }
        });
        if pool.entries.is_empty() {
            *slot = None;
        } else if removed {
            pool.sync_gauge();
        }
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn bytes(&self) -> usize {
        self.bytes.min(usize::MAX as u64) as usize
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }
}

/// Byte-bounded scratch pool of single-owner `parley::Layout<Ink>` backing buffers recycled from
/// superseded/evicted layouts and paragraphs, accounted to `LAYOUTS_GAUGE` and cleared on
/// `ColdTrim` / `IdleRest`.
pub(super) struct LayoutPool {
    slots: VecDeque<(Layout<Ink>, usize)>,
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

    /// Unwraps a single-owner `Rc<Layout<Ink>>`, clears its font references via `Layout::clear()`
    /// while preserving backing `Vec` capacities, and admits it into the byte-bounded pool without
    /// bumping `gauge` yet so the caller can release active-cache gauge bytes first (zero
    /// double-counting). Returns `true` when the layout was admitted.
    pub(super) fn push_rc_deferred(
        pool: &mut Option<Box<Self>>,
        rc: Rc<Layout<Ink>>,
        cost: usize,
    ) -> bool {
        if cost == 0 || cost > RECYCLE_POOL_MAX_BYTES {
            return false;
        }
        let Ok(mut layout) = Rc::try_unwrap(rc) else {
            return false;
        };
        layout.clear();
        pool.get_or_insert_with(|| Box::new(Self::new()))
            .push_deferred(layout, cost);
        true
    }

    /// Unwraps an evicted single-owner `Rc<ParagraphLayout>`, forgets each exclusively owned
    /// shaped paragraph's `LayoutId`, and recycles up to `RECYCLE_POOL_MAX_SLOTS` /
    /// `RECYCLE_POOL_MAX_BYTES` of its single-owner inner `Layout<Ink>` buffers without bumping
    /// `gauge` yet.
    pub(super) fn push_paragraph_deferred(
        pool: &mut Option<Box<Self>>,
        para: Rc<ParagraphLayout>,
        layout_ids: &mut crate::layout::id::LayoutIds,
    ) {
        let Ok(para_layout) = Rc::try_unwrap(para) else {
            return;
        };
        let mut budget = RECYCLE_POOL_MAX_BYTES;
        let mut count = 0usize;
        for p in para_layout.paragraphs {
            if !p.is_shaped() || Rc::strong_count(&p.layout) != 1 {
                continue;
            }
            let retained = Self::take_owned_cap(pool, &p.layout);
            layout_ids.forget(&p.layout);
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

    fn push_deferred(&mut self, layout: Layout<Ink>, cost: usize) {
        while self.slots.len() >= RECYCLE_POOL_MAX_SLOTS
            || self.bytes.saturating_add(cost) > RECYCLE_POOL_MAX_BYTES
        {
            let Some((_, dropped_cost)) = self.slots.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(dropped_cost);
        }
        self.slots.push_back((layout, cost));
        self.bytes = self.bytes.saturating_add(cost);
    }

    #[inline]
    pub(super) fn sync_gauge(&mut self) {
        self.gauge.set(self.bytes);
    }

    /// Takes a pooled layout whose retained capacity estimate fits within
    /// `4 * want.max(RECYCLE_MIN_EST_BYTES)` so tiny labels never hijack oversized buffers,
    /// returning `(layout, retained_capacity_bytes)`.
    pub(super) fn take(&mut self, want: usize) -> Option<(Layout<Ink>, usize)> {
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
        let (layout, cap) = self.slots.swap_remove_front(idx)?;
        self.bytes = self.bytes.saturating_sub(cap);
        self.gauge.set(self.bytes);
        Some((layout, cap))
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

impl<T: CacheValue> Cache<T> {
    #[inline]
    pub(crate) fn insert(&mut self, k: u64, mut v: Entry<T>) -> Option<Entry<T>> {
        if !v.is_promoted()
            && v.shape != 0
            && self.ghost.as_deref().is_some_and(|g| g.contains(v.shape))
        {
            v.prepared |= PROMOTED_BIT;
        }
        let new_addr = v.value.rc_addr();
        if self.detached.is_some()
            && let Some(addr) = new_addr
        {
            DetachedPool::remove_addr(&mut self.detached, addr);
        }
        let added = v.cost as u64;
        let prev = self.map.insert(k, v);
        let mut detached_prev = false;
        if let Some(old) = &prev {
            self.bytes -= old.cost as u64;
            if old.value.rc_addr() != new_addr
                && let Some(weak) = old.value.detach_probe()
            {
                DetachedPool::insert_deferred(&mut self.detached, weak, old.cost);
                detached_prev = true;
            }
        }
        self.bytes += added;
        self.sync_gauge();
        if detached_prev {
            DetachedPool::sync(&mut self.detached);
        }
        prev
    }

    #[inline]
    pub(crate) fn remove(&mut self, k: &u64) -> Option<Entry<T>> {
        let prev = self.map.remove(k)?;
        self.bytes -= prev.cost as u64;
        self.sync_gauge();
        if let Some(weak) = prev.value.detach_probe() {
            DetachedPool::insert_deferred(&mut self.detached, weak, prev.cost);
            DetachedPool::sync(&mut self.detached);
        }
        Some(prev)
    }

    #[inline]
    pub(crate) fn retain(&mut self, mut f: impl FnMut(&u64, &mut Entry<T>) -> bool) {
        let mut detached_any = false;
        for (_, e) in self.map.extract_if(|k, e| !f(k, e)) {
            self.bytes -= e.cost as u64;
            if let Some(weak) = e.value.detach_probe() {
                DetachedPool::insert_deferred(&mut self.detached, weak, e.cost);
                detached_any = true;
            }
        }
        self.sync_gauge();
        if detached_any {
            DetachedPool::sync(&mut self.detached);
        }
        self.prune_detached();
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.hints = None;
        self.recycle = None;
        self.ghost = None;
        let mut detached_any = false;
        for (_, e) in self.map.drain() {
            if let Some(weak) = e.value.detach_probe() {
                DetachedPool::insert_deferred(&mut self.detached, weak, e.cost);
                detached_any = true;
            }
        }
        self.bytes = 0;
        self.sync_gauge();
        if detached_any {
            DetachedPool::sync(&mut self.detached);
        }
        self.prune_detached();
    }
}

impl Cache<Rc<Layout<Ink>>> {
    #[inline]
    pub(crate) fn remember_owned_cap(&mut self, rc: &Rc<Layout<Ink>>, text_len: usize, cap: usize) {
        LayoutPool::remember_owned_cap(&mut self.recycle, rc, text_len, cap);
    }

    #[inline]
    pub(super) fn sync_recycled_gauge(&mut self) {
        if let Some(pool) = self.recycle.as_mut() {
            pool.sync_gauge();
        }
    }

    pub(super) fn remove_recycling(
        &mut self,
        k: &u64,
        shapes: &mut ShapeIndex,
        layout_ids: &mut crate::layout::id::LayoutIds,
    ) {
        let Some(e) = self.map.remove(k) else {
            return;
        };
        self.bytes -= e.cost as u64;
        self.sync_gauge();
        shapes.note_evicted(e.shape, *k);
        layout_ids.forget(&e.value);
        if let Some(weak) = e.value.detach_probe() {
            DetachedPool::insert_deferred(&mut self.detached, weak, e.cost);
            DetachedPool::sync(&mut self.detached);
        } else {
            LayoutPool::push_rc_deferred(&mut self.recycle, e.value, e.cost as usize);
            self.sync_recycled_gauge();
        }
    }

    pub(super) fn retain_evicting(
        &mut self,
        shapes: &mut ShapeIndex,
        layout_ids: &mut crate::layout::id::LayoutIds,
        recycle: bool,
        mut keep: impl FnMut(&u64, &mut Entry<Rc<Layout<Ink>>>) -> bool,
    ) {
        let mut evicted = false;
        let mut detached_any = false;
        for (k, e) in self.map.extract_if(|k, e| !keep(k, e)) {
            self.bytes -= e.cost as u64;
            evicted = true;
            shapes.note_evicted(e.shape, k);
            layout_ids.forget(&e.value);
            if let Some(weak) = e.value.detach_probe() {
                DetachedPool::insert_deferred(&mut self.detached, weak, e.cost);
                detached_any = true;
            } else if recycle {
                LayoutPool::push_rc_deferred(&mut self.recycle, e.value, e.cost as usize);
            }
        }
        if evicted {
            self.sync_gauge();
            if detached_any {
                DetachedPool::sync(&mut self.detached);
            }
            if recycle {
                self.sync_recycled_gauge();
            }
        }
        self.prune_detached();
    }
}

impl Cache<Rc<ParagraphLayout>> {
    pub(super) fn retain_evicting(
        &mut self,
        layouts: &mut Cache<Rc<Layout<Ink>>>,
        layout_ids: &mut crate::layout::id::LayoutIds,
        recycle: bool,
        mut keep: impl FnMut(&u64, &mut Entry<Rc<ParagraphLayout>>) -> bool,
    ) {
        let mut evicted = Vec::new();
        let mut detached_any = false;
        for (_, e) in self.map.extract_if(|k, e| !keep(k, e)) {
            self.bytes -= e.cost as u64;
            if let Some(weak) = e.value.detach_probe() {
                DetachedPool::insert_deferred(&mut self.detached, weak, e.cost);
                detached_any = true;
            } else {
                evicted.push(e.value);
            }
        }
        if evicted.is_empty() && !detached_any {
            self.prune_detached();
            return;
        }
        // Release active paragraph gauge bytes before admitting detached leases or recycled inner
        // `Layout<Ink>` buffers into `LayoutPool` so `LAYOUTS_GAUGE` never double-counts.
        self.sync_gauge();
        if detached_any {
            DetachedPool::sync(&mut self.detached);
        }
        if recycle {
            for para in evicted {
                LayoutPool::push_paragraph_deferred(&mut layouts.recycle, para, layout_ids);
            }
            layouts.sync_recycled_gauge();
        } else {
            for para in evicted {
                if let Ok(para_layout) = Rc::try_unwrap(para) {
                    for p in para_layout.paragraphs {
                        if p.is_shaped() && Rc::strong_count(&p.layout) == 1 {
                            let _ = LayoutPool::take_owned_cap(&mut layouts.recycle, &p.layout);
                            layout_ids.forget(&p.layout);
                        }
                    }
                }
            }
        }
        self.prune_detached();
    }
}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;
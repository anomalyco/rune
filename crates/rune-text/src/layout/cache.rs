//! The shaped-layout caches' eviction: what stale text stays shaped between commits.

use std::rc::Rc;

use rune_core::HashMap;

use crate::{Ink, Layout, TextStyle, TextSystem, shape_key};

static LAYOUTS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.layouts");
pub(crate) static CACHES_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.caches");

/// Per-cache lease feeding `rune.text.caches`, defaulting to zero bytes so owners can keep
/// `#[derive(Default)]` and sum across multiple `TextSystem` instances without overwriting.
pub(crate) struct CacheLease(procwatch::Lease);

impl Default for CacheLease {
    fn default() -> Self {
        Self(procwatch::Lease::empty(&CACHES_GAUGE))
    }
}

impl CacheLease {
    #[inline]
    pub(crate) fn set(&mut self, bytes: usize) {
        self.0.set(bytes);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn bytes(&self) -> usize {
        self.0.bytes()
    }
}

/// Shaped text by hash, tracking the running sum of [`Entry::cost`] across every mutation so
/// [`evict_to`] can skip scanning buckets while the whole cache fits inside its byte budget.
pub(crate) struct Cache<T> {
    map: HashMap<u64, Entry<T>>,
    bytes: u64,
    gauge: procwatch::Lease,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self { map: HashMap::default(), bytes: 0, gauge: procwatch::Lease::empty(&LAYOUTS_GAUGE) }
    }
}

impl<T> Cache<T> {
    /// Hashbrown physical bucket + control-byte + group-padding overhead of `self.map`.
    #[inline]
    pub(crate) fn map_bytes(&self) -> usize {
        let cap = self.map.capacity();
        if cap == 0 {
            return 0;
        }
        let buckets = if cap < 8 {
            (cap + 1).next_power_of_two()
        } else {
            cap.saturating_mul(8).saturating_div(7).next_power_of_two()
        };
        buckets
            .saturating_mul(std::mem::size_of::<(u64, Entry<T>)>() + 1)
            .saturating_add(16)
    }

    /// Total Rust-heap bytes accounted to `rune.text.layouts`: entry payloads plus `map` buckets.
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        (self.bytes.min(usize::MAX as u64) as usize).saturating_add(self.map_bytes())
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.heap_bytes());
    }

    #[inline]
    pub(crate) fn total_bytes(&self) -> u64 { self.bytes }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize { self.gauge.bytes() }

    #[inline]
    pub(crate) fn len(&self) -> usize { self.map.len() }

    #[inline]
    pub(crate) fn capacity(&self) -> usize { self.map.capacity() }

    #[inline]
    pub(crate) fn contains_key(&self, k: &u64) -> bool { self.map.contains_key(k) }

    #[inline]
    pub(crate) fn get(&self, k: &u64) -> Option<&Entry<T>> { self.map.get(k) }

    #[inline]
    pub(crate) fn get_mut(&mut self, k: &u64) -> Option<&mut Entry<T>> { self.map.get_mut(k) }

    #[inline]
    pub(crate) fn insert(&mut self, k: u64, v: Entry<T>) -> Option<Entry<T>> {
        let added = v.cost as u64;
        let prev = self.map.insert(k, v);
        if let Some(old) = &prev {
            self.bytes -= old.cost as u64;
        }
        self.bytes += added;
        self.sync_gauge();
        prev
    }

    #[inline]
    pub(crate) fn remove(&mut self, k: &u64) -> Option<Entry<T>> {
        let prev = self.map.remove(k)?;
        self.bytes -= prev.cost as u64;
        self.sync_gauge();
        Some(prev)
    }

    #[inline]
    pub(crate) fn retain(&mut self, mut f: impl FnMut(&u64, &mut Entry<T>) -> bool) {
        let bytes = &mut self.bytes;
        self.map.retain(|k, e| {
            if f(k, e) {
                true
            } else {
                *bytes -= e.cost as u64;
                false
            }
        });
        self.sync_gauge();
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
        self.sync_gauge();
    }

    #[inline]
    pub(crate) fn shrink_to(&mut self, min_capacity: usize) {
        self.map.shrink_to(min_capacity);
        self.sync_gauge();
    }

    #[inline]
    pub(crate) fn keys(&self) -> std::collections::hash_map::Keys<'_, u64, Entry<T>> {
        self.map.keys()
    }

    #[inline]
    pub(crate) fn values(&self) -> std::collections::hash_map::Values<'_, u64, Entry<T>> {
        self.map.values()
    }

    #[inline]
    pub(crate) fn iter(&self) -> std::collections::hash_map::Iter<'_, u64, Entry<T>> {
        self.map.iter()
    }

    #[inline]
    pub(crate) fn iter_mut(&mut self) -> std::collections::hash_map::IterMut<'_, u64, Entry<T>> {
        self.map.iter_mut()
    }
}

#[cfg(test)]
thread_local! {
    static SHAPES_RETAINS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LAYOUT_CX_RESETS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_shapes_retains() -> usize {
    SHAPES_RETAINS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(super) fn take_layout_cx_resets() -> usize {
    LAYOUT_CX_RESETS.with(|c| c.replace(0))
}

#[inline]
fn retain_shapes<S: std::hash::BuildHasher>(shapes: &mut std::collections::HashMap<u64, u64, S>, layouts: &Cache<Rc<Layout<Ink>>>) {
    #[cfg(test)]
    SHAPES_RETAINS.with(|c| c.set(c.get() + 1));
    let before = shapes.len();
    shapes.retain(|_, key| layouts.contains_key(key));
    // Repoint any evicted `shapes[shape]` to a surviving layout (preferring definite over repeat probe).
    if shapes.len() < before && layouts.len() > 0 {
        for (&key, entry) in layouts.iter() {
            match shapes.entry(entry.shape) {
                std::collections::hash_map::Entry::Vacant(slot) => { slot.insert(key); }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    if !entry.is_repeat_probe() && layouts.get(slot.get()).is_some_and(Entry::is_repeat_probe) {
                        slot.insert(key);
                    }
                }
            }
        }
    }
}

/// Where a layout [`TextSystem::layout_keyed`] makes is kept.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// In the shared cache, by its text's key, for every text that shows it.
    Cached,
    /// Only by the caller: a by-paragraph field's paragraph, which its
    /// [`ParagraphLayout`](crate::ParagraphLayout) keeps across edits.
    Owned,
    /// Only by the caller, shaped in a context of its own that keeps none of its characters:
    /// secure text.
    Secret,
}

#[doc(hidden)]
#[derive(Clone)]
pub struct CachedElision {
    pub layout: Rc<Layout<Ink>>,
    pub head: usize,
    pub tail: usize,
}

pub(crate) struct Entry<T> {
    pub(crate) value: T,
    /// The commit generation it was last used in.
    pub(crate) used: u32,
    /// About how many heap bytes it holds.
    pub(crate) cost: u32,
    /// The [`shape_key`](super::shape_key) it lays out, or 0 for a run.
    shape: u64,
    /// Low 30 bits: the `Tx::prepare_text` pass that made it, numbered from 1 (0 when a view
    /// made it). Bit 31 (`UNCONSTRAINED_BIT`): broken with `max_width == None` and not yet used
    /// to satisfy a definite-width single-line hit. Bit 30 (`REPEAT_PROBE_BIT`): unconstrained
    /// entry recreated by re-breaking an existing layout, kept cached across future commits.
    prepared: u32,
    /// For plain, start-aligned, LTR, single-line layouts with no hard breaks or indents:
    /// the line's full advance in device px; `NaN` when not reusable across wider `max_width`s.
    /// Occupies the existing 4-byte tail padding after `prepared`.
    single_line_adv: f32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Entry<Rc<Layout<Ink>>>>() == 32);

/// Bit 31 of `Entry::prepared`: marks an unconstrained (`max_width == None`) layout entry.
const UNCONSTRAINED_BIT: u32 = 1 << 31;
/// Bit 30 of `Entry::prepared`: marks a repeat unconstrained probe kept alongside definite widths.
const REPEAT_PROBE_BIT: u32 = 1 << 30;
/// Flag bits preserved across `keep_prepared` pass updates.
const ENTRY_FLAGS_MASK: u32 = UNCONSTRAINED_BIT | REPEAT_PROBE_BIT;
/// Low 30 bits of `Entry::prepared`: the `Tx::prepare_text` pass counter (`1..=PREPARED_MASK`).
const PREPARED_MASK: u32 = !ENTRY_FLAGS_MASK;

/// Safety margin (device px) above a single line's full advance before reusing across widths,
/// so boundary widths within 1/64 px still run Parley's exact line breaker.
const SINGLE_LINE_MARGIN: f32 = 1.0 / 64.0;

impl<T> Entry<T> {
    pub(crate) fn new(value: T, used: u32, text_len: usize, shape: u64) -> Self {
        let cost = text_len
            .saturating_mul(LAYOUT_PER_BYTE)
            .saturating_add(LAYOUT_BASE)
            .min(u32::MAX as usize) as u32;
        Entry { value, used, cost, shape, prepared: 0, single_line_adv: f32::NAN }
    }

    #[inline]
    pub(crate) fn with_single_line_adv(mut self, adv: f32) -> Self {
        self.single_line_adv = adv;
        self
    }

    #[inline]
    pub(crate) fn with_unconstrained(mut self, unconstrained: bool) -> Self {
        if unconstrained {
            self.prepared |= UNCONSTRAINED_BIT;
        } else {
            self.prepared &= !UNCONSTRAINED_BIT;
        }
        self
    }

    #[inline]
    pub(crate) fn clear_unconstrained(&mut self) {
        self.prepared &= !UNCONSTRAINED_BIT;
    }

    #[inline]
    pub(crate) fn is_unconstrained(&self) -> bool {
        (self.prepared & UNCONSTRAINED_BIT) != 0
    }

    #[inline]
    pub(crate) fn is_repeat_probe(&self) -> bool {
        (self.prepared & REPEAT_PROBE_BIT) != 0
    }

    #[inline]
    pub(crate) fn set_repeat_probe(&mut self) {
        self.prepared |= REPEAT_PROBE_BIT;
    }

    #[inline]
    pub(crate) fn prepared_pass(&self) -> u32 {
        self.prepared & PREPARED_MASK
    }

    #[inline]
    pub(crate) fn set_prepared_pass(&mut self, pass: u32) {
        self.prepared = (self.prepared & ENTRY_FLAGS_MASK) | (pass & PREPARED_MASK);
    }

    /// True when this entry is an unwrapped plain start-aligned LTR single line that still fits
    /// without wrapping at `max_width`, so its layout, `LayoutId` and glyph cache stay valid.
    #[inline]
    pub(crate) fn fits_single_line(&self, max_width: Option<f32>) -> bool {
        self.single_line_adv.is_finite()
            && max_width.is_none_or(|mw| mw >= self.single_line_adv + SINGLE_LINE_MARGIN)
    }
}

impl Entry<Rc<Layout<Ink>>> {
    /// True when this cached layout can be removed and re-broken in place for commit `g` at
    /// `max_width`: never if another caller holds a clone or if it is a retained repeat probe;
    /// in the same commit only when an unconstrained probe transitions to a definite width;
    /// across commits whenever the new request is definite (or the old entry was unconstrained),
    /// keeping a prior-commit definite layout intact when a repeat `MaxContent` probe arrives.
    #[inline]
    pub(crate) fn can_rebreak_in_place(&self, g: u32, max_width: Option<f32>) -> bool {
        if Rc::strong_count(&self.value) != 1 || self.is_repeat_probe() {
            return false;
        }
        if self.used == g {
            self.is_unconstrained() && max_width.is_some()
        } else {
            max_width.is_some() || self.is_unconstrained()
        }
    }

    /// Builds the replacement cache entry after re-breaking, preserving `moved_prepared` when
    /// moved in place and marking recreated unconstrained probes with `REPEAT_PROBE_BIT`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn rebroken(
        value: Rc<Layout<Ink>>,
        used: u32,
        text_len: usize,
        shape: u64,
        adv: f32,
        max_width: Option<f32>,
        moved_prepared: u32,
    ) -> Self {
        let mut entry = Entry::new(value, used, text_len, shape)
            .with_single_line_adv(adv)
            .with_unconstrained(max_width.is_none());
        if moved_prepared != 0 {
            entry.set_prepared_pass(moved_prepared);
        }
        if max_width.is_none() {
            entry.set_repeat_probe();
        }
        entry
    }
}

/// Computes the reusable single-line advance for `layout`, or `f32::NAN` when width-sensitive.
#[inline]
pub(crate) fn single_line_advance(layout: &Layout<Ink>, text: &str, eligible: bool) -> f32 {
    if !eligible || layout.is_rtl() || layout.len() != 1 || text.as_bytes().iter().any(|&b| b == b'\n' || b == b'\r') {
        return f32::NAN;
    }
    let Some(line) = layout.get(0) else { return f32::NAN };
    let m = line.metrics();
    if line.text_range() != (0..text.len()) || m.offset != 0.0 || m.indent != 0.0 {
        return f32::NAN;
    }
    let adv = layout.full_width().max(layout.width()).max(m.advance);
    if adv.is_finite() && adv >= 0.0 { adv } else { f32::NAN }
}

/// Heap bytes a layout holds per byte of its text, and on top of that. With exact
/// character/cluster sizing, zero out-of-line glyph reservation on single-glyph runs, and
/// single-run `runs`/`fonts` allocation, a freshly shaped layout holds ~40 B/byte plus ~1.25 KiB.
const LAYOUT_PER_BYTE: usize = 40;
const LAYOUT_BASE: usize = 1280;

/// Text byte length above which shaping in the shared `parley::LayoutContext` can leave
/// multi-MiB scratch vectors behind.
pub(crate) const LAYOUT_CX_RESET_TEXT_BYTES: usize = 16 << 10;

/// Consecutive quiet commits without an oversized shape before resetting `parley::LayoutContext`,
/// so consecutive streaming deltas on a >16 KiB paragraph keep Parley's shaper LRU warm.
const LAYOUT_CX_QUIET_COMMITS: u8 = 4;

/// Explicit state machine tracking whether `TextSystem::layout_cx` grew for an oversized shape
/// and has stayed quiet long enough to drop its scratch vectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LayoutCxScratch {
    #[default]
    Normal,
    Oversized {
        touched_this_commit: bool,
        quiet_commits: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayoutCxScratchEvent {
    OversizedShape,
    EndCommit,
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayoutCxScratchEffect {
    None,
    ResetLayoutCx,
}

impl LayoutCxScratch {
    pub(crate) fn step(&mut self, event: LayoutCxScratchEvent) -> LayoutCxScratchEffect {
        match (*self, event) {
            (_, LayoutCxScratchEvent::Cleared) => {
                *self = Self::Normal;
                LayoutCxScratchEffect::None
            }
            (_, LayoutCxScratchEvent::OversizedShape) => {
                *self = Self::Oversized { touched_this_commit: true, quiet_commits: 0 };
                LayoutCxScratchEffect::None
            }
            (Self::Normal, LayoutCxScratchEvent::EndCommit) => LayoutCxScratchEffect::None,
            (Self::Oversized { touched_this_commit: true, .. }, LayoutCxScratchEvent::EndCommit) => {
                *self = Self::Oversized { touched_this_commit: false, quiet_commits: 0 };
                LayoutCxScratchEffect::None
            }
            (Self::Oversized { touched_this_commit: false, quiet_commits }, LayoutCxScratchEvent::EndCommit) => {
                let next = quiet_commits.saturating_add(1);
                if next >= LAYOUT_CX_QUIET_COMMITS {
                    *self = Self::Normal;
                    LayoutCxScratchEffect::ResetLayoutCx
                } else {
                    *self = Self::Oversized { touched_this_commit: false, quiet_commits: next };
                    LayoutCxScratchEffect::None
                }
            }
        }
    }
}

/// Heap bytes of `layouts` kept after the commits that used them, so a dense inactive tab
/// stays warm on back-and-forth return without hoarding many inactive tabs while active.
/// 2 MiB (`3.5 MiB` combined across all four active stale caches) matches the tightened
/// `ShapedText` footprint and caps multi-tab spikes; live entries used in the current and
/// previous commits (or still held by mounted nodes via `touch_kept_layouts`) are never evicted
/// regardless of budget, and `TextSystem::rest` still evicts every stale entry to 0 on idle.
pub(crate) const STALE_BYTES: usize = 2 << 20;
/// Stale byte budget for by-paragraph editor layouts (`TextSystem::paragraphs`).
pub(crate) const STALE_PARAGRAPH_BYTES: usize = 512 << 10;
/// Stale byte budget for middle/tail-elided single-line labels (`TextSystem::elisions`).
pub(crate) const STALE_ELISION_BYTES: usize = 512 << 10;
/// Stale byte budget for inline `RunLayout` entries (`TextSystem::runs`).
pub(crate) const STALE_RUN_BYTES: usize = 512 << 10;

/// Drops what `cache` hasn't used in the last two commits once it outgrows `budget` bytes,
/// least recently used first. A view's layouts all share the commit it was last shown in, so
/// that commit's are kept while the budget lasts rather than all dropped together.
fn evict_to<T>(cache: &mut Cache<T>, g: u32, budget: usize) {
    // Stale bytes are a subset of all cached bytes; skip the bucket scan when the whole cache fits.
    if cache.total_bytes() <= budget as u64 {
        return;
    }
    let stale = |used: u32| g.wrapping_sub(used) >= 2;
    let total: usize = cache.values().filter(|e| stale(e.used)).map(|e| e.cost as usize).sum();
    if total <= budget {
        return;
    }
    let mut ages: Vec<(u32, usize)> = cache.values().filter(|e| stale(e.used)).map(|e| (g.wrapping_sub(e.used), e.cost as usize)).collect();
    ages.sort_unstable_by_key(|a| a.0);
    let (mut younger, mut kept, mut cutoff) = (0, 0, u32::MAX);
    for (i, &(age, cost)) in ages.iter().enumerate() {
        if i > 0 && ages[i - 1].0 != age { younger = kept; }
        kept += cost;
        if kept > budget {
            cutoff = age;
            break;
        }
    }
    let mut room = budget - younger;
    cache.retain(|_, e| {
        let (age, cost) = (g.wrapping_sub(e.used), e.cost as usize);
        age < cutoff || age == cutoff && cost <= room && { room -= cost; true }
    });
}

impl TextSystem {
    /// Marks the layouts of `shape` as replaced by an edit of its text, as typing or streaming
    /// makes. Unless this commit used them, they go when it ends, rather than each edit's copy
    /// taking the stale budget from views that may be shown again.
    #[doc(hidden)]
    pub fn supersede(&mut self, shape: u64) {
        self.superseded.insert(shape);
    }

    /// Drops replaced layouts this commit didn't use, then keeps layouts used in the last two
    /// A layout pass begins: a text compared before it may have gone, and another taken its
    /// address.
    #[doc(hidden)]
    pub fn forget_diff(&mut self) {
        self.last_diff = None;
        self.line_scan = None;
    }

    /// commits, and older ones, most recently used first, within each cache's stale byte budget
    /// (`STALE_BYTES`, `STALE_PARAGRAPH_BYTES`, `STALE_ELISION_BYTES`, `STALE_RUN_BYTES`).
    pub fn end_commit(&mut self) {
        let g = self.generation;
        let layouts_before = self.layouts.len();
        if !self.superseded.is_empty() {
            let gone = &self.superseded;
            self.layouts.retain(|_, e| e.used == g || !gone.contains(&e.shape));
            self.elisions.retain(|_, e| e.used == g || !gone.contains(&e.shape));
            self.paragraphs.retain(|_, e| e.used == g || !gone.contains(&e.shape));
            self.superseded.clear();
        }
        evict_to(&mut self.layouts, g, STALE_BYTES);
        evict_to(&mut self.paragraphs, g, STALE_PARAGRAPH_BYTES);
        self.last_paragraphs = None;
        self.last_diff = None;
        self.line_scan = None;
        // `superseded` and `evict_to` only remove entries; every mid-commit removal keeps `shapes`
        // consistent (`layout_live` checks `prev` still exists, and in-place re-break updates
        // `shape_key` to its new `key`), so skip scanning `shapes` when no layout left.
        if self.layouts.len() < layouts_before {
            retain_shapes(&mut self.shapes, &self.layouts);
        }
        evict_to(&mut self.elisions, g, STALE_ELISION_BYTES);
        evict_to(&mut self.runs, g, STALE_RUN_BYTES);
        if self.layout_cx_scratch.step(LayoutCxScratchEvent::EndCommit) == LayoutCxScratchEffect::ResetLayoutCx {
            #[cfg(test)]
            LAYOUT_CX_RESETS.with(|c| c.set(c.get() + 1));
            self.layout_cx.reset();
        } else {
            super::shaper_gauge::sync_shaper_gauge();
        }
        self.generation = g.wrapping_add(1);
    }

    /// A window at rest (`window::rest`): drops every layout not used by the last commit,
    /// shrinks sparse cache tables and scratch buffers, evicts cold glyph runs not painted on
    /// the latest frame, and caps retained glyph cache storage. The two-commit grace stays in
    /// `end_commit` for active view flips; at rest only what redraws the current screen stays cached.
    /// Marks cached glyph runs belonging to `layout` as used on the current frame so an upcoming
    /// [`Self::rest`] preserves them even when the last frame reused `PaintKeep` or `TextQuads`.
    #[doc(hidden)]
    pub fn touch_glyph_cache_layout(&mut self, layout: &crate::TextLayout) {
        self.glyph_cache.touch_text_layouts(std::iter::once(layout));
    }

    /// Marks cached glyph runs belonging to any visible `TextLayout` in `layouts` as used on the
    /// current frame in a single pass before [`Self::rest`].
    #[doc(hidden)]
    pub fn touch_glyph_cache_layouts<'a>(&mut self, layouts: impl Iterator<Item = &'a crate::TextLayout>) {
        self.glyph_cache.touch_text_layouts(layouts);
    }

    #[doc(hidden)]
    pub fn rest(&mut self) {
        self.trim_caches(false);
    }

    /// Periodic soft trim during sustained continuous drawing (`RestEffect::TrimUnused`): drops
    /// stale entries outside the last commit unless a mounted node still holds a strong `Rc`
    /// reference to them, shrinks sparse cache tables and scratch buffers, resets peak Parley
    /// layout scratch, drops orphaned glyph runs, and trims this thread's fallback measurer.
    #[doc(hidden)]
    pub fn trim_unused(&mut self) {
        self.trim_caches(true);
    }

    fn trim_caches(&mut self, keep_held: bool) {
        fn shrink_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(m: &mut std::collections::HashMap<K, V, S>, floor: usize) {
            let cap = (m.len().saturating_mul(2)).max(floor);
            if m.capacity() > cap {
                m.shrink_to(cap);
            }
        }
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            let cap = (v.len().saturating_mul(2)).max(floor);
            if v.capacity() > cap {
                v.shrink_to(cap);
            }
        }
        if self.generation > 0 {
            // `end_commit` moved the generation on after the last commit.
            let g = self.generation.wrapping_sub(1);
            self.layouts.retain(|_, e| e.used == g || (keep_held && Rc::strong_count(&e.value) > 1));
            self.paragraphs.retain(|_, e| e.used == g || (keep_held && Rc::strong_count(&e.value) > 1));
            self.elisions.retain(|_, e| e.used == g || (keep_held && Rc::strong_count(&e.value.layout) > 1));
            self.runs.retain(|_, e| e.used == g || (keep_held && Rc::strong_count(&e.value) > 1));
        }
        fn shrink_cache<T>(c: &mut Cache<T>, floor: usize) {
            let cap = (c.len().saturating_mul(2)).max(floor);
            if c.capacity() > cap {
                c.shrink_to(cap);
            }
        }
        retain_shapes(&mut self.shapes, &self.layouts);
        self.superseded.clear();
        self.last_paragraphs = None;
        self.last_diff = None;
        self.line_scan = None;
        shrink_cache(&mut self.layouts, 64);
        shrink_cache(&mut self.paragraphs, 32);
        shrink_cache(&mut self.elisions, 32);
        shrink_cache(&mut self.runs, 32);
        shrink_map(&mut self.shapes, 64);
        if self.ascii.len() > 64 {
            self.ascii.clear();
        }
        shrink_map(&mut self.ascii, 32);
        if self.primary_traks.len() > 64 {
            self.primary_traks.clear();
        }
        shrink_map(&mut self.primary_traks, 32);
        if self.primary_axes.len() > 64 {
            self.primary_axes.clear();
        }
        shrink_map(&mut self.primary_axes, 32);
        if self.superseded.capacity() > 64 {
            self.superseded.shrink_to(0);
        }
        self.layout_cx.reset();
        parley_engine::trim_thread_caches();
        self.layout_cx_scratch.step(LayoutCxScratchEvent::Cleared);
        self.cluster_scratch.clear();
        self.ink_spans.clear();
        self.coords_scratch.clear();
        shrink_vec(&mut self.cluster_scratch, 64);
        shrink_vec(&mut self.ink_spans, 64);
        shrink_vec(&mut self.coords_scratch, 32);
        let idle_rest = !keep_held;
        self.atlas.trim_unused();
        self.trim_masks(idle_rest);
        self.paths.trim();
        crate::outline::trim_thread_scratch(idle_rest);
        self.windows.trim(idle_rest);
        self.apple.trim();
        if idle_rest && self.color_bytes > crate::atlas::COLOR_GLYPH_IDLE_BUDGET {
            self.evict_unused_color_glyphs(true);
        }
        shrink_map(&mut self.color_glyphs, 16);
        shrink_vec(&mut self.color_pixels, 16);
        shrink_vec(&mut self.color_used, 16);
        self.family_stacks.clear();
        self.color_icons.trim();
        self.animated_icons.trim(keep_held);
        self.dynamic_icons.trim();
        if idle_rest || self.glyph_cache.is_empty() {
            self.glyph_cache.trim(idle_rest);
        } else {
            let mut cache_only = rune_core::HashSet::default();
            for e in self.layouts.values() {
                if Rc::strong_count(&e.value) == 1 && Rc::weak_count(&e.value) > 0 {
                    cache_only.insert(Rc::as_ptr(&e.value) as usize);
                }
            }
            for e in self.elisions.values() {
                if Rc::strong_count(&e.value.layout) == 1 && Rc::weak_count(&e.value.layout) > 0 {
                    cache_only.insert(Rc::as_ptr(&e.value.layout) as usize);
                }
            }
            self.glyph_cache.trim_with(false, |ptr| cache_only.contains(&ptr));
        }
        if idle_rest {
            self.feature_cache.clear();
            self.color_faces.clear();
            if !self.isolated {
                crate::fonts::system_fonts::blobs::trim_idle();
                crate::fonts::system_fonts::rest_platform();
            }
        }
        self.sync_fonts_gauge();
        crate::measure::rest();
    }

    /// The keys of the layouts held now, for [`Self::keep_prepared`].
    #[doc(hidden)]
    pub fn layout_keys(&self) -> rune_core::HashSet<u64> {
        self.layouts.keys().copied().collect()
    }

    /// Marks the layouts made since `before` was read as prepared, then keeps at most `budget`
    /// bytes of prepared layouts no view holds, by the cache's own count: past it the oldest pass's
    /// go first, and never one a mounted text holds. How many this pass added.
    #[doc(hidden)]
    pub fn keep_prepared<S: std::hash::BuildHasher>(&mut self, before: &std::collections::HashSet<u64, S>, budget: usize) -> usize {
        thread_local! { static PASS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
        let pass = PASS.with(|p| { let next = (p.get().wrapping_add(1) & PREPARED_MASK).max(1); p.set(next); next });
        let mut added = 0;
        for (k, e) in self.layouts.iter_mut() {
            if !before.contains(k) { e.set_prepared_pass(pass); added += 1; }
        }
        let held = |e: &Entry<Rc<Layout<Ink>>>| Rc::strong_count(&e.value) > 1;
        let mut loose: Vec<(u32, u64, usize)> = self.layouts.iter().filter(|(_, e)| e.prepared_pass() != 0 && !held(e)).map(|(k, e)| (pass.wrapping_sub(e.prepared_pass()) & PREPARED_MASK, *k, e.cost as usize)).collect();
        let mut total: usize = loose.iter().map(|l| l.2).sum();
        // Oldest pass first: the largest age.
        loose.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(b.2.cmp(&a.2)));
        let layouts_before = self.layouts.len();
        for (_, k, cost) in loose {
            if total <= budget { break; }
            self.layouts.remove(&k);
            total -= cost;
        }
        if self.layouts.len() < layouts_before {
            retain_shapes(&mut self.shapes, &self.layouts);
        }
        added
    }

    #[inline]
    #[doc(hidden)]
    pub fn get_elision(&mut self, key: u64) -> Option<CachedElision> {
        let g = self.generation;
        let e = self.elisions.get_mut(&key)?;
        e.used = g;
        Some(e.value.clone())
    }

    #[inline]
    #[doc(hidden)]
    pub fn insert_elision(&mut self, key: u64, shape: u64, drawn_len: usize, value: CachedElision) {
        let g = self.generation;
        self.elisions.insert(key, Entry::new(value, g, drawn_len, shape));
    }

    /// A live run owns its latest layout; don't retain every timer tick in the commit cache.
    #[doc(hidden)]
    pub fn layout_live(&mut self, text: &str, style: TextStyle, scale: f32) -> Rc<Layout<Ink>> {
        let key = shape_key(text, &[], style, scale, false, &[]);
        let cached = self.layouts.contains_key(&key);
        let prev_shape = self.shapes.get(&key).copied();
        let layout = self.layout_rich(text, &[], style, scale, None);
        if !cached {
            self.layouts.remove(&key);
            match prev_shape {
                // `layout_rich` can move an unheld stale layout out of `prev` during in-place re-break.
                Some(prev) if self.layouts.contains_key(&prev) => { self.shapes.insert(key, prev); }
                _ => { self.shapes.remove(&key); }
            }
        }
        layout
    }

    /// Refreshes `used` to the current commit generation for cached layouts, paragraphs, and
    /// elisions still held by mounted nodes (`Rc::strong_count > 1`) when a commit fast-pathed
    /// reused text nodes past [`Self::layout_text`]. Keeps those entries live across
    /// [`Self::end_commit`] and [`Self::rest`] so a subsequent resize can still re-break in place.
    #[doc(hidden)]
    pub fn touch_kept_layouts(&mut self) {
        let g = self.generation;
        for (_, e) in self.layouts.iter_mut() {
            if Rc::strong_count(&e.value) > 1 {
                e.used = g;
            }
        }
        for (_, e) in self.paragraphs.iter_mut() {
            if Rc::strong_count(&e.value) > 1 {
                e.used = g;
            }
        }
        for (_, e) in self.elisions.iter_mut() {
            if Rc::strong_count(&e.value.layout) > 1 {
                e.used = g;
            }
        }
        for (_, e) in self.runs.iter_mut() {
            if Rc::strong_count(&e.value) > 1 {
                e.used = g;
            }
        }
    }

    #[doc(hidden)]
    pub fn cached_layout_count(&self) -> usize { self.layouts.len() }

    #[doc(hidden)]
    pub fn cached_elision_count(&self) -> usize { self.elisions.len() }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;

#[cfg(test)]
mod shape_fallback_tests {
    use std::rc::Rc;
    use parley::Alignment;
    use crate::{TextInput, TextStyle, TextSystem};

    #[test]
    fn evicting_definite_layout_repoints_shapes_to_surviving_repeat_probe() {
        let style = TextStyle::new(14.0, 400.0);
        let sample = "Definite layout evicted while repeat MaxContent probe survives must still re-break without shaping from scratch.";
        for shape_key in [None, Some(0)] {
            let mut text = TextSystem::default();
            let spec = TextInput { shape_key, ..TextInput::plain(sample, &[], style) };
            drop(text.layout_for_spec(&spec, 1.0, Some(240.0), Alignment::Start));
            text.end_commit();
            let probe = text.layout_for_spec(&spec, 1.0, None, Alignment::Start);
            assert_eq!((probe.len(), text.shaped, text.cached_layout_count()), (1, 1, 2));
            drop(probe);
            text.end_commit();
            text.rest();
            assert_eq!((text.cached_layout_count(), text.shapes.len()), (1, 1));
            if let Some(sk) = shape_key { assert!(text.shapes.contains_key(&sk)); }
            assert!(text.shapes.values().all(|k| text.layouts.contains_key(k)));
            let rebroken_before = text.rebroken;
            let def_b = text.layout_for_spec(&spec, 1.0, Some(180.0), Alignment::Start);
            let ptr_b = Rc::as_ptr(&def_b);
            assert!(def_b.len() > 1);
            assert_eq!((text.shaped, text.rebroken), (1, rebroken_before + 1));
            drop(def_b);
            text.end_commit();
            let def_c = text.layout_for_spec(&spec, 1.0, Some(140.0), Alignment::Start);
            assert_eq!((Rc::as_ptr(&def_c), text.shaped), (ptr_b, 1));
        }
    }
}

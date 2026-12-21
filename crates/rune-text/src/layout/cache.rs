//! The shaped-layout caches' eviction: what stale text stays shaped between commits.

mod culled;
mod fast;
mod grid;
mod maintenance;
mod pool;
mod prob_ring;
mod retire;
mod tracker;
mod width_interval;
pub(crate) use fast::{KeyMap, L1Cache, PlainHitL0, ShapeIndex};
pub(crate) use grid::GridLayoutCache;
use pool::BrokenParagraphPool;
pub(crate) use retire::RETIRE_SYNC_SHAPED_CAP;
use retire::ParagraphRetireQueue;
pub(crate) use tracker::{CacheValue, LayoutTracker, LayoutTrackerHandle, layout_heap_bytes};

use std::rc::Rc;
use std::sync::Arc;

use crate::{BrokenParagraph, ShapedParagraph};

#[cfg(test)]
pub(crate) use crate::atlas::cache_gauge::CACHES_GAUGE;
pub(crate) use crate::atlas::cache_gauge::{CacheLease, hashbrown_map_bytes};

pub(crate) static LAYOUTS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.layouts");

/// Evicted-layout debt threshold before amortised `retain_shapes` sweeps `ShapeIndex`.
pub(super) const SHAPES_RETAIN_DEBT: usize = 64;

/// Shaped text by hash, tracking the running sum of [`Entry::cost`] across every mutation so
/// [`evict_to`] can skip scanning buckets while the whole cache fits inside its byte budget.
pub(crate) struct Cache<T> {
    map: KeyMap<Entry<T>>,
    bytes: u64,
    direct_bytes: u64,
    gauge: procwatch::Lease,
    tracker: LayoutTrackerHandle,
    hints: Option<Box<LayoutHints>>,
    recycle: Option<Box<BrokenParagraphPool>>,
    ephemeral: Option<Rc<BrokenParagraph>>,
    retired: Option<Box<ParagraphRetireQueue>>,
    ghost: Option<Box<evict::ShapeGhostRing>>,
    culled_shapes: Option<Box<culled::CulledShapeCache>>,
    l1: Option<Box<L1Cache>>,
    prob_ring: Option<Box<prob_ring::ProbRing>>,
    evict_scratch: Option<Box<retire::EvictScratch>>,
    l1_len: usize,
    has_probationary: bool,
    prob_ring_state: prob_ring::ProbRingState,
    in_runtime_frame: bool,
    retired_stepped_in_frame: bool,
    used_gen: u32,
    used_gen_bytes: u64,
    oldest_prob_gen: u32,
    prob_bytes: u64,
    last_global_epoch: u64,
}

impl<T> Cache<T> {
    pub(crate) fn with_tracker(tracker: LayoutTrackerHandle) -> Self {
        Self {
            hints: None,
            recycle: None,
            ephemeral: None,
            retired: None,
            ghost: None,
            culled_shapes: None,
            l1: None,
            prob_ring: None,
            evict_scratch: None,
            l1_len: 0,
            has_probationary: false,
            prob_ring_state: prob_ring::ProbRingState::Active,
            in_runtime_frame: false,
            retired_stepped_in_frame: false,
            used_gen: 0,
            used_gen_bytes: 0,
            oldest_prob_gen: 0,
            prob_bytes: 0,
            last_global_epoch: 0,
            map: KeyMap::default(),
            bytes: 0,
            direct_bytes: 0,
            gauge: procwatch::Lease::empty(&LAYOUTS_GAUGE),
            tracker,
        }
    }
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self::with_tracker(LayoutTracker::shared())
    }
}

impl<T> Cache<T> {
    /// Hashbrown physical bucket + control-byte + group-padding overhead of `self.map`.
    #[inline]
    pub(crate) fn map_bytes(&self) -> usize {
        hashbrown_map_bytes(self.map.capacity(), std::mem::size_of::<(u64, Entry<T>)>())
    }

    /// Total Rust-heap bytes accounted to `rune.text.layouts`: entry payloads plus `map` buckets.
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        (self.bytes.min(usize::MAX as u64) as usize).saturating_add(self.map_bytes())
    }

    /// Recycled `BrokenParagraph` pool capacity currently held by this cache.
    #[inline]
    pub(crate) fn recycled_bytes(&self) -> usize {
        self.recycle.as_ref().map_or(0, |p| p.bytes())
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if self.l1_len != self.map.len() {
            self.l1_len = self.map.len();
            if let Some(l1) = self.l1.as_deref_mut() {
                l1.invalidate_all();
            }
        }
        if procwatch::gauges_enabled() {
            self.gauge.set(
                (self.direct_bytes.min(usize::MAX as u64) as usize)
                    .saturating_add(self.map_bytes()),
            );
        }
    }

    #[inline]
    pub(super) fn clear_l1(&mut self) { self.l1 = None; self.l1_len = self.map.len(); }

    #[inline(always)]
    pub(crate) fn last_global_epoch(&self) -> u64 { self.last_global_epoch }

    #[inline]
    pub(crate) fn set_last_global_epoch(&mut self, epoch: u64) { self.last_global_epoch = epoch; }

    #[inline]
    pub(crate) fn total_bytes(&self) -> u64 {
        self.bytes
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.gauge
            .bytes()
            .saturating_add(self.tracker.with_or_default(LayoutTracker::active_gauge_bytes))
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn tracked_active_bytes(&self) -> usize {
        self.tracker.with_or_default(LayoutTracker::active_gauge_bytes)
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        self.map.capacity()
    }

    #[inline]
    pub(crate) fn contains_key(&self, k: &u64) -> bool {
        self.map.contains_key(k)
    }

    #[inline]
    pub(crate) fn get(&self, k: &u64) -> Option<&Entry<T>> {
        self.map.get(k)
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, k: &u64) -> Option<&mut Entry<T>> {
        self.map.get_mut(k)
    }

    /// Evicted-but-externally-pinned `Rc` layout bytes still accounted to `LAYOUTS_GAUGE`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn detached_bytes(&self) -> usize {
        self.tracker.with_or_default(LayoutTracker::detached_bytes)
    }

    /// Prunes evicted `Weak` layout handles whose last external `Rc` has dropped, releasing their
    /// `LAYOUTS_GAUGE` bytes promptly.
    #[inline]
    pub(crate) fn prune_detached(&mut self) {
        self.tracker.with_mut(LayoutTracker::prune_detached);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn detached_count(&self) -> usize {
        self.tracker.with_or_default(LayoutTracker::detached_len)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn detached_gauge_bytes(&self) -> usize {
        self.tracker.with_or_default(LayoutTracker::detached_gauge_bytes)
    }

    #[inline]
    pub(crate) fn shrink_to(&mut self, min_capacity: usize) {
        self.map.shrink_to(min_capacity);
        self.sync_gauge();
        self.prune_detached();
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
pub(crate) fn take_layout_cx_resets() -> usize {
    LAYOUT_CX_RESETS.with(|c| c.replace(0))
}

#[inline]
fn retain_shapes(shapes: &mut ShapeIndex, layouts: &Cache<Rc<BrokenParagraph>>) {
    #[cfg(test)]
    SHAPES_RETAINS.with(|c| c.set(c.get() + 1));
    if shapes.is_exact(layouts.len()) {
        debug_assert!(shapes.map.values().all(|key| layouts.contains_key(key)));
        shapes.evict_debt = 0;
        shapes.sync_gauge();
        return;
    }
    let before = shapes.map.len();
    let untracked = shapes.untracked;
    shapes.map.retain(|_, key| layouts.contains_key(key));
    // Repoint any evicted `shapes[shape]` to a surviving layout (preferring definite over repeat probe),
    // including entries already removed in O(1) via `ShapeIndex::note_evicted` (`evict_debt > 0`).
    if (untracked || shapes.map.len() < before || shapes.evict_debt > 0) && layouts.len() > 0 {
        for (&key, entry) in layouts.iter() {
            match shapes.map.entry(entry.shape) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(key);
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    if !entry.is_repeat_probe()
                        && layouts.get(slot.get()).is_some_and(Entry::is_repeat_probe)
                    {
                        slot.insert(key);
                    }
                }
            }
        }
    }
    shapes.evict_debt = 0;
    shapes.untracked = false;
    shapes.sync_gauge();
}

/// Keys only: the previous widths can be reused once their nodes let go.
/// Eviction and ownership stay with the ordinary cache.
/// Organized as 64 sets × 32 ways (2,048 entries, 32 KiB) so multi-width flex/grid passes on the
/// same `shape_key` retain up to 32 alternate widths without direct-mapped thrashing.
const ALTERNATE_SETS: usize = 64;
const ALTERNATE_WAYS: usize = 32;
const ALTERNATES: usize = ALTERNATE_SETS * ALTERNATE_WAYS;
const INTRINSICS: usize = 1024;
const PROBE_BYTES: usize = 128 << 10;

#[derive(Default)]
struct Intrinsic {
    key: u64,
    widths: Option<(f32, f32)>,
    probe: Option<Rc<BrokenParagraph>>,
    cost: usize,
}

struct LayoutHints {
    alternate: Box<[(u64, u64)]>,
    alt_cursor: [u8; ALTERNATE_SETS],
    intrinsic: Box<[Intrinsic]>,
    intervals: Option<Box<width_interval::IntervalTable>>,
    probe_bytes: usize,
    lease: CacheLease,
}

impl Default for LayoutHints {
    fn default() -> Self {
        Self {
            alternate: Box::default(), alt_cursor: [0; ALTERNATE_SETS], intrinsic: Box::default(),
            intervals: None, probe_bytes: 0, lease: CacheLease::default(),
        }
    }
}

impl LayoutHints {
    fn sync(&mut self) {
        self.lease.set(
            std::mem::size_of::<Self>()
                + std::mem::size_of_val(&*self.alternate)
                + std::mem::size_of_val(&*self.intrinsic)
                + self.intervals.as_deref().map_or(0, width_interval::IntervalTable::heap_bytes)
                + self.probe_bytes,
        );
    }
}

impl Cache<Rc<BrokenParagraph>> {
    /// Warm-path layout lookup fronted by a 64-slot direct-mapped L1 hit table (`Weak`-backed so
    /// `Rc::strong_count` stays exact). On an L1 hit at the same commit generation `g`, skips the
    /// `KeyMap` probe completely; on an L1 miss, probes `self.map`, touches `g`, and populates L1.
    #[inline(always)]
    pub(crate) fn get_hit_rc(&mut self, key: u64, g: u32) -> Option<Rc<BrokenParagraph>> {
        if let Some(l1) = self.l1.as_deref()
            && let Some(rc) = l1.get(key, g)
        {
            return Some(rc);
        }
        self.get_hit_rc_slow(key, g)
    }

    #[inline]
    fn get_hit_rc_slow(&mut self, key: u64, g: u32) -> Option<Rc<BrokenParagraph>> {
        let entry = self.map.get_mut(&key)?;
        let (was_used, was_promoted, cost) = (entry.used, entry.is_promoted(), entry.cost);
        entry.touch(g);
        let rc = entry.value.clone();
        if was_used != g {
            self.note_used_touch(g, cost, was_promoted);
        }
        self.l1.get_or_insert_with(L1Cache::new).put(key, g, &rc);
        self.l1_len = self.map.len();
        Some(rc)
    }

    /// Primes the 64-slot direct-mapped L1 table for a freshly inserted layout at commit `g`.
    #[inline]
    pub(crate) fn prime_l1(&mut self, key: u64, g: u32, rc: &Rc<BrokenParagraph>) {
        self.l1.get_or_insert_with(L1Cache::new).put(key, g, rc);
        self.l1_len = self.map.len();
    }

    fn clear_hints(&mut self) {
        self.hints = None;
        self.ghost = None;
    }

    pub(super) fn clear_recycled(&mut self) {
        self.recycle = None;
    }

    #[cfg(test)]
    pub(crate) fn recycled_count(&self) -> usize {
        self.recycle.as_ref().map_or(0, |p| p.len())
    }

    #[cfg(test)]
    pub(crate) fn recycled_total_slots(&self) -> usize {
        self.recycle.as_ref().map_or(0, |p| p.len_slots())
    }

    #[cfg(test)]
    pub(crate) fn recycled_gauge_bytes(&self) -> usize {
        self.recycle.as_ref().map_or(0, |p| p.gauge_bytes())
    }

    #[cfg(test)]
    pub(crate) fn has_ephemeral(&self) -> bool {
        self.ephemeral.is_some()
    }

    pub(super) fn take_recycled(
        &mut self,
        text_len: usize,
        allow_ephemeral: bool,
    ) -> (Rc<BrokenParagraph>, usize, bool) {
        if allow_ephemeral
            && let Some(rc) = self.ephemeral.take()
        {
            return (rc, 0, true);
        }
        let want = estimate_layout_bytes(text_len);
        let (rc, cap) = self
            .recycle
            .as_mut()
            .and_then(|p| p.take(want))
            .unwrap_or_else(|| (Rc::new(BrokenParagraph::default()), 0));
        (rc, cap, false)
    }

    pub(super) fn take_recycled_shaped(&mut self, text_len: usize) -> Option<Arc<ShapedParagraph>> {
        let want = estimate_layout_bytes(text_len);
        self.recycle.as_mut()?.take_shaped(want)
    }

    #[cfg(test)]
    pub(crate) fn has_hints(&self) -> bool {
        self.hints.is_some()
    }

    pub(super) fn remember_width(&mut self, shape: u64, key: u64) {
        let hints = self.hints.get_or_insert_with(Box::default);
        if hints.alternate.is_empty() {
            hints.alternate = vec![(0, 0); ALTERNATES].into_boxed_slice();
            hints.sync();
        }
        let set = (shape as usize) & (ALTERNATE_SETS - 1);
        let base = set * ALTERNATE_WAYS;
        let ways = &mut hints.alternate[base..base + ALTERNATE_WAYS];
        if ways.contains(&(shape, key)) {
            return;
        }
        let cursor = &mut hints.alt_cursor[set];
        let way = (*cursor as usize) & (ALTERNATE_WAYS - 1);
        ways[way] = (shape, key);
        *cursor = cursor.wrapping_add(1) & ((ALTERNATE_WAYS - 1) as u8);
    }

    pub(super) fn spare_width(&self, shape: u64, g: u32) -> Option<u64> {
        let hints = self.hints.as_ref()?;
        let set = (shape as usize) & (ALTERNATE_SETS - 1);
        let base = set * ALTERNATE_WAYS;
        let ways = hints.alternate.get(base..base + ALTERNATE_WAYS)?;
        let start = (hints.alt_cursor[set] as usize) & (ALTERNATE_WAYS - 1);
        let (before, from_start) = ways.split_at(start);
        for &(tag, key) in from_start.iter().chain(before.iter()) {
            if tag != shape {
                continue;
            }
            if let Some(e) = self.get(&key)
                && e.shape == shape
                && e.used != g
                && !e.is_repeat_probe()
                && Rc::strong_count(&e.value) == 1
            {
                return Some(key);
            }
        }
        None
    }

    pub(super) fn intrinsic_widths(&self, key: u64) -> Option<(f32, f32)> {
        let slot = self
            .hints
            .as_ref()?
            .intrinsic
            .get(key as usize % INTRINSICS)?;
        slot.widths.filter(|_| slot.key == key)
    }

    /// The normal layout cache never sees a min-content probe. Keep the
    /// measured pair and, while within budget, lend its buffer once to a
    /// matching display layout. Different scales have different shape keys.
    pub(super) fn remember_intrinsic(
        &mut self,
        key: u64,
        widths: (f32, f32),
        probe: Rc<BrokenParagraph>,
        _len: usize,
    ) {
        let hints = self.hints.get_or_insert_with(Box::default);
        if hints.intrinsic.is_empty() {
            hints.intrinsic = std::iter::repeat_with(Intrinsic::default)
                .take(INTRINSICS)
                .collect();
        }
        let slot = &mut hints.intrinsic[key as usize % INTRINSICS];
        hints.probe_bytes -= slot.cost;
        let cost = layout_heap_bytes(&probe);
        let keep = cost <= PROBE_BYTES - hints.probe_bytes;
        *slot = Intrinsic {
            key,
            widths: Some(widths),
            probe: keep.then_some(probe),
            cost: if keep { cost } else { 0 },
        };
        hints.probe_bytes += slot.cost;
        hints.sync();
    }

    pub(super) fn take_intrinsic(&mut self, key: u64) -> Option<Rc<BrokenParagraph>> {
        let hints = self.hints.as_mut()?;
        let slot = hints.intrinsic.get_mut(key as usize % INTRINSICS)?;
        if slot.key != key {
            return None;
        }
        let probe = slot.probe.take()?;
        hints.probe_bytes -= std::mem::take(&mut slot.cost);
        hints.sync();
        Some(probe)
    }
}

/// Where a layout [`TextSystem::layout_keyed`](crate::TextSystem::layout_keyed) makes is kept.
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
    pub layout: Rc<BrokenParagraph>,
    pub head: usize,
    pub tail: usize,
}

pub(crate) struct Entry<T> {
    pub(crate) value: T,
    /// The commit generation it was last used in.
    pub(crate) used: u32,
    /// About how many heap bytes it holds.
    pub(crate) cost: u32,
    /// The [`shape_key`](crate::shape_key) it lays out, or 0 for a run.
    shape: u64,
    /// Low 29 bits: the `Tx::prepare_text` pass that made it, numbered from 1 (0 when a view
    /// made it). Bit 31 (`UNCONSTRAINED_BIT`): broken with `max_width == None` and not yet used
    /// to satisfy a definite-width single-line hit. Bit 30 (`REPEAT_PROBE_BIT`): unconstrained
    /// entry recreated by re-breaking an existing layout, kept cached across future commits.
    /// Bit 29 (`PROMOTED_BIT`): re-hit in a later commit (scan-resistant SLRU protected segment).
    prepared: u32,
    /// For plain, start-aligned, LTR, single-line layouts with no hard breaks or indents:
    /// the line's full advance in device px; `NaN` when not reusable across wider `max_width`s.
    /// Occupies the existing 4-byte tail padding after `prepared`.
    single_line_adv: f32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Entry<Rc<BrokenParagraph>>>() == 32);

/// Bit 31 of `Entry::prepared`: marks an unconstrained (`max_width == None`) layout entry.
const UNCONSTRAINED_BIT: u32 = 1 << 31;
/// Bit 30 of `Entry::prepared`: marks a repeat unconstrained probe kept alongside definite widths.
const REPEAT_PROBE_BIT: u32 = 1 << 30;
/// Bit 29 of `Entry::prepared`: marks an entry re-hit across commits (SLRU protected segment).
const PROMOTED_BIT: u32 = 1 << 29;
/// Bit 28 of `Entry::prepared`: tracked as a single container pointer in `LayoutTracker` (O(1)).
const TRACKED_WHOLE_BIT: u32 = 1 << 28;
/// Flag bits preserved across `keep_prepared` pass updates.
const ENTRY_FLAGS_MASK: u32 = UNCONSTRAINED_BIT | REPEAT_PROBE_BIT | PROMOTED_BIT | TRACKED_WHOLE_BIT;
/// Low 29 bits of `Entry::prepared`: the `Tx::prepare_text` pass counter (`1..=PREPARED_MASK`).
const PREPARED_MASK: u32 = !ENTRY_FLAGS_MASK;

/// Safety margin (device px) above a single line's full advance before reusing across widths,
/// so boundary widths within 1/64 px still run Parley's exact line breaker.
const SINGLE_LINE_MARGIN: f32 = 1.0 / 64.0;

impl<T> Entry<T> {
    #[inline]
    pub(in crate::layout) fn shape(&self) -> u64 {
        self.shape
    }
}

impl<T: CacheValue> Entry<T> {
    pub(crate) fn new(value: T, used: u32, text_len: usize, shape: u64) -> Self {
        let cost = value.layout_cost(text_len).min(u32::MAX as usize) as u32;
        Entry {
            value,
            used,
            cost,
            shape,
            prepared: 0,
            single_line_adv: f32::NAN,
        }
    }
}

impl<T> Entry<T> {
    #[inline] pub(crate) fn with_tracked_whole(mut self) -> Self { self.prepared |= TRACKED_WHOLE_BIT; self }
    #[inline] pub(crate) fn is_tracked_whole(&self) -> bool { self.prepared & TRACKED_WHOLE_BIT != 0 }
    #[inline]
    pub(crate) fn with_min_cost(mut self, min_cost: usize) -> Self {
        let min_u32 = min_cost.min(u32::MAX as usize) as u32;
        if min_u32 > self.cost {
            self.cost = min_u32;
        }
        self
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

    /// Records a cache hit in commit `g`. Re-hitting in a later commit promotes this entry into
    /// the scan-resistant SLRU protected segment.
    #[inline]
    pub(crate) fn touch(&mut self, g: u32) {
        if self.used != g {
            self.used = g;
            self.prepared |= PROMOTED_BIT;
        }
    }

    #[inline]
    pub(crate) fn is_promoted(&self) -> bool {
        (self.prepared & PROMOTED_BIT) != 0
    }

    #[inline]
    pub(crate) fn with_promoted(mut self, promoted: bool) -> Self {
        if promoted {
            self.prepared |= PROMOTED_BIT;
        }
        self
    }

    #[inline]
    pub(crate) fn promote(&mut self) -> bool {
        if self.is_promoted() {
            return false;
        }
        self.prepared |= PROMOTED_BIT;
        true
    }

    #[inline]
    pub(crate) fn demote(&mut self) {
        self.prepared &= !PROMOTED_BIT;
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

impl Entry<Rc<BrokenParagraph>> {
    /// True when this cached layout can be removed and re-broken in place for commit `g` at
    /// `max_width`: never if another caller holds a clone or if it is a retained repeat probe;
    /// in the same commit when a min- or max-content probe becomes a definite width or a
    /// min-content probe advances to a max-content probe; across commits whenever the new request
    /// is definite (or the old entry was unconstrained), keeping a prior-commit definite layout
    /// intact when a repeat `MaxContent` probe arrives.
    #[inline]
    pub(crate) fn can_rebreak_in_place(
        &self,
        g: u32,
        max_width: Option<f32>,
        min_probe: impl FnOnce() -> bool,
    ) -> bool {
        if Rc::strong_count(&self.value) != 1 || self.is_repeat_probe() {
            return false;
        }
        if self.used == g {
            if max_width.is_some() {
                self.is_unconstrained() || min_probe()
            } else {
                min_probe()
            }
        } else {
            max_width.is_some() || self.is_unconstrained()
        }
    }

    /// Builds the replacement cache entry after re-breaking, preserving `moved_prepared` when
    /// moved in place and marking retained repeat unconstrained probes with `REPEAT_PROBE_BIT`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn rebroken(
        value: Rc<BrokenParagraph>,
        used: u32,
        text_len: usize,
        shape: u64,
        adv: f32,
        max_width: Option<f32>,
        moved_prepared: u32,
        promoted: bool,
        min_cost: usize,
        repeat_probe: bool,
    ) -> Self {
        let mut entry = Entry::new(value, used, text_len, shape)
            .with_min_cost(min_cost)
            .with_single_line_adv(adv)
            .with_unconstrained(max_width.is_none())
            .with_promoted(promoted);
        if moved_prepared != 0 {
            entry.set_prepared_pass(moved_prepared);
        }
        if repeat_probe {
            entry.set_repeat_probe();
        }
        entry
    }
}

/// Computes the reusable single-line advance for `layout`, or `f32::NAN` when width-sensitive.
#[inline]
pub(crate) fn single_line_advance(layout: &BrokenParagraph, text: &str, eligible: bool) -> f32 {
    if !eligible
        || layout.is_rtl()
        || layout.len() != 1
        || text.as_bytes().iter().any(|&b| b == b'\n' || b == b'\r')
    {
        return f32::NAN;
    }
    let Some(line) = layout.get(0) else {
        return f32::NAN;
    };
    let m = line.metrics();
    if line.text_range() != (0..text.len())
        || m.offset != 0.0
        || m.indent != 0.0
        || m.hanging_advance > 0.0
    {
        return f32::NAN;
    }
    let adv = layout.full_width().max(layout.width()).max(m.advance);
    if adv.is_finite() && adv >= 0.0 {
        adv
    } else {
        f32::NAN
    }
}

/// Fallback byte estimate for unshaped capacity targets (`take_recycled`), `ParagraphLayout`
/// unit accounting, and synthetic unit tests when no shaped `BrokenParagraph` is available.
const LAYOUT_PER_BYTE: usize = 40;
const LAYOUT_BASE: usize = 1280;

#[inline]
pub(super) fn estimate_layout_bytes(text_len: usize) -> usize {
    text_len
        .saturating_mul(LAYOUT_PER_BYTE)
        .saturating_add(LAYOUT_BASE)
}

impl<T> Cache<Rc<T>> {
    /// Promotes the cached entry at `key` into the protected SLRU segment without advancing
    /// `used` when `key` is non-zero and still holds the exact `Rc` allocation `value`.
    #[inline]
    pub(crate) fn promote_if_same(&mut self, key: u64, value: &Rc<T>) {
        if key == 0 {
            return;
        }
        if let Some(entry) = self.map.get_mut(&key)
            && Rc::ptr_eq(&entry.value, value)
            && entry.promote()
        {
            let cost = entry.cost;
            self.prob_bytes = self.prob_bytes.saturating_sub(cost as u64);
        }
    }
}

impl crate::TextSystem {
    /// Promotes `layout`'s cached entry (when still resident) into the protected SLRU segment in
    /// O(1) without allocating or advancing its commit generation, so parked-subtree layouts
    /// survive past `PROB_MAX_AGE_COMMITS` after their node handles are dropped while still
    /// honoring `STALE_BYTES`, `superseded`, `ColdTrim`, and `IdleRest`.
    #[doc(hidden)]
    #[inline]
    pub fn promote_layout(&mut self, layout: &crate::TextLayout) {
        match layout {
            crate::TextLayout::Single(rc) => {
                self.layouts.promote_if_same(rc.cache_key.get(), rc);
            }
            crate::TextLayout::Columns(cols) => {
                self.layouts
                    .promote_if_same(cols.layout.cache_key.get(), &cols.layout);
            }
            crate::TextLayout::Paragraphs(pl) => {
                if let Some(key) = pl.cache_key_hint() {
                    self.paragraphs.promote_if_same(key, pl);
                }
            }
            crate::TextLayout::Custom(_) => {}
        }
    }
}

#[path = "cache_evict.rs"]
mod evict;
use evict::{evict_shared_slru, evict_to};
pub(crate) use evict::{STALE_BYTES, STALE_ELISION_BYTES, STALE_RUN_BYTES, SlruScratch};

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cache/shape_fallback_tests.rs"]
mod shape_fallback_tests;

#[cfg(test)]
#[path = "cache_ring_tests.rs"]
mod ring_tests;

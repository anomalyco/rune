#![forbid(unsafe_code)]
//! Shaped-layout cache stale SLRU eviction budgets and oversized `parley::LayoutContext` scratch
//! reset state machine.

use super::{Cache, CacheValue, Entry};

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
                *self = Self::Oversized {
                    touched_this_commit: true,
                    quiet_commits: 0,
                };
                LayoutCxScratchEffect::None
            }
            (Self::Normal, LayoutCxScratchEvent::EndCommit) => LayoutCxScratchEffect::None,
            (
                Self::Oversized {
                    touched_this_commit: true,
                    ..
                },
                LayoutCxScratchEvent::EndCommit,
            ) => {
                *self = Self::Oversized {
                    touched_this_commit: false,
                    quiet_commits: 0,
                };
                LayoutCxScratchEffect::None
            }
            (
                Self::Oversized {
                    touched_this_commit: false,
                    quiet_commits,
                },
                LayoutCxScratchEvent::EndCommit,
            ) => {
                let next = quiet_commits.saturating_add(1);
                if next >= LAYOUT_CX_QUIET_COMMITS {
                    *self = Self::Normal;
                    LayoutCxScratchEffect::ResetLayoutCx
                } else {
                    *self = Self::Oversized {
                        touched_this_commit: false,
                        quiet_commits: next,
                    };
                    LayoutCxScratchEffect::None
                }
            }
        }
    }
}

/// Shared heap byte budget across `layouts` + `paragraphs` (entry payloads plus hashbrown
/// `map_bytes()`) kept after the commit that used them, evicted via 2-segment scan-resistant SLRU
/// (`~80%` protected / `~20%` probationary) with a bounded recently-evicted `shape_key` ghost ring.
/// Native desktop budgets `16 MiB` so cyclic multi-tab working sets stay warm; `wasm32`, `ios`,
/// and `android` keep `384 KiB` for mobile/Safari headroom. Live entries used in the current commit
/// (or still held by mounted nodes) are never evicted regardless of budget, `ColdTrim` still trims
/// down to `512 KiB`, and `TextSystem::rest` still evicts every stale entry and ghost key to 0.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const STALE_BYTES: usize = 16 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const STALE_BYTES: usize = 384 << 10;

/// Fixed slot cap for the recently-evicted `shape_key` ghost ring (power of two).
pub(super) const SHAPE_GHOST_CAP: usize = 4096;
const _: () = assert!(SHAPE_GHOST_CAP.is_power_of_two());

/// Compact fixed-cap ring of recently SLRU-evicted `shape_key`s so re-shaped layouts under cyclic
/// multi-tab switching insert directly with `PROMOTED_BIT = 1` instead of starving in the `20%`
/// probationary segment. Accounted to `rune.text.caches` and cleared on `IdleRest` / `ColdTrim`.
#[derive(Default)]
pub(super) struct ShapeGhostRing {
    ring: Vec<u64>,
    set: rune_core::HashSet<u64>,
    cursor: usize,
    lease: super::CacheLease,
}

impl ShapeGhostRing {
    fn sync_gauge(&mut self) {
        let ring_bytes = self.ring.capacity().saturating_mul(std::mem::size_of::<u64>());
        let set_bytes = super::hashbrown_map_bytes(self.set.capacity(), std::mem::size_of::<u64>());
        self.lease.set(
            std::mem::size_of::<Self>()
                .saturating_add(ring_bytes)
                .saturating_add(set_bytes),
        );
    }

    #[inline]
    pub(super) fn push(&mut self, shape: u64) {
        if shape == 0 || !self.set.insert(shape) {
            return;
        }
        if self.ring.len() < SHAPE_GHOST_CAP {
            self.ring.push(shape);
        } else {
            let evicted = std::mem::replace(&mut self.ring[self.cursor], shape);
            self.cursor = (self.cursor + 1) & (SHAPE_GHOST_CAP - 1);
            self.set.remove(&evicted);
        }
        self.sync_gauge();
    }

    #[inline]
    pub(super) fn contains(&self, shape: u64) -> bool {
        shape != 0 && self.set.contains(&shape)
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.ring.len()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.lease.bytes()
    }
}

impl<T> Cache<T> {
    #[inline]
    pub(super) fn record_ghost_shapes(&mut self, shapes: &[u64]) {
        if shapes.is_empty() {
            return;
        }
        let ghost = self.ghost.get_or_insert_with(Box::default);
        for &shape in shapes {
            ghost.push(shape);
        }
    }

    #[inline]
    pub(super) fn clear_ghost(&mut self) {
        self.ghost = None;
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn ghost_len(&self) -> usize {
        self.ghost.as_deref().map_or(0, ShapeGhostRing::len)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn ghost_gauge_bytes(&self) -> usize {
        self.ghost.as_deref().map_or(0, ShapeGhostRing::gauge_bytes)
    }
}

/// Stale byte budget for middle/tail-elided single-line labels (`TextSystem::elisions`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const STALE_ELISION_BYTES: usize = 256 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const STALE_ELISION_BYTES: usize = 96 << 10;

/// Stale byte budget for inline `RunLayout` entries (`TextSystem::runs`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const STALE_RUN_BYTES: usize = 256 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const STALE_RUN_BYTES: usize = 96 << 10;

/// Shared stale byte floor for `layouts` + `paragraphs` during an explicit post-close cold trim
/// (`TextSystem::trim_after_view_close` / `Tx::request_cold_trim`): immediately reclaims closed
/// views below the `16 MiB` desktop `STALE_BYTES` ceiling while keeping a compact `512 KiB` warm
/// cushion for recent labels and code blocks.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_TRIM_STALE_BYTES: usize = 512 << 10;

/// Stale byte floor for `elisions` during an explicit post-close cold trim.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_TRIM_ELISION_BYTES: usize = 64 << 10;

/// Stale byte floor for `runs` during an explicit post-close cold trim.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_TRIM_RUN_BYTES: usize = 64 << 10;

/// Maximum commit-generation age for unreferenced stale entries retained across native desktop
/// `TextSystem::trim_unused()` sweeps.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) const TRIM_MAX_AGE_COMMITS: u32 = 128;

/// Fraction (`80%`) of the stale entry budget capped for the SLRU protected segment (entries
/// re-hit in a subsequent commit); the remaining `>= 20%` gives probationary entries room to earn
/// promotion while keeping warm tabs protected from one-shot scans.
const SLRU_PROTECTED_NUM: usize = 4;
const SLRU_PROTECTED_DEN: usize = 5;

#[inline]
fn shrink_cache_to_fit<T>(cache: &mut Cache<T>) {
    let target = cache.len().saturating_add(cache.len() >> 2).max(16);
    if cache.capacity() > target {
        cache.shrink_to(target);
    }
}

/// Shrinks an oversized sparse hashbrown table when `cache.map_bytes()` alone exceeds `budget`,
/// so a large-to-small tab transition does not pin `entry_budget = 0` across subsequent commits.
#[inline]
fn shrink_oversized_map<T>(cache: &mut Cache<T>, budget: usize) {
    if cache.map_bytes() > budget {
        shrink_cache_to_fit(cache);
    }
}

#[inline]
fn shrink_oversized_shared(
    layouts: &mut Cache<std::rc::Rc<crate::Layout<crate::Ink>>>,
    paragraphs: &mut Cache<std::rc::Rc<crate::ParagraphLayout>>,
    budget: usize,
) {
    if layouts.map_bytes().saturating_add(paragraphs.map_bytes()) > budget {
        shrink_cache_to_fit(layouts);
        shrink_cache_to_fit(paragraphs);
    }
}

/// Whether a cached layout entry is still pinned live by a mounted node (`Rc::strong_count > 1`).
pub(super) trait CachePinned {
    #[inline]
    fn is_pinned(&self) -> bool {
        false
    }
}

impl<T: ?Sized> CachePinned for std::rc::Rc<T> {
    #[inline]
    fn is_pinned(&self) -> bool {
        std::rc::Rc::strong_count(self) > 1
    }
}

impl CachePinned for super::CachedElision {
    #[inline]
    fn is_pinned(&self) -> bool {
        std::rc::Rc::strong_count(&self.layout) > 1
    }
}

#[cfg(test)]
impl CachePinned for u32 {}

#[derive(Clone, Copy)]
struct Cutoff {
    age: u32,
    room: usize,
}

impl Cutoff {
    #[inline]
    fn admit(&mut self, age: u32, cost: usize) -> bool {
        age < self.age
            || age == self.age && cost <= self.room && {
                self.room -= cost;
                true
            }
    }
}

/// Computes the newest-first `(cutoff, younger_bytes, all_fit_bytes)` keeping up to `budget`
/// bytes from `items` (sorted in-place by ascending `age`).
fn compute_cutoff(items: &mut [(u32, usize)], budget: usize) -> (Cutoff, usize, Option<usize>) {
    if budget == 0 {
        return (
            Cutoff { age: 0, room: 0 },
            0,
            items.is_empty().then_some(0),
        );
    }
    items.sort_unstable_by_key(|a| a.0);
    let (mut younger, mut kept, mut cutoff) = (0usize, 0usize, u32::MAX);
    for (i, &(age, cost)) in items.iter().enumerate() {
        if i > 0 && items[i - 1].0 != age {
            younger = kept;
        }
        kept = kept.saturating_add(cost);
        if kept > budget {
            cutoff = age;
            break;
        }
    }
    if cutoff == u32::MAX {
        return (Cutoff { age: u32::MAX, room: 0 }, kept, Some(kept));
    }
    let room = budget.saturating_sub(younger);
    (Cutoff { age: cutoff, room }, younger, None)
}

/// Two-segment scan-resistant SLRU eviction plan (`~80%` protected / `~20%` probationary).
/// Protected entries overflowing the `80%` cap demote into probationary so the full `100%`
/// stale budget stays utilized while one-shot scans cannot evict warm working sets.
struct SlruPlan {
    prot: Cutoff,
    prob: Cutoff,
}

impl SlruPlan {
    fn build(
        prot: &mut [(u32, usize)],
        prob: &mut Vec<(u32, usize)>,
        entry_budget: usize,
    ) -> Self {
        let prot_cap = entry_budget
            .saturating_mul(SLRU_PROTECTED_NUM)
            / SLRU_PROTECTED_DEN;
        let (mut prot_cutoff, prot_younger, all_prot_bytes) = compute_cutoff(prot, prot_cap);
        let prot_used = match all_prot_bytes {
            Some(used) => used,
            None => {
                let mut sim = prot_cutoff;
                let mut used = 0usize;
                for &(age, cost) in prot.iter() {
                    if sim.admit(age, cost) {
                        used = used.saturating_add(cost);
                    } else {
                        prob.push((age, cost));
                    }
                }
                // Cap `prot_cutoff.room` at the simulated `used - prot_younger` so `retain` never
                // exceeds `prot_used` in any HashMap order while giving 100% of unused protected
                // headroom to probationary.
                prot_cutoff.room = used.saturating_sub(prot_younger);
                used
            }
        };
        let prob_budget = entry_budget.saturating_sub(prot_used);
        let (prob_cutoff, _, _) = compute_cutoff(prob, prob_budget);
        Self {
            prot: prot_cutoff,
            prob: prob_cutoff,
        }
    }

    #[inline]
    fn keep<T>(&mut self, e: &mut Entry<T>, age: u32) -> bool {
        let cost = e.cost as usize;
        if e.is_promoted() {
            if self.prot.admit(age, cost) {
                return true;
            }
            e.demote();
        }
        self.prob.admit(age, cost)
    }
}

/// Drops what `cache` hasn't used in the current commit (`age >= 1`) once stale entries plus
/// hashbrown `map_bytes()` outgrow `budget` bytes, using 2-segment scan-resistant SLRU while
/// preserving entries pinned live by mounted nodes (`CachePinned::is_pinned`).
pub(super) fn evict_to<T: CachePinned + CacheValue>(cache: &mut Cache<T>, g: u32, budget: usize) {
    cache.prune_detached();
    if cache.heap_bytes() <= budget {
        return;
    }
    shrink_oversized_map(cache, budget);
    let entry_budget = budget.saturating_sub(cache.map_bytes());
    let mut stale_bytes = 0usize;
    for e in cache.values() {
        if e.used == g || e.value.is_pinned() {
            continue;
        }
        stale_bytes = stale_bytes.saturating_add(e.cost as usize);
    }
    if stale_bytes <= entry_budget {
        return;
    }
    let mut prot = Vec::new();
    let mut prob = Vec::new();
    for e in cache.values() {
        if e.used == g || e.value.is_pinned() {
            continue;
        }
        let item = (g.wrapping_sub(e.used), e.cost as usize);
        if e.is_promoted() {
            prot.push(item);
        } else {
            prob.push(item);
        }
    }
    let mut plan = SlruPlan::build(&mut prot, &mut prob, entry_budget);
    cache.retain(|_, e| {
        if e.used == g || e.value.is_pinned() {
            return true;
        }
        plan.keep(e, g.wrapping_sub(e.used))
    });
    shrink_oversized_map(cache, budget);
}

/// Jointly evicts unpinned stale entries across `layouts` and `paragraphs` under one shared
/// `budget` using 2-segment scan-resistant SLRU, recycling evicted single-owner `Layout<Ink>`
/// buffers (including inner `ParagraphLayout` layouts) into `layouts`'s `LayoutPool` when
/// `recycle` is true and updating `shapes` in `O(evicted)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn evict_shared_slru(
    layouts: &mut Cache<std::rc::Rc<crate::Layout<crate::Ink>>>,
    paragraphs: &mut Cache<std::rc::Rc<crate::ParagraphLayout>>,
    shapes: &mut super::ShapeIndex,
    layout_ids: &mut crate::layout::id::LayoutIds,
    g: u32,
    budget: usize,
    max_age: Option<u32>,
    recycle: bool,
) {
    layouts.prune_detached();
    paragraphs.prune_detached();
    if !recycle {
        layouts.clear_ghost();
    }
    if max_age.is_none() && layouts.heap_bytes().saturating_add(paragraphs.heap_bytes()) <= budget {
        return;
    }
    shrink_oversized_shared(layouts, paragraphs, budget);
    let entry_budget =
        budget.saturating_sub(layouts.map_bytes().saturating_add(paragraphs.map_bytes()));
    let mut has_over_age = false;
    let mut stale_bytes = 0usize;
    for e in layouts.values() {
        if e.used == g || e.value.is_pinned() {
            continue;
        }
        let age = g.wrapping_sub(e.used);
        if max_age.is_some_and(|ma| age >= ma) {
            has_over_age = true;
        } else {
            stale_bytes = stale_bytes.saturating_add(e.cost as usize);
        }
    }
    for e in paragraphs.values() {
        if e.used == g || e.value.is_pinned() {
            continue;
        }
        let age = g.wrapping_sub(e.used);
        if max_age.is_some_and(|ma| age >= ma) {
            has_over_age = true;
        } else {
            stale_bytes = stale_bytes.saturating_add(e.cost as usize);
        }
    }
    if !has_over_age && stale_bytes <= entry_budget {
        return;
    }
    if stale_bytes <= entry_budget {
        let ma = max_age.unwrap_or(u32::MAX);
        layouts.retain_evicting(shapes, layout_ids, recycle, |_, e| {
            e.used == g || e.value.is_pinned() || g.wrapping_sub(e.used) < ma
        });
        paragraphs.retain_evicting(layouts, layout_ids, recycle, |_, e| {
            e.used == g || e.value.is_pinned() || g.wrapping_sub(e.used) < ma
        });
        shrink_oversized_shared(layouts, paragraphs, budget);
        return;
    }
    let mut prot = Vec::new();
    let mut prob = Vec::new();
    for e in layouts.values() {
        if e.used == g || e.value.is_pinned() {
            continue;
        }
        let age = g.wrapping_sub(e.used);
        if max_age.is_some_and(|ma| age >= ma) {
            continue;
        }
        if e.is_promoted() {
            prot.push((age, e.cost as usize));
        } else {
            prob.push((age, e.cost as usize));
        }
    }
    for e in paragraphs.values() {
        if e.used == g || e.value.is_pinned() {
            continue;
        }
        let age = g.wrapping_sub(e.used);
        if max_age.is_some_and(|ma| age >= ma) {
            continue;
        }
        if e.is_promoted() {
            prot.push((age, e.cost as usize));
        } else {
            prob.push((age, e.cost as usize));
        }
    }
    let mut plan = SlruPlan::build(&mut prot, &mut prob, entry_budget);
    let mut evicted_shapes: Vec<u64> = Vec::new();
    layouts.retain_evicting(shapes, layout_ids, recycle, |_, e| {
        if e.used == g || e.value.is_pinned() {
            return true;
        }
        let age = g.wrapping_sub(e.used);
        if max_age.is_some_and(|ma| age >= ma) {
            return false;
        }
        let keep = plan.keep(e, age);
        if !keep && recycle && e.shape != 0 {
            evicted_shapes.push(e.shape);
        }
        keep
    });
    if recycle {
        layouts.record_ghost_shapes(&evicted_shapes);
    }
    paragraphs.retain_evicting(layouts, layout_ids, recycle, |_, e| {
        if e.used == g || e.value.is_pinned() {
            return true;
        }
        let age = g.wrapping_sub(e.used);
        if max_age.is_some_and(|ma| age >= ma) {
            return false;
        }
        plan.keep(e, age)
    });
    shrink_oversized_shared(layouts, paragraphs, budget);
}

/// Retains entries matching `keep_always(e)` (last-commit or mounted held `Rc` entries) plus the
/// remaining entries whose commit age `g.wrapping_sub(e.used)` is `< max_age`, up to `budget`
/// total stale bytes (including `cache.map_bytes()`) using 2-segment SLRU. Skips temporary
/// allocations when non-pinned entries already satisfy `(budget, max_age)`, keeping repeated
/// `trim_unused()` calls allocation-free.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) fn evict_stale_to<T: CacheValue>(
    cache: &mut Cache<T>,
    g: u32,
    budget: usize,
    max_age: u32,
    mut keep_always: impl FnMut(&Entry<T>) -> bool,
) {
    cache.prune_detached();
    shrink_oversized_map(cache, budget);
    let entry_budget = budget.saturating_sub(cache.map_bytes());
    let mut has_over_age = false;
    let mut stale_bytes: usize = 0;
    for e in cache.values() {
        if keep_always(e) {
            continue;
        }
        let age = g.wrapping_sub(e.used);
        if age >= max_age {
            has_over_age = true;
        } else {
            stale_bytes = stale_bytes.saturating_add(e.cost as usize);
        }
    }
    if !has_over_age && stale_bytes <= entry_budget {
        return;
    }
    if stale_bytes <= entry_budget {
        cache.retain(|_, e| keep_always(e) || g.wrapping_sub(e.used) < max_age);
        shrink_oversized_map(cache, budget);
        return;
    }
    let mut prot = Vec::new();
    let mut prob = Vec::new();
    for e in cache.values() {
        if keep_always(e) {
            continue;
        }
        let age = g.wrapping_sub(e.used);
        if age >= max_age {
            continue;
        }
        if e.is_promoted() {
            prot.push((age, e.cost as usize));
        } else {
            prob.push((age, e.cost as usize));
        }
    }
    let mut plan = SlruPlan::build(&mut prot, &mut prob, entry_budget);
    cache.retain(|_, e| {
        if keep_always(e) {
            return true;
        }
        let age = g.wrapping_sub(e.used);
        if age >= max_age {
            return false;
        }
        plan.keep(e, age)
    });
    shrink_oversized_map(cache, budget);
}

#[cfg(test)]
#[path = "cache_ghost_tests.rs"]
mod ghost_tests;

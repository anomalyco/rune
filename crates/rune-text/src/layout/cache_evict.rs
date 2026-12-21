#![forbid(unsafe_code)]
//! Shaped-layout cache stale SLRU eviction budgets and ghost ring.

use super::prob_ring::ProbRing;
use super::{Cache, CacheValue, Entry};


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

/// Maximum commit-generation age (commits elapsed without re-use) for unreferenced single-hit
/// probationary entries (`!is_promoted()`, `Rc::strong_count == 1`) in `layouts` + `paragraphs`.
/// Entries strictly older than `PROB_MAX_AGE_COMMITS` (`age >= 2`) age out immediately on
/// `end_commit()` / `trim_unused()` and recycle into `LayoutPool`, recording their `shape_key`
/// in `ShapeGhostRing` so cyclic tab revisits promote directly into the protected SLRU.
pub(crate) const PROB_MAX_AGE_COMMITS: u32 = 1;

/// Shared entry-byte cap for unreferenced single-hit probationary entries (`!is_promoted()`)
/// within the `PROB_MAX_AGE_COMMITS` window across `layouts` + `paragraphs` (applied against
/// probationary entry bytes rather than full-table `map_bytes()` so sparse tables never starve
/// probationary headroom). Native desktop caps probationary entries at `2 MiB` (preserving
/// post-close cold-trim and active-trim headroom while preventing one-shot dynamic list churn
/// from occupying the `16 MiB` protected SLRU); `wasm32`, `ios`, and `android` cap them at
/// `256 KiB`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const PROB_STALE_BYTES: usize = 2 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const PROB_STALE_BYTES: usize = 256 << 10;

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
    pub(super) fn sync_gauge(&mut self) {
        let ring_bytes = self.ring.capacity().saturating_mul(std::mem::size_of::<u64>());
        let set_bytes = super::hashbrown_map_bytes(self.set.capacity(), std::mem::size_of::<u64>());
        self.lease.set(
            std::mem::size_of::<Self>()
                .saturating_add(ring_bytes)
                .saturating_add(set_bytes),
        );
    }

    #[inline]
    pub(super) fn push_unsynced(&mut self, shape: u64) {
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
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn push(&mut self, shape: u64) {
        self.push_unsynced(shape);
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
    layouts: &mut Cache<std::rc::Rc<crate::BrokenParagraph>>,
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

impl<T: ?Sized> CachePinned for std::sync::Arc<T> {
    #[inline]
    fn is_pinned(&self) -> bool {
        std::sync::Arc::strong_count(self) > 1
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
/// bytes from `items` in `O(N)` worst-case time via 8-bit MSB radix narrowing (no sort or alloc).
fn compute_cutoff(items: &[(u32, usize)], budget: usize) -> (Cutoff, usize, Option<usize>) {
    if budget == 0 { return (Cutoff { age: 0, room: 0 }, 0, items.is_empty().then_some(0)); }
    let all_fit = |n| (Cutoff { age: u32::MAX, room: 0 }, n, Some(n));
    let Some(&(min0, cost0)) = items.first() else { return all_fit(0); };
    let (mut min_age, mut max_age, mut total) = (min0, min0, cost0);
    for &(age, cost) in &items[1..] {
        min_age = min_age.min(age); max_age = max_age.max(age);
        total = total.saturating_add(cost);
    }
    if total <= budget { return all_fit(total); }
    let (mut prefix, mut mask, mut younger, span) = (0u32, 0u32, 0usize, max_age - min_age);
    if span > 0 {
        let (mut shift, mut buckets) = (((31 - span.leading_zeros()) / 8) * 8, [0usize; 256]);
        loop {
            for &(age, cost) in items {
                let d = age - min_age;
                if (d & mask) == prefix {
                    let b = ((d >> shift) & 0xFF) as usize;
                    buckets[b] = buckets[b].saturating_add(cost);
                }
            }
            let end = if mask == 0 { (span >> shift) as usize } else { 255 };
            for (b, &bucket) in buckets[..=end].iter().enumerate() {
                let next = younger.saturating_add(bucket);
                if next > budget { prefix |= (b as u32) << shift; mask |= 0xFFu32 << shift; break; }
                younger = next;
            }
            if shift == 0 { break; }
            shift -= 8; buckets.fill(0);
        }
    }
    let cutoff = min_age + prefix;
    if cutoff == u32::MAX { return all_fit(total); }
    (Cutoff { age: cutoff, room: budget.saturating_sub(younger) }, younger, None)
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
        prot: &[(u32, usize)],
        prob: &mut Vec<(u32, usize)>,
        entry_budget: usize,
        prob_cap: Option<usize>,
    ) -> Self {
        let prot_cap = match prob_cap {
            Some(cap) => {
                let max_reserve = (entry_budget / SLRU_PROTECTED_DEN).min(cap);
                let (reserve_cutoff, _, all_fit) = compute_cutoff(prob, max_reserve);
                let admitted_prob = match all_fit {
                    Some(used) => used,
                    None => {
                        let mut sim = reserve_cutoff;
                        let mut used = 0usize;
                        for &(age, cost) in prob.iter() {
                            if sim.admit(age, cost) {
                                used = used.saturating_add(cost);
                            }
                        }
                        used
                    }
                };
                entry_budget.saturating_sub(admitted_prob)
            }
            None => entry_budget.saturating_mul(SLRU_PROTECTED_NUM) / SLRU_PROTECTED_DEN,
        };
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
                // exceeds `prot_used` in any HashMap order while giving unused protected headroom
                // to probationary (bounded by `prob_cap` when configured).
                prot_cutoff.room = used.saturating_sub(prot_younger);
                used
            }
        };
        let remaining = entry_budget.saturating_sub(prot_used);
        let prob_budget = match prob_cap {
            Some(cap) => remaining.min(cap),
            None => remaining,
        };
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

/// Reusable SLRU candidate buffers shared across `evict_shared_slru`, `evict_to`, and
/// `evict_stale_to`, accounted to `rune.text.caches` (`CACHES_GAUGE`) and shrunk to `0` on
/// `IdleRest` / `ColdTrim` (`64` on `ActiveSoft`).
#[derive(Default)]
pub(crate) struct SlruScratch {
    prot: Vec<(u32, usize)>,
    prob: Vec<(u32, usize)>,
    lease: super::CacheLease,
}

impl SlruScratch {
    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.prot.capacity().saturating_add(self.prob.capacity()).saturating_mul(std::mem::size_of::<(u32, usize)>())
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() { self.lease.set(self.heap_bytes()); }
    }

    #[inline]
    fn clear_and_sync(&mut self) {
        self.prot.clear();
        self.prob.clear();
        self.sync_gauge();
    }

    #[inline]
    pub(super) fn trim(&mut self, cap: usize) {
        self.prot.clear();
        self.prob.clear();
        if self.prot.capacity() > cap { self.prot.shrink_to(cap); }
        if self.prob.capacity() > cap { self.prob.shrink_to(cap); }
        self.sync_gauge();
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn gauge_bytes(&self) -> usize { self.lease.bytes() }

    #[cfg(test)]
    #[inline]
    pub(super) fn len(&self) -> usize { self.prot.len() + self.prob.len() }

    #[cfg(test)]
    #[inline]
    pub(super) fn max_cap(&self) -> usize { self.prot.capacity().max(self.prob.capacity()) }
}

struct ProbTracker {
    has: bool,
    oldest: u32,
    bytes: u64,
    ring: Option<Box<ProbRing>>,
    rebuild_ring: bool,
    ring_overflow: bool,
}

impl ProbTracker {
    #[inline]
    fn for_cache<T>(cache: &mut Cache<T>) -> Self {
        let rebuild_ring = cache.should_rebuild_prob_ring();
        let ring = if rebuild_ring { cache.take_parked_prob_ring() } else { None };
        Self { has: false, oldest: 0, bytes: 0, ring, rebuild_ring, ring_overflow: false }
    }

    #[inline]
    fn record<T>(&mut self, key: u64, e: &Entry<T>, g: u32) {
        if !e.is_promoted() {
            let age = g.wrapping_sub(e.used);
            if !self.has || age > g.wrapping_sub(self.oldest) {
                self.has = true;
                self.oldest = e.used;
            }
            self.bytes = self.bytes.saturating_add(e.cost as u64);
            if self.rebuild_ring && !self.ring_overflow {
                if age > PROB_MAX_AGE_COMMITS {
                    self.ring_overflow = true;
                } else if !self.ring.get_or_insert_with(ProbRing::new_boxed).push(key, e.used) {
                    self.ring_overflow = true;
                    self.ring = None;
                }
            }
        }
    }

    #[inline]
    fn sync<T>(self, cache: &mut Cache<T>) {
        cache.sync_prob_scan(self.has, self.oldest, self.bytes);
        if self.has && self.rebuild_ring {
            if !self.ring_overflow {
                cache.restore_prob_ring(self.ring);
            } else if let Some(ring) = self.ring {
                cache.park_prob_ring(ring);
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static STALE_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_stale_scans() -> usize {
    STALE_SCANS.with(|c| c.replace(0))
}

/// Drops what `cache` hasn't used in the current commit (`age >= 1`) once stale entries plus
/// hashbrown `map_bytes()` outgrow `budget` bytes, using 2-segment scan-resistant SLRU while
/// preserving entries pinned live by mounted nodes (`CachePinned::is_pinned`).
pub(super) fn evict_to<T: CachePinned + CacheValue>(cache: &mut Cache<T>, g: u32, budget: usize, scratch: &mut SlruScratch) {
    cache.prune_detached();
    if cache.heap_bytes() <= budget {
        return;
    }
    shrink_oversized_map(cache, budget);
    let entry_budget = budget.saturating_sub(cache.map_bytes());
    if cache.total_bytes().saturating_sub(cache.used_gen_bytes(g)) <= entry_budget as u64 {
        return;
    }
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
    scratch.prot.clear();
    scratch.prob.clear();
    for e in cache.values() {
        if e.used == g || e.value.is_pinned() { continue; }
        let item = (g.wrapping_sub(e.used), e.cost as usize);
        if e.is_promoted() { scratch.prot.push(item); } else { scratch.prob.push(item); }
    }
    let mut plan = SlruPlan::build(&scratch.prot, &mut scratch.prob, entry_budget, None);
    scratch.clear_and_sync();
    let mut pt = ProbTracker::for_cache(cache);
    let mut demoted = false;
    cache.retain(|&k, e| {
        let was_promoted = e.is_promoted();
        let keep = e.used == g || e.value.is_pinned() || plan.keep(e, g.wrapping_sub(e.used));
        if keep {
            if was_promoted && !e.is_promoted() {
                demoted = true;
            }
            pt.record(k, e, g);
        }
        keep
    });
    if demoted {
        cache.mark_prob_ring_overflow();
    }
    pt.sync(cache);
    shrink_oversized_map(cache, budget);
}

#[inline]
fn is_over_age<T>(e: &Entry<T>, age: u32, max_age: Option<u32>) -> bool {
    max_age.is_some_and(|ma| age >= ma) || (!e.is_promoted() && age > PROB_MAX_AGE_COMMITS)
}

struct StaleScan {
    has_over_age: bool,
    stale_bytes: usize,
    prob_stale_bytes: usize,
    prob: ProbTracker,
}

fn scan_stale<T: CachePinned>(cache: &mut Cache<T>, g: u32, max_age: Option<u32>) -> StaleScan {
    #[cfg(test)]
    if cache.len() > 0 {
        STALE_SCANS.with(|c| c.set(c.get() + 1));
    }
    let mut out = StaleScan {
        has_over_age: false,
        stale_bytes: 0,
        prob_stale_bytes: 0,
        prob: ProbTracker::for_cache(cache),
    };
    for (&k, e) in cache.iter() {
        let promoted = e.is_promoted();
        if !promoted {
            out.prob.record(k, e, g);
        }
        if e.used == g || e.value.is_pinned() {
            continue;
        }
        let age = g.wrapping_sub(e.used);
        if is_over_age(e, age, max_age) {
            out.has_over_age = true;
        } else {
            let cost = e.cost as usize;
            out.stale_bytes = out.stale_bytes.saturating_add(cost);
            if !promoted {
                out.prob_stale_bytes = out.prob_stale_bytes.saturating_add(cost);
            }
        }
    }
    out
}

fn collect_slru_items<T: CachePinned>(
    cache: &Cache<T>,
    g: u32,
    max_age: Option<u32>,
    prot: &mut Vec<(u32, usize)>,
    prob: &mut Vec<(u32, usize)>,
) {
    for e in cache.values() {
        if e.used == g || e.value.is_pinned() {
            continue;
        }
        let age = g.wrapping_sub(e.used);
        if is_over_age(e, age, max_age) {
            continue;
        }
        if e.is_promoted() {
            prot.push((age, e.cost as usize));
        } else {
            prob.push((age, e.cost as usize));
        }
    }
}

/// Jointly evicts unpinned stale entries across `layouts` and `paragraphs` under one shared
/// `budget` using 2-segment scan-resistant SLRU, capping unreferenced single-hit probationary
/// entries to `PROB_STALE_BYTES` and aging them out strictly past `PROB_MAX_AGE_COMMITS`,
/// recycling evicted single-owner `BrokenParagraph` buffers (including inner `ParagraphLayout`
/// layouts) into `layouts`'s `LayoutPool` when `recycle` is true and updating `shapes` in
/// `O(evicted)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn evict_shared_slru(
    layouts: &mut Cache<std::rc::Rc<crate::BrokenParagraph>>,
    paragraphs: &mut Cache<std::rc::Rc<crate::ParagraphLayout>>,
    shapes: &mut super::ShapeIndex,
    g: u32,
    budget: usize,
    max_age: Option<u32>,
    recycle: bool,
    scratch: &mut SlruScratch,
) {
    layouts.prune_detached();
    paragraphs.prune_detached();
    if !recycle {
        layouts.clear_ghost();
        paragraphs.clear_ghost();
    }
    if max_age.is_none()
        && !layouts.has_probationary()
        && !paragraphs.has_probationary()
        && layouts.heap_bytes().saturating_add(paragraphs.heap_bytes()) <= budget
    {
        return;
    }
    shrink_oversized_shared(layouts, paragraphs, budget);
    let map_bytes = layouts.map_bytes().saturating_add(paragraphs.map_bytes());
    let entry_budget = budget.saturating_sub(map_bytes);
    let prob_cap = PROB_STALE_BYTES.min(entry_budget);
    // O(1) fast-out when no entry in either cache can possibly be over-age or exceed the stale or
    // probationary budgets (`used_gen_bytes(g)` is a sound lower bound on current-commit bytes;
    // `oldest_prob_gen` and `prob_bytes` are conservative upper bounds on probationary age/bytes).
    if max_age.is_none() {
        let total_entries = layouts.total_bytes().saturating_add(paragraphs.total_bytes());
        let cur_entries = layouts
            .used_gen_bytes(g)
            .saturating_add(paragraphs.used_gen_bytes(g));
        let max_stale = total_entries.saturating_sub(cur_entries);
        let l_prob_ok = !layouts.has_probationary()
            || g.wrapping_sub(layouts.oldest_prob_gen()) <= PROB_MAX_AGE_COMMITS;
        let p_prob_ok = !paragraphs.has_probationary()
            || g.wrapping_sub(paragraphs.oldest_prob_gen()) <= PROB_MAX_AGE_COMMITS;
        let max_prob_stale = layouts
            .prob_bytes()
            .saturating_add(paragraphs.prob_bytes())
            .min(max_stale);
        if max_stale <= entry_budget as u64 && max_prob_stale <= prob_cap as u64 {
            if l_prob_ok && p_prob_ok {
                return;
            }
            if (l_prob_ok || !layouts.prob_ring_overflow())
                && (p_prob_ok || !paragraphs.prob_ring_overflow())
            {
                let mut evicted = false;
                if !l_prob_ok {
                    evicted |= layouts.evict_expired_prob_with_ghost(shapes, g, recycle, recycle);
                }
                if !p_prob_ok {
                    evicted |=
                        paragraphs.evict_expired_prob_with_ghost(layouts, g, recycle, recycle);
                }
                if evicted {
                    shrink_oversized_shared(layouts, paragraphs, budget);
                }
                let stale_after = layouts
                    .total_bytes()
                    .saturating_add(paragraphs.total_bytes())
                    .saturating_sub(
                        layouts
                            .used_gen_bytes(g)
                            .saturating_add(paragraphs.used_gen_bytes(g)),
                    );
                let prob_after = layouts
                    .prob_bytes()
                    .saturating_add(paragraphs.prob_bytes())
                    .min(stale_after);
                if stale_after <= entry_budget as u64 && prob_after <= prob_cap as u64 {
                    return;
                }
            }
        }
    }
    let l_scan = scan_stale(layouts, g, max_age);
    let p_scan = scan_stale(paragraphs, g, max_age);
    l_scan.prob.sync(layouts);
    p_scan.prob.sync(paragraphs);
    let has_over_age = l_scan.has_over_age || p_scan.has_over_age;
    let stale_bytes = l_scan.stale_bytes.saturating_add(p_scan.stale_bytes);
    let prob_stale_bytes = l_scan
        .prob_stale_bytes
        .saturating_add(p_scan.prob_stale_bytes);
    if !has_over_age && stale_bytes <= entry_budget && prob_stale_bytes <= prob_cap {
        return;
    }
    let mut plan = if stale_bytes <= entry_budget && prob_stale_bytes <= prob_cap {
        None
    } else {
        scratch.prot.clear();
        scratch.prob.clear();
        collect_slru_items(layouts, g, max_age, &mut scratch.prot, &mut scratch.prob);
        collect_slru_items(paragraphs, g, max_age, &mut scratch.prot, &mut scratch.prob);
        let plan = SlruPlan::build(&scratch.prot, &mut scratch.prob, entry_budget, Some(prob_cap));
        scratch.clear_and_sync();
        Some(plan)
    };
    let mut l_demoted = false;
    layouts.retain_evicting_with_ghost(shapes, recycle, recycle, |_, e| {
        let was_promoted = e.is_promoted();
        let keep = if e.used == g || e.value.is_pinned() {
            true
        } else {
            let age = g.wrapping_sub(e.used);
            !is_over_age(e, age, max_age) && plan.as_mut().is_none_or(|p| p.keep(e, age))
        };
        if keep && was_promoted && !e.is_promoted() {
            l_demoted = true;
        }
        keep
    });
    if l_demoted {
        layouts.mark_prob_ring_overflow();
    }
    // Record probationary totals after `retain_evicting_with_ghost` so Stage-1 ownership
    // transfers credited to surviving siblings are not overwritten with pre-transfer costs.
    let mut l_prob = ProbTracker::for_cache(layouts);
    for (&k, e) in layouts.iter() {
        l_prob.record(k, e, g);
    }
    l_prob.sync(layouts);
    let mut p_prob = ProbTracker::for_cache(paragraphs);
    let mut p_demoted = false;
    paragraphs.retain_evicting_with_ghost(layouts, recycle, recycle, |&k, e| {
        let was_promoted = e.is_promoted();
        let keep = if e.used == g || e.value.is_pinned() {
            true
        } else {
            let age = g.wrapping_sub(e.used);
            !is_over_age(e, age, max_age) && plan.as_mut().is_none_or(|p| p.keep(e, age))
        };
        if keep {
            if was_promoted && !e.is_promoted() {
                p_demoted = true;
            }
            p_prob.record(k, e, g);
        }
        keep
    });
    if p_demoted {
        paragraphs.mark_prob_ring_overflow();
    }
    p_prob.sync(paragraphs);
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
    scratch: &mut SlruScratch,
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
    let mut plan = if stale_bytes <= entry_budget {
        None
    } else {
        scratch.prot.clear();
        scratch.prob.clear();
        for e in cache.values() {
            if keep_always(e) { continue; }
            let age = g.wrapping_sub(e.used);
            if age >= max_age { continue; }
            if e.is_promoted() { scratch.prot.push((age, e.cost as usize)); } else { scratch.prob.push((age, e.cost as usize)); }
        }
        let plan = SlruPlan::build(&scratch.prot, &mut scratch.prob, entry_budget, None);
        scratch.clear_and_sync();
        Some(plan)
    };
    let mut pt = ProbTracker::for_cache(cache);
    let mut demoted = false;
    cache.retain(|&k, e| {
        let was_promoted = e.is_promoted();
        let keep = if keep_always(e) {
            true
        } else {
            let age = g.wrapping_sub(e.used);
            age < max_age && plan.as_mut().is_none_or(|p| p.keep(e, age))
        };
        if keep {
            if was_promoted && !e.is_promoted() {
                demoted = true;
            }
            pt.record(k, e, g);
        }
        keep
    });
    if demoted {
        cache.mark_prob_ring_overflow();
    }
    pt.sync(cache);
    shrink_oversized_map(cache, budget);
}

impl Cache<std::rc::Rc<crate::ParagraphLayout>> {
    /// Whether `e` exceeds the stale SLRU budget for its segment (`PROB_STALE_BYTES` while
    /// probationary, `STALE_BYTES` once promoted) after subtracting `self.map_bytes()`.
    #[inline]
    pub(crate) fn exceeds_rebreak_cache_budget(
        &self,
        e: &Entry<std::rc::Rc<crate::ParagraphLayout>>,
    ) -> bool {
        let entry_budget = STALE_BYTES.saturating_sub(self.map_bytes());
        let cap = if e.is_promoted() { entry_budget } else { PROB_STALE_BYTES.min(entry_budget) };
        (e.cost as usize) > cap
    }
}

#[cfg(test)]
#[path = "cache_ghost_tests.rs"]
mod ghost_tests;
#[cfg(test)]
#[path = "cache_evict_tests.rs"]
mod evict_tests;

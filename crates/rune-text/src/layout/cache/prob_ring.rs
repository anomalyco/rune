//! 4-bucket generation ring tracking probationary (`!is_promoted()`) layout cache keys so
//! `evict_shared_slru` ages out expired single-hit entries in `O(|expired_prob|)` and
//! `touch_kept_layouts` / `end_commit` keep deferral active without scanning promoted entries.

#![forbid(unsafe_code)]

use std::collections::hash_map::Entry as MapEntry;
use std::rc::Rc;

use super::evict::{CachePinned, PROB_MAX_AGE_COMMITS};
use super::fast::KeyMap;
use super::{Cache, CacheLease, Entry, ShapeIndex};
use crate::{BrokenParagraph, ParagraphLayout};

/// Number of generation slots in [`ProbRing`] (power of two, strictly exceeding
/// `PROB_MAX_AGE_COMMITS + 1` so age-0, age-1, and incoming generations never collide).
pub(super) const PROB_RING_BUCKETS: usize =
    ((PROB_MAX_AGE_COMMITS as usize) + 2).next_power_of_two();
const PROB_RING_MASK: usize = PROB_RING_BUCKETS - 1;
const _: () = assert!(
    PROB_RING_BUCKETS == 4
        && PROB_RING_BUCKETS.is_power_of_two()
        && PROB_RING_BUCKETS >= (PROB_MAX_AGE_COMMITS as usize) + 2
);

/// Per-commit bucket cap; inserting a 4,097th probationary key into one bucket trips
/// [`ProbRingState::Overflow`] so memory stays bounded and eviction falls back to a full scan.
pub(super) const PROB_RING_BUCKET_CAP: usize = 4_096;

/// Steady-state capacity retained per drained bucket (`4 KiB` each, `16 KiB` max) so single-hit
/// typing/streaming and live-resize bursts avoid reallocating while post-spike buffers shrink promptly.
const PROB_RING_RETAIN_CAP: usize = 512;

/// Lifecycle state of [`Cache::prob_ring`] (1 byte, packed into existing `Cache` padding).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ProbRingState {
    /// Every live probationary (`!is_promoted()`) entry in `map` is listed in `prob_ring` under
    /// its exact `used` generation (or `map` has zero probationary entries when `prob_ring` is
    /// `None`). Promoted, overwritten, or removed keys stay lazily until their bucket drains.
    #[default]
    Active,
    /// Fail-closed latch: a bucket exceeded [`PROB_RING_BUCKET_CAP`], two distinct live
    /// generations collided on the same slot, a pinned probationary entry survived past
    /// `PROB_MAX_AGE_COMMITS`, a promoted entry was demoted, or `drop_prob_ring` freed the ring
    /// while probationary entries remained. A pinned survivor may retain the cleared `Box<ProbRing>`
    /// parked in `prob_ring` for reuse on the next `ProbTracker` rebuild (still freed by
    /// `drop_prob_ring`, `reset_prob_ring`, and `mark_prob_ring_overflow`). Cleared by a full scan
    /// once no expired entry remains.
    Overflow,
    /// Permanently disabled for caches that never run SLRU age expiry (`GridLayoutCache`,
    /// `CulledShapeCache`), avoiding throwaway allocations on monotonic per-insert clocks.
    Disabled,
}

/// Generation-bucketed key index of probationary entries, leased on `rune.text.caches`
/// (`CACHES_GAUGE`) and boxed lazily inside [`Cache`] (`8 B` inline on 64-bit, `0 B` heap empty).
pub(super) struct ProbRing {
    buckets: [(u32, Vec<u64>); PROB_RING_BUCKETS],
    lease: CacheLease,
}

impl ProbRing {
    #[inline]
    pub(super) fn new_boxed() -> Box<Self> {
        let mut ring = Box::new(Self {
            buckets: std::array::from_fn(|_| (0, Vec::new())),
            lease: CacheLease::default(),
        });
        ring.sync_gauge();
        ring
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        let vec_bytes: usize = self
            .buckets
            .iter()
            .map(|(_, keys)| keys.capacity().saturating_mul(std::mem::size_of::<u64>()))
            .sum();
        std::mem::size_of::<Self>().saturating_add(vec_bytes)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.heap_bytes());
        }
    }

    #[inline]
    fn clear_for_reuse(&mut self) {
        for (bucket_gen, keys) in &mut self.buckets {
            *bucket_gen = 0;
            keys.clear();
            if keys.capacity() > PROB_RING_RETAIN_CAP {
                keys.shrink_to(PROB_RING_RETAIN_CAP);
            }
        }
        self.sync_gauge();
    }

    #[inline]
    fn has_expired(&self, g: u32) -> bool {
        self.buckets.iter().any(|(bucket_gen, keys)| {
            !keys.is_empty() && g.wrapping_sub(*bucket_gen) > PROB_MAX_AGE_COMMITS
        })
    }

    /// Records `key` under commit generation `used`. Returns `false` if the bucket already holds
    /// a different non-empty generation or already reached [`PROB_RING_BUCKET_CAP`].
    #[inline]
    pub(super) fn push(&mut self, key: u64, used: u32) -> bool {
        let (bucket_gen, keys) = &mut self.buckets[(used as usize) & PROB_RING_MASK];
        if keys.is_empty() {
            *bucket_gen = used;
        } else if *bucket_gen != used {
            return false;
        }
        if keys.len() >= PROB_RING_BUCKET_CAP {
            return false;
        }
        let prev_cap = keys.capacity();
        keys.push(key);
        if keys.capacity() != prev_cap {
            self.sync_gauge();
        }
        true
    }
}

#[derive(Default)]
struct DrainOutcome {
    pinned_survived: bool,
    oldest_pinned: u32,
    shrunk: bool,
}

fn drain_expired_buckets<T: CachePinned>(
    ring: &mut ProbRing,
    map: &mut KeyMap<Entry<T>>,
    g: u32,
    on_evict: &mut dyn FnMut(u64, Entry<T>),
) -> DrainOutcome {
    let mut out = DrainOutcome::default();
    for (bucket_gen, keys) in &mut ring.buckets {
        if keys.is_empty() {
            continue;
        }
        let expected_gen = *bucket_gen;
        let age = g.wrapping_sub(expected_gen);
        if age <= PROB_MAX_AGE_COMMITS {
            continue;
        }
        for key in keys.drain(..) {
            if let MapEntry::Occupied(occ) = map.entry(key) {
                let e = occ.get();
                if !e.is_promoted() && e.used == expected_gen && e.used != g {
                    if e.value.is_pinned() {
                        if !out.pinned_survived || age > g.wrapping_sub(out.oldest_pinned) {
                            out.pinned_survived = true;
                            out.oldest_pinned = expected_gen;
                        }
                    } else {
                        on_evict(key, occ.remove());
                    }
                }
            }
        }
        if keys.capacity() > PROB_RING_RETAIN_CAP {
            keys.shrink_to(PROB_RING_RETAIN_CAP);
            out.shrunk = true;
        }
    }
    out
}

impl<T> Cache<T> {
    #[inline]
    pub(super) fn disable_prob_ring(&mut self) {
        self.prob_ring = None;
        self.prob_ring_state = ProbRingState::Disabled;
    }

    #[inline]
    pub(super) fn prob_ring_overflow(&self) -> bool {
        self.prob_ring_state != ProbRingState::Active
    }

    #[inline]
    pub(super) fn should_rebuild_prob_ring(&self) -> bool {
        self.prob_ring_state == ProbRingState::Overflow
    }

    #[inline]
    pub(super) fn mark_prob_ring_overflow(&mut self) {
        self.prob_ring = None;
        if self.prob_ring_state == ProbRingState::Active {
            self.prob_ring_state = ProbRingState::Overflow;
        }
    }

    /// Parks a cleared `ProbRing` while latching [`ProbRingState::Overflow`] so the next
    /// `ProbTracker` rebuild reuses its allocation instead of calling [`ProbRing::new_boxed`].
    #[inline]
    pub(super) fn park_prob_ring(&mut self, mut ring: Box<ProbRing>) {
        if self.prob_ring_state == ProbRingState::Disabled {
            return;
        }
        ring.clear_for_reuse();
        self.prob_ring_state = ProbRingState::Overflow;
        self.prob_ring = Some(ring);
    }

    /// Takes a previously parked, cleared `ProbRing` while in [`ProbRingState::Overflow`].
    #[inline]
    pub(super) fn take_parked_prob_ring(&mut self) -> Option<Box<ProbRing>> {
        if self.prob_ring_state == ProbRingState::Overflow {
            let ring = self.prob_ring.take()?;
            debug_assert!(ring.buckets.iter().all(|(_, keys)| keys.is_empty()));
            Some(ring)
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn reset_prob_ring(&mut self) {
        self.prob_ring = None;
        if self.prob_ring_state == ProbRingState::Overflow {
            self.prob_ring_state = ProbRingState::Active;
        }
    }

    /// Releases `ProbRing` heap storage while staying fail-closed: if a probationary entry may
    /// still reside in `self.map`, latches [`ProbRingState::Overflow`] so the next expiry check
    /// runs a full scan instead of missing the surviving entry.
    #[inline]
    pub(super) fn drop_prob_ring(&mut self) {
        self.prob_ring = None;
        if self.has_probationary && self.prob_ring_state == ProbRingState::Active {
            self.prob_ring_state = ProbRingState::Overflow;
        }
    }

    #[inline]
    pub(super) fn restore_prob_ring(&mut self, ring: Option<Box<ProbRing>>) {
        if self.prob_ring_state == ProbRingState::Disabled {
            return;
        }
        self.prob_ring = ring;
        self.prob_ring_state = ProbRingState::Active;
    }

    #[inline]
    pub(super) fn clear_prob_if_empty(&mut self) {
        if self.map.is_empty() {
            self.has_probationary = false;
            self.oldest_prob_gen = 0;
            self.prob_bytes = 0;
            self.reset_prob_ring();
        }
    }

    #[inline]
    pub(super) fn push_prob_ring(&mut self, key: u64, used: u32) {
        if self.prob_ring_state != ProbRingState::Active {
            return;
        }
        if !self
            .prob_ring
            .get_or_insert_with(ProbRing::new_boxed)
            .push(key, used)
        {
            self.mark_prob_ring_overflow();
        }
    }

    fn finish_prob_ring_recompute(&mut self, mut ring: Box<ProbRing>, g: u32, out: DrainOutcome) {
        if self.map.is_empty() {
            debug_assert!(!out.pinned_survived);
            self.has_probationary = false;
            self.oldest_prob_gen = 0;
            self.prob_bytes = 0;
            return;
        }
        if out.pinned_survived {
            let mut oldest = out.oldest_pinned;
            for (bucket_gen, keys) in &ring.buckets {
                if !keys.is_empty() && g.wrapping_sub(*bucket_gen) > g.wrapping_sub(oldest) {
                    oldest = *bucket_gen;
                }
            }
            self.has_probationary = true;
            self.oldest_prob_gen = oldest;
            self.park_prob_ring(ring);
            return;
        }
        let mut has_prob = false;
        let mut oldest = 0u32;
        for (bucket_gen, keys) in &ring.buckets {
            if !keys.is_empty()
                && (!has_prob || g.wrapping_sub(*bucket_gen) > g.wrapping_sub(oldest))
            {
                has_prob = true;
                oldest = *bucket_gen;
            }
        }
        self.has_probationary = has_prob;
        self.oldest_prob_gen = oldest;
        if !has_prob {
            self.prob_bytes = 0;
        }
        if out.shrunk {
            ring.sync_gauge();
        }
        if self.prob_ring_state == ProbRingState::Active {
            self.prob_ring = Some(ring);
        }
    }

    #[cfg(debug_assertions)]
    fn prob_ring_contains(&self, key: u64, used: u32) -> bool {
        self.prob_ring.as_deref().is_some_and(|ring| {
            let (bucket_gen, keys) = &ring.buckets[(used as usize) & PROB_RING_MASK];
            *bucket_gen == used && keys.contains(&key)
        })
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn prob_ring_bytes(&self) -> usize {
        self.prob_ring.as_deref().map_or(0, ProbRing::heap_bytes)
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn prob_ring_gauge_bytes(&self) -> usize {
        self.prob_ring.as_deref().map_or(0, |r| r.lease.bytes())
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn prob_ring_is_allocated(&self) -> bool {
        self.prob_ring.is_some()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn prob_ring_ptr(&self) -> usize {
        self.prob_ring.as_deref().map_or(0, |r| std::ptr::from_ref(r).addr())
    }
}

impl<T> Cache<T> {
    /// Promotes pinned probationary entries tracked by `prob_ring` whose `used` generation is
    /// strictly older than `g`, matching `touch_where` for `CachePinned::is_pinned` entries in
    /// `O(|prob_ring|)` so deferred `touch_kept_layouts` can stay active.
    pub(super) fn touch_pinned_prob(&mut self, g: u32)
    where
        T: CachePinned,
    {
        debug_assert_eq!(self.prob_ring_state, ProbRingState::Active);
        if self.map.is_empty() {
            self.clear_prob_if_empty();
            return;
        }
        let Some(ring) = self.prob_ring.as_mut() else {
            self.has_probationary = false;
            self.oldest_prob_gen = 0;
            self.prob_bytes = 0;
            return;
        };
        let target_gen = if self.used_gen.wrapping_sub(g) < (1u32 << 31) {
            self.used_gen
        } else {
            g
        };
        let mut has_prob = false;
        let mut oldest_prob = 0u32;
        let mut shrunk = false;
        for (bucket_gen, keys) in &mut ring.buckets {
            if keys.is_empty() {
                continue;
            }
            let expected_gen = *bucket_gen;
            let advance = g.wrapping_sub(expected_gen);
            let mut bucket_has_live = false;
            if advance == 0 || advance >= (1u32 << 31) {
                bucket_has_live = true;
            } else {
                for &key in &*keys {
                    let Some(entry) = self.map.get_mut(&key) else {
                        continue;
                    };
                    if entry.is_promoted() || entry.used != expected_gen {
                        continue;
                    }
                    if entry.value.is_pinned() {
                        let cost = entry.cost;
                        entry.touch(g);
                        if self.used_gen == g {
                            self.used_gen_bytes = self.used_gen_bytes.saturating_add(cost as u64);
                        } else if g.wrapping_sub(self.used_gen) < (1u32 << 31) {
                            self.used_gen = g;
                            self.used_gen_bytes = cost as u64;
                        }
                        self.prob_bytes = self.prob_bytes.saturating_sub(cost as u64);
                    } else {
                        bucket_has_live = true;
                    }
                }
                if !bucket_has_live {
                    keys.clear();
                    if keys.capacity() > PROB_RING_RETAIN_CAP {
                        keys.shrink_to(PROB_RING_RETAIN_CAP);
                        shrunk = true;
                    }
                }
            }
            if bucket_has_live
                && (!has_prob
                    || target_gen.wrapping_sub(expected_gen) > target_gen.wrapping_sub(oldest_prob))
            {
                has_prob = true;
                oldest_prob = expected_gen;
            }
        }
        if shrunk {
            ring.sync_gauge();
        }
        self.has_probationary = has_prob;
        self.oldest_prob_gen = oldest_prob;
        if !has_prob {
            self.prob_bytes = 0;
        }
    }
}

impl Cache<Rc<BrokenParagraph>> {
    /// Evicts every unpinned, unpromoted probationary layout tracked by `prob_ring` whose commit
    /// age exceeds `PROB_MAX_AGE_COMMITS`, reusing [`Self::evict_with_ghost_inner`] for exact
    /// parity with `retain_evicting_with_ghost`. Returns `true` when at least one entry was removed.
    pub(super) fn evict_expired_prob_with_ghost(
        &mut self,
        shapes: &mut ShapeIndex,
        g: u32,
        recycle: bool,
        record_ghost: bool,
    ) -> bool {
        debug_assert_eq!(self.prob_ring_state, ProbRingState::Active);
        let Some(mut ring) = self.prob_ring.take() else {
            self.has_probationary = false;
            self.oldest_prob_gen = 0;
            self.prob_bytes = 0;
            #[cfg(debug_assertions)]
            debug_assert_prob_invariants(self, g);
            return false;
        };
        if !ring.has_expired(g) {
            self.finish_prob_ring_recompute(ring, g, DrainOutcome::default());
            #[cfg(debug_assertions)]
            debug_assert_prob_invariants(self, g);
            return false;
        }
        let mut outcome = DrainOutcome::default();
        let evicted = self.evict_with_ghost_inner(shapes, recycle, record_ghost, |map, on_evict| {
            outcome = drain_expired_buckets(&mut ring, map, g, on_evict);
        });
        self.finish_prob_ring_recompute(ring, g, outcome);
        #[cfg(debug_assertions)]
        debug_assert_prob_invariants(self, g);
        evicted
    }
}

impl Cache<Rc<ParagraphLayout>> {
    /// Evicts every unpinned, unpromoted probationary paragraph layout tracked by `prob_ring`
    /// whose commit age exceeds `PROB_MAX_AGE_COMMITS`, reusing [`Self::evict_with_ghost_inner`].
    /// Returns `true` when at least one entry was removed.
    pub(super) fn evict_expired_prob_with_ghost(
        &mut self,
        layouts: &mut Cache<Rc<BrokenParagraph>>,
        g: u32,
        recycle: bool,
        record_ghost: bool,
    ) -> bool {
        debug_assert_eq!(self.prob_ring_state, ProbRingState::Active);
        let Some(mut ring) = self.prob_ring.take() else {
            self.has_probationary = false;
            self.oldest_prob_gen = 0;
            self.prob_bytes = 0;
            #[cfg(debug_assertions)]
            debug_assert_prob_invariants(self, g);
            return false;
        };
        if !ring.has_expired(g) {
            self.finish_prob_ring_recompute(ring, g, DrainOutcome::default());
            #[cfg(debug_assertions)]
            debug_assert_prob_invariants(self, g);
            return false;
        }
        let mut outcome = DrainOutcome::default();
        let evicted =
            self.evict_with_ghost_inner(layouts, recycle, record_ghost, |map, on_evict| {
                outcome = drain_expired_buckets(&mut ring, map, g, on_evict);
            });
        self.finish_prob_ring_recompute(ring, g, outcome);
        #[cfg(debug_assertions)]
        debug_assert_prob_invariants(self, g);
        evicted
    }
}

#[cfg(debug_assertions)]
fn debug_assert_prob_invariants<T: CachePinned>(cache: &Cache<T>, g: u32) {
    if cache.len() > 512 {
        return;
    }
    let mut actual_has = false;
    let mut actual_prob_bytes = 0u64;
    let mut actual_oldest = 0u32;
    for (&key, e) in cache.iter() {
        if !e.is_promoted() {
            actual_prob_bytes = actual_prob_bytes.saturating_add(u64::from(e.cost));
            if !actual_has || g.wrapping_sub(e.used) > g.wrapping_sub(actual_oldest) {
                actual_has = true;
                actual_oldest = e.used;
            }
            debug_assert!(
                e.used == g
                    || e.value.is_pinned()
                    || g.wrapping_sub(e.used) <= PROB_MAX_AGE_COMMITS,
                "ProbRing missed expired unpinned probationary entry key={key:#x} used={} g={g}",
                e.used,
            );
            if !cache.prob_ring_overflow() {
                debug_assert!(
                    cache.prob_ring_contains(key, e.used),
                    "active ProbRing missing live probationary entry key={key:#x} used={}",
                    e.used,
                );
            }
        }
    }
    if actual_has {
        debug_assert!(
            cache.has_probationary(),
            "has_probationary false with live probationary entry at g={g}",
        );
        debug_assert!(
            g.wrapping_sub(cache.oldest_prob_gen()) >= g.wrapping_sub(actual_oldest),
            "oldest_prob_gen ({}) newer than actual oldest ({actual_oldest}) at g={g}",
            cache.oldest_prob_gen(),
        );
    }
    debug_assert!(
        cache.prob_bytes() >= actual_prob_bytes,
        "prob_bytes ({}) undercounted actual ({actual_prob_bytes}) at g={g}",
        cache.prob_bytes(),
    );
    if !cache.has_probationary() {
        debug_assert_eq!(cache.prob_bytes(), 0);
    }
}

#[cfg(test)]
#[path = "prob_ring_tests.rs"]
mod tests;

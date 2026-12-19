//! Physical-heap eviction, batched dead-ID compaction, hysteresis slack shrinking, and idle rest
//! reclamation for [`Tape`](super::Tape).

use super::name::{
    TapeName, retain_by_mask, shrink_deque_hysteresis, shrink_deque_slack, shrink_vec_hysteresis,
    shrink_vec_slack,
};
use super::ring::Mark;
use super::{COMPACT_AT, Tape};

/// Dead element slots past which active 30 s [`Tape::trim_unused`] runs compaction.
#[cfg(any(test, not(target_arch = "wasm32")))]
const TRIM_COMPACT_DEAD_SLOTS: usize = 512;
/// Minimum interned table size for the 25% dead-slot ratio trigger in [`Tape::trim_unused`].
#[cfg(any(test, not(target_arch = "wasm32")))]
const TRIM_COMPACT_MIN_NAMES: usize = 1024;

#[inline]
fn next_compact_at(live: usize) -> usize {
    live.saturating_add(live / 2).max(COMPACT_AT)
}

impl Tape {
    #[doc(hidden)] pub fn maybe_compact_after_frame(&mut self) {
        let total = self.names.len();
        if total >= self.compact_at {
            let min_dead = Self::budget_min_dead(total);
            let scan_key = (total, self.evicted_nonempty_frames, min_dead);
            if self.dead_slots_upper_bound() >= min_dead
                && scan_key != self.last_budget_scan
                && !self.compact_with_min_dead(min_dead)
                && self.open.is_none()
            {
                self.last_budget_scan = scan_key;
            }
            self.compact_at = next_compact_at(self.names.len());
            self.shrink_slack();
        }
    }

    fn shrink_slack(&mut self) {
        let ids_len = self.ids.len();
        let ids_trigger = ids_len.saturating_add(ids_len / 2).max(32);
        if self.ids.capacity() > ids_trigger {
            let ids_target = ids_len.saturating_add(ids_len / 4).max(32);
            self.ids.shrink_to(ids_target);
        }
        self.ring.shrink_chunk_table();
        self.clock.shrink_slack();
        shrink_deque_slack(&mut self.frames, 64);
        let active_floor = self.present.len().max(32);
        shrink_vec_slack(&mut self.present, 32);
        shrink_vec_slack(&mut self.next_present, active_floor);
        shrink_vec_slack(&mut self.element_keys, 32);
        shrink_vec_slack(&mut self.names, 32);
        shrink_vec_slack(&mut self.static_names, 32);
        shrink_vec_slack(&mut self.last, 32);
        shrink_vec_slack(&mut self.seen, 32);
        shrink_vec_slack(&mut self.base, 32);
    }

    /// O(1) upper bound on dead element slots (`names.len() - max(live_base_count, present.len())`).
    ///
    /// May over-count when `base` and `present` hold disjoint live elements or when recently
    /// disappeared elements are still referenced in `ring`; callers verify the exact dead count
    /// inside `compact_with_min_dead` before rewriting the ring.
    #[inline]
    #[doc(hidden)] pub fn dead_slots_upper_bound(&self) -> usize {
        let live_floor = self.live_base_count.max(self.present.len());
        self.names.len().saturating_sub(live_floor)
    }

    /// Active soft trim (30 s cadence): compacts forgotten dead element IDs once actual dead slots
    /// reach the threshold (`>= 512`, or `names.len() >= 1024 && dead_slots * 4 >= names.len()`),
    /// tightens slack capacities on all tables, and syncs `REWIND_GAUGE`.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn trim_unused(&mut self) {
        if self.rec.is_paused() || self.open.is_some() {
            return;
        }
        let total = self.names.len();
        let ratio_min = if total >= TRIM_COMPACT_MIN_NAMES {
            total.div_ceil(4)
        } else {
            usize::MAX
        };
        let min_dead = TRIM_COMPACT_DEAD_SLOTS.min(ratio_min);
        if self.dead_slots_upper_bound() >= min_dead
            && (total, self.evicted_nonempty_frames) != self.last_trim_scan
        {
            if self.compact_with_min_dead(min_dead) {
                self.compact_at = next_compact_at(self.names.len());
                self.last_trim_scan = (0, 0);
            } else {
                self.last_trim_scan = (total, self.evicted_nonempty_frames);
            }
        }
        self.shrink_slack();
        self.sync_gauge();
    }

    /// Batched minimum-dead threshold under active budget pressure (`256` below `1024` interned
    /// slots, `25%` of `total` at or above `1024`), avoiding full ring rewrites when only a tiny
    /// fraction of slots is dead.
    #[inline]
    fn budget_min_dead(total: usize) -> usize {
        if total < 1024 {
            256
        } else {
            (total / 4).max(256)
        }
    }

    /// Budget-pressure slack shrink using `2x` hysteresis while preserving reusable scratch
    /// capacity (`next_present >= present.len()`, `frames >= 16`).
    fn shrink_for_budget(&mut self) {
        let ids_base = self.ids.len().max(32);
        if self.ids.capacity() > ids_base.saturating_mul(2) {
            self.ids
                .shrink_to(ids_base.saturating_add(ids_base / 4).max(32));
        }
        self.ring.shrink_chunk_table_hysteresis();
        self.clock.shrink_hysteresis();
        shrink_deque_hysteresis(&mut self.frames, 16);
        let active_floor = self.present.len().max(32);
        shrink_vec_hysteresis(&mut self.present, 32);
        shrink_vec_hysteresis(&mut self.next_present, active_floor);
        shrink_vec_hysteresis(&mut self.element_keys, 32);
        shrink_vec_hysteresis(&mut self.names, 32);
        shrink_vec_hysteresis(&mut self.static_names, 32);
        shrink_vec_hysteresis(&mut self.last, 32);
        shrink_vec_hysteresis(&mut self.seen, 32);
        shrink_vec_hysteresis(&mut self.base, 32);
    }

    #[inline]
    fn ring_dominates_budget(&self) -> bool {
        self.ring.heap_bytes() > self.max_bytes / 2 && self.frames.len() > 16
    }

    fn reclaim_for_budget(&mut self) {
        self.shrink_for_budget();
        if self.heap_bytes() <= self.max_bytes {
            return;
        }
        let total = self.names.len();
        let min_dead = Self::budget_min_dead(total);
        let scan_key = (total, self.evicted_nonempty_frames, min_dead);
        if self.dead_slots_upper_bound() >= min_dead && scan_key != self.last_budget_scan {
            if self.compact_with_min_dead(min_dead) {
                self.compact_at = next_compact_at(self.names.len());
                self.shrink_for_budget();
            } else if self.open.is_none() {
                self.last_budget_scan = scan_key;
            }
        }
    }

    /// A window at rest: forgets the elements nothing kept refers to now and gives back the space
    /// the ring and element tables grew to.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn rest(&mut self) {
        if self.rec.is_paused() || self.open.is_some() {
            return;
        }
        self.compact_with_min_dead(1);
        self.compact_at = next_compact_at(self.names.len());
        self.last_trim_scan = (0, 0);
        self.last_budget_scan = (0, 0, 0);
        self.ids.shrink_to_fit();
        self.ring.shrink_to_fit();
        self.clock.shrink_to_fit();
        self.frames.shrink_to_fit();
        self.present.shrink_to_fit();
        self.next_present.shrink_to_fit();
        self.element_keys.shrink_to_fit();
        self.names.shrink_to_fit();
        self.static_names.shrink_to_fit();
        self.last.shrink_to_fit();
        self.seen.shrink_to_fit();
        self.base.shrink_to_fit();
        self.sync_gauge();
    }

    /// Forgets elements nothing kept refers to (not on screen, not in `base`, and in no kept frame)
    /// when at least `min_dead` slots can be reclaimed. Returns `true` if compaction ran.
    fn compact_with_min_dead(&mut self, min_dead: usize) -> bool {
        if self.open.is_some() {
            return false;
        }
        if self.names.is_empty()
            || self.live_base_count == self.names.len()
            || self.present.len() == self.names.len()
        {
            self.next_present.clear();
            return false;
        }
        let mut keep = vec![false; self.names.len()];
        for &id in &self.present {
            keep[id as usize] = true;
        }
        for (k, b) in keep.iter_mut().zip(&self.base) {
            *k |= b.is_some();
        }
        // Check `present ∪ base` before scanning `ring`: disjoint live sets exit in O(names).
        let unkept_before_ring = keep.iter().filter(|&&k| !k).count();
        if unkept_before_ring < min_dead {
            self.next_present.clear();
            return false;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.ring_live_scans = self.ring_live_scans.saturating_add(1);
        }
        self.ring.mark_live_ids(&self.frames, &mut keep);
        let actual_dead = keep.iter().filter(|&&k| !k).count();
        if actual_dead < min_dead {
            self.next_present.clear();
            return false;
        }
        let mut map = vec![u32::MAX; keep.len()];
        let mut next = 0u32;
        for (m, k) in map.iter_mut().zip(&keep) {
            if *k {
                *m = next;
                next += 1;
            }
        }
        retain_by_mask(&mut self.element_keys, &keep);
        retain_by_mask(&mut self.names, &keep);
        retain_by_mask(&mut self.static_names, &keep);
        self.name_bytes = self
            .names
            .iter()
            .fold(0u64, |acc, n| acc.saturating_add(n.len() as u64));
        self.name_heap_bytes = self.names.iter().map(TapeName::heap_bytes).sum();
        retain_by_mask(&mut self.last, &keep);
        retain_by_mask(&mut self.seen, &keep);
        retain_by_mask(&mut self.base, &keep);
        debug_assert_eq!(
            self.live_base_count,
            self.base.iter().filter(|b| b.is_some()).count()
        );
        self.ids.retain(|_, id| {
            *id = map[*id as usize];
            *id != u32::MAX
        });
        for id in &mut self.present {
            *id = map[*id as usize];
        }
        self.next_present.clear();
        self.ring.remap_ids(&mut self.frames, &map);
        self.last_budget_scan = (0, 0, 0);
        #[cfg(any(test, not(target_arch = "wasm32")))]
        {
            self.last_trim_scan = (0, 0);
        }
        true
    }

    #[inline]
    fn front_is_expired(&self, now: f64) -> bool {
        let front_t = self.clock.base_t;
        now.is_finite()
            && (!front_t.is_finite() || front_t > now + 1e-5 || now - front_t > self.window)
    }

    fn evict_expired(&mut self, now: f64) {
        while self.frames.len() > 1 && self.front_is_expired(now) {
            self.evict_front_frame();
        }
    }

    #[doc(hidden)] pub fn push_frame(&mut self, t: f64, byte_len: u32) {
        let t = self.clock.sanitize(t, self.frames.is_empty());
        // Fold prior clock-domain frames into `base` on a genuine backwards jump (> 10 us) so
        // kept timestamps stay strictly monotonic without falsely tripping on sub-us rounding.
        if !self.frames.is_empty() && t + 1e-5 < self.clock.last_time() {
            while !self.frames.is_empty() {
                self.evict_front_frame();
            }
        } else if self.frames.len() > 1 && self.frames.len() == self.frames.capacity() {
            // Reclaim expired front slots before appending so steady-state windows reuse the
            // deque without doubling `frames`.
            self.evict_expired(t);
        }
        let dt_us = self.clock.push(t, self.frames.is_empty());
        self.frames.push_back(Mark { dt_us, byte_len });
        self.evict(t);
    }

    fn evict_front_frame(&mut self) -> usize {
        let Some(mark) = self.frames.pop_front() else {
            return 0;
        };
        self.evicted_frames = self.evicted_frames.saturating_add(1);
        if mark.byte_len > 0 {
            self.evicted_nonempty_frames = self.evicted_nonempty_frames.saturating_add(1);
        }
        let disappeared = self.ring.drain_frame_into_base(
            mark.byte_len as usize,
            &mut self.base,
            &mut self.live_base_count,
        );
        self.clock.on_pop_front(self.frames.front_mut());
        disappeared
    }

    fn evict(&mut self, now: f64) {
        // 1. Drop frames outside the retention time window first.
        self.evict_expired(now);
        if self.heap_bytes() <= self.max_bytes {
            return;
        }

        // 2. Shrink >2x table slack first. When `ring` dominates the budget and >16 frames remain,
        //    evict oldest frames before paying for a dead-ID ring scan; otherwise reclaim batched
        //    dead IDs eagerly before discarding in-window frames.
        if self.ring_dominates_budget() {
            self.shrink_for_budget();
        } else {
            self.reclaim_for_budget();
        }
        if self.heap_bytes() <= self.max_bytes {
            return;
        }

        // 3. Evict oldest frames until physical `heap_bytes()` fits within `max_bytes`, always
        //    keeping at least one frame (and never looping when `frames` is empty). Count actual
        //    `Some -> None` disappearance transitions so equal-size churn triggers batched
        //    compaction without draining history down to a single frame.
        let mut evicted_any = false;
        let mut disappeared = 0usize;
        let mut frames_cap = self.frames.capacity();
        while self.frames.len() > 1 && self.heap_bytes() > self.max_bytes {
            disappeared = disappeared.saturating_add(self.evict_front_frame());
            evicted_any = true;
            let compact_batch = Self::budget_min_dead(self.names.len());
            if disappeared >= compact_batch && !self.ring_dominates_budget() {
                disappeared = 0;
                self.reclaim_for_budget();
                frames_cap = self.frames.capacity();
            } else if self.frames.len().max(16).saturating_mul(2) < frames_cap {
                shrink_deque_hysteresis(&mut self.frames, 16);
                self.clock.shrink_hysteresis();
                self.ring.shrink_chunk_table_hysteresis();
                frames_cap = self.frames.capacity();
            }
        }

        // 4. Final batched compaction/shrink pass if evicted frames freed dead IDs or >2x slack.
        if evicted_any && self.heap_bytes() > self.max_bytes {
            self.reclaim_for_budget();
        }
    }
}

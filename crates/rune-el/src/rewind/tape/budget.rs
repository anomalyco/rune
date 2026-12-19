//! Physical-heap eviction, batched dead-ID compaction, hysteresis slack shrinking, and idle rest
//! reclamation for [`Tape`](super::Tape).

use super::name::{
    StableKey, TapeName, retain_by_mask, shrink_deque_hysteresis, shrink_deque_slack,
    shrink_vec_hysteresis, shrink_vec_slack,
};
use super::ring::Mark;
use super::{COMPACT_AT, FIELDS, Tape};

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
            if self.free_slots.len() >= min_dead {
                self.compact_with_min_dead(min_dead);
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
        shrink_vec_slack(&mut self.ring_refs, 32);
        shrink_vec_slack(&mut self.free_slots, 32);
        let scratch_floor = self.names.len().max(32);
        shrink_vec_hysteresis(&mut self.keep_scratch, scratch_floor);
        shrink_vec_hysteresis(&mut self.map_scratch, scratch_floor);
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
        if self.free_slots.len() >= min_dead && self.compact_with_min_dead(min_dead) {
            self.compact_at = next_compact_at(self.names.len());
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
        shrink_vec_hysteresis(&mut self.ring_refs, 32);
        shrink_vec_hysteresis(&mut self.free_slots, 32);
        shrink_vec_hysteresis(&mut self.keep_scratch, 0);
        shrink_vec_hysteresis(&mut self.map_scratch, 0);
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
        let min_dead = Self::budget_min_dead(self.names.len());
        if self.free_slots.len() >= min_dead && self.compact_with_min_dead(min_dead) {
            self.compact_at = next_compact_at(self.names.len());
            self.shrink_for_budget();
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
        self.ring_refs.shrink_to_fit();
        self.free_slots.shrink_to_fit();
        self.keep_scratch.shrink_to_fit();
        self.map_scratch.shrink_to_fit();
        self.sync_gauge();
    }

    /// Compacts reclaimed `free_slots` (tracked in O(1) via `ring_refs`, with zero `ring` live
    /// scans) when at least `min_dead` dead slots are queued. Truncates in place without rewriting
    /// `ring` when all dead slots are strictly trailing. Returns `true` if compaction ran.
    fn compact_with_min_dead(&mut self, min_dead: usize) -> bool {
        if self.open.is_some() {
            return false;
        }
        let dead = self.free_slots.len();
        if dead == 0 || dead < min_dead || self.names.is_empty() {
            self.next_present.clear();
            return false;
        }
        let total = self.names.len();
        let next = total - dead;
        let any_moved = self.free_slots.iter().any(|&id| (id as usize) < next);
        if !any_moved {
            #[cfg(debug_assertions)]
            for &id in &self.free_slots {
                let i = id as usize;
                debug_assert_eq!(self.ring_refs[i], 0);
                debug_assert!(self.base[i].is_none());
                debug_assert_ne!(self.seen[i], self.serial);
            }
            self.element_keys.truncate(next);
            self.names.truncate(next);
            self.static_names.truncate(next);
            self.last.truncate(next);
            self.seen.truncate(next);
            self.base.truncate(next);
            self.ring_refs.truncate(next);
            self.free_slots.clear();
            self.next_present.clear();
            return true;
        }
        self.keep_scratch.clear();
        self.keep_scratch.resize(total, true);
        for &id in &self.free_slots {
            let i = id as usize;
            debug_assert_eq!(self.ring_refs[i], 0);
            debug_assert!(self.base[i].is_none());
            debug_assert_ne!(self.seen[i], self.serial);
            debug_assert!(self.keep_scratch[i], "duplicate free slot {id}");
            self.keep_scratch[i] = false;
        }
        self.map_scratch.clear();
        self.map_scratch.resize(total, u32::MAX);
        let mut dst = 0u32;
        for (m, &k) in self.map_scratch.iter_mut().zip(&self.keep_scratch) {
            if k {
                *m = dst;
                dst += 1;
            }
        }
        debug_assert_eq!(dst as usize, next);
        retain_by_mask(&mut self.element_keys, &self.keep_scratch);
        retain_by_mask(&mut self.names, &self.keep_scratch);
        retain_by_mask(&mut self.static_names, &self.keep_scratch);
        retain_by_mask(&mut self.last, &self.keep_scratch);
        retain_by_mask(&mut self.seen, &self.keep_scratch);
        retain_by_mask(&mut self.base, &self.keep_scratch);
        retain_by_mask(&mut self.ring_refs, &self.keep_scratch);
        self.free_slots.clear();
        debug_assert_eq!(
            self.live_base_count,
            self.base.iter().filter(|b| b.is_some()).count()
        );
        debug_assert_eq!(
            self.name_bytes,
            self.names
                .iter()
                .fold(0u64, |acc, n| acc.saturating_add(n.len() as u64))
        );
        debug_assert_eq!(
            self.name_heap_bytes,
            self.names.iter().map(TapeName::heap_bytes).sum::<usize>()
        );
        let map = &self.map_scratch;
        self.ids.retain(|_, id| {
            *id = map[*id as usize];
            *id != u32::MAX
        });
        for id in &mut self.present {
            *id = map[*id as usize];
        }
        self.next_present.clear();
        if !self.ring.is_empty() {
            self.ring.remap_ids(&mut self.frames, map);
            #[cfg(any(test, feature = "test-helpers"))]
            {
                self.ring_remaps = self.ring_remaps.saturating_add(1);
            }
        }
        self.keep_scratch.clear();
        self.map_scratch.clear();
        true
    }

    #[inline]
    fn clear_reclaimed_slot(&mut self, id: u32) {
        let i = id as usize;
        let old_key = std::mem::replace(&mut self.element_keys[i], StableKey::free_slot(id));
        let _removed = self.ids.remove(&old_key);
        debug_assert_eq!(_removed, Some(id));
        let old_name = std::mem::replace(&mut self.names[i], TapeName::EMPTY);
        self.name_bytes = self.name_bytes.saturating_sub(old_name.len() as u64);
        self.name_heap_bytes = self.name_heap_bytes.saturating_sub(old_name.heap_bytes());
        self.static_names[i] = false;
        self.seen[i] = 0;
        self.last[i] = [i32::MIN; FIELDS];
    }

    #[cold]
    #[inline(never)]
    pub(super) fn reclaim_aborted_frame_slots(&mut self) {
        self.seen.fill(0);
        for &id in &self.present {
            self.seen[id as usize] = self.serial;
        }
        for i in 0..self.names.len() {
            if self.ring_refs[i] == 0
                && self.base[i].is_none()
                && self.seen[i] != self.serial
                && self.ids.contains_key(&self.element_keys[i])
            {
                let id = i as u32;
                self.clear_reclaimed_slot(id);
                self.free_slots.push(id);
            }
        }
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

    fn evict_front_frame(&mut self) {
        let Some(mark) = self.frames.pop_front() else {
            return;
        };
        self.evicted_frames = self.evicted_frames.saturating_add(1);
        let serial = self.serial;
        let seen = &self.seen;
        let free_slots = &mut self.free_slots;
        let free_start = free_slots.len();
        self.ring.drain_frame_into_base(
            mark.byte_len as usize,
            &mut self.base,
            &mut self.live_base_count,
            &mut self.ring_refs,
            |id| {
                if seen[id as usize] != serial {
                    free_slots.push(id);
                }
            },
        );
        for idx in free_start..self.free_slots.len() {
            let id = self.free_slots[idx];
            self.clear_reclaimed_slot(id);
        }
        self.clock.on_pop_front(self.frames.front_mut());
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
        //    keeping at least one frame (and never looping when `frames` is empty). Reclaimed dead
        //    slots free their dynamic names immediately and trigger batched table compaction only
        //    once `free_slots.len()` reaches `budget_min_dead`.
        let mut evicted_any = false;
        let mut frames_cap = self.frames.capacity();
        while self.frames.len() > 1 && self.heap_bytes() > self.max_bytes {
            self.evict_front_frame();
            evicted_any = true;
            if self.heap_bytes() <= self.max_bytes {
                break;
            }
            let compact_batch = Self::budget_min_dead(self.names.len());
            if self.free_slots.len() >= compact_batch && !self.ring_dominates_budget() {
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

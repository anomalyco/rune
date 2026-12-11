//! Mutable bookkeeping behind [`FrameRingCache`](super::FrameRingCache): cached frames, in-flight
//! decode reservations, focus window, LRU ordering, and eviction.

use super::budget::{CancelToken, DecodePriority, FrameBudget, FrameKey, InsertOutcome};
use super::handle::{FrameMemory, VideoFrame};
// Frame keys and ticket ids are internal, trusted keys: Fx hashing.
use rune_core::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

pub(super) struct CachedEntry {
    pub(super) frame: VideoFrame,
    pub(super) memory: FrameMemory,
    pub(super) last_used: u64,
}

pub(super) struct InFlightRecord {
    pub(super) key: FrameKey,
    pub(super) generation: u64,
    pub(super) priority: DecodePriority,
    pub(super) estimated: FrameMemory,
    pub(super) cancel: CancelToken,
    pub(super) sequence: u64,
}

pub(super) struct RingInner {
    pub(super) budget: FrameBudget,
    pub(super) entries: HashMap<FrameKey, CachedEntry>,
    pub(super) resident_memory: FrameMemory,
    pub(super) in_flight: HashMap<u64, InFlightRecord>,
    pub(super) reserved_memory: FrameMemory,
    pub(super) focus_playhead: Option<FrameKey>,
    pub(super) focus_window: HashSet<FrameKey>,
    pub(super) generation: u64,
    pub(super) lru_seq: u64,
    pub(super) next_ticket_id: u64,
    pub(super) hits: u64,
    pub(super) misses: u64,
    pub(super) evictions: u64,
    pub(super) cancellations: u64,
    pub(super) backpressure_rejections: u64,
    pub(super) discarded_stale: u64,
}

impl RingInner {
    pub(super) fn new(budget: FrameBudget) -> Self {
        Self {
            budget,
            entries: HashMap::default(),
            resident_memory: FrameMemory::ZERO,
            in_flight: HashMap::default(),
            reserved_memory: FrameMemory::ZERO,
            focus_playhead: None,
            focus_window: HashSet::default(),
            generation: 0,
            lru_seq: 0,
            next_ticket_id: 1,
            hits: 0,
            misses: 0,
            evictions: 0,
            cancellations: 0,
            backpressure_rejections: 0,
            discarded_stale: 0,
        }
    }

    fn bump_lru(&mut self) -> u64 {
        self.lru_seq = self.lru_seq.saturating_add(1);
        self.lru_seq
    }

    pub(super) fn insert_locked(
        &mut self,
        key: FrameKey,
        frame: VideoFrame,
        dropped: &mut Vec<VideoFrame>,
    ) -> InsertOutcome {
        let mem = frame.memory();
        if self.budget.max_frames == 0 || !self.budget.allows_memory(mem) {
            dropped.push(frame);
            return InsertOutcome::RejectedOverBudget;
        }
        dropped.extend(self.take_entry(&key));
        let evicted = self.evict_while(Some(key), dropped, |s| {
            s.entries.len() >= s.budget.max_frames
                || !s.budget.allows_memory(s.resident_memory.saturating_add(mem))
        });
        let seq = self.bump_lru();
        self.entries.insert(key, CachedEntry { frame, memory: mem, last_used: seq });
        self.resident_memory = self.resident_memory.saturating_add(mem);
        InsertOutcome::Cached { evicted }
    }

    /// Removes the cached frame at `key`, releasing its resident memory.
    pub(super) fn take_entry(&mut self, key: &FrameKey) -> Option<VideoFrame> {
        let old = self.entries.remove(key)?;
        self.resident_memory = self.resident_memory.saturating_sub(old.memory);
        Some(old.frame)
    }

    /// Evicts the lowest-value frames other than `protect` into `dropped` while `over_budget`
    /// holds. Returns the number of evicted frames.
    pub(super) fn evict_while(
        &mut self,
        protect: Option<FrameKey>,
        dropped: &mut Vec<VideoFrame>,
        over_budget: impl Fn(&Self) -> bool,
    ) -> usize {
        let mut evicted = 0usize;
        while !self.entries.is_empty() && over_budget(self) {
            let Some(victim) = self.select_victim(protect) else {
                break;
            };
            if let Some(frame) = self.take_entry(&victim) {
                dropped.push(frame);
                evicted += 1;
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        evicted
    }

    /// Promotes the cached frame at `key` to most recently used, counting a hit.
    pub(super) fn hit(&mut self, key: FrameKey) -> Option<VideoFrame> {
        let seq = self.lru_seq.saturating_add(1);
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = seq;
        let frame = entry.frame.clone();
        self.lru_seq = seq;
        self.hits = self.hits.saturating_add(1);
        Some(frame)
    }

    /// Cancels every in-flight ticket matching `pred`. Returns the number newly cancelled.
    pub(super) fn cancel_where(&mut self, pred: impl Fn(&Self, &InFlightRecord) -> bool) -> usize {
        let this: &Self = self;
        let count = this
            .in_flight
            .values()
            .filter(|&rec| pred(this, rec) && rec.cancel.cancel())
            .count();
        self.cancellations = self.cancellations.saturating_add(count as u64);
        count
    }

    /// Bumps the generation, focuses `playhead` and `window`, and cancels in-flight tickets
    /// outside the new focus set. Returns the number newly cancelled.
    pub(super) fn set_focus(&mut self, playhead: Option<FrameKey>, window: &[FrameKey]) -> usize {
        self.generation = self.generation.saturating_add(1);
        self.focus_playhead = playhead;
        self.focus_window.clear();
        self.focus_window.extend(playhead);
        self.focus_window.extend(window.iter().copied());
        self.cancel_where(|s, rec| !s.focus_window.contains(&rec.key))
    }

    /// Selects the lowest-value cached frame to evict:
    /// 1. Frames outside the active focus window (oldest LRU first).
    /// 2. Frames inside the focus window other than the pinned playhead (oldest LRU first).
    /// 3. The pinned playhead itself (only if no other frame exists).
    fn select_victim(&self, protect: Option<FrameKey>) -> Option<FrameKey> {
        let mut best: Option<(u8, u64, FrameKey)> = None;
        for (&key, entry) in &self.entries {
            if protect == Some(key) {
                continue;
            }
            let tier = if self.focus_playhead == Some(key) {
                2u8
            } else if self.focus_window.contains(&key) {
                1u8
            } else {
                0u8
            };
            let rank = (tier, entry.last_used, key);
            if best.is_none_or(|cur| rank < cur) {
                best = Some(rank);
            }
        }
        best.map(|(_, _, key)| key)
    }

    pub(super) fn release_ticket(&mut self, id: u64) -> Option<InFlightRecord> {
        let rec = self.in_flight.remove(&id)?;
        self.reserved_memory = self.reserved_memory.saturating_sub(rec.estimated);
        Some(rec)
    }

    pub(super) fn cancel_lowest_priority_non_playhead(&mut self) -> bool {
        let victim = self
            .in_flight
            .iter()
            .filter(|(_, rec)| !rec.cancel.is_cancelled() && rec.priority < DecodePriority::Playhead)
            .min_by_key(|(_, rec)| (rec.priority, rec.generation, rec.sequence))
            .map(|(&id, _)| id);
        let Some(id) = victim else {
            return false;
        };
        if let Some(rec) = self.in_flight.get(&id)
            && rec.cancel.cancel()
        {
            self.cancellations = self.cancellations.saturating_add(1);
            return true;
        }
        false
    }
}

/// Locks `inner`, recovering the cache from a poisoned lock.
pub(super) fn lock(inner: &Mutex<RingInner>) -> MutexGuard<'_, RingInner> {
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

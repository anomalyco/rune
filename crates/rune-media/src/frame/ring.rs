//! Bounded LRU/ring-buffered scrubbing cache with frame/byte budgets, in-flight decode
//! backpressure, and deterministic cancellation on seek or eviction.

use super::budget::{
    AcquireOutcome, BackpressureReason, CacheStats, CancelToken, CompleteOutcome, DecodePriority,
    FrameBudget, FrameKey, InsertOutcome,
};
use super::handle::{FrameMemory, VideoFrame};
use super::warmup::{NeighborWindow, ScrubDirection, TimelineClip, WarmupPlan, build_warmup_plan};
use crate::clock::FrameIndex;
// Frame keys and ticket ids are internal, trusted keys: Fx hashing.
use rune_core::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

struct CachedEntry {
    frame: VideoFrame,
    memory: FrameMemory,
    last_used: u64,
}

struct InFlightRecord {
    key: FrameKey,
    generation: u64,
    priority: DecodePriority,
    estimated: FrameMemory,
    cancel: CancelToken,
    sequence: u64,
}

struct RingInner {
    budget: FrameBudget,
    entries: HashMap<FrameKey, CachedEntry>,
    resident_memory: FrameMemory,
    in_flight: HashMap<u64, InFlightRecord>,
    reserved_memory: FrameMemory,
    focus_playhead: Option<FrameKey>,
    focus_window: HashSet<FrameKey>,
    generation: u64,
    lru_seq: u64,
    next_ticket_id: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    cancellations: u64,
    backpressure_rejections: u64,
    discarded_stale: u64,
}

impl RingInner {
    fn new(budget: FrameBudget) -> Self {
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

    fn insert_locked(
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
        if let Some(old) = self.entries.remove(&key) {
            self.resident_memory = self.resident_memory.saturating_sub(old.memory);
            dropped.push(old.frame);
        }
        let evicted = self.evict_for_incoming(key, mem, dropped);
        let seq = self.bump_lru();
        self.entries.insert(key, CachedEntry { frame, memory: mem, last_used: seq });
        self.resident_memory = self.resident_memory.saturating_add(mem);
        InsertOutcome::Cached { evicted }
    }

    fn evict_for_incoming(
        &mut self,
        incoming_key: FrameKey,
        incoming_mem: FrameMemory,
        dropped: &mut Vec<VideoFrame>,
    ) -> usize {
        let mut evicted = 0usize;
        while !self.entries.is_empty()
            && (self.entries.len() >= self.budget.max_frames
                || !self
                    .budget
                    .allows_memory(self.resident_memory.saturating_add(incoming_mem)))
        {
            let Some(victim) = self.select_victim(Some(incoming_key)) else {
                break;
            };
            if let Some(old) = self.entries.remove(&victim) {
                self.resident_memory = self.resident_memory.saturating_sub(old.memory);
                dropped.push(old.frame);
                evicted += 1;
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        evicted
    }

    fn enforce_budget_locked(&mut self, dropped: &mut Vec<VideoFrame>) -> usize {
        let mut evicted = 0usize;
        while !self.entries.is_empty()
            && (self.entries.len() > self.budget.max_frames
                || !self.budget.allows_memory(self.resident_memory))
        {
            let Some(victim) = self.select_victim(None) else {
                break;
            };
            if let Some(old) = self.entries.remove(&victim) {
                self.resident_memory = self.resident_memory.saturating_sub(old.memory);
                dropped.push(old.frame);
                evicted += 1;
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        evicted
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

    fn release_ticket(&mut self, id: u64) -> Option<InFlightRecord> {
        let rec = self.in_flight.remove(&id)?;
        self.reserved_memory = self.reserved_memory.saturating_sub(rec.estimated);
        Some(rec)
    }

    fn cancel_lowest_priority_non_playhead(&mut self) -> bool {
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

/// RAII permit representing one admitted in-flight decode slot in a [`FrameRingCache`].
///
/// Dropping a `DecodeTicket` without calling [`FrameRingCache::complete_decode`] deterministically
/// releases its in-flight concurrency slot and reserved byte budget immediately.
pub struct DecodeTicket {
    inner: Arc<Mutex<RingInner>>,
    id: u64,
    key: FrameKey,
    generation: u64,
    priority: DecodePriority,
    estimated: FrameMemory,
    cancel: CancelToken,
    active: bool,
}

impl fmt::Debug for DecodeTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodeTicket")
            .field("id", &self.id)
            .field("key", &self.key)
            .field("generation", &self.generation)
            .field("priority", &self.priority)
            .field("estimated", &self.estimated)
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl DecodeTicket {
    /// Target [`FrameKey`] for this decode job.
    #[must_use]
    pub const fn key(&self) -> FrameKey {
        self.key
    }

    /// Cache scrub/seek generation when this ticket was issued.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Priority assigned when this ticket was admitted.
    #[must_use]
    pub const fn priority(&self) -> DecodePriority {
        self.priority
    }

    /// Estimated CPU/GPU memory footprint reserved for this decode job.
    #[must_use]
    pub const fn estimated_memory(&self) -> FrameMemory {
        self.estimated
    }

    /// Total reserved bytes (`cpu_bytes + gpu_bytes`).
    #[must_use]
    pub const fn reserved_bytes(&self) -> u64 {
        self.estimated.total_bytes()
    }

    /// Cloneable lock-free cancellation token for worker decode loops.
    #[must_use]
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// Returns `true` if this ticket has been cancelled due to a seek, eviction, or cache clear.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

impl Drop for DecodeTicket {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        drop(inner.release_ticket(self.id));
    }
}

/// Thread-safe, bounded LRU/ring-buffered neighbor decode cache with strict memory budgets and
/// backpressure cancellation.
///
/// Cloning is O(1) (`Arc` handle) so the UI/timeline thread and background decoder workers share
/// one cache safely. Evicted and discarded [`VideoFrame`]s are always dropped **outside** the
/// internal lock so `on_release` pool-return callbacks can never deadlock.
#[derive(Clone)]
pub struct FrameRingCache {
    inner: Arc<Mutex<RingInner>>,
}

impl fmt::Debug for FrameRingCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stats = self.stats();
        f.debug_struct("FrameRingCache")
            .field("budget", &self.budget())
            .field("stats", &stats)
            .finish()
    }
}

impl Default for FrameRingCache {
    fn default() -> Self {
        Self::new(FrameBudget::default())
    }
}

impl FrameRingCache {
    /// Creates an empty [`FrameRingCache`] enforcing `budget`.
    #[must_use]
    pub fn new(budget: FrameBudget) -> Self {
        Self { inner: Arc::new(Mutex::new(RingInner::new(budget))) }
    }

    /// Current [`FrameBudget`].
    #[must_use]
    pub fn budget(&self) -> FrameBudget {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).budget
    }

    /// Replaces the cache's [`FrameBudget`] and immediately evicts any entries exceeding the new
    /// frame or byte caps. Returns the number of evicted frames.
    pub fn set_budget(&self, budget: FrameBudget) -> usize {
        let mut dropped = Vec::new();
        let evicted = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.budget = budget;
            inner.enforce_budget_locked(&mut dropped)
        };
        drop(dropped);
        evicted
    }

    /// Current monotonic scrub/seek generation.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).generation
    }

    /// Looks up `key`, promoting it to most-recently-used on hit and updating hit/miss counters.
    #[must_use]
    pub fn get(&self, key: FrameKey) -> Option<VideoFrame> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let seq = inner.lru_seq.saturating_add(1);
        if let Some(entry) = inner.entries.get_mut(&key) {
            entry.last_used = seq;
            let frame = entry.frame.clone();
            inner.lru_seq = seq;
            inner.hits = inner.hits.saturating_add(1);
            Some(frame)
        } else {
            inner.misses = inner.misses.saturating_add(1);
            None
        }
    }

    /// Looks up `key` without modifying LRU recency or hit/miss statistics.
    #[must_use]
    pub fn peek(&self, key: FrameKey) -> Option<VideoFrame> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.entries.get(&key).map(|e| e.frame.clone())
    }

    /// Returns `true` if `key` is currently resident in the cache.
    #[must_use]
    pub fn contains(&self, key: FrameKey) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .contains_key(&key)
    }

    /// Inserts or replaces `frame` at `key`, evicting out-of-focus / least-recently-used frames as
    /// needed to keep resident counts and bytes strictly within [`Self::budget`].
    #[must_use]
    pub fn insert(&self, key: FrameKey, frame: VideoFrame) -> InsertOutcome {
        let mut dropped = Vec::new();
        let outcome = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.insert_locked(key, frame, &mut dropped)
        };
        drop(dropped);
        outcome
    }

    /// Removes and returns the cached frame at `key`, if present.
    #[must_use]
    pub fn remove(&self, key: FrameKey) -> Option<VideoFrame> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let old = inner.entries.remove(&key)?;
        inner.resident_memory = inner.resident_memory.saturating_sub(old.memory);
        Some(old.frame)
    }

    /// Removes all cached frames and cancels all active in-flight decode tickets belonging to
    /// `stream_id`. Returns the number of cached frames evicted.
    pub fn evict_stream(&self, stream_id: u64) -> usize {
        let mut dropped = Vec::new();
        let evicted = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<FrameKey> = inner
                .entries
                .keys()
                .copied()
                .filter(|k| k.stream_id == stream_id)
                .collect();
            for k in &keys {
                if let Some(old) = inner.entries.remove(k) {
                    inner.resident_memory = inner.resident_memory.saturating_sub(old.memory);
                    dropped.push(old.frame);
                    inner.evictions = inner.evictions.saturating_add(1);
                }
            }
            let mut cancelled = 0u64;
            for rec in inner.in_flight.values() {
                if rec.key.stream_id == stream_id && rec.cancel.cancel() {
                    cancelled += 1;
                }
            }
            inner.cancellations = inner.cancellations.saturating_add(cancelled);
            keys.len()
        };
        drop(dropped);
        evicted
    }

    /// Drops all cached frames and cancels every active in-flight decode ticket. Returns the
    /// number of cached frames removed.
    pub fn clear(&self) -> usize {
        let mut dropped = Vec::new();
        let removed = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let count = inner.entries.len();
            dropped.extend(inner.entries.drain().map(|(_, e)| e.frame));
            inner.resident_memory = FrameMemory::ZERO;
            let mut cancelled = 0u64;
            for rec in inner.in_flight.values() {
                if rec.cancel.cancel() {
                    cancelled += 1;
                }
            }
            inner.cancellations = inner.cancellations.saturating_add(cancelled);
            count
        };
        drop(dropped);
        removed
    }

    /// Updates the active scrub playhead and desired neighbor window, bumping the seek generation
    /// and cancelling any in-flight decode tickets whose keys fall outside the new focus set.
    ///
    /// Returns the number of newly cancelled in-flight tickets.
    pub fn set_scrub_focus(
        &self,
        playhead: Option<FrameKey>,
        desired_window: &[FrameKey],
    ) -> usize {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.generation = inner.generation.saturating_add(1);
        inner.focus_playhead = playhead;
        inner.focus_window.clear();
        if let Some(p) = playhead {
            inner.focus_window.insert(p);
        }
        inner.focus_window.extend(desired_window.iter().copied());
        let mut cancelled = 0usize;
        for rec in inner.in_flight.values() {
            if !inner.focus_window.contains(&rec.key) && rec.cancel.cancel() {
                cancelled += 1;
            }
        }
        inner.cancellations = inner.cancellations.saturating_add(cancelled as u64);
        cancelled
    }

    /// Attempts to admit an in-flight decode job for `key` with `priority` and `estimated`
    /// footprint.
    ///
    /// - Returns [`AcquireOutcome::AlreadyCached`] if `key` is already resident.
    /// - Returns [`AcquireOutcome::AlreadyInFlight`] if an uncancelled decode for `key` is
    ///   already running.
    /// - Returns [`AcquireOutcome::Backpressured`] if the in-flight concurrency or memory budget
    ///   is saturated. When a [`DecodePriority::Playhead`] request hits
    ///   [`BackpressureReason::InFlightFull`], this also cancels the lowest-priority stale
    ///   prefetch ticket so the playhead unblocks as soon as that worker unwinds.
    #[must_use]
    pub fn acquire_decode(
        &self,
        key: FrameKey,
        priority: DecodePriority,
        estimated: FrameMemory,
    ) -> AcquireOutcome {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let seq = inner.lru_seq.saturating_add(1);
        if let Some(entry) = inner.entries.get_mut(&key) {
            entry.last_used = seq;
            let frame = entry.frame.clone();
            inner.lru_seq = seq;
            inner.hits = inner.hits.saturating_add(1);
            return AcquireOutcome::AlreadyCached(frame);
        }
        if inner
            .in_flight
            .values()
            .any(|r| r.key == key && !r.cancel.is_cancelled())
        {
            return AcquireOutcome::AlreadyInFlight;
        }
        if inner.budget.max_frames == 0 || inner.budget.max_in_flight == 0 {
            inner.backpressure_rejections = inner.backpressure_rejections.saturating_add(1);
            return AcquireOutcome::Backpressured(BackpressureReason::BudgetDisabled);
        }
        if !inner.budget.allows_memory(estimated) {
            inner.backpressure_rejections = inner.backpressure_rejections.saturating_add(1);
            return AcquireOutcome::Backpressured(BackpressureReason::MemoryBudgetFull);
        }
        if inner.in_flight.len() >= inner.budget.max_in_flight {
            if priority == DecodePriority::Playhead {
                let _preempted = inner.cancel_lowest_priority_non_playhead();
            }
            inner.backpressure_rejections = inner.backpressure_rejections.saturating_add(1);
            return AcquireOutcome::Backpressured(BackpressureReason::InFlightFull);
        }
        if !inner
            .budget
            .allows_memory(inner.reserved_memory.saturating_add(estimated))
        {
            if priority == DecodePriority::Playhead {
                let _preempted = inner.cancel_lowest_priority_non_playhead();
            }
            inner.backpressure_rejections = inner.backpressure_rejections.saturating_add(1);
            return AcquireOutcome::Backpressured(BackpressureReason::MemoryBudgetFull);
        }

        let id = inner.next_ticket_id;
        inner.next_ticket_id = inner.next_ticket_id.saturating_add(1);
        let generation = inner.generation;
        let cancel = CancelToken::new();
        inner.reserved_memory = inner.reserved_memory.saturating_add(estimated);
        inner.in_flight.insert(
            id,
            InFlightRecord {
                key,
                generation,
                priority,
                estimated,
                cancel: cancel.clone(),
                sequence: id,
            },
        );
        AcquireOutcome::Admitted(DecodeTicket {
            inner: Arc::clone(&self.inner),
            id,
            key,
            generation,
            priority,
            estimated,
            cancel,
            active: true,
        })
    }

    /// Commits a decoded [`VideoFrame`] for `ticket`, releasing its in-flight reservation.
    ///
    /// If `ticket` was cancelled while decoding, `frame` is dropped immediately outside the cache
    /// lock (firing any `on_release` pool-return hook) and [`CompleteOutcome::DiscardedCancelled`]
    /// is returned.
    #[must_use]
    pub fn complete_decode(&self, mut ticket: DecodeTicket, frame: VideoFrame) -> CompleteOutcome {
        ticket.active = false;
        let mut dropped = Vec::new();
        let outcome = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let record = inner.release_ticket(ticket.id);
            if ticket.is_cancelled() || record.is_none() {
                inner.discarded_stale = inner.discarded_stale.saturating_add(1);
                dropped.push(frame);
                CompleteOutcome::DiscardedCancelled
            } else {
                match inner.insert_locked(ticket.key, frame, &mut dropped) {
                    InsertOutcome::Cached { evicted } => CompleteOutcome::Cached { evicted },
                    InsertOutcome::RejectedOverBudget => CompleteOutcome::RejectedOverBudget,
                }
            }
        };
        drop(dropped);
        outcome
    }

    /// Cancels all active in-flight decode tickets targeting `key`. Returns the number cancelled.
    pub fn cancel_key(&self, key: FrameKey) -> usize {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0usize;
        for rec in inner.in_flight.values() {
            if rec.key == key && rec.cancel.cancel() {
                count += 1;
            }
        }
        inner.cancellations = inner.cancellations.saturating_add(count as u64);
        count
    }

    /// Cancels all active in-flight decode tickets. Returns the number newly cancelled.
    pub fn cancel_all_in_flight(&self) -> usize {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0usize;
        for rec in inner.in_flight.values() {
            if rec.cancel.cancel() {
                count += 1;
            }
        }
        inner.cancellations = inner.cancellations.saturating_add(count as u64);
        count
    }

    /// Computes a prioritized multi-shot [`WarmupPlan`] around `playhead`, updates the cache's
    /// scrub focus (cancelling stale in-flight tickets outside the window), filters out frames
    /// that are already cached or actively decoding, and reports cold streams eligible for
    /// teardown.
    #[must_use]
    pub fn plan_warmup(
        &self,
        playhead: FrameIndex,
        direction: ScrubDirection,
        clips: &[TimelineClip],
        window: NeighborWindow,
    ) -> WarmupPlan {
        let mut plan = build_warmup_plan(playhead, direction, clips, window);
        let desired_keys: Vec<FrameKey> = plan.desired_frames.iter().map(|r| r.key).collect();
        let playhead_key = plan.playhead.map(|r| r.key);

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.generation = inner.generation.saturating_add(1);
        inner.focus_playhead = playhead_key;
        inner.focus_window.clear();
        if let Some(p) = playhead_key {
            inner.focus_window.insert(p);
        }
        inner.focus_window.extend(desired_keys.iter().copied());

        let mut cancelled = 0usize;
        for rec in inner.in_flight.values() {
            if !inner.focus_window.contains(&rec.key) && rec.cancel.cancel() {
                cancelled += 1;
            }
        }
        inner.cancellations = inner.cancellations.saturating_add(cancelled as u64);
        plan.cancelled_tickets = cancelled;

        let active_in_flight: HashSet<FrameKey> = inner
            .in_flight
            .values()
            .filter(|r| !r.cancel.is_cancelled())
            .map(|r| r.key)
            .collect();
        plan.missing_frames = plan
            .desired_frames
            .iter()
            .copied()
            .filter(|req| !inner.entries.contains_key(&req.key) && !active_in_flight.contains(&req.key))
            .collect();

        let warm_set: HashSet<u64> = plan.warm_streams.iter().copied().collect();
        let mut cold: Vec<u64> = inner
            .entries
            .keys()
            .map(|k| k.stream_id)
            .chain(inner.in_flight.values().map(|r| r.key.stream_id))
            .filter(|sid| !warm_set.contains(sid))
            .collect();
        cold.sort_unstable();
        cold.dedup();
        plan.cold_streams = cold;
        plan
    }

    /// Returns a consistent snapshot of residency, in-flight reservations, and hit/eviction stats.
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let active_in_flight = inner
            .in_flight
            .values()
            .filter(|r| !r.cancel.is_cancelled())
            .count();
        CacheStats {
            resident_frames: inner.entries.len(),
            resident_memory: inner.resident_memory,
            in_flight: inner.in_flight.len(),
            active_in_flight,
            reserved_memory: inner.reserved_memory,
            generation: inner.generation,
            hits: inner.hits,
            misses: inner.misses,
            evictions: inner.evictions,
            cancellations: inner.cancellations,
            backpressure_rejections: inner.backpressure_rejections,
            discarded_stale: inner.discarded_stale,
        }
    }
}
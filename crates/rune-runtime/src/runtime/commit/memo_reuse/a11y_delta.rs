#![forbid(unsafe_code)]
//! Compact per-commit incremental delta log bridging in-place sparse-slot `commit/` mutations
//! to desktop `WalkCache` and web `MirrorTreeCache` (`A11yDirtyTracker` in `rune-runtime-a11y`).
//!
//! Replaces the dense `A11yReusedSpan` / `spans.rs` range tracker: because surviving slots keep
//! `old_slot == cur_slot` between compactions, consecutive commits fold by simply appending their
//! `CommitDelta`, `box_dirty`, and `local_xy_dirty` slots.

use std::collections::VecDeque;

use crate::runtime::rest::shrink_vec;
use crate::runtime::types::{CommitDelta, NodeSlot};

const MAX_DELTA_LOG: usize = 32;
const MAX_TOTAL_SLOTS: usize = 16_384;
const MAX_IDENTITY_BRIDGES: usize = 32;

/// One committed generation step (`from_gen -> to_gen`) recorded for incremental a11y walks.
#[derive(Default)]
#[doc(hidden)]
pub struct A11yDeltaEntry {
    #[doc(hidden)] pub from_gen: u64,
    #[doc(hidden)] pub to_gen: u64,
    #[doc(hidden)] pub slot_cap: usize,
    #[doc(hidden)] pub delta: CommitDelta,
    #[doc(hidden)] pub box_dirty: Vec<NodeSlot>,
    #[doc(hidden)] pub local_xy_dirty: Vec<NodeSlot>,
    /// Inline storage for small `prune_exited` batches (<= 4 slots) so steady-state pruning stays
    /// zero-allocation even before `pool` has recycled a `delta.removed` buffer.
    #[doc(hidden)] pub prune_inline: [NodeSlot; 4],
    #[doc(hidden)] pub prune_inline_len: u8,
}

impl A11yDeltaEntry {
    #[inline]
    fn slot_count(&self) -> usize {
        self.delta.inserted.len()
            + self.delta.updated.len()
            + self.delta.removed.len()
            + self.delta.topo_changed.len()
            + self.delta.parked.len()
            + self.delta.unparked.len()
            + self.box_dirty.len()
            + self.local_xy_dirty.len()
            + usize::from(self.prune_inline_len)
    }

    #[inline]
    fn clear(&mut self) {
        self.delta.clear();
        self.box_dirty.clear();
        self.local_xy_dirty.clear();
        self.prune_inline_len = 0;
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        self.delta.heap_bytes().saturating_add(
            (self.box_dirty.capacity() + self.local_xy_dirty.capacity())
                .saturating_mul(size_of::<NodeSlot>()),
        )
    }

    #[inline]
    fn copy_from(
        &mut self,
        from_gen: u64,
        to_gen: u64,
        slot_cap: usize,
        delta: &CommitDelta,
        box_dirty: &[NodeSlot],
        local_xy_dirty: &[NodeSlot],
    ) {
        self.from_gen = from_gen;
        self.to_gen = to_gen;
        self.slot_cap = slot_cap;
        self.delta.inserted.clear();
        self.delta.inserted.extend_from_slice(&delta.inserted);
        self.delta.updated.clear();
        self.delta.updated.extend_from_slice(&delta.updated);
        self.delta.removed.clear();
        self.delta.removed.extend_from_slice(&delta.removed);
        self.delta.topo_changed.clear();
        self.delta.topo_changed.extend_from_slice(&delta.topo_changed);
        self.delta.parked.clear();
        self.delta.parked.extend_from_slice(&delta.parked);
        self.delta.unparked.clear();
        self.delta.unparked.extend_from_slice(&delta.unparked);
        self.box_dirty.clear();
        self.box_dirty.extend_from_slice(box_dirty);
        self.local_xy_dirty.clear();
        self.local_xy_dirty.extend_from_slice(local_xy_dirty);
        self.prune_inline_len = 0;
    }
}

/// Bounded ring of recent `(from_gen -> to_gen)` sparse-slot commit deltas shared by desktop and
/// web accessibility tree caches.
#[derive(Default)]
#[doc(hidden)]
pub struct A11yDeltaTracker {
    entries: VecDeque<A11yDeltaEntry>,
    total_slots: usize,
    /// Pool of recycled `A11yDeltaEntry` buffers for zero steady-state allocations.
    pool: Vec<A11yDeltaEntry>,
    /// Inline ring of identity `(from_gen, to_gen)` bumps from `advance_measure_nodes_gen` and
    /// empty `record_prune` calls so external caches anchored at `from_gen` still chain cleanly.
    bridges: [(u64, u64); MAX_IDENTITY_BRIDGES],
    bridges_head: u8,
    bridges_len: u8,
}

impl A11yDeltaTracker {
    /// Drops all recorded deltas (e.g. after compaction or when a11y is inactive).
    #[inline]
    #[doc(hidden)]
    pub fn clear(&mut self) {
        while let Some(mut e) = self.entries.pop_front() {
            e.clear();
            if self.pool.len() < 4 {
                self.pool.push(e);
            }
        }
        self.total_slots = 0;
        self.bridges_head = 0;
        self.bridges_len = 0;
    }

    /// Releases pooled buffers on idle rest while keeping entries compact.
    #[inline]
    #[doc(hidden)]
    pub fn rest(&mut self) {
        self.clear();
        self.pool = Vec::new();
        shrink_vec(&mut self.pool, 0);
        if self.entries.capacity() > 8 {
            self.entries = VecDeque::new();
        }
    }

    /// Retained heap capacity in bytes.
    #[inline]
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        self.entries.capacity().saturating_mul(size_of::<A11yDeltaEntry>())
            .saturating_add(self.pool.capacity().saturating_mul(size_of::<A11yDeltaEntry>()))
            .saturating_add(self.entries.iter().map(A11yDeltaEntry::heap_bytes).sum::<usize>())
            .saturating_add(self.pool.iter().map(A11yDeltaEntry::heap_bytes).sum::<usize>())
    }

    /// Bridges an identity `nodes_gen` bump (`from_gen -> to_gen`) without mutating any slot.
    #[inline]
    #[doc(hidden)]
    pub fn on_identity_gen(&mut self, from_gen: u64, to_gen: u64) {
        if from_gen == to_gen {
            return;
        }
        if let Some(last) = self.entries.back_mut()
            && last.to_gen == from_gen
        {
            last.to_gen = to_gen;
        }
        let len = self.bridges_len as usize;
        if len < MAX_IDENTITY_BRIDGES {
            let slot = (self.bridges_head as usize + len) % MAX_IDENTITY_BRIDGES;
            self.bridges[slot] = (from_gen, to_gen);
            self.bridges_len = (len + 1) as u8;
        } else {
            let slot = self.bridges_head as usize;
            self.bridges[slot] = (from_gen, to_gen);
            self.bridges_head = ((slot + 1) % MAX_IDENTITY_BRIDGES) as u8;
        }
    }

    /// Notes that the desktop a11y tree finished walking `nodes_gen` (keeps the suffix intact for
    /// any slower web mirror consumer).
    #[inline]
    #[doc(hidden)]
    pub fn note_walk_gen(&mut self, nodes_gen: u64) {
        let _ = nodes_gen;
    }

    /// Records a committed `from_gen -> to_gen` delta. Clears the log if the generation chain is
    /// broken or the combined delta exceeds `MAX_TOTAL_SLOTS` (forcing a clean full a11y walk).
    #[doc(hidden)]
    pub fn record_commit(
        &mut self,
        from_gen: u64,
        to_gen: u64,
        slot_cap: usize,
        delta: &CommitDelta,
        box_dirty: &[NodeSlot],
        local_xy_dirty: &[NodeSlot],
    ) {
        let added = delta.inserted.len()
            + delta.updated.len()
            + delta.removed.len()
            + delta.topo_changed.len()
            + delta.parked.len()
            + delta.unparked.len()
            + box_dirty.len()
            + local_xy_dirty.len();
        if added > MAX_TOTAL_SLOTS {
            self.clear();
            return;
        }
        if let Some(last) = self.entries.back()
            && last.to_gen != from_gen
        {
            self.clear();
        }
        let mut entry = self.pool.pop().unwrap_or_default();
        entry.copy_from(from_gen, to_gen, slot_cap, delta, box_dirty, local_xy_dirty);
        self.total_slots += entry.slot_count();
        self.entries.push_back(entry);
        while self.entries.len() > MAX_DELTA_LOG || self.total_slots > MAX_TOTAL_SLOTS {
            if let Some(mut old) = self.entries.pop_front() {
                self.total_slots = self.total_slots.saturating_sub(old.slot_count());
                old.clear();
                if self.pool.len() < 4 {
                    self.pool.push(old);
                }
            } else {
                break;
            }
        }
    }

    /// Records a `prune_exited` step removing `removed` slots (or clearing if `!present_unchanged`).
    #[doc(hidden)]
    pub fn record_prune(
        &mut self,
        from_gen: u64,
        to_gen: u64,
        slot_cap: usize,
        removed: &[NodeSlot],
    ) {
        if removed.is_empty() {
            self.on_identity_gen(from_gen, to_gen);
            return;
        }
        let mut entry = self.pool.pop().unwrap_or_default();
        entry.clear();
        entry.from_gen = from_gen;
        entry.to_gen = to_gen;
        entry.slot_cap = slot_cap;
        if removed.len() <= entry.prune_inline.len() {
            entry.prune_inline[..removed.len()].copy_from_slice(removed);
            entry.prune_inline_len = removed.len() as u8;
        } else {
            entry.delta.removed.extend_from_slice(removed);
        }
        if let Some(last) = self.entries.back()
            && last.to_gen != from_gen
        {
            self.clear();
        }
        self.total_slots += entry.slot_count();
        self.entries.push_back(entry);
        while self.entries.len() > MAX_DELTA_LOG || self.total_slots > MAX_TOTAL_SLOTS {
            if let Some(mut old) = self.entries.pop_front() {
                self.total_slots = self.total_slots.saturating_sub(old.slot_count());
                old.clear();
                if self.pool.len() < 4 {
                    self.pool.push(old);
                }
            } else {
                break;
            }
        }
    }

    /// Finds a contiguous chain of delta entries from `from_gen` to `to_gen` and visits each one
    /// in chronological order, returning `true` when the exact chain is present (`from_gen == to_gen`
    /// returns `true` with zero visits). Returns `false` when callers must invalidate and rescan.
    #[doc(hidden)]
    pub fn for_each_since(
        &self,
        mut from_gen: u64,
        to_gen: u64,
        mut f: impl FnMut(&A11yDeltaEntry),
    ) -> bool {
        let blen = self.bridges_len as usize;
        if blen > 0 && from_gen != to_gen {
            let head = self.bridges_head as usize;
            for _ in 0..blen {
                let mut advanced = false;
                for k in 0..blen {
                    let (bg, ng) = self.bridges[(head + k) % MAX_IDENTITY_BRIDGES];
                    if bg == from_gen {
                        from_gen = ng;
                        advanced = true;
                        break;
                    }
                }
                if !advanced || from_gen == to_gen {
                    break;
                }
            }
        }
        if from_gen == to_gen {
            return true;
        }
        let Some(last) = self.entries.back() else { return false };
        if last.to_gen != to_gen {
            return false;
        }
        let Some(start) = self.entries.iter().position(|e| e.from_gen == from_gen) else {
            return false;
        };
        let mut expected = from_gen;
        for e in self.entries.iter().skip(start) {
            if e.from_gen != expected {
                return false;
            }
            expected = e.to_gen;
        }
        if expected != to_gen {
            return false;
        }
        for e in self.entries.iter().skip(start) {
            f(e);
        }
        true
    }
}

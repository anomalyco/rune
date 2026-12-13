//! Bounded LRU cache of detached flattened subtrees ([`ParkedSubtrees`]) owned by [`MemoCache`].
//!
//! Outgoing Taffy slots are retired normally in `LayoutEngine::finish_flatten` so
//! `CommitState::layout.live_count() == present_len` (zero parked Taffy nodes retained) holds at
//! every commit boundary. Before `finish_flatten` clears unvisited slots, eligible unmounted spans
//! are snapshotted into self-contained [`ParkedFlatSubtree`] records and spliced linearly into
//! `nodes`, `tables`, and `taffy` on a warm switch back to the same tab.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use super::*;

mod snapshot;
mod splice;

pub(in crate::runtime) use snapshot::stage_unmounted_for_park;
pub(super) use splice::{try_splice_parked_memo, try_splice_parked_sibling_range};

/// Maximum number of parked flattened subtrees retained across inactive tabs.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::runtime) const MAX_PARKED_SUBTREES: usize = 1_024;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(in crate::runtime) const MAX_PARKED_SUBTREES: usize = 16;

/// Upper bound on total nodes held across all parked flattened subtrees.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::runtime) const MAX_PARKED_NODES: usize = 65_536;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(in crate::runtime) const MAX_PARKED_NODES: usize = 16_384;

/// Upper bound on approximate Rust-heap backing bytes held across all parked flattened subtrees.
/// Paired with `MemoCache`'s `16 MiB` `COLD_MAX_BYTES` on native desktop (`4 MiB` combined on
/// mobile/web).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::runtime) const MAX_PARKED_BYTES: usize = 12 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(in crate::runtime) const MAX_PARKED_BYTES: usize = 2 << 20;

/// Minimum subtree node count worth parking (allows compact 4–9 node code/diff row memos to park).
pub(in crate::runtime) const MIN_PARK_LEN: usize = 4;

/// Sentinel Taffy slot written into parked nodes while detached from `CommitState::layout`.
pub(in crate::runtime) const PARKED_TAFFY_SENTINEL: SlotId = SlotId(u32::MAX);

/// Clock stamp of a parked flattened subtree for native `TrimUnused` age expiry.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ParkedAt {
    /// Parked during `apply` before stamping with `RuntimeCore::memo_cold_clock()`.
    Pending,
    /// Stamped with a finite `RuntimeCore::now_clock()` reading (seconds).
    At(f64),
    /// Explicitly stamped with a non-finite reading (`NaN`/`±inf`): never age-expires
    /// (still bounded by LRU cap, node cap, byte cap, and `rest()`/`clear()`).
    Unstamped,
}

impl ParkedAt {
    #[inline]
    fn from_clock(now_s: f64) -> Self {
        if now_s.is_finite() {
            Self::At(now_s)
        } else {
            Self::Unstamped
        }
    }
}

/// Cache key identifying a parked memo subtree or retained-sibling range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ParkedKey {
    Memo(u64),
    Sibling(SiblingSpanKey),
}

impl ParkedKey {
    #[inline]
    pub(crate) const fn built_id(self) -> u64 {
        match self {
            Self::Memo(id) => id,
            Self::Sibling(key) => key.built_id,
        }
    }

    #[inline]
    const fn flat_target(self) -> FlatTarget {
        match self {
            Self::Memo(id) => FlatTarget::Memo(id),
            Self::Sibling(key) => FlatTarget::Sibling(key),
        }
    }
}

/// Nested memo or sibling span contained strictly inside a parked outer subtree.
#[derive(Clone, Copy)]
struct NestedFlat {
    target: FlatTarget,
    offset: u32,
    len: u32,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
}

/// Self-contained detached snapshot of an unmounted flattened subtree.
pub(crate) struct ParkedFlatSubtree {
    pub(super) key: ParkedKey,
    pub(in crate::runtime) root_id: NodeId,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    text_epoch: u64,
    nodes: Box<[Node]>,
    styles: Box<[CompactStyle]>,
    measures: Box<[(u32, u64)]>,
    child_ends: Box<[u32]>,
    children: Box<[u32]>,
    motions: Box<[(u32, Spring)]>,
    hover_withins: Box<[(u32, (Anim, Anim))]>,
    nested_flats: Box<[NestedFlat]>,
    estimated_bytes: usize,
    parked_at: ParkedAt,
}

/// Bounded oldest-first LRU deck of parked flattened subtrees (newest at back) owned by
/// [`crate::memo::MemoCache`], reporting its Rust-heap bytes into `rune.runtime.memo.cold`.
pub(crate) struct ParkedSubtrees {
    entries: VecDeque<ParkedFlatSubtree>,
    total_nodes: usize,
    total_bytes: usize,
    lease: procwatch::Lease,
    #[cfg(test)]
    splices: std::cell::Cell<usize>,
    #[cfg(test)]
    max_bytes_override: Option<usize>,
}

impl Default for ParkedSubtrees {
    #[inline]
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            total_nodes: 0,
            total_bytes: 0,
            lease: procwatch::Lease::empty(crate::memo::cold_gauge()),
            #[cfg(test)]
            splices: std::cell::Cell::new(0),
            #[cfg(test)]
            max_bytes_override: None,
        }
    }
}

impl ParkedSubtrees {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    fn byte_budget(&self) -> usize {
        #[cfg(test)]
        if let Some(limit) = self.max_bytes_override {
            return limit;
        }
        MAX_PARKED_BYTES
    }

    #[inline]
    fn deck_bytes_for_cap(cap: usize) -> usize {
        cap.saturating_mul(size_of::<ParkedFlatSubtree>())
    }

    #[inline]
    fn projected_deck_bytes(&self, next_len: usize) -> usize {
        let cap = self.entries.capacity();
        let next_cap = if next_len <= cap {
            cap
        } else if cap == 0 {
            next_len.max(7)
        } else {
            cap.saturating_mul(2).max(next_len)
        };
        Self::deck_bytes_for_cap(next_cap)
    }

    #[inline]
    pub(crate) fn accounted_bytes(&self) -> usize {
        self.total_bytes
            .saturating_add(Self::deck_bytes_for_cap(self.entries.capacity()))
    }

    #[inline]
    fn sync_lease(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.accounted_bytes());
        } else if self.lease.bytes() != 0 {
            self.lease.set(0);
        }
    }

    /// Inserts `entry` at the back of the LRU deck, evicting oldest entries to enforce
    /// `MAX_PARKED_SUBTREES`, `MAX_PARKED_NODES`, and `MAX_PARKED_BYTES` (including deque
    /// backing capacity so `lease_bytes()` never exceeds `MAX_PARKED_BYTES`).
    pub(super) fn park(&mut self, entry: ParkedFlatSubtree) {
        let len = entry.nodes.len();
        let max_bytes = self.byte_budget();
        if !(MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&len)
            || entry.estimated_bytes.saturating_add(Self::deck_bytes_for_cap(1)) > max_bytes
        {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|e| e.key == entry.key)
            && let Some(old) = self.entries.remove(pos)
        {
            self.total_nodes = self.total_nodes.saturating_sub(old.nodes.len());
            self.total_bytes = self.total_bytes.saturating_sub(old.estimated_bytes);
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_PARKED_SUBTREES
                || self.total_nodes.saturating_add(len) > MAX_PARKED_NODES
                || self
                    .total_bytes
                    .saturating_add(entry.estimated_bytes)
                    .saturating_add(self.projected_deck_bytes(self.entries.len() + 1))
                    > max_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_nodes = self.total_nodes.saturating_sub(evicted.nodes.len());
                self.total_bytes = self.total_bytes.saturating_sub(evicted.estimated_bytes);
            }
        }
        if self.entries.is_empty()
            && entry
                .estimated_bytes
                .saturating_add(self.projected_deck_bytes(1))
                > max_bytes
        {
            self.entries.shrink_to_fit();
        }
        self.total_nodes = self.total_nodes.saturating_add(len);
        self.total_bytes = self.total_bytes.saturating_add(entry.estimated_bytes);
        self.entries.push_back(entry);
        // Guard against actual `VecDeque` growth exceeding the projected capacity.
        while self.entries.len() > 1 && self.accounted_bytes() > max_bytes {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_nodes = self.total_nodes.saturating_sub(evicted.nodes.len());
                self.total_bytes = self.total_bytes.saturating_sub(evicted.estimated_bytes);
            }
        }
        if self.accounted_bytes() > max_bytes {
            self.entries.shrink_to_fit();
        }
        if self.accounted_bytes() > max_bytes {
            if let Some(evicted) = self.entries.pop_back() {
                self.total_nodes = self.total_nodes.saturating_sub(evicted.nodes.len());
                self.total_bytes = self.total_bytes.saturating_sub(evicted.estimated_bytes);
            }
            self.entries.shrink_to_fit();
        }
        self.sync_lease();
    }

    /// Stamps newly parked (`ParkedAt::Pending`) entries with `now_s`. Already-stamped entries
    /// keep their original stamp. No-op on `wasm32`.
    #[inline]
    pub(super) fn stamp_pending(&mut self, now_s: f64) {
        if !self.entries.is_empty() {
            let stamp = ParkedAt::from_clock(now_s);
            for entry in &mut self.entries {
                if entry.parked_at == ParkedAt::Pending {
                    entry.parked_at = stamp;
                }
            }
        }
    }

    /// Expires parked subtrees aged `>= max_age_s` at `now_s` and shrinks slack deck capacity.
    pub(crate) fn trim_unused(&mut self, now_s: f64, max_age_s: f64) {
        if now_s.is_finite() && !self.entries.is_empty() {
            let (mut kept_nodes, mut kept_bytes) = (0usize, 0usize);
            self.entries.retain_mut(|e| match e.parked_at {
                ParkedAt::Pending => {
                    e.parked_at = ParkedAt::At(now_s);
                    kept_nodes += e.nodes.len();
                    kept_bytes = kept_bytes.saturating_add(e.estimated_bytes);
                    true
                }
                ParkedAt::Unstamped => {
                    kept_nodes += e.nodes.len();
                    kept_bytes = kept_bytes.saturating_add(e.estimated_bytes);
                    true
                }
                ParkedAt::At(t) => {
                    if crate::memo::MemoCache::cold_aged(t, now_s, max_age_s) {
                        false
                    } else {
                        kept_nodes += e.nodes.len();
                        kept_bytes = kept_bytes.saturating_add(e.estimated_bytes);
                        true
                    }
                }
            });
            self.total_nodes = kept_nodes;
            self.total_bytes = kept_bytes;
        }
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
        } else {
            let cap = self.entries.len().saturating_mul(2);
            if self.entries.capacity() > cap {
                self.entries.shrink_to(cap);
            }
        }
        self.sync_lease();
    }

    /// Drops parked subtrees whose owning `Built::id` is no longer kept by `MemoCache`.
    pub(crate) fn retain_built_ids(&mut self, keep: impl Fn(u64) -> bool) {
        if self.entries.is_empty() {
            return;
        }
        let (mut kept_nodes, mut kept_bytes) = (0usize, 0usize);
        self.entries.retain(|e| {
            let ok = keep(e.key.built_id());
            if ok {
                kept_nodes += e.nodes.len();
                kept_bytes = kept_bytes.saturating_add(e.estimated_bytes);
            }
            ok
        });
        self.total_nodes = kept_nodes;
        self.total_bytes = kept_bytes;
        self.sync_lease();
    }

    /// Removes entries that just became live again in `flattened` or `flattened_siblings` so a
    /// remounted subtree is never held in both live `TreeState::nodes` and `ParkedSubtrees`.
    pub(super) fn remove_live(
        &mut self,
        flattened: &HashMap<u64, FlattenedMemo>,
        siblings: &HashMap<SiblingSpanKey, FlattenedMemo>,
    ) {
        if self.entries.is_empty() {
            return;
        }
        let (mut kept_nodes, mut kept_bytes) = (0usize, 0usize);
        self.entries.retain(|e| {
            let live = match e.key {
                ParkedKey::Memo(id) => flattened.contains_key(&id),
                ParkedKey::Sibling(key) => siblings.contains_key(&key),
            };
            if !live {
                kept_nodes += e.nodes.len();
                kept_bytes = kept_bytes.saturating_add(e.estimated_bytes);
            }
            !live
        });
        self.total_nodes = kept_nodes;
        self.total_bytes = kept_bytes;
        self.sync_lease();
    }

    /// Drops all parked subtrees and releases backing storage and gauge bytes immediately.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_nodes = 0;
        self.total_bytes = 0;
        self.lease.set(0);
    }

    #[inline]
    fn get(&self, key: ParkedKey) -> Option<&ParkedFlatSubtree> {
        self.entries.iter().rev().find(|e| e.key == key)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn total_nodes(&self) -> usize {
        self.total_nodes
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    pub(crate) fn lease_bytes(&self) -> usize {
        self.lease.bytes()
    }

    #[cfg(test)]
    pub(crate) fn splice_count(&self) -> usize {
        self.splices.get()
    }

    #[cfg(test)]
    pub(crate) fn set_max_bytes_for_test(&mut self, limit: Option<usize>) {
        self.max_bytes_override = limit;
    }

    #[cfg(test)]
    pub(crate) fn all_taffy_sentinels(&self) -> bool {
        self.entries
            .iter()
            .all(|e| e.nodes.iter().all(|n| n.taffy == PARKED_TAFFY_SENTINEL))
    }

    #[cfg(test)]
    pub(crate) fn retained_text_layout_count(&self) -> usize {
        self.entries
            .iter()
            .flat_map(|e| e.nodes.iter())
            .filter(|n| n.text_layout().is_some())
            .count()
    }
}

#[cfg(test)]
#[path = "parked_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "parked_row_tests.rs"]
mod row_tests;

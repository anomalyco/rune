//! Bounded LRU cache of detached flattened subtrees ([`ParkedSubtrees`]) owned by [`MemoCache`].
//!
//! Outgoing Taffy slots are retired normally in `LayoutEngine::finish_flatten` so
//! `CommitState::layout.live_count() == present_len` (zero parked Taffy nodes retained) holds at
//! every commit boundary. Before `finish_flatten` clears unvisited slots, eligible unmounted spans
//! are snapshotted into immutable `Arc<ParkedFlatCore>` records (preserving `NodeId`s and warm
//! `CompactCache` / `box_rect` / `inset` / `LayoutId` keys without pinning `Rc<Layout<Ink>>`) and
//! spliced linearly back into `nodes`, `tables`, and `taffy` on a warm switch back to the same tab.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use super::*;

mod snapshot;
mod splice;

pub(in crate::runtime) use snapshot::stage_unmounted_for_park;
pub(super) use splice::{
    try_splice_parked_list, try_splice_parked_memo, try_splice_parked_sibling_range,
};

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

/// Cache key identifying a parked memo subtree, virtual list, or retained-sibling range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ParkedKey {
    Memo(u64),
    List(u64),
    Sibling(SiblingSpanKey),
}

impl ParkedKey {
    #[inline]
    pub(crate) const fn built_id(self) -> Option<u64> {
        match self {
            Self::Memo(id) => Some(id),
            Self::List(_) => None,
            Self::Sibling(key) => Some(key.built_id),
        }
    }

    #[inline]
    const fn flat_target(self) -> FlatTarget {
        match self {
            Self::Memo(id) => FlatTarget::Memo(id),
            Self::List(id) => FlatTarget::List(id),
            Self::Sibling(key) => FlatTarget::Sibling(key),
        }
    }
}

/// Nested memo, virtual list, or sibling span contained strictly inside a parked outer subtree.
#[derive(Clone, Copy)]
struct NestedFlat {
    target: FlatTarget,
    offset: u32,
    len: u32,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
}

/// Snapshot of one `virtual_rows` list inside a parked subtree, validated fail-closed on warm
/// return before skipping `expand_memo()` / `build_row()`.
pub(crate) struct ParkedVirtualMeta {
    pub(crate) path: Box<str>,
    pub(crate) mounted: crate::el::virtual_list::Mounted,
    pub(crate) row_reads: crate::memo::Reads,
    pub(crate) group_path: Option<Box<str>>,
    pub(crate) scroll_path: Box<str>,
    pub(crate) horizontal: bool,
    pub(crate) grid_cols: usize,
    pub(crate) measured_env: crate::el::virtual_list::VirtualParkEnv,
    pub(crate) selection_scope: crate::runtime::selectable::virtual_selection::Scope,
}

impl ParkedVirtualMeta {
    #[inline]
    pub(super) fn estimated_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.path.len())
            .saturating_add(self.scroll_path.len())
            .saturating_add(self.group_path.as_ref().map_or(0, |g| g.len()))
            .saturating_add(
                self.selection_scope
                    .group_path
                    .as_ref()
                    .map_or(0, String::capacity),
            )
    }
}

/// Warm Taffy layout & text-key snapshot captured alongside a [`ParkedFlatCore`].
/// Holds zero `Rc<Layout<Ink>>` references (only `u64` `LayoutId`s) and zero Taffy overflow slab
/// handles so `TextSystem::trim_unused` and `LayoutStore::finish_flatten` are never pinned.
pub(super) struct ParkedLayoutSnap {
    pub(super) slots: Box<[rune_taffy::ParkedSlotLayout]>,
    pub(super) locals: Box<[MRect]>,
    pub(super) text_keys: Box<[(u32, u64)]>,
}

impl ParkedLayoutSnap {
    #[inline]
    pub(super) fn estimated_bytes(&self) -> usize {
        self.slots
            .len()
            .saturating_mul(size_of::<rune_taffy::ParkedSlotLayout>())
            .saturating_add(self.locals.len().saturating_mul(size_of::<MRect>()))
            .saturating_add(self.text_keys.len().saturating_mul(size_of::<(u32, u64)>()))
    }
}

/// Immutable detached payload of a parked flattened subtree, shared via `Arc` across clean
/// mount/unmount cycles so repeat tab departures skip re-cloning and byte-estimation.
pub(crate) struct ParkedFlatCore {
    pub(super) key: ParkedKey,
    pub(in crate::runtime) root_id: NodeId,
    pub(super) inherited: InheritedFlatten,
    pub(super) hover_within: Option<(Anim, Anim)>,
    pub(super) text_epoch: u64,
    pub(super) scale_bits: u32,
    pub(super) has_pixel_aspect: bool,
    pub(super) has_pixels: bool,
    pub(super) nodes: Box<[Node]>,
    pub(super) styles: Box<[CompactStyle]>,
    pub(super) layout_snap: Option<ParkedLayoutSnap>,
    pub(super) measures: Box<[(u32, u64)]>,
    pub(super) child_ends: Box<[u32]>,
    pub(super) children: Box<[u32]>,
    pub(super) motions: Box<[(u32, Spring)]>,
    pub(super) hover_withins: Box<[(u32, (Anim, Anim))]>,
    pub(super) nested_flats: Box<[NestedFlat]>,
    pub(super) virtuals: Arc<[ParkedVirtualMeta]>,
    pub(super) estimated_bytes: usize,
}

/// Cold parked entry in [`ParkedSubtrees`] (or staged in `MemoCache::park_staging`), sharing its
/// immutable payload via [`Arc<ParkedFlatCore>`].
#[derive(Clone)]
pub(crate) struct ParkedFlatSubtree {
    pub(in crate::runtime) root_id: NodeId,
    pub(super) core: Arc<ParkedFlatCore>,
    parked_at: ParkedAt,
    pub(super) path_ids_resident: bool,
}

impl ParkedFlatSubtree {
    #[inline]
    pub(super) fn new_pending(core: Arc<ParkedFlatCore>) -> Self {
        let root_id = core.root_id;
        Self {
            root_id,
            core,
            parked_at: ParkedAt::Pending,
            path_ids_resident: true,
        }
    }
}

/// Bounded oldest-first LRU deck of parked flattened subtrees (newest at back) owned by
/// [`crate::memo::MemoCache`], reporting its Rust-heap bytes into `rune.runtime.memo.cold`.
pub(crate) struct ParkedSubtrees {
    entries: VecDeque<ParkedFlatSubtree>,
    /// Immutable cores of recently-spliced subtrees kept while live so clean re-departures
    /// reuse `Arc::clone(&core)` in O(1) without re-cloning nodes or re-estimating bytes.
    live_cores: HashMap<ParkedKey, Arc<ParkedFlatCore>>,
    /// Reference-counted set of `NodeId`s held by cold `entries` for O(1) `prune_path_ids` checks.
    parked_ids: HashMap<NodeId, u32>,
    total_nodes: usize,
    total_bytes: usize,
    live_core_bytes: usize,
    lease: procwatch::Lease,
    #[cfg(test)]
    splices: std::cell::Cell<usize>,
    #[cfg(test)]
    core_reuses: std::cell::Cell<usize>,
    #[cfg(test)]
    max_bytes_override: Option<usize>,
}

impl Default for ParkedSubtrees {
    #[inline]
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            live_cores: HashMap::default(),
            parked_ids: HashMap::default(),
            total_nodes: 0,
            total_bytes: 0,
            live_core_bytes: 0,
            lease: procwatch::Lease::empty(crate::memo::cold_gauge()),
            #[cfg(test)]
            splices: std::cell::Cell::new(0),
            #[cfg(test)]
            core_reuses: std::cell::Cell::new(0),
            #[cfg(test)]
            max_bytes_override: None,
        }
    }
}

impl ParkedSubtrees {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.live_cores.is_empty()
    }

    #[inline]
    pub(crate) fn parked_id_count(&self) -> usize {
        self.parked_ids.len()
    }

    #[inline]
    pub(crate) fn contains_node_id(&self, id: NodeId) -> bool {
        self.parked_ids.contains_key(&id)
    }

    /// Notes that `tree.path_ids` pruned parked entries (e.g. during `rest()` or `trim_unused()`),
    /// so any surviving parked subtree will re-verify and re-register its `path_ids` on splice.
    #[inline]
    pub(crate) fn mark_path_ids_pruned(&mut self) {
        for e in &mut self.entries {
            e.path_ids_resident = false;
        }
    }

    #[inline]
    pub(crate) fn has_pixels(&self) -> bool {
        self.entries.iter().any(|e| e.core.has_pixels)
            || self.live_cores.values().any(|c| c.has_pixels)
    }

    /// Returns the snapshotted virtual-list metadata for a parked memo or list key, if present.
    #[inline]
    pub(crate) fn virtuals_for(&self, key: ParkedKey) -> Option<Arc<[ParkedVirtualMeta]>> {
        let entry = self.get(key)?;
        (!entry.core.virtuals.is_empty()).then(|| Arc::clone(&entry.core.virtuals))
    }

    #[inline]
    pub(super) fn live_core(&self, key: ParkedKey) -> Option<&Arc<ParkedFlatCore>> {
        self.live_cores.get(&key)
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
    fn ids_table_bytes(&self) -> usize {
        self.parked_ids
            .capacity()
            .saturating_mul(size_of::<(NodeId, u32)>() + 1)
    }

    #[inline]
    fn live_table_bytes(&self) -> usize {
        self.live_cores
            .capacity()
            .saturating_mul(size_of::<(ParkedKey, Arc<ParkedFlatCore>)>() + 1)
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
            .saturating_add(self.live_core_bytes)
            .saturating_add(Self::deck_bytes_for_cap(self.entries.capacity()))
            .saturating_add(self.ids_table_bytes())
            .saturating_add(self.live_table_bytes())
    }

    #[inline]
    fn add_parked_ids(&mut self, core: &ParkedFlatCore) {
        for n in core.nodes.iter() {
            if n.id != NodeId(0) {
                *self.parked_ids.entry(n.id).or_insert(0) += 1;
            }
        }
    }

    #[inline]
    fn remove_parked_ids(&mut self, core: &ParkedFlatCore) {
        for n in core.nodes.iter() {
            if n.id != NodeId(0)
                && let std::collections::hash_map::Entry::Occupied(mut occ) =
                    self.parked_ids.entry(n.id)
            {
                let count = occ.get_mut();
                if *count <= 1 {
                    occ.remove();
                } else {
                    *count -= 1;
                }
            }
        }
    }

    #[inline]
    fn shrink_aux_tables(&mut self) {
        if self.parked_ids.is_empty() {
            if self.parked_ids.capacity() > 0 {
                self.parked_ids.shrink_to_fit();
            }
        } else {
            let cap = self.parked_ids.len().saturating_mul(2);
            if self.parked_ids.capacity() > cap {
                self.parked_ids.shrink_to(cap);
            }
        }
        if self.live_cores.is_empty() {
            if self.live_cores.capacity() > 0 {
                self.live_cores.shrink_to_fit();
            }
        } else {
            let cap = self.live_cores.len().saturating_mul(2);
            if self.live_cores.capacity() > cap {
                self.live_cores.shrink_to(cap);
            }
        }
    }

    #[inline]
    fn clear_live_cores(&mut self) {
        self.live_cores.clear();
        self.live_cores.shrink_to_fit();
        self.live_core_bytes = 0;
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
    /// `MAX_PARKED_SUBTREES`, `MAX_PARKED_NODES`, and `MAX_PARKED_BYTES` (including deque and
    /// index backing capacity so `lease_bytes()` never exceeds `MAX_PARKED_BYTES`).
    pub(super) fn park(&mut self, entry: ParkedFlatSubtree) {
        let len = entry.core.nodes.len();
        let entry_bytes = entry.core.estimated_bytes;
        let max_bytes = self.byte_budget();
        if !(MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&len)
            || entry_bytes.saturating_add(Self::deck_bytes_for_cap(1)) > max_bytes
        {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|e| e.core.key == entry.core.key)
            && let Some(old) = self.entries.remove(pos)
        {
            self.total_nodes = self.total_nodes.saturating_sub(old.core.nodes.len());
            self.total_bytes = self.total_bytes.saturating_sub(old.core.estimated_bytes);
            self.remove_parked_ids(&old.core);
        }
        if !self.live_cores.is_empty()
            && self
                .total_bytes
                .saturating_add(self.live_core_bytes)
                .saturating_add(entry_bytes)
                .saturating_add(self.projected_deck_bytes(self.entries.len() + 1))
                .saturating_add(self.ids_table_bytes())
                .saturating_add(self.live_table_bytes())
                > max_bytes
        {
            self.clear_live_cores();
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_PARKED_SUBTREES
                || self.total_nodes.saturating_add(len) > MAX_PARKED_NODES
                || self
                    .total_bytes
                    .saturating_add(self.live_core_bytes)
                    .saturating_add(entry_bytes)
                    .saturating_add(self.projected_deck_bytes(self.entries.len() + 1))
                    .saturating_add(self.ids_table_bytes())
                    .saturating_add(self.live_table_bytes())
                    > max_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_nodes = self.total_nodes.saturating_sub(evicted.core.nodes.len());
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(evicted.core.estimated_bytes);
                self.remove_parked_ids(&evicted.core);
            }
        }
        if self.entries.is_empty()
            && entry_bytes
                .saturating_add(self.projected_deck_bytes(1))
                .saturating_add(self.ids_table_bytes())
                > max_bytes
        {
            self.entries.shrink_to_fit();
            self.parked_ids.shrink_to_fit();
        }
        self.total_nodes = self.total_nodes.saturating_add(len);
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.add_parked_ids(&entry.core);
        self.entries.push_back(entry);
        // Guard against actual `VecDeque` / `HashMap` growth exceeding the projected capacity.
        if self.accounted_bytes() > max_bytes && !self.live_cores.is_empty() {
            self.clear_live_cores();
        }
        while self.entries.len() > 1 && self.accounted_bytes() > max_bytes {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_nodes = self.total_nodes.saturating_sub(evicted.core.nodes.len());
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(evicted.core.estimated_bytes);
                self.remove_parked_ids(&evicted.core);
            }
        }
        if self.accounted_bytes() > max_bytes {
            self.entries.shrink_to_fit();
            self.shrink_aux_tables();
        }
        if self.accounted_bytes() > max_bytes {
            if let Some(evicted) = self.entries.pop_back() {
                self.total_nodes = self.total_nodes.saturating_sub(evicted.core.nodes.len());
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(evicted.core.estimated_bytes);
                self.remove_parked_ids(&evicted.core);
            }
            self.entries.shrink_to_fit();
            self.shrink_aux_tables();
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

    /// Expires parked subtrees aged `>= max_age_s` at `now_s`, drops live-core reuse handles, and
    /// shrinks slack deck and index capacity.
    pub(crate) fn trim_unused(&mut self, now_s: f64, max_age_s: f64) {
        if !self.live_cores.is_empty() {
            self.clear_live_cores();
        }
        if now_s.is_finite() && !self.entries.is_empty() {
            let (mut kept_nodes, mut kept_bytes) = (0usize, 0usize);
            let mut expired = Vec::new();
            self.entries.retain_mut(|e| match e.parked_at {
                ParkedAt::Pending => {
                    e.parked_at = ParkedAt::At(now_s);
                    kept_nodes += e.core.nodes.len();
                    kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
                    true
                }
                ParkedAt::Unstamped => {
                    kept_nodes += e.core.nodes.len();
                    kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
                    true
                }
                ParkedAt::At(t) => {
                    if crate::memo::MemoCache::cold_aged(t, now_s, max_age_s) {
                        expired.push(Arc::clone(&e.core));
                        false
                    } else {
                        kept_nodes += e.core.nodes.len();
                        kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
                        true
                    }
                }
            });
            for core in expired {
                self.remove_parked_ids(&core);
            }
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
        self.shrink_aux_tables();
        self.sync_lease();
    }

    /// Drops parked subtrees whose owning `Built::id` is no longer kept by `MemoCache`.
    pub(crate) fn retain_built_ids(&mut self, keep: impl Fn(u64) -> bool) {
        if self.entries.is_empty() && self.live_cores.is_empty() {
            return;
        }
        let (mut kept_nodes, mut kept_bytes) = (0usize, 0usize);
        let mut dropped = Vec::new();
        self.entries.retain(|e| {
            let ok = e.core.key.built_id().is_none_or(&keep);
            if ok {
                kept_nodes += e.core.nodes.len();
                kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
            } else {
                dropped.push(Arc::clone(&e.core));
            }
            ok
        });
        for core in dropped {
            self.remove_parked_ids(&core);
        }
        self.total_nodes = kept_nodes;
        self.total_bytes = kept_bytes;
        let mut kept_live_bytes = 0usize;
        self.live_cores.retain(|key, core| {
            let ok = key.built_id().is_none_or(&keep);
            if ok {
                kept_live_bytes = kept_live_bytes.saturating_add(core.estimated_bytes);
            }
            ok
        });
        self.live_core_bytes = kept_live_bytes;
        self.shrink_aux_tables();
        self.sync_lease();
    }

    /// Moves cold parked entries that just became live in `flattened`, `flattened_lists`, or
    /// `flattened_siblings` out of `entries` and into `live_cores` so clean re-departures reuse
    /// `Arc<ParkedFlatCore>` in O(1), while dropping `live_cores` that are no longer live.
    pub(super) fn remove_live(
        &mut self,
        flattened: &HashMap<u64, FlattenedMemo>,
        lists: &HashMap<u64, FlattenedMemo>,
        siblings: &HashMap<SiblingSpanKey, FlattenedMemo>,
    ) {
        if self.entries.is_empty() && self.live_cores.is_empty() {
            return;
        }
        let is_live = |key: ParkedKey| match key {
            ParkedKey::Memo(id) => flattened.contains_key(&id),
            ParkedKey::List(id) => lists.contains_key(&id),
            ParkedKey::Sibling(k) => siblings.contains_key(&k),
        };
        if !self.live_cores.is_empty() {
            let mut kept_live = 0usize;
            self.live_cores.retain(|&k, core| {
                let live = is_live(k);
                if live {
                    kept_live = kept_live.saturating_add(core.estimated_bytes);
                }
                live
            });
            self.live_core_bytes = kept_live;
        }
        if !self.entries.is_empty() {
            let (mut kept_nodes, mut kept_bytes) = (0usize, 0usize);
            let mut promoted = Vec::new();
            self.entries.retain(|e| {
                let live = is_live(e.core.key);
                if live {
                    promoted.push(Arc::clone(&e.core));
                } else {
                    kept_nodes += e.core.nodes.len();
                    kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
                }
                !live
            });
            self.total_nodes = kept_nodes;
            self.total_bytes = kept_bytes;
            let max_bytes = self.byte_budget();
            for core in promoted {
                self.remove_parked_ids(&core);
                let key = core.key;
                let bytes = core.estimated_bytes;
                if self.live_cores.len() < MAX_PARKED_SUBTREES
                    && !self.live_cores.contains_key(&key)
                    && self.accounted_bytes().saturating_add(bytes) <= max_bytes
                {
                    self.live_core_bytes = self.live_core_bytes.saturating_add(bytes);
                    self.live_cores.insert(key, core);
                }
            }
        }
        self.shrink_aux_tables();
        self.sync_lease();
    }

    /// Drops all parked subtrees and live reuse cores and releases backing storage immediately.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.live_cores.clear();
        self.live_cores.shrink_to_fit();
        self.parked_ids.clear();
        self.parked_ids.shrink_to_fit();
        self.total_nodes = 0;
        self.total_bytes = 0;
        self.live_core_bytes = 0;
        self.lease.set(0);
    }

    #[inline]
    fn get(&self, key: ParkedKey) -> Option<&ParkedFlatSubtree> {
        self.entries.iter().rev().find(|e| e.core.key == key)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn live_core_len(&self) -> usize {
        self.live_cores.len()
    }

    #[cfg(test)]
    pub(crate) fn core_reuse_count(&self) -> usize {
        self.core_reuses.get()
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
            .all(|e| e.core.nodes.iter().all(|n| n.taffy == PARKED_TAFFY_SENTINEL))
    }

    #[cfg(test)]
    pub(crate) fn parked_text_key_count(&self) -> usize {
        self.entries
            .iter()
            .filter_map(|e| e.core.layout_snap.as_ref())
            .map(|s| s.text_keys.len())
            .sum()
    }

    #[cfg(test)]
    pub(crate) fn retained_text_layout_count(&self) -> usize {
        self.entries
            .iter()
            .flat_map(|e| e.core.nodes.iter())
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

#[cfg(test)]
#[path = "parked_warm_tests.rs"]
mod warm_tests;
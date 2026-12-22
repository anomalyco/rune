//! Persistent compressed-sparse-row (CSR) key/path and subtree-span cache backing
//! [`super::Relations`].

use rune_core::fx::FxHashMap;

use super::NodeIx;
use super::super::tree::cache::OVERSIZED_FLOOR;
use super::super::tree::cache::hash::{cap_vec, clear_cap, is_hash_oversized, target_cap, vec_bytes};
use super::super::tree::hash_str;
use crate::runtime::semantic::SemanticView;

/// `selector` and each suffix of it after a `/`: the literal `Node::key` values that
/// [`crate::flight::selects`] can match for `selector`.
fn tails(selector: &str) -> impl Iterator<Item = &str> {
    std::iter::once(selector).chain(
        selector
            .match_indices('/')
            .map(|(at, _)| &selector[at + 1..]),
    )
}

/// Exact tree and scene-presence stamp guarding [`KeyIndexCache`] reuse on a single runtime.
/// `presence_gen` advances on every `Scene` insert, unmount/removal, and `Present`/`Entering`/
/// `Exiting` phase transition, preventing stale hits when `exiting` or `unmounted` sets change
/// without advancing `nodes_gen` or changing `exiting_len`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct KeyIndexStamp {
    commits: u64,
    nodes_gen: u64,
    presence_gen: u64,
    nodes_len: usize,
    slot_cap: usize,
    present_count: usize,
    exiting_len: usize,
    nodes_ptr: usize,
}

impl KeyIndexStamp {
    #[inline]
    fn of(view: SemanticView<'_>) -> Self {
        Self {
            commits: view.commits(),
            nodes_gen: view.nodes_gen(),
            presence_gen: view.presence_gen(),
            nodes_len: view.live_len(),
            slot_cap: view.slot_cap(),
            present_count: view.present_count(),
            exiting_len: view.exiting_len(),
            nodes_ptr: view.storage_ptr(),
        }
    }
}

/// Persistent CSR key/path and subtree-span index cache owned by `A11yTree`.
///
/// Reuses all backing allocations across updates, skips rebuilding entirely when
/// [`KeyIndexStamp`] matches, and packs per-hash node-index buckets contiguously into `entries` /
/// `path_entries` (eliminating per-key heap `Vec` allocations).
#[derive(Default)]
#[doc(hidden)] pub struct KeyIndexCache {
    stamp: Option<KeyIndexStamp>,
    /// For each node `s`, exclusive end of its contiguous pre-order subtree over the present
    /// live tree. Stops at the first trailing node whose parent was already closed on the
    /// pre-order stack (such as an exiting tail whose `parent` points back into an earlier
    /// branch), relying on trailing non-contiguous nodes being exiting or unmounted and therefore
    /// excluded from `by_key` and `by_path`.
    pub(super) ends: Vec<u32>,
    /// Allocated only when DFS order diverges from slot indices (sparse/non-identity).
    slot_to_dfs: Vec<u32>,
    /// Allocated only when DFS order diverges from slot indices (sparse/non-identity).
    dfs_to_slot: Vec<u32>,
    /// True when node `i` or any of its ancestors is absent from the live scene.
    unmounted: Vec<bool>,
    /// Populated when `view.has_exiting()` is true: true when `i` or any ancestor is exiting.
    exiting: Vec<bool>,
    /// Reusable pre-order ancestor stack for computing `ends`.
    open: Vec<u32>,
    /// Reusable `(hash, node_idx)` sort buffer for constructing CSR spans.
    pairs_scratch: Vec<(u64, u32)>,
    /// Contiguous ascending node indices addressed by `(start, len)` spans in `by_key`.
    entries: Vec<u32>,
    /// `hash_str(key)` -> `(start, len)` slice into `entries`.
    by_key: FxHashMap<u64, (u32, u32)>,
    paths_built: bool,
    /// Contiguous ascending node indices addressed by `(start, len)` spans in `by_path`.
    path_entries: Vec<u32>,
    /// Lazily populated `hash_str(path)` -> `(start, len)` slice into `path_entries`, built only
    /// when a selector can match an unkeyed/escaped/multi-segment full `Node::path`.
    by_path: FxHashMap<u64, (u32, u32)>,
    /// Memoized fallback answers from `SemanticView::live_named(key)` for slash selectors
    /// containing an unkeyed (`#n`), escaped (`#!...`), or empty segment.
    slash_live: FxHashMap<String, Option<NodeIx>>,
    slash_live_bytes: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    build_count: u64,
}

impl KeyIndexCache {
    #[inline]
    #[doc(hidden)] pub fn invalidate(&mut self) {
        self.stamp = None;
        self.paths_built = false;
    }

    #[inline(always)]
    pub(super) fn dfs_of(&self, slot: usize) -> Option<usize> {
        if self.slot_to_dfs.is_empty() {
            (slot < self.ends.len()).then_some(slot)
        } else {
            let raw = *self.slot_to_dfs.get(slot)?;
            (raw != crate::dirty::UNMAPPED).then_some(raw as usize)
        }
    }

    #[inline(always)]
    fn slot_of(&self, dfs: usize) -> usize {
        if self.dfs_to_slot.is_empty() {
            dfs
        } else {
            self.dfs_to_slot[dfs] as usize
        }
    }

    #[inline(always)]
    fn dfs_len(&self) -> usize {
        if self.dfs_to_slot.is_empty() {
            self.stamp.map_or(0, |s| s.nodes_len)
        } else {
            self.dfs_to_slot.len()
        }
    }

    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        vec_bytes(&self.ends)
            + vec_bytes(&self.slot_to_dfs)
            + vec_bytes(&self.dfs_to_slot)
            + vec_bytes(&self.unmounted)
            + vec_bytes(&self.exiting)
            + vec_bytes(&self.open)
            + vec_bytes(&self.pairs_scratch)
            + vec_bytes(&self.entries)
            + self.by_key.capacity().saturating_mul(std::mem::size_of::<(u64, (u32, u32))>())
            + vec_bytes(&self.path_entries)
            + self.by_path.capacity().saturating_mul(std::mem::size_of::<(u64, (u32, u32))>())
            + self
                .slash_live
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, Option<NodeIx>)>())
            + self.slash_live_bytes
    }

    #[inline]
    fn is_stale(&self, live_nodes: usize, live_nodes_gen: u64) -> bool {
        self.stamp
            .is_none_or(|s| s.nodes_len != live_nodes || s.nodes_gen != live_nodes_gen)
    }

    #[inline]
    pub(crate) fn is_oversized(&self, live_nodes: usize, live_nodes_gen: u64) -> bool {
        let n_thresh = live_nodes.saturating_mul(2).max(OVERSIZED_FLOOR);
        let sl_live = if self.is_stale(live_nodes, live_nodes_gen) { 0 } else { self.slash_live.len() };
        self.ends.capacity() > n_thresh
            || self.slot_to_dfs.capacity() > n_thresh
            || self.dfs_to_slot.capacity() > n_thresh
            || self.unmounted.capacity() > n_thresh
            || self.exiting.capacity() > n_thresh
            || self.open.capacity() > n_thresh
            || self.pairs_scratch.capacity() > n_thresh
            || self.entries.capacity() > n_thresh
            || is_hash_oversized(self.by_key.capacity(), live_nodes, 64)
            || self.path_entries.capacity() > n_thresh
            || is_hash_oversized(self.by_path.capacity(), live_nodes, 64)
            || is_hash_oversized(self.slash_live.capacity(), sl_live, 32)
    }

    pub(crate) fn shrink_oversized(&mut self, live_nodes: usize, live_nodes_gen: u64) {
        let n_cap = target_cap(live_nodes, 64);
        if self.is_stale(live_nodes, live_nodes_gen) {
            self.invalidate();
            clear_cap(&mut self.ends, n_cap);
            clear_cap(&mut self.slot_to_dfs, n_cap);
            clear_cap(&mut self.dfs_to_slot, n_cap);
            clear_cap(&mut self.unmounted, n_cap);
            clear_cap(&mut self.exiting, n_cap);
            clear_cap(&mut self.entries, n_cap);
            clear_cap(&mut self.path_entries, n_cap);
            self.by_key.clear();
            self.by_path.clear();
            self.slash_live.clear();
            self.slash_live_bytes = 0;
        } else {
            cap_vec(&mut self.ends, n_cap);
            cap_vec(&mut self.slot_to_dfs, n_cap);
            cap_vec(&mut self.dfs_to_slot, n_cap);
            cap_vec(&mut self.unmounted, n_cap);
            cap_vec(&mut self.exiting, n_cap);
            cap_vec(&mut self.entries, n_cap);
            cap_vec(&mut self.path_entries, n_cap);
        }
        clear_cap(&mut self.open, n_cap.min(32));
        clear_cap(&mut self.pairs_scratch, n_cap);
        let m_usable = crate::runtime::hash_usable_cap(n_cap);
        if self.by_key.capacity() > m_usable {
            self.by_key.shrink_to(n_cap);
        }
        if self.by_path.capacity() > m_usable {
            self.by_path.shrink_to(n_cap);
        }
        let sl_cap = target_cap(self.slash_live.len(), 32);
        if self.slash_live.capacity() > crate::runtime::hash_usable_cap(sl_cap) {
            self.slash_live.shrink_to(sl_cap);
        }
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        self.invalidate();
        clear_cap(&mut self.ends, 0);
        clear_cap(&mut self.slot_to_dfs, 0);
        clear_cap(&mut self.dfs_to_slot, 0);
        clear_cap(&mut self.unmounted, 0);
        clear_cap(&mut self.exiting, 0);
        clear_cap(&mut self.open, 0);
        clear_cap(&mut self.pairs_scratch, 0);
        clear_cap(&mut self.entries, 0);
        self.by_key.clear();
        if self.by_key.capacity() > 0 {
            self.by_key.shrink_to(0);
        }
        clear_cap(&mut self.path_entries, 0);
        self.by_path.clear();
        if self.by_path.capacity() > 0 {
            self.by_path.shrink_to(0);
        }
        self.slash_live.clear();
        self.slash_live_bytes = 0;
        if self.slash_live.capacity() > 0 {
            self.slash_live.shrink_to(0);
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn build_count(&self) -> u64 {
        self.build_count
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn is_cached(&self) -> bool {
        self.stamp.is_some()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn capacities(&self) -> [usize; 10] {
        [
            self.ends.capacity(),
            self.unmounted.capacity(),
            self.exiting.capacity(),
            self.open.capacity(),
            self.pairs_scratch.capacity(),
            self.entries.capacity(),
            self.by_key.capacity(),
            self.path_entries.capacity(),
            self.by_path.capacity(),
            self.slash_live.capacity(),
        ]
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn slash_live_string_bytes(&self) -> usize {
        self.slash_live_bytes
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn slash_live_bytes_exact(&self) -> bool {
        self.slash_live.keys().map(String::capacity).sum::<usize>() == self.slash_live_bytes
    }

    pub(super) fn ensure(&mut self, view: SemanticView<'_>) -> bool {
        let stamp = KeyIndexStamp::of(view);
        if self.stamp == Some(stamp) {
            return false;
        }
        self.rebuild(view, stamp);
        true
    }

    fn rebuild(&mut self, view: SemanticView<'_>, stamp: KeyIndexStamp) {
        let slot_cap = view.slot_cap();
        let n_nodes = view.live_len();
        let cap_u32 = u32::try_from(slot_cap).expect("a11y tree exceeds u32::MAX nodes");
        self.ends.clear();
        self.ends.reserve(slot_cap);
        self.ends.extend(1..=cap_u32);
        self.slot_to_dfs.clear();
        self.dfs_to_slot.clear();
        let mut identity = slot_cap == n_nodes;
        if !identity && slot_cap > 0 {
            self.slot_to_dfs.resize(slot_cap, crate::dirty::UNMAPPED);
            self.dfs_to_slot.reserve(n_nodes);
        }
        let mut dfs = 0u32;
        self.open.clear();
        let has_exiting = view.has_exiting();
        self.exiting.clear();
        if has_exiting {
            self.exiting.resize(slot_cap, false);
        }
        self.unmounted.clear();
        self.unmounted.resize(slot_cap, false);
        self.pairs_scratch.clear();
        crate::a11y::for_each_preorder_all(view, |i| {
            if identity && i as u32 != dfs {
                identity = false;
                self.slot_to_dfs.resize(slot_cap, crate::dirty::UNMAPPED);
                self.dfs_to_slot.reserve(n_nodes);
                for k in 0..dfs {
                    self.slot_to_dfs[k as usize] = k;
                    self.dfs_to_slot.push(k);
                }
            }
            if !identity {
                self.slot_to_dfs[i] = dfs;
                self.dfs_to_slot.push(i as u32);
                self.ends[i] = dfs + 1;
            }
            let n = view.node(i);
            let parent = n.parent();
            let is_exit =
                has_exiting && (view.is_exiting(n.id) || parent.is_some_and(|p| self.exiting[p]));
            if is_exit {
                self.exiting[i] = true;
            }
            let is_unmounted =
                !view.scene_contains(n.id) || parent.is_some_and(|p| self.unmounted[p]);
            if is_unmounted {
                self.unmounted[i] = true;
            }
            let parent_u32 = parent.map(|p| p as u32);
            while self.open.last().is_some_and(|&a| Some(a) != parent_u32) {
                if let Some(done) = self.open.pop() {
                    self.ends[done as usize] = dfs;
                }
            }
            // Trailing nodes whose `parent` was already closed (exiting subtrees after present
            // nodes) drain `open` above so `ends[]` stops at the tail boundary; leaving them
            // unopened prevents stretching live sibling spans.
            if parent_u32.is_none() || self.open.last() == parent_u32.as_ref() {
                self.open.push(i as u32);
            }
            if !is_exit
                && !is_unmounted
                && let Some(key) = n.key.as_deref()
            {
                self.pairs_scratch.push((hash_str(key), dfs));
            }
            dfs += 1;
        });
        for done in self.open.drain(..) {
            self.ends[done as usize] = dfs;
        }
        build_csr(&mut self.pairs_scratch, &mut self.entries, &mut self.by_key);
        self.pairs_scratch.clear();
        self.paths_built = false;
        self.path_entries.clear();
        self.by_path.clear();
        self.slash_live.clear();
        self.slash_live_bytes = 0;
        self.stamp = Some(stamp);
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.build_count += 1;
        }
    }

    #[inline]
    pub(super) fn prepare_selector(&mut self, view: SemanticView<'_>, selector: &str) {
        if !self.paths_built
            && (selector.is_empty() || selector.contains('/') || selector.starts_with('#'))
        {
            self.build_paths(view);
        }
    }

    fn build_paths(&mut self, view: SemanticView<'_>) {
        let has_exiting = view.has_exiting();
        debug_assert!(!has_exiting || self.exiting.len() == view.slot_cap());
        self.pairs_scratch.clear();
        self.pairs_scratch.reserve(view.live_len());
        crate::a11y::for_each_preorder_all(view, |i| {
            if (has_exiting && self.exiting[i]) || self.unmounted[i] {
                return;
            }
            if let Some(d) = self.dfs_of(i) {
                self.pairs_scratch
                    .push((hash_str(&view.node(i).path), d as u32));
            }
        });
        build_csr(
            &mut self.pairs_scratch,
            &mut self.path_entries,
            &mut self.by_path,
        );
        self.pairs_scratch.clear();
        self.paths_built = true;
    }

    /// Smallest mounted, non-exiting index `j` in `start..end` (excluding `skip`, when `Some`)
    /// such that `view.node(j).named(selector)` and `pred(j)`. Callers must invoke `prepare_selector`
    /// first.
    pub(super) fn first_named_in(
        &self,
        view: SemanticView<'_>,
        selector: &str,
        start: usize,
        end: usize,
        skip: Option<(usize, usize)>,
        mut pred: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        if start >= end {
            return None;
        }
        // Every path produced by `element_path::node_path` either contains `/`, starts with `#`
        // (unkeyed `#n` or escaped `#!...`), or equals the node's own unescaped `key` (already
        // indexed in `by_key`).
        if !selector.is_empty() && !selector.contains('/') && !selector.starts_with('#') {
            let &(off, len) = self.by_key.get(&hash_str(selector))?;
            let slice = &self.entries[off as usize..(off + len) as usize];
            return first_in_slice(slice, start, end, skip, |d| {
                let j = self.slot_of(d);
                view.node(j).named(selector) && pred(j)
            })
            .map(|d| self.slot_of(d));
        }
        let mut best: Option<usize> = None;
        for tail in tails(selector) {
            let Some(&(off, len)) = self.by_key.get(&hash_str(tail)) else {
                continue;
            };
            let slice = &self.entries[off as usize..(off + len) as usize];
            let limit = best.unwrap_or(end);
            if let Some(d) = first_in_slice(slice, start, limit, skip, |d| {
                let j = self.slot_of(d);
                view.node(j).named(selector) && pred(j)
            }) {
                best = Some(d);
            }
        }
        if let Some(&(off, len)) = self.by_path.get(&hash_str(selector)) {
            let slice = &self.path_entries[off as usize..(off + len) as usize];
            let limit = best.unwrap_or(end);
            if let Some(d) = first_in_slice(slice, start, limit, skip, |d| {
                let j = self.slot_of(d);
                view.node(j).named(selector) && pred(j)
            }) {
                best = Some(d);
            }
        }
        best.map(|d| self.slot_of(d))
    }

    /// Indexed equivalent of `view.live_named(key)`.
    pub(super) fn live_named(&mut self, view: SemanticView<'_>, key: &str) -> Option<usize> {
        if key.is_empty() {
            return None;
        }
        // Slash selectors with an unkeyed (`#n`), escaped (`#!...`), or empty segment can match
        // via `n.path.strip_suffix(key)` even when `n.named(key)` is false; delegate and cache.
        let needs_slow = key.contains('/')
            && key
                .split('/')
                .any(|seg| seg.is_empty() || seg.starts_with('#'));
        if needs_slow {
            if let Some(&cached) = self.slash_live.get(key) {
                return cached.map(NodeIx::get);
            }
            let found = view.live_named(key);
            let owned = key.to_owned();
            self.slash_live_bytes = self.slash_live_bytes.saturating_add(owned.capacity());
            self.slash_live
                .insert(owned, found.and_then(NodeIx::from_usize));
            return found;
        }
        let dfs_len = self.dfs_len();
        if dfs_len == 0 {
            return None;
        }
        self.prepare_selector(view, key);
        self.first_named_in(view, key, 0, dfs_len, None, |j| !self.unmounted[j])
    }
}

/// Packs `(hash, node_idx)` pairs into contiguous ascending CSR `entries` and `map` spans.
fn build_csr(
    pairs: &mut [(u64, u32)],
    entries: &mut Vec<u32>,
    map: &mut FxHashMap<u64, (u32, u32)>,
) {
    pairs.sort_unstable();
    entries.clear();
    entries.reserve(pairs.len());
    let mut distinct = 0usize;
    let mut prev = 0u64;
    for (k, &(h, _)) in pairs.iter().enumerate() {
        if k == 0 || h != prev {
            distinct += 1;
            prev = h;
        }
    }
    map.clear();
    map.reserve(distinct);
    let mut i = 0usize;
    while i < pairs.len() {
        let hash = pairs[i].0;
        let start = entries.len() as u32;
        while i < pairs.len() && pairs[i].0 == hash {
            entries.push(pairs[i].1);
            i += 1;
        }
        map.insert(hash, (start, entries.len() as u32 - start));
    }
}

/// First element `j` in ascending `slice` within `start..end` (excluding `skip`) satisfying `pred`.
fn first_in_slice(
    slice: &[u32],
    start: usize,
    end: usize,
    skip: Option<(usize, usize)>,
    mut pred: impl FnMut(usize) -> bool,
) -> Option<usize> {
    if start >= end || slice.is_empty() {
        return None;
    }
    let scan = |lo: usize, hi: usize, pred: &mut dyn FnMut(usize) -> bool| -> Option<usize> {
        if lo >= hi {
            return None;
        }
        let pos = slice.partition_point(|&j| (j as usize) < lo);
        for &j in &slice[pos..] {
            let j = j as usize;
            if j >= hi {
                break;
            }
            if pred(j) {
                return Some(j);
            }
        }
        None
    };
    if let Some((sk0, sk1)) = skip
        && sk0 < end
        && sk1 > start
    {
        scan(start, sk0.min(end), &mut pred).or_else(|| scan(sk1.max(start), end, &mut pred))
    } else {
        scan(start, end, &mut pred)
    }
}

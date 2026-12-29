//! Keys to nodes, so layout reads and highlight lookups find the element or text highlight a
//! key names without scanning the tree. Scroll frames check every layout read against the same
//! nodes, so the index of the current nodes is kept until a commit or a prune replaces them.

use std::hash::BuildHasher;

use super::*;

/// Lookups up to this many scan the nodes rather than index them, unless the same nodes come
/// round again: indexing every key of a large tree costs more than a handful of scans.
#[doc(hidden)] pub const SCAN_READS: usize = 8;

const NONE: u32 = u32::MAX;
#[cfg(debug_assertions)]
const MAX_KEY_SOURCES: usize = 65_536;

/// Nodes by key and by highlight key, each by the key's hash. A lookup still checks each
/// candidate with [`crate::flight::selects`], so two keys sharing a hash only share a chain.
#[derive(Default)]
#[doc(hidden)] pub struct KeyIndex {
    /// The nodes the index describes: commit, count and buffer.
    built: Option<NodesId>,
    /// The nodes the last lookups were for; seeing them again builds the index.
    seen: Option<NodesId>,
    /// Each key's first node, and the next node with a key of the same hash.
    keys: HashMap<u64, u32>,
    next_key: Vec<u32>,
    /// Each highlight key's first entry, and entries of `(node, next entry)`.
    marks: HashMap<u64, u32>,
    mark_chain: Vec<(u32, u32)>,
    /// Debug-only `El::key` call sites keyed by raw `NodeId` for `Runtime::a11y_audit`.
    #[cfg(debug_assertions)]
    key_sources: HashMap<u64, &'static std::panic::Location<'static>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct NodesId {
    commit: u64,
    len: usize,
    at: std::num::NonZeroUsize,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Option<NodesId>>() == 24);

impl NodesId {
    fn of(nodes: &[Node], commit: u64) -> Self {
        NodesId {
            commit,
            len: nodes.len(),
            at: std::ptr::NonNull::from(nodes).cast::<Node>().addr(),
        }
    }

    fn of_tree(tree: &types::TreeState, commit: u64) -> Self {
        NodesId {
            commit,
            len: tree.live_len(),
            at: std::num::NonZeroUsize::new(tree.storage_ptr())
                .unwrap_or(std::num::NonZeroUsize::MIN),
        }
    }
}

fn hash(key: &str) -> u64 {
    rune_core::fx::FxBuildHasher.hash_one(key)
}

/// `selector` and each tail of it after a `/`: the keys a node or highlight it picks can have.
#[doc(hidden)] pub fn tails(selector: &str) -> impl Iterator<Item = &str> {
    std::iter::once(selector).chain(selector.match_indices('/').map(|(at, _)| &selector[at + 1..]))
}

impl KeyIndex {
    /// An index of `nodes`, for lookups that won't come round again.
    #[doc(hidden)] pub fn of(nodes: &[Node]) -> Self {
        let mut index = KeyIndex::default();
        index.build(nodes);
        index
    }

    /// An index of `tree`, for lookups that won't come round again.
    #[doc(hidden)] pub fn of_tree(tree: &types::TreeState) -> Self {
        let mut index = KeyIndex::default();
        index.build_tree(tree);
        index
    }

    /// Before `lookups` lookups in `nodes` (the runtime's current nodes as of `commit`):
    /// builds the index when there are enough of them, or when the last lookups were for the
    /// same nodes.
    #[doc(hidden)] pub fn prepare(&mut self, nodes: &[Node], commit: u64, lookups: usize) {
        let id = NodesId::of(nodes, commit);
        if self.built != Some(id) && (lookups > SCAN_READS || self.seen == Some(id)) {
            self.build(nodes);
            self.built = Some(id);
        }
        self.seen = Some(id);
    }

    /// `TreeState` counterpart of [`Self::prepare`].
    #[doc(hidden)] pub fn prepare_tree(&mut self, tree: &types::TreeState, commit: u64, lookups: usize) {
        let id = NodesId::of_tree(tree, commit);
        if self.built != Some(id) && (lookups > SCAN_READS || self.seen == Some(id)) {
            self.build_tree(tree);
            self.built = Some(id);
        }
        self.seen = Some(id);
    }

    /// Disjoint-borrow counterpart of [`Self::prepare_tree`] called from [`types::TreeState::prepare_key_index`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_slots(
        &mut self,
        slots: &[Node],
        alive: &[u64],
        topo: &[types::SlotTopo],
        topo_synced: bool,
        root_slot: Option<usize>,
        exiting_slots: &[usize],
        live_count: usize,
        commit: u64,
        lookups: usize,
    ) {
        let id = NodesId {
            commit,
            len: live_count,
            at: std::num::NonZeroUsize::new(slots.as_ptr().addr())
                .unwrap_or(std::num::NonZeroUsize::MIN),
        };
        if self.built != Some(id) && (lookups > SCAN_READS || self.seen == Some(id)) {
            self.built = None;
            self.keys.clear();
            self.next_key.clear();
            self.next_key.resize(slots.len(), NONE);
            self.marks.clear();
            self.mark_chain.clear();
            let mut push = |i: usize| {
                let n = &slots[i];
                if let Some(key) = n.key.as_deref() {
                    self.next_key[i] = self.keys.insert(hash(key), i as u32).unwrap_or(NONE);
                }
                let Some(text) = n.text() else { return };
                for key in text.cold.highlights.iter().filter_map(|h| h.key.as_deref()) {
                    let first = self.marks.entry(hash(key)).or_insert(NONE);
                    if *first != NONE && self.mark_chain[*first as usize].0 == i as u32 {
                        continue;
                    }
                    self.mark_chain.push((i as u32, *first));
                    *first = (self.mark_chain.len() - 1) as u32;
                }
            };
            if topo_synced {
                for &s in exiting_slots.iter().rev() {
                    push(s);
                }
                if let Some(root) = root_slot {
                    let mut cur = Some(types::topo::rightmost_present_pub(slots, topo, root));
                    while let Some(s) = cur {
                        push(s);
                        cur = types::topo::prev_present_within_pub(slots, topo, root, s);
                    }
                }
            } else {
                let words = slots.len().div_ceil(64).min(alive.len());
                for wi in (0..words).rev() {
                    let mut w = alive[wi];
                    if wi == (slots.len() >> 6) && (slots.len() & 63) != 0 {
                        w &= (1u64 << (slots.len() & 63)) - 1;
                    }
                    while w != 0 {
                        let bit = 63 - (w.leading_zeros() as usize);
                        w &= !(1u64 << bit);
                        push((wi << 6) | bit);
                    }
                }
            }
            self.built = Some(id);
        }
        self.seen = Some(id);
    }

    /// The index, when it describes `nodes` as of `commit`.
    #[doc(hidden)] pub fn get(&self, nodes: &[Node], commit: u64) -> Option<&Self> {
        (self.built == Some(NodesId::of(nodes, commit))).then_some(self)
    }

    /// The index, when it describes `tree` as of `commit`.
    #[doc(hidden)] pub fn get_tree(&self, tree: &types::TreeState, commit: u64) -> Option<&Self> {
        (self.built == Some(NodesId::of_tree(tree, commit))).then_some(self)
    }

    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.keys.capacity() * size_of::<(u64, u32)>()
            + self.next_key.capacity() * size_of::<u32>()
            + self.marks.capacity() * size_of::<(u64, u32)>()
            + self.mark_chain.capacity() * size_of::<(u32, u32)>()
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        self.built = None;
        self.seen = None;
        self.keys.clear();
        self.next_key.clear();
        self.marks.clear();
        self.mark_chain.clear();
        if self.keys.capacity() > 64 { self.keys.shrink_to(0); }
        if self.next_key.capacity() > 64 { self.next_key.shrink_to(0); }
        if self.marks.capacity() > 64 { self.marks.shrink_to(0); }
        if self.mark_chain.capacity() > 64 { self.mark_chain.shrink_to(0); }
        #[cfg(debug_assertions)]
        if self.key_sources.capacity() > self.key_sources.len().saturating_mul(2).saturating_add(64) {
            self.key_sources.shrink_to_fit();
        }
    }

    /// Records or clears the debug-build `El::key` call site for raw `NodeId` `id`.
    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn record_source(
        &mut self,
        id: u64,
        source: Option<&'static std::panic::Location<'static>>,
    ) {
        match source {
            Some(loc) => {
                if self.key_sources.len() < MAX_KEY_SOURCES || self.key_sources.contains_key(&id) {
                    self.key_sources.insert(id, loc);
                }
            }
            None if !self.key_sources.is_empty() => {
                self.key_sources.remove(&id);
            }
            None => {}
        }
    }

    /// Returns the debug-build `El::key` call site recorded for raw `NodeId` `id`, if any.
    #[inline]
    #[doc(hidden)] pub fn source_of(&self, id: u64) -> Option<&'static std::panic::Location<'static>> {
        #[cfg(debug_assertions)]
        { self.key_sources.get(&id).copied() }
        #[cfg(not(debug_assertions))]
        { let _ = id; None }
    }

    /// The nodes changed under the same commit.
    #[doc(hidden)] pub fn forget(&mut self) {
        self.built = None;
        self.seen = None;
    }

    fn build(&mut self, nodes: &[Node]) {
        self.built = None;
        self.keys.clear();
        self.next_key.clear();
        self.next_key.resize(nodes.len(), NONE);
        self.marks.clear();
        self.mark_chain.clear();
        for (i, n) in nodes.iter().enumerate().rev() {
            if let Some(key) = n.key.as_deref() {
                self.next_key[i] = self.keys.insert(hash(key), i as u32).unwrap_or(NONE);
            }
            let Some(text) = n.text() else { continue };
            for key in text.cold.highlights.iter().filter_map(|h| h.key.as_deref()) {
                let first = self.marks.entry(hash(key)).or_insert(NONE);
                if *first != NONE && self.mark_chain[*first as usize].0 == i as u32 { continue; }
                self.mark_chain.push((i as u32, *first));
                *first = (self.mark_chain.len() - 1) as u32;
            }
        }
    }

    fn build_tree(&mut self, tree: &types::TreeState) {
        self.built = None;
        self.keys.clear();
        self.next_key.clear();
        self.next_key.resize(tree.slot_cap(), NONE);
        self.marks.clear();
        self.mark_chain.clear();
        for (i, n) in tree.walk_nodes_rev() {
            if let Some(key) = n.key.as_deref() {
                self.next_key[i] = self.keys.insert(hash(key), i as u32).unwrap_or(NONE);
            }
            let Some(text) = n.text() else { continue };
            for key in text.cold.highlights.iter().filter_map(|h| h.key.as_deref()) {
                let first = self.marks.entry(hash(key)).or_insert(NONE);
                if *first != NONE && self.mark_chain[*first as usize].0 == i as u32 { continue; }
                self.mark_chain.push((i as u32, *first));
                *first = (self.mark_chain.len() - 1) as u32;
            }
        }
    }

    /// The first node `selector` picks (see [`crate::flight::selects`]).
    #[doc(hidden)] pub fn first(&self, nodes: &[Node], selector: &str) -> Option<usize> {
        self.first_in(nodes, None, selector)
    }

    /// The first node `selector` picks inside optional ancestor `scope`
    /// (see [`crate::flight::selects`]).
    #[doc(hidden)] pub fn first_in(&self, nodes: &[Node], scope: Option<&str>, selector: &str) -> Option<usize> {
        tails(selector).filter_map(|key| {
            let mut i = *self.keys.get(&hash(key))?;
            while i != NONE {
                let idx = i as usize;
                let n = &nodes[idx];
                if crate::flight::selects(selector, &n.path, n.key.as_deref())
                    && node_in_scope(nodes, idx, scope)
                {
                    return Some(idx);
                }
                i = self.next_key[idx];
            }
            None
        }).min()
    }

    /// `TreeState` counterpart of [`Self::first`].
    #[doc(hidden)] pub fn first_tree(&self, tree: &types::TreeState, selector: &str) -> Option<usize> {
        self.first_in_tree(tree, None, selector)
    }

    /// `TreeState` counterpart of [`Self::first_in`].
    #[doc(hidden)] pub fn first_in_tree(&self, tree: &types::TreeState, scope: Option<&str>, selector: &str) -> Option<usize> {
        let mut best: Option<usize> = None;
        for key in tails(selector) {
            let Some(&(mut i)) = self.keys.get(&hash(key)) else { continue };
            while i != NONE {
                let idx = i as usize;
                let n = tree.node(idx);
                if crate::flight::selects(selector, &n.path, n.key.as_deref())
                    && node_in_scope_tree(tree, idx, scope)
                {
                    best = Some(match best {
                        None => idx,
                        Some(prev) => earlier_in_tree_walk(tree, prev, idx),
                    });
                    break;
                }
                i = self.next_key[idx];
            }
        }
        best
    }

    /// The nodes keyed exactly `key`, in order.
    #[doc(hidden)] pub fn keyed<'a>(&'a self, nodes: &'a [Node], key: &'a str) -> impl Iterator<Item = usize> + 'a {
        let first = self.keys.get(&hash(key)).copied().filter(|&i| i != NONE);
        std::iter::successors(first, |&i| Some(self.next_key[i as usize]).filter(|&n| n != NONE))
            .map(|i| i as usize)
            .filter(move |&i| nodes[i].key.as_deref() == Some(key))
    }

    /// `TreeState` counterpart of [`Self::keyed`].
    #[doc(hidden)] pub fn keyed_tree<'a>(&'a self, tree: &'a types::TreeState, key: &'a str) -> impl Iterator<Item = usize> + 'a {
        let first = self.keys.get(&hash(key)).copied().filter(|&i| i != NONE);
        std::iter::successors(first, |&i| Some(self.next_key[i as usize]).filter(|&n| n != NONE))
            .map(|i| i as usize)
            .filter(move |&i| tree.node(i).key.as_deref() == Some(key))
    }

    /// Appends candidate node indices holding a highlight `selector` may pick (unsorted, may
    /// contain duplicates). Callers sort and deduplicate before visiting.
    #[doc(hidden)] pub fn extend_marked(&self, selector: &str, out: &mut Vec<usize>) {
        for key in tails(selector) {
            let Some(&first) = self.marks.get(&hash(key)) else { continue };
            let mut e = first;
            while e != NONE {
                let (node, next) = self.mark_chain[e as usize];
                out.push(node as usize);
                e = next;
            }
        }
    }

    /// The nodes holding a highlight `selector` may pick, in order. Each still needs checking.
    #[doc(hidden)] pub fn marked(&self, selector: &str) -> Vec<usize> {
        let mut out = Vec::new();
        self.extend_marked(selector, &mut out);
        rune_core::sort::sort_usize(&mut out);
        out.dedup();
        out
    }
}

/// Whether node `i` sits inside an element keyed `scope` (always when `scope` is `None`).
#[doc(hidden)] pub fn node_in_scope(nodes: &[Node], i: usize, scope: Option<&str>) -> bool {
    match scope {
        None => true,
        Some(scope) => nodes[i].parent().is_some_and(|p| super::in_scope(&nodes[p].path, Some(scope))),
    }
}

/// The first node `selector` picks, by scanning `nodes`.
#[doc(hidden)] pub fn scan_first(nodes: &[Node], selector: &str) -> Option<usize> {
    scan_first_in(nodes, None, selector)
}

/// The first node `selector` picks inside optional ancestor `scope`, by scanning `nodes`.
#[doc(hidden)] pub fn scan_first_in(nodes: &[Node], scope: Option<&str>, selector: &str) -> Option<usize> {
    nodes.iter().enumerate().position(|(i, n)| {
        n.key.as_deref().is_some_and(|key| tails(selector).any(|t| t == key))
            && crate::flight::selects(selector, &n.path, n.key.as_deref())
            && node_in_scope(nodes, i, scope)
    })
}

/// Returns whichever of `a` and `b` appears first in [`types::TreeState::walk_nodes`].
///
/// Only called when two distinct `/`-tails of the same selector both match, where slot indices can
/// diverge from pre-order or present-before-exiting order after exits or slot reuse.
fn earlier_in_tree_walk(tree: &types::TreeState, a: usize, b: usize) -> usize {
    if a == b || !tree.topo_is_synced() {
        return a.min(b);
    }
    match (tree.is_present(a), tree.is_present(b)) {
        (true, false) => a,
        (false, true) => b,
        _ => tree.walk_nodes().find_map(|(i, _)| (i == a || i == b).then_some(i)).unwrap_or(a),
    }
}

/// `TreeState` counterpart of [`node_in_scope`].
#[doc(hidden)] pub fn node_in_scope_tree(tree: &types::TreeState, i: usize, scope: Option<&str>) -> bool {
    match scope {
        None => true,
        Some(scope) => tree.parent_of(i).is_some_and(|p| super::in_scope(&tree.node(p).path, Some(scope))),
    }
}

/// `TreeState` counterpart of [`scan_first`].
#[doc(hidden)] pub fn scan_first_tree(tree: &types::TreeState, selector: &str) -> Option<usize> {
    scan_first_in_tree(tree, None, selector)
}

/// `TreeState` counterpart of [`scan_first_in`].
#[doc(hidden)] pub fn scan_first_in_tree(tree: &types::TreeState, scope: Option<&str>, selector: &str) -> Option<usize> {
    tree.walk_nodes().find_map(|(i, n)| {
        (n.key.as_deref().is_some_and(|key| tails(selector).any(|t| t == key))
            && crate::flight::selects(selector, &n.path, n.key.as_deref())
            && node_in_scope_tree(tree, i, scope))
            .then_some(i)
    })
}

/// Like [`scan_first_in_tree`], skipping exiting slots (for tentative commit layout passes).
#[doc(hidden)] pub fn scan_first_present_in_tree(tree: &types::TreeState, scope: Option<&str>, selector: &str) -> Option<usize> {
    tree.walk_present_nodes().find_map(|(i, n)| {
        (n.key.as_deref().is_some_and(|key| tails(selector).any(|t| t == key))
            && crate::flight::selects(selector, &n.path, n.key.as_deref())
            && node_in_scope_tree(tree, i, scope))
            .then_some(i)
    })
}

impl types::TreeState {
    /// The kept key index when it describes this tree as of `commit`.
    #[inline]
    #[doc(hidden)] pub fn key_index_at(&self, commit: u64) -> Option<&KeyIndex> {
        self.key_index.get_tree(self, commit)
    }
}

impl RuntimeCore {
    /// The kept key index when it describes the current tree at the current commit.
    #[inline]
    #[doc(hidden)] pub fn key_index(&self) -> Option<&KeyIndex> {
        self.tree.key_index_at(self.commit.commit_gen())
    }

    /// The kept index, when `nodes` are the current nodes it describes.
    #[inline]
    #[doc(hidden)] pub fn key_index_for(&self, nodes: &[Node]) -> Option<&KeyIndex> {
        self.tree.key_index_for(nodes, self.commit.commit_gen())
    }

    /// `self.nodes` changed without a commit: kept per-node answers no longer hold.
    #[inline]
    #[doc(hidden)] pub fn nodes_replaced(&mut self) {
        self.tree.nodes_replaced();
    }
}

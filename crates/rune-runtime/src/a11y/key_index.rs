//! Lazy key and subtree-span index for accessibility relation lookups (`El::labelled_by`,
//! `El::described_by`, `El::controls`, `El::owns`, and `El::active_descendant`).
//!
//! Without an index, each relation climbs enclosing ancestors and scans `(s + 1..nodes.len())`
//! with a per-node ancestor walk (`O(N^2)` on trees where many controls declare relations).
//! [`Relations`] builds [`KeyIndex`] at most once per tree walk/build pass, and skips building
//! it altogether when no node in the pass declares a relation. Each scoped lookup binary-searches
//! the matching key bucket inside `(s + 1..ends[s])` while skipping the already-checked child
//! scope so no candidate is tested twice across ancestor climbs (`O(depth * log M)`).

use std::cell::{OnceCell, RefCell};

use rune_core::fx::FxHashMap;

use super::node::{self, A11yModalMask};
use super::text;
use super::tree::hash_str;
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

/// Niche-packed `u32` node index or count (`val + 1`, covering `0..u32::MAX as usize`) so
/// `Option<NodeIx>` occupies 4 bytes instead of 16 bytes on 64-bit targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
#[doc(hidden)] pub struct NodeIx(std::num::NonZeroU32);

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Option<NodeIx>>() == 4);

impl NodeIx {
    #[inline]
    #[doc(hidden)] pub fn from_usize(v: usize) -> Option<Self> {
        u32::try_from(v)
            .ok()
            .and_then(|n| n.checked_add(1))
            .and_then(std::num::NonZeroU32::new)
            .map(Self)
    }

    #[inline]
    #[doc(hidden)] pub const fn get(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

/// Pre-resolved targets for one node's keyed relations (`labelled_by`, `described_by`,
/// `controls`, `owns`, `active_descendant`, and owned portals), cached on `A11yTree` for
/// scrollers and sticky nodes so `scrolled_only` rebuilds stay O(1) without constructing a
/// full `KeyIndex`.
#[derive(Clone, Default)]
#[doc(hidden)] pub struct ResolvedRels {
    portal_owned: Box<[u32]>,
    labelled_by: Option<NodeIx>,
    described_by: Option<NodeIx>,
    controls: Option<NodeIx>,
    owns: Option<NodeIx>,
    active_descendant: Option<NodeIx>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ResolvedRels>() <= 40);

impl ResolvedRels {
    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.portal_owned
            .len()
            .saturating_mul(std::mem::size_of::<u32>())
    }
}

/// Shared lazy relation lookup context for one accessibility walk/build pass.
#[doc(hidden)] pub struct Relations<'a> {
    index: OnceCell<KeyIndex>,
    modal_mask: ModalMaskSource<'a>,
    precomputed: Option<&'a crate::runtime::HashMap<usize, ResolvedRels>>,
}

enum ModalMaskSource<'a> {
    /// Authoritative mask already computed by the caller (`None` means no modal is active).
    Known(Option<&'a A11yModalMask>),
    /// Computed on demand only when a `controls`/`owns` lookup runs while a modal is active.
    Lazy(OnceCell<Option<A11yModalMask>>),
}

impl<'a> Relations<'a> {
    /// Context reusing an already-computed modal visibility mask for both `walk::walk` and
    /// `walk::build`.
    #[inline]
    #[doc(hidden)] pub fn with_modal_mask(modal_mask: Option<&'a A11yModalMask>) -> Self {
        Self {
            index: OnceCell::new(),
            modal_mask: ModalMaskSource::Known(modal_mask),
            precomputed: None,
        }
    }

    /// Context that computes neither [`KeyIndex`] nor [`A11yModalMask`] unless a relation is
    /// actually queried.
    #[inline]
    #[doc(hidden)] pub fn lazy() -> Self {
        Self {
            index: OnceCell::new(),
            modal_mask: ModalMaskSource::Lazy(OnceCell::new()),
            precomputed: None,
        }
    }

    /// Context backed by pre-resolved relation targets cached from the last walk, keeping
    /// `scrolled_only` sticky/scroller rebuilds O(1) without constructing a `KeyIndex`.
    #[inline]
    #[doc(hidden)] pub fn precomputed(map: &'a crate::runtime::HashMap<usize, ResolvedRels>) -> Self {
        Self {
            index: OnceCell::new(),
            modal_mask: ModalMaskSource::Lazy(OnceCell::new()),
            precomputed: Some(map),
        }
    }

    /// Resolves and snapshots any keyed or portal relations declared on node `i`, returning
    /// `None` when the node declares no relations (avoiding `KeyIndex` construction).
    #[doc(hidden)] pub fn resolve_node(
        view: SemanticView<'_>,
        i: usize,
        rels: &Self,
    ) -> Option<ResolvedRels> {
        let n = view.nodes().get(i)?;
        let more = n.a11y.more.as_deref();
        let has_rel = n.owns_portal()
            || more.is_some_and(|m| {
                m.labelled_by.is_some()
                    || m.described_by.is_some()
                    || m.controls.is_some()
                    || m.owns.is_some()
                    || m.active.is_some()
            });
        if !has_rel {
            return None;
        }
        let labelled_by = more
            .and_then(|m| m.labelled_by.as_deref())
            .and_then(|k| rels.keyed(view, i, k))
            .and_then(NodeIx::from_usize);
        let described_by = more
            .and_then(|m| m.described_by.as_deref())
            .and_then(|k| rels.keyed(view, i, k))
            .and_then(NodeIx::from_usize);
        let controls = more
            .and_then(|m| m.controls.as_deref())
            .and_then(|k| rels.related_target(view, i, k))
            .and_then(NodeIx::from_usize);
        let owns = more
            .and_then(|m| m.owns.as_deref())
            .and_then(|k| rels.related_target(view, i, k))
            .and_then(NodeIx::from_usize);
        let active_descendant = more
            .and_then(|m| m.active.as_deref())
            .and_then(|_| rels.active_descendant(view, i))
            .and_then(NodeIx::from_usize);
        let portal_owned: Box<[u32]> = if n.owns_portal() && !n.is_secure() {
            rels.portal_owned(view, i)
                .into_iter()
                .filter_map(|idx| u32::try_from(idx).ok())
                .collect()
        } else {
            Box::new([])
        };
        Some(ResolvedRels {
            labelled_by,
            described_by,
            controls,
            owns,
            active_descendant,
            portal_owned,
        })
    }

    #[inline]
    fn get_index(&self, view: SemanticView<'_>) -> &KeyIndex {
        self.index.get_or_init(|| KeyIndex::build(view))
    }

    fn in_tree(&self, view: SemanticView<'_>, j: usize) -> bool {
        if !node::in_tree_visible(view, j) {
            return false;
        }
        let occluded = match &self.modal_mask {
            ModalMaskSource::Known(None) => false,
            ModalMaskSource::Known(Some(mask)) => !view.modal_member(j) && !mask.visible(j),
            ModalMaskSource::Lazy(cell) => {
                view.active_modal().is_some()
                    && !view.modal_member(j)
                    && !cell
                        .get_or_init(|| node::modal_mask(view))
                        .as_ref()
                        .is_some_and(|mask| mask.visible(j))
            }
        };
        !occluded && node::role(view, j).is_some()
    }

    /// Live, accessible node indices representing [`El::portal`](crate::El::portal) surfaces owned
    /// by node `i`. Never returns `i` itself, an ancestor of `i`, or a physical descendant of `i`
    /// (so a portal is never double-registered as both a physical child and an `aria-owns` entry).
    /// When a portal root is a visible role-omitted container, links its top-level accessible
    /// descendants instead of emitting a dangling id.
    #[doc(hidden)] pub fn portal_owned(&self, view: SemanticView<'_>, i: usize) -> Vec<usize> {
        if let Some(map) = self.precomputed {
            return map
                .get(&i)
                .map(|r| r.portal_owned.iter().map(|&idx| idx as usize).collect())
                .unwrap_or_default();
        }
        let nodes = view.nodes();
        let Some(owner_node) = nodes.get(i) else {
            return Vec::new();
        };
        if !owner_node.owns_portal() {
            return Vec::new();
        }
        let owner_path = owner_node.path.as_str();
        let mut out = Vec::new();
        let mut push_if_valid = |cand: usize| {
            if self.in_tree(view, cand)
                && !view.is_descendant(cand, i)
                && !view.is_descendant(i, cand)
                && !out.contains(&cand)
            {
                out.push(cand);
            }
        };
        let mut collect_root = |root: usize| {
            if root == i
                || view.subtree_exiting(root)
                || nodes[root].portal_owner_path() != Some(owner_path)
                || !node::in_tree_visible(view, root)
            {
                return;
            }
            if node::role(view, root).is_some() {
                push_if_valid(root);
                return;
            }
            let end = view.tree_subtree_end(root);
            let mut j = root + 1;
            while j <= end {
                if !node::in_tree_visible(view, j) {
                    j = view.tree_subtree_end(j) + 1;
                    continue;
                }
                if node::role(view, j).is_some() {
                    push_if_valid(j);
                    j = view.tree_subtree_end(j) + 1;
                    continue;
                }
                j += 1;
            }
        };
        if let Some(roots) = view.portal_roots() {
            for &r in roots {
                collect_root(r);
            }
        } else {
            for (r, node) in nodes.iter().enumerate() {
                if node.portal_meta().is_some() {
                    collect_root(r);
                }
            }
        }
        out
    }

    /// Indexed equivalent of [`node::keyed`]: nearest enclosing ancestor scope starting at `i`'s
    /// parent, excluding `i` itself and exiting subtrees.
    #[doc(hidden)] pub fn keyed(&self, view: SemanticView<'_>, i: usize, key: &str) -> Option<usize> {
        if let Some(map) = self.precomputed {
            let r = map.get(&i)?;
            let m = view.nodes().get(i)?.a11y.more.as_deref()?;
            if m.labelled_by.as_deref() == Some(key) {
                return r.labelled_by.map(NodeIx::get);
            }
            if m.described_by.as_deref() == Some(key) {
                return r.described_by.map(NodeIx::get);
            }
            return None;
        }
        let index = self.get_index(view);
        let nodes = view.nodes();
        let mut scope = nodes[i].parent();
        let mut skip: Option<(usize, usize)> = None;
        while let Some(s) = scope {
            let end = index.ends[s];
            if let Some(j) = index.first_named_in(view, key, s + 1, end, skip, |j| j != i) {
                return Some(j);
            }
            skip = Some((s + 1, end));
            scope = nodes[s].parent();
        }
        None
    }

    /// Indexed equivalent of [`node::active_descendant`]: `i`'s own subtree first, falling back to
    /// `live_named(key)`.
    #[doc(hidden)] pub fn active_descendant(&self, view: SemanticView<'_>, i: usize) -> Option<usize> {
        let Some(key) = view.nodes()[i]
            .a11y
            .more
            .as_deref()
            .and_then(|m| m.active.as_deref())
        else {
            return text::caret_active_descendant(view, i);
        };
        if let Some(map) = self.precomputed {
            return map
                .get(&i)
                .and_then(|r| r.active_descendant)
                .map(NodeIx::get);
        }
        let index = self.get_index(view);
        let end = index.ends[i];
        index
            .first_named_in(view, key, i + 1, end, None, |_| true)
            .or_else(|| index.live_named(view, key))
    }

    /// Indexed equivalent of [`node::related_target`]: nearest scope starting at `i`'s own subtree
    /// then enclosing ancestors, falling back to `live_named(key)`, requiring the resolved node to
    /// be live, distinct from `i`, and in the accessibility tree.
    #[doc(hidden)] pub fn related_target(
        &self,
        view: SemanticView<'_>,
        i: usize,
        key: &str,
    ) -> Option<usize> {
        if key.is_empty() {
            return None;
        }
        if let Some(map) = self.precomputed {
            let r = map.get(&i)?;
            let m = view.nodes().get(i)?.a11y.more.as_deref()?;
            if m.controls.as_deref() == Some(key) {
                return r.controls.map(NodeIx::get);
            }
            if m.owns.as_deref() == Some(key) {
                return r.owns.map(NodeIx::get);
            }
            return None;
        }
        let index = self.get_index(view);
        let nodes = view.nodes();
        let mut scope = Some(i);
        let mut skip: Option<(usize, usize)> = None;
        while let Some(s) = scope {
            let end = index.ends[s];
            if let Some(j) = index.first_named_in(view, key, s + 1, end, skip, |j| {
                j != i && self.in_tree(view, j)
            }) {
                return Some(j);
            }
            skip = Some((s + 1, end));
            scope = nodes[s].parent();
        }
        index
            .live_named(view, key)
            .filter(|&j| j != i && self.in_tree(view, j))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn is_built(&self) -> bool {
        self.index.get().is_some()
    }
}

/// Pre-order subtree end offsets and key/path hash buckets for non-exiting nodes.
struct KeyIndex {
    /// For each node `s`, exclusive end of its contiguous pre-order subtree over the present
    /// live tree. Stops at the first trailing node whose parent was already closed on the
    /// pre-order stack (such as an exiting tail whose `parent` points back into an earlier
    /// branch), relying on trailing non-contiguous nodes being exiting and therefore excluded
    /// from `by_key` and `by_path`.
    ends: Vec<usize>,
    /// True when node `i` or any of its ancestors is absent from the live scene.
    unmounted: Vec<bool>,
    /// `hash_str(key)` -> ascending non-exiting node indices holding a key with that hash.
    by_key: FxHashMap<u64, Vec<usize>>,
    /// Lazily populated `hash_str(path)` -> ascending non-exiting node indices, built only when
    /// a selector can match an unkeyed/escaped/multi-segment full `Node::path`.
    by_path: OnceCell<FxHashMap<u64, Vec<usize>>>,
    /// Memoized fallback answers from `SemanticView::live_named(key)` for slash selectors
    /// containing an unkeyed (`#n`), escaped (`#!...`), or empty segment.
    slash_live: RefCell<FxHashMap<String, Option<usize>>>,
}

impl KeyIndex {
    fn build(view: SemanticView<'_>) -> Self {
        let nodes = view.nodes();
        let n_nodes = nodes.len();
        let mut ends: Vec<usize> = (1..=n_nodes).collect();
        let mut open: Vec<usize> = Vec::new();
        let has_exiting = view.has_exiting();
        let mut exiting = if has_exiting {
            vec![false; n_nodes]
        } else {
            Vec::new()
        };
        let mut unmounted = vec![false; n_nodes];
        let mut by_key: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
        for (i, n) in nodes.iter().enumerate() {
            let is_exit =
                has_exiting && (view.is_exiting(n.id) || n.parent().is_some_and(|p| exiting[p]));
            if is_exit {
                exiting[i] = true;
            }
            if !view.scene_contains(n.id) || n.parent().is_some_and(|p| unmounted[p]) {
                unmounted[i] = true;
            }
            while open.last().is_some_and(|&a| Some(a) != n.parent()) {
                if let Some(done) = open.pop() {
                    ends[done] = i;
                }
            }
            // Trailing nodes whose `parent` was already closed (exiting subtrees appended after
            // `present_len`) drain `open` above so `ends[]` stops at the tail boundary; leaving
            // them unopened prevents stretching live sibling spans.
            if n.parent().is_none() || open.last() == n.parent().as_ref() {
                open.push(i);
            }
            if !is_exit && let Some(key) = n.key.as_deref() {
                by_key.entry(hash_str(key)).or_default().push(i);
            }
        }
        for done in open {
            ends[done] = n_nodes;
        }
        Self {
            ends,
            unmounted,
            by_key,
            by_path: OnceCell::new(),
            slash_live: RefCell::new(FxHashMap::default()),
        }
    }

    fn build_paths(view: SemanticView<'_>) -> FxHashMap<u64, Vec<usize>> {
        let nodes = view.nodes();
        let has_exiting = view.has_exiting();
        let mut exiting = if has_exiting {
            vec![false; nodes.len()]
        } else {
            Vec::new()
        };
        let mut by_path: FxHashMap<u64, Vec<usize>> =
            FxHashMap::with_capacity_and_hasher(nodes.len(), Default::default());
        for (i, n) in nodes.iter().enumerate() {
            if has_exiting && (view.is_exiting(n.id) || n.parent().is_some_and(|p| exiting[p])) {
                exiting[i] = true;
                continue;
            }
            by_path.entry(hash_str(&n.path)).or_default().push(i);
        }
        by_path
    }

    /// Smallest non-exiting index `j` in `start..end` (excluding `skip`, when `Some`) such that
    /// `nodes[j].named(selector)` and `pred(j)`.
    fn first_named_in(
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
        let nodes = view.nodes();
        // Every path produced by `element_path::node_path` either contains `/`, starts with `#`
        // (unkeyed `#n` or escaped `#!...`), or equals the node's own unescaped `key` (already
        // indexed in `by_key`).
        if !selector.is_empty() && !selector.contains('/') && !selector.starts_with('#') {
            let slice = self.by_key.get(&hash_str(selector))?;
            return first_in_slice(slice, start, end, skip, |j| {
                nodes[j].named(selector) && pred(j)
            });
        }
        let mut best: Option<usize> = None;
        for tail in tails(selector) {
            let Some(slice) = self.by_key.get(&hash_str(tail)) else {
                continue;
            };
            let limit = best.unwrap_or(end);
            if let Some(j) = first_in_slice(slice, start, limit, skip, |j| {
                nodes[j].named(selector) && pred(j)
            }) {
                best = Some(j);
            }
        }
        let by_path = self.by_path.get_or_init(|| Self::build_paths(view));
        if let Some(slice) = by_path.get(&hash_str(selector)) {
            let limit = best.unwrap_or(end);
            if let Some(j) = first_in_slice(slice, start, limit, skip, |j| {
                nodes[j].named(selector) && pred(j)
            }) {
                best = Some(j);
            }
        }
        best
    }

    /// Indexed equivalent of `view.live_named(key)`.
    fn live_named(&self, view: SemanticView<'_>, key: &str) -> Option<usize> {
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
            if let Some(&cached) = self.slash_live.borrow().get(key) {
                return cached;
            }
            let found = view.live_named(key);
            self.slash_live.borrow_mut().insert(key.to_owned(), found);
            return found;
        }
        self.first_named_in(view, key, 0, view.nodes().len(), None, |j| {
            !self.unmounted[j]
        })
    }
}

/// First element `j` in ascending `slice` within `start..end` (excluding `skip`) satisfying `pred`.
fn first_in_slice(
    slice: &[usize],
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
        let pos = slice.partition_point(|&j| j < lo);
        for &j in &slice[pos..] {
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

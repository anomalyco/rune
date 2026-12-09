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

use rustc_hash::FxHashMap;

use super::node::A11yModalMask;
use super::tree::hash_str;
use crate::runtime::RuntimeCore;

/// `selector` and each suffix of it after a `/`: the literal `Node::key` values that
/// [`crate::flight::selects`] can match for `selector`.
fn tails(selector: &str) -> impl Iterator<Item = &str> {
    std::iter::once(selector).chain(selector.match_indices('/').map(|(at, _)| &selector[at + 1..]))
}

/// Shared lazy relation lookup context for one accessibility walk/build pass.
pub(super) struct Relations<'a> {
    index: OnceCell<KeyIndex>,
    modal_mask: ModalMaskSource<'a>,
}

enum ModalMaskSource<'a> {
    /// Authoritative mask already computed by the caller (`None` means no modal is active).
    Known(Option<&'a A11yModalMask>),
    /// Computed on demand only when a `controls`/`owns` lookup runs while a modal is active.
    Lazy(OnceCell<Option<A11yModalMask>>),
}

impl<'a> Relations<'a> {
    /// Context reusing an already-computed modal visibility mask for both `a11y_walk` and
    /// `a11y_build`.
    #[inline]
    pub(super) fn with_modal_mask(modal_mask: Option<&'a A11yModalMask>) -> Self {
        Self {
            index: OnceCell::new(),
            modal_mask: ModalMaskSource::Known(modal_mask),
        }
    }

    /// Context that computes neither [`KeyIndex`] nor [`A11yModalMask`] unless a relation is
    /// actually queried.
    #[inline]
    pub(super) fn lazy() -> Self {
        Self {
            index: OnceCell::new(),
            modal_mask: ModalMaskSource::Lazy(OnceCell::new()),
        }
    }

    #[inline]
    fn get_index(&self, rt: &RuntimeCore) -> &KeyIndex {
        self.index.get_or_init(|| KeyIndex::build(rt))
    }

    fn in_tree(&self, rt: &RuntimeCore, j: usize) -> bool {
        if !rt.a11y_in_tree_visible(j) {
            return false;
        }
        let occluded = match &self.modal_mask {
            ModalMaskSource::Known(None) => false,
            ModalMaskSource::Known(Some(mask)) => !rt.modal_member(j) && !mask.visible(j),
            ModalMaskSource::Lazy(cell) => {
                rt.active_modal().is_some()
                    && !rt.modal_member(j)
                    && !cell
                        .get_or_init(|| rt.a11y_modal_mask())
                        .as_ref()
                        .is_some_and(|mask| mask.visible(j))
            }
        };
        !occluded && rt.a11y_role(j).is_some()
    }

    /// Live, accessible node indices representing [`El::portal`](crate::El::portal) surfaces owned
    /// by node `i`. Never returns `i` itself, an ancestor of `i`, or a physical descendant of `i`
    /// (so a portal is never double-registered as both a physical child and an `aria-owns` entry).
    /// When a portal root is a visible role-omitted container, links its top-level accessible
    /// descendants instead of emitting a dangling id.
    pub(super) fn portal_owned(&self, rt: &RuntimeCore, i: usize) -> Vec<usize> {
        let nodes = &rt.tree.nodes;
        let Some(owner_node) = nodes.get(i) else { return Vec::new() };
        if !owner_node.owns_portal() {
            return Vec::new();
        }
        let owner_path = owner_node.path.as_str();
        let mut out = Vec::new();
        let mut push_if_valid = |cand: usize| {
            if self.in_tree(rt, cand)
                && !rt.tree.is_descendant(cand, i)
                && !rt.tree.is_descendant(i, cand)
                && !out.contains(&cand)
            {
                out.push(cand);
            }
        };
        let mut collect_root = |root: usize| {
            if root == i
                || rt.subtree_exiting(root)
                || nodes[root].portal_owner_path() != Some(owner_path)
                || !rt.a11y_in_tree_visible(root)
            {
                return;
            }
            if rt.a11y_role(root).is_some() {
                push_if_valid(root);
                return;
            }
            let end = rt.tree.subtree_end(root);
            let mut j = root + 1;
            while j <= end {
                if !rt.a11y_in_tree_visible(j) {
                    j = rt.tree.subtree_end(j) + 1;
                    continue;
                }
                if rt.a11y_role(j).is_some() {
                    push_if_valid(j);
                    j = rt.tree.subtree_end(j) + 1;
                    continue;
                }
                j += 1;
            }
        };
        if let Some(roots) = rt.tree.portal_roots() {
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

    /// Indexed equivalent of [`RuntimeCore::a11y_keyed`]: nearest enclosing ancestor scope
    /// starting at `i`'s parent, excluding `i` itself and exiting subtrees.
    pub(super) fn keyed(&self, rt: &RuntimeCore, i: usize, key: &str) -> Option<usize> {
        let index = self.get_index(rt);
        let nodes = &rt.tree.nodes;
        let mut scope = nodes[i].parent;
        let mut skip: Option<(usize, usize)> = None;
        while let Some(s) = scope {
            let end = index.ends[s];
            if let Some(j) = index.first_named_in(rt, key, s + 1, end, skip, |j| j != i) {
                return Some(j);
            }
            skip = Some((s + 1, end));
            scope = nodes[s].parent;
        }
        None
    }

    /// Indexed equivalent of [`RuntimeCore::a11y_active_descendant`]: `i`'s own subtree first,
    /// falling back to `live_named(None, key)`.
    pub(super) fn active_descendant(&self, rt: &RuntimeCore, i: usize) -> Option<usize> {
        let Some(key) = rt.tree.nodes[i].a11y.more.as_deref().and_then(|m| m.active.as_deref()) else {
            return rt.a11y_caret_active_descendant(i);
        };
        let index = self.get_index(rt);
        let end = index.ends[i];
        index
            .first_named_in(rt, key, i + 1, end, None, |_| true)
            .or_else(|| index.live_named(rt, key))
    }

    /// Indexed equivalent of [`RuntimeCore::a11y_related_target`]: nearest scope starting at
    /// `i`'s own subtree then enclosing ancestors, falling back to `live_named(None, key)`,
    /// requiring the resolved node to be live, distinct from `i`, and in the accessibility tree.
    pub(super) fn related_target(&self, rt: &RuntimeCore, i: usize, key: &str) -> Option<usize> {
        if key.is_empty() {
            return None;
        }
        let index = self.get_index(rt);
        let nodes = &rt.tree.nodes;
        let mut scope = Some(i);
        let mut skip: Option<(usize, usize)> = None;
        while let Some(s) = scope {
            let end = index.ends[s];
            if let Some(j) = index.first_named_in(rt, key, s + 1, end, skip, |j| j != i && self.in_tree(rt, j)) {
                return Some(j);
            }
            skip = Some((s + 1, end));
            scope = nodes[s].parent;
        }
        index.live_named(rt, key).filter(|&j| j != i && self.in_tree(rt, j))
    }

    #[cfg(test)]
    pub(super) fn is_built(&self) -> bool {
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
    /// True when node `i` or any of its ancestors is absent from `rt.scene`.
    unmounted: Vec<bool>,
    /// `hash_str(key)` -> ascending non-exiting node indices holding a key with that hash.
    by_key: FxHashMap<u64, Vec<usize>>,
    /// Lazily populated `hash_str(path)` -> ascending non-exiting node indices, built only when
    /// a selector can match an unkeyed/escaped/multi-segment full `Node::path`.
    by_path: OnceCell<FxHashMap<u64, Vec<usize>>>,
    /// Memoized fallback answers from `RuntimeCore::live_named(None, key)` for slash selectors
    /// containing an unkeyed (`#n`), escaped (`#!...`), or empty segment.
    slash_live: RefCell<FxHashMap<String, Option<usize>>>,
}

impl KeyIndex {
    fn build(rt: &RuntimeCore) -> Self {
        let nodes = &rt.tree.nodes;
        let n_nodes = nodes.len();
        let mut ends: Vec<usize> = (1..=n_nodes).collect();
        let mut open: Vec<usize> = Vec::new();
        let has_exiting = !rt.scene.exiting().is_empty();
        let mut exiting = if has_exiting { vec![false; n_nodes] } else { Vec::new() };
        let mut unmounted = vec![false; n_nodes];
        let mut by_key: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
        for (i, n) in nodes.iter().enumerate() {
            let is_exit = has_exiting
                && (rt.is_exiting(n.id) || n.parent.is_some_and(|p| exiting[p]));
            if is_exit {
                exiting[i] = true;
            }
            if !rt.scene.contains(n.id) || n.parent.is_some_and(|p| unmounted[p]) {
                unmounted[i] = true;
            }
            while open.last().is_some_and(|&a| Some(a) != n.parent) {
                if let Some(done) = open.pop() {
                    ends[done] = i;
                }
            }
            // Trailing nodes whose `parent` was already closed (exiting subtrees appended after
            // `present_len`) drain `open` above so `ends[]` stops at the tail boundary; leaving
            // them unopened prevents stretching live sibling spans.
            if n.parent.is_none() || open.last() == n.parent.as_ref() {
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

    fn build_paths(rt: &RuntimeCore) -> FxHashMap<u64, Vec<usize>> {
        let nodes = &rt.tree.nodes;
        let has_exiting = !rt.scene.exiting().is_empty();
        let mut exiting = if has_exiting { vec![false; nodes.len()] } else { Vec::new() };
        let mut by_path: FxHashMap<u64, Vec<usize>> = FxHashMap::with_capacity_and_hasher(nodes.len(), Default::default());
        for (i, n) in nodes.iter().enumerate() {
            if has_exiting && (rt.is_exiting(n.id) || n.parent.is_some_and(|p| exiting[p])) {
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
        rt: &RuntimeCore,
        selector: &str,
        start: usize,
        end: usize,
        skip: Option<(usize, usize)>,
        mut pred: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        if start >= end {
            return None;
        }
        let nodes = &rt.tree.nodes;
        // Every path produced by `element_path::node_path` either contains `/`, starts with `#`
        // (unkeyed `#n` or escaped `#!...`), or equals the node's own unescaped `key` (already
        // indexed in `by_key`).
        if !selector.is_empty() && !selector.contains('/') && !selector.starts_with('#') {
            let slice = self.by_key.get(&hash_str(selector))?;
            return first_in_slice(slice, start, end, skip, |j| nodes[j].named(selector) && pred(j));
        }
        let mut best: Option<usize> = None;
        for tail in tails(selector) {
            let Some(slice) = self.by_key.get(&hash_str(tail)) else { continue };
            let limit = best.unwrap_or(end);
            if let Some(j) = first_in_slice(slice, start, limit, skip, |j| nodes[j].named(selector) && pred(j)) {
                best = Some(j);
            }
        }
        let by_path = self.by_path.get_or_init(|| Self::build_paths(rt));
        if let Some(slice) = by_path.get(&hash_str(selector)) {
            let limit = best.unwrap_or(end);
            if let Some(j) = first_in_slice(slice, start, limit, skip, |j| nodes[j].named(selector) && pred(j)) {
                best = Some(j);
            }
        }
        best
    }

    /// Indexed equivalent of `rt.live_named(None, key)`.
    fn live_named(&self, rt: &RuntimeCore, key: &str) -> Option<usize> {
        if key.is_empty() {
            return None;
        }
        // Slash selectors with an unkeyed (`#n`), escaped (`#!...`), or empty segment can match
        // via `n.path.strip_suffix(key)` even when `n.named(key)` is false; delegate and cache.
        let needs_slow = key.contains('/') && key.split('/').any(|seg| seg.is_empty() || seg.starts_with('#'));
        if needs_slow {
            if let Some(&cached) = self.slash_live.borrow().get(key) {
                return cached;
            }
            let found = rt.live_named(None, key);
            self.slash_live.borrow_mut().insert(key.to_owned(), found);
            return found;
        }
        self.first_named_in(rt, key, 0, rt.tree.nodes.len(), None, |j| !self.unmounted[j])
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
    if let Some((sk0, sk1)) = skip && sk0 < end && sk1 > start {
        scan(start, sk0.min(end), &mut pred).or_else(|| scan(sk1.max(start), end, &mut pred))
    } else {
        scan(start, end, &mut pred)
    }
}

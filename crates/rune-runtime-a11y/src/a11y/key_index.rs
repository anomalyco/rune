//! Lazy key and subtree-span index for accessibility relation lookups (`El::labelled_by`,
//! `El::described_by`, `El::controls`, `El::owns`, and `El::active_descendant`).
//!
//! Without an index, each relation climbs enclosing ancestors and scans `(s + 1..nodes.len())`
//! with a per-node ancestor walk (`O(N^2)` on trees where many controls declare relations).
//! [`Relations`] builds [`KeyIndexCache`] at most once per matching tree/presence stamp, and skips
//! building it altogether when no node in the pass declares a relation. Each scoped lookup
//! binary-searches the matching CSR key bucket inside `(s + 1..ends[s])` while skipping the
//! already-checked child scope so no candidate is tested twice across ancestor climbs
//! (`O(depth * log M)`).

#[cfg(any(test, feature = "test-helpers"))]
use std::cell::Cell;
use std::cell::{OnceCell, RefCell, RefMut};

use super::node::{self, A11yModalMask};
use super::text;
use crate::runtime::semantic::SemanticView;

mod cache;

#[doc(hidden)] pub use cache::KeyIndexCache;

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
/// full [`KeyIndexCache`].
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
    index: RefCell<KeyIndexCache>,
    modal_mask: ModalMaskSource<'a>,
    precomputed: Option<&'a crate::runtime::HashMap<usize, ResolvedRels>>,
    #[cfg(any(test, feature = "test-helpers"))]
    built: Cell<bool>,
}

enum ModalMaskSource<'a> {
    /// Authoritative mask already computed by the caller (`None` means no modal is active).
    Known(Option<&'a A11yModalMask>),
    /// Computed on demand only when a `controls`/`owns` lookup runs while a modal is active.
    Lazy(OnceCell<Option<A11yModalMask>>),
}

impl<'a> Relations<'a> {
    /// Context reusing an already-computed modal visibility mask with a fresh [`KeyIndexCache`].
    #[inline]
    #[doc(hidden)] pub fn with_modal_mask(modal_mask: Option<&'a A11yModalMask>) -> Self {
        Self::with_modal_mask_and_cache(modal_mask, KeyIndexCache::default())
    }

    /// Context reusing an already-computed modal visibility mask and a persistent
    /// [`KeyIndexCache`] (retrieve it after the pass via [`Self::into_cache`]).
    #[inline]
    #[doc(hidden)] pub fn with_modal_mask_and_cache(
        modal_mask: Option<&'a A11yModalMask>,
        cache: KeyIndexCache,
    ) -> Self {
        Self {
            index: RefCell::new(cache),
            modal_mask: ModalMaskSource::Known(modal_mask),
            precomputed: None,
            #[cfg(any(test, feature = "test-helpers"))]
            built: Cell::new(false),
        }
    }

    /// Returns the owned [`KeyIndexCache`] so its buffers and built tables persist across updates.
    #[inline]
    #[doc(hidden)] pub fn into_cache(self) -> KeyIndexCache {
        self.index.into_inner()
    }

    /// Context that computes neither [`KeyIndexCache`] nor [`A11yModalMask`] unless a relation is
    /// actually queried.
    #[inline]
    #[doc(hidden)] pub fn lazy() -> Self {
        Self {
            index: RefCell::new(KeyIndexCache::default()),
            modal_mask: ModalMaskSource::Lazy(OnceCell::new()),
            precomputed: None,
            #[cfg(any(test, feature = "test-helpers"))]
            built: Cell::new(false),
        }
    }

    /// Context backed by pre-resolved relation targets cached from the last walk, keeping
    /// `scrolled_only` sticky/scroller rebuilds O(1) without constructing a [`KeyIndexCache`].
    #[inline]
    #[doc(hidden)] pub fn precomputed(map: &'a crate::runtime::HashMap<usize, ResolvedRels>) -> Self {
        Self {
            index: RefCell::new(KeyIndexCache::default()),
            modal_mask: ModalMaskSource::Lazy(OnceCell::new()),
            precomputed: Some(map),
            #[cfg(any(test, feature = "test-helpers"))]
            built: Cell::new(false),
        }
    }

    /// Resolves and snapshots any keyed or portal relations declared on node `i`, returning
    /// `None` when the node declares no relations (avoiding [`KeyIndexCache`] construction).
    #[doc(hidden)] pub fn resolve_node(
        view: SemanticView<'_>,
        i: usize,
        rels: &Self,
    ) -> Option<ResolvedRels> {
        let n = view.get_node(i)?;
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
    fn get_index(&self, view: SemanticView<'_>) -> RefMut<'_, KeyIndexCache> {
        let mut index = self.index.borrow_mut();
        let rebuilt = index.ensure(view);
        #[cfg(any(test, feature = "test-helpers"))]
        if rebuilt {
            self.built.set(true);
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        let _ = rebuilt;
        index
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
        let Some(owner_node) = view.get_node(i) else {
            return Vec::new();
        };
        if !owner_node.owns_portal() {
            return Vec::new();
        }
        let owner_path = owner_node.path.as_str();
        let mut out = Vec::new();
        let mut push_if_valid = |cand: usize| {
            if self.in_tree(view, cand)
                && !view.contains_descendant(i, cand)
                && !view.contains_descendant(cand, i)
                && !out.contains(&cand)
            {
                out.push(cand);
            }
        };
        let mut collect_root = |root: usize| {
            if root == i
                || view.subtree_exiting(root)
                || view.node(root).portal_owner_path() != Some(owner_path)
                || !node::in_tree_visible(view, root)
            {
                return;
            }
            if node::role(view, root).is_some() {
                push_if_valid(root);
                return;
            }
            if view.topo_is_synced() {
                let rp = view.is_present(root);
                let mut cur = view.walk_preorder_skip(root);
                cur.next();
                while let Some(j) = cur.next() {
                    if (rp && view.is_slot_exiting(j)) || !node::in_tree_visible(view, j) {
                        cur.skip_subtree(j);
                        continue;
                    }
                    if node::role(view, j).is_some() {
                        push_if_valid(j);
                        cur.skip_subtree(j);
                    }
                }
            } else {
                let slot_cap = view.slot_cap();
                let skip_unsynced = |from: usize| {
                    let mut k = from.saturating_add(1);
                    while k < slot_cap && (!view.is_alive(k) || view.contains_descendant(from, k)) {
                        k += 1;
                    }
                    k
                };
                let end = skip_unsynced(root);
                let mut j = root + 1;
                while j < end {
                    if !view.is_alive(j) {
                        j += 1;
                        continue;
                    }
                    if !node::in_tree_visible(view, j) {
                        j = skip_unsynced(j);
                        continue;
                    }
                    if node::role(view, j).is_some() {
                        push_if_valid(j);
                        j = skip_unsynced(j);
                        continue;
                    }
                    j += 1;
                }
            }
        };
        if let Some(roots) = view.portal_roots() {
            for &r in roots {
                collect_root(r);
            }
        } else {
            super::for_each_preorder_all(view, |r| {
                if view.node(r).portal_meta().is_some() {
                    collect_root(r);
                }
            });
        }
        out
    }

    /// Indexed equivalent of [`node::keyed`]: nearest enclosing ancestor scope starting at `i`'s
    /// parent, excluding `i` itself and exiting subtrees.
    #[doc(hidden)] pub fn keyed(&self, view: SemanticView<'_>, i: usize, key: &str) -> Option<usize> {
        if let Some(map) = self.precomputed {
            let r = map.get(&i)?;
            let m = view.get_node(i)?.a11y.more.as_deref()?;
            if m.labelled_by.as_deref() == Some(key) {
                return r.labelled_by.map(NodeIx::get);
            }
            if m.described_by.as_deref() == Some(key) {
                return r.described_by.map(NodeIx::get);
            }
            return None;
        }
        let mut index = self.get_index(view);
        let mut scope = view.node(i).parent();
        let mut skip: Option<(usize, usize)> = None;
        while let Some(s) = scope {
            if let Some(sd) = index.dfs_of(s) {
                let start = sd + 1;
                let end = index.ends[s] as usize;
                if start < end {
                    index.prepare_selector(view, key);
                    if let Some(j) = index.first_named_in(view, key, start, end, skip, |j| j != i) {
                        return Some(j);
                    }
                }
                skip = Some((start, end));
            }
            scope = view.node(s).parent();
        }
        None
    }

    /// Indexed equivalent of [`node::active_descendant`]: `i`'s own subtree first, falling back to
    /// `live_named(key)`.
    #[doc(hidden)] pub fn active_descendant(&self, view: SemanticView<'_>, i: usize) -> Option<usize> {
        let Some(key) = view.node(i)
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
        let mut index = self.get_index(view);
        if let Some(id) = index.dfs_of(i) {
            let start = id + 1;
            let end = index.ends[i] as usize;
            if start < end {
                index.prepare_selector(view, key);
                if let Some(j) = index.first_named_in(view, key, start, end, None, |_| true) {
                    return Some(j);
                }
            }
        }
        index.live_named(view, key)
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
            let m = view.get_node(i)?.a11y.more.as_deref()?;
            if m.controls.as_deref() == Some(key) {
                return r.controls.map(NodeIx::get);
            }
            if m.owns.as_deref() == Some(key) {
                return r.owns.map(NodeIx::get);
            }
            return None;
        }
        let mut index = self.get_index(view);
        let mut scope = Some(i);
        let mut skip: Option<(usize, usize)> = None;
        while let Some(s) = scope {
            if let Some(sd) = index.dfs_of(s) {
                let start = sd + 1;
                let end = index.ends[s] as usize;
                if start < end {
                    index.prepare_selector(view, key);
                    if let Some(j) = index.first_named_in(view, key, start, end, skip, |j| {
                        j != i && self.in_tree(view, j)
                    }) {
                        return Some(j);
                    }
                }
                skip = Some((start, end));
            }
            scope = view.node(s).parent();
        }
        index
            .live_named(view, key)
            .filter(|&j| j != i && self.in_tree(view, j))
    }

    /// Whether this pass built (or rebuilt) the underlying [`KeyIndexCache`].
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn is_built(&self) -> bool {
        self.built.get()
    }
}

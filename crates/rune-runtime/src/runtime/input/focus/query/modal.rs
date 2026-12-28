//! Indexed modal-mask closure, per-layer pre-order root spans, and cached base Tab candidates.
//!
//! Replaces repeated full-tree `walk_nodes()` fixed-point passes (and `O(N)` per-anchor /
//! per-portal bridge scans) during `ModalScope` construction with a single pre-resolved inverted
//! bridge map plus seed-driven `walk_preorder_skip` BFS, and retains compact per-modal root spans
//! so modal-scoped Tab, initial/lost focus, and directional focus stay `O(|modal|)` instead of
//! scanning the whole tree.

use std::ops::ControlFlow;

use super::*;
use crate::runtime::key_index::KeyIndex;

type BridgeMap = rune_core::fx::FxHashMap<usize, Vec<usize>>;

/// Invalidation stamp for [`TabBaseCache`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct TabBaseStamp {
    pub(crate) commit_gen: u64,
    pub(crate) nodes_gen: u64,
    pub(crate) present_len: usize,
    pub(crate) live_len: usize,
    pub(crate) storage_ptr: usize,
    pub(crate) modal_scope_gen: u64,
    pub(crate) modal_present: bool,
    pub(crate) modal_nodes_gen: u64,
    pub(crate) modal_layers_len: usize,
    pub(crate) live_layout_gen: u64,
    pub(crate) local_overrides_len: usize,
    pub(crate) web_focus: bool,
    pub(crate) exiting_len: usize,
}

/// Lazily populated base Tab-stop candidates for the current tree (before per-focus
/// `focus_group` representative selection and `tab_index` sorting).
#[derive(Default)]
pub(crate) struct TabBaseCache {
    pub(crate) stamp: Option<TabBaseStamp>,
    /// Whether any reachable non-disabled, non-opt-out present node carries a hosted native
    /// view (whose `takes_tab_focus()` occupancy can flip without a commit).
    pub(crate) has_native_views: bool,
    /// Present, `focus.order >= 0`, reachable Tab candidates in `walk_present()` pre-order,
    /// paired with their direct owning `focus_group`. When `has_native_views` is `true`,
    /// non-disabled, non-opt-out native views are retained regardless of current occupancy
    /// and filtered/deduplicated live on each read outside any `RefCell` borrow.
    pub(crate) entries: Vec<(usize, Option<usize>)>,
}

/// Pairwise ancestor-disjoint present roots covering every present node in one `ActiveModal`'s
/// `own` mask in exact `walk_present()` pre-order, plus any strict ancestors skipped by `hidden`
/// or `modal_exempt` that bridge to a nested `own` root.
#[derive(Default)]
pub(crate) struct ModalOwnRoots {
    pub(crate) top_roots: Vec<usize>,
    pub(crate) descend: Vec<usize>,
}

impl ModalOwnRoots {
    /// Builds compact sorted present root spans from the raw seed/bridge roots of `own`.
    pub(crate) fn from_roots(
        tree: &types::TreeState,
        own: &[bool],
        mut raw_roots: Vec<usize>,
    ) -> Self {
        if !tree.topo_is_synced() || tree.present_count() == 0 {
            return Self::default();
        }
        rune_core::sort::sort_usize(&mut raw_roots);
        raw_roots.dedup();
        let mut paths: Vec<(usize, Vec<usize>)> = Vec::with_capacity(raw_roots.len());
        for r in raw_roots {
            if !tree.is_alive(r) || !own.get(r).copied().unwrap_or(false) {
                continue;
            }
            if let Some(path) = present_path_from_root(tree, r) {
                paths.push((r, path));
            }
        }
        if paths.len() > 1 {
            // Recycled sparse `SlotId`s need not match sibling order; rank only children of
            // branching parents along `SlotTopo` so path order matches exact `walk_present()` DFS.
            let mut seen_parent: rune_core::fx::FxHashMap<usize, usize> = Default::default();
            let mut any_branch = false;
            for (_, path) in &paths {
                for w in path.windows(2) {
                    if let Some(first) = seen_parent.get_mut(&w[0]) {
                        if *first != w[1] {
                            *first = usize::MAX;
                            any_branch = true;
                        }
                    } else {
                        seen_parent.insert(w[0], w[1]);
                    }
                }
            }
            let mut sibling_rank: rune_core::fx::FxHashMap<usize, usize> = Default::default();
            if any_branch {
                let mut needed: rune_core::fx::FxHashMap<usize, usize> = Default::default();
                for (_, path) in &paths {
                    for w in path.windows(2) {
                        if seen_parent.get(&w[0]) == Some(&usize::MAX)
                            && sibling_rank.insert(w[1], usize::MAX).is_none()
                        {
                            *needed.entry(w[0]).or_insert(0) += 1;
                        }
                    }
                }
                for (p, mut rem) in needed {
                    for (rank, c) in tree.children(p).enumerate() {
                        if let Some(slot) = sibling_rank.get_mut(&c) && *slot == usize::MAX {
                            *slot = rank;
                            rem -= 1;
                            if rem == 0 { break; }
                        }
                    }
                }
            }
            paths.sort_unstable_by(|a, b| {
                for (&ca, &cb) in a.1.iter().zip(b.1.iter()) {
                    if ca != cb {
                        let ra = sibling_rank.get(&ca).copied().unwrap_or(usize::MAX);
                        let rb = sibling_rank.get(&cb).copied().unwrap_or(usize::MAX);
                        return ra.cmp(&rb).then_with(|| ca.cmp(&cb));
                    }
                }
                a.1.len().cmp(&b.1.len())
            });
        }
        let mut top_roots = Vec::with_capacity(paths.len());
        let mut descend = Vec::new();
        let mut last_top_path: Option<&[usize]> = None;
        for (r, path) in &paths {
            if let Some(tp) = last_top_path
                && path.starts_with(tp)
            {
                descend.extend_from_slice(&path[tp.len()..path.len() - 1]);
            } else {
                top_roots.push(*r);
                last_top_path = Some(path.as_slice());
            }
        }
        rune_core::sort::sort_usize(&mut descend);
        descend.dedup();
        Self { top_roots, descend }
    }
}

/// Crate-private modal-root, Tab-order, and forced-ring metadata cache on `KeyboardState`.
#[derive(Default)]
pub(crate) struct FocusIndexCache {
    pub(crate) modal_own_roots: Vec<(usize, ModalOwnRoots)>,
    pub(crate) modal_scope_gen: u64,
    pub(crate) tab_base: std::cell::RefCell<TabBaseCache>,
    /// `(stamp, any_owner)` extending `CommitState::ring_owners` to all `can_focus()` inputs.
    pub(crate) ring_meta: std::cell::Cell<Option<(TabBaseStamp, bool)>>,
}

impl FocusIndexCache {
    #[inline]
    pub(crate) fn on_modal_scope_replaced(&mut self, own_roots: Vec<(usize, ModalOwnRoots)>) {
        self.modal_own_roots = own_roots;
        self.modal_scope_gen = self.modal_scope_gen.wrapping_add(1);
    }

    pub(crate) fn rest(&mut self, has_modal: bool, idle_rest: bool) {
        *self.tab_base.get_mut() = TabBaseCache::default();
        self.ring_meta.set(None);
        if !has_modal {
            if idle_rest {
                self.modal_own_roots = Vec::new();
            } else {
                crate::runtime::rest::shrink_clear(&mut self.modal_own_roots, 4);
            }
        }
    }
}

/// Probes `path_ids` + `node_index` in `O(1)` when `fresh_input_indices` and
/// `node_index.is_synced_len(live_len)` confirm a unique bijection over `tree` (matching
/// `focus::set::fallback::find_node_at_path`). Returns `Some(slot_opt)` on an authoritative
/// unique lookup, or `None` when duplicate paths or an unsynced index require `walk_nodes()`.
#[inline]
pub(crate) fn lookup_unique_path(tree: &types::TreeState, path: &str) -> Option<Option<usize>> {
    if tree.is_empty() {
        return Some(None);
    }
    if tree.fresh_input_indices().is_none() || !tree.node_index.is_synced_len(tree.live_len()) {
        return None;
    }
    match tree.path_ids.get(path).and_then(|&id| tree.slot_of_id(id).map(|j| (id, j))) {
        Some((id, j)) if tree.get_node(j).is_some_and(|n| n.path == path && n.id == id) => {
            Some(Some(j))
        }
        Some(_) => None,
        None => Some(None),
    }
}

/// Returns the slot path `[root, ..., r]` when `r` and every ancestor are present and reach
/// `tree.root_slot()` without cycles.
pub(crate) fn present_path_from_root(tree: &types::TreeState, r: usize) -> Option<Vec<usize>> {
    let root = tree.root_slot()?;
    let mut rev = Vec::new();
    let mut cur = r;
    for _ in 0..tree.live_len() {
        if !tree.is_present(cur) {
            return None;
        }
        rev.push(cur);
        if cur == root {
            rev.reverse();
            return Some(rev);
        }
        cur = tree.parent_of(cur)?;
    }
    None
}

/// Returns `true` when `cur` is present and reaches `tree.root_slot()` through present ancestors
/// (matching `TreeState::walk_present()` reachability) without allocating.
pub(crate) fn is_present_from_root(tree: &types::TreeState, mut cur: usize) -> bool {
    let Some(root) = tree.root_slot() else {
        return false;
    };
    for _ in 0..tree.live_len() {
        if !tree.is_present(cur) {
            return false;
        }
        if cur == root {
            return true;
        }
        let Some(p) = tree.parent_of(cur) else {
            return false;
        };
        cur = p;
    }
    false
}

/// Shared read-only context for one `ModalScope` build: resolves anchor and portal bridge edges
/// once into an inverted adjacency map keyed by trigger node slot.
pub(crate) struct ModalBuildCtx<'a> {
    pub(crate) tree: &'a types::TreeState,
    pub(crate) key_index: Option<&'a KeyIndex>,
    /// Present-prefix `(modal_exempt_nodes, above_backdrops)` when `prev_summary` matches.
    pub(crate) summary: Option<(&'a [usize], &'a [usize])>,
    pub(crate) is_exiting: &'a dyn Fn(usize) -> bool,
    pub(crate) is_unmounted: &'a dyn Fn(usize) -> bool,
    /// Single-node (non-ancestor-walking) exiting/unmounted predicates used strictly on children
    /// of an already-verified live, mounted, non-exiting parent during `walk_preorder_skip`.
    pub(crate) is_self_exiting: &'a dyn Fn(usize) -> bool,
    pub(crate) is_self_unmounted: &'a dyn Fn(usize) -> bool,
    /// `Some` when `tree.topo_is_synced()`, `None` when falling back to the unsynced fixed-point
    /// loop (e.g. a direct test mutation via `nodes_replaced()` without `sync_topo()`).
    pub(crate) bridges: Option<BridgeMap>,
}

impl<'a> ModalBuildCtx<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        tree: &'a types::TreeState,
        key_index: Option<&'a KeyIndex>,
        summary: Option<(&'a [usize], &'a [usize])>,
        fresh_indices: Option<&'a types::InputIndices>,
        is_exiting: &'a dyn Fn(usize) -> bool,
        is_unmounted: &'a dyn Fn(usize) -> bool,
        is_self_exiting: &'a dyn Fn(usize) -> bool,
        is_self_unmounted: &'a dyn Fn(usize) -> bool,
    ) -> Self {
        let bridges = build_bridges(tree, key_index, summary, fresh_indices, is_exiting, is_unmounted);
        Self {
            tree,
            key_index,
            summary,
            is_exiting,
            is_unmounted,
            is_self_exiting,
            is_self_unmounted,
            bridges,
        }
    }
}

fn build_bridges(
    tree: &types::TreeState,
    key_index: Option<&KeyIndex>,
    summary: Option<(&[usize], &[usize])>,
    fresh_indices: Option<&types::InputIndices>,
    is_exiting: &dyn Fn(usize) -> bool,
    is_unmounted: &dyn Fn(usize) -> bool,
) -> Option<BridgeMap> {
    if !tree.topo_is_synced() {
        return None;
    }
    if fresh_indices.is_some() && !tree.has_above && !tree.has_portal {
        return Some(BridgeMap::default());
    }
    let mut cands = Vec::new();
    if let Some(idx) = fresh_indices {
        cands.extend_from_slice(&idx.above_overlays);
        cands.extend_from_slice(&idx.portal_roots);
        if tree.has_above {
            if let Some((_, backdrops)) = summary {
                cands.extend_from_slice(backdrops);
                for i in tree.exiting_slots() {
                    if tree.node(i).above.as_ref().is_some_and(|a| a.backdrop) {
                        cands.push(i);
                    }
                }
            } else {
                for (i, n) in tree.walk_nodes() {
                    #[cfg(any(test, feature = "test-helpers"))]
                    super::note_modal_mask_visit(1);
                    if n.above.as_ref().is_some_and(|a| a.backdrop) {
                        cands.push(i);
                    }
                }
            }
        }
    } else {
        for (i, n) in tree.walk_nodes() {
            #[cfg(any(test, feature = "test-helpers"))]
            super::note_modal_mask_visit(1);
            if n.above.is_some() || n.portal_meta().is_some() {
                cands.push(i);
            }
        }
    }
    if cands.is_empty() {
        return Some(BridgeMap::default());
    }
    rune_core::sort::sort_usize(&mut cands);
    cands.dedup();
    let mut map = BridgeMap::default();
    for i in cands {
        #[cfg(any(test, feature = "test-helpers"))]
        super::note_modal_mask_visit(1);
        let n = tree.node(i);
        if n.hidden() || is_exiting(i) || is_unmounted(i) {
            continue;
        }
        if n.above.is_some()
            && let Some(t) = super::anchor_scope_node(tree, key_index, i, &is_exiting, &is_unmounted)
        {
            map.entry(t).or_default().push(i);
        }
        if let Some(owner) = n.portal_owner_path() {
            match lookup_unique_path(tree, owner) {
                Some(Some(t)) => map.entry(t).or_default().push(i),
                Some(None) => {}
                None => {
                    for (t, cand) in tree.walk_nodes() {
                        if cand.path == owner {
                            map.entry(t).or_default().push(i);
                        }
                    }
                }
            }
        }
    }
    Some(map)
}

#[inline]
fn enqueue_bridge_dependents(
    tree: &types::TreeState,
    bridges: &BridgeMap,
    node: usize,
    mask: &mut [bool],
    queue: &mut Vec<usize>,
    members: &mut Vec<usize>,
    raw_roots: &mut Option<&mut Vec<usize>>,
    skip: &impl Fn(usize, &Node) -> bool,
) {
    let Some(deps) = bridges.get(&node) else {
        return;
    };
    for &d in deps {
        if !mask[d] && !skip(d, tree.node(d)) {
            mask[d] = true;
            queue.push(d);
            members.push(d);
            if let Some(roots) = raw_roots.as_deref_mut() {
                roots.push(d);
            }
        }
    }
}

/// Closes `mask` from the already-marked, deduplicated seed slots in `members`, appending every
/// newly reached slot to `members` (and any newly pulled bridge root to `raw_roots`).
fn close_mask(
    ctx: &ModalBuildCtx<'_>,
    mask: &mut [bool],
    members: &mut Vec<usize>,
    mut raw_roots: Option<&mut Vec<usize>>,
    skip: impl Fn(usize, &Node) -> bool,
) {
    if members.is_empty() {
        return;
    }
    if let Some(bridges) = ctx.bridges.as_ref() {
        let mut queue = members.clone();
        let mut head = 0usize;
        let has_bridges = !bridges.is_empty();
        while head < queue.len() {
            let root = queue[head];
            head += 1;
            #[cfg(any(test, feature = "test-helpers"))]
            super::note_modal_mask_visit(1);
            if has_bridges {
                enqueue_bridge_dependents(
                    ctx.tree,
                    bridges,
                    root,
                    mask,
                    &mut queue,
                    members,
                    &mut raw_roots,
                    &skip,
                );
            }
            let mut cursor = ctx.tree.walk_preorder_skip(root);
            let _ = cursor.next();
            while let Some(i) = cursor.next() {
                #[cfg(any(test, feature = "test-helpers"))]
                super::note_modal_mask_visit(1);
                if mask[i] {
                    cursor.skip_subtree(i);
                    continue;
                }
                let n = ctx.tree.node(i);
                if n.hidden() || (ctx.is_self_exiting)(i) || (ctx.is_self_unmounted)(i) || skip(i, n)
                {
                    cursor.skip_subtree(i);
                    continue;
                }
                mask[i] = true;
                members.push(i);
                if has_bridges {
                    enqueue_bridge_dependents(
                        ctx.tree,
                        bridges,
                        i,
                        mask,
                        &mut queue,
                        members,
                        &mut raw_roots,
                        &skip,
                    );
                }
            }
        }
        return;
    }
    // Unsynced `SlotTopo` fallback (e.g. `nodes_replaced()` without `sync_topo()`).
    loop {
        let mut changed = false;
        for (i, n) in ctx.tree.walk_nodes() {
            #[cfg(any(test, feature = "test-helpers"))]
            super::note_modal_mask_visit(1);
            if mask[i] || n.hidden() || skip(i, n) {
                continue;
            }
            let parent_inside = n.parent().is_some_and(|p| mask[p]);
            let anchor_inside = !parent_inside
                && super::anchor_scope_node(
                    ctx.tree,
                    ctx.key_index,
                    i,
                    &ctx.is_exiting,
                    &ctx.is_unmounted,
                )
                .is_some_and(|j| mask[j]);
            let portal_owner_inside = !parent_inside
                && !anchor_inside
                && n.portal_owner_path().is_some_and(|owner| {
                    match lookup_unique_path(ctx.tree, owner) {
                        Some(Some(j)) => mask[j],
                        Some(None) => false,
                        None => ctx
                            .tree
                            .walk_nodes()
                            .any(|(j, cand)| mask[j] && cand.path == owner),
                    }
                });
            if (parent_inside || anchor_inside || portal_owner_inside)
                && !(ctx.is_exiting)(i)
                && !(ctx.is_unmounted)(i)
            {
                mask[i] = true;
                members.push(i);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Builds the exempt-chrome mask and its sparse member list for built-in window captions and
/// `El::modal_exempt(true)` nodes, returning `None` when none exist.
pub(crate) fn build_exempt_mask(ctx: &ModalBuildCtx<'_>, extra_roots: &[usize]) -> Option<(Vec<bool>, Vec<usize>)> {
    let is_root = |i: usize, n: &Node| {
        (n.modal_exempt() || is_window_caption(ctx.tree, n))
            && !n.hidden()
            && !(ctx.is_exiting)(i)
            && !(ctx.is_unmounted)(i)
    };
    let mut members = Vec::new();
    if let Some((exempt_cands, _)) = ctx.summary {
        for &i in exempt_cands {
            #[cfg(any(test, feature = "test-helpers"))]
            super::note_modal_mask_visit(1);
            if is_root(i, ctx.tree.node(i)) {
                members.push(i);
            }
        }
        for i in ctx.tree.exiting_slots() {
            #[cfg(any(test, feature = "test-helpers"))]
            super::note_modal_mask_visit(1);
            if is_root(i, ctx.tree.node(i)) {
                members.push(i);
            }
        }
    } else {
        for (i, n) in ctx.tree.walk_nodes() {
            #[cfg(any(test, feature = "test-helpers"))]
            super::note_modal_mask_visit(1);
            if is_root(i, n) {
                members.push(i);
            }
        }
    }
    members.extend_from_slice(extra_roots);
    if members.is_empty() { return None; }
    let mut exempt = vec![false; ctx.tree.slot_cap()];
    let mut write = 0usize;
    for pos in 0..members.len() {
        let r = members[pos];
        if !exempt[r] {
            exempt[r] = true;
            members[write] = r;
            write += 1;
        }
    }
    members.truncate(write);
    close_mask(ctx, &mut exempt, &mut members, None, |_, n| {
        n.handlers.get().is_some_and(|h| h.modal.is_some())
    });
    Some((exempt, members))
}

/// Builds the live-surface mask, sparse member list, and raw closure roots for modal `index`
/// (excluding `El::modal_exempt` chrome and captions).
pub(crate) fn build_own_mask(
    ctx: &ModalBuildCtx<'_>,
    index: usize,
    exempt: Option<(&[bool], &[usize])>,
) -> (Vec<bool>, Vec<usize>, Vec<usize>) {
    let mut own = vec![false; ctx.tree.slot_cap()];
    own[index] = true;
    let mut members = vec![index];
    let mut raw_roots = vec![index];
    close_mask(ctx, &mut own, &mut members, Some(&mut raw_roots), |_, _| false);
    if let Some((ex_mask, ex_members)) = exempt {
        let synced = ctx.tree.topo_is_synced();
        let mut cleared_any = false;
        for &i in ex_members {
            if i != index && own[i] {
                own[i] = false;
                cleared_any = true;
                if synced {
                    // Preserve nested non-exempt subtrees (e.g. a modal mounted inside an exempt
                    // wrapper) so `ModalOwnRoots` retains them without pruning across `i`.
                    for c in ctx.tree.children(i) {
                        if own[c] && !ex_mask[c] {
                            raw_roots.push(c);
                        }
                    }
                }
            }
        }
        if cleared_any {
            members.retain(|&j| own[j]);
        }
    }
    (own, members, raw_roots)
}

/// Builds the isolated host mask and sparse member list for `host` excluding `own` and `exempt`.
pub(crate) fn build_host_mask(
    ctx: &ModalBuildCtx<'_>,
    host: usize,
    own: &[bool],
    exempt: Option<&[bool]>,
) -> (Vec<bool>, Vec<usize>) {
    let is_exempt = |i: usize| exempt.is_some_and(|e| e[i]);
    let mut mask = vec![false; ctx.tree.slot_cap()];
    if own[host] || is_exempt(host) {
        return (mask, Vec::new());
    }
    mask[host] = true;
    let mut members = vec![host];
    close_mask(ctx, &mut mask, &mut members, None, |i, _| own[i] || is_exempt(i));
    (mask, members)
}

/// Nodes blocked by the topmost active modal scope after excluding modals matching `skip`.
pub(crate) fn outer_blocked_excluding_with_ctx(
    ctx: &ModalBuildCtx<'_>,
    all: &[(usize, Option<usize>)],
    layers: &[ActiveModal],
    exempt: Option<(&[bool], &[usize])>,
    paint_pos: &dyn Fn(usize) -> usize,
    skip: &dyn Fn(&types::TreeState, usize) -> bool,
) -> Option<Box<[bool]>> {
    if all.len() < 2 || !layers.iter().any(|l| skip(ctx.tree, l.index)) {
        return None;
    }
    let non_menu: Vec<(usize, Option<usize>)> = all
        .iter()
        .copied()
        .filter(|&(m, _)| !skip(ctx.tree, m))
        .collect();
    if non_menu.is_empty() {
        return None;
    }
    let mut nm_members = if let Some(w) = pick_top_window_modal(
        ctx.tree,
        &non_menu,
        ctx.key_index,
        paint_pos,
        ctx.is_exiting,
        ctx.is_unmounted,
    ) {
        let (mut m, _, _) = build_own_mask(ctx, w, exempt);
        if let Some((_, ex_members)) = exempt {
            for &j in ex_members {
                m[j] = true;
            }
        }
        m
    } else {
        vec![true; ctx.tree.slot_cap()]
    };
    let ex_mask = exempt.map(|(m, _)| m);
    for (h, m) in super::resolve_modals_by_host_indexed(
        ctx.tree,
        &non_menu,
        ctx.key_index,
        paint_pos,
        ctx.is_exiting,
        ctx.is_unmounted,
    ) {
        if !nm_members[h] || !nm_members[m] {
            continue;
        }
        let (own, _, _) = build_own_mask(ctx, m, exempt);
        let (_, host_members) = build_host_mask(ctx, h, &own, ex_mask);
        for j in host_members {
            nm_members[j] = false;
        }
    }
    for slot in &mut nm_members {
        *slot = !*slot;
    }
    Some(nm_members.into_boxed_slice())
}

impl RuntimeCore {
    pub(crate) fn refresh_modal_index_inner(&mut self) {
        let nodes_gen = self.tree.nodes_gen();
        let (fresh_indices_present, key_lookups) = match self.tree.fresh_input_indices() {
            Some(indices) => {
                if indices.modal_nodes.is_empty() {
                    self.kbd.set_modal_scope(None);
                    return;
                }
                let scoped_count = indices
                    .modal_nodes
                    .iter()
                    .filter(|&&i| {
                        self.tree
                            .node(i)
                            .handlers
                            .get()
                            .and_then(|h| h.modal.as_ref())
                            .is_some_and(|m| m.scope.is_some())
                    })
                    .count();
                let above_count = if self.tree.has_above {
                    indices.above_overlays.len()
                } else {
                    0
                };
                (true, scoped_count + above_count)
            }
            None => (false, 0),
        };
        if fresh_indices_present {
            let backdrop_count = if self.tree.has_above {
                self.fresh_modal_summary().map_or(0, |(_, b)| b.len())
            } else {
                0
            };
            let total_lookups = key_lookups + backdrop_count;
            if total_lookups > 0 {
                self.tree
                    .prepare_key_index(self.commit.commit_gen(), total_lookups);
            }
        }
        let key_index = self.key_index();
        let summary = self.fresh_modal_summary();
        let fresh_indices = self.tree.fresh_input_indices();
        let is_exiting = |i: usize| self.subtree_exiting(i);
        let is_unmounted = |i: usize| self.subtree_unmounted(i);
        let is_self_exiting = |i: usize| self.is_exiting(self.tree.node(i).id);
        let is_self_unmounted = |i: usize| !self.scene_contains_at(i, self.tree.node(i).id);
        let built = if let Some(indices) = fresh_indices {
            ModalScope::build_indexed(
                &self.tree,
                nodes_gen,
                &mut indices.modal_nodes.iter().copied(),
                self.paint.layer_paint_order(),
                key_index,
                summary,
                Some(indices),
                &is_exiting,
                &is_unmounted,
                &is_self_exiting,
                &is_self_unmounted,
            )
        } else {
            ModalScope::build_indexed(
                &self.tree,
                nodes_gen,
                &mut self.tree.walk_nodes().map(|(i, _)| i),
                self.paint.layer_paint_order(),
                key_index,
                summary,
                None,
                &is_exiting,
                &is_unmounted,
                &is_self_exiting,
                &is_self_unmounted,
            )
        };
        match built {
            Some((scope, own_roots)) => self.kbd.set_modal_scope_indexed(Some(scope), own_roots),
            None => self.kbd.set_modal_scope(None),
        }
    }

    /// Visits every present node in active modal `modal`'s `own` mask (reachable from
    /// `tree.root_slot()`) in exact `walk_present()` pre-order, walking only the modal's indexed root spans when
    /// `ModalOwnRoots` matches the current `nodes_gen` and synced topology.
    pub(crate) fn for_each_modal_own_present<B>(
        &self,
        modal: usize,
        mut f: impl FnMut(usize) -> ControlFlow<B>,
    ) -> Option<B> {
        let scope = self.kbd.modal_scope.as_ref()?;
        let layer = scope.layers.iter().find(|l| l.index == modal)?;
        if scope.nodes_gen == self.tree.nodes_gen()
            && self.tree.topo_is_synced()
            && let Some((_, roots)) = self
                .kbd
                .focus_index
                .modal_own_roots
                .iter()
                .find(|(idx, _)| *idx == modal)
        {
            for &r in &roots.top_roots {
                let mut cursor = self.tree.walk_preorder_skip(r);
                while let Some(j) = cursor.next() {
                    if !self.tree.is_present(j) {
                        cursor.skip_subtree(j);
                        continue;
                    }
                    if layer.own.get(j).copied().unwrap_or(false) {
                        if let ControlFlow::Break(b) = f(j) {
                            return Some(b);
                        }
                    } else if roots.descend.is_empty() || roots.descend.binary_search(&j).is_err() {
                        cursor.skip_subtree(j);
                    }
                }
            }
            return None;
        }
        for j in self.tree.walk_present() {
            if layer.own.get(j).copied().unwrap_or(false)
                && let ControlFlow::Break(b) = f(j)
            {
                return Some(b);
            }
        }
        None
    }
}

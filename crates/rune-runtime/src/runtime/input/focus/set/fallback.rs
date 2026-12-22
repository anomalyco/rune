//! Focus rescue when the focused control unmounts or becomes disabled.

use super::*;

#[inline]
fn find_node_at_path_inner(
    tree: &types::TreeState,
    nodes: &[Node],
    path: &str,
    unique: bool,
) -> Option<usize> {
    if nodes.is_empty() {
        return None;
    }
    let scan = || nodes.iter().position(|n| n.path == path);
    let found = if unique {
        match tree.path_ids.get(path).and_then(|&id| tree.slot_of_id(id).map(|j| (id, j))) {
            Some((id, j)) if nodes.get(j).is_some_and(|n| n.path == path && n.id == id) => Some(j),
            Some(_) => scan(),
            None => None,
        }
    } else {
        scan()
    };
    #[cfg(any(test, feature = "test-helpers"))]
    debug_assert_eq!(
        found,
        scan(),
        "find_node_at_path({path:?}) differed from a linear scan",
    );
    found
}

/// Returns the first index `i` in `nodes` where `nodes[i].path == path`, matching
/// `nodes.iter().position(|n| n.path == path)`.
///
/// Probes `tree.path_ids` + `tree.node_index` in O(1) on both hits and misses only when `nodes` is
/// the exact committed `tree.nodes` slice (`std::ptr::eq`) and `tree.node_index.is_synced_len`
/// confirms a unique bijection over `nodes`. Any separate slice or unsynced/duplicate-path index
/// falls back to a linear scan so first-index order is preserved and a false `None` is never
/// returned.
#[inline]
pub(in crate::runtime) fn find_node_at_path(
    tree: &types::TreeState,
    nodes: &[Node],
    path: &str,
) -> Option<usize> {
    let unique = nodes.as_ptr().addr() == tree.storage_ptr()
        && nodes.len() == tree.live_len()
        && tree.node_index.is_synced_len(nodes.len());
    find_node_at_path_inner(tree, nodes, path, unique)
}

/// `TreeState` counterpart of [`find_node_at_path`] probing `tree.path_ids` + `tree.node_index`
/// in O(1) when `node_index` is synced over all live nodes, falling back to `tree.find_slot`
/// otherwise so duplicate-path first-match order is preserved.
#[inline]
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::runtime) fn find_node_at_path_tree(
    tree: &types::TreeState,
    path: &str,
) -> Option<usize> {
    let len = tree.live_len();
    if len == 0 {
        return None;
    }
    let scan = || tree.find_slot(|n| n.path == path);
    let found = if tree.node_index.is_synced_len(len) {
        match tree.path_ids.get(path).and_then(|&id| tree.slot_of_id(id).map(|j| (id, j))) {
            Some((id, j)) if tree.get_node(j).is_some_and(|n| n.path == path && n.id == id) => Some(j),
            Some(_) => scan(),
            None => None,
        }
    } else {
        scan()
    };
    #[cfg(any(test, feature = "test-helpers"))]
    debug_assert_eq!(
        found,
        scan(),
        "find_node_at_path_tree({path:?}) differed from a linear scan",
    );
    found
}

/// Like [`find_node_at_path`], for `commit::apply` callers (`RuntimeCore::ride_from_end` and
/// `RuntimeCore::fold_limit_for`, invoked exclusively from `commit::apply::growth`) whose `nodes`
/// slice is guaranteed to be the incoming tree `tree.node_index` was just built for while
/// `tree.nodes` still holds the previous commit. Requires `tree.node_index.len() == nodes.len()` so
/// duplicate paths (where `node_index` stores the last duplicate) still fall back to a linear scan
/// and preserve first-index order.
#[inline]
pub(in crate::runtime) fn find_node_at_path_indexed(
    tree: &types::TreeState,
    nodes: &[Node],
    path: &str,
) -> Option<usize> {
    find_node_at_path_inner(tree, nodes, path, tree.node_index.len() == nodes.len())
}

impl RuntimeCore {
    /// Where focus goes when the element holding it leaves the tree or can't hold it anymore (a
    /// deleted row, a closed tab, a decided prompt, a control disabled while focused, a pane closed
    /// under it) and nothing else asked for it. It and [`Self::fallback_in_new`] (a region kept
    /// from an earlier commit, or a control rebuilt disabled) share one rule, [`rescue`], looking
    /// first inside its nearest container that survived and then further out:
    /// - **It was a Tab stop:** the next Tab stop after it in that container, else the one before,
    ///   else the container itself when it is one, then the same in the next container out; only
    ///   when no container out to the root has a Tab stop left does focus go to any control. A
    ///   keyboard user lands where Tab would go, as a desktop agent app's focus rescue does,
    ///   not on a control Tab never reaches.
    /// - **Before either:** focus that was in a roving group (on an item, or on a control inside one,
    ///   a tab's Close button) goes to another of that group's items, the next, else the previous:
    ///   the next tab, not the next tab's Close button.
    /// - **It wasn't** (an item of a roving group, a control out of the Tab order): the next control
    ///   after it that can take focus, else the one before, else the container, as a native list
    ///   hands its selection to the neighbour.
    ///
    /// Without a rescue focus fell to nothing: a screen reader went back to the window and Tab
    /// started over at its top. Windows that want focus to end with the control that held it can
    /// opt out with [`Cx::no_focus_rescue`](crate::Cx::no_focus_rescue). A modal's own focus is
    /// left to the modal machine, which returns it where it was.
    // EG2-PR7A: pre-finalize_apply (called from `sync_requested_focus`; old tree may hold moved stubs).
    #[doc(hidden)] pub fn focus_fallback(
        &self,
        nodes: &[Node],
        new_geom: types::NodeGeom<'_>,
        old_geom: types::NodeGeom<'_>,
    ) -> Option<String> {
        // A field that Escape blurred and that then closed (a comment box cancelled, gone once
        // its exit ends) counts as focused: the keyboard was on it, and nothing took focus since.
        let gone = self.kbd.focus.path().or_else(|| {
            self.kbd
                .focus
                .now_or_blurred()
                .or(self.kbd.focus.tab_start())
                .filter(|_| self.kbd.focus.keyboard())
        })?;
        // `Tx::blur` says nothing has focus: it hands nothing on, unlike Escape or a deleted row.
        if self.kbd.focus.path().is_none() && !self.kbd.focus.handoff() {
            return None;
        }
        let Some(at) = self.tree.find_path(gone, |_| true) else {
            // An offscreen field had no layout node. Only a moved node lost its path, or one whose
            // rebuilt replacement took it over: a control rebuilt disabled (Send as its prompt
            // sends) still has to hand focus on, which `fallback_in_new` does from the new tree.
            let disabled_here = nodes
                .iter()
                .enumerate()
                .any(|(j, n)| n.path == gone && !self.can_take_focus_in(nodes, j));
            if disabled_here {
                return self.fallback_in_new(gone, nodes, new_geom);
            }
            let old = self
                .tree
                .get_node(self.tree.slot_of_id(*self.tree.path_ids.get(gone)?)?)?;
            if !old.is_moved_stub() {
                return None;
            }
            return self.fallback_in_new(gone, nodes, new_geom);
        };
        // The control that held it is still in the tree, even when a model cleared its flag or a
        // commit hid it: nothing takes its keyboard. One that can't hold focus any more (disabled
        // while focused, as a Send button is while its prompt sends) hands it on as if it had left,
        // as a desktop agent app's focus rescue does; focus never falls to the window.
        if nodes
            .iter()
            .enumerate()
            .any(|(j, n)| n.path == gone && self.can_take_focus_in(nodes, j))
        {
            return None;
        }
        if self.kbd.focus.path().is_none() && self.tree.node(at).input.is_none() {
            return None;
        }
        if self.modal_containing(at).is_some() {
            return None;
        }
        let new: rune_core::fx::FxHashMap<&str, usize> = nodes
            .iter()
            .enumerate()
            .map(|(j, n)| (n.path.as_str(), j))
            .collect();
        // Building the new tree hands an old node's path and id to the node that replaces it and
        // leaves it without a path, so a control still here can look absent. Resolve those by id.
        let at_new = |i: usize| -> Option<usize> {
            let n = self.tree.node(i);
            if !n.path.is_empty() {
                return new.get(n.path.as_str()).copied();
            }
            self.tree
                .slot_of_id(n.id)
                .filter(|&j| nodes.get(j).is_some_and(|m| m.id == n.id))
        };
        // A node built this commit may have no box yet, and is judged by the size its old node
        // had; one laid out keeps its own box, so a collapsed or hidden control takes no focus.
        let unlaid = |j: usize| { let (w, h) = new_geom.size(&nodes[j]); w <= 0.0 && h <= 0.0 };
        let survivor = |i: usize| {
            at_new(i).filter(|&j| {
                self.locally_focusable(&nodes[j])
                    && (node_sized(nodes, new_geom, j) || (unlaid(j) && node_sized_tree(&self.tree, old_geom, i)))
                    && node_visible(nodes, j)
                    && !ancestor_disabled(nodes, j)
            })
        };
        let within = |j: usize, s: usize| {
            // Compare in the new tree where both ends are in it; a node that left keeps its old
            // path, so the scan still reaches the siblings after it.
            let (p, root) = match (at_new(j), at_new(s)) {
                (Some(p), Some(r)) => (nodes[p].path.as_str(), nodes[r].path.as_str()),
                _ => (
                    self.tree.node(j).path.as_str(),
                    self.tree.node(s).path.as_str(),
                ),
            };
            root.is_empty()
                || (p.len() > root.len() && p.starts_with(root) && p.as_bytes()[root.len()] == b'/')
        };
        // Each surviving container, nearest first, with its descendants' span in the old tree.
        let mut scopes = Vec::new();
        for s in ancestor_indices(&self.tree, self.tree.node(at).parent()) {
            if at_new(s).is_some() {
                scopes.push((
                    s,
                    (s + 1..self.tree.live_len())
                        .find(|&j| !within(j, s))
                        .unwrap_or(self.tree.live_len()),
                ));
            }
        }
        // The container itself counts after its children, when it takes focus (a list row whose
        // comment box closed under it).
        // Focus that was in a roving group (on an item, or on a control inside one: a tab's Close
        // button) goes first to another item of that group, where the keys move inside it (the
        // next tab, not the next tab's Close button).
        let home = ancestor_indices(&self.tree, self.tree.parent_of(at)).find(|&i| self.tree.node(i).focus.group).and_then(at_new);
        let item =
            |i: usize| survivor(i).filter(|&j| home.is_some() && self.group_in(nodes, j) == home);
        let tab = |i: usize| survivor(i).filter(|&j| self.tab_stop_in(nodes, j));
        let lost_tab_stop = self.tree.node(at).focus.order >= 0 && self.focus_group(at).is_none();
        rescue(lost_tab_stop, at, &scopes, &item, &tab, &survivor)
            .map(|j| nodes[j].path.to_string())
    }

    /// [`Self::focus_fallback`] when the old tree holds the part that had focus only as a moved
    /// stub (a region kept from an earlier commit, a virtual row): the nearest container of it in
    /// the new tree takes focus when it can (a diff line whose comment box closed), else its first
    /// control.
    /// A control still here that can't take focus any more (disabled while focused, inside a
    /// region kept from an earlier commit) hands it on as [`Self::focus_fallback`] does: the next
    /// control after it in its nearest container that has one, else the one before, else that
    /// container.
    #[doc(hidden)] pub fn fallback_in_new(
        &self,
        gone: &str,
        nodes: &[Node],
        new_geom: types::NodeGeom<'_>,
    ) -> Option<String> {
        if self.has_window_modal()
            || self
                .tree
                .path_ids
                .get(gone)
                .and_then(|&id| self.tree.slot_of_id(id))
                .is_some_and(|old_idx| self.modal_containing(old_idx).is_some())
            || self.kbd.modal_scope.as_ref().is_some_and(|scope| {
                scope.layers.iter().any(|l| {
                    self.tree
                        .get_node(l.index)
                        .is_some_and(|n| self.path_in_modal(l.index, &n.path, gone))
                })
            })
        {
            return None;
        }
        let can = |j: usize| {
            self.locally_focusable(&nodes[j])
                && node_shown(nodes, new_geom, j)
                && !ancestor_disabled(nodes, j)
        };
        if let Some(at) = find_node_at_path(&self.tree, nodes, gone) {
            if self.can_take_focus_in(nodes, at) {
                return None;
            }
            let mut scopes = Vec::new();
            let mut p = gone;
            while let Some(k) = p.rfind('/') {
                p = &p[..k];
                let Some(c) = find_node_at_path(&self.tree, nodes, p) else {
                    continue;
                };
                let inside = |m: usize| {
                    nodes[m].path.len() > p.len()
                        && nodes[m].path.starts_with(p)
                        && nodes[m].path.as_bytes()[p.len()] == b'/'
                };
                scopes.push((
                    c,
                    (c + 1..nodes.len())
                        .find(|&m| !inside(m))
                        .unwrap_or(nodes.len()),
                ));
            }
            let any = |m: usize| can(m).then_some(m);
            let home = self.roving_home_in(nodes, at);
            let item = |m: usize| {
                (can(m) && home.is_some() && self.group_in(nodes, m) == home).then_some(m)
            };
            let tab = |m: usize| (can(m) && self.tab_stop_in(nodes, m)).then_some(m);
            return rescue(self.tab_stop_in(nodes, at), at, &scopes, &item, &tab, &any)
                .map(|m| nodes[m].path.to_string());
        }
        let mut p = gone;
        while let Some(k) = p.rfind('/') {
            p = &p[..k];
            let Some(j) = find_node_at_path(&self.tree, nodes, p) else {
                continue;
            };
            let inside = |m: usize| {
                nodes[m].path.len() > p.len()
                    && nodes[m].path.starts_with(p)
                    && nodes[m].path.as_bytes()[p.len()] == b'/'
            };
            return std::iter::once(j)
                .chain((j + 1..nodes.len()).take_while(|&m| inside(m)))
                .find(|&m| can(m))
                .map(|m| nodes[m].path.to_string());
        }
        None
    }

    /// `TreeState` counterpart of [`Self::fallback_in_new`].
    #[doc(hidden)] pub fn fallback_in_new_tree(
        &self,
        gone: &str,
        tree: &types::TreeState,
        new_geom: types::NodeGeom<'_>,
    ) -> Option<String> {
        if self.has_window_modal()
            || self
                .tree
                .path_ids
                .get(gone)
                .and_then(|&id| self.tree.slot_of_id(id))
                .is_some_and(|old_idx| self.modal_containing(old_idx).is_some())
            || self.kbd.modal_scope.as_ref().is_some_and(|scope| {
                scope.layers.iter().any(|l| {
                    self.tree
                        .get_node(l.index)
                        .is_some_and(|n| self.path_in_modal(l.index, &n.path, gone))
                })
            })
        {
            return None;
        }
        let can = |j: usize| {
            self.locally_focusable(tree.node(j))
                && node_sized_tree(tree, new_geom, j)
                && node_visible_tree(tree, j)
                && !ancestor_disabled_tree(tree, j)
        };
        let path_inside = |m: usize, prefix: &str| {
            let path = tree.node(m).path.as_str();
            path.len() > prefix.len()
                && path.starts_with(prefix)
                && path.as_bytes()[prefix.len()] == b'/'
        };
        let collect_descendants = |root: usize, prefix: &str| -> Vec<usize> {
            if tree.topo_is_synced() {
                tree.walk_preorder(root).skip(1).filter(|&m| path_inside(m, prefix)).collect()
            } else {
                tree.walk_nodes()
                    .skip_while(|&(m, _)| m <= root)
                    .take_while(|&(m, _)| path_inside(m, prefix))
                    .map(|(m, _)| m)
                    .collect()
            }
        };
        if let Some(at) = tree.find_path(gone, |_| true) {
            if self.locally_focusable(tree.node(at)) && !ancestor_disabled_tree(tree, at) {
                return None;
            }
            let mut scopes: Vec<(usize, Vec<usize>)> = Vec::new();
            let mut p = gone;
            while let Some(k) = p.rfind('/') {
                p = &p[..k];
                let Some(c) = tree.find_path(p, |_| true) else {
                    continue;
                };
                scopes.push((c, collect_descendants(c, p)));
            }
            let tab_stop = |j: usize| {
                let Some(node) = tree.get_node(j) else { return false };
                if node.focus.order < 0 {
                    return false;
                }
                if node.focus.group_opt_out {
                    return true;
                }
                for i in ancestor_indices(tree, node.parent()) {
                    let an = tree.node(i);
                    if an.focus.group {
                        return false;
                    }
                    if self.takes_focus(an) {
                        return true;
                    }
                }
                true
            };
            let home = ancestor_indices(tree, tree.parent_of(at)).find(|&i| tree.node(i).focus.group);
            let web_focus = self.commit.defaults.web_focus;
            let any = |m: usize| can(m).then_some(m);
            let item = |m: usize| {
                (can(m)
                    && home.is_some()
                    && super::super::query::node_focus_group_tree(tree, m, web_focus) == home)
                    .then_some(m)
            };
            let tab = |m: usize| (can(m) && tab_stop(m)).then_some(m);
            let pass = |ok: &dyn Fn(usize) -> Option<usize>| {
                scopes.iter().find_map(|(s, members)| {
                    let (after, before) = match members.iter().position(|&m| m == at) {
                        Some(idx) => (&members[idx + 1..], &members[..idx]),
                        None => (members.as_slice(), &[][..]),
                    };
                    after
                        .iter()
                        .copied()
                        .find_map(ok)
                        .or_else(|| before.iter().rev().copied().find_map(ok))
                        .or_else(|| ok(*s))
                })
            };
            let picked = pass(&item).or_else(|| {
                if tab_stop(at) {
                    pass(&tab).or_else(|| pass(&any))
                } else {
                    pass(&any)
                }
            });
            return picked.map(|m| tree.node(m).path.to_string());
        }
        let mut p = gone;
        while let Some(k) = p.rfind('/') {
            p = &p[..k];
            let Some(j) = tree.find_path(p, |_| true) else {
                continue;
            };
            return std::iter::once(j)
                .chain(collect_descendants(j, p))
                .find(|&m| can(m))
                .map(|m| tree.node(m).path.to_string());
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare_node(id: u64, path: &str) -> Node {
        Node {
            id: rune_motion::NodeId(id),
            path: types::NodePath::from(path),
            key: types::NodeKey::NONE,
            handlers: Default::default(),
            cold: types::NodeColdSlot::NONE,
            vis: crate::el::Visual::default(),
            taffy: rune_layout::SlotId::default(),
            epoch: 1,
            flags: types::NodeFlags::default(),
            parent_idx: types::ParentIdx::from_option(None),
            role_tag: crate::el::RoleTag::GROUP,
            vis_flags: crate::el::VisualFlags::default(),
            hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
            motion_idx: types::NodeTables::DEFAULT_MOTION,
            geom_flags: types::NodeGeomFlags::ZERO,
            layout_flags: types::NodeLayoutFlags::default(),
            lang_idx: types::NodeTables::NO_LANG,
        }
    }

    fn synced_tree(specs: &[(u64, &str)]) -> types::TreeState {
        let mut tree = types::TreeState::new();
        for &(id, p) in specs {
            tree.push_node_for_test(bare_node(id, p));
        }
        tree.node_index.rebuild(specs.len());
        for (i, &(id, p)) in specs.iter().enumerate() {
            tree.path_ids.insert(types::NodePath::from(p), rune_motion::NodeId(id));
            tree.node_index.insert(rune_motion::NodeId(id), i);
        }
        tree.node_index.mark_synced(specs.len());
        tree
    }

    #[test]
    fn find_node_at_path_rejects_separate_slice_with_matching_endpoints() {
        let mut tree = synced_tree(&[(1, "a"), (2, "b"), (3, "c"), (4, "d")]);
        assert_eq!(find_node_at_path_tree(&tree, "c"), Some(2));
        assert_eq!(find_node_at_path_tree(&tree, "x"), None);
        assert_eq!(find_node_at_path(&tree, &[], "a"), None);

        // Independent slice `[A, X, C, D]`: matching len/endpoints must still find `X` at 1,
        // whether or not `X` is already registered in `path_ids`.
        let replaced = [bare_node(1, "a"), bare_node(9, "x"), bare_node(3, "c"), bare_node(4, "d")];
        assert_eq!(find_node_at_path(&tree, &replaced, "x"), Some(1));
        tree.path_ids.insert(types::NodePath::from("x"), rune_motion::NodeId(9));
        assert_eq!(find_node_at_path(&tree, &replaced, "x"), Some(1));

        // Independent slice `[A, C, C, D]`: matching len/endpoints must return first `C` (1), not 2.
        let duplicated = [bare_node(1, "a"), bare_node(3, "c"), bare_node(3, "c"), bare_node(4, "d")];
        assert_eq!(find_node_at_path(&tree, &duplicated, "c"), Some(1));

        // Duplicate-path tree keeps `node_index.len() < nodes.len()`, so both helpers scan first match.
        let dup_tree = synced_tree(&[(1, "a"), (3, "c"), (3, "c"), (4, "d")]);
        assert_eq!(find_node_at_path_tree(&dup_tree, "c"), Some(1));
        assert_eq!(find_node_at_path_indexed(&dup_tree, &duplicated, "c"), Some(1));

        // Incoming slice whose `node_index` was rebuilt (while `tree.nodes` holds the prior commit).
        tree.node_index.rebuild(replaced.len());
        for (i, n) in replaced.iter().enumerate() {
            tree.node_index.insert(n.id, i);
        }
        assert_eq!(find_node_at_path_indexed(&tree, &replaced, "x"), Some(1));
        assert_eq!(find_node_at_path_indexed(&tree, &replaced, "b"), None);
        // Prior committed tree is no longer synced, so `find_node_at_path_tree` falls back to scanning.
        assert_eq!(find_node_at_path_tree(&tree, "b"), Some(1));
    }
}

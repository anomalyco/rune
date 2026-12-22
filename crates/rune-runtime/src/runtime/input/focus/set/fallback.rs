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
    #[doc(hidden)] pub fn focus_fallback(
        &self,
        old_view: &types::OldTreeView<'_>,
        new_geom: types::NodeGeom<'_>,
        _old_geom: types::NodeGeom<'_>,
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
        let slots = self.tree.slots_slice();
        if self.tree.walk_present_nodes().any(|(j, n)| n.path == gone && self.can_take_focus_in(slots, j)) {
            return None;
        }
        let disabled_here = self.tree.walk_present_nodes().any(|(j, n)| n.path == gone && !self.can_take_focus_in(slots, j));
        let old_at = old_view.old_slot_in_undo_by_path(gone).or_else(|| {
            self.tree.path_ids.get(gone).and_then(|&id| {
                old_view.old_slot_by_id(id, self.tree.slot_of_id(id))
                    .filter(|&s| old_view.old_node(s).is_some_and(|n| n.path == gone))
            })
        }).or_else(|| {
            self.tree.find_slot(|n| n.path == gone)
                .filter(|&s| old_view.old_node(s).is_some_and(|n| n.path == gone))
        });
        let Some(at) = old_at else {
            return if disabled_here {
                self.fallback_in_new_tree(gone, &self.tree, new_geom)
            } else {
                None
            };
        };
        let Some(old_node) = old_view.old_node(at) else { return None };
        if self.kbd.focus.path().is_none() && old_node.input.is_none() {
            return None;
        }
        if self.kbd.modal_containing(at).is_some() {
            return None;
        }
        // Build ordered pre-commit subtree walk for `rescue` so sparse SlotIds preserve exact
        // sibling/ancestor focus-rescue priority (next sibling -> previous sibling -> container).
        let mut old_order: Vec<usize> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        if let Some(root) = old_view.old_root_slot() {
            stack.push(root);
            while let Some(s) = stack.pop() {
                if !old_view.was_alive(s) { continue; }
                old_order.push(s);
                for c in old_view.old_children_rev(s) {
                    if old_view.was_alive(c) {
                        stack.push(c);
                    }
                }
            }
        }
        let Some(at_pos) = old_order.iter().position(|&s| s == at) else {
            return self.fallback_in_new_tree(gone, &self.tree, new_geom);
        };
        let at_new = |pos: usize| -> Option<usize> {
            let s = old_order[pos];
            let on = old_view.old_node(s)?;
            if self.tree.is_present(s) && self.tree.node(s).id == on.id {
                return Some(s);
            }
            self.tree.slot_of_id(on.id).filter(|&j| self.tree.is_present(j) && self.tree.node(j).id == on.id)
        };
        let survivor = |pos: usize| {
            let s = old_order[pos];
            at_new(pos).filter(|&j| {
                let unlaid = { let (w, h) = new_geom.size(self.tree.node(j)); w <= 0.0 && h <= 0.0 };
                let old_sized = old_view.old_node(s).is_some_and(|on| {
                    let (w, h) = _old_geom.size_old(old_view, on);
                    w > 0.0 && h > 0.0
                });
                self.locally_focusable(self.tree.node(j))
                    && (node_sized_tree(&self.tree, new_geom, j) || (unlaid && old_sized))
                    && node_visible_tree(&self.tree, j)
                    && !ancestor_disabled_tree(&self.tree, j)
            })
        };
        let mut scopes = Vec::new();
        for anc in std::iter::successors(old_node.parent(), |&p| old_view.old_parent_of(p)) {
            if let Some(s_pos) = old_order.iter().position(|&s| s == anc)
                && at_new(s_pos).is_some()
            {
                let end = (s_pos + 1..old_order.len())
                    .find(|&k| !old_view.old_contains_descendant(anc, old_order[k]))
                    .unwrap_or(old_order.len());
                scopes.push((s_pos, end));
            }
        }
        let home = std::iter::successors(old_node.parent(), |&p| old_view.old_parent_of(p))
            .find(|&i| old_view.old_node(i).is_some_and(|n| n.focus.group))
            .and_then(|g| old_order.iter().position(|&s| s == g))
            .and_then(at_new);
        let old_in_group = std::iter::successors(old_node.parent(), |&p| old_view.old_parent_of(p))
            .any(|p| old_view.old_node(p).is_some_and(|n| n.focus.group));
        let item = |pos: usize| survivor(pos).filter(|&j| home.is_some() && self.group_in(slots, j) == home);
        let tab = |pos: usize| survivor(pos).filter(|&j| self.tab_stop_in(slots, j));
        let lost_tab_stop = old_node.focus.order >= 0 && !old_in_group;
        rescue(lost_tab_stop, at_pos, &scopes, &item, &tab, &survivor)
            .map(|j| self.tree.node(j).path.to_string())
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

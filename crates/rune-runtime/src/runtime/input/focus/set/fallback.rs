//! Focus rescue when the focused control unmounts or becomes disabled.

use super::*;

/// Returns the first index `i` in `nodes` where `nodes[i].path == path`, matching
/// `nodes.iter().position(|n| n.path == path)`.
///
/// Probes `tree.path_ids` + `tree.node_index` in O(1) on both hits and misses when `node_index`
/// uniquely covers `nodes`: either `nodes` is the committed `tree.nodes` slice with a synced index
/// (`is_synced_len`), or an incoming measure/apply slice with `node_index.len() == nodes.len()` and
/// matching endpoints (matching `TreeState::find_path` and `focus::sync::any_node_at_path`). Falls
/// back to a linear scan on duplicate paths (where `node_index` stores the last duplicate),
/// stale/mismatched indices, or unverified slices so first-index order is preserved and a false
/// `None` is never returned.
#[inline]
pub(in crate::runtime) fn find_node_at_path(
    tree: &types::TreeState,
    nodes: &[Node],
    path: &str,
) -> Option<usize> {
    if nodes.is_empty() {
        return None;
    }
    let last = nodes.len() - 1;
    let same_slice = std::ptr::eq(nodes, tree.nodes.as_slice());
    let unique = if same_slice {
        tree.node_index.is_synced_len(nodes.len())
    } else {
        tree.node_index.len() == nodes.len()
            && tree.node_index.get(&nodes[0].id) == Some(&0)
            && (last == 0 || tree.node_index.get(&nodes[last].id) == Some(&last))
    };
    let scan = || nodes.iter().position(|n| n.path == path);
    let found = if unique {
        match tree.path_ids.get(path).and_then(|id| tree.node_index.get(id).map(|&j| (*id, j))) {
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
                .nodes
                .get(*self.tree.node_index.get(self.tree.path_ids.get(gone)?)?)?;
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
                .node_index
                .get(&n.id)
                .copied()
                .filter(|&j| nodes.get(j).is_some_and(|m| m.id == n.id))
        };
        // A node built this commit may have no box yet, and is judged by the size its old node
        // had; one laid out keeps its own box, so a collapsed or hidden control takes no focus.
        let unlaid = |j: usize| { let (w, h) = new_geom.size(&nodes[j]); w <= 0.0 && h <= 0.0 };
        let survivor = |i: usize| {
            at_new(i).filter(|&j| {
                self.locally_focusable(&nodes[j])
                    && (node_sized(nodes, new_geom, j) || (unlaid(j) && node_sized(&self.tree.nodes, old_geom, i)))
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
        for s in ancestor_indices(&self.tree.nodes, self.tree.node(at).parent()) {
            if at_new(s).is_some() {
                scopes.push((
                    s,
                    (s + 1..self.tree.nodes.len())
                        .find(|&j| !within(j, s))
                        .unwrap_or(self.tree.nodes.len()),
                ));
            }
        }
        // The container itself counts after its children, when it takes focus (a list row whose
        // comment box closed under it).
        // Focus that was in a roving group (on an item, or on a control inside one: a tab's Close
        // button) goes first to another item of that group, where the keys move inside it (the
        // next tab, not the next tab's Close button).
        let home = self.roving_home_in(&self.tree.nodes, at).and_then(at_new);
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
                .and_then(|id| self.tree.node_index.get(id).copied())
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
}

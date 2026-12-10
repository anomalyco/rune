//! Focus queries: what may take focus, rings, groups, the Tab order and focus rescue.

use super::*;

impl focus_machine::KeyboardState {
    #[inline]
    pub(in crate::runtime) fn active_modal(&self) -> Option<usize> {
        self.modal_scope
            .as_ref()
            .and_then(|m| m.layers.last())
            .map(|l| l.index)
    }

    #[inline]
    pub(in crate::runtime) fn has_window_modal(&self) -> bool {
        self.modal_scope
            .as_ref()
            .is_some_and(|m| m.has_window_modal)
    }

    #[inline]
    pub(in crate::runtime) fn window_modal(&self) -> Option<usize> {
        self.modal_scope
            .as_ref()?
            .layers
            .iter()
            .rev()
            .find(|l| l.host.is_none())
            .map(|l| l.index)
    }

    #[inline]
    pub(in crate::runtime) fn is_active_modal(&self, i: usize) -> bool {
        self.modal_scope
            .as_ref()
            .is_some_and(|m| m.layers.iter().any(|l| l.index == i))
    }

    #[inline]
    pub(in crate::runtime) fn is_scoped_modal(&self, i: usize) -> bool {
        self.modal_scope
            .as_ref()
            .is_some_and(|m| m.layers.iter().any(|l| l.index == i && l.host.is_some()))
    }

    /// Whether node `i` is inside active modal `modal`'s own live surface.
    #[inline]
    pub(in crate::runtime) fn modal_own_member(&self, modal: usize, i: usize) -> bool {
        self.modal_scope
            .as_ref()
            .and_then(|m| m.layers.iter().find(|l| l.index == modal))
            .is_some_and(|l| l.own.get(i).copied().unwrap_or(false))
    }

    /// The innermost active modal layer whose own surface contains node `i`.
    #[inline]
    pub(in crate::runtime) fn modal_containing(&self, i: usize) -> Option<usize> {
        self.modal_scope
            .as_ref()?
            .layers
            .iter()
            .rev()
            .find(|l| l.own.get(i).copied().unwrap_or(false))
            .map(|l| l.index)
    }

    /// Node `i` is inside the open modal's scope, or no modal is open.
    #[inline]
    pub(in crate::runtime) fn modal_member(&self, i: usize) -> bool {
        self.modal_scope
            .as_ref()
            .is_none_or(|m| m.members.get(i).copied().unwrap_or(false))
    }

    /// Input may reach node `i`: it's outside any `El::inert` subtree and not behind a modal.
    #[inline]
    pub(in crate::runtime) fn allowed(&self, nodes: &[Node], i: usize) -> bool {
        nodes.get(i).is_some_and(|n| !n.inert()) && self.modal_member(i)
    }
}

impl RuntimeCore {
    #[inline]
    pub(crate) fn active_modal(&self) -> Option<usize> {
        self.kbd
            .active_modal()
            .filter(|&i| i < self.tree.nodes.len())
    }

    pub(crate) fn active_modals(&self) -> Vec<usize> {
        let len = self.tree.nodes.len();
        self.kbd
            .modal_scope
            .as_ref()
            .map(|m| {
                m.layers
                    .iter()
                    .map(|l| l.index)
                    .filter(|&i| i < len)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[inline]
    pub(crate) fn has_window_modal(&self) -> bool {
        self.kbd.has_window_modal()
    }

    #[inline]
    pub(crate) fn window_modal(&self) -> Option<usize> {
        self.kbd
            .window_modal()
            .filter(|&i| i < self.tree.nodes.len())
    }

    #[inline]
    pub(crate) fn is_active_modal(&self, i: usize) -> bool {
        self.kbd.is_active_modal(i)
    }

    #[inline]
    pub(crate) fn is_scoped_modal(&self, i: usize) -> bool {
        self.kbd.is_scoped_modal(i)
    }

    #[inline]
    pub(crate) fn modal_own_member(&self, modal: usize, i: usize) -> bool {
        self.kbd.modal_own_member(modal, i)
    }

    #[inline]
    pub(crate) fn modal_containing(&self, i: usize) -> Option<usize> {
        self.kbd
            .modal_containing(i)
            .filter(|&m| m < self.tree.nodes.len())
    }

    #[inline]
    pub(crate) fn has_active_modal_path(&self, path: &str) -> bool {
        self.kbd.modal_scope.as_ref().is_some_and(|m| {
            m.layers
                .iter()
                .any(|l| self.tree.nodes.get(l.index).is_some_and(|n| n.path == path))
        })
    }

    /// Innermost active modal layer containing the current focus, if any.
    #[inline]
    pub(in crate::runtime) fn focused_modal_layer(&self) -> Option<usize> {
        self.focused_index().and_then(|f| self.modal_containing(f))
    }

    /// Modal layer currently trapping Tab (and owning app-level paste): the innermost active modal
    /// containing focus, else the active whole-window modal.
    #[inline]
    pub(in crate::runtime) fn modal_tab_scope(&self) -> Option<usize> {
        self.focused_modal_layer().or_else(|| self.window_modal())
    }

    /// Modal layer that Escape should dismiss: the innermost active modal containing focus, else
    /// the whole-window modal when focus is outside every scoped modal, else the topmost active
    /// modal when nothing is focused.
    #[inline]
    pub(in crate::runtime) fn escape_modal(&self) -> Option<usize> {
        if self.focused_index().is_some() {
            self.focused_modal_layer().or_else(|| self.window_modal())
        } else {
            let len = self.tree.nodes.len();
            self.kbd.modal_scope.as_ref().and_then(|scope| {
                scope
                    .layers
                    .iter()
                    .enumerate()
                    .filter(|&(_, layer)| layer.index < len)
                    .max_by_key(|&(pos, layer)| {
                        let rank = crate::runtime::commit::portal::effective_escape_band(
                            &self.tree,
                            layer.index,
                        )
                        .unwrap_or(crate::EscapeBand::DEFAULT)
                        .rank();
                        (rank, pos)
                    })
                    .map(|(_, layer)| layer.index)
            })
        }
    }

    /// Whether node `i` is blocked by modal(s), all of which are menu modals.
    pub(crate) fn blocked_only_by_menu_modal(&self, i: usize) -> bool {
        if i >= self.tree.nodes.len() {
            return false;
        }
        let Some(scope) = self.kbd.modal_scope.as_ref() else {
            return false;
        };
        if scope.members.get(i).copied().unwrap_or(false) {
            return false;
        }
        let mut any_blocker = false;
        for layer in &scope.layers {
            let blocks = match &layer.host_nodes {
                Some(hn) => hn.get(i).copied().unwrap_or(false),
                None => !layer.own.get(i).copied().unwrap_or(false),
            };
            if blocks {
                any_blocker = true;
                if !self.is_menu_modal(layer.index) {
                    return false;
                }
            }
        }
        any_blocker
    }

    /// Node `i` is inside the open modal's scope, or no modal is open.
    #[inline]
    pub(crate) fn modal_member(&self, i: usize) -> bool {
        self.kbd.modal_member(i)
    }

    /// Input may reach node `i`: it's outside any `El::inert` subtree and not behind a modal.
    #[inline]
    pub(crate) fn allowed(&self, i: usize) -> bool {
        self.kbd.allowed(&self.tree.nodes, i)
    }

    /// `El::focusable`, or under `Cx::web_focus` a pressable control that didn't opt out.
    pub(crate) fn takes_focus(&self, n: &Node) -> bool {
        if n.focus.disabled || n.focus.opt_out {
            return false;
        }
        n.focus.enabled
            || n.native_view
                .as_ref()
                .is_some_and(crate::NativeView::takes_tab_focus)
            || (self.commit.defaults.web_focus
                && n.handlers.on_press.is_some()
                && PRESSABLE_ROLES.binary_search(&n.role()).is_ok())
    }

    /// Whether a pointer press may focus non-textbox node `n`: false when marked
    /// [`El::keyboard_focus_only`], or under [`Cx::keyboard_focus_only`] unless marked
    /// [`El::focus_on_press`].
    #[inline]
    pub(in crate::runtime) fn allows_press_focus(&self, n: &Node) -> bool {
        match n.focus.press_focus {
            crate::el::PressFocus::Default => !self.commit.defaults.keyboard_focus_only,
            crate::el::PressFocus::KeyboardOnly => false,
            crate::el::PressFocus::OnPress => true,
        }
    }

    /// Whether `n` itself (ignoring ancestors) can take keyboard focus or is an editable text
    /// field that has not opted out (`El::disabled`, `El::focusable(false)`).
    pub(super) fn locally_focusable(&self, n: &Node) -> bool {
        !n.focus.disabled
            && !n.focus.opt_out
            && (self.takes_focus(n) || n.input.as_ref().is_some_and(|s| s.access.is_some()))
    }

    /// Whether node `i` in `nodes` can take keyboard focus itself or is an editable text field
    /// that has not opted out (`El::disabled`, `El::focusable(false)`) and is not inside a
    /// hard-disabled ancestor (`El::disabled`).
    pub(super) fn can_take_focus_in(&self, nodes: &[Node], i: usize) -> bool {
        self.locally_focusable(&nodes[i]) && !ancestor_disabled(nodes, i)
    }

    pub(crate) fn can_focus(&self, i: usize) -> bool {
        self.locally_focusable(&self.tree.nodes[i])
            && self.reachable(i)
            && !ancestor_disabled(&self.tree.nodes, i)
    }

    /// Whether `i` can take focus once any modal covering it closes (same as [`Self::can_focus`]
    /// without the active modal's membership check).
    pub(in crate::runtime::input) fn can_focus_unblocked(&self, i: usize) -> bool {
        self.locally_focusable(&self.tree.nodes[i])
            && !self.tree.nodes[i].inert()
            && node_sized(&self.tree.nodes, i)
            && !self.subtree_exiting(i)
            && node_visible(&self.tree.nodes, i)
            && !ancestor_disabled(&self.tree.nodes, i)
    }

    /// Shown, sized, not exiting and not behind a modal.
    pub(in crate::runtime::input) fn reachable(&self, i: usize) -> bool {
        self.allowed(i)
            && node_sized(&self.tree.nodes, i)
            && !self.subtree_exiting(i)
            && node_visible(&self.tree.nodes, i)
    }

    /// Whether Return goes to focused element `i` rather than the default button: a focused
    /// link, a `focus_highlight` row, an element opted in with [`El::press_on_return`], or an
    /// item of a menu, list, tree or grid group. Under [`Cx::press_on_return`] or
    /// [`Cx::web_focus`], any focused focusable control with `on_press` activates on Return too.
    pub(super) fn takes_return(&self, i: usize) -> bool {
        let n = &self.tree.nodes[i];
        self.edit.link_focused(n)
            || n.focus.highlight.is_some()
            || ((n.focus.press_on_return
                || self.commit.defaults.press_on_return
                || self.commit.defaults.web_focus)
                && n.handlers.on_press.is_some()
                && self.takes_focus(n))
            || self.focus_group(i).is_some_and(|g| {
                LIST_ROLES.contains(&self.tree.nodes[g].role())
                    || VERTICAL_ROLES.contains(&self.tree.nodes[g].role())
            })
    }

    /// In `nodes` (a tree being committed), whether node `j` is a Tab stop: in the Tab order
    /// (`El::tab_index` not negative) and not an item of a roving focus group, whatever it can take
    /// now (a control just disabled still was one).
    pub(super) fn tab_stop_in(&self, nodes: &[Node], j: usize) -> bool {
        let Some(node) = nodes.get(j) else {
            return false;
        };
        if node.focus.order < 0 {
            return false;
        }
        for i in ancestor_indices(nodes, node.parent()) {
            if nodes[i].focus.group {
                return false;
            }
            if self.takes_focus(&nodes[i]) {
                return true;
            }
        }
        true
    }

    /// In `nodes`, the focus group `j` is an item of, as [`Self::focus_group`] finds it in the
    /// committed tree.
    pub(super) fn group_in(&self, nodes: &[Node], j: usize) -> Option<usize> {
        for i in ancestor_indices(nodes, nodes.get(j)?.parent()) {
            if nodes[i].focus.group {
                return Some(i);
            }
            if self.takes_focus(&nodes[i]) {
                return None;
            }
        }
        None
    }

    /// In `nodes`, the nearest roving focus group around `j`: the one it is an item of, or the one
    /// whose item holds it (a tab's Close button is in its tab strip's group).
    pub(super) fn roving_home_in(&self, nodes: &[Node], j: usize) -> Option<usize> {
        ancestor_indices(nodes, nodes.get(j)?.parent()).find(|&i| nodes[i].focus.group)
    }

    /// The focus group `i` is an item of. A control inside an item (a tab's close button) is
    /// no item: it's a Tab stop of its own, as an HTML button inside a roving `tablist` is.
    pub(crate) fn focus_group(&self, i: usize) -> Option<usize> {
        self.group_in(&self.tree.nodes, i)
    }

    /// The `focus_highlight` row that `i` (a pointer target) belongs to.
    pub(in crate::runtime) fn highlight_row(&self, i: usize) -> Option<usize> {
        for j in ancestor_indices(&self.tree.nodes, Some(i)) {
            let n = &self.tree.nodes[j];
            if self.takes_focus(n) {
                return (n.focus.highlight.is_some() && self.can_focus(j)).then_some(j);
            }
        }
        None
    }

    #[inline]
    pub(in crate::runtime) fn highlight_visible(&self, i: usize) -> bool {
        self.kbd.highlight_visible(&self.tree.nodes, i)
    }

    /// Focus is on node `i` or inside it (CSS `:focus-within`), however it got there.
    #[inline]
    pub(in crate::runtime) fn focus_within(&self, i: usize) -> bool {
        self.kbd.focus_within(&self.tree.nodes, i)
    }

    pub(in crate::runtime) fn focus_ring_visible(&self, i: usize) -> bool {
        // `Cx::force_focus_rings`: the ring of whichever control owns node `i`.
        if self.commit.defaults.force_focus_rings {
            return ancestor_indices(&self.tree.nodes, Some(i)).any(|j| self.can_focus(j));
        }
        if !self.kbd.focus.keyboard() {
            return false;
        }
        self.focus_ring_owner_focused(i)
    }

    /// Whether node `i` or its owning focusable ancestor currently holds focus, independent of
    /// input modality. Stops at the nearest `takes_focus` node so a nested control never inherits
    /// an enclosing control's focus.
    #[inline]
    pub(in crate::runtime) fn focus_ring_owner_focused(&self, i: usize) -> bool {
        for j in ancestor_indices(&self.tree.nodes, Some(i)) {
            if self.kbd.focus.is(&self.tree.nodes[j].path) {
                return true;
            }
            // A nested focusable owns its ring, never inherit another control's focus.
            if self.takes_focus(&self.tree.nodes[j]) {
                return false;
            }
        }
        false
    }

    /// Whether node `i`'s `El::focus_within_ring` / `El::focus_visible_within_ring` is active,
    /// accounting for `El::focus_ring_always` and descendant keys listed via
    /// `El::focus_within_ring_except`.
    #[inline]
    pub(in crate::runtime) fn within_ring_active(
        &self,
        i: usize,
        fc: &crate::el::FocusSpec,
        entered_by_keys: bool,
    ) -> bool {
        if fc.within_keyboard && !fc.ring_always && !entered_by_keys {
            return false;
        }
        let Some(focused) = self.kbd.focus.path() else {
            return false;
        };
        let path = self.tree.nodes[i].path.as_str();
        let Some(rest) = focused.strip_prefix(path) else {
            return false;
        };
        if rest.is_empty() {
            return true;
        }
        let Some(desc) = rest.strip_prefix('/') else {
            return false;
        };
        !fc.ring_except.iter().any(|key| {
            desc.split('/')
                .any(|seg| crate::runtime::element_path::segment_matches_key(seg, key))
        })
    }

    /// Active focus ring outline painted on node `i`, if any.
    #[inline]
    pub(in crate::runtime) fn node_focus_ring(
        &self,
        i: usize,
        default_ring: Option<usize>,
    ) -> Option<crate::el::Outline> {
        if default_ring == Some(i) || self.forced_default_ring(i) {
            return Some(self.default_focus_ring());
        }
        let fc = self.tree.nodes[i].focus.get()?;
        let ring = fc.ring?;
        let active = if let Some(key) = fc.ring_for.as_deref() {
            (fc.ring_always || self.kbd.focus.keyboard())
                && self.kbd.focus.path().is_some_and(|p| {
                    p.rsplit('/').next().is_some_and(|seg| {
                        crate::runtime::element_path::segment_matches_key(seg, key)
                    })
                })
        } else if fc.within {
            self.within_ring_active(i, fc, self.kbd.focus.entered_by_keys())
        } else if self.commit.defaults.force_focus_rings {
            self.focus_ring_visible(i)
        } else {
            (fc.ring_always || self.kbd.focus.keyboard()) && self.focus_ring_owner_focused(i)
        };
        active.then_some(ring)
    }

    /// The focused element that draws the default ring, if any (see `El::no_focus_ring`).
    pub(crate) fn default_ring_owner(&self) -> Option<usize> {
        if !self.kbd.focus.keyboard() {
            return None;
        }
        let i = self.focused_index()?;
        let n = &self.tree.nodes[i];
        // A focused link shows its focus with its own hover look.
        // A modal that holds focus itself (`Cx::web_focus`) shows none, as a web dialog doesn't.
        // A hosted native view that holds platform first responder draws its own native ring.
        if n.input.is_some()
            || n.focus.highlight.is_some()
            || self.edit.link_focused(n)
            || !self.can_focus(i)
            || n.native_view
                .as_ref()
                .is_some_and(|nv| self.kbd.native_view_focus.suppresses_default_ring(nv.id()))
        {
            return None;
        }
        if self.focus_group(i).is_some_and(|g| {
            LIST_ROLES.contains(&self.tree.nodes[g].role())
                || VERTICAL_ROLES.contains(&self.tree.nodes[g].role())
        }) {
            return None;
        }
        let own = self.tree.nodes.iter().enumerate().any(|(j, m)| {
            (m.focus.ring.is_some() || m.focus.ring_off) && self.focus_ring_visible(j)
        });
        (!own).then_some(i)
    }

    /// Under `Cx::force_focus_rings`, whether node `i` draws the default ring: a control that
    /// can take focus and would draw it when focused (see [`Self::default_ring_owner`]), with no
    /// ring of its own on it or on a part of it.
    pub(in crate::runtime) fn forced_default_ring(&self, i: usize) -> bool {
        if !self.commit.defaults.force_focus_rings || !self.can_focus(i) {
            return false;
        }
        let n = &self.tree.nodes[i];
        if n.input.is_some() || n.focus.highlight.is_some() || links::link_count(n) > 0 {
            return false;
        }
        if self.focus_group(i).is_some_and(|g| {
            LIST_ROLES.contains(&self.tree.nodes[g].role())
                || VERTICAL_ROLES.contains(&self.tree.nodes[g].role())
        }) {
            return false;
        }
        // A part's own ring belongs to its nearest focusable ancestor-or-self.
        !self.custom_ring_owner(i)
    }

    /// Whether some node's ring (or ring-off) resolves to `i` as its nearest focusable
    /// ancestor-or-self. Answers from a table rebuilt once per tree, so a paint asks in O(1)
    /// per painted control rather than walking every node with ring parts for each of them.
    ///
    /// The stamp is the nodes the table indexes, not the paint: `prune_exited` and a mid-commit
    /// node swap shift indices while bumping only the node generation, and every paint frame
    /// bumps the build generation without touching the tree at all.
    fn custom_ring_owner(&self, i: usize) -> bool {
        let stamp = (
            self.commit.commit_gen(),
            self.tree.nodes_gen(),
            self.tree.nodes.len(),
            self.tree.nodes.as_ptr() as usize,
        );
        let mut cache = self.commit.ring_owners.borrow_mut();
        if cache.stamp != Some(stamp) {
            cache.stamp = Some(stamp);
            cache.owners.clear();
            cache.owners.resize(self.tree.nodes.len(), false);
            #[cfg(test)]
            note_ring_scan(self.tree.nodes.len());
            for (j, n) in self.tree.nodes.iter().enumerate() {
                if (n.focus.ring.is_some() || n.focus.ring_off)
                    && let Some(owner) = self.owner_of(j)
                {
                    cache.owners[owner] = true;
                }
            }
        }
        cache.owners.get(i).copied().unwrap_or(false)
    }

    /// The nearest node at or above `j` that can take focus.
    fn owner_of(&self, j: usize) -> Option<usize> {
        ancestor_indices(&self.tree.nodes, Some(j)).find(|&k| self.can_focus(k))
    }

    /// The view's `Cx::focus_ring`, else AppKit's: 3 points just outside the border box.
    pub(in crate::runtime) fn default_focus_ring(&self) -> crate::el::Outline {
        self.commit
            .defaults
            .focus_ring
            .unwrap_or(crate::el::Outline {
                width: 3.0,
                offset: 0.0,
                color: self.host.system_accent.focus(self.env.system_dark),
            })
    }

    pub(in crate::runtime) fn tab_order(&self) -> Vec<usize> {
        let mut all: Vec<_> = (0..self.tree.nodes.len())
            .filter(|&i| self.tree.nodes[i].focus.order >= 0 && self.can_focus(i))
            .collect();
        if all
            .iter()
            .any(|&i| self.tree.nodes[i].native_view.is_some())
        {
            let mut write = 0;
            for pos in 0..all.len() {
                let i = all[pos];
                if let Some(nv) = self.tree.nodes[i].native_view.as_ref() {
                    let id = nv.id();
                    if all[pos + 1..].iter().any(|&j| {
                        self.tree.nodes[j]
                            .native_view
                            .as_ref()
                            .is_some_and(|o| o.id() == id)
                    }) {
                        continue;
                    }
                }
                all[write] = i;
                write += 1;
            }
            all.truncate(write);
        }
        // When focus sits on a `tab_index(-1)` member of a roving `focus_group` that still has at
        // least one non-negative Tab stop (for example after arrow-key roving or
        // `Cx::tab_into_view`), substitute that focused member as the group's single Tab stop so
        // Tab and Shift+Tab leave the group instead of jumping back to its fallback stop.
        let focused_neg_member = self
            .focused_index()
            .filter(|&f| self.tree.nodes[f].focus.order < 0 && self.can_focus(f))
            .and_then(|f| self.focus_group(f).map(|g| (g, f)));
        let mut order: Vec<(usize, (i32, usize))> = Vec::with_capacity(all.len());
        for &i in &all {
            let entry = match self.focus_group(i) {
                None => (i, tab_sort_key(&self.tree.nodes, i)),
                Some(g) => {
                    let chosen = all
                        .iter()
                        .copied()
                        .filter(|&j| self.focus_group(j) == Some(g))
                        .find(|&j| self.kbd.focus.is(&self.tree.nodes[j].path))
                        .or_else(|| {
                            all.iter().copied().find(|&j| {
                                self.focus_group(j) == Some(g) && self.tree.nodes[j].focus.selected
                            })
                        })
                        .or_else(|| {
                            all.iter()
                                .copied()
                                .find(|&j| self.focus_group(j) == Some(g))
                        });
                    if chosen != Some(i) {
                        continue;
                    }
                    if let Some((fg, fi)) = focused_neg_member
                        && fg == g
                    {
                        let key = if self.tree.nodes[i].focus.order > 0 {
                            (self.tree.nodes[i].focus.order, fi)
                        } else {
                            tab_sort_key(&self.tree.nodes, fi)
                        };
                        (fi, key)
                    } else {
                        (i, tab_sort_key(&self.tree.nodes, i))
                    }
                }
            };
            order.push(entry);
        }
        order.sort_unstable_by_key(|&(_, key)| key);
        order.into_iter().map(|(i, _)| i).collect()
    }

    /// Tab into a scrolled view from outside it starts where the reader is: at its first stop
    /// not above the view (Shift+Tab: its last not below it). When a stop represents a roving
    /// [`El::focus_group`](crate::El::focus_group), the chosen member stays if it still intersects
    /// the view; when scrolled off-screen (above or below), the group's first focusable member in
    /// view (Shift+Tab: its last) is picked instead, including `tab_index(-1)` group members. With
    /// no stop in or past the view, `target` (the view's first or last) stays. From inside the
    /// view, or from where a press in it left Tab's start, Tab goes on as before. Only the run of
    /// the view's stops Tab reaches next (`order[next..]`, Shift+Tab `order[..=next]`) counts, so
    /// a stop of the view placed elsewhere in the order (an explicit `tab_index`) is never jumped
    /// back to, and a stop counts as in view only inside every scrolled view around it.
    pub(in crate::runtime) fn tab_into_view(
        &self,
        order: &[usize],
        next: usize,
        from: Option<usize>,
        back: bool,
        ctx: &crate::runtime::selectable::caret_browse::TabFilterCtx,
    ) -> usize {
        let nodes = &self.tree.nodes;
        let target = order[next];
        // The outermost scrolled view around the target that focus comes into.
        let mut view = None;
        let mut up = nodes[target].parent();
        while let Some(v) = up {
            if nodes[v].scroll.is_some() && from.is_none_or(|f| !path_inside(nodes, f, v)) {
                view = Some(v);
            }
            up = nodes[v].parent();
        }
        let Some(v) = view else { return target };
        let rect = |i: usize| {
            (self.paint.drawn.len() == nodes.len())
                .then(|| self.paint.drawn[i])
                .filter(|r| r[2] > 0.0 || r[3] > 0.0)
                .map(|r| self.offset_xywh_for_presented(i, r))
        };
        // Not above (Shift+Tab: not below) each scrolled view from `j` out to `v`.
        let in_view = |j: usize| {
            let Some(r) = rect(j) else { return false };
            let mut up = nodes[j].parent();
            while let Some(s) = up {
                if nodes[s].scroll.is_some() {
                    let Some([_, top, _, h]) = rect(s) else {
                        return false;
                    };
                    if if back {
                        r[1] >= top + h - 1.0
                    } else {
                        r[1] + r[3] <= top + 1.0
                    } {
                        return false;
                    }
                }
                if s == v {
                    break;
                }
                up = nodes[s].parent();
            }
            true
        };
        // Intersects (neither above nor below) each scrolled view from `j` out to `v`.
        let overlaps_view = |j: usize| {
            let Some(r) = rect(j) else { return false };
            let mut up = nodes[j].parent();
            while let Some(s) = up {
                if nodes[s].scroll.is_some() {
                    let Some([_, top, _, h]) = rect(s) else {
                        return false;
                    };
                    if r[1] + r[3] <= top + 1.0 || r[1] >= top + h - 1.0 {
                        return false;
                    }
                }
                if s == v {
                    break;
                }
                up = nodes[s].parent();
            }
            true
        };
        let trap_modal = ctx.trap_modal_path.as_deref().and_then(|p| self.live(p));
        let layer_scope = ctx.layer_scope_path.as_deref().and_then(|p| self.live(p));
        let group_member_in_view = |g: usize| {
            let end = (g + 1..nodes.len())
                .find(|&m| nodes[m].parent() < Some(g))
                .unwrap_or(nodes.len());
            let ok = |&m: &usize| {
                self.locally_focusable(&nodes[m])
                    && path_inside(nodes, m, v)
                    && overlaps_view(m)
                    && self.focus_group(m) == Some(g)
                    && self.can_focus(m)
                    && trap_modal.is_none_or(|modal| self.modal_own_member(modal, m))
                    && layer_scope.is_none_or(|layer| path_inside(nodes, m, layer))
                    && self.tab_mode_admits(m, ctx.option_tab)
            };
            if back {
                (g + 1..end).rev().find(ok)
            } else {
                (g + 1..end).find(ok)
            }
        };
        let resolve = |j: usize| {
            if let Some(g) = self.focus_group(j) {
                if overlaps_view(j) {
                    return Some(j);
                }
                if let Some(member) = group_member_in_view(g) {
                    return Some(member);
                }
            }
            in_view(j).then_some(j)
        };
        let inside = |j: &usize| path_inside(nodes, *j, v);
        let pick = if back {
            order[..=next]
                .iter()
                .rev()
                .copied()
                .take_while(inside)
                .find_map(resolve)
        } else {
            order[next..]
                .iter()
                .copied()
                .take_while(inside)
                .find_map(resolve)
        };
        pick.unwrap_or(target)
    }
}

#[cfg(test)]
thread_local! {
    static RING_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_ring_scan(steps: usize) {
    RING_SCANS.with(|c| c.set(c.get() + steps));
}

/// Runs `f` with the ring-owner table's node visits counted from zero.
#[cfg(test)]
pub(super) fn count_ring_scans<R>(f: impl FnOnce() -> R) -> (R, usize) {
    RING_SCANS.with(|c| c.set(0));
    let out = f();
    (out, RING_SCANS.with(|c| c.get()))
}

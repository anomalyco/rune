//! Focus queries: what may take focus, rings, groups, the Tab order and focus rescue.

use super::*;

pub(crate) mod modal;
#[doc(hidden)] pub mod ring;
#[doc(hidden)] pub mod tab;

/// Per host container, the last (topmost) mounted modal wins; returns `(host, modal)` pairs
/// ordered outermost-first (ascending DFS pre-order index) so enclosing whole-window or outer-host
/// modals take precedence over nested or occluded hosts.
#[doc(hidden)] pub fn resolve_modals_by_host(tree: &types::TreeState, modals: &[(usize, Option<usize>)], paint_pos: &impl Fn(usize) -> usize, is_exiting: &impl Fn(usize) -> bool, is_unmounted: &impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
    resolve_modals_by_host_indexed(tree, modals, None, paint_pos, is_exiting, is_unmounted)
}

pub(crate) fn resolve_modals_by_host_indexed(tree: &types::TreeState, modals: &[(usize, Option<usize>)], key_index: Option<&crate::runtime::key_index::KeyIndex>, paint_pos: &dyn Fn(usize) -> usize, is_exiting: &dyn Fn(usize) -> bool, is_unmounted: &dyn Fn(usize) -> bool) -> Vec<(usize, usize)> {
    let mut by_host: Vec<(usize, usize)> = Vec::new();
    for &(m, h) in modals {
        let Some(h) = h else { continue };
        if let Some(slot) = by_host.iter_mut().find(|(eh, _)| *eh == h) {
            if modal_beats(tree, m, slot.1, key_index, paint_pos, is_exiting, is_unmounted) { slot.1 = m; }
        } else {
            by_host.push((h, m));
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut by_host, |a, b| cmp_preorder(tree, a.0, b.0).is_lt());
    by_host
}

/// Maps each candidate modal slot in `all` to its position in `paint_order`, falling back to
/// `tree.walk_nodes()` DFS pre-order for any slot absent from a non-empty `paint_order`.
/// Returns an empty map when fewer than two modals are present or `paint_order` is empty (so
/// `modal_beats` ranks candidates directly via [`cmp_preorder`] without scanning the tree).
pub(super) fn modal_paint_ranks(
    tree: &types::TreeState,
    all: &[(usize, Option<usize>)],
    paint_order: &[u32],
) -> HashMap<usize, usize> {
    let mut ranks: HashMap<usize, usize> = HashMap::default();
    if all.len() < 2 || paint_order.is_empty() {
        return ranks;
    }
    ranks.reserve(all.len());
    for &(idx, _) in all {
        ranks.entry(idx).or_insert(usize::MAX);
    }
    let mut remaining = ranks.len();
    for (pos, &p) in paint_order.iter().enumerate() {
        if let Some(slot) = ranks.get_mut(&(p as usize)) && *slot == usize::MAX {
            *slot = pos;
            remaining -= 1;
            if remaining == 0 { return ranks; }
        }
    }
    for (pos, (idx, _)) in tree.walk_nodes().enumerate() {
        if let Some(slot) = ranks.get_mut(&idx) && *slot == usize::MAX {
            *slot = pos;
            remaining -= 1;
            if remaining == 0 { break; }
        }
    }
    ranks
}

/// Resolves anchored node `overlay`'s live modal-scope target using anchor resolution, excluding
/// exiting and unmounted matches.
fn anchor_scope_node(tree: &types::TreeState, key_index: Option<&crate::runtime::key_index::KeyIndex>, overlay: usize, is_exiting: &impl Fn(usize) -> bool, is_unmounted: &impl Fn(usize) -> bool) -> Option<usize> {
    let a = tree.get_node(overlay)?.above.as_ref()?;
    let inactive = |j: usize| is_exiting(j) || is_unmounted(j);
    let found = if a.scope_key().is_some() {
        crate::runtime::anchor::scope_index_live_in_tree(tree, key_index, overlay, a, inactive)
    } else if a.rect.is_some() {
        crate::runtime::anchor::boundary_index_live_tree(tree, key_index, overlay, inactive)
    } else {
        None
    };
    found.filter(|&j| !is_exiting(j) && !is_unmounted(j))
}

/// Resolves keyed `El::modal_accessory` roots permitted by every active modal whose isolation
/// covers them (whole-window modals cover every node; scoped modals cover their host subtree).
pub(super) fn collect_accessory_roots(
    tree: &types::TreeState,
    all: &[(usize, Option<usize>)],
    key_index: Option<&crate::runtime::key_index::KeyIndex>,
    is_exiting: &dyn Fn(usize) -> bool,
    is_unmounted: &dyn Fn(usize) -> bool,
) -> Vec<usize> {
    let mut out = Vec::new();
    for &(modal_idx, _) in all {
        let Some(spec) = tree.node(modal_idx).handlers.get().and_then(|h| h.modal.as_ref()) else {
            continue;
        };
        for key in &spec.accessories {
            if key.is_empty() {
                continue;
            }
            let Some(node_idx) = super::resolve_modal_host(
                tree, modal_idx, key, key_index, is_exiting, is_unmounted,
            ) else {
                continue;
            };
            if out.contains(&node_idx) {
                continue;
            }
            let allowed_by_all = all.iter().all(|&(other_idx, other_host)| {
                let covers = match other_host {
                    None => true,
                    Some(h) => node_idx == h || super::node_in_subtree_tree(tree, node_idx, h),
                };
                if !covers {
                    return true;
                }
                tree.node(other_idx)
                    .handlers
                    .get()
                    .and_then(|h| h.modal.as_ref())
                    .is_some_and(|m| m.accessories.iter().any(|k| k == key))
            });
            if allowed_by_all {
                out.push(node_idx);
            }
        }
    }
    out
}

/// Whether an exempt node qualifies as an interactive/hit/drag surface for frame-0 occlusion tests
/// (omitting bare full-window wrappers such as `rune-frame-edges`).
pub(crate) fn is_modal_exempt_surface(n: &Node) -> bool {
    n.above.is_some()
        || n.is_portal_surface()
        || n.vis_flags.hit()
        || n.handlers.get().is_some_and(crate::el::Handlers::takes_hit)
        || n.focus.get().is_some_and(|f| f.enabled)
        || n.window_drag() != crate::el::WindowDrag::None
}

/// Nodes blocked by the topmost active non-menu modal scope beneath an open menu modal
/// (e.g. the frontmost dialog under an open menu), or `None` when no menu modal sits over a
/// non-menu modal.
#[doc(hidden)] pub fn outer_non_menu_blocked(tree: &types::TreeState, all: &[(usize, Option<usize>)], layers: &[ActiveModal], exempt: Option<&[bool]>, paint_pos: &impl Fn(usize) -> usize, is_exiting: &impl Fn(usize) -> bool, is_unmounted: &impl Fn(usize) -> bool) -> Option<Box<[bool]>> {
    let ctx = modal::ModalBuildCtx::new(tree, None, None, tree.fresh_input_indices(), is_exiting, is_unmounted, is_exiting, is_unmounted);
    let ex_members = exempt.map(|ex| {
        tree.walk_nodes().filter_map(|(i, _)| ex.get(i).copied().unwrap_or(false).then_some(i)).collect::<Vec<_>>()
    });
    modal::outer_blocked_excluding_with_ctx(&ctx, all, layers, exempt.zip(ex_members.as_deref()), paint_pos, &is_menu_modal_in)
}

#[inline] pub(super) fn is_wheel_through_modal_in(tree: &types::TreeState, i: usize) -> bool {
    tree.get_node(i).is_some_and(|n| n.handlers.get().and_then(|h| h.modal.as_ref()).is_some_and(|m| m.wheel_through))
}

impl focus_machine::KeyboardState {
    #[inline]
    #[doc(hidden)] pub fn active_modal(&self) -> Option<usize> {
        self.modal_scope
            .as_ref()
            .and_then(|m| m.layers.last())
            .map(|l| l.index)
    }

    #[inline]
    #[doc(hidden)] pub fn has_window_modal(&self) -> bool {
        self.modal_scope
            .as_ref()
            .is_some_and(|m| m.has_window_modal)
    }

    #[inline]
    #[doc(hidden)] pub fn has_modal_exempt(&self) -> bool {
        self.modal_scope.as_ref().is_some_and(|m| m.exempt.is_some())
    }

    #[inline]
    #[doc(hidden)] pub fn is_modal_exempt(&self, i: usize) -> bool {
        self.modal_scope
            .as_ref()
            .and_then(|m| m.exempt.as_deref())
            .is_some_and(|e| e.get(i).copied().unwrap_or(false))
    }

    #[inline]
    #[doc(hidden)] pub fn window_modal(&self) -> Option<usize> {
        self.modal_scope
            .as_ref()?
            .layers
            .iter()
            .rfind(|l| l.host.is_none())
            .map(|l| l.index)
    }

    #[inline]
    #[doc(hidden)] pub fn is_active_modal(&self, i: usize) -> bool {
        self.modal_scope
            .as_ref()
            .is_some_and(|m| m.layers.iter().any(|l| l.index == i))
    }

    #[inline]
    #[doc(hidden)] pub fn is_scoped_modal(&self, i: usize) -> bool {
        self.modal_scope
            .as_ref()
            .is_some_and(|m| m.layers.iter().any(|l| l.index == i && l.host.is_some()))
    }

    /// Whether node `i` is inside active modal `modal`'s own live surface.
    #[inline]
    #[doc(hidden)] pub fn modal_own_member(&self, modal: usize, i: usize) -> bool {
        self.modal_scope
            .as_ref()
            .and_then(|m| m.layers.iter().find(|l| l.index == modal))
            .is_some_and(|l| l.own.get(i).copied().unwrap_or(false))
    }

    /// The innermost active modal layer whose own surface contains node `i`.
    #[inline]
    #[doc(hidden)] pub fn modal_containing(&self, i: usize) -> Option<usize> {
        self.modal_scope
            .as_ref()?
            .layers
            .iter()
            .rfind(|l| l.own.get(i).copied().unwrap_or(false))
            .map(|l| l.index)
    }

    /// Node `i` is inside the open modal's scope, or no modal is open.
    #[inline]
    #[doc(hidden)] pub fn modal_member(&self, i: usize) -> bool {
        self.modal_scope
            .as_ref()
            .is_none_or(|m| m.members.get(i).copied().unwrap_or(false))
    }

    /// Input may reach node `i`: it's outside any `El::inert` subtree and not behind a modal.
    #[inline]
    #[doc(hidden)] pub fn allowed(&self, tree: &types::TreeState, i: usize) -> bool {
        tree.get_node(i).is_some_and(|n| !n.inert()) && self.modal_member(i)
    }
}

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn active_modal(&self) -> Option<usize> {
        self.kbd
            .active_modal()
            .filter(|&i| self.tree.is_alive(i))
    }

    #[doc(hidden)] pub fn active_modals(&self) -> Vec<usize> {
        self.kbd
            .modal_scope
            .as_ref()
            .map(|m| {
                m.layers
                    .iter()
                    .map(|l| l.index)
                    .filter(|&i| self.tree.is_alive(i))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[inline]
    #[doc(hidden)] pub fn has_window_modal(&self) -> bool {
        self.kbd.has_window_modal()
    }

    #[inline]
    #[doc(hidden)] pub fn has_modal_exempt(&self) -> bool {
        self.kbd.has_modal_exempt()
    }

    #[inline]
    #[doc(hidden)] pub fn is_modal_exempt(&self, i: usize) -> bool {
        self.kbd.is_modal_exempt(i)
    }

    #[inline]
    #[doc(hidden)] pub fn window_modal(&self) -> Option<usize> {
        self.kbd
            .window_modal()
            .filter(|&i| self.tree.is_alive(i))
    }

    #[inline]
    #[doc(hidden)] pub fn is_active_modal(&self, i: usize) -> bool {
        self.kbd.is_active_modal(i)
    }

    #[inline]
    #[doc(hidden)] pub fn is_scoped_modal(&self, i: usize) -> bool {
        self.kbd.is_scoped_modal(i)
    }

    #[inline]
    #[doc(hidden)] pub fn modal_own_member(&self, modal: usize, i: usize) -> bool {
        self.kbd.modal_own_member(modal, i)
    }

    #[inline]
    #[doc(hidden)] pub fn modal_containing(&self, i: usize) -> Option<usize> {
        self.kbd
            .modal_containing(i)
            .filter(|&m| self.tree.is_alive(m))
    }

    #[inline]
    #[doc(hidden)] pub fn has_active_modal_path(&self, path: &str) -> bool {
        self.kbd.modal_scope.as_ref().is_some_and(|m| {
            m.layers
                .iter()
                .any(|l| self.tree.get_node(l.index).is_some_and(|n| n.path == path))
        })
    }

    /// Innermost active modal layer containing the current focus, if any.
    #[inline]
    #[doc(hidden)] pub fn focused_modal_layer(&self) -> Option<usize> {
        self.focused_or_virtual_host_index().and_then(|f| self.modal_containing(f))
    }

    /// Innermost active scoped modal whose host (or own subtree, when portaled) encloses
    /// modal-exempt node `f`, following exempt portal/anchor chains.
    fn exempt_scoped_modal(&self, f: usize) -> Option<usize> {
        let scope = self.kbd.modal_scope.as_ref()?;
        let exempt = scope.exempt.as_deref().filter(|e| e.get(f).copied().unwrap_or(false))?;
        let is_exempt = |j: usize| exempt.get(j).copied().unwrap_or(false);
        let (tree, len) = (&self.tree, self.tree.live_len());
        let key_index = self.key_index();
        let (exiting, unmounted) = (|i: usize| self.subtree_exiting(i), |i: usize| self.subtree_unmounted(i));
        let (mut cur, mut hops) = (f, 0usize);
        for _ in 0..len.saturating_add(crate::runtime::anchor::MAX_ANCHOR_CHAIN) {
            if let Some(m) = scope.layers.iter().rev().find_map(|l| {
                (tree.is_alive(l.index) && l.host.is_some() && (l.index == cur || l.host == Some(cur))).then_some(l.index)
            }) {
                return Some(m);
            }
            let n = tree.get_node(cur)?;
            if hops < crate::runtime::anchor::MAX_ANCHOR_CHAIN
                && let Some(next) = n.portal_owner_path()
                    .and_then(|o| self.tree.index_of_path(o))
                    .filter(|&j| j != cur && !exiting(j) && !unmounted(j) && is_exempt(j))
                    .or_else(|| {
                        anchor_scope_node(tree, key_index, cur, &exiting, &unmounted)
                            .filter(|&j| is_exempt(j))
                    })
            {
                hops += 1;
                cur = next;
                continue;
            }
            cur = n.parent().filter(|&p| tree.is_alive(p))?;
        }
        None
    }

    /// Modal layer currently trapping Tab (and owning app-level paste): the innermost active modal
    /// containing focus, else the innermost active scoped modal enclosing a focused modal-exempt
    /// node, else the active whole-window modal.
    #[inline]
    #[doc(hidden)] pub fn modal_tab_scope(&self) -> Option<usize> {
        self.focused_modal_layer()
            .or_else(|| self.focused_or_virtual_host_index().and_then(|f| self.exempt_scoped_modal(f)))
            .or_else(|| self.window_modal())
    }

    /// Modal layer that Escape should dismiss: the innermost active modal containing focus, else
    /// the whole-window modal when focus is outside every scoped modal, else the topmost active
    /// modal when nothing is focused.
    #[inline]
    #[doc(hidden)] pub fn escape_modal(&self) -> Option<usize> {
        let candidate = if self.focused_or_virtual_host_index().is_some() {
            self.focused_modal_layer().or_else(|| self.window_modal())
        } else {
            self.kbd.modal_scope.as_ref().and_then(|scope| {
                scope
                    .layers
                    .iter()
                    .enumerate()
                    .filter(|&(_, layer)| self.tree.is_alive(layer.index))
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
        };
        candidate.filter(|&i| {
            self.tree
                .node(i)
                .handlers
                .modal
                .as_ref()
                .is_some_and(|m| m.escape)
        })
    }

    /// Whether modal node `i` has [`crate::El::modal_wheel_through`] enabled.
    #[inline]
    #[doc(hidden)] pub fn is_wheel_through_modal(&self, i: usize) -> bool {
        is_wheel_through_modal_in(&self.tree, i)
    }

    fn blocked_only_by_modal_where(
        &self,
        scope: &ModalScope,
        i: usize,
        outer_blocked: Option<&[bool]>,
        allow: impl Fn(usize) -> bool,
    ) -> bool {
        if !self.tree.is_alive(i) || scope.members.get(i).copied().unwrap_or(false) {
            return false;
        }
        if outer_blocked.is_some_and(|b| b.get(i).copied().unwrap_or(false)) {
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
                if !allow(layer.index) { return false; }
            }
        }
        any_blocker
    }

    /// Whether node `i` is blocked by modal(s), all of which are menu modals.
    #[doc(hidden)] pub fn blocked_only_by_menu_modal(&self, i: usize) -> bool {
        let Some(scope) = self.kbd.modal_scope.as_ref() else { return false; };
        self.blocked_only_by_modal_where(scope, i, scope.outer_non_menu_blocked.as_deref(), |m| self.is_menu_modal(m))
    }

    /// Node `i` is inside the open modal's scope, or no modal is open.
    #[inline]
    #[doc(hidden)] pub fn modal_member(&self, i: usize) -> bool {
        self.kbd.modal_member(i)
    }

    /// Node `i` is reachable by wheel/trackpad scrolling: inside the active modal scope (or no
    /// modal is open), or blocked only by modal(s) with [`crate::El::modal_wheel_through`].
    #[inline]
    #[doc(hidden)] pub fn wheel_modal_member(&self, i: usize) -> bool {
        let Some(scope) = self.kbd.modal_scope.as_ref() else { return true; };
        scope.members.get(i).copied().unwrap_or(false)
            || self.blocked_only_by_modal_where(scope, i, scope.outer_wheel_blocked.as_deref(), |m| self.is_wheel_through_modal(m))
    }

    /// Input may reach node `i`: it's outside any `El::inert` subtree and not behind a modal.
    #[inline]
    #[doc(hidden)] pub fn allowed(&self, i: usize) -> bool {
        self.kbd.allowed(&self.tree, i)
    }

    /// Wheel/trackpad input may reach node `i`: outside any `El::inert` subtree and not behind a
    /// modal that blocks outside wheels.
    #[inline]
    #[doc(hidden)] pub fn wheel_allowed(&self, i: usize) -> bool {
        self.tree.get_node(i).is_some_and(|n| !n.inert()) && self.wheel_modal_member(i)
    }

    /// Whether press activation is disabled on node `i`: true when `i` or an ancestor is
    /// hard-disabled (`El::disabled`) or marked `El::aria_disabled(true)` without opting into
    /// `El::aria_disabled_pressable(true)`.
    #[doc(hidden)] pub fn node_press_disabled(&self, i: usize) -> bool {
        ancestor_indices(&self.tree, Some(i)).any(|k| {
            let n = self.tree.node(k);
            n.focus.disabled || (n.a11y.disabled && !n.a11y.disabled_pressable())
        })
    }

    /// `El::focusable`, or under `Cx::web_focus` a pressable control that didn't opt out.
    #[doc(hidden)] pub fn takes_focus(&self, n: &Node) -> bool {
        node_takes_focus(n, self.commit.defaults.web_focus)
    }

    /// Whether a pointer press may focus non-textbox node `n`: false when marked
    /// [`El::keyboard_focus_only`], or under [`Cx::keyboard_focus_only`] unless marked
    /// [`El::focus_on_press`].
    #[inline]
    #[doc(hidden)] pub fn allows_press_focus(&self, n: &Node) -> bool {
        match n.focus.press_focus {
            crate::el::PressFocus::Default => !self.commit.defaults.keyboard_focus_only,
            crate::el::PressFocus::KeyboardOnly => false,
            crate::el::PressFocus::OnPress => true,
        }
    }

    /// Whether `n` itself (ignoring ancestors) can take keyboard focus or is an editable text
    /// field that has not opted out (`El::disabled`, `El::focusable(false)`).
    #[doc(hidden)] pub fn locally_focusable(&self, n: &Node) -> bool {
        !n.focus.disabled
            && !n.focus.opt_out
            && (self.takes_focus(n) || n.input.as_ref().is_some_and(|s| s.access.is_some()))
    }

    /// Whether node `i` in `nodes` can take keyboard focus itself or is an editable text field
    /// that has not opted out (`El::disabled`, `El::focusable(false)`) and is not inside a
    /// hard-disabled ancestor (`El::disabled`).
    #[doc(hidden)] pub fn can_take_focus_in(&self, nodes: &[Node], i: usize) -> bool {
        self.locally_focusable(&nodes[i]) && !ancestor_disabled(nodes, i)
    }

    #[doc(hidden)] pub fn can_focus(&self, i: usize) -> bool {
        self.locally_focusable(self.tree.node(i))
            && self.reachable(i)
            && !ancestor_disabled_tree(&self.tree, i)
    }

    /// Whether `i` can take focus once any modal covering it closes (same as [`Self::can_focus`]
    /// without the active modal's membership check).
    #[doc(hidden)] pub fn can_focus_unblocked(&self, i: usize) -> bool {
        self.locally_focusable(self.tree.node(i))
            && !self.tree.node(i).inert()
            && node_sized_tree(&self.tree, self.geom(), i)
            && !self.subtree_exiting(i)
            && node_visible_tree(&self.tree, i)
            && !ancestor_disabled_tree(&self.tree, i)
    }

    /// Shown, sized, not exiting and not behind a modal.
    #[doc(hidden)] pub fn reachable(&self, i: usize) -> bool {
        self.allowed(i)
            && node_sized_tree(&self.tree, self.geom(), i)
            && !self.subtree_exiting(i)
            && node_visible_tree(&self.tree, i)
    }

    /// Whether moving roving focus to `item` inside `focus_group` `group` also runs `item`'s
    /// `on_press` handler (selection follows focus).
    ///
    /// Precedence: per-item [`El::no_focus_follows`] / [`El::focus_follows`] wins first; otherwise
    /// the group's setting applies; otherwise `tab` and `radio` items auto-press while other roles
    /// (such as a trailing overflow `button` inside a tab strip) do not.
    #[doc(hidden)] pub fn roving_follows(&self, group: usize, item: usize) -> bool {
        let n = self.tree.node(item);
        match n.focus.follows {
            crate::el::FocusFollows::Never => false,
            crate::el::FocusFollows::Always => true,
            crate::el::FocusFollows::Default => match self.tree.node(group).focus.follows {
                crate::el::FocusFollows::Never => false,
                crate::el::FocusFollows::Always => true,
                crate::el::FocusFollows::Default => matches!(n.role(), "radio" | "tab"),
            },
        }
    }

    /// Whether Return goes to focused element `i` rather than the default button: a focused
    /// link, a `focus_highlight` row, an element opted in with [`El::press_on_return`], a manual-
    /// activation `tab` item (opted out via [`El::no_focus_follows`]), or an item of a menu,
    /// list, tree or grid group. Under [`Cx::press_on_return`] or [`Cx::web_focus`], any focused
    /// focusable control with `on_press` activates on Return too, unless opted out via
    /// [`El::no_press_on_return`].
    #[doc(hidden)] pub fn takes_return(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        if n.focus.press_on_return == Some(false) {
            return false;
        }
        self.edit.link_focused(n)
            || n.focus.highlight.is_some()
            || ((n.focus.press_on_return == Some(true)
                || self.commit.defaults.press_on_return
                || self.commit.defaults.web_focus)
                && (n.handlers.on_press.is_some()
                    || n.handlers.long_press.as_deref().is_some_and(|s| s.on_press.is_some()))
                && self.takes_focus(n))
            || self.focus_group(i).is_some_and(|g| {
                LIST_ROLES.contains(&self.tree.node(g).role())
                    || VERTICAL_ROLES.contains(&self.tree.node(g).role())
                    || (n.role() == "tab"
                        && n.handlers.on_press.is_some()
                        && self.takes_focus(n)
                        && !self.roving_follows(g, i))
            })
    }

    /// In `nodes` (a tree being committed), whether node `j` is a Tab stop: in the Tab order
    /// (`El::tab_index` not negative) and not an item of a roving focus group, whatever it can take
    /// now (a control just disabled still was one).
    #[doc(hidden)] pub fn tab_stop_in(&self, nodes: &[Node], j: usize) -> bool {
        let Some(node) = nodes.get(j) else {
            return false;
        };
        if node.focus.order < 0 {
            return false;
        }
        if node.focus.group_opt_out {
            return true;
        }
        for i in ancestor_indices_slice(nodes, node.parent()) {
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
    #[doc(hidden)] pub fn group_in(&self, nodes: &[Node], j: usize) -> Option<usize> {
        node_focus_group(nodes, j, self.commit.defaults.web_focus)
    }

    /// In `nodes`, the nearest roving focus group around `j`: the one it is an item of, or the one
    /// whose item holds it (a tab's Close button is in its tab strip's group).
    #[doc(hidden)] pub fn roving_home_in(&self, nodes: &[Node], j: usize) -> Option<usize> {
        ancestor_indices_slice(nodes, nodes.get(j)?.parent()).find(|&i| nodes[i].focus.group)
    }

    /// The focus group `i` is an item of. A control inside an item (a tab's close button) is
    /// no item: it's a Tab stop of its own, as an HTML button inside a roving `tablist` is.
    #[doc(hidden)] pub fn focus_group(&self, i: usize) -> Option<usize> {
        node_focus_group_tree(&self.tree, i, self.commit.defaults.web_focus)
    }

    /// The `focus_highlight` row that `i` (a pointer target) belongs to.
    #[doc(hidden)] pub fn highlight_row(&self, i: usize) -> Option<usize> {
        for j in ancestor_indices(&self.tree, Some(i)) {
            let n = self.tree.node(j);
            if self.takes_focus(n) {
                return (n.focus.highlight.is_some() && self.can_focus(j)).then_some(j);
            }
        }
        None
    }

    #[inline]
    #[doc(hidden)] pub fn highlight_visible(&self, i: usize) -> bool {
        self.kbd.highlight_visible(&self.tree, i)
    }

    /// Focus is on node `i` or inside it (CSS `:focus-within`), however it got there.
    #[inline]
    #[doc(hidden)] pub fn focus_within(&self, i: usize) -> bool {
        self.kbd.focus_within(&self.tree, i)
    }

    /// The unfocused text field whose selection stays drawn while an in-window menu opened from
    /// it holds focus: either an active menu modal whose focus-return chain points to that field,
    /// or an open fallback field menu while focus is absent or on a non-input inside a
    /// `role == "menu"` surface.
    #[doc(hidden)] pub fn menu_held_input(&self) -> Option<usize> {
        let focused = self.focused_index();
        let modal_start = match focused {
            Some(f) if self.tree.node(f).input.is_none() => {
                self.modal_containing(f).filter(|&m| self.is_menu_modal(m))
            }
            None => self.active_modal().filter(|&m| self.is_menu_modal(m)),
            _ => None,
        };
        let modal_path = modal_start.and_then(|m| {
            let start = self.tree.node(m).path.as_str();
            self.kbd.modal_menu_restore(
                Some(start),
                |p| self.node_index(p).is_some_and(|idx| self.is_menu_modal(idx)),
                |modal_path, restore_path| {
                    restore_path
                        .strip_prefix(modal_path)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                        || self
                            .node_index(modal_path)
                            .zip(self.node_index(restore_path))
                            .is_some_and(|(mi, ri)| self.modal_own_member(mi, ri))
                },
            )
        });
        let path = modal_path.or_else(|| {
            let fallback_path = match &self.host.popup_fallback {
                popup_fallback::PopupFallbackState::Open { field_path: Some(p), .. } => Some(p.as_str()),
                _ => self.host.field_menu_fallback.as_deref().map(|p| p.field.path()),
            }?;
            let in_menu = match focused {
                None => true,
                Some(f) => {
                    self.tree.node(f).input.is_none()
                        && ancestor_indices(&self.tree, Some(f))
                            .any(|a| self.tree.node(a).role() == "menu")
                }
            };
            in_menu.then_some(fallback_path)
        })?;
        let i = self.selection_live(path)?;
        if self.node_disabled(i) {
            return None;
        }
        self.tree.node(i)
            .input
            .as_ref()
            .is_some_and(|inp| !inp.edit.focused && inp.edit.has_any_selection())
            .then_some(i)
    }

    /// Whether unfocused text field `i` keeps its selection highlight visible while a menu opened
    /// from it is open.
    #[inline]
    #[doc(hidden)] pub fn input_shows_selection(&self, i: usize) -> bool {
        self.menu_held_input() == Some(i)
    }
}

/// In `nodes`, the focus group `j` is an item of (`None` when opted out or nested inside another
/// focusable control such as a tab's close button).
pub(crate) fn node_focus_group(nodes: &[Node], j: usize, web_focus: bool) -> Option<usize> {
    let node = nodes.get(j)?;
    if node.focus.group_opt_out { return None; }
    for i in ancestor_indices_slice(nodes, node.parent()) {
        #[cfg(any(test, feature = "test-helpers"))] FOCUS_GROUP_WALKS.with(|c| c.set(c.get() + 1));
        if nodes[i].focus.group { return Some(i); }
        if node_takes_focus(&nodes[i], web_focus) { return None; }
    }
    None
}

pub(crate) fn node_focus_group_tree(tree: &types::TreeState, j: usize, web_focus: bool) -> Option<usize> {
    let node = tree.get_node(j)?;
    if node.focus.group_opt_out { return None; }
    for i in ancestor_indices(tree, node.parent()) {
        #[cfg(any(test, feature = "test-helpers"))] FOCUS_GROUP_WALKS.with(|c| c.set(c.get() + 1));
        let pn = tree.node(i);
        if pn.focus.group { return Some(i); }
        if node_takes_focus(pn, web_focus) { return None; }
    }
    None
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static RING_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FOCUS_GROUP_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MODAL_MASK_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TAB_BASE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
fn note_ring_scan(steps: usize) {
    RING_SCANS.with(|c| c.set(c.get() + steps));
}

#[cfg(any(test, feature = "test-helpers"))]
fn note_modal_mask_visit(steps: usize) {
    MODAL_MASK_VISITS.with(|c| c.set(c.get() + steps));
}

#[cfg(any(test, feature = "test-helpers"))]
fn note_tab_base_build() {
    TAB_BASE_BUILDS.with(|c| c.set(c.get() + 1));
}

/// Runs `f` with the ring-owner table's node visits counted from zero.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn count_ring_scans<R>(f: impl FnOnce() -> R) -> (R, usize) {
    RING_SCANS.with(|c| c.set(0));
    let out = f();
    (out, RING_SCANS.with(|c| c.get()))
}

/// Runs `f` with `group_in` ancestor steps counted from zero.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn count_focus_group_walks<R>(f: impl FnOnce() -> R) -> (R, usize) {
    FOCUS_GROUP_WALKS.with(|c| c.set(0));
    let out = f();
    (out, FOCUS_GROUP_WALKS.with(|c| c.get()))
}

/// Runs `f` with `ModalScope` closure/candidate node visits counted from zero.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn count_modal_mask_visits<R>(f: impl FnOnce() -> R) -> (R, usize) {
    MODAL_MASK_VISITS.with(|c| c.set(0));
    let out = f();
    (out, MODAL_MASK_VISITS.with(|c| c.get()))
}

/// Runs `f` with full-tree `TabBaseCache` rebuilds counted from zero.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn count_tab_base_builds<R>(f: impl FnOnce() -> R) -> (R, usize) {
    TAB_BASE_BUILDS.with(|c| c.set(0));
    let out = f();
    (out, TAB_BASE_BUILDS.with(|c| c.get()))
}

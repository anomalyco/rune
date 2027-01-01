//! The modal focus machine: the open modals, innermost last, each holding where focus returns
//! when it closes, as a web dialog stack does (`dialog-machine.ts` in OpenCode's UI: an open
//! entry's `focus` is where focus was before it opened, and only the top layer traps focus and
//! hands it back). `step` decides; `Runtime::sync_modals` feeds it what the commit shows and
//! carries out its effects. A menu or a select's listbox the pointer opened hands focus back
//! without a ring, as Desktop's menu machine does (`ui/src/navigation/menu/machine.ts`,
//! `selectMenuRestoreTriggerWithoutRing`): keys used inside it don't make its trigger ring.
use super::*;

/// Modal roles that close as Desktop's menus do: a menu, and a select's listbox.
const MENU_ROLES: [&str; 2] = ["menu", "listbox"];

/// Inline capacity for temporary modal layer buffers before spilling to the heap.
#[doc(hidden)] pub const INLINE_MODAL_LAYERS: usize = 8;

/// One open modal: its element, where focus was before it opened, and how it opened.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct ModalLayer {
    path: types::NodePath,
    restore: Option<types::NodePath>,
    opened: Opened,
    /// True while this modal holds focus on its own container only because nothing inside it could
    /// take focus (without `Cx::web_focus`). Once a control inside can take focus, focus moves to
    /// it; cleared by any focus transition or explicit focus request.
    self_fallback: bool,
    /// True when `restore` points to an enclosing modal container holding focus only as an
    /// automatic `self_fallback` when this layer opened, so automatic `Return` reinstates it.
    restore_self_fallback: bool,
}

// 8 B `NodePath` + 16 B `Option<NodePath>` (`NodePath` wraps `Option<NonNull>`, leaving no niche)
// + 1 B `Opened` + 2 B `bool` + 5 B trailing padding = 32 B.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ModalLayer>() == 32);

/// What opened a modal, for how focus shows as it hands focus back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Opened {
    /// A dialog, or a menu the keyboard opened: focus returns showing as the keys left it.
    Dialog,
    /// A menu or listbox the pointer opened: focus returns without a ring.
    PointerMenu,
}

#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum ModalFocus {
    #[default]
    Closed,
    /// Never empty: the last layer is the top one, which holds the trap.
    Open(Vec<ModalLayer>),
}

#[doc(hidden)] pub enum ModalEvent {
    /// A modal mounted; `restore` is the focus it hands back on closing.
    Opened { path: types::NodePath, restore: Option<types::NodePath>, opened: Opened },
    /// The top modal's element is gone. `kept` is focus the closing change already put outside
    /// it (a field the handler focused), which stays.
    TopRemoved { kept: bool },
    /// A non-top modal's element is gone (for example a pane-scoped modal closing while another
    /// pane's scoped modal stays open).
    Removed { path: types::NodePath, kept: bool },
    /// The top `removed` modal(s) unmounted in the same commit that `path` mounted in their
    /// place: `restore` carries the outermost removed layer's focus return forward without
    /// emitting an intermediate `Return`.
    Replaced { removed: usize, path: types::NodePath, restore: Option<types::NodePath>, opened: Opened },
    /// Focus must enter newly opened or replaced modal `path`.
    FocusOutside { path: types::NodePath },
    /// Focus was lost or disallowed inside already-open modal `path`.
    FocusLost { path: types::NodePath },
}

#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum ModalEffect {
    /// Drop gestures captured before the modal opened.
    CancelGestures,
    /// Focus what modal `path` opens on: its `autofocus` control, else its field, else itself.
    FocusInitial { path: types::NodePath },
    /// Rescue lost or disallowed focus inside already-open modal `path`.
    FocusLost { path: types::NodePath },
    /// Focus returns where it was before the closed modal opened; `ring` false keeps it from
    /// showing whatever the keys did.
    Return { restore: Option<types::NodePath>, ring: bool, restore_self_fallback: bool },
}

impl ModalFocus {
    #[doc(hidden)] pub fn top(&self) -> Option<&str> {
        match self {
            Self::Closed => None,
            Self::Open(layers) => layers.last().map(|l| l.path.as_str()),
        }
    }

    #[doc(hidden)] pub fn holds(&self, path: &str) -> bool {
        matches!(self, Self::Open(layers) if layers.iter().any(|l| l.path.as_str() == path))
    }

    #[doc(hidden)] pub fn self_fallback(&self, path: &str) -> bool {
        matches!(self, Self::Open(layers) if layers.iter().any(|l| l.path.as_str() == path && l.self_fallback))
    }

    #[doc(hidden)] pub fn set_self_fallback(&mut self, path: &str, fallback: bool) {
        if let Self::Open(layers) = self {
            for l in layers.iter_mut() {
                if l.path.as_str() == path {
                    l.self_fallback = fallback;
                }
            }
        }
    }

    #[doc(hidden)] pub fn clear_self_fallback(&mut self) {
        if let Self::Open(layers) = self {
            for l in layers.iter_mut() {
                l.self_fallback = false;
            }
        }
    }

    /// Restore target of the root menu modal for the submenu chain ending at `start_path` (or
    /// the top layer when `start_path` is `None`). Walks down `k -> k - 1` only while
    /// `layers[k - 1]` is also a menu modal and owns `layers[k]`'s restore target, so
    /// simultaneous independent pane menus never jump across panes.
    #[doc(hidden)] pub fn menu_restore<'a>(
        &'a self,
        start_path: Option<&str>,
        mut is_menu: impl FnMut(&str) -> bool,
        mut owns_restore: impl FnMut(&str, &str) -> bool,
    ) -> Option<&'a str> {
        let Self::Open(layers) = self else { return None };
        let mut k = match start_path {
            Some(start) => layers.iter().rposition(|l| &*l.path == start)?,
            None => layers.len().checked_sub(1)?,
        };
        if !is_menu(&layers[k].path) {
            return None;
        }
        while k > 0 && is_menu(&layers[k - 1].path) {
            let Some(restore) = layers[k].restore.as_deref() else { break };
            if !owns_restore(&layers[k - 1].path, restore) {
                break;
            }
            k -= 1;
        }
        layers[k].restore.as_deref()
    }

    /// How many top layers satisfy `gone`, together with the outermost of those layers.
    #[doc(hidden)] pub fn removed_top(&self, mut gone: impl FnMut(&str) -> bool) -> (usize, Option<&ModalLayer>) {
        let Self::Open(layers) = self else { return (0, None) };
        let count = layers.iter().rev().take_while(|l| gone(&l.path)).count();
        let outermost = (count > 0).then(|| &layers[layers.len() - count]);
        (count, outermost)
    }

    /// Paths of any tracked layers satisfying `gone`, innermost first.
    #[doc(hidden)] pub fn gone_paths(
        &self,
        mut gone: impl FnMut(&str) -> bool,
    ) -> rune_core::SmallBuf<types::NodePath, INLINE_MODAL_LAYERS> {
        let Self::Open(layers) = self else { return rune_core::SmallBuf::new() };
        layers.iter().rev().filter(|l| gone(&l.path)).map(|l| l.path.clone()).collect()
    }

    #[doc(hidden)] pub fn step(self, event: ModalEvent) -> (Self, Option<ModalEffect>) {
        match (self, event) {
            (state, ModalEvent::Opened { path, .. }) if state.holds(&path) => (state, None),
            (Self::Closed, ModalEvent::Opened { path, restore, opened }) => {
                let layer = ModalLayer {
                    path,
                    restore,
                    opened,
                    self_fallback: false,
                    restore_self_fallback: false,
                };
                (Self::Open(vec![layer]), Some(ModalEffect::CancelGestures))
            }
            (Self::Open(mut layers), ModalEvent::Opened { path, restore, opened }) => {
                let restore_self_fallback = restore.as_deref().is_some_and(|r| {
                    layers.iter().any(|l| l.path.as_str() == r && l.self_fallback)
                });
                layers.push(ModalLayer {
                    path,
                    restore,
                    opened,
                    self_fallback: false,
                    restore_self_fallback,
                });
                (Self::Open(layers), Some(ModalEffect::CancelGestures))
            }
            (Self::Open(mut layers), ModalEvent::Replaced { removed, path, restore, opened }) => {
                let keep = layers.len().saturating_sub(removed);
                let carried_fallback = layers.get(keep).is_some_and(|outer| {
                    outer.restore_self_fallback && outer.restore == restore
                });
                layers.truncate(keep);
                let restore_self_fallback = carried_fallback
                    || restore.as_deref().is_some_and(|r| {
                        layers.iter().any(|l| l.path.as_str() == r && l.self_fallback)
                    });
                if !layers.iter().any(|l| l.path == path) {
                    layers.push(ModalLayer {
                        path,
                        restore,
                        opened,
                        self_fallback: false,
                        restore_self_fallback,
                    });
                }
                (Self::Open(layers), Some(ModalEffect::CancelGestures))
            }
            (Self::Open(mut layers), ModalEvent::TopRemoved { kept }) => {
                let closed = layers.pop();
                let state = if layers.is_empty() { Self::Closed } else { Self::Open(layers) };
                let effect = closed.filter(|_| !kept)
                    .map(|l| ModalEffect::Return {
                        restore: l.restore,
                        ring: l.opened == Opened::Dialog,
                        restore_self_fallback: l.restore_self_fallback,
                    });
                (state, effect)
            }
            (Self::Open(mut layers), ModalEvent::Removed { path, kept }) => {
                let closed = layers.iter().rposition(|l| l.path == path).map(|idx| layers.remove(idx));
                let state = if layers.is_empty() { Self::Closed } else { Self::Open(layers) };
                let effect = closed.filter(|_| !kept)
                    .map(|l| ModalEffect::Return {
                        restore: l.restore,
                        ring: l.opened == Opened::Dialog,
                        restore_self_fallback: l.restore_self_fallback,
                    });
                (state, effect)
            }
            (state @ Self::Open(_), ModalEvent::FocusOutside { path }) => (state, Some(ModalEffect::FocusInitial { path })),
            (state @ Self::Open(_), ModalEvent::FocusLost { path }) => (state, Some(ModalEffect::FocusLost { path })),
            (state, _) => (state, None),
        }
    }
}

impl focus_machine::KeyboardState {
    #[inline]
    #[doc(hidden)] pub fn modal_top(&self) -> Option<&str> {
        self.modal_focus.top()
    }

    #[inline]
    #[doc(hidden)] pub fn modal_holds(&self, path: &str) -> bool {
        self.modal_focus.holds(path)
    }

    /// Whether the innermost open modal enclosing `path` was opened as a pointer menu or listbox
    /// and is itself closing (per `gone`), so `El::focus_return` hands focus back without a ring.
    #[inline]
    pub(crate) fn modal_closing_pointer_menu(&self, path: &str, mut gone: impl FnMut(&str) -> bool) -> bool {
        let ModalFocus::Open(layers) = &self.modal_focus else { return false };
        let within = |p: &str, root: &str| p.strip_prefix(root).is_some_and(|r| r.is_empty() || r.starts_with('/'));
        layers
            .iter()
            .rev()
            .find(|l| within(path, l.path.as_str()))
            .is_some_and(|l| l.opened == Opened::PointerMenu && (l.path.as_str() == path || gone(l.path.as_str())))
    }

    #[inline]
    #[doc(hidden)] pub fn modal_self_fallback(&self, path: &str) -> bool {
        self.modal_focus.self_fallback(path)
    }

    #[inline]
    #[doc(hidden)] pub fn set_modal_self_fallback(&mut self, path: &str, fallback: bool) {
        self.modal_focus.set_self_fallback(path, fallback);
    }

    #[inline]
    #[doc(hidden)] pub fn clear_modal_self_fallback(&mut self) {
        self.modal_focus.clear_self_fallback();
    }

    #[inline]
    #[doc(hidden)] pub fn modal_menu_restore<'a>(
        &'a self,
        start_path: Option<&str>,
        is_menu: impl FnMut(&str) -> bool,
        owns_restore: impl FnMut(&str, &str) -> bool,
    ) -> Option<&'a str> {
        self.modal_focus.menu_restore(start_path, is_menu, owns_restore)
    }

    #[inline]
    #[doc(hidden)] pub fn modal_removed_top(&self, gone: impl FnMut(&str) -> bool) -> (usize, Option<&ModalLayer>) {
        self.modal_focus.removed_top(gone)
    }

    #[inline]
    #[doc(hidden)] pub fn modal_gone_paths(
        &self,
        gone: impl FnMut(&str) -> bool,
    ) -> rune_core::SmallBuf<types::NodePath, INLINE_MODAL_LAYERS> {
        self.modal_focus.gone_paths(gone)
    }

    #[inline]
    #[doc(hidden)] pub fn step_modal(&mut self, event: ModalEvent) -> Option<ModalEffect> {
        let (state, effect) = std::mem::take(&mut self.modal_focus).step(event);
        self.modal_focus = state;
        effect
    }
}

impl RuntimeCore {
    /// Whether `path` lies inside modal `modal_idx` (`modal_path`), either as a path descendant
    /// or via its nearest live ancestor (covering sibling anchored/portaled overlays whose
    /// focusable child was disabled or unmounted).
    pub(super) fn path_in_modal(&self, modal_idx: usize, modal_path: &str, path: &str) -> bool {
        if focus::path_holds(modal_path, path) {
            return true;
        }
        for anc in focus::ancestor_paths(path) {
            if let Some(idx) = self.node_index(anc) {
                return self.modal_own_member(modal_idx, idx);
            }
        }
        false
    }

    fn scoped_modal_lost_focus(&self, modal_idx: usize, modal_path: &str) -> bool {
        self.kbd
            .focus_before_commit
            .as_deref()
            .is_some_and(|p| self.path_in_modal(modal_idx, modal_path, p))
            || (self.commit.defaults.web_focus
                && self.kbd.focus.path().is_none()
                && self.kbd.focus.tab_start().is_some_and(|p| {
                    p != modal_path && self.path_in_modal(modal_idx, modal_path, p)
                }))
    }

    fn share_modal_path(&self, path: &str) -> types::NodePath {
        self.tree
            .path_ids
            .get_key_value(path)
            .map_or_else(|| types::NodePath::from(path), |(k, _)| k.clone())
    }

    #[doc(hidden)] pub fn is_menu_or_listbox_modal(&self, i: usize) -> bool {
        let menu = |j: usize| self.tree.get_node(j).is_some_and(|n| MENU_ROLES.contains(&n.role()));
        if self.tree.get_node(i).is_none() { return false; }
        if menu(i) { return true; }
        if self.tree.fresh_input_indices().is_some() {
            let i_present = self.tree.is_present(i);
            self.tree.children(i).any(|j| !(i_present && self.tree.is_exiting(j)) && menu(j))
        } else {
            // EG2-PR7A: fallback when `tree.nodes_replaced()` ran without `sync_topo()`.
            (i.saturating_add(1)..self.tree.live_len())
                .take_while(|&j| self.tree.contains_descendant(i, j))
                .any(|j| self.tree.parent_of(j) == Some(i) && menu(j))
        }
    }

    /// Feeds the modal focus machine what this commit shows: modals that went (innermost first),
    /// a modal that opened, and focus that left the top modal.
    #[doc(hidden)] pub fn sync_modals(&mut self, app: &mut dyn AppDriver) -> bool {
        let returned = self.kbd.take_focus_returned();
        let blurred = std::mem::take(&mut self.kbd.focus_blurred);
        let mut cb_dirty = false;
        // When one or more top modals unmount and a new modal mounts in the same commit,
        // `modal_scope` already belongs to the replacement modal, so running `Return` against
        // `can_focus` would reject the original opener behind it. Carry the outermost removed
        // layer's restore target forward after validating intrinsic focusability, matching
        // `dialogA.close(); dialogB.showModal()` in the HTML specification.
        let new_layers: rune_core::SmallVec<usize, INLINE_MODAL_LAYERS> = self.kbd.modal_scope.as_ref()
            .map(|scope| scope.layers.iter().map(|l| l.index)
                .filter(|&idx| self.tree.get_node(idx).is_some_and(|n| !self.kbd.modal_holds(&n.path)))
                .collect())
            .unwrap_or_default();
        if let Some(&first_new) = new_layers.first() {
            let (removed, outermost) = self.kbd.modal_removed_top(|p| self.node(p).is_none());
            if removed > 0 {
                let outermost_restore = outermost.and_then(|l| l.restore.clone());
                let carried_pointer_menu = outermost.is_some_and(|l| l.opened == Opened::PointerMenu);
                let top_new = *new_layers.last().unwrap();
                let inside_top = self.focused_or_virtual_host_index().is_some_and(|j| self.modal_own_member(top_new, j));
                let carried = outermost_restore
                    .filter(|p| self.node_index(p).is_some_and(|idx| self.can_focus_unblocked(idx)));
                let fallback = (!inside_top && !returned).then(|| self.kbd.focus.path()).flatten()
                    .and_then(|p| self.node_index(p))
                    .filter(|&idx| self.can_focus_unblocked(idx))
                    .map(|idx| self.tree.node(idx).path.clone());
                let restore = carried.or(fallback);
                let first_path = self.tree.node(first_new).path.clone();
                if self.kbd.pending_nav_key { self.kbd.focus.step(focus_machine::FocusEvent::Navigated); }
                let first_opened = if self.is_menu_or_listbox_modal(first_new)
                    && (!self.kbd.focus.keyboard() || carried_pointer_menu)
                {
                    Opened::PointerMenu
                } else {
                    Opened::Dialog
                };
                cb_dirty |= self.modal_step(app, ModalEvent::Replaced {
                    removed,
                    path: first_path,
                    restore,
                    opened: first_opened,
                });
                for &idx in &new_layers[1..] {
                    let path = self.tree.node(idx).path.clone();
                    let opened = if self.is_menu_or_listbox_modal(idx) && !self.kbd.focus.keyboard() {
                        Opened::PointerMenu
                    } else {
                        Opened::Dialog
                    };
                    cb_dirty |= self.modal_step(app, ModalEvent::Opened { path, restore: None, opened });
                }
                let top_path = self.tree.node(top_new).path.clone();
                if !self.focused_or_virtual_host_index().is_some_and(|j| self.modal_own_member(top_new, j)) {
                    cb_dirty |= self.modal_step(app, ModalEvent::FocusOutside { path: top_path });
                }
                return cb_dirty;
            }
        }
        // While a peer surface in the same shared-popup focus group owns logical focus, treat
        // missing local focus as kept by that peer rather than lost on this surface (#13899).
        let peer_holds_focus = self.shared_focus_held_by_peer();
        // Exiting visuals are already inert, so a closing modal counts as gone.
        while let Some(kept) = self.kbd.modal_top().filter(|p| self.node(p).is_none()).map(|top| {
            let inside = |f: &str| f.strip_prefix(top).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
            blurred || peer_holds_focus || self.kbd.focus.path().is_some_and(|f| !inside(f) && self.node_index(f).is_some_and(|i| self.can_focus(i)))
        }) {
            cb_dirty |= self.modal_step(app, ModalEvent::TopRemoved { kept });
        }
        // Also prune any non-top unmounted modals (e.g. one pane's scoped modal closing while
        // another pane's scoped modal remains open).
        for gone in self.kbd.modal_gone_paths(|p| self.node(p).is_none()) {
            let inside = |f: &str| f.strip_prefix(gone.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
            let kept = blurred || peer_holds_focus || self.kbd.focus.path().is_some_and(|f| !inside(f) && self.node_index(f).is_some_and(|i| self.can_focus(i)));
            cb_dirty |= self.modal_step(app, ModalEvent::Removed { path: gone, kept });
        }
        let layers: rune_core::SmallVec<(usize, bool, bool), INLINE_MODAL_LAYERS> = match self.kbd.modal_scope.as_ref() {
            Some(scope) => scope.layers.iter()
                .filter_map(|l| {
                    let n = self.tree.get_node(l.index)?;
                    Some((l.index, l.host.is_some(), !self.kbd.modal_holds(&n.path)))
                })
                .collect(),
            None => return cb_dirty,
        };
        // Open newly mounted modals outermost-first so the modal stack stays innermost-last.
        for &(i, _, was_new) in &layers {
            if !was_new { continue; }
            let Some(node) = self.tree.get_node(i) else { continue };
            let path = node.path.clone();
            let inside = self.focused_or_virtual_host_index().is_some_and(|j| self.modal_own_member(i, j));
            // A field in the modal that asked for focus took it earlier in this commit, or a
            // closing menu handed focus back to its trigger as its pick opened this modal
            // (`Tx::return_focus`): closing returns to what had focus before.
            let restore = if inside || returned {
                self.kbd.focus_before_commit.as_deref()
            } else {
                self.kbd.focus.path()
            }
            .map(|p| self.share_modal_path(p));
            let is_menu = self.is_menu_or_listbox_modal(i);
            if self.kbd.pending_nav_key { self.kbd.focus.step(focus_machine::FocusEvent::Navigated); }
            let opened = if is_menu && !self.kbd.focus.keyboard() { Opened::PointerMenu } else { Opened::Dialog };
            cb_dirty |= self.modal_step(app, ModalEvent::Opened { path: path.clone(), restore, opened });
            if !inside {
                cb_dirty |= self.modal_step(app, ModalEvent::FocusOutside { path });
            }
        }
        // Rescue already-open modals innermost-first so a nested scoped modal (or a scoped modal
        // inside a window modal) claims lost/disallowed focus before any enclosing layer.
        for &(i, scoped, was_new) in layers.iter().rev() {
            if was_new { continue; }
            let Some(node) = self.tree.get_node(i) else { continue };
            let path = node.path.clone();
            let handoff_ready = !self.commit.defaults.web_focus
                && self.kbd.pending_focus_step.is_none()
                && self.kbd.focus.is(&path)
                && self.kbd.modal_self_fallback(&path)
                && self.modal_child_focus(i).is_some();
            if handoff_ready {
                cb_dirty |= self.modal_step(app, ModalEvent::FocusLost { path });
                continue;
            }
            if !scoped {
                let defer_step = (self.kbd.pending_focus_step.is_some() || peer_holds_focus)
                    && self.focused_or_virtual_host_index().is_none();
                if !defer_step && !self.focused_or_virtual_host_index().is_some_and(|j| self.allowed(j)) {
                    cb_dirty |= self.modal_step(app, ModalEvent::FocusLost { path });
                }
            } else {
                // Scoped modal already open: allow focus to remain on controls outside its host,
                // but rescue focus if it is on an inert node, blocked by this modal's own host
                // mask, or if a focused control inside this modal unmounted during the commit.
                let focused_disallowed = self.focused_or_virtual_host_index().is_some_and(|j| {
                    !self.allowed(j)
                        && (self.tree.get_node(j).is_some_and(|n| n.inert())
                            || self.kbd.modal_scope.as_ref().is_some_and(|scope| {
                                scope.layers.iter().find(|l| l.index == i).is_some_and(|l| {
                                    l.host_nodes
                                        .as_deref()
                                        .is_some_and(|hn| hn.get(j).copied().unwrap_or(false))
                                })
                            }))
                });
                let lost_inside = self.kbd.pending_focus_step.is_none()
                    && !peer_holds_focus
                    && self.focused_or_virtual_host_index().is_none()
                    && self.scoped_modal_lost_focus(i, &path);
                if focused_disallowed || lost_inside {
                    cb_dirty |= self.modal_step(app, ModalEvent::FocusLost { path });
                }
            }
        }
        cb_dirty
    }

    fn modal_step(&mut self, app: &mut dyn AppDriver, event: ModalEvent) -> bool {
        if !matches!(event, ModalEvent::FocusOutside { .. } | ModalEvent::FocusLost { .. }) { self.cancel_pending_keymap(); }
        let mut cb_dirty = false;
        if let Some(effect) = self.kbd.step_modal(event) {
            match effect {
                ModalEffect::CancelGestures => {
                    self.cancel_touch_contacts(true);
                    self.cancel_touch_hold();
                    self.cancel_long_press();
                    let _ = self.cancel_mouse_scroll_drag();
                    self.pointer.autoscroll_cancel();
                    let _ = self.cancel_drag();
                    self.drop_press();
                    self.release_handle_drag();
                    self.edit.clear_input_click();
                    self.pointer.clear_secondary();
                    self.pointer.clear_tint();
                    self.pointer.hovered = None;
                    self.pointer.hover_hit = None;
                    self.pointer.clear_hover_cache();
                }
                ModalEffect::FocusInitial { path } => {
                    if let Some(target) = self.modal_initial_focus(&path) {
                        let self_autofocus = self
                            .node_index(&path)
                            .or_else(|| self.active_modal())
                            .is_some_and(|i| self.tree.node(i).focus.autofocus);
                        let fell_back = !self.commit.defaults.web_focus
                            && !self_autofocus
                            && target == path.as_str();
                        self.kbd.focus_lost_dirty = false;
                        let cb = self.set_focus_notifying_with_select(app, Some(target), self.kbd.focus.keyboard(), true).1;
                        if fell_back && self.kbd.focus.is(&path) {
                            self.kbd.set_modal_self_fallback(&path, true);
                        }
                        cb_dirty |= cb || std::mem::take(&mut self.kbd.focus_lost_dirty);
                    }
                }
                ModalEffect::FocusLost { path } => {
                    if let Some(target) = self.modal_lost_focus(&path) {
                        let self_autofocus = self
                            .node_index(&path)
                            .or_else(|| self.active_modal())
                            .is_some_and(|i| self.tree.node(i).focus.autofocus);
                        let is_self = (self.commit.defaults.web_focus || self_autofocus)
                            && target == path.as_str();
                        let fell_back = !self.commit.defaults.web_focus
                            && !self_autofocus
                            && target == path.as_str();
                        let saved_from = is_self
                            .then(|| self.node_index(&path).or_else(|| self.active_modal()))
                            .flatten()
                            .and_then(|i| {
                                self.kbd
                                    .focus
                                    .tab_start()
                                    .filter(|f| *f != path.as_str() && self.path_in_modal(i, &path, f))
                            })
                            .map(str::to_owned);
                        self.kbd.focus_lost_dirty = false;
                        let cb = self.set_focus_notifying_with_select(app, Some(target), self.kbd.focus.keyboard(), false).1;
                        if is_self
                            && self.kbd.focus.path() == Some(path.as_str())
                            && let Some(anchor) = saved_from
                        {
                            self.kbd.focus.step(focus_machine::FocusEvent::StartAt(anchor));
                        }
                        if fell_back && self.kbd.focus.is(&path) {
                            self.kbd.set_modal_self_fallback(&path, true);
                        }
                        cb_dirty |= cb || std::mem::take(&mut self.kbd.focus_lost_dirty);
                    }
                }
                ModalEffect::Return { restore, ring, restore_self_fallback } => {
                    let restore = restore
                        .filter(|p| self.node_index(p).is_some_and(|i| self.can_focus(i)))
                        .map(String::from);
                    let fallback_path = restore_self_fallback.then(|| restore.clone()).flatten();
                    self.kbd.focus_lost_dirty = false;
                    let cb = self.set_focus_notifying(app, restore, ring && self.kbd.focus.keyboard()).1;
                    if let Some(path) = fallback_path
                        && self.kbd.focus.is(&path)
                    {
                        self.kbd.set_modal_self_fallback(&path, true);
                    }
                    if self.kbd.focus.path().is_none() {
                        // Returning focus to nowhere settles the blur and drops handoff, matching
                        // `Tx::blur`, so an exiting field from the closed modal cannot trigger
                        // `focus_fallback` onto a control behind it on a later commit.
                        self.kbd.focus.step(focus_machine::FocusEvent::Dropped);
                        self.kbd.focus.step(focus_machine::FocusEvent::Settled);
                    }
                    cb_dirty |= cb || std::mem::take(&mut self.kbd.focus_lost_dirty);
                }
            }
        }
        cb_dirty
    }

    /// What child inside modal `i` takes initial focus: its `El::autofocus` descendant, else `None`
    /// when the modal itself is marked `El::autofocus`, else under `Cx::web_focus` its first text
    /// field and otherwise its first Tab stop inside the modal.
    fn modal_child_focus(&self, i: usize) -> Option<usize> {
        use std::ops::ControlFlow;
        let autofocus = self.for_each_modal_own_present(i, |j| {
            if j != i && self.tree.node(j).focus.autofocus && self.can_focus(j) {
                ControlFlow::Break(j)
            } else {
                ControlFlow::Continue(())
            }
        });
        if autofocus.is_some() {
            return autofocus;
        }
        if self.tree.node(i).focus.autofocus {
            return None;
        }
        if self.commit.defaults.web_focus {
            self.for_each_modal_own_present(i, |j| {
                if j != i && self.tree.node(j).input.is_some() && self.can_focus(j) {
                    ControlFlow::Break(j)
                } else {
                    ControlFlow::Continue(())
                }
            })
        } else {
            self.tab_order_in_modal(i).into_iter().find(|&j| j != i)
        }
    }

    /// What modal `modal_path` focuses: its `El::autofocus` control, else under `Cx::web_focus`
    /// its first text field and otherwise its first Tab stop inside the modal, else the modal
    /// itself, as a web dialog focuses its content (Kobalte's `onOpenAutoFocus` in OpenCode's
    /// `Dialog`).
    fn modal_initial_focus(&self, modal_path: &str) -> Option<String> {
        let i = self.node_index(modal_path).or_else(|| self.active_modal())?;
        let target = self.modal_child_focus(i).unwrap_or(i);
        Some(self.tree.node(target).path.to_string())
    }

    /// What already-open modal `modal_path` focuses when focus inside it is lost: under
    /// `Cx::web_focus` or when the modal itself is marked `El::autofocus`, the modal container
    /// itself (keeping sequential Tab navigation anchored without jumping to a text field or
    /// activating an adjacent control); otherwise what [`Self::modal_initial_focus`] picks (its
    /// `El::autofocus` descendant, else its first Tab stop inside the modal, else itself).
    fn modal_lost_focus(&self, modal_path: &str) -> Option<String> {
        let i = self.node_index(modal_path).or_else(|| self.active_modal())?;
        if self.commit.defaults.web_focus || self.tree.node(i).focus.autofocus {
            return Some(self.tree.node(i).path.to_string());
        }
        let target = self.modal_child_focus(i).unwrap_or(i);
        Some(self.tree.node(target).path.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn modal_layer_layout_matches_node_path_without_extra_niche() {
        assert_eq!(std::mem::size_of::<types::NodePath>(), 8);
        assert_eq!(std::mem::size_of::<Option<types::NodePath>>(), 16);
        assert_eq!(std::mem::size_of::<Opened>(), 1);
        assert_eq!(std::mem::size_of::<ModalLayer>(), 32);
    }

    #[test]
    fn modal_focus_step_returns_option_and_shares_node_path_identity() {
        let dlg = types::NodePath::from("root/dlg");
        let dlg_ptr = dlg.as_str().as_ptr();
        let trigger = types::NodePath::from("root/trigger");
        let trigger_ptr = trigger.as_str().as_ptr();

        // FocusOutside and FocusLost while closed emit no effect.
        let (state, eff) = ModalFocus::Closed.step(ModalEvent::FocusOutside { path: dlg.clone() });
        assert_eq!(state, ModalFocus::Closed);
        assert_eq!(eff, None);
        let (state, eff) = state.step(ModalEvent::FocusLost { path: dlg.clone() });
        assert_eq!(state, ModalFocus::Closed);
        assert_eq!(eff, None);

        // Open dialog and verify duplicate open is a no-op.
        let (state, eff) = state.step(ModalEvent::Opened {
            path: dlg,
            restore: Some(trigger),
            opened: Opened::Dialog,
        });
        assert_eq!(eff, Some(ModalEffect::CancelGestures));
        assert_eq!(state.top(), Some("root/dlg"));
        assert!(matches!(&state, ModalFocus::Open(layers) if layers[0].path.as_str().as_ptr() == dlg_ptr));

        let (state, eff) = state.step(ModalEvent::Opened {
            path: types::NodePath::from("root/dlg"),
            restore: None,
            opened: Opened::Dialog,
        });
        assert_eq!(eff, None);

        // Push a second layer (pointer menu) and rescue focus outside preserving pointer identity.
        let menu = types::NodePath::from("root/menu");
        let menu_ptr = menu.as_str().as_ptr();
        let menu_btn = types::NodePath::from("root/dlg/btn");
        let menu_btn_ptr = menu_btn.as_str().as_ptr();
        let (state, eff) = state.step(ModalEvent::Opened {
            path: menu.clone(),
            restore: Some(menu_btn),
            opened: Opened::PointerMenu,
        });
        assert_eq!(eff, Some(ModalEffect::CancelGestures));

        let (state, eff) = state.step(ModalEvent::FocusOutside { path: menu.clone() });
        assert!(matches!(
            &eff,
            Some(ModalEffect::FocusInitial { path }) if path.as_str().as_ptr() == menu_ptr
        ));
        let (state, eff) = state.step(ModalEvent::FocusLost { path: menu });
        assert!(matches!(
            &eff,
            Some(ModalEffect::FocusLost { path }) if path.as_str().as_ptr() == menu_ptr
        ));

        // Removing the non-top dialog returns its original restore handle without reallocating.
        let (state, eff) = state.step(ModalEvent::Removed {
            path: types::NodePath::from("root/dlg"),
            kept: false,
        });
        assert!(matches!(
            &eff,
            Some(ModalEffect::Return { restore: Some(r), ring: true, restore_self_fallback: false })
                if r.as_str().as_ptr() == trigger_ptr
        ));

        // Removing an absent layer returns None.
        let (state, eff) = state.step(ModalEvent::Removed {
            path: types::NodePath::from("root/missing"),
            kept: false,
        });
        assert_eq!(eff, None);

        // Replacing the top menu carries its restore handle forward and closes cleanly.
        let sheet = types::NodePath::from("root/sheet");
        let sheet_ptr = sheet.as_str().as_ptr();
        let (_, outermost) = state.removed_top(|p| p == "root/menu");
        let carried = outermost.and_then(|l| l.restore.clone());
        let (state, eff) = state.step(ModalEvent::Replaced {
            removed: 1,
            path: sheet,
            restore: carried,
            opened: Opened::PointerMenu,
        });
        assert_eq!(eff, Some(ModalEffect::CancelGestures));
        if let ModalFocus::Open(layers) = &state {
            assert_eq!(layers.len(), 1);
            assert_eq!(layers[0].path.as_str().as_ptr(), sheet_ptr);
        } else {
            panic!("expected open modal focus");
        }

        let (state, eff) = state.step(ModalEvent::TopRemoved { kept: false });
        assert_eq!(state, ModalFocus::Closed);
        assert!(matches!(
            &eff,
            Some(ModalEffect::Return { restore: Some(r), ring: false, restore_self_fallback: false })
                if r.as_str().as_ptr() == menu_btn_ptr
        ));

        // `KeyboardState::step_modal` forwards the single optional effect and respects `kept`.
        let mut kbd = focus_machine::KeyboardState::new();
        assert_eq!(
            kbd.step_modal(ModalEvent::Opened {
                path: types::NodePath::from("root/once"),
                restore: Some(types::NodePath::from("root/op")),
                opened: Opened::Dialog,
            }),
            Some(ModalEffect::CancelGestures)
        );
        assert!(!kbd.modal_self_fallback("root/once"));
        kbd.set_modal_self_fallback("root/once", true);
        assert!(kbd.modal_self_fallback("root/once"));
        kbd.clear_modal_self_fallback();
        assert!(!kbd.modal_self_fallback("root/once"));
        assert_eq!(kbd.step_modal(ModalEvent::TopRemoved { kept: true }), None);
        assert_eq!(kbd.modal_top(), None);
    }

    #[test]
    fn gone_paths_preserves_innermost_first_order_and_identity_inline_and_spilled() {
        let empty = ModalFocus::Closed.gone_paths(|_| true);
        assert!(empty.is_empty() && !empty.spilled());

        // Inline (<= INLINE_MODAL_LAYERS).
        let mut state = ModalFocus::Closed;
        let mut ptrs = Vec::new();
        for i in 0..3 {
            let p = types::NodePath::from(format!("root/m{i}"));
            ptrs.push(p.as_str().as_ptr());
            let (next, _) = state.step(ModalEvent::Opened {
                path: p,
                restore: None,
                opened: Opened::Dialog,
            });
            state = next;
        }
        let gone = state.gone_paths(|p| p == "root/m0" || p == "root/m2");
        assert!(!gone.spilled());
        assert_eq!(gone.len(), 2);
        let got_ptrs: Vec<_> = gone.into_iter().map(|p| p.as_str().as_ptr()).collect();
        assert_eq!(got_ptrs, vec![ptrs[2], ptrs[0]]);

        // Spilled (> INLINE_MODAL_LAYERS).
        let total = INLINE_MODAL_LAYERS + 2;
        for i in 3..total {
            let p = types::NodePath::from(format!("root/m{i}"));
            ptrs.push(p.as_str().as_ptr());
            let (next, _) = state.step(ModalEvent::Opened {
                path: p,
                restore: None,
                opened: Opened::Dialog,
            });
            state = next;
        }
        let gone = state.gone_paths(|_| true);
        assert!(gone.spilled());
        assert_eq!(gone.len(), total);
        let got_ptrs: Vec<_> = gone.into_iter().map(|p| p.as_str().as_ptr()).collect();
        let expected: Vec<_> = ptrs.into_iter().rev().collect();
        assert_eq!(got_ptrs, expected);
    }
}

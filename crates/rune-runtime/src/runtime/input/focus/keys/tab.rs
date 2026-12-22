//! Sequential Tab navigation, host-boundary exit under `preserve_host_focus(true)`, and
//! `NativeView` tab-out handoff.

use super::*;

/// Result of routing a focus-navigation key (`focus_key`, `handle_tab_key`, `caret_row_tab`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusKeyOutcome {
    /// Focus navigation did not handle the key.
    Ignored,
    /// Built-in focus navigation handled the key in place without running a state-mutating app
    /// handler (no view commit is needed unless a focus callback dirtied `commit.dirty` or queued
    /// frame work).
    Local,
    /// Focus navigation consumed the key by running an app handler or redirecting focus exit
    /// (requires a view commit unless the handler asked for `Tx::live_only`).
    Handled,
    /// Tab reached a boundary under `preserve_host_focus(true)` and released Rune focus back to
    /// the host page: commit the blur/callbacks while leaving the key unconsumed so the browser
    /// advances DOM focus natively.
    FocusExited,
}

impl RuntimeCore {
    /// Whether Tab at a boundary should exit Rune focus back to the host page rather than
    /// wrapping modulo the Tab order.
    #[inline]
    #[doc(hidden)] pub fn should_exit_focus_at_tab_boundary(
        &self,
        trap_modal: Option<usize>,
        layer_scope: Option<usize>,
    ) -> bool {
        self.kbd.preserve_host_focus && trap_modal.is_none() && layer_scope.is_none()
    }

    /// Whether a `TabFilterCtx` (used by `caret_row_stops`) permits exiting Rune focus at a
    /// boundary under `preserve_host_focus(true)`.
    #[inline]
    #[cfg_attr(not(any(feature = "text-selection", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn tab_ctx_exits_host(
        &self,
        ctx: &crate::runtime::selectable::caret_browse::TabFilterCtx,
    ) -> bool {
        self.kbd.preserve_host_focus
            && ctx.trap_modal_path.is_none()
            && ctx.layer_scope_path.is_none()
            && ctx.clamp_scope_path.is_none()
    }

    /// Releases Rune focus back to the host page for `exit` (`Forward`, `Backward`, or `Escape`):
    /// blurs any focused control (firing `on_focus_change(false)` / `on_focus_within_change`),
    /// clears `FocusState::tab_start`, and invokes `App::on_focus_exit` / `WebIsland::on_focus_exit`.
    ///
    /// Returns `true` if a focus callback or `on_focus_exit` redirected focus back inside Rune
    /// via `Tx::focus*`, in which case Rune keeps focus and consumes the key. Otherwise records a
    /// pending Tab exit (`Forward` / `Backward`) and returns `false`.
    #[doc(hidden)] pub fn exit_host_focus(
        &mut self,
        app: &mut dyn AppDriver,
        exit: crate::FocusExit,
        tx: &mut Tx,
    ) -> bool {
        let (_, _, cb_tx) = self.set_focus_collecting_with_links(
            app,
            None,
            self.kbd.focus.keyboard(),
            false,
            link_focus::LinkFocusEntry::None,
        );
        self.kbd.focus.clear_tab_start();
        self.kbd.focus.step(focus_machine::FocusEvent::Dropped);
        self.kbd.focus.step(focus_machine::FocusEvent::Settled);

        let mut redirected = false;
        let mut ran_callback = false;
        if let Some(mut cb_tx) = cb_tx {
            if cb_tx.cold().is_some_and(|c| c.focus_to.is_some()) {
                redirected = true;
            }
            if !cb_tx.local_only && !cb_tx.live_only {
                ran_callback = true;
            }
            self.latch_requests(app, &mut cb_tx);
            self.schedule_tx_wakes(&mut cb_tx);
            merge(tx, cb_tx);
        }

        if app.has_on_focus_exit() {
            let mut exit_tx = self.transaction(app);
            exit_tx.by_keys = tx.by_keys;
            exit_tx.focus_visible = self.kbd.focus.keyboard();
            app.on_focus_exit(exit, &mut exit_tx);
            if exit_tx.cold().is_some_and(|c| c.focus_to.is_some()) {
                redirected = true;
            }
            if std::mem::take(&mut exit_tx.live_only) {
                exit_tx.strip_live_only_motion();
            } else {
                self.commit.dirty = true;
                self.commit.note_state_mutated();
                if !exit_tx.local_only {
                    ran_callback = true;
                    app.notify_state_changed();
                }
            }
            self.latch_requests(app, &mut exit_tx);
            self.schedule_tx_wakes(&mut exit_tx);
            merge(tx, exit_tx);
        }

        if matches!(
            self.kbd.focus_request,
            Some(focus_machine::FocusRequest::Focus(..) | focus_machine::FocusRequest::StepIn { .. })
        ) || self.kbd.focus.path().is_some()
        {
            redirected = true;
        }

        if !ran_callback {
            tx.local_only = true;
        }

        if redirected {
            self.kbd.note_tab_exit(None);
            return true;
        }

        if matches!(exit, crate::FocusExit::Forward | crate::FocusExit::Backward) {
            self.kbd.note_tab_exit(Some(exit));
        }
        false
    }

    /// Dispatches `Action::HostBlur(exit)` from `web_canvas_blur` / `web_field_blur`: blurs Rune
    /// focus, clears `FocusState::tab_start`, and fires `on_focus_exit` when `exit` is `Some`.
    #[doc(hidden)] pub fn host_blur(
        &mut self,
        app: &mut dyn AppDriver,
        exit: Option<crate::FocusExit>,
        tx: &mut Tx,
    ) -> bool {
        if self.kbd.focus.path().is_none() {
            return false;
        }
        if let Some(exit) = exit {
            let _ = self.exit_host_focus(app, exit, tx);
            return true;
        }
        let (_, _, cb_tx) = self.set_focus_collecting_with_links(
            app,
            None,
            self.kbd.focus.keyboard(),
            false,
            link_focus::LinkFocusEntry::None,
        );
        self.kbd.focus.clear_tab_start();
        self.kbd.focus.step(focus_machine::FocusEvent::Dropped);
        self.kbd.focus.step(focus_machine::FocusEvent::Settled);
        let mut ran_callback = false;
        if let Some(mut cb_tx) = cb_tx {
            if !cb_tx.local_only && !cb_tx.live_only {
                ran_callback = true;
            }
            self.latch_requests(app, &mut cb_tx);
            self.schedule_tx_wakes(&mut cb_tx);
            merge(tx, cb_tx);
        }
        if !ran_callback {
            tx.local_only = true;
        }
        true
    }

    /// Handles `Tab` / `Shift+Tab` (and macOS `Option+Tab`) sequential navigation, including
    /// inline links, `caret_row_stops`, `tab_index(-1)` anchors, and boundary exit under
    /// `preserve_host_focus(true)`.
    #[doc(hidden)] pub fn handle_tab_key(
        &mut self,
        app: &mut dyn AppDriver,
        shift: bool,
        option_tab: bool,
        layer_scope: Option<usize>,
        tx: &mut Tx,
    ) -> FocusKeyOutcome {
        if self
            .focused_index()
            .is_some_and(|i| self.edit.link_tab(self.tree.node(i), shift))
        {
            let mut cb_dirty = false;
            let space_cb = self
                .kbd
                .armed_space
                .is_held()
                .then(|| self.disarm_space_collecting(app))
                .flatten();
            let link_cb = self.notify_link_focus_change(app, None);
            for (dirty, cb_shared, cb_tx) in [space_cb, link_cb].into_iter().flatten() {
                if dirty {
                    self.commit.dirty = true;
                    self.commit.note_state_mutated();
                    cb_dirty = true;
                }
                if cb_shared {
                    app.notify_state_changed();
                }
                merge(tx, cb_tx);
            }
            if cb_dirty {
                return FocusKeyOutcome::Handled;
            }
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        let trap_modal = self.modal_tab_scope();
        let exit_at_boundary = self.should_exit_focus_at_tab_boundary(trap_modal, layer_scope);
        let tab_ctx = crate::runtime::selectable::caret_browse::TabFilterCtx {
            trap_modal_path: trap_modal.map(|m| self.tree.node(m).path.to_string()),
            layer_scope_path: layer_scope.map(|l| self.tree.node(l).path.to_string()),
            clamp_scope_path: None,
            option_tab,
            ring: true,
        };
        match self.caret_row_tab(app, shift, &tab_ctx, tx) {
            FocusKeyOutcome::Local => return FocusKeyOutcome::Local,
            FocusKeyOutcome::Handled => return FocusKeyOutcome::Handled,
            FocusKeyOutcome::FocusExited => return FocusKeyOutcome::FocusExited,
            FocusKeyOutcome::Ignored => {}
        }
        let order = self.filtered_tab_order(&tab_ctx);
        if order.is_empty() {
            if trap_modal.is_some() {
                tx.local_only = true;
                return FocusKeyOutcome::Local;
            }
            if exit_at_boundary && self.has_focus() {
                let exit = if shift {
                    crate::FocusExit::Backward
                } else {
                    crate::FocusExit::Forward
                };
                return if self.exit_host_focus(app, exit, tx) {
                    FocusKeyOutcome::Handled
                } else {
                    FocusKeyOutcome::FocusExited
                };
            }
            return FocusKeyOutcome::Ignored;
        }
        let mut current = order
            .iter()
            .position(|&i| self.kbd.focus.is(&self.tree.node(i).path));
        let mut virtual_key = None;
        if current.is_none() {
            match self.virtual_tab_anchor(&order, None) {
                Ok(pos) => current = Some(pos),
                Err(key) => virtual_key = key,
            }
        }
        // With nothing focused, Tab goes on from where focus was or the pointer pressed last;
        // from an element outside the Tab order (`tab_index(-1)`, a region a request focused),
        // it goes on from that element's place, as a browser's does.
        let from = if current.is_some() || virtual_key.is_some() {
            None
        } else {
            self.kbd
                .focus
                .tab_start()
                .filter(|_| self.commit.defaults.web_focus)
                .and_then(|p| self.node_index(p))
                .or_else(|| self.focused_index())
        };
        let next = match (current, from, virtual_key) {
            (Some(i), _, _) if shift => {
                if i == 0 {
                    if exit_at_boundary {
                        None
                    } else {
                        Some(order.len() - 1)
                    }
                } else {
                    Some(i - 1)
                }
            }
            (Some(i), _, _) => {
                if i + 1 >= order.len() {
                    if exit_at_boundary {
                        None
                    } else {
                        Some(0)
                    }
                } else {
                    Some(i + 1)
                }
            }
            (None, Some(k), _) if shift => {
                let key = tab_sort_key(&self.tree, k);
                match order
                    .iter()
                    .rposition(|&j| tab_sort_key(&self.tree, j) < key)
                {
                    Some(pos) => Some(pos),
                    None if exit_at_boundary => None,
                    None => Some(order.len() - 1),
                }
            }
            (None, Some(k), _) => {
                let key = tab_sort_key(&self.tree, k);
                match order
                    .iter()
                    .position(|&j| tab_sort_key(&self.tree, j) > key)
                {
                    Some(pos) => Some(pos),
                    None if exit_at_boundary => None,
                    None => Some(0),
                }
            }
            (None, None, Some(key)) if shift => match order
                .iter()
                .rposition(|&j| tab_sort_key(&self.tree, j) < key)
            {
                Some(pos) => Some(pos),
                None if exit_at_boundary => None,
                None => Some(order.len() - 1),
            },
            (None, None, Some(key)) => match order
                .iter()
                .position(|&j| tab_sort_key(&self.tree, j) >= key)
            {
                Some(pos) => Some(pos),
                None if exit_at_boundary => None,
                None => Some(0),
            },
            (None, None, None) if shift => Some(order.len() - 1),
            (None, None, None) => Some(0),
        };
        let Some(next) = next else {
            let exit = if shift {
                crate::FocusExit::Backward
            } else {
                crate::FocusExit::Forward
            };
            return if self.exit_host_focus(app, exit, tx) {
                FocusKeyOutcome::Handled
            } else {
                FocusKeyOutcome::FocusExited
            };
        };
        let target = if self.commit.defaults.tab_into_view {
            let from_view = current.map(|c| order[c]).or(from).or_else(|| self.active_virtual_focus_host());
            self.tab_into_view(&order, next, from_view, shift, &tab_ctx)
        } else {
            order[next]
        };
        let (prev_is_input, prev_is_shared_input) = match self.focused_index() {
            Some(fi) if self.tree.node(fi).input.is_some() => (true, !self.is_node_local_only(fi)),
            _ => match self
                .kbd
                .focus
                .path()
                .and_then(|p| self.commit.virtual_inputs.get(p))
            {
                Some(inp) => (true, !inp.local_only),
                None => (false, false),
            },
        };
        let target_is_input = self.tree.node(target).input.is_some();
        let target_is_shared_input = target_is_input && !self.is_node_local_only(target);
        let (input_focus_changed, shared_input_focus_changed) = if let Some(host) = self
            .caret_row_stops_host_of(target)
            .filter(|&h| layer_scope.is_none_or(|l| path_inside(&self.tree, h, l)))
        {
            self.enter_caret_row_stops_host(app, host, shift, &tab_ctx, tx);
            let (after_is_input, after_is_shared_input) = match self.focused_index() {
                Some(ni) if self.tree.node(ni).input.is_some() => {
                    (true, !self.is_node_local_only(ni))
                }
                _ => (false, false),
            };
            (
                prev_is_input || after_is_input,
                prev_is_shared_input || after_is_shared_input,
            )
        } else {
            self.kbd
                .native_view_focus
                .set_next_entry_dir(crate::native_view::focus::FocusDir::from_back(shift));
            let (changed, _) = self.focus_and_reveal_inner(
                app,
                target,
                true,
                link_focus::LinkFocusEntry::Enter { backward: shift },
                tx,
            );
            (
                changed && (prev_is_input || target_is_input),
                changed && (prev_is_shared_input || target_is_shared_input),
            )
        };
        if !shared_input_focus_changed {
            tx.local_only = true;
        }
        if input_focus_changed {
            FocusKeyOutcome::Handled
        } else {
            FocusKeyOutcome::Local
        }
    }

    /// Enters Rune keyboard focus from the host page on `Tab` (`backward == false`, landing on
    /// the first reachable stop) or `Shift+Tab` (`backward == true`, landing on the last stop)
    /// under `App::preserve_host_focus(true)`. Returns `true` when a stop was focused.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn web_tab_enter(&mut self, app: &mut dyn AppDriver, backward: bool) -> bool {
        let trap_modal = self.modal_tab_scope();
        let layer_scope = self
            .active_key_layer()
            .filter(|&l| self.focus_inside_layer(l));
        let tab_ctx = crate::runtime::selectable::caret_browse::TabFilterCtx {
            trap_modal_path: trap_modal.map(|m| self.tree.node(m).path.to_string()),
            layer_scope_path: layer_scope.map(|l| self.tree.node(l).path.to_string()),
            clamp_scope_path: None,
            option_tab: false,
            ring: true,
        };
        let order = self.filtered_tab_order(&tab_ctx);
        if order.is_empty() {
            return false;
        }
        let next = if backward { order.len() - 1 } else { 0 };
        let target = if self.commit.defaults.tab_into_view {
            self.tab_into_view(&order, next, None, backward, &tab_ctx)
        } else {
            order[next]
        };
        self.kbd.focus.clear_tab_start();
        self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
        let mut tx = self.transaction(app);
        tx.by_keys = true;
        tx.local_only = true;
        if let Some(host) = self
            .caret_row_stops_host_of(target)
            .filter(|&h| layer_scope.is_none_or(|l| path_inside(&self.tree, h, l)))
        {
            self.enter_caret_row_stops_host(app, host, backward, &tab_ctx, &mut tx);
        } else {
            self.kbd
                .native_view_focus
                .set_next_entry_dir(crate::native_view::focus::FocusDir::from_back(backward));
            self.focus_and_reveal_links(app, target, backward, &mut tx);
        }
        self.commit.dirty = true;
        self.finish_focus_tx(app, &mut tx);
        true
    }

    /// Advances Rune's keyboard focus out of hosted `NativeView` `view` after the user tabbed past
    /// its last key view (`Forward`) or Shift+Tabbed before its first (`Backward`). Returns `true`
    /// when focus or pending handoff state changed and a repaint is warranted.
    #[doc(hidden)] pub fn step_native_view_tab_out(
        &mut self,
        app: &mut dyn AppDriver,
        view: crate::NativeViewId,
        dir: crate::native_view::focus::FocusDir,
    ) -> bool {
        let back = dir.is_backward();
        let trap_modal = self.modal_tab_scope();
        let layer_scope = self.active_key_layer();
        let exit_at_boundary = self.should_exit_focus_at_tab_boundary(trap_modal, layer_scope);
        let tab_ctx = crate::runtime::selectable::caret_browse::TabFilterCtx {
            trap_modal_path: trap_modal.map(|m| self.tree.node(m).path.to_string()),
            layer_scope_path: layer_scope.map(|l| self.tree.node(l).path.to_string()),
            clamp_scope_path: None,
            option_tab: false,
            ring: true,
        };
        let order = self.filtered_tab_order(&tab_ctx);
        if order.is_empty() {
            if exit_at_boundary {
                let exit = if back {
                    crate::FocusExit::Backward
                } else {
                    crate::FocusExit::Forward
                };
                let mut tx = self.transaction(app);
                tx.by_keys = true;
                let redirected = self.exit_host_focus(app, exit, &mut tx);
                self.finish_focus_tx(app, &mut tx);
                if !redirected {
                    self.kbd.native_view_focus.request_reclaim(Some(view));
                }
                return true;
            }
            self.set_focus(app, None, true);
            self.kbd.native_view_focus.request_reclaim(Some(view));
            return true;
        }
        let matches_view = |idx: usize| {
            self.tree.node(idx)
                .native_view
                .as_ref()
                .is_some_and(|nv| nv.view_id() == view)
        };
        let host_pos = self
            .focused_index()
            .filter(|&fi| matches_view(fi))
            .and_then(|fi| order.iter().position(|&i| i == fi))
            .or_else(|| order.iter().rposition(|&i| matches_view(i)));
        let Some(pos) = host_pos else {
            self.kbd.native_view_focus.request_reclaim(Some(view));
            return false;
        };
        let at_boundary = if back {
            pos == 0
        } else {
            pos + 1 >= order.len()
        };
        if exit_at_boundary && at_boundary {
            let exit = if back {
                crate::FocusExit::Backward
            } else {
                crate::FocusExit::Forward
            };
            let mut tx = self.transaction(app);
            tx.by_keys = true;
            let redirected = self.exit_host_focus(app, exit, &mut tx);
            self.finish_focus_tx(app, &mut tx);
            if !redirected {
                self.kbd.native_view_focus.request_reclaim(Some(view));
            }
            return true;
        }
        if order.len() == 1 {
            // Sole Tab stop in scope: wrap back into its first (or last) key view on next pass.
            self.kbd.native_view_focus.request_wrap_self(view, dir);
            return false;
        }
        let next = if back {
            (pos + order.len() - 1) % order.len()
        } else {
            (pos + 1) % order.len()
        };
        let target = if self.commit.defaults.tab_into_view {
            self.tab_into_view(&order, next, Some(order[pos]), back, &tab_ctx)
        } else {
            order[next]
        };
        if target == order[pos] {
            if exit_at_boundary {
                let exit = if back {
                    crate::FocusExit::Backward
                } else {
                    crate::FocusExit::Forward
                };
                let mut tx = self.transaction(app);
                tx.by_keys = true;
                let redirected = self.exit_host_focus(app, exit, &mut tx);
                self.finish_focus_tx(app, &mut tx);
                if !redirected {
                    self.kbd.native_view_focus.request_reclaim(Some(view));
                }
                return true;
            }
            self.kbd.native_view_focus.request_wrap_self(view, dir);
            return false;
        }
        let mut tx = self.transaction(app);
        tx.local_only = true;
        if let Some(caret_host) = self
            .caret_row_stops_host_of(target)
            .filter(|&h| layer_scope.is_none_or(|l| path_inside(&self.tree, h, l)))
        {
            self.enter_caret_row_stops_host(app, caret_host, back, &tab_ctx, &mut tx);
        } else {
            self.kbd.native_view_focus.set_next_entry_dir(dir);
            self.focus_and_reveal_links(app, target, back, &mut tx);
        }
        self.finish_focus_tx(app, &mut tx);
        true
    }

    /// Resolves a `TabFilterCtx::clamp_scope_path` to its live, non-hidden, non-exiting node
    /// index regardless of modal blocking (so an enclosing scope still contains an open modal's
    /// stops while a sibling/unrelated scope behind the modal retains none of them).
    #[doc(hidden)] pub fn clamp_scope_node(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| {
            !self.tree.node(i).hidden()
                && !self.tree.node(i).inert()
                && !self.subtree_exiting(i)
                && !self.subtree_unmounted(i)
        })
    }

    /// Resolves a `TabFilterCtx::trap_modal_path` to its live or active-modal node index.
    ///
    /// An outer modal stays active in `modal_scope.layers` even when a nested modal scoped to it
    /// removes the outer root from `modal_scope.members` (causing `live` to return `None`), so
    /// falling back to an active, mounted, visible, non-inert, non-exiting layer keeps Tab trapped
    /// inside the modal's `own` surface.
    pub(crate) fn trap_modal_node(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| {
            !self.subtree_exiting(i)
                && (self.allowed(i)
                    || (self.is_active_modal(i)
                        && !self.tree.node(i).hidden()
                        && !self.tree.node(i).inert()
                        && !self.subtree_unmounted(i)))
        })
    }

    /// Tab stops filtered by the active modal trap, key layer, and keyboard navigation policy.
    #[doc(hidden)] pub fn filtered_tab_order(
        &self,
        ctx: &crate::runtime::selectable::caret_browse::TabFilterCtx,
    ) -> Vec<usize> {
        let trap_modal = ctx.trap_modal_path.as_deref().and_then(|p| self.trap_modal_node(p));
        let clamp_scope = if let Some(sp) = ctx.clamp_scope_path.as_deref() {
            let Some(scope) = self.clamp_scope_node(sp) else {
                return Vec::new();
            };
            Some(scope)
        } else {
            None
        };
        let (mut order, clamp_applied) = if let Some(m) = trap_modal {
            (self.tab_order_in_modal(m), false)
        } else if let Some(scope) = clamp_scope {
            (self.tab_order_in_subtree(scope, false), true)
        } else {
            (self.tab_order(), false)
        };
        if let Some(lp) = ctx.layer_scope_path.as_deref()
            && let Some(layer) = self.live(lp)
        {
            order.retain(|&i| path_inside(&self.tree, i, layer));
        }
        if let Some(scope) = clamp_scope && !clamp_applied {
            order.retain(|&i| i != scope && self.tree.contains_descendant(scope, i));
        }
        if !self.kbd.tab_visits_all() && !ctx.option_tab {
            order.retain(|&i| self.tab_mode_admits(i, ctx.option_tab));
        }
        order
    }

    /// Whether node `i` is admitted under the active keyboard navigation policy.
    ///
    /// A control that owns its keyboard (`El::on_key`) is a list of its own;
    /// `El::tab_always(true)` opts an individual control (or roving focus group) in.
    #[doc(hidden)] pub fn tab_mode_admits(&self, i: usize, option_tab: bool) -> bool {
        self.kbd.tab_visits_all()
            || option_tab
            || self.tree.node(i).input.is_some()
            || self.tree.node(i)
                .native_view
                .as_ref()
                .is_some_and(crate::el::HostedNativeView::takes_tab_focus)
            || self.tree.node(i).focus.key.is_some()
            || self.tree.node(i).focus.tab_always
            || self.is_caret_browsing_node(self.tree.node(i))
            || self.focus_group(i).is_some_and(|g| {
                LIST_ROLES.contains(&self.tree.node(g).role())
                    || self.tree.node(g).focus.tab_always
            })
    }
}

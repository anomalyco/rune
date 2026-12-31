//! Programmatic clamped sequential Tab-order stepping inside a keyed scope
//! (`Tx::focus_next_in` / `Tx::focus_previous_in`).

use super::*;

impl RuntimeCore {
    /// Resolves `scope` to a live, non-hidden, non-inert, non-exiting container:
    /// nearest matching ancestor of the focused element (following portal owners and virtual
    /// ancestor paths), else the first allowed match in tree order, else the first live match.
    fn resolve_focus_step_scope(&self, scope: &str, lost_from: Option<&str>) -> Option<usize> {
        if scope.is_empty() {
            return None;
        }
        let len = self.tree.live_len();
        let has_slash = scope.contains('/');
        let live_match = |j: usize| {
            self.tree.is_alive(j)
                && !self.tree.node(j).hidden()
                && !self.tree.node(j).inert()
                && !self.subtree_exiting(j)
                && !self.subtree_unmounted(j)
                && matches_scope_key(self.tree.node(j), scope, has_slash)
        };
        let is_exiting = |j: usize| self.subtree_exiting(j);
        let is_unmounted = |j: usize| self.subtree_unmounted(j);

        let walk_from = |start: usize| {
            std::iter::successors(Some(start).filter(|&k| self.tree.is_alive(k)), |&j| {
                crate::runtime::commit::portal::portal_owner_index(&self.tree, j)
                    .or_else(|| self.tree.parent_of(j))
                    .or_else(|| portal_owner_in(&self.tree, j, &is_exiting, &is_unmounted))
                    .filter(|&p| self.tree.is_alive(p))
            })
            .take(len)
            .find(|&j| live_match(j) && self.allowed(j))
        };

        let anchor_path = self.kbd.focus.path().or(lost_from);
        if let Some(fi) = self.focused_index()
            && let Some(found) = walk_from(fi)
        {
            return Some(found);
        }
        if let Some(path) = anchor_path {
            if let Some(idx) = self.tree.find_path(path, |i| !self.subtree_exiting(i))
                && let Some(found) = walk_from(idx)
            {
                return Some(found);
            }
            for anc in ancestor_paths(path) {
                if let Some(idx) = self.tree.find_path(anc, |i| !self.subtree_exiting(i))
                    && let Some(found) = walk_from(idx)
                {
                    return Some(found);
                }
            }
        }
        self.tree
            .walk_present()
            .find(|&j| live_match(j) && self.allowed(j))
            .or_else(|| self.tree.walk_present().find(|&j| live_match(j)))
    }

    /// Returns `true` when `scope` resolves to a live container in this tree with at least one
    /// reachable Tab stop, used for cross-surface shared-popup routing.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn can_resolve_focus_step(&self, scope: &str, ring: bool) -> bool {
        let Some(scope_idx) = self.resolve_focus_step_scope(scope, None) else {
            return false;
        };
        let trap_modal = self.modal_tab_scope();
        let layer_scope = self.active_key_layer().filter(|&l| self.focus_inside_layer(l));
        let tab_ctx = crate::runtime::selectable::caret_browse::TabFilterCtx {
            trap_modal_path: trap_modal.map(|m| self.tree.node(m).path.to_string()),
            layer_scope_path: layer_scope.map(|l| self.tree.node(l).path.to_string()),
            clamp_scope_path: Some(self.tree.node(scope_idx).path.to_string()),
            option_tab: false,
            ring,
        };
        !self.filtered_tab_order(&tab_ctx).is_empty()
    }

    /// Executes a pending `Tx::focus_next_in` / `Tx::focus_previous_in` against the newly
    /// committed tree (after `refresh_modal_index` and `sync_modals`). Returns `true` when focus
    /// callbacks dirtied app state so `commit` can reflect it in the same frame.
    #[doc(hidden)] pub fn sync_focus_step(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some((scope_key, backward, ring, lost_from, lost_layer, lost_modal)) =
            self.kbd.pending_focus_step.take()
        else {
            return false;
        };
        let Some(scope) = self.resolve_focus_step_scope(&scope_key, lost_from.as_deref()) else {
            self.finish_shared_focus_step(&scope_key, backward, ring, false);
            if self.focused_index().is_none()
                && let Some(m) = lost_modal
                    .as_deref()
                    .and_then(|mp| self.live(mp))
                    .filter(|&m| self.is_active_modal(m))
            {
                let modal_path = self.tree.node(m).path.to_string();
                return self.set_focus_notifying_with_select(app, Some(modal_path), ring, false).1;
            }
            return false;
        };
        self.finish_shared_focus_step(&scope_key, backward, ring, true);
        let scope_path = self.tree.node(scope).path.to_string();
        let focused = self.focused_index();
        let focused_strictly_inside = focused
            .is_some_and(|fi| fi != scope && self.tree.contains_descendant(scope, fi));

        // Inline links inside a focused text element strictly inside `scope`: step link-by-link
        // before leaving the text element, updating ring modality per `ring`.
        if focused_strictly_inside
            && let Some(fi) = focused
            && self.edit.link_tab(self.tree.node(fi), backward)
        {
            let cur_path = self.tree.node(fi).path.to_string();
            self.kbd.focus.step(focus_machine::FocusEvent::Set {
                path: Some(cur_path),
                keyboard: ring,
                keep_entry: false,
            });
            let mut cb_dirty = self.disarm_space_notifying(app);
            if let Some((dirty, cb_shared, mut cb_tx)) = self.notify_link_focus_change(app, None) {
                if dirty {
                    self.commit.dirty = true;
                    self.commit.note_state_mutated();
                    cb_dirty = true;
                }
                if cb_shared {
                    app.notify_state_changed();
                }
                self.finish_focus_tx(app, &mut cb_tx);
            }
            return cb_dirty;
        }

        let trap_modal = lost_modal
            .as_deref()
            .and_then(|mp| self.live(mp))
            .filter(|&m| self.is_active_modal(m))
            .or_else(|| self.modal_tab_scope());
        let layer_scope = self.active_key_layer().filter(|&l| {
            self.focus_inside_layer(l)
                || lost_layer
                    .as_deref()
                    .is_some_and(|lp| self.tree.node(l).path == lp)
        });
        let tab_ctx = crate::runtime::selectable::caret_browse::TabFilterCtx {
            trap_modal_path: trap_modal.map(|m| self.tree.node(m).path.to_string()),
            layer_scope_path: layer_scope.map(|l| self.tree.node(l).path.to_string()),
            clamp_scope_path: Some(scope_path),
            option_tab: false,
            ring,
        };

        let mut step_tx = self.transaction(app);
        step_tx.by_keys = ring;
        step_tx.local_only = true;

        if focused_strictly_inside
            && let Some(fi) = focused
            && self.caret_row_stops_host_of(fi).is_some_and(|h| {
                h != scope
                    && self.tree.contains_descendant(scope, h)
                    && layer_scope.is_none_or(|l| path_inside(&self.tree, h, l))
            })
        {
            let before_is_input = self.tree.node(fi).input.is_some();
            let before_dirty = self.commit.dirty;
            self.commit.dirty = false;
            match self.caret_row_tab(app, backward, &tab_ctx, &mut step_tx) {
                FocusKeyOutcome::Local | FocusKeyOutcome::Handled | FocusKeyOutcome::FocusExited => {
                    let cb_dirty = self.commit.dirty;
                    self.commit.dirty |= before_dirty;
                    let after_is_input = self
                        .focused_index()
                        .is_some_and(|ni| self.tree.node(ni).input.is_some());
                    let dirty = cb_dirty
                        || (!step_tx.local_only && !step_tx.live_only)
                        || before_is_input
                        || after_is_input;
                    self.finish_focus_tx(app, &mut step_tx);
                    return dirty;
                }
                FocusKeyOutcome::Ignored => {
                    self.commit.dirty |= before_dirty;
                }
            }
        }

        let rescue_lost_modal = |core: &mut Self, app: &mut dyn AppDriver| -> bool {
            let Some(m) = lost_modal
                .as_deref()
                .and_then(|mp| core.live(mp))
                .filter(|&m| core.is_active_modal(m))
            else {
                return false;
            };
            if core.focused_index().is_some() {
                return false;
            }
            let modal_path = core.tree.node(m).path.to_string();
            core.set_focus_notifying_with_select(app, Some(modal_path), ring, false).1
        };

        let order = self.filtered_tab_order(&tab_ctx);
        if order.is_empty() {
            return rescue_lost_modal(self, app);
        }

        let mut current = order
            .iter()
            .position(|&i| self.kbd.focus.is(&self.tree.node(i).path));
        let mut virtual_key = None;
        if current.is_none() {
            match self.virtual_tab_anchor(&order, Some(scope)) {
                Ok(pos) => current = Some(pos),
                Err(key) => virtual_key = key,
            }
        }

        // When focus sits on a `tab_index(-1)` strict descendant of `scope` (or was just lost
        // from one in the same commit, e.g. control became disabled), step from its Tab sort
        // position inside `scope` without jumping back to the start or double-stepping.
        let strict_from = if current.is_some() || virtual_key.is_some() {
            None
        } else {
            focused
                .filter(|&fi| fi != scope && self.tree.contains_descendant(scope, fi))
                .or_else(|| {
                    lost_from.as_deref().and_then(|p| {
                        self.tree
                            .find_path(p, |i| !self.subtree_exiting(i) && !self.subtree_unmounted(i))
                            .filter(|&k| k != scope && self.tree.contains_descendant(scope, k))
                    })
                })
        };

        let next = match (current, strict_from, virtual_key) {
            (Some(i), _, _) if backward => i.checked_sub(1),
            (Some(i), _, _) => (i + 1 < order.len()).then_some(i + 1),
            (None, Some(k), _) if backward => order
                .iter()
                .rposition(|&j| super::super::cmp_tab_order(&self.tree, j, k) == std::cmp::Ordering::Less),
            (None, Some(k), _) => order
                .iter()
                .position(|&j| super::super::cmp_tab_order(&self.tree, j, k) == std::cmp::Ordering::Greater),
            (None, None, Some(key)) if backward => order
                .iter()
                .rposition(|&j| key.follows(&self.tree, j)),
            (None, None, Some(key)) => order
                .iter()
                .position(|&j| !key.follows(&self.tree, j)),
            (None, None, None) if backward => Some(order.len() - 1),
            (None, None, None) => Some(0),
        };
        let Some(next) = next else {
            return rescue_lost_modal(self, app);
        };

        let target = if self.commit.defaults.tab_into_view {
            let from_view = current.map(|c| order[c]).or(strict_from).or_else(|| self.active_virtual_focus_host());
            self.tab_into_view(&order, next, from_view, backward, &tab_ctx)
        } else {
            order[next]
        };

        let prev_is_input = self
            .focused_index()
            .is_some_and(|fi| self.tree.node(fi).input.is_some())
            || self
                .kbd
                .focus
                .path()
                .is_some_and(|p| self.commit.virtual_inputs.contains_key(p));
        let target_is_input = self.tree.node(target).input.is_some();
        let cb_changed = if let Some(host) = self.caret_row_stops_host_of(target).filter(|&h| {
            h != scope
                && self.tree.contains_descendant(scope, h)
                && layer_scope.is_none_or(|l| path_inside(&self.tree, h, l))
        }) {
            let before_dirty = self.commit.dirty;
            self.commit.dirty = false;
            self.enter_caret_row_stops_host(app, host, backward, &tab_ctx, &mut step_tx);
            let cb_dirty = self.commit.dirty;
            self.commit.dirty |= before_dirty;
            let after_is_input = self
                .focused_index()
                .is_some_and(|ni| self.tree.node(ni).input.is_some());
            cb_dirty || (!step_tx.local_only && !step_tx.live_only) || prev_is_input || after_is_input
        } else {
            self.kbd
                .native_view_focus
                .set_next_entry_dir(crate::native_view::focus::FocusDir::from_back(backward));
            let (changed, cb) = self.focus_and_reveal_inner(
                app,
                target,
                ring,
                link_focus::LinkFocusEntry::Enter { backward },
                &mut step_tx,
            );
            cb || (changed && (prev_is_input || target_is_input))
        };
        self.finish_focus_tx(app, &mut step_tx);
        cb_changed
    }
}

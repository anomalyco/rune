//! Space-release activation arming, disarming, Escape cancellation, and post-commit sync.

use super::*;

impl RuntimeCore {
    /// Whether focused non-input control `i` activates on Space key-up rather than key-down.
    #[inline]
    #[doc(hidden)] pub fn space_activates_on_release(&self, i: usize) -> bool {
        self.tree.nodes[i]
            .focus
            .press_on_space_release
            .unwrap_or(self.commit.defaults.press_on_space_release)
    }

    /// Focused inline link index on node `i`, or `None` when no inline link on `i` has focus.
    #[inline]
    #[doc(hidden)] pub fn focused_link_index_on(&self, i: usize) -> Option<usize> {
        self.edit.link_focus().filter(|_| self.edit.link_focused(&self.tree.nodes[i]))
    }

    /// Whether any mouse, pen, touch, raw-touch, or gesture-arena contact is currently active.
    #[inline]
    #[doc(hidden)] pub fn has_active_pointer_or_touch_contact(&self) -> bool {
        self.pointer.captured() || self.pointer.any_button_down() || self.pointer.touching()
    }

    /// Arms unmodified Space key-down on opted-in focused control `i`, engaging press tracks and
    /// delivering `on_pressing_change(true)` without firing `on_press`.
    #[doc(hidden)] pub fn arm_space(&mut self, app: &mut dyn AppDriver, i: usize, tx: &mut Tx) -> FocusKeyOutcome {
        if self.kbd.space_arm_suppressed {
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        let node = self.tree.nodes[i].id;
        let link_index = self.focused_link_index_on(i);
        if self.kbd.armed_space.target() == Some((node, link_index)) {
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        let mut prev_flags: Option<(bool, bool, bool)> = None;
        if self.kbd.armed_space.is_held() {
            let (ran, node_local) = self.disarm_space_in_tx(app, tx);
            if ran {
                if node_local { tx.local_only = true; }
                if tx.live_only { tx.strip_live_only_motion(); }
                prev_flags = Some(crate::el::take_chain_flags(tx));
            }
        }
        let pressing_cb = self.tree.nodes[i].handlers.get()
            .and_then(|h| h.on_pressing_change.clone())
            .map(|f| (f, self.is_node_local_only(i)));
        let delivered = pressing_cb.is_some();
        self.kbd.armed_space = focus_machine::ArmedSpace::Held {
            node,
            link_index,
            on_pressing_change: pressing_cb.clone(),
            delivered,
        };
        self.pointer.hover_dirty = true;
        let next_ran = if let Some((f, node_local)) = pressing_cb {
            f(app.states(), true, tx);
            if node_local { tx.local_only = true; }
            true
        } else {
            false
        };
        if let Some(prev) = prev_flags {
            if next_ran { crate::el::merge_chain_flags(tx, prev); }
            else { crate::el::handlers::restore_chain_flags(tx, prev); }
            FocusKeyOutcome::Handled
        } else if next_ran {
            FocusKeyOutcome::Handled
        } else {
            tx.local_only = true;
            FocusKeyOutcome::Local
        }
    }

    /// Cancels an armed Space hold on unmodified Escape, consuming Escape before popovers/modals.
    #[doc(hidden)] pub fn cancel_armed_space_on_escape(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx) -> Option<input::KeyOutcome> {
        let ext_mod = tx.key_modifier_state.hyper() || tx.key_modifier_state.xkb_meta();
        if ext_mod || ev.key != Key::Escape || ev.mods != crate::Mods::default() || !self.kbd.armed_space.is_held() {
            return None;
        }
        let (ran, node_local) = self.disarm_space_in_tx(app, tx);
        if ran {
            if node_local { tx.local_only = true; }
            Some(input::KeyOutcome::Handled)
        } else {
            tx.local_only = true;
            Some(input::KeyOutcome::Local)
        }
    }

    fn take_armed_space_cb(&mut self) -> Option<(crate::el::WindowFocusFn, bool)> {
        let focus_machine::ArmedSpace::Held { node, on_pressing_change, delivered, .. } = std::mem::take(&mut self.kbd.armed_space) else {
            return None;
        };
        self.pointer.hover_dirty = true;
        if !delivered {
            return None;
        }
        self.tree.node_index.get(&node).copied()
            .filter(|&i| self.tree.nodes.get(i).is_some_and(|n| n.id == node))
            .and_then(|i| {
                self.tree.nodes[i].handlers.get()?.on_pressing_change.clone()
                    .map(|f| (f, self.is_node_local_only(i)))
            })
            .or(on_pressing_change)
    }

    /// Disarms any held Space activation (and suppresses any earlier queued Space key-down) when a
    /// pointer or touch press begins, marking press visuals dirty. When `adopt_target` matches the
    /// armed `(node, link_index)` and `on_pressing_change(true)` was actually delivered at arm
    /// time, returns `true` so `begin_pressing_observer` adopts the active press (`delivered: true`)
    /// without queuing a duplicate `PressingChange(_, true, _)`. Otherwise queues
    /// `Action::PressingChange(path, false, id)` ahead of the new pointer press.
    #[doc(hidden)] pub fn disarm_space_for_pointer(
        &mut self,
        adopt_target: Option<(NodeId, Option<usize>)>,
    ) -> bool {
        self.frame.queue.suppress_queued_space();
        let focus_machine::ArmedSpace::Held {
            node,
            link_index,
            on_pressing_change,
            delivered,
        } = std::mem::take(&mut self.kbd.armed_space)
        else {
            return false;
        };
        self.pointer.hover_dirty = true;
        if !delivered {
            return false;
        }
        if adopt_target == Some((node, link_index)) {
            return true;
        }
        if let Some((fallback, _)) = on_pressing_change {
            let live_idx = self
                .tree
                .node_index
                .get(&node)
                .copied()
                .filter(|&i| self.tree.nodes.get(i).is_some_and(|n| n.id == node));
            let handler = live_idx
                .and_then(|i| self.tree.nodes[i].handlers.get()?.on_pressing_change.clone())
                .unwrap_or(fallback);
            let (gone_path, action_path) = live_idx.map_or_else(
                || (String::new(), types::NodePath::empty()),
                |i| {
                    let p = self.tree.nodes[i].path.clone();
                    (p.as_str().to_owned(), p)
                },
            );
            let id = self.pointer.next_pressing_id();
            self.pointer.push_pressing_gone(capture::PressingGone {
                id,
                path: gone_path,
                handler,
                delivered: true,
            });
            self.pointer.note_pressing_queued(id);
            self.frame
                .queue
                .push_press(Action::PressingChange(action_path, false, id), None);
        }
        false
    }

    /// Transitions `armed_space` to `Idle` and delivers `on_pressing_change(false)` using `tx`.
    #[doc(hidden)] pub fn disarm_space_in_tx(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> (bool, bool) {
        let Some((f, node_local)) = self.take_armed_space_cb() else { return (false, true) };
        tx.with_physical_key(None, |tx| f(app.states(), false, tx));
        (true, node_local)
    }

    /// Transitions `armed_space` to `Idle` and collects any `on_pressing_change(false)` transaction.
    #[doc(hidden)] pub fn disarm_space_collecting(&mut self, app: &mut dyn AppDriver) -> Option<(bool, bool, Tx)> {
        let (f, node_local) = self.take_armed_space_cb()?;
        let mut one = self.transaction(app);
        f(app.states(), false, &mut one);
        if node_local { one.local_only = true; }
        let (dirty, shared) = if std::mem::take(&mut one.live_only) {
            one.strip_live_only_motion();
            (false, false)
        } else {
            (true, !one.local_only)
        };
        Some((dirty, shared, one))
    }

    /// Transitions `armed_space` to `Idle`, notifying `on_pressing_change(false)` immediately.
    #[doc(hidden)] pub fn disarm_space_notifying(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some((dirty, shared, mut cb_tx)) = self.disarm_space_collecting(app) else { return false };
        if dirty { self.commit.dirty = true; }
        if shared { app.notify_state_changed(); }
        self.finish_focus_tx(app, &mut cb_tx);
        dirty
    }

    /// After a commit, disarms any held Space node that is no longer focused, live, enabled, or opted in.
    #[doc(hidden)] pub fn sync_armed_space(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some((node, link_index)) = self.kbd.armed_space.target() else { return false };
        let valid = self.focused_index().filter(|&i| {
            self.tree.nodes[i].id == node
                && self.focused_link_index_on(i) == link_index
                && self.tree.nodes[i].input.is_none()
                && self.allowed(i)
                && self.can_focus(i)
                && !self.node_disabled(i)
                && !self.subtree_exiting(i)
                && self.space_activates_on_release(i)
        });
        if let Some(i) = valid {
            let fresh = self.tree.nodes[i].handlers.get()
                .and_then(|h| h.on_pressing_change.clone())
                .map(|f| (f, self.is_node_local_only(i)));
            if let focus_machine::ArmedSpace::Held { on_pressing_change, delivered, .. } = &mut self.kbd.armed_space
                && *delivered
                && let Some(fresh) = fresh
            {
                *on_pressing_change = Some(fresh);
            }
            return false;
        }
        self.disarm_space_notifying(app)
    }
}

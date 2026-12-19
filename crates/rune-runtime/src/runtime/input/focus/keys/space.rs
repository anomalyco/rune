//! Space-release activation arming, disarming, Escape cancellation, and post-commit sync.

use super::*;

impl RuntimeCore {
    /// Whether focused non-input control `i` activates on Space key-up rather than key-down.
    #[inline]
    #[doc(hidden)] pub fn space_activates_on_release(&self, i: usize) -> bool {
        self.tree.node(i)
            .focus
            .press_on_space_release
            .unwrap_or(self.commit.defaults.press_on_space_release)
    }

    /// Focused inline link index on node `i`, or `None` when no inline link on `i` has focus.
    #[inline]
    #[doc(hidden)] pub fn focused_link_index_on(&self, i: usize) -> Option<usize> {
        self.edit.link_focus().filter(|_| self.edit.link_focused(self.tree.node(i)))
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
        let node = self.tree.node(i).id;
        let link_index = self.focused_link_index_on(i);
        if self.kbd.armed_space.target().is_some_and(|(n, l)| {
            l == link_index && self.armed_space_matches_mounted(n, self.kbd.armed_space.path(), i)
        }) {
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
        let pressing_cb = self.tree.node(i).handlers.get()
            .and_then(|h| h.on_pressing_change.clone())
            .map(|f| (f, self.is_node_local_only(i)));
        let delivered = pressing_cb.is_some();
        self.kbd.armed_space = focus_machine::ArmedSpace::Held {
            node,
            path: Some(self.tree.node(i).path.to_string()),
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

    /// Arms unmodified Space key-down on an opted-in offscreen virtualized control, delivering
    /// `on_pressing_change(true)` without firing `on_press` until key-up.
    pub(crate) fn arm_virtual_space(
        &mut self,
        app: &mut dyn AppDriver,
        vl: usize,
        vf: &super::super::virtual_focus::VirtualFocus,
        tx: &mut Tx,
    ) -> FocusKeyOutcome {
        if self.kbd.space_arm_suppressed {
            tx.local_only = true;
            return FocusKeyOutcome::Local;
        }
        let node = self
            .tree
            .path_ids
            .get(vf.path.as_str())
            .copied()
            .unwrap_or(super::super::virtual_focus::UNMAPPED_VIRTUAL_NODE);
        if self.kbd.armed_space.target().is_some_and(|(n, link)| {
            link.is_none() && self.armed_space_matches_virtual(n, self.kbd.armed_space.path(), vf)
        }) {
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
        let host_local = self.is_node_local_only(vl);
        let pressing_cb = vf
            .on_pressing_change
            .as_ref()
            .map(|(f, l)| (f.clone(), l.unwrap_or(host_local)));
        let delivered = pressing_cb.is_some();
        self.kbd.armed_space = focus_machine::ArmedSpace::Held {
            node,
            path: Some(vf.path.clone()),
            link_index: None,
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
        let focus_machine::ArmedSpace::Held { node, path, on_pressing_change, delivered, .. } = std::mem::take(&mut self.kbd.armed_space) else {
            return None;
        };
        self.pointer.hover_dirty = true;
        if !delivered {
            return None;
        }
        self.tree.node_index.get(&node).copied()
            .filter(|&i| self.tree.get_node(i).is_some_and(|n| n.id == node))
            .and_then(|i| {
                self.tree.node(i).handlers.get()?.on_pressing_change.clone()
                    .map(|f| (f, self.is_node_local_only(i)))
            })
            .or_else(|| {
                let vl = self.active_virtual_focus_host()?;
                let vf = self.active_virtual_focus()?;
                if !self.armed_space_matches_virtual(node, path.as_deref(), vf) {
                    return None;
                }
                let host_local = self.is_node_local_only(vl);
                vf.on_pressing_change
                    .as_ref()
                    .map(|(f, l)| (f.clone(), l.unwrap_or(host_local)))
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
            path: armed_path,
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
                .filter(|&i| self.tree.get_node(i).is_some_and(|n| n.id == node));
            let handler = live_idx
                .and_then(|i| self.tree.node(i).handlers.get()?.on_pressing_change.clone())
                .unwrap_or(fallback);
            let path = live_idx
                .map(|i| self.tree.node(i).path.clone())
                .or_else(|| armed_path.as_deref().map(types::NodePath::from))
                .unwrap_or_else(types::NodePath::empty);
            let id = self.pointer.next_pressing_id();
            self.pointer.push_pressing_gone(capture::PressingGone {
                id,
                path: path.clone(),
                handler,
                delivered: true,
            });
            self.pointer.note_pressing_queued(id);
            self.frame
                .queue
                .push_press(Action::PressingChange(path, false, id), None);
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
        if dirty { self.commit.dirty = true; self.commit.note_state_mutated(); }
        if shared { app.notify_state_changed(); }
        self.finish_focus_tx(app, &mut cb_tx);
        dirty
    }

    /// After a commit, disarms any held Space node that is no longer focused, live, enabled, or opted in.
    #[doc(hidden)] pub fn sync_armed_space(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some((node, link_index)) = self.kbd.armed_space.target() else { return false };
        let armed_path = self.kbd.armed_space.path().map(str::to_owned);
        let valid = self.focused_index().filter(|&i| {
            self.armed_space_matches_mounted(node, armed_path.as_deref(), i)
                && self.focused_link_index_on(i) == link_index
                && self.tree.node(i).input.is_none()
                && self.allowed(i)
                && self.can_focus(i)
                && !self.node_disabled(i)
                && !self.subtree_exiting(i)
                && self.space_activates_on_release(i)
        });
        if let Some(i) = valid {
            let mounted_id = self.tree.node(i).id;
            let fresh = self.tree.node(i).handlers.get()
                .and_then(|h| h.on_pressing_change.clone())
                .map(|f| (f, self.is_node_local_only(i)));
            if let focus_machine::ArmedSpace::Held { node: held_node, on_pressing_change, delivered, .. } = &mut self.kbd.armed_space {
                if *held_node == super::super::virtual_focus::UNMAPPED_VIRTUAL_NODE {
                    *held_node = mounted_id;
                }
                if *delivered && let Some(fresh) = fresh {
                    *on_pressing_change = Some(fresh);
                }
            }
            return false;
        }
        if link_index.is_none()
            && let Some(vl) = self.reachable_virtual_focus_host()
            && let Some(vf) = self.active_virtual_focus()
            && self.armed_space_matches_virtual(node, armed_path.as_deref(), vf)
            && !(vf.aria_disabled || self.node_disabled(vl))
            && self.virtual_space_activates_on_release(vf)
        {
            let host_local = self.is_node_local_only(vl);
            let fresh = vf
                .on_pressing_change
                .as_ref()
                .map(|(f, l)| (f.clone(), l.unwrap_or(host_local)));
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

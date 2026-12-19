//! Passive `El::on_pressing_change` observer lifecycle and scroll-driven press cancellation.

use super::*;

impl RuntimeCore {
    #[inline]
    fn share_pressing_path(&self, path: &str) -> types::NodePath {
        self.tree
            .path_ids
            .get_key_value(path)
            .map_or_else(|| types::NodePath::from(path), |(k, _)| k.clone())
    }

    /// Starts passive `El::on_pressing_change` observation for the newly held press, ending any
    /// previously observed press first (for example on ancestor drag claim) and either adopting or
    /// disarming any overlapping Space-release hold.
    #[doc(hidden)] pub fn begin_pressing_observer(&mut self) {
        self.end_pressing_observer(false);
        let target = self
            .pointer
            .press
            .held()
            .filter(|h| h.hit != capture::Hit::Cancelled)
            .and_then(|h| {
                let i = self.node_index(&h.path)?;
                if !self.allowed(i) || self.node_disabled(i) {
                    return None;
                }
                let hd = self.tree.nodes[i].handlers.get()?;
                let handler = hd.on_pressing_change.clone()?;
                Some((
                    self.tree.nodes[i].id,
                    h.link,
                    self.tree.nodes[i].path.clone(),
                    h.activation,
                    handler,
                    self.tree.nodes[i].pressing_tracks_bounds(),
                ))
            });
        let Some((node_id, link, node_path, activation, handler, tracks_bounds)) = target else {
            let _ = self.disarm_space_for_pointer(None);
            return;
        };
        let adopted = self.disarm_space_for_pointer(Some((node_id, link)));
        let id = self.pointer.next_pressing_id();
        self.pointer.pressing_observer = Some(Box::new(capture::PressingObserver {
            id,
            path: node_path.clone(),
            handler,
            activation,
            delivered: adopted,
        }));
        if tracks_bounds {
            self.pointer.set_pressing_bounds(id, true);
        }
        if !adopted {
            self.pointer.note_pressing_queued(id);
            self.frame
                .queue
                .push_press(Action::PressingChange(node_path, true, id), activation);
        }
    }

    /// Ends any active `El::on_pressing_change` observation, queuing a single `false` transition.
    fn end_pressing_observer(&mut self, observed: bool) {
        let Some(old) = self.pointer.pressing_observer.take() else { return };
        let capture::PressingObserver { id, path, handler, activation, delivered } = *old;
        self.pointer.clear_pressing_bounds(id);
        self.pointer.push_pressing_gone(capture::PressingGone {
            id,
            path: path.clone(),
            handler,
            delivered,
        });
        let queued = self.frame.queue.len();
        let activation = (!observed).then_some(activation).flatten();
        self.pointer.note_pressing_queued(id);
        self.frame.queue.push_press(Action::PressingChange(path, false, id), activation);
        if observed {
            self.frame.queue.observe_since(queued);
        }
    }

    /// Emits paired `Action::PressingChange` transitions when a held press whose element opted
    /// into [`crate::El::pressing_tracks_bounds`] crosses in or out of its bounds.
    #[doc(hidden)] pub fn sync_pressing_observer_bounds(&mut self, inside: bool) {
        let Some((id, path)) = self.pointer.update_pressing_bounds(inside) else { return };
        self.pointer.note_pressing_queued(id);
        self.frame.queue.push_press(Action::PressingChange(path, inside, id), None);
    }

    /// Follows a held press whose path shifted across an unkeyed ancestor's sibling change,
    /// rebinding any pending `Action::PressingChange` queued for that press as well.
    #[doc(hidden)] pub fn rebind_press_path(&mut self, next: &str) {
        if let Some(id) = self.pointer.rebind_press_path(next) {
            let shared = self.share_pressing_path(next);
            if let Some(obs) = self.pointer.pressing_observer.as_deref_mut()
                && obs.id == id
            {
                obs.path = shared.clone();
            }
            self.frame.queue.rebind_pressing_change(id, &shared);
        }
    }

    /// Delivers `false` to any already-notified `El::on_pressing_change` observer while the leaving
    /// playground stage's state is still alive, and discards any un-notified observer so queued
    /// `PressingChange` actions from the leaving stage cannot fire on the next stage.
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn finish_pressing_for_stage(&mut self, app: &mut dyn AppDriver) {
        let mut calls: Vec<(crate::el::WindowFocusFn, bool)> = Vec::new();
        let gone_list = self.pointer.take_all_pressing_gone();
        for gone in gone_list {
            if gone.delivered {
                let local = self.path_local_only(&gone.path);
                let f = self.node(&gone.path)
                    .and_then(|n| n.handlers.on_pressing_change.clone())
                    .unwrap_or(gone.handler);
                calls.push((f, local));
            }
        }
        if let Some(obs) = self.pointer.pressing_observer.take() {
            self.pointer.clear_pressing_bounds(obs.id);
            if obs.delivered {
                let local = self.path_local_only(&obs.path);
            let f = self.node(&obs.path)
                .and_then(|n| n.handlers.on_pressing_change.clone())
                .unwrap_or(obs.handler);
                calls.push((f, local));
            }
        }
        if calls.is_empty() {
            return;
        }
        let mut out = Tx::default();
        let mut dirty = false;
        let mut shared_dirty = false;
        for (f, node_local) in calls {
            let mut one = self.transaction(app);
            f(app.states(), false, &mut one);
            if node_local { one.local_only = true; }
            if std::mem::take(&mut one.live_only) {
                one.strip_live_only_motion();
            } else {
                dirty = true;
                if !one.local_only { shared_dirty = true; }
            }
            action::merge(&mut out, one);
        }
        if dirty { self.commit.dirty = true; self.commit.note_state_mutated(); }
        if shared_dirty { app.notify_state_changed(); }
        self.latch_requests(app, &mut out);
        self.schedule_tx_wakes(&mut out);
        action::merge(&mut self.frame.pending, out);
    }

    /// Clears transient pointer state when leaving a stage or recovering from a panic, queuing
    /// `false` for any `El::on_pressing_change` observer that already delivered `true`.
    #[doc(hidden)] pub fn clear_pointer_for_stage(&mut self) {
        let mut pending_false: Vec<capture::PressingGone> = self.pointer
            .take_all_pressing_gone()
            .into_iter()
            .filter(|g| g.delivered)
            .collect();
        if let Some(obs) = self.pointer.pressing_observer.take() && obs.delivered {
            let capture::PressingObserver { id, path, handler, delivered, activation: _ } = *obs;
            let gone = capture::PressingGone { id, path: path.clone(), handler, delivered };
            let queued = self.frame.queue.len();
            self.frame.queue.push_press(Action::PressingChange(path, false, id), None);
            self.frame.queue.observe_since(queued);
            pending_false.push(gone);
        }
        self.pointer.clear_for_stage();
        for gone in pending_false {
            let gid = gone.id;
            self.pointer.push_pressing_gone(gone);
            let count = self
                .frame
                .queue
                .iter()
                .filter(|a| matches!(a, Action::PressingChange(_, _, qid) if *qid == gid))
                .count();
            for _ in 0..count {
                self.pointer.note_pressing_queued(gid);
            }
        }
    }

    /// Verifies that any active `El::on_pressing_change` observer still owns a live, enabled,
    /// non-cancelled press; refreshes its fallback closure or queues its single `false` transition.
    #[doc(hidden)] pub fn sync_pressing_observer(&mut self, observed: bool) {
        let Some(obs_path) = self.pointer.pressing_observer.as_deref().map(|o| o.path.as_str()) else {
            return;
        };
        let still_owns = self.pointer.press.held().is_some_and(|h| {
            h.hit != capture::Hit::Cancelled && h.path == obs_path
        });
        if still_owns
            && let Some(i) = self.node_index(obs_path)
            && self.allowed(i)
            && !self.node_disabled(i)
        {
            if let Some(fresh) = self.tree.nodes[i].handlers.get().and_then(|h| h.on_pressing_change.clone())
                && let Some(obs) = self.pointer.pressing_observer.as_deref_mut()
            {
                obs.handler = fresh;
            }
            return;
        }
        self.end_pressing_observer(observed);
    }

    /// Cancels any non-drag held press inside scrolling viewport `id` and notifies its
    /// `El::on_pressing_change` observer if ownership ended. Touch presses snap back to rest
    /// immediately so even a same-frame pan-and-lift never plays a release spring while scrolling.
    #[doc(hidden)] pub fn scroll_cancels_press(&mut self, id: rune_motion::NodeId) {
        if let Some(node_id) = self.pointer.scroll_cancels_press(&self.tree, id) {
            self.snap_touch_press_tracks_to_rest(node_id);
        }
        self.sync_pressing_observer(false);
    }
}

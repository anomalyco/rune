//! Predictive back gesture (`Started`, `Progressed`, `Cancelled`, `Committed`) dispatch.
//!
//! Sanitizes incoming progress (`NaN` ignored, out-of-range clamped into `0.0..=1.0`), walks live,
//! enabled, modal-allowed elements with `El::on_back_gesture` topmost-first (matching
//! `El::on_escape` stacking order), then falls back to `App::on_back_gesture`. Returns `true`
//! only when a handler consumed the event.

use super::*;

impl RuntimeCore {
    /// Whether this runtime currently has an active back-gesture or Escape-dismissible overlay
    /// target: an app-level `on_back_gesture` hook, any live enabled modal-allowed
    /// [`El::on_back_gesture`] handler, an active modal, a live `El::on_escape` overlay surface,
    /// or a focused text input.
    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn has_back_gesture_handler(&self, has_app_handler: bool) -> bool {
        if self.is_panicked() {
            return false;
        }
        if has_app_handler
            || self.escape_modal().is_some()
            || self.focused_input().is_some()
            || self.has_live_escape_surface()
        {
            return true;
        }
        // Check handler presence before walking ancestors for modal, exit, unmount, or disabled
        // state; hosts poll this every frame and almost no node registers a handler.
        let is_live = |i: usize| {
            self.tree.node(i)
                .handlers
                .get()
                .is_some_and(|h| h.on_back_gesture.is_some())
                && self.allowed(i)
                && !self.subtree_exiting(i)
                && !self.subtree_unmounted(i)
                && !self.node_disabled(i)
        };
        match self.fresh_back_gesture_nodes() {
            Some(nodes) => nodes.iter().copied().any(is_live),
            None => self.tree.walk_present().any(is_live),
        }
    }

    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    fn has_live_escape_surface(&self) -> bool {
        let is_live = |i: usize| {
            self.tree.node(i)
                .handlers
                .get()
                .is_some_and(|h| h.on_escape.is_some())
                && self.allowed(i)
                && !self.subtree_exiting(i)
                && !self.subtree_unmounted(i)
        };
        match self.tree.fresh_input_indices() {
            Some(indices) => indices.escape_nodes.iter().copied().any(is_live),
            None => self.tree.walk_nodes().any(|(i, _)| is_live(i)),
        }
    }

    /// Dispatches a predictive back gesture event (`Started`, `Progressed`, `Cancelled`, or
    /// `Committed`) through live, enabled, modal-allowed [`El::on_back_gesture`] handlers
    /// topmost-first, falling back to [`App::on_back_gesture`](crate::App::on_back_gesture).
    ///
    /// Ignores [`BackGestureEvent::Progressed`](crate::BackGestureEvent::Progressed) when
    /// `progress` is `NaN`, clamps finite out-of-range `progress` into `0.0..=1.0`, and returns
    /// `false` if unhandled or called re-entrantly.
    #[doc(hidden)] pub fn back_gesture(
        &mut self,
        app: &mut dyn AppDriver,
        event: crate::BackGestureEvent,
    ) -> bool {
        let Some(ev) = event.sanitized() else {
            return false;
        };
        if self.kbd.in_back_gesture || self.is_panicked() {
            return false;
        }
        self.kbd.in_back_gesture = true;
        let _loc = self.panic_recovery_enabled().then(|| crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.dispatch_back_gesture_inner(app, ev)
        }));
        self.kbd.in_back_gesture = false;
        match result {
            Ok(handled) => handled,
            Err(payload) => {
                if self.panic_recovery_enabled() {
                    self.handle_caught_panic(app, crate::PanicPhase::Handler, payload);
                    false
                } else {
                    std::panic::resume_unwind(payload);
                }
            }
        }
    }

    fn dispatch_back_gesture_inner(
        &mut self,
        app: &mut dyn AppDriver,
        ev: crate::BackGestureEvent,
    ) -> bool {
        let mut candidates: Vec<(usize, i32, usize, usize, crate::el::BackGestureFn)> = Vec::new();
        if !self.fresh_back_gesture_nodes().is_some_and(<[_]>::is_empty) {
            let order = self.paint.layer_paint_order();
            for (ord, i) in self.tree.walk_present().enumerate() {
                let Some(handler) = self.tree.node(i)
                    .handlers
                    .get()
                    .and_then(|h| h.on_back_gesture.as_ref())
                else {
                    continue;
                };
                if !self.allowed(i)
                    || self.subtree_exiting(i)
                    || self.subtree_unmounted(i)
                    || self.node_disabled(i)
                {
                    continue;
                }
                let handler = handler.clone();
                let rank = crate::runtime::commit::portal::effective_escape_band(&self.tree, i)
                    .unwrap_or(crate::EscapeBand::DEFAULT)
                    .rank();
                let pos = if order.is_empty() {
                    ord
                } else {
                    order.iter().position(|&idx| idx as usize == i).unwrap_or(ord)
                };
                candidates.push((i, rank, pos, ord, handler));
            }
        }
        // Descending by `(rank, pos)`, breaking ties by ascending DFS pre-order `ord` (matching
        // insertion order of a stable sort) without truncating `usize` `pos` on 64-bit targets.
        rune_core::sort::small_sort_unstable_by(&mut candidates, |a, b| {
            (b.1, b.2, a.3) < (a.1, a.2, b.3)
        });

        let has_app = app.has_on_back_gesture();
        if candidates.is_empty() && !has_app {
            return false;
        }

        let (mut one, stall) = self.begin_update(app);
        let mut handled = false;
        for (idx, _, _, _, handler) in candidates {
            if Tx::took(handler(app.states(), ev, &mut one), &mut one) {
                log_event!(self, "back_gesture {}", self.tree.node(idx).path);
                if self.is_node_local_only(idx) {
                    one.local_only = true;
                }
                handled = true;
                break;
            }
        }
        if !handled && has_app && Tx::took(app.on_back_gesture(ev, &mut one), &mut one) {
            log_event!(self, "back_gesture app");
            handled = true;
        }

        if !handled {
            stall.end_named("an `on_back_gesture` handler");
            return false;
        }
        let changed = !one.live_only;
        self.finish_update(app, stall, one, changed, false);
        true
    }
}

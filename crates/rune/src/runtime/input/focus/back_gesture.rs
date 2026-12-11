//! Predictive back gesture (`Started`, `Progressed`, `Cancelled`, `Committed`) dispatch.
//!
//! Sanitizes incoming progress (`NaN` ignored, out-of-range clamped into `0.0..=1.0`), walks live,
//! enabled, modal-allowed elements with `El::on_back_gesture` topmost-first (matching
//! `El::on_escape` stacking order), then falls back to `App::on_back_gesture`. Returns `true`
//! only when a handler consumed the event.

use super::*;

impl RuntimeCore {
    /// Dispatches a predictive back gesture event (`Started`, `Progressed`, `Cancelled`, or
    /// `Committed`) through live, enabled, modal-allowed [`El::on_back_gesture`] handlers
    /// topmost-first, falling back to [`App::on_back_gesture`](crate::App::on_back_gesture).
    ///
    /// Ignores [`BackGestureEvent::Progressed`](crate::BackGestureEvent::Progressed) when
    /// `progress` is `NaN`, clamps finite out-of-range `progress` into `0.0..=1.0`, and returns
    /// `false` if unhandled or called re-entrantly.
    pub(crate) fn back_gesture(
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
        let mut candidates: Vec<(usize, i32, usize, crate::el::BackGestureFn)> = Vec::new();
        {
            let order = self.paint.layer_paint_order();
            let order_pos = |i: usize| -> usize {
                if order.is_empty() {
                    i
                } else {
                    order.iter().position(|&idx| idx as usize == i).unwrap_or(i)
                }
            };
            for i in 0..self.tree.nodes.len() {
                if !self.allowed(i)
                    || self.subtree_exiting(i)
                    || self.subtree_unmounted(i)
                    || self.node_disabled(i)
                {
                    continue;
                }
                let Some(handler) = self.tree.nodes[i]
                    .handlers
                    .get()
                    .and_then(|h| h.on_back_gesture.clone())
                else {
                    continue;
                };
                let rank = crate::runtime::commit::portal::effective_escape_band(&self.tree, i)
                    .unwrap_or(crate::EscapeBand::DEFAULT)
                    .rank();
                let pos = order_pos(i);
                candidates.push((i, rank, pos, handler));
            }
        }
        candidates.sort_by(|a, b| (b.1, b.2).cmp(&(a.1, a.2)));

        let has_app = app.has_on_back_gesture();
        if candidates.is_empty() && !has_app {
            return false;
        }

        let (mut one, stall) = self.begin_update(app);
        let mut handled = false;
        for (idx, _, _, handler) in candidates {
            if Tx::took(handler(app.states(), ev, &mut one), &mut one) {
                log_event!(self, "back_gesture {}", self.tree.nodes[idx].path);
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
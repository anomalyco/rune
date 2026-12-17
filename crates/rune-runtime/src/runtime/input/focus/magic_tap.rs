//! iOS VoiceOver Magic Tap (two-finger double tap, `accessibilityPerformMagicTap`) dispatch.
//!
//! Walks from the target element (the VoiceOver-focused accessibility element when provided, or
//! Rune's currently focused element otherwise) up through live, enabled, modal-allowed ancestors
//! invoking `El::on_magic_tap`, then falls back to `App::on_magic_tap`. Returns `true` only when a
//! handler handled the gesture so UIKit runs its system default when unhandled.

use super::*;
use crate::a11y::tree::{ANNOUNCER, ROOT, TOOLTIP, split_id};

impl RuntimeCore {
    /// Dispatches an iOS VoiceOver Magic Tap starting from the currently focused element (if any),
    /// bubbling through live, enabled, modal-allowed ancestors with [`El::on_magic_tap`], and
    /// falling back to [`App::on_magic_tap`](crate::App::on_magic_tap).
    ///
    /// Returns `true` only when a handler handled the gesture; returns `false` when unhandled or
    /// called re-entrantly.
    #[doc(hidden)] pub fn perform_magic_tap(&mut self, app: &mut dyn AppDriver) -> bool {
        self.perform_magic_tap_target(app, None)
    }

    /// Dispatches an iOS VoiceOver Magic Tap targeting a specific AccessKit node `target` (the
    /// `RuneAccessibilityElement` currently focused by VoiceOver), falling back to
    /// [`App::on_magic_tap`](crate::App::on_magic_tap) when no live, enabled ancestor handles it.
    #[cfg(any(all(target_os = "ios", feature = "accessibility"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn perform_magic_tap_node(
        &mut self,
        app: &mut dyn AppDriver,
        target: crate::a11y::NodeId,
    ) -> bool {
        self.perform_magic_tap_target(app, Some(target))
    }

    fn resolve_magic_tap_start(&self, target: Option<crate::a11y::NodeId>) -> Option<usize> {
        let idx = match target {
            Some(ak_id) => {
                if ak_id == ROOT || ak_id == TOOLTIP || ak_id == ANNOUNCER {
                    return None;
                }
                let (id, _) = split_id(ak_id);
                self.tree.index_of_id(id)?
            }
            None => self.focused_index()?,
        };
        (self.allowed(idx) && !self.subtree_exiting(idx) && !self.subtree_unmounted(idx))
            .then_some(idx)
    }

    fn perform_magic_tap_target(
        &mut self,
        app: &mut dyn AppDriver,
        target: Option<crate::a11y::NodeId>,
    ) -> bool {
        if self.kbd.in_magic_tap || self.is_panicked() {
            return false;
        }
        self.kbd.in_magic_tap = true;
        let _loc = self.panic_recovery_enabled().then(|| crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.dispatch_magic_tap_inner(app, target)
        }));
        self.kbd.in_magic_tap = false;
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

    fn dispatch_magic_tap_inner(
        &mut self,
        app: &mut dyn AppDriver,
        target: Option<crate::a11y::NodeId>,
    ) -> bool {
        let candidates: Vec<(usize, crate::el::MagicTapFn)> =
            match self.resolve_magic_tap_start(target) {
                Some(start) => {
                    std::iter::successors(Some(start), |&j| self.tree.nodes[j].parent())
                        .take_while(|&j| {
                            self.allowed(j)
                                && !self.subtree_exiting(j)
                                && !self.subtree_unmounted(j)
                        })
                        .filter_map(|j| {
                            if self.node_disabled(j) {
                                return None;
                            }
                            let handler = self.tree.nodes[j]
                                .handlers
                                .get()
                                .and_then(|h| h.on_magic_tap.clone())?;
                            Some((j, handler))
                        })
                        .collect()
                }
                None => Vec::new(),
            };

        let has_app = app.has_on_magic_tap();
        if candidates.is_empty() && !has_app {
            return false;
        }

        let (mut one, stall) = self.begin_update(app);
        let mut handled = false;
        for (idx, handler) in candidates {
            if Tx::took(handler(app.states(), &mut one), &mut one) {
                log_event!(self, "magic_tap {}", self.tree.nodes[idx].path);
                if self.is_node_local_only(idx) {
                    one.local_only = true;
                }
                handled = true;
                break;
            }
        }
        if !handled && has_app && Tx::took(app.on_magic_tap(&mut one), &mut one) {
            log_event!(self, "magic_tap app");
            handled = true;
        }

        if !handled {
            stall.end_named("an `on_magic_tap` handler");
            return false;
        }
        let changed = !one.live_only;
        let (_, _) = self.finish_update(app, stall, one, changed, false);
        true
    }
}

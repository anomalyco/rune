//! Host-side interactive input routing, same-batch fractional-scale ordering, explicit pointer
//! hover focus machine, semantic action draining, and bounded acquire-miss retry hooks for
//! [`PopupHost`].

#[doc(hidden)] pub mod route;

use crate::Tx;
use crate::machine::Effects;
use crate::time::Instant;

use super::super::actions::{PopupAction, PopupActionQueue, PopupActionSender};
use super::super::machine::PopupEvent;
use super::super::placement::sanitize_scale_factor;
use super::super::retry::{self, FrameRetryEffect, FrameRetryEvent, FrameRetryState};
use super::super::types::{PopupDismissReason, PopupId};
use super::backend::{BackendEvent, BackendKeyEvent};
use super::{PendingFrameWait, PopupHost, ScaleAuthority};

/// Explicit host-level pointer focus state tracking which popup surface currently holds hover so
/// moving between parent and child popups always clears stale hover on the previous popup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HostPointerFocus {
    #[default]
    Outside,
    OnPopup(PopupId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum HostPointerEvent {
    Move { id: PopupId, x: f32, y: f32 },
    Leave { id: PopupId },
    Cancel { id: PopupId },
    PopupDestroyed { id: PopupId },
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum HostPointerEffect {
    Leave(PopupId),
    Cancel(PopupId),
    Move { id: PopupId, x: f32, y: f32 },
}

#[doc(hidden)] pub fn step_host_pointer(
    state: &mut HostPointerFocus,
    event: HostPointerEvent,
) -> Effects<HostPointerEffect> {
    match (*state, event) {
        (HostPointerFocus::OnPopup(prev), HostPointerEvent::Move { id, x, y }) if prev != id => {
            *state = HostPointerFocus::OnPopup(id);
            Effects::two(
                HostPointerEffect::Leave(prev),
                HostPointerEffect::Move { id, x, y },
            )
        }
        (_, HostPointerEvent::Move { id, x, y }) => {
            *state = HostPointerFocus::OnPopup(id);
            Effects::one(HostPointerEffect::Move { id, x, y })
        }
        (HostPointerFocus::OnPopup(cur), HostPointerEvent::Leave { id }) if cur == id => {
            *state = HostPointerFocus::Outside;
            Effects::one(HostPointerEffect::Leave(cur))
        }
        (HostPointerFocus::OnPopup(cur), HostPointerEvent::Cancel { id }) if cur == id => {
            *state = HostPointerFocus::Outside;
            Effects::one(HostPointerEffect::Cancel(id))
        }
        (_, HostPointerEvent::Cancel { id }) => Effects::one(HostPointerEffect::Cancel(id)),
        (HostPointerFocus::OnPopup(cur), HostPointerEvent::PopupDestroyed { id }) if cur == id => {
            *state = HostPointerFocus::Outside;
            Effects::none()
        }
        _ => Effects::none(),
    }
}

/// Scans `events` starting right after a valid `Configured { id, .. }` at `cfg_idx` for any
/// trailing `PreferredFractionalScale { id, .. }` arriving in the same dispatch batch (stopping at
/// another valid `Configured` for `id`, `PopupDone` for `id`, or `DisplayLost`). Marks hoisted
/// entries in `skip` and returns the latest authoritative sanitized scale factor, if any.
fn hoist_trailing_fractional_scale(
    events: &[BackendEvent],
    cfg_idx: usize,
    id: PopupId,
    skip: &mut [bool],
) -> Option<f32> {
    let mut latest: Option<f32> = None;
    for (j, ev) in events.iter().enumerate().skip(cfg_idx + 1) {
        match *ev {
            BackendEvent::PreferredFractionalScale {
                id: sid,
                scale_factor,
            } if sid == id => {
                latest = Some(sanitize_scale_factor(scale_factor));
                skip[j] = true;
            }
            BackendEvent::Configured { id: cid, rect, .. } if cid == id && rect.is_valid() => {
                break;
            }
            BackendEvent::PopupDone { id: did } if did == id => break,
            BackendEvent::DisplayLost => break,
            _ => {}
        }
    }
    latest
}

/// True when a `PreferredFractionalScale` at `scale_idx` is followed in the same batch by a valid
/// `Configured` for `id` before `PopupDone`/`DisplayLost`, so `scale_authority` can update without
/// triggering a redundant pre-configure repaint on an already-mapped popup.
fn has_upcoming_valid_configure(events: &[BackendEvent], scale_idx: usize, id: PopupId) -> bool {
    for ev in events.iter().skip(scale_idx + 1) {
        match *ev {
            BackendEvent::Configured { id: cid, rect, .. } if cid == id && rect.is_valid() => {
                return true;
            }
            BackendEvent::PopupDone { id: did } if did == id => return false,
            BackendEvent::DisplayLost => return false,
            _ => {}
        }
    }
    false
}

impl PopupHost {
    #[doc(hidden)] pub fn ensure_action_queue(&mut self) -> &PopupActionQueue {
        self.actions.get_or_insert_with(PopupActionQueue::default)
    }

    #[doc(hidden)] pub fn reset_frame_retry(&mut self) {
        let _ = retry::step(&mut self.retry, FrameRetryEvent::Reset);
    }

    /// Returns a [`PopupActionSender`] bound to open popup `id` (or `None` when `id` is not open),
    /// allowing interactive `El` subtrees attached via [`Self::set_content`] or
    /// [`Self::set_content_builder`] to emit semantic actions without state-downcast panics.
    pub fn action_sender(&mut self, id: PopupId) -> Option<PopupActionSender> {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return None;
        }
        Some(self.ensure_action_queue().sender(id))
    }

    /// Drains all queued semantic [`PopupAction`]s emitted by interactive popup content in FIFO
    /// order. Zero allocation when empty or when no popup has ever opened.
    pub fn drain_actions(&mut self) -> Vec<PopupAction> {
        self.actions
            .as_ref()
            .map_or_else(Vec::new, PopupActionQueue::drain)
    }

    /// True when at least one [`PopupAction`] is waiting to be drained via [`Self::drain_actions`].
    pub fn has_pending_actions(&self) -> bool {
        self.actions.as_ref().is_some_and(|queue| !queue.is_empty())
    }

    /// Current explicit retry backoff state for transient popup swapchain acquire misses.
    pub const fn frame_retry_state(&self) -> FrameRetryState {
        self.retry
    }

    /// Computes the next bounded retry deadline (in host `Tx::clock()` seconds) after polling when
    /// at least one popup has a pending frame *without* an armed `wl_surface.frame` callback.
    ///
    /// Returns `None` when idle, when every pending popup is already waiting on `wl_surface.frame`
    /// (which wakes automatically on `wl_callback.done`), when `now` is non-finite, or after
    /// [`MAX_FRAME_RETRY_ATTEMPTS`](super::super::MAX_FRAME_RETRY_ATTEMPTS) consecutive misses
    /// without progress.
    pub fn next_retry_deadline(&mut self, now: f64) -> Option<f64> {
        let has_retryable = self.has_retryable_frames();
        let mut due = None;
        for effect in retry::step(
            &mut self.retry,
            FrameRetryEvent::Sync { now, has_retryable },
        ) {
            let FrameRetryEffect::WakeAt(t) = effect;
            due = Some(t);
        }
        due
    }

    /// Convenience helper for `AppSpec::poll`: schedules `tx.wake_at(due)` for the earliest
    /// pending acquire-miss retry deadline ([`Self::next_retry_deadline`]) or popup animation /
    /// timed-wake deadline ([`Self::next_motion_delay`]), returning `Some(due)`.
    pub fn schedule_retry_wake(&mut self, tx: &mut Tx) -> Option<f64> {
        let now = tx.clock();
        let retry_due = self.next_retry_deadline(now);
        let (motion_due, a11y_due) = if now.is_finite() && now >= 0.0 {
            (
                self.next_motion_delay().map(|delay| now + delay),
                self.next_a11y_delay().map(|delay| now + delay),
            )
        } else {
            (None, None)
        };
        let due = [retry_due, motion_due, a11y_due]
            .into_iter()
            .flatten()
            .reduce(f64::min)?;
        tx.wake_at(due);
        Some(due)
    }

    #[doc(hidden)] pub fn clear_pointer_focus_for_destroyed(&mut self, id: PopupId) {
        let _ = step_host_pointer(
            &mut self.pointer_focus,
            HostPointerEvent::PopupDestroyed { id },
        );
    }

    /// Drains backend wire events, applies same-batch `PreferredFractionalScale` before
    /// `Configured` so initial layout commits once at the authoritative scale, routes interactive
    /// pointer/wheel/keyboard/focus events directly into each popup's retained `PopupContent`
    /// runtime, and returns popup ids whose presentation was deferred during this batch.
    #[doc(hidden)] pub fn drain_backend_events(&mut self, now: Instant) -> Vec<PopupId> {
        let mut deferred = Vec::new();
        let mut events = self.backend.as_mut().drain_events();
        if events.is_empty() {
            return deferred;
        }
        let has_batch_frac = events.len() > 1
            && events
                .iter()
                .any(|e| matches!(e, BackendEvent::PreferredFractionalScale { .. }));
        let mut skip = if has_batch_frac {
            vec![false; events.len()]
        } else {
            Vec::new()
        };

        for idx in 0..events.len() {
            if has_batch_frac && skip[idx] {
                continue;
            }
            let ev = std::mem::replace(&mut events[idx], BackendEvent::DisplayLost);
            let Some(ev) = self.maybe_defer_shared_event(ev) else {
                continue;
            };
            match ev {
                BackendEvent::Configured { id, serial, rect } => {
                    let batch_scale = if has_batch_frac && rect.is_valid() {
                        hoist_trailing_fractional_scale(&events, idx, id, &mut skip)
                    } else {
                        None
                    };
                    if let Some(scale) = batch_scale
                        && let Some(entry) = self.entries.get_mut(&id)
                    {
                        entry.scale_authority = ScaleAuthority::ProtocolFractional(scale);
                    }
                    let effective_scale = batch_scale.or_else(|| {
                        self.entries.get(&id).and_then(|e| match e.scale_authority {
                            ScaleAuthority::ProtocolFractional(s) => Some(s),
                            ScaleAuthority::Parent => None,
                        })
                    });
                    if let Some(entry) = self.entries.get_mut(&id) {
                        entry.frame_wait.on_new_work();
                    }
                    self.reset_frame_retry();
                    self.step_popup_tracking(
                        id,
                        PopupEvent::Configured {
                            rect,
                            serial,
                            scale_factor: effective_scale,
                        },
                        &mut deferred,
                        now,
                    );
                }
                BackendEvent::Repositioned { id, token } => {
                    self.step_popup_at(id, PopupEvent::Repositioned { token }, now);
                }
                BackendEvent::PopupDone { id } => {
                    let live_children = self.direct_live_children(id).len();
                    self.step_popup_at(id, PopupEvent::CompositorPopupDone { live_children }, now);
                }
                BackendEvent::FrameReady { id } => {
                    deferred.retain(|&d| d != id);
                    if let Some(entry) = self.entries.get_mut(&id) {
                        entry.frame_wait = PendingFrameWait::None;
                    }
                    self.reset_frame_retry();
                }
                BackendEvent::PreferredScale { id, scale_factor } => {
                    if self.entries.get(&id).is_some_and(|e| {
                        matches!(e.scale_authority, ScaleAuthority::ProtocolFractional(_))
                    }) {
                        continue;
                    }
                    self.step_popup_tracking(
                        id,
                        PopupEvent::ScaleChanged { scale_factor },
                        &mut deferred,
                        now,
                    );
                }
                BackendEvent::PreferredFractionalScale { id, scale_factor } => {
                    let sanitized = sanitize_scale_factor(scale_factor);
                    if let Some(entry) = self.entries.get_mut(&id) {
                        entry.scale_authority = ScaleAuthority::ProtocolFractional(sanitized);
                    }
                    // When a valid `Configured` for `id` follows in the same batch, let that
                    // configure apply `scale_authority` in a single layout + commit pass.
                    if has_batch_frac && has_upcoming_valid_configure(&events, idx, id) {
                        continue;
                    }
                    self.step_popup_tracking(
                        id,
                        PopupEvent::ScaleChanged {
                            scale_factor: sanitized,
                        },
                        &mut deferred,
                        now,
                    );
                }
                BackendEvent::PointerEnter { id, x, y }
                | BackendEvent::PointerMotion { id, x, y } => {
                    self.route_pointer_move(id, x, y, now);
                }
                BackendEvent::PointerLeave { id } => {
                    self.route_pointer_leave(id, now);
                }
                BackendEvent::PointerCancel { id } => {
                    self.route_pointer_cancel(id, now);
                }
                BackendEvent::PointerButton {
                    id,
                    seat,
                    serial,
                    button,
                    pressed,
                    x,
                    y,
                } => {
                    self.route_pointer_button(id, seat, serial, button, pressed, x, y, now);
                }
                BackendEvent::PointerWheel { id, x, y, wheel } => {
                    self.route_pointer_wheel(id, x, y, wheel, now);
                }
                BackendEvent::Touch {
                    id,
                    touch_id,
                    seat,
                    serial,
                    phase,
                    x,
                    y,
                } => {
                    self.route_touch(id, touch_id, seat, serial, phase, x, y, now);
                }
                BackendEvent::OutsidePointerPress => {
                    self.handle_outside_click();
                }
                BackendEvent::ParentMoved => {
                    self.dismiss_all(PopupDismissReason::ParentMoved);
                }
                BackendEvent::ParentMovedPopup { id } => {
                    self.dismiss(id, PopupDismissReason::ParentMoved);
                }
                BackendEvent::ParentMinimized => {
                    let focused_ids: Vec<PopupId> = self
                        .order
                        .iter()
                        .copied()
                        .filter(|id| {
                            self.entries
                                .get(id)
                                .is_some_and(|e| e.state.holds_keyboard_focus())
                        })
                        .collect();
                    for id in focused_ids {
                        self.route_keyboard_focus(id, false, now);
                    }
                    self.serials.invalidate_all();
                    self.pending_parent_focus_restore = false;
                    self.dismiss_all(PopupDismissReason::ParentClosed);
                }
                BackendEvent::ParentDeactivated => {
                    let focused_ids: Vec<PopupId> = self
                        .order
                        .iter()
                        .copied()
                        .filter(|id| {
                            self.entries
                                .get(id)
                                .is_some_and(|e| e.state.holds_keyboard_focus())
                        })
                        .collect();
                    for id in focused_ids {
                        self.route_keyboard_focus(id, false, now);
                    }
                    self.serials.invalidate_all();
                    let ids: Vec<PopupId> = self.order.iter().copied().rev().collect();
                    for id in ids {
                        if self
                            .entries
                            .get(&id)
                            .is_some_and(|e| e.state.is_open() && e.dismiss_on_parent_deactivate)
                        {
                            self.dismiss(id, PopupDismissReason::ParentDeactivated);
                        }
                    }
                }
                BackendEvent::ParentClosed => {
                    self.handle_parent_closed();
                }
                BackendEvent::KeyboardFocus { id, focused } => {
                    self.route_keyboard_focus(id, focused, now);
                }
                BackendEvent::KeyboardModifiers {
                    id,
                    mods,
                    modifier_state,
                } => {
                    self.route_keyboard_modifiers(id, mods, modifier_state, now);
                }
                BackendEvent::KeyboardKey(key) => {
                    let BackendKeyEvent {
                        id,
                        seat,
                        serial,
                        physical,
                        logical,
                        text,
                        consumed_mods,
                        logical_modifier,
                        mods,
                        modifier_state,
                        pressed,
                        repeat,
                    } = *key;
                    self.route_keyboard_key(
                        id,
                        seat,
                        serial,
                        physical,
                        logical,
                        text,
                        consumed_mods,
                        logical_modifier,
                        mods,
                        modifier_state,
                        pressed,
                        repeat,
                        now,
                    );
                }
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                BackendEvent::FileDrop { id, step } => {
                    self.route_file_drop(id, *step, now);
                }
                BackendEvent::SeatRemoved { seat } => {
                    self.serials.invalidate_seat(seat);
                }
                BackendEvent::DisplayLost => {
                    self.serials.invalidate_all();
                    self.dismiss_all(PopupDismissReason::HostShutdown);
                }
            }
        }
        deferred
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn content_scroll_offset_f64(&self, id: PopupId, key: &str) -> Option<(f64, f64)> {
        self.entries
            .get(&id)?
            .content
            .as_deref()?
            .core()
            .scroll_offset_f64(key)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn content_has_focus(&self, id: PopupId) -> bool {
        self.entries
            .get(&id)
            .and_then(|e| e.content.as_deref())
            .is_some_and(|c| c.core().has_focus())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn content_window_focused(&self, id: PopupId) -> bool {
        self.entries
            .get(&id)
            .and_then(|e| e.content.as_deref())
            .is_some_and(super::content::PopupContent::window_focused)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn content_pointer(&self, id: PopupId) -> Option<(f32, f32)> {
        self.entries.get(&id)?.content.as_deref()?.core().pointer()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn content_pressing(&self, id: PopupId) -> bool {
        self.entries
            .get(&id)
            .and_then(|e| e.content.as_deref())
            .is_some_and(|c| c.core().pressing())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn content_core_mut(
        &mut self,
        id: PopupId,
    ) -> Option<&mut crate::runtime::RuntimeCore> {
        Some(self.entries.get_mut(&id)?.content.as_deref_mut()?.core_mut())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn content_has_action_queue(&self) -> bool {
        self.actions.is_some()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn content_motion_state(&self, id: PopupId) -> Option<super::PopupMotionState> {
        self.entries
            .get(&id)?
            .content
            .as_deref()
            .map(super::content::PopupContent::motion_state)
    }
}

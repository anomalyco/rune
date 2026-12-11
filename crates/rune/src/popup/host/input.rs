//! Host-side interactive input routing, same-batch fractional-scale ordering, explicit pointer
//! hover focus machine, semantic action draining, and bounded acquire-miss retry hooks for
//! [`PopupHost`].

use crate::input::host_events::WheelInput;
use crate::machine::Effects;
use crate::runtime::Unhandled;
use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode, PointerButton, Tx};

use super::super::actions::{PopupAction, PopupActionQueue, PopupActionSender};
use super::super::machine::PopupEvent;
use super::super::placement::sanitize_scale_factor;
use super::super::retry::{self, FrameRetryEffect, FrameRetryEvent, FrameRetryState};
use super::super::types::{
    PopupAnchorRect, PopupDismissReason, PopupId, PopupInputKind, PopupNotification,
};
use super::backend::{BackendEvent, BackendKeyEvent};
use super::runtime::PopupKeyDispatch;
use super::{PendingFrameWait, PopupHost, ScaleAuthority};

/// Explicit host-level pointer focus state tracking which popup surface currently holds hover so
/// moving between parent and child popups always clears stale hover on the previous popup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HostPointerFocus {
    #[default]
    Outside,
    OnPopup(PopupId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum HostPointerEvent {
    Move { id: PopupId, x: f32, y: f32 },
    Leave { id: PopupId },
    PopupDestroyed { id: PopupId },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum HostPointerEffect {
    Leave(PopupId),
    Move { id: PopupId, x: f32, y: f32 },
}

pub(super) fn step_host_pointer(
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
    pub(super) fn ensure_action_queue(&mut self) -> &PopupActionQueue {
        self.actions.get_or_insert_with(PopupActionQueue::default)
    }

    pub(super) fn reset_frame_retry(&mut self) {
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

    /// Convenience helper for `AppSpec::poll`: when a transient acquire miss left a retryable
    /// popup frame un-armed, schedules `tx.wake_at(due)` and returns `Some(due)`.
    pub fn schedule_retry_wake(&mut self, tx: &mut Tx) -> Option<f64> {
        let due = self.next_retry_deadline(tx.clock())?;
        tx.wake_at(due);
        Some(due)
    }

    pub(super) fn clear_pointer_focus_for_destroyed(&mut self, id: PopupId) {
        let _ = step_host_pointer(
            &mut self.pointer_focus,
            HostPointerEvent::PopupDestroyed { id },
        );
    }

    /// Drains backend wire events, applies same-batch `PreferredFractionalScale` before
    /// `Configured` so initial layout commits once at the authoritative scale, routes interactive
    /// pointer/wheel/keyboard/focus events directly into each popup's retained `PopupContent`
    /// runtime, and returns popup ids whose presentation was deferred during this batch.
    pub(super) fn drain_backend_events(&mut self) -> Vec<PopupId> {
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
                    );
                }
                BackendEvent::Repositioned { id, token } => {
                    self.step_popup(id, PopupEvent::Repositioned { token });
                }
                BackendEvent::PopupDone { id } => {
                    let live_children = self.direct_live_children(id).len();
                    self.step_popup(id, PopupEvent::CompositorPopupDone { live_children });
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
                    );
                }
                BackendEvent::PointerEnter { id, x, y }
                | BackendEvent::PointerMotion { id, x, y } => {
                    self.route_pointer_move(id, x, y);
                }
                BackendEvent::PointerLeave { id } => {
                    self.route_pointer_leave(id);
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
                    self.route_pointer_button(id, seat, serial, button, pressed, x, y);
                }
                BackendEvent::PointerWheel { id, x, y, wheel } => {
                    self.route_pointer_wheel(id, x, y, wheel);
                }
                BackendEvent::OutsidePointerPress => {
                    self.handle_outside_click();
                }
                BackendEvent::ParentMoved => {
                    self.dismiss_all(PopupDismissReason::ParentMoved);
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
                        self.route_keyboard_focus(id, false);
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
                        self.route_keyboard_focus(id, false);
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
                    self.route_keyboard_focus(id, focused);
                }
                BackendEvent::KeyboardModifiers {
                    id,
                    mods,
                    modifier_state,
                } => {
                    self.route_keyboard_modifiers(id, mods, modifier_state);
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
                    );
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

    fn mapped_geometry(&self, id: PopupId) -> Option<(PopupAnchorRect, f32)> {
        let entry = self.entries.get(&id)?;
        if !entry.state.is_mapped() {
            return None;
        }
        let rect = entry.state.rect()?;
        Some((rect, entry.effective_scale(self.scale_factor)))
    }

    fn finish_content_input(&mut self, id: PopupId, rect: PopupAnchorRect, scale: f32) {
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let (shell_close, user_close, became_dirty) = {
            let Some(entry) = self.entries.get_mut(&id) else {
                return;
            };
            let Some(content) = entry.content.as_deref_mut() else {
                return;
            };
            content.flush_input(rect, scale, dark, srgb);
            let shell = content.take_shell_close();
            let user = content.take_user_close_request();
            let dirty = content.is_dirty();
            if dirty {
                entry.frame_wait.on_new_work();
            }
            (shell, user, dirty)
        };
        if became_dirty {
            self.reset_frame_retry();
        }
        if shell_close {
            self.dismiss(id, PopupDismissReason::Programmatic);
        } else if user_close {
            self.dismiss(id, PopupDismissReason::Escape);
        }
    }

    fn apply_host_pointer_effects(&mut self, effects: Effects<HostPointerEffect>) {
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        for effect in effects {
            match effect {
                HostPointerEffect::Leave(prev_id) => {
                    let Some((rect, scale)) = self.mapped_geometry(prev_id) else {
                        continue;
                    };
                    if let Some(content) = self
                        .entries
                        .get_mut(&prev_id)
                        .and_then(|e| e.content.as_deref_mut())
                    {
                        content.ensure_laid_out(rect, scale, dark, srgb);
                        content.pointer_leave();
                    }
                    self.finish_content_input(prev_id, rect, scale);
                }
                HostPointerEffect::Move { id, x, y } => {
                    let Some((rect, scale)) = self.mapped_geometry(id) else {
                        continue;
                    };
                    let moved = self
                        .entries
                        .get_mut(&id)
                        .and_then(|e| e.content.as_deref_mut())
                        .is_some_and(|content| {
                            content.ensure_laid_out(rect, scale, dark, srgb);
                            content.pointer_move(x, y)
                        });
                    if moved {
                        self.finish_content_input(id, rect, scale);
                    }
                }
            }
        }
    }

    fn route_pointer_move(&mut self, id: PopupId, x: f32, y: f32) {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return;
        }
        let effects =
            step_host_pointer(&mut self.pointer_focus, HostPointerEvent::Move { id, x, y });
        self.apply_host_pointer_effects(effects);
    }

    fn route_pointer_leave(&mut self, id: PopupId) {
        let effects = step_host_pointer(&mut self.pointer_focus, HostPointerEvent::Leave { id });
        self.apply_host_pointer_effects(effects);
    }

    fn dismiss_outside_click_descendants(&mut self, ancestor: PopupId) {
        for child in self.direct_live_children_reverse(ancestor) {
            let wants_dismiss = self
                .entries
                .get(&child)
                .is_some_and(|e| e.state.is_open() && e.dismiss_on_outside_click);
            if wants_dismiss {
                self.dismiss(child, PopupDismissReason::OutsideClick);
            } else {
                self.dismiss_outside_click_descendants(child);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn route_pointer_button(
        &mut self,
        id: PopupId,
        seat: u32,
        serial: u32,
        button: PointerButton,
        pressed: bool,
        x: f32,
        y: f32,
    ) {
        if pressed {
            let _ = self.serials.record(seat, serial, PopupInputKind::Pointer);
        }
        self.push_notification(PopupNotification::PointerButtonOnPopup {
            id,
            seat,
            serial,
            pressed,
            x,
            y,
        });
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return;
        }
        // Clicking an ancestor menu row while a child submenu is open unwinds only descendants
        // opting into outside-click dismissal in strict topmost-first order, keeping `id` live so
        // its row handler still fires and may safely open a sibling grabbed submenu.
        if pressed {
            self.dismiss_outside_click_descendants(id);
        }
        let effects =
            step_host_pointer(&mut self.pointer_focus, HostPointerEvent::Move { id, x, y });
        for effect in effects {
            if let HostPointerEffect::Leave(prev_id) = effect
                && let Some((prect, pscale)) = self.mapped_geometry(prev_id)
            {
                let dark = self.system_dark;
                let srgb = self.srgb_blend;
                if let Some(content) = self
                    .entries
                    .get_mut(&prev_id)
                    .and_then(|e| e.content.as_deref_mut())
                {
                    content.ensure_laid_out(prect, pscale, dark, srgb);
                    content.pointer_leave();
                }
                self.finish_content_input(prev_id, prect, pscale);
            }
        }
        let Some((rect, scale)) = self.mapped_geometry(id) else {
            return;
        };
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let delivered = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|content| {
                content.ensure_laid_out(rect, scale, dark, srgb);
                content.pointer_button(x, y, button, pressed)
            });
        if delivered {
            self.finish_content_input(id, rect, scale);
        }
    }

    fn route_pointer_wheel(&mut self, id: PopupId, x: f32, y: f32, wheel: WheelInput) {
        let Some((rect, scale)) = self.mapped_geometry(id) else {
            return;
        };
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let delivered = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|content| {
                content.ensure_laid_out(rect, scale, dark, srgb);
                content.pointer_wheel(x, y, wheel)
            });
        if delivered {
            self.finish_content_input(id, rect, scale);
        }
    }

    fn route_keyboard_focus(&mut self, id: PopupId, focused: bool) {
        if !self.entries.contains_key(&id) {
            return;
        }
        self.step_popup(id, PopupEvent::KeyboardFocusChanged { focused });
        self.push_notification(PopupNotification::KeyboardFocusChanged { id, focused });
        if let Some(content) = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
        {
            content.window_focus(focused);
        }
        if let Some((rect, scale)) = self.mapped_geometry(id) {
            self.finish_content_input(id, rect, scale);
        }
    }

    fn route_keyboard_modifiers(
        &mut self,
        id: PopupId,
        mods: Mods,
        modifier_state: KeyModifierState,
    ) {
        let Some((rect, scale)) = self.mapped_geometry(id) else {
            return;
        };
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let queued = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|content| {
                content.ensure_laid_out(rect, scale, dark, srgb);
                content.set_modifiers(mods, modifier_state)
            });
        if queued {
            self.finish_content_input(id, rect, scale);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn route_keyboard_key(
        &mut self,
        id: PopupId,
        seat: u32,
        serial: u32,
        physical: Option<PhysicalKeyCode>,
        logical: Option<KeyEvent>,
        text: Option<String>,
        consumed_mods: Mods,
        logical_modifier: Option<Modifier>,
        mods: Mods,
        modifier_state: KeyModifierState,
        pressed: bool,
        repeat: bool,
    ) {
        if pressed && !repeat {
            let _ = self.serials.record(seat, serial, PopupInputKind::Keyboard);
        }
        let Some((is_open, dismiss_on_escape, has_content)) = self
            .entries
            .get(&id)
            .map(|e| (e.state.is_open(), e.dismiss_on_escape, e.content.is_some()))
        else {
            return;
        };
        if !is_open {
            return;
        }
        let is_plain_escape = pressed
            && !repeat
            && logical
                .as_ref()
                .is_some_and(|ev| ev.key == Key::Escape && ev.mods == Mods::default());

        let mapped = self.mapped_geometry(id);
        if !has_content || mapped.is_none() {
            if is_plain_escape && dismiss_on_escape {
                self.dismiss(id, PopupDismissReason::Escape);
            }
            return;
        }
        let Some((rect, scale)) = mapped else {
            return;
        };
        let unhandled = (is_plain_escape && dismiss_on_escape).then_some(Unhandled::Close);
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let queued = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|content| {
                content.ensure_laid_out(rect, scale, dark, srgb);
                content.keyboard_key(PopupKeyDispatch {
                    physical,
                    logical,
                    text,
                    consumed_mods,
                    logical_modifier,
                    mods,
                    modifier_state,
                    pressed,
                    repeat,
                    unhandled,
                })
            });
        if queued {
            self.finish_content_input(id, rect, scale);
        } else if is_plain_escape && dismiss_on_escape {
            self.dismiss(id, PopupDismissReason::Escape);
        }
    }

    #[cfg(test)]
    pub(crate) fn content_scroll_offset_f64(&self, id: PopupId, key: &str) -> Option<(f64, f64)> {
        self.entries
            .get(&id)?
            .content
            .as_deref()?
            .core()
            .scroll_offset_f64(key)
    }

    #[cfg(test)]
    pub(crate) fn content_has_focus(&self, id: PopupId) -> bool {
        self.entries
            .get(&id)
            .and_then(|e| e.content.as_deref())
            .is_some_and(|c| c.core().has_focus())
    }

    #[cfg(test)]
    pub(crate) fn content_window_focused(&self, id: PopupId) -> bool {
        self.entries
            .get(&id)
            .and_then(|e| e.content.as_deref())
            .is_some_and(super::content::PopupContent::window_focused)
    }

    #[cfg(test)]
    pub(crate) fn content_pointer(&self, id: PopupId) -> Option<(f32, f32)> {
        self.entries.get(&id)?.content.as_deref()?.core().pointer()
    }

    #[cfg(test)]
    pub(crate) fn content_has_action_queue(&self) -> bool {
        self.actions.is_some()
    }
}

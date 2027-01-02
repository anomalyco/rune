//! Effect execution, buffer-commit handoff, and topmost-first native teardown for
//! [`super::PopupHost`].

use crate::time::Instant;

use super::super::machine::{PopupEffect, PopupEffects, PopupEvent, PopupState};
use super::super::types::{
    MAX_POPUP_DEPTH, PopupAnchorRect, PopupDismissReason, PopupFallbackReason, PopupId,
    PopupNotification, PopupParent,
};
use super::content::PopupContent;
use super::{
    PendingFrameWait, PopupEntry, PopupHost, PresentOutcome, SubtreeFocus, expand_surface_rect,
};

/// Queues `id` once on `list` for a deferred present retry.
fn defer(list: Option<&mut Vec<PopupId>>, id: PopupId) {
    if let Some(list) = list
        && !list.contains(&id)
    {
        list.push(id);
    }
}

impl PopupHost {
    #[doc(hidden)] pub fn apply_effects(
        &mut self,
        id: PopupId,
        effects: PopupEffects,
        mut deferred: Option<&mut Vec<PopupId>>,
        now: Instant,
    ) {
        let (mut pending_ack, mut pending_geom, mut pending_present) = (None, None, None);

        for effect in effects {
            match effect {
                PopupEffect::AckConfigure { serial } => pending_ack = Some(serial),
                PopupEffect::CommitWindowGeometry { width, height } => {
                    pending_geom = Some((width, height));
                }
                PopupEffect::PresentFrame {
                    rect,
                    scale_factor,
                    configure_serial,
                } => pending_present = Some((rect, scale_factor, configure_serial)),
                PopupEffect::SendReposition { placement, token } => {
                    let scale = self
                        .entries
                        .get(&id)
                        .map_or(self.scale_factor, |e| e.effective_scale(self.scale_factor));
                    if let Err(reason) = self.backend.as_mut().reposition(
                        self.parent.as_ref(),
                        id,
                        &placement,
                        scale,
                        token,
                    ) {
                        let _ = self.step_state_only(id, PopupEvent::RepositionRejected);
                        if reason == PopupFallbackReason::RepositionUnsupported {
                            self.push_notification(PopupNotification::RepositionUnsupported { id });
                        }
                    }
                }
                PopupEffect::UpdateBufferScale { scale_factor } => {
                    if let Err(reason) = self.backend.as_mut().set_buffer_scale(id, scale_factor) {
                        self.fail_popup_surface(id, reason);
                        return;
                    }
                    if self.entries.get(&id).is_some_and(|e| {
                        e.content.as_deref().is_some_and(PopupContent::is_shared)
                    }) {
                        if let Some(content) = self.entries.get_mut(&id).and_then(|e| e.content.as_deref_mut()) {
                            content.mark_dirty();
                        }
                    } else if let Some((rect, true)) = self
                        .entries
                        .get(&id)
                        .and_then(|e| e.state.rect().map(|r| (r, e.state.is_mapped())))
                    {
                        match self.present_mapped_surface(id, rect, scale_factor, now) {
                            Ok(PresentOutcome::Presented) => {}
                            Ok(
                                PresentOutcome::Deferred | PresentOutcome::DeferredForFrameCallback,
                            ) => defer(deferred.as_deref_mut(), id),
                            Err(reason) => {
                                self.fail_popup_surface(id, reason);
                                return;
                            }
                        }
                    }
                }
                PopupEffect::CascadeDismissChildren { reason } => {
                    self.dismiss_descendants(id, reason);
                }
                PopupEffect::DestroyNativePopup => self.finish_native_destroy(id),
                PopupEffect::NotifyPlaced {
                    rect,
                    scale_factor,
                    configure_serial,
                } => {
                    self.push_notification(PopupNotification::Placed {
                        id,
                        rect,
                        scale_factor,
                        configure_serial,
                    });
                }
                PopupEffect::NotifyRepositioned {
                    token,
                    rect,
                    scale_factor,
                    configure_serial,
                } => {
                    self.push_notification(PopupNotification::Repositioned {
                        id,
                        token,
                        rect,
                        scale_factor,
                        configure_serial,
                    });
                }
                PopupEffect::NotifyDismissed { reason } => {
                    self.push_notification(PopupNotification::Dismissed { id, reason });
                }
                PopupEffect::InvalidateSerial { serial } => {
                    self.serials.reject(serial);
                    self.push_notification(PopupNotification::SerialInvalidated { serial });
                }
                PopupEffect::RestoreParentKeyboardFocus => {
                    if !self.owns_keyboard_focus() {
                        self.pending_parent_focus_restore = true;
                        self.push_notification(PopupNotification::RestoreParentFocus);
                    }
                }
            }
        }

        if let Some((rect, scale_factor, present_serial)) = pending_present {
            let serial = pending_ack.unwrap_or(present_serial);
            let (width, height) = pending_geom.unwrap_or((rect.width(), rect.height()));
            let commit_rect = PopupAnchorRect::new(rect.x(), rect.y(), width, height);
            let auth_scale = self
                .entries
                .get(&id)
                .map_or(scale_factor, |e| e.effective_scale(scale_factor));
            if self.commit_and_ack(id, serial, commit_rect, auth_scale, now) {
                defer(deferred, id);
            }
        }
    }

    /// Commits configure `serial` with a fresh frame and steps `FrameCommitted` once presented;
    /// returns `true` when the present deferred.
    fn commit_and_ack(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        now: Instant,
    ) -> bool {
        match self.present_surface(id, Some(serial), rect, scale_factor, now) {
            Ok(PresentOutcome::Presented) => {
                let configure_serial = serial;
                self.step_popup_at(id, PopupEvent::FrameCommitted { configure_serial }, now);
                false
            }
            Ok(PresentOutcome::Deferred | PresentOutcome::DeferredForFrameCallback) => true,
            Err(reason) => {
                self.fail_popup_surface(id, reason);
                false
            }
        }
    }

    #[doc(hidden)] pub fn fail_popup_surface(&mut self, id: PopupId, reason: PopupFallbackReason) {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return;
        }
        self.push_notification(PopupNotification::FallbackRequired { id, reason });
        let live_children = self.direct_live_children(id).len();
        self.step_popup(id, PopupEvent::SurfaceFailed { live_children });
    }

    fn prepare_entry_runtime(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        now: Instant,
    ) -> bool {
        let need_runtime = self.backend.as_ref().needs_runtime();
        let (dark, srgb, env) = (self.system_dark, self.srgb_blend, self.child_core_env());
        let should_alloc = self
            .entries
            .get(&id)
            .is_some_and(|e| e.content.is_none() && need_runtime);
        let sender = should_alloc.then(|| self.ensure_action_queue().sender(id));
        let bleed = self.effective_shadow_insets(id);
        let clipboard = &self.clipboard;
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        let surface_rect = expand_surface_rect(rect, bleed);
        if entry.content.is_none()
            && let Some(sender) = sender
        {
            let mut content = PopupContent::new_context(
                sender,
                (surface_rect.width(), surface_rect.height()),
                scale_factor,
                dark,
                srgb,
            );
            env.apply(content.core_mut());
            clipboard.configure(&mut content);
            entry.content = Some(Box::new(content));
        }
        if let Some(content) = entry.content.as_deref_mut() {
            content.prepare(surface_rect, scale_factor, dark, srgb, now);
        }
        true
    }

    fn record_present_outcome(&mut self, id: PopupId, outcome: PresentOutcome) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.frame_wait = match outcome {
                PresentOutcome::Presented => PendingFrameWait::None,
                PresentOutcome::Deferred => PendingFrameWait::AcquireRetry,
                PresentOutcome::DeferredForFrameCallback => PendingFrameWait::AwaitingFrameCallback,
            };
            if outcome.is_deferred()
                && let Some(content) = entry.content.as_deref_mut()
            {
                content.mark_deferred_dirty();
            }
        }
        if outcome == PresentOutcome::Presented {
            self.reset_frame_retry();
        }
    }

    /// Prepares `id`'s content and presents it, committing configure `serial` when given.
    fn present_surface(
        &mut self,
        id: PopupId,
        serial: Option<u32>,
        rect: PopupAnchorRect,
        scale_factor: f32,
        now: Instant,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if !self.prepare_entry_runtime(id, rect, scale_factor, now) {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        self.present_prepared_surface(id, serial, rect, scale_factor)
    }

    /// Presents an already-prepared popup `RuntimeCore` to the backend and records the outcome.
    pub(super) fn present_prepared_surface(
        &mut self,
        id: PopupId,
        serial: Option<u32>,
        rect: PopupAnchorRect,
        scale_factor: f32,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let rt = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .map(PopupContent::core_mut);
        let backend = self.backend.as_mut();
        let outcome = match serial {
            Some(serial) => backend.commit_configured(id, serial, rect, scale_factor, rt)?,
            None => backend.present_frame(id, rect, scale_factor, rt)?,
        };
        self.record_present_outcome(id, outcome);
        Ok(outcome)
    }

    #[doc(hidden)] pub fn present_mapped_surface(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        now: Instant,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        self.present_surface(id, None, rect, scale_factor, now)
    }

    #[doc(hidden)] pub fn flush_dirty_popups(&mut self, skip: &[PopupId], now: Instant) {
        // Recover automatically if a noisy `FrameReady` event was evicted from a full mailbox
        // while the backend's `wl_surface.frame` callback already completed.
        for &id in &self.order {
            if let Some(entry) = self.entries.get_mut(&id)
                && entry.frame_wait == PendingFrameWait::AwaitingFrameCallback
                && !self.backend.as_ref().is_frame_pending(id)
            {
                entry.frame_wait = PendingFrameWait::None;
            }
        }
        // `(id, configure serial to commit, rect, scale)`; a `None` serial repaints a mapped popup.
        let work: Vec<(PopupId, Option<u32>, PopupAnchorRect, f32)> = self
            .order
            .iter()
            .copied()
            .filter(|id| !skip.contains(id))
            .filter_map(|id| {
                let entry = self.entries.get(&id)?;
                if entry.content.as_deref().is_some_and(PopupContent::is_shared) {
                    return None;
                }
                if let PopupState::PendingCommit {
                    rect,
                    scale_factor,
                    configure_serial,
                    ..
                } = entry.state
                {
                    let scale = entry.effective_scale(scale_factor);
                    return Some((id, Some(configure_serial), rect, scale));
                }
                if !entry.state.is_mapped() {
                    return None;
                }
                let is_dirty = entry.content.as_deref().is_some_and(PopupContent::is_dirty);
                let motion_due = !is_dirty
                    && entry.frame_wait != PendingFrameWait::AwaitingFrameCallback
                    && !self.backend.as_ref().is_frame_pending(id)
                    && entry
                        .content
                        .as_deref()
                        .is_some_and(|c| c.motion_is_due(now));
                if !is_dirty && !motion_due {
                    return None;
                }
                let rect = entry.state.rect()?;
                Some((id, None, rect, entry.effective_scale(self.scale_factor)))
            })
            .collect();
        for (id, serial, rect, scale) in work {
            if let Some(serial) = serial {
                self.commit_and_ack(id, serial, rect, scale, now);
            } else {
                match self.present_mapped_surface(id, rect, scale, now) {
                    Ok(_) => {
                        let close = self
                            .entries
                            .get_mut(&id)
                            .and_then(|e| e.content.as_deref_mut())
                            .map(|c| (c.take_shell_close(), c.take_user_close_request()));
                        if let Some((shell_close, user_close)) = close {
                            if shell_close {
                                self.dismiss(id, PopupDismissReason::Programmatic);
                            } else if user_close {
                                self.dismiss(id, PopupDismissReason::Escape);
                            }
                        }
                    }
                    Err(reason) => self.fail_popup_surface(id, reason),
                }
            }
        }
    }

    /// True when open popup `id`'s native backing surface supports per-pixel alpha transparency
    /// (macOS `NSPanel`, Wayland `wl_surface`, Win32 DirectComposition, or X11 32-bit ARGB visual),
    /// or `false` when `id` is closed or backed by an opaque WSI fallback that clamped
    /// `shadow_insets` to `0.0`.
    pub fn popup_supports_transparency(&self, id: PopupId) -> bool {
        self.entries.get(&id).is_some_and(|e| e.state.is_open())
            && self.backend.as_ref().supports_transparency(id)
    }

    /// Effective symmetric logical shadow bleed (in points) active on open popup `id`'s backing
    /// surface. Returns `0.0` when `id` is not open, when no insets were requested, or when an
    /// opaque WSI fallback clamped requested insets to `0.0`.
    pub fn effective_shadow_insets(&self, id: PopupId) -> f32 {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return 0.0;
        }
        self.backend.as_ref().effective_shadow_insets(id)
    }

    /// Latest committed rectangle translated into root parent-window logical points (including any
    /// Rune-drawn title bar, matching `Tx::read_layout` and `Tx::read_presented`) by accumulating
    /// ancestor popup `(x, y)` configure offsets.
    pub fn root_relative_rect(&self, id: PopupId) -> Option<PopupAnchorRect> {
        let leaf = self.entries.get(&id)?;
        let rect = leaf.state.rect()?;
        let (mut ox, mut oy, mut cursor) = (rect.x(), rect.y(), leaf.parent);
        for _ in 0..=MAX_POPUP_DEPTH {
            match cursor {
                PopupParent::RootWindow => {
                    return Some(PopupAnchorRect::new(ox, oy, rect.width(), rect.height()));
                }
                PopupParent::Popup(parent_id) => {
                    let parent = self.entries.get(&parent_id)?;
                    let prect = parent.state.rect()?;
                    ox += prect.x();
                    oy += prect.y();
                    cursor = parent.parent;
                }
            }
        }
        None
    }

    /// Handles a pointer button press observed outside all popup surfaces.
    pub fn handle_outside_click(&mut self) {
        self.dismiss_open_where(PopupDismissReason::OutsideClick, |e| {
            e.dismiss_on_outside_click
        });
    }

    /// Dismisses every open popup matching `wants`, topmost first.
    fn dismiss_open_where(&mut self, reason: PopupDismissReason, wants: fn(&PopupEntry) -> bool) {
        let ids: Vec<PopupId> = self.order.iter().copied().rev().collect();
        for id in ids {
            if self.entries.get(&id).is_some_and(wants) {
                self.dismiss(id, reason);
            }
        }
    }

    /// Handles a pointer button press at root parent-window logical coordinates `(x, y)`
    /// (including any Rune-drawn title bar, matching `Tx::read_layout` and pointer events).
    pub fn handle_parent_pointer_press(&mut self, x: f32, y: f32) {
        let hit = self.order.iter().copied().rfind(|&id| {
            self.root_relative_rect(id)
                .is_some_and(|r| r.contains(x, y))
        });
        match hit {
            Some(ancestor) => self.dismiss_descendants(ancestor, PopupDismissReason::OutsideClick),
            None => self.handle_outside_click(),
        }
    }

    /// Handles an Escape key press, dismissing the topmost open popup that opts into Escape
    /// dismissal. Returns `true` when a popup consumed Escape.
    pub fn handle_escape(&mut self) -> bool {
        let target = self.order.iter().copied().rfind(|id| {
            self.entries
                .get(id)
                .is_some_and(|e| e.state.is_open() && e.dismiss_on_escape)
        });
        let Some(id) = target else {
            return false;
        };
        self.dismiss(id, PopupDismissReason::Escape);
        true
    }

    /// Notifies the host that its parent window gained or lost OS focus.
    pub fn handle_parent_focus_changed(&mut self, focused: bool) {
        if focused {
            self.pending_parent_focus_restore = false;
            return;
        }
        let now = self.clock.now();
        let _ = self.drain_backend_events(now);
        if self.owns_keyboard_focus() {
            return;
        }
        // On Wayland, `xdg_popup.grab` causes compositors (such as GNOME/Mutter) to send
        // `wl_keyboard.leave` to the parent toplevel before `wl_keyboard.enter` arrives on the
        // popup (often before its initial configure/buffer commit). Keep the popup open while an
        // explicit grab is live; the compositor sends `xdg_popup.popup_done` if the grab is
        // rejected or dismissed by switching windows or clicking outside.
        if self.backend.as_ref().compositor_manages_grab_dismiss()
            && self.topmost_grabbed().is_some()
        {
            return;
        }
        self.serials.invalidate_all();
        self.dismiss_open_where(PopupDismissReason::ParentDeactivated, |e| {
            e.dismiss_on_parent_deactivate
        });
    }

    /// Notifies the host that its parent window closed or was hidden; invalidates all serials
    /// (preserving `last_observed_wire_serial` so pre-close serials cannot resurrect), dismisses
    /// every popup (dropping GPU surfaces strictly before Wayland proxy teardown), and
    /// immediately releases any held parent `SerialGuard`.
    pub fn handle_parent_closed(&mut self) {
        self.serials.invalidate_all();
        self.pending_parent_focus_restore = false;
        self.dismiss_all(PopupDismissReason::ParentClosed);
        self.backend.as_mut().release_serial_guard();
    }

    fn finish_native_destroy(&mut self, id: PopupId) {
        self.clear_pointer_focus_for_destroyed(id);
        if let Some(shared) = self.shared.as_deref_mut() {
            shared.drop_events_for(id);
        }
        self.detach_popup_a11y(id);
        self.backend.as_mut().destroy(id);
        let parent_and_focus = self.entries.get(&id).map(|e| {
            let wanted = e.subtree_focus == SubtreeFocus::RestoreParentOnDismiss
                || matches!(
                    e.state,
                    PopupState::Dismissing {
                        restore_parent_focus: true,
                        ..
                    }
                );
            (e.parent, wanted)
        });
        let finish_effects = self.step_state_only(id, PopupEvent::NativeDestroyed);
        self.order.retain(|live| *live != id);
        let mut entry_info = self.entries.remove(&id);
        if let Some(content) = entry_info.as_mut().and_then(|e| e.content.as_deref_mut()) {
            content.flush_clipboard();
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(reqs) = content.core_mut().take_shared_popup_requests() {
                self.push_shared_popup_requests(reqs);
            }
        }
        let mut restored = false;
        for done_effect in finish_effects {
            match done_effect {
                PopupEffect::NotifyDismissed { reason } => {
                    self.push_notification(PopupNotification::Dismissed { id, reason });
                }
                PopupEffect::RestoreParentKeyboardFocus => restored = true,
                _ => {}
            }
        }
        if let Some((PopupParent::Popup(parent_id), true)) = parent_and_focus
            && let Some(parent_entry) = self.entries.get_mut(&parent_id)
            && parent_entry.return_focus_on_dismiss
        {
            parent_entry.subtree_focus = SubtreeFocus::RestoreParentOnDismiss;
        }
        if !restored
            && let Some(entry) = entry_info
            && entry.parent == PopupParent::RootWindow
            && entry.subtree_focus == SubtreeFocus::RestoreParentOnDismiss
            && entry.return_focus_on_dismiss
            && matches!(
                entry.state,
                PopupState::Dismissed { reason } if reason.should_restore_parent_focus()
            )
        {
            restored = true;
        }
        if restored && !self.owns_keyboard_focus() {
            self.pending_parent_focus_restore = true;
            self.push_notification(PopupNotification::RestoreParentFocus);
        }
        if let Some((PopupParent::Popup(parent_id), _)) = parent_and_focus {
            self.step_popup(parent_id, PopupEvent::ChildDismissed);
        }
        if self.order.is_empty() {
            self.reset_frame_retry();
        }
    }
}

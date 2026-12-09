//! Effect execution, buffer-commit handoff, and topmost-first native teardown for
//! [`super::PopupHost`].

use super::super::machine::{PopupEffect, PopupEffects, PopupEvent, PopupState};
use super::super::types::{
    MAX_POPUP_DEPTH, PopupAnchorRect, PopupDismissReason, PopupFallbackReason, PopupId,
    PopupNotification, PopupParent,
};
use super::content::PopupContent;
use super::{PendingFrameWait, PopupHost, PresentOutcome, SubtreeFocus};

impl PopupHost {
    pub(super) fn apply_effects(
        &mut self,
        id: PopupId,
        effects: PopupEffects,
        mut deferred: Option<&mut Vec<PopupId>>,
    ) {
        let mut pending_ack: Option<u32> = None;
        let mut pending_geom: Option<(f32, f32)> = None;
        let mut pending_present: Option<(PopupAnchorRect, f32, u32)> = None;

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
                } => {
                    pending_present = Some((rect, scale_factor, configure_serial));
                }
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
                    if let Some((rect, true)) = self
                        .entries
                        .get(&id)
                        .and_then(|e| e.state.rect().map(|r| (r, e.state.is_mapped())))
                    {
                        match self.present_mapped_surface(id, rect, scale_factor) {
                            Ok(PresentOutcome::Presented) => {}
                            Ok(
                                PresentOutcome::Deferred | PresentOutcome::DeferredForFrameCallback,
                            ) => {
                                if let Some(list) = deferred.as_deref_mut()
                                    && !list.contains(&id)
                                {
                                    list.push(id);
                                }
                            }
                            Err(reason) => {
                                self.fail_popup_surface(id, reason);
                                return;
                            }
                        }
                    }
                }
                PopupEffect::CascadeDismissChildren { reason } => {
                    for child in self.direct_live_children_reverse(id) {
                        if self.entries.get(&child).is_some_and(|e| e.state.is_open()) {
                            let child_kids = self.direct_live_children(child).len();
                            self.step_popup(
                                child,
                                PopupEvent::DismissRequested {
                                    reason,
                                    live_children: child_kids,
                                },
                            );
                        }
                    }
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
            match self.commit_configured_surface(id, serial, commit_rect, auth_scale) {
                Ok(PresentOutcome::Presented) => {
                    self.step_popup(
                        id,
                        PopupEvent::FrameCommitted {
                            configure_serial: serial,
                        },
                    );
                }
                Ok(PresentOutcome::Deferred | PresentOutcome::DeferredForFrameCallback) => {
                    if let Some(list) = deferred
                        && !list.contains(&id)
                    {
                        list.push(id);
                    }
                }
                Err(reason) => self.fail_popup_surface(id, reason),
            }
        }
    }

    pub(super) fn fail_popup_surface(&mut self, id: PopupId, reason: PopupFallbackReason) {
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
    ) -> bool {
        let need_runtime = self.backend.as_ref().needs_runtime();
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let should_alloc = self
            .entries
            .get(&id)
            .is_some_and(|e| e.content.is_none() && need_runtime);
        let sender = should_alloc.then(|| self.ensure_action_queue().sender(id));
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        if entry.content.is_none()
            && let Some(sender) = sender
        {
            entry.content = Some(Box::new(PopupContent::new_context(
                sender,
                (rect.width(), rect.height()),
                scale_factor,
                dark,
                srgb,
            )));
        }
        if let Some(content) = entry.content.as_deref_mut() {
            content.prepare(rect, scale_factor, dark, srgb);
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

    fn commit_configured_surface(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if !self.prepare_entry_runtime(id, rect, scale_factor) {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        let rt = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .map(PopupContent::core_mut);
        let outcome =
            self.backend
                .as_mut()
                .commit_configured(id, serial, rect, scale_factor, rt)?;
        self.record_present_outcome(id, outcome);
        Ok(outcome)
    }

    pub(super) fn present_mapped_surface(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if !self.prepare_entry_runtime(id, rect, scale_factor) {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        let rt = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .map(PopupContent::core_mut);
        let outcome = self
            .backend
            .as_mut()
            .present_frame(id, rect, scale_factor, rt)?;
        self.record_present_outcome(id, outcome);
        Ok(outcome)
    }

    pub(super) fn flush_dirty_popups(&mut self, skip: &[PopupId]) {
        enum PendingWork {
            CommitConfigured {
                id: PopupId,
                serial: u32,
                rect: PopupAnchorRect,
                scale: f32,
            },
            Repaint {
                id: PopupId,
                rect: PopupAnchorRect,
                scale: f32,
            },
        }
        let work: Vec<PendingWork> = self
            .order
            .iter()
            .copied()
            .filter(|id| !skip.contains(id))
            .filter_map(|id| {
                let entry = self.entries.get(&id)?;
                if let PopupState::PendingCommit {
                    rect,
                    scale_factor,
                    configure_serial,
                    ..
                } = entry.state
                {
                    return Some(PendingWork::CommitConfigured {
                        id,
                        serial: configure_serial,
                        rect,
                        scale: entry.effective_scale(scale_factor),
                    });
                }
                if !entry.state.is_mapped() {
                    return None;
                }
                if !entry.content.as_deref().is_some_and(PopupContent::is_dirty) {
                    return None;
                }
                let rect = entry.state.rect()?;
                let scale = entry.effective_scale(self.scale_factor);
                Some(PendingWork::Repaint { id, rect, scale })
            })
            .collect();
        for item in work {
            match item {
                PendingWork::CommitConfigured {
                    id,
                    serial,
                    rect,
                    scale,
                } => match self.commit_configured_surface(id, serial, rect, scale) {
                    Ok(PresentOutcome::Presented) => {
                        self.step_popup(
                            id,
                            PopupEvent::FrameCommitted {
                                configure_serial: serial,
                            },
                        );
                    }
                    Ok(PresentOutcome::Deferred | PresentOutcome::DeferredForFrameCallback) => {}
                    Err(reason) => self.fail_popup_surface(id, reason),
                },
                PendingWork::Repaint { id, rect, scale } => {
                    if let Err(reason) = self.present_mapped_surface(id, rect, scale) {
                        self.fail_popup_surface(id, reason);
                    }
                }
            }
        }
    }

    /// Latest committed rectangle translated into root parent-window content-local logical points
    /// by accumulating ancestor popup `(x, y)` configure offsets.
    pub fn root_relative_rect(&self, id: PopupId) -> Option<PopupAnchorRect> {
        let leaf = self.entries.get(&id)?;
        let leaf_rect = leaf.state.rect()?;
        let mut ox = leaf_rect.x();
        let mut oy = leaf_rect.y();
        let mut cursor = leaf.parent;
        for _ in 0..=MAX_POPUP_DEPTH {
            match cursor {
                PopupParent::RootWindow => {
                    return Some(PopupAnchorRect::new(
                        ox,
                        oy,
                        leaf_rect.width(),
                        leaf_rect.height(),
                    ));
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
        let ids: Vec<PopupId> = self.order.iter().copied().rev().collect();
        for id in ids {
            if self
                .entries
                .get(&id)
                .is_some_and(|e| e.state.is_open() && e.dismiss_on_outside_click)
            {
                self.dismiss(id, PopupDismissReason::OutsideClick);
            }
        }
    }

    /// Handles a pointer button press at root parent-window content-local coordinates `(x, y)`.
    pub fn handle_parent_pointer_press(&mut self, x: f32, y: f32) {
        let hit = self.order.iter().copied().rev().find(|&id| {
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
        let target = self.order.iter().copied().rev().find(|id| {
            self.entries
                .get(id)
                .is_some_and(|e| e.state.is_open() && e.dismiss_on_escape)
        });
        if let Some(id) = target {
            self.dismiss(id, PopupDismissReason::Escape);
            true
        } else {
            false
        }
    }

    /// Notifies the host that its parent window gained or lost OS focus.
    pub fn handle_parent_focus_changed(&mut self, focused: bool) {
        if focused {
            self.pending_parent_focus_restore = false;
            return;
        }
        let _ = self.drain_backend_events();
        if self.owns_keyboard_focus() {
            return;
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
        self.backend.as_mut().destroy(id);
        let parent_and_focus = self.entries.get(&id).map(|e| {
            let wanted = match e.state {
                PopupState::Dismissing {
                    restore_parent_focus,
                    ..
                } => {
                    restore_parent_focus || e.subtree_focus == SubtreeFocus::RestoreParentOnDismiss
                }
                _ => e.subtree_focus == SubtreeFocus::RestoreParentOnDismiss,
            };
            (e.parent, wanted)
        });
        let finish_effects = self.step_state_only(id, PopupEvent::NativeDestroyed);
        self.order.retain(|live| *live != id);
        let entry_info = self.entries.remove(&id);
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

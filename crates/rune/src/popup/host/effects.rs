//! Effect execution, buffer-commit handoff, and topmost-first native teardown for
//! [`super::PopupHost`].

use super::super::machine::{PopupEffect, PopupEffects, PopupEvent, PopupState};
use super::super::types::{
    MAX_POPUP_DEPTH, PopupAnchorRect, PopupFallbackReason, PopupId, PopupNotification, PopupParent,
};
use super::content::PopupContent;
use super::{PopupHost, SubtreeFocus};

impl PopupHost {
    pub(super) fn apply_effects(&mut self, id: PopupId, effects: PopupEffects) {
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
                        .and_then(|e| e.state.scale_factor())
                        .unwrap_or(self.scale_factor);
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
                        && let Err(reason) = self.present_mapped_surface(id, rect, scale_factor)
                    {
                        self.fail_popup_surface(id, reason);
                        return;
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
            match self.commit_configured_surface(id, serial, commit_rect, scale_factor) {
                Ok(()) => {
                    self.step_popup(
                        id,
                        PopupEvent::FrameCommitted {
                            configure_serial: serial,
                        },
                    );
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
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        if entry.content.is_none() && need_runtime {
            entry.content = Some(Box::new(PopupContent::new(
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

    fn commit_configured_surface(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        if !self.prepare_entry_runtime(id, rect, scale_factor) {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        let rt = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .map(PopupContent::core_mut);
        self.backend
            .as_mut()
            .commit_configured(id, serial, rect, scale_factor, rt)
    }

    pub(super) fn present_mapped_surface(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        if !self.prepare_entry_runtime(id, rect, scale_factor) {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        let rt = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .map(PopupContent::core_mut);
        self.backend
            .as_mut()
            .present_frame(id, rect, scale_factor, rt)
    }

    pub(super) fn flush_dirty_popups(&mut self) {
        let dirty_ids: Vec<(PopupId, PopupAnchorRect, f32)> = self
            .order
            .iter()
            .copied()
            .filter_map(|id| {
                let entry = self.entries.get(&id)?;
                if !entry.state.is_mapped() {
                    return None;
                }
                if !entry.content.as_deref().is_some_and(PopupContent::is_dirty) {
                    return None;
                }
                let rect = entry.state.rect()?;
                let scale = entry.state.scale_factor().unwrap_or(self.scale_factor);
                Some((id, rect, scale))
            })
            .collect();
        for (id, rect, scale) in dirty_ids {
            if let Err(reason) = self.present_mapped_surface(id, rect, scale) {
                self.fail_popup_surface(id, reason);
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

    fn finish_native_destroy(&mut self, id: PopupId) {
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
    }
}

//! Effect execution and topmost-first native teardown for [`super::PopupHost`].

use super::super::machine::{PopupEffect, PopupEffects, PopupEvent, PopupState};
use super::super::types::{PopupFallbackReason, PopupId, PopupNotification, PopupParent};
use super::{PopupHost, SubtreeFocus};

impl PopupHost {
    pub(super) fn apply_effects(&mut self, id: PopupId, effects: PopupEffects) {
        let mut pending_ack: Option<u32> = None;
        let mut pending_geom: Option<(f32, f32)> = None;

        for effect in effects {
            match effect {
                PopupEffect::AckConfigure { serial } => pending_ack = Some(serial),
                PopupEffect::CommitWindowGeometry { width, height } => {
                    pending_geom = Some((width, height));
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
                    self.backend.as_mut().set_buffer_scale(id, scale_factor);
                }
                PopupEffect::CascadeDismissChildren { reason } => {
                    for child in self.direct_live_children_reverse(id) {
                        if self.entries.get(&child).is_some_and(|e| e.state.is_open()) {
                            let child_kids = self.direct_live_children(child).len();
                            self.step_popup(
                                child,
                                PopupEvent::DismissRequested { reason, live_children: child_kids },
                            );
                        }
                    }
                }
                PopupEffect::DestroyNativePopup => self.finish_native_destroy(id),
                PopupEffect::NotifyPlaced { rect, scale_factor, configure_serial } => {
                    self.push_notification(PopupNotification::Placed {
                        id,
                        rect,
                        scale_factor,
                        configure_serial,
                    });
                }
                PopupEffect::NotifyRepositioned { token, rect, scale_factor, configure_serial } => {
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

        if let Some(serial) = pending_ack {
            let (w, h) = pending_geom.unwrap_or((1.0, 1.0));
            self.backend.as_mut().ack_configure(id, serial, w, h);
        }
    }

    fn finish_native_destroy(&mut self, id: PopupId) {
        self.backend.as_mut().destroy(id);
        let parent_and_focus = self.entries.get(&id).map(|e| {
            let wanted = match e.state {
                PopupState::Dismissing { restore_parent_focus, .. } => {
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
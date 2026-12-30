//! Selection handle, floating cursor, `UIEditMenuInteraction`, and shake / three-finger undo
//! coordination for `RuneView`.
//!
//! All UIKit presentation/dismissal effects are collected into [`PendingSelectionUi`] while
//! `cell.inner` is borrowed and flushed onto [`SelectionUiHost`] AFTER releasing `cell.inner`,
//! preventing re-entrant borrow panics from synchronous UIKit delegate callbacks.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::Arc;

use rune_objc::AnyObject;

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::edit_actions::EditAction;
use crate::platform::ios::edit_menu::{
    self, EditMenuActions, EditMenuContent, EditMenuEffect, EditMenuEvent, EditMenuHost,
};
use crate::platform::ios::field_touch::{
    self, FieldTouchEffect, FieldTouchEvent, HandleOverlayPose, SelectionHandlesOverlay,
};
use crate::platform::ios::machine::Surface;
use crate::platform::ios::text::undo::{self, ShakeAlertHost, ShakeChoice, UndoEffect, UndoEvent};

use super::ViewInner;

mod callbacks;

pub(super) use callbacks::route_touch;
pub(in crate::platform::ios) use callbacks::{
    handle_edit_menu_dismissed, handle_edit_menu_pick, handle_edit_menu_popup_pick,
    handle_floating_cursor_begin, handle_floating_cursor_end, handle_floating_cursor_update,
    handle_motion_ended, handle_shake_choice,
};

/// UIKit objects owned outside `cell.inner` so synchronous delegate callbacks never double-borrow.
#[derive(Default)]
pub(super) struct SelectionUiHost {
    edit_menu: EditMenuHost,
    handles: SelectionHandlesOverlay,
    shake_alert: ShakeAlertHost,
}

/// Deferred UIKit mutations collected during a `ViewInner` step and flushed after releasing the
/// `RefCell` borrow.
#[derive(Default)]
pub(super) struct PendingSelectionUi {
    pub(super) overlay: Option<HandleOverlayPose>,
    pub(super) menu_present: Option<([f32; 4], (f32, f32), EditMenuContent)>,
    pub(super) menu_update: Option<([f32; 4], EditMenuContent)>,
    pub(super) menu_dismiss: bool,
    pub(super) shake_present: Option<(bool, bool)>,
    pub(super) shake_dismiss: bool,
    pub(super) teardown: bool,
}

impl PendingSelectionUi {
    pub(super) fn is_empty(&self) -> bool {
        self.overlay.is_none()
            && self.menu_present.is_none()
            && self.menu_update.is_none()
            && !self.menu_dismiss
            && self.shake_present.is_none()
            && !self.shake_dismiss
            && !self.teardown
    }
}

/// Applies collected UIKit selection/menu/alert effects after `cell.inner` has been released.
///
/// # Safety
/// Must be called on UIKit's main thread with a live `RuneView` and unborrowed `cell.inner`.
pub(super) unsafe fn flush_ui(
    host_cell: &RefCell<SelectionUiHost>,
    view: &AnyObject,
    slot: &Arc<WakeSlot>,
    pending: PendingSelectionUi,
    alive: bool,
) {
    if pending.is_empty() {
        return;
    }
    let fallback_undo = {
        let Ok(mut host) = host_cell.try_borrow_mut() else {
            return;
        };
        if pending.teardown {
            unsafe {
                host.shake_alert.dismiss();
                host.edit_menu.teardown(view);
                host.handles.teardown();
            }
            return;
        }
        if pending.shake_dismiss {
            unsafe { host.shake_alert.dismiss() };
        }
        if pending.menu_dismiss {
            unsafe { host.edit_menu.dismiss(view) };
        }
        if !alive {
            return;
        }
        if let Some(pose) = pending.overlay {
            unsafe { host.handles.apply(view, pose) };
        }
        if let Some((rect, pt, content)) = pending.menu_present {
            // SAFETY: caller guarantees main thread, live `view`, and unborrowed `cell.inner`.
            unsafe { host.edit_menu.present(view, slot, rect, pt, content) };
        } else if let Some((rect, content)) = pending.menu_update {
            // SAFETY: caller guarantees main thread, live `view`, and unborrowed `cell.inner`.
            unsafe { host.edit_menu.update_position(view, rect, content) };
        }
        if let Some((can_undo, can_redo)) = pending.shake_present {
            let shown = unsafe {
                host.shake_alert
                    .present(view, Arc::clone(slot), can_undo, can_redo)
            };
            !shown && can_undo
        } else {
            false
        }
    };
    if fallback_undo && let Some(retained) = slot.upgrade() {
        // No presenting VC was reachable; fall back directly to Undo so shake still works in
        // bare embedded views.
        unsafe { handle_shake_choice(&retained, ShakeChoice::Undo) };
    }
}

fn current_viewport(inner: &ViewInner) -> (f32, f32) {
    match inner.state.surface {
        Surface::Attached { viewport, .. } => viewport,
        Surface::Detached => (0.0, 0.0),
    }
}

fn current_caret_rect(inner: &ViewInner) -> [f32; 4] {
    inner
        .text_sessions
        .active()
        .map_or([0.0, 0.0, 2.0, 18.0], |s| s.caret_rect)
}

fn query_live_actions(inner: &mut ViewInner, include_undo_redo: bool) -> EditMenuActions {
    let can_cut = inner.app.can_perform_edit_action(EditAction::Cut);
    let can_copy = inner.app.can_perform_edit_action(EditAction::Copy);
    let can_paste = inner.app.can_perform_edit_action(EditAction::Paste);
    let can_select_all = inner.app.can_perform_edit_action(EditAction::SelectAll);
    let can_undo = include_undo_redo && inner.app.can_perform_edit_action(EditAction::Undo);
    let can_redo = include_undo_redo && inner.app.can_perform_edit_action(EditAction::Redo);
    EditMenuActions::from_flags(
        can_cut,
        can_copy,
        can_paste,
        can_select_all,
        can_undo,
        can_redo,
    )
}

fn apply_edit_menu_effects(
    inner: &mut ViewInner,
    effects: crate::machine::Effects<EditMenuEffect>,
    pending: &mut PendingSelectionUi,
) -> bool {
    let mut needs_wake = false;
    for eff in effects {
        match eff {
            EditMenuEffect::Present {
                target_rect,
                source_point,
                content,
            } => {
                pending.menu_dismiss = false;
                pending.menu_update = None;
                pending.menu_present = Some((target_rect, source_point, content));
            }
            EditMenuEffect::UpdatePosition {
                target_rect,
                content,
                ..
            } => {
                if pending.menu_present.is_none() {
                    pending.menu_update = Some((target_rect, content));
                }
            }
            EditMenuEffect::Dismiss => {
                pending.menu_present = None;
                pending.menu_update = None;
                pending.menu_dismiss = true;
            }
            EditMenuEffect::ResolvePopup(picked) => {
                inner.app.resolve_text_menu(picked.as_deref());
                needs_wake = true;
            }
            EditMenuEffect::DispatchAction(action) => {
                if inner.app.perform_edit_action(action) {
                    needs_wake = true;
                }
            }
        }
    }
    needs_wake
}

fn request_menu_for_selection(inner: &mut ViewInner, pending: &mut PendingSelectionUi) -> bool {
    let snap = inner.app.touch_selection_snapshot();
    let (target_rect, source_point) =
        edit_menu::anchor_for_selection(snap.as_ref(), current_caret_rect(inner), current_viewport(inner));
    if inner.app.open_selection_text_menu()
        && let Some(show) = inner.app.take_text_menu()
    {
        let content = EditMenuContent::from_popup_menu(
            &show.menu,
            snap.is_some_and(|s| s.can_select_all),
        );
        let effs = edit_menu::step_edit_menu(
            &mut inner.edit_menu,
            EditMenuEvent::Show {
                target_rect,
                source_point,
                content,
                has_pending_popup: true,
            },
        );
        return apply_edit_menu_effects(inner, effs, pending);
    }
    if snap.is_some() {
        return false;
    }
    let actions = query_live_actions(inner, false);
    if !actions.is_empty() {
        let effs = edit_menu::step_edit_menu(
            &mut inner.edit_menu,
            EditMenuEvent::Show {
                target_rect,
                source_point,
                content: EditMenuContent::Standard(actions),
                has_pending_popup: false,
            },
        );
        return apply_edit_menu_effects(inner, effs, pending);
    }
    false
}

fn apply_field_touch_effects(
    inner: &mut ViewInner,
    effects: crate::machine::Effects<FieldTouchEffect>,
    pending: &mut PendingSelectionUi,
) -> (bool, Option<(f32, f32)>) {
    let mut needs_wake = false;
    let mut floating_target = None;
    for eff in effects {
        match eff {
            FieldTouchEffect::GrabHandle { handle, x, y } => {
                if inner.app.touch_handle_grab(handle, x, y) {
                    needs_wake = true;
                }
            }
            FieldTouchEffect::DragHandle { x, y } => {
                if inner.app.touch_handle_drag(x, y) {
                    needs_wake = true;
                }
            }
            FieldTouchEffect::ReleaseHandle => {
                inner.app.touch_handle_release();
                needs_wake = true;
            }
            FieldTouchEffect::MoveFloatingCursor { target } => {
                floating_target = Some(target);
            }
            FieldTouchEffect::HideEditMenu => {
                let effs = edit_menu::step_edit_menu(&mut inner.edit_menu, EditMenuEvent::Hide);
                needs_wake |= apply_edit_menu_effects(inner, effs, pending);
            }
            FieldTouchEffect::RequestEditMenu => {
                needs_wake |= request_menu_for_selection(inner, pending);
            }
            FieldTouchEffect::UpdateOverlay(pose) => {
                pending.overlay = Some(pose);
            }
        }
    }
    (needs_wake, floating_target)
}

/// Synchronizes native selection handles and `UIEditMenuInteraction` after each rendered frame.
pub(super) fn sync_after_frame(inner: &mut ViewInner, pending: &mut PendingSelectionUi) {
    let snap = inner.app.touch_selection_snapshot();
    let focus_gen = inner.app.focus_gen();
    let text_menu = inner.app.take_text_menu();
    let ft_effs = field_touch::step_field_touch(
        &mut inner.field_touch,
        FieldTouchEvent::Sync {
            snapshot: snap,
            focus_gen,
            menu_opened: text_menu.is_some(),
        },
    );
    let _ = apply_field_touch_effects(inner, ft_effs, pending);

    if let Some(show) = text_menu {
        let fallback_rect = if snap.is_none()
            && show.at.0.is_finite()
            && show.at.1.is_finite()
            && (show.at.0 != 0.0 || show.at.1 != 0.0)
        {
            [show.at.0, show.at.1, 2.0, 18.0]
        } else {
            current_caret_rect(inner)
        };
        let (target_rect, source_point) =
            edit_menu::anchor_for_selection(snap.as_ref(), fallback_rect, current_viewport(inner));
        let content = EditMenuContent::from_popup_menu(
            &show.menu,
            snap.is_some_and(|s| s.can_select_all),
        );
        let effs = edit_menu::step_edit_menu(
            &mut inner.edit_menu,
            EditMenuEvent::Show {
                target_rect,
                source_point,
                content,
                has_pending_popup: true,
            },
        );
        let _ = apply_edit_menu_effects(inner, effs, pending);
    } else if inner.edit_menu.is_visible() && !inner.field_touch.is_manipulating() {
        let (target_rect, source_point) = if inner.edit_menu.has_pending_popup()
            && snap.is_none()
            && inner.text_sessions.active().is_none()
            && let edit_menu::EditMenuPhase::Visible {
                target_rect,
                source_point,
                ..
            } = &inner.edit_menu.phase
        {
            (*target_rect, *source_point)
        } else {
            edit_menu::anchor_for_selection(
                snap.as_ref(),
                current_caret_rect(inner),
                current_viewport(inner),
            )
        };
        let ev = if inner.edit_menu.has_pending_popup() {
            // Preserve the open popup's custom EditMenuContent across subsequent frames while
            // the runtime's front text menu stays open; only reposition on rect_moved or dismiss
            // once the runtime's front text menu has ended.
            EditMenuEvent::SyncPopup {
                target_rect,
                source_point,
                popup_still_open: inner.app.has_open_text_menu(),
            }
        } else {
            let actions = query_live_actions(inner, false);
            EditMenuEvent::Sync {
                target_rect,
                source_point,
                content: EditMenuContent::Standard(actions),
            }
        };
        let effs = edit_menu::step_edit_menu(&mut inner.edit_menu, ev);
        let _ = apply_edit_menu_effects(inner, effs, pending);
    }
}

/// Hides the edit menu when typing starts via soft or hardware keyboard.
pub(super) fn hide_edit_menu(inner: &mut ViewInner, pending: &mut PendingSelectionUi) {
    inner.field_touch.clear_pending_menu();
    let effs = edit_menu::step_edit_menu(&mut inner.edit_menu, EditMenuEvent::Hide);
    let _ = apply_edit_menu_effects(inner, effs, pending);
}

/// Cancels active handle drags, floating cursor, three-finger undo gestures, and dismisses menus
/// on background, detach, or teardown.
pub(super) fn cancel_all(inner: &mut ViewInner, pending: &mut PendingSelectionUi, teardown: bool) {
    let ft_effs =
        field_touch::step_field_touch(&mut inner.field_touch, FieldTouchEvent::CancelAll);
    let _ = apply_field_touch_effects(inner, ft_effs, pending);

    let undo_effs = undo::step_undo(&mut inner.undo_gestures, UndoEvent::CancelAll);
    for eff in undo_effs {
        if eff == UndoEffect::DismissShakeAlert {
            pending.shake_dismiss = true;
        }
    }

    let menu_effs = edit_menu::step_edit_menu(&mut inner.edit_menu, EditMenuEvent::Hide);
    let _ = apply_edit_menu_effects(inner, menu_effs, pending);
    if teardown {
        pending.teardown = true;
    }
}

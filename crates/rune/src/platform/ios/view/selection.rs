//! Selection handle, floating cursor, `UIEditMenuInteraction`, and shake / three-finger undo
//! coordination for `RuneView`.
//!
//! All UIKit presentation/dismissal effects are collected into [`PendingSelectionUi`] while
//! `cell.inner` is borrowed and flushed onto [`SelectionUiHost`] AFTER releasing `cell.inner`,
//! preventing re-entrant borrow panics from synchronous UIKit delegate callbacks.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;

use crate::TouchPhase;
use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::edit_actions::EditAction;
use crate::platform::ios::edit_menu::{
    self, EditMenuActions, EditMenuEffect, EditMenuEvent, EditMenuHost,
};
use crate::platform::ios::field_touch::{
    self, FieldTouchEffect, FieldTouchEvent, HandleOverlayPose, SelectionHandlesOverlay,
};
use crate::platform::ios::machine::{Event, Surface};
use crate::platform::ios::text::geometry;
use crate::platform::ios::text::session::SessionId;
use crate::platform::ios::text::undo::{
    self, ShakeAlertHost, ShakeChoice, UndoEffect, UndoEvent,
};
use crate::platform::ios::{pacing, touch};

use super::{ViewInner, cell_ptr, mutate_text_session, retain_live_view, step_view_retained};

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
    pub(super) menu_present: Option<([f32; 4], (f32, f32), EditMenuActions)>,
    pub(super) menu_update: Option<([f32; 4], EditMenuActions)>,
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
        if let Some((rect, pt, actions)) = pending.menu_present {
            unsafe { host.edit_menu.present(view, slot, rect, pt, actions) };
        } else if let Some((rect, actions)) = pending.menu_update {
            unsafe { host.edit_menu.update_position(view, rect, actions) };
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
                actions,
            } => {
                pending.menu_dismiss = false;
                pending.menu_update = None;
                pending.menu_present = Some((target_rect, source_point, actions));
            }
            EditMenuEffect::UpdatePosition {
                target_rect,
                actions,
                ..
            } => {
                if pending.menu_present.is_none() {
                    pending.menu_update = Some((target_rect, actions));
                }
            }
            EditMenuEffect::Dismiss => {
                pending.menu_present = None;
                pending.menu_update = None;
                pending.menu_dismiss = true;
            }
            EditMenuEffect::ResolvePopup(picked) => {
                inner.app.resolve_text_menu(picked);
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
        let actions = EditMenuActions::from_popup_menu(
            &show.menu,
            snap.is_some_and(|s| s.can_select_all),
        );
        let effs = edit_menu::step_edit_menu(
            &mut inner.edit_menu,
            EditMenuEvent::Show {
                target_rect,
                source_point,
                actions,
                has_pending_popup: true,
            },
        );
        return apply_edit_menu_effects(inner, effs, pending);
    }
    let actions = query_live_actions(inner, false);
    if !actions.is_empty() {
        let effs = edit_menu::step_edit_menu(
            &mut inner.edit_menu,
            EditMenuEvent::Show {
                target_rect,
                source_point,
                actions,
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
    let text_menu = inner.app.take_text_menu();
    let ft_effs =
        field_touch::step_field_touch(&mut inner.field_touch, FieldTouchEvent::Sync { snapshot: snap });
    let _ = apply_field_touch_effects(inner, ft_effs, pending);

    let (target_rect, source_point) =
        edit_menu::anchor_for_selection(snap.as_ref(), current_caret_rect(inner), current_viewport(inner));

    if let Some(show) = text_menu {
        let actions = EditMenuActions::from_popup_menu(
            &show.menu,
            snap.is_some_and(|s| s.can_select_all),
        );
        let effs = edit_menu::step_edit_menu(
            &mut inner.edit_menu,
            EditMenuEvent::Show {
                target_rect,
                source_point,
                actions,
                has_pending_popup: true,
            },
        );
        let _ = apply_edit_menu_effects(inner, effs, pending);
    } else if inner.edit_menu.is_visible() && !inner.field_touch.is_manipulating() {
        let actions = query_live_actions(inner, false);
        let effs = edit_menu::step_edit_menu(
            &mut inner.edit_menu,
            EditMenuEvent::Sync {
                target_rect,
                source_point,
                actions,
            },
        );
        let _ = apply_edit_menu_effects(inner, effs, pending);
    }
}

/// Hides the edit menu when typing starts via soft or hardware keyboard.
pub(super) fn hide_edit_menu(inner: &mut ViewInner, pending: &mut PendingSelectionUi) {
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

/// Routes one raw UIKit touch through three-finger undo and selection handle drag before falling
/// back to normal `RuneView` touch forwarding. Returns `true` when the touch was consumed.
pub(super) unsafe fn route_touch(
    view: &Retained<AnyObject>,
    id: u64,
    raw_phase: isize,
    x: f32,
    y: f32,
    time_secs: f64,
) -> bool {
    let Some(phase) = touch::phase_from_raw(raw_phase) else {
        return false;
    };
    let Some((x, y)) = touch::sanitize_point(x, y) else {
        return false;
    };
    let time_secs = touch::sanitize_timestamp(time_secs);

    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return false;
    }

    let mut pending = PendingSelectionUi::default();
    let (consumed, needs_wake) = {
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return false;
        };
        let Some(inner) = guard.as_mut() else {
            return false;
        };

        let mut wake = false;
        let was_claiming_3f = inner.undo_gestures.claims_touches();
        let undo_effs = undo::step_undo(
            &mut inner.undo_gestures,
            UndoEvent::Touch {
                id,
                phase,
                x,
                y,
                time_secs,
            },
        );
        for eff in undo_effs {
            match eff {
                UndoEffect::ClaimTouches => {
                    let ft_effs = field_touch::step_field_touch(
                        &mut inner.field_touch,
                        FieldTouchEvent::CancelAll,
                    );
                    let (w, _) = apply_field_touch_effects(inner, ft_effs, &mut pending);
                    wake |= w;
                    for (tid, kind) in inner.state.touches.cancel_all_with_kind() {
                        let telemetry = crate::el::PointerTelemetry { kind, id: tid, metrics: None };
                        inner.app.touch(tid, TouchPhase::Cancelled, 0.0, 0.0, time_secs, telemetry);
                        wake = true;
                    }
                }
                UndoEffect::Perform(action) => {
                    if inner.app.perform_edit_action(action) {
                        wake = true;
                    }
                }
                UndoEffect::ToggleEditMenu => {
                    let snap = inner.app.touch_selection_snapshot();
                    let (target_rect, source_point) = edit_menu::anchor_for_selection(
                        snap.as_ref(),
                        current_caret_rect(inner),
                        current_viewport(inner),
                    );
                    let actions = query_live_actions(inner, true);
                    let effs = edit_menu::step_edit_menu(
                        &mut inner.edit_menu,
                        EditMenuEvent::Toggle {
                            target_rect,
                            source_point,
                            actions,
                        },
                    );
                    wake |= apply_edit_menu_effects(inner, effs, &mut pending);
                }
                UndoEffect::PresentShakeAlert { .. } | UndoEffect::DismissShakeAlert => {}
            }
        }

        if was_claiming_3f || inner.undo_gestures.claims_touches() {
            (true, wake)
        } else {
            let was_claiming_handle = inner.field_touch.claims_touch(id);
            let ft_ev = match phase {
                TouchPhase::Started => FieldTouchEvent::TouchBegan { id, x, y },
                TouchPhase::Moved => FieldTouchEvent::TouchMoved { id, x, y },
                TouchPhase::Ended => FieldTouchEvent::TouchEnded { id, x, y },
                TouchPhase::Cancelled => FieldTouchEvent::TouchCancelled { id },
            };
            let ft_effs = field_touch::step_field_touch(&mut inner.field_touch, ft_ev);
            let (w, _) = apply_field_touch_effects(inner, ft_effs, &mut pending);
            wake |= w;
            let claimed = was_claiming_handle || inner.field_touch.claims_touch(id);
            (claimed, wake)
        }
    };

    if !pending.is_empty() {
        unsafe {
            flush_ui(
                &(*cell).selection_host,
                &**view,
                &(*cell).slot,
                pending,
                (*cell).slot.is_alive(),
            );
        }
    }
    if needs_wake {
        unsafe { step_view_retained(view, Event::Wake) };
    }
    consumed
}

pub(in crate::platform::ios) unsafe fn handle_floating_cursor_begin(
    view: &Retained<AnyObject>,
    sid: SessionId,
    point: (f32, f32),
) {
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let mut pending = PendingSelectionUi::default();
    let needs_wake = {
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        let Some(session) = inner.text_sessions.active_for(sid) else {
            return;
        };
        let caret_rect = session.caret_rect;
        let effs = field_touch::step_field_touch(
            &mut inner.field_touch,
            FieldTouchEvent::BeginFloatingCursor { point, caret_rect },
        );
        apply_field_touch_effects(inner, effs, &mut pending).0
    };
    if !pending.is_empty() {
        unsafe {
            flush_ui(
                &(*cell).selection_host,
                &**view,
                &(*cell).slot,
                pending,
                (*cell).slot.is_alive(),
            );
        }
    }
    if needs_wake {
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(in crate::platform::ios) unsafe fn handle_floating_cursor_update(
    view: &Retained<AnyObject>,
    sid: SessionId,
    point: (f32, f32),
) {
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let mut pending = PendingSelectionUi::default();
    let target_pos = {
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        let effs = field_touch::step_field_touch(
            &mut inner.field_touch,
            FieldTouchEvent::UpdateFloatingCursor { point },
        );
        let (_, target) = apply_field_touch_effects(inner, effs, &mut pending);
        target.and_then(|pt| {
            let session = inner.text_sessions.active_for(sid)?;
            Some(geometry::closest_position_to_point(
                &session.doc,
                &session.lines,
                pt,
                None,
            ))
        })
    };
    if !pending.is_empty() {
        unsafe {
            flush_ui(
                &(*cell).selection_host,
                &**view,
                &(*cell).slot,
                pending,
                (*cell).slot.is_alive(),
            );
        }
    }
    if let Some(pos) = target_pos {
        unsafe { mutate_text_session(view, sid, |doc| doc.set_selected_range(pos, pos)) };
    }
}

pub(in crate::platform::ios) unsafe fn handle_floating_cursor_end(
    view: &Retained<AnyObject>,
    sid: SessionId,
) {
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let mut pending = PendingSelectionUi::default();
    let needs_wake = {
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        if inner.text_sessions.active_for(sid).is_none() {
            return;
        }
        let effs = field_touch::step_field_touch(
            &mut inner.field_touch,
            FieldTouchEvent::EndFloatingCursor,
        );
        apply_field_touch_effects(inner, effs, &mut pending).0
    };
    if !pending.is_empty() {
        unsafe {
            flush_ui(
                &(*cell).selection_host,
                &**view,
                &(*cell).slot,
                pending,
                (*cell).slot.is_alive(),
            );
        }
    }
    if needs_wake {
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(in crate::platform::ios) unsafe fn handle_edit_menu_pick(
    view: &Retained<AnyObject>,
    action: EditAction,
) {
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let mut pending = PendingSelectionUi::default();
    let needs_wake = {
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        let effs = edit_menu::step_edit_menu(
            &mut inner.edit_menu,
            EditMenuEvent::ActionPicked(action),
        );
        let mut wake = apply_edit_menu_effects(inner, effs, &mut pending);
        // After Select All selects non-empty text, keep the edit menu available for Copy/Cut.
        if action == EditAction::SelectAll && inner.app.can_perform_edit_action(EditAction::Copy) {
            wake |= request_menu_for_selection(inner, &mut pending);
        }
        wake
    };
    if !pending.is_empty() {
        unsafe {
            flush_ui(
                &(*cell).selection_host,
                &**view,
                &(*cell).slot,
                pending,
                (*cell).slot.is_alive(),
            );
        }
    }
    if needs_wake {
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(in crate::platform::ios) unsafe fn handle_edit_menu_dismissed(view: &Retained<AnyObject>) {
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let mut pending = PendingSelectionUi::default();
    let needs_wake = {
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        let effs = edit_menu::step_edit_menu(&mut inner.edit_menu, EditMenuEvent::UiKitDismissed);
        apply_edit_menu_effects(inner, effs, &mut pending)
    };
    if !pending.is_empty() {
        unsafe {
            flush_ui(
                &(*cell).selection_host,
                &**view,
                &(*cell).slot,
                pending,
                (*cell).slot.is_alive(),
            );
        }
    }
    if needs_wake {
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(in crate::platform::ios) unsafe fn handle_motion_ended(
    this: *mut AnyObject,
    subtype: isize,
) -> bool {
    let Some(view) = (unsafe { retain_live_view(this) }) else {
        return false;
    };
    let cell = unsafe { cell_ptr(&*view) };
    if cell.is_null() {
        return false;
    }
    let mut pending = PendingSelectionUi::default();
    let handled = {
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return false;
        };
        let Some(inner) = guard.as_mut() else {
            return false;
        };
        let can_undo = inner.app.can_perform_edit_action(EditAction::Undo);
        let can_redo = inner.app.can_perform_edit_action(EditAction::Redo);
        let now_secs = pacing::current_media_time();
        let effs = undo::step_undo(
            &mut inner.undo_gestures,
            UndoEvent::MotionEnded {
                subtype,
                now_secs,
                can_undo,
                can_redo,
            },
        );
        let mut shook = false;
        for eff in effs {
            if let UndoEffect::PresentShakeAlert { can_undo, can_redo } = eff {
                pending.shake_present = Some((can_undo, can_redo));
                shook = true;
            }
        }
        shook
    };
    if !pending.is_empty() {
        unsafe {
            flush_ui(
                &(*cell).selection_host,
                &*view,
                &(*cell).slot,
                pending,
                (*cell).slot.is_alive(),
            );
        }
    }
    handled
}

pub(in crate::platform::ios) unsafe fn handle_shake_choice(
    view: &Retained<AnyObject>,
    choice: ShakeChoice,
) {
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let needs_wake = {
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        let effs = undo::step_undo(&mut inner.undo_gestures, UndoEvent::ShakeResolved(choice));
        let mut wake = false;
        for eff in effs {
            if let UndoEffect::Perform(action) = eff {
                wake |= inner.app.perform_edit_action(action);
            }
        }
        wake
    };
    if needs_wake {
        unsafe { step_view_retained(view, Event::Wake) };
    }
}
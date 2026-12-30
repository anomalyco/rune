//! UIKit input callbacks for selection gestures, the floating cursor, and edit actions.

use rune_objc::{AnyObject, Retained};

use crate::TouchPhase;
use crate::platform::ios::edit_actions::EditAction;
use crate::platform::ios::edit_menu::{self, EditMenuContent, EditMenuEvent};
use crate::platform::ios::field_touch::{self, FieldTouchEvent};
use crate::platform::ios::machine::Event;
use crate::platform::ios::text::session::{SessionId, select_caret_field_byte};
use crate::platform::ios::text::undo::{self, ShakeChoice, UndoEffect, UndoEvent};
use crate::platform::ios::view::{cell_ptr, mutate_text_session, retain_live_view, step_view_retained};
use crate::platform::ios::{pacing, touch};

use super::{
    PendingSelectionUi, apply_edit_menu_effects, apply_field_touch_effects, current_caret_rect,
    current_viewport, flush_ui, query_live_actions, request_menu_for_selection,
};

/// Routes one raw UIKit touch through three-finger undo and selection handle drag before falling
/// back to normal `RuneView` touch forwarding. Returns `true` when the touch was consumed.
pub(in crate::platform::ios::view) unsafe fn route_touch(
    view: &Retained<AnyObject>,
    id: u64,
    raw_phase: isize,
    x: f32,
    y: f32,
    time_secs: f64,
    allow_caret_tap: bool,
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
    let (consumed, needs_wake, caret_move) = {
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
                            content: EditMenuContent::Standard(actions),
                        },
                    );
                    wake |= apply_edit_menu_effects(inner, effs, &mut pending);
                }
                UndoEffect::PresentShakeAlert { .. } | UndoEffect::DismissShakeAlert => {}
            }
        }

        if was_claiming_3f || inner.undo_gestures.claims_touches() {
            (true, wake, None)
        } else {
            let was_claiming_handle = inner.field_touch.claims_touch(id);
            let ft_ev = match phase {
                TouchPhase::Started => FieldTouchEvent::TouchBegan {
                    id,
                    x,
                    y,
                    time_secs,
                    menu_visible: inner.edit_menu.is_visible(),
                    allow_caret_tap,
                },
                TouchPhase::Moved => FieldTouchEvent::TouchMoved { id, x, y },
                TouchPhase::Ended => FieldTouchEvent::TouchEnded {
                    id,
                    x,
                    y,
                    time_secs,
                    max_tap_secs: inner.app.touch_long_press(),
                },
                TouchPhase::Cancelled => FieldTouchEvent::TouchCancelled { id },
            };
            let ft_effs = field_touch::step_field_touch(&mut inner.field_touch, ft_ev);
            let now_claiming = inner.field_touch.claims_touch(id);
            // Cancel Rune's in-flight touch BEFORE applying `GrabHandle` / `DragHandle`, because
            // pointer cancellation releases any active runtime selection-handle drag.
            if !was_claiming_handle && now_claiming && phase == TouchPhase::Moved {
                for (tid, kind) in inner.state.touches.cancel_all_with_kind() {
                    let telemetry = crate::el::PointerTelemetry { kind, id: tid, metrics: None };
                    inner.app.touch(tid, TouchPhase::Cancelled, 0.0, 0.0, time_secs, telemetry);
                    wake = true;
                }
            }
            let (w, target) = apply_field_touch_effects(inner, ft_effs, &mut pending);
            wake |= w;
            let caret_move = target.and_then(|pt| {
                let session = inner.text_sessions.active()?;
                let sid = session.id;
                if session.needs_layout_rebind() {
                    inner.app.rebind_text_session(&inner.text_sessions, sid);
                }
                Some((sid, session.closest_field_byte_to_point(pt)?))
            });
            let claimed = was_claiming_handle || now_claiming;
            (claimed, wake, caret_move)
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
    if let Some((sid, field_byte)) = caret_move {
        unsafe {
            mutate_text_session(view, sid, |doc| select_caret_field_byte(doc, field_byte));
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
            if session.needs_layout_rebind() {
                inner.app.rebind_text_session(&inner.text_sessions, sid);
            }
            Some(session.closest_position_to_point(pt, None))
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

pub(in crate::platform::ios) unsafe fn handle_edit_menu_popup_pick(
    view: &Retained<AnyObject>,
    id: String,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    let is_select_all = id == "select-all";
    let mut pending = PendingSelectionUi::default();
    let needs_wake = {
        // SAFETY: `cell` stays alive while `view` is retained on the main thread.
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        let Some(inner) = guard.as_mut() else {
            return;
        };
        let effs = edit_menu::step_edit_menu(
            &mut inner.edit_menu,
            EditMenuEvent::PopupItemPicked(id),
        );
        let mut wake = apply_edit_menu_effects(inner, effs, &mut pending);
        if is_select_all && inner.app.can_perform_edit_action(EditAction::Copy) {
            wake |= request_menu_for_selection(inner, &mut pending);
        }
        wake
    };
    if !pending.is_empty() {
        // SAFETY: main thread, live `view`, and `cell.inner` borrow has ended.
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
        // SAFETY: `view` is strongly retained on the main thread.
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
    let (handled, needs_wake) = {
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
        let mut wake = false;
        for eff in effs {
            if let UndoEffect::PresentShakeAlert { can_undo, can_redo } = eff {
                pending.shake_present = Some((can_undo, can_redo));
                shook = true;
            }
        }
        if !shook
            && inner.state.can_draw()
            && undo::should_forward_app_shake(
                &inner.undo_gestures,
                subtype,
                now_secs,
                can_undo,
                can_redo,
            )
            && inner.app.shake()
        {
            inner.undo_gestures.note_shake(now_secs);
            shook = true;
            wake = true;
        }
        (shook, wake)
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
    if needs_wake {
        // SAFETY: `view` is a strongly retained live `RuneView` on UIKit's main thread.
        unsafe { step_view_retained(&view, Event::Wake) };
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

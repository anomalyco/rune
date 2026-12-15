//! Main-thread UIKit delegate bridge helpers for `RuneView`: pointer target, system context menu,
//! drag-and-drop, large-content viewer, and standard responder edit actions.

#![allow(unsafe_code)]

use std::path::PathBuf;

#[cfg(feature = "accessibility")]
use rune_a11y::NodeId;
#[cfg(feature = "accessibility")]
use rune_objc::{BOOL, from_objc_bool, msg_send};
use rune_objc::{AnyObject, Retained};
#[cfg(feature = "accessibility")]
use crate::runtime::KeyboardTarget;
use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutStart, DragOutcome};

use crate::platform::ios::drag_drop::DropSessionKind;
use crate::platform::ios::edit_actions::EditAction;
use crate::platform::ios::machine::{Event, Surface};

use super::{ViewCell, cell_ptr, context_menu, retain_live_view, step_view_retained};

pub(in crate::platform::ios) unsafe fn query_pointer_target(
    view: &Retained<AnyObject>,
    x: f32,
    y: f32,
) -> crate::runtime::PointerTarget {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return crate::runtime::PointerTarget::default();
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return crate::runtime::PointerTarget::default();
    }
    // Keep the immutable `ViewInner` borrow strictly scoped inside `EventPump::guard_read` so any
    // reentrant `Event::Destroy` fired from an app `pointer_map` callback is deferred until the
    // borrow drops and drained even if the callback unwinds, ensuring `Effect::Shutdown` is never
    // skipped.
    let Some(target) = cell_ref.pump.guard_read(
        || {
            let Ok(guard) = cell_ref.inner.try_borrow() else {
                return crate::runtime::PointerTarget::default();
            };
            guard
                .as_ref()
                .map_or_else(crate::runtime::PointerTarget::default, |inner| {
                    inner.app.pointer_target_at(x, y)
                })
        },
        |ev| {
            // SAFETY: `view` is strongly retained on the main thread and `cell_ref.inner` is
            // unborrowed once `read` exits (normally or via unwind).
            unsafe { step_view_retained(view, ev) };
        },
    ) else {
        return crate::runtime::PointerTarget::default();
    };
    if !cell_ref.slot.is_alive() {
        return crate::runtime::PointerTarget::default();
    }
    target
}

pub(in crate::platform::ios) unsafe fn query_system_context_menu(
    view: &Retained<AnyObject>,
    x: f32,
    y: f32,
) -> Option<crate::SystemContextMenuTarget> {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return None;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return None;
    }
    let target = cell_ref.pump.guard_read(
        || {
            let Ok(guard) = cell_ref.inner.try_borrow() else {
                return None;
            };
            guard
                .as_ref()
                .and_then(|inner| inner.app.system_context_menu_at(x, y))
        },
        |ev| {
            // SAFETY: `view` is strongly retained on the main thread and `cell_ref.inner` is
            // unborrowed once `read` exits (normally or via unwind).
            unsafe { step_view_retained(view, ev) };
        },
    )?;
    if !cell_ref.slot.is_alive() {
        return None;
    }
    if target.is_some()
        && let Ok(mut guard) = cell_ref.inner.try_borrow_mut()
        && let Some(inner) = guard.as_mut()
    {
        inner.app.cancel_pointer();
    }
    target
}

pub(in crate::platform::ios) unsafe fn dispatch_system_context_menu_action(
    view: &Retained<AnyObject>,
    generation: u64,
    command_id: u32,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return;
    }
    // SAFETY: main-thread resolution on `context_menu_host` before borrowing `cell_ref.inner`.
    let Some((path, action_id)) =
        (unsafe { context_menu::resolve_action(&cell_ref.context_menu_host, generation, command_id) })
    else {
        return;
    };
    let handled = {
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        guard
            .as_mut()
            .is_some_and(|inner| inner.app.invoke_system_context_menu_action(&path, &action_id))
    };
    if handled && cell_ref.slot.is_alive() {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

/// Resolves the live `ViewCell` reference for a strongly retained `RuneView` on the main thread.
///
/// # Safety
/// `view` must be a strongly retained live `RuneView` on UIKit's main thread.
unsafe fn live_view_cell(view: &Retained<AnyObject>) -> Option<&ViewCell> {
    // SAFETY: `view` is a strongly retained live `RuneView` on UIKit's main thread; its `_runeState`
    // ivar points to a `ViewCell` that remains valid while `view` is retained.
    let cell_ref = unsafe {
        let cell = cell_ptr(&**view);
        if cell.is_null() {
            return None;
        }
        &*cell
    };
    cell_ref.slot.is_alive().then_some(cell_ref)
}

pub(in crate::platform::ios) unsafe fn query_has_drop_targets(view: &Retained<AnyObject>) -> bool {
    // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
    let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
        return false;
    };
    let Ok(guard) = cell_ref.inner.try_borrow() else {
        return false;
    };
    guard.as_ref().is_some_and(|inner| inner.app.has_drop_targets())
}

pub(in crate::platform::ios) unsafe fn dispatch_drop_enter(
    view: &Retained<AnyObject>,
    kind: &DropSessionKind,
    at: (f32, f32),
    allowed: DragOperations,
) -> Option<DragOperation> {
    let op = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let cell_ref = unsafe { live_view_cell(view) }?;
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return None;
        };
        guard
            .as_mut()
            .and_then(|inner| inner.app.drop_hover_enter(kind, at, allowed))
    };
    // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
    unsafe { step_view_retained(view, Event::Wake) };
    op
}

pub(in crate::platform::ios) unsafe fn dispatch_drop_move(
    view: &Retained<AnyObject>,
    at: (f32, f32),
    allowed: DragOperations,
) -> Option<DragOperation> {
    let (queued, op) = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
            return None;
        };
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return None;
        };
        guard
            .as_mut()
            .map_or((false, None), |inner| inner.app.drop_hover_move(at, allowed))
    };
    if queued {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
    op
}

pub(in crate::platform::ios) unsafe fn dispatch_drop_leave(view: &Retained<AnyObject>) {
    let ran = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
            return;
        };
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        if let Some(inner) = guard.as_mut() {
            inner.app.drop_hover_leave();
            true
        } else {
            false
        }
    };
    if ran {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(in crate::platform::ios) unsafe fn deliver_ios_drop(
    view: &Retained<AnyObject>,
    paths: Vec<PathBuf>,
    text: Option<String>,
    at: (f32, f32),
    allowed: DragOperations,
    operation: Option<DragOperation>,
) {
    let delivered = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
            return;
        };
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        if let Some(inner) = guard.as_mut() {
            inner.app.deliver_drop(paths, text, at, allowed, operation);
            true
        } else {
            false
        }
    };
    if delivered {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(in crate::platform::ios) unsafe fn query_begin_drag_out(
    view: &Retained<AnyObject>,
    x: f32,
    y: f32,
) -> Option<DragOutStart> {
    // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
    let cell_ref = unsafe { live_view_cell(view) }?;
    let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
        return None;
    };
    guard.as_mut()?.app.begin_drag_out_at(x, y)
}

pub(in crate::platform::ios) unsafe fn dispatch_finish_drag_out(
    view: &Retained<AnyObject>,
    path: String,
    outcome: DragOutcome,
) {
    let delivered = {
        // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
        let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
            return;
        };
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        if let Some(inner) = guard.as_mut() {
            inner.app.finish_drag_out(path, outcome);
            true
        } else {
            false
        }
    };
    if delivered {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(in crate::platform::ios) unsafe fn query_large_content_item(
    view: &Retained<AnyObject>,
    x: f32,
    y: f32,
) -> (Option<crate::runtime::LargeContentItem>, f32) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return (None, 1.0);
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return (None, 1.0);
    }
    let Some(result) = cell_ref.pump.guard_read(
        || {
            let Ok(guard) = cell_ref.inner.try_borrow() else {
                return (None, 1.0);
            };
            guard.as_ref().map_or((None, 1.0), |inner| {
                let scale = match inner.state.surface {
                    Surface::Attached { scale, .. } => scale,
                    Surface::Detached => 1.0,
                };
                (inner.app.large_content_item_at(x, y), scale)
            })
        },
        |ev| {
            // SAFETY: `view` is strongly retained on the main thread and `cell_ref.inner` is
            // unborrowed once `read` exits (normally or via unwind).
            unsafe { step_view_retained(view, ev) };
        },
    ) else {
        return (None, 1.0);
    };
    if !cell_ref.slot.is_alive() {
        return (None, 1.0);
    }
    result
}

pub(in crate::platform::ios) unsafe fn dispatch_large_content_activate(
    view: &Retained<AnyObject>,
    node_id: rune_motion::NodeId,
    x: f32,
    y: f32,
) {
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&**view) };
    if cell.is_null() {
        return;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return;
    }
    let activated = {
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return;
        };
        guard
            .as_mut()
            .is_some_and(|inner| inner.app.activate_large_content_item(node_id, (x, y)))
    };
    if activated && cell_ref.slot.is_alive() {
        // SAFETY: `view` is strongly retained on the main thread and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
}

pub(in crate::platform::ios) unsafe fn query_can_perform(
    this: *mut AnyObject,
    action: EditAction,
) -> bool {
    // SAFETY: caller guarantees `this` is null or a live `RuneView *` on the main thread.
    let Some(view) = (unsafe { retain_live_view(this) }) else {
        return false;
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&*view) };
    if cell.is_null() {
        return false;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
        return false;
    };
    guard
        .as_mut()
        .is_some_and(|inner| inner.app.can_perform_edit_action(action))
}

pub(in crate::platform::ios) unsafe fn query_wants_system_paste_shortcut(
    view: &Retained<AnyObject>,
) -> bool {
    // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
    let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
        return false;
    };
    let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
        return false;
    };
    guard
        .as_mut()
        .is_some_and(|inner| inner.app.wants_system_paste_shortcut())
}

/// Dispatches a responder paste synchronously on the UIKit main thread (resolving any open
/// text `PopupMenu` cleanly and dismissing `UIEditMenuInteraction`), waking the view when
/// handled. Returns `true` when a paste request was queued and flushed.
pub(in crate::platform::ios) unsafe fn dispatch_responder_paste(
    view: &Retained<AnyObject>,
) -> bool {
    // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
    let Some(cell_ref) = (unsafe { live_view_cell(view) }) else {
        return false;
    };
    let mut pending = super::selection::PendingSelectionUi::default();
    let handled = {
        let Ok(mut guard) = cell_ref.inner.try_borrow_mut() else {
            return false;
        };
        guard.as_mut().is_some_and(|inner| {
            let from_open_popup = inner.edit_menu.has_pending_popup();
            if inner.edit_menu.is_visible() {
                inner.edit_menu.phase = crate::platform::ios::edit_menu::EditMenuPhase::Hidden;
                pending.menu_dismiss = true;
            }
            inner.app.perform_responder_paste(from_open_popup)
        })
    };
    if handled {
        crate::platform::ios::presses::mark_paste_dispatched();
    }
    if !pending.is_empty() {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe {
            super::selection::flush_ui(
                &cell_ref.selection_host,
                &**view,
                &cell_ref.slot,
                pending,
                cell_ref.slot.is_alive(),
            );
        }
    }
    if handled {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(view, Event::Wake) };
    }
    handled
}

pub(in crate::platform::ios) unsafe fn dispatch_edit_action(
    this: *mut AnyObject,
    action: EditAction,
) {
    // SAFETY: caller guarantees `this` is null or a live `RuneView *` on the main thread.
    let Some(view) = (unsafe { retain_live_view(this) }) else {
        return;
    };
    if action == EditAction::Paste {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        let _ = unsafe { dispatch_responder_paste(&view) };
        return;
    }
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let cell = unsafe { cell_ptr(&*view) };
    if cell.is_null() {
        return;
    }
    let handled = {
        // SAFETY: `cell` stays alive while `view` is retained on the main thread.
        let Ok(mut guard) = (unsafe { (*cell).inner.try_borrow_mut() }) else {
            return;
        };
        guard
            .as_mut()
            .is_some_and(|inner| inner.app.perform_edit_action(action))
    };
    if handled {
        // SAFETY: `view` is strongly retained and `cell.inner` borrow has ended.
        unsafe { step_view_retained(&view, Event::Wake) };
    }
}

/// Returns the live `RuneTextInput` subview iff `element_ptr` / `node_id` still identifies the
/// live, editable, focused accessibility element backing the active text session and its responder
/// currently holds UIKit first responder.
///
/// Drops all `RefCell` borrows (`inner` and `text_host`) before sending `isFirstResponder` so
/// any reentrant UIKit callback cannot trigger a borrow conflict.
#[cfg(feature = "accessibility")]
pub(in crate::platform::ios) unsafe fn active_first_responder_text_input(
    view: &AnyObject,
    node_id: NodeId,
    element_ptr: *const AnyObject,
) -> Option<Retained<AnyObject>> {
    // SAFETY: caller guarantees `view` is a live `RuneView` on UIKit's main thread.
    let cell = unsafe { cell_ptr(view) };
    if cell.is_null() {
        return None;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return None;
    }
    let active_session_id = {
        let mut guard = cell_ref.inner.try_borrow_mut().ok()?;
        let inner = guard.as_mut()?;
        if !inner.a11y.is_live_focused_editable_text(node_id, element_ptr) {
            return None;
        }
        let session = inner.text_sessions.active()?;
        let session_id = session.id;
        let target_path = match &session.target {
            KeyboardTarget::Field { path, .. } | KeyboardTarget::App { path, .. } => path.as_str(),
        };
        let (rt, _) = inner.app.runtime_core_mut()?;
        let (rune_id, sub) = crate::a11y::tree::split_id(node_id);
        if sub != 0 {
            return None;
        }
        let sv = rt.semantic_view();
        let idx = sv.index_of_id(rune_id)?;
        if !sv.allowed(idx)
            || sv.subtree_exiting(idx)
            || sv.node_disabled(idx)
            || sv.is_node_read_only(idx)
        {
            return None;
        }
        if sv.nodes()[idx].path.as_str() != target_path {
            return None;
        }
        session_id
    };
    let responder = {
        let host = cell_ref.text_host.try_borrow().ok()?;
        host.current_responder_for(active_session_id)?
    };
    // SAFETY: both `inner` and `text_host` borrows have dropped; `responder` is a strongly
    // retained live `RuneTextInput` on the main thread.
    let is_first: BOOL = unsafe { msg_send![&*responder, isFirstResponder] };
    from_objc_bool(is_first).then_some(responder)
}

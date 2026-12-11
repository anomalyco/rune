//! `UIDragInteractionDelegate` implementation for `RuneView` drag-out sessions.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::CGPoint;
use objc2_foundation::NSArray;

use rune_transfer::drag_out::DragOutcome;

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::drag_drop;
use crate::platform::ios::host::objc::rune_subclass;
use crate::platform::ios::machine::Event;
use crate::platform::ios::touch;

use super::super::{dispatch_finish_drag_out, query_begin_drag_out, step_view_retained};
use super::{SharedDragDropState, export};

const DRAG_DELEGATE_IVAR: &CStr = c"_runeDragState";

struct ActiveDragSession {
    path: String,
    allows_move: bool,
    cancelled: Arc<AtomicBool>,
}

struct DragDelegateState {
    slot: Arc<WakeSlot>,
    shared: Arc<SharedDragDropState>,
    active: RefCell<Option<ActiveDragSession>>,
}

fn drag_delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosDragDelegate", c"NSObject", |builder| {
        builder.add_ivar::<*mut c_void>(DRAG_DELEGATE_IVAR);
        if let Some(proto) = AnyProtocol::get(c"UIDragInteractionDelegate") {
            drop(builder.add_protocol(proto));
        }
        // SAFETY: method encodings and signatures match `UIDragInteractionDelegate` ABI.
        unsafe {
            builder.add_method(
                sel!(dragInteraction:itemsForBeginningSession:),
                drag_items_for_beginning
                    as extern "C" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AnyObject,
                    ) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(dragInteraction:sessionAllowsMoveOperation:),
                drag_session_allows_move
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> Bool,
            );
            builder.add_method(
                sel!(dragInteraction:session:didEndWithOperation:),
                drag_session_did_end
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, usize),
            );
            builder.add_method(
                sel!(dealloc),
                drag_dealloc as extern "C" fn(*mut AnyObject, Sel),
            );
        }
    })
}

unsafe fn drag_state_ptr(obj: &AnyObject) -> *mut DragDelegateState {
    let Some(ivar) = obj.class().instance_variable(DRAG_DELEGATE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runeDragState` was registered as `*mut c_void` on `RuneIosDragDelegate`.
    let raw: *mut c_void = unsafe { ivar.load_ptr::<*mut c_void>(obj).read() };
    raw.cast::<DragDelegateState>()
}

unsafe fn set_drag_state_ptr(obj: &AnyObject, ptr: *mut DragDelegateState) {
    if let Some(ivar) = obj.class().instance_variable(DRAG_DELEGATE_IVAR) {
        // SAFETY: `_runeDragState` was registered as `*mut c_void` on `RuneIosDragDelegate`.
        unsafe { ivar.load_ptr::<*mut c_void>(obj).write(ptr.cast::<c_void>()) };
    }
}

fn empty_drag_items_array() -> *mut AnyObject {
    Retained::autorelease_return(NSArray::<AnyObject>::from_slice(&[])).cast::<AnyObject>()
}

extern "C" fn drag_items_for_beginning(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    session: *mut AnyObject,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `dragInteraction:itemsForBeginningSession:` on the main thread
        // with live delegate and session pointers.
        unsafe { drag_items_for_beginning_inner(this, session) }
    }))
    .unwrap_or_else(|_| {
        eprintln!("rune: RuneIosDragDelegate itemsForBeginningSession: panicked");
        empty_drag_items_array()
    })
}

unsafe fn drag_items_for_beginning_inner(
    this: *mut AnyObject,
    session: *mut AnyObject,
) -> *mut AnyObject {
    if this.is_null() || session.is_null() {
        return empty_drag_items_array();
    }
    // SAFETY: UIKit invokes `UIDragInteractionDelegate` on the main thread with live objects;
    // retaining `this` keeps `DragDelegateState` alive across runtime queries.
    let (_keep_delegate, state) = unsafe {
        let Some(keep) = Retained::retain(this) else {
            return empty_drag_items_array();
        };
        let ptr = drag_state_ptr(&*this);
        if ptr.is_null() {
            return empty_drag_items_array();
        }
        (keep, &*ptr)
    };
    let Some(view) = state.slot.upgrade() else {
        return empty_drag_items_array();
    };
    let view_ptr = Retained::as_ptr(&view).cast_mut();
    // SAFETY: `session` and `view_ptr` are live UIKit objects on the main thread.
    let pt: CGPoint = unsafe { msg_send![session, locationInView: view_ptr] };
    let Some((x, y)) = touch::sanitize_point(pt.x as f32, pt.y as f32) else {
        return empty_drag_items_array();
    };
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let Some(start) = (unsafe { query_begin_drag_out(&view, x, y) }) else {
        return empty_drag_items_array();
    };
    let plan = drag_drop::plan_drag_out(&start.item);
    if !plan.has_items() {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_finish_drag_out(&view, start.path, DragOutcome::Cancelled) };
        return empty_drag_items_array();
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    // SAFETY: main-thread construction of `NSItemProvider` / `UIDragItem` instances.
    let items = unsafe { export::build_drag_items(&start, &plan, &cancelled) };
    if items.is_empty() {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_finish_drag_out(&view, start.path, DragOutcome::Cancelled) };
        return empty_drag_items_array();
    }
    let previous = {
        let Ok(mut slot_active) = state.active.try_borrow_mut() else {
            // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
            unsafe { dispatch_finish_drag_out(&view, start.path, DragOutcome::Cancelled) };
            return empty_drag_items_array();
        };
        slot_active.replace(ActiveDragSession {
            path: start.path,
            allows_move: plan.allows_move,
            cancelled: Arc::clone(&cancelled),
        })
    };
    if let Some(prev) = previous {
        prev.cancelled.store(true, Ordering::Release);
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_finish_drag_out(&view, prev.path, DragOutcome::Cancelled) };
    }
    state
        .shared
        .set_active_drag(plan.within_app, Some(cancelled));
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread; wake so
    // `El::on_drag_start` runs immediately.
    unsafe { step_view_retained(&view, Event::Wake) };
    let arr = NSArray::from_retained_slice(&items);
    Retained::autorelease_return(arr).cast::<AnyObject>()
}

extern "C" fn drag_session_allows_move(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _session: *mut AnyObject,
) -> Bool {
    catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() {
            return Bool::NO;
        }
        // SAFETY: UIKit invokes `dragInteraction:sessionAllowsMoveOperation:` on the main thread
        // with a live `RuneIosDragDelegate`.
        let allowed = unsafe {
            let ptr = drag_state_ptr(&*this);
            if ptr.is_null() {
                return Bool::NO;
            }
            (*ptr)
                .active
                .try_borrow()
                .is_ok_and(|a| a.as_ref().is_some_and(|s| s.allows_move))
        };
        Bool::new(allowed)
    }))
    .unwrap_or(Bool::NO)
}

extern "C" fn drag_session_did_end(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _session: *mut AnyObject,
    operation: usize,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() {
            return;
        }
        // SAFETY: UIKit invokes `dragInteraction:session:didEndWithOperation:` on the main thread
        // with a live `RuneIosDragDelegate`.
        unsafe {
            let Some(_keep_delegate) = Retained::retain(this) else {
                return;
            };
            let ptr = drag_state_ptr(&*this);
            if ptr.is_null() {
                return;
            }
            let state = &*ptr;
            state.shared.set_active_drag(false, None);
            let active = state
                .active
                .try_borrow_mut()
                .ok()
                .and_then(|mut a| a.take());
            let Some(active) = active else {
                return;
            };
            let outcome = drag_drop::uikit_operation_to_outcome(operation);
            if outcome == DragOutcome::Cancelled {
                active.cancelled.store(true, Ordering::Release);
            }
            if let Some(view) = state.slot.upgrade() {
                dispatch_finish_drag_out(&view, active.path, outcome);
            }
        }
    }));
    if caught.is_err() {
        eprintln!("rune: RuneIosDragDelegate session:didEndWithOperation: panicked");
    }
}

extern "C" fn drag_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let state_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` runs once on `RuneIosDragDelegate` before superclass teardown.
        unsafe {
            let ptr = drag_state_ptr(&*this);
            if !ptr.is_null() {
                set_drag_state_ptr(&*this, ptr::null_mut());
                drop(Box::from_raw(ptr));
            }
        }
    }));
    if state_caught.is_err() {
        eprintln!("rune: RuneIosDragDelegate dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            if let Some(superclass) = AnyClass::get(c"NSObject") {
                let () = msg_send![super(&*this, superclass), dealloc];
            }
        }
    }));
    if super_caught.is_err() {
        eprintln!("rune: RuneIosDragDelegate super dealloc panicked");
    }
}

/// Attaches a `UIDragInteraction` + `RuneIosDragDelegate` to `view` when available on iOS.
pub(super) unsafe fn attach_drag_interaction(
    view: &AnyObject,
    slot: Arc<WakeSlot>,
    shared: Arc<SharedDragDropState>,
) -> (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) {
    let Some(cls) = AnyClass::get(c"UIDragInteraction") else {
        return (None, None);
    };
    let del_cls = drag_delegate_class();
    // SAFETY: UIKit main-thread allocation, enabling, and attachment of `UIDragInteraction`.
    unsafe {
        let has_add: bool = msg_send![view, respondsToSelector: sel!(addInteraction:)];
        if !has_add {
            return (None, None);
        }
        let raw_del: *mut AnyObject = msg_send![del_cls, new];
        let Some(delegate) = Retained::from_raw(raw_del) else {
            return (None, None);
        };
        let state = Box::into_raw(Box::new(DragDelegateState {
            slot,
            shared,
            active: RefCell::new(None),
        }));
        set_drag_state_ptr(&*delegate, state);
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: &*delegate];
        let Some(interaction) = Retained::from_raw(raw) else {
            return (None, None);
        };
        let has_enabled: bool =
            msg_send![&*interaction, respondsToSelector: sel!(setEnabled:)];
        if has_enabled {
            let () = msg_send![&*interaction, setEnabled: true];
        }
        let () = msg_send![view, addInteraction: &*interaction];
        (Some(interaction), Some(delegate))
    }
}
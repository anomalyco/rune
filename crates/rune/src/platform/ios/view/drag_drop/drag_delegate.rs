//! `UIDragInteractionDelegate` implementation for `RuneView` drag-out sessions.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use rune_objc::foundation::NSArray;
use rune_objc::{
    AnyObject, BOOL, CGPoint, Class, NO, Retained, Sel, YES, class, ivar_ptr_mut, lookup_class,
    msg_send, msg_send_super, objc_bool, sel,
};

use rune_transfer::drag_out::DragOutcome;

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::drag_drop;
use crate::platform::ios::host::objc::{add_method, lookup_protocol, responds_to, rune_subclass};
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

fn drag_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosDragDelegate", c"NSObject", |builder| {
        if let Some(proto) = lookup_protocol(c"UIDragInteractionDelegate") {
            _ = builder.add_protocol(proto);
        }
        // SAFETY: ivar and method encodings match `UIDragInteractionDelegate` ABI.
        unsafe {
            builder.add_ivar::<*mut c_void>(DRAG_DELEGATE_IVAR, c"^v");
            add_method!(builder, sel!(dragInteraction:itemsForBeginningSession:), c"@@:@@", drag_items_for_beginning => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> *mut AnyObject);
            add_method!(builder, sel!(dragInteraction:sessionAllowsMoveOperation:), c"B@:@@", drag_session_allows_move => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(dragInteraction:session:didEndWithOperation:), c"v@:@@Q", drag_session_did_end => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, usize));
            add_method!(builder, sel!(dealloc), c"v@:", drag_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

unsafe fn drag_state_ptr(obj: &AnyObject) -> *mut DragDelegateState {
    // SAFETY: `_runeDragState` was registered as `*mut c_void` on `RuneIosDragDelegate`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DRAG_DELEGATE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<DragDelegateState>()
}

unsafe fn set_drag_state_ptr(obj: &AnyObject, value: *mut DragDelegateState) {
    // SAFETY: `_runeDragState` was registered as `*mut c_void` on `RuneIosDragDelegate`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DRAG_DELEGATE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
    }
}

fn empty_drag_items_array() -> *mut AnyObject {
    NSArray::new().autorelease().cast::<AnyObject>()
}

extern "C-unwind" fn drag_items_for_beginning(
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
        rune_core::eprintln_lossy!("rune: RuneIosDragDelegate itemsForBeginningSession: panicked");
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
        let Some(keep) = Retained::retain_raw(this) else {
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
    let view_ptr = view.as_ptr();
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
    let ptrs: Vec<*const AnyObject> = items.iter().map(|i| i.as_ptr().cast_const()).collect();
    // SAFETY: every pointer in `ptrs` is kept alive and non-null by `items`.
    let arr = unsafe { NSArray::from_ptrs(&ptrs) };
    arr.autorelease().cast::<AnyObject>()
}

extern "C-unwind" fn drag_session_allows_move(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _session: *mut AnyObject,
) -> BOOL {
    catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() {
            return NO;
        }
        // SAFETY: UIKit invokes `dragInteraction:sessionAllowsMoveOperation:` on the main thread
        // with a live `RuneIosDragDelegate`.
        let allowed = unsafe {
            let ptr = drag_state_ptr(&*this);
            if ptr.is_null() {
                return NO;
            }
            (*ptr)
                .active
                .try_borrow()
                .is_ok_and(|a| a.as_ref().is_some_and(|s| s.allows_move))
        };
        objc_bool(allowed)
    }))
    .unwrap_or(NO)
}

extern "C-unwind" fn drag_session_did_end(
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
            let Some(_keep_delegate) = Retained::retain_raw(this) else {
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
        rune_core::eprintln_lossy!("rune: RuneIosDragDelegate session:didEndWithOperation: panicked");
    }
}

extern "C-unwind" fn drag_dealloc(this: *mut AnyObject, _cmd: Sel) {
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
        rune_core::eprintln_lossy!("rune: RuneIosDragDelegate dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            let () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }));
    if super_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosDragDelegate super dealloc panicked");
    }
}

/// Attaches a `UIDragInteraction` + `RuneIosDragDelegate` to `view` when available on iOS.
pub(super) unsafe fn attach_drag_interaction(
    view: &AnyObject,
    slot: Arc<WakeSlot>,
    shared: Arc<SharedDragDropState>,
) -> (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) {
    let Some(cls) = lookup_class(c"UIDragInteraction") else {
        return (None, None);
    };
    let del_cls = drag_delegate_class();
    // SAFETY: UIKit main-thread allocation, enabling, and attachment of `UIDragInteraction`.
    unsafe {
        if !responds_to(ptr::from_ref(view), sel!(addInteraction:)) {
            return (None, None);
        }
        let raw_del: *mut AnyObject = msg_send![del_cls, new];
        let Some(delegate) = Retained::from_retained(raw_del) else {
            return (None, None);
        };
        let state = Box::into_raw(Box::new(DragDelegateState {
            slot,
            shared,
            active: RefCell::new(None),
        }));
        set_drag_state_ptr(&delegate, state);
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: delegate.as_ptr()];
        let Some(interaction) = Retained::from_retained(raw) else {
            return (None, None);
        };
        if responds_to(interaction.as_ptr(), sel!(setEnabled:)) {
            let () = msg_send![&*interaction, setEnabled: YES];
        }
        let () = msg_send![view, addInteraction: interaction.as_ptr()];
        (Some(interaction), Some(delegate))
    }
}
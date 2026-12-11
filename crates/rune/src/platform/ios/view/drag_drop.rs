//! UIKit `UIDragInteraction` and `UIDropInteraction` host for `RuneView`.
//!
//! [`DragDropHost`] lives on `ViewCell` outside `cell.inner` (matching `PointerHost`) so
//! synchronous UIKit delegate callbacks never double-borrow `ViewCell`. Delegates hold only
//! `Arc<WakeSlot>` (weak view reference) to avoid retain cycles, wrap every Objective-C callback
//! in `catch_unwind`, and detach cleanly on `Event::Destroy` / `dealloc`.

#![allow(unsafe_code)]

mod drag_delegate;
mod export;
mod load;

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::CGPoint;
use objc2_foundation::{NSArray, NSItemProvider, NSString};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::drag_drop::{
    self, DropHoverStep, DropHoverTracker, MAX_DROP_ITEMS, UI_DROP_OPERATION_CANCEL,
};
use crate::platform::ios::host::objc::rune_subclass;
use crate::platform::ios::touch;

use super::{
    dispatch_drop_enter, dispatch_drop_leave, dispatch_drop_move, query_has_drop_targets,
};

const DROP_DELEGATE_IVAR: &CStr = c"_runeDropState";

/// Shared coordination state between `RuneIosDragDelegate`, `RuneIosDropDelegate`, and
/// `DragDropHost` teardown.
#[derive(Default)]
pub(super) struct SharedDragDropState {
    pub(super) active_drag_within_app: AtomicBool,
    active_drag_cancelled: Mutex<Option<Arc<AtomicBool>>>,
    active_drop_batches: Mutex<Vec<Arc<load::DropBatch>>>,
}

impl SharedDragDropState {
    pub(super) fn set_active_drag(&self, within_app: bool, cancelled: Option<Arc<AtomicBool>>) {
        self.active_drag_within_app
            .store(within_app, Ordering::Release);
        let mut guard = self
            .active_drag_cancelled
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = cancelled;
    }

    fn register_drop_batch(&self, batch: Arc<load::DropBatch>) {
        let mut guard = self
            .active_drop_batches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|b| !b.is_finished());
        guard.push(batch);
    }

    fn cancel_all(&self) {
        self.active_drag_within_app.store(false, Ordering::Release);
        if let Some(flag) = self
            .active_drag_cancelled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            flag.store(true, Ordering::Release);
        }
        let batches = {
            let mut guard = self
                .active_drop_batches
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for batch in batches {
            batch.cancel();
        }
    }
}

// ── UIDropInteractionDelegate ────────────────────────────────────────────────────────────────

struct DropDelegateState {
    slot: Arc<WakeSlot>,
    shared: Arc<SharedDragDropState>,
    tracker: RefCell<DropHoverTracker>,
}

fn drop_delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosDropDelegate", c"NSObject", |builder| {
        builder.add_ivar::<*mut c_void>(DROP_DELEGATE_IVAR);
        if let Some(proto) = AnyProtocol::get(c"UIDropInteractionDelegate") {
            drop(builder.add_protocol(proto));
        }
        // SAFETY: method encodings and signatures match `UIDropInteractionDelegate` ABI.
        unsafe {
            builder.add_method(
                sel!(dropInteraction:canHandleSession:),
                drop_can_handle_session
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> Bool,
            );
            builder.add_method(
                sel!(dropInteraction:sessionDidUpdate:),
                drop_session_did_update
                    as extern "C" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AnyObject,
                    ) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(dropInteraction:sessionDidExit:),
                drop_session_did_exit
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            builder.add_method(
                sel!(dropInteraction:performDrop:),
                drop_perform_drop
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            builder.add_method(
                sel!(dropInteraction:sessionDidEnd:),
                drop_session_did_end
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
            );
            builder.add_method(
                sel!(dealloc),
                drop_dealloc as extern "C" fn(*mut AnyObject, Sel),
            );
        }
    })
}

unsafe fn drop_state_ptr(obj: &AnyObject) -> *mut DropDelegateState {
    let Some(ivar) = obj.class().instance_variable(DROP_DELEGATE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runeDropState` was registered as `*mut c_void` on `RuneIosDropDelegate`.
    let raw: *mut c_void = unsafe { ivar.load_ptr::<*mut c_void>(obj).read() };
    raw.cast::<DropDelegateState>()
}

unsafe fn set_drop_state_ptr(obj: &AnyObject, ptr: *mut DropDelegateState) {
    if let Some(ivar) = obj.class().instance_variable(DROP_DELEGATE_IVAR) {
        // SAFETY: `_runeDropState` was registered as `*mut c_void` on `RuneIosDropDelegate`.
        unsafe { ivar.load_ptr::<*mut c_void>(obj).write(ptr.cast::<c_void>()) };
    }
}

fn make_drop_proposal(operation: usize) -> *mut AnyObject {
    let Some(cls) = AnyClass::get(c"UIDropProposal") else {
        return ptr::null_mut();
    };
    // SAFETY: `UIDropProposal.alloc.initWithDropOperation:` returns a +1 owned instance on the
    // UIKit main thread.
    let proposal: Option<Retained<AnyObject>> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithDropOperation: operation];
        Retained::from_raw(raw)
    };
    proposal.map_or(ptr::null_mut(), Retained::autorelease_return)
}

unsafe fn collect_session_utis(session: &AnyObject) -> Vec<String> {
    // SAFETY: `session` is a live `UIDropSession` on the UIKit main thread.
    let items: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![session, items] };
    let Some(items) = items else {
        return Vec::new();
    };
    let count = items.count().min(MAX_DROP_ITEMS);
    let mut out = Vec::new();
    for idx in 0..count {
        let drag_item = items.objectAtIndex(idx);
        // SAFETY: `UIDragItem.itemProvider` returns its `NSItemProvider *`.
        let provider: Option<Retained<NSItemProvider>> =
            unsafe { msg_send![&*drag_item, itemProvider] };
        let Some(provider) = provider else {
            continue;
        };
        for uti in provider.registeredTypeIdentifiers().iter() {
            out.push(uti.to_string());
        }
    }
    out
}

unsafe fn inspect_session_kind(session: &AnyObject) -> drag_drop::DropSessionKind {
    // SAFETY: `UIDragDropSession.items` returns `NSArray<UIDragItem *>`.
    let items: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![session, items] };
    let Some(items) = items else {
        return drag_drop::DropSessionKind::Unsupported;
    };
    let count = items.count().min(MAX_DROP_ITEMS);
    if count == 0 {
        return drag_drop::DropSessionKind::Unsupported;
    }
    let mut owned: Vec<(Vec<String>, Option<String>)> = Vec::with_capacity(count);
    for idx in 0..count {
        let drag_item = items.objectAtIndex(idx);
        // SAFETY: `UIDragItem.itemProvider` returns `NSItemProvider *`.
        let provider: Option<Retained<NSItemProvider>> =
            unsafe { msg_send![&*drag_item, itemProvider] };
        let Some(provider) = provider else {
            continue;
        };
        let utis: Vec<String> = provider
            .registeredTypeIdentifiers()
            .iter()
            .map(|s| s.to_string())
            .collect();
        let suggested = provider.suggestedName().map(|s| s.to_string());
        owned.push((utis, suggested));
    }
    let borrowed: Vec<(Vec<&str>, Option<&str>)> = owned
        .iter()
        .map(|(utis, name)| (utis.iter().map(String::as_str).collect(), name.as_deref()))
        .collect();
    let slices: Vec<(&[&str], Option<&str>)> = borrowed
        .iter()
        .map(|(utis, name)| (utis.as_slice(), *name))
        .collect();
    drag_drop::plan_drop_session(&slices)
}

extern "C" fn drop_can_handle_session(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    session: *mut AnyObject,
) -> Bool {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `dropInteraction:canHandleSession:` on the main thread with live
        // delegate and session pointers.
        unsafe { drop_can_handle_session_inner(this, session) }
    }))
    .unwrap_or_else(|_| {
        eprintln!("rune: RuneIosDropDelegate canHandleSession: panicked");
        Bool::NO
    })
}

unsafe fn drop_can_handle_session_inner(this: *mut AnyObject, session: *mut AnyObject) -> Bool {
    if this.is_null() || session.is_null() {
        return Bool::NO;
    }
    // SAFETY: UIKit invokes `UIDropInteractionDelegate` on the main thread with live objects;
    // retaining `this` keeps its `DropDelegateState` alive across any reentrant runtime calls.
    let (_keep_delegate, state) = unsafe {
        let Some(keep) = Retained::retain(this) else {
            return Bool::NO;
        };
        let ptr = drop_state_ptr(&*this);
        if ptr.is_null() {
            return Bool::NO;
        }
        (keep, &*ptr)
    };
    let Some(view) = state.slot.upgrade() else {
        return Bool::NO;
    };
    // SAFETY: `session` is a live `UIDropSession` on the main thread.
    let local_session: *mut AnyObject = unsafe { msg_send![session, localDragSession] };
    let is_local = !local_session.is_null();
    let local_within_app = state.shared.active_drag_within_app.load(Ordering::Acquire);
    if is_local && !local_within_app {
        return Bool::NO;
    }
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let has_targets = unsafe { query_has_drop_targets(&view) };
    if !has_targets {
        return Bool::NO;
    }
    let ns_utis: Vec<Retained<NSString>> = drag_drop::CAN_HANDLE_UTIS
        .iter()
        .map(|u| NSString::from_str(u))
        .collect();
    let arr = NSArray::from_retained_slice(&ns_utis);
    // SAFETY: `session` is a live `UIDropSession` and `arr` is a valid `NSArray<NSString *>`.
    let conforms: bool =
        unsafe { msg_send![session, hasItemsConformingToTypeIdentifiers: &*arr] };
    if conforms {
        return Bool::new(drag_drop::can_handle_session_utis(
            &[drag_drop::UTI_UTF8_PLAIN_TEXT],
            has_targets,
            is_local,
            local_within_app,
        ));
    }
    // SAFETY: `session` is a live `UIDropSession` on the main thread.
    let registered = unsafe { collect_session_utis(&*session) };
    let uti_refs: Vec<&str> = registered.iter().map(String::as_str).collect();
    Bool::new(drag_drop::can_handle_session_utis(
        &uti_refs,
        has_targets,
        is_local,
        local_within_app,
    ))
}

extern "C" fn drop_session_did_update(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    session: *mut AnyObject,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `dropInteraction:sessionDidUpdate:` on the main thread with live
        // delegate and session pointers.
        unsafe { drop_session_did_update_inner(this, session) }
    }))
    .unwrap_or_else(|_| {
        eprintln!("rune: RuneIosDropDelegate sessionDidUpdate: panicked");
        make_drop_proposal(UI_DROP_OPERATION_CANCEL)
    })
}

unsafe fn drop_session_did_update_inner(
    this: *mut AnyObject,
    session: *mut AnyObject,
) -> *mut AnyObject {
    if this.is_null() || session.is_null() {
        return make_drop_proposal(UI_DROP_OPERATION_CANCEL);
    }
    // SAFETY: UIKit invokes `UIDropInteractionDelegate` on the main thread with live objects;
    // retaining `this` keeps its `DropDelegateState` alive across runtime dispatch.
    let (_keep_delegate, state) = unsafe {
        let Some(keep) = Retained::retain(this) else {
            return make_drop_proposal(UI_DROP_OPERATION_CANCEL);
        };
        let ptr = drop_state_ptr(&*this);
        if ptr.is_null() {
            return make_drop_proposal(UI_DROP_OPERATION_CANCEL);
        }
        (keep, &*ptr)
    };
    let Some(view) = state.slot.upgrade() else {
        return make_drop_proposal(UI_DROP_OPERATION_CANCEL);
    };
    let view_ptr = Retained::as_ptr(&view).cast_mut();
    // SAFETY: `session` and `view_ptr` are live UIKit objects on the main thread.
    let (pt, allows_move, kind) = unsafe {
        let pt: CGPoint = msg_send![session, locationInView: view_ptr];
        let allows_move: bool = msg_send![session, allowsMoveOperation];
        let kind = inspect_session_kind(&*session);
        (pt, allows_move, kind)
    };
    let Some(at) = touch::sanitize_point(pt.x as f32, pt.y as f32) else {
        return make_drop_proposal(UI_DROP_OPERATION_CANCEL);
    };
    let step = {
        let Ok(mut tracker) = state.tracker.try_borrow_mut() else {
            return make_drop_proposal(UI_DROP_OPERATION_CANCEL);
        };
        tracker.update(kind, at, allows_move)
    };
    let op = match step {
        None => None,
        Some(DropHoverStep::Enter { kind, at, allowed }) => {
            // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
            unsafe { dispatch_drop_enter(&view, &kind, at, allowed) }
        }
        Some(DropHoverStep::Move { at, allowed }) => {
            // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
            unsafe { dispatch_drop_move(&view, at, allowed) }
        }
    };
    if let Ok(mut tracker) = state.tracker.try_borrow_mut() {
        tracker.record_operation(op);
    }
    make_drop_proposal(drag_drop::drop_operation_to_uikit(op))
}

extern "C" fn drop_session_did_exit(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _session: *mut AnyObject,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `dropInteraction:sessionDidExit:` on the main thread.
        unsafe { drop_session_clear_hover(this, false) };
    }));
    if caught.is_err() {
        eprintln!("rune: RuneIosDropDelegate sessionDidExit: panicked");
    }
}

extern "C" fn drop_session_did_end(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _session: *mut AnyObject,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `dropInteraction:sessionDidEnd:` on the main thread.
        unsafe { drop_session_clear_hover(this, true) };
    }));
    if caught.is_err() {
        eprintln!("rune: RuneIosDropDelegate sessionDidEnd: panicked");
    }
}

unsafe fn drop_session_clear_hover(this: *mut AnyObject, end: bool) {
    if this.is_null() {
        return;
    }
    // SAFETY: UIKit invokes `UIDropInteractionDelegate` on the main thread with a live delegate.
    let (_keep_delegate, state) = unsafe {
        let Some(keep) = Retained::retain(this) else {
            return;
        };
        let ptr = drop_state_ptr(&*this);
        if ptr.is_null() {
            return;
        }
        (keep, &*ptr)
    };
    let should_leave = {
        let Ok(mut tracker) = state.tracker.try_borrow_mut() else {
            return;
        };
        if end { tracker.end() } else { tracker.exit() }
    };
    if should_leave && let Some(view) = state.slot.upgrade() {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_drop_leave(&view) };
    }
}

extern "C" fn drop_perform_drop(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    session: *mut AnyObject,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `dropInteraction:performDrop:` on the main thread with live
        // delegate and session pointers.
        unsafe { drop_perform_drop_inner(this, session) };
    }));
    if caught.is_err() {
        eprintln!("rune: RuneIosDropDelegate performDrop: panicked");
    }
}

unsafe fn drop_perform_drop_inner(this: *mut AnyObject, session: *mut AnyObject) {
    if this.is_null() || session.is_null() {
        return;
    }
    // SAFETY: UIKit invokes `performDrop:` on the main thread with live objects.
    let (_keep_delegate, state) = unsafe {
        let Some(keep) = Retained::retain(this) else {
            return;
        };
        let ptr = drop_state_ptr(&*this);
        if ptr.is_null() {
            return;
        }
        (keep, &*ptr)
    };
    let Some(view) = state.slot.upgrade() else {
        return;
    };
    let view_ptr = Retained::as_ptr(&view).cast_mut();
    // SAFETY: `session` and `view_ptr` are live UIKit objects on the main thread.
    let (pt, allows_move) = unsafe {
        let pt: CGPoint = msg_send![session, locationInView: view_ptr];
        let allows_move: bool = msg_send![session, allowsMoveOperation];
        (pt, allows_move)
    };
    let Some(at) = touch::sanitize_point(pt.x as f32, pt.y as f32) else {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_drop_leave(&view) };
        return;
    };
    let commit = {
        let Ok(mut tracker) = state.tracker.try_borrow_mut() else {
            return;
        };
        tracker.begin_drop(at, allows_move)
    };
    // SAFETY: `session` is a live `UIDropSession` on the UIKit main thread.
    if let Some(batch) =
        unsafe { load::start_drop_batch(&*session, Arc::clone(&state.slot), commit) }
    {
        state.shared.register_drop_batch(batch);
    } else {
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe { dispatch_drop_leave(&view) };
    }
}

extern "C" fn drop_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let state_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` runs once on `RuneIosDropDelegate` before superclass teardown.
        unsafe {
            let ptr = drop_state_ptr(&*this);
            if !ptr.is_null() {
                set_drop_state_ptr(&*this, ptr::null_mut());
                drop(Box::from_raw(ptr));
            }
        }
    }));
    if state_caught.is_err() {
        eprintln!("rune: RuneIosDropDelegate dealloc state drop panicked");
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
        eprintln!("rune: RuneIosDropDelegate super dealloc panicked");
    }
}

// ── Host lifecycle ───────────────────────────────────────────────────────────────────────────

/// Owns `RuneView`'s `UIDragInteraction` and `UIDropInteraction` outside `cell.inner`.
#[derive(Default)]
pub(super) struct DragDropHost {
    drag_interaction: Option<Retained<AnyObject>>,
    drag_delegate: Option<Retained<AnyObject>>,
    drop_interaction: Option<Retained<AnyObject>>,
    drop_delegate: Option<Retained<AnyObject>>,
    shared: Arc<SharedDragDropState>,
}

impl DragDropHost {
    /// Attaches `UIDragInteraction` and `UIDropInteraction` to `view` when supported by UIKit.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread with a live `RuneView`.
    pub(super) unsafe fn attach(view: &AnyObject, slot: Arc<WakeSlot>) -> Self {
        let shared = Arc::new(SharedDragDropState::default());
        // SAFETY: caller guarantees `view` is a live `RuneView` on UIKit's main thread.
        let (drop_interaction, drop_delegate, drag_interaction, drag_delegate) = unsafe {
            let (di, dd) = attach_drop_interaction(view, Arc::clone(&slot), Arc::clone(&shared));
            let (gi, gd) = drag_delegate::attach_drag_interaction(view, slot, Arc::clone(&shared));
            (di, dd, gi, gd)
        };
        Self {
            drag_interaction,
            drag_delegate,
            drop_interaction,
            drop_delegate,
            shared,
        }
    }
}

unsafe fn attach_drop_interaction(
    view: &AnyObject,
    slot: Arc<WakeSlot>,
    shared: Arc<SharedDragDropState>,
) -> (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) {
    let Some(cls) = AnyClass::get(c"UIDropInteraction") else {
        return (None, None);
    };
    let del_cls = drop_delegate_class();
    // SAFETY: UIKit main-thread allocation and attachment of `UIDropInteraction` + delegate.
    unsafe {
        let has_add: bool = msg_send![view, respondsToSelector: sel!(addInteraction:)];
        if !has_add {
            return (None, None);
        }
        let raw_del: *mut AnyObject = msg_send![del_cls, new];
        let Some(delegate) = Retained::from_raw(raw_del) else {
            return (None, None);
        };
        let state = Box::into_raw(Box::new(DropDelegateState {
            slot,
            shared,
            tracker: RefCell::new(DropHoverTracker::default()),
        }));
        set_drop_state_ptr(&*delegate, state);
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: &*delegate];
        let Some(interaction) = Retained::from_raw(raw) else {
            return (None, None);
        };
        let () = msg_send![view, addInteraction: &*interaction];
        (Some(interaction), Some(delegate))
    }
}

/// Cancels any active async drops/drags and detaches `UIDragInteraction` + `UIDropInteraction`
/// from `view` AFTER `cell.inner` has been released.
///
/// # Safety
/// Must be called on UIKit's main thread with a live `RuneView` and unborrowed `cell.inner`.
pub(super) unsafe fn teardown(host_cell: &RefCell<DragDropHost>, view: &AnyObject) {
    let detached = {
        let Ok(mut host) = host_cell.try_borrow_mut() else {
            return;
        };
        host.shared.cancel_all();
        (
            host.drag_interaction.take(),
            host.drag_delegate.take(),
            host.drop_interaction.take(),
            host.drop_delegate.take(),
        )
    };
    let (drag_interaction, drag_delegate, drop_interaction, drop_delegate) = detached;
    // SAFETY: `view` is a live `RuneView` on UIKit's main thread; removing previously added
    // interactions before dropping their delegates leaves no dangling delegate references.
    unsafe {
        let has_remove: bool = msg_send![view, respondsToSelector: sel!(removeInteraction:)];
        if let Some(interaction) = drag_interaction
            && has_remove
        {
            let () = msg_send![view, removeInteraction: &*interaction];
        }
        drop(drag_delegate);
        if let Some(interaction) = drop_interaction
            && has_remove
        {
            let () = msg_send![view, removeInteraction: &*interaction];
        }
        drop(drop_delegate);
    }
}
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

use rune_objc::foundation::{NSArray, NSItemProvider, NSString};
use rune_objc::{
    AnyObject, BOOL, CGPoint, Class, NO, Retained, Sel, class, from_objc_bool, ivar_ptr_mut,
    lookup_class, msg_send, msg_send_super, objc_bool, sel,
};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::drag_drop::{
    self, DropHoverStep, DropHoverTracker, MAX_DROP_ITEMS, UI_DROP_OPERATION_CANCEL,
};
use crate::platform::ios::host::objc::{
    add_method, lookup_protocol, read_nsstring_if_kind, responds_to, rune_subclass,
};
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

fn drop_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosDropDelegate", c"NSObject", |builder| {
        if let Some(proto) = lookup_protocol(c"UIDropInteractionDelegate") {
            _ = builder.add_protocol(proto);
        }
        // SAFETY: ivar and method encodings match `UIDropInteractionDelegate` ABI.
        unsafe {
            builder.add_ivar::<*mut c_void>(DROP_DELEGATE_IVAR, c"^v");
            add_method!(builder, sel!(dropInteraction:canHandleSession:), c"B@:@@", drop_can_handle_session => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(dropInteraction:sessionDidUpdate:), c"@@:@@", drop_session_did_update => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> *mut AnyObject);
            add_method!(builder, sel!(dropInteraction:sessionDidExit:), c"v@:@@", drop_session_did_exit => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
            add_method!(builder, sel!(dropInteraction:performDrop:), c"v@:@@", drop_perform_drop => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
            add_method!(builder, sel!(dropInteraction:sessionDidEnd:), c"v@:@@", drop_session_did_end => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
            add_method!(builder, sel!(dealloc), c"v@:", drop_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

unsafe fn drop_state_ptr(obj: &AnyObject) -> *mut DropDelegateState {
    // SAFETY: `_runeDropState` was registered as `*mut c_void` on `RuneIosDropDelegate`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DROP_DELEGATE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<DropDelegateState>()
}

unsafe fn set_drop_state_ptr(obj: &AnyObject, value: *mut DropDelegateState) {
    // SAFETY: `_runeDropState` was registered as `*mut c_void` on `RuneIosDropDelegate`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DROP_DELEGATE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
    }
}

fn make_drop_proposal(operation: usize) -> *mut AnyObject {
    let Some(cls) = lookup_class(c"UIDropProposal") else {
        return ptr::null_mut();
    };
    // SAFETY: `UIDropProposal.alloc.initWithDropOperation:` returns a +1 owned instance on the
    // UIKit main thread.
    let proposal: Option<Retained<AnyObject>> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithDropOperation: operation];
        Retained::from_retained(raw)
    };
    proposal.map_or(ptr::null_mut(), Retained::autorelease)
}

/// Classifies one `NSItemProvider` using both its registered type identifiers and UIKit's UTI
/// conformance (`hasItemConformingToTypeIdentifier:`).
///
/// Shared by `canHandleSession:`, `sessionDidUpdate:`, and `performDrop:` so accepted subtype
/// UTIs hover and drop consistently.
fn classify_item_provider(provider: &NSItemProvider) -> Option<drag_drop::DropItemPlan> {
    let registered_arr = provider.registered_type_identifiers();
    let mut registered = Vec::with_capacity(registered_arr.count());
    for idx in 0..registered_arr.count() {
        // SAFETY: `registeredTypeIdentifiers` holds `NSString *` entries.
        if let Some(s) = registered_arr
            .object_at_index(idx)
            .and_then(|o| unsafe { read_nsstring_if_kind(&o) })
        {
            registered.push(s);
        }
    }
    let uti_refs: Vec<&str> = registered.iter().map(String::as_str).collect();
    let suggested = provider.suggested_name().map(|s| s.to_string_utf8());
    drag_drop::classify_provider_with_conformance(&uti_refs, suggested.as_deref(), |uti| {
        let ns = NSString::from_str(uti);
        provider.has_item_conforming_to_type_identifier(&ns)
    })
}

unsafe fn session_has_supported_item(session: &AnyObject) -> bool {
    // SAFETY: `session` is a live `UIDropSession` on the UIKit main thread.
    let items_raw: *mut NSArray = unsafe { msg_send![session, items] };
    // SAFETY: retains the returned `NSArray *` if non-null.
    let Some(items) = (unsafe { Retained::retain_raw(items_raw) }) else {
        return false;
    };
    let count = items.count().min(MAX_DROP_ITEMS);
    for idx in 0..count {
        let Some(drag_item) = items.object_at_index(idx) else {
            continue;
        };
        // SAFETY: `UIDragItem.itemProvider` returns its autoreleased `NSItemProvider *`.
        let provider_raw: *mut NSItemProvider =
            unsafe { msg_send![drag_item.as_ptr(), itemProvider] };
        // SAFETY: retains the returned `NSItemProvider *` if non-null.
        if let Some(provider) = unsafe { Retained::retain_raw(provider_raw) }
            && classify_item_provider(&provider).is_some()
        {
            return true;
        }
    }
    false
}

unsafe fn inspect_session_kind(session: &AnyObject) -> drag_drop::DropSessionKind {
    // SAFETY: `UIDragDropSession.items` returns `NSArray<UIDragItem *>`.
    let items_raw: *mut NSArray = unsafe { msg_send![session, items] };
    // SAFETY: retains the returned `NSArray *` if non-null.
    let Some(items) = (unsafe { Retained::retain_raw(items_raw) }) else {
        return drag_drop::DropSessionKind::Unsupported;
    };
    let count = items.count().min(MAX_DROP_ITEMS);
    if count == 0 {
        return drag_drop::DropSessionKind::Unsupported;
    }
    let mut plans = Vec::with_capacity(count);
    for idx in 0..count {
        let Some(drag_item) = items.object_at_index(idx) else {
            continue;
        };
        // SAFETY: `UIDragItem.itemProvider` returns an autoreleased `NSItemProvider *`.
        let provider_raw: *mut NSItemProvider =
            unsafe { msg_send![drag_item.as_ptr(), itemProvider] };
        // SAFETY: retains the returned `NSItemProvider *` if non-null.
        let Some(provider) = (unsafe { Retained::retain_raw(provider_raw) }) else {
            continue;
        };
        if let Some(plan) = classify_item_provider(&provider) {
            plans.push(plan);
        }
    }
    drag_drop::plan_drop_session_from_plans(plans)
}

extern "C-unwind" fn drop_can_handle_session(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    session: *mut AnyObject,
) -> BOOL {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `dropInteraction:canHandleSession:` on the main thread with live
        // delegate and session pointers.
        unsafe { drop_can_handle_session_inner(this, session) }
    }))
    .unwrap_or_else(|_| {
        rune_core::eprintln_lossy!("rune: RuneIosDropDelegate canHandleSession: panicked");
        NO
    })
}

unsafe fn drop_can_handle_session_inner(this: *mut AnyObject, session: *mut AnyObject) -> BOOL {
    if this.is_null() || session.is_null() {
        return NO;
    }
    // SAFETY: UIKit invokes `UIDropInteractionDelegate` on the main thread with live objects;
    // retaining `this` keeps its `DropDelegateState` alive across any reentrant runtime calls.
    let (_keep_delegate, state) = unsafe {
        let Some(keep) = Retained::retain_raw(this) else {
            return NO;
        };
        let ptr = drop_state_ptr(&*this);
        if ptr.is_null() {
            return NO;
        }
        (keep, &*ptr)
    };
    let Some(view) = state.slot.upgrade() else {
        return NO;
    };
    // SAFETY: `session` is a live `UIDropSession` on the main thread.
    let local_session: *mut AnyObject = unsafe { msg_send![session, localDragSession] };
    let is_local = !local_session.is_null();
    let local_within_app = state.shared.active_drag_within_app.load(Ordering::Acquire);
    if is_local && !local_within_app {
        return NO;
    }
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let has_targets = unsafe { query_has_drop_targets(&view) };
    if !has_targets {
        return NO;
    }
    // SAFETY: `session` is a live `UIDropSession` on the main thread.
    let has_supported = unsafe { session_has_supported_item(&*session) };
    objc_bool(drag_drop::can_handle_session(
        has_supported,
        has_targets,
        is_local,
        local_within_app,
    ))
}

extern "C-unwind" fn drop_session_did_update(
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
        rune_core::eprintln_lossy!("rune: RuneIosDropDelegate sessionDidUpdate: panicked");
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
        let Some(keep) = Retained::retain_raw(this) else {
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
    let view_ptr = view.as_ptr();
    // SAFETY: `session` and `view_ptr` are live UIKit objects on the main thread.
    let (pt, allows_move, kind) = unsafe {
        let pt: CGPoint = msg_send![session, locationInView: view_ptr];
        let allows_move: BOOL = msg_send![session, allowsMoveOperation];
        let allows_move = from_objc_bool(allows_move);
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

extern "C-unwind" fn drop_session_did_exit(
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
        rune_core::eprintln_lossy!("rune: RuneIosDropDelegate sessionDidExit: panicked");
    }
}

extern "C-unwind" fn drop_session_did_end(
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
        rune_core::eprintln_lossy!("rune: RuneIosDropDelegate sessionDidEnd: panicked");
    }
}

unsafe fn drop_session_clear_hover(this: *mut AnyObject, end: bool) {
    if this.is_null() {
        return;
    }
    // SAFETY: UIKit invokes `UIDropInteractionDelegate` on the main thread with a live delegate.
    let (_keep_delegate, state) = unsafe {
        let Some(keep) = Retained::retain_raw(this) else {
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

extern "C-unwind" fn drop_perform_drop(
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
        rune_core::eprintln_lossy!("rune: RuneIosDropDelegate performDrop: panicked");
    }
}

unsafe fn drop_perform_drop_inner(this: *mut AnyObject, session: *mut AnyObject) {
    if this.is_null() || session.is_null() {
        return;
    }
    // SAFETY: UIKit invokes `performDrop:` on the main thread with live objects.
    let (_keep_delegate, state) = unsafe {
        let Some(keep) = Retained::retain_raw(this) else {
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
    let view_ptr = view.as_ptr();
    // SAFETY: `session` and `view_ptr` are live UIKit objects on the main thread.
    let (pt, allows_move) = unsafe {
        let pt: CGPoint = msg_send![session, locationInView: view_ptr];
        let allows_move: BOOL = msg_send![session, allowsMoveOperation];
        let allows_move = from_objc_bool(allows_move);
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

extern "C-unwind" fn drop_dealloc(this: *mut AnyObject, _cmd: Sel) {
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
        rune_core::eprintln_lossy!("rune: RuneIosDropDelegate dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            let () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }));
    if super_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosDropDelegate super dealloc panicked");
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
    let Some(cls) = lookup_class(c"UIDropInteraction") else {
        return (None, None);
    };
    let del_cls = drop_delegate_class();
    // SAFETY: UIKit main-thread allocation and attachment of `UIDropInteraction` + delegate.
    unsafe {
        if !responds_to(ptr::from_ref(view), sel!(addInteraction:)) {
            return (None, None);
        }
        let raw_del: *mut AnyObject = msg_send![del_cls, new];
        let Some(delegate) = Retained::from_retained(raw_del) else {
            return (None, None);
        };
        let state = Box::into_raw(Box::new(DropDelegateState {
            slot,
            shared,
            tracker: RefCell::new(DropHoverTracker::default()),
        }));
        set_drop_state_ptr(&delegate, state);
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: delegate.as_ptr()];
        let Some(interaction) = Retained::from_retained(raw) else {
            return (None, None);
        };
        let () = msg_send![view, addInteraction: interaction.as_ptr()];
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
        let has_remove = responds_to(ptr::from_ref(view), sel!(removeInteraction:));
        if let Some(interaction) = drag_interaction
            && has_remove
        {
            let () = msg_send![view, removeInteraction: interaction.as_ptr()];
        }
        drop(drag_delegate);
        if let Some(interaction) = drop_interaction
            && has_remove
        {
            let () = msg_send![view, removeInteraction: interaction.as_ptr()];
        }
        drop(drop_delegate);
    }
}
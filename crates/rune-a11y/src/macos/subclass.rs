//! Dynamic `NSView` subclassing adapter (`RuneA11ySubclassOf*`) with main-thread guarding,
//! native child `NSView` (`WKWebView`) forwarding, and `InternalNotificationGuard`.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CString, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rune_core::time::{Instant, now};

use objc2::ffi::{
    OBJC_ASSOCIATION_RETAIN_NONATOMIC, objc_getAssociatedObject, objc_setAssociatedObject,
    object_setClass,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{AnyThread, ClassType, DefinedClass, MainThreadMarker, define_class, msg_send, sel};
use objc2_app_kit::{NSView, NSWindow};
use objc2_foundation::{NSArray, NSObject, NSPoint};

use crate::{A11yTree, ActionHandler, ActivationHandler, BridgeChangeHandler, SharedA11yTree, TreeUpdate};

use super::adapter::Adapter;
use super::event::QueuedEvents;

static SUBCLASSES: Mutex<Vec<(&'static AnyClass, &'static AnyClass)>> = Mutex::new(Vec::new());
static AX_QUERY_EPOCH: OnceLock<Instant> = OnceLock::new();
static ASSOCIATED_OBJECT_KEY: u8 = 0;

fn associated_object_key() -> *const c_void {
    std::ptr::from_ref(&ASSOCIATED_OBJECT_KEY).cast()
}

struct AssociatedObjectState {
    adapter: Adapter,
    activation_handler: Box<dyn ActivationHandler>,
}

struct AssociatedObjectIvars {
    state: RefCell<AssociatedObjectState>,
    prev_class: &'static AnyClass,
    last_ax_query_ms: Arc<AtomicU64>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneA11ySubclassAssociatedObject"]
    #[ivars = AssociatedObjectIvars]
    struct AssociatedObject;
);

impl AssociatedObject {
    fn new(
        adapter: Adapter,
        activation_handler: impl 'static + ActivationHandler,
        prev_class: &'static AnyClass,
    ) -> Retained<Self> {
        let last_ax_query_ms = Arc::clone(adapter.last_ax_query_ms());
        let state = RefCell::new(AssociatedObjectState {
            adapter,
            activation_handler: Box::new(activation_handler),
        });
        let this = Self::alloc().set_ivars(AssociatedObjectIvars {
            state,
            prev_class,
            last_ax_query_ms,
        });
        // SAFETY: `this` is a freshly allocated `NSObject` subclass initialized with `init`.
        unsafe { msg_send![super(this), init] }
    }
}

/// Retains the view's associated adapter object so synchronous AppKit callbacks (such as
/// `[super accessibilityHitTest:]`, `[super accessibilityChildren]`, or `firstResponder`)
/// that tear down `SubclassingAdapter` cannot invalidate the reference mid-call.
fn associated_object_on_main_thread(view: &NSView) -> Option<Retained<AssociatedObject>> {
    MainThreadMarker::new()?;
    // SAFETY: on the main thread, `view` is a valid Objective-C object and
    // `associated_object_key()` only stores `AssociatedObject` instances retained via
    // `OBJC_ASSOCIATION_RETAIN_NONATOMIC`. Retaining immediately extends lifetime past any
    // re-entrant `objc_setAssociatedObject(..., null)` in `SubclassingAdapter::drop`.
    unsafe {
        let ptr = objc_getAssociatedObject(std::ptr::from_ref(view).cast(), associated_object_key())
            as *mut AssociatedObject;
        Retained::retain(ptr)
    }
}

fn runtime_class(view: &NSView) -> &'static AnyClass {
    let object: &AnyObject = view;
    object.class()
}

fn installed_subclass(view: &NSView) -> Option<(&'static AnyClass, &'static AnyClass)> {
    let subclasses = SUBCLASSES.lock().unwrap();
    let mut class: Option<&AnyClass> = Some(runtime_class(view));
    while let Some(current) = class {
        if let Some(entry) = subclasses.iter().find(|entry| std::ptr::eq(entry.1, current)) {
            return Some(*entry);
        }
        class = current.superclass();
    }
    None
}

fn prev_class(view: &NSView) -> &'static AnyClass {
    installed_subclass(view)
        .map(|entry| entry.0)
        .unwrap_or_else(|| runtime_class(view))
}

unsafe extern "C" fn superclass(this: &NSView, _cmd: Sel) -> Option<&AnyClass> {
    // Resolve directly from the Objective-C class hierarchy without touching the non-atomic
    // associated object so off-main-thread or post-teardown `[view superclass]` calls stay safe.
    if let Some((prev, _)) = installed_subclass(this) {
        return prev.superclass();
    }
    runtime_class(this).superclass()
}

/// Rejects `self` and its ancestors (such as the enclosing `NSWindow`) so unhit points fall
/// through to Rune's tree while real hits on embedded native subviews (e.g. `WKWebView`) win.
unsafe fn is_self_or_ancestor(view: &NSView, candidate: *const AnyObject) -> bool {
    if std::ptr::eq(candidate, std::ptr::from_ref(view).cast::<AnyObject>()) {
        return true;
    }
    if let Some(window) = view.window()
        && std::ptr::eq(candidate, Retained::as_ptr(&window).cast::<AnyObject>())
    {
        return true;
    }
    // SAFETY: `view` is a live main-thread `NSView`.
    let mut cur = unsafe { view.superview() };
    while let Some(sv) = cur {
        if std::ptr::eq(candidate, Retained::as_ptr(&sv).cast::<AnyObject>()) {
            return true;
        }
        // SAFETY: `sv` is a live ancestor `NSView`.
        cur = unsafe { sv.superview() };
    }
    // SAFETY: `accessibilityParent` takes no arguments and returns an object pointer or nil.
    let parent: *const AnyObject = unsafe { msg_send![view, accessibilityParent] };
    !parent.is_null() && std::ptr::eq(candidate, parent)
}

thread_local! {
    static IN_NATIVE_FOCUS: Cell<bool> = const { Cell::new(false) };
    static IN_INTERNAL_NOTIFICATION: Cell<u32> = const { Cell::new(0) };
}

struct NativeFocusGuard;

impl Drop for NativeFocusGuard {
    fn drop(&mut self) {
        IN_NATIVE_FOCUS.with(|flag| flag.set(false));
    }
}

struct InternalNotificationGuard;

impl InternalNotificationGuard {
    fn enter() -> Self {
        IN_INTERNAL_NOTIFICATION.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }
}

impl Drop for InternalNotificationGuard {
    fn drop(&mut self) {
        IN_INTERNAL_NOTIFICATION.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

#[inline]
fn in_internal_notification() -> bool {
    IN_INTERNAL_NOTIFICATION.with(|depth| depth.get() != 0)
}

#[inline]
pub(crate) fn note_ax_query(slot: &AtomicU64) {
    if in_internal_notification() {
        return;
    }
    let epoch = *AX_QUERY_EPOCH.get_or_init(now);
    let ms = epoch.elapsed().as_millis().min(u128::from(u64::MAX - 1)) as u64;
    slot.store(ms + 1, Ordering::Release);
}

fn last_ax_query_elapsed(slot: &AtomicU64) -> Option<Duration> {
    let recorded = slot.load(Ordering::Acquire);
    if recorded == 0 {
        return None;
    }
    let epoch = AX_QUERY_EPOCH.get()?;
    let now_ms = epoch.elapsed().as_millis().min(u128::from(u64::MAX - 1)) as u64;
    Some(Duration::from_millis(now_ms.saturating_sub(recorded - 1)))
}

unsafe fn focused_native_subview(view: &NSView) -> Option<*mut NSObject> {
    if IN_NATIVE_FOCUS.with(|flag| flag.replace(true)) {
        return None;
    }
    let _guard = NativeFocusGuard;
    let window = view.window()?;
    let responder = window.firstResponder()?;
    if std::ptr::eq(
        Retained::as_ptr(&responder).cast::<AnyObject>(),
        std::ptr::from_ref(view).cast::<AnyObject>(),
    ) {
        return None;
    }
    // SAFETY: `responder` is a live `NSResponder`; `isKindOfClass:` returns a `Bool`.
    let is_view: Bool = unsafe { msg_send![&*responder, isKindOfClass: NSView::class()] };
    if !is_view.as_bool() {
        return None;
    }
    // SAFETY: `isKindOfClass: NSView` returned true above.
    let responder_view: &NSView = unsafe { &*(Retained::as_ptr(&responder).cast::<NSView>()) };
    if !responder_view.isDescendantOf(view) {
        return None;
    }
    // SAFETY: `responder_view` is a live descendant `NSView`.
    let focused: *mut NSObject =
        unsafe { msg_send![responder_view, accessibilityFocusedUIElement] };
    // SAFETY: `view` is live and `focused` is a valid Objective-C object when non-null.
    if focused.is_null() || unsafe { is_self_or_ancestor(view, focused.cast::<AnyObject>()) } {
        return None;
    }
    Some(focused)
}

unsafe extern "C" fn children(this: &NSView, _cmd: Sel) -> *mut NSArray<NSObject> {
    let Some(associated) = associated_object_on_main_thread(this) else {
        // SAFETY: forwards to `prev_class(this)` superclass implementation.
        return unsafe { msg_send![super(this, prev_class(this)), accessibilityChildren] };
    };
    let prev = associated.ivars().prev_class;
    let ak_children = {
        let Ok(mut state) = associated.ivars().state.try_borrow_mut() else {
            // SAFETY: forwards to original view class when already borrowed.
            return unsafe { msg_send![super(this, prev), accessibilityChildren] };
        };
        if in_internal_notification() && !state.adapter.is_active() {
            drop(state);
            // SAFETY: avoids re-activating an inactive adapter during teardown notifications.
            return unsafe { msg_send![super(this, prev), accessibilityChildren] };
        }
        note_ax_query(&associated.ivars().last_ax_query_ms);
        let state_mut = &mut *state;
        state_mut
            .adapter
            .view_children(&mut *state_mut.activation_handler)
    };
    // Append unignored native child views (e.g. `WKWebView`) after releasing the adapter borrow.
    // SAFETY: `prev` is `this`'s original superclass.
    let native_children: *mut NSArray<NSObject> =
        unsafe { msg_send![super(this, prev), accessibilityChildren] };
    if native_children.is_null() {
        return ak_children;
    }
    // SAFETY: `native_children` is a non-null `NSArray`.
    let native_count: usize = unsafe { msg_send![native_children, count] };
    if native_count == 0 {
        return ak_children;
    }
    if ak_children.is_null() {
        return native_children;
    }
    // SAFETY: both `ak_children` and `native_children` are valid `NSArray` pointers.
    unsafe { msg_send![ak_children, arrayByAddingObjectsFromArray: native_children] }
}

unsafe extern "C" fn focus(this: &NSView, _cmd: Sel) -> *mut NSObject {
    let Some(associated) = associated_object_on_main_thread(this) else {
        // SAFETY: off-main-thread fallback delegates to original view class.
        return unsafe { msg_send![super(this, prev_class(this)), accessibilityFocusedUIElement] };
    };
    let prev = associated.ivars().prev_class;
    // SAFETY: on the main thread with live `NSView` `this`.
    if let Some(native_focus) = unsafe { focused_native_subview(this) } {
        return native_focus;
    }
    let Ok(mut state) = associated.ivars().state.try_borrow_mut() else {
        // SAFETY: fallback to superclass when re-entering an active borrow.
        return unsafe { msg_send![super(this, prev), accessibilityFocusedUIElement] };
    };
    if in_internal_notification() && !state.adapter.is_active() {
        drop(state);
        // SAFETY: avoids re-activating an inactive adapter during teardown notifications.
        return unsafe { msg_send![super(this, prev), accessibilityFocusedUIElement] };
    }
    note_ax_query(&associated.ivars().last_ax_query_ms);
    let state_mut = &mut *state;
    state_mut.adapter.focus(&mut *state_mut.activation_handler)
}

unsafe extern "C" fn hit_test(this: &NSView, _cmd: Sel, point: NSPoint) -> *mut NSObject {
    let Some(associated) = associated_object_on_main_thread(this) else {
        // SAFETY: off-main-thread fallback delegates to original view class.
        return unsafe { msg_send![super(this, prev_class(this)), accessibilityHitTest: point] };
    };
    let prev = associated.ivars().prev_class;
    // SAFETY: let AppKit hit-test visible native subviews first before consulting Rune's tree.
    let native_hit: *mut NSObject =
        unsafe { msg_send![super(this, prev), accessibilityHitTest: point] };
    // SAFETY: `this` is live and `native_hit` is a valid Objective-C object when non-null.
    if !native_hit.is_null() && !unsafe { is_self_or_ancestor(this, native_hit.cast::<AnyObject>()) }
    {
        return native_hit;
    }
    let Ok(mut state) = associated.ivars().state.try_borrow_mut() else {
        return native_hit;
    };
    if in_internal_notification() && !state.adapter.is_active() {
        drop(state);
        return native_hit;
    }
    note_ax_query(&associated.ivars().last_ax_query_ms);
    let state_mut = &mut *state;
    state_mut
        .adapter
        .hit_test(point, &mut *state_mut.activation_handler)
}

fn subclass_of(prev_class: &'static AnyClass) -> &'static AnyClass {
    let mut subclasses = SUBCLASSES.lock().unwrap();
    match subclasses.iter().find(|entry| std::ptr::eq(entry.0, prev_class)) {
        Some(entry) => entry.1,
        None => {
            let name =
                CString::new(format!("RuneA11ySubclassOf{}", prev_class.name().to_string_lossy()))
                    .unwrap();
            let mut builder = ClassBuilder::new(&name, prev_class).unwrap();
            // SAFETY: each method matches the Objective-C selector signature on `NSView`.
            unsafe {
                builder.add_method(
                    sel!(superclass),
                    superclass as unsafe extern "C" fn(_, _) -> _,
                );
                builder.add_method(
                    sel!(accessibilityChildren),
                    children as unsafe extern "C" fn(_, _) -> _,
                );
                builder.add_method(
                    sel!(accessibilityFocusedUIElement),
                    focus as unsafe extern "C" fn(_, _) -> _,
                );
                builder.add_method(
                    sel!(accessibilityHitTest:),
                    hit_test as unsafe extern "C" fn(_, _, _) -> _,
                );
            }
            let class = builder.register();
            subclasses.push((prev_class, class));
            class
        }
    }
}

/// Dynamic Objective-C subclassing adapter attaching Rune accessibility to an `NSView`.
pub struct SubclassingAdapter {
    view: Retained<NSView>,
    associated: Retained<AssociatedObject>,
}

impl SubclassingAdapter {
    /// Creates an adapter that dynamically subclasses `view`.
    ///
    /// # Safety
    ///
    /// `view` must be a valid, unreleased pointer to an `NSView` not yet observed via KVO.
    pub unsafe fn new(
        view: *mut c_void,
        activation_handler: impl 'static + ActivationHandler,
        action_handler: impl 'static + ActionHandler,
    ) -> Self {
        let view = view as *mut NSView;
        // SAFETY: caller guarantees `view` is a valid, live `NSView` pointer.
        let retained_view = unsafe { Retained::retain(view) }.unwrap();
        Self::new_internal(retained_view, activation_handler, action_handler)
    }

    fn new_internal(
        retained_view: Retained<NSView>,
        activation_handler: impl 'static + ActivationHandler,
        action_handler: impl 'static + ActionHandler,
    ) -> Self {
        let view = Retained::as_ptr(&retained_view) as *mut NSView;
        // SAFETY: `retained_view` keeps `view` alive for this check.
        if !unsafe { objc_getAssociatedObject(view.cast(), associated_object_key()) }.is_null() {
            panic!("subclassing adapter already instantiated on view {view:?}");
        }
        // SAFETY: `retained_view` keeps `view` alive.
        let view_ref = unsafe { &*view };
        let installed = installed_subclass(view_ref);
        if installed.is_none() {
            // SAFETY: `[view class]` takes no arguments and returns a valid `AnyClass`.
            let reported_class: &AnyClass = unsafe { msg_send![view, class] };
            let actual_class = runtime_class(view_ref);
            if !std::ptr::eq(reported_class, actual_class) {
                panic!(
                    "view {view:?} is already observed with key-value observing (its class {} reports itself as {}); create the subclassing adapter before anything observes the view",
                    actual_class.name().to_string_lossy(),
                    reported_class.name().to_string_lossy()
                );
            }
        }
        // SAFETY: `retained_view` keeps `view` alive and valid.
        let adapter = unsafe { Adapter::new(view.cast(), false, action_handler) };
        let (prev_class, subclass) = installed.unwrap_or_else(|| {
            let prev_class = runtime_class(view_ref);
            (prev_class, subclass_of(prev_class))
        });
        let associated = AssociatedObject::new(adapter, activation_handler, prev_class);
        // SAFETY: attaches `associated` via Objective-C associated object storage.
        unsafe {
            objc_setAssociatedObject(
                view.cast(),
                associated_object_key(),
                Retained::as_ptr(&associated) as *mut _,
                OBJC_ASSOCIATION_RETAIN_NONATOMIC,
            );
        }
        if installed.is_none() {
            // SAFETY: `subclass` inherits directly from `prev_class` and adds zero ivars.
            unsafe { object_setClass(view.cast(), subclass) };
        }
        Self {
            view: retained_view,
            associated,
        }
    }

    /// Creates an adapter dynamically subclassing `window`'s content view.
    ///
    /// # Safety
    ///
    /// `window` must be a valid, unreleased pointer to an `NSWindow`.
    pub unsafe fn for_window(
        window: *mut c_void,
        activation_handler: impl 'static + ActivationHandler,
        action_handler: impl 'static + ActionHandler,
    ) -> Self {
        // SAFETY: caller guarantees `window` is a valid, live `NSWindow`.
        let window = unsafe { &*(window as *const NSWindow) };
        let retained_view = window.contentView().unwrap();
        Self::new_internal(retained_view, activation_handler, action_handler)
    }

    pub fn update_if_active(
        &mut self,
        update_factory: impl FnOnce() -> TreeUpdate,
    ) -> Option<QueuedEvents> {
        let mut state = self.associated.ivars().state.borrow_mut();
        state.adapter.update_if_active(update_factory)
    }

    pub fn commit_shared_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut A11yTree),
        apply_diff: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<QueuedEvents> {
        let mut state = self.associated.ivars().state.borrow_mut();
        state
            .adapter
            .commit_shared_full(shared, apply_reset, apply_diff)
    }

    pub fn commit_shared_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> Option<QueuedEvents> {
        let mut state = self.associated.ivars().state.borrow_mut();
        state.adapter.commit_shared_delta(shared, apply)
    }

    pub fn update_view_focus_state(&mut self, is_focused: bool) -> Option<QueuedEvents> {
        let mut state = self.associated.ivars().state.borrow_mut();
        state.adapter.update_view_focus_state(is_focused)
    }

    pub fn activate_placeholder(&mut self) -> bool {
        let Ok(mut state) = self.associated.ivars().state.try_borrow_mut() else {
            return false;
        };
        state.adapter.activate_placeholder()
    }

    pub fn deactivate(&mut self) -> bool {
        let dropped = {
            let Ok(mut state) = self.associated.ivars().state.try_borrow_mut() else {
                return false;
            };
            state.adapter.take_active_state()
        };
        let was_active = dropped.is_some();
        let _guard = InternalNotificationGuard::enter();
        drop(dropped);
        was_active
    }

    pub fn raise_events(events: QueuedEvents) {
        let _guard = InternalNotificationGuard::enter();
        events.raise();
    }

    pub fn last_ax_query_elapsed(&self) -> Option<Duration> {
        last_ax_query_elapsed(&self.associated.ivars().last_ax_query_ms)
    }
}

impl Drop for SubclassingAdapter {
    fn drop(&mut self) {
        let _guard = InternalNotificationGuard::enter();
        let dropped = self
            .associated
            .ivars()
            .state
            .try_borrow_mut()
            .ok()
            .and_then(|mut state| state.adapter.take_active_state());
        drop(dropped);
        let prev_class = self.associated.ivars().prev_class;
        let view = Retained::as_ptr(&self.view) as *mut NSView;
        // SAFETY: clears the associated object on the still-retained `view`.
        unsafe {
            objc_setAssociatedObject(
                view.cast(),
                associated_object_key(),
                std::ptr::null_mut(),
                OBJC_ASSOCIATION_RETAIN_NONATOMIC,
            );
        }
        // SAFETY: `self.view` keeps `view` alive.
        let view_ref = unsafe { &*view };
        let is_our_subclass = SUBCLASSES
            .lock()
            .unwrap()
            .iter()
            .any(|entry| std::ptr::eq(entry.1, runtime_class(view_ref)));
        if is_our_subclass {
            // SAFETY: restoring `prev_class` is safe when no KVO subclass sits above ours.
            unsafe { object_setClass(view.cast(), prev_class) };
        }
    }
}
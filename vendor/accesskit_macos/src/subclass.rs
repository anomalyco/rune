// Copyright 2022 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

use accesskit::{ActionHandler, ActivationHandler, TreeUpdate};
use objc2::{
    ClassType, DeclaredClass,
    declare::ClassBuilder,
    declare_class,
    ffi::{
        OBJC_ASSOCIATION_RETAIN_NONATOMIC, objc_getAssociatedObject, objc_setAssociatedObject,
        object_setClass,
    },
    msg_send, msg_send_id,
    mutability::InteriorMutable,
    rc::Id,
    runtime::{AnyClass, AnyObject, Bool, Sel},
    sel,
};
use objc2_app_kit::{NSView, NSWindow};
use objc2_foundation::{MainThreadMarker, NSArray, NSObject, NSPoint};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{Adapter, event::QueuedEvents};

static SUBCLASSES: Mutex<Vec<(&'static AnyClass, &'static AnyClass)>> = Mutex::new(Vec::new());

// Rune (vendor/accesskit_macos.patch): process-wide monotonic origin for per-adapter
// `last_ax_query_ms` timestamps.
static AX_QUERY_EPOCH: OnceLock<Instant> = OnceLock::new();

static ASSOCIATED_OBJECT_KEY: u8 = 0;

fn associated_object_key() -> *const c_void {
    (&ASSOCIATED_OBJECT_KEY as *const u8).cast()
}

struct AssociatedObjectState {
    adapter: Adapter,
    activation_handler: Box<dyn ActivationHandler>,
}

struct AssociatedObjectIvars {
    state: RefCell<AssociatedObjectState>,
    prev_class: &'static AnyClass,
    // Rune (vendor/accesskit_macos.patch): lock-free per-adapter AX query timestamp handle.
    last_ax_query_ms: Arc<AtomicU64>,
}

declare_class!(
    struct AssociatedObject;

    unsafe impl ClassType for AssociatedObject {
        type Super = NSObject;
        type Mutability = InteriorMutable;
        const NAME: &'static str = "AccessKitSubclassAssociatedObject";
    }

    impl DeclaredClass for AssociatedObject {
        type Ivars = AssociatedObjectIvars;
    }
);

impl AssociatedObject {
    fn new(
        adapter: Adapter,
        activation_handler: impl 'static + ActivationHandler,
        prev_class: &'static AnyClass,
    ) -> Id<Self> {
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

        unsafe { msg_send_id![super(this), init] }
    }
}

fn associated_object(view: &NSView) -> Option<&AssociatedObject> {
    unsafe {
        (objc_getAssociatedObject(view as *const NSView as *const _, associated_object_key())
            as *const AssociatedObject)
            .as_ref()
    }
}

// Rune (vendor/accesskit_macos.patch): AppKit can call the accessibility methods below from a
// background thread, while this process asks the system about itself (a hit test, or the focused
// application), and the main thread may hold the adapter's `RefCell` borrow at that moment.
// Borrowing off the main thread would race, or panic inside `extern "C"` and abort, so answer as
// though the view had no adapter and let the superclass's own answer through.
fn associated_object_on_main_thread(view: &NSView) -> Option<&AssociatedObject> {
    MainThreadMarker::new()?;
    associated_object(view)
}

// Unlike `[view class]`, this sees the subclass that key-value observing
// hides by overriding `class`.
fn runtime_class(view: &NSView) -> &'static AnyClass {
    let object: &AnyObject = view;
    object.class()
}

// Key-value observing may have subclassed our subclass in turn.
fn installed_subclass(view: &NSView) -> Option<(&'static AnyClass, &'static AnyClass)> {
    let subclasses = SUBCLASSES.lock().unwrap();
    let mut class: Option<&AnyClass> = Some(runtime_class(view));
    while let Some(current) = class {
        if let Some(entry) = subclasses
            .iter()
            .find(|entry| std::ptr::eq(entry.1, current))
        {
            return Some(*entry);
        }
        class = current.superclass();
    }
    None
}

fn prev_class(view: &NSView) -> &'static AnyClass {
    installed_subclass(view).unwrap().0
}

// Some view classes, like the one in winit 0.27, assume that they are the
// lowest subclass, and call [self superclass] to get their superclass.
// Give them the answer they need.
unsafe extern "C" fn superclass(this: &NSView, _cmd: Sel) -> Option<&AnyClass> {
    let prev_class = match associated_object(this) {
        Some(associated) => associated.ivars().prev_class,
        None => prev_class(this),
    };
    prev_class.superclass()
}

// Rune (vendor/accesskit_macos.patch): AppKit's default `-[NSView accessibilityHitTest:]`
// returns `NSAccessibilityUnignoredAncestor(self)` when no subview handles the point; for an
// ignored content view that is its `NSWindow` (or another ancestor), not `self`. Rejecting
// `self` and its ancestors lets unhit points fall through to AccessKit while keeping real hits
// on embedded native subviews (such as `WKWebView`).
unsafe fn is_self_or_ancestor(view: &NSView, candidate: *const AnyObject) -> bool {
    if std::ptr::eq(candidate, (view as *const NSView).cast::<AnyObject>()) {
        return true;
    }
    if let Some(window) = view.window() {
        if std::ptr::eq(candidate, Id::as_ptr(&window).cast::<AnyObject>()) {
            return true;
        }
    }
    let mut cur = unsafe { view.superview() };
    while let Some(sv) = cur {
        if std::ptr::eq(candidate, Id::as_ptr(&sv).cast::<AnyObject>()) {
            return true;
        }
        cur = unsafe { sv.superview() };
    }
    let parent: *const AnyObject = unsafe { msg_send![view, accessibilityParent] };
    !parent.is_null() && std::ptr::eq(candidate, parent)
}

thread_local! {
    static IN_NATIVE_FOCUS: Cell<bool> = const { Cell::new(false) };
    // Rune (vendor/accesskit_macos.patch): suppresses self-triggered AppKit selector callbacks
    // (such as `NSAccessibilityUnignoredAncestor` inside `NSAccessibilityPostNotification`)
    // while Rune raises events, deactivates, or drops an adapter, and prevents re-activating an
    // inactive adapter during teardown notifications.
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

// Rune (vendor/accesskit_macos.patch): records an incoming external `NSAccessibility` query
// on this adapter's `NSView` or any live `PlatformNode` / `CustomActionTarget` so `Lazy`-mode
// direct-view idle deactivation never fires while an assistive client is actively reading it.
#[inline]
pub(crate) fn note_ax_query(slot: &AtomicU64) {
    if in_internal_notification() {
        return;
    }
    let epoch = *AX_QUERY_EPOCH.get_or_init(Instant::now);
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
    let recorded_ms = recorded - 1;
    Some(Duration::from_millis(now_ms.saturating_sub(recorded_ms)))
}

// Rune (vendor/accesskit_macos.patch): when the window's first responder is a native subview
// strictly beneath `view` (for example an embedded `WKWebView` or a text view inside one),
// delegate `accessibilityFocusedUIElement` to that responder so VoiceOver tracks focus there.
unsafe fn focused_native_subview(view: &NSView) -> Option<*mut NSObject> {
    if IN_NATIVE_FOCUS.with(|flag| flag.replace(true)) {
        return None;
    }
    let _guard = NativeFocusGuard;
    let window = view.window()?;
    let responder = window.firstResponder()?;
    if std::ptr::eq(
        Id::as_ptr(&responder).cast::<AnyObject>(),
        (view as *const NSView).cast::<AnyObject>(),
    ) {
        return None;
    }
    let is_view: Bool = unsafe { msg_send![&*responder, isKindOfClass: NSView::class()] };
    if !is_view.as_bool() {
        return None;
    }
    let responder_view: &NSView = unsafe { &*(Id::as_ptr(&responder).cast::<NSView>()) };
    if !unsafe { responder_view.isDescendantOf(view) } {
        return None;
    }
    let focused: *mut NSObject =
        unsafe { msg_send![responder_view, accessibilityFocusedUIElement] };
    if focused.is_null() || unsafe { is_self_or_ancestor(view, focused.cast::<AnyObject>()) } {
        return None;
    }
    Some(focused)
}

unsafe extern "C" fn children(this: &NSView, _cmd: Sel) -> *mut NSArray<NSObject> {
    let Some(associated) = associated_object_on_main_thread(this) else {
        return unsafe { msg_send![super(this, prev_class(this)), accessibilityChildren] };
    };
    let prev = associated.ivars().prev_class;
    let ak_children = {
        let Ok(mut state) = associated.ivars().state.try_borrow_mut() else {
            return unsafe { msg_send![super(this, prev), accessibilityChildren] };
        };
        if in_internal_notification() && !state.adapter.is_active() {
            drop(state);
            return unsafe { msg_send![super(this, prev), accessibilityChildren] };
        }
        note_ax_query(&associated.ivars().last_ax_query_ms);
        let state_mut = &mut *state;
        state_mut
            .adapter
            .view_children(&mut *state_mut.activation_handler)
    };
    // Rune (vendor/accesskit_macos.patch): append AppKit's unignored native subview children
    // (for example an embedded `WKWebView`) after AccessKit's own nodes so VoiceOver and AX
    // tree walks can reach native child views. The adapter borrow above is released before
    // messaging `super` so re-entrant accessibility calls cannot conflict with it.
    let native_children: *mut NSArray<NSObject> =
        unsafe { msg_send![super(this, prev), accessibilityChildren] };
    if native_children.is_null() {
        return ak_children;
    }
    let native_count: usize = unsafe { msg_send![native_children, count] };
    if native_count == 0 {
        return ak_children;
    }
    if ak_children.is_null() {
        return native_children;
    }
    unsafe { msg_send![ak_children, arrayByAddingObjectsFromArray: native_children] }
}

unsafe extern "C" fn focus(this: &NSView, _cmd: Sel) -> *mut NSObject {
    let Some(associated) = associated_object_on_main_thread(this) else {
        return unsafe { msg_send![super(this, prev_class(this)), accessibilityFocusedUIElement] };
    };
    let prev = associated.ivars().prev_class;
    if let Some(native_focus) = unsafe { focused_native_subview(this) } {
        return native_focus;
    }
    let Ok(mut state) = associated.ivars().state.try_borrow_mut() else {
        return unsafe { msg_send![super(this, prev), accessibilityFocusedUIElement] };
    };
    if in_internal_notification() && !state.adapter.is_active() {
        drop(state);
        return unsafe { msg_send![super(this, prev), accessibilityFocusedUIElement] };
    }
    note_ax_query(&associated.ivars().last_ax_query_ms);
    let state_mut = &mut *state;
    state_mut.adapter.focus(&mut *state_mut.activation_handler)
}

unsafe extern "C" fn hit_test(this: &NSView, _cmd: Sel, point: NSPoint) -> *mut NSObject {
    let Some(associated) = associated_object_on_main_thread(this) else {
        return unsafe { msg_send![super(this, prev_class(this)), accessibilityHitTest: point] };
    };
    let prev = associated.ivars().prev_class;
    // Rune (vendor/accesskit_macos.patch): let AppKit hit-test visible native subviews first
    // so points inside a native child view (e.g. `WKWebView`) resolve inside that view rather
    // than falling into AccessKit's tree beneath it.
    let native_hit: *mut NSObject =
        unsafe { msg_send![super(this, prev), accessibilityHitTest: point] };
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
    match subclasses
        .iter()
        .find(|entry| std::ptr::eq(entry.0, prev_class))
    {
        Some(entry) => entry.1,
        None => {
            let name = format!("AccessKitSubclassOf{}", prev_class.name());
            let mut builder = ClassBuilder::new(&name, prev_class).unwrap();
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

/// Uses dynamic Objective-C subclassing to implement the `NSView`
/// accessibility methods when normal subclassing isn't an option.
pub struct SubclassingAdapter {
    view: Id<NSView>,
    associated: Id<AssociatedObject>,
}

impl SubclassingAdapter {
    /// Create an adapter that dynamically subclasses the specified view.
    /// This must be done before the view is shown or focused for
    /// the first time, and before anything observes the view with
    /// key-value observing.
    ///
    /// The action handler will always be called on the main thread.
    ///
    /// # Safety
    ///
    /// `view` must be a valid, unreleased pointer to an `NSView`.
    pub unsafe fn new(
        view: *mut c_void,
        activation_handler: impl 'static + ActivationHandler,
        action_handler: impl 'static + ActionHandler,
    ) -> Self {
        let view = view as *mut NSView;
        let retained_view = unsafe { Id::retain(view) }.unwrap();
        Self::new_internal(retained_view, activation_handler, action_handler)
    }

    fn new_internal(
        retained_view: Id<NSView>,
        activation_handler: impl 'static + ActivationHandler,
        action_handler: impl 'static + ActionHandler,
    ) -> Self {
        let view = Id::as_ptr(&retained_view) as *mut NSView;
        if !unsafe {
            objc_getAssociatedObject(view as *const NSView as *const _, associated_object_key())
        }
        .is_null()
        {
            panic!("subclassing adapter already instantiated on view {view:?}");
        }
        // A previous adapter may have left its subclass on the view,
        // if key-value observing had subclassed it in turn.
        let installed = installed_subclass(unsafe { &*view });
        if installed.is_none() {
            // Key-value observing crashes when it adds or removes an observer
            // while our subclass sits on top of its own.
            let reported_class: &AnyClass = unsafe { msg_send![view, class] };
            let actual_class = runtime_class(unsafe { &*view });
            if !std::ptr::eq(reported_class, actual_class) {
                panic!(
                    "view {view:?} is already observed with key-value observing (its class {} reports itself as {}); create the subclassing adapter before anything observes the view",
                    actual_class.name(),
                    reported_class.name()
                );
            }
        }
        let adapter = unsafe { Adapter::new(view as *mut c_void, false, action_handler) };
        let (prev_class, subclass) = installed.unwrap_or_else(|| {
            let prev_class = runtime_class(unsafe { &*view });
            (prev_class, subclass_of(prev_class))
        });
        let associated = AssociatedObject::new(adapter, activation_handler, prev_class);
        unsafe {
            objc_setAssociatedObject(
                view as *mut _,
                associated_object_key(),
                Id::as_ptr(&associated) as *mut _,
                OBJC_ASSOCIATION_RETAIN_NONATOMIC,
            )
        };
        // SAFETY: Changing the view's class is only safe because
        // the subclass doesn't add any instance variables;
        // it uses an associated object instead.
        if installed.is_none() {
            unsafe { object_setClass(view as *mut _, (subclass as *const AnyClass).cast()) };
        }
        Self {
            view: retained_view,
            associated,
        }
    }

    /// Create an adapter that dynamically subclasses the content view
    /// of the specified window.
    ///
    /// The action handler will always be called on the main thread.
    ///
    /// # Safety
    ///
    /// `window` must be a valid, unreleased pointer to an `NSWindow`.
    ///
    /// # Panics
    ///
    /// This function panics if the specified window doesn't currently have
    /// a content view.
    pub unsafe fn for_window(
        window: *mut c_void,
        activation_handler: impl 'static + ActivationHandler,
        action_handler: impl 'static + ActionHandler,
    ) -> Self {
        let window = unsafe { &*(window as *const NSWindow) };
        let retained_view = window.contentView().unwrap();
        Self::new_internal(retained_view, activation_handler, action_handler)
    }

    /// If and only if the tree has been initialized, call the provided function
    /// and apply the resulting update. Note: If the caller's implementation of
    /// [`ActivationHandler::request_initial_tree`] initially returned `None`,
    /// the [`TreeUpdate`] returned by the provided function must contain
    /// a full tree.
    ///
    /// If a [`QueuedEvents`] instance is returned, the caller must call
    /// [`QueuedEvents::raise`] on it.
    pub fn update_if_active(
        &mut self,
        update_factory: impl FnOnce() -> TreeUpdate,
    ) -> Option<QueuedEvents> {
        let mut state = self.associated.ivars().state.borrow_mut();
        state.adapter.update_if_active(update_factory)
    }

    /// Update the tree state based on whether the window is focused.
    ///
    /// If a [`QueuedEvents`] instance is returned, the caller must call
    /// [`QueuedEvents::raise`] on it.
    pub fn update_view_focus_state(&mut self, is_focused: bool) -> Option<QueuedEvents> {
        let mut state = self.associated.ivars().state.borrow_mut();
        state.adapter.update_view_focus_state(is_focused)
    }

    // Rune (vendor/accesskit_macos.patch): transition Inactive -> Placeholder on
    // host-initiated activation (e.g. NSApplication AXManualAccessibility /
    // AXEnhancedUserInterface) so the next update_if_active populates the tree
    // without waiting for an NSView accessibility query.
    pub fn activate_placeholder(&mut self) -> bool {
        let Ok(mut state) = self.associated.ivars().state.try_borrow_mut() else {
            return false;
        };
        state.adapter.activate_placeholder()
    }

    // Rune (vendor/accesskit_macos.patch): reset Placeholder/Active -> Inactive
    // when all assistive clients deactivate, dropping the old Context outside the
    // RefCell borrow so synchronous destruction notifications never re-enter it.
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

    // Rune (vendor/accesskit_macos.patch): raises queued NSAccessibility notifications while
    // suppressing self-triggered AppKit selector callbacks from refreshing `last_ax_query_elapsed`.
    pub fn raise_events(events: QueuedEvents) {
        let _guard = InternalNotificationGuard::enter();
        events.raise();
    }

    // Rune (vendor/accesskit_macos.patch): monotonic elapsed time since the most recent external
    // `NSView` or `PlatformNode` accessibility selector query on this adapter, if any.
    pub fn last_ax_query_elapsed(&self) -> Option<Duration> {
        last_ax_query_elapsed(&self.associated.ivars().last_ax_query_ms)
    }
}

impl Drop for SubclassingAdapter {
    fn drop(&mut self) {
        let _guard = InternalNotificationGuard::enter();
        // Rune (vendor/accesskit_macos.patch): drop any active Context inside
        // `InternalNotificationGuard` and outside `state`'s `RefCell` borrow before detaching
        // the associated object so destruction notifications cannot re-activate or re-enter.
        let dropped = self
            .associated
            .ivars()
            .state
            .try_borrow_mut()
            .ok()
            .and_then(|mut state| state.adapter.take_active_state());
        drop(dropped);
        let prev_class = self.associated.ivars().prev_class;
        let view = Id::as_ptr(&self.view) as *mut NSView;
        unsafe {
            objc_setAssociatedObject(
                view as *mut _,
                associated_object_key(),
                std::ptr::null_mut(),
                OBJC_ASSOCIATION_RETAIN_NONATOMIC,
            )
        };
        // Key-value observing may have subclassed our subclass in turn
        // (AppKit observes the first responder), and resetting the class
        // would then break those observers. Our subclass is harmless
        // without the associated object.
        let view = unsafe { &*view };
        let is_our_subclass = SUBCLASSES
            .lock()
            .unwrap()
            .iter()
            .any(|entry| std::ptr::eq(entry.1, runtime_class(view)));
        if is_our_subclass {
            unsafe {
                object_setClass(
                    view as *const _ as *mut _,
                    (prev_class as *const AnyClass).cast(),
                )
            };
        }
    }
}

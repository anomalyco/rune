//! Objective-C `NSView` subclasses and `CATransaction` guard for macOS native view hosting.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

use rune_objc::app_kit::{NSAutoresizingMaskOptions, NSView};
use rune_objc::foundation::{NSArray, NSThread};
use rune_objc::{
    AnyObject, BOOL, CGPoint, CGRect, CGSize, Class, Imp, NO, Retained, Sel, Weak as ObjcWeak, YES,
    class, from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, objc_bool,
    register_once, sel,
};

use super::super::NativeViewId;
use super::super::cutout::ClipMask;
use super::super::focus::{FocusDir, FocusInbox, PlatformFocusEvent};
use super::focus::{
    downcast_view, is_guard_active, is_responder_inside_container, link_key_views_for_container,
};
use super::watch::FirstResponderWatch;

/// Objective-C class name for Rune's zero-size key-view exit sentinel views.
#[doc(hidden)] pub const TAB_STOP_CLASS_NAME: &CStr = c"RuneNativeViewTabStop";

/// `NSViewWidthSizable | NSViewHeightSizable` for `native_view::macos`.
#[doc(hidden)] pub const AUTORESIZE_WIDTH_HEIGHT: NSAutoresizingMaskOptions = NSAutoresizingMaskOptions(
    NSAutoresizingMaskOptions::ViewWidthSizable.0 | NSAutoresizingMaskOptions::ViewHeightSizable.0,
);

const IVAR_NAME: &CStr = c"_rune_ivars";

#[cfg(target_arch = "aarch64")]
const BOOL_GETTER_TYPES: &CStr = c"B@:";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_GETTER_TYPES: &CStr = c"c@:";

#[cfg(target_arch = "aarch64")]
const BOOL_OBJ_TYPES: &CStr = c"B@:@";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_OBJ_TYPES: &CStr = c"c@:@";

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: *const u8, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

#[inline]
#[doc(hidden)] pub fn cg_rect(r: [f64; 4]) -> CGRect {
    CGRect {
        origin: CGPoint { x: r[0], y: r[1] },
        size: CGSize { width: r[2], height: r[3] },
    }
}

#[inline]
fn cg_rect_eq(a: CGRect, b: CGRect) -> bool {
    a.origin.x == b.origin.x
        && a.origin.y == b.origin.y
        && a.size.width == b.size.width
        && a.size.height == b.size.height
}

fn empty_ns_array() -> *mut AnyObject {
    NSArray::new().autorelease().cast()
}

/// Resizes every direct subview of `container` to fill `container.bounds`.
#[doc(hidden)] pub fn resize_subviews_to_bounds(container: &NSView) {
    let bounds = container.bounds();
    let subviews = container.subviews();
    for i in 0..subviews.count() {
        let Some(obj) = subviews.object_at_index(i) else {
            continue;
        };
        // SAFETY: `-[NSView subviews]` contains `NSView` instances.
        let child = unsafe { obj.cast::<NSView>() };
        if !cg_rect_eq(child.frame(), bounds) {
            child.set_frame(bounds);
        }
    }
}

#[doc(hidden)] pub struct HostIvars {
    #[doc(hidden)] pub watch: Weak<RefCell<Option<FirstResponderWatch>>>,
}

#[doc(hidden)] pub struct ClipIvars {
    #[doc(hidden)] pub hit_enabled: Rc<Cell<bool>>,
    #[doc(hidden)] pub passes_scroll: Rc<Cell<bool>>,
    #[doc(hidden)] pub container: ObjcWeak<NSView>,
    #[doc(hidden)] pub mask: Rc<RefCell<ClipMask>>,
}

fn host_view_will_move_to_window(view: &NSView, ivars: &HostIvars, new_window: *mut AnyObject) {
    drop(catch_unwind(AssertUnwindSafe(|| {
        if let Some(watch) = ivars.watch.upgrade()
            && let Ok(mut slot) = watch.try_borrow_mut()
        {
            let keep = slot
                .as_ref()
                .is_some_and(|w| !new_window.is_null() && w.watches_raw(new_window.cast_const()));
            if !keep {
                *slot = None;
            }
        }
        // SAFETY: `HostView` inherits `NSView::viewWillMoveToWindow:` on the main thread.
        unsafe {
            let (): () = msg_send_super![view, class!(NSView), viewWillMoveToWindow: new_window];
        }
    })));
}

fn host_hit_test(view: &NSView, point: CGPoint) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `HostView` inherits `NSView::hitTest:` on the main thread.
        let hit: *mut AnyObject = unsafe { msg_send_super![view, class!(NSView), hitTest: point] };
        if hit == view.as_objc_ptr() { ptr::null_mut() } else { hit }
    }))
    .unwrap_or(ptr::null_mut())
}

fn clip_hit_test(view: &NSView, ivars: &ClipIvars, point: CGPoint) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        if !ivars.hit_enabled.get() || view.is_hidden() {
            return ptr::null_mut();
        }
        if ivars.passes_scroll.get() && winit::platform::macos::is_dispatching_scroll_wheel() {
            return ptr::null_mut();
        }
        let frame = view.frame();
        let lx = point.x - frame.origin.x;
        let ly = point.y - frame.origin.y;
        if ivars.mask.borrow().occludes_point(lx, ly) {
            return ptr::null_mut();
        }
        // SAFETY: `ClipView` inherits `NSView::hitTest:` on the main thread.
        let hit: *mut AnyObject = unsafe { msg_send_super![view, class!(NSView), hitTest: point] };
        if hit == view.as_objc_ptr() { ptr::null_mut() } else { hit }
    }))
    .unwrap_or(ptr::null_mut())
}

fn clip_perform_key_equivalent(view: &NSView, ivars: &ClipIvars, event: *mut AnyObject) -> bool {
    catch_unwind(AssertUnwindSafe(|| {
        if event.is_null() || !ivars.hit_enabled.get() {
            return false;
        }
        // SAFETY: `view` is a live `NSView` on the AppKit main thread.
        let hidden: BOOL = unsafe { msg_send![view, isHiddenOrHasHiddenAncestor] };
        if from_objc_bool(hidden) {
            return false;
        }
        let Some(window) = view.window() else {
            return false;
        };
        let Some(container) = ivars.container.load() else {
            return false;
        };
        if !is_responder_inside_container(window.first_responder().as_deref(), &container) {
            return false;
        }
        // SAFETY: `ClipView` inherits `NSView::performKeyEquivalent:` on the main thread,
        // and `event` is a non-null `NSEvent` passed by AppKit.
        from_objc_bool(unsafe { msg_send_super![view, class!(NSView), performKeyEquivalent: event] })
    }))
    .unwrap_or(false)
}

fn clip_accessibility_children(view: &NSView, ivars: &ClipIvars) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        if !ivars.hit_enabled.get() {
            return empty_ns_array();
        }
        // SAFETY: `ClipView` inherits `NSAccessibility`'s `accessibilityChildren`.
        unsafe { msg_send_super![view, class!(NSView), accessibilityChildren] }
    }))
    .unwrap_or_else(|_| empty_ns_array())
}

fn clip_accessibility_hit_test(view: &NSView, ivars: &ClipIvars, point: CGPoint) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        if !ivars.hit_enabled.get() {
            return ptr::null_mut();
        }
        // SAFETY: `ClipView` inherits `NSAccessibility`'s `accessibilityHitTest:`.
        unsafe { msg_send_super![view, class!(NSView), accessibilityHitTest: point] }
    }))
    .unwrap_or(ptr::null_mut())
}

unsafe fn ivars_ref<'a, T>(this: *mut AnyObject) -> Option<&'a T> {
    // SAFETY: `this` is a live instance whose `IVAR_NAME` slot holds null or a boxed `T`
    // alive until `dealloc_ivars::<T>`.
    let slot = unsafe { ivar_ptr_mut::<*mut T>(this, IVAR_NAME) }?;
    // SAFETY: reading the aligned pointer-sized ivar written in `alloc_view_with_ivars`.
    let raw = unsafe { ptr::read(slot) };
    // SAFETY: non-null pointer remains valid while `this` is alive on the main thread.
    unsafe { raw.as_ref() }
}

extern "C" fn drop_boxed_on_main<T>(raw: *mut c_void) {
    // SAFETY: `raw` is a uniquely owned `Box<T>` dispatched once to `_dispatch_main_q`.
    let boxed = unsafe { Box::from_raw(raw.cast::<T>()) };
    drop(catch_unwind(AssertUnwindSafe(move || drop(boxed))));
}

unsafe extern "C-unwind" fn dealloc_ivars<T>(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: `this` is an `NSView` subclass owning null or a boxed `T` in `IVAR_NAME`.
    // Swap to null before dropping or chaining to `super dealloc`, and marshal `!Send`
    // `Rc`/`Weak`/`RefCell` teardown onto the main queue if released off the main thread.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut T>(this, IVAR_NAME) {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                if NSThread::is_main_thread() {
                    drop(catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(raw)))));
                } else {
                    dispatch_async_f(
                        &raw const _dispatch_main_q,
                        raw.cast(),
                        drop_boxed_on_main::<T>,
                    );
                }
            }
        }
        let (): () = msg_send_super![this, class!(NSView), dealloc];
    }
}

fn alloc_view_with_ivars<T>(
    cls: &'static Class,
    ivars: T,
    frame: CGRect,
) -> Option<Retained<NSView>> {
    // SAFETY: `cls` is a registered `NSView` subclass with `IVAR_NAME`. Writing the boxed
    // pointer before `initWithFrame:` guarantees `dealloc_ivars::<T>` releases it both on
    // normal deallocation and if `initWithFrame:` returns `nil`.
    unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        if alloc.is_null() {
            return None;
        }
        let Some(slot) = ivar_ptr_mut::<*mut T>(alloc, IVAR_NAME) else {
            let (): () = msg_send![alloc, release];
            return None;
        };
        ptr::write(slot, Box::into_raw(Box::new(ivars)));
        let raw: *mut NSView = msg_send![alloc, initWithFrame: frame];
        Retained::from_retained(raw)
    }
}

unsafe extern "C-unwind" fn host_view_will_move_to_window_imp(
    this: *mut AnyObject,
    _cmd: Sel,
    new_window: *mut AnyObject,
) {
    if this.is_null() {
        return;
    }
    // SAFETY: `this` is a live `RuneNativeViewHost` on the AppKit main thread.
    let (view, ivars) = unsafe { (&*this.cast::<NSView>(), ivars_ref::<HostIvars>(this)) };
    if let Some(ivars) = ivars {
        host_view_will_move_to_window(view, ivars, new_window);
    } else {
        // SAFETY: `RuneNativeViewHost` inherits `NSView::viewWillMoveToWindow:`.
        unsafe {
            let (): () = msg_send_super![view, class!(NSView), viewWillMoveToWindow: new_window];
        }
    }
}

unsafe extern "C-unwind" fn host_hit_test_imp(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `this` is a live `RuneNativeViewHost` on the AppKit main thread.
    host_hit_test(unsafe { &*this.cast::<NSView>() }, point)
}

unsafe extern "C-unwind" fn clip_hit_test_imp(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `this` is a live `RuneNativeViewClip` on the AppKit main thread.
    let (view, ivars) = unsafe { (&*this.cast::<NSView>(), ivars_ref::<ClipIvars>(this)) };
    let Some(ivars) = ivars else {
        return ptr::null_mut();
    };
    clip_hit_test(view, ivars, point)
}

unsafe extern "C-unwind" fn clip_perform_key_equivalent_imp(
    this: *mut AnyObject,
    _cmd: Sel,
    event: *mut AnyObject,
) -> BOOL {
    if this.is_null() {
        return NO;
    }
    // SAFETY: `this` is a live `RuneNativeViewClip` on the AppKit main thread.
    let (view, ivars) = unsafe { (&*this.cast::<NSView>(), ivars_ref::<ClipIvars>(this)) };
    let Some(ivars) = ivars else {
        return NO;
    };
    objc_bool(clip_perform_key_equivalent(view, ivars, event))
}

unsafe extern "C-unwind" fn clip_accessibility_is_ignored_imp(
    this: *mut AnyObject,
    _cmd: Sel,
) -> BOOL {
    if this.is_null() {
        return NO;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneNativeViewClip` on the AppKit main thread.
        unsafe { ivars_ref::<ClipIvars>(this) }.is_some_and(|iv| !iv.hit_enabled.get())
    }))
    .map_or(NO, objc_bool)
}

unsafe extern "C-unwind" fn clip_accessibility_children_imp(
    this: *mut AnyObject,
    _cmd: Sel,
) -> *mut AnyObject {
    if this.is_null() {
        return empty_ns_array();
    }
    // SAFETY: `this` is a live `RuneNativeViewClip` on the AppKit main thread.
    let (view, ivars) = unsafe { (&*this.cast::<NSView>(), ivars_ref::<ClipIvars>(this)) };
    let Some(ivars) = ivars else {
        return empty_ns_array();
    };
    clip_accessibility_children(view, ivars)
}

unsafe extern "C-unwind" fn clip_accessibility_hit_test_imp(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `this` is a live `RuneNativeViewClip` on the AppKit main thread.
    let (view, ivars) = unsafe { (&*this.cast::<NSView>(), ivars_ref::<ClipIvars>(this)) };
    let Some(ivars) = ivars else {
        return ptr::null_mut();
    };
    clip_accessibility_hit_test(view, ivars, point)
}

/// Transparent, flipped overlay host added above `CAMetalLayer`. Passes clicks on empty areas
/// straight through to winit's content view and detaches the window KVO observer before
/// moving off an `NSWindow`.
fn host_class() -> Option<&'static Class> {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let ns_view = lookup_class(c"NSView")?;
    Some(register_once(&CLASS, ns_view, c"RuneNativeViewHost", |builder| {
        type BoolFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
        type ObjFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
        type HitFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject;
        type VoidFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
        // SAFETY: ivar encoding `^v` matches `*mut HostIvars`; method signatures match `NSView`.
        unsafe {
            let _ = builder.add_ivar::<*mut HostIvars>(IVAR_NAME, c"^v");
            let _ = builder.add_method(
                sel!(isFlipped),
                mem::transmute::<BoolFn, Imp>(return_yes),
                BOOL_GETTER_TYPES,
            );
            let _ = builder.add_method(
                sel!(viewWillMoveToWindow:),
                mem::transmute::<ObjFn, Imp>(host_view_will_move_to_window_imp),
                c"v@:@",
            );
            let _ = builder.add_method(
                sel!(hitTest:),
                mem::transmute::<HitFn, Imp>(host_hit_test_imp),
                c"@@:{CGPoint=dd}",
            );
            let _ = builder.add_method(
                sel!(isAccessibilityElement),
                mem::transmute::<BoolFn, Imp>(return_no),
                BOOL_GETTER_TYPES,
            );
            let _ = builder.add_method(
                sel!(dealloc),
                mem::transmute::<VoidFn, Imp>(dealloc_ivars::<HostIvars>),
                c"v@:",
            );
        }
    }))
}

/// Allocates a `RuneNativeViewHost` `NSView` on the main thread owning `ivars`.
#[doc(hidden)] pub fn alloc_host(ivars: HostIvars, frame: CGRect) -> Option<Retained<NSView>> {
    if !NSThread::is_main_thread() {
        return None;
    }
    alloc_view_with_ivars(host_class()?, ivars, frame)
}

/// Per-slot outer clipping wrapper. Clips the inner container to the visible intersection of
/// ancestor clips and window bounds, punches non-modal overlay cutouts out of both its layer
/// mask and `hitTest:`, disables hit testing & VoiceOver while `El::inert`, and gates
/// `performKeyEquivalent:` so unfocused, hidden, or inert native views never hijack `Cmd+*`
/// shortcuts.
fn clip_class() -> Option<&'static Class> {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let ns_view = lookup_class(c"NSView")?;
    Some(register_once(&CLASS, ns_view, c"RuneNativeViewClip", |builder| {
        type BoolFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
        type BoolObjFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL;
        type HitFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject;
        type RetObjFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject;
        type VoidFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
        // SAFETY: ivar encoding `^v` matches `*mut ClipIvars`; method signatures match `NSView`.
        unsafe {
            let _ = builder.add_ivar::<*mut ClipIvars>(IVAR_NAME, c"^v");
            let _ = builder.add_method(
                sel!(isFlipped),
                mem::transmute::<BoolFn, Imp>(return_yes),
                BOOL_GETTER_TYPES,
            );
            let _ = builder.add_method(
                sel!(hitTest:),
                mem::transmute::<HitFn, Imp>(clip_hit_test_imp),
                c"@@:{CGPoint=dd}",
            );
            let _ = builder.add_method(
                sel!(performKeyEquivalent:),
                mem::transmute::<BoolObjFn, Imp>(clip_perform_key_equivalent_imp),
                BOOL_OBJ_TYPES,
            );
            let _ = builder.add_method(
                sel!(isAccessibilityElement),
                mem::transmute::<BoolFn, Imp>(return_no),
                BOOL_GETTER_TYPES,
            );
            let _ = builder.add_method(
                sel!(accessibilityIsIgnored),
                mem::transmute::<BoolFn, Imp>(clip_accessibility_is_ignored_imp),
                BOOL_GETTER_TYPES,
            );
            let _ = builder.add_method(
                sel!(accessibilityChildren),
                mem::transmute::<RetObjFn, Imp>(clip_accessibility_children_imp),
                c"@@:",
            );
            let _ = builder.add_method(
                sel!(accessibilityHitTest:),
                mem::transmute::<HitFn, Imp>(clip_accessibility_hit_test_imp),
                c"@@:{CGPoint=dd}",
            );
            let _ = builder.add_method(
                sel!(dealloc),
                mem::transmute::<VoidFn, Imp>(dealloc_ivars::<ClipIvars>),
                c"v@:",
            );
        }
    }))
}

/// Allocates a `RuneNativeViewClip` `NSView` on the main thread owning `ivars`.
#[doc(hidden)] pub fn alloc_clip(ivars: ClipIvars, frame: CGRect) -> Option<Retained<NSView>> {
    if !NSThread::is_main_thread() {
        return None;
    }
    alloc_view_with_ivars(clip_class()?, ivars, frame)
}

#[doc(hidden)] pub struct TabStopIvars {
    #[doc(hidden)] pub view_id: NativeViewId,
    #[doc(hidden)] pub dir: FocusDir,
    #[doc(hidden)] pub hit_enabled: Rc<Cell<bool>>,
    #[doc(hidden)] pub inbox: Rc<RefCell<Option<Weak<FocusInbox>>>>,
}

unsafe extern "C-unwind" fn tab_stop_accepts_first_responder(
    this: *mut AnyObject,
    _cmd: Sel,
) -> BOOL {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: AppKit calls `acceptsFirstResponder` on a live `RuneNativeViewTabStop`.
        unsafe { ivars_ref::<TabStopIvars>(this) }.is_some_and(|iv| iv.hit_enabled.get())
    }))
    .map_or(NO, objc_bool)
}

unsafe extern "C-unwind" fn tab_stop_become_first_responder(
    this: *mut AnyObject,
    _cmd: Sel,
) -> BOOL {
    let ok = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: AppKit calls `becomeFirstResponder` on a live `RuneNativeViewTabStop`.
        let Some(iv) = (unsafe { ivars_ref::<TabStopIvars>(this) }) else {
            return false;
        };
        if !iv.hit_enabled.get() {
            return false;
        }
        if is_guard_active() {
            return true;
        }
        let inbox = iv.inbox.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(inbox) = inbox {
            inbox.push(PlatformFocusEvent::TabbedOut { view: iv.view_id, dir: iv.dir });
        }
        true
    }))
    .unwrap_or(false);
    objc_bool(ok)
}

unsafe extern "C-unwind" fn tab_stop_hit_test(
    _this: *mut AnyObject,
    _cmd: Sel,
    _point: CGPoint,
) -> *mut AnyObject {
    ptr::null_mut()
}

unsafe extern "C-unwind" fn return_no(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    NO
}

unsafe extern "C-unwind" fn return_yes(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    YES
}

fn tab_stop_class() -> Option<&'static Class> {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let ns_view = lookup_class(c"NSView")?;
    Some(register_once(&CLASS, ns_view, TAB_STOP_CLASS_NAME, |builder| {
        type BoolFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
        type HitFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject;
        type VoidFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
        // SAFETY: ivar encoding `^v` matches `*mut TabStopIvars`; method signatures match `NSView`.
        unsafe {
            let _ = builder.add_ivar::<*mut TabStopIvars>(IVAR_NAME, c"^v");
            let accepts = mem::transmute::<BoolFn, Imp>(tab_stop_accepts_first_responder);
            let become_fr = mem::transmute::<BoolFn, Imp>(tab_stop_become_first_responder);
            let hit = mem::transmute::<HitFn, Imp>(tab_stop_hit_test);
            let no = mem::transmute::<BoolFn, Imp>(return_no);
            let yes = mem::transmute::<BoolFn, Imp>(return_yes);
            let dealloc = mem::transmute::<VoidFn, Imp>(dealloc_ivars::<TabStopIvars>);
            let _ = builder.add_method(sel!(acceptsFirstResponder), accepts, BOOL_GETTER_TYPES);
            let _ = builder.add_method(sel!(canBecomeKeyView), accepts, BOOL_GETTER_TYPES);
            let _ = builder.add_method(sel!(becomeFirstResponder), become_fr, BOOL_GETTER_TYPES);
            let _ = builder.add_method(sel!(hitTest:), hit, c"@@:{CGPoint=dd}");
            let _ = builder.add_method(sel!(isAccessibilityElement), no, BOOL_GETTER_TYPES);
            let _ = builder.add_method(sel!(accessibilityIsIgnored), yes, BOOL_GETTER_TYPES);
            let _ = builder.add_method(sel!(dealloc), dealloc, c"v@:");
        }
    }))
}

/// Allocates a zero-size, hit-test- and accessibility-transparent `RuneNativeViewTabStop` sentinel
/// `NSView` owning `ivars` (freed in `-dealloc`).
#[doc(hidden)] pub fn alloc_tab_stop(ivars: TabStopIvars, frame: CGRect) -> Option<Retained<NSView>> {
    alloc_view_with_ivars(tab_stop_class()?, ivars, frame)
}

unsafe extern "C-unwind" fn container_layout(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `RuneNativeViewContainer` inherits `NSView::layout` on the main thread.
        let view = unsafe {
            let (): () = msg_send_super![this, class!(NSView), layout];
            &*this.cast::<NSView>()
        };
        resize_subviews_to_bounds(view);
    }))
    .is_err()
    {
        eprintln!("rune: native view layout panicked");
    }
}

unsafe extern "C-unwind" fn container_set_frame_size(this: *mut AnyObject, _cmd: Sel, size: CGSize) {
    if this.is_null() {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `RuneNativeViewContainer` inherits `NSView::setFrameSize:` on the main thread.
        let view = unsafe {
            let (): () = msg_send_super![this, class!(NSView), setFrameSize: size];
            &*this.cast::<NSView>()
        };
        resize_subviews_to_bounds(view);
    }))
    .is_err()
    {
        eprintln!("rune: native view setFrameSize panicked");
    }
}

unsafe extern "C-unwind" fn container_did_add_subview(
    this: *mut AnyObject,
    _cmd: Sel,
    subview: *mut AnyObject,
) {
    if this.is_null() {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `RuneNativeViewContainer` inherits `NSView::didAddSubview:` on the main thread,
        // and AppKit passes a live `NSView *` (or null).
        let (view, child) = unsafe {
            let (): () = msg_send_super![this, class!(NSView), didAddSubview: subview];
            (&*this.cast::<NSView>(), subview.as_ref())
        };
        if let Some(child) = child.and_then(downcast_view) {
            let bounds = view.bounds();
            child.set_autoresizing_mask(AUTORESIZE_WIDTH_HEIGHT);
            if !cg_rect_eq(child.frame(), bounds) {
                child.set_frame(bounds);
            }
        }
        link_key_views_for_container(view);
    }))
    .is_err()
    {
        eprintln!("rune: native view didAddSubview panicked");
    }
}

unsafe extern "C-unwind" fn container_hit_test(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `RuneNativeViewContainer` inherits `NSView::hitTest:` on the main thread.
        let hit: *mut AnyObject = unsafe { msg_send_super![this, class!(NSView), hitTest: point] };
        if hit == this { ptr::null_mut() } else { hit }
    }))
    .unwrap_or(ptr::null_mut())
}

fn container_class() -> Option<&'static Class> {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let ns_view = lookup_class(c"NSView")?;
    Some(register_once(&CLASS, ns_view, c"RuneNativeViewContainer", |builder| {
        type BoolFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
        type VoidFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
        type SizeFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, CGSize);
        type ObjFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
        type HitFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject;
        // SAFETY: selector signatures match `NSView`'s Objective-C ABI contracts.
        unsafe {
            let _ = builder.add_method(
                sel!(isFlipped),
                mem::transmute::<BoolFn, Imp>(return_yes),
                BOOL_GETTER_TYPES,
            );
            let _ = builder.add_method(
                sel!(layout),
                mem::transmute::<VoidFn, Imp>(container_layout),
                c"v@:",
            );
            let _ = builder.add_method(
                sel!(setFrameSize:),
                mem::transmute::<SizeFn, Imp>(container_set_frame_size),
                c"v@:{CGSize=dd}",
            );
            let _ = builder.add_method(
                sel!(didAddSubview:),
                mem::transmute::<ObjFn, Imp>(container_did_add_subview),
                c"v@:@",
            );
            let _ = builder.add_method(
                sel!(hitTest:),
                mem::transmute::<HitFn, Imp>(container_hit_test),
                c"@@:{CGPoint=dd}",
            );
        }
    }))
}

/// Allocates an empty flipped `RuneNativeViewContainer` `NSView` handed to application code via
/// `HasWindowHandle`.
#[doc(hidden)] pub fn alloc_container(frame: CGRect) -> Option<Retained<NSView>> {
    let cls = container_class()?;
    // SAFETY: `cls` is a registered `NSView` subclass; `alloc` + `initWithFrame:` returns `+1`.
    unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut NSView = msg_send![alloc, initWithFrame: frame];
        Retained::from_retained(raw)
    }
}

/// Balanced `CATransaction` guard with implicit animations disabled (`setDisableActions: YES`).
#[doc(hidden)] pub struct Transaction(Option<&'static Class>);

impl Transaction {
    #[doc(hidden)] pub fn begin() -> Self {
        let class = lookup_class(c"CATransaction");
        if let Some(t) = class {
            // SAFETY: main-thread `CATransaction` class methods, balanced by `commit` / `Drop`.
            unsafe {
                let (): () = msg_send![t, begin];
                let (): () = msg_send![t, setDisableActions: YES];
            }
        }
        Self(class)
    }

    #[doc(hidden)] pub fn commit(&mut self) {
        if let Some(t) = self.0.take() {
            // SAFETY: closes the `CATransaction` opened by `begin`.
            unsafe {
                let (): () = msg_send![t, commit];
            }
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.commit();
    }
}

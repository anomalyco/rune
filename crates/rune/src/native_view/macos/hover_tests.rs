//! Live macOS AppKit tests proving `WinitWindow::sendEvent:` forwarding (paired with
//! `NSTrackingArea(MouseMoved | ActiveAlways | InVisibleRect)`) keeps delivering `mouseMoved:`
//! to the root content view while an embedded child `NSView` (such as `WKWebView` or
//! `NSTextField`) holds first responder and swallows `mouseMoved:`.
//!
//! Runs on the process's real main thread via [`crate::testing::on_main`] against offscreen
//! `NSWindow`s (`defer: true`) without opening any visible GUI window.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::CStr;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::Rc;
use std::sync::OnceLock;

use rune_objc::app_kit::{
    NSApplication, NSBackingStoreType, NSEvent, NSEventModifierFlags, NSEventType, NSResponder,
    NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow, NSWindowStyleMask,
};
use rune_objc::foundation::NSArray;
use rune_objc::{
    AnyObject, BOOL, CGPoint, CGRect, CGSize, Class, Imp, NSPoint, NSRect, NSSize, Retained, Sel,
    YES, class, from_objc_bool, ivar_ptr_mut, msg_send, msg_send_super, register_once, sel,
};

const IVAR_NAME: &CStr = c"_rune_ivars";

#[cfg(target_arch = "aarch64")]
const BOOL_GETTER_TYPES: &CStr = c"B@:";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_GETTER_TYPES: &CStr = c"c@:";

struct HoverRootIvars {
    mouse_moved_calls: Cell<usize>,
    last_location: Cell<Option<(u64, u64)>>,
}

impl HoverRootIvars {
    /// Mirrors `WinitView::mouse_motion_if_changed`: delivers a move only when the window-space
    /// pointer coordinate actually changed since the last recorded move.
    fn mouse_motion_if_changed(&self, event: &NSEvent) {
        let loc = event.location_in_window();
        let key = (loc.x.to_bits(), loc.y.to_bits());
        if self.last_location.get() == Some(key) {
            return;
        }
        self.last_location.set(Some(key));
        self.mouse_moved_calls.set(self.mouse_moved_calls.get() + 1);
    }
}

unsafe fn read_ivar<'a, T>(this: *mut AnyObject) -> Option<&'a T> {
    // SAFETY: `this` is a live test view owning a `Box<T>` pointer in `_rune_ivars` until dealloc.
    let slot = unsafe { ivar_ptr_mut::<*mut T>(this, IVAR_NAME) }?;
    // SAFETY: reading aligned pointer-sized ivar initialized at allocation.
    let raw = unsafe { ptr::read(slot) };
    // SAFETY: non-null pointer remains live until dealloc.
    unsafe { raw.as_ref() }
}

unsafe extern "C-unwind" fn dealloc_boxed_ivar<T>(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: swaps `_rune_ivars` to null before dropping `Box<T>`, then chains to `NSView::dealloc`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut T>(this, IVAR_NAME) {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(raw)))));
            }
        }
        let (): () = msg_send_super![this, class!(NSView), dealloc];
    }
}

unsafe extern "C-unwind" fn return_yes(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    YES
}

unsafe extern "C-unwind" fn hover_root_mouse_moved(
    this: *mut AnyObject,
    _cmd: Sel,
    event: *mut NSEvent,
) {
    // SAFETY: AppKit delivers a live `NSEvent` to our live `RuneNativeViewHoverRoot`.
    let (ivars, event) = unsafe { (read_ivar::<Rc<HoverRootIvars>>(this), event.as_ref()) };
    if let (Some(ivars), Some(event)) = (ivars, event) {
        let loc = event.location_in_window();
        ivars.last_location.set(Some((loc.x.to_bits(), loc.y.to_bits())));
        ivars.mouse_moved_calls.set(ivars.mouse_moved_calls.get() + 1);
    }
}

/// Offscreen root content `NSView` standing in for `WinitView` that counts `mouseMoved:` calls.
fn hover_root_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    register_once(&CLASS, class!(NSView), c"RuneNativeViewHoverRoot", |b| {
        type BoolFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
        type EventFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSEvent);
        type VoidFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
        // SAFETY: ivar and selector encodings match `NSView`.
        unsafe {
            let _ = b.add_ivar::<*mut Rc<HoverRootIvars>>(IVAR_NAME, c"^v");
            let _ = b.add_method(
                sel!(acceptsFirstResponder),
                mem::transmute::<BoolFn, Imp>(return_yes),
                BOOL_GETTER_TYPES,
            );
            let _ = b.add_method(
                sel!(mouseMoved:),
                mem::transmute::<EventFn, Imp>(hover_root_mouse_moved),
                c"v@:@",
            );
            let _ = b.add_method(
                sel!(dealloc),
                mem::transmute::<VoidFn, Imp>(dealloc_boxed_ivar::<Rc<HoverRootIvars>>),
                c"v@:",
            );
        }
    })
}

unsafe extern "C-unwind" fn hover_window_send_event(
    this: *mut AnyObject,
    _cmd: Sel,
    event: *mut NSEvent,
) {
    if this.is_null() || event.is_null() {
        return;
    }
    // SAFETY: `this` is a live main-thread `NSWindow` subclass forwarding `sendEvent:` to super.
    let (window, event) = unsafe {
        let (): () = msg_send_super![this, class!(NSWindow), sendEvent: event];
        (&*this.cast::<NSWindow>(), &*event)
    };
    if event.event_type() == NSEventType::MouseMoved
        && let Some(content_view) = window.content_view()
    {
        // SAFETY: `content_view` is a live `NSView`; checks `RuneNativeViewHoverRoot` membership.
        let is_root: BOOL = unsafe {
            msg_send![&content_view, isKindOfClass: ptr::from_ref(hover_root_class())]
        };
        if from_objc_bool(is_root) {
            // SAFETY: verified `content_view` is a `RuneNativeViewHoverRoot`.
            let root_ivars =
                unsafe { read_ivar::<Rc<HoverRootIvars>>(content_view.as_objc_ptr()) };
            if let Some(root_ivars) = root_ivars {
                let is_first_responder = window.first_responder().is_some_and(|responder| {
                    ptr::eq(responder.as_ptr(), content_view.as_ptr().cast::<NSResponder>())
                });
                if !is_first_responder {
                    root_ivars.mouse_motion_if_changed(event);
                }
            }
        }
    }
}

/// Offscreen `NSWindow` subclass mirroring `WinitWindow::sendEvent:` subview `MouseMoved`
/// forwarding so hover updates still reach the root content view when a child view is first responder.
fn hover_window_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    register_once(&CLASS, class!(NSWindow), c"RuneNativeViewHoverWindow", |b| {
        type EventFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSEvent);
        // SAFETY: selector encoding matches `-[NSWindow sendEvent:]`.
        unsafe {
            let _ = b.add_method(
                sel!(sendEvent:),
                mem::transmute::<EventFn, Imp>(hover_window_send_event),
                c"v@:@",
            );
        }
    })
}

struct SwallowingChildIvars {
    mouse_moved_calls: Cell<usize>,
}

unsafe extern "C-unwind" fn swallowing_child_mouse_moved(
    this: *mut AnyObject,
    _cmd: Sel,
    _event: *mut NSEvent,
) {
    // SAFETY: AppKit invokes `mouseMoved:` on our live `RuneNativeViewHoverSwallowingChild`.
    if let Some(ivars) = unsafe { read_ivar::<Rc<SwallowingChildIvars>>(this) } {
        ivars.mouse_moved_calls.set(ivars.mouse_moved_calls.get() + 1);
    }
}

/// Child `NSView` that accepts first responder and swallows `mouseMoved:` without forwarding
/// up the responder chain, matching embedded AppKit controls such as `WKWebView` / `NSTextView`.
fn swallowing_child_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    register_once(&CLASS, class!(NSView), c"RuneNativeViewHoverSwallowingChild", |b| {
        type BoolFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
        type EventFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSEvent);
        type VoidFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel);
        // SAFETY: ivar and selector encodings match `NSView`.
        unsafe {
            let _ = b.add_ivar::<*mut Rc<SwallowingChildIvars>>(IVAR_NAME, c"^v");
            let _ = b.add_method(
                sel!(acceptsFirstResponder),
                mem::transmute::<BoolFn, Imp>(return_yes),
                BOOL_GETTER_TYPES,
            );
            let _ = b.add_method(
                sel!(mouseMoved:),
                mem::transmute::<EventFn, Imp>(swallowing_child_mouse_moved),
                c"v@:@",
            );
            let _ = b.add_method(
                sel!(dealloc),
                mem::transmute::<VoidFn, Imp>(dealloc_boxed_ivar::<Rc<SwallowingChildIvars>>),
                c"v@:",
            );
        }
    })
}

fn alloc_view_with_ivar<T>(cls: &'static Class, ivars: T, frame: CGRect) -> Retained<NSView> {
    // SAFETY: caller is on the main thread; `cls` is an `NSView` subclass with `_rune_ivars`.
    unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        assert!(!alloc.is_null(), "NSView alloc returned nil");
        let slot = ivar_ptr_mut::<*mut T>(alloc, IVAR_NAME).expect("missing _rune_ivars");
        ptr::write(slot, Box::into_raw(Box::new(ivars)));
        let raw: *mut NSView = msg_send![alloc, initWithFrame: frame];
        Retained::from_retained(raw).expect("NSView initWithFrame: returned nil")
    }
}

fn make_root_view(frame: CGRect) -> (Retained<NSView>, Rc<HoverRootIvars>) {
    let state = Rc::new(HoverRootIvars {
        mouse_moved_calls: Cell::new(0),
        last_location: Cell::new(None),
    });
    let view = alloc_view_with_ivar(hover_root_class(), Rc::clone(&state), frame);
    (view, state)
}

fn make_swallowing_child(frame: CGRect) -> (Retained<NSView>, Rc<SwallowingChildIvars>) {
    let state = Rc::new(SwallowingChildIvars { mouse_moved_calls: Cell::new(0) });
    let view = alloc_view_with_ivar(swallowing_child_class(), Rc::clone(&state), frame);
    (view, state)
}

fn first_responder_ptr(window: &NSWindow) -> Option<*const NSResponder> {
    window.first_responder().map(|r| r.as_ptr().cast_const())
}

struct HoverWindow {
    window: Retained<NSWindow>,
    root: Retained<NSView>,
    root_state: Rc<HoverRootIvars>,
    child: Retained<NSView>,
    child_state: Rc<SwallowingChildIvars>,
}

impl HoverWindow {
    fn new(forward_from_send_event: bool) -> Self {
        // SAFETY: invoked on AppKit's real main thread via `crate::testing::on_main`.
        let _app = unsafe { NSApplication::shared_application() };
        let bounds = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 320.0, height: 240.0 },
        };
        let (root, root_state) = make_root_view(bounds);
        if forward_from_send_event {
            let options = NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            let zero = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
            // SAFETY: main-thread `NSTrackingArea` owned by `root` for this window's lifetime.
            let area = unsafe { NSTrackingArea::with_rect(zero, options, Some(root.as_any_object())) };
            root.add_tracking_area(&area);
        }

        let (child, child_state) = make_swallowing_child(CGRect {
            origin: CGPoint { x: 20.0, y: 20.0 },
            size: CGSize { width: 120.0, height: 80.0 },
        });
        root.add_subview(&child);

        let window: Retained<NSWindow> = if forward_from_send_event {
            // SAFETY: `defer: true` creates an offscreen window without ordering it front;
            // `set_released_when_closed(false)` prevents double-release when `Retained` drops.
            unsafe {
                let alloc: *mut AnyObject = msg_send![hover_window_class(), alloc];
                let raw: *mut NSWindow = msg_send![
                    alloc,
                    initWithContentRect: bounds,
                    styleMask: NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                    backing: NSBackingStoreType::Buffered,
                    defer: YES,
                ];
                let win = Retained::from_retained(raw).expect("init RuneNativeViewHoverWindow");
                win.set_released_when_closed(false);
                win
            }
        } else {
            // SAFETY: `defer: true` creates an offscreen window on the main thread;
            // `init_with_content_rect` disables `releasedWhenClosed`.
            unsafe {
                NSWindow::init_with_content_rect(
                    bounds,
                    NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                    NSBackingStoreType::Buffered,
                    true,
                )
            }
        };
        window.set_accepts_mouse_moved_events(true);
        window.set_content_view(Some(&root));
        // SAFETY: main-thread `NSView::updateTrackingAreas` on our live root view.
        unsafe {
            let (): () = msg_send![&root, updateTrackingAreas];
        }
        let child_resp: &NSResponder = &child;
        assert!(
            window.make_first_responder(Some(child_resp)),
            "SwallowingChildView must become window firstResponder",
        );
        assert_eq!(first_responder_ptr(&window), Some(ptr::from_ref(child_resp)));
        Self { window, root, root_state, child, child_state }
    }

    fn send_mouse_moved(&self, x: f64, y: f64) {
        // SAFETY: main-thread synthetic `NSEvent` factory returning a `+0` autoreleased event.
        let event = unsafe {
            let raw: *mut NSEvent = msg_send![
                class!(NSEvent),
                mouseEventWithType: NSEventType::MouseMoved,
                location: NSPoint::new(x, y),
                modifierFlags: NSEventModifierFlags::empty(),
                timestamp: 0.0_f64,
                windowNumber: self.window.window_number(),
                context: ptr::null::<AnyObject>(),
                eventNumber: 0_isize,
                clickCount: 0_isize,
                pressure: 0.0_f32,
            ];
            Retained::retain_raw(raw).expect("synthetic MouseMoved NSEvent")
        };
        // SAFETY: `self.window` and `event` are live on the main thread.
        unsafe {
            let (): () = msg_send![&self.window, sendEvent: event.as_ptr()];
        }
    }
}

impl Drop for HoverWindow {
    fn drop(&mut self) {
        self.window.close();
    }
}

#[test]
fn root_view_receives_mouse_moved_while_swallowing_child_is_first_responder() {
    crate::testing::on_main();
}

// TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
fn root_view_receives_mouse_moved_while_swallowing_child_is_first_responder_on_main(
    _mtm: objc2::MainThreadMarker,
) {
    // Control: on a plain NSWindow, AppKit routes mouseMoved: only to the firstResponder
    // (SwallowingChildView), so the root view receives 0 calls.
    let plain = HoverWindow::new(false);
    let plain_child_resp: &NSResponder = &plain.child;
    plain.send_mouse_moved(200.0, 180.0);
    assert_eq!(first_responder_ptr(&plain.window), Some(ptr::from_ref(plain_child_resp)));
    assert_eq!(plain.child_state.mouse_moved_calls.get(), 1);
    assert_eq!(
        plain.root_state.mouse_moved_calls.get(),
        0,
        "plain NSWindow lets a swallowing child firstResponder starve the root view of mouseMoved:",
    );
    drop(plain);

    // Fix: RuneNativeViewHoverWindow (mirroring WinitWindow::sendEvent:) forwards subview
    // MouseMoved events to the root view with location deduplication while SwallowingChildView
    // stays firstResponder on an offscreen defer: true window.
    let tracked = HoverWindow::new(true);
    let tracked_child_resp: &NSResponder = &tracked.child;
    // SAFETY: reads `trackingAreas` and `options` on live main-thread `NSView` / `NSTrackingArea`.
    let (area_count, area_options): (usize, NSTrackingAreaOptions) = unsafe {
        let raw: *mut NSArray = msg_send![&tracked.root, trackingAreas];
        let areas = Retained::retain_raw(raw).expect("trackingAreas");
        let first = areas.object_at_index(0).expect("tracking area 0");
        (areas.count(), msg_send![&first, options])
    };
    assert_eq!(area_count, 1);
    assert_eq!(
        area_options,
        NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect,
    );

    tracked.send_mouse_moved(200.0, 180.0);
    assert_eq!(
        first_responder_ptr(&tracked.window),
        Some(ptr::from_ref(tracked_child_resp)),
        "SwallowingChildView must remain firstResponder",
    );
    assert_eq!(tracked.child_state.mouse_moved_calls.get(), 1);
    assert_eq!(
        tracked.root_state.mouse_moved_calls.get(),
        1,
        "RuneNativeViewHoverWindow must deliver mouseMoved: to root while SwallowingChildView is firstResponder",
    );

    // Duplicate MouseMoved at the same window coordinate is deduplicated.
    tracked.send_mouse_moved(200.0, 180.0);
    assert_eq!(tracked.child_state.mouse_moved_calls.get(), 2);
    assert_eq!(
        tracked.root_state.mouse_moved_calls.get(),
        1,
        "identical MouseMoved location must be deduplicated by mouse_motion_if_changed",
    );

    // Moving to a new point delivers the next update while keeping SwallowingChildView focused.
    tracked.send_mouse_moved(215.0, 190.0);
    assert_eq!(
        first_responder_ptr(&tracked.window),
        Some(ptr::from_ref(tracked_child_resp)),
        "SwallowingChildView must still remain firstResponder",
    );
    assert_eq!(tracked.child_state.mouse_moved_calls.get(), 3);
    assert_eq!(
        tracked.root_state.mouse_moved_calls.get(),
        2,
        "moving to a new location must deliver a second mouseMoved: to root",
    );
}

crate::testing::register_main_thread_tests! {
    root_view_receives_mouse_moved_while_swallowing_child_is_first_responder
        => root_view_receives_mouse_moved_while_swallowing_child_is_first_responder_on_main,
}

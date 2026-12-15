//! Live macOS AppKit tests proving `WinitWindow::sendEvent:` forwarding (paired with
//! `NSTrackingArea(MouseMoved | ActiveAlways | InVisibleRect)`) keeps delivering `mouseMoved:`
//! to the root content view while an embedded child `NSView` (such as `WKWebView` or
//! `NSTextField`) holds first responder and swallows `mouseMoved:`.
//!
//! Runs on the process's real main thread via [`crate::testing::on_main`] against offscreen
//! `NSWindow`s (`defer: true`) without opening any visible GUI window.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr;

use objc2::rc::Retained;
use objc2::{AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSEvent, NSEventModifierFlags, NSEventType, NSResponder,
    NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize};

struct HoverRootIvars {
    mouse_moved_calls: Cell<usize>,
    last_location: Cell<Option<(u64, u64)>>,
}

objc2::define_class!(
    /// Offscreen root content `NSView` standing in for `WinitView` that counts `mouseMoved:` calls.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewHoverRoot"]
    #[ivars = HoverRootIvars]
    struct HoverRootView;

    impl HoverRootView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let loc = event.locationInWindow();
            self.ivars().last_location.set(Some((loc.x.to_bits(), loc.y.to_bits())));
            self.ivars().mouse_moved_calls.set(self.ivars().mouse_moved_calls.get() + 1);
        }
    }
);

impl HoverRootView {
    /// Mirrors `WinitView::mouse_motion_if_changed`: delivers a move only when the window-space
    /// pointer coordinate actually changed since the last recorded move.
    fn mouse_motion_if_changed(&self, event: &NSEvent) {
        let loc = event.locationInWindow();
        let key = (loc.x.to_bits(), loc.y.to_bits());
        if self.ivars().last_location.get() == Some(key) {
            return;
        }
        self.ivars().last_location.set(Some(key));
        self.ivars().mouse_moved_calls.set(self.ivars().mouse_moved_calls.get() + 1);
    }
}

objc2::define_class!(
    /// Offscreen `NSWindow` subclass mirroring `WinitWindow::sendEvent:` subview `MouseMoved`
    /// forwarding so hover updates still reach the root content view when a child view is first responder.
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneNativeViewHoverWindow"]
    struct RuneNativeViewHoverWindow;

    impl RuneNativeViewHoverWindow {
        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            // SAFETY: `self` is a live main-thread `NSWindow` subclass forwarding `sendEvent:` to super.
            let _: () = unsafe { msg_send![super(self), sendEvent: event] };
            if event.r#type() == NSEventType::MouseMoved
                && let Some(content_view) = self.contentView()
                && let Some(root_view) = content_view.downcast_ref::<HoverRootView>()
            {
                let is_first_responder = self.firstResponder().is_some_and(|responder| {
                    ptr::eq(
                        Retained::as_ptr(&responder),
                        Retained::as_ptr(&content_view).cast::<NSResponder>(),
                    )
                });
                if !is_first_responder {
                    root_view.mouse_motion_if_changed(event);
                }
            }
        }
    }
);

struct SwallowingChildIvars {
    mouse_moved_calls: Cell<usize>,
}

objc2::define_class!(
    /// Child `NSView` that accepts first responder and swallows `mouseMoved:` without forwarding
    /// up the responder chain, matching embedded AppKit controls such as `WKWebView` / `NSTextView`.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewHoverSwallowingChild"]
    #[ivars = SwallowingChildIvars]
    struct SwallowingChildView;

    impl SwallowingChildView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, _event: &NSEvent) {
            self.ivars().mouse_moved_calls.set(self.ivars().mouse_moved_calls.get() + 1);
        }
    }
);

fn make_root_view(mtm: MainThreadMarker, frame: CGRect) -> Retained<HoverRootView> {
    // SAFETY: `mtm` proves AppKit main thread; `initWithFrame:` immediately follows `set_ivars`.
    unsafe {
        msg_send![
            super(mtm.alloc::<HoverRootView>().set_ivars(HoverRootIvars {
                mouse_moved_calls: Cell::new(0),
                last_location: Cell::new(None),
            })),
            initWithFrame: frame
        ]
    }
}

fn make_swallowing_child(mtm: MainThreadMarker, frame: CGRect) -> Retained<SwallowingChildView> {
    // SAFETY: `mtm` proves AppKit main thread; `initWithFrame:` immediately follows `set_ivars`.
    unsafe {
        msg_send![
            super(mtm.alloc::<SwallowingChildView>().set_ivars(SwallowingChildIvars {
                mouse_moved_calls: Cell::new(0),
            })),
            initWithFrame: frame
        ]
    }
}

fn first_responder_ptr(window: &NSWindow) -> Option<*const NSResponder> {
    window.firstResponder().map(|r| Retained::as_ptr(&r))
}

struct HoverWindow {
    window: Retained<NSWindow>,
    root: Retained<HoverRootView>,
    child: Retained<SwallowingChildView>,
}

impl HoverWindow {
    fn new(mtm: MainThreadMarker, forward_from_send_event: bool) -> Self {
        let _app = NSApplication::sharedApplication(mtm);
        let bounds = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 320.0, height: 240.0 },
        };
        let root = make_root_view(mtm, bounds);
        if forward_from_send_event {
            let options = NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            let zero = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
            // SAFETY: main-thread `NSTrackingArea` owned by `root` for this window's lifetime.
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    zero,
                    options,
                    Some(root.as_super().as_super().as_super().as_super()),
                    None,
                )
            };
            root.as_super().addTrackingArea(&area);
        }

        let child = make_swallowing_child(
            mtm,
            CGRect {
                origin: CGPoint { x: 20.0, y: 20.0 },
                size: CGSize { width: 120.0, height: 80.0 },
            },
        );
        root.as_super().addSubview(child.as_super());

        // SAFETY: `defer: true` creates an offscreen window without ordering it front;
        // `setReleasedWhenClosed(false)` prevents double-release when `Retained` drops.
        let window: Retained<NSWindow> = if forward_from_send_event {
            unsafe {
                let win: Option<Retained<RuneNativeViewHoverWindow>> = msg_send![
                    super(mtm.alloc::<RuneNativeViewHoverWindow>().set_ivars(())),
                    initWithContentRect: bounds,
                    styleMask: NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                    backing: NSBackingStoreType::Buffered,
                    defer: true,
                ];
                let win = win.expect("init RuneNativeViewHoverWindow");
                win.setReleasedWhenClosed(false);
                Retained::into_super(win)
            }
        } else {
            unsafe {
                let win = NSWindow::initWithContentRect_styleMask_backing_defer(
                    mtm.alloc(),
                    bounds,
                    NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                    NSBackingStoreType::Buffered,
                    true,
                );
                win.setReleasedWhenClosed(false);
                win
            }
        };
        window.setAcceptsMouseMovedEvents(true);
        window.setContentView(Some(root.as_super()));
        root.as_super().updateTrackingAreas();
        assert!(
            window.makeFirstResponder(Some(child.as_super().as_super())),
            "SwallowingChildView must become window firstResponder",
        );
        assert_eq!(
            first_responder_ptr(&window),
            Some(ptr::from_ref(child.as_super().as_super())),
        );
        Self { window, root, child }
    }

    fn send_mouse_moved(&self, x: f64, y: f64) {
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::MouseMoved,
            NSPoint::new(x, y),
            NSEventModifierFlags::empty(),
            0.0,
            self.window.windowNumber(),
            None,
            0,
            0,
            0.0,
        )
        .expect("synthetic MouseMoved NSEvent");
        self.window.sendEvent(&event);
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

fn root_view_receives_mouse_moved_while_swallowing_child_is_first_responder_on_main(
    mtm: MainThreadMarker,
) {
    // Control: on a plain NSWindow, AppKit routes mouseMoved: only to the firstResponder
    // (SwallowingChildView), so the root view receives 0 calls.
    let plain = HoverWindow::new(mtm, false);
    plain.send_mouse_moved(200.0, 180.0);
    assert_eq!(
        first_responder_ptr(&plain.window),
        Some(ptr::from_ref(plain.child.as_super().as_super())),
    );
    assert_eq!(plain.child.ivars().mouse_moved_calls.get(), 1);
    assert_eq!(
        plain.root.ivars().mouse_moved_calls.get(),
        0,
        "plain NSWindow lets a swallowing child firstResponder starve the root view of mouseMoved:",
    );
    drop(plain);

    // Fix: RuneNativeViewHoverWindow (mirroring WinitWindow::sendEvent:) forwards subview
    // MouseMoved events to the root view with location deduplication while SwallowingChildView
    // stays firstResponder on an offscreen defer: true window.
    let tracked = HoverWindow::new(mtm, true);
    let areas = tracked.root.as_super().trackingAreas();
    assert_eq!(areas.count(), 1);
    assert_eq!(
        areas.objectAtIndex(0).options(),
        NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect,
    );

    tracked.send_mouse_moved(200.0, 180.0);
    assert_eq!(
        first_responder_ptr(&tracked.window),
        Some(ptr::from_ref(tracked.child.as_super().as_super())),
        "SwallowingChildView must remain firstResponder",
    );
    assert_eq!(tracked.child.ivars().mouse_moved_calls.get(), 1);
    assert_eq!(
        tracked.root.ivars().mouse_moved_calls.get(),
        1,
        "RuneNativeViewHoverWindow must deliver mouseMoved: to root while SwallowingChildView is firstResponder",
    );

    // Duplicate MouseMoved at the same window coordinate is deduplicated.
    tracked.send_mouse_moved(200.0, 180.0);
    assert_eq!(tracked.child.ivars().mouse_moved_calls.get(), 2);
    assert_eq!(
        tracked.root.ivars().mouse_moved_calls.get(),
        1,
        "identical MouseMoved location must be deduplicated by mouse_motion_if_changed",
    );

    // Moving to a new point delivers the next update while keeping SwallowingChildView focused.
    tracked.send_mouse_moved(215.0, 190.0);
    assert_eq!(
        first_responder_ptr(&tracked.window),
        Some(ptr::from_ref(tracked.child.as_super().as_super())),
        "SwallowingChildView must still remain firstResponder",
    );
    assert_eq!(tracked.child.ivars().mouse_moved_calls.get(), 3);
    assert_eq!(
        tracked.root.ivars().mouse_moved_calls.get(),
        2,
        "moving to a new location must deliver a second mouseMoved: to root",
    );
}

crate::testing::register_main_thread_tests! {
    root_view_receives_mouse_moved_while_swallowing_child_is_first_responder
        => root_view_receives_mouse_moved_while_swallowing_child_is_first_responder_on_main,
}

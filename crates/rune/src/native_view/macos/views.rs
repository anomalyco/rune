//! Objective-C `NSView` subclasses and `CATransaction` guard for macOS native view hosting.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::{Rc, Weak};

use objc2::runtime::{AnyClass, AnyObject};
use objc2::{DefinedClass, define_class, msg_send};
use objc2_app_kit::{NSResponder, NSView};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSObject;

use super::super::NativeViewId;
use super::super::focus::{FocusDir, FocusInbox, PlatformFocusEvent};
use super::focus::{is_guard_active, link_key_views_for_container};
use super::watch::FirstResponderWatch;

/// Objective-C class name for Rune's zero-size key-view exit sentinel views.
pub(super) const TAB_STOP_CLASS_NAME: &CStr = c"RuneNativeViewTabStop";

/// `NSViewWidthSizable (1 << 1) | NSViewHeightSizable (1 << 4)`.
pub(super) const AUTORESIZE_WIDTH_HEIGHT: usize = 18;

#[inline]
pub(super) fn cg_rect(r: [f64; 4]) -> CGRect {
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
    let Some(array) = AnyClass::get(c"NSArray") else {
        return ptr::null_mut();
    };
    // SAFETY: `+[NSArray array]` returns an autoreleased empty `NSArray`.
    unsafe { msg_send![array, array] }
}

/// Resizes every direct subview of `container` to fill `container.bounds`.
pub(super) unsafe fn resize_subviews_to_bounds(container: &NSView) {
    // SAFETY: caller guarantees main thread and a live `NSView`.
    unsafe {
        let bounds: CGRect = msg_send![container, bounds];
        let subviews: *mut AnyObject = msg_send![container, subviews];
        let Some(subviews) = subviews.as_ref() else {
            return;
        };
        let count: usize = msg_send![subviews, count];
        for i in 0..count {
            let child: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
            if let Some(child) = child.as_ref() {
                let cur: CGRect = msg_send![child, frame];
                if !cg_rect_eq(cur, bounds) {
                    let _: () = msg_send![child, setFrame: bounds];
                }
            }
        }
    }
}

pub(super) struct HostIvars {
    pub(super) watch: Weak<RefCell<Option<FirstResponderWatch>>>,
}

define_class!(
    /// Transparent, flipped overlay host added above `CAMetalLayer`. Passes clicks on empty areas
    /// straight through to winit's content view and detaches the window KVO observer before
    /// moving off an `NSWindow`.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewHost"]
    #[ivars = HostIvars]
    pub(super) struct HostView;

    impl HostView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(viewWillMoveToWindow:))]
        fn view_will_move_to_window(&self, new_window: *mut AnyObject) {
            drop(catch_unwind(AssertUnwindSafe(|| {
                if let Some(watch) = self.ivars().watch.upgrade()
                    && let Ok(mut slot) = watch.try_borrow_mut()
                {
                    let keep = slot
                        .as_ref()
                        .is_some_and(|w| !new_window.is_null() && w.watches_ptr(new_window));
                    if !keep {
                        *slot = None;
                    }
                }
                // SAFETY: `HostView` inherits `NSView::viewWillMoveToWindow:` on the main thread.
                unsafe {
                    let _: () = msg_send![super(self), viewWillMoveToWindow: new_window];
                }
            })));
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: CGPoint) -> *mut AnyObject {
            catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: `HostView` inherits `NSView::hitTest:` on the main thread.
                let hit: *mut AnyObject = unsafe { msg_send![super(self), hitTest: point] };
                let self_ptr = (self as *const Self).cast::<AnyObject>().cast_mut();
                if hit == self_ptr { ptr::null_mut() } else { hit }
            }))
            .unwrap_or(ptr::null_mut())
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            false
        }
    }
);

pub(super) struct TabStopIvars {
    pub(super) view_id: NativeViewId,
    pub(super) dir: FocusDir,
    pub(super) hit_enabled: Rc<Cell<bool>>,
    pub(super) inbox: Rc<RefCell<Option<Weak<FocusInbox>>>>,
}

define_class!(
    /// Zero-size, hit-test- and accessibility-transparent sentinel `NSView` linked before and
    /// after a hosted container's key views to capture `Tab` / `Shift+Tab` exits back to Rune.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewTabStop"]
    #[ivars = TabStopIvars]
    pub(super) struct TabStopView;

    impl TabStopView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            catch_unwind(AssertUnwindSafe(|| self.ivars().hit_enabled.get())).unwrap_or(false)
        }

        #[unsafe(method(canBecomeKeyView))]
        fn can_become_key_view(&self) -> bool {
            catch_unwind(AssertUnwindSafe(|| self.ivars().hit_enabled.get())).unwrap_or(false)
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            catch_unwind(AssertUnwindSafe(|| {
                if !self.ivars().hit_enabled.get() {
                    return false;
                }
                if is_guard_active() {
                    return true;
                }
                let inbox = self
                    .ivars()
                    .inbox
                    .borrow()
                    .as_ref()
                    .and_then(Weak::upgrade);
                if let Some(inbox) = inbox {
                    inbox.push(PlatformFocusEvent::TabbedOut {
                        view: self.ivars().view_id,
                        dir: self.ivars().dir,
                    });
                }
                true
            }))
            .unwrap_or(false)
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: CGPoint) -> *mut AnyObject {
            ptr::null_mut()
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            false
        }

        #[unsafe(method(accessibilityIsIgnored))]
        fn accessibility_is_ignored(&self) -> bool {
            true
        }
    }
);

pub(super) struct ClipIvars {
    pub(super) hit_enabled: Rc<Cell<bool>>,
}

define_class!(
    /// Per-slot outer clipping wrapper. Clips the inner container to the visible intersection of
    /// ancestor clips and window bounds, and disables hit testing & VoiceOver while `El::inert`.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewClip"]
    #[ivars = ClipIvars]
    pub(super) struct ClipView;

    impl ClipView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: CGPoint) -> *mut AnyObject {
            catch_unwind(AssertUnwindSafe(|| {
                if !self.ivars().hit_enabled.get() {
                    return ptr::null_mut();
                }
                // SAFETY: `ClipView` inherits `NSView::isHidden` and `hitTest:` on main thread.
                unsafe {
                    let hidden: bool = msg_send![self, isHidden];
                    if hidden {
                        return ptr::null_mut();
                    }
                    let hit: *mut AnyObject = msg_send![super(self), hitTest: point];
                    let self_ptr = (self as *const Self).cast::<AnyObject>().cast_mut();
                    if hit == self_ptr { ptr::null_mut() } else { hit }
                }
            }))
            .unwrap_or(ptr::null_mut())
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            false
        }

        #[unsafe(method(accessibilityIsIgnored))]
        fn accessibility_is_ignored(&self) -> bool {
            !self.ivars().hit_enabled.get()
        }

        #[unsafe(method(accessibilityChildren))]
        fn accessibility_children(&self) -> *mut AnyObject {
            catch_unwind(AssertUnwindSafe(|| {
                if !self.ivars().hit_enabled.get() {
                    return empty_ns_array();
                }
                // SAFETY: `ClipView` inherits `NSAccessibility`'s `accessibilityChildren`.
                unsafe { msg_send![super(self), accessibilityChildren] }
            }))
            .unwrap_or_else(|_| empty_ns_array())
        }

        #[unsafe(method(accessibilityHitTest:))]
        fn accessibility_hit_test(&self, point: CGPoint) -> *mut AnyObject {
            catch_unwind(AssertUnwindSafe(|| {
                if !self.ivars().hit_enabled.get() {
                    return ptr::null_mut();
                }
                // SAFETY: `ClipView` inherits `NSAccessibility`'s `accessibilityHitTest:`.
                unsafe { msg_send![super(self), accessibilityHitTest: point] }
            }))
            .unwrap_or(ptr::null_mut())
        }
    }
);

define_class!(
    /// Empty container `NSView` handed to application code via `HasWindowHandle`. Automatically
    /// sizes every direct app subview to fill its own `bounds`.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewContainer"]
    #[ivars = ()]
    pub(super) struct ContainerView;

    impl ContainerView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            if catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: `ContainerView` inherits `NSView::layout` on the main thread.
                unsafe {
                    let _: () = msg_send![super(self), layout];
                    resize_subviews_to_bounds(self);
                }
            }))
            .is_err()
            {
                eprintln!("rune: native view layout panicked");
            }
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: CGSize) {
            if catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: `ContainerView` inherits `NSView::setFrameSize:` on the main thread.
                unsafe {
                    let _: () = msg_send![super(self), setFrameSize: size];
                    resize_subviews_to_bounds(self);
                }
            }))
            .is_err()
            {
                eprintln!("rune: native view setFrameSize panicked");
            }
        }

        #[unsafe(method(didAddSubview:))]
        fn did_add_subview(&self, subview: *mut AnyObject) {
            if catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: `ContainerView` inherits `NSView::didAddSubview:` on the main thread.
                unsafe {
                    let _: () = msg_send![super(self), didAddSubview: subview];
                    if let Some(child) = subview.as_ref() {
                        let bounds: CGRect = msg_send![self, bounds];
                        let _: () = msg_send![child, setAutoresizingMask: AUTORESIZE_WIDTH_HEIGHT];
                        let cur: CGRect = msg_send![child, frame];
                        if !cg_rect_eq(cur, bounds) {
                            let _: () = msg_send![child, setFrame: bounds];
                        }
                    }
                    link_key_views_for_container(self);
                }
            }))
            .is_err()
            {
                eprintln!("rune: native view didAddSubview panicked");
            }
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: CGPoint) -> *mut AnyObject {
            catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: `ContainerView` inherits `NSView::hitTest:` on the main thread.
                let hit: *mut AnyObject = unsafe { msg_send![super(self), hitTest: point] };
                let self_ptr = (self as *const Self).cast::<AnyObject>().cast_mut();
                if hit == self_ptr { ptr::null_mut() } else { hit }
            }))
            .unwrap_or(ptr::null_mut())
        }
    }
);

/// Balanced `CATransaction` guard with implicit animations disabled (`setDisableActions: YES`).
pub(super) struct Transaction(Option<&'static AnyClass>);

impl Transaction {
    pub(super) fn begin() -> Self {
        let class = AnyClass::get(c"CATransaction");
        if let Some(t) = class {
            // SAFETY: main-thread `CATransaction` class methods, balanced by `commit` / `Drop`.
            unsafe {
                let _: () = msg_send![t, begin];
                let _: () = msg_send![t, setDisableActions: true];
            }
        }
        Self(class)
    }

    pub(super) fn commit(&mut self) {
        if let Some(t) = self.0.take() {
            // SAFETY: closes the `CATransaction` opened by `begin`.
            unsafe {
                let _: () = msg_send![t, commit];
            }
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.commit();
    }
}
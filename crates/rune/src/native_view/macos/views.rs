//! Objective-C `NSView` subclasses and `CATransaction` guard for macOS native view hosting.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use objc2::runtime::{AnyClass, AnyObject};
use objc2::{DefinedClass, define_class, msg_send};
use objc2_app_kit::{NSResponder, NSView};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSObject;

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

define_class!(
    /// Transparent, flipped overlay host added above `CAMetalLayer`. Passes clicks on empty areas
    /// straight through to winit's content view.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewHost"]
    #[ivars = ()]
    pub(super) struct HostView;

    impl HostView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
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

pub(super) struct ClipIvars {
    pub(super) hit_enabled: Cell<bool>,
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
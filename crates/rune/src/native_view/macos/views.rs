//! Objective-C `NSView` subclasses and `CATransaction` guard for macOS native view hosting.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::{Rc, Weak};

use objc2::rc::{Retained, Weak as ObjcWeak};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{DefinedClass, define_class, msg_send};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSEvent, NSResponder, NSView};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSObject};

use super::super::NativeViewId;
use super::super::cutout::{ClipCutout, point_in_cutouts};
use super::super::focus::{FocusDir, FocusInbox, PlatformFocusEvent};
use super::focus::{is_guard_active, is_responder_inside_container, link_key_views_for_container};
use super::watch::FirstResponderWatch;

/// Objective-C class name for Rune's zero-size key-view exit sentinel views.
pub(super) const TAB_STOP_CLASS_NAME: &CStr = c"RuneNativeViewTabStop";

/// `NSViewWidthSizable | NSViewHeightSizable`.
pub(super) const AUTORESIZE_WIDTH_HEIGHT: NSAutoresizingMaskOptions =
    NSAutoresizingMaskOptions::ViewWidthSizable.union(NSAutoresizingMaskOptions::ViewHeightSizable);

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
    Retained::autorelease_return(NSArray::<AnyObject>::new()).cast()
}

/// Resizes every direct subview of `container` to fill `container.bounds`.
pub(super) fn resize_subviews_to_bounds(container: &NSView) {
    let bounds = container.bounds();
    let subviews = container.subviews();
    for i in 0..subviews.count() {
        let child = subviews.objectAtIndex(i);
        if !cg_rect_eq(child.frame(), bounds) {
            child.setFrame(bounds);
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
                    let keep = slot.as_ref().is_some_and(|w| {
                        !new_window.is_null() && w.watches_ptr(new_window.cast_const().cast())
                    });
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
    pub(super) container: ObjcWeak<NSView>,
    pub(super) cutouts: Rc<RefCell<Vec<ClipCutout>>>,
}

define_class!(
    /// Per-slot outer clipping wrapper. Clips the inner container to the visible intersection of
    /// ancestor clips and window bounds, punches non-modal overlay cutouts out of both its layer
    /// mask and `hitTest:`, disables hit testing & VoiceOver while `El::inert`, and gates
    /// `performKeyEquivalent:` so unfocused, hidden, or inert native views never hijack `Cmd+*`
    /// shortcuts.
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
                if !self.ivars().hit_enabled.get() || self.isHidden() {
                    return ptr::null_mut();
                }
                let frame = self.frame();
                let lx = f64::from(point.x - frame.origin.x);
                let ly = f64::from(point.y - frame.origin.y);
                if point_in_cutouts(lx, ly, &self.ivars().cutouts.borrow()) {
                    return ptr::null_mut();
                }
                // SAFETY: `ClipView` inherits `NSView::hitTest:` on the main thread.
                let hit: *mut AnyObject = unsafe { msg_send![super(self), hitTest: point] };
                let self_ptr = (self as *const Self).cast::<AnyObject>().cast_mut();
                if hit == self_ptr { ptr::null_mut() } else { hit }
            }))
            .unwrap_or(ptr::null_mut())
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            catch_unwind(AssertUnwindSafe(|| {
                if !self.ivars().hit_enabled.get() || self.isHiddenOrHasHiddenAncestor() {
                    return false;
                }
                let Some(window) = self.window() else {
                    return false;
                };
                let Some(container) = self.ivars().container.load() else {
                    return false;
                };
                if !is_responder_inside_container(window.firstResponder().as_deref(), &container) {
                    return false;
                }
                // SAFETY: `ClipView` inherits `NSView::performKeyEquivalent:` on the main thread,
                // and `event` is a live `NSEvent` passed by AppKit.
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }))
            .unwrap_or(false)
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
                }
                resize_subviews_to_bounds(self);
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
                }
                resize_subviews_to_bounds(self);
            }))
            .is_err()
            {
                eprintln!("rune: native view setFrameSize panicked");
            }
        }

        #[unsafe(method(didAddSubview:))]
        fn did_add_subview(&self, subview: *mut AnyObject) {
            if catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: `ContainerView` inherits `NSView::didAddSubview:` on the main thread,
                // and AppKit passes a live `NSView *` (or null).
                let child = unsafe {
                    let _: () = msg_send![super(self), didAddSubview: subview];
                    subview.as_ref()
                };
                if let Some(child) = child.and_then(|o| o.downcast_ref::<NSView>()) {
                    let bounds = self.bounds();
                    child.setAutoresizingMask(AUTORESIZE_WIDTH_HEIGHT);
                    if !cg_rect_eq(child.frame(), bounds) {
                        child.setFrame(bounds);
                    }
                }
                link_key_views_for_container(self);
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
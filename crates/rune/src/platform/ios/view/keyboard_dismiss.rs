//! Public-API interactive software-keyboard dismissal host for `RuneView`.
//!
//! UIKit only drives the real system keyboard interactively with a finger through a
//! `UIScrollView` configured with `UIScrollViewKeyboardDismissModeInteractive`. `RuneView`
//! embeds a transparent, non-hit-testable `RuneIosKeyboardDismissScrollView` (`UIScrollView`
//! subclass whose `pointInside:withEvent:` returns `NO` and `scrollsToTop` is `NO` so it never
//! competes with [`super::top::ScrollToTopSentinel`]) and attaches its built-in
//! `panGestureRecognizer` directly to `RuneView` with `cancelsTouchesInView = NO`.
//!
//! UIKit requires a `UIScrollView`'s built-in `panGestureRecognizer` to keep the scroll view
//! itself as its delegate, so `RuneIosKeyboardDismissScrollView` overrides the public
//! `UIGestureRecognizerDelegate` methods directly:
//! - `gestureRecognizer:shouldReceiveTouch:` accepts touches only when they land directly on
//!   `RuneView` (not a hosted native subview), a software keyboard is open, and the point hits a
//!   vertical scroll viewport configured with `KeyboardDismissMode::Interactive`.
//! - `gestureRecognizerShouldBegin:` requires a finite, vertical-dominant pan velocity so
//!   horizontal drags and edge-swipe gestures are never turned into keyboard drags.
//! - `gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:` returns `YES` so
//!   Rune's other recognizers and navigation transitions continue running alongside it.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, CGRect, CGSize, Class, NO, Retained, Sel, YES,
    from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, sel,
};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::{add_method, lookup_protocol, responds_to, rune_subclass};
use crate::platform::ios::keyboard::should_begin_interactive_pan;

use super::{cell_ptr, step_view_retained, top};

/// `UIScrollViewKeyboardDismissModeInteractive` (public UIKit enum, iOS 7+).
const KEYBOARD_DISMISS_MODE_INTERACTIVE: isize = 2;
/// `UIScrollViewContentInsetAdjustmentNever` (public UIKit enum, iOS 11+).
const CONTENT_INSET_ADJUSTMENT_NEVER: isize = 2;

const STATE_IVAR: &CStr = c"_runeKbDismissState";

struct KeyboardDismissIvars {
    slot: Arc<WakeSlot>,
}

unsafe fn read_ivars(this: *mut AnyObject) -> Option<&'static KeyboardDismissIvars> {
    if this.is_null() {
        return None;
    }
    // SAFETY: `_runeKbDismissState` is registered as `*mut c_void` on
    // `RuneIosKeyboardDismissScrollView`.
    let slot = unsafe { ivar_ptr_mut::<*mut c_void>(this, STATE_IVAR) }?;
    // SAFETY: `slot` holds either null or a live `Box<KeyboardDismissIvars>` until `dealloc`.
    let raw = unsafe { slot.read() }.cast::<KeyboardDismissIvars>();
    if raw.is_null() {
        return None;
    }
    // SAFETY: caller only inspects the returned reference for the duration of the synchronous
    // main-thread UIKit callback while `this` is alive.
    Some(unsafe { &*raw })
}

unsafe fn is_own_pan(this: *mut AnyObject, recognizer: *mut AnyObject) -> bool {
    if this.is_null() || recognizer.is_null() {
        return false;
    }
    // SAFETY: `this` is a live `UIScrollView` subclass on UIKit's main thread.
    let pan: *mut AnyObject = unsafe { msg_send![this, panGestureRecognizer] };
    !pan.is_null() && ptr::eq(pan, recognizer)
}

unsafe fn super_responds(superclass: &Class, selector: Sel) -> bool {
    // SAFETY: `+[NSObject instancesRespondToSelector:]` is a standard public class method.
    let ok: BOOL = unsafe { msg_send![superclass, instancesRespondToSelector: selector] };
    from_objc_bool(ok)
}

unsafe fn query_interactive_keyboard_dismiss_at(
    view: &Retained<AnyObject>,
    x: f32,
    y: f32,
) -> bool {
    // SAFETY: `view` is a strongly retained live `RuneView` on UIKit's main thread.
    let cell = unsafe { cell_ptr(view) };
    if cell.is_null() {
        return false;
    }
    // SAFETY: `cell` stays alive while `view` is retained on the main thread.
    let cell_ref = unsafe { &*cell };
    if !cell_ref.slot.is_alive() {
        return false;
    }
    // Scope the immutable `ViewInner` borrow inside `EventPump::guard_read` so any reentrant
    // `Event::Destroy` from an app `pointer_map` callback drains cleanly after the borrow drops.
    cell_ref
        .pump
        .guard_read(
            || {
                let Ok(guard) = cell_ref.inner.try_borrow() else {
                    return false;
                };
                guard.as_ref().is_some_and(|inner| {
                    inner.app.has_interactive_keyboard_dismiss_at(x, y)
                })
            },
            |ev| {
                // SAFETY: `view` is strongly retained on the main thread and `cell_ref.inner` is
                // unborrowed once the read closure returns.
                unsafe { step_view_retained(view, ev) };
            },
        )
        .unwrap_or(false)
}

extern "C-unwind" fn point_inside_with_event(
    _this: *mut AnyObject,
    _cmd: Sel,
    _point: CGPoint,
    _event: *mut AnyObject,
) -> BOOL {
    NO
}

extern "C-unwind" fn gr_should_receive_touch(
    this: *mut AnyObject,
    _cmd: Sel,
    recognizer: *mut AnyObject,
    touch: *mut AnyObject,
) -> BOOL {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `UIGestureRecognizerDelegate` on the main thread with live args.
        unsafe {
            if is_own_pan(this, recognizer) {
                if touch.is_null() {
                    return NO;
                }
                let Some(ivars) = read_ivars(this) else {
                    return NO;
                };
                let Some(view) = ivars.slot.upgrade() else {
                    return NO;
                };
                let touch_view: *mut AnyObject = msg_send![touch, view];
                if !ptr::eq(touch_view, view.as_ptr()) {
                    return NO;
                }
                let pt: CGPoint = msg_send![touch, locationInView: view.as_ptr()];
                if !query_interactive_keyboard_dismiss_at(&view, pt.x as f32, pt.y as f32) {
                    return NO;
                }
            }
            if let Some(superclass) = lookup_class(c"UIScrollView")
                && super_responds(superclass, sel!(gestureRecognizer:shouldReceiveTouch:))
            {
                return msg_send_super![
                    this,
                    superclass,
                    gestureRecognizer: recognizer,
                    shouldReceiveTouch: touch
                ];
            }
            YES
        }
    }));
    match caught {
        Ok(val) => val,
        Err(_) => {
            rune_core::eprintln_lossy!(
                "rune: RuneIosKeyboardDismissScrollView gestureRecognizer:shouldReceiveTouch: panicked"
            );
            NO
        }
    }
}

extern "C-unwind" fn gr_should_begin(
    this: *mut AnyObject,
    _cmd: Sel,
    recognizer: *mut AnyObject,
) -> BOOL {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes `gestureRecognizerShouldBegin:` on the main thread with live args.
        unsafe {
            if is_own_pan(this, recognizer) {
                let Some(ivars) = read_ivars(this) else {
                    return NO;
                };
                let Some(view) = ivars.slot.upgrade() else {
                    return NO;
                };
                let vel: CGPoint = msg_send![recognizer, velocityInView: view.as_ptr()];
                if !should_begin_interactive_pan(vel.x, vel.y) {
                    return NO;
                }
            }
            if let Some(superclass) = lookup_class(c"UIScrollView")
                && super_responds(superclass, sel!(gestureRecognizerShouldBegin:))
            {
                return msg_send_super![this, superclass, gestureRecognizerShouldBegin: recognizer];
            }
            YES
        }
    }));
    match caught {
        Ok(val) => val,
        Err(_) => {
            rune_core::eprintln_lossy!(
                "rune: RuneIosKeyboardDismissScrollView gestureRecognizerShouldBegin: panicked"
            );
            NO
        }
    }
}

extern "C-unwind" fn gr_should_recognize_simultaneously(
    this: *mut AnyObject,
    _cmd: Sel,
    recognizer: *mut AnyObject,
    other: *mut AnyObject,
) -> BOOL {
    // SAFETY: UIKit invokes `UIGestureRecognizerDelegate` on the main thread with live args.
    unsafe {
        if is_own_pan(this, recognizer) {
            return YES;
        }
        if let Some(superclass) = lookup_class(c"UIScrollView")
            && super_responds(
                superclass,
                sel!(gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:),
            )
        {
            return msg_send_super![
                this,
                superclass,
                gestureRecognizer: recognizer,
                shouldRecognizeSimultaneouslyWithGestureRecognizer: other
            ];
        }
        NO
    }
}

extern "C-unwind" fn sv_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    // SAFETY: `dealloc` runs once when the last retain count drops to zero. `KeyboardDismissIvars`
    // holds only `Arc<WakeSlot>` (`Send + Sync`), and we forward to `UIScrollView`'s `dealloc` so
    // `UIScrollView` and `UIView` tear down their own state.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, STATE_IVAR) {
            let raw = slot.read();
            if !raw.is_null() {
                slot.write(ptr::null_mut());
                drop(Box::from_raw(raw.cast::<KeyboardDismissIvars>()));
            }
        }
        if let Some(superclass) = lookup_class(c"UIScrollView") {
            let _: () = msg_send_super![this, superclass, dealloc];
        }
    }
}

fn keyboard_dismiss_scroll_view_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(
        &CLASS,
        c"RuneIosKeyboardDismissScrollView",
        c"UIScrollView",
        |builder| {
            if let Some(proto) = lookup_protocol(c"UIGestureRecognizerDelegate") {
                let _ = builder.add_protocol(proto);
            }
            // SAFETY: ivar and method encodings match `UIView`, `UIGestureRecognizerDelegate`, and
            // `NSObject.dealloc` ABIs.
            unsafe {
                builder.add_ivar::<*mut c_void>(STATE_IVAR, c"^v");
                add_method!(
                    builder,
                    sel!(pointInside:withEvent:),
                    c"B@:{CGPoint=dd}@",
                    point_inside_with_event => extern "C-unwind" fn(*mut AnyObject, Sel, CGPoint, *mut AnyObject) -> BOOL
                );
                add_method!(
                    builder,
                    sel!(gestureRecognizer:shouldReceiveTouch:),
                    c"B@:@@",
                    gr_should_receive_touch => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> BOOL
                );
                add_method!(
                    builder,
                    sel!(gestureRecognizerShouldBegin:),
                    c"B@:@",
                    gr_should_begin => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL
                );
                add_method!(
                    builder,
                    sel!(gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:),
                    c"B@:@@",
                    gr_should_recognize_simultaneously => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> BOOL
                );
                add_method!(
                    builder,
                    sel!(dealloc),
                    c"v@:",
                    sv_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel)
                );
            }
        },
    )
}

/// Owns the transparent `RuneIosKeyboardDismissScrollView` and the retained reference to its
/// built-in `panGestureRecognizer` attached to `RuneView`.
#[derive(Default)]
pub(super) struct KeyboardDismissHost {
    scroll_view: Option<Retained<AnyObject>>,
    pan: Option<Retained<AnyObject>>,
}

impl KeyboardDismissHost {
    /// Creates and attaches the interactive keyboard-dismiss `UIScrollView` and mounts its
    /// `panGestureRecognizer` on `view`.
    pub(super) unsafe fn attach(view: &AnyObject, slot: Arc<WakeSlot>, frame: CGRect) -> Self {
        if lookup_class(c"UIScrollView").is_none() {
            return Self::default();
        }
        let cls = keyboard_dismiss_scroll_view_class();
        let w = if frame.size.width.is_finite() { frame.size.width.max(1.0) } else { 1.0 };
        let h = if frame.size.height.is_finite() { frame.size.height.max(1.0) } else { 1.0 };
        let bounds = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: w, height: h },
        };
        // SAFETY: `RuneIosKeyboardDismissScrollView` inherits `UIScrollView.alloc.initWithFrame:`,
        // returning a +1 retained instance on the main thread.
        let scroll_view: Option<Retained<AnyObject>> = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            let raw: *mut AnyObject = msg_send![alloc, initWithFrame: bounds];
            Retained::from_retained(raw)
        };
        let Some(scroll_view) = scroll_view else {
            return Self::default();
        };
        // SAFETY: `STATE_IVAR` is registered on `RuneIosKeyboardDismissScrollView` and freed in
        // `sv_dealloc`.
        let Some(ivar) = (unsafe { ivar_ptr_mut::<*mut c_void>(scroll_view.as_ptr(), STATE_IVAR) })
        else {
            return Self::default();
        };
        // SAFETY: `scroll_view` is freshly initialized and exclusively owned here.
        unsafe {
            ivar.write(Box::into_raw(Box::new(KeyboardDismissIvars { slot })).cast::<c_void>());
        }
        // SAFETY: all selectors are standard public UIKit `UIView` / `UIScrollView` /
        // `UIPanGestureRecognizer` APIs invoked on the main thread.
        let pan = unsafe {
            let _: () = msg_send![&*scroll_view, setScrollsToTop: NO];
            let _: () = msg_send![&*scroll_view, setScrollEnabled: YES];
            let _: () = msg_send![&*scroll_view, setAlwaysBounceVertical: YES];
            let _: () = msg_send![&*scroll_view, setAlwaysBounceHorizontal: NO];
            let _: () = msg_send![&*scroll_view, setShowsVerticalScrollIndicator: NO];
            let _: () = msg_send![&*scroll_view, setShowsHorizontalScrollIndicator: NO];
            let _: () = msg_send![&*scroll_view, setDelaysContentTouches: NO];
            let _: () = msg_send![&*scroll_view, setCanCancelContentTouches: NO];
            let _: () = msg_send![
                &*scroll_view,
                setKeyboardDismissMode: KEYBOARD_DISMISS_MODE_INTERACTIVE
            ];
            let _: () = msg_send![&*scroll_view, setUserInteractionEnabled: YES];
            let _: () = msg_send![&*scroll_view, setOpaque: NO];
            let _: () = msg_send![&*scroll_view, setBackgroundColor: ptr::null::<AnyObject>()];
            let _: () = msg_send![&*scroll_view, setAccessibilityElementsHidden: YES];
            if responds_to(scroll_view.as_ptr(), sel!(setContentInsetAdjustmentBehavior:)) {
                let _: () = msg_send![
                    &*scroll_view,
                    setContentInsetAdjustmentBehavior: CONTENT_INSET_ADJUSTMENT_NEVER
                ];
            }
            top::hide_scroll_edge_effects(&scroll_view);
            let _: () = msg_send![
                &*scroll_view,
                setContentSize: CGSize { width: w, height: h + 1.0 }
            ];
            let _: () = msg_send![view, insertSubview: scroll_view.as_ptr(), atIndex: 0isize];
            let raw_pan: *mut AnyObject = msg_send![&*scroll_view, panGestureRecognizer];
            let pan = if raw_pan.is_null() {
                None
            } else {
                Retained::retain_raw(raw_pan)
            };
            if let Some(ref pan) = pan {
                let _: () = msg_send![&**pan, setCancelsTouchesInView: NO];
                let _: () = msg_send![&**pan, setDelaysTouchesBegan: NO];
                let _: () = msg_send![&**pan, setDelaysTouchesEnded: NO];
                let _: () = msg_send![&**pan, setMaximumNumberOfTouches: 1usize];
                let _: () = msg_send![view, addGestureRecognizer: pan.as_ptr()];
            }
            pan
        };
        Self {
            scroll_view: Some(scroll_view),
            pan,
        }
    }

    /// Keeps the backing `UIScrollView` sized to `RuneView`'s bounds.
    pub(super) unsafe fn sync_size(&self, viewport: (f32, f32)) {
        let Some(scroll_view) = &self.scroll_view else {
            return;
        };
        if !viewport.0.is_finite()
            || !viewport.1.is_finite()
            || viewport.0 <= 0.0
            || viewport.1 <= 0.0
        {
            return;
        }
        let w = CGFloat::from(viewport.0.max(1.0));
        let h = CGFloat::from(viewport.1.max(1.0));
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: w, height: h },
        };
        // SAFETY: main-thread `UIScrollView` geometry update.
        unsafe {
            let _: () = msg_send![&**scroll_view, setFrame: frame];
            let _: () = msg_send![
                &**scroll_view,
                setContentSize: CGSize { width: w, height: h + 1.0 }
            ];
        }
    }
}

/// Removes the interactive keyboard-dismiss pan recognizer and backing `UIScrollView` from `view`.
pub(super) unsafe fn teardown(host: &RefCell<KeyboardDismissHost>, view: &AnyObject) {
    let (pan, scroll_view) = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        (guard.pan.take(), guard.scroll_view.take())
    };
    // SAFETY: main-thread UIKit cleanup after `cell.inner` has been released.
    unsafe {
        if let Some(pan) = pan {
            let _: () = msg_send![view, removeGestureRecognizer: pan.as_ptr()];
        }
        if let Some(scroll_view) = scroll_view {
            let _: () = msg_send![&*scroll_view, removeFromSuperview];
        }
    }
}

//! Public UIKit `UIAccessibilityHitTest` (`accessibilityHitTest:withEvent:`, iOS 18+) override on
//! `RuneView`.
//!
//! `accessibilityElements` stays in reading order for linear VoiceOver navigation; this override
//! resolves point queries (VoiceOver touch exploration, Accessibility Inspector, and UI automation
//! hittability checks) front-to-back so overlays win over covered elements.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr;
use std::sync::Arc;

use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, ClassBuilder, Retained, Sel, from_objc_bool, lookup_class,
    msg_send, msg_send_super, sel,
};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::{add_method, responds_to};
use crate::platform::ios::view::{retain_live_view, with_inner_mut};
use crate::runtime::RuntimeCore;

use super::{IosAccessibilityHost, PendingNotification, post_notifications};

thread_local! {
    static IN_NATIVE_HIT_TEST: Cell<bool> = const { Cell::new(false) };
}

struct NativeHitTestGuard(bool);

impl Drop for NativeHitTestGuard {
    fn drop(&mut self) {
        IN_NATIVE_HIT_TEST.with(|flag| flag.set(self.0));
    }
}

fn enter_native_hit_test() -> NativeHitTestGuard {
    NativeHitTestGuard(IN_NATIVE_HIT_TEST.with(|flag| flag.replace(true)))
}

/// True while forwarding `accessibilityHitTest:withEvent:` to `UIView`'s superclass so
/// `RuneView.accessibilityElements` temporarily yields `nil` and only embedded native subviews
/// participate (also preventing recursive re-entry).
pub(super) fn in_native_hit_test() -> bool {
    IN_NATIVE_HIT_TEST.with(Cell::get)
}

/// Registers UIKit's public `accessibilityHitTest:withEvent:` (iOS 18+) on `RuneView`.
///
/// Registering an instance method on a `UIView` subclass is harmless on iOS 15–17 (where UIKit
/// never sends it), and superclass forwarding is gated with `instancesRespondToSelector:`.
pub(super) unsafe fn register_view_methods(builder: &mut ClassBuilder) {
    // SAFETY: selector signature matches `-[NSObject(UIAccessibilityHitTest)
    // accessibilityHitTest:withEvent:]` (`(nullable id)(CGPoint, nullable UIEvent *)`).
    unsafe {
        add_method!(
            builder,
            sel!(accessibilityHitTest:withEvent:),
            c"@@:{CGPoint=dd}@",
            accessibility_hit_test => extern "C-unwind" fn(*mut AnyObject, Sel, CGPoint, *mut AnyObject) -> *mut AnyObject
        );
    }
}

impl IosAccessibilityHost {
    unsafe fn element_at_point(
        &mut self,
        view: &AnyObject,
        slot: &Arc<WakeSlot>,
        mut rt: Option<(&mut RuntimeCore, &str)>,
        x: f64,
        y: f64,
    ) -> (Option<Retained<AnyObject>>, Vec<PendingNotification>) {
        let pending = if !self.adapter.is_active() || self.cached_array.is_none() {
            let rt_init = rt.as_mut().map(|(core, name)| (&mut **core, *name));
            // SAFETY: main-thread UIKit query with a live `RuneView`.
            unsafe { self.elements_array(view, slot, rt_init).1 }
        } else {
            Vec::new()
        };
        let rt_ref = rt.as_ref().map(|(core, _)| &**core);
        let hit = self
            .adapter
            .hit_test_in_runtime(x, y, rt_ref)
            .and_then(|id| self.elements_by_node.get(&id.0))
            .cloned();
        (hit, pending)
    }
}

/// Rejects `view` and its ancestors (including its `UIWindow` and `accessibilityContainer`) so
/// unhit points fall through to Rune's tree while hits on embedded native subviews win.
unsafe fn is_self_or_ancestor(view: &AnyObject, candidate: *const AnyObject) -> bool {
    if ptr::eq(candidate, ptr::from_ref(view)) {
        return true;
    }
    // SAFETY: `view` is a live `UIView` on the main thread.
    let window: *const AnyObject = unsafe { msg_send![view, window] };
    if !window.is_null() && ptr::eq(candidate, window) {
        return true;
    }
    // SAFETY: `view` is a live `UIView` on the main thread.
    let mut cur: *const AnyObject = unsafe { msg_send![view, superview] };
    while !cur.is_null() {
        if ptr::eq(candidate, cur) {
            return true;
        }
        // SAFETY: `cur` is a live `UIView` ancestor on the main thread.
        cur = unsafe { msg_send![&*cur, superview] };
    }
    // SAFETY: `accessibilityContainer` is a public `UIAccessibility` getter returning `id` or nil.
    let container: *const AnyObject = unsafe { msg_send![view, accessibilityContainer] };
    !container.is_null() && ptr::eq(candidate, container)
}

unsafe fn is_accessibility_element_obj(candidate: *const AnyObject) -> bool {
    // SAFETY: caller guarantees `candidate` is null or a live Objective-C object.
    if candidate.is_null() || !unsafe { responds_to(candidate, sel!(isAccessibilityElement)) } {
        return false;
    }
    // SAFETY: `candidate` is a non-null Objective-C object responding to `isAccessibilityElement`.
    let is_el: BOOL = unsafe { msg_send![&*candidate, isAccessibilityElement] };
    from_objc_bool(is_el)
}

/// `point` is in `RuneView`'s own logical point coordinate space.
extern "C-unwind" fn accessibility_hit_test(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
    event: *mut AnyObject,
) -> *mut AnyObject {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if this.is_null() || in_native_hit_test() || !point.x.is_finite() || !point.y.is_finite() {
            return ptr::null_mut();
        }
        // SAFETY: UIKit invokes `accessibilityHitTest:withEvent:` on `RuneView` on the main thread;
        // `retain_live_view` avoids resurrecting `this` mid-`dealloc`.
        let Some(view) = (unsafe { retain_live_view(this) }) else {
            return ptr::null_mut();
        };
        // SAFETY: `view` is a strongly retained live `UIView` on the main thread.
        unsafe {
            let hidden: BOOL = msg_send![&*view, isHidden];
            if from_objc_bool(hidden) {
                return ptr::null_mut();
            }
            let a11y_hidden: BOOL = msg_send![&*view, accessibilityElementsHidden];
            if from_objc_bool(a11y_hidden) {
                return ptr::null_mut();
            }
            let alpha: CGFloat = msg_send![&*view, alpha];
            if !alpha.is_finite() || alpha < 0.01 {
                return ptr::null_mut();
            }
            let inside: BOOL = msg_send![&*view, pointInside: point, withEvent: event];
            if !from_objc_bool(inside) {
                return ptr::null_mut();
            }
        }

        // Let UIKit hit-test visible embedded native subviews first (e.g. `El::native_view`) while
        // hiding Rune's own `accessibilityElements` so `super` cannot return a covered Rune node.
        if let Some(superclass) = lookup_class(c"UIView") {
            // SAFETY: `superclass` is the live `UIView` class; `+instancesRespondToSelector:` is public.
            let responds: BOOL = unsafe {
                msg_send![
                    superclass,
                    instancesRespondToSelector: sel!(accessibilityHitTest:withEvent:)
                ]
            };
            if from_objc_bool(responds) {
                let native_hit: *mut AnyObject = {
                    let _guard = enter_native_hit_test();
                    // SAFETY: forwarding `accessibilityHitTest:withEvent:` to `UIView` on the main thread.
                    unsafe {
                        msg_send_super![
                            &*view,
                            superclass,
                            accessibilityHitTest: point,
                            withEvent: event
                        ]
                    }
                };
                if !native_hit.is_null()
                    // SAFETY: `view` and `native_hit` are live Objective-C objects on the main thread.
                    && unsafe { !is_self_or_ancestor(&view, native_hit.cast_const()) }
                    // SAFETY: `native_hit` is a live Objective-C object on the main thread.
                    && unsafe { is_accessibility_element_obj(native_hit.cast_const()) }
                {
                    return native_hit;
                }
            }
        }

        // SAFETY: `view` is a live `RuneView` on the main thread; `with_inner_mut` uses
        // `try_borrow_mut` so re-entrant UIKit queries never block or panic.
        let Some((hit, pending)) = (unsafe {
            with_inner_mut(view.as_ptr(), |view_ref, slot, inner| {
                let rt = inner.app.runtime_core_mut();
                inner.a11y.element_at_point(view_ref, slot, rt, point.x, point.y)
            })
        }) else {
            return ptr::null_mut();
        };
        if !pending.is_empty() {
            // SAFETY: `ViewCell` borrow has ended on the main thread.
            unsafe { post_notifications(pending) };
        }
        hit.map_or(ptr::null_mut(), Retained::autorelease)
    }))
    .unwrap_or(ptr::null_mut())
}

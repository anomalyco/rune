//! Native `NSAccessibility` delegation on [`RuneView`] with main-thread guarding and
//! embedded native child `NSView` (`WKWebView`) forwarding.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::Rc;

use rune_objc::app_kit::NSView;
use rune_objc::foundation::{NSArray, NSObject};
use rune_objc::{
    AnyObject, BOOL, NSPoint, NSUInteger, Retained, class, from_objc_bool, msg_send,
    msg_send_super,
};

use super::MainThreadMarker;
use super::view::RuneView;
use crate::platform::macos::{MacosA11yQuery, MacosA11yViewHandler};

thread_local! {
    static IN_NATIVE_FOCUS: Cell<bool> = const { Cell::new(false) };
    static IN_NATIVE_HIT_TEST: Cell<bool> = const { Cell::new(false) };
    static NEXT_HANDLER_TOKEN: Cell<u64> = const { Cell::new(1) };
}

fn next_handler_token() -> u64 {
    NEXT_HANDLER_TOKEN.with(|slot| {
        let token = slot.get();
        slot.set(token.wrapping_add(1).max(1));
        token
    })
}

pub(crate) fn clear_slot_if_token<T>(slot: &mut Option<(u64, T)>, token: u64) -> Option<T> {
    if slot.as_ref().is_some_and(|(installed, _)| *installed == token) {
        slot.take().map(|(_, handler)| handler)
    } else {
        None
    }
}

struct NativeFocusGuard;

impl Drop for NativeFocusGuard {
    fn drop(&mut self) {
        IN_NATIVE_FOCUS.with(|flag| flag.set(false));
    }
}

pub(crate) struct NativeHitTestGuard(bool);

impl Drop for NativeHitTestGuard {
    fn drop(&mut self) {
        IN_NATIVE_HIT_TEST.with(|flag| flag.set(self.0));
    }
}

pub(crate) fn enter_native_hit_test() -> NativeHitTestGuard {
    NativeHitTestGuard(IN_NATIVE_HIT_TEST.with(|flag| flag.replace(true)))
}

pub(crate) fn in_native_hit_test() -> bool {
    IN_NATIVE_HIT_TEST.with(Cell::get)
}

/// Rejects `self` and its ancestors (such as the enclosing `NSWindow`) so unhit points fall
/// through to Rune's tree while real hits on embedded native subviews (e.g. `WKWebView`) win.
unsafe fn is_self_or_ancestor(view: &NSView, candidate: *const AnyObject) -> bool {
    if ptr::eq(candidate, view.as_objc_ptr().cast_const()) {
        return true;
    }
    if let Some(window) = view.window()
        && ptr::eq(candidate, window.as_objc_ptr().cast_const())
    {
        return true;
    }
    let mut cur = view.superview();
    while let Some(sv) = cur {
        if ptr::eq(candidate, sv.as_objc_ptr().cast_const()) {
            return true;
        }
        cur = sv.superview();
    }
    // SAFETY: `accessibilityParent` takes no arguments and returns an object pointer or nil.
    let parent: *const AnyObject = unsafe { msg_send![view, accessibilityParent] };
    !parent.is_null() && ptr::eq(candidate, parent)
}

/// Forwards `accessibilityFocusedUIElement` to a focused descendant `NSView` (such as an embedded
/// `WKWebView`), guarded against recursive re-entry via `IN_NATIVE_FOCUS`.
unsafe fn focused_native_subview(view: &NSView) -> Option<*mut NSObject> {
    if IN_NATIVE_FOCUS.with(|flag| flag.replace(true)) {
        return None;
    }
    let _guard = NativeFocusGuard;
    let window = view.window()?;
    let responder = window.first_responder()?;
    if ptr::eq(responder.as_objc_ptr(), view.as_objc_ptr()) {
        return None;
    }
    if !responder.is_kind_of_class(class!(NSView)) {
        return None;
    }
    // SAFETY: `is_kind_of_class(NSView)` returned true above.
    let responder_view: &NSView = unsafe { &*responder.as_ptr().cast::<NSView>() };
    // SAFETY: Both `responder_view` and `view` are live `NSView` instances on the main thread.
    let is_desc: BOOL = unsafe { msg_send![responder_view, isDescendantOf: view.as_ptr()] };
    if !from_objc_bool(is_desc) {
        return None;
    }
    // SAFETY: `responder_view` is a live descendant `NSView`.
    let focused: *mut NSObject =
        unsafe { msg_send![responder_view, accessibilityFocusedUIElement] };
    if focused.is_null() {
        return None;
    }
    // SAFETY: `view` is live and `focused` is a non-null Objective-C object.
    let self_or_anc = unsafe { is_self_or_ancestor(view, focused.cast::<AnyObject>()) };
    if self_or_anc {
        return None;
    }
    Some(focused)
}

/// Clears the installed [`MacosA11yViewHandler`] on `view` if it is a [`RuneView`] whose current
/// registration matches `token`.
pub(crate) fn clear_view_handler(view: &NSView, token: u64) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    if let Some(rune_view) = RuneView::downcast_ref(view.as_any_object()) {
        rune_view.clear_a11y_handler_if_token(token);
    }
}

impl RuneView {
    pub(crate) fn set_a11y_handler(
        &self,
        handler: Option<Rc<dyn MacosA11yViewHandler>>,
    ) -> Option<u64> {
        let (token, entry) = match handler {
            Some(handler) => {
                let token = next_handler_token();
                (Some(token), Some((token, handler)))
            }
            None => (None, None),
        };
        // Release the `RefCell` borrow before dropping any previously installed handler so
        // teardown notifications cannot re-enter an active borrow.
        let prev = std::mem::replace(&mut *self.view_state().a11y_handler.borrow_mut(), entry);
        drop(prev);
        token
    }

    pub(crate) fn clear_a11y_handler_if_token(&self, token: u64) -> bool {
        // Release the `RefCell` borrow before dropping the detached handler.
        let prev = clear_slot_if_token(&mut self.view_state().a11y_handler.borrow_mut(), token);
        let cleared = prev.is_some();
        drop(prev);
        cleared
    }

    fn cloned_a11y_handler(&self) -> Option<Rc<dyn MacosA11yViewHandler>> {
        MainThreadMarker::new()?;
        self.view_state()
            .a11y_handler
            .try_borrow()
            .ok()?
            .as_ref()
            .map(|(_, handler)| Rc::clone(handler))
    }

    pub(crate) fn a11y_is_element(&self) -> bool {
        if let Some(handler) = self.cloned_a11y_handler()
            && let Ok(Some(is_elem)) =
                catch_unwind(AssertUnwindSafe(|| handler.is_accessibility_element(self)))
        {
            return is_elem;
        }
        // SAFETY: Forwarding `isAccessibilityElement` to `NSView`'s superclass implementation.
        let ok: BOOL = unsafe { msg_send_super![self, class!(NSView), isAccessibilityElement] };
        from_objc_bool(ok)
    }

    pub(crate) fn a11y_children(&self) -> *mut NSArray {
        let Some(handler) = (!in_native_hit_test()).then(|| self.cloned_a11y_handler()).flatten() else {
            // SAFETY: Forwarding `accessibilityChildren` to `NSView`'s superclass implementation.
            return unsafe { msg_send_super![self, class!(NSView), accessibilityChildren] };
        };
        let ak_children =
            match catch_unwind(AssertUnwindSafe(|| handler.accessibility_children(self))) {
                Ok(MacosA11yQuery::Handled(children)) => children,
                Ok(MacosA11yQuery::FallbackToSuper) | Err(_) => {
                    // SAFETY: Handler declined or panicked; delegate to `NSView` superclass.
                    return unsafe {
                        msg_send_super![self, class!(NSView), accessibilityChildren]
                    };
                }
            };
        // Append unignored native child views (e.g. `WKWebView`) with zero `RefCell` borrows held.
        // SAFETY: Forwarding `accessibilityChildren` to `NSView`'s superclass implementation.
        let native_children: *mut NSArray =
            unsafe { msg_send_super![self, class!(NSView), accessibilityChildren] };
        if native_children.is_null() {
            return ak_children.map_or_else(ptr::null_mut, Retained::autorelease);
        }
        // SAFETY: `native_children` is a non-null `NSArray`.
        let native_count: NSUInteger =
            unsafe { msg_send![native_children.cast::<AnyObject>(), count] };
        if native_count == 0 {
            return ak_children.map_or_else(ptr::null_mut, Retained::autorelease);
        }
        let Some(ak_children) = ak_children else {
            return native_children;
        };
        // SAFETY: Both `ak_children` and `native_children` are valid `NSArray` instances;
        // `arrayByAddingObjectsFromArray:` returns an autoreleased array.
        unsafe { msg_send![&*ak_children, arrayByAddingObjectsFromArray: native_children] }
    }

    pub(crate) fn a11y_focused_ui_element(&self) -> *mut NSObject {
        let Some(handler) = self.cloned_a11y_handler() else {
            // SAFETY: Forwarding `accessibilityFocusedUIElement` to `NSView`'s superclass.
            return unsafe { msg_send_super![self, class!(NSView), accessibilityFocusedUIElement] };
        };
        // SAFETY: Main thread verified in `cloned_a11y_handler`; `self` is a live `NSView`.
        let native_focus = unsafe { focused_native_subview(self) };
        if let Some(native_focus) = native_focus {
            return native_focus;
        }
        match catch_unwind(AssertUnwindSafe(|| {
            handler.accessibility_focused_ui_element(self)
        })) {
            Ok(MacosA11yQuery::Handled(focused)) => {
                focused.map_or_else(ptr::null_mut, Retained::autorelease)
            }
            Ok(MacosA11yQuery::FallbackToSuper) | Err(_) => {
                // SAFETY: Forwarding `accessibilityFocusedUIElement` to `NSView`'s superclass.
                unsafe { msg_send_super![self, class!(NSView), accessibilityFocusedUIElement] }
            }
        }
    }

    pub(crate) fn a11y_hit_test(&self, point: NSPoint) -> *mut NSObject {
        let Some(handler) = self.cloned_a11y_handler() else {
            // SAFETY: Forwarding `accessibilityHitTest:` to `NSView`'s superclass.
            return unsafe { msg_send_super![self, class!(NSView), accessibilityHitTest: point] };
        };
        // Let AppKit hit-test visible native subviews first before consulting Rune's tree.
        // Hide Rune's own accessibility children while `super` walks `accessibilityChildren` so
        // AppKit neither returns a covered Rune node ahead of an overlay nor lets a Rune node
        // shadow an embedded native subview (e.g. `WKWebView`).
        let native_hit: *mut NSObject = {
            let _guard = enter_native_hit_test();
            // SAFETY: Forwarding `accessibilityHitTest:` to `NSView`'s superclass.
            unsafe { msg_send_super![self, class!(NSView), accessibilityHitTest: point] }
        };
        if !native_hit.is_null() {
            // SAFETY: `self` is live and `native_hit` is a non-null Objective-C object.
            let self_or_anc = unsafe { is_self_or_ancestor(self, native_hit.cast::<AnyObject>()) };
            if !self_or_anc {
                return native_hit;
            }
        }
        match catch_unwind(AssertUnwindSafe(|| handler.accessibility_hit_test(self, point))) {
            Ok(MacosA11yQuery::Handled(hit)) => {
                hit.map_or_else(ptr::null_mut, Retained::autorelease)
            }
            Ok(MacosA11yQuery::FallbackToSuper) | Err(_) => native_hit,
        }
    }
}

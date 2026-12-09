//! UIKit `UIResponder` hardware-keyboard press forwarding (`pressesBegan/Changed/Ended/Cancelled`)
//! and first-responder management for `RuneView`.

#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::{NSMutableSet, NSSet, NSString};

use super::keys::RawUiKey;
use super::machine::Event;
use super::view::{retain_live_view, step_view_retained};

/// Registers `canBecomeFirstResponder` and the four `UIResponder` hardware-keyboard press
/// callbacks on `RuneView`.
///
/// # Safety
/// Must be called once while constructing `RuneView`'s `UIView` subclass.
pub(super) unsafe fn register_methods(builder: &mut ClassBuilder) {
    // SAFETY: all method encodings and signatures match UIKit's `UIResponder` ABI contracts.
    unsafe {
        builder.add_method(
            sel!(canBecomeFirstResponder),
            can_become_first_responder as extern "C" fn(*mut AnyObject, Sel) -> Bool,
        );
        builder.add_method(
            sel!(pressesBegan:withEvent:),
            presses_began as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
        );
        builder.add_method(
            sel!(pressesChanged:withEvent:),
            presses_changed as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
        );
        builder.add_method(
            sel!(pressesEnded:withEvent:),
            presses_ended as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
        );
        builder.add_method(
            sel!(pressesCancelled:withEvent:),
            presses_cancelled as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
        );
    }
}

/// Ensures `view` holds first responder so UIKit routes hardware keyboard `presses*` events to it.
///
/// # Safety
/// `view` must be null or a live `RuneView *` on UIKit's main thread.
pub(super) unsafe fn ensure_first_responder(view: *mut AnyObject) {
    if view.is_null() {
        return;
    }
    // SAFETY: `isFirstResponder` is a standard main-thread `UIResponder` method on a live view.
    let is_first: Bool = unsafe { msg_send![&*view, isFirstResponder] };
    if !is_first.as_bool() {
        // SAFETY: `becomeFirstResponder` is a standard main-thread `UIResponder` method on a live view.
        let _: Bool = unsafe { msg_send![&*view, becomeFirstResponder] };
    }
}

extern "C" fn can_become_first_responder(_this: *mut AnyObject, _cmd: Sel) -> Bool {
    Bool::YES
}

#[derive(Clone, Copy)]
enum PressKind {
    Began,
    Changed,
    Ended,
    Cancelled,
}

unsafe fn read_ns_string(raw: *mut NSString) -> String {
    if raw.is_null() {
        String::new()
    } else {
        // SAFETY: caller guarantees `raw` is a live `NSString *` on the main thread.
        unsafe { (&*raw).to_string() }
    }
}

unsafe fn forward_presses(
    this: *mut AnyObject,
    presses: *mut AnyObject,
    event: *mut AnyObject,
    kind: PressKind,
) {
    if this.is_null() || presses.is_null() {
        return;
    }
    // Retain `this` across the entire press batch so a handler dropping the last external owner
    // cannot free `this` before subsequent presses or `super` forwarding run.
    // SAFETY: caller guarantees `this` is a live `RuneView *` on UIKit's main thread.
    let Some(view) = (unsafe { retain_live_view(this) }) else {
        return;
    };
    // SAFETY: UIKit delivers a live `NSSet<UIPress *> *` for this main-thread callback.
    let Some(presses_set) = (unsafe { presses.as_ref() }).and_then(|o| o.downcast_ref::<NSSet>())
    else {
        return;
    };
    let all = presses_set.allObjects();
    let count = all.count();
    let mut any_handled = false;
    let mut unhandled: Vec<Retained<AnyObject>> = Vec::new();
    for idx in 0..count {
        let press = all.objectAtIndex(idx);
        // `UIPress.key` (`UIKey *`) is non-nil for hardware keyboard presses on iOS 13.4+ and nil
        // for non-keyboard presses (remote D-pad/select/menu, game controller, hardware volume).
        // SAFETY: each element of UIKit's presses set is a live `UIPress` on the main thread.
        let key_obj: *mut AnyObject = unsafe { msg_send![&*press, key] };
        let raw = if key_obj.is_null() {
            // SAFETY: `UIPress.type` is a standard main-thread `NSInteger` property.
            let press_type: isize = unsafe { msg_send![&*press, type] };
            let Some(fallback) = super::keys::raw_ui_key_from_press_type(press_type) else {
                unhandled.push(press);
                continue;
            };
            fallback
        } else {
            // SAFETY: `key_obj` is a live non-null `UIKey *` on the main thread (iOS 13.4+).
            let hid_usage: isize = unsafe { msg_send![key_obj, keyCode] };
            // SAFETY: `UIKey.modifierFlags` is a standard main-thread `NSInteger` property.
            let modifier_flags: isize = unsafe { msg_send![key_obj, modifierFlags] };
            // SAFETY: `UIKey.characters` returns a live `NSString *` on the main thread.
            let chars_ptr: *mut NSString = unsafe { msg_send![key_obj, characters] };
            // SAFETY: `UIKey.charactersIgnoringModifiers` returns a live `NSString *`.
            let chars_unmod_ptr: *mut NSString =
                unsafe { msg_send![key_obj, charactersIgnoringModifiers] };
            RawUiKey {
                hid_usage,
                modifier_flags,
                // SAFETY: `chars_ptr` is null or a live `NSString *` valid during this callback.
                characters: unsafe { read_ns_string(chars_ptr) },
                // SAFETY: `chars_unmod_ptr` is null or a live `NSString *` valid during this callback.
                characters_ignoring_modifiers: unsafe { read_ns_string(chars_unmod_ptr) },
            }
        };
        let ev = match kind {
            PressKind::Began => Event::KeyDown(raw),
            PressKind::Changed => Event::KeyChanged(raw),
            PressKind::Ended | PressKind::Cancelled => Event::KeyUp(raw),
        };
        // SAFETY: verified main thread with a strongly retained live `RuneView`.
        unsafe { step_view_retained(&view, ev) };
        any_handled = true;
    }
    if unhandled.is_empty() {
        return;
    }
    let Some(superclass) = AnyClass::get(c"UIView") else {
        return;
    };
    let forward_retained: Option<Retained<NSMutableSet>> = if any_handled {
        let set = NSMutableSet::<AnyObject>::setWithCapacity(unhandled.len());
        for press in &unhandled {
            set.addObject(&**press);
        }
        Some(set)
    } else {
        None
    };
    let forward_set: *mut AnyObject = forward_retained
        .as_ref()
        .map_or(presses, |s| Retained::as_ptr(s).cast::<AnyObject>().cast_mut());
    // SAFETY: `view` is a strongly retained `RuneView` subclassing `UIView`, and `forward_set`
    // and `event` are live UIKit objects valid for this main-thread super forward.
    unsafe {
        match kind {
            PressKind::Began => {
                let _: () = msg_send![super(&*view, superclass), pressesBegan: forward_set, withEvent: event];
            }
            PressKind::Changed => {
                let _: () = msg_send![super(&*view, superclass), pressesChanged: forward_set, withEvent: event];
            }
            PressKind::Ended => {
                let _: () = msg_send![super(&*view, superclass), pressesEnded: forward_set, withEvent: event];
            }
            PressKind::Cancelled => {
                let _: () = msg_send![super(&*view, superclass), pressesCancelled: forward_set, withEvent: event];
            }
        }
    }
}

extern "C" fn presses_began(
    this: *mut AnyObject,
    _cmd: Sel,
    presses: *mut AnyObject,
    event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `pressesBegan:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_presses(this, presses, event, PressKind::Began) };
}

extern "C" fn presses_changed(
    this: *mut AnyObject,
    _cmd: Sel,
    presses: *mut AnyObject,
    event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `pressesChanged:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_presses(this, presses, event, PressKind::Changed) };
}

extern "C" fn presses_ended(
    this: *mut AnyObject,
    _cmd: Sel,
    presses: *mut AnyObject,
    event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `pressesEnded:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_presses(this, presses, event, PressKind::Ended) };
}

extern "C" fn presses_cancelled(
    this: *mut AnyObject,
    _cmd: Sel,
    presses: *mut AnyObject,
    event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `pressesCancelled:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_presses(this, presses, event, PressKind::Cancelled) };
}
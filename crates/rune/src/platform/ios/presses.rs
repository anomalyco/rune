//! UIKit `UIResponder` hardware-keyboard press forwarding (`pressesBegan/Changed/Ended/Cancelled`)
//! and first-responder management for `RuneView`.

#![allow(unsafe_code)]

use std::cell::Cell;

use rune_objc::foundation::{NSMutableSet, NSSet};
use rune_objc::{
    AnyObject, BOOL, ClassBuilder, Retained, Sel, YES, class, from_objc_bool, lookup_class,
    msg_send, msg_send_super, sel,
};

use super::edit_actions::is_pure_cmd_v;
use super::host::objc::{add_method, downcast_ref, read_nsstring_opt};
use super::keys::RawUiKey;
use super::machine::Event;
use super::view::{
    dispatch_responder_paste, query_wants_system_paste_shortcut, retain_live_view,
    step_view_retained,
};

thread_local! {
    static PASTE_DISPATCHED: Cell<bool> = const { Cell::new(false) };
}

/// Records that `[RuneView paste:]` handled a responder paste during the enclosing
/// `pressesBegan:withEvent:` super-forward so `presses.rs` does not double-dispatch `⌘V`.
pub(super) fn mark_paste_dispatched() {
    PASTE_DISPATCHED.with(|flag| flag.set(true));
}

struct PasteDispatchGuard(bool);

impl PasteDispatchGuard {
    fn enter() -> Self {
        let prev = PASTE_DISPATCHED.with(|flag| flag.replace(false));
        Self(prev)
    }

    fn was_dispatched(&self) -> bool {
        PASTE_DISPATCHED.with(Cell::get)
    }
}

impl Drop for PasteDispatchGuard {
    fn drop(&mut self) {
        let prev = self.0;
        PASTE_DISPATCHED.with(|flag| flag.set(prev));
    }
}

/// Registers `canBecomeFirstResponder` and the four `UIResponder` hardware-keyboard press
/// callbacks on `RuneView`.
///
/// # Safety
/// Must be called once while constructing `RuneView`'s `UIView` subclass.
pub(super) unsafe fn register_methods(builder: &mut ClassBuilder) {
    // SAFETY: all method encodings and signatures match UIKit's `UIResponder` ABI contracts.
    unsafe {
        add_method!(
            builder,
            sel!(canBecomeFirstResponder),
            c"B@:",
            can_become_first_responder => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL
        );
        add_method!(
            builder,
            sel!(pressesBegan:withEvent:),
            c"v@:@@",
            presses_began => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject)
        );
        add_method!(
            builder,
            sel!(pressesChanged:withEvent:),
            c"v@:@@",
            presses_changed => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject)
        );
        add_method!(
            builder,
            sel!(pressesEnded:withEvent:),
            c"v@:@@",
            presses_ended => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject)
        );
        add_method!(
            builder,
            sel!(pressesCancelled:withEvent:),
            c"v@:@@",
            presses_cancelled => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject)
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
    let is_first: BOOL = unsafe { msg_send![view, isFirstResponder] };
    if !from_objc_bool(is_first) {
        // SAFETY: `becomeFirstResponder` is a standard main-thread `UIResponder` method on a live view.
        let _: BOOL = unsafe { msg_send![view, becomeFirstResponder] };
    }
}

extern "C-unwind" fn can_become_first_responder(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    YES
}

#[derive(Clone, Copy)]
enum PressKind {
    Began,
    Changed,
    Ended,
    Cancelled,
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
    let Some(presses_set) = (unsafe {
        presses
            .as_ref()
            .and_then(|o| downcast_ref::<NSSet>(o, class!(NSSet)))
    }) else {
        return;
    };
    let all = presses_set.all_objects();
    let count = all.count();
    let mut any_handled = false;
    let mut unhandled: Vec<Retained<AnyObject>> = Vec::new();
    for idx in 0..count {
        let Some(press) = all.object_at_index(idx) else {
            continue;
        };
        // `UIPress.key` (`UIKey *`) is non-nil for hardware keyboard presses on iOS 13.4+ and nil
        // for non-keyboard presses (remote D-pad/select/menu, game controller, hardware volume).
        // SAFETY: each element of UIKit's presses set is a live `UIPress` on the main thread.
        let key_obj: *mut AnyObject = unsafe { msg_send![press.as_ptr(), key] };
        let raw = if key_obj.is_null() {
            // SAFETY: `UIPress.type` is a standard main-thread `NSInteger` property.
            let press_type: isize = unsafe { msg_send![press.as_ptr(), type] };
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
            let chars_ptr: *const AnyObject = unsafe { msg_send![key_obj, characters] };
            // SAFETY: `UIKey.charactersIgnoringModifiers` returns a live `NSString *`.
            let chars_unmod_ptr: *const AnyObject =
                unsafe { msg_send![key_obj, charactersIgnoringModifiers] };
            RawUiKey {
                hid_usage,
                modifier_flags,
                // SAFETY: `chars_ptr` is null or a live `NSString *` valid during this callback.
                characters: unsafe { read_nsstring_opt(chars_ptr) }.unwrap_or_default(),
                // SAFETY: `chars_unmod_ptr` is null or a live `NSString *` valid during this callback.
                characters_ignoring_modifiers: unsafe { read_nsstring_opt(chars_unmod_ptr) }
                    .unwrap_or_default(),
            }
        };
        if matches!(kind, PressKind::Began)
            && is_pure_cmd_v(&raw)
            // SAFETY: verified main thread with a strongly retained live `RuneView`.
            && unsafe { query_wants_system_paste_shortcut(&view) }
        {
            let mut paste_dispatched = false;
            if let Some(superclass) = lookup_class(c"UIView") {
                let single: Option<Retained<NSMutableSet>> = if count > 1 {
                    let set = NSMutableSet::with_capacity(1);
                    set.add_object(&press);
                    Some(set)
                } else {
                    None
                };
                let paste_set: *mut AnyObject =
                    single.as_ref().map_or(presses, |s| s.as_objc_ptr());
                let guard = PasteDispatchGuard::enter();
                // SAFETY: `view` is a strongly retained `RuneView` subclassing `UIView`, and
                // `paste_set` / `event` are live UIKit objects valid for this main-thread forward.
                unsafe {
                    let _: () = msg_send_super![
                        &*view,
                        superclass,
                        pressesBegan: paste_set,
                        withEvent: event
                    ];
                }
                paste_dispatched = guard.was_dispatched();
            }
            if !paste_dispatched {
                // SAFETY: verified main thread with a strongly retained live `RuneView`.
                // Run responder paste + synchronous clipboard flush immediately while the `⌘V`
                // `pressesBegan:withEvent:` turn is still active; only fall back to `Event::KeyDown`
                // if no paste target accepted it.
                if !unsafe { dispatch_responder_paste(&view) } {
                    unsafe { step_view_retained(&view, Event::KeyDown(raw)) };
                }
            }
            any_handled = true;
            continue;
        }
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
    let Some(superclass) = lookup_class(c"UIView") else {
        return;
    };
    let forward_retained: Option<Retained<NSMutableSet>> = if any_handled {
        let set = NSMutableSet::with_capacity(unhandled.len());
        for press in &unhandled {
            set.add_object(press);
        }
        Some(set)
    } else {
        None
    };
    let forward_set: *mut AnyObject = forward_retained
        .as_ref()
        .map_or(presses, |s| s.as_objc_ptr());
    // SAFETY: `view` is a strongly retained `RuneView` subclassing `UIView`, and `forward_set`
    // and `event` are live UIKit objects valid for this main-thread super forward.
    unsafe {
        match kind {
            PressKind::Began => {
                let _: () = msg_send_super![&*view, superclass, pressesBegan: forward_set, withEvent: event];
            }
            PressKind::Changed => {
                let _: () = msg_send_super![&*view, superclass, pressesChanged: forward_set, withEvent: event];
            }
            PressKind::Ended => {
                let _: () = msg_send_super![&*view, superclass, pressesEnded: forward_set, withEvent: event];
            }
            PressKind::Cancelled => {
                let _: () = msg_send_super![&*view, superclass, pressesCancelled: forward_set, withEvent: event];
            }
        }
    }
}

extern "C-unwind" fn presses_began(
    this: *mut AnyObject,
    _cmd: Sel,
    presses: *mut AnyObject,
    event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `pressesBegan:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_presses(this, presses, event, PressKind::Began) };
}

extern "C-unwind" fn presses_changed(
    this: *mut AnyObject,
    _cmd: Sel,
    presses: *mut AnyObject,
    event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `pressesChanged:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_presses(this, presses, event, PressKind::Changed) };
}

extern "C-unwind" fn presses_ended(
    this: *mut AnyObject,
    _cmd: Sel,
    presses: *mut AnyObject,
    event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `pressesEnded:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_presses(this, presses, event, PressKind::Ended) };
}

extern "C-unwind" fn presses_cancelled(
    this: *mut AnyObject,
    _cmd: Sel,
    presses: *mut AnyObject,
    event: *mut AnyObject,
) {
    // SAFETY: UIKit delivers `pressesCancelled:withEvent:` on the main thread with a live `NSSet`.
    unsafe { forward_presses(this, presses, event, PressKind::Cancelled) };
}
//! `RuneTextAccessibilityElement` (`RuneAccessibilityElement` subclass conforming to `UIKeyInput`
//! and `UITextInputTraits`) for iOS VoiceOver text-field and secure-text-field announcements.
//!
//! UIKit has no public `UIAccessibilityTraitTextField` bit; VoiceOver identifies an accessibility
//! element as a text field (or secure text field when `isSecureTextEntry` is `YES`) via
//! `UIKeyInput` and `UITextInputTraits` protocol conformance and reports editing state via
//! `isFirstResponder` and `accessibilityTextInputResponder`.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::OnceLock;

use rune_a11y::NodeId;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::NSString;

use super::super::view::active_first_responder_text_input;
use super::element::{bridge_ptr, rune_a11y_element_class};

struct TextSnapshot {
    view: Option<Retained<AnyObject>>,
    node_id: NodeId,
    secure_text_entry: bool,
    editable: bool,
    focused: bool,
    has_text: bool,
}

/// Registers `RuneTextAccessibilityElement` as a zero-ivar subclass of `RuneAccessibilityElement`
/// conforming to `UIKeyInput` and `UITextInputTraits`.
pub(super) fn rune_text_a11y_element_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let superclass = rune_a11y_element_class();
        let Some(mut builder) = ClassBuilder::new(c"RuneTextAccessibilityElement", superclass)
        else {
            return AnyClass::get(c"RuneTextAccessibilityElement").unwrap_or(superclass);
        };
        if let Some(proto) = AnyProtocol::get(c"UIKeyInput") {
            let _ = builder.add_protocol(proto);
        }
        if let Some(proto) = AnyProtocol::get(c"UITextInputTraits") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: all selector signatures match UIKit's `UITextInputTraits`, `UIKeyInput`,
        // `UIResponder` (`isFirstResponder`), and `UIAccessibility`
        // (`accessibilityTextInputResponder`) Objective-C ABI contracts.
        unsafe {
            builder.add_method(
                sel!(isSecureTextEntry),
                text_elem_is_secure_text_entry as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(isFirstResponder),
                text_elem_is_first_responder as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(accessibilityTextInputResponder),
                text_elem_text_input_responder
                    as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(hasText),
                text_elem_has_text as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(insertText:),
                text_elem_insert_text as extern "C" fn(*mut AnyObject, Sel, *mut NSString),
            );
            builder.add_method(
                sel!(deleteBackward),
                text_elem_delete_backward as extern "C" fn(*mut AnyObject, Sel),
            );
        }
        builder.register()
    })
}

unsafe fn text_snapshot(this: *mut AnyObject) -> Option<TextSnapshot> {
    if this.is_null() {
        return None;
    }
    // SAFETY: UIKit invokes element queries on a live `RuneTextAccessibilityElement` on the main
    // thread.
    let bridge = unsafe { bridge_ptr(&*this) };
    if bridge.is_null() {
        return None;
    }
    // SAFETY: `bridge` lives until `elem_dealloc`; the `RefCell` borrow drops before returning so
    // no subsequent Objective-C send can re-enter it.
    let b = unsafe { &*bridge };
    let st = b.state.try_borrow().ok()?;
    Some(TextSnapshot {
        view: b.slot.upgrade(),
        node_id: b.node_id,
        secure_text_entry: st.secure_text_entry,
        editable: st.editable,
        focused: st.focused,
        has_text: st.has_text,
    })
}

unsafe fn live_responder(this: *mut AnyObject) -> Option<Retained<AnyObject>> {
    // SAFETY: `text_snapshot` drops all `ElementBridge` borrows before returning.
    let snap = unsafe { text_snapshot(this) }?;
    if !snap.editable || !snap.focused {
        return None;
    }
    let view = snap.view?;
    // SAFETY: all `RefCell` borrows have dropped and `view` is a strongly retained live `RuneView`.
    unsafe { active_first_responder_text_input(&*view, snap.node_id, this.cast_const()) }
}

extern "C" fn text_elem_is_secure_text_entry(this: *mut AnyObject, _cmd: Sel) -> Bool {
    // SAFETY: UIKit invokes `isSecureTextEntry` on a live element on the main thread.
    let secure = unsafe { text_snapshot(this) }.is_some_and(|s| s.secure_text_entry);
    if secure { Bool::YES } else { Bool::NO }
}

extern "C" fn text_elem_is_first_responder(this: *mut AnyObject, _cmd: Sel) -> Bool {
    // SAFETY: UIKit invokes `isFirstResponder` on a live element on the main thread.
    let active = unsafe { live_responder(this) }.is_some();
    if active { Bool::YES } else { Bool::NO }
}

extern "C" fn text_elem_text_input_responder(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: UIKit invokes `accessibilityTextInputResponder` on a live element on the main
    // thread; returns an autoreleased (+0) responder or nil per Cocoa ABI.
    unsafe { live_responder(this) }.map_or(ptr::null_mut(), Retained::autorelease_return)
}

extern "C" fn text_elem_has_text(this: *mut AnyObject, _cmd: Sel) -> Bool {
    // SAFETY: UIKit invokes `hasText` on a live element on the main thread.
    let Some(snap) = (unsafe { text_snapshot(this) }) else {
        return Bool::NO;
    };
    if snap.editable
        && snap.focused
        && let Some(ref view) = snap.view
        // SAFETY: all `ElementBridge` borrows have dropped and `view` is strongly retained.
        && let Some(responder) =
            (unsafe { active_first_responder_text_input(&**view, snap.node_id, this.cast_const()) })
    {
        // SAFETY: `responder` is a strongly retained live `RuneTextInput` conforming to
        // `UIKeyInput`; all `RefCell` borrows have dropped.
        return unsafe { msg_send![&*responder, hasText] };
    }
    if snap.has_text { Bool::YES } else { Bool::NO }
}

extern "C" fn text_elem_insert_text(this: *mut AnyObject, _cmd: Sel, text: *mut NSString) {
    if text.is_null() {
        return;
    }
    // SAFETY: UIKit invokes `insertText:` on a live element on the main thread.
    let Some(responder) = (unsafe { live_responder(this) }) else {
        return;
    };
    // SAFETY: `responder` is a strongly retained live `RuneTextInput` conforming to `UIKeyInput`,
    // `text` is a valid non-null `NSString *`, and all `RefCell` borrows have dropped.
    unsafe {
        let ns_text: &NSString = &*text;
        let _: () = msg_send![&*responder, insertText: ns_text];
    }
}

extern "C" fn text_elem_delete_backward(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: UIKit invokes `deleteBackward` on a live element on the main thread.
    let Some(responder) = (unsafe { live_responder(this) }) else {
        return;
    };
    // SAFETY: `responder` is a strongly retained live `RuneTextInput` conforming to `UIKeyInput`;
    // all `RefCell` borrows have dropped.
    unsafe {
        let _: () = msg_send![&*responder, deleteBackward];
    }
}

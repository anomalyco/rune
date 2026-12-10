//! `UIResponder`, `UITextInputTraits`, `UIKeyInput`, and `UITextInput` text/selection/marked-text
//! / delegate / tokenizer Objective-C methods for `RuneTextInput`.

#![allow(unsafe_code)]

use std::ptr;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::{NSRange, NSString};

use crate::Autofill;
use crate::platform::ios::view::{handle_text_resigned, mutate_text_session, query_text_session};

use super::positions::{read_range_for, return_range};
use super::{bridge_ptr, read_ns_string, set_bridge_ptr, with_bridge};

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    // SAFETY: immutable, non-null global `UITextContentType` (`NSString * const`) constants
    // exported by UIKit since iOS 10.0–12.0 (Rune targets iOS 15.0+).
    static UITextContentTypeUsername: &'static NSString;
    static UITextContentTypeEmailAddress: &'static NSString;
    static UITextContentTypePassword: &'static NSString;
    static UITextContentTypeNewPassword: &'static NSString;
    static UITextContentTypeOneTimeCode: &'static NSString;
    static UITextContentTypeName: &'static NSString;
    static UITextContentTypeGivenName: &'static NSString;
    static UITextContentTypeFamilyName: &'static NSString;
    static UITextContentTypeOrganizationName: &'static NSString;
    static UITextContentTypeTelephoneNumber: &'static NSString;
    static UITextContentTypeURL: &'static NSString;
    static UITextContentTypeFullStreetAddress: &'static NSString;
    static UITextContentTypePostalCode: &'static NSString;
}

/// Registers responder lifecycle, `UITextInputTraits`, `UIKeyInput`, text/selection/marked-text,
/// and delegate/tokenizer methods on `RuneTextInput`.
pub(super) unsafe fn register_methods(builder: &mut ClassBuilder) {
    // SAFETY: all method encodings and signatures match UIKit's `UIView`, `UIResponder`,
    // `UITextInputTraits`, `UIKeyInput`, and `UITextInput` ABI contracts.
    unsafe {
        // UIResponder / NSObject lifecycle
        builder.add_method(
            sel!(canBecomeFirstResponder),
            ti_can_become_first_responder as extern "C" fn(*mut AnyObject, Sel) -> Bool,
        );
        builder.add_method(
            sel!(resignFirstResponder),
            ti_resign_first_responder as extern "C" fn(*mut AnyObject, Sel) -> Bool,
        );
        builder.add_method(
            sel!(dealloc),
            ti_dealloc as extern "C" fn(*mut AnyObject, Sel),
        );

        // UITextInputTraits
        builder.add_method(
            sel!(keyboardType),
            ti_keyboard_type as extern "C" fn(*mut AnyObject, Sel) -> isize,
        );
        builder.add_method(
            sel!(returnKeyType),
            ti_return_key_type as extern "C" fn(*mut AnyObject, Sel) -> isize,
        );
        builder.add_method(
            sel!(autocorrectionType),
            ti_autocorrection_type as extern "C" fn(*mut AnyObject, Sel) -> isize,
        );
        builder.add_method(
            sel!(autocapitalizationType),
            ti_autocapitalization_type as extern "C" fn(*mut AnyObject, Sel) -> isize,
        );
        builder.add_method(
            sel!(spellCheckingType),
            ti_spell_checking_type as extern "C" fn(*mut AnyObject, Sel) -> isize,
        );
        builder.add_method(
            sel!(smartQuotesType),
            ti_smart_quotes_type as extern "C" fn(*mut AnyObject, Sel) -> isize,
        );
        builder.add_method(
            sel!(smartDashesType),
            ti_smart_dashes_type as extern "C" fn(*mut AnyObject, Sel) -> isize,
        );
        builder.add_method(
            sel!(smartInsertDeleteType),
            ti_smart_insert_delete_type as extern "C" fn(*mut AnyObject, Sel) -> isize,
        );
        builder.add_method(
            sel!(isSecureTextEntry),
            ti_is_secure_text_entry as extern "C" fn(*mut AnyObject, Sel) -> Bool,
        );
        builder.add_method(
            sel!(enablesReturnKeyAutomatically),
            ti_enables_return_key_automatically as extern "C" fn(*mut AnyObject, Sel) -> Bool,
        );
        builder.add_method(
            sel!(textContentType),
            ti_text_content_type as extern "C" fn(*mut AnyObject, Sel) -> *mut NSString,
        );

        // UIKeyInput
        builder.add_method(
            sel!(hasText),
            ti_has_text as extern "C" fn(*mut AnyObject, Sel) -> Bool,
        );
        builder.add_method(
            sel!(insertText:),
            ti_insert_text as extern "C" fn(*mut AnyObject, Sel, *mut NSString),
        );
        builder.add_method(
            sel!(deleteBackward),
            ti_delete_backward as extern "C" fn(*mut AnyObject, Sel),
        );

        // UITextInput text & ranges
        builder.add_method(
            sel!(textInRange:),
            ti_text_in_range
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut NSString,
        );
        builder.add_method(
            sel!(replaceRange:withText:),
            ti_replace_range as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSString),
        );
        builder.add_method(
            sel!(selectedTextRange),
            ti_selected_text_range as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(setSelectedTextRange:),
            ti_set_selected_text_range as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
        );
        builder.add_method(
            sel!(markedTextRange),
            ti_marked_text_range as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(markedTextStyle),
            ti_marked_text_style as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(setMarkedTextStyle:),
            ti_set_marked_text_style as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
        );
        builder.add_method(
            sel!(setMarkedText:selectedRange:),
            ti_set_marked_text as extern "C" fn(*mut AnyObject, Sel, *mut NSString, NSRange),
        );
        builder.add_method(
            sel!(unmarkText),
            ti_unmark_text as extern "C" fn(*mut AnyObject, Sel),
        );

        // UITextInput delegate & tokenizer
        builder.add_method(
            sel!(inputDelegate),
            ti_input_delegate as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(setInputDelegate:),
            ti_set_input_delegate as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
        );
        builder.add_method(
            sel!(tokenizer),
            ti_tokenizer as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
        );
    }
}

extern "C" fn ti_can_become_first_responder(this: *mut AnyObject, _cmd: Sel) -> Bool {
    let allowed = unsafe { with_bridge(this, |b| !b.retired.get() && b.slot.is_alive()) }
        .unwrap_or(false);
    Bool::new(allowed)
}

extern "C" fn ti_resign_first_responder(this: *mut AnyObject, _cmd: Sel) -> Bool {
    if this.is_null() {
        return Bool::NO;
    }
    let info = unsafe { with_bridge(this, |b| (b.retired.get(), b.session_id, b.slot.upgrade())) };
    let res = unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            msg_send![super(&*this, superclass), resignFirstResponder]
        } else {
            Bool::YES
        }
    };
    if res.as_bool()
        && let Some((false, sid, Some(view))) = info
    {
        unsafe { handle_text_resigned(&view, sid) };
    }
    res
}

extern "C" fn ti_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    unsafe {
        let ptr = bridge_ptr(&*this);
        if !ptr.is_null() {
            set_bridge_ptr(&mut *this, ptr::null_mut());
            let _ = Box::from_raw(ptr);
        }
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), dealloc];
        }
    }
}

extern "C" fn ti_keyboard_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().keyboard_type) }.unwrap_or(0)
}

extern "C" fn ti_return_key_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().return_key_type) }.unwrap_or(0)
}

extern "C" fn ti_autocorrection_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().autocorrection_type) }.unwrap_or(0)
}

extern "C" fn ti_autocapitalization_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().autocapitalization_type) }.unwrap_or(0)
}

extern "C" fn ti_spell_checking_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().spell_checking_type) }.unwrap_or(0)
}

extern "C" fn ti_smart_quotes_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().smart_quotes_type) }.unwrap_or(0)
}

extern "C" fn ti_smart_dashes_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().smart_dashes_type) }.unwrap_or(0)
}

extern "C" fn ti_smart_insert_delete_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().smart_insert_delete_type) }.unwrap_or(0)
}

extern "C" fn ti_is_secure_text_entry(this: *mut AnyObject, _cmd: Sel) -> Bool {
    Bool::new(unsafe { with_bridge(this, |b| b.traits.get().secure_text_entry) }.unwrap_or(false))
}

extern "C" fn ti_enables_return_key_automatically(_this: *mut AnyObject, _cmd: Sel) -> Bool {
    Bool::NO
}

extern "C" fn ti_text_content_type(this: *mut AnyObject, _cmd: Sel) -> *mut NSString {
    let autofill = unsafe { with_bridge(this, |b| b.traits.get().autofill) }.flatten();
    let Some(hint) = autofill else {
        return ptr::null_mut();
    };
    // SAFETY: each `UITextContentType*` static is an immortal UIKit framework `NSString * const`
    // available on iOS 12+ (within Rune's iOS 15.0 deployment target). Returning the non-owning
    // pointer matches Objective-C getter ownership conventions for `@property textContentType`.
    let content_type: Option<&'static NSString> = unsafe {
        match hint {
            Autofill::Off => None,
            Autofill::Username => Some(UITextContentTypeUsername),
            Autofill::Email => Some(UITextContentTypeEmailAddress),
            Autofill::CurrentPassword => Some(UITextContentTypePassword),
            Autofill::NewPassword => Some(UITextContentTypeNewPassword),
            Autofill::OneTimeCode => Some(UITextContentTypeOneTimeCode),
            Autofill::Name => Some(UITextContentTypeName),
            Autofill::GivenName => Some(UITextContentTypeGivenName),
            Autofill::FamilyName => Some(UITextContentTypeFamilyName),
            Autofill::Organization => Some(UITextContentTypeOrganizationName),
            Autofill::Tel => Some(UITextContentTypeTelephoneNumber),
            Autofill::Url => Some(UITextContentTypeURL),
            Autofill::StreetAddress => Some(UITextContentTypeFullStreetAddress),
            Autofill::PostalCode => Some(UITextContentTypePostalCode),
        }
    };
    content_type.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut())
}

extern "C" fn ti_has_text(this: *mut AnyObject, _cmd: Sel) -> Bool {
    let has = unsafe {
        with_bridge(this, |b| {
            let view = b.upgrade_live()?;
            query_text_session(&view, b.session_id, |s| s.doc.has_text())
        })
        .flatten()
        .unwrap_or(false)
    };
    Bool::new(has)
}

extern "C" fn ti_insert_text(this: *mut AnyObject, _cmd: Sel, text: *mut NSString) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    let s = unsafe { read_ns_string(text) };
    unsafe { mutate_text_session(&view, sid, |doc| doc.insert_text(&s)) };
}

extern "C" fn ti_delete_backward(this: *mut AnyObject, _cmd: Sel) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    unsafe { mutate_text_session(&view, sid, |doc| doc.delete_backward()) };
}

extern "C" fn ti_text_in_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
) -> *mut NSString {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return ptr::null_mut();
    };
    let Some(s) = (unsafe { query_text_session(&view, sid, |s| s.doc.text_in_range(start, end)) })
    else {
        return ptr::null_mut();
    };
    Retained::autorelease_return(NSString::from_str(&s))
}

extern "C" fn ti_replace_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
    text: *mut NSString,
) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return;
    };
    let s = unsafe { read_ns_string(text) };
    unsafe { mutate_text_session(&view, sid, |doc| doc.replace_range(start, end, &s)) };
}

extern "C" fn ti_selected_text_range(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let Some((start, end)) =
        (unsafe { query_text_session(&view, sid, |s| s.doc.selected_range_utf16()) })
    else {
        return ptr::null_mut();
    };
    unsafe { return_range(sid, start, end) }
}

extern "C" fn ti_set_selected_text_range(this: *mut AnyObject, _cmd: Sel, range: *mut AnyObject) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return;
    };
    unsafe { mutate_text_session(&view, sid, |doc| doc.set_selected_range(start, end)) };
}

extern "C" fn ti_marked_text_range(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let Some((start, end)) =
        (unsafe { query_text_session(&view, sid, |s| s.doc.marked_range_utf16()).flatten() })
    else {
        return ptr::null_mut();
    };
    unsafe { return_range(sid, start, end) }
}

extern "C" fn ti_marked_text_style(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    unsafe {
        with_bridge(this, |b| {
            b.marked_text_style
                .borrow()
                .as_ref()
                .map(|d| Retained::autorelease_return(Retained::clone(d)))
                .unwrap_or(ptr::null_mut())
        })
        .unwrap_or(ptr::null_mut())
    }
}

extern "C" fn ti_set_marked_text_style(this: *mut AnyObject, _cmd: Sel, style: *mut AnyObject) {
    unsafe {
        let _ = with_bridge(this, |b| {
            let copied: Option<Retained<AnyObject>> = if style.is_null() {
                None
            } else {
                let raw: *mut AnyObject = msg_send![style, copy];
                Retained::from_raw(raw)
            };
            *b.marked_text_style.borrow_mut() = copied;
        });
    }
}

extern "C" fn ti_set_marked_text(
    this: *mut AnyObject,
    _cmd: Sel,
    marked_text: *mut NSString,
    selected_range: NSRange,
) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    let s = unsafe { read_ns_string(marked_text) };
    let loc = selected_range.location;
    let len = selected_range.length;
    unsafe { mutate_text_session(&view, sid, |doc| doc.set_marked_text(&s, (loc, len))) };
}

extern "C" fn ti_unmark_text(this: *mut AnyObject, _cmd: Sel) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    unsafe { mutate_text_session(&view, sid, |doc| doc.unmark_text()) };
}

extern "C" fn ti_input_delegate(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    unsafe {
        with_bridge(this, |b| {
            b.delegate()
                .map_or(ptr::null_mut(), Retained::autorelease_return)
        })
        .unwrap_or(ptr::null_mut())
    }
}

extern "C" fn ti_set_input_delegate(this: *mut AnyObject, _cmd: Sel, delegate: *mut AnyObject) {
    unsafe {
        let _ = with_bridge(this, |b| {
            let weak = if delegate.is_null() {
                None
            } else {
                Retained::retain(delegate)
                    .as_ref()
                    .map(Weak::from_retained)
            };
            *b.input_delegate.borrow_mut() = weak;
        });
    }
}

extern "C" fn ti_tokenizer(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        with_bridge(this, |b| {
            let existing = b.tokenizer.borrow().as_ref().map(Retained::clone);
            if let Some(existing) = existing {
                return Retained::autorelease_return(existing);
            }
            let Some(cls) = AnyClass::get(c"UITextInputStringTokenizer") else {
                return ptr::null_mut();
            };
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            let raw: *mut AnyObject = msg_send![alloc, initWithTextInput: this];
            let Some(tok) = Retained::from_raw(raw) else {
                return ptr::null_mut();
            };
            let out = Retained::autorelease_return(Retained::clone(&tok));
            let previous = b.tokenizer.borrow_mut().replace(tok);
            drop(previous);
            out
        })
        .unwrap_or(ptr::null_mut())
    }
}

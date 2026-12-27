//! `UIResponder`, `UITextInputTraits`, `UIKeyInput`, and `UITextInput` text/selection/marked-text
//! / delegate / tokenizer Objective-C methods for `RuneTextInput`.

#![allow(unsafe_code)]

use std::ptr;

use rune_objc::{
    AnyObject, BOOL, ClassBuilder, NO, NSRange, NSString, Retained, Sel, Weak, YES,
    from_objc_bool, lookup_class, msg_send, msg_send_super, objc_bool, sel,
};

use crate::Autofill;
use crate::platform::ios::host::objc::add_method;
use crate::platform::ios::view::{handle_text_resigned, mutate_text_session, query_text_session};

use super::super::traits::UI_WRITING_TOOLS_BEHAVIOR_NONE;
use super::positions::{read_range_for, return_range};
use super::{bridge_ptr, read_ns_string, set_bridge_ptr, with_bridge};

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    // SAFETY: immutable, non-null global `UITextContentType` (`NSString * const`) constants
    // exported by UIKit since iOS 10.0–12.0 (Rune targets iOS 15.0+).
    static UITextContentTypeUsername: *const AnyObject;
    static UITextContentTypeEmailAddress: *const AnyObject;
    static UITextContentTypePassword: *const AnyObject;
    static UITextContentTypeNewPassword: *const AnyObject;
    static UITextContentTypeOneTimeCode: *const AnyObject;
    static UITextContentTypeName: *const AnyObject;
    static UITextContentTypeGivenName: *const AnyObject;
    static UITextContentTypeFamilyName: *const AnyObject;
    static UITextContentTypeOrganizationName: *const AnyObject;
    static UITextContentTypeTelephoneNumber: *const AnyObject;
    static UITextContentTypeURL: *const AnyObject;
    static UITextContentTypeFullStreetAddress: *const AnyObject;
    static UITextContentTypePostalCode: *const AnyObject;
}

/// Registers responder lifecycle, `UITextInputTraits`, `UIKeyInput`, text/selection/marked-text,
/// and delegate/tokenizer methods on `RuneTextInput`.
pub(super) unsafe fn register_methods(builder: &mut ClassBuilder) {
    // SAFETY: all method encodings and signatures match UIKit's `UIView`, `UIResponder`,
    // `UITextInputTraits`, `UIKeyInput`, and `UITextInput` ABI contracts.
    unsafe {
        // UIResponder / NSObject lifecycle
        add_method!(builder, sel!(canBecomeFirstResponder), c"B@:", ti_can_become_first_responder => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
        add_method!(builder, sel!(resignFirstResponder), c"B@:", ti_resign_first_responder => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
        add_method!(builder, sel!(dealloc), c"v@:", ti_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));

        // UITextInputTraits
        add_method!(builder, sel!(keyboardType), c"q@:", ti_keyboard_type => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize);
        add_method!(builder, sel!(returnKeyType), c"q@:", ti_return_key_type => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize);
        add_method!(builder, sel!(autocorrectionType), c"q@:", ti_autocorrection_type => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize);
        add_method!(builder, sel!(autocapitalizationType), c"q@:", ti_autocapitalization_type => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize);
        add_method!(builder, sel!(spellCheckingType), c"q@:", ti_spell_checking_type => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize);
        add_method!(builder, sel!(smartQuotesType), c"q@:", ti_smart_quotes_type => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize);
        add_method!(builder, sel!(smartDashesType), c"q@:", ti_smart_dashes_type => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize);
        add_method!(builder, sel!(smartInsertDeleteType), c"q@:", ti_smart_insert_delete_type => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize);
        add_method!(builder, sel!(isSecureTextEntry), c"B@:", ti_is_secure_text_entry => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
        add_method!(builder, sel!(enablesReturnKeyAutomatically), c"B@:", ti_enables_return_key_automatically => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
        add_method!(builder, sel!(textContentType), c"@@:", ti_text_content_type => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
        add_method!(builder, sel!(writingToolsBehavior), c"q@:", ti_writing_tools_behavior => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize);
        add_method!(builder, sel!(allowedWritingToolsResultOptions), c"Q@:", ti_allowed_writing_tools_result_options => extern "C-unwind" fn(*mut AnyObject, Sel) -> usize);

        // UIKeyInput
        add_method!(builder, sel!(hasText), c"B@:", ti_has_text => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
        add_method!(builder, sel!(insertText:), c"v@:@", ti_insert_text => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
        add_method!(builder, sel!(deleteBackward), c"v@:", ti_delete_backward => extern "C-unwind" fn(*mut AnyObject, Sel));

        // UITextInput text & ranges
        add_method!(builder, sel!(textInRange:), c"@@:@", ti_text_in_range => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject);
        add_method!(builder, sel!(replaceRange:withText:), c"v@:@@", ti_replace_range => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
        add_method!(builder, sel!(selectedTextRange), c"@@:", ti_selected_text_range => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
        add_method!(builder, sel!(setSelectedTextRange:), c"v@:@", ti_set_selected_text_range => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
        add_method!(builder, sel!(markedTextRange), c"@@:", ti_marked_text_range => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
        add_method!(builder, sel!(markedTextStyle), c"@@:", ti_marked_text_style => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
        add_method!(builder, sel!(setMarkedTextStyle:), c"v@:@", ti_set_marked_text_style => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
        add_method!(builder, sel!(setMarkedText:selectedRange:), c"v@:@{_NSRange=QQ}", ti_set_marked_text => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, NSRange));
        add_method!(builder, sel!(unmarkText), c"v@:", ti_unmark_text => extern "C-unwind" fn(*mut AnyObject, Sel));

        // UITextInput delegate & tokenizer
        add_method!(builder, sel!(inputDelegate), c"@@:", ti_input_delegate => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
        add_method!(builder, sel!(setInputDelegate:), c"v@:@", ti_set_input_delegate => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
        add_method!(builder, sel!(tokenizer), c"@@:", ti_tokenizer => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
    }
}

extern "C-unwind" fn ti_can_become_first_responder(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    let allowed = unsafe { with_bridge(this, |b| !b.retired.get() && b.slot.is_alive()) }
        .unwrap_or(false);
    objc_bool(allowed)
}

extern "C-unwind" fn ti_resign_first_responder(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    if this.is_null() {
        return NO;
    }
    let info = unsafe { with_bridge(this, |b| (b.retired.get(), b.session_id, b.slot.upgrade())) };
    // SAFETY: `this` is a live `RuneTextInput` subclassing `UIView`.
    let res: BOOL = unsafe {
        if let Some(superclass) = lookup_class(c"UIView") {
            msg_send_super![this, superclass, resignFirstResponder]
        } else {
            YES
        }
    };
    if from_objc_bool(res)
        && let Some((false, sid, Some(view))) = info
    {
        unsafe { handle_text_resigned(&view, sid) };
    }
    res
}

extern "C-unwind" fn ti_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    unsafe {
        let ptr = bridge_ptr(&*this);
        if !ptr.is_null() {
            set_bridge_ptr(&*this, ptr::null_mut());
            let _ = Box::from_raw(ptr);
        }
        if let Some(superclass) = lookup_class(c"UIView") {
            let _: () = msg_send_super![this, superclass, dealloc];
        }
    }
}

extern "C-unwind" fn ti_keyboard_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().keyboard_type) }.unwrap_or(0)
}

extern "C-unwind" fn ti_return_key_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().return_key_type) }.unwrap_or(0)
}

extern "C-unwind" fn ti_autocorrection_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().autocorrection_type) }.unwrap_or(0)
}

extern "C-unwind" fn ti_autocapitalization_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().autocapitalization_type) }.unwrap_or(0)
}

extern "C-unwind" fn ti_spell_checking_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().spell_checking_type) }.unwrap_or(0)
}

extern "C-unwind" fn ti_smart_quotes_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().smart_quotes_type) }.unwrap_or(0)
}

extern "C-unwind" fn ti_smart_dashes_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().smart_dashes_type) }.unwrap_or(0)
}

extern "C-unwind" fn ti_smart_insert_delete_type(this: *mut AnyObject, _cmd: Sel) -> isize {
    unsafe { with_bridge(this, |b| b.traits.get().smart_insert_delete_type) }.unwrap_or(0)
}

extern "C-unwind" fn ti_is_secure_text_entry(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    // SAFETY: UIKit calls `isSecureTextEntry` on a live `RuneTextInput`.
    let secure = unsafe { with_bridge(this, |b| b.traits.get().secure_text_entry) }.unwrap_or(false);
    objc_bool(secure)
}

extern "C-unwind" fn ti_enables_return_key_automatically(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
    NO
}

extern "C-unwind" fn ti_writing_tools_behavior(this: *mut AnyObject, _cmd: Sel) -> isize {
    // SAFETY: UIKit calls `writingToolsBehavior` on a live main-thread `RuneTextInput`.
    unsafe { with_bridge(this, |b| b.traits.get().writing_tools_behavior) }
        .unwrap_or(UI_WRITING_TOOLS_BEHAVIOR_NONE)
}

extern "C-unwind" fn ti_allowed_writing_tools_result_options(
    this: *mut AnyObject,
    _cmd: Sel,
) -> usize {
    // SAFETY: UIKit calls `allowedWritingToolsResultOptions` on a live main-thread `RuneTextInput`.
    unsafe { with_bridge(this, |b| b.traits.get().allowed_writing_tools_result_options) }
        .unwrap_or(0)
}

extern "C-unwind" fn ti_text_content_type(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    let autofill = unsafe { with_bridge(this, |b| b.traits.get().autofill) }.flatten();
    let Some(hint) = autofill else {
        return ptr::null_mut();
    };
    // SAFETY: each `UITextContentType*` static is an immortal UIKit framework `NSString * const`
    // available on iOS 12+ (within Rune's iOS 15.0 deployment target). Returning the non-owning
    // pointer matches Objective-C getter ownership conventions for `@property textContentType`.
    let content_type: Option<*const AnyObject> = unsafe {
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
    content_type.map_or(ptr::null_mut(), <*const AnyObject>::cast_mut)
}

extern "C-unwind" fn ti_has_text(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    let has = unsafe {
        with_bridge(this, |b| {
            let view = b.upgrade_live()?;
            query_text_session(&view, b.session_id, |s| s.doc.has_text())
        })
        .flatten()
        .unwrap_or(false)
    };
    objc_bool(has)
}

extern "C-unwind" fn ti_insert_text(this: *mut AnyObject, _cmd: Sel, text: *mut AnyObject) {
    // SAFETY: UIKit calls `insertText:` on a live main-thread `RuneTextInput`.
    let Some((view, sid)) = (unsafe {
        with_bridge(this, |b| {
            if b.suppress_option_ime.get() {
                return None;
            }
            Some((b.upgrade_live()?, b.session_id))
        })
        .flatten()
    }) else {
        return;
    };
    let s = unsafe { read_ns_string(text) };
    unsafe { mutate_text_session(&view, sid, |doc| doc.insert_text(&s)) };
}

extern "C-unwind" fn ti_delete_backward(this: *mut AnyObject, _cmd: Sel) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    unsafe { mutate_text_session(&view, sid, |doc| doc.delete_backward()) };
}

extern "C-unwind" fn ti_text_in_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
) -> *mut AnyObject {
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
    NSString::from_str(&s).into_retained().autorelease()
}

extern "C-unwind" fn ti_replace_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
    text: *mut AnyObject,
) {
    // SAFETY: UIKit calls `replaceRange:withText:` on a live main-thread `RuneTextInput`.
    let Some((view, sid)) = (unsafe {
        with_bridge(this, |b| {
            if b.suppress_option_ime.get() {
                return None;
            }
            Some((b.upgrade_live()?, b.session_id))
        })
        .flatten()
    }) else {
        return;
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return;
    };
    let s = unsafe { read_ns_string(text) };
    unsafe { mutate_text_session(&view, sid, |doc| doc.replace_range(start, end, &s)) };
}

extern "C-unwind" fn ti_selected_text_range(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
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

extern "C-unwind" fn ti_set_selected_text_range(this: *mut AnyObject, _cmd: Sel, range: *mut AnyObject) {
    let Some((view, sid)) = (unsafe {
        with_bridge(this, |b| {
            if b.in_will_change.get() {
                return None;
            }
            Some((b.upgrade_live()?, b.session_id))
        })
        .flatten()
    })
    else {
        return;
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return;
    };
    unsafe { mutate_text_session(&view, sid, |doc| doc.set_selected_range(start, end)) };
}

extern "C-unwind" fn ti_marked_text_range(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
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

extern "C-unwind" fn ti_marked_text_style(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    unsafe {
        with_bridge(this, |b| {
            b.marked_text_style
                .borrow()
                .as_ref()
                .map(|d| Retained::autorelease(Retained::clone(d)))
                .unwrap_or(ptr::null_mut())
        })
        .unwrap_or(ptr::null_mut())
    }
}

extern "C-unwind" fn ti_set_marked_text_style(this: *mut AnyObject, _cmd: Sel, style: *mut AnyObject) {
    unsafe {
        let _ = with_bridge(this, |b| {
            let copied: Option<Retained<AnyObject>> = if style.is_null() {
                None
            } else {
                let raw: *mut AnyObject = msg_send![style, copy];
                Retained::from_retained(raw)
            };
            *b.marked_text_style.borrow_mut() = copied;
        });
    }
}

extern "C-unwind" fn ti_set_marked_text(
    this: *mut AnyObject,
    _cmd: Sel,
    marked_text: *mut AnyObject,
    selected_range: NSRange,
) {
    // SAFETY: UIKit calls `setMarkedText:selectedRange:` on a live main-thread `RuneTextInput`.
    let Some((view, sid)) = (unsafe {
        with_bridge(this, |b| {
            if b.suppress_option_ime.get() {
                return None;
            }
            Some((b.upgrade_live()?, b.session_id))
        })
        .flatten()
    }) else {
        return;
    };
    let s = unsafe { read_ns_string(marked_text) };
    let loc = selected_range.location;
    let len = selected_range.length;
    unsafe { mutate_text_session(&view, sid, |doc| doc.set_marked_text(&s, (loc, len))) };
}

extern "C-unwind" fn ti_unmark_text(this: *mut AnyObject, _cmd: Sel) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    unsafe { mutate_text_session(&view, sid, |doc| doc.unmark_text()) };
}

extern "C-unwind" fn ti_input_delegate(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    unsafe {
        with_bridge(this, |b| {
            b.delegate()
                .map_or(ptr::null_mut(), Retained::autorelease)
        })
        .unwrap_or(ptr::null_mut())
    }
}

extern "C-unwind" fn ti_set_input_delegate(this: *mut AnyObject, _cmd: Sel, delegate: *mut AnyObject) {
    unsafe {
        let _ = with_bridge(this, |b| {
            let weak = if delegate.is_null() {
                None
            } else {
                Retained::retain_raw(delegate)
                    .as_ref()
                    .map(Weak::from_retained)
            };
            *b.input_delegate.borrow_mut() = weak;
        });
    }
}

extern "C-unwind" fn ti_tokenizer(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        with_bridge(this, |b| {
            let existing = b.tokenizer.borrow().as_ref().map(Retained::clone);
            if let Some(existing) = existing {
                return Retained::autorelease(existing);
            }
            let Some(cls) = lookup_class(c"UITextInputStringTokenizer") else {
                return ptr::null_mut();
            };
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            let raw: *mut AnyObject = msg_send![alloc, initWithTextInput: this];
            let Some(tok) = Retained::from_retained(raw) else {
                return ptr::null_mut();
            };
            let out = Retained::autorelease(Retained::clone(&tok));
            let previous = b.tokenizer.borrow_mut().replace(tok);
            drop(previous);
            out
        })
        .unwrap_or(ptr::null_mut())
    }
}

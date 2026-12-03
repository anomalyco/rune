//! Hidden `RuneTextInput` (`UIView` conforming to `UITextInput`, `UIKeyInput`, and
//! `UITextInputTraits`), plus `RuneTextPosition` (`UITextPosition`), `RuneTextRange`
//! (`UITextRange`), and [`TextInputHost`] managing responder lifecycle on `RuneView`.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::{Arc, OnceLock};

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::{NSRange, NSString};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::presses;
use crate::platform::ios::view::{
    handle_floating_cursor_begin, handle_floating_cursor_end, handle_floating_cursor_update,
    handle_text_resigned, mutate_text_session, query_text_session,
};

use super::geometry;
use super::session::{SessionEffect, SessionId};
use super::traits::TextTraits;

// UIKit `UITextLayoutDirection` raw values.
const UI_TEXT_LAYOUT_DIRECTION_RIGHT: isize = 2;
const UI_TEXT_LAYOUT_DIRECTION_LEFT: isize = 3;
const UI_TEXT_LAYOUT_DIRECTION_UP: isize = 4;
const UI_TEXT_LAYOUT_DIRECTION_DOWN: isize = 5;

// Foundation `NSComparisonResult` raw values.
const NS_ORDERED_ASCENDING: isize = -1;
const NS_ORDERED_SAME: isize = 0;
const NS_ORDERED_DESCENDING: isize = 1;

// UIKit `NSWritingDirectionLeftToRight`.
const NS_WRITING_DIRECTION_LEFT_TO_RIGHT: isize = 0;

// ── RuneTextPosition (`UITextPosition` subclass) ────────────────────────────────────────────

const POS_SESSION_IVAR: &CStr = c"_runeSessionId";
const POS_OFFSET_IVAR: &CStr = c"_runeOffset";

fn rune_text_position_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let Some(superclass) = AnyClass::get(c"UITextPosition") else {
            panic!("rune: UIKit UITextPosition class unavailable on iOS");
        };
        let Some(mut builder) = ClassBuilder::new(c"RuneTextPosition", superclass) else {
            return AnyClass::get(c"RuneTextPosition").unwrap_or(superclass);
        };
        builder.add_ivar::<u64>(POS_SESSION_IVAR);
        builder.add_ivar::<usize>(POS_OFFSET_IVAR);
        // SAFETY: method signatures match `NSObject` (`isEqual:`, `hash`).
        unsafe {
            builder.add_method(
                sel!(isEqual:),
                pos_is_equal as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool,
            );
            builder.add_method(sel!(hash), pos_hash as extern "C" fn(*mut AnyObject, Sel) -> usize);
        }
        builder.register()
    })
}

unsafe fn read_position(obj: *mut AnyObject) -> Option<(SessionId, usize)> {
    if obj.is_null() {
        return None;
    }
    let cls = rune_text_position_class();
    // SAFETY: `obj` is a non-null Objective-C object on the main thread.
    let is_kind: Bool = unsafe { msg_send![obj, isKindOfClass: cls] };
    if !is_kind.as_bool() {
        return None;
    }
    let sid_ivar = cls.instance_variable(POS_SESSION_IVAR)?;
    let off_ivar = cls.instance_variable(POS_OFFSET_IVAR)?;
    // SAFETY: `obj` is verified to be an instance of `RuneTextPosition`.
    let sid = unsafe { *sid_ivar.load::<u64>(&*obj) };
    let offset = unsafe { *off_ivar.load::<usize>(&*obj) };
    Some((SessionId(sid), offset))
}

unsafe fn read_position_for(obj: *mut AnyObject, expected: SessionId) -> Option<usize> {
    let (sid, offset) = unsafe { read_position(obj)? };
    (sid == expected).then_some(offset)
}

unsafe fn make_position(session_id: SessionId, offset: usize) -> Option<Retained<AnyObject>> {
    let cls = rune_text_position_class();
    // SAFETY: `UITextPosition` inherits `NSObject.new`.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    let obj = unsafe { Retained::from_raw(raw)? };
    if let Some(ivar) = cls.instance_variable(POS_SESSION_IVAR) {
        // SAFETY: `obj` is a freshly allocated `RuneTextPosition`.
        unsafe { *ivar.load_mut::<u64>(&mut *Retained::as_ptr(&obj).cast_mut()) = session_id.0 };
    }
    if let Some(ivar) = cls.instance_variable(POS_OFFSET_IVAR) {
        unsafe { *ivar.load_mut::<usize>(&mut *Retained::as_ptr(&obj).cast_mut()) = offset };
    }
    Some(obj)
}

unsafe fn return_position(session_id: SessionId, offset: usize) -> *mut AnyObject {
    // SAFETY: `Retained::autorelease_return` returns an autoreleased (+0) object per Cocoa ABI.
    unsafe { make_position(session_id, offset) }.map_or(ptr::null_mut(), Retained::autorelease_return)
}

extern "C" fn pos_is_equal(this: *mut AnyObject, _cmd: Sel, other: *mut AnyObject) -> Bool {
    if this == other {
        return Bool::YES;
    }
    // SAFETY: main-thread `NSObject` equality check.
    let (Some(a), Some(b)) = (unsafe { read_position(this) }, unsafe { read_position(other) })
    else {
        return Bool::NO;
    };
    Bool::new(a == b)
}

extern "C" fn pos_hash(this: *mut AnyObject, _cmd: Sel) -> usize {
    // SAFETY: `this` is a live `RuneTextPosition`.
    let Some((sid, off)) = (unsafe { read_position(this) }) else {
        return 0;
    };
    (sid.0 as usize).wrapping_mul(31).wrapping_add(off)
}

// ── RuneTextRange (`UITextRange` subclass) ──────────────────────────────────────────────────

const RANGE_SESSION_IVAR: &CStr = c"_runeSessionId";
const RANGE_START_IVAR: &CStr = c"_runeStart";
const RANGE_END_IVAR: &CStr = c"_runeEnd";

fn rune_text_range_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let Some(superclass) = AnyClass::get(c"UITextRange") else {
            panic!("rune: UIKit UITextRange class unavailable on iOS");
        };
        let Some(mut builder) = ClassBuilder::new(c"RuneTextRange", superclass) else {
            return AnyClass::get(c"RuneTextRange").unwrap_or(superclass);
        };
        builder.add_ivar::<u64>(RANGE_SESSION_IVAR);
        builder.add_ivar::<usize>(RANGE_START_IVAR);
        builder.add_ivar::<usize>(RANGE_END_IVAR);
        // SAFETY: method signatures match `UITextRange` and `NSObject`.
        unsafe {
            builder.add_method(
                sel!(isEmpty),
                range_is_empty as extern "C" fn(*mut AnyObject, Sel) -> Bool,
            );
            builder.add_method(
                sel!(start),
                range_start as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(end),
                range_end as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(isEqual:),
                range_is_equal as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool,
            );
            builder.add_method(
                sel!(hash),
                range_hash as extern "C" fn(*mut AnyObject, Sel) -> usize,
            );
        }
        builder.register()
    })
}

unsafe fn read_range(obj: *mut AnyObject) -> Option<(SessionId, usize, usize)> {
    if obj.is_null() {
        return None;
    }
    let cls = rune_text_range_class();
    // SAFETY: `obj` is a non-null Objective-C object on the main thread.
    let is_kind: Bool = unsafe { msg_send![obj, isKindOfClass: cls] };
    if !is_kind.as_bool() {
        return None;
    }
    let sid_ivar = cls.instance_variable(RANGE_SESSION_IVAR)?;
    let start_ivar = cls.instance_variable(RANGE_START_IVAR)?;
    let end_ivar = cls.instance_variable(RANGE_END_IVAR)?;
    // SAFETY: `obj` is verified to be an instance of `RuneTextRange`.
    let sid = unsafe { *sid_ivar.load::<u64>(&*obj) };
    let start = unsafe { *start_ivar.load::<usize>(&*obj) };
    let end = unsafe { *end_ivar.load::<usize>(&*obj) };
    Some((SessionId(sid), start, end))
}

unsafe fn read_range_for(obj: *mut AnyObject, expected: SessionId) -> Option<(usize, usize)> {
    let (sid, start, end) = unsafe { read_range(obj)? };
    (sid == expected).then_some((start, end))
}

unsafe fn make_range(session_id: SessionId, start: usize, end: usize) -> Option<Retained<AnyObject>> {
    let (a, b) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    let cls = rune_text_range_class();
    // SAFETY: `UITextRange` inherits `NSObject.new`.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    let obj = unsafe { Retained::from_raw(raw)? };
    let ptr = Retained::as_ptr(&obj).cast_mut();
    if let Some(ivar) = cls.instance_variable(RANGE_SESSION_IVAR) {
        unsafe { *ivar.load_mut::<u64>(&mut *ptr) = session_id.0 };
    }
    if let Some(ivar) = cls.instance_variable(RANGE_START_IVAR) {
        unsafe { *ivar.load_mut::<usize>(&mut *ptr) = a };
    }
    if let Some(ivar) = cls.instance_variable(RANGE_END_IVAR) {
        unsafe { *ivar.load_mut::<usize>(&mut *ptr) = b };
    }
    Some(obj)
}

unsafe fn return_range(session_id: SessionId, start: usize, end: usize) -> *mut AnyObject {
    unsafe { make_range(session_id, start, end) }.map_or(ptr::null_mut(), Retained::autorelease_return)
}

extern "C" fn range_is_empty(this: *mut AnyObject, _cmd: Sel) -> Bool {
    // SAFETY: `this` is a live `RuneTextRange`.
    let Some((_, start, end)) = (unsafe { read_range(this) }) else {
        return Bool::YES;
    };
    Bool::new(start == end)
}

extern "C" fn range_start(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneTextRange`.
    let Some((sid, start, _)) = (unsafe { read_range(this) }) else {
        return ptr::null_mut();
    };
    unsafe { return_position(sid, start) }
}

extern "C" fn range_end(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneTextRange`.
    let Some((sid, _, end)) = (unsafe { read_range(this) }) else {
        return ptr::null_mut();
    };
    unsafe { return_position(sid, end) }
}

extern "C" fn range_is_equal(this: *mut AnyObject, _cmd: Sel, other: *mut AnyObject) -> Bool {
    if this == other {
        return Bool::YES;
    }
    let (Some(a), Some(b)) = (unsafe { read_range(this) }, unsafe { read_range(other) }) else {
        return Bool::NO;
    };
    Bool::new(a == b)
}

extern "C" fn range_hash(this: *mut AnyObject, _cmd: Sel) -> usize {
    let Some((sid, start, end)) = (unsafe { read_range(this) }) else {
        return 0;
    };
    (sid.0 as usize)
        .wrapping_mul(31)
        .wrapping_add(start)
        .wrapping_mul(31)
        .wrapping_add(end)
}

// ── RuneTextInput (`UIView` + `UITextInput` + `UIKeyInput` + `UITextInputTraits`) ──────────

const INPUT_BRIDGE_IVAR: &CStr = c"_runeTextBridge";

struct TextInputBridge {
    slot: Arc<WakeSlot>,
    session_id: SessionId,
    retired: Cell<bool>,
    traits: Cell<TextTraits>,
    input_delegate: RefCell<Option<Weak<AnyObject>>>,
    marked_text_style: RefCell<Option<Retained<AnyObject>>>,
    tokenizer: RefCell<Option<Retained<AnyObject>>>,
}

impl TextInputBridge {
    fn upgrade_live(&self) -> Option<Retained<AnyObject>> {
        if self.retired.get() {
            return None;
        }
        self.slot.upgrade()
    }

    fn delegate(&self) -> Option<Retained<AnyObject>> {
        self.input_delegate
            .borrow()
            .as_ref()
            .and_then(Weak::load)
    }
}

fn rune_text_input_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let Some(superclass) = AnyClass::get(c"UIView") else {
            panic!("rune: UIKit UIView class unavailable on iOS");
        };
        let Some(mut builder) = ClassBuilder::new(c"RuneTextInput", superclass) else {
            return AnyClass::get(c"RuneTextInput").unwrap_or(superclass);
        };
        builder.add_ivar::<*mut c_void>(INPUT_BRIDGE_IVAR);
        if let Some(proto) = AnyProtocol::get(c"UITextInputTraits") {
            let _ = builder.add_protocol(proto);
        }
        if let Some(proto) = AnyProtocol::get(c"UIKeyInput") {
            let _ = builder.add_protocol(proto);
        }
        if let Some(proto) = AnyProtocol::get(c"UITextInput") {
            let _ = builder.add_protocol(proto);
        }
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
                ti_replace_range
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSString),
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
                ti_set_marked_text
                    as extern "C" fn(*mut AnyObject, Sel, *mut NSString, NSRange),
            );
            builder.add_method(
                sel!(unmarkText),
                ti_unmark_text as extern "C" fn(*mut AnyObject, Sel),
            );

            // UITextInput positions & comparisons
            builder.add_method(
                sel!(beginningOfDocument),
                ti_beginning_of_document as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(endOfDocument),
                ti_end_of_document as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(textRangeFromPosition:toPosition:),
                ti_text_range_from_to
                    as extern "C" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AnyObject,
                    ) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(positionFromPosition:offset:),
                ti_position_from_offset
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(positionFromPosition:inDirection:offset:),
                ti_position_from_direction
                    as extern "C" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        isize,
                        isize,
                    ) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(comparePosition:toPosition:),
                ti_compare_position
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> isize,
            );
            builder.add_method(
                sel!(offsetFromPosition:toPosition:),
                ti_offset_from_to
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> isize,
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

            // UITextInput layout, direction & geometry
            builder.add_method(
                sel!(positionWithinRange:farthestInDirection:),
                ti_position_within_range_farthest
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(characterRangeByExtendingPosition:inDirection:),
                ti_character_range_by_extending
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(baseWritingDirectionForPosition:inDirection:),
                ti_base_writing_direction
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> isize,
            );
            builder.add_method(
                sel!(setBaseWritingDirection:forRange:),
                ti_set_base_writing_direction
                    as extern "C" fn(*mut AnyObject, Sel, isize, *mut AnyObject),
            );
            builder.add_method(
                sel!(firstRectForRange:),
                ti_first_rect_for_range
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> CGRect,
            );
            builder.add_method(
                sel!(caretRectForPosition:),
                ti_caret_rect_for_position
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> CGRect,
            );
            builder.add_method(
                sel!(selectionRectsForRange:),
                ti_selection_rects_for_range
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(closestPositionToPoint:),
                ti_closest_position_to_point
                    as extern "C" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(closestPositionToPoint:withinRange:),
                ti_closest_position_to_point_in_range
                    as extern "C" fn(*mut AnyObject, Sel, CGPoint, *mut AnyObject) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(characterRangeAtPoint:),
                ti_character_range_at_point
                    as extern "C" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(beginFloatingCursorAtPoint:),
                ti_begin_floating_cursor as extern "C" fn(*mut AnyObject, Sel, CGPoint),
            );
            builder.add_method(
                sel!(updateFloatingCursorAtPoint:),
                ti_update_floating_cursor as extern "C" fn(*mut AnyObject, Sel, CGPoint),
            );
            builder.add_method(
                sel!(endFloatingCursor),
                ti_end_floating_cursor as extern "C" fn(*mut AnyObject, Sel),
            );
        }
        builder.register()
    })
}

unsafe fn bridge_ptr(obj: &AnyObject) -> *mut TextInputBridge {
    let Some(ivar) = obj.class().instance_variable(INPUT_BRIDGE_IVAR) else {
        return ptr::null_mut();
    };
    let raw: *mut c_void = unsafe { *ivar.load::<*mut c_void>(obj) };
    raw.cast::<TextInputBridge>()
}

unsafe fn set_bridge_ptr(obj: &mut AnyObject, ptr: *mut TextInputBridge) {
    if let Some(ivar) = obj.class().instance_variable(INPUT_BRIDGE_IVAR) {
        unsafe { *ivar.load_mut::<*mut c_void>(obj) = ptr.cast::<c_void>() };
    }
}

unsafe fn with_bridge<R>(this: *mut AnyObject, f: impl FnOnce(&TextInputBridge) -> R) -> Option<R> {
    if this.is_null() {
        return None;
    }
    let ptr = unsafe { bridge_ptr(&*this) };
    if ptr.is_null() {
        return None;
    }
    Some(f(unsafe { &*ptr }))
}

unsafe fn read_ns_string(raw: *mut NSString) -> String {
    if raw.is_null() {
        String::new()
    } else {
        unsafe { (&*raw).to_string() }
    }
}

// ── UIResponder & lifecycle callbacks ───────────────────────────────────────────────────────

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

// ── UITextInputTraits getters ───────────────────────────────────────────────────────────────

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

// ── UIKeyInput methods ──────────────────────────────────────────────────────────────────────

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
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return;
    };
    let s = unsafe { read_ns_string(text) };
    unsafe { mutate_text_session(&view, sid, |doc| doc.insert_text(&s)) };
}

extern "C" fn ti_delete_backward(this: *mut AnyObject, _cmd: Sel) {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return;
    };
    unsafe { mutate_text_session(&view, sid, |doc| doc.delete_backward()) };
}

// ── UITextInput text, selection & marked text ───────────────────────────────────────────────

extern "C" fn ti_text_in_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
) -> *mut NSString {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return ptr::null_mut();
    };
    let Some(s) = (unsafe { query_text_session(&view, sid, |s| s.doc.text_in_range(start, end)) }) else {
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
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return;
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return;
    };
    let s = unsafe { read_ns_string(text) };
    unsafe { mutate_text_session(&view, sid, |doc| doc.replace_range(start, end, &s)) };
}

extern "C" fn ti_selected_text_range(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe { query_text_session(&view, sid, |s| s.doc.selected_range_utf16()) }) else {
        return ptr::null_mut();
    };
    unsafe { return_range(sid, start, end) }
}

extern "C" fn ti_set_selected_text_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
) {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return;
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return;
    };
    unsafe { mutate_text_session(&view, sid, |doc| doc.set_selected_range(start, end)) };
}

extern "C" fn ti_marked_text_range(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe { query_text_session(&view, sid, |s| s.doc.marked_range_utf16()).flatten() }) else {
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

extern "C" fn ti_set_marked_text_style(
    this: *mut AnyObject,
    _cmd: Sel,
    style: *mut AnyObject,
) {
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
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return;
    };
    let s = unsafe { read_ns_string(marked_text) };
    let loc = selected_range.location;
    let len = selected_range.length;
    unsafe { mutate_text_session(&view, sid, |doc| doc.set_marked_text(&s, (loc, len))) };
}

extern "C" fn ti_unmark_text(this: *mut AnyObject, _cmd: Sel) {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return;
    };
    unsafe { mutate_text_session(&view, sid, |doc| doc.unmark_text()) };
}

// ── UITextInput positions & comparisons ─────────────────────────────────────────────────────

extern "C" fn ti_beginning_of_document(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    let Some((_view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    unsafe { return_position(sid, 0) }
}

extern "C" fn ti_end_of_document(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let len = unsafe { query_text_session(&view, sid, |s| s.doc.utf16_len()) }.unwrap_or(0);
    unsafe { return_position(sid, len) }
}

extern "C" fn ti_text_range_from_to(
    this: *mut AnyObject,
    _cmd: Sel,
    from: *mut AnyObject,
    to: *mut AnyObject,
) -> *mut AnyObject {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let (Some(a), Some(b)) = (
        unsafe { read_position_for(from, sid) },
        unsafe { read_position_for(to, sid) },
    ) else {
        return ptr::null_mut();
    };
    let len = unsafe { query_text_session(&view, sid, |s| s.doc.utf16_len()) }.unwrap_or(0);
    unsafe { return_range(sid, a.min(len), b.min(len)) }
}

extern "C" fn ti_position_from_offset(
    this: *mut AnyObject,
    _cmd: Sel,
    position: *mut AnyObject,
    offset: isize,
) -> *mut AnyObject {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let Some(pos) = (unsafe { read_position_for(position, sid) }) else {
        return ptr::null_mut();
    };
    let Some(next) = (unsafe { query_text_session(&view, sid, |s| s.doc.position_from_offset(pos, offset)).flatten() }) else {
        return ptr::null_mut();
    };
    unsafe { return_position(sid, next) }
}

extern "C" fn ti_position_from_direction(
    this: *mut AnyObject,
    cmd: Sel,
    position: *mut AnyObject,
    direction: isize,
    offset: isize,
) -> *mut AnyObject {
    let signed = match direction {
        UI_TEXT_LAYOUT_DIRECTION_LEFT | UI_TEXT_LAYOUT_DIRECTION_UP => offset.saturating_neg(),
        UI_TEXT_LAYOUT_DIRECTION_RIGHT | UI_TEXT_LAYOUT_DIRECTION_DOWN => offset,
        _ => return ptr::null_mut(),
    };
    ti_position_from_offset(this, cmd, position, signed)
}

extern "C" fn ti_compare_position(
    this: *mut AnyObject,
    _cmd: Sel,
    first: *mut AnyObject,
    second: *mut AnyObject,
) -> isize {
    let Some(sid) = (unsafe { with_bridge(this, |b| (!b.retired.get()).then_some(b.session_id)).flatten() }) else {
        return NS_ORDERED_SAME;
    };
    let (Some(a), Some(b)) = (
        unsafe { read_position_for(first, sid) },
        unsafe { read_position_for(second, sid) },
    ) else {
        return NS_ORDERED_SAME;
    };
    match a.cmp(&b) {
        std::cmp::Ordering::Less => NS_ORDERED_ASCENDING,
        std::cmp::Ordering::Equal => NS_ORDERED_SAME,
        std::cmp::Ordering::Greater => NS_ORDERED_DESCENDING,
    }
}

extern "C" fn ti_offset_from_to(
    this: *mut AnyObject,
    _cmd: Sel,
    from: *mut AnyObject,
    to: *mut AnyObject,
) -> isize {
    let Some(sid) = (unsafe { with_bridge(this, |b| (!b.retired.get()).then_some(b.session_id)).flatten() }) else {
        return 0;
    };
    let (Some(a), Some(b)) = (
        unsafe { read_position_for(from, sid) },
        unsafe { read_position_for(to, sid) },
    ) else {
        return 0;
    };
    (b as isize).saturating_sub(a as isize)
}

// ── UITextInput delegate & tokenizer ────────────────────────────────────────────────────────

extern "C" fn ti_input_delegate(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    unsafe {
        with_bridge(this, |b| {
            b.delegate()
                .map_or(ptr::null_mut(), Retained::autorelease_return)
        })
        .unwrap_or(ptr::null_mut())
    }
}

extern "C" fn ti_set_input_delegate(
    this: *mut AnyObject,
    _cmd: Sel,
    delegate: *mut AnyObject,
) {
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
            if let Some(existing) = b.tokenizer.borrow().as_ref() {
                return Retained::autorelease_return(Retained::clone(existing));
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
            *b.tokenizer.borrow_mut() = Some(tok);
            out
        })
        .unwrap_or(ptr::null_mut())
    }
}

// ── UITextInput layout, direction & geometry ────────────────────────────────────────────────

extern "C" fn ti_position_within_range_farthest(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
    direction: isize,
) -> *mut AnyObject {
    let Some(sid) = (unsafe { with_bridge(this, |b| (!b.retired.get()).then_some(b.session_id)).flatten() }) else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return ptr::null_mut();
    };
    let pos = match direction {
        UI_TEXT_LAYOUT_DIRECTION_LEFT | UI_TEXT_LAYOUT_DIRECTION_UP => start,
        _ => end,
    };
    unsafe { return_position(sid, pos) }
}

extern "C" fn ti_character_range_by_extending(
    this: *mut AnyObject,
    _cmd: Sel,
    position: *mut AnyObject,
    direction: isize,
) -> *mut AnyObject {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let Some(pos) = (unsafe { read_position_for(position, sid) }) else {
        return ptr::null_mut();
    };
    let len = unsafe { query_text_session(&view, sid, |s| s.doc.utf16_len()) }.unwrap_or(0);
    let pos = pos.min(len);
    let (start, end) = match direction {
        UI_TEXT_LAYOUT_DIRECTION_LEFT | UI_TEXT_LAYOUT_DIRECTION_UP => (0, pos),
        _ => (pos, len),
    };
    unsafe { return_range(sid, start, end) }
}

extern "C" fn ti_base_writing_direction(
    _this: *mut AnyObject,
    _cmd: Sel,
    _position: *mut AnyObject,
    _direction: isize,
) -> isize {
    NS_WRITING_DIRECTION_LEFT_TO_RIGHT
}

extern "C" fn ti_set_base_writing_direction(
    _this: *mut AnyObject,
    _cmd: Sel,
    _writing_direction: isize,
    _range: *mut AnyObject,
) {
}

fn to_cg_rect(rect: [f32; 4]) -> CGRect {
    let r = geometry::sanitize_caret_rect(rect);
    CGRect {
        origin: CGPoint {
            x: r[0] as CGFloat,
            y: r[1] as CGFloat,
        },
        size: CGSize {
            width: r[2] as CGFloat,
            height: r[3] as CGFloat,
        },
    }
}

extern "C" fn ti_first_rect_for_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
) -> CGRect {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return to_cg_rect([0.0; 4]);
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return to_cg_rect([0.0; 4]);
    };
    let rect = unsafe {
        query_text_session(&view, sid, |s| {
            geometry::first_rect_for_range(&s.doc, &s.lines, s.caret_rect, start, end)
        })
    }
    .unwrap_or([0.0; 4]);
    to_cg_rect(rect)
}

extern "C" fn ti_caret_rect_for_position(
    this: *mut AnyObject,
    _cmd: Sel,
    position: *mut AnyObject,
) -> CGRect {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return to_cg_rect([0.0; 4]);
    };
    let Some(pos) = (unsafe { read_position_for(position, sid) }) else {
        return to_cg_rect([0.0; 4]);
    };
    let rect = unsafe {
        query_text_session(&view, sid, |s| {
            geometry::caret_rect_for_position(&s.doc, &s.lines, s.caret_rect, pos)
        })
    }
    .unwrap_or([0.0; 4]);
    to_cg_rect(rect)
}

extern "C" fn ti_selection_rects_for_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
) -> *mut AnyObject {
    let rects = (|| {
        let (view, sid) =
            unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }?;
        let (start, end) = unsafe { read_range_for(range, sid) }?;
        unsafe {
            query_text_session(&view, sid, |s| {
                geometry::selection_rects_for_range(&s.doc, &s.lines, start, end)
            })
        }
    })()
    .unwrap_or_default();
    // SAFETY: main-thread autoreleased `NSArray<RuneTextSelectionRect *>`.
    unsafe { geometry::make_selection_rects_array(&rects) }
}

extern "C" fn ti_closest_position_to_point(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
) -> *mut AnyObject {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let pos = unsafe {
        query_text_session(&view, sid, |s| {
            geometry::closest_position_to_point(
                &s.doc,
                &s.lines,
                (point.x as f32, point.y as f32),
                None,
            )
        })
    }
    .unwrap_or(0);
    unsafe { return_position(sid, pos) }
}

extern "C" fn ti_closest_position_to_point_in_range(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
    range: *mut AnyObject,
) -> *mut AnyObject {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return ptr::null_mut();
    };
    let pos = unsafe {
        query_text_session(&view, sid, |s| {
            geometry::closest_position_to_point(
                &s.doc,
                &s.lines,
                (point.x as f32, point.y as f32),
                Some((start, end)),
            )
        })
    }
    .unwrap_or(start);
    unsafe { return_position(sid, pos) }
}

extern "C" fn ti_character_range_at_point(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
) -> *mut AnyObject {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe {
        query_text_session(&view, sid, |s| {
            geometry::character_range_at_point(&s.doc, &s.lines, (point.x as f32, point.y as f32))
        })
        .flatten()
    }) else {
        return ptr::null_mut();
    };
    unsafe { return_range(sid, start, end) }
}

extern "C" fn ti_begin_floating_cursor(this: *mut AnyObject, _cmd: Sel, point: CGPoint) {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return;
    };
    unsafe { handle_floating_cursor_begin(&view, sid, (point.x as f32, point.y as f32)) };
}

extern "C" fn ti_update_floating_cursor(this: *mut AnyObject, _cmd: Sel, point: CGPoint) {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return;
    };
    unsafe { handle_floating_cursor_update(&view, sid, (point.x as f32, point.y as f32)) };
}

extern "C" fn ti_end_floating_cursor(this: *mut AnyObject, _cmd: Sel) {
    let Some((view, sid)) = (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }) else {
        return;
    };
    unsafe { handle_floating_cursor_end(&view, sid) };
}

// ── TextInputHost (lives on ViewCell outside `cell.inner`) ─────────────────────────────────

/// Owns the currently attached hidden `RuneTextInput` subview for one `RuneView`.
#[derive(Default)]
pub(in crate::platform::ios) struct TextInputHost {
    current: Option<(SessionId, Retained<AnyObject>)>,
}

impl TextInputHost {
    /// Returns `true` when the active `RuneTextInput` subview currently holds UIKit first
    /// responder (so `RuneView` must not steal first responder on touch-down).
    pub(in crate::platform::ios) unsafe fn is_first_responder(&self) -> bool {
        let Some((_, responder)) = self.current.as_ref() else {
            return false;
        };
        let is_first: Bool = unsafe { msg_send![&**responder, isFirstResponder] };
        is_first.as_bool()
    }

    /// Creates a fresh hidden `RuneTextInput` attached to `view` for `(id, traits)`.
    unsafe fn spawn_responder(
        view: &AnyObject,
        slot: Arc<WakeSlot>,
        id: SessionId,
        traits: TextTraits,
    ) -> Option<Retained<AnyObject>> {
        let cls = rune_text_input_class();
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };
        let alloc: *mut AnyObject = unsafe { msg_send![cls, alloc] };
        let raw: *mut AnyObject = unsafe { msg_send![alloc, initWithFrame: frame] };
        let responder = unsafe { Retained::from_raw(raw)? };
        let bridge = Box::into_raw(Box::new(TextInputBridge {
            slot,
            session_id: id,
            retired: Cell::new(false),
            traits: Cell::new(traits),
            input_delegate: RefCell::new(None),
            marked_text_style: RefCell::new(None),
            tokenizer: RefCell::new(None),
        }));
        unsafe {
            set_bridge_ptr(&mut *Retained::as_ptr(&responder).cast_mut(), bridge);
            let _: () = msg_send![&*responder, setUserInteractionEnabled: false];
            let _: () = msg_send![&*responder, setOpaque: false];
            let _: () = msg_send![&*responder, setIsAccessibilityElement: false];
            let _: () = msg_send![&*responder, setAccessibilityElementsHidden: true];
            let _: () = msg_send![view, addSubview: &*responder];
        }
        Some(responder)
    }
}

/// Applies `SessionEffect`s on the UIKit main thread AFTER releasing `cell.inner`.
///
/// Retires any outgoing responder BEFORE moving first responder so synchronous UIKit callbacks
/// (`unmarkText`, `insertText:`, `deleteBackward`, `resignFirstResponder`) sent to the old
/// responder during transition reach nothing.
pub(in crate::platform::ios) unsafe fn apply_effects(
    host_cell: &RefCell<TextInputHost>,
    view: &AnyObject,
    slot: &Arc<WakeSlot>,
    effects: Vec<SessionEffect>,
    allow_reclaim_view_responder: bool,
) {
    if effects.is_empty() {
        return;
    }
    let mut retired_to_remove: Vec<(Retained<AnyObject>, bool)> = Vec::new();

    for effect in effects {
        match effect {
            SessionEffect::RetireResponder { id, resign } => {
                let taken = {
                    let Ok(mut host) = host_cell.try_borrow_mut() else {
                        continue;
                    };
                    if host.current.as_ref().is_some_and(|(cur_id, _)| *cur_id == id) {
                        host.current.take().map(|(_, obj)| obj)
                    } else {
                        None
                    }
                };
                if let Some(old) = taken {
                    // Mark retired FIRST before any UIKit message can fire back into `old`.
                    unsafe {
                        let _ = with_bridge(Retained::as_ptr(&old).cast_mut(), |b| {
                            b.retired.set(true);
                        });
                    }
                    retired_to_remove.push((old, resign));
                }
            }
            SessionEffect::OpenResponder { id, traits } => {
                let Some(responder) =
                    (unsafe { TextInputHost::spawn_responder(view, Arc::clone(slot), id, traits) })
                else {
                    continue;
                };
                let prev = {
                    let Ok(mut host) = host_cell.try_borrow_mut() else {
                        unsafe {
                            let _: () = msg_send![&*responder, removeFromSuperview];
                        }
                        continue;
                    };
                    host.current.replace((id, Retained::clone(&responder)))
                };
                if let Some((_, old)) = prev {
                    unsafe {
                        let _ = with_bridge(Retained::as_ptr(&old).cast_mut(), |b| {
                            b.retired.set(true);
                        });
                    }
                    retired_to_remove.push((old, false));
                }
                // SAFETY: neither `cell.inner` nor `host_cell` is borrowed during UIKit's
                // synchronous `becomeFirstResponder` callbacks.
                let _: Bool = unsafe { msg_send![&*responder, becomeFirstResponder] };
            }
            SessionEffect::ReopenResponder { id } => {
                let responder = {
                    let Ok(host) = host_cell.try_borrow() else {
                        continue;
                    };
                    host.current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj))
                };
                if let Some(responder) = responder {
                    let _: Bool = unsafe { msg_send![&*responder, becomeFirstResponder] };
                }
            }
            SessionEffect::ReloadTraits { id, traits } => {
                let responder = {
                    let Ok(host) = host_cell.try_borrow() else {
                        continue;
                    };
                    host.current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj))
                };
                if let Some(responder) = responder {
                    unsafe {
                        let _ = with_bridge(Retained::as_ptr(&responder).cast_mut(), |b| {
                            b.traits.set(traits);
                        });
                        let _: () = msg_send![&*responder, reloadInputViews];
                    }
                }
            }
            SessionEffect::NotifyDocumentChanged { id } => {
                let responder = {
                    let Ok(host) = host_cell.try_borrow() else {
                        continue;
                    };
                    host.current
                        .as_ref()
                        .filter(|(cur_id, _)| *cur_id == id)
                        .map(|(_, obj)| Retained::clone(obj))
                };
                if let Some(responder) = responder {
                    let delegate = unsafe {
                        with_bridge(Retained::as_ptr(&responder).cast_mut(), |b| b.delegate())
                            .flatten()
                    };
                    if let Some(delegate) = delegate {
                        unsafe {
                            let _: () = msg_send![&*delegate, selectionWillChange: &*responder];
                            let _: () = msg_send![&*delegate, textWillChange: &*responder];
                            let _: () = msg_send![&*delegate, textDidChange: &*responder];
                            let _: () = msg_send![&*delegate, selectionDidChange: &*responder];
                        }
                    }
                }
            }
        }
    }

    // Tear down retired responders AFTER any new responder became first responder so the
    // keyboard transitions smoothly between fields without dismissing and re-presenting.
    for (old, resign) in retired_to_remove {
        let was_first: Bool = unsafe { msg_send![&*old, isFirstResponder] };
        if resign && was_first.as_bool() {
            let _: Bool = unsafe { msg_send![&*old, resignFirstResponder] };
        }
        unsafe {
            let _: () = msg_send![&*old, removeFromSuperview];
        }
        if resign && was_first.as_bool() && allow_reclaim_view_responder {
            let window: *mut AnyObject = unsafe { msg_send![view, window] };
            if !window.is_null() {
                unsafe { presses::ensure_first_responder(view as *const AnyObject as *mut AnyObject) };
            }
        }
    }
}
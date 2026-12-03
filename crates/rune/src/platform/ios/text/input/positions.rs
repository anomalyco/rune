//! `RuneTextPosition` (`UITextPosition` subclass) and `RuneTextRange` (`UITextRange` subclass)
//! encoding UTF-16 code-unit offsets scoped to a [`SessionId`].

#![allow(unsafe_code)]

use std::ffi::CStr;
use std::ptr;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};

use crate::platform::ios::text::session::SessionId;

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

pub(super) unsafe fn read_position_for(obj: *mut AnyObject, expected: SessionId) -> Option<usize> {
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

pub(super) unsafe fn return_position(session_id: SessionId, offset: usize) -> *mut AnyObject {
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

pub(super) unsafe fn read_range_for(
    obj: *mut AnyObject,
    expected: SessionId,
) -> Option<(usize, usize)> {
    let (sid, start, end) = unsafe { read_range(obj)? };
    (sid == expected).then_some((start, end))
}

unsafe fn make_range(
    session_id: SessionId,
    start: usize,
    end: usize,
) -> Option<Retained<AnyObject>> {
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

pub(super) unsafe fn return_range(
    session_id: SessionId,
    start: usize,
    end: usize,
) -> *mut AnyObject {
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

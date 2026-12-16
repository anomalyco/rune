//! `RuneTextPosition` (`UITextPosition` subclass) and `RuneTextRange` (`UITextRange` subclass)
//! encoding UTF-16 code-unit offsets scoped to a [`SessionId`].

#![allow(unsafe_code)]

use std::ffi::CStr;
use std::ptr;
use std::sync::OnceLock;

use rune_objc::{
    AnyObject, BOOL, Class, NO, Retained, Sel, YES, from_objc_bool, ivar_ptr_mut, msg_send,
    objc_bool, sel,
};

use crate::platform::ios::host::objc::{add_method, rune_subclass};
use crate::platform::ios::text::session::SessionId;

// ── RuneTextPosition (`UITextPosition` subclass) ────────────────────────────────────────────

const POS_SESSION_IVAR: &CStr = c"_runeSessionId";
const POS_OFFSET_IVAR: &CStr = c"_runeOffset";

fn rune_text_position_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneTextPosition", c"UITextPosition", |builder| {
        // SAFETY: ivar and method signatures match `NSObject` (`isEqual:`, `hash`).
        unsafe {
            builder.add_ivar::<u64>(POS_SESSION_IVAR, c"Q");
            builder.add_ivar::<usize>(POS_OFFSET_IVAR, c"Q");
            add_method!(builder, sel!(isEqual:), c"B@:@", pos_is_equal => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(hash), c"Q@:", pos_hash => extern "C-unwind" fn(*mut AnyObject, Sel) -> usize);
        }
    })
}

unsafe fn read_position(obj: *mut AnyObject) -> Option<(SessionId, usize)> {
    if obj.is_null() {
        return None;
    }
    let cls = rune_text_position_class();
    // SAFETY: `obj` is a non-null Objective-C object on the main thread.
    let is_kind: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(cls)] };
    if !from_objc_bool(is_kind) {
        return None;
    }
    // SAFETY: `obj` is verified to be an instance of `RuneTextPosition`.
    let sid = unsafe { ivar_ptr_mut::<u64>(obj, POS_SESSION_IVAR)?.read() };
    // SAFETY: `obj` is verified to be an instance of `RuneTextPosition`.
    let offset = unsafe { ivar_ptr_mut::<usize>(obj, POS_OFFSET_IVAR)?.read() };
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
    // SAFETY: `raw` is null or a +1 owned instance from `+new`.
    let obj = unsafe { Retained::from_retained(raw)? };
    let obj_ptr = obj.as_ptr();
    // SAFETY: `obj` is a freshly allocated `RuneTextPosition`.
    if let Some(slot) = unsafe { ivar_ptr_mut::<u64>(obj_ptr, POS_SESSION_IVAR) } {
        // SAFETY: `slot` points to the exclusively owned `u64` ivar on `obj`.
        unsafe { slot.write(session_id.0) };
    }
    // SAFETY: `obj` is a freshly allocated `RuneTextPosition`.
    if let Some(slot) = unsafe { ivar_ptr_mut::<usize>(obj_ptr, POS_OFFSET_IVAR) } {
        // SAFETY: `slot` points to the exclusively owned `usize` ivar on `obj`.
        unsafe { slot.write(offset) };
    }
    Some(obj)
}

pub(super) unsafe fn return_position(session_id: SessionId, offset: usize) -> *mut AnyObject {
    // SAFETY: `Retained::autorelease` returns an autoreleased (+0) object per Cocoa ABI.
    unsafe { make_position(session_id, offset) }.map_or(ptr::null_mut(), Retained::autorelease)
}

extern "C-unwind" fn pos_is_equal(this: *mut AnyObject, _cmd: Sel, other: *mut AnyObject) -> BOOL {
    if this == other {
        return YES;
    }
    // SAFETY: main-thread `NSObject` equality check.
    let (Some(a), Some(b)) = (unsafe { read_position(this) }, unsafe { read_position(other) })
    else {
        return NO;
    };
    objc_bool(a == b)
}

extern "C-unwind" fn pos_hash(this: *mut AnyObject, _cmd: Sel) -> usize {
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

fn rune_text_range_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneTextRange", c"UITextRange", |builder| {
        // SAFETY: ivar and method signatures match `UITextRange` and `NSObject`.
        unsafe {
            builder.add_ivar::<u64>(RANGE_SESSION_IVAR, c"Q");
            builder.add_ivar::<usize>(RANGE_START_IVAR, c"Q");
            builder.add_ivar::<usize>(RANGE_END_IVAR, c"Q");
            add_method!(builder, sel!(isEmpty), c"B@:", range_is_empty => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL);
            add_method!(builder, sel!(start), c"@@:", range_start => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
            add_method!(builder, sel!(end), c"@@:", range_end => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
            add_method!(builder, sel!(isEqual:), c"B@:@", range_is_equal => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL);
            add_method!(builder, sel!(hash), c"Q@:", range_hash => extern "C-unwind" fn(*mut AnyObject, Sel) -> usize);
        }
    })
}

unsafe fn read_range(obj: *mut AnyObject) -> Option<(SessionId, usize, usize)> {
    if obj.is_null() {
        return None;
    }
    let cls = rune_text_range_class();
    // SAFETY: `obj` is a non-null Objective-C object on the main thread.
    let is_kind: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(cls)] };
    if !from_objc_bool(is_kind) {
        return None;
    }
    // SAFETY: `obj` is verified to be an instance of `RuneTextRange`.
    let sid = unsafe { ivar_ptr_mut::<u64>(obj, RANGE_SESSION_IVAR)?.read() };
    // SAFETY: `obj` is verified to be an instance of `RuneTextRange`.
    let start = unsafe { ivar_ptr_mut::<usize>(obj, RANGE_START_IVAR)?.read() };
    // SAFETY: `obj` is verified to be an instance of `RuneTextRange`.
    let end = unsafe { ivar_ptr_mut::<usize>(obj, RANGE_END_IVAR)?.read() };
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
    // SAFETY: `raw` is null or a +1 owned instance from `+new`.
    let obj = unsafe { Retained::from_retained(raw)? };
    let obj_ptr = obj.as_ptr();
    // SAFETY: `obj` is a freshly allocated `RuneTextRange`.
    if let Some(slot) = unsafe { ivar_ptr_mut::<u64>(obj_ptr, RANGE_SESSION_IVAR) } {
        // SAFETY: `slot` points to the exclusively owned `u64` ivar on `obj`.
        unsafe { slot.write(session_id.0) };
    }
    // SAFETY: `obj` is a freshly allocated `RuneTextRange`.
    if let Some(slot) = unsafe { ivar_ptr_mut::<usize>(obj_ptr, RANGE_START_IVAR) } {
        // SAFETY: `slot` points to the exclusively owned `usize` ivar on `obj`.
        unsafe { slot.write(a) };
    }
    // SAFETY: `obj` is a freshly allocated `RuneTextRange`.
    if let Some(slot) = unsafe { ivar_ptr_mut::<usize>(obj_ptr, RANGE_END_IVAR) } {
        // SAFETY: `slot` points to the exclusively owned `usize` ivar on `obj`.
        unsafe { slot.write(b) };
    }
    Some(obj)
}

pub(super) unsafe fn return_range(
    session_id: SessionId,
    start: usize,
    end: usize,
) -> *mut AnyObject {
    // SAFETY: `Retained::autorelease` returns an autoreleased (+0) object per Cocoa ABI.
    unsafe { make_range(session_id, start, end) }.map_or(ptr::null_mut(), Retained::autorelease)
}

extern "C-unwind" fn range_is_empty(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    // SAFETY: `this` is a live `RuneTextRange`.
    let Some((_, start, end)) = (unsafe { read_range(this) }) else {
        return YES;
    };
    objc_bool(start == end)
}

extern "C-unwind" fn range_start(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneTextRange`.
    let Some((sid, start, _)) = (unsafe { read_range(this) }) else {
        return ptr::null_mut();
    };
    // SAFETY: `return_position` returns a nullable autoreleased `RuneTextPosition *`.
    unsafe { return_position(sid, start) }
}

extern "C-unwind" fn range_end(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneTextRange`.
    let Some((sid, _, end)) = (unsafe { read_range(this) }) else {
        return ptr::null_mut();
    };
    // SAFETY: `return_position` returns a nullable autoreleased `RuneTextPosition *`.
    unsafe { return_position(sid, end) }
}

extern "C-unwind" fn range_is_equal(
    this: *mut AnyObject,
    _cmd: Sel,
    other: *mut AnyObject,
) -> BOOL {
    if this == other {
        return YES;
    }
    // SAFETY: main-thread `NSObject` equality check.
    let (Some(a), Some(b)) = (unsafe { read_range(this) }, unsafe { read_range(other) }) else {
        return NO;
    };
    objc_bool(a == b)
}

extern "C-unwind" fn range_hash(this: *mut AnyObject, _cmd: Sel) -> usize {
    let Some((sid, start, end)) = (unsafe { read_range(this) }) else {
        return 0;
    };
    (sid.0 as usize)
        .wrapping_mul(31)
        .wrapping_add(start)
        .wrapping_mul(31)
        .wrapping_add(end)
}

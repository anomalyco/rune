//! Objective-C `AVSpeechSynthesizerDelegate` bridge (`RuneSpeechDelegate`).

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::CStr;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, OnceLock};

use rune_objc::runtime::objc_getProtocol;
use rune_objc::{AnyObject, Class, ClassBuilder, Imp, NSRange, Sel, class, lookup_class, msg_send, sel};

use crate::machine::SpeechSink;
use crate::model::UtteranceId;
use crate::utf16::Utf16Map;

struct UtteranceEntry {
    id: UtteranceId,
    map: Utf16Map,
}

struct DelegateSlot {
    sink: SpeechSink,
    utterances: HashMap<usize, UtteranceEntry>,
}

static REGISTRY: OnceLock<Mutex<HashMap<usize, DelegateSlot>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<usize, DelegateSlot>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn register_delegate(delegate_ptr: usize, sink: SpeechSink) {
    let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
    map.insert(delegate_ptr, DelegateSlot { sink, utterances: HashMap::new() });
}

pub(super) fn unregister_delegate(delegate_ptr: usize) {
    let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
    map.remove(&delegate_ptr);
}

pub(super) fn register_utterance(
    delegate_ptr: usize,
    utterance_ptr: usize,
    id: UtteranceId,
    map: Utf16Map,
) {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = reg.get_mut(&delegate_ptr) {
        slot.utterances.insert(utterance_ptr, UtteranceEntry { id, map });
    }
}

pub(super) fn clear_utterances(delegate_ptr: usize) {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = reg.get_mut(&delegate_ptr) {
        slot.utterances.clear();
    }
}

fn lookup(delegate_ptr: usize, utterance_ptr: usize, remove: bool) -> Option<(SpeechSink, UtteranceId)> {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let slot = reg.get_mut(&delegate_ptr)?;
    let id = if remove {
        slot.utterances.remove(&utterance_ptr)?.id
    } else {
        slot.utterances.get(&utterance_ptr)?.id
    };
    Some((slot.sink.clone(), id))
}

fn lookup_word(
    delegate_ptr: usize,
    utterance_ptr: usize,
    range: NSRange,
) -> Option<(SpeechSink, UtteranceId, std::ops::Range<usize>)> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let slot = reg.get(&delegate_ptr)?;
    let entry = slot.utterances.get(&utterance_ptr)?;
    let mapped = entry.map.checked_range(range.location, range.length)?;
    Some((slot.sink.clone(), entry.id, mapped))
}

unsafe extern "C-unwind" fn did_start(
    this: *mut AnyObject,
    _cmd: Sel,
    _synth: *mut AnyObject,
    utterance: *mut AnyObject,
) {
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        if let Some((sink, id)) = lookup(this as usize, utterance as usize, false) {
            sink.on_started(id);
        }
    })).is_ok();
}

unsafe extern "C-unwind" fn will_speak_range(
    this: *mut AnyObject,
    _cmd: Sel,
    _synth: *mut AnyObject,
    character_range: NSRange,
    utterance: *mut AnyObject,
) {
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        if let Some((sink, id, byte_range)) =
            lookup_word(this as usize, utterance as usize, character_range)
        {
            sink.on_word(id, byte_range);
        }
    })).is_ok();
}

unsafe extern "C-unwind" fn did_pause(
    this: *mut AnyObject,
    _cmd: Sel,
    _synth: *mut AnyObject,
    utterance: *mut AnyObject,
) {
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        if let Some((sink, id)) = lookup(this as usize, utterance as usize, false) {
            sink.on_paused(id);
        }
    })).is_ok();
}

unsafe extern "C-unwind" fn did_continue(
    this: *mut AnyObject,
    _cmd: Sel,
    _synth: *mut AnyObject,
    utterance: *mut AnyObject,
) {
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        if let Some((sink, id)) = lookup(this as usize, utterance as usize, false) {
            sink.on_resumed(id);
        }
    })).is_ok();
}

unsafe extern "C-unwind" fn did_finish(
    this: *mut AnyObject,
    _cmd: Sel,
    _synth: *mut AnyObject,
    utterance: *mut AnyObject,
) {
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        if let Some((sink, id)) = lookup(this as usize, utterance as usize, true) {
            sink.on_finished(id);
        }
    })).is_ok();
}

unsafe extern "C-unwind" fn did_cancel(
    this: *mut AnyObject,
    _cmd: Sel,
    _synth: *mut AnyObject,
    utterance: *mut AnyObject,
) {
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        if let Some((sink, id)) = lookup(this as usize, utterance as usize, true) {
            sink.on_cancelled(id);
        }
    })).is_ok();
}

pub(super) fn delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        const NAME: &CStr = c"RuneSpeechDelegate";
        if let Some(existing) = lookup_class(NAME) {
            return existing;
        }
        let Some(mut b) = ClassBuilder::new(class!(NSObject), NAME) else {
            return lookup_class(NAME).unwrap_or_else(|| class!(NSObject));
        };
        // SAFETY: `objc_getProtocol` accepts a NUL-terminated ASCII name and returns either null
        // or a process-global `Protocol` descriptor valid for `'static`.
        if let Some(proto) =
            unsafe { objc_getProtocol(c"AVSpeechSynthesizerDelegate".as_ptr()).as_ref() }
        {
            b.add_protocol(proto);
        }
        type UtteranceImp =
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);
        type RangeImp = unsafe extern "C-unwind" fn(
            *mut AnyObject,
            Sel,
            *mut AnyObject,
            NSRange,
            *mut AnyObject,
        );
        // SAFETY: All six callbacks match `AVSpeechSynthesizerDelegate`'s Objective-C
        // ABI and parameter encodings (`*mut AnyObject`, `Sel`, `NSRange`), and catch
        // any Rust panic before returning across FFI.
        unsafe {
            b.add_method(
                sel!(speechSynthesizer:didStartSpeechUtterance:),
                mem::transmute::<UtteranceImp, Imp>(did_start),
                c"v@:@@",
            );
            b.add_method(
                sel!(speechSynthesizer:willSpeakRangeOfSpeechString:utterance:),
                mem::transmute::<RangeImp, Imp>(will_speak_range),
                c"v@:@{_NSRange=QQ}@",
            );
            b.add_method(
                sel!(speechSynthesizer:didPauseSpeechUtterance:),
                mem::transmute::<UtteranceImp, Imp>(did_pause),
                c"v@:@@",
            );
            b.add_method(
                sel!(speechSynthesizer:didContinueSpeechUtterance:),
                mem::transmute::<UtteranceImp, Imp>(did_continue),
                c"v@:@@",
            );
            b.add_method(
                sel!(speechSynthesizer:didFinishSpeechUtterance:),
                mem::transmute::<UtteranceImp, Imp>(did_finish),
                c"v@:@@",
            );
            b.add_method(
                sel!(speechSynthesizer:didCancelSpeechUtterance:),
                mem::transmute::<UtteranceImp, Imp>(did_cancel),
                c"v@:@@",
            );
        }
        b.register()
    })
}

/// Converts a nullable `NSString*` pointer into a Rust `String`.
///
/// # Safety
/// `obj` must either be null or point to a live `NSString` instance.
pub(super) unsafe fn nsstring_to_string(obj: *mut AnyObject) -> Option<String> {
    if obj.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `obj` is a live `NSString`; `UTF8String` returns a
    // NUL-terminated UTF-8 pointer valid for the surrounding autorelease pool.
    let cptr: *const std::ffi::c_char = unsafe { msg_send![obj, UTF8String] };
    if cptr.is_null() {
        return None;
    }
    // SAFETY: `cptr` is a non-null NUL-terminated C string returned by `NSString::UTF8String`.
    Some(unsafe { CStr::from_ptr(cptr) }.to_string_lossy().into_owned())
}
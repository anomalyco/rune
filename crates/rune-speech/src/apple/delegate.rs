//! Objective-C `AVSpeechSynthesizerDelegate` bridge (`RuneSpeechDelegate`).

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::CStr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, OnceLock};

use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::NSRange;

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

extern "C" fn did_start(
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

extern "C" fn will_speak_range(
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

extern "C" fn did_pause(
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

extern "C" fn did_continue(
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

extern "C" fn did_finish(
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

extern "C" fn did_cancel(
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

pub(super) fn delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        const NAME: &CStr = c"RuneSpeechDelegate";
        if let Some(existing) = AnyClass::get(NAME) {
            return existing;
        }
        let Some(mut b) = ClassBuilder::new(NAME, class!(NSObject)) else {
            return AnyClass::get(NAME).unwrap_or_else(|| class!(NSObject));
        };
        if let Some(proto) = AnyProtocol::get(c"AVSpeechSynthesizerDelegate") {
            b.add_protocol(proto);
        }
        // SAFETY: All six callbacks match `AVSpeechSynthesizerDelegate`'s Objective-C
        // ABI and parameter encodings (`*mut AnyObject`, `Sel`, `NSRange`), and catch
        // any Rust panic before returning across FFI.
        unsafe {
            b.add_method(
                sel!(speechSynthesizer:didStartSpeechUtterance:),
                did_start as extern "C" fn(_, _, _, _),
            );
            b.add_method(
                sel!(speechSynthesizer:willSpeakRangeOfSpeechString:utterance:),
                will_speak_range as extern "C" fn(_, _, _, _, _),
            );
            b.add_method(
                sel!(speechSynthesizer:didPauseSpeechUtterance:),
                did_pause as extern "C" fn(_, _, _, _),
            );
            b.add_method(
                sel!(speechSynthesizer:didContinueSpeechUtterance:),
                did_continue as extern "C" fn(_, _, _, _),
            );
            b.add_method(
                sel!(speechSynthesizer:didFinishSpeechUtterance:),
                did_finish as extern "C" fn(_, _, _, _),
            );
            b.add_method(
                sel!(speechSynthesizer:didCancelSpeechUtterance:),
                did_cancel as extern "C" fn(_, _, _, _),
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
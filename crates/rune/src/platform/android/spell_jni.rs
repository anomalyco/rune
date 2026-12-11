//! Android JNI bridge connecting `rune_spell::android` with `dev.rune.RuneView` /
//! `dev.rune.RuneSpellChecker` (`SpellCheckerSession.getSentenceSuggestions`).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::Mutex;

use jni_sys::{
    JNI_FALSE, JNIEnv, JNINativeMethod, jint, jintArray, jlong, jmethodID, jobject, jobjectArray,
    jsize, jvalue,
};

use super::bridge::{
    LocalRef, from_jstring, jni_clear_exception, jni_delete_global_ref, jni_guard, jni_method,
    to_jstring_ref, with_jni_env,
};

/// Upper bound on misspelled spans accepted from a single JNI spellcheck callback.
const MAX_SPANS: usize = 512;
/// Upper bound on flattened suggestion strings accepted from a single JNI spellcheck callback.
const MAX_FLAT_SUGGESTIONS: usize = MAX_SPANS * 5;

struct SpellTarget {
    obj: jobject,
    request_spell_check: jmethodID,
}

// SAFETY: JNI global references and `jmethodID`s are process-wide and safe to access across
// threads through a thread-attached `JNIEnv*`.
unsafe impl Send for SpellTarget {}
// SAFETY: all mutations/destruction are synchronized by `SPELL_VIEW`.
unsafe impl Sync for SpellTarget {}

static SPELL_VIEW: Mutex<Option<SpellTarget>> = Mutex::new(None);

/// Returns the native JNI methods on `dev.rune.RuneView` for Android `SpellCheckerSession`
/// asynchronous spellcheck results.
pub(super) fn native_methods() -> [JNINativeMethod; 1] {
    [jni_method(
        c"nativeSpellCheckResult",
        c"(J[I[I[I[Ljava/lang/String;)V",
        native_spell_check_result as *const () as *mut c_void,
    )]
}

unsafe fn replace_spell_target(env: *mut JNIEnv, next: Option<SpellTarget>) {
    let old = {
        let mut guard = SPELL_VIEW.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *guard, next)
    };
    if let Some(prev) = old {
        // SAFETY: `env` is valid on this thread and `prev.obj` was created by `NewGlobalRef`.
        unsafe { jni_delete_global_ref(env, prev.obj) };
    }
}

/// Binds `RuneView.requestSpellCheck` as the process-wide `rune-spell` Android dispatcher.
pub(super) unsafe fn set_spell_target(
    env: *mut JNIEnv,
    view: jobject,
    request_spell_check: jmethodID,
) {
    if request_spell_check.is_null() {
        return;
    }
    // SAFETY: `env` and `view` are valid UI-thread JNI handles.
    let global = unsafe {
        let Some(new_global) = (**env).NewGlobalRef else { return };
        let g = new_global(env, view);
        if jni_clear_exception(env) || g.is_null() {
            return;
        }
        g
    };
    // SAFETY: `env` is valid on this thread and `global` is a live global ref.
    unsafe { replace_spell_target(env, Some(SpellTarget { obj: global, request_spell_check })) };
    crate::spell::android::set_dispatcher(Some(dispatch_spell_check));
    crate::spell::android::invalidate();
}

/// Detaches `RuneView.requestSpellCheck` and invalidates any in-flight spellcheck requests.
pub(super) unsafe fn clear_spell_target(env: *mut JNIEnv) {
    crate::spell::android::set_dispatcher(None);
    crate::spell::android::invalidate();
    // SAFETY: `env` is valid on this thread.
    unsafe { replace_spell_target(env, None) };
}

fn dispatch_spell_check(request_id: u64, text: &str, max_suggestions: usize) -> bool {
    let Ok(req_jlong) = jlong::try_from(request_id) else {
        return false;
    };
    let max_jint = jint::try_from(max_suggestions).unwrap_or(5);
    with_jni_env(|env| {
        // SAFETY: `env` is attached on this thread. Promote the cached view global ref to a
        // local ref under the lock so `SPELL_VIEW` is never held across the Java callback.
        unsafe {
            let (view_local, method) = {
                let guard = SPELL_VIEW.lock().unwrap_or_else(|e| e.into_inner());
                let Some(target) = guard.as_ref() else {
                    return false;
                };
                let Some(local) = LocalRef::promote(env, target.obj) else {
                    return false;
                };
                (local, target.request_spell_check)
            };
            let Some(jtext) = to_jstring_ref(env, text) else {
                return false;
            };
            let Some(call_bool) = (**env).CallBooleanMethodA else {
                return false;
            };
            let args = [
                jvalue { j: req_jlong },
                jvalue { l: jtext.obj() },
                jvalue { i: max_jint },
            ];
            let ok = call_bool(env, view_local.obj(), method, args.as_ptr());
            if jni_clear_exception(env) {
                return false;
            }
            ok != JNI_FALSE
        }
    })
    .unwrap_or(false)
}

unsafe fn read_jint_array_bounded(env: *mut JNIEnv, arr: jintArray, max_len: usize) -> Option<Vec<i32>> {
    if arr.is_null() {
        return Some(Vec::new());
    }
    // SAFETY: `env` and `arr` are valid JNI handles; `GetIntArrayRegion` writes `count` ints.
    unsafe {
        let len = (**env).GetArrayLength?(env, arr);
        if jni_clear_exception(env) {
            return None;
        }
        if len <= 0 {
            return Some(Vec::new());
        }
        let count = (len as usize).min(max_len);
        let mut buf = vec![0i32; count];
        let get_region = (**env).GetIntArrayRegion?;
        get_region(env, arr, 0, count as jsize, buf.as_mut_ptr());
        if jni_clear_exception(env) {
            return None;
        }
        Some(buf)
    }
}

unsafe fn read_jstring_array_bounded(
    env: *mut JNIEnv,
    arr: jobjectArray,
    max_len: usize,
) -> Option<Vec<String>> {
    if arr.is_null() {
        return Some(Vec::new());
    }
    // SAFETY: `env` and `arr` are valid JNI handles; each element local ref is owned by `LocalRef`.
    unsafe {
        let get_len = (**env).GetArrayLength?;
        let get_elem = (**env).GetObjectArrayElement?;
        let len = get_len(env, arr);
        if jni_clear_exception(env) {
            return None;
        }
        if len <= 0 {
            return Some(Vec::new());
        }
        let count = (len as usize).min(max_len);
        let mut out = Vec::with_capacity(count);
        for index in 0..count {
            let elem = LocalRef::adopt(env, get_elem(env, arr, index as jsize));
            if jni_clear_exception(env) {
                return None;
            }
            out.push(from_jstring(env, elem.obj()).unwrap_or_default());
        }
        Some(out)
    }
}

unsafe extern "system" fn native_spell_check_result(
    env: *mut JNIEnv,
    _this: jobject,
    request_id: jlong,
    offsets_utf16: jintArray,
    lengths_utf16: jintArray,
    suggestion_counts: jintArray,
    flat_suggestions: jobjectArray,
) {
    jni_guard((), || {
        let Ok(req_id) = u64::try_from(request_id) else {
            return;
        };
        if req_id == 0 {
            return;
        }
        // SAFETY: `env` and array arguments are valid JNI handles for this native call.
        let (offsets, lengths, counts, flat) = unsafe {
            let Some(offsets) = read_jint_array_bounded(env, offsets_utf16, MAX_SPANS) else {
                return;
            };
            let Some(lengths) = read_jint_array_bounded(env, lengths_utf16, MAX_SPANS) else {
                return;
            };
            let Some(counts) = read_jint_array_bounded(env, suggestion_counts, MAX_SPANS) else {
                return;
            };
            let Some(flat) = read_jstring_array_bounded(env, flat_suggestions, MAX_FLAT_SUGGESTIONS)
            else {
                return;
            };
            (offsets, lengths, counts, flat)
        };

        let span_count = offsets.len().min(lengths.len()).min(counts.len());
        let mut spans = Vec::with_capacity(span_count);
        let mut cursor = 0usize;
        for i in 0..span_count {
            let n = counts[i].max(0) as usize;
            let end = cursor.saturating_add(n).min(flat.len());
            let suggestions = if cursor < end {
                flat[cursor..end].to_vec()
            } else {
                Vec::new()
            };
            cursor = end;
            spans.push(crate::spell::android::RawAndroidSpan {
                offset_utf16: offsets[i],
                length_utf16: lengths[i],
                suggestions,
            });
        }
        let delivered = crate::spell::android::deliver(req_id, &spans);
        drop(delivered);
    })
}
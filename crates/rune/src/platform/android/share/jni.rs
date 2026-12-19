//! JNI bridge for Android outgoing shares (`RuneView.startShare` / `nativeShareResult`).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::{
    JNIEnv, JNINativeMethod, jclass, jint, jlong, jmethodID, jobject, jsize, jstring, jvalue,
};

use crate::ShareError;

use super::super::bridge::{
    self, LocalRef, from_jstring, jni_clear_exception, jni_guard, jni_method, to_jstring_ref,
};
use super::super::host::{self, ViewBridge};
use super::{PlannedFile, ShareRequest};

/// JNI signature for `dev.rune.RuneView.startShare`.
const START_SHARE_SIG: &CStr =
    c"(JLjava/lang/String;Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;)V";

/// Looks up `dev.rune.RuneView.startShare`, returning null (with any pending exception cleared)
/// when absent.
pub(in crate::platform::android) unsafe fn lookup_method(
    env: *mut JNIEnv,
    cls: jclass,
) -> jmethodID {
    // SAFETY: `env` and `cls` are valid JNI handles supplied by `ViewBridge::bind`.
    unsafe { bridge::method_id(env, cls, c"startShare", START_SHARE_SIG) }
}

/// Returns the native JNI methods registered on `dev.rune.RuneView` for outgoing shares.
pub(in crate::platform::android) fn native_methods() -> [JNINativeMethod; 1] {
    [jni_method(
        c"nativeShareResult",
        c"(JILjava/lang/String;)V",
        native_share_result as *const () as *mut c_void,
    )]
}

/// Launches a pending share request on `dev.rune.RuneView` from the Android UI thread.
///
/// Must be called after releasing the thread-local `HOST` borrow so synchronous callbacks from
/// `RuneView` (for example validation errors, missing provider, or unwired fallback) can safely
/// re-enter native code.
pub(in crate::platform::android) fn start_share(
    env: *mut JNIEnv,
    bridge: &Arc<Mutex<Option<ViewBridge>>>,
    req: &ShareRequest,
) -> Result<(), ShareError> {
    if env.is_null() {
        return Err(ShareError::Failed("Android JNIEnv is null".into()));
    }
    let (local_view, method) = {
        let guard = bridge.lock().unwrap_or_else(|e| e.into_inner());
        let Some(view) = guard.as_ref() else {
            return Err(ShareError::Failed(
                "Android view is no longer active".into(),
            ));
        };
        if view.start_share.is_null() {
            return Err(ShareError::Failed(
                "RuneView.startShare JNI method is unavailable".into(),
            ));
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is alive under `guard`.
        let local = unsafe { LocalRef::promote(env, view.obj) }.ok_or_else(|| {
            ShareError::Failed("failed to acquire JNI local ref for RuneView".into())
        })?;
        (local, view.start_share)
    };

    // SAFETY: `env` is valid on this thread and every local ref created here is owned by `LocalRef`.
    unsafe {
        let title_jstr = match req.plan.title.as_deref() {
            Some(title) => Some(to_jstring_ref(env, title).ok_or_else(|| {
                ShareError::Failed("failed to allocate JNI string for share title".into())
            })?),
            None => None,
        };
        let text_jstr = match req.plan.extra_text.as_deref() {
            Some(text) => Some(to_jstring_ref(env, text).ok_or_else(|| {
                ShareError::Failed("failed to allocate JNI string for share text".into())
            })?),
            None => None,
        };
        let paths_arr = to_jstring_array(env, &req.plan.files, |f| f.canonical_path.as_str())
            .ok_or_else(|| {
                ShareError::Failed("failed to allocate JNI array for share file paths".into())
            })?;
        let names_arr = to_jstring_array(env, &req.plan.files, |f| f.display_name.as_str())
            .ok_or_else(|| {
                ShareError::Failed("failed to allocate JNI array for share file names".into())
            })?;
        let mimes_arr = to_jstring_array(env, &req.plan.files, |f| f.mime_hint.as_str())
            .ok_or_else(|| {
                ShareError::Failed("failed to allocate JNI array for share MIME hints".into())
            })?;

        let Some(call) = (**env).CallVoidMethodA else {
            return Err(ShareError::Failed("JNI CallVoidMethodA unavailable".into()));
        };
        let args = [
            jvalue { j: req.id as jlong },
            jvalue {
                l: title_jstr.as_ref().map_or(ptr::null_mut(), LocalRef::obj),
            },
            jvalue {
                l: text_jstr.as_ref().map_or(ptr::null_mut(), LocalRef::obj),
            },
            jvalue { l: paths_arr.obj() },
            jvalue { l: names_arr.obj() },
            jvalue { l: mimes_arr.obj() },
        ];
        call(env, local_view.obj(), method, args.as_ptr());
        if let Some(msg) = take_exception_message(env) {
            Err(ShareError::Failed(msg))
        } else {
            Ok(())
        }
    }
}

/// Allocates a Java `String[]`, dropping each element's [`LocalRef`] immediately after inserting it
/// so sharing up to `MAX_SHARED_FILES` (256) files never overflows Android's local reference table.
unsafe fn to_jstring_array(
    env: *mut JNIEnv,
    files: &[PlannedFile],
    field: impl Fn(&PlannedFile) -> &str,
) -> Option<LocalRef> {
    let len = jsize::try_from(files.len()).ok()?;
    // SAFETY: `env` is a valid UI-thread `JNIEnv*`; every allocated reference is owned by `LocalRef`.
    unsafe {
        let find_class = (**env).FindClass?;
        let new_array = (**env).NewObjectArray?;
        let set_elem = (**env).SetObjectArrayElement?;
        let str_cls = LocalRef::adopt(env, find_class(env, c"java/lang/String".as_ptr()));
        if jni_clear_exception(env) || str_cls.obj().is_null() {
            return None;
        }
        let arr = LocalRef::adopt(env, new_array(env, len, str_cls.obj(), ptr::null_mut()));
        if jni_clear_exception(env) || arr.obj().is_null() {
            return None;
        }
        for (idx, file) in files.iter().enumerate() {
            let jstr = to_jstring_ref(env, field(file))?;
            set_elem(env, arr.obj(), idx as jsize, jstr.obj());
            if jni_clear_exception(env) {
                return None;
            }
        }
        Some(arr)
    }
}

unsafe extern "system" fn native_share_result(
    env: *mut JNIEnv,
    this: jobject,
    request_id: jlong,
    status: jint,
    value: jstring,
) {
    jni_guard((), || {
        if this.is_null() {
            return;
        }
        let Ok(id) = u64::try_from(request_id) else {
            return;
        };
        if id == 0 {
            return;
        }
        // SAFETY: `env` and `value` (possibly null) are valid JNI handles passed from `RuneView`.
        let text = if value.is_null() {
            None
        } else {
            unsafe { from_jstring(env, value) }
        };
        let result = super::decode_share_result(status, text);
        host::deliver_share_result_from_jni(env, this, id, result);
    });
}

unsafe fn take_exception_message(env: *mut JNIEnv) -> Option<String> {
    // SAFETY: `env` is a valid attached `JNIEnv*`; every local reference is owned by `LocalRef`.
    unsafe {
        let exc = LocalRef::adopt(env, ((**env).ExceptionOccurred?)(env));
        if exc.obj().is_null() {
            return None;
        }
        if let Some(clear) = (**env).ExceptionClear {
            clear(env);
        }
        let mut msg = String::new();
        if let (Some(get_class), Some(get_method), Some(call_obj)) = (
            (**env).GetObjectClass,
            (**env).GetMethodID,
            (**env).CallObjectMethodA,
        ) {
            let cls = LocalRef::adopt(env, get_class(env, exc.obj()));
            if !cls.obj().is_null() {
                let to_string = get_method(
                    env,
                    cls.obj(),
                    c"toString".as_ptr(),
                    c"()Ljava/lang/String;".as_ptr(),
                );
                if !to_string.is_null() {
                    let jstr =
                        LocalRef::adopt(env, call_obj(env, exc.obj(), to_string, ptr::null()));
                    jni_clear_exception(env);
                    if !jstr.obj().is_null() {
                        msg = from_jstring(env, jstr.obj()).unwrap_or_default();
                    }
                } else {
                    jni_clear_exception(env);
                }
            } else {
                jni_clear_exception(env);
            }
        }
        if msg.is_empty() {
            msg = "Android JNI exception launching share sheet".into();
        }
        Some(msg)
    }
}

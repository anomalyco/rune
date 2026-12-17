//! JNI bridge for Android user-presence requests (`RuneView.startUserPresence` /
//! `nativeUserPresenceResult`).

#![allow(unsafe_code)]

use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::{JNI_FALSE, JNI_TRUE, JNIEnv, jint, jlong, jobject, jstring, jvalue};

use crate::user_presence::UserPresenceError;

use super::bridge::{LocalRef, from_jstring, jni_clear_exception, jni_guard, to_jstring_ref};
use super::host::{self, ViewBridge};
use super::presence::{self, PresenceRequest};

/// Launches a pending user-presence request on `dev.rune.RuneView` from the UI thread.
///
/// Must be called after releasing the thread-local `HOST` borrow so synchronous callbacks from
/// `RuneView` (e.g. when no launcher is registered or hardware is unavailable) can safely re-enter
/// native code.
pub(super) fn start_presence(
    env: *mut JNIEnv,
    bridge: &Arc<Mutex<Option<ViewBridge>>>,
    req: &PresenceRequest,
) -> Result<(), UserPresenceError> {
    let (local_view, method) = {
        let guard = bridge.lock().unwrap_or_else(|e| e.into_inner());
        let Some(view) = guard.as_ref() else {
            return Err(UserPresenceError::Cancelled);
        };
        if view.start_user_presence.is_null() {
            return Err(UserPresenceError::Unavailable);
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is alive under `guard`.
        let local = unsafe { LocalRef::promote(env, view.obj) }.ok_or_else(|| {
            UserPresenceError::Failed("failed to acquire JNI local ref for RuneView".into())
        })?;
        (local, view.start_user_presence)
    };

    // SAFETY: `env` is valid and every local reference allocated here is owned by a `LocalRef`.
    unsafe {
        let Some(reason_jstr) = to_jstring_ref(env, &req.reason) else {
            return Err(UserPresenceError::Failed(
                "failed to allocate JNI string for user-presence reason".into(),
            ));
        };
        let cancel_jstr = match req.cancel.as_deref() {
            Some(label) => {
                let Some(s) = to_jstring_ref(env, label) else {
                    return Err(UserPresenceError::Failed(
                        "failed to allocate JNI string for user-presence cancel label".into(),
                    ));
                };
                Some(s)
            }
            None => None,
        };
        let args = [
            jvalue { j: req.id as jlong },
            jvalue { l: reason_jstr.obj() },
            jvalue {
                l: cancel_jstr.as_ref().map_or(ptr::null_mut(), LocalRef::obj),
            },
            jvalue {
                z: if req.allow_device_credential {
                    JNI_TRUE
                } else {
                    JNI_FALSE
                },
            },
        ];
        if let Some(call) = (**env).CallVoidMethodA {
            call(env, local_view.obj(), method, args.as_ptr());
        }
        if let Some(msg) = take_exception_message(env) {
            Err(UserPresenceError::Failed(msg))
        } else {
            Ok(())
        }
    }
}

pub(super) unsafe extern "system" fn native_user_presence_result(
    env: *mut JNIEnv,
    _this: jobject,
    request_id: jlong,
    status: jint,
    message: jstring,
) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(request_id) else {
            return;
        };
        if id == 0 {
            return;
        }
        // SAFETY: `env` and `message` (possibly null) are valid JNI handles passed from `RuneView`.
        let msg = if message.is_null() {
            None
        } else {
            unsafe { from_jstring(env, message) }
        };
        let result = presence::decode_jni_status(status, msg);
        host::deliver_user_presence_from_jni(env, id, result);
    })
}

unsafe fn take_exception_message(env: *mut JNIEnv) -> Option<String> {
    // SAFETY: `env` is a valid attached `JNIEnv*`; all local references are owned by `LocalRef`.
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
            msg = "Android JNI exception launching user-presence prompt".into();
        }
        Some(msg)
    }
}

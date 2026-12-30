//! JNI bridge for Android in-app authentication sessions (`RuneView.startAuthSession` /
//! `nativeAuthSessionResult`).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::{
    JNIEnv, JNINativeMethod, jclass, jint, jlong, jmethodID, jobject, jstring, jvalue,
};

use crate::auth_session::{AuthResult, AuthSessions, Reply, Shown, matches_callback_scheme};

use super::super::bridge::{
    self, LocalRef, from_jstring, jni_clear_exception, jni_guard, jni_method, to_jstring_ref,
};
use super::super::host::ViewBridge;
use super::super::links;
use super::{STATUS_DONE, decode_jni_status};

const START_AUTH_SIG: &CStr = c"(JLjava/lang/String;Ljava/lang/String;)V";

struct ActiveAuth {
    id: u64,
    callback_scheme: String,
    reply: Reply,
}

static ACTIVE_AUTH: Mutex<Option<ActiveAuth>> = Mutex::new(None);

/// Looks up `dev.rune.RuneView.startAuthSession`, returning null (with any pending exception
/// cleared) when absent.
pub(in crate::platform::android) unsafe fn lookup_method(
    env: *mut JNIEnv,
    cls: jclass,
) -> jmethodID {
    // SAFETY: `env` and `cls` are valid JNI handles supplied by `ViewBridge::bind`.
    unsafe { bridge::method_id(env, cls, c"startAuthSession", START_AUTH_SIG) }
}

/// Returns the native JNI methods registered on `dev.rune.RuneView` for auth sessions.
pub(in crate::platform::android) fn native_methods() -> [JNINativeMethod; 1] {
    [jni_method(
        c"nativeAuthSessionResult",
        c"(JILjava/lang/String;)V",
        native_auth_session_result as *const () as *mut c_void,
    )]
}

fn take_active_if_id(id: u64) -> Option<ActiveAuth> {
    let mut guard = ACTIVE_AUTH.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|a| a.id == id) {
        guard.take()
    } else {
        None
    }
}

/// Drops any tracked active auth session owned by `sessions` (called on page/host teardown).
pub(in crate::platform::android) fn forget_auth_sessions(sessions: &AuthSessions) {
    let gone = {
        let mut guard = ACTIVE_AUTH.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|a| a.reply.ptr_eq(sessions)) {
            guard.take()
        } else {
            None
        }
    };
    drop(gone);
}

/// Consumes an already-sanitized incoming URL when it matches the active auth session's callback
/// scheme, delivering [`AuthResult::Done`] and returning `true` so `App::on_open_url` does not
/// double-handle it.
pub(in crate::platform::android) fn try_consume_callback_url(clean_url: &str) -> bool {
    let matched = {
        let mut guard = ACTIVE_AUTH.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .as_ref()
            .is_some_and(|a| matches_callback_scheme(clean_url, &a.callback_scheme))
        {
            guard.take()
        } else {
            None
        }
    };
    if let Some(active) = matched {
        active.reply.send(AuthResult::Done(clean_url.to_owned()));
        true
    } else {
        false
    }
}

/// Launches a pending auth session on `dev.rune.RuneView` from the Android UI thread.
///
/// Must be called after releasing the thread-local `HOST` borrow so synchronous callbacks from
/// `RuneView` can safely re-enter native code.
pub(in crate::platform::android) fn start_auth_session(
    env: *mut JNIEnv,
    bridge: &Arc<Mutex<Option<ViewBridge>>>,
    shown: Shown,
) {
    let Shown { id, options, reply } = shown;
    let Ok(req_id) = jlong::try_from(id) else {
        reply.send(AuthResult::Failed(
            "authentication session request id overflow".into(),
        ));
        return;
    };
    let (local_view, method) = {
        let guard = bridge.lock().unwrap_or_else(|e| e.into_inner());
        let Some(view) = guard.as_ref() else {
            reply.send(AuthResult::Cancelled);
            return;
        };
        if view.start_auth_session.is_null() {
            reply.send(AuthResult::Failed(
                "RuneView.startAuthSession is unavailable".into(),
            ));
            return;
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is alive under `guard`.
        let Some(local) = (unsafe { LocalRef::promote(env, view.obj) }) else {
            reply.send(AuthResult::Failed(
                "failed to acquire JNI local ref for RuneView".into(),
            ));
            return;
        };
        (local, view.start_auth_session)
    };

    let installed = {
        let mut guard = ACTIVE_AUTH.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some() {
            false
        } else {
            *guard = Some(ActiveAuth {
                id,
                callback_scheme: options.callback_scheme.clone(),
                reply: reply.clone(),
            });
            true
        }
    };
    if !installed {
        reply.send(AuthResult::Failed(
            "an authentication session is already open".into(),
        ));
        return;
    }

    // SAFETY: `env` is valid and every local reference allocated here is owned by a `LocalRef`.
    let launch_err = unsafe {
        let Some(url_jstr) = to_jstring_ref(env, &options.url) else {
            if let Some(active) = take_active_if_id(id) {
                active
                    .reply
                    .send(AuthResult::Failed("failed to encode auth URL for Android".into()));
            }
            return;
        };
        let Some(scheme_jstr) = to_jstring_ref(env, &options.callback_scheme) else {
            if let Some(active) = take_active_if_id(id) {
                active.reply.send(AuthResult::Failed(
                    "failed to encode callback scheme for Android".into(),
                ));
            }
            return;
        };
        let args = [
            jvalue { j: req_id },
            jvalue { l: url_jstr.obj() },
            jvalue { l: scheme_jstr.obj() },
        ];
        if let Some(call) = (**env).CallVoidMethodA {
            call(env, local_view.obj(), method, args.as_ptr());
            if jni_clear_exception(env) {
                Some("Android JNI exception launching authentication session")
            } else {
                None
            }
        } else {
            Some("JNI CallVoidMethodA unavailable")
        }
    };

    if let Some(msg) = launch_err
        && let Some(active) = take_active_if_id(id)
    {
        active.reply.send(AuthResult::Failed(msg.into()));
    }
}

unsafe extern "system" fn native_auth_session_result(
    env: *mut JNIEnv,
    _this: jobject,
    request_id: jlong,
    status: jint,
    value: jstring,
) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(request_id) else {
            return;
        };
        if id == 0 {
            return;
        }
        let Some(active) = take_active_if_id(id) else {
            return;
        };
        let decoded = if value.is_null() {
            None
        } else if status == STATUS_DONE {
            // SAFETY: `env` and `value` are valid JNI handles passed from `RuneView`.
            unsafe { links::from_jstring_url(env, value) }
        } else {
            // SAFETY: `env` and `value` are valid JNI handles passed from `RuneView`.
            unsafe { from_jstring(env, value) }
        };
        let result = decode_jni_status(status, decoded, &active.callback_scheme);
        active.reply.send(result);
    })
}

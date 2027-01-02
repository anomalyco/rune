//! JNI bridge for opening this app's Android system Settings page via `RuneView.openAppSettings`.

#![allow(unsafe_code)]

use std::ptr;

use super::{LINK_VIEW, LocalRef, from_jstring, jni_clear_exception, with_jni_env};

/// Opens this app's own system Settings page (`Settings.ACTION_APPLICATION_DETAILS_SETTINGS`)
/// via `RuneView.openAppSettings`.
pub(crate) fn open_app_settings() -> Result<(), String> {
    with_jni_env(|env| {
        // SAFETY: `env` is attached to the current thread. Promote the cached view global ref to a
        // local ref under the lock so we never hold `LINK_VIEW` across Java's `startActivity`.
        unsafe {
            let (view_local, method) = {
                let guard = LINK_VIEW.lock().unwrap_or_else(|e| e.into_inner());
                let Some(target) = guard.as_ref() else {
                    return Err("no active Android view".into());
                };
                if target.open_app_settings.is_null() {
                    return Err("RuneView.openAppSettings unavailable".into());
                }
                let Some(local) = LocalRef::promote(env, target.obj) else {
                    return Err("no active Android view".into());
                };
                (local, target.open_app_settings)
            };
            let Some(call) = (**env).CallObjectMethodA else {
                return Err("JNI CallObjectMethodA unavailable".into());
            };
            let ret = LocalRef::adopt(env, call(env, view_local.obj(), method, ptr::null()));
            if jni_clear_exception(env) {
                return Err("Android app settings launch threw an exception".into());
            }
            if ret.obj().is_null() {
                return Ok(());
            }
            Err(from_jstring(env, ret.obj())
                .unwrap_or_else(|| "couldn't open app settings".into()))
        }
    })
    .unwrap_or_else(|| Err("Android JNI unavailable".into()))
}

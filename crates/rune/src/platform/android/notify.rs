//! Android host bridge forwarding `RuneActivity` / `RuneView` lifecycle, `POST_NOTIFICATIONS`
//! permission callbacks, and notification tap intents to `rune-notify` via
//! [`rune_core::android_jni`].
//!
//! Because `rune` does not depend on `rune-notify`, the four `dev.rune.RuneView` native methods are
//! registered unconditionally in `JNI_OnLoad` and stay harmless when an app omits `rune-notify`
//! (so `RuneActivity` / `RuneView` never throw `UnsatisfiedLinkError`). When `rune-notify` is
//! linked and first invoked, it attaches its hooks and drains any early buffered taps.

use super::links::IntentSource;
pub(crate) use rune_core::android_jni::{
    FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY, REQUEST_CODE_POST_NOTIFICATIONS,
};

/// `Intent` string extra carrying the notification's `id` (matches `rune-notify`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const EXTRA_NOTIFICATION_ID: &str = "dev.rune.notify.NOTIFICATION_ID";
/// `Intent` string extra carrying the encoded notification tap payload (matches `rune-notify`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const EXTRA_NOTIFICATION_PAYLOAD: &str = "dev.rune.notify.NOTIFICATION_PAYLOAD";
/// `Intent` string extra carrying an optional action button ID (matches `rune-notify`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const EXTRA_NOTIFICATION_ACTION: &str = "dev.rune.notify.NOTIFICATION_ACTION";
/// `Intent` string extra carrying a per-post deduplication nonce (matches `rune-notify`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const EXTRA_NOTIFICATION_NONCE: &str = "dev.rune.notify.NOTIFICATION_NONCE";

/// Maximum UTF-16 code units accepted for short notification extras (`id`, `action`, `nonce`).
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const MAX_SHORT_EXTRA_UNITS: usize = 4096;

/// Maximum entries copied from `Activity.onRequestPermissionsResult` arrays.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const MAX_PERMISSION_RESULTS: usize = 64;

/// Returns `true` when `request_code` belongs to `rune-notify`'s `POST_NOTIFICATIONS` request.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const fn is_notification_permission_request(request_code: i32) -> bool {
    request_code == REQUEST_CODE_POST_NOTIFICATIONS
}

/// Pure mirror of `RuneActivity` + `RuneView.handleNotificationIntent`: returns `true` when an
/// intent should be forwarded as a notification tap, rejecting recreated activities
/// (`savedInstanceState != null`), Recents relaunches (`FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`), and
/// intents without either `EXTRA_NOTIFICATION_PAYLOAD` or `EXTRA_NOTIFICATION_ID`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const fn should_dispatch_tap_intent(
    source: IntentSource,
    flags: u32,
    has_payload: bool,
    has_fallback_id: bool,
) -> bool {
    if matches!(source, IntentSource::Create { recreated: true }) {
        return false;
    }
    if (flags & FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0 {
        return false;
    }
    has_payload || has_fallback_id
}

#[cfg(target_os = "android")]
pub(in crate::platform::android) use self::jni::native_methods;

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod jni {
    use std::ffi::c_void;

    use rune_core::android_ffi::{
        JNI_FALSE, JNI_TRUE, JNIEnv, JNINativeMethod, jboolean, jint, jintArray, jobject,
        jobjectArray, jsize, jstring,
    };
    use rune_core::android_jni::{
        MAX_NOTIFY_PAYLOAD_BYTES, PendingAndroidNotifyTap, attach_notify_activity,
        detach_notify_activity, dispatch_notify_permissions_result, dispatch_notify_tap,
    };

    use super::super::bridge::{
        LocalRef, from_jstring, jni_clear_exception, jni_guard, jni_method,
    };
    use super::{
        MAX_PERMISSION_RESULTS, MAX_SHORT_EXTRA_UNITS, is_notification_permission_request,
    };

    /// Returns the `RegisterNatives` entries on `dev.rune.RuneView` for notification lifecycle,
    /// `POST_NOTIFICATIONS` permission results, and tap-intent forwarding.
    pub(in crate::platform::android) fn native_methods() -> [JNINativeMethod; 4] {
        [
            jni_method(
                c"nativeNotifyAttachActivity",
                c"(Landroid/app/Activity;Z)V",
                native_notify_attach_activity as *const () as *mut c_void,
            ),
            jni_method(
                c"nativeNotifyDetachActivity",
                c"(Landroid/app/Activity;)V",
                native_notify_detach_activity as *const () as *mut c_void,
            ),
            jni_method(
                c"nativeNotifyPermissionsResult",
                c"(I[Ljava/lang/String;[I)Z",
                native_notify_permissions_result as *const () as *mut c_void,
            ),
            jni_method(
                c"nativeNotifyTap",
                c"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;I)Z",
                native_notify_tap as *const () as *mut c_void,
            ),
        ]
    }

    /// Reads a nullable `jstring` only when its UTF-16 length does not exceed `max_units`.
    ///
    /// # Safety
    /// `env` must be a valid attached `JNIEnv*` and `jstr` must be null or a valid `jstring` on
    /// this thread.
    unsafe fn read_bounded_jstring(
        env: *mut JNIEnv,
        jstr: jstring,
        max_units: usize,
    ) -> Option<String> {
        if env.is_null() || jstr.is_null() {
            return None;
        }
        // SAFETY: `env` and `jstr` are valid JNI handles per caller contract.
        unsafe {
            let len = (**env).GetStringLength?(env, jstr);
            if jni_clear_exception(env) || len < 0 {
                return None;
            }
            if len as usize > max_units {
                return None;
            }
            from_jstring(env, jstr)
        }
    }

    /// Reads up to `max_items` strings from a nullable `String[]`, keeping index alignment by
    /// mapping null or oversize entries to empty strings.
    ///
    /// # Safety
    /// `env` must be a valid attached `JNIEnv*` and `arr` must be null or a valid `String[]` on
    /// this thread.
    unsafe fn read_bounded_jstring_array(
        env: *mut JNIEnv,
        arr: jobjectArray,
        max_items: usize,
        max_units: usize,
    ) -> Vec<String> {
        if env.is_null() || arr.is_null() {
            return Vec::new();
        }
        // SAFETY: `env` and `arr` are valid JNI handles; each element is released via `LocalRef`.
        unsafe {
            let (Some(get_len), Some(get_elem)) =
                ((**env).GetArrayLength, (**env).GetObjectArrayElement)
            else {
                return Vec::new();
            };
            let len = get_len(env, arr);
            if jni_clear_exception(env) || len <= 0 {
                return Vec::new();
            }
            let count = (len as usize).min(max_items);
            let mut out = Vec::with_capacity(count);
            for index in 0..count {
                let elem = LocalRef::adopt(env, get_elem(env, arr, index as jsize));
                if jni_clear_exception(env) {
                    break;
                }
                out.push(read_bounded_jstring(env, elem.obj(), max_units).unwrap_or_default());
            }
            out
        }
    }

    /// Reads up to `max_items` `i32` values from a nullable `int[]`.
    ///
    /// # Safety
    /// `env` must be a valid attached `JNIEnv*` and `arr` must be null or a valid `int[]` on this
    /// thread.
    unsafe fn read_bounded_jint_array(
        env: *mut JNIEnv,
        arr: jintArray,
        max_items: usize,
    ) -> Vec<i32> {
        if env.is_null() || arr.is_null() {
            return Vec::new();
        }
        // SAFETY: `env` and `arr` are valid JNI handles; `buf` holds `count` `i32` slots.
        unsafe {
            let (Some(get_len), Some(get_region)) =
                ((**env).GetArrayLength, (**env).GetIntArrayRegion)
            else {
                return Vec::new();
            };
            let len = get_len(env, arr);
            if jni_clear_exception(env) || len <= 0 {
                return Vec::new();
            }
            let count = (len as usize).min(max_items);
            let mut buf = vec![0i32; count];
            get_region(env, arr, 0, count as jsize, buf.as_mut_ptr());
            if jni_clear_exception(env) {
                return Vec::new();
            }
            buf
        }
    }

    unsafe extern "system" fn native_notify_attach_activity(
        env: *mut JNIEnv,
        _this: jobject,
        activity: jobject,
        launch_recreated: jboolean,
    ) {
        jni_guard((), || {
            // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `activity` is a valid
            // `android.app.Activity` reference passed from `RuneView`.
            unsafe { attach_notify_activity(env, activity, launch_recreated != JNI_FALSE) };
        });
    }

    unsafe extern "system" fn native_notify_detach_activity(
        env: *mut JNIEnv,
        _this: jobject,
        activity: jobject,
    ) {
        jni_guard((), || {
            // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `activity` is a valid
            // `android.app.Activity` reference passed from `RuneView`.
            unsafe { detach_notify_activity(env, activity) };
        });
    }

    unsafe extern "system" fn native_notify_permissions_result(
        env: *mut JNIEnv,
        this: jobject,
        request_code: jint,
        permissions: jobjectArray,
        grant_results: jintArray,
    ) -> jboolean {
        jni_guard(JNI_FALSE, || {
            if !is_notification_permission_request(request_code) {
                return JNI_FALSE;
            }
            // SAFETY: `env`, `permissions`, and `grant_results` are valid JNI handles from
            // `RuneView` on the UI thread.
            let (perms, grants) = unsafe {
                (
                    read_bounded_jstring_array(
                        env,
                        permissions,
                        MAX_PERMISSION_RESULTS,
                        MAX_SHORT_EXTRA_UNITS,
                    ),
                    read_bounded_jint_array(env, grant_results, MAX_PERMISSION_RESULTS),
                )
            };
            let perm_refs: Vec<&str> = perms.iter().map(String::as_str).collect();
            if dispatch_notify_permissions_result(request_code, &perm_refs, &grants) {
                super::super::host::wake_from_jni(env, this);
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        })
    }

    unsafe extern "system" fn native_notify_tap(
        env: *mut JNIEnv,
        this: jobject,
        payload: jstring,
        fallback_id: jstring,
        action: jstring,
        nonce: jstring,
        flags: jint,
    ) -> jboolean {
        jni_guard(JNI_FALSE, || {
            // SAFETY: `env` and each nullable string argument are valid JNI handles from
            // `RuneView` on the UI thread.
            let tap = unsafe {
                PendingAndroidNotifyTap {
                    flags: flags as u32,
                    payload: read_bounded_jstring(env, payload, MAX_NOTIFY_PAYLOAD_BYTES),
                    fallback_id: read_bounded_jstring(env, fallback_id, MAX_SHORT_EXTRA_UNITS),
                    action: read_bounded_jstring(env, action, MAX_SHORT_EXTRA_UNITS),
                    nonce: read_bounded_jstring(env, nonce, MAX_SHORT_EXTRA_UNITS),
                }
            };
            if dispatch_notify_tap(tap) {
                super::super::host::wake_from_jni(env, this);
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        })
    }
}

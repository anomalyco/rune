//! JNI bridge for opt-in Android calendar reading (`dev.rune.RuneCalendar` and
//! `RuneView.nativeCalendarPermissionsResult`).
//!
//! `nativeCalendarPermissionsResult` is registered unconditionally in `JNI_OnLoad` so `RuneView`
//! never throws `UnsatisfiedLinkError` when an app omits the `calendar` Cargo feature. All
//! `RuneCalendar` lookups, permission requests, and `CalendarContract` queries are compiled only
//! when `feature = "calendar"` is enabled.

#![allow(unsafe_code)]

use std::ffi::c_void;

use rune_core::android_ffi::{
    JNI_FALSE, JNIEnv, JNINativeMethod, jboolean, jint, jobject,
};

use super::bridge::{jni_guard, jni_method};

/// Returns the `RegisterNatives` entry on `dev.rune.RuneView` for `READ_CALENDAR` permission
/// results.
pub(super) fn native_methods() -> [JNINativeMethod; 1] {
    [jni_method(
        c"nativeCalendarPermissionsResult",
        c"(IZ)Z",
        native_calendar_permissions_result as *const () as *mut c_void,
    )]
}

unsafe extern "system" fn native_calendar_permissions_result(
    env: *mut JNIEnv,
    this: jobject,
    request_code: jint,
    granted: jboolean,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        #[cfg(feature = "calendar")]
        {
            if live::on_permission_result(request_code, granted != JNI_FALSE) {
                super::host::wake_from_jni(env, this);
                return rune_core::android_ffi::JNI_TRUE;
            }
        }
        #[cfg(not(feature = "calendar"))]
        {
            let _ = (env, this, request_code, granted);
        }
        JNI_FALSE
    })
}

#[cfg(feature = "calendar")]
pub(super) use self::live::init_calendar;
#[cfg(feature = "calendar")]
pub(crate) use self::live::{access, query_events_blocking, request_access};

#[cfg(feature = "calendar")]
mod live {
    use std::ops::Range;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr;
    use std::sync::{Mutex, OnceLock};

    use rune_core::android_ffi::{JNIEnv, jbyteArray, jmethodID, jobject, jvalue};
    use rune_core::android_jni::promote_notify_activity;

    use crate::calendar::plan::{
        ANDROID_ACCESS_PROMPTED, MAX_ANDROID_PAYLOAD_BYTES, REQUEST_CODE_READ_CALENDAR,
        decode_android_events_payload, map_android_access_status,
    };
    use crate::calendar::{CalendarAccess, CalendarError, CalendarEvent};
    use crate::platform::android::bridge::{
        LocalRef, from_jbyte_array_bounded, jni_clear_exception, jni_delete_global_ref, method_id,
        with_jni_env,
    };

    type AccessCallback = Box<dyn FnOnce(CalendarAccess) + Send>;

    static CALENDAR: OnceLock<CalendarBridge> = OnceLock::new();
    static PENDING_ACCESS: Mutex<Vec<AccessCallback>> = Mutex::new(Vec::new());

    struct CalendarBridge {
        obj: jobject,
        access_status: jmethodID,
        request_access: jmethodID,
        query_events: jmethodID,
    }

    // SAFETY: JNI global references and `jmethodID`s are valid for the ART process lifetime.
    unsafe impl Send for CalendarBridge {}
    // SAFETY: `RuneCalendar` uses thread-safe `ApplicationContext` / `ContentResolver` /
    // `SharedPreferences` APIs and is invoked through a thread-attached `JNIEnv*`.
    unsafe impl Sync for CalendarBridge {}

    /// Caches the process-wide `dev.rune.RuneCalendar` singleton from `RuneView.getCalendar()`.
    ///
    /// # Safety
    /// `env`, `view`, and `get_calendar` must be valid JNI handles on the calling thread.
    pub(in crate::platform::android) unsafe fn init_calendar(
        env: *mut JNIEnv,
        view: jobject,
        get_calendar: jmethodID,
    ) {
        if CALENDAR.get().is_some()
            || env.is_null()
            || view.is_null()
            || get_calendar.is_null()
        {
            return;
        }
        // SAFETY: caller guarantees `env`, `view`, and `get_calendar` are valid; every local ref
        // is owned by a `LocalRef` and exceptions are cleared before returning.
        unsafe {
            let (Some(call_obj), Some(get_class), Some(new_global)) = (
                (**env).CallObjectMethodA,
                (**env).GetObjectClass,
                (**env).NewGlobalRef,
            ) else {
                return;
            };
            let local = LocalRef::adopt(env, call_obj(env, view, get_calendar, ptr::null()));
            if jni_clear_exception(env) || local.obj().is_null() {
                return;
            }
            let cls = LocalRef::adopt(env, get_class(env, local.obj()));
            if jni_clear_exception(env) || cls.obj().is_null() {
                return;
            }
            let access_status =
                method_id(env, cls.obj(), c"accessStatus", c"(Landroid/app/Activity;)I");
            let request_access =
                method_id(env, cls.obj(), c"requestAccess", c"(Landroid/app/Activity;)I");
            let query_events = method_id(env, cls.obj(), c"queryEvents", c"(JJ)[B");
            if access_status.is_null() || request_access.is_null() || query_events.is_null() {
                return;
            }
            let global = new_global(env, local.obj());
            if jni_clear_exception(env) || global.is_null() {
                return;
            }
            let bridge = CalendarBridge {
                obj: global,
                access_status,
                request_access,
                query_events,
            };
            if let Err(unused) = CALENDAR.set(bridge) {
                jni_delete_global_ref(env, unused.obj);
            }
        }
    }

    fn drain_and_notify(status: CalendarAccess) -> bool {
        let callbacks = {
            let mut guard = PENDING_ACCESS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        let had_any = !callbacks.is_empty();
        for cb in callbacks {
            catch_unwind(AssertUnwindSafe(move || cb(status))).ok();
        }
        had_any
    }

    pub(super) fn on_permission_result(request_code: i32, granted: bool) -> bool {
        if request_code != REQUEST_CODE_READ_CALENDAR {
            return false;
        }
        let status = if granted {
            CalendarAccess::Allowed
        } else {
            CalendarAccess::Denied
        };
        drain_and_notify(status)
    }

    /// Reads the current `READ_CALENDAR` permission status without prompting.
    pub(crate) fn access() -> CalendarAccess {
        let Some(bridge) = CALENDAR.get() else {
            return CalendarAccess::Unsupported;
        };
        with_jni_env(|env| {
            // SAFETY: `env` is attached on this thread and `bridge.obj` is a live global ref.
            unsafe {
                let Some(call_int) = (**env).CallIntMethodA else {
                    return CalendarAccess::Unsupported;
                };
                let activity = LocalRef::adopt(env, promote_notify_activity(env));
                let args = [jvalue { l: activity.obj() }];
                let code = call_int(env, bridge.obj, bridge.access_status, args.as_ptr());
                if jni_clear_exception(env) {
                    return CalendarAccess::Unsupported;
                }
                map_android_access_status(code)
            }
        })
        .unwrap_or(CalendarAccess::Unsupported)
    }

    /// Requests `READ_CALENDAR` via the currently attached `Activity`, coalescing concurrent
    /// callers onto the single active system permission dialog.
    pub(crate) fn request_access(callback: AccessCallback) {
        let Some(bridge) = CALENDAR.get() else {
            callback(CalendarAccess::Unsupported);
            return;
        };
        let should_launch = {
            let mut guard = PENDING_ACCESS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let was_empty = guard.is_empty();
            guard.push(callback);
            was_empty
        };
        if !should_launch {
            return;
        }

        let outcome = with_jni_env(|env| {
            // SAFETY: `env` is attached on this thread and `bridge.obj` is a live global ref.
            unsafe {
                let Some(call_int) = (**env).CallIntMethodA else {
                    return Err(CalendarAccess::Unsupported);
                };
                let activity = LocalRef::adopt(env, promote_notify_activity(env));
                let args = [jvalue { l: activity.obj() }];
                if activity.obj().is_null() {
                    let code = call_int(env, bridge.obj, bridge.access_status, args.as_ptr());
                    if jni_clear_exception(env) {
                        return Err(CalendarAccess::Unsupported);
                    }
                    return Err(map_android_access_status(code));
                }
                let code = call_int(env, bridge.obj, bridge.request_access, args.as_ptr());
                if jni_clear_exception(env) {
                    return Err(CalendarAccess::Denied);
                }
                if code == ANDROID_ACCESS_PROMPTED {
                    Ok(())
                } else {
                    Err(map_android_access_status(code))
                }
            }
        })
        .unwrap_or(Err(CalendarAccess::Unsupported));

        if let Err(immediate) = outcome {
            drain_and_notify(immediate);
        }
    }

    /// Queries `CalendarContract.Instances` synchronously on a background worker thread.
    pub(crate) fn query_events_blocking(
        range: Range<i64>,
    ) -> Result<Vec<CalendarEvent>, CalendarError> {
        let Some(bridge) = CALENDAR.get() else {
            return Err(CalendarError::Unsupported);
        };
        let bytes = with_jni_env(|env| {
            // SAFETY: `env` is attached on this thread and `bridge.obj` is a live global ref.
            unsafe {
                let Some(call_obj) = (**env).CallObjectMethodA else {
                    return Err(CalendarError::Failed(
                        "JNI CallObjectMethodA unavailable".to_owned(),
                    ));
                };
                let args = [jvalue { j: range.start }, jvalue { j: range.end }];
                let arr = LocalRef::adopt(
                    env,
                    call_obj(env, bridge.obj, bridge.query_events, args.as_ptr()),
                );
                if jni_clear_exception(env) {
                    return Err(CalendarError::Failed(
                        "RuneCalendar.queryEvents threw an exception".to_owned(),
                    ));
                }
                from_jbyte_array_bounded(
                    env,
                    arr.obj() as jbyteArray,
                    MAX_ANDROID_PAYLOAD_BYTES,
                )
                .ok_or_else(|| {
                    CalendarError::Failed(
                        "RuneCalendar.queryEvents returned a null or oversized payload".to_owned(),
                    )
                })
            }
        })
        .unwrap_or_else(|| {
            Err(CalendarError::Failed(
                "failed to attach worker thread to JavaVM".to_owned(),
            ))
        })?;

        decode_android_events_payload(&bytes, &range)
    }
}

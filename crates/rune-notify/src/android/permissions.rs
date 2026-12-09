//! Android notification permission probing, `SharedPreferences` request-state persistence, and
//! Android 13+ (API 33+) `POST_NOTIFICATIONS` runtime permission prompts.

#![allow(unsafe_code)]

use std::sync::atomic::Ordering;

use super::jni::{
    JNI_FALSE, JNI_TRUE, JNIEnv, JavaVM, LocalRef, call_boolean_method, call_int_method,
    call_object_method, call_void_method, find_class, get_method_id, get_object_class, jobject,
    jvalue, new_object_array, to_jstring, with_env, with_env_void,
};
use super::{
    POST_NOTIFICATIONS_PERMISSION, REQUEST_CODE_POST_NOTIFICATIONS, REQUESTED_FLAG, api_level,
    promote_app_context, promote_live_activity, resolve_vm,
};
use crate::android_format::{
    self, PREF_POST_NOTIFICATIONS_REQUESTED, PREFS_NAME, PermissionProbe,
};
pub(super) unsafe fn notification_manager(env: *mut JNIEnv, ctx: jobject) -> Option<LocalRef> {
    // SAFETY: `Context.getSystemService("notification")` returns `NotificationManager`.
    unsafe {
        let ctx_cls = get_object_class(env, ctx)?;
        let get_svc = get_method_id(
            env,
            ctx_cls.obj(),
            c"getSystemService",
            c"(Ljava/lang/String;)Ljava/lang/Object;",
        )?;
        let svc_name = to_jstring(env, "notification")?;
        call_object_method(env, ctx, get_svc, &[jvalue { l: svc_name.obj() }])
    }
}

unsafe fn read_notifications_enabled(env: *mut JNIEnv, nm: jobject, api: i32) -> bool {
    if !android_format::supports_are_notifications_enabled(api) {
        return true;
    }
    // SAFETY: `areNotificationsEnabled()` exists on API 24+.
    unsafe {
        get_object_class(env, nm)
            .and_then(|cls| get_method_id(env, cls.obj(), c"areNotificationsEnabled", c"()Z"))
            .and_then(|m| call_boolean_method(env, nm, m, &[]))
            .unwrap_or(false)
    }
}

pub(super) fn query_notifications_enabled() -> Option<bool> {
    let vm = resolve_vm()?;
    // SAFETY: `vm` is live for the process lifetime.
    unsafe {
        with_env(vm, |env| {
            let ctx = promote_app_context(env)?;
            let nm = notification_manager(env, ctx.obj())?;
            Some(read_notifications_enabled(env, nm.obj(), api_level(env)))
        })
        .flatten()
    }
}

unsafe fn read_previously_requested(env: *mut JNIEnv, ctx: jobject) -> bool {
    if REQUESTED_FLAG.load(Ordering::Acquire) {
        return true;
    }
    // SAFETY: `Context.getSharedPreferences(name, MODE_PRIVATE)` is available since API 1.
    let persisted = unsafe {
        let Some(ctx_cls) = get_object_class(env, ctx) else {
            return false;
        };
        let Some(get_prefs) = get_method_id(
            env,
            ctx_cls.obj(),
            c"getSharedPreferences",
            c"(Ljava/lang/String;I)Landroid/content/SharedPreferences;",
        ) else {
            return false;
        };
        let Some(name_j) = to_jstring(env, PREFS_NAME) else {
            return false;
        };
        let Some(prefs) = call_object_method(
            env,
            ctx,
            get_prefs,
            &[jvalue { l: name_j.obj() }, jvalue { i: 0 }],
        ) else {
            return false;
        };
        let Some(prefs_cls) = get_object_class(env, prefs.obj()) else {
            return false;
        };
        let Some(get_bool) =
            get_method_id(env, prefs_cls.obj(), c"getBoolean", c"(Ljava/lang/String;Z)Z")
        else {
            return false;
        };
        let Some(key_j) = to_jstring(env, PREF_POST_NOTIFICATIONS_REQUESTED) else {
            return false;
        };
        call_boolean_method(
            env,
            prefs.obj(),
            get_bool,
            &[jvalue { l: key_j.obj() }, jvalue { z: JNI_FALSE }],
        )
        .unwrap_or(false)
    };
    if persisted {
        REQUESTED_FLAG.store(true, Ordering::Release);
    }
    persisted
}

pub(super) fn mark_permission_requested() {
    REQUESTED_FLAG.store(true, Ordering::Release);
    let Some(vm) = resolve_vm() else {
        return;
    };
    // SAFETY: `vm` is live for the process lifetime.
    unsafe {
        with_env_void(vm, |env| {
            let Some(ctx) = promote_app_context(env) else {
                return;
            };
            persist_previously_requested(env, ctx.obj());
        });
    }
}

unsafe fn persist_previously_requested(env: *mut JNIEnv, ctx: jobject) {
    // SAFETY: `SharedPreferences.edit().putBoolean(key, true).apply()` is available since API 9.
    unsafe {
        let Some(ctx_cls) = get_object_class(env, ctx) else {
            return;
        };
        let Some(get_prefs) = get_method_id(
            env,
            ctx_cls.obj(),
            c"getSharedPreferences",
            c"(Ljava/lang/String;I)Landroid/content/SharedPreferences;",
        ) else {
            return;
        };
        let Some(name_j) = to_jstring(env, PREFS_NAME) else {
            return;
        };
        let Some(prefs) = call_object_method(
            env,
            ctx,
            get_prefs,
            &[jvalue { l: name_j.obj() }, jvalue { i: 0 }],
        ) else {
            return;
        };
        let Some(prefs_cls) = get_object_class(env, prefs.obj()) else {
            return;
        };
        let Some(edit_m) = get_method_id(
            env,
            prefs_cls.obj(),
            c"edit",
            c"()Landroid/content/SharedPreferences$Editor;",
        ) else {
            return;
        };
        let Some(editor) = call_object_method(env, prefs.obj(), edit_m, &[]) else {
            return;
        };
        let Some(ed_cls) = get_object_class(env, editor.obj()) else {
            return;
        };
        let Some(put_m) = get_method_id(
            env,
            ed_cls.obj(),
            c"putBoolean",
            c"(Ljava/lang/String;Z)Landroid/content/SharedPreferences$Editor;",
        ) else {
            return;
        };
        let Some(apply_m) = get_method_id(env, ed_cls.obj(), c"apply", c"()V") else {
            return;
        };
        let Some(key_j) = to_jstring(env, PREF_POST_NOTIFICATIONS_REQUESTED) else {
            return;
        };
        drop(call_object_method(
            env,
            editor.obj(),
            put_m,
            &[jvalue { l: key_j.obj() }, jvalue { z: JNI_TRUE }],
        ));
        call_void_method(env, editor.obj(), apply_m, &[]);
    }
}

pub(super) fn probe_permission() -> Option<PermissionProbe> {
    let vm = resolve_vm()?;
    // SAFETY: `vm` is live for the process lifetime.
    unsafe {
        with_env(vm, |env| {
            let ctx = promote_app_context(env)?;
            let act = promote_live_activity(env);
            probe_permission_with(env, ctx.obj(), act.as_ref().map(LocalRef::obj))
        })
        .flatten()
    }
}

pub(super) unsafe fn probe_permission_with(
    env: *mut JNIEnv,
    ctx: jobject,
    activity: Option<jobject>,
) -> Option<PermissionProbe> {
    // SAFETY: `env`, `ctx`, and optional `activity` are valid live JNI references on this thread.
    unsafe {
        let api = api_level(env);
        let nm = notification_manager(env, ctx)?;
        let notifications_enabled = read_notifications_enabled(env, nm.obj(), api);
        if !android_format::requires_runtime_post_permission(api) {
            return Some(PermissionProbe {
                api_level: api,
                notifications_enabled,
                post_permission_granted: true,
                should_show_rationale: false,
                previously_requested: false,
            });
        }
        let perm_j = to_jstring(env, POST_NOTIFICATIONS_PERMISSION)?;
        let ctx_cls = get_object_class(env, ctx)?;
        let check_m =
            get_method_id(env, ctx_cls.obj(), c"checkSelfPermission", c"(Ljava/lang/String;)I")?;
        let granted = call_int_method(env, ctx, check_m, &[jvalue { l: perm_j.obj() }])
            == Some(android_format::PERMISSION_GRANTED);
        let should_show_rationale = if let Some(act) = activity {
            get_object_class(env, act)
                .and_then(|cls| {
                    get_method_id(
                        env,
                        cls.obj(),
                        c"shouldShowRequestPermissionRationale",
                        c"(Ljava/lang/String;)Z",
                    )
                })
                .and_then(|m| call_boolean_method(env, act, m, &[jvalue { l: perm_j.obj() }]))
                .unwrap_or(false)
        } else {
            false
        };
        let previously_requested = read_previously_requested(env, ctx);
        Some(PermissionProbe {
            api_level: api,
            notifications_enabled,
            post_permission_granted: granted,
            should_show_rationale,
            previously_requested,
        })
    }
}

pub(super) fn launch_runtime_permission_request(vm: *mut JavaVM) -> bool {
    // SAFETY: `vm` is live for the process lifetime; invoked only on API 33+ with a live Activity.
    unsafe {
        with_env(vm, |env| {
            let Some(act) = promote_live_activity(env) else {
                return false;
            };
            let Some(str_cls) = find_class(env, c"java/lang/String") else {
                return false;
            };
            let Some(perm_j) = to_jstring(env, POST_NOTIFICATIONS_PERMISSION) else {
                return false;
            };
            let Some(arr) = new_object_array(env, 1, str_cls.obj(), perm_j.obj()) else {
                return false;
            };
            let Some(act_cls) = get_object_class(env, act.obj()) else {
                return false;
            };
            let Some(req_m) =
                get_method_id(env, act_cls.obj(), c"requestPermissions", c"([Ljava/lang/String;I)V")
            else {
                return false;
            };
            let ok = call_void_method(
                env,
                act.obj(),
                req_m,
                &[jvalue { l: arr.obj() }, jvalue { i: REQUEST_CODE_POST_NOTIFICATIONS }],
            );
            if ok && let Some(ctx) = promote_app_context(env) {
                REQUESTED_FLAG.store(true, Ordering::Release);
                persist_previously_requested(env, ctx.obj());
            }
            ok
        })
        .unwrap_or(false)
    }
}


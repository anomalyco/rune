//! Android notification permission probing, `SharedPreferences` request-state persistence, and
//! Android 13+ (API 33+) `POST_NOTIFICATIONS` runtime permission prompts.

#![allow(unsafe_code)]

use std::sync::atomic::Ordering;

use super::jni::{Env, JNI_FALSE, JNI_TRUE, LocalRef, jvalue, with_env, with_env_void};
use super::{
    POST_NOTIFICATIONS_PERMISSION, REQUEST_CODE_POST_NOTIFICATIONS, REQUESTED_FLAG, api_level,
    promote_app_context, promote_live_activity, resolve_vm,
};
use crate::android_format::{self, PREF_POST_NOTIFICATIONS_REQUESTED, PREFS_NAME, PermissionProbe};

pub(super) fn notification_manager<'a>(env: Env<'a>, ctx: &LocalRef<'a>) -> Option<LocalRef<'a>> {
    let ctx_cls = env.get_object_class(ctx)?;
    let get_svc = env.get_method_id(
        &ctx_cls,
        c"getSystemService",
        c"(Ljava/lang/String;)Ljava/lang/Object;",
    )?;
    let svc_name = env.to_jstring("notification")?;
    // SAFETY: `get_svc` was resolved on `ctx`'s runtime class accepting `(String)Object`.
    unsafe { env.call_object_method(ctx, get_svc, &[jvalue { l: svc_name.obj() }]) }
}

fn read_notifications_enabled<'a>(env: Env<'a>, nm: &LocalRef<'a>, api: i32) -> bool {
    if !android_format::supports_are_notifications_enabled(api) {
        return true;
    }
    env.get_object_class(nm)
        .and_then(|cls| env.get_method_id(&cls, c"areNotificationsEnabled", c"()Z"))
        // SAFETY: `m` is a zero-arg `Z`-returning method resolved on `nm`'s runtime class (API 24+).
        .and_then(|m| unsafe { env.call_boolean_method(nm, m, &[]) })
        .unwrap_or(false)
}

pub(super) fn query_notifications_enabled() -> Option<bool> {
    let vm = resolve_vm()?;
    // SAFETY: `vm` is live for the process lifetime.
    unsafe {
        with_env(vm, |env| {
            let ctx = promote_app_context(env)?;
            let nm = notification_manager(env, &ctx)?;
            Some(read_notifications_enabled(env, &nm, api_level(env)))
        })
        .flatten()
    }
}

fn read_previously_requested<'a>(env: Env<'a>, ctx: &LocalRef<'a>) -> bool {
    if REQUESTED_FLAG.load(Ordering::Acquire) {
        return true;
    }
    let Some(ctx_cls) = env.get_object_class(ctx) else {
        return false;
    };
    let Some(get_prefs) = env.get_method_id(
        &ctx_cls,
        c"getSharedPreferences",
        c"(Ljava/lang/String;I)Landroid/content/SharedPreferences;",
    ) else {
        return false;
    };
    let Some(name_j) = env.to_jstring(PREFS_NAME) else {
        return false;
    };
    // SAFETY: `get_prefs` was resolved on `ctx`'s runtime class taking `(String, int)`.
    let Some(prefs) = (unsafe {
        env.call_object_method(
            ctx,
            get_prefs,
            &[jvalue { l: name_j.obj() }, jvalue { i: 0 }],
        )
    }) else {
        return false;
    };
    let Some(prefs_cls) = env.get_object_class(&prefs) else {
        return false;
    };
    let Some(get_bool) = env.get_method_id(&prefs_cls, c"getBoolean", c"(Ljava/lang/String;Z)Z")
    else {
        return false;
    };
    let Some(key_j) = env.to_jstring(PREF_POST_NOTIFICATIONS_REQUESTED) else {
        return false;
    };
    // SAFETY: `get_bool` was resolved on `prefs`'s runtime class taking `(String, boolean)Z`.
    let persisted = unsafe {
        env.call_boolean_method(
            &prefs,
            get_bool,
            &[jvalue { l: key_j.obj() }, jvalue { z: JNI_FALSE }],
        )
    }
    .unwrap_or(false);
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
            persist_previously_requested(env, &ctx);
        });
    }
}

fn persist_previously_requested<'a>(env: Env<'a>, ctx: &LocalRef<'a>) {
    let Some(ctx_cls) = env.get_object_class(ctx) else {
        return;
    };
    let Some(get_prefs) = env.get_method_id(
        &ctx_cls,
        c"getSharedPreferences",
        c"(Ljava/lang/String;I)Landroid/content/SharedPreferences;",
    ) else {
        return;
    };
    let Some(name_j) = env.to_jstring(PREFS_NAME) else {
        return;
    };
    // SAFETY: `get_prefs` was resolved on `ctx`'s runtime class taking `(String, int)`.
    let Some(prefs) = (unsafe {
        env.call_object_method(
            ctx,
            get_prefs,
            &[jvalue { l: name_j.obj() }, jvalue { i: 0 }],
        )
    }) else {
        return;
    };
    let Some(prefs_cls) = env.get_object_class(&prefs) else {
        return;
    };
    let Some(edit_m) = env.get_method_id(
        &prefs_cls,
        c"edit",
        c"()Landroid/content/SharedPreferences$Editor;",
    ) else {
        return;
    };
    // SAFETY: `edit_m` is a zero-arg method resolved on `prefs`'s runtime class.
    let Some(editor) = (unsafe { env.call_object_method(&prefs, edit_m, &[]) }) else {
        return;
    };
    let Some(ed_cls) = env.get_object_class(&editor) else {
        return;
    };
    let Some(put_m) = env.get_method_id(
        &ed_cls,
        c"putBoolean",
        c"(Ljava/lang/String;Z)Landroid/content/SharedPreferences$Editor;",
    ) else {
        return;
    };
    let Some(apply_m) = env.get_method_id(&ed_cls, c"apply", c"()V") else {
        return;
    };
    let Some(key_j) = env.to_jstring(PREF_POST_NOTIFICATIONS_REQUESTED) else {
        return;
    };
    // SAFETY: `put_m` was resolved on `editor`'s runtime class taking `(String, boolean)`.
    drop(unsafe {
        env.call_object_method(
            &editor,
            put_m,
            &[jvalue { l: key_j.obj() }, jvalue { z: JNI_TRUE }],
        )
    });
    // SAFETY: `apply_m` is a zero-arg `V`-returning method resolved on `editor`'s runtime class.
    unsafe { env.call_void_method(&editor, apply_m, &[]) };
}

pub(super) fn probe_permission() -> Option<PermissionProbe> {
    let vm = resolve_vm()?;
    // SAFETY: `vm` is live for the process lifetime.
    unsafe {
        with_env(vm, |env| {
            let ctx = promote_app_context(env)?;
            let act = promote_live_activity(env);
            probe_permission_with(env, &ctx, act.as_ref())
        })
        .flatten()
    }
}

pub(super) fn probe_permission_with<'a>(
    env: Env<'a>,
    ctx: &LocalRef<'a>,
    activity: Option<&LocalRef<'a>>,
) -> Option<PermissionProbe> {
    let api = api_level(env);
    let nm = notification_manager(env, ctx)?;
    let notifications_enabled = read_notifications_enabled(env, &nm, api);
    if !android_format::requires_runtime_post_permission(api) {
        return Some(PermissionProbe {
            api_level: api,
            notifications_enabled,
            post_permission_granted: true,
            should_show_rationale: false,
            previously_requested: false,
        });
    }
    let perm_j = env.to_jstring(POST_NOTIFICATIONS_PERMISSION)?;
    let ctx_cls = env.get_object_class(ctx)?;
    let check_m = env.get_method_id(&ctx_cls, c"checkSelfPermission", c"(Ljava/lang/String;)I")?;
    // SAFETY: `check_m` was resolved on `ctx`'s runtime class taking `(String)I`.
    let granted = unsafe { env.call_int_method(ctx, check_m, &[jvalue { l: perm_j.obj() }]) }
        == Some(android_format::PERMISSION_GRANTED);
    let should_show_rationale = if let Some(act) = activity {
        env.get_object_class(act)
            .and_then(|cls| {
                env.get_method_id(
                    &cls,
                    c"shouldShowRequestPermissionRationale",
                    c"(Ljava/lang/String;)Z",
                )
            })
            // SAFETY: `m` was resolved on `act`'s runtime class taking `(String)Z`.
            .and_then(|m| unsafe { env.call_boolean_method(act, m, &[jvalue { l: perm_j.obj() }]) })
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

pub(super) fn launch_runtime_permission_request() -> bool {
    let Some(vm) = resolve_vm() else {
        return false;
    };
    // SAFETY: `vm` is live for the process lifetime; `perm_j` is a `java.lang.String` assignable
    // to `str_cls`, and `req_m` is resolved on `act`'s runtime class taking `(String[], int)V`.
    unsafe {
        with_env(vm, |env| {
            let Some(act) = promote_live_activity(env) else {
                return false;
            };
            let Some(str_cls) = env.find_class(c"java/lang/String") else {
                return false;
            };
            let Some(perm_j) = env.to_jstring(POST_NOTIFICATIONS_PERMISSION) else {
                return false;
            };
            let Some(arr) = env.new_object_array(1, &str_cls, Some(&perm_j)) else {
                return false;
            };
            let Some(act_cls) = env.get_object_class(&act) else {
                return false;
            };
            let Some(req_m) =
                env.get_method_id(&act_cls, c"requestPermissions", c"([Ljava/lang/String;I)V")
            else {
                return false;
            };
            let ok = env.call_void_method(
                &act,
                req_m,
                &[
                    jvalue { l: arr.obj() },
                    jvalue {
                        i: REQUEST_CODE_POST_NOTIFICATIONS,
                    },
                ],
            );
            if ok && let Some(ctx) = promote_app_context(env) {
                REQUESTED_FLAG.store(true, Ordering::Release);
                persist_previously_requested(env, &ctx);
            }
            ok
        })
        .unwrap_or(false)
    }
}

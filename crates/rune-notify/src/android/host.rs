//! JavaVM, application-context and live-`Activity` resolution, API level caching, and foreground
//! state queries for the Android notification backend.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::atomic::Ordering;

use super::jni::{Env, JavaVM, LocalRef, discover_java_vm, jvalue, with_env};
use super::notify::ensure_channels;
use super::permissions::notification_manager;
use super::{CACHED_API_LEVEL, FOCUS_OVERRIDE, JAVA_VM, host_refs, lock};
use crate::android_format;

pub(crate) fn app_focused() -> bool {
    match FOCUS_OVERRIDE.load(Ordering::Acquire) {
        0 => return false,
        1 => return true,
        _ => {}
    }
    let Some(vm) = resolve_vm() else {
        return false;
    };
    // SAFETY: `vm` is live for the process lifetime; every JNI method/field ID below is resolved
    // against its receiver's exact runtime class and invoked with matching argument types.
    unsafe {
        with_env(vm, |env| {
            if let Some(act) = promote_live_activity(env)
                && let Some(act_cls) = env.get_object_class(&act)
                && let Some(has_focus) = env.get_method_id(&act_cls, c"hasWindowFocus", c"()Z")
                && let Some(focused) = env.call_boolean_method(&act, has_focus, &[])
            {
                return Some(focused);
            }
            let am_cls = env.find_class(c"android/app/ActivityManager")?;
            let info_cls = env.find_class(c"android/app/ActivityManager$RunningAppProcessInfo")?;
            let ctor = env.get_method_id(&info_cls, c"<init>", c"()V")?;
            let info_obj = env.new_object(&info_cls, ctor, &[])?;
            let get_state = env.get_static_method_id(
                &am_cls,
                c"getMyMemoryState",
                c"(Landroid/app/ActivityManager$RunningAppProcessInfo;)V",
            )?;
            let arg = [jvalue { l: info_obj.obj() }];
            if !env.call_static_void_method(&am_cls, get_state, &arg) {
                return None;
            }
            let imp_field = env.get_field_id(&info_cls, c"importance", c"I")?;
            Some(
                env.get_int_field(&info_obj, imp_field)
                    .is_some_and(android_format::is_process_foreground),
            )
        })
        .flatten()
        .unwrap_or(false)
    }
}

fn promote_shared_activity<'a>(env: Env<'a>) -> Option<LocalRef<'a>> {
    // SAFETY: `env` is attached to the current thread with no pending exception.
    let raw = unsafe { rune_core::android_jni::promote_notify_activity(env.as_ptr()) };
    // SAFETY: `raw` is null or a fresh unowned local reference belonging to `env`.
    unsafe { LocalRef::adopt_checked(env, raw) }
}

/// Returns `true` when the shared `RuneActivity` host was recreated from `savedInstanceState`
/// (and no explicit `set_activity` override is installed), so lazy launch-intent inspection does
/// not replay a stale notification tap across rotation or process recreation.
pub(super) fn should_skip_launch_intent() -> bool {
    lock(host_refs()).activity.is_null() && rune_core::android_jni::notify_launch_recreated()
}

pub(super) fn resolve_vm() -> Option<*mut JavaVM> {
    let existing = JAVA_VM.load(Ordering::Acquire);
    let vm = if !existing.is_null() {
        existing
    } else {
        let shared = rune_core::android_jni::notify_vm().cast::<JavaVM>();
        let discovered = if !shared.is_null() {
            shared
        } else {
            discover_java_vm()
        };
        if discovered.is_null() {
            return None;
        }
        match JAVA_VM.compare_exchange(
            ptr::null_mut(),
            discovered,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => discovered,
            Err(active) if !active.is_null() => active,
            Err(_) => return None,
        }
    };
    super::ensure_host_hooks();
    Some(vm)
}

pub(super) fn promote_app_context<'a>(env: Env<'a>) -> Option<LocalRef<'a>> {
    {
        let guard = lock(host_refs());
        if !guard.app_context.is_null() {
            // SAFETY: `guard.app_context` is a live `android.content.Context` global reference
            // kept alive for the duration of the mutex guard.
            return unsafe { LocalRef::promote(env, guard.app_context) };
        }
    }
    // Prefer `Context.getApplicationContext()` from the attached `RuneActivity` host before
    // falling back to hidden `ActivityThread.currentApplication()`.
    let app = promote_shared_activity(env)
        .and_then(|act| {
            let ctx_cls = env.find_class(c"android/content/Context")?;
            let get_app = env.get_method_id(
                &ctx_cls,
                c"getApplicationContext",
                c"()Landroid/content/Context;",
            )?;
            // SAFETY: `act` is an `android.app.Activity` (subclass of `Context`) and `get_app`
            // is the zero-arg `Context.getApplicationContext()Context` method on `ctx_cls`.
            unsafe { env.call_object_method(&act, get_app, &[]) }
        })
        .or_else(|| {
            let at_cls = env.find_class(c"android/app/ActivityThread")?;
            let current = env.get_static_method_id(
                &at_cls,
                c"currentApplication",
                c"()Landroid/app/Application;",
            )?;
            // SAFETY: `current` is a static zero-arg method returning `android.app.Application` on `at_cls`.
            unsafe { env.call_static_object_method(&at_cls, current, &[]) }
        })?;
    let global = env.new_global_ref(&app);
    if !global.is_null() {
        let mut guard = lock(host_refs());
        if guard.app_context.is_null() {
            guard.app_context = global;
        } else {
            drop(guard);
            // SAFETY: `global` was just created on `env`'s VM and never published to `host_refs`.
            unsafe { env.delete_global_ref(global) };
        }
    }
    Some(app)
}

pub(super) fn promote_live_activity<'a>(env: Env<'a>) -> Option<LocalRef<'a>> {
    let explicit = {
        let guard = lock(host_refs());
        if guard.activity.is_null() {
            None
        } else {
            // SAFETY: `guard.activity` is a live `android.app.Activity` global reference while locked.
            unsafe { LocalRef::promote(env, guard.activity) }
        }
    };
    let act = explicit.or_else(|| promote_shared_activity(env))?;
    let cls = env.get_object_class(&act)?;
    for name in [c"isFinishing", c"isDestroyed"] {
        if let Some(method) = env.get_method_id(&cls, name, c"()Z")
            // SAFETY: `method` is a zero-arg `Z`-returning instance method on `act`'s runtime class.
            && unsafe { env.call_boolean_method(&act, method, &[]) } == Some(true)
        {
            return None;
        }
    }
    Some(act)
}

/// Registers or renames the notification channels when an app context is available.
pub(super) fn refresh_channels(env: Env<'_>) {
    if let Some(ctx) = promote_app_context(env) {
        let api = api_level(env);
        if let Some(nm) = notification_manager(env, &ctx) {
            ensure_channels(env, &nm, api);
        }
    }
}

pub(super) fn api_level(env: Env<'_>) -> i32 {
    let cached = CACHED_API_LEVEL.load(Ordering::Acquire);
    if cached > 0 {
        return cached;
    }
    let sdk = env
        .find_class(c"android/os/Build$VERSION")
        .and_then(|cls| {
            let field = env.get_static_field_id(&cls, c"SDK_INT", c"I")?;
            // SAFETY: `field` is the static `I` field `SDK_INT` resolved on `cls`.
            unsafe { env.get_static_int_field(&cls, field) }
        })
        .unwrap_or(0);
    if sdk > 0 {
        CACHED_API_LEVEL.store(sdk, Ordering::Release);
    }
    sdk
}

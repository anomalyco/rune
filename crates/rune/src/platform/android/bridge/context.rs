//! Process-lifetime `JavaVM*` and `Application` `Context` accessors for `rune::android`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicPtr, Ordering};

use rune_core::android_ffi::{JNIEnv, jobject};

use super::{JAVA_VM, LocalRef, jni_clear_exception, jni_delete_global_ref, method_id};

static APP_CONTEXT: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// Returns the process-wide `JavaVM*` captured during `JNI_OnLoad` (via `rune::android_main!`),
/// or `None` before `JNI_OnLoad` has run.
///
/// The returned pointer is owned by ART for the lifetime of the process and is valid to pass to
/// JNI or to `ndk_context::initialize_android_context` alongside [`application_context`].
pub fn java_vm() -> Option<NonNull<c_void>> {
    NonNull::new(JAVA_VM.load(Ordering::Acquire).cast::<c_void>())
}

/// Returns a JNI global reference (`jobject`) to the Android `Application` `Context` captured
/// when the first `RuneView` binds (before the `rune::android_main!` entry function runs), or
/// `None` if no view has bound yet or `getApplicationContext()` returned null.
///
/// Rune owns this global reference for the lifetime of the process; callers must **not** call
/// `DeleteGlobalRef` on it.
///
/// Apps using crates that rely on `ndk-context` (such as `cpal`) can initialize it at the start
/// of their entry function without relying on hidden Android APIs:
///
/// ```ignore
/// if let (Some(vm), Some(ctx)) = (rune::android::java_vm(), rune::android::application_context()) {
///     unsafe { ndk_context::initialize_android_context(vm.as_ptr(), ctx.as_ptr()) };
/// }
/// ```
pub fn application_context() -> Option<NonNull<c_void>> {
    NonNull::new(APP_CONTEXT.load(Ordering::Acquire))
}

/// Captures `view.getContext().getApplicationContext()` once as a process-lifetime JNI global
/// reference during `ViewBridge::bind` (before the app's entry function runs).
///
/// Subsequent calls (such as `nativeReattach` or replacement `RuneView` instances) are no-ops.
///
/// # Safety
/// `env` must be a valid `JNIEnv*` for the current thread and `view` must be a valid
/// `android.view.View` reference.
pub(in crate::platform::android) unsafe fn capture_application_context(
    env: *mut JNIEnv,
    view: jobject,
) {
    if env.is_null() || view.is_null() || !APP_CONTEXT.load(Ordering::Acquire).is_null() {
        return;
    }
    // SAFETY: caller upholds `env` and `view` validity; every JNI local reference is adopted
    // into `LocalRef`, every potential Java exception is cleared, and a losing global ref is
    // deleted immediately on `compare_exchange` failure.
    unsafe {
        let Some(get_class) = (**env).GetObjectClass else { return };
        let Some(call_obj) = (**env).CallObjectMethodA else { return };
        let Some(new_global) = (**env).NewGlobalRef else { return };
        let view_cls = LocalRef::adopt(env, get_class(env, view));
        if jni_clear_exception(env) || view_cls.obj().is_null() {
            return;
        }
        let get_ctx = method_id(env, view_cls.obj(), c"getContext", c"()Landroid/content/Context;");
        if get_ctx.is_null() {
            return;
        }
        let ctx = LocalRef::adopt(env, call_obj(env, view, get_ctx, ptr::null()));
        if jni_clear_exception(env) || ctx.obj().is_null() {
            return;
        }
        let ctx_cls = LocalRef::adopt(env, get_class(env, ctx.obj()));
        if jni_clear_exception(env) || ctx_cls.obj().is_null() {
            return;
        }
        let get_app = method_id(
            env,
            ctx_cls.obj(),
            c"getApplicationContext",
            c"()Landroid/content/Context;",
        );
        if get_app.is_null() {
            return;
        }
        let app_ctx = LocalRef::adopt(env, call_obj(env, ctx.obj(), get_app, ptr::null()));
        if jni_clear_exception(env) || app_ctx.obj().is_null() {
            return;
        }
        let global = new_global(env, app_ctx.obj());
        if jni_clear_exception(env) || global.is_null() {
            return;
        }
        if APP_CONTEXT
            .compare_exchange(
                ptr::null_mut(),
                global.cast::<c_void>(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            jni_delete_global_ref(env, global);
        }
    }
}

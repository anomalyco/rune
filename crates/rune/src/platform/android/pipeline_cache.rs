//! Android `Context.getCacheDir()` capture for the shared Vulkan pipeline cache
//! (`crate::render::pipelines::vulkan_cache`).

use std::path::PathBuf;
use std::ptr;
use std::sync::Mutex;

use jni_sys::{JNIEnv, jobject};

use crate::platform::android::bridge::{self, LocalRef};
use crate::render::validate_vulkan_cache_dir;

static CACHE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

fn set_cache_dir(path: PathBuf) {
    if !path.is_absolute() {
        return;
    }
    let mut slot = CACHE_DIR.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        rune_render::set_android_vulkan_cache_dir(path.clone());
        *slot = Some(path);
    }
}

pub(crate) fn cache_dir() -> Option<PathBuf> {
    CACHE_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Captures `view.getContext().getCacheDir().getAbsolutePath()` via standard Android SDK JNI
/// methods during `RuneView`'s `nativeInit` (before the app's entry function runs).
///
/// # Safety
/// `env` must be a valid `JNIEnv*` for the current thread and `view` must be a valid
/// `android.view.View` reference.
#[allow(unsafe_code)]
pub(crate) unsafe fn capture_cache_dir_from_view(env: *mut JNIEnv, view: jobject) {
    if env.is_null() || view.is_null() {
        return;
    }
    // SAFETY: caller upholds `env` and `view` validity; every JNI local reference is adopted
    // into `LocalRef` and every potential Java exception is cleared before returning.
    let path = unsafe {
        let get_class = match (**env).GetObjectClass {
            Some(f) => f,
            None => return,
        };
        let call_obj = match (**env).CallObjectMethodA {
            Some(f) => f,
            None => return,
        };
        let view_cls = LocalRef::adopt(env, get_class(env, view));
        if bridge::jni_clear_exception(env) || view_cls.obj().is_null() {
            return;
        }
        let get_ctx = bridge::method_id(
            env,
            view_cls.obj(),
            c"getContext",
            c"()Landroid/content/Context;",
        );
        if get_ctx.is_null() {
            return;
        }
        let ctx = LocalRef::adopt(env, call_obj(env, view, get_ctx, ptr::null()));
        if bridge::jni_clear_exception(env) || ctx.obj().is_null() {
            return;
        }
        let ctx_cls = LocalRef::adopt(env, get_class(env, ctx.obj()));
        if bridge::jni_clear_exception(env) || ctx_cls.obj().is_null() {
            return;
        }
        let get_cache = bridge::method_id(
            env,
            ctx_cls.obj(),
            c"getCacheDir",
            c"()Ljava/io/File;",
        );
        if get_cache.is_null() {
            return;
        }
        let dir_obj = LocalRef::adopt(env, call_obj(env, ctx.obj(), get_cache, ptr::null()));
        if bridge::jni_clear_exception(env) || dir_obj.obj().is_null() {
            return;
        }
        let dir_cls = LocalRef::adopt(env, get_class(env, dir_obj.obj()));
        if bridge::jni_clear_exception(env) || dir_cls.obj().is_null() {
            return;
        }
        let get_abs = bridge::method_id(
            env,
            dir_cls.obj(),
            c"getAbsolutePath",
            c"()Ljava/lang/String;",
        );
        if get_abs.is_null() {
            return;
        }
        let jpath = LocalRef::adopt(env, call_obj(env, dir_obj.obj(), get_abs, ptr::null()));
        if bridge::jni_clear_exception(env) || jpath.obj().is_null() {
            return;
        }
        bridge::from_jstring(env, jpath.obj())
    };
    if let Some(raw) = path
        && let Some(valid) = validate_vulkan_cache_dir(&raw)
    {
        set_cache_dir(valid);
    }
}

//! Android app directory capture (`Context.getFilesDir()` and `Context.getCacheDir()`) and
//! public accessors/setters for `rune::android`.
//!
//! `RuneView` invokes `capture_from_view` during `ViewBridge::bind` (before `APP_ENTRY` runs),
//! populating both directories in `rune_core::dirs` in a single JNI pass and forwarding the
//! validated cache directory to `rune_render`'s Vulkan pipeline cache. Custom `LayerHost` hosts
//! that do not use `RuneView` can register or override these directories directly via
//! [`set_app_dirs`], [`set_files_dir`], and [`set_cache_dir`].

#[cfg(target_os = "android")]
use std::ffi::CStr;
use std::path::PathBuf;
#[cfg(target_os = "android")]
use std::ptr;

#[cfg(target_os = "android")]
use rune_core::android_ffi::{JNIEnv, jclass, jobject};

#[cfg(target_os = "android")]
use crate::platform::android::bridge::{self, LocalRef};

/// Returns the validated Android internal files directory (`Context.getFilesDir()`), or `None`
/// before `RuneView` initializes (or before a custom `LayerHost` registers one via
/// [`set_files_dir`] or [`set_app_dirs`]).
///
/// Prefer [`crate::dirs::AppDirs`] for cross-platform storage (`config`, `data`, `state`,
/// `logs`, `cache`). Use this accessor when Android-specific code needs the raw `filesDir` root
/// directly.
pub fn files_dir() -> Option<PathBuf> {
    rune_core::dirs::android_files_dir()
}

/// Returns the validated Android internal cache directory (`Context.getCacheDir()`), or `None`
/// before `RuneView` initializes (or before a custom `LayerHost` registers one via
/// [`set_cache_dir`] or [`set_app_dirs`]).
///
/// Prefer [`crate::dirs::AppDirs`] for cross-platform storage. Use this accessor when
/// Android-specific code needs the raw `cacheDir` root directly.
pub fn cache_dir() -> Option<PathBuf> {
    rune_core::dirs::android_cache_dir()
}

/// Registers or overrides the Android internal files directory (`Context.getFilesDir()`) for
/// custom `LayerHost` hosts that do not run inside `RuneView`.
///
/// Rejects empty paths, paths containing embedded NUL bytes, and relative paths, returning
/// `false` without changing any previously stored path.
pub fn set_files_dir(path: impl Into<PathBuf>) -> bool {
    rune_core::dirs::set_android_files_dir(path)
}

/// Registers or overrides the Android internal cache directory (`Context.getCacheDir()`) for
/// custom `LayerHost` hosts that do not run inside `RuneView`.
///
/// Rejects empty paths, paths containing embedded NUL bytes, and relative paths, returning
/// `false` without changing any previously stored path. On Android, a valid cache directory is
/// also forwarded to the Vulkan pipeline cache if not already configured.
pub fn set_cache_dir(path: impl Into<PathBuf>) -> bool {
    let Some(valid) = rune_core::dirs::validate_android_dir(path) else {
        return false;
    };
    #[cfg(target_os = "android")]
    rune_render_core::set_android_vulkan_cache_dir(valid.clone());
    rune_core::dirs::set_android_cache_dir(valid)
}

/// Registers or overrides both Android internal directories (`Context.getFilesDir()` and
/// `Context.getCacheDir()`) atomically for custom `LayerHost` hosts that do not run inside
/// `RuneView`.
///
/// Validates both paths up front (non-empty, free of embedded NUL bytes, and absolute); if
/// either is invalid, returns `false` without modifying either stored directory. On Android, a
/// valid cache directory is also forwarded to the Vulkan pipeline cache if not already
/// configured.
pub fn set_app_dirs(files_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> bool {
    let (Some(files), Some(cache)) = (
        rune_core::dirs::validate_android_dir(files_dir),
        rune_core::dirs::validate_android_dir(cache_dir),
    ) else {
        return false;
    };
    #[cfg(target_os = "android")]
    rune_render_core::set_android_vulkan_cache_dir(cache.clone());
    rune_core::dirs::set_android_dirs(files, cache)
}

/// Validates raw `getFilesDir()` and `getCacheDir()` paths captured from Android's `Context` and
/// fills whichever slots in `rune_core::dirs` are currently unset, feeding the validated cache
/// directory to `rune_render`'s Vulkan pipeline cache on Android.
pub(crate) fn apply_captured(raw_files: Option<&str>, raw_cache: Option<&str>) {
    let valid_files = raw_files.and_then(rune_core::dirs::validate_android_dir);
    let valid_cache = raw_cache.and_then(rune_core::dirs::validate_android_dir);
    let stored_cache = rune_core::dirs::set_android_dirs_if_unset(valid_files, valid_cache);
    #[cfg(target_os = "android")]
    if let Some(cache) = stored_cache {
        rune_render_core::set_android_vulkan_cache_dir(cache);
    }
    #[cfg(not(target_os = "android"))]
    let _ = stored_cache;
}

/// Calls `ctx.<method_name>().getAbsolutePath()` on an Android `Context`, returning the raw path
/// string or `None` on any JNI error or Java exception (which is cleared before returning).
///
/// # Safety
/// `env`, `ctx`, and `ctx_cls` must be valid, non-null JNI references for the current thread,
/// and `ctx_cls` must be the class of `ctx`.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
unsafe fn read_context_dir(
    env: *mut JNIEnv,
    ctx: jobject,
    ctx_cls: jclass,
    method_name: &CStr,
) -> Option<String> {
    // SAFETY: caller upholds `env`, `ctx`, and `ctx_cls` validity; every JNI local reference is
    // adopted into `LocalRef` and every potential Java exception is cleared before returning.
    unsafe {
        let get_class = (**env).GetObjectClass?;
        let call_obj = (**env).CallObjectMethodA?;
        let getter = bridge::method_id(env, ctx_cls, method_name, c"()Ljava/io/File;");
        if getter.is_null() {
            return None;
        }
        let dir_obj = LocalRef::adopt(env, call_obj(env, ctx, getter, ptr::null()));
        if bridge::jni_clear_exception(env) || dir_obj.obj().is_null() {
            return None;
        }
        let dir_cls = LocalRef::adopt(env, get_class(env, dir_obj.obj()));
        if bridge::jni_clear_exception(env) || dir_cls.obj().is_null() {
            return None;
        }
        let get_abs = bridge::method_id(
            env,
            dir_cls.obj(),
            c"getAbsolutePath",
            c"()Ljava/lang/String;",
        );
        if get_abs.is_null() {
            return None;
        }
        let jpath = LocalRef::adopt(env, call_obj(env, dir_obj.obj(), get_abs, ptr::null()));
        if bridge::jni_clear_exception(env) || jpath.obj().is_null() {
            return None;
        }
        bridge::from_jstring(env, jpath.obj())
    }
}

/// Captures `view.getContext().getFilesDir().getAbsolutePath()` and
/// `view.getContext().getCacheDir().getAbsolutePath()` via standard Android SDK JNI methods
/// during `RuneView`'s `ViewBridge::bind` (before the app's entry function runs).
///
/// Only fills directory slots that are currently unset so a custom host override configured
/// earlier is preserved across `RuneView` reattachment.
///
/// # Safety
/// `env` must be a valid `JNIEnv*` for the current thread and `view` must be a valid
/// `android.view.View` reference.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub(crate) unsafe fn capture_from_view(env: *mut JNIEnv, view: jobject) {
    if env.is_null() || view.is_null() {
        return;
    }
    if rune_core::dirs::android_files_dir().is_some()
        && rune_core::dirs::android_cache_dir().is_some()
    {
        return;
    }
    // SAFETY: caller upholds `env` and `view` validity; every JNI local reference is adopted
    // into `LocalRef` and every potential Java exception is cleared before returning.
    let (raw_files, raw_cache) = unsafe {
        let Some(get_class) = (**env).GetObjectClass else {
            return;
        };
        let Some(call_obj) = (**env).CallObjectMethodA else {
            return;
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
        let files = read_context_dir(env, ctx.obj(), ctx_cls.obj(), c"getFilesDir");
        let cache = read_context_dir(env, ctx.obj(), ctx_cls.obj(), c"getCacheDir");
        (files, cache)
    };
    apply_captured(raw_files.as_deref(), raw_cache.as_deref());
}

//! Opens the app's Android notification settings page via `Settings.ACTION_APP_NOTIFICATION_SETTINGS`
//! (API 26+), falling back to `Settings.ACTION_APPLICATION_DETAILS_SETTINGS` (`package:<pkg>`).

#![allow(unsafe_code)]

use std::ptr;

use rune_core::android_ffi::jmethodID;

use crate::OpenSettingsError;
use crate::settings::{
    ANDROID_EXTRA_APP_PACKAGE, ANDROID_PACKAGE_URI_SCHEME, AndroidSettingsIntent,
    AndroidSettingsIntentKind, dispatch_android_open_settings,
};

use super::host::{api_level, promote_app_context, promote_live_activity, resolve_vm};
use super::jni::{Env, LocalRef, jvalue, with_env};

pub(crate) fn open_settings() -> Result<(), OpenSettingsError> {
    let vm = resolve_vm()
        .ok_or_else(|| OpenSettingsError::Failed("Android JavaVM unavailable".into()))?;
    // SAFETY: `vm` is live for the process lifetime.
    unsafe { with_env(vm, open_settings_with_env) }
        .ok_or_else(|| OpenSettingsError::Failed("failed to attach to Android JNIEnv".into()))?
}

fn open_settings_with_env(env: Env<'_>) -> Result<(), OpenSettingsError> {
    let act = promote_live_activity(env);
    let app_ctx = promote_app_context(env);
    let (launch_ctx, from_activity) = match (act.as_ref(), app_ctx.as_ref()) {
        (Some(act), _) => (act, true),
        (None, Some(ctx)) => (ctx, false),
        (None, None) => {
            return Err(OpenSettingsError::Failed("Android Context unavailable".into()));
        }
    };

    let ctx_cls = env
        .get_object_class(launch_ctx)
        .ok_or_else(|| OpenSettingsError::Failed("Android Context class unavailable".into()))?;
    let start_activity = env
        .get_method_id(&ctx_cls, c"startActivity", c"(Landroid/content/Intent;)V")
        .ok_or_else(|| OpenSettingsError::Failed("Context.startActivity unavailable".into()))?;

    let package_name = read_package_name(env, launch_ctx, &ctx_cls);
    let api = api_level(env);

    dispatch_android_open_settings(package_name.as_deref(), api, from_activity, |spec| {
        // SAFETY: `launch_ctx` is a live `android.content.Context` and `start_activity` was
        // resolved on `launch_ctx`'s runtime class with descriptor `(Landroid/content/Intent;)V`.
        unsafe { launch_settings_intent(env, launch_ctx, start_activity, spec) }
    })
}

fn read_package_name<'a>(
    env: Env<'a>,
    ctx: &LocalRef<'a>,
    ctx_cls: &super::jni::LocalClass<'a>,
) -> Option<String> {
    let get_pkg = env.get_method_id(ctx_cls, c"getPackageName", c"()Ljava/lang/String;")?;
    // SAFETY: `get_pkg` is a zero-arg `String`-returning method resolved on `ctx`'s runtime class.
    let pkg_j = unsafe { env.call_object_method(ctx, get_pkg, &[]) }?;
    // SAFETY: `pkg_j` was returned by `Context.getPackageName() -> java.lang.String`.
    unsafe { env.read_jstring(&pkg_j) }
}

/// Builds `spec` as an `android.content.Intent` and invokes `launch_ctx.startActivity(intent)`.
///
/// # Safety
/// `start_activity` must be a valid `startActivity(Landroid/content/Intent;)V` `jmethodID`
/// belonging to `launch_ctx`'s runtime class.
unsafe fn launch_settings_intent<'a>(
    env: Env<'a>,
    launch_ctx: &LocalRef<'a>,
    start_activity: jmethodID,
    spec: &AndroidSettingsIntent,
) -> Result<(), OpenSettingsError> {
    let intent_cls = env
        .find_class(c"android/content/Intent")
        .ok_or_else(|| OpenSettingsError::Failed("android.content.Intent unavailable".into()))?;
    let ctor = env
        .get_method_id(&intent_cls, c"<init>", c"(Ljava/lang/String;)V")
        .ok_or_else(|| OpenSettingsError::Failed("Intent(String) constructor unavailable".into()))?;
    let action_j = env
        .to_jstring(spec.action)
        .ok_or_else(|| OpenSettingsError::Failed("failed to allocate Intent action string".into()))?;
    // SAFETY: `ctor` is `Intent(String)` on `intent_cls`, and `action_j` is a live `jstring`.
    let intent = unsafe { env.new_object(&intent_cls, ctor, &[jvalue { l: action_j.obj() }]) }
        .ok_or_else(|| OpenSettingsError::Failed("failed to construct Intent".into()))?;

    match spec.kind {
        AndroidSettingsIntentKind::AppNotifications => {
            let put_extra = env
                .get_method_id(
                    &intent_cls,
                    c"putExtra",
                    c"(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                )
                .ok_or_else(|| OpenSettingsError::Failed("Intent.putExtra unavailable".into()))?;
            let key_j = env
                .to_jstring(ANDROID_EXTRA_APP_PACKAGE)
                .ok_or_else(|| OpenSettingsError::Failed("failed to allocate extra key".into()))?;
            let pkg_j = env
                .to_jstring(&spec.package)
                .ok_or_else(|| OpenSettingsError::Failed("failed to allocate package name".into()))?;
            // SAFETY: `put_extra` takes `(String, String)` on `Intent`; `key_j` and `pkg_j` are
            // live `jstring`s.
            let updated = unsafe {
                env.call_object_method(
                    &intent,
                    put_extra,
                    &[jvalue { l: key_j.obj() }, jvalue { l: pkg_j.obj() }],
                )
            };
            if updated.is_none() {
                return Err(OpenSettingsError::Failed("Intent.putExtra failed".into()));
            }
        }
        AndroidSettingsIntentKind::AppDetails => {
            let uri_cls = env
                .find_class(c"android/net/Uri")
                .ok_or_else(|| OpenSettingsError::Failed("android.net.Uri unavailable".into()))?;
            let from_parts = env
                .get_static_method_id(
                    &uri_cls,
                    c"fromParts",
                    c"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Landroid/net/Uri;",
                )
                .ok_or_else(|| OpenSettingsError::Failed("Uri.fromParts unavailable".into()))?;
            let scheme_j = env
                .to_jstring(ANDROID_PACKAGE_URI_SCHEME)
                .ok_or_else(|| OpenSettingsError::Failed("failed to allocate URI scheme".into()))?;
            let pkg_j = env
                .to_jstring(&spec.package)
                .ok_or_else(|| OpenSettingsError::Failed("failed to allocate package name".into()))?;
            // SAFETY: `from_parts` is `static Uri.fromParts(String, String, String)` on `uri_cls`;
            // `scheme_j` and `pkg_j` are live `jstring`s, and the optional fragment is null.
            let uri = unsafe {
                env.call_static_object_method(
                    &uri_cls,
                    from_parts,
                    &[
                        jvalue { l: scheme_j.obj() },
                        jvalue { l: pkg_j.obj() },
                        jvalue { l: ptr::null_mut() },
                    ],
                )
            }
            .ok_or_else(|| OpenSettingsError::Failed("Uri.fromParts failed".into()))?;
            let set_data = env
                .get_method_id(&intent_cls, c"setData", c"(Landroid/net/Uri;)Landroid/content/Intent;")
                .ok_or_else(|| OpenSettingsError::Failed("Intent.setData unavailable".into()))?;
            // SAFETY: `set_data` takes `(android.net.Uri)` on `Intent` and `uri` is a live `Uri`.
            let updated =
                unsafe { env.call_object_method(&intent, set_data, &[jvalue { l: uri.obj() }]) };
            if updated.is_none() {
                return Err(OpenSettingsError::Failed("Intent.setData failed".into()));
            }
        }
    }

    if spec.flags != 0 {
        let add_flags = env
            .get_method_id(&intent_cls, c"addFlags", c"(I)Landroid/content/Intent;")
            .ok_or_else(|| OpenSettingsError::Failed("Intent.addFlags unavailable".into()))?;
        // SAFETY: `intent` is an `android.content.Intent` and `add_flags` takes `(I)`.
        let updated =
            unsafe { env.call_object_method(&intent, add_flags, &[jvalue { i: spec.flags }]) };
        if updated.is_none() {
            return Err(OpenSettingsError::Failed("Intent.addFlags failed".into()));
        }
    }

    // SAFETY: caller guarantees `start_activity` belongs to `launch_ctx`'s runtime class and
    // accepts `(Landroid/content/Intent;)V`; `intent` is a live `android.content.Intent`.
    let launched =
        unsafe { env.call_void_method(launch_ctx, start_activity, &[jvalue { l: intent.obj() }]) };
    if launched {
        Ok(())
    } else {
        Err(OpenSettingsError::Failed(format!(
            "Android startActivity failed for {}",
            spec.action
        )))
    }
}

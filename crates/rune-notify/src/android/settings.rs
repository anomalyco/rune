//! Opens the app's Android notification settings page via `android.content.Intent` over JNI.

#![allow(unsafe_code)]

use std::ptr;

use rune_core::android_ffi::jmethodID;

use crate::OpenSettingsError;
use crate::settings::{
    ANDROID_EXTRA_APP_PACKAGE, AndroidLaunchOutcome, AndroidSettingsIntent,
    android_settings_intent_flags, dispatch_android_open_settings,
};

use super::host::{api_level, promote_app_context, promote_live_activity, resolve_vm};
use super::jni::{Env, LocalRef, jvalue, with_env};

/// Opens the app's Android notification settings page, falling back to app details on API `< 26`
/// or when no activity handles `Settings.ACTION_APP_NOTIFICATION_SETTINGS`.
pub(crate) fn open_settings() -> Result<(), OpenSettingsError> {
    let Some(vm) = resolve_vm() else {
        return Err(OpenSettingsError::Failed(
            "Android JavaVM is unavailable; call rune_notify::android::init first".into(),
        ));
    };
    // SAFETY: `vm` comes from `resolve_vm` and stays live for the remainder of the process.
    unsafe { with_env(vm, open_settings_with_env) }.unwrap_or_else(|| {
        Err(OpenSettingsError::Failed(
            "failed to attach thread to Android JavaVM (or a JNI exception was pending)".into(),
        ))
    })
}

fn open_settings_with_env(env: Env<'_>) -> Result<(), OpenSettingsError> {
    let (target, from_activity) = if let Some(act) = promote_live_activity(env) {
        (act, true)
    } else if let Some(app_ctx) = promote_app_context(env) {
        (app_ctx, false)
    } else {
        return Err(OpenSettingsError::Failed(
            "Android host Context is unavailable; call rune_notify::android::init first".into(),
        ));
    };
    let ctx_cls = env.get_object_class(&target).ok_or_else(|| {
        OpenSettingsError::Failed("failed to resolve Android Context class".into())
    })?;
    let get_pkg = env
        .get_method_id(&ctx_cls, c"getPackageName", c"()Ljava/lang/String;")
        .ok_or_else(|| {
            OpenSettingsError::Failed("Context.getPackageName() method unavailable".into())
        })?;
    // SAFETY: `get_pkg` is a zero-arg `String`-returning method resolved on `target`'s runtime
    // class (`android.content.Context`).
    let pkg = unsafe { env.call_object_method(&target, get_pkg, &[]) }.ok_or_else(|| {
        OpenSettingsError::Failed("Context.getPackageName() returned null or threw".into())
    })?;
    // SAFETY: `pkg` is a live `java.lang.String` returned by `Context.getPackageName()`.
    if unsafe { env.read_jstring(&pkg) }.is_none_or(|s| s.is_empty()) {
        return Err(OpenSettingsError::Failed(
            "Context.getPackageName() returned an empty or unreadable package name".into(),
        ));
    }
    let start_activity = env
        .get_method_id(&ctx_cls, c"startActivity", c"(Landroid/content/Intent;)V")
        .ok_or_else(|| {
            OpenSettingsError::Failed("Context.startActivity(Intent) method unavailable".into())
        })?;
    let api = api_level(env);
    dispatch_android_open_settings(api, |candidate| {
        launch_settings_intent(env, &target, start_activity, &pkg, from_activity, candidate)
    })
}

fn launch_settings_intent<'a>(
    env: Env<'a>,
    target: &LocalRef<'a>,
    start_activity: jmethodID,
    pkg: &LocalRef<'a>,
    from_activity: bool,
    candidate: AndroidSettingsIntent,
) -> AndroidLaunchOutcome {
    let intent = match build_settings_intent(env, pkg, from_activity, candidate) {
        Ok(intent) => intent,
        Err(msg) => return AndroidLaunchOutcome::Failed(msg),
    };
    let action = candidate.action();
    // SAFETY: `start_activity` is `Context.startActivity(Intent)V` resolved on `target`'s runtime
    // class, and `intent` is a live `android.content.Intent` local reference.
    match unsafe {
        env.call_void_method_result(target, start_activity, &[jvalue { l: intent.obj() }])
    } {
        Ok(()) => AndroidLaunchOutcome::Started,
        Err(None) => AndroidLaunchOutcome::Failed(format!(
            "Context.startActivity threw while opening {action}"
        )),
        Err(Some(exc)) => {
            let is_not_found = env
                .find_class(c"android/content/ActivityNotFoundException")
                .is_some_and(|cls| env.is_instance_of(&exc, &cls));
            let detail = describe_exception(env, &exc);
            if is_not_found {
                AndroidLaunchOutcome::ActivityNotFound(
                    detail.unwrap_or_else(|| format!("no activity found for {action}")),
                )
            } else {
                AndroidLaunchOutcome::Failed(detail.unwrap_or_else(|| {
                    format!("Context.startActivity threw while opening {action}")
                }))
            }
        }
    }
}

fn build_settings_intent<'a>(
    env: Env<'a>,
    pkg: &LocalRef<'a>,
    from_activity: bool,
    candidate: AndroidSettingsIntent,
) -> Result<LocalRef<'a>, String> {
    let intent_cls = env
        .find_class(c"android/content/Intent")
        .ok_or_else(|| "android.content.Intent class unavailable".to_owned())?;
    let ctor = env
        .get_method_id(&intent_cls, c"<init>", c"(Ljava/lang/String;)V")
        .ok_or_else(|| "Intent(String) constructor unavailable".to_owned())?;
    let action_j = env
        .to_jstring(candidate.action())
        .ok_or_else(|| "failed to allocate Java String for Intent action".to_owned())?;
    // SAFETY: `ctor` is `Intent(String)` resolved on `intent_cls`, and `action_j` is a live
    // `java.lang.String` local reference.
    let intent = unsafe { env.new_object(&intent_cls, ctor, &[jvalue { l: action_j.obj() }]) }
        .ok_or_else(|| "Intent(String) construction returned null or threw".to_owned())?;

    match candidate {
        AndroidSettingsIntent::AppNotificationSettings => {
            let put_extra = env
                .get_method_id(
                    &intent_cls,
                    c"putExtra",
                    c"(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                )
                .ok_or_else(|| "Intent.putExtra(String, String) unavailable".to_owned())?;
            let key_j = env
                .to_jstring(ANDROID_EXTRA_APP_PACKAGE)
                .ok_or_else(|| "failed to allocate Java String for EXTRA_APP_PACKAGE".to_owned())?;
            // SAFETY: `put_extra` is `Intent.putExtra(String, String)` resolved on `intent_cls`;
            // `intent` is an `Intent`, and `key_j` and `pkg` (from `Context.getPackageName()`) are
            // live `java.lang.String`s.
            let updated = unsafe {
                env.call_object_method(
                    &intent,
                    put_extra,
                    &[jvalue { l: key_j.obj() }, jvalue { l: pkg.obj() }],
                )
            };
            if updated.is_none() {
                return Err("Intent.putExtra(EXTRA_APP_PACKAGE, ...) failed".to_owned());
            }
        }
        AndroidSettingsIntent::ApplicationDetailsSettings => {
            let uri_cls = env
                .find_class(c"android/net/Uri")
                .ok_or_else(|| "android.net.Uri class unavailable".to_owned())?;
            let from_parts = env
                .get_static_method_id(
                    &uri_cls,
                    c"fromParts",
                    c"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Landroid/net/Uri;",
                )
                .ok_or_else(|| "Uri.fromParts(String, String, String) unavailable".to_owned())?;
            let scheme_j = env
                .to_jstring("package")
                .ok_or_else(|| "failed to allocate Java String for URI scheme".to_owned())?;
            // SAFETY: `from_parts` is static `Uri.fromParts(String, String, String)` on `uri_cls`;
            // `scheme_j` and `pkg` (from `Context.getPackageName()`) are live `java.lang.String`s,
            // and the third `fragment` parameter accepts null.
            let uri = unsafe {
                env.call_static_object_method(
                    &uri_cls,
                    from_parts,
                    &[
                        jvalue { l: scheme_j.obj() },
                        jvalue { l: pkg.obj() },
                        jvalue { l: ptr::null_mut() },
                    ],
                )
            }
            .ok_or_else(|| "Uri.fromParts returned null or threw".to_owned())?;
            let set_data = env
                .get_method_id(
                    &intent_cls,
                    c"setData",
                    c"(Landroid/net/Uri;)Landroid/content/Intent;",
                )
                .ok_or_else(|| "Intent.setData(Uri) unavailable".to_owned())?;
            // SAFETY: `set_data` is `Intent.setData(Uri)` resolved on `intent_cls`; `intent` is an
            // `Intent` and `uri` is a live `android.net.Uri`.
            let updated =
                unsafe { env.call_object_method(&intent, set_data, &[jvalue { l: uri.obj() }]) };
            if updated.is_none() {
                return Err("Intent.setData(Uri) failed".to_owned());
            }
        }
    }

    let flags = android_settings_intent_flags(from_activity);
    if flags != 0 {
        let add_flags = env
            .get_method_id(&intent_cls, c"addFlags", c"(I)Landroid/content/Intent;")
            .ok_or_else(|| "Intent.addFlags(int) unavailable".to_owned())?;
        // SAFETY: `add_flags` is `Intent.addFlags(int)` resolved on `intent_cls`; `intent` is an
        // `Intent` and `flags` is `jint`.
        let updated = unsafe { env.call_object_method(&intent, add_flags, &[jvalue { i: flags }]) };
        if updated.is_none() {
            return Err("Intent.addFlags(int) failed".to_owned());
        }
    }

    Ok(intent)
}

fn describe_exception<'a>(env: Env<'a>, exc: &LocalRef<'a>) -> Option<String> {
    let cls = env.get_object_class(exc)?;
    let to_string = env.get_method_id(&cls, c"toString", c"()Ljava/lang/String;")?;
    // SAFETY: `to_string` is `Object.toString()String`, a zero-arg method resolved on `exc`'s
    // runtime class (`java.lang.Throwable`).
    let jstr = unsafe { env.call_object_method(exc, to_string, &[]) }?;
    // SAFETY: `jstr` is a non-null `java.lang.String` returned by `Throwable.toString()`.
    unsafe { env.read_jstring(&jstr) }.filter(|s| !s.is_empty())
}

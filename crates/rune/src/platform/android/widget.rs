//! Thread-safe Android `AppWidget` refresh bridge (`dev.rune.RuneAppWidget`) and provider class
//! name validation.
//!
//! Android home screen widgets render via `RemoteViews` inside the launcher process and are
//! updated by an app-owned Kotlin `AppWidgetProvider`. After writing a widget snapshot file off
//! the UI thread (for example under `rune::android::files_dir()`), Rust code calls
//! [`request_widget_update`] or [`notify_widget_view_data_changed`] from any thread without
//! waking `RuneView` or performing a background JNI `FindClass`.
//!
//! Pure class-name validation and package-relative FQCN resolution compile on every test target so
//! malformed inputs are verified off-device too.

/// Upper bound on an Android `AppWidgetProvider` class name accepted by the bridge.
pub(crate) const MAX_PROVIDER_CLASS_LEN: usize = 512;

fn is_java_identifier(segment: &str) -> bool {
    let mut bytes = segment.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    let valid_start = first.is_ascii_alphabetic() || first == b'_' || first == b'$';
    valid_start && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
}

/// Validates an Android `AppWidgetProvider` class name passed to [`request_widget_update`] or
/// [`notify_widget_view_data_changed`].
///
/// Accepts package-relative names with a single leading dot (such as `".InboxWidgetProvider"` or
/// `".widget.InboxWidgetProvider"`) and fully qualified class names (including inner classes such
/// as `"dev.rune.hello.Widgets$InboxProvider"`). Rejects empty strings, whitespace, embedded NUL
/// bytes, slashes, `"."`, leading or repeated dots (`"..Foo"`, `"dev.rune..Foo"`), trailing dots,
/// overly long names, and invalid Java identifiers such as `"123Invalid"`.
pub(crate) fn validate_provider_class(provider_class: &str) -> Option<&str> {
    if provider_class.is_empty() || provider_class.len() > MAX_PROVIDER_CLASS_LEN {
        return None;
    }
    let body = provider_class.strip_prefix('.').unwrap_or(provider_class);
    if body.is_empty() || !body.split('.').all(is_java_identifier) {
        return None;
    }
    Some(provider_class)
}

#[cfg(test)]
fn is_package_identifier(segment: &str) -> bool {
    let mut bytes = segment.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    let valid_start = first.is_ascii_alphabetic() || first == b'_';
    valid_start && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Resolves a validated `provider_class` against an Android application `package` name, mirroring
/// `dev.rune.RuneAppWidget.resolveComponent`.
#[cfg(test)]
pub(crate) fn resolve_provider_fqcn(package: &str, provider_class: &str) -> Option<String> {
    if package.is_empty()
        || package.len() > MAX_PROVIDER_CLASS_LEN
        || !package.contains('.')
        || !package.split('.').all(is_package_identifier)
    {
        return None;
    }
    let provider = validate_provider_class(provider_class)?;
    if provider.starts_with('.') {
        let mut fqcn = String::with_capacity(package.len() + provider.len());
        fqcn.push_str(package);
        fqcn.push_str(provider);
        Some(fqcn)
    } else {
        Some(provider.to_owned())
    }
}

/// Requests an Android home screen `AppWidget` refresh for all active instances of
/// `provider_class`.
///
/// `provider_class` may be a package-relative class name starting with `'.'` (for example
/// `".InboxWidgetProvider"` or `".widget.InboxWidgetProvider"`) or a fully qualified class name
/// (for example `"dev.rune.hello.InboxWidgetProvider"`).
///
/// Safe to call from any thread (including background `rune::task::spawn` workers after an atomic
/// snapshot write under `files_dir()`). Returns `true` when at least one pinned widget instance
/// exists and the explicit `AppWidgetManager.ACTION_APPWIDGET_UPDATE` broadcast was sent; returns
/// `false` when `provider_class` is invalid, `RuneView` has not initialized yet, no widgets are
/// pinned, or Android rejects the broadcast.
pub fn request_widget_update(provider_class: &str) -> bool {
    let Some(provider) = validate_provider_class(provider_class) else {
        return false;
    };
    #[cfg(target_os = "android")]
    {
        jni::call_request_update(provider)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = provider;
        false
    }
}

/// Notifies Android that the collection view identified by `view_id` (an `R.id.*` resource ID)
/// inside all active instances of `provider_class` has updated data, triggering
/// `AppWidgetManager.notifyAppWidgetViewDataChanged`.
///
/// Safe to call from any thread. Returns `false` when `view_id == 0`, `provider_class` is invalid,
/// `RuneView` has not initialized yet, no widgets are pinned, or the Android call fails.
pub fn notify_widget_view_data_changed(provider_class: &str, view_id: i32) -> bool {
    if view_id == 0 {
        return false;
    }
    let Some(provider) = validate_provider_class(provider_class) else {
        return false;
    };
    #[cfg(target_os = "android")]
    {
        jni::call_notify_view_data_changed(provider, view_id)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = provider;
        false
    }
}

#[cfg(target_os = "android")]
pub(in crate::platform::android) use self::jni::init_app_widget;

#[cfg(target_os = "android")]
mod jni {
    #![allow(unsafe_code)]

    use std::ptr;
    use std::sync::OnceLock;

    use rune_core::android_ffi::{JNI_FALSE, JNIEnv, jmethodID, jobject, jvalue};

    use crate::platform::android::bridge::{
        LocalRef, jni_clear_exception, jni_delete_global_ref, method_id, to_jstring_ref,
        with_jni_env,
    };

    static APP_WIDGET: OnceLock<AppWidgetBridge> = OnceLock::new();

    struct AppWidgetBridge {
        obj: jobject,
        request_update: jmethodID,
        notify_view_data_changed: jmethodID,
    }

    // SAFETY: JNI global references and `jmethodID`s are process-wide for the ART process lifetime.
    unsafe impl Send for AppWidgetBridge {}
    // SAFETY: `RuneAppWidget` delegates to thread-safe `ApplicationContext` / `AppWidgetManager`
    // APIs and is invoked through a thread-attached `JNIEnv*`.
    unsafe impl Sync for AppWidgetBridge {}

    /// Caches the process-wide `dev.rune.RuneAppWidget` singleton from `RuneView.getAppWidget()`.
    ///
    /// Called on the Android UI thread during `ViewBridge::bind` so class and method lookups use
    /// the app's `ClassLoader` instead of ART's bootstrap `ClassLoader` on background threads.
    ///
    /// # Safety
    /// `env`, `view`, and `get_app_widget` must be valid JNI handles on the calling thread.
    pub(in crate::platform::android) unsafe fn init_app_widget(
        env: *mut JNIEnv,
        view: jobject,
        get_app_widget: jmethodID,
    ) {
        if APP_WIDGET.get().is_some()
            || env.is_null()
            || view.is_null()
            || get_app_widget.is_null()
        {
            return;
        }
        // SAFETY: caller upholds `env`, `view`, and `get_app_widget` validity; every local ref is
        // owned by a `LocalRef` and every potential Java exception is cleared before returning.
        unsafe {
            let (Some(call_obj), Some(get_class), Some(new_global)) = (
                (**env).CallObjectMethodA,
                (**env).GetObjectClass,
                (**env).NewGlobalRef,
            ) else {
                return;
            };
            let widget_local =
                LocalRef::adopt(env, call_obj(env, view, get_app_widget, ptr::null()));
            if jni_clear_exception(env) || widget_local.obj().is_null() {
                return;
            }
            let cls = LocalRef::adopt(env, get_class(env, widget_local.obj()));
            if jni_clear_exception(env) || cls.obj().is_null() {
                return;
            }
            let request_update = method_id(
                env,
                cls.obj(),
                c"requestUpdate",
                c"(Ljava/lang/String;)Z",
            );
            let notify_view_data_changed = method_id(
                env,
                cls.obj(),
                c"notifyViewDataChanged",
                c"(Ljava/lang/String;I)Z",
            );
            if request_update.is_null() || notify_view_data_changed.is_null() {
                return;
            }
            let global = new_global(env, widget_local.obj());
            if jni_clear_exception(env) || global.is_null() {
                return;
            }
            let bridge = AppWidgetBridge {
                obj: global,
                request_update,
                notify_view_data_changed,
            };
            if let Err(unused) = APP_WIDGET.set(bridge) {
                jni_delete_global_ref(env, unused.obj);
            }
        }
    }

    pub(super) fn call_request_update(provider_class: &str) -> bool {
        let Some(widget) = APP_WIDGET.get() else {
            return false;
        };
        with_jni_env(|env| {
            // SAFETY: `env` is attached on this thread and `widget` holds process-wide global
            // handles; local refs are owned by `LocalRef` and any Java exception is cleared.
            unsafe {
                let Some(call) = (**env).CallBooleanMethodA else {
                    return false;
                };
                let Some(jprovider) = to_jstring_ref(env, provider_class) else {
                    return false;
                };
                let arg = jvalue { l: jprovider.obj() };
                let result = call(env, widget.obj, widget.request_update, &arg);
                if jni_clear_exception(env) {
                    return false;
                }
                result != JNI_FALSE
            }
        })
        .unwrap_or(false)
    }

    pub(super) fn call_notify_view_data_changed(provider_class: &str, view_id: i32) -> bool {
        let Some(widget) = APP_WIDGET.get() else {
            return false;
        };
        with_jni_env(|env| {
            // SAFETY: `env` is attached on this thread and `widget` holds process-wide global
            // handles; local refs are owned by `LocalRef` and any Java exception is cleared.
            unsafe {
                let Some(call) = (**env).CallBooleanMethodA else {
                    return false;
                };
                let Some(jprovider) = to_jstring_ref(env, provider_class) else {
                    return false;
                };
                let args = [jvalue { l: jprovider.obj() }, jvalue { i: view_id }];
                let result = call(
                    env,
                    widget.obj,
                    widget.notify_view_data_changed,
                    args.as_ptr(),
                );
                if jni_clear_exception(env) {
                    return false;
                }
                result != JNI_FALSE
            }
        })
        .unwrap_or(false)
    }
}

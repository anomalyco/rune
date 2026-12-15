//! JNI entry points for Android TalkBack (`AccessibilityNodeProvider` + touch exploration hover).
//!
//! Every method is registered on `dev.rune.RuneView` whether or not `feature = "accessibility"`
//! is enabled so the Kotlin host never trips `UnsatisfiedLinkError`. When the feature is enabled,
//! all `accesskit_android::QueuedEvents::raise` and pane-transition calls happen strictly after
//! releasing the thread-local `HOST` borrow so synchronous framework callbacks cannot re-enter
//! `RefCell`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

use jni_sys::{JNI_FALSE, JNIEnv, JNINativeMethod, jboolean, jfloat, jint, jlong, jobject, jstring};

use super::bridge::{jni_guard, jni_method};

/// Native `RuneView` accessibility methods bound during `JNI_OnLoad`.
pub(super) fn native_methods() -> [JNINativeMethod; 6] {
    [
        jni_method(
            c"nativeA11yCreateNodeInfo",
            c"(I)Landroid/view/accessibility/AccessibilityNodeInfo;",
            native_a11y_create_node_info as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeA11yFindFocus",
            c"(I)Landroid/view/accessibility/AccessibilityNodeInfo;",
            native_a11y_find_focus as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeA11yPerformAction",
            c"(IILandroid/os/Bundle;)Z",
            native_a11y_perform_action as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeA11yHover",
            c"(IFF)Z",
            native_a11y_hover as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeA11yWake",
            c"(J)V",
            native_a11y_wake as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeA11yNodeSemantics",
            c"(IILjava/lang/String;IIIIZLjava/lang/String;Ljava/lang/String;IZZ)Ljava/lang/String;",
            native_a11y_node_semantics as *const () as *mut c_void,
        ),
    ]
}

#[cfg(feature = "accessibility")]
fn clear_jni_exception(env: &accesskit_android::jni::Env<'_>) {
    if env.exception_check() {
        env.exception_clear();
    }
}

#[cfg(feature = "accessibility")]
pub(super) unsafe fn raise_events(
    env: *mut JNIEnv,
    host: jobject,
    events: accesskit_android::QueuedEvents,
) {
    if env.is_null() || host.is_null() {
        return;
    }
    // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `host` is a live `RuneView` ref.
    let mut guard = unsafe { accesskit_android::jni::AttachGuard::from_unowned(env.cast()) };
    let ak_env = guard.borrow_env_mut();
    // SAFETY: `JObject::from_raw` does not take ownership or delete `host` on drop.
    let host_obj =
        unsafe { accesskit_android::jni::objects::JObject::from_raw(ak_env, host.cast()) };
    if events.raise(ak_env, &host_obj).is_err() {
        clear_jni_exception(ak_env);
    }
}

#[cfg(feature = "accessibility")]
pub(super) unsafe fn raise_pane_events(
    env: *mut JNIEnv,
    host: jobject,
    events: &[crate::a11y::android::semantics::PaneEvent],
) {
    use accesskit_android::jni::signature::{JavaType, MethodSignature, Primitive, ReturnType};
    use accesskit_android::jni::strings::JNIStr;

    const PANE_EVENT_METHOD: &JNIStr =
        JNIStr::from_cstr(c"sendA11yPaneEvent").expect("valid ASCII JNI method name");
    const PANE_EVENT_SIG_STR: &JNIStr =
        JNIStr::from_cstr(c"(IILjava/lang/String;Ljava/lang/String;)V")
            .expect("valid ASCII JNI signature");
    const PANE_EVENT_ARGS: &[JavaType] = &[
        JavaType::Primitive(Primitive::Int),
        JavaType::Primitive(Primitive::Int),
        JavaType::Object,
        JavaType::Object,
    ];
    // SAFETY: `PANE_EVENT_SIG_STR` matches `PANE_EVENT_ARGS` and `Void` return type.
    const PANE_EVENT_SIG: MethodSignature<'static, 'static> = unsafe {
        MethodSignature::from_raw_parts(
            PANE_EVENT_SIG_STR,
            PANE_EVENT_ARGS,
            ReturnType::Primitive(Primitive::Void),
        )
    };

    if env.is_null() || host.is_null() || events.is_empty() {
        return;
    }
    // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `host` is a live `RuneView` ref.
    let mut guard = unsafe { accesskit_android::jni::AttachGuard::from_unowned(env.cast()) };
    let ak_env = guard.borrow_env_mut();
    // SAFETY: `JObject::from_raw` does not take ownership or delete `host` on drop.
    let host_obj =
        unsafe { accesskit_android::jni::objects::JObject::from_raw(ak_env, host.cast()) };
    for ev in events {
        let title_str = match ak_env.new_string(&ev.title) {
            Ok(s) => s,
            Err(_) => {
                clear_jni_exception(ak_env);
                continue;
            }
        };
        let cls_str = match ak_env.new_string(ev.class_name) {
            Ok(s) => s,
            Err(_) => {
                clear_jni_exception(ak_env);
                ak_env.delete_local_ref(title_str);
                continue;
            }
        };
        let res = ak_env.call_method(
            &host_obj,
            PANE_EVENT_METHOD,
            &PANE_EVENT_SIG,
            &[
                ev.virtual_view_id.into(),
                ev.change_type.into(),
                (&title_str).into(),
                (&cls_str).into(),
            ],
        );
        if res.is_err() {
            clear_jni_exception(ak_env);
        }
        ak_env.delete_local_ref(cls_str);
        ak_env.delete_local_ref(title_str);
    }
}

#[cfg(feature = "accessibility")]
unsafe fn jstring_to_option(
    env: &accesskit_android::jni::Env<'_>,
    raw: jstring,
) -> Result<Option<String>, ()> {
    if raw.is_null() {
        return Ok(None);
    }
    // SAFETY: `raw` is a non-null Java `String` local reference valid for this JNI call.
    let js = unsafe { accesskit_android::jni::objects::JString::from_raw(env, raw.cast()) };
    match js.try_to_string(env) {
        Ok(s) => Ok(Some(s)),
        Err(_) => {
            clear_jni_exception(env);
            Err(())
        }
    }
}

#[cfg_attr(not(feature = "accessibility"), allow(unused_variables))]
unsafe extern "system" fn native_a11y_create_node_info(
    env: *mut JNIEnv,
    this: jobject,
    virtual_view_id: jint,
) -> jobject {
    jni_guard(ptr::null_mut(), || {
        #[cfg(not(feature = "accessibility"))]
        {
            ptr::null_mut()
        }
        #[cfg(feature = "accessibility")]
        {
            if env.is_null() || this.is_null() {
                return ptr::null_mut();
            }
            // SAFETY: `env` and `this` are valid JNI handles on the Android UI thread.
            let mut guard =
                unsafe { accesskit_android::jni::AttachGuard::from_unowned(env.cast()) };
            let ak_env = guard.borrow_env_mut();
            // SAFETY: `this` is a valid `RuneView` reference for the duration of this call.
            let host_obj =
                unsafe { accesskit_android::jni::objects::JObject::from_raw(ak_env, this.cast()) };
            super::host::with_host_mut(|host| {
                host.a11y
                    .create_accessibility_node_info(ak_env, &host_obj, virtual_view_id)
                    .into_raw()
                    .cast()
            })
            .unwrap_or(ptr::null_mut())
        }
    })
}

#[cfg_attr(not(feature = "accessibility"), allow(unused_variables))]
unsafe extern "system" fn native_a11y_find_focus(
    env: *mut JNIEnv,
    this: jobject,
    focus_type: jint,
) -> jobject {
    jni_guard(ptr::null_mut(), || {
        #[cfg(not(feature = "accessibility"))]
        {
            ptr::null_mut()
        }
        #[cfg(feature = "accessibility")]
        {
            if env.is_null() || this.is_null() {
                return ptr::null_mut();
            }
            // SAFETY: `env` and `this` are valid JNI handles on the Android UI thread.
            let mut guard =
                unsafe { accesskit_android::jni::AttachGuard::from_unowned(env.cast()) };
            let ak_env = guard.borrow_env_mut();
            // SAFETY: `this` is a valid `RuneView` reference for the duration of this call.
            let host_obj =
                unsafe { accesskit_android::jni::objects::JObject::from_raw(ak_env, this.cast()) };
            super::host::with_host_mut(|host| {
                host.a11y
                    .find_focus(ak_env, &host_obj, focus_type)
                    .into_raw()
                    .cast()
            })
            .unwrap_or(ptr::null_mut())
        }
    })
}

#[cfg_attr(not(feature = "accessibility"), allow(unused_variables))]
unsafe extern "system" fn native_a11y_perform_action(
    env: *mut JNIEnv,
    this: jobject,
    virtual_view_id: jint,
    action: jint,
    arguments: jobject,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        #[cfg(not(feature = "accessibility"))]
        {
            JNI_FALSE
        }
        #[cfg(feature = "accessibility")]
        {
            if env.is_null() || this.is_null() {
                return JNI_FALSE;
            }
            // SAFETY: `env`, `this`, and `arguments` (nullable) are valid JNI handles on the UI thread.
            let mut guard =
                unsafe { accesskit_android::jni::AttachGuard::from_unowned(env.cast()) };
            let ak_env = guard.borrow_env_mut();
            // Custom actions registered via `El::a11y_action` live in Rune's `0x3Fxxxxxx`
            // namespace and bypass `accesskit_android::Adapter::perform_action`.
            if crate::a11y::android::semantics::is_custom_action_id(action) {
                let handled = super::host::with_host_mut(|host| {
                    host.a11y
                        .perform_custom_action(ak_env, virtual_view_id, action)
                })
                .unwrap_or(false);
                return if handled {
                    jni_sys::JNI_TRUE
                } else {
                    JNI_FALSE
                };
            }
            // SAFETY: `arguments` is a valid JNI `Bundle` reference (or null) for this call; `JObject::from_raw` does not take ownership.
            let args_obj = unsafe {
                accesskit_android::jni::objects::JObject::from_raw(ak_env, arguments.cast())
            };
            let Some(platform_action) = (match accesskit_android::PlatformAction::from_java(
                ak_env,
                action,
                &args_obj,
            ) {
                Ok(action) => action,
                Err(_) => {
                    clear_jni_exception(ak_env);
                    return JNI_FALSE;
                }
            }) else {
                return JNI_FALSE;
            };
            let events = super::host::with_host_mut(|host| {
                host.a11y
                    .perform_action(ak_env, virtual_view_id, action, &platform_action)
            })
            .flatten();
            let Some(events) = events else {
                return JNI_FALSE;
            };
            // SAFETY: `HOST` borrow has ended; raise queued events on the UI thread.
            let host_obj =
                unsafe { accesskit_android::jni::objects::JObject::from_raw(ak_env, this.cast()) };
            if events.raise(ak_env, &host_obj).is_err() {
                clear_jni_exception(ak_env);
            }
            jni_sys::JNI_TRUE
        }
    })
}

#[cfg_attr(not(feature = "accessibility"), allow(unused_variables))]
unsafe extern "system" fn native_a11y_hover(
    env: *mut JNIEnv,
    this: jobject,
    action: jint,
    x: jfloat,
    y: jfloat,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        #[cfg(not(feature = "accessibility"))]
        {
            JNI_FALSE
        }
        #[cfg(feature = "accessibility")]
        {
            if env.is_null() || this.is_null() {
                return JNI_FALSE;
            }
            let events = super::host::with_host_mut(|host| host.a11y.on_hover_event(action, x, y))
                .flatten();
            let Some(events) = events else {
                return JNI_FALSE;
            };
            // SAFETY: `HOST` borrow has ended; raise queued hover events on the UI thread.
            unsafe { raise_events(env, this, events) };
            jni_sys::JNI_TRUE
        }
    })
}

#[cfg_attr(not(feature = "accessibility"), allow(unused_variables))]
unsafe extern "system" fn native_a11y_wake(env: *mut JNIEnv, this: jobject, attempt: jlong) {
    jni_guard((), || {
        #[cfg(feature = "accessibility")]
        {
            if env.is_null() || this.is_null() {
                return;
            }
            let attempt = crate::machine::Attempt(attempt as u32);
            let outcome = super::host::with_host_mut(|host| {
                let _received = host.stack.a11y_receive(&mut host.a11y);
                let sync = host.stack.a11y_wake(&mut host.a11y, attempt, crate::time::now())?;
                if let Some((next_attempt, delay)) = sync.wake_after {
                    // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
                    unsafe { super::host::schedule_a11y_wake(env, host, next_attempt, delay) };
                }
                Some((sync.events, sync.pane_events))
            })
            .flatten();
            if let Some((events, pane_events)) = outcome {
                if let Some(events) = events {
                    // SAFETY: `HOST` borrow has ended; raise queued tree-update events.
                    unsafe { raise_events(env, this, events) };
                }
                if !pane_events.is_empty() {
                    // SAFETY: `HOST` borrow has ended; raise queued pane transition events.
                    unsafe { raise_pane_events(env, this, &pane_events) };
                }
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(feature = "accessibility"), allow(unused_variables))]
unsafe extern "system" fn native_a11y_node_semantics(
    env: *mut JNIEnv,
    _this: jobject,
    virtual_view_id: jint,
    focus_type: jint,
    class_name: jstring,
    left: jint,
    top: jint,
    right: jint,
    bottom: jint,
    has_bounds: jboolean,
    content_description: jstring,
    text: jstring,
    child_count: jint,
    focusable: jboolean,
    clickable: jboolean,
) -> jstring {
    jni_guard(ptr::null_mut(), || {
        #[cfg(not(feature = "accessibility"))]
        {
            ptr::null_mut()
        }
        #[cfg(feature = "accessibility")]
        {
            if env.is_null() || class_name.is_null() {
                return ptr::null_mut();
            }
            // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
            let mut guard =
                unsafe { accesskit_android::jni::AttachGuard::from_unowned(env.cast()) };
            let ak_env = guard.borrow_env_mut();
            // SAFETY: JNI string parameters are valid references (or null) for this call.
            let Ok(Some(class_name)) = (unsafe { jstring_to_option(ak_env, class_name) }) else {
                return ptr::null_mut();
            };
            // SAFETY: `content_description` is a valid JNI `String` reference (or null) for this call.
            let Ok(content_description) =
                (unsafe { jstring_to_option(ak_env, content_description) })
            else {
                return ptr::null_mut();
            };
            // SAFETY: `text` is a valid JNI `String` reference (or null) for this call.
            let Ok(text) = (unsafe { jstring_to_option(ak_env, text) }) else {
                return ptr::null_mut();
            };
            let query = crate::a11y::android::focusable::NodeQuery {
                class_name: &class_name,
                bounds_px: (has_bounds != JNI_FALSE).then_some([left, top, right, bottom]),
                content_description: content_description.as_deref(),
                text: text.as_deref(),
                child_count: child_count.max(0) as usize,
                focusable: focusable != JNI_FALSE,
                clickable: clickable != JNI_FALSE,
            };
            let vvid = (virtual_view_id >= crate::a11y::android::semantics::HOST_VIEW_ID)
                .then_some(virtual_view_id);
            let json = super::host::with_host_mut(|host| {
                host.a11y.node_semantics_json(ak_env, vvid, focus_type, &query)
            })
            .flatten();
            let Some(json) = json else {
                return ptr::null_mut();
            };
            match ak_env.new_string(&json) {
                Ok(js) => js.into_raw().cast(),
                Err(_) => {
                    clear_jni_exception(ak_env);
                    ptr::null_mut()
                }
            }
        }
    })
}

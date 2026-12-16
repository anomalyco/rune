//! JNI entry points for Android TalkBack (`AccessibilityNodeProvider` + touch exploration hover).
//!
//! Every method is registered on `dev.rune.RuneView` whether or not `feature = "accessibility"`
//! is enabled so the Kotlin host never trips `UnsatisfiedLinkError`. When the feature is enabled,
//! all `rune_a11y::android::QueuedEvents::raise` and pane-transition calls happen strictly after
//! releasing the thread-local `HOST` borrow so synchronous framework callbacks cannot re-enter
//! `RefCell`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

#[cfg(feature = "accessibility")]
use rune_core::android_ffi::jvalue;
use rune_core::android_ffi::{JNI_FALSE, JNIEnv, JNINativeMethod, jboolean, jfloat, jint, jlong, jobject, jstring};

#[cfg(feature = "accessibility")]
use super::bridge::{
    LocalRef, from_jstring, jni_clear_exception, method_id, to_jstring, to_jstring_ref,
};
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
pub(super) unsafe fn raise_events(
    env: *mut JNIEnv,
    host: jobject,
    events: rune_a11y::android::QueuedEvents,
) {
    if env.is_null() || host.is_null() {
        return;
    }
    // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `host` is a live `RuneView` ref.
    unsafe { events.raise(env, host) };
}

#[cfg(feature = "accessibility")]
pub(super) unsafe fn raise_pane_events(
    env: *mut JNIEnv,
    host: jobject,
    events: &[crate::a11y::android::semantics::PaneEvent],
) {
    if env.is_null() || host.is_null() || events.is_empty() {
        return;
    }
    // SAFETY: `env` is the UI thread's valid `JNIEnv*` and `host` is a live `RuneView` ref.
    unsafe {
        let (Some(get_class), Some(call_void)) =
            ((**env).GetObjectClass, (**env).CallVoidMethodA)
        else {
            return;
        };
        let cls = LocalRef::adopt(env, get_class(env, host));
        if jni_clear_exception(env) || cls.obj().is_null() {
            return;
        }
        let mid = method_id(
            env,
            cls.obj(),
            c"sendA11yPaneEvent",
            c"(IILjava/lang/String;Ljava/lang/String;)V",
        );
        if mid.is_null() {
            return;
        }
        for ev in events {
            let Some(title_ref) = to_jstring_ref(env, &ev.title) else {
                continue;
            };
            let Some(cls_ref) = to_jstring_ref(env, ev.class_name) else {
                continue;
            };
            let args = [
                jvalue { i: ev.virtual_view_id },
                jvalue { i: ev.change_type },
                jvalue { l: title_ref.obj() },
                jvalue { l: cls_ref.obj() },
            ];
            call_void(env, host, mid, args.as_ptr());
            jni_clear_exception(env);
        }
    }
}

#[cfg(feature = "accessibility")]
unsafe fn jstring_to_option(env: *mut JNIEnv, raw: jstring) -> Result<Option<String>, ()> {
    if raw.is_null() {
        return Ok(None);
    }
    // SAFETY: `env` is valid and `raw` is a non-null Java `String` local reference for this call.
    match unsafe { from_jstring(env, raw) } {
        Some(s) => Ok(Some(s)),
        None => Err(()),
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
            super::host::with_host_mut(|host| {
                // SAFETY: `env` and `this` are valid JNI handles on the Android UI thread.
                unsafe {
                    host.a11y
                        .create_accessibility_node_info(env, this, virtual_view_id)
                }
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
            super::host::with_host_mut(|host| {
                // SAFETY: `env` and `this` are valid JNI handles on the Android UI thread.
                unsafe { host.a11y.find_focus(env, this, focus_type) }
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
            // Custom actions registered via `El::a11y_action` live in Rune's `0x3Fxxxxxx`
            // namespace and bypass `rune_a11y::android::Adapter::perform_action`.
            if crate::a11y::android::semantics::is_custom_action_id(action) {
                let handled = super::host::with_host_mut(|host| {
                    host.a11y.perform_custom_action(virtual_view_id, action)
                })
                .unwrap_or(false);
                return if handled {
                    rune_core::android_ffi::JNI_TRUE
                } else {
                    JNI_FALSE
                };
            }
            // SAFETY: `env` and `arguments` (nullable) are valid JNI handles on the UI thread.
            let Some(platform_action) =
                (unsafe { rune_a11y::android::PlatformAction::from_java(env, action, arguments) })
            else {
                return JNI_FALSE;
            };
            let events = super::host::with_host_mut(|host| {
                host.a11y
                    .perform_action(virtual_view_id, action, &platform_action)
            })
            .flatten();
            let Some(events) = events else {
                return JNI_FALSE;
            };
            // SAFETY: `HOST` borrow has ended; raise queued events on the UI thread.
            unsafe { raise_events(env, this, events) };
            rune_core::android_ffi::JNI_TRUE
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
            rune_core::android_ffi::JNI_TRUE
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
                let sync = host
                    .stack
                    .a11y_wake(&mut host.a11y, attempt, crate::time::now())?;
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
            // SAFETY: JNI string parameters are valid references (or null) for this call.
            let Ok(Some(class_name)) = (unsafe { jstring_to_option(env, class_name) }) else {
                return ptr::null_mut();
            };
            // SAFETY: `content_description` is a valid JNI `String` reference (or null) for this call.
            let Ok(content_description) = (unsafe { jstring_to_option(env, content_description) })
            else {
                return ptr::null_mut();
            };
            // SAFETY: `text` is a valid JNI `String` reference (or null) for this call.
            let Ok(text) = (unsafe { jstring_to_option(env, text) }) else {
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
                host.a11y.node_semantics_json(vvid, focus_type, &query)
            })
            .flatten();
            let Some(json) = json else {
                return ptr::null_mut();
            };
            // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
            unsafe { to_jstring(env, &json) }.unwrap_or(ptr::null_mut())
        }
    })
}
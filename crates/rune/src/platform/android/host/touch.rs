//! JNI native methods bridging Android touch, scroll, mouse-button, and touch-configuration
//! callbacks on `dev.rune.RuneView` into the Android host state machine.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

use rune_core::android_ffi::{
    JNI_FALSE, JNIEnv, JNINativeMethod, jboolean, jfloat, jint, jlong, jobject,
};

use crate::platform::android::bridge::{jni_guard, jni_method};
use crate::platform::android::machine::Event;
use crate::platform::android::touch::{
    RawAndroidMouseButton, RawAndroidScroll, RawAndroidTouch, RawAndroidTouchTelemetry,
};

use super::emit::dispatch;

/// Returns the `RegisterNatives` entries on `dev.rune.RuneView` for pointer and touch input.
pub(super) fn native_methods() -> [JNINativeMethod; 5] {
    [
        jni_method(
            c"nativeTouch",
            c"(IIIIIFFFFFFFJJ)V",
            native_touch as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeScroll",
            c"(FFFFFFI)V",
            native_scroll as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeMouseButton",
            c"(ZIIFF)V",
            native_mouse_button as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeTouchControls",
            c"(Z)V",
            native_touch_controls as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeLongPressTimeout",
            c"(I)V",
            native_long_press_timeout as *const () as *mut c_void,
        ),
    ]
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn native_touch(
    env: *mut JNIEnv,
    this: jobject,
    action: jint,
    flags: jint,
    pointer_id: jint,
    tool_type: jint,
    button_state: jint,
    x_px: jfloat,
    y_px: jfloat,
    pressure: jfloat,
    tilt_rad: jfloat,
    orientation_rad: jfloat,
    touch_major_px: jfloat,
    touch_minor_px: jfloat,
    time_ms: jlong,
    time_ns: jlong,
) {
    jni_guard((), || {
        let telemetry = RawAndroidTouchTelemetry {
            tool_type,
            button_state,
            pressure,
            tilt_rad,
            orientation_rad,
            touch_major_px,
            touch_minor_px,
        };
        let raw = RawAndroidTouch {
            action,
            flags,
            pointer_id,
            x_px,
            y_px,
            time_ms,
            time_ns,
            telemetry,
        };
        let _ = dispatch(env, this, Event::Touch(raw), ptr::null_mut());
    })
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn native_scroll(
    env: *mut JNIEnv,
    this: jobject,
    x_px: jfloat,
    y_px: jfloat,
    h_scroll: jfloat,
    v_scroll: jfloat,
    h_factor_px: jfloat,
    v_factor_px: jfloat,
    meta_state: jint,
) {
    jni_guard((), || {
        let raw = RawAndroidScroll {
            x_px,
            y_px,
            h_scroll,
            v_scroll,
            h_factor_px,
            v_factor_px,
            meta_state,
        };
        dispatch(env, this, Event::Scroll(raw), ptr::null_mut());
    })
}

unsafe extern "system" fn native_mouse_button(
    env: *mut JNIEnv,
    this: jobject,
    pressed: jboolean,
    pointer_id: jint,
    button_bit: jint,
    x_px: jfloat,
    y_px: jfloat,
) {
    jni_guard((), || {
        let raw = RawAndroidMouseButton {
            pressed: pressed != JNI_FALSE,
            pointer_id,
            button_bit,
            x_px,
            y_px,
        };
        dispatch(env, this, Event::MouseButton(raw), ptr::null_mut());
    })
}

unsafe extern "system" fn native_touch_controls(env: *mut JNIEnv, this: jobject, touch: jboolean) {
    jni_guard((), || {
        let _ = dispatch(
            env,
            this,
            Event::TouchControlsChanged(touch != JNI_FALSE),
            ptr::null_mut(),
        );
    })
}

unsafe extern "system" fn native_long_press_timeout(
    env: *mut JNIEnv,
    this: jobject,
    timeout_ms: jint,
) {
    jni_guard((), || {
        let _ = dispatch(
            env,
            this,
            Event::LongPressTimeoutChanged(timeout_ms),
            ptr::null_mut(),
        );
    })
}

//! JNI entry points for Android API 30+ `WindowInsetsAnimation.Callback` IME inset transitions.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

use rune_core::android_ffi::{JNIEnv, JNINativeMethod, jfloat, jint, jobject};

use crate::platform::android::bridge::{jni_guard, jni_method};
use crate::platform::android::machine::{Event, ImeAnimationEvent};

use super::emit::dispatch;

/// Returns the `RegisterNatives` entries on `dev.rune.RuneView` for IME inset animations.
pub(super) fn native_methods() -> [JNINativeMethod; 5] {
    [
        jni_method(
            c"nativeImeAnimationPrepare",
            c"()V",
            native_ime_animation_prepare as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeImeAnimationCancelPrepare",
            c"()V",
            native_ime_animation_cancel_prepare as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeImeAnimationStart",
            c"()V",
            native_ime_animation_start as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeImeAnimationProgress",
            c"(IF)V",
            native_ime_animation_progress as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeImeAnimationEnd",
            c"(IF)V",
            native_ime_animation_end as *const () as *mut c_void,
        ),
    ]
}

unsafe extern "system" fn native_ime_animation_prepare(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || {
        dispatch(
            env,
            this,
            Event::ImeInsetAnimation(ImeAnimationEvent::Prepare),
            ptr::null_mut(),
        );
    })
}

unsafe extern "system" fn native_ime_animation_cancel_prepare(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || {
        dispatch(
            env,
            this,
            Event::ImeInsetAnimation(ImeAnimationEvent::CancelPrepare),
            ptr::null_mut(),
        );
    })
}

unsafe extern "system" fn native_ime_animation_start(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || {
        dispatch(
            env,
            this,
            Event::ImeInsetAnimation(ImeAnimationEvent::Start),
            ptr::null_mut(),
        );
    })
}

unsafe extern "system" fn native_ime_animation_progress(
    env: *mut JNIEnv,
    this: jobject,
    ime_bottom: jint,
    density: jfloat,
) {
    jni_guard((), || {
        dispatch(
            env,
            this,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: ime_bottom,
                scale: density,
            }),
            ptr::null_mut(),
        );
    })
}

unsafe extern "system" fn native_ime_animation_end(
    env: *mut JNIEnv,
    this: jobject,
    settled_ime_bottom: jint,
    density: jfloat,
) {
    jni_guard((), || {
        let settled_keyboard_px = (settled_ime_bottom >= 0).then_some(settled_ime_bottom);
        dispatch(
            env,
            this,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px,
                scale: density,
            }),
            ptr::null_mut(),
        );
    })
}

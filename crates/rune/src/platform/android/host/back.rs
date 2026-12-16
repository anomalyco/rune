//! JNI native methods bridging Android 14+ predictive back callbacks on `dev.rune.RuneView` into
//! the Android host state machine (`Event::BackGesture`).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

use rune_core::android_ffi::{JNI_FALSE, JNI_TRUE, JNIEnv, JNINativeMethod, jboolean, jfloat, jint, jobject};

use crate::platform::android::bridge::{jni_guard, jni_method};
use crate::platform::android::machine::{Event, RawBackGesture};

use super::emit::dispatch;

/// Returns the `dev.rune.RuneView` JNI methods for Android 14+ predictive back gesture phases.
pub(super) fn native_methods() -> [JNINativeMethod; 4] {
    [
        jni_method(
            c"nativeBackStarted",
            c"(FI)V",
            native_back_started as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeBackProgressed",
            c"(FFI)V",
            native_back_progressed as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeBackCancelled",
            c"()V",
            native_back_cancelled as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeBackCommitted",
            c"()Z",
            native_back_committed as *const () as *mut c_void,
        ),
    ]
}

unsafe extern "system" fn native_back_started(
    env: *mut JNIEnv,
    this: jobject,
    touch_y_px: jfloat,
    swipe_edge: jint,
) {
    jni_guard((), || {
        dispatch(
            env,
            this,
            Event::BackGesture(RawBackGesture::Started { touch_y_px, swipe_edge }),
            ptr::null_mut(),
        );
    });
}

unsafe extern "system" fn native_back_progressed(
    env: *mut JNIEnv,
    this: jobject,
    progress: jfloat,
    touch_y_px: jfloat,
    swipe_edge: jint,
) {
    jni_guard((), || {
        dispatch(
            env,
            this,
            Event::BackGesture(RawBackGesture::Progressed {
                progress,
                touch_y_px,
                swipe_edge,
            }),
            ptr::null_mut(),
        );
    });
}

unsafe extern "system" fn native_back_cancelled(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || {
        dispatch(
            env,
            this,
            Event::BackGesture(RawBackGesture::Cancelled),
            ptr::null_mut(),
        );
    });
}

unsafe extern "system" fn native_back_committed(env: *mut JNIEnv, this: jobject) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if dispatch(
            env,
            this,
            Event::BackGesture(RawBackGesture::Committed),
            ptr::null_mut(),
        ) {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}
//! JNI bridge for opt-in Android device signals (`App::on_shake` and `App::on_screenshot`).
//!
//! Pushes a 2-bit subscription mask (`1 = shake`, `2 = screenshot`) to
//! `dev.rune.RuneView.setDeviceSignalMask(int)` and routes `nativeShake` / `nativeScreenshot`
//! back into the Android host state machine.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

use rune_core::android_ffi::{JNIEnv, JNINativeMethod, jclass, jmethodID, jobject};

use crate::platform::android::bridge::{self, LocalRef, jni_guard, jni_method};
use crate::platform::android::machine::Event;

use super::Host;
use super::emit::dispatch;

/// Looks up the optional `RuneView.setDeviceSignalMask(I)V` method ID during `ViewBridge::bind`.
pub(super) unsafe fn lookup_method(env: *mut JNIEnv, cls: jclass) -> jmethodID {
    // SAFETY: `env` and `cls` are valid JNI handles passed from `ViewBridge::bind`.
    unsafe { bridge::method_id(env, cls, c"setDeviceSignalMask", c"(I)V") }
}

/// Returns the `RegisterNatives` entries on `dev.rune.RuneView` for shake and screenshot signals.
pub(super) fn native_methods() -> [JNINativeMethod; 2] {
    [
        jni_method(c"nativeShake", c"()V", native_shake as *const () as *mut c_void),
        jni_method(
            c"nativeScreenshot",
            c"()V",
            native_screenshot as *const () as *mut c_void,
        ),
    ]
}

impl Host {
    /// Returns a pending `RuneView.setDeviceSignalMask(int)` call whenever the combined opt-in
    /// shake/screenshot subscription mask of visible pages differs from what was last pushed.
    pub(super) fn take_device_signals_sync(
        &mut self,
        env: *mut JNIEnv,
    ) -> Option<(LocalRef, jmethodID, i32)> {
        let want = self.stack.device_signal_mask();
        if want == self.device_signal_mask {
            return None;
        }
        let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
        let view = guard.as_ref()?;
        if view.set_device_signal_mask.is_null() {
            return None;
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is live under the lock.
        let obj = unsafe { LocalRef::promote(env, view.obj) }?;
        self.device_signal_mask = want;
        Some((obj, view.set_device_signal_mask, want))
    }
}

unsafe extern "system" fn native_shake(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || {
        let _ = dispatch(env, this, Event::Shake, ptr::null_mut());
    });
}

unsafe extern "system" fn native_screenshot(env: *mut JNIEnv, this: jobject) {
    jni_guard((), || {
        let _ = dispatch(env, this, Event::Screenshot, ptr::null_mut());
    });
}

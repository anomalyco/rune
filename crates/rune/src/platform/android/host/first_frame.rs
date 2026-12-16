//! One-shot first-frame presentation latch and JNI notification (`RuneView.onFirstFramePresented`).
//!
//! `FirstFrameLatch` compiles on every host platform so unit tests verify that missed frames
//! (`drew == false`) do not trigger early notification, the first presented frame (`drew == true`)
//! fires once, and `DetachForConfigChange` -> `nativeReattach` resets the latch for recreated
//! `Activity` / `RuneView` instances.

/// Per-bound-`RuneView` one-shot latch tracking whether `onFirstFramePresented()` has fired.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FirstFrameLatch {
    notified: bool,
}

impl FirstFrameLatch {
    /// Creates an unnotified latch for a freshly bound `RuneView`.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self { notified: false }
    }

    /// Records a draw outcome and returns `true` strictly once on the first `drew == true`.
    #[inline]
    pub(crate) fn on_frame_outcome(&mut self, drew: bool) -> bool {
        if !drew || self.notified {
            return false;
        }
        self.notified = true;
        true
    }

    /// Whether the currently bound `RuneView` has already been notified.
    #[inline]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn is_notified(&self) -> bool {
        self.notified
    }

    /// Resets the latch on detach/reattach so a recreated `RuneView` receives its own first-frame
    /// callback and any opt-in splash screen never hangs across configuration changes.
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.notified = false;
    }
}

#[cfg(target_os = "android")]
mod jni_bridge {
    #![allow(unsafe_code)]

    use rune_core::android_ffi::{JNIEnv, jclass, jmethodID};

    use crate::platform::android::bridge::{self, LocalRef};

    use super::super::Host;

    /// Looks up the optional `RuneView.onFirstFramePresented()V` method ID during `ViewBridge::bind`.
    pub(in super::super) unsafe fn lookup_method(env: *mut JNIEnv, cls: jclass) -> jmethodID {
        // SAFETY: `env` and `cls` are valid JNI handles passed from `ViewBridge::bind`.
        unsafe { bridge::method_id(env, cls, c"onFirstFramePresented", c"()V") }
    }

    impl Host {
        /// Latches the first presented frame for the bound `RuneView` and returns a promoted
        /// `(LocalRef, jmethodID)` to invoke outside the `HOST` `RefCell` borrow.
        pub(in super::super) fn take_first_frame_notify(
            &mut self,
            env: *mut JNIEnv,
            drew: bool,
        ) -> Option<(LocalRef, jmethodID)> {
            if !self.first_frame.on_frame_outcome(drew) {
                return None;
            }
            let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            let view = guard.as_ref()?;
            if view.on_first_frame_presented.is_null() {
                return None;
            }
            // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is live under `guard`.
            let obj = unsafe { LocalRef::promote(env, view.obj) }?;
            Some((obj, view.on_first_frame_presented))
        }
    }

    /// Invokes `RuneView.onFirstFramePresented()V` strictly AFTER releasing the `HOST` borrow so
    /// Kotlin `onFirstFrame` observers can safely touch views or re-enter `RuneView`.
    pub(in super::super) unsafe fn invoke_first_frame_presented(
        env: *mut JNIEnv,
        notify: Option<(LocalRef, jmethodID)>,
    ) {
        if let Some((obj, method)) = notify {
            // SAFETY: `env` is the UI thread's `JNIEnv*`, `obj` is an owned local ref, `method`
            // is `RuneView.onFirstFramePresented()V`, and `HOST` is not borrowed.
            unsafe { bridge::call_void_0(env, obj.obj(), method) };
        }
    }
}

#[cfg(target_os = "android")]
pub(super) use jni_bridge::{invoke_first_frame_presented, lookup_method};

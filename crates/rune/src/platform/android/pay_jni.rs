//! JNI bridge for opt-in Android Google Pay requests (`RuneView.startPayment` /
//! `nativePaymentResult`).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::{
    JNIEnv, JNINativeMethod, jint, jlong, jobject, jstring, jvalue,
};

use crate::pay::PaymentResult;
use crate::pay::plan::{GooglePayPlan, decode_android_status};

use super::bridge::{
    self, LocalRef, from_jstring, jni_clear_exception, jni_guard, jni_method, to_jstring_ref,
};
use super::host::{self, ViewBridge};

const START_PAYMENT_SIG: &CStr = c"(JILjava/lang/String;Ljava/lang/String;)V";

static SDK_AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Probes once during `JNI_OnLoad` (on the app classloader thread) whether the host APK bundles
/// `com.google.android.gms.wallet.Wallet`. No-op when `feature = "pay"` is disabled.
pub(super) unsafe fn probe_available(env: *mut JNIEnv) {
    if !cfg!(feature = "pay") || env.is_null() {
        return;
    }
    // SAFETY: `env` is the valid `JNIEnv*` supplied to `JNI_OnLoad`.
    let found = unsafe {
        let Some(find_class) = (**env).FindClass else {
            return;
        };
        let cls = LocalRef::adopt(
            env,
            find_class(env, c"com/google/android/gms/wallet/Wallet".as_ptr()),
        );
        if cls.obj().is_null() {
            jni_clear_exception(env);
            false
        } else {
            true
        }
    };
    SDK_AVAILABLE.store(found, Ordering::Release);
}

/// Returns whether `com.google.android.gms.wallet.Wallet` was detected in this APK.
#[cfg(feature = "pay")]
pub(crate) fn available() -> bool {
    SDK_AVAILABLE.load(Ordering::Acquire)
}

/// Returns the native JNI methods registered on `dev.rune.RuneView` for payment sheets.
pub(super) fn native_methods() -> [JNINativeMethod; 1] {
    [jni_method(
        c"nativePaymentResult",
        c"(JILjava/lang/String;)V",
        native_payment_result as *const () as *mut c_void,
    )]
}

/// Launches queued payment requests after releasing the thread-local `HOST` borrow.
pub(super) fn flush_pending(
    env: *mut JNIEnv,
    pending: Vec<(Arc<Mutex<Option<ViewBridge>>>, GooglePayPlan)>,
) {
    for (bridge, plan) in pending {
        let id = plan.id;
        if let Err(err) = start_payment(env, &bridge, &plan) {
            host::deliver_payment_from_jni(env, id, err);
        }
    }
}

fn start_payment(
    env: *mut JNIEnv,
    bridge: &Arc<Mutex<Option<ViewBridge>>>,
    plan: &GooglePayPlan,
) -> Result<(), PaymentResult> {
    let local_view = {
        let guard = bridge.lock().unwrap_or_else(|e| e.into_inner());
        let Some(view) = guard.as_ref() else {
            return Err(PaymentResult::Cancelled);
        };
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is alive under `guard`.
        unsafe { LocalRef::promote(env, view.obj) }.ok_or_else(|| {
            PaymentResult::Failed("failed to acquire JNI local ref for RuneView".into())
        })?
    };

    // SAFETY: `env` is valid and every local reference allocated here is owned by a `LocalRef`.
    unsafe {
        let Some(get_class) = (**env).GetObjectClass else {
            return Err(PaymentResult::Failed("JNI GetObjectClass unavailable".into()));
        };
        let cls = LocalRef::adopt(env, get_class(env, local_view.obj()));
        if cls.obj().is_null() {
            jni_clear_exception(env);
            return Err(PaymentResult::Failed("failed to inspect RuneView class".into()));
        }
        let method = bridge::method_id(env, cls.obj(), c"startPayment", START_PAYMENT_SIG);
        if method.is_null() {
            return Err(PaymentResult::Failed(
                "RuneView.startPayment is unavailable".into(),
            ));
        }
        let Some(ready_jstr) = to_jstring_ref(env, &plan.is_ready_json) else {
            return Err(PaymentResult::Failed(
                "failed to allocate JNI string for isReadyToPay request".into(),
            ));
        };
        let Some(data_jstr) = to_jstring_ref(env, &plan.payment_data_json) else {
            return Err(PaymentResult::Failed(
                "failed to allocate JNI string for PaymentDataRequest".into(),
            ));
        };
        let args = [
            jvalue { j: plan.id as jlong },
            jvalue {
                i: plan.environment as jint,
            },
            jvalue { l: ready_jstr.obj() },
            jvalue { l: data_jstr.obj() },
        ];
        if let Some(call) = (**env).CallVoidMethodA {
            call(env, local_view.obj(), method, args.as_ptr());
        }
        if let Some(msg) = take_exception_message(env) {
            Err(PaymentResult::Failed(msg))
        } else {
            Ok(())
        }
    }
}

unsafe extern "system" fn native_payment_result(
    env: *mut JNIEnv,
    _this: jobject,
    request_id: jlong,
    status: jint,
    value: jstring,
) {
    jni_guard((), || {
        let Ok(id) = u64::try_from(request_id) else {
            return;
        };
        if id == 0 {
            return;
        }
        // SAFETY: `env` and `value` (possibly null) are valid JNI handles passed from `RuneView`.
        let payload = if value.is_null() {
            None
        } else {
            unsafe { from_jstring(env, value) }
        };
        let result = decode_android_status(status, payload);
        host::deliver_payment_from_jni(env, id, result);
    })
}

unsafe fn take_exception_message(env: *mut JNIEnv) -> Option<String> {
    // SAFETY: `env` is a valid attached `JNIEnv*`; all local references are owned by `LocalRef`.
    unsafe {
        let exc = LocalRef::adopt(env, ((**env).ExceptionOccurred?)(env));
        if exc.obj().is_null() {
            return None;
        }
        if let Some(clear) = (**env).ExceptionClear {
            clear(env);
        }
        let mut msg = String::new();
        if let (Some(get_class), Some(get_method), Some(call_obj)) = (
            (**env).GetObjectClass,
            (**env).GetMethodID,
            (**env).CallObjectMethodA,
        ) {
            let cls = LocalRef::adopt(env, get_class(env, exc.obj()));
            if !cls.obj().is_null() {
                let to_string = get_method(
                    env,
                    cls.obj(),
                    c"toString".as_ptr(),
                    c"()Ljava/lang/String;".as_ptr(),
                );
                if !to_string.is_null() {
                    let jstr =
                        LocalRef::adopt(env, call_obj(env, exc.obj(), to_string, ptr::null()));
                    jni_clear_exception(env);
                    if !jstr.obj().is_null() {
                        msg = from_jstring(env, jstr.obj()).unwrap_or_default();
                    }
                } else {
                    jni_clear_exception(env);
                }
            } else {
                jni_clear_exception(env);
            }
        }
        if msg.is_empty() {
            msg = "Android JNI exception launching payment sheet".into();
        }
        Some(msg)
    }
}

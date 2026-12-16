//! Android JNI calls bridging `dev.rune.RuneView` and [`super::selection`].

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::{
    JNI_FALSE, JNI_TRUE, JNIEnv, JNINativeMethod, jboolean, jfloat, jint, jmethodID, jobject,
    jsize, jvalue,
};

use super::bridge::{LocalRef, jni_clear_exception, jni_guard, jni_method, to_jstring_ref};
use super::host::{self, ViewBridge};
use super::selection::{HandleKind, HandlePose, Presentation};

/// JNI method signature for `RuneView.updateSelectionUi`.
pub(super) const UPDATE_SELECTION_UI_SIG: &CStr =
    c"(ZFFFZFFFZFFFZFFI[Ljava/lang/String;Ljava/lang/String;FFFF)V";

/// Returns the native JNI methods on `dev.rune.RuneView` for touch text-selection handles and
/// floating toolbar actions.
pub(super) fn native_methods() -> [JNINativeMethod; 5] {
    [
        jni_method(
            c"nativeSelectionHandleGrab",
            c"(IFF)V",
            native_selection_handle_grab as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeSelectionHandleMove",
            c"(FF)V",
            native_selection_handle_move as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeSelectionHandleRelease",
            c"()V",
            native_selection_handle_release as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeSelectionCaretTap",
            c"()V",
            native_selection_caret_tap as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeSelectionToolbarAction",
            c"(I)V",
            native_selection_toolbar_action as *const () as *mut c_void,
        ),
    ]
}

#[inline]
fn jbool(v: bool) -> jboolean {
    if v { JNI_TRUE } else { JNI_FALSE }
}

#[inline]
fn pose_px(pose: Option<HandlePose>, scale: f32) -> (jboolean, f32, f32, f32) {
    match pose {
        Some(p) => (JNI_TRUE, p.x * scale, p.top * scale, p.bottom * scale),
        None => (JNI_FALSE, 0.0, 0.0, 0.0),
    }
}

unsafe fn to_jstring_array(env: *mut JNIEnv, items: &[Box<str>]) -> Option<LocalRef> {
    let len = jsize::try_from(items.len()).ok()?;
    // SAFETY: `env` is a valid UI-thread `JNIEnv*`; every local ref created is owned by `LocalRef`.
    unsafe {
        let find_class = (**env).FindClass?;
        let new_array = (**env).NewObjectArray?;
        let set_elem = (**env).SetObjectArrayElement?;
        let str_cls = LocalRef::adopt(env, find_class(env, c"java/lang/String".as_ptr()));
        if jni_clear_exception(env) || str_cls.obj().is_null() {
            return None;
        }
        let arr = LocalRef::adopt(env, new_array(env, len, str_cls.obj(), ptr::null_mut()));
        if jni_clear_exception(env) || arr.obj().is_null() {
            return None;
        }
        for (idx, item) in items.iter().enumerate() {
            let Some(jstr) = to_jstring_ref(env, item) else {
                return None;
            };
            set_elem(env, arr.obj(), idx as jsize, jstr.obj());
            if jni_clear_exception(env) {
                return None;
            }
        }
        Some(arr)
    }
}

/// Pushes `presentation` (converted from logical dp to physical view pixels via `scale`) to
/// `RuneView.updateSelectionUi` on the Android UI thread, outside any `HOST` borrow.
pub(super) unsafe fn apply_presentation_bridge(
    env: *mut JNIEnv,
    bridge: &Arc<Mutex<Option<ViewBridge>>>,
    scale: f32,
    p: Presentation,
) {
    let (obj, method): (LocalRef, jmethodID) = {
        let guard = bridge.lock().unwrap_or_else(|e| e.into_inner());
        let Some(view) = guard.as_ref() else { return };
        if view.update_selection_ui.is_null() || view.obj.is_null() {
            return;
        }
        // SAFETY: `env` is the UI thread's `JNIEnv*`; promote global ref to local ref so the
        // mutex is not held across the Java callback.
        let Some(local) = (unsafe { LocalRef::promote(env, view.obj) }) else {
            return;
        };
        (local, view.update_selection_ui)
    };
    // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
    let Some(suggestions_arr) = (unsafe { to_jstring_array(env, &p.toolbar_suggestions) }) else {
        return;
    };
    let learn_jstr = p.toolbar_learn_label.as_deref().and_then(|label| {
        // SAFETY: `env` is the UI thread's valid `JNIEnv*`.
        unsafe { to_jstring_ref(env, label) }
    });
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let (has_start, sx, st, sb) = pose_px(p.start, s);
    let (has_end, ex, et, eb) = pose_px(p.end, s);
    let (has_caret, cx, ct, cb) = pose_px(p.caret, s);
    let (has_mag, mx, my) = match p.magnifier {
        Some((x, y)) => (JNI_TRUE, x * s, y * s),
        None => (JNI_FALSE, 0.0, 0.0),
    };
    let args = [
        jvalue { z: has_start },
        jvalue { f: sx },
        jvalue { f: st },
        jvalue { f: sb },
        jvalue { z: has_end },
        jvalue { f: ex },
        jvalue { f: et },
        jvalue { f: eb },
        jvalue { z: has_caret },
        jvalue { f: cx },
        jvalue { f: ct },
        jvalue { f: cb },
        jvalue { z: jbool(has_mag != JNI_FALSE) },
        jvalue { f: mx },
        jvalue { f: my },
        jvalue { i: p.toolbar_actions.bits() },
        jvalue { l: suggestions_arr.obj() },
        jvalue { l: learn_jstr.as_ref().map_or(ptr::null_mut(), LocalRef::obj) },
        jvalue { f: p.toolbar_rect[0] * s },
        jvalue { f: p.toolbar_rect[1] * s },
        jvalue { f: p.toolbar_rect[2] * s },
        jvalue { f: p.toolbar_rect[3] * s },
    ];
    // SAFETY: `env`, `obj`, and `method` are valid UI-thread JNI handles matching
    // `UPDATE_SELECTION_UI_SIG`.
    unsafe {
        if let Some(call) = (**env).CallVoidMethodA {
            call(env, obj.obj(), method, args.as_ptr());
            jni_clear_exception(env);
        }
    }
}

/// Returns the earlier of two optional wake delays in seconds.
#[inline]
pub(super) fn merge_wake(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

unsafe extern "system" fn native_selection_handle_grab(
    env: *mut JNIEnv,
    _this: jobject,
    kind: jint,
    x_px: jfloat,
    y_px: jfloat,
) {
    jni_guard((), || {
        let Some(handle) = HandleKind::from_jni(kind) else { return };
        host::handle_selection_grab(env, handle, x_px, y_px);
    })
}

unsafe extern "system" fn native_selection_handle_move(
    env: *mut JNIEnv,
    _this: jobject,
    x_px: jfloat,
    y_px: jfloat,
) {
    jni_guard((), || {
        host::handle_selection_move(env, x_px, y_px);
    })
}

unsafe extern "system" fn native_selection_handle_release(env: *mut JNIEnv, _this: jobject) {
    jni_guard((), || {
        host::handle_selection_release(env);
    })
}

unsafe extern "system" fn native_selection_caret_tap(env: *mut JNIEnv, _this: jobject) {
    jni_guard((), || {
        host::handle_selection_caret_tap(env);
    })
}

unsafe extern "system" fn native_selection_toolbar_action(
    env: *mut JNIEnv,
    _this: jobject,
    action: jint,
) {
    jni_guard((), || {
        host::handle_selection_toolbar_action(env, action);
    })
}

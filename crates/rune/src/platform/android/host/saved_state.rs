//! JNI entry points for Android `Activity.onSaveInstanceState` (`nativeSaveState`) and
//! `onCreate(savedInstanceState)` / `RuneView.restoreSavedState` (`nativeRestoreState`).
//!
//! Kept in a dedicated module alongside `host/jni.rs` so `host/jni.rs` stays under the 800-line
//! soft cap and every JNI entry runs inside [`bridge::jni_guard`] with strict
//! [`MAX_SAVED_STATE_BYTES`] bounds before allocating.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

use jni_sys::{JNIEnv, JNINativeMethod, jbyte, jbyteArray, jobject, jsize};

use crate::app::saved_state::{
    MAX_SAVED_STATE_BYTES, clear_pending, decode_bundle, stage_pending_bytes,
};
use crate::platform::android::bridge::{jni_clear_exception, jni_guard, jni_method};
use crate::platform::android::machine::Event;

use super::HOST;
use super::emit::dispatch;

pub(super) fn native_methods() -> [JNINativeMethod; 2] {
    [
        jni_method(
            c"nativeSaveState",
            c"()[B",
            native_save_state as *const () as *mut c_void,
        ),
        jni_method(
            c"nativeRestoreState",
            c"([B)V",
            native_restore_state as *const () as *mut c_void,
        ),
    ]
}

unsafe fn to_jbyte_array_raw(env: *mut JNIEnv, bytes: &[u8]) -> jbyteArray {
    if env.is_null() || bytes.is_empty() || bytes.len() > MAX_SAVED_STATE_BYTES {
        return ptr::null_mut();
    }
    let Ok(len) = jsize::try_from(bytes.len()) else {
        return ptr::null_mut();
    };
    // SAFETY: `env` is a valid UI-thread `JNIEnv*`; `NewByteArray` allocates a fresh local
    // `jbyteArray` whose ownership transfers directly to the JNI caller on return.
    unsafe {
        let Some(new_array) = (**env).NewByteArray else {
            return ptr::null_mut();
        };
        let arr = new_array(env, len);
        if jni_clear_exception(env) || arr.is_null() {
            return ptr::null_mut();
        }
        let Some(set_region) = (**env).SetByteArrayRegion else {
            if let Some(del) = (**env).DeleteLocalRef {
                del(env, arr);
            }
            return ptr::null_mut();
        };
        set_region(env, arr, 0, len, bytes.as_ptr().cast::<jbyte>());
        if jni_clear_exception(env) {
            if let Some(del) = (**env).DeleteLocalRef {
                del(env, arr);
            }
            return ptr::null_mut();
        }
        arr
    }
}

unsafe fn from_jbyte_array_capped(
    env: *mut JNIEnv,
    arr: jbyteArray,
    max_bytes: usize,
) -> Result<Vec<u8>, usize> {
    if env.is_null() || arr.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `env` and `arr` are valid JNI handles; `GetArrayLength` and `GetByteArrayRegion`
    // read within the array's exact bounds and clear any pending exception before returning.
    unsafe {
        let Some(get_len) = (**env).GetArrayLength else {
            return Ok(Vec::new());
        };
        let len = get_len(env, arr);
        if jni_clear_exception(env) || len <= 0 {
            return Ok(Vec::new());
        }
        let Ok(len_usize) = usize::try_from(len) else {
            return Ok(Vec::new());
        };
        if len_usize > max_bytes {
            return Err(len_usize);
        }
        let Some(get_region) = (**env).GetByteArrayRegion else {
            return Ok(Vec::new());
        };
        let mut buf = vec![0u8; len_usize];
        get_region(env, arr, 0, len, buf.as_mut_ptr().cast::<jbyte>());
        if jni_clear_exception(env) {
            return Ok(Vec::new());
        }
        Ok(buf)
    }
}

unsafe extern "system" fn native_save_state(env: *mut JNIEnv, this: jobject) -> jbyteArray {
    jni_guard(ptr::null_mut(), || {
        if env.is_null() || this.is_null() {
            return ptr::null_mut();
        }
        let bytes = HOST.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let host = borrow.as_mut()?;
            if host.state.is_inactive() || !host.matches_view(env, this) {
                return None;
            }
            host.stack.save_state()
        });
        let Some(bytes) = bytes else {
            return ptr::null_mut();
        };
        // SAFETY: `env` is the UI thread's valid `JNIEnv*`; `to_jbyte_array_raw` returns a
        // freshly allocated local `jbyteArray` or null on failure/cap violation.
        unsafe { to_jbyte_array_raw(env, &bytes) }
    })
}

unsafe extern "system" fn native_restore_state(
    env: *mut JNIEnv,
    this: jobject,
    data: jbyteArray,
) {
    jni_guard((), || {
        if env.is_null() {
            return;
        }
        let is_live_host = HOST.with(|slot| {
            slot.borrow().as_ref().is_some_and(|host| {
                host.has_initial && !host.state.is_inactive() && host.matches_view(env, this)
            })
        });
        if data.is_null() {
            if !is_live_host {
                clear_pending();
            }
            return;
        }
        // SAFETY: `env` and `data` are valid JNI handles passed from `RuneView`; capped before
        // allocating so an oversized Java `byte[]` cannot cause a large allocation or panic.
        let raw = match unsafe { from_jbyte_array_capped(env, data, MAX_SAVED_STATE_BYTES) } {
            Ok(bytes) => bytes,
            Err(actual) => {
                eprintln!(
                    "rune: rejecting oversized Android saved state ({actual} bytes exceeds {MAX_SAVED_STATE_BYTES}-byte limit)",
                );
                if !is_live_host {
                    clear_pending();
                }
                return;
            }
        };
        if raw.is_empty() {
            if !is_live_host {
                clear_pending();
            }
            return;
        }
        if is_live_host {
            let Some(bundle) = decode_bundle(&raw) else {
                return;
            };
            let changed = HOST.with(|slot| {
                let mut borrow = slot.borrow_mut();
                let Some(host) = borrow.as_mut() else {
                    return false;
                };
                if host.state.is_inactive() || !host.matches_view(env, this) {
                    return false;
                }
                host.stack.apply_saved_bundle(bundle)
            });
            if changed {
                let handled = dispatch(env, this, Event::Wake, ptr::null_mut());
                drop(handled);
            }
        } else {
            let staged = stage_pending_bytes(Some(&raw));
            drop(staged);
        }
    })
}
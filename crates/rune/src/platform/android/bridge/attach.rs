//! Thread-local daemon JNI attachment for `rune`'s Android bridge, backed by
//! [`rune_core::android_jni`] so `rune` and `rune-notify` share a single `TLS_STATE` and
//! `pthread_key_create` teardown destructor across the process.

use std::ffi::c_void;
use std::ptr;

use rune_core::android_ffi::{JNIEnv, JNIInvokeInterface_, JavaVM, JavaVMAttachArgs};
use rune_core::android_jni::{JniAttachArgs, JniInvokeOps, with_attached_env};

/// Returns `vm`'s `JNIInvokeInterface_` function table when both pointers are non-null.
///
/// # Safety
/// `vm` must be null or a valid `JavaVM*` pointing to a live `JNIInvokeInterface_`.
unsafe fn vm_table<'a>(vm: *mut JavaVM) -> Option<&'a JNIInvokeInterface_> {
    if vm.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `vm` is valid and points to a live `JNIInvokeInterface_` table.
    unsafe { (*vm).as_ref() }
}

#[derive(Clone, Copy)]
struct RuneJniOps;

// SAFETY: delegates directly to `vm`'s typed `rune_core::android_ffi::JNIInvokeInterface_` table while upholding
// JNI 1.6 pointer and thread-affinity contracts.
unsafe impl JniInvokeOps for RuneJniOps {
    unsafe fn get_env(vm: *mut c_void, penv: *mut *mut c_void, version: i32) -> Option<i32> {
        let vm = vm.cast::<JavaVM>();
        // SAFETY: `vm` is valid for the ART process lifetime and `penv` is a writable out-pointer.
        unsafe {
            let get_env = vm_table(vm)?.GetEnv?;
            Some(get_env(vm, penv, version))
        }
    }

    unsafe fn attach_daemon(
        vm: *mut c_void,
        penv: *mut *mut c_void,
        args: &JniAttachArgs,
    ) -> Option<i32> {
        let vm = vm.cast::<JavaVM>();
        let mut raw_args = JavaVMAttachArgs {
            version: args.version,
            name: args.name,
            group: args.group.cast(),
        };
        // SAFETY: `vm` is valid; `raw_args` lives across the call and `raw_args.name` is null or
        // a valid NUL-terminated Modified UTF-8 string.
        unsafe {
            let attach = vm_table(vm)?.AttachCurrentThreadAsDaemon?;
            Some(attach(vm, penv, ptr::from_mut(&mut raw_args).cast::<c_void>()))
        }
    }

    unsafe fn attach(
        vm: *mut c_void,
        penv: *mut *mut c_void,
        args: &JniAttachArgs,
    ) -> Option<i32> {
        let vm = vm.cast::<JavaVM>();
        let mut raw_args = JavaVMAttachArgs {
            version: args.version,
            name: args.name,
            group: args.group.cast(),
        };
        // SAFETY: `vm` is valid; `raw_args` lives across the call and `raw_args.name` is null or
        // a valid NUL-terminated Modified UTF-8 string.
        unsafe {
            let attach = vm_table(vm)?.AttachCurrentThread?;
            Some(attach(vm, penv, ptr::from_mut(&mut raw_args).cast::<c_void>()))
        }
    }

    unsafe fn detach(vm: *mut c_void) {
        let vm = vm.cast::<JavaVM>();
        // SAFETY: `vm` is the live process `JavaVM*` currently attached on this thread.
        unsafe {
            if let Some(detach) = vm_table(vm).and_then(|t| t.DetachCurrentThread) {
                let _ = detach(vm);
            }
        }
    }
}

/// Runs `f` with a `JNIEnv*` attached to the current thread.
pub(super) fn with_jni_env<R>(vm: *mut JavaVM, f: impl FnOnce(*mut JNIEnv) -> R) -> Option<R> {
    // SAFETY: `vm` is null or the process-lifetime `JavaVM*` registered during `JNI_OnLoad`.
    unsafe { with_attached_env::<RuneJniOps, _>(vm.cast::<c_void>(), |env| f(env.cast::<JNIEnv>())) }
}

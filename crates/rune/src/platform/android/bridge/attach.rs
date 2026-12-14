//! Thread-local daemon JNI attachment with preserved Rust OS thread names.
//!
//! Attaching and detaching on every JNI call forces ART to allocate a fresh `java.lang.Thread`
//! peer each time and overwrites the Linux thread name (`task_struct::comm`) with `Thread-NN`
//! whenever `JavaVMAttachArgs` is omitted. Instead, detached Rust threads read their own name via
//! `prctl(PR_GET_NAME)` (available since Android API 1), attach once via
//! `AttachCurrentThreadAsDaemon` (falling back to `AttachCurrentThread`), and cache attachment
//! for the thread's lifetime using a `pthread_key_create` destructor that detaches on thread exit.
//!
//! Already-attached threads (`GetEnv == JNI_OK`) take a single fast `GetEnv` call and are never
//! registered in TLS or detached. During thread teardown (`TLS_STATE == 2` or `AccessError`), or
//! if POSIX TLS key registration fails, calls fall back to a scoped [`DetachGuard`] that still
//! passes the thread's Modified UTF-8 name.

use std::cell::Cell;
use std::ffi::{c_ulong, c_void};
use std::ptr;
use std::sync::OnceLock;

use jni_sys::{
    JNI_EDETACHED, JNI_OK, JNI_VERSION_1_6, JNIEnv, JNIInvokeInterface_, JavaVM, JavaVMAttachArgs,
};

use super::thread_name::encode_modified_utf8_thread_name;

const STATE_UNATTACHED: u8 = 0;
const STATE_ATTACHED_CACHED: u8 = 1;
const STATE_TLS_TEARING_DOWN: u8 = 2;

static DETACH_KEY: OnceLock<Option<libc::pthread_key_t>> = OnceLock::new();

thread_local! {
    static TLS_STATE: Cell<u8> = const { Cell::new(STATE_UNATTACHED) };
}

struct DetachGuard(*mut JavaVM);

impl Drop for DetachGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the live process `JavaVM*` that `with_jni_env` attached on this
        // thread without TLS caching.
        unsafe {
            detach_vm(self.0);
        }
    }
}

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

/// Detaches the current thread from `vm` when `vm` and its `DetachCurrentThread` slot are valid.
///
/// # Safety
/// `vm` must be null or a valid `JavaVM*` attached on the calling thread.
unsafe fn detach_vm(vm: *mut JavaVM) {
    // SAFETY: caller guarantees `vm` is a valid `JavaVM*` attached on this thread.
    unsafe {
        if let Some(detach) = vm_table(vm).and_then(|t| t.DetachCurrentThread) {
            let _ = detach(vm);
        }
    }
}

/// POSIX TLS key destructor registered via `pthread_key_create`: marks this thread as tearing
/// down so late Rust TLS destructors fall back to scoped detachment, then detaches from ART.
unsafe extern "C" fn detach_thread_on_exit(raw_vm: *mut c_void) {
    if TLS_STATE.try_with(|state| state.set(STATE_TLS_TEARING_DOWN)).is_err() {}
    if raw_vm.is_null() {
        return;
    }
    // SAFETY: `raw_vm` was stored on this thread via `pthread_setspecific` after a successful JNI
    // attach to the process-lifetime `JavaVM*`.
    unsafe {
        detach_vm(raw_vm.cast::<JavaVM>());
    }
}

fn detach_key() -> Option<libc::pthread_key_t> {
    *DETACH_KEY.get_or_init(|| {
        let mut key: libc::pthread_key_t = 0;
        // SAFETY: `key` is valid aligned storage and `detach_thread_on_exit` matches POSIX's
        // `extern "C" fn(*mut c_void)` destructor ABI.
        let rc = unsafe { libc::pthread_key_create(&mut key, Some(detach_thread_on_exit)) };
        if rc == 0 { Some(key) } else { None }
    })
}

fn read_current_thread_comm() -> Option<[u8; 16]> {
    let mut comm = [0u8; 16];
    // SAFETY: `PR_GET_NAME` writes at most 16 bytes (15 bytes + NUL) into `comm` and is
    // available on every Android API level (unlike `pthread_getname_np`, which requires API 26).
    let rc = unsafe {
        libc::prctl(
            libc::PR_GET_NAME,
            comm.as_mut_ptr(),
            0 as c_ulong,
            0 as c_ulong,
            0 as c_ulong,
        )
    };
    if rc == 0 { Some(comm) } else { None }
}

fn try_cache_attached_thread(vm: *mut JavaVM) -> bool {
    let can_cache = TLS_STATE
        .try_with(|state| state.get() != STATE_TLS_TEARING_DOWN)
        .unwrap_or(false);
    if !can_cache {
        return false;
    }
    let Some(key) = detach_key() else {
        return false;
    };
    // SAFETY: `key` was created by `pthread_key_create` with `detach_thread_on_exit`, and `vm`
    // is the process-lifetime `JavaVM*` currently attached on this thread.
    let rc = unsafe { libc::pthread_setspecific(key, vm.cast::<c_void>().cast_const()) };
    if rc != 0 {
        return false;
    }
    if TLS_STATE.try_with(|state| state.set(STATE_ATTACHED_CACHED)).is_err() {}
    true
}

/// Runs `f` with a `JNIEnv*` attached to the current thread.
///
/// Detached threads attach as JNI daemons while preserving their Linux thread name and remain
/// attached until thread exit (or detach immediately via [`DetachGuard`] during TLS teardown).
pub(in super::super) fn with_jni_env<R>(
    vm: *mut JavaVM,
    f: impl FnOnce(*mut JNIEnv) -> R,
) -> Option<R> {
    if vm.is_null() {
        return None;
    }
    let mut env_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `vm` is valid for the ART process lifetime; `GetEnv` writes into `env_ptr`.
    let (vtable, rc) = unsafe {
        let vtable = vm_table(vm)?;
        let rc = (vtable.GetEnv?)(vm, &mut env_ptr, JNI_VERSION_1_6);
        (vtable, rc)
    };
    let _detach = if rc == JNI_EDETACHED {
        let mut name_buf = [0u8; 32];
        let name = read_current_thread_comm()
            .and_then(|comm| encode_modified_utf8_thread_name(&comm, &mut name_buf))
            .unwrap_or(ptr::null_mut());
        let mut args = JavaVMAttachArgs {
            version: JNI_VERSION_1_6,
            name,
            group: ptr::null_mut(),
        };
        let args_ptr = ptr::from_mut(&mut args).cast::<c_void>();
        // SAFETY: `vm` is valid; `args` and `name_buf` remain live across the attach call and
        // `args.name` is null or a NUL-terminated Modified UTF-8 string inside `name_buf`.
        let attach_rc = unsafe {
            if let Some(attach_daemon) = vtable.AttachCurrentThreadAsDaemon {
                let daemon_rc = attach_daemon(vm, &mut env_ptr, args_ptr);
                if daemon_rc == JNI_OK && !env_ptr.is_null() {
                    daemon_rc
                } else if let Some(attach) = vtable.AttachCurrentThread {
                    env_ptr = ptr::null_mut();
                    attach(vm, &mut env_ptr, args_ptr)
                } else {
                    daemon_rc
                }
            } else {
                let attach = vtable.AttachCurrentThread?;
                attach(vm, &mut env_ptr, args_ptr)
            }
        };
        if attach_rc != JNI_OK || env_ptr.is_null() {
            return None;
        }
        if try_cache_attached_thread(vm) {
            None
        } else {
            Some(DetachGuard(vm))
        }
    } else if rc == JNI_OK && !env_ptr.is_null() {
        None
    } else {
        return None;
    };
    Some(f(env_ptr.cast::<JNIEnv>()))
}

#[cfg(test)]
pub(in super::super) fn set_tls_state_for_test(state: u8) {
    if TLS_STATE.try_with(|cell| cell.set(state)).is_err() {}
}

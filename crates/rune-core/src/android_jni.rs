//! Shared Android JNI thread-attachment, Modified UTF-8 thread-name encoding, and process-wide
//! teardown coordination for `rune` and `rune-notify`.
//!
//! Keeping a single `TLS_STATE` and a single POSIX `pthread_key_create` destructor here ensures
//! that once a thread detaches during exit, late callbacks from *either* `rune` or `rune-notify`
//! observe [`STATE_TLS_TEARING_DOWN`] and fall back to a scoped [`DetachGuard`] instead of
//! re-caching a fresh attachment during teardown.

#![allow(unsafe_code)]

use std::cell::Cell;
#[cfg(not(unix))]
use std::cell::RefCell;
use std::ffi::{c_char, c_void};
use std::ptr;
#[cfg(unix)]
use std::sync::OnceLock;

/// JNI 1.6 `JNI_OK` return code.
pub const JNI_OK: i32 = 0;
/// JNI 1.6 `JNI_EDETACHED` return code.
pub const JNI_EDETACHED: i32 = -2;
/// JNI 1.6 interface version (`JNI_VERSION_1_6`).
pub const JNI_VERSION_1_6: i32 = 0x0001_0006;

/// Thread has not cached a JNI attachment via this module.
pub const STATE_UNATTACHED: u8 = 0;
/// Thread is daemon-attached and registered for automatic detach on thread exit.
pub const STATE_ATTACHED_CACHED: u8 = 1;
/// Thread is exiting; late JNI calls must use a scoped [`DetachGuard`] and never re-cache.
pub const STATE_TLS_TEARING_DOWN: u8 = 2;

/// Maximum non-NUL bytes the Linux kernel stores in `task_struct::comm` (`TASK_COMM_LEN - 1`).
const MAX_COMM_BYTES: usize = 15;

/// JNI 1.6 `JavaVMAttachArgs` values passed to [`JniInvokeOps::attach_daemon`] /
/// [`JniInvokeOps::attach`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JniAttachArgs {
    pub version: i32,
    pub name: *mut c_char,
    pub group: *mut c_void,
}

/// Minimal JNI 1.6 `JavaVM` invocation operations (`GetEnv`, `AttachCurrentThreadAsDaemon`,
/// `AttachCurrentThread`, `DetachCurrentThread`), abstracting over real
/// `crate::android_ffi::JNIInvokeInterface_` on Android and mock vtables in cross-platform tests.
///
/// # Safety
/// Implementations must uphold JNI 1.6 pointer and thread-affinity contracts for `vm`.
pub unsafe trait JniInvokeOps: Copy + 'static {
    /// Calls `GetEnv(vm, penv, version)`, returning `None` if `vm` or its `GetEnv` slot is null.
    ///
    /// # Safety
    /// `vm` must be a valid `JavaVM*` and `penv` a valid writable out-pointer.
    unsafe fn get_env(vm: *mut c_void, penv: *mut *mut c_void, version: i32) -> Option<i32>;

    /// Calls `AttachCurrentThreadAsDaemon(vm, penv, args)`, returning `None` if the slot is absent.
    ///
    /// # Safety
    /// `vm` must be valid, `penv` writable, and `args.name` null or NUL-terminated Modified UTF-8.
    unsafe fn attach_daemon(
        vm: *mut c_void,
        penv: *mut *mut c_void,
        args: &JniAttachArgs,
    ) -> Option<i32>;

    /// Calls `AttachCurrentThread(vm, penv, args)`, returning `None` if the slot is absent.
    ///
    /// # Safety
    /// `vm` must be valid, `penv` writable, and `args.name` null or NUL-terminated Modified UTF-8.
    unsafe fn attach(
        vm: *mut c_void,
        penv: *mut *mut c_void,
        args: &JniAttachArgs,
    ) -> Option<i32>;

    /// Calls `DetachCurrentThread(vm)` when present.
    ///
    /// # Safety
    /// `vm` must be a valid `JavaVM*` currently attached on the calling thread.
    unsafe fn detach(vm: *mut c_void);
}

struct DetachSlot {
    vm: *mut c_void,
    detach: unsafe fn(*mut c_void),
}

struct DetachGuard {
    vm: *mut c_void,
    detach: unsafe fn(*mut c_void),
}

impl Drop for DetachGuard {
    fn drop(&mut self) {
        // SAFETY: `self.vm` was attached on this thread without TLS caching and `self.detach` is
        // the matching `JniInvokeOps::detach` function.
        unsafe { (self.detach)(self.vm) };
    }
}

thread_local! {
    static TLS_STATE: Cell<u8> = const { Cell::new(STATE_UNATTACHED) };
}

#[cfg(unix)]
static DETACH_KEY: OnceLock<Option<libc::pthread_key_t>> = OnceLock::new();

#[cfg(unix)]
unsafe extern "C" fn detach_thread_on_exit(raw_slot: *mut c_void) {
    let _ignored = TLS_STATE.try_with(|state| state.set(STATE_TLS_TEARING_DOWN));
    if raw_slot.is_null() {
        return;
    }
    // SAFETY: `raw_slot` was allocated by `Box::into_raw` in `try_cache_attached_thread` and
    // stored in this thread's POSIX TLS slot; bionic clears the slot before invoking us once.
    let slot = unsafe { Box::from_raw(raw_slot.cast::<DetachSlot>()) };
    // SAFETY: `slot.vm` is the process-lifetime `JavaVM*` attached on this thread.
    unsafe { (slot.detach)(slot.vm) };
}

#[cfg(unix)]
fn detach_key() -> Option<libc::pthread_key_t> {
    *DETACH_KEY.get_or_init(|| {
        let mut key: libc::pthread_key_t = 0;
        // SAFETY: `key` is valid aligned storage and `detach_thread_on_exit` matches POSIX's
        // `extern "C" fn(*mut c_void)` destructor ABI.
        let rc = unsafe { libc::pthread_key_create(&mut key, Some(detach_thread_on_exit)) };
        if rc == 0 { Some(key) } else { None }
    })
}

#[cfg(not(unix))]
struct TlsExitGuard(DetachSlot);

#[cfg(not(unix))]
impl Drop for TlsExitGuard {
    fn drop(&mut self) {
        if TLS_STATE.try_with(|state| state.set(STATE_TLS_TEARING_DOWN)).is_err() {}
        // SAFETY: `self.0.vm` was cached on this thread and detaches once as the thread exits.
        unsafe { (self.0.detach)(self.0.vm) };
    }
}

#[cfg(not(unix))]
thread_local! {
    static TLS_EXIT_GUARD: RefCell<Option<TlsExitGuard>> = const { RefCell::new(None) };
}

fn try_cache_attached_thread(vm: *mut c_void, detach: unsafe fn(*mut c_void)) -> bool {
    let can_cache = TLS_STATE
        .try_with(|state| state.get() != STATE_TLS_TEARING_DOWN)
        .unwrap_or(false);
    if !can_cache {
        return false;
    }
    #[cfg(unix)]
    {
        let Some(key) = detach_key() else {
            return false;
        };
        // SAFETY: `key` was created by `pthread_key_create`; reading our own thread's slot is safe.
        let existing = unsafe { libc::pthread_getspecific(key) };
        if !existing.is_null() {
            // SAFETY: `existing` was allocated by `Box::into_raw` on this same thread and remains
            // exclusively owned by this thread until `detach_thread_on_exit` runs.
            unsafe {
                let slot = &mut *existing.cast::<DetachSlot>();
                slot.vm = vm;
                slot.detach = detach;
            }
            let _ignored = TLS_STATE.try_with(|state| state.set(STATE_ATTACHED_CACHED));
            return true;
        }
        let boxed = Box::into_raw(Box::new(DetachSlot { vm, detach }));
        // SAFETY: `key` is valid; `boxed` transfers ownership to `detach_thread_on_exit` on `0`.
        let rc = unsafe { libc::pthread_setspecific(key, boxed.cast::<c_void>().cast_const()) };
        if rc != 0 {
            // SAFETY: `pthread_setspecific` failed so no destructor will observe `boxed`.
            drop(unsafe { Box::from_raw(boxed) });
            return false;
        }
        let _ignored = TLS_STATE.try_with(|state| state.set(STATE_ATTACHED_CACHED));
        true
    }
    #[cfg(not(unix))]
    {
        let ok = TLS_EXIT_GUARD
            .try_with(|cell| {
                let mut guard = cell.borrow_mut();
                if let Some(existing) = guard.as_mut() {
                    existing.0.vm = vm;
                    existing.0.detach = detach;
                } else {
                    *guard = Some(TlsExitGuard(DetachSlot { vm, detach }));
                }
            })
            .is_ok();
        if !ok {
            return false;
        }
        if TLS_STATE.try_with(|state| state.set(STATE_ATTACHED_CACHED)).is_err() {}
        true
    }
}

/// Encodes a raw 16-byte `prctl(PR_GET_NAME)` buffer into `out` as a NUL-terminated Modified
/// UTF-8 C string suitable for `JavaVMAttachArgs::name`.
///
/// Strips any incomplete trailing UTF-8 scalar truncated by the kernel at byte 15 and encodes
/// supplementary scalars (`U+10000..=U+10FFFF`) as 6-byte CESU-8 surrogate pairs so ART CheckJNI
/// never aborts on 4-byte standard UTF-8 sequences. Returns `None` when empty or invalid.
pub fn encode_modified_utf8_thread_name(
    raw_comm: &[u8; 16],
    out: &mut [u8; 32],
) -> Option<*mut c_char> {
    let raw_len = raw_comm[..MAX_COMM_BYTES]
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(MAX_COMM_BYTES);
    let raw = &raw_comm[..raw_len];

    let valid = match std::str::from_utf8(raw) {
        Ok(s) => s,
        Err(err) => std::str::from_utf8(&raw[..err.valid_up_to()]).unwrap_or(""),
    };
    if valid.is_empty() {
        return None;
    }

    let mut pos = 0usize;
    let mut utf8_buf = [0u8; 4];
    for ch in valid.chars() {
        let code = ch as u32;
        if code <= 0xFFFF {
            // `raw` stops before the first NUL byte, so `code` is in `0x0001..=0xFFFF`, where
            // standard UTF-8 and JNI Modified UTF-8 are byte-for-byte identical.
            let encoded = ch.encode_utf8(&mut utf8_buf).as_bytes();
            if pos + encoded.len() >= out.len() {
                break;
            }
            out[pos..pos + encoded.len()].copy_from_slice(encoded);
            pos += encoded.len();
        } else {
            // Supplementary scalar (`U+10000..=U+10FFFF`): encode its UTF-16 surrogate pair as
            // two 3-byte CESU-8 sequences (6 bytes total) so CheckJNI accepts it.
            if pos + 6 >= out.len() {
                break;
            }
            let adjusted = code - 0x1_0000;
            let high = 0xD800 + (adjusted >> 10);
            let low = 0xDC00 + (adjusted & 0x3FF);
            out[pos] = 0xE0 | ((high >> 12) as u8);
            out[pos + 1] = 0x80 | (((high >> 6) & 0x3F) as u8);
            out[pos + 2] = 0x80 | ((high & 0x3F) as u8);
            out[pos + 3] = 0xE0 | ((low >> 12) as u8);
            out[pos + 4] = 0x80 | (((low >> 6) & 0x3F) as u8);
            out[pos + 5] = 0x80 | ((low & 0x3F) as u8);
            pos += 6;
        }
    }

    if pos == 0 {
        return None;
    }
    out[pos] = 0;
    Some(out.as_mut_ptr().cast::<c_char>())
}

/// Reads the current thread's OS name into a 16-byte Linux `comm` buffer (up to 15 bytes + NUL).
///
/// On Android this invokes `prctl(PR_GET_NAME)` (available since API 1, avoiding API 26+
/// `pthread_getname_np`). On non-Android hosts it copies up to 15 bytes of the Rust thread name.
pub fn read_current_thread_comm() -> Option<[u8; 16]> {
    #[cfg(target_os = "android")]
    {
        use std::ffi::c_ulong;
        let mut comm = [0u8; 16];
        // SAFETY: `PR_GET_NAME` writes at most 16 bytes (15 bytes + NUL) into `comm` and is
        // available on every Android API level.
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
    #[cfg(not(target_os = "android"))]
    {
        let current = std::thread::current();
        let name = current.name()?;
        let bytes = name.as_bytes();
        let n = bytes.len().min(MAX_COMM_BYTES);
        let mut comm = [0u8; 16];
        comm[..n].copy_from_slice(&bytes[..n]);
        Some(comm)
    }
}

/// Runs `f` with a `JNIEnv*` attached to the current thread, caching daemon attachment per thread
/// with preserved OS thread names and detaching automatically on thread exit (or synchronously via
/// [`DetachGuard`] during TLS teardown or TLS key failure).
///
/// # Safety
/// `vm` must be null or a valid `JavaVM*` live for the remainder of the process lifetime.
pub unsafe fn with_attached_env<Ops: JniInvokeOps, R>(
    vm: *mut c_void,
    f: impl FnOnce(*mut c_void) -> R,
) -> Option<R> {
    if vm.is_null() {
        return None;
    }
    let mut env_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `vm` is valid for the process lifetime per caller contract; `get_env` writes into
    // `env_ptr`.
    let rc = unsafe { Ops::get_env(vm, &mut env_ptr, JNI_VERSION_1_6)? };
    let _detach = if rc == JNI_EDETACHED {
        let mut name_buf = [0u8; 32];
        let name = read_current_thread_comm()
            .and_then(|comm| encode_modified_utf8_thread_name(&comm, &mut name_buf))
            .unwrap_or(ptr::null_mut());
        let args = JniAttachArgs {
            version: JNI_VERSION_1_6,
            name,
            group: ptr::null_mut(),
        };
        // SAFETY: `vm` is valid; `args` and `name_buf` remain live across the attach call and
        // `args.name` is null or a NUL-terminated Modified UTF-8 string inside `name_buf`.
        let attach_rc = unsafe {
            if let Some(daemon_rc) = Ops::attach_daemon(vm, &mut env_ptr, &args) {
                if daemon_rc == JNI_OK && !env_ptr.is_null() {
                    daemon_rc
                } else {
                    env_ptr = ptr::null_mut();
                    Ops::attach(vm, &mut env_ptr, &args).unwrap_or(daemon_rc)
                }
            } else {
                Ops::attach(vm, &mut env_ptr, &args)?
            }
        };
        if attach_rc != JNI_OK || env_ptr.is_null() {
            return None;
        }
        if try_cache_attached_thread(vm, Ops::detach) {
            None
        } else {
            Some(DetachGuard {
                vm,
                detach: Ops::detach,
            })
        }
    } else if rc == JNI_OK && !env_ptr.is_null() {
        None
    } else {
        return None;
    };
    Some(f(env_ptr))
}

/// Overrides the current thread's shared JNI TLS state for unit tests simulating thread teardown.
pub fn set_tls_state_for_test(state: u8) {
    if TLS_STATE.try_with(|cell| cell.set(state)).is_err() {}
}

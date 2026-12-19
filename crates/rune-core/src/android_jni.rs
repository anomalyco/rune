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

crate::tls::thread_local! {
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

/// Default `Activity.requestPermissions` request code for `POST_NOTIFICATIONS` (`0x5257`,
/// following `RuneActivity`'s `0x5255` document picker and `0x5256` user presence codes).
pub const REQUEST_CODE_POST_NOTIFICATIONS: i32 = 0x5257;

/// Android `Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY` (`0x0010_0000`).
pub const FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY: u32 = 0x0010_0000;

/// Maximum notification taps buffered in FIFO order before `rune-notify` installs its handler.
pub const MAX_PENDING_NOTIFY_TAPS: usize = 32;

/// Upper bound on encoded Android notification tap payload size (64 KiB, well under Android's
/// 1 MiB Binder transaction cap).
pub const MAX_NOTIFY_PAYLOAD_BYTES: usize = 64 * 1024;

/// Raw notification tap fields captured by `rune`'s Android host (`RuneActivity` / `RuneView`)
/// for forwarding to `rune-notify`, or buffering in FIFO order if `rune-notify` has not yet
/// registered its runtime hooks (for example when `on_click` is installed inside `on_ready`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingAndroidNotifyTap {
    pub flags: u32,
    pub payload: Option<String>,
    pub fallback_id: Option<String>,
    pub action: Option<String>,
    pub nonce: Option<String>,
}

/// Reports whether `tap` carries a Rune notification extra and was not replayed from Android
/// Recents (`FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`).
pub fn should_accept_notify_tap(tap: &PendingAndroidNotifyTap) -> bool {
    (tap.flags & FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) == 0
        && (tap.payload.is_some() || tap.fallback_id.is_some())
}

enum TapPhase {
    Buffering,
    Draining,
    Ready(fn(PendingAndroidNotifyTap) -> bool),
}

struct TapQueueInner {
    phase: TapPhase,
    pending: std::collections::VecDeque<PendingAndroidNotifyTap>,
    max_pending: usize,
}

/// Serializes buffered Android notification tap delivery during hook registration without holding
/// its mutex across callbacks.
///
/// While in `Buffering` or `Draining`, incoming taps append to the back of the bounded FIFO queue
/// so concurrent or re-entrant taps never overtake earlier cold-start taps. Once the queue is
/// empty the state transitions to `Ready` and subsequent taps invoke
/// the hook directly outside the mutex.
#[doc(hidden)]
pub struct AndroidNotifyTapQueue {
    state: std::sync::Mutex<TapQueueInner>,
}

impl AndroidNotifyTapQueue {
    /// Creates an empty queue in the `Buffering` phase with an upper bound of `max_pending` items.
    pub const fn new(max_pending: usize) -> Self {
        Self {
            state: std::sync::Mutex::new(TapQueueInner {
                phase: TapPhase::Buffering,
                pending: std::collections::VecDeque::new(),
                max_pending,
            }),
        }
    }

    /// Installs `on_tap` once and drains all queued taps in FIFO order outside the mutex.
    ///
    /// Concurrent or re-entrant calls while already draining or ready return immediately without
    /// replacing the installed hook. A `Drop` guard transitions `Draining` to `Ready` on unwind so
    /// a panicking callback can never wedge future taps.
    pub fn install_and_drain(&self, on_tap: fn(PendingAndroidNotifyTap) -> bool) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(guard.phase, TapPhase::Buffering) {
                return;
            }
            guard.phase = TapPhase::Draining;
        }

        struct DrainGuard<'a> {
            queue: &'a AndroidNotifyTapQueue,
            hook: fn(PendingAndroidNotifyTap) -> bool,
            active: bool,
        }

        impl Drop for DrainGuard<'_> {
            fn drop(&mut self) {
                if !self.active {
                    return;
                }
                let mut guard = self.queue.state.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(guard.phase, TapPhase::Draining) {
                    guard.pending.clear();
                    guard.phase = TapPhase::Ready(self.hook);
                }
            }
        }

        let mut drain_guard = DrainGuard {
            queue: self,
            hook: on_tap,
            active: true,
        };

        loop {
            let next = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match guard.pending.pop_front() {
                    Some(tap) => Some(tap),
                    None => {
                        guard.phase = TapPhase::Ready(on_tap);
                        drain_guard.active = false;
                        None
                    }
                }
            };
            let Some(tap) = next else {
                return;
            };
            let _ = on_tap(tap);
        }
    }

    /// Delivers `tap` directly when `Ready`, or appends it to the FIFO buffer when `Buffering` or
    /// `Draining` (evicting the oldest entry if full). Rejects invalid/history-flagged taps.
    pub fn dispatch(&self, tap: PendingAndroidNotifyTap) -> bool {
        if !should_accept_notify_tap(&tap) {
            return false;
        }
        let hook = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match guard.phase {
                TapPhase::Ready(on_tap) => Some(on_tap),
                TapPhase::Buffering | TapPhase::Draining => {
                    if guard.max_pending > 0 {
                        if guard.pending.len() >= guard.max_pending {
                            guard.pending.pop_front();
                        }
                        guard.pending.push_back(tap);
                    }
                    return true;
                }
            }
        };
        hook.is_some_and(|f| f(tap))
    }
}

#[cfg(target_os = "android")]
mod notify_bridge {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::{Mutex, OnceLock};

    use crate::android_ffi::{JNI_FALSE, JNIEnv, jobject};

    use super::{
        AndroidNotifyTapQueue, MAX_PENDING_NOTIFY_TAPS, PendingAndroidNotifyTap,
        should_accept_notify_tap,
    };

    type PermissionResultFn = fn(i32, &[&str], &[i32]) -> bool;

    static TAP_QUEUE: AndroidNotifyTapQueue = AndroidNotifyTapQueue::new(MAX_PENDING_NOTIFY_TAPS);

    /// Callback table installed once by `rune-notify` on Android so `dev.rune.RuneActivity` and
    /// `dev.rune.RuneView` can forward permission results and tap intents without adding a
    /// dependency from `rune` to `rune-notify`.
    #[derive(Clone, Copy)]
    pub struct AndroidNotifyHooks {
        /// Forwards `Activity.onRequestPermissionsResult`. Returns `true` when `request_code`
        /// matches [`super::REQUEST_CODE_POST_NOTIFICATIONS`].
        pub on_request_permissions_result: fn(i32, &[&str], &[i32]) -> bool,
        /// Delivers or buffers a notification tap extracted from `Intent` extras. Returns `true`
        /// when the tap was accepted.
        pub on_tap: fn(PendingAndroidNotifyTap) -> bool,
    }

    struct NotifyHost {
        vm: *mut c_void,
        activity: jobject,
        launch_recreated: bool,
        on_request_permissions_result: Option<PermissionResultFn>,
    }

    // SAFETY: `vm` is a process-lifetime `JavaVM*` and `activity` is an owned JNI global reference
    // (or null) valid across all threads attached to that `JavaVM`.
    unsafe impl Send for NotifyHost {}

    fn lock_host() -> std::sync::MutexGuard<'static, NotifyHost> {
        static HOST: OnceLock<Mutex<NotifyHost>> = OnceLock::new();
        let mutex = HOST.get_or_init(|| {
            Mutex::new(NotifyHost {
                vm: ptr::null_mut(),
                activity: ptr::null_mut(),
                launch_recreated: false,
                on_request_permissions_result: None,
            })
        });
        mutex.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Clears any pending Java exception on `env` and reports whether one was pending.
    ///
    /// # Safety
    /// `env` must be a valid attached `JNIEnv*` on the calling thread.
    unsafe fn clear_exception(env: *mut JNIEnv) -> bool {
        // SAFETY: caller guarantees `env` is a valid attached `JNIEnv*`; `ExceptionCheck` and
        // `ExceptionClear` are safe to call regardless of pending exception state.
        unsafe {
            let Some(table) = (*env).as_ref() else {
                return false;
            };
            let Some(check) = table.ExceptionCheck else {
                return false;
            };
            if check(env) != JNI_FALSE {
                if let Some(clear) = table.ExceptionClear {
                    clear(env);
                }
                true
            } else {
                false
            }
        }
    }

    /// Deletes an owned JNI global reference (null is a no-op).
    ///
    /// # Safety
    /// `env` must be a valid attached `JNIEnv*` on the calling thread, and `obj` must be null or
    /// an owned JNI global reference created on `env`'s `JavaVM` that will not be used again.
    unsafe fn delete_global_ref(env: *mut JNIEnv, obj: jobject) {
        if env.is_null() || obj.is_null() {
            return;
        }
        // SAFETY: caller guarantees `env` is valid and `obj` is an owned global ref.
        unsafe {
            if let Some(table) = (*env).as_ref()
                && let Some(del) = table.DeleteGlobalRef
            {
                del(env, obj);
            }
        }
    }

    /// Records the process `JavaVM*` supplied to `JNI_OnLoad` (null is ignored).
    ///
    /// # Safety
    /// `vm` must be null or point to a valid, process-live `JavaVM` that never becomes dangling
    /// while any `rune-notify` call may attach to it.
    #[doc(hidden)]
    pub unsafe fn set_notify_vm(vm: *mut c_void) {
        if vm.is_null() {
            return;
        }
        lock_host().vm = vm;
    }

    /// Returns the recorded process `JavaVM*`, or null if `JNI_OnLoad` has not run yet.
    pub fn notify_vm() -> *mut c_void {
        lock_host().vm
    }

    /// Registers `activity` as the active `android.app.Activity` for `rune-notify`, replacing any
    /// previously stored global reference and recording whether it was recreated from
    /// `savedInstanceState`.
    ///
    /// # Safety
    /// `env` must be a valid attached `JNIEnv*` on the calling thread with no pending exception,
    /// and `activity` must be null or a valid JNI reference to an `android.app.Activity`.
    pub unsafe fn attach_notify_activity(
        env: *mut JNIEnv,
        activity: jobject,
        launch_recreated: bool,
    ) {
        if env.is_null() || activity.is_null() {
            return;
        }
        // SAFETY: caller guarantees `env` and `activity` are valid on this thread.
        let global = unsafe {
            let Some(table) = (*env).as_ref() else {
                return;
            };
            let Some(new_global) = table.NewGlobalRef else {
                return;
            };
            let g = new_global(env, activity);
            if clear_exception(env) || g.is_null() {
                delete_global_ref(env, g);
                return;
            }
            g
        };
        let old = {
            let mut guard = lock_host();
            guard.launch_recreated = launch_recreated;
            std::mem::replace(&mut guard.activity, global)
        };
        // SAFETY: `old` is null or the previously owned global ref from the same `JavaVM`.
        unsafe { delete_global_ref(env, old) };
    }

    /// Clears the active `android.app.Activity` reference only when `JNI IsSameObject` confirms it
    /// refers to the same Java instance as `activity`, preventing a stale `onDestroy` from
    /// clearing a newer replacement `Activity` after a configuration change.
    ///
    /// # Safety
    /// `env` must be a valid attached `JNIEnv*` on the calling thread, and `activity` must be null
    /// or a valid JNI reference on this thread.
    pub unsafe fn detach_notify_activity(env: *mut JNIEnv, activity: jobject) {
        if env.is_null() || activity.is_null() {
            return;
        }
        let old = {
            let mut guard = lock_host();
            if guard.activity.is_null() {
                return;
            }
            // SAFETY: `env` is valid on this thread, `guard.activity` is kept alive by `guard`,
            // and `IsSameObject` compares two live JNI references without invoking Java code.
            let is_same = unsafe {
                (*env)
                    .as_ref()
                    .and_then(|table| table.IsSameObject)
                    .is_some_and(|same| same(env, guard.activity, activity) != JNI_FALSE)
            };
            if !is_same {
                return;
            }
            guard.launch_recreated = false;
            std::mem::replace(&mut guard.activity, ptr::null_mut())
        };
        // SAFETY: `old` was the owned global ref just removed from `NotifyHost`.
        unsafe { delete_global_ref(env, old) };
    }

    /// Promotes the currently attached `android.app.Activity` global reference into a fresh,
    /// caller-owned JNI local reference on `env`, or returns null if none is attached.
    ///
    /// # Safety
    /// `env` must be a valid attached `JNIEnv*` on the calling thread with no pending exception.
    pub unsafe fn promote_notify_activity(env: *mut JNIEnv) -> jobject {
        if env.is_null() {
            return ptr::null_mut();
        }
        let guard = lock_host();
        if guard.activity.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `env` is valid with no pending exception and `guard.activity` stays alive while
        // `guard` is held; `NewLocalRef` returns null or a fresh local reference for the caller.
        unsafe {
            let Some(table) = (*env).as_ref() else {
                return ptr::null_mut();
            };
            let Some(new_local) = table.NewLocalRef else {
                return ptr::null_mut();
            };
            let local = new_local(env, guard.activity);
            if clear_exception(env) {
                if !local.is_null()
                    && let Some(del) = table.DeleteLocalRef
                {
                    del(env, local);
                }
                ptr::null_mut()
            } else {
                local
            }
        }
    }

    /// Reports whether the currently attached `Activity` was created with
    /// `savedInstanceState != null` (and has not yet received a fresh tap intent).
    pub fn notify_launch_recreated() -> bool {
        lock_host().launch_recreated
    }

    /// Installs `rune-notify`'s Android forwarding hooks once and drains any buffered taps in FIFO
    /// order outside the mutex while keeping concurrent/re-entrant taps strictly queued behind the
    /// active drain.
    pub fn register_notify_hooks(hooks: AndroidNotifyHooks) {
        {
            let mut guard = lock_host();
            if guard.on_request_permissions_result.is_none() {
                guard.on_request_permissions_result = Some(hooks.on_request_permissions_result);
            }
        }
        TAP_QUEUE.install_and_drain(hooks.on_tap);
    }

    /// Forwards `Activity.onRequestPermissionsResult` to `rune-notify` when registered, or returns
    /// `false` if `rune-notify` is absent.
    pub fn dispatch_notify_permissions_result(
        request_code: i32,
        permissions: &[&str],
        grant_results: &[i32],
    ) -> bool {
        let hook = lock_host().on_request_permissions_result;
        hook.is_some_and(|f| f(request_code, permissions, grant_results))
    }

    /// Forwards a notification tap to `rune-notify` when ready, or appends it to the FIFO buffer
    /// (up to [`MAX_PENDING_NOTIFY_TAPS`]) while buffering or draining during registration.
    pub fn dispatch_notify_tap(tap: PendingAndroidNotifyTap) -> bool {
        if !should_accept_notify_tap(&tap) {
            return false;
        }
        lock_host().launch_recreated = false;
        TAP_QUEUE.dispatch(tap)
    }
}

#[cfg(target_os = "android")]
pub use notify_bridge::{
    AndroidNotifyHooks, attach_notify_activity, detach_notify_activity,
    dispatch_notify_permissions_result, dispatch_notify_tap, notify_launch_recreated, notify_vm,
    promote_notify_activity, register_notify_hooks, set_notify_vm,
};

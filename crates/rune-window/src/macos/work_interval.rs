//! Native macOS `os_workgroup_interval_t` backend for [`crate::platform::macos::work_interval`].
//!
//! Resolves only public macOS 11+ symbols from `libSystem` and `AudioToolbox` without adding a
//! `libc` dependency or hard-linking `AudioToolbox`.

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{NonNull, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use crate::platform::macos::work_interval::{
    WORK_INTERVAL_ENV, duration_to_ticks, parse_enabled,
};

/// `OS_CLOCK_MACH_ABSOLUTE_TIME` from `<os/clock.h>`.
const OS_CLOCK_MACH_ABSOLUTE_TIME: u32 = 32;
/// `QOS_CLASS_UTILITY` from `<sys/qos.h>`.
const QOS_CLASS_UTILITY: u32 = 0x11;
/// `RTLD_LAZY` from `<dlfcn.h>`.
const RTLD_LAZY: c_int = 0x1;
/// `RTLD_LOCAL` from `<dlfcn.h>`.
const RTLD_LOCAL: c_int = 0x4;

const STATE_IDLE: u8 = 0;
const STATE_SPAWNING: u8 = 1;
const STATE_READY: u8 = 2;
const STATE_UNAVAILABLE: u8 = 3;

/// `RTLD_DEFAULT` (`(void *)-2`) sentinel from `<dlfcn.h>`.
#[inline]
fn rtld_default() -> *mut c_void {
    std::ptr::without_provenance_mut(usize::MAX - 1)
}

/// `os_workgroup_join_token_opaque_s` from `<os/workgroup_base.h>` (LP64: 4 + 36 = 40 bytes).
#[repr(C)]
struct JoinToken {
    sig: u32,
    opaque: [u8; 36],
}

#[cfg(target_pointer_width = "64")]
const _: () =
    assert!(std::mem::size_of::<JoinToken>() == 40 && std::mem::align_of::<JoinToken>() == 4);

impl JoinToken {
    const fn zeroed() -> Self {
        Self { sig: 0, opaque: [0; 36] }
    }
}

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> c_int;
    fn mach_absolute_time() -> u64;
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: c_int) -> c_int;
}

type CreateFn = unsafe extern "C" fn(*const c_char, u32, *mut c_void) -> *mut c_void;
type JoinFn = unsafe extern "C" fn(*mut c_void, *mut JoinToken) -> c_int;
type LeaveFn = unsafe extern "C" fn(*mut c_void, *mut JoinToken);
type StartFn = unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void) -> c_int;
type FinishFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type ReleaseFn = unsafe extern "C" fn(*mut c_void);

/// Retained `os_workgroup_interval_t` and its dynamically resolved public entry points.
struct SharedInterval {
    wg: NonNull<c_void>,
    join: JoinFn,
    leave: LeaveFn,
    start: StartFn,
    finish: FinishFn,
    release: ReleaseFn,
    timebase: (u32, u32),
}

// SAFETY: `os_workgroup_interval_t` is a thread-safe reference-counted OS object with no
// implicit creator-thread membership, and the resolved function pointers are immutable.
unsafe impl Send for SharedInterval {}
// SAFETY: Concurrent access only shares the immutable handle and function pointers; active
// interval start/finish is serialized via `INTERVAL_ACTIVE` and per-thread `ThreadState`.
unsafe impl Sync for SharedInterval {}

impl Drop for SharedInterval {
    fn drop(&mut self) {
        // SAFETY: `self.wg` holds the `+1` retain returned by `AudioWorkIntervalCreate`, and
        // `self` is dropped only after all callers have ceased referencing it.
        unsafe { (self.release)(self.wg.as_ptr()) };
    }
}

impl SharedInterval {
    /// Resolves the public macOS 11+ workgroup symbols and creates a retained work interval.
    fn create(name: &CStr) -> Option<Self> {
        let mut tb = MachTimebaseInfo { numer: 0, denom: 0 };
        // SAFETY: `tb` is a live, writable struct matching `mach_timebase_info_data_t`.
        if unsafe { mach_timebase_info(&mut tb) } != 0 || tb.numer == 0 || tb.denom == 0 {
            return None;
        }
        let default_scope = rtld_default();
        // SAFETY: `RTLD_DEFAULT` is valid for process-wide symbol lookup with NUL-terminated
        // symbol names; each non-null result is checked before transmuting to its documented
        // C ABI signature from `<os/workgroup_object.h>`, `<os/workgroup_interval.h>`, and
        // `<os/object.h>`.
        let (join, leave, start, finish, release) = unsafe {
            let join = dlsym(default_scope, c"os_workgroup_join".as_ptr());
            let leave = dlsym(default_scope, c"os_workgroup_leave".as_ptr());
            let start = dlsym(default_scope, c"os_workgroup_interval_start".as_ptr());
            let finish = dlsym(default_scope, c"os_workgroup_interval_finish".as_ptr());
            let release = dlsym(default_scope, c"os_release".as_ptr());
            if join.is_null()
                || leave.is_null()
                || start.is_null()
                || finish.is_null()
                || release.is_null()
            {
                return None;
            }
            (
                std::mem::transmute::<*mut c_void, JoinFn>(join),
                std::mem::transmute::<*mut c_void, LeaveFn>(leave),
                std::mem::transmute::<*mut c_void, StartFn>(start),
                std::mem::transmute::<*mut c_void, FinishFn>(finish),
                std::mem::transmute::<*mut c_void, ReleaseFn>(release),
            )
        };
        // Keep the system framework loaded for the process lifetime while `wg` exists.
        // SAFETY: Path and symbol name are static NUL-terminated strings; `AudioToolbox` is a
        // public macOS system framework and `AudioWorkIntervalCreate` matches
        // `<AudioToolbox/AudioWorkInterval.h>`.
        let create = unsafe {
            let handle = dlopen(
                c"/System/Library/Frameworks/AudioToolbox.framework/AudioToolbox".as_ptr(),
                RTLD_LAZY | RTLD_LOCAL,
            );
            if handle.is_null() {
                return None;
            }
            let sym = dlsym(handle, c"AudioWorkIntervalCreate".as_ptr());
            if sym.is_null() {
                return None;
            }
            std::mem::transmute::<*mut c_void, CreateFn>(sym)
        };
        // SAFETY: `name` is NUL-terminated, `OS_CLOCK_MACH_ABSOLUTE_TIME` is the documented
        // clock ID, and `attr` is nullable and documented to be NULL.
        let raw = unsafe { create(name.as_ptr(), OS_CLOCK_MACH_ABSOLUTE_TIME, null_mut()) };
        let wg = NonNull::new(raw)?;
        Some(Self {
            wg,
            join,
            leave,
            start,
            finish,
            release,
            timebase: (tb.numer, tb.denom),
        })
    }

    fn join_current_thread(&self) -> Option<JoinToken> {
        let mut token = JoinToken::zeroed();
        // SAFETY: `self.wg` is a live `os_workgroup_interval_t` and `token` is a live,
        // writable `os_workgroup_join_token_s` populated on success.
        let rc = unsafe { (self.join)(self.wg.as_ptr(), &mut token) };
        (rc == 0).then_some(token)
    }

    fn leave_current_thread(&self, token: &mut JoinToken) {
        // SAFETY: Caller passes the token populated by `join_current_thread` on this same
        // thread for `self.wg`, and has not already left it.
        unsafe { (self.leave)(self.wg.as_ptr(), token) };
    }

    fn start_interval(&self, budget: Duration) -> bool {
        // SAFETY: `mach_absolute_time` is an infallible, thread-safe monotonic clock read.
        let start = unsafe { mach_absolute_time() };
        let ticks = duration_to_ticks(budget, self.timebase.0, self.timebase.1);
        let deadline = start.saturating_add(ticks);
        if deadline <= start {
            return false;
        }
        // SAFETY: `self.wg` is live, the calling thread is a member, timestamps are in
        // `OS_CLOCK_MACH_ABSOLUTE_TIME` with `deadline > start`, and `data` is NULL.
        unsafe { (self.start)(self.wg.as_ptr(), start, deadline, null_mut()) == 0 }
    }

    fn finish_interval(&self) -> bool {
        // SAFETY: `self.wg` is live, the calling thread is a member with a matching active
        // `start_interval`, and `data` is NULL.
        unsafe { (self.finish)(self.wg.as_ptr(), null_mut()) == 0 }
    }
}

enum Membership {
    Unjoined,
    Joined { shared: &'static SharedInterval, token: JoinToken },
    Failed,
}

struct ThreadState {
    membership: Membership,
    active: bool,
}

impl ThreadState {
    const fn new() -> Self {
        Self { membership: Membership::Unjoined, active: false }
    }
}

impl Drop for ThreadState {
    fn drop(&mut self) {
        if let Membership::Joined { shared, token } = &mut self.membership {
            if self.active {
                self.active = false;
                let _ok = shared.finish_interval();
                INTERVAL_ACTIVE.store(false, Ordering::Release);
            }
            // `<os/workgroup_object.h>` requires threads to leave joined workgroups before
            // exiting.
            shared.leave_current_thread(token);
        }
    }
}

static STATE: AtomicU8 = AtomicU8::new(STATE_IDLE);
static SHARED: OnceLock<SharedInterval> = OnceLock::new();
static INTERVAL_ACTIVE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static THREAD: RefCell<ThreadState> = const { RefCell::new(ThreadState::new()) };
}

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_enabled(rune_core::env::var(WORK_INTERVAL_ENV).as_deref()))
}

/// Starts creating the shared frame work interval on a background thread once per process.
pub(crate) fn warm() {
    if STATE.load(Ordering::Acquire) != STATE_IDLE {
        return;
    }
    if !enabled() {
        STATE.store(STATE_UNAVAILABLE, Ordering::Release);
        return;
    }
    if STATE
        .compare_exchange(STATE_IDLE, STATE_SPAWNING, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("rune-work-interval".into())
        .spawn(|| {
            // SAFETY: Sets the calling background thread's QoS to utility so CoreAudio HAL
            // discovery stays off the first frame's interactive cores.
            unsafe {
                let _rc = pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0);
            }
            if let Some(shared) = SharedInterval::create(c"rune.frame")
                && SHARED.set(shared).is_ok()
            {
                STATE.store(STATE_READY, Ordering::Release);
            } else {
                STATE.store(STATE_UNAVAILABLE, Ordering::Release);
            }
        });
    if spawned.is_err() {
        STATE.store(STATE_UNAVAILABLE, Ordering::Release);
    }
}

/// Begins a macOS frame work interval with the given CPU `budget`, returning `true` when this call
/// started the interval and `false` when still warming off-thread, disabled, unavailable, or
/// already active.
pub(crate) fn begin(budget: Duration) -> bool {
    match STATE.load(Ordering::Acquire) {
        STATE_READY => {}
        STATE_IDLE => {
            warm();
            return false;
        }
        _ => return false,
    }
    // Avoid borrowing TLS or joining the workgroup when an interval is already running.
    if INTERVAL_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let Some(shared) = SHARED.get() else {
        return false;
    };
    THREAD
        .try_with(|cell| {
            let mut state = cell.borrow_mut();
            if state.active {
                return false;
            }
            if matches!(state.membership, Membership::Unjoined) {
                state.membership = match shared.join_current_thread() {
                    Some(token) => Membership::Joined { shared, token },
                    None => Membership::Failed,
                };
            }
            let Membership::Joined { shared, .. } = &state.membership else {
                return false;
            };
            if INTERVAL_ACTIVE
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return false;
            }
            if shared.start_interval(budget) {
                state.active = true;
                true
            } else {
                INTERVAL_ACTIVE.store(false, Ordering::Release);
                false
            }
        })
        .unwrap_or(false)
}

/// Finishes the active macOS frame work interval on the calling thread, if this thread started it.
pub(crate) fn finish() {
    if STATE.load(Ordering::Acquire) != STATE_READY {
        return;
    }
    // If TLS is already tearing down, `ThreadState::drop` finishes the interval and clears
    // `INTERVAL_ACTIVE` before leaving the workgroup.
    let _res = THREAD.try_with(|cell| {
        let mut state = cell.borrow_mut();
        if state.active {
            state.active = false;
            if let Membership::Joined { shared, .. } = &state.membership {
                let _ok = shared.finish_interval();
            }
            INTERVAL_ACTIVE.store(false, Ordering::Release);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::macos::work_interval as api;

    #[test]
    fn macos_shared_interval_round_trip() {
        let Some(interval) = SharedInterval::create(c"rune.frame.test") else {
            panic!("expected AudioWorkIntervalCreate and os_workgroup_* on macOS 11+");
        };
        let mut token = interval
            .join_current_thread()
            .expect("current thread should join freshly created workgroup interval");
        assert!(interval.start_interval(Duration::from_millis(8)));
        // A duplicate start without an intervening finish is rejected cleanly.
        assert!(!interval.start_interval(Duration::from_millis(8)));
        assert!(interval.finish_interval());
        // A subsequent interval succeeds after finishing.
        assert!(interval.start_interval(Duration::from_millis(4)));
        assert!(interval.finish_interval());
        interval.leave_current_thread(&mut token);
        drop(interval);
    }

    #[test]
    fn macos_work_interval_public_api_lifecycle_and_threads() {
        // Safe before warming on a thread that has never joined.
        api::finish();
        api::warm();
        // Repeated warm calls are non-blocking no-ops.
        api::warm();

        let deadline = rune_core::time::now() + Duration::from_secs(5);
        while matches!(STATE.load(Ordering::Acquire), STATE_IDLE | STATE_SPAWNING) {
            assert!(
                rune_core::time::now() < deadline,
                "timed out waiting for background work interval initialization",
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        if !enabled() {
            assert_eq!(STATE.load(Ordering::Acquire), STATE_UNAVAILABLE);
            assert!(!api::begin(Duration::from_millis(8)));
            api::finish();
            return;
        }
        assert_eq!(STATE.load(Ordering::Acquire), STATE_READY);

        // Finishing while inactive does nothing and does not join.
        api::finish();
        assert!(api::begin(Duration::from_millis(8)));
        // Idempotent while an interval is already active on this thread.
        assert!(!api::begin(Duration::from_millis(4)));

        // Another thread that has never joined cannot start over or finish this thread's interval.
        std::thread::spawn(|| {
            assert!(!api::begin(Duration::from_millis(8)));
            api::finish();
        })
        .join()
        .expect("observer thread should not panic");

        assert!(!api::begin(Duration::from_millis(8)));
        api::finish();
        // Double finish is a no-op.
        api::finish();

        // Exiting a thread with an active interval finishes it and leaves the workgroup cleanly.
        std::thread::spawn(|| {
            assert!(api::begin(Duration::from_millis(8)));
        })
        .join()
        .expect("worker thread should not panic");

        assert!(api::begin(Duration::from_millis(4)));
        api::finish();
    }
}

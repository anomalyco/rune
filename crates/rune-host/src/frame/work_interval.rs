//! macOS frame work-interval scheduling (`os_workgroup_interval_t`).
//!
//! Short frames on an idle Apple Silicon Mac can finish before the scheduler promotes the main
//! thread to a performance core or raises its clock, so each subsequent frame starts slow again.
//! Bracketing only admitted, visible frame draws with `os_workgroup_interval_start` and
//! `os_workgroup_interval_finish` gives the scheduler the frame's start time and CPU deadline
//! without stretching the interval across idle waits or non-frame event-loop housekeeping.
//!
//! Uses only public Apple APIs (macOS 11+): `AudioWorkIntervalCreate` from `AudioToolbox` (loaded
//! lazily via `dlopen`/`dlsym` on a background thread after the first visible frame so its ~40–50
//! ms initial CoreAudio discovery never stalls launch and `AudioToolbox` is not hard-linked) and
//! `os_workgroup_*` / `os_release` from `libSystem`. Set `RUNE_WORK_INTERVAL=0` (or
//! `false`/`off`/`no`) to disable.

use std::time::Duration;

use crate::time::Instant;

/// Environment variable disabling macOS frame work intervals when set to `0`, `false`, `off`, or
/// `no` (ASCII case-insensitive).
#[doc(hidden)]
pub const WORK_INTERVAL_ENV: &str = "RUNE_WORK_INTERVAL";

/// Fallback refresh period (60 Hz) when no display-link or monitor period is known yet.
#[doc(hidden)]
pub const DEFAULT_REFRESH_PERIOD: Duration = Duration::from_nanos(16_666_667);

/// Lower bound on a frame's CPU work-interval budget so late-phase frames still pass a strictly
/// positive `deadline > start` to `os_workgroup_interval_start`.
#[doc(hidden)]
pub const MIN_BUDGET: Duration = Duration::from_millis(1);

/// Upper bound on a frame's CPU work-interval budget (half of a 60 Hz frame), leaving the rest of
/// the refresh period for GPU execution and WindowServer compositing.
#[doc(hidden)]
pub const MAX_BUDGET: Duration = Duration::from_nanos(8_333_333);

/// Parses `RUNE_WORK_INTERVAL`; enabled by default unless explicitly set to a disabling token.
#[inline]
#[doc(hidden)]
pub fn parse_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| {
        let t = v.trim();
        t == "0"
            || t.eq_ignore_ascii_case("false")
            || t.eq_ignore_ascii_case("off")
            || t.eq_ignore_ascii_case("no")
    })
}

/// Converts a cached display refresh rate in Hz into a frame period, ignoring non-finite or
/// out-of-range values.
#[inline]
#[doc(hidden)]
pub fn period_from_hz(hz: Option<f64>) -> Option<Duration> {
    let hz = hz.filter(|&v| v.is_finite() && (1.0..=1000.0).contains(&v))?;
    Some(Duration::from_secs_f64(1.0 / hz))
}

/// Computes the CPU work-interval budget for a visible frame from the display's refresh period and
/// optional display-link target timestamp.
///
/// Uses half the refresh period (capped at [`MAX_BUDGET`]) so the CPU finishes with headroom for
/// GPU work and compositing, and tightens to the remaining time before `target` on late-phase
/// callbacks (floored at [`MIN_BUDGET`]).
#[inline]
#[doc(hidden)]
pub fn frame_budget(
    refresh_period: Option<Duration>,
    target: Option<Instant>,
    now: Instant,
) -> Duration {
    let period = refresh_period
        .filter(|p| !p.is_zero())
        .unwrap_or(DEFAULT_REFRESH_PERIOD);
    let half = period / 2;
    let budget = match target {
        Some(t) => half.min(t.saturating_duration_since(now)),
        None => half,
    };
    budget.clamp(MIN_BUDGET, MAX_BUDGET)
}

/// Converts a [`Duration`] into `mach_absolute_time` ticks using `mach_timebase_info`'s
/// `(numer, denom)` ratio (`nanos = ticks * numer / denom`). Always returns at least `1` tick.
#[inline]
#[doc(hidden)]
pub fn duration_to_ticks(duration: Duration, numer: u32, denom: u32) -> u64 {
    if numer == 0 || denom == 0 {
        return 1;
    }
    let ticks = duration.as_nanos().saturating_mul(u128::from(denom)) / u128::from(numer);
    u64::try_from(ticks).unwrap_or(u64::MAX).max(1)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod native {
    use std::cell::RefCell;
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::marker::PhantomData;
    use std::ptr::{NonNull, null_mut};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use std::time::Duration;

    use super::{WORK_INTERVAL_ENV, duration_to_ticks, parse_enabled};

    /// `OS_CLOCK_MACH_ABSOLUTE_TIME` from `<os/clock.h>`.
    const OS_CLOCK_MACH_ABSOLUTE_TIME: u32 = 32;

    const STATE_IDLE: u8 = 0;
    const STATE_SPAWNING: u8 = 1;
    const STATE_READY: u8 = 2;
    const STATE_UNAVAILABLE: u8 = 3;

    /// `os_workgroup_join_token_opaque_s` from `<os/workgroup_base.h>` (LP64: 4 + 36 = 40 bytes).
    #[repr(C)]
    pub(super) struct JoinToken {
        sig: u32,
        opaque: [u8; 36],
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(
        std::mem::size_of::<JoinToken>() == 40 && std::mem::align_of::<JoinToken>() == 4
    );

    impl JoinToken {
        pub(super) const fn zeroed() -> Self {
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
    }

    type CreateFn = unsafe extern "C" fn(*const c_char, u32, *mut c_void) -> *mut c_void;
    type JoinFn = unsafe extern "C" fn(*mut c_void, *mut JoinToken) -> c_int;
    type LeaveFn = unsafe extern "C" fn(*mut c_void, *mut JoinToken);
    type StartFn = unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void) -> c_int;
    type FinishFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
    type ReleaseFn = unsafe extern "C" fn(*mut c_void);

    /// Retained `os_workgroup_interval_t` and its dynamically resolved public entry points.
    pub(super) struct SharedInterval {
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
        pub(super) fn create(name: &CStr) -> Option<Self> {
            let mut tb = MachTimebaseInfo { numer: 0, denom: 0 };
            // SAFETY: `tb` is a live, writable struct matching `mach_timebase_info_data_t`.
            if unsafe { mach_timebase_info(&mut tb) } != 0 || tb.numer == 0 || tb.denom == 0 {
                return None;
            }
            // SAFETY: `RTLD_DEFAULT` is valid for process-wide symbol lookup with NUL-terminated
            // symbol names; each non-null result is checked before transmuting to its documented
            // C ABI signature from `<os/workgroup_object.h>`, `<os/workgroup_interval.h>`, and
            // `<os/object.h>`.
            let (join, leave, start, finish, release) = unsafe {
                let join = libc::dlsym(libc::RTLD_DEFAULT, c"os_workgroup_join".as_ptr());
                let leave = libc::dlsym(libc::RTLD_DEFAULT, c"os_workgroup_leave".as_ptr());
                let start =
                    libc::dlsym(libc::RTLD_DEFAULT, c"os_workgroup_interval_start".as_ptr());
                let finish =
                    libc::dlsym(libc::RTLD_DEFAULT, c"os_workgroup_interval_finish".as_ptr());
                let release = libc::dlsym(libc::RTLD_DEFAULT, c"os_release".as_ptr());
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
                let handle = libc::dlopen(
                    c"/System/Library/Frameworks/AudioToolbox.framework/AudioToolbox".as_ptr(),
                    libc::RTLD_LAZY | libc::RTLD_LOCAL,
                );
                if handle.is_null() {
                    return None;
                }
                let sym = libc::dlsym(handle, c"AudioWorkIntervalCreate".as_ptr());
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

        pub(super) fn join_current_thread(&self) -> Option<JoinToken> {
            let mut token = JoinToken::zeroed();
            // SAFETY: `self.wg` is a live `os_workgroup_interval_t` and `token` is a live,
            // writable `os_workgroup_join_token_s` populated on success.
            let rc = unsafe { (self.join)(self.wg.as_ptr(), &mut token) };
            (rc == 0).then_some(token)
        }

        pub(super) fn leave_current_thread(&self, token: &mut JoinToken) {
            // SAFETY: Caller passes the token populated by `join_current_thread` on this same
            // thread for `self.wg`, and has not already left it.
            unsafe { (self.leave)(self.wg.as_ptr(), token) };
        }

        pub(super) fn start_interval(&self, budget: Duration) -> bool {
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

        pub(super) fn finish_interval(&self) -> bool {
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
    fn warm() {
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
                    libc::pthread_set_qos_class_self_np(
                        libc::qos_class_t::QOS_CLASS_UTILITY,
                        0,
                    );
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

    /// RAII guard that finishes the active macOS frame work interval on drop.
    #[doc(hidden)]
    pub struct WorkIntervalGuard {
        _not_send: PhantomData<*const ()>,
    }

    impl Drop for WorkIntervalGuard {
        fn drop(&mut self) {
            // If TLS is already tearing down, `ThreadState::drop` finishes the interval and
            // clears `INTERVAL_ACTIVE` before leaving the workgroup.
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
    }

    /// Begins a macOS frame work interval with the given CPU `budget`, or returns `None` when the
    /// interval is still initializing off-thread, disabled, unavailable, or already active (for
    /// example during a re-entrant nested frame draw).
    #[doc(hidden)]
    pub fn begin(budget: Duration) -> Option<WorkIntervalGuard> {
        match STATE.load(Ordering::Acquire) {
            STATE_READY => {}
            STATE_IDLE => {
                warm();
                return None;
            }
            _ => return None,
        }
        let shared = SHARED.get()?;
        THREAD
            .try_with(|cell| {
                let mut state = cell.borrow_mut();
                if state.active {
                    return None;
                }
                if matches!(state.membership, Membership::Unjoined) {
                    state.membership = match shared.join_current_thread() {
                        Some(token) => Membership::Joined { shared, token },
                        None => Membership::Failed,
                    };
                }
                let Membership::Joined { shared, .. } = &state.membership else {
                    return None;
                };
                if INTERVAL_ACTIVE
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return None;
                }
                if shared.start_interval(budget) {
                    state.active = true;
                    Some(WorkIntervalGuard { _not_send: PhantomData })
                } else {
                    INTERVAL_ACTIVE.store(false, Ordering::Release);
                    None
                }
            })
            .ok()
            .flatten()
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use native::{WorkIntervalGuard, begin};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_enabled_defaults_on_and_recognizes_disable_tokens() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some("true")));
        assert!(parse_enabled(Some("on")));
        assert!(parse_enabled(Some("yes")));
        for off in ["0", " 0 ", "false", "FALSE", "off", "Off", "no", "NO"] {
            assert!(!parse_enabled(Some(off)), "{off:?} should disable work intervals");
        }
    }

    #[test]
    fn period_from_hz_validates_range() {
        assert_eq!(period_from_hz(None), None);
        assert_eq!(period_from_hz(Some(0.0)), None);
        assert_eq!(period_from_hz(Some(-60.0)), None);
        assert_eq!(period_from_hz(Some(f64::NAN)), None);
        assert_eq!(period_from_hz(Some(f64::INFINITY)), None);
        assert_eq!(period_from_hz(Some(2000.0)), None);
        let p60 = period_from_hz(Some(60.0)).unwrap();
        assert!((p60.as_secs_f64() - 1.0 / 60.0).abs() < 1e-6);
        let p120 = period_from_hz(Some(120.0)).unwrap();
        assert!((p120.as_secs_f64() - 1.0 / 120.0).abs() < 1e-6);
    }

    #[test]
    fn frame_budget_uses_half_period_and_clamps_to_target_and_bounds() {
        let now = crate::time::now();
        // Unknown or zero period falls back to half of 60 Hz (MAX_BUDGET).
        assert_eq!(frame_budget(None, None, now), MAX_BUDGET);
        assert_eq!(frame_budget(Some(Duration::ZERO), None, now), MAX_BUDGET);
        // 60 Hz -> ~8.33 ms; 120 Hz -> ~4.17 ms; 30 Hz -> capped at MAX_BUDGET.
        assert_eq!(frame_budget(Some(Duration::from_nanos(16_666_667)), None, now), MAX_BUDGET);
        assert_eq!(
            frame_budget(Some(Duration::from_nanos(8_333_334)), None, now),
            Duration::from_nanos(4_166_667),
        );
        assert_eq!(frame_budget(Some(Duration::from_millis(33)), None, now), MAX_BUDGET);
        // Distant target keeps half-period; near target tightens; past target floors at MIN_BUDGET.
        assert_eq!(
            frame_budget(Some(DEFAULT_REFRESH_PERIOD), Some(now + Duration::from_millis(15)), now),
            MAX_BUDGET,
        );
        assert_eq!(
            frame_budget(Some(DEFAULT_REFRESH_PERIOD), Some(now + Duration::from_millis(3)), now),
            Duration::from_millis(3),
        );
        assert_eq!(
            frame_budget(Some(DEFAULT_REFRESH_PERIOD), Some(now), now),
            MIN_BUDGET,
        );
        let earlier = now.checked_sub(Duration::from_millis(5)).unwrap_or(now);
        assert_eq!(
            frame_budget(Some(DEFAULT_REFRESH_PERIOD), Some(earlier), now),
            MIN_BUDGET,
        );
    }

    #[test]
    fn duration_to_ticks_matches_apple_silicon_and_intel_timebases() {
        // Apple Silicon: 125/3 ns per tick (24 MHz -> 24 ticks per microsecond).
        assert_eq!(duration_to_ticks(Duration::from_millis(8), 125, 3), 192_000);
        // Intel: 1/1 ns per tick.
        assert_eq!(duration_to_ticks(Duration::from_millis(8), 1, 1), 8_000_000);
        // Zero duration or invalid timebase stays strictly positive.
        assert_eq!(duration_to_ticks(Duration::ZERO, 125, 3), 1);
        assert_eq!(duration_to_ticks(Duration::from_millis(8), 0, 3), 1);
        assert_eq!(duration_to_ticks(Duration::from_millis(8), 125, 0), 1);
        // Huge duration saturates instead of overflowing.
        assert_eq!(duration_to_ticks(Duration::MAX, 1, 1), u64::MAX);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_shared_interval_round_trip() {
        let Some(interval) = native::SharedInterval::create(c"rune.frame.test") else {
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
}

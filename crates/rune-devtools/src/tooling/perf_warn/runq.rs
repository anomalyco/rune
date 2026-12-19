//! Scheduler load, run-queue and major page-fault accounting for stall warnings. A callback that
//! was descheduled on a busy machine isn't blocked, so `Stall` queries [`overloaded`] only on the
//! cold path when a callback exceeds `STALL_MS`, never on fast updates or during frames.
//! On Linux, FreeBSD and OpenBSD debug builds, `Stall` also compares per-thread major page faults
//! (`getrusage(RUSAGE_THREAD).ru_majflt`) across the callback so cold code pages or swap-in under
//! memory pressure (uninterruptible `D`-state sleep, outside run-queue wait) are not misattributed
//! to app I/O. Interaction timing (`tooling::interaction`) also asks [`overloaded`] in any build.

#[cfg(debug_assertions)]
use super::{STALL_CPU_RATIO, STALL_MS};

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
rune_core::tls::thread_local! {
    static PROBE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
#[doc(hidden)] pub fn take_probe_calls() -> usize {
    PROBE_CALLS.replace(0)
}

/// Whether the machine has no core to spare: the 1-minute load average is at or above the core
/// count. Read at most every few seconds. Always false where there's no load average.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn overloaded() -> bool {
    #[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
    PROBE_CALLS.with(|c| c.set(c.get() + 1));
    #[cfg(all(unix, not(target_os = "android")))]
    {
        use std::{sync::Mutex, time::{Duration, Instant}};
        static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
        let mut cache = CACHE.lock().unwrap();
        if let Some((at, busy)) = *cache && at.elapsed() < Duration::from_secs(5) { return busy }
        let mut load = [0f64; 1];
        // SAFETY: `load` is a live, writable array of the one sample asked for.
        let got = unsafe { libc::getloadavg(load.as_mut_ptr(), 1) };
        let cores = std::thread::available_parallelism().map_or(1, usize::from) as f64;
        let busy = got == 1 && load[0] >= cores;
        *cache = Some((crate::time::now(), busy));
        busy
    }
    #[cfg(not(all(unix, not(target_os = "android"))))]
    { false }
}

/// Cumulative major (disk/swap-backed) page faults incurred by the calling thread, or `None`
/// where the OS exposes no per-thread `RUSAGE_THREAD` counter. Unlike `/proc` reads, `getrusage`
/// performs no file I/O and allocates nothing.
#[cfg(debug_assertions)]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn major_page_faults() -> Option<u64> {
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    {
        major_page_faults_with(|ptr| {
            // SAFETY: `ptr` points to a valid writable `libc::rusage` buffer.
            unsafe { libc::getrusage(libc::RUSAGE_THREAD, ptr) }
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd")))]
    {
        None
    }
}

#[cfg(all(debug_assertions, any(target_os = "linux", target_os = "freebsd", target_os = "openbsd")))]
#[allow(unsafe_code)]
fn major_page_faults_with(
    call: impl FnOnce(*mut libc::rusage) -> libc::c_int,
) -> Option<u64> {
    let mut raw = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    if call(raw.as_mut_ptr()) != 0 {
        return None;
    }
    // SAFETY: `raw` was zero-initialized before `call` and `call` returned 0 (success).
    let ru = unsafe { raw.assume_init() };
    u64::try_from(ru.ru_majflt).ok()
}

/// Major page faults taken between two [`major_page_faults`] readings. Returns `0` when either
/// sample is unavailable (so genuine blocking still warns on platforms without `RUSAGE_THREAD`)
/// or if the counter went backwards.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn major_page_faults_delta(before: Option<u64>, after: Option<u64>) -> u64 {
    before.zip(after).map_or(0, |(start, end)| end.saturating_sub(start))
}

/// The wall ms a callback was blocked, or `None` when it wasn't. `wait` is the run-queue time
/// it spent when known; without it, a `loaded` machine gets the benefit of the doubt. Any
/// per-thread major page faults (`major_faults > 0`) sleep the thread in uninterruptible `D`
/// state outside run-queue wait without reporting fault duration, so the stall is not attributed
/// to app I/O.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn blocked_ms(
    wall: f64,
    cpu: f64,
    wait: Option<f64>,
    loaded: bool,
    major_faults: u64,
) -> Option<f64> {
    if major_faults > 0 { return None }
    if wait.is_none() && loaded { return None }
    if !wall.is_finite() || !cpu.is_finite() || wall <= STALL_MS { return None }
    let wait = match wait {
        Some(w) if w.is_finite() => w.clamp(0.0, wall),
        Some(_) => return None,
        None => 0.0,
    };
    let blocked = wall - wait;
    (blocked > STALL_MS && blocked > STALL_CPU_RATIO * cpu).then_some(blocked)
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;

    #[test]
    fn a_wait_for_a_core_is_not_blocking() {
        assert_eq!(blocked_ms(36.0, 0.5, Some(35.0), false, 0), None);
        assert_eq!(blocked_ms(36.0, 0.5, Some(10.0), false, 0), Some(26.0));
    }

    #[test]
    fn real_blocking_still_warns() {
        assert_eq!(blocked_ms(30.0, 0.0, Some(0.0), false, 0), Some(30.0));
        assert_eq!(blocked_ms(30.0, 0.0, None, false, 0), Some(30.0));
    }

    #[test]
    fn computing_is_not_blocking() {
        assert_eq!(blocked_ms(50.0, 40.0, Some(0.0), false, 0), None);
    }

    #[test]
    fn without_a_wait_a_loaded_machine_is_forgiven() {
        assert_eq!(blocked_ms(36.0, 0.5, None, true, 0), None);
        assert_eq!(blocked_ms(36.0, 0.5, Some(0.0), true, 0), Some(36.0));
    }

    #[test]
    fn the_wait_never_exceeds_the_wall() {
        assert_eq!(blocked_ms(20.0, 0.0, Some(99.0), false, 0), None);
    }

    #[test]
    fn major_page_faults_suppress_blocking_attribution() {
        // Repro shape from #4133: 9-20 ms wall, 0-4 ms CPU, unloaded host, cold debug-binary
        // pages faulted in from disk or swap.
        assert_eq!(blocked_ms(15.0, 1.0, None, false, 1), None);
        assert_eq!(blocked_ms(20.0, 4.0, Some(0.0), false, 1), None);
        assert_eq!(blocked_ms(50.0, 0.0, Some(0.0), true, 12), None);
        assert_eq!(blocked_ms(100.0, 0.0, None, false, u64::MAX), None);

        // Identical timings with zero major faults still report blocking.
        assert_eq!(blocked_ms(15.0, 1.0, None, false, 0), Some(15.0));
        assert_eq!(blocked_ms(15.0, 1.0, Some(0.0), false, 0), Some(15.0));

        // Strict boundary checks stay intact.
        assert_eq!(blocked_ms(STALL_MS, 0.0, Some(0.0), false, 0), None);
        assert_eq!(blocked_ms(STALL_MS * STALL_CPU_RATIO, STALL_MS, Some(0.0), false, 0), None);
        assert_eq!(blocked_ms(f64::NAN, 0.0, Some(0.0), false, 0), None);
    }

    #[test]
    fn major_page_faults_delta_handles_growth_missing_and_non_monotonic() {
        assert_eq!(major_page_faults_delta(Some(10), Some(10)), 0);
        assert_eq!(major_page_faults_delta(Some(10), Some(11)), 1);
        assert_eq!(major_page_faults_delta(Some(10), Some(27)), 17);
        assert_eq!(major_page_faults_delta(Some(10), Some(9)), 0);
        assert_eq!(major_page_faults_delta(None, Some(10)), 0);
        assert_eq!(major_page_faults_delta(Some(10), None), 0);
        assert_eq!(major_page_faults_delta(None, None), 0);
        assert_eq!(major_page_faults_delta(Some(0), Some(u64::MAX)), u64::MAX);
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    #[test]
    #[allow(unsafe_code)]
    fn major_page_faults_with_handles_success_failure_and_negative() {
        let ok = major_page_faults_with(|ptr| {
            // SAFETY: `major_page_faults_with` passes a valid, zeroed `libc::rusage` pointer.
            unsafe { (*ptr).ru_majflt = 42 };
            0
        });
        assert_eq!(ok, Some(42));

        let failed = major_page_faults_with(|ptr| {
            // SAFETY: `major_page_faults_with` passes a valid, zeroed `libc::rusage` pointer.
            unsafe { (*ptr).ru_majflt = 99 };
            -1
        });
        assert_eq!(failed, None);

        let negative = major_page_faults_with(|ptr| {
            // SAFETY: `major_page_faults_with` passes a valid, zeroed `libc::rusage` pointer.
            unsafe { (*ptr).ru_majflt = -1 };
            0
        });
        assert_eq!(negative, None);
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    #[test]
    fn major_page_faults_succeeds_and_is_non_decreasing_on_thread() {
        let first = major_page_faults().expect("RUSAGE_THREAD major page faults available");
        let second = major_page_faults().expect("RUSAGE_THREAD major page faults available");
        assert!(second >= first, "expected monotonic ru_majflt: {first} -> {second}");
    }

    #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd")))]
    #[test]
    fn major_page_faults_is_none_without_rusage_thread() {
        assert_eq!(major_page_faults(), None);
    }

    #[cfg(not(all(unix, not(target_os = "android"))))]
    #[test]
    fn overloaded_is_false_without_load_average() {
        assert!(!overloaded());
    }
}

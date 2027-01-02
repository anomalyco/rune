//! Host wrapper around `rune_present::timing::worker::PresentWorker` adding macOS QoS, Android
//! display-priority/TID registration, and Windows above-normal thread priority while keeping
//! `rune-present` `#![forbid(unsafe_code)]`.

#[cfg_attr(
    not(any(target_os = "macos", target_os = "android", target_os = "windows")),
    allow(dead_code)
)]
#[doc(hidden)] pub struct PresentWorker {
    inner: rune_present::timing::worker::PresentWorker,
    #[cfg(target_os = "android")]
    tid: std::sync::Arc<std::sync::atomic::AtomicI32>,
    #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
    in_flight: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "android", target_os = "windows")),
    allow(dead_code)
)]
impl PresentWorker {
    /// `None` when the thread can't be made; the caller presents on its own thread.
    #[doc(hidden)] pub fn spawn() -> Option<PresentWorker> {
        #[cfg(target_os = "android")]
        let tid = std::sync::Arc::new(std::sync::atomic::AtomicI32::new(0));
        #[cfg(target_os = "android")]
        let worker_tid = std::sync::Arc::clone(&tid);
        let inner = rune_present::timing::worker::PresentWorker::spawn_with_init(move || {
            #[cfg(any(target_os = "macos", target_os = "android", target_os = "windows"))]
            interactive();
            #[cfg(target_os = "android")]
            worker_tid.store(current_android_tid(), std::sync::atomic::Ordering::Release);
        })?;
        Some(PresentWorker {
            inner,
            #[cfg(target_os = "android")]
            tid,
            #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
            in_flight: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    /// Returns the Android Linux thread ID (`gettid`) of the worker once started, for ADPF
    /// `APerformanceHintSession` registration.
    #[cfg(target_os = "android")]
    #[inline]
    #[doc(hidden)] pub fn android_tid(&self) -> Option<i32> {
        let id = self.tid.load(std::sync::atomic::Ordering::Acquire);
        (id > 0).then_some(id)
    }

    /// Runs `job` on the thread once the job before it has finished.
    #[inline]
    #[doc(hidden)] pub fn run(&mut self, job: impl FnOnce() + Send + 'static) {
        #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
        {
            struct ClearInFlight(std::sync::Arc<std::sync::atomic::AtomicBool>);
            impl Drop for ClearInFlight {
                fn drop(&mut self) {
                    self.0.store(false, std::sync::atomic::Ordering::Release);
                }
            }
            self.inner.wait();
            self.in_flight.store(true, std::sync::atomic::Ordering::Release);
            let guard = ClearInFlight(std::sync::Arc::clone(&self.in_flight));
            self.inner.run(move || {
                let _guard = guard;
                job();
            });
        }
        #[cfg(not(any(target_os = "windows", test, feature = "test-hooks")))]
        self.inner.run(job);
    }

    /// Returns `true` while the worker thread has not yet finished executing the current job.
    /// Unlike [`Self::is_busy`], clears as soon as the job finishes (even before [`Self::wait`]).
    #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn is_in_flight(&self) -> bool {
        self.in_flight.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Returns `true` while an off-thread job is in flight and has not yet been awaited.
    #[inline]
    #[doc(hidden)]
    pub fn is_busy(&self) -> bool {
        self.inner.is_busy()
    }

    /// Returns `true` when the worker has fallen back to running jobs inline on the caller's thread.
    #[inline]
    #[doc(hidden)]
    pub fn is_inline(&self) -> bool {
        self.inner.is_inline()
    }

    /// Blocks until the job in flight, if any, has finished.
    #[inline]
    #[doc(hidden)] pub fn wait(&mut self) {
        self.inner.wait();
    }

    /// Blocks for at most `timeout` until the job in flight, if any, has finished, returning
    /// `false` while leaving the worker busy if the timeout expires first.
    #[inline]
    #[doc(hidden)] pub fn wait_timeout(&mut self, timeout: std::time::Duration) -> bool {
        self.inner.wait_timeout(timeout)
    }
}

/// Environment variable (`RUNE_SYNC_PRESENT=1|true|on|yes`) forcing synchronous UI-thread
/// submit/present on Windows (DX12 `Present1`) and Android (Vulkan) instead of dispatching to
/// the per-window or per-surface [`PresentWorker`].
#[cfg(any(target_os = "windows", target_os = "android", test, feature = "test-hooks"))]
#[cfg_attr(not(any(target_os = "windows", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const SYNC_PRESENT_ENV: &str = "RUNE_SYNC_PRESENT";

#[cfg(any(target_os = "windows", target_os = "android", test, feature = "test-hooks"))]
#[cfg_attr(not(any(target_os = "windows", target_os = "android", test)), allow(dead_code))]
fn parse_sync_present(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        let t = v.trim();
        t == "1"
            || t.eq_ignore_ascii_case("true")
            || t.eq_ignore_ascii_case("on")
            || t.eq_ignore_ascii_case("yes")
    })
}

/// Returns `true` when `RUNE_SYNC_PRESENT` forces synchronous UI-thread presentation on Windows
/// or Android (cached once per process, matching [`win32_sync_present_forced`]).
#[cfg(any(target_os = "windows", target_os = "android", test))]
#[cfg_attr(not(any(target_os = "windows", target_os = "android")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn sync_present_forced() -> bool {
    static FORCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| parse_sync_present(rune_core::env::var(SYNC_PRESENT_ENV).as_deref()))
}

/// Returns `true` when `RUNE_SYNC_PRESENT` disables off-thread Windows DX12 presentation.
#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn win32_sync_present_forced() -> bool {
    sync_present_forced()
}

/// Explicit gate deciding whether a Windows DX12 frame may run `queue.present(frame)` off the UI
/// thread on the per-window [`PresentWorker`].
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Win32PresentOffload {
    #[doc(hidden)] pub sync_env_forced: bool,
    #[doc(hidden)] pub is_dx12: bool,
    #[doc(hidden)] pub uncovered: bool,
    #[doc(hidden)] pub minimized: bool,
    #[doc(hidden)] pub first_frame_ready: bool,
    #[doc(hidden)] pub cloak_held: bool,
    #[doc(hidden)] pub materials_active: bool,
    #[doc(hidden)] pub compositor_pace_enabled: bool,
    #[doc(hidden)] pub rebinding: bool,
    #[doc(hidden)] pub under_dcomp_commit_pending: bool,
    #[doc(hidden)] pub resize_sync_leaving: bool,
    #[doc(hidden)] pub feedback_needs_sync_seed: bool,
}

#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
impl Win32PresentOffload {
    #[inline]
    #[doc(hidden)] pub const fn eligible(self) -> bool {
        !self.sync_env_forced
            && self.is_dx12
            && self.uncovered
            && !self.minimized
            && self.first_frame_ready
            && !self.cloak_held
            && !self.materials_active
            && !self.compositor_pace_enabled
            && !self.rebinding
            && !self.under_dcomp_commit_pending
            && !self.resize_sync_leaving
            && !self.feedback_needs_sync_seed
    }
}

#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[derive(Default)]
enum LazyWorkerState {
    #[default]
    Unspawned,
    Live(PresentWorker),
    Failed,
}

/// Lazily spawned per-window [`PresentWorker`] slot. Never retries `thread::spawn` after failure.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Default)]
#[doc(hidden)] pub struct LazyPresentWorker {
    state: LazyWorkerState,
}

#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
impl LazyPresentWorker {
    #[doc(hidden)] pub fn try_get_or_spawn(&mut self) -> Option<&mut PresentWorker> {
        if matches!(self.state, LazyWorkerState::Unspawned) {
            self.state = match PresentWorker::spawn() {
                Some(worker) => LazyWorkerState::Live(worker),
                None => LazyWorkerState::Failed,
            };
        }
        match &mut self.state {
            LazyWorkerState::Live(worker) => Some(worker),
            LazyWorkerState::Unspawned | LazyWorkerState::Failed => None,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_in_flight(&self) -> bool {
        match &self.state {
            LazyWorkerState::Live(worker) => worker.is_in_flight(),
            LazyWorkerState::Unspawned | LazyWorkerState::Failed => false,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn wait(&mut self) {
        if let LazyWorkerState::Live(worker) = &mut self.state {
            worker.wait();
        }
    }

    /// Waits for any in-flight present job and joins the worker thread.
    #[inline]
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.state = LazyWorkerState::Unspawned;
    }
}

/// Presents `frame` off-thread on `slot` when `offload` is `true` and the worker is live; returns
/// `true` when dispatched asynchronously and `false` when executed synchronously on the caller's
/// thread.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn dispatch_win32_present(
    queue: &rune_gpu::Queue,
    frame: rune_gpu::SurfaceTexture,
    slot: &mut LazyPresentWorker,
    offload: bool,
) -> bool {
    if offload
        && let Some(worker) = slot.try_get_or_spawn()
        && !worker.is_inline()
    {
        let queue = queue.clone();
        worker.run(move || queue.present(frame));
        return true;
    }
    queue.present(frame);
    false
}

/// Presents keep pace with the display only at the main thread's priority.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn interactive() {
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    }
    // SAFETY: sets the calling thread's own QoS class.
    unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
}

/// Android `Process.THREAD_PRIORITY_URGENT_DISPLAY` (`-8`) and `THREAD_PRIORITY_DISPLAY` (`-4`).
#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
const ANDROID_PRIORITY_URGENT_DISPLAY: i32 = -8;
#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
const ANDROID_PRIORITY_DISPLAY: i32 = -4;

/// Raises an Android present worker thread's Linux nice value toward display priority without
/// downgrading a thread that already inherited a higher priority (lower nice value, such as
/// `THREAD_PRIORITY_TOP_APP_BOOST` at `-10`).
#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
fn raise_android_priority(
    current: Option<i32>,
    mut set_nice: impl FnMut(i32) -> bool,
) -> Option<i32> {
    for target in [ANDROID_PRIORITY_URGENT_DISPLAY, ANDROID_PRIORITY_DISPLAY] {
        if current.is_some_and(|nice| nice <= target) {
            return None;
        }
        if set_nice(target) {
            return Some(target);
        }
    }
    None
}

/// Presents keep pace with the display only at display-thread priority on 120 Hz big.LITTLE SoCs.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
fn interactive() {
    let current = {
        // SAFETY: clears and reads the calling thread's own errno and Linux nice value
        // (`PRIO_PROCESS` with `who = 0` targets the calling thread on Android/Linux).
        unsafe {
            *libc::__errno() = 0;
            let nice = libc::getpriority(libc::PRIO_PROCESS, 0);
            if nice == -1 && *libc::__errno() != 0 {
                None
            } else {
                Some(nice)
            }
        }
    };
    let _ = raise_android_priority(current, |target| {
        // SAFETY: updates only the calling thread's own nice value (`PRIO_PROCESS`, `who = 0`);
        // permission errors (`EACCES` / `EPERM`) return non-zero and are ignored.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, target) == 0 }
    });
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
fn current_android_tid() -> i32 {
    // SAFETY: `SYS_gettid` takes no arguments and returns the calling thread's Linux TID.
    unsafe { libc::syscall(libc::SYS_gettid) as i32 }
}

/// Win32 `THREAD_PRIORITY_ABOVE_NORMAL` (`1`) for the off-thread GDI present worker so DWM
/// `BitBlt` handoffs are not starved behind multi-threaded CPU tile rasterization.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
const WIN32_PRIORITY_ABOVE_NORMAL: i32 = 1;

/// Whether a Win32 present worker at `current` priority should be raised to
/// `THREAD_PRIORITY_ABOVE_NORMAL` without downgrading an already-elevated thread or acting on
/// `THREAD_PRIORITY_ERROR_RETURN` (`i32::MAX`).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
const fn should_raise_win32_priority(current: i32) -> bool {
    current < WIN32_PRIORITY_ABOVE_NORMAL
}

/// Presents keep pace with the display when CPU raster threads are busy on Windows.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn interactive() {
    use rune_win32::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    const _: () = assert!(THREAD_PRIORITY_ABOVE_NORMAL == WIN32_PRIORITY_ABOVE_NORMAL);
    // SAFETY: queries and optionally raises only the calling worker thread's own priority;
    // `THREAD_PRIORITY_ERROR_RETURN` (`i32::MAX`) fails `should_raise_win32_priority`, so
    // errors and already-elevated priorities are left untouched.
    unsafe {
        let thread = GetCurrentThread();
        if should_raise_win32_priority(GetThreadPriority(thread)) {
            SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_priority_raises_toward_urgent_display_with_display_fallback_without_downgrade() {
        let mut attempts = Vec::new();
        let got = raise_android_priority(Some(0), |target| {
            attempts.push(target);
            true
        });
        assert_eq!(got, Some(ANDROID_PRIORITY_URGENT_DISPLAY));
        assert_eq!(attempts, vec![ANDROID_PRIORITY_URGENT_DISPLAY]);

        attempts.clear();
        let got = raise_android_priority(Some(0), |target| {
            attempts.push(target);
            target == ANDROID_PRIORITY_DISPLAY
        });
        assert_eq!(got, Some(ANDROID_PRIORITY_DISPLAY));
        assert_eq!(
            attempts,
            vec![ANDROID_PRIORITY_URGENT_DISPLAY, ANDROID_PRIORITY_DISPLAY]
        );

        attempts.clear();
        let got = raise_android_priority(Some(10), |target| {
            attempts.push(target);
            false
        });
        assert_eq!(got, None);
        assert_eq!(
            attempts,
            vec![ANDROID_PRIORITY_URGENT_DISPLAY, ANDROID_PRIORITY_DISPLAY]
        );

        for inherited in [-10, ANDROID_PRIORITY_URGENT_DISPLAY] {
            attempts.clear();
            let got = raise_android_priority(Some(inherited), |target| {
                attempts.push(target);
                true
            });
            assert_eq!(got, None);
            assert!(attempts.is_empty());
        }

        for inherited in [-6, ANDROID_PRIORITY_DISPLAY] {
            attempts.clear();
            let got = raise_android_priority(Some(inherited), |target| {
                attempts.push(target);
                false
            });
            assert_eq!(got, None);
            assert_eq!(attempts, vec![ANDROID_PRIORITY_URGENT_DISPLAY]);
        }

        attempts.clear();
        let got = raise_android_priority(None, |target| {
            attempts.push(target);
            target == ANDROID_PRIORITY_DISPLAY
        });
        assert_eq!(got, Some(ANDROID_PRIORITY_DISPLAY));
        assert_eq!(
            attempts,
            vec![ANDROID_PRIORITY_URGENT_DISPLAY, ANDROID_PRIORITY_DISPLAY]
        );
    }

    #[test]
    fn win32_priority_raises_toward_above_normal_without_downgrade_or_error_write() {
        assert!(should_raise_win32_priority(-2));
        assert!(should_raise_win32_priority(-1));
        assert!(should_raise_win32_priority(0));
        assert!(!should_raise_win32_priority(WIN32_PRIORITY_ABOVE_NORMAL));
        assert!(!should_raise_win32_priority(2));
        assert!(!should_raise_win32_priority(15));
        assert!(!should_raise_win32_priority(i32::MAX));
    }

    #[test]
    fn parse_sync_present_accepts_truthy_tokens_only() {
        assert_eq!(SYNC_PRESENT_ENV, "RUNE_SYNC_PRESENT");
        for off in [None, Some(""), Some(" "), Some("0"), Some("false"), Some("off"), Some("no"), Some("2")] {
            assert!(!parse_sync_present(off), "expected false for {off:?}");
        }
        for on in [Some("1"), Some(" 1 "), Some("true"), Some("TRUE"), Some("on"), Some("Yes")] {
            assert!(parse_sync_present(on), "expected true for {on:?}");
        }
    }

    #[test]
    fn win32_present_offload_gate_rejects_every_blocking_condition() {
        let base = Win32PresentOffload {
            sync_env_forced: false,
            is_dx12: true,
            uncovered: true,
            minimized: false,
            first_frame_ready: true,
            cloak_held: false,
            materials_active: false,
            compositor_pace_enabled: false,
            rebinding: false,
            under_dcomp_commit_pending: false,
            resize_sync_leaving: false,
            feedback_needs_sync_seed: false,
        };
        assert!(base.eligible());
        let blocked = [
            Win32PresentOffload { sync_env_forced: true, ..base },
            Win32PresentOffload { is_dx12: false, ..base },
            Win32PresentOffload { uncovered: false, ..base },
            Win32PresentOffload { minimized: true, ..base },
            Win32PresentOffload { first_frame_ready: false, ..base },
            Win32PresentOffload { cloak_held: true, ..base },
            Win32PresentOffload { materials_active: true, ..base },
            Win32PresentOffload { compositor_pace_enabled: true, ..base },
            Win32PresentOffload { rebinding: true, ..base },
            Win32PresentOffload { under_dcomp_commit_pending: true, ..base },
            Win32PresentOffload { resize_sync_leaving: true, ..base },
            Win32PresentOffload { feedback_needs_sync_seed: true, ..base },
        ];
        for (idx, case) in blocked.into_iter().enumerate() {
            assert!(!case.eligible(), "expected blocked case {idx} to return false");
        }
    }

    #[test]
    fn lazy_present_worker_tracks_in_flight_drains_and_clears_on_panic() {
        use std::sync::{Arc, Condvar, Mutex};

        let mut slot = LazyPresentWorker::default();
        assert!(!slot.is_in_flight());
        slot.wait();

        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let worker_gate = Arc::clone(&gate);
        let worker = slot.try_get_or_spawn().expect("spawn present worker");
        worker.run(move || {
            let (lock, cv) = &*worker_gate;
            let mut state = lock.lock().unwrap();
            state.0 = true;
            cv.notify_all();
            while !state.1 {
                state = cv.wait(state).unwrap();
            }
        });
        {
            let (lock, cv) = &*gate;
            let mut state = lock.lock().unwrap();
            while !state.0 {
                state = cv.wait(state).unwrap();
            }
            assert!(slot.is_in_flight());
            state.1 = true;
            cv.notify_all();
        }
        slot.wait();
        assert!(!slot.is_in_flight());

        let worker = slot.try_get_or_spawn().expect("reuse present worker");
        worker.run(|| panic!("simulated present panic"));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| slot.wait())).is_err());
        assert!(!slot.is_in_flight());
        assert!(slot.try_get_or_spawn().expect("inline worker").is_inline());

        slot.shutdown();
        assert!(!slot.is_in_flight());
    }
}

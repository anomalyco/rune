//! Android ADPF (`APerformanceHintManager`) session policy and dynamic `libandroid.so` bridge.
//!
//! Keeps the pure session lifecycle, idle-wake reset gating, thread-set deduplication, target
//! work-duration conversion, and UI+`PresentWorker` duration folding compiled and unit-tested on
//! every target, while loading `APerformanceHint_*` dynamically via `dlsym(RTLD_DEFAULT, ...)` on
//! Android so API 26–32 devices degrade cleanly to a no-op and API 33–36+ devices report frame
//! durations and idle-wake workload resets directly to Android PowerHAL.

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

/// Default 120 Hz frame budget (`8.333 ms`) used until the active display refresh rate is read.
pub(crate) const DEFAULT_TARGET_NANOS: i64 = 8_333_333;
/// Lower bound on ADPF target duration (`240 Hz`).
pub(crate) const MIN_TARGET_NANOS: i64 = 4_166_667;
/// Upper bound on ADPF target duration (`30 Hz`).
pub(crate) const MAX_TARGET_NANOS: i64 = 33_333_333;
/// Upper clamp on reported actual work duration (`100 ms`) so pauses/breakpoints do not skew PowerHAL.
pub(crate) const MAX_REPORTED_NANOS: i64 = 100_000_000;
/// Idle quiet period after which the next touch gesture or drawn frame emits a workload reset hint.
pub(crate) const IDLE_WAKE_THRESHOLD: Duration = Duration::from_millis(500);
/// Minimum spacing between workload-reset hints so PowerHAL is never rate-limited (`EBUSY`).
pub(crate) const MIN_RESET_INTERVAL: Duration = Duration::from_millis(250);

/// Converts a display refresh rate in Hz into an ADPF target work duration in nanoseconds.
/// Rejects non-finite and out-of-range refresh rates (`< 24 Hz` or `> 360 Hz`).
#[inline]
pub(crate) fn target_duration_nanos_from_hz(hz: f32) -> Option<i64> {
    if !hz.is_finite() || !(24.0..=360.0).contains(&hz) {
        return None;
    }
    let ns = (1_000_000_000.0 / f64::from(hz)).round() as i64;
    Some(ns.clamp(MIN_TARGET_NANOS, MAX_TARGET_NANOS))
}

/// Combines UI-thread frame wall time (`draw_wall_ns`), blocking wait on the prior present job
/// (`wait_present_ns`), and `PresentWorker` `encoder.finish() + queue.submit()` CPU time
/// (`submit_ns`) into a single bounded ADPF actual-work duration without double-counting
/// `wait_present_ns` and while preserving GPU/acquire backpressure signals.
#[inline]
pub(crate) fn frame_work_duration_nanos(
    draw_wall_ns: u64,
    wait_present_ns: u64,
    submit_ns: u64,
) -> i64 {
    let ui_cpu = draw_wall_ns.saturating_sub(wait_present_ns);
    let combined = draw_wall_ns.max(ui_cpu.saturating_add(submit_ns));
    combined.clamp(1, MAX_REPORTED_NANOS as u64) as i64
}

/// Normalized, deduplicated `[ui_tid, present_tid]` set for an ADPF hint session.
#[inline]
fn normalize_tids(ui_tid: i32, present_tid: Option<i32>) -> ([i32; 2], usize) {
    let mut out = [0i32; 2];
    let mut len = 0usize;
    if ui_tid > 0 {
        out[len] = ui_tid;
        len += 1;
    }
    if let Some(ptid) = present_tid
        && ptid > 0
        && (len == 0 || out[0] != ptid)
    {
        out[len] = ptid;
        len += 1;
    }
    (out, len)
}

/// Side effect produced by [`PerfHintTracker`] for the Android ADPF backend to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PerfHintAction {
    OpenSession { tids: [i32; 2], count: usize, target_nanos: i64 },
    SetThreads { tids: [i32; 2], count: usize },
    UpdateTarget(i64),
    NotifyWorkloadReset { cpu: bool, gpu: bool },
    ReportWorkDuration(i64),
    CloseSession,
}

/// Pure ADPF session state machine tracking target duration, session threads, and idle-wake resets.
#[derive(Clone, Debug)]
pub(crate) struct PerfHintTracker {
    target_nanos: i64,
    active: bool,
    unavailable: bool,
    tids: [i32; 2],
    tid_count: usize,
    last_activity: Option<Instant>,
    last_reset: Option<Instant>,
}

impl Default for PerfHintTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PerfHintTracker {
    pub(crate) const fn new() -> Self {
        Self {
            target_nanos: DEFAULT_TARGET_NANOS,
            active: false,
            unavailable: false,
            tids: [0; 2],
            tid_count: 0,
            last_activity: None,
            last_reset: None,
        }
    }

    /// Updates the target work duration from `refresh_hz`, emitting `UpdateTarget` when an active
    /// session's target changes.
    pub(crate) fn set_target_hz(&mut self, refresh_hz: f32) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        let Some(next) = target_duration_nanos_from_hz(refresh_hz) else {
            return fx;
        };
        if next != self.target_nanos {
            self.target_nanos = next;
            if self.active {
                fx.push(PerfHintAction::UpdateTarget(next));
            }
        }
        fx
    }

    fn ensure_session(
        &mut self,
        ui_tid: i32,
        present_tid: Option<i32>,
        fx: &mut Effects<PerfHintAction>,
    ) -> bool {
        if self.unavailable {
            return false;
        }
        let (tids, count) = normalize_tids(ui_tid, present_tid);
        if count == 0 {
            return false;
        }
        if !self.active {
            self.active = true;
            self.tids = tids;
            self.tid_count = count;
            fx.push(PerfHintAction::OpenSession {
                tids,
                count,
                target_nanos: self.target_nanos,
            });
            return true;
        }
        if self.tid_count != count || self.tids[..count] != tids[..count] {
            self.tids = tids;
            self.tid_count = count;
            fx.push(PerfHintAction::SetThreads { tids, count });
        }
        true
    }

    fn maybe_reset_on_wake(&mut self, now: Instant, fx: &mut Effects<PerfHintAction>) {
        let was_idle = self
            .last_activity
            .is_none_or(|t| now.saturating_duration_since(t) >= IDLE_WAKE_THRESHOLD);
        let reset_allowed = self
            .last_reset
            .is_none_or(|t| now.saturating_duration_since(t) >= MIN_RESET_INTERVAL);
        if was_idle && reset_allowed {
            self.last_reset = Some(now);
            self.last_activity = Some(now);
            fx.push(PerfHintAction::NotifyWorkloadReset { cpu: true, gpu: true });
        }
    }

    /// Called on touch-down (`TouchPhase::Started`) ahead of the first Choreographer frame so
    /// PowerHAL receives a CPU+GPU workload reset before idle clocks delay the first swipe frames.
    pub(crate) fn on_gesture_wake(
        &mut self,
        now: Instant,
        ui_tid: i32,
        present_tid: Option<i32>,
    ) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        if self.ensure_session(ui_tid, present_tid, &mut fx) {
            self.maybe_reset_on_wake(now, &mut fx);
        }
        fx
    }

    /// Called right before drawing a Choreographer frame; opens/syncs the session and emits a
    /// workload reset when waking from idle via non-touch paths (timers, wakes, keys).
    pub(crate) fn on_frame_start(
        &mut self,
        now: Instant,
        ui_tid: i32,
        present_tid: Option<i32>,
    ) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        if self.ensure_session(ui_tid, present_tid, &mut fx) {
            self.maybe_reset_on_wake(now, &mut fx);
        }
        fx
    }

    /// Called after a frame finishes; updates the thread set if `PresentWorker` just spawned and
    /// reports the combined actual work duration to ADPF.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_frame_complete(
        &mut self,
        now: Instant,
        drew: bool,
        ui_tid: i32,
        present_tid: Option<i32>,
        draw_wall_ns: u64,
        wait_present_ns: u64,
        submit_ns: u64,
    ) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        if !drew {
            return fx;
        }
        if !self.ensure_session(ui_tid, present_tid, &mut fx) {
            return fx;
        }
        self.last_activity = Some(now);
        let work_ns = frame_work_duration_nanos(draw_wall_ns, wait_present_ns, submit_ns);
        fx.push(PerfHintAction::ReportWorkDuration(work_ns));
        fx
    }

    /// Closes the ADPF session when the activity pauses, detaches its surface, or shuts down.
    pub(crate) fn on_suspend(&mut self) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        self.last_activity = None;
        self.last_reset = None;
        self.tids = [0; 2];
        self.tid_count = 0;
        if self.active {
            self.active = false;
            fx.push(PerfHintAction::CloseSession);
        }
        fx
    }

    /// Called when the underlying platform failed to open an ADPF session so local state stays
    /// closed without leaking phantom `active = true`.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn mark_closed(&mut self) {
        self.active = false;
        self.tids = [0; 2];
        self.tid_count = 0;
    }

    /// Permanently disables ADPF session opening after the platform reports ADPF is unsupported
    /// (e.g. API < 33, null manager, or `APerformanceHint_createSession` returning null), so
    /// subsequent frames and touches emit no `OpenSession` actions.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn mark_unavailable(&mut self) {
        self.unavailable = true;
        self.mark_closed();
    }

    #[cfg(test)]
    pub(crate) fn target_nanos(&self) -> i64 {
        self.target_nanos
    }

    #[cfg(test)]
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }
}

#[cfg(target_os = "android")]
mod sys {
    #![allow(unsafe_code)]

    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::ptr;
    use std::sync::OnceLock;

    use super::{PerfHintAction, PerfHintTracker};
    use crate::machine::Effects;
    use crate::time::Instant;

    type GetManagerFn = unsafe extern "C" fn() -> *mut c_void;
    type CreateSessionFn =
        unsafe extern "C" fn(*mut c_void, *const libc::pid_t, usize, i64) -> *mut c_void;
    type UpdateTargetFn = unsafe extern "C" fn(*mut c_void, i64) -> c_int;
    type ReportDurationFn = unsafe extern "C" fn(*mut c_void, i64) -> c_int;
    type CloseSessionFn = unsafe extern "C" fn(*mut c_void);
    type SetThreadsFn = unsafe extern "C" fn(*mut c_void, *const libc::pid_t, usize) -> c_int;
    type NotifyWorkloadResetFn =
        unsafe extern "C" fn(*mut c_void, bool, bool, *const c_char) -> c_int;

    struct AdpfFns {
        get_manager: GetManagerFn,
        create_session: CreateSessionFn,
        update_target: UpdateTargetFn,
        report_duration: ReportDurationFn,
        close_session: CloseSessionFn,
        set_threads: Option<SetThreadsFn>,
        notify_workload_reset: Option<NotifyWorkloadResetFn>,
    }

    static ADPF: OnceLock<Option<AdpfFns>> = OnceLock::new();

    macro_rules! load_sym {
        ($name:expr, $ty:ty) => {{
            let name: &CStr = $name;
            // SAFETY: `libandroid.so` is loaded in this process; `dlsym` returns null if the
            // symbol is absent on older Android API levels.
            let raw = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
            if raw.is_null() {
                None
            } else {
                // SAFETY: `$ty` matches the exact NDK `performance_hint.h` C ABI signature.
                Some(unsafe { std::mem::transmute::<*mut c_void, $ty>(raw) })
            }
        }};
    }

    fn load_adpf() -> Option<&'static AdpfFns> {
        ADPF.get_or_init(|| {
            Some(AdpfFns {
                get_manager: load_sym!(c"APerformanceHint_getManager", GetManagerFn)?,
                create_session: load_sym!(c"APerformanceHint_createSession", CreateSessionFn)?,
                update_target: load_sym!(c"APerformanceHint_updateTargetWorkDuration", UpdateTargetFn)?,
                report_duration: load_sym!(c"APerformanceHint_reportActualWorkDuration", ReportDurationFn)?,
                close_session: load_sym!(c"APerformanceHint_closeSession", CloseSessionFn)?,
                set_threads: load_sym!(c"APerformanceHint_setThreads", SetThreadsFn),
                notify_workload_reset: load_sym!(
                    c"APerformanceHint_notifyWorkloadReset",
                    NotifyWorkloadResetFn
                ),
            })
        })
        .as_ref()
    }

    #[inline]
    fn current_tid() -> i32 {
        // SAFETY: `SYS_gettid` takes no arguments and returns the calling thread's Linux TID.
        unsafe { libc::syscall(libc::SYS_gettid) as i32 }
    }

    /// Live Android ADPF `APerformanceHintSession` wrapper owned by the UI-thread `Host`.
    pub(crate) struct AndroidPerfHint {
        tracker: PerfHintTracker,
        manager: *mut c_void,
        session: *mut c_void,
        unavailable: bool,
    }

    impl Default for AndroidPerfHint {
        fn default() -> Self {
            Self {
                tracker: PerfHintTracker::new(),
                manager: ptr::null_mut(),
                session: ptr::null_mut(),
                unavailable: false,
            }
        }
    }

    impl AndroidPerfHint {
        pub(crate) fn set_target_hz(&mut self, refresh_hz: f32) {
            let fx = self.tracker.set_target_hz(refresh_hz);
            self.apply(fx);
        }

        pub(crate) fn on_gesture_wake(&mut self, now: Instant, present_tid: Option<i32>) {
            if self.unavailable {
                return;
            }
            let fx = self.tracker.on_gesture_wake(now, current_tid(), present_tid);
            self.apply(fx);
        }

        pub(crate) fn on_frame_start(&mut self, now: Instant, present_tid: Option<i32>) {
            if self.unavailable {
                return;
            }
            let fx = self.tracker.on_frame_start(now, current_tid(), present_tid);
            self.apply(fx);
        }

        pub(crate) fn on_frame_complete(
            &mut self,
            now: Instant,
            drew: bool,
            present_tid: Option<i32>,
            draw_wall_ns: u64,
            wait_present_ns: u64,
            submit_ns: u64,
        ) {
            if self.unavailable {
                return;
            }
            let fx = self.tracker.on_frame_complete(
                now,
                drew,
                current_tid(),
                present_tid,
                draw_wall_ns,
                wait_present_ns,
                submit_ns,
            );
            self.apply(fx);
        }

        pub(crate) fn on_suspend(&mut self) {
            let fx = self.tracker.on_suspend();
            self.apply(fx);
        }

        fn ensure_manager(&mut self, fns: &AdpfFns) -> *mut c_void {
            if !self.manager.is_null() {
                return self.manager;
            }
            if self.unavailable {
                return ptr::null_mut();
            }
            // SAFETY: `get_manager` takes no arguments and returns a process-owned singleton or null.
            let mgr = unsafe { (fns.get_manager)() };
            if mgr.is_null() {
                self.unavailable = true;
                self.tracker.mark_unavailable();
            } else {
                self.manager = mgr;
            }
            mgr
        }

        fn open_raw(&mut self, fns: &AdpfFns, tids: &[i32], target_nanos: i64) {
            if self.unavailable {
                self.tracker.mark_unavailable();
                return;
            }
            if tids.is_empty() {
                self.tracker.mark_closed();
                return;
            }
            let mgr = self.ensure_manager(fns);
            if mgr.is_null() {
                self.tracker.mark_unavailable();
                return;
            }
            let pids: [libc::pid_t; 2] = [tids[0] as libc::pid_t, *tids.get(1).unwrap_or(&0) as libc::pid_t];
            // SAFETY: `mgr` is non-null, `pids` holds `tids.len()` valid Linux TIDs, `target_nanos > 0`.
            let session = unsafe { (fns.create_session)(mgr, pids.as_ptr(), tids.len(), target_nanos) };
            if session.is_null() {
                self.unavailable = true;
                self.tracker.mark_unavailable();
            } else {
                self.session = session;
            }
        }

        fn close_raw(&mut self, fns: &AdpfFns) {
            if !self.session.is_null() {
                let s = self.session;
                self.session = ptr::null_mut();
                // SAFETY: `s` was created by `APerformanceHint_createSession` and is closed once.
                unsafe { (fns.close_session)(s) };
            }
        }

        fn apply(&mut self, fx: Effects<PerfHintAction>) {
            if fx.is_empty() {
                return;
            }
            let Some(fns) = load_adpf() else {
                self.unavailable = true;
                self.tracker.mark_unavailable();
                return;
            };
            for action in fx {
                match action {
                    PerfHintAction::OpenSession { tids, count, target_nanos } => {
                        self.close_raw(fns);
                        self.open_raw(fns, &tids[..count], target_nanos);
                    }
                    PerfHintAction::SetThreads { tids, count } => {
                        if self.session.is_null() {
                            self.open_raw(fns, &tids[..count], self.tracker.target_nanos);
                        } else if let Some(set_threads) = fns.set_threads {
                            let pids: [libc::pid_t; 2] =
                                [tids[0] as libc::pid_t, *tids.get(1).unwrap_or(&0) as libc::pid_t];
                            // SAFETY: `self.session` is live and `pids[..count]` are valid TIDs.
                            let _rc: c_int = unsafe { set_threads(self.session, pids.as_ptr(), count) };
                        } else {
                            // API 33 lacks `setThreads`; recreate the session with the updated thread list.
                            self.close_raw(fns);
                            self.open_raw(fns, &tids[..count], self.tracker.target_nanos);
                        }
                    }
                    PerfHintAction::UpdateTarget(target_nanos) => {
                        if !self.session.is_null() {
                            // SAFETY: `self.session` is live and `target_nanos > 0`.
                            let _rc: c_int = unsafe { (fns.update_target)(self.session, target_nanos) };
                        }
                    }
                    PerfHintAction::NotifyWorkloadReset { cpu, gpu } => {
                        if !self.session.is_null()
                            && let Some(notify) = fns.notify_workload_reset
                        {
                            // SAFETY: `self.session` is live and the C string literal is NUL-terminated.
                            let _rc: c_int = unsafe { notify(self.session, cpu, gpu, c"rune-wake".as_ptr()) };
                        }
                    }
                    PerfHintAction::ReportWorkDuration(work_ns) => {
                        if !self.session.is_null() {
                            // SAFETY: `self.session` is live and `work_ns > 0`.
                            let _rc: c_int = unsafe { (fns.report_duration)(self.session, work_ns) };
                        }
                    }
                    PerfHintAction::CloseSession => {
                        self.close_raw(fns);
                    }
                }
            }
        }
    }

    impl Drop for AndroidPerfHint {
        fn drop(&mut self) {
            if let Some(fns) = load_adpf() {
                self.close_raw(fns);
            }
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use sys::AndroidPerfHint;
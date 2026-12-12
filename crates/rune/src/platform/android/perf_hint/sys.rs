//! Dynamic `libandroid.so` ADPF FFI bridge (API 33–36+) with RAII config/duration guards and
//! clean fallback when newer symbols are absent on older Android releases.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::OnceLock;

use super::{
    PerfHintAction, PerfHintTracker, SessionCreateApi, WorkDurationApi, WorkDurationSample,
    WorkloadHintApi, select_create_api, select_increase_api, select_report_api, select_spike_api,
};
use crate::machine::Effects;
use crate::time::Instant;

// API 33–34 core symbols (`android/performance_hint.h`, Android 13–14).
type GetManagerFn = unsafe extern "C" fn() -> *mut c_void;
type CreateSessionFn =
    unsafe extern "C" fn(*mut c_void, *const i32, usize, i64) -> *mut c_void;
type UpdateTargetFn = unsafe extern "C" fn(*mut c_void, i64) -> c_int;
type ReportDurationFn = unsafe extern "C" fn(*mut c_void, i64) -> c_int;
type CloseSessionFn = unsafe extern "C" fn(*mut c_void);
type SetThreadsFn = unsafe extern "C" fn(*mut c_void, *const libc::pid_t, usize) -> c_int;

// API 35 `AWorkDuration` + `reportActualWorkDuration2` symbols (Android 15).
type WorkDurationCreateFn = unsafe extern "C" fn() -> *mut c_void;
type WorkDurationReleaseFn = unsafe extern "C" fn(*mut c_void);
type WorkDurationSetI64Fn = unsafe extern "C" fn(*mut c_void, i64);
type ReportDuration2Fn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;

// API 36 workload hints, graphics-pipeline session config, and native surface binding (Android 16).
type NotifyWorkloadFn = unsafe extern "C" fn(*mut c_void, bool, bool, *const c_char) -> c_int;
type SessionConfigCreateFn = unsafe extern "C" fn() -> *mut c_void;
type SessionConfigReleaseFn = unsafe extern "C" fn(*mut c_void);
type SessionConfigSetTidsFn =
    unsafe extern "C" fn(*mut c_void, *const libc::pid_t, usize);
type SessionConfigSetTargetFn = unsafe extern "C" fn(*mut c_void, i64);
type SessionConfigSetBoolFn = unsafe extern "C" fn(*mut c_void, bool);
type SessionConfigSetNativeSurfacesFn = unsafe extern "C" fn(
    *mut c_void,
    *mut *mut c_void,
    usize,
    *mut *mut c_void,
    usize,
);
type CreateSessionUsingConfigFn =
    unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> c_int;
type SetNativeSurfacesFn = unsafe extern "C" fn(
    *mut c_void,
    *mut *mut c_void,
    usize,
    *mut *mut c_void,
    usize,
) -> c_int;

struct WorkDurationV2Fns {
    create: WorkDurationCreateFn,
    release: WorkDurationReleaseFn,
    set_work_period_start: WorkDurationSetI64Fn,
    set_actual_total: WorkDurationSetI64Fn,
    set_actual_cpu: WorkDurationSetI64Fn,
    set_actual_gpu: WorkDurationSetI64Fn,
    report_duration2: ReportDuration2Fn,
}

struct SessionConfigFns {
    create: SessionConfigCreateFn,
    release: SessionConfigReleaseFn,
    set_tids: SessionConfigSetTidsFn,
    set_target: SessionConfigSetTargetFn,
    set_graphics_pipeline: SessionConfigSetBoolFn,
    set_native_surfaces: SessionConfigSetNativeSurfacesFn,
    create_session_using_config: CreateSessionUsingConfigFn,
}

struct AdpfFns {
    get_manager: GetManagerFn,
    create_session: CreateSessionFn,
    update_target: UpdateTargetFn,
    report_duration: ReportDurationFn,
    close_session: CloseSessionFn,
    set_threads: Option<SetThreadsFn>,
    notify_workload_increase: Option<NotifyWorkloadFn>,
    notify_workload_reset: Option<NotifyWorkloadFn>,
    notify_workload_spike: Option<NotifyWorkloadFn>,
    set_native_surfaces: Option<SetNativeSurfacesFn>,
    work_duration_v2: Option<WorkDurationV2Fns>,
    session_config: Option<SessionConfigFns>,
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

fn load_work_duration_v2() -> Option<WorkDurationV2Fns> {
    Some(WorkDurationV2Fns {
        create: load_sym!(c"AWorkDuration_create", WorkDurationCreateFn)?,
        release: load_sym!(c"AWorkDuration_release", WorkDurationReleaseFn)?,
        set_work_period_start: load_sym!(
            c"AWorkDuration_setWorkPeriodStartTimestampNanos",
            WorkDurationSetI64Fn
        )?,
        set_actual_total: load_sym!(
            c"AWorkDuration_setActualTotalDurationNanos",
            WorkDurationSetI64Fn
        )?,
        set_actual_cpu: load_sym!(
            c"AWorkDuration_setActualCpuDurationNanos",
            WorkDurationSetI64Fn
        )?,
        set_actual_gpu: load_sym!(
            c"AWorkDuration_setActualGpuDurationNanos",
            WorkDurationSetI64Fn
        )?,
        report_duration2: load_sym!(
            c"APerformanceHint_reportActualWorkDuration2",
            ReportDuration2Fn
        )?,
    })
}

fn load_session_config() -> Option<SessionConfigFns> {
    Some(SessionConfigFns {
        create: load_sym!(c"ASessionCreationConfig_create", SessionConfigCreateFn)?,
        release: load_sym!(c"ASessionCreationConfig_release", SessionConfigReleaseFn)?,
        set_tids: load_sym!(c"ASessionCreationConfig_setTids", SessionConfigSetTidsFn)?,
        set_target: load_sym!(
            c"ASessionCreationConfig_setTargetWorkDurationNanos",
            SessionConfigSetTargetFn
        )?,
        set_graphics_pipeline: load_sym!(
            c"ASessionCreationConfig_setGraphicsPipeline",
            SessionConfigSetBoolFn
        )?,
        set_native_surfaces: load_sym!(
            c"ASessionCreationConfig_setNativeSurfaces",
            SessionConfigSetNativeSurfacesFn
        )?,
        create_session_using_config: load_sym!(
            c"APerformanceHint_createSessionUsingConfig",
            CreateSessionUsingConfigFn
        )?,
    })
}

fn load_adpf() -> Option<&'static AdpfFns> {
    ADPF.get_or_init(|| {
        Some(AdpfFns {
            get_manager: load_sym!(c"APerformanceHint_getManager", GetManagerFn)?,
            create_session: load_sym!(c"APerformanceHint_createSession", CreateSessionFn)?,
            update_target: load_sym!(
                c"APerformanceHint_updateTargetWorkDuration",
                UpdateTargetFn
            )?,
            report_duration: load_sym!(
                c"APerformanceHint_reportActualWorkDuration",
                ReportDurationFn
            )?,
            close_session: load_sym!(c"APerformanceHint_closeSession", CloseSessionFn)?,
            set_threads: load_sym!(c"APerformanceHint_setThreads", SetThreadsFn),
            notify_workload_increase: load_sym!(
                c"APerformanceHint_notifyWorkloadIncrease",
                NotifyWorkloadFn
            ),
            notify_workload_reset: load_sym!(
                c"APerformanceHint_notifyWorkloadReset",
                NotifyWorkloadFn
            ),
            notify_workload_spike: load_sym!(
                c"APerformanceHint_notifyWorkloadSpike",
                NotifyWorkloadFn
            ),
            set_native_surfaces: load_sym!(
                c"APerformanceHint_setNativeSurfaces",
                SetNativeSurfacesFn
            ),
            work_duration_v2: load_work_duration_v2(),
            session_config: load_session_config(),
        })
    })
    .as_ref()
}

/// RAII owner for an NDK `ASessionCreationConfig*` guaranteeing `ASessionCreationConfig_release`.
struct SessionConfigGuard {
    ptr: *mut c_void,
    release: SessionConfigReleaseFn,
}

impl Drop for SessionConfigGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `ASessionCreationConfig_create` and released once.
            unsafe { (self.release)(self.ptr) };
        }
    }
}

/// RAII owner for an NDK `AWorkDuration*` guaranteeing `AWorkDuration_release`.
struct WorkDurationGuard {
    ptr: *mut c_void,
    release: WorkDurationReleaseFn,
}

impl Drop for WorkDurationGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `AWorkDuration_create` and released once.
            unsafe { (self.release)(self.ptr) };
        }
    }
}

#[inline]
fn current_tid() -> i32 {
    // SAFETY: `SYS_gettid` takes no arguments and returns the calling thread's Linux TID.
    unsafe { libc::syscall(libc::SYS_gettid) as i32 }
}

#[inline]
fn monotonic_nanos() -> i64 {
    let mut ts = MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: `ts` is a valid writable `libc::timespec` and `CLOCK_MONOTONIC` is supported on Android.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, ts.as_mut_ptr()) };
    if rc != 0 {
        return 1;
    }
    // SAFETY: `clock_gettime` returned 0, so `ts` is initialized.
    let ts = unsafe { ts.assume_init() };
    (ts.tv_sec as i64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as i64)
        .max(1)
}

/// Live Android ADPF `APerformanceHintSession` wrapper owned by the UI-thread `Host`.
pub(crate) struct AndroidPerfHint {
    tracker: PerfHintTracker,
    manager: *mut c_void,
    session: *mut c_void,
    native_window: *mut c_void,
    frame_start_mono_ns: i64,
    unavailable: bool,
}

impl Default for AndroidPerfHint {
    fn default() -> Self {
        Self {
            tracker: PerfHintTracker::new(),
            manager: ptr::null_mut(),
            session: ptr::null_mut(),
            native_window: ptr::null_mut(),
            frame_start_mono_ns: 0,
            unavailable: false,
        }
    }
}

impl AndroidPerfHint {
    /// Whether API 35+ `AWorkDuration` + `reportActualWorkDuration2` symbols are available.
    pub(crate) fn supports_work_duration_v2(&self) -> bool {
        !self.unavailable && load_adpf().is_some_and(|fns| fns.work_duration_v2.is_some())
    }

    /// Associates the currently attached `ANativeWindow*` with future (and live API 36+) ADPF
    /// sessions so SurfaceFlinger/PowerHAL can track graphics-pipeline GPU work directly.
    ///
    /// # Safety
    /// When non-null, `native_window` must stay live until [`Self::clear_native_window`] runs.
    pub(crate) unsafe fn set_native_window(&mut self, native_window: *mut c_void) {
        self.native_window = native_window;
        if !self.session.is_null()
            && !native_window.is_null()
            && let Some(fns) = load_adpf()
            && let Some(set_surfaces) = fns.set_native_surfaces
        {
            let mut win = native_window;
            // SAFETY: `self.session` is live and `win` is a single non-null `ANativeWindow*`.
            let _rc: c_int = unsafe {
                set_surfaces(self.session, &mut win, 1, ptr::null_mut(), 0)
            };
        }
    }

    /// Clears the tracked `ANativeWindow*` and closes any live ADPF session before the host
    /// releases the native window, preventing ADPF from ever referencing a released surface.
    pub(crate) fn clear_native_window(&mut self) {
        self.native_window = ptr::null_mut();
        self.on_suspend();
    }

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

    pub(crate) fn on_gesture_start(&mut self, now: Instant, present_tid: Option<i32>) {
        if self.unavailable {
            return;
        }
        let fx = self.tracker.on_gesture_start(now, current_tid(), present_tid);
        self.apply(fx);
    }

    pub(crate) fn on_workload_spike(&mut self, now: Instant, present_tid: Option<i32>) {
        if self.unavailable {
            return;
        }
        let fx = self.tracker.on_workload_spike(now, current_tid(), present_tid);
        self.apply(fx);
    }

    pub(crate) fn on_frame_start(&mut self, now: Instant, present_tid: Option<i32>) {
        self.frame_start_mono_ns = monotonic_nanos();
        if self.unavailable {
            return;
        }
        let fx = self.tracker.on_frame_start(now, current_tid(), present_tid);
        self.apply(fx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_frame_complete(
        &mut self,
        now: Instant,
        drew: bool,
        present_tid: Option<i32>,
        draw_wall_ns: u64,
        wait_present_ns: u64,
        submit_ns: u64,
        armed_gpu_seq: Option<u64>,
        completed_gpu: &[(u64, u64)],
    ) {
        if self.unavailable {
            return;
        }
        let start_ns = if self.frame_start_mono_ns > 0 {
            self.frame_start_mono_ns
        } else {
            monotonic_nanos()
                .saturating_sub(draw_wall_ns.min(i64::MAX as u64) as i64)
                .max(1)
        };
        let fx = self.tracker.on_frame_complete(
            now,
            drew,
            current_tid(),
            present_tid,
            start_ns,
            draw_wall_ns,
            wait_present_ns,
            submit_ns,
            armed_gpu_seq,
            completed_gpu,
        );
        self.apply(fx);
    }

    pub(crate) fn on_suspend(&mut self) {
        self.frame_start_mono_ns = 0;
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

    fn try_open_using_config(
        mgr: *mut c_void,
        cfg_fns: &SessionConfigFns,
        close_session: CloseSessionFn,
        pids: &[libc::pid_t],
        target_nanos: i64,
        native_window: *mut c_void,
    ) -> *mut c_void {
        // SAFETY: `ASessionCreationConfig_create` takes no arguments and returns an owned config or null.
        let raw_cfg = unsafe { (cfg_fns.create)() };
        if raw_cfg.is_null() {
            return ptr::null_mut();
        }
        let cfg = SessionConfigGuard { ptr: raw_cfg, release: cfg_fns.release };
        // SAFETY: `cfg.ptr` is non-null, `pids` holds valid process TIDs, `target_nanos > 0`.
        unsafe {
            (cfg_fns.set_tids)(cfg.ptr, pids.as_ptr(), pids.len());
            (cfg_fns.set_target)(cfg.ptr, target_nanos);
            (cfg_fns.set_graphics_pipeline)(cfg.ptr, true);
        }
        if !native_window.is_null() {
            let mut win = native_window;
            // SAFETY: `cfg.ptr` is non-null and `win` is a live `ANativeWindow*` for count 1.
            unsafe {
                (cfg_fns.set_native_surfaces)(cfg.ptr, &mut win, 1, ptr::null_mut(), 0);
            }
        }
        let mut session_out: *mut c_void = ptr::null_mut();
        // SAFETY: `mgr`, `cfg.ptr`, and `&mut session_out` are valid per NDK API 36
        // `int APerformanceHint_createSessionUsingConfig(manager, config, sessionOut)`;
        // `cfg` releases on return.
        let rc = unsafe { (cfg_fns.create_session_using_config)(mgr, cfg.ptr, &mut session_out) };
        if rc == 0 && !session_out.is_null() {
            return session_out;
        }
        // On `EBUSY` (graphics-pipeline thread budget exceeded), Android still allocates
        // `session_out`; close it cleanly and fall back to `APerformanceHint_createSession`.
        if !session_out.is_null() {
            // SAFETY: `session_out` was created by `createSessionUsingConfig` and is closed once.
            unsafe { close_session(session_out) };
        }
        ptr::null_mut()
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
        let pids: [libc::pid_t; 2] =
            [tids[0] as libc::pid_t, *tids.get(1).unwrap_or(&0) as libc::pid_t];
        let pid_slice = &pids[..tids.len()];
        let mut session = ptr::null_mut();
        if select_create_api(fns.session_config.is_some(), !self.native_window.is_null())
            == SessionCreateApi::UsingConfig
            && let Some(cfg_fns) = &fns.session_config
        {
            session = Self::try_open_using_config(
                mgr,
                cfg_fns,
                fns.close_session,
                pid_slice,
                target_nanos,
                self.native_window,
            );
        }
        if session.is_null() {
            // SAFETY: `mgr` is non-null, `tids` holds valid Linux TIDs (`int32_t`), `target_nanos > 0`.
            session = unsafe {
                (fns.create_session)(mgr, tids.as_ptr(), tids.len(), target_nanos)
            };
        }
        if session.is_null() {
            self.unavailable = true;
            self.tracker.mark_unavailable();
        } else {
            self.session = session;
        }
    }

    fn report_work_duration(&mut self, fns: &AdpfFns, sample: WorkDurationSample) {
        if self.session.is_null() {
            return;
        }
        if select_report_api(fns.work_duration_v2.is_some()) == WorkDurationApi::ReportV2
            && let Some(v2) = &fns.work_duration_v2
        {
            // SAFETY: `AWorkDuration_create` takes no arguments and returns an owned handle or null.
            let raw_wd = unsafe { (v2.create)() };
            if !raw_wd.is_null() {
                let wd = WorkDurationGuard { ptr: raw_wd, release: v2.release };
                let start_ns = sample.work_period_start_ns.max(1);
                // SAFETY: `wd.ptr` is non-null; `start_ns > 0`, `total_ns > 0`, `cpu_ns > 0`, `gpu_ns >= 0`.
                unsafe {
                    (v2.set_work_period_start)(wd.ptr, start_ns);
                    (v2.set_actual_total)(wd.ptr, sample.total_ns);
                    (v2.set_actual_cpu)(wd.ptr, sample.cpu_ns);
                    (v2.set_actual_gpu)(wd.ptr, sample.gpu_ns);
                }
                // SAFETY: `self.session` and `wd.ptr` are non-null and initialized; `wd` releases on return.
                let rc = unsafe { (v2.report_duration2)(self.session, wd.ptr) };
                if rc == 0 {
                    return;
                }
            }
        }
        // SAFETY: `self.session` is live and `sample.total_ns > 0`.
        let _rc: c_int = unsafe { (fns.report_duration)(self.session, sample.total_ns) };
    }

    fn close_raw(&mut self, fns: &AdpfFns) {
        if !self.session.is_null() {
            let s = self.session;
            self.session = ptr::null_mut();
            // SAFETY: `s` was created by ADPF session creation and is closed once.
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
                        self.open_raw(fns, &tids[..count], self.tracker.target_nanos());
                    } else if let Some(set_threads) = fns.set_threads {
                        let pids: [libc::pid_t; 2] = [
                            tids[0] as libc::pid_t,
                            *tids.get(1).unwrap_or(&0) as libc::pid_t,
                        ];
                        // SAFETY: `self.session` is live and `pids[..count]` are valid TIDs.
                        let _rc: c_int =
                            unsafe { set_threads(self.session, pids.as_ptr(), count) };
                    } else {
                        // API 33 lacks `setThreads`; recreate the session with the updated thread list.
                        self.close_raw(fns);
                        self.open_raw(fns, &tids[..count], self.tracker.target_nanos());
                    }
                }
                PerfHintAction::UpdateTarget(target_nanos) => {
                    if !self.session.is_null() {
                        // SAFETY: `self.session` is live and `target_nanos > 0`.
                        let _rc: c_int =
                            unsafe { (fns.update_target)(self.session, target_nanos) };
                    }
                }
                PerfHintAction::NotifyWorkloadIncrease { cpu, gpu } => {
                    if self.session.is_null() {
                        continue;
                    }
                    let api = select_increase_api(
                        fns.notify_workload_increase.is_some(),
                        fns.notify_workload_reset.is_some(),
                    );
                    let notify = match api {
                        WorkloadHintApi::Increase => fns.notify_workload_increase,
                        WorkloadHintApi::Reset => fns.notify_workload_reset,
                        WorkloadHintApi::Spike | WorkloadHintApi::None => None,
                    };
                    if let Some(notify) = notify {
                        // SAFETY: `self.session` is live and `c"gesture_wake"` is NUL-terminated.
                        let _rc: c_int = unsafe {
                            notify(self.session, cpu, gpu, c"gesture_wake".as_ptr())
                        };
                    }
                }
                PerfHintAction::NotifyWorkloadSpike { cpu, gpu } => {
                    if self.session.is_null() {
                        continue;
                    }
                    let api = select_spike_api(
                        fns.notify_workload_spike.is_some(),
                        fns.notify_workload_increase.is_some(),
                        fns.notify_workload_reset.is_some(),
                    );
                    let notify = match api {
                        WorkloadHintApi::Spike => fns.notify_workload_spike,
                        WorkloadHintApi::Increase => fns.notify_workload_increase,
                        WorkloadHintApi::Reset => fns.notify_workload_reset,
                        WorkloadHintApi::None => None,
                    };
                    if let Some(notify) = notify {
                        // SAFETY: `self.session` is live and `c"frame_spike"` is NUL-terminated.
                        let _rc: c_int = unsafe {
                            notify(self.session, cpu, gpu, c"frame_spike".as_ptr())
                        };
                    }
                }
                PerfHintAction::ReportWorkDuration(sample) => {
                    self.report_work_duration(fns, sample);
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
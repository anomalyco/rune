//! Android ADPF (`APerformanceHintManager`) session policy and dynamic `libandroid.so` bridge.
//!
//! Keeps the pure session lifecycle, idle-wake and gesture-start boost gating, thread-set
//! deduplication, target work-duration conversion, API 33–36 fallback selection, and
//! UI+`PresentWorker`+GPU duration folding compiled and unit-tested on every target, while
//! loading `APerformanceHint_*`, `ASessionCreationConfig_*`, and `AWorkDuration_*` dynamically
//! via `dlsym(RTLD_DEFAULT, ...)` on Android so API 26–32 devices degrade cleanly to a no-op and
//! API 33–36+ devices report frame durations and CPU+GPU workload boosts directly to PowerHAL.

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

#[cfg(target_os = "android")]
mod sys;

/// Default 120 Hz frame budget (`8.333 ms`) used until the active display refresh rate is read.
pub(crate) const DEFAULT_TARGET_NANOS: i64 = 8_333_333;
/// Lower bound on ADPF target duration (`240 Hz`).
pub(crate) const MIN_TARGET_NANOS: i64 = 4_166_667;
/// Upper bound on ADPF target duration (`30 Hz`).
pub(crate) const MAX_TARGET_NANOS: i64 = 33_333_333;
/// Upper clamp on reported actual work duration (`100 ms`) so pauses/breakpoints do not skew PowerHAL.
pub(crate) const MAX_REPORTED_NANOS: i64 = 100_000_000;
/// Idle quiet period after which the next touch gesture or drawn frame emits a workload boost hint.
pub(crate) const IDLE_WAKE_THRESHOLD: Duration = Duration::from_millis(500);
/// Minimum spacing between workload hints in the same channel so PowerHAL is never rate-limited (`EBUSY`).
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

/// Bounded CPU/GPU work-duration sample for ADPF `reportActualWorkDuration` (API 33) and
/// `AWorkDuration` + `reportActualWorkDuration2` (API 35+).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WorkDurationSample {
    /// Combined end-to-end work duration in nanoseconds (`1..=MAX_REPORTED_NANOS`).
    pub(crate) total_ns: i64,
    /// CPU work duration in nanoseconds (`1..=MAX_REPORTED_NANOS`).
    pub(crate) cpu_ns: i64,
    /// Measured GPU work duration in nanoseconds (`0` when unmeasured, else `1..=MAX_REPORTED_NANOS`).
    pub(crate) gpu_ns: i64,
}

/// Builds a bounded [`WorkDurationSample`] combining UI CPU work, `PresentWorker` submit time,
/// and optional measured GPU render-pass duration (`gpu_ns`) per NDK `performance_hint.h`.
#[inline]
pub(crate) fn frame_work_duration_sample(
    draw_wall_ns: u64,
    wait_present_ns: u64,
    submit_ns: u64,
    gpu_ns: Option<u64>,
) -> WorkDurationSample {
    let ui_cpu = draw_wall_ns.saturating_sub(wait_present_ns);
    match gpu_ns.filter(|&g| g > 0) {
        Some(raw_gpu) => {
            let gpu_u64 = raw_gpu.clamp(1, MAX_REPORTED_NANOS as u64);
            let cpu_u64 = ui_cpu
                .saturating_add(submit_ns)
                .clamp(1, MAX_REPORTED_NANOS as u64);
            let total_u64 = draw_wall_ns
                .max(cpu_u64.saturating_add(gpu_u64))
                .clamp(1, MAX_REPORTED_NANOS as u64);
            WorkDurationSample {
                total_ns: total_u64 as i64,
                cpu_ns: cpu_u64 as i64,
                gpu_ns: gpu_u64 as i64,
            }
        }
        None => {
            let cpu_ns = frame_work_duration_nanos(draw_wall_ns, wait_present_ns, submit_ns);
            WorkDurationSample { total_ns: cpu_ns, cpu_ns, gpu_ns: 0 }
        }
    }
}

/// Which ADPF workload-notification symbol to invoke for a boost hint given dynamically resolved
/// API 33–36 symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkloadHintApi {
    Increase,
    Reset,
    Spike,
    None,
}

/// Which ADPF duration-reporting symbol to invoke given dynamically resolved API 33–35 symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkDurationApi {
    ReportV2,
    ReportV1,
}

/// Which ADPF session-creation symbol to invoke given API 36 config symbols and a live surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionCreateApi {
    UsingConfig,
    Legacy,
}

/// Selects `notifyWorkloadIncrease` (API 36) when available, falling back cleanly to
/// `notifyWorkloadReset`, or `None` on API < 36.
#[inline]
pub(crate) const fn select_increase_api(
    has_increase: bool,
    has_reset: bool,
) -> WorkloadHintApi {
    if has_increase {
        WorkloadHintApi::Increase
    } else if has_reset {
        WorkloadHintApi::Reset
    } else {
        WorkloadHintApi::None
    }
}

/// Selects `notifyWorkloadSpike` (API 36) when available, falling back cleanly to
/// `notifyWorkloadIncrease`, then `notifyWorkloadReset`, or `None`.
#[inline]
pub(crate) const fn select_spike_api(
    has_spike: bool,
    has_increase: bool,
    has_reset: bool,
) -> WorkloadHintApi {
    if has_spike {
        WorkloadHintApi::Spike
    } else if has_increase {
        WorkloadHintApi::Increase
    } else if has_reset {
        WorkloadHintApi::Reset
    } else {
        WorkloadHintApi::None
    }
}

/// Selects `reportActualWorkDuration2` (API 35+) when available, else `reportActualWorkDuration`.
#[inline]
pub(crate) const fn select_report_api(has_work_duration_v2: bool) -> WorkDurationApi {
    if has_work_duration_v2 {
        WorkDurationApi::ReportV2
    } else {
        WorkDurationApi::ReportV1
    }
}

/// Selects `createSessionUsingConfig` (API 36) when config symbols are loaded and a live
/// `ANativeWindow*` is attached, falling back to `createSession` otherwise.
#[inline]
pub(crate) const fn select_create_api(
    has_session_config: bool,
    has_native_window: bool,
) -> SessionCreateApi {
    if has_session_config && has_native_window {
        SessionCreateApi::UsingConfig
    } else {
        SessionCreateApi::Legacy
    }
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
    NotifyWorkloadIncrease { cpu: bool, gpu: bool },
    NotifyWorkloadSpike { cpu: bool, gpu: bool },
    ReportWorkDuration(WorkDurationSample),
    CloseSession,
}

/// Pure ADPF session state machine tracking target duration, session threads, idle-wake boosts,
/// and independent gesture-start / workload-spike boosts.
#[derive(Clone, Debug)]
pub(crate) struct PerfHintTracker {
    target_nanos: i64,
    active: bool,
    unavailable: bool,
    tids: [i32; 2],
    tid_count: usize,
    last_activity: Option<Instant>,
    last_wake_boost: Option<Instant>,
    last_gesture_boost: Option<Instant>,
    last_spike_boost: Option<Instant>,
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
            last_wake_boost: None,
            last_gesture_boost: None,
            last_spike_boost: None,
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

    fn maybe_boost_on_idle_wake(&mut self, now: Instant, fx: &mut Effects<PerfHintAction>) {
        let was_idle = self
            .last_activity
            .is_none_or(|t| now.saturating_duration_since(t) >= IDLE_WAKE_THRESHOLD);
        let boost_allowed = self
            .last_wake_boost
            .is_none_or(|t| now.saturating_duration_since(t) >= MIN_RESET_INTERVAL);
        if was_idle && boost_allowed {
            self.last_wake_boost = Some(now);
            self.last_activity = Some(now);
            fx.push(PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true });
        }
    }

    /// Called on touch-down (`TouchPhase::Started`) ahead of the first Choreographer frame so
    /// PowerHAL receives a CPU+GPU workload-increase hint before idle clocks delay the first
    /// swipe frames. Uses an independent rate-limit timestamp from [`Self::on_gesture_start`] so
    /// `ACTION_DOWN` never locks out the real gesture-start boost when the finger crosses slop.
    pub(crate) fn on_gesture_wake(
        &mut self,
        now: Instant,
        ui_tid: i32,
        present_tid: Option<i32>,
    ) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        if self.ensure_session(ui_tid, present_tid, &mut fx) {
            self.maybe_boost_on_idle_wake(now, &mut fx);
        }
        fx
    }

    /// Called when a real gesture begins (crossing touch slop into active pan/scroll/drag/pinch,
    /// predictive back start, or page/sheet transition). Emits `NotifyWorkloadIncrease` without
    /// being suppressed by a preceding `ACTION_DOWN` wake timestamp, while remaining bounded by
    /// `MIN_RESET_INTERVAL` against repeated gesture-start calls.
    pub(crate) fn on_gesture_start(
        &mut self,
        now: Instant,
        ui_tid: i32,
        present_tid: Option<i32>,
    ) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        if !self.ensure_session(ui_tid, present_tid, &mut fx) {
            return fx;
        }
        let allowed = self
            .last_gesture_boost
            .is_none_or(|t| now.saturating_duration_since(t) >= MIN_RESET_INTERVAL);
        if allowed {
            self.last_gesture_boost = Some(now);
            self.last_activity = Some(now);
            fx.push(PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true });
        }
        fx
    }

    /// Called ahead of an expected one-off expensive frame (for example orientation/split-screen
    /// resize) so PowerHAL boosts CPU+GPU clocks for one cycle without polluting steady-state load.
    pub(crate) fn on_workload_spike(
        &mut self,
        now: Instant,
        ui_tid: i32,
        present_tid: Option<i32>,
    ) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        if !self.ensure_session(ui_tid, present_tid, &mut fx) {
            return fx;
        }
        let allowed = self
            .last_spike_boost
            .is_none_or(|t| now.saturating_duration_since(t) >= MIN_RESET_INTERVAL);
        if allowed {
            self.last_spike_boost = Some(now);
            self.last_activity = Some(now);
            fx.push(PerfHintAction::NotifyWorkloadSpike { cpu: true, gpu: true });
        }
        fx
    }

    /// Called right before drawing a Choreographer frame; opens/syncs the session and emits a
    /// workload boost when waking from idle via non-touch paths (timers, wakes, keys).
    pub(crate) fn on_frame_start(
        &mut self,
        now: Instant,
        ui_tid: i32,
        present_tid: Option<i32>,
    ) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        if self.ensure_session(ui_tid, present_tid, &mut fx) {
            self.maybe_boost_on_idle_wake(now, &mut fx);
        }
        fx
    }

    /// Called after a frame finishes; updates the thread set if `PresentWorker` just spawned and
    /// reports the combined actual CPU/GPU work duration to ADPF. Skips reporting completely when
    /// `drew == false` so unchanged frames never poison PowerHAL's PID loop downward.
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
        gpu_ns: Option<u64>,
    ) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        if !drew {
            return fx;
        }
        if !self.ensure_session(ui_tid, present_tid, &mut fx) {
            return fx;
        }
        self.last_activity = Some(now);
        let sample = frame_work_duration_sample(draw_wall_ns, wait_present_ns, submit_ns, gpu_ns);
        fx.push(PerfHintAction::ReportWorkDuration(sample));
        fx
    }

    /// Closes the ADPF session when the activity pauses, detaches its surface, or shuts down.
    pub(crate) fn on_suspend(&mut self) -> Effects<PerfHintAction> {
        let mut fx = Effects::none();
        self.last_activity = None;
        self.last_wake_boost = None;
        self.last_gesture_boost = None;
        self.last_spike_boost = None;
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

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn target_nanos(&self) -> i64 {
        self.target_nanos
    }

    #[cfg(test)]
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }
}

#[cfg(target_os = "android")]
pub(crate) use sys::AndroidPerfHint;
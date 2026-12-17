//! Windows 10 (`windows_build() < 22_000`) per-`HMONITOR` DXGI `IDXGIOutput::WaitForVBlank`
//! fallback clock for opt-in `RUNE_WIN32_COMPOSITOR_CLOCK=1` / DX12 `PresentMode::Mailbox`.
//!
//! - Lazily spawns one zero-idle-wake worker per actively subscribed `HMONITOR`; default Windows
//!   10 presentation stays on `AutoVsync` (`Fifo + Slot`) with zero threads, events, or DXGI
//!   factories allocated.
//! - Enumerates `IDXGIFactory1` adapters/outputs per window `HMONITOR` (re-binding on monitor
//!   change, `WM_DISPLAYCHANGE`, stale factory, or DXGI device-removed/mode errors) so
//!   high-refresh secondary monitors are never throttled by a 60 Hz primary.
//! - Runs `IDXGIOutput::WaitForVBlank()` on a reusable helper thread guarded by a bounded
//!   `WaitForMultipleObjects([ctrl_event, done_event], timeout_ms)` watchdog so stalled drivers,
//!   sleep, or RDP never hang uninterruptibly, and enforces a QPC + `DwmGetCompositionTimingInfo`
//!   (and per-output `EnumDisplaySettingsW`) period floor on both fast `S_OK` and immediate
//!   `DXGI_ERROR_WAIT_TIMEOUT` returns so DPMS/lock/occluded/RDP loops never 0 µs hot-spin.
//! - While `active_subscribers == 0`, releases cached DXGI interfaces and parks at 0 CPU.

use std::sync::{Arc, Condvar, Mutex};

use crate::window::Win32ClockKind;

/// First Windows 11 build exposing `DCompositionWaitForCompositorClock` in `dcomp.dll`.
#[doc(hidden)] pub const MIN_DCOMP_CLOCK_BUILD: u32 = 22_000;
/// Valid refresh-period bounds in microseconds (1000 Hz ..= 10 Hz).
#[doc(hidden)] pub const MIN_VALID_PERIOD_US: u64 = 1_000;
#[doc(hidden)] pub const MAX_VALID_PERIOD_US: u64 = 100_000;
/// Fallback refresh period (~60 Hz) when neither output nor DWM timing is valid (RDP/DPMS).
#[doc(hidden)] pub const FALLBACK_PERIOD_US: u64 = 16_667;
/// Plausible display refresh rate bounds in Hz (rejecting `DEVMODEW` `0`/`1` sentinels).
#[doc(hidden)] pub const MIN_VALID_HZ: u32 = 10;
#[doc(hidden)] pub const MAX_VALID_HZ: u32 = 1_000;
/// Plausible QPC frequency bounds (1 kHz ..= 100 GHz).
#[doc(hidden)] pub const MIN_QPC_FREQ: i64 = 1_000;
#[doc(hidden)] pub const MAX_QPC_FREQ: i64 = 100_000_000_000;
/// Minimum elapsed µs on the first `WaitForVBlank()` after idle wake before assuming DPMS/RDP.
#[doc(hidden)] pub const FIRST_TICK_FAST_RETURN_US: u64 = 500;
/// Upper bound on any single period-floor `WaitForSingleObject` sleep (ms).
#[doc(hidden)] pub const MAX_FLOOR_SLEEP_MS: u32 = 100;

/// Raw DXGI `WAIT_TIMEOUT` `HRESULT` (`dxgi.h`) mirrored as a pure `i32` for cross-platform use.
#[doc(hidden)] pub const HR_DXGI_ERROR_WAIT_TIMEOUT: i32 = 0x887A_0027_u32 as i32;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const HR_DXGI_ERROR_INVALID_CALL: i32 = 0x887A_0001_u32 as i32;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const HR_DXGI_ERROR_NOT_FOUND: i32 = 0x887A_0002_u32 as i32;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const HR_DXGI_ERROR_UNSUPPORTED: i32 = 0x887A_0004_u32 as i32;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const HR_DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005_u32 as i32;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const HR_DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007_u32 as i32;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const HR_DXGI_ERROR_MODE_CHANGE_IN_PROGRESS: i32 = 0x887A_0025_u32 as i32;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const HR_DXGI_ERROR_ACCESS_LOST: i32 = 0x887A_0026_u32 as i32;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const HR_DXGI_ERROR_SESSION_DISCONNECTED: i32 = 0x887A_0028_u32 as i32;

/// Opaque monitor identity matching a Win32 `HMONITOR` value (`0` = primary/unspecified fallback).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct MonitorKey(#[doc(hidden)] pub usize);

impl MonitorKey {
    #[doc(hidden)] pub const PRIMARY: Self = Self(0);

    #[inline]
    #[doc(hidden)] pub const fn from_raw(raw: usize) -> Self {
        Self(raw)
    }

    #[inline]
    #[doc(hidden)] pub const fn is_unspecified(self) -> bool {
        self.0 == 0
    }
}

/// Selects the Windows pacing clock backend for `(windows_build, dcomp_export_present)`.
#[inline]
#[doc(hidden)] pub const fn select_backend_for_build(
    build: Option<u32>,
    dcomp_export_present: bool,
) -> Win32ClockKind {
    if matches!(build, Some(b) if b >= MIN_DCOMP_CLOCK_BUILD) && dcomp_export_present {
        Win32ClockKind::DcompCompositorClock
    } else {
        Win32ClockKind::DxgiVblankFallback
    }
}

/// Extracts a validated DWM refresh period (µs) from raw `DWM_TIMING_INFO` fields, preferring
/// `qpcRefreshPeriod / qpc_freq` and falling back to `rateRefresh` (`den / num`).
#[doc(hidden)] pub fn dwm_period_us_from_raw(
    qpc_freq: i64,
    qpc_refresh_period: u64,
    rate_num: u32,
    rate_den: u32,
) -> Option<u64> {
    if (MIN_QPC_FREQ..=MAX_QPC_FREQ).contains(&qpc_freq) && qpc_refresh_period > 0 {
        let us = (u128::from(qpc_refresh_period) * 1_000_000) / (qpc_freq as u128);
        if let Ok(us) = u64::try_from(us)
            && (MIN_VALID_PERIOD_US..=MAX_VALID_PERIOD_US).contains(&us)
        {
            return Some(us);
        }
    }
    if rate_num > 0 && rate_den > 0 {
        let us = (u128::from(rate_den) * 1_000_000) / u128::from(rate_num);
        if let Ok(us) = u64::try_from(us)
            && (MIN_VALID_PERIOD_US..=MAX_VALID_PERIOD_US).contains(&us)
        {
            return Some(us);
        }
    }
    None
}

/// Resolves the refresh period floor (µs) for a bound DXGI output. Keeps fractional DWM precision
/// when `output_hz` and `dwm_period_us` agree within 5%, uses `output_hz` on mixed-refresh
/// secondary monitors so DWM's 60 Hz primary never throttles 144/240 Hz outputs, and falls back to
/// [`FALLBACK_PERIOD_US`] when neither is valid.
#[doc(hidden)] pub fn resolve_period_floor_us(
    output_hz: Option<u32>,
    dwm_period_us: Option<u64>,
) -> u64 {
    let output_us = output_hz
        .filter(|hz| (MIN_VALID_HZ..=MAX_VALID_HZ).contains(hz))
        .map(|hz| 1_000_000 / u64::from(hz));
    let dwm_us =
        dwm_period_us.filter(|us| (MIN_VALID_PERIOD_US..=MAX_VALID_PERIOD_US).contains(us));
    match (output_us, dwm_us) {
        (Some(out_us), Some(dwm)) => {
            if out_us.abs_diff(dwm).saturating_mul(20) <= out_us.max(dwm) {
                dwm
            } else {
                out_us
            }
        }
        (Some(out_us), None) => out_us,
        (None, Some(dwm)) => dwm,
        (None, None) => FALLBACK_PERIOD_US,
    }
}

/// Converts a QPC delta `(end_qpc - start_qpc)` into µs (`None` if `qpc_freq` is invalid,
/// `Some(0)` if `end_qpc <= start_qpc`).
#[doc(hidden)] pub fn qpc_elapsed_us(start_qpc: i64, end_qpc: i64, qpc_freq: i64) -> Option<u64> {
    if !(MIN_QPC_FREQ..=MAX_QPC_FREQ).contains(&qpc_freq) {
        return None;
    }
    if end_qpc <= start_qpc {
        return Some(0);
    }
    let delta = (i128::from(end_qpc) - i128::from(start_qpc)) as u128;
    let us = (delta * 1_000_000) / (qpc_freq as u128);
    Some(u64::try_from(us).unwrap_or(u64::MAX))
}

#[inline]
fn clamp_period_us(period_us: u64) -> u64 {
    if (MIN_VALID_PERIOD_US..=MAX_VALID_PERIOD_US).contains(&period_us) {
        period_us
    } else {
        FALLBACK_PERIOD_US
    }
}

#[inline]
fn remaining_floor_ms(period_us: u64, elapsed_us: u64) -> u32 {
    let remaining_us = period_us.saturating_sub(elapsed_us);
    remaining_us
        .div_ceil(1_000)
        .clamp(1, u64::from(MAX_FLOOR_SLEEP_MS)) as u32
}

/// Caps an interruptible period-floor or timeout-backoff sleep to the remaining `timeout_ms`
/// budget measured from the start of `wait_compositor_clock`.
#[inline]
#[doc(hidden)] pub fn cap_sleep_to_timeout_budget(desired_ms: u32, elapsed_ms: u64, timeout_ms: u32) -> u32 {
    let budget_left = u64::from(timeout_ms).saturating_sub(elapsed_ms);
    desired_ms.min(u32::try_from(budget_left).unwrap_or(u32::MAX))
}

/// Action taken immediately after `IDXGIOutput::WaitForVBlank()` returns `S_OK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PeriodFloorAction {
    /// Genuine hardware vsync spacing elapsed: emit a tick with zero extra sleep.
    TickNow,
    /// Returned too fast (DPMS/lock/occluded/RDP 0 µs return): wait interruptibly on `ctrl_event`.
    SleepFloor { remaining_ms: u32 },
}

/// Evaluates whether a `WaitForVBlank()` `S_OK` return observed genuine vsync spacing or must
/// sleep the remaining refresh period in `WaitForSingleObject(ctrl_event, remaining_ms)`.
#[doc(hidden)] pub fn evaluate_period_floor(
    last_tick_qpc: Option<i64>,
    call_start_qpc: i64,
    call_end_qpc: i64,
    qpc_freq: i64,
    period_us: u64,
) -> PeriodFloorAction {
    let clamped = clamp_period_us(period_us);
    let (elapsed_us, floor_us) = match last_tick_qpc {
        Some(prev) => (
            qpc_elapsed_us(prev, call_end_qpc, qpc_freq).unwrap_or(0),
            (clamped * 3) / 4,
        ),
        None => (
            qpc_elapsed_us(call_start_qpc, call_end_qpc, qpc_freq).unwrap_or(0),
            FIRST_TICK_FAST_RETURN_US.min(clamped / 4),
        ),
    };
    if elapsed_us >= floor_us {
        PeriodFloorAction::TickNow
    } else {
        PeriodFloorAction::SleepFloor {
            remaining_ms: remaining_floor_ms(clamped, elapsed_us),
        }
    }
}

/// Computes an interruptible minimum backoff (ms) when `WaitForVBlank()` returns
/// `DXGI_ERROR_WAIT_TIMEOUT` faster than the period floor, preventing 0 µs timeout hot-spins.
#[doc(hidden)] pub fn evaluate_timeout_backoff_ms(
    call_start_qpc: i64,
    call_end_qpc: i64,
    qpc_freq: i64,
    period_us: u64,
) -> Option<u32> {
    let clamped = clamp_period_us(period_us);
    let elapsed_us = qpc_elapsed_us(call_start_qpc, call_end_qpc, qpc_freq).unwrap_or(0);
    let floor_us = (clamped * 3) / 4;
    (elapsed_us < floor_us).then(|| remaining_floor_ms(clamped, elapsed_us))
}

/// Selects the best enumerated DXGI output index from `(monitor, attached_to_desktop)` pairs for
/// `target`, matching the exact `HMONITOR` first (preferring `AttachedToDesktop == true`).
#[doc(hidden)] pub fn select_output_index(
    candidates: &[(MonitorKey, bool)],
    target: MonitorKey,
) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }
    if !target.is_unspecified() {
        if let Some(idx) = candidates
            .iter()
            .position(|&(mon, attached)| mon == target && attached)
        {
            return Some(idx);
        }
        if let Some(idx) = candidates.iter().position(|&(mon, _)| mon == target) {
            return Some(idx);
        }
    }
    candidates.iter().position(|&(_, attached)| attached).or(Some(0))
}

/// Reason a cached `(IDXGIFactory1, IDXGIOutput)` binding must be re-enumerated.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RebindReason {
    Initial,
    MonitorChanged,
    DisplayChangeEpoch,
    FactoryStale,
    DxgiError,
}

/// Decision returned by [`OutputBindingState::prepare_wait`].
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum BindAction {
    UseExisting,
    Rebind(RebindReason),
}

/// Classification of one `IDXGIOutput::WaitForVBlank()` `HRESULT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DxgiWaitOutcome {
    VblankTick,
    Timeout,
    ErrorRebind,
}

/// Classifies a raw `HRESULT` from `IDXGIOutput::WaitForVBlank()`.
#[inline]
#[doc(hidden)] pub const fn classify_dxgi_vblank_hresult(hr: i32) -> DxgiWaitOutcome {
    if hr >= 0 {
        DxgiWaitOutcome::VblankTick
    } else if hr == HR_DXGI_ERROR_WAIT_TIMEOUT {
        DxgiWaitOutcome::Timeout
    } else {
        DxgiWaitOutcome::ErrorRebind
    }
}

/// Pure per-`HMONITOR` DXGI output binding and invalidation state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct OutputBindingState {
    #[doc(hidden)] pub bound: bool,
    #[doc(hidden)] pub bound_monitor: MonitorKey,
    #[doc(hidden)] pub bound_epoch: u64,
    #[doc(hidden)] pub dirty_reason: Option<RebindReason>,
}

impl OutputBindingState {
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            bound: false,
            bound_monitor: MonitorKey::PRIMARY,
            bound_epoch: 0,
            dirty_reason: None,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn is_bound(&self) -> bool {
        self.bound
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn bound_monitor(&self) -> MonitorKey {
        self.bound_monitor
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn bound_epoch(&self) -> u64 {
        self.bound_epoch
    }

    #[doc(hidden)] pub const fn prepare_wait(
        &self,
        target_monitor: MonitorKey,
        display_epoch: u64,
        factory_is_current: bool,
    ) -> BindAction {
        if let Some(reason) = self.dirty_reason {
            BindAction::Rebind(reason)
        } else if !self.bound {
            BindAction::Rebind(RebindReason::Initial)
        } else if self.bound_monitor.0 != target_monitor.0 {
            BindAction::Rebind(RebindReason::MonitorChanged)
        } else if self.bound_epoch != display_epoch {
            BindAction::Rebind(RebindReason::DisplayChangeEpoch)
        } else if !factory_is_current {
            BindAction::Rebind(RebindReason::FactoryStale)
        } else {
            BindAction::UseExisting
        }
    }

    #[doc(hidden)] pub fn mark_bound(&mut self, monitor: MonitorKey, display_epoch: u64) {
        self.bound = true;
        self.bound_monitor = monitor;
        self.bound_epoch = display_epoch;
        self.dirty_reason = None;
    }

    #[doc(hidden)] pub fn mark_unbound(&mut self, reason: RebindReason) {
        self.bound = false;
        self.dirty_reason = Some(reason);
    }

    #[doc(hidden)] pub fn on_wait_hresult(&mut self, hr: i32) -> DxgiWaitOutcome {
        let outcome = classify_dxgi_vblank_hresult(hr);
        if outcome == DxgiWaitOutcome::ErrorRebind {
            self.mark_unbound(RebindReason::DxgiError);
        }
        outcome
    }

    #[doc(hidden)] pub fn on_park(&mut self) {
        self.bound = false;
        self.dirty_reason = Some(RebindReason::Initial);
    }
}

/// Result produced by one `IDXGIOutput::WaitForVBlank()` probe helper call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ProbeResult {
    Completed {
        hr: i32,
        call_start_qpc: i64,
        call_end_qpc: i64,
        output_hz: Option<u32>,
    },
    BindFailed,
}

/// Outcome of one bounded wait in cross-platform probe tests.
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum BoundedProbeWait {
    ControlSignaled,
    Ready(ProbeResult),
    TimedOut,
}

/// Notification hook invoked by the probe helper thread when one `WaitForVBlank` call completes.
#[doc(hidden)] pub trait DoneSignal: Send + Sync + 'static {
    fn signal_done(&self);
}

#[doc(hidden)] pub struct ProbeState {
    requested_gen: u64,
    requested_epoch: u64,
    #[doc(hidden)] pub result: Option<ProbeResult>,
    in_flight: bool,
    release_requested: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    ctrl_signaled: bool,
    #[doc(hidden)] pub shutdown: bool,
}

/// Shared coordinator between a clock worker and its single reusable `WaitForVBlank` probe helper.
///
/// Enforces at most one in-flight probe (never spawning extra threads when `WaitForVBlank` stalls)
/// and discards late results + releases cached DXGI objects if the clock parks while stalled.
#[doc(hidden)] pub struct ProbeCore<S: DoneSignal> {
    #[doc(hidden)] pub state: Mutex<ProbeState>,
    #[doc(hidden)] pub helper_cv: Condvar,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub waiter_cv: Condvar,
    #[doc(hidden)] pub done: S,
}

impl<S: DoneSignal> ProbeCore<S> {
    #[doc(hidden)] pub fn new(done: S) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ProbeState {
                requested_gen: 0,
                requested_epoch: 0,
                result: None,
                in_flight: false,
                release_requested: false,
                #[cfg(any(test, feature = "test-hooks"))]
                ctrl_signaled: false,
                shutdown: false,
            }),
            helper_cv: Condvar::new(),
            #[cfg(any(test, feature = "test-hooks"))]
            waiter_cv: Condvar::new(),
            done,
        })
    }

    /// Starts a new probe if idle, or keeps waiting on an already in-flight stalled probe without
    /// queueing a duplicate `WaitForVBlank` call.
    #[doc(hidden)] pub fn start_or_reuse_request(&self, epoch: u64, reset_done: impl FnOnce()) {
        let mut s = crate::sync::lock_unpoisoned(&self.state);
        if s.result.is_some() {
            s.result = None;
            s.in_flight = false;
        }
        s.release_requested = false;
        if !s.in_flight {
            reset_done();
            s.requested_gen = s.requested_gen.wrapping_add(1).max(1);
            s.requested_epoch = epoch;
            s.in_flight = true;
            self.helper_cv.notify_one();
        }
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn take_ready(&self) -> Option<ProbeResult> {
        let mut s = crate::sync::lock_unpoisoned(&self.state);
        let res = s.result.take()?;
        s.in_flight = false;
        Some(res)
    }

    #[doc(hidden)] pub fn request_release(&self) {
        let mut s = crate::sync::lock_unpoisoned(&self.state);
        if s.result.is_some() {
            // Discard any unread completed probe result (e.g. `ControlSignaled` beat `take_ready`)
            // so the idle helper wakes and releases cached DXGI interfaces immediately.
            s.result = None;
            s.in_flight = false;
        }
        s.release_requested = true;
        self.helper_cv.notify_one();
    }

    #[doc(hidden)] pub fn shutdown(&self) {
        let mut s = crate::sync::lock_unpoisoned(&self.state);
        s.shutdown = true;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            s.ctrl_signaled = true;
            self.waiter_cv.notify_all();
        }
        self.helper_cv.notify_one();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn reset_control_flag(&self) {
        crate::sync::lock_unpoisoned(&self.state).ctrl_signaled = false;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn signal_control_flag(&self) {
        let mut s = crate::sync::lock_unpoisoned(&self.state);
        s.ctrl_signaled = true;
        self.waiter_cv.notify_all();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wait_bounded_condvar(&self, timeout_ms: u32) -> BoundedProbeWait {
        let s = crate::sync::lock_unpoisoned(&self.state);
        let timeout = std::time::Duration::from_millis(u64::from(timeout_ms));
        let (mut s, _) = self
            .waiter_cv
            .wait_timeout_while(s, timeout, |st| {
                !st.ctrl_signaled && !st.shutdown && st.result.is_none()
            })
            .unwrap_or_else(|e| e.into_inner());
        if s.ctrl_signaled || s.shutdown {
            return BoundedProbeWait::ControlSignaled;
        }
        if let Some(res) = s.result.take() {
            s.in_flight = false;
            return BoundedProbeWait::Ready(res);
        }
        BoundedProbeWait::TimedOut
    }
}

/// Worker loop executed on the single reusable `"rune-dxgi-probe"` thread per active monitor hub.
#[doc(hidden)] pub fn run_probe_helper<S: DoneSignal, T>(
    core: Arc<ProbeCore<S>>,
    mut state: T,
    mut run_probe: impl FnMut(&mut T, u64) -> ProbeResult,
    mut on_release: impl FnMut(&mut T),
) {
    let mut last_gen = 0u64;
    loop {
        let (req_gen, epoch, do_release) = {
            let mut s = crate::sync::lock_unpoisoned(&core.state);
            loop {
                if s.shutdown {
                    drop(s);
                    on_release(&mut state);
                    return;
                }
                if s.release_requested && (!s.in_flight || s.result.is_some()) {
                    s.result = None;
                    s.in_flight = false;
                    s.release_requested = false;
                    break (0, 0, true);
                }
                if s.in_flight && s.requested_gen != last_gen {
                    break (s.requested_gen, s.requested_epoch, false);
                }
                s = core.helper_cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        if do_release {
            on_release(&mut state);
            continue;
        }
        last_gen = req_gen;
        let res = run_probe(&mut state, epoch);
        let mut s = crate::sync::lock_unpoisoned(&core.state);
        if s.shutdown {
            s.in_flight = false;
            drop(s);
            on_release(&mut state);
            return;
        }
        if s.release_requested {
            s.result = None;
            s.in_flight = false;
            s.release_requested = false;
            drop(s);
            on_release(&mut state);
            continue;
        }
        s.result = Some(res);
        core.done.signal_done();
        #[cfg(any(test, feature = "test-hooks"))]
        core.waiter_cv.notify_all();
    }
}

#[cfg(target_os = "windows")]
mod imp;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use imp::{
    VblankSubscription, counters, monitor_key_for_window, notify_display_change, subscribe,
};

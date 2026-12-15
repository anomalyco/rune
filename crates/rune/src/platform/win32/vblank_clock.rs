//! Windows 10 (`windows_build() < 22_000`) per-`HMONITOR` DXGI `IDXGIOutput::WaitForVBlank`
//! fallback clock for opt-in `RUNE_WIN32_COMPOSITOR_CLOCK=1` / DX12 `PresentMode::Mailbox`.
//!
//! - Lazily spawns one zero-idle-wake `"rune-dxgi-vblank"` worker per actively subscribed
//!   `HMONITOR`; default Windows 10 presentation stays on `AutoVsync` (`Fifo + Slot`) with zero
//!   threads, events, or DXGI factories allocated.
//! - Enumerates `IDXGIFactory1` adapters/outputs per window `HMONITOR` (re-binding on monitor
//!   change, `WM_DISPLAYCHANGE`, stale factory, or DXGI device-removed/mode errors) so
//!   high-refresh secondary monitors are never throttled by a 60 Hz primary.
//! - Guards `IDXGIOutput::WaitForVBlank()` with a QPC + `DwmGetCompositionTimingInfo` (and
//!   per-output `EnumDisplaySettingsW`) period floor using `WaitForSingleObject(ctrl_event, ms)`
//!   so DPMS sleep, workstation lock, occluded outputs, and RDP never 0 µs hot-spin or hang.
//! - While `active_subscribers == 0`, drops cached DXGI interfaces and parks at 0 CPU.

use crate::window::Win32ClockKind;

/// First Windows 11 build exposing `DCompositionWaitForCompositorClock` in `dcomp.dll`.
pub(crate) const MIN_DCOMP_CLOCK_BUILD: u32 = 22_000;
/// Valid refresh-period bounds in microseconds (1000 Hz ..= 10 Hz).
pub(crate) const MIN_VALID_PERIOD_US: u64 = 1_000;
pub(crate) const MAX_VALID_PERIOD_US: u64 = 100_000;
/// Fallback refresh period (~60 Hz) when neither output nor DWM timing is valid (RDP/DPMS).
pub(crate) const FALLBACK_PERIOD_US: u64 = 16_667;
/// Plausible display refresh rate bounds in Hz (rejecting `DEVMODEW` `0`/`1` sentinels).
pub(crate) const MIN_VALID_HZ: u32 = 10;
pub(crate) const MAX_VALID_HZ: u32 = 1_000;
/// Plausible QPC frequency bounds (1 kHz ..= 100 GHz).
pub(crate) const MIN_QPC_FREQ: i64 = 1_000;
pub(crate) const MAX_QPC_FREQ: i64 = 100_000_000_000;
/// Minimum elapsed µs on the first `WaitForVBlank()` after idle wake before assuming DPMS/RDP.
pub(crate) const FIRST_TICK_FAST_RETURN_US: u64 = 500;
/// Upper bound on any single period-floor `WaitForSingleObject` sleep (ms).
pub(crate) const MAX_FLOOR_SLEEP_MS: u32 = 100;

/// Raw DXGI `WAIT_TIMEOUT` `HRESULT` (`dxgi.h`) mirrored as a pure `i32` for cross-platform use.
pub(crate) const HR_DXGI_ERROR_WAIT_TIMEOUT: i32 = 0x887A_0027_u32 as i32;
#[cfg(test)]
pub(crate) const HR_DXGI_ERROR_INVALID_CALL: i32 = 0x887A_0001_u32 as i32;
#[cfg(test)]
pub(crate) const HR_DXGI_ERROR_NOT_FOUND: i32 = 0x887A_0002_u32 as i32;
#[cfg(test)]
pub(crate) const HR_DXGI_ERROR_UNSUPPORTED: i32 = 0x887A_0004_u32 as i32;
#[cfg(test)]
pub(crate) const HR_DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005_u32 as i32;
#[cfg(test)]
pub(crate) const HR_DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007_u32 as i32;
#[cfg(test)]
pub(crate) const HR_DXGI_ERROR_MODE_CHANGE_IN_PROGRESS: i32 = 0x887A_0025_u32 as i32;
#[cfg(test)]
pub(crate) const HR_DXGI_ERROR_ACCESS_LOST: i32 = 0x887A_0026_u32 as i32;
#[cfg(test)]
pub(crate) const HR_DXGI_ERROR_SESSION_DISCONNECTED: i32 = 0x887A_0028_u32 as i32;

/// Opaque monitor identity matching a Win32 `HMONITOR` value (`0` = primary/unspecified fallback).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct MonitorKey(pub(crate) usize);

impl MonitorKey {
    pub(crate) const PRIMARY: Self = Self(0);

    #[inline]
    pub(crate) const fn from_raw(raw: usize) -> Self {
        Self(raw)
    }

    #[inline]
    pub(crate) const fn is_unspecified(self) -> bool {
        self.0 == 0
    }
}

/// Selects the Windows pacing clock backend for `(windows_build, dcomp_export_present)`.
#[inline]
pub(crate) const fn select_backend_for_build(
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
pub(crate) fn dwm_period_us_from_raw(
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
pub(crate) fn resolve_period_floor_us(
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
pub(crate) fn qpc_elapsed_us(start_qpc: i64, end_qpc: i64, qpc_freq: i64) -> Option<u64> {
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

/// Action taken immediately after `IDXGIOutput::WaitForVBlank()` returns `S_OK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeriodFloorAction {
    /// Genuine hardware vsync spacing elapsed: emit a tick with zero extra sleep.
    TickNow,
    /// Returned too fast (DPMS/lock/occluded/RDP 0 µs return): wait interruptibly on `ctrl_event`.
    SleepFloor { remaining_ms: u32 },
}

/// Evaluates whether a `WaitForVBlank()` return observed genuine vsync spacing or must sleep the
/// remaining refresh period in `WaitForSingleObject(ctrl_event, remaining_ms)`.
pub(crate) fn evaluate_period_floor(
    last_tick_qpc: Option<i64>,
    call_start_qpc: i64,
    call_end_qpc: i64,
    qpc_freq: i64,
    period_us: u64,
) -> PeriodFloorAction {
    let clamped_period = if (MIN_VALID_PERIOD_US..=MAX_VALID_PERIOD_US).contains(&period_us) {
        period_us
    } else {
        FALLBACK_PERIOD_US
    };
    let (elapsed_us, floor_us) = match last_tick_qpc {
        Some(prev) => (
            qpc_elapsed_us(prev, call_end_qpc, qpc_freq).unwrap_or(0),
            (clamped_period * 3) / 4,
        ),
        None => (
            qpc_elapsed_us(call_start_qpc, call_end_qpc, qpc_freq).unwrap_or(0),
            FIRST_TICK_FAST_RETURN_US.min(clamped_period / 4),
        ),
    };
    if elapsed_us >= floor_us {
        PeriodFloorAction::TickNow
    } else {
        let remaining_us = clamped_period.saturating_sub(elapsed_us);
        let remaining_ms =
            remaining_us.div_ceil(1_000).clamp(1, u64::from(MAX_FLOOR_SLEEP_MS)) as u32;
        PeriodFloorAction::SleepFloor { remaining_ms }
    }
}

/// Selects the best enumerated DXGI output index from `(monitor, attached_to_desktop)` pairs for
/// `target`, matching the exact `HMONITOR` first (preferring `AttachedToDesktop == true`).
pub(crate) fn select_output_index(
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
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RebindReason {
    Initial,
    MonitorChanged,
    DisplayChangeEpoch,
    FactoryStale,
    DxgiError,
}

/// Decision returned by [`OutputBindingState::prepare_wait`].
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BindAction {
    UseExisting,
    Rebind(RebindReason),
}

/// Classification of one `IDXGIOutput::WaitForVBlank()` `HRESULT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DxgiWaitOutcome {
    VblankTick,
    Timeout,
    ErrorRebind,
}

/// Classifies a raw `HRESULT` from `IDXGIOutput::WaitForVBlank()`.
#[inline]
pub(crate) const fn classify_dxgi_vblank_hresult(hr: i32) -> DxgiWaitOutcome {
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
pub(crate) struct OutputBindingState {
    bound: bool,
    bound_monitor: MonitorKey,
    bound_epoch: u64,
    dirty_reason: Option<RebindReason>,
}

impl OutputBindingState {
    pub(crate) const fn new() -> Self {
        Self {
            bound: false,
            bound_monitor: MonitorKey::PRIMARY,
            bound_epoch: 0,
            dirty_reason: None,
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) const fn is_bound(&self) -> bool {
        self.bound
    }

    #[cfg(test)]
    #[inline]
    pub(crate) const fn bound_monitor(&self) -> MonitorKey {
        self.bound_monitor
    }

    #[cfg(test)]
    #[inline]
    pub(crate) const fn bound_epoch(&self) -> u64 {
        self.bound_epoch
    }

    pub(crate) const fn prepare_wait(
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

    pub(crate) fn mark_bound(&mut self, monitor: MonitorKey, display_epoch: u64) {
        self.bound = true;
        self.bound_monitor = monitor;
        self.bound_epoch = display_epoch;
        self.dirty_reason = None;
    }

    pub(crate) fn mark_unbound(&mut self, reason: RebindReason) {
        self.bound = false;
        self.dirty_reason = Some(reason);
    }

    pub(crate) fn on_wait_hresult(&mut self, hr: i32) -> DxgiWaitOutcome {
        let outcome = classify_dxgi_vblank_hresult(hr);
        if outcome == DxgiWaitOutcome::ErrorRebind {
            self.mark_unbound(RebindReason::DxgiError);
        }
        outcome
    }

    pub(crate) fn on_park(&mut self) {
        self.bound = false;
        self.dirty_reason = Some(RebindReason::Initial);
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_OUTPUT_DESC, IDXGIFactory1, IDXGIOutput,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, MONITOR_DEFAULTTONEAREST,
        MonitorFromWindow,
    };
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForSingleObject,
    };

    use super::super::compositor_clock::{
        COMPOSITOR_WAIT_TIMEOUT_MS, ClockBackend, ClockCounters, ClockWaitResult, HubInner,
        run_clock_loop,
    };
    use super::{
        BindAction, DxgiWaitOutcome, MAX_VALID_HZ, MIN_QPC_FREQ, MIN_VALID_HZ, MonitorKey,
        OutputBindingState, PeriodFloorAction, RebindReason, dwm_period_us_from_raw,
        evaluate_period_floor, resolve_period_floor_us, select_output_index,
    };
    use crate::runtime::Waker;

    const MAX_CACHED_HUBS: usize = 8;
    static DISPLAY_EPOCH: AtomicU64 = AtomicU64::new(0);

    #[allow(unsafe_code)]
    pub(crate) fn monitor_key_for_hwnd(hwnd: HWND) -> MonitorKey {
        if hwnd.is_null() {
            return MonitorKey::PRIMARY;
        }
        // SAFETY: `MonitorFromWindow` is a read-only Win32 query returning the nearest monitor.
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        MonitorKey::from_raw(hmon as usize)
    }

    pub(crate) fn monitor_key_for_window(window: &winit::window::Window) -> MonitorKey {
        super::super::hwnd(window).map_or(MonitorKey::PRIMARY, monitor_key_for_hwnd)
    }

    #[allow(unsafe_code)]
    fn query_qpc() -> Option<i64> {
        let mut qpc = 0i64;
        // SAFETY: plain out-parameter for `QueryPerformanceCounter`.
        (unsafe { QueryPerformanceCounter(&mut qpc) } != 0).then_some(qpc)
    }

    #[allow(unsafe_code)]
    fn query_qpc_freq() -> Option<i64> {
        let mut freq = 0i64;
        // SAFETY: plain out-parameter for `QueryPerformanceFrequency`.
        (unsafe { QueryPerformanceFrequency(&mut freq) } != 0
            && (MIN_QPC_FREQ..=super::MAX_QPC_FREQ).contains(&freq))
        .then_some(freq)
    }

    #[allow(unsafe_code)]
    fn query_dwm_period_us(qpc_freq: Option<i64>) -> Option<u64> {
        // SAFETY: plain out-parameter with `cbSize` set; `hwnd` must be NULL on Windows 8.1+.
        unsafe {
            let mut t: DWM_TIMING_INFO = std::mem::zeroed();
            t.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
            (DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut t) >= 0)
                .then(|| {
                    dwm_period_us_from_raw(
                        qpc_freq.unwrap_or(0),
                        t.qpcRefreshPeriod,
                        t.rateRefresh.uiNumerator,
                        t.rateRefresh.uiDenominator,
                    )
                })
                .flatten()
        }
    }

    #[allow(unsafe_code)]
    fn query_output_hz(device_name: &[u16; 32]) -> Option<u32> {
        if !device_name.contains(&0) {
            return None;
        }
        // SAFETY: `device_name` is NUL-terminated UTF-16 from `DXGI_OUTPUT_DESC::DeviceName`;
        // `devmode` is zeroed with `dmSize` initialized.
        unsafe {
            let mut devmode: DEVMODEW = std::mem::zeroed();
            devmode.dmSize = size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(device_name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut devmode) != 0
            {
                let hz = devmode.dmDisplayFrequency;
                (MIN_VALID_HZ..=MAX_VALID_HZ).contains(&hz).then_some(hz)
            } else {
                None
            }
        }
    }

    struct BoundDxgiOutput {
        factory: IDXGIFactory1,
        output: IDXGIOutput,
        output_hz: Option<u32>,
    }

    #[allow(unsafe_code)]
    fn bind_dxgi_output(target: MonitorKey) -> Option<BoundDxgiOutput> {
        // SAFETY: creates a DXGI 1.1 factory for adapter/output enumeration.
        let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
        let mut outputs: Vec<(IDXGIOutput, DXGI_OUTPUT_DESC)> = Vec::new();
        let mut candidates: Vec<(MonitorKey, bool)> = Vec::new();
        for adapter_idx in 0u32.. {
            // SAFETY: `factory` is a live `IDXGIFactory1`; out-of-range returns `DXGI_ERROR_NOT_FOUND`.
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(adapter_idx) }) else {
                break;
            };
            for output_idx in 0u32.. {
                // SAFETY: `adapter` is a live `IDXGIAdapter1`; out-of-range returns `DXGI_ERROR_NOT_FOUND`.
                let Ok(output) = (unsafe { adapter.EnumOutputs(output_idx) }) else {
                    break;
                };
                // SAFETY: `output` is a live `IDXGIOutput`.
                if let Ok(desc) = unsafe { output.GetDesc() } {
                    candidates.push((
                        MonitorKey::from_raw(desc.Monitor.0 as usize),
                        desc.AttachedToDesktop.as_bool(),
                    ));
                    outputs.push((output, desc));
                }
            }
        }
        let idx = select_output_index(&candidates, target)?;
        let (output, desc) = outputs.swap_remove(idx);
        let output_hz = query_output_hz(&desc.DeviceName);
        Some(BoundDxgiOutput { factory, output, output_hz })
    }

    struct WorkerState {
        binding: OutputBindingState,
        bound: Option<BoundDxgiOutput>,
        last_tick_qpc: Option<i64>,
    }

    struct Win10VblankBackend {
        ctrl_event: HANDLE,
        target_monitor: MonitorKey,
        worker: Mutex<WorkerState>,
    }

    // SAFETY: `ctrl_event` is an owned Win32 manual-reset event kernel handle safe to signal,
    // reset, and wait on concurrently; `worker` is guarded by a `Mutex` holding `Send + Sync` COM types.
    #[allow(unsafe_code)]
    unsafe impl Send for Win10VblankBackend {}
    #[allow(unsafe_code)]
    unsafe impl Sync for Win10VblankBackend {}

    impl Win10VblankBackend {
        #[allow(unsafe_code)]
        fn new(target_monitor: MonitorKey) -> Option<Self> {
            // SAFETY: creates an unnamed manual-reset Win32 event initially unsignaled.
            let ctrl_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if ctrl_event.is_null() {
                return None;
            }
            Some(Self {
                ctrl_event,
                target_monitor,
                worker: Mutex::new(WorkerState {
                    binding: OutputBindingState::new(),
                    bound: None,
                    last_tick_qpc: None,
                }),
            })
        }

        #[allow(unsafe_code)]
        fn is_control_signaled(&self) -> bool {
            // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
            unsafe { WaitForSingleObject(self.ctrl_event, 0) == WAIT_OBJECT_0 }
        }
    }

    impl Drop for Win10VblankBackend {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if !self.ctrl_event.is_null() {
                // SAFETY: `ctrl_event` is uniquely owned by `self` and closed once on drop.
                unsafe { CloseHandle(self.ctrl_event) };
            }
        }
    }

    impl ClockBackend for Win10VblankBackend {
        #[allow(unsafe_code)]
        fn reset_control(&self) {
            // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
            unsafe { ResetEvent(self.ctrl_event) };
        }

        #[allow(unsafe_code)]
        fn signal_control(&self) {
            // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
            unsafe { SetEvent(self.ctrl_event) };
        }

        #[allow(unsafe_code)]
        fn wait_control_infinite(&self) {
            {
                let mut ws = crate::sync::lock_unpoisoned(&self.worker);
                ws.bound = None;
                ws.last_tick_qpc = None;
                ws.binding.on_park();
            }
            // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
            unsafe { WaitForSingleObject(self.ctrl_event, INFINITE) };
        }

        #[allow(unsafe_code)]
        fn wait_compositor_clock(&self, _timeout_ms: u32) -> ClockWaitResult {
            let mut ws = crate::sync::lock_unpoisoned(&self.worker);
            let epoch = DISPLAY_EPOCH.load(Ordering::Acquire);
            let factory_current = ws
                .bound
                .as_ref()
                // SAFETY: `factory` is a live `IDXGIFactory1` owned by `ws.bound`.
                .is_some_and(|b| unsafe { b.factory.IsCurrent() }.as_bool());
            if let BindAction::Rebind(_) =
                ws.binding
                    .prepare_wait(self.target_monitor, epoch, factory_current)
            {
                ws.bound = None;
                ws.last_tick_qpc = None;
                let Some(bound) = bind_dxgi_output(self.target_monitor) else {
                    ws.binding.mark_unbound(RebindReason::DxgiError);
                    return ClockWaitResult::Error;
                };
                ws.bound = Some(bound);
                ws.binding.mark_bound(self.target_monitor, epoch);
            }
            if self.is_control_signaled() {
                return ClockWaitResult::ControlSignaled;
            }
            let Some(bound) = ws.bound.as_ref() else {
                ws.binding.mark_unbound(RebindReason::Initial);
                return ClockWaitResult::Error;
            };
            let output_hz = bound.output_hz;
            let qpc_freq = query_qpc_freq();
            let call_start_qpc = query_qpc().unwrap_or(0);
            // SAFETY: `bound.output` is a live `IDXGIOutput` owned by `ws.bound`.
            let wait_res = unsafe { bound.output.WaitForVBlank() };
            let call_end_qpc = query_qpc().unwrap_or(call_start_qpc);

            match wait_res {
                Ok(()) => {
                    let period_us = resolve_period_floor_us(output_hz, query_dwm_period_us(qpc_freq));
                    match evaluate_period_floor(
                        ws.last_tick_qpc,
                        call_start_qpc,
                        call_end_qpc,
                        qpc_freq.unwrap_or(0),
                        period_us,
                    ) {
                        PeriodFloorAction::TickNow => {
                            if self.is_control_signaled() {
                                return ClockWaitResult::ControlSignaled;
                            }
                            ws.last_tick_qpc = Some(call_end_qpc);
                            ClockWaitResult::VblankTick
                        }
                        PeriodFloorAction::SleepFloor { remaining_ms } => {
                            // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by
                            // `self`; wakes immediately on unsubscribe or `WM_DISPLAYCHANGE`.
                            let wait = unsafe { WaitForSingleObject(self.ctrl_event, remaining_ms) };
                            if wait == WAIT_OBJECT_0 {
                                ClockWaitResult::ControlSignaled
                            } else if wait == WAIT_TIMEOUT {
                                ws.last_tick_qpc = Some(query_qpc().unwrap_or(call_end_qpc));
                                ClockWaitResult::VblankTick
                            } else {
                                ws.last_tick_qpc = None;
                                ClockWaitResult::Error
                            }
                        }
                    }
                }
                Err(err) => {
                    ws.last_tick_qpc = None;
                    match ws.binding.on_wait_hresult(err.code().0) {
                        DxgiWaitOutcome::Timeout => ClockWaitResult::Timeout,
                        DxgiWaitOutcome::ErrorRebind => {
                            ws.bound = None;
                            ClockWaitResult::Error
                        }
                        DxgiWaitOutcome::VblankTick => ClockWaitResult::VblankTick,
                    }
                }
            }
        }

        #[allow(unsafe_code)]
        fn backoff_after_error(&self, timeout_ms: u32) {
            // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
            unsafe { WaitForSingleObject(self.ctrl_event, timeout_ms) };
        }
    }

    type HubMap = HashMap<MonitorKey, Arc<HubInner<Win10VblankBackend>>>;
    static VBLANK_HUBS: OnceLock<Mutex<HubMap>> = OnceLock::new();

    fn hubs_map() -> &'static Mutex<HubMap> {
        VBLANK_HUBS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn spawn_monitor_hub(monitor: MonitorKey) -> Option<Arc<HubInner<Win10VblankBackend>>> {
        let backend = Win10VblankBackend::new(monitor)?;
        let inner = HubInner::new(backend);
        let worker_inner = Arc::clone(&inner);
        std::thread::Builder::new()
            .name("rune-dxgi-vblank".into())
            .spawn(move || run_clock_loop(worker_inner, COMPOSITOR_WAIT_TIMEOUT_MS))
            .ok()?;
        Some(inner)
    }

    /// Active subscription to a per-`HMONITOR` Windows 10 DXGI vblank fallback worker.
    pub(crate) struct VblankSubscription {
        hub: Arc<HubInner<Win10VblankBackend>>,
        id: u64,
    }

    impl Drop for VblankSubscription {
        fn drop(&mut self) {
            self.hub.unsubscribe(self.id);
        }
    }

    /// Subscribes `wake` to the Windows 10 per-`HMONITOR` DXGI vblank clock, lazily spawning its
    /// worker thread on the first active subscription for `monitor`.
    pub(crate) fn subscribe(monitor: MonitorKey, wake: Waker) -> Option<VblankSubscription> {
        let mut map = crate::sync::lock_unpoisoned(hubs_map());
        if let Some(existing) = map.get(&monitor).cloned()
            && let Some(id) = existing.try_subscribe(Arc::clone(&wake))
        {
            return Some(VblankSubscription { hub: existing, id });
        }
        if map.len() >= MAX_CACHED_HUBS {
            map.retain(|&key, hub| key == monitor || !hub.try_shutdown_if_empty());
        }
        let hub = spawn_monitor_hub(monitor)?;
        let id = hub.try_subscribe(wake)?;
        map.insert(monitor, Arc::clone(&hub));
        Some(VblankSubscription { hub, id })
    }

    /// Reads the current vblank counters for `monitor` without creating any thread or DXGI factory.
    pub(crate) fn counters(monitor: MonitorKey) -> ClockCounters {
        let Some(map_mutex) = VBLANK_HUBS.get() else {
            return ClockCounters::default();
        };
        let map = crate::sync::lock_unpoisoned(map_mutex);
        map.get(&monitor)
            .map_or_else(ClockCounters::default, |hub| hub.counters())
    }

    /// Bumps the display-topology epoch and wakes active Win10 vblank workers so they immediately
    /// re-enumerate `IDXGIFactory1` and re-bind `IDXGIOutput` (leaving parked workers asleep).
    pub(crate) fn notify_display_change() {
        DISPLAY_EPOCH.fetch_add(1, Ordering::Release);
        let Some(map_mutex) = VBLANK_HUBS.get() else {
            return;
        };
        let map = crate::sync::lock_unpoisoned(map_mutex);
        for hub in map.values() {
            hub.signal_if_active();
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::{
    VblankSubscription, counters, monitor_key_for_window, notify_display_change, subscribe,
};

#[cfg(test)]
#[path = "vblank_clock_tests.rs"]
mod tests;

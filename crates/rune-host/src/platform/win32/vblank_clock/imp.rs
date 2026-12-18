//! Live Windows 10 DXGI `IDXGIFactory1` / `IDXGIOutput::WaitForVBlank` worker implementation.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::fx::FxHashMap;
use rune_gpu::win_com::{
    CreateDXGIFactory1, DXGI_OUTPUT_DESC, IDXGIFactory1, IDXGIOutput,
};
use rune_win32::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0, WAIT_TIMEOUT};
use rune_win32::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
use rune_win32::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, MONITOR_DEFAULTTONEAREST,
    MonitorFromWindow,
};
use rune_win32::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use rune_win32::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

use super::super::compositor_clock::{
    COMPOSITOR_WAIT_TIMEOUT_MS, ClockBackend, ClockCounters, ClockWaitResult, HubInner,
    run_clock_loop,
};
use super::{
    BindAction, DoneSignal, DxgiWaitOutcome, MAX_VALID_HZ, MIN_QPC_FREQ, MIN_VALID_HZ, MonitorKey,
    OutputBindingState, PeriodFloorAction, ProbeCore, ProbeResult, RebindReason,
    cap_sleep_to_timeout_budget, classify_dxgi_vblank_hresult, dwm_period_us_from_raw,
    evaluate_period_floor, evaluate_timeout_backoff_ms, resolve_period_floor_us, run_probe_helper,
    select_output_index,
};
use crate::runtime::Waker;

const MAX_CACHED_HUBS: usize = 8;
static DISPLAY_EPOCH: AtomicU64 = AtomicU64::new(0);

#[allow(unsafe_code)]
#[doc(hidden)] pub fn monitor_key_for_hwnd(hwnd: HWND) -> MonitorKey {
    if hwnd.is_null() {
        return MonitorKey::PRIMARY;
    }
    // SAFETY: `MonitorFromWindow` is a read-only Win32 query returning the nearest monitor.
    MonitorKey::from_raw(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) } as usize)
}

#[doc(hidden)] pub fn monitor_key_for_window(window: &winit::window::Window) -> MonitorKey {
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
    // SAFETY: `device_name` is NUL-terminated UTF-16 from `DXGI_OUTPUT_DESC::DeviceName`.
    unsafe {
        let mut devmode: DEVMODEW = std::mem::zeroed();
        devmode.dmSize = size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(device_name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut devmode) != 0 {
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

struct HelperDxgiState {
    binding: OutputBindingState,
    bound: Option<BoundDxgiOutput>,
}

#[allow(unsafe_code)]
fn bind_dxgi_output(target: MonitorKey) -> Option<BoundDxgiOutput> {
    // SAFETY: creates a DXGI 1.1 factory for adapter/output enumeration.
    let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
    let mut outputs: Vec<(IDXGIOutput, DXGI_OUTPUT_DESC)> = Vec::new();
    let mut candidates: Vec<(MonitorKey, bool)> = Vec::new();
    for adapter_idx in 0u32.. {
        // SAFETY: `factory` is a live `IDXGIFactory1`.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(adapter_idx) }) else {
            break;
        };
        for output_idx in 0u32.. {
            // SAFETY: `adapter` is a live `IDXGIAdapter1`.
            let Ok(output) = (unsafe { adapter.EnumOutputs(output_idx) }) else {
                break;
            };
            // SAFETY: `output` is a live `IDXGIOutput`.
            if let Ok(desc) = unsafe { output.GetDesc() } {
                candidates.push((
                    MonitorKey::from_raw(desc.Monitor as usize),
                    desc.AttachedToDesktop != 0,
                ));
                outputs.push((output, desc));
            }
        }
    }
    let idx = select_output_index(&candidates, target)?;
    let (output, desc) = outputs.swap_remove(idx);
    let output_hz = query_output_hz(&desc.DeviceName);
    Some(BoundDxgiOutput {
        factory,
        output,
        output_hz,
    })
}

#[doc(hidden)] pub struct OwnedEvent(HANDLE);

// SAFETY: Win32 manual-reset event handles are thread-safe kernel objects.
#[allow(unsafe_code)]
unsafe impl Send for OwnedEvent {}
#[allow(unsafe_code)]
unsafe impl Sync for OwnedEvent {}

impl OwnedEvent {
    #[allow(unsafe_code)]
    fn new_manual_reset() -> Option<Self> {
        // SAFETY: creates an unnamed manual-reset Win32 event initially unsignaled.
        let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        (!h.is_null()).then_some(Self(h))
    }

    #[allow(unsafe_code)]
    fn reset(&self) {
        // SAFETY: `self.0` is a valid live Win32 event handle owned by `self`.
        unsafe { ResetEvent(self.0) };
    }

    #[allow(unsafe_code)]
    fn set(&self) {
        // SAFETY: `self.0` is a valid live Win32 event handle owned by `self`.
        unsafe { SetEvent(self.0) };
    }
}

impl Drop for OwnedEvent {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.0` is closed once when the last owner drops.
        unsafe { CloseHandle(self.0) };
    }
}

#[doc(hidden)] pub struct Win32DoneSignal(Arc<OwnedEvent>);

impl DoneSignal for Win32DoneSignal {
    fn signal_done(&self) {
        self.0.set();
    }
}

#[doc(hidden)] pub struct Win10VblankBackend {
    ctrl_event: OwnedEvent,
    done_event: Arc<OwnedEvent>,
    probe: Arc<ProbeCore<Win32DoneSignal>>,
    last_tick_qpc: Mutex<Option<i64>>,
}

impl Win10VblankBackend {
    #[allow(unsafe_code)]
    fn new(target_monitor: MonitorKey) -> Option<Self> {
        let ctrl_event = OwnedEvent::new_manual_reset()?;
        let done_event = Arc::new(OwnedEvent::new_manual_reset()?);
        let probe = ProbeCore::new(Win32DoneSignal(Arc::clone(&done_event)));
        let helper_probe = Arc::clone(&probe);
        let state = HelperDxgiState {
            binding: OutputBindingState::new(),
            bound: None,
        };
        std::thread::Builder::new()
            .name("rune-dxgi-probe".into())
            .spawn(move || {
                run_probe_helper(
                    helper_probe,
                    state,
                    move |st, epoch| {
                        let factory_current = st
                            .bound
                            .as_ref()
                            // SAFETY: `factory` is a live `IDXGIFactory1`.
                            .is_some_and(|b| unsafe { b.factory.IsCurrent() });
                        if let BindAction::Rebind(_) =
                            st.binding
                                .prepare_wait(target_monitor, epoch, factory_current)
                        {
                            st.bound = None;
                            let Some(fresh) = bind_dxgi_output(target_monitor) else {
                                st.binding.mark_unbound(RebindReason::DxgiError);
                                return ProbeResult::BindFailed;
                            };
                            st.bound = Some(fresh);
                            st.binding.mark_bound(target_monitor, epoch);
                        }
                        let Some(active) = st.bound.as_ref() else {
                            st.binding.mark_unbound(RebindReason::Initial);
                            return ProbeResult::BindFailed;
                        };
                        let output_hz = active.output_hz;
                        let call_start_qpc = query_qpc().unwrap_or(0);
                        // SAFETY: `active.output` is a live `IDXGIOutput`.
                        let wait_res = unsafe { active.output.WaitForVBlank() };
                        let call_end_qpc = query_qpc().unwrap_or(call_start_qpc);
                        let hr = match wait_res {
                            Ok(()) => 0,
                            Err(err) => err.0,
                        };
                        if st.binding.on_wait_hresult(hr) == DxgiWaitOutcome::ErrorRebind {
                            st.bound = None;
                        }
                        ProbeResult::Completed {
                            hr,
                            call_start_qpc,
                            call_end_qpc,
                            output_hz,
                        }
                    },
                    |st| {
                        st.bound = None;
                        st.binding.on_park();
                    },
                );
            })
            .ok()?;
        Some(Self {
            ctrl_event,
            done_event,
            probe,
            last_tick_qpc: Mutex::new(None),
        })
    }

    #[allow(unsafe_code)]
    fn is_control_signaled(&self) -> bool {
        // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
        unsafe { WaitForSingleObject(self.ctrl_event.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for Win10VblankBackend {
    fn drop(&mut self) {
        self.probe.shutdown();
    }
}

impl ClockBackend for Win10VblankBackend {
    fn reset_control(&self) {
        self.ctrl_event.reset();
    }

    fn signal_control(&self) {
        self.ctrl_event.set();
    }

    #[allow(unsafe_code)]
    fn wait_control_infinite(&self) {
        *crate::sync::lock_unpoisoned(&self.last_tick_qpc) = None;
        self.probe.request_release();
        // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
        unsafe { WaitForSingleObject(self.ctrl_event.0, INFINITE) };
    }

    #[allow(unsafe_code)]
    fn wait_compositor_clock(&self, timeout_ms: u32) -> ClockWaitResult {
        if self.is_control_signaled() {
            return ClockWaitResult::ControlSignaled;
        }
        let wait_started = crate::time::now();
        let epoch = DISPLAY_EPOCH.load(Ordering::Acquire);
        self.probe
            .start_or_reuse_request(epoch, || self.done_event.reset());
        let handles = [self.ctrl_event.0, self.done_event.0];
        // SAFETY: `handles` holds two live Win32 event handles owned by `self`.
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) };
        let mut last_tick = crate::sync::lock_unpoisoned(&self.last_tick_qpc);
        if wait == WAIT_OBJECT_0 {
            return ClockWaitResult::ControlSignaled;
        }
        if wait == WAIT_TIMEOUT {
            *last_tick = None;
            return ClockWaitResult::Timeout;
        }
        if wait != WAIT_OBJECT_0 + 1 {
            *last_tick = None;
            return ClockWaitResult::Error;
        }
        let Some(probe_res) = self.probe.take_ready() else {
            return ClockWaitResult::ControlSignaled;
        };
        match probe_res {
            ProbeResult::BindFailed => {
                *last_tick = None;
                ClockWaitResult::Error
            }
            ProbeResult::Completed {
                hr,
                call_start_qpc,
                call_end_qpc,
                output_hz,
            } => {
                let qpc_freq = query_qpc_freq();
                let period_us = resolve_period_floor_us(output_hz, query_dwm_period_us(qpc_freq));
                match classify_dxgi_vblank_hresult(hr) {
                    DxgiWaitOutcome::VblankTick => match evaluate_period_floor(
                        *last_tick,
                        call_start_qpc,
                        call_end_qpc,
                        qpc_freq.unwrap_or(0),
                        period_us,
                    ) {
                        PeriodFloorAction::TickNow => {
                            if self.is_control_signaled() {
                                return ClockWaitResult::ControlSignaled;
                            }
                            *last_tick = Some(call_end_qpc);
                            ClockWaitResult::VblankTick
                        }
                        PeriodFloorAction::SleepFloor { remaining_ms } => {
                            let elapsed_ms = crate::time::now()
                                .saturating_duration_since(wait_started)
                                .as_millis() as u64;
                            let sleep_ms =
                                cap_sleep_to_timeout_budget(remaining_ms, elapsed_ms, timeout_ms);
                            if sleep_ms == 0 {
                                if self.is_control_signaled() {
                                    return ClockWaitResult::ControlSignaled;
                                }
                                *last_tick = Some(query_qpc().unwrap_or(call_end_qpc));
                                return ClockWaitResult::VblankTick;
                            }
                            // SAFETY: `ctrl_event` is a valid live Win32 event handle.
                            let w = unsafe { WaitForSingleObject(self.ctrl_event.0, sleep_ms) };
                            if w == WAIT_OBJECT_0 {
                                ClockWaitResult::ControlSignaled
                            } else if w == WAIT_TIMEOUT {
                                *last_tick = Some(query_qpc().unwrap_or(call_end_qpc));
                                ClockWaitResult::VblankTick
                            } else {
                                *last_tick = None;
                                ClockWaitResult::Error
                            }
                        }
                    },
                    DxgiWaitOutcome::Timeout => {
                        *last_tick = None;
                        if let Some(backoff_ms) = evaluate_timeout_backoff_ms(
                            call_start_qpc,
                            call_end_qpc,
                            qpc_freq.unwrap_or(0),
                            period_us,
                        ) {
                            let elapsed_ms = crate::time::now()
                                .saturating_duration_since(wait_started)
                                .as_millis() as u64;
                            let sleep_ms =
                                cap_sleep_to_timeout_budget(backoff_ms, elapsed_ms, timeout_ms);
                            // SAFETY: `ctrl_event` is a valid live Win32 event handle.
                            if sleep_ms > 0
                                && unsafe { WaitForSingleObject(self.ctrl_event.0, sleep_ms) }
                                    == WAIT_OBJECT_0
                            {
                                return ClockWaitResult::ControlSignaled;
                            }
                        }
                        ClockWaitResult::Timeout
                    }
                    DxgiWaitOutcome::ErrorRebind => {
                        *last_tick = None;
                        ClockWaitResult::Error
                    }
                }
            }
        }
    }

    #[allow(unsafe_code)]
    fn backoff_after_error(&self, timeout_ms: u32) {
        // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
        unsafe { WaitForSingleObject(self.ctrl_event.0, timeout_ms) };
    }
}

type HubMap = FxHashMap<MonitorKey, Arc<HubInner<Win10VblankBackend>>>;
static VBLANK_HUBS: OnceLock<Mutex<HubMap>> = OnceLock::new();

fn hubs_map() -> &'static Mutex<HubMap> {
    VBLANK_HUBS.get_or_init(|| Mutex::new(FxHashMap::default()))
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
#[doc(hidden)] pub struct VblankSubscription {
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
#[doc(hidden)] pub fn subscribe(monitor: MonitorKey, wake: Waker) -> Option<VblankSubscription> {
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
#[doc(hidden)] pub fn counters(monitor: MonitorKey) -> ClockCounters {
    let Some(map_mutex) = VBLANK_HUBS.get() else {
        return ClockCounters::default();
    };
    let map = crate::sync::lock_unpoisoned(map_mutex);
    map.get(&monitor)
        .map_or_else(ClockCounters::default, |hub| hub.counters())
}

/// Bumps the display-topology epoch and wakes active Win10 vblank workers so they immediately
/// re-enumerate `IDXGIFactory1` and re-bind `IDXGIOutput` (leaving parked workers asleep).
#[doc(hidden)] pub fn notify_display_change() {
    DISPLAY_EPOCH.fetch_add(1, Ordering::Release);
    let Some(map_mutex) = VBLANK_HUBS.get() else {
        return;
    };
    let map = crate::sync::lock_unpoisoned(map_mutex);
    for hub in map.values() {
        hub.signal_if_active();
    }
}
//! Dynamic `dcomp.dll` loader and process-wide zero-idle-wake `DCompositionWaitForCompositorClock`
//! thread for Windows 11 (build >= 22000).
//!
//! - On Windows 10 (`windows_build() < 22_000`) or when `DCompositionWaitForCompositorClock` is
//!   absent from System32 `dcomp.dll`, [`is_supported`] returns `false` and zero Win32 events or
//!   threads are ever allocated.
//! - On Windows 11, at most ONE process-wide `"rune-dcomp-clock"` thread is spawned lazily on the
//!   first active subscription.
//! - While `active_subscribers == 0`, the thread resets its manual-reset control event under the
//!   subscriber mutex, re-verifies `subscribers.is_empty()`, and blocks in
//!   `WaitForSingleObject(ctrl_event, INFINITE)` -> zero wakeups, zero DWM calls, zero CPU.
//! - While `active_subscribers > 0`, the thread waits in
//!   `DCompositionWaitForCompositorClock(1, &ctrl_event, COMPOSITOR_WAIT_TIMEOUT_MS)` (never
//!   `INFINITE`) and fans out subscriber wakers strictly outside the mutex lock inside
//!   `catch_unwind`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_win32::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
use rune_win32::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForSingleObject,
};

use crate::runtime::Waker;

/// First Windows 11 build exposing `DCompositionWaitForCompositorClock` in `dcomp.dll`.
#[doc(hidden)] pub const MIN_COMPOSITOR_CLOCK_BUILD: u32 = 22_000;

/// Bounded wait timeout passed to `DCompositionWaitForCompositorClock` (ms, strictly within
/// `40..=100 ms`, never `INFINITE`) so asleep, locked, RDP, or occluded desktops report
/// `WAIT_TIMEOUT` instead of wedging active redraws.
#[doc(hidden)] pub const COMPOSITOR_WAIT_TIMEOUT_MS: u32 = 50;

/// `DWORD STDAPICALLTYPE DCompositionWaitForCompositorClock(UINT count, const HANDLE* handles, DWORD timeoutInMs)`.
#[doc(hidden)] pub type WaitForCompositorClockFn = unsafe extern "system" fn(u32, *const HANDLE, u32) -> u32;

/// Pure Windows build gate for `DCompositionWaitForCompositorClock` (Windows 11 build >= 22000).
#[inline]
#[doc(hidden)] pub const fn build_supports_compositor_clock(build: Option<u32>) -> bool {
    matches!(build, Some(b) if b >= MIN_COMPOSITOR_CLOCK_BUILD)
}

/// Classified result of one `DCompositionWaitForCompositorClock(1, &ctrl_event, timeout_ms)` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ClockWaitResult {
    /// `WAIT_OBJECT_0`: control event signaled (subscriber parked to 0 or hub shutting down).
    ControlSignaled,
    /// `WAIT_OBJECT_0 + 1`: DWM compositor clock vblank fired.
    VblankTick,
    /// `WAIT_TIMEOUT`: compositor clock did not tick within `timeout_ms` (asleep/locked/RDP/occluded).
    Timeout,
    /// `WAIT_FAILED` or unexpected error status.
    Error,
}

/// Classifies the raw `DWORD` return code from `DCompositionWaitForCompositorClock(1, &ctrl_event, timeout_ms)`.
#[inline]
#[doc(hidden)] pub const fn classify_dcomp_wait_result(raw: u32) -> ClockWaitResult {
    if raw == WAIT_OBJECT_0 {
        ClockWaitResult::ControlSignaled
    } else if raw == WAIT_OBJECT_0 + 1 {
        ClockWaitResult::VblankTick
    } else if raw == WAIT_TIMEOUT {
        ClockWaitResult::Timeout
    } else {
        ClockWaitResult::Error
    }
}

/// Monotonic shared compositor-clock counters readable without waking or initializing the worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ClockCounters {
    #[doc(hidden)] pub tick_seq: u64,
    #[doc(hidden)] pub timeout_seq: u64,
    #[doc(hidden)] pub error_seq: u64,
}

#[allow(unsafe_code)]
fn resolve_wait_fn() -> Option<WaitForCompositorClockFn> {
    static WAIT_FN: OnceLock<Option<WaitForCompositorClockFn>> = OnceLock::new();
    *WAIT_FN.get_or_init(|| {
        if !build_supports_compositor_clock(super::dark_mode::windows_build()) {
            return None;
        }
        let module = super::load_system_dll("dcomp.dll");
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is a live System32 `dcomp.dll` `HMODULE` cached process-wide (never
        // passed to `FreeLibrary`). `DCompositionWaitForCompositorClock` is a standard Windows 11
        // `dcomp.dll` export with signature `unsafe extern "system" fn(u32, *const HANDLE, u32) -> u32`.
        unsafe {
            GetProcAddress(
                module,
                c"DCompositionWaitForCompositorClock".as_ptr().cast(),
            )
            .map(|proc_ptr| {
                std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    WaitForCompositorClockFn,
                >(proc_ptr)
            })
        }
    })
}

/// Returns which Windows pacing clock backend this OS build supports without creating any Win32
/// event, DXGI factory, or background thread.
///
/// - Windows 11 (`build >= 22_000`) with `DCompositionWaitForCompositorClock` returns
///   [`crate::window::Win32ClockKind::DcompCompositorClock`].
/// - Windows 10 (`build < 22_000`) or missing `dcomp.dll` export returns
///   [`crate::window::Win32ClockKind::DxgiVblankFallback`].
#[doc(hidden)] pub fn clock_kind() -> crate::window::Win32ClockKind {
    super::vblank_clock::select_backend_for_build(
        super::dark_mode::windows_build(),
        resolve_wait_fn().is_some(),
    )
}

/// Abstract wait/control seam so the shared subscriber hub and thread loop can be tested
/// deterministically without real DWM hardware.
#[doc(hidden)] pub trait ClockBackend: Send + Sync + 'static {
    fn reset_control(&self);
    fn signal_control(&self);
    fn wait_control_infinite(&self);
    fn wait_compositor_clock(&self, timeout_ms: u32) -> ClockWaitResult;
    fn backoff_after_error(&self, timeout_ms: u32);
}

#[cfg(any(test, feature = "test-hooks"))]
impl<B: ClockBackend + ?Sized> ClockBackend for std::sync::Arc<B> {
    fn reset_control(&self) {
        (**self).reset_control();
    }
    fn signal_control(&self) {
        (**self).signal_control();
    }
    fn wait_control_infinite(&self) {
        (**self).wait_control_infinite();
    }
    fn wait_compositor_clock(&self, timeout_ms: u32) -> ClockWaitResult {
        (**self).wait_compositor_clock(timeout_ms)
    }
    fn backoff_after_error(&self, timeout_ms: u32) {
        (**self).backoff_after_error(timeout_ms);
    }
}

#[doc(hidden)] pub struct Win32ClockBackend {
    ctrl_event: HANDLE,
    wait_fn: WaitForCompositorClockFn,
}

// SAFETY: `ctrl_event` is an owned Win32 manual-reset event kernel handle safe to signal, reset,
// and wait on concurrently from any thread; `wait_fn` is a process-wide static function pointer.
#[allow(unsafe_code)]
unsafe impl Send for Win32ClockBackend {}
// SAFETY: Win32 `SetEvent`, `ResetEvent`, `WaitForSingleObject`, and
// `DCompositionWaitForCompositorClock` are thread-safe kernel/DWM operations on `HANDLE`.
#[allow(unsafe_code)]
unsafe impl Sync for Win32ClockBackend {}

impl Win32ClockBackend {
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn new(wait_fn: WaitForCompositorClockFn) -> Option<Self> {
        // SAFETY: creates an unnamed manual-reset Win32 event initially unsignaled; null check
        // prevents invalid handle use.
        let ctrl_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if ctrl_event.is_null() {
            return None;
        }
        Some(Self {
            ctrl_event,
            wait_fn,
        })
    }
}

impl Drop for Win32ClockBackend {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.ctrl_event.is_null() {
            // SAFETY: `ctrl_event` is uniquely owned by `self` and closed once on drop.
            unsafe {
                CloseHandle(self.ctrl_event);
            }
        }
    }
}

impl ClockBackend for Win32ClockBackend {
    #[allow(unsafe_code)]
    fn reset_control(&self) {
        // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
        unsafe {
            ResetEvent(self.ctrl_event);
        }
    }

    #[allow(unsafe_code)]
    fn signal_control(&self) {
        // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
        unsafe {
            SetEvent(self.ctrl_event);
        }
    }

    #[allow(unsafe_code)]
    fn wait_control_infinite(&self) {
        // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
        unsafe {
            WaitForSingleObject(self.ctrl_event, INFINITE);
        }
    }

    #[allow(unsafe_code)]
    fn wait_compositor_clock(&self, timeout_ms: u32) -> ClockWaitResult {
        let handles = [self.ctrl_event];
        let started = crate::time::now();
        // SAFETY: `handles` is a 1-element array pointing to a valid live Win32 event handle owned
        // by `self` for the duration of this call; `wait_fn` is `DCompositionWaitForCompositorClock`.
        let raw = unsafe { (self.wait_fn)(1, handles.as_ptr(), timeout_ms) };
        let res = classify_dcomp_wait_result(raw);
        if res == ClockWaitResult::Timeout {
            let min_ms = u64::from(timeout_ms / 2).max(1);
            let elapsed_ms =
                crate::time::now().saturating_duration_since(started).as_millis() as u64;
            if elapsed_ms < min_ms {
                let remaining_ms =
                    u64::from(timeout_ms).saturating_sub(elapsed_ms).max(1) as u32;
                // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`.
                if unsafe { WaitForSingleObject(self.ctrl_event, remaining_ms) } == WAIT_OBJECT_0 {
                    return ClockWaitResult::ControlSignaled;
                }
            }
        }
        res
    }

    #[allow(unsafe_code)]
    fn backoff_after_error(&self, timeout_ms: u32) {
        // SAFETY: `ctrl_event` is a valid live Win32 event handle owned by `self`; wakes early if
        // all subscribers unsubscribe while preventing hot-spinning on persistent DComp errors.
        unsafe {
            WaitForSingleObject(self.ctrl_event, timeout_ms);
        }
    }
}

#[doc(hidden)] pub struct HubState {
    next_id: u64,
    #[doc(hidden)] pub subscribers: Vec<(u64, Waker)>,
    #[doc(hidden)] pub shutdown: bool,
}

#[doc(hidden)] pub struct HubInner<B: ClockBackend> {
    #[doc(hidden)] pub backend: B,
    #[doc(hidden)] pub tick_seq: AtomicU64,
    #[doc(hidden)] pub timeout_seq: AtomicU64,
    #[doc(hidden)] pub error_seq: AtomicU64,
    #[doc(hidden)] pub state: Mutex<HubState>,
}

impl<B: ClockBackend> HubInner<B> {
    #[doc(hidden)] pub fn new(backend: B) -> Arc<Self> {
        Arc::new(Self {
            backend,
            tick_seq: AtomicU64::new(0),
            timeout_seq: AtomicU64::new(0),
            error_seq: AtomicU64::new(0),
            state: Mutex::new(HubState {
                next_id: 1,
                subscribers: Vec::new(),
                shutdown: false,
            }),
        })
    }

    #[doc(hidden)] pub fn counters(&self) -> ClockCounters {
        ClockCounters {
            tick_seq: self.tick_seq.load(Ordering::Acquire),
            timeout_seq: self.timeout_seq.load(Ordering::Acquire),
            error_seq: self.error_seq.load(Ordering::Acquire),
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn subscribe(&self, wake: Waker) -> u64 {
        self.try_subscribe(wake).unwrap_or(0)
    }

    #[doc(hidden)] pub fn try_subscribe(&self, wake: Waker) -> Option<u64> {
        let mut state = crate::sync::lock_unpoisoned(&self.state);
        if state.shutdown {
            return None;
        }
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1).max(1);
        let was_empty = state.subscribers.is_empty();
        state.subscribers.push((id, wake));
        if was_empty {
            // Signal under the mutex so the worker's `reset_control() + is_empty()` check cannot
            // miss this 0 -> 1 transition and park forever.
            self.backend.signal_control();
        }
        Some(id)
    }

    #[doc(hidden)] pub fn unsubscribe(&self, id: u64) {
        let mut state = crate::sync::lock_unpoisoned(&self.state);
        if let Some(pos) = state.subscribers.iter().position(|(sid, _)| *sid == id) {
            state.subscribers.swap_remove(pos);
            if state.subscribers.is_empty() {
                // Signal under the mutex so an in-flight wait wakes on `WAIT_OBJECT_0` and parks
                // immediately at 0 CPU.
                self.backend.signal_control();
            }
        }
    }

    #[doc(hidden)] pub fn signal_if_active(&self) {
        let state = crate::sync::lock_unpoisoned(&self.state);
        if !state.shutdown && !state.subscribers.is_empty() {
            self.backend.signal_control();
        }
    }

    #[doc(hidden)] pub fn try_shutdown_if_empty(&self) -> bool {
        let mut state = crate::sync::lock_unpoisoned(&self.state);
        if !state.subscribers.is_empty() {
            return false;
        }
        state.shutdown = true;
        self.backend.signal_control();
        true
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn active_subscribers(&self) -> usize {
        crate::sync::lock_unpoisoned(&self.state).subscribers.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn shutdown(&self) {
        let mut state = crate::sync::lock_unpoisoned(&self.state);
        state.shutdown = true;
        state.subscribers.clear();
        self.backend.signal_control();
    }
}

fn fanout_wakers<B: ClockBackend>(inner: &HubInner<B>, scratch: &mut Vec<Waker>) {
    scratch.clear();
    {
        let state = crate::sync::lock_unpoisoned(&inner.state);
        if state.shutdown || state.subscribers.is_empty() {
            return;
        }
        scratch.extend(state.subscribers.iter().map(|(_, w)| Arc::clone(w)));
    }
    for wake in scratch.drain(..) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).is_err() {
            eprintln!("rune: compositor clock subscriber waker panicked");
        }
    }
}

#[doc(hidden)] pub fn run_clock_loop<B: ClockBackend>(inner: Arc<HubInner<B>>, timeout_ms: u32) {
    let mut wakers: Vec<Waker> = Vec::new();
    loop {
        let should_park = {
            let state = crate::sync::lock_unpoisoned(&inner.state);
            if state.shutdown {
                return;
            }
            // Reset manual-reset `ctrl_event` while holding `state`, then re-check
            // `subscribers.is_empty()` before unlocking so no 0 -> 1 or 1 -> 0 wake is lost.
            inner.backend.reset_control();
            state.subscribers.is_empty()
        };
        if should_park {
            inner.backend.wait_control_infinite();
            continue;
        }
        match inner.backend.wait_compositor_clock(timeout_ms) {
            ClockWaitResult::ControlSignaled => {}
            ClockWaitResult::VblankTick => {
                inner.tick_seq.fetch_add(1, Ordering::Release);
                fanout_wakers(&inner, &mut wakers);
            }
            ClockWaitResult::Timeout => {
                inner.timeout_seq.fetch_add(1, Ordering::Release);
                fanout_wakers(&inner, &mut wakers);
            }
            ClockWaitResult::Error => {
                inner.error_seq.fetch_add(1, Ordering::Release);
                fanout_wakers(&inner, &mut wakers);
                inner.backend.backoff_after_error(timeout_ms);
            }
        }
    }
}

static GLOBAL_HUB: OnceLock<Option<Arc<HubInner<Win32ClockBackend>>>> = OnceLock::new();

fn global_hub_lazy() -> Option<&'static Arc<HubInner<Win32ClockBackend>>> {
    let wait_fn = resolve_wait_fn()?;
    GLOBAL_HUB
        .get_or_init(|| {
            let backend = Win32ClockBackend::new(wait_fn)?;
            let inner = HubInner::new(backend);
            let worker_inner = Arc::clone(&inner);
            let spawned = std::thread::Builder::new()
                .name("rune-dcomp-clock".into())
                .spawn(move || run_clock_loop(worker_inner, COMPOSITOR_WAIT_TIMEOUT_MS));
            if spawned.is_err() {
                return None;
            }
            Some(inner)
        })
        .as_ref()
}

/// Active subscription to either the Win11 `DCompositionWaitForCompositorClock` thread or a
/// Win10 per-`HMONITOR` DXGI `WaitForVBlank` fallback thread.
///
/// Dropping this handle immediately unsubscribes; when the last subscriber drops, the backing
/// thread parks in `WaitForSingleObject(ctrl_event, INFINITE)` with zero idle wakeups.
#[doc(hidden)] pub struct ClockSubscription(ClockSubscriptionInner);

#[doc(hidden)] pub enum ClockSubscriptionInner {
    Dcomp { hub: Arc<HubInner<Win32ClockBackend>>, id: u64 },
    Vblank { _sub: super::vblank_clock::VblankSubscription },
}

impl Drop for ClockSubscription {
    fn drop(&mut self) {
        if let ClockSubscriptionInner::Dcomp { hub, id } = &self.0 {
            hub.unsubscribe(*id);
        }
    }
}

/// Subscribes `wake` to the selected Windows pacing clock (`DcompCompositorClock` on Win11 or
/// per-`HMONITOR` `DxgiVblankFallback` on Win10), lazily spawning the worker on first subscription.
#[doc(hidden)] pub fn subscribe_for_kind(
    kind: crate::window::Win32ClockKind,
    monitor: super::vblank_clock::MonitorKey,
    wake: Waker,
) -> Option<ClockSubscription> {
    match kind {
        crate::window::Win32ClockKind::DcompCompositorClock => {
            let hub = global_hub_lazy()?;
            let id = hub.try_subscribe(wake)?;
            Some(ClockSubscription(ClockSubscriptionInner::Dcomp {
                hub: Arc::clone(hub),
                id,
            }))
        }
        crate::window::Win32ClockKind::DxgiVblankFallback => {
            super::vblank_clock::subscribe(monitor, wake)
                .map(|_sub| ClockSubscription(ClockSubscriptionInner::Vblank { _sub }))
        }
        crate::window::Win32ClockKind::None => None,
    }
}

/// Reads the current counters for `(kind, monitor)` without spawning any thread, event, or DXGI
/// factory.
#[doc(hidden)] pub fn counters_for_kind(
    kind: crate::window::Win32ClockKind,
    monitor: super::vblank_clock::MonitorKey,
) -> ClockCounters {
    match kind {
        crate::window::Win32ClockKind::DcompCompositorClock => GLOBAL_HUB
            .get()
            .and_then(Option::as_ref)
            .map_or_else(ClockCounters::default, |hub| hub.counters()),
        crate::window::Win32ClockKind::DxgiVblankFallback => {
            super::vblank_clock::counters(monitor)
        }
        crate::window::Win32ClockKind::None => ClockCounters::default(),
    }
}

/// Notifies any active Win10 vblank workers of a `WM_DISPLAYCHANGE` topology change so they
/// re-enumerate `IDXGIFactory1` and re-bind `IDXGIOutput` (leaving parked workers asleep).
#[doc(hidden)] pub fn notify_display_change() {
    super::vblank_clock::notify_display_change();
}

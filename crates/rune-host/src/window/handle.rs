//! `WindowHandle`: a window's native reference that outlives any one host, and the requests
//! made through it before the host exists.

use super::*;

/// Level of non-focus-stealing user attention requested for a window via
/// [`WindowHandle::request_attention`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Attention {
    /// Bounded attention: bounces the macOS Dock icon once, flashes the Windows taskbar button
    /// twice (`FLASHW_TRAY`, leaving it lit until foreground), sets X11 urgency, or requests
    /// Wayland `xdg_activation_v1` attention. Equivalent to [`WindowHandle::flash(true)`](WindowHandle::flash).
    #[default]
    Informational,
    /// Persistent attention: bounces the macOS Dock icon continuously until the app becomes
    /// active, flashes the Windows taskbar button continuously until the window comes to the
    /// foreground (`FLASHW_TRAY | FLASHW_TIMERNOFG`), sets X11 urgency, or requests Wayland
    /// `xdg_activation_v1` attention.
    Critical,
}

#[doc(hidden)] pub type Request = Box<dyn FnOnce(usize) -> WakeEvent + Send>;

#[doc(hidden)] pub const MINIMIZED_UNKNOWN: u8 = 0;
#[doc(hidden)] pub const MINIMIZED_FALSE: u8 = 1;
#[doc(hidden)] pub const MINIMIZED_TRUE: u8 = 2;

#[doc(hidden)] pub const fn encode_minimized(state: Option<bool>) -> u8 {
    match state {
        None => MINIMIZED_UNKNOWN,
        Some(false) => MINIMIZED_FALSE,
        Some(true) => MINIMIZED_TRUE,
    }
}

#[doc(hidden)] pub const fn decode_minimized(raw: u8) -> Option<bool> {
    match raw {
        MINIMIZED_FALSE => Some(false),
        MINIMIZED_TRUE => Some(true),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct MinimizedFlags {
    #[doc(hidden)] pub closed: bool,
    #[doc(hidden)] pub shown: bool,
    #[doc(hidden)] pub non_winit: bool,
    #[doc(hidden)] pub panel: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MinimizedStrategy {
    /// Read the atomic cache directly without upgrading `Weak<Window>` (macOS off-main-thread).
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    CachedOnly,
    /// Query the live platform backend (Win32 HWND, macOS main thread, X11 on demand, or None).
    Live,
}

#[doc(hidden)] pub fn resolve_minimized_state(
    flags: MinimizedFlags,
    strategy: MinimizedStrategy,
    cache: &std::sync::atomic::AtomicU8,
    query_live: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    if flags.closed || !flags.shown || flags.non_winit {
        return None;
    }
    if flags.panel {
        return Some(false);
    }
    match strategy {
        MinimizedStrategy::CachedOnly => decode_minimized(cache.load(Ordering::Acquire)),
        MinimizedStrategy::Live => {
            let value = query_live();
            if let Some(minimized) = value {
                cache.store(encode_minimized(Some(minimized)), Ordering::Release);
            }
            value
        }
    }
}

#[derive(Default)]
#[doc(hidden)] pub struct NativeWindow {
    #[cfg(not(any(target_os = "ios", target_os = "android")))] #[doc(hidden)] pub window: Mutex<Weak<Window>>,
    #[doc(hidden)] pub number: AtomicU32,
    #[doc(hidden)] pub transient_outcome: std::sync::atomic::AtomicU8,
    #[doc(hidden)] pub visibility_fence: Mutex<transient::VisibilityFence>,
    #[cfg(target_os = "macos")] #[doc(hidden)] pub transient_parent: Mutex<Weak<NativeWindow>>,
    #[doc(hidden)] pub ready: AtomicBool,
    /// Whether the host currently considers this window shown (`Life::shown() && win.is_some()`).
    #[doc(hidden)] pub shown: AtomicBool,
    /// macOS: whether this window is backed by an adopted `NSPanel` (which cannot minimize).
    #[doc(hidden)] pub panel: AtomicBool,
    /// Cached minimized state for lock-free off-thread reads (macOS):
    /// `0` = unknown (`None`), `1` = not minimized (`Some(false)`), `2` = minimized (`Some(true)`).
    #[doc(hidden)] pub minimized: std::sync::atomic::AtomicU8,
    /// True when routed through `Route::Callback` (no `winit::window::Window` backs this handle).
    #[doc(hidden)] pub non_winit: AtomicBool,
    /// Logical scale bits published by non-winit hosts while shown (0 = unset/closed).
    #[doc(hidden)] pub scale_bits: std::sync::atomic::AtomicU64,
    #[doc(hidden)] pub non_winit_placement: Mutex<Option<(crate::windows::WindowPlacement, (f32, f32))>>,
    /// Pre-vanish placement (and macOS restorable state) captured before `Host::vanish` hides the window.
    #[doc(hidden)] pub vanished: Mutex<Option<frame::VanishSnapshot>>,
    /// Requested keep-awake state (`0` = unset, `1` = false, `2` = true).
    #[doc(hidden)] pub keep_awake: std::sync::atomic::AtomicU8,
    #[doc(hidden)] pub inhibit_shortcuts: std::sync::atomic::AtomicU8,
    /// Requested mobile system chrome (`0` = unset/default; bit 15 = seeded/set, bits 0..=12 = packed `SystemChrome`).
    #[doc(hidden)] pub system_chrome: std::sync::atomic::AtomicU16,
    /// Whether pointer hit-testing is disabled (`set_click_through`).
    #[doc(hidden)] pub click_through: AtomicBool,
    /// Monotonic generation with `desired` and last `committed` state for `set_click_through`.
    #[doc(hidden)] pub click_through_state: Mutex<requests::ClickThroughState>,
    /// Latest `set_collection_behavior` override (`None` = unset, `Some(None)` = restore default).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub collection_behavior: Mutex<Option<Option<usize>>>,
    /// Whether the window is concealed (`set_concealed`): invisible, click-through, still key.
    #[doc(hidden)] pub concealed: AtomicBool,
    /// Current window opacity XOR `1.0_f32.to_bits()` (`0` == `1.0`).
    #[doc(hidden)] pub opacity_xor: AtomicU32,
    #[cfg(target_os = "windows")] #[doc(hidden)] pub opacity_layered: AtomicBool,
    #[cfg(target_os = "windows")] #[doc(hidden)] pub no_activate: AtomicBool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub tool_window: AtomicBool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub skip_taskbar: AtomicBool,
    /// Raw Win32 `HWND` published on the UI thread for lock-free cross-thread `IsIconic` queries.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub hwnd: std::sync::atomic::AtomicIsize,
    /// Event-loop thread owning the live Win32 `HWND` so off-thread `set_click_through` queues a wake.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub owner_thread: Mutex<Option<std::thread::ThreadId>>,
    /// What the host's meter last published.
    #[doc(hidden)] pub stats: Arc<Mutex<SurfaceStats>>,
    #[doc(hidden)] pub residency: frame::ResidencyCell,
    #[doc(hidden)] pub route: Mutex<Route>,
    /// True once the window's host permanently finishes or fails to open; further requests drop.
    #[doc(hidden)] pub closed: AtomicBool,
    /// Why the window could not be opened or created, when known.
    #[doc(hidden)] pub failure: Mutex<Option<String>>,
    #[doc(hidden)] pub gpu_adapter_info: Mutex<Option<Arc<rune_gpu::AdapterInfo>>>,
    #[cfg(not(target_arch = "wasm32"))] #[doc(hidden)] pub updates: Mutex<updates::WindowUpdateRoute>,
}

impl NativeWindow {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn live_window(&self) -> Option<Arc<Window>> {
        let window = crate::sync::lock_unpoisoned(&self.window).upgrade();
        #[cfg(target_os = "windows")]
        let window = window.filter(|w| crate::platform::win32::is_live_window(w));
        window
    }

    #[doc(hidden)] pub fn query_minimized(&self) -> Option<bool> {
        let flags = MinimizedFlags {
            closed: self.closed.load(Ordering::Acquire),
            shown: self.shown.load(Ordering::Acquire),
            non_winit: self.non_winit.load(Ordering::Acquire),
            panel: self.panel.load(Ordering::Acquire),
        };
        #[cfg(target_os = "macos")]
        let strategy = if crate::platform::macos::is_main_thread() {
            MinimizedStrategy::Live
        } else {
            MinimizedStrategy::CachedOnly
        };
        #[cfg(not(target_os = "macos"))]
        let strategy = MinimizedStrategy::Live;
        resolve_minimized_state(flags, strategy, &self.minimized, || {
            self.query_live_minimized()
        })
    }

    fn query_live_minimized(&self) -> Option<bool> {
        #[cfg(target_os = "windows")]
        {
            crate::platform::win32::is_hwnd_minimized(self.hwnd.load(Ordering::Acquire))
        }
        #[cfg(target_os = "macos")]
        {
            // Only reached on the AppKit main thread (`MinimizedStrategy::Live`), so upgrading
            // and dropping `Arc<Window>` stays on the main thread and cannot deadlock `Drop`.
            let window = self.live_window()?;
            crate::platform::macos::is_minimized_on_main(&window)?
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        {
            self.live_window()?.is_minimized()
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))))]
        {
            None
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Clone)]
#[doc(hidden)] pub enum BoundSink {
    EventLoop(EventLoopProxy<WakeEvent>),
    #[cfg(any(test, feature = "test-hooks"))]
    Test(Arc<dyn Fn(WakeEvent) + Send + Sync>),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl BoundSink {
    #[doc(hidden)] pub fn send(&self, event: WakeEvent) { self.try_send(event); }
    #[doc(hidden)] pub fn try_send(&self, event: WakeEvent) -> bool {
        match self {
            Self::EventLoop(proxy) => proxy.send_event(event).is_ok(),
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Test(send) => { send(event); true }
        }
    }
}

/// Where a window's requests go.
#[doc(hidden)] pub enum Route {
    /// No host yet, or a headless run, which takes them each turn (`take_headless`).
    Unbound { queued: Vec<Request> },
    /// The host's event loop and slot, plus any activation token extracted from pre-bind
    /// `WindowHandle::activate` requests for a window that opens visibly at launch.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    Bound { proxy: BoundSink, slot: usize, startup_token: Option<String> },
    /// Non-winit host callback (Android page stack, web in-canvas windows, and host tests).
    Callback { send: Arc<dyn Fn(WakeEvent) + Send + Sync>, slot: usize },
    /// The window host finished or was rejected before starting; further requests are dropped.
    Closed,
}

impl Default for Route {
    fn default() -> Self { Route::Unbound { queued: Vec::new() } }
}

/// A window's native reference, refreshed across App close/reopen without owning the window.
#[derive(Clone)]
pub struct WindowHandle {
    #[doc(hidden)] pub native: Arc<NativeWindow>,
    #[doc(hidden)] pub key: Arc<str>,
}
impl WindowHandle {
    #[doc(hidden)] pub fn new(key: &str) -> Self { Self { native: Arc::default(), key: key.into() } }

    /// Routes requests to the window's host, starting with those queued before it existed.
    /// When `extract_startup_token` is true (the window opens visibly during initial
    /// `Host::resume`), extracts any leading pre-bind `WindowHandle::activate` token so
    /// `Host::resume` passes it into `create_window` (`with_activation_token`) instead of
    /// deferring it to a post-map `WakeEvent::Window`.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn bind(&self, proxy: EventLoopProxy<WakeEvent>, slot: usize, extract_startup_token: bool) { self.bind_sink(BoundSink::EventLoop(proxy), slot, extract_startup_token); }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn bind_sink(&self, proxy: BoundSink, slot: usize, extract_startup_token: bool) {
        let queued = {
            let mut route = crate::sync::lock_unpoisoned(&self.native.route);
            let queued = match &mut *route {
                Route::Unbound { queued } => Some(std::mem::take(queued)),
                Route::Bound { .. } | Route::Callback { .. } => None,
                Route::Closed => return,
            };
            *route = Route::Bound { proxy: proxy.clone(), slot, startup_token: None };
            queued
        };
        let Some(queued) = queued.filter(|q| !q.is_empty()) else { return };
        let events: Vec<WakeEvent> = queued.into_iter().map(|request| request(slot)).collect();
        let (token, remaining) = if extract_startup_token {
            extract_startup_activation_token(events)
        } else {
            (None, events)
        };
        if token.is_some()
            && let Route::Bound { startup_token, .. } =
                &mut *crate::sync::lock_unpoisoned(&self.native.route)
        {
            *startup_token = token;
        }
        for event in remaining {
            proxy.send(event);
        }
    }

    /// Takes the activation token extracted from pre-bind `WindowHandle::activate` requests.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn take_startup_token(&self) -> Option<String> {
        let mut route = crate::sync::lock_unpoisoned(&self.native.route);
        match &mut *route {
            Route::Bound { startup_token, .. } => startup_token.take(),
            Route::Unbound { .. } | Route::Callback { .. } | Route::Closed => None,
        }
    }

    /// Routes requests to a non-winit host callback (Android page stack and host-side tests),
    /// draining requests queued before binding in order outside the route lock.
    #[cfg_attr(not(any(target_os = "android", target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn bind_callback(&self, send: Arc<dyn Fn(WakeEvent) + Send + Sync>, slot: usize) {
        self.native.non_winit.store(true, Ordering::Release);
        let queued = {
            let mut route = crate::sync::lock_unpoisoned(&self.native.route);
            let queued = match &mut *route {
                Route::Unbound { queued } => std::mem::take(queued),
                Route::Closed => return,
                _ => Vec::new(),
            };
            *route = Route::Callback { send: Arc::clone(&send), slot };
            queued
        };
        for request in queued { send(request(slot)); }
    }

    #[cfg_attr(not(any(target_os = "android", target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn set_ready(&self, ready: bool) { self.native.ready.store(ready, Ordering::Release); }

    #[cfg_attr(not(any(target_os = "android", target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn set_non_winit_scale(&self, scale: Option<f64>) {
        let bits = scale
            .filter(|s| s.is_finite() && *s > 0.0)
            .map_or(0, f64::to_bits);
        self.native.scale_bits.store(bits, Ordering::Release);
    }

    /// A headless run never binds a host; it takes the queued requests instead.
    #[doc(hidden)] pub fn take_headless(&self) -> Vec<WakeEvent> {
        let queued = match &mut *crate::sync::lock_unpoisoned(&self.native.route) {
            Route::Unbound { queued } => std::mem::take(queued),
            _ => Vec::new(),
        };
        queued.into_iter().map(|request| request(0)).collect()
    }

    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
    #[doc(hidden)] pub fn headless_pending(&self) -> bool {
        matches!(&*crate::sync::lock_unpoisoned(&self.native.route), Route::Unbound { queued } if !queued.is_empty())
    }

    #[doc(hidden)] pub fn send(&self, request: impl FnOnce(usize) -> WakeEvent + Send + 'static) { self.try_send(request); }
    #[doc(hidden)] pub fn try_send(&self, request: impl FnOnce(usize) -> WakeEvent + Send + 'static) -> bool {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            enum Dispatch { Bound(BoundSink, usize), Callback(Arc<dyn Fn(WakeEvent) + Send + Sync>, usize) }
            let dispatch = {
                let mut route = crate::sync::lock_unpoisoned(&self.native.route);
                match &mut *route {
                    Route::Bound { proxy, slot, .. } => Dispatch::Bound(proxy.clone(), *slot),
                    Route::Callback { send, slot } => Dispatch::Callback(Arc::clone(send), *slot),
                    Route::Unbound { queued } => { queued.push(Box::new(request)); return true; }
                    Route::Closed => return false,
                }
            };
            match dispatch {
                Dispatch::Bound(proxy, slot) => requests::send_bound(&proxy, slot, request(slot)),
                Dispatch::Callback(send, slot) => { send(request(slot)); true }
            }
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            let (send, slot) = {
                let mut route = crate::sync::lock_unpoisoned(&self.native.route);
                match &mut *route {
                    Route::Callback { send, slot } => (Arc::clone(send), *slot),
                    Route::Unbound { queued } => { queued.push(Box::new(request)); return true; }
                    Route::Closed => return false,
                }
            };
            send(request(slot));
            true
        }
    }

    /// The first frame has completed for the current native lifetime. For a launcher
    /// this confirms GPU completion of an alpha-zero frame before reveal. False after destruction.
    pub fn is_ready(&self) -> bool {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        { self.native.ready.load(Ordering::Acquire) && (self.native.non_winit.load(Ordering::Acquire) || self.window().is_ok()) }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        { self.native.ready.load(Ordering::Acquire) && self.native.non_winit.load(Ordering::Acquire) }
    }
    /// Whether this window's host has permanently finished or failed to open (including
    /// duplicate-key rejection). Requests sent through a closed handle are dropped.
    /// False before start, while open, and while hidden under `keep_running`.
    pub fn is_closed(&self) -> bool { self.native.closed.load(Ordering::Acquire) }
    /// Whether this window is currently minimized.
    ///
    /// Returns `Some(true)` when the window is shown and minimized, `Some(false)` when it is
    /// shown and not minimized, and `None` before the window is created, while hidden or closed,
    /// or on backends that cannot reliably report minimized state (Wayland, web, mobile, and
    /// headless). Safe to call from any thread.
    pub fn is_minimized(&self) -> Option<bool> { self.native.query_minimized() }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn set_shown(&self, shown: bool) {
        self.native.shown.store(shown, Ordering::Release);
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn clear_minimized_cache(&self) {
        self.native.minimized.store(MINIMIZED_UNKNOWN, Ordering::Release);
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn clear_minimized_state(&self) {
        self.native.shown.store(false, Ordering::Release);
        self.native.panel.store(false, Ordering::Release);
        self.native.minimized.store(MINIMIZED_UNKNOWN, Ordering::Release);
        #[cfg(target_os = "windows")]
        { self.native.hwnd.store(0, Ordering::Release); *crate::sync::lock_unpoisoned(&self.native.owner_thread) = None; }
    }
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn set_win32_hwnd(&self, window: &Window) {
        let raw = crate::platform::win32::hwnd(window).map_or(0, |h| h as isize);
        self.native.hwnd.store(raw, Ordering::Release);
        *crate::sync::lock_unpoisoned(&self.native.owner_thread) = (raw != 0).then(|| std::thread::current().id());
    }
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn attach_macos_minimized(
        &self,
        window: &Window,
        is_panel: bool,
    ) -> Option<crate::platform::macos::MiniaturizeObserver> {
        self.native.panel.store(is_panel, Ordering::Release);
        if is_panel {
            self.native.minimized.store(MINIMIZED_UNKNOWN, Ordering::Release);
            return None;
        }
        let initial = crate::platform::macos::is_minimized_on_main(window).flatten();
        self.native
            .minimized
            .store(encode_minimized(initial), Ordering::Release);
        let weak = Arc::downgrade(&self.native);
        crate::platform::macos::MiniaturizeObserver::new(
            window,
            Arc::new(move |minimized| {
                if let Some(native) = weak.upgrade() {
                    native
                        .minimized
                        .store(encode_minimized(Some(minimized)), Ordering::Release);
                }
            }),
        )
    }
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn refresh_macos_minimized(&self, window: &Window) {
        if self.native.panel.load(Ordering::Acquire) {
            return;
        }
        let current = crate::platform::macos::is_minimized_on_main(window).flatten();
        self.native
            .minimized
            .store(encode_minimized(current), Ordering::Release);
    }
    /// Why this window could not be opened or created, matching `OverlayHandle::failure`.
    pub fn failure(&self) -> Option<String> { crate::sync::lock_unpoisoned(&self.native.failure).clone() }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn set_failure(&self, failure: Option<String>) {
        *crate::sync::lock_unpoisoned(&self.native.failure) = failure;
    }
    /// Permanently closes this handle and drops any queued requests outside the route lock.
    /// Leaves `native.window` intact so `on_window_released` can still inspect a live window.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn mark_closed(&self, failure: Option<String>) {
        if let Some(reason) = failure {
            let mut slot = crate::sync::lock_unpoisoned(&self.native.failure);
            if slot.is_none() { *slot = Some(reason); }
        }
        self.native.ready.store(false, Ordering::Release);
        self.clear_minimized_state();
        self.native.closed.store(true, Ordering::Release);
        let dropped = std::mem::replace(&mut *crate::sync::lock_unpoisoned(&self.native.route), Route::Closed);
        drop(dropped);
        #[cfg(not(target_arch = "wasm32"))] self.close_updates();
    }
    pub fn key(&self) -> &str { &self.key }
    /// The window's frame counts: redraws, presents, failed drawable acquisitions, loop turns
    /// and pacing: current totals, and per-second rates updated once a second while it draws.
    pub fn surface_stats(&self) -> SurfaceStats { crate::frame::surface_stats::read(&self.native.stats) }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn window(&self) -> Result<Arc<Window>, String> { self.native.live_window().ok_or_else(|| "window is closed".into()) }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn native_window(&self) -> Option<Arc<Window>> { self.window().ok() }
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub fn wake_app(&self) {
        self.send(WakeEvent::App);
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn set_transient_outcome(&self, outcome: Option<crate::TransientOutcome>) {
        self.native.transient_outcome.store(crate::TransientOutcome::to_raw(outcome), Ordering::Release);
    }
    /// Outcome of attaching this window to its configured [`TransientParent`](crate::TransientParent)
    /// before it mapped for the current native lifetime. Returns `None` when no transient parent was
    /// configured, before the native window exists, or after it closes.
    pub fn transient_outcome(&self) -> Option<crate::TransientOutcome> {
        #[cfg(any(target_os = "ios", target_os = "android"))] { None }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        { let _window = self.window().ok()?; crate::TransientOutcome::from_raw(self.native.transient_outcome.load(Ordering::Acquire)) }
    }
    /// macOS CGWindowID for ScreenCaptureKit exclusion; None before registration or after destruction.
    pub fn window_number(&self) -> Option<u32> {
        #[cfg(any(target_os = "ios", target_os = "android"))] { None }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        { let _window = self.window().ok()?; let number = self.native.number.load(Ordering::Acquire); (number != 0).then_some(number) }
    }
    /// The window's scale factor, as `placement` reports it, without reading where the window
    /// is and how it is shown (on macOS the position is asked of the window server: about
    /// 1,700 µs in a first frame). None while it's closed. Call it on the UI thread.
    pub fn scale(&self) -> Option<f64> {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        if let Ok(window) = self.window() { return Some(window.scale_factor()); }
        let bits = self.native.scale_bits.load(Ordering::Acquire);
        (bits != 0).then(|| f64::from_bits(bits))
    }
    /// The display this window currently occupies, resolved the same way as [`crate::displays`]
    /// (including Wayland `wl_output` / `zxdg_output_v1` logical geometry and fractional scale).
    ///
    /// Unlike [`Self::placement`], this works on Wayland once the compositor has mapped the window
    /// onto an output, so callers can read the window's monitor bounds, scale, native identity, or
    /// [`Display::work_area`](crate::Display::work_area) without relying on desktop window
    /// coordinates. Returns `None` before creation, while closed, on Wayland before the window
    /// enters an output, and on headless, web, or non-winit runs. Call it on the UI thread.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("browser", AppSpec::new("Browser", (960.0, 640.0), || (), |_, _| el()))
    ///     .on_window(|handle| {
    ///         if let Some(display) = handle.display() {
    ///             let _work_area = display.work_area();
    ///         }
    ///     });
    /// let _ = spec;
    /// ```
    pub fn display(&self) -> Option<crate::Display> {
        #[cfg(any(target_os = "ios", target_os = "android"))] { None }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        { let window = self.window().ok()?; crate::window::displays::for_window(&window) }
    }
    /// Where the window is on the desktop and whether it's maximized, minimized or full screen,
    /// to save and reopen it there. None while it's closed, and on Wayland, which hides window
    /// positions (use [`Self::display`] when you only need the window's current monitor). Call it
    /// on the UI thread.
    pub fn placement(&self) -> Option<crate::windows::WindowPlacement> {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        { crate::sync::lock_unpoisoned(&self.native.non_winit_placement).as_ref().map(|(p, _)| *p) }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            let Ok(window) = self.window() else { return crate::sync::lock_unpoisoned(&self.native.non_winit_placement).as_ref().map(|(p, _)| *p); };
            self.resolve_live_placement(|| {
                #[cfg(target_os = "macos")] let panel = crate::platform::macos::is_panel(&window);
                #[cfg(not(target_os = "macos"))] let panel = false;
                crate::window::placement::sample_native_placement(&window, panel, None)
            })
        }
    }
    /// Captures macOS AppKit's opaque restorable state for this window (`NSKeyedArchiver` +
    /// `NSWindow.encodeRestorableState(with:)`), including its Space assignment, so passing the
    /// bytes back to [`MacWindowOptions::restorable_state`](crate::MacWindowOptions::restorable_state)
    /// on the next launch reopens the window on that Space. Returns `None` before creation, after
    /// closing, off the UI thread, and on non-macOS, headless, or web runs.
    ///
    /// Moving a window to another Space via Mission Control without changing its frame or
    /// maximized/full-screen flags does not re-fire [`App::on_placement`](crate::App::on_placement),
    /// which deduplicates against [`WindowPlacement`](crate::WindowPlacement). Sample this method
    /// in [`App::on_quit`](crate::App::on_quit) or [`App::on_close`](crate::App::on_close) (or
    /// [`App::on_close_request`](crate::App::on_close_request) while the window is still on
    /// screen) so Space-only moves are preserved. Call it on the UI thread.
    pub fn restorable_state(&self) -> Option<Vec<u8>> {
        #[cfg(target_os = "macos")]
        {
            let window = self.window().ok()?;
            if let Some(bytes) = self.vanished_restorable_state() { return Some(bytes); }
            crate::platform::macos::restorable_state::capture(&window)
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }
    /// Shows `state` on the window's taskbar button or launcher icon (see [`crate::Taskbar`]):
    /// Windows draws progress and badge per window, macOS sums counts on the Dock icon, and Linux
    /// aggregates counts, progress, and urgency via `com.canonical.Unity.LauncherEntry`. UI thread.
    pub fn set_taskbar(&self, state: taskbar_types::Taskbar) {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        if let Ok(window) = self.window() { shell_hooks::taskbar_apply_to_window(&window, state); }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        let _ = state;
    }
    /// Requests (`Some(_)`) or clears (`None`) non-focus-stealing user attention without raising
    /// or unminimizing the window. Safe from any thread, works while minimized, and preserves
    /// redraw pacing; no-op when closed, headless, or on web (`None` still clears live hidden
    /// windows).
    ///
    /// - **macOS:** calls `NSApplication::requestUserAttention:` /
    ///   `cancelUserAttentionRequest:` directly on the main thread, tracking the active request
    ///   ID per window: [`Attention::Informational`] (`NSInformationalRequest`) bounces the Dock
    ///   icon once, [`Attention::Critical`] (`NSCriticalRequest`) bounces it continuously until
    ///   the app becomes active or the request is cancelled, a new request cancels any prior
    ///   active request first, and `None` (or window hide/close) cancels the active request.
    /// - **Windows:** skips flashing when the window is foreground or Focus Assist holds
    ///   notifications back; [`Attention::Informational`] flashes twice (`FLASHW_TRAY`, leaving
    ///   the taskbar button lit), [`Attention::Critical`] flashes continuously until the window
    ///   comes to the foreground (`FLASHW_TRAY | FLASHW_TIMERNOFG`), and `None` stops flashing
    ///   (`FLASHW_STOP`).
    /// - **Linux:** delegates to winit's `request_user_attention` (X11 `WM_HINTS.urgent`,
    ///   Wayland `xdg_activation_v1`; see [`App::flash_wait`](crate::App::flash_wait)).
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    pub fn request_attention(&self, attention: Option<Attention>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.send(move |slot| WakeEvent::Flash(slot, attention));
    }
    /// Requests (`true`, [`Attention::Informational`]) or clears (`false`, `None`)
    /// non-focus-stealing user attention without raising or unminimizing the window.
    ///
    /// Shorthand for [`Self::request_attention`]: `flash(true)` requests
    /// `Some(Attention::Informational)` and `flash(false)` clears any active informational or
    /// critical attention request (`None`).
    pub fn flash(&self, on: bool) {
        self.request_attention(on.then_some(Attention::Informational));
    }
    /// Moves the pointer to `position` in logical window points from the top-left of the
    /// window's content (view points times [`Cx::zoom`](crate::Cx::zoom), independent of display
    /// scale), synchronously on the UI thread.
    ///
    /// Returns an error rather than silently doing nothing when the pointer cannot be moved:
    /// - **X11, Windows, macOS:** moves via winit's `set_cursor_position`.
    /// - **Wayland:** warps pointers over this window via `wp_pointer_warp_v1` (returning an error
    ///   when `position` is outside the window or no pointer is over it; the compositor may still
    ///   decline silently). While locked (`El::pointer_lock` or `PointerGrab::Locked`), sets the
    ///   unlock position hint; without `wp_pointer_warp_v1`, returns an error unless locked.
    /// - **Non-finite coordinates, before creation, after close, headless, web, iOS, Android:**
    ///   returns an error.
    pub fn set_pointer_position(&self, position: (f64, f64)) -> Result<(), String> {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        { if !position.0.is_finite() || !position.1.is_finite() { return Err("pointer position must be finite".into()); } Err("window is closed".into()) }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        { let pos = validate_pointer_position(position)?; self.window()?.set_cursor_position(pos).map_err(|e| e.to_string()) }
    }
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn reapply_win32_styles_base(&self, window: &Window) {
        if let Some(hwnd) = crate::platform::win32::hwnd(window) {
            crate::platform::win32::apply_hwnd_styles(hwnd, self.native.no_activate.load(Ordering::Acquire), self.native.tool_window.load(Ordering::Acquire));
            if self.native.skip_taskbar.load(Ordering::Acquire) { let _ = crate::platform::win32::apply_hwnd_skip_taskbar(hwnd, true); }
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn reapply_win32_styles_base(&self, _: &Window) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(super) fn reapply_win32_styles(&self, window: &Window) { self.reapply_win32_styles_base(window); #[cfg(target_os = "windows")] self.reapply_win32_opacity(window); }
    /// Conceals (`true`) or reveals (`false`) this window visually and makes it transparent to
    /// pointer hit-testing while keeping it open, shown, and key, so any press or drag it holds
    /// continues uninterrupted. Revealing restores full opacity and [`Self::set_click_through`].
    ///
    /// Supported on macOS (`NSWindow.alphaValue` + `ignoresMouseEvents`) and Windows
    /// (`DWMWA_CLOAK` + `WS_EX_TRANSPARENT`). Returns `false` elsewhere or when closed/hidden.
    pub fn set_concealed(&self, concealed: bool) -> bool {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let Ok(window) = self.window() else { return false };
            apply_conceal_with(&self.native, concealed, true, &mut NativeConcealSeam { handle: self, window: &window })
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        { let _ = concealed; false }
    }
    /// Whether this window is currently concealed ([`Self::set_concealed`]).
    /// Returns `false` before creation, after it hides or closes, and on unsupported platforms.
    pub fn is_concealed(&self) -> bool {
        #[cfg(any(target_os = "ios", target_os = "android"))] { false }
        #[cfg(not(any(target_os = "ios", target_os = "android")))] { self.native.concealed.load(Ordering::Acquire) && self.window().is_ok() }
    }
    /// Clears conceal state after `Host::wind_down` hides the window so a later show never
    /// reappears invisible or click-through.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn clear_concealed_on_hide(&self, restore_native: bool) {
        if !self.native.concealed.load(Ordering::Acquire) { return; }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if restore_native && let Ok(window) = self.window() {
            let _ = apply_conceal_with(&self.native, false, false, &mut NativeConcealSeam { handle: self, window: &window });
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = restore_native;
        self.native.concealed.store(false, Ordering::Release);
    }
    /// Brings an open, visible window in front of this app's other windows without activating it
    /// or stealing keyboard focus, so a held press or drag on another window is not cancelled.
    ///
    /// Supported on macOS (`orderFront:`, or above sibling child windows when attached via
    /// `transient_for`) and Windows (`SetWindowPos(HWND_TOP, SWP_NOACTIVATE)`).
    /// Returns `false` elsewhere, or when closed or hidden. Call on the UI thread.
    pub fn raise(&self) -> bool {
        #[cfg(target_os = "macos")]
        { self.window().ok().is_some_and(|w| crate::platform::macos::raise_without_focus(&w)) }
        #[cfg(target_os = "windows")]
        { self.window().ok().is_some_and(|w| crate::platform::win32::raise_without_focus(&w)) }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        { false }
    }
}

/// Extracts any leading pre-bind `WindowRequest::Open(Some(token))` before the first `Hide` or
/// `Close`, removing the consumed `Open(Some(_))` events while preserving all other queued events
/// in order. When multiple leading activation tokens were queued, the latest wins.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn extract_startup_activation_token(events: Vec<WakeEvent>) -> (Option<String>, Vec<WakeEvent>) {
    let mut token = None;
    let mut seen_hide_or_close = false;
    let mut remaining = Vec::with_capacity(events.len());
    for event in events {
        if !seen_hide_or_close {
            match event {
                WakeEvent::Window(_, WindowRequest::Open(Some(t))) if !t.is_empty() => {
                    token = Some(t);
                    continue;
                }
                WakeEvent::Window(_, WindowRequest::Hide | WindowRequest::Close) => {
                    seen_hide_or_close = true;
                }
                _ => {}
            }
        }
        remaining.push(event);
    }
    (token, remaining)
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn native_window_number(window: &Window) -> Option<u32> {
    u32::try_from(crate::platform::macos::ns_window(window)?.window_number()).ok().filter(|n| *n != 0)
}
#[cfg(not(any(target_os = "macos", target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn native_window_number(_: &Window) -> Option<u32> { None }

/// Validates `position` for [`WindowHandle::set_pointer_position`] as finite logical window points.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn validate_pointer_position(position: (f64, f64)) -> Result<winit::dpi::LogicalPosition<f64>, String> {
    if !position.0.is_finite() || !position.1.is_finite() {
        return Err("pointer position must be finite".into());
    }
    Ok(winit::dpi::LogicalPosition::new(position.0, position.1))
}

/// Whether the native window should accept pointer hit-testing given `click_through` and `concealed`.
#[doc(hidden)] pub const fn accepts_pointer_hittest(click_through: bool, concealed: bool) -> bool { !click_through && !concealed }

#[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows"))]
#[doc(hidden)] pub trait ConcealSeam {
    fn is_visible(&self) -> bool;
    fn set_visually_concealed(&mut self, concealed: bool) -> bool;
    fn set_cursor_hittest(&mut self, hittest: bool) -> bool;
}

#[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows"))]
#[doc(hidden)] pub fn apply_conceal_with(native: &NativeWindow, concealed: bool, require_visible: bool, seam: &mut impl ConcealSeam) -> bool {
    let was = native.concealed.load(Ordering::Acquire);
    if require_visible && !seam.is_visible() && !(was && !concealed) { return false; }
    if was == concealed { return true; }
    let hittest = appearance::accepts_pointer_hittest_for(native.click_through.load(Ordering::Acquire), concealed, appearance::load_opacity(native));
    if !seam.set_visually_concealed(concealed) { return false; }
    if !seam.set_cursor_hittest(hittest) { let _ = seam.set_visually_concealed(was); return false; }
    native.concealed.store(concealed, Ordering::Release);
    true
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct NativeConcealSeam<'a> { #[doc(hidden)] pub handle: &'a WindowHandle, #[doc(hidden)] pub window: &'a Window }

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl ConcealSeam for NativeConcealSeam<'_> {
    fn is_visible(&self) -> bool {
        #[cfg(target_os = "macos")] { crate::platform::macos::is_visible(self.window) }
        #[cfg(target_os = "windows")] { crate::platform::win32::is_visible(self.window) }
    }
    fn set_visually_concealed(&mut self, concealed: bool) -> bool {
        #[cfg(target_os = "macos")] { crate::platform::macos::set_alpha(self.window, if concealed { 0.0 } else { f64::from(self.handle.opacity()) }) }
        #[cfg(target_os = "windows")] { crate::platform::win32::cloak::set_concealed_cloaked(self.window, concealed) }
    }
    fn set_cursor_hittest(&mut self, hittest: bool) -> bool {
        if self.window.set_cursor_hittest(hittest).is_err() { return false; }
        self.handle.reapply_win32_styles(self.window);
        true
    }
}

mod appearance;
#[doc(hidden)] pub mod frame;
#[doc(hidden)] pub mod requests;
#[doc(hidden)] pub mod tabbing;
#[doc(hidden)] pub mod transient;
#[cfg(not(target_arch = "wasm32"))] #[doc(hidden)] pub mod updates;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub use frame::{MacZoomAction, macos_zoom_action};
#[cfg(any(not(any(target_os = "macos", target_os = "windows", target_arch = "wasm32", target_os = "ios", target_os = "android")), test, feature = "test-hooks"))]
#[doc(hidden)] pub use frame::outer_to_inner_logical_size;
#[cfg(any(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), test, feature = "test-hooks"))]
#[doc(hidden)] pub use frame::sanitize_outer_frame;
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub use frame::physical_outer_size_to_logical;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use frame::sanitize_scale;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub use frame::top_down_to_appkit_rect;

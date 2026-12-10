//! `WindowHandle`: a window's native reference that outlives any one host, and the requests
//! made through it before the host exists.

use super::*;

pub(super) type Request = Box<dyn FnOnce(usize) -> WakeEvent + Send>;

#[derive(Default)]
pub(super) struct NativeWindow {
    pub(super) window: Mutex<Weak<Window>>,
    pub(super) number: AtomicU32,
    pub(super) transient_outcome: std::sync::atomic::AtomicU8,
    pub(super) ready: AtomicBool,
    /// True when routed through `Route::Callback` (no `winit::window::Window` backs this handle).
    pub(super) non_winit: AtomicBool,
    /// Logical scale bits published by non-winit hosts while shown (0 = unset/closed).
    pub(super) scale_bits: std::sync::atomic::AtomicU64,
    pub(super) non_winit_placement: Mutex<Option<(crate::windows::WindowPlacement, (f32, f32))>>,
    /// Requested keep-awake state (`0` = unset, `1` = false, `2` = true).
    pub(super) keep_awake: std::sync::atomic::AtomicU8,
    /// Whether pointer hit-testing is disabled (`set_click_through`).
    pub(super) click_through: AtomicBool,
    /// Whether the window is concealed (`set_concealed`): invisible, click-through, still key.
    pub(super) concealed: AtomicBool,
    /// Current window opacity XOR `1.0_f32.to_bits()` (`0` == `1.0`).
    pub(super) opacity_xor: AtomicU32,
    #[cfg(target_os = "windows")] pub(super) opacity_layered: AtomicBool,
    #[cfg(target_os = "windows")] pub(super) no_activate: AtomicBool,
    #[cfg(target_os = "windows")]
    pub(super) tool_window: AtomicBool,
    #[cfg(target_os = "windows")]
    pub(super) skip_taskbar: AtomicBool,
    /// What the host's meter last published.
    pub(super) stats: Arc<Mutex<SurfaceStats>>,
    pub(super) residency: Mutex<(Option<crate::render::WindowResidency>, Option<crate::render::GpuResourceUsage>)>,
    pub(super) route: Mutex<Route>,
    /// True once the window's host permanently finishes or fails to open; further requests drop.
    pub(super) closed: AtomicBool,
    /// Why the window could not be opened or created, when known.
    pub(super) failure: Mutex<Option<String>>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(super) enum BoundSink {
    EventLoop(EventLoopProxy<WakeEvent>),
    #[cfg(test)]
    Test(Arc<dyn Fn(WakeEvent) + Send + Sync>),
}

#[cfg(not(target_arch = "wasm32"))]
impl BoundSink {
    fn send(&self, event: WakeEvent) {
        match self {
            Self::EventLoop(proxy) => {
                proxy.send_event(event).ok();
            }
            #[cfg(test)]
            Self::Test(send) => send(event),
        }
    }
}

/// Where a window's requests go.
pub(super) enum Route {
    /// No host yet, or a headless run, which takes them each turn (`take_headless`).
    Unbound { queued: Vec<Request> },
    /// The host's event loop and slot, plus any activation token extracted from pre-bind
    /// `WindowHandle::activate` requests for a window that opens visibly at launch.
    #[cfg(not(target_arch = "wasm32"))]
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
    pub(super) native: Arc<NativeWindow>,
    pub(super) key: Arc<str>,
}
impl WindowHandle {
    pub(crate) fn new(key: &str) -> Self { Self { native: Arc::default(), key: key.into() } }

    /// Routes requests to the window's host, starting with those queued before it existed.
    /// When `extract_startup_token` is true (the window opens visibly during initial
    /// `Host::resume`), extracts any leading pre-bind `WindowHandle::activate` token so
    /// `Host::resume` passes it into `create_window` (`with_activation_token`) instead of
    /// deferring it to a post-map `WakeEvent::Window`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn bind(&self, proxy: EventLoopProxy<WakeEvent>, slot: usize, extract_startup_token: bool) {
        self.bind_sink(BoundSink::EventLoop(proxy), slot, extract_startup_token);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn bind_sink(&self, proxy: BoundSink, slot: usize, extract_startup_token: bool) {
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
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn take_startup_token(&self) -> Option<String> {
        let mut route = crate::sync::lock_unpoisoned(&self.native.route);
        match &mut *route {
            Route::Bound { startup_token, .. } => startup_token.take(),
            Route::Unbound { .. } | Route::Callback { .. } | Route::Closed => None,
        }
    }

    /// Routes requests to a non-winit host callback (Android page stack and host-side tests),
    /// draining requests queued before binding in order outside the route lock.
    #[cfg_attr(not(any(target_os = "android", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn bind_callback(&self, send: Arc<dyn Fn(WakeEvent) + Send + Sync>, slot: usize) {
        self.native.non_winit.store(true, Ordering::Release);
        let queued = {
            let mut route = crate::sync::lock_unpoisoned(&self.native.route);
            let queued = match &mut *route {
                Route::Unbound { queued } => std::mem::take(queued),
                #[cfg(not(target_arch = "wasm32"))]
                Route::Bound { .. } => Vec::new(),
                Route::Callback { .. } => Vec::new(),
                Route::Closed => return,
            };
            *route = Route::Callback { send: Arc::clone(&send), slot };
            queued
        };
        for request in queued { send(request(slot)); }
    }

    #[cfg_attr(not(any(target_os = "android", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn set_ready(&self, ready: bool) { self.native.ready.store(ready, Ordering::Release); }

    #[cfg_attr(not(any(target_os = "android", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn set_non_winit_scale(&self, scale: Option<f64>) {
        let bits = scale
            .filter(|s| s.is_finite() && *s > 0.0)
            .map_or(0, f64::to_bits);
        self.native.scale_bits.store(bits, Ordering::Release);
    }

    /// A headless run never binds a host; it takes the queued requests instead.
    pub(crate) fn take_headless(&self) -> Vec<WakeEvent> {
        let queued = match &mut *crate::sync::lock_unpoisoned(&self.native.route) {
            Route::Unbound { queued } => std::mem::take(queued),
            #[cfg(not(target_arch = "wasm32"))]
            Route::Bound { .. } => Vec::new(),
            Route::Callback { .. } | Route::Closed => Vec::new(),
        };
        queued.into_iter().map(|request| request(0)).collect()
    }

    #[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
    pub(crate) fn headless_pending(&self) -> bool {
        matches!(&*crate::sync::lock_unpoisoned(&self.native.route), Route::Unbound { queued } if !queued.is_empty())
    }

    pub(super) fn send(&self, request: impl FnOnce(usize) -> WakeEvent + Send + 'static) {
        #[cfg(not(target_arch = "wasm32"))]
        enum Dispatch {
            Bound(BoundSink, usize),
            Callback(Arc<dyn Fn(WakeEvent) + Send + Sync>, usize),
        }
        #[cfg(not(target_arch = "wasm32"))]
        let dispatch = {
            let mut route = crate::sync::lock_unpoisoned(&self.native.route);
            match &mut *route {
                Route::Bound { proxy, slot, .. } => Dispatch::Bound(proxy.clone(), *slot),
                Route::Callback { send, slot } => Dispatch::Callback(Arc::clone(send), *slot),
                Route::Unbound { queued } => {
                    queued.push(Box::new(request));
                    return;
                }
                Route::Closed => return,
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        match dispatch {
            Dispatch::Bound(proxy, slot) => proxy.send(request(slot)),
            Dispatch::Callback(send, slot) => send(request(slot)),
        }
        #[cfg(target_arch = "wasm32")]
        {
            let (send, slot) = {
                let mut route = crate::sync::lock_unpoisoned(&self.native.route);
                match &mut *route {
                    Route::Callback { send, slot } => (Arc::clone(send), *slot),
                    Route::Unbound { queued } => { queued.push(Box::new(request)); return; }
                    Route::Closed => return,
                }
            };
            send(request(slot));
        }
    }

    /// The first frame has completed for the current native lifetime. For a launcher
    /// this confirms GPU completion of an alpha-zero frame before reveal. False after destruction.
    pub fn is_ready(&self) -> bool {
        self.native.ready.load(Ordering::Acquire)
            && (self.native.non_winit.load(Ordering::Acquire) || self.window().is_ok())
    }
    /// Whether this window's host has permanently finished or failed to open (including
    /// duplicate-key rejection). Requests sent through a closed handle are dropped.
    /// False before start, while open, and while hidden under `keep_running`.
    pub fn is_closed(&self) -> bool { self.native.closed.load(Ordering::Acquire) }
    /// Why this window could not be opened or created, matching `OverlayHandle::failure`.
    pub fn failure(&self) -> Option<String> { crate::sync::lock_unpoisoned(&self.native.failure).clone() }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn set_failure(&self, failure: Option<String>) {
        *crate::sync::lock_unpoisoned(&self.native.failure) = failure;
    }
    /// Permanently closes this handle and drops any queued requests outside the route lock.
    /// Leaves `native.window` intact so `on_window_released` can still inspect a live window.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn mark_closed(&self, failure: Option<String>) {
        if let Some(reason) = failure {
            let mut slot = crate::sync::lock_unpoisoned(&self.native.failure);
            if slot.is_none() { *slot = Some(reason); }
        }
        self.native.ready.store(false, Ordering::Release);
        self.native.closed.store(true, Ordering::Release);
        let dropped = std::mem::replace(&mut *crate::sync::lock_unpoisoned(&self.native.route), Route::Closed);
        drop(dropped);
    }
    pub fn key(&self) -> &str { &self.key }
    /// The window's frame counts: redraws, presents, failed drawable acquisitions, loop turns
    /// and pacing: current totals, and per-second rates updated once a second while it draws.
    pub fn surface_stats(&self) -> SurfaceStats { crate::frame::surface_stats::read(&self.native.stats) }
    pub(super) fn window(&self) -> Result<Arc<Window>, String> {
        let window = crate::sync::lock_unpoisoned(&self.native.window).upgrade();
        #[cfg(target_os = "windows")]
        let window = window.filter(|w| crate::platform::win32::is_live_window(w));
        window.ok_or_else(|| "window is closed".into())
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn native_window(&self) -> Option<Arc<Window>> {
        self.window().ok()
    }
    #[cfg(any(target_os = "macos", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    pub(crate) fn wake_app(&self) {
        self.send(WakeEvent::App);
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_transient_outcome(&self, outcome: Option<crate::TransientOutcome>) {
        self.native.transient_outcome.store(crate::TransientOutcome::to_raw(outcome), Ordering::Release);
    }
    /// Outcome of attaching this window to its configured [`TransientParent`](crate::TransientParent)
    /// before it mapped for the current native lifetime. Returns `None` when no transient parent was
    /// configured, before the native window exists, or after it closes.
    pub fn transient_outcome(&self) -> Option<crate::TransientOutcome> {
        let _window = self.window().ok()?;
        crate::TransientOutcome::from_raw(self.native.transient_outcome.load(Ordering::Acquire))
    }
    /// macOS CGWindowID for ScreenCaptureKit exclusion; None before registration or after destruction.
    pub fn window_number(&self) -> Option<u32> {
        let _window = self.window().ok()?;
        let number = self.native.number.load(Ordering::Acquire);
        (number != 0).then_some(number)
    }
    /// The window's scale factor, as `placement` reports it, without reading where the window
    /// is and how it is shown (on macOS the position is asked of the window server: about
    /// 1,700 µs in a first frame). None while it's closed. Call it on the UI thread.
    pub fn scale(&self) -> Option<f64> {
        if let Ok(window) = self.window() {
            return Some(window.scale_factor());
        }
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
        let window = self.window().ok()?;
        crate::window::displays::for_window(&window)
    }
    /// Where the window is on the desktop and whether it's maximized, minimized or full screen,
    /// to save and reopen it there. None while it's closed, and on Wayland, which hides window
    /// positions (use [`Self::display`] when you only need the window's current monitor). Call it
    /// on the UI thread.
    pub fn placement(&self) -> Option<crate::windows::WindowPlacement> {
        let Ok(window) = self.window() else {
            return crate::sync::lock_unpoisoned(&self.native.non_winit_placement).as_ref().map(|(p, _)| *p);
        };
        #[cfg(target_os = "macos")]
        let panel = crate::platform::macos::is_panel(&window);
        #[cfg(not(target_os = "macos"))]
        let panel = false;
        crate::window::placement::sample_native_placement(&window, panel, None)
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
    pub fn set_taskbar(&self, state: crate::Taskbar) {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        if let Ok(window) = self.window() { crate::taskbar::apply_to_window(&window, state); }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        let _ = state;
    }
    /// Requests (`true`) or clears (`false`) non-focus-stealing user attention without raising or
    /// unminimizing the window. Safe from any thread, works while minimized, and preserves redraw
    /// pacing; no-op when closed, headless, or on web (`false` still clears live hidden windows).
    /// Windows flashes twice (`FLASHW_TRAY`, skipped when foreground or in Focus Assist) and stops
    /// on `false` (`FLASHW_STOP`); elsewhere uses winit's `request_user_attention(Informational)` /
    /// `None` (macOS Dock, X11 urgency, Wayland `xdg_activation_v1`; see [`App::flash_wait`](crate::App::flash_wait)).
    pub fn flash(&self, on: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        self.send(move |slot| WakeEvent::Flash(slot, on));
        #[cfg(target_arch = "wasm32")]
        let _ = on;
    }
    pub fn set_click_through(&self, click_through: bool) -> Result<(), String> {
        if self.native.non_winit.load(Ordering::Acquire) && !self.is_closed() {
            self.native.click_through.store(click_through, Ordering::Release);
            return Ok(());
        }
        let window = self.window()?;
        let hittest = appearance::accepts_pointer_hittest_for(click_through, self.native.concealed.load(Ordering::Acquire), self.opacity());
        window.set_cursor_hittest(hittest).map_err(|e| e.to_string())?;
        self.native.click_through.store(click_through, Ordering::Release);
        self.reapply_win32_styles(&window);
        Ok(())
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
        let pos = validate_pointer_position(position)?;
        let window = self.window()?;
        window.set_cursor_position(pos).map_err(|e| e.to_string())
    }
    #[cfg(target_os = "windows")]
    pub(super) fn reapply_win32_styles_base(&self, window: &Window) {
        if let Some(hwnd) = crate::platform::win32::hwnd(window) {
            crate::platform::win32::apply_hwnd_styles(hwnd, self.native.no_activate.load(Ordering::Acquire), self.native.tool_window.load(Ordering::Acquire));
            if self.native.skip_taskbar.load(Ordering::Acquire) {
                let _ = crate::platform::win32::apply_hwnd_skip_taskbar(hwnd, true);
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    pub(super) fn reapply_win32_styles_base(&self, _: &Window) {}
    fn reapply_win32_styles(&self, window: &Window) {
        self.reapply_win32_styles_base(window);
        #[cfg(target_os = "windows")] self.reapply_win32_opacity(window);
    }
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
    pub fn is_concealed(&self) -> bool { self.native.concealed.load(Ordering::Acquire) && self.window().is_ok() }
    /// Clears conceal state after `Host::wind_down` hides the window so a later show never
    /// reappears invisible or click-through.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn clear_concealed_on_hide(&self, restore_native: bool) {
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
    /// Supported on macOS (`orderFront:`) and Windows (`SetWindowPos(HWND_TOP, SWP_NOACTIVATE)`).
    /// Returns `false` elsewhere, or when closed or hidden. Call on the UI thread.
    pub fn raise(&self) -> bool {
        #[cfg(target_os = "macos")]
        { self.window().ok().is_some_and(|w| crate::platform::macos::raise_without_focus(&w)) }
        #[cfg(target_os = "windows")]
        { self.window().ok().is_some_and(|w| crate::platform::win32::raise_without_focus(&w)) }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        { false }
    }
    pub fn set_always_on_top(&self, on: bool) { self.send(move |slot| WakeEvent::Level(slot, on)); }
    /// Sets whether this window is excluded from screen captures, retained across native
    /// recreation and overriding any creation-time `exclude_from_capture` option.
    ///
    /// On Windows, calls `SetWindowDisplayAffinity` with `WDA_EXCLUDEFROMCAPTURE` (`true`) or
    /// `WDA_NONE` (`false`). On macOS, sets `NSWindow.sharingType` to `NSWindowSharingNone`
    /// (`true`) or `NSWindowSharingReadOnly` (`false`), or updates a nonactivating panel's
    /// presence state (applied while shown). Ignored on Linux and web.
    ///
    /// Safe to call from any thread; requests made before the window starts apply once it does.
    /// Capture exclusion is native best effort, not a security boundary; on macOS, capture
    /// clients should also filter [`Self::window_number`].
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_exclude_from_capture(true));
    /// let _ = spec;
    /// ```
    pub fn set_exclude_from_capture(&self, exclude: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        self.send(move |slot| WakeEvent::ExcludeFromCapture(slot, exclude));
        #[cfg(target_arch = "wasm32")]
        let _ = exclude;
    }
    /// Requests (`true`) or releases (`false`) display idle inhibition while this window is
    /// shown, retained across native window recreation and overriding any creation-time
    /// [`App::keep_awake`](crate::App::keep_awake) option.
    ///
    /// Safe to call from any thread; requests made before the window starts apply once it
    /// shows. Read the latest requested state immediately with [`Self::keeps_awake`].
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("wall", AppSpec::new("Wall", (1280.0, 720.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_keep_awake(true));
    /// let _ = spec;
    /// ```
    pub fn set_keep_awake(&self, keep_awake: bool) {
        if self.is_closed() { return; }
        self.set_keep_awake_state(keep_awake);
        self.send(move |slot| WakeEvent::KeepAwake(slot, keep_awake));
    }
    /// Whether display idle inhibition is currently requested for this window
    /// ([`App::keep_awake`](crate::App::keep_awake), [`Self::set_keep_awake`], or
    /// [`crate::Tx::set_keep_awake`]).
    pub fn keeps_awake(&self) -> bool {
        self.native.keep_awake.load(Ordering::Acquire) == 2
    }
    pub(crate) fn seed_keep_awake(&self, keep_awake: bool) {
        let encoded = if keep_awake { 2 } else { 1 };
        self.native.keep_awake.compare_exchange(0, encoded, Ordering::AcqRel, Ordering::Acquire).ok();
    }
    pub(crate) fn set_keep_awake_state(&self, keep_awake: bool) {
        self.native.keep_awake.store(if keep_awake { 2 } else { 1 }, Ordering::Release);
    }
    /// Physical desktop pixels; retained across recreation. On macOS, resolved against connected
    /// displays' backing scales; for unambiguous mixed-scale moves when physical display rects
    /// overlap, use [`Self::set_logical_position`]. Unsupported on Wayland.
    pub fn set_position(&self, position: (i32, i32)) {
        self.send(move |slot| WakeEvent::Position(slot, position));
    }
    /// Outer position in logical desktop points (top-left origin; negative coordinates are valid).
    /// On macOS this moves the window directly in AppKit global points, unaffected by the
    /// window's current display scale. Retained across recreation. Unsupported on Wayland.
    pub fn set_logical_position(&self, position: (f64, f64)) {
        self.send(move |slot| WakeEvent::LogicalPosition(slot, position));
    }
    pub fn place(&self, display: crate::DisplayTarget, placement: crate::OverlayPlacement) {
        let place = crate::windows::PlaceRequest::new(display, placement);
        self.send(move |slot| WakeEvent::Place(slot, Box::new(place)));
    }
    /// Sets which edge or corner of this window stays fixed when Rune resizes it
    /// ([`App::resize_anchor`](crate::App::resize_anchor),
    /// [`Tx::set_resize_anchor`](crate::Tx::set_resize_anchor)). Retained across native window
    /// recreation.
    ///
    /// ```no_run
    /// use rune::{AppSpec, ResizeAnchor, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("launcher", AppSpec::new("Launcher", (600.0, 400.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_resize_anchor(ResizeAnchor::Bottom));
    /// let _ = spec;
    /// ```
    pub fn set_resize_anchor(&self, anchor: crate::ResizeAnchor) {
        self.send(move |slot| WakeEvent::ResizeAnchor(slot, anchor));
    }
    /// Updates this window's minimum and maximum content sizes in logical points while it runs
    /// ([`Tx::set_window_size_limits`](crate::Tx::set_window_size_limits) from outside a handler).
    ///
    /// Passing `None` (or non-positive / non-finite axes) for `min` removes the minimum floor;
    /// passing `None` (or a non-positive / non-finite axis) for `max` removes the maximum cap.
    /// When `min` exceeds `max` on an axis, `min` clamps to `max`. Requests are delivered in
    /// order, so a [`Self::resize`] or [`Self::resize_instant`] called next sees the new limits.
    /// Retained across native window recreation; ignored on web.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("device", AppSpec::new("Device", (420.0, 560.0), || (), |_, _| el()))
    ///     .on_created(|handle| {
    ///         handle.set_size_limits(Some((200.0, 240.0)), None);
    ///         handle.resize((200.0, 240.0));
    ///     });
    /// let _ = spec;
    /// ```
    pub fn set_size_limits(&self, min: Option<(f32, f32)>, max: Option<(f32, f32)>) {
        let limits = crate::window::spec::WindowSizeLimits::new(min, max);
        self.send(move |slot| WakeEvent::SizeLimits(slot, limits));
    }
    /// Constrains this window's content area to `ratio = Some((width, height))`, or clears the
    /// constraint with `None` (or any non-positive / non-finite ratio). Retained across native
    /// window recreation.
    ///
    /// Enforced during user resizes on macOS (`NSWindow.contentAspectRatio`), Windows
    /// (`WM_SIZING` content-area adjustment, composing with `min_size`/`max_size`), and X11
    /// (`WM_NORMAL_HINTS` `PAspect`); Wayland exposes no toplevel aspect-ratio protocol for user
    /// drags. Programmatic resizes ([`Self::resize`], [`Self::resize_instant`],
    /// [`crate::Tx::resize_window`]) that overflow the screen's usable area (or `max_size`)
    /// scale their content area down proportionally at `ratio` without shrinking below
    /// `min_size`. Safe to call from any thread; requests made before the window starts apply
    /// once it does. Ignored on iOS, Android, web, and headless runs without a desktop.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("device", AppSpec::new("Device", (360.0, 780.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_aspect_ratio(Some((9.0, 19.5))));
    /// let _ = spec;
    /// ```
    pub fn set_aspect_ratio(&self, ratio: Option<(f32, f32)>) {
        let ratio = crate::window::spec::sanitize_aspect_ratio(ratio);
        self.send(move |slot| WakeEvent::AspectRatio(slot, ratio));
    }
    /// [`crate::Tx::resize_window`] from outside a handler, on `tok::motion::DEFAULT`.
    pub fn resize(&self, size: (f32, f32)) {
        self.frame(crate::window::frame::FrameRequest { size: Some(size), animate: true, ..Default::default() });
    }
    /// [`crate::Tx::resize_window_instant`] from outside a handler.
    pub fn resize_instant(&self, size: (f32, f32)) {
        self.frame(crate::window::frame::FrameRequest { size: Some(size), ..Default::default() });
    }
    /// [`crate::Tx::center_window`] from outside a handler.
    pub fn center(&self) {
        self.frame(crate::window::frame::FrameRequest { center: true, ..Default::default() });
    }
    pub(super) fn frame(&self, request: crate::window::frame::FrameRequest) {
        self.send(move |slot| WakeEvent::Frame(slot, request));
    }
    /// Show/recreate, or hide while keeping state. A launcher takes keys and reveals cached
    /// pixels; an ordinary window shows without requesting focus.
    pub fn set_visible(&self, visible: bool) {
        let request = if visible { WindowRequest::Show } else { WindowRequest::Hide };
        self.send(move |slot| WakeEvent::Window(slot, request));
    }
    pub fn show(&self) { self.set_visible(true); }
    pub fn hide(&self) { self.set_visible(false); }
    /// [`hide`](Self::hide), with the native window off the screen before this returns, so a
    /// screen grab made next in the same handler doesn't see it. Call it on the UI thread.
    ///
    /// On Windows the window hides with DWM's fade turned off (`DWMWA_TRANSITIONS_FORCEDISABLED`
    /// around `ShowWindow(SW_HIDE)`) and this returns after `DwmFlush`, once DWM has composed a
    /// frame without it; it blocks for up to one refresh. Elsewhere it is [`hide`](Self::hide).
    /// Either way the window's host still takes the hide on its next turn (keys released, frames
    /// stopped), as with [`hide`](Self::hide).
    pub fn hide_now(&self) {
        #[cfg(target_os = "windows")]
        if let Ok(window) = self.window() { crate::platform::win32::hide_now(&window); }
        self.hide();
    }
    /// Focus/activate an already-visible window, restoring it if minimized.
    /// On Wayland this requests attention; use [`activate`](Self::activate) for compositor-authorized focus.
    pub fn focus(&self) { self.send(WakeEvent::Focus); }
    /// Show, restore and activate, creating the window if needed (see `AppHandle::open`).
    /// A default close destroys its host; use App::keep_running to reopen.
    /// Windows added with `App::window` always reopen. Requests made before the loop runs
    /// apply once the window's host starts.
    pub fn open(&self) { self.send(|slot| WakeEvent::Window(slot, WindowRequest::Open(None))); }
    /// Show, restore and focus the window with an activation token another process forwarded
    /// (`XDG_ACTIVATION_TOKEN` on Wayland, `DESKTOP_STARTUP_ID` on X11), so the compositor
    /// lets it take focus (see [`AppHandle::activate`](crate::AppHandle::activate)).
    /// An empty token or a platform without activation tokens behaves like [`open`](Self::open).
    pub fn activate(&self, token: impl Into<String>) {
        let token = Some(token.into()).filter(|t| !t.is_empty());
        self.send(move |slot| WakeEvent::Window(slot, WindowRequest::Open(token)));
    }
    pub fn close(&self) { self.send(|slot| WakeEvent::Window(slot, WindowRequest::Close)); }
    /// Borrow a raw native handle while alive. Platform thread restrictions still apply;
    /// do not retain an extracted pointer beyond the callback.
    pub fn with_raw_handle<R>(&self, f: impl for<'a> FnOnce(winit::raw_window_handle::WindowHandle<'a>) -> R) -> Result<R, String> {
        let window = self.window()?;
        let handle = window.window_handle().map_err(|e| e.to_string())?;
        Ok(f(handle))
    }
    /// Borrow the display's raw native handle while the window is alive.
    ///
    /// Platform thread restrictions still apply (call on the UI thread). The borrowed
    /// [`DisplayHandle`](crate::raw_window_handle::DisplayHandle) names winit's native display
    /// connection (`wl_display` on Wayland, the Xlib display or XCB connection on X11, etc.), so
    /// protocol objects or event queues attached to the window's surface belong on this display.
    ///
    /// The display connection stays alive only while the event loop runs, not after
    /// [`App::run`](crate::App::run) or [`App::try_run`](crate::App::try_run) returns; closing an
    /// individual window does not close the shared display while other windows or `keep_running`
    /// keep the loop alive. Register [`App::on_display_close`](crate::App::on_display_close) to
    /// destroy foreign proxies or queues bound on this display before the event loop drops windows
    /// and closes the native display.
    ///
    /// Returns `Err("window is closed")` before the native window exists or after it closes, and
    /// on headless or web runs.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Display", (320.0, 200.0), || (), |_, _| el()))
    ///     .on_window(|window| {
    ///         let _ = window.with_raw_display_handle(|display| format!("{:?}", display.as_raw()));
    ///     })
    ///     .run();
    /// ```
    pub fn with_raw_display_handle<R>(
        &self,
        f: impl for<'a> FnOnce(winit::raw_window_handle::DisplayHandle<'a>) -> R,
    ) -> Result<R, String> {
        use winit::raw_window_handle::HasDisplayHandle;
        let window = self.window()?;
        let handle = window.display_handle().map_err(|e| e.to_string())?;
        Ok(f(handle))
    }
}

/// Extracts any leading pre-bind `WindowRequest::Open(Some(token))` before the first `Hide` or
/// `Close`, removing the consumed `Open(Some(_))` events while preserving all other queued events
/// in order. When multiple leading activation tokens were queued, the latest wins.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn extract_startup_activation_token(events: Vec<WakeEvent>) -> (Option<String>, Vec<WakeEvent>) {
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
pub(super) fn native_window_number(window: &Window) -> Option<u32> {
    u32::try_from(crate::platform::macos::ns_window(window)?.windowNumber()).ok().filter(|n| *n != 0)
}
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
pub(super) fn native_window_number(_: &Window) -> Option<u32> { None }

/// Validates `position` for [`WindowHandle::set_pointer_position`] as finite logical window points.
pub(super) fn validate_pointer_position(position: (f64, f64)) -> Result<winit::dpi::LogicalPosition<f64>, String> {
    if !position.0.is_finite() || !position.1.is_finite() {
        return Err("pointer position must be finite".into());
    }
    Ok(winit::dpi::LogicalPosition::new(position.0, position.1))
}

/// Whether the native window should accept pointer hit-testing given `click_through` and `concealed`.
pub(super) const fn accepts_pointer_hittest(click_through: bool, concealed: bool) -> bool { !click_through && !concealed }

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(super) trait ConcealSeam {
    fn is_visible(&self) -> bool;
    fn set_visually_concealed(&mut self, concealed: bool) -> bool;
    fn set_cursor_hittest(&mut self, hittest: bool) -> bool;
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(super) fn apply_conceal_with(native: &NativeWindow, concealed: bool, require_visible: bool, seam: &mut impl ConcealSeam) -> bool {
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
struct NativeConcealSeam<'a> { handle: &'a WindowHandle, window: &'a Window }

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl ConcealSeam for NativeConcealSeam<'_> {
    fn is_visible(&self) -> bool {
        #[cfg(target_os = "macos")] { crate::platform::macos::is_visible(self.window) }
        #[cfg(target_os = "windows")] { crate::platform::win32::is_visible(self.window) }
    }
    fn set_visually_concealed(&mut self, concealed: bool) -> bool {
        #[cfg(target_os = "macos")] { crate::platform::macos::set_alpha(self.window, if concealed { 0.0 } else { f64::from(self.handle.opacity()) }) }
        #[cfg(target_os = "windows")] { crate::platform::win32::set_cloaked(self.window, concealed) }
    }
    fn set_cursor_hittest(&mut self, hittest: bool) -> bool {
        if self.window.set_cursor_hittest(hittest).is_err() { return false; }
        self.handle.reapply_win32_styles(self.window);
        true
    }
}

mod appearance;
mod frame;
mod tabbing;
#[cfg(any(target_os = "macos", test))]
pub(in crate::window) use frame::{MacZoomAction, macos_zoom_action};
#[cfg(any(all(not(target_os = "macos"), not(target_os = "windows"), not(target_arch = "wasm32")), test))]
pub(in crate::window) use frame::outer_to_inner_logical_size;
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(in crate::window) use frame::sanitize_outer_frame;
#[cfg(any(target_os = "windows", test))]
pub(crate) use frame::physical_outer_size_to_logical;
#[cfg(target_os = "windows")]
pub(crate) use frame::sanitize_scale;
#[cfg(any(target_os = "macos", test))]
pub(crate) use frame::top_down_to_appkit_rect;

#[cfg(test)] #[path = "handle_tests.rs"] mod tests;

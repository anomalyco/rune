//! The displays an app can read while it runs: `rune::displays()`.
//!
//! winit reads monitors from the event loop or from any of its windows. Each native window
//! Rune makes is tracked here (weakly), so `displays()` asks the first one still open. With no
//! window open (a tray-only app, a headless run) it gives the displays last read.
use std::cell::RefCell;
#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "x11")))]
use std::sync::Mutex;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use std::sync::{Arc, Weak};

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
use winit::platform::wayland::{ActiveEventLoopExtWayland, WindowExtWayland};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::event_loop::ActiveEventLoop;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::monitor::MonitorHandle;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::window::Window;

use crate::windows::Display;

#[path = "displays/edr.rs"]
#[doc(hidden)] pub mod edr;
#[path = "displays/watch.rs"]
#[doc(hidden)] pub mod watch;
pub use watch::DisplayEvent;
#[doc(hidden)] pub use watch::{DisplayGeometrySnapshot, diff_displays_with_geometry};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use watch::{ActiveSpaceWatch, DisplayWatch};

rune_core::tls::thread_local! {
    /// The native windows made on this thread, to read monitors from.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    static WINDOWS: RefCell<Vec<Weak<Window>>> = const { RefCell::new(Vec::new()) };
    /// The displays last read, for calls while no window is open.
    static LAST: RefCell<Vec<Display>> = const { RefCell::new(Vec::new()) };
}

/// Synchronized primary-display origin (physical px) and scale snapshot published whenever
/// displays are read, allowing off-thread pointer hooks to convert physical coordinates with
/// zero syscalls and zero torn reads across `origin_px` and `scale`.
#[cfg(any(test, feature = "test-hooks", target_os = "windows", all(target_os = "linux", feature = "x11")))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct PrimaryDisplayMetrics {
    #[doc(hidden)] pub origin_px: (i32, i32),
    #[doc(hidden)] pub scale: f64,
}

#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "x11")))]
impl PrimaryDisplayMetrics {
    const DEFAULT: Self = Self { origin_px: (0, 0), scale: 1.0 };
}

#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "x11")))]
static PRIMARY_METRICS: Mutex<PrimaryDisplayMetrics> = Mutex::new(PrimaryDisplayMetrics::DEFAULT);

#[cfg(any(test, feature = "test-hooks", target_os = "windows", all(target_os = "linux", feature = "x11")))]
#[doc(hidden)] pub fn primary_metrics_from(displays: &[Display]) -> Option<PrimaryDisplayMetrics> {
    let primary = displays.iter().find(|d| d.primary).or_else(|| displays.first())?;
    let scale = if primary.scale.is_finite() && primary.scale > 0.0 {
        primary.scale
    } else {
        1.0
    };
    Some(PrimaryDisplayMetrics { origin_px: primary.position, scale })
}

fn publish_primary_metrics(displays: &[Display]) {
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "x11")))]
    {
        let Some(metrics) = primary_metrics_from(displays) else {
            return;
        };
        *crate::sync::lock_unpoisoned(&PRIMARY_METRICS) = metrics;
    }
    #[cfg(not(any(target_os = "windows", all(target_os = "linux", feature = "x11"))))]
    let _ = displays;
}

fn reset_primary_metrics() {
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "x11")))]
    {
        *crate::sync::lock_unpoisoned(&PRIMARY_METRICS) = PrimaryDisplayMetrics::DEFAULT;
    }
}

/// Reads the latest synchronized primary-display `(origin_px, scale)` snapshot without syscalls.
#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "x11")))]
#[doc(hidden)] pub fn primary_display_metrics() -> PrimaryDisplayMetrics {
    *crate::sync::lock_unpoisoned(&PRIMARY_METRICS)
}

/// Forgets the previous run's windows and displays, at the start of a run.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
#[doc(hidden)] pub fn reset() {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    WINDOWS.with(|windows| windows.borrow_mut().clear());
    LAST.with(|last| last.borrow_mut().clear());
    reset_primary_metrics();
}

/// Lets `displays()` read monitors from `window` while it is open.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn track(window: &Arc<Window>) {
    WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        windows.retain(|w| w.strong_count() > 0);
        windows.push(Arc::downgrade(window));
    });
}

/// Keeps `displays` as the displays last read (the headless run's virtual desktop).
#[doc(hidden)] pub fn remember(displays: &[Display]) {
    publish_primary_metrics(displays);
    // Reuses `LAST`'s buffer (as `Vec::clone_from` does) instead of allocating a fresh one on
    // every display change.
    LAST.with(|last| {
        let mut last = last.borrow_mut();
        last.truncate(displays.len());
        let (head, tail) = displays.split_at(last.len());
        last.clone_from_slice(head);
        last.extend_from_slice(tail);
    });
}

/// Saves and restores the thread-local `LAST` display list on drop (including during unwind) so
/// scoped headless `try_run*` calls never leak virtual displays into later calls on the same
/// thread.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
#[must_use = "hold the guard for the duration of the scoped headless run"]
#[doc(hidden)] pub struct DisplaysGuard {
    prev: Vec<Display>,
}

#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
impl DisplaysGuard {
    #[doc(hidden)] pub fn enter() -> Self {
        let prev = LAST.with(|last| last.borrow().clone());
        Self { prev }
    }
}

impl Drop for DisplaysGuard {
    fn drop(&mut self) {
        let prev = std::mem::take(&mut self.prev);
        if prev.is_empty() {
            reset_primary_metrics();
        } else {
            publish_primary_metrics(&prev);
        }
        LAST.with(|last| *last.borrow_mut() = prev);
    }
}

/// The displays connected now, with the fields a `run_windows` factory gets: native id, name,
/// position and size in desktop pixels, scale, and which is primary. Call it on the UI thread
/// (a handler, an update, `on_ready`): each call asks the system again through an open window,
/// so a monitor plugged in after launch can be found and given a window (`open_window` with
/// `WindowOptions::overlay`). It is a query, not a notification; don't call it every frame.
/// With no window open (a headless run, an app with only a tray item) it returns the displays
/// last read: the factory's list, or the headless run's virtual desktop. On another thread it
/// is empty.
pub fn displays() -> Vec<Display> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let window = WINDOWS.with(|windows| windows.borrow().iter().find_map(Weak::upgrade));
        match window {
            Some(window) => collect(&*window),
            None => LAST.with(|last| last.borrow().clone()),
        }
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        LAST.with(|last| last.borrow().clone())
    }
}

/// Scale factor (device pixels per point) of the primary display, if the platform can report it.
///
/// Callable before `run()` and inside `AppSpec::init`, so an app that prepares resolution-dependent
/// content ahead of its first window does not have to guess `2.0`. Once Rune has read displays (in
/// an open window or a headless run, including `--scale` and scripted desktops), this returns the
/// primary display's scale from [`displays`]. Before a window exists, it queries the OS directly on
/// macOS (`NSScreen`), Windows (`GetDpiForMonitor` / `GetDpiForSystem`), and the web
/// (`window.devicePixelRatio`), and returns `None` where no pre-window query is available (such as
/// Linux before a display connection is open, or off the main thread on macOS).
///
/// A window can still open on another monitor or move between screens after launch, so keep the
/// normal re-plan path when `Env::scale` or `Tx::scale` differs.
pub fn primary_display_scale() -> Option<f32> {
    let known = displays();
    if let Some(scale) = primary_scale_from(&known) {
        return Some(scale);
    }
    platform_primary_display_scale().filter(|s| s.is_finite() && *s > 0.0)
}

#[doc(hidden)] pub fn primary_scale_from(list: &[Display]) -> Option<f32> {
    list.iter()
        .find(|d| d.primary)
        .or_else(|| list.first())
        .map(|d| d.scale as f32)
        .filter(|s| s.is_finite() && *s > 0.0)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn platform_primary_display_scale() -> Option<f32> {
    use rune_objc::app_kit::NSScreen;
    use rune_objc::autoreleasepool;
    use rune_objc::foundation::NSThread;

    if !NSThread::is_main_thread() {
        return None;
    }
    autoreleasepool(|| {
        // SAFETY: `NSThread::is_main_thread()` verified we are on the AppKit main thread.
        let screen = unsafe { NSScreen::main_screen() }.or_else(|| {
            // SAFETY: on the AppKit main thread; `+[NSScreen screens]` returns `NSArray<NSScreen>`.
            let screens = unsafe { NSScreen::screens() };
            let first = screens.object_at_index(0)?;
            // SAFETY: every element of `+[NSScreen screens]` is an `NSScreen` instance.
            Some(unsafe { first.cast::<NSScreen>() })
        })?;
        Some(screen.backing_scale_factor() as f32)
    })
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn platform_primary_display_scale() -> Option<f32> {
    use rune_win32::Win32::Foundation::POINT;
    use rune_win32::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
    use rune_win32::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForSystem,
        MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
    };
    // Query under Per-Monitor-V2 so calls before winit sets process DPI awareness still read the
    // true primary monitor DPI without mutating process-wide awareness.
    // SAFETY: `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` is a predefined handle; `prev` is
    // restored immediately after the query if non-null.
    let prev = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // SAFETY: queries the primary monitor handle and its effective DPI into local stack variables.
    let dpi = unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut x = 0u32;
        let mut y = 0u32;
        if !monitor.is_null() && GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) == 0 && x > 0 {
            x
        } else {
            GetDpiForSystem()
        }
    };
    if !prev.is_null() {
        // SAFETY: `prev` was returned by `SetThreadDpiAwarenessContext` on this thread.
        unsafe { SetThreadDpiAwarenessContext(prev); }
    }
    (dpi > 0).then(|| dpi as f32 / 96.0)
}

#[cfg(target_arch = "wasm32")]
fn platform_primary_display_scale() -> Option<f32> {
    web_sys::window().map(|w| w.device_pixel_ratio() as f32)
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_arch = "wasm32")))]
fn platform_primary_display_scale() -> Option<f32> {
    None
}

/// What monitors are read from: the event loop at launch, a window afterwards.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub trait Monitors {
    fn monitors(&self) -> Vec<MonitorHandle>;
    fn primary(&self) -> Option<MonitorHandle>;
    fn wayland(&self) -> bool;
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn wayland_display_addr(&self) -> Option<usize>;
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl Monitors for ActiveEventLoop {
    fn monitors(&self) -> Vec<MonitorHandle> { self.available_monitors().collect() }
    fn primary(&self) -> Option<MonitorHandle> { self.primary_monitor() }
    fn wayland(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        { super::is_wayland(self) }
        #[cfg(target_arch = "wasm32")]
        { false }
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn wayland_display_addr(&self) -> Option<usize> {
        self.wayland_display_ptr().map(|p| p.as_ptr() as usize)
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl Monitors for Window {
    fn monitors(&self) -> Vec<MonitorHandle> { self.available_monitors().collect() }
    fn primary(&self) -> Option<MonitorHandle> { self.primary_monitor() }
    fn wayland(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        { self.is_wayland() }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        { false }
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn wayland_display_addr(&self) -> Option<usize> {
        self.wayland_display_ptr().map(|p| p.as_ptr() as usize)
    }
}

/// Reads the displays from `source` and keeps them as the last read.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn collect(source: &impl Monitors) -> Vec<Display> {
    let displays = read(source);
    remember(&displays);
    displays
}

/// Resolves a monitor's `(position, size, scale)` using Wayland `wl_output` / `zxdg_output_v1`
/// metadata when `native_id` is [`NativeDisplayId::Wayland`](crate::NativeDisplayId::Wayland),
/// and returns `fallback` unchanged on other backends.
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub fn resolve_monitor_geometry(
    native_id: Option<crate::NativeDisplayId>,
    fallback: ((i32, i32), (u32, u32), f64),
    wayland_raw: Option<&crate::platform::wayland::output::RawOutput>,
) -> ((i32, i32), (u32, u32), f64) {
    match native_id {
        Some(crate::NativeDisplayId::Wayland(_)) => {
            let resolved = crate::platform::wayland::output::resolve(
                wayland_raw,
                crate::platform::wayland::output::ResolvedOutput {
                    position: fallback.0,
                    size: fallback.1,
                    scale: fallback.2,
                },
            );
            (resolved.position, resolved.size, resolved.scale)
        }
        _ => fallback,
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn display_from_monitor_id(
    monitor: MonitorHandle,
    id: crate::DisplayId,
    primary: Option<&MonitorHandle>,
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    wayland_raw: Option<&crate::platform::wayland::output::RawOutput>,
) -> Display {
    let fallback = (
        (monitor.position().x, monitor.position().y),
        (monitor.size().width, monitor.size().height),
        monitor.scale_factor(),
    );
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let (position, size, scale) = resolve_monitor_geometry(id.native_id(), fallback, wayland_raw);
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let (position, size, scale) = fallback;
    Display {
        id: Some(id),
        name: monitor.name(),
        position,
        size,
        scale,
        primary: primary.is_some_and(|p| crate::overlay::options::same_monitor(p, &monitor)),
    }
}

/// Resolves the [`Display`] that `window` currently occupies (via `window.current_monitor()`),
/// applying the same Wayland `wl_output` / `zxdg_output_v1` resolution as [`displays`].
///
/// Returns `None` when the window is not on any monitor yet (for example on Wayland before the
/// compositor maps the surface onto an output, or on web).
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn for_window(window: &Window) -> Option<Display> {
    let monitor = window.current_monitor()?;
    let wayland = window.wayland();
    let id = crate::DisplayId::from_monitor(monitor.clone(), wayland);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let wayland_outputs = wayland
        .then(|| window.wayland_display_addr())
        .flatten()
        .map(crate::platform::wayland::output::query)
        .unwrap_or_default();
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let wayland_raw = match id.native_id() {
        Some(crate::NativeDisplayId::Wayland(output_id)) => wayland_outputs.get(&output_id),
        _ => None,
    };
    let primary = window.primary_monitor();
    Some(display_from_monitor_id(
        monitor,
        id,
        primary.as_ref(),
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        wayland_raw,
    ))
}

/// Reads the displays from `source` using `watch`'s live Wayland output metadata.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn read_from_wayland_watch(
    source: &impl Monitors,
    watch: &crate::platform::wayland::output::OutputWatch,
) -> Vec<Display> {
    let wayland_outputs = watch.committed_map();
    let primary = source.primary();
    source
        .monitors()
        .into_iter()
        .filter_map(|m| {
            let id = crate::DisplayId::from_monitor(m.clone(), true);
            let raw = match id.native_id() {
                // Skip outputs that have not received their first `wl_output.done` yet; the
                // subsequent `done` bumps `outputs_generation` and triggers the next read.
                Some(crate::NativeDisplayId::Wayland(output_id)) => {
                    Some(wayland_outputs.get(&output_id)?)
                }
                _ => None,
            };
            Some(display_from_monitor_id(m, id, primary.as_ref(), raw))
        })
        .collect()
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn read(source: &impl Monitors) -> Vec<Display> {
    let wayland = source.wayland();
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let wayland_outputs = wayland
        .then(|| source.wayland_display_addr())
        .flatten()
        .map(crate::platform::wayland::output::query)
        .unwrap_or_default();
    let primary = source.primary();
    source
        .monitors()
        .into_iter()
        .map(|m| {
            let id = crate::DisplayId::from_monitor(m.clone(), wayland);
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            let wayland_raw = match id.native_id() {
                Some(crate::NativeDisplayId::Wayland(output_id)) => wayland_outputs.get(&output_id),
                _ => None,
            };
            display_from_monitor_id(
                m,
                id,
                primary.as_ref(),
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                wayland_raw,
            )
        })
        .collect()
}

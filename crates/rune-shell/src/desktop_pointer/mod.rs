//! Opt-in, non-consuming global desktop pointer observation across screens.
//!
//! [`observe_desktop_pointer`] and [`AppHandle::observe_desktop_pointer`](crate::AppHandle::observe_desktop_pointer)
//! let desktop apps (such as rulers, color pickers, magnifiers, and click-through measurement
//! guides) receive desktop-wide pointer motion and mouse button transitions at exact event-time
//! coordinates without polling or consuming input delivered to Rune windows or other apps.
//!
//! # Coordinates
//!
//! Every [`DesktopPointerEvent`] reports `(x, y)` in **top-down global logical points** relative
//! to the primary display's top-left corner (`+X` right, `+Y` down). Coordinates can be negative
//! on secondary monitors positioned to the left of or above the primary display.
//!
//! On macOS and Windows, coordinates are exact OS event-time coordinates (`NSEvent` screen
//! location and `MSLLHOOKSTRUCT::pt`). On X11, `XI2` raw events (`XIRawEvent`) do not carry
//! root screen coordinates in the protocol, so Rune seeds the root position on connect, refreshes
//! it on `RAW_MOTION`, and reuses that cached root position on `RAW_BUTTON_PRESS` /
//! `RAW_BUTTON_RELEASE` (avoiding a post-click roundtrip race).
//!
//! # Threading & lifetime
//!
//! - Subscriptions may be created and dropped from any thread once a native desktop Rune event
//!   loop is running ([`DesktopPointerSubscription`] is `Send + Sync`).
//! - Callbacks always run on Rune's event-loop thread, never inside an OS low-level hook or
//!   background reader thread.
//! - OS monitors are installed lazily on the first active subscription (`0 -> 1`), torn down
//!   immediately when the last subscription drops (`1 -> 0`), and always stopped on exit before
//!   [`App::on_display_close`](crate::App::on_display_close).
//!
//! # Platform support
//!
//! | Platform | Support | Mechanism |
//! | --- | --- | --- |
//! | macOS | Supported | Non-consuming `NSEvent` global + local mouse monitors (no Accessibility prompt) |
//! | Windows | Supported | Shared `WH_MOUSE_LL` hook thread + bounded FIFO ring + coalesced event-loop wake |
//! | Linux (X11) | Supported (with `x11` feature) | Private XInput2 (`XI2`) raw pointer connection + bounded FIFO ring |
//! | Linux (Wayland / XWayland) | Unsupported | Returns [`DesktopPointerError::Unsupported`] |
//! | Web (`wasm32`), iOS, Android | Unsupported | Returns [`DesktopPointerError::Unsupported`] |

#[doc(hidden)] pub mod hub;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod win32;
#[cfg(all(target_os = "linux", feature = "x11"))]
#[doc(hidden)] pub mod x11;

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};

use crate::PointerButton;

#[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
#[allow(unused_imports)] use hub::{DispatchMode, Hub, PointerBackend, SampleSink};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use hub::{SampleRing, StampedEvent};

pub use crate::window::desktop_pointer_types::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerKind, DesktopPointerSubscription,
};
#[allow(unused_imports)]
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub use crate::window::desktop_pointer_types::{
    WIN32_WM_LBUTTONDOWN, WIN32_WM_LBUTTONUP, WIN32_WM_MBUTTONDOWN, WIN32_WM_MBUTTONUP,
    WIN32_WM_MOUSEMOVE, WIN32_WM_RBUTTONDOWN, WIN32_WM_RBUTTONUP, WIN32_WM_XBUTTONDOWN,
    WIN32_WM_XBUTTONUP, is_win32_pointer_message, win32_message_kind, win32_xbutton,
};
#[allow(unused_imports)]
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "x11")))]
#[doc(hidden)] pub use crate::window::desktop_pointer_types::x11_button;

/// Returns `true` when non-consuming global desktop pointer observation is supported on this
/// platform and display session.
///
/// Returns `true` on macOS, Windows, and pure Linux X11 sessions (when compiled with the `x11`
/// feature). Returns `false` on Wayland (including XWayland inside a Wayland session), Linux
/// builds without `x11`, web (`wasm32`), iOS, and Android.
pub fn desktop_pointer_supported() -> bool {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        true
    }
    #[cfg(all(target_os = "linux", feature = "x11"))]
    {
        x11::is_supported(EVENT_LOOP_WAYLAND.load(Ordering::Acquire))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11"))))]
    {
        false
    }
}

/// Opts in to non-consuming desktop-wide pointer motion and mouse button observation across all
/// displays.
///
/// `on_event` is always invoked on Rune's event-loop thread. Hold the returned
/// [`DesktopPointerSubscription`] for as long as you want to receive events; dropping it
/// immediately stops delivery and tears down the OS monitor once no subscriptions remain.
///
/// Returns:
/// - [`DesktopPointerError::Unsupported`] on unsupported platforms or Wayland sessions.
/// - [`DesktopPointerError::NotRunning`] before `App::run`, after exit, or in headless runs.
/// - [`DesktopPointerError::PermissionDenied`] or [`DesktopPointerError::Backend`] if the OS
///   monitor cannot be installed.
///
/// ```no_run
/// use rune::{DesktopPointerKind, observe_desktop_pointer};
///
/// let _sub = observe_desktop_pointer(|ev| {
///     if matches!(ev.kind, DesktopPointerKind::Down(_)) {
///         let (x, y) = ev.position();
///         println!("click at ({x}, {y})");
///     }
/// });
/// ```
pub fn observe_desktop_pointer(
    on_event: impl FnMut(DesktopPointerEvent) + Send + 'static,
) -> Result<DesktopPointerSubscription, DesktopPointerError> {
    if !desktop_pointer_supported() {
        return Err(DesktopPointerError::Unsupported);
    }
    subscribe_desktop_pointer_boxed(Box::new(on_event))
}

#[doc(hidden)] pub fn observe_desktop_pointer_boxed(
    on_event: Box<dyn FnMut(DesktopPointerEvent) + Send + 'static>,
) -> Result<DesktopPointerSubscription, DesktopPointerError> {
    if !desktop_pointer_supported() {
        return Err(DesktopPointerError::Unsupported);
    }
    subscribe_desktop_pointer_boxed(on_event)
}

#[doc(hidden)] pub fn subscribe_desktop_pointer_boxed(
    on_event: Box<dyn FnMut(DesktopPointerEvent) + Send + 'static>,
) -> Result<DesktopPointerSubscription, DesktopPointerError> {
    #[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
    {
        global_hub().subscribe(on_event)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11"))))]
    {
        let _ = on_event;
        Err(DesktopPointerError::Unsupported)
    }
}

/// Tracks whether the active Linux event loop is connected to Wayland.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub static EVENT_LOOP_WAYLAND: AtomicBool = AtomicBool::new(false);

/// Guard holding the native desktop event loop's active pointer-observation lifetime.
///
/// Dropping this guard invokes [`shutdown`] so OS monitors and hook threads always tear down on
/// normal exit, early error return, or panic unwind.
#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
#[must_use = "hold RunningGuard for the duration of EventLoop::run_app"]
#[doc(hidden)] pub struct RunningGuard;

#[cfg(not(target_arch = "wasm32"))]
impl Drop for RunningGuard {
    fn drop(&mut self) {
        shutdown();
    }
}

/// Marks Rune's native event loop as running without constructing a [`RunningGuard`] (used by
/// [`crate::window::shell_hooks::desktop_pointer_enter_running`], which owns its own RAII guard).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn enter_running_raw(
    wayland_loop: bool,
    send_wake: Arc<dyn Fn() -> bool + Send + Sync>,
) {
    EVENT_LOOP_WAYLAND.store(wayland_loop, Ordering::Release);
    #[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
    global_hub().enter_running(send_wake);
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11"))))]
    let _ = send_wake;
}

/// Marks Rune's native event loop as running and registers the waker used by off-thread backends
/// (Windows / X11) to deliver [`WakeEvent::DesktopPointer`](crate::window::WakeEvent::DesktopPointer).
#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
#[doc(hidden)] pub fn enter_running(
    wayland_loop: bool,
    send_wake: Arc<dyn Fn() -> bool + Send + Sync>,
) -> RunningGuard {
    enter_running_raw(wayland_loop, send_wake);
    RunningGuard
}

/// Stops all active desktop pointer subscriptions, drops their closures, and tears down any
/// installed OS pointer monitors.
///
/// Called on exit strictly before `App::on_display_close` and again from [`RunningGuard::drop`].
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn shutdown() {
    EVENT_LOOP_WAYLAND.store(false, Ordering::Release);
    #[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
    global_hub().shutdown();
}

/// Drains buffered off-thread desktop pointer samples on Rune's event-loop thread.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn drain() {
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "x11")))]
    global_hub().drain();
}

/// Returns `true` while at least one active X11 desktop pointer subscriber is registered.
#[cfg(all(target_os = "linux", feature = "x11"))]
#[doc(hidden)] pub fn has_active_subscribers() -> bool {
    global_hub().has_live_subscribers()
}

#[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
#[doc(hidden)] pub struct PlatformBackend;

#[cfg(target_os = "macos")]
impl PointerBackend for PlatformBackend {
    type Handle = macos::MacMonitorHandle;
    const MODE: DispatchMode = DispatchMode::Direct;

    fn start(
        &self,
        generation: u64,
        on_sample: SampleSink,
    ) -> Result<Self::Handle, DesktopPointerError> {
        macos::start(generation, on_sample)
    }

    fn stop(&self, handle: Self::Handle) {
        macos::stop(handle);
    }

    fn can_drive_pending_start(&self) -> bool {
        macos::is_main_thread()
    }

    fn drive_pending_start(&self) -> bool {
        macos::drive_pending_on_main()
    }

    fn shutdown_backend(&self) {
        macos::shutdown();
    }
}

#[cfg(target_os = "windows")]
impl PointerBackend for PlatformBackend {
    type Handle = win32::Win32Handle;
    const MODE: DispatchMode = DispatchMode::Queued;

    fn start(
        &self,
        _generation: u64,
        on_sample: SampleSink,
    ) -> Result<Self::Handle, DesktopPointerError> {
        win32::start(on_sample)
    }

    fn stop(&self, handle: Self::Handle) {
        win32::stop(handle);
    }
}

#[cfg(all(target_os = "linux", feature = "x11"))]
impl PointerBackend for PlatformBackend {
    type Handle = x11::X11Handle;
    const MODE: DispatchMode = DispatchMode::Queued;

    fn start(
        &self,
        _generation: u64,
        on_sample: SampleSink,
    ) -> Result<Self::Handle, DesktopPointerError> {
        x11::start(EVENT_LOOP_WAYLAND.load(Ordering::Acquire), on_sample)
    }

    fn stop(&self, handle: Self::Handle) {
        x11::stop(handle);
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11")))]
#[doc(hidden)] pub fn global_hub() -> &'static Arc<Hub<PlatformBackend>> {
    static HUB: OnceLock<Arc<Hub<PlatformBackend>>> = OnceLock::new();
    HUB.get_or_init(|| Hub::new(PlatformBackend))
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn global_is_running() -> bool {
    global_hub().is_running()
}

/// Converts a bottom-up AppKit screen point `(x, y)` into top-down global logical points using
/// the primary display's height in AppKit points.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn flip_appkit_y(x: f64, y: f64, primary_height: f64) -> (f32, f32) {
    (x as f32, (primary_height - y) as f32)
}

/// Converts physical desktop pixel coordinates `(px, py)` into top-down global logical points
/// relative to the primary display's physical `origin_px` and backing `scale`.
#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "windows", all(target_os = "linux", feature = "x11"))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn physical_to_logical(
    px: i32,
    py: i32,
    origin_px: (i32, i32),
    scale: f64,
) -> (f32, f32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    (
        ((i64::from(px) - i64::from(origin_px.0)) as f64 / scale) as f32,
        ((i64::from(py) - i64::from(origin_px.1)) as f64 / scale) as f32,
    )
}

/// Maps macOS `NSEvent::buttonNumber` to Rune's [`PointerButton`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn macos_button(button_number: isize) -> PointerButton {
    match button_number {
        0 => PointerButton::Primary,
        1 => PointerButton::Secondary,
        2 => PointerButton::Middle,
        3 => PointerButton::Back,
        4 => PointerButton::Forward,
        n => PointerButton::Other(n as u16),
    }
}

/// Linux display-session probe used to distinguish pure X11 from Wayland (including
/// XWayland-in-Wayland), matching `shortcuts::LinuxEnv`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "x11"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct LinuxSessionEnv<'a> {
    /// Whether Rune's own event loop is connected to Wayland.
    #[doc(hidden)] pub wayland_loop: bool,
    #[doc(hidden)] pub session_type: Option<&'a str>,
    #[doc(hidden)] pub wayland_display: Option<&'a str>,
    #[doc(hidden)] pub display: Option<&'a str>,
}

#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "x11"))), allow(dead_code))]
impl LinuxSessionEnv<'_> {
    /// True when the desktop session is Wayland (including an XWayland app inside Wayland).
    #[doc(hidden)] pub fn wayland_session(self) -> bool {
        if self.wayland_loop {
            return true;
        }
        match self.session_type.map(str::trim) {
            Some(t) if t.eq_ignore_ascii_case("wayland") => true,
            Some(t) if t.eq_ignore_ascii_case("x11") => false,
            _ => self.wayland_display.is_some_and(|d| !d.trim().is_empty()),
        }
    }

    /// True only for a pure X11 desktop session with a non-empty `DISPLAY`.
    #[doc(hidden)] pub fn x11_supported(self) -> bool {
        !self.wayland_session() && self.display.is_some_and(|d| !d.trim().is_empty())
    }
}

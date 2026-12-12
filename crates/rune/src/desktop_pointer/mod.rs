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

mod hub;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod win32;
#[cfg(all(target_os = "linux", x11))]
mod x11;

use std::error::Error;
use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", x11)))]
use std::sync::OnceLock;

use crate::PointerButton;

#[cfg(any(test, target_os = "macos", target_os = "windows", all(target_os = "linux", x11)))]
use hub::{DispatchMode, Hub, PointerBackend, SampleSink};
use hub::Unsubscribe;
#[cfg(test)]
use hub::{SampleRing, StampedEvent};

/// Kind of desktop-wide pointer event observed by [`observe_desktop_pointer`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DesktopPointerKind {
    /// The desktop pointer moved (including mouse drags while a button is held).
    Move,
    /// A mouse button was pressed.
    Down(PointerButton),
    /// A mouse button was released.
    Up(PointerButton),
}

/// A non-consuming desktop-wide pointer sample in top-down global logical points.
///
/// `(x, y)` is measured from the primary display's top-left corner (`+X` right, `+Y` down).
/// Negative coordinates are valid on secondary monitors positioned left of or above the primary
/// display.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopPointerEvent {
    /// Horizontal position in top-down global logical points (`+X` right).
    pub x: f32,
    /// Vertical position in top-down global logical points (`+Y` down).
    pub y: f32,
    /// Motion or mouse-button transition kind.
    pub kind: DesktopPointerKind,
}

impl DesktopPointerEvent {
    /// Creates a pointer motion event at top-down global logical point `(x, y)`.
    #[inline]
    pub const fn move_to(x: f32, y: f32) -> Self {
        Self { x, y, kind: DesktopPointerKind::Move }
    }

    /// Creates a mouse button press event at top-down global logical point `(x, y)`.
    #[inline]
    pub const fn down(x: f32, y: f32, button: PointerButton) -> Self {
        Self { x, y, kind: DesktopPointerKind::Down(button) }
    }

    /// Creates a mouse button release event at top-down global logical point `(x, y)`.
    #[inline]
    pub const fn up(x: f32, y: f32, button: PointerButton) -> Self {
        Self { x, y, kind: DesktopPointerKind::Up(button) }
    }

    /// Global top-down logical pointer coordinates `(x, y)`.
    #[inline]
    pub const fn position(self) -> (f32, f32) {
        (self.x, self.y)
    }

    /// Mouse button involved in this transition, or `None` for [`DesktopPointerKind::Move`].
    #[inline]
    pub const fn button(self) -> Option<PointerButton> {
        match self.kind {
            DesktopPointerKind::Move => None,
            DesktopPointerKind::Down(button) | DesktopPointerKind::Up(button) => Some(button),
        }
    }
}

/// Why [`observe_desktop_pointer`] or
/// [`AppHandle::observe_desktop_pointer`](crate::AppHandle::observe_desktop_pointer) failed.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopPointerError {
    /// Global pointer observation is unavailable on this platform or display session (Wayland,
    /// XWayland-in-Wayland, web, iOS, Android, or Linux builds without the `x11` feature).
    Unsupported,
    /// The operating system denied permission to install the global pointer monitor.
    PermissionDenied,
    /// No native desktop Rune event loop is currently running (before `App::run`, after exit, or
    /// in headless mode).
    NotRunning,
    /// The platform backend failed to install or initialize its pointer monitor.
    Backend(String),
}

impl fmt::Display for DesktopPointerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => {
                f.write_str("desktop pointer observation is unsupported on this platform or session")
            }
            Self::PermissionDenied => {
                f.write_str("permission denied to observe global desktop pointer events")
            }
            Self::NotRunning => {
                f.write_str("desktop pointer observation requires a running native Rune event loop")
            }
            Self::Backend(detail) => write!(f, "desktop pointer backend error: {detail}"),
        }
    }
}

impl Error for DesktopPointerError {}

/// Guard returned by [`observe_desktop_pointer`] and
/// [`AppHandle::observe_desktop_pointer`](crate::AppHandle::observe_desktop_pointer).
///
/// Dropping this guard from any thread (including re-entrantly inside its own callback)
/// immediately stops delivery to that subscription. Dropping the last active subscription tears
/// down the underlying OS pointer monitor.
#[must_use = "dropping DesktopPointerSubscription immediately stops observing the desktop pointer"]
pub struct DesktopPointerSubscription {
    id: u64,
    hub: Arc<dyn Unsubscribe>,
}

impl DesktopPointerSubscription {
    #[cfg_attr(
        not(any(test, target_os = "macos", target_os = "windows", all(target_os = "linux", x11))),
        allow(dead_code)
    )]
    pub(in crate::desktop_pointer) fn new(id: u64, hub: Arc<dyn Unsubscribe>) -> Self {
        Self { id, hub }
    }
}

impl fmt::Debug for DesktopPointerSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopPointerSubscription").finish_non_exhaustive()
    }
}

impl Drop for DesktopPointerSubscription {
    fn drop(&mut self) {
        self.hub.unsubscribe(self.id);
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DesktopPointerSubscription>();
};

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
    #[cfg(all(target_os = "linux", x11))]
    {
        x11::is_supported(EVENT_LOOP_WAYLAND.load(Ordering::Acquire))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", x11))))]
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
    #[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", x11)))]
    {
        global_hub().subscribe(Box::new(on_event))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", x11))))]
    {
        let _ = on_event;
        Err(DesktopPointerError::Unsupported)
    }
}

/// Tracks whether the active Linux event loop is connected to Wayland.
#[cfg(not(target_arch = "wasm32"))]
static EVENT_LOOP_WAYLAND: AtomicBool = AtomicBool::new(false);

/// Guard holding the native desktop event loop's active pointer-observation lifetime.
///
/// Dropping this guard invokes [`shutdown`] so OS monitors and hook threads always tear down on
/// normal exit, early error return, or panic unwind.
#[cfg(not(target_arch = "wasm32"))]
#[must_use = "hold RunningGuard for the duration of EventLoop::run_app"]
pub(crate) struct RunningGuard;

#[cfg(not(target_arch = "wasm32"))]
impl Drop for RunningGuard {
    fn drop(&mut self) {
        shutdown();
    }
}

/// Marks Rune's native event loop as running and registers the waker used by off-thread backends
/// (Windows / X11) to deliver [`WakeEvent::DesktopPointer`](crate::window::WakeEvent::DesktopPointer).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn enter_running(
    wayland_loop: bool,
    send_wake: Arc<dyn Fn() -> bool + Send + Sync>,
) -> RunningGuard {
    EVENT_LOOP_WAYLAND.store(wayland_loop, Ordering::Release);
    #[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", x11)))]
    global_hub().enter_running(send_wake);
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", x11))))]
    let _ = send_wake;
    RunningGuard
}

/// Stops all active desktop pointer subscriptions, drops their closures, and tears down any
/// installed OS pointer monitors.
///
/// Called on exit strictly before `App::on_display_close` and again from [`RunningGuard::drop`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn shutdown() {
    EVENT_LOOP_WAYLAND.store(false, Ordering::Release);
    #[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", x11)))]
    global_hub().shutdown();
}

/// Drains buffered off-thread desktop pointer samples on Rune's event-loop thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn drain() {
    #[cfg(any(target_os = "windows", all(target_os = "linux", x11)))]
    global_hub().drain();
}

/// Returns `true` while at least one active X11 desktop pointer subscriber is registered.
#[cfg(all(target_os = "linux", x11))]
pub(crate) fn has_active_subscribers() -> bool {
    global_hub().has_live_subscribers()
}

#[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", x11)))]
struct PlatformBackend;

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

#[cfg(all(target_os = "linux", x11))]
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

#[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", x11)))]
fn global_hub() -> &'static Arc<Hub<PlatformBackend>> {
    static HUB: OnceLock<Arc<Hub<PlatformBackend>>> = OnceLock::new();
    HUB.get_or_init(|| Hub::new(PlatformBackend))
}

#[cfg(target_os = "macos")]
pub(super) fn global_is_running() -> bool {
    global_hub().is_running()
}

/// Converts a bottom-up AppKit screen point `(x, y)` into top-down global logical points using
/// the primary display's height in AppKit points.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn flip_appkit_y(x: f64, y: f64, primary_height: f64) -> (f32, f32) {
    (x as f32, (primary_height - y) as f32)
}

/// Converts physical desktop pixel coordinates `(px, py)` into top-down global logical points
/// relative to the primary display's physical `origin_px` and backing `scale`.
#[cfg_attr(
    not(any(test, target_os = "windows", all(target_os = "linux", x11))),
    allow(dead_code)
)]
pub(crate) fn physical_to_logical(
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
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn macos_button(button_number: isize) -> PointerButton {
    match button_number {
        0 => PointerButton::Primary,
        1 => PointerButton::Secondary,
        2 => PointerButton::Middle,
        3 => PointerButton::Back,
        4 => PointerButton::Forward,
        n => PointerButton::Other(n as u16),
    }
}

/// Maps Win32 `HIWORD(MSLLHOOKSTRUCT.mouseData)` for `WM_XBUTTONDOWN`/`WM_XBUTTONUP` to
/// Rune's [`PointerButton`].
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn win32_xbutton(hiword: u16) -> PointerButton {
    match hiword {
        1 => PointerButton::Back,
        2 => PointerButton::Forward,
        n => PointerButton::Other(n),
    }
}

/// Win32 message IDs observed by the shared `WH_MOUSE_LL` hook.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN32_WM_MOUSEMOVE: u32 = 0x0200;
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN32_WM_LBUTTONDOWN: u32 = 0x0201;
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN32_WM_LBUTTONUP: u32 = 0x0202;
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN32_WM_RBUTTONDOWN: u32 = 0x0204;
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN32_WM_RBUTTONUP: u32 = 0x0205;
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN32_WM_MBUTTONDOWN: u32 = 0x0207;
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN32_WM_MBUTTONUP: u32 = 0x0208;
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN32_WM_XBUTTONDOWN: u32 = 0x020B;
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN32_WM_XBUTTONUP: u32 = 0x020C;

/// Whether a Win32 `WH_MOUSE_LL` message ID corresponds to pointer motion or a mouse button edge.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn is_win32_pointer_message(message: u32) -> bool {
    matches!(
        message,
        WIN32_WM_MOUSEMOVE
            | WIN32_WM_LBUTTONDOWN
            | WIN32_WM_LBUTTONUP
            | WIN32_WM_RBUTTONDOWN
            | WIN32_WM_RBUTTONUP
            | WIN32_WM_MBUTTONDOWN
            | WIN32_WM_MBUTTONUP
            | WIN32_WM_XBUTTONDOWN
            | WIN32_WM_XBUTTONUP
    )
}

/// Maps a Win32 `WH_MOUSE_LL` message ID and `MSLLHOOKSTRUCT::mouseData` to [`DesktopPointerKind`].
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn win32_message_kind(message: u32, mouse_data: u32) -> Option<DesktopPointerKind> {
    let xbtn = ((mouse_data >> 16) & 0xFFFF) as u16;
    match message {
        WIN32_WM_MOUSEMOVE => Some(DesktopPointerKind::Move),
        WIN32_WM_LBUTTONDOWN => Some(DesktopPointerKind::Down(PointerButton::Primary)),
        WIN32_WM_LBUTTONUP => Some(DesktopPointerKind::Up(PointerButton::Primary)),
        WIN32_WM_RBUTTONDOWN => Some(DesktopPointerKind::Down(PointerButton::Secondary)),
        WIN32_WM_RBUTTONUP => Some(DesktopPointerKind::Up(PointerButton::Secondary)),
        WIN32_WM_MBUTTONDOWN => Some(DesktopPointerKind::Down(PointerButton::Middle)),
        WIN32_WM_MBUTTONUP => Some(DesktopPointerKind::Up(PointerButton::Middle)),
        WIN32_WM_XBUTTONDOWN => Some(DesktopPointerKind::Down(win32_xbutton(xbtn))),
        WIN32_WM_XBUTTONUP => Some(DesktopPointerKind::Up(win32_xbutton(xbtn))),
        _ => None,
    }
}

/// Maps an X11 / XI2 raw button detail to Rune's [`PointerButton`], skipping scroll wheel
/// buttons (`4..=7`).
#[cfg_attr(not(any(test, all(target_os = "linux", x11))), allow(dead_code))]
pub(crate) fn x11_button(detail: u32) -> Option<PointerButton> {
    match detail {
        0 => None,
        1 => Some(PointerButton::Primary),
        2 => Some(PointerButton::Middle),
        3 => Some(PointerButton::Secondary),
        4..=7 => None,
        8 => Some(PointerButton::Back),
        9 => Some(PointerButton::Forward),
        n => Some(PointerButton::Other(n as u16)),
    }
}

/// Linux display-session probe used to distinguish pure X11 from Wayland (including
/// XWayland-in-Wayland), matching `shortcuts::LinuxEnv`.
#[cfg_attr(not(any(test, all(target_os = "linux", x11))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LinuxSessionEnv<'a> {
    /// Whether Rune's own event loop is connected to Wayland.
    pub(crate) wayland_loop: bool,
    pub(crate) session_type: Option<&'a str>,
    pub(crate) wayland_display: Option<&'a str>,
    pub(crate) display: Option<&'a str>,
}

#[cfg_attr(not(any(test, all(target_os = "linux", x11))), allow(dead_code))]
impl LinuxSessionEnv<'_> {
    /// True when the desktop session is Wayland (including an XWayland app inside Wayland).
    pub(crate) fn wayland_session(self) -> bool {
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
    pub(crate) fn x11_supported(self) -> bool {
        !self.wayland_session() && self.display.is_some_and(|d| !d.trim().is_empty())
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
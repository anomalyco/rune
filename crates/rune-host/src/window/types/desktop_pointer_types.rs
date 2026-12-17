//! Pure desktop-pointer observation types and Win32/X11 button classifiers.
//!
//! Kept under `crate::window` (with `pub` / `pub(crate)` re-exports in `crate::desktop_pointer`)
//! so `platform::win32::pointer`, `platform::x11::pointer`, and `crate::app` do not depend back
//! on the `desktop_pointer` backend module.

#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt;
#[cfg(feature = "desktop-shell")]
use std::sync::Arc;

use crate::PointerButton;

/// Subscription teardown handle implemented by `crate::desktop_pointer`'s hub.
#[cfg(feature = "desktop-shell")]
#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11"))),
    allow(dead_code)
)]
#[doc(hidden)] pub trait Unsubscribe: Send + Sync {
    fn unsubscribe(&self, id: u64);
}

/// Kind of desktop-wide pointer event observed by
/// [`observe_desktop_pointer`](crate::observe_desktop_pointer).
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
    #[doc(hidden)]
    pub const fn from_parts(x: f32, y: f32, kind: DesktopPointerKind) -> Self {
        Self { x, y, kind }
    }
}

impl DesktopPointerEvent {
    /// Creates a pointer motion event at top-down global logical point `(x, y)`.
    #[inline]
    pub const fn move_to(x: f32, y: f32) -> Self {
        Self {
            x,
            y,
            kind: DesktopPointerKind::Move,
        }
    }

    /// Creates a mouse button press event at top-down global logical point `(x, y)`.
    #[inline]
    pub const fn down(x: f32, y: f32, button: PointerButton) -> Self {
        Self {
            x,
            y,
            kind: DesktopPointerKind::Down(button),
        }
    }

    /// Creates a mouse button release event at top-down global logical point `(x, y)`.
    #[inline]
    pub const fn up(x: f32, y: f32, button: PointerButton) -> Self {
        Self {
            x,
            y,
            kind: DesktopPointerKind::Up(button),
        }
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

/// Why [`observe_desktop_pointer`](crate::observe_desktop_pointer) or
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
            Self::Unsupported => f.write_str(
                "desktop pointer observation is unsupported on this platform or session",
            ),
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

/// Guard returned by [`observe_desktop_pointer`](crate::observe_desktop_pointer) and
/// [`AppHandle::observe_desktop_pointer`](crate::AppHandle::observe_desktop_pointer).
///
/// Dropping this guard from any thread (including re-entrantly inside its own callback)
/// immediately stops delivery to that subscription. Dropping the last active subscription tears
/// down the underlying OS pointer monitor.
#[must_use = "dropping DesktopPointerSubscription immediately stops observing the desktop pointer"]
pub struct DesktopPointerSubscription {
    #[cfg(feature = "desktop-shell")]
    id: u64,
    #[cfg(feature = "desktop-shell")]
    hub: Arc<dyn Unsubscribe>,
    #[cfg(not(feature = "desktop-shell"))]
    _private: (),
}

#[cfg(feature = "desktop-shell")]
impl DesktopPointerSubscription {
    #[cfg_attr(
        not(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn new(id: u64, hub: Arc<dyn Unsubscribe>) -> Self {
        Self { id, hub }
    }
}

impl fmt::Debug for DesktopPointerSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopPointerSubscription")
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "desktop-shell")]
impl Drop for DesktopPointerSubscription {
    fn drop(&mut self) {
        self.hub.unsubscribe(self.id);
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DesktopPointerSubscription>();
};

/// Maps Win32 `HIWORD(MSLLHOOKSTRUCT.mouseData)` for `WM_XBUTTONDOWN`/`WM_XBUTTONUP` to
/// Rune's [`PointerButton`].
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub fn win32_xbutton(hiword: u16) -> PointerButton {
    match hiword {
        1 => PointerButton::Back,
        2 => PointerButton::Forward,
        n => PointerButton::Other(n),
    }
}

/// Win32 message IDs observed by the shared `WH_MOUSE_LL` hook.
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const WIN32_WM_MOUSEMOVE: u32 = 0x0200;
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const WIN32_WM_LBUTTONDOWN: u32 = 0x0201;
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const WIN32_WM_LBUTTONUP: u32 = 0x0202;
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const WIN32_WM_RBUTTONDOWN: u32 = 0x0204;
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const WIN32_WM_RBUTTONUP: u32 = 0x0205;
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const WIN32_WM_MBUTTONDOWN: u32 = 0x0207;
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const WIN32_WM_MBUTTONUP: u32 = 0x0208;
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const WIN32_WM_XBUTTONDOWN: u32 = 0x020B;
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub const WIN32_WM_XBUTTONUP: u32 = 0x020C;

/// Whether a Win32 `WH_MOUSE_LL` message ID corresponds to pointer motion or a mouse button edge.
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub fn is_win32_pointer_message(message: u32) -> bool {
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
#[cfg(any(all(any(test, feature = "test-hooks"), feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub fn win32_message_kind(message: u32, mouse_data: u32) -> Option<DesktopPointerKind> {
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
#[cfg(any(
    all(any(test, feature = "test-hooks"), feature = "desktop-shell"),
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"),
))]
#[doc(hidden)] pub fn x11_button(detail: u32) -> Option<PointerButton> {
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

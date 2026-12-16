//! Lean compile-time stub for `crate::desktop_pointer` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::error::Error;
use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use crate::input::canvas_input::PointerButton;

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DesktopPointerKind {
    Move,
    Down(PointerButton),
    Up(PointerButton),
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopPointerEvent {
    pub x: f32,
    pub y: f32,
    pub kind: DesktopPointerKind,
}

impl DesktopPointerEvent {
    #[inline]
    pub const fn move_to(x: f32, y: f32) -> Self {
        Self { x, y, kind: DesktopPointerKind::Move }
    }

    #[inline]
    pub const fn down(x: f32, y: f32, button: PointerButton) -> Self {
        Self { x, y, kind: DesktopPointerKind::Down(button) }
    }

    #[inline]
    pub const fn up(x: f32, y: f32, button: PointerButton) -> Self {
        Self { x, y, kind: DesktopPointerKind::Up(button) }
    }

    #[inline]
    pub const fn position(self) -> (f32, f32) {
        (self.x, self.y)
    }

    #[inline]
    pub const fn button(self) -> Option<PointerButton> {
        match self.kind {
            DesktopPointerKind::Move => None,
            DesktopPointerKind::Down(button) | DesktopPointerKind::Up(button) => Some(button),
        }
    }
}

#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopPointerError {
    Unsupported,
    PermissionDenied,
    NotRunning,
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

#[must_use = "dropping DesktopPointerSubscription immediately stops observing the desktop pointer"]
pub struct DesktopPointerSubscription(());

impl fmt::Debug for DesktopPointerSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopPointerSubscription").finish_non_exhaustive()
    }
}

#[inline(always)]
pub fn desktop_pointer_supported() -> bool {
    false
}

#[inline(always)]
pub fn observe_desktop_pointer(
    _on_event: impl FnMut(DesktopPointerEvent) + Send + 'static,
) -> Result<DesktopPointerSubscription, DesktopPointerError> {
    Err(DesktopPointerError::Unsupported)
}

#[cfg(not(target_arch = "wasm32"))]
#[must_use = "hold RunningGuard for the duration of EventLoop::run_app"]
pub(crate) struct RunningGuard;

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub(crate) fn enter_running(
    _wayland_loop: bool,
    _send_wake: Arc<dyn Fn() -> bool + Send + Sync>,
) -> RunningGuard {
    RunningGuard
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub(crate) fn shutdown() {}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub(crate) fn drain() {}

#[cfg(all(target_os = "linux", x11))]
#[inline(always)]
pub(crate) fn has_active_subscribers() -> bool {
    false
}

#[cfg(target_os = "windows")]
pub(crate) fn is_win32_pointer_message(message: u32) -> bool {
    matches!(
        message,
        0x0200 | 0x0201 | 0x0202 | 0x0204 | 0x0205 | 0x0207 | 0x0208 | 0x020B | 0x020C
    )
}

#[cfg(target_os = "windows")]
pub(crate) fn win32_message_kind(message: u32, mouse_data: u32) -> Option<DesktopPointerKind> {
    let xbtn = match ((mouse_data >> 16) & 0xFFFF) as u16 {
        1 => PointerButton::Back,
        2 => PointerButton::Forward,
        n => PointerButton::Other(n),
    };
    match message {
        0x0200 => Some(DesktopPointerKind::Move),
        0x0201 => Some(DesktopPointerKind::Down(PointerButton::Primary)),
        0x0202 => Some(DesktopPointerKind::Up(PointerButton::Primary)),
        0x0204 => Some(DesktopPointerKind::Down(PointerButton::Secondary)),
        0x0205 => Some(DesktopPointerKind::Up(PointerButton::Secondary)),
        0x0207 => Some(DesktopPointerKind::Down(PointerButton::Middle)),
        0x0208 => Some(DesktopPointerKind::Up(PointerButton::Middle)),
        0x020B => Some(DesktopPointerKind::Down(xbtn)),
        0x020C => Some(DesktopPointerKind::Up(xbtn)),
        _ => None,
    }
}

#[cfg(all(target_os = "linux", x11))]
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

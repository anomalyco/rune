//! Lean compile-time stub for `crate::desktop_pointer` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

pub use crate::window::desktop_pointer_types::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerKind, DesktopPointerSubscription,
};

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
#[doc(hidden)] pub struct RunningGuard;

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn enter_running(
    _wayland_loop: bool,
    _send_wake: Arc<dyn Fn() -> bool + Send + Sync>,
) -> RunningGuard {
    RunningGuard
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn shutdown() {}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn drain() {}

#[cfg(all(target_os = "linux", feature = "x11"))]
#[inline(always)]
#[doc(hidden)] pub fn has_active_subscribers() -> bool {
    false
}

#[allow(unused_imports)]
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use crate::window::desktop_pointer_types::{
    is_win32_pointer_message, win32_message_kind,
};

#[allow(unused_imports)]
#[cfg(all(target_os = "linux", feature = "x11"))]
#[doc(hidden)] pub use crate::window::desktop_pointer_types::x11_button;

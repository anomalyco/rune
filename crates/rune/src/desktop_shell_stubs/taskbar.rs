//! Lean compile-time stub for `crate::taskbar` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

pub use crate::window::taskbar_types::{AppBadge, Taskbar, TaskbarProgress};

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[inline(always)]
pub(crate) fn apply_to_window(_window: &winit::window::Window, _state: Taskbar) {}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[inline(always)]
pub(crate) fn remove_window(_window: &winit::window::Window) {}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    #[inline(always)]
    pub(crate) fn register_window_app_id(_window_id: u64, _app_id: &str) {}
}

#[cfg(target_os = "windows")]
pub(crate) mod windows {
    #[allow(unused_imports)]
    pub(crate) use crate::window::taskbar_types::{
        OverlayBadgeKind, overlay_payload, rasterize_badge_bgra,
    };
}

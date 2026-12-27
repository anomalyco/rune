//! Lean compile-time stub for `crate::taskbar` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

pub use crate::window::taskbar_types::{
    Taskbar, TaskbarBadgeStyle, TaskbarIcon, TaskbarIconError, TaskbarProgress,
};

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[inline(always)]
#[doc(hidden)] pub fn apply_to_window(_window: &winit::window::Window, _state: Taskbar) {}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[inline(always)]
#[doc(hidden)] pub fn remove_window(_window: &winit::window::Window) {}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod linux {
    #[inline(always)]
    #[doc(hidden)] pub fn register_window_app_id(_window_id: u64, _app_id: &str) {}
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod windows {
    #[allow(unused_imports)]
    #[doc(hidden)] pub use crate::window::taskbar_types::{
        OverlayBadgeKind, overlay_payload, rasterize_badge_bgra,
    };
}

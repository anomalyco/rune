//! Pure DPI-aware Win32 popup geometry, monitor work-area clamping, anchor flip/slide/resize,
//! and multi-monitor / mixed-DPI coordinate conversion.
//!
//! All math in this module is OS-independent so it runs in unit tests across every platform.

#![forbid(unsafe_code)]

pub(crate) use crate::popup::desktop_geometry::{
    DesktopPhysicalRect as PhysicalRect, DesktopWorkArea as MonitorWorkArea,
    ResolvedDesktopPopup as ResolvedWin32Popup, anchor_probe_point as anchor_probe_screen_point,
    physical_to_logical as physical_client_to_logical,
};
use crate::popup::desktop_geometry::{rescale_desktop_popup_rect, resolve_desktop_popup_geometry};
use crate::popup::{PopupAnchorRect, PopupPlacement, sanitize_scale_factor};

/// Standard Windows 100% DPI baseline (`USER_DEFAULT_SCREEN_DPI`).
pub(crate) const WIN32_DEFAULT_DPI: u32 = 96;

/// Converts a Win32 DPI value (`GetDpiForWindow`) into a sanitized logical-to-physical scale
/// factor, falling back to `fallback` when `dpi == 0`.
pub(crate) fn dpi_to_scale(dpi: u32, fallback: f32) -> f32 {
    if dpi > 0 {
        sanitize_scale_factor(dpi as f32 / WIN32_DEFAULT_DPI as f32)
    } else {
        sanitize_scale_factor(fallback)
    }
}

/// Solves `placement` (in immediate-parent client-local logical coordinates) against `work_area`
/// (`MONITORINFO::rcWork` physical desktop pixels) at `scale_factor` (`GetDpiForWindow / 96.0`).
pub(crate) fn resolve_popup_geometry(
    placement: &PopupPlacement,
    parent_client_origin: (i32, i32),
    work_area: MonitorWorkArea,
    scale_factor: f32,
    max_texture_dim: u32,
) -> ResolvedWin32Popup {
    resolve_desktop_popup_geometry(
        placement,
        parent_client_origin,
        work_area,
        scale_factor,
        max_texture_dim.max(1),
    )
}

/// Recomputes a popup's physical size for a new DPI scale factor while preserving its logical size
/// and clamping its physical rect inside `work_area`.
pub(crate) fn rescale_popup_rect(
    current_origin: (i32, i32),
    parent_client_origin: (i32, i32),
    logical_size: (f32, f32),
    work_area: MonitorWorkArea,
    new_scale: f32,
    max_texture_dim: u32,
) -> (PhysicalRect, PopupAnchorRect) {
    rescale_desktop_popup_rect(
        current_origin,
        parent_client_origin,
        logical_size,
        work_area,
        new_scale,
        max_texture_dim.max(1),
    )
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;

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
use crate::popup::desktop_geometry::{
    expand_physical_rect_for_shadow, rescale_desktop_popup_rect, resolve_desktop_popup_geometry,
    shadow_bleed_px,
};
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

/// Solves `placement` on logical card bounds inside `work_area`, then expands `physical_rect`
/// outward by `effective_bleed` logical points on all four sides (pass `0.0` on opaque fallbacks
/// so padding never renders an opaque border).
pub(crate) fn resolve_popup_geometry_with_shadow(
    placement: &PopupPlacement,
    parent_client_origin: (i32, i32),
    work_area: MonitorWorkArea,
    scale_factor: f32,
    max_texture_dim: u32,
    effective_bleed: f32,
) -> ResolvedWin32Popup {
    let mut resolved = resolve_popup_geometry(
        placement,
        parent_client_origin,
        work_area,
        scale_factor,
        max_texture_dim,
    );
    resolved.physical_rect = expand_physical_rect_for_shadow(
        resolved.physical_rect,
        effective_bleed,
        resolved.scale_factor,
        max_texture_dim.max(1),
    );
    resolved
}

/// Rescales a popup across a DPI change while keeping its logical card aligned and re-applying
/// symmetric `effective_bleed` at `new_scale`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn rescale_popup_rect_with_shadow(
    current_surface_origin: (i32, i32),
    parent_client_origin: (i32, i32),
    logical_size: (f32, f32),
    work_area: MonitorWorkArea,
    old_scale: f32,
    new_scale: f32,
    max_texture_dim: u32,
    effective_bleed: f32,
) -> (PhysicalRect, PopupAnchorRect) {
    let old_pad = shadow_bleed_px(effective_bleed, old_scale) as i32;
    let card_origin = (
        current_surface_origin.0.saturating_add(old_pad),
        current_surface_origin.1.saturating_add(old_pad),
    );
    let (card_phys, logical_rect) = rescale_popup_rect(
        card_origin,
        parent_client_origin,
        logical_size,
        work_area,
        new_scale,
        max_texture_dim,
    );
    let surface_phys = expand_physical_rect_for_shadow(
        card_phys,
        effective_bleed,
        new_scale,
        max_texture_dim.max(1),
    );
    (surface_phys, logical_rect)
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;

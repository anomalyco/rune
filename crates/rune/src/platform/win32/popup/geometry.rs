//! Pure DPI-aware Win32 popup geometry, monitor work-area clamping, anchor flip/slide/resize,
//! and multi-monitor / mixed-DPI coordinate conversion.
//!
//! All math in this module is OS-independent so it runs in unit tests across every platform.

use crate::popup::{
    PopupAnchorRect, PopupConstraintAdjustment, PopupPlacement, sanitize_scale_factor,
};

/// Standard Windows 100% DPI baseline (`USER_DEFAULT_SCREEN_DPI`).
pub(crate) const WIN32_DEFAULT_DPI: u32 = 96;

/// Physical desktop rectangle in device pixels (`(x, y)` may be negative on monitors positioned
/// left of or above the primary display).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct PhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl PhysicalRect {
    pub(crate) const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[cfg(test)]
    pub(crate) const fn right(self) -> i64 {
        self.x as i64 + self.width as i64
    }

    #[cfg(test)]
    pub(crate) const fn bottom(self) -> i64 {
        self.y as i64 + self.height as i64
    }
}

/// Monitor usable work area (`MONITORINFO::rcWork`, excluding taskbar and docked app bars) in
/// physical desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MonitorWorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl MonitorWorkArea {
    pub(crate) const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub(crate) const fn width(self) -> u32 {
        let span = self.right as i64 - self.left as i64;
        if span > 0 { span as u32 } else { 0 }
    }

    pub(crate) const fn height(self) -> u32 {
        let span = self.bottom as i64 - self.top as i64;
        if span > 0 { span as u32 } else { 0 }
    }

    pub(crate) const fn is_non_empty(self) -> bool {
        self.width() > 0 && self.height() > 0
    }
}

/// Resolved Win32 popup geometry in both physical desktop coordinates (for `CreateWindowExW` /
/// `SetWindowPos`) and immediate-parent client-local logical coordinates (for `PopupHost`
/// configure notifications and nested child accumulation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ResolvedWin32Popup {
    pub physical_rect: PhysicalRect,
    pub logical_rect: PopupAnchorRect,
    pub scale_factor: f32,
    #[cfg(test)]
    pub flipped_x: bool,
    #[cfg(test)]
    pub flipped_y: bool,
    #[cfg(test)]
    pub slid_x: bool,
    #[cfg(test)]
    pub slid_y: bool,
    #[cfg(test)]
    pub resized_x: bool,
    #[cfg(test)]
    pub resized_y: bool,
}

/// Converts a Win32 DPI value (`GetDpiForWindow`) into a sanitized logical-to-physical scale
/// factor, falling back to `fallback` when `dpi == 0`.
pub(crate) fn dpi_to_scale(dpi: u32, fallback: f32) -> f32 {
    if dpi > 0 {
        sanitize_scale_factor(dpi as f32 / WIN32_DEFAULT_DPI as f32)
    } else {
        sanitize_scale_factor(fallback)
    }
}

/// Converts a physical desktop origin `(x, y)` and client-local logical point `(lx, ly)` at
/// `scale_factor` into a physical desktop probe point (used to select the anchor's monitor via
/// `MonitorFromPoint`).
pub(crate) fn anchor_probe_screen_point(
    parent_client_origin: (i32, i32),
    anchor_rect: PopupAnchorRect,
    scale_factor: f32,
) -> (i32, i32) {
    let scale = sanitize_scale_factor(scale_factor);
    let dx = (anchor_rect.center_x() * scale).round();
    let dy = (anchor_rect.center_y() * scale).round();
    let px = (i64::from(parent_client_origin.0) + dx as i64).clamp(i32::MIN as i64, i32::MAX as i64)
        as i32;
    let py = (i64::from(parent_client_origin.1) + dy as i64).clamp(i32::MIN as i64, i32::MAX as i64)
        as i32;
    (px, py)
}

/// Clamps a physical interval `[pos, pos + len]` inside `[min_bound, max_bound]` when sliding or
/// rounding correction is allowed. Returns `(clamped_pos, clamped_len)`.
fn clamp_physical_axis(
    pos: i64,
    len: u32,
    min_bound: i64,
    max_bound: i64,
    allow_slide: bool,
    allow_resize: bool,
    was_logically_unconstrained: bool,
) -> (i32, u32) {
    let avail = (max_bound - min_bound).max(1);
    let mut final_len = len.max(1) as i64;
    if (allow_resize || was_logically_unconstrained) && final_len > avail {
        final_len = avail;
    }
    let mut final_pos = pos;
    if allow_slide || was_logically_unconstrained {
        if final_pos + final_len > max_bound {
            final_pos = max_bound - final_len;
        }
        if final_pos < min_bound {
            final_pos = min_bound;
        }
    }
    let clamped_x = final_pos.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    let clamped_len = final_len.clamp(1, i32::MAX as i64) as u32;
    (clamped_x, clamped_len)
}

/// Solves `placement` (expressed in immediate-parent client-local logical coordinates) against
/// `work_area` (physical desktop pixels) using `parent_client_origin` (physical desktop pixels of
/// the immediate parent's client-area top-left) and `scale_factor` (`GetDpiForWindow / 96.0`).
///
/// Precedence matches Wayland `xdg_positioner`: **1) Flip, 2) Slide, 3) Resize**, followed by a
/// physical pixel clamp that eliminates fractional-DPI rounding spillover (for example 125%/150%/175%)
/// against the monitor's taskbar/work-area edges.
pub(crate) fn resolve_popup_geometry(
    placement: &PopupPlacement,
    parent_client_origin: (i32, i32),
    work_area: MonitorWorkArea,
    scale_factor: f32,
    max_texture_dim: u32,
) -> ResolvedWin32Popup {
    let scale = sanitize_scale_factor(scale_factor);
    let max_dim = max_texture_dim.max(1);

    let usable_logical = if work_area.is_non_empty() {
        PopupAnchorRect::new(
            (i64::from(work_area.left) - i64::from(parent_client_origin.0)) as f32 / scale,
            (i64::from(work_area.top) - i64::from(parent_client_origin.1)) as f32 / scale,
            work_area.width() as f32 / scale,
            work_area.height() as f32 / scale,
        )
    } else {
        // Degenerate empty work area: keep requested placement unclipped.
        PopupAnchorRect::new(-1e6, -1e6, 2e6, 2e6)
    };

    let resolved = placement.resolve_in_bounds(usable_logical, scale);
    let rect = resolved.rect();
    let raw_x = i64::from(parent_client_origin.0) + (rect.x() * scale).round() as i64;
    let raw_y = i64::from(parent_client_origin.1) + (rect.y() * scale).round() as i64;
    let (raw_w, raw_h) = resolved.physical_size();
    let capped_w = raw_w.clamp(1, max_dim);
    let capped_h = raw_h.clamp(1, max_dim);

    let constraints = placement.get_constraints();
    let (phys_x, phys_w, phys_y, phys_h) = if work_area.is_non_empty() {
        let log_unconstrained_x =
            rect.x() >= usable_logical.x() - 0.5 && rect.right() <= usable_logical.right() + 0.5;
        let log_unconstrained_y =
            rect.y() >= usable_logical.y() - 0.5 && rect.bottom() <= usable_logical.bottom() + 0.5;
        let (x, w) = clamp_physical_axis(
            raw_x,
            capped_w,
            i64::from(work_area.left),
            i64::from(work_area.right),
            constraints.contains(PopupConstraintAdjustment::SLIDE_X),
            constraints.contains(PopupConstraintAdjustment::RESIZE_X),
            log_unconstrained_x,
        );
        let (y, h) = clamp_physical_axis(
            raw_y,
            capped_h,
            i64::from(work_area.top),
            i64::from(work_area.bottom),
            constraints.contains(PopupConstraintAdjustment::SLIDE_Y),
            constraints.contains(PopupConstraintAdjustment::RESIZE_Y),
            log_unconstrained_y,
        );
        (x, w.min(max_dim), y, h.min(max_dim))
    } else {
        (
            raw_x.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            capped_w,
            raw_y.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            capped_h,
        )
    };

    let physical_rect = PhysicalRect::new(phys_x, phys_y, phys_w, phys_h);
    let logical_rect = PopupAnchorRect::new(
        (i64::from(phys_x) - i64::from(parent_client_origin.0)) as f32 / scale,
        (i64::from(phys_y) - i64::from(parent_client_origin.1)) as f32 / scale,
        (phys_w as f32 / scale).max(1.0),
        (phys_h as f32 / scale).max(1.0),
    );

    ResolvedWin32Popup {
        physical_rect,
        logical_rect,
        scale_factor: scale,
        #[cfg(test)]
        flipped_x: resolved.flipped_x(),
        #[cfg(test)]
        flipped_y: resolved.flipped_y(),
        #[cfg(test)]
        slid_x: resolved.slid_x() || phys_x as i64 != raw_x,
        #[cfg(test)]
        slid_y: resolved.slid_y() || phys_y as i64 != raw_y,
        #[cfg(test)]
        resized_x: resolved.resized_x() || phys_w != raw_w,
        #[cfg(test)]
        resized_y: resolved.resized_y() || phys_h != raw_h,
    }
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
    let scale = sanitize_scale_factor(new_scale);
    let max_dim = max_texture_dim.max(1);
    let phys_w = (logical_size.0.max(1.0) * scale)
        .round()
        .clamp(1.0, max_dim as f32) as u32;
    let phys_h = (logical_size.1.max(1.0) * scale)
        .round()
        .clamp(1.0, max_dim as f32) as u32;
    let (x, w, y, h) = if work_area.is_non_empty() {
        let (x, w) = clamp_physical_axis(
            i64::from(current_origin.0),
            phys_w,
            i64::from(work_area.left),
            i64::from(work_area.right),
            true,
            true,
            true,
        );
        let (y, h) = clamp_physical_axis(
            i64::from(current_origin.1),
            phys_h,
            i64::from(work_area.top),
            i64::from(work_area.bottom),
            true,
            true,
            true,
        );
        (x, w.min(max_dim), y, h.min(max_dim))
    } else {
        (current_origin.0, phys_w, current_origin.1, phys_h)
    };
    let physical = PhysicalRect::new(x, y, w, h);
    let logical = PopupAnchorRect::new(
        (i64::from(x) - i64::from(parent_client_origin.0)) as f32 / scale,
        (i64::from(y) - i64::from(parent_client_origin.1)) as f32 / scale,
        (w as f32 / scale).max(1.0),
        (h as f32 / scale).max(1.0),
    );
    (physical, logical)
}

/// Converts Win32 physical client coordinates `(px, py)` (from `WM_MOUSEMOVE` / `WM_*BUTTON*` or
/// `ScreenToClient`) into finite popup-local logical points at `scale_factor`.
pub(crate) fn physical_client_to_logical(px: i32, py: i32, scale_factor: f32) -> (f32, f32) {
    let scale = sanitize_scale_factor(scale_factor);
    (px as f32 / scale, py as f32 / scale)
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;

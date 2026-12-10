//! Pure X11 popup geometry, multi-monitor RandR / `_NET_WORKAREA` clamping, anchor
//! flip/slide/resize placement, and HiDPI coordinate conversion.
//!
//! Kept free of `x11rb` imports so unit tests execute across every host OS.

use crate::popup::{
    PopupAnchorRect, PopupConstraintAdjustment, PopupPlacement, sanitize_scale_factor,
};

/// Maximum X11 protocol window width/height (`u16::MAX`, minus headroom to stay strictly positive).
pub(crate) const MAX_X11_WINDOW_DIM: u32 = u16::MAX as u32;

/// Physical X11 root-window pixel rectangle for a popup window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct X11Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl X11Rect {
    pub(crate) const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub(crate) const fn right(self) -> i64 {
        self.x as i64 + self.width as i64
    }

    pub(crate) const fn bottom(self) -> i64 {
        self.y as i64 + self.height as i64
    }

    /// True when root-window pixel `(px, py)` lies inside `[x, x+width) x [y, y+height)`.
    pub(crate) const fn contains_point(self, px: i32, py: i32) -> bool {
        let px = px as i64;
        let py = py as i64;
        px >= self.x as i64 && px < self.right() && py >= self.y as i64 && py < self.bottom()
    }

    /// Clamps coordinates and dimensions into X11 wire-protocol `CreateWindow` / `ConfigureWindow`
    /// (`i16` position, non-zero `u16` extent) ranges.
    #[cfg_attr(not(any(test, x11)), allow(dead_code))]
    pub(crate) fn to_x11_coords(self) -> (i16, i16, u16, u16) {
        let x = self.x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let y = self.y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let w = self.width.clamp(1, MAX_X11_WINDOW_DIM) as u16;
        let h = self.height.clamp(1, MAX_X11_WINDOW_DIM) as u16;
        (x, y, w, h)
    }
}

/// Monitor or EWMH usable work area in physical X11 root-window pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct X11WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl X11WorkArea {
    pub(crate) const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub(crate) const fn from_xywh(x: i32, y: i32, width: u32, height: u32) -> Self {
        let right = (x as i64 + width as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let bottom = (y as i64 + height as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        Self {
            left: x,
            top: y,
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

    pub(crate) const fn contains_point(self, px: i32, py: i32) -> bool {
        self.is_non_empty()
            && px >= self.left
            && px < self.right
            && py >= self.top
            && py < self.bottom
    }

    fn center_dist_sq(self, px: i32, py: i32) -> i128 {
        let cx = i128::from(self.left) + i128::from(self.right);
        let cy = i128::from(self.top) + i128::from(self.bottom);
        let dx = i128::from(px) * 2 - cx;
        let dy = i128::from(py) * 2 - cy;
        dx * dx + dy * dy
    }
}

/// Complete resolved X11 popup placement in physical root-window pixels and immediate-parent
/// logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ResolvedX11Popup {
    pub physical_rect: X11Rect,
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

/// Computes the physical root-window pixel center of `anchor_rect` relative to `parent_root_origin`.
pub(crate) fn anchor_probe_root_point(
    parent_root_origin: (i32, i32),
    anchor_rect: PopupAnchorRect,
    scale_factor: f32,
) -> (i32, i32) {
    let scale = sanitize_scale_factor(scale_factor);
    let dx = (anchor_rect.center_x() * scale).round();
    let dy = (anchor_rect.center_y() * scale).round();
    let px = (i64::from(parent_root_origin.0) + dx as i64).clamp(i32::MIN as i64, i32::MAX as i64)
        as i32;
    let py = (i64::from(parent_root_origin.1) + dy as i64).clamp(i32::MIN as i64, i32::MAX as i64)
        as i32;
    (px, py)
}

/// Selects the RandR monitor containing `probe`, falling back to the valid monitor whose center is
/// closest to `probe`.
pub(crate) fn pick_x11_monitor(
    probe: (i32, i32),
    monitors: &[X11WorkArea],
) -> Option<X11WorkArea> {
    if let Some(&containing) = monitors
        .iter()
        .find(|m| m.contains_point(probe.0, probe.1))
    {
        return Some(containing);
    }
    monitors
        .iter()
        .copied()
        .filter(|m| m.is_non_empty())
        .min_by_key(|m| m.center_dist_sq(probe.0, probe.1))
}

/// Intersects a RandR monitor's bounds with `_NET_WORKAREA` when the intersection is non-empty,
/// respecting panels/docks without collapsing secondary monitors outside `_NET_WORKAREA`.
pub(crate) fn intersect_net_workarea(
    monitor: X11WorkArea,
    net_workarea: Option<X11WorkArea>,
) -> X11WorkArea {
    let Some(wa) = net_workarea.filter(|w| w.is_non_empty()) else {
        return monitor;
    };
    let clipped = X11WorkArea::new(
        monitor.left.max(wa.left),
        monitor.top.max(wa.top),
        monitor.right.min(wa.right),
        monitor.bottom.min(wa.bottom),
    );
    if clipped.is_non_empty() {
        clipped
    } else {
        monitor
    }
}

/// Converts window-local X11 physical coordinates `(px, py)` into logical Rune coordinates.
pub(crate) fn physical_to_logical(px: i32, py: i32, scale_factor: f32) -> (f32, f32) {
    let scale = sanitize_scale_factor(scale_factor);
    (px as f32 / scale, py as f32 / scale)
}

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
    let clamped_pos = final_pos.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    let clamped_len = final_len.clamp(1, MAX_X11_WINDOW_DIM as i64) as u32;
    (clamped_pos, clamped_len)
}

/// Solves `placement` (expressed in immediate-parent client-local logical coordinates) against
/// `work_area` (physical X11 root pixels) with Wayland/Win32-equivalent precedence
/// (**1) Flip, 2) Slide, 3) Resize**), capping dimensions to `min(max_texture_dim, u16::MAX)`.
pub(crate) fn resolve_x11_popup_geometry(
    placement: &PopupPlacement,
    parent_root_origin: (i32, i32),
    work_area: X11WorkArea,
    scale_factor: f32,
    max_texture_dim: u32,
) -> Option<ResolvedX11Popup> {
    if !placement.is_valid() || max_texture_dim == 0 {
        return None;
    }
    let scale = sanitize_scale_factor(scale_factor);
    let max_dim = max_texture_dim.clamp(1, MAX_X11_WINDOW_DIM);

    let usable_logical = if work_area.is_non_empty() {
        PopupAnchorRect::new(
            (i64::from(work_area.left) - i64::from(parent_root_origin.0)) as f32 / scale,
            (i64::from(work_area.top) - i64::from(parent_root_origin.1)) as f32 / scale,
            work_area.width() as f32 / scale,
            work_area.height() as f32 / scale,
        )
    } else {
        PopupAnchorRect::new(-1e6, -1e6, 2e6, 2e6)
    };

    let resolved = placement.resolve_in_bounds(usable_logical, scale);
    let rect = resolved.rect();
    let raw_x = i64::from(parent_root_origin.0) + (rect.x() * scale).round() as i64;
    let raw_y = i64::from(parent_root_origin.1) + (rect.y() * scale).round() as i64;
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

    let physical_rect = X11Rect::new(phys_x, phys_y, phys_w, phys_h);
    let logical_rect = PopupAnchorRect::new(
        (i64::from(phys_x) - i64::from(parent_root_origin.0)) as f32 / scale,
        (i64::from(phys_y) - i64::from(parent_root_origin.1)) as f32 / scale,
        (phys_w as f32 / scale).max(1.0),
        (phys_h as f32 / scale).max(1.0),
    );

    Some(ResolvedX11Popup {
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
        resized_x: resolved.resized_x() || phys_w != capped_w,
        #[cfg(test)]
        resized_y: resolved.resized_y() || phys_h != capped_h,
    })
}

/// Recomputes a popup's physical pixel dimensions at `new_scale` preserving its top-left origin.
pub(crate) fn rescale_x11_popup_rect(
    current: X11Rect,
    logical_size: (f32, f32),
    new_scale: f32,
    max_texture_dim: u32,
) -> X11Rect {
    let scale = sanitize_scale_factor(new_scale);
    let max_dim = max_texture_dim.clamp(1, MAX_X11_WINDOW_DIM);
    let w = (logical_size.0.max(1.0) * scale)
        .round()
        .clamp(1.0, max_dim as f32) as u32;
    let h = (logical_size.1.max(1.0) * scale)
        .round()
        .clamp(1.0, max_dim as f32) as u32;
    X11Rect::new(current.x, current.y, w, h)
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;
//! Pure X11 popup geometry, multi-monitor RandR / `_NET_WORKAREA` clamping, anchor
//! flip/slide/resize placement, and HiDPI coordinate conversion.
//!
//! Kept free of `x11rb` imports so unit tests execute across every host OS.

#![forbid(unsafe_code)]

use crate::popup::PopupPlacement;
#[doc(hidden)] pub use crate::popup::desktop_geometry::{
    DesktopPhysicalRect as X11Rect, DesktopWorkArea as X11WorkArea,
    ResolvedDesktopPopup as ResolvedX11Popup, anchor_probe_point as anchor_probe_root_point,
    physical_to_logical,
};
use crate::popup::desktop_geometry::{
    effective_shadow_insets, expand_physical_rect_for_shadow, rescale_desktop_popup_rect,
    resolve_desktop_popup_geometry, shadow_bleed_px,
};

/// Maximum X11 protocol window width/height (`u16::MAX`).
#[doc(hidden)] pub const MAX_X11_WINDOW_DIM: u32 = u16::MAX as u32;

impl X11Rect {
    /// True when root-window pixel `(px, py)` lies inside `[x, x+width) x [y, y+height)`.
    #[doc(hidden)] pub const fn contains_point(self, px: i32, py: i32) -> bool {
        let px = px as i64;
        let py = py as i64;
        px >= self.x as i64 && px < self.right() && py >= self.y as i64 && py < self.bottom()
    }

    /// Clamps coordinates and dimensions into X11 wire-protocol `CreateWindow` / `ConfigureWindow`
    /// (`i16` position, non-zero `u16` extent) ranges.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
    #[doc(hidden)] pub fn to_x11_coords(self) -> (i16, i16, u16, u16) {
        let x = self.x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let y = self.y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let w = self.width.clamp(1, MAX_X11_WINDOW_DIM) as u16;
        let h = self.height.clamp(1, MAX_X11_WINDOW_DIM) as u16;
        (x, y, w, h)
    }
}

impl X11WorkArea {
    #[doc(hidden)] pub fn from_xywh(x: i32, y: i32, width: u32, height: u32) -> Self {
        let right = (x as i64 + width as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let bottom = (y as i64 + height as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        Self {
            left: x,
            top: y,
            right,
            bottom,
        }
    }

    #[doc(hidden)] pub const fn contains_point(self, px: i32, py: i32) -> bool {
        self.is_non_empty()
            && px >= self.left
            && px < self.right
            && py >= self.top
            && py < self.bottom
    }

    #[doc(hidden)] pub fn center_dist_sq(self, px: i32, py: i32) -> i128 {
        let cx = i128::from(self.left) + i128::from(self.right);
        let cy = i128::from(self.top) + i128::from(self.bottom);
        let dx = i128::from(px) * 2 - cx;
        let dy = i128::from(py) * 2 - cy;
        dx * dx + dy * dy
    }
}

/// Selects the RandR monitor containing `probe`, falling back to the valid monitor whose center is
/// closest to `probe`.
#[doc(hidden)] pub fn pick_x11_monitor(probe: (i32, i32), monitors: &[X11WorkArea]) -> Option<X11WorkArea> {
    if let Some(&containing) = monitors.iter().find(|m| m.contains_point(probe.0, probe.1)) {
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
#[doc(hidden)] pub fn intersect_net_workarea(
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

/// Solves `placement` (expressed in immediate-parent client-local logical coordinates) against
/// `work_area` (physical X11 root pixels) with Wayland/Win32-equivalent precedence
/// (**1) Flip, 2) Slide, 3) Resize**), capping dimensions to `min(max_texture_dim, u16::MAX)`.
#[doc(hidden)] pub fn resolve_x11_popup_geometry(
    placement: &PopupPlacement,
    parent_root_origin: (i32, i32),
    work_area: X11WorkArea,
    scale_factor: f32,
    max_texture_dim: u32,
) -> Option<ResolvedX11Popup> {
    if !placement.is_valid() || max_texture_dim == 0 {
        return None;
    }
    Some(resolve_desktop_popup_geometry(
        placement,
        parent_root_origin,
        work_area,
        scale_factor,
        max_texture_dim.clamp(1, MAX_X11_WINDOW_DIM),
    ))
}

/// Recomputes a popup's physical pixel dimensions at `new_scale` preserving its top-left origin.
#[doc(hidden)] pub fn rescale_x11_popup_rect(
    current: X11Rect,
    logical_size: (f32, f32),
    new_scale: f32,
    max_texture_dim: u32,
) -> X11Rect {
    rescale_desktop_popup_rect(
        (current.x, current.y),
        (0, 0),
        logical_size,
        X11WorkArea::new(0, 0, 0, 0),
        new_scale,
        max_texture_dim.clamp(1, MAX_X11_WINDOW_DIM),
    )
    .0
}

/// Solves `placement` on logical card bounds inside `work_area`, then expands `physical_rect`
/// outward by `shadow_insets` ONLY when `translucent` is `true` (32-bit ARGB visual); returns
/// `effective_bleed == 0.0` on 24-bit opaque visuals so padding never draws an opaque rim.
#[doc(hidden)] pub fn resolve_x11_popup_geometry_with_shadow(
    placement: &PopupPlacement,
    parent_root_origin: (i32, i32),
    work_area: X11WorkArea,
    scale_factor: f32,
    max_texture_dim: u32,
    shadow_insets: f32,
    translucent: bool,
) -> Option<(ResolvedX11Popup, f32)> {
    let mut resolved = resolve_x11_popup_geometry(
        placement,
        parent_root_origin,
        work_area,
        scale_factor,
        max_texture_dim,
    )?;
    let requested_bleed = effective_shadow_insets(shadow_insets, translucent);
    let (expanded, effective_bleed) = expand_physical_rect_for_shadow(
        resolved.physical_rect,
        requested_bleed,
        resolved.scale_factor,
        max_texture_dim.clamp(1, MAX_X11_WINDOW_DIM),
    );
    resolved.physical_rect = expanded;
    Some((resolved, effective_bleed))
}

/// Rescales an X11 popup across a scale change while preserving its logical card origin and
/// re-applying uniform `requested_bleed` at `new_scale`, returning `(surface_rect, effective_bleed)`.
#[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn rescale_x11_popup_rect_with_shadow(
    current_surface: X11Rect,
    logical_size: (f32, f32),
    old_scale: f32,
    new_scale: f32,
    max_texture_dim: u32,
    old_effective_bleed: f32,
    requested_bleed: f32,
) -> (X11Rect, f32) {
    let old_pad = shadow_bleed_px(old_effective_bleed, old_scale) as i32;
    let card_origin = X11Rect::new(
        current_surface.x.saturating_add(old_pad),
        current_surface.y.saturating_add(old_pad),
        current_surface.width,
        current_surface.height,
    );
    let card_phys = rescale_x11_popup_rect(card_origin, logical_size, new_scale, max_texture_dim);
    expand_physical_rect_for_shadow(
        card_phys,
        requested_bleed,
        new_scale,
        max_texture_dim.clamp(1, MAX_X11_WINDOW_DIM),
    )
}

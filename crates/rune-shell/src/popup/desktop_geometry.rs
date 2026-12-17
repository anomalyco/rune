//! Shared OS-independent physical desktop popup geometry, monitor work-area clamping, anchor
//! flip/slide/resize solver, and HiDPI coordinate conversion (`Win32` and `X11`).

#![forbid(unsafe_code)]

use crate::popup::{
    PopupAnchorRect, PopupConstraintAdjustment, PopupPlacement, sanitize_scale_factor,
    sanitize_shadow_insets,
};

/// Physical desktop or root-window rectangle in device pixels (`(x, y)` may be negative on
/// monitors positioned left of or above the primary display).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct DesktopPhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl DesktopPhysicalRect {
    #[doc(hidden)] pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[cfg(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)] pub const fn right(self) -> i64 {
        self.x as i64 + self.width as i64
    }

    #[cfg(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)] pub const fn bottom(self) -> i64 {
        self.y as i64 + self.height as i64
    }
}

/// Monitor or EWMH usable work area in physical desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct DesktopWorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl DesktopWorkArea {
    #[doc(hidden)] pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    #[doc(hidden)] pub const fn width(self) -> u32 {
        let span = self.right as i64 - self.left as i64;
        if span > 0 { span as u32 } else { 0 }
    }

    #[doc(hidden)] pub const fn height(self) -> u32 {
        let span = self.bottom as i64 - self.top as i64;
        if span > 0 { span as u32 } else { 0 }
    }

    #[doc(hidden)] pub const fn is_non_empty(self) -> bool {
        self.width() > 0 && self.height() > 0
    }
}

/// Resolved desktop popup geometry in physical desktop pixels and immediate-parent logical
/// coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct ResolvedDesktopPopup {
    pub physical_rect: DesktopPhysicalRect,
    pub logical_rect: PopupAnchorRect,
    pub scale_factor: f32,
    #[cfg(any(test, feature = "test-hooks"))]
    pub flipped_x: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub flipped_y: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub slid_x: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub slid_y: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub resized_x: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub resized_y: bool,
}

/// Computes the physical desktop pixel center of `anchor_rect` relative to `parent_origin` at
/// `scale_factor`.
#[doc(hidden)] pub fn anchor_probe_point(
    parent_origin: (i32, i32),
    anchor_rect: PopupAnchorRect,
    scale_factor: f32,
) -> (i32, i32) {
    let scale = sanitize_scale_factor(scale_factor);
    let dx = (anchor_rect.center_x() * scale).round();
    let dy = (anchor_rect.center_y() * scale).round();
    let px =
        (i64::from(parent_origin.0) + dx as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    let py =
        (i64::from(parent_origin.1) + dy as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    (px, py)
}

/// Converts window-local physical coordinates `(px, py)` into logical Rune points at
/// `scale_factor`.
#[doc(hidden)] pub fn physical_to_logical(px: i32, py: i32, scale_factor: f32) -> (f32, f32) {
    let scale = sanitize_scale_factor(scale_factor);
    (px as f32 / scale, py as f32 / scale)
}

/// Returns effective logical shadow insets: sanitized `requested` only when `translucent` is
/// `true`, and `0.0` on opaque fallbacks so padding never draws an opaque rim.
#[doc(hidden)] pub fn effective_shadow_insets(requested: f32, translucent: bool) -> f32 {
    if translucent {
        sanitize_shadow_insets(requested)
    } else {
        0.0
    }
}

/// Converts logical `effective_bleed` into physical shadow-margin pixels at `scale_factor`.
#[doc(hidden)] pub fn shadow_bleed_px(effective_bleed: f32, scale_factor: f32) -> u32 {
    let bleed = sanitize_shadow_insets(effective_bleed);
    if bleed > 0.0 {
        let scale = sanitize_scale_factor(scale_factor);
        (bleed * scale).round().max(0.0) as u32
    } else {
        0
    }
}

/// Computes a single uniform physical shadow-margin pixel count and its exact matching logical
/// inset (in points) that fits symmetrically on BOTH axes of a `(card_w, card_h)` card inside
/// `max_dim` at `scale_factor`.
///
/// Both axes always clamp together to the same uniform `pad_px` so the physical surface,
/// `PopupHost::effective_shadow_insets`, `PopupContent` viewport (`logical + 2 * effective_bleed`),
/// and nested popup anchor origins remain strictly 1:1 even near texture-dimension limits.
#[doc(hidden)] pub fn uniform_shadow_bleed(
    card_w: u32,
    card_h: u32,
    requested_bleed: f32,
    scale_factor: f32,
    max_dim: u32,
) -> (u32, f32) {
    let scale = sanitize_scale_factor(scale_factor);
    let requested_px = shadow_bleed_px(requested_bleed, scale);
    if requested_px == 0 {
        return (0, 0.0);
    }
    let max_dim = max_dim.max(1);
    let max_pad_x = max_dim.saturating_sub(card_w) / 2;
    let max_pad_y = max_dim.saturating_sub(card_h) / 2;
    let pad_px = requested_px.min(max_pad_x).min(max_pad_y);
    if pad_px == 0 {
        (0, 0.0)
    } else {
        (pad_px, pad_px as f32 / scale)
    }
}

/// Computes physical surface pixel dimensions for a popup whose logical card size is
/// `(logical_w, logical_h)` with symmetric logical `effective_bleed`, matching
/// [`expand_physical_rect_for_shadow`].
#[cfg_attr(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn surface_physical_size(
    logical_w: f32,
    logical_h: f32,
    effective_bleed: f32,
    scale_factor: f32,
    max_dim: u32,
) -> (u32, u32) {
    let scale = sanitize_scale_factor(scale_factor);
    let max_dim = max_dim.max(1);
    let card_w = (logical_w.max(1.0) * scale)
        .round()
        .clamp(1.0, max_dim as f32) as u32;
    let card_h = (logical_h.max(1.0) * scale)
        .round()
        .clamp(1.0, max_dim as f32) as u32;
    let (pad_px, _) = uniform_shadow_bleed(card_w, card_h, effective_bleed, scale, max_dim);
    let pad = pad_px.saturating_mul(2);
    (
        card_w.saturating_add(pad).max(1),
        card_h.saturating_add(pad).max(1),
    )
}

/// Expands a resolved logical-card `DesktopPhysicalRect` outward uniformly on all four sides by
/// [`uniform_shadow_bleed`] without re-clamping against the monitor work area (so flip/slide
/// thresholds stay anchored to the logical card), returning `(expanded_rect, effective_bleed)`.
#[doc(hidden)] pub fn expand_physical_rect_for_shadow(
    card_rect: DesktopPhysicalRect,
    requested_bleed: f32,
    scale_factor: f32,
    max_dim: u32,
) -> (DesktopPhysicalRect, f32) {
    let (pad_px, effective_bleed) = uniform_shadow_bleed(
        card_rect.width,
        card_rect.height,
        requested_bleed,
        scale_factor,
        max_dim,
    );
    if pad_px == 0 {
        return (card_rect, 0.0);
    }
    let expanded = DesktopPhysicalRect::new(
        card_rect.x.saturating_sub(pad_px as i32),
        card_rect.y.saturating_sub(pad_px as i32),
        card_rect.width.saturating_add(pad_px.saturating_mul(2)),
        card_rect.height.saturating_add(pad_px.saturating_mul(2)),
    );
    (expanded, effective_bleed)
}

/// Clamps a physical interval `[pos, pos + len]` inside `[min_bound, max_bound]` when sliding,
/// resizing, or fractional-DPI rounding correction is permitted.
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
    let clamped_len = final_len.clamp(1, i32::MAX as i64) as u32;
    (clamped_pos, clamped_len)
}

/// Solves `placement` (in immediate-parent client-local logical coordinates) against `work_area`
/// (physical desktop pixels) with `xdg_positioner` precedence (**1) Flip, 2) Slide, 3) Resize**),
/// capping physical dimensions to `max_dim.max(1)`.
#[doc(hidden)] pub fn resolve_desktop_popup_geometry(
    placement: &PopupPlacement,
    parent_origin: (i32, i32),
    work_area: DesktopWorkArea,
    scale_factor: f32,
    max_dim: u32,
) -> ResolvedDesktopPopup {
    let scale = sanitize_scale_factor(scale_factor);
    let max_dim = max_dim.max(1);

    let usable_logical = if work_area.is_non_empty() {
        PopupAnchorRect::new(
            (i64::from(work_area.left) - i64::from(parent_origin.0)) as f32 / scale,
            (i64::from(work_area.top) - i64::from(parent_origin.1)) as f32 / scale,
            work_area.width() as f32 / scale,
            work_area.height() as f32 / scale,
        )
    } else {
        PopupAnchorRect::new(-1e6, -1e6, 2e6, 2e6)
    };

    let resolved = placement.resolve_in_bounds(usable_logical, scale);
    let rect = resolved.rect();
    let raw_x = i64::from(parent_origin.0) + (rect.x() * scale).round() as i64;
    let raw_y = i64::from(parent_origin.1) + (rect.y() * scale).round() as i64;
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

    let physical_rect = DesktopPhysicalRect::new(phys_x, phys_y, phys_w, phys_h);
    let logical_rect = PopupAnchorRect::new(
        (i64::from(phys_x) - i64::from(parent_origin.0)) as f32 / scale,
        (i64::from(phys_y) - i64::from(parent_origin.1)) as f32 / scale,
        (phys_w as f32 / scale).max(1.0),
        (phys_h as f32 / scale).max(1.0),
    );

    ResolvedDesktopPopup {
        physical_rect,
        logical_rect,
        scale_factor: scale,
        #[cfg(any(test, feature = "test-hooks"))]
        flipped_x: resolved.flipped_x(),
        #[cfg(any(test, feature = "test-hooks"))]
        flipped_y: resolved.flipped_y(),
        #[cfg(any(test, feature = "test-hooks"))]
        slid_x: resolved.slid_x() || phys_x as i64 != raw_x,
        #[cfg(any(test, feature = "test-hooks"))]
        slid_y: resolved.slid_y() || phys_y as i64 != raw_y,
        #[cfg(any(test, feature = "test-hooks"))]
        resized_x: resolved.resized_x() || phys_w != raw_w,
        #[cfg(any(test, feature = "test-hooks"))]
        resized_y: resolved.resized_y() || phys_h != raw_h,
    }
}

/// Recomputes a popup's physical dimensions for `new_scale` while clamping inside `work_area` when
/// `work_area.is_non_empty()`.
#[doc(hidden)] pub fn rescale_desktop_popup_rect(
    current_origin: (i32, i32),
    parent_origin: (i32, i32),
    logical_size: (f32, f32),
    work_area: DesktopWorkArea,
    new_scale: f32,
    max_dim: u32,
) -> (DesktopPhysicalRect, PopupAnchorRect) {
    let scale = sanitize_scale_factor(new_scale);
    let max_dim = max_dim.max(1);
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
    let physical = DesktopPhysicalRect::new(x, y, w, h);
    let logical = PopupAnchorRect::new(
        (i64::from(x) - i64::from(parent_origin.0)) as f32 / scale,
        (i64::from(y) - i64::from(parent_origin.1)) as f32 / scale,
        (w as f32 / scale).max(1.0),
        (h as f32 / scale).max(1.0),
    );
    (physical, logical)
}

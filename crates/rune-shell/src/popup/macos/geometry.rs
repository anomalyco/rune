//! Pure macOS popup coordinate conversions, multi-display `visibleFrame` flip/clamp solver,
//! Retina drawable sizing, and `NSEvent` wheel translation.
//!
//! Kept free of Objective-C imports so unit tests run natively on both Windows/Linux and macOS.

use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind};
use crate::popup::{
    PopupAnchorRect, PopupPlacement, sanitize_scale_factor, sanitize_shadow_insets,
};
use crate::{GesturePhase, Mods};

/// Default logical points scrolled per notched mouse-wheel line on macOS (matching Rune's
/// `runtime::wheel_delta_routed` baseline when no per-runtime override is set).
#[doc(hidden)] pub const MACOS_WHEEL_LINE_POINTS: f32 = 40.0;

/// Rectangle in AppKit global screen coordinates (origin at bottom-left of primary screen,
/// `+y` pointing upward).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct AppKitRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl AppKitRect {
    #[doc(hidden)] pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub fn right(self) -> f64 {
        self.x + self.width
    }

    #[doc(hidden)] pub fn top(self) -> f64 {
        self.y + self.height
    }

    #[doc(hidden)] pub fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= 0.0
            && self.height >= 0.0
    }

    #[doc(hidden)] pub fn is_non_empty(self) -> bool {
        self.is_valid() && self.width > 0.0 && self.height > 0.0
    }

    /// True when AppKit global screen point `(px, py)` lies inside this rectangle (matching
    /// AppKit's inclusive bottom/left, exclusive top/right hit rule for non-empty frames, with
    /// top-edge tolerance for exact boundary hits).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub fn contains_point(self, px: f64, py: f64) -> bool {
        if !self.is_non_empty() || !px.is_finite() || !py.is_finite() {
            return false;
        }
        px >= self.x && px <= self.right() && py >= self.y && py <= self.top()
    }
}

/// Pure snapshot of an `NSScreen` used for deterministic popup placement and Retina sizing.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct MacScreenMetrics {
    /// Height of `NSScreen::screens()[0].frame()` (the primary screen with the menu bar),
    /// which defines AppKit's global bottom-left Y origin for every connected display.
    pub primary_height: f64,
    /// Full display bounds (`NSScreen.frame`) in AppKit bottom-left coordinates.
    pub frame: AppKitRect,
    /// Usable work area (`NSScreen.visibleFrame`, excluding menu bar and Dock) in AppKit
    /// bottom-left coordinates.
    pub visible_frame: AppKitRect,
    /// Display `backingScaleFactor` (`1.0`, `2.0`, etc.).
    pub backing_scale: f32,
}

impl MacScreenMetrics {
    #[doc(hidden)] pub fn is_valid(self) -> bool {
        self.primary_height.is_finite()
            && self.primary_height > 0.0
            && self.frame.is_non_empty()
            && self.visible_frame.is_non_empty()
    }
}

/// Complete resolved macOS popup placement in parent-local, global top-left, AppKit bottom-left,
/// and Retina physical pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct ResolvedMacPopupFrame {
    /// Logical rect relative to the immediate parent's content top-left (reported via
    /// `BackendEvent::Configured` to `PopupHost`).
    pub parent_local_rect: PopupAnchorRect,
    /// Logical rect in Rune global top-left desktop points (used as origin for nested child popups).
    pub global_top_left: PopupAnchorRect,
    /// Target `NSPanel` frame in AppKit global bottom-left coordinates.
    pub appkit_frame: AppKitRect,
    /// Backing Metal drawable pixel dimensions `(width, height)` at `scale_factor`.
    pub physical_size: (u32, u32),
    /// Sanitized Retina `backingScaleFactor`.
    pub scale_factor: f32,
    pub flipped_x: bool,
    pub flipped_y: bool,
    pub slid_x: bool,
    pub slid_y: bool,
    pub resized_x: bool,
    pub resized_y: bool,
}

/// Converts a Rune top-down global rectangle into AppKit bottom-up global screen coordinates
/// relative to `primary_height` (`NSScreen::screens()[0].frame().size.height`).
#[doc(hidden)] pub fn top_left_to_appkit_rect(primary_height: f64, rect: PopupAnchorRect) -> AppKitRect {
    let w = f64::from(rect.width());
    let h = f64::from(rect.height());
    AppKitRect::new(
        f64::from(rect.x()),
        primary_height - f64::from(rect.y()) - h,
        w,
        h,
    )
}

/// Converts an AppKit bottom-up global screen rectangle into Rune top-down global points
/// relative to `primary_height`.
#[doc(hidden)] pub fn appkit_to_top_left_rect(primary_height: f64, rect: AppKitRect) -> PopupAnchorRect {
    let top_y = primary_height - rect.y - rect.height;
    PopupAnchorRect::new(
        rect.x as f32,
        top_y as f32,
        rect.width as f32,
        rect.height as f32,
    )
}

/// Translates an immediate-parent content-local rectangle into Rune global top-down points.
#[doc(hidden)] pub fn parent_local_to_screen_top_left(
    parent_content_origin: (f32, f32),
    rect: PopupAnchorRect,
) -> PopupAnchorRect {
    PopupAnchorRect::new(
        parent_content_origin.0 + rect.x(),
        parent_content_origin.1 + rect.y(),
        rect.width(),
        rect.height(),
    )
}

/// Translates a Rune global top-down rectangle into immediate-parent content-local points.
#[doc(hidden)] pub fn screen_top_left_to_parent_local(
    parent_content_origin: (f32, f32),
    rect: PopupAnchorRect,
) -> PopupAnchorRect {
    PopupAnchorRect::new(
        rect.x() - parent_content_origin.0,
        rect.y() - parent_content_origin.1,
        rect.width(),
        rect.height(),
    )
}

/// Converts an AppKit `NSEvent::locationInWindow` point (bottom-left origin inside the panel)
/// into Rune top-left panel-local logical points.
#[doc(hidden)] pub fn appkit_window_point_to_local(
    point_x: f64,
    point_y: f64,
    panel_height: f64,
) -> (f32, f32) {
    (point_x as f32, (panel_height - point_y) as f32)
}

/// Converts an AppKit global screen point (`NSEvent::mouseLocation`, bottom-left origin) into
/// Rune top-left logical points relative to `panel_frame`.
#[doc(hidden)] pub fn appkit_screen_point_to_local(
    screen_x: f64,
    screen_y: f64,
    panel_frame: AppKitRect,
) -> (f32, f32) {
    (
        (screen_x - panel_frame.x) as f32,
        (panel_frame.y + panel_frame.height - screen_y) as f32,
    )
}

/// Computes exact Retina backing drawable pixel dimensions clamped to `[1, max_texture_dim]`.
/// Returns `None` when dimensions are non-finite, non-positive, or exceed `max_texture_dim`.
#[doc(hidden)] pub fn physical_drawable_size(
    logical_width: f32,
    logical_height: f32,
    scale_factor: f32,
    max_texture_dim: u32,
) -> Option<(u32, u32)> {
    if !logical_width.is_finite()
        || !logical_height.is_finite()
        || logical_width <= 0.0
        || logical_height <= 0.0
        || max_texture_dim == 0
    {
        return None;
    }
    let scale = sanitize_scale_factor(scale_factor);
    let pw = (logical_width * scale).round();
    let ph = (logical_height * scale).round();
    if !pw.is_finite() || !ph.is_finite() {
        return None;
    }
    let w = pw.max(1.0) as u32;
    let h = ph.max(1.0) as u32;
    if w > max_texture_dim || h > max_texture_dim {
        return None;
    }
    Some((w, h))
}

#[doc(hidden)] pub fn rect_intersection_area(a: PopupAnchorRect, b: PopupAnchorRect) -> f64 {
    let x0 = f64::from(a.x()).max(f64::from(b.x()));
    let y0 = f64::from(a.y()).max(f64::from(b.y()));
    let x1 = f64::from(a.right()).min(f64::from(b.right()));
    let y1 = f64::from(a.bottom()).min(f64::from(b.bottom()));
    let w = (x1 - x0).max(0.0);
    let h = (y1 - y0).max(0.0);
    w * h
}

#[doc(hidden)] pub fn rect_center_dist_sq(a: PopupAnchorRect, b: PopupAnchorRect) -> f64 {
    let dx = f64::from(a.center_x()) - f64::from(b.center_x());
    let dy = f64::from(a.center_y()) - f64::from(b.center_y());
    dx * dx + dy * dy
}

/// Selects the best screen for `anchor_global_top_left`:
/// 1. Screen with largest intersection area with `anchor_global_top_left` (or containing a
///    zero-sized point anchor).
/// 2. Otherwise the valid screen whose center is closest to the anchor's center.
#[doc(hidden)] pub fn pick_screen_for_anchor(
    anchor_global_top_left: PopupAnchorRect,
    screens: &[MacScreenMetrics],
) -> Option<MacScreenMetrics> {
    if !anchor_global_top_left.is_valid() {
        return screens.iter().copied().find(|s| s.is_valid());
    }
    let is_point = anchor_global_top_left.width() == 0.0 || anchor_global_top_left.height() == 0.0;
    let mut best_intersect: Option<(f64, MacScreenMetrics)> = None;
    let mut best_nearest: Option<(f64, MacScreenMetrics)> = None;

    for &screen in screens {
        if !screen.is_valid() {
            continue;
        }
        let screen_top_left = appkit_to_top_left_rect(screen.primary_height, screen.frame);
        if is_point {
            if screen_top_left.contains(
                anchor_global_top_left.center_x(),
                anchor_global_top_left.center_y(),
            ) {
                return Some(screen);
            }
        } else {
            let area = rect_intersection_area(anchor_global_top_left, screen_top_left);
            if area > 0.0 && best_intersect.is_none_or(|(best_area, _)| area > best_area) {
                best_intersect = Some((area, screen));
            }
        }
        let dist = rect_center_dist_sq(anchor_global_top_left, screen_top_left);
        if best_nearest.is_none_or(|(best_dist, _)| dist < best_dist) {
            best_nearest = Some((dist, screen));
        }
    }

    best_intersect.or(best_nearest).map(|(_, s)| s)
}

/// Resolves a Rune [`PopupPlacement`] anchored relative to `parent_content_origin` (in global
/// top-down points) inside `screen.visible_frame`, applying Wayland-equivalent precedence
/// (**Flip -> Slide -> Resize**) strictly on the logical card bounds before expanding
/// `appkit_frame` and `physical_size` outward by `shadow_insets` on all four sides.
#[doc(hidden)] pub fn resolve_macos_popup_frame(
    placement: &PopupPlacement,
    parent_content_origin: (f32, f32),
    screen: MacScreenMetrics,
    max_texture_dim: u32,
    shadow_insets: f32,
) -> Option<ResolvedMacPopupFrame> {
    if !placement.is_valid()
        || !parent_content_origin.0.is_finite()
        || !parent_content_origin.1.is_finite()
        || !screen.is_valid()
    {
        return None;
    }

    let bleed = sanitize_shadow_insets(shadow_insets);
    let scale_factor = sanitize_scale_factor(screen.backing_scale);
    let visible_top_left = appkit_to_top_left_rect(screen.primary_height, screen.visible_frame);
    let usable_area = screen_top_left_to_parent_local(parent_content_origin, visible_top_left);
    let resolved = placement.resolve_in_bounds(usable_area, scale_factor);
    let parent_local_rect = resolved.rect();
    let global_top_left = parent_local_to_screen_top_left(parent_content_origin, parent_local_rect);
    let surface_top_left = if bleed > 0.0 {
        PopupAnchorRect::new(
            global_top_left.x() - bleed,
            global_top_left.y() - bleed,
            global_top_left.width() + bleed * 2.0,
            global_top_left.height() + bleed * 2.0,
        )
    } else {
        global_top_left
    };
    let appkit_frame = top_left_to_appkit_rect(screen.primary_height, surface_top_left);
    let physical_size = physical_drawable_size(
        surface_top_left.width(),
        surface_top_left.height(),
        scale_factor,
        max_texture_dim,
    )?;

    Some(ResolvedMacPopupFrame {
        parent_local_rect,
        global_top_left,
        appkit_frame,
        physical_size,
        scale_factor,
        flipped_x: resolved.flipped_x(),
        flipped_y: resolved.flipped_y(),
        slid_x: resolved.slid_x(),
        slid_y: resolved.slid_y(),
        resized_x: resolved.resized_x(),
        resized_y: resolved.resized_y(),
    })
}

#[inline]
#[doc(hidden)] pub fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Translates macOS `NSEvent` scroll deltas (`scrollingDeltaX`, `scrollingDeltaY`,
/// `hasPreciseScrollingDeltas`) into Rune's host-neutral [`WheelInput`].
#[doc(hidden)] pub fn macos_wheel_input(
    dx: f64,
    dy: f64,
    precise: bool,
    mods: Mods,
    phase: GesturePhase,
    cancelled: bool,
) -> WheelInput {
    let raw_dx = if dx.is_finite() { dx as f32 } else { 0.0 };
    let raw_dy = if dy.is_finite() { dy as f32 } else { 0.0 };
    let (scaled_dx, scaled_dy, ticks, ticks_x, notch) = if precise {
        (raw_dx, raw_dy, CompactOptF32::NONE, CompactOptF32::NONE, false)
    } else {
        (
            raw_dx * MACOS_WHEEL_LINE_POINTS,
            raw_dy * MACOS_WHEEL_LINE_POINTS,
            CompactOptF32::some(clean_zero(raw_dy)),
            CompactOptF32::some(clean_zero(raw_dx)),
            true,
        )
    };
    let (final_dx, final_dy, unrouted_dy) = if mods.shift && scaled_dx == 0.0 && scaled_dy != 0.0 {
        (scaled_dy, 0.0, Some(clean_zero(scaled_dy)))
    } else {
        (scaled_dx, scaled_dy, None)
    };
    WheelInput {
        dx: clean_zero(final_dx),
        dy: clean_zero(final_dy),
        ticks,
        ticks_x,
        unrouted_dy,
        page: false,
        mods,
        phase,
        cancelled,
        precise,
        notch,
        pinch: false,
        source: WheelSourceKind::Known,
    }
}

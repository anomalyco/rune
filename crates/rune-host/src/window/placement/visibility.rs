//! Connected-display visibility filtering for restored window placements (`App::window_placement`,
//! `WindowSpec::window_placement`, `SharedWindowSpec::window_placement`, and recreated hidden
//! windows via `ReopenState`).
//!
//! By default (`OffscreenPlacement::Drop`), when a saved display is no longer connected (external
//! monitor unplugged, laptop lid shut, or desktop layout rearranged), the saved position is
//! dropped so the OS or window manager places the window where a new window would open, while
//! preserving the saved size and maximized or full-screen state. With
//! `OffscreenPlacement::ClampToNearest`, the frame is instead clamped onto the most-overlapping
//! (or nearest) connected display and shrunk proportionally if oversized.

use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position, Size};
use winit::event_loop::ActiveEventLoop;

use crate::window::state::reopen::RestoredSize;

/// Top strip height in logical points representing a window's draggable titlebar band.
/// Power-of-two constants keep common HiDPI scales (1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0) exact in
/// IEEE 754 `f64`.
#[doc(hidden)] pub const TITLEBAR_STRIP_PT: f64 = 32.0;

/// Minimum visible horizontal span of the top strip in logical points on a single display so the
/// user can comfortably grab and drag the window (also rejects Windows' ~8 pt maximized invisible
/// border bleeding across an unplugged adjacent monitor's seam). Capped to the window's width for
/// small utility windows.
#[doc(hidden)] pub const MIN_GRAB_WIDTH_PT: f64 = 64.0;

/// Minimum visible vertical span of the top strip in logical points on a single display. Allows
/// Windows' ~8 pt maximized invisible border (`32 - 8 = 24 pt >= 16 pt`) and macOS 25 pt -> 38 pt
/// menu-bar shifts (`32 - 13 = 19 pt >= 16 pt`) while rejecting unreachable titlebars pushed above
/// the top edge or behind a taskbar. Capped to the strip height for small utility windows.
#[doc(hidden)] pub const MIN_GRAB_HEIGHT_PT: f64 = 16.0;

/// Axis-aligned rectangle `(x, y, width, height)` in the platform's unified desktop coordinate
/// space: top-down global logical points on macOS, or virtual-desktop physical pixels on Windows
/// and X11.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct DesktopRect {
    #[doc(hidden)] pub x: f64,
    #[doc(hidden)] pub y: f64,
    #[doc(hidden)] pub width: f64,
    #[doc(hidden)] pub height: f64,
}

impl DesktopRect {
    #[doc(hidden)] pub fn from_ints(origin: (i32, i32), size: (u32, u32)) -> Self {
        Self {
            x: f64::from(origin.0),
            y: f64::from(origin.1),
            width: f64::from(size.0),
            height: f64::from(size.1),
        }
    }

    fn from_ints_scaled(origin: (i32, i32), size: (u32, u32), divisor: f64) -> Self {
        let d = sanitize_scale(divisor);
        Self {
            x: f64::from(origin.0) / d,
            y: f64::from(origin.1) / d,
            width: f64::from(size.0) / d,
            height: f64::from(size.1) / d,
        }
    }

    fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
            && (self.x + self.width).is_finite()
            && (self.y + self.height).is_finite()
    }

    fn overlap_size(self, other: Self) -> (f64, f64) {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        ((right - left).max(0.0), (bottom - top).max(0.0))
    }

    fn contains_rect(self, other: Self) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.x + other.width <= self.x + self.width
            && other.y + other.height <= self.y + self.height
    }

    /// Overflow-safe Euclidean edge-to-edge distance (`0.0` when overlapping or touching).
    fn distance_to(self, other: Self) -> f64 {
        let dx = if self.x + self.width < other.x {
            other.x - (self.x + self.width)
        } else if other.x + other.width < self.x {
            self.x - (other.x + other.width)
        } else {
            0.0
        };
        let dy = if self.y + self.height < other.y {
            other.y - (self.y + self.height)
        } else if other.y + other.height < self.y {
            self.y - (other.y + other.height)
        } else {
            0.0
        };
        dx.hypot(dy)
    }
}

/// One connected display's full bounds, usable work area, and scale factors.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct DisplayArea {
    /// Full display bounds (checked when restoring a `full_screen` window).
    #[doc(hidden)] pub bounds: DesktopRect,
    /// Usable work area excluding taskbars, menu bars, and docks (checked for normal and maximized
    /// windows; falls back to `bounds` if empty or invalid).
    #[doc(hidden)] pub work_area: DesktopRect,
    /// Multiplier from logical points to this rect's units (`monitor.scale_factor()` in physical
    /// virtual-desktop pixels on Windows/X11, `1.0` in global logical points on macOS).
    #[doc(hidden)] pub threshold_scale: f64,
    /// The display's backing scale factor, used to convert a logical fallback size to physical
    /// pixels on Windows/X11 when the saved placement carries no explicit physical size.
    #[doc(hidden)] pub backing_scale: f64,
}

fn sanitize_scale(scale: f64) -> f64 {
    if scale > 0.0 && scale.is_finite() { scale } else { 1.0 }
}

/// Converts `plan_size` (falling back to `fallback_inner_size` from `WindowAttributes`) into a
/// unified `winit::dpi::Size` for visibility checks.
#[doc(hidden)] pub fn size_for_plan(
    plan_size: Option<RestoredSize>,
    fallback_inner_size: Option<Size>,
) -> Option<Size> {
    plan_size
        .map(|s| match s {
            RestoredSize::Logical(w, h) => {
                Size::Logical(LogicalSize::new(f64::from(w), f64::from(h)))
            }
            RestoredSize::Physical(w, h) => Size::Physical(PhysicalSize::new(w, h)),
        })
        .or(fallback_inner_size)
}

fn origin_in_desktop_space(
    position: Position,
    macos: bool,
    fallback_scale: f64,
) -> Option<(f64, f64)> {
    let fallback = sanitize_scale(fallback_scale);
    let (x, y) = if macos {
        match position {
            Position::Logical(p) => (p.x, p.y),
            Position::Physical(p) => (f64::from(p.x) / fallback, f64::from(p.y) / fallback),
        }
    } else {
        match position {
            Position::Physical(p) => (f64::from(p.x), f64::from(p.y)),
            Position::Logical(p) => (p.x * fallback, p.y * fallback),
        }
    };
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn size_in_display_space(
    size: Option<Size>,
    macos: bool,
    display_scale: f64,
    fallback_scale: f64,
) -> (f64, f64) {
    let raw = size.map_or((1.0, 1.0), |s| {
        raw_size_in_display_space(s, macos, display_scale, fallback_scale)
    });
    if raw.0.is_finite() && raw.1.is_finite() && raw.0 > 0.0 && raw.1 > 0.0 {
        raw
    } else {
        (1.0, 1.0)
    }
}

fn display_target_rect(display: DisplayArea, full_screen: bool) -> Option<DesktopRect> {
    let target = if full_screen {
        display.bounds
    } else if display.work_area.is_valid() {
        display.work_area
    } else {
        display.bounds
    };
    target.is_valid().then_some(target)
}

fn is_frame_visible_on(frame: DesktopRect, display: DisplayArea, full_screen: bool) -> bool {
    if !frame.is_valid() {
        return false;
    }
    let Some(target) = display_target_rect(display, full_screen) else {
        return false;
    };
    let scale = sanitize_scale(display.threshold_scale);
    if full_screen {
        let (ow, oh) = frame.overlap_size(target);
        let min_w = frame.width.min(MIN_GRAB_WIDTH_PT * scale);
        let min_h = frame.height.min(MIN_GRAB_HEIGHT_PT * scale);
        return ow >= min_w && oh >= min_h;
    }
    let strip_h = frame.height.min(TITLEBAR_STRIP_PT * scale);
    let top_strip = DesktopRect {
        x: frame.x,
        y: frame.y,
        width: frame.width,
        height: strip_h,
    };
    let (ow, oh) = top_strip.overlap_size(target);
    let min_w = frame.width.min(MIN_GRAB_WIDTH_PT * scale);
    let min_h = strip_h.min(MIN_GRAB_HEIGHT_PT * scale);
    ow >= min_w && oh >= min_h
}

/// Keeps `position` when at least one connected display in `displays` shows a grabbable portion of
/// the frame's top strip (or full display overlap when `full_screen` is set). Returns `None` when
/// no display matches (including an empty or zero-sized monitor list, or non-finite coordinates)
/// so the OS or window manager opens the window at its default position while keeping the saved
/// size and maximized/full-screen state.
#[doc(hidden)] pub fn filter_reopen_position(
    position: Option<Position>,
    size: Option<Size>,
    full_screen: bool,
    macos: bool,
    displays: &[DisplayArea],
    fallback_scale: f64,
) -> Option<Position> {
    let pos = position?;
    let (x, y) = origin_in_desktop_space(pos, macos, fallback_scale)?;
    let visible = displays.iter().copied().any(|display| {
        let (width, height) =
            size_in_display_space(size, macos, display.backing_scale, fallback_scale);
        is_frame_visible_on(DesktopRect { x, y, width, height }, display, full_screen)
    });
    visible.then_some(pos)
}

fn raw_size_in_display_space(
    size: Size,
    macos: bool,
    display_scale: f64,
    fallback_scale: f64,
) -> (f64, f64) {
    let fallback = sanitize_scale(fallback_scale);
    let display = sanitize_scale(display_scale);
    match size {
        Size::Logical(s) if macos => (s.width, s.height),
        Size::Physical(s) if macos => {
            (f64::from(s.width) / fallback, f64::from(s.height) / fallback)
        }
        Size::Physical(s) => (f64::from(s.width), f64::from(s.height)),
        Size::Logical(s) => (s.width * display, s.height * display),
    }
}

fn min_size_in_display_space(
    min_size: Option<Size>,
    macos: bool,
    display_scale: f64,
    fallback_scale: f64,
) -> (f64, f64) {
    let Some(size) = min_size else { return (0.0, 0.0) };
    let (w, h) = raw_size_in_display_space(size, macos, display_scale, fallback_scale);
    let clean = |v: f64| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    (clean(w), clean(h))
}

fn has_positive_size(size: Option<Size>) -> bool {
    match size {
        Some(Size::Logical(s)) => {
            s.width.is_finite() && s.height.is_finite() && s.width > 0.0 && s.height > 0.0
        }
        Some(Size::Physical(s)) => s.width > 0 && s.height > 0,
        None => false,
    }
}

fn shrink_to_fit(
    frame: (f64, f64),
    target: (f64, f64),
    min_size: (f64, f64),
    aspect_ratio: Option<(f32, f32)>,
) -> (f64, f64) {
    let box_w = frame.0.min(target.0);
    let box_h = frame.1.min(target.1);
    let ratio = aspect_ratio
        .and_then(|(rw, rh)| {
            let r = f64::from(rw) / f64::from(rh);
            (rw.is_finite() && rh.is_finite() && rw > 0.0 && rh > 0.0 && r.is_finite() && r > 0.0)
                .then_some(r)
        })
        .unwrap_or(frame.0 / frame.1);
    let (fit_w, fit_h) = if ratio.is_finite() && ratio > 0.0 {
        if box_w <= box_h * ratio {
            (box_w, box_w / ratio)
        } else {
            (box_h * ratio, box_h)
        }
    } else {
        (box_w, box_h)
    };
    let cap_w = if box_w >= 1.0 { box_w.floor() } else { box_w };
    let cap_h = if box_h >= 1.0 { box_h.floor() } else { box_h };
    let floor_w = min_size.0.max(1.0).min(cap_w);
    let floor_h = min_size.1.max(1.0).min(cap_h);
    let w = if cap_w >= 1.0 { fit_w.round() } else { fit_w }.clamp(floor_w, cap_w);
    let h = if cap_h >= 1.0 { fit_h.round() } else { fit_h }.clamp(floor_h, cap_h);
    (w, h)
}

/// Clamps a restored window frame onto the best-matching connected display in `displays`
/// (largest overlap area, or nearest by edge-to-edge Euclidean distance when disjoint).
///
/// Uses `display.bounds` when `full_screen` is set and `display.work_area` (falling back to
/// `display.bounds` if invalid) otherwise. A frame already completely inside the chosen target
/// rect is returned unchanged. Oversized frames shrink proportionally (preserving `aspect_ratio`
/// when valid, otherwise the saved frame's aspect ratio, while respecting `min_inner_size` when
/// the target rect can hold it) and shift inside the target rect. Returns `(None, plan_size)` when
/// `position` is `None`, coordinates are non-finite, or no valid display is connected.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn clamp_reopen_frame(
    position: Option<Position>,
    plan_size: Option<RestoredSize>,
    fallback_inner_size: Option<Size>,
    min_inner_size: Option<Size>,
    aspect_ratio: Option<(f32, f32)>,
    full_screen: bool,
    macos: bool,
    displays: &[DisplayArea],
    fallback_scale: f64,
) -> (Option<Position>, Option<RestoredSize>) {
    let Some(pos) = position else { return (None, plan_size) };
    let Some((x, y)) = origin_in_desktop_space(pos, macos, fallback_scale) else {
        return (None, plan_size);
    };
    let frame_size = size_for_plan(plan_size, fallback_inner_size);
    let mut best: Option<(DisplayArea, DesktopRect, DesktopRect, f64, f64)> = None;
    for display in displays.iter().copied() {
        let Some(target) = display_target_rect(display, full_screen) else { continue };
        let (width, height) =
            size_in_display_space(frame_size, macos, display.backing_scale, fallback_scale);
        let frame = DesktopRect { x, y, width, height };
        if !frame.is_valid() {
            continue;
        }
        let (ow, oh) = frame.overlap_size(target);
        let area = ow * oh;
        let dist = if area > 0.0 { 0.0 } else { frame.distance_to(target) };
        let is_better = match best {
            None => true,
            Some((_, _, _, best_area, best_dist)) => {
                if area > 0.0 || best_area > 0.0 {
                    area > best_area
                } else {
                    dist < best_dist
                }
            }
        };
        if is_better {
            best = Some((display, target, frame, area, dist));
        }
    }
    let Some((chosen, target, frame, _, _)) = best else {
        return (None, plan_size);
    };
    if target.contains_rect(frame) {
        return (Some(pos), plan_size);
    }
    let oversized = has_positive_size(frame_size)
        && (frame.width > target.width || frame.height > target.height);
    let (final_w, final_h, out_size) = if oversized {
        let min_sz =
            min_size_in_display_space(min_inner_size, macos, chosen.backing_scale, fallback_scale);
        let (w, h) = shrink_to_fit(
            (frame.width, frame.height),
            (target.width, target.height),
            min_sz,
            aspect_ratio,
        );
        if macos {
            let (wf, hf) = (w as f32, h as f32);
            (f64::from(wf), f64::from(hf), Some(RestoredSize::Logical(wf, hf)))
        } else {
            let wu = w.clamp(1.0, f64::from(u32::MAX)) as u32;
            let hu = h.clamp(1.0, f64::from(u32::MAX)) as u32;
            (f64::from(wu), f64::from(hu), Some(RestoredSize::Physical(wu, hu)))
        }
    } else {
        (frame.width, frame.height, plan_size)
    };
    let max_x = (target.x + target.width - final_w).max(target.x);
    let max_y = (target.y + target.height - final_h).max(target.y);
    let new_x = x.clamp(target.x, max_x);
    let new_y = y.clamp(target.y, max_y);
    let out_pos = if macos {
        Position::Logical(LogicalPosition::new(new_x, new_y))
    } else {
        let ix = new_x.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let iy = new_y.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        Position::Physical(PhysicalPosition::new(ix, iy))
    };
    (Some(out_pos), out_size)
}

/// Reads all currently connected displays and their usable work areas from `event_loop` in the
/// platform's unified desktop coordinate space, plus the primary display's backing scale as a
/// fallback scale.
#[doc(hidden)] pub fn event_loop_display_areas(
    event_loop: &ActiveEventLoop,
    wayland: bool,
) -> (Vec<DisplayArea>, f64) {
    let primary_scale = event_loop
        .primary_monitor()
        .map(|m| sanitize_scale(m.scale_factor()));
    let macos = cfg!(target_os = "macos");
    let monitors = event_loop.available_monitors();
    // winit gathers the monitors into a list first, so the lower bound sizes this in one go.
    let mut displays = Vec::with_capacity(monitors.size_hint().0);
    for monitor in monitors {
        let backing_scale = sanitize_scale(monitor.scale_factor());
        let pos = monitor.position();
        let size = monitor.size();
        let bounds_raw = ((pos.x, pos.y), (size.width, size.height));
        let work_raw = super::monitor_work_area_for(&monitor, wayland);
        let (bounds, work_area, threshold_scale) = if macos {
            (
                DesktopRect::from_ints_scaled(bounds_raw.0, bounds_raw.1, backing_scale),
                DesktopRect::from_ints_scaled(work_raw.0, work_raw.1, backing_scale),
                1.0,
            )
        } else {
            (
                DesktopRect::from_ints(bounds_raw.0, bounds_raw.1),
                DesktopRect::from_ints(work_raw.0, work_raw.1),
                backing_scale,
            )
        };
        displays.push(DisplayArea {
            bounds,
            work_area,
            threshold_scale,
            backing_scale,
        });
    }
    let fallback_scale = primary_scale
        .or_else(|| displays.first().map(|d| d.backing_scale))
        .unwrap_or(1.0);
    (displays, fallback_scale)
}

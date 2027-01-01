//! `xdg_positioner`-compatible anchored popup placement specification and deterministic solver.

use super::types::{
    AxisSide, PopupAnchorEdge, PopupAnchorRect, PopupConstraintAdjustment, PopupGravity,
};

/// Sanitizes a logical-to-physical HiDPI scale factor, falling back to `1.0` when non-finite or
/// non-positive.
pub fn sanitize_scale_factor(scale_factor: f32) -> f32 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

/// Anchored popup placement request modeled on Wayland's `xdg_positioner`.
///
/// Construct with [`Self::new`], [`Self::below`], [`Self::above`], [`Self::right_of`],
/// [`Self::left_of`], or [`Self::at_point`] and refine with builder methods.
///
/// # Coordinate space
///
/// All anchor rectangles and points are in **immediate-parent surface logical points**:
///
/// - For a root popup (`PopupParent::RootWindow`), `(0, 0)` is the top-left of the parent
///   window's surface — **window points**, the same coordinate space returned by
///   `Tx::read_layout`, `Tx::read_presented`, and pointer events. On Wayland compositors without
///   server-side decorations (such as GNOME), Rune draws its own title bar inside that surface
///   above the app's root view, so window points **include** the title bar whereas
///   `.absolute(x, y)` inside the root view counts from below it. Always take element anchors from
///   `Tx::read_layout` or `Tx::read_presented` instead of reusing root-view `.absolute(x, y)`
///   coordinates (which only coincide when no in-surface title bar is drawn, such as with
///   `borderless(true)` or server-side decorations).
/// - For a nested popup (`PopupParent::Popup`), `(0, 0)` is the top-left of the immediate parent
///   popup's configured rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopupPlacement {
    anchor_rect: PopupAnchorRect,
    size: (f32, f32),
    min_size: (f32, f32),
    anchor: PopupAnchorEdge,
    gravity: PopupGravity,
    offset: (f32, f32),
    gap: (f32, f32),
    constraints: PopupConstraintAdjustment,
    reactive: bool,
    parent_size: Option<(f32, f32)>,
    parent_configure_serial: Option<u32>,
}

impl PopupPlacement {
    /// Creates a default placement anchored at `anchor_rect`'s bottom-left expanding down-right.
    ///
    /// `anchor_rect` uses immediate-parent logical points (for root popups, window points
    /// including any Rune-drawn title bar; see [`PopupPlacement`]).
    pub const fn new(anchor_rect: PopupAnchorRect, size: (f32, f32)) -> Self {
        Self {
            anchor_rect,
            size,
            min_size: (1.0, 1.0),
            anchor: PopupAnchorEdge::BottomLeft,
            gravity: PopupGravity::BottomRight,
            offset: (0.0, 0.0),
            gap: (0.0, 0.0),
            constraints: PopupConstraintAdjustment::DEFAULT,
            reactive: false,
            parent_size: None,
            parent_configure_serial: None,
        }
    }

    /// Places the popup below `anchor_rect` (left-aligned) separated by vertical `gap`.
    ///
    /// When constrained at the bottom edge and flipped above, the same `gap` is preserved above
    /// `anchor_rect`.
    pub const fn below(anchor_rect: PopupAnchorRect, size: (f32, f32), gap: f32) -> Self {
        Self::new(anchor_rect, size)
            .anchor(PopupAnchorEdge::BottomLeft)
            .gravity(PopupGravity::BottomRight)
            .gap_xy(0.0, gap)
    }

    /// Places the popup above `anchor_rect` (left-aligned) separated by vertical `gap`.
    pub const fn above(anchor_rect: PopupAnchorRect, size: (f32, f32), gap: f32) -> Self {
        Self::new(anchor_rect, size)
            .anchor(PopupAnchorEdge::TopLeft)
            .gravity(PopupGravity::TopRight)
            .gap_xy(0.0, gap)
    }

    /// Places the popup to the right of `anchor_rect` (top-aligned) separated by horizontal `gap`
    /// (typical for nested submenus).
    pub const fn right_of(anchor_rect: PopupAnchorRect, size: (f32, f32), gap: f32) -> Self {
        Self::new(anchor_rect, size)
            .anchor(PopupAnchorEdge::TopRight)
            .gravity(PopupGravity::BottomRight)
            .gap_xy(gap, 0.0)
    }

    /// Places the popup to the left of `anchor_rect` (top-aligned) separated by horizontal `gap`.
    pub const fn left_of(anchor_rect: PopupAnchorRect, size: (f32, f32), gap: f32) -> Self {
        Self::new(anchor_rect, size)
            .anchor(PopupAnchorEdge::TopLeft)
            .gravity(PopupGravity::BottomLeft)
            .gap_xy(gap, 0.0)
    }

    /// Places the popup expanding down-right from immediate-parent logical point `(x, y)` (typical
    /// for context menus). For root popups, `(x, y)` is in window points including any Rune-drawn
    /// title bar — take element anchors from `Tx::read_layout` or `Tx::read_presented` rather than
    /// root-view `.absolute(x, y)` coordinates.
    pub const fn at_point(x: f32, y: f32, size: (f32, f32)) -> Self {
        Self::new(PopupAnchorRect::from_point(x, y), size)
            .anchor(PopupAnchorEdge::TopLeft)
            .gravity(PopupGravity::BottomRight)
    }

    pub const fn anchor_rect(self) -> PopupAnchorRect {
        self.anchor_rect
    }

    pub const fn size(self) -> (f32, f32) {
        self.size
    }

    pub const fn min_size(mut self, width: f32, height: f32) -> Self {
        self.min_size = (width, height);
        self
    }

    pub const fn get_min_size(self) -> (f32, f32) {
        self.min_size
    }

    pub const fn anchor(mut self, edge: PopupAnchorEdge) -> Self {
        self.anchor = edge;
        self
    }

    pub const fn get_anchor(self) -> PopupAnchorEdge {
        self.anchor
    }

    pub const fn gravity(mut self, gravity: PopupGravity) -> Self {
        self.gravity = gravity;
        self
    }

    pub const fn get_gravity(self) -> PopupGravity {
        self.gravity
    }

    pub const fn offset(mut self, x: f32, y: f32) -> Self {
        self.offset = (x, y);
        self
    }

    pub const fn get_offset(self) -> (f32, f32) {
        self.offset
    }

    /// Sets symmetric separation gap along whichever axis is outward-separating (`anchor` and
    /// `gravity` point to the same non-center side).
    pub const fn gap(mut self, gap: f32) -> Self {
        let sep_x = matches!(
            (self.anchor.axis_x(), self.gravity.axis_x()),
            (AxisSide::Start, AxisSide::Start) | (AxisSide::End, AxisSide::End)
        );
        let sep_y = matches!(
            (self.anchor.axis_y(), self.gravity.axis_y()),
            (AxisSide::Start, AxisSide::Start) | (AxisSide::End, AxisSide::End)
        );
        self.gap = (if sep_x { gap } else { 0.0 }, if sep_y { gap } else { 0.0 });
        self
    }

    /// Sets explicit horizontal and vertical anchor-rect separation gaps.
    pub const fn gap_xy(mut self, gap_x: f32, gap_y: f32) -> Self {
        self.gap = (gap_x, gap_y);
        self
    }

    pub const fn get_gap(self) -> (f32, f32) {
        self.gap
    }

    pub const fn constraints(mut self, constraints: PopupConstraintAdjustment) -> Self {
        self.constraints = constraints;
        self
    }

    pub const fn get_constraints(self) -> PopupConstraintAdjustment {
        self.constraints
    }

    pub const fn flip_x(mut self, enabled: bool) -> Self {
        self.constraints = self.constraints.set(PopupConstraintAdjustment::FLIP_X, enabled);
        self
    }

    pub const fn flip_y(mut self, enabled: bool) -> Self {
        self.constraints = self.constraints.set(PopupConstraintAdjustment::FLIP_Y, enabled);
        self
    }

    pub const fn slide_x(mut self, enabled: bool) -> Self {
        self.constraints = self.constraints.set(PopupConstraintAdjustment::SLIDE_X, enabled);
        self
    }

    pub const fn slide_y(mut self, enabled: bool) -> Self {
        self.constraints = self.constraints.set(PopupConstraintAdjustment::SLIDE_Y, enabled);
        self
    }

    pub const fn resize_x(mut self, enabled: bool) -> Self {
        self.constraints = self.constraints.set(PopupConstraintAdjustment::RESIZE_X, enabled);
        self
    }

    pub const fn resize_y(mut self, enabled: bool) -> Self {
        self.constraints = self.constraints.set(PopupConstraintAdjustment::RESIZE_Y, enabled);
        self
    }

    /// Requests reactive repositioning when the parent moves or resizes.
    ///
    /// On Wayland this sets `xdg_positioner.set_reactive` (`xdg_shell` v3+). On Windows and X11,
    /// moving the parent window keeps the popup open and re-applies its placement rules instead of
    /// dismissing it with `PopupDismissReason::ParentMoved`.
    pub const fn reactive(mut self, reactive: bool) -> Self {
        self.reactive = reactive;
        self
    }

    pub const fn is_reactive(self) -> bool {
        self.reactive
    }

    /// Hints the parent surface logical size in window points (`xdg_positioner.set_parent_size`,
    /// v3+), including any Rune-drawn in-surface Wayland title bar (unlike `Cx::window_size`,
    /// which excludes it). When an external Wayland CSD frame reports a separate `xdg_surface`
    /// window-geometry origin and border insets, the backend adds those insets automatically so
    /// the compositor receives the full window-geometry size.
    pub const fn parent_size(mut self, width: f32, height: f32) -> Self {
        self.parent_size = Some((width, height));
        self
    }

    pub const fn get_parent_size(self) -> Option<(f32, f32)> {
        self.parent_size
    }

    /// Pairs repositioning with a parent configure serial (`xdg_positioner.set_parent_configure`, v3+).
    pub const fn parent_configure_serial(mut self, serial: u32) -> Self {
        self.parent_configure_serial = Some(serial);
        self
    }

    pub const fn get_parent_configure_serial(self) -> Option<u32> {
        self.parent_configure_serial
    }

    /// True when coordinates, dimensions, offset, gap, and optional parent size are finite and
    /// satisfy `xdg_positioner` validity rules (`size > 0`, `anchor_rect >= 0`, `gap >= 0`).
    pub fn is_valid(&self) -> bool {
        let parent_ok = self.parent_size.is_none_or(|(pw, ph)| {
            pw.is_finite() && ph.is_finite() && pw > 0.0 && ph > 0.0
        });
        self.anchor_rect.is_valid()
            && self.size.0.is_finite()
            && self.size.1.is_finite()
            && self.size.0 > 0.0
            && self.size.1 > 0.0
            && self.min_size.0.is_finite()
            && self.min_size.1.is_finite()
            && self.min_size.0 >= 0.0
            && self.min_size.1 >= 0.0
            && self.offset.0.is_finite()
            && self.offset.1.is_finite()
            && self.gap.0.is_finite()
            && self.gap.1.is_finite()
            && self.gap.0 >= 0.0
            && self.gap.1 >= 0.0
            && parent_ok
    }

    /// Returns `anchor_rect` inflated outward by `gap` so flipping anchor & gravity preserves the
    /// gap symmetrically on the opposite side of the anchor (matching `xdg_positioner` behavior,
    /// which does not negate `set_offset` on flip).
    pub fn effective_anchor_rect(&self) -> PopupAnchorRect {
        let gx = if self.gap.0.is_finite() && self.gap.0 > 0.0 { self.gap.0 } else { 0.0 };
        let gy = if self.gap.1.is_finite() && self.gap.1 > 0.0 { self.gap.1 } else { 0.0 };
        PopupAnchorRect::new(
            self.anchor_rect.x() - gx,
            self.anchor_rect.y() - gy,
            self.anchor_rect.width() + gx * 2.0,
            self.anchor_rect.height() + gy * 2.0,
        )
    }

    /// Deterministically resolves this placement inside `usable_area` using Wayland
    /// `xdg_positioner` precedence: **1) Flip, 2) Slide, 3) Resize**.
    ///
    /// Used directly for in-window fallback placement on non-Wayland platforms and for offline
    /// geometry verification across mixed HiDPI scale factors. Note that on Wayland, fractional
    /// scales require `wp_viewport.set_destination` paired with `wl_surface.set_buffer_scale(1)`
    /// once GPU presentation lands so physical buffers never violate integer scale multiples.
    pub fn resolve_in_bounds(
        &self,
        usable_area: PopupAnchorRect,
        scale_factor: f32,
    ) -> ResolvedPopupPlacement {
        let scale = sanitize_scale_factor(scale_factor);
        let eff = self.effective_anchor_rect();

        let x_res = resolve_axis(AxisInput {
            anchor_pos: eff.x(),
            anchor_len: eff.width(),
            size: self.size.0.max(1.0),
            min_size: self.min_size.0.max(1.0),
            anchor_side: self.anchor.axis_x(),
            gravity_side: self.gravity.axis_x(),
            offset: self.offset.0,
            bounds_min: usable_area.x(),
            bounds_max: usable_area.right(),
            allow_flip: self.constraints.contains(PopupConstraintAdjustment::FLIP_X),
            allow_slide: self.constraints.contains(PopupConstraintAdjustment::SLIDE_X),
            allow_resize: self.constraints.contains(PopupConstraintAdjustment::RESIZE_X),
        });

        let y_res = resolve_axis(AxisInput {
            anchor_pos: eff.y(),
            anchor_len: eff.height(),
            size: self.size.1.max(1.0),
            min_size: self.min_size.1.max(1.0),
            anchor_side: self.anchor.axis_y(),
            gravity_side: self.gravity.axis_y(),
            offset: self.offset.1,
            bounds_min: usable_area.y(),
            bounds_max: usable_area.bottom(),
            allow_flip: self.constraints.contains(PopupConstraintAdjustment::FLIP_Y),
            allow_slide: self.constraints.contains(PopupConstraintAdjustment::SLIDE_Y),
            allow_resize: self.constraints.contains(PopupConstraintAdjustment::RESIZE_Y),
        });

        let rect = PopupAnchorRect::new(x_res.pos, y_res.pos, x_res.size, y_res.size);
        let phys_w = (rect.width() * scale).round().max(1.0) as u32;
        let phys_h = (rect.height() * scale).round().max(1.0) as u32;

        ResolvedPopupPlacement {
            rect,
            physical_size: (phys_w, phys_h),
            scale_factor: scale,
            flipped_x: x_res.flipped,
            flipped_y: y_res.flipped,
            slid_x: x_res.slid,
            slid_y: y_res.slid,
            resized_x: x_res.resized,
            resized_y: y_res.resized,
            constrained: x_res.constrained || y_res.constrained,
        }
    }
}

/// Output of [`PopupPlacement::resolve_in_bounds`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedPopupPlacement {
    rect: PopupAnchorRect,
    physical_size: (u32, u32),
    scale_factor: f32,
    flipped_x: bool,
    flipped_y: bool,
    slid_x: bool,
    slid_y: bool,
    resized_x: bool,
    resized_y: bool,
    constrained: bool,
}

impl ResolvedPopupPlacement {
    /// Final logical popup rectangle relative to the parent surface's window geometry.
    pub const fn rect(self) -> PopupAnchorRect {
        self.rect
    }

    /// Physical pixel surface size `(width, height)` rounded at [`Self::scale_factor`] (`>= 1`).
    pub const fn physical_size(self) -> (u32, u32) {
        self.physical_size
    }

    /// Physical pixel rectangle `[x, y, width, height]` rounded at [`Self::scale_factor`].
    pub fn physical_rect(self) -> [i32; 4] {
        let px = (self.rect.x() * self.scale_factor).round() as i32;
        let py = (self.rect.y() * self.scale_factor).round() as i32;
        [
            px,
            py,
            self.physical_size.0.min(i32::MAX as u32) as i32,
            self.physical_size.1.min(i32::MAX as u32) as i32,
        ]
    }

    pub const fn scale_factor(self) -> f32 {
        self.scale_factor
    }

    pub const fn flipped_x(self) -> bool {
        self.flipped_x
    }

    pub const fn flipped_y(self) -> bool {
        self.flipped_y
    }

    pub const fn slid_x(self) -> bool {
        self.slid_x
    }

    pub const fn slid_y(self) -> bool {
        self.slid_y
    }

    pub const fn resized_x(self) -> bool {
        self.resized_x
    }

    pub const fn resized_y(self) -> bool {
        self.resized_y
    }

    /// True if the popup was still at least partly outside `usable_area` after all enabled
    /// adjustments were applied.
    pub const fn is_constrained(self) -> bool {
        self.constrained
    }
}

struct AxisInput {
    anchor_pos: f32,
    anchor_len: f32,
    size: f32,
    min_size: f32,
    anchor_side: AxisSide,
    gravity_side: AxisSide,
    offset: f32,
    bounds_min: f32,
    bounds_max: f32,
    allow_flip: bool,
    allow_slide: bool,
    allow_resize: bool,
}

struct AxisOutput {
    pos: f32,
    size: f32,
    flipped: bool,
    slid: bool,
    resized: bool,
    constrained: bool,
}

fn unadjusted_axis(
    anchor_pos: f32,
    anchor_len: f32,
    size: f32,
    anchor_side: AxisSide,
    gravity_side: AxisSide,
    offset: f32,
) -> f32 {
    let anchor_point = match anchor_side {
        AxisSide::Start => anchor_pos,
        AxisSide::Center => anchor_pos + anchor_len * 0.5,
        AxisSide::End => anchor_pos + anchor_len,
    };
    let origin = match gravity_side {
        AxisSide::Start => anchor_point - size,
        AxisSide::Center => anchor_point - size * 0.5,
        AxisSide::End => anchor_point,
    };
    origin + offset
}

fn is_axis_constrained(pos: f32, size: f32, min: f32, max: f32) -> bool {
    pos < min || (pos + size) > max
}

fn slide_axis(pos: f32, size: f32, min: f32, max: f32, gravity_side: AxisSide) -> f32 {
    let mut p = pos;
    let slide_positive = |cur: f32| -> f32 {
        if cur < min && (cur + size) < max {
            let need = min - cur;
            let room = max - (cur + size);
            cur + need.min(room)
        } else {
            cur
        }
    };
    let slide_negative = |cur: f32| -> f32 {
        if (cur + size) > max && cur > min {
            let need = (cur + size) - max;
            let room = cur - min;
            cur - need.min(room)
        } else {
            cur
        }
    };

    // Match `xdg_positioner` spec order: slide first in the direction of gravity, then opposite.
    match gravity_side {
        AxisSide::Start => {
            p = slide_negative(p);
            p = slide_positive(p);
        }
        AxisSide::Center | AxisSide::End => {
            p = slide_positive(p);
            p = slide_negative(p);
        }
    }
    p
}

fn resolve_axis(input: AxisInput) -> AxisOutput {
    let avail = (input.bounds_max - input.bounds_min).max(0.0);
    let mut pos = unadjusted_axis(
        input.anchor_pos,
        input.anchor_len,
        input.size,
        input.anchor_side,
        input.gravity_side,
        input.offset,
    );
    let mut size = input.size;
    let mut flipped = false;
    let mut slid = false;
    let mut resized = false;
    let mut active_gravity = input.gravity_side;

    // 1) Flip: invert both anchor and gravity; revert if the flipped placement is also constrained.
    if input.allow_flip && is_axis_constrained(pos, size, input.bounds_min, input.bounds_max) {
        let flipped_anchor = input.anchor_side.flip();
        let flipped_gravity = input.gravity_side.flip();
        if flipped_anchor != input.anchor_side || flipped_gravity != input.gravity_side {
            let candidate = unadjusted_axis(
                input.anchor_pos,
                input.anchor_len,
                size,
                flipped_anchor,
                flipped_gravity,
                input.offset,
            );
            if !is_axis_constrained(candidate, size, input.bounds_min, input.bounds_max) {
                pos = candidate;
                active_gravity = flipped_gravity;
                flipped = true;
            }
        }
    }

    // 2) Slide: move along the axis in gravity order until unconstrained or blocked on both sides.
    if input.allow_slide && is_axis_constrained(pos, size, input.bounds_min, input.bounds_max) {
        let candidate = slide_axis(pos, size, input.bounds_min, input.bounds_max, active_gravity);
        if (candidate - pos).abs() > f32::EPSILON {
            pos = candidate;
            slid = true;
        }
    }

    // 3) Resize: clip to usable bounds while respecting `min_size` (capped by available space).
    if input.allow_resize && is_axis_constrained(pos, size, input.bounds_min, input.bounds_max) {
        let floor = if avail >= 1.0 {
            input.min_size.min(avail).max(1.0)
        } else {
            1.0
        };
        let clipped_start = pos.max(input.bounds_min);
        let clipped_end = (pos + size).min(input.bounds_max);
        let clipped_len = (clipped_end - clipped_start).max(floor);
        let new_pos = if clipped_start + clipped_len > input.bounds_max && avail >= clipped_len {
            input.bounds_max - clipped_len
        } else {
            clipped_start
        };
        if (new_pos - pos).abs() > f32::EPSILON || (clipped_len - size).abs() > f32::EPSILON {
            pos = new_pos;
            size = clipped_len;
            resized = true;
        }
    }

    let constrained = is_axis_constrained(pos, size, input.bounds_min, input.bounds_max);
    AxisOutput { pos, size, flipped, slid, resized, constrained }
}

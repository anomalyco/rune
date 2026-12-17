//! Axis-aligned rectangle geometry and contiguous [`PopulatedRange`] scroll bounds.

use rune_motion::{Rect as MotionRect, Vec2};

use super::types::{RetainedLayerId, sanitize_scale, sanitize_vec2};

/// Axis-aligned rectangle in logical points used by Phase 1 retained layers and rectangular clips.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PresentRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl PresentRect {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };

    /// Creates a rectangle with non-negative sanitized dimensions.
    #[inline]
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            x: if x.is_finite() { x } else { 0.0 },
            y: if y.is_finite() { y } else { 0.0 },
            w: if w.is_finite() { w.max(0.0) } else { 0.0 },
            h: if h.is_finite() { h.max(0.0) } else { 0.0 },
        }
    }

    /// Creates a rectangle from `(left, top, right, bottom)` edges.
    #[inline]
    pub fn from_edges(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        let l = if left.is_finite() { left } else { 0.0 };
        let t = if top.is_finite() { top } else { 0.0 };
        let r = if right.is_finite() { right.max(l) } else { l };
        let b = if bottom.is_finite() { bottom.max(t) } else { t };
        Self {
            x: l,
            y: t,
            w: r - l,
            h: b - t,
        }
    }

    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    #[inline]
    pub fn edges(self) -> [f32; 4] {
        [self.x, self.y, self.right(), self.bottom()]
    }

    #[inline]
    pub fn origin(self) -> Vec2 {
        Vec2::new(self.x, self.y)
    }

    #[inline]
    pub fn size(self) -> Vec2 {
        Vec2::new(self.w, self.h)
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        !self.x.is_finite()
            || !self.y.is_finite()
            || !self.w.is_finite()
            || !self.h.is_finite()
            || self.w <= 0.0
            || self.h <= 0.0
    }

    #[inline]
    pub fn area(self) -> f32 {
        if self.is_empty() {
            0.0
        } else {
            self.w * self.h
        }
    }

    /// Half-open point containment `[x, right) × [y, bottom)`.
    #[inline]
    pub fn contains(self, point: Vec2) -> bool {
        !self.is_empty()
            && point.x.is_finite()
            && point.y.is_finite()
            && point.x >= self.x
            && point.x < self.right()
            && point.y >= self.y
            && point.y < self.bottom()
    }

    #[inline]
    pub fn translated(self, delta: Vec2) -> Self {
        let d = sanitize_vec2(delta);
        Self {
            x: self.x + d.x,
            y: self.y + d.y,
            w: self.w,
            h: self.h,
        }
    }

    /// Exact intersection of two axis-aligned rectangles, or `None` when empty.
    #[inline]
    pub fn intersect(self, other: Self) -> Option<Self> {
        if self.is_empty() || other.is_empty() {
            return None;
        }
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            None
        } else {
            Some(Self {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            })
        }
    }

    /// Conservative union of two rectangles, ignoring empty inputs.
    #[inline]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        }
    }

    /// Two-edge 1/64 device-pixel snapping matching `rune_motion::snap::snap_rect`.
    #[inline]
    pub fn snap_two_edge(self, scale: f32) -> Self {
        let s = sanitize_scale(scale);
        Self::from_edges(
            rune_motion::snap::grid(self.x, s),
            rune_motion::snap::grid(self.y, s),
            rune_motion::snap::grid(self.right(), s),
            rune_motion::snap::grid(self.bottom(), s),
        )
    }
}

impl From<MotionRect> for PresentRect {
    #[inline]
    fn from(r: MotionRect) -> Self {
        Self::new(r.x, r.y, r.w, r.h)
    }
}

impl From<PresentRect> for MotionRect {
    #[inline]
    fn from(r: PresentRect) -> Self {
        MotionRect::new(r.x, r.y, r.w, r.h)
    }
}

/// Which boundary edges clamped a scrollable layer's offset against its [`PopulatedRange`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ClampedEdges(u8);

impl ClampedEdges {
    pub const NONE: Self = Self(0);
    pub const LEFT: Self = Self(1 << 0);
    pub const RIGHT: Self = Self(1 << 1);
    pub const TOP: Self = Self(1 << 2);
    pub const BOTTOM: Self = Self(1 << 3);

    #[inline]
    pub const fn is_any(self) -> bool {
        self.0 != 0
    }

    #[inline]
    pub const fn left(self) -> bool {
        (self.0 & Self::LEFT.0) != 0
    }

    #[inline]
    pub const fn right(self) -> bool {
        (self.0 & Self::RIGHT.0) != 0
    }

    #[inline]
    pub const fn top(self) -> bool {
        (self.0 & Self::TOP.0) != 0
    }

    #[inline]
    pub const fn bottom(self) -> bool {
        (self.0 & Self::BOTTOM.0) != 0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Contiguous content coordinate range `[min_x, max_x] × [min_y, max_y]` currently materialized
/// by the app for a retained scrollable layer.
///
/// Presenter scroll momentum and gestures are strictly clamped so the visible viewport
/// `[offset, offset + viewport]` never leaves this range, preventing blank checkerboard regions
/// during fast flings or app-thread stalls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PopulatedRange {
    pub min_x: f32,
    pub max_x: f32,
    pub min_y: f32,
    pub max_y: f32,
}

impl PopulatedRange {
    /// Creates a sanitized contiguous 2D populated content range.
    #[inline]
    pub fn new(min_x: f32, max_x: f32, min_y: f32, max_y: f32) -> Self {
        let x0 = if min_x.is_finite() { min_x } else { 0.0 };
        let x1 = if max_x.is_finite() { max_x.max(x0) } else { x0 };
        let y0 = if min_y.is_finite() { min_y } else { 0.0 };
        let y1 = if max_y.is_finite() { max_y.max(y0) } else { y0 };
        Self {
            min_x: x0,
            max_x: x1,
            min_y: y0,
            max_y: y1,
        }
    }

    /// Convenience constructor for a vertically scrolled list with fixed horizontal origin `0`.
    #[inline]
    pub fn vertical(min_y: f32, max_y: f32) -> Self {
        Self::new(0.0, 0.0, min_y, max_y)
    }

    /// Convenience constructor for a horizontally scrolled strip with fixed vertical origin `0`.
    #[inline]
    pub fn horizontal(min_x: f32, max_x: f32) -> Self {
        Self::new(min_x, max_x, 0.0, 0.0)
    }

    /// Valid `(min_offset, max_offset)` scroll bounds for `viewport` size.
    #[inline]
    pub fn offset_bounds(self, viewport: Vec2) -> (Vec2, Vec2) {
        let vw = if viewport.x.is_finite() {
            viewport.x.max(0.0)
        } else {
            0.0
        };
        let vh = if viewport.y.is_finite() {
            viewport.y.max(0.0)
        } else {
            0.0
        };
        let x0 = if self.min_x.is_finite() {
            self.min_x
        } else {
            0.0
        };
        let x1 = if self.max_x.is_finite() {
            self.max_x.max(x0)
        } else {
            x0
        };
        let y0 = if self.min_y.is_finite() {
            self.min_y
        } else {
            0.0
        };
        let y1 = if self.max_y.is_finite() {
            self.max_y.max(y0)
        } else {
            y0
        };
        (
            Vec2::new(x0, y0),
            Vec2::new((x1 - vw).max(x0), (y1 - vh).max(y0)),
        )
    }

    /// Clamps `offset` strictly within the contiguous populated scroll bounds for `viewport`.
    #[inline]
    pub fn clamp_offset(self, offset: Vec2, viewport: Vec2) -> (Vec2, ClampedEdges) {
        let (min, max) = self.offset_bounds(viewport);
        let raw = sanitize_vec2(offset);
        let mut edges = ClampedEdges::NONE;
        let x = if raw.x < min.x {
            edges = edges.union(ClampedEdges::LEFT);
            min.x
        } else if raw.x > max.x {
            edges = edges.union(ClampedEdges::RIGHT);
            max.x
        } else {
            raw.x
        };
        let y = if raw.y < min.y {
            edges = edges.union(ClampedEdges::TOP);
            min.y
        } else if raw.y > max.y {
            edges = edges.union(ClampedEdges::BOTTOM);
            max.y
        } else {
            raw.y
        };
        (Vec2::new(x, y), edges)
    }

    /// Returns `true` when the visible viewport lies entirely inside the populated range
    /// (or at the start edge when the populated content is shorter than the viewport).
    #[inline]
    pub fn contains_offset(self, offset: Vec2, viewport: Vec2) -> bool {
        let (min, max) = self.offset_bounds(viewport);
        offset.x.is_finite()
            && offset.y.is_finite()
            && offset.x >= min.x
            && offset.x <= max.x
            && offset.y >= min.y
            && offset.y <= max.y
    }

    /// Produces a [`PrefetchHint`] when current `velocity` projected over `refill_horizon_s`
    /// extends past an edge of this populated range.
    pub fn prefetch_hint(
        self,
        layer: RetainedLayerId,
        offset: Vec2,
        velocity: Vec2,
        viewport: Vec2,
        refill_horizon_s: f32,
    ) -> Option<PrefetchHint> {
        if !refill_horizon_s.is_finite()
            || refill_horizon_s <= 0.0
            || !offset.x.is_finite()
            || !offset.y.is_finite()
        {
            return None;
        }
        let vel = sanitize_vec2(velocity);
        if vel.x.abs() < 1.0 && vel.y.abs() < 1.0 {
            return None;
        }
        let range = Self::new(self.min_x, self.max_x, self.min_y, self.max_y);
        let vw = if viewport.x.is_finite() {
            viewport.x.max(0.0)
        } else {
            0.0
        };
        let vh = if viewport.y.is_finite() {
            viewport.y.max(0.0)
        } else {
            0.0
        };
        let proj_x = (offset.x + vel.x * refill_horizon_s).clamp(-f32::MAX, f32::MAX);
        let proj_y = (offset.y + vel.y * refill_horizon_s).clamp(-f32::MAX, f32::MAX);
        let proj_end_x = (proj_x + vw).min(f32::MAX);
        let proj_end_y = (proj_y + vh).min(f32::MAX);
        let want_min_x = range.min_x.min(proj_x);
        let want_max_x = range.max_x.max(proj_end_x);
        let want_min_y = range.min_y.min(proj_y);
        let want_max_y = range.max_y.max(proj_end_y);
        let needs_x =
            (vel.x < 0.0 && proj_x < range.min_x) || (vel.x > 0.0 && proj_end_x > range.max_x);
        let needs_y =
            (vel.y < 0.0 && proj_y < range.min_y) || (vel.y > 0.0 && proj_end_y > range.max_y);
        if needs_x || needs_y {
            Some(PrefetchHint {
                layer,
                desired_min_x: if needs_x { want_min_x } else { range.min_x },
                desired_max_x: if needs_x { want_max_x } else { range.max_x },
                desired_min_y: if needs_y { want_min_y } else { range.min_y },
                desired_max_y: if needs_y { want_max_y } else { range.max_y },
                velocity: vel,
            })
        } else {
            None
        }
    }
}

/// Velocity-projected refill advisory asking the app thread to extend a layer's [`PopulatedRange`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrefetchHint {
    pub layer: RetainedLayerId,
    pub desired_min_x: f32,
    pub desired_max_x: f32,
    pub desired_min_y: f32,
    pub desired_max_y: f32,
    pub velocity: Vec2,
}

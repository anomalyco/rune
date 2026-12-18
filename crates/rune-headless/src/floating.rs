//! Floating anchor positioning and viewport/boundary collision math (flip, align-flip,
//! shift/clamp, rounding), plus [`El`] anchoring helpers.

use rune::{Align, El, Side};

use crate::Placement;

/// Default viewport margin in points, matching Rune's built-in `El::anchored` margin.
pub const DEFAULT_MARGIN: f32 = 8.0;

/// Configuration for positioning a floating surface relative to an anchor rectangle.
///
/// With its default settings (`flip = true`, `flip_align = true`, `shift = true`,
/// `margin = 8.0`), [`FloatingPlacement::compute`] matches `rune_kit::popover::anchor_rect` and
/// [`El::anchored`] while also reporting which side and alignment resolved after collision
/// handling (for custom arrows, transitions, or animations).
#[derive(Clone, Debug, PartialEq)]
pub struct FloatingPlacement {
    placement: Placement,
    gap: f32,
    margin: f32,
    flip: bool,
    flip_align: bool,
    shift: bool,
    round: bool,
    fit: bool,
    boundary: Option<String>,
    scope: Option<String>,
}

/// The resolved position and collision outcome returned by [`FloatingPlacement::compute`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloatingRect {
    /// Resolved rectangle `[x0, y0, x1, y1]` in the same coordinate space as the anchor.
    pub rect: [f32; 4],
    /// Resolved primary side after any flip.
    pub side: Side,
    /// Resolved cross-axis alignment after any align-flip.
    pub align: Align,
    /// Combined resolved [`Placement`].
    pub placement: Placement,
    /// `true` when the primary side flipped to the opposite side to avoid clipping.
    pub flipped_side: bool,
    /// `true` when cross-axis alignment flipped between Start and End to avoid clipping.
    pub flipped_align: bool,
    /// `true` when the surface shifted to stay inside the viewport margin.
    pub shifted: bool,
}

impl Default for FloatingPlacement {
    fn default() -> Self {
        Self::new(Placement::BottomStart)
    }
}

impl FloatingPlacement {
    /// Creates a floating placement config starting from `placement`, with a 4 pt gap, 8 pt
    /// viewport margin, side flip, alignment flip, shift, and viewport fit enabled.
    pub fn new(placement: Placement) -> Self {
        Self {
            placement,
            gap: 4.0,
            margin: DEFAULT_MARGIN,
            flip: true,
            flip_align: true,
            shift: true,
            round: false,
            fit: true,
            boundary: None,
            scope: None,
        }
    }

    /// Distance in points between the anchor edge and the floating surface (default `4.0`).
    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = if gap.is_finite() { gap } else { 0.0 };
        self
    }

    /// Minimum inset in points from viewport/boundary edges (default `8.0`).
    pub fn margin(mut self, margin: f32) -> Self {
        self.margin = if margin.is_finite() { margin.max(0.0) } else { 0.0 };
        self
    }

    /// Whether the surface flips to the opposite side when overflowing (default `true`).
    pub fn flip(mut self, flip: bool) -> Self {
        self.flip = flip;
        self
    }

    /// Whether `Start`/`End` alignment flips to the opposite end when overflowing (default `true`).
    pub fn flip_align(mut self, flip_align: bool) -> Self {
        self.flip_align = flip_align;
        self
    }

    /// Whether the surface shifts along its axes to stay inside the viewport margin (default `true`).
    pub fn shift(mut self, shift: bool) -> Self {
        self.shift = shift;
        self
    }

    /// Rounds the resolved origin to whole points (`Math.round`, halves up) (default `false`).
    pub fn round(mut self, round: bool) -> Self {
        self.round = round;
        self
    }

    /// When applying to an [`El`], uses [`El::anchored_fit`] so overflowing surfaces shrink
    /// instead of running off-screen (default `true`). Set to `false` for [`El::anchored`].
    pub fn fit(mut self, fit: bool) -> Self {
        self.fit = fit;
        self
    }

    /// Confines [`Self::apply`] to the element keyed `boundary_key` via [`El::anchored_in`].
    pub fn boundary(mut self, boundary_key: impl Into<String>) -> Self {
        let key = boundary_key.into();
        self.boundary = (!key.is_empty()).then_some(key);
        self
    }

    /// Associates [`Self::apply_rect`] overlays with the element keyed `scope_key` via
    /// [`El::anchored_scope`] for modal hit/focus scoping and stacking order without anchoring
    /// position to that element. Passing an empty string clears any previously configured scope.
    pub fn scope(mut self, scope_key: impl Into<String>) -> Self {
        let key = scope_key.into();
        self.scope = (!key.is_empty()).then_some(key);
        self
    }

    /// Updates the preferred [`Placement`] while preserving gap, margin, collision flags, fit,
    /// rounding, boundary, and scope.
    pub(crate) fn set_placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    /// Returns the configured preferred [`Placement`].
    pub const fn placement(&self) -> Placement {
        self.placement
    }

    /// Returns the configured gap in points.
    pub const fn gap_points(&self) -> f32 {
        self.gap
    }

    /// Returns the configured viewport/boundary margin in points.
    pub const fn margin_points(&self) -> f32 {
        self.margin
    }

    /// Returns the configured anchor scope key, if any.
    pub fn scope_key(&self) -> Option<&str> {
        self.scope.as_deref()
    }

    /// Computes the floating rectangle against a window of `(width, height)`.
    pub fn compute(&self, anchor: [f32; 4], size: (f32, f32), window: (f32, f32)) -> FloatingRect {
        self.compute_in(anchor, size, [0.0, 0.0, window.0, window.1])
    }

    /// Computes the floating rectangle bounded inside `bounds` (`[x0, y0, x1, y1]`).
    pub fn compute_in(&self, anchor: [f32; 4], size: (f32, f32), bounds: [f32; 4]) -> FloatingRect {
        let finite_or_zero = |v: f32| if v.is_finite() { v } else { 0.0 };
        let anchor = anchor.map(finite_or_zero);
        let bounds = bounds.map(finite_or_zero);
        let (w, h) = (finite_or_zero(size.0).max(0.0), finite_or_zero(size.1).max(0.0));
        let (orig_side, orig_align) = self.placement.split();
        let (left_min, top_min) = (
            (bounds[0] + self.margin).clamp(-f32::MAX, f32::MAX),
            (bounds[1] + self.margin).clamp(-f32::MAX, f32::MAX),
        );
        let (right_max, bottom_max) = (
            (bounds[2] - self.margin).clamp(-f32::MAX, f32::MAX),
            (bounds[3] - self.margin).clamp(-f32::MAX, f32::MAX),
        );
        let along = |lo: f32, hi: f32, len: f32, align: Align| match align {
            Align::Start => lo,
            Align::Center => ((f64::from(lo) + f64::from(hi) - f64::from(len)) * 0.5) as f32,
            Align::End => hi - len,
        };

        let mut side = orig_side;
        let mut align = orig_align;
        let (mut x, mut y) = match side {
            Side::Top => (along(anchor[0], anchor[2], w, align), anchor[1] - h - self.gap),
            Side::Bottom => (along(anchor[0], anchor[2], w, align), anchor[3] + self.gap),
            Side::Left => (anchor[0] - w - self.gap, along(anchor[1], anchor[3], h, align)),
            Side::Right => (anchor[2] + self.gap, along(anchor[1], anchor[3], h, align)),
        };

        let mut flipped_side = false;
        if self.flip {
            match side {
                Side::Bottom if y + h > bottom_max && anchor[1] - h - self.gap >= top_min => {
                    y = anchor[1] - h - self.gap;
                    side = Side::Top;
                    flipped_side = true;
                }
                Side::Top if y < top_min && anchor[3] + self.gap + h <= bottom_max => {
                    y = anchor[3] + self.gap;
                    side = Side::Bottom;
                    flipped_side = true;
                }
                Side::Right if x + w > right_max && anchor[0] - w - self.gap >= left_min => {
                    x = anchor[0] - w - self.gap;
                    side = Side::Left;
                    flipped_side = true;
                }
                Side::Left if x < left_min && anchor[2] + self.gap + w <= right_max => {
                    x = anchor[2] + self.gap;
                    side = Side::Right;
                    flipped_side = true;
                }
                _ => {}
            }
        }

        let vertical = matches!(side, Side::Top | Side::Bottom);
        let mut flipped_align = false;
        if self.flip_align {
            let (pos, lo, hi, len, b_lo, b_hi) = if vertical {
                (&mut x, anchor[0], anchor[2], w, left_min, right_max)
            } else {
                (&mut y, anchor[1], anchor[3], h, top_min, bottom_max)
            };
            match align {
                Align::End if *pos < b_lo && lo + len <= b_hi => {
                    *pos = lo;
                    align = Align::Start;
                    flipped_align = true;
                }
                Align::Start if *pos + len > b_hi && hi - len >= b_lo => {
                    *pos = hi - len;
                    align = Align::End;
                    flipped_align = true;
                }
                _ => {}
            }
        }

        let mut shifted = false;
        if self.shift {
            let (orig_x, orig_y) = (x, y);
            if vertical {
                x = x.clamp(left_min, (right_max - w).max(left_min));
                y = y.max(top_min);
            } else {
                y = y.clamp(top_min, (bottom_max - h).max(top_min));
                x = x.max(left_min);
            }
            shifted = (x - orig_x).abs() > f32::EPSILON || (y - orig_y).abs() > f32::EPSILON;
        }

        if self.round {
            x = (x + 0.5).floor();
            y = (y + 0.5).floor();
        }

        FloatingRect {
            rect: [x, y, x + w, y + h],
            side,
            align,
            placement: Placement::from_parts(side, align),
            flipped_side,
            flipped_align,
            shifted,
        }
    }

    fn apply_options(&self, mut el: El) -> El {
        el = el.anchored_margin(self.margin);
        if !self.flip {
            el = el.anchored_flip(false);
        }
        if !self.flip_align {
            el = el.anchored_flip_align(false);
        }
        if !self.shift {
            el = el.anchored_shift(false);
        }
        if self.round {
            el = el.anchored_round();
        }
        if let Some(boundary) = &self.boundary {
            el = el.anchored_in(boundary.clone());
        }
        el
    }

    /// Attaches Rune's live anchor positioning ([`El::anchored_fit`] or [`El::anchored`],
    /// [`El::anchored_margin`], `flip` / `flip_align` / `shift`, optional [`El::anchored_round`],
    /// and optional [`El::anchored_in`]) to `content`. Keyed anchors already scope modal stacking
    /// to `anchor_key` (use [`Self::apply_rect`] for an explicit [`El::anchored_scope`]).
    pub fn apply(&self, content: El, anchor_key: &str) -> El {
        let (side, align) = self.placement.split();
        let el = if self.fit {
            content.anchored_fit(anchor_key, side, align, self.gap)
        } else {
            content.anchored(anchor_key, side, align, self.gap)
        };
        self.apply_options(el)
    }

    /// Attaches Rune's live explicit-rect anchor positioning ([`El::anchored_rect_fit`] or
    /// [`El::anchored_rect`], [`El::anchored_margin`], `flip` / `flip_align` / `shift`, optional
    /// [`El::anchored_round`], optional [`El::anchored_in`], and optional [`El::anchored_scope`])
    /// to `content` against window-point rect `anchor_rect = [x, y, w, h]`.
    pub fn apply_rect(&self, content: El, anchor_rect: [f32; 4]) -> El {
        let (side, align) = self.placement.split();
        let el = if self.fit {
            content.anchored_rect_fit(anchor_rect, side, align, self.gap)
        } else {
            content.anchored_rect(anchor_rect, side, align, self.gap)
        };
        let mut el = self.apply_options(el);
        if let Some(scope) = &self.scope {
            el = el.anchored_scope(scope.clone());
        }
        el
    }
}

#[cfg(test)]
#[path = "floating_tests.rs"]
mod floating_tests;

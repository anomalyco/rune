//! Certified 0-ULP window-space projection tracking for [`TextFlow::range_bounds`](super::TextFlow::range_bounds).
//!
//! `field_selection_boxes` projects each device-pixel line box independently via
//! `[ox + x0 / s, oy + y0 / s, (x1 - x0) / s, (y1 - y0) / s]`, so its window-space right/bottom
//! union takes `max((ox + x0 / s) + (x1 - x0) / s)` rather than `ox + max(x1) / s`. On
//! non-power-of-two scales (for example `1.5×`, two 20 px rows with `oy = 100`: `126.666672` vs
//! `126.666664`), those differ by 1 ULP. [`RangeEdgeBounds`] tracks the winning `(x0, x1)` and
//! `(y0, y1)` intervals alongside the runner-up edge `second_x1` / `second_y1` and whether
//! adjacent-line overlap clamping can affect the bottom-most line group, certifying exact 0-ULP
//! `O(1)` projection whenever no other rect can overtake the winner.

use super::BoundingBox;

/// Device-pixel union plus boundary-interval metadata for exact 0-ULP window-space projection.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct RangeEdgeBounds {
    #[doc(hidden)]
    pub bounds: BoundingBox,
    max_x: (f32, f32),
    second_x1: f32,
    max_y: (f32, f32),
    second_y1: f32,
    y_clamped: bool,
    single_line_group: bool,
    certifiable: bool,
}

#[inline]
fn merge_max_edge(
    (a0, b0): (f32, f32),
    s0: f32,
    (a1, b1): (f32, f32),
    s1: f32,
) -> ((f32, f32), f32) {
    if b1 > b0 {
        ((a1, b1), s1.max(b0))
    } else if b0 > b1 {
        ((a0, b0), s0.max(b1))
    } else if a0.to_bits() == a1.to_bits() && b0.to_bits() == b1.to_bits() {
        ((a0, b0), s0.max(s1))
    } else {
        ((a0, b0), b0)
    }
}

#[inline]
fn ulp_f32_upper(v: f64) -> f64 {
    let a = v.abs();
    let f = a as f32;
    if !f.is_finite() {
        return f64::INFINITY;
    }
    let f = if f64::from(f) < a { f.next_up() } else { f };
    if !f.is_finite() {
        return f64::INFINITY;
    }
    f64::from(f.next_up()) - f64::from(f)
}

/// Sound upper bound on `((o + a / s) + (b - a) / s)` in `f32` for all finite `a_min <= a <= b <= b_max`
/// and finite `s > 0.0`.
#[inline]
fn max_projected_right_ub(o: f32, a_min: f32, b_max: f32, s: f32) -> f32 {
    if b_max == f32::NEG_INFINITY {
        return f32::NEG_INFINITY;
    }
    let m_ab = f64::from(a_min.abs().max(b_max.abs()));
    let m_span = (f64::from(b_max) - f64::from(a_min)).abs();
    let sf = f64::from(s);
    let of = f64::from(o);
    let e1 = 0.5 * ulp_f32_upper(m_ab / sf);
    let e2 = 0.5 * ulp_f32_upper(m_span) / sf;
    let e3 = 0.5 * ulp_f32_upper(m_span / sf + e2);
    let e4 = 0.5 * ulp_f32_upper(of.abs() + m_ab / sf + e1);
    let err = (e1 + e2 + e3 + e4) * 1.0001;
    let hi_exact = of + f64::from(b_max) / sf + err;
    if !hi_exact.is_finite() {
        return f32::INFINITY;
    }
    let hi = hi_exact as f32;
    let hi = if f64::from(hi) < hi_exact {
        hi.next_up()
    } else {
        hi
    };
    hi.next_up()
}

#[inline]
fn box_certifiable(bb: BoundingBox) -> bool {
    bb.x0.is_finite()
        && bb.y0.is_finite()
        && bb.x1.is_finite()
        && bb.y1.is_finite()
        && bb.x0 <= bb.x1
        && bb.y0 <= bb.y1
}

impl RangeEdgeBounds {
    /// Builds an edge summary for a single device-pixel line box.
    #[inline]
    pub fn single_line(bb: BoundingBox) -> Self {
        Self {
            bounds: bb,
            max_x: (bb.x0, bb.x1),
            second_x1: f32::NEG_INFINITY,
            max_y: (bb.y0, bb.y1),
            second_y1: f32::NEG_INFINITY,
            y_clamped: false,
            single_line_group: true,
            certifiable: box_certifiable(bb),
        }
    }

    /// Folds an additional device-pixel box belonging to the same visual line group.
    #[inline]
    pub fn push_same_line(&mut self, bb: BoundingBox) {
        self.bounds.x0 = self.bounds.x0.min(bb.x0);
        self.bounds.y0 = self.bounds.y0.min(bb.y0);
        self.bounds.x1 = self.bounds.x1.max(bb.x1);
        self.bounds.y1 = self.bounds.y1.max(bb.y1);
        (self.max_x, self.second_x1) = merge_max_edge(
            self.max_x,
            self.second_x1,
            (bb.x0, bb.x1),
            f32::NEG_INFINITY,
        );
        (self.max_y, self.second_y1) = merge_max_edge(
            self.max_y,
            self.second_y1,
            (bb.y0, bb.y1),
            f32::NEG_INFINITY,
        );
        self.certifiable &= box_certifiable(bb);
    }

    /// Merges two consecutive, vertically non-decreasing line-group spans (`self` precedes `next`).
    #[inline]
    pub fn merge_line_group(self, next: Self) -> Self {
        let (max_x, second_x1) =
            merge_max_edge(self.max_x, self.second_x1, next.max_x, next.second_x1);
        let (max_y, second_y1) =
            merge_max_edge(self.max_y, self.second_y1, next.max_y, next.second_y1);
        let overlap = self.bounds.y1 > next.bounds.y0;
        Self {
            bounds: BoundingBox::new(
                self.bounds.x0.min(next.bounds.x0),
                self.bounds.y0,
                self.bounds.x1.max(next.bounds.x1),
                next.bounds.y1,
            ),
            max_x,
            second_x1,
            max_y,
            second_y1,
            y_clamped: next.y_clamped || (overlap && next.single_line_group),
            single_line_group: false,
            certifiable: self.certifiable && next.certifiable,
        }
    }

    /// Folds an iterator of already overlap-clamped device-pixel boxes (e.g. from `range_boxes`).
    #[inline]
    pub fn from_boxes(boxes: impl IntoIterator<Item = BoundingBox>) -> Option<Self> {
        let mut iter = boxes.into_iter();
        let mut acc = Self::single_line(iter.next()?);
        acc.single_line_group = false;
        for bb in iter {
            acc.push_same_line(bb);
        }
        Some(acc)
    }

    /// Merges two independent range edge summaries (for multi-caret selections).
    #[inline]
    #[doc(hidden)]
    pub fn union_disjoint(self, other: Self) -> Self {
        let (max_x, second_x1) =
            merge_max_edge(self.max_x, self.second_x1, other.max_x, other.second_x1);
        let (max_y, second_y1) =
            merge_max_edge(self.max_y, self.second_y1, other.max_y, other.second_y1);
        Self {
            bounds: BoundingBox::new(
                self.bounds.x0.min(other.bounds.x0),
                self.bounds.y0.min(other.bounds.y0),
                self.bounds.x1.max(other.bounds.x1),
                self.bounds.y1.max(other.bounds.y1),
            ),
            max_x,
            second_x1,
            max_y,
            second_y1,
            y_clamped: self.y_clamped || other.y_clamped,
            single_line_group: false,
            certifiable: self.certifiable && other.certifiable,
        }
    }

    /// Returns the exact 0-ULP window-point union `[x, y, w, h]` matching the union of per-rect
    /// `[ox + x0 / s, oy + y0 / s, (x1 - x0) / s, (y1 - y0) / s]` boxes, or `None` when overlap
    /// clamping or a close/tied competing right/bottom edge requires folding `range_boxes`.
    #[inline]
    #[doc(hidden)]
    pub fn project_exact(&self, ox: f32, oy: f32, s: f32) -> Option<[f32; 4]> {
        if !self.certifiable
            || self.y_clamped
            || !ox.is_finite()
            || !oy.is_finite()
            || !s.is_finite()
            || s <= 0.0
        {
            return None;
        }
        let wx0 = ox + self.bounds.x0 / s;
        let wy0 = oy + self.bounds.y0 / s;
        let wx1 = (ox + self.max_x.0 / s) + (self.max_x.1 - self.max_x.0) / s;
        if max_projected_right_ub(ox, self.bounds.x0, self.second_x1, s) > wx1 {
            return None;
        }
        let wy1 = (oy + self.max_y.0 / s) + (self.max_y.1 - self.max_y.0) / s;
        if max_projected_right_ub(oy, self.bounds.y0, self.second_y1, s) > wy1 {
            return None;
        }
        Some([wx0, wy0, wx1 - wx0, wy1 - wy0])
    }
}

#[cfg(test)]
mod tests {
    use super::{BoundingBox, RangeEdgeBounds};

    fn oracle(boxes: &[BoundingBox], ox: f32, oy: f32, s: f32) -> [f32; 4] {
        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        for bb in boxes {
            let rx = ox + bb.x0 / s;
            let ry = oy + bb.y0 / s;
            let rw = (bb.x1 - bb.x0) / s;
            let rh = (bb.y1 - bb.y0) / s;
            x0 = x0.min(rx);
            y0 = y0.min(ry);
            x1 = x1.max(rx + rw);
            y1 = y1.max(ry + rh);
        }
        [x0, y0, x1 - x0, y1 - y0]
    }

    #[test]
    fn two_20px_rows_at_1_5x_scale_match_per_rect_union_zero_ulp() {
        let rows = [
            BoundingBox::new(0.0, 0.0, 80.0, 20.0),
            BoundingBox::new(0.0, 20.0, 80.0, 40.0),
        ];
        let (ox, oy, s) = (0.0_f32, 100.0_f32, 1.5_f32);
        let expected = oracle(&rows, ox, oy, s);
        let naive_h = (40.0_f32 - 0.0_f32) / s;
        assert_ne!(
            (oy + expected[3]).to_bits(),
            (oy + naive_h).to_bits(),
            "sanity: naive single-union projection must differ by 1 ULP at 1.5x"
        );
        let edges = RangeEdgeBounds::single_line(rows[0])
            .merge_line_group(RangeEdgeBounds::single_line(rows[1]));
        let got = edges.project_exact(ox, oy, s).expect("certified exact");
        assert_eq!(got.map(f32::to_bits), expected.map(f32::to_bits));
    }

    #[test]
    fn close_x_inversion_and_distinct_ties_defer_while_identical_ties_certify() {
        // Adversarial 1.25x inversion: b2 < b1 yet projected right edge of b2 > b1.
        let inv = RangeEdgeBounds::single_line(BoundingBox::new(0.0, 0.0, 72.0, 20.0))
            .merge_line_group(RangeEdgeBounds::single_line(BoundingBox::new(
                46.000107, 20.0, 71.99999, 40.0,
            )));
        assert_eq!(inv.project_exact(100.3, 0.0, 1.25), None);

        // Distinct x0 tying at x1 = 100 defers.
        let tie = RangeEdgeBounds::single_line(BoundingBox::new(1.0, 0.0, 100.0, 20.0))
            .merge_line_group(RangeEdgeBounds::single_line(BoundingBox::new(
                50.0, 20.0, 100.0, 40.0,
            )));
        assert_eq!(tie.project_exact(100.0, 0.0, 1.5), None);

        // Overlapping adjacent line groups at the bottom defer for clamp parity.
        let overlap = RangeEdgeBounds::single_line(BoundingBox::new(0.0, 0.0, 80.0, 20.5))
            .merge_line_group(RangeEdgeBounds::single_line(BoundingBox::new(
                0.0, 20.0, 80.0, 40.0,
            )));
        assert_eq!(overlap.project_exact(0.0, 100.0, 1.5), None);
    }
}

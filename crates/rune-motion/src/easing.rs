//! Timing curves for tweens: CSS `cubic-bezier()`, `steps()` and `linear()`.

/// A CSS timing function: maps progress `x ∈ [0, 1]` to eased progress.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Easing {
    Linear,
    /// `cubic-bezier(x1, y1, x2, y2)`, solved exactly like browsers do.
    CubicBezier(CubicBezier),
    /// `steps(n, position)`.
    Steps(u16, StepPosition),
    /// CSS `linear(...)`: piecewise-linear stops `[x, y]`, sorted by `x`, from `x = 0` to `x = 1`.
    /// Use [`crate::Spring::css_linear`] to bake a spring for the web.
    Piecewise(&'static [[f32; 2]]),
}

/// Where a `steps()` jump happens (CSS `jump-start`, `jump-end`, `jump-none`, `jump-both`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepPosition {
    Start,
    End,
    None,
    Both,
}

impl Easing {
    pub const LINEAR: Easing = Easing::Linear;
    pub const EASE: Easing = Easing::cubic(0.25, 0.1, 0.25, 1.0);
    pub const EASE_IN: Easing = Easing::cubic(0.42, 0.0, 1.0, 1.0);
    pub const EASE_OUT: Easing = Easing::cubic(0.0, 0.0, 0.58, 1.0);
    pub const EASE_IN_OUT: Easing = Easing::cubic(0.42, 0.0, 0.58, 1.0);
    /// Kit's CSS enter: `cubic-bezier(.2,.8,.2,1)`, 150 ms.
    pub const ENTER: Easing = Easing::cubic(0.2, 0.8, 0.2, 1.0);
    /// Kit's CSS exit: `cubic-bezier(.4,0,1,1)`, 110 ms.
    pub const EXIT: Easing = Easing::cubic(0.4, 0.0, 1.0, 1.0);
    /// Kit's overshoot for marks: `cubic-bezier(.34,1.45,.64,1)`.
    pub const OVERSHOOT: Easing = Easing::cubic(0.34, 1.45, 0.64, 1.0);
    /// Kit's draw-on: `cubic-bezier(.45,0,.2,1)`.
    pub const DRAW_ON: Easing = Easing::cubic(0.45, 0.0, 0.2, 1.0);

    /// `cubic-bezier(x1, y1, x2, y2)`. `x1` and `x2` are clamped to `[0, 1]` like CSS requires.
    pub const fn cubic(x1: f32, y1: f32, x2: f32, y2: f32) -> Easing {
        Easing::CubicBezier(CubicBezier::new(x1, y1, x2, y2))
    }

    /// Eased progress at `x`.
    #[inline]
    pub fn eval(&self, x: f32) -> f32 {
        self.eval_with_slope(x).0
    }

    /// `(y, dy/dx)` at `x`. The slope turns into velocity when a tween is retargeted.
    #[inline]
    pub fn eval_with_slope(&self, x: f32) -> (f32, f32) {
        if !x.is_finite() {
            return if x.is_nan() {
                (0.0, 0.0)
            } else if x.is_sign_positive() {
                self.eval_with_slope(1.0)
            } else {
                self.eval_with_slope(0.0)
            };
        }
        match self {
            Easing::Linear => (x, 1.0),
            Easing::CubicBezier(b) => b.eval_with_slope(x),
            Easing::Steps(n, pos) => (steps(x, *n, *pos), 0.0),
            Easing::Piecewise(stops) => piecewise(x, stops),
        }
    }

    /// Whether this timing function continuously and monotonically maps `[0, 1]` onto `[0, 1]`
    /// without overshoot, undershoot, reversal, or discrete steps.
    ///
    /// Used by [`crate::PropClass::reduce_preserving_easing`] to guard opt-in easing preservation
    /// under Reduce Motion: [`Easing::OVERSHOOT`], [`Easing::Steps`], non-monotonic or jumping
    /// [`Easing::Piecewise`] tables, and non-finite parameters return `false`.
    pub fn is_monotonic_unit(&self) -> bool {
        match self {
            Easing::Linear => true,
            Easing::CubicBezier(b) => b.is_monotonic_unit(),
            Easing::Steps(_, _) => false,
            Easing::Piecewise(stops) => piecewise_is_monotonic_unit(stops),
        }
    }

    /// When this timing function is [`Easing::Piecewise`] or [`Easing::Steps`] and progress `x`
    /// in `[0, 1)` sits inside a constant-value span (including clamped leading/trailing spans,
    /// consecutive flat stops with equal `y`, or a discrete step), returns the phase `end` in
    /// `(x, 1.0]` where that span ends.
    ///
    /// Returns `None` for other easings, non-finite or out-of-range `x`, empty or malformed stop
    /// tables (non-finite or unsorted `x`), and non-flat segments.
    pub fn flat_segment_end(&self, x: f64) -> Option<f64> {
        match self {
            Easing::Steps(n, _) => steps_flat_end(x, *n),
            Easing::Piecewise(stops) => piecewise_flat_end(x, stops),
            _ => None,
        }
    }
}

/// A unit cubic Bézier through (0,0), (x1,y1), (x2,y2), (1,1), stored as polynomial coefficients.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicBezier {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl CubicBezier {
    pub const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        let x1 = if x1.is_nan() || x1 < 0.0 { 0.0 } else if x1 > 1.0 { 1.0 } else { x1 };
        let x2 = if x2.is_nan() || x2 < 0.0 { 0.0 } else if x2 > 1.0 { 1.0 } else { x2 };
        CubicBezier { x1, y1, x2, y2 }
    }

    #[inline]
    fn coefficients(a1: f32, a2: f32) -> (f32, f32, f32) {
        let c = 3.0 * a1;
        let b = 3.0 * (a2 - a1) - c;
        let a = 1.0 - c - b;
        (a, b, c)
    }

    /// Solves `x(t) = x` the way WebKit's `UnitBezier` does (Newton, then bisection), then returns
    /// `y(t)` and `dy/dx`.
    pub fn eval_with_slope(&self, x: f32) -> (f32, f32) {
        if !x.is_finite() {
            return if x.is_nan() {
                (0.0, 0.0)
            } else if x.is_sign_positive() {
                self.eval_with_slope(1.0)
            } else {
                self.eval_with_slope(0.0)
            };
        }
        if !(self.x1.is_finite() && self.y1.is_finite() && self.x2.is_finite() && self.y2.is_finite()) {
            return (x.clamp(0.0, 1.0), 1.0);
        }
        if x <= 0.0 {
            let s = self.slope_at(0.0);
            return (0.0, if s.is_finite() { s } else { 0.0 });
        }
        if x >= 1.0 {
            let s = self.slope_at(1.0);
            return (1.0, if s.is_finite() { s } else { 0.0 });
        }
        let t = self.solve_t(x);
        let (ay, by, cy) = Self::coefficients(self.y1, self.y2);
        let y = ((ay * t + by) * t + cy) * t;
        let s = self.slope_at(t);
        if y.is_finite() && s.is_finite() { (y, s) } else { (x.clamp(0.0, 1.0), 1.0) }
    }

    /// Eased progress `y` at `x`, without the slope [`eval_with_slope`](Self::eval_with_slope)
    /// also returns.
    #[inline]
    pub fn eval(&self, x: f32) -> f32 {
        self.eval_with_slope(x).0
    }

    /// Whether this unit cubic Bézier is monotonically non-decreasing on `[0, 1]` (and therefore
    /// bounded within `[0, 1]` with no overshoot, undershoot, or reversal).
    pub fn is_monotonic_unit(&self) -> bool {
        if !(self.x1.is_finite()
            && self.y1.is_finite()
            && self.x2.is_finite()
            && self.y2.is_finite()
            && (0.0..=1.0).contains(&self.x1)
            && (0.0..=1.0).contains(&self.x2))
        {
            return false;
        }
        if self.y1 < 0.0 || self.y2 > 1.0 {
            return false;
        }
        let y1 = f64::from(self.y1);
        let y2 = f64::from(self.y2);
        // y(t) = a t^3 + b t^2 + c t; y'(t) = 3a t^2 + 2b t + c.
        // Endpoints already satisfy y'(0) = 3 y1 >= 0 and y'(1) = 3(1 - y2) >= 0.
        let c = 3.0 * y1;
        let b = 3.0 * (y2 - y1) - c;
        let a = 1.0 - c - b;
        let qa = 3.0 * a;
        let qb = 2.0 * b;
        if qa > 0.0 {
            let neg_qb = -qb;
            if neg_qb > 0.0 && neg_qb < 2.0 * qa {
                return 4.0 * qa * c >= qb * qb;
            }
        }
        true
    }

    fn slope_at(&self, t: f32) -> f32 {
        let (ax, bx, cx) = Self::coefficients(self.x1, self.x2);
        let (ay, by, cy) = Self::coefficients(self.y1, self.y2);
        let dx = (3.0 * ax * t + 2.0 * bx) * t + cx;
        let dy = (3.0 * ay * t + 2.0 * by) * t + cy;
        if dx.abs() < 1e-6 {
            // Vertical tangent (x1 = 0 at t = 0): report a steep but finite slope.
            return if dy == 0.0 { 0.0 } else { dy.signum() * 1e3 };
        }
        dy / dx
    }

    fn solve_t(&self, x: f32) -> f32 {
        const EPS: f32 = 1e-7;
        let (ax, bx, cx) = Self::coefficients(self.x1, self.x2);
        let sample = |t: f32| ((ax * t + bx) * t + cx) * t;
        let mut t = x;
        for _ in 0..8 {
            let err = sample(t) - x;
            if err.abs() < EPS {
                return t;
            }
            let d = (3.0 * ax * t + 2.0 * bx) * t + cx;
            if d.abs() < 1e-6 {
                break;
            }
            t -= err / d;
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        t = x;
        for _ in 0..40 {
            let v = sample(t);
            if (v - x).abs() < EPS {
                break;
            }
            if x > v {
                lo = t;
            } else {
                hi = t;
            }
            t = (lo + hi) * 0.5;
        }
        t
    }
}

fn steps(x: f32, n: u16, pos: StepPosition) -> f32 {
    if x.is_nan() {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    if x <= 0.0 && !matches!(pos, StepPosition::Start | StepPosition::Both) {
        return 0.0;
    }
    let n = n.max(1) as f32;
    let mut step = (x.max(0.0) * n).floor();
    if matches!(pos, StepPosition::Start | StepPosition::Both) {
        step += 1.0;
    }
    let jumps = match pos {
        StepPosition::Start | StepPosition::End => n,
        StepPosition::Both => n + 1.0,
        StepPosition::None => (n - 1.0).max(1.0),
    };
    (step.min(jumps) / jumps).clamp(0.0, 1.0)
}

fn piecewise_is_monotonic_unit(stops: &[[f32; 2]]) -> bool {
    match stops {
        [] => true,
        [_] => false,
        _ => {
            // `contains` is already false for a NaN or infinite `y`, so it needs no separate finite check.
            if stops.iter().any(|&[x, y]| !x.is_finite() || !(0.0..=1.0).contains(&y)) {
                return false;
            }
            let first = stops[0];
            let last = stops[stops.len() - 1];
            if first[0] < 0.0 || last[0] > 1.0 || first[1] != 0.0 || last[1] != 1.0 {
                return false;
            }
            stops.windows(2).all(|w| {
                let [x0, y0] = w[0];
                let [x1, y1] = w[1];
                x1 >= x0 && y1 >= y0 && (x1 > x0 || y1 == y0)
            })
        }
    }
}

fn piecewise(x: f32, stops: &[[f32; 2]]) -> (f32, f32) {
    if !x.is_finite() {
        return if x.is_nan() {
            (0.0, 0.0)
        } else if x.is_sign_positive() {
            piecewise(1.0, stops)
        } else {
            piecewise(0.0, stops)
        };
    }
    match stops {
        [] => (x, 1.0),
        [only] => {
            if only[1].is_finite() { (only[1], 0.0) } else { (x.clamp(0.0, 1.0), 1.0) }
        }
        _ => {
            if stops.iter().any(|&[sx, sy]| !sx.is_finite() || !sy.is_finite())
                || stops.windows(2).any(|w| w[1][0] < w[0][0])
            {
                return (x.clamp(0.0, 1.0), 1.0);
            }
            let first = stops[0];
            let last = stops[stops.len() - 1];
            if x < first[0] {
                return (first[1], 0.0);
            }
            if x > last[0] {
                return (last[1], 0.0);
            }
            let i = stops.partition_point(|s| s[0] <= x).clamp(1, stops.len() - 1);
            let [x0, y0] = stops[i - 1];
            let [x1, y1] = stops[i];
            let dx = f64::from(x1) - f64::from(x0);
            if dx <= 0.0 {
                return (y1, 0.0);
            }
            let slope64 = (f64::from(y1) - f64::from(y0)) / dx;
            let offset = f64::from(x) - f64::from(x0);
            let y = if offset == 0.0 { y0 } else { (f64::from(y0) + offset * slope64) as f32 };
            let slope = slope64 as f32;
            (if y.is_finite() { y } else { y1 }, if slope.is_finite() { slope } else { 0.0 })
        }
    }
}

fn steps_flat_end(x: f64, n: u16) -> Option<f64> {
    if !x.is_finite() || !(0.0..1.0).contains(&x) {
        return None;
    }
    let n = n.max(1);
    let nf = f64::from(n);
    let n32 = f32::from(n);
    let xf = x as f32;
    if xf >= 1.0 {
        return Some(1.0);
    }
    // Match `steps(x as f32, n, _)` so rounding `x` down to `f32` at a `k / n` boundary never
    // sleeps through a full step while still displaying the previous step's value.
    let step = f64::from((xf.max(0.0) * n32).floor());
    let next = step + 1.0;
    if next >= nf {
        return Some(1.0);
    }
    let mut end = (next / nf).min(1.0);
    if ((end as f32) * n32).floor() < next as f32 {
        end = f64::from((end as f32).next_up()).min(1.0);
    }
    (end > x).then_some(end)
}

fn piecewise_flat_end(x: f64, stops: &[[f32; 2]]) -> Option<f64> {
    if !x.is_finite() || !(0.0..1.0).contains(&x) || stops.is_empty() {
        return None;
    }
    if stops.iter().any(|&[sx, sy]| !sx.is_finite() || !sy.is_finite())
        || stops.windows(2).any(|w| w[1][0] < w[0][0])
    {
        return None;
    }
    if stops.len() == 1 {
        return Some(1.0);
    }
    let xf = x as f32;
    let first_x = stops[0][0];
    let last_x = stops[stops.len() - 1][0];
    let clamped = xf.clamp(first_x, last_x);
    let cur_y = piecewise(xf, stops).0;
    if !cur_y.is_finite() {
        return None;
    }
    if xf >= last_x {
        return (last_x < 1.0).then_some(1.0);
    }
    let mut end_x = if xf < first_x {
        f64::from(first_x).min(1.0)
    } else {
        x
    };
    let mut i = stops.partition_point(|s| s[0] <= clamped).clamp(1, stops.len() - 1);
    while i < stops.len() {
        let [_, y0] = stops[i - 1];
        let [x1, y1] = stops[i];
        if y0 != cur_y || y1 != cur_y {
            break;
        }
        let next_end = f64::from(x1).min(1.0);
        if next_end > end_x {
            end_x = next_end;
        }
        if next_end >= 1.0 {
            return Some(1.0);
        }
        i += 1;
    }
    if i == stops.len() && last_x < 1.0 && stops[stops.len() - 1][1] == cur_y {
        end_x = 1.0;
    }
    (end_x > x).then_some(end_x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_bezier_known_values() {
        // Chrome: getComputedTiming for `ease` at 50 % progress is ~0.8024.
        let y = Easing::EASE.eval(0.5);
        assert!((y - 0.802_4).abs() < 1e-3, "{y}");
        let y = Easing::EASE_IN_OUT.eval(0.5);
        assert!((y - 0.5).abs() < 1e-5);
        assert_eq!(Easing::EASE_OUT.eval(0.0), 0.0);
        assert_eq!(Easing::EASE_OUT.eval(1.0), 1.0);
        // The overshoot curve rises above 1.
        assert!((0..100).any(|i| Easing::OVERSHOOT.eval(i as f32 / 100.0) > 1.05));
    }

    #[test]
    fn bezier_is_monotone_in_x_and_solves_exactly() {
        let b = CubicBezier::new(0.2, 0.8, 0.2, 1.0);
        let (ax, bx, cx) = CubicBezier::coefficients(b.x1, b.x2);
        for i in 1..1000 {
            let x = i as f32 / 1000.0;
            let t = b.solve_t(x);
            let back = ((ax * t + bx) * t + cx) * t;
            assert!((back - x).abs() < 1e-5);
        }
    }

    #[test]
    fn eval_is_the_slope_free_half_of_eval_with_slope() {
        for b in [CubicBezier::new(0.2, 0.8, 0.2, 1.0), CubicBezier::new(0.34, 1.45, 0.64, 1.0)] {
            for i in 0..=100 {
                let x = i as f32 / 100.0;
                assert_eq!(b.eval(x), b.eval_with_slope(x).0);
            }
        }
        // A control polygon on the diagonal eases linearly, as SVG's spline key times expect.
        let linear = CubicBezier::new(0.25, 0.25, 0.75, 0.75);
        for i in 0..=10 {
            let x = i as f32 / 10.0;
            assert!((linear.eval(x) - x).abs() < 1e-6, "x = {x}");
        }
    }

    #[test]
    fn steps_follow_css() {
        assert_eq!(steps(0.0, 4, StepPosition::End), 0.0);
        assert_eq!(steps(0.3, 4, StepPosition::End), 0.25);
        assert_eq!(steps(0.3, 4, StepPosition::Start), 0.5);
        assert_eq!(steps(0.5, 2, StepPosition::None), 1.0);
        assert_eq!(steps(0.4, 2, StepPosition::Both), 1.0 / 3.0);
        assert_eq!(steps(1.0, 3, StepPosition::Both), 1.0);
    }

    #[test]
    fn piecewise_linear() {
        let e = Easing::Piecewise(&[[0.0, 0.0], [0.5, 0.8], [1.0, 1.0]]);
        assert!((e.eval(0.25) - 0.4).abs() < 1e-6);
        assert!((e.eval(0.75) - 0.9).abs() < 1e-6);
        assert_eq!(e.eval_with_slope(0.25).1, 1.6);
    }

    #[test]
    fn piecewise_clamped_regions_have_zero_slope() {
        let easing = Easing::Piecewise(&[[0.25, 0.0], [0.75, 1.0]]);
        assert_eq!(easing.eval_with_slope(0.0), (0.0, 0.0));
        assert_eq!(easing.eval_with_slope(0.125), (0.0, 0.0));
        assert_eq!(easing.eval_with_slope(0.25), (0.0, 2.0));
        assert_eq!(easing.eval_with_slope(0.5), (0.5, 2.0));
        assert_eq!(easing.eval_with_slope(0.75), (1.0, 2.0));
        assert_eq!(easing.eval_with_slope(0.875), (1.0, 0.0));
        assert_eq!(easing.eval_with_slope(1.0), (1.0, 0.0));
        assert_eq!(easing.eval_with_slope(-0.5), (0.0, 0.0));
        assert_eq!(easing.eval_with_slope(1.5), (1.0, 0.0));
        assert_eq!(easing.eval_with_slope(f32::NEG_INFINITY), (0.0, 0.0));
        assert_eq!(easing.eval_with_slope(f32::INFINITY), (1.0, 0.0));
        assert_eq!(easing.eval_with_slope(f32::NAN), (0.0, 0.0));

        // Multi-segment curve with clamped leading and trailing regions.
        let multi = Easing::Piecewise(&[[0.25, 0.125], [0.5, 0.625], [0.75, 0.875]]);
        assert_eq!(multi.eval_with_slope(0.125), (0.125, 0.0));
        assert_eq!(multi.eval_with_slope(0.25), (0.125, 2.0));
        assert_eq!(multi.eval_with_slope(0.375), (0.375, 2.0));
        assert_eq!(multi.eval_with_slope(0.5), (0.625, 1.0));
        assert_eq!(multi.eval_with_slope(0.625), (0.75, 1.0));
        assert_eq!(multi.eval_with_slope(0.75), (0.875, 1.0));
        assert_eq!(multi.eval_with_slope(0.875), (0.875, 0.0));

        // Full-range endpoints keep one-sided slopes; strictly out-of-range inputs clamp flat.
        let unit = Easing::Piecewise(&[[0.0, 0.0], [1.0, 1.0]]);
        assert_eq!(unit.eval_with_slope(-0.5), (0.0, 0.0));
        assert_eq!(unit.eval_with_slope(0.0), (0.0, 1.0));
        assert_eq!(unit.eval_with_slope(1.0), (1.0, 1.0));
        assert_eq!(unit.eval_with_slope(1.5), (1.0, 0.0));

        // Single-stop stays flat; empty slice remains the identity-linear fallback.
        let single = Easing::Piecewise(&[[0.5, 0.7]]);
        assert_eq!(single.eval_with_slope(0.125), (0.7, 0.0));
        assert_eq!(single.eval_with_slope(0.5), (0.7, 0.0));
        assert_eq!(single.eval_with_slope(0.875), (0.7, 0.0));
        let empty = Easing::Piecewise(&[]);
        assert_eq!(empty.eval_with_slope(0.0), (0.0, 1.0));
        assert_eq!(empty.eval_with_slope(0.5), (0.5, 1.0));
        assert_eq!(empty.eval_with_slope(1.0), (1.0, 1.0));

        // Duplicate-x vertical jumps never emit NaN and hold endpoint values outside the range.
        let jump_only = Easing::Piecewise(&[[0.5, 0.25], [0.5, 0.75]]);
        assert_eq!(jump_only.eval_with_slope(0.25), (0.25, 0.0));
        assert_eq!(jump_only.eval_with_slope(0.5), (0.75, 0.0));
        assert_eq!(jump_only.eval_with_slope(0.75), (0.75, 0.0));

        let lead_jump = Easing::Piecewise(&[[0.25, 0.0], [0.25, 0.5], [0.75, 1.0]]);
        assert_eq!(lead_jump.eval_with_slope(0.125), (0.0, 0.0));
        assert_eq!(lead_jump.eval_with_slope(0.25), (0.5, 1.0));
        assert_eq!(lead_jump.eval_with_slope(0.875), (1.0, 0.0));

        let trail_jump = Easing::Piecewise(&[[0.25, 0.0], [0.75, 0.5], [0.75, 1.0]]);
        assert_eq!(trail_jump.eval_with_slope(0.125), (0.0, 0.0));
        assert_eq!(trail_jump.eval_with_slope(0.75), (1.0, 0.0));
        assert_eq!(trail_jump.eval_with_slope(0.875), (1.0, 0.0));
    }

    #[test]
    fn piecewise_flat_segment_end_cases() {
        let lead = Easing::Piecewise(&[[0.0, 0.0], [0.20, 0.0], [1.0, 1.0]]);
        assert_eq!(lead.flat_segment_end(0.0), Some(f64::from(0.20f32)));
        assert_eq!(lead.flat_segment_end(0.10), Some(f64::from(0.20f32)));
        assert_eq!(lead.flat_segment_end(f64::from(0.20f32)), None);
        assert_eq!(lead.flat_segment_end(0.5), None);
        assert_eq!(lead.flat_segment_end(1.0), None);
        assert_eq!(lead.flat_segment_end(-0.1), None);
        assert_eq!(lead.flat_segment_end(f64::NAN), None);

        // Mid-cycle shelf and consecutive flat stops.
        let mid = Easing::Piecewise(&[[0.0, 0.0], [0.4, 0.5], [0.5, 0.5], [0.6, 0.5], [1.0, 1.0]]);
        assert_eq!(mid.flat_segment_end(0.2), None);
        assert_eq!(mid.flat_segment_end(f64::from(0.4f32)), Some(f64::from(0.6f32)));
        assert_eq!(mid.flat_segment_end(0.55), Some(f64::from(0.6f32)));
        assert_eq!(mid.flat_segment_end(f64::from(0.6f32)), None);

        // Vertical jump ends the flat segment at the jump x.
        let jump = Easing::Piecewise(&[[0.0, 0.0], [0.2, 0.0], [0.2, 0.5], [0.5, 0.5], [1.0, 1.0]]);
        assert_eq!(jump.flat_segment_end(0.0), Some(f64::from(0.2f32)));
        assert_eq!(jump.flat_segment_end(f64::from(0.2f32)), Some(f64::from(0.5f32)));

        // Leading and trailing clamped regions.
        let clamped = Easing::Piecewise(&[[0.1, 0.0], [0.8, 1.0]]);
        assert_eq!(clamped.flat_segment_end(0.0), Some(f64::from(0.1f32)));
        assert_eq!(clamped.flat_segment_end(0.5), None);
        assert_eq!(clamped.flat_segment_end(f64::from(0.8f32)), Some(1.0));
        assert_eq!(clamped.flat_segment_end(0.95), Some(1.0));

        // Single stop, empty, unsorted, NaN, and non-piecewise easings.
        assert_eq!(Easing::Piecewise(&[[0.5, 0.3]]).flat_segment_end(0.1), Some(1.0));
        assert_eq!(Easing::Piecewise(&[]).flat_segment_end(0.1), None);
        assert_eq!(Easing::Piecewise(&[[0.5, 0.0], [0.2, 0.0]]).flat_segment_end(0.1), None);
        assert_eq!(Easing::Piecewise(&[[0.0, f32::NAN], [1.0, 0.0]]).flat_segment_end(0.1), None);
        assert_eq!(Easing::LINEAR.flat_segment_end(0.0), None);
        assert_eq!(Easing::EASE_IN_OUT.flat_segment_end(0.0), None);
    }

    #[test]
    fn steps_flat_segment_end_cases() {
        for pos in [StepPosition::Start, StepPosition::End, StepPosition::None, StepPosition::Both] {
            let e = Easing::Steps(8, pos);
            assert_eq!(e.flat_segment_end(0.0), Some(0.125));
            assert_eq!(e.flat_segment_end(0.05), Some(0.125));
            assert_eq!(e.flat_segment_end(0.125), Some(0.25));
            assert_eq!(e.flat_segment_end(0.9), Some(1.0));
            assert_eq!(e.flat_segment_end(1.0), None);
            assert_eq!(e.flat_segment_end(-0.1), None);
            assert_eq!(e.flat_segment_end(f64::NAN), None);
            assert_eq!(Easing::Steps(0, pos).flat_segment_end(0.25), Some(1.0));
            assert_eq!(Easing::Steps(1, pos).flat_segment_end(0.25), Some(1.0));
        }
        // 13 / 22 rounds down in f32 so (f32(13/22) * 22.0).floor() == 12; the wake boundary
        // must land on an f32 that already evaluates to step 13.
        let e22 = Easing::Steps(22, StepPosition::End);
        let end = e22.flat_segment_end(12.0 / 22.0).unwrap();
        assert!(end > 12.0 / 22.0);
        assert_eq!(e22.eval(end as f32), 13.0 / 22.0);
        let at_edge = e22.flat_segment_end(13.0 / 22.0).unwrap();
        assert!(at_edge > 13.0 / 22.0 && at_edge < 14.0 / 22.0);
        assert_eq!(e22.eval(at_edge as f32), 13.0 / 22.0);
    }
}

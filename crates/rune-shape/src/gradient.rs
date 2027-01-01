//! Linear and radial colour gradients and 2D rotation helpers for [`Shape`](super::Shape).

use std::sync::Arc;

use rune_core::color::Color;

/// Maximum colour stops stored on a [`Gradient`].
pub(crate) const MAX_STOPS: usize = 64;

/// Radius of a radial gradient: a circle (`f32`) or an `[rx, ry]` ellipse.
///
/// Used by both `El::radial_gradient` (in element points) and [`Gradient::radial`] (in shape
/// coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RadialRadius(pub [f32; 2]);

impl From<f32> for RadialRadius {
    fn from(r: f32) -> Self {
        Self([r, r])
    }
}

impl From<[f32; 2]> for RadialRadius {
    fn from(r: [f32; 2]) -> Self {
        Self(r)
    }
}

impl From<(f32, f32)> for RadialRadius {
    fn from((rx, ry): (f32, f32)) -> Self {
        Self([rx, ry])
    }
}

/// Geometry of a [`Gradient`], in shape coordinates.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientKind {
    /// Linear ramp from `start` (`t = 0`) to `end` (`t = 1`).
    Linear { start: [f32; 2], end: [f32; 2] },
    /// CSS-angled linear ramp (`0` bottom-to-top, `PI / 2` left-to-right, `PI` top-to-bottom)
    /// spanning the filled geometry's bounding box.
    LinearAngle { angle: f32 },
    /// Elliptical or circular radial ramp from `center` (`t = 0`) to `radius` (`t = 1`),
    /// rotated clockwise by `rotation` radians about `center`.
    Radial { center: [f32; 2], radius: [f32; 2], rotation: f32 },
}

/// Compact stop storage: `0` or `2` normalized `(position, color)` stops live inline with zero
/// heap allocation (single-stop inputs always expand to `[(0.0, c), (1.0, c)]`); ramps of `3..`
/// stops spill to a reference-counted slice so clones and geometry transforms share them.
enum Stops {
    Empty,
    Pair([(f32, Color); 2]),
    Heap(Arc<[(f32, Color)]>),
    /// Radial gradient stops paired with an explicit focal/highlight point (fits in 48 B).
    Focal { focal: [f32; 2], stops: Arc<[(f32, Color)]> },
}

impl Stops {
    #[inline]
    fn as_slice(&self) -> &[(f32, Color)] {
        match self {
            Self::Empty => &[],
            Self::Pair(pair) => pair.as_slice(),
            Self::Heap(v) | Self::Focal { stops: v, .. } => v,
        }
    }

    #[inline]
    fn focal(&self) -> Option<[f32; 2]> {
        match self {
            Self::Focal { focal, .. } => Some(*focal),
            _ => None,
        }
    }

    fn with_focal(self, focal: [f32; 2]) -> Self {
        if !focal[0].is_finite() || !focal[1].is_finite() {
            return self;
        }
        match self {
            Self::Empty => Self::Empty,
            Self::Pair(pair) => Self::Focal { focal, stops: Arc::from(pair.as_slice()) },
            Self::Heap(stops) | Self::Focal { stops, .. } => Self::Focal { focal, stops },
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    fn map_alpha(&self, a: f32) -> Self {
        if a == 1.0 {
            return self.clone();
        }
        let scale = |(t, c): (f32, Color)| (t, Color { a: c.a * a, ..c });
        match self {
            Self::Empty => Self::Empty,
            Self::Pair([s0, s1]) => Self::Pair([scale(*s0), scale(*s1)]),
            Self::Heap(v) => Self::Heap(v.iter().copied().map(scale).collect()),
            Self::Focal { focal, stops } => Self::Focal { focal: *focal, stops: stops.iter().copied().map(scale).collect() },
        }
    }

    #[cfg(test)]
    fn is_inline(&self) -> bool {
        !matches!(self, Self::Heap(_) | Self::Focal { .. })
    }
}

impl Clone for Stops {
    #[inline]
    fn clone(&self) -> Self {
        match self {
            Self::Empty => Self::Empty,
            Self::Pair(pair) => Self::Pair(*pair),
            Self::Heap(v) => Self::Heap(Arc::clone(v)),
            Self::Focal { focal, stops } => Self::Focal { focal: *focal, stops: Arc::clone(stops) },
        }
    }
}

impl PartialEq for Stops {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        // Stop positions `t` are filtered to finite `0.0..=1.0`; `Color` channels are kept as
        // passed, so a shared `Heap` ramp containing a `NaN` channel equals its own clones
        // (matching `Area` and `DiagramPathSpec` and keeping `LiveShape::set` diffing `O(1)`).
        if self.focal() != other.focal() {
            return false;
        }
        match (self, other) {
            (Self::Heap(a), Self::Heap(b))
            | (Self::Focal { stops: a, .. }, Self::Focal { stops: b, .. }) if Arc::ptr_eq(a, b) => true,
            _ => self.as_slice() == other.as_slice(),
        }
    }
}

impl std::fmt::Debug for Stops {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl std::hash::Hash for Stops {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        if let Some([fx, fy]) = self.focal() {
            true.hash(state);
            rune_core::color::hash_bits(fx).hash(state);
            rune_core::color::hash_bits(fy).hash(state);
        } else {
            false.hash(state);
        }
        let slice = self.as_slice();
        slice.len().hash(state);
        for &(t, c) in slice {
            rune_core::color::hash_bits(t).hash(state);
            c.hash(state);
        }
    }
}

/// A linear or radial colour gradient for filling vector [`Shape`](super::Shape) geometry.
///
/// Coordinates are in the shape's own coordinate space (the same space as polygon and path points,
/// stretched with [`Shape::view_box`](super::Shape::view_box) when set). Stops are sorted
/// `(position, color)` pairs along `0.0..=1.0` and interpolate in premultiplied colour, matching
/// `El::gradient`, `El::linear_gradient` and `El::radial_gradient`.
///
/// ```
/// use rune_core::Color;
/// use rune_shape::{Gradient, Shape};
///
/// let grad = Gradient::linear([0.0, 0.0], [100.0, 0.0], [(0.0, Color::WHITE), (1.0, Color::BLACK)]);
/// let band = Shape::new().fill_svg_gradient("M0 0 H100 V24 H0 Z", grad);
/// assert!(!band.is_empty());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    kind: GradientKind,
    stops: Stops,
}

fn normalize_stops(raw: &[(f32, Color)]) -> Stops {
    let mut inline = [(0.0f32, Color::TRANSPARENT); 2];
    let mut count = 0usize;
    let mut heap: Option<Vec<(f32, Color)>> = None;

    for (idx, &(t, c)) in raw.iter().enumerate() {
        if !t.is_finite() {
            continue;
        }
        let stop = (t.clamp(0.0, 1.0), c);
        if let Some(vec) = &mut heap {
            vec.push(stop);
        } else if count < 2 {
            inline[count] = stop;
            count += 1;
        } else {
            let est = (raw.len() - idx).saturating_add(2).clamp(3, MAX_STOPS);
            let mut vec = Vec::with_capacity(est);
            vec.push(inline[0]);
            vec.push(inline[1]);
            vec.push(stop);
            heap = Some(vec);
        }
    }

    if let Some(mut vec) = heap {
        rune_core::sort::sort_by_u64_key_stable(&mut vec, |s| {
            u64::from(rune_core::sort::f32_sort_key(s.0))
        });
        vec.truncate(MAX_STOPS);
        Stops::Heap(Arc::from(vec))
    } else {
        match count {
            0 => Stops::Empty,
            1 => {
                let c = inline[0].1;
                Stops::Pair([(0.0, c), (1.0, c)])
            }
            _ => {
                if inline[0].0.total_cmp(&inline[1].0).is_gt() {
                    inline.swap(0, 1);
                }
                Stops::Pair(inline)
            }
        }
    }
}

impl Gradient {
    /// A linear gradient from `start` (`0.0`) to `end` (`1.0`) in shape coordinates.
    pub fn linear(start: [f32; 2], end: [f32; 2], stops: impl AsRef<[(f32, Color)]>) -> Gradient {
        let valid = start[0].is_finite() && start[1].is_finite() && end[0].is_finite() && end[1].is_finite();
        let stops = if valid { normalize_stops(stops.as_ref()) } else { Stops::Empty };
        Gradient { kind: GradientKind::Linear { start, end }, stops }
    }

    /// A linear gradient at CSS `angle` radians (`0.0` bottom-to-top, `PI / 2` left-to-right,
    /// `PI` top-to-bottom), spanning the filled geometry's bounding box.
    pub fn linear_angle(angle: f32, stops: impl AsRef<[(f32, Color)]>) -> Gradient {
        let stops = if angle.is_finite() { normalize_stops(stops.as_ref()) } else { Stops::Empty };
        Gradient { kind: GradientKind::LinearAngle { angle }, stops }
    }

    /// A vertical linear gradient from `top` to `bottom` across the filled geometry's height
    /// (CSS `linear-gradient(180deg, top, bottom)`, matching `El::gradient`).
    pub fn vertical(top: Color, bottom: Color) -> Gradient {
        Gradient {
            kind: GradientKind::LinearAngle { angle: std::f32::consts::PI },
            stops: Stops::Pair([(0.0, top), (1.0, bottom)]),
        }
    }

    /// A radial gradient from `center` (`0.0`) to `radius` (`1.0`) in shape coordinates.
    /// Pass an `f32` for a circle or `[rx, ry]` / `(rx, ry)` for an ellipse.
    pub fn radial(
        center: [f32; 2],
        radius: impl Into<RadialRadius>,
        stops: impl AsRef<[(f32, Color)]>,
    ) -> Gradient {
        Self::radial_inner(center, radius.into().0, stops.as_ref())
    }

    /// Non-generic body of [`Self::radial`], shared by every radius and stop-slice type.
    fn radial_inner(center: [f32; 2], [rx, ry]: [f32; 2], stops: &[(f32, Color)]) -> Gradient {
        let valid = center[0].is_finite()
            && center[1].is_finite()
            && rx.is_finite()
            && ry.is_finite()
            && rx > 0.0
            && ry > 0.0;
        let stops = if valid { normalize_stops(stops) } else { Stops::Empty };
        Gradient {
            kind: GradientKind::Radial { center, radius: [rx, ry], rotation: 0.0 },
            stops,
        }
    }

    /// Whether this gradient has no valid stops (or invalid geometry) and paints nothing.
    pub fn is_empty(&self) -> bool {
        self.stops.is_empty()
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        match &self.stops {
            Stops::Empty | Stops::Pair(_) => 0,
            Stops::Heap(v) | Stops::Focal { stops: v, .. } => v.len().saturating_mul(std::mem::size_of::<(f32, Color)>()),
        }
    }

    /// Normalized, sorted `(position, color)` stops in `0.0..=1.0`.
    pub fn stops(&self) -> &[(f32, Color)] {
        self.stops.as_slice()
    }

    /// The gradient's geometry.
    #[doc(hidden)]
    pub fn kind(&self) -> GradientKind {
        self.kind
    }

    /// Optional radial gradient focal (highlight) point in shape coordinates.
    #[doc(hidden)]
    #[inline]
    pub fn focal(&self) -> Option<[f32; 2]> {
        self.stops.focal()
    }

    /// Attaches a focal (highlight) point in shape coordinates to a radial gradient.
    #[doc(hidden)]
    pub fn with_focal(mut self, focal: [f32; 2]) -> Gradient {
        if matches!(self.kind, GradientKind::Radial { .. }) {
            self.stops = self.stops.with_focal(focal);
        }
        self
    }

    /// Samples the gradient at normalized position `t` (clamped to `0.0..=1.0`), interpolating
    /// in premultiplied linear colour to match Rune's GPU and CPU gradient shaders.
    pub fn sample(&self, t: f32) -> Color {
        let stops = self.stops.as_slice();
        if stops.is_empty() {
            return Color::TRANSPARENT;
        }
        let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
        if t <= stops[0].0 {
            return stops[0].1;
        }
        let last = stops[stops.len() - 1];
        if t >= last.0 {
            return last.1;
        }
        for w in stops.windows(2) {
            let (t0, c0) = w[0];
            let (t1, c1) = w[1];
            if t <= t1 {
                let u = if t1 <= t0 + 1e-6 { 1.0 } else { ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) };
                return c0.mix_premul(c1, u);
            }
        }
        last.1
    }

    /// Returns a copy whose stop alphas are multiplied by `alpha` (clamped to `0.0..=1.0`).
    pub fn with_alpha(&self, alpha: f32) -> Gradient {
        let a = if alpha.is_finite() { alpha.clamp(0.0, 1.0) } else { 1.0 };
        Gradient {
            kind: self.kind,
            stops: self.stops.map_alpha(a),
        }
    }

    /// Returns a copy rotated clockwise by `radians` about `pivot` in shape coordinates.
    pub fn rotated(&self, radians: f32, pivot: [f32; 2]) -> Gradient {
        if !radians.is_finite() || radians.abs() <= 1e-6 || !pivot[0].is_finite() || !pivot[1].is_finite() {
            return self.clone();
        }
        let (sin, cos) = radians.sin_cos();
        let kind = match self.kind {
            GradientKind::Linear { start, end } => GradientKind::Linear {
                start: rotate_point(start, pivot, sin, cos),
                end: rotate_point(end, pivot, sin, cos),
            },
            GradientKind::LinearAngle { angle } => GradientKind::LinearAngle { angle: angle + radians },
            GradientKind::Radial { center, radius, rotation } => GradientKind::Radial {
                center: rotate_point(center, pivot, sin, cos),
                radius,
                rotation: rotation + radians,
            },
        };
        let mut stops = self.stops.clone();
        if let Some(f) = stops.focal() {
            stops = stops.with_focal(rotate_point(f, pivot, sin, cos));
        }
        Gradient { kind, stops }
    }

    /// Constructs a gradient from a pre-validated [`GradientKind`] and raw stop list.
    #[doc(hidden)]
    pub fn from_kind_and_stops(kind: GradientKind, stops: &[(f32, Color)]) -> Gradient {
        Gradient { kind, stops: normalize_stops(stops) }
    }

    /// Returns a copy transformed by column-major 2×3 affine matrix `[a, b, c, d, tx, ty]`
    /// (`x' = a * x + c * y + tx`, `y' = b * x + d * y + ty`).
    pub fn transformed(&self, affine: [f32; 6]) -> Gradient {
        if self.is_empty() || !affine.iter().all(|v| v.is_finite()) {
            return self.clone();
        }
        let [a, b, c, d, tx, ty] = affine;
        if (a - 1.0).abs() <= 1e-6
            && b.abs() <= 1e-6
            && c.abs() <= 1e-6
            && (d - 1.0).abs() <= 1e-6
            && tx.abs() <= 1e-6
            && ty.abs() <= 1e-6
        {
            return self.clone();
        }
        let [a, b, c, d, tx, ty] = affine.map(f64::from);
        let empty = || Gradient { kind: self.kind, stops: Stops::Empty };
        let xform = |p: [f32; 2]| {
            [
                (a * f64::from(p[0]) + c * f64::from(p[1]) + tx) as f32,
                (b * f64::from(p[0]) + d * f64::from(p[1]) + ty) as f32,
            ]
        };
        let kind = match self.kind {
            GradientKind::Linear { start, end } => {
                let s = xform(start);
                let e = xform(end);
                if !(s[0].is_finite() && s[1].is_finite() && e[0].is_finite() && e[1].is_finite())
                    || s == e
                {
                    return empty();
                }
                GradientKind::Linear { start: s, end: e }
            }
            GradientKind::LinearAngle { angle } => {
                let (sin_a, cos_a) = clean_sin_cos(angle);
                let (dx, dy) = (sin_a, -cos_a);
                let wx = a * dx + c * dy;
                let wy = b * dx + d * dy;
                let len = wx.hypot(wy);
                if !len.is_finite() || len <= 1e-12 {
                    return empty();
                }
                let next_angle = wx.atan2(-wy) as f32;
                if !next_angle.is_finite() {
                    return empty();
                }
                GradientKind::LinearAngle { angle: next_angle }
            }
            GradientKind::Radial { center, radius, rotation } => {
                let ctr = xform(center);
                let (rx0, ry0) = (f64::from(radius[0]), f64::from(radius[1]));
                let (sin_r, cos_r) = clean_sin_cos(rotation);
                let (u0x, u0y) = (rx0 * cos_r, rx0 * sin_r);
                let (v0x, v0y) = (-ry0 * sin_r, ry0 * cos_r);
                let (ux, uy) = (a * u0x + c * u0y, b * u0x + d * u0y);
                let (vx, vy) = (a * v0x + c * v0y, b * v0x + d * v0y);
                // Compute |det(J)| = |det(A) * rx0 * ry0| directly so exact rank-1 matrices stay
                // zero instead of retaining trig rounding residual from `ux * vy - uy * vx`.
                let det_j = ((a * d - b * c) * rx0 * ry0).abs();
                let s_xx = ux * ux + vx * vx;
                let s_yy = uy * uy + vy * vy;
                let s_xy = ux * uy + vx * vy;
                let trace = s_xx + s_yy;
                if !(det_j.is_finite() && trace.is_finite() && s_xy.is_finite() && det_j > 0.0) {
                    return empty();
                }
                // `clean_sin_cos` already snaps f32 quarter-turn inputs to exact zeros, so keep the
                // axis-aligned fast-path tolerance tight for highly anisotropic transforms.
                let (rx, ry, next_rot) = if s_xy.abs() <= 1e-12 * trace {
                    (s_xx.sqrt() as f32, s_yy.sqrt() as f32, 0.0)
                } else {
                    let diff = s_xx - s_yy;
                    let disc = diff.hypot(2.0 * s_xy);
                    let rx_major = (0.5 * (trace + disc)).sqrt();
                    let ry_minor = if rx_major > 0.0 { det_j / rx_major } else { 0.0 };
                    let theta = 0.5 * (2.0 * s_xy).atan2(diff);
                    (rx_major as f32, ry_minor as f32, theta as f32)
                };
                if !(ctr[0].is_finite()
                    && ctr[1].is_finite()
                    && rx.is_finite()
                    && ry.is_finite()
                    && next_rot.is_finite()
                    && rx > 0.0
                    && ry > 0.0)
                {
                    return empty();
                }
                GradientKind::Radial { center: ctr, radius: [rx, ry], rotation: next_rot }
            }
        };
        let mut stops = self.stops.clone();
        if let Some(f) = stops.focal() {
            let tf = xform(f);
            if tf[0].is_finite() && tf[1].is_finite() {
                stops = stops.with_focal(tf);
            }
        }
        Gradient { kind, stops }
    }
}

/// Returns `(sin(rad), cos(rad))` in `f64`, snapping exact `f32` quarter-turn
/// representations (such as `PI` and `FRAC_PI_2`) to exact cardinal unit vectors.
#[inline]
fn clean_sin_cos(rad: f32) -> (f64, f64) {
    let r = f64::from(rad);
    let q = (r / core::f64::consts::FRAC_PI_2).round();
    let is_exact_quarter = q.is_finite()
        && q.abs() <= 4.0
        && (rad == (q * core::f64::consts::FRAC_PI_2) as f32
            || rad == (q as f32) * core::f32::consts::FRAC_PI_2);
    if is_exact_quarter {
        match (q as i64).rem_euclid(4) {
            0 => (0.0, 1.0),
            1 => (1.0, 0.0),
            2 => (0.0, -1.0),
            _ => (-1.0, 0.0),
        }
    } else {
        r.sin_cos()
    }
}

/// Rotates `p` clockwise by `(sin, cos)` about `pivot` (matching Rune's y-down screen space).
#[inline]
pub(crate) fn rotate_point(p: [f32; 2], pivot: [f32; 2], sin: f32, cos: f32) -> [f32; 2] {
    let dx = p[0] - pivot[0];
    let dy = p[1] - pivot[1];
    [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
}

/// Flattens the rectangle `rect = [x, y, w, h]` with corner `radii = [tl, tr, br, bl]` into a
/// closed polygon in clockwise order, clamping overlapping radii as CSS does.
#[doc(hidden)]
pub fn rounded_rect_points(rect: [f32; 4], radii: [f32; 4]) -> Vec<[f32; 2]> {
    let [x, y, w, h] = rect;
    if !(w > 0.0 && h > 0.0 && x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return Vec::new();
    }
    let mut r = radii.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let mut f = 1.0f32;
    if r[0] + r[1] > w { f = f.min(w / (r[0] + r[1])); }
    if r[2] + r[3] > w { f = f.min(w / (r[2] + r[3])); }
    if r[0] + r[3] > h { f = f.min(h / (r[0] + r[3])); }
    if r[1] + r[2] > h { f = f.min(h / (r[1] + r[2])); }
    for v in &mut r {
        *v *= f;
    }
    if r == [0.0; 4] {
        return vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]];
    }
    let mut pts = Vec::new();
    let corners = [
        ([x + r[0], y + r[0]], r[0], std::f32::consts::PI, 1.5 * std::f32::consts::PI),
        ([x + w - r[1], y + r[1]], r[1], 1.5 * std::f32::consts::PI, std::f32::consts::TAU),
        ([x + w - r[2], y + h - r[2]], r[2], 0.0, std::f32::consts::FRAC_PI_2),
        ([x + r[3], y + h - r[3]], r[3], std::f32::consts::FRAC_PI_2, std::f32::consts::PI),
    ];
    for (c, rad, a0, a1) in corners {
        if rad <= 1e-4 {
            pts.push(c);
        } else {
            let arc_len = rad * std::f32::consts::FRAC_PI_2;
            let steps = ((arc_len / super::TOLERANCE).sqrt() * 0.5).ceil().clamp(2.0, 64.0) as usize;
            for step in 0..=steps {
                let a = a0 + (a1 - a0) * (step as f32 / steps as f32);
                let (s, co) = a.sin_cos();
                let p = [c[0] + rad * co, c[1] + rad * s];
                if pts.last().is_none_or(|&prev| (prev[0] - p[0]).hypot(prev[1] - p[1]) > 1e-4) {
                    pts.push(p);
                }
            }
        }
    }
    if pts.len() > 2 && (pts[0][0] - pts[pts.len() - 1][0]).hypot(pts[0][1] - pts[pts.len() - 1][1]) <= 1e-4 {
        pts.pop();
    }
    pts
}

impl super::Shape {
    /// Fills the simple polygon through `points` with `gradient`.
    pub fn fill_gradient(mut self, points: impl Into<Vec<[f32; 2]>>, gradient: Gradient) -> super::Shape {
        let points = points.into();
        if points.len() >= 3 && !gradient.is_empty() {
            let gradient = self.push_gradient(gradient);
            self.ops.push(super::Op::FillGradient { points, gradient });
        }
        self
    }

    /// Fills `path` under [`FillRule::NonZero`](super::FillRule::NonZero) with `gradient`.
    pub fn fill_path_gradient(self, path: &super::Path, gradient: Gradient) -> super::Shape {
        self.fill_path_gradient_with(path, super::FillRule::NonZero, gradient)
    }

    /// Fills all subpaths of `path` together under `rule` with `gradient`.
    pub fn fill_path_gradient_with(
        mut self,
        path: &super::Path,
        rule: super::FillRule,
        gradient: Gradient,
    ) -> super::Shape {
        if gradient.is_empty() {
            return self;
        }
        let contours: Vec<Vec<[f32; 2]>> = path
            .subpaths
            .iter()
            .filter(|sub| sub.points.len() >= 3)
            .map(|sub| sub.points.clone())
            .collect();
        if !contours.is_empty() || rule.is_inverse() {
            let gradient = self.push_gradient(gradient);
            self.ops.push(super::Op::FillCompoundGradient { contours, rule, gradient });
        }
        self
    }

    /// Fills pre-triangulated `area` with `gradient`.
    pub fn fill_area_gradient(mut self, area: &super::Area, gradient: Gradient) -> super::Shape {
        if (!area.is_empty() || area.rule().is_inverse()) && !gradient.is_empty() {
            let gradient = self.push_gradient(gradient);
            self.ops.push(super::Op::FillAreaGradient { area: area.clone(), gradient });
        }
        self
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`](super::Path::from_svg) and fills it
    /// under [`FillRule::NonZero`](super::FillRule::NonZero) with `gradient`.
    pub fn fill_svg_gradient(self, d: &str, gradient: Gradient) -> super::Shape {
        self.fill_svg_gradient_with(d, super::FillRule::NonZero, gradient)
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`](super::Path::from_svg) and fills all
    /// subpaths under `rule` with `gradient`.
    pub fn fill_svg_gradient_with(self, d: &str, rule: super::FillRule, gradient: Gradient) -> super::Shape {
        let path = super::Path::from_svg(d);
        self.fill_path_gradient_with(&path, rule, gradient)
    }

    /// Fills the axis-aligned rectangle `[x, y, width, height]` with `gradient`.
    pub fn rect_gradient(self, rect: [f32; 4], gradient: Gradient) -> super::Shape {
        self.rounded_rect_corners_gradient(rect, [0.0; 4], gradient)
    }

    /// Like [`Self::rect_gradient`], with uniform corner `radius` in points.
    pub fn rounded_rect_gradient(self, rect: [f32; 4], radius: f32, gradient: Gradient) -> super::Shape {
        self.rounded_rect_corners_gradient(rect, [radius; 4], gradient)
    }

    /// Like [`Self::rect_gradient`], with per-corner `radii` `[tl, tr, br, bl]` in points.
    pub fn rounded_rect_corners_gradient(
        mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        gradient: Gradient,
    ) -> super::Shape {
        if !gradient.is_empty() && rect.iter().all(|v| v.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0 {
            let radii = radii.map(|r| if r.is_finite() { r.max(0.0) } else { 0.0 });
            let gradient = self.push_gradient(gradient);
            self.ops.push(super::Op::RectGradient { rect, radii, gradient });
        }
        self
    }

    /// Returns a copy of this shape rotated clockwise by `radians` about `pivot` in shape
    /// coordinates. Geometry and gradients turn directly without requiring an offscreen layer.
    pub fn rotated(&self, radians: f32, pivot: [f32; 2]) -> super::Shape {
        if !radians.is_finite() || radians.abs() <= 1e-6 || !pivot[0].is_finite() || !pivot[1].is_finite() {
            return self.clone();
        }
        let (sin, cos) = radians.sin_cos();
        let rot = |p: [f32; 2]| rotate_point(p, pivot, sin, cos);
        let gradients = self.gradients.iter().map(|g| g.rotated(radians, pivot)).collect();
        let mut clip_stack: Vec<[f32; 4]> = Vec::new();
        let mut ops = Vec::with_capacity(self.ops.len());
        for op in &self.ops {
            match op {
                super::Op::PushClipRect(r) => {
                    clip_stack.push(*r);
                    ops.push(super::Op::BeginLayer { opacity: 1.0, blend: rune_core::BlendMode::Normal, blur: 0.0, isolated: true });
                    continue;
                }
                super::Op::PopClipRect => {
                    if let Some([x0, y0, x1, y1]) = clip_stack.pop() {
                        ops.push(super::Op::BeginLayer { opacity: 1.0, blend: rune_core::BlendMode::DstIn, blur: 0.0, isolated: false });
                        if x1 > x0 && y1 > y0 {
                            ops.push(super::Op::Fill { points: vec![rot([x0, y0]), rot([x1, y0]), rot([x1, y1]), rot([x0, y1])], color: Color::WHITE, anti_alias: true });
                        }
                        ops.push(super::Op::EndGroup);
                        ops.push(super::Op::EndGroup);
                    }
                    continue;
                }
                _ => {}
            }
            ops.push(match op {
            super::Op::Stroke { points, closed, width, cap, color } => super::Op::Stroke {
                points: points.iter().copied().map(rot).collect(),
                closed: *closed,
                width: *width,
                cap: *cap,
                color: *color,
            },
            super::Op::Segment { a, b, width, cap, color } => super::Op::Segment {
                a: rot(*a),
                b: rot(*b),
                width: *width,
                cap: *cap,
                color: *color,
            },
            super::Op::Hidden => super::Op::Hidden,
            super::Op::StrokeStyled(styled) => super::Op::StrokeStyled(Box::new(super::StyledStrokeOp {
                points: styled.points.iter().copied().map(rot).collect(),
                closed: styled.closed,
                width: styled.width,
                style: styled.style.clone(),
                color: styled.color,
            })),
            super::Op::Fill { points, color, anti_alias } => super::Op::Fill {
                points: points.iter().copied().map(rot).collect(),
                color: *color,
                anti_alias: *anti_alias,
            },
            super::Op::FillCompound { contours, rule, color, anti_alias } => super::Op::FillCompound {
                contours: contours.iter().map(|c| c.iter().copied().map(rot).collect()).collect(),
                rule: *rule,
                color: *color,
                anti_alias: *anti_alias,
            },
            super::Op::FillArea { area, color, anti_alias } => super::Op::FillArea {
                area: area.rotated(radians, pivot),
                color: *color,
                anti_alias: *anti_alias,
            },
            super::Op::FillDiagram { spec, offset, color, budget } => super::Op::FillDiagram {
                spec: spec.rotated(radians, [pivot[0] - offset[0], pivot[1] - offset[1]]),
                offset: *offset,
                color: *color,
                budget: budget.clone(),
            },
            super::Op::Rect { rect, radius, color } => super::Op::Fill {
                points: rounded_rect_points(*rect, [*radius; 4]).into_iter().map(rot).collect(),
                color: *color,
                anti_alias: true,
            },
            super::Op::RectCorners(rc) => super::Op::Fill {
                points: rounded_rect_points(rc.rect, rc.radii).into_iter().map(rot).collect(),
                color: rc.color,
                anti_alias: true,
            },
            super::Op::Tris(tris) => super::Op::Tris(Box::new(super::TrisOp {
                points: tris.points.iter().copied().map(rot).collect(),
                colors: tris.colors.clone(),
            })),
            super::Op::FillGradient { points, gradient } => super::Op::FillGradient {
                points: points.iter().copied().map(rot).collect(),
                gradient: *gradient,
            },
            super::Op::FillCompoundGradient { contours, rule, gradient } => super::Op::FillCompoundGradient {
                contours: contours.iter().map(|c| c.iter().copied().map(rot).collect()).collect(),
                rule: *rule,
                gradient: *gradient,
            },
            super::Op::FillAreaGradient { area, gradient } => super::Op::FillAreaGradient {
                area: area.rotated(radians, pivot),
                gradient: *gradient,
            },
            super::Op::RectGradient { rect, radii, gradient } => super::Op::FillGradient {
                points: rounded_rect_points(*rect, *radii).into_iter().map(rot).collect(),
                gradient: *gradient,
            },
            super::Op::BeginGroup { opacity } => super::Op::BeginGroup { opacity: *opacity },
            super::Op::BeginLayer { opacity, blend, blur, isolated } => super::Op::BeginLayer { opacity: *opacity, blend: *blend, blur: *blur, isolated: *isolated },
            super::Op::FillLayer { color, blend } => super::Op::FillLayer { color: *color, blend: *blend },
            super::Op::EndGroup => super::Op::EndGroup,
            super::Op::Image(img) => {
                let [a, b, c, d, tx, ty] = img.transform;
                let [ntx, nty] = rot([tx, ty]);
                super::Op::Image(Box::new(super::ImageOp {
                    bytes: Arc::clone(&img.bytes),
                    size: img.size,
                    transform: [cos * a - sin * b, sin * a + cos * b, cos * c - sin * d, sin * c + cos * d, ntx, nty],
                    opacity: img.opacity,
                }))
            }
            super::Op::PushClipRect(_) | super::Op::PopClipRect => unreachable!(),
            });
        }
        super::Shape { ops, gradients, view_box: self.view_box, fixed_arity: self.fixed_arity }
    }
}

#[cfg(test)]
#[path = "gradient_tests.rs"]
mod tests;

//! Linear and radial colour gradients and 2D rotation helpers for [`Shape`](super::Shape).

use crate::color::Color;

/// Maximum colour stops stored on a [`ShapeGradient`].
pub(crate) const MAX_STOPS: usize = 64;

/// Radius of a radial gradient: a circle (`f32`) or an `[rx, ry]` ellipse.
///
/// Used by both `El::radial_gradient` (in element points) and [`ShapeGradient::radial`] (in shape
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

/// Geometry of a [`ShapeGradient`], in shape coordinates.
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

/// A linear or radial colour gradient for filling vector [`Shape`](super::Shape) geometry.
///
/// Coordinates are in the shape's own coordinate space (the same space as polygon and path points,
/// stretched with [`Shape::view_box`](super::Shape::view_box) when set). Stops are sorted
/// `(position, color)` pairs along `0.0..=1.0` and interpolate in premultiplied colour, matching
/// `El::gradient`, `El::linear_gradient` and `El::radial_gradient`.
///
/// ```
/// use rune_core::{Color, ShapeGradient, Shape};
///
/// let grad = ShapeGradient::linear([0.0, 0.0], [100.0, 0.0], [(0.0, Color::WHITE), (1.0, Color::BLACK)]);
/// let band = Shape::new().fill_svg_gradient("M0 0 H100 V24 H0 Z", grad);
/// assert!(!band.is_empty());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct ShapeGradient {
    kind: GradientKind,
    stops: Vec<(f32, Color)>,
}

fn normalize_stops(raw: &[(f32, Color)]) -> Vec<(f32, Color)> {
    let mut stops: Vec<(f32, Color)> = raw
        .iter()
        .copied()
        .filter(|(t, _)| t.is_finite())
        .map(|(t, c)| (t.clamp(0.0, 1.0), c))
        .collect();
    if stops.is_empty() {
        return stops;
    }
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    stops.truncate(MAX_STOPS);
    if stops.len() == 1 {
        let c = stops[0].1;
        stops = vec![(0.0, c), (1.0, c)];
    }
    stops
}

impl ShapeGradient {
    /// A linear gradient from `start` (`0.0`) to `end` (`1.0`) in shape coordinates.
    pub fn linear(start: [f32; 2], end: [f32; 2], stops: impl AsRef<[(f32, Color)]>) -> ShapeGradient {
        let valid = start[0].is_finite() && start[1].is_finite() && end[0].is_finite() && end[1].is_finite();
        let stops = if valid { normalize_stops(stops.as_ref()) } else { Vec::new() };
        ShapeGradient { kind: GradientKind::Linear { start, end }, stops }
    }

    /// A linear gradient at CSS `angle` radians (`0.0` bottom-to-top, `PI / 2` left-to-right,
    /// `PI` top-to-bottom), spanning the filled geometry's bounding box.
    pub fn linear_angle(angle: f32, stops: impl AsRef<[(f32, Color)]>) -> ShapeGradient {
        let stops = if angle.is_finite() { normalize_stops(stops.as_ref()) } else { Vec::new() };
        ShapeGradient { kind: GradientKind::LinearAngle { angle }, stops }
    }

    /// A vertical linear gradient from `top` to `bottom` across the filled geometry's height
    /// (CSS `linear-gradient(180deg, top, bottom)`, matching `El::gradient`).
    pub fn vertical(top: Color, bottom: Color) -> ShapeGradient {
        ShapeGradient::linear_angle(std::f32::consts::PI, [(0.0, top), (1.0, bottom)])
    }

    /// A radial gradient from `center` (`0.0`) to `radius` (`1.0`) in shape coordinates.
    /// Pass an `f32` for a circle or `[rx, ry]` / `(rx, ry)` for an ellipse.
    pub fn radial(
        center: [f32; 2],
        radius: impl Into<RadialRadius>,
        stops: impl AsRef<[(f32, Color)]>,
    ) -> ShapeGradient {
        let [rx, ry] = radius.into().0;
        let valid = center[0].is_finite()
            && center[1].is_finite()
            && rx.is_finite()
            && ry.is_finite()
            && rx > 0.0
            && ry > 0.0;
        let stops = if valid { normalize_stops(stops.as_ref()) } else { Vec::new() };
        ShapeGradient {
            kind: GradientKind::Radial { center, radius: [rx, ry], rotation: 0.0 },
            stops,
        }
    }

    /// Whether this gradient has no valid stops (or invalid geometry) and paints nothing.
    pub fn is_empty(&self) -> bool {
        self.stops.is_empty()
    }

    /// Normalized, sorted `(position, color)` stops in `0.0..=1.0`.
    pub fn stops(&self) -> &[(f32, Color)] {
        &self.stops
    }

    /// The gradient's geometry.
    #[doc(hidden)]
    pub fn kind(&self) -> GradientKind {
        self.kind
    }

    /// Samples the gradient at normalized position `t` (clamped to `0.0..=1.0`), interpolating
    /// in premultiplied linear colour to match Rune's GPU and CPU gradient shaders.
    pub fn sample(&self, t: f32) -> Color {
        if self.stops.is_empty() {
            return Color::TRANSPARENT;
        }
        let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
        if t <= self.stops[0].0 {
            return self.stops[0].1;
        }
        let last = self.stops[self.stops.len() - 1];
        if t >= last.0 {
            return last.1;
        }
        for w in self.stops.windows(2) {
            let (t0, c0) = w[0];
            let (t1, c1) = w[1];
            if t <= t1 {
                let u = if t1 <= t0 + 1e-6 { 1.0 } else { ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) };
                let a = c0.a + (c1.a - c0.a) * u;
                if a <= 1e-6 {
                    return Color::TRANSPARENT;
                }
                let r = (c0.r * c0.a + (c1.r * c1.a - c0.r * c0.a) * u) / a;
                let g = (c0.g * c0.a + (c1.g * c1.a - c0.g * c0.a) * u) / a;
                let b = (c0.b * c0.a + (c1.b * c1.a - c0.b * c0.a) * u) / a;
                return Color { r, g, b, a };
            }
        }
        last.1
    }

    /// Returns a copy whose stop alphas are multiplied by `alpha` (clamped to `0.0..=1.0`).
    pub fn with_alpha(&self, alpha: f32) -> ShapeGradient {
        let a = if alpha.is_finite() { alpha.clamp(0.0, 1.0) } else { 1.0 };
        ShapeGradient {
            kind: self.kind,
            stops: self.stops.iter().map(|&(t, c)| (t, Color { a: c.a * a, ..c })).collect(),
        }
    }

    /// Returns a copy rotated clockwise by `radians` about `pivot` in shape coordinates.
    pub fn rotated(&self, radians: f32, pivot: [f32; 2]) -> ShapeGradient {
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
        ShapeGradient { kind, stops: self.stops.clone() }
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

impl From<crate::gradient::Gradient> for ShapeGradient {
    fn from(g: crate::gradient::Gradient) -> Self {
        if g.is_empty() {
            return ShapeGradient { kind: GradientKind::LinearAngle { angle: 0.0 }, stops: Vec::new() };
        }
        ShapeGradient::linear_angle(g.angle(), g.stops())
    }
}

impl super::Shape {
    /// Fills the simple polygon through `points` with `gradient`.
    pub fn fill_gradient(mut self, points: impl Into<Vec<[f32; 2]>>, gradient: impl Into<ShapeGradient>) -> super::Shape {
        let gradient = gradient.into();
        let points = points.into();
        if points.len() >= 3 && !gradient.is_empty() {
            self.ops.push(super::Op::FillGradient { points, gradient });
        }
        self
    }

    /// Fills `path` under [`FillRule::NonZero`](super::FillRule::NonZero) with `gradient`.
    pub fn fill_path_gradient(self, path: &super::Path, gradient: impl Into<ShapeGradient>) -> super::Shape {
        self.fill_path_gradient_with(path, super::FillRule::NonZero, gradient)
    }

    /// Fills all subpaths of `path` together under `rule` with `gradient`.
    pub fn fill_path_gradient_with(
        mut self,
        path: &super::Path,
        rule: super::FillRule,
        gradient: impl Into<ShapeGradient>,
    ) -> super::Shape {
        let gradient = gradient.into();
        if gradient.is_empty() {
            return self;
        }
        let contours: Vec<Vec<[f32; 2]>> = path
            .subpaths
            .iter()
            .filter(|sub| sub.points.len() >= 3)
            .map(|sub| sub.points.clone())
            .collect();
        if !contours.is_empty() {
            self.ops.push(super::Op::FillCompoundGradient { contours, rule, gradient });
        }
        self
    }

    /// Fills pre-triangulated `area` with `gradient`.
    pub fn fill_area_gradient(mut self, area: &super::Area, gradient: impl Into<ShapeGradient>) -> super::Shape {
        let gradient = gradient.into();
        if !area.is_empty() && !gradient.is_empty() {
            self.ops.push(super::Op::FillAreaGradient { area: area.clone(), gradient });
        }
        self
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`](super::Path::from_svg) and fills it
    /// under [`FillRule::NonZero`](super::FillRule::NonZero) with `gradient`.
    pub fn fill_svg_gradient(self, d: &str, gradient: impl Into<ShapeGradient>) -> super::Shape {
        self.fill_svg_gradient_with(d, super::FillRule::NonZero, gradient)
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`](super::Path::from_svg) and fills all
    /// subpaths under `rule` with `gradient`.
    pub fn fill_svg_gradient_with(self, d: &str, rule: super::FillRule, gradient: impl Into<ShapeGradient>) -> super::Shape {
        let path = super::Path::from_svg(d);
        self.fill_path_gradient_with(&path, rule, gradient)
    }

    /// Fills the axis-aligned rectangle `[x, y, width, height]` with `gradient`.
    pub fn rect_gradient(self, rect: [f32; 4], gradient: impl Into<ShapeGradient>) -> super::Shape {
        self.rounded_rect_corners_gradient(rect, [0.0; 4], gradient)
    }

    /// Like [`Self::rect_gradient`], with uniform corner `radius` in points.
    pub fn rounded_rect_gradient(self, rect: [f32; 4], radius: f32, gradient: impl Into<ShapeGradient>) -> super::Shape {
        self.rounded_rect_corners_gradient(rect, [radius; 4], gradient)
    }

    /// Like [`Self::rect_gradient`], with per-corner `radii` `[tl, tr, br, bl]` in points.
    pub fn rounded_rect_corners_gradient(
        mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        gradient: impl Into<ShapeGradient>,
    ) -> super::Shape {
        let gradient = gradient.into();
        if !gradient.is_empty() && rect.iter().all(|v| v.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0 {
            let radii = radii.map(|r| if r.is_finite() { r.max(0.0) } else { 0.0 });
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
        let ops = self.ops.iter().map(|op| match op {
            super::Op::Stroke { points, closed, width, cap, color } => super::Op::Stroke {
                points: points.iter().copied().map(rot).collect(),
                closed: *closed,
                width: *width,
                cap: *cap,
                color: *color,
            },
            super::Op::Fill { points, color } => super::Op::Fill {
                points: points.iter().copied().map(rot).collect(),
                color: *color,
            },
            super::Op::FillCompound { contours, rule, color } => super::Op::FillCompound {
                contours: contours.iter().map(|c| c.iter().copied().map(rot).collect()).collect(),
                rule: *rule,
                color: *color,
            },
            super::Op::FillArea { area, color } => super::Op::FillArea {
                area: area.rotated(radians, pivot),
                color: *color,
            },
            super::Op::Rect { rect, radii, color } => super::Op::Fill {
                points: rounded_rect_points(*rect, *radii).into_iter().map(rot).collect(),
                color: *color,
            },
            super::Op::Tris { points, colors } => super::Op::Tris {
                points: points.iter().copied().map(rot).collect(),
                colors: colors.clone(),
            },
            super::Op::FillGradient { points, gradient } => super::Op::FillGradient {
                points: points.iter().copied().map(rot).collect(),
                gradient: gradient.rotated(radians, pivot),
            },
            super::Op::FillCompoundGradient { contours, rule, gradient } => super::Op::FillCompoundGradient {
                contours: contours.iter().map(|c| c.iter().copied().map(rot).collect()).collect(),
                rule: *rule,
                gradient: gradient.rotated(radians, pivot),
            },
            super::Op::FillAreaGradient { area, gradient } => super::Op::FillAreaGradient {
                area: area.rotated(radians, pivot),
                gradient: gradient.rotated(radians, pivot),
            },
            super::Op::RectGradient { rect, radii, gradient } => super::Op::FillGradient {
                points: rounded_rect_points(*rect, *radii).into_iter().map(rot).collect(),
                gradient: gradient.rotated(radians, pivot),
            },
        }).collect();
        super::Shape { ops, view_box: self.view_box }
    }
}

#[cfg(test)]
#[path = "gradient_tests.rs"]
mod tests;

//! Flattened 2D [`Path`] builder for [`Shape`](super::Shape).

use super::{dist, gradient, segments, svg_path};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Subpath {
    pub(crate) points: Vec<[f32; 2]>,
    pub(crate) closed: bool,
}

/// A path built from lines and Bézier curves, flattened to polylines for [`Shape`](super::Shape).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path {
    pub(crate) subpaths: Vec<Subpath>,
}

impl Path {
    pub fn new() -> Path { Path::default() }

    /// Parses an SVG 2 path data (`d`) string into a flattened `Path`.
    ///
    /// Supports all SVG 2 path commands in absolute and relative forms (`M/m`, `L/l`, `H/h`,
    /// `V/v`, `C/c`, `S/s`, `Q/q`, `T/t`, `A/a`, `Z/z`), implicit repeated commands,
    /// scientific-notation numbers, compact flag packing, and elliptical arcs (converted to cubic
    /// Bézier segments). Follows W3C SVG 2 and Blink/Chromium error handling: parsing stops at the
    /// first syntax error or non-finite value while preserving every valid segment parsed before it.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_core::shape::{LineCap, Path, Shape};
    ///
    /// let path = Path::from_svg("M0 10 C10 0 20 0 30 10 S50 20 60 10");
    /// let shape = Shape::new().stroke_path(&path, 2.0, LineCap::Round, Color::WHITE);
    /// assert!(!shape.is_empty());
    /// ```
    pub fn from_svg(d: &str) -> Path { svg_path::parse_into_path(d) }

    fn last(&self) -> [f32; 2] {
        self.subpaths.last().and_then(|s| s.points.last().copied()).unwrap_or([0.0, 0.0])
    }

    fn current(&mut self) -> &mut Subpath {
        if self.subpaths.last().is_none_or(|s| s.closed) {
            let start = self.last();
            self.subpaths.push(Subpath { points: vec![start], closed: false });
        }
        let idx = self.subpaths.len() - 1;
        &mut self.subpaths[idx]
    }

    pub fn move_to(mut self, p: [f32; 2]) -> Path {
        match self.subpaths.last_mut() {
            Some(s) if s.points.len() == 1 && !s.closed => s.points[0] = p,
            _ => self.subpaths.push(Subpath { points: vec![p], closed: false }),
        }
        self
    }

    pub fn line_to(mut self, p: [f32; 2]) -> Path {
        self.current().points.push(p);
        self
    }

    pub fn quad_to(mut self, c: [f32; 2], p: [f32; 2]) -> Path {
        let a = self.last();
        let n = segments(dist(a, c) + dist(c, p));
        let points = &mut self.current().points;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            points.push([
                u * u * a[0] + 2.0 * u * t * c[0] + t * t * p[0],
                u * u * a[1] + 2.0 * u * t * c[1] + t * t * p[1],
            ]);
        }
        self
    }

    pub fn cubic_to(mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]) -> Path {
        let a = self.last();
        let n = segments(dist(a, c1) + dist(c1, c2) + dist(c2, p));
        let points = &mut self.current().points;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let (b0, b1, b2, b3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            points.push([
                b0 * a[0] + b1 * c1[0] + b2 * c2[0] + b3 * p[0],
                b0 * a[1] + b1 * c1[1] + b2 * c2[1] + b3 * p[1],
            ]);
        }
        self
    }

    /// Adds the closed polygon through `points` as its own subpath, after any before it: an
    /// outline, then the holes or islands that go with it. Fewer than two points add nothing.
    ///
    /// ```
    /// use rune_core::shape::Path;
    ///
    /// let triangle = Path::new().polygon([[0.0, 0.0], [10.0, 0.0], [5.0, 8.0]]);
    /// assert_eq!(triangle, Path::new().move_to([0.0, 0.0]).line_to([10.0, 0.0]).line_to([5.0, 8.0]).close());
    /// ```
    pub fn polygon(mut self, points: impl Into<Vec<[f32; 2]>>) -> Path {
        let points = points.into();
        if points.len() < 2 {
            return self;
        }
        // A trailing `move_to` with nothing after it is replaced, as another `move_to` would.
        if self.subpaths.last().is_some_and(|s| s.points.len() == 1 && !s.closed) {
            self.subpaths.pop();
        }
        self.subpaths.push(Subpath { points, closed: true });
        self
    }

    pub fn close(mut self) -> Path {
        if let Some(s) = self.subpaths.last_mut() {
            s.closed = true;
        }
        self
    }

    /// Returns a copy of this path rotated clockwise by `radians` about `pivot`.
    pub fn rotated(&self, radians: f32, pivot: [f32; 2]) -> Path {
        if !radians.is_finite() || radians.abs() <= 1e-6 || !pivot[0].is_finite() || !pivot[1].is_finite() {
            return self.clone();
        }
        let (sin, cos) = radians.sin_cos();
        let subpaths = self
            .subpaths
            .iter()
            .map(|s| Subpath {
                points: s.points.iter().map(|&p| gradient::rotate_point(p, pivot, sin, cos)).collect(),
                closed: s.closed,
            })
            .collect();
        Path { subpaths }
    }
}

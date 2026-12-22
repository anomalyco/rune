// Copyright 2006 The Android Open Source Project
// Copyright 2008 The Android Open Source Project
// Copyright 2011 Google Inc.
// Copyright 2014 Google Inc.
// Copyright 2020 Yevhenii Reizner
//
// Derived from Skia and `tiny-skia-path` under the BSD-3-Clause license.
// Full license text: `crates/rune-svg/LICENSE-BSD-3-CLAUSE`.

//! Purpose-built Skia-matched Bezier path container, builder, curve math, and stroker operating
//! directly on `crate::geom::{Point, Transform, Cap, Join}` with reusable scratch buffers.

pub mod bezier;
pub mod conic;
pub mod dash;
pub mod geom;
pub mod stroker;
#[cfg(test)]
mod tests;

use crate::geom::{Point, Transform};

pub use geom::compute_resolution_scale;
pub use stroker::{PathStroker, Stroke};

use geom::{
    AutoConicToQuads, SCALAR_ROOT_2_OVER_2, pt_is_finite, transform_is_identity,
    transform_map_points,
};

/// Lower clamp on finite positive resolution scales to avoid extreme stroke/dash tolerances.
pub(super) const MIN_RES_SCALE: f32 = 1e-4;
/// Upper clamp on finite positive resolution scales to prevent flatness subdivision explosion.
pub(super) const MAX_RES_SCALE: f32 = 1e4;

/// Finite axis-aligned bounding box (`left <= right`, `top <= bottom`, finite spans).
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct Rect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Rect {
    pub fn from_ltrb(left: f32, top: f32, right: f32, bottom: f32) -> Option<Self> {
        if !(left.is_finite() && top.is_finite() && right.is_finite() && bottom.is_finite()) {
            return None;
        }
        if left > right || top > bottom {
            return None;
        }
        if !(right - left).is_finite() || !(bottom - top).is_finite() {
            return None;
        }
        Some(Self {
            left,
            top,
            right,
            bottom,
        })
    }

    pub fn from_xywh(x: f32, y: f32, w: f32, h: f32) -> Option<Self> {
        Self::from_ltrb(x, y, w + x, h + y)
    }

    pub fn from_points(points: &[Point]) -> Option<Self> {
        if points.is_empty() {
            return None;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &p in points {
            if !p.x.is_finite() || !p.y.is_finite() {
                return None;
            }
            if p.x < min_x {
                min_x = p.x;
            }
            if p.x > max_x {
                max_x = p.x;
            }
            if p.y < min_y {
                min_y = p.y;
            }
            if p.y > max_y {
                max_y = p.y;
            }
        }
        Self::from_ltrb(min_x, min_y, max_x, max_y)
    }

    #[inline]
    pub fn left(&self) -> f32 {
        self.left
    }

    #[inline]
    pub fn top(&self) -> f32 {
        self.top
    }

    #[inline]
    pub fn right(&self) -> f32 {
        self.right
    }

    #[inline]
    pub fn bottom(&self) -> f32 {
        self.bottom
    }
}

/// A path verb in compact parallel storage.
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Debug)]
pub enum Verb {
    Move,
    Line,
    Quad,
    Cubic,
    /// Present only in paths built with `PathBuilder::set_keep_conics(true)`.
    Conic,
    Close,
}

/// A decoded path segment yielded by [`PathBuf::segments`].
#[derive(Copy, Clone, PartialEq, Debug)]
pub enum Segment {
    MoveTo(Point),
    LineTo(Point),
    QuadTo(Point, Point),
    CubicTo(Point, Point, Point),
    ConicTo(Point, Point, f32),
    Close,
}

/// Reusable Bezier path container storing parallel `verbs`, `points`, and conic `weights`.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct PathBuf {
    pub verbs: Vec<Verb>,
    pub points: Vec<Point>,
    pub weights: Vec<f32>,
    bounds: Rect,
}

impl PathBuf {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears stored geometry while retaining backing capacities for scratch reuse.
    pub fn clear(&mut self) {
        self.verbs.clear();
        self.points.clear();
        self.weights.clear();
        self.bounds = Rect::default();
    }

    /// Copies geometry and bounds from `src` while reusing this buffer's backing capacities.
    #[cfg(any(feature = "svg", test))]
    pub(crate) fn copy_from(&mut self, src: &Self) {
        self.verbs.clear();
        self.verbs.extend_from_slice(&src.verbs);
        self.points.clear();
        self.points.extend_from_slice(&src.points);
        self.weights.clear();
        self.weights.extend_from_slice(&src.weights);
        self.bounds = src.bounds;
    }

    /// Total heap bytes currently retained by this path buffer.
    pub fn heap_bytes(&self) -> usize {
        self.verbs
            .capacity()
            .saturating_mul(std::mem::size_of::<Verb>())
            .saturating_add(self.points.capacity().saturating_mul(std::mem::size_of::<Point>()))
            .saturating_add(self.weights.capacity().saturating_mul(std::mem::size_of::<f32>()))
    }

    /// Shrinks oversized scratch allocations back to a steady-state cap.
    pub fn shrink_scratch(&mut self, max_cap: usize) {
        if self.verbs.capacity() > max_cap {
            self.verbs.clear();
            self.verbs.shrink_to(max_cap / 4);
        }
        if self.points.capacity() > max_cap {
            self.points.clear();
            self.points.shrink_to(max_cap / 4);
        }
        if self.weights.capacity() > max_cap {
            self.weights.clear();
            self.weights.shrink_to(max_cap / 8);
        }
    }

    #[inline]
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    #[inline]
    pub fn verbs(&self) -> &[Verb] {
        &self.verbs
    }

    #[inline]
    pub fn points(&self) -> &[Point] {
        &self.points
    }

    #[inline]
    pub fn weights(&self) -> &[f32] {
        &self.weights
    }

    /// Transforms all points in place and recomputes finite bounds. Returns `false` if any
    /// transformed point becomes non-finite or bounds overflow.
    pub fn transform_in_place(&mut self, ts: Transform) -> bool {
        if transform_is_identity(&ts) {
            return true;
        }
        transform_map_points(ts, &mut self.points);
        match Rect::from_points(&self.points) {
            Some(b) => {
                self.bounds = b;
                true
            }
            None => false,
        }
    }

    /// Returns an iterator over this path's decoded segments.
    pub fn segments(&self) -> SegmentsIter<'_> {
        SegmentsIter {
            path: self,
            verb_index: 0,
            points_index: 0,
            weight_index: 0,
            is_auto_close: false,
            auto_closed: false,
            last_move_to: Point::ZERO,
            last_point: Point::ZERO,
        }
    }

    /// Test-only helper to construct a `PathBuf` with arbitrary raw points (including `NaN`)
    /// so downstream defense-in-depth checks can be exercised directly.
    #[doc(hidden)]
    pub fn from_raw_for_test(verbs: Vec<Verb>, points: Vec<Point>) -> Self {
        Self {
            verbs,
            points,
            weights: Vec::new(),
            bounds: Rect::default(),
        }
    }
}

/// Iterator over [`Segment`]s of a [`PathBuf`].
#[derive(Clone)]
pub struct SegmentsIter<'a> {
    path: &'a PathBuf,
    verb_index: usize,
    points_index: usize,
    weight_index: usize,
    is_auto_close: bool,
    auto_closed: bool,
    last_move_to: Point,
    last_point: Point,
}

impl<'a> SegmentsIter<'a> {
    pub fn set_auto_close(&mut self, flag: bool) {
        self.is_auto_close = flag;
    }

    fn auto_close(&mut self) -> Segment {
        if self.is_auto_close
            && !self.auto_closed
            && pt_is_finite(self.last_point)
            && pt_is_finite(self.last_move_to)
            && self.last_point != self.last_move_to
        {
            self.auto_closed = true;
            self.verb_index -= 1;
            Segment::LineTo(self.last_move_to)
        } else {
            self.auto_closed = false;
            Segment::Close
        }
    }

    pub fn has_valid_tangent(&self) -> bool {
        let mut iter = self.clone();
        loop {
            let prev = iter.last_point;
            let Some(seg) = iter.next() else {
                return false;
            };
            match seg {
                Segment::MoveTo(_) | Segment::Close => return false,
                Segment::LineTo(p) => {
                    if prev != p {
                        return true;
                    }
                }
                Segment::QuadTo(p1, p2) | Segment::ConicTo(p1, p2, _) => {
                    if prev != p1 || prev != p2 {
                        return true;
                    }
                }
                Segment::CubicTo(p1, p2, p3) => {
                    if prev != p1 || prev != p2 || prev != p3 {
                        return true;
                    }
                }
            }
        }
    }

    #[inline]
    pub fn next_verb(&self) -> Option<Verb> {
        self.path.verbs.get(self.verb_index).copied()
    }
}

impl Iterator for SegmentsIter<'_> {
    type Item = Segment;

    fn next(&mut self) -> Option<Self::Item> {
        let &verb = self.path.verbs.get(self.verb_index)?;
        self.verb_index += 1;
        if verb != Verb::Close {
            self.auto_closed = false;
        }
        match verb {
            Verb::Move => {
                self.points_index += 1;
                self.last_move_to = self.path.points[self.points_index - 1];
                self.last_point = self.last_move_to;
                Some(Segment::MoveTo(self.last_move_to))
            }
            Verb::Line => {
                self.points_index += 1;
                self.last_point = self.path.points[self.points_index - 1];
                Some(Segment::LineTo(self.last_point))
            }
            Verb::Quad => {
                self.points_index += 2;
                self.last_point = self.path.points[self.points_index - 1];
                Some(Segment::QuadTo(
                    self.path.points[self.points_index - 2],
                    self.last_point,
                ))
            }
            Verb::Cubic => {
                self.points_index += 3;
                self.last_point = self.path.points[self.points_index - 1];
                Some(Segment::CubicTo(
                    self.path.points[self.points_index - 3],
                    self.path.points[self.points_index - 2],
                    self.last_point,
                ))
            }
            Verb::Conic => {
                self.points_index += 2;
                self.weight_index += 1;
                self.last_point = self.path.points[self.points_index - 1];
                Some(Segment::ConicTo(
                    self.path.points[self.points_index - 2],
                    self.last_point,
                    self.path.weights[self.weight_index - 1],
                ))
            }
            Verb::Close => {
                let seg = self.auto_close();
                self.last_point = self.last_move_to;
                Some(seg)
            }
        }
    }
}

/// Snapshot of [`PathBuilder`] length and contour state used to roll back a partially outlined
/// glyph without allocating a temporary builder.
#[cfg(feature = "text")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct PathBuilderCheckpoint {
    verbs_len: usize,
    points_len: usize,
    weights_len: usize,
    last_move_to_index: usize,
    move_to_required: bool,
    trailing_move: Option<Point>,
}

/// Reusable builder for [`PathBuf`].
#[derive(Clone, Debug)]
pub struct PathBuilder {
    pub verbs: Vec<Verb>,
    pub points: Vec<Point>,
    pub weights: Vec<f32>,
    last_move_to_index: usize,
    move_to_required: bool,
    pub conic_tolerance: f32,
    keep_conics: bool,
}

impl Default for PathBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl PathBuilder {
    pub fn new() -> Self {
        Self {
            verbs: Vec::new(),
            points: Vec::new(),
            weights: Vec::new(),
            last_move_to_index: 0,
            move_to_required: true,
            conic_tolerance: 0.0,
            keep_conics: false,
        }
    }

    pub fn reserve(&mut self, additional_verbs: usize, additional_points: usize) {
        self.verbs.reserve(additional_verbs);
        self.points.reserve(additional_points);
    }

    pub fn set_keep_conics(&mut self, keep: bool) {
        self.keep_conics = keep;
    }

    pub fn set_conic_tolerance(&mut self, tolerance: f32) {
        self.conic_tolerance = tolerance;
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    pub fn clear(&mut self) {
        self.verbs.clear();
        self.points.clear();
        self.weights.clear();
        self.last_move_to_index = 0;
        self.move_to_required = true;
    }

    /// Records the current [`PathBuilder`] lengths and contour state so [`Self::restore`] can undo
    /// subsequent appends, including an in-place overwrite of a trailing orphan [`Verb::Move`].
    #[cfg(feature = "text")]
    #[inline]
    pub(crate) fn checkpoint(&self) -> PathBuilderCheckpoint {
        let trailing_move = if matches!(self.verbs.last(), Some(Verb::Move)) {
            self.points.last().copied()
        } else {
            None
        };
        PathBuilderCheckpoint {
            verbs_len: self.verbs.len(),
            points_len: self.points.len(),
            weights_len: self.weights.len(),
            last_move_to_index: self.last_move_to_index,
            move_to_required: self.move_to_required,
            trailing_move,
        }
    }

    /// Rewinds this builder back to `cp`, preserving allocated vector capacities.
    #[cfg(feature = "text")]
    #[inline]
    pub(crate) fn restore(&mut self, cp: PathBuilderCheckpoint) {
        self.verbs.truncate(cp.verbs_len);
        self.points.truncate(cp.points_len);
        self.weights.truncate(cp.weights_len);
        self.last_move_to_index = cp.last_move_to_index;
        self.move_to_required = cp.move_to_required;
        if let Some(pt) = cp.trailing_move
            && let Some(last) = self.points.last_mut()
        {
            *last = pt;
        }
    }

    /// Total heap bytes currently retained by this path builder.
    pub fn heap_bytes(&self) -> usize {
        self.verbs
            .capacity()
            .saturating_mul(std::mem::size_of::<Verb>())
            .saturating_add(self.points.capacity().saturating_mul(std::mem::size_of::<Point>()))
            .saturating_add(self.weights.capacity().saturating_mul(std::mem::size_of::<f32>()))
    }

    pub fn shrink_scratch(&mut self, max_cap: usize) {
        if self.verbs.capacity() > max_cap {
            self.verbs.clear();
            self.verbs.shrink_to(max_cap / 4);
        }
        if self.points.capacity() > max_cap {
            self.points.clear();
            self.points.shrink_to(max_cap / 4);
        }
        if self.weights.capacity() > max_cap {
            self.weights.clear();
            self.weights.shrink_to(max_cap / 8);
        }
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        if matches!(self.verbs.last(), Some(Verb::Move)) {
            let last_idx = self.points.len() - 1;
            self.points[last_idx] = Point::new(x, y);
        } else {
            self.last_move_to_index = self.points.len();
            self.move_to_required = false;
            self.verbs.push(Verb::Move);
            self.points.push(Point::new(x, y));
        }
    }

    fn inject_move_to_if_needed(&mut self) {
        if self.move_to_required {
            match self.points.get(self.last_move_to_index).copied() {
                Some(p) => self.move_to(p.x, p.y),
                None => self.move_to(0.0, 0.0),
            }
        }
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        self.inject_move_to_if_needed();
        self.verbs.push(Verb::Line);
        self.points.push(Point::new(x, y));
    }

    pub fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.inject_move_to_if_needed();
        self.verbs.push(Verb::Quad);
        self.points.push(Point::new(x1, y1));
        self.points.push(Point::new(x, y));
    }

    #[inline]
    pub fn quad_to_pt(&mut self, p1: Point, p: Point) {
        self.quad_to(p1.x, p1.y, p.x, p.y);
    }

    pub fn conic_to(&mut self, x1: f32, y1: f32, x: f32, y: f32, weight: f32) {
        if weight <= 0.0 || weight.is_nan() {
            self.line_to(x, y);
        } else if !weight.is_finite() {
            self.line_to(x1, y1);
            self.line_to(x, y);
        } else if weight == 1.0 {
            self.quad_to(x1, y1, x, y);
        } else if self.keep_conics {
            self.inject_move_to_if_needed();
            self.verbs.push(Verb::Conic);
            self.points.push(Point::new(x1, y1));
            self.points.push(Point::new(x, y));
            self.weights.push(weight);
        } else {
            self.inject_move_to_if_needed();
            let Some(last) = self.last_point() else {
                return;
            };
            let tol = if self.conic_tolerance > 0.0 {
                self.conic_tolerance
            } else {
                0.25
            };
            if let Some(quadder) =
                AutoConicToQuads::compute(last, Point::new(x1, y1), Point::new(x, y), weight, tol)
            {
                let mut offset = 1;
                for _ in 0..quadder.len {
                    let pt1 = quadder.points[offset];
                    let pt2 = quadder.points[offset + 1];
                    self.quad_to(pt1.x, pt1.y, pt2.x, pt2.y);
                    offset += 2;
                }
            }
        }
    }

    #[inline]
    pub fn conic_points_to(&mut self, pt1: Point, pt2: Point, weight: f32) {
        self.conic_to(pt1.x, pt1.y, pt2.x, pt2.y, weight);
    }

    pub fn cubic_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.inject_move_to_if_needed();
        self.verbs.push(Verb::Cubic);
        self.points.push(Point::new(x1, y1));
        self.points.push(Point::new(x2, y2));
        self.points.push(Point::new(x, y));
    }

    #[inline]
    pub fn cubic_to_pt(&mut self, p1: Point, p2: Point, p: Point) {
        self.cubic_to(p1.x, p1.y, p2.x, p2.y, p.x, p.y);
    }

    pub fn close(&mut self) {
        if !self.verbs.is_empty() && self.verbs.last() != Some(&Verb::Close) {
            self.verbs.push(Verb::Close);
        }
        self.move_to_required = true;
    }

    #[inline]
    pub fn last_point(&self) -> Option<Point> {
        self.points.last().copied()
    }

    pub fn set_last_point(&mut self, pt: Point) {
        match self.points.last_mut() {
            Some(last) => *last = pt,
            None => self.move_to(pt.x, pt.y),
        }
    }

    pub fn is_zero_length_since_point(&self, start_pt_index: usize) -> bool {
        let count = self.points.len().saturating_sub(start_pt_index);
        if count < 2 {
            return true;
        }
        let first = self.points[start_pt_index];
        self.points[start_pt_index + 1..]
            .iter()
            .all(|&p| p == first)
    }

    /// Adds a clockwise oval contour matching `SkPath::addOval`.
    pub fn push_oval(&mut self, oval: Rect) {
        let cx = oval.left() * 0.5 + oval.right() * 0.5;
        let cy = oval.top() * 0.5 + oval.bottom() * 0.5;

        let oval_points = [
            Point::new(cx, oval.bottom()),
            Point::new(oval.left(), cy),
            Point::new(cx, oval.top()),
            Point::new(oval.right(), cy),
        ];
        let rect_points = [
            Point::new(oval.right(), oval.bottom()),
            Point::new(oval.left(), oval.bottom()),
            Point::new(oval.left(), oval.top()),
            Point::new(oval.right(), oval.top()),
        ];

        self.move_to(oval_points[3].x, oval_points[3].y);
        for (&p1, &p2) in rect_points.iter().zip(oval_points.iter()) {
            self.conic_points_to(p1, p2, SCALAR_ROOT_2_OVER_2);
        }
        self.close();
    }

    pub fn push_circle(&mut self, x: f32, y: f32, r: f32) {
        if let Some(rect) = Rect::from_xywh(x - r, y - r, r + r, r + r) {
            self.push_oval(rect);
        }
    }

    /// Adds a clockwise rounded-rect contour matching `SkPath::addRRect`.
    pub fn push_round_rect(&mut self, lo: Point, hi: Point, r: f32) {
        let r = r.min((hi.x - lo.x) * 0.5).min((hi.y - lo.y) * 0.5);
        if r <= 0.0 {
            self.move_to(lo.x, lo.y);
            self.line_to(hi.x, lo.y);
            self.line_to(hi.x, hi.y);
            self.line_to(lo.x, hi.y);
            self.close();
            return;
        }
        let w = std::f32::consts::FRAC_1_SQRT_2;
        self.move_to(lo.x + r, lo.y);
        self.line_to(hi.x - r, lo.y);
        self.conic_to(hi.x, lo.y, hi.x, lo.y + r, w);
        self.line_to(hi.x, hi.y - r);
        self.conic_to(hi.x, hi.y, hi.x - r, hi.y, w);
        self.line_to(lo.x + r, hi.y);
        self.conic_to(lo.x, hi.y, lo.x, hi.y - r, w);
        self.line_to(lo.x, lo.y + r);
        self.conic_to(lo.x, lo.y, lo.x + r, lo.y, w);
        self.close();
    }

    pub fn push_path_builder(&mut self, other: &PathBuilder) {
        if other.is_empty() {
            return;
        }
        self.last_move_to_index = self.points.len() + other.last_move_to_index;
        self.move_to_required = other.move_to_required;
        self.verbs.extend_from_slice(&other.verbs);
        self.points.extend_from_slice(&other.points);
        self.weights.extend_from_slice(&other.weights);
    }

    /// Appends, in reverse order, the first contour of `other` ignoring `other`'s last point.
    pub fn reverse_path_to(&mut self, other: &PathBuilder) {
        if other.is_empty() {
            return;
        }
        debug_assert_eq!(other.verbs[0], Verb::Move);
        let mut points_offset = other.points.len() - 1;
        for &verb in other.verbs.iter().rev() {
            match verb {
                Verb::Move => break,
                Verb::Line => {
                    let pt = other.points[points_offset - 1];
                    points_offset -= 1;
                    self.line_to(pt.x, pt.y);
                }
                Verb::Quad => {
                    let pt1 = other.points[points_offset - 1];
                    let pt2 = other.points[points_offset - 2];
                    points_offset -= 2;
                    self.quad_to(pt1.x, pt1.y, pt2.x, pt2.y);
                }
                Verb::Cubic => {
                    let pt1 = other.points[points_offset - 1];
                    let pt2 = other.points[points_offset - 2];
                    let pt3 = other.points[points_offset - 3];
                    points_offset -= 3;
                    self.cubic_to(pt1.x, pt1.y, pt2.x, pt2.y, pt3.x, pt3.y);
                }
                Verb::Conic => {
                    // Stroker builders never keep conics.
                    let pt1 = other.points[points_offset - 1];
                    let pt2 = other.points[points_offset - 2];
                    points_offset -= 2;
                    self.quad_to(pt1.x, pt1.y, pt2.x, pt2.y);
                }
                Verb::Close => {}
            }
        }
    }

    /// Swaps finished geometry into `out` (reusing both `self` and `out` capacities) and resets
    /// `self`. Returns `false` if empty, single-verb, or non-finite bounds.
    pub fn finish_into(&mut self, out: &mut PathBuf) -> bool {
        if self.verbs.len() <= 1 {
            self.clear();
            out.clear();
            return false;
        }
        let Some(bounds) = Rect::from_points(&self.points) else {
            self.clear();
            out.clear();
            return false;
        };
        std::mem::swap(&mut self.verbs, &mut out.verbs);
        std::mem::swap(&mut self.points, &mut out.points);
        std::mem::swap(&mut self.weights, &mut out.weights);
        out.bounds = bounds;
        self.clear();
        true
    }

    /// Consumes this builder and returns a finished [`PathBuf`].
    pub fn finish(mut self) -> Option<PathBuf> {
        let mut out = PathBuf::new();
        self.finish_into(&mut out).then_some(out)
    }
}

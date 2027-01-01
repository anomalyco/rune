//! Styled vector strokes: [`LineJoin`], [`StrokeStyle`], SVG 2 / Chromium dashing, and CPU
//! expansion to non-overlapping antialiased triangles (`KIND_TRIANGLE`).
//!
//! Each stroke piece expands into positive-winding ribbon contours (outer caps and joins plus
//! safe inner miter short-circuits with positive-winding pivot fallback on acute or thick bends),
//! grouped by overlapping axis-aligned bounds and resolved under [`super::FillRule::NonZero`] via
//! [`super::triangulate_compound`]. Adjacent triangles share hard interior edges and never overlap,
//! so translucent strokes composite without joint alpha double-blending across every backend.

mod contours;
mod dash;
mod expand;
mod hybrid;
mod joins;
mod ribbon;
mod simple;

use contours::expand_piece_contours;
use dash::normalize_dash_array;
#[cfg(test)]
pub(crate) use expand::ExpandMode;
use expand::{expand_opaque_dashed_stroke_into_impl, expand_stroke_contours_impl, expand_stroke_into_impl, try_expand_stroke_no_planar_into_impl};

use rune_core::color::Color;

use super::{LineCap, Op, Path, Shape, StyledStrokeOp};

/// Default SVG 2 / Canvas 2D miter ratio limit (`miter_length / stroke_width`).
pub const DEFAULT_MITER_LIMIT: f32 = 4.0;
/// Maximum allowed miter ratio limit so acute-corner geometry stays finite and bounded.
pub const MAX_MITER_LIMIT: f32 = 1_024.0;
/// Maximum entries in a normalized (even-length) stroke dash array.
pub const MAX_STROKE_DASH_ARRAY: usize = 64;
/// Maximum finite magnitude accepted for dash lengths and offsets.
pub const MAX_STROKE_DASH_VALUE: f32 = 1_048_576.0;
/// Maximum visible dash pieces emitted for a single stroked polyline before falling back to solid.
pub const MAX_STROKE_DASH_SEGMENTS: usize = 8_192;
/// Maximum bounding-box span accepted by CPU stroke expansion to keep triangulation accurate.
pub const MAX_STROKE_SPAN: f32 = 262_144.0;
/// Maximum stroke width accepted by CPU stroke expansion.
pub const MAX_STROKE_WIDTH: f32 = 65_536.0;
/// Maximum absolute coordinate accepted by CPU stroke expansion (exact integer `f32` range).
pub const MAX_STROKE_COORD: f32 = 16_777_216.0;

/// Geometric epsilon for distinguishing non-zero edge lengths and turns in `f64`.
const GEOM_EPS: f64 = 1e-9;
/// Distance epsilon for walking dash intervals along `f64` polyline edges.
const DASH_EPS: f64 = 1e-12;

/// Triangle buffer returned by [`expand_stroke`]: vertices and `(indices, aa_edge_mask)` pairs.
type ExpandedTriangles = (Vec<[f32; 2]>, Vec<([usize; 3], u32)>);

/// How consecutive segments of a stroked polyline meet at a corner, following SVG 2 / Canvas 2D
/// `stroke-linejoin` conventions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineJoin {
    /// Sharp corner extending outer edges to their intersection, falling back to [`Self::Bevel`]
    /// when `miter_length / stroke_width > miter_limit` (`1 / sin(theta / 2) > miter_limit`).
    Miter,
    /// Circular arc of radius `width / 2` connecting the two outer segment edges.
    #[default]
    Round,
    /// Straight chamfer connecting the two outer segment edges directly.
    Bevel,
}

/// Cap, join, miter-limit, and dash parameters for [`Shape::stroke_styled`],
/// [`Shape::stroke_path_styled`], and [`Shape::stroke_svg_styled`].
///
/// Defaults match [`Shape::stroke`]: [`LineCap::Round`], [`LineJoin::Round`], `miter_limit: 4.0`,
/// and a solid (undashed) pattern.
///
/// ```
/// use rune_core::Color;
/// use rune_shape::{LineCap, LineJoin, Shape, StrokeStyle};
///
/// let style = StrokeStyle::new()
///     .with_cap(LineCap::Square)
///     .with_join(LineJoin::Miter)
///     .with_miter_limit(4.0)
///     .with_dash_array([6.0, 3.0])
///     .with_dash_offset(1.5);
/// let shape = Shape::new().stroke_styled(
///     [[0.0, 0.0], [20.0, 0.0], [20.0, 20.0]],
///     false,
///     2.0,
///     style,
///     Color::WHITE,
/// );
/// assert!(!shape.is_empty());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeStyle {
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    dash_array: Vec<f32>,
    dash_offset: f32,
    hairline: bool,
    overlap_free: bool,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            cap: LineCap::Round,
            join: LineJoin::Round,
            miter_limit: DEFAULT_MITER_LIMIT,
            dash_array: Vec::new(),
            dash_offset: 0.0,
            hairline: false,
            overlap_free: false,
        }
    }
}

impl StrokeStyle {
    /// Creates a default [`StrokeStyle`] (round caps, round joins, miter limit `4.0`, solid).
    pub fn new() -> Self { Self::default() }

    /// Creates a Skia-style 1-device-pixel hairline [`StrokeStyle`] (butt caps, miter joins).
    pub fn hairline() -> Self {
        Self { cap: LineCap::Butt, join: LineJoin::Miter, hairline: true, ..Self::default() }
    }

    /// Enables or disables Skia-style hairline stroking (always 1 device pixel wide regardless of
    /// display scale, zoom, or `width == 0.0`).
    pub fn with_hairline(mut self, hairline: bool) -> Self { self.hairline = hairline; self }

    /// Whether this style renders as a 1-device-pixel hairline stroke.
    #[inline]
    pub fn is_hairline(&self) -> bool { self.hairline }

    /// Opts opaque curved round-cap/round-join polylines into overlap-free expansion so adjacent
    /// segment AA fringes do not double-blend at joints (used by Lottie strokes).
    #[doc(hidden)]
    #[inline]
    pub fn with_overlap_free(mut self, overlap_free: bool) -> Self { self.overlap_free = overlap_free; self }

    /// Whether opaque curved round-cap/round-join polylines opt into overlap-free expansion.
    #[doc(hidden)]
    #[inline]
    pub fn is_overlap_free(&self) -> bool { self.overlap_free }

    /// Sets the line cap rendered at open endpoints and dash ends.
    pub fn with_cap(mut self, cap: LineCap) -> Self { self.cap = cap; self }

    /// Sets the line join rendered at interior corners and closed-contour seams.
    pub fn with_join(mut self, join: LineJoin) -> Self { self.join = join; self }

    /// Sets the miter ratio limit (`miter_length / stroke_width`).
    ///
    /// Finite values are clamped to `1.0..=MAX_MITER_LIMIT`; non-finite values (`NaN`, `±inf`)
    /// reset to [`DEFAULT_MITER_LIMIT`] (`4.0`).
    pub fn with_miter_limit(mut self, limit: f32) -> Self {
        self.miter_limit = if limit.is_finite() { limit.clamp(1.0, MAX_MITER_LIMIT) } else { DEFAULT_MITER_LIMIT };
        self
    }

    /// Sets the SVG 2 / Canvas 2D dash pattern (`[on, off, ...]`).
    ///
    /// Odd-length arrays are repeated once to even length. Empty arrays, all-zero arrays,
    /// arrays containing any negative or non-finite entry, arrays with all-zero gap lengths, or
    /// arrays whose normalized length exceeds [`MAX_STROKE_DASH_ARRAY`] reset to a solid stroke.
    pub fn with_dash_array(mut self, dashes: impl AsRef<[f32]>) -> Self {
        self.dash_array = normalize_dash_array(dashes.as_ref());
        self
    }

    /// Sets the starting phase offset into the dash pattern (in stroke units).
    ///
    /// Positive offsets advance into the pattern (shifting dashes backward along the path);
    /// negative offsets shift dashes forward. Non-finite values reset to `0.0`.
    pub fn with_dash_offset(mut self, offset: f32) -> Self {
        self.dash_offset = if offset.is_finite() { offset.clamp(-MAX_STROKE_DASH_VALUE, MAX_STROKE_DASH_VALUE) } else { 0.0 };
        self
    }

    /// The configured end cap style.
    #[inline]
    pub fn cap(&self) -> LineCap { self.cap }

    /// The configured corner join style.
    #[inline]
    pub fn join(&self) -> LineJoin { self.join }

    /// The configured miter ratio limit (`1.0..=MAX_MITER_LIMIT`).
    #[inline]
    pub fn miter_limit(&self) -> f32 { self.miter_limit }

    /// The normalized even-length dash pattern, or an empty slice for a solid stroke.
    #[inline]
    pub fn dash_array(&self) -> &[f32] { &self.dash_array }

    /// The configured dash phase offset.
    #[inline]
    pub fn dash_offset(&self) -> f32 { self.dash_offset }

    /// Whether this style carries an active dash pattern.
    #[inline]
    pub fn is_dashed(&self) -> bool { !self.dash_array.is_empty() }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.dash_array.capacity().saturating_mul(std::mem::size_of::<f32>())
    }

    /// Advances `dash_offset` forward by `delta` wrapped modulo the pattern period so
    /// [`Shape::trimmed`] keeps dashes pinned along the original path.
    pub(super) fn advance_dash_offset(&mut self, delta: f32) {
        if self.dash_array.is_empty() || !delta.is_finite() {
            return;
        }
        let period: f64 = self.dash_array.iter().map(|&v| f64::from(v)).sum();
        if !period.is_finite() || period <= 0.0 {
            return;
        }
        let next = (f64::from(self.dash_offset) + f64::from(delta)).rem_euclid(period);
        self.dash_offset = if next.is_finite() && next < period { next as f32 } else { 0.0 };
    }

    /// Returns a copy with dash lengths and offset scaled by `factor` (e.g. device px per pt).
    /// Falls back to a solid stroke if `factor` is invalid or any scaled entry overflows.
    #[doc(hidden)]
    pub fn scaled(&self, factor: f32) -> StrokeStyle {
        if self.dash_array.is_empty() || (factor - 1.0).abs() <= f32::EPSILON {
            return self.clone();
        }
        let mut out = StrokeStyle { cap: self.cap, join: self.join, miter_limit: self.miter_limit, dash_array: Vec::new(), dash_offset: 0.0, hairline: self.hairline, overlap_free: self.overlap_free };
        if !factor.is_finite() || factor <= 0.0 {
            return out;
        }
        let f = f64::from(factor);
        let mut scaled = Vec::with_capacity(self.dash_array.len());
        let mut sum = 0.0f64;
        for &v in &self.dash_array {
            let sv = (f64::from(v) * f) as f32;
            if !sv.is_finite() || sv < 0.0 {
                return out;
            }
            scaled.push(sv);
            sum += f64::from(sv);
        }
        let off = (f64::from(self.dash_offset) * f) as f32;
        if sum.is_finite() && sum > 0.0 && off.is_finite() {
            out.dash_array = scaled;
            out.dash_offset = off;
        }
        out
    }
}

impl Shape {
    /// Strokes a polyline through `points` with full [`StrokeStyle`] control (caps including
    /// [`LineCap::Square`], [`LineJoin`], miter limit, and dashes).
    ///
    /// Styled and translucent strokes expand into non-overlapping antialiased triangles so
    /// overlapping corners and crossings composite without alpha double-blending.
    pub fn stroke_styled(
        mut self,
        points: impl Into<Vec<[f32; 2]>>,
        closed: bool,
        width: f32,
        style: StrokeStyle,
        color: Color,
    ) -> Shape {
        let points = points.into();
        if points.len() >= 2 && width.is_finite() && (width > 0.0 || (style.hairline && width >= 0.0)) {
            self.ops.push(Op::StrokeStyled(Box::new(StyledStrokeOp { points, closed, width, style, color })));
        }
        self
    }

    /// Strokes a polyline as a Skia-style 1-device-pixel hairline regardless of scale or zoom.
    pub fn hairline(self, points: impl Into<Vec<[f32; 2]>>, closed: bool, color: Color) -> Shape {
        self.stroke_styled(points, closed, 0.0, StrokeStyle::hairline(), color)
    }

    /// Strokes every subpath of `path` as a Skia-style 1-device-pixel hairline.
    pub fn hairline_path(self, path: &Path, color: Color) -> Shape {
        self.stroke_path_styled(path, 0.0, &StrokeStyle::hairline(), color)
    }

    /// Strokes every subpath of `path` as a 1-device-pixel hairline using `style`'s cap, join,
    /// miter limit, and dash pattern.
    pub fn hairline_path_styled(self, path: &Path, style: &StrokeStyle, color: Color) -> Shape {
        let style = style.clone().with_hairline(true);
        self.stroke_path_styled(path, 0.0, &style, color)
    }

    /// Strokes every subpath of `path` using `style`, closing subpaths marked closed.
    pub fn stroke_path_styled(mut self, path: &Path, width: f32, style: &StrokeStyle, color: Color) -> Shape {
        for sub in &path.subpaths {
            self = self.stroke_styled(sub.points.clone(), sub.closed, width, style.clone(), color);
        }
        self
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`] and strokes every subpath using `style`.
    pub fn stroke_svg_styled(self, d: &str, width: f32, style: &StrokeStyle, color: Color) -> Shape {
        self.stroke_path_styled(&Path::from_svg(d), width, style, color)
    }
}

/// Expands a polyline stroke into non-overlapping antialiased triangles (`(vertices, tris)`),
/// where each triangle's 3-bit mask flags only true outer/hole contour edges.
///
/// Returns an empty mesh when `points` has fewer than 2 entries, `width` is non-positive or
/// exceeds [`MAX_STROKE_WIDTH`], any coordinate is non-finite or exceeds [`MAX_STROKE_COORD`],
/// the polyline bounding span exceeds [`MAX_STROKE_SPAN`], or the dash pattern leaves zero ink.
#[doc(hidden)]
pub fn expand_stroke(points: &[[f32; 2]], closed: bool, width: f32, style: &StrokeStyle) -> ExpandedTriangles {
    let mut verts = Vec::new();
    let mut tris = Vec::new();
    expand_stroke_into(points, closed, width, style, &mut verts, &mut tris);
    (verts, tris)
}

/// Expands a polyline stroke into positive-winding `NonZero` outline contours without
/// triangulating, in the caller's coordinate space.
#[doc(hidden)]
pub fn expand_stroke_contours(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
) -> Vec<Vec<[f32; 2]>> {
    expand_stroke_contours_impl(points, closed, width, style, &[])
}

/// Like [`expand_stroke_contours`], using exact analytical `(anchor, in_dir, out_dir)` tangents
/// for miter-limit checks and miter apex placement at sharp curved corners.
#[doc(hidden)]
pub fn expand_stroke_contours_with_tangents(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    corner_tangents: &[([f32; 2], [f32; 2], [f32; 2])],
) -> Vec<Vec<[f32; 2]>> {
    expand_stroke_contours_impl(points, closed, width, style, corner_tangents)
}

/// Expands an undashed stroke via the fast direct/hybrid ribbon paths only, returning `false`
/// instead of running full-polyline planar triangulation.
#[doc(hidden)]
pub fn try_expand_stroke_no_planar_into(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) -> bool {
    try_expand_stroke_no_planar_into_impl(points, closed, width, style, out_verts, out_tris)
}

/// Expands a polyline stroke directly into caller-owned vertex and triangle buffers, reusing
/// bounded thread-local scratch buffers and emitting non-overlapping ribbon triangles in
/// `O(N)`-expected time whenever the stroke is locally clean and non-self-crossing.
#[doc(hidden)]
pub fn expand_stroke_into(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) {
    expand_stroke_clipped_into(points, closed, width, style, out_verts, out_tris, None);
}

/// Like [`expand_stroke_into`], but when `local_clip` is `Some([x0, y0, x1, y1])`, culls dashed
/// pieces outside the padded clip rectangle in `O(1)` per off-screen span while preserving exact
/// unclipped dash phase and endpoints. Returns `true` when any dashed piece was culled.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn expand_stroke_clipped_into(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
    local_clip: Option<[f32; 4]>,
) -> bool {
    expand_stroke_into_impl(points, closed, width, style, out_verts, out_tris, local_clip).1
}

/// Splits an opaque dashed `Butt`/`Round` polyline into straight `KIND_SEGMENT` endpoints and
/// single round dots via `on_segment`, expanding any corner-crossing or closed dash piece via
/// overlap-free CPU expansion into `out_verts` / `out_tris`.
///
/// Returns `false` when an open 2-point segment fell back to solid so the caller can truncate any
/// segments emitted so far and emit the single solid segment instead.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn expand_opaque_dashed_stroke_into(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    dash_array: &[f32],
    dash_offset: f32,
    on_segment: impl FnMut([f32; 2], [f32; 2]),
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) -> bool {
    expand_opaque_dashed_stroke_clipped_into(
        points, closed, width, cap, join, miter_limit, dash_array, dash_offset, on_segment,
        out_verts, out_tris, None,
    )
    .0
}

/// Like [`expand_opaque_dashed_stroke_into`], culling dashes outside padded `local_clip` while
/// preserving exact unclipped phase and endpoints. Returns `(ok, clip_culled)`.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn expand_opaque_dashed_stroke_clipped_into(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    dash_array: &[f32],
    dash_offset: f32,
    on_segment: impl FnMut([f32; 2], [f32; 2]),
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
    local_clip: Option<[f32; 4]>,
) -> (bool, bool) {
    expand_opaque_dashed_stroke_into_impl(
        points, closed, width, cap, join, miter_limit, dash_array, dash_offset, on_segment,
        out_verts, out_tris, local_clip,
    )
}

/// Releases all retained thread-local stroke expansion scratch buffers on idle rest or hidden
/// window release.
#[doc(hidden)]
pub fn clear_stroke_scratch() {
    ribbon::clear_stroke_scratch();
}

/// Shrinks oversized thread-local stroke expansion scratch buffers during active periodic soft
/// trims while keeping moderate warm capacity for steady-state strokes.
#[doc(hidden)]
pub fn trim_stroke_scratch() {
    ribbon::trim_stroke_scratch();
}

#[cfg(test)]
pub(crate) fn expand_stroke_with_mode(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
) -> (Vec<[f32; 2]>, Vec<([usize; 3], u32)>, bool) {
    let (verts, tris, mode) = expand_stroke_with_stats(points, closed, width, style);
    (verts, tris, matches!(mode, ExpandMode::Direct))
}

#[cfg(test)]
pub(crate) fn expand_stroke_with_stats(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
) -> (Vec<[f32; 2]>, Vec<([usize; 3], u32)>, ExpandMode) {
    let mut verts = Vec::new();
    let mut tris = Vec::new();
    let (mode, _) = expand_stroke_into_impl(points, closed, width, style, &mut verts, &mut tris, None);
    (verts, tris, mode)
}

#[inline]
fn tri_area2_f64(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f64 {
    (f64::from(b[0]) - f64::from(a[0])) * (f64::from(c[1]) - f64::from(a[1]))
        - (f64::from(b[1]) - f64::from(a[1])) * (f64::from(c[0]) - f64::from(a[0]))
}

#[inline]
fn lerp2(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    let k = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]
}

#[inline]
fn dist2_sq(a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    dx * dx + dy * dy
}

#[cfg(test)]
#[path = "stroke_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "stroke_fast_tests.rs"]
mod fast_tests;

#[cfg(test)]
#[path = "stroke_perf_tests.rs"]
mod perf_tests;

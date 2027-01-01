//! Vector shapes painted inside an element: strokes (polylines) and fills (simple or compound
//! polygons with holes under a [`FillRule`]), in the element's own points with the origin at its
//! top-left corner. For waveforms, meters, sparklines and other drawing that changes every frame.
//!
//! Shapes render in the uber-quad pass without the glyph atlas: opaque butt/round solid and
//! non-overlapping straight-dash strokes emit one capsule or box per segment (`KIND_SEGMENT`),
//! while square-capped, corner-crossing dashed, or translucent multi-segment strokes and fills
//! triangulate into non-overlapping triangles
//! (`KIND_TRIANGLE`) whose true boundary edges are antialiased and whose interior edges are hard,
//! avoiding seams and joint alpha double-blending. While an element's opacity is between 0 and 1,
//! a multi-piece shape paints through a layer that takes it once.

#![forbid(unsafe_code)]

mod area;
mod diagram;
mod fill_rule;
mod gradient;
mod live;
mod path;
mod planar;
mod stroke;
mod svg_path;
mod triangulate;

pub use area::Area;
pub use diagram::{
    DEFAULT_DIAGRAM_PATH_TOLERANCE, DiagramPaintKind, DiagramPathKey, DiagramPathSpec,
    DiagramPathTransform, MAX_RECORD_OFFSET_TEXELS, PathBackendChoice, PathBudget, PathCommand,
    PathFallbackReason,
};
pub use fill_rule::{ClipOp, FillRule};
pub use gradient::{Gradient, GradientKind, RadialRadius, rounded_rect_points};
pub use live::LiveShape;
pub use path::{Path, PathSample};
#[doc(hidden)]
pub use path::{PathSampler, Subpath};
pub use stroke::{
    DEFAULT_MITER_LIMIT, LineJoin, MAX_MITER_LIMIT, MAX_STROKE_COORD, MAX_STROKE_DASH_ARRAY,
    MAX_STROKE_DASH_SEGMENTS, MAX_STROKE_DASH_VALUE, MAX_STROKE_SPAN, MAX_STROKE_WIDTH,
    StrokeStyle,
};
#[doc(hidden)]
pub use stroke::{
    clear_stroke_scratch, expand_opaque_dashed_stroke_clipped_into,
    expand_opaque_dashed_stroke_into, expand_stroke, expand_stroke_clipped_into,
    expand_stroke_contours, expand_stroke_contours_with_tangents, expand_stroke_into, trim_stroke_scratch, try_expand_stroke_no_planar_into,
};
#[doc(hidden)]
pub use svg_path::{SvgPathSink, parse_svg_path};
#[doc(hidden)]
pub use triangulate::{triangulate, triangulate_compound, triangulate_compound_in_bounds};

use std::sync::Arc;

use rune_core::BlendMode;
use rune_core::color::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum LineCap {
    /// Segments end flat at their points.
    Butt,
    /// Half-discs past each end; also rounds every joint of a polyline on unstyled strokes.
    #[default]
    Round,
    /// Flat squares extending half the stroke width past each end.
    Square,
}



#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct StyledStrokeOp {
    pub points: Vec<[f32; 2]>,
    pub closed: bool,
    pub width: f32,
    pub style: StrokeStyle,
    pub color: Color,
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct RectCornersOp {
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub color: Color,
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct TrisOp {
    pub points: Vec<[f32; 2]>,
    pub colors: Vec<Color>,
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct ImageOp {
    pub bytes: Arc<[u8]>,
    pub size: [f32; 2],
    pub transform: [f32; 6],
    pub opacity: f32,
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Stroke { points: Vec<[f32; 2]>, closed: bool, width: f32, cap: LineCap, color: Color },
    Segment { a: [f32; 2], b: [f32; 2], width: f32, cap: LineCap, color: Color },
    Hidden,
    StrokeStyled(Box<StyledStrokeOp>),
    Fill { points: Vec<[f32; 2]>, color: Color, anti_alias: bool },
    FillCompound { contours: Vec<Vec<[f32; 2]>>, rule: FillRule, color: Color, anti_alias: bool },
    FillArea { area: Area, color: Color, anti_alias: bool },
    FillDiagram { spec: DiagramPathSpec, offset: [f32; 2], color: Color, budget: Option<Box<PathBudget>> },
    Rect { rect: [f32; 4], radius: f32, color: Color },
    RectCorners(Box<RectCornersOp>),
    Tris(Box<TrisOp>),
    FillGradient { points: Vec<[f32; 2]>, gradient: u32 },
    FillCompoundGradient { contours: Vec<Vec<[f32; 2]>>, rule: FillRule, gradient: u32 },
    FillAreaGradient { area: Area, gradient: u32 },
    RectGradient { rect: [f32; 4], radii: [f32; 4], gradient: u32 },
    /// Opens an isolated opacity group so overlapping child ops blend once at `opacity`.
    BeginGroup { opacity: f32 },
    /// Opens an isolated layer with explicit blend mode and Gaussian blur sigma (shape units).
    BeginLayer { opacity: f32, blend: BlendMode, blur: f32, isolated: bool },
    /// Fills the innermost open layer's destination/scope bounds with `color` under `blend`.
    FillLayer { color: Color, blend: BlendMode },
    /// Closes the innermost [`Self::BeginGroup`] or [`Self::BeginLayer`] scope.
    EndGroup,
    /// Intersects the active scissor clip with axis-aligned `[x0, y0, x1, y1]` (shape coords).
    PushClipRect([f32; 4]),
    /// Restores the clip saved by the most recent [`Self::PushClipRect`].
    PopClipRect,
    /// Draws an embedded encoded raster image transformed by a column-major 2×3 affine.
    Image(Box<ImageOp>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Op>() == 48);

impl Op {
    #[inline]
    #[doc(hidden)]
    pub fn rect_with_radii(rect: [f32; 4], radii: [f32; 4], color: Color) -> Self {
        if radii[0] == radii[1] && radii[0] == radii[2] && radii[0] == radii[3] {
            Self::Rect { rect, radius: radii[0], color }
        } else {
            Self::RectCorners(Box::new(RectCornersOp { rect, radii, color }))
        }
    }
}

/// A list of strokes and fills, painted in order over the element's fill and under its text.
///
/// ```
/// use rune_core::Color;
/// use rune_shape::Shape;
/// # struct El;
/// # impl El { fn size(self, _: f32, _: f32) -> Self { self } }
/// # fn canvas(_: Shape) -> El { El }
/// let wave: Vec<[f32; 2]> = (0..64).map(|i| [i as f32 * 4.0, 20.0 + (i as f32 * 0.3).sin() * 16.0]).collect();
/// let meter = Shape::new()
///     .fill(vec![[0.0, 40.0], [120.0, 40.0], [120.0, 36.0], [0.0, 36.0]], Color::WHITE)
///     .stroke(wave, 1.5, Color::WHITE);
/// let _el = canvas(meter).size(256.0, 40.0);
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shape {
    #[doc(hidden)]
    pub ops: Vec<Op>,
    /// Contiguous side arena storing [`Gradient`] payloads indexed by `u32` from gradient [`Op`]
    /// variants (empty until a gradient is pushed; cleared without releasing capacity).
    gradients: Vec<Gradient>,
    /// Coordinates span this box and stretch to the element's size (SVG `viewBox` with
    /// `preserveAspectRatio="none"`); stroke widths stay in points.
    #[doc(hidden)]
    pub view_box: Option<[f32; 2]>,
    /// When `true`, `push_shape` emits a zero-extent hidden placeholder instead of dropping
    /// alpha- or geometry-culled `Op::Rect` / `Op::RectGradient` / `Op::Segment` primitives so
    /// GPU instance arity stays constant under any ancestor opacity or snapping.
    #[doc(hidden)]
    pub fixed_arity: bool,
}

impl Shape {
    pub fn new() -> Shape { Shape::default() }

    /// Creates an empty [`Shape`] with room for at least `cap` operations pre-allocated.
    pub fn with_capacity(cap: usize) -> Shape {
        Shape { ops: Vec::with_capacity(cap), gradients: Vec::new(), view_box: None, fixed_arity: false }
    }

    /// Marks this shape for fixed GPU instance arity so alpha- or edge-culled primitives emit
    /// zero-extent hidden placeholders instead of shrinking the instance count.
    pub fn with_fixed_arity(mut self) -> Shape {
        self.fixed_arity = true;
        self
    }

    /// Removes all operations and gradients and resets `view_box` and `fixed_arity` while
    /// retaining backing capacity.
    pub fn clear(&mut self) {
        self.ops.clear();
        self.gradients.clear();
        self.view_box = None;
        self.fixed_arity = false;
    }

    /// Appends `gradient` to the side arena and returns its index for gradient [`Op`] variants.
    #[doc(hidden)]
    #[inline]
    pub fn push_gradient(&mut self, gradient: Gradient) -> u32 {
        push_gradient_into(&mut self.gradients, gradient)
    }

    /// Returns the [`Gradient`] stored at `idx` in this shape's side arena.
    #[doc(hidden)]
    #[inline]
    pub fn gradient(&self, idx: u32) -> &Gradient {
        &self.gradients[idx as usize]
    }

    /// Returns all [`Gradient`] payloads stored in this shape's side arena.
    #[doc(hidden)]
    #[inline]
    pub fn gradients(&self) -> &[Gradient] {
        &self.gradients
    }

    /// An open polyline through `points`, `width` points wide, with round caps and joints.
    pub fn stroke(self, points: impl Into<Vec<[f32; 2]>>, width: f32, color: Color) -> Shape {
        self.stroke_with(points, false, width, LineCap::Round, color)
    }

    /// A polyline; `closed` joins the last point back to the first.
    pub fn stroke_with(
        self,
        points: impl Into<Vec<[f32; 2]>>,
        closed: bool,
        width: f32,
        cap: LineCap,
        color: Color,
    ) -> Shape {
        self.push_stroke(points.into(), closed, width, cap, color)
    }

    /// Non-generic body of [`Self::stroke_with`], so each `points` container type only
    /// instantiates the thin shell above.
    fn push_stroke(mut self, points: Vec<[f32; 2]>, closed: bool, width: f32, cap: LineCap, color: Color) -> Shape {
        if points.len() >= 2 && width > 0.0 {
            self.ops.push(Op::Stroke { points, closed, width, cap, color });
        }
        self
    }

    /// A straight line from `a` to `b`.
    pub fn line(self, a: [f32; 2], b: [f32; 2], width: f32, cap: LineCap, color: Color) -> Shape {
        self.stroke_with(vec![a, b], false, width, cap, color)
    }

    /// A single straight line segment from `a` to `b` stored inline with zero heap allocation.
    pub fn segment(
        mut self,
        a: [f32; 2],
        b: [f32; 2],
        width: f32,
        cap: LineCap,
        color: Color,
    ) -> Shape {
        if width > 0.0 {
            self.ops.push(Op::Segment { a, b, width, cap, color });
        }
        self
    }

    /// Appends an invisible zero-size placeholder slot that emits one zero-alpha, zero-extent
    /// instance (`pixel_bounds == [0; 4]`) to preserve fixed instance arity across frames.
    pub fn hidden(mut self) -> Shape {
        self.ops.push(Op::Hidden);
        self
    }

    fn push_fill(mut self, points: Vec<[f32; 2]>, color: Color, anti_alias: bool) -> Shape {
        if points.len() >= 3 {
            self.ops.push(Op::Fill { points, color, anti_alias });
        }
        self
    }

    fn push_fill_path(mut self, path: &Path, rule: FillRule, color: Color, anti_alias: bool) -> Shape {
        let contours: Vec<Vec<[f32; 2]>> = path
            .subpaths
            .iter()
            .filter(|sub| sub.points.len() >= 3)
            .map(|sub| sub.points.clone())
            .collect();
        if !contours.is_empty() || rule.is_inverse() {
            self.ops.push(Op::FillCompound { contours, rule, color, anti_alias });
        }
        self
    }

    fn push_fill_area(mut self, area: &Area, color: Color, anti_alias: bool) -> Shape {
        if !area.is_empty() || area.rule().is_inverse() {
            self.ops.push(Op::FillArea { area: area.clone(), color, anti_alias });
        }
        self
    }

    /// The inside of the simple polygon through `points` (either winding; not self-intersecting).
    pub fn fill(self, points: impl Into<Vec<[f32; 2]>>, color: Color) -> Shape {
        self.push_fill(points.into(), color, true)
    }

    /// Like [`Self::fill`], with hard pixel-center edge coverage (no antialiasing, like SVG
    /// `shape-rendering="crispEdges"`).
    pub fn fill_crisp(self, points: impl Into<Vec<[f32; 2]>>, color: Color) -> Shape {
        self.push_fill(points.into(), color, false)
    }

    /// Paints ready-made triangles: every three points in `points` form one triangle, painted with
    /// the matching colour in `colors` (the last colour repeats when `colors` is shorter than the
    /// triangle count). Edges shared by two or more triangles in the list are cut hard so adjacent
    /// triangles meet without hairline seams; only unshared outer edges are antialiased.
    ///
    /// Fewer than three points or an empty `colors` list adds nothing; trailing points past a
    /// multiple of three are ignored.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_shape::Shape;
    ///
    /// let square = Shape::new().triangles(
    ///     [[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 0.0], [20.0, 20.0], [0.0, 20.0]],
    ///     [Color::WHITE],
    /// );
    /// assert!(!square.is_empty());
    /// ```
    pub fn triangles(self, points: impl Into<Vec<[f32; 2]>>, colors: impl Into<Vec<Color>>) -> Shape {
        self.push_triangles(points.into(), colors.into())
    }

    /// Non-generic body of [`Self::triangles`], so each pair of container types only instantiates
    /// the thin shell above.
    fn push_triangles(mut self, mut points: Vec<[f32; 2]>, mut colors: Vec<Color>) -> Shape {
        let count = points.len() / 3;
        if count > 0 && !colors.is_empty() {
            points.truncate(count * 3);
            colors.truncate(count);
            self.ops.push(Op::Tris(Box::new(TrisOp { points, colors })));
        }
        self
    }

    /// Fills the axis-aligned rectangle `[x, y, width, height]` (in the shape's points) as a
    /// single box primitive with no triangulation. When painted at rest and unscaled with pixel
    /// snapping enabled, all four edges snap to device pixels in window space the same way a box
    /// element's fill does, so thin bars and gaps match box fills pixel-for-pixel at any origin
    /// and scale.
    pub fn rect(self, rect: [f32; 4], color: Color) -> Shape { self.rounded_rect_corners(rect, [0.0; 4], color) }

    /// Like [`Self::rect`], with a uniform corner radius `radius` in points.
    pub fn rounded_rect(self, rect: [f32; 4], radius: f32, color: Color) -> Shape {
        self.rounded_rect_corners(rect, [radius; 4], color)
    }

    /// Like [`Self::rect`], with per-corner radii `[top_left, top_right, bottom_right, bottom_left]`
    /// in points.
    pub fn rounded_rect_corners(mut self, rect: [f32; 4], radii: [f32; 4], color: Color) -> Shape {
        if rect.iter().all(|v| v.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0 {
            let radii = radii.map(|r| if r.is_finite() { r.max(0.0) } else { 0.0 });
            self.ops.push(Op::rect_with_radii(rect, radii, color));
        }
        self
    }

    /// Strokes every subpath of `path`, closed ones back to their start.
    pub fn stroke_path(mut self, path: &Path, width: f32, cap: LineCap, color: Color) -> Shape {
        for sub in &path.subpaths {
            self = self.stroke_with(sub.points.clone(), sub.closed, width, cap, color);
        }
        self
    }

    /// Fills `path` under [`FillRule::NonZero`]. Equivalent to
    /// `self.fill_path_with(path, FillRule::NonZero, color)`: single and disjoint subpaths behave
    /// as simple fills, opposite-winding nested subpaths cut transparent holes, and overlapping
    /// subpaths merge without double-blending.
    pub fn fill_path(self, path: &Path, color: Color) -> Shape {
        self.push_fill_path(path, FillRule::NonZero, color, true)
    }

    /// Fills all subpaths of `path` together as one compound region under `rule`
    /// ([`FillRule::NonZero`] or [`FillRule::EvenOdd`]). Nested subpaths leave transparent holes
    /// according to `rule`, and overlapping or self-intersecting contours resolve without
    /// double-blending translucent fills.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_shape::{FillRule, Path, Shape};
    ///
    /// let path = Path::new()
    ///     .move_to([0.0, 0.0]).line_to([100.0, 0.0]).line_to([100.0, 100.0]).line_to([0.0, 100.0]).close()
    ///     .move_to([25.0, 25.0]).line_to([75.0, 25.0]).line_to([75.0, 75.0]).line_to([25.0, 75.0]).close();
    /// let shape = Shape::new().fill_path_with(&path, FillRule::EvenOdd, Color::WHITE);
    /// assert!(!shape.is_empty());
    /// ```
    pub fn fill_path_with(self, path: &Path, rule: FillRule, color: Color) -> Shape {
        self.push_fill_path(path, rule, color, true)
    }

    /// Like [`Self::fill_path`], with hard pixel-center edge coverage (no antialiasing, like SVG
    /// `shape-rendering="crispEdges"`).
    pub fn fill_path_crisp(self, path: &Path, color: Color) -> Shape {
        self.push_fill_path(path, FillRule::NonZero, color, false)
    }

    /// Like [`Self::fill_path_with`], with hard pixel-center edge coverage (no antialiasing, like
    /// SVG `shape-rendering="crispEdges"`).
    pub fn fill_path_crisp_with(self, path: &Path, rule: FillRule, color: Color) -> Shape {
        self.push_fill_path(path, rule, color, false)
    }

    /// Fills `area`, triangulated when it was made, so drawing it again (a map kept in state,
    /// panned and zoomed) costs no triangulation. Clones of one [`Area`] share its triangles.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_shape::{Area, FillRule, Path, Shape};
    ///
    /// let ring = Path::new()
    ///     .polygon([[0.0, 0.0], [40.0, 0.0], [40.0, 40.0], [0.0, 40.0]])
    ///     .polygon([[10.0, 10.0], [30.0, 10.0], [30.0, 30.0], [10.0, 30.0]]);
    /// let area = Area::new(&ring, FillRule::EvenOdd);
    /// let shape = Shape::new().fill_area(&area, Color::WHITE);
    /// assert!(!shape.is_empty());
    /// ```
    pub fn fill_area(self, area: &Area, color: Color) -> Shape { self.push_fill_area(area, color, true) }

    /// Like [`Self::fill_area`], with hard pixel-center edge coverage (no antialiasing, like SVG
    /// `shape-rendering="crispEdges"`).
    pub fn fill_area_crisp(self, area: &Area, color: Color) -> Shape { self.push_fill_area(area, color, false) }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`] and fills it under
    /// [`FillRule::NonZero`]. Equivalent to `self.fill_svg_with(d, FillRule::NonZero, color)`.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_shape::Shape;
    ///
    /// let badge = Shape::new().fill_svg("M0 0 H40 V40 H0 Z", Color::WHITE);
    /// assert!(!badge.is_empty());
    /// ```
    pub fn fill_svg(self, d: &str, color: Color) -> Shape {
        self.push_fill_path(&Path::from_svg(d), FillRule::NonZero, color, true)
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`] and fills all subpaths together under
    /// `rule` ([`FillRule::NonZero`] or [`FillRule::EvenOdd`]).
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_shape::{FillRule, Shape};
    ///
    /// let ring = "M0 0 H40 V40 H0 Z M10 10 H30 V30 H10 Z";
    /// let shape = Shape::new().fill_svg_with(ring, FillRule::EvenOdd, Color::WHITE);
    /// assert!(!shape.is_empty());
    /// ```
    pub fn fill_svg_with(self, d: &str, rule: FillRule, color: Color) -> Shape {
        self.push_fill_path(&Path::from_svg(d), rule, color, true)
    }

    /// Like [`Self::fill_svg`], with hard pixel-center edge coverage (no antialiasing, like SVG
    /// `shape-rendering="crispEdges"`) so binary grid artwork produces no gray fringe pixels at
    /// fractional coordinates or backing scales.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_shape::Shape;
    ///
    /// let grid = Shape::new().view_box(7.0, 7.0).fill_svg_crisp("M1 1H3V5H1Z M4 2H5V4H4Z", Color::BLACK);
    /// assert!(!grid.is_empty());
    /// ```
    pub fn fill_svg_crisp(self, d: &str, color: Color) -> Shape {
        self.push_fill_path(&Path::from_svg(d), FillRule::NonZero, color, false)
    }

    /// Like [`Self::fill_svg_with`], with hard pixel-center edge coverage (no antialiasing, like
    /// SVG `shape-rendering="crispEdges"`).
    pub fn fill_svg_crisp_with(self, d: &str, rule: FillRule, color: Color) -> Shape {
        self.push_fill_path(&Path::from_svg(d), rule, color, false)
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`] and strokes every subpath, closed
    /// ones back to their start.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_shape::{LineCap, Shape};
    ///
    /// let check = Shape::new().stroke_svg("M4 12 L10 18 L20 6", 2.0, LineCap::Round, Color::WHITE);
    /// assert!(!check.is_empty());
    /// ```
    pub fn stroke_svg(self, d: &str, width: f32, cap: LineCap, color: Color) -> Shape {
        self.stroke_path(&Path::from_svg(d), width, cap, color)
    }

    /// Treats coordinates as spanning `width` × `height` and stretches them to whatever size the
    /// element lays out at, so a shape can fill a flexible element (a waveform in a growing row).
    /// Stroke widths stay in points.
    pub fn view_box(mut self, width: f32, height: f32) -> Shape {
        self.view_box = (width > 0.0 && height > 0.0).then_some([width, height]);
        self
    }

    pub fn is_empty(&self) -> bool { self.ops.is_empty() }

    /// Approximate heap bytes owned by this [`Shape`] (`ops` and `gradients` backing storage plus
    /// per-op point, contour, area, diagram, stroke-style, and gradient-stop buffers; excludes
    /// `size_of::<Self>()`).
    #[doc(hidden)]
    pub fn retained_bytes(&self) -> usize {
        let vec_bytes = |cap: usize, elem: usize| cap.saturating_mul(elem);
        let contours_bytes = |contours: &Vec<Vec<[f32; 2]>>| -> usize {
            let inner: usize = contours
                .iter()
                .map(|c| vec_bytes(c.capacity(), std::mem::size_of::<[f32; 2]>()))
                .sum();
            vec_bytes(contours.capacity(), std::mem::size_of::<Vec<[f32; 2]>>()).saturating_add(inner)
        };
        let mut bytes = vec_bytes(self.ops.capacity(), std::mem::size_of::<Op>())
            .saturating_add(vec_bytes(self.gradients.capacity(), std::mem::size_of::<Gradient>()));
        for gradient in &self.gradients {
            bytes = bytes.saturating_add(gradient.heap_bytes());
        }
        for op in &self.ops {
            let op_bytes = match op {
                Op::Stroke { points, .. } | Op::Fill { points, .. } | Op::FillGradient { points, .. } => {
                    vec_bytes(points.capacity(), std::mem::size_of::<[f32; 2]>())
                }
                Op::StrokeStyled(styled) => std::mem::size_of::<StyledStrokeOp>()
                    .saturating_add(vec_bytes(styled.points.capacity(), std::mem::size_of::<[f32; 2]>()))
                    .saturating_add(styled.style.heap_bytes()),
                Op::FillCompound { contours, .. } | Op::FillCompoundGradient { contours, .. } => {
                    contours_bytes(contours)
                }
                Op::FillArea { area, .. } | Op::FillAreaGradient { area, .. } => area.retained_bytes(),
                Op::FillDiagram { spec, budget, .. } => {
                    spec.retained_bytes()
                        .saturating_add(if budget.is_some() { std::mem::size_of::<PathBudget>() } else { 0 })
                }
                Op::RectCorners(_) => std::mem::size_of::<RectCornersOp>(),
                Op::Tris(tris) => std::mem::size_of::<TrisOp>()
                    .saturating_add(vec_bytes(tris.points.capacity(), std::mem::size_of::<[f32; 2]>()))
                    .saturating_add(vec_bytes(tris.colors.capacity(), std::mem::size_of::<Color>())),
                Op::Image(_) => std::mem::size_of::<ImageOp>(),
                Op::Segment { .. } | Op::Hidden | Op::Rect { .. } | Op::RectGradient { .. } | Op::BeginGroup { .. } | Op::BeginLayer { .. } | Op::FillLayer { .. } | Op::EndGroup | Op::PushClipRect(_) | Op::PopClipRect => 0,
            };
            bytes = bytes.saturating_add(op_bytes);
        }
        bytes
    }

    /// Whether it draws more than one piece, so two can overlap: a stroke of two or more
    /// segments (they meet at a joint), or more than one stroke or fill. Faded, overlapping
    /// pieces blend twice where they meet, so a fade paints such a shape through a layer.
    #[doc(hidden)]
    pub fn overlaps(&self) -> bool {
        let pieces = |op: &Op| match op {
            Op::Hidden | Op::BeginGroup { .. } | Op::BeginLayer { .. } | Op::FillLayer { .. } | Op::EndGroup | Op::PushClipRect(_) | Op::PopClipRect => 0,
            Op::Stroke { points, closed, .. } => if *closed { points.len() } else { points.len() - 1 },
            Op::Segment { .. }
            | Op::StrokeStyled(..)
            | Op::Fill { .. }
            | Op::FillCompound { .. }
            | Op::FillArea { .. }
            | Op::FillDiagram { .. }
            | Op::Rect { .. }
            | Op::RectCorners(..)
            | Op::Tris(..)
            | Op::FillGradient { .. }
            | Op::FillCompoundGradient { .. }
            | Op::FillAreaGradient { .. }
            | Op::RectGradient { .. }
            | Op::Image(..) => 1,
        };
        self.ops.iter().map(pieces).sum::<usize>() > 1
    }

    /// This shape drawn on to `t` (0 to 1), as SVG's `pathLength` trim draws a line: its strokes
    /// trace in order along their combined length, the one in progress cut where the drawing has
    /// got to, and each fill fades in over the last [`DRAW_RAMP`] points of line before it (an
    /// arrowhead lands as its line arrives). With no strokes, the fills fade in together.
    /// `Transition::draw` animates it.
    pub fn drawn(&self, t: f32) -> Shape { self.trimmed(0.0, if t.is_nan() { 1.0 } else { t }) }

    /// The part of this shape from `start` to `end` (0 to 1) of its strokes' combined length, as
    /// Core Animation's `strokeStart` and `strokeEnd` trim a path: each stroke keeps the stretch
    /// of it inside that span, with its own caps at both cut ends, and each fill fades in as `end`
    /// reaches it, as under [`Self::drawn`]. Nothing of the strokes draws when `end` is at or
    /// before `start`. `El::live_trim` moves it every frame.
    pub fn trimmed(&self, start: f32, end: f32) -> Shape {
        let unit = |v: f32, nan: f32| if v.is_nan() { nan } else { v.clamp(0.0, 1.0) };
        let (start, t) = (unit(start, 0.0), unit(end, 1.0));
        if start <= 0.0 && t >= 1.0 {
            return self.clone();
        }
        let len = |pts: &[[f32; 2]], closed: bool| -> f32 {
            let open: f32 = pts.windows(2).map(|w| dist(w[0], w[1])).sum();
            open + if closed && pts.len() > 2 { dist(pts[pts.len() - 1], pts[0]) } else { 0.0 }
        };
        let total: f32 = self.ops.iter().map(|op| match op {
            Op::Stroke { points, closed, .. } => len(points, *closed),
            Op::StrokeStyled(styled) => len(&styled.points, styled.closed),
            Op::Segment { a, b, .. } => dist(*a, *b),
            _ => 0.0,
        }).sum();
        let (from, at) = (
            if start <= 0.0 { 0.0 } else { start * total },
            if t <= 0.0 { 0.0 } else { t * total },
        );
        let mut done = 0.0;
        let mut ops = Vec::new();
        let mut gradients = Vec::new();
        for op in &self.ops {
            match op {
                Op::Stroke { .. } | Op::StrokeStyled(..) => {
                    let (points, closed) = match op {
                        Op::Stroke { points, closed, .. } => (points.as_slice(), *closed),
                        Op::StrokeStyled(styled) => (styled.points.as_slice(), styled.closed),
                        _ => unreachable!(),
                    };
                    let l = len(points, closed);
                    let (lo, hi) = (from.max(done), at.min(done + l));
                    if lo <= done && hi >= done + l {
                        ops.push(op.clone());
                    } else if hi > lo && l.is_finite() {
                        // Sized for the closing point up front, so pushing it never reallocates.
                        let mut ring = Vec::with_capacity(points.len() + usize::from(closed));
                        ring.extend_from_slice(points);
                        if closed {
                            ring.push(points[0]);
                        }
                        let cut = slice(&ring, lo - done, hi - done);
                        if cut.len() >= 2 {
                            ops.push(match op {
                                Op::Stroke { width, cap, color, .. } => Op::Stroke {
                                    points: cut,
                                    closed: false,
                                    width: *width,
                                    cap: *cap,
                                    color: *color,
                                },
                                Op::StrokeStyled(styled) => {
                                    let mut next_style = styled.style.clone();
                                    if lo > done {
                                        next_style.advance_dash_offset(lo - done);
                                    }
                                    Op::StrokeStyled(Box::new(StyledStrokeOp {
                                        points: cut,
                                        closed: false,
                                        width: styled.width,
                                        style: next_style,
                                        color: styled.color,
                                    }))
                                }
                                _ => unreachable!(),
                            });
                        }
                    }
                    done += l;
                }
                Op::Segment { a, b, width, cap, color } => {
                    let l = dist(*a, *b);
                    let (lo, hi) = (from.max(done), at.min(done + l));
                    if lo <= done && hi >= done + l {
                        ops.push(op.clone());
                    } else if hi > lo && l > 0.0 && l.is_finite() {
                        let k0 = ((lo - done) / l).clamp(0.0, 1.0);
                        let k1 = ((hi - done) / l).clamp(0.0, 1.0);
                        let lerp = |k: f32| [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k];
                        ops.push(Op::Segment { a: lerp(k0), b: lerp(k1), width: *width, cap: *cap, color: *color });
                    }
                    done += l;
                }
                Op::Hidden => ops.push(Op::Hidden),
                Op::BeginGroup { opacity } => ops.push(Op::BeginGroup { opacity: *opacity }),
                Op::BeginLayer { opacity, blend, blur, isolated } => ops.push(Op::BeginLayer { opacity: *opacity, blend: *blend, blur: *blur, isolated: *isolated }),
                Op::FillLayer { color, blend } => ops.push(Op::FillLayer { color: *color, blend: *blend }),
                Op::EndGroup => ops.push(Op::EndGroup),
                Op::PushClipRect(r) => ops.push(Op::PushClipRect(*r)),
                Op::PopClipRect => ops.push(Op::PopClipRect),
                _ => {
                    let a = fill_fade(total, done, at, t);
                    if !a.is_finite() || a <= 0.0 {
                        continue;
                    }
                    let mut next = op.clone();
                    match &mut next {
                        Op::Fill { color, .. }
                        | Op::FillCompound { color, .. }
                        | Op::FillArea { color, .. }
                        | Op::FillDiagram { color, .. }
                        | Op::Rect { color, .. } => color.a *= a,
                        Op::RectCorners(rc) => rc.color.a *= a,
                        Op::Tris(tris) => tris.colors.iter_mut().for_each(|c| c.a *= a),
                        Op::FillGradient { gradient, .. }
                        | Op::FillCompoundGradient { gradient, .. }
                        | Op::FillAreaGradient { gradient, .. }
                        | Op::RectGradient { gradient, .. } => {
                            *gradient = push_gradient_into(&mut gradients, self.gradient(*gradient).with_alpha(a));
                        }
                        Op::Image(img) => img.opacity *= a,
                        Op::Stroke { .. } | Op::StrokeStyled(..) | Op::Segment { .. } | Op::Hidden | Op::BeginGroup { .. } | Op::BeginLayer { .. } | Op::FillLayer { .. } | Op::EndGroup | Op::PushClipRect(_) | Op::PopClipRect => unreachable!(),
                    }
                    ops.push(next);
                }
            }
        }
        Shape { ops, gradients, view_box: self.view_box, fixed_arity: self.fixed_arity }
    }
}

#[inline]
fn push_gradient_into(gradients: &mut Vec<Gradient>, gradient: Gradient) -> u32 {
    let idx = u32::try_from(gradients.len()).expect("Shape gradient arena exceeds u32::MAX");
    gradients.push(gradient);
    idx
}

/// How many points of line a fill fades in over as [`Shape::drawn`] reaches it.
pub const DRAW_RAMP: f32 = 8.0;

/// Flattening tolerance, in points: curves stay within this of their true position.
const TOLERANCE: f32 = 0.1;

/// The polyline `points` from `from` to `to` along its length (`from` < `to`).
#[doc(hidden)]
pub fn slice(points: &[[f32; 2]], from: f32, to: f32) -> Vec<[f32; 2]> {
    let lerp = |a: [f32; 2], b: [f32; 2], at: f32, d: f32| {
        let k = if d > 0.0 { (at / d).clamp(0.0, 1.0) } else { 0.0 };
        [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]
    };
    let mut out = Vec::new();
    let mut done = 0.0;
    for w in points.windows(2) {
        let d = dist(w[0], w[1]);
        if out.is_empty() && from < done + d {
            out.push(lerp(w[0], w[1], from - done, d));
        }
        if !out.is_empty() {
            if to <= done + d {
                out.push(lerp(w[0], w[1], to - done, d));
                return out;
            }
            out.push(w[1]);
        }
        done += d;
    }
    out
}

#[doc(hidden)]
pub fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

/// Segments for a curve whose control polygon is `length` long.
fn segments(length: f32) -> usize {
    if !length.is_finite() || length <= 0.0 {
        return if length == f32::INFINITY { 256 } else { 1 };
    }
    ((length / TOLERANCE).sqrt() * 0.5).ceil().clamp(1.0, 256.0) as usize
}

fn fill_fade(total: f32, done: f32, at: f32, t: f32) -> f32 {
    if total <= 0.0 {
        t
    } else if done <= 0.0 {
        1.0
    } else {
        let ramp = DRAW_RAMP.min(done);
        let a = ((at - (done - ramp)) / ramp).clamp(0.0, 1.0);
        if a.is_finite() { a } else { 0.0 }
    }
}

#[cfg(test)]
#[path = "shape_tests.rs"]
mod tests;
#[cfg(test)]
mod inverse_hairline_tests;

//! Vector shapes painted inside an element: strokes (polylines) and fills (simple or compound
//! polygons with holes under a [`FillRule`]), in the element's own points with the origin at its
//! top-left corner. For waveforms, meters, sparklines and other drawing that changes every frame.
//!
//! Shapes render in the uber-quad pass without the glyph atlas: opaque solid butt/round strokes
//! emit one capsule or box per segment (`KIND_SEGMENT`), while styled, square-capped, dashed, or
//! translucent multi-segment strokes and fills triangulate into non-overlapping triangles
//! (`KIND_TRIANGLE`) whose true boundary edges are antialiased and whose interior edges are hard,
//! avoiding seams and joint alpha double-blending. While an element's opacity is between 0 and 1,
//! a multi-piece shape paints through a layer that takes it once.

mod area;
mod diagram;
mod gradient;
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
pub use gradient::{Gradient, GradientKind, RadialRadius, rounded_rect_points};
pub use stroke::{
    DEFAULT_MITER_LIMIT, LineJoin, MAX_MITER_LIMIT, MAX_STROKE_COORD, MAX_STROKE_DASH_ARRAY,
    MAX_STROKE_DASH_SEGMENTS, MAX_STROKE_DASH_VALUE, MAX_STROKE_SPAN, MAX_STROKE_WIDTH,
    StrokeStyle,
};
#[doc(hidden)]
pub use stroke::expand_stroke;
#[doc(hidden)]
pub use svg_path::{SvgPathSink, parse_svg_path};
#[doc(hidden)]
pub use triangulate::{triangulate, triangulate_compound};

use crate::color::Color;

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

/// Determines which regions of a compound or self-intersecting [`Path`] are filled, following the
/// SVG 2 / CSS `fill-rule` and HTML Canvas `CanvasFillRule` conventions.
///
/// ```
/// use rune_core::Color;
/// use rune_core::shape::{FillRule, Path, Shape};
///
/// let ring = Path::new()
///     .move_to([0.0, 0.0]).line_to([40.0, 0.0]).line_to([40.0, 40.0]).line_to([0.0, 40.0]).close()
///     .move_to([10.0, 10.0]).line_to([30.0, 10.0]).line_to([30.0, 30.0]).line_to([10.0, 30.0]).close();
/// let shape = Shape::new().fill_path_with(&ring, FillRule::EvenOdd, Color::WHITE);
/// assert!(!shape.is_empty());
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FillRule {
    /// A point is inside when its signed winding number across all contours is non-zero
    /// (CSS/SVG `nonzero`, the default).
    #[default]
    NonZero,
    /// A point is inside when a ray from the point crosses an odd number of contour edges
    /// (CSS/SVG `evenodd`).
    EvenOdd,
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Stroke {
        points: Vec<[f32; 2]>,
        closed: bool,
        width: f32,
        cap: LineCap,
        color: Color,
    },
    StrokeStyled {
        points: Vec<[f32; 2]>,
        closed: bool,
        width: f32,
        style: Box<StrokeStyle>,
        color: Color,
    },
    Fill {
        points: Vec<[f32; 2]>,
        color: Color,
        anti_alias: bool,
    },
    FillCompound {
        contours: Vec<Vec<[f32; 2]>>,
        rule: FillRule,
        color: Color,
        anti_alias: bool,
    },
    FillArea {
        area: Area,
        color: Color,
        anti_alias: bool,
    },
    FillDiagram {
        spec: DiagramPathSpec,
        offset: [f32; 2],
        color: Color,
        budget: Option<Box<PathBudget>>,
    },
    Rect {
        rect: [f32; 4],
        radii: [f32; 4],
        color: Color,
    },
    Tris {
        points: Vec<[f32; 2]>,
        colors: Vec<Color>,
    },
    FillGradient {
        points: Vec<[f32; 2]>,
        gradient: Gradient,
    },
    FillCompoundGradient {
        contours: Vec<Vec<[f32; 2]>>,
        rule: FillRule,
        gradient: Gradient,
    },
    FillAreaGradient {
        area: Area,
        gradient: Gradient,
    },
    RectGradient {
        rect: [f32; 4],
        radii: [f32; 4],
        gradient: Gradient,
    },
}

/// A list of strokes and fills, painted in order over the element's fill and under its text.
///
/// ```
/// use rune_core::{Color, shape::Shape};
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
    /// Coordinates span this box and stretch to the element's size (SVG `viewBox` with
    /// `preserveAspectRatio="none"`); stroke widths stay in points.
    #[doc(hidden)]
    pub view_box: Option<[f32; 2]>,
}

impl Shape {
    pub fn new() -> Shape {
        Shape::default()
    }

    /// Creates an empty [`Shape`] with room for at least `cap` operations pre-allocated.
    pub fn with_capacity(cap: usize) -> Shape {
        Shape { ops: Vec::with_capacity(cap), view_box: None }
    }

    /// Removes all operations and resets `view_box` while retaining the operation buffer's capacity.
    pub fn clear(&mut self) {
        self.ops.clear();
        self.view_box = None;
    }

    /// An open polyline through `points`, `width` points wide, with round caps and joints.
    pub fn stroke(self, points: impl Into<Vec<[f32; 2]>>, width: f32, color: Color) -> Shape {
        self.stroke_with(points, false, width, LineCap::Round, color)
    }

    /// A polyline; `closed` joins the last point back to the first.
    pub fn stroke_with(
        mut self,
        points: impl Into<Vec<[f32; 2]>>,
        closed: bool,
        width: f32,
        cap: LineCap,
        color: Color,
    ) -> Shape {
        let points = points.into();
        if points.len() >= 2 && width > 0.0 {
            self.ops.push(Op::Stroke {
                points,
                closed,
                width,
                cap,
                color,
            });
        }
        self
    }

    /// A straight line from `a` to `b`.
    pub fn line(self, a: [f32; 2], b: [f32; 2], width: f32, cap: LineCap, color: Color) -> Shape {
        self.stroke_with(vec![a, b], false, width, cap, color)
    }

    fn push_fill(mut self, points: impl Into<Vec<[f32; 2]>>, color: Color, anti_alias: bool) -> Shape {
        let points = points.into();
        if points.len() >= 3 {
            self.ops.push(Op::Fill { points, color, anti_alias });
        }
        self
    }

    /// The inside of the simple polygon through `points` (either winding; not self-intersecting).
    pub fn fill(self, points: impl Into<Vec<[f32; 2]>>, color: Color) -> Shape {
        self.push_fill(points, color, true)
    }

    /// Like [`Self::fill`], with hard pixel-center edge coverage (no antialiasing, like SVG
    /// `shape-rendering="crispEdges"`).
    pub fn fill_crisp(self, points: impl Into<Vec<[f32; 2]>>, color: Color) -> Shape {
        self.push_fill(points, color, false)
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
    /// use rune_core::{Color, shape::Shape};
    ///
    /// let square = Shape::new().triangles(
    ///     [[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 0.0], [20.0, 20.0], [0.0, 20.0]],
    ///     [Color::WHITE],
    /// );
    /// assert!(!square.is_empty());
    /// ```
    pub fn triangles(
        mut self,
        points: impl Into<Vec<[f32; 2]>>,
        colors: impl Into<Vec<Color>>,
    ) -> Shape {
        let mut points = points.into();
        let mut colors = colors.into();
        let count = points.len() / 3;
        if count > 0 && !colors.is_empty() {
            points.truncate(count * 3);
            if colors.len() > count {
                colors.truncate(count);
            }
            self.ops.push(Op::Tris { points, colors });
        }
        self
    }

    /// Fills the axis-aligned rectangle `[x, y, width, height]` (in the shape's points) as a
    /// single box primitive with no triangulation. When painted at rest and unscaled with pixel
    /// snapping enabled, all four edges snap to device pixels in window space the same way a box
    /// element's fill does, so thin bars and gaps match box fills pixel-for-pixel at any origin
    /// and scale.
    pub fn rect(self, rect: [f32; 4], color: Color) -> Shape {
        self.rounded_rect_corners(rect, [0.0; 4], color)
    }

    /// Like [`Self::rect`], with a uniform corner radius `radius` in points.
    pub fn rounded_rect(self, rect: [f32; 4], radius: f32, color: Color) -> Shape {
        self.rounded_rect_corners(rect, [radius; 4], color)
    }

    /// Like [`Self::rect`], with per-corner radii `[top_left, top_right, bottom_right, bottom_left]`
    /// in points.
    pub fn rounded_rect_corners(mut self, rect: [f32; 4], radii: [f32; 4], color: Color) -> Shape {
        if rect.iter().all(|v| v.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0 {
            let radii = radii.map(|r| if r.is_finite() { r.max(0.0) } else { 0.0 });
            self.ops.push(Op::Rect { rect, radii, color });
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
        self.fill_path_with(path, FillRule::NonZero, color)
    }

    fn push_fill_path(mut self, path: &Path, rule: FillRule, color: Color, anti_alias: bool) -> Shape {
        let contours: Vec<Vec<[f32; 2]>> = path
            .subpaths
            .iter()
            .filter(|sub| sub.points.len() >= 3)
            .map(|sub| sub.points.clone())
            .collect();
        if !contours.is_empty() {
            self.ops.push(Op::FillCompound { contours, rule, color, anti_alias });
        }
        self
    }

    /// Fills all subpaths of `path` together as one compound region under `rule`
    /// ([`FillRule::NonZero`] or [`FillRule::EvenOdd`]). Nested subpaths leave transparent holes
    /// according to `rule`, and overlapping or self-intersecting contours resolve without
    /// double-blending translucent fills.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_core::shape::{FillRule, Path, Shape};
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
        self.fill_path_crisp_with(path, FillRule::NonZero, color)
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
    /// use rune_core::shape::{Area, FillRule, Path, Shape};
    ///
    /// let ring = Path::new()
    ///     .polygon([[0.0, 0.0], [40.0, 0.0], [40.0, 40.0], [0.0, 40.0]])
    ///     .polygon([[10.0, 10.0], [30.0, 10.0], [30.0, 30.0], [10.0, 30.0]]);
    /// let area = Area::new(&ring, FillRule::EvenOdd);
    /// let shape = Shape::new().fill_area(&area, Color::WHITE);
    /// assert!(!shape.is_empty());
    /// ```
    pub fn fill_area(mut self, area: &Area, color: Color) -> Shape {
        if !area.is_empty() {
            self.ops.push(Op::FillArea { area: area.clone(), color, anti_alias: true });
        }
        self
    }

    /// Like [`Self::fill_area`], with hard pixel-center edge coverage (no antialiasing, like SVG
    /// `shape-rendering="crispEdges"`).
    pub fn fill_area_crisp(mut self, area: &Area, color: Color) -> Shape {
        if !area.is_empty() {
            self.ops.push(Op::FillArea { area: area.clone(), color, anti_alias: false });
        }
        self
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`] and fills it under
    /// [`FillRule::NonZero`]. Equivalent to `self.fill_svg_with(d, FillRule::NonZero, color)`.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_core::shape::Shape;
    ///
    /// let badge = Shape::new().fill_svg("M0 0 H40 V40 H0 Z", Color::WHITE);
    /// assert!(!badge.is_empty());
    /// ```
    pub fn fill_svg(self, d: &str, color: Color) -> Shape {
        self.fill_svg_with(d, FillRule::NonZero, color)
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`] and fills all subpaths together under
    /// `rule` ([`FillRule::NonZero`] or [`FillRule::EvenOdd`]).
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_core::shape::{FillRule, Shape};
    ///
    /// let ring = "M0 0 H40 V40 H0 Z M10 10 H30 V30 H10 Z";
    /// let shape = Shape::new().fill_svg_with(ring, FillRule::EvenOdd, Color::WHITE);
    /// assert!(!shape.is_empty());
    /// ```
    pub fn fill_svg_with(self, d: &str, rule: FillRule, color: Color) -> Shape {
        let path = Path::from_svg(d);
        self.fill_path_with(&path, rule, color)
    }

    /// Like [`Self::fill_svg`], with hard pixel-center edge coverage (no antialiasing, like SVG
    /// `shape-rendering="crispEdges"`) so binary grid artwork produces no gray fringe pixels at
    /// fractional coordinates or backing scales.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_core::shape::Shape;
    ///
    /// let grid = Shape::new().view_box(7.0, 7.0).fill_svg_crisp("M1 1H3V5H1Z M4 2H5V4H4Z", Color::BLACK);
    /// assert!(!grid.is_empty());
    /// ```
    pub fn fill_svg_crisp(self, d: &str, color: Color) -> Shape {
        self.fill_svg_crisp_with(d, FillRule::NonZero, color)
    }

    /// Like [`Self::fill_svg_with`], with hard pixel-center edge coverage (no antialiasing, like
    /// SVG `shape-rendering="crispEdges"`).
    pub fn fill_svg_crisp_with(self, d: &str, rule: FillRule, color: Color) -> Shape {
        let path = Path::from_svg(d);
        self.fill_path_crisp_with(&path, rule, color)
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`] and strokes every subpath, closed
    /// ones back to their start.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_core::shape::{LineCap, Shape};
    ///
    /// let check = Shape::new().stroke_svg("M4 12 L10 18 L20 6", 2.0, LineCap::Round, Color::WHITE);
    /// assert!(!check.is_empty());
    /// ```
    pub fn stroke_svg(self, d: &str, width: f32, cap: LineCap, color: Color) -> Shape {
        let path = Path::from_svg(d);
        self.stroke_path(&path, width, cap, color)
    }

    /// Treats coordinates as spanning `width` × `height` and stretches them to whatever size the
    /// element lays out at, so a shape can fill a flexible element (a waveform in a growing row).
    /// Stroke widths stay in points.
    pub fn view_box(mut self, width: f32, height: f32) -> Shape {
        self.view_box = (width > 0.0 && height > 0.0).then_some([width, height]);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Whether it draws more than one piece, so two can overlap: a stroke of two or more
    /// segments (they meet at a joint), or more than one stroke or fill. Faded, overlapping
    /// pieces blend twice where they meet, so a fade paints such a shape through a layer.
    #[doc(hidden)]
    pub fn overlaps(&self) -> bool {
        let pieces = |op: &Op| match op {
            Op::Stroke { points, closed, .. } => if *closed { points.len() } else { points.len() - 1 },
            Op::StrokeStyled { .. }
            | Op::Fill { .. }
            | Op::FillCompound { .. }
            | Op::FillArea { .. }
            | Op::FillDiagram { .. }
            | Op::Rect { .. }
            | Op::Tris { .. }
            | Op::FillGradient { .. }
            | Op::FillCompoundGradient { .. }
            | Op::FillAreaGradient { .. }
            | Op::RectGradient { .. } => 1,
        };
        self.ops.iter().map(pieces).sum::<usize>() > 1
    }

    /// This shape drawn on to `t` (0 to 1), as SVG's `pathLength` trim draws a line: its strokes
    /// trace in order along their combined length, the one in progress cut where the drawing has
    /// got to, and each fill fades in over the last [`DRAW_RAMP`] points of line before it (an
    /// arrowhead lands as its line arrives). With no strokes, the fills fade in together.
    /// `Transition::draw` animates it.
    pub fn drawn(&self, t: f32) -> Shape {
        self.trimmed(0.0, if t.is_nan() { 1.0 } else { t })
    }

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
        let len = |points: &[[f32; 2]], closed: bool| {
            let open: f32 = points.windows(2).map(|w| dist(w[0], w[1])).sum();
            open + if closed && points.len() > 2 { dist(points[points.len() - 1], points[0]) } else { 0.0 }
        };
        let total: f32 = self.ops.iter().map(|op| match op {
            Op::Stroke { points, closed, .. } | Op::StrokeStyled { points, closed, .. } => len(points, *closed),
            _ => 0.0,
        }).sum();
        let (from, at) = (start * total, t * total);
        let mut done = 0.0;
        let mut ops = Vec::new();
        for op in &self.ops {
            match op {
                Op::Stroke { points, closed, width, cap, color } => {
                    let l = len(points, *closed);
                    let (lo, hi) = (from.max(done), at.min(done + l));
                    if lo <= done && hi >= done + l {
                        ops.push(op.clone());
                    } else if hi > lo {
                        let mut ring = points.clone();
                        if *closed {
                            ring.push(points[0]);
                        }
                        let cut = slice(&ring, lo - done, hi - done);
                        if cut.len() >= 2 {
                            ops.push(Op::Stroke { points: cut, closed: false, width: *width, cap: *cap, color: *color });
                        }
                    }
                    done += l;
                }
                Op::StrokeStyled { points, closed, width, style, color } => {
                    let l = len(points, *closed);
                    let (lo, hi) = (from.max(done), at.min(done + l));
                    if lo <= done && hi >= done + l {
                        ops.push(op.clone());
                    } else if hi > lo {
                        let mut ring = points.clone();
                        if *closed {
                            ring.push(points[0]);
                        }
                        let cut = slice(&ring, lo - done, hi - done);
                        if cut.len() >= 2 {
                            let mut next_style = (**style).clone();
                            if lo > done {
                                next_style.advance_dash_offset(lo - done);
                            }
                            ops.push(Op::StrokeStyled {
                                points: cut,
                                closed: false,
                                width: *width,
                                style: Box::new(next_style),
                                color: *color,
                            });
                        }
                    }
                    done += l;
                }
                Op::Fill { points, color, anti_alias } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::Fill {
                            points: points.clone(),
                            color: Color { a: color.a * a, ..*color },
                            anti_alias: *anti_alias,
                        });
                    }
                }
                Op::FillCompound { contours, rule, color, anti_alias } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::FillCompound {
                            contours: contours.clone(),
                            rule: *rule,
                            color: Color { a: color.a * a, ..*color },
                            anti_alias: *anti_alias,
                        });
                    }
                }
                Op::FillArea { area, color, anti_alias } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::FillArea {
                            area: area.clone(),
                            color: Color { a: color.a * a, ..*color },
                            anti_alias: *anti_alias,
                        });
                    }
                }
                Op::FillDiagram { spec, offset, color, budget } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::FillDiagram {
                            spec: spec.clone(),
                            offset: *offset,
                            color: Color { a: color.a * a, ..*color },
                            budget: budget.clone(),
                        });
                    }
                }
                Op::Rect { rect, radii, color } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::Rect {
                            rect: *rect,
                            radii: *radii,
                            color: Color { a: color.a * a, ..*color },
                        });
                    }
                }
                Op::Tris { points, colors } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::Tris {
                            points: points.clone(),
                            colors: colors.iter().map(|c| Color { a: c.a * a, ..*c }).collect(),
                        });
                    }
                }
                Op::FillGradient { points, gradient } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::FillGradient { points: points.clone(), gradient: gradient.with_alpha(a) });
                    }
                }
                Op::FillCompoundGradient { contours, rule, gradient } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::FillCompoundGradient {
                            contours: contours.clone(),
                            rule: *rule,
                            gradient: gradient.with_alpha(a),
                        });
                    }
                }
                Op::FillAreaGradient { area, gradient } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::FillAreaGradient { area: area.clone(), gradient: gradient.with_alpha(a) });
                    }
                }
                Op::RectGradient { rect, radii, gradient } => {
                    let a = fill_fade(total, done, at, t);
                    if a > 0.0 {
                        ops.push(Op::RectGradient { rect: *rect, radii: *radii, gradient: gradient.with_alpha(a) });
                    }
                }
            }
        }
        Shape { ops, view_box: self.view_box }
    }
}

/// How many points of line a fill fades in over as [`Shape::drawn`] reaches it.
pub const DRAW_RAMP: f32 = 8.0;

/// The polyline `points` from `from` to `to` along its length (`from` < `to`).
pub(crate) fn slice(points: &[[f32; 2]], from: f32, to: f32) -> Vec<[f32; 2]> {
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

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Subpath {
    pub(crate) points: Vec<[f32; 2]>,
    pub(crate) closed: bool,
}

/// A path built from lines and Bézier curves, flattened to polylines for [`Shape`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path {
    pub(crate) subpaths: Vec<Subpath>,
}

/// Flattening tolerance, in points: curves stay within this of their true position.
const TOLERANCE: f32 = 0.1;

impl Path {
    pub fn new() -> Path {
        Path::default()
    }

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
    pub fn from_svg(d: &str) -> Path {
        svg_path::parse_into_path(d)
    }

    fn last(&self) -> [f32; 2] {
        self.subpaths
            .last()
            .and_then(|s| s.points.last().copied())
            .unwrap_or([0.0, 0.0])
    }

    fn current(&mut self) -> &mut Subpath {
        if self.subpaths.last().is_none_or(|s| s.closed) {
            let start = self.last();
            self.subpaths.push(Subpath {
                points: vec![start],
                closed: false,
            });
        }
        self.subpaths.last_mut().expect("pushed above")
    }

    pub fn move_to(mut self, p: [f32; 2]) -> Path {
        match self.subpaths.last_mut() {
            Some(s) if s.points.len() == 1 && !s.closed => s.points[0] = p,
            _ => self.subpaths.push(Subpath {
                points: vec![p],
                closed: false,
            }),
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

pub(crate) fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
}

/// Segments for a curve whose control polygon is `length` long.
fn segments(length: f32) -> usize {
    ((length / TOLERANCE).sqrt() * 0.5).ceil().clamp(1.0, 256.0) as usize
}

fn fill_fade(total: f32, done: f32, at: f32, t: f32) -> f32 {
    if total <= 0.0 {
        t
    } else if done <= 0.0 {
        1.0
    } else {
        let ramp = DRAW_RAMP.min(done);
        ((at - (done - ramp)) / ramp).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
#[path = "shape_tests.rs"]
mod tests;

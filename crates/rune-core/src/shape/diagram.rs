//! Resolved geometry, paint-class and budget contract for opt-in analytic diagram path fills.
//!
//! Geometry ([`DiagramPathSpec`]) is separated from paint colour and keyed solely by
//! `(fill_rule, contour_hash, tolerance)` via [`DiagramPathKey`]. Every draw passes through
//! explicit budget and construct guards ([`PathBudget`], [`PathBackendChoice`],
//! [`PathFallbackReason`]) before issuing any analytic fill, so unsupported constructs or dense
//! concentrated bands always fall back cleanly to triangulation with zero silent truncation.

use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::color::Color;

use super::gradient::rotate_point;
use super::{FillRule, Op, Shape, dist, segments};

/// Default cubic-to-quadratic approximation tolerance in path units for [`DiagramPathSpec`].
pub const DEFAULT_DIAGRAM_PATH_TOLERANCE: f32 = 0.02;

/// Hard ceiling on texels per single analytic outline record so every local relative band and
/// element offset stays strictly inside the 16-bit unsigned range (`0..=u16::MAX`).
pub const MAX_RECORD_OFFSET_TEXELS: usize = u16::MAX as usize;

/// Optimal cubic Bézier handle ratio for a 90° elliptical arc (`4 * (sqrt(2) - 1) / 3`).
const KAPPA: f32 = 0.552_284_8;

/// Relative tolerance for classifying `[scale_x, scale_y]` as a uniform 2D scale.
const UNIFORM_SCALE_REL_EPS: f32 = 1.0e-4;

#[inline]
fn canonical_f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0 } else if v.is_nan() { f32::NAN.to_bits() } else { v.to_bits() }
}

/// One vector path command in element-local coordinates (y down, origin at top-left).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathCommand {
    /// Starts a new subpath at `p`.
    MoveTo([f32; 2]),
    /// Straight segment from the current point to `p`.
    LineTo([f32; 2]),
    /// Quadratic Bézier from the current point through control `c` to `p`.
    QuadTo([f32; 2], [f32; 2]),
    /// Cubic Bézier from the current point through controls `c1`, `c2` to `p`.
    CubicTo([f32; 2], [f32; 2], [f32; 2]),
    /// Closes the current subpath back to its starting `MoveTo` point.
    Close,
}

impl PathCommand {
    /// Whether every coordinate carried by this command is finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        let ok = |p: [f32; 2]| p[0].is_finite() && p[1].is_finite();
        match self {
            Self::MoveTo(p) | Self::LineTo(p) => ok(p),
            Self::QuadTo(c, p) => ok(c) && ok(p),
            Self::CubicTo(c1, c2, p) => ok(c1) && ok(c2) && ok(p),
            Self::Close => true,
        }
    }

    /// Returns this command shifted by `delta`.
    #[inline]
    pub fn translate(self, delta: [f32; 2]) -> Self {
        let shift = |p: [f32; 2]| [p[0] + delta[0], p[1] + delta[1]];
        match self {
            Self::MoveTo(p) => Self::MoveTo(shift(p)),
            Self::LineTo(p) => Self::LineTo(shift(p)),
            Self::QuadTo(c, p) => Self::QuadTo(shift(c), shift(p)),
            Self::CubicTo(c1, c2, p) => Self::CubicTo(shift(c1), shift(c2), shift(p)),
            Self::Close => Self::Close,
        }
    }

    /// Returns this command rotated clockwise by `(sin, cos)` about `pivot`.
    #[inline]
    pub fn rotate(self, pivot: [f32; 2], sin: f32, cos: f32) -> Self {
        let rot = |p: [f32; 2]| rotate_point(p, pivot, sin, cos);
        match self {
            Self::MoveTo(p) => Self::MoveTo(rot(p)),
            Self::LineTo(p) => Self::LineTo(rot(p)),
            Self::QuadTo(c, p) => Self::QuadTo(rot(c), rot(p)),
            Self::CubicTo(c1, c2, p) => Self::CubicTo(rot(c1), rot(c2), rot(p)),
            Self::Close => Self::Close,
        }
    }

    fn hash_canonical<H: Hasher>(self, state: &mut H) {
        let hash_pt = |p: [f32; 2], s: &mut H| {
            canonical_f32_bits(p[0]).hash(s);
            canonical_f32_bits(p[1]).hash(s);
        };
        match self {
            Self::MoveTo(p) => { 0u8.hash(state); hash_pt(p, state); }
            Self::LineTo(p) => { 1u8.hash(state); hash_pt(p, state); }
            Self::QuadTo(c, p) => { 2u8.hash(state); hash_pt(c, state); hash_pt(p, state); }
            Self::CubicTo(c1, c2, p) => { 3u8.hash(state); hash_pt(c1, state); hash_pt(c2, state); hash_pt(p, state); }
            Self::Close => 4u8.hash(state),
        }
    }

    fn visit_points(self, mut f: impl FnMut([f32; 2])) {
        match self {
            Self::MoveTo(p) | Self::LineTo(p) => f(p),
            Self::QuadTo(c, p) => { f(c); f(p); }
            Self::CubicTo(c1, c2, p) => { f(c1); f(c2); f(p); }
            Self::Close => {}
        }
    }
}

/// Paint category associated with a resolved diagram path, separated from its geometry key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiagramPaintKind {
    /// Monochrome solid colour fill (eligible for analytic curve evaluation).
    #[default]
    Solid,
    /// Multi-stop linear, radial or conic gradient (routes to fallback).
    Gradient,
    /// Pattern, image or other external paint server (routes to fallback).
    Pattern,
}

/// Transform class under which a diagram path is evaluated.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiagramPathTransform {
    /// Ordinary 2D translation plus uniform positive device-pixel scale (`device px / unit`).
    Uniform2D { scale: f32 },
    /// Anisotropic or non-positive 2D scaling.
    NonUniform { scale_x: f32, scale_y: f32 },
    /// Direct 2D rotation or skew.
    Rotated,
    /// Perspective or general projective transform.
    Projective,
}

impl DiagramPathTransform {
    /// Classifies axis scales `k = [kx, ky]` and whether direct 2D rotation is active.
    #[inline]
    pub fn from_scale_and_turn(k: [f32; 2], rotated: bool) -> Self {
        if rotated {
            return Self::Rotated;
        }
        let [sx, sy] = k;
        if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
            return Self::NonUniform { scale_x: sx, scale_y: sy };
        }
        let max_k = sx.max(sy);
        if (sx - sy).abs() <= UNIFORM_SCALE_REL_EPS * max_k.max(1.0) {
            Self::Uniform2D { scale: (sx + sy) * 0.5 }
        } else {
            Self::NonUniform { scale_x: sx, scale_y: sy }
        }
    }

    /// Returns the finite positive uniform scale if this transform is [`Self::Uniform2D`].
    #[inline]
    pub fn uniform_scale(self) -> Option<f32> {
        match self {
            Self::Uniform2D { scale } if scale.is_finite() && scale > 0.0 => Some(scale),
            _ => None,
        }
    }
}

/// Explicit complexity, projected-area and outline-store limits governing analytic diagram fills.
///
/// Any shape that exceeds a threshold switches to [`PathBackendChoice::FallbackTriangulated`]
/// before issuing a draw rather than silently truncating curves or starving text outlines.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathBudget {
    /// Maximum monotone quadratic elements permitted inside any single horizontal row band.
    pub max_curves_per_band: usize,
    /// Maximum total non-horizontal monotone quadratic elements across all contours of one path.
    pub max_total_curves: usize,
    /// Maximum projected device-pixel quad area (`(w * scale + 2) * (h * scale + 2)`).
    pub max_projected_area_px: f32,
    /// Maximum `[u32; 4]` texels for a single compiled record (always clamped to `u16::MAX`).
    pub max_record_texels: usize,
    /// Minimum `[u32; 4]` texels kept free inside the shared outline store for text glyphs.
    pub min_store_headroom_texels: usize,
}

impl PathBudget {
    /// Conservative defaults balancing sharp zoomed diagram shapes against bounded worst-case
    /// fragment work and glyph-outline headroom (1 MiB reserved out of the 32 MiB store).
    pub const DEFAULT: Self = Self {
        max_curves_per_band: 24,
        max_total_curves: 256,
        max_projected_area_px: 512.0 * 512.0,
        max_record_texels: 4_096,
        min_store_headroom_texels: 65_536,
    };

    #[inline]
    pub const fn with_max_curves_per_band(mut self, max_curves_per_band: usize) -> Self {
        self.max_curves_per_band = max_curves_per_band;
        self
    }

    #[inline]
    pub const fn with_max_total_curves(mut self, max_total_curves: usize) -> Self {
        self.max_total_curves = max_total_curves;
        self
    }

    #[inline]
    pub const fn with_max_projected_area_px(mut self, max_projected_area_px: f32) -> Self {
        self.max_projected_area_px = max_projected_area_px;
        self
    }

    #[inline]
    pub const fn with_max_record_texels(mut self, max_record_texels: usize) -> Self {
        self.max_record_texels = max_record_texels;
        self
    }

    #[inline]
    pub const fn with_min_store_headroom_texels(mut self, min_store_headroom_texels: usize) -> Self {
        self.min_store_headroom_texels = min_store_headroom_texels;
        self
    }

    /// Effective per-record texel limit, always bounded by the 16-bit local offset ceiling.
    #[inline]
    pub const fn effective_max_record_texels(&self) -> usize {
        if self.max_record_texels < MAX_RECORD_OFFSET_TEXELS {
            self.max_record_texels
        } else {
            MAX_RECORD_OFFSET_TEXELS
        }
    }
}

impl Default for PathBudget {
    #[inline]
    fn default() -> Self { Self::DEFAULT }
}

impl Hash for PathBudget {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.max_curves_per_band.hash(state);
        self.max_total_curves.hash(state);
        canonical_f32_bits(self.max_projected_area_px).hash(state);
        self.max_record_texels.hash(state);
        self.min_store_headroom_texels.hash(state);
    }
}

/// Explicit reason a diagram path chose [`PathBackendChoice::FallbackTriangulated`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathFallbackReason {
    /// No drawable contour segments or zero enclosed area.
    EmptyPath,
    /// A coordinate or curve approximation tolerance was non-finite (or tolerance was `<= 0`).
    NonFiniteGeometry,
    /// [`FillRule::EvenOdd`] is unsupported by signed-winding box integration.
    UnsupportedFillRule,
    /// A subpath lacked an explicit [`PathCommand::Close`] or drew before a `MoveTo`.
    OpenContour,
    /// Stroked contours require cap, join or dash expansion outside the solid-fill kernel.
    StrokedPath,
    /// Non-solid paint server (gradient or pattern).
    UnsupportedPaint,
    /// Path requires a clip stack or mask evaluation beyond simple instance clipping.
    UnsupportedClipOrMask,
    /// Non-antialiased crisp fill requested; analytic box coverage is always antialiased.
    AliasedFillRequested,
    /// Transform is rotated, skewed, non-uniformly scaled, non-positive or projective.
    NonUniformOrProjectiveTransform,
    /// Contour edges intersect, retrace or pinch at a non-adjacent vertex.
    SelfIntersecting,
    /// Non-horizontal monotone curve count exceeded [`PathBudget::max_total_curves`].
    TotalCurveBudgetExceeded,
    /// At least one row band exceeded [`PathBudget::max_curves_per_band`].
    BandCurveBudgetExceeded,
    /// Projected device-pixel quad area exceeded [`PathBudget::max_projected_area_px`].
    ProjectedAreaBudgetExceeded,
    /// Compiled record exceeded [`MAX_RECORD_OFFSET_TEXELS`] or [`PathBudget::max_record_texels`].
    RecordOffsetOverflow,
    /// Shared outline store lacks room after reserving [`PathBudget::min_store_headroom_texels`].
    OutlineStoreCapacity,
    /// Renderer reported outlines unavailable or no outline store was attached to this pass.
    OutlinesUnavailable,
}

/// Selected rendering backend for a resolved diagram path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathBackendChoice {
    /// Draw with a single banded quadratic Bézier outline instance (box-filtered coverage).
    AnalyticFill,
    /// Route to the triangulated `Shape` pipeline (or caller's raster fallback) before draw.
    FallbackTriangulated(PathFallbackReason),
}

impl PathBackendChoice {
    /// Whether this decision selected [`Self::AnalyticFill`].
    #[inline]
    pub const fn is_analytic(self) -> bool { matches!(self, Self::AnalyticFill) }

    /// Returns the typed fallback reason when [`Self::FallbackTriangulated`] was chosen.
    #[inline]
    pub const fn fallback_reason(self) -> Option<PathFallbackReason> {
        match self {
            Self::AnalyticFill => None,
            Self::FallbackTriangulated(reason) => Some(reason),
        }
    }
}

/// Geometry-only cache key for compiled diagram path outlines: paint colour is excluded so
/// repeated shapes with different fills share one compiled record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DiagramPathKey {
    pub fill_rule: FillRule,
    pub contour_hash: u64,
    pub tolerance_bits: u32,
}

#[derive(Debug)]
struct DiagramPathInner {
    commands: Vec<PathCommand>,
    fill_rule: FillRule,
    tolerance: f32,
    contour_hash: u64,
    bounds: Option<[f32; 4]>,
    finite: bool,
    stroked: bool,
    paint_kind: DiagramPaintKind,
    has_clip_or_mask: bool,
    anti_alias: bool,
}

/// Immutable, cheaply cloned geometry specification for an opt-in analytic diagram path fill.
///
/// Paint colour is supplied separately when appending to a [`Shape`], while [`Self::key`] hashes
/// only `(fill_rule, contour_hash, tolerance)`.
#[derive(Clone, Debug)]
pub struct DiagramPathSpec(Arc<DiagramPathInner>);

impl PartialEq for DiagramPathSpec {
    fn eq(&self, other: &Self) -> bool {
        if Arc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        let (a, b) = (&*self.0, &*other.0);
        a.contour_hash == b.contour_hash
            && a.fill_rule == b.fill_rule
            && canonical_f32_bits(a.tolerance) == canonical_f32_bits(b.tolerance)
            && a.stroked == b.stroked
            && a.paint_kind == b.paint_kind
            && a.has_clip_or_mask == b.has_clip_or_mask
            && a.anti_alias == b.anti_alias
            && a.commands == b.commands
    }
}

fn hash_and_bound(commands: &[PathCommand]) -> (u64, Option<[f32; 4]>, bool) {
    let mut hasher = rustc_hash::FxHasher::default();
    commands.len().hash(&mut hasher);
    let mut finite = true;
    let mut bounds: Option<[f32; 4]> = None;
    for &cmd in commands {
        cmd.hash_canonical(&mut hasher);
        if !cmd.is_finite() {
            finite = false;
            continue;
        }
        cmd.visit_points(|p| {
            bounds = Some(match bounds {
                Some([x0, y0, x1, y1]) => [x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1])],
                None => [p[0], p[1], p[0], p[1]],
            });
        });
    }
    (hasher.finish(), if finite { bounds } else { None }, finite)
}

impl DiagramPathSpec {
    /// Creates a new solid, antialiased, [`FillRule::NonZero`] path spec from raw `commands`.
    pub fn new(commands: Vec<PathCommand>) -> Self {
        let (contour_hash, bounds, finite) = hash_and_bound(&commands);
        Self(Arc::new(DiagramPathInner {
            commands,
            fill_rule: FillRule::NonZero,
            tolerance: DEFAULT_DIAGRAM_PATH_TOLERANCE,
            contour_hash,
            bounds,
            finite,
            stroked: false,
            paint_kind: DiagramPaintKind::Solid,
            has_clip_or_mask: false,
            anti_alias: true,
        }))
    }

    /// Creates a closed polygon path from `points`.
    pub fn polygon(points: &[[f32; 2]]) -> Self {
        let Some((&first, rest)) = points.split_first() else {
            return Self::new(Vec::new());
        };
        let mut cmds = Vec::with_capacity(points.len() + 1);
        cmds.push(PathCommand::MoveTo(first));
        cmds.extend(rest.iter().copied().map(PathCommand::LineTo));
        cmds.push(PathCommand::Close);
        Self::new(cmds)
    }

    /// Creates a closed axis-aligned rounded rectangle using exact 4-quadrant kappa cubic arcs.
    /// Zero-length straight edges (as in pills and circles) are omitted.
    pub fn rounded_rect(rect: [f32; 4], radius: f32) -> Self {
        let [x, y, w, h] = rect;
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && radius.is_finite()) {
            return Self::new(vec![PathCommand::MoveTo([f32::NAN, f32::NAN])]);
        }
        if w <= 0.0 || h <= 0.0 {
            return Self::new(Vec::new());
        }
        let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
        let (x1, y1) = (x + w, y + h);
        if r < 1.0e-3 {
            return Self::polygon(&[[x, y], [x1, y], [x1, y1], [x, y1]]);
        }
        let k = r * KAPPA;
        let (has_h, has_v) = ((w - 2.0 * r) > 1.0e-4, (h - 2.0 * r) > 1.0e-4);
        let mut cmds = Vec::with_capacity(10);
        cmds.push(PathCommand::MoveTo([x + r, y]));
        if has_h { cmds.push(PathCommand::LineTo([x1 - r, y])); }
        cmds.push(PathCommand::CubicTo([x1 - r + k, y], [x1, y + r - k], [x1, y + r]));
        if has_v { cmds.push(PathCommand::LineTo([x1, y1 - r])); }
        cmds.push(PathCommand::CubicTo([x1, y1 - r + k], [x1 - r + k, y1], [x1 - r, y1]));
        if has_h { cmds.push(PathCommand::LineTo([x + r, y1])); }
        cmds.push(PathCommand::CubicTo([x + r - k, y1], [x, y1 - r + k], [x, y1 - r]));
        if has_v { cmds.push(PathCommand::LineTo([x, y + r])); }
        cmds.push(PathCommand::CubicTo([x, y + r - k], [x + r - k, y], [x + r, y]));
        cmds.push(PathCommand::Close);
        Self::new(cmds)
    }

    /// Creates a closed axis-aligned ellipse centered at `center` with radii `(rx, ry)`.
    pub fn ellipse(center: [f32; 2], rx: f32, ry: f32) -> Self {
        let [cx, cy] = center;
        if !(cx.is_finite() && cy.is_finite() && rx.is_finite() && ry.is_finite()) {
            return Self::new(vec![PathCommand::MoveTo([f32::NAN, f32::NAN])]);
        }
        if rx <= 0.0 || ry <= 0.0 {
            return Self::new(Vec::new());
        }
        let (kx, ky) = (rx * KAPPA, ry * KAPPA);
        Self::new(vec![
            PathCommand::MoveTo([cx, cy - ry]),
            PathCommand::CubicTo([cx + kx, cy - ry], [cx + rx, cy - ky], [cx + rx, cy]),
            PathCommand::CubicTo([cx + rx, cy + ky], [cx + kx, cy + ry], [cx, cy + ry]),
            PathCommand::CubicTo([cx - kx, cy + ry], [cx - rx, cy + ky], [cx - rx, cy]),
            PathCommand::CubicTo([cx - rx, cy - ky], [cx - kx, cy - ry], [cx, cy - ry]),
            PathCommand::Close,
        ])
    }

    fn map_meta(self, update: impl FnOnce(&mut DiagramPathInner)) -> Self {
        let mut inner = match Arc::try_unwrap(self.0) {
            Ok(owned) => owned,
            Err(shared) => DiagramPathInner {
                commands: shared.commands.clone(),
                fill_rule: shared.fill_rule,
                tolerance: shared.tolerance,
                contour_hash: shared.contour_hash,
                bounds: shared.bounds,
                finite: shared.finite,
                stroked: shared.stroked,
                paint_kind: shared.paint_kind,
                has_clip_or_mask: shared.has_clip_or_mask,
                anti_alias: shared.anti_alias,
            },
        };
        update(&mut inner);
        Self(Arc::new(inner))
    }

    fn with_commands(&self, commands: Vec<PathCommand>) -> Self {
        let (contour_hash, bounds, finite) = hash_and_bound(&commands);
        Self(Arc::new(DiagramPathInner {
            commands,
            fill_rule: self.0.fill_rule,
            tolerance: self.0.tolerance,
            contour_hash,
            bounds,
            finite,
            stroked: self.0.stroked,
            paint_kind: self.0.paint_kind,
            has_clip_or_mask: self.0.has_clip_or_mask,
            anti_alias: self.0.anti_alias,
        }))
    }

    /// Sets the contour fill rule. [`FillRule::EvenOdd`] always routes to fallback.
    pub fn with_fill_rule(self, fill_rule: FillRule) -> Self { self.map_meta(|m| m.fill_rule = fill_rule) }
    /// Sets the cubic-to-quadratic approximation tolerance in path units.
    pub fn with_tolerance(self, tolerance: f32) -> Self { self.map_meta(|m| m.tolerance = tolerance) }
    /// Marks whether this path represents a stroked contour (forces fallback when `true`).
    pub fn with_stroked(self, stroked: bool) -> Self { self.map_meta(|m| m.stroked = stroked) }
    /// Sets the paint category (`Gradient` and `Pattern` force fallback).
    pub fn with_paint_kind(self, paint_kind: DiagramPaintKind) -> Self { self.map_meta(|m| m.paint_kind = paint_kind) }
    /// Marks whether this path requires a clip stack or mask (forces fallback when `true`).
    pub fn with_clip_or_mask(self, has_clip_or_mask: bool) -> Self { self.map_meta(|m| m.has_clip_or_mask = has_clip_or_mask) }
    /// Sets whether edge antialiasing is enabled (`false` routes to triangulated crisp fill).
    pub fn with_anti_alias(self, anti_alias: bool) -> Self { self.map_meta(|m| m.anti_alias = anti_alias) }

    /// Returns a copy whose commands are translated by `delta`.
    pub fn translated(&self, delta: [f32; 2]) -> Self {
        if delta == [0.0, 0.0] {
            return self.clone();
        }
        self.with_commands(self.0.commands.iter().map(|&c| c.translate(delta)).collect())
    }

    /// Returns a copy whose commands are rotated clockwise by `radians` about `pivot`.
    pub fn rotated(&self, radians: f32, pivot: [f32; 2]) -> Self {
        if !radians.is_finite() || radians.abs() <= 1.0e-6 || !pivot[0].is_finite() || !pivot[1].is_finite() {
            return self.clone();
        }
        let (sin, cos) = radians.sin_cos();
        self.with_commands(self.0.commands.iter().map(|&c| c.rotate(pivot, sin, cos)).collect())
    }

    /// Geometry-only cache key `(fill_rule, contour_hash, tolerance)`.
    #[inline]
    pub fn key(&self) -> DiagramPathKey {
        DiagramPathKey {
            fill_rule: self.0.fill_rule,
            contour_hash: self.0.contour_hash,
            tolerance_bits: canonical_f32_bits(self.0.tolerance),
        }
    }

    #[inline] pub fn commands(&self) -> &[PathCommand] { &self.0.commands }
    #[inline] pub fn fill_rule(&self) -> FillRule { self.0.fill_rule }
    #[inline] pub fn tolerance(&self) -> f32 { self.0.tolerance }
    #[inline] pub fn contour_hash(&self) -> u64 { self.0.contour_hash }
    #[inline] pub fn bounds(&self) -> Option<[f32; 4]> { self.0.bounds }
    #[inline] pub fn is_finite(&self) -> bool { self.0.finite }
    #[inline] pub fn is_stroked(&self) -> bool { self.0.stroked }
    #[inline] pub fn paint_kind(&self) -> DiagramPaintKind { self.0.paint_kind }
    #[inline] pub fn has_clip_or_mask(&self) -> bool { self.0.has_clip_or_mask }
    #[inline] pub fn anti_alias(&self) -> bool { self.0.anti_alias }
    #[inline] pub fn ptr_eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }

    /// Approximate heap bytes owned by the underlying specification record.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        std::mem::size_of::<DiagramPathInner>()
            + self.0.commands.capacity().saturating_mul(std::mem::size_of::<PathCommand>())
    }

    /// Device-pixel area of the padded analytic quad (`(w * scale + 2) * (h * scale + 2)`) for an
    /// axis-aligned bounding box `bbox = [x0, y0, x1, y1]` at uniform `scale`.
    #[inline]
    pub fn projected_quad_area_px(bbox: [f32; 4], scale: f32) -> f32 {
        let w = (bbox[2] - bbox[0]).max(0.0) as f64 * scale as f64 + 2.0;
        let h = (bbox[3] - bbox[1]).max(0.0) as f64 * scale as f64 + 2.0;
        (w * h) as f32
    }

    /// Runs fast pre-band construct, closure, transform and sanity checks before touching any
    /// quadratic builder or cache. Returns the validated uniform scale on success.
    pub fn classify_preflight(
        &self,
        transform: DiagramPathTransform,
        budget: &PathBudget,
    ) -> Result<f32, PathFallbackReason> {
        let inner = &*self.0;
        if inner.stroked { return Err(PathFallbackReason::StrokedPath); }
        if inner.paint_kind != DiagramPaintKind::Solid { return Err(PathFallbackReason::UnsupportedPaint); }
        if inner.has_clip_or_mask { return Err(PathFallbackReason::UnsupportedClipOrMask); }
        if !inner.anti_alias { return Err(PathFallbackReason::AliasedFillRequested); }
        if inner.fill_rule != FillRule::NonZero { return Err(PathFallbackReason::UnsupportedFillRule); }
        let Some(scale) = transform.uniform_scale() else {
            return Err(PathFallbackReason::NonUniformOrProjectiveTransform);
        };
        if !inner.finite || !inner.tolerance.is_finite() || inner.tolerance <= 0.0 {
            return Err(PathFallbackReason::NonFiniteGeometry);
        }
        if inner.commands.is_empty() {
            return Err(PathFallbackReason::EmptyPath);
        }
        let (mut open, mut has_seg, mut any_seg) = (false, false, false);
        for &cmd in &inner.commands {
            match cmd {
                PathCommand::MoveTo(_) => {
                    if open && has_seg { return Err(PathFallbackReason::OpenContour); }
                    (open, has_seg) = (true, false);
                }
                PathCommand::LineTo(_) | PathCommand::QuadTo(_, _) | PathCommand::CubicTo(_, _, _) => {
                    if !open { return Err(PathFallbackReason::OpenContour); }
                    (has_seg, any_seg) = (true, true);
                }
                PathCommand::Close => (open, has_seg) = (false, false),
            }
        }
        if open && has_seg { return Err(PathFallbackReason::OpenContour); }
        if !any_seg { return Err(PathFallbackReason::EmptyPath); }
        let Some(bounds) = inner.bounds else { return Err(PathFallbackReason::EmptyPath); };
        if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
            return Err(PathFallbackReason::EmptyPath);
        }
        let max_area = budget.max_projected_area_px;
        if !max_area.is_finite() || max_area <= 0.0 || !Self::projected_quad_area_px(bounds, scale).is_finite() {
            return Err(PathFallbackReason::ProjectedAreaBudgetExceeded);
        }
        Ok(scale)
    }

    /// Flattens curve commands into closed polyline contours for triangulated fallback.
    pub fn flatten_contours(&self) -> Vec<Vec<[f32; 2]>> {
        let mut contours: Vec<Vec<[f32; 2]>> = Vec::new();
        let (mut cur, mut start, mut has_open) = ([0.0f32; 2], [0.0f32; 2], false);
        let ensure_open = |contours: &mut Vec<Vec<[f32; 2]>>, cur: [f32; 2], start: &mut [f32; 2], open: &mut bool| {
            if !*open {
                contours.push(vec![cur]);
                *start = cur;
                *open = true;
            }
        };
        for &cmd in &self.0.commands {
            if !cmd.is_finite() { continue; }
            match cmd {
                PathCommand::MoveTo(p) => {
                    if let Some(last) = contours.last_mut() && last.len() == 1 && has_open {
                        last[0] = p;
                    } else {
                        contours.push(vec![p]);
                    }
                    (cur, start, has_open) = (p, p, true);
                }
                PathCommand::LineTo(p) => {
                    ensure_open(&mut contours, cur, &mut start, &mut has_open);
                    if let Some(c) = contours.last_mut() { c.push(p); }
                    cur = p;
                }
                PathCommand::QuadTo(ctrl, p) => {
                    ensure_open(&mut contours, cur, &mut start, &mut has_open);
                    let (a, n) = (cur, segments(dist(cur, ctrl) + dist(ctrl, p)));
                    if let Some(c) = contours.last_mut() {
                        for i in 1..=n {
                            let (t, u) = (i as f32 / n as f32, 1.0 - i as f32 / n as f32);
                            c.push([
                                u * u * a[0] + 2.0 * u * t * ctrl[0] + t * t * p[0],
                                u * u * a[1] + 2.0 * u * t * ctrl[1] + t * t * p[1],
                            ]);
                        }
                    }
                    cur = p;
                }
                PathCommand::CubicTo(c1, c2, p) => {
                    ensure_open(&mut contours, cur, &mut start, &mut has_open);
                    let (a, n) = (cur, segments(dist(cur, c1) + dist(c1, c2) + dist(c2, p)));
                    if let Some(c) = contours.last_mut() {
                        for i in 1..=n {
                            let (t, u) = (i as f32 / n as f32, 1.0 - i as f32 / n as f32);
                            let (b0, b1, b2, b3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                            c.push([
                                b0 * a[0] + b1 * c1[0] + b2 * c2[0] + b3 * p[0],
                                b0 * a[1] + b1 * c1[1] + b2 * c2[1] + b3 * p[1],
                            ]);
                        }
                    }
                    cur = p;
                }
                PathCommand::Close => {
                    if let Some(c) = contours.last_mut() && c.len() > 1 && c.last() == Some(&start) {
                        c.pop();
                    }
                    (cur, has_open) = (start, false);
                }
            }
        }
        contours.retain(|c| c.len() >= 3);
        contours
    }

    /// Appends SVG `d` path commands shifted by `offset` into `out`, preserving exact curves.
    ///
    /// Returns without modifying `out` when the path is empty, contains non-finite coordinates,
    /// has a non-finite `offset`, overflows to a non-finite shifted coordinate, or emits a drawing
    /// command before an initial `MoveTo` (preventing malformed SVG path grammar). Normalizes
    /// `-0` to `0` and trims redundant trailing fractional zeros past 3 decimal places.
    pub fn write_svg_path_data(&self, out: &mut String, offset: [f32; 2]) {
        if !self.0.finite || !offset[0].is_finite() || !offset[1].is_finite() || self.0.commands.is_empty() {
            return;
        }
        let shifted_ok = |p: [f32; 2]| (p[0] + offset[0]).is_finite() && (p[1] + offset[1]).is_finite();
        let mut seen_move = false;
        for &cmd in &self.0.commands {
            match cmd {
                PathCommand::MoveTo(p) => {
                    if !shifted_ok(p) { return; }
                    seen_move = true;
                }
                PathCommand::LineTo(p) => {
                    if !seen_move || !shifted_ok(p) { return; }
                }
                PathCommand::QuadTo(c, p) => {
                    if !seen_move || !shifted_ok(c) || !shifted_ok(p) { return; }
                }
                PathCommand::CubicTo(c1, c2, p) => {
                    if !seen_move || !shifted_ok(c1) || !shifted_ok(c2) || !shifted_ok(p) { return; }
                }
                PathCommand::Close => {
                    if !seen_move { return; }
                }
            }
        }
        let fmt_pt = |p: [f32; 2], s: &mut String| {
            write_svg_num(s, p[0] + offset[0]);
            s.push(',');
            write_svg_num(s, p[1] + offset[1]);
        };
        for &cmd in &self.0.commands {
            match cmd {
                PathCommand::MoveTo(p) => { out.push('M'); fmt_pt(p, out); }
                PathCommand::LineTo(p) => { out.push('L'); fmt_pt(p, out); }
                PathCommand::QuadTo(c, p) => { out.push('Q'); fmt_pt(c, out); out.push(' '); fmt_pt(p, out); }
                PathCommand::CubicTo(c1, c2, p) => {
                    out.push('C');
                    fmt_pt(c1, out);
                    out.push(' ');
                    fmt_pt(c2, out);
                    out.push(' ');
                    fmt_pt(p, out);
                }
                PathCommand::Close => out.push('Z'),
            }
        }
    }
}

fn write_svg_num(out: &mut String, v: f32) {
    let v = if v == 0.0 { 0.0 } else { v };
    let start = out.len();
    write!(out, "{v:.3}").ok();
    if out[start..].contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    if &out[start..] == "-0" {
        out.truncate(start);
        out.push('0');
    }
}

impl Shape {
    /// Opt-in monochrome diagram path fill using [`PathBudget::DEFAULT`]. Eligible simple closed
    /// non-zero-wound solid paths draw analytically from their Bézier curves; any construct or
    /// budget overflow automatically falls back to triangulation before draw.
    pub fn fill_diagram_path(self, spec: DiagramPathSpec, color: Color) -> Shape {
        self.fill_diagram_path_at(spec, [0.0, 0.0], color, PathBudget::DEFAULT)
    }

    /// Like [`Self::fill_diagram_path`], with an explicit [`PathBudget`].
    pub fn fill_diagram_path_with_budget(
        self,
        spec: DiagramPathSpec,
        color: Color,
        budget: PathBudget,
    ) -> Shape {
        self.fill_diagram_path_at(spec, [0.0, 0.0], color, budget)
    }

    /// Like [`Self::fill_diagram_path_with_budget`], placed at local `offset` so repeated shapes
    /// with identical local geometry share one [`DiagramPathKey`] without float translation drift.
    pub fn fill_diagram_path_at(
        mut self,
        spec: DiagramPathSpec,
        offset: [f32; 2],
        color: Color,
        budget: PathBudget,
    ) -> Shape {
        if !spec.commands().is_empty() {
            let boxed = (budget != PathBudget::DEFAULT).then(|| Box::new(budget));
            self.ops.push(Op::FillDiagram { spec, offset, color, budget: boxed });
        }
        self
    }
}

#[cfg(test)]
#[path = "diagram_tests.rs"]
mod tests;

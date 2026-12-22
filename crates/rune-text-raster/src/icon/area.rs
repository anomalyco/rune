//! Icon elements covered as Chromium covers them. Chromium rasters an inline SVG on the GPU with
//! Skia's Ganesh, which first simplifies each shape (`GrStyledShape`) and then picks an op for
//! what's left. Measured on Desktop at true 1, 1.25, 1.5, 1.875 and 2x
//! (`harness/probe-icon-coverage.ts` with every Desktop icon and `proof/.../icons/shapes`):
//!
//! - **A rectangle** (a closed axis-aligned rect path, or a straight axis-aligned line stroked
//!   with butt or square caps, which Ganesh turns into a filled one): the ramp to its nearest
//!   edge, where a ramp is half a pixel plus the distance inside, clamped, so a corner pixel is the
//!   lesser of its two edges' cover. Stroked with mitred corners, its outer rect's ramp less its
//!   inner one's. (Ganesh batches rects into one op, and a batch holding a turned quad covers all
//!   of them by the product of their edges instead: on Desktop only `appearance` has one.)
//! - **A stroked turned line**, butt or square: the ramp to its outline's nearest edge.
//! - **A rounded rect, a circle, or an axis-aligned line with round caps** (a capsule, which
//!   Ganesh turns into a round rect): the ramp of the round rect's distance; stroked, the outer
//!   ramp times the inner one's complement.
//! - **A stroke a device pixel wide or less**, of anything else: Ganesh's hairlines
//!   (`super::convex::hairline`), at the width's share of full coverage.
//! - **A closed convex path stroked with mitred or bevelled joins**, or **a convex fill** (a
//!   stroke's outline counts once it's applied): Ganesh's own geometry (`super::convex`).
//! - **Anything else** (more than one subpath, a polyline, round joins): Skia's stroker and its
//!   analytic scan converter (`super::aaa`) into a mask of the path's own, as Ganesh's small-path
//!   renderer does it, so where the icon lands doesn't change its pixels.
//!
//! One remaining difference: Chromium sends a `<circle>` whose float box isn't exactly square
//! to the path renderers rather than the circle op. SVG path arcs keep their conic weights.

use std::cell::{RefCell, RefMut};

use super::convex::{ConvexScratch, El, V, shrink_vec};
use super::dash::DashResult;
use crate::path_stroke::dash::DashScratch;
use crate::path_stroke::geom::transform_map_points;
use crate::path_stroke::{
    PathBuf, PathBuilder, PathStroker, Rect, Segment, Stroke, compute_resolution_scale,
};
use rune_svg::{Cap, Fill, Join, Point, Transform};

const SCRATCH_SHRINK_THRESHOLD: usize = 4096;

#[derive(Default)]
struct IconStrokeScratch {
    builder: PathBuilder,
    user: PathBuf,
    dashed: PathBuf,
    stroked: PathBuf,
    stroker: PathStroker,
    dash: DashScratch,
    els: Vec<El>,
    mask: Vec<u8>,
    cov_buf: Vec<u8>,
    path_els: Vec<El>,
    convex: ConvexScratch,
}

impl IconStrokeScratch {
    fn clear_and_shrink(&mut self, reset_acc: bool) {
        self.builder.clear();
        self.user.clear();
        self.dashed.clear();
        self.stroked.clear();
        self.stroker.clear_scratch();
        self.dash.clear();
        self.builder.shrink_scratch(SCRATCH_SHRINK_THRESHOLD);
        self.user.shrink_scratch(SCRATCH_SHRINK_THRESHOLD);
        self.dashed.shrink_scratch(SCRATCH_SHRINK_THRESHOLD);
        self.stroked.shrink_scratch(SCRATCH_SHRINK_THRESHOLD);
        self.stroker.shrink_scratch(SCRATCH_SHRINK_THRESHOLD);
        self.dash.shrink_scratch(SCRATCH_SHRINK_THRESHOLD);
        shrink_vec(&mut self.els, SCRATCH_SHRINK_THRESHOLD);
        shrink_vec(&mut self.mask, SCRATCH_SHRINK_THRESHOLD);
        shrink_vec(&mut self.cov_buf, SCRATCH_SHRINK_THRESHOLD);
        shrink_vec(&mut self.path_els, SCRATCH_SHRINK_THRESHOLD);
        self.convex.clear_and_shrink(SCRATCH_SHRINK_THRESHOLD, reset_acc);
    }
}

struct IconScratchGuard<'a>(RefMut<'a, IconStrokeScratch>);

impl Drop for IconScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_and_shrink(std::thread::panicking());
    }
}

rune_core::tls::thread_local! {
    static ICON_SCRATCH: RefCell<IconStrokeScratch> = RefCell::new(IconStrokeScratch::default());
}

fn with_scratch<R>(f: impl FnOnce(&mut IconStrokeScratch) -> R) -> R {
    ICON_SCRATCH.with(|cell| {
        if let Ok(scratch) = cell.try_borrow_mut() {
            let mut guard = IconScratchGuard(scratch);
            f(&mut guard.0)
        } else {
            let mut scratch = IconStrokeScratch::default();
            f(&mut scratch)
        }
    })
}

/// Takes `(cov_buf, path_els)` out of `ICON_SCRATCH` so `icon_coverage_at` never holds the
/// `RefCell` borrow across nested `with_scratch` calls inside `paint_shape_dirty` or `clip`.
pub(super) fn take_cov_scratch() -> (Vec<u8>, Vec<El>) {
    ICON_SCRATCH.with(|c| c.try_borrow_mut().map(|mut s| (std::mem::take(&mut s.cov_buf), std::mem::take(&mut s.path_els))).unwrap_or_default())
}

pub(super) fn put_cov_scratch(mut cov_buf: Vec<u8>, mut path_els: Vec<El>) {
    shrink_vec(&mut cov_buf, SCRATCH_SHRINK_THRESHOLD);
    shrink_vec(&mut path_els, SCRATCH_SHRINK_THRESHOLD);
    ICON_SCRATCH.try_with(|c| { if let Ok(mut s) = c.try_borrow_mut() {
        if cov_buf.capacity() > s.cov_buf.capacity() { s.cov_buf = cov_buf; }
        if path_els.capacity() > s.path_els.capacity() { s.path_els = path_els; }
    } }).ok();
}

/// Releases all of this thread's icon stroking, dashing, mask, and convex scratch buffers on idle rest.
pub fn shrink_idle_scratch() {
    ICON_SCRATCH
        .try_with(|cell| {
            if let Ok(mut s) = cell.try_borrow_mut() {
                *s = IconStrokeScratch::default();
            }
        })
        .ok();
}

#[cfg(test)]
pub fn scratch_retained_bytes() -> usize {
    use super::convex::cap_bytes;
    ICON_SCRATCH.with(|cell| {
        let s = cell.borrow();
        cap_bytes(&s.els) + cap_bytes(&s.mask) + cap_bytes(&s.cov_buf) + cap_bytes(&s.path_els) + s.convex.retained_bytes()
    })
}

#[cfg(test)]
pub fn scratch_snapshot() -> Vec<(usize, usize)> {
    use super::convex::push_vec_snap;
    ICON_SCRATCH.with(|cell| {
        let s = cell.borrow();
        let mut out = Vec::with_capacity(32);
        push_vec_snap(&s.els, &mut out);
        push_vec_snap(&s.mask, &mut out);
        push_vec_snap(&s.cov_buf, &mut out);
        push_vec_snap(&s.path_els, &mut out);
        s.convex.push_snapshot(&mut out);
        out
    })
}

/// An icon element as Chromium hands it to Skia: a path, or a shape Blink draws as itself.
pub enum Shape<'a> {
    /// Skia's elements, conics and all.
    Path(&'a [El]),
    /// `<circle>`, `<ellipse>`: centre and radii, in user units.
    Oval { center: Point, radii: Point },
    /// `<rect>` with corners rounded `r`, in user units.
    Rounded { lo: Point, hi: Point, r: f32 },
}

/// How a stroke is drawn: its width in user units, caps, joins, miter limit and optional dash.
pub struct Pen {
    pub width: f32,
    pub cap: Cap,
    pub join: Join,
    pub miter_limit: f32,
    pub dash: Option<super::dash::StrokeDashSpec>,
}

/// The op Chromium draws one element's fill (no `pen`) or stroke with, in device pixels.
pub enum Op {
    /// A stroke at most a device pixel wide, this wide: `super::hairline`.
    Hairline(f32),
    /// An axis-aligned rect, `[min, max]`: its ramp.
    Rect { outer: [Point; 2], inner: Option<[Point; 2]> },
    /// A rect stroked `2 hw` wide with mitred corners (`AAStrokeRectOp`): the stroke's outer
    /// and inner rects (none where the stroke fills it), each with a pixel-wide ramp that the
    /// stroke's own coverage tops (less than full for a stroke under a pixel).
    StrokeRect { outside: [Point; 2], inside: Option<[Point; 2]>, hw: f32 },
    /// A turned straight stroke's outline: the ramp to its nearest edge.
    Quad([Point; 4]),
    /// A round rect's ramp, less a hole's for a stroke.
    Round { outer: Round, inner: Option<Round> },
    /// A closed convex path stroked with mitred or bevelled joins: Ganesh's convex tessellator
    /// (`super::convex`).
    ConvexStroke,
    /// Skia's stroker and analytic scan converter.
    Path,
}

/// A round rect in device pixels: `[min, max]` and its corners' radius (half its short side
/// for a circle or a capsule).
#[derive(Clone, Copy)]
pub struct Round {
    lo: Point,
    hi: Point,
    r: f32,
}

/// The op for `shape` under `ctm`: filled with no `pen`, else stroked with it.
pub fn op(shape: &Shape<'_>, ctm: Transform, pen: Option<&Pen>) -> Op {
    if pen.is_some_and(|p| p.dash.is_some()) {
        return Op::Path;
    }
    let scale = (ctm.xx * ctm.yy - ctm.xy * ctm.yx).abs().sqrt();
    let upright = ctm.xy == 0.0 && ctm.yx == 0.0 && ctm.xx.abs() == ctm.yy.abs();
    let hw = pen.map_or(0.0, |p| p.width * scale * 0.5);
    match shape {
        Shape::Oval { center, radii } => {
            if !upright || radii.x != radii.y {
                // An ellipse goes to Ganesh's path renderers as the oval path it is.
                return match pen {
                    Some(p) if linearizes(p, scale, ctm) => Op::ConvexStroke,
                    _ => thin(pen, scale),
                };
            }
            let c = ctm.transform_point(*center);
            let r = radii.x * scale;
            ring(Round { lo: Point::new(c.x - r, c.y - r), hi: Point::new(c.x + r, c.y + r), r }, pen.map(|_| hw))
        }
        Shape::Rounded { lo, hi, r } => {
            if !upright {
                return thin(pen, scale);
            }
            let (a, b) = (ctm.transform_point(*lo), ctm.transform_point(*hi));
            let (lo, hi) = (Point::new(a.x.min(b.x), a.y.min(b.y)), Point::new(a.x.max(b.x), a.y.max(b.y)));
            // Blink draws a `<rect>` as the rect it is, however its float sides add up.
            if *r == 0.0 {
                return rect(&[lo, hi], pen, hw, scale);
            }
            ring(Round { lo, hi, r: r * scale }, pen.map(|_| hw))
        }
        Shape::Path(path) => {
            if let Some(r) = rect_corners(path, ctm) {
                return rect(&r, pen, hw, scale);
            }
            match (pen, path) {
                // `AALinearizingConvexPathRenderer` takes these, a device pixel wide to twenty.
                (Some(p), _) if linearizes(p, scale, ctm) && super::convex::closed_convex(path) => Op::ConvexStroke,
                (Some(p), [El::Move(a), El::Line(b)]) => line(at(ctm, *a), at(ctm, *b), p.cap, hw, upright)
                    .unwrap_or_else(|| thin(pen, scale)),
                _ => thin(pen, scale),
            }
        }
    }
}

/// Whether `AALinearizingConvexPathRenderer` takes a closed convex path stroked with `pen`:
/// mitred or bevelled, a device pixel wide to twenty, under a similarity.
fn linearizes(pen: &Pen, scale: f32, ctm: Transform) -> bool {
    // Ganesh's hairline renderer comes first in its chain and takes a stroke a pixel wide.
    pen.join != Join::Round && pen.width * scale > 1.0 + 1.0 / 256.0 && pen.width * scale <= 20.0 && is_similarity(ctm)
}

/// Passes Skia's elements for `shape` to `f` without heap allocation.
fn with_elements<R>(shape: &Shape<'_>, f: impl FnOnce(&[El]) -> R) -> R {
    match shape {
        Shape::Path(path) => f(path),
        Shape::Oval { center, radii } => {
            let oval = super::convex::oval(V::new(center.x, center.y), V::new(radii.x, radii.y));
            f(&oval)
        }
        Shape::Rounded { .. } => f(&[]),
    }
}

/// Rasterizes a hairline stroke using the thread-local convex scratch pool, writing only the
/// returned half-open rectangle `[x0, y0, x1, y1]` in `out`.
pub fn render_hairline(shape: &Shape<'_>, ctm: Transform, width: f32, origin: [f32; 2], px: u32, out: &mut [u8]) -> Option<[u32; 4]> {
    with_elements(shape, |els| {
        with_scratch(|scratch| super::convex::hairline(els, ctm, width, origin, px, out, &mut scratch.convex))
    })
}

/// Rasterizes a closed convex stroke using the thread-local convex scratch pool, falling back to
/// AAA when Ganesh declines the stroke. Writes only the returned half-open rectangle in `out`.
pub fn render_convex_stroke(
    shape: &Shape<'_>,
    pen: &Pen,
    fill: Fill,
    ctm: Transform,
    origin: Point,
    px: u32,
    out: &mut [u8],
) -> Option<[u32; 4]> {
    with_scratch(|scratch| {
        let placed = Transform { x: ctm.x + origin.x, y: ctm.y + origin.y, ..ctm };
        let stroked = with_elements(shape, |els| {
            super::convex::stroke_with_scratch(
                els, placed, pen.width, pen.join, pen.miter_limit, [origin.x, origin.y], px, out, &mut scratch.convex,
            )
        });
        match stroked {
            Some(rect) => rect,
            None => render_aaa_with_scratch(shape, Some(pen), fill, ctm, origin, px, out, scratch),
        }
    })
}

/// Whether `ctm` keeps shapes' angles and proportions (`SkMatrix::isSimilarity`).
fn is_similarity(ctm: Transform) -> bool {
    let (a, b, c, d) = (ctm.xx, ctm.xy, ctm.yx, ctm.yy);
    (a * a + b * b - (c * c + d * d)).abs() <= 1.0 / 4096.0 && (a * c + b * d).abs() <= 1.0 / 4096.0
}

/// A rect's op: filled, or stroked with mitred corners (`2 hw` wide).
fn rect(r: &[Point; 2], pen: Option<&Pen>, hw: f32, scale: f32) -> Op {
    match pen {
        None => Op::Rect { outer: *r, inner: None },
        Some(p) if p.join == Join::Miter => {
            let hollow = r[1].x - r[0].x > 2.0 * hw && r[1].y - r[0].y > 2.0 * hw;
            Op::StrokeRect { outside: grow(*r, hw), inside: hollow.then(|| grow(*r, -hw)), hw }
        }
        Some(_) => thin(pen, scale),
    }
}

/// A path's op once nothing simpler takes it: a hairline for a stroke a device pixel wide or
/// less, else Skia's scan converter.
fn thin(pen: Option<&Pen>, scale: f32) -> Op {
    match pen {
        Some(p) if p.width * scale <= 1.0 + 1.0 / 256.0 => Op::Hairline(p.width * scale),
        _ => Op::Path,
    }
}

/// A round rect filled (no `hw`) or stroked `2 hw` wide.
fn ring(shape: Round, hw: Option<f32>) -> Op {
    let Some(hw) = hw else { return Op::Round { outer: shape, inner: None } };
    let outer = Round { lo: Point::new(shape.lo.x - hw, shape.lo.y - hw), hi: Point::new(shape.hi.x + hw, shape.hi.y + hw), r: shape.r + hw };
    let inner = Round { lo: Point::new(shape.lo.x + hw, shape.lo.y + hw), hi: Point::new(shape.hi.x - hw, shape.hi.y - hw), r: (shape.r - hw).max(0.0) };
    let hollow = inner.hi.x > inner.lo.x && inner.hi.y > inner.lo.y;
    Op::Round { outer, inner: hollow.then_some(inner) }
}

/// A straight stroke from `a` to `b` (device pixels) `2 hw` wide, as Ganesh simplifies it: a
/// point with round caps is a circle and with square ones a square; an axis-aligned line is a
/// filled rect (a capsule with round caps); a turned one stroked butt or square is its quad.
/// Ganesh simplifies the line before it looks at the width, so a line a pixel wide is one of these
/// too; only one under a pixel is left to its hairline renderer.
fn line(a: Point, b: Point, cap: Cap, hw: f32, upright: bool) -> Option<Op> {
    let (ext, thin) = (if cap == Cap::Butt { 0.0 } else { hw }, hw * 2.0 < 1.0 - 1.0 / 256.0);
    let (lo, hi) = (Point::new(a.x.min(b.x), a.y.min(b.y)), Point::new(a.x.max(b.x), a.y.max(b.y)));
    if upright && (a.x == b.x || a.y == b.y) {
        let (ox, oy) = if a.y == b.y && a.x != b.x { (ext, hw) } else if a.x == b.x && a.y != b.y { (hw, ext) } else { (ext, ext) };
        let (lo, hi) = (Point::new(lo.x - ox, lo.y - oy), Point::new(hi.x + ox, hi.y + oy));
        return match cap {
            _ if hi.x <= lo.x || hi.y <= lo.y => None,
            Cap::Round => Some(Op::Round { outer: Round { lo, hi, r: hw }, inner: None }),
            _ if thin => None,
            _ => Some(Op::Rect { outer: [lo, hi], inner: None }),
        };
    }
    let len = (b.x - a.x).hypot(b.y - a.y);
    if cap == Cap::Round || thin || len < 1e-6 {
        return None;
    }
    let (ux, uy) = ((b.x - a.x) / len, (b.y - a.y) / len);
    let (a, b) = (Point::new(a.x - ux * ext, a.y - uy * ext), Point::new(b.x + ux * ext, b.y + uy * ext));
    let (nx, ny) = (-uy * hw, ux * hw);
    Some(Op::Quad([Point::new(a.x + nx, a.y + ny), Point::new(b.x + nx, b.y + ny), Point::new(b.x - nx, b.y - ny), Point::new(a.x - nx, a.y - ny)]))
}

impl Op {
    /// Covers `out` (`px` × `px`) with an op that needs no path, writing only the returned
    /// half-open rectangle `[x0, y0, x1, y1]` (clamped to `0..px`) and leaving pixels outside it
    /// untouched.
    pub fn render(&self, px: u32, out: &mut [u8]) -> Option<[u32; 4]> {
        let n = px as usize;
        if n == 0 || out.len() < n.checked_mul(n)? {
            return None;
        }
        let quad_eq = match self {
            Op::Quad(quad) => quad_edges(quad),
            _ => None,
        };
        let rect = match self {
            Op::Rect { outer, .. } => clamp_rect(outer[0].x, outer[0].y, outer[1].x, outer[1].y, 0.5, px),
            Op::StrokeRect { outside, hw, .. } => clamp_rect(outside[0].x, outside[0].y, outside[1].x, outside[1].y, 1.0 - hw.min(0.5), px),
            Op::Quad(quad) if quad_eq.is_some() => {
                let (lo, hi) = bounds(quad);
                // Every verified corner has `sin(theta) >= 0.9`, so `ramp > 0` stays within 1 px.
                clamp_rect(lo.x, lo.y, hi.x, hi.y, 1.0, px)
            }
            Op::Quad(_) => Some([0, 0, px, px]),
            Op::Round { outer, .. } => clamp_rect(outer.lo.x, outer.lo.y, outer.hi.x, outer.hi.y, 0.5, px),
            Op::Hairline(_) | Op::Path | Op::ConvexStroke => None,
        }?;
        let [x0, y0, x1, y1] = rect.map(|v| v as usize);
        let stroke_params = match self {
            Op::StrokeRect { hw, .. } => {
                let inset = hw.min(0.5);
                let full = if inset < 0.5 { 2.0 * inset / (inset + 0.5) } else { 1.0 };
                Some((inset, full, 1.0 - inset))
            }
            _ => None,
        };
        for y in y0..y1 {
            let row = y * n;
            let qy = y as f32 + 0.5;
            for x in x0..x1 {
                let q = Point::new(x as f32 + 0.5, qy);
                let c = match self {
                    Op::Rect { outer, inner } => ramp(inside_rect(outer, q)) - inner.as_ref().map_or(0.0, |r| ramp(inside_rect(r, q))),
                    Op::StrokeRect { outside, inside, .. } => {
                        let (inset, full, outset) = stroke_params.unwrap_or((0.5, 1.0, 0.5));
                        let a = (inside_rect(outside, q) + outset).clamp(0.0, 1.0);
                        let b = inside.as_ref().map_or(1.0, |r| {
                            // A hole under two AA outsets across collapses its innermost rect
                            // to its centre on that axis, and Ganesh lerps the inner corners'
                            // coverage back toward the stroke's by how far the edges crossed.
                            let half = [(r[1].x - r[0].x) * 0.5, (r[1].y - r[0].y) * 0.5];
                            let backset = (1.0 - half[0].min(half[1]) / outset).max(0.0);
                            if backset == 0.0 {
                                return (outset - inside_rect(r, q)).clamp(0.0, 1.0);
                            }
                            let ix = ((q.x - r[0].x).min(r[1].x - q.x) + inset) / (inset + half[0].min(outset));
                            let iy = ((q.y - r[0].y).min(r[1].y - q.y) + inset) / (inset + half[1].min(outset));
                            1.0 - (1.0 - backset) * ix.min(iy).clamp(0.0, 1.0)
                        });
                        full * a.min(b)
                    }
                    Op::Quad(quad) => ramp(match quad_eq {
                        Some((wind, edges)) => edges.into_iter().fold(f32::MAX, |d, (a, dx, dy, len)| d.min(wind * (dx * (q.y - a.y) - dy * (q.x - a.x)) / len)),
                        None => inside_quad(quad, q),
                    }),
                    Op::Round { outer, inner } => ramp(outer.inside(q)) * inner.map_or(1.0, |r| ramp(-r.inside(q))),
                    Op::Hairline(_) | Op::Path | Op::ConvexStroke => 0.0,
                };
                out[row + x] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        Some(rect)
    }
}

fn clamp_rect(min_x: f32, min_y: f32, max_x: f32, max_y: f32, pad: f32, px: u32) -> Option<[u32; 4]> {
    if px == 0 { return None; }
    if min_x.is_nan() || min_y.is_nan() || max_x.is_nan() || max_y.is_nan() || pad.is_nan() { return Some([0, 0, px, px]); }
    let limit = px as f64;
    let pad = pad as f64;
    let x0 = (min_x as f64 - pad).floor().clamp(0.0, limit) as u32;
    let y0 = (min_y as f64 - pad).floor().clamp(0.0, limit) as u32;
    let x1 = (max_x as f64 + pad).ceil().clamp(0.0, limit) as u32;
    let y1 = (max_y as f64 + pad).ceil().clamp(0.0, limit) as u32;
    (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
}

impl Round {
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn parts(self) -> (Point, Point, f32) {
        (self.lo, self.hi, self.r)
    }

    /// How far `q` is inside the round rect's edge (negative outside).
    fn inside(&self, q: Point) -> f32 {
        let (cx, cy) = ((self.lo.x + self.hi.x) * 0.5, (self.lo.y + self.hi.y) * 0.5);
        let r = self.r.min((self.hi.x - self.lo.x) * 0.5).min((self.hi.y - self.lo.y) * 0.5);
        let dx = (q.x - cx).abs() - ((self.hi.x - self.lo.x) * 0.5 - r);
        let dy = (q.y - cy).abs() - ((self.hi.y - self.lo.y) * 0.5 - r);
        r - (dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0))
    }
}

fn ramp(inside: f32) -> f32 {
    (0.5 + inside).clamp(0.0, 1.0)
}

fn grow([lo, hi]: [Point; 2], by: f32) -> [Point; 2] {
    [Point::new(lo.x - by, lo.y - by), Point::new(hi.x + by, hi.y + by)]
}

/// How far `q` is inside the rect's nearest edge (negative outside).
fn inside_rect([lo, hi]: &[Point; 2], q: Point) -> f32 {
    (q.x - lo.x).min(hi.x - q.x).min(q.y - lo.y).min(hi.y - q.y)
}

/// Precomputes winding and 4 edge vectors + lengths for a well-conditioned convex quad once per op
/// (hoisting `4 × hypot` while keeping `/ len` per pixel for exact rounding). Returns `None` for
/// non-finite, zero/sub-epsilon edge, or collinear/nearly-collinear quads so callers use the full
/// canvas and scalar [`inside_quad`].
fn quad_edges(quad: &[Point; 4]) -> Option<(f32, [(Point, f32, f32, f32); 4])> {
    let (a, b, c) = (quad[0], quad[1], quad[2]);
    let cross0 = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    if quad.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) || !cross0.is_finite() || cross0 == 0.0 {
        return None;
    }
    let wind = cross0.signum();
    let edges = std::array::from_fn(|i| {
        let (p0, p1) = (quad[i], quad[(i + 1) % 4]);
        let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
        (p0, dx, dy, dx.hypot(dy))
    });
    for i in 0..4 {
        let (_, dx0, dy0, l0) = edges[i];
        let (_, dx1, dy1, l1) = edges[(i + 1) % 4];
        let (corner, prod) = (wind * (dx0 * dy1 - dy0 * dx1), l0 * l1);
        if !l0.is_finite() || l0 < 1e-6 || !corner.is_finite() || !prod.is_finite() || corner < 0.9 * prod {
            return None;
        }
    }
    Some((wind, edges))
}

/// Exact scalar signed distance inside a convex quad's nearest edge (fallback for degenerate quads).
fn inside_quad(quad: &[Point; 4], q: Point) -> f32 {
    let (a, b, c) = (quad[0], quad[1], quad[2]);
    let wind = ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)).signum();
    (0..4).fold(f32::MAX, |m, i| {
        let (a, b) = (quad[i], quad[(i + 1) % 4]);
        m.min(wind * ((b.x - a.x) * (q.y - a.y) - (b.y - a.y) * (q.x - a.x)) / (b.x - a.x).hypot(b.y - a.y).max(1e-6))
    })
}

/// Covers `out` (`px` × `px`, cleared first) with `shape` under `ctm` as Skia's analytic scan
/// converter does (`super::aaa`): stroked first, if `pen`, as Skia strokes (in user space, its
/// curves approximated for the device scale, then mapped to device pixels).
#[cfg(any(test, feature = "test-hooks"))]
pub fn render_aaa(shape: &Shape<'_>, pen: Option<&Pen>, fill: Fill, ctm: Transform, origin: Point, px: u32, out: &mut [u8]) {
    out.fill(0);
    let _dirty = render_aaa_dirty(shape, pen, fill, ctm, origin, px, out);
}

/// Like `render_aaa`, writing only the returned half-open rectangle `[x0, y0, x1, y1]` (clamped
/// to `0..px`) and leaving pixels outside it untouched.
pub fn render_aaa_dirty(
    shape: &Shape<'_>,
    pen: Option<&Pen>,
    fill: Fill,
    ctm: Transform,
    origin: Point,
    px: u32,
    out: &mut [u8],
) -> Option<[u32; 4]> {
    if !super::ctm_is_safe(ctm) {
        return None;
    }
    with_scratch(|scratch| render_aaa_with_scratch(shape, pen, fill, ctm, origin, px, out, scratch))
}

fn render_aaa_with_scratch(
    shape: &Shape<'_>,
    pen: Option<&Pen>,
    fill: Fill,
    ctm: Transform,
    origin: Point,
    px: u32,
    out: &mut [u8],
    scratch: &mut IconStrokeScratch,
) -> Option<[u32; 4]> {
    let shape_in = shape;
    let res = compute_resolution_scale(&ctm);
    if !res.is_finite() || res <= 0.0 || res > 256.0 {
        return None;
    }
    let IconStrokeScratch { builder, user, dashed, stroked, stroker, dash, els, mask, convex, .. } = scratch;
    // Keep conics for undashed strokes (Skia strokes conics directly), but flatten conics into
    // accurate quads when dashing because contour dashing measures conics as hull quads.
    let keep_conics = pen.is_none_or(|p| p.dash.is_none());
    if !build_skia_path(shape, 0.25 / res, keep_conics, builder, user) {
        return None;
    }
    if pen.is_some_and(|p| !stroke_bounds_in_range(user.bounds(), ctm, p, res, px)) {
        return None;
    }
    let outline: &mut PathBuf = match pen {
        Some(p) => {
            let stroke = Stroke {
                width: p.width,
                miter_limit: p.miter_limit,
                cap: p.cap,
                join: p.join,
            };
            let src = match &p.dash {
                Some(spec) => match super::dash::apply_dash_into(user, spec, p.cap, res, dash, dashed) {
                    DashResult::Empty => return None,
                    DashResult::Solid => &*user,
                    DashResult::Dashed => &*dashed,
                },
                None => &*user,
            };
            if !stroker.stroke_into(src, &stroke, res, stroked) {
                return None;
            }
            stroked
        }
        None => user,
    };
    // Filled (a stroke's outline, once it's applied), a convex path whose winding Skia knows
    // takes Ganesh's convex fill; one with no area, nothing.
    match (pen, shape_in) {
        (None, Shape::Oval { center, radii }) => {
            els.clear();
            els.extend(super::convex::oval(V::new(center.x, center.y), V::new(radii.x, radii.y)));
        }
        _ => elements_of_into(outline, els),
    }
    if let Some(dir) = super::convex::direction(els).filter(|&d| d != 0) {
        let placed = Transform { x: ctm.x + origin.x, y: ctm.y + origin.y, ..ctm };
        return super::convex::fill_with_scratch(els, placed, dir, [origin.x, origin.y], px, out, convex);
    }
    let rule = match (pen, fill) {
        (None, Fill::EvenOdd) => super::aaa::Rule::EvenOdd,
        _ => super::aaa::Rule::NonZero,
    };
    // As Ganesh's small-path renderer does it: into a mask of its own, the transform's whole
    // pixels taken out and the path's bounds a pixel in from the mask's corner. Where the path
    // ends up on the device doesn't change how its floats round.
    let (fx, fy) = (ctm.x - ctm.x.floor(), ctm.y - ctm.y.floor());
    let frac = Transform::new(ctm.xx, ctm.xy, ctm.yx, ctm.yy, fx, fy);
    let (l, t, r, btm) = map_rect_bounds(outline.bounds(), frac)?;
    let (cx0, cy0) = (ctm.x.floor(), ctm.y.floor());
    let limit = px as f32 + 2.0;
    if cx0 + r < -2.0 || cx0 + l > limit || cy0 + btm < -2.0 || cy0 + t > limit {
        return None;
    }
    let (dx, dy) = (l.floor(), t.floor());
    let (span_w, span_h) = (r.ceil() - dx, btm.ceil() - dy);
    let max_dim = (px as usize).saturating_mul(4).clamp(256, 2048);
    let max_span = (max_dim - 2) as f32;
    if !(span_w.is_finite() && span_h.is_finite())
        || span_w < 0.0
        || span_h < 0.0
        || span_w > max_span
        || span_h > max_span
    {
        return None;
    }
    let (w, h) = (span_w as usize + 2, span_h as usize + 2);
    if w > max_dim || h > max_dim || w.saturating_mul(h) > 1024 * 1024 {
        return None;
    }
    let pad = 1.0;
    if !outline.transform_in_place(frac.then_translate(pad - dx, pad - dy)) {
        return None;
    }
    let mask_len = w * h;
    mask.resize(mask_len, 0);
    let mask = &mut mask[..mask_len];
    super::aaa::fill(outline, rule, w, h, mask);
    let (ox, oy) = ((ctm.x.floor() + dx - pad) as i64, (ctm.y.floor() + dy - pad) as i64);
    let n = px as i64;
    let x0 = ox.max(0);
    let y0 = oy.max(0);
    let x1 = (ox + w as i64).min(n);
    let y1 = (oy + h as i64).min(n);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let (ux0, uy0, ux1, uy1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
    let stride = px as usize;
    let src_x0 = (x0 - ox) as usize;
    let row_len = ux1 - ux0;
    for y in uy0..uy1 {
        let sy = (y as i64 - oy) as usize;
        let src = sy * w + src_x0;
        let dst = y * stride + ux0;
        out[dst..dst + row_len].copy_from_slice(&mask[src..src + row_len]);
    }
    Some([ux0 as u32, uy0 as u32, ux1 as u32, uy1 as u32])
}

/// Maps `b`'s four corners through `ts`, returning `None` if any transformed coordinate is non-finite.
fn map_rect_bounds(b: Rect, ts: Transform) -> Option<(f32, f32, f32, f32)> {
    let mut corners = [
        Point::new(b.left(), b.top()),
        Point::new(b.right(), b.top()),
        Point::new(b.left(), b.bottom()),
        Point::new(b.right(), b.bottom()),
    ];
    transform_map_points(ts, &mut corners);
    if corners.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return None;
    }
    let (l, t) = corners.iter().fold((f32::MAX, f32::MAX), |(l, t), p| (l.min(p.x), t.min(p.y)));
    let (r, btm) = corners.iter().fold((f32::MIN, f32::MIN), |(r, b), p| (r.max(p.x), b.max(p.y)));
    Some((l, t, r, btm))
}

/// Rejects stroked paths whose device-space control-point box is non-finite, vastly larger than
/// any icon raster mask (`MAX_STROKE_DEV_SPAN`), or outside the `px × px` canvas even after
/// outsetting for stroke width, caps, and miter joins. Runs before `dash::apply_dash_into` and
/// `PathStroker::stroke_into` so hostile off-canvas or extreme-coordinate curves cannot stall
/// rasterization.
fn stroke_bounds_in_range(b: Rect, ts: Transform, pen: &Pen, res: f32, px: u32) -> bool {
    const MAX_STROKE_DEV_SPAN: f32 = 65_536.0;
    let Some((l, t, r, btm)) = map_rect_bounds(b, ts) else {
        return false;
    };
    let (span_w, span_h) = (r - l, btm - t);
    if !(span_w.is_finite() && span_h.is_finite())
        || span_w > MAX_STROKE_DEV_SPAN
        || span_h > MAX_STROKE_DEV_SPAN
    {
        return false;
    }
    let margin = if pen.join == Join::Miter && !pen.miter_limit.is_finite() {
        f32::INFINITY
    } else {
        let miter = if pen.join == Join::Miter { pen.miter_limit.max(1.0) } else { 1.0 };
        pen.width.max(0.0) * 0.5 * miter.max(std::f32::consts::SQRT_2) * res + 2.0
    };
    let limit = px as f32 + 2.0;
    !margin.is_finite()
        || (r + margin >= -2.0 && l - margin <= limit && btm + margin >= -2.0 && t - margin <= limit)
}

/// Writes `path`'s elements into reusable `out`.
fn elements_of_into(path: &PathBuf, out: &mut Vec<El>) {
    out.clear();
    let p = |q: Point| V::new(q.x, q.y);
    out.extend(path.segments().map(|s| match s {
        Segment::MoveTo(a) => El::Move(p(a)),
        Segment::LineTo(a) => El::Line(p(a)),
        Segment::QuadTo(a, b) => El::Quad(p(a), p(b)),
        Segment::CubicTo(a, b, c) => El::Cubic(p(a), p(b), p(c)),
        Segment::ConicTo(a, b, w) => El::Conic(p(a), p(b), w),
        Segment::Close => El::Close,
    }));
}

fn at(ctm: Transform, p: V) -> Point {
    ctm.transform_point(Point::new(p.x, p.y))
}

/// Builds `shape` into `out` using reusable `b`, cutting conics into quads `tolerance` user
/// units from them at most: an oval as `SkPath::addOval` builds it (four conics), a round rect
/// as `addRRect` does.
fn build_skia_path(
    shape: &Shape<'_>,
    tolerance: f32,
    keep_conics: bool,
    b: &mut PathBuilder,
    out: &mut PathBuf,
) -> bool {
    b.clear();
    b.set_conic_tolerance(tolerance);
    b.set_keep_conics(false);
    match shape {
        Shape::Path(path) => {
            // Conics stay conics for Skia's stroker unless dashing needs quad-flattened arcs.
            b.set_keep_conics(keep_conics);
            for el in path.iter() {
                match *el {
                    El::Move(p) => b.move_to(p.x, p.y),
                    El::Line(p) => b.line_to(p.x, p.y),
                    El::Quad(c, p) => b.quad_to(c.x, c.y, p.x, p.y),
                    El::Cubic(c1, c2, p) => b.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y),
                    El::Conic(c, p, w) => b.conic_to(c.x, c.y, p.x, p.y, w),
                    El::Close => b.close(),
                }
            }
        }
        Shape::Oval { center, radii } => {
            let Some(rect) = Rect::from_ltrb(
                center.x - radii.x,
                center.y - radii.y,
                center.x + radii.x,
                center.y + radii.y,
            ) else {
                out.clear();
                return false;
            };
            b.push_oval(rect);
        }
        Shape::Rounded { lo, hi, r } => b.push_round_rect(*lo, *hi, *r),
    }
    b.finish_into(out)
}

/// The rectangle `path` is under `ctm`, in device pixels `[min, max]`, if Chromium draws it as one:
/// one closed subpath of three or four axis-aligned lines round a box, under a transform that
/// keeps it axis-aligned (`SkPath::isRect`, which Ganesh draws with its rect ops).
fn rect_corners(path: &[El], ctm: Transform) -> Option<[Point; 2]> {
    if ctm.xy != 0.0 || ctm.yx != 0.0 {
        return None;
    }
    let [El::Move(start), lines @ .., El::Close] = path else { return None };
    if lines.len() > 4 {
        return None;
    }
    let mut pts = [*start; 5];
    let mut len = 1usize;
    for cmd in lines {
        let El::Line(p) = cmd else { return None };
        pts[len] = *p;
        len += 1;
    }
    if len == 5 && pts[4] == pts[0] {
        len = 4;
    }
    if len != 4 {
        return None;
    }
    // Each side vertical (`Some(true)`) or horizontal, and the four alternating.
    let axis: [Option<bool>; 4] = std::array::from_fn(|i| {
        let (a, b) = (pts[i], pts[(i + 1) % 4]);
        match (a.x == b.x, a.y == b.y) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    });
    if !(axis.iter().all(Option::is_some) && (0..4).all(|i| axis[i] != axis[(i + 1) % 4])) {
        return None;
    }
    let d: [Point; 4] = std::array::from_fn(|i| at(ctm, pts[i]));
    let (lo, hi) = bounds(&d);
    Some([lo, hi])
}

fn bounds(pts: &[Point]) -> (Point, Point) {
    pts.iter().fold((Point::new(f32::MAX, f32::MAX), Point::new(f32::MIN, f32::MIN)), |(lo, hi), p| {
        (Point::new(lo.x.min(p.x), lo.y.min(p.y)), Point::new(hi.x.max(p.x), hi.y.max(p.y)))
    })
}

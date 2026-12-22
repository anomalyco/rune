//! The paths Chromium's GPU raster (Skia's Ganesh) draws with its own geometry rather than by
//! scan converting a mask, ported step for step: closed convex strokes (`tess`, the convex
//! tessellator), convex fills (`fill`) and hairlines (`hair`), each a mesh of triangles the GPU
//! shades (`raster`). Skia's paths keep conics, so these take Skia's path elements, not `Command`.

mod fill;
mod geom;
mod hair;
mod raster;
mod tess;

#[cfg(any(test, feature = "test-hooks"))]
pub use fill::fill;
pub use geom::V;
use geom::nearly_zero;
#[cfg(any(test, feature = "test-hooks"))]
pub use hair::mesh as hairline_mesh;
pub use hair::render as hairline;
#[cfg(any(test, feature = "test-hooks"))]
pub use raster::{fill_quad_edges, fill_triangles};
#[cfg(any(test, feature = "test-hooks"))]
pub use tess::{Mesh, stroke};
use rune_svg::{Join, Transform};

/// Reusable thread-local scratch buffers for convex path fills, hairlines, and stroke meshes.
#[derive(Default)]
pub struct ConvexScratch {
    acc_f32: Vec<f32>,
    snapped: Vec<Option<[i64; 2]>>,
    edge_mesh: fill::EdgeMesh,
    fill_segs: Vec<fill::Segment>,
    hair_pts: Vec<[f32; 2]>,
    hair_attr: Vec<(hair::Kind, [f32; 3])>,
    hair_indices: Vec<usize>,
    hair_lines: Vec<V>,
    hair_quads: Vec<V>,
    hair_conics: Vec<hair::Conic>,
    tess_mesh: tess::Mesh,
    tess_work: tess::TessScratch,
    quad_scratch: Vec<V>,
}

impl ConvexScratch {
    /// Clears transient scratch buffers and shrinks any buffer above `max_cap`.
    /// `acc_f32` stays all-zero between normal calls (each rasterization zeroes its own dirty
    /// AABB on exit), so it is only cleared on unwind (`reset_acc`) or when shrunk.
    pub fn clear_and_shrink(&mut self, max_cap: usize, reset_acc: bool) {
        if reset_acc || self.acc_f32.capacity() > max_cap {
            self.acc_f32.clear();
            if self.acc_f32.capacity() > max_cap {
                self.acc_f32.shrink_to(max_cap / 4);
            }
        }
        shrink_vec(&mut self.snapped, max_cap);
        shrink_vec(&mut self.edge_mesh.verts, max_cap);
        shrink_vec(&mut self.edge_mesh.indices, max_cap);
        shrink_vec(&mut self.fill_segs, max_cap);
        shrink_vec(&mut self.hair_pts, max_cap);
        shrink_vec(&mut self.hair_attr, max_cap);
        shrink_vec(&mut self.hair_indices, max_cap);
        shrink_vec(&mut self.hair_lines, max_cap);
        shrink_vec(&mut self.hair_quads, max_cap);
        shrink_vec(&mut self.hair_conics, max_cap);
        shrink_vec(&mut self.tess_mesh.pts, max_cap);
        shrink_vec(&mut self.tess_mesh.coverage, max_cap);
        shrink_vec(&mut self.tess_mesh.indices, max_cap);
        self.tess_work.clear_and_shrink(max_cap);
        shrink_vec(&mut self.quad_scratch, max_cap);
    }

    #[cfg(test)]
    pub fn retained_bytes(&self) -> usize {
        cap_bytes(&self.acc_f32)
            + cap_bytes(&self.snapped)
            + cap_bytes(&self.edge_mesh.verts)
            + cap_bytes(&self.edge_mesh.indices)
            + cap_bytes(&self.fill_segs)
            + cap_bytes(&self.hair_pts)
            + cap_bytes(&self.hair_attr)
            + cap_bytes(&self.hair_indices)
            + cap_bytes(&self.hair_lines)
            + cap_bytes(&self.hair_quads)
            + cap_bytes(&self.hair_conics)
            + cap_bytes(&self.tess_mesh.pts)
            + cap_bytes(&self.tess_mesh.coverage)
            + cap_bytes(&self.tess_mesh.indices)
            + self.tess_work.retained_bytes()
            + cap_bytes(&self.quad_scratch)
    }

    #[cfg(test)]
    pub fn push_snapshot(&self, out: &mut Vec<(usize, usize)>) {
        push_vec_snap(&self.acc_f32, out);
        push_vec_snap(&self.snapped, out);
        push_vec_snap(&self.edge_mesh.verts, out);
        push_vec_snap(&self.edge_mesh.indices, out);
        push_vec_snap(&self.fill_segs, out);
        push_vec_snap(&self.hair_pts, out);
        push_vec_snap(&self.hair_attr, out);
        push_vec_snap(&self.hair_indices, out);
        push_vec_snap(&self.hair_lines, out);
        push_vec_snap(&self.hair_quads, out);
        push_vec_snap(&self.hair_conics, out);
        push_vec_snap(&self.tess_mesh.pts, out);
        push_vec_snap(&self.tess_mesh.coverage, out);
        push_vec_snap(&self.tess_mesh.indices, out);
        self.tess_work.push_snapshot(out);
        push_vec_snap(&self.quad_scratch, out);
    }
}

pub fn shrink_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap {
        v.shrink_to(max_cap / 4);
    }
}

#[cfg(test)]
pub fn cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity() * std::mem::size_of::<T>()
}

#[cfg(test)]
pub fn push_vec_snap<T>(v: &Vec<T>, out: &mut Vec<(usize, usize)>) {
    out.push((v.as_ptr() as usize, v.capacity()));
}

/// Fills a convex `path` (winding `dir`) into `out` reusing `scratch`, returning the written
/// half-open dirty rectangle `[x0, y0, x1, y1]`.
pub fn fill_with_scratch(
    path: &[El],
    ctm: Transform,
    dir: i32,
    origin: [f32; 2],
    px: u32,
    out: &mut [u8],
    scratch: &mut ConvexScratch,
) -> Option<[u32; 4]> {
    let ConvexScratch { acc_f32, snapped, edge_mesh, fill_segs, quad_scratch, .. } = scratch;
    if fill::fill_into(path, ctm, dir, fill_segs, quad_scratch, edge_mesh) {
        raster::fill_quad_edges_with_scratch(edge_mesh, origin, px, out, acc_f32, snapped)
    } else {
        None
    }
}

/// Tessellates and rasterizes a closed convex stroke reusing `scratch`. Returns `None` when
/// Ganesh declines the stroke (caller falls back to AAA), or `Some(dirty_rect)` when handled.
pub fn stroke_with_scratch(
    path: &[El],
    ctm: Transform,
    width: f32,
    join: Join,
    miter_limit: f32,
    origin: [f32; 2],
    px: u32,
    out: &mut [u8],
    scratch: &mut ConvexScratch,
) -> Option<Option<[u32; 4]>> {
    let ConvexScratch { acc_f32, snapped, tess_mesh, tess_work, quad_scratch, .. } = scratch;
    if tess::stroke_into(path, ctm, width, join, miter_limit, tess_work, quad_scratch, tess_mesh) {
        Some(raster::fill_triangles_with_scratch(tess_mesh, origin, px, out, acc_f32, snapped))
    } else {
        None
    }
}

/// A path element as Skia keeps it, conics and all, in user units.
#[derive(Clone, Copy, PartialEq)]
pub enum El {
    Move(V),
    Line(V),
    Quad(V, V),
    Cubic(V, V, V),
    Conic(V, V, f32),
    Close,
}

/// Stack-allocated points appended by a single [`El`] (at most three, for a cubic).
#[derive(Clone, Copy)]
struct ElPoints {
    pts: [V; 3],
    len: u8,
}

impl ElPoints {
    fn as_slice(&self) -> &[V] {
        &self.pts[..self.len as usize]
    }
}

impl IntoIterator for ElPoints {
    type Item = V;
    type IntoIter = std::iter::Take<std::array::IntoIter<V, 3>>;

    fn into_iter(self) -> Self::IntoIter {
        self.pts.into_iter().take(self.len as usize)
    }
}

impl El {
    /// The points it adds after the one it starts from.
    fn points(&self) -> ElPoints {
        let z = V::default();
        match *self {
            El::Move(a) | El::Line(a) => ElPoints { pts: [a, z, z], len: 1 },
            El::Quad(a, b) | El::Conic(a, b, _) => ElPoints { pts: [a, b, z], len: 2 },
            El::Cubic(a, b, c) => ElPoints { pts: [a, b, c], len: 3 },
            El::Close => ElPoints { pts: [z, z, z], len: 0 },
        }
    }
}

/// An oval as `SkPath::addOval` builds it: clockwise from its right end, four quarter conics.
pub fn oval(center: V, radii: V) -> [El; 6] {
    let (l, t, r, b) = (center.x - radii.x, center.y - radii.y, center.x + radii.x, center.y + radii.y);
    let w = std::f32::consts::FRAC_1_SQRT_2;
    let (cx, cy) = (l * 0.5 + r * 0.5, t * 0.5 + b * 0.5);
    [
        El::Move(V::new(r, cy)),
        El::Conic(V::new(r, b), V::new(cx, b), w),
        El::Conic(V::new(l, b), V::new(l, cy), w),
        El::Conic(V::new(l, t), V::new(cx, t), w),
        El::Conic(V::new(r, t), V::new(r, cy), w),
        El::Close,
    ]
}

pub fn map(ctm: Transform, p: V) -> V {
    let q = ctm.transform_point(rune_svg::Point::new(p.x, p.y));
    V::new(q.x, q.y)
}

/// `SkAutoConicToQuads` at a quarter pixel: writes each quad's control and end in pairs into `out`.
pub fn conic_quads_into(p: [V; 3], w: f32, out: &mut Vec<V>) {
    out.clear();
    let pt = |v: V| rune_svg::Point::new(v.x, v.y);
    let Some(q) = crate::path_stroke::geom::AutoConicToQuads::compute(pt(p[0]), pt(p[1]), pt(p[2]), w, 0.25) else {
        out.extend([p[1], p[2]]);
        return;
    };
    out.extend(q.points[1..1 + 2 * q.len as usize].iter().map(|a| V::new(a.x, a.y)));
}


/// Whether Ganesh hands a stroke of `path` to its convex tessellator: one closed contour
/// (`SkPathPriv::IsClosedSingleContour`) that Skia's convexity test passes.
pub fn closed_convex(path: &[El]) -> bool {
    let moves = path.iter().filter(|c| matches!(c, El::Move(_))).count();
    let closes = path.iter().position(|c| matches!(c, El::Close));
    moves == 1 && closes == Some(path.len() - 1) && direction(path).is_some()
}

/// `SkPathPriv::ComputeConvexity`, for a path in user units: None if it isn't convex, else its
/// winding (1 clockwise, -1 counter, 0 unknown: a line or a point).
pub fn direction(path: &[El]) -> Option<i32> {
    if concave_by_sign(path) {
        return None;
    }
    let mut state = Convexicator::default();
    let mut contours = 0;
    let mut needs_close = false;
    for cmd in path {
        let pts = match *cmd {
            El::Move(a) => {
                if contours == 1 {
                    if !state.close() {
                        return None;
                    }
                    needs_close = false;
                    contours += 1;
                } else if contours == 0 {
                    state.set_move(a);
                }
                continue;
            }
            El::Close => {
                if contours >= 2 {
                    return None;
                }
                if contours == 1 {
                    if !state.close() {
                        return None;
                    }
                    needs_close = false;
                    contours += 1;
                }
                continue;
            }
            _ => cmd.points(),
        };
        match contours {
            0 => {
                contours = 1;
                needs_close = true;
            }
            1 => {}
            _ => return None,
        }
        if !pts.into_iter().all(|q| state.add_pt(q)) {
            return None;
        }
    }
    if needs_close && !state.close() {
        return None;
    }
    (!(state.first_dir == 0 && state.reversals >= 3)).then_some(state.first_dir)
}

/// `Convexicator::IsConcaveBySign`: the direction's signs flip more than three times.
fn concave_by_sign(path: &[El]) -> bool {
    if path.iter().map(|el| el.points().as_slice().len()).sum::<usize>() <= 3 {
        return false;
    }
    let mut iter = path.iter().flat_map(El::points);
    let Some(first) = iter.next() else {
        return false;
    };
    let (mut dxes, mut dyes, mut last_sx, mut last_sy) = (0, 0, 2, 2);
    let mut cur = first;
    let mut step = |q: V| {
        let v = q - cur;
        if v.x != 0.0 || v.y != 0.0 {
            if !v.x.is_finite() || !v.y.is_finite() {
                return true;
            }
            let (sx, sy) = ((v.x < 0.0) as i32, (v.y < 0.0) as i32);
            dxes += (sx != last_sx) as i32;
            dyes += (sy != last_sy) as i32;
            if dxes > 3 || dyes > 3 {
                return true;
            }
            (last_sx, last_sy) = (sx, sy);
        }
        cur = q;
        false
    };
    iter.any(&mut step) || step(first)
}

/// `Convexicator`, for one contour: `first_dir` 1 clockwise, -1 counter, 0 unknown.
#[derive(Default)]
struct Convexicator {
    first_pt: V,
    first_vec: V,
    last_pt: V,
    last_vec: V,
    expected: Option<i32>,
    first_dir: i32,
    reversals: i32,
}

impl Convexicator {
    fn set_move(&mut self, pt: V) {
        self.first_pt = pt;
        self.last_pt = pt;
        self.expected = None;
    }

    fn add_pt(&mut self, pt: V) -> bool {
        if self.last_pt == pt {
            return true;
        }
        if self.first_pt == self.last_pt && self.expected.is_none() && self.last_vec == V::new(0.0, 0.0) {
            self.last_vec = pt - self.last_pt;
            self.first_vec = self.last_vec;
        } else if !self.add_vec(pt - self.last_pt) {
            return false;
        }
        self.last_pt = pt;
        true
    }

    fn close(&mut self) -> bool {
        let (first, vec) = (self.first_pt, self.first_vec);
        self.add_pt(first) && self.add_vec(vec)
    }

    fn add_vec(&mut self, v: V) -> bool {
        let cross = self.last_vec.cross(v);
        if !cross.is_finite() {
            return false;
        }
        if cross == 0.0 {
            if self.last_vec.dot(v) < 0.0 {
                self.last_vec = v;
                self.reversals += 1;
                return self.reversals < 3;
            }
            return true;
        }
        let dir = if cross > 0.0 { 1 } else { -1 };
        match self.expected {
            None => {
                self.expected = Some(dir);
                self.first_dir = dir;
            }
            Some(e) if e != dir => {
                self.first_dir = 0;
                return false;
            }
            Some(_) => {}
        }
        self.last_vec = v;
        true
    }
}

/// Skia's elements for SVG path data: arcs as the conics `SkPath::arcTo` makes, the rest as is.
pub fn parse(d: &str) -> Vec<El> {
    let mut out = Vec::new();
    parse_into(d, &mut out);
    out
}

/// Parses SVG path data `d` into `out`, clearing prior elements while preserving heap capacity.
pub(super) fn parse_into(d: &str, out: &mut Vec<El>) {
    out.clear();
    let mut sink = Elements(std::mem::take(out));
    let _ = rune_shape::parse_svg_path(d, &mut sink);
    *out = sink.0;
}

struct Elements(Vec<El>);

fn v(p: [f32; 2]) -> V {
    V::new(p[0], p[1])
}

impl rune_shape::SvgPathSink for Elements {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    fn move_to(&mut self, p: [f32; 2]) {
        self.0.push(El::Move(v(p)));
    }
    fn line_to(&mut self, p: [f32; 2]) {
        self.0.push(El::Line(v(p)));
    }
    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]) {
        self.0.push(El::Quad(v(c), v(p)));
    }
    fn curve_to(&mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]) {
        self.0.push(El::Cubic(v(c1), v(c2), v(p)));
    }
    fn arc_to(&mut self, from: [f32; 2], rx: f32, ry: f32, angle: f32, large: bool, sweep: bool, to: [f32; 2]) {
        arc_to(&mut self.0, v(from), rx, ry, angle, large, sweep, v(to));
    }
    fn close(&mut self) {
        self.0.push(El::Close);
    }
}

/// `SkPath::arcTo` for an SVG arc (`sweep` is SVG's sweep flag: clockwise on screen), as conics.
#[allow(clippy::too_many_arguments)]
fn arc_to(out: &mut Vec<El>, from: V, rx: f32, ry: f32, angle: f32, large: bool, sweep: bool, to: V) {
    use std::f32::consts::PI;
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    let mid = (from - to) * 0.5;
    let rotate = |deg: f32, p: V| {
        let (s, c) = rotation(deg);
        V::new(c * p.x - s * p.y, s * p.x + c * p.y)
    };
    let m = rotate(-angle, mid);
    let (sq_rx, sq_ry, sq_x, sq_y) = (rx * rx, ry * ry, m.x * m.x, m.y * m.y);
    let radii_scale = sq_x / sq_rx + sq_y / sq_ry;
    if radii_scale > 1.0 {
        let s = radii_scale.sqrt();
        rx *= s;
        ry *= s;
    }
    // setScale(1 / rx, 1 / ry), preRotate(-angle): rotated, then scaled.
    let to_unit = |p: V| {
        let r = rotate(-angle, p);
        V::new(r.x * (1.0 / rx), r.y * (1.0 / ry))
    };
    let (mut u0, mut u1) = (to_unit(from), to_unit(to));
    let mut delta = u1 - u0;
    let d = delta.x * delta.x + delta.y * delta.y;
    let mut scale = (1.0 / d - 0.25).max(0.0).sqrt();
    if !sweep != large {
        scale = -scale;
    }
    delta = delta * scale;
    let mut center = (u0 + u1) * 0.5;
    center = V::new(center.x - delta.y, center.y + delta.x);
    u0 = u0 - center;
    u1 = u1 - center;
    let (theta1, theta2) = (u0.y.atan2(u0.x), u1.y.atan2(u1.x));
    let mut arc = theta2 - theta1;
    if arc < 0.0 && sweep {
        arc += PI * 2.0;
    } else if arc > 0.0 && !sweep {
        arc -= PI * 2.0;
    }
    if arc.abs() < PI / (1000.0 * 1000.0) {
        out.push(El::Line(to));
        return;
    }
    // setRotate(angle), preScale(rx, ry): scaled, then rotated.
    let from_unit = |p: V| rotate(angle, V::new(p.x * rx, p.y * ry));
    let segments = (arc / (2.0 * PI / 3.0)).abs().ceil() as i32;
    let width = arc / segments as f32;
    let t = (0.5 * width).tan();
    if !t.is_finite() {
        return;
    }
    let w = (0.5 + width.cos() * 0.5).sqrt();
    let is_int = |s: f32| s == s.floor();
    let integers = nearly_zero(PI / 2.0 - width.abs()) && is_int(rx) && is_int(ry) && is_int(to.x) && is_int(to.y);
    let mut start = theta1;
    for _ in 0..segments {
        let end = start + width;
        let (sin_end, cos_end) = end.sin_cos();
        let (sin_end, cos_end) = (snap_to_zero(sin_end), snap_to_zero(cos_end));
        let end_pt = V::new(cos_end, sin_end) + center;
        let ctrl = V::new(end_pt.x + t * sin_end, end_pt.y - t * cos_end);
        let (mut c, mut e) = (from_unit(ctrl), from_unit(end_pt));
        if integers {
            c = V::new(c.x.round(), c.y.round());
            e = V::new(e.x.round(), e.y.round());
        }
        out.push(El::Conic(c, e, w));
        start = end;
    }
    // The final point is the arc's end by definition.
    if let Some(El::Conic(_, e, _)) = out.last_mut() {
        *e = to;
    }
}

/// `SkMatrix::setRotate`'s sine and cosine, each snapped to zero within 1/4096.
fn rotation(deg: f32) -> (f32, f32) {
    let rad = deg * (std::f32::consts::PI / 180.0);
    let (sin, cos) = rad.sin_cos();
    (snap_to_zero(sin), snap_to_zero(cos))
}

fn snap_to_zero(x: f32) -> f32 {
    if nearly_zero(x) { 0.0 } else { x }
}

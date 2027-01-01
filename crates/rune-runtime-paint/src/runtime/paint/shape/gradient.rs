//! Gradient fill emission for vector shapes: linear strip slicing, radial polar-ring clipping,
//! and analytic `KIND_RADIAL` fast paths for axis-aligned `Op::RectGradient`.

#[doc(hidden)] pub mod mesh;

use std::cell::{RefCell, RefMut};

use super::*;
use crate::shape::{Gradient, GradientKind};

use mesh::{emit_solid_mesh, push_linear, push_radial_focal};

#[doc(hidden)] pub const MAX_LINEAR_CUTS: usize = 256;
#[doc(hidden)] pub const MAX_RADIAL_RINGS: usize = 40;
#[doc(hidden)] pub const MIN_RADIAL_SECTORS: usize = 16;
#[doc(hidden)] pub const MAX_RADIAL_SECTORS: usize = 40;
#[doc(hidden)] pub const AREA_EPS: f32 = 1e-4;
#[doc(hidden)] pub const INLINE_CLIP_VERTS: usize = 8;
#[doc(hidden)] pub const MAX_RETAINED_PTS: usize = 2048;
#[doc(hidden)] pub const MAX_RETAINED_STEPS: usize = 128;
#[doc(hidden)] pub const MAX_RETAINED_CUTS: usize = 512;
#[doc(hidden)] pub const MAX_CACHED_BANDS: usize = 512;
const _: () = assert!(INLINE_CLIP_VERTS <= u8::MAX as usize);

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ClipVert {
    #[doc(hidden)] pub p: [f32; 2],
    #[doc(hidden)] pub t: f32,
    #[doc(hidden)] pub edge_aa: bool,
}

/// Fixed-capacity stack clip buffer with safe heap spill beyond [`INLINE_CLIP_VERTS`].
#[doc(hidden)] pub enum ClipPoly {
    Inline { len: u8, data: [ClipVert; INLINE_CLIP_VERTS] },
    Heap(Vec<ClipVert>),
}

impl ClipPoly {
    #[inline]
    #[doc(hidden)] pub fn new() -> Self { Self::Inline { len: 0, data: [ClipVert { p: [0.0; 2], t: 0.0, edge_aa: false }; INLINE_CLIP_VERTS] } }
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) { match self { Self::Inline { len, .. } => *len = 0, Self::Heap(v) => v.clear() } }
    #[inline]
    #[doc(hidden)] pub fn as_slice(&self) -> &[ClipVert] { match self { Self::Inline { len, data } => &data[..usize::from(*len)], Self::Heap(v) => v.as_slice() } }
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [ClipVert] { match self { Self::Inline { len, data } => &mut data[..usize::from(*len)], Self::Heap(v) => v.as_mut_slice() } }
    #[inline]
    #[doc(hidden)] pub fn push(&mut self, v: ClipVert) {
        match self {
            Self::Inline { len, data } if usize::from(*len) < INLINE_CLIP_VERTS => { data[usize::from(*len)] = v; *len += 1; }
            Self::Inline { len, data } => {
                let mut vec = Vec::with_capacity(INLINE_CLIP_VERTS * 2);
                vec.extend_from_slice(&data[..usize::from(*len)]);
                vec.push(v);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.push(v),
        }
    }
    #[inline]
    #[doc(hidden)] pub fn truncate(&mut self, new_len: usize) {
        match self {
            Self::Inline { len, .. } if new_len < usize::from(*len) => *len = new_len as u8,
            Self::Inline { .. } => {}
            Self::Heap(vec) => vec.truncate(new_len),
        }
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub enum BandFill { Uncomputed, Transparent, Visible([f32; 4]) }

#[doc(hidden)] pub struct GradientScratch {
    #[doc(hidden)] pub pts_px: Vec<[f32; 2]>,
    #[doc(hidden)] pub norm_pts: Vec<[f32; 2]>,
    #[doc(hidden)] pub t_vals: Vec<f32>,
    #[doc(hidden)] pub raw_steps: Vec<usize>,
    #[doc(hidden)] pub cuts: Vec<f32>,
    #[doc(hidden)] pub band_fills: Vec<BandFill>,
}

impl GradientScratch {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { pts_px: Vec::new(), norm_pts: Vec::new(), t_vals: Vec::new(), raw_steps: Vec::new(), cuts: Vec::new(), band_fills: Vec::new() }
    }
    fn trim_retained(&mut self) {
        trim_vec(&mut self.pts_px, MAX_RETAINED_PTS);
        trim_vec(&mut self.norm_pts, MAX_RETAINED_PTS);
        trim_vec(&mut self.t_vals, MAX_RETAINED_PTS);
        trim_vec(&mut self.raw_steps, MAX_RETAINED_STEPS);
        trim_vec(&mut self.cuts, MAX_RETAINED_CUTS);
        trim_vec(&mut self.band_fills, MAX_CACHED_BANDS);
    }
    fn clear_all(&mut self) {
        *self = Self::new();
    }
}

#[doc(hidden)] pub fn clear_gradient_scratch() {
    GRADIENT_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            scratch.clear_all();
        }
    });
}

#[inline]
fn trim_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap { *v = Vec::new(); }
}

rune_core::tls::thread_local! {
    #[doc(hidden)] pub static GRADIENT_SCRATCH: RefCell<GradientScratch> = const { RefCell::new(GradientScratch::new()) };
}

fn with_gradient_scratch<R>(f: impl FnOnce(&mut GradientScratch) -> R) -> R {
    struct ScratchGuard<'a>(RefMut<'a, GradientScratch>);
    impl Drop for ScratchGuard<'_> { fn drop(&mut self) { self.0.trim_retained(); } }
    GRADIENT_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(guard) => { let mut scoped = ScratchGuard(guard); f(&mut scoped.0) }
        Err(_) => f(&mut GradientScratch::new()),
    })
}

#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct PolyVert {
    #[doc(hidden)] pub p: [f32; 2],
    #[doc(hidden)] pub edge_aa: bool,
}

/// Fixed-capacity stack clip buffer with safe heap spill beyond [`INLINE_CLIP_VERTS`].
#[doc(hidden)] pub enum PolyClip {
    Inline { len: u8, data: [PolyVert; INLINE_CLIP_VERTS] },
    Heap(Vec<PolyVert>),
}

impl Default for PolyClip {
    #[inline]
    fn default() -> Self { Self::new() }
}

impl PolyClip {
    #[inline]
    #[doc(hidden)] pub fn new() -> Self { Self::Inline { len: 0, data: [PolyVert::default(); INLINE_CLIP_VERTS] } }
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) { match self { Self::Inline { len, .. } => *len = 0, Self::Heap(v) => v.clear() } }
    #[inline]
    #[doc(hidden)] pub fn as_slice(&self) -> &[PolyVert] { match self { Self::Inline { len, data } => &data[..usize::from(*len)], Self::Heap(v) => v.as_slice() } }
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [PolyVert] { match self { Self::Inline { len, data } => &mut data[..usize::from(*len)], Self::Heap(v) => v.as_mut_slice() } }
    #[inline]
    #[doc(hidden)] pub fn push(&mut self, v: PolyVert) {
        match self {
            Self::Inline { len, data } if usize::from(*len) < INLINE_CLIP_VERTS => { data[usize::from(*len)] = v; *len += 1; }
            Self::Inline { len, data } => {
                let mut vec = Vec::with_capacity(INLINE_CLIP_VERTS * 2);
                vec.extend_from_slice(&data[..usize::from(*len)]);
                vec.push(v);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.push(v),
        }
    }
    #[inline]
    #[doc(hidden)] pub fn truncate(&mut self, new_len: usize) {
        match self {
            Self::Inline { len, .. } if new_len < usize::from(*len) => *len = new_len as u8,
            Self::Inline { .. } => {}
            Self::Heap(vec) => vec.truncate(new_len),
        }
    }
}

trait PolyBuf {
    fn clear(&mut self);
    fn push(&mut self, v: PolyVert);
    fn as_mut_slice(&mut self) -> &mut [PolyVert];
    fn truncate(&mut self, new_len: usize);
}

impl PolyBuf for Vec<PolyVert> {
    #[inline] fn clear(&mut self) { Vec::clear(self); }
    #[inline] fn push(&mut self, v: PolyVert) { Vec::push(self, v); }
    #[inline] fn as_mut_slice(&mut self) -> &mut [PolyVert] { Vec::as_mut_slice(self) }
    #[inline] fn truncate(&mut self, new_len: usize) { Vec::truncate(self, new_len); }
}

impl PolyBuf for PolyClip {
    #[inline] fn clear(&mut self) { PolyClip::clear(self); }
    #[inline] fn push(&mut self, v: PolyVert) { PolyClip::push(self, v); }
    #[inline] fn as_mut_slice(&mut self) -> &mut [PolyVert] { PolyClip::as_mut_slice(self) }
    #[inline] fn truncate(&mut self, new_len: usize) { PolyClip::truncate(self, new_len); }
}

#[doc(hidden)] pub const INLINE_PREMUL_STOPS: usize = 8;
const _: () = assert!(INLINE_PREMUL_STOPS <= u8::MAX as usize);

/// Stack-backed premultiplied stop buffer: keeps up to [`INLINE_PREMUL_STOPS`] stops on the stack
/// with zero heap allocation, spilling to a `Vec` only for longer ramps.
#[doc(hidden)] pub enum PremulStops {
    Inline { len: u8, data: [(f32, [f32; 4]); INLINE_PREMUL_STOPS] },
    Heap(Vec<(f32, [f32; 4])>),
}

impl PremulStops {
    #[inline]
    #[doc(hidden)] pub fn as_slice(&self) -> &[(f32, [f32; 4])] {
        match self {
            Self::Inline { len, data } => &data[..usize::from(*len)],
            Self::Heap(v) => v.as_slice(),
        }
    }
}

/// Premultiplies every gradient stop once for this paint opacity and blending space.
#[doc(hidden)] pub fn premul_stops(gradient: &Gradient, opacity: f32, srgb: bool) -> PremulStops {
    let raw = gradient.stops();
    if raw.len() <= INLINE_PREMUL_STOPS {
        let mut data = [(0.0f32, [0.0f32; 4]); INLINE_PREMUL_STOPS];
        for (dst, &(t, c)) in data.iter_mut().zip(raw) {
            *dst = (t, premul(c, opacity, srgb));
        }
        PremulStops::Inline { len: raw.len() as u8, data }
    } else {
        PremulStops::Heap(raw.iter().map(|&(t, c)| (t, premul(c, opacity, srgb))).collect())
    }
}

#[doc(hidden)] pub fn max_channel_diff(a: [f32; 4], b: [f32; 4]) -> f32 {
    (a[0] - b[0])
        .abs()
        .max((a[1] - b[1]).abs())
        .max((a[2] - b[2]).abs())
        .max((a[3] - b[3]).abs())
}

#[doc(hidden)] pub fn sample_premul(stops: &[(f32, [f32; 4])], t: f32) -> [f32; 4] {
    if stops.is_empty() { return [0.0; 4]; }
    if t <= stops[0].0 { return stops[0].1; }
    let last = stops[stops.len() - 1];
    if t >= last.0 { return last.1; }
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if t < t1 || (t <= t1 && t1 > t0 + 1e-6) {
            let u = if t1 <= t0 + 1e-6 { 1.0 } else { ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) };
            return [
                c0[0] + (c1[0] - c0[0]) * u,
                c0[1] + (c1[1] - c0[1]) * u,
                c0[2] + (c1[2] - c0[2]) * u,
                c0[3] + (c1[3] - c0[3]) * u,
            ];
        }
    }
    last.1
}

/// Attempts the analytic `KIND_RADIAL` fast path for an unrotated `Op::RectGradient`.
/// Returns `true` if emitted, `false` if the caller should triangulate and slice instead.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_push_rect_gradient(
    out: &mut Vec<Instance>,
    rect_px: [f32; 4],
    radii_px: [f32; 4],
    origin: [f32; 2],
    k: [f32; 2],
    gradient: &Gradient,
    opacity: f32,
    srgb: bool,
    clip: [f32; 4],
    fade: [f32; 4],
) -> bool {
    let [x0, y0, bw, bh] = rect_px;
    let raw_stops = gradient.stops();
    if raw_stops.len() < 2 {
        return true;
    }
    let uv = match gradient.kind() {
        GradientKind::LinearAngle { angle } => {
            let (sin, cos) = angle.sin_cos();
            let (dx, dy) = (sin, -cos);
            let span = (dx.abs() * bw + dy.abs() * bh).max(1e-3);
            [dx / span, dy / span, 0.0, 0.0]
        }
        GradientKind::Radial { center, radius, rotation } if rotation.abs() <= 1e-6 && gradient.focal().is_none() => {
            let cx = (origin[0] - x0) + center[0] * k[0];
            let cy = (origin[1] - y0) + center[1] * k[1];
            let rx = (radius[0] * k[0]).max(1e-3);
            let ry = (radius[1] * k[1]).max(1e-3);
            [cx, cy, rx, ry]
        }
        _ => return false,
    };
    let packed_fade = crate::render::pack_fade(fade, clip, clip);
    let segs = raw_stops.len() - 1;
    let mut prev = (raw_stops[0].0, premul(raw_stops[0].1, opacity, srgb));
    for (seg, &(t1_val, c1_raw)) in raw_stops[1..].iter().enumerate() {
        let c1 = premul(c1_raw, opacity, srgb);
        let (t0_val, c0) = prev;
        prev = (t1_val, c1);
        if c0[3] <= 0.0005 && c1[3] <= 0.0005 {
            continue;
        }
        let t0 = t0_val + if seg > 0 { 2.0 } else { 0.0 };
        let t1 = t1_val + if seg + 1 < segs { 2.0 } else { 0.0 };
        out.push(Instance {
            rect: [x0, y0, bw, bh],
            radii: radii_px,
            fill: c0,
            border: c1,
            params: [t0, KIND_RADIAL, 0.0, t1],
            uv,
            clip,
            fade: packed_fade,
        });
    }
    true
}

/// Emits gradient-filled `KIND_TRIANGLE` instances for an already-triangulated shape mesh.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_gradient_triangles(
    out: &mut Vec<Instance>,
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    at: &impl Fn([f32; 2]) -> [f32; 2],
    at_upright: &impl Fn([f32; 2]) -> [f32; 2],
    direct_turn: Option<(f32, [f32; 2])>,
    gradient: &Gradient,
    opacity: f32,
    srgb: bool,
    clip: [f32; 4],
    fade: [f32; 4],
) {
    if tris.is_empty() || verts.is_empty() || gradient.is_empty() {
        return;
    }
    let stops_buf = premul_stops(gradient, opacity, srgb);
    let stops = stops_buf.as_slice();
    if stops.iter().all(|(_, c)| c[3] <= 0.0005) {
        return;
    }
    let packed_fade = crate::render::pack_fade(fade, clip, clip);
    with_gradient_scratch(|scratch| {
        scratch.pts_px.clear();
        scratch.pts_px.reserve(verts.len());
        scratch.pts_px.extend(verts.iter().map(|&p| at(p)));
        let uniform = stops.windows(2).all(|w| max_channel_diff(w[0].1, w[1].1) <= 1e-4);
        if uniform {
            emit_solid_mesh(out, &scratch.pts_px, tris, stops[0].1, clip, packed_fade);
            return;
        }
        match gradient.kind() {
            GradientKind::Linear { start, end } => {
                let p0 = at(start);
                let p1 = at(end);
                push_linear(out, scratch, tris, p0, p1, stops, clip, packed_fade);
            }
            GradientKind::LinearAngle { angle } => {
                let (mut x0, mut y0, mut x1, mut y1) =
                    (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
                for &v in verts {
                    let p = at_upright(v);
                    if p[0].is_finite() && p[1].is_finite() {
                        x0 = x0.min(p[0]);
                        y0 = y0.min(p[1]);
                        x1 = x1.max(p[0]);
                        y1 = y1.max(p[1]);
                    }
                }
                if !x0.is_finite() {
                    return;
                }
                let (bw, bh) = ((x1 - x0).max(0.0), (y1 - y0).max(0.0));
                let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
                let (sin, cos) = angle.sin_cos();
                let (dx, dy) = (sin, -cos);
                let half_span = (dx.abs() * bw + dy.abs() * bh) * 0.5;
                let mut p0 = [cx - dx * half_span, cy - dy * half_span];
                let mut p1 = [cx + dx * half_span, cy + dy * half_span];
                if let Some((turn_angle, pivot)) = direct_turn {
                    let (ts, tc) = turn_angle.sin_cos();
                    p0 = rot_px(p0, pivot, ts, tc);
                    p1 = rot_px(p1, pivot, ts, tc);
                }
                push_linear(out, scratch, tris, p0, p1, stops, clip, packed_fade);
            }
            GradientKind::Radial { center, radius, rotation } => {
                let (rs, rc) = rotation.sin_cos();
                let center_px = at(center);
                let u_end = at([center[0] + radius[0] * rc, center[1] + radius[0] * rs]);
                let v_end = at([center[0] - radius[1] * rs, center[1] + radius[1] * rc]);
                let u_px = [u_end[0] - center_px[0], u_end[1] - center_px[1]];
                let v_px = [v_end[0] - center_px[0], v_end[1] - center_px[1]];
                let focal_px = gradient.focal().map(at);
                push_radial_focal(out, scratch, tris, center_px, focal_px, u_px, v_px, stops, clip, packed_fade);
            }
        }
    });
}

#[inline]
#[doc(hidden)] pub fn rot_px(p: [f32; 2], pivot: [f32; 2], sin: f32, cos: f32) -> [f32; 2] {
    let (dx, dy) = (p[0] - pivot[0], p[1] - pivot[1]);
    [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
}

#[inline]
fn coincident(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() <= 1e-5 && (a[1] - b[1]).abs() <= 1e-5
}

/// Canonical linear interpolation along edge `a..b` at `t = cut`, always orienting `lo.t < hi.t`
/// so both sides of a shared cut line compute bit-for-bit identical intersection vertices.
#[inline]
#[doc(hidden)] pub fn lerp_t_edge(a: ClipVert, b: ClipVert, cut: f32) -> [f32; 2] {
    let (lo, hi) = if a.t <= b.t { (a, b) } else { (b, a) };
    let denom = hi.t - lo.t;
    let u = if denom.abs() <= 1e-12 { 0.0 } else { ((cut - lo.t) / denom).clamp(0.0, 1.0) };
    [lo.p[0] + (hi.p[0] - lo.p[0]) * u, lo.p[1] + (hi.p[1] - lo.p[1]) * u]
}

/// Clips `input` against `t >= cut` (`keep_ge`) or `t <= cut` and compacts consecutive coincident
/// vertices. Returns `true` when compaction dropped zero vertices, proving `out` has no
/// consecutive coincident edges (including wrap) for a subsequent half-plane skip check.
#[doc(hidden)] pub fn clip_poly_t(input: &[ClipVert], out: &mut ClipPoly, cut: f32, keep_ge: bool) -> bool {
    out.clear();
    let n = input.len();
    if n < 3 { return true; }
    let inside = |t: f32| if keep_ge { t >= cut } else { t <= cut };
    let mut cur = input[0];
    let mut in_cur = inside(cur.t);
    for i in 0..n {
        let nxt = input[if i + 1 == n { 0 } else { i + 1 }];
        let in_nxt = inside(nxt.t);
        match (in_cur, in_nxt) {
            (true, true) => out.push(cur),
            (true, false) => {
                out.push(cur);
                out.push(ClipVert { p: lerp_t_edge(cur, nxt, cut), t: cut, edge_aa: false });
            }
            (false, true) => out.push(ClipVert { p: lerp_t_edge(cur, nxt, cut), t: cut, edge_aa: cur.edge_aa }),
            (false, false) => {}
        }
        cur = nxt;
        in_cur = in_nxt;
    }
    // Remove consecutive coincident vertices, dropping the predecessor so the survivor keeps the
    // outgoing edge's AA flag.
    let mut write = 0usize;
    let slice = out.as_mut_slice();
    let len = slice.len();
    for read in 0..len {
        let next = slice[if read + 1 == len { 0 } else { read + 1 }];
        let cur = slice[read];
        if coincident(cur.p, next.p) { continue; }
        slice[write] = cur;
        write += 1;
    }
    out.truncate(write);
    write == len
}

/// Clips convex `input` against the directed half-plane `u -> v` (interior on left side in
/// CCW orientation), using canonicalized endpoint ordering so two triangles sharing an edge
/// compute bit-for-bit identical intersection coordinates.
#[doc(hidden)] pub fn clip_poly_halfplane(
    input: &[PolyVert],
    out: &mut Vec<PolyVert>,
    u: [f32; 2],
    v: [f32; 2],
    edge_aa: bool,
) {
    clip_poly_halfplane_into(input, out, u, v, edge_aa);
}

/// Stack-backed variant of [`clip_poly_halfplane`] targeting a [`PolyClip`].
#[doc(hidden)] pub fn clip_poly_halfplane_poly(
    input: &[PolyVert],
    out: &mut PolyClip,
    u: [f32; 2],
    v: [f32; 2],
    edge_aa: bool,
) {
    clip_poly_halfplane_into(input, out, u, v, edge_aa);
}

fn clip_poly_halfplane_into<B: PolyBuf>(
    input: &[PolyVert],
    out: &mut B,
    u: [f32; 2],
    v: [f32; 2],
    edge_aa: bool,
) {
    out.clear();
    let n = input.len();
    if n < 3 { return; }
    let swap = u[0] > v[0] || (u[0] == v[0] && u[1] > v[1]);
    let (lo, hi) = if swap { (v, u) } else { (u, v) };
    let e = [hi[0] - lo[0], hi[1] - lo[1]];
    let signed = |p: [f32; 2]| e[0] * (p[1] - lo[1]) - e[1] * (p[0] - lo[0]);
    let inside = |d: f32| if swap { d <= 0.0 } else { d >= 0.0 };
    let intersect = |p0: [f32; 2], d0: f32, p1: [f32; 2], d1: f32| -> [f32; 2] {
        let (a, da, b, db) = if d0 <= d1 { (p0, d0, p1, d1) } else { (p1, d1, p0, d0) };
        let denom = db - da;
        let t = if denom.abs() <= 1e-12 { 0.0 } else { (-da / denom).clamp(0.0, 1.0) };
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
    };
    let mut cur = input[0];
    let mut d_cur = signed(cur.p);
    let mut in_cur = inside(d_cur);
    for i in 0..n {
        let nxt = input[if i + 1 == n { 0 } else { i + 1 }];
        let d_nxt = signed(nxt.p);
        let in_nxt = inside(d_nxt);
        match (in_cur, in_nxt) {
            (true, true) => out.push(cur),
            (true, false) => {
                out.push(cur);
                out.push(PolyVert { p: intersect(cur.p, d_cur, nxt.p, d_nxt), edge_aa });
            }
            (false, true) => out.push(PolyVert { p: intersect(cur.p, d_cur, nxt.p, d_nxt), edge_aa: cur.edge_aa }),
            (false, false) => {}
        }
        cur = nxt;
        d_cur = d_nxt;
        in_cur = in_nxt;
    }
    let mut write = 0usize;
    let slice = out.as_mut_slice();
    let len = slice.len();
    for read in 0..len {
        let next = slice[if read + 1 == len { 0 } else { read + 1 }];
        let cur = slice[read];
        if coincident(cur.p, next.p) { continue; }
        slice[write] = cur;
        write += 1;
    }
    out.truncate(write);
}

/// Minimum Euclidean distance from the origin `[0, 0]` to triangle `(a, b, c)`.
#[doc(hidden)] pub fn origin_dist_to_tri(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    let cross = |u: [f32; 2], v: [f32; 2]| u[0] * v[1] - u[1] * v[0];
    let c0 = cross(a, b);
    let c1 = cross(b, c);
    let c2 = cross(c, a);
    if (c0 >= 0.0 && c1 >= 0.0 && c2 >= 0.0) || (c0 <= 0.0 && c1 <= 0.0 && c2 <= 0.0) {
        return 0.0;
    }
    let seg_dist = |p: [f32; 2], q: [f32; 2]| -> f32 {
        let d = [q[0] - p[0], q[1] - p[1]];
        let l2 = d[0] * d[0] + d[1] * d[1];
        if l2 <= 1e-12 {
            return p[0].hypot(p[1]);
        }
        let t = (-(p[0] * d[0] + p[1] * d[1]) / l2).clamp(0.0, 1.0);
        (p[0] + d[0] * t).hypot(p[1] + d[1] * t)
    };
    seg_dist(a, b).min(seg_dist(b, c)).min(seg_dist(c, a))
}

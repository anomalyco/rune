//! Gradient fill emission for vector shapes: linear strip slicing, radial polar-ring clipping,
//! and analytic `KIND_RADIAL` fast paths for axis-aligned `Op::RectGradient`.

use std::cell::{RefCell, RefMut};
use std::f32::consts::{PI, TAU};

use super::*;
use crate::shape::{Gradient, GradientKind};

const MAX_LINEAR_CUTS: usize = 256;
const MAX_RADIAL_RINGS: usize = 40;
const MIN_RADIAL_SECTORS: usize = 16;
const MAX_RADIAL_SECTORS: usize = 40;
const AREA_EPS: f32 = 1e-4;
const INLINE_CLIP_VERTS: usize = 8;
const MAX_RETAINED_PTS: usize = 2048;
const MAX_RETAINED_STEPS: usize = 128;
const MAX_RETAINED_CUTS: usize = 512;
const MAX_CACHED_BANDS: usize = 512;
const _: () = assert!(INLINE_CLIP_VERTS <= u8::MAX as usize);

#[derive(Clone, Copy)]
struct ClipVert {
    p: [f32; 2],
    t: f32,
    edge_aa: bool,
}

/// Fixed-capacity stack clip buffer with safe heap spill beyond [`INLINE_CLIP_VERTS`].
enum ClipPoly {
    Inline { len: u8, data: [ClipVert; INLINE_CLIP_VERTS] },
    Heap(Vec<ClipVert>),
}

impl ClipPoly {
    #[inline]
    fn new() -> Self { Self::Inline { len: 0, data: [ClipVert { p: [0.0; 2], t: 0.0, edge_aa: false }; INLINE_CLIP_VERTS] } }
    #[inline]
    fn clear(&mut self) { match self { Self::Inline { len, .. } => *len = 0, Self::Heap(v) => v.clear() } }
    #[inline]
    fn as_slice(&self) -> &[ClipVert] { match self { Self::Inline { len, data } => &data[..usize::from(*len)], Self::Heap(v) => v.as_slice() } }
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [ClipVert] { match self { Self::Inline { len, data } => &mut data[..usize::from(*len)], Self::Heap(v) => v.as_mut_slice() } }
    #[inline]
    fn push(&mut self, v: ClipVert) {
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
    fn truncate(&mut self, new_len: usize) {
        match self {
            Self::Inline { len, .. } if new_len < usize::from(*len) => *len = new_len as u8,
            Self::Inline { .. } => {}
            Self::Heap(vec) => vec.truncate(new_len),
        }
    }
}

#[derive(Clone, Copy)]
enum BandFill { Uncomputed, Transparent, Visible([f32; 4]) }

struct GradientScratch {
    pts_px: Vec<[f32; 2]>,
    t_vals: Vec<f32>,
    raw_steps: Vec<usize>,
    cuts: Vec<f32>,
    band_fills: Vec<BandFill>,
}

impl GradientScratch {
    const fn new() -> Self {
        Self { pts_px: Vec::new(), t_vals: Vec::new(), raw_steps: Vec::new(), cuts: Vec::new(), band_fills: Vec::new() }
    }
    fn trim_retained(&mut self) {
        trim_vec(&mut self.pts_px, MAX_RETAINED_PTS);
        trim_vec(&mut self.t_vals, MAX_RETAINED_PTS);
        trim_vec(&mut self.raw_steps, MAX_RETAINED_STEPS);
        trim_vec(&mut self.cuts, MAX_RETAINED_CUTS);
        trim_vec(&mut self.band_fills, MAX_CACHED_BANDS);
    }
}

#[inline]
fn trim_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap { *v = Vec::new(); }
}

thread_local! {
    static GRADIENT_SCRATCH: RefCell<GradientScratch> = const { RefCell::new(GradientScratch::new()) };
}

fn with_gradient_scratch<R>(f: impl FnOnce(&mut GradientScratch) -> R) -> R {
    struct ScratchGuard<'a>(RefMut<'a, GradientScratch>);
    impl Drop for ScratchGuard<'_> { fn drop(&mut self) { self.0.trim_retained(); } }
    GRADIENT_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(guard) => { let mut scoped = ScratchGuard(guard); f(&mut scoped.0) }
        Err(_) => f(&mut GradientScratch::new()),
    })
}

#[derive(Clone, Copy)]
struct PolyVert {
    p: [f32; 2],
    edge_aa: bool,
}

const INLINE_PREMUL_STOPS: usize = 8;
const _: () = assert!(INLINE_PREMUL_STOPS <= u8::MAX as usize);

/// Stack-backed premultiplied stop buffer: keeps up to [`INLINE_PREMUL_STOPS`] stops on the stack
/// with zero heap allocation, spilling to a `Vec` only for longer ramps.
enum PremulStops {
    Inline { len: u8, data: [(f32, [f32; 4]); INLINE_PREMUL_STOPS] },
    Heap(Vec<(f32, [f32; 4])>),
}

impl PremulStops {
    #[inline]
    fn as_slice(&self) -> &[(f32, [f32; 4])] {
        match self {
            Self::Inline { len, data } => &data[..usize::from(*len)],
            Self::Heap(v) => v.as_slice(),
        }
    }
}

/// Premultiplies every gradient stop once for this paint opacity and blending space.
fn premul_stops(gradient: &Gradient, opacity: f32, srgb: bool) -> PremulStops {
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

fn max_channel_diff(a: [f32; 4], b: [f32; 4]) -> f32 {
    (a[0] - b[0])
        .abs()
        .max((a[1] - b[1]).abs())
        .max((a[2] - b[2]).abs())
        .max((a[3] - b[3]).abs())
}

fn sample_premul(stops: &[(f32, [f32; 4])], t: f32) -> [f32; 4] {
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

#[inline]
#[allow(clippy::too_many_arguments)]
fn emit_tri(out: &mut Vec<Instance>, a: [f32; 2], b: [f32; 2], c: [f32; 2], aa: u32, fill: [f32; 4], clip: [f32; 4], packed_fade: [u32; 4]) {
    if fill[3] <= 0.0005 { return; }
    let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if !area2.is_finite() || area2.abs() < AREA_EPS { return; }
    let (x0, y0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
    let (x1, y1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));
    out.push(Instance {
        rect: [x0, y0, x1 - x0, y1 - y0],
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [aa as f32, KIND_TRIANGLE, 0.0, 1.0],
        uv: [c[0], c[1], 0.0, 0.0],
        clip,
        fade: packed_fade,
    });
}

fn emit_solid_mesh(out: &mut Vec<Instance>, pts_px: &[[f32; 2]], tris: &[([usize; 3], u32)], fill: [f32; 4], clip: [f32; 4], packed_fade: [u32; 4]) {
    if fill[3] <= 0.0005 { return; }
    for &([ia, ib, ic], aa) in tris {
        emit_tri(out, pts_px[ia], pts_px[ib], pts_px[ic], aa, fill, clip, packed_fade);
    }
}

/// Attempts the analytic `KIND_RADIAL` fast path for an unrotated `Op::RectGradient`.
/// Returns `true` if emitted, `false` if the caller should triangulate and slice instead.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_rect_gradient(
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
        GradientKind::Radial { center, radius, rotation } if rotation.abs() <= 1e-6 => {
            let cx = (origin[0] + center[0] * k[0]) - x0;
            let cy = (origin[1] + center[1] * k[1]) - y0;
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
pub(super) fn push_gradient_triangles(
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
                push_radial(out, scratch, tris, center_px, u_px, v_px, stops, clip, packed_fade);
            }
        }
    });
}

#[inline]
fn rot_px(p: [f32; 2], pivot: [f32; 2], sin: f32, cos: f32) -> [f32; 2] {
    let (dx, dy) = (p[0] - pivot[0], p[1] - pivot[1]);
    [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
}

fn build_cuts_into(stops: &[(f32, [f32; 4])], span_px: f32, max_cuts: usize, min_band_px: f32, color_res: f32, raw_steps: &mut Vec<usize>, cuts: &mut Vec<f32>) {
    raw_steps.clear();
    raw_steps.reserve(stops.len().saturating_sub(1));
    let mut total_steps = 0usize;
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        let dt = t1 - t0;
        if dt <= 1e-6 {
            raw_steps.push(0usize);
            continue;
        }
        let diff = max_channel_diff(c0, c1);
        let steps = if diff <= 1e-4 {
            1
        } else {
            let by_color = (diff * color_res).ceil() as usize;
            let by_px = ((dt * span_px) / min_band_px).ceil() as usize;
            by_color.min(by_px).clamp(1, max_cuts)
        };
        total_steps += steps;
        raw_steps.push(steps);
    }
    let scale = if total_steps > max_cuts { max_cuts as f32 / total_steps as f32 } else { 1.0 };
    cuts.clear();
    cuts.reserve(total_steps.min(max_cuts) + stops.len() + 2);
    cuts.push(stops[0].0);
    for (w, &steps) in stops.windows(2).zip(raw_steps.iter()) {
        let (t0, t1) = (w[0].0, w[1].0);
        if steps == 0 {
            continue;
        }
        let n = ((steps as f32 * scale).round() as usize).max(1);
        for j in 1..=n {
            let v = t0 + (t1 - t0) * (j as f32 / n as f32);
            if cuts.last().is_none_or(|&prev| v > prev + 1e-6) {
                cuts.push(v);
            }
        }
    }
    let last_t = stops[stops.len() - 1].0;
    if cuts.last().is_none_or(|&prev| last_t > prev + 1e-6) {
        cuts.push(last_t);
    }
}

#[inline]
fn coincident(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() <= 1e-5 && (a[1] - b[1]).abs() <= 1e-5
}

/// Canonical linear interpolation along edge `a..b` at `t = cut`, always orienting `lo.t < hi.t`
/// so both sides of a shared cut line compute bit-for-bit identical intersection vertices.
#[inline]
fn lerp_t_edge(a: ClipVert, b: ClipVert, cut: f32) -> [f32; 2] {
    let (lo, hi) = if a.t <= b.t { (a, b) } else { (b, a) };
    let denom = hi.t - lo.t;
    let u = if denom.abs() <= 1e-12 { 0.0 } else { ((cut - lo.t) / denom).clamp(0.0, 1.0) };
    [lo.p[0] + (hi.p[0] - lo.p[0]) * u, lo.p[1] + (hi.p[1] - lo.p[1]) * u]
}

/// Clips `input` against `t >= cut` (`keep_ge`) or `t <= cut` and compacts consecutive coincident
/// vertices. Returns `true` when compaction dropped zero vertices, proving `out` has no
/// consecutive coincident edges (including wrap) for a subsequent half-plane skip check.
fn clip_poly_t(input: &[ClipVert], out: &mut ClipPoly, cut: f32, keep_ge: bool) -> bool {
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

fn emit_clip_fan(out: &mut Vec<Instance>, poly: &[ClipVert], fill: [f32; 4], clip: [f32; 4], packed_fade: [u32; 4]) {
    if poly.len() < 3 || fill[3] <= 0.0005 { return; }
    let last = poly.len() - 1;
    for j in 1..last {
        let aa = ((j == 1 && poly[0].edge_aa) as u32)
            | ((poly[j].edge_aa as u32) << 1)
            | (((j + 1 == last && poly[last].edge_aa) as u32) << 2);
        emit_tri(out, poly[0].p, poly[j].p, poly[j + 1].p, aa, fill, clip, packed_fade);
    }
}

#[inline]
fn sample_linear_band(stops: &[(f32, [f32; 4])], lo: f32, hi: f32, k: usize, band_fills: &mut [BandFill]) -> Option<[f32; 4]> {
    if let Some(slot) = band_fills.get_mut(k) {
        return match *slot {
            BandFill::Visible(fill) => Some(fill),
            BandFill::Transparent => None,
            BandFill::Uncomputed => {
                let fill = sample_premul(stops, (lo + hi) * 0.5);
                if fill[3] <= 0.0005 { *slot = BandFill::Transparent; None } else { *slot = BandFill::Visible(fill); Some(fill) }
            }
        };
    }
    let fill = sample_premul(stops, (lo + hi) * 0.5);
    if fill[3] <= 0.0005 { None } else { Some(fill) }
}

#[allow(clippy::too_many_arguments)]
fn push_linear(out: &mut Vec<Instance>, scratch: &mut GradientScratch, tris: &[([usize; 3], u32)], p0: [f32; 2], p1: [f32; 2], stops: &[(f32, [f32; 4])], clip: [f32; 4], packed_fade: [u32; 4]) {
    let pts_px = scratch.pts_px.as_slice();
    let axis = [p1[0] - p0[0], p1[1] - p0[1]];
    let len_sq = axis[0] * axis[0] + axis[1] * axis[1];
    if !len_sq.is_finite() || len_sq <= 1e-8 {
        emit_solid_mesh(out, pts_px, tris, stops[stops.len() - 1].1, clip, packed_fade);
        return;
    }
    let len_px = len_sq.sqrt();
    let inv_len_sq = 1.0 / len_sq;
    scratch.t_vals.clear();
    scratch.t_vals.reserve(pts_px.len());
    scratch.t_vals.extend(
        pts_px.iter().map(|&p| ((p[0] - p0[0]) * axis[0] + (p[1] - p0[1]) * axis[1]) * inv_len_sq),
    );
    build_cuts_into(stops, len_px, MAX_LINEAR_CUTS, 2.0, 96.0, &mut scratch.raw_steps, &mut scratch.cuts);
    let t_vals = scratch.t_vals.as_slice();
    let cuts = scratch.cuts.as_slice();
    let t_first = cuts[0];
    let t_last = cuts[cuts.len() - 1];
    let first_fill = stops[0].1;
    let last_fill = stops[stops.len() - 1].1;
    let first_transparent = first_fill[3] <= 0.0005;
    let last_transparent = last_fill[3] <= 0.0005;
    let band_count = cuts.len().saturating_sub(1);
    let band_fills = &mut scratch.band_fills;
    band_fills.clear();
    let cache_bands = if tris.len() > 1 { band_count.min(MAX_CACHED_BANDS) } else { 0 };

    let mut buf_a = ClipPoly::new();
    let mut buf_b = ClipPoly::new();

    for &([ia, ib, ic], aa) in tris {
        let (a, b, c) = (pts_px[ia], pts_px[ib], pts_px[ic]);
        let (ta, tb, tc) = (t_vals[ia], t_vals[ib], t_vals[ic]);
        if !ta.is_finite() || !tb.is_finite() || !tc.is_finite() { continue; }
        let t_min = ta.min(tb).min(tc);
        let t_max = ta.max(tb).max(tc);
        if t_max <= t_first {
            emit_tri(out, a, b, c, aa, first_fill, clip, packed_fade);
            continue;
        }
        if t_min >= t_last {
            emit_tri(out, a, b, c, aa, last_fill, clip, packed_fade);
            continue;
        }
        let base = [
            ClipVert { p: a, t: ta, edge_aa: (aa & 1) != 0 },
            ClipVert { p: b, t: tb, edge_aa: (aa & 2) != 0 },
            ClipVert { p: c, t: tc, edge_aa: (aa & 4) != 0 },
        ];
        let base_clean = !coincident(a, b) && !coincident(b, c) && !coincident(c, a);
        if t_min < t_first && !first_transparent {
            clip_poly_t(&base, &mut buf_a, t_first, false);
            emit_clip_fan(out, buf_a.as_slice(), first_fill, clip, packed_fade);
        }
        if cache_bands > 0 && band_fills.is_empty() {
            band_fills.resize(cache_bands, BandFill::Uncomputed);
        }
        let start_seg = cuts.partition_point(|&v| v <= t_min).saturating_sub(1);
        for k in start_seg..band_count {
            let lo = cuts[k];
            let hi = cuts[k + 1];
            if lo >= t_max { break; }
            if hi <= t_min { continue; }
            let Some(fill) = sample_linear_band(stops, lo, hi, k, band_fills) else { continue; };
            let within_hi = t_max <= hi && lo <= hi;
            if t_min >= lo && base_clean {
                if within_hi {
                    emit_tri(out, a, b, c, aa & 7, fill, clip, packed_fade);
                    break;
                }
                clip_poly_t(&base, &mut buf_b, hi, false);
                emit_clip_fan(out, buf_b.as_slice(), fill, clip, packed_fade);
            } else {
                let lo_clean = clip_poly_t(&base, &mut buf_a, lo, true);
                if buf_a.as_slice().len() < 3 {
                    if within_hi { break; }
                    continue;
                }
                if within_hi && lo_clean {
                    emit_clip_fan(out, buf_a.as_slice(), fill, clip, packed_fade);
                    break;
                }
                clip_poly_t(buf_a.as_slice(), &mut buf_b, hi, false);
                emit_clip_fan(out, buf_b.as_slice(), fill, clip, packed_fade);
            }
        }
        if t_max > t_last && !last_transparent {
            clip_poly_t(&base, &mut buf_a, t_last, true);
            emit_clip_fan(out, buf_a.as_slice(), last_fill, clip, packed_fade);
        }
    }
}

/// Clips convex `input` against the directed half-plane `u -> v` (interior on left side in
/// CCW orientation), using canonicalized endpoint ordering so two triangles sharing an edge
/// compute bit-for-bit identical intersection coordinates.
fn clip_poly_halfplane(
    input: &[PolyVert],
    out: &mut Vec<PolyVert>,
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
    let len = out.len();
    for read in 0..len {
        let next = out[if read + 1 == len { 0 } else { read + 1 }];
        let cur = out[read];
        if coincident(cur.p, next.p) { continue; }
        out[write] = cur;
        write += 1;
    }
    out.truncate(write);
}

/// Minimum Euclidean distance from the origin `[0, 0]` to triangle `(a, b, c)`.
fn origin_dist_to_tri(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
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

#[allow(clippy::too_many_arguments)]
fn push_radial(out: &mut Vec<Instance>, scratch: &mut GradientScratch, tris: &[([usize; 3], u32)], center_px: [f32; 2], u_px: [f32; 2], v_px: [f32; 2], stops: &[(f32, [f32; 4])], clip: [f32; 4], packed_fade: [u32; 4]) {
    let pts_px = scratch.pts_px.as_slice();
    let det = u_px[0] * v_px[1] - u_px[1] * v_px[0];
    if !det.is_finite() || det.abs() <= 1e-6 {
        emit_solid_mesh(out, pts_px, tris, stops[stops.len() - 1].1, clip, packed_fade);
        return;
    }
    let inv_det = 1.0 / det;
    let to_norm = |p: [f32; 2]| -> [f32; 2] {
        let dx = p[0] - center_px[0];
        let dy = p[1] - center_px[1];
        [(v_px[1] * dx - v_px[0] * dy) * inv_det, (-u_px[1] * dx + u_px[0] * dy) * inv_det]
    };
    let norm_pts: Vec<[f32; 2]> = pts_px.iter().map(|&p| to_norm(p)).collect();
    let max_r = norm_pts
        .iter()
        .map(|&q| q[0].hypot(q[1]))
        .filter(|r| r.is_finite())
        .fold(0.0f32, f32::max);

    let radius_px = u_px[0].hypot(u_px[1]).max(v_px[0].hypot(v_px[1]));
    let sectors = ((radius_px * 0.4).ceil() as usize).clamp(MIN_RADIAL_SECTORS, MAX_RADIAL_SECTORS);
    let inv_cos_half = 1.0 / (PI / sectors as f32).cos();

    build_cuts_into(stops, radius_px, MAX_RADIAL_RINGS, 3.0, 48.0, &mut scratch.raw_steps, &mut scratch.cuts);
    if scratch.cuts[0] > 1e-6 {
        scratch.cuts.insert(0, 0.0);
    }
    let inner_end = scratch.cuts[scratch.cuts.len() - 1];
    if max_r > inner_end {
        scratch.cuts.push((max_r * inv_cos_half) * 1.02 + 1.0);
    }
    let cuts = scratch.cuts.as_slice();

    let dirs: Vec<[f32; 2]> = (0..sectors)
        .map(|j| {
            let a = TAU * (j as f32 / sectors as f32);
            let (s, c) = a.sin_cos();
            [c * u_px[0] + s * v_px[0], c * u_px[1] + s * v_px[1]]
        })
        .collect();
    let ring_pt = |r: f32, j: usize| -> [f32; 2] {
        let d = dirs[j];
        [center_px[0] + r * d[0], center_px[1] + r * d[1]]
    };

    let last_fill = stops[stops.len() - 1].1;
    let mut buf_a = Vec::with_capacity(8);
    let mut buf_b = Vec::with_capacity(8);
    let mut cell = Vec::with_capacity(4);

    for &([ia, ib, ic], aa) in tris {
        let (a, mut b, mut c) = (pts_px[ia], pts_px[ib], pts_px[ic]);
        let (qa, qb, qc) = (norm_pts[ia], norm_pts[ib], norm_pts[ic]);
        let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if !area2.is_finite() || area2.abs() < AREA_EPS {
            continue;
        }
        // Orient triangle CCW in pixel space (positive cross product) for consistent half-planes.
        let (aa_ab, aa_bc, aa_ca) = if area2 < 0.0 {
            std::mem::swap(&mut b, &mut c);
            ((aa & 4) != 0, (aa & 2) != 0, (aa & 1) != 0)
        } else {
            ((aa & 1) != 0, (aa & 2) != 0, (aa & 4) != 0)
        };
        let tri_r_min = origin_dist_to_tri(qa, qb, qc);
        if tri_r_min >= inner_end {
            let tri_aa = (aa_ab as u32) | ((aa_bc as u32) << 1) | ((aa_ca as u32) << 2);
            emit_tri(out, a, b, c, tri_aa, last_fill, clip, packed_fade);
            continue;
        }
        let tri_r_max = qa[0].hypot(qa[1]).max(qb[0].hypot(qb[1])).max(qc[0].hypot(qc[1]));
        let (tx0, ty0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
        let (tx1, ty1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));

        for m in 0..cuts.len() - 1 {
            let r_in = cuts[m];
            let r_out = cuts[m + 1];
            if tri_r_max < r_in || tri_r_min > r_out * inv_cos_half {
                continue;
            }
            let fill = if r_in >= inner_end { last_fill } else { sample_premul(stops, (r_in + r_out) * 0.5) };
            if fill[3] <= 0.0005 {
                continue;
            }
            for j in 0..sectors {
                let jn = (j + 1) % sectors;
                cell.clear();
                if r_in <= 1e-6 {
                    cell.push(PolyVert { p: center_px, edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_out, j), edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_out, jn), edge_aa: false });
                } else {
                    cell.push(PolyVert { p: ring_pt(r_in, j), edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_out, j), edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_out, jn), edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_in, jn), edge_aa: false });
                }
                let (mut cx0, mut cy0, mut cx1, mut cy1) =
                    (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
                for v in &cell {
                    cx0 = cx0.min(v.p[0]);
                    cy0 = cy0.min(v.p[1]);
                    cx1 = cx1.max(v.p[0]);
                    cy1 = cy1.max(v.p[1]);
                }
                if cx1 < tx0 || cx0 > tx1 || cy1 < ty0 || cy0 > ty1 {
                    continue;
                }
                clip_poly_halfplane(&cell, &mut buf_a, a, b, aa_ab);
                if buf_a.len() < 3 {
                    continue;
                }
                clip_poly_halfplane(&buf_a, &mut buf_b, b, c, aa_bc);
                if buf_b.len() < 3 {
                    continue;
                }
                clip_poly_halfplane(&buf_b, &mut buf_a, c, a, aa_ca);
                if buf_a.len() < 3 {
                    continue;
                }
                let last = buf_a.len() - 1;
                for k in 1..last {
                    let tri_aa = ((k == 1 && buf_a[0].edge_aa) as u32)
                        | ((buf_a[k].edge_aa as u32) << 1)
                        | (((k + 1 == last && buf_a[last].edge_aa) as u32) << 2);
                    emit_tri(out, buf_a[0].p, buf_a[k].p, buf_a[k + 1].p, tri_aa, fill, clip, packed_fade);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "gradient_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "gradient_parity_tests.rs"]
mod parity_tests;

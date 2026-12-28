//! Winding-preserving `f64` edge clipper for [`super::fill_bounded`].
//!
//! When a path has coordinates outside `|coord| <= MAX_AAA_COORD` (`8191.0`) or a bounding box
//! wider/taller than `4096` pixels, we translate each contour into tile-local `f64` coordinates,
//! adaptively flatten curves that intersect the padded tile, and clip every segment to
//! `[-CLIP_PAD, tw + CLIP_PAD] × [0, th]` before converting to 16.16 fixed point.
//!
//! Portions of a segment strictly to the left of `left = -CLIP_PAD` are projected onto a vertical
//! edge at `x = left` (with matching direction) so horizontal scanline winding stays exact for
//! both normal and inverse fill rules. Portions at or to the right of `right = tw + CLIP_PAD` are
//! discarded; `walk_edges` closes any still-open interval at `right_clip`.

use crate::geom::Point;
use crate::path_stroke::{PathBuf as Path, Verb};

use super::edge::{Edge, EdgeList, MAX, MIN, push_line_edge};

/// Horizontal guard band (in device pixels) on each side of a clipped tile.
///
/// Keeps projected left-boundary winding edges two full pixels outside column `0` and absorbs
/// Skia's single-pixel end-of-row wrap without touching visible pixels `0..tw`.
pub(super) const CLIP_PAD: i32 = 2;

/// Maximum tile side length (in device pixels) rasterized in one clipped `AaaMask` pass.
///
/// With `CLIP_PAD = 2`, every clipped coordinate stays in `[-2, 4098]`, well inside
/// `MAX_AAA_COORD = 8191`, and the steepest quarter-pixel-tall horizontal span has slope
/// `4100 / 0.25 = 16_400`, which fits in signed 16.16 fixed point without overflow.
pub(super) const MAX_CLIP_TILE: i32 = 4096;

/// Curve-flattening chord tolerance in device pixels (matching Skia's quarter-pixel AA grid).
const FLAT_TOL: f64 = 0.25;
/// Maximum subdivision depth per curve (covers `f32::MAX ≈ 2^128` down to sub-pixel spans).
const MAX_CURVE_DEPTH: u16 = 128;
/// Maximum adaptive splits per single curve verb to bound pathological inputs.
const MAX_CURVE_SPLITS: usize = 8_192;

#[derive(Clone, Copy)]
struct ClipBox {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

#[derive(Clone, Copy)]
struct Pt {
    x: f64,
    y: f64,
}

impl Pt {
    #[inline]
    fn from_local(p: Point, ox: f64, oy: f64) -> Self {
        Self { x: f64::from(p.x) - ox, y: f64::from(p.y) - oy }
    }

    #[inline]
    fn mid(self, other: Self) -> Self {
        Self { x: 0.5 * (self.x + other.x), y: 0.5 * (self.y + other.y) }
    }
}

/// Builds clipped, tile-local line edges for `path` covering `tile = [tx0, ty0, tx1, ty1]`.
///
/// `tx1 - tx0` and `ty1 - ty0` must both be in `1..=MAX_CLIP_TILE`. All emitted edges lie in
/// `[-CLIP_PAD, (tx1 - tx0) + CLIP_PAD] × [0, ty1 - ty0]`.
pub(super) fn build_clipped_edges_into(path: &Path, tile: [i32; 4], list: &mut EdgeList<'_>) {
    let (ox, oy) = (f64::from(tile[0]), f64::from(tile[1]));
    let tw = tile[2] - tile[0];
    let th = tile[3] - tile[1];
    let cb = ClipBox {
        left: f64::from(-CLIP_PAD),
        top: 0.0,
        right: f64::from(tw + CLIP_PAD),
        bottom: f64::from(th),
    };
    list.clear_for(path.verbs().len());
    list.push(Edge::sentinel(MIN));
    list.push(Edge::sentinel(MAX));

    let pts = path.points();
    let weights = path.weights();
    let (mut i, mut wi) = (0usize, 0usize);
    let (mut start, mut last, mut open) = (Pt { x: 0.0, y: 0.0 }, Pt { x: 0.0, y: 0.0 }, false);
    for verb in path.verbs() {
        match verb {
            Verb::Move => {
                if open {
                    clip_line(last, start, cb, list);
                }
                start = Pt::from_local(pts[i], ox, oy);
                last = start;
                i += 1;
                open = false;
            }
            Verb::Line => {
                let p1 = Pt::from_local(pts[i], ox, oy);
                clip_line(last, p1, cb, list);
                last = p1;
                i += 1;
                open = true;
            }
            Verb::Quad => {
                let p1 = Pt::from_local(pts[i], ox, oy);
                let p2 = Pt::from_local(pts[i + 1], ox, oy);
                clip_quad(last, p1, p2, cb, list);
                last = p2;
                i += 2;
                open = true;
            }
            Verb::Cubic => {
                let p1 = Pt::from_local(pts[i], ox, oy);
                let p2 = Pt::from_local(pts[i + 1], ox, oy);
                let p3 = Pt::from_local(pts[i + 2], ox, oy);
                clip_cubic(last, p1, p2, p3, cb, list);
                last = p3;
                i += 3;
                open = true;
            }
            Verb::Conic => {
                let p1 = Pt::from_local(pts[i], ox, oy);
                let p2 = Pt::from_local(pts[i + 1], ox, oy);
                let w = f64::from(weights[wi]);
                wi += 1;
                clip_conic(last, p1, p2, w, cb, list);
                last = p2;
                i += 2;
                open = true;
            }
            Verb::Close => {
                if open {
                    clip_line(last, start, cb, list);
                }
                last = start;
                open = false;
            }
        }
    }
    if open {
        clip_line(last, start, cb, list);
    }
}

#[inline]
fn emit_directed(x0: f64, y0: f64, x1: f64, y1: f64, rev: bool, list: &mut EdgeList<'_>) {
    let a = Point::new(x0 as f32, y0 as f32);
    let b = Point::new(x1 as f32, y1 as f32);
    if rev {
        push_line_edge(list, b, a);
    } else {
        push_line_edge(list, a, b);
    }
}

/// Clips segment `p0 -> p1` to `cb` in `f64`, projecting any portion left of `cb.left` onto the
/// vertical line `x = cb.left` so scanline winding inside `[cb.left, cb.right]` is preserved.
fn clip_line(p0: Pt, p1: Pt, cb: ClipBox, list: &mut EdgeList<'_>) {
    if p0.y == p1.y {
        return;
    }
    if (p0.y <= cb.top && p1.y <= cb.top) || (p0.y >= cb.bottom && p1.y >= cb.bottom) {
        return;
    }
    let rev = p0.y > p1.y;
    let (a, b) = if rev { (p1, p0) } else { (p0, p1) };
    let dy = b.y - a.y;
    if !dy.is_finite() || dy <= 0.0 {
        return;
    }
    // Interpolate both vertical clips from the original endpoints to avoid double rounding.
    let (mut x0, mut y0) = if a.y < cb.top {
        let t = ((cb.top - a.y) / dy).clamp(0.0, 1.0);
        (a.x + (b.x - a.x) * t, cb.top)
    } else {
        (a.x, a.y)
    };
    let (mut x1, mut y1) = if b.y > cb.bottom {
        let t = ((cb.bottom - a.y) / dy).clamp(0.0, 1.0);
        (a.x + (b.x - a.x) * t, cb.bottom)
    } else {
        (b.x, b.y)
    };
    if y1 <= y0 {
        return;
    }
    if x0 <= cb.left && x1 <= cb.left {
        emit_directed(cb.left, y0, cb.left, y1, rev, list);
        return;
    }
    if x0 >= cb.right && x1 >= cb.right {
        return;
    }
    if x0 < cb.left {
        let t = ((cb.left - x0) / (x1 - x0)).clamp(0.0, 1.0);
        let ym = (y0 + (y1 - y0) * t).clamp(y0, y1);
        emit_directed(cb.left, y0, cb.left, ym, rev, list);
        x0 = cb.left;
        y0 = ym;
    } else if x1 < cb.left {
        let t = ((cb.left - x0) / (x1 - x0)).clamp(0.0, 1.0);
        let ym = (y0 + (y1 - y0) * t).clamp(y0, y1);
        emit_directed(cb.left, ym, cb.left, y1, rev, list);
        x1 = cb.left;
        y1 = ym;
    }
    if x0 > cb.right {
        let t = ((cb.right - x0) / (x1 - x0)).clamp(0.0, 1.0);
        let ym = (y0 + (y1 - y0) * t).clamp(y0, y1);
        x0 = cb.right;
        y0 = ym;
    } else if x1 > cb.right {
        let t = ((cb.right - x0) / (x1 - x0)).clamp(0.0, 1.0);
        let ym = (y0 + (y1 - y0) * t).clamp(y0, y1);
        x1 = cb.right;
        y1 = ym;
    }
    if y1 > y0 {
        emit_directed(
            x0.clamp(cb.left, cb.right),
            y0,
            x1.clamp(cb.left, cb.right),
            y1,
            rev,
            list,
        );
    }
}

/// Returns `true` if a curve whose convex hull lies in `[min_x, min_y, max_x, max_y]` was handled
/// without subdivision (culled outside top/bottom/right, or collapsed to its exact-winding chord
/// when wholly at or left of `cb.left`).
#[inline]
#[allow(clippy::too_many_arguments)]
fn try_cull_hull(
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    p0: Pt,
    p_end: Pt,
    cb: ClipBox,
    list: &mut EdgeList<'_>,
) -> bool {
    if max_y <= cb.top || min_y >= cb.bottom || min_x >= cb.right {
        return true;
    }
    if max_x <= cb.left {
        clip_line(p0, p_end, cb, list);
        return true;
    }
    false
}

fn clip_quad(p0: Pt, p1: Pt, p2: Pt, cb: ClipBox, list: &mut EdgeList<'_>) {
    // Max deviation of a quadratic from its chord is 0.5 * |p1 - mid(p0, p2)|.
    const LIMIT_SQ: f64 = (2.0 * FLAT_TOL) * (2.0 * FLAT_TOL);
    let mut stack = Vec::with_capacity(16);
    stack.push((p0, p1, p2, 0u16));
    let mut splits = 0usize;
    while let Some((a, b, c, depth)) = stack.pop() {
        let min_x = a.x.min(b.x).min(c.x);
        let max_x = a.x.max(b.x).max(c.x);
        let min_y = a.y.min(b.y).min(c.y);
        let max_y = a.y.max(b.y).max(c.y);
        if try_cull_hull(min_x, min_y, max_x, max_y, a, c, cb, list) {
            continue;
        }
        let dx = b.x - 0.5 * (a.x + c.x);
        let dy = b.y - 0.5 * (a.y + c.y);
        if depth >= MAX_CURVE_DEPTH || splits >= MAX_CURVE_SPLITS || dx * dx + dy * dy <= LIMIT_SQ {
            clip_line(a, c, cb, list);
            continue;
        }
        splits += 1;
        let ab = a.mid(b);
        let bc = b.mid(c);
        let abc = ab.mid(bc);
        stack.push((abc, bc, c, depth + 1));
        stack.push((a, ab, abc, depth + 1));
    }
}

fn clip_cubic(p0: Pt, p1: Pt, p2: Pt, p3: Pt, cb: ClipBox, list: &mut EdgeList<'_>) {
    // Max deviation of a cubic from its chord is <= 0.75 * max(|p1 - (2p0+p3)/3|, |p2 - (p0+2p3)/3|),
    // equivalently max(|3p1 - 2p0 - p3|, |3p2 - p0 - 2p3|) <= 4 * FLAT_TOL.
    const LIMIT_SQ: f64 = (4.0 * FLAT_TOL) * (4.0 * FLAT_TOL);
    let mut stack = Vec::with_capacity(16);
    stack.push((p0, p1, p2, p3, 0u16));
    let mut splits = 0usize;
    while let Some((a, b, c, d, depth)) = stack.pop() {
        let min_x = a.x.min(b.x).min(c.x).min(d.x);
        let max_x = a.x.max(b.x).max(c.x).max(d.x);
        let min_y = a.y.min(b.y).min(c.y).min(d.y);
        let max_y = a.y.max(b.y).max(c.y).max(d.y);
        if try_cull_hull(min_x, min_y, max_x, max_y, a, d, cb, list) {
            continue;
        }
        let ux = 3.0 * b.x - 2.0 * a.x - d.x;
        let uy = 3.0 * b.y - 2.0 * a.y - d.y;
        let vx = 3.0 * c.x - a.x - 2.0 * d.x;
        let vy = 3.0 * c.y - a.y - 2.0 * d.y;
        let err_sq = (ux * ux + uy * uy).max(vx * vx + vy * vy);
        if depth >= MAX_CURVE_DEPTH || splits >= MAX_CURVE_SPLITS || err_sq <= LIMIT_SQ {
            clip_line(a, d, cb, list);
            continue;
        }
        splits += 1;
        let ab = a.mid(b);
        let bc = b.mid(c);
        let cd = c.mid(d);
        let abc = ab.mid(bc);
        let bcd = bc.mid(cd);
        let abcd = abc.mid(bcd);
        stack.push((abcd, bcd, cd, d, depth + 1));
        stack.push((a, ab, abc, abcd, depth + 1));
    }
}

fn clip_conic(p0: Pt, p1: Pt, p2: Pt, w: f64, cb: ClipBox, list: &mut EdgeList<'_>) {
    if w == f64::INFINITY {
        clip_line(p0, p1, cb, list);
        clip_line(p1, p2, cb, list);
        return;
    }
    if !w.is_finite() || w <= 0.0 {
        clip_line(p0, p2, cb, list);
        return;
    }
    let mut stack = Vec::with_capacity(16);
    stack.push((p0, p1, p2, w, 0u16));
    let mut splits = 0usize;
    while let Some((a, b, c, wt, depth)) = stack.pop() {
        let min_x = a.x.min(b.x).min(c.x);
        let max_x = a.x.max(b.x).max(c.x);
        let min_y = a.y.min(b.y).min(c.y);
        let max_y = a.y.max(b.y).max(c.y);
        if try_cull_hull(min_x, min_y, max_x, max_y, a, c, cb, list) {
            continue;
        }
        // Tight chord-deviation bound: (w / (1 + w)) * |b - mid(a, c)|.
        let scale = wt / (1.0 + wt);
        let dx = (b.x - 0.5 * (a.x + c.x)) * scale;
        let dy = (b.y - 0.5 * (a.y + c.y)) * scale;
        if depth >= MAX_CURVE_DEPTH
            || splits >= MAX_CURVE_SPLITS
            || dx * dx + dy * dy <= FLAT_TOL * FLAT_TOL
        {
            clip_line(a, c, cb, list);
            continue;
        }
        splits += 1;
        let inv = 1.0 / (1.0 + wt);
        let q0 = Pt { x: (a.x + wt * b.x) * inv, y: (a.y + wt * b.y) * inv };
        let q1 = Pt { x: (wt * b.x + c.x) * inv, y: (wt * b.y + c.y) * inv };
        let m = Pt {
            x: 0.5 * (a.x + 2.0 * wt * b.x + c.x) * inv,
            y: 0.5 * (a.y + 2.0 * wt * b.y + c.y) * inv,
        };
        let w_new = ((1.0 + wt) * 0.5).sqrt();
        stack.push((m, q1, c, w_new, depth + 1));
        stack.push((a, q0, m, w_new, depth + 1));
    }
}
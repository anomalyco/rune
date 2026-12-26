//! CoreGraphics' curve flattening (`aa_create`'s tolerances): coordinates are cast to f32,
//! then Beziers are halved in f64 until their squared second differences are within the
//! tolerance on both axes, and each accepted piece's endpoint is emitted as a line.

use super::{Cmd, Path, Point, f32p, lerp, split};

const QUAD_FLATNESS: f64 = 0.6400000000000001;
const CUBIC_FLATNESS: f64 = 0.07111111111111111;
/// Subdivision stops beyond this depth.
const MAX_DEPTH: u32 = 22;
/// Hard cap on emitted commands per flattened outline, matching `rune_svg::aaa`'s
/// `MAX_FLATTENED_SEGMENTS` limit to prevent hostile-input OOM.
pub const MAX_FLATTENED_SEGMENTS: usize = 262_144;

#[inline]
fn point_is_finite(p: Point) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

#[inline]
fn push_cmd(out: &mut Path, cmd: Cmd) -> bool {
    if out.len() >= MAX_FLATTENED_SEGMENTS {
        return false;
    }
    out.push(cmd);
    true
}

fn cubic(p: [Point; 4], depth: u32, out: &mut Path) -> bool {
    if !p.iter().copied().all(point_is_finite) {
        return false;
    }
    let mut flat = true;
    for k in 0..2 {
        let a = (p[0][k] + p[2][k]) - 2.0 * p[1][k];
        let b = (p[1][k] + p[3][k]) - 2.0 * p[2][k];
        let a2 = a * a;
        let b2 = b * b;
        if !(a2.is_finite() && b2.is_finite()) {
            return false;
        }
        if a2 > CUBIC_FLATNESS || b2 > CUBIC_FLATNESS {
            flat = false;
        }
    }
    if flat || depth > MAX_DEPTH {
        push_cmd(out, Cmd::Line(p[3]))
    } else {
        let (a, b) = split(p, 0.5);
        cubic(a, depth + 1, out) && cubic(b, depth + 1, out)
    }
}

fn quad(p: [Point; 3], depth: u32, out: &mut Path) -> bool {
    if !p.iter().copied().all(point_is_finite) {
        return false;
    }
    let mut flat = true;
    for k in 0..2 {
        let a = p[0][k] + p[2][k] - 2.0 * p[1][k];
        let a2 = a * a;
        if !a2.is_finite() {
            return false;
        }
        if a2 > QUAD_FLATNESS {
            flat = false;
        }
    }
    if flat || depth > MAX_DEPTH {
        push_cmd(out, Cmd::Line(p[2]))
    } else {
        let a = lerp(p[0], p[1], 0.5);
        let b = lerp(p[1], p[2], 0.5);
        let m = lerp(a, b, 0.5);
        quad([p[0], a, m], depth + 1, out) && quad([m, b, p[2]], depth + 1, out)
    }
}

/// `path` as moves, lines and closes only, written into `out` after clearing it.
///
/// Clears `out` and aborts early if any coordinate is non-finite (including after casting to
/// `f32`) or if flattening would exceed [`MAX_FLATTENED_SEGMENTS`].
pub fn flatten_into(path: &[Cmd], out: &mut Path) {
    out.clear();
    out.reserve(path.len().saturating_mul(4).min(MAX_FLATTENED_SEGMENTS));
    let mut cur = [0.0; 2];
    let mut first = cur;
    for c in path {
        let ok = match *c {
            Cmd::Move(p) => {
                cur = f32p(p);
                first = cur;
                point_is_finite(cur) && push_cmd(out, Cmd::Move(cur))
            }
            Cmd::Line(p) => {
                cur = f32p(p);
                point_is_finite(cur) && push_cmd(out, Cmd::Line(cur))
            }
            Cmd::Cubic(a, b, p) => {
                let end = f32p(p);
                let ok = cubic([cur, f32p(a), f32p(b), end], 0, out);
                cur = end;
                ok
            }
            Cmd::Quad(a, p) => {
                let end = f32p(p);
                let ok = quad([cur, f32p(a), end], 0, out);
                cur = end;
                ok
            }
            Cmd::Close => {
                cur = first;
                push_cmd(out, Cmd::Close)
            }
        };
        if !ok {
            out.clear();
            return;
        }
    }
}

/// `path` as moves, lines and closes only.
#[cfg(any(test, feature = "test-hooks"))]
pub fn flatten(path: &[Cmd]) -> Path {
    let mut out = Vec::new();
    flatten_into(path, &mut out);
    out
}

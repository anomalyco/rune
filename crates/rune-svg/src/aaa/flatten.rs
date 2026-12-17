//! Tight curve flattening (Wang + bounded De Casteljau) and exact curve extrema bounds
//! for [`super::Mask`].

use crate::geom::{Command, Point, Transform};
use crate::path_stroke::geom::AutoConicToQuads;
use crate::path_stroke::{PathBuf, Segment};

/// Flattening tolerance in device pixels (0.02 px <= 0.08 px preserves gentle glyph curves).
const FLAT_TOL: f32 = 0.02;
/// Hard cap on flattened line segments per rasterization to prevent hostile-input OOM.
pub(super) const MAX_FLATTENED_SEGMENTS: usize = 262_144;
/// Maximum Wang segments per curve leaf before iterative De Casteljau split.
const MAX_WANG_STEPS: u32 = 128;
/// Maximum De Casteljau split depth for extreme curves.
const MAX_SUBDIV_DEPTH: u8 = 10;

#[derive(Copy, Clone)]
pub(super) struct BoundsAcc {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    any: bool,
}

impl BoundsAcc {
    pub(super) fn new() -> Self {
        Self {
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
            any: false,
        }
    }

    #[inline]
    pub(super) fn include(&mut self, p: Point) {
        if p.x.is_finite() && p.y.is_finite() {
            self.any = true;
            self.min_x = self.min_x.min(p.x);
            self.max_x = self.max_x.max(p.x);
            self.min_y = self.min_y.min(p.y);
            self.max_y = self.max_y.max(p.y);
        }
    }

    fn include_quad(&mut self, p0: Point, p1: Point, p2: Point) {
        self.include(p0);
        self.include(p2);
        for axis in 0..2 {
            let (a, b, c) = if axis == 0 {
                (p0.x, p1.x, p2.x)
            } else {
                (p0.y, p1.y, p2.y)
            };
            let denom = a - 2.0 * b + c;
            if denom.abs() > 1e-12 {
                let t = (a - b) / denom;
                if t > 0.0 && t < 1.0 {
                    let mt = 1.0 - t;
                    self.include(Point::new(
                        mt * mt * p0.x + 2.0 * mt * t * p1.x + t * t * p2.x,
                        mt * mt * p0.y + 2.0 * mt * t * p1.y + t * t * p2.y,
                    ));
                }
            }
        }
    }

    fn include_cubic(&mut self, p0: Point, p1: Point, p2: Point, p3: Point) {
        self.include(p0);
        self.include(p3);
        let eval = |t: f32| {
            let mt = 1.0 - t;
            let mt2 = mt * mt;
            let t2 = t * t;
            Point::new(
                mt2 * mt * p0.x + 3.0 * mt2 * t * p1.x + 3.0 * mt * t2 * p2.x + t2 * t * p3.x,
                mt2 * mt * p0.y + 3.0 * mt2 * t * p1.y + 3.0 * mt * t2 * p2.y + t2 * t * p3.y,
            )
        };
        for axis in 0..2 {
            let (v0, v1, v2, v3) = if axis == 0 {
                (p0.x, p1.x, p2.x, p3.x)
            } else {
                (p0.y, p1.y, p2.y, p3.y)
            };
            let a = f64::from(-v0 + 3.0 * v1 - 3.0 * v2 + v3);
            let b = f64::from(v0 - 2.0 * v1 + v2);
            let c = f64::from(v1 - v0);
            if a.abs() < 1e-12 {
                if b.abs() > 1e-12 {
                    let t = (-c / (2.0 * b)) as f32;
                    if t > 0.0 && t < 1.0 {
                        self.include(eval(t));
                    }
                }
            } else {
                let disc = b * b - a * c;
                if disc >= 0.0 {
                    let s = disc.sqrt();
                    for root in [(-b - s) / a, (-b + s) / a] {
                        let t = root as f32;
                        if t > 0.0 && t < 1.0 {
                            self.include(eval(t));
                        }
                    }
                }
            }
        }
    }

    pub(super) fn include_segments(&mut self, segs: &[[f32; 4]]) {
        for &[x0, y0, x1, y1] in segs {
            self.include(Point::new(x0, y0));
            self.include(Point::new(x1, y1));
        }
    }

    pub(super) fn finish(self) -> Option<(f32, f32, f32, f32)> {
        self.any
            .then_some((self.min_x, self.min_y, self.max_x, self.max_y))
    }
}

#[inline]
fn map_pt(p: Point, tf: Option<Transform>) -> Point {
    match tf {
        Some(t) => t.transform_point(p),
        None => p,
    }
}

#[inline]
fn push_line(p0: Point, p1: Point, out: &mut Vec<[f32; 4]>) -> bool {
    if !(p0.x.is_finite() && p0.y.is_finite() && p1.x.is_finite() && p1.y.is_finite()) {
        return true;
    }
    if p0.y != p1.y {
        if out.len() >= MAX_FLATTENED_SEGMENTS {
            return false;
        }
        out.push([p0.x, p0.y, p1.x, p1.y]);
    }
    true
}

pub(super) fn flatten_commands(
    cmds: &[Command],
    tf: Option<Transform>,
    out: &mut Vec<[f32; 4]>,
    bounds: &mut BoundsAcc,
) -> bool {
    let mut start = map_pt(Point::ZERO, tf);
    let mut cur = start;
    let mut open = false;
    for &cmd in cmds {
        match cmd {
            Command::MoveTo(p) => {
                if open && cur != start && !push_line(cur, start, out) {
                    return false;
                }
                let p = map_pt(p, tf);
                start = p;
                cur = p;
                open = true;
            }
            Command::LineTo(p) => {
                let p = map_pt(p, tf);
                if !open {
                    open = true;
                }
                bounds.include(cur);
                bounds.include(p);
                if !push_line(cur, p, out) {
                    return false;
                }
                cur = p;
            }
            Command::QuadTo(c, p) => {
                let (c, p) = (map_pt(c, tf), map_pt(p, tf));
                if !open {
                    open = true;
                }
                bounds.include_quad(cur, c, p);
                if !flatten_quad(cur, c, p, out) {
                    return false;
                }
                cur = p;
            }
            Command::CurveTo(c1, c2, p) => {
                let (c1, c2, p) = (map_pt(c1, tf), map_pt(c2, tf), map_pt(p, tf));
                if !open {
                    open = true;
                }
                bounds.include_cubic(cur, c1, c2, p);
                if !flatten_cubic(cur, c1, c2, p, out) {
                    return false;
                }
                cur = p;
            }
            Command::Close => {
                if open && cur != start && !push_line(cur, start, out) {
                    return false;
                }
                cur = start;
                open = false;
            }
        }
    }
    if open && cur != start && !push_line(cur, start, out) {
        return false;
    }
    true
}

pub(super) fn flatten_path_buf(
    path: &PathBuf,
    tf: Option<Transform>,
    out: &mut Vec<[f32; 4]>,
    bounds: &mut BoundsAcc,
) -> bool {
    let mut start = map_pt(Point::ZERO, tf);
    let mut cur = start;
    let mut open = false;
    for seg in path.segments() {
        match seg {
            Segment::MoveTo(p) => {
                if open && cur != start && !push_line(cur, start, out) {
                    return false;
                }
                let p = map_pt(p, tf);
                start = p;
                cur = p;
                open = true;
            }
            Segment::LineTo(p) => {
                let p = map_pt(p, tf);
                if !open {
                    open = true;
                }
                bounds.include(cur);
                bounds.include(p);
                if !push_line(cur, p, out) {
                    return false;
                }
                cur = p;
            }
            Segment::QuadTo(c, p) => {
                let (c, p) = (map_pt(c, tf), map_pt(p, tf));
                if !open {
                    open = true;
                }
                bounds.include_quad(cur, c, p);
                if !flatten_quad(cur, c, p, out) {
                    return false;
                }
                cur = p;
            }
            Segment::CubicTo(c1, c2, p) => {
                let (c1, c2, p) = (map_pt(c1, tf), map_pt(c2, tf), map_pt(p, tf));
                if !open {
                    open = true;
                }
                bounds.include_cubic(cur, c1, c2, p);
                if !flatten_cubic(cur, c1, c2, p, out) {
                    return false;
                }
                cur = p;
            }
            Segment::ConicTo(c, p, w) => {
                let (c, p) = (map_pt(c, tf), map_pt(p, tf));
                if !open {
                    open = true;
                }
                if let Some(quads) = AutoConicToQuads::compute(cur, c, p, w, 0.25) {
                    let mut idx = 1;
                    let mut prev = cur;
                    for _ in 0..quads.len {
                        let qc = quads.points[idx];
                        let qp = quads.points[idx + 1];
                        bounds.include_quad(prev, qc, qp);
                        if !flatten_quad(prev, qc, qp, out) {
                            return false;
                        }
                        prev = qp;
                        idx += 2;
                    }
                    cur = p;
                } else {
                    bounds.include_quad(cur, c, p);
                    if !flatten_quad(cur, c, p, out) {
                        return false;
                    }
                    cur = p;
                }
            }
            Segment::Close => {
                if open && cur != start && !push_line(cur, start, out) {
                    return false;
                }
                cur = start;
                open = false;
            }
        }
    }
    if open && cur != start && !push_line(cur, start, out) {
        return false;
    }
    true
}

fn flatten_quad(p0: Point, p1: Point, p2: Point, out: &mut Vec<[f32; 4]>) -> bool {
    if !(p0.x.is_finite()
        && p0.y.is_finite()
        && p1.x.is_finite()
        && p1.y.is_finite()
        && p2.x.is_finite()
        && p2.y.is_finite())
    {
        return true;
    }
    let dx = p0.x - 2.0 * p1.x + p2.x;
    let dy = p0.y - 2.0 * p1.y + p2.y;
    let err_sq = dx * dx + dy * dy;
    let thresh = 4.0 * FLAT_TOL;
    if err_sq <= thresh * thresh {
        return push_line(p0, p2, out);
    }
    let n_f = (err_sq.sqrt() / thresh).sqrt().ceil();
    if n_f <= MAX_WANG_STEPS as f32 {
        let n = (n_f as u32).max(2);
        let inv = 1.0 / n as f32;
        let mut prev = p0;
        for i in 1..n {
            let t = i as f32 * inv;
            let mt = 1.0 - t;
            let q = Point::new(
                mt * mt * p0.x + 2.0 * mt * t * p1.x + t * t * p2.x,
                mt * mt * p0.y + 2.0 * mt * t * p1.y + t * t * p2.y,
            );
            if !push_line(prev, q, out) {
                return false;
            }
            prev = q;
        }
        return push_line(prev, p2, out);
    }

    let mut stack = [(Point::ZERO, Point::ZERO, Point::ZERO, 0u8); 32];
    let mut sp = 1usize;
    stack[0] = (p0, p1, p2, 0);
    while sp > 0 {
        sp -= 1;
        let (a, b, c, depth) = stack[sp];
        let ddx = a.x - 2.0 * b.x + c.x;
        let ddy = a.y - 2.0 * b.y + c.y;
        if depth >= MAX_SUBDIV_DEPTH
            || ddx * ddx + ddy * ddy <= thresh * thresh
            || sp + 2 > stack.len()
        {
            if !push_line(a, c, out) {
                return false;
            }
            continue;
        }
        let ab = Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
        let bc = Point::new((b.x + c.x) * 0.5, (b.y + c.y) * 0.5);
        let mid = Point::new((ab.x + bc.x) * 0.5, (ab.y + bc.y) * 0.5);
        stack[sp] = (mid, bc, c, depth + 1);
        stack[sp + 1] = (a, ab, mid, depth + 1);
        sp += 2;
    }
    true
}

fn flatten_cubic(p0: Point, p1: Point, p2: Point, p3: Point, out: &mut Vec<[f32; 4]>) -> bool {
    if !(p0.x.is_finite()
        && p0.y.is_finite()
        && p1.x.is_finite()
        && p1.y.is_finite()
        && p2.x.is_finite()
        && p2.y.is_finite()
        && p3.x.is_finite()
        && p3.y.is_finite())
    {
        return true;
    }
    let d1x = p0.x - 2.0 * p1.x + p2.x;
    let d1y = p0.y - 2.0 * p1.y + p2.y;
    let d2x = p1.x - 2.0 * p2.x + p3.x;
    let d2y = p1.y - 2.0 * p2.y + p3.y;
    let max_sq = (d1x * d1x + d1y * d1y).max(d2x * d2x + d2y * d2y);
    let thresh = FLAT_TOL / 0.75;
    if max_sq <= thresh * thresh {
        return push_line(p0, p3, out);
    }
    let n_f = (max_sq.sqrt() / thresh).sqrt().ceil();
    if n_f <= MAX_WANG_STEPS as f32 {
        let n = (n_f as u32).max(2);
        let inv = 1.0 / n as f32;
        let mut prev = p0;
        for i in 1..n {
            let t = i as f32 * inv;
            let mt = 1.0 - t;
            let mt2 = mt * mt;
            let t2 = t * t;
            let q = Point::new(
                mt2 * mt * p0.x + 3.0 * mt2 * t * p1.x + 3.0 * mt * t2 * p2.x + t2 * t * p3.x,
                mt2 * mt * p0.y + 3.0 * mt2 * t * p1.y + 3.0 * mt * t2 * p2.y + t2 * t * p3.y,
            );
            if !push_line(prev, q, out) {
                return false;
            }
            prev = q;
        }
        return push_line(prev, p3, out);
    }

    let mut stack = [(Point::ZERO, Point::ZERO, Point::ZERO, Point::ZERO, 0u8); 32];
    let mut sp = 1usize;
    stack[0] = (p0, p1, p2, p3, 0);
    while sp > 0 {
        sp -= 1;
        let (a, b, c, d, depth) = stack[sp];
        let x1 = a.x - 2.0 * b.x + c.x;
        let y1 = a.y - 2.0 * b.y + c.y;
        let x2 = b.x - 2.0 * c.x + d.x;
        let y2 = b.y - 2.0 * c.y + d.y;
        let msq = (x1 * x1 + y1 * y1).max(x2 * x2 + y2 * y2);
        if depth >= MAX_SUBDIV_DEPTH || msq <= thresh * thresh || sp + 2 > stack.len() {
            if !push_line(a, d, out) {
                return false;
            }
            continue;
        }
        let ab = Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
        let bc = Point::new((b.x + c.x) * 0.5, (b.y + c.y) * 0.5);
        let cd = Point::new((c.x + d.x) * 0.5, (c.y + d.y) * 0.5);
        let abc = Point::new((ab.x + bc.x) * 0.5, (ab.y + bc.y) * 0.5);
        let bcd = Point::new((bc.x + cd.x) * 0.5, (bc.y + cd.y) * 0.5);
        let mid = Point::new((abc.x + bcd.x) * 0.5, (abc.y + bcd.y) * 0.5);
        stack[sp] = (mid, bcd, cd, d, depth + 1);
        stack[sp + 1] = (a, ab, abc, mid, depth + 1);
        sp += 2;
    }
    true
}

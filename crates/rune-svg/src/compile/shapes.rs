//! SVG path `d` parser (all 20 commands + W3C elliptical arc-to-cubic), basic shapes
//! (`rect`, `circle`, `ellipse`, `line`, `polyline`, `polygon`), and SVG `transform` parser.

use crate::geom::{Point, Transform};

use crate::path_stroke::{PathBuf, PathBuilder, Rect};
use crate::xml::{Length, NodeId, XmlDoc};

/// Composes `parent` after `child` (`p -> child(p) -> parent(child(p))`), matching SVG matrix order `parent * child`.
#[inline]
pub(crate) fn concat_tf(parent: Transform, child: Transform) -> Transform {
    Transform::new(
        child.xx * parent.xx + child.xy * parent.yx,
        child.xx * parent.xy + child.xy * parent.yy,
        child.yx * parent.xx + child.yy * parent.yx,
        child.yx * parent.xy + child.yy * parent.yy,
        child.x * parent.xx + child.y * parent.yx + parent.x,
        child.x * parent.xy + child.y * parent.yy + parent.y,
    )
}

/// Applies `t` to a point `(x, y)` matching `Transform` layout (`x' = x*xx + y*yx + t.x`).
#[inline]
pub(crate) fn map_pt(t: Transform, x: f32, y: f32) -> (f32, f32) {
    (x * t.xx + y * t.yx + t.x, x * t.xy + y * t.yy + t.y)
}

/// Inverts an affine `Transform`, returning `None` if singular or non-finite.
pub(crate) fn invert_tf(t: Transform) -> Option<Transform> {
    let det = f64::from(t.xx) * f64::from(t.yy) - f64::from(t.xy) * f64::from(t.yx);
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    let xx = (f64::from(t.yy) * inv_det) as f32;
    let xy = (-f64::from(t.xy) * inv_det) as f32;
    let yx = (-f64::from(t.yx) * inv_det) as f32;
    let yy = (f64::from(t.xx) * inv_det) as f32;
    let x = ((f64::from(t.yx) * f64::from(t.y) - f64::from(t.yy) * f64::from(t.x)) * inv_det) as f32;
    let y = ((f64::from(t.xy) * f64::from(t.x) - f64::from(t.xx) * f64::from(t.y)) * inv_det) as f32;
    if !(xx.is_finite() && xy.is_finite() && yx.is_finite() && yy.is_finite() && x.is_finite() && y.is_finite()) {
        return None;
    }
    Some(Transform::new(xx, xy, yx, yy, x, y))
}

/// Transforms an axis-aligned rectangle `[min_x, min_y, max_x, max_y]` by `t`, returning its AABB.
pub(crate) fn transform_rect_aabb(t: Transform, r: [f32; 4]) -> [f32; 4] {
    let corners = [
        map_pt(t, r[0], r[1]),
        map_pt(t, r[2], r[1]),
        map_pt(t, r[0], r[3]),
        map_pt(t, r[2], r[3]),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in corners {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    [min_x, min_y, max_x, max_y]
}

/// Scale magnitude `(sx, sy)` of `t` (column vector lengths).
#[inline]
pub(crate) fn tf_scale(t: Transform) -> (f32, f32) {
    let sx = (t.xx * t.xx + t.xy * t.xy).sqrt();
    let sy = (t.yx * t.yx + t.yy * t.yy).sqrt();
    (sx, sy)
}

/// Normalized SVG viewport diagonal `sqrt(w^2 + h^2) / sqrt(2)`, computed in `f64`.
#[inline]
pub(crate) fn viewport_diag(vp: [f32; 2]) -> f32 {
    let d = f64::from(vp[0]).hypot(f64::from(vp[1])) / core::f64::consts::SQRT_2;
    if d.is_finite() { d.min(f64::from(f32::MAX)) as f32 } else { d as f32 }
}

#[inline]
fn tf_is_finite(t: Transform) -> bool {
    t.xx.is_finite() && t.xy.is_finite() && t.yx.is_finite() && t.yy.is_finite() && t.x.is_finite() && t.y.is_finite()
}

/// Parses an SVG `transform="..."` attribute list into a single `Transform`.
pub(crate) fn parse_transform(raw: &str) -> Transform {
    let mut acc = Transform::IDENTITY;
    let bytes = raw.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let name = &raw[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'(') {
            break;
        }
        i += 1;
        let args_start = i;
        while i < bytes.len() && bytes[i] != b')' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let args_str = &raw[args_start..i];
        i += 1;
        let mut cur = NumCursor::new(args_str);
        let mut nums = Vec::new();
        while let Some(v) = cur.next_f32() {
            nums.push(v);
        }
        cur.skip_sep();
        if cur.peek().is_some() {
            return Transform::IDENTITY;
        }
        let t = match name {
            "matrix" if nums.len() == 6 => {
                Transform::new(nums[0], nums[1], nums[2], nums[3], nums[4], nums[5])
            }
            "translate" if nums.len() == 1 => Transform::new(1.0, 0.0, 0.0, 1.0, nums[0], 0.0),
            "translate" if nums.len() == 2 => Transform::new(1.0, 0.0, 0.0, 1.0, nums[0], nums[1]),
            "scale" if nums.len() == 1 => Transform::new(nums[0], 0.0, 0.0, nums[0], 0.0, 0.0),
            "scale" if nums.len() == 2 => Transform::new(nums[0], 0.0, 0.0, nums[1], 0.0, 0.0),
            "rotate" if nums.len() == 1 => {
                let rad = nums[0].to_radians();
                let (s, c) = rad.sin_cos();
                Transform::new(c, s, -s, c, 0.0, 0.0)
            }
            "rotate" if nums.len() == 3 => {
                let rad = nums[0].to_radians();
                let (s, c) = rad.sin_cos();
                let (cx, cy) = (nums[1], nums[2]);
                Transform::new(c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy)
            }
            "skewX" if nums.len() == 1 => {
                Transform::new(1.0, 0.0, nums[0].to_radians().tan(), 1.0, 0.0, 0.0)
            }
            "skewY" if nums.len() == 1 => {
                Transform::new(1.0, nums[0].to_radians().tan(), 0.0, 1.0, 0.0, 0.0)
            }
            _ => continue,
        };
        let next = concat_tf(acc, t);
        if !tf_is_finite(t) || !tf_is_finite(next) {
            return Transform::IDENTITY;
        }
        acc = next;
    }
    acc
}

/// Parses a comma/whitespace/sign-delimited list of SVG floating-point numbers.
pub(crate) fn parse_number_list(raw: &str) -> Vec<f32> {
    let mut out = Vec::new();
    let mut cur = NumCursor::new(raw);
    while let Some(v) = cur.next_f32() {
        out.push(v);
    }
    out
}

/// Zero-alloc SVG number & arc-flag cursor handling compact SVG syntax (`-1.5.5`, `1e-3`, `01`).
pub(crate) struct NumCursor<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

impl<'a> NumCursor<'a> {
    pub(crate) fn new(s: &'a str) -> Self {
        Self {
            s,
            b: s.as_bytes(),
            i: 0,
        }
    }

    pub(crate) fn skip_sep(&mut self) {
        while self.i < self.b.len() && (self.b[self.i].is_ascii_whitespace() || self.b[self.i] == b',') {
            self.i += 1;
        }
    }

    pub(crate) fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    pub(crate) fn bump(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.i += 1;
        Some(c)
    }

    pub(crate) fn next_flag(&mut self) -> Option<bool> {
        self.skip_sep();
        match self.peek()? {
            b'0' => {
                self.i += 1;
                Some(false)
            }
            b'1' => {
                self.i += 1;
                Some(true)
            }
            _ => None,
        }
    }

    pub(crate) fn next_f32(&mut self) -> Option<f32> {
        self.skip_sep();
        let start = self.i;
        if self.i >= self.b.len() {
            return None;
        }
        if matches!(self.b[self.i], b'+' | b'-') {
            self.i += 1;
        }
        let mut has_digits = false;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            has_digits = true;
            self.i += 1;
        }
        if self.i < self.b.len() && self.b[self.i] == b'.' {
            self.i += 1;
            while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
                has_digits = true;
                self.i += 1;
            }
        }
        if !has_digits {
            self.i = start;
            return None;
        }
        if self.i < self.b.len() && matches!(self.b[self.i], b'e' | b'E') {
            let exp_pos = self.i;
            self.i += 1;
            if self.i < self.b.len() && matches!(self.b[self.i], b'+' | b'-') {
                self.i += 1;
            }
            let dstart = self.i;
            while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
                self.i += 1;
            }
            if self.i == dstart {
                self.i = exp_pos;
            }
        }
        let v: f32 = self.s[start..self.i].parse().ok()?;
        if !v.is_finite() {
            self.i = start;
            return None;
        }
        Some(v)
    }
}

/// Parses an SVG `<path d="...">` string supporting all 20 SVG path commands into a [`PathBuf`].
pub(crate) fn parse_path_d(d: &str) -> Option<PathBuf> {
    let mut pb = PathBuilder::new();
    let mut cur = NumCursor::new(d);
    let mut cmd = 0u8;
    let mut cx = 0.0f32;
    let mut cy = 0.0f32;
    let mut sx = 0.0f32;
    let mut sy = 0.0f32;
    let mut last_cubic_ctrl: Option<(f32, f32)> = None;
    let mut last_quad_ctrl: Option<(f32, f32)> = None;

    loop {
        cur.skip_sep();
        let Some(ch) = cur.peek() else { break };
        if ch.is_ascii_alphabetic() {
            cmd = cur.bump()?;
        } else if cmd == 0 {
            break;
        }
        match cmd {
            b'M' | b'm' => {
                let (Some(x), Some(y)) = (cur.next_f32(), cur.next_f32()) else {
                    break;
                };
                if cmd == b'm' {
                    cx += x;
                    cy += y;
                } else {
                    cx = x;
                    cy = y;
                }
                sx = cx;
                sy = cy;
                pb.move_to(cx, cy);
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
                // Subsequent coordinate pairs after M/m are implicit L/l.
                cmd = if cmd == b'm' { b'l' } else { b'L' };
            }
            b'L' | b'l' => {
                let (Some(x), Some(y)) = (cur.next_f32(), cur.next_f32()) else {
                    break;
                };
                if cmd == b'l' {
                    cx += x;
                    cy += y;
                } else {
                    cx = x;
                    cy = y;
                }
                pb.line_to(cx, cy);
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'H' | b'h' => {
                let Some(x) = cur.next_f32() else { break };
                cx = if cmd == b'h' { cx + x } else { x };
                pb.line_to(cx, cy);
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'V' | b'v' => {
                let Some(y) = cur.next_f32() else { break };
                cy = if cmd == b'v' { cy + y } else { y };
                pb.line_to(cx, cy);
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'C' | b'c' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_f32(),
                ) else {
                    break;
                };
                let (ax1, ay1, ax2, ay2, ax, ay) = if cmd == b'c' {
                    (cx + x1, cy + y1, cx + x2, cy + y2, cx + x, cy + y)
                } else {
                    (x1, y1, x2, y2, x, y)
                };
                pb.cubic_to(ax1, ay1, ax2, ay2, ax, ay);
                last_cubic_ctrl = Some((ax2, ay2));
                last_quad_ctrl = None;
                cx = ax;
                cy = ay;
            }
            b'S' | b's' => {
                let (Some(x2), Some(y2), Some(x), Some(y)) = (
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_f32(),
                ) else {
                    break;
                };
                let (ax1, ay1) = match last_cubic_ctrl {
                    Some((px, py)) => (2.0 * cx - px, 2.0 * cy - py),
                    None => (cx, cy),
                };
                let (ax2, ay2, ax, ay) = if cmd == b's' {
                    (cx + x2, cy + y2, cx + x, cy + y)
                } else {
                    (x2, y2, x, y)
                };
                pb.cubic_to(ax1, ay1, ax2, ay2, ax, ay);
                last_cubic_ctrl = Some((ax2, ay2));
                last_quad_ctrl = None;
                cx = ax;
                cy = ay;
            }
            b'Q' | b'q' => {
                let (Some(x1), Some(y1), Some(x), Some(y)) = (
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_f32(),
                ) else {
                    break;
                };
                let (ax1, ay1, ax, ay) = if cmd == b'q' {
                    (cx + x1, cy + y1, cx + x, cy + y)
                } else {
                    (x1, y1, x, y)
                };
                pb.quad_to(ax1, ay1, ax, ay);
                last_quad_ctrl = Some((ax1, ay1));
                last_cubic_ctrl = None;
                cx = ax;
                cy = ay;
            }
            b'T' | b't' => {
                let (Some(x), Some(y)) = (cur.next_f32(), cur.next_f32()) else {
                    break;
                };
                let (ax1, ay1) = match last_quad_ctrl {
                    Some((px, py)) => (2.0 * cx - px, 2.0 * cy - py),
                    None => (cx, cy),
                };
                let (ax, ay) = if cmd == b't' {
                    (cx + x, cy + y)
                } else {
                    (x, y)
                };
                pb.quad_to(ax1, ay1, ax, ay);
                last_quad_ctrl = Some((ax1, ay1));
                last_cubic_ctrl = None;
                cx = ax;
                cy = ay;
            }
            b'A' | b'a' => {
                let (
                    Some(rx),
                    Some(ry),
                    Some(x_rot),
                    Some(large_arc),
                    Some(sweep),
                    Some(x),
                    Some(y),
                ) = (
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_f32(),
                    cur.next_flag(),
                    cur.next_flag(),
                    cur.next_f32(),
                    cur.next_f32(),
                )
                else {
                    break;
                };
                let (ax, ay) = if cmd == b'a' {
                    (cx + x, cy + y)
                } else {
                    (x, y)
                };
                emit_svg_arc(&mut pb, cx, cy, rx, ry, x_rot, large_arc, sweep, ax, ay);
                cx = ax;
                cy = ay;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'Z' | b'z' => {
                pb.close();
                cx = sx;
                cy = sy;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
                cmd = 0;
            }
            _ => break,
        }
    }
    pb.finish()
}

/// Converts an SVG elliptical arc (W3C SVG 1.1 Implementation Notes F.6.5/F.6.6) into cubic Beziers.
fn emit_svg_arc(
    pb: &mut PathBuilder,
    x1: f32,
    y1: f32,
    rx_in: f32,
    ry_in: f32,
    phi_deg: f32,
    large_arc: bool,
    sweep: bool,
    x2: f32,
    y2: f32,
) {
    let (x1, y1, x2, y2) = (f64::from(x1), f64::from(y1), f64::from(x2), f64::from(y2));
    if (x1 - x2).abs() < 1e-9 && (y1 - y2).abs() < 1e-9 {
        return;
    }
    let mut rx = f64::from(rx_in).abs();
    let mut ry = f64::from(ry_in).abs();
    if rx < 1e-9 || ry < 1e-9 {
        pb.line_to(x2 as f32, y2 as f32);
        return;
    }
    let phi = f64::from(phi_deg).to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();

    let dx2 = (x1 - x2) * 0.5;
    let dy2 = (y1 - y2) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    let rx_sq = rx * rx;
    let ry_sq = ry * ry;
    let x1p_sq = x1p * x1p;
    let y1p_sq = y1p * y1p;

    let lambda = x1p_sq / rx_sq + y1p_sq / ry_sq;
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let rx_sq = rx * rx;
    let ry_sq = ry * ry;

    let num = (rx_sq * ry_sq - rx_sq * y1p_sq - ry_sq * x1p_sq).max(0.0);
    let den = rx_sq * y1p_sq + ry_sq * x1p_sq;
    let factor = if den > 1e-18 {
        (num / den).sqrt() * if large_arc == sweep { -1.0 } else { 1.0 }
    } else {
        0.0
    };
    let cxp = factor * (rx * y1p / ry);
    let cyp = factor * (-ry * x1p / rx);

    let cx = cos_phi * cxp - sin_phi * cyp + (x1 + x2) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (y1 + y2) * 0.5;

    let vec_angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt().max(1e-18);
        let mut ang = (dot / len).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 {
            ang = -ang;
        }
        ang
    };

    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = vec_angle(1.0, 0.0, ux, uy);
    let mut dtheta = vec_angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f64::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f64::consts::TAU;
    }

    let segs = (dtheta.abs() / std::f64::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    let delta = dtheta / segs as f64;
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    let mut t = theta1;
    for _ in 0..segs {
        let t_next = t + delta;
        let (st1, ct1) = t.sin_cos();
        let (st2, ct2) = t_next.sin_cos();

        let p1x = ct1 - alpha * st1;
        let p1y = st1 + alpha * ct1;
        let p2x = ct2 + alpha * st2;
        let p2y = st2 - alpha * ct2;

        let to_world = |px: f64, py: f64| -> (f32, f32) {
            let ex = px * rx;
            let ey = py * ry;
            (
                (cos_phi * ex - sin_phi * ey + cx) as f32,
                (sin_phi * ex + cos_phi * ey + cy) as f32,
            )
        };
        let (c1x, c1y) = to_world(p1x, p1y);
        let (c2x, c2y) = to_world(p2x, p2y);
        let (ex, ey) = to_world(ct2, st2);
        pb.cubic_to(c1x, c1y, c2x, c2y, ex, ey);
        t = t_next;
    }
}

#[inline]
fn finite_span(lo: f32, size: f32) -> bool {
    lo.is_finite() && size.is_finite() && size > 0.0 && (lo + size).is_finite()
}

#[inline]
fn finite_radius(c: f32, r: f32) -> bool {
    c.is_finite() && r.is_finite() && r > 0.0 && (c - r).is_finite() && (c + r).is_finite() && (r + r).is_finite()
}

/// Builds a `<rect>` path resolving SVG lengths against `(vp_w, vp_h, font_size)`.
pub(crate) fn build_rect(
    x: Option<&str>,
    y: Option<&str>,
    w: Option<&str>,
    h: Option<&str>,
    rx: Option<&str>,
    ry: Option<&str>,
    vp: [f32; 2],
    font_size: f32,
) -> Option<PathBuf> {
    let x = x.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[0], font_size));
    let y = y.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[1], font_size));
    let w = w.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[0], font_size));
    let h = h.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[1], font_size));
    if !finite_span(x, w) || !finite_span(y, h) {
        return None;
    }
    let rx_raw = rx.and_then(Length::parse).map(|l| l.resolve(vp[0], font_size));
    let ry_raw = ry.and_then(Length::parse).map(|l| l.resolve(vp[1], font_size));
    let (mut rx_v, mut ry_v) = match (rx_raw, ry_raw) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) => (a, a),
        (None, Some(b)) => (b, b),
        (None, None) => (0.0, 0.0),
    };
    if !rx_v.is_finite() || !ry_v.is_finite() {
        return None;
    }
    if rx_v < 0.0 || ry_v < 0.0 {
        rx_v = 0.0;
        ry_v = 0.0;
    }
    rx_v = rx_v.min(w * 0.5);
    ry_v = ry_v.min(h * 0.5);
    let mut pb = PathBuilder::new();
    if rx_v <= 0.0 || ry_v <= 0.0 {
        pb.move_to(x, y);
        pb.line_to(x + w, y);
        pb.line_to(x + w, y + h);
        pb.line_to(x, y + h);
        pb.close();
    } else if (rx_v - ry_v).abs() < 1e-5 {
        pb.push_round_rect(Point::new(x, y), Point::new(x + w, y + h), rx_v);
    } else {
        // Elliptical rounded corners using cubic kappa approximation.
        const K: f32 = 0.5522848;
        let kx = rx_v * K;
        let ky = ry_v * K;
        let (x1, y1) = (x + w, y + h);
        pb.move_to(x + rx_v, y);
        pb.line_to(x1 - rx_v, y);
        pb.cubic_to(x1 - rx_v + kx, y, x1, y + ry_v - ky, x1, y + ry_v);
        pb.line_to(x1, y1 - ry_v);
        pb.cubic_to(x1, y1 - ry_v + ky, x1 - rx_v + kx, y1, x1 - rx_v, y1);
        pb.line_to(x + rx_v, y1);
        pb.cubic_to(x + rx_v - kx, y1, x, y1 - ry_v + ky, x, y1 - ry_v);
        pb.line_to(x, y + ry_v);
        pb.cubic_to(x, y + ry_v - ky, x + rx_v - kx, y, x + rx_v, y);
        pb.close();
    }
    pb.finish()
}

/// Builds a `<circle>` path.
pub(crate) fn build_circle(
    cx: Option<&str>,
    cy: Option<&str>,
    r: Option<&str>,
    vp: [f32; 2],
    font_size: f32,
) -> Option<PathBuf> {
    let diag = viewport_diag(vp);
    let cx = cx.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[0], font_size));
    let cy = cy.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[1], font_size));
    let r = r.and_then(Length::parse).map_or(0.0, |l| l.resolve(diag, font_size));
    if !finite_radius(cx, r) || !finite_radius(cy, r) {
        return None;
    }
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, r);
    pb.finish()
}

/// Builds an `<ellipse>` path.
pub(crate) fn build_ellipse(
    cx: Option<&str>,
    cy: Option<&str>,
    rx: Option<&str>,
    ry: Option<&str>,
    vp: [f32; 2],
    font_size: f32,
) -> Option<PathBuf> {
    let cx = cx.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[0], font_size));
    let cy = cy.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[1], font_size));
    let rx = rx.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[0], font_size));
    let ry = ry.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[1], font_size));
    if !finite_radius(cx, rx) || !finite_radius(cy, ry) {
        return None;
    }
    let rect = Rect::from_xywh(cx - rx, cy - ry, rx * 2.0, ry * 2.0)?;
    let mut pb = PathBuilder::new();
    pb.push_oval(rect);
    pb.finish()
}

/// Builds a `<line>` path.
pub(crate) fn build_line(
    x1: Option<&str>,
    y1: Option<&str>,
    x2: Option<&str>,
    y2: Option<&str>,
    vp: [f32; 2],
    font_size: f32,
) -> Option<PathBuf> {
    let x1 = x1.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[0], font_size));
    let y1 = y1.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[1], font_size));
    let x2 = x2.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[0], font_size));
    let y2 = y2.and_then(Length::parse).map_or(0.0, |l| l.resolve(vp[1], font_size));
    if !(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite() && (x2 - x1).is_finite() && (y2 - y1).is_finite()) {
        return None;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(x1, y1);
    pb.line_to(x2, y2);
    pb.finish()
}

/// Builds a `<polyline>` (`close = false`) or `<polygon>` (`close = true`) path.
pub(crate) fn build_poly(points: &str, close: bool) -> Option<PathBuf> {
    let nums = parse_number_list(points);
    if nums.len() < 4 {
        return None;
    }
    let mut pb = PathBuilder::new();
    let pairs = nums.len() / 2;
    pb.move_to(nums[0], nums[1]);
    for i in 1..pairs {
        pb.line_to(nums[i * 2], nums[i * 2 + 1]);
    }
    if close {
        pb.close();
    }
    pb.finish()
}
fn has_non_finite_attr(doc: &XmlDoc, node: NodeId, attrs: &[&str]) -> bool {
    attrs.iter().any(|&name| {
        doc.attr(node, name).is_some_and(|raw| {
            let t = raw.trim().trim_start_matches(['+', '-']);
            t.eq_ignore_ascii_case("nan")
                || t.eq_ignore_ascii_case("inf")
                || t.eq_ignore_ascii_case("infinity")
        })
    })
}

pub(crate) fn build_shape(doc: &XmlDoc, node: NodeId, tag: &str, vp: [f32; 2], font_size: f32) -> Option<PathBuf> {
    match tag {
        "path" => doc.attr(node, "d").and_then(parse_path_d),
        "rect" if has_non_finite_attr(doc, node, &["x", "y", "width", "height", "rx", "ry"]) => None,
        "circle" if has_non_finite_attr(doc, node, &["cx", "cy", "r"]) => None,
        "ellipse" if has_non_finite_attr(doc, node, &["cx", "cy", "rx", "ry"]) => None,
        "line" if has_non_finite_attr(doc, node, &["x1", "y1", "x2", "y2"]) => None,
        "rect" => build_rect(
            doc.attr(node, "x"),
            doc.attr(node, "y"),
            doc.attr(node, "width"),
            doc.attr(node, "height"),
            doc.attr(node, "rx"),
            doc.attr(node, "ry"),
            vp,
            font_size,
        ),
        "circle" => build_circle(
            doc.attr(node, "cx"),
            doc.attr(node, "cy"),
            doc.attr(node, "r"),
            vp,
            font_size,
        ),
        "ellipse" => build_ellipse(
            doc.attr(node, "cx"),
            doc.attr(node, "cy"),
            doc.attr(node, "rx"),
            doc.attr(node, "ry"),
            vp,
            font_size,
        ),
        "line" => build_line(
            doc.attr(node, "x1"),
            doc.attr(node, "y1"),
            doc.attr(node, "x2"),
            doc.attr(node, "y2"),
            vp,
            font_size,
        ),
        "polyline" => doc.attr(node, "points").and_then(|p| build_poly(p, false)),
        "polygon" => doc.attr(node, "points").and_then(|p| build_poly(p, true)),
        _ => None,
    }
}

//! Object bounding boxes for SVG clip paths, including curve extrema and transformed groups.

use rune_svg::Transform;

use crate::icon::convex::{self, El, V};
use crate::icon::{NON_RENDERING, attr, ctm_is_safe, element_path, num, then, transform};

use super::{MAX_SCAN_DEPTH, MAX_SCAN_ELEMENTS, is_shape_tag, next_tag};

/// Axis-aligned bounding box in user units.
#[derive(Clone, Copy, Debug)]
pub(in crate::icon) struct BBox {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl BBox {
    fn empty() -> Self {
        Self { min_x: f32::INFINITY, min_y: f32::INFINITY, max_x: f32::NEG_INFINITY, max_y: f32::NEG_INFINITY }
    }

    fn include_xy(&mut self, x: f32, y: f32) {
        if x.is_finite() && y.is_finite() {
            self.min_x = self.min_x.min(x);
            self.min_y = self.min_y.min(y);
            self.max_x = self.max_x.max(x);
            self.max_y = self.max_y.max(y);
        }
    }

    fn include(&mut self, p: V) {
        self.include_xy(p.x, p.y);
    }

    fn union(&mut self, other: BBox) {
        if other.min_x <= other.max_x && other.min_y <= other.max_y {
            self.min_x = self.min_x.min(other.min_x);
            self.min_y = self.min_y.min(other.min_y);
            self.max_x = self.max_x.max(other.max_x);
            self.max_y = self.max_y.max(other.max_y);
        }
    }

    fn is_non_empty(self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
            && self.max_x > self.min_x
            && self.max_y > self.min_y
    }

    pub(in crate::icon) fn to_transform(self) -> Option<Transform> {
        self.is_non_empty()
            .then(|| Transform::new(self.max_x - self.min_x, 0.0, 0.0, self.max_y - self.min_y, self.min_x, self.min_y))
    }
}

pub(super) fn is_degenerate_shape(el: &str) -> bool {
    let tag = el.trim_start_matches('<').split_whitespace().next().unwrap_or("").trim_end_matches('/');
    match tag {
        "rect" => num(el, "width") <= 0.0 || num(el, "height") <= 0.0,
        "circle" => num(el, "r") <= 0.0,
        "ellipse" => num(el, "rx") <= 0.0 || num(el, "ry") <= 0.0,
        "line" => true,
        _ => false,
    }
}

/// Exact object bounding box of a single shape element in its own local user coordinates.
pub(in crate::icon) fn shape_bbox(el: &str, els: &[El]) -> Option<BBox> {
    let tag = el.trim_start_matches('<').split_whitespace().next()?.trim_end_matches('/');
    match tag {
        "rect" => {
            let (x, y, w, h) = (num(el, "x"), num(el, "y"), num(el, "width"), num(el, "height"));
            (w > 0.0 && h > 0.0).then_some(BBox { min_x: x, min_y: y, max_x: x + w, max_y: y + h })
        }
        "circle" => {
            let (cx, cy, r) = (num(el, "cx"), num(el, "cy"), num(el, "r"));
            (r > 0.0).then_some(BBox { min_x: cx - r, min_y: cy - r, max_x: cx + r, max_y: cy + r })
        }
        "ellipse" => {
            let (cx, cy, rx, ry) = (num(el, "cx"), num(el, "cy"), num(el, "rx"), num(el, "ry"));
            (rx > 0.0 && ry > 0.0).then_some(BBox { min_x: cx - rx, min_y: cy - ry, max_x: cx + rx, max_y: cy + ry })
        }
        "line" => {
            let (x1, y1, x2, y2) = (num(el, "x1"), num(el, "y1"), num(el, "x2"), num(el, "y2"));
            Some(BBox { min_x: x1.min(x2), min_y: y1.min(y2), max_x: x1.max(x2), max_y: y1.max(y2) })
        }
        "path" | "polyline" | "polygon" => path_bbox(els),
        _ => None,
    }
}

/// Tight bounding box of a parsed Skia path (`El` slice) including curve extrema.
fn path_bbox(els: &[El]) -> Option<BBox> {
    let mut b = BBox::empty();
    let mut cur = V::new(0.0, 0.0);
    let mut start = cur;
    let mut has_any = false;
    for &el in els {
        match el {
            El::Move(p) => {
                cur = p;
                start = p;
                b.include(p);
                has_any = true;
            }
            El::Line(p) => {
                b.include(cur);
                b.include(p);
                cur = p;
                has_any = true;
            }
            El::Quad(p1, p2) => {
                b.include(cur);
                b.include(p2);
                include_quad_extrema(&mut b, cur, p1, p2);
                cur = p2;
                has_any = true;
            }
            El::Cubic(p1, p2, p3) => {
                b.include(cur);
                b.include(p3);
                include_cubic_extrema(&mut b, cur, p1, p2, p3);
                cur = p3;
                has_any = true;
            }
            El::Conic(p1, p2, w) => {
                b.include(cur);
                b.include(p2);
                include_conic_extrema(&mut b, cur, p1, p2, w);
                cur = p2;
                has_any = true;
            }
            El::Close => {
                cur = start;
            }
        }
    }
    has_any.then_some(b)
}

fn eval_quad_1d(p0: f32, p1: f32, p2: f32, t: f32) -> f32 {
    let mt = 1.0 - t;
    mt * mt * p0 + 2.0 * mt * t * p1 + t * t * p2
}

fn include_quad_extrema(b: &mut BBox, p0: V, p1: V, p2: V) {
    for &(a, c, d) in &[(p0.x, p1.x, p2.x), (p0.y, p1.y, p2.y)] {
        let denom = a - 2.0 * c + d;
        if denom.abs() > 1e-12 {
            let t = (a - c) / denom;
            if t > 0.0 && t < 1.0 {
                b.include_xy(eval_quad_1d(p0.x, p1.x, p2.x, t), eval_quad_1d(p0.y, p1.y, p2.y, t));
            }
        }
    }
}

fn eval_cubic_1d(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let mt = 1.0 - t;
    mt * mt * mt * p0 + 3.0 * mt * mt * t * p1 + 3.0 * mt * t * t * p2 + t * t * t * p3
}

fn include_cubic_extrema(b: &mut BBox, p0: V, p1: V, p2: V, p3: V) {
    for &(q0, q1, q2, q3) in &[(p0.x, p1.x, p2.x, p3.x), (p0.y, p1.y, p2.y, p3.y)] {
        // Derivative / 3 = a*t^2 + 2*b*t + c = 0
        let a = (-q0 + 3.0 * q1 - 3.0 * q2 + q3) as f64;
        let half_b = (q0 - 2.0 * q1 + q2) as f64;
        let c = (q1 - q0) as f64;
        let push = |t: f64, b: &mut BBox| {
            if t > 0.0 && t < 1.0 {
                let t = t as f32;
                b.include_xy(eval_cubic_1d(p0.x, p1.x, p2.x, p3.x, t), eval_cubic_1d(p0.y, p1.y, p2.y, p3.y, t));
            }
        };
        if a.abs() < 1e-12 {
            if half_b.abs() > 1e-12 {
                push(-c / (2.0 * half_b), b);
            }
        } else {
            let disc = half_b * half_b - a * c;
            if disc >= 0.0 {
                let root = disc.sqrt();
                push((-half_b - root) / a, b);
                push((-half_b + root) / a, b);
            }
        }
    }
}

fn eval_conic_u(p0: f32, p1: f32, p2: f32, w: f32, u: f32) -> f32 {
    let denom = 1.0 + 2.0 * w * u + u * u;
    (p0 + 2.0 * w * p1 * u + p2 * u * u) / denom
}

fn include_conic_extrema(b: &mut BBox, p0: V, p1: V, p2: V, w: f32) {
    if !w.is_finite() || w <= 0.0 {
        return;
    }
    let wf = w as f64;
    for &(q0, q1, q2) in &[(p0.x, p1.x, p2.x), (p0.y, p1.y, p2.y)] {
        // With u = t / (1 - t) > 0, dB/du = 0 gives: w*(q2 - q1)*u^2 + (q2 - q0)*u + w*(q1 - q0) = 0.
        let a = wf * (q2 - q1) as f64;
        let lin = (q2 - q0) as f64;
        let c = wf * (q1 - q0) as f64;
        let push = |u: f64, b: &mut BBox| {
            if u.is_finite() && u > 0.0 {
                let u = u as f32;
                b.include_xy(eval_conic_u(p0.x, p1.x, p2.x, w, u), eval_conic_u(p0.y, p1.y, p2.y, w, u));
            }
        };
        if a.abs() < 1e-12 {
            if lin.abs() > 1e-12 {
                push(-c / lin, b);
            }
        } else {
            let disc = lin * lin - 4.0 * a * c;
            if disc >= 0.0 {
                let root = disc.sqrt();
                push((-lin - root) / (2.0 * a), b);
                push((-lin + root) / (2.0 * a), b);
            }
        }
    }
}

/// Computes the union bounding box of all visible descendant shapes inside an open group element,
/// expressed in the group's own local user coordinate system.
pub(super) fn group_bbox(after_group: &str) -> Option<BBox> {
    let mut acc = BBox::empty();
    let mut has_any = false;
    let mut scopes: Vec<(Transform, bool)> = vec![(Transform::IDENTITY, true)];
    let mut elements = 0usize;
    let mut rest = after_group;

    while let Some(el) = next_tag(&mut rest) {
        if el.starts_with("</") {
            scopes.pop();
            if scopes.is_empty() {
                break;
            }
            continue;
        }
        elements += 1;
        if elements > MAX_SCAN_ELEMENTS || scopes.len() >= MAX_SCAN_DEPTH {
            break;
        }
        let tag = el.trim_start_matches('<').split_whitespace().next().unwrap_or("").trim_end_matches('/');
        let open = !el.ends_with('/');
        let &(up_ctm, up_paints) = scopes.last()?;
        let ctm = attr(el, "transform").map_or(up_ctm, |t| then(transform(t), up_ctm));
        let paints = up_paints && ctm_is_safe(ctm) && attr(el, "display") != Some("none") && !NON_RENDERING.contains(&tag);
        if tag == "g" || tag == "a" || tag == "svg" {
            if open {
                scopes.push((ctm, paints));
            }
            continue;
        }
        if open {
            scopes.push((ctm, false));
        }
        if !paints || !is_shape_tag(tag) {
            continue;
        }
        let Some(d) = element_path(el) else { continue };
        if d.len() > 128 * 1024 {
            continue;
        }
        let els = convex::parse(&d);
        let is_ident = ctm.xx == 1.0 && ctm.xy == 0.0 && ctm.yx == 0.0 && ctm.yy == 1.0 && ctm.x == 0.0 && ctm.y == 0.0;
        let bbox = if is_ident {
            shape_bbox(el, &els)
        } else {
            let mapped: Vec<El> = els
                .iter()
                .map(|&e| match e {
                    El::Move(p) => El::Move(convex::map(ctm, p)),
                    El::Line(p) => El::Line(convex::map(ctm, p)),
                    El::Quad(a, b) => El::Quad(convex::map(ctm, a), convex::map(ctm, b)),
                    El::Cubic(a, b, c) => El::Cubic(convex::map(ctm, a), convex::map(ctm, b), convex::map(ctm, c)),
                    El::Conic(a, b, w) => El::Conic(convex::map(ctm, a), convex::map(ctm, b), w),
                    El::Close => El::Close,
                })
                .collect();
            path_bbox(&mapped)
        };
        if let Some(b) = bbox {
            acc.union(b);
            has_any = true;
        }
    }

    has_any.then_some(acc)
}

#![forbid(unsafe_code)]
//! Finite-checked SVG shape path synthesis, affine path transformation (conic-flattened via
//! `tiny-skia-path`), and `<clipPath>` / silhouette `<mask>` resolution for
//! [`super::compile_color_icon`].

use std::fmt::Write as _;

use tiny_skia_path::{PathBuilder, PathSegment};
use zeno::Transform;

use super::css_color::parse_url_ref;
use super::defs::Defs;
use super::{
    ClipOp, FillRule, MAX_DEPTH, MAX_ELEMENTS, MAX_PATH_BYTES, href_id, is_shape_tag, tag_name,
};
use crate::icon::{NON_RENDERING, attr, clip, convex, ctm_is_safe, num, numbers, then, transform};

/// Outcome of resolving a `clip-path` or `mask` `url(#id)` attribute.
pub(super) enum ClipResolve {
    /// No clip reference or referenced ID does not exist (SVG treats unresolved refs as unclipped).
    Unresolved,
    /// Referenced `<clipPath>` or `<mask>` exists but contains no drawable area (clips everything).
    Empty,
    /// Resolved unioned clip path in device coordinates.
    Clip(ClipOp),
}

/// Generates a validated SVG `d` path string for one shape element, rejecting `NaN`/infinite
/// coordinates or degenerate dimensions.
pub(super) fn shape_path(el: &str) -> Option<String> {
    let tag = tag_name(el);
    match tag {
        "path" => {
            let d = attr(el, "d")?.trim();
            (!d.is_empty() && d.len() <= MAX_PATH_BYTES).then(|| d.to_owned())
        }
        "rect" => {
            let (x, y, w, h) = (
                num(el, "x"),
                num(el, "y"),
                num(el, "width"),
                num(el, "height"),
            );
            if !x.is_finite()
                || !y.is_finite()
                || !w.is_finite()
                || !h.is_finite()
                || w <= 0.0
                || h <= 0.0
            {
                return None;
            }
            let has_rx = attr(el, "rx").is_some();
            let has_ry = attr(el, "ry").is_some();
            let (raw_rx, raw_ry) = match (has_rx, has_ry) {
                (true, true) => (num(el, "rx"), num(el, "ry")),
                (true, false) => {
                    let r = num(el, "rx");
                    (r, r)
                }
                (false, true) => {
                    let r = num(el, "ry");
                    (r, r)
                }
                (false, false) => (0.0, 0.0),
            };
            if !raw_rx.is_finite() || !raw_ry.is_finite() {
                return None;
            }
            let rx = raw_rx.clamp(0.0, w * 0.5);
            let ry = raw_ry.clamp(0.0, h * 0.5);
            if rx <= 0.0 || ry <= 0.0 {
                Some(format!("M{x} {y}h{w}v{h}h{}Z", -w))
            } else {
                Some(format!(
                    "M{} {y}h{}a{rx} {ry} 0 0 1 {rx} {ry}v{}a{rx} {ry} 0 0 1 {} {ry}h{}a{rx} {ry} 0 0 1 {} {}v{}a{rx} {ry} 0 0 1 {rx} {}Z",
                    x + rx,
                    w - 2.0 * rx,
                    h - 2.0 * ry,
                    -rx,
                    -(w - 2.0 * rx),
                    -rx,
                    -ry,
                    -(h - 2.0 * ry),
                    -ry,
                ))
            }
        }
        "circle" => {
            let (cx, cy, r) = (num(el, "cx"), num(el, "cy"), num(el, "r"));
            if !cx.is_finite() || !cy.is_finite() || !r.is_finite() || r <= 0.0 {
                return None;
            }
            Some(format!(
                "M{} {cy}a{r} {r} 0 1 0 {} 0a{r} {r} 0 1 0 {} 0Z",
                cx - r,
                2.0 * r,
                -2.0 * r
            ))
        }
        "ellipse" => {
            let (cx, cy, rx, ry) = (num(el, "cx"), num(el, "cy"), num(el, "rx"), num(el, "ry"));
            if !cx.is_finite()
                || !cy.is_finite()
                || !rx.is_finite()
                || !ry.is_finite()
                || rx <= 0.0
                || ry <= 0.0
            {
                return None;
            }
            Some(format!(
                "M{} {cy}a{rx} {ry} 0 1 0 {} 0a{rx} {ry} 0 1 0 {} 0Z",
                cx - rx,
                2.0 * rx,
                -2.0 * rx
            ))
        }
        "line" => {
            let (x1, y1, x2, y2) = (num(el, "x1"), num(el, "y1"), num(el, "x2"), num(el, "y2"));
            if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
                return None;
            }
            Some(format!("M{x1} {y1}L{x2} {y2}"))
        }
        "polyline" | "polygon" => {
            let pts = numbers(attr(el, "points")?);
            if pts.len() < 2 || !pts.iter().all(|v| v.is_finite()) {
                return None;
            }
            let mut d = String::with_capacity(pts.len() * 8);
            for (i, &[x, y]) in pts.as_chunks::<2>().0.iter().enumerate() {
                write!(d, "{}{x} {y}", if i == 0 { 'M' } else { 'L' }).ok();
            }
            if tag == "polygon" {
                d.push('Z');
            }
            Some(d)
        }
        _ => None,
    }
}

/// Transforms an SVG `d` path string by `ctm`, flattening conics/arcs into exact quadratics via
/// `tiny_skia_path::PathBuilder` and re-emitting an SVG `d` string with finite coordinates.
pub(super) fn transform_path_d(path_d: &str, ctm: Transform) -> Option<String> {
    let els = convex::parse(path_d);
    if els.is_empty() {
        return None;
    }
    let mut b = PathBuilder::new();
    b.set_keep_conics(false);
    for &el in &els {
        match el {
            convex::El::Move(p) => {
                let p = convex::map(ctm, p);
                if !p.x.is_finite() || !p.y.is_finite() {
                    return None;
                }
                b.move_to(p.x, p.y);
            }
            convex::El::Line(p) => {
                let p = convex::map(ctm, p);
                if !p.x.is_finite() || !p.y.is_finite() {
                    return None;
                }
                b.line_to(p.x, p.y);
            }
            convex::El::Quad(c, p) => {
                let (c, p) = (convex::map(ctm, c), convex::map(ctm, p));
                if !c.x.is_finite() || !c.y.is_finite() || !p.x.is_finite() || !p.y.is_finite() {
                    return None;
                }
                b.quad_to(c.x, c.y, p.x, p.y);
            }
            convex::El::Cubic(c1, c2, p) => {
                let (c1, c2, p) = (
                    convex::map(ctm, c1),
                    convex::map(ctm, c2),
                    convex::map(ctm, p),
                );
                if !c1.x.is_finite()
                    || !c1.y.is_finite()
                    || !c2.x.is_finite()
                    || !c2.y.is_finite()
                    || !p.x.is_finite()
                    || !p.y.is_finite()
                {
                    return None;
                }
                b.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y);
            }
            convex::El::Conic(c, p, w) => {
                let (c, p) = (convex::map(ctm, c), convex::map(ctm, p));
                if !c.x.is_finite()
                    || !c.y.is_finite()
                    || !p.x.is_finite()
                    || !p.y.is_finite()
                    || !w.is_finite()
                    || w <= 0.0
                {
                    return None;
                }
                b.conic_to(c.x, c.y, p.x, p.y, w);
            }
            convex::El::Close => b.close(),
        }
    }
    let path = b.finish()?;
    let mut out = String::with_capacity(path_d.len().min(4096) + 32);
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                write!(out, "M{} {}", p.x, p.y).ok();
            }
            PathSegment::LineTo(p) => {
                write!(out, "L{} {}", p.x, p.y).ok();
            }
            PathSegment::QuadTo(c, p) => {
                write!(out, "Q{} {} {} {}", c.x, c.y, p.x, p.y).ok();
            }
            PathSegment::CubicTo(c1, c2, p) => {
                write!(out, "C{} {} {} {} {} {}", c1.x, c1.y, c2.x, c2.y, p.x, p.y).ok();
            }
            PathSegment::ConicTo(..) => {}
            PathSegment::Close => out.push('Z'),
        }
        if out.len() > MAX_PATH_BYTES {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Computes an approximate user-space object bounding box transform for the contents of an open
/// group or `<use>` target slice (for `clipPathUnits="objectBoundingBox"` / `maskContentUnits`).
pub(super) fn group_bbox_in_rest(mut rest: &str) -> Option<Transform> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut stack: Vec<(Transform, bool)> = vec![(Transform::IDENTITY, true)];
    let mut elements = 0usize;

    while let Some(el) = clip::next_tag(&mut rest) {
        if el.starts_with("</") {
            stack.pop();
            if stack.is_empty() {
                break;
            }
            continue;
        }
        elements += 1;
        if elements > MAX_ELEMENTS || stack.len() >= MAX_DEPTH {
            break;
        }
        let tag = tag_name(el);
        let open = !el.ends_with('/');
        let &(up_t, up_paints) = stack.last()?;
        let t = attr(el, "transform").map_or(up_t, |tr| then(transform(tr), up_t));
        let paints = up_paints && ctm_is_safe(t) && !NON_RENDERING.contains(&tag);
        if tag == "g" || tag == "a" || tag == "svg" {
            if open {
                stack.push((t, paints));
            }
            continue;
        }
        if open {
            stack.push((t, false));
        }
        if !paints || !is_shape_tag(tag) {
            continue;
        }
        let Some(d) = shape_path(el) else { continue };
        let parsed = convex::parse(&d);
        let Some(bt) = clip::shape_bbox(el, &parsed).and_then(|b| b.to_transform()) else {
            continue;
        };
        for (cx, cy) in [
            (bt.x, bt.y),
            (bt.x + bt.xx, bt.y),
            (bt.x, bt.y + bt.yy),
            (bt.x + bt.xx, bt.y + bt.yy),
        ] {
            let q = convex::map(t, convex::V::new(cx, cy));
            if q.x.is_finite() && q.y.is_finite() {
                min_x = min_x.min(q.x);
                min_y = min_y.min(q.y);
                max_x = max_x.max(q.x);
                max_y = max_y.max(q.y);
            }
        }
    }

    (min_x.is_finite()
        && min_y.is_finite()
        && max_x.is_finite()
        && max_y.is_finite()
        && max_x > min_x
        && max_y > min_y)
        .then(|| Transform::new(max_x - min_x, 0.0, 0.0, max_y - min_y, min_x, min_y))
}

/// Resolves `clip-path="url(#id)"` or `mask="url(#id)"` into a device-space [`ClipOp`].
pub(super) fn resolve_clip_ref(
    raw: &str,
    is_mask: bool,
    defs: &Defs<'_>,
    host_ctm: Transform,
    bbox_t: &dyn Fn() -> Option<Transform>,
) -> ClipResolve {
    let Some(id) = parse_url_ref(raw) else {
        return ClipResolve::Unresolved;
    };
    let map = if is_mask { &defs.masks } else { &defs.clips };
    let Some(def) = map.get(id) else {
        return ClipResolve::Unresolved;
    };
    let mut base = host_ctm;
    if def.object_bbox {
        let Some(bt) = bbox_t() else {
            return ClipResolve::Empty;
        };
        base = then(bt, base);
    }
    if let Some(ct) = def.transform {
        base = then(ct, base);
    }
    if !ctm_is_safe(base) {
        return ClipResolve::Empty;
    }

    let mut combined = String::new();
    let mut rule = FillRule::NonZero;
    for shape in &def.shapes {
        let (target_el, mut shape_t) = if tag_name(shape.el) == "use" {
            let Some(tid) = href_id(shape.el) else {
                continue;
            };
            let Some(&slice) = defs.targets.get(tid) else {
                continue;
            };
            let mut s_rest = slice;
            let Some(first) = clip::next_tag(&mut s_rest) else {
                continue;
            };
            if !is_shape_tag(tag_name(first)) {
                continue;
            }
            let ux = num(shape.el, "x");
            let uy = num(shape.el, "y");
            let mut ut = shape.transform.unwrap_or(Transform::IDENTITY);
            if ux.is_finite() && uy.is_finite() && (ux != 0.0 || uy != 0.0) {
                ut = then(Transform::translation(ux, uy), ut);
            }
            if let Some(ft) = attr(first, "transform").map(transform) {
                ut = then(ft, ut);
            }
            (first, ut)
        } else {
            (shape.el, shape.transform.unwrap_or(Transform::IDENTITY))
        };
        shape_t = then(shape_t, base);
        if !ctm_is_safe(shape_t) {
            continue;
        }
        let Some(d) = shape_path(target_el) else {
            continue;
        };
        let Some(mapped) = transform_path_d(&d, shape_t) else {
            continue;
        };
        if !combined.is_empty() {
            combined.push(' ');
        }
        combined.push_str(&mapped);
        if shape.rule == FillRule::EvenOdd {
            rule = FillRule::EvenOdd;
        }
        if combined.len() > MAX_PATH_BYTES {
            return ClipResolve::Empty;
        }
    }

    if combined.is_empty() {
        ClipResolve::Empty
    } else {
        ClipResolve::Clip(ClipOp {
            path: combined,
            rule,
        })
    }
}

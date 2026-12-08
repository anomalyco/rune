//! SVG `<clipPath>` definitions and `clip-path="url(#...)"` mask rasterization for
//! monochrome icons.
//!
//! Matches Chromium/SVG 1.1 / CSS Masking Level 1 semantics:
//! - `<clipPath id="...">` definitions are collected anywhere in the icon body (inside `<defs>`,
//!   top-level, or forward-referenced).
//! - `clipPathUnits` supports both `userSpaceOnUse` (default) and `objectBoundingBox`.
//! - Child shapes (`rect`, `circle`, `ellipse`, `polygon`, `polyline`, `path`, `line`) union
//!   their filled geometry using `clip-rule` (`nonzero` / `evenodd`), ignoring paint attributes
//!   (`fill`, `stroke`, `opacity`) while skipping children with `display="none"` or
//!   `visibility="hidden"`.
//! - Nested `clip-path` references on `<g>`, shapes, `<clipPath>`, or `<clipPath>` children
//!   intersect coverage masks, with recursion depth and cycle guards.
//! - Unresolved `clip-path="url(#missing)"` references are treated as `none` (unclipped); empty
//!   `<clipPath>` definitions clip everything out (zero coverage).

use std::collections::HashMap;

use zeno::{Fill, Point, Transform};

use super::area;
use super::convex::{self, El, V};
use super::view_box;
use super::{NON_RENDERING, attr, ctm_is_safe, element_path, element_shape, num, paint_shape, then, transform, union};

/// Maximum distinct `<clipPath>` definitions collected from one icon body.
const MAX_CLIP_PATHS: usize = 64;
/// Maximum shapes collected inside a single `<clipPath>`.
const MAX_CLIP_SHAPES: usize = 64;
/// Maximum nested `clip-path` reference depth (e.g. `<clipPath clip-path="url(#...)">`).
const MAX_CLIP_DEPTH: usize = 8;
/// Maximum tags scanned when collecting `<clipPath>` definitions or computing a group bbox.
const MAX_SCAN_ELEMENTS: usize = 1024;
/// Maximum element nesting depth tracked during scans.
const MAX_SCAN_DEPTH: usize = 64;
/// Maximum simultaneous open opacity/clip group layers in static monochrome icon rendering.
pub(super) const MAX_LAYERS: usize = 16;

/// Coordinate system for a `<clipPath>` element's contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipUnits {
    UserSpaceOnUse,
    ObjectBoundingBox,
}

/// Axis-aligned bounding box in user units.
#[derive(Clone, Copy, Debug)]
pub(super) struct BBox {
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

    fn to_transform(self) -> Option<Transform> {
        self.is_non_empty()
            .then(|| Transform::new(self.max_x - self.min_x, 0.0, 0.0, self.max_y - self.min_y, self.min_x, self.min_y))
    }
}

/// One shape child inside a `<clipPath>`.
struct ClipShape<'a> {
    el: &'a str,
    transform: Option<Transform>,
    clip_rule: Fill,
    clip_path: Option<&'a str>,
}

/// A parsed `<clipPath id="...">` definition.
struct ClipPathDef<'a> {
    units: ClipUnits,
    transform: Option<Transform>,
    clip_path: Option<&'a str>,
    shapes: Vec<ClipShape<'a>>,
}

/// All `<clipPath id="...">` definitions found in an icon body.
pub(super) struct ClipDefs<'a> {
    defs: HashMap<&'a str, ClipPathDef<'a>>,
}

/// Yields the next XML element start, self-closing, or end tag from `rest` (starting with `<`
/// and excluding the closing `>`), advancing `rest` to immediately after `>`.
///
/// Skips character data (including raw `>`), XML comments (`<!--...-->`), processing instructions
/// (`<?...?>`), CDATA sections (`<![CDATA[...]]>`), `<!DOCTYPE ...>` declarations (including
/// `[...]` internal subsets), and other `<!...>` markup declarations, while respecting single-
/// and double-quoted attribute values. Truncated or unclosed markup drains `rest` and returns
/// `None` without panicking or looping.
pub(super) fn next_tag<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let src = *rest;
    let bytes = src.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        let Some(rel) = src[pos..].find('<') else {
            *rest = "";
            return None;
        };
        pos += rel;
        let rem = &src[pos..];

        if let Some(after) = rem.strip_prefix("<!--") {
            let Some(end) = after.find("-->") else {
                *rest = "";
                return None;
            };
            pos += 4 + end + 3;
            continue;
        }
        if let Some(after) = rem.strip_prefix("<![CDATA[") {
            let Some(end) = after.find("]]>") else {
                *rest = "";
                return None;
            };
            pos += 9 + end + 3;
            continue;
        }
        if let Some(after) = rem.strip_prefix("<?") {
            let Some(end) = after.find("?>") else {
                *rest = "";
                return None;
            };
            pos += 2 + end + 2;
            continue;
        }
        if rem.starts_with("<!DOCTYPE") {
            let Some(end) = view_box::skip_doctype(src, pos) else {
                *rest = "";
                return None;
            };
            pos = end;
            continue;
        }
        if rem.starts_with("<!") {
            let Some(end) = view_box::skip_markup_decl(bytes, pos + 2) else {
                *rest = "";
                return None;
            };
            pos = end;
            continue;
        }
        if let Some(after) = rem.strip_prefix("</") {
            let Some(end) = after.find('>') else {
                *rest = "";
                return None;
            };
            let close_end = pos + 2 + end;
            let tag_slice = &src[pos..close_end];
            pos = close_end + 1;
            if tag_slice[2..].trim().is_empty() {
                continue;
            }
            *rest = &src[pos..];
            return Some(tag_slice);
        }

        // Ignore a stray `<` not immediately followed by a tag name character so malformed text
        // such as `<title>a < b</title>` does not swallow `</title>`.
        let Some(&first) = bytes.get(pos + 1) else {
            *rest = "";
            return None;
        };
        if first.is_ascii_whitespace() || matches!(first, b'<' | b'>' | b'/' | b'=' | b'"' | b'\'') {
            pos += 1;
            continue;
        }

        let mut i = pos + 1;
        while i < bytes.len() {
            match bytes[i] {
                b'"' | b'\'' => {
                    let Some(after_q) = view_box::skip_quoted(bytes, i) else {
                        *rest = "";
                        return None;
                    };
                    i = after_q;
                }
                b'>' => {
                    let tag_slice = &src[pos..i];
                    *rest = &src[i + 1..];
                    return Some(tag_slice);
                }
                _ => i += 1,
            }
        }
        *rest = "";
        return None;
    }

    *rest = "";
    None
}

/// Reads a single CSS declaration property from an element's `style="..."` attribute.
fn style_prop<'a>(el: &'a str, prop: &str) -> Option<&'a str> {
    let style = attr(el, "style")?;
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else { continue };
        if k.trim().eq_ignore_ascii_case(prop) {
            return Some(v.trim());
        }
    }
    None
}

/// Parses `clip-path="url(#id)"` (also supporting `url('#id')`, `url("#id")`, whitespace,
/// case-insensitive `url(`, and inline `style="clip-path: url(#id)"`).
pub(super) fn clip_path_ref(el: &str) -> Option<&str> {
    let raw = attr(el, "clip-path").or_else(|| style_prop(el, "clip-path"))?.trim();
    if raw.len() < 6 || !raw[..4].eq_ignore_ascii_case("url(") || !raw.ends_with(')') {
        return None;
    }
    let mut inner = raw[4..raw.len() - 1].trim();
    if (inner.starts_with('\'') && inner.ends_with('\'')) || (inner.starts_with('"') && inner.ends_with('"')) {
        if inner.len() < 2 {
            return None;
        }
        inner = inner[1..inner.len() - 1].trim();
    }
    let id = inner.strip_prefix('#')?;
    (!id.is_empty()).then_some(id)
}

fn clip_rule_attr(el: &str) -> Option<Fill> {
    let v = attr(el, "clip-rule").or_else(|| style_prop(el, "clip-rule"))?.trim();
    match v {
        "evenodd" => Some(Fill::EvenOdd),
        "nonzero" => Some(Fill::NonZero),
        _ => None,
    }
}

fn is_hidden_clip_child(el: &str) -> bool {
    attr(el, "display").or_else(|| style_prop(el, "display")).is_some_and(|v| v.trim() == "none")
        || attr(el, "visibility").or_else(|| style_prop(el, "visibility")).is_some_and(|v| v.trim() == "hidden")
}

fn is_shape_tag(tag: &str) -> bool {
    matches!(tag, "path" | "rect" | "circle" | "ellipse" | "polygon" | "polyline" | "line")
}

fn is_degenerate_shape(el: &str) -> bool {
    let tag = el.trim_start_matches('<').split_whitespace().next().unwrap_or("").trim_end_matches('/');
    match tag {
        "rect" => num(el, "width") <= 0.0 || num(el, "height") <= 0.0,
        "circle" => num(el, "r") <= 0.0,
        "ellipse" => num(el, "rx") <= 0.0 || num(el, "ry") <= 0.0,
        "line" => true,
        _ => false,
    }
}

/// Multiplies coverage buffer `dst` in-place by `mask` using nearest-integer rounding.
pub(super) fn mul_mask(dst: &mut [u8], mask: &[u8]) {
    for (d, &m) in dst.iter_mut().zip(mask) {
        *d = ((*d as u32 * m as u32 + 127) / 255) as u8;
    }
}

/// True when every pixel in `mask` has zero coverage.
pub(super) fn is_empty_mask(mask: &[u8]) -> bool {
    !mask.iter().any(|&c| c != 0)
}

impl<'a> ClipDefs<'a> {
    /// Collects all `<clipPath id="...">` definitions from `body`.
    /// Zero allocations when `body` does not contain `clipPath`.
    pub(super) fn parse(body: &'a str) -> Self {
        if !body.contains("clipPath") {
            return Self { defs: HashMap::new() };
        }
        let mut defs: HashMap<&'a str, ClipPathDef<'a>> = HashMap::new();
        let mut rule_stack: Vec<Fill> = Vec::new();
        let mut active: Option<(&'a str, ClipPathDef<'a>, Fill)> = None;
        // Nesting depth inside an open `<clipPath>` (0 = direct child of `<clipPath>`).
        let mut clip_subdepth: usize = 0;
        let mut elements = 0usize;
        let mut rest = body;

        while let Some(el) = next_tag(&mut rest) {
            if el.starts_with("</") {
                let close_tag = el.trim_start_matches("</").split_whitespace().next().unwrap_or("");
                rule_stack.pop();
                if active.is_some() {
                    if clip_subdepth == 0 && close_tag == "clipPath" {
                        if let Some((id, def, _)) = active.take()
                            && !id.is_empty()
                            && defs.len() < MAX_CLIP_PATHS
                        {
                            defs.entry(id).or_insert(def);
                        }
                    } else {
                        clip_subdepth = clip_subdepth.saturating_sub(1);
                    }
                }
                continue;
            }

            elements += 1;
            if elements > MAX_SCAN_ELEMENTS || rule_stack.len() >= MAX_SCAN_DEPTH {
                break;
            }

            let tag = el.trim_start_matches('<').split_whitespace().next().unwrap_or("").trim_end_matches('/');
            let open = !el.ends_with('/');
            let inherited_rule = rule_stack.last().copied().unwrap_or(Fill::NonZero);
            let cur_rule = clip_rule_attr(el).unwrap_or(inherited_rule);

            if let Some((_, ref mut def, clip_rule)) = active {
                if clip_subdepth == 0 && is_shape_tag(tag) && !is_hidden_clip_child(el) && def.shapes.len() < MAX_CLIP_SHAPES {
                    def.shapes.push(ClipShape {
                        el,
                        transform: attr(el, "transform").map(transform),
                        clip_rule: clip_rule_attr(el).unwrap_or(clip_rule),
                        clip_path: clip_path_ref(el),
                    });
                }
                if open {
                    clip_subdepth += 1;
                    rule_stack.push(cur_rule);
                }
                continue;
            }

            if tag == "clipPath" {
                let id = attr(el, "id").map(str::trim).unwrap_or("");
                let units = if attr(el, "clipPathUnits").map(str::trim) == Some("objectBoundingBox") {
                    ClipUnits::ObjectBoundingBox
                } else {
                    ClipUnits::UserSpaceOnUse
                };
                let def = ClipPathDef {
                    units,
                    transform: attr(el, "transform").map(transform),
                    clip_path: clip_path_ref(el),
                    shapes: Vec::new(),
                };
                if open {
                    active = Some((id, def, cur_rule));
                    clip_subdepth = 0;
                    rule_stack.push(cur_rule);
                } else if !id.is_empty() && defs.len() < MAX_CLIP_PATHS {
                    defs.entry(id).or_insert(def);
                }
                continue;
            }

            if open {
                rule_stack.push(cur_rule);
            }
        }

        // Unclosed `<clipPath>` at end of body still closes cleanly.
        if let Some((id, def, _)) = active.take()
            && !id.is_empty()
            && defs.len() < MAX_CLIP_PATHS
        {
            defs.entry(id).or_insert(def);
        }

        Self { defs }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.defs.is_empty()
    }

    /// Rasterizes the clip mask for a shape element referencing `id`, or returns `None` if `id`
    /// does not resolve to a defined `<clipPath>` (treated as `none` / unclipped).
    pub(super) fn resolve_shape_mask(
        &self,
        id: &str,
        ctm: Transform,
        origin: Point,
        px: u32,
        bbox: impl FnOnce() -> Option<BBox>,
    ) -> Option<Vec<u8>> {
        if !self.defs.contains_key(id) {
            return None;
        }
        let mut bbox_cell = Some(bbox);
        let mut cached_bbox: Option<Option<BBox>> = None;
        let mut get_bbox = || -> Option<BBox> {
            *cached_bbox.get_or_insert_with(|| bbox_cell.take().and_then(|f| f()))
        };
        let mut visiting = Vec::with_capacity(MAX_CLIP_DEPTH);
        self.rasterize_def(id, ctm, origin, px, &mut get_bbox, &mut visiting)
    }

    /// Rasterizes the clip mask for a `<g>`/`<a>`/`<svg>` group referencing `id`, lazily
    /// scanning `after_group` only if an `objectBoundingBox` clip needs the group's bounding box.
    pub(super) fn resolve_group_mask(
        &self,
        id: &str,
        ctm: Transform,
        origin: Point,
        px: u32,
        after_group: &str,
    ) -> Option<Vec<u8>> {
        self.resolve_shape_mask(id, ctm, origin, px, || group_bbox(after_group))
    }

    fn rasterize_def(
        &self,
        id: &str,
        element_ctm: Transform,
        origin: Point,
        px: u32,
        bbox_fn: &mut dyn FnMut() -> Option<BBox>,
        visiting: &mut Vec<*const ClipPathDef<'a>>,
    ) -> Option<Vec<u8>> {
        let def = self.defs.get(id)?;
        let ptr = def as *const ClipPathDef<'a>;
        if visiting.len() >= MAX_CLIP_DEPTH || visiting.contains(&ptr) {
            return None;
        }
        visiting.push(ptr);

        let len = (px as usize).saturating_mul(px as usize);
        let clip_ctm = def.transform.map_or(element_ctm, |t| then(t, element_ctm));
        let shape_base_ctm = match def.units {
            ClipUnits::UserSpaceOnUse => clip_ctm,
            ClipUnits::ObjectBoundingBox => {
                let Some(bbox_tr) = bbox_fn().and_then(BBox::to_transform) else {
                    visiting.pop();
                    return Some(vec![0u8; len]);
                };
                then(bbox_tr, clip_ctm)
            }
        };

        let mut mask = vec![0u8; len];
        if !def.shapes.is_empty() && ctm_is_safe(shape_base_ctm) {
            let mut scratch = vec![0u8; len];
            for cs in &def.shapes {
                if is_degenerate_shape(cs.el) {
                    continue;
                }
                let sctm = cs.transform.map_or(shape_base_ctm, |t| then(t, shape_base_ctm));
                if !ctm_is_safe(sctm) {
                    continue;
                }
                let Some(d) = element_path(cs.el) else { continue };
                if d.len() > 128 * 1024 {
                    continue;
                }
                let els = convex::parse(&d);
                let shape = element_shape(cs.el).unwrap_or(area::Shape::Path(els.as_slice()));
                if let Some(child_clip_id) = cs.clip_path {
                    let mut shape_buf = vec![0u8; len];
                    paint_shape(&shape, sctm, origin, px, None, cs.clip_rule, 1.0, &mut scratch, &mut shape_buf);
                    let mut child_bbox_cached: Option<Option<BBox>> = None;
                    let mut child_bbox = || -> Option<BBox> {
                        *child_bbox_cached.get_or_insert_with(|| shape_bbox(cs.el, &els))
                    };
                    if let Some(child_mask) = self.rasterize_def(child_clip_id, sctm, origin, px, &mut child_bbox, visiting) {
                        mul_mask(&mut shape_buf, &child_mask);
                    }
                    union(&mut mask, &shape_buf, 1.0);
                } else {
                    paint_shape(&shape, sctm, origin, px, None, cs.clip_rule, 1.0, &mut scratch, &mut mask);
                }
            }
        }

        if let Some(parent_clip_id) = def.clip_path
            && !is_empty_mask(&mask)
            && let Some(parent_mask) = self.rasterize_def(parent_clip_id, clip_ctm, origin, px, bbox_fn, visiting)
        {
            mul_mask(&mut mask, &parent_mask);
        }

        visiting.pop();
        Some(mask)
    }
}

/// Exact object bounding box of a single shape element in its own local user coordinates.
pub(super) fn shape_bbox(el: &str, els: &[El]) -> Option<BBox> {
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
fn group_bbox(after_group: &str) -> Option<BBox> {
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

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

mod bounds;

use std::collections::HashMap;

use rune_core::{SmallBuf, SmallVec};
use rune_svg::{Fill, Point, Transform};

use super::area;
use super::convex;
use super::view_box;
use super::{PaintArgs, attr, ctm_is_safe, element_path, element_shape, paint_shape_dirty, then, transform, union_rect};
pub use bounds::{BBox, shape_bbox};
use bounds::{group_bbox, is_degenerate_shape};

/// Maximum distinct `<clipPath>` definitions collected from one icon body.
const MAX_CLIP_PATHS: usize = 64;
/// Maximum shapes collected inside a single `<clipPath>`.
const MAX_CLIP_SHAPES: usize = 64;
/// Maximum nested `clip-path` reference depth (e.g. `<clipPath clip-path="url(#...)">`).
const MAX_CLIP_DEPTH: usize = 8;
/// Maximum total `<clipPath>` definition and child-shape evaluations per icon render.
const MAX_CLIP_OPS: usize = 512;
/// Maximum tags scanned when collecting `<clipPath>` definitions or computing a group bbox.
const MAX_SCAN_ELEMENTS: usize = 1024;
/// Maximum element nesting depth tracked during scans.
const MAX_SCAN_DEPTH: usize = 64;
/// Maximum simultaneous open opacity/clip group layers in static monochrome icon rendering.
pub const MAX_LAYERS: usize = 16;

/// Coordinate system for a `<clipPath>` element's contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipUnits {
    UserSpaceOnUse,
    ObjectBoundingBox,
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
    shapes: SmallBuf<ClipShape<'a>, 4>,
}

/// Device-space target canvas parameters for `<clipPath>` rasterization.
#[derive(Clone, Copy)]
pub(super) struct ClipTarget {
    pub(super) ctm: Transform,
    pub(super) origin: Point,
    pub(super) px: u32,
}

/// Rasterized clip or layer coverage buffer paired with its tight non-zero bounding rectangle.
///
/// Invariant: every byte of `buf` outside `dirty` is `0`.
pub(super) struct ClipMask {
    pub(super) buf: Vec<u8>,
    pub(super) dirty: [u32; 4],
}

/// Outcome of resolving a `clip-path="url(#id)"` reference without allocating a mask on misses
/// or all-zero clips.
pub(super) enum ResolvedClip {
    /// Reference did not resolve (or hit the recursion/cycle guard): treat as unclipped.
    Unclipped,
    /// Reference resolved to an all-zero mask: clip out everything.
    Empty,
    /// Reference resolved to a non-empty coverage mask bounded by [`ClipMask::dirty`].
    Mask(ClipMask),
}

struct PooledMask {
    buf: Vec<u8>,
    dirty: Option<(usize, [u32; 4])>,
}

/// Reusable coverage-mask buffer pool shared across `<clipPath>` evaluation, isolated group
/// layers, and combined fill+stroke shape passes.
///
/// Clearing is deferred until checkout so trailing buffers dropped at the end of an icon render
/// are never redundantly zeroed, and only the recorded dirty rectangle is cleared.
#[derive(Default)]
pub(super) struct ClipScratch {
    pool: Vec<PooledMask>,
    ops: usize,
}

impl ClipScratch {
    #[inline]
    fn charge_op(&mut self) -> bool {
        if self.ops >= MAX_CLIP_OPS {
            return false;
        }
        self.ops += 1;
        true
    }

    /// Returns a zero-filled `Vec<u8>` of length `len`, reusing a pooled allocation when available.
    pub(super) fn take_zeroed(&mut self, len: usize) -> Vec<u8> {
        match self.pool.pop() {
            Some(mut entry) => {
                if let Some((stride, rect)) = entry.dirty {
                    clear_mask_rect(&mut entry.buf, stride, rect);
                }
                entry.buf.resize(len, 0);
                entry.buf
            }
            None => vec![0u8; len],
        }
    }

    /// Returns `buf` to the pool, recording that all non-zero bytes lie within `dirty` (at row
    /// width `stride`), or `None` when `buf` is already all zeroes.
    pub(super) fn recycle(&mut self, buf: Vec<u8>, stride: usize, dirty: Option<[u32; 4]>) {
        if buf.capacity() == 0 {
            return;
        }
        self.pool.push(PooledMask { buf, dirty: dirty.map(|rect| (stride, rect)) });
    }

    /// Returns a [`ClipMask`] to the pool with its recorded dirty rectangle.
    pub(super) fn recycle_mask(&mut self, mask: ClipMask, stride: usize) {
        self.recycle(mask.buf, stride, Some(mask.dirty));
    }
}

/// All `<clipPath id="...">` definitions found in an icon body.
pub struct ClipDefs<'a> {
    // Uses `std::collections::HashMap` (SipHash) because `id` attributes come from untrusted
    // SVG icon bodies; also capped at `MAX_CLIP_PATHS` (64) per icon.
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
pub fn next_tag<'a>(rest: &mut &'a str) -> Option<&'a str> {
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
pub fn clip_path_ref(el: &str) -> Option<&str> {
    let raw = attr(el, "clip-path").or_else(|| style_prop(el, "clip-path"))?.trim();
    if raw.len() < 6 || !raw.as_bytes()[..4].eq_ignore_ascii_case(b"url(") || !raw.ends_with(')') {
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

/// Multiplies coverage buffer `dst` in-place by `mask` using nearest-integer rounding.
pub fn mul_mask(dst: &mut [u8], mask: &[u8]) {
    for (d, &m) in dst.iter_mut().zip(mask) {
        *d = ((*d as u32 * m as u32 + 127) / 255) as u8;
    }
}

/// Multiplies `dst` in-place by `mask` over the half-open rectangle `[x0, y0, x1, y1]`
/// within a row-major buffer of width `stride`.
pub fn mul_mask_rect(dst: &mut [u8], mask: &[u8], stride: usize, rect: [u32; 4]) {
    let [x0, y0, x1, y1] = rect.map(|v| v as usize);
    for y in y0..y1 {
        let start = y * stride + x0;
        let end = y * stride + x1;
        for (d, &m) in dst[start..end].iter_mut().zip(&mask[start..end]) {
            *d = ((*d as u32 * m as u32 + 127) / 255) as u8;
        }
    }
}

/// True when every pixel in `mask` has zero coverage.
pub fn is_empty_mask(mask: &[u8]) -> bool {
    !mask.iter().any(|&c| c != 0)
}

#[inline]
pub(super) fn union_dirty(acc: Option<[u32; 4]>, add: [u32; 4]) -> Option<[u32; 4]> {
    Some(match acc {
        Some([ax0, ay0, ax1, ay1]) => [ax0.min(add[0]), ay0.min(add[1]), ax1.max(add[2]), ay1.max(add[3])],
        None => add,
    })
}

#[inline]
pub(super) fn intersect_rect(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[2].min(b[2]);
    let y1 = a[3].min(b[3]);
    if x0 < x1 && y0 < y1 { Some([x0, y0, x1, y1]) } else { None }
}

fn clear_mask_rect(mask: &mut [u8], stride: usize, rect: [u32; 4]) {
    if stride == 0 || mask.is_empty() || rect[3] <= rect[1] {
        return;
    }
    let x0 = (rect[0] as usize).min(stride);
    let x1 = (rect[2] as usize).min(stride);
    if x1 <= x0 {
        return;
    }
    for y in rect[1] as usize..rect[3] as usize {
        let Some(row) = y.checked_mul(stride) else { break };
        let Some(start) = row.checked_add(x0) else { break };
        if start >= mask.len() {
            break;
        }
        let end = row.saturating_add(x1).min(mask.len());
        mask[start..end].fill(0);
    }
}

fn is_empty_mask_rect(mask: &[u8], stride: usize, rect: [u32; 4]) -> bool {
    let [x0, y0, x1, y1] = rect.map(|v| v as usize);
    for y in y0..y1 {
        let start = y * stride + x0;
        let end = y * stride + x1;
        if mask[start..end].iter().any(|&c| c != 0) {
            return false;
        }
    }
    true
}

impl<'a> ClipDefs<'a> {
    /// Collects all `<clipPath id="...">` definitions from `body`.
    /// Zero allocations when `body` does not contain `clipPath`.
    pub fn parse(body: &'a str) -> Self {
        if !body.contains("clipPath") {
            return Self { defs: HashMap::new() };
        }
        let mut defs: HashMap<&'a str, ClipPathDef<'a>> = HashMap::new();
        let mut rule_stack: SmallVec<Fill, 16> = SmallVec::new();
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
                    shapes: SmallBuf::new(),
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

    pub fn is_empty(&self) -> bool {
        self.defs.is_empty()
    }

    /// Rasterizes the clip mask for a shape element referencing `id`, or returns `None` if `id`
    /// does not resolve to a defined `<clipPath>` (treated as `none` / unclipped).
    pub fn resolve_shape_mask(
        &self,
        id: &str,
        ctm: Transform,
        origin: Point,
        px: u32,
        bbox: impl FnOnce() -> Option<BBox>,
    ) -> Option<Vec<u8>> {
        let mut paint_buf = Vec::new();
        let mut scratch = ClipScratch::default();
        let target = ClipTarget { ctm, origin, px };
        match self.resolve_shape_mask_with(id, target, &mut paint_buf, &mut scratch, bbox) {
            ResolvedClip::Unclipped => None,
            ResolvedClip::Empty => Some(vec![0u8; (px as usize).saturating_mul(px as usize)]),
            ResolvedClip::Mask(mask) => Some(mask.buf),
        }
    }

    /// Rasterizes the clip mask for a `<g>`/`<a>`/`<svg>` group referencing `id`, lazily
    /// scanning `after_group` only if an `objectBoundingBox` clip needs the group's bounding box.
    pub fn resolve_group_mask(
        &self,
        id: &str,
        ctm: Transform,
        origin: Point,
        px: u32,
        after_group: &str,
    ) -> Option<Vec<u8>> {
        self.resolve_shape_mask(id, ctm, origin, px, || group_bbox(after_group))
    }

    pub(super) fn resolve_shape_mask_with(
        &self,
        id: &str,
        target: ClipTarget,
        paint_buf: &mut Vec<u8>,
        scratch: &mut ClipScratch,
        bbox: impl FnOnce() -> Option<BBox>,
    ) -> ResolvedClip {
        let Some(def) = self.defs.get(id) else {
            return ResolvedClip::Unclipped;
        };
        let mut bbox_cell = Some(bbox);
        let mut cached_bbox: Option<Option<BBox>> = None;
        let mut get_bbox = || -> Option<BBox> {
            *cached_bbox.get_or_insert_with(|| bbox_cell.take().and_then(|f| f()))
        };
        let mut visiting: SmallVec<usize, MAX_CLIP_DEPTH> = SmallVec::new();
        self.rasterize_def(def, target, &mut get_bbox, &mut visiting, paint_buf, scratch)
    }

    pub(super) fn resolve_group_mask_with(
        &self,
        id: &str,
        target: ClipTarget,
        paint_buf: &mut Vec<u8>,
        scratch: &mut ClipScratch,
        after_group: &str,
    ) -> ResolvedClip {
        self.resolve_shape_mask_with(id, target, paint_buf, scratch, || group_bbox(after_group))
    }

    fn rasterize_def(
        &self,
        def: &ClipPathDef<'a>,
        target: ClipTarget,
        bbox_fn: &mut dyn FnMut() -> Option<BBox>,
        visiting: &mut SmallVec<usize, MAX_CLIP_DEPTH>,
        paint_buf: &mut Vec<u8>,
        scratch: &mut ClipScratch,
    ) -> ResolvedClip {
        let addr = std::ptr::from_ref(def).addr();
        if visiting.len() >= MAX_CLIP_DEPTH || visiting.contains(&addr) {
            return ResolvedClip::Unclipped;
        }
        if !scratch.charge_op() {
            return ResolvedClip::Empty;
        }
        visiting.push(addr);

        let px = target.px;
        let stride = px as usize;
        let len = stride.saturating_mul(stride);
        let clip_ctm = def.transform.map_or(target.ctm, |t| then(t, target.ctm));
        let shape_base_ctm = match def.units {
            ClipUnits::UserSpaceOnUse => clip_ctm,
            ClipUnits::ObjectBoundingBox => {
                let Some(bbox_tr) = bbox_fn().and_then(BBox::to_transform) else {
                    visiting.pop();
                    return ResolvedClip::Empty;
                };
                then(bbox_tr, clip_ctm)
            }
        };

        if def.shapes.is_empty() || !ctm_is_safe(shape_base_ctm) {
            visiting.pop();
            return ResolvedClip::Empty;
        }

        let mut mask: Option<Vec<u8>> = None;
        let mut mask_dirty: Option<[u32; 4]> = None;
        for cs in &def.shapes {
            if !scratch.charge_op() {
                if let Some(m) = mask {
                    scratch.recycle(m, stride, mask_dirty);
                }
                visiting.pop();
                return ResolvedClip::Empty;
            }
            if is_degenerate_shape(cs.el) {
                continue;
            }
            let sctm = cs.transform.map_or(shape_base_ctm, |t| then(t, shape_base_ctm));
            if !ctm_is_safe(sctm) {
                continue;
            }
            let mut parsed_els = Vec::new();
            let shape = if let Some(s) = element_shape(cs.el) {
                s
            } else {
                let Some(d) = element_path(cs.el) else { continue };
                if d.len() > 128 * 1024 {
                    continue;
                }
                parsed_els = convex::parse(&d);
                area::Shape::Path(parsed_els.as_slice())
            };
            if paint_buf.len() < len {
                paint_buf.resize(len, 0);
            }
            let args = PaintArgs { ctm: sctm, origin: target.origin, px, pen: None, fill: cs.clip_rule, alpha: 1.0 };
            if let Some(child_clip_id) = cs.clip_path {
                let mut shape_buf = scratch.take_zeroed(len);
                let shape_dirty = paint_shape_dirty(&shape, &args, None, &mut paint_buf[..len], &mut shape_buf);
                if let Some(sr) = shape_dirty {
                    let child_res = match self.defs.get(child_clip_id) {
                        Some(child_def) => {
                            let mut child_bbox_cached: Option<Option<BBox>> = None;
                            let mut child_bbox = || -> Option<BBox> {
                                *child_bbox_cached.get_or_insert_with(|| shape_bbox(cs.el, &parsed_els))
                            };
                            let child_target = ClipTarget { ctm: sctm, origin: target.origin, px };
                            self.rasterize_def(child_def, child_target, &mut child_bbox, visiting, paint_buf, scratch)
                        }
                        None => ResolvedClip::Unclipped,
                    };
                    match child_res {
                        ResolvedClip::Unclipped => {
                            let dst = mask.get_or_insert_with(|| scratch.take_zeroed(len));
                            union_rect(dst, &shape_buf, stride, sr, 1.0);
                            mask_dirty = union_dirty(mask_dirty, sr);
                        }
                        ResolvedClip::Empty => {}
                        ResolvedClip::Mask(child_mask) => {
                            if let Some(ir) = intersect_rect(sr, child_mask.dirty) {
                                mul_mask_rect(&mut shape_buf, &child_mask.buf, stride, ir);
                                let dst = mask.get_or_insert_with(|| scratch.take_zeroed(len));
                                union_rect(dst, &shape_buf, stride, ir, 1.0);
                                mask_dirty = union_dirty(mask_dirty, ir);
                            }
                            scratch.recycle_mask(child_mask, stride);
                        }
                    }
                }
                scratch.recycle(shape_buf, stride, shape_dirty);
            } else {
                let dst = mask.get_or_insert_with(|| scratch.take_zeroed(len));
                if let Some(sr) = paint_shape_dirty(&shape, &args, None, &mut paint_buf[..len], dst) {
                    mask_dirty = union_dirty(mask_dirty, sr);
                }
            }
        }

        let Some(mut mask) = mask else {
            visiting.pop();
            return ResolvedClip::Empty;
        };
        let Some(mut mr) = mask_dirty else {
            scratch.recycle(mask, stride, None);
            visiting.pop();
            return ResolvedClip::Empty;
        };
        if is_empty_mask_rect(&mask, stride, mr) {
            scratch.recycle(mask, stride, None);
            visiting.pop();
            return ResolvedClip::Empty;
        }

        if let Some(parent_clip_id) = def.clip_path
            && let Some(parent_def) = self.defs.get(parent_clip_id)
        {
            let parent_target = ClipTarget { ctm: clip_ctm, origin: target.origin, px };
            match self.rasterize_def(parent_def, parent_target, bbox_fn, visiting, paint_buf, scratch) {
                ResolvedClip::Unclipped => {}
                ResolvedClip::Empty => {
                    scratch.recycle(mask, stride, Some(mr));
                    visiting.pop();
                    return ResolvedClip::Empty;
                }
                ResolvedClip::Mask(parent_mask) => {
                    if let Some(ir) = intersect_rect(mr, parent_mask.dirty) {
                        mul_mask_rect(&mut mask, &parent_mask.buf, stride, mr);
                        scratch.recycle_mask(parent_mask, stride);
                        if is_empty_mask_rect(&mask, stride, ir) {
                            scratch.recycle(mask, stride, None);
                            visiting.pop();
                            return ResolvedClip::Empty;
                        }
                        mr = ir;
                    } else {
                        scratch.recycle_mask(parent_mask, stride);
                        scratch.recycle(mask, stride, Some(mr));
                        visiting.pop();
                        return ResolvedClip::Empty;
                    }
                }
            }
        }

        visiting.pop();
        ResolvedClip::Mask(ClipMask { buf: mask, dirty: mr })
    }
}

#[cfg(test)]
#[path = "clip_tests.rs"]
mod clip_tests;

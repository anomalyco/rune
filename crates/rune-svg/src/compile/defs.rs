//! Pass 1: last-wins SVG `id` table (ignoring unknown non-SVG elements), gradient href chains,
//! `<clipPath>`, `<mask>`, `<pattern>`, `<marker>`, and `<filter>` metadata extraction.

use std::collections::HashMap;
use std::sync::Arc;

use crate::geom::Transform;

use crate::css::{PropId, ResolvedProps, Stylesheet};
use crate::css::color::parse_color;
use crate::limits::{CompileBudget, SvgError};
use crate::xml::{Length, NodeId, NsKind, PreserveAspectRatio, ViewBox, XmlDoc, parse_view_box};

use super::scratch::cap_hashmap;
use super::shapes::{concat_tf, parse_transform};

/// Gradient / pattern / clip / mask coordinate space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Units {
    ObjectBoundingBox,
    UserSpaceOnUse,
}

impl Units {
    pub(crate) fn parse(s: Option<&str>, default: Self) -> Self {
        match s.map(str::trim) {
            Some("userSpaceOnUse") => Self::UserSpaceOnUse,
            Some("objectBoundingBox") => Self::ObjectBoundingBox,
            _ => default,
        }
    }
}

/// Gradient spread mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SpreadMethod {
    #[default]
    Pad,
    Reflect,
    Repeat,
}

impl SpreadMethod {
    pub(crate) fn parse(s: Option<&str>) -> Self {
        match s.map(str::trim) {
            Some("reflect") => Self::Reflect,
            Some("repeat") => Self::Repeat,
            _ => Self::Pad,
        }
    }
}

/// A single gradient color stop (`offset` in `0.0..=1.0`, straight sRGB RGBA8 or symbolic `currentColor`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GradientStop {
    pub(crate) offset: f32,
    pub(crate) color: [u8; 4],
    pub(crate) is_current_color: bool,
    pub(crate) stop_opacity: f32,
}

/// Resolved linear gradient definition.
#[derive(Clone, Debug)]
pub(crate) struct LinearGradient {
    pub(crate) x1: Length,
    pub(crate) y1: Length,
    pub(crate) x2: Length,
    pub(crate) y2: Length,
    pub(crate) units: Units,
    pub(crate) transform: Transform,
    pub(crate) spread: SpreadMethod,
    pub(crate) stops: Arc<[GradientStop]>,
}

/// Resolved radial gradient definition.
#[derive(Clone, Debug)]
pub(crate) struct RadialGradient {
    pub(crate) cx: Length,
    pub(crate) cy: Length,
    pub(crate) r: Length,
    pub(crate) fx: Option<Length>,
    pub(crate) fy: Option<Length>,
    pub(crate) fr: Length,
    pub(crate) units: Units,
    pub(crate) transform: Transform,
    pub(crate) spread: SpreadMethod,
    pub(crate) stops: Arc<[GradientStop]>,
}

/// Resolved gradient paint server.
#[derive(Clone, Debug)]
pub(crate) enum GradientDef {
    Linear(LinearGradient),
    Radial(RadialGradient),
}

/// `<mask>` type (`luminance` default vs `alpha`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MaskType {
    #[default]
    Luminance,
    Alpha,
}

/// Pass 1 indexed definitions table built once per document.
///
/// Uses `std::collections::HashMap` (SipHash) because `id` attributes and `currentColor` values
/// come from untrusted SVG input.
#[derive(Clone, Debug, Default)]
pub(crate) struct DefsTable {
    /// Last-wins SVG-namespace `id` -> `NodeId` map (ignores non-SVG foreign tags).
    pub(crate) ids: HashMap<String, NodeId>,
    /// Cached resolved stop slices keyed by `(gradient_node, current_color)`, including empty slices.
    stops_cache: HashMap<(NodeId, [u8; 4]), Arc<[GradientStop]>>,
}

impl DefsTable {
    #[cfg(feature = "animated")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .ids
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, NodeId)>());
        for k in self.ids.keys() {
            total = total.saturating_add(k.capacity());
        }
        total.saturating_add(
            self.stops_cache
                .capacity()
                .saturating_mul(std::mem::size_of::<((NodeId, [u8; 4]), Arc<[GradientStop]>)>()),
        )
    }
    #[cfg(test)]
    /// Collects all SVG elements with an `id` attribute (last-wins, matching `usvg`).
    pub(crate) fn build(doc: &XmlDoc) -> Self {
        let mut table = Self::default();
        let mut spare = Vec::new();
        table.populate_from(doc, &mut spare, 0);
        table
    }

    /// Clears this table, returning up to `max_spare_keys` non-empty-capacity key buffers to `spare_id_keys`.
    pub(crate) fn clear(&mut self, spare_id_keys: &mut Vec<String>, max_spare_keys: usize) {
        for (mut key, _) in self.ids.drain() {
            if spare_id_keys.len() < max_spare_keys && key.capacity() > 0 {
                key.clear();
                spare_id_keys.push(key);
            }
        }
        self.stops_cache.clear();
    }

    /// Rebuilds this table from `doc` (last-wins), reusing cleared key `String`s from `spare_id_keys`.
    pub(crate) fn populate_from(
        &mut self,
        doc: &XmlDoc,
        spare_id_keys: &mut Vec<String>,
        max_spare_keys: usize,
    ) {
        self.clear(spare_id_keys, max_spare_keys);
        for id in 0..doc.nodes.len() as NodeId {
            if let Some((NsKind::Svg, tag)) = doc.element_tag(id) {
                if !is_known_svg_tag(tag) {
                    continue;
                }
                if let Some(id_val) = doc.attr(id, "id") {
                    let trimmed = id_val.trim();
                    if !trimmed.is_empty() {
                        if let Some(slot) = self.ids.get_mut(trimmed) {
                            *slot = id;
                        } else {
                            let mut key = spare_id_keys.pop().unwrap_or_default();
                            key.clear();
                            key.push_str(trimmed);
                            self.ids.insert(key, id);
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn clear_and_cap(
        &mut self,
        spare_id_keys: &mut Vec<String>,
        max_spare_keys: usize,
        max_map_entries: usize,
    ) -> bool {
        self.clear(spare_id_keys, max_spare_keys);
        let kept = cap_hashmap(&mut self.ids, max_map_entries)
            | cap_hashmap(&mut self.stops_cache, max_map_entries);
        kept > 0
    }

    #[cfg(test)]
    pub(crate) fn test_caps(&self) -> (usize, usize) {
        (self.ids.capacity(), self.stops_cache.capacity())
    }

    #[cfg(test)]
    pub(crate) fn test_is_empty(&self) -> bool {
        self.ids.is_empty() && self.stops_cache.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn test_reserve(&mut self, ids: usize, stops: usize) {
        self.ids.reserve(ids);
        self.stops_cache.reserve(stops);
    }

    pub(crate) fn get(&self, id: &str) -> Option<NodeId> {
        self.ids.get(id).copied()
    }

    /// Follows a template `href`/`xlink:href` chain iteratively, enforcing `budget.max_href_chain`
    /// and breaking cycles cleanly. Returns the chain from most-specific (`start`) to base.
    pub(crate) fn resolve_href_chain(
        &self,
        doc: &XmlDoc,
        start: NodeId,
        budget: &CompileBudget,
    ) -> Result<Vec<NodeId>, SvgError> {
        let mut chain = vec![start];
        let mut cur = start;
        while let Some(href) = doc.href(cur) {
            let Some(target_id) = href.trim().strip_prefix('#') else {
                break;
            };
            let Some(next) = self.get(target_id) else {
                break;
            };
            if chain.contains(&next) {
                break;
            }
            if chain.len() >= budget.max_href_chain {
                return Err(SvgError::new(format!(
                    "SVG href chain exceeds maximum length of {}",
                    budget.max_href_chain
                )));
            }
            chain.push(next);
            cur = next;
        }
        Ok(chain)
    }

    /// Resolves a `<linearGradient>` or `<radialGradient>` node including its `href` inheritance chain.
    pub(crate) fn resolve_gradient(
        &mut self,
        doc: &XmlDoc,
        sheet: &Stylesheet,
        node: NodeId,
        current_color: [u8; 4],
        budget: &mut CompileBudget,
    ) -> Result<Option<GradientDef>, SvgError> {
        let Some((NsKind::Svg, tag)) = doc.element_tag(node) else {
            return Ok(None);
        };
        if tag != "linearGradient" && tag != "radialGradient" {
            return Ok(None);
        }
        let chain = self.resolve_href_chain(doc, node, budget)?;
        let mut units = None;
        let mut spread = None;
        let mut transform = None;
        let mut stops: Option<Arc<[GradientStop]>> = None;

        // Linear attrs.
        let (mut x1, mut y1, mut x2, mut y2) = (None, None, None, None);
        // Radial attrs.
        let (mut cx, mut cy, mut r, mut fx, mut fy, mut fr) = (None, None, None, None, None, None);

        for &nid in &chain {
            let Some((NsKind::Svg, ntag)) = doc.element_tag(nid) else {
                continue;
            };
            if ntag != "linearGradient" && ntag != "radialGradient" {
                continue;
            }
            if units.is_none() {
                if let Some(u) = doc.attr(nid, "gradientUnits") {
                    units = Some(Units::parse(Some(u), Units::ObjectBoundingBox));
                }
            }
            if spread.is_none() {
                if let Some(s) = doc.attr(nid, "spreadMethod") {
                    spread = Some(SpreadMethod::parse(Some(s)));
                }
            }
            if transform.is_none() {
                if let Some(tf) = doc.attr(nid, "gradientTransform") {
                    transform = Some(parse_transform(tf));
                }
            }
            if stops.is_none() {
                if let Some(hit) = self.stops_cache.get(&(nid, current_color)) {
                    if !hit.is_empty() {
                        stops = Some(Arc::clone(hit));
                    }
                } else {
                    let collected: Arc<[GradientStop]> =
                        collect_stops(doc, sheet, nid, current_color, budget)?.into();
                    if !collected.is_empty() {
                        stops = Some(Arc::clone(&collected));
                    }
                    self.stops_cache.insert((nid, current_color), collected);
                }
            }
            if ntag == "linearGradient" {
                if x1.is_none() {
                    x1 = doc.attr(nid, "x1").and_then(Length::parse);
                }
                if y1.is_none() {
                    y1 = doc.attr(nid, "y1").and_then(Length::parse);
                }
                if x2.is_none() {
                    x2 = doc.attr(nid, "x2").and_then(Length::parse);
                }
                if y2.is_none() {
                    y2 = doc.attr(nid, "y2").and_then(Length::parse);
                }
            } else {
                if cx.is_none() {
                    cx = doc.attr(nid, "cx").and_then(Length::parse);
                }
                if cy.is_none() {
                    cy = doc.attr(nid, "cy").and_then(Length::parse);
                }
                if r.is_none() {
                    r = doc.attr(nid, "r").and_then(Length::parse);
                }
                if fx.is_none() {
                    fx = doc.attr(nid, "fx").and_then(Length::parse);
                }
                if fy.is_none() {
                    fy = doc.attr(nid, "fy").and_then(Length::parse);
                }
                if fr.is_none() {
                    fr = doc.attr(nid, "fr").and_then(Length::parse);
                }
            }
        }

        let Some(stops) = stops else {
            return Ok(None);
        };
        let units = units.unwrap_or(Units::ObjectBoundingBox);
        let spread = spread.unwrap_or(SpreadMethod::Pad);
        let transform = transform.unwrap_or(Transform::IDENTITY);

        if tag == "linearGradient" {
            Ok(Some(GradientDef::Linear(LinearGradient {
                x1: x1.unwrap_or(Length::Percent(0.0)),
                y1: y1.unwrap_or(Length::Percent(0.0)),
                x2: x2.unwrap_or(Length::Percent(1.0)),
                y2: y2.unwrap_or(Length::Percent(0.0)),
                units,
                transform,
                spread,
                stops,
            })))
        } else {
            Ok(Some(GradientDef::Radial(RadialGradient {
                cx: cx.unwrap_or(Length::Percent(0.5)),
                cy: cy.unwrap_or(Length::Percent(0.5)),
                r: r.unwrap_or(Length::Percent(0.5)),
                fx,
                fy,
                fr: fr.unwrap_or(Length::Px(0.0)),
                units,
                transform,
                spread,
                stops,
            })))
        }
    }

    /// Resolves `<pattern>` geometry and content node through its `href` chain.
    pub(crate) fn resolve_pattern_meta(
        &self,
        doc: &XmlDoc,
        node: NodeId,
        budget: &CompileBudget,
    ) -> Result<Option<PatternMeta>, SvgError> {
        let Some((NsKind::Svg, "pattern")) = doc.element_tag(node) else {
            return Ok(None);
        };
        let chain = self.resolve_href_chain(doc, node, budget)?;
        let (mut x, mut y, mut w, mut h) = (None, None, None, None);
        let mut units = None;
        let mut content_units = None;
        let mut transform = None;
        let mut view_box = None;
        let mut par = None;
        let mut content_node = None;

        for &nid in &chain {
            if !matches!(doc.element_tag(nid), Some((NsKind::Svg, "pattern"))) {
                continue;
            }
            if x.is_none() {
                x = doc.attr(nid, "x").and_then(Length::parse);
            }
            if y.is_none() {
                y = doc.attr(nid, "y").and_then(Length::parse);
            }
            if w.is_none() {
                w = doc.attr(nid, "width").and_then(Length::parse);
            }
            if h.is_none() {
                h = doc.attr(nid, "height").and_then(Length::parse);
            }
            if units.is_none() {
                if let Some(u) = doc.attr(nid, "patternUnits") {
                    units = Some(Units::parse(Some(u), Units::ObjectBoundingBox));
                }
            }
            if content_units.is_none() {
                if let Some(u) = doc.attr(nid, "patternContentUnits") {
                    content_units = Some(Units::parse(Some(u), Units::UserSpaceOnUse));
                }
            }
            if transform.is_none() {
                if let Some(tf) = doc.attr(nid, "patternTransform") {
                    transform = Some(parse_transform(tf));
                }
            }
            if view_box.is_none() {
                view_box = doc.attr(nid, "viewBox").and_then(parse_view_box);
            }
            if par.is_none() {
                par = doc.attr(nid, "preserveAspectRatio").map(PreserveAspectRatio::parse);
            }
            if content_node.is_none() && doc.children(nid).next().is_some() {
                content_node = Some(nid);
            }
        }
        let (Some(w), Some(h), Some(content_node)) = (w, h, content_node) else {
            return Ok(None);
        };
        Ok(Some(PatternMeta {
            x: x.unwrap_or(Length::Px(0.0)),
            y: y.unwrap_or(Length::Px(0.0)),
            w,
            h,
            units: units.unwrap_or(Units::ObjectBoundingBox),
            content_units: content_units.unwrap_or(Units::UserSpaceOnUse),
            transform: transform.unwrap_or(Transform::IDENTITY),
            view_box,
            par: par.unwrap_or_default(),
            content_node,
        }))
    }
}

/// Resolved `<pattern>` metadata.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PatternMeta {
    pub(crate) x: Length,
    pub(crate) y: Length,
    pub(crate) w: Length,
    pub(crate) h: Length,
    pub(crate) units: Units,
    pub(crate) content_units: Units,
    pub(crate) transform: Transform,
    pub(crate) view_box: Option<ViewBox>,
    pub(crate) par: PreserveAspectRatio,
    pub(crate) content_node: NodeId,
}

fn collect_stops(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    grad_node: NodeId,
    current_color: [u8; 4],
    budget: &mut CompileBudget,
) -> Result<Vec<GradientStop>, SvgError> {
    let mut stops = Vec::new();
    let mut prev_offset = 0.0f32;
    let mut ancestors = ancestor_chain(doc, grad_node);
    let mut props = ResolvedProps::new();

    for child in doc.children(grad_node) {
        if !matches!(doc.element_tag(child), Some((NsKind::Svg, "stop"))) {
            continue;
        }
        budget.charge_nodes(1)?;
        ancestors.push(child);
        sheet.resolve_props_into(doc, &ancestors, budget, &mut props)?;
        ancestors.pop();

        let raw_off = doc.attr(child, "offset").unwrap_or("0").trim();
        let off = if let Some(p) = raw_off.strip_suffix('%') {
            p.trim().parse::<f32>().unwrap_or(0.0) / 100.0
        } else {
            raw_off.parse::<f32>().unwrap_or(0.0)
        };
        let offset = if off.is_finite() {
            off.clamp(0.0, 1.0).max(prev_offset)
        } else {
            prev_offset
        };
        prev_offset = offset;

        let raw_stop_col = props.get(PropId::StopColor).map(str::trim);
        let is_current = raw_stop_col.is_some_and(|v| v.eq_ignore_ascii_case("currentColor"));
        let stop_op = props
            .get(PropId::StopOpacity)
            .map_or(1.0, |v| parse_opacity(v, 1.0));
        let mut col = raw_stop_col
            .and_then(|v| parse_color(v, current_color))
            .unwrap_or([0, 0, 0, 255]);
        col[3] = ((f32::from(col[3]) * stop_op).round().clamp(0.0, 255.0)) as u8;
        stops.push(GradientStop {
            offset,
            color: col,
            is_current_color: is_current,
            stop_opacity: stop_op,
        });
    }
    Ok(stops)
}

/// Builds the root-to-node ancestor chain iteratively.
pub(crate) fn ancestor_chain(doc: &XmlDoc, node: NodeId) -> Vec<NodeId> {
    let mut chain = Vec::new();
    let mut cur = Some(node);
    while let Some(id) = cur {
        chain.push(id);
        cur = doc.node(id).parent;
    }
    chain.reverse();
    chain
}

/// Parses an SVG opacity (`0.0..=1.0`, or percentage `0%..=100%`).
pub(crate) fn parse_opacity(raw: &str, default: f32) -> f32 {
    let t = raw.trim();
    let v = if let Some(p) = t.strip_suffix('%') {
        p.trim().parse::<f32>().ok().map(|n| n / 100.0)
    } else {
        t.parse::<f32>().ok()
    };
    match v {
        Some(n) if n.is_finite() => n.clamp(0.0, 1.0),
        _ => default,
    }
}

/// Resolves `objectBoundingBox` -> user-space matrix for `bbox = [x0, y0, x1, y1]`.
pub(crate) fn bbox_to_user_tf(bbox: [f32; 4], extra: Transform) -> Transform {
    let bw = bbox[2] - bbox[0];
    let bh = bbox[3] - bbox[1];
    let map = Transform::new(bw, 0.0, 0.0, bh, bbox[0], bbox[1]);
    concat_tf(map, extra)
}

/// Returns whether `tag` is a known SVG element (non-SVG/unknown custom elements are excluded from
/// the last-wins `id` table, matching `usvg` behavior).
fn is_known_svg_tag(tag: &str) -> bool {
    matches!(
        tag,
        "svg"
            | "g"
            | "defs"
            | "symbol"
            | "use"
            | "switch"
            | "a"
            | "path"
            | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "polyline"
            | "polygon"
            | "image"
            | "text"
            | "tspan"
            | "tref"
            | "textPath"
            | "foreignObject"
            | "linearGradient"
            | "radialGradient"
            | "stop"
            | "pattern"
            | "clipPath"
            | "mask"
            | "marker"
            | "filter"
            | "feGaussianBlur"
            | "feDropShadow"
            | "feOffset"
            | "feFlood"
            | "feColorMatrix"
            | "feBlend"
            | "feComposite"
            | "feMerge"
            | "feMergeNode"
            | "feImage"
            | "feComponentTransfer"
            | "feFuncR"
            | "feFuncG"
            | "feFuncB"
            | "feFuncA"
            | "feMorphology"
            | "feConvolveMatrix"
            | "feTile"
            | "feTurbulence"
            | "feDisplacementMap"
            | "feDiffuseLighting"
            | "feSpecularLighting"
            | "style"
            | "title"
            | "desc"
            | "metadata"
    )
}
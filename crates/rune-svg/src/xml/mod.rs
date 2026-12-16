//! Iterative zero-recursion XML DOM arena and SVG root viewport / `viewBox` / `preserveAspectRatio` resolver.

pub(crate) mod entity;
pub(crate) mod scan;

use crate::geom::Transform;

use crate::limits::{CompileBudget, SvgError};
use scan::{RawAttr, XmlScanner, XmlToken};

pub(crate) const SVG_NS: &str = "http://www.w3.org/2000/svg";
pub(crate) const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// Index into [`XmlDoc::nodes`].
pub(crate) type NodeId = u32;

/// Element namespace classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NsKind {
    Svg,
    Xlink,
    Xml,
    Other,
}

/// An XML attribute stored on an element node.
#[derive(Clone, Debug)]
pub(crate) struct XmlAttr {
    pub(crate) ns: NsKind,
    pub(crate) local: Box<str>,
    pub(crate) value: Box<str>,
}

/// Kind of node in [`XmlDoc`].
#[derive(Clone, Debug)]
pub(crate) enum NodeKind {
    Element {
        ns: NsKind,
        tag: Box<str>,
        attrs: Vec<XmlAttr>,
    },
    Text(Box<str>),
}

/// Arena-allocated XML node (zero recursive `Drop`).
#[derive(Clone, Debug)]
pub(crate) struct XmlNode {
    pub(crate) kind: NodeKind,
    pub(crate) parent: Option<NodeId>,
    pub(crate) first_child: Option<NodeId>,
    pub(crate) last_child: Option<NodeId>,
    pub(crate) prev_sibling: Option<NodeId>,
    pub(crate) next_sibling: Option<NodeId>,
}

/// Parsed XML document stored in a flat arena.
#[derive(Clone, Debug)]
pub(crate) struct XmlDoc {
    pub(crate) nodes: Vec<XmlNode>,
    pub(crate) root: NodeId,
}

impl XmlDoc {
    /// Parses an SVG XML document iteratively while enforcing `budget.max_xml_depth` and `budget.max_nodes`.
    pub(crate) fn parse(input: &str, budget: &mut CompileBudget) -> Result<Self, SvgError> {
        let mut scanner = XmlScanner::new(input, budget.max_bytes);
        let mut nodes: Vec<XmlNode> = Vec::new();
        let mut stack: Vec<(NodeId, Box<str>, Box<str>, Vec<(Box<str>, NsKind)>)> = Vec::new();
        let mut root: Option<NodeId> = None;

        while let Some(tok) = scanner.next_token()? {
            match tok {
                XmlToken::OpenTag {
                    prefix,
                    local,
                    attrs,
                    self_closing,
                } => {
                    // Check XML container nesting depth (root <svg> is 0; up to max_xml_depth
                    // nested open containers inside root, plus leaf self-closing elements inside them).
                    let limit = if self_closing {
                        budget.max_xml_depth + 1
                    } else {
                        budget.max_xml_depth
                    };
                    if stack.len() > limit {
                        return Err(SvgError::new(format!(
                            "SVG exceeds maximum nesting depth of {}",
                            budget.max_xml_depth
                        )));
                    }
                    budget.charge_nodes(1)?;

                    let mut ns_bindings = stack
                        .last()
                        .map(|(_, _, _, b)| b.clone())
                        .unwrap_or_default();
                    for a in &attrs {
                        if a.prefix.is_empty() && a.local.as_ref() == "xmlns" {
                            let kind = classify_ns(&a.value);
                            set_ns_binding(&mut ns_bindings, "", kind);
                        } else if a.prefix.as_ref() == "xmlns" {
                            let kind = classify_ns(&a.value);
                            set_ns_binding(&mut ns_bindings, &a.local, kind);
                        }
                    }
                    let elem_ns = if prefix.is_empty() {
                        lookup_ns(&ns_bindings, "").unwrap_or(NsKind::Svg)
                    } else {
                        lookup_ns(&ns_bindings, &prefix).unwrap_or(NsKind::Other)
                    };

                    let resolved_attrs = resolve_attrs(attrs, &ns_bindings);
                    let id = nodes.len() as NodeId;
                    let parent = stack.last().map(|(pid, _, _, _)| *pid);
                    nodes.push(XmlNode {
                        kind: NodeKind::Element {
                            ns: elem_ns,
                            tag: local.clone(),
                            attrs: resolved_attrs,
                        },
                        parent,
                        first_child: None,
                        last_child: None,
                        prev_sibling: None,
                        next_sibling: None,
                    });
                    if let Some(pid) = parent {
                        link_child(&mut nodes, pid, id);
                    } else if root.is_none() {
                        root = Some(id);
                    } else {
                        return Err(SvgError::new("SVG: multiple root XML elements"));
                    }
                    if !self_closing {
                        stack.push((id, prefix, local, ns_bindings));
                    }
                }
                XmlToken::CloseTag { prefix, local } => {
                    let Some((_, open_p, open_l, _)) = stack.pop() else {
                        return Err(SvgError::new("SVG: unexpected closing XML tag"));
                    };
                    if open_p != prefix || open_l != local {
                        return Err(SvgError::new("SVG: mismatched closing XML tag"));
                    }
                }
                XmlToken::Text(text) => {
                    if let Some(&(pid, _, _, _)) = stack.last() {
                        if !text.is_empty() {
                            budget.charge_nodes(1)?;
                            let id = nodes.len() as NodeId;
                            nodes.push(XmlNode {
                                kind: NodeKind::Text(text.into_boxed_str()),
                                parent: Some(pid),
                                first_child: None,
                                last_child: None,
                                prev_sibling: None,
                                next_sibling: None,
                            });
                            link_child(&mut nodes, pid, id);
                        }
                    } else if !text.trim().is_empty() {
                        return Err(SvgError::new("SVG: unexpected text outside root element"));
                    }
                }
            }
        }

        if !stack.is_empty() {
            return Err(SvgError::new("SVG: unclosed XML element"));
        }
        let root = root.ok_or_else(|| SvgError::new("SVG: empty XML document"))?;
        Ok(Self { nodes, root })
    }

    /// Parses an SVG inner fragment (without an outer `<svg>` wrapper) directly under a synthetic
    /// root `<svg>` node with zero string allocation or XML rewriting.
    pub(crate) fn parse_fragment(input: &str, budget: &mut CompileBudget) -> Result<Self, SvgError> {
        let mut scanner = XmlScanner::new(input, budget.max_bytes);
        let mut nodes: Vec<XmlNode> = vec![XmlNode {
            kind: NodeKind::Element {
                ns: NsKind::Svg,
                tag: "svg".into(),
                attrs: Vec::new(),
            },
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
        }];
        let mut stack: Vec<(NodeId, Box<str>, Box<str>, Vec<(Box<str>, NsKind)>)> = vec![(
            0,
            "".into(),
            "svg".into(),
            vec![("xlink".into(), NsKind::Xlink)],
        )];

        while let Some(tok) = scanner.next_token()? {
            match tok {
                XmlToken::OpenTag {
                    prefix,
                    local,
                    attrs,
                    self_closing,
                } => {
                    let limit = if self_closing {
                        budget.max_xml_depth + 1
                    } else {
                        budget.max_xml_depth
                    };
                    if stack.len() > limit {
                        return Err(SvgError::new(format!(
                            "SVG exceeds maximum nesting depth of {}",
                            budget.max_xml_depth
                        )));
                    }
                    budget.charge_nodes(1)?;
                    let mut ns_bindings = stack
                        .last()
                        .map(|(_, _, _, b)| b.clone())
                        .unwrap_or_default();
                    for a in &attrs {
                        if a.prefix.is_empty() && a.local.as_ref() == "xmlns" {
                            set_ns_binding(&mut ns_bindings, "", classify_ns(&a.value));
                        } else if a.prefix.as_ref() == "xmlns" {
                            set_ns_binding(&mut ns_bindings, &a.local, classify_ns(&a.value));
                        }
                    }
                    let elem_ns = if prefix.is_empty() {
                        lookup_ns(&ns_bindings, "").unwrap_or(NsKind::Svg)
                    } else {
                        lookup_ns(&ns_bindings, &prefix).unwrap_or(NsKind::Other)
                    };
                    let resolved_attrs = resolve_attrs(attrs, &ns_bindings);
                    let id = nodes.len() as NodeId;
                    let parent = stack.last().map(|(pid, _, _, _)| *pid);
                    nodes.push(XmlNode {
                        kind: NodeKind::Element {
                            ns: elem_ns,
                            tag: local.clone(),
                            attrs: resolved_attrs,
                        },
                        parent,
                        first_child: None,
                        last_child: None,
                        prev_sibling: None,
                        next_sibling: None,
                    });
                    if let Some(pid) = parent {
                        link_child(&mut nodes, pid, id);
                    }
                    if !self_closing {
                        stack.push((id, prefix, local, ns_bindings));
                    }
                }
                XmlToken::CloseTag { prefix, local } => {
                    if stack.len() <= 1 {
                        return Err(SvgError::new("SVG: unexpected closing XML tag"));
                    }
                    let Some((_, open_p, open_l, _)) = stack.pop() else {
                        return Err(SvgError::new("SVG: unexpected closing XML tag"));
                    };
                    if open_p != prefix || open_l != local {
                        return Err(SvgError::new("SVG: mismatched closing XML tag"));
                    }
                }
                XmlToken::Text(text) => {
                    if !text.is_empty()
                        && let Some(&(pid, _, _, _)) = stack.last()
                    {
                        budget.charge_nodes(1)?;
                        let id = nodes.len() as NodeId;
                        nodes.push(XmlNode {
                            kind: NodeKind::Text(text.into_boxed_str()),
                            parent: Some(pid),
                            first_child: None,
                            last_child: None,
                            prev_sibling: None,
                            next_sibling: None,
                        });
                        link_child(&mut nodes, pid, id);
                    }
                }
            }
        }
        if stack.len() != 1 {
            return Err(SvgError::new("SVG: unclosed XML element"));
        }
        Ok(Self { nodes, root: 0 })
    }

    /// When a fragment consists solely of a single root `<svg ...>...</svg>` element (ignoring
    /// surrounding whitespace text), promotes that element to `self.root` so root attributes
    /// inherit cleanly without triggering nested-`<svg>` double viewport transforms.
    pub(crate) fn unwrap_single_svg_root(&mut self) {
        let mut only_svg: Option<NodeId> = None;
        for cid in self.children(self.root) {
            match &self.nodes[cid as usize].kind {
                NodeKind::Element { ns: NsKind::Svg, tag, .. } if tag.as_ref() == "svg" => {
                    if only_svg.is_some() {
                        return;
                    }
                    only_svg = Some(cid);
                }
                NodeKind::Text(t) if t.trim().is_empty() => {}
                _ => return,
            }
        }
        if let Some(svg_id) = only_svg {
            self.root = svg_id;
            self.nodes[svg_id as usize].parent = None;
        }
    }

    #[inline]
    pub(crate) fn node(&self, id: NodeId) -> &XmlNode {
        &self.nodes[id as usize]
    }

    #[inline]
    pub(crate) fn element_tag(&self, id: NodeId) -> Option<(NsKind, &str)> {
        match &self.nodes[id as usize].kind {
            NodeKind::Element { ns, tag, .. } => Some((*ns, tag.as_ref())),
            NodeKind::Text(_) => None,
        }
    }

    #[inline]
    pub(crate) fn is_svg_element(&self, id: NodeId) -> bool {
        matches!(
            &self.nodes[id as usize].kind,
            NodeKind::Element {
                ns: NsKind::Svg,
                ..
            }
        )
    }

    #[inline]
    pub(crate) fn attrs(&self, id: NodeId) -> &[XmlAttr] {
        match &self.nodes[id as usize].kind {
            NodeKind::Element { attrs, .. } => attrs,
            NodeKind::Text(_) => &[],
        }
    }

    /// Gets an unprefixed (or SVG-ns) attribute by local name.
    pub(crate) fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.attrs(id)
            .iter()
            .find(|a| a.ns == NsKind::Svg && a.local.as_ref() == name)
            .map(|a| a.value.as_ref())
    }

    /// Gets `xml:space` or another `xml:*` attribute.
    pub(crate) fn xml_attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.attrs(id)
            .iter()
            .find(|a| a.ns == NsKind::Xml && a.local.as_ref() == name)
            .map(|a| a.value.as_ref())
    }

    /// SVG 2 `href` precedence: unprefixed `href` first, then `xlink:href`.
    pub(crate) fn href(&self, id: NodeId) -> Option<&str> {
        let attrs = self.attrs(id);
        if let Some(a) = attrs
            .iter()
            .find(|a| a.ns == NsKind::Svg && a.local.as_ref() == "href")
        {
            return Some(a.value.as_ref());
        }
        attrs
            .iter()
            .find(|a| a.ns == NsKind::Xlink && a.local.as_ref() == "href")
            .map(|a| a.value.as_ref())
    }

    /// Iterates direct children of `parent`.
    pub(crate) fn children(&self, parent: NodeId) -> ChildIter<'_> {
        ChildIter {
            doc: self,
            cur: self.nodes[parent as usize].first_child,
        }
    }

    /// Collects all descendant text content of `root_id` iteratively (for `<style>`, `<tref>`, etc.).
    pub(crate) fn collect_text(&self, root_id: NodeId, limit: usize) -> Result<String, SvgError> {
        let mut out = String::new();
        let mut stack = Vec::new();
        let mut child = self.nodes[root_id as usize].first_child;
        let mut rev = Vec::new();
        while let Some(c) = child {
            rev.push(c);
            child = self.nodes[c as usize].next_sibling;
        }
        for c in rev.into_iter().rev() {
            stack.push(c);
        }
        while let Some(id) = stack.pop() {
            match &self.nodes[id as usize].kind {
                NodeKind::Text(t) => {
                    if out.len().saturating_add(t.len()) > limit {
                        return Err(SvgError::new("SVG text content exceeds maximum budget"));
                    }
                    out.push_str(t);
                }
                NodeKind::Element { .. } => {
                    let mut c = self.nodes[id as usize].first_child;
                    let mut children = Vec::new();
                    while let Some(cid) = c {
                        children.push(cid);
                        c = self.nodes[cid as usize].next_sibling;
                    }
                    for cid in children.into_iter().rev() {
                        stack.push(cid);
                    }
                }
            }
        }
        Ok(out)
    }
}

pub(crate) struct ChildIter<'a> {
    doc: &'a XmlDoc,
    cur: Option<NodeId>,
}

impl Iterator for ChildIter<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        let id = self.cur?;
        self.cur = self.doc.nodes[id as usize].next_sibling;
        Some(id)
    }
}

fn link_child(nodes: &mut [XmlNode], parent: NodeId, child: NodeId) {
    if let Some(last) = nodes[parent as usize].last_child {
        nodes[last as usize].next_sibling = Some(child);
        nodes[child as usize].prev_sibling = Some(last);
    } else {
        nodes[parent as usize].first_child = Some(child);
    }
    nodes[parent as usize].last_child = Some(child);
}

fn classify_ns(uri: &str) -> NsKind {
    match uri {
        SVG_NS => NsKind::Svg,
        XLINK_NS => NsKind::Xlink,
        "http://www.w3.org/XML/1998/namespace" => NsKind::Xml,
        _ => NsKind::Other,
    }
}

fn set_ns_binding(bindings: &mut Vec<(Box<str>, NsKind)>, prefix: &str, kind: NsKind) {
    if let Some(slot) = bindings.iter_mut().find(|(p, _)| p.as_ref() == prefix) {
        slot.1 = kind;
    } else {
        bindings.push((prefix.into(), kind));
    }
}

fn lookup_ns(bindings: &[(Box<str>, NsKind)], prefix: &str) -> Option<NsKind> {
    bindings
        .iter()
        .find(|(p, _)| p.as_ref() == prefix)
        .map(|(_, k)| *k)
}

fn resolve_attrs(raw: Vec<RawAttr>, bindings: &[(Box<str>, NsKind)]) -> Vec<XmlAttr> {
    let mut out = Vec::with_capacity(raw.len());
    for a in raw {
        if (a.prefix.is_empty() && a.local.as_ref() == "xmlns") || a.prefix.as_ref() == "xmlns" {
            continue;
        }
        let ns = if a.prefix.is_empty() {
            NsKind::Svg
        } else if a.prefix.as_ref() == "xml" {
            NsKind::Xml
        } else {
            lookup_ns(bindings, &a.prefix).unwrap_or(NsKind::Other)
        };
        out.push(XmlAttr {
            ns,
            local: a.local,
            value: a.value,
        });
    }
    out
}

/// SVG `viewBox` rectangle `[x, y, width, height]` with positive finite `width` and `height`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// SVG `preserveAspectRatio` alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AspectAlign {
    None,
    XMinYMin,
    XMidYMin,
    XMaxYMin,
    XMinYMid,
    XMidYMid,
    XMaxYMid,
    XMinYMax,
    XMidYMax,
    XMaxYMax,
}

/// SVG `preserveAspectRatio` setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreserveAspectRatio {
    pub align: AspectAlign,
    pub slice: bool,
}

impl Default for PreserveAspectRatio {
    fn default() -> Self {
        Self {
            align: AspectAlign::XMidYMid,
            slice: false,
        }
    }
}

impl PreserveAspectRatio {
    pub fn parse(s: &str) -> Self {
        let mut parts = s.split_ascii_whitespace();
        let mut first = parts.next().unwrap_or("");
        if first.eq_ignore_ascii_case("defer") {
            first = parts.next().unwrap_or("");
        }
        let align = match first {
            "none" => AspectAlign::None,
            "xMinYMin" => AspectAlign::XMinYMin,
            "xMidYMin" => AspectAlign::XMidYMin,
            "xMaxYMin" => AspectAlign::XMaxYMin,
            "xMinYMid" => AspectAlign::XMinYMid,
            "xMidYMid" => AspectAlign::XMidYMid,
            "xMaxYMid" => AspectAlign::XMaxYMid,
            "xMinYMax" => AspectAlign::XMinYMax,
            "xMidYMax" => AspectAlign::XMidYMax,
            "xMaxYMax" => AspectAlign::XMaxYMax,
            _ => AspectAlign::XMidYMid,
        };
        let slice = parts.next().is_some_and(|m| m == "slice");
        Self { align, slice }
    }
}

/// Computes the transform mapping `vb` into destination rectangle `(dx, dy, dw, dh)` honoring `par`.
pub fn view_box_transform(
    vb: ViewBox,
    dx: f32,
    dy: f32,
    dw: f32,
    dh: f32,
    par: PreserveAspectRatio,
) -> Transform {
    if !(vb.x.is_finite() && vb.y.is_finite() && vb.w.is_finite() && vb.h.is_finite())
        || !(dx.is_finite() && dy.is_finite() && dw.is_finite() && dh.is_finite())
        || vb.w <= 0.0
        || vb.h <= 0.0
        || dw <= 0.0
        || dh <= 0.0
    {
        return Transform::IDENTITY;
    }
    let sx = dw / vb.w;
    let sy = dh / vb.h;
    if !sx.is_finite() || !sy.is_finite() {
        return Transform::IDENTITY;
    }
    if par.align == AspectAlign::None {
        let tx = dx - vb.x * sx;
        let ty = dy - vb.y * sy;
        return if tx.is_finite() && ty.is_finite() {
            Transform::new(sx, 0.0, 0.0, sy, tx, ty)
        } else {
            Transform::IDENTITY
        };
    }
    let scale = if par.slice { sx.max(sy) } else { sx.min(sy) };
    let extra_x = dw - vb.w * scale;
    let extra_y = dh - vb.h * scale;
    if !(scale.is_finite() && extra_x.is_finite() && extra_y.is_finite()) {
        return Transform::IDENTITY;
    }
    let ax = match par.align {
        AspectAlign::XMinYMin | AspectAlign::XMinYMid | AspectAlign::XMinYMax => 0.0,
        AspectAlign::XMidYMin | AspectAlign::XMidYMid | AspectAlign::XMidYMax => 0.5,
        AspectAlign::XMaxYMin | AspectAlign::XMaxYMid | AspectAlign::XMaxYMax => 1.0,
        AspectAlign::None => 0.0,
    };
    let ay = match par.align {
        AspectAlign::XMinYMin | AspectAlign::XMidYMin | AspectAlign::XMaxYMin => 0.0,
        AspectAlign::XMinYMid | AspectAlign::XMidYMid | AspectAlign::XMaxYMid => 0.5,
        AspectAlign::XMinYMax | AspectAlign::XMidYMax | AspectAlign::XMaxYMax => 1.0,
        AspectAlign::None => 0.0,
    };
    let tx = dx + extra_x * ax - vb.x * scale;
    let ty = dy + extra_y * ay - vb.y * scale;
    if tx.is_finite() && ty.is_finite() {
        Transform::new(scale, 0.0, 0.0, scale, tx, ty)
    } else {
        Transform::IDENTITY
    }
}

/// Parses an SVG `viewBox="x y w h"` attribute.
pub fn parse_view_box(s: &str) -> Option<ViewBox> {
    let mut nums = [0.0f32; 4];
    let mut count = 0usize;
    for tok in s.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        if tok.is_empty() {
            continue;
        }
        if count >= 4 {
            return None;
        }
        let v: f32 = tok.parse().ok()?;
        if !v.is_finite() {
            return None;
        }
        nums[count] = v;
        count += 1;
    }
    if count == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some(ViewBox {
            x: nums[0],
            y: nums[1],
            w: nums[2],
            h: nums[3],
        })
    } else {
        None
    }
}

/// Parsed CSS/SVG length distinguishing unitless numbers (fractions under `objectBoundingBox`)
/// from explicit absolute units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Length {
    Number(f32),
    Px(f32),
    Percent(f32),
    Em(f32),
    Ex(f32),
}

impl Length {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        if let Some(num) = s.strip_suffix('%') {
            let v: f32 = num.trim().parse().ok()?;
            return v.is_finite().then_some(Self::Percent(v / 100.0));
        }
        let unit_start = s
            .bytes()
            .rposition(|b| !b.is_ascii_alphabetic())
            .map(|i| i + 1)
            .unwrap_or(0);
        let (num_s, unit) = s.split_at(unit_start);
        let v: f32 = num_s.trim().parse().ok()?;
        if !v.is_finite() {
            return None;
        }
        if unit.is_empty() {
            return Some(Self::Number(v));
        }
        let px = match unit.to_ascii_lowercase().as_str() {
            "px" => v,
            "in" => v * 96.0,
            "cm" => v * (96.0 / 2.54),
            "mm" => v * (96.0 / 25.4),
            "pt" => v * (96.0 / 72.0),
            "pc" => v * 16.0,
            "em" | "rem" => return Some(Self::Em(v)),
            "ex" => return Some(Self::Ex(v)),
            _ => return None,
        };
        px.is_finite().then_some(Self::Px(px))
    }

    /// Resolves in `userSpaceOnUse` coordinates.
    pub(crate) fn resolve(self, ref_len: f32, font_size: f32) -> f32 {
        match self {
            Self::Number(v) | Self::Px(v) => v,
            Self::Percent(p) => p * ref_len,
            Self::Em(v) => v * font_size,
            Self::Ex(v) => v * font_size * 0.5,
        }
    }

    /// Resolves under `objectBoundingBox` units where unitless numbers are fractions `0.0..=1.0`
    /// of `bbox_extent`.
    pub(crate) fn resolve_bbox(self, bbox_extent: f32, font_size: f32) -> f32 {
        match self {
            Self::Number(v) | Self::Percent(v) => v * bbox_extent,
            Self::Px(v) => v,
            Self::Em(v) => v * font_size,
            Self::Ex(v) => v * font_size * 0.5,
        }
    }
}

/// Resolves root `<svg>` intrinsic CSS-pixel dimensions `[w, h]` and optional `viewBox`.
pub(crate) fn resolve_root_viewport(
    doc: &XmlDoc,
) -> Result<([f32; 2], Option<ViewBox>, PreserveAspectRatio), SvgError> {
    let Some((NsKind::Svg, "svg")) = doc.element_tag(doc.root) else {
        return Err(SvgError::new("SVG: root element is not <svg>"));
    };
    let vb = doc.attr(doc.root, "viewBox").and_then(parse_view_box);
    let par = doc
        .attr(doc.root, "preserveAspectRatio")
        .map(PreserveAspectRatio::parse)
        .unwrap_or_default();
    let w_attr = doc.attr(doc.root, "width").and_then(Length::parse);
    let h_attr = doc.attr(doc.root, "height").and_then(Length::parse);
    let font_size = 12.0;

    let abs_len = |len: Option<Length>| -> Option<f32> {
        match len? {
            Length::Number(v) | Length::Px(v) => Some(v),
            Length::Em(v) => Some(v * font_size),
            Length::Ex(v) => Some(v * font_size * 0.5),
            Length::Percent(_) => None,
        }
    };
    let pct_len = |len: Option<Length>| -> f32 {
        match len {
            Some(Length::Percent(p)) => p,
            _ => 1.0,
        }
    };

    let (w, h) = match (abs_len(w_attr), abs_len(h_attr), vb) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(v)) => {
            let h = if matches!(h_attr, Some(Length::Percent(_))) {
                v.h * pct_len(h_attr)
            } else {
                w * (v.h / v.w)
            };
            (w, h)
        }
        (None, Some(h), Some(v)) => {
            let w = if matches!(w_attr, Some(Length::Percent(_))) {
                v.w * pct_len(w_attr)
            } else {
                h * (v.w / v.h)
            };
            (w, h)
        }
        (None, None, Some(v)) => (v.w * pct_len(w_attr), v.h * pct_len(h_attr)),
        (Some(w), None, None) => (w, 100.0 * pct_len(h_attr)),
        (None, Some(h), None) => (100.0 * pct_len(w_attr), h),
        (None, None, None) => (100.0 * pct_len(w_attr), 100.0 * pct_len(h_attr)),
    };

    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err(SvgError::new("SVG has invalid or zero dimensions"));
    }
    Ok(([w, h], vb, par))
}
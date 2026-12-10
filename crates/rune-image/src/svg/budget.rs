//! Iterative pre-parse XML budget checks run before `usvg::Tree::from_xmltree`.
//!
//! Guards every DoS vector that executes inside `usvg` / `simplecss` before `check_tree_budget`
//! inspects the resolved `usvg::Tree`:
//! 1. Acyclic `<mask>`, `<clipPath>`, `<pattern>`, `<filter>`, and `<feImage>` DAG fan-out,
//!    deep resource chains, template `href` chains, and flat `O(R^2)` `collect_*` deduplication.
//! 2. Acyclic `<marker>` DAG fan-out and vertex-count multiplication (`marker-start`,
//!    `marker-mid`, `marker-end`, and CSS `marker` shorthand).
//! 3. CSS descendant-combinator backtracking (`C(depth, k)`) in `simplecss::Selector::matches_impl`.
//! 4. Long CSS `<style>` blocks, comma-selector cloning, value-term lists, and inline `style="..."`
//!    declarations (`simplecss::Stream::gen_text_pos` `O(n^2)`).
//! 5. `<tref>` text amplification and linear `id` scans in `usvg::svgtree::text::resolve_tref_text`
//!    (plus `<use>`-amplified `<text>` allocations), even with `resvg`'s `text` feature off.
//! 6. `<use>` subtree fan-out and combined XML + `<use>` nesting depth using SVG 2 `href`
//!    precedence (unprefixed `href` before `xlink:href`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use resvg::usvg::roxmltree::{Document, Node, NodeId};

use super::css::{
    self, MAX_CSS_SCAN_BYTES, MAX_CSS_STYLE_BYTES, MAX_TOTAL_INLINE_STYLE_BYTES,
    MAX_TOTAL_INLINE_STYLE_DECLARATIONS, PropRef, PropTarget, RefProp, StylesheetBudget,
};
use super::imp::MAX_SVG_NODES;
use crate::ImageError;

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// Maximum instantiated resource subtrees (`<mask>`, `<marker>`, `<clipPath>`, `<pattern>`,
/// `<filter>`, `<feImage>`, and CSS filter functions) across an expanded SVG tree.
pub(super) const MAX_SVG_RESOURCE_REFS: usize = 4_096;
/// Maximum nesting depth of resource references (`<mask>`, `<marker>`, `<clipPath>`, `<pattern>`,
/// `<filter>`, `<feImage>`). Distinct from `MAX_SVG_DEPTH` (XML / `<use>` nesting).
pub(super) const MAX_SVG_RESOURCE_DEPTH: usize = 32;
/// Maximum `href` / `xlink:href` template chain length on `<pattern>`, `<filter>`, and gradients.
pub(super) const MAX_SVG_HREF_CHAIN: usize = 64;
/// Maximum worst-case CSS selector backtracking + rule declaration work across expanded elements.
pub(super) const MAX_CSS_MATCH_BUDGET: usize = 4_000_000;
/// Maximum expanded `<tref>` element resolutions (including `<use>` expansion).
pub(super) const MAX_SVG_TREF_COUNT: usize = 256;
/// Maximum cumulative `<tref>` linear lookup work (`expanded_tref_count * doc_nodes`).
pub(super) const MAX_SVG_TREF_LOOKUP_WORK: usize = 2_000_000;
/// Maximum expanded `<tref>` text byte total (further clamped to `max_bytes` for sub-SVGs).
pub(super) const MAX_SVG_TREF_BYTES: usize = 256 << 10;

fn is_svg_ns(node: Node<'_, '_>) -> bool {
    node.is_element() && matches!(node.tag_name().namespace(), None | Some(SVG_NS))
}

fn is_def_container(tag: &str) -> bool {
    matches!(
        tag,
        "defs" | "mask" | "clipPath" | "pattern" | "filter" | "marker"
            | "symbol" | "linearGradient" | "radialGradient" | "style"
    )
}

fn is_shape_tag(tag: &str) -> bool {
    matches!(tag, "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path")
}

fn is_fe_image_target_tag(tag: &str) -> bool {
    is_shape_tag(tag) || matches!(tag, "image" | "text" | "g" | "switch" | "svg" | "use" | "a")
}

/// SVG 2 `href` lookup matching `usvg::parser::svgtree::parse::resolve_href`:
/// unprefixed `href` takes precedence over `xlink:href` regardless of attribute order.
fn svg2_href_id<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    let val = node
        .attributes()
        .find(|a| a.name() == "href" && a.namespace().is_none())
        .or_else(|| node.attributes().find(|a| a.name() == "href" && a.namespace() == Some(XLINK_NS)))?
        .value();
    val.trim().strip_prefix('#').filter(|id| !id.is_empty())
}

fn is_css_style_element(node: Node<'_, '_>) -> bool {
    node.is_element()
        && node.tag_name().name() == "style"
        && node.attribute("type").is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("text/css"))
}

/// Collects direct text children of a `<style>` element, enforcing `MAX_CSS_STYLE_BYTES` before
/// concatenating multiple text nodes (e.g. split by XML comments or CDATA).
fn collect_style_text<'a>(node: Node<'a, 'a>, so_far: usize) -> Result<Cow<'a, str>, ImageError> {
    let (mut first, mut total, mut multi) = (None, 0usize, false);
    for child in node.children().filter(|c| c.is_text()) {
        if let Some(t) = child.text() {
            total = total.saturating_add(t.len());
            if so_far.saturating_add(total) > MAX_CSS_STYLE_BYTES {
                return Err(ImageError(format!(
                    "SVG <style> exceeds maximum size of {MAX_CSS_STYLE_BYTES} bytes"
                )));
            }
            if first.is_none() { first = Some(t); } else { multi = true; }
        }
    }
    if !multi {
        return Ok(Cow::Borrowed(first.unwrap_or("")));
    }
    let mut buf = String::with_capacity(total);
    for child in node.children().filter(|c| c.is_text()) {
        if let Some(t) = child.text() { buf.push_str(t); }
    }
    Ok(Cow::Owned(buf))
}

/// Upper bound on recursive `simplecss::Selector::matches_impl` calls for a selector with `k`
/// descendant combinators at XML depth `d`: `sum_{j=0..=k} C(d, j)`.
fn descendant_match_work(d: usize, k: usize) -> usize {
    let (mut total, mut binom) = (1usize, 1u128);
    for j in 1..=k.min(d) {
        binom = binom.saturating_mul((d - j + 1) as u128) / (j as u128);
        if binom > MAX_CSS_MATCH_BUDGET as u128 {
            return usize::MAX;
        }
        total = total.saturating_add(binom as usize);
    }
    total
}

/// Advances past one SVG number token (`[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?`).
fn consume_svg_number(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    if matches!(b.get(i), Some(b'+' | b'-')) { i += 1; }
    let d0 = i;
    while i < b.len() && b[i].is_ascii_digit() { i += 1; }
    let has_int = i > d0;
    let mut has_frac = false;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let f0 = i;
        while i < b.len() && b[i].is_ascii_digit() { i += 1; }
        has_frac = i > f0;
    }
    if !has_int && !has_frac {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let save = i;
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) { i += 1; }
        let e0 = i;
        while i < b.len() && b[i].is_ascii_digit() { i += 1; }
        if i == e0 { i = save; }
    }
    Some(i)
}

/// Upper bound on SVG path segments in `d`, including implicit repeated coordinates, packed
/// numbers (`M0.1.2-3`), packed arc flags (`a1 1 0 011 1`), and up to 4 cubics per arc.
fn path_segment_upper_bound(d: &str) -> usize {
    let b = d.as_bytes();
    let (mut i, mut cmd, mut arg_idx, mut args_per_seg, mut segs) = (0usize, 0u8, 0usize, 0usize, 0usize);
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') { i += 1; }
        if i >= b.len() { break; }
        if b[i].is_ascii_alphabetic() {
            cmd = b[i];
            i += 1;
            arg_idx = 0;
            args_per_seg = match cmd {
                b'M' | b'm' | b'L' | b'l' | b'T' | b't' => 2,
                b'H' | b'h' | b'V' | b'v' => 1,
                b'S' | b's' | b'Q' | b'q' => 4,
                b'C' | b'c' => 6,
                b'A' | b'a' => 7,
                b'Z' | b'z' => { segs = segs.saturating_add(1); cmd = 0; 0 }
                _ => break,
            };
            continue;
        }
        if args_per_seg == 0 { break; }
        if matches!(cmd, b'A' | b'a') && (arg_idx == 3 || arg_idx == 4) {
            if b[i] == b'0' || b[i] == b'1' { i += 1; } else { break; }
        } else if let Some(next) = consume_svg_number(b, i) {
            i = next;
        } else {
            break;
        }
        arg_idx += 1;
        if arg_idx == args_per_seg {
            arg_idx = 0;
            segs = segs.saturating_add(if matches!(cmd, b'A' | b'a') { 4 } else { 1 });
        }
    }
    segs
}

fn shape_mid_vertices(node: Node<'_, '_>) -> usize {
    match node.tag_name().name() {
        "line" => 0,
        "circle" | "ellipse" => 4,
        "rect" => 8,
        "polyline" | "polygon" => node
            .attributes()
            .filter(|a| a.name() == "points" && matches!(a.namespace(), None | Some(SVG_NS)))
            .map(|a| {
                let b = a.value().as_bytes();
                let (mut i, mut nums) = (0usize, 0usize);
                while i < b.len() {
                    while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') { i += 1; }
                    let Some(next) = consume_svg_number(b, i) else { break };
                    i = next;
                    nums += 1;
                }
                nums / 2
            })
            .max()
            .unwrap_or(0),
        "path" => node
            .attributes()
            .filter(|a| a.name() == "d" && matches!(a.namespace(), None | Some(SVG_NS)))
            .map(|a| path_segment_upper_bound(a.value()).saturating_sub(1))
            .max()
            .unwrap_or(0),
        _ => 0,
    }
}

/// Bucketed index of CSS `<style>` rules assigning resource `url(#...)`, filter functions, or
/// `inherit`. Each rule lives in one bucket so matching produces no duplicate rule hits.
#[derive(Default)]
struct CssRuleIndex<'a> {
    by_id: HashMap<&'a str, Vec<usize>>,
    by_class: HashMap<&'a str, Vec<usize>>,
    by_tag: HashMap<&'a str, Vec<usize>>,
    wildcard: Vec<usize>,
}

impl<'a> CssRuleIndex<'a> {
    fn build(sheet: &'a StylesheetBudget) -> Self {
        let mut idx = Self::default();
        for (ri, rule) in sheet.resource_rules.iter().enumerate() {
            if let Some(ref id) = rule.hint.id {
                idx.by_id.entry(id.as_str()).or_default().push(ri);
            } else if let Some(cls) = rule.hint.classes.first() {
                idx.by_class.entry(cls.as_str()).or_default().push(ri);
            } else if let Some(ref tag) = rule.hint.tag {
                idx.by_tag.entry(tag.as_str()).or_default().push(ri);
            } else {
                idx.wildcard.push(ri);
            }
        }
        idx
    }

    fn push_matching(&self, node: Node<'_, '_>, sheet: &StylesheetBudget, out: &mut Vec<PropRef>) {
        let mut visit = |list: &[usize]| {
            for &ri in list {
                let rule = &sheet.resource_rules[ri];
                if rule.hint.matches_node(node) {
                    out.extend(rule.refs.iter().cloned());
                }
            }
        };
        if let Some(id) = node.attribute("id") && let Some(l) = self.by_id.get(id) { visit(l); }
        if !self.by_class.is_empty() && let Some(cls_attr) = node.attribute("class") {
            let mut iter = cls_attr.split_ascii_whitespace();
            if let Some(first) = iter.next() {
                if let Some(l) = self.by_class.get(first) { visit(l); }
                if let Some(second) = iter.next() {
                    let mut seen: Vec<&str> = Vec::with_capacity(4);
                    seen.push(first);
                    for tok in std::iter::once(second).chain(iter) {
                        if !seen.contains(&tok) {
                            seen.push(tok);
                            if let Some(l) = self.by_class.get(tok) { visit(l); }
                        }
                    }
                }
            }
        }
        if let Some(l) = self.by_tag.get(node.tag_name().name()) { visit(l); }
        if !self.wildcard.is_empty() { visit(&self.wildcard); }
    }
}

/// Mirrors `usvg::parser::svgtree::parse`'s last-wins `doc.links` map, skipping unknown tags so
/// a bogus element cannot shadow a real resource sharing its `id`.
fn build_links_id_map<'a>(doc: &'a Document<'a>) -> HashMap<&'a str, NodeId> {
    let mut map = HashMap::new();
    let mut stack: Vec<(NodeId, bool)> = vec![(doc.root().id(), false)];
    while let Some((id, in_text)) = stack.pop() {
        let Some(node) = doc.get_node(id) else { continue };
        if node.is_root() {
            let base = stack.len();
            stack.extend(node.children().filter(|n| n.is_element()).map(|c| (c.id(), false)));
            stack[base..].reverse();
            continue;
        }
        if !is_svg_ns(node) { continue; }
        let tag = node.tag_name().name();
        if tag == "style" || (in_text && !matches!(tag, "tspan" | "tref" | "textPath" | "a")) {
            continue;
        }
        if is_fe_image_target_tag(tag) || is_def_container(tag) {
            for a in node.attributes().filter(|a| {
                a.name() == "id" && matches!(a.namespace(), None | Some(SVG_NS) | Some(XLINK_NS))
            }) {
                map.insert(a.value(), id);
            }
        }
        if tag != "use" && tag != "tref" {
            let child_in_text = in_text || tag == "text";
            let base = stack.len();
            stack.extend(node.children().filter(|n| n.is_element()).map(|c| (c.id(), child_in_text)));
            stack[base..].reverse();
        }
    }
    map
}

/// Iterative post-order sum of descendant text node bytes (only run when `<tref>` is present).
fn compute_subtree_text_bytes(doc: &Document<'_>) -> HashMap<NodeId, usize> {
    let mut out: HashMap<NodeId, usize> = HashMap::new();
    let mut stack: Vec<(NodeId, bool)> = vec![(doc.root().id(), false)];
    while let Some((id, exited)) = stack.pop() {
        let Some(node) = doc.get_node(id) else { continue };
        if exited {
            let mut sum = if node.is_text() { node.text().map_or(0, str::len) } else { 0 };
            for child in node.children() {
                sum = sum.saturating_add(out.get(&child.id()).copied().unwrap_or(0));
            }
            out.insert(id, sum);
        } else {
            stack.push((id, true));
            stack.extend(node.children().map(|c| (c.id(), false)));
        }
    }
    out
}

/// Validates template `href` chain lengths and resolves the first ancestor with SVG element
/// children for empty `<pattern>` and `<filter>` templates.
fn resolve_template_chains(
    doc: &Document<'_>,
    links_map: &HashMap<&str, NodeId>,
) -> Result<HashMap<NodeId, NodeId>, ImageError> {
    let mut content_map = HashMap::new();
    let mut seen = HashSet::new();
    for node in doc.descendants().filter(|&n| is_svg_ns(n)) {
        let tag = node.tag_name().name();
        if !matches!(tag, "pattern" | "filter" | "linearGradient" | "radialGradient") { continue; }
        let Some(mut href_id) = svg2_href_id(node) else { continue };
        let is_grad = matches!(tag, "linearGradient" | "radialGradient");
        let (mut steps, mut resolved) = (0usize, None);
        seen.clear();
        seen.insert(node.id());
        let needs_content = !is_grad && !node.children().any(is_svg_ns);
        loop {
            steps += 1;
            if steps > MAX_SVG_HREF_CHAIN {
                return Err(ImageError(format!(
                    "SVG <{tag}> exceeds maximum href chain length of {MAX_SVG_HREF_CHAIN}"
                )));
            }
            let Some(&next_id) = links_map.get(href_id) else { break };
            if !seen.insert(next_id) { break; }
            let Some(next_node) = doc.get_node(next_id) else { break };
            let next_tag = next_node.tag_name().name();
            if is_grad && !matches!(next_tag, "linearGradient" | "radialGradient") { break; }
            if !is_grad && next_tag != tag { break; }
            if needs_content && resolved.is_none() && next_node.children().any(is_svg_ns) {
                resolved = Some(next_id);
            }
            let Some(next_href) = svg2_href_id(next_node) else { break };
            href_id = next_href;
        }
        if let Some(target) = resolved {
            content_map.insert(node.id(), target);
        }
    }
    Ok(content_map)
}

#[derive(Clone, Copy, Default)]
struct NodeCost {
    parse_nodes: usize,
    xml_depth: usize,
    tref_count: usize,
    tref_bytes: usize,
    text_bytes: usize,
    inline_decls: usize,
    inline_scan_bytes: usize,
    css_match_work: usize,
    render_nodes: usize,
    resource_refs: usize,
    resource_depth: usize,
    unfilled_shapes: usize,
    unstroked_shapes: usize,
    unmarked_start: usize,
    unmarked_end: usize,
    unmarked_mid_verts: usize,
    inherit_mask: usize,
    inherit_clip: usize,
    inherit_filter: usize,
}

impl NodeCost {
    fn add_parse(&mut self, s: &Self) {
        self.parse_nodes = self.parse_nodes.saturating_add(s.parse_nodes);
        self.xml_depth = self.xml_depth.max(s.xml_depth);
        self.tref_count = self.tref_count.saturating_add(s.tref_count);
        self.tref_bytes = self.tref_bytes.saturating_add(s.tref_bytes);
        self.text_bytes = self.text_bytes.saturating_add(s.text_bytes);
        self.inline_decls = self.inline_decls.saturating_add(s.inline_decls);
        self.inline_scan_bytes = self.inline_scan_bytes.saturating_add(s.inline_scan_bytes);
        self.css_match_work = self.css_match_work.saturating_add(s.css_match_work);
    }

    fn add_render(&mut self, s: &Self) {
        self.render_nodes = self.render_nodes.saturating_add(s.render_nodes);
        self.resource_refs = self.resource_refs.saturating_add(s.resource_refs);
        self.resource_depth = self.resource_depth.max(s.resource_depth);
        self.unfilled_shapes = self.unfilled_shapes.saturating_add(s.unfilled_shapes);
        self.unstroked_shapes = self.unstroked_shapes.saturating_add(s.unstroked_shapes);
        self.unmarked_start = self.unmarked_start.saturating_add(s.unmarked_start);
        self.unmarked_end = self.unmarked_end.saturating_add(s.unmarked_end);
        self.unmarked_mid_verts = self.unmarked_mid_verts.saturating_add(s.unmarked_mid_verts);
        self.inherit_mask = self.inherit_mask.saturating_add(s.inherit_mask);
        self.inherit_clip = self.inherit_clip.saturating_add(s.inherit_clip);
        self.inherit_filter = self.inherit_filter.saturating_add(s.inherit_filter);
    }
}

#[derive(Default)]
struct NodePlan {
    use_target: Option<NodeId>,
    template_target: Option<NodeId>,
    fe_image_target: Option<NodeId>,
    res_edges: Vec<(RefProp, NodeId)>,
    filter_funcs: usize,
    inherits: [bool; 8],
    is_shape: bool,
    mid_verts: usize,
    direct_text_bytes: usize,
    own_tref_count: usize,
    own_tref_bytes: usize,
    own_inline_decls: usize,
    own_inline_scan_bytes: usize,
    own_css_match_work: usize,
}

fn prop_idx(p: RefProp) -> usize {
    match p {
        RefProp::Mask => 0, RefProp::ClipPath => 1, RefProp::Filter => 2, RefProp::Fill => 3,
        RefProp::Stroke => 4, RefProp::MarkerStart => 5, RefProp::MarkerMid => 6, RefProp::MarkerEnd => 7,
    }
}

fn target_matches_prop(prop: RefProp, tag: &str) -> bool {
    match prop {
        RefProp::Mask => tag == "mask",
        RefProp::ClipPath => tag == "clipPath",
        RefProp::Filter => tag == "filter",
        RefProp::Fill | RefProp::Stroke => tag == "pattern",
        RefProp::MarkerStart | RefProp::MarkerMid | RefProp::MarkerEnd => tag == "marker",
    }
}

struct BudgetLimits {
    max_xml_depth: usize,
    max_bytes: usize,
    max_tref_bytes: usize,
    doc_nodes: usize,
    sheet_scan_bytes: usize,
}

impl BudgetLimits {
    fn check(&self, c: &NodeCost) -> Result<(), ImageError> {
        if c.parse_nodes > MAX_SVG_NODES || c.render_nodes > MAX_SVG_NODES {
            return Err(ImageError(format!("SVG exceeds maximum node count of {MAX_SVG_NODES}")));
        }
        if c.xml_depth > self.max_xml_depth + 1 {
            return Err(ImageError(format!("SVG exceeds maximum nesting depth of {}", self.max_xml_depth)));
        }
        if c.resource_refs > MAX_SVG_RESOURCE_REFS {
            return Err(ImageError(format!(
                "SVG exceeds maximum resource reference count of {MAX_SVG_RESOURCE_REFS}"
            )));
        }
        if c.resource_depth > MAX_SVG_RESOURCE_DEPTH {
            return Err(ImageError(format!(
                "SVG exceeds maximum resource nesting depth of {MAX_SVG_RESOURCE_DEPTH}"
            )));
        }
        if c.tref_count > MAX_SVG_TREF_COUNT {
            return Err(ImageError(format!("SVG exceeds maximum <tref> count of {MAX_SVG_TREF_COUNT}")));
        }
        if c.tref_count.saturating_mul(self.doc_nodes) > MAX_SVG_TREF_LOOKUP_WORK {
            return Err(ImageError("SVG exceeds maximum <tref> lookup budget".into()));
        }
        if c.tref_bytes > self.max_tref_bytes {
            return Err(ImageError(format!(
                "SVG <tref> expansion exceeds maximum size of {} bytes", self.max_tref_bytes
            )));
        }
        if c.text_bytes > self.max_bytes {
            return Err(ImageError("SVG text expansion exceeds maximum byte budget".into()));
        }
        if c.inline_decls > MAX_SVG_NODES {
            return Err(ImageError(format!(
                "SVG exceeds maximum expanded inline style declaration count of {MAX_SVG_NODES}"
            )));
        }
        if self.sheet_scan_bytes.saturating_add(c.inline_scan_bytes) > MAX_CSS_SCAN_BYTES {
            return Err(ImageError(format!(
                "SVG CSS exceeds maximum scan budget of {MAX_CSS_SCAN_BYTES} bytes"
            )));
        }
        if c.css_match_work > MAX_CSS_MATCH_BUDGET {
            return Err(ImageError(format!(
                "SVG CSS selector matching exceeds maximum work budget of {MAX_CSS_MATCH_BUDGET}"
            )));
        }
        Ok(())
    }
}

/// Validates CSS budgets, `<tref>` text amplification, template `href` chains, `<use>` fan-out,
/// XML nesting depth, and acyclic resource DAG expansion (`<mask>`, `<marker>`, `<clipPath>`,
/// `<pattern>`, `<filter>`, `<feImage>`) on `doc` before `usvg::Tree::from_xmltree` runs.
pub(super) fn check_xml_budget(
    doc: &Document<'_>,
    max_xml_depth: usize,
    max_bytes: usize,
) -> Result<(), ImageError> {
    let (mut doc_nodes, mut total_inline_bytes, mut total_inline_decls, mut total_inline_scan) = (0usize, 0usize, 0usize, 0usize);
    let (mut first_id_map, mut stylesheet, mut inline_styles) = (
        HashMap::<&str, NodeId>::new(),
        StylesheetBudget::default(),
        HashMap::<NodeId, css::InlineStyleInfo>::new(),
    );
    let mut has_tref = false;

    for node in doc.descendants() {
        doc_nodes += 1;
        if !node.is_element() { continue; }
        if let Some(id) = node.attribute("id") {
            first_id_map.entry(id).or_insert(node.id());
        }
        if is_css_style_element(node) {
            let text = collect_style_text(node, stylesheet.total_bytes)?;
            css::scan_stylesheet_block(&text, &mut stylesheet)?;
        }
        if is_svg_ns(node) && node.tag_name().name() == "tref" {
            has_tref = true;
        }
        for style_attr in node.attributes().filter(|a| a.name() == "style") {
            let val = style_attr.value();
            total_inline_bytes = total_inline_bytes.saturating_add(val.len());
            if total_inline_bytes > MAX_TOTAL_INLINE_STYLE_BYTES {
                return Err(ImageError(format!(
                    "SVG inline styles exceed maximum combined size of {MAX_TOTAL_INLINE_STYLE_BYTES} bytes"
                )));
            }
            let info = css::scan_inline_style(val)?;
            total_inline_decls = total_inline_decls.saturating_add(info.decls);
            if total_inline_decls > MAX_TOTAL_INLINE_STYLE_DECLARATIONS {
                return Err(ImageError(format!(
                    "SVG inline styles exceed maximum combined count of {MAX_TOTAL_INLINE_STYLE_DECLARATIONS} declarations"
                )));
            }
            total_inline_scan = total_inline_scan.saturating_add(info.scan_bytes);
            if stylesheet.scan_bytes.saturating_add(total_inline_scan) > MAX_CSS_SCAN_BYTES {
                return Err(ImageError(format!(
                    "SVG CSS exceeds maximum scan budget of {MAX_CSS_SCAN_BYTES} bytes"
                )));
            }
            let entry = inline_styles.entry(node.id()).or_default();
            entry.decls = entry.decls.saturating_add(info.decls);
            entry.scan_bytes = entry.scan_bytes.saturating_add(info.scan_bytes);
            entry.refs.extend(info.refs);
        }
    }

    let links_map = build_links_id_map(doc);
    let template_map = resolve_template_chains(doc, &links_map)?;
    let tref_text_map = has_tref.then(|| compute_subtree_text_bytes(doc));
    let rule_index = (!stylesheet.resource_rules.is_empty()).then(|| CssRuleIndex::build(&stylesheet));
    let mut depth_work_cache: Vec<Option<usize>> = Vec::new();
    let limits = BudgetLimits {
        max_xml_depth, max_bytes, max_tref_bytes: MAX_SVG_TREF_BYTES.min(max_bytes),
        doc_nodes, sheet_scan_bytes: stylesheet.scan_bytes,
    };

    enum Step { Enter(NodeId), Exit(NodeId, Box<NodePlan>) }
    let (mut memo, mut visiting) = (HashMap::<NodeId, NodeCost>::new(), HashSet::<NodeId>::new());
    let (mut stack, mut scratch_refs, mut scratch_to_visit) =
        (vec![Step::Enter(doc.root().id())], Vec::<PropRef>::new(), Vec::<NodeId>::new());

    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(id) => {
                if memo.contains_key(&id) || !visiting.insert(id) { continue; }
                let Some(node) = doc.get_node(id) else { continue };
                let mut plan = NodePlan::default();
                let svg_el = is_svg_ns(node);
                let tag = if svg_el { node.tag_name().name() } else { "" };

                if svg_el && tag != "style" {
                    if !stylesheet.rules.is_empty() {
                        let d = node.ancestors().skip(1).filter(|a| a.is_element()).count();
                        if d >= depth_work_cache.len() { depth_work_cache.resize(d + 1, None); }
                        plan.own_css_match_work = *depth_work_cache[d].get_or_insert_with(|| {
                            stylesheet.rules.iter().fold(0usize, |acc, r| {
                                let m = descendant_match_work(d, r.descendants).saturating_mul(r.components.max(1));
                                acc.saturating_add(m).saturating_add(r.decl_count).min(MAX_CSS_MATCH_BUDGET + 1)
                            })
                        });
                    }
                    if let Some(info) = inline_styles.get(&id) {
                        plan.own_inline_decls = info.decls;
                        plan.own_inline_scan_bytes = info.scan_bytes;
                    }
                    if matches!(tag, "text" | "tspan" | "a" | "textPath") {
                        plan.direct_text_bytes = node.children().filter(|c| c.is_text())
                            .filter_map(|c| c.text()).fold(0usize, |a, t| a.saturating_add(t.len()));
                    }
                    if tag == "tref" {
                        plan.own_tref_count = 1;
                        if let Some(ref tmap) = tref_text_map {
                            let bytes_for = |href: Option<&str>| {
                                let tid = href.and_then(|h| h.trim().strip_prefix('#'))
                                    .and_then(|s| first_id_map.get(s).copied())?;
                                doc.get_node(tid).filter(|&n| is_svg_ns(n)).and_then(|_| tmap.get(&tid).copied())
                            };
                            let unprefixed = node.attributes()
                                .find(|a| a.name() == "href" && a.namespace().is_none()).map(|a| a.value());
                            plan.own_tref_bytes = bytes_for(node.attribute((XLINK_NS, "href")))
                                .unwrap_or(0).max(bytes_for(unprefixed).unwrap_or(0));
                        }
                    }

                    plan.is_shape = is_shape_tag(tag);
                    if plan.is_shape { plan.mid_verts = shape_mid_vertices(node); }
                    plan.inherits = [false, false, false, true, true, true, true, true];

                    scratch_refs.clear();
                    for attr in node.attributes().filter(|a| matches!(a.namespace(), None | Some(SVG_NS))) {
                        css::extract_prop_refs(attr.name(), attr.value(), true, &mut scratch_refs);
                    }
                    for r in &scratch_refs {
                        plan.inherits[prop_idx(r.prop)] = matches!(r.target, PropTarget::Inherit);
                    }
                    if let Some(info) = inline_styles.get(&id) {
                        for r in &info.refs {
                            plan.inherits[prop_idx(r.prop)] = matches!(r.target, PropTarget::Inherit);
                            scratch_refs.push(r.clone());
                        }
                    }
                    if let Some(ref ridx) = rule_index {
                        let start = scratch_refs.len();
                        ridx.push_matching(node, &stylesheet, &mut scratch_refs);
                        for r in &scratch_refs[start..] {
                            if matches!(r.target, PropTarget::Inherit) {
                                plan.inherits[prop_idx(r.prop)] = true;
                            }
                        }
                    }

                    for r in scratch_refs.drain(..) {
                        match r.target {
                            PropTarget::Url(ref tid_str) => {
                                if let Some(&tid) = links_map.get(tid_str.as_str())
                                    && tid != id && !visiting.contains(&tid)
                                    && doc.get_node(tid).is_some_and(|n| target_matches_prop(r.prop, n.tag_name().name()))
                                {
                                    plan.res_edges.push((r.prop, tid));
                                }
                            }
                            PropTarget::FilterFunc => plan.filter_funcs = plan.filter_funcs.saturating_add(1),
                            PropTarget::Inherit | PropTarget::Concrete => {}
                        }
                    }

                    if tag == "use" {
                        plan.use_target = svg2_href_id(node).and_then(|s| first_id_map.get(s).copied())
                            .filter(|&t| t != id && !visiting.contains(&t));
                    } else if matches!(tag, "pattern" | "filter") {
                        plan.template_target = template_map.get(&id).copied()
                            .filter(|&t| t != id && !visiting.contains(&t));
                    } else if tag == "feImage" {
                        plan.fe_image_target = svg2_href_id(node).and_then(|s| links_map.get(s).copied())
                            .filter(|&t| t != id && !visiting.contains(&t)
                                && doc.get_node(t).is_some_and(|n| is_fe_image_target_tag(n.tag_name().name())));
                    }
                }

                scratch_to_visit.clear();
                let mut push_t = |t: NodeId| {
                    if !memo.contains_key(&t) && !scratch_to_visit.contains(&t) {
                        scratch_to_visit.push(t);
                    }
                };
                if let Some(t) = plan.use_target {
                    push_t(t);
                } else {
                    for child in node.children().filter(|n| n.is_element()) { push_t(child.id()); }
                }
                if let Some(t) = plan.template_target { push_t(t); }
                if let Some(t) = plan.fe_image_target { push_t(t); }
                for &(_, t) in &plan.res_edges { push_t(t); }

                stack.push(Step::Exit(id, Box::new(plan)));
                stack.extend(scratch_to_visit.drain(..).map(Step::Enter));
            }
            Step::Exit(id, plan) => {
                visiting.remove(&id);
                let Some(node) = doc.get_node(id) else { continue };
                let is_elem = usize::from(node.is_element());
                let sh = usize::from(plan.is_shape);
                let mut c = NodeCost {
                    parse_nodes: is_elem, tref_count: plan.own_tref_count, tref_bytes: plan.own_tref_bytes,
                    text_bytes: plan.direct_text_bytes, inline_decls: plan.own_inline_decls,
                    inline_scan_bytes: plan.own_inline_scan_bytes, css_match_work: plan.own_css_match_work,
                    render_nodes: is_elem, unfilled_shapes: sh, unstroked_shapes: sh,
                    unmarked_start: sh, unmarked_end: sh, unmarked_mid_verts: plan.mid_verts,
                    ..NodeCost::default()
                };

                if let Some(t) = plan.use_target {
                    if let Some(tc) = memo.get(&t) { c.add_parse(tc); c.add_render(tc); }
                } else {
                    for child in node.children().filter(|n| n.is_element()) {
                        if let Some(cc) = memo.get(&child.id()) {
                            c.add_parse(cc);
                            if !is_svg_ns(child) || !is_def_container(child.tag_name().name()) {
                                c.add_render(cc);
                            }
                        }
                    }
                }
                c.xml_depth = is_elem.saturating_add(c.xml_depth);

                if let Some(t) = plan.template_target && let Some(tc) = memo.get(&t) {
                    c.add_render(tc);
                }
                if let Some(t) = plan.fe_image_target && let Some(tc) = memo.get(&t) {
                    c.render_nodes = c.render_nodes.saturating_add(tc.render_nodes);
                    c.resource_refs = c.resource_refs.saturating_add(tc.resource_refs.saturating_add(1));
                    c.resource_depth = c.resource_depth.max(tc.resource_depth.saturating_add(1));
                }

                let (cm, cc_inh, cf) = (c.inherit_mask, c.inherit_clip, c.inherit_filter);
                if plan.filter_funcs > 0 {
                    c.resource_refs = c.resource_refs.saturating_add(plan.filter_funcs.saturating_mul(1usize.saturating_add(cf)));
                }
                for &(prop, tid) in &plan.res_edges {
                    let Some(tc) = memo.get(&tid) else { continue };
                    let mult = match prop {
                        RefProp::Mask => 1usize.saturating_add(cm),
                        RefProp::ClipPath => 1usize.saturating_add(cc_inh),
                        RefProp::Filter => 1usize.saturating_add(cf),
                        RefProp::Fill => c.unfilled_shapes,
                        RefProp::Stroke => c.unstroked_shapes,
                        RefProp::MarkerStart => c.unmarked_start,
                        RefProp::MarkerEnd => c.unmarked_end,
                        RefProp::MarkerMid => c.unmarked_mid_verts,
                    };
                    if mult == 0 { continue; }
                    c.render_nodes = c.render_nodes.saturating_add(mult.saturating_mul(tc.render_nodes));
                    c.resource_refs = c.resource_refs.saturating_add(mult.saturating_mul(tc.resource_refs.saturating_add(1)));
                    c.resource_depth = c.resource_depth.max(tc.resource_depth.saturating_add(1));
                }

                c.inherit_mask = if plan.inherits[prop_idx(RefProp::Mask)] { 1usize.saturating_add(cm) } else { 0 };
                c.inherit_clip = if plan.inherits[prop_idx(RefProp::ClipPath)] { 1usize.saturating_add(cc_inh) } else { 0 };
                c.inherit_filter = if plan.inherits[prop_idx(RefProp::Filter)] { 1usize.saturating_add(cf) } else { 0 };
                if !plan.inherits[prop_idx(RefProp::Fill)] { c.unfilled_shapes = 0; }
                if !plan.inherits[prop_idx(RefProp::Stroke)] { c.unstroked_shapes = 0; }
                if !plan.inherits[prop_idx(RefProp::MarkerStart)] { c.unmarked_start = 0; }
                if !plan.inherits[prop_idx(RefProp::MarkerEnd)] { c.unmarked_end = 0; }
                if !plan.inherits[prop_idx(RefProp::MarkerMid)] { c.unmarked_mid_verts = 0; }

                limits.check(&c)?;
                memo.insert(id, c);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "budget_tests.rs"]
mod tests;
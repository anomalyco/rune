//! Document scanning helpers for `check_xml_budget`: SVG node predicates, SVG 2 `href`
//! lookup, `<style>` text collection, CSS selector work bounds, path and `points` vertex counts,
//! the bucketed CSS resource-rule index, and the `id` / template-chain maps built before the walk.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use resvg::usvg::roxmltree::{Document, Node, NodeId};

use super::{MAX_CSS_MATCH_BUDGET, MAX_SVG_HREF_CHAIN, SVG_NS, XLINK_NS};
use crate::ImageError;
use crate::svg::css::{MAX_CSS_STYLE_BYTES, PropRef, StylesheetBudget};

pub(super) fn is_svg_ns(node: Node<'_, '_>) -> bool {
    node.is_element() && matches!(node.tag_name().namespace(), None | Some(SVG_NS))
}

pub(super) fn is_def_container(tag: &str) -> bool {
    matches!(
        tag,
        "defs" | "mask" | "clipPath" | "pattern" | "filter" | "marker"
            | "symbol" | "linearGradient" | "radialGradient" | "style"
    )
}

pub(super) fn is_shape_tag(tag: &str) -> bool {
    matches!(tag, "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path")
}

pub(super) fn is_fe_image_target_tag(tag: &str) -> bool {
    is_shape_tag(tag) || matches!(tag, "image" | "text" | "g" | "switch" | "svg" | "use" | "a")
}

/// SVG 2 `href` lookup matching `usvg::parser::svgtree::parse::resolve_href`:
/// unprefixed `href` takes precedence over `xlink:href` regardless of attribute order.
pub(super) fn svg2_href_id<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    let val = node
        .attributes()
        .find(|a| a.name() == "href" && a.namespace().is_none())
        .or_else(|| node.attributes().find(|a| a.name() == "href" && a.namespace() == Some(XLINK_NS)))?
        .value();
    val.trim().strip_prefix('#').filter(|id| !id.is_empty())
}

pub(super) fn is_css_style_element(node: Node<'_, '_>) -> bool {
    node.is_element()
        && node.tag_name().name() == "style"
        && node.attribute("type").is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("text/css"))
}

/// Collects direct text children of a `<style>` element, enforcing `MAX_CSS_STYLE_BYTES` before
/// concatenating multiple text nodes (e.g. split by XML comments or CDATA).
pub(super) fn collect_style_text<'a>(node: Node<'a, 'a>, so_far: usize) -> Result<Cow<'a, str>, ImageError> {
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
pub(super) fn descendant_match_work(d: usize, k: usize) -> usize {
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

pub(super) fn shape_mid_vertices(node: Node<'_, '_>) -> usize {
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
pub(super) struct CssRuleIndex<'a> {
    by_id: HashMap<&'a str, Vec<usize>>,
    by_class: HashMap<&'a str, Vec<usize>>,
    by_tag: HashMap<&'a str, Vec<usize>>,
    wildcard: Vec<usize>,
}

impl<'a> CssRuleIndex<'a> {
    pub(super) fn build(sheet: &'a StylesheetBudget) -> Self {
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

    pub(super) fn push_matching(&self, node: Node<'_, '_>, sheet: &StylesheetBudget, out: &mut Vec<PropRef>) {
        let mut visit = |list: &[usize]| {
            for &ri in list {
                let rule = &sheet.resource_rules[ri];
                if rule.hint.matches_node(node) {
                    out.extend_from_slice(&rule.refs);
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
pub(super) fn build_links_id_map<'a>(doc: &'a Document<'a>) -> HashMap<&'a str, NodeId> {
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
pub(super) fn compute_subtree_text_bytes(doc: &Document<'_>) -> HashMap<NodeId, usize> {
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
pub(super) fn resolve_template_chains(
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

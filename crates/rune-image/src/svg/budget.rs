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

use std::collections::{HashMap, HashSet};

use resvg::usvg::roxmltree::{Document, NodeId};

use super::css::{
    self, MAX_CSS_SCAN_BYTES, MAX_TOTAL_INLINE_STYLE_BYTES, MAX_TOTAL_INLINE_STYLE_DECLARATIONS, PropRef,
    PropTarget, RefProp, StylesheetBudget,
};
use super::imp::MAX_SVG_NODES;
use crate::ImageError;

mod scan;

use scan::{
    CssRuleIndex, build_links_id_map, collect_style_text, compute_subtree_text_bytes, descendant_match_work,
    is_css_style_element, is_def_container, is_fe_image_target_tag, is_shape_tag, is_svg_ns,
    resolve_template_chains, shape_mid_vertices, svg2_href_id,
};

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
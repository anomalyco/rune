//! Single-cell (`U+FFFC`) embedded-object `ITextRangeProvider` model and read/ordering helpers
//! for textless UIA controls inside `Role::Document` / `Role::RootWebArea`.
//!
//! Endpoints form a strict total order on `(tier, path, char_idx, offset)`:
//! - `DocStart`: `(-1, [], 0, 0)`
//! - `Embedded { child, offset }`: `(0, child_path, 0, offset)` (`offset` in `0..=1`)
//! - `Text(pos)`: `(0, norm_path, norm_char_idx, 0)` (biased forward across empty runs, never past an embedded object)
//! - `DocEnd`: `(+1, [], 0, 0)`

#![allow(non_upper_case_globals)]
#![forbid(unsafe_code)]

use core::cmp::Ordering;
use core::ptr;
use std::sync::{Arc, RwLock, Weak};

use rune_core::com::{BStr, ComPtr, ComResult};
use rune_win32::Win32::{
    System::{Com::SAFEARRAY, Variant::VARIANT},
    UI::Accessibility::*,
};

use crate::long_text::long_text;
use crate::text::{TextPosition, TextRange, TextRangePropertyValue, WeakRange};
use crate::{A11yTree, FilterResult, NodeId, NodeRef, Rect, Role, common_filter as filter};

use super::com::IRawElementProviderSimple;
use super::context::Context;
use super::document::{
    child_text_run_span, get_children_for_keys, included_ancestors_to_root, insertion_range,
    is_strict_descendant_in_text_scope, is_text_boundary, mixed_enclosing_id,
};
use super::document_search::style_id_for_node;
use super::text::{PlatformRange, attribute_value_for_range, write_range_text};
use super::text_move::{
    State, position_from_endpoint, uia_catch, upgrade_range, validate_live_range,
};
use super::table_scroll::providers_safe_array;
use super::util::{
    AnnotationTypes, StringBuffer, Variant, WideString, element_not_available, invalid_arg,
    locale_lcid_variant, reserved_not_supported_value, safe_array_from_com_slice,
    safe_array_from_f64_slice,
};

/// Range endpoint inside a document preserving embedded-control identity and strict bounds.
#[derive(Clone, PartialEq)]
pub(crate) enum DocEndpoint {
    /// Strict document start (slot `-2`): before every leading embedded control and text run.
    DocStart,
    /// Start (`0`) or end (`1`) of a textless embedded control `child` (slot `-1` at its anchor).
    Embedded { child: NodeId, offset: u8 },
    /// A `Role::TextRun` position stored as a degenerate [`WeakRange`] (slot `0`).
    Text(WeakRange),
    /// Strict document end (slot `+2`): after every text run and embedded control.
    DocEnd,
}

/// Zero-allocation document-order key for a node relative to `root_id` (`None` = empty path).
#[derive(Clone, Copy, Debug)]
pub(super) struct RelNode<'a>(pub(super) NodeId, pub(super) Option<NodeRef<'a>>);
impl PartialEq for RelNode<'_> { fn eq(&self, o: &Self) -> bool { self.cmp(o) == Ordering::Equal } }
impl Eq for RelNode<'_> {}
impl PartialOrd for RelNode<'_> { fn partial_cmp(&self, o: &Self) -> Option<Ordering> { Some(self.cmp(o)) } }
impl Ord for RelNode<'_> {
    fn cmp(&self, o: &Self) -> Ordering {
        match (self.1, o.1) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(a), Some(b)) => a.cmp_relative_order(&b, self.0),
        }
    }
}
pub(super) type EpKey<'a> = (i8, RelNode<'a>, usize, u8);

pub(super) enum ResolvedEp<'a> {
    DocStart(TextPosition<'a>),
    Embedded {
        child: NodeRef<'a>,
        anchor: TextPosition<'a>,
        offset: u8,
    },
    Text(TextPosition<'a>),
    DocEnd(TextPosition<'a>),
}

/// Whether a textless `child` inside `root` receives a non-collapsed 1-cell `U+FFFC` range.
pub(super) fn is_embedded_object(root: &NodeRef<'_>, child: &NodeRef<'_>) -> bool {
    matches!(root.role(), Role::Document | Role::RootWebArea)
        && !matches!(child.role(), Role::Document | Role::RootWebArea | Role::Terminal)
        && filter(child) == FilterResult::Include
        && (child.is_text_input()
            || matches!(
                child.role(),
                Role::Button
                    | Role::DefaultButton
                    | Role::Link
                    | Role::CheckBox
                    | Role::Switch
                    | Role::RadioButton
                    | Role::Tab
                    | Role::MenuItem
                    | Role::MenuItemCheckBox
                    | Role::MenuItemRadio
                    | Role::MenuListOption
                    | Role::ListBoxOption
                    | Role::ComboBox
                    | Role::Slider
                    | Role::SpinButton
                    | Role::Image
            ))
}

pub(super) fn is_textless_embedded(root: &NodeRef<'_>, node: &NodeRef<'_>) -> bool {
    is_embedded_object(root, node) && child_text_run_span(root.id(), node).is_none()
}

fn is_opaque_leaf(root: &NodeRef<'_>, node: &NodeRef<'_>) -> bool {
    is_text_boundary(node) || is_textless_embedded(root, node)
}

pub(super) fn resolve_root<'a>(
    tree: &'a A11yTree,
    root: NodeId,
    empty_runs: bool,
) -> ComResult<NodeRef<'a>> {
    let root_node = tree.node_by_id(root).ok_or_else(element_not_available)?;
    if !root_node.supports_text_ranges() || long_text(&root_node).is_some() {
        return Err(element_not_available());
    }
    if empty_runs
        && !matches!(root_node.role(), Role::Document | Role::RootWebArea)
        && root_node.text_runs().next().is_some()
    {
        return Err(element_not_available());
    }
    Ok(root_node)
}

pub(super) fn resolve_child<'a>(
    tree: &'a A11yTree,
    root: NodeId,
    child: NodeId,
) -> ComResult<NodeRef<'a>> {
    let child_node = tree.node_by_id(child).ok_or_else(element_not_available)?;
    if !is_strict_descendant_in_text_scope(&child_node, root) {
        return Err(element_not_available());
    }
    Ok(child_node)
}

pub(super) fn anchor_range<'a>(root: NodeRef<'a>, child: &NodeRef<'a>) -> ComResult<TextRange<'a>> {
    insertion_range(root, child).ok_or_else(element_not_available)
}

pub(super) fn resolve_ep<'a>(
    tree: &'a A11yTree,
    root: NodeRef<'a>,
    ep: &DocEndpoint,
) -> ComResult<ResolvedEp<'a>> {
    match ep {
        DocEndpoint::DocStart => Ok(ResolvedEp::DocStart(root.document_range().start())),
        DocEndpoint::DocEnd => Ok(ResolvedEp::DocEnd(root.document_range().end())),
        DocEndpoint::Embedded { child, offset } => {
            let Ok(child_node) = resolve_child(tree, root.id(), *child) else {
                return if matches!(root.role(), Role::Document | Role::RootWebArea) {
                    Ok(ResolvedEp::DocStart(root.document_range().start()))
                } else {
                    Err(element_not_available())
                };
            };
            let anchor = anchor_range(root, &child_node)?.start();
            Ok(ResolvedEp::Embedded {
                child: child_node,
                anchor,
                offset: (*offset).min(1),
            })
        }
        DocEndpoint::Text(weak) => {
            let r = upgrade_range(weak, tree)?;
            if r.node().id() != root.id() {
                return Err(element_not_available());
            }
            Ok(ResolvedEp::Text(r.start()))
        }
    }
}

pub(super) fn validate_mixed(
    tree: &A11yTree,
    root: NodeId,
    start: &DocEndpoint,
    end: &DocEndpoint,
    empty_runs: bool,
) -> ComResult<()> {
    let root_node = resolve_root(tree, root, empty_runs)?;
    resolve_ep(tree, root_node, start)?;
    resolve_ep(tree, root_node, end)?;
    Ok(())
}

fn normalize_text_before_embedded<'a>(
    tree: &'a A11yTree,
    root: &NodeRef<'a>,
    pos: TextPosition<'a>,
) -> (NodeRef<'a>, usize) {
    let root_id = root.id();
    let mut node = pos.inner.node;
    let mut idx = pos.inner.character_index;
    if node.id() == root_id
        || node.role() != Role::TextRun
        || idx < node.data().character_lengths().len()
    {
        return (node, idx);
    }
    let mut cur = next_preorder(tree, root_id, node, false);
    while let Some(next) = cur {
        if next.role() == Role::TextRun {
            node = next;
            idx = 0;
            if !next.data().character_lengths().is_empty() {
                break;
            }
        } else if is_textless_embedded(root, &next) {
            break;
        }
        cur = next_preorder(tree, root_id, next, true);
    }
    (node, idx)
}

/// Compares two text positions under `root`, preserving run-boundary equality except across an
/// intervening textless embedded object so endpoint ordering stays transitive with `Embedded`.
pub(super) fn cmp_run_positions<'a>(
    tree: &'a A11yTree,
    root: NodeRef<'a>,
    a: TextPosition<'a>,
    b: TextPosition<'a>,
) -> Option<Ordering> {
    let ord = a.partial_cmp(&b)?;
    if ord != Ordering::Equal
        || a.inner.node.id() == b.inner.node.id()
        || !matches!(root.role(), Role::Document | Role::RootWebArea)
    {
        return Some(ord);
    }
    let (na, ia) = normalize_text_before_embedded(tree, &root, a);
    let (nb, ib) = normalize_text_before_embedded(tree, &root, b);
    let root_id = root.id();
    Some(na.cmp_relative_order(&nb, root_id).then_with(|| ia.cmp(&ib)))
}

pub(super) fn ep_key<'a>(tree: &'a A11yTree, root: &NodeRef<'a>, ep: &ResolvedEp<'a>) -> EpKey<'a> {
    let root_id = root.id();
    match ep {
        ResolvedEp::DocStart(_) => (-1, RelNode(root_id, None), 0, 0),
        ResolvedEp::DocEnd(_) => (1, RelNode(root_id, None), 0, 0),
        ResolvedEp::Embedded { child, offset, .. } => (0, RelNode(root_id, Some(*child)), 0, *offset),
        ResolvedEp::Text(p) => {
            let (node, idx) = normalize_text_before_embedded(tree, root, *p);
            (0, RelNode(root_id, Some(node)), idx, 0)
        }
    }
}

pub(super) fn cmp_resolved<'a>(
    tree: &'a A11yTree,
    root: &NodeRef<'a>,
    a: &ResolvedEp<'a>,
    b: &ResolvedEp<'a>,
) -> ComResult<Ordering> {
    if let (ResolvedEp::Text(pa), ResolvedEp::Text(pb)) = (a, b) {
        return cmp_run_positions(tree, *root, *pa, *pb).ok_or_else(invalid_arg);
    }
    Ok(ep_key(tree, root, a).cmp(&ep_key(tree, root, b)))
}

pub(super) fn cmp_endpoints(
    tree: &A11yTree,
    root: NodeRef<'_>,
    a: &DocEndpoint,
    b: &DocEndpoint,
) -> ComResult<Ordering> {
    let ra = resolve_ep(tree, root, a)?;
    let rb = resolve_ep(tree, root, b)?;
    cmp_resolved(tree, &root, &ra, &rb)
}

pub(super) fn next_preorder<'a>(
    tree: &'a A11yTree,
    root_id: NodeId,
    mut cur: NodeRef<'a>,
    descend: bool,
) -> Option<NodeRef<'a>> {
    if descend && (cur.id() == root_id || !is_text_boundary(&cur)) {
        if let Some(first) = cur.children().next() {
            return Some(first);
        }
    }
    while cur.id() != root_id {
        let (parent, idx) = cur.parent_and_index()?;
        for (i, &sid) in parent.data().children().iter().enumerate().skip(idx + 1) {
            let ok = |c: &NodeRef<'_>| {
                c.parent_and_index()
                    .is_some_and(|(p, ci)| p.id() == parent.id() && ci == i)
            };
            if let Some(sib) = tree.node_by_id(sid).filter(ok) {
                return Some(sib);
            }
        }
        cur = parent;
    }
    None
}

pub(super) fn prev_preorder<'a>(
    tree: &'a A11yTree,
    root: &NodeRef<'_>,
    stop_id: NodeId,
    cur: NodeRef<'a>,
) -> Option<NodeRef<'a>> {
    if cur.id() == stop_id { return None; }
    let (parent, idx) = cur.parent_and_index()?;
    for (i, &sid) in parent.data().children()[..idx].iter().enumerate().rev() {
        let ok = |c: &NodeRef<'_>| c.parent_and_index().is_some_and(|(p, ci)| p.id() == parent.id() && ci == i);
        if let Some(mut sib) = tree.node_by_id(sid).filter(ok) {
            while !is_opaque_leaf(root, &sib) {
                let Some(last) = sib.children().next_back() else { break; };
                sib = last;
            }
            return Some(sib);
        }
    }
    (parent.id() != stop_id).then_some(parent)
}

/// Returns the first textless embedded control encountered before any non-empty `TextRun`.
pub(super) fn first_leading_embedded(tree: &A11yTree, root: &NodeRef<'_>) -> Option<NodeId> {
    let root_id = root.id();
    let mut cur = next_preorder(tree, root_id, *root, true);
    while let Some(node) = cur {
        if node.role() == Role::TextRun && !node.data().character_lengths().is_empty() {
            return None;
        }
        if is_textless_embedded(root, &node) {
            return Some(node.id());
        }
        cur = next_preorder(tree, root_id, node, true);
    }
    None
}

/// Returns the immediately adjacent textless embedded control sharing the same text-run anchor.
pub(super) fn adjacent_same_anchor_embedded(
    tree: &A11yTree,
    root: &NodeRef<'_>,
    start_child: NodeRef<'_>,
    forward: bool,
) -> Option<NodeId> {
    let root_id = root.id();
    let mut cur = if forward {
        next_preorder(tree, root_id, start_child, false)
    } else {
        prev_preorder(tree, root, root_id, start_child)
    };
    while let Some(node) = cur {
        if node.role() == Role::TextRun && !node.data().character_lengths().is_empty() { return None; }
        if is_textless_embedded(root, &node) { return Some(node.id()); }
        cur = if forward {
            next_preorder(tree, root_id, node, true)
        } else {
            prev_preorder(tree, root, root_id, node)
        };
    }
    None
}

pub(super) fn last_preorder<'a>(root: &NodeRef<'_>, container: NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut cur = container.children().next_back()?;
    while !is_opaque_leaf(root, &cur) {
        let Some(last) = cur.children().next_back() else { break; };
        cur = last;
    }
    Some(cur)
}

pub(super) fn has_trailing_embedded(tree: &A11yTree, root: &NodeRef<'_>) -> bool {
    let (root_id, mut cur) = (root.id(), last_preorder(root, *root));
    while let Some(node) = cur {
        if node.role() == Role::TextRun && !node.data().character_lengths().is_empty() { return false; }
        if is_textless_embedded(root, &node) { return true; }
        cur = prev_preorder(tree, root, root_id, node);
    }
    false
}

pub(super) fn child_embedded_span<'a>(
    tree: &'a A11yTree,
    root: &NodeRef<'a>,
    child: &NodeRef<'a>,
) -> Option<(NodeRef<'a>, NodeRef<'a>)> {
    if is_text_boundary(child) { return None; }
    let cid = child.id();
    let mut cur = next_preorder(tree, cid, *child, true);
    let mut first = None;
    while let Some(node) = cur {
        if is_textless_embedded(root, &node) { first = Some(node); break; }
        cur = next_preorder(tree, cid, node, true);
    }
    let first = first?;
    let mut cur = last_preorder(root, *child);
    while let Some(node) = cur {
        if is_textless_embedded(root, &node) { return Some((first, node)); }
        cur = prev_preorder(tree, root, cid, node);
    }
    Some((first, first))
}

/// Builds the full-document range state: uses `DocStart..DocEnd` when `root` has a leading or
/// trailing textless embedded control (including control-only documents) so all stay contained.
pub(super) fn document_range_state(tree: &A11yTree, root: NodeRef<'_>) -> State {
    let doc_range = root.document_range();
    if matches!(root.role(), Role::Document | Role::RootWebArea) {
        let empty_runs = root.text_runs().next().is_none();
        if first_leading_embedded(tree, &root).is_some() || has_trailing_embedded(tree, &root) {
            return State::Mixed {
                root: root.id(),
                start: DocEndpoint::DocStart,
                end: DocEndpoint::DocEnd,
                empty_runs,
            };
        }
    }
    State::Runs(doc_range.downgrade())
}

fn crosses_embedded_seam<'a>(tree: &'a A11yTree, root: &NodeRef<'a>, s: TextPosition<'a>) -> bool {
    matches!(root.role(), Role::Document | Role::RootWebArea)
        && normalize_text_before_embedded(tree, root, s).0.id() != s.biased_to_start().inner_node().id()
}

fn crosses_embedded_seam_back<'a>(tree: &'a A11yTree, root: &NodeRef<'a>, e: TextPosition<'a>) -> bool {
    if !matches!(root.role(), Role::Document | Role::RootWebArea) { return false; }
    let node = e.inner.node;
    if node.id() == root.id() || node.role() != Role::TextRun || e.inner.character_index != 0 {
        return false;
    }
    let mut cur = prev_preorder(tree, root, root.id(), node);
    while let Some(prev) = cur {
        if prev.role() == Role::TextRun && !prev.data().character_lengths().is_empty() { return false; }
        if is_textless_embedded(root, &prev) { return true; }
        cur = prev_preorder(tree, root, root.id(), prev);
    }
    false
}

/// Preserves exact `Text` endpoints in `State::Mixed` when `TextRange::set_end`'s start-biasing,
/// `WeakRange::upgrade`'s seam collapse, or backward end-biasing would cross an embedded control.
fn normalize_run_pair<'a>(tree: &'a A11yTree, root: NodeRef<'a>, s: TextPosition<'a>, e: TextPosition<'a>) -> State {
    let keep_mixed = cmp_run_positions(tree, root, s, e) != Some(Ordering::Equal)
        && (crosses_embedded_seam(tree, &root, s) || crosses_embedded_seam_back(tree, &root, e));
    if keep_mixed {
        return State::Mixed {
            root: root.id(),
            start: DocEndpoint::Text(s.to_degenerate_range().downgrade()),
            end: DocEndpoint::Text(e.to_degenerate_range().downgrade()),
            empty_runs: false,
        };
    }
    let mut r = s.to_degenerate_range();
    r.set_end(e);
    State::Runs(r.downgrade())
}

pub(super) fn set_run_endpoint_state<'a>(
    tree: &'a A11yTree,
    range: TextRange<'a>,
    endpoint: TextPatternRangeEndpoint,
    pos: TextPosition<'a>,
) -> ComResult<State> {
    let root = *range.node();
    let (mut s, mut e) = (range.start(), range.end());
    match endpoint {
        TextPatternRangeEndpoint_Start => {
            s = pos;
            if cmp_run_positions(tree, root, s, e).ok_or_else(invalid_arg)? == Ordering::Greater { e = pos; }
        }
        TextPatternRangeEndpoint_End => {
            e = pos;
            if cmp_run_positions(tree, root, s, e).ok_or_else(invalid_arg)? == Ordering::Greater { s = pos; }
        }
        _ => return Err(invalid_arg()),
    }
    Ok(normalize_run_pair(tree, root, s, e))
}

pub(super) fn normalize_state(
    tree: &A11yTree,
    root: NodeId,
    start: DocEndpoint,
    end: DocEndpoint,
    empty_runs: bool,
) -> ComResult<State> {
    if let (DocEndpoint::Text(sw), DocEndpoint::Text(ew)) = (&start, &end) && !empty_runs {
        let s = upgrade_range(sw, tree)?;
        return Ok(normalize_run_pair(tree, *s.node(), s.start(), upgrade_range(ew, tree)?.start()));
    }
    let keep_empty = empty_runs
        && (matches!(start, DocEndpoint::DocStart | DocEndpoint::DocEnd)
            || matches!(end, DocEndpoint::DocStart | DocEndpoint::DocEnd));
    Ok(State::Mixed { root, start, end, empty_runs: keep_empty })
}

pub(super) fn single_embedded(start: &DocEndpoint, end: &DocEndpoint) -> Option<(NodeId, u8, u8)> {
    match (start, end) {
        (
            DocEndpoint::Embedded {
                child: c1,
                offset: s,
            },
            DocEndpoint::Embedded {
                child: c2,
                offset: e,
            },
        ) if c1 == c2 => Some((*c1, *s, *e)),
        _ => None,
    }
}

pub(super) fn inner_run_range<'a>(
    tree: &'a A11yTree,
    root: NodeRef<'a>,
    start: &DocEndpoint,
    end: &DocEndpoint,
) -> ComResult<TextRange<'a>> {
    let to_pos = |ep: &DocEndpoint| -> ComResult<TextPosition<'a>> {
        Ok(match resolve_ep(tree, root, ep)? {
            ResolvedEp::DocStart(p)
            | ResolvedEp::DocEnd(p)
            | ResolvedEp::Text(p)
            | ResolvedEp::Embedded { anchor: p, .. } => p,
        })
    };
    let s = to_pos(start)?;
    let e = to_pos(end)?;
    let mut r = s.to_degenerate_range();
    r.set_end(e);
    Ok(r)
}

fn state_to_ep<'a>(
    tree: &'a A11yTree,
    state: &State,
    ep: TextPatternRangeEndpoint,
) -> ComResult<(NodeRef<'a>, ResolvedEp<'a>)> {
    match state {
        State::Runs(weak) => {
            let range = upgrade_range(weak, tree)?;
            Ok((
                *range.node(),
                ResolvedEp::Text(position_from_endpoint(&range, ep)?),
            ))
        }
        State::Mixed {
            root,
            start,
            end,
            empty_runs,
        } => {
            let (root_node, ns, ne, _, _) =
                super::range_recovery::resolve_mixed(tree, *root, start, end, *empty_runs)?;
            let chosen = match ep {
                TextPatternRangeEndpoint_Start => &ns,
                TextPatternRangeEndpoint_End => &ne,
                _ => return Err(invalid_arg()),
            };
            Ok((root_node, resolve_ep(tree, root_node, chosen)?))
        }
        State::Long { .. } => Err(invalid_arg()),
    }
}

pub(super) fn compare_states(tree: &A11yTree, mine: &State, theirs: &State) -> ComResult<bool> {
    validate_live_range(tree, mine)?;
    validate_live_range(tree, theirs)?;
    match (mine, theirs) {
        (State::Long { .. }, _) | (_, State::Long { .. }) => Ok(false),
        _ => {
            let (rs1, s1) = state_to_ep(tree, mine, TextPatternRangeEndpoint_Start)?;
            let (rs2, s2) = state_to_ep(tree, theirs, TextPatternRangeEndpoint_Start)?;
            if rs1.id() != rs2.id() {
                return Ok(false);
            }
            let (_, e1) = state_to_ep(tree, mine, TextPatternRangeEndpoint_End)?;
            let (_, e2) = state_to_ep(tree, theirs, TextPatternRangeEndpoint_End)?;
            Ok(cmp_resolved(tree, &rs1, &s1, &s2)? == Ordering::Equal
                && cmp_resolved(tree, &rs1, &e1, &e2)? == Ordering::Equal)
        }
    }
}

pub(super) fn compare_endpoints(
    tree: &A11yTree,
    mine: &State,
    ep1: TextPatternRangeEndpoint,
    theirs: &State,
    ep2: TextPatternRangeEndpoint,
) -> ComResult<i32> {
    if matches!(mine, State::Long { .. }) || matches!(theirs, State::Long { .. }) {
        validate_live_range(tree, mine)?;
        validate_live_range(tree, theirs)?;
        return Err(invalid_arg());
    }
    let (ra, a) = state_to_ep(tree, mine, ep1)?;
    let (rb, b) = state_to_ep(tree, theirs, ep2)?;
    if ra.id() != rb.id() {
        return Err(invalid_arg());
    }
    Ok(cmp_resolved(tree, &ra, &a, &b)? as i32)
}

pub(super) fn pack_bounding_rects(
    rects: Vec<Rect>,
    context: &Context,
) -> ComResult<*mut SAFEARRAY> {
    if rects.is_empty() {
        return Ok(ptr::null_mut());
    }
    let origin = context.client_top_left()?;
    let mut out = Vec::<f64>::with_capacity(rects.len() * 4);
    for rect in rects {
        let (left, top) = (rect.x0 + origin.x, rect.y0 + origin.y);
        let (width, height) = (rect.width(), rect.height());
        if left.is_finite()
            && top.is_finite()
            && width.is_finite()
            && height.is_finite()
            && width >= 0.0
            && height >= 0.0
        {
            out.extend_from_slice(&[left, top, width, height]);
        }
    }
    if out.is_empty() {
        Ok(ptr::null_mut())
    } else {
        safe_array_from_f64_slice(&out)
    }
}

impl PlatformRange {
    pub(crate) fn new_state(context: &Weak<Context>, state: State) -> Self {
        Self {
            context: context.clone(),
            state: RwLock::new(state),
        }
    }

    pub(super) fn read_mixed<F, T>(&self, f: F) -> Option<ComResult<T>>
    where
        F: FnOnce(
            &A11yTree,
            NodeRef<'_>,
            &DocEndpoint,
            &DocEndpoint,
            bool,
            &Arc<Context>,
        ) -> ComResult<T>,
    {
        let (root, start, end, empty_runs) = match self.read_state().clone() {
            State::Mixed {
                root,
                start,
                end,
                empty_runs,
            } => (root, start, end, empty_runs),
            State::Runs(_) | State::Long { .. } => return None,
        };
        Some(uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let (root_node, start, end, empty_runs, _) =
                super::range_recovery::resolve_mixed(&tree, root, &start, &end, empty_runs)?;
            f(&tree, root_node, &start, &end, empty_runs, &context)
        }))
    }

    pub(super) fn mixed_enclosing(&self) -> Option<ComResult<ComPtr<IRawElementProviderSimple>>> {
        self.read_mixed(|tree, root, start, end, _, context| {
            let id = if let Some((child, s, e)) = single_embedded(start, end) {
                let node = resolve_child(tree, root.id(), child)?;
                if s < e && super::doc_unit::is_value_embedded(&node) {
                    included_ancestors_to_root(&node, root.id()).first().copied().unwrap_or(root.id())
                } else { child }
            } else {
                let (rs, re) = (resolve_ep(tree, root, start)?, resolve_ep(tree, root, end)?);
                let (sk, ek) = (ep_key(tree, &root, &rs), ep_key(tree, &root, &re));
                mixed_enclosing_id(tree, root, &rs, &re, &sk, &ek)
            };
            Ok(context.get_or_create_platform_node(id)?.into_simple())
        })
    }

    pub(super) fn mixed_children(&self) -> Option<ComResult<*mut SAFEARRAY>> {
        self.read_mixed(|tree, root, start, end, _, context| {
            if let Some((child, s, e)) = single_embedded(start, end) {
                let node = resolve_child(tree, root.id(), child)?;
                return if s < e && super::doc_unit::is_value_embedded(&node) {
                    providers_safe_array(context, vec![child])
                } else { safe_array_from_com_slice(&[]) };
            }
            let (rs, re) = (resolve_ep(tree, root, start)?, resolve_ep(tree, root, end)?);
            let (sk, ek) = (ep_key(tree, &root, &rs), ep_key(tree, &root, &re));
            if sk >= ek { return safe_array_from_com_slice(&[]); }
            let enclosing_id = mixed_enclosing_id(tree, root, &rs, &re, &sk, &ek);
            get_children_for_keys(tree, root, enclosing_id, &sk, &ek, context)
        })
    }

    pub(super) fn mixed_get_text(&self, max_length: i32) -> Option<ComResult<BStr>> {
        self.read_mixed(|tree, root, start, end, empty_runs, _| {
            if let Some((child, s, e)) = single_embedded(start, end) {
                let node = resolve_child(tree, root.id(), child)?;
                return super::doc_unit::single_embedded_text(&node, root.id(), s < e, max_length);
            }
            if empty_runs {
                return BStr::from_wide(&[]);
            }
            let r = inner_run_range(tree, root, start, end)?;
            let mut buffer = StringBuffer::acquire();
            let mut result = WideString::new(&mut buffer);
            write_range_text(&r, &mut result);
            result.to_bstr_max(max_length)
        })
    }

    pub(super) fn mixed_bounding_rects(&self) -> Option<ComResult<*mut SAFEARRAY>> {
        self.read_mixed(|tree, root, start, end, empty_runs, context| {
            if let Some((child, _, _)) = single_embedded(start, end) {
                let c = resolve_child(tree, root.id(), child)?;
                return pack_bounding_rects(c.bounding_box().into_iter().collect(), context);
            }
            if empty_runs {
                return Ok(ptr::null_mut());
            }
            pack_bounding_rects(
                inner_run_range(tree, root, start, end)?.bounding_boxes(),
                context,
            )
        })
    }

    pub(super) fn mixed_attribute_value(
        &self,
        id: UIA_TEXTATTRIBUTE_ID,
    ) -> Option<ComResult<VARIANT>> {
        self.read_mixed(|tree, root, start, end, empty_runs, _| {
            if let Some((child, s, e)) = single_embedded(start, end) {
                let c = resolve_child(tree, root.id(), child)?;
                let val: Variant = match id {
                    UIA_IsReadOnlyAttributeId => root.is_read_only().into(),
                    UIA_StyleIdAttributeId => style_id_for_node(&c, root.id()).into(),
                    UIA_CultureAttributeId => locale_lcid_variant(c.language()),
                    UIA_CaretPositionAttributeId => {
                        let p = if s != e {
                            CaretPosition_Unknown
                        } else if s == 0 {
                            CaretPosition_BeginningOfLine
                        } else {
                            CaretPosition_EndOfLine
                        };
                        p.into()
                    }
                    UIA_AnnotationTypesAttributeId => {
                        Variant::from(TextRangePropertyValue::Single(None::<AnnotationTypes>))
                    }
                    _ => reserved_not_supported_value()?.into(),
                };
                return Ok(val.into_raw());
            }
            if empty_runs {
                let val: Variant = match id {
                    UIA_IsReadOnlyAttributeId => root.is_read_only().into(),
                    UIA_StyleIdAttributeId => style_id_for_node(&root, root.id()).into(),
                    UIA_CultureAttributeId => locale_lcid_variant(root.language()),
                    _ => reserved_not_supported_value()?.into(),
                };
                return Ok(val.into_raw());
            }
            attribute_value_for_range(&inner_run_range(tree, root, start, end)?, id)
        })
    }
}

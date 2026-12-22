//! Movement, expansion, endpoint-copy, selection, and scroll helpers for [`State::Mixed`]
//! `ITextRangeProvider` ranges.

#![allow(non_upper_case_globals)]
#![forbid(unsafe_code)]

use core::cmp::Ordering;
use core::ptr;
use core::sync::atomic::Ordering as AtomicOrdering;
use std::sync::Arc;

use rune_core::com::ComResult;
use rune_win32::Win32::UI::Accessibility::*;

use crate::text::{InnerPosition, TextPosition, TextRange};
use crate::{
    A11yTree, Action, ActionData, ActionRequest, NodeId, NodeRef, Role, ScrollHint, TreeId,
};

use super::embedded::{
    DocEndpoint, ResolvedEp, adjacent_same_anchor_embedded, anchor_range, cmp_endpoints,
    cmp_resolved, document_range_state, first_leading_embedded, inner_run_range,
    is_textless_embedded, last_preorder, next_preorder, normalize_state, prev_preorder,
    resolve_child, resolve_ep, resolve_root, single_embedded,
};
use super::text::PlatformRange;
use super::text_move::{
    State, back_to_unit_start, move_forward_to_end, move_position, snapshot_states, uia_catch,
    upgrade_range, validate_live_in_context,
};
use super::util::{element_not_available, element_not_enabled, invalid_arg};

fn validate_unit(unit: TextUnit) -> ComResult<()> {
    match unit {
        TextUnit_Character | TextUnit_Format | TextUnit_Word | TextUnit_Line
        | TextUnit_Paragraph | TextUnit_Page | TextUnit_Document => Ok(()),
        _ => Err(invalid_arg()),
    }
}

pub(super) fn as_text_ep(pos: TextPosition<'_>) -> DocEndpoint {
    DocEndpoint::Text(pos.to_degenerate_range().downgrade())
}

pub(super) fn finish_run_move(pos: TextPosition<'_>, unit: TextUnit, degenerate: bool) -> ComResult<State> {
    let mut range = pos.to_degenerate_range();
    if !degenerate && !pos.is_document_end() {
        range.set_end(move_forward_to_end(pos, unit)?);
    }
    Ok(State::Runs(range.downgrade()))
}

fn unpack_doc_state(
    tree: &A11yTree,
    state: &State,
) -> ComResult<(NodeId, DocEndpoint, DocEndpoint, bool)> {
    match state {
        State::Runs(weak) => {
            let r = upgrade_range(weak, tree)?;
            Ok((
                r.node().id(),
                as_text_ep(r.start()),
                as_text_ep(r.end()),
                false,
            ))
        }
        State::Mixed {
            root,
            start,
            end,
            empty_runs,
        } => {
            let (root_node, ns, ne, now_empty, _) =
                super::range_recovery::resolve_mixed(tree, *root, start, end, *empty_runs)?;
            super::embedded::resolve_ep(tree, root_node, &ns)?;
            super::embedded::resolve_ep(tree, root_node, &ne)?;
            Ok((*root, ns, ne, now_empty))
        }
        State::Long { .. } => Err(invalid_arg()),
    }
}

pub(super) enum Atom<'a> {
    Emb(NodeRef<'a>),
    Run(NodeRef<'a>, usize),
}

#[derive(Clone, Copy)]
enum Cursor<'a> {
    Emb(NodeRef<'a>, u8),
    Text(NodeRef<'a>, usize),
}

pub(super) fn make_pos<'a>(root: NodeRef<'a>, node: NodeRef<'a>, character_index: usize) -> TextPosition<'a> {
    let inner = InnerPosition { node, character_index };
    TextRange { node: root, start: inner, end: inner }.start()
}

pub(super) fn next_atom<'a>(tree: &'a A11yTree, root: &NodeRef<'a>, from: NodeRef<'a>, descend: bool) -> Option<Atom<'a>> {
    let mut cur = next_preorder(tree, root.id(), from, descend);
    while let Some(node) = cur {
        if node.role() == Role::TextRun {
            let len = node.data().character_lengths().len();
            if len != 0 { return Some(Atom::Run(node, len)); }
        } else if is_textless_embedded(root, &node) {
            return Some(Atom::Emb(node));
        }
        cur = next_preorder(tree, root.id(), node, true);
    }
    None
}

pub(super) fn prev_atom<'a>(tree: &'a A11yTree, root: &NodeRef<'a>, from: NodeRef<'a>) -> Option<Atom<'a>> {
    let mut cur = prev_preorder(tree, root, root.id(), from);
    while let Some(node) = cur {
        if node.role() == Role::TextRun {
            let len = node.data().character_lengths().len();
            if len != 0 { return Some(Atom::Run(node, len)); }
        } else if is_textless_embedded(root, &node) {
            return Some(Atom::Emb(node));
        }
        cur = prev_preorder(tree, root, root.id(), node);
    }
    None
}

fn cursor_from_resolved<'a>(tree: &'a A11yTree, root: &NodeRef<'a>, ep: &ResolvedEp<'a>) -> Option<Cursor<'a>> {
    match ep {
        ResolvedEp::Embedded { child, offset, .. } => Some(Cursor::Emb(*child, *offset)),
        ResolvedEp::Text(p) if p.inner.node.id() != root.id() && p.inner.node.role() == Role::TextRun => {
            Some(Cursor::Text(p.inner.node, p.inner.character_index))
        }
        ResolvedEp::DocStart(_) => match next_atom(tree, root, *root, true) {
            Some(Atom::Emb(c)) => Some(Cursor::Emb(c, 0)),
            Some(Atom::Run(n, _)) => Some(Cursor::Text(n, 0)),
            None => None,
        },
        ResolvedEp::DocEnd(_) => {
            let mut cur = last_preorder(root, *root);
            while let Some(node) = cur {
                if node.role() == Role::TextRun {
                    let len = node.data().character_lengths().len();
                    if len != 0 { return Some(Cursor::Text(node, len)); }
                } else if is_textless_embedded(root, &node) {
                    return Some(Cursor::Emb(node, 1));
                }
                cur = prev_preorder(tree, root, root.id(), node);
            }
            None
        }
        _ => None,
    }
}

fn cursor_to_state(root: NodeRef<'_>, cur: Cursor<'_>, degenerate: bool) -> State {
    match cur {
        Cursor::Emb(c, off) => State::Mixed {
            root: root.id(),
            start: DocEndpoint::Embedded { child: c.id(), offset: off },
            end: DocEndpoint::Embedded { child: c.id(), offset: if degenerate || off == 1 { off } else { 1 } },
            empty_runs: false,
        },
        Cursor::Text(n, idx) => {
            let len = n.data().character_lengths().len();
            let end_idx = if degenerate || idx >= len { idx } else { idx + 1 };
            State::Runs(TextRange {
                node: root,
                start: InnerPosition { node: n, character_index: idx },
                end: InnerPosition { node: n, character_index: end_idx },
            }.downgrade())
        }
    }
}

#[inline]
pub(super) fn signed_moved(moved: u32, count: i32) -> i32 {
    if count < 0 { 0i32.wrapping_sub(moved as i32) } else { moved as i32 }
}

/// Steps `cur` by up to `|count|` atomic character cells (single characters or opaque textless
/// embedded controls). When `boundary` is true (endpoint move or collapsed caret), crossing an
/// atom lands on its far boundary; otherwise it lands on the start of the target cell.
fn step_char<'a>(
    tree: &'a A11yTree,
    root: NodeRef<'a>,
    mut cur: Cursor<'a>,
    count: i32,
    boundary: bool,
) -> (Option<Cursor<'a>>, i32) {
    let (mut rem, mut moved) = (count.unsigned_abs(), 0u32);
    if count > 0 {
        while rem > 0 {
            match cur {
                Cursor::Emb(c, 0) if boundary => { cur = Cursor::Emb(c, 1); rem -= 1; moved += 1; }
                Cursor::Emb(c, _) => match next_atom(tree, &root, c, false) {
                    Some(Atom::Emb(nc)) => { cur = Cursor::Emb(nc, u8::from(boundary)); rem -= 1; moved += 1; }
                    Some(Atom::Run(nr, _)) => { cur = Cursor::Text(nr, usize::from(boundary)); rem -= 1; moved += 1; }
                    None => break,
                },
                Cursor::Text(n, idx) => {
                    let len = n.data().character_lengths().len();
                    let limit = if boundary { len } else { len.saturating_sub(1) };
                    if idx < limit {
                        let take = (rem as usize).min(limit - idx);
                        cur = Cursor::Text(n, idx + take);
                        rem -= take as u32;
                        moved += take as u32;
                    } else if !boundary && idx < len {
                        match next_atom(tree, &root, n, false) {
                            Some(Atom::Emb(nc)) => { cur = Cursor::Emb(nc, 0); rem -= 1; moved += 1; }
                            Some(Atom::Run(nr, _)) => { cur = Cursor::Text(nr, 0); rem -= 1; moved += 1; }
                            None => { cur = Cursor::Text(n, len); moved += 1; break; }
                        }
                    } else {
                        match next_atom(tree, &root, n, false) {
                            Some(Atom::Emb(nc)) => { cur = Cursor::Emb(nc, u8::from(boundary)); rem -= 1; moved += 1; }
                            Some(Atom::Run(nr, _)) if boundary => { cur = Cursor::Text(nr, 1); rem -= 1; moved += 1; }
                            Some(Atom::Run(nr, _)) => { cur = Cursor::Text(nr, 0); }
                            None => break,
                        }
                    }
                }
            }
        }
    } else {
        while rem > 0 {
            match cur {
                Cursor::Emb(c, 1) => { cur = Cursor::Emb(c, 0); rem -= 1; moved += 1; }
                Cursor::Emb(c, _) => match prev_atom(tree, &root, c) {
                    Some(Atom::Emb(pc)) => { cur = Cursor::Emb(pc, 0); rem -= 1; moved += 1; }
                    Some(Atom::Run(pr, plen)) => { cur = Cursor::Text(pr, plen - 1); rem -= 1; moved += 1; }
                    None => break,
                },
                Cursor::Text(n, idx) if idx > 0 => {
                    let take = (rem as usize).min(idx);
                    cur = Cursor::Text(n, idx - take);
                    rem -= take as u32;
                    moved += take as u32;
                }
                Cursor::Text(n, _) => match prev_atom(tree, &root, n) {
                    Some(Atom::Emb(pc)) => { cur = Cursor::Emb(pc, 0); rem -= 1; moved += 1; }
                    Some(Atom::Run(pr, plen)) => { cur = Cursor::Text(pr, plen - 1); rem -= 1; moved += 1; }
                    None => break,
                },
            }
        }
    }
    ((moved != 0).then_some(cur), signed_moved(moved, count))
}

fn apply_moved_endpoint<'a>(
    tree: &'a A11yTree,
    root_node: NodeRef<'a>,
    mut start: DocEndpoint,
    mut end: DocEndpoint,
    to_end: bool,
    next: DocEndpoint,
    empty_runs: bool,
) -> ComResult<State> {
    if to_end {
        end = next.clone();
        if cmp_endpoints(tree, root_node, &start, &end)? == Ordering::Greater { start = next; }
    } else {
        start = next.clone();
        if cmp_endpoints(tree, root_node, &start, &end)? == Ordering::Greater { end = next; }
    }
    normalize_state(tree, root_node.id(), start, end, empty_runs)
}

pub(super) fn move_runs_unit<'a>(
    tree: &'a A11yTree,
    range: TextRange<'a>,
    unit: TextUnit,
    count: i32,
) -> ComResult<(Option<State>, i32)> {
    let (root, degenerate) = (*range.node(), range.is_degenerate());
    if count != 0 && matches!(root.role(), Role::Document | Role::RootWebArea) {
        if unit == TextUnit_Character {
            let Some(cur) = cursor_from_resolved(tree, &root, &ResolvedEp::Text(range.start())) else {
                return Ok((None, 0));
            };
            let (next, moved) = step_char(tree, root, cur, count, degenerate);
            return Ok((next.map(|c| cursor_to_state(root, c, degenerate)), moved));
        }
        if let Some(res) = super::embedded_unit::move_runs_non_char(tree, root, range.start(), unit, count, degenerate)? {
            return Ok(res);
        }
    }
    let start = if degenerate { range.start() } else { back_to_unit_start(range.start(), unit)? };
    let (pos, moved) = move_position(start, unit, false, count)?;
    Ok((if moved != 0 { Some(finish_run_move(pos, unit, degenerate)?) } else { None }, moved))
}

pub(super) fn move_runs_endpoint<'a>(
    tree: &'a A11yTree,
    range: TextRange<'a>,
    ep: TextPatternRangeEndpoint,
    unit: TextUnit,
    count: i32,
) -> ComResult<(Option<State>, i32)> {
    let to_end = match ep {
        TextPatternRangeEndpoint_Start => false,
        TextPatternRangeEndpoint_End => true,
        _ => return Err(invalid_arg()),
    };
    let root = *range.node();
    let base = if to_end { range.end() } else { range.start() };
    if unit == TextUnit_Character && count != 0 && matches!(root.role(), Role::Document | Role::RootWebArea) {
        let Some(cur) = cursor_from_resolved(tree, &root, &ResolvedEp::Text(base)) else {
            return Ok((None, 0));
        };
        let (next, moved) = step_char(tree, root, cur, count, true);
        let Some(nc) = next else { return Ok((None, 0)); };
        let next_ep = match nc {
            Cursor::Emb(c, off) => DocEndpoint::Embedded { child: c.id(), offset: off },
            Cursor::Text(n, idx) => as_text_ep(make_pos(root, n, idx)),
        };
        let st = apply_moved_endpoint(tree, root, as_text_ep(range.start()), as_text_ep(range.end()), to_end, next_ep, false)?;
        return Ok((Some(st), moved));
    }
    let (pos, moved) = move_position(base, unit, to_end, count)?;
    Ok((Some(super::embedded::set_run_endpoint_state(tree, range, ep, pos)?), moved))
}

fn resolved_pos<'a>(ep: &ResolvedEp<'a>) -> TextPosition<'a> {
    match ep {
        ResolvedEp::DocStart(p)
        | ResolvedEp::DocEnd(p)
        | ResolvedEp::Text(p)
        | ResolvedEp::Embedded { anchor: p, .. } => *p,
    }
}

fn embedded_after_ep<'a>(tree: &'a A11yTree, root: &NodeRef<'a>, ep: &ResolvedEp<'a>) -> Option<NodeId> {
    let root_id = root.id();
    let mut cur = match ep {
        ResolvedEp::DocStart(_) => return first_leading_embedded(tree, root),
        ResolvedEp::DocEnd(_) => return None,
        ResolvedEp::Embedded { child, offset: 0, .. } => return Some(child.id()),
        ResolvedEp::Embedded { child, .. } => {
            return adjacent_same_anchor_embedded(tree, root, *child, true);
        }
        ResolvedEp::Text(p) => {
            let n = p.inner.node;
            if n.id() == root_id
                || n.role() != Role::TextRun
                || p.inner.character_index < n.data().character_lengths().len()
            {
                return None;
            }
            next_preorder(tree, root_id, n, false)
        }
    };
    while let Some(node) = cur {
        if node.role() == Role::TextRun && !node.data().character_lengths().is_empty() { return None; }
        if is_textless_embedded(root, &node) { return Some(node.id()); }
        cur = next_preorder(tree, root_id, node, true);
    }
    None
}

fn embedded_before_ep<'a>(tree: &'a A11yTree, root: &NodeRef<'a>, ep: &ResolvedEp<'a>) -> Option<NodeId> {
    let root_id = root.id();
    let mut cur = match ep {
        ResolvedEp::DocStart(_) => return None,
        ResolvedEp::DocEnd(_) => last_preorder(root, *root),
        ResolvedEp::Embedded { child, offset: 0, .. } => {
            return adjacent_same_anchor_embedded(tree, root, *child, false);
        }
        ResolvedEp::Embedded { child, .. } => return Some(child.id()),
        ResolvedEp::Text(p) => {
            let n = p.inner.node;
            if n.id() == root_id || n.role() != Role::TextRun || p.inner.character_index != 0 {
                return None;
            }
            prev_preorder(tree, root, root_id, n)
        }
    };
    while let Some(node) = cur {
        if node.role() == Role::TextRun && !node.data().character_lengths().is_empty() { return None; }
        if is_textless_embedded(root, &node) { return Some(node.id()); }
        cur = prev_preorder(tree, root, root_id, node);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn move_from_embedded<'a>(
    tree: &'a A11yTree,
    root_node: NodeRef<'a>,
    child: NodeId,
    s: u8,
    degenerate: bool,
    unit: TextUnit,
    count: i32,
    empty_runs: bool,
) -> ComResult<(Option<State>, i32)> {
    let root = root_node.id();
    let child_node = resolve_child(tree, root, child)?;
    let anchor = anchor_range(root_node, &child_node)?.start();
    if unit == TextUnit_Document {
        let target = if count > 0 {
            if anchor.is_document_end() && s == 1 { return Ok((None, 0)); }
            DocEndpoint::DocEnd
        } else {
            if anchor.is_document_start() && s == 0 { return Ok((None, 0)); }
            DocEndpoint::DocStart
        };
        return Ok((
            Some(State::Mixed { root, start: target.clone(), end: target, empty_runs }),
            if count > 0 { 1 } else { -1 },
        ));
    }
    if unit == TextUnit_Character {
        let (next, moved) = step_char(tree, root_node, Cursor::Emb(child_node, s), count, degenerate);
        return Ok((next.map(|c| cursor_to_state(root_node, c, degenerate)), moved));
    }
    super::embedded_unit::step_doc_unit(
        tree,
        root_node,
        super::embedded_unit::UnitPos::Emb(child_node, s),
        unit,
        count,
        degenerate,
        empty_runs,
    )
}

impl PlatformRange {
    pub(super) fn mixed_move_endpoint_by_range(
        &self,
        ep: TextPatternRangeEndpoint,
        other: &PlatformRange,
        other_ep: TextPatternRangeEndpoint,
    ) -> Option<ComResult<()>> {
        let (mine, theirs) = snapshot_states(self, other);
        if !matches!(mine, State::Mixed { .. }) && !matches!(theirs, State::Mixed { .. }) {
            return None;
        }
        Some(uia_catch(|| {
            let mine_ctx = self.upgrade_context()?;
            let their_ctx = if ptr::eq(self, other) {
                Arc::clone(&mine_ctx)
            } else {
                other.upgrade_context()?
            };
            if !Arc::ptr_eq(&mine_ctx, &their_ctx) {
                validate_live_in_context(&mine_ctx, self)?;
                validate_live_in_context(&their_ctx, other)?;
                return Err(invalid_arg());
            }
            let tree = mine_ctx.read_tree();
            let other_snap = (!ptr::eq(self, other)).then(|| other.read_state().clone());
            let mut state = self.write_state();
            let cur = state.clone();
            let rhs = other_snap.as_ref().unwrap_or(&cur);
            let (r1, mut s1, mut e1, er1) = unpack_doc_state(&tree, &cur)?;
            let (r2, s2, e2, _) = unpack_doc_state(&tree, rhs)?;
            if r1 != r2 {
                return Err(invalid_arg());
            }
            let target = match other_ep {
                TextPatternRangeEndpoint_Start => s2,
                TextPatternRangeEndpoint_End => e2,
                _ => return Err(invalid_arg()),
            };
            let root_node = resolve_root(&tree, r1, er1)?;
            match ep {
                TextPatternRangeEndpoint_Start => {
                    s1 = target.clone();
                    if cmp_endpoints(&tree, root_node, &s1, &e1)? == Ordering::Greater {
                        e1 = target;
                    }
                }
                TextPatternRangeEndpoint_End => {
                    e1 = target.clone();
                    if cmp_endpoints(&tree, root_node, &s1, &e1)? == Ordering::Greater {
                        s1 = target;
                    }
                }
                _ => return Err(invalid_arg()),
            }
            *state = normalize_state(&tree, r1, s1, e1, er1)?;
            Ok(())
        }))
    }

    pub(super) fn mixed_expand(&self, unit: TextUnit) -> Option<ComResult<()>> {
        if !matches!(*self.read_state(), State::Mixed { .. }) {
            return None;
        }
        Some(self.with_tree(|tree| {
            validate_unit(unit)?;
            let mut state = self.write_state();
            let State::Mixed {
                root,
                start,
                end,
                empty_runs,
            } = state.clone()
            else {
                return Err(invalid_arg());
            };
            if unit == TextUnit_Document {
                let root_node = tree.node_by_id(root).ok_or_else(element_not_available)?;
                if !root_node.supports_text_ranges() {
                    return Err(element_not_available());
                }
                *state = document_range_state(tree, root_node);
                return Ok(());
            }
            let (root_node, start, end, empty_runs, healed) =
                super::range_recovery::resolve_mixed(tree, root, &start, &end, empty_runs)?;
            if healed {
                *state = State::Mixed { root, start: start.clone(), end: end.clone(), empty_runs };
            }
            let rs = resolve_ep(tree, root_node, &start)?;
            resolve_ep(tree, root_node, &end)?;
            if let Some((child, _, _)) = single_embedded(&start, &end) {
                *state = State::Mixed {
                    root,
                    start: DocEndpoint::Embedded { child, offset: 0 },
                    end: DocEndpoint::Embedded { child, offset: 1 },
                    empty_runs: false,
                };
                return Ok(());
            }
            if let Some(child) = embedded_after_ep(tree, &root_node, &rs) {
                *state = State::Mixed {
                    root,
                    start: DocEndpoint::Embedded { child, offset: 0 },
                    end: DocEndpoint::Embedded { child, offset: 1 },
                    empty_runs,
                };
                return Ok(());
            }
            if matches!(rs, ResolvedEp::DocEnd(_))
                && unit != TextUnit_Character
                && let Some(child) = embedded_before_ep(tree, &root_node, &rs)
            {
                *state = State::Mixed {
                    root,
                    start: DocEndpoint::Embedded { child, offset: 0 },
                    end: DocEndpoint::Embedded { child, offset: 1 },
                    empty_runs,
                };
                return Ok(());
            }
            if empty_runs {
                return Ok(());
            }
            let s = resolved_pos(&rs);
            if unit == TextUnit_Character && s.is_document_end() {
                *state = State::Runs(s.to_degenerate_range().downgrade());
                return Ok(());
            }
            let s = back_to_unit_start(s, unit)?;
            let mut r = s.to_degenerate_range();
            if !s.is_document_end() {
                r.set_end(move_forward_to_end(s, unit)?);
            }
            *state = State::Runs(r.downgrade());
            Ok(())
        }))
    }

    pub(super) fn mixed_move(&self, unit: TextUnit, count: i32) -> Option<ComResult<i32>> {
        if !matches!(*self.read_state(), State::Mixed { .. }) {
            return None;
        }
        Some(self.with_tree(|tree| {
            validate_unit(unit)?;
            let mut state = self.write_state();
            let State::Mixed {
                root,
                start,
                end,
                empty_runs,
            } = state.clone()
            else {
                return Err(invalid_arg());
            };
            let (root_node, start, end, empty_runs, healed) =
                super::range_recovery::resolve_mixed(tree, root, &start, &end, empty_runs)?;
            if healed {
                *state = State::Mixed { root, start: start.clone(), end: end.clone(), empty_runs };
            }
            if count == 0 {
                return Ok(0);
            }
            if let Some((child, s, e)) = single_embedded(&start, &end) {
                let (next, moved) =
                    move_from_embedded(tree, root_node, child, s, s == e, unit, count, empty_runs)?;
                if let Some(st) = next { *state = st; }
                return Ok(moved);
            }
            let (rs, re) = (resolve_ep(tree, root_node, &start)?, resolve_ep(tree, root_node, &end)?);
            let degenerate = cmp_resolved(tree, &root_node, &rs, &re)? == Ordering::Equal;
            if let Some(child) = embedded_after_ep(tree, &root_node, &rs) {
                let (next, moved) =
                    move_from_embedded(tree, root_node, child, 0, degenerate, unit, count, empty_runs)?;
                if let Some(st) = next { *state = st; }
                return Ok(moved);
            }
            if count < 0 && let Some(child) = embedded_before_ep(tree, &root_node, &rs) {
                let (next, moved) =
                    move_from_embedded(tree, root_node, child, 1, degenerate, unit, count, empty_runs)?;
                if let Some(st) = next { *state = st; }
                return Ok(moved);
            }
            if empty_runs {
                return Ok(0);
            }
            if unit == TextUnit_Character {
                let Some(cur) = cursor_from_resolved(tree, &root_node, &rs) else { return Ok(0); };
                let (next, moved) = step_char(tree, root_node, cur, count, degenerate);
                if let Some(c) = next { *state = cursor_to_state(root_node, c, degenerate); }
                return Ok(moved);
            }
            if unit != TextUnit_Document && matches!(root_node.role(), Role::Document | Role::RootWebArea) {
                let pos = super::embedded_unit::UnitPos::Text(resolved_pos(&rs));
                let (next, moved) = super::embedded_unit::step_doc_unit(tree, root_node, pos, unit, count, degenerate, empty_runs)?;
                if let Some(st) = next { *state = st; }
                return Ok(moved);
            }
            let base = resolved_pos(&rs);
            let start_pos = if degenerate { base } else { back_to_unit_start(base, unit)? };
            let (pos, moved) = move_position(start_pos, unit, false, count)?;
            if moved != 0 { *state = finish_run_move(pos, unit, degenerate)?; }
            Ok(moved)
        }))
    }

    pub(super) fn mixed_move_endpoint(
        &self,
        ep: TextPatternRangeEndpoint,
        unit: TextUnit,
        count: i32,
    ) -> Option<ComResult<i32>> {
        if !matches!(*self.read_state(), State::Mixed { .. }) {
            return None;
        }
        Some(self.with_tree(|tree| {
            validate_unit(unit)?;
            let mut state = self.write_state();
            let State::Mixed {
                root,
                start,
                end,
                empty_runs,
            } = state.clone()
            else {
                return Err(invalid_arg());
            };
            let (root_node, start, end, empty_runs, healed) =
                super::range_recovery::resolve_mixed(tree, root, &start, &end, empty_runs)?;
            if healed {
                *state = State::Mixed { root, start: start.clone(), end: end.clone(), empty_runs };
            }
            let to_end = match ep {
                TextPatternRangeEndpoint_Start => false,
                TextPatternRangeEndpoint_End => true,
                _ => return Err(invalid_arg()),
            };
            if count == 0 {
                return Ok(0);
            }
            let (rs, re) = (resolve_ep(tree, root_node, &start)?, resolve_ep(tree, root_node, &end)?);
            if empty_runs {
                return Ok(0);
            }
            let cur_res = if to_end { &re } else { &rs };
            if unit == TextUnit_Character {
                let Some(cur) = cursor_from_resolved(tree, &root_node, cur_res) else { return Ok(0); };
                let (next, moved) = step_char(tree, root_node, cur, count, true);
                if let Some(nc) = next {
                    let next_ep = match nc {
                        Cursor::Emb(c, off) => DocEndpoint::Embedded { child: c.id(), offset: off },
                        Cursor::Text(n, idx) => as_text_ep(make_pos(root_node, n, idx)),
                    };
                    *state = apply_moved_endpoint(tree, root_node, start, end, to_end, next_ep, empty_runs)?;
                }
                return Ok(moved);
            }
            let (cand, off, rem_delta) = if count > 0 {
                (embedded_after_ep(tree, &root_node, cur_res), 1u8, -1i32)
            } else {
                (embedded_before_ep(tree, &root_node, cur_res), 0u8, 1i32)
            };
            let (mut moved, mut next_ep, rem, base) = if let Some(cid) = cand {
                let b = anchor_range(root_node, &resolve_child(tree, root, cid)?)?.start();
                (-rem_delta, Some(DocEndpoint::Embedded { child: cid, offset: off }), count + rem_delta, b)
            } else {
                (0, None, count, resolved_pos(cur_res))
            };
            if rem != 0 {
                let (pos, extra) = move_position(base, unit, to_end, rem)?;
                if extra != 0 {
                    next_ep = Some(as_text_ep(pos));
                    moved = moved.saturating_add(extra);
                }
            }
            if let Some(next) = next_ep {
                *state = apply_moved_endpoint(tree, root_node, start, end, to_end, next, empty_runs)?;
            }
            Ok(moved)
        }))
    }

    fn mixed_action<F>(&self, action: Action, f: F) -> Option<ComResult<()>>
    where
        F: FnOnce(
            &A11yTree,
            NodeRef<'_>,
            &DocEndpoint,
            &DocEndpoint,
        ) -> ComResult<(NodeId, TreeId, Option<ActionData>)>,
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
            if context.is_placeholder.load(AtomicOrdering::SeqCst) {
                return Err(element_not_enabled());
            }
            let tree = context.read_tree();
            let (root_node, start, end, empty_runs, healed) =
                super::range_recovery::resolve_mixed(&tree, root, &start, &end, empty_runs)?;
            if healed {
                *self.write_state() =
                    State::Mixed { root, start: start.clone(), end: end.clone(), empty_runs };
            }
            if root_node.is_disabled() {
                return Err(element_not_enabled());
            }
            let (target_node, target_tree, data) = f(&tree, root_node, &start, &end)?;
            context.submit_action(tree, ActionRequest {
                action,
                target_tree,
                target_node,
                data,
            });
            Ok(())
        }))
    }

    pub(super) fn mixed_select(&self) -> Option<ComResult<()>> {
        self.mixed_action(Action::SetTextSelection, |tree, root, start, end| {
            let (id, tid) = root.locate();
            let sel = inner_run_range(tree, root, start, end)?.to_text_selection();
            Ok((id, tid, Some(ActionData::SetTextSelection(sel))))
        })
    }

    pub(super) fn mixed_scroll_into_view(&self, align_to_top: bool) -> Option<ComResult<()>> {
        self.mixed_action(Action::ScrollIntoView, |tree, root, start, end| {
            let target = if let Some((child, _, _)) = single_embedded(start, end) {
                resolve_child(tree, root.id(), child)?
            } else {
                let r = inner_run_range(tree, root, start, end)?;
                if align_to_top {
                    *r.start().inner_node()
                } else {
                    *r.end().inner_node()
                }
            };
            let (id, tid) = target.locate();
            let hint = if align_to_top {
                ScrollHint::TopEdge
            } else {
                ScrollHint::BottomEdge
            };
            Ok((id, tid, Some(ActionData::ScrollHint(hint))))
        })
    }
}

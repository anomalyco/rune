//! Document-scoped unit stepping (`Word` / `Line` / `Paragraph` / `Format` / `Page`) and
//! container `RangeFromChild` span construction across interleaved `Role::TextRun`s and opaque
//! textless embedded controls (`is_textless_embedded`).
//!
//! Keeps browse-mode navigation (`DownArrow` / `UpArrow` / `Ctrl+Right` / `Ctrl+Left`) and NVDA's
//! `readUnit=line` quick-nav announcement (`e` / `d` / `f`) visiting every leading, interior, and
//! trailing textless embedded control instead of skipping over them or stalling at the final text
//! run.

#![allow(non_upper_case_globals)]
#![forbid(unsafe_code)]

use core::fmt::Write;

use rune_core::com::{BStr, ComResult};
use rune_win32::Win32::UI::Accessibility::*;

use crate::text::TextPosition;
use crate::{A11yTree, NodeId, NodeRef, Role};

use super::embedded::{
    DocEndpoint, child_embedded_span, first_leading_embedded, has_trailing_embedded,
    is_textless_embedded, last_preorder, next_preorder, normalize_state, prev_preorder,
};
use super::embedded_move::{Atom, as_text_ep, finish_run_move, make_pos, next_atom, prev_atom, signed_moved};
use super::text_move::{State, back_to_unit_start, move_backward, move_forward_to_end, move_forward_to_start};
use super::util::{StringBuffer, WideString, element_not_available};

#[derive(Clone, Copy)]
pub(super) enum UnitPos<'a> {
    Emb(NodeRef<'a>, u8),
    Text(TextPosition<'a>),
}

#[inline]
fn is_document(node: &NodeRef<'_>) -> bool {
    matches!(node.role(), Role::Document | Role::RootWebArea)
}

#[inline]
fn same_pos(a: TextPosition<'_>, b: TextPosition<'_>) -> bool {
    a.inner.node.id() == b.inner.node.id() && a.inner.character_index == b.inner.character_index
}

/// Extends a container's `RangeFromChild` span to cover leading/trailing or embedded-only textless
/// controls inside a `Document` / `RootWebArea` so landmarks like a textless `Form` composer are
/// non-collapsed and enclose their real children.
/// Value-bearing embedded controls whose UIA control type is NOT in NVDA's
/// `UIAControlTypesWhereNameIsContent`. Exposing them as `[child]` in `GetChildren` (with their
/// parent as `GetEnclosingElement`) when non-collapsed matches Edge/Chromium so NVDA sets
/// `isEmbedded = True` and reads `obj.value` in browse mode.
#[inline]
pub(super) fn is_value_embedded(node: &NodeRef<'_>) -> bool {
    node.is_text_input()
        || matches!(
            node.role(),
            Role::CheckBox
                | Role::Switch
                | Role::RadioButton
                | Role::Slider
                | Role::SpinButton
                | Role::ComboBox
        )
}

/// Nearest enclosing `Role::Heading` strictly below `root_id`, if any.
pub(super) fn enclosing_heading<'a>(node: &NodeRef<'a>, root_id: NodeId) -> Option<NodeRef<'a>> {
    let mut cur = node.parent();
    while let Some(anc) = cur {
        if anc.id() == root_id {
            return None;
        }
        if anc.role() == Role::Heading {
            return Some(anc);
        }
        cur = anc.parent();
    }
    None
}

/// Text returned by `ITextRangeProvider::GetText` for a single embedded control range.
///
/// Non-heading and value-bearing controls return `""` (while keeping `offset 0 < 1` non-collapsed)
/// so NVDA's Elements List and `UIAWebTextInfo` fall back to `obj.name` / `obj.value` without
/// literal `U+FFFC` or double-speaking. Non-value controls inside a `Role::Heading` (such as an
/// accordion trigger button) return their accessible label (falling back to the heading's label)
/// because NVDA's Elements List reads `textInfo.text.strip()` for headings without falling back to
/// `obj.name`.
pub(super) fn single_embedded_text(
    node: &NodeRef<'_>,
    root_id: NodeId,
    non_collapsed: bool,
    max_length: i32,
) -> ComResult<BStr> {
    if non_collapsed
        && max_length != 0
        && !is_value_embedded(node)
        && let Some(heading) = enclosing_heading(node, root_id)
        && let Some(text) = node
            .label()
            .filter(|s| !s.is_empty())
            .or_else(|| heading.label().filter(|s| !s.is_empty()))
    {
        let mut buffer = StringBuffer::acquire();
        let mut result = WideString::new(&mut buffer);
        result.write_str(&text).ok();
        return result.to_bstr_max(max_length);
    }
    BStr::from_wide(&[])
}

pub(super) fn container_range_state(
    tree: &A11yTree,
    root: NodeRef<'_>,
    child: &NodeRef<'_>,
    text_span: Option<(NodeRef<'_>, NodeRef<'_>)>,
) -> ComResult<Option<State>> {
    if !is_document(&root) {
        return Ok(None);
    }
    let root_id = root.id();
    let Some((first, last)) = text_span else {
        let Some((fe, le)) = child_embedded_span(tree, &root, child) else {
            return Ok(None);
        };
        return Ok(Some(State::Mixed {
            root: root_id,
            start: DocEndpoint::Embedded { child: fe.id(), offset: 0 },
            end: DocEndpoint::Embedded { child: le.id(), offset: 1 },
            empty_runs: root.text_runs().next().is_none(),
        }));
    };
    let cid = child.id();
    let mut lead = None;
    let mut cur = next_preorder(tree, cid, *child, true);
    while let Some(node) = cur {
        if node.id() == first.id() {
            break;
        }
        if is_textless_embedded(&root, &node) {
            lead = Some(node.id());
            break;
        }
        cur = next_preorder(tree, cid, node, true);
    }
    let mut trail = None;
    let mut cur = last_preorder(&root, *child);
    while let Some(node) = cur {
        if node.id() == last.id() {
            break;
        }
        if is_textless_embedded(&root, &node) {
            trail = Some(node.id());
            break;
        }
        cur = prev_preorder(tree, &root, cid, node);
    }
    if lead.is_none() && trail.is_none() {
        return Ok(None);
    }
    let start = lead.map_or_else(
        || as_text_ep(make_pos(root, first, 0)),
        |id| DocEndpoint::Embedded { child: id, offset: 0 },
    );
    let end = trail.map_or_else(
        || as_text_ep(make_pos(root, last, last.data().character_lengths().len())),
        |id| DocEndpoint::Embedded { child: id, offset: 1 },
    );
    Ok(Some(normalize_state(tree, root_id, start, end, false)?))
}

/// First `is_textless_embedded` strictly after `from_run` up to `stop_run` (or past `stop_run`
/// when `include_after_stop` is true, e.g. when the text step reached `is_document_end()`).
fn first_embedded_between<'a>(
    tree: &'a A11yTree,
    root: &NodeRef<'a>,
    from_run: NodeRef<'a>,
    stop_id: NodeId,
    include_after_stop: bool,
) -> Option<NodeRef<'a>> {
    let root_id = root.id();
    let mut cur = next_preorder(tree, root_id, from_run, false);
    while let Some(node) = cur {
        if node.id() == stop_id {
            if !include_after_stop {
                return None;
            }
            cur = next_preorder(tree, root_id, node, false);
            continue;
        }
        if is_textless_embedded(root, &node) {
            return Some(node);
        }
        cur = next_preorder(tree, root_id, node, true);
    }
    None
}

/// Last `is_textless_embedded` strictly before `from_run` and strictly after `stop_id`.
fn last_embedded_between<'a>(
    tree: &'a A11yTree,
    root: &NodeRef<'a>,
    from_run: NodeRef<'a>,
    stop_id: NodeId,
) -> Option<NodeRef<'a>> {
    let root_id = root.id();
    let mut cur = prev_preorder(tree, root, root_id, from_run);
    while let Some(node) = cur {
        if node.id() == stop_id {
            return None;
        }
        if is_textless_embedded(root, &node) {
            return Some(node);
        }
        cur = prev_preorder(tree, root, root_id, node);
    }
    None
}

/// Snaps `pos` back to its enclosing `unit` start without crossing an intervening textless
/// embedded control.
pub(super) fn back_to_unit_start_clamped<'a>(
    tree: &'a A11yTree,
    root: &NodeRef<'a>,
    pos: TextPosition<'a>,
    unit: TextUnit,
) -> ComResult<TextPosition<'a>> {
    let start = back_to_unit_start(pos, unit)?;
    let from = pos.inner.node;
    let stop_id = start.inner.node.id();
    if from.id() == stop_id {
        return Ok(start);
    }
    let root_id = root.id();
    let mut last_run = from;
    let mut cur = prev_preorder(tree, root, root_id, from);
    while let Some(node) = cur {
        if node.id() == stop_id {
            return Ok(start);
        }
        if is_textless_embedded(root, &node) {
            return Ok(make_pos(*root, last_run, 0));
        }
        if node.role() == Role::TextRun && !node.data().character_lengths().is_empty() {
            last_run = node;
        }
        cur = prev_preorder(tree, root, root_id, node);
    }
    Ok(start)
}

/// Expands `start` to its enclosing `unit` without crossing an intervening textless embedded
/// control in either direction inside a `Document` / `RootWebArea`.
pub(super) fn expand_bounds_clamped<'a>(
    tree: &'a A11yTree,
    root: &NodeRef<'a>,
    start: TextPosition<'a>,
    unit: TextUnit,
) -> ComResult<(TextPosition<'a>, Option<TextPosition<'a>>)> {
    let s = if is_document(root) {
        back_to_unit_start_clamped(tree, root, start, unit)?
    } else {
        back_to_unit_start(start, unit)?
    };
    if s.is_document_end() {
        return Ok((s, None));
    }
    let mut e = move_forward_to_end(s, unit)?;
    let from = s.inner.node;
    if is_document(root) && from.role() == Role::TextRun && e.inner.node.id() != from.id() {
        let root_id = root.id();
        let stop_id = e.inner.node.id();
        let mut last_run = from;
        let mut cur = next_preorder(tree, root_id, from, false);
        while let Some(node) = cur {
            if node.id() == stop_id {
                break;
            }
            if is_textless_embedded(root, &node) {
                e = make_pos(*root, last_run, last_run.data().character_lengths().len());
                break;
            }
            if node.role() == Role::TextRun && !node.data().character_lengths().is_empty() {
                last_run = node;
            }
            cur = next_preorder(tree, root_id, node, true);
        }
    }
    Ok((s, Some(e)))
}

fn step_forward_one<'a>(
    tree: &'a A11yTree,
    root: NodeRef<'a>,
    cur: UnitPos<'a>,
    unit: TextUnit,
) -> ComResult<Option<UnitPos<'a>>> {
    match cur {
        UnitPos::Emb(c, off) => match next_atom(tree, &root, c, false) {
            Some(Atom::Emb(nc)) => Ok(Some(UnitPos::Emb(nc, 0))),
            Some(Atom::Run(nr, _)) => Ok(Some(UnitPos::Text(make_pos(root, nr, 0)))),
            // On the final embedded control at offset 0, advance to its end boundary (offset 1),
            // mirroring `TextPosition::forward_to_*_start` reaching `document_end()` on the last
            // line so NVDA's `collapse() + move(Line, 1, endPoint="end")` yields a non-collapsed
            // range instead of announcing "blank".
            None if off == 0 => Ok(Some(UnitPos::Emb(c, 1))),
            None => Ok(None),
        },
        UnitPos::Text(pos) => {
            let run = pos.inner.node;
            if run.role() == Role::TextRun
                && pos.inner.character_index >= run.data().character_lengths().len()
            {
                match next_atom(tree, &root, run, false) {
                    Some(Atom::Emb(nc)) => return Ok(Some(UnitPos::Emb(nc, 0))),
                    None => return Ok(None),
                    Some(Atom::Run(..)) => {}
                }
            }
            if pos.is_document_end() {
                return Ok(None);
            }
            let next_pos = move_forward_to_start(pos, unit)?;
            let next_run = next_pos.inner.node;
            let reached_doc_end = next_pos.is_document_end();
            if run.role() == Role::TextRun && (next_run.id() != run.id() || reached_doc_end) {
                if let Some(emb) =
                    first_embedded_between(tree, &root, run, next_run.id(), reached_doc_end)
                {
                    return Ok(Some(UnitPos::Emb(emb, 0)));
                }
            }
            Ok((!same_pos(pos, next_pos)).then_some(UnitPos::Text(next_pos)))
        }
    }
}

fn step_backward_one<'a>(
    tree: &'a A11yTree,
    root: NodeRef<'a>,
    cur: UnitPos<'a>,
    unit: TextUnit,
) -> ComResult<Option<UnitPos<'a>>> {
    match cur {
        UnitPos::Emb(c, 1) => Ok(Some(UnitPos::Emb(c, 0))),
        UnitPos::Emb(c, _) => match prev_atom(tree, &root, c) {
            Some(Atom::Emb(pc)) => Ok(Some(UnitPos::Emb(pc, 0))),
            Some(Atom::Run(pr, plen)) => {
                let start = back_to_unit_start_clamped(tree, &root, make_pos(root, pr, plen - 1), unit)?;
                Ok(Some(UnitPos::Text(start)))
            }
            None => Ok(None),
        },
        UnitPos::Text(pos) => {
            let run = pos.inner.node;
            if run.role() == Role::TextRun && pos.inner.character_index == 0 {
                match prev_atom(tree, &root, run) {
                    Some(Atom::Emb(pc)) => return Ok(Some(UnitPos::Emb(pc, 0))),
                    None => return Ok(None),
                    Some(Atom::Run(..)) => {}
                }
            }
            if pos.is_document_start() {
                return Ok(None);
            }
            let prev_pos = move_backward(pos, unit)?;
            if run.role() == Role::TextRun && prev_pos.inner.node.id() != run.id() {
                if let Some(emb) = last_embedded_between(tree, &root, run, prev_pos.inner.node.id()) {
                    return Ok(Some(UnitPos::Emb(emb, 0)));
                }
            }
            Ok((!same_pos(pos, prev_pos)).then_some(UnitPos::Text(prev_pos)))
        }
    }
}

/// Steps `cur` by up to `|count|` `unit`s (`Word` / `Line` / `Paragraph` / `Format` / `Page`)
/// inside a `Document` / `RootWebArea`, treating each `is_textless_embedded` control as one unit.
pub(super) fn step_doc_unit<'a>(
    tree: &'a A11yTree,
    root: NodeRef<'a>,
    mut cur: UnitPos<'a>,
    unit: TextUnit,
    count: i32,
    degenerate: bool,
    empty_runs: bool,
) -> ComResult<(Option<State>, i32)> {
    if count == 0 {
        return Ok((None, 0));
    }
    if !degenerate && let UnitPos::Text(pos) = cur {
        cur = UnitPos::Text(back_to_unit_start_clamped(tree, &root, pos, unit)?);
    }
    let forward = count > 0;
    let mut moved = 0u32;
    for _ in 0..count.unsigned_abs() {
        let next = if forward {
            step_forward_one(tree, root, cur, unit)?
        } else {
            step_backward_one(tree, root, cur, unit)?
        };
        let Some(next) = next else { break };
        cur = next;
        moved += 1;
    }
    if moved == 0 {
        return Ok((None, 0));
    }
    let state = match cur {
        UnitPos::Emb(c, off) => State::Mixed {
            root: root.id(),
            start: DocEndpoint::Embedded { child: c.id(), offset: off },
            end: DocEndpoint::Embedded {
                child: c.id(),
                offset: if degenerate || off == 1 { off } else { 1 },
            },
            empty_runs,
        },
        UnitPos::Text(pos) => finish_run_move(pos, unit, degenerate)?,
    };
    Ok((Some(state), signed_moved(moved, count)))
}

/// Returns the `is_textless_embedded` node immediately following `pos` when `pos` sits at the end
/// of a `TextRun` (used to expand collapsed end-of-text ranges onto a trailing embedded control).
/// Handles non-character `move_runs_unit` inside a `Document` / `RootWebArea`, returning `None`
/// only when `TextUnit_Document` has no leading/trailing embedded control in the move direction.
pub(super) fn move_runs_non_char<'a>(
    tree: &'a A11yTree,
    root: NodeRef<'a>,
    start: TextPosition<'a>,
    unit: TextUnit,
    count: i32,
    degenerate: bool,
) -> ComResult<Option<(Option<State>, i32)>> {
    if unit != TextUnit_Document {
        return step_doc_unit(tree, root, UnitPos::Text(start), unit, count, degenerate, false).map(Some);
    }
    if count > 0 && has_trailing_embedded(tree, &root) {
        return Ok(Some((
            Some(State::Mixed { root: root.id(), start: DocEndpoint::DocEnd, end: DocEndpoint::DocEnd, empty_runs: false }),
            1,
        )));
    }
    if count < 0 && first_leading_embedded(tree, &root).is_some() {
        return Ok(Some((
            Some(State::Mixed { root: root.id(), start: DocEndpoint::DocStart, end: DocEndpoint::DocStart, empty_runs: false }),
            -1,
        )));
    }
    Ok(None)
}

pub(super) fn embedded_immediately_after(
    tree: &A11yTree,
    root: &NodeRef<'_>,
    pos: TextPosition<'_>,
) -> Option<NodeId> {
    if !is_document(root) {
        return None;
    }
    let run = pos.inner.node;
    if run.id() == root.id()
        || run.role() != Role::TextRun
        || pos.inner.character_index < run.data().character_lengths().len()
    {
        return None;
    }
    match next_atom(tree, root, run, false) {
        Some(Atom::Emb(c)) => Some(c.id()),
        _ => None,
    }
}

/// Resolves `State::Runs` -> `doc_unit` fallback when a degenerate range sits at the end of a
/// document's last `TextRun` and has a trailing embedded control.
pub(super) fn expand_runs_trailing_embedded(
    tree: &A11yTree,
    root: NodeRef<'_>,
    pos: TextPosition<'_>,
) -> ComResult<Option<State>> {
    if !root.supports_text_ranges() {
        return Err(element_not_available());
    }
    Ok(embedded_immediately_after(tree, &root, pos).map(|child| State::Mixed {
        root: root.id(),
        start: DocEndpoint::Embedded { child, offset: 0 },
        end: DocEndpoint::Embedded { child, offset: 1 },
        empty_runs: false,
    }))
}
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

use crate::text::TextPosition;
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

fn as_text_ep(pos: TextPosition<'_>) -> DocEndpoint {
    DocEndpoint::Text(pos.to_degenerate_range().downgrade())
}

fn finish_run_move(pos: TextPosition<'_>, unit: TextUnit, degenerate: bool) -> ComResult<State> {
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
            let root_node = resolve_root(tree, *root, *empty_runs)?;
            super::embedded::resolve_ep(tree, root_node, start)?;
            super::embedded::resolve_ep(tree, root_node, end)?;
            Ok((*root, start.clone(), end.clone(), *empty_runs))
        }
        State::Long { .. } => Err(invalid_arg()),
    }
}

fn move_single_embedded_char(
    tree: &A11yTree,
    root_node: NodeRef<'_>,
    mut child: NodeId,
    mut off: u8,
    degenerate: bool,
    count: i32,
) -> ComResult<(Option<State>, i32)> {
    let root = root_node.id();
    let forward = count > 0;
    let total = count.unsigned_abs();
    let mut moved = 0i32;
    let mut step = 0u32;
    while step < total {
        let rem = (total - step).min(i32::MAX as u32) as i32;
        let child_node = resolve_child(tree, root, child)?;
        let anchor = anchor_range(root_node, &child_node)?.start();
        if forward {
            if let Some(next_c) = adjacent_same_anchor_embedded(tree, &root_node, child_node, true)
            {
                child = next_c;
                off = 0;
                moved = moved.saturating_add(1);
                step += 1;
                continue;
            }
            if !anchor.is_document_end() {
                let (pos, extra) = move_position(anchor, TextUnit_Character, false, rem - 1)?;
                return Ok((
                    Some(finish_run_move(pos, TextUnit_Character, degenerate)?),
                    moved.saturating_add(1).saturating_add(extra),
                ));
            }
            if off == 0 && degenerate {
                off = 1;
                moved = moved.saturating_add(1);
            }
            break;
        }
        if off == 1 {
            off = 0;
            moved = moved.saturating_sub(1);
            step += 1;
            continue;
        }
        if let Some(prev_c) = adjacent_same_anchor_embedded(tree, &root_node, child_node, false) {
            child = prev_c;
            off = 0;
            moved = moved.saturating_sub(1);
            step += 1;
            continue;
        }
        let (pos, extra) = move_position(anchor, TextUnit_Character, false, -rem)?;
        if extra != 0 {
            return Ok((
                Some(finish_run_move(pos, TextUnit_Character, degenerate)?),
                moved.saturating_add(extra),
            ));
        }
        break;
    }
    if moved == 0 {
        return Ok((None, 0));
    }
    let end_off = if degenerate || off == 1 { off } else { 1 };
    Ok((
        Some(State::Mixed {
            root,
            start: DocEndpoint::Embedded { child, offset: off },
            end: DocEndpoint::Embedded {
                child,
                offset: end_off,
            },
            empty_runs: false,
        }),
        moved,
    ))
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
        ResolvedEp::DocEnd(_) => last_preorder(*root),
        ResolvedEp::Embedded { child, offset: 0, .. } => {
            return adjacent_same_anchor_embedded(tree, root, *child, false);
        }
        ResolvedEp::Embedded { child, .. } => return Some(child.id()),
        ResolvedEp::Text(p) => {
            let n = p.inner.node;
            if n.id() == root_id || n.role() != Role::TextRun || p.inner.character_index != 0 {
                return None;
            }
            prev_preorder(tree, root_id, n)
        }
    };
    while let Some(node) = cur {
        if node.role() == Role::TextRun && !node.data().character_lengths().is_empty() { return None; }
        if is_textless_embedded(root, &node) { return Some(node.id()); }
        cur = prev_preorder(tree, root_id, node);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn move_from_embedded(
    tree: &A11yTree,
    root_node: NodeRef<'_>,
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
        return move_single_embedded_char(tree, root_node, child, s, degenerate, count);
    }
    if count > 0 {
        if s == 0 && !anchor.is_document_end() {
            let (pos, extra) = move_position(anchor, unit, false, count - 1)?;
            return Ok((Some(finish_run_move(pos, unit, degenerate)?), 1i32.saturating_add(extra)));
        }
        let (pos, moved) = move_position(anchor, unit, false, count)?;
        return Ok((if moved != 0 { Some(finish_run_move(pos, unit, degenerate)?) } else { None }, moved));
    }
    if s == 1 {
        let (pos, extra) = move_position(anchor, unit, false, count + 1)?;
        if extra < 0 {
            return Ok((Some(finish_run_move(pos, unit, degenerate)?), (-1i32).saturating_add(extra)));
        }
        return Ok((
            Some(State::Mixed {
                root,
                start: DocEndpoint::Embedded { child, offset: 0 },
                end: DocEndpoint::Embedded { child, offset: u8::from(!degenerate) },
                empty_runs: false,
            }),
            -1,
        ));
    }
    let (pos, moved) = move_position(anchor, unit, false, count)?;
    Ok((if moved != 0 { Some(finish_run_move(pos, unit, degenerate)?) } else { None }, moved))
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
            let root_node = resolve_root(tree, root, empty_runs)?;
            if let Some((child, _, _)) = single_embedded(&start, &end) {
                resolve_child(tree, root, child)?;
                *state = State::Mixed {
                    root,
                    start: DocEndpoint::Embedded { child, offset: 0 },
                    end: DocEndpoint::Embedded { child, offset: 1 },
                    empty_runs: false,
                };
                return Ok(());
            }
            if empty_runs {
                return Ok(());
            }
            let rs = resolve_ep(tree, root_node, &start)?;
            if let Some(child) = embedded_after_ep(tree, &root_node, &rs) {
                *state = State::Mixed {
                    root,
                    start: DocEndpoint::Embedded { child, offset: 0 },
                    end: DocEndpoint::Embedded { child, offset: 1 },
                    empty_runs: false,
                };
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
            let root_node = resolve_root(tree, root, empty_runs)?;
            if count == 0 {
                return Ok(0);
            }
            if let Some((child, s, e)) = single_embedded(&start, &end) {
                let (next, moved) =
                    move_from_embedded(tree, root_node, child, s, s == e, unit, count, empty_runs)?;
                if let Some(st) = next { *state = st; }
                return Ok(moved);
            }
            if empty_runs {
                return Ok(0);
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
                mut start,
                mut end,
                empty_runs,
            } = state.clone()
            else {
                return Err(invalid_arg());
            };
            let root_node = resolve_root(tree, root, empty_runs)?;
            let to_end = match ep {
                TextPatternRangeEndpoint_Start => false,
                TextPatternRangeEndpoint_End => true,
                _ => return Err(invalid_arg()),
            };
            if count == 0 {
                return Ok(0);
            }
            if let Some((child, s, e)) = single_embedded(&start, &end) {
                let child_node = resolve_child(tree, root, child)?;
                let anchor = anchor_range(root_node, &child_node)?;
                let cur = if to_end { e } else { s };
                if count > 0 && cur == 0 {
                    let (pos, extra) = move_position(anchor.start(), unit, to_end, count - 1)?;
                    let next = if extra > 0 {
                        as_text_ep(pos)
                    } else {
                        DocEndpoint::Embedded { child, offset: 1 }
                    };
                    if to_end {
                        end = next;
                    } else {
                        start = next.clone();
                        if cmp_endpoints(tree, root_node, &start, &end)? == Ordering::Greater {
                            end = next;
                        }
                    }
                    *state = normalize_state(tree, root, start, end, false)?;
                    return Ok(1i32.saturating_add(extra));
                }
                if count < 0 && cur == 1 {
                    let (pos, extra) = move_position(anchor.start(), unit, to_end, count + 1)?;
                    let next = if extra < 0 {
                        as_text_ep(pos)
                    } else {
                        DocEndpoint::Embedded { child, offset: 0 }
                    };
                    if to_end {
                        end = next.clone();
                        if cmp_endpoints(tree, root_node, &start, &end)? == Ordering::Greater {
                            start = next;
                        }
                    } else {
                        start = next;
                    }
                    *state = normalize_state(tree, root, start, end, false)?;
                    return Ok((-1i32).saturating_add(extra));
                }
            }
            if empty_runs {
                return Ok(0);
            }
            let (rs, re) = (resolve_ep(tree, root_node, &start)?, resolve_ep(tree, root_node, &end)?);
            let cur_res = if to_end { &re } else { &rs };
            let (mut moved, mut next_ep, mut last_emb, mut rem) = (0i32, None, None::<NodeId>, count);
            if rem > 0 {
                while rem > 0 {
                    let cand = match last_emb {
                        None => embedded_after_ep(tree, &root_node, cur_res),
                        Some(cid) => adjacent_same_anchor_embedded(tree, &root_node, resolve_child(tree, root, cid)?, true),
                    };
                    let Some(cid) = cand else { break };
                    last_emb = Some(cid);
                    next_ep = Some(DocEndpoint::Embedded { child: cid, offset: 1 });
                    moved = moved.saturating_add(1);
                    rem -= 1;
                    if unit != TextUnit_Character { break; }
                }
                if rem > 0 {
                    let base = match last_emb {
                        Some(cid) => anchor_range(root_node, &resolve_child(tree, root, cid)?)?.start(),
                        None => resolved_pos(cur_res),
                    };
                    let (pos, extra) = move_position(base, unit, to_end, rem)?;
                    if extra > 0 {
                        next_ep = Some(as_text_ep(pos));
                        moved = moved.saturating_add(extra);
                    }
                }
            } else {
                while rem < 0 {
                    let cand = match last_emb {
                        None => embedded_before_ep(tree, &root_node, cur_res),
                        Some(cid) => adjacent_same_anchor_embedded(tree, &root_node, resolve_child(tree, root, cid)?, false),
                    };
                    let Some(cid) = cand else { break };
                    last_emb = Some(cid);
                    next_ep = Some(DocEndpoint::Embedded { child: cid, offset: 0 });
                    moved = moved.saturating_sub(1);
                    rem += 1;
                    if unit != TextUnit_Character { break; }
                }
                if rem < 0 {
                    let base = match last_emb {
                        Some(cid) => anchor_range(root_node, &resolve_child(tree, root, cid)?)?.start(),
                        None => resolved_pos(cur_res),
                    };
                    let (pos, extra) = move_position(base, unit, to_end, rem)?;
                    if extra < 0 {
                        next_ep = Some(as_text_ep(pos));
                        moved = moved.saturating_add(extra);
                    }
                }
            }
            if let Some(next) = next_ep {
                if to_end {
                    end = next.clone();
                    if cmp_endpoints(tree, root_node, &start, &end)? == Ordering::Greater { start = next; }
                } else {
                    start = next.clone();
                    if cmp_endpoints(tree, root_node, &start, &end)? == Ordering::Greater { end = next; }
                }
                *state = normalize_state(tree, root, start, end, empty_runs)?;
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
            let root_node = resolve_root(&tree, root, empty_runs)?;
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

//! Text-unit movement and endpoint conversion helpers for [`super::text::PlatformRange`].

#![allow(non_upper_case_globals)]

use core::cmp::Ordering;
use core::ptr;
use std::sync::Arc;

use rune_core::com::{ComPtr, ComResult, IUnknown};
use rune_win32::Win32::{System::Com::SAFEARRAY, UI::Accessibility::*};
use rune_win32::core::BOOL;

use crate::long_text::{Unit, long_text};
use crate::text::{TextPosition as Position, TextRange as Range, WeakRange};
use crate::{A11yTree, NodeId, NodeRef, Role};

use super::com::ITextRangeProvider;
use super::context::Context;
use super::text::PlatformRange;
use super::util::{element_not_available, invalid_arg};

/// Range backing either published `Role::TextRun` nodes or a long text field's value.
#[derive(Clone, PartialEq)]
pub(crate) enum State {
    Runs(WeakRange),
    Long { node: NodeId, start: usize, end: usize },
    Mixed { root: NodeId, start: super::embedded::DocEndpoint, end: super::embedded::DocEndpoint, empty_runs: bool },
}

pub(crate) fn runs(state: &State) -> ComResult<&WeakRange> {
    match state {
        State::Runs(range) => Ok(range),
        State::Long { .. } | State::Mixed { .. } => Err(invalid_arg()),
    }
}

/// Moves one end of a long field's range, taking the other along if they would cross.
pub(crate) fn set_long_endpoint(
    start: &mut usize,
    end: &mut usize,
    endpoint: TextPatternRangeEndpoint,
    at: usize,
) {
    if endpoint == TextPatternRangeEndpoint_Start {
        *start = at;
        *end = (*end).max(at);
    } else {
        *end = at;
        *start = (*start).min(at);
    }
}

pub(crate) fn long_unit(unit: TextUnit) -> ComResult<Unit> {
    match unit {
        TextUnit_Character => Ok(Unit::Character),
        TextUnit_Word => Ok(Unit::Word),
        TextUnit_Line => Ok(Unit::Line),
        TextUnit_Paragraph => Ok(Unit::Paragraph),
        TextUnit_Format | TextUnit_Page | TextUnit_Document => Ok(Unit::Document),
        _ => Err(invalid_arg()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LongNav {
    Base(Unit),
    Page,
    Format,
}

fn long_nav(unit: TextUnit) -> ComResult<LongNav> {
    match unit {
        TextUnit_Page => Ok(LongNav::Page),
        TextUnit_Format => Ok(LongNav::Format),
        _ => long_unit(unit).map(LongNav::Base),
    }
}

fn long_page_size(node: &NodeRef<'_>, state: &crate::long_text::DrawnState<'_>) -> usize {
    let lh = state
        .lines
        .iter()
        .find_map(|d| (d.start < d.end).then(|| crate::text::positive_finite_height(&d.node)).flatten())
        .or_else(|| state.lines.iter().find_map(|d| crate::text::positive_finite_height(&d.node)));
    crate::text::page_lines_from_bounds(node, lh)
}

fn long_special_start(
    text: crate::long_text::Text<'_>,
    node: &NodeRef<'_>,
    state: &crate::long_text::DrawnState<'_>,
    is_page: bool,
    at: usize,
) -> usize {
    let at = text.clamp(at);
    if is_page {
        return crate::long_text::page_start_at(text, state, at, long_page_size(node, state));
    }
    if text.is_empty() {
        0
    } else {
        crate::long_text::format_run_at(&state.lines, text.len(), at.min(text.len() - 1), node).0
    }
}

fn long_special_next(
    text: crate::long_text::Text<'_>,
    node: &NodeRef<'_>,
    state: &crate::long_text::DrawnState<'_>,
    is_page: bool,
    at: usize,
) -> usize {
    let at = text.clamp(at);
    if is_page {
        return crate::long_text::page_next_at(text, state, at, long_page_size(node, state));
    }
    if at >= text.len() {
        text.len()
    } else {
        crate::long_text::format_run_at(&state.lines, text.len(), at, node).1
    }
}

fn long_special_step(
    text: crate::long_text::Text<'_>,
    node: &NodeRef<'_>,
    state: &crate::long_text::DrawnState<'_>,
    is_page: bool,
    at: usize,
    count: i32,
) -> (usize, i32) {
    let mut cur = text.clamp(at);
    if count == 0 {
        return (cur, 0);
    }
    let page = if is_page { long_page_size(node, state) } else { 1 };
    let forward = count > 0;
    let mut moved = 0i32;
    for _ in 0..count.unsigned_abs() {
        let next = if is_page {
            if forward {
                crate::long_text::page_next_at(text, state, cur, page)
            } else {
                crate::long_text::page_prev_at(text, state, cur, page)
            }
        } else if forward {
            if cur >= text.len() { text.len() } else { crate::long_text::format_run_at(&state.lines, text.len(), cur, node).1 }
        } else if cur == 0 {
            0
        } else {
            let (s, _) = crate::long_text::format_run_at(&state.lines, text.len(), cur, node);
            if s < cur { s } else { crate::long_text::format_run_at(&state.lines, text.len(), cur - 1, node).0 }
        };
        if next == cur {
            break;
        }
        cur = next;
        moved = moved.saturating_add(1);
    }
    (cur, if forward { moved } else { -moved })
}

pub(crate) fn upgrade_range_checked<'a>(
    weak: &WeakRange,
    tree: &'a A11yTree,
) -> ComResult<(Range<'a>, bool)> {
    match weak.upgrade(tree) {
        Some(range) => Ok((range, false)),
        None => weak
            .reanchor_document(tree)
            .map(|range| (range, true))
            .ok_or_else(element_not_available),
    }
}

pub(crate) fn upgrade_range<'a>(weak: &WeakRange, tree: &'a A11yTree) -> ComResult<Range<'a>> {
    upgrade_range_checked(weak, tree).map(|(range, _)| range)
}

pub(crate) fn upgrade_range_node<'a>(
    weak: &WeakRange,
    tree: &'a A11yTree,
) -> ComResult<NodeRef<'a>> {
    weak.upgrade_node(tree).ok_or_else(element_not_available)
}

pub(crate) fn long_endpoint(
    start: usize,
    end: usize,
    endpoint: TextPatternRangeEndpoint,
) -> ComResult<usize> {
    match endpoint {
        TextPatternRangeEndpoint_Start => Ok(start),
        TextPatternRangeEndpoint_End => Ok(end),
        _ => Err(invalid_arg()),
    }
}

fn clamp_long_endpoints(
    tree: &A11yTree,
    node_id: NodeId,
    start: usize,
    end: usize,
) -> ComResult<(usize, usize)> {
    let node = tree.node_by_id(node_id).ok_or_else(element_not_available)?;
    let (text, _) = long_text(&node).ok_or_else(element_not_available)?;
    let s = text.clamp(start);
    let e = text.clamp(end).max(s);
    Ok((s, e))
}

pub(crate) fn validate_live_range(tree: &A11yTree, state: &State) -> ComResult<()> {
    match state {
        State::Long { node, start, end } => clamp_long_endpoints(tree, *node, *start, *end).map(|_| ()),
        State::Runs(weak) => upgrade_range(weak, tree).map(|_| ()),
        State::Mixed { root, start, end, empty_runs } => super::embedded::validate_mixed(tree, *root, start, end, *empty_runs),
    }
}

pub(crate) fn validate_live_in_context(ctx: &Context, range: &PlatformRange) -> ComResult<()> {
    let tree = ctx.read_tree();
    validate_live_range(&tree, &range.read_state().clone())
}

/// Clones each range state under a single short-lived read lock so two locks are never nested
/// and self-comparison acquires the lock only once even with a writer queued.
pub(crate) fn snapshot_states(a: &PlatformRange, b: &PlatformRange) -> (State, State) {
    let first = a.read_state().clone();
    let second = if ptr::eq(a, b) { first.clone() } else { b.read_state().clone() };
    (first, second)
}

pub(crate) fn position_from_endpoint<'a>(
    range: &Range<'a>,
    endpoint: TextPatternRangeEndpoint,
) -> ComResult<Position<'a>> {
    match endpoint {
        TextPatternRangeEndpoint_Start => Ok(range.start()),
        TextPatternRangeEndpoint_End => Ok(range.end()),
        _ => Err(invalid_arg()),
    }
}

pub(crate) fn back_to_unit_start(start: Position<'_>, unit: TextUnit) -> ComResult<Position<'_>> {
    match unit {
        TextUnit_Character => {
            debug_assert!(!start.is_document_end());
            Ok(start)
        }
        TextUnit_Format => Ok(if start.is_format_start() {
            start
        } else {
            start.backward_to_format_start()
        }),
        TextUnit_Word => Ok(if start.is_word_start() {
            start
        } else {
            start.backward_to_word_start()
        }),
        TextUnit_Line => Ok(if start.is_line_start() {
            start
        } else {
            start.backward_to_line_start()
        }),
        TextUnit_Paragraph => Ok(if start.is_paragraph_start() {
            start
        } else {
            start.backward_to_paragraph_start()
        }),
        TextUnit_Page => Ok(if start.is_page_start() {
            start
        } else {
            start.backward_to_page_start()
        }),
        TextUnit_Document => Ok(if start.is_document_start() {
            start
        } else {
            start.document_start()
        }),
        _ => Err(invalid_arg()),
    }
}

pub(super) fn move_forward_to_start(pos: Position<'_>, unit: TextUnit) -> ComResult<Position<'_>> {
    match unit {
        TextUnit_Character => Ok(pos.forward_to_character_start()),
        TextUnit_Format => Ok(pos.forward_to_format_start()),
        TextUnit_Word => Ok(pos.forward_to_word_start()),
        TextUnit_Line => Ok(pos.forward_to_line_start()),
        TextUnit_Paragraph => Ok(pos.forward_to_paragraph_start()),
        TextUnit_Page => Ok(pos.forward_to_page_start()),
        TextUnit_Document => Ok(pos.document_end()),
        _ => Err(invalid_arg()),
    }
}

pub(crate) fn move_forward_to_end(pos: Position<'_>, unit: TextUnit) -> ComResult<Position<'_>> {
    match unit {
        TextUnit_Character => Ok(pos.forward_to_character_end()),
        TextUnit_Format => Ok(pos.forward_to_format_end()),
        TextUnit_Word => Ok(pos.forward_to_word_end()),
        TextUnit_Line => Ok(pos.forward_to_line_end()),
        TextUnit_Paragraph => Ok(pos.forward_to_paragraph_end()),
        TextUnit_Page => Ok(pos.forward_to_page_end()),
        TextUnit_Document => Ok(pos.document_end()),
        _ => Err(invalid_arg()),
    }
}

pub(super) fn move_backward(pos: Position<'_>, unit: TextUnit) -> ComResult<Position<'_>> {
    match unit {
        TextUnit_Character => Ok(pos.backward_to_character_start()),
        TextUnit_Format => Ok(pos.backward_to_format_start()),
        TextUnit_Word => Ok(pos.backward_to_word_start()),
        TextUnit_Line => Ok(pos.backward_to_line_start()),
        TextUnit_Paragraph => Ok(pos.backward_to_paragraph_start()),
        TextUnit_Page => Ok(pos.backward_to_page_start()),
        TextUnit_Document => Ok(pos.document_start()),
        _ => Err(invalid_arg()),
    }
}

pub(crate) fn move_position(
    mut pos: Position<'_>,
    unit: TextUnit,
    to_end: bool,
    count: i32,
) -> ComResult<(Position<'_>, i32)> {
    let forward = count > 0;
    let count = count.unsigned_abs();
    let mut moved = 0i32;
    for _ in 0..count {
        let at_end = if forward {
            pos.is_document_end()
        } else {
            pos.is_document_start()
        };
        if at_end {
            break;
        }
        pos = if forward {
            if to_end {
                move_forward_to_end(pos, unit)
            } else {
                move_forward_to_start(pos, unit)
            }
        } else {
            move_backward(pos, unit)
        }?;
        moved = moved.saturating_add(1);
    }
    if !forward {
        moved = -moved;
    }
    Ok((pos, moved))
}

pub(crate) fn uia_catch<T>(f: impl FnOnce() -> ComResult<T>) -> ComResult<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(element_not_available()))
}

impl super::node::PlatformNode {
    fn resolve_with_context_for_text_pattern<F, T>(&self, f: F) -> ComResult<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &std::sync::Arc<super::context::Context>) -> ComResult<T>,
    {
        self.with_tree_and_context(|tree, context| {
            context.mark_tree_traversed();
            let node = self.node(tree)?;
            if node.supports_text_ranges() {
                f(node, context)
            } else {
                Err(element_not_available())
            }
        })
    }

    fn resolve_for_text_pattern<F, T>(&self, f: F) -> ComResult<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> ComResult<T>,
    {
        self.resolve_with_context_for_text_pattern(|node, _| f(node))
    }

    fn long_range(
        &self,
        f: impl FnOnce(crate::long_text::Text<'_>, &crate::TextSelection) -> (usize, usize),
    ) -> ComResult<Option<ComPtr<ITextRangeProvider>>> {
        self.resolve_with_context(|node, context| {
            context.mark_tree_traversed();
            Ok(crate::long_text::long_text(&node).map(|(text, selection)| {
                let (a, b) = f(text, selection);
                let (a, b) = (text.clamp(a.min(b)), text.clamp(a.max(b)));
                super::text::PlatformRange::new_long(&self.context, node.id(), a, b).into_com()
            }))
        })
    }

    pub(crate) fn text_get_selection(&self) -> ComResult<*mut SAFEARRAY> {
        if let Some(range) =
            self.long_range(|_, s| (s.anchor.character_index, s.focus.character_index))?
        {
            // SAFETY: `ITextRangeProviderVtbl` embeds `IUnknownVtbl` at offset 0.
            let unk: ComPtr<IUnknown> = unsafe { range.upcast() };
            return super::util::safe_array_from_com_slice(&[unk]);
        }
        self.resolve_for_text_pattern(|node| {
            if let Some(range) = node.text_selection() {
                let platform_range = super::text::PlatformRange::new(&self.context, range).into_com();
                // SAFETY: `ITextRangeProviderVtbl` embeds `IUnknownVtbl` at offset 0.
                let iunknown: ComPtr<IUnknown> = unsafe { platform_range.upcast() };
                super::util::safe_array_from_com_slice(&[iunknown])
            } else {
                Ok(std::ptr::null_mut())
            }
        })
    }

    pub(crate) fn text_range_from_point(
        &self,
        point: &UiaPoint,
    ) -> ComResult<ComPtr<ITextRangeProvider>> {
        if !point.x.is_finite() || !point.y.is_finite() {
            return Err(invalid_arg());
        }
        let hit = uia_catch(|| {
            self.resolve_with_context(|node, context| {
                context.mark_tree_traversed();
                let Some((text, s)) = long_text(&node) else {
                    return Ok(None);
                };
                let client_top_left = context.client_top_left()?;
                let pt = node.transform().inverse()
                    * crate::Point::new(point.x - client_top_left.x, point.y - client_top_left.y);
                if !pt.x.is_finite() || !pt.y.is_finite() {
                    return Err(invalid_arg());
                }
                let at = crate::long_text::byte_at_point(&node, text, pt, false)
                    .unwrap_or_else(|| text.clamp(s.focus.character_index));
                Ok(Some(PlatformRange::new_long(&self.context, node.id(), at, at).into_com()))
            })
        })?;
        if let Some(range) = hit {
            return Ok(range);
        }
        self.resolve_with_context_for_text_pattern(|node, context| {
            let client_top_left = context.client_top_left()?;
            let pt = node.transform().inverse()
                * crate::Point::new(point.x - client_top_left.x, point.y - client_top_left.y);
            if !pt.x.is_finite() || !pt.y.is_finite() {
                return Err(invalid_arg());
            }
            let pos = node.text_position_at_point(pt);
            Ok(PlatformRange::new(&self.context, pos.to_degenerate_range()).into_com())
        })
    }

    pub(crate) fn text_document_range(&self) -> ComResult<ComPtr<ITextRangeProvider>> {
        if let Some(range) = self.long_range(|text, _| (0, text.len()))? {
            return Ok(range);
        }
        self.with_tree_and_context(|tree, context| {
            context.mark_tree_traversed();
            let node = self.node(tree)?;
            if !node.supports_text_ranges() { return Err(element_not_available()); }
            Ok(PlatformRange::new_state(&self.context, super::embedded::document_range_state(tree, node)).into_com())
        })
    }

    pub(crate) fn text_supported_selection(&self) -> ComResult<SupportedTextSelection> {
        if self.long_range(|_, _| (0, 0))?.is_some() {
            return Ok(SupportedTextSelection_Single);
        }
        self.resolve_for_text_pattern(|node| {
            if node.has_text_selection() || matches!(node.role(), Role::Document | Role::RootWebArea) {
                Ok(SupportedTextSelection_Single)
            } else {
                Ok(SupportedTextSelection_None)
            }
        })
    }

    /// # Safety
    /// If `is_active` is non-null, it must be properly aligned and valid for writes of `BOOL`.
    pub(crate) unsafe fn text_get_caret_range(
        &self,
        is_active: *mut BOOL,
    ) -> ComResult<ComPtr<ITextRangeProvider>> {
        uia_catch(|| {
            let long_caret = self.resolve_with_context(|node, context| {
                context.mark_tree_traversed();
                Ok(crate::long_text::long_text(&node).map(|(text, s)| {
                    if !is_active.is_null() {
                        // SAFETY: COM caller provides a valid writable `BOOL` out-pointer.
                        unsafe { *is_active = i32::from(node.is_focused()) };
                    }
                    let at = text.clamp(s.focus.character_index);
                    super::text::PlatformRange::new_long(&self.context, node.id(), at, at).into_com()
                }))
            })?;
            if let Some(range) = long_caret {
                return Ok(range);
            }
            self.resolve_for_text_pattern(|node| {
                if !is_active.is_null() {
                    // SAFETY: COM caller provides a valid writable `BOOL` out-pointer.
                    unsafe { *is_active = i32::from(node.is_focused()) };
                }
                let pos = node
                    .text_selection_focus()
                    .unwrap_or_else(|| node.document_start());
                Ok(
                    super::text::PlatformRange::new(&self.context, pos.to_degenerate_range())
                        .into_com(),
                )
            })
        })
    }
}
impl PlatformRange {
    pub(super) fn compare(&self, other: &PlatformRange) -> ComResult<bool> {
        uia_catch(|| {
            let mine_ctx = self.upgrade_context()?;
            let their_ctx = if ptr::eq(self, other) {
                Arc::clone(&mine_ctx)
            } else {
                other.upgrade_context()?
            };
            if !Arc::ptr_eq(&mine_ctx, &their_ctx) {
                validate_live_in_context(&mine_ctx, self)?;
                validate_live_in_context(&their_ctx, other)?;
                return Ok(false);
            }
            let tree = mine_ctx.read_tree();
            let (mine, theirs) = snapshot_states(self, other);
            if ptr::eq(self, other) {
                validate_live_range(&tree, &mine)?;
                return Ok(true);
            }
            if matches!((&mine, &theirs), (State::Mixed { .. }, _) | (_, State::Mixed { .. })) {
                return super::embedded::compare_states(&tree, &mine, &theirs);
            }
            match (&mine, &theirs) {
                (
                    State::Long { node: n1, start: s1, end: e1 },
                    State::Long { node: n2, start: s2, end: e2 },
                ) => {
                    let (s1, e1) = clamp_long_endpoints(&tree, *n1, *s1, *e1)?;
                    let (s2, e2) = clamp_long_endpoints(&tree, *n2, *s2, *e2)?;
                    Ok(*n1 == *n2 && s1 == s2 && e1 == e2)
                }
                (State::Runs(r1), State::Runs(r2)) => {
                    let r1 = upgrade_range(r1, &tree)?;
                    let r2 = upgrade_range(r2, &tree)?;
                    if r1.node().id() != r2.node().id() {
                        return Ok(false);
                    }
                    Ok(super::embedded::cmp_run_positions(&tree, *r1.node(), r1.start(), r2.start()) == Some(Ordering::Equal)
                        && super::embedded::cmp_run_positions(&tree, *r1.node(), r1.end(), r2.end()) == Some(Ordering::Equal))
                }
                _ => {
                    validate_live_range(&tree, &mine)?;
                    validate_live_range(&tree, &theirs)?;
                    Ok(false)
                }
            }
        })
    }

    pub(super) fn compare_endpoints(
        &self,
        endpoint: TextPatternRangeEndpoint,
        other: &PlatformRange,
        other_endpoint: TextPatternRangeEndpoint,
    ) -> ComResult<i32> {
        uia_catch(|| {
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
            let (mine, theirs) = snapshot_states(self, other);
            if matches!((&mine, &theirs), (State::Mixed { .. }, _) | (_, State::Mixed { .. })) {
                return super::embedded::compare_endpoints(&tree, &mine, endpoint, &theirs, other_endpoint);
            }
            match (&mine, &theirs) {
                (
                    State::Long { node: n1, start: s1, end: e1 },
                    State::Long { node: n2, start: s2, end: e2 },
                ) => {
                    let (s1, e1) = clamp_long_endpoints(&tree, *n1, *s1, *e1)?;
                    let (s2, e2) = if ptr::eq(self, other) {
                        (s1, e1)
                    } else {
                        clamp_long_endpoints(&tree, *n2, *s2, *e2)?
                    };
                    if n1 != n2 {
                        return Err(invalid_arg());
                    }
                    let a = long_endpoint(s1, e1, endpoint)?;
                    let b = long_endpoint(s2, e2, other_endpoint)?;
                    Ok(a.cmp(&b) as i32)
                }
                (State::Runs(r1), State::Runs(r2)) => {
                    let range = upgrade_range(r1, &tree)?;
                    let other_range = if ptr::eq(self, other) {
                        range
                    } else {
                        let other_range = upgrade_range(r2, &tree)?;
                        if range.node().id() != other_range.node().id() {
                            return Err(invalid_arg());
                        }
                        other_range
                    };
                    let pos = position_from_endpoint(&range, endpoint)?;
                    let other_pos = position_from_endpoint(&other_range, other_endpoint)?;
                    let result = super::embedded::cmp_run_positions(&tree, *range.node(), pos, other_pos).ok_or_else(invalid_arg)?;
                    Ok(result as i32)
                }
                _ => {
                    validate_live_range(&tree, &mine)?;
                    validate_live_range(&tree, &theirs)?;
                    Err(invalid_arg())
                }
            }
        })
    }

    pub(super) fn expand_to_enclosing_unit(&self, unit: TextUnit) -> ComResult<()> {
        if let Some(res) = self.mixed_expand(unit) { return res; }
        if self.is_long() {
            return self.long_write(|text, node, _, start, end| {
                match long_nav(unit)? {
                    LongNav::Base(unit) => {
                        if unit == Unit::Character && *start == text.len() {
                            return Ok(());
                        }
                        if unit == Unit::Line {
                            let state = crate::long_text::drawn_state(&node, text);
                            *start = text.start_of_in(*start, unit, &state);
                            *end = if *start == text.len() { *start } else { text.next_in(*start, unit, &state.lines) };
                        } else {
                            *start = text.start_of(*start, unit);
                            *end = if *start == text.len() { *start } else { text.next(*start, unit) };
                        }
                    }
                    LongNav::Page | LongNav::Format => {
                        let is_page = unit == TextUnit_Page;
                        let mut state = crate::long_text::drawn_state(&node, text);
                        if is_page && start != end {
                            state.upstream_caret = false;
                        }
                        *start = long_special_start(text, &node, &state, is_page, *start);
                        *end = long_special_next(text, &node, &state, is_page, *start);
                    }
                }
                Ok(())
            });
        }
        if unit == TextUnit_Document {
            return self.with_tree(|tree| {
                let mut state = self.write_state();
                let node = upgrade_range_node(runs(&state)?, tree)?;
                *state = super::embedded::document_range_state(tree, node);
                Ok(())
            });
        }
        self.with_tree(|tree| {
            let mut state = self.write_state();
            let (mut range, _) = upgrade_range_checked(runs(&state)?, tree)?;
            let start = range.start();
            if unit == TextUnit_Character && start.is_document_end() {
                *state = State::Runs(range.downgrade());
                return Ok(());
            }
            if range.is_degenerate()
                && start.is_document_end()
                && let Some(st) = super::embedded_unit::expand_runs_trailing_embedded(tree, *range.node(), start)?
            {
                *state = st;
                return Ok(());
            }
            let start = back_to_unit_start(start, unit)?;
            range.set_start(start);
            if !start.is_document_end() {
                let end = move_forward_to_end(start, unit)?;
                range.set_end(end);
            }
            *state = State::Runs(range.downgrade());
            Ok(())
        })
    }

    pub(super) fn move_unit(&self, unit: TextUnit, count: i32) -> ComResult<i32> {
        if let Some(res) = self.mixed_move(unit, count) { return res; }
        if self.is_long() {
            return self.long_write(|text, node, _, start, end| {
                let degenerate = start == end;
                match long_nav(unit)? {
                    LongNav::Base(unit) => {
                        let state = (unit == Unit::Line).then(|| crate::long_text::drawn_state(&node, text));
                        let drawn = state.as_ref().map_or(&[][..], |s| s.lines.as_slice());
                        let from = if degenerate {
                            *start
                        } else if let Some(st) = &state {
                            text.start_of_in(*start, unit, st)
                        } else {
                            text.start_of(*start, unit)
                        };
                        let (at, moved) = text.step_in(from, unit, count, drawn);
                        if moved != 0 {
                            *start = at;
                            *end = if degenerate || at == text.len() { at } else { text.next_in(at, unit, drawn) };
                        }
                        Ok(moved)
                    }
                    LongNav::Page => {
                        let mut state = crate::long_text::drawn_state(&node, text);
                        let page = long_page_size(&node, &state);
                        Ok(crate::long_text::move_page_range(text, &mut state, start, end, page, count))
                    }
                    LongNav::Format => {
                        let state = crate::long_text::drawn_state(&node, text);
                        let from = if degenerate { *start } else { long_special_start(text, &node, &state, false, *start) };
                        let (at, moved) = long_special_step(text, &node, &state, false, from, count);
                        if moved != 0 {
                            *start = at;
                            *end = if degenerate || at == text.len() { at } else { long_special_next(text, &node, &state, false, at) };
                        }
                        Ok(moved)
                    }
                }
            });
        }
        self.with_tree(|tree| {
            let mut state = self.write_state();
            let (range, healed) = upgrade_range_checked(runs(&state)?, tree)?;
            let (next, moved) = super::embedded_move::move_runs_unit(tree, range, unit, count)?;
            if let Some(st) = next {
                *state = st;
            } else if healed {
                *state = State::Runs(range.downgrade());
            }
            Ok(moved)
        })
    }

    pub(super) fn move_endpoint_by_unit(
        &self,
        endpoint: TextPatternRangeEndpoint,
        unit: TextUnit,
        count: i32,
    ) -> ComResult<i32> {
        if let Some(res) = self.mixed_move_endpoint(endpoint, unit, count) { return res; }
        if self.is_long() {
            return self.long_write(|text, node, _, start, end| {
                let at = match endpoint {
                    TextPatternRangeEndpoint_Start => *start,
                    TextPatternRangeEndpoint_End => *end,
                    _ => return Err(invalid_arg()),
                };
                let (at, moved) = match long_nav(unit)? {
                    LongNav::Base(unit) => {
                        let drawn = if unit == Unit::Line { crate::long_text::drawn_lines(&node, text) } else { Vec::new() };
                        text.step_in(at, unit, count, &drawn)
                    }
                    LongNav::Page | LongNav::Format => {
                        let state = crate::long_text::drawn_state(&node, text);
                        long_special_step(text, &node, &state, unit == TextUnit_Page, at, count)
                    }
                };
                set_long_endpoint(start, end, endpoint, at);
                Ok(moved)
            });
        }
        self.with_tree(|tree| {
            let mut state = self.write_state();
            let (range, healed) = upgrade_range_checked(runs(&state)?, tree)?;
            let (next, moved) = super::embedded_move::move_runs_endpoint(tree, range, endpoint, unit, count)?;
            if let Some(st) = next {
                *state = st;
            } else if healed {
                *state = State::Runs(range.downgrade());
            }
            Ok(moved)
        })
    }
}
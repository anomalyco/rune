// Copyright 2022 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

#![allow(non_upper_case_globals)]

use accesskit::{
    Action, ActionData, ActionRequest, ScrollHint, TextPosition as WeakPosition, TextSelection,
    VerticalOffset,
};
use accesskit_consumer::{
    FullNodeId, NodeRef, TextPosition as Position, TextRange as Range, TextRangePropertyValue,
    Tree, TreeState, WeakTextRange as WeakRange,
};
use std::sync::{Arc, RwLock, Weak};
use windows::{
    Win32::{
        System::{Com::*, Variant::*},
        UI::Accessibility::*,
    },
    core::*,
};

use crate::{
    context::Context,
    long_text::{
        Text, Unit, bounding_boxes, drawn_lines, drawn_state, is_visual_line_end, long_text,
        spelling_in_range,
    },
    util::*,
};

/// A range in published text runs, or (Rune) in a long field's value ([`long_text`]).
#[derive(Clone, PartialEq)]
enum State {
    Runs(WeakRange),
    Long {
        node: FullNodeId,
        start: usize,
        end: usize,
    },
}

fn runs(state: &State) -> Result<&WeakRange> {
    match state {
        State::Runs(range) => Ok(range),
        State::Long { .. } => Err(invalid_arg()),
    }
}

/// Moves one end of a long field's range, taking the other along if they'd cross.
fn set_long_endpoint(start: &mut usize, end: &mut usize, endpoint: TextPatternRangeEndpoint, at: usize) {
    if endpoint == TextPatternRangeEndpoint_Start {
        *start = at;
        *end = (*end).max(at);
    } else {
        *end = at;
        *start = (*start).min(at);
    }
}

fn long_unit(unit: TextUnit) -> Result<Unit> {
    match unit {
        TextUnit_Character => Ok(Unit::Character),
        TextUnit_Word => Ok(Unit::Word),
        TextUnit_Line => Ok(Unit::Line),
        TextUnit_Paragraph => Ok(Unit::Paragraph),
        TextUnit_Format | TextUnit_Page | TextUnit_Document => Ok(Unit::Document),
        _ => Err(invalid_arg()),
    }
}

fn upgrade_range<'a>(weak: &WeakRange, tree_state: &'a TreeState) -> Result<Range<'a>> {
    if let Some(range) = weak.upgrade(tree_state) {
        Ok(range)
    } else {
        Err(element_not_available())
    }
}

fn upgrade_range_node<'a>(weak: &WeakRange, tree_state: &'a TreeState) -> Result<NodeRef<'a>> {
    if let Some(node) = weak.upgrade_node(tree_state) {
        Ok(node)
    } else {
        Err(element_not_available())
    }
}

fn weak_comparable_position_from_endpoint(
    range: &WeakRange,
    endpoint: TextPatternRangeEndpoint,
) -> Result<&(Vec<usize>, usize)> {
    match endpoint {
        TextPatternRangeEndpoint_Start => Ok(range.start_comparable()),
        TextPatternRangeEndpoint_End => Ok(range.end_comparable()),
        _ => Err(invalid_arg()),
    }
}

fn position_from_endpoint<'a>(
    range: &Range<'a>,
    endpoint: TextPatternRangeEndpoint,
) -> Result<Position<'a>> {
    match endpoint {
        TextPatternRangeEndpoint_Start => Ok(range.start()),
        TextPatternRangeEndpoint_End => Ok(range.end()),
        _ => Err(invalid_arg()),
    }
}

fn set_endpoint_position<'a>(
    range: &mut Range<'a>,
    endpoint: TextPatternRangeEndpoint,
    pos: Position<'a>,
) -> Result<()> {
    match endpoint {
        TextPatternRangeEndpoint_Start => {
            range.set_start(pos);
        }
        TextPatternRangeEndpoint_End => {
            range.set_end(pos);
        }
        _ => {
            return Err(invalid_arg());
        }
    }
    Ok(())
}

fn back_to_unit_start(start: Position, unit: TextUnit) -> Result<Position> {
    match unit {
        TextUnit_Character => {
            // If we get here, this position is at the start of a non-degenerate
            // range, so it's always at the start of a character.
            debug_assert!(!start.is_document_end());
            Ok(start)
        }
        TextUnit_Format => {
            if start.is_format_start() {
                Ok(start)
            } else {
                Ok(start.backward_to_format_start())
            }
        }
        TextUnit_Word => {
            if start.is_word_start() {
                Ok(start)
            } else {
                Ok(start.backward_to_word_start())
            }
        }
        TextUnit_Line => {
            if start.is_line_start() {
                Ok(start)
            } else {
                Ok(start.backward_to_line_start())
            }
        }
        TextUnit_Paragraph => {
            if start.is_paragraph_start() {
                Ok(start)
            } else {
                Ok(start.backward_to_paragraph_start())
            }
        }
        TextUnit_Page => {
            if start.is_page_start() {
                Ok(start)
            } else {
                Ok(start.backward_to_page_start())
            }
        }
        TextUnit_Document => {
            if start.is_document_start() {
                Ok(start)
            } else {
                Ok(start.document_start())
            }
        }
        _ => Err(invalid_arg()),
    }
}

fn move_forward_to_start(pos: Position, unit: TextUnit) -> Result<Position> {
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

fn move_forward_to_end(pos: Position, unit: TextUnit) -> Result<Position> {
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

fn move_backward(pos: Position, unit: TextUnit) -> Result<Position> {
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

fn move_position(
    mut pos: Position,
    unit: TextUnit,
    to_end: bool,
    count: i32,
) -> Result<(Position, i32)> {
    let forward = count > 0;
    let count = count.abs();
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
        moved += 1;
    }
    if !forward {
        moved = -moved;
    }
    Ok((pos, moved))
}

#[implement(ITextRangeProvider)]
pub(crate) struct PlatformRange {
    context: Weak<Context>,
    state: RwLock<State>,
}

impl PlatformRange {
    pub(crate) fn new(context: &Weak<Context>, range: Range) -> Self {
        Self {
            context: context.clone(),
            state: RwLock::new(State::Runs(range.downgrade())),
        }
    }

    /// Bytes `start..end` of long field `node`'s value.
    pub(crate) fn new_long(context: &Weak<Context>, node: FullNodeId, start: usize, end: usize) -> Self {
        Self {
            context: context.clone(),
            state: RwLock::new(State::Long { node, start, end }),
        }
    }

    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    fn is_long(&self) -> bool {
        matches!(*self.read_state(), State::Long { .. })
    }

    /// Runs `f` on this long field range's text, node and endpoints, which it may move.
    /// Computes without holding `self.state`'s lock and catches any panic so neither a poisoned
    /// lock nor an unwind can reach UIA's `extern "system"` ABI.
    fn long<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Text, NodeRef, &Arc<Context>, &mut usize, &mut usize) -> Result<T>,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let (node_id, mut start, mut end) = match *self.read_state() {
                State::Long { node, start, end } => (node, start, end),
                State::Runs(_) => return Err(invalid_arg()),
            };
            let node = tree.state().node_by_id(node_id).ok_or_else(element_not_available)?;
            let (text, _) = long_text(&node).ok_or_else(element_not_available)?;
            // The value may have changed since the range was made.
            start = text.clamp(start);
            end = text.clamp(end).max(start);
            let res = f(text, node, &context, &mut start, &mut end)?;
            if let State::Long { start: s, end: e, .. } = &mut *self.write_state() {
                *s = start;
                *e = end;
            }
            Ok(res)
        })
    }

    fn long_endpoints(&self) -> Option<(FullNodeId, usize, usize)> {
        match *self.read_state() {
            State::Long { node, start, end } => Some((node, start, end)),
            State::Runs(_) => None,
        }
    }

    fn long_action(&self, action: Action, data: impl FnOnce(NodeRef, usize, usize) -> Option<ActionData>) -> Result<()> {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let (id, start, end) = self.long_endpoints().ok_or_else(invalid_arg)?;
            let node = tree.state().node_by_id(id).ok_or_else(element_not_available)?;
            let (target_node, target_tree) = node.locate();
            let data = data(node, start, end);
            drop(tree);
            context.do_action(ActionRequest { action, target_tree, target_node, data });
            Ok(())
        })
    }

    fn upgrade_context(&self) -> Result<Arc<Context>> {
        Context::upgrade(&self.context)
    }

    fn with_tree_state_and_context<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&TreeState, &Context) -> Result<T>,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            f(tree.state(), &context)
        })
    }

    fn with_tree_state<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&TreeState) -> Result<T>,
    {
        self.with_tree_state_and_context(|state, _| f(state))
    }

    fn upgrade_node<'a>(&self, tree_state: &'a TreeState) -> Result<NodeRef<'a>> {
        let state = self.read_state();
        upgrade_range_node(runs(&state)?, tree_state)
    }

    fn upgrade_for_read<'a>(&self, tree_state: &'a TreeState) -> Result<Range<'a>> {
        let state = self.read_state();
        upgrade_range(runs(&state)?, tree_state)
    }

    fn read_with_context<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Range, &Context) -> Result<T>,
    {
        self.with_tree_state_and_context(|tree_state, context| {
            let range = self.upgrade_for_read(tree_state)?;
            f(range, context)
        })
    }

    fn read<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Range) -> Result<T>,
    {
        self.read_with_context(|range, _| f(range))
    }

    fn write<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Range) -> Result<T>,
    {
        self.with_tree_state(|tree_state| {
            let mut state = self.write_state();
            let mut range = upgrade_range(runs(&state)?, tree_state)?;
            let result = f(&mut range);
            *state = State::Runs(range.downgrade());
            result
        })
    }

    fn do_action<F>(&self, f: F) -> Result<()>
    where
        for<'a> F: FnOnce(Range<'a>, &Tree) -> ActionRequest,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let range = self.upgrade_for_read(tree.state())?;
            let request = f(range, &tree);
            drop(tree);
            context.do_action(request);
            Ok(())
        })
    }

    fn require_same_context(&self, other: &PlatformRange) -> Result<()> {
        if self.context.ptr_eq(&other.context) {
            Ok(())
        } else {
            Err(invalid_arg())
        }
    }
}

fn uia_catch<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(element_not_available()))
}

impl Clone for PlatformRange {
    fn clone(&self) -> Self {
        PlatformRange {
            context: self.context.clone(),
            state: RwLock::new(self.read_state().clone()),
        }
    }
}

// Some text range methods take another text range interface pointer as a
// parameter. We need to cast these interface pointers to their underlying
// implementations. We assume that AccessKit is the only UIA provider
// within this process. This seems a safe assumption for most AccessKit users.

#[allow(non_snake_case)]
impl ITextRangeProvider_Impl for PlatformRange_Impl {
    fn Clone(&self) -> Result<ITextRangeProvider> {
        uia_catch(|| Ok(self.this.clone().into()))
    }

    fn Compare(&self, other: Ref<ITextRangeProvider>) -> Result<BOOL> {
        uia_catch(|| {
            let other = unsafe { required_param(&other)?.as_impl() };
            Ok((self.context.ptr_eq(&other.context)
                && *self.read_state() == *other.read_state())
            .into())
        })
    }

    fn CompareEndpoints(
        &self,
        endpoint: TextPatternRangeEndpoint,
        other: Ref<ITextRangeProvider>,
        other_endpoint: TextPatternRangeEndpoint,
    ) -> Result<i32> {
        uia_catch(|| {
            let other = unsafe { required_param(&other)?.as_impl() };
            if self.is_long() || other.is_long() {
                let (Some(mine), Some(theirs)) = (self.long_endpoints(), other.long_endpoints()) else {
                    return Err(invalid_arg());
                };
                let at = |e: TextPatternRangeEndpoint, (node, start, end): (FullNodeId, usize, usize)| match e {
                    _ if node != mine.0 => Err(invalid_arg()),
                    TextPatternRangeEndpoint_Start => Ok(start),
                    TextPatternRangeEndpoint_End => Ok(end),
                    _ => Err(invalid_arg()),
                };
                return Ok(at(endpoint, mine)?.cmp(&at(other_endpoint, theirs)?) as i32);
            }
            if std::ptr::eq(other as *const _, &self.this as *const _) {
                // Comparing endpoints within the same range can be done
                // safely without upgrading the range. This allows ATs
                // to determine whether an old range is degenerate even if
                // that range is no longer valid.
                let state = self.read_state();
                let other_state = other.read_state();
                let pos = weak_comparable_position_from_endpoint(runs(&state)?, endpoint)?;
                let other_pos = weak_comparable_position_from_endpoint(runs(&other_state)?, other_endpoint)?;
                let result = pos.cmp(other_pos);
                return Ok(result as i32);
            }
            self.require_same_context(other)?;
            self.with_tree_state(|tree_state| {
                let range = self.upgrade_for_read(tree_state)?;
                let other_range = other.upgrade_for_read(tree_state)?;
                if range.node().id() != other_range.node().id() {
                    return Err(invalid_arg());
                }
                let pos = position_from_endpoint(&range, endpoint)?;
                let other_pos = position_from_endpoint(&other_range, other_endpoint)?;
                let result = pos.partial_cmp(&other_pos).ok_or_else(invalid_arg)?;
                Ok(result as i32)
            })
        })
    }

    fn ExpandToEnclosingUnit(&self, unit: TextUnit) -> Result<()> {
        if self.is_long() {
            return self.long(|text, node, _, start, end| {
                let unit = long_unit(unit)?;
                if unit == Unit::Character && *start == text.len() {
                    return Ok(());
                }
                if unit == Unit::Line {
                    let state = drawn_state(&node, text);
                    *start = text.start_of_in(*start, unit, &state);
                    *end = if *start == text.len() { *start } else { text.next_in(*start, unit, &state.lines) };
                } else {
                    *start = text.start_of(*start, unit);
                    *end = if *start == text.len() { *start } else { text.next(*start, unit) };
                }
                Ok(())
            });
        }
        if unit == TextUnit_Document {
            // Handle document as a special case so we can get to a document
            // range even if the current endpoints are now invalid.
            // Based on observed behavior, Narrator needs this ability.
            return self.with_tree_state(|tree_state| {
                let mut state = self.write_state();
                let node = upgrade_range_node(runs(&state)?, tree_state)?;
                *state = State::Runs(node.document_range().downgrade());
                Ok(())
            });
        }
        self.write(|range| {
            let start = range.start();
            if unit == TextUnit_Character && start.is_document_end() {
                // We know from experimentation that some Windows ATs
                // expect ExpandToEnclosingUnit(TextUnit_Character)
                // to do nothing if the range is degenerate at the end
                // of the document.
                return Ok(());
            }
            let start = back_to_unit_start(start, unit)?;
            range.set_start(start);
            if !start.is_document_end() {
                let end = move_forward_to_end(start, unit)?;
                range.set_end(end);
            }
            Ok(())
        })
    }

    fn FindAttribute(
        &self,
        _id: UIA_TEXTATTRIBUTE_ID,
        _value: &VARIANT,
        _backward: BOOL,
    ) -> Result<ITextRangeProvider> {
        // TODO: implement when we support variable formatting (part of rich text)
        // Justification: JUCE doesn't implement this.
        Err(Error::empty())
    }

    fn FindText(
        &self,
        _text: &BSTR,
        _backward: BOOL,
        _ignore_case: BOOL,
    ) -> Result<ITextRangeProvider> {
        // TODO: implement when there's a real-world use case that requires it
        // Justification: Quorum doesn't implement this and is being used
        // by blind students.
        Err(Error::empty())
    }

    fn GetAttributeValue(&self, id: UIA_TEXTATTRIBUTE_ID) -> Result<VARIANT> {
        if self.is_long() {
            return self.long(|text, node, _, start, end| {
                Ok(match id {
                    UIA_IsReadOnlyAttributeId => node.is_read_only().into(),
                    UIA_CaretPositionAttributeId => {
                        let at = *start;
                        let state = drawn_state(&node, text);
                        let at_hard_end = at == text.len()
                            || text.0.as_bytes().get(at) == Some(&b'\n')
                            || text.0.as_bytes().get(at..at + 2) == Some(b"\r\n");
                        let value = if at != *end {
                            CaretPosition_Unknown
                        } else if text.is_start_in(at, Unit::Line, &state) {
                            CaretPosition_BeginningOfLine
                        } else if at_hard_end || is_visual_line_end(&state.lines, at) {
                            CaretPosition_EndOfLine
                        } else {
                            CaretPosition_Unknown
                        };
                        value.0.into()
                    }
                    // Rune (vendor/accesskit_windows.patch): expose AccessKit's per-run
                    // `IsSpellingError` flag on long/elided fields via `UIA_AnnotationTypesAttributeId`.
                    UIA_AnnotationTypesAttributeId => {
                        let state = drawn_state(&node, text);
                        let value = match spelling_in_range(&state.lines, text.len(), *start, *end) {
                            None => TextRangePropertyValue::Mixed,
                            Some(is_err) => TextRangePropertyValue::Single(
                                is_err.then_some(AnnotationTypes(AnnotationType_SpellingError.0)),
                            ),
                        };
                        Variant::from(value).into()
                    }
                    _ => unsafe { UiaGetReservedNotSupportedValue() }.unwrap().into(),
                })
            });
        }
        self.read(|range| match id {
            UIA_IsReadOnlyAttributeId => {
                // TBD: do we ever want to support mixed read-only/editable text?
                let value = range.node().is_read_only();
                Ok(value.into())
            }
            UIA_CaretPositionAttributeId => {
                let mut value = CaretPosition_Unknown;
                if range.is_degenerate() {
                    let pos = range.start();
                    if pos.is_line_start() {
                        value = CaretPosition_BeginningOfLine;
                    } else if pos.is_line_end() {
                        value = CaretPosition_EndOfLine;
                    }
                }
                Ok(value.0.into())
            }
            UIA_CultureAttributeId => Ok(Variant::from(range.language().map(LocaleName)).into()),
            UIA_FontNameAttributeId => {
                let mut buffer = StringBuffer::acquire();
                Ok(
                    Variant::from(range.font_family().map(|s| StrWrapper::new(s, &mut buffer)))
                        .into(),
                )
            }
            UIA_FontSizeAttributeId => {
                Ok(Variant::from(range.font_size().map(|value| value as f64)).into())
            }
            UIA_FontWeightAttributeId => {
                Ok(Variant::from(range.font_weight().map(|value| value as i32)).into())
            }
            UIA_IsItalicAttributeId => Ok(Variant::from(range.is_italic()).into()),
            UIA_BackgroundColorAttributeId => Ok(Variant::from(range.background_color()).into()),
            UIA_ForegroundColorAttributeId => Ok(Variant::from(range.foreground_color()).into()),
            UIA_OverlineStyleAttributeId => {
                Ok(Variant::from(range.overline().map(|d| d.style)).into())
            }
            UIA_OverlineColorAttributeId => {
                Ok(Variant::from(range.overline().map(|d| d.color)).into())
            }
            UIA_StrikethroughStyleAttributeId => {
                Ok(Variant::from(range.strikethrough().map(|d| d.style)).into())
            }
            UIA_StrikethroughColorAttributeId => {
                Ok(Variant::from(range.strikethrough().map(|d| d.color)).into())
            }
            UIA_UnderlineStyleAttributeId => {
                Ok(Variant::from(range.underline().map(|d| d.style)).into())
            }
            UIA_UnderlineColorAttributeId => {
                Ok(Variant::from(range.underline().map(|d| d.color)).into())
            }
            UIA_HorizontalTextAlignmentAttributeId => Ok(Variant::from(range.text_align()).into()),
            UIA_IsSubscriptAttributeId => Ok(Variant::from(
                range
                    .vertical_offset()
                    .map(|o| o == VerticalOffset::Subscript),
            )
            .into()),
            UIA_IsSuperscriptAttributeId => Ok(Variant::from(
                range
                    .vertical_offset()
                    .map(|o| o == VerticalOffset::Superscript),
            )
            .into()),
            // Rune (vendor/accesskit_windows.patch): expose AccessKit's per-run
            // `IsSpellingError` flag via UIA `UIA_AnnotationTypesAttributeId`.
            UIA_AnnotationTypesAttributeId => {
                let mut found: Option<bool> = None;
                let mixed = range
                    .traverse_text(|node, _| {
                        let cur = node.data().is_spelling_error();
                        match found {
                            Some(prev) if prev != cur => Some(()),
                            None => {
                                found = Some(cur);
                                None
                            }
                            _ => None,
                        }
                    })
                    .is_some();
                let value = if mixed {
                    TextRangePropertyValue::Mixed
                } else {
                    let is_err = found.unwrap_or_else(|| {
                        range.start().inner_node().data().is_spelling_error()
                    });
                    TextRangePropertyValue::Single(
                        is_err.then_some(AnnotationTypes(AnnotationType_SpellingError.0)),
                    )
                };
                Ok(Variant::from(value).into())
            }
            // TODO: implement more attributes
            _ => {
                let value = unsafe { UiaGetReservedNotSupportedValue() }.unwrap();
                Ok(value.into())
            }
        })
    }

    fn GetBoundingRectangles(&self) -> Result<*mut SAFEARRAY> {
        if self.is_long() {
            return self.long(|text, node, context, start, end| {
                let rects = bounding_boxes(&node, text, *start, *end);
                if rects.is_empty() {
                    return Ok(std::ptr::null_mut());
                }
                let client_top_left = context.client_top_left();
                let mut result = Vec::<f64>::with_capacity(rects.len() * 4);
                for rect in rects {
                    result.push(rect.x0 + client_top_left.x);
                    result.push(rect.y0 + client_top_left.y);
                    result.push(rect.width());
                    result.push(rect.height());
                }
                Ok(safe_array_from_f64_slice(&result))
            });
        }
        self.read_with_context(|range, context| {
            let rects = range.bounding_boxes();
            if rects.is_empty() {
                return Ok(std::ptr::null_mut());
            }
            let client_top_left = context.client_top_left();
            let mut result = Vec::<f64>::with_capacity(rects.len() * 4);
            for rect in rects {
                result.push(rect.x0 + client_top_left.x);
                result.push(rect.y0 + client_top_left.y);
                result.push(rect.width());
                result.push(rect.height());
            }
            Ok(safe_array_from_f64_slice(&result))
        })
    }

    fn GetEnclosingElement(&self) -> Result<IRawElementProviderSimple> {
        // Revisit this if we eventually support embedded objects.
        if self.is_long() {
            return self.long(|_, node, context, _, _| {
                Ok(context.get_or_create_platform_node(node.id()).into_interface())
            });
        }
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let id = self.upgrade_node(tree.state())?.id();
            Ok(context.get_or_create_platform_node(id).into_interface())
        })
    }

    fn GetText(&self, max_length: i32) -> Result<BSTR> {
        if self.is_long() {
            return self.long(|text, _, _, start, end| {
                let s = text.slice(*start, *end);
                let s = match usize::try_from(max_length) {
                    Ok(n) => s.char_indices().nth(n).map_or(s, |(k, _)| &s[..k]),
                    Err(_) => s,
                };
                Ok(BSTR::from(s))
            });
        }
        // The Microsoft docs imply that the provider isn't _required_
        // to truncate text at the max length, so we just ignore it.
        self.read(|range| {
            let mut buffer = StringBuffer::acquire();
            let mut result = WideString::new(&mut buffer);
            range.write_text(&mut result).unwrap();
            Ok(result.into())
        })
    }

    fn Move(&self, unit: TextUnit, count: i32) -> Result<i32> {
        if self.is_long() {
            return self.long(|text, node, _, start, end| {
                let unit = long_unit(unit)?;
                let state = (unit == Unit::Line).then(|| drawn_state(&node, text));
                let drawn = state.as_ref().map_or(&[][..], |s| s.lines.as_slice());
                let degenerate = start == end;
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
            });
        }
        self.write(|range| {
            let degenerate = range.is_degenerate();
            let start = range.start();
            let start = if degenerate {
                start
            } else {
                back_to_unit_start(start, unit)?
            };
            let (start, moved) = move_position(start, unit, false, count)?;
            if moved != 0 {
                range.set_start(start);
                let end = if degenerate || start.is_document_end() {
                    start
                } else {
                    move_forward_to_end(start, unit)?
                };
                range.set_end(end);
            }
            Ok(moved)
        })
    }

    fn MoveEndpointByUnit(
        &self,
        endpoint: TextPatternRangeEndpoint,
        unit: TextUnit,
        count: i32,
    ) -> Result<i32> {
        if self.is_long() {
            return self.long(|text, node, _, start, end| {
                let unit = long_unit(unit)?;
                let drawn = if unit == Unit::Line { drawn_lines(&node, text) } else { Vec::new() };
                let at = match endpoint {
                    TextPatternRangeEndpoint_Start => *start,
                    TextPatternRangeEndpoint_End => *end,
                    _ => return Err(invalid_arg()),
                };
                let (at, moved) = text.step_in(at, unit, count, &drawn);
                set_long_endpoint(start, end, endpoint, at);
                Ok(moved)
            });
        }
        self.write(|range| {
            let pos = position_from_endpoint(range, endpoint)?;
            let (pos, moved) =
                move_position(pos, unit, endpoint == TextPatternRangeEndpoint_End, count)?;
            set_endpoint_position(range, endpoint, pos)?;
            Ok(moved)
        })
    }

    fn MoveEndpointByRange(
        &self,
        endpoint: TextPatternRangeEndpoint,
        other: Ref<ITextRangeProvider>,
        other_endpoint: TextPatternRangeEndpoint,
    ) -> Result<()> {
        uia_catch(|| {
            let other = unsafe { required_param(&other)?.as_impl() };
            self.require_same_context(other)?;
            if self.is_long() || other.is_long() {
                // Read the other range first: it may be this one.
                let (mine, theirs) = (self.long_endpoints(), other.long_endpoints());
                let (Some(mine), Some((node, a, b))) = (mine, theirs) else {
                    return Err(invalid_arg());
                };
                if node != mine.0 {
                    return Err(invalid_arg());
                }
                let at = match other_endpoint {
                    TextPatternRangeEndpoint_Start => a,
                    TextPatternRangeEndpoint_End => b,
                    _ => return Err(invalid_arg()),
                };
                return self.long(|text, _, _, start, end| {
                    set_long_endpoint(start, end, endpoint, text.clamp(at));
                    Ok(())
                });
            }
            // We have to obtain the tree state and ranges manually to avoid
            // lifetime issues, and work with the two locks in a specific order
            // to avoid deadlock.
            self.with_tree_state(|tree_state| {
                let other_range = other.upgrade_for_read(tree_state)?;
                let mut state = self.write_state();
                let mut range = upgrade_range(runs(&state)?, tree_state)?;
                if range.node().id() != other_range.node().id() {
                    return Err(invalid_arg());
                }
                let pos = position_from_endpoint(&other_range, other_endpoint)?;
                set_endpoint_position(&mut range, endpoint, pos)?;
                *state = State::Runs(range.downgrade());
                Ok(())
            })
        })
    }

    fn Select(&self) -> Result<()> {
        if self.is_long() {
            return self.long_action(Action::SetTextSelection, |node, start, end| {
                let (id, _) = node.locate();
                let at = |character_index| WeakPosition { node: id, character_index };
                Some(ActionData::SetTextSelection(TextSelection { anchor: at(start), focus: at(end) }))
            });
        }
        self.do_action(|range, tree| {
            let (target_node, target_tree) = tree.state().locate_node(range.node().id()).unwrap();
            ActionRequest {
                action: Action::SetTextSelection,
                target_tree,
                target_node,
                data: Some(ActionData::SetTextSelection(range.to_text_selection())),
            }
        })
    }

    fn AddToSelection(&self) -> Result<()> {
        // AccessKit doesn't support multiple text selections.
        Err(invalid_operation())
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        // AccessKit doesn't support multiple text selections.
        Err(invalid_operation())
    }

    fn ScrollIntoView(&self, align_to_top: BOOL) -> Result<()> {
        if self.is_long() {
            return self.long_action(Action::ScrollIntoView, |_, _, _| None);
        }
        self.do_action(|range, tree| {
            let position = if align_to_top.into() {
                range.start()
            } else {
                range.end()
            };
            let (target_node, target_tree) = tree
                .state()
                .locate_node(position.inner_node().id())
                .unwrap();
            ActionRequest {
                action: Action::ScrollIntoView,
                target_tree,
                target_node,
                data: Some(ActionData::ScrollHint(if align_to_top.into() {
                    ScrollHint::TopEdge
                } else {
                    ScrollHint::BottomEdge
                })),
            }
        })
    }

    fn GetChildren(&self) -> Result<*mut SAFEARRAY> {
        // We don't support embedded objects in text.
        Ok(safe_array_from_com_slice(&[]))
    }
}

// Ensures that `PlatformRange` is actually safe to use in the free-threaded
// manner that we advertise via `ProviderOptions`.
#[test]
fn platform_range_impl_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PlatformRange>();
}

#[cfg(test)]
mod spelling_tests {
    use super::*;
    use crate::{context::ActionHandlerNoMut, window_handle::WindowHandle};
    use accesskit::{Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate};
    use windows::Win32::{
        Foundation::HWND,
        System::Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
    };

    struct DummyActionHandler;

    impl ActionHandlerNoMut for DummyActionHandler {
        fn do_action(&self, _request: ActionRequest) {}
    }

    fn make_context(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
        let update = TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        };
        let tree = Tree::new(update, false);
        Context::new(
            WindowHandle(HWND::default()),
            tree,
            Arc::new(DummyActionHandler),
            false,
        )
    }

    fn find_id(context: &Arc<Context>, target: NodeId) -> FullNodeId {
        fn find<'a>(node: NodeRef<'a>, target: NodeId) -> Option<FullNodeId> {
            if node.locate().0 == target {
                return Some(node.id());
            }
            node.children().find_map(|c| find(c, target))
        }
        let tree = context.read_tree();
        find(tree.state().root(), target).unwrap_or_else(|| panic!("missing node {target:?}"))
    }

    fn read_annotation_ids(val: &VARIANT) -> Vec<i32> {
        assert_eq!(val.vt(), VT_ARRAY | VT_I4);
        let sa = unsafe { val.Anonymous.Anonymous.Anonymous.parray };
        assert!(!sa.is_null());
        let lb = unsafe { SafeArrayGetLBound(sa, 1) }.unwrap();
        let ub = unsafe { SafeArrayGetUBound(sa, 1) }.unwrap();
        let mut out = Vec::new();
        for i in lb..=ub {
            let mut item = 0i32;
            unsafe { SafeArrayGetElement(sa, &i, (&mut item as *mut i32).cast()) }.unwrap();
            out.push(item);
        }
        out
    }

    fn assert_mixed(val: &VARIANT) {
        assert_eq!(val.vt(), VT_UNKNOWN);
        let expected = unsafe { UiaGetReservedMixedAttributeValue() }.unwrap();
        let got = unsafe { (*val.Anonymous.Anonymous.Anonymous.punkVal).as_ref().unwrap() };
        assert_eq!(got, &expected);
    }

    #[test]
    fn long_and_elided_fields_report_spelling_annotation_types_and_visual_lines() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(20)]);

        let long_val = "Hello wrnog world\nnext line";
        let mut long_field = Node::new(Role::MultilineTextInput);
        long_field.set_value(long_val);
        long_field.set_text_selection(TextSelection {
            anchor: WeakPosition { node: NodeId(1), character_index: 6 },
            focus: WeakPosition { node: NodeId(1), character_index: 11 },
        });
        long_field.set_children(vec![NodeId(2)]);

        let mut long_box = Node::new(Role::GenericContainer);
        long_box.set_class_name("\x1frune-lines");
        long_box.set_author_id("1234:0");
        long_box.set_children(vec![NodeId(3), NodeId(4), NodeId(5), NodeId(6)]);

        let mut seg0 = Node::new(Role::GenericContainer);
        seg0.set_class_name("\x1frune-line");
        seg0.set_author_id("0:6");
        seg0.set_next_on_line(NodeId(4));

        let mut seg1 = Node::new(Role::GenericContainer);
        seg1.set_class_name("\x1frune-line");
        seg1.set_author_id("6:11");
        seg1.set_previous_on_line(NodeId(3));
        seg1.set_next_on_line(NodeId(5));
        seg1.set_is_spelling_error();

        let mut seg2 = Node::new(Role::GenericContainer);
        seg2.set_class_name("\x1frune-line");
        seg2.set_author_id("11:18");
        seg2.set_previous_on_line(NodeId(4));

        let mut seg3 = Node::new(Role::GenericContainer);
        seg3.set_class_name("\x1frune-line");
        seg3.set_author_id("18:27");

        let elided_val = "wrnog visible extra filler before anotherr hidden";
        let mut elided_field = Node::new(Role::TextInput);
        elided_field.set_value(elided_val);
        elided_field.set_text_selection(TextSelection {
            anchor: WeakPosition { node: NodeId(20), character_index: 0 },
            focus: WeakPosition { node: NodeId(20), character_index: 0 },
        });
        elided_field.set_children(vec![NodeId(21)]);

        let mut elided_box = Node::new(Role::GenericContainer);
        elided_box.set_class_name("\x1frune-lines");
        elided_box.set_author_id("5678:0");
        elided_box.set_children(vec![NodeId(22), NodeId(23)]);

        let mut eseg0 = Node::new(Role::GenericContainer);
        eseg0.set_class_name("\x1frune-line");
        eseg0.set_author_id("0:5");
        eseg0.set_next_on_line(NodeId(23));
        eseg0.set_is_spelling_error();

        let mut eseg1 = Node::new(Role::GenericContainer);
        eseg1.set_class_name("\x1frune-line");
        eseg1.set_author_id("5:49");
        eseg1.set_previous_on_line(NodeId(22));

        let ctx = make_context(vec![
            (NodeId(0), root),
            (NodeId(1), long_field),
            (NodeId(2), long_box),
            (NodeId(3), seg0),
            (NodeId(4), seg1),
            (NodeId(5), seg2),
            (NodeId(6), seg3),
            (NodeId(20), elided_field),
            (NodeId(21), elided_box),
            (NodeId(22), eseg0),
            (NodeId(23), eseg1),
        ]);

        let lf_id = find_id(&ctx, NodeId(1));
        let weak = Arc::downgrade(&ctx);
        let range = |a, b| -> ITextRangeProvider {
            PlatformRange::new_long(&weak, lf_id, a, b).into()
        };

        // Misspelled word, clean word, mixed span, and degenerate carets.
        let err_val = unsafe { range(6, 11).GetAttributeValue(UIA_AnnotationTypesAttributeId) }.unwrap();
        assert_eq!(read_annotation_ids(&err_val), vec![AnnotationType_SpellingError.0]);

        let clean_val = unsafe { range(0, 6).GetAttributeValue(UIA_AnnotationTypesAttributeId) }.unwrap();
        assert_eq!(clean_val.vt(), VT_EMPTY);

        let mixed_val = unsafe { range(0, 11).GetAttributeValue(UIA_AnnotationTypesAttributeId) }.unwrap();
        assert_mixed(&mixed_val);

        let caret_in_err = unsafe { range(8, 8).GetAttributeValue(UIA_AnnotationTypesAttributeId) }.unwrap();
        assert_eq!(read_annotation_ids(&caret_in_err), vec![AnnotationType_SpellingError.0]);

        let caret_after_err = unsafe { range(11, 11).GetAttributeValue(UIA_AnnotationTypesAttributeId) }.unwrap();
        assert_eq!(caret_after_err.vt(), VT_EMPTY);

        // Internal spelling split must not trigger BeginningOfLine/EndOfLine or fragment ExpandToEnclosingUnit(Line).
        let caret_pos = unsafe { range(6, 6).GetAttributeValue(UIA_CaretPositionAttributeId) }.unwrap();
        assert_eq!(caret_pos.vt(), VT_I4);
        assert_eq!(unsafe { caret_pos.Anonymous.Anonymous.Anonymous.lVal }, CaretPosition_Unknown.0);

        let line_range = range(2, 2);
        unsafe { line_range.ExpandToEnclosingUnit(TextUnit_Line) }.unwrap();
        let line_text = unsafe { line_range.GetText(-1) }.unwrap();
        assert_eq!(line_text.to_string(), "Hello wrnog world\n");

        // Elided field: visible "wrnog" is marked; hidden "anotherr" past ellipsis stays clean.
        let ef_id = find_id(&ctx, NodeId(20));
        let erange = |a, b| -> ITextRangeProvider {
            PlatformRange::new_long(&weak, ef_id, a, b).into()
        };
        let e_err = unsafe { erange(0, 5).GetAttributeValue(UIA_AnnotationTypesAttributeId) }.unwrap();
        assert_eq!(read_annotation_ids(&e_err), vec![AnnotationType_SpellingError.0]);
        let e_hidden = unsafe { erange(34, 42).GetAttributeValue(UIA_AnnotationTypesAttributeId) }.unwrap();
        assert_eq!(e_hidden.vt(), VT_EMPTY);
        let e_mixed = unsafe { erange(0, elided_val.len()).GetAttributeValue(UIA_AnnotationTypesAttributeId) }.unwrap();
        assert_mixed(&e_mixed);
    }
}

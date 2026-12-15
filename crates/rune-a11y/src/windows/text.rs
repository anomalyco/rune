//! COM [`PlatformRange`] implementing UI Automation's `ITextRangeProvider` over both
//! `Role::TextRun` trees (`crate::text`) and shared long-text fields (`crate::long_text`).

#![allow(non_upper_case_globals)]

use std::sync::{Arc, RwLock, Weak};

use windows::{
    Win32::{
        System::{Com::*, Variant::*},
        UI::Accessibility::*,
    },
    core::*,
};

use crate::long_text::{
    Text, Unit, bounding_boxes, drawn_lines, drawn_state, is_visual_line_end, long_text,
    spelling_in_range,
};
use crate::text::{TextRange as Range, TextRangePropertyValue, WeakPosition};
use crate::{
    A11yTree, Action, ActionData, ActionRequest, NodeId, NodeRef, ScrollHint, TextSelection,
    VerticalOffset,
};

use super::context::Context;
use super::text_move::{
    State, back_to_unit_start, long_unit, move_forward_to_end, move_position,
    position_from_endpoint, runs, set_endpoint_position, set_long_endpoint, uia_catch,
    upgrade_range, upgrade_range_node, weak_comparable_position_from_endpoint,
};
use super::util::{
    AnnotationTypes, LocaleName, StrWrapper, StringBuffer, Variant, WideString,
    element_not_available, invalid_arg, invalid_operation, required_param,
    safe_array_from_com_slice, safe_array_from_f64_slice,
};

#[implement(ITextRangeProvider)]
pub(crate) struct PlatformRange {
    context: Weak<Context>,
    state: RwLock<State>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PlatformRange>();
};

impl PlatformRange {
    pub(crate) fn new(context: &Weak<Context>, range: Range<'_>) -> Self {
        Self {
            context: context.clone(),
            state: RwLock::new(State::Runs(range.downgrade())),
        }
    }

    /// Bytes `start..end` of long field `node`'s value.
    pub(crate) fn new_long(
        context: &Weak<Context>,
        node: NodeId,
        start: usize,
        end: usize,
    ) -> Self {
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

    /// Read-only snapshot of a long-text range: never writes back endpoints, so concurrent
    /// queries (`GetText`, `GetBoundingRectangles`, `GetAttributeValue`) cannot overwrite a `Move`.
    fn long_read<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Text<'_>, NodeRef<'_>, &Arc<Context>, usize, usize) -> Result<T>,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let (node_id, start, end) = match *self.read_state() {
                State::Long { node, start, end } => (node, start, end),
                State::Runs(_) => return Err(invalid_arg()),
            };
            let node = tree.node_by_id(node_id).ok_or_else(element_not_available)?;
            let (text, _) = long_text(&node).ok_or_else(element_not_available)?;
            let start = text.clamp(start);
            let end = text.clamp(end).max(start);
            f(text, node, &context, start, end)
        })
    }

    /// Serialized mutable operation on a long-text range, holding `read_tree()` then
    /// `write_state()` (matching `Self::write`) so concurrent endpoint moves never race.
    fn long_write<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Text<'_>, NodeRef<'_>, &Arc<Context>, &mut usize, &mut usize) -> Result<T>,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let mut state = self.write_state();
            let State::Long { node: node_id, start, end } = &mut *state else {
                return Err(invalid_arg());
            };
            let node = tree.node_by_id(*node_id).ok_or_else(element_not_available)?;
            let (text, _) = long_text(&node).ok_or_else(element_not_available)?;
            *start = text.clamp(*start);
            *end = text.clamp(*end).max(*start);
            f(text, node, &context, start, end)
        })
    }

    fn long_endpoints(&self) -> Option<(NodeId, usize, usize)> {
        match *self.read_state() {
            State::Long { node, start, end } => Some((node, start, end)),
            State::Runs(_) => None,
        }
    }

    fn long_action(
        &self,
        action: Action,
        data: impl FnOnce(NodeRef<'_>, usize, usize) -> Option<ActionData>,
    ) -> Result<()> {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let (id, start, end) = self.long_endpoints().ok_or_else(invalid_arg)?;
            let node = tree.node_by_id(id).ok_or_else(element_not_available)?;
            let (target_node, target_tree) = node.locate();
            let data = data(node, start, end);
            drop(tree);
            context.do_action(ActionRequest {
                action,
                target_tree,
                target_node,
                data,
            });
            Ok(())
        })
    }

    fn upgrade_context(&self) -> Result<Arc<Context>> {
        Context::upgrade(&self.context)
    }

    fn with_tree_and_context<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&A11yTree, &Context) -> Result<T>,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            f(&tree, &context)
        })
    }

    fn with_tree<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&A11yTree) -> Result<T>,
    {
        self.with_tree_and_context(|tree, _| f(tree))
    }

    fn upgrade_node<'a>(&self, tree: &'a A11yTree) -> Result<NodeRef<'a>> {
        let state = self.read_state();
        upgrade_range_node(runs(&state)?, tree)
    }

    fn upgrade_for_read<'a>(&self, tree: &'a A11yTree) -> Result<Range<'a>> {
        let state = self.read_state();
        upgrade_range(runs(&state)?, tree)
    }

    fn read_with_context<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Range<'_>, &Context) -> Result<T>,
    {
        self.with_tree_and_context(|tree, context| {
            let range = self.upgrade_for_read(tree)?;
            f(range, context)
        })
    }

    fn read<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Range<'_>) -> Result<T>,
    {
        self.read_with_context(|range, _| f(range))
    }

    fn write<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Range<'_>) -> Result<T>,
    {
        self.with_tree(|tree| {
            let mut state = self.write_state();
            let mut range = upgrade_range(runs(&state)?, tree)?;
            let result = f(&mut range);
            *state = State::Runs(range.downgrade());
            result
        })
    }

    fn do_action<F>(&self, f: F) -> Result<()>
    where
        for<'a> F: FnOnce(Range<'a>, &A11yTree) -> ActionRequest,
    {
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let range = self.upgrade_for_read(&tree)?;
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

impl Clone for PlatformRange {
    fn clone(&self) -> Self {
        PlatformRange {
            context: self.context.clone(),
            state: RwLock::new(self.read_state().clone()),
        }
    }
}

fn downcast_range<'a>(other: &'a Ref<'_, ITextRangeProvider>) -> Result<&'a PlatformRange> {
    let provider = required_param(other)?;
    let outer = provider
        .cast_object_ref::<PlatformRange>()
        .map_err(|_| invalid_arg())?;
    Ok(&outer.this)
}

#[allow(non_snake_case)]
impl ITextRangeProvider_Impl for PlatformRange_Impl {
    fn Clone(&self) -> Result<ITextRangeProvider> {
        uia_catch(|| Ok(self.this.clone().into()))
    }

    fn Compare(&self, other: Ref<ITextRangeProvider>) -> Result<BOOL> {
        uia_catch(|| {
            let other = downcast_range(&other)?;
            Ok((self.context.ptr_eq(&other.context) && *self.read_state() == *other.read_state())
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
            let other = downcast_range(&other)?;
            if self.is_long() || other.is_long() {
                let mine_ctx = self.upgrade_context()?;
                let their_ctx = other.upgrade_context()?;
                if !Arc::ptr_eq(&mine_ctx, &their_ctx) {
                    return Err(invalid_arg());
                }
                let (Some(mine), Some(theirs)) = (self.long_endpoints(), other.long_endpoints())
                else {
                    return Err(invalid_arg());
                };
                let at = |e: TextPatternRangeEndpoint, (node, start, end): (NodeId, usize, usize)| {
                    if node != mine.0 {
                        return Err(invalid_arg());
                    }
                    match e {
                        TextPatternRangeEndpoint_Start => Ok(start),
                        TextPatternRangeEndpoint_End => Ok(end),
                        _ => Err(invalid_arg()),
                    }
                };
                return Ok(at(endpoint, mine)?.cmp(&at(other_endpoint, theirs)?) as i32);
            }
            if std::ptr::eq(std::ptr::from_ref(other), std::ptr::from_ref(&self.this)) {
                let state = self.read_state();
                let other_state = other.read_state();
                let pos = weak_comparable_position_from_endpoint(runs(&state)?, endpoint)?;
                let other_pos =
                    weak_comparable_position_from_endpoint(runs(&other_state)?, other_endpoint)?;
                return Ok(pos.cmp(other_pos) as i32);
            }
            self.require_same_context(other)?;
            self.with_tree(|tree| {
                let range = self.upgrade_for_read(tree)?;
                let other_range = other.upgrade_for_read(tree)?;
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
            return self.long_write(|text, node, _, start, end| {
                let unit = long_unit(unit)?;
                if unit == Unit::Character && *start == text.len() {
                    return Ok(());
                }
                if unit == Unit::Line {
                    let state = drawn_state(&node, text);
                    *start = text.start_of_in(*start, unit, &state);
                    *end = if *start == text.len() {
                        *start
                    } else {
                        text.next_in(*start, unit, &state.lines)
                    };
                } else {
                    *start = text.start_of(*start, unit);
                    *end = if *start == text.len() {
                        *start
                    } else {
                        text.next(*start, unit)
                    };
                }
                Ok(())
            });
        }
        if unit == TextUnit_Document {
            return self.with_tree(|tree| {
                let mut state = self.write_state();
                let node = upgrade_range_node(runs(&state)?, tree)?;
                *state = State::Runs(node.document_range().downgrade());
                Ok(())
            });
        }
        self.write(|range| {
            let start = range.start();
            if unit == TextUnit_Character && start.is_document_end() {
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
        Err(Error::empty())
    }

    fn FindText(
        &self,
        _text: &BSTR,
        _backward: BOOL,
        _ignore_case: BOOL,
    ) -> Result<ITextRangeProvider> {
        Err(Error::empty())
    }

    fn GetAttributeValue(&self, id: UIA_TEXTATTRIBUTE_ID) -> Result<VARIANT> {
        if self.is_long() {
            return self.long_read(|text, node, _, start, end| {
                Ok(match id {
                    UIA_IsReadOnlyAttributeId => node.is_read_only().into(),
                    UIA_CaretPositionAttributeId => {
                        let at = start;
                        let state = drawn_state(&node, text);
                        let at_hard_end = at == text.len()
                            || text.0.as_bytes().get(at) == Some(&b'\n')
                            || text.0.as_bytes().get(at..at + 2) == Some(b"\r\n");
                        let value = if at != end {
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
                    UIA_AnnotationTypesAttributeId => {
                        let state = drawn_state(&node, text);
                        let value = match spelling_in_range(&state.lines, text.len(), start, end) {
                            None => TextRangePropertyValue::Mixed,
                            Some(is_err) => TextRangePropertyValue::Single(
                                is_err.then_some(AnnotationTypes(AnnotationType_SpellingError.0)),
                            ),
                        };
                        Variant::from(value).into()
                    }
                    // SAFETY: returns UIA's process-global sentinel for unsupported text attributes.
                    _ => unsafe { UiaGetReservedNotSupportedValue() }.unwrap().into(),
                })
            });
        }
        self.read(|range| match id {
            UIA_IsReadOnlyAttributeId => Ok(range.node().is_read_only().into()),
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
                Ok(Variant::from(range.font_family().map(|s| StrWrapper::new(s, &mut buffer))).into())
            }
            UIA_FontSizeAttributeId => Ok(Variant::from(range.font_size().map(f64::from)).into()),
            UIA_FontWeightAttributeId => Ok(Variant::from(range.font_weight().map(|v| v as i32)).into()),
            UIA_IsItalicAttributeId => Ok(Variant::from(range.is_italic()).into()),
            UIA_BackgroundColorAttributeId => Ok(Variant::from(range.background_color()).into()),
            UIA_ForegroundColorAttributeId => Ok(Variant::from(range.foreground_color()).into()),
            UIA_OverlineStyleAttributeId => Ok(Variant::from(range.overline().map(|d| d.style)).into()),
            UIA_OverlineColorAttributeId => Ok(Variant::from(range.overline().map(|d| d.color)).into()),
            UIA_StrikethroughStyleAttributeId => Ok(Variant::from(range.strikethrough().map(|d| d.style)).into()),
            UIA_StrikethroughColorAttributeId => Ok(Variant::from(range.strikethrough().map(|d| d.color)).into()),
            UIA_UnderlineStyleAttributeId => Ok(Variant::from(range.underline().map(|d| d.style)).into()),
            UIA_UnderlineColorAttributeId => Ok(Variant::from(range.underline().map(|d| d.color)).into()),
            UIA_HorizontalTextAlignmentAttributeId => Ok(Variant::from(range.text_align()).into()),
            UIA_IsSubscriptAttributeId => Ok(Variant::from(range.vertical_offset().map(|o| o == VerticalOffset::Subscript)).into()),
            UIA_IsSuperscriptAttributeId => Ok(Variant::from(range.vertical_offset().map(|o| o == VerticalOffset::Superscript)).into()),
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
            _ => {
                // SAFETY: returns UIA's process-global sentinel for unsupported text attributes.
                let value = unsafe { UiaGetReservedNotSupportedValue() }.unwrap();
                Ok(value.into())
            }
        })
    }

    fn GetBoundingRectangles(&self) -> Result<*mut SAFEARRAY> {
        let pack = |rects: Vec<crate::Rect>, context: &Context| -> Result<*mut SAFEARRAY> {
            if rects.is_empty() {
                return Ok(std::ptr::null_mut());
            }
            let origin = context.client_top_left();
            let mut out = Vec::<f64>::with_capacity(rects.len() * 4);
            for rect in rects {
                out.extend_from_slice(&[rect.x0 + origin.x, rect.y0 + origin.y, rect.width(), rect.height()]);
            }
            safe_array_from_f64_slice(&out)
        };
        if self.is_long() {
            return self.long_read(|text, node, context, start, end| {
                pack(bounding_boxes(&node, text, start, end), context)
            });
        }
        self.read_with_context(|range, context| pack(range.bounding_boxes(), context))
    }

    fn GetEnclosingElement(&self) -> Result<IRawElementProviderSimple> {
        if self.is_long() {
            return self.long_read(|_, node, context, _, _| {
                Ok(context.get_or_create_platform_node(node.id())?.into_interface())
            });
        }
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let id = self.upgrade_node(&tree)?.id();
            Ok(context.get_or_create_platform_node(id)?.into_interface())
        })
    }

    fn GetText(&self, max_length: i32) -> Result<BSTR> {
        if self.is_long() {
            return self.long_read(|text, _, _, start, end| {
                let s = text.slice(start, end);
                let s = match usize::try_from(max_length) {
                    Ok(n) => s.char_indices().nth(n).map_or(s, |(k, _)| &s[..k]),
                    Err(_) => s,
                };
                Ok(BSTR::from(s))
            });
        }
        self.read(|range| {
            let mut buffer = StringBuffer::acquire();
            let mut result = WideString::new(&mut buffer);
            range.write_text(&mut result).unwrap();
            Ok(result.into())
        })
    }

    fn Move(&self, unit: TextUnit, count: i32) -> Result<i32> {
        if self.is_long() {
            return self.long_write(|text, node, _, start, end| {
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
                    *end = if degenerate || at == text.len() {
                        at
                    } else {
                        text.next_in(at, unit, drawn)
                    };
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
            return self.long_write(|text, node, _, start, end| {
                let unit = long_unit(unit)?;
                let drawn = if unit == Unit::Line {
                    drawn_lines(&node, text)
                } else {
                    Vec::new()
                };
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
            let other = downcast_range(&other)?;
            self.require_same_context(other)?;
            if self.is_long() || other.is_long() {
                let mine_ctx = self.upgrade_context()?;
                let their_ctx = other.upgrade_context()?;
                if !Arc::ptr_eq(&mine_ctx, &their_ctx) {
                    return Err(invalid_arg());
                }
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
                return self.long_write(|text, _, _, start, end| {
                    set_long_endpoint(start, end, endpoint, text.clamp(at));
                    Ok(())
                });
            }
            self.with_tree(|tree| {
                let other_range = other.upgrade_for_read(tree)?;
                let mut state = self.write_state();
                let mut range = upgrade_range(runs(&state)?, tree)?;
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
                let at = |character_index| WeakPosition {
                    node: id,
                    character_index,
                };
                Some(ActionData::SetTextSelection(TextSelection {
                    anchor: at(start),
                    focus: at(end),
                }))
            });
        }
        self.do_action(|range, tree| {
            let (target_node, target_tree) = tree.locate_node(range.node().id()).unwrap();
            ActionRequest {
                action: Action::SetTextSelection,
                target_tree,
                target_node,
                data: Some(ActionData::SetTextSelection(range.to_text_selection())),
            }
        })
    }

    fn AddToSelection(&self) -> Result<()> {
        Err(invalid_operation())
    }

    fn RemoveFromSelection(&self) -> Result<()> {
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
        safe_array_from_com_slice(&[])
    }
}
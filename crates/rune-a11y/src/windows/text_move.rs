//! Text-unit movement and endpoint conversion helpers for [`super::text::PlatformRange`].

#![allow(non_upper_case_globals)]

use windows::{Win32::UI::Accessibility::*, core::Result};

use crate::long_text::Unit;
use crate::text::{TextPosition as Position, TextRange as Range, WeakRange};
use crate::{A11yTree, NodeId, NodeRef};

use super::util::{element_not_available, invalid_arg};

/// Range backing either published `Role::TextRun` nodes or a long text field's value.
#[derive(Clone, PartialEq)]
pub(crate) enum State {
    Runs(WeakRange),
    Long {
        node: NodeId,
        start: usize,
        end: usize,
    },
}

pub(crate) fn runs(state: &State) -> Result<&WeakRange> {
    match state {
        State::Runs(range) => Ok(range),
        State::Long { .. } => Err(invalid_arg()),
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

pub(crate) fn long_unit(unit: TextUnit) -> Result<Unit> {
    match unit {
        TextUnit_Character => Ok(Unit::Character),
        TextUnit_Word => Ok(Unit::Word),
        TextUnit_Line => Ok(Unit::Line),
        TextUnit_Paragraph => Ok(Unit::Paragraph),
        TextUnit_Format | TextUnit_Page | TextUnit_Document => Ok(Unit::Document),
        _ => Err(invalid_arg()),
    }
}

pub(crate) fn upgrade_range<'a>(weak: &WeakRange, tree: &'a A11yTree) -> Result<Range<'a>> {
    weak.upgrade(tree).ok_or_else(element_not_available)
}

pub(crate) fn upgrade_range_node<'a>(weak: &WeakRange, tree: &'a A11yTree) -> Result<NodeRef<'a>> {
    weak.upgrade_node(tree).ok_or_else(element_not_available)
}

pub(crate) fn weak_comparable_position_from_endpoint(
    range: &WeakRange,
    endpoint: TextPatternRangeEndpoint,
) -> Result<&(Vec<usize>, usize)> {
    match endpoint {
        TextPatternRangeEndpoint_Start => Ok(range.start_comparable()),
        TextPatternRangeEndpoint_End => Ok(range.end_comparable()),
        _ => Err(invalid_arg()),
    }
}

pub(crate) fn position_from_endpoint<'a>(
    range: &Range<'a>,
    endpoint: TextPatternRangeEndpoint,
) -> Result<Position<'a>> {
    match endpoint {
        TextPatternRangeEndpoint_Start => Ok(range.start()),
        TextPatternRangeEndpoint_End => Ok(range.end()),
        _ => Err(invalid_arg()),
    }
}

pub(crate) fn set_endpoint_position<'a>(
    range: &mut Range<'a>,
    endpoint: TextPatternRangeEndpoint,
    pos: Position<'a>,
) -> Result<()> {
    match endpoint {
        TextPatternRangeEndpoint_Start => range.set_start(pos),
        TextPatternRangeEndpoint_End => range.set_end(pos),
        _ => return Err(invalid_arg()),
    }
    Ok(())
}

pub(crate) fn back_to_unit_start(start: Position<'_>, unit: TextUnit) -> Result<Position<'_>> {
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

fn move_forward_to_start(pos: Position<'_>, unit: TextUnit) -> Result<Position<'_>> {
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

pub(crate) fn move_forward_to_end(pos: Position<'_>, unit: TextUnit) -> Result<Position<'_>> {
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

fn move_backward(pos: Position<'_>, unit: TextUnit) -> Result<Position<'_>> {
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
) -> Result<(Position<'_>, i32)> {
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

pub(crate) fn uia_catch<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(element_not_available()))
}
impl super::node::PlatformNode {
    fn resolve_with_context_for_text_pattern<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &std::sync::Arc<super::context::Context>) -> Result<T>,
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

    fn resolve_for_text_pattern<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    {
        self.resolve_with_context_for_text_pattern(|node, _| f(node))
    }

    fn long_range(
        &self,
        f: impl FnOnce(crate::long_text::Text<'_>, &crate::TextSelection) -> (usize, usize),
    ) -> Result<Option<ITextRangeProvider>> {
        self.resolve_with_context(|node, context| {
            context.mark_tree_traversed();
            Ok(crate::long_text::long_text(&node).map(|(text, selection)| {
                let (a, b) = f(text, selection);
                let (a, b) = (text.clamp(a.min(b)), text.clamp(a.max(b)));
                super::text::PlatformRange::new_long(&self.context, node.id(), a, b).into()
            }))
        })
    }

    pub(crate) fn text_get_selection(&self) -> Result<*mut windows::Win32::System::Com::SAFEARRAY> {
        use windows::core::{IUnknown, Interface};
        if let Some(range) =
            self.long_range(|_, s| (s.anchor.character_index, s.focus.character_index))?
        {
            return super::util::safe_array_from_com_slice(&[range.cast::<IUnknown>()?]);
        }
        self.resolve_for_text_pattern(|node| {
            if let Some(range) = node.text_selection() {
                let platform_range: ITextRangeProvider =
                    super::text::PlatformRange::new(&self.context, range).into();
                let iunknown: IUnknown = platform_range.cast()?;
                super::util::safe_array_from_com_slice(&[iunknown])
            } else {
                Ok(std::ptr::null_mut())
            }
        })
    }

    pub(crate) fn text_range_from_point(&self, point: &UiaPoint) -> Result<ITextRangeProvider> {
        let hit = uia_catch(|| {
            self.resolve_with_context(|node, context| {
                context.mark_tree_traversed();
                Ok(crate::long_text::long_text(&node).map(|(text, s)| {
                    let client_top_left = context.client_top_left();
                    let pt = crate::Point::new(point.x - client_top_left.x, point.y - client_top_left.y);
                    let pt = node.transform().inverse() * pt;
                    let at = crate::long_text::byte_at_point(&node, text, pt, false)
                        .unwrap_or_else(|| text.clamp(s.focus.character_index));
                    super::text::PlatformRange::new_long(&self.context, node.id(), at, at).into()
                }))
            })
        })?;
        if let Some(range) = hit {
            return Ok(range);
        }
        self.resolve_with_context_for_text_pattern(|node, context| {
            let client_top_left = context.client_top_left();
            let point = crate::Point::new(point.x - client_top_left.x, point.y - client_top_left.y);
            let point = node.transform().inverse() * point;
            let pos = node.text_position_at_point(point);
            Ok(super::text::PlatformRange::new(&self.context, pos.to_degenerate_range()).into())
        })
    }

    pub(crate) fn text_document_range(&self) -> Result<ITextRangeProvider> {
        if let Some(range) = self.long_range(|text, _| (0, text.len()))? {
            return Ok(range);
        }
        self.resolve_for_text_pattern(|node| {
            Ok(super::text::PlatformRange::new(&self.context, node.document_range()).into())
        })
    }

    pub(crate) fn text_supported_selection(&self) -> Result<SupportedTextSelection> {
        if self.long_range(|_, _| (0, 0))?.is_some() {
            return Ok(SupportedTextSelection_Single);
        }
        self.resolve_for_text_pattern(|node| {
            if node.has_text_selection() {
                Ok(SupportedTextSelection_Single)
            } else {
                Ok(SupportedTextSelection_None)
            }
        })
    }

    pub(crate) fn text_get_caret_range(
        &self,
        is_active: *mut windows::core::BOOL,
    ) -> Result<ITextRangeProvider> {
        uia_catch(|| {
            let long_caret = self.resolve_with_context(|node, context| {
                context.mark_tree_traversed();
                Ok(crate::long_text::long_text(&node).map(|(text, s)| {
                    if !is_active.is_null() {
                        // SAFETY: COM caller provides a valid writable `BOOL` out-pointer.
                        unsafe { *is_active = node.is_focused().into() };
                    }
                    let at = text.clamp(s.focus.character_index);
                    super::text::PlatformRange::new_long(&self.context, node.id(), at, at).into()
                }))
            })?;
            if let Some(range) = long_caret {
                return Ok(range);
            }
            self.resolve_for_text_pattern(|node| {
                if !is_active.is_null() {
                    // SAFETY: COM caller provides a valid writable `BOOL` out-pointer.
                    unsafe { *is_active = node.is_focused().into() };
                }
                let pos = node
                    .text_selection_focus()
                    .unwrap_or_else(|| node.document_start());
                Ok(super::text::PlatformRange::new(&self.context, pos.to_degenerate_range()).into())
            })
        })
    }
}

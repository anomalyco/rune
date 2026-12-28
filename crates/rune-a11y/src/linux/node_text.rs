//! AT-SPI2 `Text` interface implementation over both `TextRun` ranges and shared
//! [`crate::long_text`], plus zero-`phf` text attribute resolution.

use rune_core::fx::{FxBuildHasher, FxHashMap};

use crate::geometry::{Point, Rect};
use crate::long_text::{
    Text as LongText, Unit, bounding_boxes as long_bounding_boxes,
    byte_at_point as long_byte_at_point, content_key as long_content_key,
    drawn_state as long_drawn_state, highlight_run_at as long_highlight_run_at, long_text,
    spelling_run_at as long_spelling_run_at,
};
use crate::roles::{Action, ActionData, ActionRequest, TextEdit, TextPosition, TextSelection};
use crate::text::{TextPosition as TreeTextPosition, TextRange};
use crate::tree::{A11yTree, NodeRef};

use super::context::AdapterContext;
use super::node::PlatformNode;
use super::wire::{
    AtspiRect, CoordType, Error, Granularity, Result, ScrollType, atspi_scroll_type_to_scroll_hint,
};
use super::wrapper::NodeWrapper;

const TEXT_ATTRIBUTE_NAMES: [&str; 3] = ["language", "invalid", "mark"];

fn text_attribute_by_name(node: &NodeRef<'_>, name: &str) -> Option<String> {
    match name {
        "language" => node.language().map(String::from),
        "invalid" => node.data().is_spelling_error().then(|| "spelling".into()),
        "mark" => node.is_marked_text().then(|| "true".into()),
        _ => None,
    }
}

fn to_atspi_offset(index: usize) -> Result<i32> {
    i32::try_from(index).map_err(|_| Error::TooManyCharacters)
}

fn node_usv_count(node: &NodeRef<'_>) -> usize {
    if let Some((text, _)) = long_text(node) {
        text.usv_count_with(long_content_key(node))
    } else {
        node.document_range().end().to_global_usv_index()
    }
}

fn editable_offset(offset: i32, len: usize) -> Option<usize> {
    usize::try_from(offset).ok().filter(|&at| at <= len)
}

fn editable_range(start: i32, end: i32, len: usize) -> Option<(usize, usize)> {
    let from = editable_offset(start, len)?;
    let to = if end == -1 { len } else { editable_offset(end, len)? };
    (from <= to).then_some((from, to))
}

fn long_usv_span(text: LongText<'_>, a: usize, b: usize, key: u64) -> (usize, usize) {
    let (start, len) = text.usv_span_with(a, b, key);
    (start, start + len)
}

fn long_byte_at_offset(text: LongText<'_>, offset: i32, key: u64) -> Option<usize> {
    text.checked_from_usv_with(usize::try_from(offset).ok()?, key)
}

fn long_byte_range_from_offsets(text: LongText<'_>, start: i32, end: i32, key: u64) -> Option<(usize, usize)> {
    let a = long_byte_at_offset(text, start, key)?;
    let b = if end == -1 { text.len() } else { long_byte_at_offset(text, end, key)? };
    Some((if a >= b { b } else { a }, b))
}

fn long_range_at_offset(
    node: &NodeRef<'_>,
    text: LongText<'_>,
    offset: i32,
    granularity: Granularity,
    key: u64,
) -> Result<(usize, usize)> {
    let at = long_byte_at_offset(text, offset, key).ok_or(Error::IndexOutOfRange)?;
    match granularity {
        Granularity::Char => Ok((at, if at == text.len() { at } else { text.next(at, Unit::Character) })),
        Granularity::Word => { let s = text.start_of(at, Unit::Word); Ok((s, text.next(s, Unit::Word))) }
        Granularity::Line => { let state = long_drawn_state(node, text); Ok(text.range_at_offset(at, Unit::Line, &state)) }
        Granularity::Paragraph => { let s = text.start_of(at, Unit::Paragraph); Ok((s, text.next(s, Unit::Paragraph))) }
        Granularity::Sentence => Err(Error::UnsupportedTextGranularity),
    }
}

fn text_position_from_offset<'a>(node: &NodeRef<'a>, offset: i32) -> Option<TreeTextPosition<'a>> {
    node.text_position_from_global_usv_index(usize::try_from(offset).ok()?)
}

fn text_range_from_offset<'a>(node: &NodeRef<'a>, offset: i32, granularity: Granularity) -> Result<TextRange<'a>> {
    let start_offset = text_position_from_offset(node, offset).ok_or(Error::IndexOutOfRange)?;
    let start = match granularity {
        Granularity::Char => start_offset,
        Granularity::Line if start_offset.is_line_start() => start_offset,
        Granularity::Line => start_offset.backward_to_line_start(),
        Granularity::Paragraph if start_offset.is_paragraph_start() => start_offset,
        Granularity::Paragraph => start_offset.backward_to_paragraph_start(),
        Granularity::Sentence => return Err(Error::UnsupportedTextGranularity),
        Granularity::Word if start_offset.is_word_start() => start_offset,
        Granularity::Word => start_offset.backward_to_word_start(),
    };
    let end = match granularity {
        Granularity::Char if start_offset.is_document_end() => start_offset,
        Granularity::Char => start.forward_to_character_end(),
        Granularity::Line => start.forward_to_line_end(),
        Granularity::Paragraph => start.forward_to_paragraph_end(),
        Granularity::Sentence => return Err(Error::UnsupportedTextGranularity),
        Granularity::Word => start.forward_to_word_end(),
    };
    let mut range = start.to_degenerate_range();
    range.set_end(end);
    Ok(range)
}

fn text_range_from_offsets<'a>(node: &NodeRef<'a>, start_offset: i32, end_offset: i32) -> Option<TextRange<'a>> {
    let start = text_position_from_offset(node, start_offset)?;
    let end = if end_offset == -1 { node.document_range().end() } else { text_position_from_offset(node, end_offset)? };
    let mut range = start.to_degenerate_range();
    range.set_end(end);
    Some(range)
}

fn text_range_bounds_from_offsets(node: &NodeRef<'_>, start_offset: i32, end_offset: i32) -> Option<Rect> {
    text_range_from_offsets(node, start_offset, end_offset)?.bounding_boxes().into_iter().reduce(|a, b| a.union(b))
}

impl PlatformNode {
    fn resolve_for_text_with_context<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &'a A11yTree, &AdapterContext) -> Result<T>,
    {
        self.resolve_with_context(|node, tree, context| {
            if NodeWrapper(&node).supports_text() { f(node, tree, context) } else { Err(Error::UnsupportedInterface) }
        })
    }

    fn resolve_for_text<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    {
        self.resolve_for_text_with_context(|node, _, _| f(node))
    }

    pub(crate) fn character_count(&self) -> Result<i32> {
        self.resolve_for_text(|node| {
            if let Some((text, _)) = long_text(&node) {
                return to_atspi_offset(text.usv_count_with(long_content_key(&node)));
            }
            to_atspi_offset(node.document_range().end().to_global_usv_index())
        })
    }

    pub(crate) fn caret_offset(&self) -> Result<i32> {
        self.resolve_for_text(|node| {
            if let Some((text, sel)) = long_text(&node) {
                return to_atspi_offset(text.usv_with(sel.focus.character_index, long_content_key(&node)));
            }
            node.text_selection_focus().map_or(Ok(-1), |f| to_atspi_offset(f.to_global_usv_index()))
        })
    }

    pub(crate) fn string_at_offset(&self, offset: i32, granularity: Granularity) -> Result<(String, i32, i32)> {
        self.resolve_for_text(|node| {
            if let Some((text, _)) = long_text(&node) {
                let key = long_content_key(&node);
                let (a, b) = long_range_at_offset(&node, text, offset, granularity, key)?;
                let (start, end) = long_usv_span(text, a, b, key);
                return Ok((text.slice(a, b).to_string(), to_atspi_offset(start)?, to_atspi_offset(end)?));
            }
            let range = text_range_from_offset(&node, offset, granularity)?;
            Ok((
                range.text(),
                to_atspi_offset(range.start().to_global_usv_index())?,
                to_atspi_offset(range.end().to_global_usv_index())?,
            ))
        })
    }

    pub(crate) fn text(&self, start_offset: i32, end_offset: i32) -> Result<String> {
        self.resolve_for_text(|node| {
            if let Some((text, _)) = long_text(&node) {
                let (a, b) = long_byte_range_from_offsets(text, start_offset, end_offset, long_content_key(&node))
                    .ok_or(Error::IndexOutOfRange)?;
                return Ok(text.slice(a, b).to_string());
            }
            Ok(text_range_from_offsets(&node, start_offset, end_offset).ok_or(Error::IndexOutOfRange)?.text())
        })
    }

    pub(crate) fn set_caret_offset(&self, offset: i32) -> Result<bool> {
        self.resolve_for_text_with_context(|node, tree, context| {
            let (target_node, target_tree) = tree.locate_node(node.id()).ok_or(Error::Defunct)?;
            let selection = if let Some((text, _)) = long_text(&node) {
                let byte = long_byte_at_offset(text, offset, long_content_key(&node)).ok_or(Error::IndexOutOfRange)?;
                let pos = TextPosition { node: target_node, character_index: byte };
                TextSelection { anchor: pos, focus: pos }
            } else {
                text_position_from_offset(&node, offset)
                    .ok_or(Error::IndexOutOfRange)?
                    .to_degenerate_range()
                    .to_text_selection()
            };
            context.do_action(ActionRequest {
                action: Action::SetTextSelection,
                target_tree,
                target_node,
                data: Some(ActionData::SetTextSelection(selection)),
            });
            Ok(true)
        })
    }

    pub(crate) fn text_attribute_value(&self, offset: i32, attribute_name: &str) -> Result<String> {
        self.resolve_for_text(|node| {
            if let Some((text, _)) = long_text(&node) {
                let at = long_byte_at_offset(text, offset, long_content_key(&node)).ok_or(Error::IndexOutOfRange)?;
                if attribute_name == "invalid" {
                    let state = long_drawn_state(&node, text);
                    if long_spelling_run_at(&state.lines, text.len(), at).2 {
                        return Ok("spelling".into());
                    }
                } else if attribute_name == "mark" {
                    let state = long_drawn_state(&node, text);
                    if long_highlight_run_at(&state.lines, text.len(), at).2 {
                        return Ok("true".into());
                    }
                }
                return Ok(text_attribute_by_name(&node, attribute_name).unwrap_or_default());
            }
            let pos = text_position_from_offset(&node, offset).ok_or(Error::IndexOutOfRange)?;
            Ok(text_attribute_by_name(pos.inner_node(), attribute_name).unwrap_or_default())
        })
    }

    pub(crate) fn text_attributes(&self, offset: i32) -> Result<(FxHashMap<&'static str, String>, i32, i32)> {
        self.text_attribute_run(offset, false)
    }

    pub(crate) fn default_text_attributes(&self) -> Result<FxHashMap<&'static str, String>> {
        self.resolve_for_text(|node| {
            let mut result = FxHashMap::with_capacity_and_hasher(TEXT_ATTRIBUTE_NAMES.len(), FxBuildHasher);
            for name in TEXT_ATTRIBUTE_NAMES {
                if let Some(value) = text_attribute_by_name(&node, name) {
                    result.insert(name, value);
                }
            }
            Ok(result)
        })
    }

    pub(crate) fn character_extents(&self, offset: i32, coord_type: CoordType) -> Result<AtspiRect> {
        self.resolve_for_text_with_context(|node, _, context| {
            let bounds = if let Some((text, _)) = long_text(&node) {
                let (a, b) = long_range_at_offset(&node, text, offset, Granularity::Char, long_content_key(&node))?;
                long_bounding_boxes(&node, text, a, b).into_iter().next()
            } else {
                text_range_from_offset(&node, offset, Granularity::Char)?.bounding_boxes().into_iter().next()
            };
            if let Some(bounds) = bounds {
                let wb = context.read_root_window_bounds();
                let origin = wb.tree_point_to_atspi_point(bounds.origin(), Some(node), coord_type);
                Ok(bounds.with_origin(origin).into())
            } else {
                Ok(AtspiRect::INVALID)
            }
        })
    }

    pub(crate) fn offset_at_point(&self, x: i32, y: i32, coord_type: CoordType) -> Result<i32> {
        self.resolve_for_text_with_context(|node, _, context| {
            let wb = context.read_root_window_bounds();
            let pt = wb.atspi_point_to_tree_point(Point::new(f64::from(x), f64::from(y)), Some(node), coord_type);
            let pt = node.transform().inverse() * pt;
            if let Some((text, _)) = long_text(&node) {
                return match long_byte_at_point(&node, text, pt, false) {
                    Some(byte) => to_atspi_offset(text.usv_with(byte, long_content_key(&node))),
                    None => Ok(-1),
                };
            }
            to_atspi_offset(node.text_position_at_point(pt).to_global_usv_index())
        })
    }

    pub(crate) fn n_selections(&self) -> Result<i32> {
        self.resolve_for_text(|node| {
            if let Some((text, sel)) = long_text(&node) {
                return Ok(i32::from(text.clamp(sel.anchor.character_index) != text.clamp(sel.focus.character_index)));
            }
            Ok(i32::from(node.text_selection().is_some_and(|r| !r.is_degenerate())))
        })
    }

    pub(crate) fn selection(&self, selection_num: i32) -> Result<(i32, i32)> {
        if selection_num != 0 { return Ok((-1, -1)); }
        self.resolve_for_text(|node| {
            if let Some((text, sel)) = long_text(&node) {
                let (a, b) = (text.clamp(sel.anchor.character_index), text.clamp(sel.focus.character_index));
                if a == b { return Ok((-1, -1)); }
                let (start, end) = long_usv_span(text, a, b, long_content_key(&node));
                return Ok((to_atspi_offset(start)?, to_atspi_offset(end)?));
            }
            node.text_selection().filter(|r| !r.is_degenerate()).map_or(Ok((-1, -1)), |r| {
                Ok((to_atspi_offset(r.start().to_global_usv_index())?, to_atspi_offset(r.end().to_global_usv_index())?))
            })
        })
    }

    pub(crate) fn add_selection(&self, start_offset: i32, end_offset: i32) -> Result<bool> {
        self.set_selection(0, start_offset, end_offset)
    }

    pub(crate) fn remove_selection(&self, selection_num: i32) -> Result<bool> {
        if selection_num != 0 { return Ok(false); }
        self.resolve_for_text_with_context(|node, tree, context| {
            let (target_node, target_tree) = tree.locate_node(node.id()).ok_or(Error::Defunct)?;
            let selection = if let Some((text, sel)) = long_text(&node) {
                let pos = TextPosition { node: target_node, character_index: text.clamp(sel.focus.character_index) };
                TextSelection { anchor: pos, focus: pos }
            } else {
                node.text_selection_focus()
                    .unwrap_or_else(|| node.document_range().start())
                    .to_degenerate_range()
                    .to_text_selection()
            };
            context.do_action(ActionRequest {
                action: Action::SetTextSelection,
                target_tree,
                target_node,
                data: Some(ActionData::SetTextSelection(selection)),
            });
            Ok(true)
        })
    }

    pub(crate) fn set_selection(&self, selection_num: i32, start_offset: i32, end_offset: i32) -> Result<bool> {
        if selection_num != 0 { return Ok(false); }
        self.resolve_for_text_with_context(|node, tree, context| {
            let (target_node, target_tree) = tree.locate_node(node.id()).ok_or(Error::Defunct)?;
            let selection = if let Some((text, _)) = long_text(&node) {
                let key = long_content_key(&node);
                let anchor = long_byte_at_offset(text, start_offset, key).ok_or(Error::IndexOutOfRange)?;
                let focus = if end_offset == -1 {
                    text.len()
                } else {
                    long_byte_at_offset(text, end_offset, key).ok_or(Error::IndexOutOfRange)?
                };
                TextSelection {
                    anchor: TextPosition { node: target_node, character_index: anchor },
                    focus: TextPosition { node: target_node, character_index: focus },
                }
            } else {
                let anchor = text_position_from_offset(&node, start_offset).ok_or(Error::IndexOutOfRange)?;
                let focus = if end_offset == -1 {
                    node.document_range().end()
                } else {
                    text_position_from_offset(&node, end_offset).ok_or(Error::IndexOutOfRange)?
                };
                TextSelection { anchor: anchor.to_raw(), focus: focus.to_raw() }
            };
            context.do_action(ActionRequest {
                action: Action::SetTextSelection,
                target_tree,
                target_node,
                data: Some(ActionData::SetTextSelection(selection)),
            });
            Ok(true)
        })
    }

    pub(crate) fn range_extents(&self, start_offset: i32, end_offset: i32, coord_type: CoordType) -> Result<AtspiRect> {
        self.resolve_for_text_with_context(|node, _, context| {
            let rect = if let Some((text, _)) = long_text(&node) {
                long_byte_range_from_offsets(text, start_offset, end_offset, long_content_key(&node))
                    .and_then(|(a, b)| long_bounding_boxes(&node, text, a, b).into_iter().reduce(|a, b| a.union(b)))
            } else {
                text_range_bounds_from_offsets(&node, start_offset, end_offset)
            };
            if let Some(rect) = rect {
                let wb = context.read_root_window_bounds();
                let origin = wb.tree_point_to_atspi_point(rect.origin(), Some(node), coord_type);
                Ok(rect.with_origin(origin).into())
            } else {
                Ok(AtspiRect::INVALID)
            }
        })
    }

    pub(crate) fn text_attribute_run(
        &self,
        offset: i32,
        include_defaults: bool,
    ) -> Result<(FxHashMap<&'static str, String>, i32, i32)> {
        self.resolve_for_text(|node| {
            if let Some((text, _)) = long_text(&node) {
                let key = long_content_key(&node);
                let at = long_byte_at_offset(text, offset, key).ok_or(Error::IndexOutOfRange)?;
                let state = long_drawn_state(&node, text);
                let (sp_a, sp_b, is_err) = long_spelling_run_at(&state.lines, text.len(), at);
                let (hl_a, hl_b, is_hl) = long_highlight_run_at(&state.lines, text.len(), at);
                let (span_a, span_b) = (sp_a.max(hl_a), sp_b.min(hl_b));
                let mut result = FxHashMap::default();
                if include_defaults {
                    for name in TEXT_ATTRIBUTE_NAMES {
                        if let Some(value) = text_attribute_by_name(&node, name) {
                            result.insert(name, value);
                        }
                    }
                }
                if is_err && (include_defaults || !node.data().is_spelling_error()) {
                    result.insert("invalid", "spelling".into());
                }
                if is_hl && (include_defaults || !node.data().is_highlighted()) {
                    result.insert("mark", "true".into());
                }
                let (usv_start, usv_end) = long_usv_span(text, span_a, span_b, key);
                return Ok((result, to_atspi_offset(usv_start)?, to_atspi_offset(usv_end)?));
            }
            let pos = text_position_from_offset(&node, offset).ok_or(Error::IndexOutOfRange)?;
            let mut result = FxHashMap::with_capacity_and_hasher(TEXT_ATTRIBUTE_NAMES.len(), FxBuildHasher);
            for name in TEXT_ATTRIBUTE_NAMES {
                if let Some(value) = text_attribute_by_name(pos.inner_node(), name) {
                    if !include_defaults && text_attribute_by_name(&node, name).as_ref() == Some(&value) {
                        continue;
                    }
                    result.insert(name, value);
                }
            }
            let start = if pos.is_format_start() { pos } else { pos.backward_to_format_start() };
            let end = pos.forward_to_format_end();
            let (mut run_start, mut run_end, cur) = (start.to_global_usv_index(), end.to_global_usv_index(), pos.to_global_usv_index());
            let want_spelling = pos.inner_node().data().is_spelling_error();
            let want_highlighted = pos.inner_node().is_marked_text();
            let want_lang = pos.inner_node().language();
            let mut fmt_range = pos.to_degenerate_range();
            fmt_range.set_start(start);
            fmt_range.set_end(end);
            let (mut at, mut past_cur) = (run_start, false);
            fmt_range.traverse_text::<_, ()>(|run_node, slice| {
                let next = at + slice.chars().count();
                let matches = run_node.data().is_spelling_error() == want_spelling && run_node.is_marked_text() == want_highlighted && run_node.language() == want_lang;
                if !past_cur {
                    if next <= cur {
                        if !matches { run_start = next; }
                    } else {
                        past_cur = true;
                        if matches { run_end = next; } else { run_end = at; return Some(()); }
                    }
                } else if matches {
                    run_end = next;
                } else {
                    run_end = at;
                    return Some(());
                }
                at = next;
                None
            });
            Ok((result, to_atspi_offset(run_start)?, to_atspi_offset(run_end)?))
        })
    }

    pub(crate) fn scroll_substring_to(&self, start_offset: i32, end_offset: i32, scroll_type: ScrollType) -> Result<bool> {
        self.resolve_for_text_with_context(|node, tree, context| {
            let target_id = if let Some((text, _)) = long_text(&node) {
                if long_byte_range_from_offsets(text, start_offset, end_offset, long_content_key(&node)).is_none() {
                    return Ok(false);
                }
                node.id()
            } else {
                let Some(range) = text_range_from_offsets(&node, start_offset, end_offset) else { return Ok(false); };
                let pos = if matches!(scroll_type, ScrollType::BottomRight | ScrollType::BottomEdge | ScrollType::RightEdge) {
                    range.end()
                } else {
                    range.start()
                };
                pos.inner_node().id()
            };
            let (target_node, target_tree) = tree.locate_node(target_id).ok_or(Error::Defunct)?;
            context.do_action(ActionRequest {
                action: Action::ScrollIntoView,
                target_tree,
                target_node,
                data: atspi_scroll_type_to_scroll_hint(scroll_type).map(ActionData::ScrollHint),
            });
            Ok(true)
        })
    }

    pub(crate) fn scroll_substring_to_point(
        &self,
        start_offset: i32,
        end_offset: i32,
        coord_type: CoordType,
        x: i32,
        y: i32,
    ) -> Result<bool> {
        self.resolve_for_text_with_context(|node, tree, context| {
            let wb = context.read_root_window_bounds();
            let target_point = wb.atspi_point_to_tree_point(Point::new(f64::from(x), f64::from(y)), Some(node), coord_type);
            let rect = if let Some((text, _)) = long_text(&node) {
                long_byte_range_from_offsets(text, start_offset, end_offset, long_content_key(&node))
                    .and_then(|(a, b)| long_bounding_boxes(&node, text, a, b).into_iter().reduce(|a, b| a.union(b)))
            } else {
                text_range_bounds_from_offsets(&node, start_offset, end_offset)
            };
            let Some(rect) = rect else { return Ok(false); };
            let point = Point::new(target_point.x - rect.x0, target_point.y - rect.y0);
            let (target_node, target_tree) = tree.locate_node(node.id()).ok_or(Error::Defunct)?;
            context.do_action(ActionRequest {
                action: Action::ScrollToPoint,
                target_tree,
                target_node,
                data: Some(ActionData::ScrollToPoint(point)),
            });
            Ok(true)
        })
    }

    fn resolve_for_editable_text<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &'a A11yTree, &AdapterContext) -> Result<T>,
    {
        self.resolve_with_context(|node, tree, context| {
            if NodeWrapper(&node).supports_editable_text() {
                f(node, tree, context)
            } else {
                Err(Error::UnsupportedInterface)
            }
        })
    }

    pub(crate) fn insert_text(&self, position: i32, text: &str, length: i32) -> Result<bool> {
        self.resolve_for_editable_text(|node, tree, context| {
            if node.is_disabled() || node.is_read_only() || node.is_password_input() {
                return Ok(false);
            }
            let Some(at) = editable_offset(position, node_usv_count(&node)) else {
                return Ok(false);
            };
            let slice = if length < 0 {
                text
            } else {
                let len = (length as usize).min(text.len());
                &text[..text.floor_char_boundary(len)]
            };
            let (target_node, target_tree) = tree.locate_node(node.id()).ok_or(Error::Defunct)?;
            context.do_action(ActionRequest {
                action: Action::ReplaceSelectedText,
                target_tree,
                target_node,
                data: Some(ActionData::Edit(TextEdit::Insert(at, slice.into()))),
            });
            Ok(true)
        })
    }

    pub(crate) fn delete_text(&self, start_pos: i32, end_pos: i32) -> Result<bool> {
        self.resolve_for_editable_text(|node, tree, context| {
            if node.is_disabled() || node.is_read_only() || node.is_password_input() {
                return Ok(false);
            }
            let Some((from, to)) = editable_range(start_pos, end_pos, node_usv_count(&node)) else {
                return Ok(false);
            };
            let (target_node, target_tree) = tree.locate_node(node.id()).ok_or(Error::Defunct)?;
            context.do_action(ActionRequest {
                action: Action::ReplaceSelectedText,
                target_tree,
                target_node,
                data: Some(ActionData::Edit(TextEdit::Delete(from, to))),
            });
            Ok(true)
        })
    }

    pub(crate) fn copy_text(&self, start_pos: i32, end_pos: i32) -> Result<()> {
        self.resolve_for_editable_text(|node, tree, context| {
            if node.is_disabled() || node.is_password_input() {
                return Ok(());
            }
            let Some((from, to)) = editable_range(start_pos, end_pos, node_usv_count(&node)) else {
                return Ok(());
            };
            let (target_node, target_tree) = tree.locate_node(node.id()).ok_or(Error::Defunct)?;
            context.do_action(ActionRequest {
                action: Action::ReplaceSelectedText,
                target_tree,
                target_node,
                data: Some(ActionData::Edit(TextEdit::Copy(from, to))),
            });
            Ok(())
        })
    }

    pub(crate) fn cut_text(&self, start_pos: i32, end_pos: i32) -> Result<bool> {
        self.resolve_for_editable_text(|node, tree, context| {
            if node.is_disabled() || node.is_read_only() || node.is_password_input() {
                return Ok(false);
            }
            let Some((from, to)) = editable_range(start_pos, end_pos, node_usv_count(&node)) else {
                return Ok(false);
            };
            let (target_node, target_tree) = tree.locate_node(node.id()).ok_or(Error::Defunct)?;
            context.do_action(ActionRequest {
                action: Action::ReplaceSelectedText,
                target_tree,
                target_node,
                data: Some(ActionData::Edit(TextEdit::Cut(from, to))),
            });
            Ok(true)
        })
    }

    pub(crate) fn paste_text(&self, position: i32) -> Result<bool> {
        self.resolve_for_editable_text(|node, tree, context| {
            if node.is_disabled() || node.is_read_only() || node.is_password_input() {
                return Ok(false);
            }
            let Some(at) = editable_offset(position, node_usv_count(&node)) else {
                return Ok(false);
            };
            let (target_node, target_tree) = tree.locate_node(node.id()).ok_or(Error::Defunct)?;
            context.do_action(ActionRequest {
                action: Action::ReplaceSelectedText,
                target_tree,
                target_node,
                data: Some(ActionData::Edit(TextEdit::Paste(at))),
            });
            Ok(true)
        })
    }
}

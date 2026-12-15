//! Granularity-based text traversal for both `Role::TextRun` fields and `>64 KiB` long-text fields.

#![forbid(unsafe_code)]

use crate::long_text::{Unit as LongUnit, drawn_state, long_text, long_text_selection};
use crate::roles::TextSelection;
use crate::tree::NodeRef;

use super::util::{
    MOVEMENT_GRANULARITY_CHARACTER, MOVEMENT_GRANULARITY_LINE, MOVEMENT_GRANULARITY_PARAGRAPH,
    MOVEMENT_GRANULARITY_WORD,
};

pub(crate) fn traverse_text_runs(
    node: &NodeRef<'_>,
    granularity: i32,
    forward: bool,
    extend_selection: bool,
) -> Option<(TextSelection, (usize, usize))> {
    let current = node.text_selection_focus().unwrap_or_else(|| {
        let range = node.document_range();
        if forward { range.start() } else { range.end() }
    });
    if (forward && current.is_document_end()) || (!forward && current.is_document_start()) {
        return None;
    }
    let current = if forward {
        current.biased_to_start()
    } else {
        current.biased_to_end()
    };
    let (segment_start, segment_end) = match granularity {
        MOVEMENT_GRANULARITY_CHARACTER => {
            if forward {
                (current, current.forward_to_character_end())
            } else {
                (current.backward_to_character_start(), current)
            }
        }
        MOVEMENT_GRANULARITY_WORD => {
            if forward {
                let start = if current.is_word_start() {
                    current
                } else {
                    let start = current.forward_to_word_start();
                    if start.is_document_end() {
                        return None;
                    }
                    start
                };
                (start, start.forward_to_word_end())
            } else {
                let end = if current.is_line_end() || current.is_word_start() {
                    current
                } else {
                    let end = current.backward_to_word_start().biased_to_end();
                    if end.is_document_start() {
                        return None;
                    }
                    end
                };
                (end.backward_to_word_start(), end)
            }
        }
        MOVEMENT_GRANULARITY_LINE => {
            if forward {
                let start = if current.is_line_start() {
                    current
                } else {
                    let start = current.forward_to_line_start();
                    if start.is_document_end() {
                        return None;
                    }
                    start
                };
                (start, start.forward_to_line_end())
            } else {
                let end = if current.is_line_end() {
                    current
                } else {
                    let end = current.backward_to_line_start().biased_to_end();
                    if end.is_document_start() {
                        return None;
                    }
                    end
                };
                (end.backward_to_line_start(), end)
            }
        }
        MOVEMENT_GRANULARITY_PARAGRAPH => {
            if forward {
                let mut start = current;
                while start.is_paragraph_separator() {
                    start = start.forward_to_paragraph_start();
                }
                if start.is_document_end() {
                    return None;
                }
                let mut end = start.forward_to_paragraph_end();
                let prev = end.backward_to_character_start();
                if prev.is_paragraph_separator() {
                    end = prev;
                }
                (start, end)
            } else {
                let mut end = current;
                while !end.is_document_start()
                    && end.backward_to_character_start().is_paragraph_separator()
                {
                    end = end.backward_to_character_start();
                }
                if end.is_document_start() {
                    return None;
                }
                (end.backward_to_paragraph_start(), end)
            }
        }
        _ => return None,
    };
    if segment_start == segment_end {
        return None;
    }
    let focus = if forward { segment_end } else { segment_start };
    let anchor = if extend_selection {
        node.text_selection_anchor()
            .unwrap_or(if forward { segment_start } else { segment_end })
    } else {
        focus
    };
    Some((
        TextSelection {
            anchor: anchor.to_raw(),
            focus: focus.to_raw(),
        },
        (
            segment_start.to_global_utf16_index(),
            segment_end.to_global_utf16_index(),
        ),
    ))
}

pub(crate) fn traverse_long_text(
    node: &NodeRef<'_>,
    granularity: i32,
    forward: bool,
    extend_selection: bool,
) -> Option<(TextSelection, (usize, usize))> {
    let unit = match granularity {
        MOVEMENT_GRANULARITY_CHARACTER => LongUnit::Character,
        MOVEMENT_GRANULARITY_WORD => LongUnit::Word,
        MOVEMENT_GRANULARITY_LINE => LongUnit::Line,
        MOVEMENT_GRANULARITY_PARAGRAPH => LongUnit::Paragraph,
        _ => return None,
    };
    let (lt, sel) = long_text(node)?;
    let drawn = drawn_state(node, lt);
    let current = lt.clamp(sel.focus.character_index);
    if (forward && current == lt.len()) || (!forward && current == 0) {
        return None;
    }
    let (seg_start, seg_end) = if forward {
        match unit {
            LongUnit::Character => (current, lt.next_in(current, unit, &drawn.lines)),
            LongUnit::Word | LongUnit::Line | LongUnit::Paragraph => {
                let mut start = if lt.is_start_in(current, unit, &drawn) {
                    current
                } else {
                    lt.next_in(current, unit, &drawn.lines)
                };
                if unit == LongUnit::Paragraph {
                    while start < lt.len() && lt.0.as_bytes().get(start) == Some(&b'\n') {
                        start += 1;
                    }
                }
                if start >= lt.len() {
                    return None;
                }
                let mut end = lt.next_in(start, unit, &drawn.lines);
                if unit == LongUnit::Paragraph
                    && end > start
                    && lt.0.as_bytes().get(end - 1) == Some(&b'\n')
                {
                    end -= 1;
                }
                (start, end)
            }
            LongUnit::Document => return None,
        }
    } else {
        match unit {
            LongUnit::Character | LongUnit::Word | LongUnit::Line => {
                (lt.prev_in(current, unit, &drawn.lines), current)
            }
            LongUnit::Paragraph => {
                let mut end = current;
                while end > 0 && lt.0.as_bytes().get(end - 1) == Some(&b'\n') {
                    end -= 1;
                }
                if end == 0 {
                    return None;
                }
                (lt.prev_in(end, unit, &drawn.lines), end)
            }
            LongUnit::Document => return None,
        }
    };
    if seg_start == seg_end {
        return None;
    }
    let focus_byte = if forward { seg_end } else { seg_start };
    let anchor_byte = if extend_selection {
        lt.clamp(sel.anchor.character_index)
    } else {
        focus_byte
    };
    let (u16_start, u16_len) = lt.utf16_span_with(seg_start, seg_end, drawn.content_key);
    Some((
        long_text_selection(node.id(), anchor_byte, focus_byte),
        (u16_start, u16_start + u16_len),
    ))
}
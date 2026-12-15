//! Edit and selection granularity classification for macOS `AXSelectedTextChanged` metadata.

#![forbid(unsafe_code)]

use crate::long_text::{Text, Unit, drawn_state};
use crate::text::TextPosition;
use crate::{FilterResult, NodeId, NodeRef, Role};

use super::{
    TextEditType, TextSelectionChange, TextSelectionDirection, TextSelectionGranularity,
    TextStateChangeType,
};

fn text_run_filter(root_id: NodeId, node: &NodeRef<'_>) -> FilterResult {
    if node.id() == root_id || node.role() == Role::TextRun {
        FilterResult::Include
    } else {
        FilterResult::ExcludeNode
    }
}

pub(super) fn has_valid_text_run_selection(node: &NodeRef<'_>) -> bool {
    let Some(sel) = node.raw_text_selection() else {
        return false;
    };
    let root_id = node.id();
    let mut found_anchor = false;
    let mut found_focus = false;
    for run in node.filtered_children(move |n| text_run_filter(root_id, n)) {
        let (local, _) = run.locate();
        if local == sel.anchor.node {
            found_anchor = true;
        }
        if local == sel.focus.node {
            found_focus = true;
        }
        if found_anchor && found_focus {
            return true;
        }
    }
    false
}

pub(super) fn compare_text_runs(old_node: &NodeRef<'_>, new_node: &NodeRef<'_>) -> (bool, usize, usize) {
    let old_id = old_node.id();
    let new_id = new_node.id();
    let mut old_runs = old_node
        .filtered_children(move |n| text_run_filter(old_id, n))
        .map(|n| n.data().value().unwrap_or_default().as_bytes());
    let mut new_runs = new_node
        .filtered_children(move |n| text_run_filter(new_id, n))
        .map(|n| n.data().value().unwrap_or_default().as_bytes());

    let mut old_cur: &[u8] = &[];
    let mut new_cur: &[u8] = &[];
    let mut differs = false;
    loop {
        while old_cur.is_empty() {
            match old_runs.next() {
                Some(slice) => old_cur = slice,
                None => break,
            }
        }
        while new_cur.is_empty() {
            match new_runs.next() {
                Some(slice) => new_cur = slice,
                None => break,
            }
        }
        if old_cur.is_empty() || new_cur.is_empty() {
            if !old_cur.is_empty() || !new_cur.is_empty() {
                differs = true;
            }
            break;
        }
        let n = old_cur.len().min(new_cur.len());
        if old_cur[..n] != new_cur[..n] {
            differs = true;
            break;
        }
        old_cur = &old_cur[n..];
        new_cur = &new_cur[n..];
    }

    let old_usv = old_node.document_end().to_global_usv_index();
    let new_usv = new_node.document_end().to_global_usv_index();
    (differs || old_usv != new_usv, old_usv, new_usv)
}

pub(super) fn classify_edit(
    old_len: usize,
    new_len: usize,
    old_sel: Option<(usize, usize)>,
    new_sel: Option<(usize, usize)>,
    state_sync: bool,
    changed_focus: bool,
) -> TextSelectionChange {
    let (old_start, old_focus, old_sel_len) = match old_sel {
        Some((a, f)) => (a.min(f), f, a.abs_diff(f)),
        None => (0, 0, 0),
    };
    let new_focus = new_sel.map(|(_, f)| f);
    let remaining_after_sel = old_len.saturating_sub(old_sel_len);

    let (edit_type, direction, granularity) = if old_sel_len == 0 && new_len > old_len {
        let inserted = new_len - old_len;
        let edit_type = if inserted == 1 {
            TextEditType::Typing
        } else {
            TextEditType::Insert
        };
        let direction = match new_focus {
            Some(nf) if nf > old_focus => TextSelectionDirection::Next,
            Some(nf) if nf < old_focus => TextSelectionDirection::Previous,
            _ => TextSelectionDirection::Next,
        };
        let granularity = if inserted == 1 {
            TextSelectionGranularity::Character
        } else {
            TextSelectionGranularity::Unknown
        };
        (edit_type, direction, granularity)
    } else if new_len <= remaining_after_sel && new_len < old_len {
        let deleted = old_len - new_len;
        let direction = match new_focus {
            Some(nf) if nf < old_focus => TextSelectionDirection::Previous,
            Some(nf) if nf > old_focus => TextSelectionDirection::Next,
            _ => TextSelectionDirection::Unknown,
        };
        let granularity = if old_sel_len == 0 && deleted == 1 {
            TextSelectionGranularity::Character
        } else {
            TextSelectionGranularity::Unknown
        };
        (TextEditType::Delete, direction, granularity)
    } else if old_sel_len > 0 && new_len > remaining_after_sel {
        let inserted = new_len - remaining_after_sel;
        let edit_type = if inserted == 1 {
            TextEditType::Typing
        } else {
            TextEditType::Insert
        };
        let direction = match new_focus {
            Some(nf) if nf > old_start => TextSelectionDirection::Next,
            Some(nf) if nf < old_start => TextSelectionDirection::Previous,
            _ => TextSelectionDirection::Unknown,
        };
        let granularity = if inserted == 1 {
            TextSelectionGranularity::Character
        } else {
            TextSelectionGranularity::Unknown
        };
        (edit_type, direction, granularity)
    } else {
        let direction = match (old_sel, new_focus) {
            (Some(_), Some(nf)) if nf > old_focus => TextSelectionDirection::Next,
            (Some(_), Some(nf)) if nf < old_focus => TextSelectionDirection::Previous,
            _ => TextSelectionDirection::Unknown,
        };
        (
            TextEditType::Unknown,
            direction,
            TextSelectionGranularity::Unknown,
        )
    };

    TextSelectionChange {
        change_type: TextStateChangeType::Edit,
        direction,
        granularity,
        edit_type: Some(edit_type),
        state_sync,
        changed_focus,
    }
}

pub(super) fn classify_long_edit(
    old_text: Text<'_>,
    new_text: Text<'_>,
    old_anchor: usize,
    old_focus: usize,
    new_focus: usize,
    state_sync: bool,
    changed_focus: bool,
) -> TextSelectionChange {
    let old_len = old_text.len();
    let new_len = new_text.len();
    let old_start = old_anchor.min(old_focus);
    let old_sel_bytes = old_anchor.abs_diff(old_focus);
    let remaining_bytes = old_len.saturating_sub(old_sel_bytes);

    let (edit_type, direction, granularity) = if old_sel_bytes == 0 && new_len > old_len {
        let delta = new_len - old_len;
        let single_char = delta <= 4
            && new_focus >= old_focus
            && new_focus - old_focus == delta
            && new_text.slice(old_focus, new_focus).chars().count() == 1;
        let edit_type = if single_char {
            TextEditType::Typing
        } else {
            TextEditType::Insert
        };
        let direction = if new_focus < old_focus {
            TextSelectionDirection::Previous
        } else {
            TextSelectionDirection::Next
        };
        let granularity = if single_char {
            TextSelectionGranularity::Character
        } else {
            TextSelectionGranularity::Unknown
        };
        (edit_type, direction, granularity)
    } else if new_len <= remaining_bytes && new_len < old_len {
        let delta = old_len - new_len;
        let single_char = old_sel_bytes == 0
            && delta <= 4
            && old_focus >= new_focus
            && old_focus - new_focus == delta
            && old_text.slice(new_focus, old_focus).chars().count() == 1;
        let direction = if new_focus < old_focus {
            TextSelectionDirection::Previous
        } else if new_focus > old_focus {
            TextSelectionDirection::Next
        } else {
            TextSelectionDirection::Unknown
        };
        let granularity = if single_char {
            TextSelectionGranularity::Character
        } else {
            TextSelectionGranularity::Unknown
        };
        (TextEditType::Delete, direction, granularity)
    } else if old_sel_bytes > 0 && new_len > remaining_bytes {
        let delta = new_len - remaining_bytes;
        let single_char = delta <= 4
            && new_focus >= old_start
            && new_focus - old_start == delta
            && new_text.slice(old_start, new_focus).chars().count() == 1;
        let edit_type = if single_char {
            TextEditType::Typing
        } else {
            TextEditType::Insert
        };
        let direction = if new_focus > old_start {
            TextSelectionDirection::Next
        } else if new_focus < old_start {
            TextSelectionDirection::Previous
        } else {
            TextSelectionDirection::Unknown
        };
        let granularity = if single_char {
            TextSelectionGranularity::Character
        } else {
            TextSelectionGranularity::Unknown
        };
        (edit_type, direction, granularity)
    } else {
        let direction = if new_focus > old_focus {
            TextSelectionDirection::Next
        } else if new_focus < old_focus {
            TextSelectionDirection::Previous
        } else {
            TextSelectionDirection::Unknown
        };
        (
            TextEditType::Unknown,
            direction,
            TextSelectionGranularity::Unknown,
        )
    };

    TextSelectionChange {
        change_type: TextStateChangeType::Edit,
        direction,
        granularity,
        edit_type: Some(edit_type),
        state_sync,
        changed_focus,
    }
}

pub(super) fn selection_direction(
    old_anchor: usize,
    old_focus: usize,
    new_anchor: usize,
    new_focus: usize,
    doc_len: usize,
) -> TextSelectionDirection {
    let old_is_caret = old_anchor == old_focus;
    let new_is_caret = new_anchor == new_focus;
    let old_start = old_anchor.min(old_focus);
    let old_end = old_anchor.max(old_focus);
    let new_start = new_anchor.min(new_focus);
    let new_end = new_anchor.max(new_focus);

    if !old_is_caret && new_is_caret && new_focus == old_start {
        TextSelectionDirection::Previous
    } else if !old_is_caret && new_is_caret && new_focus == old_end {
        TextSelectionDirection::Next
    } else if !new_is_caret
        && old_anchor != new_anchor
        && new_start == 0
        && new_end == doc_len
        && doc_len > 0
    {
        if new_focus >= new_anchor {
            TextSelectionDirection::Next
        } else {
            TextSelectionDirection::Previous
        }
    } else if new_focus > old_focus {
        TextSelectionDirection::Next
    } else if new_focus < old_focus {
        TextSelectionDirection::Previous
    } else if new_anchor > old_anchor {
        TextSelectionDirection::Next
    } else if new_anchor < old_anchor {
        TextSelectionDirection::Previous
    } else {
        TextSelectionDirection::Unknown
    }
}

fn range_is_whitespace_only<'a>(start: &TextPosition<'a>, end: &TextPosition<'a>) -> bool {
    let mut range = start.to_degenerate_range();
    range.set_end(*end);
    let text = range.text();
    !text.is_empty() && text.chars().all(char::is_whitespace)
}

pub(super) fn is_character_step_text_runs<'a>(
    from: &TextPosition<'a>,
    from_u16: usize,
    to_u16: usize,
) -> bool {
    if from_u16 < to_u16 {
        !from.is_document_end() && from.forward_to_character_end().to_global_utf16_index() == to_u16
    } else if to_u16 < from_u16 {
        !from.is_document_start()
            && from.backward_to_character_start().to_global_utf16_index() == to_u16
    } else {
        false
    }
}

fn is_word_step_forward<'a>(
    from: &TextPosition<'a>,
    to: &TextPosition<'a>,
    to_u16: usize,
) -> bool {
    let ws1 = from.forward_to_word_start();
    let ws1_u16 = ws1.to_global_utf16_index();
    if to_u16 == ws1_u16 {
        return true;
    }
    if to_u16 < ws1_u16 {
        return range_is_whitespace_only(to, &ws1);
    }
    if range_is_whitespace_only(from, &ws1) {
        let ws2 = ws1.forward_to_word_start();
        let ws2_u16 = ws2.to_global_utf16_index();
        if to_u16 == ws2_u16 {
            return true;
        }
        if to_u16 < ws2_u16 {
            return range_is_whitespace_only(to, &ws2);
        }
    }
    false
}

fn is_word_step_backward<'a>(from: &TextPosition<'a>, to_u16: usize) -> bool {
    !from.is_document_start() && from.backward_to_word_start().to_global_utf16_index() == to_u16
}

fn is_line_end_target<'a>(
    from: &TextPosition<'a>,
    to: &TextPosition<'a>,
    to_u16: usize,
) -> bool {
    let line_end = from.forward_to_line_end();
    let line_end_u16 = line_end.to_global_utf16_index();
    if to_u16 == line_end_u16 {
        return true;
    }
    to.is_paragraph_separator()
        && !to.is_document_end()
        && to.forward_to_character_end().to_global_utf16_index() == line_end_u16
}

fn is_paragraph_end_target<'a>(
    from: &TextPosition<'a>,
    to: &TextPosition<'a>,
    to_u16: usize,
) -> bool {
    let para_end = from.forward_to_paragraph_end();
    let para_end_u16 = para_end.to_global_utf16_index();
    if to_u16 == para_end_u16 {
        return true;
    }
    to.is_paragraph_separator()
        && !to.is_document_end()
        && to.forward_to_character_end().to_global_utf16_index() == para_end_u16
}

pub(super) fn step_granularity_text_runs<'a>(
    node: &NodeRef<'a>,
    from: &TextPosition<'a>,
    from_u16: usize,
    to: &TextPosition<'a>,
    to_u16: usize,
    doc_u16: usize,
) -> TextSelectionGranularity {
    if from_u16 == to_u16 {
        return TextSelectionGranularity::Unknown;
    }
    if is_character_step_text_runs(from, from_u16, to_u16) {
        return TextSelectionGranularity::Character;
    }
    let from_line = from.to_line_index();
    let to_line = to.to_line_index();
    let forward = to_u16 > from_u16;

    if !node.is_password_input() && from_line == to_line {
        let word = if forward {
            is_word_step_forward(from, to, to_u16)
        } else {
            is_word_step_backward(from, to_u16)
        };
        if word {
            return TextSelectionGranularity::Word;
        }
    }

    if from_line.abs_diff(to_line) == 1 {
        return TextSelectionGranularity::Line;
    }
    if from_line == to_line {
        let line_edge = if forward {
            is_line_end_target(from, to, to_u16)
        } else {
            to.is_line_start()
        };
        if line_edge {
            return TextSelectionGranularity::Line;
        }
    }

    let paragraph = if forward {
        from.forward_to_paragraph_start().to_global_utf16_index() == to_u16
            || is_paragraph_end_target(from, to, to_u16)
    } else {
        !from.is_document_start()
            && from.backward_to_paragraph_start().to_global_utf16_index() == to_u16
    };
    if paragraph {
        return TextSelectionGranularity::Paragraph;
    }

    if to_u16 == 0 || to_u16 == doc_u16 {
        return TextSelectionGranularity::Document;
    }

    TextSelectionGranularity::Unknown
}

pub(super) fn range_granularity_text_runs<'a>(
    node: &NodeRef<'a>,
    anchor: &TextPosition<'a>,
    focus: &TextPosition<'a>,
    doc_u16: usize,
) -> TextSelectionGranularity {
    let a_u16 = anchor.to_global_utf16_index();
    let f_u16 = focus.to_global_utf16_index();
    let (start, end, start_u16, end_u16) = if a_u16 <= f_u16 {
        (anchor, focus, a_u16, f_u16)
    } else {
        (focus, anchor, f_u16, a_u16)
    };
    if start_u16 == 0 && end_u16 == doc_u16 && doc_u16 > 0 {
        return TextSelectionGranularity::Document;
    }
    if !node.is_password_input()
        && start.is_word_start()
        && start.to_line_index() == end.to_line_index()
        && is_word_step_forward(start, end, end_u16)
    {
        return TextSelectionGranularity::Word;
    }
    if start.is_line_start() && is_line_end_target(start, end, end_u16) {
        return TextSelectionGranularity::Line;
    }
    if start.is_paragraph_start() && is_paragraph_end_target(start, end, end_u16) {
        return TextSelectionGranularity::Paragraph;
    }
    TextSelectionGranularity::Unknown
}

fn is_word_step_forward_long(text: Text<'_>, from: usize, to: usize) -> bool {
    let ws1 = text.next(from, Unit::Word);
    if to == ws1 {
        return true;
    }
    if to < ws1 {
        let tail = text.slice(to, ws1);
        return !tail.is_empty() && tail.chars().all(char::is_whitespace);
    }
    let gap = text.slice(from, ws1);
    if !gap.is_empty() && gap.chars().all(char::is_whitespace) {
        let ws2 = text.next(ws1, Unit::Word);
        if to == ws2 {
            return true;
        }
        if to < ws2 {
            let tail = text.slice(to, ws2);
            return !tail.is_empty() && tail.chars().all(char::is_whitespace);
        }
    }
    false
}

fn line_end_matches_long(text: Text<'_>, line_end: usize, to: usize) -> bool {
    if to == line_end {
        return true;
    }
    let trim = if line_end >= 2 && text.0.as_bytes().get(line_end - 2..line_end) == Some(b"\r\n") {
        2
    } else if line_end >= 1 && text.0.as_bytes().get(line_end - 1) == Some(&b'\n') {
        1
    } else {
        0
    };
    trim > 0 && to == line_end - trim
}

pub(super) fn is_character_step_long(text: Text<'_>, from: usize, to: usize) -> bool {
    if from < to {
        text.next(from, Unit::Character) == to
    } else if to < from {
        text.prev(from, Unit::Character) == to
    } else {
        false
    }
}

pub(super) fn step_granularity_long_text(
    node: &NodeRef<'_>,
    text: Text<'_>,
    from: usize,
    to: usize,
) -> TextSelectionGranularity {
    if from == to {
        return TextSelectionGranularity::Unknown;
    }
    if is_character_step_long(text, from, to) {
        return TextSelectionGranularity::Character;
    }
    let drawn = drawn_state(node, text);
    let from_line = text.line_of_in(from, &drawn);
    let to_line = text.line_of_in(to, &drawn);
    let forward = to > from;

    if !node.is_password_input() && from_line == to_line {
        let word = if forward {
            is_word_step_forward_long(text, from, to)
        } else {
            text.prev(from, Unit::Word) == to
        };
        if word {
            return TextSelectionGranularity::Word;
        }
    }

    if from_line.abs_diff(to_line) == 1 {
        return TextSelectionGranularity::Line;
    }
    if from_line == to_line {
        let line_edge = if forward {
            line_end_matches_long(text, text.next_in(from, Unit::Line, &drawn.lines), to)
        } else {
            to == text.start_of_in(from, Unit::Line, &drawn)
        };
        if line_edge {
            return TextSelectionGranularity::Line;
        }
    }

    let paragraph = if forward {
        line_end_matches_long(text, text.next(from, Unit::Paragraph), to)
    } else {
        to == text.prev(from, Unit::Paragraph)
    };
    if paragraph {
        return TextSelectionGranularity::Paragraph;
    }

    if to == 0 || to == text.len() {
        return TextSelectionGranularity::Document;
    }

    TextSelectionGranularity::Unknown
}

pub(super) fn range_granularity_long_text(
    node: &NodeRef<'_>,
    text: Text<'_>,
    anchor: usize,
    focus: usize,
) -> TextSelectionGranularity {
    let (start, end) = (anchor.min(focus), anchor.max(focus));
    if start == 0 && end == text.len() && !text.0.is_empty() {
        return TextSelectionGranularity::Document;
    }
    let drawn = drawn_state(node, text);
    if !node.is_password_input()
        && text.is_start(start, Unit::Word)
        && text.line_of_in(start, &drawn) == text.line_of_in(end, &drawn)
        && is_word_step_forward_long(text, start, end)
    {
        return TextSelectionGranularity::Word;
    }
    if text.is_start_in(start, Unit::Line, &drawn)
        && line_end_matches_long(text, text.next_in(start, Unit::Line, &drawn.lines), end)
    {
        return TextSelectionGranularity::Line;
    }
    if text.is_start(start, Unit::Paragraph)
        && line_end_matches_long(text, text.next(start, Unit::Paragraph), end)
    {
        return TextSelectionGranularity::Paragraph;
    }
    TextSelectionGranularity::Unknown
}

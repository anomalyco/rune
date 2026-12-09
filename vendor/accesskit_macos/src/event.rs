// Copyright 2022 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

use accesskit::{Live, Role};
use accesskit_consumer::{FilterResult, FullNodeId, NodeRef, TreeChangeHandler};
use hashbrown::HashSet;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::*;
use objc2_foundation::{NSMutableDictionary, NSNumber, NSString};
use std::{collections::VecDeque, rc::Rc};

use crate::{
    context::Context,
    filters::filter,
    long_text::{Text, Unit, drawn_state, long_text},
    node::{NodeWrapper, PlatformNode, Value},
};
use accesskit_consumer::TextPosition;
use objc2::rc::Id;

// Rune (vendor/accesskit_macos.patch): AppKit/WebKit `AXSelectedTextChanged` userInfo keys and
// platform enum values consumed by VoiceOver.
pub(crate) const AX_TEXT_STATE_CHANGE_TYPE_KEY: &str = "AXTextStateChangeType";
pub(crate) const AX_TEXT_SELECTION_DIRECTION_KEY: &str = "AXTextSelectionDirection";
pub(crate) const AX_TEXT_SELECTION_GRANULARITY_KEY: &str = "AXTextSelectionGranularity";
pub(crate) const AX_TEXT_STATE_SYNC_KEY: &str = "AXTextStateSync";
pub(crate) const AX_TEXT_SELECTION_CHANGED_FOCUS_KEY: &str = "AXTextSelectionChangedFocus";
pub(crate) const AX_TEXT_CHANGE_ELEMENT_KEY: &str = "AXTextChangeElement";
pub(crate) const AX_TEXT_EDIT_TYPE_KEY: &str = "AXTextEditType";

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TextStateChangeType {
    Unknown = 0,
    Edit = 1,
    SelectionMove = 2,
    SelectionExtend = 3,
    SelectionBoundary = 4,
}

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TextSelectionDirection {
    Unknown = 0,
    Beginning = 1,
    End = 2,
    Previous = 3,
    Next = 4,
    Discontiguous = 5,
}

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TextSelectionGranularity {
    Unknown = 0,
    Character = 1,
    Word = 2,
    Line = 3,
    Sentence = 4,
    Paragraph = 5,
    Page = 6,
    Document = 7,
}

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TextEditType {
    Unknown = 0,
    Delete = 1,
    Insert = 2,
    Typing = 3,
    Dictation = 4,
    Cut = 5,
    Paste = 6,
    AttributesChange = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextSelectionChange {
    pub(crate) change_type: TextStateChangeType,
    pub(crate) direction: TextSelectionDirection,
    pub(crate) granularity: TextSelectionGranularity,
    pub(crate) edit_type: Option<TextEditType>,
    pub(crate) state_sync: bool,
    pub(crate) changed_focus: bool,
}

fn set_user_info_object(
    user_info: &mut NSMutableDictionary<NSAccessibilityNotificationUserInfoKey, AnyObject>,
    key: &str,
    value: &AnyObject,
) {
    let key = NSString::from_str(key);
    unsafe {
        user_info.setObject_forKey(value, ProtocolObject::from_ref(&*key));
    }
}

fn build_text_selection_user_info(
    platform_node: &PlatformNode,
    change: TextSelectionChange,
) -> Id<NSMutableDictionary<NSAccessibilityNotificationUserInfoKey, AnyObject>> {
    let mut user_info =
        NSMutableDictionary::<NSAccessibilityNotificationUserInfoKey, AnyObject>::new();

    let change_type = NSNumber::new_usize(change.change_type as usize);
    set_user_info_object(
        &mut user_info,
        AX_TEXT_STATE_CHANGE_TYPE_KEY,
        &*change_type,
    );

    let direction = NSNumber::new_usize(change.direction as usize);
    set_user_info_object(
        &mut user_info,
        AX_TEXT_SELECTION_DIRECTION_KEY,
        &*direction,
    );

    let granularity = NSNumber::new_usize(change.granularity as usize);
    set_user_info_object(
        &mut user_info,
        AX_TEXT_SELECTION_GRANULARITY_KEY,
        &*granularity,
    );

    let state_sync = NSNumber::new_bool(change.state_sync);
    set_user_info_object(&mut user_info, AX_TEXT_STATE_SYNC_KEY, &*state_sync);

    let changed_focus = NSNumber::new_bool(change.changed_focus);
    set_user_info_object(
        &mut user_info,
        AX_TEXT_SELECTION_CHANGED_FOCUS_KEY,
        &*changed_focus,
    );

    set_user_info_object(&mut user_info, AX_TEXT_CHANGE_ELEMENT_KEY, platform_node);

    if let Some(edit_type) = change.edit_type {
        let edit_type = NSNumber::new_usize(edit_type as usize);
        set_user_info_object(&mut user_info, AX_TEXT_EDIT_TYPE_KEY, &*edit_type);
    }

    user_info
}

fn text_run_filter(root_id: FullNodeId, node: &NodeRef) -> FilterResult {
    if node.id() == root_id || node.role() == Role::TextRun {
        FilterResult::Include
    } else {
        FilterResult::ExcludeNode
    }
}

fn has_valid_text_run_selection(node: &NodeRef) -> bool {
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

/// Streaming comparison of two `supports_text_ranges()` nodes' raw `TextRun` strings,
/// returning `(differs, old_usv_len, new_usv_len)` without allocating.
fn compare_text_runs(old_node: &NodeRef, new_node: &NodeRef) -> (bool, usize, usize) {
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

fn classify_edit(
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

fn classify_long_edit(
    old_text: Text,
    new_text: Text,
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

fn selection_direction(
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

fn is_character_step_text_runs<'a>(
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

fn step_granularity_text_runs<'a>(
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

fn range_granularity_text_runs<'a>(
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

fn is_word_step_forward_long(text: Text, from: usize, to: usize) -> bool {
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

fn line_end_matches_long(text: Text, line_end: usize, to: usize) -> bool {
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

fn is_character_step_long(text: Text, from: usize, to: usize) -> bool {
    if from < to {
        text.next(from, Unit::Character) == to
    } else if to < from {
        text.prev(from, Unit::Character) == to
    } else {
        false
    }
}

fn step_granularity_long_text(
    node: &NodeRef,
    text: Text,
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

fn range_granularity_long_text(
    node: &NodeRef,
    text: Text,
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

fn derive_text_selection_change(
    old_node: &NodeRef,
    new_node: &NodeRef,
    text_changed_hint: bool,
) -> TextSelectionChange {
    let changed_focus = !old_node.is_focused() && new_node.is_focused();
    let is_editable = new_node.is_text_input() && !new_node.is_read_only();
    let state_sync = changed_focus || !is_editable || !new_node.is_focused();

    if old_node.supports_text_ranges() && new_node.supports_text_ranges() {
        let (runs_differ, old_usv_len, new_usv_len) = compare_text_runs(old_node, new_node);
        let text_changed =
            text_changed_hint || runs_differ || old_node.raw_value() != new_node.raw_value();

        let old_pos = has_valid_text_run_selection(old_node).then(|| {
            (
                old_node.text_selection_anchor().unwrap(),
                old_node.text_selection_focus().unwrap(),
            )
        });
        let new_pos = has_valid_text_run_selection(new_node).then(|| {
            (
                new_node.text_selection_anchor().unwrap(),
                new_node.text_selection_focus().unwrap(),
            )
        });

        if text_changed {
            let old_usv = old_pos
                .as_ref()
                .map(|(a, f)| (a.to_global_usv_index(), f.to_global_usv_index()));
            let new_usv = new_pos
                .as_ref()
                .map(|(a, f)| (a.to_global_usv_index(), f.to_global_usv_index()));
            return classify_edit(
                old_usv_len,
                new_usv_len,
                old_usv,
                new_usv,
                state_sync,
                changed_focus,
            );
        }

        let doc_u16 = new_node.document_end().to_global_utf16_index();
        let Some((new_anchor, new_focus)) = new_pos else {
            return TextSelectionChange {
                change_type: TextStateChangeType::SelectionMove,
                direction: TextSelectionDirection::Unknown,
                granularity: TextSelectionGranularity::Unknown,
                edit_type: None,
                state_sync: true,
                changed_focus,
            };
        };
        let na_u16 = new_anchor.to_global_utf16_index();
        let nf_u16 = new_focus.to_global_utf16_index();
        let new_is_caret = na_u16 == nf_u16;

        let Some((old_anchor, old_focus)) = old_pos else {
            let (change_type, direction, granularity) = if new_is_caret {
                (
                    TextStateChangeType::SelectionMove,
                    TextSelectionDirection::Unknown,
                    TextSelectionGranularity::Unknown,
                )
            } else {
                let direction = if nf_u16 > na_u16 {
                    TextSelectionDirection::Next
                } else {
                    TextSelectionDirection::Previous
                };
                let granularity =
                    range_granularity_text_runs(new_node, &new_anchor, &new_focus, doc_u16);
                (TextStateChangeType::SelectionExtend, direction, granularity)
            };
            return TextSelectionChange {
                change_type,
                direction,
                granularity,
                edit_type: None,
                state_sync,
                changed_focus,
            };
        };

        let oa_u16 = old_anchor.to_global_utf16_index();
        let of_u16 = old_focus.to_global_utf16_index();
        let old_is_caret = oa_u16 == of_u16;
        let old_start = oa_u16.min(of_u16);
        let old_end = oa_u16.max(of_u16);

        let change_type = if new_is_caret {
            TextStateChangeType::SelectionMove
        } else {
            TextStateChangeType::SelectionExtend
        };
        let direction = selection_direction(oa_u16, of_u16, na_u16, nf_u16, doc_u16);

        let granularity = if !new_is_caret && oa_u16 != na_u16 {
            range_granularity_text_runs(new_node, &new_anchor, &new_focus, doc_u16)
        } else if !old_is_caret && new_is_caret && (nf_u16 == old_start || nf_u16 == old_end) {
            if oa_u16 == na_u16
                && of_u16 != nf_u16
                && new_node
                    .text_position_from_global_utf16_index(of_u16)
                    .is_some_and(|from| is_character_step_text_runs(&from, of_u16, nf_u16))
            {
                TextSelectionGranularity::Character
            } else {
                TextSelectionGranularity::Unknown
            }
        } else if of_u16 != nf_u16 {
            if let Some(from) = new_node.text_position_from_global_utf16_index(of_u16) {
                step_granularity_text_runs(new_node, &from, of_u16, &new_focus, nf_u16, doc_u16)
            } else {
                TextSelectionGranularity::Unknown
            }
        } else {
            TextSelectionGranularity::Unknown
        };

        return TextSelectionChange {
            change_type,
            direction,
            granularity,
            edit_type: None,
            state_sync,
            changed_focus,
        };
    }

    if let (Some((old_text, old_sel)), Some((new_text, new_sel))) =
        (long_text(old_node), long_text(new_node))
    {
        let oa = old_text.clamp(old_sel.anchor.character_index);
        let of = old_text.clamp(old_sel.focus.character_index);
        let na = new_text.clamp(new_sel.anchor.character_index);
        let nf = new_text.clamp(new_sel.focus.character_index);

        if text_changed_hint || old_text.0 != new_text.0 {
            return classify_long_edit(old_text, new_text, oa, of, nf, state_sync, changed_focus);
        }

        let old_is_caret = oa == of;
        let new_is_caret = na == nf;
        let old_start = oa.min(of);
        let old_end = oa.max(of);

        let change_type = if new_is_caret {
            TextStateChangeType::SelectionMove
        } else {
            TextStateChangeType::SelectionExtend
        };
        let direction = selection_direction(oa, of, na, nf, new_text.len());

        let granularity = if !new_is_caret && oa != na {
            range_granularity_long_text(new_node, new_text, na, nf)
        } else if !old_is_caret && new_is_caret && (nf == old_start || nf == old_end) {
            if oa == na && of != nf && is_character_step_long(new_text, of, nf) {
                TextSelectionGranularity::Character
            } else {
                TextSelectionGranularity::Unknown
            }
        } else if of != nf {
            step_granularity_long_text(new_node, new_text, of, nf)
        } else {
            TextSelectionGranularity::Unknown
        };

        return TextSelectionChange {
            change_type,
            direction,
            granularity,
            edit_type: None,
            state_sync,
            changed_focus,
        };
    }

    // Representation switched between `supports_text_ranges()` and `long_text` (e.g. crossing
    // the long-field byte threshold during a large paste or deletion).
    let (old_len, old_sel) = if let Some((t, s)) = long_text(old_node) {
        (
            t.len(),
            Some((
                t.clamp(s.anchor.character_index),
                t.clamp(s.focus.character_index),
            )),
        )
    } else if old_node.supports_text_ranges() {
        let sel = has_valid_text_run_selection(old_node).then(|| {
            (
                old_node.text_selection_anchor().unwrap().to_global_usv_index(),
                old_node.text_selection_focus().unwrap().to_global_usv_index(),
            )
        });
        (old_node.document_end().to_global_usv_index(), sel)
    } else {
        (0, None)
    };
    let (new_len, new_sel) = if let Some((t, s)) = long_text(new_node) {
        (
            t.len(),
            Some((
                t.clamp(s.anchor.character_index),
                t.clamp(s.focus.character_index),
            )),
        )
    } else if new_node.supports_text_ranges() {
        let sel = has_valid_text_run_selection(new_node).then(|| {
            (
                new_node.text_selection_anchor().unwrap().to_global_usv_index(),
                new_node.text_selection_focus().unwrap().to_global_usv_index(),
            )
        });
        (new_node.document_end().to_global_usv_index(), sel)
    } else {
        (0, None)
    };

    classify_edit(old_len, new_len, old_sel, new_sel, state_sync, changed_focus)
}

// This type is designed to be safe to create on a non-main thread
// and send to the main thread. This ability isn't yet used though.
pub(crate) enum QueuedEvent {
    Generic {
        node_id: FullNodeId,
        notification: &'static NSAccessibilityNotificationName,
    },
    TextSelectionChanged {
        node_id: FullNodeId,
        change: TextSelectionChange,
    },
    NodeDestroyed(FullNodeId),
    Announcement {
        text: String,
        priority: NSAccessibilityPriorityLevel,
    },
}

impl QueuedEvent {
    fn live_region_announcement(text: String, live: Live) -> Self {
        Self::Announcement {
            text,
            priority: if live == Live::Assertive {
                NSAccessibilityPriorityLevel::NSAccessibilityPriorityHigh
            } else {
                NSAccessibilityPriorityLevel::NSAccessibilityPriorityMedium
            },
        }
    }

    fn raise(self, context: &Rc<Context>) {
        match self {
            Self::Generic {
                node_id,
                notification,
            } => {
                let platform_node = context.get_or_create_platform_node(node_id);
                unsafe { NSAccessibilityPostNotification(&platform_node, notification) };
            }
            Self::TextSelectionChanged { node_id, change } => {
                let platform_node = context.get_or_create_platform_node(node_id);
                let user_info = build_text_selection_user_info(&platform_node, change);
                unsafe {
                    NSAccessibilityPostNotificationWithUserInfo(
                        &platform_node,
                        NSAccessibilitySelectedTextChangedNotification,
                        Some(&**user_info),
                    )
                };
            }
            Self::NodeDestroyed(node_id) => {
                if let Some(platform_node) = context.remove_platform_node(node_id) {
                    unsafe {
                        NSAccessibilityPostNotification(
                            &platform_node,
                            NSAccessibilityUIElementDestroyedNotification,
                        )
                    };
                }
            }
            Self::Announcement { text, priority } => {
                let view = match context.view.load() {
                    Some(view) => view,
                    None => {
                        return;
                    }
                };

                let window = match view.window() {
                    Some(window) => window,
                    None => {
                        return;
                    }
                };

                let mut user_info = NSMutableDictionary::<_, AnyObject>::new();
                let text = NSString::from_str(&text);
                unsafe {
                    user_info.setObject_forKey(
                        &*text,
                        ProtocolObject::from_ref(NSAccessibilityAnnouncementKey),
                    )
                };
                let priority = NSNumber::new_isize(priority.0);
                unsafe {
                    user_info.setObject_forKey(
                        &*priority,
                        ProtocolObject::from_ref(NSAccessibilityPriorityKey),
                    )
                };

                unsafe {
                    NSAccessibilityPostNotificationWithUserInfo(
                        &window,
                        NSAccessibilityAnnouncementRequestedNotification,
                        Some(&**user_info),
                    )
                };
            }
        }
    }
}

/// Events generated by a tree update.
#[must_use = "events must be explicitly raised"]
pub struct QueuedEvents {
    context: Rc<Context>,
    events: Vec<QueuedEvent>,
}

impl QueuedEvents {
    pub(crate) fn new(context: Rc<Context>, events: Vec<QueuedEvent>) -> Self {
        Self { context, events }
    }

    /// Raise all queued events synchronously.
    ///
    /// It is unknown whether accessibility methods on the view may be
    /// called while events are being raised. This means that any locks
    /// or runtime borrows required to access the adapter must not
    /// be held while this method is called.
    pub fn raise(self) {
        for event in self.events {
            event.raise(&self.context);
        }
    }
}

pub(crate) fn focus_event(node_id: FullNodeId) -> QueuedEvent {
    QueuedEvent::Generic {
        node_id,
        notification: unsafe { NSAccessibilityFocusedUIElementChangedNotification },
    }
}

pub(crate) struct EventGenerator {
    context: Rc<Context>,
    events: Vec<QueuedEvent>,
    text_changed: HashSet<FullNodeId>,
    selected_rows_changed: HashSet<FullNodeId>,
}

impl EventGenerator {
    pub(crate) fn new(context: Rc<Context>) -> Self {
        Self {
            context,
            events: Vec::new(),
            text_changed: HashSet::new(),
            selected_rows_changed: HashSet::new(),
        }
    }

    pub(crate) fn into_result(self) -> QueuedEvents {
        QueuedEvents::new(self.context, self.events)
    }

    fn remove_subtree(&mut self, node: &NodeRef) {
        let mut to_remove = VecDeque::new();
        to_remove.push_back(*node);

        while let Some(node) = to_remove.pop_front() {
            for child in node.filtered_children(&filter) {
                to_remove.push_back(child);
            }

            self.events.push(QueuedEvent::NodeDestroyed(node.id()));
        }
    }

    fn insert_text_change_if_needed_parent(&mut self, node: NodeRef) {
        if !node.supports_text_ranges() {
            return;
        }
        let id = node.id();
        if self.text_changed.contains(&id) {
            return;
        }
        // Text change events must come before selection change
        // events. It doesn't matter if text change events come
        // before other events.
        self.events.insert(
            0,
            QueuedEvent::Generic {
                node_id: id,
                notification: unsafe { NSAccessibilityValueChangedNotification },
            },
        );
        self.text_changed.insert(id);
    }

    fn insert_text_change_if_needed(&mut self, node: &NodeRef) {
        if node.role() != Role::TextRun {
            return;
        }
        if let Some(node) = node.filtered_parent(&filter) {
            self.insert_text_change_if_needed_parent(node);
        }
    }

    fn enqueue_selected_rows_change_if_needed_parent(&mut self, node: NodeRef) {
        let id = node.id();
        if self.selected_rows_changed.contains(&id) {
            return;
        }
        self.events.push(QueuedEvent::Generic {
            node_id: id,
            notification: unsafe { NSAccessibilitySelectedRowsChangedNotification },
        });
        self.selected_rows_changed.insert(id);
    }

    fn enqueue_selected_rows_change_if_needed(&mut self, node: &NodeRef) {
        let wrapper = NodeWrapper(node);
        if !wrapper.is_item_like() {
            return;
        }
        if let Some(node) = node.selection_container(&filter) {
            self.enqueue_selected_rows_change_if_needed_parent(node);
        }
    }
}

impl TreeChangeHandler for EventGenerator {
    fn node_added(&mut self, node: &NodeRef) {
        self.insert_text_change_if_needed(node);
        if filter(node) != FilterResult::Include {
            return;
        }
        if let Some(true) = node.is_selected() {
            self.enqueue_selected_rows_change_if_needed(node);
        }
        if let Some(label) = NodeWrapper(node).label() {
            if node.live() != Live::Off {
                self.events
                    .push(QueuedEvent::live_region_announcement(label, node.live()));
            }
        }
    }

    fn node_updated(&mut self, old_node: &NodeRef, new_node: &NodeRef) {
        if old_node.raw_value() != new_node.raw_value() {
            self.insert_text_change_if_needed(new_node);
        }
        let old_filter_result = filter(old_node);
        let new_filter_result = filter(new_node);
        if new_filter_result != FilterResult::Include {
            if old_filter_result == FilterResult::Include && old_node.is_selected() == Some(true) {
                self.enqueue_selected_rows_change_if_needed(old_node);
            }
            if new_filter_result == FilterResult::ExcludeSubtree {
                self.remove_subtree(old_node);
            } else {
                self.events.push(QueuedEvent::NodeDestroyed(new_node.id()));
            }
            return;
        }
        let node_id = new_node.id();
        let old_wrapper = NodeWrapper(old_node);
        let new_wrapper = NodeWrapper(new_node);
        if old_wrapper.title() != new_wrapper.title() {
            self.events.push(QueuedEvent::Generic {
                node_id,
                notification: unsafe { NSAccessibilityTitleChangedNotification },
            });
        }
        let new_value = new_wrapper.value();
        if old_wrapper.value() != new_value {
            if !new_node.is_focused() && new_value.is_some_and(|v| matches!(v, Value::Bool(_))) {
                // Bool value changed event for the focused node must come last
                // in order for VoiceOver to announce it. Otherwise, if we raise
                // bool value changed events for other nodes after this one, VoiceOver
                // will announce them instead.
                self.events.insert(
                    0,
                    QueuedEvent::Generic {
                        node_id,
                        notification: unsafe { NSAccessibilityValueChangedNotification },
                    },
                );
            } else {
                self.events.push(QueuedEvent::Generic {
                    node_id,
                    notification: unsafe { NSAccessibilityValueChangedNotification },
                });
            }
        }
        if (old_wrapper.supports_text_ranges() || long_text(old_node).is_some())
            && (new_wrapper.supports_text_ranges() || long_text(new_node).is_some())
            && old_wrapper.raw_text_selection() != new_wrapper.raw_text_selection()
        {
            let change = derive_text_selection_change(
                old_node,
                new_node,
                self.text_changed.contains(&node_id),
            );
            self.events
                .push(QueuedEvent::TextSelectionChanged { node_id, change });
        }
        if let Some(new_label) = new_wrapper.label() {
            if new_node.live() != Live::Off
                && (Some(&new_label) != old_wrapper.label().as_ref()
                    || new_node.live() != old_node.live()
                    || old_filter_result != FilterResult::Include)
            {
                self.events.push(QueuedEvent::live_region_announcement(
                    new_label,
                    new_node.live(),
                ));
            }
        }
        if new_node.is_selected() != old_node.is_selected()
            || (old_filter_result != FilterResult::Include && new_node.is_selected() == Some(true))
        {
            self.enqueue_selected_rows_change_if_needed(new_node);
        }
        // Rune (vendor/accesskit_macos.patch): notify VoiceOver when an outline or treegrid row
        // expands or collapses (`AXRowExpanded` / `AXRowCollapsed`).
        if old_filter_result == FilterResult::Include
            && matches!(new_node.role(), Role::TreeItem | Role::Row)
        {
            match (old_node.data().is_expanded(), new_node.data().is_expanded()) {
                (Some(false), Some(true)) => self.events.push(QueuedEvent::Generic {
                    node_id,
                    notification: unsafe { NSAccessibilityRowExpandedNotification },
                }),
                (Some(true), Some(false)) => self.events.push(QueuedEvent::Generic {
                    node_id,
                    notification: unsafe { NSAccessibilityRowCollapsedNotification },
                }),
                _ => {}
            }
        }
    }

    fn focus_moved(&mut self, _old_node: Option<&NodeRef>, new_node: Option<&NodeRef>) {
        if let Some(new_node) = new_node {
            if filter(new_node) != FilterResult::Include {
                return;
            }
            self.events.push(focus_event(new_node.id()));
        }
    }

    fn node_removed(&mut self, node: &NodeRef) {
        self.insert_text_change_if_needed(node);
        if let Some(true) = node.is_selected() {
            self.enqueue_selected_rows_change_if_needed(node);
        }
        self.events.push(QueuedEvent::NodeDestroyed(node.id()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::ActionHandlerWrapper;
    use accesskit::{
        ActionHandler, ActionRequest, Node, NodeId, TextPosition as AkTextPosition, TextSelection,
        TreeId, TreeInfo, TreeUpdate,
    };
    use accesskit_consumer::Tree;
    use objc2::{ClassType, msg_send, rc::WeakId, runtime::Bool};
    use objc2_foundation::MainThreadMarker;

    struct NoopActions;
    impl ActionHandler for NoopActions {
        fn do_action(&mut self, _request: ActionRequest) {}
    }

    fn make_context(update: TreeUpdate) -> Rc<Context> {
        let tree = Tree::new(update, true);
        Context::new(
            WeakId::default(),
            tree,
            Rc::new(ActionHandlerWrapper::new(NoopActions)),
            unsafe { MainThreadMarker::new_unchecked() },
        )
    }

    fn collect_events(ctx: &Rc<Context>, update: TreeUpdate) -> Vec<QueuedEvent> {
        let mut events_gen = EventGenerator::new(Rc::clone(ctx));
        ctx.tree
            .borrow_mut()
            .update_and_process_changes(update, &mut events_gen);
        events_gen.into_result().events
    }

    fn notifications(ctx: &Rc<Context>, update: TreeUpdate) -> Vec<(NodeId, String)> {
        let events = collect_events(ctx, update);
        let tree = ctx.tree.borrow();
        let state = tree.state();
        events
            .into_iter()
            .filter_map(|ev| match ev {
                QueuedEvent::Generic {
                    node_id,
                    notification,
                } => {
                    let (local, _) = state.locate_node(node_id)?;
                    Some((local, notification.to_string()))
                }
                _ => None,
            })
            .collect()
    }

    fn text_selection_changes(
        ctx: &Rc<Context>,
        update: TreeUpdate,
    ) -> Vec<(NodeId, TextSelectionChange)> {
        let events = collect_events(ctx, update);
        let tree = ctx.tree.borrow();
        let state = tree.state();
        events
            .into_iter()
            .filter_map(|ev| match ev {
                QueuedEvent::TextSelectionChanged { node_id, change } => {
                    let (local, _) = state.locate_node(node_id)?;
                    Some((local, change))
                }
                _ => None,
            })
            .collect()
    }

    fn make_run(text: &str, word_starts: &[u8]) -> Node {
        let mut run = Node::new(Role::TextRun);
        run.set_value(text);
        let lengths: Vec<u8> = text.chars().map(|c| c.len_utf8() as u8).collect();
        run.set_character_lengths(lengths);
        if !word_starts.is_empty() {
            run.set_word_starts(word_starts.to_vec());
        }
        run
    }

    fn make_sel(anchor_node: NodeId, anchor_idx: usize, focus_node: NodeId, focus_idx: usize) -> TextSelection {
        TextSelection {
            anchor: AkTextPosition {
                node: anchor_node,
                character_index: anchor_idx,
            },
            focus: AkTextPosition {
                node: focus_node,
                character_index: focus_idx,
            },
        }
    }

    fn make_single_line_input(
        text: &str,
        word_starts: &[u8],
        anchor: usize,
        focus: usize,
        focused_node: NodeId,
    ) -> Rc<Context> {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut input = Node::new(Role::TextInput);
        input.set_children(vec![NodeId(2)]);
        input.set_text_selection(make_sel(NodeId(2), anchor, NodeId(2), focus));
        let run = make_run(text, word_starts);
        make_context(TreeUpdate {
            nodes: vec![(NodeId(0), root), (NodeId(1), input), (NodeId(2), run)],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: focused_node,
        })
    }

    fn update_single_line_selection(
        ctx: &Rc<Context>,
        anchor: usize,
        focus: usize,
        focused_node: NodeId,
    ) -> Vec<(NodeId, TextSelectionChange)> {
        let mut input = Node::new(Role::TextInput);
        input.set_children(vec![NodeId(2)]);
        input.set_text_selection(make_sel(NodeId(2), anchor, NodeId(2), focus));
        text_selection_changes(
            ctx,
            TreeUpdate {
                nodes: vec![(NodeId(1), input)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: focused_node,
            },
        )
    }

    fn user_info_usize(
        dict: &NSMutableDictionary<NSAccessibilityNotificationUserInfoKey, AnyObject>,
        key: &str,
    ) -> Option<usize> {
        let ns_key = NSString::from_str(key);
        let obj = dict.get(&*ns_key)?;
        let is_number: Bool = unsafe { msg_send![obj, isKindOfClass: NSNumber::class()] };
        assert!(is_number.as_bool(), "expected NSNumber for key {key}");
        let number = unsafe { &*(obj as *const AnyObject).cast::<NSNumber>() };
        Some(number.as_usize())
    }

    fn user_info_bool(
        dict: &NSMutableDictionary<NSAccessibilityNotificationUserInfoKey, AnyObject>,
        key: &str,
    ) -> Option<bool> {
        let ns_key = NSString::from_str(key);
        let obj = dict.get(&*ns_key)?;
        let is_number: Bool = unsafe { msg_send![obj, isKindOfClass: NSNumber::class()] };
        assert!(is_number.as_bool(), "expected NSNumber for key {key}");
        let number = unsafe { &*(obj as *const AnyObject).cast::<NSNumber>() };
        Some(number.as_bool())
    }

    #[test]
    fn row_expand_and_collapse_post_ax_notifications() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(4)]);
        let mut tree = Node::new(Role::Tree);
        tree.set_children(vec![NodeId(2), NodeId(3)]);
        let mut branch = Node::new(Role::TreeItem);
        branch.set_level(0);
        branch.set_expanded(false);
        let mut leaf = Node::new(Role::TreeItem);
        leaf.set_level(1);
        let mut btn = Node::new(Role::Button);
        btn.set_expanded(false);

        let ctx = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), tree),
                (NodeId(2), branch),
                (NodeId(3), leaf),
                (NodeId(4), btn),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
        });

        // Expand branch row -> AXRowExpanded; expand button -> no AXRowExpanded.
        let mut branch_open = Node::new(Role::TreeItem);
        branch_open.set_level(0);
        branch_open.set_expanded(true);
        let mut btn_open = Node::new(Role::Button);
        btn_open.set_expanded(true);
        let notes = notifications(
            &ctx,
            TreeUpdate {
                nodes: vec![(NodeId(2), branch_open), (NodeId(4), btn_open)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(2),
            },
        );
        assert_eq!(notes, vec![(NodeId(2), "AXRowExpanded".to_string())]);

        // Collapse branch row -> AXRowCollapsed.
        let mut branch_closed = Node::new(Role::TreeItem);
        branch_closed.set_level(0);
        branch_closed.set_expanded(false);
        let notes = notifications(
            &ctx,
            TreeUpdate {
                nodes: vec![(NodeId(2), branch_closed)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(2),
            },
        );
        assert_eq!(notes, vec![(NodeId(2), "AXRowCollapsed".to_string())]);
    }

    #[test]
    fn caret_character_and_word_navigation_metadata() {
        let ctx = make_single_line_input("hello world foo", &[6, 12], 0, 0, NodeId(1));

        // Right arrow: 1 character forward.
        let changes = update_single_line_selection(&ctx, 1, 1, NodeId(1));
        assert_eq!(
            changes,
            vec![(
                NodeId(1),
                TextSelectionChange {
                    change_type: TextStateChangeType::SelectionMove,
                    direction: TextSelectionDirection::Next,
                    granularity: TextSelectionGranularity::Character,
                    edit_type: None,
                    state_sync: false,
                    changed_focus: false,
                }
            )]
        );

        // Left arrow: 1 character backward.
        let changes = update_single_line_selection(&ctx, 0, 0, NodeId(1));
        assert_eq!(
            changes,
            vec![(
                NodeId(1),
                TextSelectionChange {
                    change_type: TextStateChangeType::SelectionMove,
                    direction: TextSelectionDirection::Previous,
                    granularity: TextSelectionGranularity::Character,
                    edit_type: None,
                    state_sync: false,
                    changed_focus: false,
                }
            )]
        );

        // Option+Right (macOS word-end): 0 -> 5 ("hello| world foo").
        let changes = update_single_line_selection(&ctx, 5, 5, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

        // Second Option+Right across space: 5 -> 11 ("hello world| foo").
        let changes = update_single_line_selection(&ctx, 11, 11, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

        // Option+Left backward word jump: 11 -> 6 ("hello |world foo").
        let changes = update_single_line_selection(&ctx, 6, 6, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

        // Word-start forward jump: 6 -> 12 ("hello world |foo").
        let changes = update_single_line_selection(&ctx, 12, 12, NodeId(1));
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

        // Cmd+Left to line start: 12 -> 0.
        let changes = update_single_line_selection(&ctx, 0, 0, NodeId(1));
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

        // Cmd+Right to line end: 0 -> 15.
        let changes = update_single_line_selection(&ctx, 15, 15, NodeId(1));
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);
    }

    #[test]
    fn multiline_line_and_document_navigation_metadata() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut input = Node::new(Role::MultilineTextInput);
        input.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);
        input.set_text_selection(make_sel(NodeId(2), 2, NodeId(2), 2));
        let run0 = make_run("alpha beta\n", &[6]);
        let run1 = make_run("gamma delta\n", &[6]);
        let run2 = make_run("omega", &[]);

        let ctx = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), input),
                (NodeId(2), run0),
                (NodeId(3), run1),
                (NodeId(4), run2),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        });

        let move_to = |node: NodeId, idx: usize| {
            let mut input = Node::new(Role::MultilineTextInput);
            input.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);
            input.set_text_selection(make_sel(node, idx, node, idx));
            text_selection_changes(
                &ctx,
                TreeUpdate {
                    nodes: vec![(NodeId(1), input)],
                    tree: None,
                    tree_id: TreeId::ROOT,
                    focus: NodeId(1),
                },
            )
        };

        // Down arrow from line 0 col 2 to line 1 col 2.
        let changes = move_to(NodeId(3), 2);
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

        // Up arrow from line 1 col 2 back to line 0 col 2.
        let changes = move_to(NodeId(2), 2);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

        // Cmd+Right on line 0 lands before '\n' (index 10).
        let changes = move_to(NodeId(2), 10);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

        // Cmd+Down across multiple lines to end of document.
        let changes = move_to(NodeId(4), 5);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Document);

        // Cmd+Up across multiple lines to start of document.
        let changes = move_to(NodeId(2), 0);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Document);
    }

    #[test]
    fn selection_extension_shrink_and_collapse_metadata() {
        let ctx = make_single_line_input("hello world", &[6], 0, 0, NodeId(1));

        // Shift+Right: extend forward by 1 character (0..1).
        let changes = update_single_line_selection(&ctx, 0, 1, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

        // Shift+Option+Right: extend forward to end of word (0..5).
        let changes = update_single_line_selection(&ctx, 0, 5, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

        // Shift+Left: shrink non-empty selection by 1 character (0..4).
        let changes = update_single_line_selection(&ctx, 0, 4, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

        // Right arrow collapses forward selection 0..4 to its right edge 4..4 -> Next.
        let changes = update_single_line_selection(&ctx, 4, 4, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Unknown);

        // Shift+Left from caret 4..4 -> backward selection 4..3.
        let changes = update_single_line_selection(&ctx, 4, 3, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

        // Shift+Right shrinks 1-char backward selection 4..3 back to caret 4..4 -> Next + Character.
        let changes = update_single_line_selection(&ctx, 4, 4, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

        // Cmd+A: select all (0..11) -> SelectionExtend + Document.
        let changes = update_single_line_selection(&ctx, 0, 11, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Document);

        // Left arrow collapses 0..11 to left edge 0..0 -> Previous.
        let changes = update_single_line_selection(&ctx, 0, 0, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Unknown);
    }

    #[test]
    fn text_edits_emit_edit_state_change_and_edit_type() {
        let ctx = make_single_line_input("hell", &[], 4, 4, NodeId(1));

        let update_text = |text: &str, word_starts: &[u8], anchor: usize, focus: usize| {
            let mut input = Node::new(Role::TextInput);
            input.set_children(vec![NodeId(2)]);
            input.set_text_selection(make_sel(NodeId(2), anchor, NodeId(2), focus));
            let run = make_run(text, word_starts);
            text_selection_changes(
                &ctx,
                TreeUpdate {
                    nodes: vec![(NodeId(1), input), (NodeId(2), run)],
                    tree: None,
                    tree_id: TreeId::ROOT,
                    focus: NodeId(1),
                },
            )
        };

        // Typing a single character 'o' -> Edit + Typing + Next + Character.
        let changes = update_text("hello", &[], 5, 5);
        assert_eq!(
            changes,
            vec![(
                NodeId(1),
                TextSelectionChange {
                    change_type: TextStateChangeType::Edit,
                    direction: TextSelectionDirection::Next,
                    granularity: TextSelectionGranularity::Character,
                    edit_type: Some(TextEditType::Typing),
                    state_sync: false,
                    changed_focus: false,
                }
            )]
        );

        // Pasting " world" -> Edit + Insert + Next + Unknown.
        let changes = update_text("hello world", &[6], 11, 11);
        assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
        assert_eq!(changes[0].1.edit_type, Some(TextEditType::Insert));
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Unknown);

        // Single-character backspace -> Edit + Delete + Previous + Character.
        let changes = update_text("hello worl", &[6], 10, 10);
        assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
        assert_eq!(changes[0].1.edit_type, Some(TextEditType::Delete));
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

        // Select "worl" (6..10), then type '!' -> replaces selection with 1 char -> Edit + Typing.
        assert_eq!(update_single_line_selection(&ctx, 6, 10, NodeId(1)).len(), 1);
        let changes = update_text("hello !", &[6], 7, 7);
        assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
        assert_eq!(changes[0].1.edit_type, Some(TextEditType::Typing));
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);
    }

    #[test]
    fn multiline_line_deletion_and_emoji_character_steps() {
        // Removing a TextRun child while moving selection back to line 0 must still classify as Edit.
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut input = Node::new(Role::MultilineTextInput);
        input.set_children(vec![NodeId(2), NodeId(3)]);
        input.set_text_selection(make_sel(NodeId(3), 0, NodeId(3), 0));
        let run0 = make_run("a😀b
", &[]);
        let run1 = make_run("tail", &[]);
        let ctx = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), input),
                (NodeId(2), run0),
                (NodeId(3), run1),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        });

        // Delete line 1 (NodeId(3) removed) and move caret to end of line 0.
        let mut input_after = Node::new(Role::MultilineTextInput);
        input_after.set_children(vec![NodeId(2)]);
        input_after.set_text_selection(make_sel(NodeId(2), 3, NodeId(2), 3));
        let run0_after = make_run("a😀b", &[]);
        let changes = text_selection_changes(
            &ctx,
            TreeUpdate {
                nodes: vec![(NodeId(1), input_after), (NodeId(2), run0_after)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
            },
        );
        assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
        assert_eq!(changes[0].1.edit_type, Some(TextEditType::Delete));
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);

        // Move backward across 'b' (3 -> 2), then across surrogate-pair emoji '😀' (2 -> 1).
        let mut step1 = Node::new(Role::MultilineTextInput);
        step1.set_children(vec![NodeId(2)]);
        step1.set_text_selection(make_sel(NodeId(2), 2, NodeId(2), 2));
        let changes = text_selection_changes(
            &ctx,
            TreeUpdate {
                nodes: vec![(NodeId(1), step1)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
            },
        );
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

        let mut step2 = Node::new(Role::MultilineTextInput);
        step2.set_children(vec![NodeId(2)]);
        step2.set_text_selection(make_sel(NodeId(2), 1, NodeId(2), 1));
        let changes = text_selection_changes(
            &ctx,
            TreeUpdate {
                nodes: vec![(NodeId(1), step2)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
            },
        );
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);
    }

    #[test]
    fn double_click_word_selection_reports_word_granularity() {
        let ctx = make_single_line_input("hello world", &[6], 2, 2, NodeId(1));
        let changes = update_single_line_selection(&ctx, 0, 5, NodeId(1));
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);
    }

    #[test]
    fn focus_change_and_readonly_set_sync_flags() {
        // Focus starts on window (NodeId(0)), then moves to input (NodeId(1)) alongside selection.
        let ctx = make_single_line_input("hello", &[], 0, 0, NodeId(0));
        let changes = update_single_line_selection(&ctx, 5, 5, NodeId(1));
        assert!(changes[0].1.changed_focus);
        assert!(changes[0].1.state_sync);

        // Subsequent move while already focused clears both flags.
        let changes = update_single_line_selection(&ctx, 4, 4, NodeId(1));
        assert!(!changes[0].1.changed_focus);
        assert!(!changes[0].1.state_sync);

        // Read-only text input sets state_sync = true even when focused.
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut ro = Node::new(Role::TextInput);
        ro.set_read_only();
        ro.set_children(vec![NodeId(2)]);
        ro.set_text_selection(make_sel(NodeId(2), 0, NodeId(2), 0));
        let run = make_run("hello", &[]);
        let ro_ctx = make_context(TreeUpdate {
            nodes: vec![(NodeId(0), root), (NodeId(1), ro), (NodeId(2), run)],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        });
        let mut ro_next = Node::new(Role::TextInput);
        ro_next.set_read_only();
        ro_next.set_children(vec![NodeId(2)]);
        ro_next.set_text_selection(make_sel(NodeId(2), 1, NodeId(2), 1));
        let changes = text_selection_changes(
            &ro_ctx,
            TreeUpdate {
                nodes: vec![(NodeId(1), ro_next)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
            },
        );
        assert!(!changes[0].1.changed_focus);
        assert!(changes[0].1.state_sync);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);
    }

    #[test]
    fn long_text_selection_and_edit_metadata() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut field = Node::new(Role::MultilineTextInput);
        field.set_value("hello world\nsecond line");
        field.set_text_selection(make_sel(NodeId(1), 0, NodeId(1), 0));
        let ctx = make_context(TreeUpdate {
            nodes: vec![(NodeId(0), root), (NodeId(1), field)],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        });

        let update_long = |text: &str, anchor: usize, focus: usize| {
            let mut field = Node::new(Role::MultilineTextInput);
            field.set_value(text);
            field.set_text_selection(make_sel(NodeId(1), anchor, NodeId(1), focus));
            text_selection_changes(
                &ctx,
                TreeUpdate {
                    nodes: vec![(NodeId(1), field)],
                    tree: None,
                    tree_id: TreeId::ROOT,
                    focus: NodeId(1),
                },
            )
        };

        // Character forward.
        let changes = update_long("hello world\nsecond line", 1, 1);
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

        // Word forward (1 -> 5, "hello| world").
        let changes = update_long("hello world\nsecond line", 5, 5);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

        // Line down (line 0 -> line 1).
        let changes = update_long("hello world\nsecond line", 17, 17);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

        // Extend forward by 1 char.
        let changes = update_long("hello world\nsecond line", 17, 18);
        assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

        // Type '!' at end.
        assert_eq!(update_long("hello world\nsecond line", 23, 23).len(), 1);
        let changes = update_long("hello world\nsecond line!", 24, 24);
        assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
        assert_eq!(changes[0].1.edit_type, Some(TextEditType::Typing));
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

        // Backspace '!'.
        let changes = update_long("hello world\nsecond line", 23, 23);
        assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
        assert_eq!(changes[0].1.edit_type, Some(TextEditType::Delete));
        assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
        assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);
    }

    #[test]
    fn user_info_dictionary_populates_expected_ax_keys() {
        let ctx = make_single_line_input("hello world", &[6], 0, 0, NodeId(1));
        let full_id = ctx.tree.borrow().state().focus_id().unwrap();
        let platform_node = ctx.get_or_create_platform_node(full_id);

        // Selection move dictionary: no AXTextEditType key.
        let move_change = TextSelectionChange {
            change_type: TextStateChangeType::SelectionMove,
            direction: TextSelectionDirection::Next,
            granularity: TextSelectionGranularity::Word,
            edit_type: None,
            state_sync: false,
            changed_focus: false,
        };
        let dict = build_text_selection_user_info(&platform_node, move_change);
        assert_eq!(
            user_info_usize(&dict, AX_TEXT_STATE_CHANGE_TYPE_KEY),
            Some(TextStateChangeType::SelectionMove as usize)
        );
        assert_eq!(
            user_info_usize(&dict, AX_TEXT_SELECTION_DIRECTION_KEY),
            Some(TextSelectionDirection::Next as usize)
        );
        assert_eq!(
            user_info_usize(&dict, AX_TEXT_SELECTION_GRANULARITY_KEY),
            Some(TextSelectionGranularity::Word as usize)
        );
        assert_eq!(user_info_bool(&dict, AX_TEXT_STATE_SYNC_KEY), Some(false));
        assert_eq!(
            user_info_bool(&dict, AX_TEXT_SELECTION_CHANGED_FOCUS_KEY),
            Some(false)
        );
        assert_eq!(user_info_usize(&dict, AX_TEXT_EDIT_TYPE_KEY), None);
        let elem_key = NSString::from_str(AX_TEXT_CHANGE_ELEMENT_KEY);
        let elem = dict
            .get(&*elem_key)
            .expect("AXTextChangeElement must be populated");
        let platform_obj: &AnyObject = &platform_node;
        assert!(std::ptr::eq(
            elem as *const AnyObject,
            platform_obj as *const AnyObject
        ));

        // Edit dictionary: includes AXTextEditType and changed focus/sync flags.
        let edit_change = TextSelectionChange {
            change_type: TextStateChangeType::Edit,
            direction: TextSelectionDirection::Previous,
            granularity: TextSelectionGranularity::Character,
            edit_type: Some(TextEditType::Delete),
            state_sync: true,
            changed_focus: true,
        };
        let edit_dict = build_text_selection_user_info(&platform_node, edit_change);
        assert_eq!(
            user_info_usize(&edit_dict, AX_TEXT_STATE_CHANGE_TYPE_KEY),
            Some(TextStateChangeType::Edit as usize)
        );
        assert_eq!(
            user_info_usize(&edit_dict, AX_TEXT_SELECTION_DIRECTION_KEY),
            Some(TextSelectionDirection::Previous as usize)
        );
        assert_eq!(
            user_info_usize(&edit_dict, AX_TEXT_SELECTION_GRANULARITY_KEY),
            Some(TextSelectionGranularity::Character as usize)
        );
        assert_eq!(
            user_info_usize(&edit_dict, AX_TEXT_EDIT_TYPE_KEY),
            Some(TextEditType::Delete as usize)
        );
        assert_eq!(
            user_info_bool(&edit_dict, AX_TEXT_STATE_SYNC_KEY),
            Some(true)
        );
        assert_eq!(
            user_info_bool(&edit_dict, AX_TEXT_SELECTION_CHANGED_FOCUS_KEY),
            Some(true)
        );
    }
}
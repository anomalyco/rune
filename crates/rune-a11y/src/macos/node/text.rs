//! macOS text, attributed-string, spelling, and coordinate-conversion helpers for [`PlatformNode`].

#![allow(unsafe_code)]

use rune_objc::app_kit::{
    NSAccessibilityMarkedMisspelledTextAttribute, NSAccessibilityMisspelledTextAttribute, NSView,
};
use rune_objc::foundation::{
    NSAttributedString, NSMutableAttributedString, NSMutableDictionary, NSNumber,
};
use rune_objc::{
    AnyObject, NSInteger, NSPoint, NSRange, NSRect, NSSize, NSString, Retained, msg_send,
};

use crate::filter::{VisibleClip, visible_clip_rect};
use crate::long_text::{
    DrawnLine, Text, Unit, bounding_boxes, byte_at_point, drawn_state, long_text,
};
use crate::text::{TextPosition as ResolvedPosition, TextRange};
use crate::{
    Action, ActionData, ActionRequest, NodeId, NodeRef, Point, Rect, TextPosition, TextSelection,
    common_filter as filter,
};

use super::super::{is_kind_of, ns_string};
use super::PlatformNode;

pub(crate) fn from_ns_range<'a>(node: &'a NodeRef<'a>, ns_range: NSRange) -> Option<TextRange<'a>> {
    let pos = node.text_position_from_global_utf16_index(ns_range.location)?;
    let mut range = pos.to_degenerate_range();
    if ns_range.length > 0 {
        let end_index = ns_range.location.checked_add(ns_range.length)?;
        let end = node.text_position_from_global_utf16_index(end_index)?;
        range.set_end(end);
    }
    Some(range)
}

pub(crate) fn to_ns_range(range: &TextRange<'_>) -> NSRange {
    let start = range.start().to_global_utf16_index();
    let end = range.end().to_global_utf16_index();
    NSRange::new(start, end.saturating_sub(start))
}

pub(crate) fn to_ns_range_for_character(pos: &ResolvedPosition<'_>) -> NSRange {
    let mut range = pos.to_degenerate_range();
    if !pos.is_document_end() {
        range.set_end(pos.forward_to_character_end());
    }
    to_ns_range(&range)
}

/// Converts a screen-space `NSPoint` into `view`'s physical pixel coordinates via AppKit.
///
/// Callers must invoke this BEFORE acquiring any `RefCell` borrow or `SharedA11yTree` read lock
/// so AppKit queries never execute while Rust locks are held.
pub(crate) fn view_point_from_ns_point(view: &NSView, point: NSPoint) -> Point {
    let Some(window) = view.window() else {
        return Point::ZERO;
    };
    let point = window.convert_point_from_screen(point);
    let point = view.convert_point_from_view(point, None);
    let factor = window.backing_scale_factor();
    Point::new(
        point.x * factor,
        if view.is_flipped() {
            point.y * factor
        } else {
            let view_bounds = view.bounds();
            (view_bounds.size.height - point.y) * factor
        },
    )
}

pub(crate) fn to_ns_rect(view: &NSView, rect: Rect) -> NSRect {
    let Some(window) = view.window() else {
        return NSRect::default();
    };
    let factor = window.backing_scale_factor();
    let rect = NSRect {
        origin: NSPoint {
            x: rect.x0 / factor,
            y: if view.is_flipped() {
                rect.y0 / factor
            } else {
                let view_bounds = view.bounds();
                view_bounds.size.height - rect.y1 / factor
            },
        },
        size: NSSize {
            width: rect.width() / factor,
            height: rect.height() / factor,
        },
    };
    let rect = view.convert_rect_to_view(rect, None);
    window.convert_rect_to_screen(rect)
}

struct LongStyleSpan<'a> {
    start: usize,
    end: usize,
    is_spelling_error: bool,
    is_highlighted: bool,
    language: Option<&'a str>,
}

fn attributed_text_part_with_lang(
    text: &str,
    is_spelling_error: bool,
    is_highlighted: bool,
    language: Option<&str>,
) -> Retained<NSAttributedString> {
    let ns_text = NSString::from_str(text);
    if !is_spelling_error && !is_highlighted && language.is_none() {
        return NSAttributedString::from_nsstring(&ns_text);
    }
    let capacity = usize::from(is_spelling_error) * 2
        + usize::from(is_highlighted)
        + usize::from(language.is_some());
    let attrs = NSMutableDictionary::with_capacity(capacity);
    if is_spelling_error {
        let yes = NSNumber::new_bool(true);
        // SAFETY: `NSAccessibility*Attribute` extern statics are immutable AppKit `NSString *` keys
        // conforming to `NSCopying`, and `yes` is a live `NSNumber` boolean.
        unsafe {
            attrs.set_object_for_key(
                yes.as_any_object(),
                NSAccessibilityMarkedMisspelledTextAttribute,
            );
            attrs.set_object_for_key(yes.as_any_object(), NSAccessibilityMisspelledTextAttribute);
        }
    }
    if is_highlighted {
        let yes = NSNumber::new_bool(true);
        // SAFETY: `ns_string!("AXHighlight")` is a process-lifetime non-null `NSString *` key
        // conforming to `NSCopying`, and `yes` is a live `NSNumber` boolean.
        unsafe {
            attrs.set_object_for_key(yes.as_any_object(), ns_string!("AXHighlight"));
        }
    }
    if let Some(tag) = language {
        let ns_lang = NSString::from_str(tag).into_retained();
        // SAFETY: `ns_string!("AXLanguage")` is a process-lifetime non-null `NSString *` key
        // conforming to `NSCopying`, and `ns_lang` is a live `NSString` value.
        unsafe {
            attrs.set_object_for_key(&ns_lang, ns_string!("AXLanguage"));
        }
    }
    // SAFETY: `attrs` contains `NSString` accessibility attribute keys paired with matching
    // `NSNumber` / `NSString` values.
    unsafe { NSAttributedString::with_string_attributes(&ns_text, Some(&attrs)) }
}

fn attributed_text_part(
    node: &NodeRef<'_>,
    text: &str,
    is_spelling_error: bool,
    is_highlighted: bool,
) -> Retained<NSAttributedString> {
    attributed_text_part_with_lang(text, is_spelling_error, is_highlighted, node.language())
}

/// Merged contiguous UTF-8 byte spans of drawn segments whose spelling, highlight, or resolved
/// language differs from the field's default `(false, false, field_lang)`.
fn long_style_spans<'a>(
    drawn: &[DrawnLine<'a>],
    field_lang: Option<&'a str>,
) -> Vec<LongStyleSpan<'a>> {
    let mut out: Vec<LongStyleSpan<'a>> = Vec::new();
    for d in drawn {
        if d.start >= d.end {
            continue;
        }
        let is_spelling_error = d.node.data().is_spelling_error();
        let is_highlighted = d.node.data().is_highlighted();
        let language = d.node.language();
        if !is_spelling_error && !is_highlighted && language == field_lang {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.end == d.start
            && last.is_spelling_error == is_spelling_error
            && last.is_highlighted == is_highlighted
            && last.language == language
        {
            last.end = d.end;
        } else {
            out.push(LongStyleSpan {
                start: d.start,
                end: d.end,
                is_spelling_error,
                is_highlighted,
                language,
            });
        }
    }
    out
}

/// Contiguous `(start, end)` UTF-8 byte span sharing uniform `(is_spelling_error, language)`
/// attributes around byte offset `at`, falling back to `(false, field_lang)` outside drawn lines.
fn long_style_run_at<'a>(
    drawn: &[DrawnLine<'a>],
    text_len: usize,
    at: usize,
    field_lang: Option<&'a str>,
) -> (usize, usize) {
    let at = at.min(text_len);
    let spans = long_style_spans(drawn, field_lang);
    if spans.is_empty() {
        return (0, text_len);
    }
    if at == text_len {
        return spans.last().map_or((0, text_len), |span| {
            if span.end == text_len { (span.start, span.end) } else { (span.end, text_len) }
        });
    }
    let idx = spans.partition_point(|span| span.end <= at);
    if let Some(span) = spans.get(idx)
        && span.start <= at
    {
        return (span.start, span.end);
    }
    let start = if idx > 0 { spans[idx - 1].end } else { 0 };
    let end = spans.get(idx).map_or(text_len, |span| span.start);
    (start, end)
}

fn long_ns_range(text: Text<'_>, a: usize, b: usize, key: u64) -> NSRange {
    let (start, len) = text.utf16_span_with(a, b, key);
    NSRange::new(start, len)
}

fn long_bytes(text: Text<'_>, range: NSRange, key: u64) -> (usize, usize) {
    (
        text.from_utf16_with(range.location, key),
        text.from_utf16_with(range.location.saturating_add(range.length), key),
    )
}

fn long_char(text: Text<'_>, index: usize, key: u64) -> NSRange {
    let at = text.from_utf16_with(index, key);
    long_ns_range(text, at, text.next(at, Unit::Character), key)
}

fn is_run_visible(run: &NodeRef<'_>, root_id: NodeId, doc_clip: Option<Rect>) -> bool {
    if run.is_hidden() {
        return false;
    }
    let Some(bounds) = run.bounding_box() else {
        return false;
    };
    if bounds.is_empty() {
        return false;
    }
    let mut visible = match doc_clip {
        Some(clip) => bounds.intersect(clip),
        None => bounds,
    };
    if visible.is_empty() {
        return false;
    }
    let mut cur = run.parent();
    while let Some(ancestor) = cur {
        if ancestor.id() == root_id {
            break;
        }
        if ancestor.is_hidden() {
            return false;
        }
        if ancestor.clips_children()
            && let Some(clip) = ancestor.bounding_box()
        {
            visible = visible.intersect(clip);
            if visible.is_empty() {
                return false;
            }
        }
        cur = ancestor.parent();
    }
    true
}
impl PlatformNode {
    pub(super) fn text_number_of_characters(&self) -> NSInteger {
        self.resolve(|node| {
            if let Some((text, _)) = long_text(node) {
                let state = drawn_state(node, text);
                return text.utf16_with(text.len(), state.content_key) as _;
            }
            if node.supports_text_ranges() {
                node.document_range().end().to_global_utf16_index() as _
            } else {
                0
            }
        })
        .unwrap_or(0)
    }

    pub(super) fn text_selected_text(&self) -> Option<NSString> {
        self.resolve(|node| {
            if let Some((text, s)) = long_text(node) {
                return Some(NSString::from_str(
                    text.slice(s.anchor.character_index, s.focus.character_index),
                ));
            }
            if let Some(range) = node.text_selection() {
                let text = range.text();
                return Some(NSString::from_str(&text));
            }
            None
        })
        .flatten()
    }

    pub(super) fn text_selected_text_range(&self) -> NSRange {
        self.resolve(|node| {
            if let Some((text, s)) = long_text(node) {
                let state = drawn_state(node, text);
                return long_ns_range(
                    text,
                    s.anchor.character_index,
                    s.focus.character_index,
                    state.content_key,
                );
            }
            if let Some(range) = node.text_selection() {
                return to_ns_range(&range);
            }
            NSRange::new(0, 0)
        })
        .unwrap_or_else(|| NSRange::new(0, 0))
    }

    pub(super) fn text_insertion_point_line_number(&self) -> NSInteger {
        self.resolve(|node| {
            if let Some((text, s)) = long_text(node) {
                let state = drawn_state(node, text);
                return text.line_of_in(text.clamp(s.focus.character_index), &state) as _;
            }
            if node.supports_text_ranges()
                && let Some(pos) = node.text_selection_focus()
            {
                return pos.to_line_index() as _;
            }
            0
        })
        .unwrap_or(0)
    }

    pub(super) fn text_range_for_line(&self, line_index: NSInteger) -> NSRange {
        self.resolve(|node| {
            if let Some((text, _)) = long_text(node) {
                let state = drawn_state(node, text);
                let line = usize::try_from(line_index)
                    .ok()
                    .and_then(|n| text.line_in(n, &state));
                return line.map_or_else(
                    || NSRange::new(0, 0),
                    |(a, b)| long_ns_range(text, a, b, state.content_key),
                );
            }
            if node.supports_text_ranges()
                && line_index >= 0
                && let Some(range) = node.line_range_from_index(line_index as _)
            {
                return to_ns_range(&range);
            }
            NSRange::new(0, 0)
        })
        .unwrap_or_else(|| NSRange::new(0, 0))
    }

    pub(super) fn text_range_for_position(&self, point: NSPoint) -> NSRange {
        if !self.on_main_thread() {
            return NSRange::new(0, 0);
        }
        // Convert the screen-space `NSPoint` via AppKit BEFORE acquiring the tree read lock.
        let Ok(Some(view_point)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.try_ivars()?.context.upgrade()?;
            let view = context.view.load()?;
            Some(view_point_from_ns_point(&view, point))
        })) else {
            return NSRange::new(0, 0);
        };
        self.resolve(|node| {
            let pt = node.transform().inverse() * view_point;
            if let Some((text, s)) = long_text(node) {
                let state = drawn_state(node, text);
                let at = byte_at_point(node, text, pt, true)
                    .unwrap_or_else(|| text.clamp(s.focus.character_index));
                return long_ns_range(text, at, text.next(at, Unit::Character), state.content_key);
            }
            if node.supports_text_ranges() {
                let pos = node.text_position_at_point(pt);
                return to_ns_range_for_character(&pos);
            }
            NSRange::new(0, 0)
        })
        .unwrap_or_else(|| NSRange::new(0, 0))
    }

    pub(super) fn text_string_for_range(&self, range: NSRange) -> Option<NSString> {
        self.resolve(|node| {
            if let Some((text, _)) = long_text(node) {
                let state = drawn_state(node, text);
                let (a, b) = long_bytes(text, range, state.content_key);
                return Some(NSString::from_str(text.slice(a, b)));
            }
            if node.supports_text_ranges()
                && let Some(range) = from_ns_range(node, range)
            {
                let text = range.text();
                return Some(NSString::from_str(&text));
            }
            None
        })
        .flatten()
    }

    pub(super) fn text_attributed_string_for_range(
        &self,
        range: NSRange,
    ) -> Option<Retained<NSAttributedString>> {
        self.resolve(|node| {
            if let Some((text, _)) = long_text(node) {
                let state = drawn_state(node, text);
                let (a, b) = long_bytes(text, range, state.content_key);
                let result = NSMutableAttributedString::new();
                // SAFETY: `result` is a valid `NSMutableAttributedString`.
                unsafe {
                    let (): () = msg_send![&result, beginEditing];
                }
                let mut cursor = a;
                for span in long_style_spans(&state.lines, node.language()) {
                    let ov_start = cursor.max(a.max(span.start));
                    let ov_end = b.min(span.end);
                    if ov_start >= ov_end {
                        continue;
                    }
                    if cursor < ov_start {
                        let part = attributed_text_part(node, text.slice(cursor, ov_start), false, false);
                        // SAFETY: `result` and `part` are valid attributed strings.
                        unsafe {
                            let (): () =
                                msg_send![&result, appendAttributedString: part.as_ptr()];
                        }
                    }
                    let part = attributed_text_part_with_lang(
                        text.slice(ov_start, ov_end),
                        span.is_spelling_error,
                        span.is_highlighted,
                        span.language,
                    );
                    // SAFETY: `result` and `part` are valid attributed strings.
                    unsafe {
                        let (): () = msg_send![&result, appendAttributedString: part.as_ptr()];
                    }
                    cursor = ov_end;
                }
                if cursor < b {
                    let part = attributed_text_part(node, text.slice(cursor, b), false, false);
                    // SAFETY: `result` and `part` are valid attributed strings.
                    unsafe {
                        let (): () = msg_send![&result, appendAttributedString: part.as_ptr()];
                    }
                }
                // SAFETY: Balances `beginEditing` on `result`.
                unsafe {
                    let (): () = msg_send![&result, endEditing];
                }
                // SAFETY: `NSMutableAttributedString` subclasses `NSAttributedString`.
                return Some(unsafe { result.cast::<NSAttributedString>() });
            }
            if node.supports_text_ranges()
                && let Some(range) = from_ns_range(node, range)
            {
                let result = NSMutableAttributedString::new();
                // SAFETY: `result` is a valid `NSMutableAttributedString`.
                unsafe {
                    let (): () = msg_send![&result, beginEditing];
                }
                range.traverse_text::<_, ()>(|run_node, slice| {
                    let part = attributed_text_part(
                        run_node,
                        slice,
                        run_node.data().is_spelling_error(),
                        run_node.is_marked_text(),
                    );
                    // SAFETY: `result` and `part` are valid attributed strings.
                    unsafe {
                        let (): () = msg_send![&result, appendAttributedString: part.as_ptr()];
                    }
                    None
                });
                // SAFETY: Balances `beginEditing` on `result`.
                unsafe {
                    let (): () = msg_send![&result, endEditing];
                }
                // SAFETY: `NSMutableAttributedString` subclasses `NSAttributedString`.
                return Some(unsafe { result.cast::<NSAttributedString>() });
            }
            None
        })
        .flatten()
    }

    pub(super) fn text_frame_for_range(&self, range: NSRange) -> NSRect {
        let Some((view, rect)) = self
            .resolve_with_context(|node, _, context| {
                let view = context.view.load()?;
                let rect = if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    let (a, b) = long_bytes(text, range, state.content_key);
                    bounding_boxes(node, text, a, b)
                        .into_iter()
                        .reduce(|r1, r2| r1.union(r2))?
                } else if node.supports_text_ranges()
                    && let Some(range) = from_ns_range(node, range)
                {
                    range
                        .bounding_boxes()
                        .into_iter()
                        .reduce(|r1, r2| r1.union(r2))?
                } else {
                    return None;
                };
                Some((view, rect))
            })
            .flatten()
        else {
            return NSRect::default();
        };
        to_ns_rect(&view, rect)
    }

    pub(super) fn text_line_for_index(&self, index: NSInteger) -> NSInteger {
        self.resolve(|node| {
            if let Some((text, _)) = long_text(node) {
                let state = drawn_state(node, text);
                return text.line_of_in(
                    text.from_utf16_with(index.max(0) as _, state.content_key),
                    &state,
                ) as _;
            }
            if node.supports_text_ranges()
                && index >= 0
                && let Some(pos) = node.text_position_from_global_utf16_index(index as _)
            {
                return pos.to_line_index() as _;
            }
            0
        })
        .unwrap_or(0)
    }

    pub(super) fn text_range_for_index(&self, index: NSInteger) -> NSRange {
        self.resolve(|node| {
            if let Some((text, _)) = long_text(node) {
                let state = drawn_state(node, text);
                return long_char(text, index.max(0) as _, state.content_key);
            }
            if node.supports_text_ranges()
                && index >= 0
                && let Some(pos) = node.text_position_from_global_utf16_index(index as _)
            {
                return to_ns_range_for_character(&pos);
            }
            NSRange::new(0, 0)
        })
        .unwrap_or_else(|| NSRange::new(0, 0))
    }

    pub(super) fn text_style_range_for_index(&self, index: NSInteger) -> NSRange {
        self.resolve(|node| {
            if let Some((text, _)) = long_text(node) {
                let state = drawn_state(node, text);
                let at = text.from_utf16_with(index.max(0) as _, state.content_key);
                let (span_a, span_b) =
                    long_style_run_at(&state.lines, text.len(), at, node.language());
                return long_ns_range(text, span_a, span_b, state.content_key);
            }
            if node.supports_text_ranges()
                && index >= 0
                && let Some(pos) = node.text_position_from_global_utf16_index(index as _)
            {
                let start = if pos.is_format_start() {
                    pos
                } else {
                    pos.backward_to_format_start()
                };
                let end = pos.forward_to_format_end();
                let mut fmt_range = start.to_degenerate_range();
                fmt_range.set_end(end);
                let mut run_start = start.to_global_utf16_index();
                let mut run_end = end.to_global_utf16_index();
                let cur = pos.to_global_utf16_index();
                let want_spelling = pos.inner_node().data().is_spelling_error();
                let want_highlighted = pos.inner_node().is_marked_text();
                let want_lang = pos.inner_node().language();
                let mut at = run_start;
                let mut past_cur = false;
                fmt_range.traverse_text::<_, ()>(|run_node, slice| {
                    let len = slice.encode_utf16().count();
                    let next = at + len;
                    let matches = run_node.data().is_spelling_error() == want_spelling
                        && run_node.is_marked_text() == want_highlighted
                        && run_node.language() == want_lang;
                    if !past_cur {
                        if next <= cur {
                            if !matches {
                                run_start = next;
                            }
                        } else {
                            past_cur = true;
                            if matches {
                                run_end = next;
                            } else {
                                run_end = at;
                                return Some(());
                            }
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
                return NSRange::new(run_start, run_end.saturating_sub(run_start));
            }
            NSRange::new(0, 0)
        })
        .unwrap_or_else(|| NSRange::new(0, 0))
    }

    pub(super) fn text_visible_character_range(&self) -> NSRange {
        self.resolve(|node| {
            let doc_clip = match visible_clip_rect(node) {
                VisibleClip::Hidden => return NSRange::new(0, 0),
                VisibleClip::Unbounded => None,
                VisibleClip::Rect(rect) => Some(rect),
            };
            let root_id = node.id();
            if let Some((text, _)) = long_text(node) {
                if text.is_empty() {
                    return NSRange::new(0, 0);
                }
                let state = drawn_state(node, text);
                let mut first = None;
                let mut last = None;
                for line in &state.lines {
                    if line.start < line.end && is_run_visible(&line.node, root_id, doc_clip) {
                        first.get_or_insert(line.start);
                        last = Some(line.end);
                    }
                }
                return match (first, last) {
                    (Some(a), Some(b)) => long_ns_range(text, a, b, state.content_key),
                    _ => NSRange::new(0, 0),
                };
            }
            if node.supports_text_ranges() {
                let mut at = 0usize;
                let mut first = None;
                let mut last = None;
                node.document_range().traverse_text::<_, ()>(|run_node, slice| {
                    let len = slice.encode_utf16().count();
                    let next = at + len;
                    if len > 0 && is_run_visible(run_node, root_id, doc_clip) {
                        first.get_or_insert(at);
                        last = Some(next);
                    }
                    at = next;
                    None
                });
                if let (Some(start), Some(end)) = (first, last) {
                    return NSRange::new(start, end.saturating_sub(start));
                }
            }
            NSRange::new(0, 0)
        })
        .unwrap_or_else(|| NSRange::new(0, 0))
    }

    pub(super) fn text_set_selected_text(&self, value: Option<&AnyObject>) {
        if !self.on_main_thread() {
            return;
        }
        let Some(value) = value else {
            return;
        };
        if !is_kind_of(value, rune_objc::class!(NSString)) {
            return;
        }
        // SAFETY: Verified above via `isKindOfClass:` that `value` is an `NSString`.
        let text = unsafe { NSString::read_ptr(std::ptr::from_ref(value)) };
        let _ = self.resolve_action(|node, tree| {
            if node.is_disabled()
                || node.is_read_only()
                || !node.supports_action(Action::ReplaceSelectedText, &filter)
            {
                return None;
            }
            let (target_node, target_tree) = tree.locate_node(node.id())?;
            Some(ActionRequest {
                action: Action::ReplaceSelectedText,
                target_tree,
                target_node,
                data: Some(ActionData::Value(text.into())),
            })
        });
    }
    pub(super) fn text_set_selected_text_range(&self, range: NSRange) {
        let _ = self.resolve_action(|node, tree| {
            if let Some((text, _)) = long_text(node) {
                let state = drawn_state(node, text);
                let (a, b) = long_bytes(text, range, state.content_key);
                let (target_node, target_tree) = node.locate();
                let at = |character_index| TextPosition { node: target_node, character_index };
                return Some(ActionRequest {
                    action: Action::SetTextSelection,
                    target_tree,
                    target_node,
                    data: Some(ActionData::SetTextSelection(TextSelection {
                        anchor: at(a),
                        focus: at(b),
                    })),
                });
            }
            if node.supports_text_ranges()
                && let Some(range) = from_ns_range(node, range)
                && let Some((target_node, target_tree)) = tree.locate_node(node.id())
            {
                return Some(ActionRequest {
                    action: Action::SetTextSelection,
                    target_tree,
                    target_node,
                    data: Some(ActionData::SetTextSelection(range.to_text_selection())),
                });
            }
            None
        });
    }
}
#[cfg(test)]
#[path = "../text_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "../text_edit_tests.rs"]
mod edit_tests;
#[cfg(test)]
#[path = "../mark_tests.rs"]
mod mark_tests;

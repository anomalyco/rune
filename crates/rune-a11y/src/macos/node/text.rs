//! macOS text, attributed-string, spelling, and coordinate-conversion helpers for [`PlatformNode`].

#![allow(unsafe_code)]

use objc2::encode::{Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, msg_send};
use objc2_app_kit::*;
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSInteger, NSMutableAttributedString,
    NSMutableDictionary, NSNumber, NSPoint, NSRange, NSRect, NSSize, NSString, ns_string,
};

use crate::long_text::{
    Text, Unit, bounding_boxes, byte_at_point, drawn_state, long_text, spelling_run_at,
    spelling_spans,
};
use crate::text::{TextPosition as ResolvedPosition, TextRange};
use crate::{
    Action, ActionData, ActionRequest, Color, NodeRef, Point, Rect, TextAlign, TextPosition,
    TextSelection,
};

use super::PlatformNode;

pub(crate) fn from_ns_range<'a>(node: &'a NodeRef<'a>, ns_range: NSRange) -> Option<TextRange<'a>> {
    let pos = node.text_position_from_global_utf16_index(ns_range.location)?;
    let mut range = pos.to_degenerate_range();
    if ns_range.length > 0 {
        let end =
            node.text_position_from_global_utf16_index(ns_range.location + ns_range.length)?;
        range.set_end(end);
    }
    Some(range)
}

pub(crate) fn to_ns_range(range: &TextRange<'_>) -> NSRange {
    let start = range.start().to_global_utf16_index();
    let end = range.end().to_global_utf16_index();
    NSRange::from(start..end)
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
    let point = window.convertPointFromScreen(point);
    let point = view.convertPoint_fromView(point, None);
    let factor = window.backingScaleFactor();
    Point::new(
        point.x * factor,
        if view.isFlipped() {
            point.y * factor
        } else {
            let view_bounds = view.bounds();
            (view_bounds.size.height - point.y) * factor
        },
    )
}

pub(crate) fn to_ns_rect(view: &NSView, rect: Rect) -> NSRect {
    let Some(window) = view.window() else {
        return NSRect::ZERO;
    };
    let factor = window.backingScaleFactor();
    let rect = NSRect {
        origin: NSPoint {
            x: rect.x0 / factor,
            y: if view.isFlipped() {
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
    let rect = view.convertRect_toView(rect, None);
    window.convertRectToScreen(rect)
}

#[repr(C)]
struct CGColor {
    _private: [u8; 0],
}

// SAFETY: `CGColor` is an opaque CoreGraphics pointer type encoded as `^{CGColor=}`.
unsafe impl RefEncode for CGColor {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
}

fn to_color_attribute(color: Color) -> Retained<AnyObject> {
    let ns_color = NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(color.red) / 255.0,
        f64::from(color.green) / 255.0,
        f64::from(color.blue) / 255.0,
        f64::from(color.alpha) / 255.0,
    );
    // SAFETY: `-[NSColor CGColor]` returns a valid `CGColorRef` (toll-free bridged CFType).
    let cg_color: *const CGColor = unsafe { msg_send![&ns_color, CGColor] };
    // SAFETY: `CGColorRef` is a retainable CoreFoundation/Objective-C object.
    unsafe { Retained::retain(cg_color as *mut AnyObject).unwrap() }
}

fn attributed_text_part(
    node: &NodeRef<'_>,
    text: &str,
    is_spelling_error: bool,
) -> Retained<NSAttributedString> {
    let ns_text = NSString::from_str(text);
    let attrs = NSMutableDictionary::<NSAttributedStringKey, AnyObject>::new();
    // SAFETY: all `NSAccessibility*Attribute` / `Key` extern statics are immutable AppKit strings.
    unsafe {
        if let Some(color) = node.background_color() {
            attrs.insert(
                NSAccessibilityBackgroundColorTextAttribute,
                &*to_color_attribute(color),
            );
        }
        if let Some(color) = node.foreground_color() {
            attrs.insert(
                NSAccessibilityForegroundColorTextAttribute,
                &*to_color_attribute(color),
            );
        }
        let font_attrs = NSMutableDictionary::<NSAccessibilityFontAttributeKey, AnyObject>::new();
        if let Some(family) = node.font_family() {
            font_attrs.insert(NSAccessibilityFontFamilyKey, &*NSString::from_str(family));
        }
        if let Some(size) = node.font_size() {
            font_attrs.insert(NSAccessibilityFontSizeKey, &*NSNumber::new_f32(size));
        }
        if let Some(weight) = node.font_weight()
            && weight >= 700.0
        {
            font_attrs.insert(ns_string!("AXFontBold"), &*NSNumber::new_bool(true));
        }
        if node.is_italic() {
            font_attrs.insert(ns_string!("AXFontItalic"), &*NSNumber::new_bool(true));
        }
        if !font_attrs.is_empty() {
            attrs.insert(NSAccessibilityFontTextAttribute, &*font_attrs);
        }
        if let Some(deco) = node.underline() {
            attrs.insert(
                NSAccessibilityUnderlineTextAttribute,
                &*NSNumber::new_bool(true),
            );
            attrs.insert(
                NSAccessibilityUnderlineColorTextAttribute,
                &*to_color_attribute(deco.color),
            );
        }
        if let Some(deco) = node.strikethrough() {
            attrs.insert(
                NSAccessibilityStrikethroughTextAttribute,
                &*NSNumber::new_bool(true),
            );
            attrs.insert(
                NSAccessibilityStrikethroughColorTextAttribute,
                &*to_color_attribute(deco.color),
            );
        }
        if is_spelling_error {
            attrs.insert(
                NSAccessibilityMarkedMisspelledTextAttribute,
                &*NSNumber::new_bool(true),
            );
            attrs.insert(
                NSAccessibilityMisspelledTextAttribute,
                &*NSNumber::new_bool(true),
            );
        }
        if let Some(language) = node.language() {
            attrs.insert(
                NSAccessibilityLanguageTextAttribute,
                &*NSString::from_str(language),
            );
        }
        if let Some(align) = node.text_align() {
            let ns_align = match align {
                TextAlign::Left => NSTextAlignment::Left,
                TextAlign::Center => NSTextAlignment::Center,
                TextAlign::Right => NSTextAlignment::Right,
                TextAlign::Justify => NSTextAlignment::Justified,
            };
            attrs.insert(
                NSAccessibilityTextAlignmentAttribute,
                &*NSNumber::new_isize(ns_align.0),
            );
        }
        NSAttributedString::new_with_attributes(&ns_text, &attrs)
    }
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

    pub(super) fn text_selected_text(&self) -> Option<Retained<NSString>> {
        self.resolve(|node| {
            if let Some((text, s)) = long_text(node) {
                return Some(NSString::from_str(
                    text.slice(s.anchor.character_index, s.focus.character_index),
                ));
            }
            if node.supports_text_ranges()
                && let Some(range) = node.text_selection()
            {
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
            if node.supports_text_ranges()
                && let Some(range) = node.text_selection()
            {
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
            let context = self.ivars().context.upgrade()?;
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

    pub(super) fn text_string_for_range(&self, range: NSRange) -> Option<Retained<NSString>> {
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
                result.beginEditing();
                let mut cursor = a;
                for (ea, eb) in spelling_spans(&state.lines) {
                    let ov_start = cursor.max(a.max(ea));
                    let ov_end = b.min(eb);
                    if ov_start >= ov_end {
                        continue;
                    }
                    if cursor < ov_start {
                        let part = attributed_text_part(node, text.slice(cursor, ov_start), false);
                        result.appendAttributedString(&part);
                    }
                    let part = attributed_text_part(node, text.slice(ov_start, ov_end), true);
                    result.appendAttributedString(&part);
                    cursor = ov_end;
                }
                if cursor < b {
                    let part = attributed_text_part(node, text.slice(cursor, b), false);
                    result.appendAttributedString(&part);
                }
                result.endEditing();
                return Some(Retained::into_super(result));
            }
            if node.supports_text_ranges()
                && let Some(range) = from_ns_range(node, range)
            {
                let result = NSMutableAttributedString::new();
                result.beginEditing();
                range.traverse_text::<_, ()>(|run_node, slice| {
                    let part = attributed_text_part(
                        run_node,
                        slice,
                        run_node.data().is_spelling_error(),
                    );
                    result.appendAttributedString(&part);
                    None
                });
                result.endEditing();
                return Some(Retained::into_super(result));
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
            return NSRect::ZERO;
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
                let (span_a, span_b, _) = spelling_run_at(&state.lines, text.len(), at);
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
                let mut at = run_start;
                let mut past_cur = false;
                fmt_range.traverse_text::<_, ()>(|run_node, slice| {
                    let len = slice.encode_utf16().count();
                    let next = at + len;
                    let matches = run_node.data().is_spelling_error() == want_spelling;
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

//! Per-character, caret, selection, and hit-test geometry for iOS `UITextInput`.
//!
//! Answers `firstRectForRange:`, `caretRectForPosition:`, `selectionRectsForRange:`,
//! `closestPositionToPoint:`, `closestPositionToPoint:withinRange:`, and `characterRangeAtPoint:`
//! from `RuntimeCore::focused_field_lines` and [`TextDoc::field_byte`] / [`TextDoc::offset_of`].
//!
//! All geometry math compiles on every target so multi-line, wrapped, RTL, CJK, and emoji
//! surrogate-pair cases are verified on host targets without a Mac or simulator.

use crate::runtime::selection::field_lines::FieldLine;

use super::doc::{DocKind, TextDoc};

/// Default UIKit caret bar width in logical points.
pub(crate) const CARET_WIDTH: f32 = 2.0;
/// Fallback caret height in logical points when no line box is available yet.
pub(crate) const FALLBACK_CARET_HEIGHT: f32 = 18.0;
/// Minimum selection highlight width in points for an empty newline line box.
const EMPTY_LINE_SELECTION_WIDTH: f32 = 4.0;

/// One visual selection rectangle returned to UIKit's `UITextInput.selectionRectsForRange:`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SelectionRect {
    /// `[x, y, w, h]` in view points.
    pub(crate) rect: [f32; 4],
    pub(crate) contains_start: bool,
    pub(crate) contains_end: bool,
    pub(crate) rtl: bool,
    pub(crate) is_vertical: bool,
}

#[inline]
pub(crate) fn sanitize_caret_rect(rect: [f32; 4]) -> [f32; 4] {
    let x = if rect[0].is_finite() { rect[0] } else { 0.0 };
    let y = if rect[1].is_finite() { rect[1] } else { 0.0 };
    let w = if rect[2].is_finite() && rect[2] > 0.0 {
        rect[2]
    } else {
        CARET_WIDTH
    };
    let h = if rect[3].is_finite() && rect[3] > 0.0 {
        rect[3]
    } else {
        FALLBACK_CARET_HEIGHT
    };
    [x, y, w, h]
}

#[inline]
fn line_height(line: &FieldLine, fallback: [f32; 4]) -> f32 {
    if line.rect[3].is_finite() && line.rect[3] > 0.0 {
        line.rect[3]
    } else {
        sanitize_caret_rect(fallback)[3]
    }
}

#[inline]
fn line_leading_x(line: &FieldLine) -> f32 {
    if line.lengths.is_empty() {
        return line.rect[0];
    }
    if line.rtl {
        line.rect[0] + line.positions[0] + line.widths[0]
    } else {
        line.rect[0] + line.positions[0]
    }
}

#[inline]
fn line_trailing_x(line: &FieldLine) -> f32 {
    let Some(last) = line.lengths.len().checked_sub(1) else {
        return line.rect[0];
    };
    if line.rtl {
        line.rect[0] + line.positions[last]
    } else {
        line.rect[0] + line.positions[last] + line.widths[last]
    }
}

/// Whether cluster byte span `b0..b1` represents a line-breaking newline (`\n` or `\r\n`) inside
/// `doc`.
fn is_line_break_cluster(doc: &TextDoc, b0: usize, b1: usize) -> bool {
    let base = doc.base_start();
    let Some(l0) = b0.checked_sub(base) else {
        return false;
    };
    let Some(l1) = b1.checked_sub(base) else {
        return false;
    };
    matches!(doc.text().get(l0..l1), Some("\n" | "\r\n"))
}

/// Computes the caret `[x, y, w, h]` for UTF-16 offset `pos_u16` (`UITextInput.caretRectForPosition:`).
pub(crate) fn caret_rect_for_position(
    doc: &TextDoc,
    lines: &[FieldLine],
    fallback: [f32; 4],
    pos_u16: usize,
) -> [f32; 4] {
    let fallback = sanitize_caret_rect(fallback);
    if lines.is_empty() {
        return fallback;
    }
    let Some(target) = doc.field_byte(pos_u16) else {
        return fallback;
    };

    // Pass 1: find a line whose byte span strictly contains `target` (downstream affinity), or an
    // explicit trailing empty line anchored at `target`.
    for line in lines {
        if line.range.start == target && line.range.is_empty() {
            return [line.rect[0], line.rect[1], CARET_WIDTH, line_height(line, fallback)];
        }
        if line.range.start <= target && target < line.range.end {
            let h = line_height(line, fallback);
            let mut cur = line.range.start;
            for k in 0..line.lengths.len() {
                let len = usize::from(line.lengths[k]);
                let next = cur + len;
                if target < next {
                    let x = if line.rtl {
                        line.rect[0] + line.positions[k] + line.widths[k]
                    } else {
                        line.rect[0] + line.positions[k]
                    };
                    return [x, line.rect[1], CARET_WIDTH, h];
                }
                cur = next;
            }
            return [line_trailing_x(line), line.rect[1], CARET_WIDTH, h];
        }
    }

    // Pass 2: `target` sits at the end of a line (typically end-of-document without trailing `\n`).
    if let Some(line) = lines.iter().rev().find(|l| l.range.end == target) {
        return [
            line_trailing_x(line),
            line.rect[1],
            CARET_WIDTH,
            line_height(line, fallback),
        ];
    }

    // Pass 3: out-of-window fallback clamps to the start of the first line or end of the last.
    if let Some(first) = lines.first()
        && target < first.range.start
    {
        return [
            line_leading_x(first),
            first.rect[1],
            CARET_WIDTH,
            line_height(first, fallback),
        ];
    }
    if let Some(last) = lines.last() {
        return [
            line_trailing_x(last),
            last.rect[1],
            CARET_WIDTH,
            line_height(last, fallback),
        ];
    }
    fallback
}

/// Computes visual selection rectangles for UTF-16 range `start_u16..end_u16`
/// (`UITextInput.selectionRectsForRange:`).
pub(crate) fn selection_rects_for_range(
    doc: &TextDoc,
    lines: &[FieldLine],
    start_u16: usize,
    end_u16: usize,
) -> Vec<SelectionRect> {
    if lines.is_empty() {
        return Vec::new();
    }
    let (s, e) = if start_u16 <= end_u16 {
        (start_u16, end_u16)
    } else {
        (end_u16, start_u16)
    };
    if s == e {
        return Vec::new();
    }
    let (Some(a), Some(b)) = (doc.field_byte(s), doc.field_byte_ceil(e)) else {
        return Vec::new();
    };
    if a >= b {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(lines.len().min(32));
    for line in lines {
        if let Some(rect) = line_selection_rect(line, a, b) {
            out.push(rect);
        }
    }

    if let Some(first) = out.first_mut() {
        first.contains_start = true;
    }
    if let Some(last) = out.last_mut() {
        last.contains_end = true;
    }
    out
}

fn line_selection_rect(line: &FieldLine, a: usize, b: usize) -> Option<SelectionRect> {
    let lo = a.max(line.range.start);
    let hi = b.min(line.range.end);
    if lo >= hi {
        return None;
    }
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut cur = line.range.start;
    for k in 0..line.lengths.len() {
        if cur >= hi {
            break;
        }
        let next = cur + usize::from(line.lengths[k]);
        if next > lo {
            let left = line.rect[0] + line.positions[k];
            let right = left + line.widths[k].max(0.0);
            min_x = min_x.min(left);
            max_x = max_x.max(right);
        }
        cur = next;
    }
    if !min_x.is_finite() {
        min_x = line.rect[0];
        max_x = line.rect[0];
    }
    let w = (max_x - min_x).max(0.0);
    let w = if w <= 0.0 { EMPTY_LINE_SELECTION_WIDTH } else { w };
    let h = if line.rect[3].is_finite() && line.rect[3] > 0.0 {
        line.rect[3]
    } else {
        FALLBACK_CARET_HEIGHT
    };
    Some(SelectionRect {
        rect: [min_x, line.rect[1], w, h],
        contains_start: false,
        contains_end: false,
        rtl: line.rtl,
        is_vertical: false,
    })
}

/// Computes the first bounding rectangle for UTF-16 range `start_u16..end_u16`
/// (`UITextInput.firstRectForRange:`).
pub(crate) fn first_rect_for_range(
    doc: &TextDoc,
    lines: &[FieldLine],
    fallback: [f32; 4],
    start_u16: usize,
    end_u16: usize,
) -> [f32; 4] {
    let (s, e) = if start_u16 <= end_u16 {
        (start_u16, end_u16)
    } else {
        (end_u16, start_u16)
    };
    if s == e || lines.is_empty() {
        return caret_rect_for_position(doc, lines, fallback, s);
    }
    if let (Some(a), Some(b)) = (doc.field_byte(s), doc.field_byte_ceil(e))
        && a < b
        && let Some(first) = lines.iter().find_map(|line| line_selection_rect(line, a, b))
    {
        return first.rect;
    }
    caret_rect_for_position(doc, lines, fallback, s)
}

/// Picks the `FieldLine` closest to `point` (minimizing vertical distance first, then horizontal
/// distance to break ties across sibling BiDi runs on the same visual line).
fn closest_line(lines: &[FieldLine], point: (f32, f32)) -> Option<&FieldLine> {
    let (px, py) = point;
    let mut best: Option<(&FieldLine, f32, f32)> = None;
    for line in lines {
        let y0 = line.rect[1];
        let y1 = y0 + line.rect[3].max(1.0);
        let dy = if py < y0 {
            y0 - py
        } else if py > y1 {
            py - y1
        } else {
            0.0
        };
        let x0 = line.rect[0];
        let x1 = x0 + line.rect[2].max(0.0);
        let dx = if px < x0 {
            x0 - px
        } else if px > x1 {
            px - x1
        } else {
            0.0
        };
        let better = match best {
            None => true,
            Some((_, bdy, bdx)) => dy < bdy - 1e-4 || ((dy - bdy).abs() <= 1e-4 && dx < bdx),
        };
        if better {
            best = Some((line, dy, dx));
        }
    }
    best.map(|(line, _, _)| line)
}

/// Computes the closest UTF-16 position to `point` (`UITextInput.closestPositionToPoint:` and
/// `closestPositionToPoint:withinRange:`).
pub(crate) fn closest_position_to_point(
    doc: &TextDoc,
    lines: &[FieldLine],
    point: (f32, f32),
    clamp_range: Option<(usize, usize)>,
) -> usize {
    let clamp = |pos: usize| -> usize {
        let pos = pos.min(doc.utf16_len());
        match clamp_range {
            Some((a, b)) => pos.clamp(a.min(b), a.max(b)),
            None => pos,
        }
    };
    if doc.kind() != DocKind::PlainField
        || lines.is_empty()
        || !point.0.is_finite()
        || !point.1.is_finite()
    {
        return clamp(doc.selected_range_utf16().1);
    }

    let Some(line) = closest_line(lines, point) else {
        return clamp(doc.selected_range_utf16().1);
    };
    if line.lengths.is_empty() {
        return clamp(doc.offset_of_clamped(line.range.start).unwrap_or(0));
    }

    let px = point.0;
    let mut cur = line.range.start;
    let mut best_dist = f32::INFINITY;
    let mut best_byte = line.range.start;
    let mut saw_content_cluster = false;

    for k in 0..line.lengths.len() {
        let next = cur + usize::from(line.lengths[k]);
        let is_break = is_line_break_cluster(doc, cur, next);
        if is_break {
            cur = next;
            continue;
        }
        saw_content_cluster = true;
        let left = line.rect[0] + line.positions[k];
        let w = line.widths[k].max(0.0);
        let right = left + w;
        let dist = if px < left {
            left - px
        } else if px > right {
            px - right
        } else {
            0.0
        };
        if dist < best_dist {
            best_dist = dist;
            let mid = left + w * 0.5;
            best_byte = if line.rtl {
                if px > mid { cur } else { next }
            } else if px < mid {
                cur
            } else {
                next
            };
        }
        cur = next;
    }

    if !saw_content_cluster {
        best_byte = line.range.start;
    }
    clamp(doc.offset_of_clamped(best_byte).unwrap_or(0))
}

/// Computes the UTF-16 range of the character enclosing `point`
/// (`UITextInput.characterRangeAtPoint:`), or `None` when no character covers `point`.
pub(crate) fn character_range_at_point(
    doc: &TextDoc,
    lines: &[FieldLine],
    point: (f32, f32),
) -> Option<(usize, usize)> {
    if doc.kind() != DocKind::PlainField
        || lines.is_empty()
        || !point.0.is_finite()
        || !point.1.is_finite()
    {
        return None;
    }
    let (px, py) = point;
    for line in lines {
        let y0 = line.rect[1];
        let y1 = y0 + line.rect[3].max(1.0);
        if py < y0 || py > y1 {
            continue;
        }
        let mut cur = line.range.start;
        for k in 0..line.lengths.len() {
            let next = cur + usize::from(line.lengths[k]);
            if !is_line_break_cluster(doc, cur, next) {
                let left = line.rect[0] + line.positions[k];
                let right = left + line.widths[k].max(0.0);
                if px >= left && px <= right {
                    let u0 = doc.offset_of_clamped(cur)?;
                    let u1 = doc.offset_of_clamped(next)?;
                    return Some((u0, u1));
                }
            }
            cur = next;
        }
    }
    None
}

// ── UIKit `UITextSelectionRect` subclass (`RuneTextSelectionRect`) ──────────────────────────

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
    use std::ffi::CStr;
    use std::sync::OnceLock;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
    use objc2::{msg_send, sel};
    use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSArray, NSMutableArray};

    use super::SelectionRect;
    use crate::platform::ios::host::objc::rune_subclass;

    const RECT_IVAR: &CStr = c"_runeRect";
    const RTL_IVAR: &CStr = c"_runeRtl";
    const START_IVAR: &CStr = c"_runeContainsStart";
    const END_IVAR: &CStr = c"_runeContainsEnd";

    const NS_WRITING_DIRECTION_LEFT_TO_RIGHT: isize = 0;
    const NS_WRITING_DIRECTION_RIGHT_TO_LEFT: isize = 1;

    fn selection_rect_class() -> &'static AnyClass {
        static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
        rune_subclass(&CLASS, c"RuneTextSelectionRect", c"UITextSelectionRect", |builder| {
            builder.add_ivar::<CGRect>(RECT_IVAR);
            builder.add_ivar::<u8>(RTL_IVAR);
            builder.add_ivar::<u8>(START_IVAR);
            builder.add_ivar::<u8>(END_IVAR);
            // SAFETY: method signatures match `UITextSelectionRect` Objective-C ABI contracts.
            unsafe {
                builder.add_method(
                    sel!(rect),
                    sr_rect as extern "C" fn(*mut AnyObject, Sel) -> CGRect,
                );
                builder.add_method(
                    sel!(writingDirection),
                    sr_writing_direction as extern "C" fn(*mut AnyObject, Sel) -> isize,
                );
                builder.add_method(
                    sel!(containsStart),
                    sr_contains_start as extern "C" fn(*mut AnyObject, Sel) -> Bool,
                );
                builder.add_method(
                    sel!(containsEnd),
                    sr_contains_end as extern "C" fn(*mut AnyObject, Sel) -> Bool,
                );
                builder.add_method(
                    sel!(isVertical),
                    sr_is_vertical as extern "C" fn(*mut AnyObject, Sel) -> Bool,
                );
            }
        })
    }

    extern "C" fn sr_rect(this: *mut AnyObject, _cmd: Sel) -> CGRect {
        if this.is_null() {
            return CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize { width: 0.0, height: 0.0 },
            };
        }
        let cls = selection_rect_class();
        let Some(ivar) = cls.instance_variable(RECT_IVAR) else {
            return CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize { width: 0.0, height: 0.0 },
            };
        };
        // SAFETY: `this` is a live `RuneTextSelectionRect`.
        unsafe { *ivar.load::<CGRect>(&*this) }
    }

    extern "C" fn sr_writing_direction(this: *mut AnyObject, _cmd: Sel) -> isize {
        if this.is_null() {
            return NS_WRITING_DIRECTION_LEFT_TO_RIGHT;
        }
        let cls = selection_rect_class();
        let rtl = cls.instance_variable(RTL_IVAR).is_some_and(|ivar| {
            // SAFETY: `this` is a live `RuneTextSelectionRect` with a `u8` `_runeRtl` ivar.
            unsafe { *ivar.load::<u8>(&*this) != 0 }
        });
        if rtl {
            NS_WRITING_DIRECTION_RIGHT_TO_LEFT
        } else {
            NS_WRITING_DIRECTION_LEFT_TO_RIGHT
        }
    }

    extern "C" fn sr_contains_start(this: *mut AnyObject, _cmd: Sel) -> Bool {
        if this.is_null() {
            return Bool::NO;
        }
        let cls = selection_rect_class();
        let flag = cls.instance_variable(START_IVAR).is_some_and(|ivar| {
            // SAFETY: `this` is a live `RuneTextSelectionRect` with a `u8` `_runeContainsStart` ivar.
            unsafe { *ivar.load::<u8>(&*this) != 0 }
        });
        Bool::new(flag)
    }

    extern "C" fn sr_contains_end(this: *mut AnyObject, _cmd: Sel) -> Bool {
        if this.is_null() {
            return Bool::NO;
        }
        let cls = selection_rect_class();
        let flag = cls.instance_variable(END_IVAR).is_some_and(|ivar| {
            // SAFETY: `this` is a live `RuneTextSelectionRect` with a `u8` `_runeContainsEnd` ivar.
            unsafe { *ivar.load::<u8>(&*this) != 0 }
        });
        Bool::new(flag)
    }

    extern "C" fn sr_is_vertical(_this: *mut AnyObject, _cmd: Sel) -> Bool {
        Bool::NO
    }

    /// Builds an autoreleased `NSArray<UITextSelectionRect *>` for UIKit.
    ///
    /// # Safety
    /// Must be called on the UIKit main thread inside an Objective-C autorelease pool.
    pub(in crate::platform::ios::text) unsafe fn make_selection_rects_array(
        rects: &[SelectionRect],
    ) -> *mut AnyObject {
        if rects.is_empty() {
            let empty = NSArray::<AnyObject>::array();
            return Retained::autorelease_return(Retained::into_super(Retained::into_super(empty)));
        }
        let arr = NSMutableArray::<AnyObject>::arrayWithCapacity(rects.len());
        let cls = selection_rect_class();
        for sr in rects {
            // SAFETY: `RuneTextSelectionRect` inherits `NSObject`'s `+new` returning a +1 instance.
            let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
            // SAFETY: `+new` returns null or a freshly allocated +1 retained object.
            let Some(obj) = (unsafe { Retained::from_raw(raw) }) else {
                continue;
            };
            let ptr = Retained::as_ptr(&obj).cast_mut();
            let cg = CGRect {
                origin: CGPoint {
                    x: sr.rect[0] as CGFloat,
                    y: sr.rect[1] as CGFloat,
                },
                size: CGSize {
                    width: sr.rect[2] as CGFloat,
                    height: sr.rect[3] as CGFloat,
                },
            };
            if let Some(ivar) = cls.instance_variable(RECT_IVAR) {
                // SAFETY: `ptr` is the exclusively owned fresh `RuneTextSelectionRect` instance.
                unsafe { *ivar.load_mut::<CGRect>(&mut *ptr) = cg };
            }
            if let Some(ivar) = cls.instance_variable(RTL_IVAR) {
                // SAFETY: `ptr` is the exclusively owned fresh `RuneTextSelectionRect` instance.
                unsafe { *ivar.load_mut::<u8>(&mut *ptr) = u8::from(sr.rtl) };
            }
            if let Some(ivar) = cls.instance_variable(START_IVAR) {
                // SAFETY: `ptr` is the exclusively owned fresh `RuneTextSelectionRect` instance.
                unsafe { *ivar.load_mut::<u8>(&mut *ptr) = u8::from(sr.contains_start) };
            }
            if let Some(ivar) = cls.instance_variable(END_IVAR) {
                // SAFETY: `ptr` is the exclusively owned fresh `RuneTextSelectionRect` instance.
                unsafe { *ivar.load_mut::<u8>(&mut *ptr) = u8::from(sr.contains_end) };
            }
            arr.addObject(&obj);
        }
        Retained::autorelease_return(Retained::into_super(Retained::into_super(
            Retained::into_super(arr),
        )))
    }
}

#[cfg(target_os = "ios")]
pub(super) use uikit::make_selection_rects_array;
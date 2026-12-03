//! `UITextInput` position/range navigation, comparison, layout direction, caret/selection
//! geometry, point hit-testing, and floating-cursor methods for `RuneTextInput`.

#![allow(unsafe_code)]

use std::ptr;

use objc2::runtime::{AnyObject, ClassBuilder, Sel};
use objc2::sel;
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};

use crate::platform::ios::text::geometry;
use crate::platform::ios::view::{
    handle_floating_cursor_begin, handle_floating_cursor_end, handle_floating_cursor_update,
    query_text_session,
};

use super::positions::{read_position_for, read_range_for, return_position, return_range};
use super::with_bridge;

// UIKit `UITextLayoutDirection` raw values.
const UI_TEXT_LAYOUT_DIRECTION_RIGHT: isize = 2;
const UI_TEXT_LAYOUT_DIRECTION_LEFT: isize = 3;
const UI_TEXT_LAYOUT_DIRECTION_UP: isize = 4;
const UI_TEXT_LAYOUT_DIRECTION_DOWN: isize = 5;

// Foundation `NSComparisonResult` raw values.
const NS_ORDERED_ASCENDING: isize = -1;
const NS_ORDERED_SAME: isize = 0;
const NS_ORDERED_DESCENDING: isize = 1;

// UIKit `NSWritingDirectionLeftToRight`.
const NS_WRITING_DIRECTION_LEFT_TO_RIGHT: isize = 0;

/// Registers `UITextInput` position, comparison, layout, geometry, and floating-cursor methods on
/// `RuneTextInput`.
pub(super) unsafe fn register_methods(builder: &mut ClassBuilder) {
    // SAFETY: all method encodings and signatures match UIKit's `UITextInput` ABI contract.
    unsafe {
        builder.add_method(
            sel!(beginningOfDocument),
            ti_beginning_of_document as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(endOfDocument),
            ti_end_of_document as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(textRangeFromPosition:toPosition:),
            ti_text_range_from_to
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(positionFromPosition:offset:),
            ti_position_from_offset
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(positionFromPosition:inDirection:offset:),
            ti_position_from_direction
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize, isize) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(comparePosition:toPosition:),
            ti_compare_position
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> isize,
        );
        builder.add_method(
            sel!(offsetFromPosition:toPosition:),
            ti_offset_from_to
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> isize,
        );
        builder.add_method(
            sel!(positionWithinRange:farthestInDirection:),
            ti_position_within_range_farthest
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(characterRangeByExtendingPosition:inDirection:),
            ti_character_range_by_extending
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(baseWritingDirectionForPosition:inDirection:),
            ti_base_writing_direction
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> isize,
        );
        builder.add_method(
            sel!(setBaseWritingDirection:forRange:),
            ti_set_base_writing_direction as extern "C" fn(*mut AnyObject, Sel, isize, *mut AnyObject),
        );
        builder.add_method(
            sel!(firstRectForRange:),
            ti_first_rect_for_range as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> CGRect,
        );
        builder.add_method(
            sel!(caretRectForPosition:),
            ti_caret_rect_for_position as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> CGRect,
        );
        builder.add_method(
            sel!(selectionRectsForRange:),
            ti_selection_rects_for_range
                as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(closestPositionToPoint:),
            ti_closest_position_to_point as extern "C" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(closestPositionToPoint:withinRange:),
            ti_closest_position_to_point_in_range
                as extern "C" fn(*mut AnyObject, Sel, CGPoint, *mut AnyObject) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(characterRangeAtPoint:),
            ti_character_range_at_point as extern "C" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject,
        );
        builder.add_method(
            sel!(beginFloatingCursorAtPoint:),
            ti_begin_floating_cursor as extern "C" fn(*mut AnyObject, Sel, CGPoint),
        );
        builder.add_method(
            sel!(updateFloatingCursorAtPoint:),
            ti_update_floating_cursor as extern "C" fn(*mut AnyObject, Sel, CGPoint),
        );
        builder.add_method(
            sel!(endFloatingCursor),
            ti_end_floating_cursor as extern "C" fn(*mut AnyObject, Sel),
        );
    }
}

extern "C" fn ti_beginning_of_document(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    let Some((_view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    unsafe { return_position(sid, 0) }
}

extern "C" fn ti_end_of_document(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let len = unsafe { query_text_session(&view, sid, |s| s.doc.utf16_len()) }.unwrap_or(0);
    unsafe { return_position(sid, len) }
}

extern "C" fn ti_text_range_from_to(
    this: *mut AnyObject,
    _cmd: Sel,
    from: *mut AnyObject,
    to: *mut AnyObject,
) -> *mut AnyObject {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let (Some(a), Some(b)) = (
        unsafe { read_position_for(from, sid) },
        unsafe { read_position_for(to, sid) },
    ) else {
        return ptr::null_mut();
    };
    let len = unsafe { query_text_session(&view, sid, |s| s.doc.utf16_len()) }.unwrap_or(0);
    unsafe { return_range(sid, a.min(len), b.min(len)) }
}

extern "C" fn ti_position_from_offset(
    this: *mut AnyObject,
    _cmd: Sel,
    position: *mut AnyObject,
    offset: isize,
) -> *mut AnyObject {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let Some(pos) = (unsafe { read_position_for(position, sid) }) else {
        return ptr::null_mut();
    };
    let Some(next) = (unsafe {
        query_text_session(&view, sid, |s| s.doc.position_from_offset(pos, offset)).flatten()
    }) else {
        return ptr::null_mut();
    };
    unsafe { return_position(sid, next) }
}

extern "C" fn ti_position_from_direction(
    this: *mut AnyObject,
    cmd: Sel,
    position: *mut AnyObject,
    direction: isize,
    offset: isize,
) -> *mut AnyObject {
    let signed = match direction {
        UI_TEXT_LAYOUT_DIRECTION_LEFT | UI_TEXT_LAYOUT_DIRECTION_UP => offset.saturating_neg(),
        UI_TEXT_LAYOUT_DIRECTION_RIGHT | UI_TEXT_LAYOUT_DIRECTION_DOWN => offset,
        _ => return ptr::null_mut(),
    };
    ti_position_from_offset(this, cmd, position, signed)
}

extern "C" fn ti_compare_position(
    this: *mut AnyObject,
    _cmd: Sel,
    first: *mut AnyObject,
    second: *mut AnyObject,
) -> isize {
    let Some(sid) =
        (unsafe { with_bridge(this, |b| (!b.retired.get()).then_some(b.session_id)).flatten() })
    else {
        return NS_ORDERED_SAME;
    };
    let (Some(a), Some(b)) = (
        unsafe { read_position_for(first, sid) },
        unsafe { read_position_for(second, sid) },
    ) else {
        return NS_ORDERED_SAME;
    };
    match a.cmp(&b) {
        std::cmp::Ordering::Less => NS_ORDERED_ASCENDING,
        std::cmp::Ordering::Equal => NS_ORDERED_SAME,
        std::cmp::Ordering::Greater => NS_ORDERED_DESCENDING,
    }
}

extern "C" fn ti_offset_from_to(
    this: *mut AnyObject,
    _cmd: Sel,
    from: *mut AnyObject,
    to: *mut AnyObject,
) -> isize {
    let Some(sid) =
        (unsafe { with_bridge(this, |b| (!b.retired.get()).then_some(b.session_id)).flatten() })
    else {
        return 0;
    };
    let (Some(a), Some(b)) = (
        unsafe { read_position_for(from, sid) },
        unsafe { read_position_for(to, sid) },
    ) else {
        return 0;
    };
    (b as isize).saturating_sub(a as isize)
}

extern "C" fn ti_position_within_range_farthest(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
    direction: isize,
) -> *mut AnyObject {
    let Some(sid) =
        (unsafe { with_bridge(this, |b| (!b.retired.get()).then_some(b.session_id)).flatten() })
    else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return ptr::null_mut();
    };
    let pos = match direction {
        UI_TEXT_LAYOUT_DIRECTION_LEFT | UI_TEXT_LAYOUT_DIRECTION_UP => start,
        _ => end,
    };
    unsafe { return_position(sid, pos) }
}

extern "C" fn ti_character_range_by_extending(
    this: *mut AnyObject,
    _cmd: Sel,
    position: *mut AnyObject,
    direction: isize,
) -> *mut AnyObject {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let Some(pos) = (unsafe { read_position_for(position, sid) }) else {
        return ptr::null_mut();
    };
    let len = unsafe { query_text_session(&view, sid, |s| s.doc.utf16_len()) }.unwrap_or(0);
    let pos = pos.min(len);
    let (start, end) = match direction {
        UI_TEXT_LAYOUT_DIRECTION_LEFT | UI_TEXT_LAYOUT_DIRECTION_UP => (0, pos),
        _ => (pos, len),
    };
    unsafe { return_range(sid, start, end) }
}

extern "C" fn ti_base_writing_direction(
    _this: *mut AnyObject,
    _cmd: Sel,
    _position: *mut AnyObject,
    _direction: isize,
) -> isize {
    NS_WRITING_DIRECTION_LEFT_TO_RIGHT
}

extern "C" fn ti_set_base_writing_direction(
    _this: *mut AnyObject,
    _cmd: Sel,
    _writing_direction: isize,
    _range: *mut AnyObject,
) {
}

fn to_cg_rect(rect: [f32; 4]) -> CGRect {
    let r = geometry::sanitize_caret_rect(rect);
    CGRect {
        origin: CGPoint {
            x: r[0] as CGFloat,
            y: r[1] as CGFloat,
        },
        size: CGSize {
            width: r[2] as CGFloat,
            height: r[3] as CGFloat,
        },
    }
}

extern "C" fn ti_first_rect_for_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
) -> CGRect {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return to_cg_rect([0.0; 4]);
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return to_cg_rect([0.0; 4]);
    };
    let rect = unsafe {
        query_text_session(&view, sid, |s| {
            geometry::first_rect_for_range(&s.doc, &s.lines, s.caret_rect, start, end)
        })
    }
    .unwrap_or([0.0; 4]);
    to_cg_rect(rect)
}

extern "C" fn ti_caret_rect_for_position(
    this: *mut AnyObject,
    _cmd: Sel,
    position: *mut AnyObject,
) -> CGRect {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return to_cg_rect([0.0; 4]);
    };
    let Some(pos) = (unsafe { read_position_for(position, sid) }) else {
        return to_cg_rect([0.0; 4]);
    };
    let rect = unsafe {
        query_text_session(&view, sid, |s| {
            geometry::caret_rect_for_position(&s.doc, &s.lines, s.caret_rect, pos)
        })
    }
    .unwrap_or([0.0; 4]);
    to_cg_rect(rect)
}

extern "C" fn ti_selection_rects_for_range(
    this: *mut AnyObject,
    _cmd: Sel,
    range: *mut AnyObject,
) -> *mut AnyObject {
    let rects = (|| {
        let (view, sid) =
            unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() }?;
        let (start, end) = unsafe { read_range_for(range, sid) }?;
        unsafe {
            query_text_session(&view, sid, |s| {
                geometry::selection_rects_for_range(&s.doc, &s.lines, start, end)
            })
        }
    })()
    .unwrap_or_default();
    // SAFETY: main-thread autoreleased `NSArray<RuneTextSelectionRect *>`.
    unsafe { geometry::make_selection_rects_array(&rects) }
}

extern "C" fn ti_closest_position_to_point(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
) -> *mut AnyObject {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let pos = unsafe {
        query_text_session(&view, sid, |s| {
            geometry::closest_position_to_point(
                &s.doc,
                &s.lines,
                (point.x as f32, point.y as f32),
                None,
            )
        })
    }
    .unwrap_or(0);
    unsafe { return_position(sid, pos) }
}

extern "C" fn ti_closest_position_to_point_in_range(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
    range: *mut AnyObject,
) -> *mut AnyObject {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe { read_range_for(range, sid) }) else {
        return ptr::null_mut();
    };
    let pos = unsafe {
        query_text_session(&view, sid, |s| {
            geometry::closest_position_to_point(
                &s.doc,
                &s.lines,
                (point.x as f32, point.y as f32),
                Some((start, end)),
            )
        })
    }
    .unwrap_or(start);
    unsafe { return_position(sid, pos) }
}

extern "C" fn ti_character_range_at_point(
    this: *mut AnyObject,
    _cmd: Sel,
    point: CGPoint,
) -> *mut AnyObject {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return ptr::null_mut();
    };
    let Some((start, end)) = (unsafe {
        query_text_session(&view, sid, |s| {
            geometry::character_range_at_point(&s.doc, &s.lines, (point.x as f32, point.y as f32))
        })
        .flatten()
    }) else {
        return ptr::null_mut();
    };
    unsafe { return_range(sid, start, end) }
}

extern "C" fn ti_begin_floating_cursor(this: *mut AnyObject, _cmd: Sel, point: CGPoint) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    unsafe { handle_floating_cursor_begin(&view, sid, (point.x as f32, point.y as f32)) };
}

extern "C" fn ti_update_floating_cursor(this: *mut AnyObject, _cmd: Sel, point: CGPoint) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    unsafe { handle_floating_cursor_update(&view, sid, (point.x as f32, point.y as f32)) };
}

extern "C" fn ti_end_floating_cursor(this: *mut AnyObject, _cmd: Sel) {
    let Some((view, sid)) =
        (unsafe { with_bridge(this, |b| Some((b.upgrade_live()?, b.session_id))).flatten() })
    else {
        return;
    };
    unsafe { handle_floating_cursor_end(&view, sid) };
}

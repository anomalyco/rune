//! Unit tests for macOS cursor-rect insets and immediate `NSCursor::set` gating.

use std::collections::VecDeque;

use rune_objc::app_kit::NSWindowStyleMask;
use rune_objc::{NSPoint, NSRect, NSSize};

use super::cursor::{set_pending_view_in, should_set_cursor_immediately};
use super::drag::{FallbackDrag, FallbackDragAction, step_fallback_drag};
use super::gestures::{
    CursorRectKind, MACOS_RESIZE_EDGE_INSET, cursor_rect_action, cursor_rect_inset_flags,
};

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

#[test]
fn immediate_cursor_set_checks_all_window_and_hit_guards() {
    let active = Some((4.0, 4.0, 792.0, 592.0));
    let inside = (120.0, 240.0);

    assert!(should_set_cursor_immediately(true, false, true, inside, active, true, true));
    assert!(!should_set_cursor_immediately(false, false, true, inside, active, true, true));
    assert!(!should_set_cursor_immediately(true, true, true, inside, active, true, true));
    assert!(!should_set_cursor_immediately(true, false, false, inside, active, true, true));
    assert!(!should_set_cursor_immediately(true, false, true, inside, None, true, true));
    // Blocked when a non-key floating panel or always-on-top window covers the pointer.
    assert!(!should_set_cursor_immediately(true, false, true, inside, active, false, true));
    assert!(!should_set_cursor_immediately(true, false, true, inside, active, true, false));
}

#[test]
fn immediate_cursor_set_excludes_four_pt_resize_insets_and_far_edges() {
    let Some((CursorRectKind::Custom, active)) =
        cursor_rect_action(true, rect(0.0, 0.0, 800.0, 600.0), true, true)
    else {
        panic!("expected inset custom cursor rect");
    };
    let r = Some((active.origin.x, active.origin.y, active.size.width, active.size.height));
    let inset = MACOS_RESIZE_EDGE_INSET;
    let right = inset + active.size.width;
    let bottom = inset + active.size.height;

    assert!(should_set_cursor_immediately(true, false, true, (inset, inset), r, true, true));
    assert!(should_set_cursor_immediately(
        true,
        false,
        true,
        (right - 0.001, bottom - 0.001),
        r,
        true,
        true,
    ));

    // Left, right, top, and bottom 4 pt resize zones plus exact exclusive far edges.
    for pt in [
        (0.0, 300.0),
        (inset - 0.001, 300.0),
        (right, 300.0),
        (799.5, 300.0),
        (400.0, 0.0),
        (400.0, inset - 0.001),
        (400.0, bottom),
        (400.0, 599.5),
        (-1.0, 300.0),
        (800.0, 300.0),
    ] {
        assert!(
            !should_set_cursor_immediately(true, false, true, pt, r, true, true),
            "expected {pt:?} to be excluded from {r:?}",
        );
    }

    let shifted = Some((10.0, 20.0, 100.0, 50.0));
    assert!(should_set_cursor_immediately(true, false, true, (10.0, 20.0), shifted, true, true));
    assert!(!should_set_cursor_immediately(true, false, true, (9.999, 20.0), shifted, true, true));
    assert!(!should_set_cursor_immediately(true, false, true, (110.0, 20.0), shifted, true, true));
    assert!(!should_set_cursor_immediately(true, false, true, (10.0, 70.0), shifted, true, true));
}

#[test]
fn immediate_cursor_set_rejects_empty_and_non_finite_coordinates() {
    let active = Some((4.0, 4.0, 100.0, 100.0));
    for pt in [
        (f64::NAN, 10.0),
        (10.0, f64::NAN),
        (f64::INFINITY, 10.0),
        (10.0, f64::NEG_INFINITY),
    ] {
        assert!(!should_set_cursor_immediately(true, false, true, pt, active, true, true));
    }

    for bad_rect in [
        (0.0, 0.0, 0.0, 10.0),
        (0.0, 0.0, 10.0, 0.0),
        (0.0, 0.0, -5.0, 10.0),
        (0.0, 0.0, 10.0, -5.0),
        (f64::NAN, 0.0, 100.0, 100.0),
        (0.0, f64::NAN, 100.0, 100.0),
        (0.0, 0.0, f64::NAN, 100.0),
        (0.0, 0.0, 100.0, f64::INFINITY),
    ] {
        assert!(!should_set_cursor_immediately(
            true,
            false,
            true,
            (5.0, 5.0),
            Some(bad_rect),
            true,
            true,
        ));
    }
}

#[test]
fn visible_cursor_rect_insets_all_visible_cursors_and_drops_collapsed_bounds() {
    assert_eq!(
        cursor_rect_action(true, rect(10.0, 20.0, 200.0, 100.0), true, true),
        Some((CursorRectKind::Custom, rect(14.0, 24.0, 192.0, 92.0))),
    );
    assert_eq!(
        cursor_rect_action(true, rect(0.0, 0.0, 800.0, 600.0), false, true),
        Some((CursorRectKind::Custom, rect(0.0, 0.0, 800.0, 600.0))),
    );
    for collapsed in [
        (rect(0.0, 0.0, 0.0, 0.0), true),
        (rect(0.0, 0.0, 8.0, 8.0), true),
        (rect(0.0, 0.0, 100.0, 8.0), true),
        (rect(0.0, 0.0, 100.0, 4.0), false),
        (rect(0.0, 0.0, f64::NAN, 100.0), true),
        (rect(0.0, 0.0, 100.0, f64::INFINITY), true),
    ] {
        assert_eq!(cursor_rect_action(true, collapsed.0, true, collapsed.1), None);
    }

    assert_eq!(
        cursor_rect_inset_flags(NSWindowStyleMask::Borderless | NSWindowStyleMask::Resizable),
        (false, false),
    );
    assert_eq!(
        cursor_rect_inset_flags(NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView),
        (false, false),
    );
}

#[test]
fn pending_cursor_view_list_deduplicates_removes_and_bounds_capacity() {
    let mut list = VecDeque::new();
    set_pending_view_in(&mut list, 10, true);
    set_pending_view_in(&mut list, 10, true);
    set_pending_view_in(&mut list, 20, true);
    assert_eq!(list.iter().copied().collect::<Vec<_>>(), vec![10, 20]);

    set_pending_view_in(&mut list, 10, false);
    assert_eq!(list.iter().copied().collect::<Vec<_>>(), vec![20]);
    set_pending_view_in(&mut list, 99, false);
    assert_eq!(list.iter().copied().collect::<Vec<_>>(), vec![20]);

    list.clear();
    for i in 0..80 {
        set_pending_view_in(&mut list, i, true);
    }
    assert_eq!(list.len(), 64);
    assert!(!list.contains(&0));
    assert!(list.contains(&79));
}

#[test]
fn fallback_window_drag_takes_over_only_when_native_drag_stays_stationary() {
    let start = FallbackDrag::AwaitingNative {
        view_addr: 1,
        start_mouse: (800.0, 900.0),
        start_origin: (100.0, 200.0),
        drags: 0,
    };

    // Events for another view are ignored without changing state.
    let (s, act) = step_fallback_drag(start, 2, (800.0, 700.0), (100.0, 200.0));
    assert_eq!((s, act), (start, FallbackDragAction::Ignore));

    // First two drag events are consumed while giving WindowServer a chance to start moving.
    let (s, act) = step_fallback_drag(start, 1, (800.0, 880.0), (100.0, 200.0));
    assert_eq!(act, FallbackDragAction::Consume);
    let (s, act) = step_fallback_drag(s, 1, (800.0, 850.0), (100.0, 200.0));
    assert_eq!(act, FallbackDragAction::Consume);

    // Third drag past the 3 pt slop with an unchanged origin takes over manually.
    let (s, act) = step_fallback_drag(s, 1, (820.0, 750.0), (100.0, 200.0));
    assert_eq!(act, FallbackDragAction::MoveTo(120.0, 50.0));

    // Subsequent drags keep following the pointer delta from the initial press.
    let (s, act) = step_fallback_drag(s, 1, (830.0, 740.0), (120.0, 50.0));
    assert_eq!(act, FallbackDragAction::MoveTo(130.0, 40.0));

    // If WindowServer begins moving the window late, yield immediately.
    let (s, act) = step_fallback_drag(s, 1, (840.0, 730.0), (160.0, 10.0));
    assert_eq!(s, FallbackDrag::NativeOwned { view_addr: 1 });
    assert_eq!(act, FallbackDragAction::Consume);

    // When WindowServer moves the window while awaiting native, never enter manual mode.
    let (s, act) = step_fallback_drag(start, 1, (800.0, 890.0), (100.0, 190.0));
    assert_eq!(s, FallbackDrag::NativeOwned { view_addr: 1 });
    assert_eq!(act, FallbackDragAction::Consume);

    // Small jitter inside the 3 pt slop stays in AwaitingNative even after 3 events.
    let mut jitter = start;
    for _ in 0..4 {
        let (next, act) = step_fallback_drag(jitter, 1, (801.0, 899.0), (100.0, 200.0));
        assert_eq!(act, FallbackDragAction::Consume);
        jitter = next;
    }
    assert!(matches!(jitter, FallbackDrag::AwaitingNative { .. }));
}

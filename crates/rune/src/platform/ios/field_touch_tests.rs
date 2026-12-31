//! Host-runnable tests for `platform::ios::field_touch`: handle hit-testing (44 pt HIG targets,
//! overlap tie-breaking, hidden/caret suppression), drag-handle + loupe state machine, spacebar
//! floating cursor, and end-to-end `Runtime` integration with `host.text_menus = true`.

use crate::runtime::selection::touch_ui::{
    Handle, HandleAnchor, TouchSelectionKind, TouchSelectionSnapshot,
};
use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, TouchPhase, col, text, text_input};

use super::edit_menu::{EditMenuNode, EditMenuPlan};
use super::field_touch::{
    CARET_DRAG_SLOP_PT, CARET_TAP_MAX_SECS, EMPTY_FIELD_TAP_SLOP_PT, FieldTouchEffect,
    FieldTouchEvent, FieldTouchPhase, FieldTouchState, HANDLE_DRAG_SLOP_PT, HANDLE_HIT_RADIUS_PT,
    hit_test_caret, hit_test_handle, step_field_touch,
};

fn began(id: u64, x: f32, y: f32, time_secs: f64) -> FieldTouchEvent {
    FieldTouchEvent::TouchBegan {
        id,
        x,
        y,
        time_secs,
        menu_visible: false,
        allow_caret_tap: true,
    }
}

fn ended(id: u64, x: f32, y: f32, time_secs: f64) -> FieldTouchEvent {
    FieldTouchEvent::TouchEnded {
        id,
        x,
        y,
        time_secs,
        max_tap_secs: CARET_TAP_MAX_SECS,
    }
}

fn sync(snapshot: Option<TouchSelectionSnapshot>, focus_gen: u64) -> FieldTouchEvent {
    FieldTouchEvent::Sync {
        snapshot,
        focus_gen,
        menu_opened: false,
    }
}

fn caret_snapshot(x: f32, can_select_all: bool, rev: u64) -> TouchSelectionSnapshot {
    TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldCaret,
        end: None,
        can_copy: false,
        can_select_all,
        ..range_snapshot(x, x, rev)
    }
}

fn range_snapshot(start_x: f32, end_x: f32, rev: u64) -> TouchSelectionSnapshot {
    TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldRange,
        start: HandleAnchor {
            x: start_x,
            top: 40.0,
            bottom: 60.0,
            visible: true,
        },
        end: Some(HandleAnchor {
            x: end_x,
            top: 40.0,
            bottom: 60.0,
            visible: true,
        }),
        content_rect: [start_x, 40.0, end_x, 60.0],
        editable: true,
        can_copy: true,
        can_select_all: true,
        revision: rev,
    }
}

#[test]
fn handle_hit_test_respects_44pt_radius_tie_breaks_and_skips_collapsed_caret() {
    let snap = range_snapshot(50.0, 150.0, 1);

    // Direct hits on start lollipop (above top) and end lollipop (below bottom).
    assert_eq!(hit_test_handle(&snap, 50.0, 35.0), Some(Handle::Start));
    assert_eq!(hit_test_handle(&snap, 150.0, 65.0), Some(Handle::End));
    // Edge of 22 pt radius still hits; 24 pt outside misses.
    assert_eq!(hit_test_handle(&snap, 50.0 - HANDLE_HIT_RADIUS_PT + 1.0, 50.0), Some(Handle::Start));
    assert_eq!(hit_test_handle(&snap, 50.0 - HANDLE_HIT_RADIUS_PT - 2.0, 50.0), None);
    // NaN coordinates are rejected.
    assert_eq!(hit_test_handle(&snap, f32::NAN, 50.0), None);

    // Narrow selection where both hit zones overlap picks the closer handle.
    let narrow = range_snapshot(100.0, 112.0, 1);
    assert_eq!(hit_test_handle(&narrow, 102.0, 50.0), Some(Handle::Start));
    assert_eq!(hit_test_handle(&narrow, 110.0, 50.0), Some(Handle::End));

    // Hidden start handle cannot be grabbed.
    let mut hidden_start = range_snapshot(50.0, 150.0, 1);
    hidden_start.start.visible = false;
    assert_eq!(hit_test_handle(&hidden_start, 50.0, 50.0), None);
    assert_eq!(hit_test_handle(&hidden_start, 150.0, 50.0), Some(Handle::End));

    // Collapsed FieldCaret returns None so normal tap/double-tap/long-press reaches Rune.
    let caret = TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldCaret,
        end: None,
        ..snap
    };
    assert_eq!(hit_test_handle(&caret, 50.0, 50.0), None);
}

#[test]
fn dragging_collapsed_caret_waits_for_slop_moves_caret_and_reopens_menu() {
    let caret = TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldCaret,
        end: None,
        ..range_snapshot(50.0, 50.0, 1)
    };
    assert!(hit_test_caret(&caret, 50.0, 50.0));
    assert!(hit_test_caret(&caret, 50.0 + HANDLE_HIT_RADIUS_PT - 1.0, 50.0));
    assert!(!hit_test_caret(&caret, 50.0 + HANDLE_HIT_RADIUS_PT + 2.0, 50.0));
    assert!(!hit_test_caret(&caret, f32::NAN, 50.0));

    let mut state = FieldTouchState::default();
    let _ = step_field_touch(&mut state, sync(Some(caret), 1));

    // A tap inside the caret target stays unclaimed so normal tap/double-tap reaches Rune.
    let effs = step_field_touch(&mut state, began(1, 52.0, 50.0, 1.0));
    assert!(effs.is_empty());
    assert!(!state.claims_touch(1));
    assert!(!state.is_manipulating());
    let effs = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 1, x: 52.0 + CARET_DRAG_SLOP_PT * 0.5, y: 50.0 });
    assert!(effs.is_empty());
    assert!(!state.claims_touch(1));
    let _ = step_field_touch(&mut state, ended(1, 53.0, 50.0, 1.05));
    assert!(matches!(state.phase, FieldTouchPhase::AwaitingCaretTapSync(_)));
    assert!(!state.is_manipulating());
    let _ = step_field_touch(&mut state, sync(Some(caret), 1));
    assert_eq!(state.phase, FieldTouchPhase::Idle);

    // Moving past slop claims the touch, hides the menu, moves the caret, and tracks the loupe.
    let _ = step_field_touch(&mut state, began(2, 50.0, 50.0, 2.0));
    let effs: Vec<_> = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 2, x: 80.0, y: 50.0 }).into_iter().collect();
    assert!(state.claims_touch(2));
    assert!(state.is_manipulating());
    assert_eq!(state.loupe_point(), Some((80.0, 50.0)));
    assert!(effs.contains(&FieldTouchEffect::HideEditMenu));
    assert!(effs.contains(&FieldTouchEffect::MoveFloatingCursor { target: (80.0, 50.0) }));

    let effs: Vec<_> = step_field_touch(&mut state, ended(2, 96.0, 50.0, 2.2)).into_iter().collect();
    assert!(!state.claims_touch(2));
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(effs.contains(&FieldTouchEffect::MoveFloatingCursor { target: (96.0, 50.0) }));
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Losing the collapsed caret (e.g. word selection) clears PendingCaret cleanly and defers
    // RequestEditMenu until the finger lifts (long-press menus arrive directly via `menu_opened`).
    let _ = step_field_touch(&mut state, began(3, 50.0, 50.0, 3.0));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(40.0, 90.0, 2)), 1)).into_iter().collect();
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));
    let _ = step_field_touch(&mut state, ended(3, 50.0, 50.0, 3.05));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(40.0, 90.0, 2)), 1)).into_iter().collect();
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));
}

#[test]
fn tapping_focused_caret_toggles_edit_menu_and_ignores_non_taps() {
    let mut state = FieldTouchState::default();

    // First tap while unfocused has no caret snapshot and must not open the edit menu.
    let _ = step_field_touch(&mut state, began(1, 50.0, 50.0, 0.0));
    let _ = step_field_touch(&mut state, ended(1, 50.0, 50.0, 0.08));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(50.0, true, 1)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Short tap on the focused caret requests the edit menu once Sync confirms the field tap.
    let _ = step_field_touch(&mut state, began(2, 54.0, 50.0, 1.0));
    let _ = step_field_touch(&mut state, ended(2, 54.0, 50.0, 1.08));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(50.0, true, 2)), 1))
        .into_iter()
        .collect();
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Tapping again while the menu was visible at touch-down toggles it closed, even when an
    // intermediate frame ran between touch-down and touch-up.
    let _ = step_field_touch(
        &mut state,
        FieldTouchEvent::TouchBegan {
            id: 3,
            x: 50.0,
            y: 50.0,
            time_secs: 2.0,
            menu_visible: true,
            allow_caret_tap: true,
        },
    );
    let _ = step_field_touch(&mut state, sync(Some(caret_snapshot(50.0, true, 2)), 1));
    let _ = step_field_touch(&mut state, ended(3, 50.0, 50.0, 2.08));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(50.0, true, 3)), 1))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::HideEditMenu));
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Tapping far from the caret in a non-empty field moves the caret without opening the menu.
    let _ = step_field_touch(&mut state, began(4, 200.0, 50.0, 3.0));
    let _ = step_field_touch(&mut state, ended(4, 200.0, 50.0, 3.08));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(200.0, true, 4)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Holding at or past max_tap_secs is not a short tap.
    let _ = step_field_touch(&mut state, began(5, 200.0, 50.0, 4.0));
    let _ = step_field_touch(&mut state, ended(5, 200.0, 50.0, 4.0 + CARET_TAP_MAX_SECS));
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(200.0, true, 5)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // A menu opened mid-hold (e.g. long-press) cancels the pending caret tap cleanly.
    let _ = step_field_touch(&mut state, began(6, 200.0, 50.0, 5.0));
    let _ = step_field_touch(
        &mut state,
        FieldTouchEvent::Sync {
            snapshot: Some(caret_snapshot(200.0, true, 6)),
            focus_gen: 1,
            menu_opened: true,
        },
    );
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    let _ = step_field_touch(&mut state, ended(6, 200.0, 50.0, 5.2));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(200.0, true, 7)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Unchanged revision (tap hit a button/overlay, not the field) or changed focus_gen (tap
    // focused a different field) does not open the menu.
    let _ = step_field_touch(&mut state, began(7, 200.0, 50.0, 6.0));
    let _ = step_field_touch(&mut state, ended(7, 200.0, 50.0, 6.05));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(200.0, true, 7)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    let _ = step_field_touch(&mut state, began(8, 200.0, 50.0, 7.0));
    let _ = step_field_touch(&mut state, ended(8, 200.0, 50.0, 7.05));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(200.0, true, 8)), 2))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Indirect pointer (iPadOS mouse/trackpad) click does not open the touch edit menu.
    let _ = step_field_touch(
        &mut state,
        FieldTouchEvent::TouchBegan {
            id: 9,
            x: 200.0,
            y: 50.0,
            time_secs: 8.0,
            menu_visible: false,
            allow_caret_tap: false,
        },
    );
    let _ = step_field_touch(&mut state, ended(9, 200.0, 50.0, 8.05));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(200.0, true, 9)), 2))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // A second finger or cancellation clears a pending caret tap.
    let _ = step_field_touch(&mut state, began(10, 200.0, 50.0, 9.0));
    let _ = step_field_touch(&mut state, began(11, 240.0, 50.0, 9.02));
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    let _ = step_field_touch(&mut state, ended(10, 200.0, 50.0, 9.05));
    let _ = step_field_touch(&mut state, ended(11, 240.0, 50.0, 9.06));
    let _ = step_field_touch(&mut state, began(12, 200.0, 50.0, 10.0));
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchCancelled { id: 12 });
    assert_eq!(state.phase, FieldTouchPhase::Idle);

    // Double-tap turning the caret into a word selection still requests the edit menu even when
    // the caret menu was visible on the second touch-down.
    let _ = step_field_touch(
        &mut state,
        FieldTouchEvent::TouchBegan {
            id: 13,
            x: 200.0,
            y: 50.0,
            time_secs: 11.0,
            menu_visible: true,
            allow_caret_tap: true,
        },
    );
    let _ = step_field_touch(&mut state, ended(13, 200.0, 50.0, 11.06));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(180.0, 230.0, 10)), 2))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));
    assert!(!effs.contains(&FieldTouchEffect::HideEditMenu));

    // Collapsing a range selection back to a caret hides the menu rather than reopening it.
    let _ = step_field_touch(&mut state, began(14, 205.0, 50.0, 12.0));
    let _ = step_field_touch(&mut state, ended(14, 205.0, 50.0, 12.06));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(205.0, true, 11)), 2))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::HideEditMenu));
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));
}

#[test]
fn tapping_empty_focused_field_anywhere_toggles_menu_without_claiming_scroll() {
    let mut state = FieldTouchState::default();
    let _ = step_field_touch(&mut state, sync(Some(caret_snapshot(12.0, false, 1)), 1));

    // Tap far to the right of the leading caret with slight wobble under EMPTY_FIELD_TAP_SLOP_PT.
    let _ = step_field_touch(&mut state, began(1, 260.0, 50.0, 1.0));
    assert!(matches!(state.phase, FieldTouchPhase::PendingEmptyFieldTap { .. }));
    assert!(!state.claims_touch(1));
    assert!(!state.is_manipulating());
    let effs = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 1, x: 265.0, y: 50.0 });
    assert!(effs.is_empty());
    assert!(!state.claims_touch(1));
    let _ = step_field_touch(&mut state, ended(1, 265.0, 50.0, 1.08));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(caret_snapshot(12.0, false, 2)), 1))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Dragging past EMPTY_FIELD_TAP_SLOP_PT drops back to Idle without claiming the touch or
    // starting a caret drag, so vertical scrolling over an empty field is never hijacked.
    let _ = step_field_touch(&mut state, began(2, 260.0, 50.0, 2.0));
    let effs = step_field_touch(
        &mut state,
        FieldTouchEvent::TouchMoved { id: 2, x: 260.0, y: 50.0 + EMPTY_FIELD_TAP_SLOP_PT + 4.0 },
    );
    assert!(effs.is_empty());
    assert!(!state.claims_touch(2));
    assert_eq!(state.phase, FieldTouchPhase::Idle);
}

#[test]
fn dragging_handle_hides_menu_tracks_loupe_and_reopens_menu_on_release() {
    let mut state = FieldTouchState::default();
    let snap = range_snapshot(50.0, 150.0, 1);
    let _ = step_field_touch(&mut state, sync(Some(snap), 1));

    // A tap inside the handle hit target stays unclaimed until movement passes HANDLE_DRAG_SLOP_PT
    // so single taps and triple-taps on short words reach Rune.
    let effs = step_field_touch(&mut state, began(6, 150.0, 62.0, 0.5));
    assert!(effs.is_empty());
    assert!(matches!(state.phase, FieldTouchPhase::PendingHandle { handle: Handle::End, .. }));
    assert!(!state.claims_touch(6));
    assert!(!state.is_manipulating());
    let effs = step_field_touch(
        &mut state,
        FieldTouchEvent::TouchMoved { id: 6, x: 150.0 + HANDLE_DRAG_SLOP_PT * 0.5, y: 62.0 },
    );
    assert!(effs.is_empty());
    assert!(!state.claims_touch(6));
    let effs = step_field_touch(&mut state, ended(6, 151.0, 62.0, 0.55));
    assert!(effs.is_empty());
    assert_eq!(state.phase, FieldTouchPhase::Idle);

    // Moving past slop claims the touch, hides the menu, grabs at origin, drags, and activates loupe.
    let effs = step_field_touch(&mut state, began(7, 150.0, 62.0, 1.0));
    assert!(effs.is_empty());
    assert!(!state.claims_touch(7));
    let effs: Vec<_> = step_field_touch(
        &mut state,
        FieldTouchEvent::TouchMoved { id: 7, x: 170.0, y: 58.0 },
    )
    .into_iter()
    .collect();
    assert!(state.claims_touch(7));
    assert_eq!(state.loupe_point(), Some((170.0, 58.0)));
    assert!(state.is_manipulating());
    assert!(effs.contains(&FieldTouchEffect::HideEditMenu));
    assert!(effs.contains(&FieldTouchEffect::GrabHandle {
        handle: Handle::End,
        x: 150.0,
        y: 62.0,
    }));
    assert!(effs.contains(&FieldTouchEffect::DragHandle { x: 170.0, y: 58.0 }));

    // Unrelated finger does not disturb active handle drag.
    let effs = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 99, x: 10.0, y: 10.0 });
    assert!(effs.is_empty());

    // Move grabbed finger updates loupe and emits DragHandle.
    let effs = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 7, x: 210.0, y: 55.0 });
    assert_eq!(state.loupe_point(), Some((210.0, 55.0)));
    assert!(Vec::from_iter(effs).as_slice().contains(&FieldTouchEffect::DragHandle { x: 210.0, y: 55.0 }));

    // Release finger ends drag, clears loupe, and requests edit menu reopening.
    let effs: Vec<_> = step_field_touch(&mut state, ended(7, 210.0, 55.0, 1.3)).into_iter().collect();
    assert!(!state.claims_touch(7));
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert_eq!(state.loupe_point(), None);
    assert!(effs.contains(&FieldTouchEffect::ReleaseHandle));
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Cancelling an active drag releases the handle WITHOUT reopening the edit menu.
    let _ = step_field_touch(&mut state, began(8, 50.0, 40.0, 2.0));
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 8, x: 30.0, y: 40.0 });
    assert!(state.claims_touch(8));
    let effs: Vec<_> = step_field_touch(&mut state, FieldTouchEvent::TouchCancelled { id: 8 }).into_iter().collect();
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(effs.contains(&FieldTouchEffect::ReleaseHandle));
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Cancelling before slop (or a second finger / losing the range) drops PendingHandle without ReleaseHandle.
    let _ = step_field_touch(&mut state, began(9, 50.0, 40.0, 3.0));
    let effs = step_field_touch(&mut state, FieldTouchEvent::TouchCancelled { id: 9 });
    assert!(effs.is_empty());
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    let _ = step_field_touch(&mut state, began(10, 50.0, 40.0, 4.0));
    let _ = step_field_touch(&mut state, began(11, 200.0, 40.0, 4.02));
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    let _ = step_field_touch(&mut state, began(12, 50.0, 40.0, 5.0));
    let effs: Vec<_> = step_field_touch(&mut state, sync(None, 1)).into_iter().collect();
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(!effs.contains(&FieldTouchEffect::ReleaseHandle));
}

#[test]
fn floating_cursor_computes_relative_delta_from_caret_center_and_cancels_cleanly() {
    let mut state = FieldTouchState::default();
    let caret = [100.0, 40.0, 2.0, 20.0]; // center = (101.0, 50.0)

    let effs = step_field_touch(
        &mut state,
        FieldTouchEvent::BeginFloatingCursor {
            point: (200.0, 500.0),
            caret_rect: caret,
        },
    );
    assert!(Vec::from_iter(effs).as_slice().contains(&FieldTouchEffect::HideEditMenu));
    assert_eq!(state.loupe_point(), Some((101.0, 50.0)));

    // Moving finger by (-30, +20) shifts floating cursor target relative to caret center.
    let effs = step_field_touch(
        &mut state,
        FieldTouchEvent::UpdateFloatingCursor {
            point: (170.0, 520.0),
        },
    );
    assert!(Vec::from_iter(effs).as_slice().contains(&FieldTouchEffect::MoveFloatingCursor {
        target: (71.0, 70.0),
    }));
    assert_eq!(state.loupe_point(), Some((71.0, 70.0)));

    let _ = step_field_touch(&mut state, FieldTouchEvent::EndFloatingCursor);
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(!state.is_manipulating());
    assert_eq!(state.loupe_point(), None);

    // CancelAll aborts an active floating cursor and hides the edit menu.
    let _ = step_field_touch(&mut state, FieldTouchEvent::BeginFloatingCursor { point: (200.0, 500.0), caret_rect: caret });
    assert!(state.is_manipulating());
    let effs: Vec<_> = step_field_touch(&mut state, FieldTouchEvent::CancelAll).into_iter().collect();
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(effs.contains(&FieldTouchEffect::HideEditMenu));
}

#[test]
fn long_press_selects_word_and_handle_drag_extends_selection_through_runtime() {
    #[derive(Default)]
    struct S {
        note: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let st = TextStyle::new(16.0, 400.0).lh(22.0);
        col()
            .size(390.0, 240.0)
            .child(
                text_input(&s.note, st)
                    .key("note")
                    .label("Note")
                    .w(320.0)
                    .h(48.0)
                    .on_edit(|s: &mut S| &mut s.note),
            )
            .child(text("Alpha Beta Gamma").key("sel").selectable(true))
    }

    let mut rt = Runtime::new(
        S { note: TextEdit::new("hello world today") },
        view,
        (390.0, 240.0),
        Env::new(true, 2.0),
    );
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    // Long-press on "hello" selects the word and queues a native text menu.
    let frect = rt.presented("note").expect("note box").0;
    let fx = frect[0] + frect[2] * 0.5;
    let word_x = frect[0] + 12.0;
    let word_y = frect[1] + 11.0;
    rt.touch(1, TouchPhase::Started, word_x, word_y, 0.0);
    rt.frame.test_clock_mut().unwrap().seek(0.55);
    rt.frame(0.55);
    rt.touch(1, TouchPhase::Ended, word_x, word_y, 0.60);
    rt.frame.test_clock_mut().unwrap().seek(0.60);
    rt.frame(0.60);

    assert_eq!(rt.state.note.selected(), "hello");
    let menu = rt.core_mut().take_text_menu().expect("long press must queue native text menu");
    assert!(menu.menu.find("copy").is_some_and(|i| i.is_enabled()));
    assert!(menu.menu.find("cut").is_some_and(|i| i.is_enabled()));

    // Verify FieldTouchState grabs the End handle and drags it across "hello world".
    let snap = rt.core().touch_selection_snapshot().expect("field range snapshot");
    let mut ft = FieldTouchState::default();
    let _ = step_field_touch(&mut ft, sync(Some(snap), rt.core().focus_gen()));
    let end = snap.end.expect("end handle");
    let effs = step_field_touch(&mut ft, began(2, end.x, end.bottom, 1.0));
    assert!(effs.is_empty());
    assert!(!ft.claims_touch(2));
    rt.frame.test_clock_mut().unwrap().seek(1.0);
    rt.touch(2, TouchPhase::Started, end.x, end.bottom, 1.0);

    // Drag end handle rightward past slop: cancel Rune's in-flight touch BEFORE grabbing the
    // handle (matching `callbacks::route_touch`), then drag to expand the selection.
    let drag_x = fx + 80.0;
    let effs: Vec<_> = step_field_touch(
        &mut ft,
        FieldTouchEvent::TouchMoved { id: 2, x: drag_x, y: word_y },
    )
    .into_iter()
    .collect();
    assert!(ft.claims_touch(2));
    assert!(effs.contains(&FieldTouchEffect::GrabHandle {
        handle: Handle::End,
        x: end.x,
        y: end.bottom,
    }));
    assert!(effs.contains(&FieldTouchEffect::DragHandle { x: drag_x, y: word_y }));
    rt.touch(2, TouchPhase::Cancelled, 0.0, 0.0, 1.1);
    assert!(rt.core_mut().touch_handle_grab(Handle::End, end.x, end.bottom));
    let moved = {
        let (core, mut app) = rt.split_mut();
        core.touch_handle_drag(&mut app, drag_x, word_y)
    };
    assert!(moved, "dragging end handle right must expand selection");
    assert!(rt.state.note.selected().len() > "hello".len());

    rt.core_mut().touch_handle_release();
    let effs = step_field_touch(&mut ft, ended(2, drag_x, word_y, 1.2));
    assert!(Vec::from_iter(effs).as_slice().contains(&FieldTouchEffect::RequestEditMenu));
    assert!(!rt.core().front_is_text_menu());
}

#[test]
fn empty_field_second_tap_offers_paste_through_runtime() {
    #[derive(Default)]
    struct S {
        first: TextEdit,
        second: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let st = TextStyle::new(16.0, 400.0).lh(22.0);
        col()
            .size(390.0, 300.0)
            .child(
                text_input(&s.first, st)
                    .key("first")
                    .label("First")
                    .w(320.0)
                    .h(44.0)
                    .on_edit(|s: &mut S| &mut s.first),
            )
            .child(
                text_input(&s.second, st)
                    .key("second")
                    .label("Second")
                    .w(320.0)
                    .h(44.0)
                    .on_edit(|s: &mut S| &mut s.second),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (390.0, 300.0), Env::new(true, 2.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    let first = rt.presented("first").expect("first box").0;
    let second = rt.presented("second").expect("second box").0;
    let mut ft = FieldTouchState::default();

    let tap = |rt: &mut Runtime<S>,
               ft: &mut FieldTouchState,
               id: u64,
               x: f32,
               y: f32,
               t0: f64,
               menu_visible: bool|
     -> Vec<FieldTouchEffect> {
        let _ = step_field_touch(
            ft,
            FieldTouchEvent::TouchBegan {
                id,
                x,
                y,
                time_secs: t0,
                menu_visible,
                allow_caret_tap: true,
            },
        );
        rt.frame.test_clock_mut().unwrap().seek(t0);
        rt.touch(id, TouchPhase::Started, x, y, t0);
        // Simulate an intermediate frame while the finger is down (as on 60/120 Hz displays).
        let mid = t0 + 0.03;
        rt.frame.test_clock_mut().unwrap().seek(mid);
        rt.frame(0.03);
        let mid_menu = rt.core_mut().take_text_menu();
        let _ = step_field_touch(
            ft,
            FieldTouchEvent::Sync {
                snapshot: rt.core().touch_selection_snapshot(),
                focus_gen: rt.core().focus_gen(),
                menu_opened: mid_menu.is_some(),
            },
        );
        let t1 = t0 + 0.08;
        let _ = step_field_touch(
            ft,
            FieldTouchEvent::TouchEnded {
                id,
                x,
                y,
                time_secs: t1,
                max_tap_secs: rt.core().touch_long_press(),
            },
        );
        rt.frame.test_clock_mut().unwrap().seek(t1);
        rt.touch(id, TouchPhase::Ended, x, y, t1);
        rt.frame(0.05);
        let end_menu = rt.core_mut().take_text_menu();
        step_field_touch(
            ft,
            FieldTouchEvent::Sync {
                snapshot: rt.core().touch_selection_snapshot(),
                focus_gen: rt.core().focus_gen(),
                menu_opened: end_menu.is_some(),
            },
        )
        .into_iter()
        .collect()
    };

    // 1. First tap focuses the empty field without opening the edit menu.
    let far_x = first[0] + 240.0;
    let first_y = first[1] + 20.0;
    let effs = tap(&mut rt, &mut ft, 1, far_x, first_y, 1.0, false);
    assert!(rt.state.first.focused);
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // 2. Second tap far from the leading caret requests the edit menu with Paste only.
    let effs = tap(&mut rt, &mut ft, 2, far_x, first_y, 2.0, false);
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));
    let opened = {
        let (core, mut app) = rt.split_mut();
        core.open_selection_text_menu(&mut app)
    };
    assert!(opened, "empty focused field must open a native text menu");
    let snap = rt.core().touch_selection_snapshot().expect("caret snapshot");
    assert!(!snap.can_select_all);
    let show = rt.core_mut().take_text_menu().expect("queued text menu");
    let plan = EditMenuPlan::from_popup_menu(&show.menu, snap.can_select_all).expect("menu plan");
    let ids: Vec<&str> = plan
        .sections
        .iter()
        .flatten()
        .filter_map(|n| match n {
            EditMenuNode::Action { id, .. } => Some(id.as_str()),
            EditMenuNode::Submenu { .. } => None,
        })
        .collect();
    assert_eq!(ids, ["paste"]);

    // 3. Third tap while the menu is visible closes it instead of reopening.
    let effs = tap(&mut rt, &mut ft, 3, far_x, first_y, 3.0, true);
    assert!(effs.contains(&FieldTouchEffect::HideEditMenu));
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // 4. Tapping a different empty field switches focus without opening the edit menu.
    let effs = tap(&mut rt, &mut ft, 4, second[0] + 200.0, second[1] + 20.0, 4.0, false);
    assert!(rt.state.second.focused);
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // 5. Tapping empty background outside both fields does not open the edit menu.
    let effs = tap(&mut rt, &mut ft, 5, 200.0, 250.0, 5.0, false);
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));
}

#[test]
fn range_to_range_touch_update_reopens_edit_menu_except_while_dragging_or_cancelled() {
    let mut state = FieldTouchState::default();
    let _ = step_field_touch(&mut state, sync(Some(range_snapshot(100.0, 220.0, 1)), 1));

    // Triple-tap expanding word -> paragraph (range -> range, revision bumped after lift) reopens
    // the edit menu that touch-down dismissed.
    let _ = step_field_touch(&mut state, began(1, 160.0, 50.0, 1.0));
    let _ = step_field_touch(&mut state, sync(Some(range_snapshot(100.0, 220.0, 1)), 1));
    let _ = step_field_touch(&mut state, ended(1, 160.0, 50.0, 1.05));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(12.0, 300.0, 2)), 1))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Single-word paragraph (same bounds, revision still bumped after lift) also reopens the menu.
    let _ = step_field_touch(&mut state, began(2, 160.0, 50.0, 1.2));
    let _ = step_field_touch(&mut state, ended(2, 160.0, 50.0, 1.25));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(12.0, 300.0, 3)), 1))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Unchanged revision (e.g. tapping a non-field control) does not reopen the menu.
    let _ = step_field_touch(&mut state, began(3, 160.0, 50.0, 2.0));
    let _ = step_field_touch(&mut state, ended(3, 160.0, 50.0, 2.05));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(12.0, 300.0, 3)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // A revision bump seen while a finger is down (e.g. a triple-tap landing before the next
    // finger's frame, or hold-then-drag extension) stays deferred while the finger is down and is
    // restored once the finger ends or is cancelled if the range remains.
    let _ = step_field_touch(&mut state, began(4, 160.0, 50.0, 3.0));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(12.0, 320.0, 4)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchCancelled { id: 4 });
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(12.0, 320.0, 5)), 1))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // CancelAll (background/detach/3-finger gesture) drops a deferred menu request.
    let _ = step_field_touch(&mut state, began(40, 160.0, 50.0, 3.5));
    let _ = step_field_touch(&mut state, sync(Some(range_snapshot(12.0, 330.0, 6)), 1));
    let _ = step_field_touch(&mut state, FieldTouchEvent::CancelAll);
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(12.0, 330.0, 6)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // When the frame already queued a native text menu, skip emitting a duplicate request.
    let _ = step_field_touch(&mut state, began(5, 160.0, 50.0, 4.0));
    let _ = step_field_touch(&mut state, ended(5, 160.0, 50.0, 4.05));
    let effs: Vec<_> = step_field_touch(
        &mut state,
        FieldTouchEvent::Sync {
            snapshot: Some(range_snapshot(12.0, 340.0, 7)),
            focus_gen: 1,
            menu_opened: true,
        },
    )
    .into_iter()
    .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));
}

fn assert_triple_tap_selects_paragraph(
    word_range: std::ops::Range<usize>,
    expected_word: &str,
    expect_inside_handle: bool,
) {
    #[derive(Default)]
    struct S {
        draft: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let st = TextStyle::new(16.0, 400.0).lh(22.0);
        col().size(400.0, 240.0).child(
            text_input(&s.draft, st)
                .key("draft")
                .label("Draft")
                .w(360.0)
                .h(120.0)
                .on_edit(|s: &mut S| &mut s.draft),
        )
    }

    let mut rt = Runtime::new(
        S {
            draft: TextEdit::new("alpha bravo extraordinarily\ndelta echo"),
        },
        view,
        (400.0, 240.0),
        Env::new(true, 2.0),
    );
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    let rect = rt.presented("draft").expect("draft box").0;
    let wr = rt.core().text_range_rects("draft", word_range)[0];
    let word_x = wr[0] + wr[2] * 0.5;
    let word_y = wr[1] + wr[3] * 0.5;
    let mut ft = FieldTouchState::default();

    let tap = |rt: &mut Runtime<S>,
               ft: &mut FieldTouchState,
               id: u64,
               x: f32,
               y: f32,
               t0: f64,
               menu_visible: bool|
     -> Vec<FieldTouchEffect> {
        let _ = step_field_touch(
            ft,
            FieldTouchEvent::TouchBegan {
                id,
                x,
                y,
                time_secs: t0,
                menu_visible,
                allow_caret_tap: true,
            },
        );
        assert!(!ft.claims_touch(id), "tap {id} must not be claimed by a handle");
        rt.frame.test_clock_mut().unwrap().seek(t0);
        rt.touch(id, TouchPhase::Started, x, y, t0);
        rt.frame.test_clock_mut().unwrap().seek(t0 + 0.02);
        rt.frame(0.02);
        let mid_menu = rt.core_mut().take_text_menu();
        let _ = step_field_touch(
            ft,
            FieldTouchEvent::Sync {
                snapshot: rt.core().touch_selection_snapshot(),
                focus_gen: rt.core().focus_gen(),
                menu_opened: mid_menu.is_some(),
            },
        );
        let t1 = t0 + 0.04;
        let _ = step_field_touch(
            ft,
            FieldTouchEvent::TouchEnded {
                id,
                x,
                y,
                time_secs: t1,
                max_tap_secs: rt.core().touch_long_press(),
            },
        );
        rt.frame.test_clock_mut().unwrap().seek(t1);
        rt.touch(id, TouchPhase::Ended, x, y, t1);
        rt.frame(0.02);
        let end_menu = rt.core_mut().take_text_menu();
        step_field_touch(
            ft,
            FieldTouchEvent::Sync {
                snapshot: rt.core().touch_selection_snapshot(),
                focus_gen: rt.core().focus_gen(),
                menu_opened: end_menu.is_some(),
            },
        )
        .into_iter()
        .collect()
    };

    // Focus the field first, then wait past the multi-tap interval.
    let _ = tap(&mut rt, &mut ft, 1, rect[0] + 300.0, rect[1] + 80.0, 0.1, false);
    assert!(rt.state.draft.focused);

    // Tap 1: place caret inside "extraordinarily".
    let _ = tap(&mut rt, &mut ft, 2, word_x, word_y, 2.0, false);
    // Tap 2: select the word and request the edit menu.
    let effs2 = tap(&mut rt, &mut ft, 3, word_x, word_y, 2.2, false);
    assert_eq!(rt.state.draft.selected(), expected_word);
    assert!(effs2.contains(&FieldTouchEffect::RequestEditMenu));
    let snap = rt.core().touch_selection_snapshot().expect("word range snapshot");
    assert_eq!(
        hit_test_handle(&snap, word_x, word_y).is_some(),
        expect_inside_handle,
        "unexpected handle hit state for {expected_word:?} (rect={wr:?})"
    );
    let opened = {
        let (core, mut app) = rt.split_mut();
        core.open_selection_text_menu(&mut app)
    };
    assert!(opened);
    assert!(rt.core_mut().take_text_menu().is_some());

    // Tap 3: expand word -> paragraph; touch-down dismisses the old menu and post-frame sync must
    // request the edit menu again for the paragraph selection.
    let effs3 = tap(&mut rt, &mut ft, 4, word_x, word_y, 2.4, true);
    assert_eq!(
        rt.state.draft.selected().trim_end_matches('\n'),
        "alpha bravo extraordinarily"
    );
    assert!(
        effs3.contains(&FieldTouchEffect::RequestEditMenu),
        "triple-tap paragraph selection must reopen the edit menu: {effs3:?}"
    );
}

#[test]
fn triple_tap_long_word_selects_paragraph_and_reopens_edit_menu() {
    assert_triple_tap_selects_paragraph(12..27, "extraordinarily", false);
}

#[test]
fn triple_tap_short_word_selects_paragraph_and_reopens_edit_menu() {
    assert_triple_tap_selects_paragraph(6..11, "bravo", true);
}
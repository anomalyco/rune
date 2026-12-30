//! Host-runnable tests for `platform::ios::field_touch`: handle hit-testing (44 pt HIG targets,
//! overlap tie-breaking, hidden/caret suppression), drag-handle + loupe state machine, spacebar
//! floating cursor, and end-to-end `Runtime` integration with `host.text_menus = true`.

use crate::runtime::selection::touch_ui::{
    Handle, HandleAnchor, TouchSelectionKind, TouchSelectionSnapshot,
};
use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, TouchPhase, col, text, text_input};

use super::edit_menu::{
    EditMenuContent, EditMenuEvent, EditMenuNode, EditMenuPlan, EditMenuState,
    anchor_for_selection, step_edit_menu,
};
use super::field_touch::{
    CARET_DRAG_SLOP_PT, CARET_TAP_MAX_SECS, EMPTY_FIELD_TAP_SLOP_PT, FieldTouchEffect,
    FieldTouchEvent, FieldTouchPhase, FieldTouchState, HANDLE_HIT_RADIUS_PT, hit_test_caret,
    hit_test_handle, step_field_touch,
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

    // Losing the collapsed caret (e.g. long-press word selection) clears PendingCaret cleanly.
    let _ = step_field_touch(&mut state, began(3, 50.0, 50.0, 3.0));
    let effs: Vec<_> = step_field_touch(&mut state, sync(Some(range_snapshot(40.0, 90.0, 2)), 1)).into_iter().collect();
    assert_eq!(state.phase, FieldTouchPhase::Idle);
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

    // Grab end handle: claims touch, hides edit menu, starts drag, activates loupe.
    let effs: Vec<_> = step_field_touch(&mut state, began(7, 150.0, 62.0, 1.0)).into_iter().collect();
    assert!(state.claims_touch(7));
    assert_eq!(state.loupe_point(), Some((150.0, 62.0)));
    assert!(state.is_manipulating());
    assert!(effs.contains(&FieldTouchEffect::HideEditMenu));
    assert!(effs.contains(&FieldTouchEffect::GrabHandle {
        handle: Handle::End,
        x: 150.0,
        y: 62.0,
    }));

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

    // Touch cancellation releases handle WITHOUT reopening the edit menu.
    let _ = step_field_touch(&mut state, began(8, 50.0, 40.0, 2.0));
    let effs: Vec<_> = step_field_touch(&mut state, FieldTouchEvent::TouchCancelled { id: 8 }).into_iter().collect();
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(effs.contains(&FieldTouchEffect::ReleaseHandle));
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));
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
    assert!(ft.claims_touch(2));
    assert!(Vec::from_iter(effs).as_slice().contains(&FieldTouchEffect::GrabHandle {
        handle: Handle::End,
        x: end.x,
        y: end.bottom,
    }));
    assert!(rt.core_mut().touch_handle_grab(Handle::End, end.x, end.bottom));

    // Drag end handle rightward toward the middle of the field.
    let drag_x = fx + 80.0;
    let _ = step_field_touch(&mut ft, FieldTouchEvent::TouchMoved { id: 2, x: drag_x, y: word_y });
    let moved = {
        let (core, mut app) = rt.split_mut();
        core.touch_handle_drag(&mut app, drag_x, word_y)
    };
    assert!(moved, "dragging end handle right must expand selection");
    assert!(rt.state.note.selected().len() > "hello".len());

    rt.core_mut().touch_handle_release();
    let effs = step_field_touch(&mut ft, ended(2, drag_x, word_y, 1.2));
    assert!(Vec::from_iter(effs).as_slice().contains(&FieldTouchEffect::RequestEditMenu));
    rt.resolve_popup(None).expect("cancel text menu");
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
fn range_to_range_touch_revision_requests_edit_menu_without_spurious_reopens() {
    let mut state = FieldTouchState::default();
    let sync_menu = |state: &mut FieldTouchState,
                     snap: Option<TouchSelectionSnapshot>,
                     menu_opened: bool|
     -> bool {
        step_field_touch(state, FieldTouchEvent::Sync { snapshot: snap, focus_gen: 1, menu_opened })
            .into_iter()
            .any(|e| e == FieldTouchEffect::RequestEditMenu)
    };
    let selectable = |start_x: f32, end_x: f32, rev: u64| TouchSelectionSnapshot {
        kind: TouchSelectionKind::SelectableRange,
        editable: false,
        can_select_all: false,
        ..range_snapshot(start_x, end_x, rev)
    };

    // Double-tap selects a word (caret -> FieldRange) and opens the edit menu.
    let _ = sync_menu(&mut state, Some(caret_snapshot(120.0, true, 1)), false);
    let _ = step_field_touch(&mut state, began(1, 120.0, 50.0, 1.0));
    let _ = step_field_touch(&mut state, ended(1, 120.0, 50.0, 1.06));
    assert!(sync_menu(&mut state, Some(range_snapshot(80.0, 180.0, 2)), false));

    // Holding a finger down over the existing range without lifting must not reopen the menu.
    let _ = step_field_touch(&mut state, began(2, 130.0, 50.0, 1.2));
    assert!(!sync_menu(&mut state, Some(range_snapshot(80.0, 180.0, 2)), false));

    // Triple-tap lifts and widens FieldRange -> FieldRange (bumping revision): must request menu.
    let _ = step_field_touch(&mut state, ended(2, 130.0, 50.0, 1.26));
    assert!(sync_menu(&mut state, Some(range_snapshot(10.0, 220.0, 3)), false));

    // Non-touch range change (e.g. hardware keyboard Shift+Arrow) leaves revision unchanged and
    // must not request the touch edit menu.
    assert!(!sync_menu(&mut state, Some(range_snapshot(10.0, 240.0, 3)), false));

    // When the runtime already queued a text menu on the same frame (`menu_opened: true`),
    // `FieldTouchState` must not emit a duplicate `RequestEditMenu`.
    let _ = step_field_touch(&mut state, began(3, 130.0, 50.0, 1.5));
    let _ = step_field_touch(&mut state, ended(3, 130.0, 50.0, 1.56));
    assert!(!sync_menu(&mut state, Some(range_snapshot(10.0, 260.0, 4)), true));

    // A touch over an existing range that does not bump revision (e.g. scroll) or is cancelled
    // must not request the edit menu.
    let _ = step_field_touch(&mut state, began(4, 130.0, 50.0, 2.0));
    let _ = step_field_touch(&mut state, ended(4, 130.0, 110.0, 2.1));
    assert!(!sync_menu(&mut state, Some(range_snapshot(10.0, 260.0, 4)), false));

    let _ = step_field_touch(&mut state, began(5, 130.0, 50.0, 2.3));
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchCancelled { id: 5 });
    assert!(!sync_menu(&mut state, Some(range_snapshot(10.0, 260.0, 5)), false));

    // Long-press on selectable text followed by dragging past slop (`begin_hold_selection_drag`)
    // bumps revision while the finger stays down and `menu_opened` is false: must NOT reopen the
    // edit menu while the finger is down.
    let _ = sync_menu(&mut state, None, false);
    let _ = step_field_touch(&mut state, began(6, 120.0, 50.0, 3.0));
    assert!(!sync_menu(&mut state, Some(selectable(80.0, 180.0, 6)), true));
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 6, x: 150.0, y: 50.0 });
    assert!(
        !sync_menu(&mut state, Some(selectable(80.0, 180.0, 7)), false),
        "revision bump while finger is still down during hold-drag must not reopen edit menu"
    );
    let _ = step_field_touch(&mut state, ended(6, 150.0, 50.0, 3.7));
    assert!(!sync_menu(&mut state, Some(selectable(80.0, 200.0, 8)), true));

    // Sibling path: SelectableRange -> SelectableRange triple-tap stays silent on touch-down (even
    // if revision bumps mid-touch) and requests the edit menu once the third tap lifts.
    let _ = step_field_touch(&mut state, began(7, 130.0, 50.0, 4.0));
    assert!(!sync_menu(&mut state, Some(selectable(80.0, 200.0, 8)), false));
    let _ = step_field_touch(&mut state, ended(7, 130.0, 50.0, 4.06));
    assert!(sync_menu(&mut state, Some(selectable(10.0, 220.0, 9)), false));
}

#[test]
fn triple_tap_reopens_edit_menu_in_field_and_selectable_text_through_runtime() {
    struct S {
        draft: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let st = TextStyle::new(16.0, 400.0).lh(22.0);
        col()
            .size(400.0, 320.0)
            .child(
                text_input(&s.draft, st)
                    .key("draft")
                    .label("Draft")
                    .w(360.0)
                    .h(80.0)
                    .on_edit(|s: &mut S| &mut s.draft),
            )
            .child(
                text("alpha bravo extraordinarily\ndelta echo")
                    .key("ro")
                    .font(st)
                    .selectable(true),
            )
    }

    let mut rt = Runtime::new(
        S { draft: TextEdit::new("alpha bravo extraordinarily\ndelta echo") },
        view,
        (400.0, 320.0),
        Env::new(true, 2.0),
    );
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    let mut ft = FieldTouchState::default();
    let mut edit_menu = EditMenuState::default();

    let show_popup = |edit_menu: &mut EditMenuState,
                      snap: Option<TouchSelectionSnapshot>,
                      menu: &crate::PopupMenu| {
        let (target_rect, source_point) =
            anchor_for_selection(snap.as_ref(), [0.0, 0.0, 2.0, 18.0], (400.0, 320.0));
        let content = EditMenuContent::from_popup_menu(menu, snap.is_some_and(|s| s.can_select_all));
        let _ = step_edit_menu(
            edit_menu,
            EditMenuEvent::Show { target_rect, source_point, content, has_pending_popup: true },
        );
    };

    let sync_host = |rt: &mut Runtime<S>, ft: &mut FieldTouchState, edit_menu: &mut EditMenuState|
     -> Vec<FieldTouchEffect> {
        let snap = rt.core().touch_selection_snapshot();
        let text_menu = rt.core_mut().take_text_menu();
        let effs: Vec<_> = step_field_touch(
            ft,
            FieldTouchEvent::Sync {
                snapshot: snap,
                focus_gen: rt.core().focus_gen(),
                menu_opened: text_menu.is_some(),
            },
        )
        .into_iter()
        .collect();
        for eff in &effs {
            match eff {
                FieldTouchEffect::HideEditMenu => {
                    let _ = step_edit_menu(edit_menu, EditMenuEvent::Hide);
                }
                FieldTouchEffect::RequestEditMenu => {
                    let opened = {
                        let (core, mut app) = rt.split_mut();
                        core.open_selection_text_menu(&mut app)
                    };
                    if opened && let Some(show) = rt.core_mut().take_text_menu() {
                        show_popup(edit_menu, rt.core().touch_selection_snapshot(), &show.menu);
                    }
                }
                _ => {}
            }
        }
        if let Some(show) = text_menu {
            show_popup(edit_menu, snap, &show.menu);
        } else if edit_menu.is_visible() && !ft.is_manipulating() && edit_menu.has_pending_popup() {
            let (target_rect, source_point) =
                anchor_for_selection(snap.as_ref(), [0.0, 0.0, 2.0, 18.0], (400.0, 320.0));
            let _ = step_edit_menu(
                edit_menu,
                EditMenuEvent::SyncPopup {
                    target_rect,
                    source_point,
                    popup_still_open: rt.core().front_is_text_menu(),
                },
            );
        }
        effs
    };

    let tap = |rt: &mut Runtime<S>,
               ft: &mut FieldTouchState,
               edit_menu: &mut EditMenuState,
               id: u64,
               x: f32,
               y: f32,
               t0: f64|
     -> (Vec<FieldTouchEffect>, Vec<FieldTouchEffect>) {
        let _ = step_field_touch(
            ft,
            FieldTouchEvent::TouchBegan {
                id,
                x,
                y,
                time_secs: t0,
                menu_visible: edit_menu.is_visible(),
                allow_caret_tap: true,
            },
        );
        assert!(!ft.claims_touch(id), "tap on long word must not grab a handle");
        rt.frame.test_clock_mut().unwrap().seek(t0);
        rt.touch(id, TouchPhase::Started, x, y, t0);
        let mid = t0 + 0.03;
        rt.frame.test_clock_mut().unwrap().seek(mid);
        rt.frame(0.03);
        let mid_effs = sync_host(rt, ft, edit_menu);
        let t1 = t0 + 0.06;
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
        rt.frame(0.03);
        let end_effs = sync_host(rt, ft, edit_menu);
        (mid_effs, end_effs)
    };

    // 1. Focus the text field by tapping after the text, then wait past the multi-tap window.
    let frect = rt.presented("draft").expect("draft box").0;
    let line_y = frect[1] + 11.0;
    let _ = tap(&mut rt, &mut ft, &mut edit_menu, 1, frect[0] + 300.0, line_y, 1.0);
    assert!(rt.state.draft.focused);
    assert!(!edit_menu.is_visible());

    // 2. Triple-tap the middle of "extraordinarily" (taps 0.2 s apart).
    let long_word_x = frect[0] + 145.0;
    let _ = tap(&mut rt, &mut ft, &mut edit_menu, 2, long_word_x, line_y, 2.0);
    let (_, tap2_effs) = tap(&mut rt, &mut ft, &mut edit_menu, 3, long_word_x, line_y, 2.2);
    assert_eq!(rt.state.draft.selected(), "extraordinarily");
    assert!(tap2_effs.contains(&FieldTouchEffect::RequestEditMenu));
    assert!(edit_menu.is_visible(), "double-tap word selection must show edit menu");

    let (tap3_mid, tap3_end) = tap(&mut rt, &mut ft, &mut edit_menu, 4, long_word_x, line_y, 2.4);
    assert!(
        !tap3_mid.contains(&FieldTouchEffect::RequestEditMenu),
        "touch-down frame on third tap must not reopen the menu before lift"
    );
    assert!(
        rt.state.draft.selected().starts_with("alpha bravo extraordinarily"),
        "triple-tap must select the first paragraph, got {:?}",
        rt.state.draft.selected()
    );
    assert!(
        tap3_end.contains(&FieldTouchEffect::RequestEditMenu),
        "triple-tap paragraph selection must request the edit menu again"
    );
    assert!(edit_menu.is_visible(), "edit menu must come back after triple-tap selects paragraph");

    // 3. Sibling path: triple-tap the long word in read-only selectable text.
    let ro_rect = rt.presented("ro").expect("ro box").0;
    let ro_y = ro_rect[1] + 11.0;
    let ro_x = ro_rect[0] + 145.0;
    let _ = tap(&mut rt, &mut ft, &mut edit_menu, 5, ro_x, ro_y, 4.0);
    let (_, ro_tap2) = tap(&mut rt, &mut ft, &mut edit_menu, 6, ro_x, ro_y, 4.2);
    assert_eq!(rt.selected_text().as_deref(), Some("extraordinarily"));
    assert!(ro_tap2.contains(&FieldTouchEffect::RequestEditMenu));
    assert!(edit_menu.is_visible(), "double-tap on selectable text must show Copy menu");

    let (ro_tap3_mid, ro_tap3) = tap(&mut rt, &mut ft, &mut edit_menu, 7, ro_x, ro_y, 4.4);
    assert!(
        !ro_tap3_mid.contains(&FieldTouchEffect::RequestEditMenu),
        "touch-down frame on selectable third tap must not reopen the menu before lift"
    );
    assert!(
        rt.selected_text().as_deref().is_some_and(|s| s.starts_with("alpha bravo extraordinarily")),
        "triple-tap on selectable text must select the paragraph, got {:?}",
        rt.selected_text()
    );
    assert!(
        ro_tap3.contains(&FieldTouchEffect::RequestEditMenu),
        "triple-tap on selectable text must request the edit menu again"
    );
    assert!(edit_menu.is_visible(), "Copy menu must come back after triple-tap on selectable text");

    // 4. Long-press on selectable text, drag past slop, and tick a frame while the finger stays
    // down: the Copy menu stays hidden during hold-drag and reopens on lift without duplicates.
    let _ = tap(&mut rt, &mut ft, &mut edit_menu, 8, ro_rect[0] + 350.0, ro_rect[1] + 90.0, 6.0);
    let lp_x = ro_rect[0] + 12.0;
    let _ = step_field_touch(&mut ft, began(9, lp_x, ro_y, 7.0));
    rt.frame.test_clock_mut().unwrap().seek(7.0);
    rt.touch(9, TouchPhase::Started, lp_x, ro_y, 7.0);
    rt.frame.test_clock_mut().unwrap().seek(7.55);
    rt.frame(0.55);
    let hold_effs = sync_host(&mut rt, &mut ft, &mut edit_menu);
    assert!(!hold_effs.contains(&FieldTouchEffect::RequestEditMenu));
    assert!(edit_menu.is_visible(), "long-press on selectable text opens Copy menu");
    let drag_x = lp_x + 48.0;
    let _ = step_field_touch(&mut ft, FieldTouchEvent::TouchMoved { id: 9, x: drag_x, y: ro_y });
    rt.frame.test_clock_mut().unwrap().seek(7.65);
    rt.touch(9, TouchPhase::Moved, drag_x, ro_y, 7.65);
    rt.frame(0.10);
    let drag_effs = sync_host(&mut rt, &mut ft, &mut edit_menu);
    assert!(!drag_effs.contains(&FieldTouchEffect::RequestEditMenu));
    assert!(!edit_menu.is_visible(), "hold-drag past slop must keep Copy menu hidden while finger is down");
    let _ = step_field_touch(&mut ft, ended(9, drag_x, ro_y, 7.75));
    rt.frame.test_clock_mut().unwrap().seek(7.75);
    rt.touch(9, TouchPhase::Ended, drag_x, ro_y, 7.75);
    rt.frame(0.10);
    let lift_effs = sync_host(&mut rt, &mut ft, &mut edit_menu);
    assert!(!lift_effs.contains(&FieldTouchEffect::RequestEditMenu));
    assert!(edit_menu.is_visible(), "lifting from hold-drag reopens Copy menu");
}
//! Host-runnable tests for `platform::ios::field_touch`: handle hit-testing (44 pt HIG targets,
//! overlap tie-breaking, hidden/caret suppression), drag-handle + loupe state machine, spacebar
//! floating cursor, and end-to-end `Runtime` integration with `host.text_menus = true`.

use crate::runtime::selection::touch_ui::{
    Handle, HandleAnchor, TouchSelectionKind, TouchSelectionSnapshot,
};
use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, TouchPhase, col, text, text_input};

use super::field_touch::{
    CARET_DRAG_SLOP_PT, FieldTouchEffect, FieldTouchEvent, FieldTouchPhase, FieldTouchState,
    HANDLE_HIT_RADIUS_PT, hit_test_caret, hit_test_handle, step_field_touch,
};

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
    let _ = step_field_touch(&mut state, FieldTouchEvent::Sync { snapshot: Some(caret) });

    // A tap inside the caret target stays unclaimed so normal tap/double-tap reaches Rune.
    let effs = step_field_touch(&mut state, FieldTouchEvent::TouchBegan { id: 1, x: 52.0, y: 50.0 });
    assert!(effs.is_empty());
    assert!(!state.claims_touch(1));
    assert!(!state.is_manipulating());
    let effs = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 1, x: 52.0 + CARET_DRAG_SLOP_PT * 0.5, y: 50.0 });
    assert!(effs.is_empty());
    assert!(!state.claims_touch(1));
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchEnded { id: 1, x: 53.0, y: 50.0 });
    assert_eq!(state.phase, FieldTouchPhase::Idle);

    // Moving past slop claims the touch, hides the menu, moves the caret, and tracks the loupe.
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchBegan { id: 2, x: 50.0, y: 50.0 });
    let effs: Vec<_> = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 2, x: 80.0, y: 50.0 }).into_iter().collect();
    assert!(state.claims_touch(2));
    assert!(state.is_manipulating());
    assert_eq!(state.loupe_point(), Some((80.0, 50.0)));
    assert!(effs.contains(&FieldTouchEffect::HideEditMenu));
    assert!(effs.contains(&FieldTouchEffect::MoveFloatingCursor { target: (80.0, 50.0) }));

    let effs: Vec<_> = step_field_touch(&mut state, FieldTouchEvent::TouchEnded { id: 2, x: 96.0, y: 50.0 }).into_iter().collect();
    assert!(!state.claims_touch(2));
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(effs.contains(&FieldTouchEffect::MoveFloatingCursor { target: (96.0, 50.0) }));
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Losing the collapsed caret (e.g. long-press word selection) clears PendingCaret cleanly.
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchBegan { id: 3, x: 50.0, y: 50.0 });
    let effs: Vec<_> = step_field_touch(&mut state, FieldTouchEvent::Sync { snapshot: Some(range_snapshot(40.0, 90.0, 2)) }).into_iter().collect();
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));
}

#[test]
fn dragging_handle_hides_menu_tracks_loupe_and_reopens_menu_on_release() {
    let mut state = FieldTouchState::default();
    let snap = range_snapshot(50.0, 150.0, 1);
    let _ = step_field_touch(&mut state, FieldTouchEvent::Sync { snapshot: Some(snap) });

    // Grab end handle: claims touch, hides edit menu, starts drag, activates loupe.
    let effs: Vec<_> = step_field_touch(&mut state, FieldTouchEvent::TouchBegan { id: 7, x: 150.0, y: 62.0 }).into_iter().collect();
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
    let effs: Vec<_> = step_field_touch(&mut state, FieldTouchEvent::TouchEnded { id: 7, x: 210.0, y: 55.0 }).into_iter().collect();
    assert!(!state.claims_touch(7));
    assert_eq!(state.phase, FieldTouchPhase::Idle);
    assert_eq!(state.loupe_point(), None);
    assert!(effs.contains(&FieldTouchEffect::ReleaseHandle));
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Touch cancellation releases handle WITHOUT reopening the edit menu.
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchBegan { id: 8, x: 50.0, y: 40.0 });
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
    let _ = step_field_touch(&mut ft, FieldTouchEvent::Sync { snapshot: Some(snap) });
    let end = snap.end.expect("end handle");
    let effs = step_field_touch(
        &mut ft,
        FieldTouchEvent::TouchBegan {
            id: 2,
            x: end.x,
            y: end.bottom,
        },
    );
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
    let effs = step_field_touch(&mut ft, FieldTouchEvent::TouchEnded { id: 2, x: drag_x, y: word_y });
    assert!(Vec::from_iter(effs).as_slice().contains(&FieldTouchEffect::RequestEditMenu));
    rt.resolve_popup(None).expect("cancel text menu");
}
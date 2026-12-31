//! Regression tests for #13714:
//! 1. Opening a native host text menu does not cancel an in-flight touch, held press, or press run.
//! 2. Multi-tap press runs and `on_double_press` use the event's `input_clock()`, not dispatch time.
//! 3. `FieldTouchState` tracks active finger IDs and remembers `range_menu_wanted` across in-flight
//!    touches, scrolls, and cancellations until every finger has lifted.

use std::time::Duration;

use crate::runtime::selection::touch_ui::{
    HandleAnchor, TouchSelectionKind, TouchSelectionSnapshot,
};
use crate::{Cx, El, Env, Runtime, ScrollSpec, TextEdit, TextStyle, TouchPhase, col, el, text, text_input};

use super::{
    CARET_TAP_MAX_SECS, FieldTouchEffect, FieldTouchEvent, FieldTouchState, step_field_touch,
};

fn range_snap(x0: f32, x1: f32, rev: u64) -> TouchSelectionSnapshot {
    TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldRange,
        start: HandleAnchor { x: x0, top: 40.0, bottom: 60.0, visible: true },
        end: Some(HandleAnchor { x: x1, top: 40.0, bottom: 60.0, visible: true }),
        content_rect: [x0, 40.0, x1, 60.0],
        editable: true,
        can_copy: true,
        can_select_all: true,
        revision: rev,
    }
}

fn caret_snap(x: f32, rev: u64) -> TouchSelectionSnapshot {
    TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldCaret,
        end: None,
        can_copy: false,
        ..range_snap(x, x, rev)
    }
}

fn began(id: u64, x: f32, y: f32, time_secs: f64, menu_visible: bool) -> FieldTouchEvent {
    FieldTouchEvent::TouchBegan {
        id,
        x,
        y,
        time_secs,
        menu_visible,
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

fn sync_rt<S: 'static>(rt: &mut Runtime<S>, ft: &mut FieldTouchState) -> Vec<FieldTouchEffect> {
    let menu = rt.core_mut().take_text_menu();
    step_field_touch(
        ft,
        FieldTouchEvent::Sync {
            snapshot: rt.core().touch_selection_snapshot(),
            focus_gen: rt.core().focus_gen(),
            menu_opened: menu.is_some(),
        },
    )
    .into_iter()
    .collect()
}

fn sync_snap(snapshot: Option<TouchSelectionSnapshot>, focus_gen: u64) -> FieldTouchEvent {
    FieldTouchEvent::Sync { snapshot, focus_gen, menu_opened: false }
}

fn apply_menu_request<S: 'static>(rt: &mut Runtime<S>, effs: &[FieldTouchEffect]) -> bool {
    if !effs.contains(&FieldTouchEffect::RequestEditMenu) {
        return false;
    }
    let opened = {
        let (core, mut app) = rt.split_mut();
        core.open_selection_text_menu(&mut app)
    };
    opened && rt.core_mut().take_text_menu().is_some()
}

#[test]
fn double_tap_then_third_touch_began_before_frame_selects_paragraph_in_field() {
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
        S { draft: TextEdit::new("alpha bravo extraordinarily\ndelta echo") },
        view,
        (400.0, 240.0),
        Env::new(true, 2.0),
    );
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    let wr = rt.core().text_range_rects("draft", 12..27)[0];
    let (wx, wy) = (wr[0] + wr[2] * 0.5, wr[1] + wr[3] * 0.5);
    let mut ft = FieldTouchState::default();

    // Tap 1 and Tap 2 lift, then Tap 3 touches down BEFORE the frame that commits Tap 2 runs.
    for (id, t0) in [(1, 1.0), (2, 1.15)] {
        let _ = step_field_touch(&mut ft, began(id, wx, wy, t0, false));
        rt.frame.test_clock_mut().unwrap().seek(t0);
        rt.touch(id, TouchPhase::Started, wx, wy, t0);
        let t1 = t0 + 0.03;
        let _ = step_field_touch(&mut ft, ended(id, wx, wy, t1));
        rt.frame.test_clock_mut().unwrap().seek(t1);
        rt.touch(id, TouchPhase::Ended, wx, wy, t1);
    }

    let _ = step_field_touch(&mut ft, began(3, wx, wy, 1.30, false));
    rt.frame.test_clock_mut().unwrap().seek(1.30);
    rt.touch(3, TouchPhase::Started, wx, wy, 1.30);

    // Frame commits Tap 2's word selection while finger 3 is already down: menu must be deferred.
    rt.frame.test_clock_mut().unwrap().seek(1.32);
    rt.frame(0.02);
    assert_eq!(rt.state.draft.selected(), "extraordinarily");
    let mid_effs = sync_rt(&mut rt, &mut ft);
    assert!(
        !mid_effs.contains(&FieldTouchEffect::RequestEditMenu),
        "must not request edit menu while finger 3 is down: {mid_effs:?}"
    );
    assert!(!apply_menu_request(&mut rt, &mid_effs));

    // Safeguard: even if a host opens and takes a native text menu directly while finger 3 is
    // down, the field's multi-tap press run must stay intact.
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.open_selection_text_menu(&mut app));
    }
    assert!(rt.core_mut().take_text_menu().is_some());

    // Lifting finger 3 counts as tap 3 (paragraph) and requests the edit menu once.
    let _ = step_field_touch(&mut ft, ended(3, wx, wy, 1.34));
    rt.frame.test_clock_mut().unwrap().seek(1.34);
    rt.touch(3, TouchPhase::Ended, wx, wy, 1.34);
    rt.frame(0.02);
    assert_eq!(
        rt.state.draft.selected().trim_end_matches('\n'),
        "alpha bravo extraordinarily"
    );
    let end_effs = sync_rt(&mut rt, &mut ft);
    assert!(end_effs.contains(&FieldTouchEffect::RequestEditMenu));
    assert!(apply_menu_request(&mut rt, &end_effs));
}

#[test]
fn double_tap_then_third_touch_began_before_frame_selects_paragraph_in_selectable_text() {
    fn view(_: &(), _cx: &mut Cx<()>) -> El {
        col().size(400.0, 240.0).child(
            text("alpha bravo extraordinarily\ndelta echo")
                .font(TextStyle::new(16.0, 400.0).lh(22.0))
                .key("sel")
                .selectable(true),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 240.0), Env::new(true, 2.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    let r = rt.presented("sel").expect("sel box").0;
    let (wx, wy) = (r[0] + 12.0, r[1] + 11.0);
    let mut ft = FieldTouchState::default();

    for (id, t0) in [(1, 1.0), (2, 1.15)] {
        let _ = step_field_touch(&mut ft, began(id, wx, wy, t0, false));
        rt.frame.test_clock_mut().unwrap().seek(t0);
        rt.touch(id, TouchPhase::Started, wx, wy, t0);
        let t1 = t0 + 0.03;
        let _ = step_field_touch(&mut ft, ended(id, wx, wy, t1));
        rt.frame.test_clock_mut().unwrap().seek(t1);
        rt.touch(id, TouchPhase::Ended, wx, wy, t1);
    }

    let _ = step_field_touch(&mut ft, began(3, wx, wy, 1.30, false));
    rt.frame.test_clock_mut().unwrap().seek(1.30);
    rt.touch(3, TouchPhase::Started, wx, wy, 1.30);

    rt.frame.test_clock_mut().unwrap().seek(1.32);
    rt.frame(0.02);
    assert_eq!(rt.selected_text().as_deref(), Some("alpha"));
    let mid_effs = sync_rt(&mut rt, &mut ft);
    assert!(!mid_effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Safeguard: opening/taking a native text menu directly must not clear `selectable.presses`.
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.open_selection_text_menu(&mut app));
    }
    assert!(rt.core_mut().take_text_menu().is_some());

    let _ = step_field_touch(&mut ft, ended(3, wx, wy, 1.34));
    rt.frame.test_clock_mut().unwrap().seek(1.34);
    rt.touch(3, TouchPhase::Ended, wx, wy, 1.34);
    rt.frame(0.02);
    assert_eq!(
        rt.selected_text().as_deref().map(|s| s.trim_end_matches('\n')),
        Some("alpha bravo extraordinarily")
    );
    let end_effs = sync_rt(&mut rt, &mut ft);
    assert!(end_effs.contains(&FieldTouchEffect::RequestEditMenu));
}

#[test]
fn double_tap_then_third_touch_on_button_before_frame_fires_button() {
    #[derive(Default)]
    struct S {
        draft: TextEdit,
        pressed: u32,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let st = TextStyle::new(16.0, 400.0).lh(22.0);
        col()
            .size(400.0, 240.0)
            .child(
                text_input(&s.draft, st)
                    .key("draft")
                    .label("Draft")
                    .w(360.0)
                    .h(48.0)
                    .on_edit(|s: &mut S| &mut s.draft),
            )
            .child(
                el().key("btn")
                    .label("Go")
                    .size(120.0, 44.0)
                    .on_press(|s: &mut S| s.pressed += 1),
            )
    }

    let mut rt = Runtime::new(
        S { draft: TextEdit::new("alpha bravo"), pressed: 0 },
        view,
        (400.0, 240.0),
        Env::new(true, 2.0),
    );
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    let wr = rt.core().text_range_rects("draft", 0..5)[0];
    let (wx, wy) = (wr[0] + wr[2] * 0.5, wr[1] + wr[3] * 0.5);
    let br = rt.presented("btn").expect("btn box").0;
    let (bx, by) = (br[0] + br[2] * 0.5, br[1] + br[3] * 0.5);
    let mut ft = FieldTouchState::default();

    for (id, t0) in [(1, 1.0), (2, 1.15)] {
        let _ = step_field_touch(&mut ft, began(id, wx, wy, t0, false));
        rt.frame.test_clock_mut().unwrap().seek(t0);
        rt.touch(id, TouchPhase::Started, wx, wy, t0);
        let t1 = t0 + 0.03;
        let _ = step_field_touch(&mut ft, ended(id, wx, wy, t1));
        rt.frame.test_clock_mut().unwrap().seek(t1);
        rt.touch(id, TouchPhase::Ended, wx, wy, t1);
    }

    // Third touch lands on the button before Tap 2's frame runs.
    let _ = step_field_touch(&mut ft, began(3, bx, by, 1.30, false));
    rt.frame.test_clock_mut().unwrap().seek(1.30);
    rt.touch(3, TouchPhase::Started, bx, by, 1.30);

    rt.frame.test_clock_mut().unwrap().seek(1.32);
    rt.frame(0.02);
    let mid_effs = sync_rt(&mut rt, &mut ft);
    assert!(!mid_effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Safeguard: even if a native text menu is opened and taken while the button is held, the
    // held press must not be dropped.
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.open_selection_text_menu(&mut app));
    }
    assert!(rt.core_mut().take_text_menu().is_some());

    let _ = step_field_touch(&mut ft, ended(3, bx, by, 1.34));
    rt.frame.test_clock_mut().unwrap().seek(1.34);
    rt.touch(3, TouchPhase::Ended, bx, by, 1.34);
    rt.frame(0.02);
    assert_eq!(rt.state.pressed, 1, "button press held across menu open must fire");
}

#[test]
fn multi_tap_uses_event_input_clock_when_handled_late() {
    #[derive(Default)]
    struct S {
        draft: TextEdit,
        doubles: u32,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let st = TextStyle::new(16.0, 400.0).lh(22.0);
        col()
            .size(400.0, 260.0)
            .child(
                text_input(&s.draft, st)
                    .key("draft")
                    .label("Draft")
                    .w(360.0)
                    .h(80.0)
                    .on_edit(|s: &mut S| &mut s.draft),
            )
            .child(
                text("one two three\nfour five")
                    .font(st)
                    .key("sel")
                    .selectable(true),
            )
            .child(
                el().key("dbl")
                    .label("Double")
                    .size(120.0, 44.0)
                    .on_double_press(|s: &mut S| s.doubles += 1),
            )
    }

    let mut rt = Runtime::new(
        S { draft: TextEdit::new("alpha bravo charlie\ndelta echo"), doubles: 0 },
        view,
        (400.0, 260.0),
        Env::new(true, 2.0),
    );
    let wall_start = crate::time::now();
    rt.wall_start = Some(wall_start);
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.frame(0.0);

    let scoped_tap = |rt: &mut Runtime<S>, id: u64, x: f32, y: f32, event_ms: u64, handled_s: f64| {
        let down_at = wall_start + Duration::from_millis(event_ms);
        let up_at = wall_start + Duration::from_millis(event_ms + 30);
        rt.frame.test_clock_mut().unwrap().seek(handled_s);
        {
            let _scope = crate::input::time::scope(Some(down_at));
            rt.touch(id, TouchPhase::Started, x, y, event_ms as f64 / 1000.0);
        }
        rt.frame.test_clock_mut().unwrap().seek(handled_s + 0.02);
        {
            let _scope = crate::input::time::scope(Some(up_at));
            rt.touch(id, TouchPhase::Ended, x, y, (event_ms + 30) as f64 / 1000.0);
        }
        rt.frame(0.02);
    };

    // 1. Text field: event times 0.2 s apart, handled 0.7 s apart (past 0.5 s limit) -> triple tap.
    let wr = rt.core().text_range_rects("draft", 0..5)[0];
    let (wx, wy) = (wr[0] + wr[2] * 0.5, wr[1] + wr[3] * 0.5);
    scoped_tap(&mut rt, 1, wx, wy, 100, 1.0);
    scoped_tap(&mut rt, 2, wx, wy, 300, 1.7);
    scoped_tap(&mut rt, 3, wx, wy, 500, 2.4);
    assert_eq!(rt.state.draft.selected().trim_end_matches('\n'), "alpha bravo charlie");

    // 2. Selectable text: same delayed handling -> triple tap selects the paragraph.
    let sr = rt.presented("sel").expect("sel box").0;
    let (sx, sy) = (sr[0] + 10.0, sr[1] + 11.0);
    scoped_tap(&mut rt, 4, sx, sy, 2000, 5.0);
    scoped_tap(&mut rt, 5, sx, sy, 2200, 5.7);
    scoped_tap(&mut rt, 6, sx, sy, 2400, 6.4);
    assert_eq!(
        rt.selected_text().as_deref().map(|s| s.trim_end_matches('\n')),
        Some("one two three")
    );

    // 3. `on_double_press`: two taps 0.2 s apart by event time, handled 0.7 s apart -> pairs.
    let dr = rt.presented("dbl").expect("dbl box").0;
    let (dx, dy) = (dr[0] + dr[2] * 0.5, dr[1] + dr[3] * 0.5);
    scoped_tap(&mut rt, 7, dx, dy, 4000, 10.0);
    scoped_tap(&mut rt, 8, dx, dy, 4200, 10.7);
    assert_eq!(rt.state.doubles, 1);
}

#[test]
fn scroll_restores_dismissed_range_menu_after_lift() {
    #[derive(Default)]
    struct S {
        draft: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let st = TextStyle::new(16.0, 400.0).lh(22.0);
        col()
            .key("scroller")
            .size(360.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .w(360.0)
                    .child(
                        text_input(&s.draft, st)
                            .key("draft")
                            .label("Draft")
                            .w(320.0)
                            .h(60.0)
                            .on_edit(|s: &mut S| &mut s.draft),
                    )
                    .child(el().key("spacer").size(320.0, 600.0)),
            )
    }

    let mut rt = Runtime::new(
        S { draft: TextEdit::new("alpha bravo charlie") },
        view,
        (360.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    // Double-tap "alpha" to select it and open the native edit menu.
    let wr = rt.core().text_range_rects("draft", 0..5)[0];
    let (wx, wy) = (wr[0] + wr[2] * 0.5, wr[1] + wr[3] * 0.5);
    let mut ft = FieldTouchState::default();
    for (id, t0) in [(1, 1.0), (2, 1.15)] {
        let _ = step_field_touch(&mut ft, began(id, wx, wy, t0, false));
        rt.frame.test_clock_mut().unwrap().seek(t0);
        rt.touch(id, TouchPhase::Started, wx, wy, t0);
        let t1 = t0 + 0.03;
        let _ = step_field_touch(&mut ft, ended(id, wx, wy, t1));
        rt.frame.test_clock_mut().unwrap().seek(t1);
        rt.touch(id, TouchPhase::Ended, wx, wy, t1);
        rt.frame(0.02);
        let effs = sync_rt(&mut rt, &mut ft);
        let _ = apply_menu_request(&mut rt, &effs);
    }
    assert_eq!(rt.state.draft.selected(), "alpha");
    assert!(rt.core().front_is_text_menu(), "menu should be open after double tap");

    // Scroll vertically starting on the spacer: touch-down dismisses the menu, selection stays.
    let _ = step_field_touch(&mut ft, began(3, 180.0, 150.0, 2.0, true));
    rt.frame.test_clock_mut().unwrap().seek(2.0);
    rt.touch(3, TouchPhase::Started, 180.0, 150.0, 2.0);
    assert!(!rt.core().front_is_text_menu(), "touch-down dismisses front text menu");

    let _ = step_field_touch(&mut ft, FieldTouchEvent::TouchMoved { id: 3, x: 180.0, y: 120.0 });
    rt.frame.test_clock_mut().unwrap().seek(2.05);
    rt.touch(3, TouchPhase::Moved, 180.0, 120.0, 2.05);
    rt.frame(0.02);
    let mid_effs = sync_rt(&mut rt, &mut ft);
    assert!(!mid_effs.contains(&FieldTouchEffect::RequestEditMenu), "no menu while scrolling");

    let _ = step_field_touch(&mut ft, ended(3, 180.0, 120.0, 2.10));
    rt.frame.test_clock_mut().unwrap().seek(2.10);
    rt.touch(3, TouchPhase::Ended, 180.0, 120.0, 2.10);
    rt.frame(0.02);
    assert_eq!(rt.state.draft.selected(), "alpha");
    let end_effs = sync_rt(&mut rt, &mut ft);
    assert!(
        end_effs.contains(&FieldTouchEffect::RequestEditMenu),
        "menu dismissed by scroll must return after lift: {end_effs:?}"
    );
}

#[test]
fn two_fingers_wait_for_last_lift_and_cancelled_touch_restores_visible_menu() {
    let mut state = FieldTouchState::default();
    let _ = step_field_touch(&mut state, sync_snap(Some(range_snap(50.0, 150.0, 1)), 1));

    // Two fingers down while menu is visible; lifting finger 2 must NOT open the menu while
    // finger 1 is still down.
    let _ = step_field_touch(&mut state, began(1, 200.0, 100.0, 1.0, true));
    let _ = step_field_touch(&mut state, began(2, 240.0, 100.0, 1.02, false));
    let _ = step_field_touch(&mut state, ended(2, 240.0, 100.0, 1.05));
    let effs: Vec<_> = step_field_touch(&mut state, sync_snap(Some(range_snap(50.0, 150.0, 2)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Lifting finger 1 lets the deferred menu request fire once.
    let _ = step_field_touch(&mut state, ended(1, 200.0, 100.0, 1.10));
    let effs: Vec<_> = step_field_touch(&mut state, sync_snap(Some(range_snap(50.0, 150.0, 2)), 1))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // A cancelled touch that dismissed a visible menu restores it when the range is unchanged.
    let _ = step_field_touch(&mut state, began(3, 200.0, 100.0, 2.0, true));
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchCancelled { id: 3 });
    let effs: Vec<_> = step_field_touch(&mut state, sync_snap(Some(range_snap(50.0, 150.0, 2)), 1))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Finishing a handle drag while a second finger is still down defers RequestEditMenu until
    // the second finger lifts.
    let _ = step_field_touch(&mut state, began(4, 150.0, 60.0, 3.0, true));
    let _ = step_field_touch(&mut state, FieldTouchEvent::TouchMoved { id: 4, x: 180.0, y: 60.0 });
    let _ = step_field_touch(&mut state, began(5, 250.0, 120.0, 3.05, false));
    let effs: Vec<_> = step_field_touch(&mut state, ended(4, 180.0, 60.0, 3.10)).into_iter().collect();
    assert!(effs.contains(&FieldTouchEffect::ReleaseHandle));
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));
    let _ = step_field_touch(&mut state, ended(5, 250.0, 120.0, 3.15));
    let effs: Vec<_> = step_field_touch(&mut state, sync_snap(Some(range_snap(50.0, 180.0, 2)), 1))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::RequestEditMenu));

    // `clear_pending_menu` (e.g. typing) drops a deferred menu request.
    let _ = step_field_touch(&mut state, began(6, 200.0, 100.0, 4.0, true));
    state.clear_pending_menu();
    let _ = step_field_touch(&mut state, ended(6, 200.0, 100.0, 4.05));
    let effs: Vec<_> = step_field_touch(&mut state, sync_snap(Some(range_snap(50.0, 180.0, 2)), 1))
        .into_iter()
        .collect();
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));

    // Collapsing the range clears the deferred request and hides the menu.
    let _ = step_field_touch(&mut state, began(7, 100.0, 50.0, 5.0, true));
    let _ = step_field_touch(&mut state, ended(7, 100.0, 50.0, 5.05));
    let effs: Vec<_> = step_field_touch(&mut state, sync_snap(Some(caret_snap(100.0, 3)), 1))
        .into_iter()
        .collect();
    assert!(effs.contains(&FieldTouchEffect::HideEditMenu));
    assert!(!effs.contains(&FieldTouchEffect::RequestEditMenu));
}

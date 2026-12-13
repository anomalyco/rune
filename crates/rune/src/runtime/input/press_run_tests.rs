use super::*;
use crate::runtime::input::pointer::TOUCH_MULTI_TAP_SLOP;
use crate::runtime::input::touch_machine::TOUCH_SLOP;
use crate::{PointerButton, TextEdit, TextStyle, col, el, row, text_input};

fn touch_tap<S: 'static>(rt: &mut Runtime<S>, id: u64, down: (f32, f32), up: (f32, f32), t: f64) {
    rt.frame.test_clock_mut().unwrap().seek(t);
    rt.touch(id, TouchPhase::Started, down.0, down.1, t);
    if up != down {
        rt.touch(id, TouchPhase::Moved, up.0, up.1, t + 0.01);
    }
    rt.frame.test_clock_mut().unwrap().seek(t + 0.02);
    rt.touch(id, TouchPhase::Ended, up.0, up.1, t + 0.02);
    rt.frame(0.0);
}

fn mouse_click<S: 'static>(rt: &mut Runtime<S>, pt: (f32, f32), t: f64) {
    rt.frame.test_clock_mut().unwrap().seek(t);
    rt.pointer_move(pt.0, pt.1);
    rt.pointer_down(pt.0, pt.1);
    rt.frame.test_clock_mut().unwrap().seek(t + 0.02);
    rt.pointer_up(pt.0, pt.1);
    rt.frame(0.0);
}

#[test]
fn presses_on_one_element_close_in_time_and_place_count_up() {
    let mut run = PressRun::default();
    assert_eq!(run.press("a", 0.0, (10.0, 10.0), 0.5, false), 1);
    assert_eq!(run.press("a", 0.3, (12.0, 9.0), 0.5, false), 2);
    assert_eq!(run.press("a", 0.6, (13.0, 9.0), 0.5, false), 3, "the interval runs from the last press, not the first");
}

#[test]
fn another_element_a_late_press_or_a_far_one_starts_again() {
    let mut run = PressRun::default();
    run.press("a", 0.0, (10.0, 10.0), 0.5, false);
    assert_eq!(run.press("b", 0.1, (10.0, 10.0), 0.5, false), 1);
    assert_eq!(run.press("b", 0.7, (10.0, 10.0), 0.5, false), 1);
    assert_eq!(run.press("b", 0.8, (10.0 + CLICK_SLOP + 1.0, 10.0), 0.5, false), 1);
}

#[test]
fn clearing_or_moving_away_ends_the_run() {
    let mut run = PressRun::default();
    run.press("a", 0.0, (0.0, 0.0), 0.5, false);
    run.keep_on(Some("a"));
    assert_eq!(run.press("a", 0.1, (0.0, 0.0), 0.5, false), 2);
    run.keep_on(Some("b"));
    assert_eq!(run.press("a", 0.2, (0.0, 0.0), 0.5, false), 1);
    run.clear();
    assert_eq!(run.press("a", 0.3, (0.0, 0.0), 0.5, false), 1);
}

#[test]
fn press_button_counts_per_button_and_resets_when_switching_buttons() {
    let mut run = PressRun::default();
    for button in [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Middle,
        PointerButton::Back,
    ] {
        run.clear();
        assert_eq!(run.press_button("canvas", button, 0.0, (10.0, 10.0), 0.5, false), 1, "{button:?}");
        assert_eq!(run.press_button("canvas", button, 0.2, (12.0, 11.0), 0.5, false), 2, "{button:?}");
        assert_eq!(run.press_button("canvas", button, 0.4, (14.0, 12.0), 0.5, false), 3, "{button:?}");
    }

    run.clear();
    assert_eq!(run.press_button("canvas", PointerButton::Primary, 0.0, (10.0, 10.0), 0.5, false), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Secondary, 0.1, (10.0, 10.0), 0.5, false), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Primary, 0.2, (10.0, 10.0), 0.5, false), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Middle, 0.3, (10.0, 10.0), 0.5, false), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Middle, 0.4, (10.0, 10.0), 0.5, false), 2);
    assert_eq!(run.press_button("canvas", PointerButton::Secondary, 0.45, (10.0, 10.0), 0.5, false), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Secondary, 0.5, (10.0, 10.0), 0.5, false), 2);
    assert_eq!(run.press_button("canvas", PointerButton::Middle, 0.55, (10.0, 10.0), 0.5, false), 1);
}

#[test]
fn press_button_resets_on_element_time_and_distance_expiry() {
    let mut run = PressRun::default();
    for button in [PointerButton::Secondary, PointerButton::Middle] {
        run.clear();
        assert_eq!(run.press_button("a", button, 0.0, (10.0, 10.0), 0.3, false), 1);
        assert_eq!(run.press_button("b", button, 0.1, (10.0, 10.0), 0.3, false), 1);
        assert_eq!(run.press_button("b", button, 0.45, (10.0, 10.0), 0.3, false), 1);
        assert_eq!(run.press_button("b", button, 0.55, (10.0 + CLICK_SLOP, 10.0), 0.3, false), 2);
        assert_eq!(run.press_button("b", button, 0.65, (10.0 + 2.0 * CLICK_SLOP + 0.5, 10.0), 0.3, false), 1);
    }
}

#[test]
fn touch_uses_euclidean_multi_tap_and_drag_slops_while_mouse_keeps_click_slop() {
    let origin = (100.0, 100.0);
    // Multi-tap slop: mouse uses per-axis CLICK_SLOP (4.0), touch uses Euclidean TOUCH_MULTI_TAP_SLOP (40.0).
    assert!(within_slop(origin, (100.0 + CLICK_SLOP, 100.0 + CLICK_SLOP), false));
    assert!(!within_slop(origin, (100.0 + CLICK_SLOP + 0.5, 100.0), false));
    assert!(within_slop(origin, (100.0 + 20.0, 100.0), true));
    assert!(within_slop(origin, (100.0 + TOUCH_MULTI_TAP_SLOP, 100.0), true));
    assert!(within_slop(origin, (100.0 + 24.0, 100.0 + 32.0), true), "3-4-5 diagonal == 40.0 pt");
    assert!(!within_slop(origin, (100.0 + 30.0, 100.0 + 30.0), true), "hypot(30, 30) ~= 42.43 > 40.0");
    assert!(!within_slop(origin, (100.0 + TOUCH_MULTI_TAP_SLOP + 0.5, 100.0), true));
    assert!(!within_slop(origin, (f32::NAN, 100.0), true));
    assert!(!within_slop(origin, (f32::NAN, 100.0), false));

    // In-contact drag slop: mouse uses per-axis CLICK_SLOP (4.0), touch uses Euclidean TOUCH_SLOP (8.0).
    assert!(within_drag_slop(origin, (100.0 + CLICK_SLOP, 100.0 + CLICK_SLOP), false));
    assert!(!within_drag_slop(origin, (100.0 + 6.0, 100.0), false));
    assert!(within_drag_slop(origin, (100.0 + 6.0, 100.0), true));
    assert!(within_drag_slop(origin, (100.0 + TOUCH_SLOP, 100.0), true));
    assert!(!within_drag_slop(origin, (100.0 + 6.0, 100.0 + 6.0), true), "hypot(6, 6) ~= 8.49 > 8.0");
    assert!(!within_drag_slop(origin, (f32::NAN, 100.0), true));

    // PressRun counts touch double- and triple-taps beyond CLICK_SLOP, rejects past TOUCH_MULTI_TAP_SLOP,
    // and never pairs a touch tap with a mouse click.
    let mut run = PressRun::default();
    assert_eq!(run.press("box", 0.0, (100.0, 100.0), 0.3, true), 1);
    assert_eq!(run.press("box", 0.1, (124.0, 132.0), 0.3, true), 2);
    assert_eq!(run.press("box", 0.2, (144.0, 132.0), 0.3, true), 3);
    assert_eq!(run.press("box", 0.3, (174.0, 162.0), 0.3, true), 1, "diagonal > TOUCH_MULTI_TAP_SLOP resets");
    assert_eq!(run.press("box", 0.35, (174.0, 162.0), 0.3, false), 1, "touch -> mouse resets");
    assert_eq!(run.press("box", 0.4, (174.0, 162.0), 0.3, true), 1, "mouse -> touch resets");
}

#[test]
fn runtime_double_press_and_drag_clicks_respect_touch_and_mouse_slops() {
    #[derive(Default)]
    struct S {
        down_clicks: Vec<(u32, bool)>,
        doubles: Vec<bool>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad")
            .size(300.0, 200.0)
            .on_drag(|s: &mut S, d: &mut Drag, _| {
                if d.phase == Phase::Down {
                    s.down_clicks.push((d.clicks, d.touch()));
                }
            })
            .on_double_press(|s: &mut S, tx: &mut crate::Tx| s.doubles.push(tx.touch_tap()))
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.double_click_interval = 0.3;
    rt.frame(0.0);

    // Touch double-tap with 20 pt separation (> CLICK_SLOP = 4, <= TOUCH_MULTI_TAP_SLOP = 40)
    // and 6 pt in-contact wobble (<= TOUCH_SLOP = 8), followed by triple-tap +20 pt further.
    touch_tap(&mut rt, 1, (50.0, 60.0), (56.0, 60.0), 0.0);
    touch_tap(&mut rt, 2, (70.0, 60.0), (75.0, 60.0), 0.1);
    touch_tap(&mut rt, 3, (90.0, 60.0), (90.0, 60.0), 0.2);
    assert_eq!(rt.state.down_clicks, vec![(1, true), (2, true), (3, true)]);
    assert_eq!(rt.state.doubles, vec![true]);

    // Diagonal touch step of (30, 30) ~= 42.43 pt (> 40.0 pt) resets to single tap and does not double-press.
    rt.state.down_clicks.clear();
    rt.state.doubles.clear();
    touch_tap(&mut rt, 4, (120.0, 90.0), (120.0, 90.0), 0.3);
    assert_eq!(rt.state.down_clicks, vec![(1, true)]);
    assert!(rt.state.doubles.is_empty());

    // Mixed modality: mouse click at identical point immediately after touch tap does not pair.
    rt.state.down_clicks.clear();
    mouse_click(&mut rt, (120.0, 90.0), 0.35);
    assert_eq!(rt.state.down_clicks, vec![(1, false)]);
    assert!(rt.state.doubles.is_empty());

    // Mouse double-click still uses 4.0 pt per-axis CLICK_SLOP.
    rt.state.down_clicks.clear();
    mouse_click(&mut rt, (120.0 + CLICK_SLOP + 1.0, 90.0), 0.4);
    assert_eq!(rt.state.down_clicks, vec![(1, false)], "mouse > CLICK_SLOP resets");
    assert!(rt.state.doubles.is_empty());

    mouse_click(&mut rt, (120.0 + 2.0 * CLICK_SLOP + 1.0, 90.0 + CLICK_SLOP), 0.45);
    assert_eq!(rt.state.down_clicks, vec![(1, false), (2, false)], "mouse at exact CLICK_SLOP pairs");
    assert_eq!(rt.state.doubles, vec![false]);
}

#[test]
fn runtime_text_input_multitap_respects_touch_and_mouse_slops() {
    struct Doc {
        edit: TextEdit,
        clicks: Vec<u32>,
    }

    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(480.0, 80.0).child(
            text_input(&s.edit, style)
                .key("field")
                .label("Field")
                .trailing_space_on_double_click(false)
                .w_full()
                .h(36.0)
                .on_edit(|s: &mut Doc| &mut s.edit)
                .on_input_press(|s: &mut Doc, press, _| {
                    s.clicks.push(press.clicks());
                    false
                }),
        )
    }

    let content = "abcdefghijklmnopqrstuvwxyz alpha";
    let mut rt = Runtime::new(
        Doc { edit: TextEdit::new(content), clicks: Vec::new() },
        view,
        (480.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.double_click_interval = 0.3;
    rt.frame(0.0);

    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect;
    let x0 = r[0] + 16.0;
    let y = r[1] + r[3] * 0.5;

    // Touch double-tap (+20 pt) selects word; triple-tap (+16 pt) selects line.
    touch_tap(&mut rt, 1, (x0, y), (x0, y), 0.0);
    assert_eq!(rt.state.edit.anchor, rt.state.edit.focus, "single tap places caret");
    touch_tap(&mut rt, 2, (x0 + 20.0, y), (x0 + 20.0, y), 0.1);
    assert_eq!(rt.state.edit.selected(), "abcdefghijklmnopqrstuvwxyz", "touch double-tap within slop selects word");
    touch_tap(&mut rt, 3, (x0 + 36.0, y), (x0 + 36.0, y), 0.2);
    assert_eq!(rt.state.edit.selected(), content, "touch triple-tap within slop selects line");

    // Touch tap > TOUCH_MULTI_TAP_SLOP (+45 pt) resets to single-tap caret.
    touch_tap(&mut rt, 4, (x0 + 81.0, y), (x0 + 81.0, y), 0.3);
    assert_eq!(rt.state.edit.anchor, rt.state.edit.focus, "touch past TOUCH_MULTI_TAP_SLOP resets");
    // Mouse click at the same point immediately after a touch tap must not pair.
    mouse_click(&mut rt, (x0 + 81.0, y), 0.35);
    assert_eq!(rt.state.edit.anchor, rt.state.edit.focus, "touch -> mouse resets");
    assert_eq!(rt.state.clicks, vec![1, 2, 3, 1, 1]);

    // Mouse double-click > CLICK_SLOP (+5 pt) resets; at CLICK_SLOP (+4 pt) selects word.
    rt.state.clicks.clear();
    mouse_click(&mut rt, (x0, y), 1.0);
    mouse_click(&mut rt, (x0 + CLICK_SLOP + 1.0, y), 1.1);
    assert_eq!(rt.state.edit.anchor, rt.state.edit.focus, "mouse past CLICK_SLOP resets");
    mouse_click(&mut rt, (x0 + 2.0 * CLICK_SLOP + 1.0, y), 1.2);
    assert_eq!(rt.state.edit.selected(), "abcdefghijklmnopqrstuvwxyz", "mouse within CLICK_SLOP selects word");
    assert_eq!(rt.state.clicks, vec![1, 1, 2]);
}

#[test]
fn runtime_selectable_text_multitap_respects_touch_and_mouse_slops() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(480.0, 100.0).child(
            crate::text("abcdefghijklmnopqrstuvwxyz alpha\nsecond paragraph line")
                .key("doc")
                .font(style)
                .w_full()
                .h(60.0)
                .selectable(true)
                .trailing_space_on_double_click(false),
        )
    }

    let mut rt = Runtime::new((), view, (480.0, 100.0), Env::new(true, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.double_click_interval = 0.3;
    rt.frame(0.0);

    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("doc")).unwrap().rect;
    let x0 = r[0] + 16.0;
    let y = r[1] + 10.0;

    // Touch double-tap (+20 pt) selects word; triple-tap (+16 pt) selects first paragraph.
    touch_tap(&mut rt, 1, (x0, y), (x0, y), 0.0);
    assert_eq!(rt.selected_text(), None);
    touch_tap(&mut rt, 2, (x0 + 20.0, y), (x0 + 20.0, y), 0.1);
    assert_eq!(rt.selected_text().as_deref(), Some("abcdefghijklmnopqrstuvwxyz"));
    touch_tap(&mut rt, 3, (x0 + 36.0, y), (x0 + 36.0, y), 0.2);
    let para = rt.selected_text().expect("touch triple-tap selects paragraph");
    assert!(para.starts_with("abcdefghijklmnopqrstuvwxyz alpha") && !para.contains("second"), "got {para:?}");

    // Touch tap > TOUCH_MULTI_TAP_SLOP (+45 pt) resets to collapsed caret.
    touch_tap(&mut rt, 4, (x0 + 81.0, y), (x0 + 81.0, y), 0.3);
    assert_eq!(rt.selected_text(), None);

    // Mouse click > CLICK_SLOP (+5 pt) does not word-select; +4 pt does.
    mouse_click(&mut rt, (x0, y), 1.0);
    mouse_click(&mut rt, (x0 + CLICK_SLOP + 1.0, y), 1.1);
    assert_eq!(rt.selected_text(), None);
    mouse_click(&mut rt, (x0 + 2.0 * CLICK_SLOP + 1.0, y), 1.2);
    assert_eq!(rt.selected_text().as_deref(), Some("abcdefghijklmnopqrstuvwxyz"));
}

#[test]
fn runtime_titlebar_double_tap_respects_touch_and_mouse_slops() {
    fn region_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(440.0, 200.0).child(row().key("bar").size(440.0, 80.0).window_drag())
    }

    let mut rt = Runtime::new((), region_view, (440.0, 200.0), Env::default());
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.double_click_interval = 0.3;
    rt.frame(0.0);

    // Touch double-tap separated by (24, 32) == 40.0 pt (TOUCH_MULTI_TAP_SLOP) emits DoubleClick.
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    assert_eq!(rt.take_titlebar_action(), None);
    rt.touch(1, TouchPhase::Ended, 100.0, 20.0, 0.02);
    rt.frame.test_clock_mut().unwrap().seek(0.12);
    rt.touch(2, TouchPhase::Started, 124.0, 52.0, 0.12);
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    rt.touch(2, TouchPhase::Ended, 124.0, 52.0, 0.14);

    // Touch second tap 45 pt away (> TOUCH_MULTI_TAP_SLOP) does not emit DoubleClick.
    rt.frame.test_clock_mut().unwrap().seek(1.0);
    rt.touch(3, TouchPhase::Started, 100.0, 20.0, 1.0);
    assert_eq!(rt.take_titlebar_action(), None);
    rt.touch(3, TouchPhase::Ended, 100.0, 20.0, 1.02);
    rt.frame.test_clock_mut().unwrap().seek(1.12);
    rt.touch(4, TouchPhase::Started, 145.0, 20.0, 1.12);
    assert_eq!(rt.take_titlebar_action(), None, "touch > TOUCH_MULTI_TAP_SLOP must not double-click titlebar");
    rt.touch(4, TouchPhase::Ended, 145.0, 20.0, 1.14);

    // Mouse click at exact same point immediately after touch tap must not pair as DoubleClick.
    rt.frame.test_clock_mut().unwrap().seek(1.2);
    rt.pointer_down(145.0, 20.0);
    assert_ne!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    rt.pointer_up(145.0, 20.0);

    // Mouse second click past CLICK_SLOP (+5 pt) does not emit DoubleClick.
    rt.frame.test_clock_mut().unwrap().seek(1.28);
    rt.pointer_down(145.0 + CLICK_SLOP + 1.0, 20.0);
    assert_ne!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    rt.pointer_up(145.0 + CLICK_SLOP + 1.0, 20.0);

    // Native titlebar empty band uses the same touch multi-tap slop.
    fn band_view(_: &(), _: &mut Cx<()>) -> El { el().size(440.0, 200.0) }
    let mut band_rt = Runtime::new((), band_view, (440.0, 200.0), Env::default());
    band_rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    band_rt.double_click_interval = 0.3;
    band_rt.set_native_titlebar_band(60.0);
    band_rt.frame(0.0);

    band_rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    band_rt.touch(1, TouchPhase::Ended, 100.0, 20.0, 0.02);
    band_rt.frame.test_clock_mut().unwrap().seek(0.1);
    band_rt.touch(2, TouchPhase::Started, 125.0, 20.0, 0.1);
    assert_eq!(band_rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    band_rt.touch(2, TouchPhase::Ended, 125.0, 20.0, 0.12);

    band_rt.frame.test_clock_mut().unwrap().seek(1.0);
    band_rt.touch(3, TouchPhase::Started, 100.0, 20.0, 1.0);
    band_rt.touch(3, TouchPhase::Ended, 100.0, 20.0, 1.02);
    band_rt.frame.test_clock_mut().unwrap().seek(1.1);
    band_rt.touch(4, TouchPhase::Started, 145.0, 20.0, 1.1);
    assert_eq!(band_rt.take_titlebar_action(), None);
    band_rt.touch(4, TouchPhase::Ended, 145.0, 20.0, 1.12);
}

#[test]
fn double_click_interval_exposes_to_cx_and_tx_and_invalidates_memos() {
    assert!(std::mem::size_of::<crate::Tx>() <= 400, "Tx must remain <= 400 bytes");
    let default_tx = crate::Tx::default();
    assert!(default_tx.cold.is_none());
    assert_eq!(default_tx.double_click_interval(), 0.5);
    assert_eq!(default_tx.press_clicks(), 0);

    #[derive(Default)]
    struct State {
        cx_seen: std::rc::Rc<std::cell::Cell<f64>>,
        memo_builds: std::rc::Rc<std::cell::Cell<usize>>,
        tx_intervals: Vec<f64>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let interval = cx.double_click_interval();
        s.cx_seen.set(interval);
        let builds = s.memo_builds.clone();
        col().size(160.0, 80.0).child(crate::memo("dci-memo", 0u32, move || {
            builds.set(builds.get() + 1);
            el().key("btn").size(120.0, 40.0).on_press(|s: &mut State, tx: &mut crate::Tx| {
                s.tx_intervals.push(tx.double_click_interval());
            })
        }))
    }

    let mut rt = Runtime::new(State::default(), view, (160.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.cx_seen.get(), 0.5);
    assert_eq!(rt.state.memo_builds.get(), 1);
    rt.update(|s, tx| s.tx_intervals.push(tx.double_click_interval()));
    assert_eq!(rt.state.tx_intervals.pop(), Some(0.5));

    // Re-setting the same interval is a no-op and does not rebuild memos.
    assert!(!rt.core_mut().set_system_double_click_interval(0.5));
    rt.frame(0.0);
    assert_eq!(rt.state.memo_builds.get(), 1);

    // Updating to a new finite positive interval invalidates memos and updates both Cx and Tx.
    assert!(rt.core_mut().set_system_double_click_interval(0.3));
    rt.frame(0.0);
    assert_eq!(rt.state.cx_seen.get(), 0.3);
    assert_eq!(rt.state.memo_builds.get(), 2);
    rt.update(|s, tx| s.tx_intervals.push(tx.double_click_interval()));
    assert_eq!(rt.state.tx_intervals.pop(), Some(0.3));
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert_eq!(rt.state.tx_intervals.pop(), Some(0.3));
    assert!(!rt.core_mut().set_system_double_click_interval(0.3));
    rt.frame(0.0);
    assert_eq!(rt.state.memo_builds.get(), 2);

    // Non-finite, non-positive, and absurd out-of-range values (< 0.05 or > 5.0 s) sanitize back to 0.5 s.
    assert!(rt.core_mut().set_system_double_click_interval(f64::NAN));
    rt.frame(0.0);
    assert_eq!(rt.state.cx_seen.get(), 0.5);
    assert_eq!(rt.state.memo_builds.get(), 3);
    rt.update(|s, tx| s.tx_intervals.push(tx.double_click_interval()));
    assert_eq!(rt.state.tx_intervals.pop(), Some(0.5));
    for bad in [0.0, -0.25, f64::INFINITY, f64::NEG_INFINITY, 0.01, 0.049, 5.01, 100.0] {
        assert!(
            !rt.core_mut().set_system_double_click_interval(bad),
            "bad interval {bad:?} must sanitize to 0.5 without dirtying"
        );
    }

    // Boundary values 0.05 s and 5.0 s are accepted.
    assert!(rt.core_mut().set_system_double_click_interval(0.05));
    rt.frame(0.0);
    assert_eq!(rt.state.cx_seen.get(), 0.05);
    assert!(rt.core_mut().set_system_double_click_interval(5.0));
    rt.frame(0.0);
    assert_eq!(rt.state.cx_seen.get(), 5.0);
    assert!(rt.core_mut().set_system_double_click_interval(100.0));
    rt.frame(0.0);
    assert_eq!(rt.state.cx_seen.get(), 0.5);
}

#[test]
fn tx_press_clicks_counts_consecutive_pointer_presses_and_zeroes_non_pointer_handlers() {
    #[derive(Default)]
    struct State {
        events: Vec<(&'static str, u32)>,
        outside: Vec<(&'static str, u32)>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 320.0).padding(8.0).gap(6.0)
            .child(
                el().key("btn").size(140.0, 36.0)
                    .focusable(true).press_on_return()
                    .on_press(|s: &mut State, tx: &mut crate::Tx| s.events.push(("press", tx.press_clicks())))
                    .on_double_press(|s: &mut State, tx: &mut crate::Tx| s.events.push(("double", tx.press_clicks())))
                    .on_middle_press(|s: &mut State, tx: &mut crate::Tx| s.events.push(("middle", tx.press_clicks())))
                    .on_press_with(crate::Mods::ALT, |s: &mut State, tx: &mut crate::Tx| {
                        s.events.push(("mod", tx.press_clicks()));
                    })
                    .on_hover_change(|s: &mut State, _, tx| s.outside.push(("hover", tx.press_clicks()))),
            )
            .child(
                el().key("bg").size(140.0, 36.0)
                    .on_background_press(|s: &mut State, tx: &mut crate::Tx| {
                        s.events.push(("bg", tx.press_clicks()));
                    }),
            )
            .child(
                el().key("down").size(140.0, 36.0)
                    .press_on_down()
                    .on_press(|s: &mut State, tx: &mut crate::Tx| s.events.push(("down", tx.press_clicks()))),
            )
            .child(
                el().key("sec").size(140.0, 36.0)
                    .focusable(true)
                    .on_secondary_press(|s: &mut State, _, tx| s.events.push(("sec", tx.press_clicks())))
                    .on_drag(|s: &mut State, _, tx| s.outside.push(("drag", tx.press_clicks()))),
            )
            .child(
                crate::el::text("Click guide here")
                    .key("doc")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .link(crate::Link::new(6..11, "guide"))
                    .on_link(|s: &mut State, _, tx| s.events.push(("link", tx.press_clicks())))
                    .on_link_secondary(|s: &mut State, _, _, tx| s.events.push(("link_sec", tx.press_clicks()))),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 320.0), Env::new(true, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.core_mut().set_system_double_click_interval(0.3);
    rt.frame(0.0);

    let btn = rt.find("btn").unwrap();
    let bg = rt.find("bg").unwrap();
    let down = rt.find("down").unwrap();
    let sec = rt.find("sec").unwrap();
    let link = rt.core().find_link("guide").unwrap();

    // 1. on_press + on_double_press count 1, 2 (plus double=2), 3, then expire to 1.
    mouse_click(&mut rt, btn, 0.0);
    mouse_click(&mut rt, btn, 0.1);
    mouse_click(&mut rt, btn, 0.2);
    mouse_click(&mut rt, btn, 0.8);
    assert_eq!(rt.state.events, [("press", 1), ("press", 2), ("double", 2), ("press", 3), ("press", 1)]);
    rt.state.events.clear();

    // 2. on_background_press counts 1, 2, 3.
    mouse_click(&mut rt, bg, 1.5);
    mouse_click(&mut rt, bg, 1.6);
    mouse_click(&mut rt, bg, 1.7);
    assert_eq!(rt.state.events, [("bg", 1), ("bg", 2), ("bg", 3)]);
    rt.state.events.clear();

    // 3. press_on_down counts 1, 2 at down time.
    for t in [2.5, 2.6] {
        rt.frame.test_clock_mut().unwrap().seek(t);
        rt.pointer_move(down.0, down.1);
        rt.pointer_down(down.0, down.1);
        rt.frame(0.0);
        rt.pointer_up(down.0, down.1);
        rt.frame(0.0);
    }
    assert_eq!(rt.state.events, [("down", 1), ("down", 2)]);
    rt.state.events.clear();

    // 4. on_middle_press counts 1, 2.
    for t in [3.5, 3.6] {
        rt.frame.test_clock_mut().unwrap().seek(t);
        rt.button_down(btn.0, btn.1, PointerButton::Middle);
        rt.button_up(btn.0, btn.1, PointerButton::Middle);
        rt.frame(0.0);
    }
    assert_eq!(rt.state.events, [("middle", 1), ("middle", 2)]);
    rt.state.events.clear();

    // 5. on_press_with counts 1, 2 on consecutive Alt+clicks.
    for t in [4.5, 4.6] {
        rt.frame.test_clock_mut().unwrap().seek(t);
        rt.physical_input(crate::PhysicalInput::Modifiers(crate::Mods::ALT));
        rt.pointer_move(btn.0, btn.1);
        rt.pointer_down(btn.0, btn.1);
        rt.pointer_up(btn.0, btn.1);
        rt.physical_input(crate::PhysicalInput::Modifiers(crate::Mods::NONE));
        rt.frame(0.0);
    }
    assert_eq!(rt.state.events, [("mod", 1), ("mod", 2)]);
    rt.state.events.clear();

    // 6. on_secondary_press counts 1, 2 for mouse; touch secondary reports 1 and resets mouse run.
    for t in [5.5, 5.6] {
        rt.frame.test_clock_mut().unwrap().seek(t);
        rt.secondary_down(sec.0, sec.1);
        rt.secondary_up(sec.0, sec.1);
        rt.frame(0.0);
    }
    rt.frame.test_clock_mut().unwrap().seek(5.7);
    rt.core_mut().secondary_down_touch(sec.0, sec.1);
    rt.secondary_up(sec.0, sec.1);
    rt.frame(0.0);
    rt.frame.test_clock_mut().unwrap().seek(5.75);
    rt.secondary_down(sec.0, sec.1);
    rt.secondary_up(sec.0, sec.1);
    rt.frame(0.0);
    assert_eq!(rt.state.events, [("sec", 1), ("sec", 2), ("sec", 1), ("sec", 1)]);
    rt.state.events.clear();

    // 7. on_link and on_link_secondary count consecutive clicks on the link.
    mouse_click(&mut rt, link, 6.5);
    mouse_click(&mut rt, link, 6.6);
    for t in [6.7, 6.75] {
        rt.frame.test_clock_mut().unwrap().seek(t);
        rt.secondary_down(link.0, link.1);
        rt.secondary_up(link.0, link.1);
        rt.frame(0.0);
    }
    assert_eq!(rt.state.events, [("link", 1), ("link", 2), ("link_sec", 1), ("link_sec", 2)]);
    rt.state.events.clear();

    // 8. Keyboard, assistive technology, and outside press handlers all report press_clicks() == 0.
    rt.update(|s, tx| {
        s.outside.push(("update", tx.press_clicks()));
        tx.focus("btn", true);
    });
    rt.frame(0.0);
    rt.key(crate::KeyEvent { key: crate::Key::Text(" ".into()), mods: crate::Mods::default() });
    rt.frame(0.0);
    rt.key(crate::KeyEvent { key: crate::Key::Enter, mods: crate::Mods::default() });
    rt.frame(0.0);

    rt.update(|_, tx| tx.focus("sec", true));
    rt.frame(0.0);
    rt.key(crate::KeyEvent { key: crate::Key::ContextMenu, mods: crate::Mods::default() });
    rt.frame(0.0);

    let btn_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("btn")).unwrap().path.clone();
    let doc_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("doc")).unwrap().path.clone();
    rt.core_mut().queue_a11y_press(btn_path.to_string());
    rt.core_mut().queue_a11y_link(doc_path.to_string(), 0);
    assert!(rt.accessibility_action("sec", accesskit::Action::ShowContextMenu, None));
    rt.frame(0.0);
    assert_eq!(
        rt.state.events,
        [("press", 0), ("press", 0), ("sec", 0), ("press", 0), ("link", 0), ("sec", 0)]
    );

    // Drag on `sec` sees press_clicks() == 0 (it uses Drag::clicks instead).
    mouse_click(&mut rt, sec, 8.0);
    assert!(!rt.state.outside.is_empty());
    assert!(
        rt.state.outside.iter().all(|&(_, clicks)| clicks == 0),
        "non-press handlers must see press_clicks() == 0: {:?}",
        rt.state.outside
    );
}

#[test]
fn touch_long_hold_and_quick_second_tap_agree_between_selection_and_press_clicks() {
    #[derive(Default)]
    struct State {
        press_clicks: Vec<u32>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(480.0, 100.0).child(
            crate::text("abcdefghijklmnopqrstuvwxyz alpha")
                .key("doc")
                .font(style)
                .w_full()
                .h(60.0)
                .selectable(true)
                .trailing_space_on_double_click(false)
                .on_press(|s: &mut State, tx: &mut crate::Tx| {
                    s.press_clicks.push(tx.press_clicks());
                }),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (480.0, 100.0), Env::new(true, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.core_mut().set_system_double_click_interval(0.3);
    rt.frame(0.0);

    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("doc")).unwrap().rect;
    let x = r[0] + 16.0;
    let y = r[1] + 10.0;

    // Tap 1: held for 0.25 s (below 0.5 s long-press) and lifted at t = 0.25.
    rt.frame.test_clock_mut().unwrap().seek(0.0);
    rt.touch(1, TouchPhase::Started, x, y, 0.0);
    rt.frame.test_clock_mut().unwrap().seek(0.25);
    rt.touch(1, TouchPhase::Ended, x, y, 0.25);
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.state.press_clicks, [1]);

    // Tap 2: starts at t = 0.40 (> 0.30 s after Tap 1 down) and lifts at t = 0.42 (0.17 s <= 0.30 s
    // after Tap 1 lift). Both selectable word selection and Tx::press_clicks() count 2.
    rt.frame.test_clock_mut().unwrap().seek(0.40);
    rt.touch(2, TouchPhase::Started, x + 12.0, y, 0.40);
    rt.frame.test_clock_mut().unwrap().seek(0.42);
    rt.touch(2, TouchPhase::Ended, x + 12.0, y, 0.42);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("abcdefghijklmnopqrstuvwxyz"));
    assert_eq!(rt.state.press_clicks, [1, 2]);

    // Tap 3: after waiting > 0.30 s past Tap 2 lift, both reset to 1.
    touch_tap(&mut rt, 3, (x + 12.0, y), (x + 12.0, y), 0.80);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.state.press_clicks, [1, 2, 1]);
}

#[test]
fn secondary_press_clicks_under_drag_ancestor_and_dismiss_repost_preserve_touch_and_runs() {
    #[derive(Default)]
    struct State {
        modal_open: bool,
        drag_clicks: Vec<u32>,
        secondary: Vec<(&'static str, u32)>,
        link_sec: Vec<(String, bool, Option<crate::PointerEvent>, PointerButton, u32)>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(360.0, 220.0).child(
            col().key("canvas")
                .size(360.0, 220.0)
                .pointer_buttons([PointerButton::Secondary])
                .on_drag(|s: &mut State, d: &mut Drag, _| {
                    if d.phase == Phase::Down {
                        s.drag_clicks.push(d.clicks);
                    }
                })
                .child(
                    row().size(200.0, 40.0)
                        .child(
                            el().key("item-a").size(60.0, 40.0)
                                .on_secondary_press(|s: &mut State, _, tx| {
                                    s.secondary.push(("item-a", tx.press_clicks()));
                                }),
                        )
                        .child(
                            el().key("item-b").size(60.0, 40.0)
                                .on_secondary_press(|s: &mut State, _, tx| {
                                    s.secondary.push(("item-b", tx.press_clicks()));
                                }),
                        ),
                )
                .child(
                    crate::el::text("Open guide now")
                        .key("doc")
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .link(crate::Link::new(5..10, "guide"))
                        .on_link_secondary(|s: &mut State, id, _, tx| {
                            s.link_sec.push((
                                id.to_owned(),
                                tx.touch_tap(),
                                tx.press_point(),
                                tx.button(),
                                tx.press_clicks(),
                            ));
                        }),
                ),
        );
        if s.modal_open {
            root = root.child(
                el().key("modal")
                    .absolute(240.0, 120.0)
                    .size(100.0, 80.0)
                    .role("menu")
                    .modal(true, |s: &mut State| s.modal_open = false)
                    .modal_secondary_repost(true),
            );
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (360.0, 220.0), Env::new(true, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.core_mut().set_system_double_click_interval(0.3);
    rt.frame(0.0);

    // 1. Consecutive mouse secondary clicks on child inside a secondary-drag ancestor count 1, 2
    //    on item-a, reset to 1 when crossing to adjacent sibling item-b (within 4 pt), then 2.
    for (t, pt) in [(0.0, (59.0, 20.0)), (0.1, (59.0, 20.0)), (0.2, (61.0, 20.0)), (0.25, (61.0, 20.0))] {
        rt.frame.test_clock_mut().unwrap().seek(t);
        rt.secondary_down(pt.0, pt.1);
        rt.secondary_up(pt.0, pt.1);
        rt.frame(0.0);
    }
    assert_eq!(rt.state.secondary, [("item-a", 1), ("item-a", 2), ("item-b", 1), ("item-b", 2)]);
    assert_eq!(rt.state.drag_clicks, [1, 2, 3, 4]);
    rt.state.secondary.clear();

    // 2. Same-frame touch DismissRepost onto inline link preserves touch_tap == true and touch press_point.
    let (lx, ly) = rt.core().find_link("guide").expect("guide link drawn");
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    rt.frame.test_clock_mut().unwrap().seek(1.0);
    rt.core_mut().secondary_down_touch(lx, ly);
    rt.secondary_up(lx, ly);
    rt.frame(0.0);
    assert!(!rt.state.modal_open, "modal dismissed on outside touch secondary");
    let (id, touch, pt, btn, clicks) = rt.state.link_sec.pop().expect("same-frame touch repost link");
    assert_eq!((id.as_str(), touch, btn, clicks), ("guide", true, PointerButton::Secondary, 1));
    assert!(pt.is_some_and(|p| p.touch()));

    // 3. Cross-frame touch DismissRepost onto inline link also preserves touch_tap == true.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    rt.frame.test_clock_mut().unwrap().seek(2.0);
    rt.core_mut().secondary_down_touch(lx, ly);
    rt.frame(0.0);
    assert!(!rt.state.modal_open, "modal dismissed before release");
    rt.secondary_up(lx, ly);
    rt.frame(0.0);
    let (id, touch, pt, btn, clicks) = rt.state.link_sec.pop().expect("cross-frame touch repost link");
    assert_eq!((id.as_str(), touch, btn, clicks), ("guide", true, PointerButton::Secondary, 1));
    assert!(pt.is_some_and(|p| p.touch()));

    // 4. Mouse DismissRepost onto item-a starts a PressRun so an immediate second mouse secondary
    //    click on item-a reports press_clicks == 2.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    rt.frame.test_clock_mut().unwrap().seek(3.0);
    rt.secondary_down(30.0, 20.0);
    rt.secondary_up(30.0, 20.0);
    rt.frame(0.0);
    assert!(!rt.state.modal_open);
    rt.frame.test_clock_mut().unwrap().seek(3.1);
    rt.secondary_down(30.0, 20.0);
    rt.secondary_up(30.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.state.secondary, [("item-a", 1), ("item-a", 2)]);
}

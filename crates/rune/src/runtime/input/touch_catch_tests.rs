use super::touch_machine::{
    FLING_BOOST_MIN_VEL, FLING_BOOST_WINDOW_SECS, FlingBoost, MAX_FLING_VELOCITY, SlopResolution,
    TouchEffect, TouchInput, TouchState, TwoFingerTargets, step_touch,
};
use super::*;
use crate::{Direction, ScrollSpec, TextEdit, TextStyle, col, el, row, text_input};

const FRAME: f64 = 1.0 / 60.0;

#[derive(Default)]
struct CatchState {
    composer: TextEdit,
    inner_field: TextEdit,
    taps: Vec<usize>,
    pressing: Vec<bool>,
    secondary: usize,
    long_presses: usize,
}

fn catch_view(s: &CatchState, _: &mut Cx<CatchState>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    let mut rows = col().w_full().child(
        text_input(&s.inner_field, style)
            .key("inner_field")
            .label("Inner")
            .w_full()
            .h(40.0)
            .on_edit(|s: &mut CatchState| &mut s.inner_field),
    );
    rows = rows.children((0..150usize).map(|i| {
        el().key(format!("row{i}"))
            .w_full()
            .h(40.0)
            .on_press(move |s: &mut CatchState| s.taps.push(i))
            .on_pressing_change(|s: &mut CatchState, on, _| s.pressing.push(on))
            .on_secondary_press(|s: &mut CatchState, _, _| s.secondary += 1)
            .on_long_press(|s: &mut CatchState, _, _| s.long_presses += 1)
    }));
    col()
        .size(240.0, 320.0)
        .child(
            text_input(&s.composer, style)
                .key("composer")
                .label("Composer")
                .w_full()
                .h(40.0)
                .on_edit(|s: &mut CatchState| &mut s.composer),
        )
        .child(
            col()
                .key("list")
                .w_full()
                .h(240.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(rows),
        )
}

fn catch_rig() -> Runtime<CatchState> {
    let mut state = CatchState {
        composer: TextEdit::new("draft"),
        inner_field: TextEdit::new("nested"),
        ..Default::default()
    };
    state.composer.set_caret(5);
    let mut rt = Runtime::new(state, catch_view, (240.0, 320.0), Env::new(true, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.frame(0.0);
    rt
}

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap()
        .id
}

/// Steady 4-step swipe of `delta` over 40 ms (`slope = delta / 0.04`), lifting 5 ms later.
fn fling_y<S: 'static>(rt: &mut Runtime<S>, id: u64, x: f32, y0: f32, dy: f32, t0: f64) {
    rt.touch(id, TouchPhase::Started, x, y0, t0);
    for i in 1..=4 {
        rt.touch(
            id,
            TouchPhase::Moved,
            x,
            y0 + dy * (i as f32 / 4.0),
            t0 + i as f64 * 0.01,
        );
    }
    rt.touch(id, TouchPhase::Ended, x, y0 + dy, t0 + 0.045);
}

fn fling_x<S: 'static>(rt: &mut Runtime<S>, id: u64, x0: f32, y: f32, dx: f32, t0: f64) {
    rt.touch(id, TouchPhase::Started, x0, y, t0);
    for i in 1..=4 {
        rt.touch(
            id,
            TouchPhase::Moved,
            x0 + dx * (i as f32 / 4.0),
            y,
            t0 + i as f64 * 0.01,
        );
    }
    rt.touch(id, TouchPhase::Ended, x0 + dx, y, t0 + 0.045);
}

#[test]
fn catch_fast_coasting_vertical_list_halts_without_click_press_focus_or_hold() {
    let mut rt = catch_rig();
    let list = node_id(&rt, "list");

    // Focus the composer above the list.
    let (cx, cy) = rt.find("composer").unwrap();
    rt.touch(1, TouchPhase::Started, cx, cy, 0.0);
    rt.touch(1, TouchPhase::Ended, cx, cy, 0.02);
    rt.frame(0.0);
    assert!(rt.state.composer.focused, "composer starts focused");

    // Fling the list fast downward (finger moves up -> positive offset velocity ~2500 pt/s).
    fling_y(&mut rt, 2, 120.0, 220.0, -100.0, 0.10);
    for _ in 0..3 {
        rt.frame(FRAME);
    }
    let coast_before = rt.scroll.scrolls[&list].coast();
    assert!(
        coast_before >= scroll_touch::CATCH_MOMENTUM_VEL,
        "list must still be coasting fast: {coast_before}"
    );
    let offset_at_catch = rt.scroll.scrolls[&list].offset;
    rt.state.taps.clear();
    rt.state.pressing.clear();

    // Tap to catch the flying list: halts momentum without pressing, focusing, blurring, or arming hold.
    rt.touch(3, TouchPhase::Started, 120.0, 140.0, 0.20);
    assert!(
        matches!(
            rt.pointer.touch.single().map(|f| f.mode),
            Some(Mode::Caught {
                scroll: Some(s),
                caught_id,
                caught_horizontal: false,
                caught_vel,
            }) if s == list && caught_id == list && (caught_vel + coast_before).abs() < 1e-3
        ),
        "expected Mode::Caught, got {:?}",
        rt.pointer.touch.single().map(|f| f.mode)
    );
    assert_eq!(
        rt.scroll.scrolls[&list].coast(),
        0.0,
        "catch immediately halts momentum"
    );
    assert!(
        !rt.pressing(),
        "catch must not press or highlight flying row"
    );
    assert!(
        rt.state.pressing.is_empty(),
        "on_pressing_change must not flash on catch"
    );
    assert_eq!(
        rt.wake_deadline(),
        None,
        "catch must not arm long-press hold timer"
    );

    // Holding past LONG_PRESS or receiving a host contextmenu must not fire any hold/menu.
    rt.frame.test_clock_mut().unwrap().seek(0.90);
    rt.frame(0.70);
    let host_fired = {
        let (core, app) = rt.split_mut();
        core.host_touch_hold(&app, 3)
    };
    assert!(!host_fired, "Mode::Caught must reject host touch hold");
    assert!(!rt.core().touch_in_menu());
    assert_eq!((rt.state.secondary, rt.state.long_presses), (0, 0));

    // Lift within TOUCH_SLOP: zero click, zero blur, zero hover, offset stays stopped.
    rt.touch(3, TouchPhase::Moved, 122.0, 141.0, 0.91);
    rt.touch(3, TouchPhase::Ended, 122.0, 141.0, 0.92);
    rt.frame(FRAME);
    assert!(
        rt.state.taps.is_empty(),
        "lifting after catch must fire zero clicks"
    );
    assert!(
        rt.state.pressing.is_empty(),
        "lifting after catch must emit zero pressing changes"
    );
    assert_eq!((rt.state.secondary, rt.state.long_presses), (0, 0));
    assert!(
        rt.state.composer.focused && !rt.state.inner_field.focused,
        "focus stays untouched"
    );
    assert_eq!(rt.pointer(), None);
    assert!(!rt.touching());
    assert!((rt.scroll.scrolls[&list].offset - offset_at_catch).abs() < 1e-3);

    // A second tap on the now-stopped list clicks normally.
    rt.touch(4, TouchPhase::Started, 120.0, 140.0, 1.0);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pending { .. })
    ));
    rt.touch(4, TouchPhase::Ended, 120.0, 140.0, 1.02);
    rt.frame(FRAME);
    assert_eq!(
        rt.state.taps.len(),
        1,
        "subsequent tap on stopped list clicks cleanly"
    );
}

#[test]
fn slowly_settling_scroll_below_catch_threshold_still_taps_cleanly() {
    // 1. Vertical list coasting at 80 pt/s (< 120 pt/s) stays tappable.
    let mut rt = catch_rig();
    let list = node_id(&rt, "list");
    {
        let st = rt.scroll.scrolls.get_mut(&list).unwrap();
        st.offset = 100.0;
        st.mode = st.mode.to_momentum(80.0);
    }
    *rt.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Coasting {
        id: list,
        horizontal: false,
    });

    rt.touch(1, TouchPhase::Started, 120.0, 140.0, 0.0);
    assert!(
        matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Pending { scroll: Some(s), .. }) if s == list),
        "slow tail coast must stay Mode::Pending"
    );
    assert_eq!(
        rt.scroll.scrolls[&list].coast(),
        0.0,
        "touch-down still halts slow tail drift"
    );
    rt.touch(1, TouchPhase::Ended, 120.0, 140.0, 0.02);
    rt.frame(FRAME);
    assert_eq!(
        rt.state.taps.len(),
        1,
        "tap during slow tail settle must click"
    );

    // 2. Horizontal strip coasting at 80 pt/s (< 120 pt/s) also stays tappable.
    #[derive(Default)]
    struct HState {
        taps: usize,
    }
    fn h_view(_: &HState, _: &mut Cx<HState>) -> El {
        let tiles = (0..20).fold(row(), |r, i| {
            r.child(
                el().key(format!("t{i}"))
                    .size(100.0, 100.0)
                    .on_press(|s: &mut HState| s.taps += 1),
            )
        });
        col()
            .key("strip")
            .size(300.0, 100.0)
            .scroll_x()
            .child(tiles)
    }
    let mut rt_x = Runtime::new(
        HState::default(),
        h_view,
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_x.frame(0.0);
    let strip = node_id(&rt_x, "strip");
    {
        let st = rt_x.scroll.scrolls.get_mut(&strip).unwrap();
        st.x.offset = 100.0;
        st.x.set_coast(80.0);
    }
    *rt_x.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Coasting {
        id: strip,
        horizontal: true,
    });

    rt_x.touch(1, TouchPhase::Started, 150.0, 50.0, 0.0);
    assert!(matches!(
        rt_x.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pending { .. })
    ));
    rt_x.touch(1, TouchPhase::Ended, 150.0, 50.0, 0.02);
    rt_x.frame(FRAME);
    assert_eq!(
        rt_x.state.taps, 1,
        "tap during slow horizontal settle must click"
    );
}

#[test]
fn catch_overscrolled_rebounding_viewport_prevents_click_and_rebounds_cleanly() {
    // 1. Vertical top overscroll caught mid-rebound: no click, holds while down, rebounds to 0 on lift.
    let mut rt = catch_rig();
    let list = node_id(&rt, "list");
    rt.touch(1, TouchPhase::Started, 120.0, 100.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 120.0, 220.0, 0.02);
    rt.frame(FRAME);
    assert!(
        rt.scroll.scrolls[&list].offset < -30.0,
        "pulled past top edge"
    );
    // Hold still (> FLING_HOLD) then release so rebound starts cleanly.
    rt.touch(1, TouchPhase::Ended, 120.0, 220.0, 0.25);
    rt.frame(FRAME);
    let rebounding = rt.scroll.scrolls[&list].offset;
    assert!(rebounding < -10.0, "mid-rebound: {rebounding}");

    rt.state.taps.clear();
    rt.touch(2, TouchPhase::Started, 120.0, 160.0, 0.30);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Caught { caught_id, caught_horizontal: false, .. }) if caught_id == list
    ));
    assert!(!rt.pressing());
    assert_eq!(rt.wake_deadline(), None);
    // Holding the finger pauses the rebound at the caught offset.
    rt.frame(FRAME);
    assert!(
        (rt.scroll.scrolls[&list].offset - rebounding).abs() < 1e-3,
        "holding caught overscroll keeps offset paused"
    );
    // Lifting within slop fires zero clicks and resumes rebound cleanly back to 0.0.
    rt.touch(2, TouchPhase::Ended, 122.0, 161.0, 0.34);
    rt.frame(FRAME);
    assert!(
        rt.state.taps.is_empty(),
        "catching rebounding overscroll must not click"
    );
    for _ in 0..100 {
        rt.frame(FRAME);
    }
    assert!(
        rt.scroll.scrolls[&list].offset.abs() < 0.1,
        "caught overscroll must rebound cleanly to 0, got {}",
        rt.scroll.scrolls[&list].offset
    );

    // 2. Horizontal left overscroll caught mid-rebound: no click, rebounds cleanly to 0.0.
    #[derive(Default)]
    struct HState {
        taps: usize,
    }
    fn h_view(_: &HState, _: &mut Cx<HState>) -> El {
        let tiles = (0..20).fold(row(), |r, i| {
            r.child(
                el().key(format!("t{i}"))
                    .size(100.0, 100.0)
                    .on_press(|s: &mut HState| s.taps += 1),
            )
        });
        col()
            .key("strip")
            .size(300.0, 100.0)
            .scroll_x()
            .child(tiles)
    }
    let mut rt_x = Runtime::new(
        HState::default(),
        h_view,
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_x.frame(0.0);
    let strip = node_id(&rt_x, "strip");
    rt_x.touch(1, TouchPhase::Started, 100.0, 50.0, 0.0);
    rt_x.touch(1, TouchPhase::Moved, 220.0, 50.0, 0.02);
    rt_x.frame(FRAME);
    rt_x.touch(1, TouchPhase::Ended, 220.0, 50.0, 0.25);
    rt_x.frame(FRAME);
    assert!(rt_x.scroll.scrolls[&strip].x.offset < -10.0);

    rt_x.touch(2, TouchPhase::Started, 150.0, 50.0, 0.30);
    assert!(matches!(
        rt_x.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Caught { caught_id, caught_horizontal: true, .. }) if caught_id == strip
    ));
    rt_x.touch(2, TouchPhase::Ended, 151.0, 50.0, 0.34);
    for _ in 0..100 {
        rt_x.frame(FRAME);
    }
    assert_eq!(
        rt_x.state.taps, 0,
        "catching horizontal rebound must not click"
    );
    assert!(
        rt_x.scroll.scrolls[&strip].x.offset.abs() < 0.1,
        "horizontal overscroll must rebound cleanly to 0, got {}",
        rt_x.scroll.scrolls[&strip].x.offset
    );
}

#[test]
fn catch_coasting_viewport_and_drag_past_slop_enters_pan_and_scrolls() {
    let mut rt = catch_rig();
    let list = node_id(&rt, "list");

    fling_y(&mut rt, 1, 120.0, 220.0, -100.0, 0.0);
    for _ in 0..3 {
        rt.frame(FRAME);
    }
    let caught_offset = rt.scroll.scrolls[&list].offset;
    assert!(rt.scroll.scrolls[&list].coast() > 500.0);

    rt.touch(2, TouchPhase::Started, 120.0, 200.0, 0.20);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Caught { .. })
    ));
    // Within TOUCH_SLOP: stays Caught and holds offset still.
    rt.touch(2, TouchPhase::Moved, 120.0, 196.0, 0.21);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Caught { .. })
    ));
    assert!((rt.scroll.scrolls[&list].offset - caught_offset).abs() < 1e-3);

    // Crossing TOUCH_SLOP transitions smoothly into Mode::Pan with boost metadata and scrolls.
    rt.touch(2, TouchPhase::Moved, 120.0, 160.0, 0.22);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pan { scroll, horizontal: false, boost: Some(_) }) if scroll == list
    ));
    assert!(
        (rt.scroll.scrolls[&list].offset - (caught_offset + 40.0)).abs() < 1e-3,
        "dragged 40 pt past catch offset"
    );
    rt.touch(2, TouchPhase::Ended, 120.0, 160.0, 0.40);
    rt.frame(FRAME);
    assert!(rt.state.taps.is_empty());
}

#[test]
fn rapid_sequential_same_direction_fling_boosts_vertical_horizontal_ltr_and_rtl() {
    // 1. Vertical rapid same-direction fling boosts by +0.5 * caught_vel and clamps at 8000 pt/s.
    let mut rt_base = catch_rig();
    let list_base = node_id(&rt_base, "list");
    fling_y(&mut rt_base, 1, 120.0, 220.0, -100.0, 0.0);
    let base_vel = rt_base.scroll.scrolls[&list_base].coast();
    assert!(
        (base_vel - 2500.0).abs() < 2.0,
        "baseline fling velocity: {base_vel}"
    );

    let mut rt = catch_rig();
    let list = node_id(&rt, "list");
    fling_y(&mut rt, 1, 120.0, 220.0, -100.0, 0.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    let caught_v = rt.scroll.scrolls[&list].coast();
    assert!(
        caught_v > 2000.0,
        "still coasting fast after 2 frames: {caught_v}"
    );

    fling_y(&mut rt, 2, 120.0, 220.0, -100.0, 0.10);
    let boosted = rt.scroll.scrolls[&list].coast();
    let expected = base_vel + caught_v * 0.5;
    assert!(
        (boosted - expected).abs() < 2.0,
        "rapid vertical fling must boost: expected ~{expected}, got {boosted}"
    );

    // Clamp at MAX_FLING_VELOCITY (8000 pt/s) on extreme chained flings.
    {
        let st = rt.scroll.scrolls.get_mut(&list).unwrap();
        st.mode = st.mode.to_momentum(7000.0);
    }
    *rt.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Coasting {
        id: list,
        horizontal: false,
    });
    fling_y(&mut rt, 3, 120.0, 260.0, -240.0, 0.20); // -6000 + (-3500) -> clamped to -8000
    assert!(
        (rt.scroll.scrolls[&list].coast() - MAX_FLING_VELOCITY).abs() < 1e-3,
        "boosted fling must clamp at {MAX_FLING_VELOCITY}, got {}",
        rt.scroll.scrolls[&list].coast()
    );

    // 2. Horizontal LTR and RTL rapid same-direction flings (plus RTL reversal parity).
    for rtl in [false, true] {
        fn strip_view(rtl: &bool, _: &mut Cx<bool>) -> El {
            let tiles = (0..60).fold(row(), |r, i| {
                r.child(el().key(format!("t{i}")).size(100.0, 100.0))
            });
            let mut vp = col()
                .key("strip")
                .size(300.0, 100.0)
                .scroll_x()
                .child(tiles);
            if *rtl {
                vp = vp.dir(Direction::Rtl);
            }
            vp
        }
        let mut rt_x = Runtime::new(rtl, strip_view, (300.0, 100.0), Env::new(true, 1.0));
        rt_x.frame(0.0);
        let strip = node_id(&rt_x, "strip");
        rt_x.scroll.scrolls.get_mut(&strip).unwrap().x.offset = 2000.0;

        // Forward swipe increases x.offset: finger moves left in LTR, right in RTL.
        let forward_dx = if rtl { 100.0 } else { -100.0 };
        let start_x = if rtl { 80.0 } else { 220.0 };
        fling_x(&mut rt_x, 1, start_x, 50.0, forward_dx, 0.0);
        assert!(
            (rt_x.scroll.scrolls[&strip].x.coast() - 2500.0).abs() < 2.0,
            "rtl={rtl}: first horizontal fling velocity {}",
            rt_x.scroll.scrolls[&strip].x.coast()
        );
        rt_x.frame(FRAME);
        rt_x.frame(FRAME);
        let caught_x = rt_x.scroll.scrolls[&strip].x.coast();
        assert!(caught_x > 2000.0);

        fling_x(&mut rt_x, 2, start_x, 50.0, forward_dx, 0.10);
        let boosted_x = rt_x.scroll.scrolls[&strip].x.coast();
        let expected_x = 2500.0 + caught_x * 0.5;
        assert!(
            (boosted_x - expected_x).abs() < 2.0,
            "rtl={rtl}: rapid horizontal fling must boost: expected ~{expected_x}, got {boosted_x}"
        );

        // Opposite-direction reversal must NOT boost in either LTR or RTL.
        rt_x.frame(FRAME);
        fling_x(&mut rt_x, 3, 150.0, 50.0, -forward_dx, 0.20);
        let reversed_x = rt_x.scroll.scrolls[&strip].x.coast();
        assert!(
            (reversed_x - (-2500.0)).abs() < 2.0,
            "rtl={rtl}: opposite-direction horizontal fling must not boost: got {reversed_x}"
        );
    }
}

#[test]
fn fling_boost_skips_reversal_slow_drag_stale_hold_and_axis_change() {
    // 1. Opposite-direction vertical reversal does not boost.
    let mut rt = catch_rig();
    let list = node_id(&rt, "list");
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 2000.0));
    rt.frame(FRAME);
    fling_y(&mut rt, 1, 120.0, 220.0, -100.0, 0.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].coast() > 2000.0);

    fling_y(&mut rt, 2, 120.0, 120.0, 100.0, 0.10);
    assert!(
        (rt.scroll.scrolls[&list].coast() - (-2500.0)).abs() < 2.0,
        "opposite-direction vertical fling must not boost, got {}",
        rt.scroll.scrolls[&list].coast()
    );

    // 2. Slow drag after catch (|release_vel| = 200 < FLING_BOOST_MIN_VEL = 250) does not boost.
    rt.settle_all();
    rt.frame(0.0);
    fling_y(&mut rt, 3, 120.0, 220.0, -100.0, 1.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].coast() > 2000.0);

    rt.touch(4, TouchPhase::Started, 120.0, 200.0, 1.10);
    for i in 1..=4 {
        rt.touch(
            4,
            TouchPhase::Moved,
            120.0,
            200.0 - 5.0 * i as f32,
            1.10 + i as f64 * 0.025,
        );
    }
    rt.touch(4, TouchPhase::Ended, 120.0, 180.0, 1.205);
    let slow_v = rt.scroll.scrolls[&list].coast();
    assert!(
        (slow_v - 200.0).abs() < 2.0 && slow_v < FLING_BOOST_MIN_VEL,
        "slow nudge after catch must not boost: got {slow_v}"
    );

    // 3. Stale hold exceeding FLING_BOOST_WINDOW_SECS (0.45 s) does not boost.
    rt.settle_all();
    rt.frame(0.0);
    fling_y(&mut rt, 5, 120.0, 220.0, -100.0, 2.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].coast() > 2000.0);

    let catch_t = 2.10;
    let flick_t = catch_t + FLING_BOOST_WINDOW_SECS + 0.05;
    rt.touch(6, TouchPhase::Started, 120.0, 220.0, catch_t);
    rt.touch(6, TouchPhase::Moved, 120.0, 220.0, flick_t);
    for i in 1..=4 {
        rt.touch(
            6,
            TouchPhase::Moved,
            120.0,
            220.0 - 25.0 * i as f32,
            flick_t + i as f64 * 0.01,
        );
    }
    rt.touch(6, TouchPhase::Ended, 120.0, 120.0, flick_t + 0.045);
    assert!(
        (rt.scroll.scrolls[&list].coast() - 2500.0).abs() < 2.0,
        "stale catch (> 0.45 s) must not boost: got {}",
        rt.scroll.scrolls[&list].coast()
    );

    // 4. Catching a horizontal strip and then flinging the outer vertical page must not boost the page.
    fn nested_view(_: &(), _: &mut Cx<()>) -> El {
        let tiles = (0..60).fold(row(), |r, i| {
            r.child(el().key(format!("t{i}")).size(100.0, 100.0))
        });
        let rows = (0..120).fold(
            col()
                .w_full()
                .child(col().key("strip").w_full().h(100.0).scroll_x().child(tiles)),
            |c, i| c.child(el().key(format!("r{i}")).w_full().h(40.0)),
        );
        col()
            .key("page")
            .size(300.0, 300.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(rows)
    }
    let mut rt_nested = Runtime::new((), nested_view, (300.0, 300.0), Env::new(true, 1.0));
    rt_nested.frame(0.0);
    let (page, strip) = (node_id(&rt_nested, "page"), node_id(&rt_nested, "strip"));

    fling_x(&mut rt_nested, 1, 220.0, 50.0, -100.0, 0.0);
    rt_nested.frame(FRAME);
    rt_nested.frame(FRAME);
    assert!(rt_nested.scroll.scrolls[&strip].x.coast() > 2000.0);

    fling_y(&mut rt_nested, 2, 150.0, 80.0, -40.0, 0.10); // -1000 pt/s vertical fling
    assert!(
        (rt_nested.scroll.scrolls[&page].coast() - 1000.0).abs() < 2.0,
        "axis switch from horizontal catch to vertical pan must not boost vertical page: got {}",
        rt_nested.scroll.scrolls[&page].coast()
    );
}

#[test]
fn step_touch_caught_state_machine_invariants() {
    let vp = NodeId(42);
    let caught_mode = Mode::Caught {
        scroll: Some(vp),
        caught_id: vp,
        caught_horizontal: false,
        caught_vel: -1200.0,
    };
    assert_eq!(caught_mode.scroll(), Some(vp));
    assert!(!caught_mode.horizontal());
    assert!(!caught_mode.hold_eligible());
    assert!(caught_mode.pinch_eligible());

    // 1. HoldFired is ignored in Mode::Caught, and lift emits EndScroll + ReleaseWithoutClick only.
    let mut state = TouchState::Idle;
    let _ = step_touch(
        &mut state,
        TouchInput::StartSingle {
            id: 1,
            pos: (50.0, 50.0),
            time: 0.0,
            mode: caught_mode,
        },
    );
    assert!(
        step_touch(
            &mut state,
            TouchInput::HoldFired {
                lift_drag: false,
                secondary: true
            }
        )
        .is_empty()
    );
    let up: Vec<_> = step_touch(
        &mut state,
        TouchInput::End {
            id: 1,
            pos: (52.0, 51.0),
            time: 0.04,
            cancelled: false,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        up,
        vec![
            TouchEffect::CancelHold,
            TouchEffect::EndScroll {
                scroll: Some(vp),
                velocity: 0.0
            },
            TouchEffect::ReleaseWithoutClick,
        ]
    );
    assert_eq!(state, TouchState::Idle);

    // 2. Cancelled in Mode::Caught releases scroll and cancels pointer cleanly.
    let _ = step_touch(
        &mut state,
        TouchInput::StartSingle {
            id: 2,
            pos: (50.0, 50.0),
            time: 0.1,
            mode: caught_mode,
        },
    );
    let cancel: Vec<_> = step_touch(
        &mut state,
        TouchInput::End {
            id: 2,
            pos: (50.0, 50.0),
            time: 0.12,
            cancelled: true,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        cancel,
        vec![
            TouchEffect::CancelHold,
            TouchEffect::EndScroll {
                scroll: Some(vp),
                velocity: 0.0
            },
            TouchEffect::CancelPointer,
        ]
    );

    // 3. SecondDown over a magnify target hands off cleanly from Mode::Caught into TwoFinger.
    let _ = step_touch(
        &mut state,
        TouchInput::StartSingle {
            id: 3,
            pos: (50.0, 50.0),
            time: 0.2,
            mode: caught_mode,
        },
    );
    let targets = TwoFingerTargets {
        wheel: false,
        magnify: true,
        rotate: false,
    };
    let pinch: Vec<_> = step_touch(
        &mut state,
        TouchInput::SecondDown {
            id: 4,
            pos: (120.0, 50.0),
            targets,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        pinch,
        vec![
            TouchEffect::CancelHold,
            TouchEffect::EndScroll {
                scroll: Some(vp),
                velocity: 0.0
            },
            TouchEffect::CancelPointer,
        ]
    );
    assert!(matches!(state, TouchState::TwoFinger(_)));

    // 4. Horizontal-only caught viewport dragged vertically releases scroll and enters Mode::Cancelled.
    let mut h_state = TouchState::Idle;
    let h_caught = Mode::Caught {
        scroll: None,
        caught_id: vp,
        caught_horizontal: true,
        caught_vel: -900.0,
    };
    assert!(h_caught.horizontal());
    let _ = step_touch(
        &mut h_state,
        TouchInput::StartSingle {
            id: 5,
            pos: (50.0, 50.0),
            time: 0.0,
            mode: h_caught,
        },
    );
    let no_pan = SlopResolution {
        press_drags: false,
        drag_axis: None,
        across: None,
        claim: None,
    };
    let moved: Vec<_> = step_touch(
        &mut h_state,
        TouchInput::Move {
            id: 5,
            pos: (50.0, 80.0),
            time: 0.02,
            slop: Some(no_pan),
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        moved,
        vec![
            TouchEffect::EndScroll {
                scroll: Some(vp),
                velocity: 0.0
            },
            TouchEffect::CancelHold,
        ]
    );
    assert_eq!(h_state.single().map(|f| f.mode), Some(Mode::Cancelled));

    // 5. Same-viewport, same-axis pan preserves FlingBoost with origin_time.
    let mut v_state = TouchState::Idle;
    let _ = step_touch(
        &mut v_state,
        TouchInput::StartSingle {
            id: 6,
            pos: (50.0, 50.0),
            time: 1.25,
            mode: caught_mode,
        },
    );
    let _ = step_touch(
        &mut v_state,
        TouchInput::Move {
            id: 6,
            pos: (50.0, 20.0),
            time: 1.27,
            slop: Some(no_pan),
        },
    );
    assert_eq!(
        v_state.single().map(|f| f.mode),
        Some(Mode::Pan {
            scroll: vp,
            horizontal: false,
            boost: Some(FlingBoost {
                vel: -1200.0,
                at: 1.25
            })
        })
    );
}

use super::touch_machine::{
    FlingBoost, PanOrigin, SlopResolution, TouchEffect, TouchInput, TouchState, TwoFingerTargets,
    step_touch,
};
use super::*;
use crate::{Phase, ScrollSpec, SwipeEdge, TextEdit, TextStyle, col, el, row, text_input};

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
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap()
        .id
}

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
    assert!(coast_before >= scroll_touch::CATCH_MOMENTUM_VEL);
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
                ..
            }) if s == list && caught_id == list && (caught_vel + coast_before).abs() < 1e-3
        ),
        "expected Mode::Caught, got {:?}",
        rt.pointer.touch.single().map(|f| f.mode)
    );
    assert_eq!(rt.scroll.scrolls[&list].coast(), 0.0);
    assert!(
        !rt.pressing(),
        "catch must not press or highlight flying row"
    );
    assert!(
        !rt.core().pointer.any_button_down(),
        "catch skips press_down and primary button down"
    );
    assert!(rt.state.pressing.is_empty());
    assert_eq!(rt.wake_deadline(), None);
    assert!(rt.core().touch_suppresses_activation());

    // Holding past LONG_PRESS or receiving a host contextmenu must not fire any hold/menu.
    rt.frame.test_clock_mut().unwrap().seek(0.90);
    rt.frame(0.70);
    let host_fired = {
        let (core, app) = rt.split_mut();
        core.host_touch_hold(&app, 3)
    };
    assert!(!host_fired);
    assert!(!rt.core().touch_in_menu());
    assert_eq!((rt.state.secondary, rt.state.long_presses), (0, 0));

    // Lift within TOUCH_SLOP: zero click, zero blur, zero hover, web DOM focus suppressed.
    rt.touch(3, TouchPhase::Moved, 122.0, 141.0, 0.91);
    let suppress = rt.core().touch_suppresses_activation();
    assert!(
        suppress,
        "lifting from Mode::Caught suppresses web DOM activation"
    );
    rt.touch(3, TouchPhase::Ended, 122.0, 141.0, 0.92);
    let act = crate::input::host_events::web_touch_end_activate(rt.core(), false, suppress);
    rt.frame(FRAME);
    assert!(
        !act.should_activate(rt.core()),
        "caught lift must not activate web DOM focus"
    );
    assert!(rt.state.taps.is_empty());
    assert!(rt.state.pressing.is_empty());
    assert_eq!((rt.state.secondary, rt.state.long_presses), (0, 0));
    assert!(rt.state.composer.focused && !rt.state.inner_field.focused);
    assert!(!rt.core().pointer.any_button_down());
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
    assert_eq!(rt.state.taps.len(), 1);
}

#[test]
fn slowly_settling_scroll_below_catch_threshold_still_taps_cleanly() {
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
        touch_origin: true,
        curve: scroll_touch::StretchCurve::Touch,
    });

    rt.touch(1, TouchPhase::Started, 120.0, 140.0, 0.0);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pending { scroll: Some(s), .. }) if s == list
    ));
    assert_eq!(rt.scroll.scrolls[&list].coast(), 0.0);
    rt.touch(1, TouchPhase::Ended, 120.0, 140.0, 0.02);
    rt.frame(FRAME);
    assert_eq!(rt.state.taps.len(), 1);

    // Horizontal strip coasting at 80 pt/s (< 120 pt/s) also stays tappable.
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
        touch_origin: true,
        curve: scroll_touch::StretchCurve::Touch,
    });

    rt_x.touch(1, TouchPhase::Started, 150.0, 50.0, 0.0);
    assert!(matches!(
        rt_x.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pending { .. })
    ));
    rt_x.touch(1, TouchPhase::Ended, 150.0, 50.0, 0.02);
    rt_x.frame(FRAME);
    assert_eq!(rt_x.state.taps, 1);
}

#[test]
fn catch_overscrolled_rebounding_viewport_prevents_click_and_rebounds_cleanly() {
    let mut rt = catch_rig();
    let list = node_id(&rt, "list");
    rt.touch(1, TouchPhase::Started, 120.0, 100.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 120.0, 220.0, 0.02);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].offset < -30.0);
    rt.touch(1, TouchPhase::Ended, 120.0, 220.0, 0.25);
    rt.frame(FRAME);
    let rebounding = rt.scroll.scrolls[&list].offset;
    assert!(rebounding < -10.0);

    rt.state.taps.clear();
    rt.touch(2, TouchPhase::Started, 120.0, 160.0, 0.30);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Caught { caught_id, caught_horizontal: false, .. }) if caught_id == list
    ));
    assert!(!rt.pressing());
    assert_eq!(rt.wake_deadline(), None);
    rt.frame(FRAME);
    assert!((rt.scroll.scrolls[&list].offset - rebounding).abs() < 1e-3);

    rt.touch(2, TouchPhase::Ended, 122.0, 161.0, 0.34);
    rt.frame(FRAME);
    assert!(rt.state.taps.is_empty());
    for _ in 0..100 {
        rt.frame(FRAME);
    }
    assert!(rt.scroll.scrolls[&list].offset.abs() < 0.1);

    // Horizontal left overscroll caught mid-rebound: no click, rebounds cleanly to 0.0.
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
    assert_eq!(rt_x.state.taps, 0);
    assert!(rt_x.scroll.scrolls[&strip].x.offset.abs() < 0.1);
}

#[test]
fn catch_overscroll_rebound_and_pull_outward_moves_monotonically_without_snap() {
    // 1. Vertical overscroll at -40 pt caught mid-rebound: dragging further downward (+10, +20, +30)
    //    must pull strictly further negative with zero backward double-rubber-band snap.
    let mut rt = catch_rig();
    let list = node_id(&rt, "list");
    rt.scroll.scrolls.get_mut(&list).unwrap().offset = -40.0;
    *rt.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Coasting {
        id: list,
        horizontal: false,
        touch_origin: true,
        curve: scroll_touch::StretchCurve::Touch,
    });

    rt.touch(1, TouchPhase::Started, 120.0, 120.0, 0.0);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Caught { .. })
    ));
    let mut prev = -40.0_f64;
    for step in 1..=3 {
        rt.touch(
            1,
            TouchPhase::Moved,
            120.0,
            120.0 + 10.0 * step as f32,
            step as f64 * 0.016,
        );
        let cur = rt.scroll.scrolls[&list].offset;
        assert!(
            cur < prev,
            "step {step}: pulling further outward from overscroll must not snap backward ({cur} vs {prev})"
        );
        prev = cur;
    }
    rt.touch(1, TouchPhase::Ended, 120.0, 150.0, 0.10);

    // 2. Horizontal overscroll at -40 pt caught mid-rebound: pulling further right (+10, +20) moves
    //    strictly further negative with zero backward snap.
    fn h_view(_: &(), _: &mut Cx<()>) -> El {
        let tiles = (0..20).fold(row(), |r, i| {
            r.child(el().key(format!("t{i}")).size(100.0, 100.0))
        });
        col()
            .key("strip")
            .size(300.0, 100.0)
            .scroll_x()
            .child(tiles)
    }
    let mut rt_x = Runtime::new((), h_view, (300.0, 100.0), Env::new(true, 1.0));
    rt_x.frame(0.0);
    let strip = node_id(&rt_x, "strip");
    rt_x.scroll.scrolls.get_mut(&strip).unwrap().x.offset = -40.0;
    *rt_x.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Coasting {
        id: strip,
        horizontal: true,
        touch_origin: true,
        curve: scroll_touch::StretchCurve::Touch,
    });

    rt_x.touch(1, TouchPhase::Started, 120.0, 50.0, 0.0);
    let mut prev_x = -40.0_f64;
    for step in 1..=2 {
        rt_x.touch(
            1,
            TouchPhase::Moved,
            120.0 + 10.0 * step as f32,
            50.0,
            step as f64 * 0.016,
        );
        let cur_x = rt_x.scroll.scrolls[&strip].x.offset;
        assert!(
            cur_x < prev_x,
            "horizontal step {step}: pulling outward must not snap backward ({cur_x} vs {prev_x})"
        );
        prev_x = cur_x;
    }
    rt_x.touch(1, TouchPhase::Ended, 140.0, 50.0, 0.10);
}

#[test]
fn edge_drag_inward_swipe_wins_over_coasting_viewport() {
    #[derive(Default)]
    struct EdgeState {
        edges: Vec<(Phase, f32, bool)>,
        taps: usize,
    }
    fn view(_: &EdgeState, _: &mut Cx<EdgeState>) -> El {
        let rows = (0..60).fold(col().w_full(), |c, i| {
            c.child(
                el().key(format!("r{i}"))
                    .w_full()
                    .h(40.0)
                    .on_press(|s: &mut EdgeState| s.taps += 1),
            )
        });
        col()
            .key("root")
            .size(300.0, 300.0)
            .on_edge_drag(
                SwipeEdge::Left,
                24.0,
                |s: &mut EdgeState, d: &mut Drag, _| {
                    s.edges.push((d.phase, d.dx, d.cancelled()));
                },
            )
            .child(
                col()
                    .key("list")
                    .size(300.0, 300.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(rows),
            )
    }

    let mut rt = Runtime::new(
        EdgeState::default(),
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let list = node_id(&rt, "list");

    fling_y(&mut rt, 1, 150.0, 240.0, -100.0, 0.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].coast() > 1000.0);

    // Touch down in the left edge band while list is coasting -> Mode::Caught carries edge candidate.
    rt.touch(2, TouchPhase::Started, 6.0, 150.0, 0.10);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Caught { .. })
    ));
    assert!(!rt.core().pointer.any_button_down());

    // Swiping rightward from the left edge wins as Mode::Edge over panning the coasting list.
    rt.touch(2, TouchPhase::Moved, 46.0, 150.0, 0.12);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Edge {
            edge: SwipeEdge::Left,
            ..
        })
    ));
    rt.touch(2, TouchPhase::Ended, 46.0, 150.0, 0.14);
    rt.frame(FRAME);
    assert_eq!(rt.state.taps, 0);
    assert_eq!(rt.state.edges.first().map(|e| e.0), Some(Phase::Down));
    assert!(
        rt.state
            .edges
            .iter()
            .any(|&(p, dx, c)| p == Phase::Move && dx >= 35.0 && !c)
    );
    assert_eq!(
        rt.state.edges.last().map(|&(p, _, c)| (p, c)),
        Some((Phase::Up, false))
    );
    assert!(!rt.core().pointer.any_button_down());
}

#[test]
fn stationary_wheel_passes_below_overlay_and_wheel_scrolls_thumb_bypass_catch() {
    #[derive(Default)]
    struct OverlayState {
        fab_taps: usize,
        row_taps: usize,
        thumb_drags: Vec<Phase>,
        slider_drags: Vec<Phase>,
    }
    fn view(_: &OverlayState, _: &mut Cx<OverlayState>) -> El {
        let mut rows = col().w_full().child(
            el().key("slider")
                .w_full()
                .h(40.0)
                .touch_drags_at_once()
                .on_drag(|s: &mut OverlayState, d: &mut Drag, _| s.slider_drags.push(d.phase)),
        );
        rows = rows.children((0..60).map(|i| {
            el().key(format!("r{i}"))
                .w_full()
                .h(40.0)
                .on_press(|s: &mut OverlayState| s.row_taps += 1)
        }));
        el().key("root")
            .size(300.0, 240.0)
            .child(
                col()
                    .key("list")
                    .size(260.0, 240.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(rows),
            )
            .child(
                el().key("thumb")
                    .absolute(260.0, 0.0)
                    .size(40.0, 240.0)
                    .wheel_scrolls("list")
                    .on_drag(|s: &mut OverlayState, d: &mut Drag, _| s.thumb_drags.push(d.phase)),
            )
            .child(
                el().key("fab")
                    .absolute(180.0, 160.0)
                    .size(60.0, 60.0)
                    .wheel_passes_below()
                    .on_press(|s: &mut OverlayState| s.fab_taps += 1),
            )
    }

    let mut rt = Runtime::new(
        OverlayState::default(),
        view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let list = node_id(&rt, "list");

    // 1. Floating wheel_passes_below button over a fast-coasting list still clicks on tap.
    fling_y(&mut rt, 1, 100.0, 200.0, -100.0, 0.0);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].coast() > 1000.0);

    rt.touch(2, TouchPhase::Started, 210.0, 190.0, 0.10);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pending { .. })
    ));
    rt.touch(2, TouchPhase::Ended, 210.0, 190.0, 0.12);
    rt.frame(FRAME);
    assert_eq!(
        rt.state.fab_taps, 1,
        "stationary wheel_passes_below button must click over coasting list"
    );
    assert_eq!(rt.state.row_taps, 0);

    // 2. Sibling wheel_scrolls scrollbar thumb beside a fast-coasting list bypasses catch and drags.
    fling_y(&mut rt, 3, 100.0, 200.0, -100.0, 0.20);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].coast() > 1000.0);

    rt.touch(4, TouchPhase::Started, 280.0, 60.0, 0.30);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pending { .. })
    ));
    rt.touch(4, TouchPhase::Moved, 280.0, 110.0, 0.32);
    rt.touch(4, TouchPhase::Ended, 280.0, 110.0, 0.34);
    rt.frame(FRAME);
    assert_eq!(rt.state.thumb_drags.first(), Some(&Phase::Down));
    assert!(rt.state.thumb_drags.contains(&Phase::Move));
    assert_eq!(rt.state.thumb_drags.last(), Some(&Phase::Up));

    // 3. touch_drags_at_once control inside a coasting list bypasses catch and drags immediately.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt.frame(FRAME);
    {
        let st = rt.scroll.scrolls.get_mut(&list).unwrap();
        st.mode = st.mode.to_momentum(1500.0);
    }
    *rt.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Coasting {
        id: list,
        horizontal: false,
        touch_origin: true,
        curve: scroll_touch::StretchCurve::Touch,
    });
    rt.touch(5, TouchPhase::Started, 100.0, 20.0, 0.50);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    rt.touch(5, TouchPhase::Moved, 140.0, 20.0, 0.52);
    rt.touch(5, TouchPhase::Ended, 140.0, 20.0, 0.54);
    rt.frame(FRAME);
    assert_eq!(rt.state.slider_drags.first(), Some(&Phase::Down));
    assert!(rt.state.slider_drags.contains(&Phase::Move));
    assert_eq!(rt.state.slider_drags.last(), Some(&Phase::Up));
}

#[test]
fn caught_lift_and_caught_pan_keep_buttons_press_and_web_activation_paired() {
    let mut rt = catch_rig();
    let list = node_id(&rt, "list");

    // Fling then catch -> pan -> lift: never presses, never sets primary button, suppresses web activation.
    fling_y(&mut rt, 1, 120.0, 220.0, -100.0, 0.0);
    rt.frame(FRAME);
    rt.frame(FRAME);

    rt.touch(2, TouchPhase::Started, 120.0, 200.0, 0.10);
    assert!(!rt.pressing() && !rt.core().pointer.any_button_down());
    rt.touch(2, TouchPhase::Moved, 120.0, 160.0, 0.12);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pan { scroll, horizontal: false, origin: PanOrigin::Caught(Some(_)) }) if scroll == list
    ));
    assert!(!rt.pressing() && !rt.core().pointer.any_button_down());
    let suppress_pan = rt.core().touch_suppresses_activation();
    assert!(
        suppress_pan,
        "caught pan lift must suppress web DOM focus activation"
    );
    rt.touch(2, TouchPhase::Ended, 120.0, 160.0, 0.14);
    let act_pan = crate::input::host_events::web_touch_end_activate(rt.core(), false, suppress_pan);
    rt.frame(FRAME);
    assert!(!act_pan.should_activate(rt.core()));
    assert!(!rt.pressing() && !rt.core().pointer.any_button_down());

    // Pure state-machine invariants for Mode::Caught, PanOrigin::Caught, and Mode::Absorbed.
    let vp = NodeId(42);
    let caught_mode = Mode::Caught {
        scroll: Some(vp),
        edge: [None; 4],
        caught_id: vp,
        caught_horizontal: false,
        caught_vel: -1200.0,
    };
    assert_eq!(caught_mode.scroll(), Some(vp));
    assert!(!caught_mode.horizontal());
    assert!(!caught_mode.hold_eligible());
    assert!(!caught_mode.has_press());
    assert!(caught_mode.pinch_eligible());

    // 1. Lift in Mode::Caught emits EndScroll + PointerLeave only (no ReleaseWithoutClick/PointerUp).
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
            TouchEffect::PointerLeave,
        ]
    );
    assert_eq!(state, TouchState::Idle);

    // 2. Cancelled in Mode::Caught emits PointerLeave (not CancelPointer).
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
            TouchEffect::PointerLeave,
        ]
    );

    // 3. SecondDown over a magnify target hands off cleanly with PointerLeave (not CancelPointer).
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
            TouchEffect::PointerLeave,
        ]
    );
    assert!(matches!(state, TouchState::TwoFinger(_)));

    // 4. Horizontal-only caught viewport dragged vertically enters Mode::Absorbed and lifts cleanly.
    let mut h_state = TouchState::Idle;
    let h_caught = Mode::Caught {
        scroll: None,
        edge: [None; 4],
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
        select_drag: false,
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
    assert_eq!(h_state.single().map(|f| f.mode), Some(Mode::Absorbed));
    let abs_up: Vec<_> = step_touch(
        &mut h_state,
        TouchInput::End {
            id: 5,
            pos: (50.0, 80.0),
            time: 0.04,
            cancelled: false,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        abs_up,
        vec![
            TouchEffect::CancelHold,
            TouchEffect::EndScroll {
                scroll: None,
                velocity: 0.0
            },
            TouchEffect::PointerLeave,
        ]
    );

    // 5. Same-viewport, same-axis pan preserves PanOrigin::Caught(Some(FlingBoost)) and lifts with PointerLeave.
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
            origin: PanOrigin::Caught(Some(FlingBoost {
                vel: -1200.0,
                at: 1.25
            })),
        })
    );
    let pan_up: Vec<_> = step_touch(
        &mut v_state,
        TouchInput::End {
            id: 6,
            pos: (50.0, 20.0),
            time: 1.29,
            cancelled: false,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(pan_up.last(), Some(&TouchEffect::PointerLeave));
    assert!(!pan_up.iter().any(|e| matches!(
        e,
        TouchEffect::PointerUp(_) | TouchEffect::ReleaseWithoutClick
    )));
}

#[test]
fn vertical_swipe_over_fitting_selectable_text_does_not_select() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..4).map(|i| {
            crate::text(format!("line number {i}"))
                .font(TextStyle::new(14.0, 400.0))
                .key(format!("l{i}"))
                .h(20.0)
                .selectable(true)
        });
        col().size(300.0, 200.0).child(
            col().key("viewport").w_full().h(200.0).scroll(ScrollSpec::default())
                .child(col().w_full().selection_group(true).children(rows)),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let r = rt.presented("l3").unwrap().0;
    let (x, y) = (r[0] + 30.0, r[1] + r[3] * 0.5);
    rt.touch(1, TouchPhase::Started, x, y, 0.0);
    for i in 1..=6 {
        rt.touch(1, TouchPhase::Moved, x, y - 10.0 * i as f32, 0.01 * f64::from(i));
        rt.frame(0.01);
    }
    rt.touch(1, TouchPhase::Ended, x, y - 60.0, 0.07);
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);
}

#[test]
fn tap_to_stop_vertical_fling_does_not_press_horizontal_drag_row() {
    fn view(_: &Vec<usize>, _: &mut Cx<Vec<usize>>) -> El {
        col().size(240.0, 320.0).child(
            col().key("list").w_full().h(320.0).scroll(ScrollSpec::default()).children(
                (0..100usize).map(|i| {
                    el().key(format!("r{i}")).w_full().h(40.0)
                        .touch_drag_axis(true)
                        .on_drag(|_: &mut Vec<usize>, _: &mut crate::Drag, _| {})
                        .on_press(move |s: &mut Vec<usize>| s.push(i))
                }),
            ),
        )
    }
    let mut rt = Runtime::new(Vec::new(), view, (240.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 100.0, 240.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 140.0, 0.016);
    rt.touch(1, TouchPhase::Moved, 100.0, 40.0, 0.032);
    rt.touch(1, TouchPhase::Ended, 100.0, 20.0, 0.04);
    rt.frame(FRAME);
    rt.touch(2, TouchPhase::Started, 100.0, 120.0, 0.06);
    assert!(matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Caught { .. })));
    rt.touch(2, TouchPhase::Ended, 100.0, 120.0, 0.08);
    rt.frame(FRAME);
    assert!(rt.state.is_empty(), "catching a fling must not press row: {:?}", rt.state);
}

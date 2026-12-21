use super::touch_machine::{
    FLING_BOOST_MIN_VEL, FLING_BOOST_WINDOW_SECS, MAX_FLING_VELOCITY, PanOrigin,
    TOUCH_MIN_FLING_VEL,
};
use super::*;
use crate::{Direction, Phase, ScrollSpec, col, el, row};

const FRAME: f64 = 1.0 / 60.0;

#[derive(Default)]
struct BoostState {
    taps: Vec<usize>,
}

fn boost_view(_: &BoostState, _: &mut Cx<BoostState>) -> El {
    let rows = (0..150usize).fold(col().w_full(), |c, i| {
        c.child(
            el().key(format!("row{i}"))
                .w_full()
                .h(40.0)
                .on_press(move |s: &mut BoostState| s.taps.push(i)),
        )
    });
    col()
        .key("list")
        .size(240.0, 280.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(rows)
}

fn boost_rig() -> Runtime<BoostState> {
    let mut rt = Runtime::new(
        BoostState::default(),
        boost_view,
        (240.0, 280.0),
        Env::new(true, 1.0),
    );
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
fn catch_coasting_viewport_and_drag_past_slop_enters_pan_and_scrolls() {
    let mut rt = boost_rig();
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

    // Crossing TOUCH_SLOP transitions smoothly into Mode::Pan with Caught boost metadata and scrolls.
    rt.touch(2, TouchPhase::Moved, 120.0, 160.0, 0.22);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pan { scroll, horizontal: false, origin: PanOrigin::Caught(Some(_)) }) if scroll == list
    ));
    assert!((rt.scroll.scrolls[&list].offset - (caught_offset + 40.0)).abs() < 1e-3);
    rt.touch(2, TouchPhase::Ended, 120.0, 160.0, 0.40);
    rt.frame(FRAME);
    assert!(rt.state.taps.is_empty());
}

#[test]
fn rapid_sequential_same_direction_fling_boosts_vertical_horizontal_ltr_and_rtl() {
    // 1. Vertical rapid same-direction fling boosts by +0.5 * caught_vel and clamps at 8000 pt/s.
    let mut rt_base = boost_rig();
    let list_base = node_id(&rt_base, "list");
    fling_y(&mut rt_base, 1, 120.0, 220.0, -100.0, 0.0);
    let base_vel = rt_base.scroll.scrolls[&list_base].coast();
    assert!((base_vel - 2500.0).abs() < 2.0);

    let mut rt = boost_rig();
    let list = node_id(&rt, "list");
    fling_y(&mut rt, 1, 120.0, 220.0, -100.0, 0.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    let caught_v = rt.scroll.scrolls[&list].coast();
    assert!(caught_v > 2000.0);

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
        touch_origin: true,
        curve: scroll_touch::StretchCurve::Touch,
    });
    fling_y(&mut rt, 3, 120.0, 260.0, -240.0, 0.20); // -6000 + (-3500) -> clamped to -8000
    assert!((rt.scroll.scrolls[&list].coast() - MAX_FLING_VELOCITY).abs() < 1e-3);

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

        let forward_dx = if rtl { 100.0 } else { -100.0 };
        let start_x = if rtl { 80.0 } else { 220.0 };
        fling_x(&mut rt_x, 1, start_x, 50.0, forward_dx, 0.0);
        assert!((rt_x.scroll.scrolls[&strip].x.coast() - 2500.0).abs() < 2.0);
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
        assert!((rt_x.scroll.scrolls[&strip].x.coast() - (-2500.0)).abs() < 2.0);
    }
}

#[test]
fn fling_boost_skips_reversal_slow_drag_stale_hold_axis_change_and_perpendicular_swipe() {
    // 1. Opposite-direction vertical reversal does not boost.
    let mut rt = boost_rig();
    let list = node_id(&rt, "list");
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 2000.0));
    rt.frame(FRAME);
    fling_y(&mut rt, 1, 120.0, 220.0, -100.0, 0.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].coast() > 2000.0);

    fling_y(&mut rt, 2, 120.0, 120.0, 100.0, 0.10);
    assert!((rt.scroll.scrolls[&list].coast() - (-2500.0)).abs() < 2.0);

    // 2. Slow drag after catch (|release_vel| = 200 < TOUCH_MIN_FLING_VEL = 250) neither boosts nor coasts.
    assert_eq!(FLING_BOOST_MIN_VEL, TOUCH_MIN_FLING_VEL);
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
    let lift_y = rt.scroll.scrolls[&list].offset;
    assert_eq!(slow_v, 0.0, "slow drag below TOUCH_MIN_FLING_VEL must not coast or boost");
    assert!(!rt.frame(FRAME), "slow lift after catch must produce 0 coast frames");
    assert_eq!(rt.scroll.scrolls[&list].offset, lift_y);

    // 2b. Reversed gentle fling (~300 pt/s >= TOUCH_MIN_FLING_VEL) after catch coasts unboosted.
    rt.settle_all();
    rt.frame(0.0);
    fling_y(&mut rt, 40, 120.0, 220.0, -100.0, 1.40);
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].coast() > 2000.0);

    rt.touch(41, TouchPhase::Started, 120.0, 120.0, 1.50);
    for i in 1..=4 {
        rt.touch(
            41,
            TouchPhase::Moved,
            120.0,
            120.0 + 7.5 * i as f32,
            1.50 + i as f64 * 0.025,
        );
    }
    rt.touch(41, TouchPhase::Ended, 120.0, 150.0, 1.605);
    let gentle_v = rt.scroll.scrolls[&list].coast();
    assert!(
        (gentle_v - (-300.0)).abs() < 2.0 && gentle_v.abs() >= FLING_BOOST_MIN_VEL,
        "reversed 300 pt/s fling above TOUCH_MIN_FLING_VEL must coast unboosted, got {gentle_v}"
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
    assert!((rt.scroll.scrolls[&list].coast() - 2500.0).abs() < 2.0);

    // 4. Mostly-horizontal swipe falling back to a vertical-only coasting list must NOT boost
    //    even when its vertical component exceeds FLING_BOOST_MIN_VEL in the same direction.
    rt.settle_all();
    rt.frame(0.0);
    fling_y(&mut rt, 7, 120.0, 220.0, -100.0, 3.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&list].coast() > 2000.0);

    rt.touch(8, TouchPhase::Started, 80.0, 220.0, 3.10);
    for i in 1..=4 {
        rt.touch(
            8,
            TouchPhase::Moved,
            80.0 + 10.0 * i as f32,
            220.0 - 5.0 * i as f32,
            3.10 + i as f64 * 0.01,
        );
    }
    assert_eq!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pan {
            scroll: list,
            horizontal: false,
            origin: PanOrigin::Caught(None)
        }),
        "perpendicular swipe on single-axis list must not attach FlingBoost"
    );
    rt.touch(8, TouchPhase::Ended, 120.0, 200.0, 3.145);
    let perp_v = rt.scroll.scrolls[&list].coast();
    assert!(
        (perp_v - 500.0).abs() < 2.0,
        "perpendicular swipe must stay unboosted at ~500 pt/s, got {perp_v}"
    );

    // 5. Catching a horizontal strip and then flinging the outer vertical page must not boost the page.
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

    fling_y(&mut rt_nested, 2, 150.0, 80.0, -40.0, 0.10);
    assert!((rt_nested.scroll.scrolls[&page].coast() - 1000.0).abs() < 2.0);
}

#[test]
fn perpendicular_claims_drag_axis_ancestor_claims_out_of_caught_coasting_list() {
    #[derive(Default)]
    struct PagerState {
        drags: Vec<(Phase, bool, f32)>,
        taps: usize,
    }
    fn view(_: &PagerState, _: &mut Cx<PagerState>) -> El {
        row()
            .key("pager")
            .size(240.0, 240.0)
            .on_drag(|s: &mut PagerState, d: &mut Drag, _| {
                s.drags.push((d.phase, d.cancelled(), d.dx))
            })
            .claims_drag_axis(true)
            .child(
                col()
                    .key("vlist")
                    .size(240.0, 240.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .children((0..40).map(|i| {
                        el().key(format!("row{i}"))
                            .w_full()
                            .h(40.0)
                            .on_press(|s: &mut PagerState| s.taps += 1)
                    })),
            )
    }

    let mut rt = Runtime::new(
        PagerState::default(),
        view,
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let vlist = node_id(&rt, "vlist");

    // Fling the inner vertical list so it coasts fast.
    fling_y(&mut rt, 1, 120.0, 200.0, -100.0, 0.0);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&vlist].coast() > 1500.0);

    // Touch down catches the coasting vertical list without pressing the row.
    rt.touch(2, TouchPhase::Started, 80.0, 120.0, 0.10);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Caught { .. })
    ));
    assert!(!rt.pressing() && !rt.core().pointer.any_button_down());

    // Swiping horizontally claims the enclosing pager directly out of Mode::Caught with paired button state.
    rt.touch(2, TouchPhase::Moved, 140.0, 120.0, 0.12);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    assert!(rt.pressing() && rt.core().pointer.any_button_down());
    rt.touch(2, TouchPhase::Ended, 140.0, 120.0, 0.14);
    rt.frame(FRAME);
    assert!(!rt.pressing() && !rt.core().pointer.any_button_down());
    assert_eq!(rt.state.taps, 0);
    assert_eq!(rt.scroll.scrolls[&vlist].coast(), 0.0);
    assert_eq!(
        rt.state.drags.first().map(|&(p, c, _)| (p, c)),
        Some((Phase::Down, false))
    );
    assert!(
        rt.state
            .drags
            .iter()
            .any(|&(p, c, dx)| p == Phase::Move && !c && dx >= 50.0)
    );
    assert_eq!(
        rt.state.drags.last().map(|&(p, c, _)| (p, c)),
        Some((Phase::Up, false))
    );
}

#[test]
fn claims_drag_axis_ancestor_catches_and_claims_over_non_pressable_rows() {
    #[derive(Default)]
    struct PagerState {
        drags: Vec<(Phase, bool, f32)>,
    }
    fn view(_: &PagerState, _: &mut Cx<PagerState>) -> El {
        row()
            .key("pager")
            .size(240.0, 240.0)
            .on_drag(|s: &mut PagerState, d: &mut Drag, _| {
                s.drags.push((d.phase, d.cancelled(), d.dx))
            })
            .claims_drag_axis(true)
            .child(
                col()
                    .key("vlist")
                    .size(240.0, 240.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .children((0..40).map(|i| el().key(format!("row{i}")).w_full().h(40.0))),
            )
    }
    let mut rt = Runtime::new(PagerState::default(), view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let vlist = node_id(&rt, "vlist");

    // 1. Tap on a non-pressable row inside a coasting list catches and halts without dragging root.
    fling_y(&mut rt, 1, 120.0, 200.0, -100.0, 0.0);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&vlist].coast() > 1500.0);
    rt.state.drags.clear();
    rt.touch(2, TouchPhase::Started, 80.0, 120.0, 0.10);
    assert!(matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Caught { .. })));
    assert!(!rt.pressing() && !rt.core().pointer.any_button_down());
    rt.touch(2, TouchPhase::Ended, 80.0, 120.0, 0.12);
    rt.frame(FRAME);
    assert!(rt.state.drags.is_empty());
    assert_eq!(rt.scroll.scrolls[&vlist].coast(), 0.0);

    // 2. Horizontal swipe out of Mode::Caught claims the enclosing pager with paired button state.
    fling_y(&mut rt, 3, 120.0, 200.0, -100.0, 0.20);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&vlist].coast() > 1500.0);
    rt.state.drags.clear();
    rt.touch(4, TouchPhase::Started, 80.0, 120.0, 0.30);
    assert!(matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Caught { .. })));
    rt.touch(4, TouchPhase::Moved, 140.0, 120.0, 0.32);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    assert!(rt.pressing() && rt.core().pointer.any_button_down());
    rt.touch(4, TouchPhase::Ended, 140.0, 120.0, 0.34);
    rt.frame(FRAME);
    assert!(!rt.pressing() && !rt.core().pointer.any_button_down());
    assert_eq!(rt.scroll.scrolls[&vlist].coast(), 0.0);
    assert_eq!(rt.state.drags.first().map(|&(p, c, _)| (p, c)), Some((Phase::Down, false)));
    assert!(rt.state.drags.iter().any(|&(p, c, dx)| p == Phase::Move && !c && dx >= 50.0));
    assert_eq!(rt.state.drags.last().map(|&(p, c, _)| (p, c)), Some((Phase::Up, false)));

    // 3. Vertical swipe out of Mode::Caught resumes panning vlist without dragging pager.
    fling_y(&mut rt, 5, 120.0, 200.0, -100.0, 0.40);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&vlist].coast() > 1500.0);
    rt.state.drags.clear();
    rt.touch(6, TouchPhase::Started, 120.0, 180.0, 0.50);
    assert!(matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Caught { .. })));
    let before = rt.scroll.scrolls[&vlist].offset;
    rt.touch(6, TouchPhase::Moved, 120.0, 120.0, 0.52);
    assert!(matches!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pan { horizontal: false, origin: PanOrigin::Caught(_), .. })
    ));
    rt.touch(6, TouchPhase::Ended, 120.0, 120.0, 0.54);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&vlist].offset > before + 40.0);
    assert!(rt.state.drags.is_empty());
}

#[test]
fn matching_touch_and_claims_drag_axis_ancestor_catches_and_reclaims() {
    #[derive(Default)]
    struct DrawerState {
        drags: Vec<(Phase, bool, f32)>,
    }
    fn view(_: &DrawerState, _: &mut Cx<DrawerState>) -> El {
        row()
            .key("drawer")
            .size(240.0, 240.0)
            .on_drag(|s: &mut DrawerState, d: &mut Drag, _| {
                s.drags.push((d.phase, d.cancelled(), d.dx))
            })
            .touch_drag_axis(true)
            .claims_drag_axis(true)
            .child(
                col()
                    .key("vlist")
                    .size(240.0, 240.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..40).map(|i| el().key(format!("row{i}")).w_full().h(40.0))),
            )
    }
    let mut rt = Runtime::new(DrawerState::default(), view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let vlist = node_id(&rt, "vlist");
    fling_y(&mut rt, 1, 120.0, 200.0, -100.0, 0.0);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&vlist].coast() > 1500.0);
    rt.state.drags.clear();
    rt.touch(2, TouchPhase::Started, 80.0, 120.0, 0.10);
    assert!(matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Caught { .. })));
    rt.touch(2, TouchPhase::Moved, 140.0, 120.0, 0.12);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    rt.touch(2, TouchPhase::Ended, 140.0, 120.0, 0.14);
    rt.frame(FRAME);
    assert!(rt.state.drags.iter().any(|&(p, c, dx)| p == Phase::Move && !c && dx >= 50.0));
    assert_eq!(rt.state.drags.last().map(|&(p, c, _)| (p, c)), Some((Phase::Up, false)));
}

#[test]
fn touch_drag_axis_only_ancestor_bypasses_catch_and_drags_horizontally() {
    #[derive(Default)]
    struct DirectState {
        drags: Vec<(Phase, bool, f32)>,
    }
    fn view(_: &DirectState, _: &mut Cx<DirectState>) -> El {
        row()
            .key("root")
            .size(240.0, 240.0)
            .on_drag(|s: &mut DirectState, d: &mut Drag, _| {
                s.drags.push((d.phase, d.cancelled(), d.dx))
            })
            .touch_drag_axis(true)
            .child(
                col()
                    .key("vlist")
                    .size(240.0, 240.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..40).map(|i| el().key(format!("row{i}")).w_full().h(40.0))),
            )
    }
    let mut rt = Runtime::new(DirectState::default(), view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let vlist = node_id(&rt, "vlist");
    fling_y(&mut rt, 1, 120.0, 200.0, -100.0, 0.0);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&vlist].coast() > 1500.0);
    rt.state.drags.clear();

    rt.touch(2, TouchPhase::Started, 80.0, 120.0, 0.10);
    assert!(matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Pending { .. })));
    rt.touch(2, TouchPhase::Moved, 140.0, 120.0, 0.12);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    rt.touch(2, TouchPhase::Ended, 140.0, 120.0, 0.14);
    rt.frame(FRAME);
    assert_eq!(rt.state.drags.first().map(|&(p, c, _)| (p, c)), Some((Phase::Down, false)));
    assert!(rt.state.drags.iter().any(|&(p, c, dx)| p == Phase::Move && !c && dx >= 50.0));
    assert_eq!(rt.state.drags.last().map(|&(p, c, _)| (p, c)), Some((Phase::Up, false)));
}

#[test]
fn drag_payload_touch_drag_axis_ancestor_bypasses_catch_and_starts_payload_drag() {
    struct DragResetGuard;
    impl DragResetGuard {
        fn acquire() -> Self {
            crate::app_drag::reset_global_for_test();
            Self
        }
    }
    impl Drop for DragResetGuard {
        fn drop(&mut self) {
            crate::app_drag::reset_global_for_test();
        }
    }
    #[derive(Default)]
    struct PayloadState {
        starts: Vec<u32>,
    }
    let _guard = DragResetGuard::acquire();
    fn view(_: &PayloadState, _: &mut Cx<PayloadState>) -> El {
        row()
            .key("root")
            .size(240.0, 240.0)
            .drag_payload(7u32)
            .touch_drag_axis(true)
            .on_payload_drag_start(|s: &mut PayloadState, p, _| {
                if let Some(&v) = p.downcast_ref::<u32>() {
                    s.starts.push(v);
                }
            })
            .child(
                col()
                    .key("vlist")
                    .size(240.0, 240.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..40).map(|i| el().key(format!("row{i}")).w_full().h(40.0))),
            )
    }
    let mut rt = Runtime::new(PayloadState::default(), view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let vlist = node_id(&rt, "vlist");
    fling_y(&mut rt, 1, 120.0, 200.0, -100.0, 0.0);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&vlist].coast() > 1500.0);
    assert!(rt.pointer.app_drag.is_idle());
    rt.state.starts.clear();

    rt.touch(2, TouchPhase::Started, 80.0, 120.0, 0.10);
    assert!(matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Pending { .. })));
    rt.touch(2, TouchPhase::Moved, 140.0, 120.0, 0.12);
    rt.frame(FRAME);
    assert!(rt.is_app_dragging());
    rt.touch(2, TouchPhase::Ended, 140.0, 120.0, 0.14);
    rt.frame(FRAME);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.state.starts, [7]);
}

#[test]
fn conflicting_touch_drag_axis_keeps_precedence_over_claims_drag_axis_during_catch() {
    #[derive(Default)]
    struct ConflictState {
        drags: Vec<(Phase, bool)>,
    }
    fn view(_: &ConflictState, _: &mut Cx<ConflictState>) -> El {
        row()
            .key("root")
            .size(240.0, 240.0)
            .on_drag(|s: &mut ConflictState, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled())))
            .touch_drag_axis(false)
            .claims_drag_axis(true)
            .child(
                col()
                    .key("vlist")
                    .size(240.0, 240.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..40).map(|i| {
                        let item = el().key(format!("row{i}")).w_full().h(40.0);
                        if i == 0 { item.on_press(|_: &mut ConflictState| {}) } else { item }
                    })),
            )
    }
    let start_coast = |rt: &mut Runtime<ConflictState>, vlist: NodeId| {
        rt.update(|_, tx| tx.scroll_to_instant("vlist", 0.0, 0.0));
        rt.frame(FRAME);
        let st = rt.scroll.scrolls.get_mut(&vlist).unwrap();
        st.mode = st.mode.to_momentum(1500.0);
        *rt.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Coasting {
            id: vlist,
            horizontal: false,
            touch_origin: true,
            curve: scroll_touch::StretchCurve::Touch,
        });
    };
    let mut rt = Runtime::new(ConflictState::default(), view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let vlist = node_id(&rt, "vlist");

    // 1. Direct fallthrough on non-pressable row bypasses catch and rejects horizontal drag.
    start_coast(&mut rt, vlist);
    rt.touch(1, TouchPhase::Started, 80.0, 120.0, 0.10);
    assert!(matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Pending { .. })));
    rt.touch(1, TouchPhase::Moved, 140.0, 120.0, 0.12);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Cancelled));
    rt.touch(1, TouchPhase::Ended, 140.0, 120.0, 0.14);
    rt.frame(FRAME);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Up, true)]);

    // 2. Vertical swipe on non-pressable row still honors explicit touch_drag_axis(false).
    rt.state.drags.clear();
    start_coast(&mut rt, vlist);
    rt.touch(2, TouchPhase::Started, 80.0, 120.0, 0.20);
    rt.touch(2, TouchPhase::Moved, 80.0, 180.0, 0.22);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    rt.touch(2, TouchPhase::Ended, 80.0, 180.0, 0.24);
    rt.frame(FRAME);
    assert!(rt.state.drags.contains(&(Phase::Move, false)));
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, false)));

    // 3. Horizontal swipe out of Mode::Caught on pressable row0 does not claim against touch_drag_axis(false).
    rt.state.drags.clear();
    start_coast(&mut rt, vlist);
    rt.touch(3, TouchPhase::Started, 80.0, 20.0, 0.30);
    assert!(matches!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Caught { .. })));
    rt.touch(3, TouchPhase::Moved, 140.0, 20.0, 0.32);
    assert_ne!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    rt.touch(3, TouchPhase::Ended, 140.0, 20.0, 0.34);
    rt.frame(FRAME);
    assert!(rt.state.drags.is_empty());
}

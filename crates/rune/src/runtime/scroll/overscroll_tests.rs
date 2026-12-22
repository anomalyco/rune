use crate::{
    Cx, Direction, El, Env, GesturePhase, Mods, OverscrollBehavior, Runtime, ScrollSpec,
    WheelEvent, col, el, memo, row,
};

const DT: f64 = 1.0 / 60.0;

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let id = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some(key))
        .expect("missing scroll node")
        .id;
    let st = &rt.scroll.scrolls[&id];
    (st.offset, st.x.offset)
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) {
    for _ in 0..max_frames {
        if !rt.frame(DT) {
            return;
        }
    }
    panic!("scroll never settled within {max_frames} frames");
}

fn nested_vertical_view(behavior: &OverscrollBehavior, _: &mut Cx<OverscrollBehavior>) -> El {
    col().size(300.0, 300.0).child(
        col()
            .key("outer")
            .size(300.0, 300.0)
            .scroll(ScrollSpec::default())
            .child(el().w_full().h(100.0))
            .child(
                col()
                    .key("inner")
                    .size(300.0, 150.0)
                    .scroll(ScrollSpec::default())
                    .overscroll_behavior(*behavior)
                    .child(el().w_full().h(500.0)),
            )
            .child(el().w_full().h(1000.0)),
    )
}

#[test]
fn nested_vertical_scroll_auto_chains_while_contain_and_none_stop_chaining() {
    // Auto (default): inner chains to outer once it reaches its bottom or top.
    let mut rt_auto = Runtime::new(
        OverscrollBehavior::Auto,
        nested_vertical_view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_auto.set_trackpad_momentum(false);
    rt_auto.frame(0.0);
    rt_auto.update(|_, tx| tx.scroll_to_instant("inner", 0.0, 350.0));
    rt_auto.frame(1.0);
    rt_auto.wheel_event(WheelEvent::new(0.0, -60.0).at(150.0, 150.0));
    assert_eq!(scroll_offset(&rt_auto, "inner").0, 350.0);
    assert!(
        (scroll_offset(&rt_auto, "outer").0 - 60.0).abs() < 0.1,
        "Auto must chain downward wheel at inner bottom to outer, got {}",
        scroll_offset(&rt_auto, "outer").0
    );

    // Glided mouse-wheel notch at inner bottom also chains under Auto.
    rt_auto.frame(1.0);
    rt_auto.wheel_event(WheelEvent::new(0.0, -40.0).at(150.0, 150.0).notch(true));
    settle(&mut rt_auto, 120);
    assert!(
        (scroll_offset(&rt_auto, "outer").0 - 100.0).abs() < 0.5,
        "Auto must chain notched wheel to outer, got {}",
        scroll_offset(&rt_auto, "outer").0
    );

    // Contain and None both stop chaining at bottom and top while inner still scrolls freely.
    for behavior in [OverscrollBehavior::Contain, OverscrollBehavior::None] {
        let mut rt = Runtime::new(behavior, nested_vertical_view, (300.0, 300.0), Env::new(true, 1.0));
        rt.set_trackpad_momentum(false);
        rt.frame(0.0);

        // Inner scrolls freely within [0, 350].
        rt.wheel_event(WheelEvent::new(0.0, -120.0).at(150.0, 150.0));
        assert!((scroll_offset(&rt, "inner").0 - 120.0).abs() < 0.1);
        assert_eq!(scroll_offset(&rt, "outer").0, 0.0);

        // Reach inner bottom, pause past RUN_IDLE, then keep wheeling down (direct + notched).
        rt.update(|_, tx| tx.scroll_to_instant("inner", 0.0, 350.0));
        rt.frame(1.0);
        rt.wheel_event(WheelEvent::new(0.0, -60.0).at(150.0, 150.0));
        assert_eq!(scroll_offset(&rt, "inner").0, 350.0);
        assert_eq!(
            scroll_offset(&rt, "outer").0,
            0.0,
            "{behavior:?} must stop direct downward wheel from chaining to outer"
        );

        rt.frame(1.0);
        rt.wheel_event(WheelEvent::new(0.0, -60.0).at(150.0, 150.0).notch(true));
        settle(&mut rt, 60);
        assert_eq!(scroll_offset(&rt, "inner").0, 350.0);
        assert_eq!(
            scroll_offset(&rt, "outer").0,
            0.0,
            "{behavior:?} must stop notched downward wheel from chaining to outer"
        );

        // Reversing direction immediately scrolls inner back up.
        rt.frame(1.0);
        rt.wheel_event(WheelEvent::new(0.0, 50.0).at(150.0, 150.0));
        assert!((scroll_offset(&rt, "inner").0 - 300.0).abs() < 0.1);
        assert_eq!(scroll_offset(&rt, "outer").0, 0.0);

        // At inner top with outer scrolled down to 80 pt (inner now spans y = 20..170):
        // upward wheel over inner must not chain to outer.
        rt.update(|_, tx| {
            tx.scroll_to_instant("inner", 0.0, 0.0);
            tx.scroll_to_instant("outer", 0.0, 80.0);
        });
        rt.frame(1.0);
        rt.wheel_event(WheelEvent::new(0.0, 60.0).at(150.0, 80.0));
        assert_eq!(scroll_offset(&rt, "inner").0, 0.0);
        assert_eq!(
            scroll_offset(&rt, "outer").0,
            80.0,
            "{behavior:?} must stop upward wheel at inner top from chaining to outer"
        );
    }
}

#[test]
fn phased_trackpad_contain_rubber_bands_locally_while_none_suppresses_both() {
    // Contain: stops chaining to outer, still rubber-bands inner locally and rebounds.
    let mut rt_contain = Runtime::new(
        OverscrollBehavior::Contain,
        nested_vertical_view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_contain.set_trackpad_momentum(true);
    rt_contain.frame(0.0);
    rt_contain.update(|_, tx| tx.scroll_to_instant("outer", 0.0, 80.0));
    rt_contain.frame(DT);

    // Pull down at inner top (inner spans y = 20..170 when outer is at 80).
    rt_contain.wheel_event(
        WheelEvent::new(0.0, 100.0)
            .at(150.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert_eq!(
        scroll_offset(&rt_contain, "outer").0,
        80.0,
        "Contain must not chain phased trackpad pull to outer"
    );
    assert!(
        scroll_offset(&rt_contain, "inner").0 < -20.0,
        "Contain must still allow local rubber-band, got {}",
        scroll_offset(&rt_contain, "inner").0
    );
    rt_contain.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(150.0, 80.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    settle(&mut rt_contain, 180);
    assert_eq!(scroll_offset(&rt_contain, "inner").0, 0.0);
    assert_eq!(scroll_offset(&rt_contain, "outer").0, 80.0);

    // None: stops chaining to outer AND suppresses local rubber-banding and coast overshoot.
    let mut rt_none = Runtime::new(
        OverscrollBehavior::None,
        nested_vertical_view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_none.set_trackpad_momentum(true);
    rt_none.frame(0.0);
    rt_none.update(|_, tx| tx.scroll_to_instant("outer", 0.0, 80.0));
    rt_none.frame(DT);

    // Pulling past inner top stays strictly at 0.0 with zero outer movement.
    rt_none.wheel_event(
        WheelEvent::new(0.0, 100.0)
            .at(150.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert_eq!(scroll_offset(&rt_none, "outer").0, 80.0);
    assert_eq!(
        scroll_offset(&rt_none, "inner").0,
        0.0,
        "None must suppress local rubber-band past top"
    );
    // Reversing mid-gesture moves inner immediately with zero virtual-overscroll dead zone.
    rt_none.wheel_event(
        WheelEvent::new(0.0, -30.0)
            .at(150.0, 80.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    assert!(
        (scroll_offset(&rt_none, "inner").0 - 30.0).abs() < 1e-3,
        "reversing after clamped overscroll must move immediately, got {}",
        scroll_offset(&rt_none, "inner").0
    );
    rt_none.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(150.0, 80.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    rt_none.frame(DT);
    assert_eq!(scroll_offset(&rt_none, "outer").0, 80.0);

    // Fast flick into inner bottom coasts smoothly and stops flush at 350.0 with zero overshoot.
    rt_none.update(|_, tx| {
        tx.scroll_to_instant("outer", 0.0, 0.0);
        tx.scroll_to_instant("inner", 0.0, 250.0);
    });
    rt_none.frame(DT);
    rt_none.wheel_event(
        WheelEvent::new(0.0, -40.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    rt_none.frame(DT);
    rt_none.wheel_event(
        WheelEvent::new(0.0, -40.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    rt_none.frame(DT);
    rt_none.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    for _ in 0..120 {
        let moving = rt_none.frame(DT);
        let inner_y = scroll_offset(&rt_none, "inner").0;
        assert!(
            inner_y <= 350.0 + 1e-6,
            "None must clamp coast flush at max without overshooting, got {inner_y}"
        );
        assert_eq!(scroll_offset(&rt_none, "outer").0, 0.0);
        if !moving {
            break;
        }
    }
    assert!((scroll_offset(&rt_none, "inner").0 - 350.0).abs() < 1e-3);

    // Outer viewport keeps Auto rubber-banding independently when pulled directly (y = 50 is above inner).
    rt_none.wheel_event(
        WheelEvent::new(0.0, 100.0)
            .at(150.0, 50.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert!(
        scroll_offset(&rt_none, "outer").0 < -20.0,
        "outer viewport with Auto must still rubber-band when inner has None"
    );
    rt_none.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(150.0, 50.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    settle(&mut rt_none, 180);
    assert_eq!(scroll_offset(&rt_none, "outer").0, 0.0);
}

#[test]
fn horizontal_strip_inside_vertical_scroll_respects_overscroll_behavior() {
    struct Cfg {
        behavior: OverscrollBehavior,
        x_wheel: bool,
    }
    fn strip_in_page(s: &Cfg, _: &mut Cx<Cfg>) -> El {
        col()
            .key("page")
            .size(300.0, 300.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .w_full()
                    .h(1000.0)
                    .child(el().w_full().h(100.0))
                    .child(
                        col()
                            .key("strip")
                            .w_full()
                            .h(100.0)
                            .dir(Direction::Ltr)
                            .scroll_x()
                            .scroll_x_wheel(s.x_wheel)
                            .overscroll_behavior_x(s.behavior)
                            .child(el().w(900.0).h(100.0)),
                    ),
            )
    }

    // With scroll_x_wheel + Contain: vertical mouse wheel stops at strip's ends instead of chaining to page.
    let mut rt = Runtime::new(
        Cfg {
            behavior: OverscrollBehavior::Contain,
            x_wheel: true,
        },
        strip_in_page,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);

    // Scrolls strip horizontally while it has room.
    rt.wheel_event(WheelEvent::new(0.0, -80.0).at(150.0, 150.0));
    assert!((scroll_offset(&rt, "strip").1 - 80.0).abs() < 0.1);
    assert_eq!(scroll_offset(&rt, "page").0, 0.0);

    // At right end (x = 600), further vertical wheel does not chain to enclosing vertical page.
    rt.update(|_, tx| tx.scroll_to_instant("strip", 600.0, 0.0));
    rt.frame(1.0);
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(150.0, 150.0).notch(true));
    settle(&mut rt, 60);
    assert_eq!(scroll_offset(&rt, "strip").1, 600.0);
    assert_eq!(
        scroll_offset(&rt, "page").0,
        0.0,
        "Contain on scroll_x_wheel strip must stop remapped wheel from chaining to page"
    );

    // Phased vertical trackpad swipe over the horizontal strip still scrolls the vertical page.
    rt.wheel_event(
        WheelEvent::new(0.0, -50.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    rt.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    rt.frame(DT);
    assert!(
        (scroll_offset(&rt, "page").0 - 50.0).abs() < 0.1,
        "vertical trackpad swipe over scroll_x strip must still scroll enclosing vertical page"
    );

    // Phased horizontal trackpad push past strip's right edge rubber-bands under Contain.
    rt.update(|_, tx| tx.scroll_to_instant("page", 0.0, 0.0));
    rt.frame(DT);
    rt.wheel_event(
        WheelEvent::new(-60.0, 0.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert!(
        scroll_offset(&rt, "strip").1 > 610.0,
        "Contain horizontal strip must rubber-band locally at right edge, got {}",
        scroll_offset(&rt, "strip").1
    );
    assert_eq!(scroll_offset(&rt, "page").0, 0.0);
    rt.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    settle(&mut rt, 180);
    assert_eq!(scroll_offset(&rt, "strip").1, 600.0);

    // Switching strip to None suppresses horizontal rubber-band too.
    rt.update(|s, _| s.behavior = OverscrollBehavior::None);
    rt.frame(DT);
    rt.wheel_event(
        WheelEvent::new(-60.0, 0.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert_eq!(scroll_offset(&rt, "strip").1, 600.0);
    assert_eq!(scroll_offset(&rt, "page").0, 0.0);
    rt.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    rt.frame(DT);
    assert_eq!(scroll_offset(&rt, "strip").1, 600.0);
}

#[test]
fn nested_horizontal_scroll_x_and_per_axis_scroll_xy_and_memo_updates() {
    // 1. Nested scroll_x inside scroll_x (dynamic behavior inside memo).
    fn nested_x(behavior: &OverscrollBehavior, _: &mut Cx<OverscrollBehavior>) -> El {
        let b = *behavior;
        row()
            .key("outer")
            .size(300.0, 100.0)
            .scroll_x()
            .child(memo("inner", b, move || {
                row()
                    .key("inner")
                    .size(900.0, 100.0)
                    .scroll_x()
                    .overscroll_behavior_x(b)
                    .child(el().w(1200.0).h(100.0))
            }))
    }
    let mut rt_x = Runtime::new(
        OverscrollBehavior::Auto,
        nested_x,
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_x.set_trackpad_momentum(true);
    rt_x.frame(0.0);
    rt_x.update(|_, tx| tx.scroll_to_instant("outer", 100.0, 0.0));
    rt_x.frame(DT);

    // Auto: inner at left edge chains horizontal swipe to outer.
    rt_x.wheel_event(
        WheelEvent::new(40.0, 0.0)
            .at(50.0, 50.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    rt_x.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(50.0, 50.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    rt_x.frame(DT);
    assert!((scroll_offset(&rt_x, "outer").1 - 60.0).abs() < 0.1);
    assert_eq!(scroll_offset(&rt_x, "inner").1, 0.0);

    // Update memoized inner to Contain: Shift+wheel and trackpad stop chaining; trackpad rubber-bands inner.
    rt_x.update(|b, _| *b = OverscrollBehavior::Contain);
    rt_x.frame(1.0);
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    rt_x.wheel_event(WheelEvent::new(0.0, 40.0).at(50.0, 50.0).mods(shift));
    assert_eq!(scroll_offset(&rt_x, "outer").1, 60.0);
    assert_eq!(scroll_offset(&rt_x, "inner").1, 0.0);

    rt_x.frame(1.0);
    rt_x.wheel_event(
        WheelEvent::new(80.0, 0.0)
            .at(50.0, 50.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert_eq!(scroll_offset(&rt_x, "outer").1, 60.0);
    assert!(scroll_offset(&rt_x, "inner").1 < -15.0);
    rt_x.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(50.0, 50.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    settle(&mut rt_x, 180);
    assert_eq!(scroll_offset(&rt_x, "inner").1, 0.0);

    // Update memoized inner to None: stops both chaining and local rubber-band.
    rt_x.update(|b, _| *b = OverscrollBehavior::None);
    rt_x.frame(DT);
    rt_x.wheel_event(
        WheelEvent::new(80.0, 0.0)
            .at(50.0, 50.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert_eq!(scroll_offset(&rt_x, "outer").1, 60.0);
    assert_eq!(scroll_offset(&rt_x, "inner").1, 0.0);
    rt_x.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(50.0, 50.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    rt_x.frame(DT);
    assert_eq!(scroll_offset(&rt_x, "inner").1, 0.0);

    // 2. Per-axis control on scroll_xy: overscroll_behavior_x(Contain) leaves Y chaining intact.
    fn nested_xy(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .size(300.0, 300.0)
            .scroll_xy()
            .child(
                col().size(600.0, 600.0).child(
                    col()
                        .key("inner")
                        .size(200.0, 200.0)
                        .scroll_xy()
                        .overscroll_behavior_x(OverscrollBehavior::Contain)
                        .child(el().size(600.0, 600.0)),
                ),
            )
    }
    let mut rt_xy = Runtime::new((), nested_xy, (300.0, 300.0), Env::new(true, 1.0));
    rt_xy.set_trackpad_momentum(false);
    rt_xy.frame(0.0);
    rt_xy.update(|_, tx| {
        tx.scroll_to_instant("outer", 80.0, 80.0);
        tx.scroll_to_instant("inner", 0.0, 0.0);
    });
    rt_xy.frame(1.0);

    // Horizontal wheel left at inner X=0 does NOT chain to outer X.
    rt_xy.wheel_event(WheelEvent::new(40.0, 0.0).at(50.0, 50.0));
    assert_eq!(scroll_offset(&rt_xy, "outer").1, 80.0);
    assert_eq!(scroll_offset(&rt_xy, "inner").1, 0.0);

    // Vertical wheel up at inner Y=0 DOES chain to outer Y (overscroll_y is still Auto).
    rt_xy.frame(1.0);
    rt_xy.wheel_event(WheelEvent::new(0.0, 40.0).at(50.0, 50.0));
    assert!((scroll_offset(&rt_xy, "outer").0 - 40.0).abs() < 0.1);
    assert_eq!(scroll_offset(&rt_xy, "inner").0, 0.0);
}

#[test]
fn touch_pan_and_fling_respect_overscroll_behavior_contain_and_none() {
    fn single(behavior: &OverscrollBehavior, _: &mut Cx<OverscrollBehavior>) -> El {
        col()
            .key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .overscroll_behavior(*behavior)
            .child(el().w_full().h(600.0))
    }

    // Contain keeps elastic touch rubber-banding and rebound.
    let mut rt_c = Runtime::new(
        OverscrollBehavior::Contain,
        single,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_c.frame(0.0);
    let v = rt_c.touch_scroll_start(100.0, 100.0).expect("touch start");
    assert_eq!(rt_c.touch_scroll_pan(100.0, 100.0, false, Some(v)), (Some(v), false));
    rt_c.touch_scroll_move(v, 100.0);
    assert!(scroll_offset(&rt_c, "list").0 < -20.0);
    rt_c.touch_scroll_end(Some(v), 0.0);
    settle(&mut rt_c, 180);
    assert_eq!(scroll_offset(&rt_c, "list").0, 0.0);

    // None clamps touch pan to [0, max], reverses with zero dead zone, and stops flings flush.
    let mut rt_n = Runtime::new(
        OverscrollBehavior::None,
        single,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_n.frame(0.0);
    let v = rt_n.touch_scroll_start(100.0, 100.0).expect("touch start");
    assert_eq!(rt_n.touch_scroll_pan(100.0, 100.0, false, Some(v)), (Some(v), false));
    rt_n.touch_scroll_move(v, 100.0);
    assert_eq!(scroll_offset(&rt_n, "list").0, 0.0);
    rt_n.touch_scroll_move(v, 70.0);
    assert!((scroll_offset(&rt_n, "list").0 - 30.0).abs() < 1e-3);
    rt_n.touch_scroll_end(Some(v), -2500.0);
    for _ in 0..180 {
        let moving = rt_n.frame(DT);
        let y = scroll_offset(&rt_n, "list").0;
        assert!(y >= 0.0 && y <= 400.0 + 1e-6, "None touch fling must never overshoot, got {y}");
        if !moving {
            break;
        }
    }
    assert!((scroll_offset(&rt_n, "list").0 - 400.0).abs() < 1e-3);
}

#[test]
fn anchor_shift_reflow_clamps_flush_under_overscroll_none_on_both_axes() {
    use std::borrow::Cow;
    use crate::{GrowthSpec, TouchPhase};
    use super::offset::shift_scroll_anchor;

    // 1. Direct vertical & horizontal held anchor-shift checks: None clamps flush to [0, max]
    //    with zero rubber-band and zero dead zone on next pan; Contain keeps elastic rubber-band.
    fn xy_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col().key("vp").size(200.0, 200.0).scroll_xy()
                .overscroll_behavior(OverscrollBehavior::None)
                .child(el().size(600.0, 600.0)),
        )
    }
    let mut rt = Runtime::new((), xy_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let vp = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("vp")).unwrap().id;

    // Vertical: drag at y = 20, shrink above by 60 pt (raw = -40) -> clamps flush to 0.0.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 20.0));
    rt.frame(DT);
    let v = rt.touch_scroll_start(100.0, 100.0).expect("touch start");
    assert_eq!(rt.touch_scroll_pan(100.0, 100.0, false, Some(v)), (Some(v), false));
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, false, -60.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].offset, 0.0, "vertical None must clamp flush to 0.0");
    assert_eq!(rt.scroll.scrolls[&vp].max, 340.0);
    rt.touch_scroll_move(vp, -15.0);
    assert!((rt.scroll.scrolls[&vp].offset - 15.0).abs() < 1e-6, "zero vertical dead zone");

    // Positive vertical shift when max == 0.0 under None stays flush at 0.0 (no rubber-band).
    rt.scroll.scrolls.get_mut(&vp).unwrap().offset = 0.0;
    rt.scroll.scrolls.get_mut(&vp).unwrap().max = 0.0;
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, false, 50.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].offset, 0.0);
    rt.touch_scroll_end(Some(vp), 0.0);
    rt.frame(DT);

    // Horizontal: drag at x = 20, shrink before anchor by 60 pt (raw = -40) -> clamps flush to 0.0.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 20.0, 0.0));
    rt.frame(DT);
    let v = rt.touch_scroll_start(100.0, 100.0);
    assert_eq!(rt.touch_scroll_pan(100.0, 100.0, true, v), (Some(vp), true));
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, true, -60.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].x.offset, 0.0, "horizontal None must clamp flush to 0.0");
    assert_eq!(rt.scroll.scrolls[&vp].x.max, 340.0);
    rt.touch_scroll_move(vp, -15.0);
    assert!((rt.scroll.scrolls[&vp].x.offset - 15.0).abs() < 1e-6, "zero horizontal dead zone");

    // Positive horizontal shift when x.max == 0.0 under None stays flush at 0.0.
    rt.scroll.scrolls.get_mut(&vp).unwrap().x.offset = 0.0;
    rt.scroll.scrolls.get_mut(&vp).unwrap().x.max = 0.0;
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, true, 50.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].x.offset, 0.0);
    rt.touch_scroll_end(Some(vp), 0.0);
    rt.frame(DT);

    // Coasting under None clamps both negative and positive overflow flush to [0.0, max].
    *rt.pointer.touch_scroll_mut() = Some(super::touch::TouchScroll::Coasting { id: vp, horizontal: false, touch_origin: true, curve: super::touch::StretchCurve::Touch });
    rt.scroll.scrolls.get_mut(&vp).unwrap().offset = -10.0;
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, false, -20.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].offset, 0.0);

    // Positive vertical overflow during coasting clamps flush to shifted max (both +delta and -delta).
    let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
    st.max = 400.0;
    st.offset = 420.0;
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, false, 20.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].max, 420.0);
    assert_eq!(rt.scroll.scrolls[&vp].offset, 420.0, "coasting positive overflow (+delta) must clamp flush to max");

    let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
    st.max = 400.0;
    st.offset = 420.0;
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, false, -10.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].max, 390.0);
    assert_eq!(rt.scroll.scrolls[&vp].offset, 390.0, "coasting positive overflow (-delta) must clamp flush to max");

    // In-bounds coasting near bottom preserves anchor across positive shift without clipping at stale max.
    let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
    st.max = 400.0;
    st.offset = 380.0;
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, false, 50.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].max, 450.0);
    assert_eq!(rt.scroll.scrolls[&vp].offset, 430.0);

    // Non-scrollable (max == 0.0) positive shift during coasting stays flush at 0.0.
    let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
    st.max = 0.0;
    st.offset = 0.0;
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, false, 50.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].offset, 0.0);

    // Positive horizontal overflow during coasting clamps flush to shifted x.max under None.
    *rt.pointer.touch_scroll_mut() = Some(super::touch::TouchScroll::Coasting { id: vp, horizontal: true, touch_origin: true, curve: super::touch::StretchCurve::Touch });
    let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
    st.x.max = 400.0;
    st.x.offset = 420.0;
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, true, 20.0, OverscrollBehavior::None);
    assert_eq!(rt.scroll.scrolls[&vp].x.max, 420.0);
    assert_eq!(rt.scroll.scrolls[&vp].x.offset, 420.0, "horizontal coasting positive overflow must clamp flush to max");
    *rt.pointer.touch_scroll_mut() = None;

    // Contain still preserves elastic rubber-banding on held anchor-shift reflow.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 20.0, 20.0));
    rt.frame(DT);
    let v = rt.touch_scroll_start(100.0, 100.0).expect("touch start");
    assert_eq!(rt.touch_scroll_pan(100.0, 100.0, false, Some(v)), (Some(v), false));
    shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), vp, false, -60.0, OverscrollBehavior::Contain);
    assert!(rt.scroll.scrolls[&vp].offset < -15.0, "Contain must keep elastic rubber-band");
    rt.touch_scroll_end(Some(vp), 0.0);
    rt.frame(DT);

    // 2. End-to-end virtual-list anchor-shift reflow while held under overscroll_behavior_y(None).
    struct ListState { rows: Vec<(String, f32)>, version: u64 }
    fn vlist_view(s: &ListState, _: &mut Cx<ListState>) -> El {
        col().size(300.0, 300.0).child(
            col().key("list").size(300.0, 300.0).scroll(ScrollSpec { stick_bottom: false })
                .overscroll_behavior_y(OverscrollBehavior::None)
                .child(
                    col().key("items").w_full().growth(GrowthSpec::default())
                        .virtual_rows_version(s.version)
                        .virtual_rows(
                            s.rows.len(),
                            40.0,
                            |s: &ListState, i| Cow::Borrowed(s.rows[i].0.as_str()),
                            |s: &ListState, i| el().w_full().h(s.rows[i].1),
                        ),
                ),
        )
    }
    let init = ListState { rows: (0..20).map(|i| (format!("r{i}"), 40.0)).collect(), version: 0 };
    let mut vrt = Runtime::new(init, vlist_view, (300.0, 300.0), Env::new(true, 1.0));
    vrt.frame(0.0);
    let list = vrt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("list")).unwrap().id;

    // Hold and drag down 30 pt (past TOUCH_SLOP), then remove top 2 rows (80 pt -> delta = -80).
    vrt.touch(1, TouchPhase::Started, 150.0, 200.0, 0.0);
    vrt.touch(1, TouchPhase::Moved, 150.0, 170.0, 0.016);
    vrt.frame(DT);
    assert!((vrt.scroll.scrolls[&list].offset - 30.0).abs() < 1e-3);

    vrt.update(|s, tx| { s.rows.drain(0..2); s.version += 1; tx.instant(); });
    vrt.frame(DT);
    assert_eq!(vrt.scroll.scrolls[&list].offset, 0.0, "virtual-list reflow under None must clamp flush");
    vrt.touch(1, TouchPhase::Moved, 150.0, 155.0, 0.032);
    assert!((vrt.scroll.scrolls[&list].offset - 15.0).abs() < 1e-3, "zero dead zone after virtual-list reflow");
}

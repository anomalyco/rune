use crate::el::ScrollEdges;
use crate::runtime::TouchPhase;
use crate::runtime::scroll::touch::TouchScroll;
use crate::{
    Cx, Drag, El, Env, OverscrollBehavior, Phase, PointerKind, RecognizerOutput, Runtime,
    TapRecognizer, WheelEvent, col, el, memo, row, text,
};

const FRAME: f64 = 1.0 / 60.0;

#[test]
fn scroll_drag_pointer_kinds_builders_preserve_always_bounce_and_size_lock() {
    let plain = el()
        .scroll_mouse_drag(false)
        .scroll_drag_pointer_kinds([PointerKind::Touch]);
    assert!(plain.cold.is_empty());
    assert_eq!(plain.cold.scroll_edges.always_bounce, 0);
    assert!(plain.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Touch));
    assert!(!plain.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Mouse));
    assert!(!plain.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Pen));

    let mut vp = row()
        .scroll_x()
        .scroll_drag_pointer_kinds([PointerKind::Pen])
        .scroll_mouse_drag(true);
    assert!(!vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Touch));
    assert!(vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Mouse));
    assert!(vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Pen));

    vp.set_scroll_mouse_drag(false);
    assert!(!vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Mouse));
    assert!(vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Pen));

    // Preserves always_bounce bits in both directions.
    vp.set_scroll_mouse_drag(true);
    vp.set_always_bounce(true);
    assert!(vp.cold.scroll_edges.always_bounce(true));
    assert!(vp.cold.scroll_edges.always_bounce(false));
    assert!(vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Mouse));
    vp.set_always_bounce(false);
    assert!(!vp.cold.scroll_edges.always_bounce(true));
    assert!(!vp.cold.scroll_edges.always_bounce(false));
    assert!(vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Mouse));

    vp.set_always_bounce(true);
    vp.set_scroll_drag_pointer_kinds([]);
    assert!(vp.cold.scroll_edges.always_bounce(true));
    assert!(!vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Touch));
    assert!(!vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Mouse));
    assert!(!vp.cold.scroll_edges.allows_drag_pointer_kind(PointerKind::Pen));

    // ScrollEdges equality tracks drag pointer-kind changes for memo diffing.
    let a = ScrollEdges::default();
    let mut b = ScrollEdges::default();
    assert_eq!(a, b);
    b.always_bounce = ScrollEdges::with_drag_pointer_kinds_mask(
        b.always_bounce,
        ScrollEdges::DRAG_KIND_TOUCH | ScrollEdges::DRAG_KIND_MOUSE,
    );
    assert_ne!(a, b);

    // 0-byte size lock on ScrollEdges, El, Node, and ElCold.
    assert_eq!(std::mem::size_of::<ScrollEdges>(), 120);
    assert_eq!(std::mem::size_of::<El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    assert!(std::mem::size_of::<crate::el::ElCold>() <= 160);
}

#[test]
fn mouse_drag_pans_scroll_x_preserves_plain_click_cancels_press_and_coasts() {
    #[derive(Clone)]
    struct State {
        enabled: bool,
        overscroll: OverscrollBehavior,
        clicks: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let on = s.enabled;
        let ov = s.overscroll;
        row()
            .key("strip")
            .size(300.0, 100.0)
            .scroll_x()
            .scroll_mouse_drag(on)
            .overscroll_behavior_x(ov)
            .child(
                el().key("card")
                    .size(4000.0, 100.0)
                    .on_press(|s: &mut State| s.clicks += 1),
            )
    }

    // Default off: mouse drag does not pan.
    let mut rt = Runtime::new(
        State { enabled: false, overscroll: OverscrollBehavior::Auto, clicks: 0 },
        view,
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_down(200.0, 50.0);
    rt.frame(FRAME);
    rt.pointer_move(100.0, 50.0);
    rt.pointer_up(100.0, 50.0);
    rt.frame(FRAME);
    assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 0.0);

    // Enable mouse drag: plain click within slop still fires on_press.
    rt.update(|s, _| {
        s.enabled = true;
        s.clicks = 0;
    });
    rt.frame(FRAME);
    rt.pointer_down(200.0, 50.0);
    rt.pointer_move(202.0, 50.0);
    rt.pointer_up(202.0, 50.0);
    rt.frame(FRAME);
    assert_eq!(rt.state.clicks, 1);
    assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 0.0);

    // Drag past slop pans and suppresses child on_press.
    rt.pointer_down(200.0, 50.0);
    rt.frame(FRAME);
    rt.pointer_move(120.0, 50.0);
    assert!(rt.pointer_captured());
    assert!(rt.scroll_offset_f64("strip").unwrap().0 > 70.0);
    rt.frame(FRAME);
    rt.pointer_up(120.0, 50.0);
    rt.frame(FRAME);
    assert_eq!(rt.state.clicks, 1);
    assert!(!rt.pointer_captured());

    // Fast fling enters TouchScroll momentum coast and click-to-catch stops it without clicking.
    rt.update(|_, tx| tx.scroll_to_x("strip", 0.0));
    rt.frame(FRAME);
    rt.pointer_down(250.0, 50.0);
    rt.frame(FRAME);
    rt.pointer_move(150.0, 50.0);
    rt.frame(FRAME);
    rt.pointer_move(50.0, 50.0);
    rt.pointer_up(50.0, 50.0);
    let at_release = rt.scroll_offset_f64("strip").unwrap().0;
    rt.frame(FRAME);
    let after_one = rt.scroll_offset_f64("strip").unwrap().0;
    assert!(after_one > at_release, "expected coast after release ({after_one} <= {at_release})");
    assert!(matches!(rt.core().pointer.touch_scroll(), Some(TouchScroll::Coasting { .. })));

    rt.pointer_down(150.0, 50.0);
    rt.pointer_up(150.0, 50.0);
    rt.frame(FRAME);
    let caught_at = rt.scroll_offset_f64("strip").unwrap().0;
    rt.frame(FRAME);
    assert_eq!(rt.state.clicks, 1, "click-to-catch must not press flying child");
    assert!((rt.scroll_offset_f64("strip").unwrap().0 - caught_at).abs() < 0.5);

    // OverscrollBehavior::None clamps at 0.0 during drag.
    rt.update(|s, tx| {
        s.overscroll = OverscrollBehavior::None;
        tx.scroll_to_x("strip", 0.0);
    });
    rt.frame(FRAME);
    rt.pointer_down(50.0, 50.0);
    rt.pointer_move(170.0, 50.0);
    assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 0.0);
    rt.pointer_up(170.0, 50.0);
    rt.frame(FRAME);
}

#[test]
fn scroll_xy_locks_predominant_axis_and_wheel_takes_over() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("xy")
            .size(200.0, 200.0)
            .scroll_xy()
            .scroll_mouse_drag(true)
            .child(el().size(1000.0, 1000.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);

    // Bare viewport drag (no on_press) locks to X on horizontal-predominant travel.
    rt.pointer_down(150.0, 100.0);
    rt.pointer_move(90.0, 110.0);
    rt.pointer_move(90.0, 180.0);
    let (ox, oy) = rt.scroll_offset_f64("xy").unwrap();
    assert!(ox > 50.0, "expected horizontal pan, got {ox}");
    assert_eq!(oy, 0.0, "expected axis lock to X, got y={oy}");
    rt.pointer_up(90.0, 180.0);
    rt.frame(FRAME);

    // Vertical drag starts, then mouse wheel takes over and cancels the active mouse pan.
    rt.pointer_down(100.0, 150.0);
    rt.pointer_move(100.0, 100.0);
    assert!(rt.core().pointer.scroll_drag.is_panning());
    assert!(rt.scroll_offset_f64("xy").unwrap().1 > 40.0);
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 100.0));
    assert!(!rt.core().pointer.scroll_drag.is_panning());
    let after_wheel = rt.scroll_offset_f64("xy").unwrap().1;
    rt.pointer_move(100.0, 20.0);
    assert_eq!(rt.scroll_offset_f64("xy").unwrap().1, after_wheel);
    rt.pointer_up(100.0, 20.0);
    rt.frame(FRAME);
}

#[test]
fn pointer_kinds_filter_pen_disables_touch_and_memo_updates() {
    #[derive(Clone)]
    struct Cfg {
        pen_only: bool,
    }

    fn view(s: &Cfg, _: &mut Cx<Cfg>) -> El {
        let pen_only = s.pen_only;
        memo("strip", pen_only, move || {
            let vp = row().key("strip").size(300.0, 100.0).scroll_x().child(el().size(1000.0, 100.0));
            if pen_only {
                vp.scroll_drag_pointer_kinds([PointerKind::Pen])
            } else {
                vp.scroll_drag_pointer_kinds([PointerKind::Touch])
            }
        })
    }

    let mut rt = Runtime::new(Cfg { pen_only: true }, view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Mouse and touch are both excluded when only Pen is enabled.
    rt.pointer_down(200.0, 50.0);
    rt.pointer_move(100.0, 50.0);
    rt.pointer_up(100.0, 50.0);
    rt.touch(1, TouchPhase::Started, 200.0, 50.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 50.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 100.0, 50.0, 0.04);
    rt.frame(FRAME);
    assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 0.0);

    // Pen pans the viewport.
    rt.pointer_down_with(200.0, 50.0, PointerKind::Pen, 1, None);
    rt.pointer_move_with(120.0, 50.0, PointerKind::Pen, 1, None);
    rt.pointer_up_with(120.0, 50.0, PointerKind::Pen, 1, None);
    rt.frame(FRAME);
    assert!(rt.scroll_offset_f64("strip").unwrap().0 > 70.0);

    // Memo update switching back to Touch disables Pen drag-to-scroll.
    rt.update(|s, _| s.pen_only = false);
    rt.frame(FRAME);
    assert_eq!(rt.core().drag_scroll_at_axis(150.0, 50.0, true, PointerKind::Pen), None);
    assert!(rt.core().drag_scroll_at_axis(150.0, 50.0, true, PointerKind::Touch).is_some());
}

#[test]
fn mouse_drag_yields_to_on_drag_and_selectable_and_claims_orthogonal_axis() {
    #[derive(Clone, Default)]
    struct State {
        free_events: Vec<(Phase, bool)>,
        vert_events: Vec<(Phase, bool)>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .size(300.0, 300.0)
            .child(
                row()
                    .key("free_strip")
                    .size(300.0, 100.0)
                    .scroll_x()
                    .scroll_mouse_drag(true)
                    .child(
                        el().size(1000.0, 100.0)
                            .on_drag(|s: &mut State, d: &mut Drag, _| s.free_events.push((d.phase, d.cancelled()))),
                    ),
            )
            .child(
                row()
                    .key("ortho_strip")
                    .size(300.0, 100.0)
                    .scroll_x()
                    .scroll_mouse_drag(true)
                    .child(
                        el().size(1000.0, 100.0)
                            .claims_drag_axis(false)
                            .on_drag(|s: &mut State, d: &mut Drag, _| s.vert_events.push((d.phase, d.cancelled()))),
                    ),
            )
            .child(
                row()
                    .key("sel_strip")
                    .size(300.0, 100.0)
                    .scroll_x()
                    .scroll_mouse_drag(true)
                    .child(
                        el().size(1000.0, 100.0)
                            .child(text("selectable drag text for testing mouse drag behavior").selectable(true)),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Unconstrained on_drag keeps winning.
    rt.pointer_down(200.0, 50.0);
    rt.pointer_move(100.0, 50.0);
    rt.pointer_up(100.0, 50.0);
    rt.frame(FRAME);
    assert_eq!(rt.scroll_offset_f64("free_strip").unwrap().0, 0.0);
    assert!(rt.state.free_events.iter().any(|&(p, c)| p == Phase::Up && !c));

    // 2. Orthogonal claims_drag_axis(false) yields to horizontal pan with a cancelled Up.
    rt.pointer_down(200.0, 150.0);
    rt.pointer_move(100.0, 150.0);
    rt.pointer_up(100.0, 150.0);
    rt.frame(FRAME);
    assert!(rt.scroll_offset_f64("ortho_strip").unwrap().0 > 80.0);
    assert!(rt.state.vert_events.iter().any(|&(p, c)| p == Phase::Up && c));

    // 3. Selectable text keeps winning when dragging starts over it.
    rt.pointer_down(80.0, 210.0);
    rt.pointer_move(10.0, 210.0);
    rt.pointer_up(10.0, 210.0);
    rt.frame(FRAME);
    assert_eq!(rt.scroll_offset_f64("sel_strip").unwrap().0, 0.0);
}

#[test]
fn mouse_drag_ignores_wheel_passes_below_overlay_and_wheel_scrolls_proxy() {
    #[derive(Default)]
    struct State {
        overlay_clicks: usize,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().key("root")
            .size(360.0, 200.0)
            .child(
                row()
                    .key("strip")
                    .absolute(0.0, 0.0)
                    .size(300.0, 200.0)
                    .scroll_x()
                    .scroll_mouse_drag(true)
                    .child(el().size(4000.0, 200.0)),
            )
            .child(
                el().key("overlay")
                    .absolute(0.0, 0.0)
                    .size(150.0, 200.0)
                    .hit()
                    .wheel_passes_below()
                    .on_press(|s: &mut State| s.overlay_clicks += 1),
            )
            .child(
                el().key("proxy")
                    .absolute(300.0, 0.0)
                    .size(60.0, 200.0)
                    .hit()
                    .wheel_scrolls("strip"),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (360.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // (a) Dragging a sibling wheel_passes_below() overlay must not pan the underlying viewport.
    rt.pointer_down(120.0, 100.0);
    rt.frame(FRAME);
    rt.pointer_move(20.0, 100.0);
    rt.pointer_up(20.0, 100.0);
    rt.frame(FRAME);
    assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 0.0);
    assert!(!rt.core().pointer.scroll_drag.is_active());

    // Clicking the overlay still hits the overlay.
    rt.update(|s, _| s.overlay_clicks = 0);
    rt.frame(FRAME);
    rt.pointer_down(80.0, 100.0);
    rt.pointer_up(80.0, 100.0);
    rt.frame(FRAME);
    assert_eq!(rt.state.overlay_clicks, 1);

    // (b) Dragging a sibling wheel_scrolls() proxy must not pan the target viewport.
    rt.pointer_down(350.0, 100.0);
    rt.frame(FRAME);
    rt.pointer_move(310.0, 100.0);
    rt.pointer_up(310.0, 100.0);
    rt.frame(FRAME);
    assert_eq!(rt.scroll_offset_f64("strip").unwrap().0, 0.0);
    assert!(!rt.core().pointer.scroll_drag.is_active());

    // Dragging directly on the uncovered viewport still pans normally.
    rt.pointer_down(280.0, 100.0);
    rt.frame(FRAME);
    rt.pointer_move(180.0, 100.0);
    rt.pointer_up(180.0, 100.0);
    rt.frame(FRAME);
    assert!(rt.scroll_offset_f64("strip").unwrap().0 > 80.0);
}

#[test]
fn mouse_drag_click_to_catch_yields_to_press_on_down_and_gesture_arena() {
    #[derive(Default)]
    struct State {
        down_hits: usize,
        arena_taps: usize,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        row()
            .key("strip")
            .size(300.0, 150.0)
            .scroll_x()
            .scroll_mouse_drag(true)
            .child(
                col()
                    .size(4000.0, 150.0)
                    .child(el().size(4000.0, 50.0))
                    .child(
                        el().key("down_btn")
                            .size(4000.0, 50.0)
                            .press_on_down()
                            .on_press(|s: &mut State| s.down_hits += 1),
                    )
                    .child(el().key("arena_pad").size(4000.0, 50.0).on_gesture_arena(
                        |arena| {
                            arena.add(TapRecognizer::new());
                        },
                        |s: &mut State, out, _| {
                            if matches!(out.output, RecognizerOutput::Tap { .. }) {
                                s.arena_taps += 1;
                            }
                        },
                    )),
            )
    }

    let fling = |rt: &mut Runtime<State>| {
        rt.update(|_, tx| tx.scroll_to_x("strip", 0.0));
        rt.frame(FRAME);
        rt.pointer_down(250.0, 25.0);
        rt.frame(FRAME);
        rt.pointer_move(150.0, 25.0);
        rt.frame(FRAME);
        rt.pointer_move(50.0, 25.0);
        rt.pointer_up(50.0, 25.0);
        let at_release = rt.scroll_offset_f64("strip").unwrap().0;
        rt.frame(FRAME);
        let after_one = rt.scroll_offset_f64("strip").unwrap().0;
        assert!(
            after_one > at_release,
            "expected coast ({after_one} <= {at_release})"
        );
        assert!(matches!(
            rt.core().pointer.touch_scroll(),
            Some(TouchScroll::Coasting { .. })
        ));
    };

    let mut rt = Runtime::new(State::default(), view, (300.0, 150.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // (a) press_on_down child fires immediately on down instead of being caught.
    fling(&mut rt);
    rt.pointer_down(150.0, 75.0);
    rt.frame(FRAME);
    assert_eq!(rt.state.down_hits, 1);
    assert!(!rt.core().pointer.scroll_drag.is_panning_or_caught());
    assert!(!matches!(
        rt.core().pointer.touch_scroll(),
        Some(TouchScroll::Coasting { .. })
    ));
    rt.pointer_up(150.0, 75.0);
    rt.frame(FRAME);
    assert_eq!(rt.state.down_hits, 1);

    // (b) GestureArena child receives the press instead of being swallowed by click-to-catch.
    fling(&mut rt);
    rt.pointer_down(150.0, 125.0);
    assert!(!rt.core().pointer.scroll_drag.is_panning_or_caught());
    assert!(!matches!(
        rt.core().pointer.touch_scroll(),
        Some(TouchScroll::Coasting { .. })
    ));
    rt.pointer_up(150.0, 125.0);
    rt.frame(FRAME);
    assert_eq!(rt.state.arena_taps, 1);
}

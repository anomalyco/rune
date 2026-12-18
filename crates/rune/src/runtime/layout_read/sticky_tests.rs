//! Tests for `Cx::window_layout` (and its `_with` / `_in` variants and `window_layout_now`)
//! when the target or an ancestor is shifted by sticky positioning.

use std::cell::Cell;

use crate::runtime::ElementInfo;
use crate::{Cx, El, Env, Runtime, ScrollSpec, col, el};

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn scroll_to<S: 'static>(rt: &mut Runtime<S>, key: &'static str, x: f32, y: f32) {
    rt.update(move |_, tx| tx.scroll_to_instant(key, x, y));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn window_layout_tracks_sticky_top_unstuck_stuck_and_clamped() {
    #[derive(Default)]
    struct S {
        hdr: Cell<Option<[f32; 4]>>,
        hdr_unscrolled: Cell<Option<[f32; 4]>>,
        hdr_child: Cell<Option<[f32; 4]>>,
        hdr_y: Cell<Option<f32>>,
        hdr_in: Cell<Option<[f32; 4]>>,
        hdr_in_y: Cell<Option<f32>>,
        tail: Cell<Option<[f32; 4]>>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.hdr.set(cx.window_layout("hdr"));
        s.hdr_unscrolled.set(cx.layout("hdr"));
        s.hdr_child.set(cx.window_layout("hdr-child"));
        s.hdr_y.set(cx.window_layout_with("hdr", |r| r[1]));
        s.hdr_in.set(cx.window_layout_in("sec", "hdr"));
        s.hdr_in_y
            .set(cx.window_layout_in_with("sec", "hdr", |r| r[1]));
        s.tail.set(cx.window_layout("tail"));

        col().size(300.0, 200.0).child(
            col()
                .key("scroll")
                .size(300.0, 200.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .w_full()
                        .child(el().key("lead").w_full().h(20.0))
                        // sec spans y = 20..260; pb(10) puts its content bottom at y = 250.
                        .child(
                            col()
                                .key("sec")
                                .w_full()
                                .pb(10.0)
                                .child(col().key("hdr").w_full().h(30.0).sticky_top(8.0).child(
                                    el().key("hdr-child").absolute(12.0, 4.0).size(40.0, 20.0),
                                ))
                                .child(el().key("body").w_full().h(200.0)),
                        )
                        .child(el().key("tail").w_full().h(400.0)),
                ),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    // Unstuck at scroll_y = 0 (natural y = 20 > inset 8).
    let expected = [0.0, 20.0, 300.0, 30.0];
    assert_eq!(rt.state.hdr.get(), Some(expected));
    assert_eq!(find(&rt, "hdr").rect, expected);
    assert_eq!(rt.state.hdr_child.get(), Some([12.0, 24.0, 40.0, 20.0]));
    assert_eq!(rt.state.tail.get(), Some([0.0, 260.0, 300.0, 400.0]));

    // Stuck at scroll_y = 100 (held at inset y = 8 while unscrolled layout stays y = 20).
    scroll_to(&mut rt, "scroll", 0.0, 100.0);
    let stuck = [0.0, 8.0, 300.0, 30.0];
    assert_eq!(rt.state.hdr.get(), Some(stuck));
    assert_eq!(find(&rt, "hdr").rect, stuck);
    assert_eq!(rt.state.hdr_unscrolled.get(), Some(expected));
    assert_eq!(rt.state.hdr_child.get(), Some([12.0, 12.0, 40.0, 20.0]));
    assert_eq!(rt.state.hdr_y.get(), Some(8.0));
    assert_eq!(rt.state.hdr_in.get(), Some(stuck));
    assert_eq!(rt.state.hdr_in_y.get(), Some(8.0));
    assert_eq!(rt.core().window_layout_now("hdr"), Some(stuck));
    assert_eq!(rt.state.tail.get(), Some([0.0, 160.0, 300.0, 400.0]));

    // Clamped at sec's padded bottom edge (250 - 230 = 20 -> hdr y = 20 - 30 = -10).
    scroll_to(&mut rt, "scroll", 0.0, 230.0);
    let clamped = [0.0, -10.0, 300.0, 30.0];
    assert_eq!(rt.state.hdr.get(), Some(clamped));
    assert_eq!(find(&rt, "hdr").rect, clamped);
    assert_eq!(rt.state.hdr_child.get(), Some([12.0, -6.0, 40.0, 20.0]));
}

#[test]
fn window_layout_tracks_sticky_left_and_right_before_during_and_past_end() {
    #[derive(Default)]
    struct S {
        left: Cell<Option<[f32; 4]>>,
        left_unscrolled: Cell<Option<[f32; 4]>>,
        right: Cell<Option<[f32; 4]>>,
        right_unscrolled: Cell<Option<[f32; 4]>>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.left.set(cx.window_layout("left-pin"));
        s.left_unscrolled.set(cx.layout("left-pin"));
        s.right.set(cx.window_layout("right-pin"));
        s.right_unscrolled.set(cx.layout("right-pin"));

        col().size(300.0, 200.0).child(
            col()
                .key("scroll")
                .size(300.0, 200.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_x()
                .child(
                    col()
                        .key("track")
                        .size(1200.0, 200.0)
                        // Content right = 100 + 320 - 20 = 400.
                        .child(
                            col()
                                .key("left-band")
                                .absolute(100.0, 0.0)
                                .size(320.0, 40.0)
                                .pr(20.0)
                                .child(
                                    el().key("left-pin")
                                        .absolute(0.0, 0.0)
                                        .size(60.0, 40.0)
                                        .sticky_left(10.0),
                                ),
                        )
                        // Content left = 400 + 20 = 420; natural right-pin x = 700..760.
                        .child(
                            col()
                                .key("right-band")
                                .absolute(400.0, 60.0)
                                .size(360.0, 40.0)
                                .pl(20.0)
                                .child(
                                    el().key("right-pin")
                                        .absolute(300.0, 0.0)
                                        .size(60.0, 40.0)
                                        .sticky_right(10.0),
                                ),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    // scroll_x = 0: left-pin unstuck at 100; right-pin already clamped to band left padding 420.
    assert_eq!(rt.state.left.get(), Some([100.0, 0.0, 60.0, 40.0]));
    assert_eq!(rt.state.right.get(), Some([420.0, 60.0, 60.0, 40.0]));
    assert_eq!(find(&rt, "right-pin").rect, [420.0, 60.0, 60.0, 40.0]);
    assert_eq!(
        rt.state.right_unscrolled.get(),
        Some([700.0, 60.0, 60.0, 40.0])
    );

    // scroll_x = 200: both stuck (left at 10, right at 300 - 10 - 60 = 230).
    scroll_to(&mut rt, "scroll", 200.0, 0.0);
    assert_eq!(rt.state.left.get(), Some([10.0, 0.0, 60.0, 40.0]));
    assert_eq!(find(&rt, "left-pin").rect, [10.0, 0.0, 60.0, 40.0]);
    assert_eq!(
        rt.state.left_unscrolled.get(),
        Some([100.0, 0.0, 60.0, 40.0])
    );
    assert_eq!(rt.state.right.get(), Some([230.0, 60.0, 60.0, 40.0]));
    assert_eq!(find(&rt, "right-pin").rect, [230.0, 60.0, 60.0, 40.0]);

    // scroll_x = 350: left-pin clamped to band right padding (400 - 350 - 60 = -10).
    scroll_to(&mut rt, "scroll", 350.0, 0.0);
    assert_eq!(rt.state.left.get(), Some([-10.0, 0.0, 60.0, 40.0]));
    assert_eq!(find(&rt, "left-pin").rect, [-10.0, 0.0, 60.0, 40.0]);
    assert_eq!(rt.state.right.get(), Some([230.0, 60.0, 60.0, 40.0]));

    // scroll_x = 600: right-pin released past its threshold (700 - 600 = 100).
    scroll_to(&mut rt, "scroll", 600.0, 0.0);
    assert_eq!(rt.state.right.get(), Some([100.0, 60.0, 60.0, 40.0]));
    assert_eq!(find(&rt, "right-pin").rect, [100.0, 60.0, 60.0, 40.0]);
}

#[test]
fn window_layout_handles_nested_sticky_ancestors_and_nested_viewports() {
    // 1. Orthogonal nested sticky: sticky_top header containing sticky_right trailing cell + child.
    #[derive(Default)]
    struct TwoAxis {
        c9: Cell<Option<[f32; 4]>>,
        c9_btn: Cell<Option<[f32; 4]>>,
        c9_unscrolled: Cell<Option<[f32; 4]>>,
    }

    fn two_axis_view(s: &TwoAxis, cx: &mut Cx<TwoAxis>) -> El {
        s.c9.set(cx.window_layout("header/c9"));
        s.c9_btn.set(cx.window_layout("c9-btn"));
        s.c9_unscrolled.set(cx.layout("header/c9"));

        col().size(480.0, 200.0).child(
            col()
                .key("scroll")
                .size(480.0, 200.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_xy()
                .child(
                    col().key("content").size(1200.0, 800.0).child(
                        col()
                            .key("header")
                            .size(1200.0, 30.0)
                            .sticky_top(0.0)
                            .child(
                                col()
                                    .key("c9")
                                    .absolute(1080.0, 0.0)
                                    .size(120.0, 30.0)
                                    .sticky_right(0.0)
                                    .child(el().key("c9-btn").absolute(10.0, 5.0).size(20.0, 20.0)),
                            ),
                    ),
                ),
        )
    }

    let mut rt = Runtime::new(
        TwoAxis::default(),
        two_axis_view,
        (480.0, 200.0),
        Env::new(true, 1.0),
    );
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.c9.get(), Some([360.0, 0.0, 120.0, 30.0]));
    assert_eq!(rt.state.c9_btn.get(), Some([370.0, 5.0, 20.0, 20.0]));
    assert_eq!(
        rt.state.c9_unscrolled.get(),
        Some([1080.0, 0.0, 120.0, 30.0])
    );

    scroll_to(&mut rt, "scroll", 132.0, 90.0);
    assert_eq!(rt.state.c9.get(), Some([360.0, 0.0, 120.0, 30.0]));
    assert_eq!(find(&rt, "c9").rect, [360.0, 0.0, 120.0, 30.0]);
    assert_eq!(rt.state.c9_btn.get(), Some([370.0, 5.0, 20.0, 20.0]));
    assert_eq!(find(&rt, "c9-btn").rect, [370.0, 5.0, 20.0, 20.0]);

    // 2. Same-axis nested sticky_top inside the same scroll viewport (no double-counting).
    #[derive(Default)]
    struct NestedY {
        inner: Cell<Option<[f32; 4]>>,
        inner_low: Cell<Option<[f32; 4]>>,
    }

    fn nested_y_view(s: &NestedY, cx: &mut Cx<NestedY>) -> El {
        s.inner.set(cx.window_layout("inner"));
        s.inner_low.set(cx.window_layout("inner-low"));

        col().size(300.0, 300.0).child(
            col()
                .key("scroll")
                .size(300.0, 300.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col().key("content").size(300.0, 1000.0).child(
                        col()
                            .key("sec")
                            .absolute(0.0, 0.0)
                            .size(300.0, 300.0)
                            .child(
                                col()
                                    .key("outer")
                                    .absolute(0.0, 0.0)
                                    .size(300.0, 200.0)
                                    .sticky_top(0.0)
                                    .child(
                                        el().key("inner")
                                            .absolute(0.0, 20.0)
                                            .size(300.0, 40.0)
                                            .sticky_top(10.0),
                                    )
                                    .child(
                                        el().key("inner-low")
                                            .absolute(0.0, 20.0)
                                            .size(300.0, 40.0)
                                            .sticky_top(30.0),
                                    ),
                            ),
                    ),
                ),
        )
    }

    let mut ny = Runtime::new(
        NestedY::default(),
        nested_y_view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    for _ in 0..3 {
        ny.frame(1.0 / 60.0);
    }
    assert_eq!(ny.state.inner.get(), Some([0.0, 20.0, 300.0, 40.0]));
    assert_eq!(ny.state.inner_low.get(), Some([0.0, 30.0, 300.0, 40.0]));

    for (sy, exp_inner, exp_low) in [(80.0, 20.0, 30.0), (140.0, 10.0, 30.0), (260.0, 0.0, 0.0)] {
        scroll_to(&mut ny, "scroll", 0.0, sy);
        assert_eq!(
            ny.state.inner.get(),
            Some([0.0, exp_inner, 300.0, 40.0]),
            "scroll_y={sy}"
        );
        assert_eq!(find(&ny, "inner").rect, [0.0, exp_inner, 300.0, 40.0]);
        assert_eq!(
            ny.state.inner_low.get(),
            Some([0.0, exp_low, 300.0, 40.0]),
            "scroll_y={sy}"
        );
        assert_eq!(find(&ny, "inner-low").rect, [0.0, exp_low, 300.0, 40.0]);
    }

    // 3. Same-axis nested sticky_right inside the same horizontal scroll viewport.
    #[derive(Default)]
    struct NestedX {
        inner: Cell<Option<[f32; 4]>>,
    }

    fn nested_x_view(s: &NestedX, cx: &mut Cx<NestedX>) -> El {
        s.inner.set(cx.window_layout("inner"));

        col().size(300.0, 100.0).child(
            col()
                .key("scroll")
                .size(300.0, 100.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_x()
                .child(
                    col().key("content").size(1000.0, 100.0).child(
                        col()
                            .key("outer")
                            .absolute(600.0, 0.0)
                            .size(400.0, 100.0)
                            .sticky_right(0.0)
                            .child(
                                el().key("inner")
                                    .absolute(300.0, 0.0)
                                    .size(100.0, 100.0)
                                    .sticky_right(10.0),
                            ),
                    ),
                ),
        )
    }

    let mut nx = Runtime::new(
        NestedX::default(),
        nested_x_view,
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    for _ in 0..3 {
        nx.frame(1.0 / 60.0);
    }
    assert_eq!(nx.state.inner.get(), Some([190.0, 0.0, 100.0, 100.0]));
    assert_eq!(find(&nx, "inner").rect, [190.0, 0.0, 100.0, 100.0]);
    scroll_to(&mut nx, "scroll", 400.0, 0.0);
    assert_eq!(nx.state.inner.get(), Some([190.0, 0.0, 100.0, 100.0]));
    assert_eq!(find(&nx, "inner").rect, [190.0, 0.0, 100.0, 100.0]);

    // 4. Nested scroll viewport nested inside a stuck outer sticky ancestor.
    #[derive(Default)]
    struct NestedVp {
        inner: Cell<Option<[f32; 4]>>,
        inner_unscrolled: Cell<Option<[f32; 4]>>,
    }

    fn nested_vp_view(s: &NestedVp, cx: &mut Cx<NestedVp>) -> El {
        s.inner.set(cx.window_layout("inner-sticky"));
        s.inner_unscrolled.set(cx.layout("inner-sticky"));

        col().size(300.0, 300.0).child(
            col()
                .key("outer-scroll")
                .size(300.0, 300.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col().key("content").size(300.0, 900.0).child(
                        col()
                            .key("outer-sticky")
                            .absolute(0.0, 0.0)
                            .size(300.0, 200.0)
                            .sticky_top(0.0)
                            .child(
                                col()
                                    .key("inner-scroll")
                                    .absolute(0.0, 40.0)
                                    .size(300.0, 120.0)
                                    .scroll(ScrollSpec {
                                        stick_bottom: false,
                                    })
                                    .child(
                                        col().key("inner-content").size(300.0, 500.0).child(
                                            el().key("inner-sticky")
                                                .absolute(0.0, 0.0)
                                                .size(300.0, 20.0)
                                                .sticky_top(5.0),
                                        ),
                                    ),
                            ),
                    ),
                ),
        )
    }

    let mut nvp = Runtime::new(
        NestedVp::default(),
        nested_vp_view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    for _ in 0..3 {
        nvp.frame(1.0 / 60.0);
    }
    assert_eq!(nvp.state.inner.get(), Some([0.0, 45.0, 300.0, 20.0]));
    assert_eq!(
        nvp.state.inner_unscrolled.get(),
        Some([0.0, 40.0, 300.0, 20.0])
    );

    scroll_to(&mut nvp, "outer-scroll", 0.0, 100.0);
    scroll_to(&mut nvp, "inner-scroll", 0.0, 60.0);
    assert_eq!(nvp.state.inner.get(), Some([0.0, 45.0, 300.0, 20.0]));
    assert_eq!(find(&nvp, "inner-sticky").rect, [0.0, 45.0, 300.0, 20.0]);
}

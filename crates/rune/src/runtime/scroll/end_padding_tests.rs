use super::mode::ScrollMode;
use super::{GlideTo, NodeId};
use crate::{
    Color, Cx, Direction, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row,
};

const DT: f64 = 1.0 / 60.0;

fn element_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
        .id
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) {
    for _ in 0..max_frames {
        if !rt.frame(DT) {
            return;
        }
    }
    panic!("runtime did not settle within {max_frames} frames");
}

#[test]
fn vertical_padded_and_border_layout_scroll_range_and_empty_viewport() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 300.0)
            .child(
                col()
                    .key("padded")
                    .size(200.0, 100.0)
                    .padding(16.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("last-padded").w_full().h(200.0).fill(Color::WHITE)),
            )
            .child(
                col()
                    .key("bordered")
                    .size(200.0, 100.0)
                    .padding(16.0)
                    .border(2.0, Color::WHITE)
                    .border_layout()
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("last-bordered").w_full().h(200.0).fill(Color::WHITE)),
            )
            .child(
                col()
                    .key("empty")
                    .size(200.0, 40.0)
                    .padding(24.0)
                    .border(2.0, Color::WHITE)
                    .border_layout()
                    .scroll(ScrollSpec { stick_bottom: false }),
            )
    }

    let mut rt = Runtime::new((), view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Padded viewport: 16 top + 200 child + 16 bottom - 100 viewport = 132.
    assert_eq!(rt.scroll_max_f64("padded").unwrap().1, 132.0);
    // Padded + laid-out border viewport: 18 top + 200 child + 18 bottom - 100 viewport = 136.
    assert_eq!(rt.scroll_max_f64("bordered").unwrap().1, 136.0);
    // Empty 0-child padded viewport never scrolls its empty padding even when insets exceed height.
    assert_eq!(rt.scroll_max_f64("empty").unwrap().1, 0.0);

    rt.update(|_, tx| {
        tx.scroll_to_instant("padded", 0.0, 10_000.0);
        tx.scroll_to_instant("bordered", 0.0, 10_000.0);
        tx.scroll_to_instant("empty", 0.0, 100.0);
    });
    rt.frame(DT);

    assert_eq!(rt.scroll_offset_f64("padded").unwrap().1, 132.0);
    assert_eq!(rt.scroll_offset_f64("bordered").unwrap().1, 136.0);
    assert_eq!(rt.scroll_offset_f64("empty").unwrap().1, 0.0);

    let padded_vp = element_rect(&rt, "padded");
    let last_padded = element_rect(&rt, "last-padded");
    let padded_clearance = (padded_vp[1] + padded_vp[3]) - (last_padded[1] + last_padded[3]);
    assert!(
        (padded_clearance - 16.0).abs() < 1e-3,
        "bottom padding clearance expected 16 pt, got {padded_clearance}"
    );

    let bordered_vp = element_rect(&rt, "bordered");
    let last_bordered = element_rect(&rt, "last-bordered");
    let bordered_clearance =
        (bordered_vp[1] + bordered_vp[3]) - (last_bordered[1] + last_bordered[3]);
    assert!(
        (bordered_clearance - 18.0).abs() < 1e-3,
        "bottom padding + border clearance expected 18 pt, got {bordered_clearance}"
    );
}

#[test]
fn horizontal_padded_viewport_ltr_and_rtl_reveal_and_scroll_slots() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Clone, Copy)]
    struct StripState {
        dir: Direction,
        start_pad: f32,
        end_pad: f32,
    }

    fn strip_view(s: &StripState, _: &mut Cx<StripState>) -> El {
        col()
            .size(200.0, 120.0)
            .child(
                col()
                    .key("strip")
                    .size(200.0, 60.0)
                    .dir(s.dir)
                    .pl(s.start_pad)
                    .pr(s.end_pad)
                    .scroll_x()
                    .scroll_margin(s.end_pad)
                    .child(
                        row()
                            .child(el().key("first").size(120.0, 40.0).fill(Color::WHITE))
                            .child(el().key("last").size(120.0, 40.0).fill(Color::WHITE)),
                    ),
            )
            .child(
                col()
                    .key("empty")
                    .size(200.0, 40.0)
                    .dir(s.dir)
                    .pl(s.start_pad)
                    .pr(s.end_pad)
                    .scroll_x(),
            )
    }

    // Both LTR (`ins[2] == 20`) and RTL (`pl`/`pr` mirror to `ins[0] == 20`) include the 20 pt end
    // inset in `st.x.max` and let `Tx::scroll_into_view` reach the end padding.
    for dir in [Direction::Ltr, Direction::Rtl] {
        let mut rt = Runtime::new(
            StripState { dir, start_pad: 4.0, end_pad: 20.0 },
            strip_view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        // 4 start + 240 items + 20 end - 200 viewport = 64.
        assert_eq!(rt.scroll_max_f64("strip").unwrap().0, 64.0, "{dir:?}");
        assert_eq!(rt.scroll_max_f64("empty").unwrap().0, 0.0, "{dir:?}");

        rt.update(|_, tx| tx.scroll_into_view("last"));
        rt.frame(DT);
        assert_eq!(
            rt.scroll_offset_f64("strip").unwrap().0,
            64.0,
            "{dir:?}: scroll_into_view on last item must reach end padding"
        );

        let vp = element_rect(&rt, "strip");
        let last = element_rect(&rt, "last");
        let end_clearance = match dir {
            Direction::Ltr => (vp[0] + vp[2]) - (last[0] + last[2]),
            Direction::Rtl => last[0] - vp[0],
            Direction::Auto => unreachable!(),
        };
        assert!(
            (end_clearance - 20.0).abs() < 1e-3,
            "{dir:?}: expected 20 pt end clearance, got {end_clearance}"
        );
    }

    // RTL with start-only padding (`pl(20.0)` -> physical right `ins[2] == 20.0`, physical left
    // `ins[0] == 0.0`): start padding shifts content once and is not double-counted as end padding.
    let mut rt_rtl_start = Runtime::new(
        StripState { dir: Direction::Rtl, start_pad: 20.0, end_pad: 0.0 },
        strip_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_rtl_start.frame(0.0);
    assert_eq!(rt_rtl_start.scroll_max_f64("strip").unwrap().0, 60.0);
    rt_rtl_start.update(|_, tx| tx.scroll_to_x("strip", 9_999.0));
    rt_rtl_start.frame(DT);
    let last_rtl = element_rect(&rt_rtl_start, "last");
    assert!(last_rtl[0].abs() < 1e-3, "zero physical-left end inset lands flush at 0, got {}", last_rtl[0]);

    // `record_scroll_slots` / `plain_scroll_overflow_x` bit-exact parity with `st.x.max` in both
    // LTR and RTL while horizontal momentum steps through the fast scroll cycle.
    fn cycle_view(dir: &Direction, _: &mut Cx<Direction>) -> El {
        col().size(260.0, 60.0).child(
            col()
                .key("strip")
                .size(260.0, 60.0)
                .dir(*dir)
                .pl(4.0)
                .pr(20.0)
                .scroll_x()
                .child(
                    row()
                        .w(480.0)
                        .h(40.0)
                        .pl(80.0)
                        .child(el().key("mid").size(40.0, 40.0).fill(Color::WHITE)),
                ),
        )
    }

    for dir in [Direction::Ltr, Direction::Rtl] {
        let mut rt = Runtime::new(dir, cycle_view, (260.0, 60.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        // 4 start + 480 child + 20 end - 260 viewport = 244.
        assert_eq!(rt.scroll_max_f64("strip").unwrap().0, 244.0, "{dir:?}");

        rt.update(|_, tx| tx.scroll_to_x("strip", 20.0));
        rt.frame(DT);
        rt.frame(0.1);
        let vx = match dir {
            Direction::Ltr => -120.0,
            Direction::Rtl => 120.0,
            Direction::Auto => unreachable!(),
        };
        rt.fling_xy(130.0, 30.0, vx, 0.0);
        rt.frame(DT);

        let res = rt.core_mut().loop_step_checked(DT);
        rt.frame(DT);
        assert_eq!(
            res,
            Err("checked against an ordinary frame"),
            "{dir:?}: plain_scroll_overflow_x must match st.x.max bit-for-bit in fast scroll cycle"
        );
        assert_eq!(
            rt.core_mut().loop_checked(),
            Some((0, 0.0)),
            "{dir:?}: fast scroll cycle must match ordinary paint bit-for-bit"
        );
    }
}

#[test]
fn stick_bottom_padded_growth_stack_threshold_and_shrunk_end() {
    struct GrowthState {
        rows: Vec<f32>,
        stick_bottom: bool,
    }

    fn view(s: &GrowthState, _: &mut Cx<GrowthState>) -> El {
        let stack = s.rows.iter().enumerate().fold(
            col().key("stack").w_full().growth(GrowthSpec::default()),
            |c, (idx, &h)| c.child(el().key(format!("r{idx}")).w_full().h(h).fill(Color::WHITE)),
        );
        col().size(200.0, 120.0).child(
            col()
                .key("vp")
                .size(200.0, 120.0)
                .padding(16.0)
                .scroll(ScrollSpec { stick_bottom: s.stick_bottom })
                .child(stack),
        )
    }

    // 1. Pinned stick_bottom viewport crossing the bottom-padding threshold (`16 + 100 = 116 < 120`,
    //    but `16 + 100 + 16 = 132 > 120`, so `max = 12`).
    let mut rt = Runtime::new(
        GrowthState { rows: vec![40.0, 40.0], stick_bottom: true },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    let vp_id = node_id(&rt, "vp");
    assert_eq!(rt.scroll_max_f64("vp").unwrap().1, 0.0);
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);
    assert!(rt.scroll.scrolls[&vp_id].pinned());

    rt.update(|s, _| s.rows.push(20.0));
    settle(&mut rt, 300);
    assert!((rt.scroll_max_f64("vp").unwrap().1 - 12.0).abs() < 1e-3);
    assert!((rt.scroll_offset_f64("vp").unwrap().1 - 12.0).abs() < 1e-3);
    assert!(rt.scroll.scrolls[&vp_id].pinned());
    let r2 = element_rect(&rt, "r2");
    assert!(
        ((r2[1] + r2[3]) - 104.0).abs() < 1e-2,
        "last row must rest 16 pt above 120 pt bottom edge, got bottom {}",
        r2[1] + r2[3]
    );

    // Grow further past the viewport, then shrink back to the threshold: stays pinned with 16 pt
    // bottom padding intact.
    rt.update(|s, _| s.rows.extend([40.0, 40.0, 40.0]));
    settle(&mut rt, 300);
    assert!((rt.scroll_max_f64("vp").unwrap().1 - 132.0).abs() < 1e-3);
    assert!((rt.scroll_offset_f64("vp").unwrap().1 - 132.0).abs() < 1e-3);

    rt.update(|s, _| s.rows.truncate(3));
    settle(&mut rt, 300);
    assert!((rt.scroll_max_f64("vp").unwrap().1 - 12.0).abs() < 1e-3);
    assert!((rt.scroll_offset_f64("vp").unwrap().1 - 12.0).abs() < 1e-3);
    assert!(rt.scroll.scrolls[&vp_id].pinned());

    // 2. Unpinned viewport scrolled past the new end (100.0 < 132.0, > 12.0) when growth stack
    //    shrinks: `ease_to_shrunk_end` targets `12.0` (including the 16 pt bottom padding), not `0.0`.
    let mut rt_shrink = Runtime::new(
        GrowthState { rows: vec![40.0, 40.0, 20.0, 40.0, 40.0, 40.0], stick_bottom: false },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_shrink.set_system_reduced_motion(false);
    rt_shrink.frame(0.0);
    let shrink_id = node_id(&rt_shrink, "vp");
    assert!((rt_shrink.scroll_max_f64("vp").unwrap().1 - 132.0).abs() < 1e-3);

    rt_shrink.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 100.0));
    rt_shrink.frame(DT);
    assert!((rt_shrink.scroll_offset_f64("vp").unwrap().1 - 100.0).abs() < 1e-3);

    rt_shrink.update(|s, _| s.rows.truncate(3));
    rt_shrink.frame(DT);
    let mode = rt_shrink.scroll.scrolls[&shrink_id].mode;
    match mode {
        ScrollMode::Glide { to: GlideTo::ShrunkEnd(end), .. } => {
            assert!(
                (end - 12.0).abs() < 1e-3,
                "ease_to_shrunk_end must include bottom padding (expected 12.0, got {end})"
            );
        }
        other => panic!("expected GlideTo::ShrunkEnd while rows close, got {other:?}"),
    }

    settle(&mut rt_shrink, 300);
    assert!((rt_shrink.scroll_max_f64("vp").unwrap().1 - 12.0).abs() < 1e-3);
    assert!((rt_shrink.scroll_offset_f64("vp").unwrap().1 - 12.0).abs() < 1e-3);
    let last_after = element_rect(&rt_shrink, "r2");
    assert!(
        ((last_after[1] + last_after[3]) - 104.0).abs() < 1e-2,
        "shrunk-end landing must preserve 16 pt bottom padding, got bottom {}",
        last_after[1] + last_after[3]
    );
}

#[test]
fn virtual_padded_viewport_reports_end_visible_rows_at_max_scroll() {
    #[derive(Default)]
    struct VirtualState {
        visible: Vec<std::ops::Range<usize>>,
    }

    fn view(_: &VirtualState, _: &mut Cx<VirtualState>) -> El {
        col().size(200.0, 100.0).child(
            col()
                .key("vp")
                .size(200.0, 100.0)
                .pb(20.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            10,
                            20.0,
                            |_: &VirtualState, i| std::borrow::Cow::Owned(format!("r{i}")),
                            |_: &VirtualState, _| el().w_full().h(20.0).fill(Color::WHITE),
                        )
                        .on_visible_rows(|s: &mut VirtualState, r| {
                            s.visible.push(r);
                            false
                        }),
                ),
        )
    }

    let mut rt = Runtime::new(VirtualState::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt, 60);

    // 10 * 20 pt rows + 20 pt viewport bottom padding - 100 pt viewport = 120 pt max scroll.
    assert_eq!(rt.scroll_max_f64("vp").unwrap().1, 120.0);
    assert_eq!(rt.state.visible.last(), Some(&(0..5)));

    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 120.0));
    settle(&mut rt, 60);

    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 120.0);
    assert_eq!(
        rt.state.visible.last(),
        Some(&(6..10)),
        "scrolling to max 120 with 20 pt bottom padding must report rows 6..10, got {:?}",
        rt.state.visible
    );
    let v = rt.commit.virtuals.values().next().expect("virtual list");
    assert_eq!(v.camera_max_offset(), 120.0);
    assert_eq!(v.visible_range(120.0, false), 6..10);
    assert_eq!(v.visible_range(0.0, true), 6..10);
}

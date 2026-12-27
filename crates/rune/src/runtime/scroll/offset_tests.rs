use super::*;
use crate::el::{col, el, row};
use crate::WheelEvent;

const DT: f64 = 1.0 / 60.0;

#[derive(Default)]
struct VState {
    rows: usize,
    stick_bottom: bool,
}

fn vertical_view(s: &VState, _: &mut Cx<VState>) -> El {
    let rows = col().key("rows").w_full()
        .children((0..s.rows).map(|k| el().key(format!("r{k}")).w_full().h(50.0)));
    let spec = if s.stick_bottom { ScrollSpec::stick_bottom() } else { ScrollSpec::default() };
    col().size(200.0, 200.0)
        .child(col().key("scroll").size(200.0, 200.0).scroll(spec).child(rows))
}

fn scroll_state<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a ScrollState {
    let i = rt.tree.find_slot(|n| n.named(key)).unwrap_or_else(|| panic!("missing {key}"));
    let id = rt.tree.node(i).id;
    rt.scroll.scrolls.get(&id).unwrap_or_else(|| panic!("no scroll state for {key}"))
}

#[test]
fn stop_scroll_halts_vertical_glide_and_settles_idle() {
    let mut rt = Runtime::new(VState { rows: 40, stick_bottom: false }, vertical_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| tx.scroll_to_with("scroll", 0.0, 1000.0, Spring::new(0.25, 0.0)));
    for _ in 0..5 {
        assert!(rt.frame(DT));
    }
    let mid = scroll_state(&rt, "scroll").offset;
    assert!(mid > 10.0 && mid < 900.0, "mid-glide: {mid}");
    assert!(scroll_state(&rt, "scroll").glide().is_some());
    assert!(scroll_state(&rt, "scroll").spring.is_some());

    rt.update(|_, tx| tx.stop_scroll("scroll"));
    assert!(!rt.frame(DT), "halted glide settles idle on the stop frame");
    assert_eq!(scroll_state(&rt, "scroll").offset, mid, "offset frozen at drawn position");
    assert!(scroll_state(&rt, "scroll").glide().is_none());
    assert!(scroll_state(&rt, "scroll").spring.is_none());

    assert!(!rt.frame(DT), "subsequent frame stays idle");
    assert_eq!(scroll_state(&rt, "scroll").offset, mid);
}

#[test]
fn stop_scroll_halts_vertical_and_horizontal_flings() {
    // Vertical fling on El::scroll(ScrollSpec::default()).
    let mut rt = Runtime::new(VState { rows: 40, stick_bottom: false }, vertical_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.fling(100.0, 100.0, -1800.0);
    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let mid_y = scroll_state(&rt, "scroll").offset;
    assert!(mid_y > 10.0, "vertical fling moved: {mid_y}");
    assert!(scroll_state(&rt, "scroll").coast().abs() > 1.0);

    rt.update(|_, tx| tx.stop_scroll("scroll"));
    assert!(!rt.frame(DT), "vertical fling settles idle");
    assert_eq!(scroll_state(&rt, "scroll").offset, mid_y);
    assert_eq!(scroll_state(&rt, "scroll").coast(), 0.0);

    // Horizontal fling on horizontal-only El::scroll_x().
    fn strip_view(_: &(), _: &mut Cx<()>) -> El {
        let tiles = row().children((0..20).map(|k| el().key(format!("t{k}")).size(100.0, 100.0)));
        col().size(200.0, 100.0)
            .child(col().key("strip").size(200.0, 100.0).scroll_x().child(tiles))
    }
    let mut rt = Runtime::new((), strip_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.fling_xy(100.0, 50.0, -1800.0, 0.0);
    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let mid_x = scroll_state(&rt, "strip").x.offset;
    assert!(mid_x > 10.0, "horizontal fling moved: {mid_x}");
    assert!(scroll_state(&rt, "strip").x.coast().abs() > 1.0);

    rt.update(|_, tx| tx.stop_scroll("strip"));
    assert!(!rt.frame(DT), "horizontal fling settles idle");
    assert_eq!(scroll_state(&rt, "strip").x.offset, mid_x);
    assert_eq!(scroll_state(&rt, "strip").x.coast(), 0.0);
}

#[test]
fn stop_scroll_halts_both_axes_of_scroll_xy_and_resolves_descendant_keys() {
    fn board_view(_: &(), _: &mut Cx<()>) -> El {
        let board = (0..10).fold(col(), |c, r| {
            c.child((0..10).fold(row(), |rw, i| rw.child(el().key(format!("c{r}-{i}")).size(100.0, 100.0))))
        });
        col().size(200.0, 200.0)
            .child(col().key("board").size(200.0, 200.0).scroll_xy().child(board))
    }
    let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| tx.scroll_to("board", 500.0, 600.0));
    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let st = scroll_state(&rt, "board");
    let (mid_x, mid_y) = (st.x.offset, st.offset);
    assert!(mid_x > 5.0 && mid_x < 500.0 && mid_y > 5.0 && mid_y < 600.0, "both axes mid-glide: ({mid_x}, {mid_y})");

    // Passing a descendant key resolves to its enclosing scroll viewport.
    rt.update(|_, tx| tx.stop_scroll("c2-2"));
    assert!(!rt.frame(DT), "both axes halted and settled idle");
    let st = scroll_state(&rt, "board");
    assert_eq!((st.x.offset, st.offset), (mid_x, mid_y));
    assert_eq!(st.x.motion, XMotion::Rest);
    assert!(st.glide().is_none());
}

#[test]
fn stop_scroll_halts_notched_wheel_ease_on_both_axes() {
    fn board_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0)
            .child(col().key("board").size(200.0, 200.0).scroll_xy().child(el().size(1500.0, 1500.0)))
    }
    let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.wheel_event(WheelEvent::new(0.0, -120.0).at(100.0, 100.0).notch(true));
    assert!(rt.frame(DT), "vertical wheel ease running");
    let mid_y = scroll_state(&rt, "board").offset;
    assert!(scroll_state(&rt, "board").mode.wheel().is_some());

    rt.update(|_, tx| tx.stop_scroll("board"));
    assert!(!rt.frame(DT), "vertical wheel ease stopped and settled idle");
    assert_eq!(scroll_state(&rt, "board").offset, mid_y);
    assert!(scroll_state(&rt, "board").mode.wheel().is_none());

    rt.wheel_event(WheelEvent::new(-120.0, 0.0).at(100.0, 100.0).notch(true));
    assert!(rt.frame(DT), "horizontal wheel ease running");
    let mid_x = scroll_state(&rt, "board").x.offset;
    assert!(matches!(scroll_state(&rt, "board").x.motion, XMotion::Wheel(_)));

    rt.update(|_, tx| tx.stop_scroll("board"));
    assert!(!rt.frame(DT), "horizontal wheel ease stopped and settled idle");
    assert_eq!(scroll_state(&rt, "board").x.offset, mid_x);
    assert_eq!(scroll_state(&rt, "board").x.motion, XMotion::Rest);
}

#[test]
fn stop_scroll_drops_pending_reveal_for_target_only() {
    fn two_lists(_: &(), _: &mut Cx<()>) -> El {
        let pane = |name: &'static str| {
            let rows = col().w_full().children((0..40).map(|k| el().key(format!("r{k}")).w_full().h(50.0)));
            col().key(name).size(150.0, 200.0).scroll(ScrollSpec::default()).child(rows)
        };
        row().size(300.0, 200.0).child(pane("left")).child(pane("right"))
    }
    let mut rt = Runtime::new((), two_lists, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.scroll_center("left/r30");
        tx.scroll_center("right/r30");
    });
    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let left_mid = scroll_state(&rt, "left").offset;
    assert!(left_mid > 10.0 && left_mid < 1400.0, "left mid-glide: {left_mid}");
    assert_eq!(rt.scroll.requests.reveals().count(), 2, "both viewports hold a pending reveal");

    rt.update(|_, tx| tx.stop_scroll("left"));
    assert!(rt.frame(DT), "right is still gliding");
    assert_eq!(scroll_state(&rt, "left").offset, left_mid, "left stopped where it was");
    assert!(scroll_state(&rt, "left").glide().is_none());
    assert_eq!(rt.scroll.requests.reveals().count(), 1, "only left's pending reveal was dropped");
    assert!(rt.scroll.requests.reveals().all(|r| r.viewport.ends_with("right")));

    for _ in 0..240 {
        if !rt.frame(DT) { break; }
    }
    assert_eq!(scroll_state(&rt, "left").offset, left_mid, "left stayed frozen while right finished");
    assert_eq!(scroll_state(&rt, "right").offset, 30.0 * 50.0 - 75.0, "right landed centred on r30");
}

#[test]
fn stop_scroll_keeps_pinned_stick_bottom_and_halts_glide_to_bottom() {
    let mut rt = Runtime::new(VState { rows: 20, stick_bottom: true }, vertical_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(scroll_state(&rt, "scroll").pinned(), "opens pinned at bottom");

    // Calling stop_scroll while already pinned keeps the pin.
    rt.update(|_, tx| tx.stop_scroll("scroll"));
    assert!(!rt.frame(DT));
    assert!(scroll_state(&rt, "scroll").pinned(), "pinned viewport stays pinned");
    rt.update(|s, tx| { s.rows = 22; tx.instant(); });
    rt.frame(DT);
    assert_eq!(scroll_state(&rt, "scroll").offset, 22.0 * 50.0 - 200.0, "new rows still follow bottom");

    // Glide to bottom from the top, then stop mid-glide: unpinned and frozen.
    rt.update(|_, tx| tx.scroll_to_y("scroll", 0.0));
    rt.frame(DT);
    assert_eq!(scroll_state(&rt, "scroll").offset, 0.0);
    assert!(!scroll_state(&rt, "scroll").pinned());

    rt.update(|_, tx| tx.scroll_to_bottom("scroll"));
    for _ in 0..3 {
        assert!(rt.frame(DT));
    }
    let mid = scroll_state(&rt, "scroll").offset;
    let end = scroll_state(&rt, "scroll").max;
    assert!(mid > 10.0 && mid < end - 10.0, "mid-glide to bottom: {mid} / {end}");

    rt.update(|_, tx| tx.stop_scroll("scroll"));
    assert!(!rt.frame(DT), "glide to bottom stopped idle");
    assert_eq!(scroll_state(&rt, "scroll").offset, mid);
    assert!(!scroll_state(&rt, "scroll").pinned(), "mid-glide stop does not pin");
    rt.update(|s, _| s.rows = 24);
    rt.frame(DT);
    assert_eq!(scroll_state(&rt, "scroll").offset, mid, "new rows do not pull stopped viewport to bottom");
}

#[test]
fn stop_scroll_handles_missing_key_live_only_and_same_tx_scroll() {
    let mut rt = Runtime::new(VState { rows: 40, stick_bottom: false }, vertical_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Missing key is a no-op and does not disturb another viewport's glide.
    rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 1000.0));
    for _ in 0..3 { assert!(rt.frame(DT)); }
    let before = scroll_state(&rt, "scroll").offset;
    rt.update(|_, tx| tx.stop_scroll("does-not-exist"));
    assert!(rt.frame(DT), "existing glide continues");
    assert!(scroll_state(&rt, "scroll").offset > before);

    // update_if returning false still processes stop_scroll without rebuilding the view.
    let mid = scroll_state(&rt, "scroll").offset;
    let commits_before = rt.commit.commits;
    assert!(rt.update_if(|_, tx| { tx.stop_scroll("scroll"); false }), "stop_scroll marks frame_work stale");
    assert!(!rt.frame(DT), "stopped without animating");
    assert_eq!(rt.commit.commits, commits_before, "no view commit needed to stop scroll");
    assert_eq!(scroll_state(&rt, "scroll").offset, mid);

    // stop_scroll followed by scroll_to in the same transaction starts the new glide from rest.
    rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 1500.0));
    for _ in 0..5 { assert!(rt.frame(DT)); }
    assert!(scroll_state(&rt, "scroll").glide().unwrap() > 100.0);
    rt.update(|_, tx| {
        tx.stop_scroll("scroll");
        tx.scroll_to("scroll", 0.0, 1500.0);
    });
    assert!(rt.frame(DT), "new glide started after stop_scroll");
    assert!(scroll_state(&rt, "scroll").glide().is_some());
}

fn feed_repro_view(appended: &bool, _: &mut Cx<bool>) -> El {
    let mut content = col()
        .w_full()
        .child(el().key("old").w_full().h(600.0).shrink_by(0.0));
    if *appended {
        content = content.child(el().w_full().h(1800.0).shrink_by(0.0));
    }
    col()
        .key("feed")
        .w_full()
        .h_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(content)
}

fn drawn_old_offset(rt: &Runtime<bool>) -> f32 {
    -rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("old"))
        .expect("missing old element")
        .rect[1]
}

fn large_board_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(200.0, 200.0).child(
        col()
            .key("board")
            .size(200.0, 200.0)
            .scroll_xy()
            .child(el().key("canvas").size(3000.0, 3000.0)),
    )
}

#[test]
fn scroll_to_glide_no_pre_jump_matches_repro_and_glides_to_target() {
    const VIEW: f32 = 300.0;
    const OLD: f32 = 600.0;
    const APPEND: f32 = 1800.0;
    let target = OLD + APPEND - VIEW; // 2100.0 (6 viewports beyond 300.0)
    let spring = Spring::new(0.18, 0.0);

    let mut rt = Runtime::new(false, feed_repro_view, (400.0, VIEW), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_bottom_instant("feed"));
    rt.frame(0.0);
    assert_eq!(drawn_old_offset(&rt), 300.0);

    rt.update(|appended, _| *appended = true);
    rt.frame(0.0);
    assert_eq!(drawn_old_offset(&rt), 300.0);

    rt.update(|_, tx| {
        tx.scroll_to_glide(
            "feed",
            0.0,
            target,
            crate::ScrollGlide::new().spring(spring).pre_jump(false),
        );
    });
    assert!(rt.frame(0.0), "glide stays active after frame(0.0)");
    assert_eq!(
        drawn_old_offset(&rt),
        300.0,
        "pre_jump(false) must leave frame(0.0) at the current 300 pt offset",
    );
    assert_eq!(scroll_state(&rt, "feed").offset, 300.0);

    assert!(rt.frame(DT), "first timed step continues gliding");
    let step1 = drawn_old_offset(&rt);
    assert!(
        step1 > 300.0 && step1 < 1500.0,
        "first timed step glides from 300 pt without jumping to 1500 pt: {step1}",
    );

    let mut prev = step1;
    let mut landed = false;
    for _ in 0..300 {
        let moving = rt.frame(DT);
        let cur = drawn_old_offset(&rt);
        assert!(cur >= prev - 1e-4, "monotonic glide toward target: {prev} -> {cur}");
        prev = cur;
        if !moving {
            landed = true;
            break;
        }
    }
    assert!(landed, "glide settles at target");
    assert_eq!(scroll_state(&rt, "feed").offset, f64::from(target));
    assert_eq!(drawn_old_offset(&rt), target);
}

#[test]
fn scroll_to_glide_no_pre_jump_covers_both_axes_and_reverse_direction() {
    let mut rt = Runtime::new((), large_board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| tx.scroll_to_instant("board", 100.0, 150.0));
    rt.frame(0.0);
    assert_eq!(scroll_state(&rt, "board").x.offset, 100.0);
    assert_eq!(scroll_state(&rt, "board").offset, 150.0);

    // Forward across > 2 viewports (400 pt) on both axes.
    let opts = crate::ScrollGlide::new()
        .spring(Spring::new(0.20, 0.0))
        .pre_jump(false);
    rt.update(|_, tx| tx.scroll_to_glide("board", 2200.0, 2400.0, opts));
    assert!(rt.frame(0.0));
    let st = scroll_state(&rt, "board");
    assert_eq!((st.x.offset, st.offset), (100.0, 150.0), "both axes hold current offset on frame(0.0)");

    assert!(rt.frame(DT));
    let st = scroll_state(&rt, "board");
    assert!(st.x.offset > 100.0 && st.x.offset < 1800.0, "x glided smoothly from 100: {}", st.x.offset);
    assert!(st.offset > 150.0 && st.offset < 2000.0, "y glided smoothly from 150: {}", st.offset);

    let mut landed = false;
    for _ in 0..300 {
        if !rt.frame(DT) {
            landed = true;
            break;
        }
    }
    assert!(landed, "forward 2D glide lands");
    let st = scroll_state(&rt, "board");
    assert_eq!((st.x.offset, st.offset), (2200.0, 2400.0));

    // Reverse back across > 2 viewports on both axes.
    rt.update(|_, tx| tx.scroll_to_glide("board", 100.0, 150.0, opts));
    assert!(rt.frame(0.0));
    let st = scroll_state(&rt, "board");
    assert_eq!((st.x.offset, st.offset), (2200.0, 2400.0), "reverse holds current offset on frame(0.0)");

    assert!(rt.frame(DT));
    let st = scroll_state(&rt, "board");
    assert!(st.x.offset < 2200.0 && st.x.offset > 500.0, "reverse x glided from 2200: {}", st.x.offset);
    assert!(st.offset < 2400.0 && st.offset > 550.0, "reverse y glided from 2400: {}", st.offset);

    let mut landed_back = false;
    for _ in 0..300 {
        if !rt.frame(DT) {
            landed_back = true;
            break;
        }
    }
    assert!(landed_back, "reverse 2D glide lands");
    let st = scroll_state(&rt, "board");
    assert_eq!((st.x.offset, st.offset), (100.0, 150.0));
}

#[test]
fn scroll_to_glide_default_keeps_two_viewport_pre_jump_on_both_axes() {
    assert_eq!(crate::ScrollGlide::new(), crate::ScrollGlide::default());

    // Vertical repro: default ScrollGlide clamps 300 -> 2100 - 2*300 = 1500 on frame(0.0).
    let mut rt = Runtime::new(false, feed_repro_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_bottom_instant("feed"));
    rt.frame(0.0);
    rt.update(|appended, _| *appended = true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_glide("feed", 0.0, 2100.0, crate::ScrollGlide::default()));
    assert!(rt.frame(0.0));
    assert_eq!(drawn_old_offset(&rt), 1500.0, "default ScrollGlide keeps 2-viewport vertical pre-jump");

    // Both axes on scroll_xy (200x200 viewport -> GLIDE_REACH * 200 = 400).
    let mut rt_xy = Runtime::new((), large_board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_xy.frame(0.0);
    rt_xy.update(|_, tx| tx.scroll_to_glide("board", 2200.0, 2400.0, crate::ScrollGlide::default()));
    assert!(rt_xy.frame(0.0));
    let st = scroll_state(&rt_xy, "board");
    assert_eq!((st.x.offset, st.offset), (1800.0, 2000.0), "default ScrollGlide clamps both axes");

    // Existing scroll_to_bottom keeps its 2-viewport pre-jump clamp.
    let mut rt_bot = Runtime::new(VState { rows: 60, stick_bottom: false }, vertical_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_bot.frame(0.0);
    rt_bot.update(|_, tx| tx.scroll_to_bottom("scroll"));
    assert!(rt_bot.frame(0.0));
    let end = scroll_state(&rt_bot, "scroll").max; // 60*50 - 200 = 2800
    assert_eq!(scroll_state(&rt_bot, "scroll").offset, end - 400.0, "scroll_to_bottom keeps pre-jump");
}

#[test]
fn scroll_to_glide_no_pre_jump_mid_glide_wheel_takes_over_from_current_offset() {
    let mut rt = Runtime::new(false, feed_repro_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_bottom_instant("feed"));
    rt.frame(0.0);
    rt.update(|appended, _| *appended = true);
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.scroll_to_glide(
            "feed",
            0.0,
            2100.0,
            crate::ScrollGlide::new()
                .spring(Spring::new(0.25, 0.0))
                .pre_jump(false),
        );
    });
    assert!(rt.frame(0.0));
    for _ in 0..3 {
        assert!(rt.frame(DT));
    }
    let mid = scroll_state(&rt, "feed").offset;
    assert!(mid > 310.0 && mid < 1200.0, "mid-glide before pre-jump threshold: {mid}");

    // Upward wheel input takes over from the currently displayed offset without snapping.
    rt.wheel_event(WheelEvent::new(0.0, 80.0).at(200.0, 150.0));
    rt.frame(DT);
    let after = scroll_state(&rt, "feed").offset;
    assert!(scroll_state(&rt, "feed").glide().is_none(), "wheel cancels active glide");
    assert!(
        after < mid && after > mid - 120.0,
        "upward wheel stepped from current mid-glide offset: mid={mid}, after={after}",
    );
}

#[test]
fn scroll_to_glide_no_pre_jump_honors_reduced_motion_and_tx_instant() {
    let opts = crate::ScrollGlide::new()
        .spring(Spring::new(0.18, 0.0))
        .pre_jump(false);

    // Reduced motion jumps straight to target on frame(0.0).
    let mut rt_rm = Runtime::new((), large_board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_rm.set_system_reduced_motion(true);
    rt_rm.frame(0.0);
    rt_rm.update(|_, tx| tx.scroll_to_glide("board", 2200.0, 2400.0, opts));
    assert!(!rt_rm.frame(0.0), "reduced motion settles immediately");
    let st = scroll_state(&rt_rm, "board");
    assert_eq!((st.x.offset, st.offset), (2200.0, 2400.0));
    assert!(st.glide().is_none());
    assert_eq!(st.x.motion, XMotion::Rest);

    // Tx::instant() in the same transaction jumps straight to target on frame(0.0).
    let mut rt_inst = Runtime::new((), large_board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_inst.frame(0.0);
    rt_inst.update(|_, tx| {
        tx.instant();
        tx.scroll_to_glide("board", 2200.0, 2400.0, opts);
    });
    assert!(!rt_inst.frame(0.0), "Tx::instant settles immediately");
    let st = scroll_state(&rt_inst, "board");
    assert_eq!((st.x.offset, st.offset), (2200.0, 2400.0));
    assert!(st.glide().is_none());
    assert_eq!(st.x.motion, XMotion::Rest);
}

#[test]
fn scroll_to_glide_composes_hand_and_no_pre_jump_and_preserves_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    #[derive(Default)]
    struct GlideHandState {
        clicks: Vec<usize>,
        sources: std::rc::Rc<std::cell::RefCell<Vec<crate::ScrollSource>>>,
    }
    fn view(s: &GlideHandState, _: &mut Cx<GlideHandState>) -> El {
        let rows = col().w_full().children((0..120).map(|k| {
            el().key(format!("r{k}"))
                .w_full()
                .h(20.0)
                .on_press(move |st: &mut GlideHandState| st.clicks.push(k))
        }));
        let log = s.sources.clone();
        col().size(200.0, 200.0).child(
            col()
                .key("scroll")
                .size(200.0, 200.0)
                .scroll(ScrollSpec::default())
                .on_scroll_offset(move |pos: crate::ScrollPos| log.borrow_mut().push(pos.source))
                .child(rows),
        )
    }

    let mut rt = Runtime::new(GlideHandState::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.pointer_down(100.0, 110.0);
    rt.frame(DT);
    rt.state.sources.borrow_mut().clear();

    // Target 1800 is 9 viewports away (> 2-viewport GLIDE_REACH = 400).
    rt.update(|_, tx| {
        tx.scroll_to_glide(
            "scroll",
            0.0,
            1800.0,
            crate::ScrollGlide::new()
                .spring(Spring::new(0.18, 0.0))
                .hand(true)
                .pre_jump(false),
        );
    });
    assert!(rt.frame(0.0));
    assert_eq!(scroll_state(&rt, "scroll").offset, 0.0, "hand + pre_jump(false) stays at 0 on frame(0.0)");
    // rt.update rebuilt the view's on_scroll_offset closure while pre_jump(false) kept offset at 0,
    // so the new handler's stationary frame(0.0) report is ScrollSource::None.
    assert_eq!(
        *rt.state.sources.borrow(),
        [crate::ScrollSource::None],
        "frame(0.0) without motion reports ScrollSource::None for the rebuilt handler",
    );
    rt.state.sources.borrow_mut().clear();

    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let mid = scroll_state(&rt, "scroll").offset;
    assert!(mid > 0.0 && mid < 1400.0, "gliding continuously from 0: {mid}");
    rt.pointer_up(100.0, 110.0);
    rt.frame(DT);
    assert!(rt.state.clicks.is_empty(), "hand(true) cancels held press inside scrolled viewport");
    let sources = rt.state.sources.borrow().clone();
    assert_eq!(sources.len(), 5, "every timed glide frame notifies on_scroll_offset: {sources:?}");
    assert!(
        sources.iter().all(|&src| src == crate::ScrollSource::Direct),
        "hand(true) reports ScrollSource::Direct on timed glide frames: {sources:?}",
    );
}

#[test]
fn collapse_tail_end_ignores_growing_stack_climbing_from_below() {
    let mut st = ScrollState::default();
    // Climbing from below into `(laid, laid + 0.5]`: never clamp regardless of `stack_growing`.
    st.offset = 817.78;
    st.max = 818.28;
    assert_eq!(st.collapse_tail_end(Some(818.0), false), None);
    assert_eq!(st.collapse_tail_end(Some(818.0), true), None);

    // Standing at `end` while the stack still has growing rows: never clamp.
    st.offset = 818.0;
    st.max = 818.28;
    assert_eq!(st.collapse_tail_end(Some(818.0), true), None);

    // Standing at `end` while a purely shrinking stack collapses its last 0.5 pt tail: hold `end`.
    assert_eq!(st.collapse_tail_end(Some(818.0), false), Some(818.0));

    // Already-pinned shrinking from above (`offset > end`): follow `max` smoothly without snapping.
    st.offset = 818.4;
    st.max = 818.28;
    assert_eq!(st.collapse_tail_end(Some(818.0), false), None);

    // End-to-end: a faster-opening fold row mounts while a slower tail shrinks, pushing presented
    // `max` up from below across `laid = 818.0` into `(818.0, 818.5]`. A pinned `stick_bottom`
    // viewport must keep `offset == max` on every frame with zero 1-frame clamp blip.
    #[derive(Default)]
    struct CrossState {
        mounted: bool,
    }
    fn view(s: &CrossState, _: &mut Cx<CrossState>) -> El {
        let mut rows = col()
            .key("rows")
            .w_full()
            .growth(crate::el::GrowthSpec::default())
            .child(el().key("base").w_full().h(945.0));
        if s.mounted {
            rows = rows.child(
                el().key("tool")
                    .w_full()
                    .h(54.0)
                    .fold_glide(Spring::new(0.20, 0.0)),
            );
        }
        rows = rows.child(
            el().key("tail")
                .w_full()
                .h(if s.mounted { 39.0 } else { 57.0 })
                .fold_glide(Spring::new(0.34, 0.0)),
        );
        col().size(240.0, 220.0).child(
            col()
                .key("scroll")
                .size(240.0, 220.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(rows),
        )
    }

    let mut rt = Runtime::new(CrossState::default(), view, (240.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(scroll_state(&rt, "scroll").max, 782.0);
    assert_eq!(scroll_state(&rt, "scroll").offset, 782.0);

    rt.update(|s, tx| {
        s.mounted = true;
        tx.grow_visible_tail("rows");
    });
    let mut crossed_window = false;
    for f in 0..240 {
        rt.frame(1.0 / 160.0);
        let st = scroll_state(&rt, "scroll");
        if st.max > 818.0 && st.max <= 818.5 {
            crossed_window = true;
        }
        assert!(
            (st.offset - st.max).abs() <= 1e-6,
            "frame {f}: pinned offset {} lagged max {} across laid=818.0",
            st.offset,
            st.max,
        );
    }
    assert!(crossed_window, "faster opening row + slower shrinking tail must cross (818.0, 818.5]");
}

#[test]
fn collapse_tail_end_preserves_hold_on_shrinking_pending_rewrap() {
    struct HoldState {
        side_w: f32,
        row_h: f32,
    }
    fn view(s: &HoldState, _: &mut Cx<HoldState>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(crate::el::GrowthSpec::default())
            .child(el().key("base").w_full().h(500.0))
            .child(el().key("rewrap").w_full().h(s.row_h));
        row()
            .size(480.0, 220.0)
            .child(
                col()
                    .key("scroll")
                    .grow(1.0)
                    .shrink()
                    .h_full()
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(rows),
            )
            .child(el().key("side").w(s.side_w).h_full())
    }

    let mut rt = Runtime::new(
        HoldState { side_w: 160.0, row_h: 100.0 },
        view,
        (480.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(scroll_state(&rt, "scroll").max, 380.0);
    assert_eq!(scroll_state(&rt, "scroll").offset, 380.0);

    // Widen the stack inside the same window so the new shorter row height (99.75 pt) sits in
    // `pending_heights` during the width hold: layout end is 379.75 while presented max is 380.0.
    rt.update(|s, _| {
        s.side_w = 0.0;
        s.row_h = 99.75;
    });
    rt.frame(0.0);

    let scroll_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("scroll")).unwrap().id;
    let scroll_idx = rt.tree.slot_of_id(scroll_id).unwrap();
    let rows_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("rows")).unwrap().id;
    assert!(!rt.motion.stacks[&rows_id].pending_heights.is_empty());
    assert!(rt.motion.stacks[&rows_id].moving, "width hold must keep stack moving");
    assert!(
        !rt.core().viewport_growing(scroll_idx),
        "strictly shrinking pending rewrap must not mark viewport_growing",
    );

    {
        let st = rt.scroll.scrolls.get_mut(&scroll_id).unwrap();
        st.offset = 379.75;
        st.pin();
    }
    for f in 0..8 {
        rt.frame(1.0 / 120.0);
        assert!(!rt.motion.stacks[&rows_id].pending_heights.is_empty());
        assert!(!rt.core().viewport_growing(scroll_idx));
        let st = scroll_state(&rt, "scroll");
        assert!((st.max - 380.0).abs() <= 1e-6);
        assert!(
            (st.offset - 379.75).abs() <= 1e-6,
            "frame {f}: shrinking pending rewrap broke collapse hold (offset={}, max={})",
            st.offset,
            st.max,
        );
    }

    // Conversely, a pending rewrap taller than current height must still report `viewport_growing`.
    rt.update(|s, _| {
        s.side_w = 160.0;
        s.row_h = 120.0;
    });
    rt.frame(0.0);
    assert!(!rt.motion.stacks[&rows_id].pending_heights.is_empty());
    assert!(
        rt.core().viewport_growing(scroll_idx),
        "growing pending rewrap must report viewport_growing",
    );
}

#[test]
fn scroll_to_y_remount_settles_indexed_small_overscan_for_immediate_pose_certificate() {
    use std::borrow::Cow;

    fn strip_view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(crate::el::GrowthSpec::default())
            .virtual_rows(
                80,
                480.0,
                |_: &(), i| Cow::Owned(format!("ms-{i}")),
                |_: &(), _| el().w_full().h(480.0),
            )
            .virtual_row_heights(|_: &(), _| 480.0)
            .virtual_overscan(0.6, 0.25);
        col().key("scroll").size(320.0, 720.0).scroll(ScrollSpec::default()).child(list)
    }

    let mut rt = Runtime::new((), strip_view, (320.0, 720.0), Env::new(true, 1.0));
    for _ in 0..8 {
        if !rt.frame(DT) {
            break;
        }
    }
    let path = "scroll/rows";
    assert!(!rt.core().commit.virtuals[path].has_deferred_overscan_fill());

    // Instant programmatic scroll crossing the overscan edge remounts full 0.6 vp overscan in one
    // pass (1 offscreen strip = 480 pt <= 0.75 vp), leaving `OverscanFill::Settled` so
    // `VirtualWindowCertificate` can arm on the same frame without follow-up deferred-fill commits.
    rt.update_if(|_, tx| {
        tx.live_only();
        tx.scroll_to_y("scroll", 600.0);
        false
    });
    let _ = rt.frame(DT);
    let v = &rt.core().commit.virtuals[path];
    assert!(
        !v.has_deferred_overscan_fill(),
        "indexed remount within instant-pose row and span caps must settle immediately (range={:?})",
        v.range,
    );
    assert!(
        !v.needs_window(600.0, false),
        "remounted window must fully cover 0.6 vp overscan around 600 pt (range={:?})",
        v.range,
    );
}

#[test]
fn scroll_to_y_instant_pose_override_stays_scoped_to_jumped_list() {
    use std::borrow::Cow;

    fn dual_view(_: &(), _: &mut Cx<()>) -> El {
        let list_a = col()
            .key("rows-a")
            .w_full()
            .growth(crate::el::GrowthSpec::default())
            .virtual_rows(
                80,
                480.0,
                |_: &(), i| Cow::Owned(format!("a-{i}")),
                |_: &(), _| el().w_full().h(480.0),
            )
            .virtual_row_heights(|_: &(), _| 480.0)
            .virtual_overscan(0.6, 0.25);
        let list_b = col()
            .key("rows-b")
            .w_full()
            .growth(crate::el::GrowthSpec::default())
            .virtual_rows(
                120,
                32.0,
                |_: &(), i| Cow::Owned(format!("b-{i}")),
                |_: &(), _| el().w_full().h(32.0),
            );
        row()
            .key("root")
            .size(640.0, 720.0)
            .child(col().key("scroll-a").size(320.0, 720.0).scroll(ScrollSpec::default()).child(list_a))
            .child(col().key("scroll-b").size(320.0, 180.0).scroll(ScrollSpec::default()).child(list_b))
    }

    let mut rt = Runtime::new((), dual_view, (640.0, 720.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let path_a = "root/scroll-a/rows-a";
    let path_b = "root/scroll-b/rows-b";
    assert!(rt.core().commit.virtuals[path_b].has_deferred_overscan_fill());
    let b_end_before = rt.core().commit.virtuals[path_b].range.end;

    // Jumping `scroll-a` to an uncovered offset remounts `rows-a` in full without forcing
    // unrelated sibling `rows-b` to dump its entire deferred overscan window.
    rt.update_if(|_, tx| {
        tx.live_only();
        tx.scroll_to_y("scroll-a", 37_680.0);
        false
    });
    let _ = rt.frame(DT);
    let v_a = &rt.core().commit.virtuals[path_a];
    let v_b = &rt.core().commit.virtuals[path_b];
    assert!(!v_a.has_deferred_overscan_fill(), "jumped list settles immediately (range={:?})", v_a.range);
    assert!(
        v_b.range.end < 17 && v_b.has_deferred_overscan_fill(),
        "unrelated sibling must stay budgeted instead of dumping full overscan (before={b_end_before}, after={:?})",
        v_b.range,
    );
}

#[test]
fn scroll_pos_target_and_shift_scroll_ends_preserve_glide_and_live_only_range() {
    use std::cell::Cell;
    use std::rc::Rc;

    let mut rt = Runtime::new(VState { rows: 40, stick_bottom: false }, vertical_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let read_pos = |rt: &mut Runtime<VState>| -> Option<crate::ScrollPos> {
        let out = Rc::new(Cell::new(None));
        let slot = out.clone();
        rt.update_if(move |_, tx| {
            tx.live_only();
            tx.read_scroll_offset("scroll", move |_: &mut VState, pos, _| slot.set(pos));
            false
        });
        rt.frame(0.0);
        out.get()
    };

    // At rest: no active target.
    assert_eq!(read_pos(&mut rt).and_then(|p| p.target), None);

    // Mid-glide: target reports [0.0, 1000.0].
    rt.update(|_, tx| tx.scroll_to_with("scroll", 0.0, 1000.0, Spring::new(0.4, 0.0)));
    assert!(rt.frame(DT));
    let before = scroll_state(&rt, "scroll").offset;
    assert_eq!(read_pos(&mut rt).and_then(|p| p.target), Some([0.0, 1000.0]));

    // Shift offset and target past stale max (1800.0) under live_only: clamp is deferred.
    rt.update_if(|_, tx| {
        tx.shift_scroll_ends("scroll", [0.0, 2000.0], [0.0, 1500.0]);
        tx.live_only();
        false
    });
    rt.frame(0.0);
    let st = scroll_state(&rt, "scroll");
    assert!((st.offset - (before + 2000.0)).abs() < 1.0, "offset={} before={before}", st.offset);
    assert_eq!(st.active_target(), Some([0.0, 2500.0]));
    assert!(st.defer_upper_clamp[1]);

    // Next layout commit grows content to 80 rows (max 3800.0) and clears deferred clamp.
    rt.update(|s, _| s.rows = 80);
    rt.frame(0.0);
    let st = scroll_state(&rt, "scroll");
    assert!(!st.defer_upper_clamp[1]);
    assert!((st.offset - (before + 2000.0)).abs() < 1.0);
    assert_eq!(st.active_target(), Some([0.0, 2500.0]));
}

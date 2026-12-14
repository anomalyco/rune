use super::*;
use crate::el::{El, col, el, row};
use crate::runtime::scroll::snap::fling_distance_decel;
use crate::runtime::scroll::touch::TOUCH_END_COAST_VEL;
use crate::{
    Cx, Direction, Env, OverscrollBehavior, Runtime, ScrollFling, ScrollPos, ScrollSnapAlign,
    ScrollSnapType, ScrollSource, ScrollSpec,
};
use std::cell::RefCell;
use std::rc::Rc;

const DT: f64 = 1.0 / 60.0;

#[derive(Default)]
struct ListState {
    rows: usize,
    overscroll: OverscrollBehavior,
    sources: Rc<RefCell<Vec<ScrollSource>>>,
}

fn vertical_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    let rows = col()
        .key("rows")
        .w_full()
        .children((0..s.rows).map(|k| el().key(format!("r{k}")).w_full().h(40.0)));
    let sources = Rc::clone(&s.sources);
    col().size(200.0, 200.0).child(
        col()
            .key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .overscroll_behavior(s.overscroll)
            .on_scroll_offset(move |pos: ScrollPos| {
                if pos.source != ScrollSource::None {
                    sources.borrow_mut().push(pos.source);
                }
            })
            .child(rows),
    )
}

#[derive(Default)]
struct BoardState {
    overscroll: OverscrollBehavior,
    sources: Rc<RefCell<Vec<ScrollSource>>>,
}

fn board_view(s: &BoardState, _: &mut Cx<BoardState>) -> El {
    let sources = Rc::clone(&s.sources);
    let grid = (0..10).fold(col(), |c, r| {
        c.child((0..10).fold(row(), |rw, i| {
            rw.child(el().key(format!("c{r}-{i}")).size(100.0, 100.0))
        }))
    });
    col().size(200.0, 200.0).child(
        col()
            .key("board")
            .size(200.0, 200.0)
            .scroll_xy()
            .overscroll_behavior(s.overscroll)
            .on_scroll_offset(move |pos: ScrollPos| {
                if pos.source != ScrollSource::None {
                    sources.borrow_mut().push(pos.source);
                }
            })
            .child(grid),
    )
}

fn strip_view(dir: &Direction, _: &mut Cx<Direction>) -> El {
    let tiles = row().children((0..20).map(|k| el().key(format!("t{k}")).size(100.0, 100.0)));
    col().size(200.0, 100.0).child(
        col()
            .key("strip")
            .size(200.0, 100.0)
            .dir(*dir)
            .scroll_x()
            .child(tiles),
    )
}

fn snap_view(_: &(), _: &mut Cx<()>) -> El {
    let items = col().w_full().children((0..10).map(|k| {
        el().key(format!("s{k}"))
            .w_full()
            .h(200.0)
            .scroll_snap_align(ScrollSnapAlign::Start)
    }));
    col().size(200.0, 200.0).child(
        col()
            .key("snap")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .child(items),
    )
}

fn scroll_state<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a ScrollState {
    let i = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.named(key))
        .unwrap_or_else(|| panic!("missing {key}"));
    let id = rt.tree.nodes[i].id;
    rt.scroll
        .scrolls
        .get(&id)
        .unwrap_or_else(|| panic!("no scroll state for {key}"))
}

fn scroll_state_mut<'a, S: 'static>(rt: &'a mut Runtime<S>, key: &str) -> &'a mut ScrollState {
    let i = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.named(key))
        .unwrap_or_else(|| panic!("missing {key}"));
    let id = rt.tree.nodes[i].id;
    rt.scroll
        .scrolls
        .get_mut(&id)
        .unwrap_or_else(|| panic!("no scroll state for {key}"))
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    for frame in 1..=max_frames {
        if !rt.frame(DT) {
            return frame;
        }
    }
    panic!("scroll never settled within {max_frames} frames");
}

#[test]
fn tx_fling_with_constant_deceleration_matches_exact_analytic_travel_and_duration() {
    let decel = 1500.0_f32;
    for speed in [75.0_f32, 600.0, 2000.0] {
        let mut rt = Runtime::new(
            ListState { rows: 100, ..Default::default() },
            vertical_view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.state.sources.borrow_mut().clear();

        rt.update(|_, tx| {
            tx.fling_with("list", [0.0, -speed], ScrollFling::deceleration(decel));
        });
        assert!(rt.frame(0.0), "fresh linear-decel fling (v={speed}) must animate");
        assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, true]);
        assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, decel]);

        let frames = settle(&mut rt, 300);
        let expected_dist = f64::from(speed) * f64::from(speed) / (2.0 * f64::from(decel));
        let expected_time = f64::from(speed) / f64::from(decel);
        let actual_time = frames as f64 * DT;
        let st = scroll_state(&rt, "list");

        assert!(
            (st.offset - expected_dist).abs() < 1e-2,
            "v={speed} a={decel}: expected analytic travel {expected_dist:.4} pt, got {:.4} pt",
            st.offset
        );
        assert!(
            (actual_time - expected_time).abs() <= DT + 1e-6,
            "v={speed} a={decel}: expected duration {expected_time:.4} s, settled in {frames} frames ({actual_time:.4} s)"
        );
        assert_eq!(st.coast(), 0.0);
        assert_eq!(st.coast_elastic, [false, false]);
        assert_eq!(st.coast_decel, [0.0, 0.0]);
        assert!(rt.state.sources.borrow().contains(&ScrollSource::Momentum));
        assert!(!rt.frame(DT), "settled linear-decel viewport must stay idle");
    }

    // Sub-10 pt/s velocity has zero TOUCH_END_COAST_VEL cutoff and reaches exact rest.
    let mut rt_slow = Runtime::new(
        ListState { rows: 40, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_slow.frame(0.0);
    rt_slow.update(|_, tx| tx.fling_with("list", [0.0, -5.0], ScrollFling::deceleration(10.0)));
    assert!(rt_slow.frame(0.0), "5 pt/s linear-decel fling must not be clipped by 10 pt/s cutoff");
    let slow_frames = settle(&mut rt_slow, 120);
    assert!((29..=32).contains(&slow_frames), "expected ~30 frames (0.5 s), got {slow_frames}");
    let expected_slow = 25.0 / 20.0;
    assert!(
        (scroll_state(&rt_slow, "list").offset - expected_slow).abs() < 1e-3,
        "expected {expected_slow:.4} pt, got {:.4} pt",
        scroll_state(&rt_slow, "list").offset
    );
    assert_eq!(scroll_state(&rt_slow, "list").coast(), 0.0);
    assert_eq!(scroll_state(&rt_slow, "list").coast_decel, [0.0, 0.0]);
}

#[test]
fn tx_fling_with_horizontal_ltr_rtl_and_default_touch_parity() {
    // 1. Horizontal LTR and RTL respect flow with full constant deceleration `a`.
    for (dir, vx) in [(Direction::Ltr, -600.0_f32), (Direction::Rtl, 600.0_f32)] {
        let mut rt = Runtime::new(dir, strip_view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.fling_with("strip", [vx, -900.0], ScrollFling::deceleration(1500.0)));
        assert!(rt.frame(0.0));
        assert_eq!(scroll_state(&rt, "strip").coast_decel, [1500.0, 0.0]);
        let frames = settle(&mut rt, 120);
        assert_eq!(frames, 24, "600 pt/s at 1500 pt/s^2 stops in 24 frames (0.4 s)");
        let st = scroll_state(&rt, "strip");
        assert!((st.x.offset - 120.0).abs() < 1e-2, "dir={dir:?}: got {:.4}", st.x.offset);
        assert_eq!(st.offset, 0.0, "horizontal-only viewport must ignore Y");
        assert_eq!(st.coast_decel, [0.0, 0.0]);
    }

    // 2. ScrollFling::new() / Default matches touch-parity exponential decay.
    assert_eq!(ScrollFling::default(), ScrollFling::new());
    let mut rt = Runtime::new(
        ListState { rows: 100, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling_with("list", [0.0, -900.0], ScrollFling::default()));
    assert!(rt.frame(0.0));
    assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, 0.0]);
    settle(&mut rt, 300);
    let expected = f64::from(900.0 - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    assert!((scroll_state(&rt, "list").offset - expected).abs() < 5.0);
}

#[test]
fn tx_fling_with_2d_scroll_xy_diagonal_travels_straight_line_and_stops_simultaneously() {
    let mut rt = Runtime::new(BoardState::default(), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 3-4-5 triangle: |v| = 1000 pt/s, a = 1500 pt/s^2 -> (a_x, a_y) = (900, 1200) pt/s^2,
    // both axes stop at t = 2/3 s (40 frames at 60 Hz) at (200.0, 266.6667).
    rt.update(|_, tx| {
        tx.fling_with("board", [-600.0, -800.0], ScrollFling::deceleration(1500.0));
    });
    assert!(rt.frame(0.0));
    let initial = scroll_state(&rt, "board");
    assert!((initial.coast_decel[0] - 900.0).abs() < 1e-3);
    assert!((initial.coast_decel[1] - 1200.0).abs() < 1e-3);

    let mut stop_frame_x = None;
    let mut stop_frame_y = None;
    let mut max_perp_err = 0.0_f64;
    for frame in 1..=120 {
        let active = rt.frame(DT);
        let st = scroll_state(&rt, "board");
        let perp_err = (st.x.offset * 800.0 - st.offset * 600.0).abs() / 1000.0;
        max_perp_err = max_perp_err.max(perp_err);
        if stop_frame_x.is_none() && st.x.coast() == 0.0 && !st.coast_elastic[0] {
            stop_frame_x = Some(frame);
        }
        if stop_frame_y.is_none() && st.coast() == 0.0 && !st.coast_elastic[1] {
            stop_frame_y = Some(frame);
        }
        if !active {
            break;
        }
    }

    assert_eq!(stop_frame_x, Some(40), "X must stop at frame 40 (2/3 s)");
    assert_eq!(stop_frame_y, Some(40), "Y must stop simultaneously at frame 40 (2/3 s)");
    assert!(max_perp_err < 1e-3, "diagonal trajectory drifted from straight line: {max_perp_err:.6} pt");
    let st = scroll_state(&rt, "board");
    assert!((st.x.offset - 200.0).abs() < 1e-2, "expected X=200.0, got {:.4}", st.x.offset);
    assert!((st.offset - (800.0 / 3.0)).abs() < 1e-2, "expected Y=266.6667, got {:.4}", st.offset);
    assert_eq!(st.coast_elastic, [false, false]);
    assert_eq!(st.coast_decel, [0.0, 0.0]);

    // Non-Pythagorean diagonal [-560, -330] @ 1500 pt/s^2 must still stop on the exact same
    // 60 Hz frame with zero per-axis float rounding skew.
    rt.update(|_, tx| tx.scroll_to_instant("board", 0.0, 0.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.fling_with("board", [-560.0, -330.0], ScrollFling::deceleration(1500.0));
    });
    assert!(rt.frame(0.0));
    let mut stop_x_skew = None;
    let mut stop_y_skew = None;
    let mut max_err_skew = 0.0_f64;
    let speed_skew = 560.0_f64.hypot(330.0);
    for frame in 1..=120 {
        let active = rt.frame(DT);
        let st = scroll_state(&rt, "board");
        let perp_err = (st.x.offset * 330.0 - st.offset * 560.0).abs() / speed_skew;
        max_err_skew = max_err_skew.max(perp_err);
        if stop_x_skew.is_none() && st.x.coast() == 0.0 && !st.coast_elastic[0] {
            stop_x_skew = Some(frame);
        }
        if stop_y_skew.is_none() && st.coast() == 0.0 && !st.coast_elastic[1] {
            stop_y_skew = Some(frame);
        }
        if !active {
            break;
        }
    }
    assert!(stop_x_skew.is_some(), "[-560, -330] X must settle");
    assert_eq!(
        stop_x_skew, stop_y_skew,
        "[-560, -330] @ 1500 pt/s^2 must stop simultaneously on both axes (x={stop_x_skew:?}, y={stop_y_skew:?})"
    );
    assert!(max_err_skew < 1e-3, "[-560, -330] drifted from straight line: {max_err_skew:.6} pt");
    let st_skew = scroll_state(&rt, "board");
    let exp_dist_skew = speed_skew * speed_skew / 3000.0;
    assert!((st_skew.x.offset - exp_dist_skew * (560.0 / speed_skew)).abs() < 1e-2);
    assert!((st_skew.offset - exp_dist_skew * (330.0 / speed_skew)).abs() < 1e-2);

    // Axis-aligned fling on 2D scroll_xy reduces to full deceleration `a` on that axis.
    rt.update(|_, tx| tx.scroll_to_instant("board", 0.0, 0.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling_with("board", [0.0, -600.0], ScrollFling::deceleration(1500.0)));
    assert!(rt.frame(0.0));
    assert_eq!(scroll_state(&rt, "board").coast_decel, [0.0, 1500.0]);
    let frames = settle(&mut rt, 120);
    assert_eq!(frames, 24);
    assert!((scroll_state(&rt, "board").offset - 120.0).abs() < 1e-2);
    assert_eq!(scroll_state(&rt, "board").x.offset, 0.0);
}

#[test]
fn tx_fling_with_css_scroll_snap_projects_constant_deceleration_distance() {
    // Pure analytic helper checks.
    assert!((fling_distance_decel(2000.0, 1500.0) - (4_000_000.0 / 3000.0)).abs() < 1e-9);
    assert!((fling_distance_decel(-600.0, 1500.0) + 120.0).abs() < 1e-9);
    for bad in [0.0_f32, -100.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(fling_distance_decel(900.0, bad), 0.0);
    }
    assert_eq!(fling_distance_decel(f32::NAN, 1500.0), 0.0);

    // At v = 2000 pt/s:
    // - exponential distance = (2000 - 10) / 2.002 = 994 pt -> snap s5 (1000.0)
    // - decel = 1500 pt/s^2 -> 2000^2 / 3000 = 1333.33 pt -> snap s7 (1400.0)
    // - decel = 3500 pt/s^2 -> 2000^2 / 7000 = 571.43 pt -> snap s3 (600.0)
    let mut rt_far = Runtime::new((), snap_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_far.frame(0.0);
    rt_far.update(|_, tx| {
        tx.fling_with("snap", [0.0, -2000.0], ScrollFling::deceleration(1500.0));
    });
    assert!(rt_far.frame(0.0));
    assert_eq!(scroll_state(&rt_far, "snap").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt_far, "snap").coast_decel, [0.0, 0.0]);
    settle(&mut rt_far, 300);
    assert!(
        (scroll_state(&rt_far, "snap").offset - 1400.0).abs() < 0.5,
        "expected snap landing at 1400.0, got {:.2}",
        scroll_state(&rt_far, "snap").offset
    );

    let mut rt_near = Runtime::new((), snap_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_near.frame(0.0);
    rt_near.update(|_, tx| {
        tx.fling_with("snap", [0.0, -2000.0], ScrollFling::deceleration(3500.0));
    });
    assert!(rt_near.frame(0.0));
    settle(&mut rt_near, 300);
    assert!(
        (scroll_state(&rt_near, "snap").offset - 600.0).abs() < 0.5,
        "expected snap landing at 600.0, got {:.2}",
        scroll_state(&rt_near, "snap").offset
    );
}

#[test]
fn tx_fling_with_elastic_overscroll_rebound_and_overscroll_none_wall_clamp() {
    // 1. Elastic overscroll rebounds past 0 and clears coast_decel cleanly.
    let mut rt = Runtime::new(BoardState::default(), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.state.sources.borrow_mut().clear();

    rt.update(|_, tx| {
        tx.fling_with("board", [1200.0, 1200.0], ScrollFling::deceleration(1500.0));
    });
    let (mut min_x, mut min_y) = (0.0_f64, 0.0_f64);
    for _ in 0..300 {
        let active = rt.frame(DT);
        let st = scroll_state(&rt, "board");
        min_x = min_x.min(st.x.offset);
        min_y = min_y.min(st.offset);
        if !active {
            break;
        }
    }
    assert!(min_x < -1.0 && min_y < -1.0, "expected elastic overscroll: ({min_x:.2}, {min_y:.2})");
    assert!(rt.state.sources.borrow().contains(&ScrollSource::EdgeReturn));
    let st = scroll_state(&rt, "board");
    assert_eq!(st.x.offset, 0.0);
    assert_eq!(st.offset, 0.0);
    assert_eq!(st.coast_elastic, [false, false]);
    assert_eq!(st.coast_decel, [0.0, 0.0]);

    // 2. OverscrollBehavior::None clamps flush at the wall without overshooting.
    let mut rt_none = Runtime::new(
        BoardState { overscroll: OverscrollBehavior::None, ..Default::default() },
        board_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_none.frame(0.0);
    rt_none.update(|_, tx| tx.scroll_to_instant("board", 25.0, 25.0));
    rt_none.frame(0.0);
    rt_none.update(|_, tx| {
        tx.fling_with("board", [1200.0, 1200.0], ScrollFling::deceleration(1500.0));
    });
    for _ in 0..120 {
        let active = rt_none.frame(DT);
        let st = scroll_state(&rt_none, "board");
        assert!(st.x.offset >= 0.0 && st.offset >= 0.0, "OverscrollBehavior::None must clamp flush");
        if !active {
            break;
        }
    }
    let st_none = scroll_state(&rt_none, "board");
    assert_eq!(st_none.x.offset, 0.0);
    assert_eq!(st_none.offset, 0.0);
    assert_eq!(st_none.coast_elastic, [false, false]);
    assert_eq!(st_none.coast_decel, [0.0, 0.0]);
}

#[test]
fn stop_scroll_and_mouse_press_interrupt_linear_decel_and_clear_coast_decel() {
    let mut rt = Runtime::new(
        ListState { rows: 100, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Tx::stop_scroll halts an in-flight linear-decel fling immediately.
    rt.update(|_, tx| tx.fling_with("list", [0.0, -1500.0], ScrollFling::deceleration(1500.0)));
    for _ in 0..5 {
        assert!(rt.frame(DT));
    }
    let mid = scroll_state(&rt, "list").offset;
    assert!(mid > 50.0);
    rt.update(|_, tx| tx.stop_scroll("list"));
    assert!(!rt.frame(DT), "stop_scroll must halt linear-decel fling immediately");
    assert_eq!(scroll_state(&rt, "list").offset, mid);
    assert_eq!(scroll_state(&rt, "list").coast(), 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, 0.0]);

    // 2. Mouse press halts an in-bounds linear-decel fling and clears coast_decel.
    rt.update(|_, tx| tx.fling_with("list", [0.0, -1500.0], ScrollFling::deceleration(1500.0)));
    for _ in 0..5 {
        assert!(rt.frame(DT));
    }
    let mid2 = scroll_state(&rt, "list").offset;
    rt.pointer_down(100.0, 100.0);
    assert!(!rt.frame(DT), "mouse press must halt linear-decel fling immediately");
    assert_eq!(scroll_state(&rt, "list").offset, mid2);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, 0.0]);
    rt.pointer_up(100.0, 100.0);
    rt.frame(DT);

    // 3. Mouse press on an overscrolled linear-decel fling zeroes velocity & coast_decel,
    // while keeping elastic rebound active until it returns to 0.0.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling_with("list", [0.0, 1500.0], ScrollFling::deceleration(1500.0)));
    for _ in 0..3 {
        assert!(rt.frame(DT));
    }
    assert!(scroll_state(&rt, "list").offset < -5.0);
    rt.pointer_down(100.0, 100.0);
    assert_eq!(scroll_state(&rt, "list").coast(), 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, 0.0]);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, true]);
    settle(&mut rt, 300);
    assert_eq!(scroll_state(&rt, "list").offset, 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, 0.0]);
}

#[test]
fn reduced_motion_tx_instant_and_invalid_deceleration_fallbacks() {
    // 1. Reduced motion & Tx::instant skip linear-decel momentum and land CSS Scroll Snap.
    let mut rt_rm = Runtime::new((), snap_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_rm.set_system_reduced_motion(true);
    rt_rm.frame(0.0);
    scroll_state_mut(&mut rt_rm, "snap").offset = 160.0;
    rt_rm.update(|_, tx| {
        tx.fling_with("snap", [0.0, -2000.0], ScrollFling::deceleration(1500.0));
    });
    assert!(!rt_rm.frame(DT));
    assert_eq!(scroll_state(&rt_rm, "snap").offset, 200.0);
    assert_eq!(scroll_state(&rt_rm, "snap").coast_decel, [0.0, 0.0]);

    let mut rt_inst = Runtime::new((), snap_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_inst.frame(0.0);
    scroll_state_mut(&mut rt_inst, "snap").offset = 160.0;
    rt_inst.update(|_, tx| {
        tx.instant();
        tx.fling_with("snap", [0.0, -2000.0], ScrollFling::deceleration(1500.0));
    });
    assert!(!rt_inst.frame(DT));
    assert_eq!(scroll_state(&rt_inst, "snap").offset, 200.0);
    assert_eq!(scroll_state(&rt_inst, "snap").coast_decel, [0.0, 0.0]);

    // 2. Non-positive and non-finite deceleration falls back to 0.0 travel/rest when in-bounds,
    // and still rebounds cleanly when already overscrolled.
    let mut rt = Runtime::new(
        ListState { rows: 60, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 100.0));
    rt.frame(0.0);
    for bad in [0.0_f32, -1500.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        rt.update(|_, tx| {
            tx.fling_with("list", [0.0, -1200.0], ScrollFling::deceleration(bad));
        });
        assert!(!rt.frame(DT), "bad decel {bad:?} must settle at rest with 0.0 travel");
        let st = scroll_state(&rt, "list");
        assert_eq!(st.offset, 100.0, "bad decel {bad:?} must not travel");
        assert_eq!(st.coast(), 0.0);
        assert_eq!(st.coast_elastic, [false, false]);
        assert_eq!(st.coast_decel, [0.0, 0.0]);
    }

    // Genuinely overscrolled + invalid decel preserves overscroll and rebounds back to 0.0.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling_with("list", [0.0, 1500.0], ScrollFling::deceleration(1500.0)));
    for _ in 0..3 {
        assert!(rt.frame(DT));
    }
    let overscrolled_y = scroll_state(&rt, "list").offset;
    assert!(overscrolled_y < -5.0, "expected genuine elastic overscroll, got {overscrolled_y:.2}");
    rt.update(|_, tx| tx.fling_with("list", [0.0, 900.0], ScrollFling::deceleration(f32::NAN)));
    assert!(rt.frame(0.0), "overscrolled viewport with invalid decel must keep rebounding");
    assert!(
        scroll_state(&rt, "list").offset < -5.0,
        "invalid decel must preserve existing overscroll for rebound instead of clamping"
    );
    assert_eq!(scroll_state(&rt, "list").coast(), 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, true]);
    assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, 0.0]);
    settle(&mut rt, 300);
    assert_eq!(scroll_state(&rt, "list").offset, 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, 0.0]);
}

#[test]
fn keep_under_reduced_motion_constant_decel_glides_under_system_and_cx_reduced_motion() {
    let opts = ScrollFling::deceleration(1500.0).keep_under_reduced_motion(true);
    let mut rt = Runtime::new(
        ListState { rows: 100, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling_with("list", [0.0, -600.0], opts));
    assert!(rt.frame(0.0), "keep_under_reduced_motion(true) must animate under OS reduced motion");
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, true]);
    assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, 1500.0]);
    assert_eq!(scroll_state(&rt, "list").coast_keep_reduced, [false, true]);

    let frames = settle(&mut rt, 120);
    assert_eq!(frames, 24, "600 pt/s at 1500 pt/s^2 stops in 24 frames (0.4 s)");
    let st = scroll_state(&rt, "list");
    assert!((st.offset - 120.0).abs() < 1e-2, "expected exact v^2/(2a)=120.0, got {:.4}", st.offset);
    assert_eq!(st.coast(), 0.0);
    assert_eq!(st.coast_elastic, [false, false]);
    assert_eq!(st.coast_decel, [0.0, 0.0]);
    assert_eq!(st.coast_keep_reduced, [false, false]);
    assert!(!rt.frame(DT));

    // App-side Cx::reduced_motion(true) + !cx.system_reduced_motion() pattern.
    fn cx_reduced_list(s: &ListState, cx: &mut Cx<ListState>) -> El {
        cx.reduced_motion(true);
        vertical_view(s, cx)
    }
    let mut rt_cx = Runtime::new(ListState { rows: 100, ..Default::default() }, cx_reduced_list, (200.0, 200.0), Env::new(true, 1.0));
    rt_cx.frame(0.0);
    assert!(rt_cx.reduced_motion() && !rt_cx.system_reduced_motion());
    let keep_os = !rt_cx.system_reduced_motion();
    rt_cx.update(|_, tx| tx.fling_with("list", [0.0, -600.0], ScrollFling::deceleration(1500.0).keep_under_reduced_motion(keep_os)));
    assert!(rt_cx.frame(0.0));
    settle(&mut rt_cx, 120);
    assert!((scroll_state(&rt_cx, "list").offset - 120.0).abs() < 1e-2);
    assert_eq!(scroll_state(&rt_cx, "list").coast_keep_reduced, [false, false]);

    rt_cx.set_system_reduced_motion(true);
    rt_cx.frame(0.0);
    let keep_os_now = !rt_cx.system_reduced_motion();
    assert!(!keep_os_now);
    rt_cx.update(|_, tx| tx.fling_with("list", [0.0, -600.0], ScrollFling::deceleration(1500.0).keep_under_reduced_motion(keep_os_now)));
    assert!(!rt_cx.frame(DT), "passing !system_reduced_motion() must skip fling when OS Reduce Motion is on");
    assert!((scroll_state(&rt_cx, "list").offset - 120.0).abs() < 1e-2);
    assert_eq!(scroll_state(&rt_cx, "list").coast_keep_reduced, [false, false]);
}

#[test]
fn keep_under_reduced_motion_touch_curve_2d_scroll_xy_and_rtl_horizontal() {
    // 1. Default touch-parity exponential curve under reduced motion.
    let mut rt = Runtime::new(ListState { rows: 100, ..Default::default() }, vertical_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling_with("list", [0.0, -900.0], ScrollFling::new().keep_under_reduced_motion(true)));
    assert!(rt.frame(0.0));
    assert_eq!((scroll_state(&rt, "list").coast_decel, scroll_state(&rt, "list").coast_keep_reduced), ([0.0, 0.0], [false, true]));
    settle(&mut rt, 300);
    let expected = f64::from(900.0 - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    let st = scroll_state(&rt, "list");
    assert!((st.offset - expected).abs() < 5.0);
    assert_eq!((st.coast_elastic, st.coast_keep_reduced), ([false, false], [false, false]));

    // 2. 2D scroll_xy diagonal fling under reduced motion.
    let decel_keep = ScrollFling::deceleration(1500.0).keep_under_reduced_motion(true);
    let mut rt_xy = Runtime::new(BoardState::default(), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_xy.set_system_reduced_motion(true);
    rt_xy.frame(0.0);
    rt_xy.update(|_, tx| tx.fling_with("board", [-600.0, -800.0], decel_keep));
    assert!(rt_xy.frame(0.0));
    assert_eq!(scroll_state(&rt_xy, "board").coast_keep_reduced, [true, true]);
    settle(&mut rt_xy, 120);
    let st_xy = scroll_state(&rt_xy, "board");
    assert!((st_xy.x.offset - 200.0).abs() < 1e-2 && (st_xy.offset - 800.0 / 3.0).abs() < 1e-2);
    assert_eq!((st_xy.coast_elastic, st_xy.coast_decel, st_xy.coast_keep_reduced), ([false, false], [0.0, 0.0], [false, false]));

    // 3. RTL horizontal fling under reduced motion.
    let mut rt_rtl = Runtime::new(Direction::Rtl, strip_view, (200.0, 100.0), Env::new(true, 1.0));
    rt_rtl.set_system_reduced_motion(true);
    rt_rtl.frame(0.0);
    rt_rtl.update(|_, tx| tx.fling_with("strip", [600.0, 0.0], decel_keep));
    assert!(rt_rtl.frame(0.0));
    assert_eq!(scroll_state(&rt_rtl, "strip").coast_keep_reduced, [true, false]);
    settle(&mut rt_rtl, 120);
    let st_rtl = scroll_state(&rt_rtl, "strip");
    assert!((st_rtl.x.offset - 120.0).abs() < 1e-2);
    assert_eq!((st_rtl.coast_elastic, st_rtl.coast_decel, st_rtl.coast_keep_reduced), ([false, false], [0.0, 0.0], [false, false]));
}

#[test]
fn keep_under_reduced_motion_mid_coast_toggle_and_followup_default_fling() {
    let mut rt = Runtime::new(
        ListState { rows: 100, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Mid-coast reduced-motion toggle lets an exempt fling finish its exact travel.
    rt.update(|_, tx| {
        tx.fling_with(
            "list",
            [0.0, -600.0],
            ScrollFling::deceleration(1500.0).keep_under_reduced_motion(true),
        );
    });
    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let mid = scroll_state(&rt, "list").offset;
    assert!(mid > 20.0 && mid < 120.0);
    rt.set_system_reduced_motion(true);
    settle(&mut rt, 120);
    let st = scroll_state(&rt, "list");
    assert!((st.offset - 120.0).abs() < 1e-2, "exempt fling must finish after mid-coast toggle, got {:.4}", st.offset);
    assert_eq!(st.coast_keep_reduced, [false, false]);

    // 2. Mid-coast reduced-motion toggle halts a default (non-exempt) fling immediately.
    rt.set_system_reduced_motion(false);
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling_with("list", [0.0, -600.0], ScrollFling::deceleration(1500.0)));
    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let mid_def = scroll_state(&rt, "list").offset;
    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(DT), "non-exempt fling must halt when reduced motion turns on mid-coast");
    assert_eq!(scroll_state(&rt, "list").offset, mid_def);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt, "list").coast_keep_reduced, [false, false]);

    // 3. Follow-up default fling clears an in-flight exemption and halts under reduced motion.
    rt.update(|_, tx| {
        tx.fling_with(
            "list",
            [0.0, -1500.0],
            ScrollFling::deceleration(1500.0).keep_under_reduced_motion(true),
        );
    });
    for _ in 0..5 {
        assert!(rt.frame(DT));
    }
    assert_eq!(scroll_state(&rt, "list").coast_keep_reduced, [false, true]);
    let mid_exempt = scroll_state(&rt, "list").offset;
    rt.update(|_, tx| tx.fling("list", [0.0, -900.0]));
    assert!(!rt.frame(DT), "follow-up default fling must clear exemption and halt");
    let st_after = scroll_state(&rt, "list");
    assert_eq!(st_after.offset, mid_exempt);
    assert_eq!(st_after.coast(), 0.0);
    assert_eq!(st_after.coast_elastic, [false, false]);
    assert_eq!(st_after.coast_decel, [0.0, 0.0]);
    assert_eq!(st_after.coast_keep_reduced, [false, false]);
}

#[test]
fn keep_under_reduced_motion_yields_to_instant_settle_stop_scroll_and_pointer_down() {
    let opts = ScrollFling::deceleration(1500.0).keep_under_reduced_motion(true);
    let mut rt = Runtime::new(
        ListState { rows: 100, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    // 1. Explicit Tx::instant() wins over keep_under_reduced_motion(true).
    rt.update(|_, tx| {
        tx.instant();
        tx.fling_with("list", [0.0, -1500.0], opts);
    });
    assert!(!rt.frame(DT));
    assert_eq!(scroll_state(&rt, "list").offset, 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_keep_reduced, [false, false]);

    // 2. Explicit Tx::settle() wins over keep_under_reduced_motion(true).
    rt.update(|_, tx| {
        tx.settle();
        tx.fling_with("list", [0.0, -1500.0], opts);
    });
    assert!(!rt.frame(DT));
    assert_eq!(scroll_state(&rt, "list").offset, 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_keep_reduced, [false, false]);

    // 3. Runtime::settle_all() lands an in-flight exempt fling immediately.
    rt.update(|_, tx| tx.fling_with("list", [0.0, -1500.0], opts));
    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let mid = scroll_state(&rt, "list").offset;
    assert!(mid > 50.0);
    rt.settle_all();
    assert!(!rt.frame(DT));
    let st_settled = scroll_state(&rt, "list");
    assert_eq!(st_settled.offset, mid);
    assert_eq!(st_settled.coast(), 0.0);
    assert_eq!(st_settled.coast_elastic, [false, false]);
    assert_eq!(st_settled.coast_decel, [0.0, 0.0]);
    assert_eq!(st_settled.coast_keep_reduced, [false, false]);

    // 4. Tx::stop_scroll() halts an in-flight exempt fling immediately.
    rt.update(|_, tx| tx.fling_with("list", [0.0, -1500.0], opts));
    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let mid_stop = scroll_state(&rt, "list").offset;
    rt.update(|_, tx| tx.stop_scroll("list"));
    assert!(!rt.frame(DT));
    assert_eq!(scroll_state(&rt, "list").offset, mid_stop);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt, "list").coast_keep_reduced, [false, false]);

    // 5. Pointer down halts an in-bounds exempt fling and clears coast_keep_reduced.
    rt.update(|_, tx| tx.fling_with("list", [0.0, -1500.0], opts));
    for _ in 0..4 {
        assert!(rt.frame(DT));
    }
    let mid_press = scroll_state(&rt, "list").offset;
    rt.pointer_down(100.0, 100.0);
    assert!(!rt.frame(DT));
    assert_eq!(scroll_state(&rt, "list").offset, mid_press);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt, "list").coast_keep_reduced, [false, false]);
    rt.pointer_up(100.0, 100.0);
    rt.frame(DT);

    // 6. Pointer down while overscrolled preserves rebound under reduced motion and clears on rest.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling_with("list", [0.0, 1500.0], opts));
    for _ in 0..3 {
        assert!(rt.frame(DT));
    }
    assert!(scroll_state(&rt, "list").offset < -5.0);
    rt.pointer_down(100.0, 100.0);
    assert_eq!(scroll_state(&rt, "list").coast(), 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_decel, [0.0, 0.0]);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, true]);
    assert_eq!(scroll_state(&rt, "list").coast_keep_reduced, [false, true]);
    settle(&mut rt, 300);
    assert_eq!(scroll_state(&rt, "list").offset, 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt, "list").coast_keep_reduced, [false, false]);
}

#[test]
fn keep_under_reduced_motion_scroll_snap_elastic_rebound_and_flush_wall_clamp() {
    fn padded_snap_view(_: &(), _: &mut Cx<()>) -> El {
        let items = col().w_full().child(el().key("lead").w_full().h(80.0)).children(
            (0..8).map(|k| el().key(format!("s{k}")).w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)),
        );
        col().size(200.0, 200.0).child(
            col().key("snap").size(200.0, 200.0).scroll(ScrollSpec::default())
                .overscroll_behavior(OverscrollBehavior::Auto)
                .scroll_snap_type(ScrollSnapType::y_mandatory()).child(items),
        )
    }
    fn snap_x_view(_: &(), _: &mut Cx<()>) -> El {
        let items = row().children(
            (0..10).map(|k| el().key(format!("x{k}")).size(200.0, 100.0).scroll_snap_align(ScrollSnapAlign::Start)),
        );
        col().size(200.0, 100.0).child(
            col().key("snap_x").size(200.0, 100.0).scroll_x()
                .scroll_snap_type(ScrollSnapType::x_mandatory()).child(items),
        )
    }
    let opts = ScrollFling::deceleration(1500.0).keep_under_reduced_motion(true);

    // 1. CSS Scroll Snap glides under reduced motion and lands immediately on settle_all/tx.settle.
    let mut rt_snap = Runtime::new((), snap_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_snap.set_system_reduced_motion(true);
    rt_snap.frame(0.0);
    rt_snap.update(|_, tx| tx.fling_with("snap", [0.0, -2000.0], opts));
    assert!(rt_snap.frame(0.0));
    assert_eq!(scroll_state(&rt_snap, "snap").fling_snap, [false, true]);
    assert!(settle(&mut rt_snap, 300) > 1);
    assert!((scroll_state(&rt_snap, "snap").offset - 1400.0).abs() < 0.5);
    assert_eq!(scroll_state(&rt_snap, "snap").fling_snap, [false, false]);

    // Mid-snap-glide rt.settle_all() and tx.settle() land active snap glides immediately.
    rt_snap.update(|_, tx| tx.fling_with("snap", [0.0, 2000.0], opts));
    assert!(rt_snap.frame(DT) && rt_snap.frame(DT));
    assert!(scroll_state(&rt_snap, "snap").offset > 1.0 && scroll_state(&rt_snap, "snap").offset < 1399.0);
    rt_snap.settle_all();
    assert!(!rt_snap.frame(DT), "settle_all must land active vertical snap glide immediately");
    assert!(scroll_state(&rt_snap, "snap").offset.abs() < 0.5);
    assert_eq!(scroll_state(&rt_snap, "snap").fling_snap, [false, false]);

    rt_snap.update(|_, tx| tx.fling_with("snap", [0.0, -2000.0], opts));
    assert!(rt_snap.frame(DT) && rt_snap.frame(DT));
    assert!(scroll_state(&rt_snap, "snap").offset > 1.0 && scroll_state(&rt_snap, "snap").offset < 1399.0);
    rt_snap.update(|_, tx| tx.settle());
    assert!(!rt_snap.frame(DT), "tx.settle() must land active vertical snap glide immediately");
    assert!((scroll_state(&rt_snap, "snap").offset - 1400.0).abs() < 0.5);
    assert_eq!(scroll_state(&rt_snap, "snap").fling_snap, [false, false]);

    let mut rt_sx = Runtime::new((), snap_x_view, (200.0, 100.0), Env::new(true, 1.0));
    rt_sx.set_system_reduced_motion(true);
    rt_sx.frame(0.0);
    rt_sx.update(|_, tx| tx.fling_with("snap_x", [-2000.0, 0.0], opts));
    assert!(rt_sx.frame(DT) && rt_sx.frame(DT));
    assert!(scroll_state(&rt_sx, "snap_x").x.offset > 1.0 && scroll_state(&rt_sx, "snap_x").x.offset < 1399.0);
    rt_sx.settle_all();
    assert!(!rt_sx.frame(DT), "settle_all must land active horizontal snap glide immediately");
    assert!((scroll_state(&rt_sx, "snap_x").x.offset - 1400.0).abs() < 0.5);
    assert_eq!(scroll_state(&rt_sx, "snap_x").fling_snap, [false, false]);

    // 2. Genuine touch-drag overscroll rebounds under reduced motion into an animated post-rebound
    // snap glide (toward s0 at 80.0) that pointer_down halts cleanly via fling_snap.
    let start_post_rebound_snap = || -> Runtime<()> {
        let mut rt = Runtime::new((), padded_snap_view, (200.0, 200.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(true);
        rt.frame(0.0);
        assert!((scroll_state(&rt, "snap").offset - 80.0).abs() < 0.5);
        rt.touch(1, crate::TouchPhase::Started, 100.0, 20.0, 0.0);
        for k in 1..=16 {
            rt.touch(1, crate::TouchPhase::Moved, 100.0, 20.0 + 10.0 * k as f32, 0.02 * k as f64);
            rt.frame(DT);
        }
        assert!(scroll_state(&rt, "snap").offset < -5.0, "expected genuine elastic overscroll");
        rt.update(|_, tx| tx.fling_with("snap", [0.0, 0.0], ScrollFling::new().keep_under_reduced_motion(true)));
        assert!(rt.frame(0.0));
        assert!(scroll_state(&rt, "snap").offset < -5.0);
        assert_eq!(scroll_state(&rt, "snap").coast_keep_reduced, [false, true]);
        for _ in 0..120 {
            assert!(rt.frame(DT));
            if !scroll_state(&rt, "snap").coast_elastic[1] { break; }
        }
        assert_eq!(scroll_state(&rt, "snap").coast_keep_reduced, [false, false]);
        assert_eq!(scroll_state(&rt, "snap").fling_snap, [false, true]);
        rt
    };
    let mut rt_pad1 = start_post_rebound_snap();
    assert!(rt_pad1.frame(DT) && rt_pad1.frame(DT));
    let mid_post = scroll_state(&rt_pad1, "snap").offset;
    assert!(mid_post > 1.0 && mid_post < 79.0, "expected animated post-rebound snap glide, got {mid_post:.2}");
    rt_pad1.pointer_down(100.0, 100.0);
    assert!(!rt_pad1.frame(DT), "pointer_down must halt post-rebound snap glide");
    assert_eq!(scroll_state(&rt_pad1, "snap").offset, mid_post);
    assert_eq!(scroll_state(&rt_pad1, "snap").fling_snap, [false, false]);

    // Uninterrupted post-rebound snap glide finishes smoothly at 80.0 and clears flags.
    let mut rt_pad2 = start_post_rebound_snap();
    settle(&mut rt_pad2, 300);
    assert!((scroll_state(&rt_pad2, "snap").offset - 80.0).abs() < 0.5);
    assert_eq!(scroll_state(&rt_pad2, "snap").coast_elastic, [false, false]);
    assert_eq!(scroll_state(&rt_pad2, "snap").coast_keep_reduced, [false, false]);
    assert_eq!(scroll_state(&rt_pad2, "snap").fling_snap, [false, false]);

    // 3. Elastic overscroll rebounds smoothly under reduced motion and clears state.
    let mut rt_eb = Runtime::new(BoardState::default(), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_eb.set_system_reduced_motion(true);
    rt_eb.frame(0.0);
    rt_eb.state.sources.borrow_mut().clear();
    rt_eb.update(|_, tx| tx.fling_with("board", [1200.0, 1200.0], opts));
    let (mut min_x, mut min_y) = (0.0_f64, 0.0_f64);
    for _ in 0..300 {
        let active = rt_eb.frame(DT);
        let st = scroll_state(&rt_eb, "board");
        min_x = min_x.min(st.x.offset);
        min_y = min_y.min(st.offset);
        if !active { break; }
    }
    assert!(min_x < -1.0 && min_y < -1.0 && rt_eb.state.sources.borrow().contains(&ScrollSource::EdgeReturn));
    let st_eb = scroll_state(&rt_eb, "board");
    assert_eq!((st_eb.x.offset, st_eb.offset), (0.0, 0.0));
    assert_eq!((st_eb.coast_elastic, st_eb.coast_decel, st_eb.coast_keep_reduced), ([false, false], [0.0, 0.0], [false, false]));

    // 4. OverscrollBehavior::None clamps flush at the wall under reduced motion.
    let mut rt_none = Runtime::new(
        BoardState { overscroll: OverscrollBehavior::None, ..Default::default() },
        board_view, (200.0, 200.0), Env::new(true, 1.0),
    );
    rt_none.set_system_reduced_motion(true);
    rt_none.frame(0.0);
    rt_none.update(|_, tx| tx.scroll_to_instant("board", 25.0, 25.0));
    rt_none.frame(0.0);
    rt_none.update(|_, tx| tx.fling_with("board", [1200.0, 1200.0], opts));
    for _ in 0..120 {
        let active = rt_none.frame(DT);
        let st = scroll_state(&rt_none, "board");
        assert!(st.x.offset >= 0.0 && st.offset >= 0.0);
        if !active { break; }
    }
    let st_none = scroll_state(&rt_none, "board");
    assert_eq!((st_none.x.offset, st_none.offset), (0.0, 0.0));
    assert_eq!((st_none.coast_elastic, st_none.coast_decel, st_none.coast_keep_reduced), ([false, false], [0.0, 0.0], [false, false]));
    rt_none.update(|_, tx| tx.fling_with("board", [1200.0, 1200.0], opts));
    assert!(!rt_none.frame(DT));
    assert_eq!(scroll_state(&rt_none, "board").coast_keep_reduced, [false, false]);
}

#[test]
fn scroll_fling_preserves_el_and_tx_size_budgets() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );
}
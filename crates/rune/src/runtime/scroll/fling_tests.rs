use super::*;
use crate::el::{Drag, El, Phase, col, el, row};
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
    stick_bottom: bool,
    drag_scroll: bool,
    overscroll: OverscrollBehavior,
    sources: Rc<RefCell<Vec<ScrollSource>>>,
    scroll_y: Rc<RefCell<f64>>,
    release_vel: [f32; 2],
}

fn vertical_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    let rows = col()
        .key("rows")
        .w_full()
        .children((0..s.rows).map(|k| el().key(format!("r{k}")).w_full().h(40.0)));
    let spec = if s.stick_bottom {
        ScrollSpec::stick_bottom()
    } else {
        ScrollSpec::default()
    };
    let sources = Rc::clone(&s.sources);
    let scroll_y = Rc::clone(&s.scroll_y);
    let mut list = col()
        .key("list")
        .size(200.0, 200.0)
        .scroll(spec)
        .overscroll_behavior(s.overscroll)
        .on_scroll_offset(move |pos: ScrollPos| {
            *scroll_y.borrow_mut() = f64::from(pos.offset[1]);
            if pos.source != ScrollSource::None {
                sources.borrow_mut().push(pos.source);
            }
        });
    if s.drag_scroll {
        let drag_scroll_y = Rc::clone(&s.scroll_y);
        list = list.on_drag(move |st: &mut ListState, d: &mut Drag, tx: &mut Tx| {
            let p = d.window_point();
            match d.phase {
                Phase::Down => {
                    d.set_data_xy([p[1], *drag_scroll_y.borrow() as f32]);
                }
                Phase::Move => {
                    let [start_y, start_off] = d.data_xy();
                    let next = (start_off - (p[1] - start_y)).max(0.0);
                    tx.scroll_to_instant("list", 0.0, next);
                }
                Phase::Up => {
                    st.release_vel = d.velocity();
                    tx.fling("list", d.velocity());
                }
            }
        });
    }
    col().size(200.0, 200.0).child(list.child(rows))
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
fn tx_fling_vertical_momentum_decays_at_touch_cutoff_and_reports_momentum_source() {
    let mut rt = Runtime::new(
        ListState { rows: 100, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.state.sources.borrow_mut().clear();

    rt.update(|_, tx| tx.fling("list", [0.0, -900.0]));
    assert!(rt.frame(0.0), "fresh Tx::fling keeps frame animating");
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, true]);

    let frames = settle(&mut rt, 300);
    assert!(frames > 10, "expected multi-frame coast, settled in {frames}");

    let expected = f64::from(900.0 - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    let final_y = scroll_state(&rt, "list").offset;
    assert!(
        (final_y - expected).abs() < 5.0,
        "vertical Tx::fling must coast to ~{expected:.1} pt (TOUCH_END_COAST_VEL cutoff), got {final_y:.1}"
    );
    assert_eq!(scroll_state(&rt, "list").coast(), 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    assert!(
        rt.state.sources.borrow().contains(&ScrollSource::Momentum),
        "expected ScrollSource::Momentum: {:?}",
        rt.state.sources.borrow()
    );
    assert!(
        !rt.state.sources.borrow().contains(&ScrollSource::EdgeReturn),
        "in-bounds coast must not report EdgeReturn: {:?}",
        rt.state.sources.borrow()
    );
    assert!(!rt.frame(DT), "settled viewport stays idle");
}

#[test]
fn mouse_drag_release_into_tx_fling_coasts_with_drag_velocity() {
    let mut rt = Runtime::new(
        ListState { rows: 100, drag_scroll: true, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.pointer_down(100.0, 160.0);
    rt.frame(DT);
    rt.pointer_move(100.0, 130.0);
    rt.frame(DT);
    rt.pointer_move(100.0, 90.0);
    rt.frame(DT);
    rt.pointer_move(100.0, 40.0);
    rt.frame(DT);
    let at_release = scroll_state(&rt, "list").offset;
    rt.pointer_up(100.0, 40.0);
    assert!(rt.frame(0.0), "releasing a mouse drag into Tx::fling must animate momentum");
    assert!(
        rt.state.release_vel[1] < -100.0,
        "expected upward drag velocity, got {:?}",
        rt.state.release_vel
    );

    settle(&mut rt, 300);
    let landed = scroll_state(&rt, "list").offset;
    assert!(
        landed > at_release + 100.0,
        "mouse-drag Tx::fling must coast well past release offset ({at_release:.1} -> {landed:.1})"
    );
}

#[test]
fn tx_fling_horizontal_and_2d_scroll_xy_momentum_independently() {
    // Horizontal-only viewport ignores Y velocity and coasts X.
    let mut rt_x = Runtime::new(Direction::Ltr, strip_view, (200.0, 100.0), Env::new(true, 1.0));
    rt_x.frame(0.0);
    rt_x.update(|_, tx| tx.fling("strip", [-800.0, -600.0]));
    assert!(rt_x.frame(0.0));
    assert_eq!(scroll_state(&rt_x, "strip").coast_elastic, [true, false]);
    settle(&mut rt_x, 300);
    let expected_x = f64::from(800.0 - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    let st_x = scroll_state(&rt_x, "strip");
    assert!(
        (st_x.x.offset - expected_x).abs() < 5.0,
        "horizontal Tx::fling expected ~{expected_x:.1}, got {:.1}",
        st_x.x.offset
    );
    assert_eq!(st_x.offset, 0.0, "horizontal-only viewport must ignore Y");
    assert_eq!(st_x.coast_elastic, [false, false]);

    // 2D scroll_xy viewport coasts both X and Y simultaneously.
    let mut rt_xy = Runtime::new(BoardState::default(), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_xy.frame(0.0);
    rt_xy.update(|_, tx| tx.fling("board", [-700.0, -900.0]));
    assert!(rt_xy.frame(0.0));
    assert_eq!(scroll_state(&rt_xy, "board").coast_elastic, [true, true]);
    settle(&mut rt_xy, 300);
    let exp_bx = f64::from(700.0 - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    let exp_by = f64::from(900.0 - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    let st_xy = scroll_state(&rt_xy, "board");
    assert!((st_xy.x.offset - exp_bx).abs() < 5.0, "2D X expected ~{exp_bx:.1}, got {:.1}", st_xy.x.offset);
    assert!((st_xy.offset - exp_by).abs() < 5.0, "2D Y expected ~{exp_by:.1}, got {:.1}", st_xy.offset);
    assert_eq!(st_xy.coast_elastic, [false, false]);
}

#[test]
fn tx_fling_elastic_overscroll_and_rebound_on_both_axes() {
    let mut rt = Runtime::new(BoardState::default(), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.state.sources.borrow_mut().clear();

    // Fling past top-left (0, 0) on both axes simultaneously.
    rt.update(|_, tx| tx.fling("board", [1200.0, 1200.0]));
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
    assert!(min_x < -1.0, "expected elastic X overscroll past 0, min_x={min_x:.2}");
    assert!(min_y < -1.0, "expected elastic Y overscroll past 0, min_y={min_y:.2}");
    assert!(
        rt.state.sources.borrow().contains(&ScrollSource::EdgeReturn),
        "rebound must report ScrollSource::EdgeReturn: {:?}",
        rt.state.sources.borrow()
    );
    let st = scroll_state(&rt, "board");
    assert_eq!(st.x.offset, 0.0);
    assert_eq!(st.offset, 0.0);
    assert_eq!(st.coast_elastic, [false, false]);
    assert!(!rt.frame(DT));

    // Fling past bottom-right (max_x, max_y) on both axes.
    let (max_x, max_y) = (scroll_state(&rt, "board").x.max, scroll_state(&rt, "board").max);
    rt.update(|_, tx| tx.scroll_to_instant("board", max_x as f32, max_y as f32));
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling("board", [-1200.0, -1200.0]));
    let (mut seen_max_x, mut seen_max_y) = (max_x, max_y);
    for _ in 0..300 {
        let active = rt.frame(DT);
        let st = scroll_state(&rt, "board");
        seen_max_x = seen_max_x.max(st.x.offset);
        seen_max_y = seen_max_y.max(st.offset);
        if !active {
            break;
        }
    }
    assert!(seen_max_x > max_x + 1.0, "expected elastic X overscroll past max ({max_x}), got {seen_max_x:.2}");
    assert!(seen_max_y > max_y + 1.0, "expected elastic Y overscroll past max ({max_y}), got {seen_max_y:.2}");
    let st = scroll_state(&rt, "board");
    assert_eq!(st.x.offset, max_x);
    assert_eq!(st.offset, max_y);
    assert_eq!(st.coast_elastic, [false, false]);
}

#[test]
fn tx_fling_overscroll_behavior_none_clamps_flush_without_overshoot() {
    let mut rt = Runtime::new(
        BoardState { overscroll: OverscrollBehavior::None, ..Default::default() },
        board_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Wall stop right at (0, 0) must not start momentum or overshoot.
    rt.update(|_, tx| tx.fling("board", [1200.0, 1200.0]));
    assert!(!rt.frame(DT), "wall-stopped OverscrollBehavior::None fling must stay idle");
    assert_eq!(scroll_state(&rt, "board").x.offset, 0.0);
    assert_eq!(scroll_state(&rt, "board").offset, 0.0);
    assert_eq!(scroll_state(&rt, "board").coast_elastic, [false, false]);

    // Coasting into (0, 0) from (40, 40) must clamp flush with zero negative overshoot.
    rt.update(|_, tx| tx.scroll_to_instant("board", 40.0, 40.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling("board", [1200.0, 1200.0]));
    for _ in 0..120 {
        let active = rt.frame(DT);
        let st = scroll_state(&rt, "board");
        assert!(st.x.offset >= 0.0, "OverscrollBehavior::None must never overshoot X: {}", st.x.offset);
        assert!(st.offset >= 0.0, "OverscrollBehavior::None must never overshoot Y: {}", st.offset);
        if !active {
            break;
        }
    }
    let st = scroll_state(&rt, "board");
    assert_eq!(st.x.offset, 0.0);
    assert_eq!(st.offset, 0.0);
    assert_eq!(st.coast_elastic, [false, false]);
    assert!(!rt.frame(DT));
}

#[test]
fn tx_fling_css_scroll_snap_lands_on_predicted_target() {
    let mut rt = Runtime::new((), snap_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Natural coast of 900 pt/s to 10 pt/s is ~444.6 pt -> lands on snap target s2 at 400.0.
    rt.update(|_, tx| tx.fling("snap", [0.0, -900.0]));
    assert!(rt.frame(0.0));
    assert_eq!(
        scroll_state(&rt, "snap").coast_elastic,
        [false, false],
        "CSS Scroll Snap fling delegates to snap glide rather than elastic coast"
    );
    settle(&mut rt, 300);
    assert!(
        (scroll_state(&rt, "snap").offset - 400.0).abs() < 0.5,
        "expected snap landing at 400.0, got {:.2}",
        scroll_state(&rt, "snap").offset
    );
}

#[test]
fn mouse_press_interrupts_in_bounds_fling_and_lets_overscroll_rebound() {
    let mut rt = Runtime::new(
        ListState { rows: 100, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. In-bounds coast halts immediately on new primary mouse press.
    rt.update(|_, tx| tx.fling("list", [0.0, -1200.0]));
    for _ in 0..5 {
        assert!(rt.frame(DT));
    }
    let mid = scroll_state(&rt, "list").offset;
    assert!(mid > 40.0, "expected coasting past 40 pt, got {mid:.1}");
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, true]);

    rt.pointer_down(100.0, 100.0);
    assert!(!rt.frame(DT), "mouse down must halt in-bounds Tx::fling immediately");
    assert_eq!(scroll_state(&rt, "list").offset, mid);
    assert_eq!(scroll_state(&rt, "list").coast(), 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
    rt.pointer_up(100.0, 100.0);
    rt.frame(DT);

    // 2. Overscrolled coast zeroes velocity on mouse down but keeps coast_elastic so rebound finishes.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling("list", [0.0, 1500.0]));
    for _ in 0..3 {
        assert!(rt.frame(DT));
    }
    assert!(
        scroll_state(&rt, "list").offset < -5.0,
        "expected negative overscroll, got {:.2}",
        scroll_state(&rt, "list").offset
    );

    rt.pointer_down(100.0, 100.0);
    assert_eq!(scroll_state(&rt, "list").coast(), 0.0, "mouse down must zero overscroll velocity");
    assert_eq!(
        scroll_state(&rt, "list").coast_elastic,
        [false, true],
        "overscrolled viewport must stay elastic so rebound finishes"
    );
    settle(&mut rt, 300);
    assert_eq!(scroll_state(&rt, "list").offset, 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
}

#[test]
fn reduced_motion_and_tx_instant_skip_momentum_and_snap_at_rest() {
    // 1. Reduced motion skips momentum and immediately snaps CSS Scroll Snap target at rest.
    let mut rt_rm = Runtime::new((), snap_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_rm.set_system_reduced_motion(true);
    rt_rm.frame(0.0);
    scroll_state_mut(&mut rt_rm, "snap").offset = 160.0;
    rt_rm.update(|_, tx| tx.fling("snap", [0.0, -1200.0]));
    assert!(!rt_rm.frame(DT), "reduced motion must skip momentum and land snap immediately");
    assert_eq!(scroll_state(&rt_rm, "snap").offset, 200.0);
    assert_eq!(scroll_state(&rt_rm, "snap").coast_elastic, [false, false]);

    // 2. Tx::instant() skips momentum and lands CSS Scroll Snap target immediately on normal motion.
    let mut rt_inst = Runtime::new((), snap_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_inst.frame(0.0);
    scroll_state_mut(&mut rt_inst, "snap").offset = 160.0;
    rt_inst.update(|_, tx| {
        tx.instant();
        tx.fling("snap", [0.0, -1200.0]);
    });
    assert!(!rt_inst.frame(DT), "Tx::instant() + Tx::fling must land snap immediately");
    assert_eq!(scroll_state(&rt_inst, "snap").offset, 200.0);
    assert_eq!(scroll_state(&rt_inst, "snap").coast_elastic, [false, false]);

    // 3. Reduced motion clamps pre-existing overscroll back into [0.0, max].
    let mut rt_clamp = Runtime::new(
        ListState { rows: 40, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_clamp.set_system_reduced_motion(true);
    rt_clamp.frame(0.0);
    scroll_state_mut(&mut rt_clamp, "list").offset = -30.0;
    rt_clamp.update(|_, tx| tx.fling("list", [0.0, 1200.0]));
    assert!(!rt_clamp.frame(DT));
    assert_eq!(scroll_state(&rt_clamp, "list").offset, 0.0);
    assert_eq!(scroll_state(&rt_clamp, "list").coast_elastic, [false, false]);
}

#[test]
fn non_finite_and_extreme_velocities_normalize_and_clamp_to_8000() {
    let mut rt = Runtime::new(BoardState::default(), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    for bad in [[f32::NAN, f32::INFINITY], [f32::NEG_INFINITY, f32::NAN]] {
        rt.update(|_, tx| tx.fling("board", bad));
        assert!(!rt.frame(DT), "non-finite velocity {bad:?} must normalize to 0 and stay idle");
        let st = scroll_state(&rt, "board");
        assert_eq!(st.x.offset, 0.0);
        assert_eq!(st.offset, 0.0);
        assert_eq!(st.coast_elastic, [false, false]);
    }

    let mut rt_v = Runtime::new(
        ListState { rows: 500, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_v.frame(0.0);
    rt_v.update(|_, tx| tx.fling("list", [0.0, -50_000.0]));
    assert!(rt_v.frame(0.0));
    assert_eq!(
        scroll_state(&rt_v, "list").coast(),
        8000.0,
        "extreme velocity must clamp to ±8000 pt/s"
    );
    settle(&mut rt_v, 600);
    let expected = f64::from(8000.0 - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    let final_y = scroll_state(&rt_v, "list").offset;
    assert!(final_y.is_finite());
    assert!(
        (final_y - expected).abs() < 10.0,
        "clamped 8000 pt/s fling expected ~{expected:.1}, got {final_y:.1}"
    );
}

#[test]
fn tx_fling_horizontal_rtl_respects_flow_toward() {
    let mut rt = Runtime::new(Direction::Rtl, strip_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // In RTL, positive pointer velocity (+x moves content right) increases logical scroll offset.
    rt.update(|_, tx| tx.fling("strip", [900.0, 0.0]));
    assert!(rt.frame(0.0));
    assert_eq!(scroll_state(&rt, "strip").x.coast(), 900.0);
    settle(&mut rt, 300);
    let forward = scroll_state(&rt, "strip").x.offset;
    let expected = f64::from(900.0 - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    assert!(
        (forward - expected).abs() < 5.0,
        "RTL +vx fling expected ~{expected:.1}, got {forward:.1}"
    );

    // Negative pointer velocity (-x moves content left) decreases logical RTL offset back toward 0.
    rt.update(|_, tx| tx.fling("strip", [-500.0, 0.0]));
    settle(&mut rt, 300);
    let back = scroll_state(&rt, "strip").x.offset;
    assert!(
        back < forward - 150.0,
        "RTL -vx fling must decrease offset ({forward:.1} -> {back:.1})"
    );
}

#[test]
fn tx_fling_stick_bottom_unpins_upward_and_repins_at_max() {
    // 1. Elastic overscroll past bottom rebounds and re-pins stick_bottom.
    let mut rt = Runtime::new(
        ListState { rows: 50, stick_bottom: true, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let max_y = scroll_state(&rt, "list").max;
    assert!(scroll_state(&rt, "list").pinned());
    assert_eq!(scroll_state(&rt, "list").offset, max_y);

    // Fling upward (content pulled down -> +vy) unpins and scrolls away from max.
    rt.update(|_, tx| tx.fling("list", [0.0, 900.0]));
    settle(&mut rt, 300);
    assert!(!scroll_state(&rt, "list").pinned(), "upward fling must unpin stick_bottom");
    assert!(scroll_state(&rt, "list").offset < max_y - 300.0);

    // Fling strongly downward (content pulled up -> -vy) overscrolls max, rebounds, and re-pins.
    rt.update(|_, tx| tx.fling("list", [0.0, -2500.0]));
    let mut seen_max = max_y;
    for _ in 0..400 {
        let active = rt.frame(DT);
        seen_max = seen_max.max(scroll_state(&rt, "list").offset);
        if !active {
            break;
        }
    }
    assert!(seen_max > max_y + 1.0, "expected elastic bottom overscroll past {max_y}, got {seen_max:.1}");
    assert_eq!(scroll_state(&rt, "list").offset, max_y);
    assert!(scroll_state(&rt, "list").pinned(), "rebound landing at max must re-pin stick_bottom");
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);

    // 2. OverscrollBehavior::None clamps flush at max and re-pins stick_bottom.
    let mut rt_none = Runtime::new(
        ListState {
            rows: 50,
            stick_bottom: true,
            overscroll: OverscrollBehavior::None,
            ..Default::default()
        },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_none.frame(0.0);
    let max_none = scroll_state(&rt_none, "list").max;
    rt_none.update(|_, tx| tx.fling("list", [0.0, 900.0]));
    settle(&mut rt_none, 300);
    assert!(!scroll_state(&rt_none, "list").pinned());
    rt_none.update(|_, tx| tx.fling("list", [0.0, -2500.0]));
    for _ in 0..300 {
        let active = rt_none.frame(DT);
        assert!(scroll_state(&rt_none, "list").offset <= max_none);
        if !active {
            break;
        }
    }
    assert_eq!(scroll_state(&rt_none, "list").offset, max_none);
    assert!(
        scroll_state(&rt_none, "list").pinned(),
        "OverscrollBehavior::None fling landing at max must re-pin stick_bottom"
    );
}

#[test]
fn tx_fling_same_turn_ordering_with_stop_scroll_and_scroll_to_instant() {
    let mut rt = Runtime::new(
        ListState { rows: 100, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Same-turn stop_scroll + scroll_to_instant run before fling, so fling coasts from 200.0.
    rt.update(|_, tx| {
        tx.stop_scroll("list");
        tx.scroll_to_instant("list", 0.0, 200.0);
        tx.fling("list", [0.0, -900.0]);
    });
    assert!(rt.frame(0.0));
    assert_eq!(scroll_state(&rt, "list").offset, 200.0);
    assert_eq!(scroll_state(&rt, "list").coast(), 900.0);

    // Advance partway, then a later-turn stop_scroll halts the fling immediately.
    for _ in 0..5 {
        assert!(rt.frame(DT));
    }
    let mid = scroll_state(&rt, "list").offset;
    assert!(mid > 240.0, "expected coast past 240 pt, got {mid:.1}");
    rt.update(|_, tx| tx.stop_scroll("list"));
    assert!(!rt.frame(DT), "later-turn stop_scroll must halt Tx::fling immediately");
    assert_eq!(scroll_state(&rt, "list").offset, mid);
    assert_eq!(scroll_state(&rt, "list").coast(), 0.0);
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, false]);
}

fn snap_x_view(_: &(), _: &mut Cx<()>) -> El {
    let items = row().h_full().children((0..10).map(|k| {
        el().key(format!("sx{k}"))
            .size(200.0, 100.0)
            .scroll_snap_align(ScrollSnapAlign::Start)
    }));
    col().size(200.0, 100.0).child(
        col()
            .key("snap_x")
            .size(200.0, 100.0)
            .scroll_x()
            .scroll_snap_type(ScrollSnapType::x_mandatory())
            .child(items),
    )
}

#[test]
fn tx_fling_followed_by_programmatic_runtime_fling_uses_programmatic_cutoff() {
    // 1. Vertical: Tx::fling followed by programmatic Runtime::fling at 5 pt/s
    // (below TOUCH_END_COAST_VEL = 10 pt/s, above programmatic 1 pt/s cutoff).
    let mut rt = Runtime::new(
        ListState { rows: 100, ..Default::default() },
        vertical_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling("list", [0.0, -900.0]));
    for _ in 0..3 {
        assert!(rt.frame(DT));
    }
    assert_eq!(scroll_state(&rt, "list").coast_elastic, [false, true]);

    let before_prog = scroll_state(&rt, "list").offset;
    rt.fling(100.0, 100.0, -5.0);
    assert_eq!(
        scroll_state(&rt, "list").coast_elastic,
        [false, false],
        "Runtime::fling must clear stale coast_elastic from an earlier Tx::fling"
    );
    let frames = settle(&mut rt, 200);
    let delta = scroll_state(&rt, "list").offset - before_prog;
    assert!(
        frames > 10 && delta > 1.5 && delta < 3.0,
        "programmatic Runtime::fling at 5 pt/s must decay to 1 pt/s (~2.0 pt over ~48 frames), got {delta:.2} pt in {frames} frames"
    );

    // 2. Horizontal: Tx::fling followed by programmatic Runtime::fling_xy at 5 pt/s.
    let mut rt_x = Runtime::new(Direction::Ltr, strip_view, (200.0, 100.0), Env::new(true, 1.0));
    rt_x.frame(0.0);
    rt_x.update(|_, tx| tx.fling("strip", [-900.0, 0.0]));
    for _ in 0..3 {
        assert!(rt_x.frame(DT));
    }
    assert_eq!(scroll_state(&rt_x, "strip").coast_elastic, [true, false]);

    let before_x = scroll_state(&rt_x, "strip").x.offset;
    rt_x.fling_xy(100.0, 50.0, -5.0, 0.0);
    assert_eq!(
        scroll_state(&rt_x, "strip").coast_elastic,
        [false, false],
        "Runtime::fling_xy must clear stale coast_elastic from an earlier Tx::fling"
    );
    let frames_x = settle(&mut rt_x, 200);
    let delta_x = scroll_state(&rt_x, "strip").x.offset - before_x;
    assert!(
        frames_x > 10 && delta_x > 1.5 && delta_x < 3.0,
        "programmatic Runtime::fling_xy at 5 pt/s must decay to 1 pt/s (~2.0 pt over ~48 frames), got {delta_x:.2} pt in {frames_x} frames"
    );
}

#[test]
fn mouse_press_interrupts_tx_fling_css_scroll_snap_glide() {
    // 1. Vertical CSS Scroll Snap glide started by Tx::fling halts on mouse press.
    let mut rt = Runtime::new((), snap_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.fling("snap", [0.0, -900.0]));
    assert!(rt.frame(0.0));
    assert_eq!(scroll_state(&rt, "snap").fling_snap, [false, true]);
    assert!(scroll_state(&rt, "snap").glide().is_some());

    for _ in 0..3 {
        assert!(rt.frame(DT));
    }
    let mid_y = scroll_state(&rt, "snap").offset;
    assert!(mid_y > 10.0 && mid_y < 390.0, "expected mid-glide offset, got {mid_y:.1}");

    rt.pointer_down(100.0, 100.0);
    assert!(scroll_state(&rt, "snap").glide().is_none(), "mouse down must halt Tx::fling snap glide");
    assert_eq!(scroll_state(&rt, "snap").fling_snap, [false, false]);
    assert!(!rt.frame(DT), "halted Tx::fling snap glide must stay idle");
    assert_eq!(scroll_state(&rt, "snap").offset, mid_y);

    // 2. Horizontal CSS Scroll Snap glide started by Tx::fling halts on mouse press.
    let mut rt_x = Runtime::new((), snap_x_view, (200.0, 100.0), Env::new(true, 1.0));
    rt_x.frame(0.0);
    rt_x.update(|_, tx| tx.fling("snap_x", [-900.0, 0.0]));
    assert!(rt_x.frame(0.0));
    assert_eq!(scroll_state(&rt_x, "snap_x").fling_snap, [true, false]);
    assert!(matches!(scroll_state(&rt_x, "snap_x").x.motion, XMotion::Glide { snap: true, .. }));

    for _ in 0..3 {
        assert!(rt_x.frame(DT));
    }
    let mid_x = scroll_state(&rt_x, "snap_x").x.offset;
    assert!(mid_x > 10.0 && mid_x < 390.0, "expected mid-glide x offset, got {mid_x:.1}");

    rt_x.pointer_down(100.0, 50.0);
    assert!(
        matches!(scroll_state(&rt_x, "snap_x").x.motion, XMotion::Rest),
        "mouse down must halt horizontal Tx::fling snap glide"
    );
    assert_eq!(scroll_state(&rt_x, "snap_x").fling_snap, [false, false]);
    assert!(!rt_x.frame(DT), "halted horizontal Tx::fling snap glide must stay idle");
    assert_eq!(scroll_state(&rt_x, "snap_x").x.offset, mid_x);
}

#[test]
fn tx_fling_subframe_boundary_split_invariance_and_overscroll_none() {
    let hz120 = [1.0 / 120.0; 12];
    let hz60 = [1.0 / 60.0; 6];
    let hz30 = [1.0 / 30.0; 3];
    let jitter = [0.007, 0.019, 0.011, 0.029, 0.008, 0.016, 0.010];
    let schedules: &[&[f64]] = &[&hz120, &hz60, &hz30, &jitter];
    let omega = scroll_touch::TOUCH_REBOUND_OMEGA;

    // 1. Exponential Tx::fling and linear ScrollFling::deceleration(1500.0) share invariant overscroll.
    for decel in [None, Some(1500.0_f32)] {
        for start in [0.0_f64, 5.0, 20.0, 60.0] {
            let mut at_tenth = Vec::with_capacity(schedules.len());
            let mut peaks = Vec::with_capacity(schedules.len());
            for &dts in schedules {
                let mut rt = Runtime::new(
                    ListState { rows: 100, ..Default::default() },
                    vertical_view,
                    (200.0, 200.0),
                    Env::new(true, 1.0),
                );
                rt.frame(0.0);
                rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, start as f32));
                rt.frame(0.0);
                rt.update(|_, tx| match decel {
                    None => tx.fling("list", [0.0, 3000.0]),
                    Some(a) => tx.fling_with("list", [0.0, 3000.0], ScrollFling::deceleration(a)),
                });
                let mut peak = start;
                for &dt in dts {
                    let _ = rt.frame(dt);
                    let st = scroll_state(&rt, "list");
                    if st.offset < 0.0 {
                        let v = f64::from(st.coast());
                        let b = v + omega * st.offset;
                        if b != 0.0 {
                            let apex = scroll_touch::rebound(st.offset, st.coast(), 0.0, (v / (omega * b)) as f32).0;
                            peak = peak.min(apex);
                        }
                    }
                }
                at_tenth.push(scroll_state(&rt, "list").offset);
                peaks.push(peak);
                settle(&mut rt, 300);
                assert_eq!(scroll_state(&rt, "list").offset, 0.0);
            }
            let off_spread = at_tenth.iter().copied().fold(f64::NEG_INFINITY, f64::max)
                - at_tenth.iter().copied().fold(f64::INFINITY, f64::min);
            let peak_spread = peaks.iter().copied().fold(f64::NEG_INFINITY, f64::max)
                - peaks.iter().copied().fold(f64::INFINITY, f64::min);
            assert!(off_spread < 0.25, "decel={decel:?} start={start}: off spread {off_spread:.4} ({at_tenth:?})");
            assert!(peak_spread < 0.25, "decel={decel:?} start={start}: peak spread {peak_spread:.4} ({peaks:?})");
            assert!(peaks[0] < -50.0, "decel={decel:?} start={start}: expected overscroll ({peaks:?})");
        }
    }

    // 2. OverscrollBehavior::None clamps flush with zero overshoot across frame rates.
    for decel in [None, Some(1500.0_f32)] {
        for dt in [1.0 / 120.0, 1.0 / 60.0, 1.0 / 30.0] {
            let mut rt = Runtime::new(
                ListState { rows: 100, overscroll: OverscrollBehavior::None, ..Default::default() },
                vertical_view,
                (200.0, 200.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 20.0));
            rt.frame(0.0);
            rt.update(|_, tx| match decel {
                None => tx.fling("list", [0.0, 3000.0]),
                Some(a) => tx.fling_with("list", [0.0, 3000.0], ScrollFling::deceleration(a)),
            });
            for _ in 0..200 {
                let active = rt.frame(dt);
                assert!(scroll_state(&rt, "list").offset >= 0.0, "decel={decel:?} dt={dt} must never overshoot");
                if !active {
                    break;
                }
            }
            let st = scroll_state(&rt, "list");
            assert_eq!(st.offset, 0.0);
            assert_eq!(st.coast_elastic, [false, false]);
        }
    }

    // 3. ScrollSource priority and exact wall hit (rem_dt == 0.0) without premature settle.
    let mut off = 5.0;
    let (v1, moving1, src1, _) = step_elastic_coast(&mut off, -3000.0, 1000.0, 1.0 / 60.0, true, false, CoastBrake::Touch);
    assert!(moving1 && off < 0.0 && src1 == ScrollSource::Momentum, "t_hit > 0 must report Momentum: {src1:?}");
    let (_, moving2, src2, _) = step_elastic_coast(&mut off, v1, 1000.0, 1.0 / 60.0, true, false, CoastBrake::Touch);
    assert!(moving2 && src2 == ScrollSource::EdgeReturn, "overscrolled frame must report EdgeReturn: {src2:?}");

    let mut at_edge = 0.0;
    let (_, edge_moving, edge_src, _) = step_elastic_coast(&mut at_edge, -3000.0, 1000.0, 1.0 / 60.0, true, false, CoastBrake::Touch);
    assert!(edge_moving && at_edge < 0.0 && edge_src == ScrollSource::EdgeReturn);

    let mut exact = 18.75;
    let (ev, emoving, _, _) = step_elastic_coast(&mut exact, -200.0, 1000.0, 0.125, true, false, CoastBrake::Linear { decel: 800.0, shared_t_stop: None });
    assert_eq!(exact, 0.0);
    assert!(emoving && ev == -100.0, "exact wall hit must keep moving at v_hit=-100 (got {ev})");
    let _ = step_elastic_coast(&mut exact, ev, 1000.0, 1.0 / 60.0, true, false, CoastBrake::Linear { decel: 800.0, shared_t_stop: None });
    assert!(exact < -1.0, "next frame after exact wall hit must rebound into overscroll, got {exact}");

    let mut unit = 0.1875;
    let (uv, umoving, _, _) = step_elastic_coast(&mut unit, -2.0, 1000.0, 0.125, true, false, CoastBrake::Linear { decel: 8.0, shared_t_stop: None });
    assert_eq!(unit, 0.0);
    assert!(umoving && uv == -1.0, "exact wall hit at |v_hit| == 1.0 must stay active (got {uv})");
}

#[test]
fn linear_wall_impact_avoids_cancellation_and_preserves_edge_return_source() {
    // Near-zero linear decel (q ~ 1e-17): rationalized root preserves exact 6.67 ms impact time.
    let dt = 1.0_f32 / 60.0;
    let mut off = 20.0_f64;
    let (v, moving, src, moved) = step_elastic_coast(
        &mut off,
        -3000.0,
        1000.0,
        dt,
        true,
        false,
        CoastBrake::Linear { decel: 1e-12, shared_t_stop: None },
    );
    let (expected_off, expected_v) =
        scroll_touch::rebound(0.0, -3000.0, 0.0, (f64::from(dt) - 20.0 / 3000.0) as f32);
    assert!(moving && moved && src == ScrollSource::Momentum);
    assert!(
        (off - expected_off).abs() < 1e-3 && (off + 26.08).abs() < 0.02,
        "expected ~{expected_off:.4} pt (not -39.59 pt from cancellation), got {off:.4}"
    );
    assert!((v - expected_v).abs() < 1e-2, "expected v ~ {expected_v:.2}, got {v:.2}");

    // Starting overscrolled keeps ScrollSource::EdgeReturn even when crossing into [0.0, max].
    let mut inward = -5.0_f64;
    let (iv, imoving, isrc, _) =
        step_elastic_coast(&mut inward, 3000.0, 1000.0, dt, true, false, CoastBrake::Touch);
    assert!(imoving && inward > 0.0 && isrc == ScrollSource::EdgeReturn, "got off={inward} src={isrc:?}");
    let (_, _, next_src, _) =
        step_elastic_coast(&mut inward, iv, 1000.0, dt, true, false, CoastBrake::Touch);
    assert_eq!(next_src, ScrollSource::Momentum);

    // Overscrolled double-split across a tiny max still keeps ScrollSource::EdgeReturn.
    let mut tiny = -5.0_f64;
    let (_, tmoving, tsrc, _) =
        step_elastic_coast(&mut tiny, 3000.0, 5.0, dt, true, false, CoastBrake::Touch);
    assert!(tmoving && tiny > 5.0 && tsrc == ScrollSource::EdgeReturn, "got off={tiny} src={tsrc:?}");
}
use super::*;
use crate::app_drag::{PayloadDragOutcome, PayloadHoverPhase, reset_global_for_test};
use crate::{
    Cx, Direction, Drag, DragAutoScroll, El, Env, GrowthSpec, Key, KeyEvent, Mods, Runtime,
    ScrollSpec, col, el, row,
};

struct DragTestGuard;

impl DragTestGuard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for DragTestGuard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ItemId(u32);

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn scroll_y<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let id = rt
        .tree
        .iter_nodes()
        .find(|n| n.named(key))
        .expect("scroll viewport node")
        .id;
    let st = rt.scroll.scrolls.get(&id).expect("scroll state");
    (st.offset, st.max)
}

fn scroll_x_of<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let id = rt
        .tree
        .iter_nodes()
        .find(|n| n.named(key))
        .expect("scroll viewport node")
        .id;
    let st = rt.scroll.scrolls.get(&id).expect("scroll state");
    (st.x.offset, st.x.max)
}

// ── Pure curve & state machine tests ────────────────────────────────────────────────────────────

#[test]
fn drag_auto_scroll_speed_curve_and_zone_cap() {
    // Matches the exact curve from #3396: min(200, height/3), (depth/zone)^2 * 1500, full 1500 at/past edge.
    let cfg = DragAutoScroll::new(200.0, 1500.0);
    assert!(cfg.is_enabled());
    assert!(!cfg.allows_pointer_drag());

    // 600pt viewport -> zone = min(200, 600/3) = 200pt.
    assert_eq!(cfg.speed(300.0, 0.0, 600.0), 0.0, "center dead zone");
    assert_eq!(cfg.speed(200.0, 0.0, 600.0), 0.0, "top zone boundary");
    assert_eq!(cfg.speed(400.0, 0.0, 600.0), 0.0, "bottom zone boundary");

    // 10pt inside bottom edge -> depth = 190, t = 0.95 -> 0.95^2 * 1500 = 1353.75.
    let near_bottom = cfg.speed(590.0, 0.0, 600.0);
    assert!((near_bottom - 0.95 * 0.95 * 1500.0).abs() < 1e-3, "got {near_bottom}");

    // Halfway into top zone (pointer = 100) -> depth = 100, t = 0.5 -> -375.
    let mid_top = cfg.speed(100.0, 0.0, 600.0);
    assert!((mid_top - (-375.0)).abs() < 1e-3, "got {mid_top}");

    // At and past edges -> full ±1500.
    assert_eq!(cfg.speed(600.0, 0.0, 600.0), 1500.0);
    assert_eq!(cfg.speed(650.0, 0.0, 600.0), 1500.0);
    assert_eq!(cfg.speed(0.0, 0.0, 600.0), -1500.0);
    assert_eq!(cfg.speed(-50.0, 0.0, 600.0), -1500.0);

    // Short 300pt viewport -> zone capped to 300/3 = 100pt.
    assert_eq!(cfg.speed(150.0, 0.0, 300.0), 0.0);
    assert_eq!(cfg.speed(100.0, 0.0, 300.0), 0.0);
    assert_eq!(cfg.speed(200.0, 0.0, 300.0), 0.0);
    let mid_short = cfg.speed(250.0, 0.0, 300.0);
    assert!((mid_short - 375.0).abs() < 1e-3, "got {mid_short}");

    // Minimum speed floor and disabled / invalid inputs.
    let with_min = DragAutoScroll::new(100.0, 500.0).min_speed(100.0);
    let just_in = with_min.speed(201.0, 0.0, 300.0);
    assert!(just_in > 100.0 && just_in < 105.0, "got {just_in}");

    let disabled = DragAutoScroll::disabled();
    assert!(!disabled.is_enabled());
    assert_eq!(disabled.speed(599.0, 0.0, 600.0), 0.0);

    let sanitized = DragAutoScroll::new(f32::NAN, -10.0);
    assert!(!sanitized.is_enabled());
    assert_eq!(cfg.speed(f32::NAN, 0.0, 600.0), 0.0);
}

#[test]
fn state_machine_transitions_step_clamp_extent_and_stop() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let id = NodeId(7);

    let edge = |offset: f64, max: f64, speed: f32| Edges {
        x: None,
        y: Some(AxisEdge {
            id,
            speed,
            room: if speed > 0.0 { (max - offset).max(0.0) } else { offset.max(0.0) },
            offset,
            max,
        }),
    };

    // Moved into edge zone -> Running + WakeAt.
    let eff: Vec<_> = step(&mut seq, &mut state, Event::Moved { now: 1.0, edges: edge(0.0, 100.0, 600.0) })
        .into_iter()
        .collect();
    assert_eq!(eff, [Effect::WakeAt(1.0)]);
    let State::Running { attempt: a1, .. } = state else { panic!("expected Running") };

    // Stale attempt is ignored.
    let stale = step(&mut seq, &mut state, Event::Due { attempt: Attempt(a1.0 + 99), now: 1.02, edges: edge(0.0, 100.0, 600.0) });
    assert!(stale.is_empty());

    // Zero-dt frame stays Running and re-wakes without false stuck detection.
    let zero_dt: Vec<_> = step(&mut seq, &mut state, Event::Due { attempt: a1, now: 1.0, edges: edge(0.0, 100.0, 600.0) })
        .into_iter()
        .collect();
    assert_eq!(zero_dt, [Effect::WakeAt(1.0)]);
    let State::Running { attempt: a2, .. } = state else { panic!("expected Running") };

    // Normal dt=0.02s step -> Scroll(~12.0) + WakeAt -> Laying -> Laid -> RefreshHover + Running.
    let eff: Vec<_> = step(&mut seq, &mut state, Event::Due { attempt: a2, now: 1.02, edges: edge(0.0, 100.0, 600.0) })
        .into_iter()
        .collect();
    assert_eq!(eff.len(), 2);
    assert!(matches!(eff[0], Effect::Scroll { id: got_id, horizontal: false, by } if got_id == id && (by - 12.0).abs() < 1e-9), "{eff:?}");
    assert_eq!(eff[1], Effect::WakeAt(1.02));
    assert!(matches!(state, State::Laying { next: Some(_), .. }));

    let laid: Vec<_> = step(&mut seq, &mut state, Event::Laid).into_iter().collect();
    assert_eq!(laid, [Effect::RefreshHover]);
    let State::Running { attempt: a3, .. } = state else { panic!("expected Running") };

    // Step that reaches max clamps exact remaining room and stops waking.
    let eff: Vec<_> = step(&mut seq, &mut state, Event::Due { attempt: a3, now: 1.07, edges: edge(90.0, 100.0, 600.0) })
        .into_iter()
        .collect();
    assert_eq!(eff, [Effect::Scroll { id, horizontal: false, by: 10.0 }]);
    assert!(matches!(state, State::Laying { next: None, .. }));

    let laid: Vec<_> = step(&mut seq, &mut state, Event::Laid).into_iter().collect();
    assert_eq!(laid, [Effect::RefreshHover]);
    assert_eq!(state, State::AtEnd { x: None, y: Some((id, 100.0)) });

    // Content grows -> Extent resumes Running.
    let eff: Vec<_> = step(&mut seq, &mut state, Event::Extent { now: 1.1, edges: edge(100.0, 200.0, 600.0) })
        .into_iter()
        .collect();
    assert_eq!(eff, [Effect::WakeAt(1.1)]);
    assert!(matches!(state, State::Running { .. }));

    // Stop resets to Idle.
    let stopped = step(&mut seq, &mut state, Event::Stop);
    assert!(stopped.is_empty());
    assert_eq!(state, State::Idle);
}

// ── End-to-end headless runtime tests ───────────────────────────────────────────────────────────

#[derive(Default)]
struct ListState {
    rows: usize,
    virtual_rows: bool,
    stick_bottom: bool,
    config: Option<DragAutoScroll>,
    hovered: Vec<(usize, PayloadHoverPhase)>,
    dropped: Option<usize>,
    ended: Option<PayloadDragOutcome>,
}

fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    let source = el()
        .key("source")
        .w(80.0)
        .h(240.0)
        .drag_payload(ItemId(1))
        .on_payload_drag_end(|s: &mut ListState, outcome, _| {
            s.ended = Some(outcome);
        });

    let build_row = |i: usize| {
        el().key(format!("r{i}"))
            .w_full()
            .h(40.0)
            .on_payload_hover(move |s: &mut ListState, ev, _| {
                if ev.entered() || ev.left() {
                    s.hovered.push((i, ev.phase()));
                }
            })
            .on_payload_drop_as::<ListState, ItemId>(move |s, _item, _, _| {
                s.dropped = Some(i);
            })
    };

    let content = if s.virtual_rows {
        col().key("list").w_full().growth(GrowthSpec::default()).virtual_rows(
            s.rows,
            40.0,
            |_: &ListState, i| format!("r{i}").into(),
            move |_: &ListState, i| build_row(i),
        )
    } else {
        col().key("list").w_full().children((0..s.rows).map(build_row))
    };

    let mut scroll = col()
        .key("scroll")
        .w(220.0)
        .h(240.0)
        .scroll(ScrollSpec { stick_bottom: s.stick_bottom })
        .child(content);
    if let Some(cfg) = s.config {
        scroll = scroll.scroll_drag_auto_scroll(cfg);
    }

    row().key("root").w(300.0).h(240.0).child(source).child(scroll)
}

fn start_payload_drag(rt: &mut Runtime<ListState>, target_x: f32, target_y: f32) {
    rt.pointer_down(40.0, 40.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(target_x, target_y);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging(), "payload drag should have started");
}

#[test]
fn vertical_payload_drag_scrolls_to_end_and_refreshes_drop_hover() {
    let _guard = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        ListState { rows: 40, ..Default::default() },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Hold still 10 points inside the bottom edge (viewport y = 0..240 -> pointer y = 230).
    start_payload_drag(&mut rt, 180.0, 230.0);
    let initial_hover = rt.app_drag_hovered();
    assert!(initial_hover.is_some(), "should hover a row inside the list");

    let mut prev_offset = scroll_y(&rt, "scroll").0;
    let mut distinct_hovers = Vec::new();
    if let Some(h) = initial_hover {
        distinct_hovers.push(h);
    }
    let mut reached_end = false;
    for _ in 0..300 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, max) = scroll_y(&rt, "scroll");
        assert!(off >= prev_offset - 1e-6 && off <= max + 1e-6, "monotone & clamped: {off} / {max}");
        if let Some(h) = rt.app_drag_hovered()
            && distinct_hovers.last() != Some(&h)
        {
            distinct_hovers.push(h);
        }
        prev_offset = off;
        if (off - max).abs() <= 1e-3 && !animating {
            reached_end = true;
            break;
        }
    }

    let (off, max) = scroll_y(&rt, "scroll");
    assert!(reached_end, "should scroll smoothly to max and settle idle: off={off}, max={max}");
    assert!((off - max).abs() <= 1e-3, "expected offset at max ({max}), got {off}");
    assert!(
        distinct_hovers.len() >= 10,
        "hover should track rows scrolling underneath: {distinct_hovers:?}"
    );
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("r39"), "final row under stationary pointer");
    assert_eq!(rt.wake_deadline(), None, "no idle wake once resting at scroll limit");

    // Releasing drops on the newly scrolled-in final row.
    rt.pointer_up(180.0, 230.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dropped, Some(39));
    assert_eq!(rt.state.ended, Some(PayloadDragOutcome::Dropped));
    assert!(!rt.is_app_dragging());
}

#[test]
fn vertical_payload_drag_scrolls_back_up_from_top_edge() {
    let _guard = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        ListState { rows: 40, ..Default::default() },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Scroll to the bottom first.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 2000.0));
    settle(&mut rt);
    let (start_off, max) = scroll_y(&rt, "scroll");
    assert!((start_off - max).abs() < 1.0 && max > 500.0);

    // Start drag and hold 10pt inside the top edge (y = 10).
    start_payload_drag(&mut rt, 180.0, 10.0);
    for _ in 0..300 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, _) = scroll_y(&rt, "scroll");
        assert!(off >= 0.0, "clamped at 0: {off}");
        if off <= 1e-3 && !animating {
            break;
        }
    }
    let (off, _) = scroll_y(&rt, "scroll");
    assert!(off <= 1e-3, "should scroll all the way back to top: {off}");
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("r0"));
}

#[test]
fn horizontal_payload_drag_scrolls_right_and_left_with_hover_refresh() {
    let _guard = DragTestGuard::acquire();

    #[derive(Default)]
    struct HState {
        dropped: Option<usize>,
    }

    fn h_view(_: &HState, _: &mut Cx<HState>) -> El {
        let source = el().key("source").w(300.0).h(60.0).drag_payload(ItemId(7));
        let cols = row().key("cols").children((0..30).map(|i| {
            el().key(format!("c{i}"))
                .w(40.0)
                .h(120.0)
                .on_payload_drop_as::<HState, ItemId>(move |s, _, _, _| {
                    s.dropped = Some(i);
                })
        }));
        let strip = col().key("hscroll").w(300.0).h(120.0).scroll_x().child(cols);
        col().key("root").w(300.0).h(180.0).child(source).child(strip)
    }

    let mut rt = Runtime::new(HState::default(), h_view, (300.0, 180.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Drag into right edge zone (x = 292, y = 120).
    rt.pointer_down(40.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(292.0, 120.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());

    for _ in 0..300 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, max) = scroll_x_of(&rt, "hscroll");
        if (off - max).abs() <= 1e-3 && !animating {
            break;
        }
    }
    let (off, max) = scroll_x_of(&rt, "hscroll");
    assert!(max > 500.0 && (off - max).abs() <= 1e-3, "scrolled right to max: off={off}, max={max}");
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("c29"));

    // Move to left edge zone (x = 8, y = 120) -> scrolls all the way back to 0.
    rt.pointer_move(8.0, 120.0);
    for _ in 0..300 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, _) = scroll_x_of(&rt, "hscroll");
        if off <= 1e-3 && !animating {
            break;
        }
    }
    let (off, _) = scroll_x_of(&rt, "hscroll");
    assert!(off <= 1e-3, "scrolled back to 0: off={off}");
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("c0"));

    rt.pointer_up(8.0, 120.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dropped, Some(0));
}

#[test]
fn scroll_xy_corner_drag_scrolls_both_axes_simultaneously() {
    let _guard = DragTestGuard::acquire();

    fn xy_view(_: &(), _: &mut Cx<()>) -> El {
        let source = el().key("source").w(300.0).h(40.0).drag_payload(ItemId(9));
        let grid = col().key("grid").children((0..20).map(|r| {
            row().key(format!("row{r}")).children((0..20).map(|c| {
                el().key(format!("cell_{r}_{c}")).w(50.0).h(50.0).on_payload_drop(|_: &mut (), _, _, _| {})
            }))
        }));
        let vp = col().key("xy").w(300.0).h(200.0).scroll_xy().child(grid);
        col().key("root").w(300.0).h(240.0).child(source).child(vp)
    }

    let mut rt = Runtime::new((), xy_view, (300.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Hold inside bottom-right corner of the xy viewport (x = 292, y = 232).
    rt.pointer_down(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(292.0, 232.0);
    rt.frame(1.0 / 60.0);

    for _ in 0..300 {
        let animating = rt.frame(1.0 / 60.0);
        let (ox, mx) = scroll_x_of(&rt, "xy");
        let (oy, my) = scroll_y(&rt, "xy");
        if (ox - mx).abs() <= 1e-3 && (oy - my).abs() <= 1e-3 && !animating {
            break;
        }
    }
    let (ox, mx) = scroll_x_of(&rt, "xy");
    let (oy, my) = scroll_y(&rt, "xy");
    assert!(mx > 500.0 && (ox - mx).abs() <= 1e-3, "x reached max: {ox}/{mx}");
    assert!(my > 500.0 && (oy - my).abs() <= 1e-3, "y reached max: {oy}/{my}");
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("cell_19_19"));
}

#[test]
fn leaving_edge_zone_or_window_or_escaping_stops_auto_scroll_cleanly() {
    let _guard = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        ListState { rows: 40, ..Default::default() },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // 1. Scroll briefly at bottom edge, then move to center dead zone -> scrolling stops.
    start_payload_drag(&mut rt, 180.0, 230.0);
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    let after_edge = scroll_y(&rt, "scroll").0;
    assert!(after_edge > 20.0, "expected scrolling: {after_edge}");

    rt.pointer_move(180.0, 120.0);
    rt.frame(1.0 / 60.0);
    let stopped_at = scroll_y(&rt, "scroll").0;
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert!((scroll_y(&rt, "scroll").0 - stopped_at).abs() <= 1e-6, "center zone must not scroll");
    assert_eq!(rt.wake_deadline(), None);

    // 2. Re-enter bottom edge, then pointer_leave -> scrolling stops without ending drag.
    rt.pointer_move(180.0, 230.0);
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    let before_leave = scroll_y(&rt, "scroll").0;
    assert!(before_leave > stopped_at + 10.0);
    rt.pointer_leave();
    rt.frame(1.0 / 60.0);
    let after_leave = scroll_y(&rt, "scroll").0;
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert!((scroll_y(&rt, "scroll").0 - after_leave).abs() <= 1e-6, "pointer_leave must stop scroll");
    assert!(rt.is_app_dragging(), "pointer_leave does not cancel cross-window drag");

    // 3. Re-enter bottom edge, then press Escape -> drag cancelled and scrolling stops.
    rt.pointer_move(180.0, 230.0);
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    let before_esc = scroll_y(&rt, "scroll").0;
    assert!(before_esc > after_leave + 10.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let after_esc = scroll_y(&rt, "scroll").0;
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.state.ended, Some(PayloadDragOutcome::Escaped));
    assert!((scroll_y(&rt, "scroll").0 - after_esc).abs() <= 1e-6, "Escape must stop scroll");
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn custom_config_and_disabled_opt_out_work() {
    let _guard = DragTestGuard::acquire();

    // Disabled viewport does not auto-scroll.
    let mut rt_off = Runtime::new(
        ListState { rows: 40, config: Some(DragAutoScroll::disabled()), ..Default::default() },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_off);
    start_payload_drag(&mut rt_off, 180.0, 235.0);
    for _ in 0..20 {
        rt_off.frame(1.0 / 60.0);
    }
    assert_eq!(scroll_y(&rt_off, "scroll").0, 0.0, "disabled viewport must not scroll");
    rt_off.pointer_up(180.0, 235.0);
    rt_off.frame(1.0 / 60.0);

    // Custom high-speed config (200pt zone capped to 80pt on 240pt viewport, 1500 pt/s) scrolls
    // faster and engages deeper inside the viewport than default 48pt / 900 pt/s.
    let mut rt_fast = Runtime::new(
        ListState { rows: 40, config: Some(DragAutoScroll::new(200.0, 1500.0)), ..Default::default() },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_fast);
    // y = 180 is 60pt inside bottom edge: outside default 48pt zone, inside custom 80pt zone!
    start_payload_drag(&mut rt_fast, 180.0, 180.0);
    for _ in 0..10 {
        rt_fast.frame(1.0 / 60.0);
    }
    assert!(scroll_y(&rt_fast, "scroll").0 > 10.0, "custom wider zone should scroll at y=180");
}

#[test]
fn on_pointer_drag_opt_in_and_default_off() {
    let _guard = DragTestGuard::acquire();

    #[derive(Default)]
    struct DragState {
        opt_in: bool,
        drag_ys: Vec<f32>,
    }

    fn drag_view(s: &DragState, _: &mut Cx<DragState>) -> El {
        let rows = col().key("rows").w_full().children((0..30).map(|i| {
            let mut item = el().key(format!("r{i}")).w_full().h(40.0);
            if i == 0 {
                item = item.on_drag(|s: &mut DragState, d: &mut Drag, _| {
                    s.drag_ys.push(d.y);
                });
            }
            item
        }));
        let mut vp = col().key("scroll").w(200.0).h(200.0).scroll(ScrollSpec::default()).child(rows);
        if s.opt_in {
            vp = vp.scroll_drag_auto_scroll(DragAutoScroll::default().on_pointer_drag(true));
        }
        col().key("root").w(200.0).h(200.0).child(vp)
    }

    // Default: on_drag press does NOT auto-scroll.
    let mut rt = Runtime::new(DragState { opt_in: false, ..Default::default() }, drag_view, (200.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.pointer_down(100.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(100.0, 192.0);
    for _ in 0..15 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(scroll_y(&rt, "scroll").0, 0.0, "on_drag must not auto-scroll without opt-in");
    rt.pointer_up(100.0, 192.0);
    rt.frame(1.0 / 60.0);

    // Opted in: on_drag press DOES auto-scroll and delivers updated local Y coordinates.
    let mut rt_on = Runtime::new(DragState { opt_in: true, ..Default::default() }, drag_view, (200.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt_on);
    rt_on.pointer_down(100.0, 20.0);
    rt_on.frame(1.0 / 60.0);
    rt_on.pointer_move(100.0, 192.0);
    rt_on.frame(1.0 / 60.0);
    let ys_before = rt_on.state.drag_ys.len();
    for _ in 0..15 {
        rt_on.frame(1.0 / 60.0);
    }
    assert!(scroll_y(&rt_on, "scroll").0 > 50.0, "opted-in on_drag should auto-scroll");
    assert!(rt_on.state.drag_ys.len() > ys_before, "on_drag should receive refreshed coords");
    assert!(
        rt_on.state.drag_ys.last().copied().unwrap_or(0.0) > 250.0,
        "local Y should advance as content scrolls: {:?}",
        rt_on.state.drag_ys.last()
    );
    rt_on.pointer_up(100.0, 192.0);
    rt_on.frame(1.0 / 60.0);
    let stopped = scroll_y(&rt_on, "scroll").0;
    for _ in 0..10 {
        rt_on.frame(1.0 / 60.0);
    }
    assert!((scroll_y(&rt_on, "scroll").0 - stopped).abs() <= 1e-6);
}

#[test]
fn virtual_rows_list_mounts_and_hovers_rows_during_payload_drag_auto_scroll() {
    let _guard = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        ListState { rows: 60, virtual_rows: true, ..Default::default() },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    start_payload_drag(&mut rt, 180.0, 232.0);
    for _ in 0..400 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, max) = scroll_y(&rt, "scroll");
        if (off - max).abs() <= 1e-3 && !animating {
            break;
        }
    }
    let (off, max) = scroll_y(&rt, "scroll");
    assert!((off - max).abs() <= 1e-3 && max > 1000.0, "virtual list reached end: {off}/{max}");
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("r59"));

    rt.pointer_up(180.0, 232.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dropped, Some(59));
}

#[test]
fn cross_window_payload_drag_scrolls_target_window_and_stops_on_remote_end() {
    let _guard = DragTestGuard::acquire();

    fn source_view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").w(200.0).h(200.0).child(el().key("src").w(200.0).h(200.0).drag_payload(ItemId(3)))
    }

    let mut rt_src = Runtime::new((), source_view, (200.0, 200.0), Env::new(true, 1.0));
    let mut rt_dst = Runtime::new(
        ListState { rows: 40, ..Default::default() },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_src);
    settle(&mut rt_dst);

    // Start drag in source window, leave source, enter destination window's bottom edge.
    rt_src.pointer_down(50.0, 50.0);
    rt_src.frame(1.0 / 60.0);
    rt_src.pointer_move(80.0, 50.0);
    rt_src.frame(1.0 / 60.0);
    assert!(rt_src.is_app_dragging());
    rt_src.pointer_leave();
    rt_src.frame(1.0 / 60.0);

    rt_dst.pointer_move(180.0, 232.0);
    for _ in 0..15 {
        rt_dst.frame(1.0 / 60.0);
    }
    let scrolled = scroll_y(&rt_dst, "scroll").0;
    assert!(scrolled > 50.0, "target window should auto-scroll during cross-window drag: {scrolled}");

    // Escape in source window ends global drag; target window stops scrolling cleanly.
    rt_src.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt_src.frame(1.0 / 60.0);
    assert!(!rt_src.is_app_dragging());
    assert!(rt_dst.core().has_app_drag_pending());

    rt_dst.frame(1.0 / 60.0);
    let stopped = scroll_y(&rt_dst, "scroll").0;
    for _ in 0..10 {
        rt_dst.frame(1.0 / 60.0);
    }
    assert!((scroll_y(&rt_dst, "scroll").0 - stopped).abs() <= 1e-6);
    assert_eq!(rt_dst.wake_deadline(), None);
}

#[test]
fn stick_bottom_viewport_scrolls_up_on_top_edge() {
    let _guard = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        ListState { rows: 40, stick_bottom: true, ..Default::default() },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let (start_off, max) = scroll_y(&rt, "scroll");
    assert!((start_off - max).abs() < 1.0 && max > 500.0);

    // Drag to top edge -> must detach from stick_bottom and scroll up smoothly.
    start_payload_drag(&mut rt, 180.0, 8.0);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    let (off, _) = scroll_y(&rt, "scroll");
    assert!(off < max - 100.0, "stick_bottom viewport must detach and scroll up: off={off}, max={max}");
}
#[test]
fn rtl_horizontal_payload_drag_scrolls_left_to_max_and_right_to_start() {
    let _guard = DragTestGuard::acquire();

    fn rtl_view(_: &(), _: &mut Cx<()>) -> El {
        let source = el().key("source").w(300.0).h(60.0).drag_payload(ItemId(11));
        let cols = row().key("cols").children((0..30).map(|i| {
            el().key(format!("c{i}")).w(40.0).h(120.0).on_payload_drop(|_: &mut (), _, _, _| {})
        }));
        let strip = col().key("hscroll").w(300.0).h(120.0).dir(Direction::Rtl).scroll_x().child(cols);
        col().key("root").w(300.0).h(180.0).child(source).child(strip)
    }

    let mut rt = Runtime::new((), rtl_view, (300.0, 180.0), Env::new(true, 1.0));
    settle(&mut rt);

    // In RTL, holding near the LEFT edge scrolls deeper (increasing offset toward max).
    rt.pointer_down(150.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(8.0, 120.0);
    rt.frame(1.0 / 60.0);
    for _ in 0..300 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, max) = scroll_x_of(&rt, "hscroll");
        if (off - max).abs() <= 1e-3 && !animating {
            break;
        }
    }
    let (off, max) = scroll_x_of(&rt, "hscroll");
    assert!(max > 500.0 && (off - max).abs() <= 1e-3, "RTL scrolled left to max: {off}/{max}");

    // Holding near the RIGHT edge scrolls back to 0.
    rt.pointer_move(292.0, 120.0);
    for _ in 0..300 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, _) = scroll_x_of(&rt, "hscroll");
        if off <= 1e-3 && !animating {
            break;
        }
    }
    let (off, _) = scroll_x_of(&rt, "hscroll");
    assert!(off <= 1e-3, "RTL scrolled right back to 0: {off}");
}

#[test]
fn resting_at_end_resumes_when_viewport_grows() {
    let _guard = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        ListState { rows: 10, ..Default::default() },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    start_payload_drag(&mut rt, 180.0, 232.0);
    for _ in 0..120 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, max) = scroll_y(&rt, "scroll");
        if (off - max).abs() <= 1e-3 && !animating {
            break;
        }
    }
    let (first_off, first_max) = scroll_y(&rt, "scroll");
    assert!((first_off - first_max).abs() <= 1e-3);
    assert_eq!(rt.wake_deadline(), None);

    // Append more rows while the drag pointer stays held at the bottom edge -> auto-scroll resumes.
    rt.update(|s, _| s.rows = 30);
    for _ in 0..300 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, max) = scroll_y(&rt, "scroll");
        if (off - max).abs() <= 1e-3 && !animating {
            break;
        }
    }
    let (second_off, second_max) = scroll_y(&rt, "scroll");
    assert!(second_max > first_max + 500.0);
    assert!((second_off - second_max).abs() <= 1e-3, "resumed and reached new max: {second_off}/{second_max}");
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("r29"));
}

#[test]
fn drag_edge_scroll_by_ignores_zero_or_non_finite_delta_and_clamps_bad_bounds() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_xy()
            .child(el().size(800.0, 800.0).min_w(800.0).min_h(800.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id = rt.tree.iter_nodes().find(|n| n.named("vp")).expect("vp").id;
    let st = rt.scroll.scrolls.get_mut(&id).expect("state");
    st.offset = 50.0;
    st.x.offset = 30.0;

    for ignored in [0.0, -0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        rt.core_mut().drag_edge_scroll_by(id, false, ignored);
        rt.core_mut().drag_edge_scroll_by(id, true, ignored);
    }
    assert_eq!((scroll_y(&rt, "vp").0, scroll_x_of(&rt, "vp").0), (50.0, 30.0));

    let st = rt.scroll.scrolls.get_mut(&id).expect("state");
    st.offset = f64::NAN;
    st.x.offset = f64::NEG_INFINITY;
    rt.core_mut().drag_edge_scroll_by(id, false, 15.0);
    rt.core_mut().drag_edge_scroll_by(id, true, 12.0);
    assert_eq!((scroll_y(&rt, "vp").0, scroll_x_of(&rt, "vp").0), (15.0, 12.0));

    for bad_max in [-1.0, f64::NAN, f64::INFINITY] {
        let st = rt.scroll.scrolls.get_mut(&id).expect("state");
        st.max = bad_max;
        st.x.max = bad_max;
        st.offset = f64::NAN;
        st.x.offset = f64::INFINITY;
        rt.core_mut().drag_edge_scroll_by(id, false, 10.0);
        rt.core_mut().drag_edge_scroll_by(id, true, 10.0);
        assert_eq!((scroll_y(&rt, "vp").0, scroll_x_of(&rt, "vp").0), (0.0, 0.0));
    }
}

#[test]
fn payload_drag_hover_updates_on_wheel_and_programmatic_scroll_with_still_pointer() {
    let _guard = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        ListState {
            rows: 40,
            config: Some(DragAutoScroll::disabled()),
            ..Default::default()
        },
        list_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Rows are 40 pt tall; y = 100 sits at the center of r2 (80..120).
    start_payload_drag(&mut rt, 180.0, 100.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("r2"));

    // Wheel-scroll 120 pt down without moving the pointer -> r5 (200..240).
    rt.wheel(180.0, 100.0, -120.0);
    settle(&mut rt);
    let off = scroll_y(&rt, "scroll").0;
    assert!((off - 120.0).abs() <= 1e-3, "expected scroll offset 120, got {off}");
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("r5"));
    assert!(rt.state.hovered.contains(&(2, PayloadHoverPhase::Leave)));
    assert_eq!(rt.state.hovered.last(), Some(&(5, PayloadHoverPhase::Enter)));
    let after_wheel_len = rt.state.hovered.len();
    assert!(!rt.frame(1.0 / 60.0), "should settle idle once wheel scroll finishes");
    assert_eq!(rt.state.hovered.len(), after_wheel_len);

    // Programmatic scroll to 240 pt with the pointer still -> r8 (320..360).
    rt.update(|_, tx| tx.scroll_to_y("scroll", 240.0));
    settle(&mut rt);
    let off = scroll_y(&rt, "scroll").0;
    assert!((off - 240.0).abs() <= 1e-3, "expected scroll offset 240, got {off}");
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("r8"));
    assert!(rt.state.hovered.contains(&(5, PayloadHoverPhase::Leave)));
    assert_eq!(rt.state.hovered.last(), Some(&(8, PayloadHoverPhase::Enter)));
    assert!(!rt.frame(1.0 / 60.0), "should settle idle once programmatic scroll finishes");

    // Dropping without moving lands on the same row that is hovered.
    rt.pointer_up(180.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dropped, Some(8));
    assert_eq!(rt.state.ended, Some(PayloadDragOutcome::Dropped));
}

#[derive(Default)]
struct FileListState {
    config: Option<DragAutoScroll>,
    single_zone: bool,
    hovered: Vec<(usize, bool)>,
    dropped: Option<usize>,
}

fn file_list_view(s: &FileListState, _: &mut Cx<FileListState>) -> El {
    let body = if s.single_zone {
        el().key("zone").size(220.0, 1200.0).on_drop_files(|s: &mut FileListState, _, _| s.dropped = Some(0))
    } else {
        col().key("list").w_full().children((0..20).map(|i| {
            el().key(format!("r{i}"))
                .w_full()
                .h(40.0)
                .on_drop_hover(move |s: &mut FileListState, over, _| s.hovered.push((i, over)))
                .on_drop_files(move |s: &mut FileListState, _, _| s.dropped = Some(i))
        }))
    };
    let mut vp = col().key("scroll").size(220.0, 240.0).scroll(ScrollSpec { stick_bottom: false });
    if let Some(cfg) = s.config {
        vp = vp.scroll_drag_auto_scroll(cfg);
    }
    vp.child(body)
}

#[test]
fn external_file_drag_auto_scrolls_edges_and_refreshes_hover() {
    let file = || vec![std::path::PathBuf::from("a.txt")];
    let mut rt = Runtime::new(FileListState::default(), file_list_view, (220.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    // No prior pointer_move: OS file drags arrive without regular pointer coordinates.
    rt.drag_files(file(), Some((100.0, 230.0)));
    assert!(rt.core().drag_edge_scroll_active());
    assert!(!rt.core().has_app_drag_pending());
    // A stray OS CursorLeft during an external drag must not stop edge auto-scroll.
    rt.pointer_leave();
    assert!(rt.core().drag_edge_scroll_active());

    let (mut prev, mut reached_end, mut hovers) = (0.0, false, Vec::new());
    for _ in 0..240 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, max) = scroll_y(&rt, "scroll");
        assert!(off >= prev - 1e-6 && off <= max + 1e-6, "monotone & clamped: {off} / {max}");
        if let Some(h) = rt.drop_hovered() && hovers.last() != Some(&h) {
            hovers.push(h);
        }
        prev = off;
        if (off - max).abs() <= 1e-3 {
            if !animating { reached_end = true; break; }
        } else {
            assert!(animating || rt.wake_deadline().is_some(), "must keep waking while scrolling");
        }
    }
    assert!(reached_end, "should scroll to bottom and settle idle");
    assert!(hovers.len() >= 5, "drop hover should track scrolled rows: {hovers:?}");
    assert_eq!(rt.drop_hovered().as_deref(), Some("r19"));
    assert_eq!(rt.state.hovered.last(), Some(&(19, true)));
    assert_eq!(rt.wake_deadline(), None, "no idle wake once resting at scroll limit");

    // Moving to the top edge scrolls back up; moving to center stops cleanly.
    assert!(rt.drag_files_to(Some((100.0, 10.0))));
    for _ in 0..10 { rt.frame(1.0 / 60.0); }
    let mid = scroll_y(&rt, "scroll").0;
    assert!(mid < prev - 10.0, "expected upward scroll from {prev}, got {mid}");
    let _ = rt.drag_files_to(Some((100.0, 120.0)));
    assert!(!rt.core().drag_edge_scroll_active());
    settle(&mut rt);
    assert!((scroll_y(&rt, "scroll").0 - mid).abs() <= 1e-3);

    // Dropping while auto-scrolling stops edge scroll and lands on the hovered row.
    assert!(rt.drag_files_to(Some((100.0, 230.0))));
    for _ in 0..240 {
        let animating = rt.frame(1.0 / 60.0);
        let (off, max) = scroll_y(&rt, "scroll");
        if (off - max).abs() <= 1e-3 && !animating { break; }
    }
    rt.drop_files(file(), Some((100.0, 230.0)));
    assert!(!rt.core().drag_edge_scroll_active());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dropped, Some(19));
}

#[test]
fn external_file_drag_edge_scroll_wakes_same_target_stops_on_leave_and_respects_disabled() {
    let file = || vec![std::path::PathBuf::from("a.txt")];
    let mut rt = Runtime::new(FileListState { single_zone: true, ..Default::default() }, file_list_view, (220.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.drag_files(file(), Some((100.0, 120.0)));
    settle(&mut rt);
    assert!(!rt.core().drag_edge_scroll_active());

    // Entering the edge band inside one target with no on_drop_move still returns true to wake.
    assert!(rt.drag_files_to(Some((100.0, 230.0))));
    assert!(!rt.drag_files_to(Some((100.0, 230.0))), "stationary sample while running needs no extra wake");
    for _ in 0..6 { rt.frame(1.0 / 60.0); }
    assert!(scroll_y(&rt, "scroll").0 > 0.0);

    // Coordinate-less update and leave both stop edge auto-scroll.
    let _ = rt.drag_files_to(None);
    assert!(!rt.core().drag_edge_scroll_active());
    assert!(rt.drag_files_to(Some((100.0, 230.0))));
    rt.drag_files_leave();
    assert!(!rt.core().drag_edge_scroll_active());

    // DragAutoScroll::disabled() opts a viewport out for external drags too.
    let mut off_rt = Runtime::new(FileListState { config: Some(DragAutoScroll::disabled()), ..Default::default() }, file_list_view, (220.0, 240.0), Env::new(true, 1.0));
    settle(&mut off_rt);
    off_rt.drag_files(file(), Some((100.0, 230.0)));
    for _ in 0..10 { off_rt.frame(1.0 / 60.0); }
    assert!(!off_rt.core().drag_edge_scroll_active());
    assert_eq!(scroll_y(&off_rt, "scroll").0, 0.0);
}

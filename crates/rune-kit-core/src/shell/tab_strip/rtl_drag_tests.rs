use std::time::Duration;

use rune::{Direction, El, Env, Runtime, col, el};

use super::*;

const DT: f64 = 1.0 / 60.0;

fn elem_of<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key {key:?}"))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    elem_of(rt, key).rect
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(DT);
}

#[test]
fn rtl_horizontal_tab_reorder_and_neighbor_shift_directions() {
    struct RtlTabApp {
        tabs: Vec<String>,
        drag: TabDragState,
        reorders: Vec<TabReorder>,
    }

    fn view(s: &RtlTabApp, _: &mut rune::Cx<RtlTabApp>) -> El {
        let k = Kit::neutral(true);
        let items = s.tabs.iter().map(|id| TabItem::new(id.as_str(), format!("Tab {id}")));
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs(items)
            .active(Some("a"))
            .viewport_width(Some(312.0))
            .drag_state(&s.drag, |s: &mut RtlTabApp| &mut s.drag)
            .on_reorder(|s: &mut RtlTabApp, r, _| {
                let moved = s.tabs.remove(r.from);
                s.tabs.insert(r.to, moved);
                s.reorders.push(r);
            });
        col().size(400.0, 120.0).dir(Direction::Rtl).child(strip.build(&k))
    }

    let app = RtlTabApp {
        tabs: vec!["a".into(), "b".into(), "c".into()],
        drag: TabDragState::new(),
        reorders: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (400.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);

    let ra = rect_of(&rt, "t-a");
    let rb = rect_of(&rt, "t-b");
    let rc = rect_of(&rt, "t-c");
    assert!(ra[0] > rb[0] && rb[0] > rc[0], "RTL horizontal tabs lay out right-to-left: a={ra:?} b={rb:?} c={rc:?}");

    // Drag tab 0 ("a", rightmost) physically left past tab 1 ("b").
    let (ax, ay) = (ra[0] + ra[2] * 0.5, ra[1] + ra[3] * 0.5);
    let bx = rb[0] + rb[2] * 0.5;
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    rt.pointer_move(bx, ay);
    rt.frame(DT);

    assert!(rt.state.drag.tab_shift(0, None, false)[0] < 0.0, "dragged RTL tab shifts physically left");
    assert!(rt.state.drag.tab_shift(1, None, false)[0] > 0.0, "passed RTL neighbor steps physically right");
    assert_eq!(rt.state.drag.tab_shift(2, None, false), [0.0; 2], "unpassed RTL tab stays put");

    rt.pointer_up(bx, ay);
    settle(&mut rt);
    assert_eq!(rt.state.tabs, ["b", "a", "c"]);
    assert_eq!(rt.state.reorders, [TabReorder { id: "a".into(), from: 0, to: 1 }]);

    // Drag tab 2 ("c", leftmost) physically right past tab 1 ("a").
    let ra2 = rect_of(&rt, "t-a");
    let rc2 = rect_of(&rt, "t-c");
    let cx = rc2[0] + rc2[2] * 0.5;
    let ax2 = ra2[0] + ra2[2] * 0.5;
    rt.pointer_move(cx, ay);
    rt.pointer_down(cx, ay);
    rt.frame(DT);
    rt.pointer_move(ax2, ay);
    rt.frame(DT);

    assert!(rt.state.drag.tab_shift(2, None, false)[0] > 0.0, "dragged RTL trailing tab shifts physically right");
    assert!(rt.state.drag.tab_shift(1, None, false)[0] < 0.0, "passed RTL leading neighbor steps physically left");

    rt.pointer_up(ax2, ay);
    settle(&mut rt);
    assert_eq!(rt.state.tabs, ["b", "c", "a"]);
    assert_eq!(rt.state.reorders.last(), Some(&TabReorder { id: "c".into(), from: 2, to: 1 }));
}

#[test]
fn rtl_horizontal_group_reorder_shifts_and_layered_ghost_direction() {
    struct RtlGroupApp {
        root_rtl: bool,
        tabs: Vec<String>,
        alpha_range: std::ops::Range<usize>,
        drag: TabDragState,
        group_reorders: Vec<TabGroupReorder>,
    }

    fn view(s: &RtlGroupApp, _: &mut rune::Cx<RtlGroupApp>) -> El {
        let k = Kit::neutral(true);
        let tabs = s.tabs.iter().map(|id| TabItem::new(id.as_str(), format!("Tab {id}")));
        let chip = el().key("chip-alpha").size(60.0, 24.0);
        let group = TabGroup::new("alpha", s.alpha_range.clone(), chip, 60.0);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs(tabs)
            .groups([group])
            .viewport_width(Some(500.0))
            .drag_state(&s.drag, |s: &mut RtlGroupApp| &mut s.drag)
            .tear_out(Some(TearOutSpec::default()))
            .on_group_reorder(|s: &mut RtlGroupApp, r, _| {
                let len = r.from.len();
                let moved: Vec<String> = s.tabs.drain(r.from.clone()).collect();
                s.tabs.splice(r.to..r.to, moved);
                s.alpha_range = r.to..(r.to + len);
                s.group_reorders.push(r);
            });
        let mut layer = Vec::new();
        let built = strip.build_layered(&k, &mut layer);
        if s.root_rtl {
            col().size(560.0, 200.0).dir(Direction::Rtl).child(built).children(layer)
        } else {
            col().size(560.0, 200.0).child(col().w_full().dir(Direction::Rtl).child(built)).children(layer)
        }
    }

    for root_rtl in [false, true] {
        let app = RtlGroupApp {
            root_rtl,
            tabs: vec!["t0".into(), "t1".into(), "t2".into()],
            alpha_range: 0..2,
            drag: TabDragState::new(),
            group_reorders: Vec::new(),
        };
        let mut rt = Runtime::new(app, view, (560.0, 200.0), Env::new(true, 1.0));
        settle(&mut rt);

        let gh = rect_of(&rt, "g-alpha");
        let t0 = rect_of(&rt, "t-t0");
        let t2 = rect_of(&rt, "t-t2");
        assert!(gh[0] > t0[0] && t0[0] > t2[0], "root_rtl={root_rtl}: RTL group header sits right of members and t2");

        let (hx, hy) = (gh[0] + gh[2] * 0.5, gh[1] + gh[3] * 0.5);
        let target_x = hx - (t2[2] + 6.0);
        rt.pointer_move(hx, hy);
        rt.pointer_down(hx, hy);
        rt.frame(DT);
        rt.pointer_move(target_x, hy);
        rt.frame(DT);

        assert!(rt.state.drag.header_shift(0, 0, false)[0] < 0.0, "root_rtl={root_rtl}: dragged RTL group shifts left");
        assert!(rt.state.drag.tab_shift(2, Some(1), false)[0] > 0.0, "root_rtl={root_rtl}: passed tab steps right");

        // Tear out downward and verify layered ghost lays out RTL with header aligned to pointer.
        rt.pointer_move(target_x, hy + 64.0);
        rt.frame(DT);
        rt.frame(DT);
        assert_eq!(rt.state.drag.torn_out_group(), Some("alpha"));
        let ghost_chip = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("chip-alpha") && e.path.contains("/strip-list-ghost/"))
            .expect("ghost header chip mounted")
            .rect;
        let ghost_m0 = rect_of(&rt, "gm-t0");
        assert!(
            ghost_chip[0] > ghost_m0[0],
            "root_rtl={root_rtl}: RTL layered group ghost must place header right of member tab: chip={ghost_chip:?} m0={ghost_m0:?}"
        );
        let ghost_chip_cx = ghost_chip[0] + ghost_chip[2] * 0.5;
        assert!(
            (ghost_chip_cx - target_x).abs() < 12.0,
            "root_rtl={root_rtl}: RTL layered group ghost header must stay aligned to pointer x={target_x}: chip={ghost_chip:?}"
        );

        // Dock back and release to complete the group reorder past t2.
        rt.pointer_move(target_x, hy);
        rt.frame(DT);
        rt.pointer_up(target_x, hy);
        settle(&mut rt);
        assert_eq!(rt.state.tabs, ["t2", "t0", "t1"]);
        assert_eq!(rt.state.group_reorders.len(), 1);
        assert_eq!(rt.state.group_reorders[0].to, 1);
    }
}

#[test]
fn rtl_horizontal_off_center_right_edge_grab_drop_onto_and_incoming_resolution() {
    struct RtlDropApp {
        drag: TabDragState,
        drops_onto: Vec<TabDropOnto>,
    }

    fn view(s: &RtlDropApp, _: &mut rune::Cx<RtlDropApp>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs([
                TabItem::new("a", "Alpha"),
                TabItem::new("b", "Beta"),
                TabItem::new("c", "Gamma"),
            ])
            .active(Some("a"))
            .viewport_width(Some(312.0))
            .allow_drop_onto(true)
            .drop_onto_dwell(Duration::ZERO)
            .drag_state(&s.drag, |s: &mut RtlDropApp| &mut s.drag)
            .on_drop_onto(|s: &mut RtlDropApp, onto| s.drops_onto.push(onto));
        col().size(400.0, 120.0).dir(Direction::Rtl).child(strip.build(&k))
    }

    let mut rt = Runtime::new(
        RtlDropApp { drag: TabDragState::new(), drops_onto: Vec::new() },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let ra = rect_of(&rt, "t-a");
    let rb = rect_of(&rt, "t-b");
    let rc = rect_of(&rt, "t-c");
    let ay = ra[1] + ra[3] * 0.5;

    // Grab near tab A's physical right (RTL leading) edge and move pointer to tab B's center.
    let right_grab_x = ra[0] + ra[2] - 8.0;
    let b_mid_x = rb[0] + rb[2] * 0.5;
    rt.pointer_move(right_grab_x, ay);
    rt.pointer_down(right_grab_x, ay);
    rt.frame(DT);
    rt.pointer_move(b_mid_x, ay);
    rt.frame(DT);

    assert_eq!(
        rt.state.drag.drop_onto_target(),
        Some(1),
        "off-center right-edge RTL grab over tab B center must target tab B (1), not overshoot to C"
    );
    rt.pointer_up(b_mid_x, ay);
    settle(&mut rt);
    assert_eq!(
        rt.state.drops_onto,
        [TabDropOnto { id: "a".into(), index: 0, target_id: "b".into(), target_index: 1 }]
    );

    // Incoming drag: RTL leading 25% of tab B (physical right) opens slot 1.
    let lead_b = [rb[0] + rb[2] * 0.85, ay];
    rt.update(move |s, _| s.drag.set_incoming(Some(lead_b)));
    rt.frame(DT);
    assert_eq!(rt.state.drag.incoming_slot(), Some(1), "RTL leading edge of tab B opens slot 1");
    assert_eq!(rt.state.drag.incoming_target(), None);

    // Incoming drag: middle 50% of tab B latches incoming_target(1).
    let mid_b = [b_mid_x, ay];
    rt.update(move |s, _| s.drag.set_incoming(Some(mid_b)));
    rt.frame(DT);
    assert_eq!(rt.state.drag.incoming_target(), Some(1), "RTL middle band of tab B latches target 1");
    assert_eq!(rt.state.drag.incoming_slot(), None);

    // Incoming drag: RTL trailing 25% of tab C (physical left) opens trailing slot 3.
    let trail_c = [rc[0] + rc[2] * 0.15, ay];
    rt.update(move |s, _| s.drag.set_incoming(Some(trail_c)));
    rt.frame(DT);
    assert_eq!(rt.state.drag.incoming_target(), None);
    assert_eq!(rt.state.drag.incoming_slot(), Some(3), "RTL trailing edge of tab C opens slot 3");
}

#[test]
fn rtl_horizontal_drag_auto_scrolls_at_left_and_right_edges() {
    struct RtlScrollApp {
        drag: TabDragState,
    }

    fn view(s: &RtlScrollApp, _: &mut rune::Cx<RtlScrollApp>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..12).map(|i| TabItem::new(format!("tab{i}"), format!("Tab {i:02}")));
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs(tabs)
            .active(Some("tab0"))
            .overflow(TabOverflow::Scroll { fade_width: 12.0 })
            .overflow_chevrons(false)
            .viewport_width(Some(280.0))
            .drag_state(&s.drag, |s: &mut RtlScrollApp| &mut s.drag)
            .on_reorder(|_, _, _| {});
        col().size(280.0, 80.0).dir(Direction::Rtl).child(strip.build(&k))
    }

    let mut rt = Runtime::new(RtlScrollApp { drag: TabDragState::new() }, view, (280.0, 80.0), Env::new(true, 1.0));
    settle(&mut rt);

    let vp = rect_of(&rt, "strip-scroll");
    let t0 = rect_of(&rt, "t-tab0");
    let list_x0 = rect_of(&rt, "strip-list")[0];
    let (ax, ay) = (t0[0] + t0[2] * 0.5, t0[1] + t0[3] * 0.5);

    // Start reorder drag on tab 0, then hold at physical left 5% edge (RTL trailing end).
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    rt.pointer_move(ax - 20.0, ay);
    rt.frame(DT);
    assert!(rt.state.drag.reordering());

    rt.pointer_move(vp[0] + 2.0, ay);
    for _ in 0..15 {
        rt.frame(0.02);
    }
    let list_x_after_left = rect_of(&rt, "strip-list")[0];
    assert!(
        list_x_after_left > list_x0 + 20.0,
        "holding dragged tab at physical left edge in RTL must scroll toward trailing tabs: before={list_x0} after={list_x_after_left}"
    );

    // Move to physical right 5% edge (RTL leading end) and verify scroll returns toward 0.
    rt.pointer_move(vp[0] + vp[2] - 2.0, ay);
    for _ in 0..15 {
        rt.frame(0.02);
    }
    let list_x_after_right = rect_of(&rt, "strip-list")[0];
    assert!(
        list_x_after_right < list_x_after_left - 20.0,
        "holding dragged tab at physical right edge in RTL must scroll back toward leading tabs: mid={list_x_after_left} after={list_x_after_right}"
    );
    rt.pointer_up(vp[0] + vp[2] - 2.0, ay);
    settle(&mut rt);
}

use std::ops::Range;

use rune::{Color, Key, KeyEvent, Mods, col, el};

use super::*;

#[derive(Clone, Debug)]
struct GroupModel {
    id: String,
    range: Range<usize>,
    collapsed: bool,
    color: Option<Color>,
    explicit_ids: Option<Vec<String>>,
}

struct GroupApp {
    orientation: TabOrientation,
    tabs: Vec<String>,
    groups: Vec<GroupModel>,
    drag: TabDragState,
    tear: Option<TearOutSpec>,
    layered: bool,
    hand_off_on_tear: bool,
    tab_reorders: Vec<TabReorder>,
    group_presses: Vec<String>,
    group_reorders: Vec<TabGroupReorder>,
    group_tear_outs: Vec<TabGroupTearOut>,
    group_tear_moves: Vec<TabGroupTearMove>,
    apply_reorders: bool,
}

impl Default for GroupApp {
    fn default() -> Self {
        Self {
            orientation: TabOrientation::Horizontal,
            tabs: vec!["t0".into(), "t1".into(), "t2".into(), "t3".into(), "t4".into()],
            groups: vec![
                GroupModel { id: "alpha".into(), range: 0..2, collapsed: false, color: Some(Color::p3(0.2, 0.5, 0.9)), explicit_ids: None },
                GroupModel { id: "beta".into(), range: 3..5, collapsed: false, color: None, explicit_ids: None },
            ],
            drag: TabDragState::new(),
            tear: Some(TearOutSpec::default()),
            layered: false,
            hand_off_on_tear: false,
            tab_reorders: Vec::new(),
            group_presses: Vec::new(),
            group_reorders: Vec::new(),
            group_tear_outs: Vec::new(),
            group_tear_moves: Vec::new(),
            apply_reorders: true,
        }
    }
}

fn apply_group_reorder(s: &mut GroupApp, r: &TabGroupReorder) {
    let len = r.from.len();
    let moved_tabs: Vec<String> = s.tabs.drain(r.from.clone()).collect();
    s.tabs.splice(r.to..r.to, moved_tabs);
    let mut moved_group = s.groups.remove(r.from_group);
    // Adjust surviving groups' ranges after draining `from` and inserting at `to`.
    for g in &mut s.groups {
        if g.range.start >= r.from.end {
            g.range.start -= len;
            g.range.end -= len;
        }
        if g.range.start >= r.to {
            g.range.start += len;
            g.range.end += len;
        }
    }
    moved_group.range = r.to..(r.to + len);
    s.groups.insert(r.to_group, moved_group);
}

fn group_view(s: &GroupApp, _: &mut rune::Cx<GroupApp>) -> El {
    let k = Kit::neutral(true);
    let vertical = s.orientation == TabOrientation::Vertical;
    let tabs = s.tabs.iter().map(|id| TabItem::new(id.as_str(), format!("Tab {id}")));
    let header_len = if vertical { 24.0 } else { 60.0 };
    let groups = s.groups.iter().map(|g| {
        let chip = if vertical {
            el().key(format!("chip-{}", g.id)).w_full().h(header_len)
        } else {
            el().key(format!("chip-{}", g.id)).size(header_len, 24.0)
        };
        let mut tg = TabGroup::new(&g.id, g.range.clone(), chip, header_len).collapsed(g.collapsed);
        if let Some(c) = g.color {
            tg = tg.color(c);
        }
        if let Some(ids) = &g.explicit_ids {
            tg = tg.tab_ids(ids.iter().cloned());
        }
        tg
    });
    let strip = TabStrip::new("strip", s.orientation)
        .tabs(tabs)
        .groups(groups)
        .viewport_width(Some(600.0))
        .drag_state(&s.drag, |s: &mut GroupApp| &mut s.drag)
        .tear_out(s.tear)
        .on_reorder(|s: &mut GroupApp, r, _| {
            let t = s.tabs.remove(r.from);
            s.tabs.insert(r.to, t);
            s.tab_reorders.push(r);
        })
        .on_group_press(|s: &mut GroupApp, id, _| {
            s.group_presses.push(id.to_owned());
        })
        .on_group_reorder(|s: &mut GroupApp, r, _| {
            if s.apply_reorders {
                apply_group_reorder(s, &r);
            }
            s.group_reorders.push(r);
        })
        .on_group_tear_out(|s: &mut GroupApp, t, _| {
            s.group_tear_outs.push(t);
        })
        .on_group_tear_move(|s: &mut GroupApp, m, _| {
            if m.torn && s.hand_off_on_tear {
                s.drag.hand_off();
            }
            s.group_tear_moves.push(m);
        });
    if s.layered {
        let mut layer = Vec::new();
        let built = strip.build_layered(&k, &mut layer);
        col().size(600.0, 400.0).child(built).children(layer)
    } else {
        col().size(600.0, 400.0).child(strip.build(&k))
    }
}

fn make_rt(app: GroupApp) -> rune::Runtime<GroupApp> {
    let mut rt = rune::Runtime::new(app, group_view, (600.0, 400.0), rune::Env::new(true, 1.0));
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

fn rect_of(rt: &rune::Runtime<GroupApp>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect
}

fn center(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

#[test]
fn dragging_expanded_group_reorders_past_ungrouped_tab_and_another_group_without_splitting() {
    for orientation in [TabOrientation::Horizontal, TabOrientation::Vertical] {
        let mut rt = make_rt(GroupApp { orientation, ..GroupApp::default() });
        let vertical = orientation == TabOrientation::Vertical;
        let axis = usize::from(vertical);

        // Layout: alpha[t0, t1], ungrouped t2, beta[t3, t4].
        let h_alpha = rect_of(&rt, "g-alpha");
        let r_t2 = rect_of(&rt, "t-t2");
        let r_t4 = rect_of(&rt, "t-t4");
        let (x, y) = center(h_alpha);

        // 1. Drag alpha past ungrouped tab t2 (but not past beta): lands between t2 and beta.
        let step_past_t2 = (r_t2[2 + axis] + 6.0) * 0.75;
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        let mid = if vertical { (x, y + step_past_t2) } else { (x + step_past_t2, y) };
        rt.pointer_move(mid.0, mid.1);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.drag.dragging_group(), Some("alpha"), "{orientation:?}: dragging_group active");
        assert!(
            matches!(rt.state.drag.group_phase(), TabGroupDragPhase::Dragging(TabGroupDragMode::Reorder { ref id, to: 1, .. }) if id == "alpha"),
            "{orientation:?}: expected Reorder to 1, got {:?}",
            rt.state.drag.group_phase()
        );
        // Existing single-tab phase stays Idle during a group drag (source-compatible).
        assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle);
        assert_eq!(rt.state.drag.dragging(), None);
        // Header and both member tabs glide together by the same delta while t2 steps aside.
        let h_now = rt.presented("g-alpha").expect("g-alpha presented").0;
        let t0_now = rt.presented("t-t0").expect("t-t0 presented").0;
        let t1_now = rt.presented("t-t1").expect("t-t1 presented").0;
        let d_h = h_now[axis] - h_alpha[axis];
        assert!(d_h > 10.0, "{orientation:?}: group header moved along strip ({d_h})");
        assert!((t0_now[axis] - (h_alpha[axis] + h_alpha[2 + axis] + if vertical { 1.5 } else { 6.0 }) - d_h).abs() < 2.0,
            "{orientation:?}: member t0 moves in lockstep with header");
        assert!(t1_now[axis] > t0_now[axis], "{orientation:?}: member t1 stays ordered after t0");

        rt.pointer_up(mid.0, mid.1);
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }

        assert_eq!(rt.state.group_reorders.len(), 1, "{orientation:?}");
        assert_eq!(
            rt.state.group_reorders[0],
            TabGroupReorder {
                id: "alpha".into(),
                from: 0..2,
                to: 1,
                from_group: 0,
                to_group: 0,
                tab_ids: vec!["t0".into(), "t1".into()],
            },
            "{orientation:?}: moving alpha past ungrouped t2"
        );
        assert_eq!(rt.state.tabs, ["t2", "t0", "t1", "t3", "t4"], "{orientation:?}");
        assert_eq!(rt.state.group_presses, Vec::<String>::new(), "dragging must not fire on_group_press");

        // 2. Now drag alpha all the way past beta[t3, t4]: beta moves as a whole unit, never split!
        let h_alpha2 = rect_of(&rt, "g-alpha");
        let (x2, y2) = center(h_alpha2);
        let far = (r_t4[axis] + r_t4[2 + axis] - h_alpha2[axis]) + 100.0;
        rt.pointer_move(x2, y2);
        rt.pointer_down(x2, y2);
        let end = if vertical { (x2, y2 + far) } else { (x2 + far, y2) };
        rt.pointer_move(end.0, end.1);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(end.0, end.1);
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }

        assert_eq!(rt.state.group_reorders.len(), 2, "{orientation:?}");
        assert_eq!(
            rt.state.group_reorders[1],
            TabGroupReorder {
                id: "alpha".into(),
                from: 1..3,
                to: 3,
                from_group: 0,
                to_group: 1,
                tab_ids: vec!["t0".into(), "t1".into()],
            },
            "{orientation:?}: moving alpha past beta keeps beta intact"
        );
        assert_eq!(rt.state.tabs, ["t2", "t3", "t4", "t0", "t1"], "{orientation:?}");
        assert_eq!(rt.state.groups[0].id, "beta");
        assert_eq!(rt.state.groups[0].range, 1..3);
        assert_eq!(rt.state.groups[1].id, "alpha");
        assert_eq!(rt.state.groups[1].range, 3..5);

        // 3. Drag alpha back to the very start (past beta AND t2).
        let h_alpha3 = rect_of(&rt, "g-alpha");
        let (x3, y3) = center(h_alpha3);
        rt.pointer_move(x3, y3);
        rt.pointer_down(x3, y3);
        let back = if vertical { (x3, y3 - 500.0) } else { (x3 - 500.0, y3) };
        rt.pointer_move(back.0, back.1);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(back.0, back.1);
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }

        assert_eq!(
            rt.state.group_reorders[2],
            TabGroupReorder {
                id: "alpha".into(),
                from: 3..5,
                to: 0,
                from_group: 1,
                to_group: 0,
                tab_ids: vec!["t0".into(), "t1".into()],
            },
            "{orientation:?}: dragging group left to start"
        );
        assert_eq!(rt.state.tabs, ["t0", "t1", "t2", "t3", "t4"], "{orientation:?}");
    }
}

#[test]
fn dragging_collapsed_group_hides_members_and_reorders_with_full_member_ids() {
    let mut app = GroupApp::default();
    app.groups[0].collapsed = true;
    let mut rt = make_rt(app);

    // Collapsed group alpha's member tabs t0, t1 are hidden, while header g-alpha and t2..t4 are present.
    let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
    assert!(keys.iter().any(|k| k == "g-alpha"), "collapsed header is rendered");
    assert!(!keys.iter().any(|k| k == "t-t0"), "collapsed member t0 is hidden");
    assert!(!keys.iter().any(|k| k == "t-t1"), "collapsed member t1 is hidden");
    assert!(keys.iter().any(|k| k == "t-t2"), "ungrouped t2 is visible");
    assert!(keys.iter().any(|k| k == "t-t3"), "expanded beta member t3 is visible");

    // Drag collapsed alpha all the way past t2 and expanded beta.
    let (x, y) = center(rect_of(&rt, "g-alpha"));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 500.0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x + 500.0, y);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }

    assert_eq!(
        rt.state.group_reorders,
        [TabGroupReorder {
            id: "alpha".into(),
            from: 0..2,
            to: 3,
            from_group: 0,
            to_group: 1,
            tab_ids: vec!["t0".into(), "t1".into()],
        }]
    );
    assert_eq!(rt.state.tabs, ["t2", "t3", "t4", "t0", "t1"]);
}

#[test]
fn adjacent_empty_collapsed_groups_with_explicit_tab_ids_swap_and_tear_out() {
    let app = GroupApp {
        tabs: vec!["solo".into()],
        groups: vec![
            GroupModel {
                id: "sess-a".into(),
                range: 0..0,
                collapsed: true,
                color: None,
                explicit_ids: Some(vec!["a1".into(), "a2".into()]),
            },
            GroupModel {
                id: "sess-b".into(),
                range: 0..0,
                collapsed: true,
                color: None,
                explicit_ids: Some(vec!["b1".into()]),
            },
        ],
        ..GroupApp::default()
    };
    let mut rt = make_rt(app);

    // Drag sess-a right past sess-b (header width 60 + gap 6 = 66, half = 33; move 50pt).
    let (x, y) = center(rect_of(&rt, "g-sess-a"));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 50.0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x + 50.0, y);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }

    assert_eq!(
        rt.state.group_reorders,
        [TabGroupReorder {
            id: "sess-a".into(),
            from: 0..0,
            to: 0,
            from_group: 0,
            to_group: 1,
            tab_ids: vec!["a1".into(), "a2".into()],
        }]
    );
    assert_eq!(rt.state.groups[0].id, "sess-b");
    assert_eq!(rt.state.groups[1].id, "sess-a");

    // Tear out sess-b downward: fires TabGroupTearOut with explicit tab_ids ["b1"].
    let (bx, by) = center(rect_of(&rt, "g-sess-b"));
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_move(bx, by + 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.torn_out_group(), Some("sess-b"));
    rt.pointer_up(bx, by + 60.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.group_tear_outs.len(), 1);
    assert_eq!(rt.state.group_tear_outs[0].id, "sess-b");
    assert_eq!(rt.state.group_tear_outs[0].tab_ids, ["b1"]);
    assert_eq!(rt.state.group_tear_outs[0].window_point, Some([bx, by + 60.0]));
}

#[test]
fn group_tear_out_threshold_move_reattach_and_release_payload() {
    let mut rt = make_rt(GroupApp { layered: true, ..GroupApp::default() });
    let (x, y) = center(rect_of(&rt, "g-alpha"));

    rt.pointer_move(x, y);
    rt.pointer_down(x, y);

    // Below detach_distance (36pt): not torn out yet.
    rt.pointer_move(x, y + 20.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.drag.torn_out());
    assert_eq!(rt.state.drag.torn_out_group(), None);
    assert!(rt.state.group_tear_moves.is_empty());

    // Past detach_distance (36pt): torn out, layered ghost mounted, tear_move reports torn=true.
    rt.pointer_move(x + 15.0, y + 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag.torn_out());
    assert_eq!(rt.state.drag.torn_out_group(), Some("alpha"));
    assert_eq!(rt.state.group_tear_moves.len(), 1);
    let mv = &rt.state.group_tear_moves[0];
    assert_eq!(mv.id, "alpha");
    assert_eq!(mv.range, 0..2);
    assert_eq!(mv.tab_ids, ["t0", "t1"]);
    assert!(mv.torn);
    assert_eq!(mv.window_point, [x + 15.0, y + 60.0]);
    assert!(rt.elements().into_iter().any(|e| e.key.as_deref() == Some("strip-list-ghost")), "layered ghost mounted");

    // Drag back within reattach_distance (24pt): docks cleanly and emits torn=false.
    rt.pointer_move(x + 10.0, y + 10.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.drag.torn_out());
    assert_eq!(rt.state.drag.torn_out_group(), None);
    assert_eq!(rt.state.group_tear_moves.len(), 2);
    assert!(!rt.state.group_tear_moves[1].torn);

    // Drag out again past 36pt and release: fires on_group_tear_out with full payload.
    rt.pointer_move(x + 25.0, y + 70.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drag.torn_out());
    rt.pointer_up(x + 25.0, y + 70.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.drag.group_phase(), TabGroupDragPhase::Idle);
    assert_eq!(rt.state.group_tear_outs.len(), 1);
    let out = &rt.state.group_tear_outs[0];
    assert_eq!(out.id, "alpha");
    assert_eq!(out.range, 0..2);
    assert_eq!(out.tab_ids, ["t0", "t1"]);
    assert_eq!(out.offset, [25.0, 70.0]);
    assert_eq!(out.window_point, Some([x + 25.0, y + 70.0]));
    assert!(rt.state.group_reorders.is_empty());
}

#[test]
fn lone_group_respects_tear_out_spec_lone_and_hand_off_hides_ghost() {
    // Strip containing ONLY one group (no other tabs or groups).
    let lone_app = |lone: bool| GroupApp {
        tabs: vec!["t0".into(), "t1".into()],
        groups: vec![GroupModel { id: "only".into(), range: 0..2, collapsed: false, color: None, explicit_ids: None }],
        tear: Some(TearOutSpec { lone, ..TearOutSpec::default() }),
        layered: true,
        hand_off_on_tear: true,
        ..GroupApp::default()
    };

    let mut rt_no = make_rt(lone_app(false));
    let (x, y) = center(rect_of(&rt_no, "g-only"));
    rt_no.pointer_move(x, y);
    rt_no.pointer_down(x, y);
    rt_no.pointer_move(x, y + 80.0);
    rt_no.frame(1.0 / 60.0);
    assert!(!rt_no.state.drag.torn_out(), "lone group stays by default");
    assert!(rt_no.state.group_tear_moves.is_empty());

    let mut rt_yes = make_rt(lone_app(true));
    let (x, y) = center(rect_of(&rt_yes, "g-only"));
    rt_yes.pointer_move(x, y);
    rt_yes.pointer_down(x, y);
    rt_yes.pointer_move(x, y + 80.0);
    rt_yes.frame(1.0 / 60.0);
    assert!(rt_yes.state.drag.torn_out(), "TearOutSpec::lone lets the only group tear out");
    assert!(rt_yes.state.drag.handed_off(), "hand_off works for torn-out groups");
    assert!(
        !rt_yes.elements().into_iter().any(|e| e.key.as_deref() == Some("strip-list-ghost")),
        "hand_off suppresses the strip's layered ghost"
    );
}

#[test]
fn cancelling_group_drag_via_escape_or_drag_back_fires_nothing() {
    let mut rt = make_rt(GroupApp::default());
    let (x, y) = center(rect_of(&rt, "g-alpha"));

    // 1. Escape during group reorder cancels cleanly.
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 200.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.dragging_group(), Some("alpha"));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.group_phase(), TabGroupDragPhase::Idle);
    assert!(rt.state.group_reorders.is_empty());
    assert!(rt.state.group_tear_outs.is_empty());
    assert!(rt.state.group_presses.is_empty());
    rt.pointer_up(x + 200.0, y);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }

    // 2. Escape during group tear-out cancels cleanly.
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y + 80.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.torn_out_group(), Some("alpha"));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.group_phase(), TabGroupDragPhase::Idle);
    assert!(!rt.state.drag.torn_out());
    assert!(rt.state.group_tear_outs.is_empty());
    rt.pointer_up(x, y + 80.0);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }

    // 3. Dragging past a neighbour then dragging back to origin and releasing fires no reorder or press.
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 200.0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x + 2.0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x + 2.0, y);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.drag.group_phase(), TabGroupDragPhase::Idle);
    assert!(rt.state.group_reorders.is_empty());
    assert!(rt.state.group_presses.is_empty());

    // 4. Programmatic TabDragState::cancel() drops a group drag in flight.
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 120.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.dragging_group(), Some("alpha"));
    rt.update(|s, _| s.drag.cancel());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drag.group_phase(), TabGroupDragPhase::Idle);
    rt.pointer_up(x + 120.0, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.group_reorders.is_empty());
}

#[test]
fn group_header_click_single_tab_confinement_and_accent_color() {
    let mut rt = make_rt(GroupApp::default());

    // 1. Accent bar is rendered on alpha's expanded members (2 bars) and not on ungrouped/uncoloured tabs.
    let accents = rt.elements().into_iter().filter(|e| e.key.as_deref() == Some("group-accent")).count();
    assert_eq!(accents, 2, "alpha has 2 coloured member tabs");

    // 2. Plain click on group header fires on_group_press without starting a drag.
    let (gx, gy) = center(rect_of(&rt, "g-alpha"));
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_up(gx, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.group_presses, ["alpha"]);
    assert!(rt.state.group_reorders.is_empty());

    // 3. Single-tab reorder inside group alpha stays confined to alpha (0..2) and never crosses into t2.
    let (tx, ty) = center(rect_of(&rt, "t-t0"));
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx + 400.0, ty);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(tx + 400.0, ty);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.tab_reorders, [TabReorder { id: "t0".into(), from: 0, to: 1 }]);
    assert_eq!(rt.state.tabs, ["t1", "t0", "t2", "t3", "t4"]);

    // 4. Ungrouped tab t2 cannot drag into alpha or beta.
    let (ux, uy) = center(rect_of(&rt, "t-t2"));
    rt.pointer_move(ux, uy);
    rt.pointer_down(ux, uy);
    rt.pointer_move(ux + 200.0, uy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(ux + 200.0, uy);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.tab_reorders.len(), 1, "ungrouped tab t2 stayed between alpha and beta");
}

#[test]
fn tab_strip_scratch_reuses_bounds_reenters_and_releases_on_hooks() {
    group::clear_tab_strip_scratch();

    let kit = Kit::neutral(true);
    let build_strip = |tabs_n: usize, groups_n: usize| {
        let tabs = (0..tabs_n).map(|i| TabItem::new(format!("t{i}"), format!("Tab {i}")));
        let groups = (0..groups_n)
            .map(|i| TabGroup::new(format!("g{i}"), i..i + 1, el().key(format!("h{i}")), 24.0));
        TabStrip::<()>::new("scratch-strip", TabOrientation::Horizontal)
            .tabs(tabs)
            .groups(groups)
            .breaks([TabBreak::new("brk", 1, el().size(1.0, 16.0), 1.0)])
            .viewport_width(Some(600.0))
            .build(&kit)
    };
    let snapshot = || {
        group::with_tab_strip_scratch(|s| {
            assert!(
                s.broken.is_empty()
                    && s.room.is_empty()
                    && s.barriers.is_empty()
                    && s.at_child.is_empty()
                    && s.group_starts.is_empty()
                    && s.has_after.is_empty()
                    && s.ranges.is_empty()
                    && s.barrier.is_empty()
                    && s.group_unit.is_empty()
                    && s.group_prefix.is_empty()
            );
            (
                [
                    s.broken.capacity(),
                    s.room.capacity(),
                    s.barriers.capacity(),
                    s.at_child.capacity(),
                    s.group_starts.capacity(),
                    s.has_after.capacity(),
                    s.ranges.capacity(),
                    s.barrier.capacity(),
                    s.group_unit.capacity(),
                    s.group_prefix.capacity(),
                ],
                [
                    s.broken.as_ptr().addr(),
                    s.room.as_ptr().addr(),
                    s.barriers.as_ptr().addr(),
                    s.at_child.as_ptr().addr(),
                    s.group_starts.as_ptr().addr(),
                    s.has_after.as_ptr().addr(),
                    s.ranges.as_ptr().addr(),
                    s.barrier.as_ptr().addr(),
                    s.group_unit.as_ptr().addr(),
                    s.group_prefix.as_ptr().addr(),
                ],
            )
        })
    };

    // An oversized build shrinks every pooled buffer back to TAB_STRIP_SCRATCH_MAX_CAP.
    let big = group::TAB_STRIP_SCRATCH_MAX_CAP + 40;
    drop(build_strip(big, big));
    let (caps, ptrs) = snapshot();
    for cap in caps {
        assert!(
            cap > 0 && cap <= group::TAB_STRIP_SCRATCH_MAX_CAP,
            "cap={cap}"
        );
    }

    // A subsequent smaller build reuses the exact same pooled buffers without reallocating.
    drop(build_strip(6, 2));
    assert_eq!(
        snapshot(),
        (caps, ptrs),
        "small build must reuse pooled scratch buffers"
    );

    // Re-entering with_tab_strip_scratch or TabStrip::build falls back to a distinct local scratch.
    group::with_tab_strip_scratch(|outer| {
        outer.broken.push(true);
        let outer_addr = outer.broken.as_ptr().addr();
        group::with_tab_strip_scratch(|inner| {
            assert!(inner.broken.is_empty());
            inner.broken.push(false);
            assert_ne!(inner.broken.as_ptr().addr(), outer_addr);
        });
        drop(build_strip(4, 1));
        assert_eq!(outer.broken, [true]);
    });
    assert_eq!(snapshot(), (caps, ptrs));

    // Unwinding inside with_tab_strip_scratch still clears and shrinks buffers back to the cap.
    let unwound = std::panic::catch_unwind(|| {
        group::with_tab_strip_scratch(|s| {
            s.broken.resize(group::TAB_STRIP_SCRATCH_MAX_CAP + 32, true);
            panic!("unwind");
        });
    });
    assert!(unwound.is_err());
    let (after_unwind, _) = snapshot();
    assert!(after_unwind[0] <= group::TAB_STRIP_SCRATCH_MAX_CAP);

    let assert_released = |ctx: &str| {
        assert_eq!(snapshot().0, [0; 10], "{ctx}");
    };
    group::clear_tab_strip_scratch();
    assert_released("direct clear");

    // Resting one runtime with an active sibling fires the thread trim hook; resting the last
    // runtime fires the thread rest hook.
    let mut rt_a = rune::Runtime::new(
        (),
        |_: &(), _: &mut rune::Cx<()>| col(),
        (100.0, 100.0),
        rune::Env::new(true, 1.0),
    );
    let mut rt_b = rune::Runtime::new(
        (),
        |_: &(), _: &mut rune::Cx<()>| col(),
        (100.0, 100.0),
        rune::Env::new(true, 1.0),
    );
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    drop(build_strip(6, 2));
    assert!(snapshot().0.iter().all(|&c| c > 0));
    rt_b.rest();
    assert_released("thread trim hook");

    drop(build_strip(6, 2));
    assert!(snapshot().0.iter().all(|&c| c > 0));
    rt_a.rest();
    assert_released("thread rest hook");
}

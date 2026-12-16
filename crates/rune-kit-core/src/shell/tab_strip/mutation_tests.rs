use std::cell::{Cell, OnceCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use rune::{Drag, El, Env, Runtime, ScrollPos, Tx, col, el};

use super::auto_scroll::DropOntoSnapshot;
use super::drag::{
    GroupReorderRelease, GroupTearOutRelease, Lane, Release, SLOP, validate_group_reorder, validate_group_tear_out,
    validate_tab_reorder, validate_tab_tear_out,
};
use super::group::{GroupLane, StripUnit};
use super::*;

const DT: f64 = 1.0 / 60.0;

#[derive(Clone)]
struct Grp {
    id: &'static str,
    range: Range<usize>,
    collapsed: bool,
}

impl Grp {
    fn new(id: &'static str, range: Range<usize>) -> Self {
        Self { id, range, collapsed: false }
    }
}

struct StripApp {
    tabs: Vec<&'static str>,
    groups: Vec<Grp>,
    active: Option<&'static str>,
    viewport: f32,
    tear: Option<TearOutSpec>,
    drag: TabDragState,
    reorders: Vec<TabReorder>,
    tear_outs: Vec<TabTearOut>,
    group_reorders: Vec<TabGroupReorder>,
    group_tear_outs: Vec<TabGroupTearOut>,
    builds: Cell<u32>,
}

impl StripApp {
    fn new(tabs: Vec<&'static str>) -> Self {
        Self {
            tabs,
            groups: Vec::new(),
            active: None,
            viewport: 312.0,
            tear: Some(TearOutSpec::default()),
            drag: TabDragState::new(),
            reorders: Vec::new(),
            tear_outs: Vec::new(),
            group_reorders: Vec::new(),
            group_tear_outs: Vec::new(),
            builds: Cell::new(0),
        }
    }
}

fn strip_view(s: &StripApp, _: &mut rune::Cx<StripApp>) -> El {
    s.builds.set(s.builds.get() + 1);
    let k = Kit::neutral(true);
    let items = s.tabs.iter().map(|&id| TabItem::new(id, id));
    let groups = s.groups.iter().map(|g| {
        TabGroup::new(g.id, g.range.clone(), el().key(format!("chip-{}", g.id)).size(60.0, 24.0), 60.0)
            .collapsed(g.collapsed)
    });
    let strip = TabStrip::new("strip", TabOrientation::Horizontal)
        .tabs(items)
        .groups(groups)
        .active(s.active)
        .viewport_width(Some(s.viewport))
        .drag_state(&s.drag, |s: &mut StripApp| &mut s.drag)
        .tear_out(s.tear)
        .on_select(|_: &mut StripApp, _, _| {})
        .on_group_press(|_: &mut StripApp, _, _| {})
        .on_reorder(|s: &mut StripApp, r, _| s.reorders.push(r))
        .on_tear_out(|s: &mut StripApp, t, _| s.tear_outs.push(t))
        .on_tear_move(|_: &mut StripApp, _, _| {})
        .on_group_reorder(|s: &mut StripApp, r, _| s.group_reorders.push(r))
        .on_group_tear_out(|s: &mut StripApp, t, _| s.group_tear_outs.push(t))
        .on_group_tear_move(|_: &mut StripApp, _, _| {})
        .build(&k);
    col().size(640.0, 240.0).child(strip)
}

fn mount(app: StripApp) -> Runtime<StripApp> {
    let mut rt = Runtime::new(app, strip_view, (640.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(DT);
    rt
}

fn center_of<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect;
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn snap_of(ids: &[&str], groups: &[(&str, Range<usize>)], pinned_count: usize, tear_lone: bool) -> DropOntoSnapshot {
    let n = ids.len();
    DropOntoSnapshot {
        ids: ids.iter().map(|s| (*s).to_owned()).collect(),
        allow: vec![false; n],
        partitions: (0..n).map(|i| if i < pinned_count { (0, pinned_count) } else { (pinned_count, n) }).collect(),
        pinned: (0..n).map(|i| i < pinned_count).collect(),
        hidden: vec![false; n],
        groups: groups.iter().map(|(id, r)| ((*id).to_owned(), r.clone())).collect(),
        pinned_count,
        tear_lone,
    }
}

#[test]
fn tab_reorder_and_tear_out_survive_mid_drag_shrink_and_lone_collapse() {
    // 1. Mid-drag shrink clamps `to` into the live partition instead of emitting an out-of-bounds index.
    let mut rt = mount(StripApp::new(vec!["a", "b", "c"]));
    let (ax, ay) = center_of(&rt, "t-a");
    let (cx, _) = center_of(&rt, "t-c");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    rt.pointer_move(cx, ay);
    rt.frame(DT);
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, to: 2, .. })));
    rt.update(|s, _| s.tabs.retain(|&id| id != "c"));
    rt.frame(DT);
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, to: 1, .. })));
    rt.pointer_up(cx, ay);
    rt.frame(DT);
    assert_eq!(rt.state.reorders, [TabReorder { id: "a".into(), from: 0, to: 1 }]);

    // 2. Prepending shifts `live_from` onto `to` -> no-op reorder is suppressed.
    let mut rt = mount(StripApp::new(vec!["a", "b", "c"]));
    let (ax, ay) = center_of(&rt, "t-a");
    let (bx, _) = center_of(&rt, "t-b");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    rt.pointer_move(bx, ay);
    rt.frame(DT);
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, to: 1, .. })));
    rt.update(|s, _| s.tabs.insert(0, "x"));
    rt.frame(DT);
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 1, to: 1, .. })));
    rt.pointer_up(bx, ay);
    rt.frame(DT);
    assert!(rt.state.reorders.is_empty());

    // 3. Direct validator guards: `to == live_from`, partition crossing, missing/hidden, non-finite offset.
    let mut snap = snap_of(&["p0", "a", "b"], &[], 1, false);
    assert_eq!(validate_tab_reorder(&snap, "a", 1), None);
    assert_eq!(validate_tab_reorder(&snap, "a", 0), None);
    assert_eq!(validate_tab_reorder(&snap, "missing", 1), None);
    assert_eq!(validate_tab_reorder(&snap, "a", 2), Some(TabReorder { id: "a".into(), from: 1, to: 2 }));
    snap.hidden[1] = true;
    assert_eq!(validate_tab_reorder(&snap, "a", 2), None);
    assert_eq!(validate_tab_tear_out(&snap, "a", [0.0, 50.0], None, None), None);
    snap.hidden[1] = false;
    assert_eq!(validate_tab_tear_out(&snap, "a", [f32::NAN, 50.0], None, None), None);

    // 4. Mid-drag lone collapse suppresses tear-out when `lone: false`, allows it when `lone: true`,
    //    and remaps `index` when a sibling is prepended before release.
    for lone in [false, true] {
        let mut app = StripApp::new(vec!["a", "b"]);
        app.tear = Some(TearOutSpec { lone, ..TearOutSpec::default() });
        let mut rt = mount(app);
        let (ax, ay) = center_of(&rt, "t-a");
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.frame(DT);
        rt.pointer_move(ax, ay + 80.0);
        rt.frame(DT);
        assert!(rt.state.drag.torn_out());
        rt.update(|s, _| s.tabs.retain(|&id| id != "b"));
        rt.frame(DT);
        rt.pointer_up(ax, ay + 80.0);
        rt.frame(DT);
        assert_eq!(rt.state.tear_outs.len(), usize::from(lone), "lone={lone}");
        assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle);
    }

    let mut rt = mount(StripApp::new(vec!["a", "b"]));
    let (ax, ay) = center_of(&rt, "t-a");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    rt.pointer_move(ax, ay + 80.0);
    rt.frame(DT);
    rt.update(|s, _| s.tabs.insert(0, "x"));
    rt.frame(DT);
    rt.pointer_up(ax, ay + 80.0);
    rt.frame(DT);
    assert_eq!(rt.state.tear_outs.len(), 1);
    assert_eq!((rt.state.tear_outs[0].id.as_str(), rt.state.tear_outs[0].index), ("a", 1));
}

#[test]
fn unmounting_dragged_tab_or_group_mid_drag_clears_stuck_drag_state() {
    // 1. Removing the actively dragged tab resets `s.drag` to `Idle` and allows subsequent drags.
    let mut rt = mount(StripApp::new(vec!["a", "b", "c"]));
    let (ax, ay) = center_of(&rt, "t-a");
    let (bx, _) = center_of(&rt, "t-b");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    rt.pointer_move(bx, ay);
    rt.frame(DT);
    assert_eq!(rt.state.drag.dragging(), Some(0));
    rt.update(|s, _| s.tabs.retain(|&id| id != "a"));
    rt.frame(DT);
    assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle);
    assert_eq!(rt.state.drag.dragging(), None);
    rt.pointer_up(bx, ay);
    rt.settle_all();
    rt.frame(DT);
    assert!(rt.state.reorders.is_empty());

    let (bx2, by2) = center_of(&rt, "t-b");
    let (cx2, _) = center_of(&rt, "t-c");
    rt.pointer_move(bx2, by2);
    rt.pointer_down(bx2, by2);
    rt.frame(DT);
    rt.pointer_move(cx2, by2);
    rt.frame(DT);
    assert_eq!(rt.state.drag.dragging(), Some(0));
    rt.pointer_up(cx2, by2);
    rt.frame(DT);
    assert_eq!(rt.state.reorders, [TabReorder { id: "b".into(), from: 0, to: 1 }]);

    // 2. Removing a pressed (pre-slop) tab resets `s.drag` to `Idle`.
    let mut rt = mount(StripApp::new(vec!["a", "b"]));
    let (ax, ay) = center_of(&rt, "t-a");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Pressed { index: 0, .. }));
    rt.update(|s, _| s.tabs.retain(|&id| id != "a"));
    rt.frame(DT);
    assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle);

    // 3. Collapsing the owning group of a dragged tab hides it and clears `s.drag`.
    let mut app = StripApp::new(vec!["t0", "t1", "t2"]);
    app.viewport = 600.0;
    app.groups = vec![Grp::new("alpha", 0..2)];
    let mut rt = mount(app);
    let (x0, y0) = center_of(&rt, "t-t0");
    let (x1, _) = center_of(&rt, "t-t1");
    rt.pointer_move(x0, y0);
    rt.pointer_down(x0, y0);
    rt.frame(DT);
    rt.pointer_move(x1, y0);
    rt.frame(DT);
    assert_eq!(rt.state.drag.dragging(), Some(0));
    rt.update(|s, _| s.groups[0].collapsed = true);
    rt.frame(DT);
    assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle);

    // 4. Removing a dragged or pressed group clears `s.drag.group_phase()` to `Idle`.
    let mut app = StripApp::new(vec!["t0", "t1", "t2", "t3", "t4"]);
    app.viewport = 600.0;
    app.groups = vec![Grp::new("alpha", 0..2), Grp::new("beta", 3..5)];
    let mut rt = mount(app);
    let (gx, gy) = center_of(&rt, "g-alpha");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.frame(DT);
    rt.pointer_move(gx + 150.0, gy);
    rt.frame(DT);
    assert_eq!(rt.state.drag.dragging_group(), Some("alpha"));
    rt.update(|s, _| s.groups.retain(|g| g.id != "alpha"));
    rt.frame(DT);
    assert_eq!(rt.state.drag.group_phase(), TabGroupDragPhase::Idle);
    assert_eq!(rt.state.drag.dragging_group(), None);
    rt.pointer_up(gx + 150.0, gy);
    rt.frame(DT);
    assert!(rt.state.group_reorders.is_empty());
}

#[test]
fn group_reorder_and_tear_out_revalidate_ranges_after_mid_drag_mutation() {
    let mk_reorder = |id: &str, to: usize, to_group: usize, ids: &[&str]| GroupReorderRelease {
        id: id.into(),
        to,
        to_group,
        tab_ids: ids.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>().into_boxed_slice(),
    };
    let mk_tear = |id: &str, ids: &[&str], offset: [f32; 2]| GroupTearOutRelease {
        id: id.into(),
        tab_ids: ids.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>().into_boxed_slice(),
        offset,
    };

    // 1. Reject splitting another group, out-of-bounds, before-pinned, missing, and no-op moves.
    let snap = snap_of(&["t0", "t1", "t2", "t3", "t4"], &[("alpha", 0..2), ("beta", 3..5)], 0, false);
    assert_eq!(validate_group_reorder(&snap, mk_reorder("alpha", 2, 0, &["t0", "t1"])), None);
    assert_eq!(validate_group_reorder(&snap, mk_reorder("alpha", 99, 1, &["t0", "t1"])), None);
    assert_eq!(validate_group_reorder(&snap, mk_reorder("ghost", 1, 0, &[])), None);
    assert_eq!(validate_group_reorder(&snap, mk_reorder("alpha", 0, 0, &["t0", "t1"])), None);
    assert_eq!(
        validate_group_reorder(&snap, mk_reorder("alpha", 1, 0, &["stale"])),
        Some(TabGroupReorder {
            id: "alpha".into(),
            from: 0..2,
            to: 1,
            from_group: 0,
            to_group: 0,
            tab_ids: vec!["t0".into(), "t1".into()],
        })
    );
    let pinned_snap = snap_of(&["p0", "t1", "t2"], &[("alpha", 1..3)], 1, false);
    assert_eq!(validate_group_reorder(&pinned_snap, mk_reorder("alpha", 0, 0, &["t1", "t2"])), None);

    // Adjacent empty collapsed groups may swap when `from_group != to_group` and preserve explicit IDs.
    let empty_snap = snap_of(&["solo"], &[("sess-a", 0..0), ("sess-b", 0..0)], 0, false);
    assert_eq!(validate_group_reorder(&empty_snap, mk_reorder("sess-a", 0, 0, &["a1"])), None);
    assert_eq!(
        validate_group_reorder(&empty_snap, mk_reorder("sess-a", 0, 1, &["a1"])),
        Some(TabGroupReorder {
            id: "sess-a".into(),
            from: 0..0,
            to: 0,
            from_group: 0,
            to_group: 1,
            tab_ids: vec!["a1".into()],
        })
    );

    // 2. Group tear-out validation rejects lone group (`lone: false`), missing group, and NaN offset.
    let lone_snap = snap_of(&["t0", "t1"], &[("only", 0..2)], 0, false);
    assert_eq!(validate_group_tear_out(&lone_snap, mk_tear("only", &["t0", "t1"], [0.0, 60.0]), None, None), None);
    assert_eq!(validate_group_tear_out(&lone_snap, mk_tear("ghost", &[], [0.0, 60.0]), None, None), None);
    let lone_ok = snap_of(&["t0", "t1"], &[("only", 0..2)], 0, true);
    assert!(validate_group_tear_out(&lone_ok, mk_tear("only", &[], [0.0, 60.0]), None, None).is_some());
    assert_eq!(validate_group_tear_out(&lone_ok, mk_tear("only", &[], [f32::NAN, 60.0]), None, None), None);

    // 3. Live runtime mid-drag shrink remaps group ranges, destination, and live member IDs.
    let mut app = StripApp::new(vec!["t0", "t1", "t2", "t3", "t4"]);
    app.viewport = 600.0;
    app.groups = vec![Grp::new("alpha", 0..2), Grp::new("beta", 3..5)];
    let mut rt = mount(app);
    let (gx, gy) = center_of(&rt, "g-alpha");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.frame(DT);
    rt.pointer_move(gx + 500.0, gy);
    rt.frame(DT);
    assert_eq!(rt.state.drag.dragging_group(), Some("alpha"));
    rt.update(|s, _| {
        s.tabs = vec!["t0", "t3"];
        s.groups = vec![Grp::new("alpha", 0..1), Grp::new("beta", 1..2)];
    });
    rt.frame(DT);
    rt.pointer_up(gx + 500.0, gy);
    rt.frame(DT);
    assert_eq!(
        rt.state.group_reorders,
        [TabGroupReorder {
            id: "alpha".into(),
            from: 0..1,
            to: 1,
            from_group: 0,
            to_group: 1,
            tab_ids: vec!["t0".into()],
        }]
    );

    // 4. Live runtime lone-group tear-out collapse cancels tear-out on release when `lone: false`.
    let mut app = StripApp::new(vec!["t0", "t1", "t2"]);
    app.viewport = 600.0;
    app.groups = vec![Grp::new("alpha", 0..2)];
    app.tear = Some(TearOutSpec { lone: false, ..TearOutSpec::default() });
    let mut rt = mount(app);
    let (gx, gy) = center_of(&rt, "g-alpha");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.frame(DT);
    rt.pointer_move(gx, gy + 80.0);
    rt.frame(DT);
    assert_eq!(rt.state.drag.torn_out_group(), Some("alpha"));
    rt.update(|s, _| s.tabs.retain(|&id| id != "t2"));
    rt.frame(DT);
    rt.pointer_up(gx, gy + 80.0);
    rt.frame(DT);
    assert!(rt.state.group_tear_outs.is_empty());
    assert_eq!(rt.state.drag.group_phase(), TabGroupDragPhase::Idle);
}

#[test]
fn nan_pointer_deltas_and_negative_scroll_max_never_bypass_slop_or_panic() {
    let snap = snap_of(&["a", "b"], &[], 0, true);
    let lane = Lane {
        index: 0,
        lo: 0,
        hi: 2,
        pitch: 100.0,
        gap: 6.0,
        lead_pad: 0.0,
        pitches: Rc::from([100.0, 100.0]),
        drop_onto_dwell: Duration::ZERO,
        pinned: false,
        tear: Some(TearOutSpec::default()),
        slop: SLOP,
    };
    let mut drag = TabDragState::new();
    drag.press("a", &lane, [10.0, 10.0], 10.0, 0.0, false);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        drag.note_travel([bad, 0.0]);
        drag.note_travel([0.0, bad]);
        assert!(!drag.follow(&lane, "a", bad, 0.0, [0.0, 0.0], true, 0.0, &snap).changed);
        assert!(!drag.follow(&lane, "a", 0.0, bad, [0.0, 0.0], true, 0.0, &snap).changed);
        assert!(!drag.follow(&lane, "a", 0.0, 0.0, [bad, 0.0], true, 0.0, &snap).changed);
    }
    assert!(matches!(drag.phase(), TabDragPhase::Pressed { index: 0, .. }));
    assert!(matches!(drag.release(false, true, true), Release::Click));
    assert!(drag.take_swallowed_click(), "non-finite travel must not trip past_slop");

    let glane = GroupLane {
        id: "alpha".into(),
        group_index: 0,
        unit_index: 0,
        lo_unit: 0,
        hi_unit: 2,
        range: 0..1,
        tab_ids: vec!["a".into()],
        header_pitch: 66.0,
        drag_span: 166.0,
        units: Rc::from([
            StripUnit { tab_range: 0..1, group_index: Some(0), span: 166.0 },
            StripUnit { tab_range: 1..2, group_index: None, span: 100.0 },
        ]),
        tear: Some(TearOutSpec::default()),
        slop: SLOP,
    };
    drag.press_group(&glane, [10.0, 10.0], 0.0, false);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!drag.follow_group(&glane, bad, 0.0, [0.0, 0.0]));
        assert!(!drag.follow_group(&glane, 0.0, bad, [0.0, 0.0]));
        assert!(!drag.follow_group(&glane, 0.0, 0.0, [0.0, bad]));
    }
    assert_eq!(drag.group_phase(), TabGroupDragPhase::Pressed { id: "alpha".into() });

    #[derive(Default)]
    struct Grab {
        drag: Option<Drag>,
    }
    fn grab_view(_: &Grab, _: &mut rune::Cx<Grab>) -> El {
        el().key("box").size(100.0, 40.0).on_drag(|s: &mut Grab, d: &mut Drag, tx: &mut Tx| {
            s.drag = Some(*d);
            tx.live_only();
        })
    }
    let mut rt = Runtime::new(Grab::default(), grab_view, (100.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(2.0, 20.0);
    rt.pointer_down(2.0, 20.0);
    rt.frame(DT);
    let d = rt.state.drag.expect("captured drag");

    let v = auto_scroll::view("mutation-test-auto-scroll");
    let mut tx = Tx::default();
    let mut pos = ScrollPos::default();
    pos.offset = [5.0, 0.0];
    pos.max = [-10.0, 0.0];
    auto_scroll::seed_for_test(&v, pos, [0.0, 0.0, 100.0, 40.0]);
    assert!(auto_scroll::step(&v, "s", false, &d, &mut tx));
    assert_eq!(auto_scroll::offset(&v, false), 0.0);
    assert!(!auto_scroll::step(&v, "s", false, &d, &mut tx));

    pos.offset = [f32::EPSILON * 0.5, 0.0];
    pos.max = [0.0, 0.0];
    auto_scroll::seed_for_test(&v, pos, [0.0, 0.0, 100.0, 40.0]);
    assert!(!auto_scroll::step(&v, "s", false, &d, &mut tx));

    for (off, max, rect, pt) in [
        ([f32::NAN, 0.0], [100.0, 0.0], [0.0, 0.0, 100.0, 40.0], [2.0, 20.0]),
        ([5.0, 0.0], [f32::INFINITY, 0.0], [0.0, 0.0, 100.0, 40.0], [2.0, 20.0]),
        ([5.0, 0.0], [100.0, 0.0], [f32::NAN, 0.0, 100.0, 40.0], [2.0, 20.0]),
        ([5.0, 0.0], [100.0, 0.0], [0.0, 0.0, f32::INFINITY, 40.0], [2.0, 20.0]),
        ([5.0, 0.0], [100.0, 0.0], [0.0, 0.0, 100.0, 40.0], [f32::NAN, 20.0]),
        ([5.0, 0.0], [100.0, 0.0], [0.0, 0.0, 100.0, 40.0], [2.0, f32::NEG_INFINITY]),
    ] {
        pos.offset = off;
        pos.max = max;
        auto_scroll::seed_for_test(&v, pos, rect);
        assert!(!auto_scroll::step_point(&v, "s", false, pt, false, &mut tx));
    }
}

#[test]
fn sub_slop_tab_and_group_pointer_moves_skip_view_rebuilds_and_rest_prunes_natural_cache() {
    let mut app = StripApp::new(vec!["a", "b", "c"]);
    app.viewport = 600.0;
    app.active = Some("a");
    app.groups = vec![Grp::new("alpha", 1..3)];
    let mut rt = mount(app);
    rt.check_live_only(false);

    let (ax, ay) = center_of(&rt, "t-a");
    rt.pointer_move(ax, ay);
    rt.frame(DT);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    let (c0, b0, l0) = (rt.stats.commits, rt.state.builds.get(), rt.live_only_events());
    rt.pointer_move(ax + 1.5, ay);
    rt.frame(DT);
    assert_eq!(rt.stats.commits, c0, "sub-slop tab move must not commit");
    assert_eq!(rt.state.builds.get(), b0, "sub-slop tab move must not rebuild the view");
    assert!(rt.live_only_events() > l0, "sub-slop tab move must call tx.live_only()");
    rt.pointer_up(ax + 1.5, ay);
    rt.frame(DT);

    let (gx, gy) = center_of(&rt, "g-alpha");
    rt.pointer_move(gx, gy);
    rt.frame(DT);
    rt.pointer_down(gx, gy);
    rt.frame(DT);
    let (c0, b0, l0) = (rt.stats.commits, rt.state.builds.get(), rt.live_only_events());
    rt.pointer_move(gx + 1.5, gy);
    rt.frame(DT);
    assert_eq!(rt.stats.commits, c0, "sub-slop group move must not commit");
    assert_eq!(rt.state.builds.get(), b0, "sub-slop group move must not rebuild the view");
    assert!(rt.live_only_events() > l0, "sub-slop group move must call tx.live_only()");
    rt.pointer_up(gx + 1.5, gy);
    rt.frame(DT);

    #[derive(Default)]
    struct LazyState {
        show: bool,
        tick: u32,
        probe: OnceCell<widths::NaturalCacheProbe>,
    }
    fn lazy_view(s: &LazyState, _: &mut rune::Cx<LazyState>) -> El {
        let _ = s.tick;
        s.probe.get_or_init(widths::NaturalCacheProbe::current);
        let k = Kit::neutral(true);
        let mut root = col().size(600.0, 80.0);
        if s.show {
            let slots: Vec<TabSlot<'static>> = (0..BAND_PAST + 10)
                .map(|i| TabSlot { id: format!("lt{i}").into(), pinned: false, two_line: false, keep: false })
                .collect();
            let strip = TabStrip::new("lazy-rest", TabOrientation::Horizontal)
                .intrinsic_widths(true)
                .viewport_width(Some(600.0))
                .lazy_tabs(slots, |i| TabItem::new(format!("lt{i}"), format!("Lazy Tab {i}")))
                .build(&k);
            root = root.child(strip);
        }
        root
    }
    let mut rt = Runtime::new(LazyState { show: true, ..LazyState::default() }, lazy_view, (600.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.update(|s, _| s.tick += 1);
    rt.frame(DT);
    let probe = rt.state.probe.get().expect("natural cache probe").clone();
    assert!(probe.contains("lazy-rest-list"));
    let live_len = probe.len();
    rt.rest();
    assert!(probe.contains("lazy-rest-list"), "rest keeps active strip cache");
    rt.rest();
    assert_eq!(probe.len(), live_len, "repeat rest is idempotent");
    rt.update(|s, _| s.show = false);
    rt.frame(DT);
    rt.rest();
    assert!(!probe.contains("lazy-rest-list"), "rest prunes unmounted strip cache");
    assert_eq!(probe.len(), 0);
    rt.rest();
    assert_eq!(probe.len(), 0);
}

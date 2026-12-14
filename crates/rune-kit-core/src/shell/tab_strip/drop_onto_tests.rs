use std::time::Duration;

use rune::{Color, Drag, El, Env, Key, KeyEvent, Mods, Phase, Runtime, col, el};

use super::drag::DROP_TARGET_FILL_ALPHA;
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

fn pill_of<S: 'static>(rt: &Runtime<S>, tab_key: &str) -> rune::runtime::ElementInfo {
    let needle = format!("/{tab_key}/");
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("pill") && e.path.contains(&needle))
        .unwrap_or_else(|| panic!("missing pill under {tab_key:?}"))
}

fn has_el<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key))
}

fn color_close(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 0.02
        && (a.g - b.g).abs() < 0.02
        && (a.b - b.b).abs() < 0.02
        && (a.a - b.a).abs() < 0.02
}

fn step_frames<S: 'static>(rt: &mut Runtime<S>, count: usize) {
    for _ in 0..count {
        rt.frame(DT);
    }
}

struct DropOntoApp {
    orientation: TabOrientation,
    tabs: Vec<(&'static str, &'static str, Option<bool>)>,
    active: Option<&'static str>,
    allow_drop_onto: bool,
    dwell: Option<Duration>,
    tear_out: Option<TearOutSpec>,
    use_drop_onto_handler: bool,
    use_drop_onto_tx: bool,
    drag: TabDragState,
    reorders: Vec<TabReorder>,
    drops_onto: Vec<TabDropOnto>,
    tx_calls: usize,
}

impl DropOntoApp {
    fn new(orientation: TabOrientation) -> Self {
        Self {
            orientation,
            tabs: vec![
                ("a", "Alpha", None),
                ("b", "Beta", None),
                ("c", "Gamma", None),
            ],
            active: Some("a"),
            allow_drop_onto: true,
            dwell: Some(Duration::ZERO),
            tear_out: None,
            use_drop_onto_handler: true,
            use_drop_onto_tx: false,
            drag: TabDragState::new(),
            reorders: Vec::new(),
            drops_onto: Vec::new(),
            tx_calls: 0,
        }
    }
}

fn drop_onto_view(s: &DropOntoApp, _: &mut rune::Cx<DropOntoApp>) -> El {
    let k = Kit::neutral(true);
    let items = s.tabs.iter().map(|&(id, title, opt)| {
        let mut item = TabItem::new(id, title);
        if let Some(allow) = opt {
            item = item.allow_drop_onto(allow);
        }
        item
    });
    let mut strip = TabStrip::new("strip", s.orientation)
        .tabs(items)
        .active(s.active)
        .allow_drop_onto(s.allow_drop_onto)
        .tear_out(s.tear_out)
        .drag_state(&s.drag, |s: &mut DropOntoApp| &mut s.drag)
        .on_reorder(|s: &mut DropOntoApp, r, _| s.reorders.push(r));
    if s.orientation == TabOrientation::Horizontal {
        strip = strip.viewport_width(Some(312.0));
    }
    if let Some(dwell) = s.dwell {
        strip = strip.drop_onto_dwell(dwell);
    }
    if s.use_drop_onto_handler {
        if s.use_drop_onto_tx {
            strip = strip.on_drop_onto_tx(|s: &mut DropOntoApp, onto, _tx| {
                s.tx_calls += 1;
                s.drops_onto.push(onto);
            });
        } else {
            strip = strip.on_drop_onto(|s: &mut DropOntoApp, onto| {
                s.drops_onto.push(onto);
            });
        }
    }
    if s.orientation == TabOrientation::Horizontal {
        col().size(400.0, 200.0).child(strip.build(&k))
    } else {
        col().size(200.0, 240.0).child(strip.build(&k))
    }
}

fn mount_drop_onto(app: DropOntoApp) -> Runtime<DropOntoApp> {
    let size = if app.orientation == TabOrientation::Horizontal { (400.0, 200.0) } else { (200.0, 240.0) };
    let mut rt = Runtime::new(app, drop_onto_view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(DT);
    rt
}

#[test]
fn child_chip_orthogonal_drag_keeps_across_axis_and_hands_off_along_axis() {
    #[derive(Default)]
    struct ChipApp {
        orientation: TabOrientation,
        threshold: Option<f32>,
        drag: TabDragState,
        chip_phases: Vec<(Phase, bool)>,
        chip_clicks: usize,
        selected: Vec<String>,
        reorders: Vec<TabReorder>,
    }

    fn view(s: &ChipApp, _: &mut rune::Cx<ChipApp>) -> El {
        let k = Kit::neutral(true);
        let vertical = s.orientation == TabOrientation::Vertical;
        let t0 = TabItem::new("a", "Alpha").decorate(move |tab, _| {
            let chip = el()
                .key("pane-chip")
                .absolute(4.0, 4.0)
                .size(28.0, 20.0)
                .claims_drag_axis(vertical)
                .touch_drag_axis(vertical)
                .on_press(|s: &mut ChipApp| s.chip_clicks += 1)
                .on_drag(|s: &mut ChipApp, d: &mut Drag, _| {
                    s.chip_phases.push((d.phase, d.cancelled()));
                });
            tab.child(chip)
        });
        let t1 = TabItem::new("b", "Beta");
        let t2 = TabItem::new("c", "Gamma");
        let mut strip = TabStrip::new("strip", s.orientation)
            .tabs([t0, t1, t2])
            .select_on_drag_start(false)
            .drag_state(&s.drag, |s: &mut ChipApp| &mut s.drag)
            .on_select(|s: &mut ChipApp, id, _| s.selected.push(id.to_owned()))
            .on_reorder(|s: &mut ChipApp, r, _| s.reorders.push(r));
        if !vertical {
            strip = strip.viewport_width(Some(312.0));
        }
        if let Some(t) = s.threshold {
            strip = strip.drag_threshold(t);
        }
        col().size(400.0, 240.0).child(strip.build(&k))
    }

    for orientation in [TabOrientation::Horizontal, TabOrientation::Vertical] {
        let vertical = orientation == TabOrientation::Vertical;
        let mut rt = Runtime::new(
            ChipApp { orientation, ..ChipApp::default() },
            view,
            (400.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(DT);

        let chip_r = rect_of(&rt, "pane-chip");
        let (cx, cy) = (chip_r[0] + chip_r[2] * 0.5, chip_r[1] + chip_r[3] * 0.5);

        // 1. Plain click on the chip goes to the chip without selecting or dragging the tab.
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.frame(DT);
        rt.pointer_up(cx, cy);
        rt.frame(DT);
        assert_eq!(rt.state.chip_clicks, 1, "{orientation:?}: plain click lands on chip");
        assert!(rt.state.selected.is_empty(), "{orientation:?}: chip click does not select tab directly");
        assert!(rt.state.reorders.is_empty());

        // 2. Across-strip drag stays with the child chip and leaves TabDragState Idle.
        rt.state.chip_phases.clear();
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.frame(DT);
        let (ax, ay) = if vertical { (cx + 40.0, cy) } else { (cx, cy + 40.0) };
        rt.pointer_move(ax, ay);
        rt.frame(DT);
        assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle, "{orientation:?}: across-strip chip drag keeps TabDragState Idle");
        rt.pointer_up(ax, ay);
        rt.frame(DT);
        assert_eq!(rt.state.chip_phases.first(), Some(&(Phase::Down, false)));
        assert_eq!(rt.state.chip_phases.last(), Some(&(Phase::Up, false)), "{orientation:?}: chip completes uncancelled across-strip drag");
        assert!(rt.state.reorders.is_empty());

        // 3. Along-strip drag past threshold cancels the chip and hands off to tab reorder.
        rt.state.chip_phases.clear();
        let ra = rect_of(&rt, "t-a");
        let rb = rect_of(&rt, "t-b");
        let (bx, by) = if vertical { (cx, cy + (rb[1] - ra[1])) } else { (cx + (rb[0] - ra[0]), cy) };
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.frame(DT);
        rt.pointer_move(bx, by);
        rt.frame(DT);
        assert!(
            matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, .. })),
            "{orientation:?}: along-strip drag hands off to tab reorder: {:?}",
            rt.state.drag.phase()
        );
        assert!(
            rt.state.chip_phases.contains(&(Phase::Up, true)),
            "{orientation:?}: chip receives cancelled Up on handoff: {:?}",
            rt.state.chip_phases
        );
        rt.pointer_up(bx, by);
        rt.frame(DT);
        assert_eq!(
            rt.state.reorders,
            [TabReorder { id: "a".into(), from: 0, to: 1 }],
            "{orientation:?}: handed-off drag commits tab reorder"
        );
    }

    // 4. Custom TabStrip::drag_threshold governs the orthogonal handoff threshold too.
    let mut rt = Runtime::new(
        ChipApp { orientation: TabOrientation::Horizontal, threshold: Some(12.0), ..ChipApp::default() },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(DT);
    let chip_r = rect_of(&rt, "pane-chip");
    let (cx, cy) = (chip_r[0] + chip_r[2] * 0.5, chip_r[1] + chip_r[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.frame(DT);
    // 8 pt is past default 4 pt but below configured 12 pt -> stays with chip.
    rt.pointer_move(cx + 8.0, cy);
    rt.frame(DT);
    assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle, "8 pt stays below drag_threshold(12.0)");
    assert!(!rt.state.chip_phases.contains(&(Phase::Up, true)));
    // 16 pt crosses configured 12 pt -> hands off to tab slot.
    rt.pointer_move(cx + 16.0, cy);
    rt.frame(DT);
    assert!(matches!(rt.state.drag.phase(), TabDragPhase::Dragging(TabDragMode::Reorder { from: 0, .. })));
    assert!(rt.state.chip_phases.contains(&(Phase::Up, true)));
    rt.pointer_up(cx + 16.0, cy);
    rt.frame(DT);
}

#[test]
fn drop_onto_disabled_by_default_reorders_without_firing_drop_onto() {
    let mut app = DropOntoApp::new(TabOrientation::Horizontal);
    app.allow_drop_onto = false;
    let mut rt = mount_drop_onto(app);

    let ra = rect_of(&rt, "t-a");
    let rb = rect_of(&rt, "t-b");
    let (ax, ay) = (ra[0] + ra[2] * 0.5, ra[1] + ra[3] * 0.5);
    let bx_mid = rb[0] + rb[2] * 0.5;
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_move(bx_mid, ay);
    rt.frame(DT);
    assert_eq!(rt.state.drag.drop_onto_target(), None);
    assert_eq!(pill_of(&rt, "t-b").border_color, None);
    rt.pointer_up(bx_mid, ay);
    rt.frame(DT);
    assert!(rt.state.drops_onto.is_empty());
    assert_eq!(rt.state.reorders, [TabReorder { id: "a".into(), from: 0, to: 1 }]);
}

#[test]
fn drop_onto_zero_dwell_25_50_25_bands_visuals_shifts_and_events_both_orientations() {
    let k = Kit::neutral(true);
    let expected_fill = k.c.bg_accent.alpha(DROP_TARGET_FILL_ALPHA);

    for (orientation, use_tx) in [
        (TabOrientation::Horizontal, false),
        (TabOrientation::Vertical, true),
    ] {
        let vertical = orientation == TabOrientation::Vertical;
        let mut app = DropOntoApp::new(orientation);
        app.use_drop_onto_tx = use_tx;
        app.dwell = Some(Duration::ZERO);
        let mut rt = mount_drop_onto(app);

        let ra = pill_of(&rt, "t-a").rect;
        let rb = pill_of(&rt, "t-b").rect;
        let rc = pill_of(&rt, "t-c").rect;
        let pt_along = |r: [f32; 4], frac: f32| -> (f32, f32) {
            if vertical {
                (r[0] + r[2] * 0.5, r[1] + r[3] * frac)
            } else {
                (r[0] + r[2] * frac, r[1] + r[3] * 0.5)
            }
        };

        let (ax, ay) = pt_along(ra, 0.5);
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.frame(DT);
        assert_eq!(rt.state.drag.drop_onto_target(), None);

        // Leading 25% edge of tab B -> stays reorder (no drop-onto latch).
        let (lead_x, lead_y) = pt_along(rb, 0.15);
        rt.pointer_move(lead_x, lead_y);
        rt.frame(DT);
        assert_eq!(rt.state.drag.drop_onto_target(), None, "{orientation:?}: leading 25% band does not latch");

        // Middle 50% band of tab B -> latches immediately, holds sibling shifts at 0, highlights pill.
        let (mid_x, mid_y) = pt_along(rb, 0.5);
        rt.pointer_move(mid_x, mid_y);
        rt.frame(DT);
        rt.settle_all();
        rt.frame(DT);
        assert_eq!(rt.state.drag.drop_onto_target(), Some(1), "{orientation:?}: middle 50% band latches tab B");
        assert_eq!(rt.state.drag.tab_shift(1, None, vertical), [0.0; 2], "{orientation:?}: target sibling shift holds at 0");
        assert_eq!(rt.state.drag.tab_shift(2, None, vertical), [0.0; 2], "{orientation:?}: other sibling shift holds at 0");
        let a_shift = rt.state.drag.tab_shift(0, None, vertical);
        assert!(a_shift[usize::from(vertical)] > 0.0, "{orientation:?}: dragged tab still follows pointer");

        let b_pill = pill_of(&rt, "t-b");
        assert!(
            color_close(b_pill.fill, expected_fill),
            "{orientation:?}: target pill fill matches accent tint: got {:?}, expected {:?}",
            b_pill.fill,
            expected_fill
        );
        assert!(
            b_pill.border_color.is_some_and(|c| color_close(c, k.c.border_focus)),
            "{orientation:?}: target pill border matches border_focus: got {:?}",
            b_pill.border_color
        );
        assert_eq!(pill_of(&rt, "t-c").border_color, None, "{orientation:?}: non-target pill has no border");
        let a_dragged = elem_of(&rt, "t-a");
        assert!(
            a_dragged.opacity < 0.85 && a_dragged.scale < 0.98,
            "{orientation:?}: dragged tab dims and tucks while latched so target highlight stays readable (opacity={}, scale={})",
            a_dragged.opacity,
            a_dragged.scale
        );

        // Trailing 25% edge of tab B -> clears drop-onto latch and resumes reorder shift.
        let (trail_x, trail_y) = pt_along(rb, 0.85);
        rt.pointer_move(trail_x, trail_y);
        rt.frame(DT);
        rt.settle_all();
        rt.frame(DT);
        assert_eq!(rt.state.drag.drop_onto_target(), None, "{orientation:?}: trailing 25% band clears latch");
        let a_resumed = elem_of(&rt, "t-a");
        assert!(
            a_resumed.opacity > 0.98 && a_resumed.scale > 0.98,
            "{orientation:?}: dragged tab restores full opacity/scale outside middle band (opacity={}, scale={})",
            a_resumed.opacity,
            a_resumed.scale
        );
        assert!(
            rt.state.drag.tab_shift(1, None, vertical)[usize::from(vertical)] < 0.0,
            "{orientation:?}: sibling shifts again outside middle band"
        );

        // Return over own tab A middle -> cannot drop onto self.
        rt.pointer_move(ax, ay);
        rt.frame(DT);
        assert_eq!(rt.state.drag.drop_onto_target(), None, "{orientation:?}: cannot drop tab onto itself");

        // Move into tab C middle and release -> fires on_drop_onto / on_drop_onto_tx instead of on_reorder.
        let (cx, cy) = pt_along(rc, 0.5);
        rt.pointer_move(cx, cy);
        rt.frame(DT);
        assert_eq!(rt.state.drag.drop_onto_target(), Some(2));
        rt.pointer_up(cx, cy);
        rt.frame(DT);

        assert_eq!(rt.state.drag.drop_onto_target(), None);
        assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle);
        assert!(rt.state.reorders.is_empty(), "{orientation:?}: on_reorder must not fire on drop-onto");
        assert_eq!(rt.state.drops_onto.len(), 1);
        assert_eq!(rt.state.drops_onto[0].id, "a");
        assert_eq!(rt.state.drops_onto[0].index, 0);
        assert_eq!(rt.state.drops_onto[0].target_id, "c");
        assert_eq!(rt.state.drops_onto[0].target_index, 2);
        assert_eq!(rt.state.tx_calls, usize::from(use_tx));
    }
}

#[test]
fn drop_onto_default_300ms_dwell_delays_latch_and_resets_across_targets() {
    let mut app = DropOntoApp::new(TabOrientation::Horizontal);
    app.dwell = None; // Default 300ms dwell.
    let mut rt = mount_drop_onto(app);

    let ra = pill_of(&rt, "t-a").rect;
    let rb = pill_of(&rt, "t-b").rect;
    let rc = pill_of(&rt, "t-c").rect;
    let (ax, ay) = (ra[0] + ra[2] * 0.5, ra[1] + ra[3] * 0.5);
    let bx_mid = rb[0] + rb[2] * 0.5;
    let cx_mid = rc[0] + rc[2] * 0.5;

    // 1. Quick drag onto tab B middle and release after 100ms (< 300ms) -> reorders instead of dropping onto!
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    rt.pointer_move(bx_mid, ay);
    step_frames(&mut rt, 6); // 100ms < 300ms
    assert_eq!(rt.state.drag.drop_onto_target(), None, "must not latch at 100ms");
    assert!(rt.state.drag.tab_shift(1, None, false)[0] < 0.0, "sibling still shifts during quick sweep");
    rt.pointer_up(bx_mid, ay);
    rt.frame(DT);
    rt.settle_all();
    rt.frame(DT);
    assert!(rt.state.drops_onto.is_empty(), "early release must not fire on_drop_onto");
    assert_eq!(rt.state.reorders, [TabReorder { id: "a".into(), from: 0, to: 1 }]);

    // 2. Hold over tab B middle for 200ms, then switch to tab C middle -> timer resets!
    rt.state.reorders.clear();
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    rt.pointer_move(bx_mid, ay);
    step_frames(&mut rt, 12); // 200ms on B (< 300ms)
    assert_eq!(rt.state.drag.drop_onto_target(), None);

    // Move to C middle: after another 150ms (350ms total, only 150ms on C) still must NOT latch!
    rt.pointer_move(cx_mid, ay);
    step_frames(&mut rt, 9); // 150ms on C (< 300ms)
    assert_eq!(rt.state.drag.drop_onto_target(), None, "switching target must reset dwell timer");

    // Hold another 200ms on C (350ms total on C >= 300ms) with NO pointer moves -> drag_repeat latches!
    step_frames(&mut rt, 12);
    assert_eq!(rt.state.drag.drop_onto_target(), Some(2), "dwelling >= 300ms on C latches drop-onto");
    assert_eq!(rt.state.drag.tab_shift(1, None, false), [0.0; 2]);
    assert_eq!(rt.state.drag.tab_shift(2, None, false), [0.0; 2]);

    rt.pointer_up(cx_mid, ay);
    rt.frame(DT);
    assert!(rt.state.reorders.is_empty());
    assert_eq!(rt.state.drops_onto.len(), 1);
    assert_eq!(rt.state.drops_onto[0].target_id, "c");
    assert_eq!(rt.state.drops_onto[0].target_index, 2);
}

#[test]
fn drop_onto_per_tab_overrides_cancel_tear_out_and_missing_handler() {
    // 1. Strip allow_drop_onto(true) with tab B opted out via TabItem::allow_drop_onto(false).
    let mut app = DropOntoApp::new(TabOrientation::Horizontal);
    app.tabs = vec![("a", "Alpha", None), ("b", "Beta", Some(false)), ("c", "Gamma", None)];
    app.tear_out = Some(TearOutSpec::default());
    let mut rt = mount_drop_onto(app);

    let ra = pill_of(&rt, "t-a").rect;
    let rb = pill_of(&rt, "t-b").rect;
    let rc = pill_of(&rt, "t-c").rect;
    let (ax, ay) = (ra[0] + ra[2] * 0.5, ra[1] + ra[3] * 0.5);

    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(DT);
    // Opted-out tab B never latches.
    rt.pointer_move(rb[0] + rb[2] * 0.5, ay);
    rt.frame(DT);
    assert_eq!(rt.state.drag.drop_onto_target(), None, "TabItem::allow_drop_onto(false) opts tab out");

    // Eligible tab C latches, then pulling past tear-out clears drop_onto_target().
    rt.pointer_move(rc[0] + rc[2] * 0.5, ay);
    rt.frame(DT);
    assert_eq!(rt.state.drag.drop_onto_target(), Some(2));
    rt.pointer_move(rc[0] + rc[2] * 0.5, ay + 60.0);
    rt.frame(DT);
    assert!(rt.state.drag.torn_out());
    assert_eq!(rt.state.drag.drop_onto_target(), None, "tear-out clears drop_onto_target()");

    // Dock back onto C, then Escape cancels cleanly without firing on_drop_onto or on_reorder.
    rt.pointer_move(rc[0] + rc[2] * 0.5, ay);
    rt.frame(DT);
    assert_eq!(rt.state.drag.drop_onto_target(), Some(2));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(DT);
    assert_eq!(rt.state.drag.drop_onto_target(), None);
    assert_eq!(rt.state.drag.phase(), TabDragPhase::Idle);
    assert!(rt.state.drops_onto.is_empty());
    assert!(rt.state.reorders.is_empty());

    // 2. Strip allow_drop_onto(false) with tab C opted in via TabItem::allow_drop_onto(true)
    // and no on_drop_onto handler: middle-band release does not spuriously fire on_reorder.
    let mut opt_in = DropOntoApp::new(TabOrientation::Horizontal);
    opt_in.allow_drop_onto = false;
    opt_in.use_drop_onto_handler = false;
    opt_in.tabs = vec![("a", "Alpha", None), ("b", "Beta", None), ("c", "Gamma", Some(true))];
    let mut rt2 = mount_drop_onto(opt_in);
    let ra2 = pill_of(&rt2, "t-a").rect;
    let rb2 = pill_of(&rt2, "t-b").rect;
    let rc2 = pill_of(&rt2, "t-c").rect;
    let (ax2, ay2) = (ra2[0] + ra2[2] * 0.5, ra2[1] + ra2[3] * 0.5);

    rt2.pointer_move(ax2, ay2);
    rt2.pointer_down(ax2, ay2);
    rt2.frame(DT);
    rt2.pointer_move(rb2[0] + rb2[2] * 0.5, ay2);
    rt2.frame(DT);
    assert_eq!(rt2.state.drag.drop_onto_target(), None);
    rt2.pointer_move(rc2[0] + rc2[2] * 0.5, ay2);
    rt2.frame(DT);
    assert_eq!(rt2.state.drag.drop_onto_target(), Some(2), "TabItem::allow_drop_onto(true) opts single tab in");
    rt2.pointer_up(rc2[0] + rc2[2] * 0.5, ay2);
    rt2.frame(DT);
    assert!(rt2.state.reorders.is_empty(), "missing on_drop_onto must not spuriously fire on_reorder");
}

#[test]
fn incoming_drop_onto_zero_dwell_mutual_exclusivity_gap_close_and_per_tab_opt_out() {
    let k = Kit::neutral(true);
    let expected_fill = k.c.bg_accent.alpha(DROP_TARGET_FILL_ALPHA);

    for orientation in [TabOrientation::Horizontal, TabOrientation::Vertical] {
        let vertical = orientation == TabOrientation::Vertical;
        let mut app = DropOntoApp::new(orientation);
        app.dwell = Some(Duration::ZERO);
        app.tabs = vec![("a", "Alpha", None), ("b", "Beta", None), ("c", "Gamma", Some(false))];
        let mut rt = mount_drop_onto(app);

        let rb = pill_of(&rt, "t-b").rect;
        let rc = pill_of(&rt, "t-c").rect;
        let pt = |r: [f32; 4], frac: f32| -> [f32; 2] {
            if vertical {
                [r[0] + r[2] * 0.5, r[1] + r[3] * frac]
            } else {
                [r[0] + r[2] * frac, r[1] + r[3] * 0.5]
            }
        };

        // Leading 25% edge of tab B -> opens incoming slot gap, incoming_target() is None.
        let lead_b = pt(rb, 0.15);
        rt.update(move |s, _| s.drag.set_incoming(Some(lead_b)));
        rt.frame(DT);
        assert_eq!(rt.state.drag.incoming_slot(), Some(1), "{orientation:?}: leading 25% opens slot 1");
        assert_eq!(rt.state.drag.incoming_target(), None);
        assert!(has_el(&rt, "strip-list-incoming"), "{orientation:?}: incoming gap element mounted");

        // Middle 50% band of eligible tab B -> incoming_target() latches, incoming_slot() becomes None, gap closes!
        let mid_b = pt(rb, 0.5);
        rt.update(move |s, _| s.drag.set_incoming(Some(mid_b)));
        rt.frame(DT);
        rt.settle_all();
        rt.frame(DT);
        assert_eq!(rt.state.drag.incoming_target(), Some(1), "{orientation:?}: middle 50% latches incoming_target");
        assert_eq!(rt.state.drag.incoming_slot(), None, "{orientation:?}: incoming_slot mutually exclusive with incoming_target");
        assert!(!has_el(&rt, "strip-list-incoming"), "{orientation:?}: incoming gap closes when targeting tab");

        let b_pill = pill_of(&rt, "t-b");
        assert!(color_close(b_pill.fill, expected_fill), "{orientation:?}: incoming target paints accent tint");
        assert!(
            b_pill.border_color.is_some_and(|c| color_close(c, k.c.border_focus)),
            "{orientation:?}: incoming target paints border_focus"
        );

        // Middle 50% band of opted-out tab C -> opens slot gap instead of targeting tab C.
        let mid_c = pt(rc, 0.5);
        rt.update(move |s, _| s.drag.set_incoming(Some(mid_c)));
        rt.frame(DT);
        assert_eq!(rt.state.drag.incoming_target(), None, "{orientation:?}: opted-out tab rejects incoming drop-onto");
        assert!(rt.state.drag.incoming_slot().is_some());
        assert!(has_el(&rt, "strip-list-incoming"));

        // Clearing incoming clears both queries and closes gap.
        rt.update(|s, _| s.drag.set_incoming(None));
        rt.frame(DT);
        assert_eq!(rt.state.drag.incoming_slot(), None);
        assert_eq!(rt.state.drag.incoming_target(), None);
        assert!(!has_el(&rt, "strip-list-incoming"));
    }
}

#[test]
fn incoming_drop_onto_default_300ms_dwell_latches_and_cancels_cleanly() {
    let mut app = DropOntoApp::new(TabOrientation::Horizontal);
    app.dwell = None; // Default 300ms dwell.
    let mut rt = mount_drop_onto(app);

    let rb = pill_of(&rt, "t-b").rect;
    let mid_b = [rb[0] + rb[2] * 0.5, rb[1] + rb[3] * 0.5];
    let jitter_b = [rb[0] + rb[2] * 0.55, rb[1] + rb[3] * 0.5];
    let lead_b = [rb[0] + rb[2] * 0.10, rb[1] + rb[3] * 0.5];

    // 1. Enter middle band of tab B: before 300ms, gap stays open and incoming_target() is None.
    rt.update(move |s, _| s.drag.set_incoming(Some(mid_b)));
    rt.frame(DT);
    assert_eq!(rt.state.drag.incoming_target(), None);
    assert!(rt.state.drag.incoming_slot().is_some());
    assert!(has_el(&rt, "strip-list-incoming"));

    // Step 150ms (9 frames) and jitter slightly within tab B's middle band: still not latched, timer preserved.
    step_frames(&mut rt, 9);
    rt.update(move |s, _| s.drag.set_incoming(Some(jitter_b)));
    rt.frame(DT);
    assert_eq!(rt.state.drag.incoming_target(), None, "must not latch at ~167ms");
    assert!(rt.state.drag.incoming_slot().is_some());

    // Step another 183ms (11 frames -> total ~350ms >= 300ms) with NO further set_incoming calls -> latches!
    step_frames(&mut rt, 11);
    assert_eq!(rt.state.drag.incoming_target(), Some(1), "300ms incoming dwell latches tab B");
    assert_eq!(rt.state.drag.incoming_slot(), None, "incoming_slot clears once dwell latches");
    assert!(!has_el(&rt, "strip-list-incoming"), "incoming gap closes once dwell latches");
    assert!(pill_of(&rt, "t-b").border_color.is_some());

    // 2. Move out to leading 25% edge -> clears latch and re-opens incoming gap.
    rt.update(move |s, _| s.drag.set_incoming(Some(lead_b)));
    rt.frame(DT);
    assert_eq!(rt.state.drag.incoming_target(), None);
    assert_eq!(rt.state.drag.incoming_slot(), Some(1));
    assert!(has_el(&rt, "strip-list-incoming"));

    // 3. Re-enter middle band, wait 100ms, then leave before 300ms -> never latches later.
    rt.update(move |s, _| s.drag.set_incoming(Some(mid_b)));
    step_frames(&mut rt, 6);
    assert_eq!(rt.state.drag.incoming_target(), None);
    rt.update(move |s, _| s.drag.set_incoming(Some(lead_b)));
    step_frames(&mut rt, 25); // Past original 300ms deadline.
    assert_eq!(rt.state.drag.incoming_target(), None, "cancelled incoming dwell must not fire late");
    assert_eq!(rt.state.drag.incoming_slot(), Some(1));
}

#[test]
fn tab_drop_onto_is_exported_from_rune_kit_core_root_and_shell() {
    let a = crate::TabDropOnto { id: "a".into(), index: 0, target_id: "b".into(), target_index: 1 };
    let b = crate::shell::TabDropOnto { id: "a".into(), index: 0, target_id: "b".into(), target_index: 1 };
    assert_eq!(a, b);
}
#[test]
fn lazy_strip_over_band_past_respects_per_tab_allow_drop_onto_overrides() {
    const COUNT: usize = BAND_PAST + 10;

    struct LazyApp {
        strip_allow: bool,
        opt_out_idx: Option<usize>,
        opt_in_idx: Option<usize>,
        drag: TabDragState,
        drops_onto: Vec<TabDropOnto>,
    }

    fn view(s: &LazyApp, _: &mut rune::Cx<LazyApp>) -> El {
        let k = Kit::neutral(true);
        let slots: Vec<TabSlot<'static>> = (0..COUNT)
            .map(|i| TabSlot { id: format!("t{i}").into(), pinned: false, two_line: false, keep: false })
            .collect();
        let (opt_out, opt_in) = (s.opt_out_idx, s.opt_in_idx);
        let strip = TabStrip::new("lazy", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 16.0 })
            .tab_min_width(80.0)
            .tab_max_width(80.0)
            .viewport_width(Some(600.0))
            .allow_drop_onto(s.strip_allow)
            .drop_onto_dwell(Duration::ZERO)
            .lazy_tabs(slots, move |i| {
                let mut item = TabItem::new(format!("t{i}"), format!("Tab {i}"));
                if opt_out == Some(i) {
                    item = item.allow_drop_onto(false);
                } else if opt_in == Some(i) {
                    item = item.allow_drop_onto(true);
                }
                item
            })
            .drag_state(&s.drag, |s: &mut LazyApp| &mut s.drag)
            .on_drop_onto(|s: &mut LazyApp, onto| s.drops_onto.push(onto))
            .build(&k);
        col().size(600.0, 120.0).child(strip)
    }

    // 1. Strip allow_drop_onto(true) with tab 1 explicitly opted out via allow_drop_onto(false).
    let mut rt = Runtime::new(
        LazyApp {
            strip_allow: true,
            opt_out_idx: Some(1),
            opt_in_idx: None,
            drag: TabDragState::new(),
            drops_onto: Vec::new(),
        },
        view,
        (600.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(DT);

    let r0 = pill_of(&rt, "t-t0").rect;
    let r1 = pill_of(&rt, "t-t1").rect;
    let r2 = pill_of(&rt, "t-t2").rect;
    let (x0, y0) = (r0[0] + r0[2] * 0.5, r0[1] + r0[3] * 0.5);
    let (x1, x2) = (r1[0] + r1[2] * 0.5, r2[0] + r2[2] * 0.5);

    // Incoming drag onto opted-out tab 1 must NOT latch; tab 2 MUST latch.
    rt.update(move |s, _| s.drag.set_incoming(Some([x1, y0])));
    rt.frame(DT);
    assert_eq!(rt.state.drag.incoming_target(), None, "lazy >40 strip honors TabItem::allow_drop_onto(false) on incoming");
    assert!(rt.state.drag.incoming_slot().is_some());

    rt.update(move |s, _| s.drag.set_incoming(Some([x2, y0])));
    rt.frame(DT);
    assert_eq!(rt.state.drag.incoming_target(), Some(2));
    assert_eq!(rt.state.drag.incoming_slot(), None);
    rt.update(|s, _| s.drag.set_incoming(None));
    rt.frame(DT);

    // In-strip drag onto opted-out tab 1 stays None; onto tab 2 latches and fires on_drop_onto.
    rt.pointer_move(x0, y0);
    rt.pointer_down(x0, y0);
    rt.frame(DT);
    rt.pointer_move(x1, y0);
    rt.frame(DT);
    assert_eq!(rt.state.drag.drop_onto_target(), None, "lazy >40 strip honors TabItem::allow_drop_onto(false) in-strip");
    rt.pointer_move(x2, y0);
    rt.frame(DT);
    assert_eq!(rt.state.drag.drop_onto_target(), Some(2));
    rt.pointer_up(x2, y0);
    rt.frame(DT);
    rt.settle_all();
    rt.frame(DT);
    assert_eq!(rt.state.drops_onto.len(), 1);
    assert_eq!(rt.state.drops_onto[0].id, "t0");
    assert_eq!(rt.state.drops_onto[0].target_id, "t2");
    assert_eq!(rt.state.drops_onto[0].target_index, 2);

    // 2. Strip allow_drop_onto(false) with tab 1 explicitly opted in via allow_drop_onto(true).
    rt.update(|s, _| {
        s.strip_allow = false;
        s.opt_out_idx = None;
        s.opt_in_idx = Some(1);
        s.drops_onto.clear();
    });
    rt.frame(DT);
    rt.update(move |s, _| s.drag.set_incoming(Some([x1, y0])));
    rt.frame(DT);
    assert_eq!(rt.state.drag.incoming_target(), Some(1), "lazy >40 strip honors TabItem::allow_drop_onto(true) on incoming");
    rt.update(|s, _| s.drag.set_incoming(None));
    rt.frame(DT);

    rt.pointer_move(x0, y0);
    rt.pointer_down(x0, y0);
    rt.frame(DT);
    rt.pointer_move(x1, y0);
    rt.frame(DT);
    assert_eq!(rt.state.drag.drop_onto_target(), Some(1), "lazy >40 strip honors TabItem::allow_drop_onto(true) in-strip");
    rt.pointer_up(x1, y0);
    rt.frame(DT);
    assert_eq!(rt.state.drops_onto.len(), 1);
    assert_eq!(rt.state.drops_onto[0].target_id, "t1");
}

#[test]
fn drop_onto_clears_outside_cross_axis_bounds_even_without_tear_out() {
    for orientation in [TabOrientation::Horizontal, TabOrientation::Vertical] {
        let vertical = orientation == TabOrientation::Vertical;
        let mut app = DropOntoApp::new(orientation);
        app.tear_out = None;
        app.dwell = Some(Duration::ZERO);
        let mut rt = mount_drop_onto(app);

        let ra = pill_of(&rt, "t-a").rect;
        let rb = pill_of(&rt, "t-b").rect;
        let (ax, ay) = (ra[0] + ra[2] * 0.5, ra[1] + ra[3] * 0.5);
        let (bx, by) = (rb[0] + rb[2] * 0.5, rb[1] + rb[3] * 0.5);
        let (far_x, far_y) = if vertical { (bx + 160.0, by) } else { (bx, by + 100.0) };

        // In-strip drag latches inside strip, then clears as soon as pointer leaves strip cross-axis.
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.frame(DT);
        rt.pointer_move(bx, by);
        rt.frame(DT);
        assert_eq!(rt.state.drag.drop_onto_target(), Some(1), "{orientation:?}: latches inside cross-axis");
        rt.pointer_move(far_x, far_y);
        rt.frame(DT);
        assert_eq!(rt.state.drag.drop_onto_target(), None, "{orientation:?}: clears outside cross-axis bounds");
        rt.pointer_up(far_x, far_y);
        rt.frame(DT);
        assert!(rt.state.drops_onto.is_empty(), "{orientation:?}: releasing outside strip must never merge tabs");

        // Incoming drag outside cross-axis bounds also must not latch drop-onto.
        rt.update(move |s, _| s.drag.set_incoming(Some([far_x, far_y])));
        rt.frame(DT);
        assert_eq!(rt.state.drag.incoming_target(), None, "{orientation:?}: incoming outside cross-axis never latches");
        rt.update(|s, _| s.drag.set_incoming(None));
        rt.frame(DT);
    }
}

#[test]
fn drop_onto_release_revalidates_against_mid_drag_tab_mutations() {
    struct MutApp {
        tabs: Vec<(&'static str, &'static str, bool, Option<bool>)>,
        drag: TabDragState,
        drops_onto: Vec<TabDropOnto>,
    }

    fn view(s: &MutApp, _: &mut rune::Cx<MutApp>) -> El {
        let k = Kit::neutral(true);
        let items = s.tabs.iter().map(|&(id, title, pinned, allow)| {
            let mut item = TabItem::new(id, title).pinned(pinned);
            if let Some(a) = allow {
                item = item.allow_drop_onto(a);
            }
            item
        });
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs(items)
            .viewport_width(Some(420.0))
            .allow_drop_onto(true)
            .drop_onto_dwell(Duration::ZERO)
            .drag_state(&s.drag, |s: &mut MutApp| &mut s.drag)
            .on_drop_onto(|s: &mut MutApp, onto| s.drops_onto.push(onto))
            .build(&k);
        col().size(460.0, 120.0).child(strip)
    }

    let make = || {
        let mut rt = Runtime::new(
            MutApp {
                tabs: vec![
                    ("a", "Alpha", false, None),
                    ("b", "Beta", false, None),
                    ("c", "Gamma", false, None),
                ],
                drag: TabDragState::new(),
                drops_onto: Vec::new(),
            },
            view,
            (460.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(DT);
        let ra = pill_of(&rt, "t-a").rect;
        let rb = pill_of(&rt, "t-b").rect;
        let (ax, ay) = (ra[0] + ra[2] * 0.5, ra[1] + ra[3] * 0.5);
        let bx = rb[0] + rb[2] * 0.5;
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.frame(DT);
        rt.pointer_move(bx, ay);
        rt.frame(DT);
        assert_eq!(rt.state.drag.drop_onto_target(), Some(1));
        (rt, bx, ay)
    };

    // 1. Target tab "b" removed mid-drag ("c" shifts into index 1) -> must NOT drop onto "c".
    let (mut rt, bx, ay) = make();
    rt.update(|s, _| s.tabs.retain(|t| t.0 != "b"));
    rt.frame(DT);
    rt.pointer_up(bx, ay);
    rt.frame(DT);
    assert!(rt.state.drops_onto.is_empty(), "removed target must not deliver wrong-target drop");

    // 2. Target tab "b" opts out mid-drag -> must NOT fire on_drop_onto.
    let (mut rt, bx, ay) = make();
    rt.update(|s, _| s.tabs[1].3 = Some(false));
    rt.frame(DT);
    rt.pointer_up(bx, ay);
    rt.frame(DT);
    assert!(rt.state.drops_onto.is_empty(), "ineligible target must not fire on_drop_onto");

    // 3. Target tab "b" becomes pinned mid-drag (different partition from unpinned "a") -> rejected.
    let (mut rt, bx, ay) = make();
    rt.update(|s, _| {
        let mut b = s.tabs.remove(1);
        b.2 = true;
        s.tabs.insert(0, b);
    });
    rt.frame(DT);
    rt.pointer_up(bx, ay);
    rt.frame(DT);
    assert!(rt.state.drops_onto.is_empty(), "cross-partition mutation must not fire on_drop_onto");

    // 4. Inserting a new tab "x" at index 0 shifts live indices (a: 1, b: 2) -> revalidated indices match!
    let (mut rt, bx, ay) = make();
    rt.update(|s, _| s.tabs.insert(0, ("x", "Extra", false, None)));
    rt.frame(DT);
    rt.pointer_up(bx, ay);
    rt.frame(DT);
    assert_eq!(rt.state.drops_onto.len(), 1);
    assert_eq!(rt.state.drops_onto[0].id, "a");
    assert_eq!(rt.state.drops_onto[0].index, 1);
    assert_eq!(rt.state.drops_onto[0].target_id, "b");
    assert_eq!(rt.state.drops_onto[0].target_index, 2);
}

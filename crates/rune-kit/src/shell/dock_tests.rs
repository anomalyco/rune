use std::cell::Cell;

use rune::{App, AppSpec, Cx, DragPayload, El, Env, Runtime, SharedWindowSpec, col, el, text};

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Pane(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ForeignPayload;

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1.5
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

#[test]
fn dock_axis_round_trips_with_split_axis() {
    assert_eq!(SplitAxis::from(DockAxis::Horizontal), SplitAxis::Horizontal);
    assert_eq!(SplitAxis::from(DockAxis::Vertical), SplitAxis::Vertical);
    assert_eq!(DockAxis::from(SplitAxis::Horizontal), DockAxis::Horizontal);
    assert_eq!(DockAxis::from(SplitAxis::Vertical), DockAxis::Vertical);
}

#[test]
fn dock_drop_preview_positions_each_edge_without_layout_lag() {
    struct PreviewApp(DockEdge);

    fn view(s: &PreviewApp, _: &mut Cx<PreviewApp>) -> El {
        let k = Kit::neutral(true);
        el().key("host").size(400.0, 200.0).child(
            DockDropPreview::new(s.0).key("pv").fraction(0.25).inset(4.0).build(&k),
        )
    }

    let cases = [
        (DockEdge::Left, [0.0, 0.0, 100.0, 200.0]),
        (DockEdge::Right, [300.0, 0.0, 100.0, 200.0]),
        (DockEdge::Top, [0.0, 0.0, 400.0, 50.0]),
        (DockEdge::Bottom, [0.0, 150.0, 400.0, 50.0]),
        (DockEdge::Center, [0.0, 0.0, 400.0, 200.0]),
    ];

    for (edge, expected) in cases {
        let mut rt = Runtime::new(PreviewApp(edge), view, (400.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let pv = find_el(&rt, "pv").expect("preview mounted");
        assert!(
            approx(pv.rect[0], expected[0])
                && approx(pv.rect[1], expected[1])
                && approx(pv.rect[2], expected[2])
                && approx(pv.rect[3], expected[3]),
            "edge {edge:?}: expected {expected:?}, got {:?}",
            pv.rect
        );
        let fill = find_el(&rt, "pv-fill").expect("preview fill mounted");
        assert!(approx(fill.rect[0], expected[0] + 4.0));
        assert!(approx(fill.rect[2], expected[2] - 8.0));
    }
}

#[test]
fn dock_renders_empty_split_maximize_and_restore() {
    struct AppState {
        layout: DockLayout<Pane>,
    }

    fn view(s: &AppState, _: &mut Cx<AppState>) -> El {
        let k = Kit::neutral(true);
        Dock::new(&s.layout, |id| el().key(format!("content-{}", id.0)).child(text(format!("P{}", id.0))))
            .key("ws")
            .pane_key(|id| format!("pane-{}", id.0))
            .empty(el().key("empty-placeholder").child(text("No panes")))
            .build(&k)
    }

    let mut rt = Runtime::new(
        AppState { layout: DockLayout::empty() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(find_el(&rt, "empty-placeholder").is_some());

    rt.update(|s, _| {
        s.layout = DockLayout::single(Pane(1));
        assert_eq!(s.layout.dock_at_leaf(Pane(2), &Pane(1), DockEdge::Right, 0.5), DockOutcome::Inserted);
        assert_eq!(s.layout.dock_at_leaf(Pane(3), &Pane(2), DockEdge::Bottom, 0.5), DockOutcome::Inserted);
    });
    rt.frame(1.0 / 60.0);

    assert!(find_el(&rt, "empty-placeholder").is_none());
    assert!(find_el(&rt, "ws-split-root").is_some());
    assert!(find_el(&rt, "ws-split-1").is_some());
    let p1 = find_el(&rt, "pane-1").expect("pane 1");
    let p2 = find_el(&rt, "pane-2").expect("pane 2");
    let p3 = find_el(&rt, "pane-3").expect("pane 3");
    assert!(approx(p1.rect[2], 299.5));
    assert!(p2.rect[1] < p3.rect[1]);

    // Maximize pane 3: hides siblings and expands to fill the workspace.
    rt.update(|s, _| assert!(s.layout.maximize(Pane(3))));
    rt.frame(2.0 / 60.0);
    assert!(find_el(&rt, "pane-1").is_none());
    assert!(find_el(&rt, "pane-2").is_none());
    let p3_max = find_el(&rt, "pane-3").expect("maximized pane 3");
    assert!(approx(p3_max.rect[2], 600.0) && approx(p3_max.rect[3], 400.0));

    // Restore brings the intact tree back.
    rt.update(|s, _| assert_eq!(s.layout.restore(), Some(Pane(3))));
    rt.frame(3.0 / 60.0);
    assert!(find_el(&rt, "pane-1").is_some());
    assert!(find_el(&rt, "pane-2").is_some());
    assert!(find_el(&rt, "pane-3").is_some());
}

#[test]
fn dock_divider_drag_and_double_press_update_ratios() {
    struct ResizeApp {
        layout: DockLayout<Pane>,
    }

    fn view(s: &ResizeApp, _: &mut Cx<ResizeApp>) -> El {
        let k = Kit::neutral(true);
        Dock::new(&s.layout, |id| el().key(format!("p-{}", id.0)))
            .key("ws")
            .on_ratio_change(|s: &mut ResizeApp, path, ratio| {
                let _ = s.layout.set_ratio(&path, ratio);
            })
            .on_divider_double_press(|s: &mut ResizeApp, path| {
                let _ = s.layout.reset_ratio(&path);
            })
            .build(&k)
    }

    let mut layout = DockLayout::single(Pane(1));
    assert_eq!(layout.dock_at_leaf(Pane(2), &Pane(1), DockEdge::Right, 0.5), DockOutcome::Inserted);
    let mut rt = Runtime::new(ResizeApp { layout }, view, (601.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let (hx, hy) = rt.find("ws-split-root-handle").expect("divider handle");
    rt.pointer_down(hx, hy);
    rt.frame(2.0 / 60.0);
    rt.pointer_move(hx + 120.0, hy);
    rt.frame(3.0 / 60.0);
    rt.pointer_up(hx + 120.0, hy);
    rt.frame(4.0 / 60.0);

    let ratio = rt.state.layout.split_ratio(&[]).expect("root split ratio");
    assert!((ratio - 0.7).abs() < 0.03, "expected ratio ~0.7 after +120px drag, got {ratio}");

    // Double press resets back to 0.5.
    let (hx2, hy2) = rt.find("ws-split-root-handle").expect("divider handle after drag");
    rt.pointer_down(hx2, hy2);
    rt.pointer_up(hx2, hy2);
    rt.frame(5.0 / 60.0);
    rt.pointer_down(hx2, hy2);
    rt.pointer_up(hx2, hy2);
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.layout.split_ratio(&[]), Some(0.5));
}

#[test]
fn dock_hover_uses_live_only_when_unchanged_suppresses_self_drop_and_applies_drop() {
    struct DragApp {
        layout: DockLayout<Pane>,
        hover_events: Vec<Option<DockDropTarget<Pane>>>,
        drops: Vec<(Pane, DockDropTarget<Pane>)>,
    }

    fn view(s: &DragApp, _: &mut Cx<DragApp>) -> El {
        let k = Kit::neutral(true);
        // Deliberately register `on_hover` BEFORE `on_pane_drop` to verify call-order independence.
        Dock::new(&s.layout, |id| {
            let pane_id = *id;
            el().key(format!("handle-{}", id.0))
                .on_drag_payload(move |_: &DragApp| Some(DragPayload::new(pane_id)))
        })
        .key("ws")
        .pane_key(|id| format!("pane-{}", id.0))
        .on_hover(|s: &mut DragApp, target, _| s.hover_events.push(target))
        .on_pane_drop(|s: &mut DragApp, dragged, target, _| {
            s.drops.push((*dragged, target.clone()));
            let _ = s.layout.apply_drop(*dragged, &target, DEFAULT_LEAF_SPLIT_RATIO);
        })
        .build(&k)
    }

    let mut layout = DockLayout::single(Pane(1));
    assert_eq!(layout.dock_at_leaf(Pane(2), &Pane(1), DockEdge::Right, 0.5), DockOutcome::Inserted);
    let mut rt = Runtime::new(
        DragApp { layout, hover_events: Vec::new(), drops: Vec::new() },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Start dragging Pane(1) within Pane(1) itself: self-drop preview must stay suppressed.
    rt.pointer_down(80.0, 100.0);
    rt.pointer_move(110.0, 100.0);
    rt.frame(2.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert!(find_el(&rt, "ws-preview").is_none());
    assert!(rt.state.hover_events.is_empty());

    // Move onto Pane(2)'s Bottom edge (x=300, y=180): preview mounts and hover_events gets Some.
    rt.pointer_move(300.0, 180.0);
    rt.frame(3.0 / 60.0);
    assert!(find_el(&rt, "ws-preview").is_some());
    assert_eq!(
        rt.state.hover_events.last(),
        Some(&Some(DockDropTarget::Leaf { pane: Pane(2), edge: DockEdge::Bottom }))
    );

    // Move slightly inside the SAME zone (Pane(2) Bottom): must take tx.live_only() with 0 extra hover callbacks.
    let skips_before = rt.live_only_events();
    let hovers_before = rt.state.hover_events.len();
    rt.pointer_move(305.0, 182.0);
    rt.frame(4.0 / 60.0);
    assert!(rt.live_only_events() > skips_before, "expected tx.live_only() for unchanged zone");
    assert_eq!(rt.state.hover_events.len(), hovers_before);
    assert!(rt.live_only_warnings().is_empty(), "warnings: {:?}", rt.live_only_warnings());

    // Release on Pane(2)'s Bottom edge: layout splits vertically [Pane(2) / Pane(1)].
    rt.pointer_up(305.0, 182.0);
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.drops.len(), 1);
    assert_eq!(rt.state.hover_events.last(), Some(&None), "Dock::on_hover must emit None via terminal Leave after drop");
    assert_eq!(rt.state.layout.panes(), vec![&Pane(2), &Pane(1)]);
    assert!(find_el(&rt, "ws-preview").is_none());
    assert!(matches!(
        rt.state.layout.root(),
        Some(DockNode::Split { axis: DockAxis::Vertical, .. })
    ));

    // Self-drop Pane(2) onto itself does NOT fire on_pane_drop.
    let p2_rect = find_el(&rt, "pane-2").expect("pane 2").rect;
    let sx = p2_rect[0] + 40.0;
    let sy = p2_rect[1] + 40.0;
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx + 25.0, sy);
    rt.frame(6.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert!(find_el(&rt, "ws-preview").is_none());
    rt.pointer_up(sx + 25.0, sy);
    rt.frame(7.0 / 60.0);
    assert_eq!(rt.state.drops.len(), 1, "self-drop must not invoke on_pane_drop");
}

#[test]
fn dock_outer_edge_band_and_accepts_payload_filter() {
    struct OuterApp {
        layout: DockLayout<Pane>,
        allow: bool,
        last_target: Option<DockDropTarget<Pane>>,
    }

    fn view(s: &OuterApp, _: &mut Cx<OuterApp>) -> El {
        let k = Kit::neutral(true);
        col().size(400.0, 240.0).children([
            el().key("foreign-src")
                .size(100.0, 40.0)
                .on_drag_payload(|_: &OuterApp| Some(DragPayload::new(ForeignPayload))),
            el().key("pane-src")
                .size(100.0, 40.0)
                .on_drag_payload(|_: &OuterApp| Some(DragPayload::new(Pane(9)))),
            el().size(400.0, 160.0).child(
                Dock::new(&s.layout, |id| el().key(format!("p-{}", id.0)))
                    .key("ws")
                    .outer_edge_band(20.0)
                    .outer_edge_fraction(0.25)
                    .accepts_payload(|s: &OuterApp, _| s.allow)
                    .on_pane_drop(|s: &mut OuterApp, dragged, target, _| {
                        let ratio = DockZoneConfig::new().outer_edge_fraction(0.25).split_ratio_for(&target);
                        s.last_target = Some(target.clone());
                        let _ = s.layout.apply_drop(*dragged, &target, ratio);
                    })
                    .build(&k),
            ),
        ])
    }

    let mut layout = DockLayout::single(Pane(1));
    assert_eq!(layout.dock_at_leaf(Pane(2), &Pane(1), DockEdge::Right, 0.5), DockOutcome::Inserted);
    let mut rt = Runtime::new(
        OuterApp { layout, allow: true, last_target: None },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Foreign payload is rejected by typed on_pane_drop.
    let (fx, fy) = rt.find("foreign-src").expect("foreign src");
    rt.pointer_down(fx, fy);
    rt.pointer_move(200.0, 232.0);
    rt.frame(1.0 / 60.0);
    assert!(find_el(&rt, "ws-preview").is_none());
    rt.pointer_up(200.0, 232.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.last_target, None);

    // Custom accepts_payload returning false blocks Pane payload too.
    rt.update(|s, _| s.allow = false);
    let (px, py) = rt.find("pane-src").expect("pane src");
    rt.pointer_down(px, py);
    rt.pointer_move(200.0, 232.0);
    rt.frame(3.0 / 60.0);
    assert!(find_el(&rt, "ws-preview").is_none());
    rt.pointer_up(200.0, 232.0);
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.last_target, None);

    // Re-enabling allow permits dropping Pane(9) onto the bottom outer edge band.
    rt.update(|s, _| s.allow = true);
    rt.pointer_down(px, py);
    rt.pointer_move(200.0, 232.0);
    rt.frame(5.0 / 60.0);
    assert!(find_el(&rt, "ws-preview").is_some());
    rt.pointer_up(200.0, 232.0);
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.last_target, Some(DockDropTarget::Outer(DockEdge::Bottom)));
    assert_eq!(rt.state.layout.panes(), vec![&Pane(1), &Pane(2), &Pane(9)]);
    assert!((rt.state.layout.split_ratio(&[]).unwrap() - 0.75).abs() < 1e-6);
}

#[test]
fn dock_shared_window_hover_is_local_only_and_cross_window_drop_moves_last_pane() {
    thread_local! {
        static MAIN_BUILDS: Cell<u32> = const { Cell::new(0) };
    }

    struct SharedWorkspace {
        main: DockLayout<Pane>,
        secondary: DockLayout<Pane>,
    }

    fn win_view(s: &SharedWorkspace, cx: &mut Cx<SharedWorkspace>) -> El {
        let is_main = cx.window_key() != Some("b");
        if is_main {
            MAIN_BUILDS.with(|c| c.set(c.get() + 1));
        }
        let k = Kit::neutral(true);
        let layout = if is_main { &s.main } else { &s.secondary };
        Dock::new(layout, |id| {
            let pid = *id;
            el().key(format!("drag-{}", id.0))
                .on_drag_payload(move |_: &SharedWorkspace| Some(DragPayload::new(pid)))
        })
        .key(if is_main { "main-dock" } else { "b-dock" })
        .pane_key(|id| format!("pane-{}", id.0))
        .on_pane_drop(move |s: &mut SharedWorkspace, dragged, target, _| {
            if is_main {
                let _ = s.secondary.remove(dragged);
                let _ = s.main.apply_drop(*dragged, &target, DEFAULT_LEAF_SPLIT_RATIO);
            } else {
                let _ = s.main.remove(dragged);
                let _ = s.secondary.apply_drop(*dragged, &target, DEFAULT_LEAF_SPLIT_RATIO);
            }
        })
        .build(&k)
    }

    MAIN_BUILDS.with(|c| c.set(0));
    let mut app = App::new(AppSpec::new(
        "Main",
        (300.0, 200.0),
        || SharedWorkspace {
            main: DockLayout::single(Pane(7)),
            secondary: DockLayout::empty(),
        },
        win_view,
    ));
    let _b = app.shared_window(SharedWindowSpec::new("b", "Secondary", (300.0, 200.0), win_view));
    let mut rt = app.headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.set_window_pixels(Some((0, 0)));
    rt.frame(0.0);
    rt.with_window("b", |w| {
        w.set_window_pixels(Some((400, 0)));
        w.frame(0.0);
    })
    .unwrap();

    // Start dragging the sole pane from Main.
    rt.pointer_down(100.0, 100.0);
    rt.pointer_move(130.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());

    // Hover into empty Secondary window: Secondary shows preview, while Main does NOT rebuild
    // because Dock::on_payload_hover marks preview transitions `tx.local_only()`.
    let main_builds_before = MAIN_BUILDS.with(Cell::get);
    rt.with_window("b", |w| {
        w.pointer_move(150.0, 100.0);
        w.frame(2.0 / 60.0);
        assert!(
            w.elements().into_iter().any(|e| e.key.as_deref() == Some("b-dock-preview")),
            "secondary empty dock should show preview overlay"
        );
    })
    .unwrap();
    rt.frame(2.0 / 60.0);
    assert_eq!(
        MAIN_BUILDS.with(Cell::get),
        main_builds_before,
        "hover preview in window b must stay local_only and not rebuild peer window main"
    );

    // Drop into Secondary: terminal Leave leaves `tx` unrestricted so the shared-state drop
    // commits across BOTH windows (Main becomes empty, Secondary receives Pane(7)).
    rt.with_window("b", |w| {
        w.pointer_up(150.0, 100.0);
        w.frame(3.0 / 60.0);
        assert!(w.elements().into_iter().any(|e| e.key.as_deref() == Some("pane-7")));
        assert!(!w.elements().into_iter().any(|e| e.key.as_deref() == Some("b-dock-preview")));
    })
    .unwrap();
    rt.frame(3.0 / 60.0);
    assert!(rt.state.main.is_empty(), "main layout should now have an empty root");
    assert_eq!(rt.state.secondary.panes(), vec![&Pane(7)]);
    assert!(MAIN_BUILDS.with(Cell::get) > main_builds_before, "main window must rebuild on shared drop");
    assert!(find_el(&rt, "pane-7").is_none(), "main window should have rebuilt and dropped pane-7");
}
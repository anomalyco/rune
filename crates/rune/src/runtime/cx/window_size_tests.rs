use std::cell::Cell;

use super::*;
use crate::{App, AppSpec, Env, Runtime, col, el, memo, oklch, row, text};

fn has_live_key<S>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn find_tree_node<'a>(tree: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    tree["elements"]
        .as_array()?
        .iter()
        .find(|el| el.get("key").and_then(serde_json::Value::as_str) == Some(key))
}

#[test]
fn first_frame_reports_exact_initial_size_and_resize_rebuilds_immediately() {
    struct State {
        seen: Cell<(f32, f32)>,
        views: Cell<u32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let size = cx.window_size();
        s.seen.set(size);
        let narrow = size.0 < 600.0;
        let mut r = row().key("root").w_full().h_full()
            .child(el().key("left-pane").w(200.0).h_full())
            .child(el().key("stage").grow(1.0).h_full());
        if narrow {
            r = r.child(text("collapsed").key("collapsed-note"));
        } else {
            r = r.child(el().key("right-pane").w(200.0).h_full());
        }
        r
    }

    let mut rt = Runtime::new(
        State { seen: Cell::new((0.0, 0.0)), views: Cell::new(0) },
        view,
        (800.0, 870.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1, "initial frame builds once");
    assert_eq!(rt.state.seen.get(), (800.0, 870.0));
    assert!(has_live_key(&rt, "right-pane"));
    assert!(!has_live_key(&rt, "collapsed-note"));

    // Resize below threshold: the very first post-resize frame must render the narrow layout
    // with zero stale-width frame.
    rt.set_viewport((400.0, 870.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2, "resize rebuilds a view that read Cx::window_size");
    assert_eq!(rt.state.seen.get(), (400.0, 870.0));
    assert!(!has_live_key(&rt, "right-pane"));
    assert!(has_live_key(&rt, "collapsed-note"));

    // Resize back above threshold: wide layout returns on the very first frame.
    rt.set_viewport((800.0, 870.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3);
    assert_eq!(rt.state.seen.get(), (800.0, 870.0));
    assert!(has_live_key(&rt, "right-pane"));
    assert!(!has_live_key(&rt, "collapsed-note"));
}

#[test]
fn first_frame_narrow_after_pre_frame_viewport_renders_narrow_on_pass_one() {
    struct State {
        seen: Cell<(f32, f32)>,
        views: Cell<u32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let size = cx.window_size();
        s.seen.set(size);
        col().w_full().h_full().child(el().key(if size.0 < 600.0 { "narrow" } else { "wide" }).w(10.0).h(10.0))
    }

    let mut rt = Runtime::new(
        State { seen: Cell::new((0.0, 0.0)), views: Cell::new(0) },
        view,
        (1200.0, 870.0),
        Env::new(true, 1.0),
    );
    // Host reports actual narrow window size before the first frame.
    rt.set_viewport((480.0, 870.0), 2.0);
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.state.seen.get(), (480.0, 870.0));
    assert!(has_live_key(&rt, "narrow"));
    assert!(!has_live_key(&rt, "wide"));
}

#[test]
fn zoom_scales_window_size_in_same_commit_and_on_resize() {
    struct State {
        zoom: f32,
        seen: Cell<(f32, f32)>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(s.zoom);
        let size = cx.window_size();
        s.seen.set(size);
        el().key(if size.0 < 450.0 { "narrow" } else { "wide" }).w(10.0).h(10.0)
    }

    let mut rt = Runtime::new(
        State { zoom: 2.0, seen: Cell::new((0.0, 0.0)) },
        view,
        (800.0, 870.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.seen.get(), (400.0, 435.0));
    assert!(has_live_key(&rt, "narrow"), "zoomed view width 400 lands in the initial commit");

    rt.set_viewport((1000.0, 870.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen.get(), (500.0, 435.0));
    assert!(has_live_key(&rt, "wide"), "resize updates zoomed window_size on the first frame");
}

#[test]
fn memo_reading_window_size_invalidates_on_resize_while_unrelated_memo_reuses() {
    struct State {
        tick: u32,
        responsive_builds: Cell<u32>,
        static_builds: Cell<u32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let _ = s.tick;
        // Note: the outer view does NOT call cx.window_size() directly; only the
        // responsive memo does, testing both memo invalidation and replayed-read propagation.
        col().w_full().h_full()
            .child(memo("responsive", 0u32, || {
                s.responsive_builds.set(s.responsive_builds.get() + 1);
                let (w, _) = cx.window_size();
                let mode = if w < 600.0 { "narrow" } else { "wide" };
                col().child(text(mode).key(mode))
            }))
            .child(memo("static", 0u32, || {
                s.static_builds.set(s.static_builds.get() + 1);
                text("constant")
            }))
    }

    let mut rt = Runtime::new(
        State { tick: 0, responsive_builds: Cell::new(0), static_builds: Cell::new(0) },
        view,
        (800.0, 870.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.responsive_builds.get(), 1);
    assert_eq!(rt.state.static_builds.get(), 1);
    assert!(has_live_key(&rt, "wide"));

    // Unrelated commit at the same window size reuses both memos and replays the window_size read.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.responsive_builds.get(), 1);
    assert_eq!(rt.state.static_builds.get(), 1);

    // Resizing rebuilds the view and the responsive memo immediately, while keeping the static memo.
    rt.set_viewport((400.0, 870.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.responsive_builds.get(), 2, "memo reading Cx::window_size rebuilds on resize");
    assert_eq!(rt.state.static_builds.get(), 1, "unrelated memo stays cached across resize");
    assert!(has_live_key(&rt, "narrow"));
    assert!(!has_live_key(&rt, "wide"));
}

#[test]
fn views_not_reading_window_size_keep_fast_relayout_when_read_stops() {
    struct State {
        responsive: bool,
        views: Cell<u32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let label = if s.responsive && cx.window_size().0 < 600.0 { "narrow" } else { "wide" };
        col().w_full().h_full().child(text(label).key("mode"))
    }

    let mut rt = Runtime::new(
        State { responsive: true, views: Cell::new(0) },
        view,
        (800.0, 870.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);

    rt.set_viewport((500.0, 870.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);

    // Stop reading Cx::window_size: subsequent resizes return to fast Relayout without running view.
    rt.update(|s, _| s.responsive = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3);

    rt.set_viewport((900.0, 870.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3, "no view rebuild on resize once Cx::window_size is no longer read");
}

#[test]
fn retype_and_absorb_propagate_window_size_read_and_step_viewport_rebuilds() {
    struct State {
        seen: Cell<(f32, f32)>,
        views: Cell<u32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let sub = cx.retype::<()>();
        let size = sub.window_size();
        s.seen.set(size);
        cx.absorb(sub);
        el().key(if size.0 < 600.0 { "narrow" } else { "wide" }).w(10.0).h(10.0)
    }

    let mut rt = Runtime::new(
        State { seen: Cell::new((0.0, 0.0)), views: Cell::new(0) },
        view,
        (800.0, 870.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(has_live_key(&rt, "wide"));

    rt.step_viewport((450.0, 870.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2, "retyped read + step_viewport still triggers rebuild");
    assert_eq!(rt.state.seen.get(), (450.0, 870.0));
    assert!(has_live_key(&rt, "narrow"));
}

#[test]
fn web_document_page_mode_reports_layout_viewport_height_not_overscan_band() {
    struct State {
        seen: Cell<(f32, f32)>,
        views: Cell<u32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        s.seen.set(cx.window_size());
        col().w_full().child(el().key("doc").w_full().h(2000.0))
    }

    let mut rt = Runtime::new(
        State { seen: Cell::new((0.0, 0.0)), views: Cell::new(0) },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.set_band(1800.0, 600.0);
    rt.set_viewport((800.0, 1800.0), 1.0);
    rt.frame(0.0);
    assert_eq!(rt.state.seen.get(), (800.0, 600.0), "reports layout viewport height, not overscan band");
    let after_init = rt.state.views.get();

    // Changing only the overscan band keeps the layout viewport height unchanged and does not rebuild.
    rt.set_band(1600.0, 600.0);
    rt.set_viewport((800.0, 1600.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), after_init, "band-only change does not rebuild");

    // Changing the layout viewport height rebuilds with the new height.
    rt.set_band(1600.0, 500.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), after_init + 1);
    assert_eq!(rt.state.seen.get(), (800.0, 500.0));
}

#[test]
fn headless_snap_and_tree_at_size_without_settle_renders_narrow_layout_on_frame_0() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    fn view(_: &(), cx: &mut Cx<()>) -> El {
        let (w, h) = cx.window_size();
        let narrow = w <= 800.0;
        let bg = if narrow { oklch(0.75, 0.2, 145.0) } else { oklch(0.65, 0.22, 25.0) };
        let mut root = row().key("root").w(w).h(h).fill(bg)
            .child(el().key("left-pane").w(200.0).h_full())
            .child(el().key("stage").grow(1.0).h_full());
        if narrow {
            root = root.child(el().key("collapsed-note").w(120.0).h(24.0));
        } else {
            root = root.child(el().key("right-pane").w(240.0).h_full());
        }
        root
    }

    let dir = std::env::temp_dir().join(format!("rune-cx-window-size-e2e-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let snap = dir.join("narrow.png");
    let tree = dir.join("narrow.json");

    // App opens with a wide default size (1200x870), but headless --size 800x870 overrides it.
    // Crucially, --settle is NOT passed: pass 1 must already see (800.0, 870.0).
    let spec = AppSpec::new("window-size-e2e", (1200.0, 870.0), || (), view);
    let argv: Vec<String> = vec![
        "--snap".into(), snap.to_string_lossy().into_owned(),
        "--tree".into(), tree.to_string_lossy().into_owned(),
        "--size".into(), "800x870".into(),
        "--scale".into(), "1".into(),
    ];
    crate::tooling::headless(App::new(spec), crate::tooling::Args::parse_from(argv));

    let img = crate::tooling::test_png::open(&snap).unwrap();
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(json["t"].as_f64(), Some(0.0));
    assert_eq!(img.dimensions(), (800, 870));
    assert!(find_tree_node(&json, "collapsed-note").is_some(), "narrow layout rendered on pass 1 without --settle");
    assert!(find_tree_node(&json, "right-pane").is_none(), "wide side pane collapsed on pass 1 without --settle");
    let px = img.get_pixel(400, 435).0;
    assert!(px[1] > 150 && px[0] < 120, "narrow green fill painted on frame 0 without --settle: {px:?}");
}

fn assert_instances_and_layout_identical<S>(a: &Runtime<S>, b: &Runtime<S>, label: &str) {
    let a_bytes: &[u8] = bytemuck::cast_slice(a.instances());
    let b_bytes: &[u8] = bytemuck::cast_slice(b.instances());
    assert_eq!(a_bytes, b_bytes, "{label}: paint instances must be bit-identical");

    let a_els = a.elements();
    let b_els = b.elements();
    assert_eq!(a_els.len(), b_els.len(), "{label}: element count mismatch");
    for (i, (ea, eb)) in a_els.iter().zip(b_els.iter()).enumerate() {
        assert_eq!(ea.path, eb.path, "{label}: path mismatch at element {i}");
        assert_eq!(ea.key, eb.key, "{label}: key mismatch at element {i}");
        assert_eq!(
            ea.rect.map(f32::to_bits),
            eb.rect.map(f32::to_bits),
            "{label}: rect mismatch at element {i} ({:?})",
            ea.path,
        );
    }
}

#[test]
fn window_width_skips_view_rebuild_on_height_drag_with_bit_identical_instances_and_rebuilds_on_width() {
    struct State {
        use_width_only: bool,
        views: Cell<u32>,
        seen_w: Cell<f32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let w = if s.use_width_only { cx.window_width() } else { cx.window_size().0 };
        s.seen_w.set(w);
        let mut feed = col().key("feed").grow(1.0).h_full().gap(8.0).padding(12.0);
        for i in 0..8 {
            feed = feed.child(
                el().key(format!("card-{i}"))
                    .w_full()
                    .h(48.0)
                    .fill(oklch(0.82, 0.04, (i * 35) as f32))
                    .child(text(format!("Card {i}")).key(format!("lbl-{i}"))),
            );
        }
        if w >= 600.0 {
            row().key("root").w_full().h_full()
                .child(el().key("sidebar").w(200.0).h_full().fill(oklch(0.25, 0.02, 240.0)))
                .child(feed)
        } else {
            col().key("root").w_full().h_full().child(feed)
        }
    }

    let make = |use_width_only| {
        let mut rt = Runtime::new(
            State { use_width_only, views: Cell::new(0), seen_w: Cell::new(0.0) },
            view,
            (800.0, 840.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    let mut rt_width = make(true);
    let mut rt_full = make(false);
    assert_eq!(rt_width.state.views.get(), 1);
    assert_eq!(rt_width.state.seen_w.get(), 800.0);
    assert!(has_live_key(&rt_width, "sidebar"));
    assert_instances_and_layout_identical(&rt_width, &rt_full, "initial");

    let (rebuilds0, relayouts0) = (rt_width.stats.rebuilds, rt_width.stats.relayouts);
    let heights = [820.0, 800.0, 760.0, 720.0, 680.0, 640.0, 700.0, 760.0, 800.0, 840.0];
    for (step, &h) in heights.iter().enumerate() {
        rt_width.set_viewport((800.0, h), 1.0);
        rt_full.set_viewport((800.0, h), 1.0);
        rt_width.frame(1.0 / 60.0);
        rt_full.frame(1.0 / 60.0);
        assert_instances_and_layout_identical(&rt_width, &rt_full, &format!("height step {step} (h={h})"));
    }

    assert_eq!(rt_width.state.views.get(), 1, "pure height drag must not re-run width-only view");
    assert_eq!(rt_width.stats.rebuilds, rebuilds0, "pure height drag must record 0 rebuilds");
    assert_eq!(
        rt_width.stats.relayouts,
        relayouts0 + heights.len() as u64,
        "each height change must run relayout",
    );
    assert_eq!(rt_full.state.views.get(), 1 + heights.len() as u32);

    // Width resize must rebuild immediately and update responsive layout.
    rt_width.set_viewport((480.0, 840.0), 1.0);
    rt_full.set_viewport((480.0, 840.0), 1.0);
    rt_width.frame(1.0 / 60.0);
    rt_full.frame(1.0 / 60.0);
    assert_eq!(rt_width.state.views.get(), 2, "width change must rebuild width-only view");
    assert_eq!(rt_width.stats.rebuilds, rebuilds0 + 1);
    assert_eq!(rt_width.state.seen_w.get(), 480.0);
    assert!(!has_live_key(&rt_width, "sidebar"));
    assert_instances_and_layout_identical(&rt_width, &rt_full, "after width resize");

    // Scale/DPI change must still force a full rebuild even when width in points is unchanged.
    rt_width.set_viewport((480.0, 840.0), 2.0);
    rt_width.frame(1.0 / 60.0);
    assert_eq!(rt_width.state.views.get(), 3, "scale/DPI change must still rebuild");
    assert_eq!(rt_width.stats.rebuilds, rebuilds0 + 2);
}

#[test]
fn window_height_skips_view_rebuild_on_width_resize_and_rebuilds_on_height() {
    struct State {
        use_height_only: bool,
        views: Cell<u32>,
        seen_h: Cell<f32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let h = if s.use_height_only { cx.window_height() } else { cx.window_size().1 };
        s.seen_h.set(h);
        let mode = if h < 600.0 { "short" } else { "tall" };
        col().key("root").w_full().h_full()
            .child(el().key(mode).w_full().grow(1.0).fill(oklch(0.6, 0.1, 180.0)))
            .child(el().key("footer").w_full().h(32.0).fill(oklch(0.3, 0.05, 180.0)))
    }

    let make = |use_height_only| {
        let mut rt = Runtime::new(
            State { use_height_only, views: Cell::new(0), seen_h: Cell::new(0.0) },
            view,
            (800.0, 840.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    let mut rt_height = make(true);
    let mut rt_full = make(false);
    assert_eq!(rt_height.state.seen_h.get(), 840.0);
    assert!(has_live_key(&rt_height, "tall"));
    assert_instances_and_layout_identical(&rt_height, &rt_full, "initial");

    let (rebuilds0, relayouts0) = (rt_height.stats.rebuilds, rt_height.stats.relayouts);
    let widths = [720.0, 640.0, 520.0, 800.0];
    for (step, &w) in widths.iter().enumerate() {
        rt_height.set_viewport((w, 840.0), 1.0);
        rt_full.set_viewport((w, 840.0), 1.0);
        rt_height.frame(1.0 / 60.0);
        rt_full.frame(1.0 / 60.0);
        assert_instances_and_layout_identical(&rt_height, &rt_full, &format!("width step {step} (w={w})"));
    }

    assert_eq!(rt_height.state.views.get(), 1, "pure width resize must not re-run height-only view");
    assert_eq!(rt_height.stats.rebuilds, rebuilds0);
    assert_eq!(rt_height.stats.relayouts, relayouts0 + widths.len() as u64);

    // Height resize must rebuild immediately.
    rt_height.set_viewport((800.0, 500.0), 1.0);
    rt_full.set_viewport((800.0, 500.0), 1.0);
    rt_height.frame(1.0 / 60.0);
    rt_full.frame(1.0 / 60.0);
    assert_eq!(rt_height.state.views.get(), 2, "height change must rebuild height-only view");
    assert_eq!(rt_height.stats.rebuilds, rebuilds0 + 1);
    assert_eq!(rt_height.state.seen_h.get(), 500.0);
    assert!(has_live_key(&rt_height, "short"));
    assert_instances_and_layout_identical(&rt_height, &rt_full, "after height resize");
}

#[test]
fn window_size_and_combined_axis_reads_rebuild_on_either_axis() {
    struct State {
        split_axes: bool,
        views: Cell<u32>,
        seen: Cell<(f32, f32)>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let size = if s.split_axes {
            (cx.window_width(), cx.window_height())
        } else {
            cx.window_size()
        };
        s.seen.set(size);
        col().w_full().h_full().child(el().key("box").size(10.0, 10.0))
    }

    for split_axes in [false, true] {
        let mut rt = Runtime::new(
            State { split_axes, views: Cell::new(0), seen: Cell::new((0.0, 0.0)) },
            view,
            (800.0, 700.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(rt.state.views.get(), 1);
        assert_eq!(rt.state.seen.get(), (800.0, 700.0));

        // Pure height resize rebuilds.
        rt.set_viewport((800.0, 600.0), 1.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.views.get(), 2, "split_axes={split_axes}: height change must rebuild");
        assert_eq!(rt.state.seen.get(), (800.0, 600.0));

        // Pure width resize rebuilds.
        rt.set_viewport((640.0, 600.0), 1.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.views.get(), 3, "split_axes={split_axes}: width change must rebuild");
        assert_eq!(rt.state.seen.get(), (640.0, 600.0));
    }
}

#[test]
fn memo_axis_scoped_window_reads_stay_cached_across_unread_axis_and_replay_axis() {
    // 1. Only a memo reads `cx.window_width()`: reusing it replays width-only so height resizes stay on Relayout.
    struct WidthOnlyMemoState {
        tick: u32,
        views: Cell<u32>,
        memo_builds: Cell<u32>,
    }

    fn width_only_memo_view(s: &WidthOnlyMemoState, cx: &mut Cx<WidthOnlyMemoState>) -> El {
        let _ = s.tick;
        s.views.set(s.views.get() + 1);
        col().w_full().h_full().child(memo("width-only", 0u32, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            let mode = if cx.window_width() < 600.0 { "narrow" } else { "wide" };
            col().child(el().key(mode).size(20.0, 20.0))
        }))
    }

    let mut rt = Runtime::new(
        WidthOnlyMemoState { tick: 0, views: Cell::new(0), memo_builds: Cell::new(0) },
        width_only_memo_view,
        (800.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!((rt.state.views.get(), rt.state.memo_builds.get()), (1, 1));
    assert!(has_live_key(&rt, "wide"));

    // Unrelated state commit reuses the memo and replays width-only (not height).
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.views.get(), rt.state.memo_builds.get()), (2, 1));

    // Pure height resize stays on Relayout (0 view rebuilds, memo stays cached).
    let relayouts0 = rt.stats.relayouts;
    rt.set_viewport((800.0, 520.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2, "replayed width-only memo must not rebuild on height resize");
    assert_eq!(rt.state.memo_builds.get(), 1);
    assert_eq!(rt.stats.relayouts, relayouts0 + 1);

    // Width resize rebuilds the view and invalidates the width memo.
    rt.set_viewport((480.0, 520.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.views.get(), rt.state.memo_builds.get()), (3, 2));
    assert!(has_live_key(&rt, "narrow"));

    // 2. Sibling width and height memos invalidate independently on their respective axis.
    struct SplitMemoState {
        w_builds: Cell<u32>,
        h_builds: Cell<u32>,
    }

    fn split_memo_view(s: &SplitMemoState, cx: &mut Cx<SplitMemoState>) -> El {
        col().w_full().h_full()
            .child(memo("by-width", 0u32, || {
                s.w_builds.set(s.w_builds.get() + 1);
                col().child(el().key(if cx.window_width() < 600.0 { "w-narrow" } else { "w-wide" }).size(10.0, 10.0))
            }))
            .child(memo("by-height", 0u32, || {
                s.h_builds.set(s.h_builds.get() + 1);
                col().child(el().key(if cx.window_height() < 600.0 { "h-short" } else { "h-tall" }).size(10.0, 10.0))
            }))
    }

    let mut split = Runtime::new(
        SplitMemoState { w_builds: Cell::new(0), h_builds: Cell::new(0) },
        split_memo_view,
        (800.0, 700.0),
        Env::new(true, 1.0),
    );
    split.frame(0.0);
    assert_eq!((split.state.w_builds.get(), split.state.h_builds.get()), (1, 1));

    // Height resize rebuilds only the height memo; width memo stays cached.
    split.set_viewport((800.0, 500.0), 1.0);
    split.frame(1.0 / 60.0);
    assert_eq!((split.state.w_builds.get(), split.state.h_builds.get()), (1, 2));
    assert!(has_live_key(&split, "w-wide"));
    assert!(has_live_key(&split, "h-short"));

    // Width resize rebuilds only the width memo; height memo stays cached.
    split.set_viewport((480.0, 500.0), 1.0);
    split.frame(1.0 / 60.0);
    assert_eq!((split.state.w_builds.get(), split.state.h_builds.get()), (2, 2));
    assert!(has_live_key(&split, "w-narrow"));
    assert!(has_live_key(&split, "h-short"));
}

#[test]
fn retained_region_preserves_axis_reads_and_upgrades_on_splice() {
    struct State {
        region: crate::RetainedRegion,
        phase: u32,
        read_height: bool,
        views: Cell<u32>,
        panel_builds: Cell<u32>,
        seen_panel_h: Cell<f32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let w = cx.window_width();
        let mode = if w < 600.0 { "narrow" } else { "wide" };
        let panel = s
            .region
            .view("panel", |s: &State, cx: &mut Cx<State>| {
                s.panel_builds.set(s.panel_builds.get() + 1);
                let label = if s.read_height {
                    let h = cx.window_height();
                    s.seen_panel_h.set(h);
                    format!("p{}-h{:.0}", s.phase, h)
                } else {
                    format!("p{}", s.phase)
                };
                el().key("panel-body")
                    .w_full()
                    .h_full()
                    .fill(oklch(0.35, 0.04, 210.0))
                    .child(text(label).key("panel-lbl"))
            })
            .size(200.0, 40.0);
        col().key("root")
            .w_full()
            .h_full()
            .child(el().key(mode).w_full().h(24.0).fill(oklch(0.5, 0.08, 120.0)))
            .child(panel)
    }

    let make = || {
        let mut rt = Runtime::new(
            State {
                region: crate::RetainedRegion::new(),
                phase: 0,
                read_height: false,
                views: Cell::new(0),
                panel_builds: Cell::new(0),
                seen_panel_h: Cell::new(0.0),
            },
            view,
            (800.0, 700.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    let mut rt_iso = make();
    let mut rt_full = make();
    assert_eq!((rt_iso.state.views.get(), rt_iso.state.panel_builds.get()), (1, 1));

    // Pure height resize stays on Relayout and refreshes retained env stamp cleanly.
    let relayouts0 = rt_iso.stats.relayouts;
    rt_iso.set_viewport((800.0, 540.0), 1.0);
    rt_full.set_viewport((800.0, 540.0), 1.0);
    rt_iso.frame(1.0 / 60.0);
    rt_full.frame(1.0 / 60.0);
    assert_eq!(rt_iso.state.views.get(), 1);
    assert_eq!(rt_iso.stats.relayouts, relayouts0 + 1);

    // Retained invalidation after height-only Relayout still takes CommitKind::Retained cleanly.
    rt_iso.update_retained(|s, tx| {
        s.phase = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.phase = 1;
        tx.instant();
    });
    rt_iso.frame(1.0 / 60.0);
    rt_full.frame(1.0 / 60.0);
    assert_eq!(rt_iso.state.views.get(), 1, "retained splice must not re-run outer view");
    assert_eq!(rt_iso.state.panel_builds.get(), 2);
    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_instances_and_layout_identical(&rt_iso, &rt_full, "post-relayout retained splice");

    // A follow-up height resize still stays on Relayout because neither view nor region read height.
    let relayouts1 = rt_iso.stats.relayouts;
    rt_iso.set_viewport((800.0, 500.0), 1.0);
    rt_iso.frame(1.0 / 60.0);
    assert_eq!(rt_iso.state.views.get(), 1);
    assert_eq!(rt_iso.stats.relayouts, relayouts1 + 1);

    // Now the retained splice itself reads `cx.window_height()`, upgrading the axis mask.
    rt_iso.update_retained(|s, tx| {
        s.read_height = true;
        tx.instant();
        s.region.invalidate();
    });
    rt_iso.frame(1.0 / 60.0);
    assert_eq!(rt_iso.state.views.get(), 1);
    assert_eq!(rt_iso.state.panel_builds.get(), 3);
    assert_eq!(rt_iso.retained_stats().splices, 2);
    assert_eq!(rt_iso.state.seen_panel_h.get(), 500.0);

    // Next pure height resize must now trigger a full rebuild so the retained region gets the new height.
    rt_iso.set_viewport((800.0, 420.0), 1.0);
    rt_iso.frame(1.0 / 60.0);
    assert_eq!(rt_iso.state.views.get(), 2, "height read during retained splice must trigger rebuild on height resize");
    assert_eq!(rt_iso.state.panel_builds.get(), 4);
    assert_eq!(rt_iso.state.seen_panel_h.get(), 420.0);

    // Switching the retained region back off height on an isolated splice must drop its stale height bit
    // so subsequent pure height resizes return to fast Relayout without re-running the outer view.
    rt_iso.update_retained(|s, tx| {
        s.read_height = false;
        s.phase = 2;
        tx.instant();
        s.region.invalidate();
    });
    rt_iso.frame(1.0 / 60.0);
    assert_eq!(rt_iso.state.views.get(), 2);
    assert_eq!(rt_iso.state.panel_builds.get(), 5);
    assert_eq!(rt_iso.retained_stats().splices, 3);

    let relayouts2 = rt_iso.stats.relayouts;
    rt_iso.set_viewport((800.0, 380.0), 1.0);
    rt_iso.frame(1.0 / 60.0);
    assert_eq!(rt_iso.state.views.get(), 2, "dropping height read in retained splice must restore Relayout on height resize");
    assert_eq!(rt_iso.stats.relayouts, relayouts2 + 1);
}

#[test]
fn fitted_overlay_schedules_rebuild_only_when_observed_axis_changes() {
    struct State {
        read_width: bool,
        views: Cell<u32>,
        seen_w: Cell<f32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let key = if s.read_width {
            let w = cx.window_width();
            s.seen_w.set(w);
            if w < 350.0 { "narrow" } else { "wide" }
        } else {
            "static"
        };
        col().key("root").child(el().key(key).size(120.0, 48.0))
    }

    let mut rt = Runtime::new(
        State { read_width: true, views: Cell::new(0), seen_w: Cell::new(0.0) },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().host.native_overlay = true;
    rt.core_mut().host.content_sizing = crate::ContentSizing::Fit;
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.state.seen_w.get(), 400.0);
    assert!(has_live_key(&rt, "wide"));

    // Changing only the unread fitted height must not schedule a commit or rebuild.
    let relayouts0 = rt.stats.relayouts;
    rt.set_viewport((400.0, 260.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1, "unread fitted height must not rebuild width-only overlay");
    assert_eq!(rt.stats.relayouts, relayouts0, "unread fitted height must not schedule relayout");

    // Changing the observed fitted width must schedule a commit and rebuild immediately.
    rt.set_viewport((300.0, 260.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2, "observed fitted width change must schedule rebuild");
    assert_eq!(rt.state.seen_w.get(), 300.0);
    assert!(has_live_key(&rt, "narrow"));

    // A fitted overlay that reads no window axis still skips relayout/rebuild on fitted size updates.
    let mut plain = Runtime::new(
        State { read_width: false, views: Cell::new(0), seen_w: Cell::new(0.0) },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    plain.core_mut().host.native_overlay = true;
    plain.core_mut().host.content_sizing = crate::ContentSizing::Fit;
    plain.frame(0.0);
    assert_eq!(plain.state.views.get(), 1);
    let plain_relayouts = plain.stats.relayouts;
    plain.set_viewport((300.0, 260.0), 1.0);
    plain.frame(1.0 / 60.0);
    assert_eq!(plain.state.views.get(), 1, "fitted overlay without window-axis reads stays idle");
    assert_eq!(plain.stats.relayouts, plain_relayouts);
}

#[test]
fn retype_absorb_and_web_page_mode_respect_axis_scoped_reads() {
    // 1. `retype` + `absorb` keeps width-only tracking exact.
    struct RetypeState {
        views: Cell<u32>,
        seen_w: Cell<f32>,
    }

    fn retype_view(s: &RetypeState, cx: &mut Cx<RetypeState>) -> El {
        s.views.set(s.views.get() + 1);
        let sub = cx.retype::<()>();
        s.seen_w.set(sub.window_width());
        cx.absorb(sub);
        el().key("root").w_full().h_full()
    }

    let mut rt = Runtime::new(
        RetypeState { views: Cell::new(0), seen_w: Cell::new(0.0) },
        retype_view,
        (800.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);

    rt.step_viewport((800.0, 520.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1, "retyped width-only read stays on Relayout for height step");

    rt.step_viewport((520.0, 520.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2, "retyped width-only read rebuilds on width step");
    assert_eq!(rt.state.seen_w.get(), 520.0);

    // 2. Web document page mode: `set_band` layout-height change rebuilds height readers, not width-only readers.
    struct PageState {
        read_height: bool,
        views: Cell<u32>,
        seen: Cell<f32>,
    }

    fn page_view(s: &PageState, cx: &mut Cx<PageState>) -> El {
        s.views.set(s.views.get() + 1);
        s.seen.set(if s.read_height { cx.window_height() } else { cx.window_width() });
        col().w_full().child(el().key("doc").w_full().h(2000.0))
    }

    let mut page_w = Runtime::new(
        PageState { read_height: false, views: Cell::new(0), seen: Cell::new(0.0) },
        page_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    page_w.page_mode();
    page_w.set_band(1800.0, 600.0);
    page_w.set_viewport((800.0, 1800.0), 1.0);
    page_w.frame(0.0);
    let w_after_init = page_w.state.views.get();
    page_w.set_band(1800.0, 480.0);
    page_w.frame(1.0 / 60.0);
    assert_eq!(page_w.state.views.get(), w_after_init, "width-only web document ignores layout height change");

    let mut page_h = Runtime::new(
        PageState { read_height: true, views: Cell::new(0), seen: Cell::new(0.0) },
        page_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    page_h.page_mode();
    page_h.set_band(1800.0, 600.0);
    page_h.set_viewport((800.0, 1800.0), 1.0);
    page_h.frame(0.0);
    let h_after_init = page_h.state.views.get();
    assert_eq!(page_h.state.seen.get(), 600.0);
    page_h.set_band(1800.0, 480.0);
    page_h.frame(1.0 / 60.0);
    assert_eq!(page_h.state.views.get(), h_after_init + 1, "height-only web document rebuilds on layout height change");
    assert_eq!(page_h.state.seen.get(), 480.0);
}

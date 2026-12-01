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

    let img = image::open(&snap).unwrap().into_rgba8();
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(json["t"].as_f64(), Some(0.0));
    assert_eq!(img.dimensions(), (800, 870));
    assert!(find_tree_node(&json, "collapsed-note").is_some(), "narrow layout rendered on pass 1 without --settle");
    assert!(find_tree_node(&json, "right-pane").is_none(), "wide side pane collapsed on pass 1 without --settle");
    let px = img.get_pixel(400, 435).0;
    assert!(px[1] > 150 && px[0] < 120, "narrow green fill painted on frame 0 without --settle: {px:?}");
}

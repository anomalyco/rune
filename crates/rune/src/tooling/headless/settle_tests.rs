use std::borrow::Cow;

use rune_json::Value;

use super::SETTLE_PASSES;
use crate::{App, AppSpec, Color, Cx, El, Env, GrowthSpec, Live, Runtime, ScrollSpec, col, el, oklch, text};

fn headless_rt<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El, size: (f32, f32)) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
    rt.core_mut().enable_motion_needs_cause();
    rt
}

fn run_settle<S: 'static>(rt: &mut Runtime<S>) -> (usize, Option<bool>) {
    let (core, mut driver) = rt.split_mut();
    core.settle_layout_passes(&mut driver, SETTLE_PASSES)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
}

fn find_tree_node<'a>(tree: &'a Value, key: &str) -> Option<&'a Value> {
    tree["elements"]
        .as_array()?
        .iter()
        .find(|el| el.get("key").and_then(Value::as_str) == Some(key))
}

#[test]
fn settle_runs_zero_passes_when_no_layout_callbacks_are_pending() {
    let mut rt = headless_rt(
        (),
        |_, _: &mut Cx<()>| el().key("box").size(80.0, 40.0).fill(Color::WHITE),
        (200.0, 100.0),
    );
    rt.frame(0.0);
    let commits = rt.stats.commits;
    let (passes, animating) = run_settle(&mut rt);
    assert_eq!(passes, 0, "idle frame with no layout callbacks must do no extra work");
    assert_eq!(animating, None);
    assert_eq!(rt.stats.commits, commits);
}

#[test]
fn settle_delivers_on_layout_and_on_layout_tx_at_zero_dt() {
    #[derive(Default)]
    struct State {
        width: f32,
        row_heights: [f32; 3],
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let header = el()
            .key("measure")
            .w_full()
            .h(30.0)
            .on_layout(|s: &mut State, r| s.width = r[2]);
        let bar = el().key("derived").w(s.width * 0.5).h(20.0).fill(Color::WHITE);
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                3,
                16.0,
                |_: &State, i| Cow::Owned(format!("row-{i}")),
                |s: &State, i| {
                    let measured = s.row_heights[i];
                    let content_h = (i as f32 + 1.0) * 20.0;
                    col()
                        .w_full()
                        .child(
                            el().key(format!("probe-{i}"))
                                .w_full()
                                .h(content_h)
                                .on_layout_tx(move |s: &mut State, r, _| {
                                    if (s.row_heights[i] - r[3]).abs() > 0.5 {
                                        s.row_heights[i] = r[3];
                                    }
                                }),
                        )
                        .child(el().key(format!("badge-{i}")).w(measured).h(10.0))
                },
            );
        let list = col()
            .key("list")
            .w_full()
            .h(150.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows);
        col().w_full().h_full().child(header).child(bar).child(list)
    }

    let mut rt = headless_rt(State::default(), view, (200.0, 220.0));
    rt.frame(0.0);
    assert_eq!(rect_of(&rt, "derived").unwrap()[2], 0.0, "frame 0 has not run on_layout yet");
    assert_eq!(rt.state.row_heights, [0.0, 0.0, 0.0]);
    assert_eq!(rect_of(&rt, "badge-2").unwrap()[2], 0.0);

    let (passes, _) = run_settle(&mut rt);
    assert!((1..=SETTLE_PASSES).contains(&passes), "expected 1..={SETTLE_PASSES} passes, got {passes}");
    assert_eq!(rt.clock, 0.0, "settle passes must not advance virtual time");
    assert_eq!(rect_of(&rt, "derived").unwrap()[2], 100.0, "on_layout updated derived width");
    assert_eq!(rt.state.row_heights, [20.0, 40.0, 60.0], "virtual_rows on_layout_tx heights settled");
    assert_eq!(rect_of(&rt, "badge-2").unwrap()[2], 60.0, "row content derived from on_layout_tx settled");
}

#[test]
fn settle_delivers_screen_drawn_visible_and_drawn_rect_into() {
    struct State {
        screen_x: f32,
        drawn_h: f32,
        visible: bool,
        ring: Live<[f32; 4]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .child(
                el().key("src")
                    .w(120.0)
                    .h(44.0)
                    .on_screen_layout(|s: &mut State, r| s.screen_x = r[0])
                    .on_drawn_layout(|s: &mut State, r| s.drawn_h = r[3])
                    .on_visible(|s: &mut State, on, _| s.visible = on)
                    .drawn_rect_into(&s.ring),
            )
            .child(el().key("mirror").w(s.screen_x).h(s.drawn_h))
            .child(el().key("ring").pin(Some(0.0), Some(0.0), None, None).live_rect(&s.ring))
    }

    let mut rt = headless_rt(
        State { screen_x: 0.0, drawn_h: 0.0, visible: false, ring: Live::new([0.0; 4]) },
        view,
        (240.0, 120.0),
    );
    rt.set_window_origin((50.0, 20.0));
    rt.frame(0.0);
    assert_eq!(rect_of(&rt, "mirror").unwrap()[2], 0.0);
    assert!(!rt.state.visible);

    let (passes, _) = run_settle(&mut rt);
    assert_eq!(passes, 1, "single-stage callbacks and drawn_rect_into settle in 1 pass");
    assert_eq!(rt.clock, 0.0);
    assert_eq!(rt.state.screen_x, 50.0);
    assert_eq!(rt.state.drawn_h, 44.0);
    assert!(rt.state.visible);
    assert_eq!(rect_of(&rt, "mirror").unwrap()[2], 50.0);
    assert_eq!(rect_of(&rt, "mirror").unwrap()[3], 44.0);
    assert_eq!(rect_of(&rt, "ring").unwrap(), [0.0, 0.0, 120.0, 44.0]);
}

#[test]
fn settle_runs_chained_callbacks_and_stops_early_before_cap() {
    #[derive(Default)]
    struct State {
        stage1: f32,
        stage2: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .w_full()
            .h_full()
            .child(el().key("a").w(90.0).h(20.0).on_layout(|s: &mut State, r| s.stage1 = r[2]));
        if s.stage1 > 0.0 {
            root = root.child(
                el().key("b").w(s.stage1).h(30.0).on_drawn_layout(|s: &mut State, r| s.stage2 = r[2] + r[3]),
            );
        }
        if s.stage2 > 0.0 {
            root = root.child(el().key("c").w(s.stage2).h(10.0));
        }
        root
    }

    let mut rt = headless_rt(State::default(), view, (200.0, 120.0));
    rt.frame(0.0);
    assert!(rect_of(&rt, "b").is_none() && rect_of(&rt, "c").is_none());

    let (passes, _) = run_settle(&mut rt);
    assert_eq!(passes, 2, "two-stage chain settles in 2 passes and stops before the 3-pass cap");
    assert_eq!(rect_of(&rt, "c").unwrap()[2], 120.0);
    assert!(!rt.core().layout_settle_pending());
}

#[test]
fn settle_live_only_callback_updates_live_value_without_extra_commit() {
    struct State {
        calls: usize,
        bar_rect: Live<[f32; 4]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .child(el().key("src").w(150.0).h(20.0).on_layout_tx(|s: &mut State, r, tx| {
                s.calls += 1;
                s.bar_rect.set([0.0, 20.0, r[2], 20.0]);
                tx.live_only();
            }))
            .child(el().key("bar").pin(Some(0.0), Some(0.0), None, None).live_rect(&s.bar_rect))
    }

    let mut rt = headless_rt(
        State { calls: 0, bar_rect: Live::new([0.0; 4]) },
        view,
        (200.0, 100.0),
    );
    rt.frame(0.0);
    let commits_after_f0 = rt.stats.commits;

    let (passes, _) = run_settle(&mut rt);
    assert_eq!(passes, 1);
    assert_eq!(rt.state.calls, 1);
    assert_eq!(rt.stats.commits, commits_after_f0, "live_only skips view rebuild");
    assert_eq!(rect_of(&rt, "bar").unwrap(), [0.0, 20.0, 150.0, 20.0]);
}

#[test]
fn settle_terminates_at_cap_on_layout_feedback_loop() {
    #[derive(Default)]
    struct State {
        flip: bool,
        calls: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let h = if s.flip { 80.0 } else { 40.0 };
        col().w_full().h_full().child(
            el().key("osc").w(100.0).h(h).on_layout(|s: &mut State, _| {
                s.calls += 1;
                s.flip = !s.flip;
            }),
        )
    }

    let mut rt = headless_rt(State::default(), view, (200.0, 200.0));
    rt.frame(0.0);
    let (passes, _) = run_settle(&mut rt);
    assert_eq!(passes, SETTLE_PASSES, "oscillating layout stops at SETTLE_PASSES");
    assert_eq!(rt.state.calls, SETTLE_PASSES);
    assert_eq!(rt.clock, 0.0);
}

#[test]
fn headless_snap_and_tree_with_settle_capture_settled_geometry_while_default_stays_frame_0() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    #[derive(Default)]
    struct State {
        measured: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let content = if s.measured > 0.0 {
            el().key("filled")
                .role("region")
                .label("Settled")
                .w(s.measured)
                .h(40.0)
                .fill(oklch(0.75, 0.2, 145.0))
                .child(text("ready"))
        } else {
            el().key("filled").w(0.0).h(0.0)
        };
        col()
            .w_full()
            .h_full()
            .fill(Color::BLACK)
            .child(
                el().key("probe")
                    .w(64.0)
                    .h(12.0)
                    .on_layout_tx(|s: &mut State, r, _| s.measured = r[2]),
            )
            .child(content)
    }

    let dir = std::env::temp_dir().join(format!("rune-settle-e2e-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    let run_one = |name: &str, settle: bool| -> (crate::tooling::test_png::RgbaImage, Value) {
        let snap = dir.join(format!("{name}.png"));
        let tree = dir.join(format!("{name}.json"));
        let mut argv = vec![
            "--snap".into(), snap.to_string_lossy().into_owned(),
            "--tree".into(), tree.to_string_lossy().into_owned(),
            "--scale".into(), "1".into(),
        ];
        if settle { argv.push("--settle".into()); }
        let spec = AppSpec::new("settle-e2e", (64.0, 64.0), State::default, view);
        crate::tooling::headless(App::new(spec), crate::tooling::Args::parse_from(argv));
        let img = crate::tooling::test_png::open(&snap).unwrap();
        let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
        (img, json)
    };

    let (raw_img, raw_tree) = run_one("raw", false);
    let (settled_img, settled_tree) = run_one("settled", true);
    std::fs::remove_dir_all(&dir).unwrap();

    // Without --settle, frame 0 is untouched: derived element is empty and pixels stay black.
    assert_eq!(raw_tree["t"].as_f64(), Some(0.0));
    assert_eq!(raw_tree["anim_t"].as_f64(), Some(0.0));
    let raw_filled = find_tree_node(&raw_tree, "filled").expect("filled node in raw tree");
    assert_eq!(raw_filled["rect"][2].as_f64(), Some(0.0));
    let raw_px = raw_img.get_pixel(32, 32).0;
    assert_eq!(raw_px, [0, 0, 0, 255], "without --settle, frame 0 remains black");

    // With --settle, layout callback ran and re-committed at t = 0 before capture.
    assert_eq!(settled_tree["t"].as_f64(), Some(0.0));
    assert_eq!(settled_tree["anim_t"].as_f64(), Some(0.0));
    let settled_filled = find_tree_node(&settled_tree, "filled").expect("filled node in settled tree");
    assert_eq!(settled_filled["rect"][2].as_f64(), Some(64.0));
    assert_eq!(settled_filled["rect"][3].as_f64(), Some(40.0));
    assert_eq!(settled_filled["role"].as_str(), Some("region"));
    assert_eq!(settled_filled["label"].as_str(), Some("Settled"));
    let settled_px = settled_img.get_pixel(32, 32).0;
    assert!(settled_px[1] > 150 && settled_px[0] < 120, "with --settle, green settled rect is painted: {settled_px:?}");
}

#[test]
fn headless_tree_with_settle_terminates_cleanly_on_feedback_loop() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    #[derive(Default)]
    struct State {
        flip: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let h = if s.flip { 48.0 } else { 24.0 };
        col().w_full().h_full().child(
            el().key("loop").w(40.0).h(h).on_layout(|s: &mut State, _| s.flip = !s.flip),
        )
    }

    let tree = std::env::temp_dir().join(format!("rune-settle-loop-{}.json", std::process::id()));
    let spec = AppSpec::new("settle-loop", (64.0, 64.0), State::default, view);
    let args = crate::tooling::Args::parse_from(vec![
        "--tree".into(), tree.to_string_lossy().into_owned(),
        "--scale".into(), "1".into(),
        "--settle".into(),
    ]);
    crate::tooling::headless(App::new(spec), args);
    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    std::fs::remove_file(&tree).unwrap();

    assert_eq!(json["t"].as_f64(), Some(0.0));
    assert_eq!(json["anim_t"].as_f64(), Some(0.0));
    let node = find_tree_node(&json, "loop").expect("loop node in settled tree");
    assert_eq!(node["rect"][3].as_f64(), Some(48.0), "3 settle passes flip false -> true -> false -> true (48 pt)");
}

#[test]
fn headless_tree_with_settle_also_settles_at_nonzero_at_time() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    #[derive(Default)]
    struct State {
        mounted: bool,
        measured: f32,
    }

    fn poll(s: &mut State, t: f64, _: &mut crate::Tx) -> bool {
        if !s.mounted && t >= 0.099 {
            s.mounted = true;
            true
        } else {
            false
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full();
        if s.mounted {
            root = root
                .child(el().key("late").w(48.0).h(12.0).on_layout_tx(|s: &mut State, r, _| s.measured = r[2]))
                .child(el().key("late-derived").w(s.measured).h(12.0));
        }
        root
    }

    let tree = std::env::temp_dir().join(format!("rune-settle-at-{}.json", std::process::id()));
    let mut spec = AppSpec::new("settle-at", (64.0, 64.0), State::default, view);
    spec.poll = Some(poll);
    let args = crate::tooling::Args::parse_from(vec![
        "--tree".into(), tree.to_string_lossy().into_owned(),
        "--at".into(), "0.1".into(),
        "--fps".into(), "10".into(),
        "--scale".into(), "1".into(),
        "--settle".into(),
    ]);
    crate::tooling::headless(App::new(spec), args);
    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    std::fs::remove_file(&tree).unwrap();

    assert!((json["t"].as_f64().unwrap() - 0.1).abs() < 1e-6);
    let node = find_tree_node(&json, "late-derived").expect("late-derived node in tree");
    assert_eq!(node["rect"][2].as_f64(), Some(48.0));
}

#[test]
fn settle_ready_waits_for_background_update_and_records_settled_status() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    #[derive(Default)]
    struct State {
        loaded: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        if s.loaded {
            el().key("page").w_full().h_full().fill(oklch(0.75, 0.2, 145.0))
        } else {
            el().key("loading").w_full().h_full().fill(Color::BLACK)
        }
    }

    let dir = std::env::temp_dir().join(format!("rune-settle-ready-bg-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let snap = dir.join("ready.png");
    let tree = dir.join("ready.json");

    let (kick_tx, kick_rx) = std::sync::mpsc::channel::<()>();
    let mut kicked = false;
    let spec = AppSpec::new("settle-ready-bg", (32.0, 32.0), State::default, view);
    let app = App::new(spec).settle_ready(std::time::Duration::from_secs(2), move |s| {
        if !kicked {
            kicked = true;
            kick_tx.send(()).ok();
        }
        s.loaded
    });
    let handle = app.handle();
    let worker = std::thread::spawn(move || {
        kick_rx.recv().ok();
        std::thread::sleep(std::time::Duration::from_millis(25));
        handle.update(|s, _| s.loaded = true);
    });

    let args = crate::tooling::Args::parse_from(vec![
        "--snap".into(), snap.to_string_lossy().into_owned(),
        "--tree".into(), tree.to_string_lossy().into_owned(),
        "--scale".into(), "1".into(),
        "--settle".into(),
    ]);
    crate::tooling::headless(app, args);
    worker.join().unwrap();

    let img = crate::tooling::test_png::open(&snap).unwrap();
    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(json["t"].as_f64(), Some(0.0), "waiting for settle_ready must not advance virtual time");
    assert_eq!(json["settle"]["ready"].as_bool(), Some(true));
    assert_eq!(json["settle"]["timedOut"].as_bool(), Some(false));
    assert!(json["settle"]["waitMs"].as_f64().unwrap_or(0.0) >= 15.0);
    assert!(find_tree_node(&json, "page").is_some(), "settled tree has the loaded page");
    let px = img.get_pixel(16, 16).0;
    assert!(px[1] > 150 && px[0] < 120, "settled snap painted the ready green fill: {px:?}");
}

#[test]
fn settle_ready_waits_for_background_work_drained_by_poll() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    struct State {
        done: Arc<AtomicBool>,
        rendered: bool,
    }

    fn poll(s: &mut State, _: f64, _: &mut crate::Tx) -> bool {
        if !s.rendered && s.done.load(Ordering::Acquire) {
            s.rendered = true;
            true
        } else {
            false
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        if s.rendered {
            el().key("poll-ready").w(24.0).h(24.0)
        } else {
            el().key("poll-pending").w(4.0).h(4.0)
        }
    }

    let (kick_tx, kick_rx) = std::sync::mpsc::channel::<()>();
    let mut kicked = false;
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = done.clone();
    let worker = std::thread::spawn(move || {
        kick_rx.recv().ok();
        std::thread::sleep(std::time::Duration::from_millis(20));
        done_bg.store(true, Ordering::Release);
    });

    let tree = std::env::temp_dir().join(format!("rune-settle-ready-poll-{}.json", std::process::id()));
    let mut spec = AppSpec::new("settle-ready-poll", (32.0, 32.0), || unreachable!(), view);
    spec.poll = Some(poll);
    let app = App::new(spec)
        .init(move || State { done, rendered: false })
        .settle_ready(std::time::Duration::from_secs(2), move |s| {
            if !kicked {
                kicked = true;
                kick_tx.send(()).ok();
            }
            s.rendered
        });
    let args = crate::tooling::Args::parse_from(vec![
        "--tree".into(), tree.to_string_lossy().into_owned(),
        "--scale".into(), "1".into(),
        "--settle".into(),
    ]);
    crate::tooling::headless(app, args);
    worker.join().unwrap();

    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    std::fs::remove_file(&tree).unwrap();

    assert_eq!(json["settle"]["ready"].as_bool(), Some(true));
    assert_eq!(json["settle"]["timedOut"].as_bool(), Some(false));
    assert!(find_tree_node(&json, "poll-ready").is_some(), "poll drained background completion");
}

#[test]
fn settle_ready_bounds_wait_and_reports_timeout_in_tree_and_skips_without_flag() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    let dir = std::env::temp_dir().join(format!("rune-settle-ready-timeout-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    // 1. With --settle and a predicate that never becomes ready: terminates at timeout and sets timedOut.
    let timed_tree = dir.join("timed.json");
    let spec = AppSpec::new("settle-timeout", (32.0, 32.0), || (), |_, _| el().key("waiting").w(10.0).h(10.0));
    let app = App::new(spec).settle_ready(std::time::Duration::from_millis(25), |_| false);
    let started = crate::time::now();
    crate::tooling::headless(app, crate::tooling::Args::parse_from(vec![
        "--tree".into(), timed_tree.to_string_lossy().into_owned(),
        "--scale".into(), "1".into(),
        "--settle".into(),
    ]));
    let elapsed = started.elapsed();
    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&timed_tree).unwrap()).unwrap();
    assert_eq!(json["settle"]["ready"].as_bool(), Some(false));
    assert_eq!(json["settle"]["timedOut"].as_bool(), Some(true));
    assert!(json["settle"]["waitMs"].as_f64().unwrap_or(0.0) >= 20.0);
    assert!(elapsed < std::time::Duration::from_secs(2), "timeout must bound wait: {elapsed:?}");

    // 2. Without --settle: settle_ready is not invoked and no settle object is written.
    let raw_tree = dir.join("raw.json");
    let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let called_pred = called.clone();
    let spec = AppSpec::new("settle-ignored", (32.0, 32.0), || (), |_, _| el().key("raw").w(10.0).h(10.0));
    let app = App::new(spec).settle_ready(std::time::Duration::from_secs(10), move |_| {
        called_pred.store(true, std::sync::atomic::Ordering::SeqCst);
        false
    });
    crate::tooling::headless(app, crate::tooling::Args::parse_from(vec![
        "--tree".into(), raw_tree.to_string_lossy().into_owned(),
        "--scale".into(), "1".into(),
    ]));
    let raw: Value = rune_json::parse_owned(&std::fs::read_to_string(&raw_tree).unwrap()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst), "settle_ready must not run without --settle");
    assert!(raw.get("settle").is_none(), "tree without --settle must not include settle status");
}

#[test]
fn should_settle_frame_matches_captured_frames_for_video_out_strip_and_frames() {
    let settled_frames = |argv: &[&str]| -> Vec<usize> {
        let args = crate::tooling::Args::parse_from(argv.iter().map(|s| (*s).to_owned()).collect());
        let tl = super::super::Timeline::of(&args, &[]).unwrap();
        let has_video = args.video.is_some();
        (0..=tl.last_frame)
            .filter(|&k| super::should_settle_frame(k, tl.start_frame, tl.frames, tl.snap_frame, &tl.tree_frames, &args, has_video, false))
            .collect()
    };

    assert_eq!(settled_frames(&["--snap", "a.png", "--at", "0.3", "--fps", "10", "--settle"]), vec![3]);
    assert_eq!(settled_frames(&["--tree", "a.json", "--tree-at", "0.1,0.3", "--fps", "10", "--settle"]), vec![0, 1, 3]);
    assert_eq!(settled_frames(&["--video", "a.mp4", "--frames", "4", "--settle"]), vec![0, 1, 2, 3]);
    assert_eq!(settled_frames(&["--video", "a.mp4", "--start", "0.2", "--frames", "3", "--fps", "10", "--settle"]), vec![2, 3, 4]);
    assert_eq!(settled_frames(&["--video", "a.mp4", "--duration", "0.3", "--fps", "10", "--settle"]), vec![0, 1, 2]);
    assert_eq!(settled_frames(&["--out", "dir", "--frames", "4", "--settle"]), vec![0, 1, 2, 3]);
    assert_eq!(settled_frames(&["--out", "dir", "--frames", "4", "--every", "2", "--settle"]), vec![0, 2]);
    assert_eq!(settled_frames(&["--strip", "s.png", "--frames", "4", "--every", "2", "--settle"]), vec![0, 2]);
    assert_eq!(settled_frames(&["--out", "dir", "--frames", "4", "--every", "2", "--tree", "t.json", "--settle"]), vec![0, 2, 3]);
    assert_eq!(settled_frames(&["--video", "a.mp4", "--out", "dir", "--frames", "4", "--every", "2", "--settle"]), vec![0, 1, 2, 3]);
    assert_eq!(settled_frames(&["--frames", "3", "--settle"]), vec![0, 1, 2]);
    assert_eq!(settled_frames(&["--frames", "3", "--start", "0.2", "--fps", "10", "--settle"]), vec![2, 3, 4]);
    assert_eq!(settled_frames(&["--frames", "0", "--settle"]), Vec::<usize>::new());
    assert_eq!(settled_frames(&["--frames", "0", "--snap", "a.png", "--settle"]), vec![0]);
}

#[test]
fn settle_summary_records_counts_waits_and_timeout_line() {
    let mut summary = super::SettleSummary::default();
    assert!(summary.timeout_summary_line().is_none());
    assert!(summary.to_json().is_none());

    summary.record(super::SettleReadyOutcome { ready: true, timed_out: false, wait_ms: 4.25 });
    summary.record(super::SettleReadyOutcome { ready: true, timed_out: false, wait_ms: 1.5 });
    assert!(summary.timeout_summary_line().is_none());
    assert_eq!(summary.to_json().unwrap()["frames"].as_u64(), Some(2));
    assert_eq!(summary.to_json().unwrap()["timeouts"].as_u64(), Some(0));

    summary.record(super::SettleReadyOutcome { ready: false, timed_out: true, wait_ms: 25.125 });
    let line = summary.timeout_summary_line().expect("timeout summary line");
    assert!(line.contains("1 of 3 frame(s)"), "unexpected line: {line}");
    assert!(line.contains("total wait 30.9 ms"), "unexpected line: {line}");
    assert!(line.contains("max 25.1 ms"), "unexpected line: {line}");
    let json = summary.to_json().unwrap();
    assert_eq!(json["frames"].as_u64(), Some(3));
    assert_eq!(json["timeouts"].as_u64(), Some(1));
    assert_eq!(json["maxWaitMs"].as_f64(), Some(25.125));
}

#[test]
fn settle_ready_waits_per_frame_for_out_frames_without_advancing_clock() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    use std::sync::{Arc, Mutex};

    struct State {
        req_tx: std::sync::mpsc::Sender<usize>,
        requested: Option<usize>,
        decoded: Option<usize>,
        seen_times: Arc<Mutex<Vec<f64>>>,
        ready_at: Arc<Mutex<Vec<(usize, f64)>>>,
        current_t: f64,
    }

    fn poll(s: &mut State, t: f64, _: &mut crate::Tx) -> bool {
        s.current_t = t;
        s.seen_times.lock().unwrap().push(t);
        let idx = (t * 10.0).round() as usize;
        if s.requested != Some(idx) {
            s.requested = Some(idx);
            s.req_tx.send(idx).ok();
            true
        } else {
            false
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let fill = match s.decoded {
            Some(0) => oklch(0.65, 0.22, 25.0),
            Some(1) => oklch(0.75, 0.2, 145.0),
            Some(2) => oklch(0.6, 0.22, 260.0),
            _ => Color::BLACK,
        };
        el().key("frame-fill").w_full().h_full().fill(fill)
    }

    let dir = std::env::temp_dir().join(format!("rune-settle-out-frames-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    let run = |tag: &str, delays_ms: [u64; 3]| -> (Vec<crate::tooling::test_png::RgbaImage>, Value, Vec<f64>, Vec<(usize, f64)>) {
        let out = dir.join(tag);
        let clip = dir.join(format!("{tag}.json"));
        let (req_tx, req_rx) = std::sync::mpsc::channel::<usize>();
        let seen_times = Arc::new(Mutex::new(Vec::new()));
        let ready_at = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = seen_times.clone();
        let ready_clone = ready_at.clone();

        let mut spec = AppSpec::new("settle-out-frames", (16.0, 16.0), || unreachable!(), view);
        spec.poll = Some(poll);
        let app = App::new(spec)
            .init(move || State {
                req_tx,
                requested: None,
                decoded: None,
                seen_times: seen_clone,
                ready_at: ready_clone,
                current_t: 0.0,
            })
            .settle_ready(std::time::Duration::from_secs(2), |s| {
                let ready = s.requested.is_some() && s.decoded == s.requested;
                if ready && let Some(idx) = s.decoded {
                    let mut log = s.ready_at.lock().unwrap();
                    if log.last().is_none_or(|&(last, _)| last != idx) {
                        log.push((idx, s.current_t));
                    }
                }
                ready
            });
        let handle = app.handle();
        let worker = std::thread::spawn(move || {
            while let Ok(idx) = req_rx.recv() {
                std::thread::sleep(std::time::Duration::from_millis(delays_ms[idx]));
                handle.update(move |s, _| s.decoded = Some(idx));
            }
        });
        let args = crate::tooling::Args::parse_from(vec![
            "--out".into(), out.to_string_lossy().into_owned(),
            "--clip-out".into(), clip.to_string_lossy().into_owned(),
            "--frames".into(), "3".into(),
            "--fps".into(), "10".into(),
            "--scale".into(), "1".into(),
            "--settle".into(),
        ]);
        crate::tooling::headless(app, args);
        worker.join().unwrap();

        let imgs = (0..3)
            .map(|i| crate::tooling::test_png::open(out.join(format!("frame_{i:04}.png"))).unwrap())
            .collect();
        let meta: Value = rune_json::parse_owned(&std::fs::read_to_string(&clip).unwrap()).unwrap();
        let seen = seen_times.lock().unwrap().clone();
        let ready = ready_at.lock().unwrap().clone();
        (imgs, meta, seen, ready)
    };

    let (imgs_a, meta_a, seen_a, ready_a) = run("a", [25, 10, 20]);
    let (imgs_b, meta_b, _seen_b, ready_b) = run("b", [10, 30, 10]);
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(imgs_a, imgs_b, "runs with different async completion delays produce identical frames");
    let p0 = imgs_a[0].get_pixel(8, 8).0;
    let p1 = imgs_a[1].get_pixel(8, 8).0;
    let p2 = imgs_a[2].get_pixel(8, 8).0;
    assert!(p0[0] > 150 && p0[1] < 120 && p0[2] < 120, "frame 0 is red: {p0:?}");
    assert!(p1[1] > 150 && p1[0] < 120 && p1[2] < 120, "frame 1 is green: {p1:?}");
    assert!(p2[2] > 150 && p2[0] < 120, "frame 2 is blue: {p2:?}");

    assert!(seen_a.windows(2).all(|w| w[1] >= w[0]), "virtual clock never regresses: {seen_a:?}");
    assert!(
        seen_a.iter().all(|&t| [0.0, 0.1, 0.2].iter().any(|&exp| (t - exp).abs() < 1e-6)),
        "waiting on settle_ready must not advance virtual clock: {seen_a:?}",
    );
    for ready in [ready_a, ready_b] {
        assert_eq!(ready.len(), 3);
        for (idx, expected_t) in [(0, 0.0), (1, 0.1), (2, 0.2)] {
            assert_eq!(ready[idx].0, idx);
            assert!((ready[idx].1 - expected_t).abs() < 1e-6, "frame {idx} settled at wrong t: {:?}", ready[idx]);
        }
    }
    for meta in [meta_a, meta_b] {
        assert_eq!(meta["settle"]["frames"].as_u64(), Some(3));
        assert_eq!(meta["settle"]["timeouts"].as_u64(), Some(0));
        assert!(meta["settle"]["totalWaitMs"].as_f64().unwrap_or(0.0) >= 25.0);
    }
}

#[test]
fn settle_ready_bounds_per_frame_timeout_for_frames_and_skips_without_flag() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    struct State {
        frame: Option<usize>,
        frame2_ready: bool,
    }

    fn poll(s: &mut State, t: f64, _: &mut crate::Tx) -> bool {
        let idx = (t * 10.0).round() as usize;
        if s.frame != Some(idx) {
            s.frame = Some(idx);
            true
        } else {
            false
        }
    }

    let dir = std::env::temp_dir().join(format!("rune-settle-frames-timeout-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Bare --frames with --settle: frame 0 ready immediately, frame 1 times out, frame 2 waits and succeeds.
    let clip = dir.join("clip.json");
    let (kick_tx, kick_rx) = std::sync::mpsc::channel::<()>();
    let mut kicked = false;
    let frame2_settled = Arc::new(AtomicBool::new(false));
    let frame2_flag = frame2_settled.clone();
    let mut spec = AppSpec::new("settle-frames-timeout", (16.0, 16.0), || unreachable!(), |_, _| el().w(8.0).h(8.0));
    spec.poll = Some(poll);
    let app = App::new(spec)
        .init(|| State { frame: None, frame2_ready: false })
        .settle_ready(std::time::Duration::from_millis(40), move |s| match s.frame {
            Some(0) => true,
            Some(1) => false,
            Some(2) => {
                if !s.frame2_ready && !kicked {
                    kicked = true;
                    kick_tx.send(()).ok();
                }
                if s.frame2_ready {
                    frame2_flag.store(true, Ordering::SeqCst);
                }
                s.frame2_ready
            }
            _ => true,
        });
    let handle = app.handle();
    let worker = std::thread::spawn(move || {
        if kick_rx.recv().is_ok() {
            handle.update(|s, _| s.frame2_ready = true);
        }
    });
    crate::tooling::headless(app, crate::tooling::Args::parse_from(vec![
        "--frames".into(), "3".into(),
        "--fps".into(), "10".into(),
        "--scale".into(), "1".into(),
        "--clip-out".into(), clip.to_string_lossy().into_owned(),
        "--settle".into(),
    ]));
    worker.join().unwrap();

    let meta: Value = rune_json::parse_owned(&std::fs::read_to_string(&clip).unwrap()).unwrap();
    assert_eq!(meta["settle"]["frames"].as_u64(), Some(3));
    assert_eq!(meta["settle"]["timeouts"].as_u64(), Some(1));
    let max_wait_ms = meta["settle"]["maxWaitMs"].as_f64().unwrap_or(0.0);
    let total_wait_ms = meta["settle"]["totalWaitMs"].as_f64().unwrap_or(f64::INFINITY);
    assert!(max_wait_ms >= 30.0, "expected frame 1 timeout wait >= 30 ms, got {max_wait_ms}");
    assert!(frame2_settled.load(Ordering::SeqCst), "frame 2 still waited for settle_ready after frame 1 timed out");
    assert!(total_wait_ms < 2_000.0, "per-frame timeout must bound settle wait: {total_wait_ms} ms");

    // 2. Without --settle: settle_ready is never invoked and clip sidecar omits settle summary.
    let raw_out = dir.join("raw");
    let raw_clip = dir.join("raw.json");
    let called = Arc::new(AtomicBool::new(false));
    let called_pred = called.clone();
    let app = App::new(AppSpec::new("settle-frames-raw", (16.0, 16.0), || (), |_, _| el().w(8.0).h(8.0)))
        .settle_ready(std::time::Duration::from_secs(10), move |_| {
            called_pred.store(true, Ordering::SeqCst);
            false
        });
    crate::tooling::headless(app, crate::tooling::Args::parse_from(vec![
        "--out".into(), raw_out.to_string_lossy().into_owned(),
        "--clip-out".into(), raw_clip.to_string_lossy().into_owned(),
        "--frames".into(), "3".into(),
        "--fps".into(), "10".into(),
        "--scale".into(), "1".into(),
    ]));
    let raw: Value = rune_json::parse_owned(&std::fs::read_to_string(&raw_clip).unwrap()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!called.load(Ordering::SeqCst), "settle_ready must not run without --settle");
    assert!(raw.get("settle").is_none(), "clip sidecar without --settle must not include settle status");
}

#[test]
fn settle_ready_waits_per_frame_for_video_when_ffmpeg_available() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    if !std::process::Command::new("ffmpeg").arg("-version").output().is_ok_and(|o| o.status.success()) { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    struct State {
        req_tx: std::sync::mpsc::Sender<usize>,
        requested: Option<usize>,
        decoded: Option<usize>,
    }

    fn poll(s: &mut State, t: f64, _: &mut crate::Tx) -> bool {
        let idx = (t * 10.0).round() as usize;
        if s.requested != Some(idx) {
            s.requested = Some(idx);
            s.req_tx.send(idx).ok();
            true
        } else {
            false
        }
    }

    let dir = std::env::temp_dir().join(format!("rune-settle-video-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let video = dir.join("out.mp4");
    let clip = dir.join("clip.json");

    let (req_tx, req_rx) = std::sync::mpsc::channel::<usize>();
    let mut spec = AppSpec::new("settle-video", (32.0, 32.0), || unreachable!(), |s: &State, _| {
        let fill = if s.decoded == s.requested { oklch(0.75, 0.2, 145.0) } else { Color::BLACK };
        el().w_full().h_full().fill(fill)
    });
    spec.poll = Some(poll);
    let app = App::new(spec)
        .init(move || State { req_tx, requested: None, decoded: None })
        .settle_ready(std::time::Duration::from_secs(2), |s| s.requested.is_some() && s.decoded == s.requested);
    let handle = app.handle();
    let worker = std::thread::spawn(move || {
        while let Ok(idx) = req_rx.recv() {
            std::thread::sleep(std::time::Duration::from_millis(10));
            handle.update(move |s, _| s.decoded = Some(idx));
        }
    });
    crate::tooling::headless(app, crate::tooling::Args::parse_from(vec![
        "--video".into(), video.to_string_lossy().into_owned(),
        "--clip-out".into(), clip.to_string_lossy().into_owned(),
        "--frames".into(), "3".into(),
        "--fps".into(), "10".into(),
        "--scale".into(), "1".into(),
        "--settle".into(),
    ]));
    worker.join().unwrap();

    let meta: Value = rune_json::parse_owned(&std::fs::read_to_string(&clip).unwrap()).unwrap();
    assert_eq!(meta["framesWritten"].as_u64(), Some(3));
    assert_eq!(meta["settle"]["frames"].as_u64(), Some(3));
    assert_eq!(meta["settle"]["timeouts"].as_u64(), Some(0));
    assert!(meta["settle"]["totalWaitMs"].as_f64().unwrap_or(0.0) >= 15.0);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn settle_ready_waits_for_landed_untaken_latest_consumed_by_poll() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();

    #[derive(Default)]
    struct State {
        answer: crate::Latest<String>,
        loaded: Option<String>,
    }

    fn poll(s: &mut State, _: f64, tx: &mut crate::Tx) -> bool {
        let Some(value) = s.answer.take() else { return false };
        s.loaded = Some(value);
        tx.instant();
        true
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        if s.loaded.is_some() {
            el().key("latest-loaded").w(24.0).h(24.0)
        } else {
            el().key("latest-loading").w(4.0).h(4.0)
        }
    }

    let tree = std::env::temp_dir().join(format!("rune-settle-ready-latest-{}.json", std::process::id()));
    let mut kicked = false;
    let mut spec = AppSpec::new("settle-ready-latest", (32.0, 32.0), State::default, view);
    spec.setup = Some(|s: &mut State, waker| s.answer.set_waker(waker));
    spec.poll = Some(poll);
    let app = App::new(spec).settle_ready(std::time::Duration::from_secs(2), move |s| {
        if !kicked {
            kicked = true;
            // Land the answer before the first readiness check finishes, reproducing the case
            // where `is_pending()` is already false while `poll` has not yet taken the answer.
            s.answer.request((), |_| "loaded".to_owned());
            let deadline = crate::time::now() + std::time::Duration::from_secs(5);
            while !s.answer.has_ready() {
                assert!(crate::time::now() < deadline, "Latest answer timed out");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(!s.answer.is_pending(), "answer already landed before readiness check");
            assert!(s.answer.has_ready(), "answer is waiting untaken in the slot");
            assert!(s.answer.is_busy(), "untaken answer must keep Latest busy");
            assert!(s.loaded.is_none(), "poll has not consumed the answer yet");
        }
        !s.answer.is_busy()
    });
    let args = crate::tooling::Args::parse_from(vec![
        "--tree".into(), tree.to_string_lossy().into_owned(),
        "--scale".into(), "1".into(),
        "--settle".into(),
    ]);
    crate::tooling::headless(app, args);

    let json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    std::fs::remove_file(&tree).unwrap();

    assert_eq!(json["settle"]["ready"].as_bool(), Some(true));
    assert_eq!(json["settle"]["timedOut"].as_bool(), Some(false));
    assert!(
        find_tree_node(&json, "latest-loaded").is_some(),
        "settle_ready with !Latest::is_busy() must wait for poll to take and render the landed answer"
    );
}

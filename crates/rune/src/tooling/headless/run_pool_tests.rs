//! Unit and end-to-end tests for `--tree`-only GPU bypass (#6490) and headless idle text
//! preparation (`Tx::prepare_text` / `text_idle_turn`, #6486).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rune_json::Value;

#[cfg(feature = "cpu-boot")]
use super::headless_cpu_init_count;
use super::{headless_gpu_init_count, headless_raster_frame_count, skip_gpu_upfront};
use crate::tooling::{Args, headless_run};
use crate::{App, AppSpec, Color, Cx, El, FrameOutcome, FrameStage, StageBoundary, StateRef, Tx, WindowSpec, col, el, open_window, text};

fn parse_args(v: &[&str]) -> Args {
    Args::parse_from(v.iter().map(|s| (*s).to_owned()).collect())
}

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rune-run-pool-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn tree_keys(tree: &Value) -> Vec<String> {
    tree["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["key"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn skip_gpu_upfront_only_for_tree_runs_without_pixel_or_gpu_outputs() {
    let tree_only = parse_args(&["--tree", "out.json"]);
    assert!(skip_gpu_upfront(&tree_only, false, false, false, false));

    let tree_with_script_and_trace = parse_args(&[
        "--tree", "out.json",
        "--tree-at", "0.1,0.2",
        "--script", "script.json",
        "--frames", "12",
        "--trace", "trace.jsonl",
        "--until-idle", "0",
        "--clip-out", "clip.json",
        "--settle",
        "--chrome",
    ]);
    assert!(skip_gpu_upfront(&tree_with_script_and_trace, false, false, false, false));

    // Pixel outputs require GPU upfront.
    for argv in [
        &["--tree", "out.json", "--snap", "snap.png"][..],
        &["--tree", "out.json", "--video", "out.mp4", "--frames", "2"][..],
        &["--tree", "out.json", "--out", "frames", "--frames", "2"][..],
        &["--tree", "out.json", "--strip", "strip.png", "--frames", "2"][..],
        &["--tree", "out.json", "--first-pixels"][..],
        &["--tree", "out.json", "--snap", "snap.png", "--cpu-boot", "boot"][..],
        // Benchmark runs without --tree keep GPU pipeline active so encode_ms stays measured.
        &["--frames", "10"][..],
        &["--script", "script.json", "--frames", "10"][..],
    ] {
        let a = parse_args(argv);
        assert!(
            !skip_gpu_upfront(&a, false, false, false, false),
            "expected GPU upfront for {argv:?}"
        );
    }

    // Programmatic GPU / pixel features also require GPU upfront even with --tree.
    assert!(!skip_gpu_upfront(&tree_only, true, false, false, false));
    assert!(!skip_gpu_upfront(&tree_only, false, true, false, false));
    assert!(!skip_gpu_upfront(&tree_only, false, false, true, false));
    assert!(!skip_gpu_upfront(&tree_only, false, false, false, true));
}

/// Profile and gate observe the same commit. Run in a child so the capture flags
/// cannot leak into a concurrent test. A tap inside the quiet window must fail it.
#[test]
fn headless_gate_replays_timed_commits_inside_the_drain() {
    const CHILD: &str = "RUNE_TEST_GATE_DRAIN_DIR";
    if let Some(dir) = rune_core::env::var_os(CHILD) {
        let dir = std::path::PathBuf::from(dir);
        let script = dir.join("tap.json");
        let tree = dir.join("tree.json");
        // A press commits on release. The default 80 ms hold would outlast this run.
        std::fs::write(&script, r#"[{"t":0.025,"type":"tap","key":"switch","hold":0.025}]"#).unwrap();
        let spec = AppSpec::new("gate-drain", (64.0, 64.0), || false, |on: &bool, _: &mut Cx<bool>| {
            el().key("switch").size(48.0, 48.0)
                .fill(if *on { Color::WHITE } else { Color::BLACK })
                .on_press(|on: &mut bool| *on = true)
        });
        App::new(spec).args([
            "--script", script.to_str().unwrap(), "--tree", tree.to_str().unwrap(),
            "--fps", "60", "--frames", "6", "--scale", "1",
        ].map(String::from)).try_run().unwrap();
        return;
    }

    let dir = tmp_dir("timed-drain");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
        .env(CHILD, &dir)
        .env("RUNE_MOTION_GATE", dir.join("gate"))
        .env("RUNE_FRAME_LOG", dir.join("profile"))
        .env("MOTION_GATE_REC", "1")
        .env("MOTION_GATE_BUDGET_MS", "8.333")
        .env("MOTION_GATE_DRAIN", "2:4")
        .status().unwrap();
    assert!(status.success());
    let rec = crate::motion_gate::Recording::read_json(&mut std::fs::File::open(dir.join("gate.rec.json")).unwrap()).unwrap();
    assert_eq!(rec.frame_cpu_ms.len(), 6);
    assert!(rec.frame_cpu_ms.iter().all(|ms| ms.is_finite() && *ms >= 0.0));
    assert_eq!(rec.frame_budget_ms, Some(8.333));
    assert_eq!((rec.semantic_end, rec.drain_ticks), (Some(2), 4));
    assert_ne!(rec.frame_meta[3].commit_why, 0, "tap commit missing from the gate");
    #[cfg(feature = "frame-profile")]
    {
        let log = std::fs::read_to_string(dir.join("profile")).unwrap();
        let row: Value = rune_json::parse_owned(log.lines().nth(3).unwrap()).unwrap();
        assert_eq!(row["why"], rune_json::json!(crate::runtime::CommitWhy::names(rec.frame_meta[3].commit_why)));
    }
    let report = std::fs::read_to_string(dir.join("gate")).unwrap();
    assert!(report.contains("wake-after-drain"), "{report}");
    assert!(crate::motion_gate::check(&rec).iter().any(|f| f.kind == "wake-after-drain"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn tree_only_headless_run_skips_gpu_initialization_and_drives_script() {
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("tree-no-gpu");
    let script = dir.join("script.json");
    let tree = dir.join("tree.json");
    std::fs::write(&script, r#"[{"t": 0.05, "type": "tap", "key": "open"}]"#).unwrap();

    let stages = Rc::new(RefCell::new(Vec::<(Option<u64>, FrameStage, StageBoundary)>::new()));
    let encoded = Rc::new(RefCell::new(Vec::<(u64, FrameOutcome)>::new()));
    let stages_sink = Rc::clone(&stages);
    let encoded_sink = Rc::clone(&encoded);

    let spec = AppSpec::new("tree-no-gpu", (200.0, 120.0), || false, |open: &bool, _: &mut Cx<bool>| {
        let mut root = col().w_full().h_full().child(
            el().key("open")
                .size(80.0, 32.0)
                .on_press(|open: &mut bool| *open = true),
        );
        if *open {
            root = root.child(
                el().key("sheet")
                    .size(160.0, 40.0)
                    .child(text("Opened without GPU").size(14.0, 400.0)),
            );
        }
        root
    });

    let gpu_before = headless_gpu_init_count();
    App::new(spec)
        .on_frame_stage(move |e| {
            stages_sink.borrow_mut().push((e.seq(), e.stage(), e.boundary()));
        })
        .on_frame_encoded(move |f| {
            encoded_sink.borrow_mut().push((f.seq(), f.outcome()));
        })
        .args(
            [
                "--script", script.to_str().unwrap(),
                "--fps", "60",
                "--scale", "1",
                "--tree", tree.to_str().unwrap(),
                "--tree-at", "0.0",
                "--until-idle", "0",
            ]
            .map(String::from),
        )
        .try_run()
        .expect("tree-only headless run must succeed without initializing GPU");

    assert_eq!(
        headless_gpu_init_count(),
        gpu_before,
        "tree-only headless run must not initialize GPU/renderer"
    );

    let end_tree: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert!(tree_keys(&end_tree).contains(&"sheet".to_owned()), "scripted tap opened sheet");
    let first_tree_path = crate::tooling::tree_at_path(&tree, 0);
    let first_tree: Value = rune_json::parse_owned(&std::fs::read_to_string(&first_tree_path).unwrap()).unwrap();
    assert!(!tree_keys(&first_tree).contains(&"sheet".to_owned()), "sheet was closed at t=0");

    let encoded = encoded.borrow();
    assert!(!encoded.is_empty());
    assert!(encoded.iter().all(|&(_, o)| o == FrameOutcome::Drawn));

    let stages = stages.borrow();
    assert!(stages.iter().any(|&(seq, s, b)| seq == Some(0) && s == FrameStage::Runtime && b == StageBoundary::Begin));
    assert!(
        !stages.iter().any(|&(_, s, _)| matches!(s, FrameStage::Upload | FrameStage::Encode | FrameStage::Submit)),
        "tree-only headless run must not run GPU Upload/Encode/Submit stages: {stages:?}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn headless_script_runs_idle_text_preparation_and_warms_subsequent_open() {
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("idle-text-warm");

    #[derive(Default)]
    struct State {
        open: bool,
    }

    fn sheet_view(_: &State, _: &mut Cx<State>) -> El {
        col().key("sheet").w(200.0).child(
            text("Idle prepared headless transcript line for zero-miss first open")
                .size(14.0, 400.0)
                .color(Color::WHITE),
        )
    }

    fn main_view(s: &State, cx: &mut Cx<State>) -> El {
        let mut root = col()
            .w_full()
            .h_full()
            .child(
                el().key("arm")
                    .size(80.0, 30.0)
                    .on_press(|_: &mut State, tx: &mut Tx| {
                        tx.prepare_text(sheet_view, None);
                    }),
            )
            .child(
                el().key("open")
                    .size(80.0, 30.0)
                    .on_press(|s: &mut State| s.open = true),
            );
        if s.open {
            root = root.child(sheet_view(s, cx));
        }
        root
    }

    let run_case = |name: &str, script_json: &str| {
        let script = dir.join(format!("{name}.json"));
        let tree = dir.join(format!("{name}.tree.json"));
        std::fs::write(&script, script_json).unwrap();
        let stages = Rc::new(RefCell::new(Vec::<(Option<u64>, FrameStage, StageBoundary)>::new()));
        let stages_sink = Rc::clone(&stages);
        let gpu_before = headless_gpu_init_count();

        App::new(AppSpec::new("idle-warm", (240.0, 160.0), State::default, main_view))
            .on_frame_stage(move |e| {
                stages_sink.borrow_mut().push((e.seq(), e.stage(), e.boundary()));
            })
            .args(
                [
                    "--script", script.to_str().unwrap(),
                    "--fps", "60",
                    "--scale", "1",
                    "--tree", tree.to_str().unwrap(),
                    "--until-idle", "0",
                ]
                .map(String::from),
            )
            .try_run()
            .unwrap();

        assert_eq!(headless_gpu_init_count(), gpu_before, "{name}: tree-only run skips GPU");
        let parsed: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
        assert!(tree_keys(&parsed).contains(&"sheet".to_owned()), "{name}: sheet must mount");

        let events = stages.borrow();
        let first_frame_idx = events
            .iter()
            .position(|&(seq, s, b)| seq == Some(0) && s == FrameStage::Redraw && b == StageBoundary::End)
            .expect("frame 0 redraw must complete");
        let post_first_warms = events[first_frame_idx + 1..]
            .iter()
            .filter(|&&(seq, s, b)| seq.is_none() && s == FrameStage::TextWarm && b == StageBoundary::Begin)
            .count();
        let in_frame_shapes_after_zero = events
            .iter()
            .filter(|&&(seq, s, b)| seq.is_some_and(|n| n >= 1) && s == FrameStage::Text && b == StageBoundary::Begin)
            .count();
        (post_first_warms, in_frame_shapes_after_zero)
    };

    // Control: open directly without arming prepare_text -> shapes on the open frame.
    let (cold_warms, cold_shapes) = run_case(
        "cold",
        r#"[{"t": 0.25, "type": "tap", "key": "open"}]"#,
    );
    assert_eq!(cold_warms, 0, "control run without prepare_text must not run idle TextWarm");
    assert!(cold_shapes > 0, "control run must shape sheet text during the open frame");

    // Warmed: tap arm at t=0.05 (idle turn warms between arm and open), then tap open at t=0.25.
    let (warm_warms, warm_shapes) = run_case(
        "warm",
        r#"[
            {"t": 0.05, "type": "tap", "key": "arm"},
            {"t": 0.25, "type": "tap", "key": "open"}
        ]"#,
    );
    assert_eq!(warm_warms, 1, "headless idle turn must execute Tx::prepare_text once out-of-frame");
    assert_eq!(
        warm_shapes, 0,
        "opening a prepared view after an idle gap must reuse cached text layouts with zero in-frame shaping"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn headless_idle_text_waits_past_first_frame_and_drains_before_until_idle_stops() {
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("idle-text-timing");

    fn prepared_view(_: &(), _: &mut Cx<()>) -> El {
        el().w(180.0).child(text("Queued before first frame").size(14.0, 400.0))
    }

    // 1. `--frames 1` (frame 0 only): prepare_text must NOT run before/during the first frame.
    let tree_f1 = dir.join("f1.tree.json");
    let stages_f1 = Rc::new(RefCell::new(Vec::<(Option<u64>, FrameStage, StageBoundary)>::new()));
    let sink_f1 = Rc::clone(&stages_f1);
    let app_f1 = App::new(AppSpec::new("f1", (200.0, 100.0), || (), |_: &(), _| el().w_full().h_full()))
        .on_frame_stage(move |e| sink_f1.borrow_mut().push((e.seq(), e.stage(), e.boundary())));
    app_f1.handle().update(|_, tx| tx.prepare_text(prepared_view, None));
    app_f1
        .args(["--frames", "1", "--scale", "1", "--tree", tree_f1.to_str().unwrap()].map(String::from))
        .try_run()
        .unwrap();
    {
        let evs = stages_f1.borrow();
        let frame0_begin = evs
            .iter()
            .position(|&(seq, s, b)| seq == Some(0) && s == FrameStage::Redraw && b == StageBoundary::Begin)
            .unwrap();
        let warm_after_f0_begin = evs[frame0_begin..]
            .iter()
            .any(|&(seq, s, b)| seq.is_none() && s == FrameStage::TextWarm && b == StageBoundary::Begin);
        assert!(!warm_after_f0_begin, "--frames 1 must not run idle TextWarm on frame 0");
        assert!(Tx::prepare_owed::<()>(), "prepare_text request must still be owed after frame 0 only");
    }

    // 2. `--until-idle 0`: must wait for the post-first-frame idle turn to execute prepare_text.
    let tree_idle = dir.join("idle.tree.json");
    let stages_idle = Rc::new(RefCell::new(Vec::<(Option<u64>, FrameStage, StageBoundary)>::new()));
    let sink_idle = Rc::clone(&stages_idle);
    let app_idle = App::new(AppSpec::new("idle", (200.0, 100.0), || (), |_: &(), _| el().w_full().h_full()))
        .on_frame_stage(move |e| sink_idle.borrow_mut().push((e.seq(), e.stage(), e.boundary())));
    app_idle.handle().update(|_, tx| tx.prepare_text(prepared_view, None));
    app_idle
        .args(["--until-idle", "0", "--fps", "60", "--scale", "1", "--tree", tree_idle.to_str().unwrap()].map(String::from))
        .try_run()
        .unwrap();
    {
        let evs = stages_idle.borrow();
        let frame0_end = evs
            .iter()
            .position(|&(seq, s, b)| seq == Some(0) && s == FrameStage::Redraw && b == StageBoundary::End)
            .unwrap();
        let warms_after_f0 = evs[frame0_end + 1..]
            .iter()
            .filter(|&&(seq, s, b)| seq.is_none() && s == FrameStage::TextWarm && b == StageBoundary::Begin)
            .count();
        assert_eq!(warms_after_f0, 1, "--until-idle 0 must run the owed idle TextWarm after frame 0");
        assert!(!Tx::prepare_owed::<()>(), "prepare_text request must be consumed by idle turn");
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn tree_only_run_lazily_initializes_gpu_when_capture_frame_is_requested() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("lazy-capture");
    let tree = dir.join("tree.json");
    let captured = Arc::new(AtomicBool::new(false));
    let cap_flag = Arc::clone(&captured);

    let app = App::new(AppSpec::new(
        "lazy-gpu",
        (32.0, 24.0),
        || false,
        |done: &bool, _: &mut Cx<bool>| {
            let mut root = el().key("root").w_full().h_full().fill(Color::WHITE);
            if *done {
                root = root.child(el().key("captured-ok").size(8.0, 8.0));
            }
            root
        },
    ));
    app.handle().update(move |_, tx| {
        let cap_flag = Arc::clone(&cap_flag);
        tx.capture_frame(move |done: &mut bool, res, _| {
            let frame = res.expect("lazy GPU capture_frame must succeed");
            assert_eq!((frame.width, frame.height), (32, 24));
            *done = true;
            cap_flag.store(true, Ordering::Release);
        });
    });

    let gpu_before = headless_gpu_init_count();
    app.args(
        [
            "--frames", "3",
            "--fps", "60",
            "--scale", "1",
            "--tree", tree.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .try_run()
    .expect("tree run with runtime Tx::capture_frame must lazily initialize GPU");

    assert_eq!(headless_gpu_init_count(), gpu_before + 1, "GPU should initialize lazily once");
    assert!(captured.load(Ordering::Acquire));
    let parsed: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert!(tree_keys(&parsed).contains(&"captured-ok".to_owned()));

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn scripted_window_switch_runs_erased_text_idle_turn_on_active_window_state() {
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("active-window-erased-idle");
    let script = dir.join("script.json");
    let tree = dir.join("main.tree.json");
    std::fs::write(
        &script,
        r#"[
            {"t": 0.05, "type": "tap", "key": "open-popout"},
            {"t": 0.20, "window": "popout", "type": "tap", "key": "popout-arm"},
            {"t": 0.45, "window": "main", "type": "tap", "key": "main-arm"}
        ]"#,
    )
    .unwrap();

    let popout_seen_popout = Arc::new(AtomicUsize::new(0));
    let popout_seen_main = Arc::new(AtomicUsize::new(0));
    let main_seen_main = Arc::new(AtomicUsize::new(0));
    let main_seen_popout = Arc::new(AtomicUsize::new(0));

    struct MainState {
        popout_seen_popout: Arc<AtomicUsize>,
        popout_seen_main: Arc<AtomicUsize>,
        main_seen_main: Arc<AtomicUsize>,
        main_seen_popout: Arc<AtomicUsize>,
    }

    struct PopoutState {
        seen_popout: Arc<AtomicUsize>,
        seen_main: Arc<AtomicUsize>,
        preview: &'static str,
    }

    fn popout_view(_: &PopoutState, _: &mut Cx<PopoutState>) -> El {
        el().key("popout-arm")
            .size(100.0, 40.0)
            .on_press(|s: &mut PopoutState, tx: &mut Tx| {
                let seen_popout = Arc::clone(&s.seen_popout);
                let seen_main = Arc::clone(&s.seen_main);
                tx.prepare_text_erased(
                    move |state: StateRef<'_>, _: &mut Cx<()>| {
                        if let Some(p) = state.cast::<PopoutState>() {
                            seen_popout.fetch_add(1, Ordering::SeqCst);
                            el().w(180.0).child(text(p.preview).size(14.0, 400.0))
                        } else {
                            if state.cast::<MainState>().is_some() {
                                seen_main.fetch_add(1, Ordering::SeqCst);
                            }
                            el()
                        }
                    },
                    None,
                );
            })
    }

    fn main_view(_: &MainState, _: &mut Cx<MainState>) -> El {
        col().w_full().h_full()
            .child(
                el().key("open-popout")
                    .size(100.0, 40.0)
                    .on_press(|s: &mut MainState| {
                        let seen_popout = Arc::clone(&s.popout_seen_popout);
                        let seen_main = Arc::clone(&s.popout_seen_main);
                        let popout_spec = AppSpec::new(
                            "Popout",
                            (160.0, 90.0),
                            || PopoutState {
                                seen_popout: Arc::new(AtomicUsize::new(0)),
                                seen_main: Arc::new(AtomicUsize::new(0)),
                                preview: "Popout active window warmed text",
                            },
                            popout_view,
                        );
                        let popout_app = App::new(popout_spec).init(move || PopoutState {
                            seen_popout,
                            seen_main,
                            preview: "Popout active window warmed text",
                        });
                        let _ = open_window(WindowSpec::from_app("popout", popout_app));
                    }),
            )
            .child(
                el().key("main-arm")
                    .size(100.0, 40.0)
                    .on_press(|s: &mut MainState, tx: &mut Tx| {
                        let seen_main = Arc::clone(&s.main_seen_main);
                        let seen_popout = Arc::clone(&s.main_seen_popout);
                        tx.prepare_text_erased(
                            move |state: StateRef<'_>, _: &mut Cx<()>| {
                                if state.cast::<MainState>().is_some() {
                                    seen_main.fetch_add(1, Ordering::SeqCst);
                                    el().w(180.0).child(text("Main active window warmed text").size(14.0, 400.0))
                                } else {
                                    if state.cast::<PopoutState>().is_some() {
                                        seen_popout.fetch_add(1, Ordering::SeqCst);
                                    }
                                    el()
                                }
                            },
                            None,
                        );
                    }),
            )
    }

    let p_sp = Arc::clone(&popout_seen_popout);
    let p_sm = Arc::clone(&popout_seen_main);
    let m_sm = Arc::clone(&main_seen_main);
    let m_sp = Arc::clone(&main_seen_popout);
    let main_spec = AppSpec::new(
        "Main",
        (200.0, 120.0),
        || MainState {
            popout_seen_popout: Arc::new(AtomicUsize::new(0)),
            popout_seen_main: Arc::new(AtomicUsize::new(0)),
            main_seen_main: Arc::new(AtomicUsize::new(0)),
            main_seen_popout: Arc::new(AtomicUsize::new(0)),
        },
        main_view,
    );

    let gpu_before = headless_gpu_init_count();
    App::new(main_spec)
        .init(move || MainState {
            popout_seen_popout: p_sp,
            popout_seen_main: p_sm,
            main_seen_main: m_sm,
            main_seen_popout: m_sp,
        })
        .args(
            [
                "--script", script.to_str().unwrap(),
                "--fps", "60",
                "--scale", "1",
                "--tree", tree.to_str().unwrap(),
                "--until-idle", "0",
            ]
            .map(String::from),
        )
        .try_run()
        .expect("multi-window tree-only run with erased prepare_text must succeed");

    assert_eq!(headless_gpu_init_count(), gpu_before);
    assert_eq!(
        popout_seen_popout.load(Ordering::SeqCst),
        1,
        "popout's prepare_text_erased must run on popout's state while popout is active"
    );
    assert_eq!(
        popout_seen_main.load(Ordering::SeqCst),
        0,
        "capture window (main) must not steal popout's prepare_text_erased request"
    );
    assert_eq!(
        main_seen_main.load(Ordering::SeqCst),
        1,
        "main's prepare_text_erased must run on main's state after switching back to main"
    );
    assert_eq!(
        main_seen_popout.load(Ordering::SeqCst),
        0,
        "popout must not steal main's prepare_text_erased request"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn should_skip_raster_frame_skips_uncaptured_intermediate_frames_but_preserves_benchmarks() {
    use super::super::frame::{headless_cpu_eligible, should_skip_raster_frame};

    // Scripted --snap run: uncaptured intermediate frames skip rasterization; snap_frame draws.
    let snap_args = parse_args(&["--script", "s.json", "--snap", "out.png"]);
    assert!(should_skip_raster_frame(false, false, false, false, false, false, &snap_args));
    assert!(!should_skip_raster_frame(true, false, false, false, false, false, &snap_args));
    // Custom compositor, pending Tx::capture_frame, or GpuFrameSink range never skip.
    assert!(!should_skip_raster_frame(false, false, true, false, false, false, &snap_args));
    assert!(!should_skip_raster_frame(false, false, false, true, false, false, &snap_args));
    assert!(!should_skip_raster_frame(false, true, false, false, false, true, &snap_args));

    // --cpu-boot compares CPU vs GPU on every frame, so never skips.
    let boot_args = parse_args(&["--snap", "out.png", "--cpu-boot", "boot"]);
    assert!(!should_skip_raster_frame(false, false, false, false, false, false, &boot_args));

    // Bare --frames / --script encode benchmarks without pixel or tree outputs keep drawing every frame.
    let bench_args = parse_args(&["--frames", "60"]);
    assert!(!should_skip_raster_frame(false, false, false, false, false, false, &bench_args));
    let script_bench = parse_args(&["--script", "s.json", "--frames", "60"]);
    assert!(!should_skip_raster_frame(false, false, false, false, false, false, &script_bench));

    // HeadlessCpu eligibility matrix: requires absence of hard GPU host features.
    assert!(headless_cpu_eligible(false, false, false, false, false));
    assert!(!headless_cpu_eligible(true, false, false, false, false));
    assert!(!headless_cpu_eligible(false, true, false, false, false));
    assert!(!headless_cpu_eligible(false, false, true, false, false));
    assert!(!headless_cpu_eligible(false, false, false, true, false));
    assert!(!headless_cpu_eligible(false, false, false, false, true));
}

#[cfg(feature = "cpu-boot")]
#[test]
fn headless_cpu_only_renders_snap_and_answers_capture_frame_without_gpu() {
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("cpu-only-snap");
    let snap = dir.join("snap.png");
    let captured_px = Arc::new(std::sync::Mutex::new(None::<[u8; 4]>));
    let cap_out = Arc::clone(&captured_px);

    const FILL: Color = Color { r: 0.2, g: 0.6, b: 0.8, a: 1.0 };
    let spec = AppSpec::new(
        "cpu-snap",
        (32.0, 24.0),
        || false,
        |_: &bool, _: &mut Cx<bool>| el().key("bg").w_full().h_full().fill(FILL),
    );
    let app = App::new(spec).cpu_first(crate::CpuFirst::Only);
    app.handle().update(move |_, tx| {
        let cap_out = Arc::clone(&cap_out);
        tx.capture_frame(move |done: &mut bool, res, _| {
            let frame = res.expect("HeadlessCpu Tx::capture_frame must succeed");
            assert_eq!((frame.width, frame.height), (32, 24));
            let center = ((12 * 32 + 16) * 4) as usize;
            *cap_out.lock().unwrap() = Some([
                frame.rgba[center],
                frame.rgba[center + 1],
                frame.rgba[center + 2],
                frame.rgba[center + 3],
            ]);
            *done = true;
        });
    });

    let gpu_before = headless_gpu_init_count();
    let cpu_before = headless_cpu_init_count();
    app.args(
        [
            "--frames", "2",
            "--fps", "60",
            "--scale", "1",
            "--snap", snap.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .try_run()
    .expect("CpuFirst::Only headless --snap run must succeed without GPU");

    assert_eq!(headless_gpu_init_count(), gpu_before, "CpuFirst::Only must not initialize GPU");
    assert_eq!(headless_cpu_init_count(), cpu_before + 1, "CpuFirst::Only must initialize HeadlessCpu once");

    let img = crate::tooling::test_png::open(&snap).expect("snap PNG must be written");
    assert_eq!(img.dimensions(), (32, 24));
    let px = img.get_pixel(16, 12).0;
    let expected = [
        (crate::color::srgb_encode(FILL.r) * 255.0).round() as u8,
        (crate::color::srgb_encode(FILL.g) * 255.0).round() as u8,
        (crate::color::srgb_encode(FILL.b) * 255.0).round() as u8,
        255,
    ];
    for c in 0..4 {
        assert!(px[c].abs_diff(expected[c]) <= 2, "snap pixel {px:?} != expected {expected:?}");
    }
    let cap_px = captured_px.lock().unwrap().expect("Tx::capture_frame must have delivered pixels");
    assert_eq!(cap_px, px, "Tx::capture_frame and --snap pixels must match on HeadlessCpu");

    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(feature = "cpu-boot")]
#[test]
fn headless_cpu_degrades_layer_blur_with_one_time_diagnostic_and_renders_snap() {
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("cpu-degraded-blur");
    let snap = dir.join("blur.png");
    let tid = std::thread::current().id();
    let diags = Arc::new(std::sync::Mutex::new(Vec::<(rune_core::diagnostic::DiagnosticCode, String)>::new()));
    let diags_sink = Arc::clone(&diags);
    let _tap = rune_core::diagnostic::tap_diagnostics(move |d| {
        if std::thread::current().id() == tid {
            diags_sink.lock().unwrap().push((d.code(), d.message().to_owned()));
        }
    });

    let spec = AppSpec::new(
        "cpu-blur",
        (32.0, 24.0),
        || (),
        |_: &(), _: &mut Cx<()>| {
            el().w_full()
                .h_full()
                .fill(Color::BLACK)
                .child(el().size(32.0, 24.0).fill(Color::WHITE).blur(6.0))
        },
    );

    let gpu_before = headless_gpu_init_count();
    App::new(spec)
        .cpu_first(crate::CpuFirst::Only)
        .args(
            [
                "--out", dir.join("frames").to_str().unwrap(),
                "--frames", "3",
                "--fps", "60",
                "--scale", "1",
                "--snap", snap.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .try_run()
        .expect("degradable LayerBlur must paint degraded on HeadlessCpu");

    assert_eq!(headless_gpu_init_count(), gpu_before, "degradable LayerBlur must stay on HeadlessCpu");
    let img = crate::tooling::test_png::open(&snap).expect("degraded snap PNG must exist");
    assert_eq!(img.get_pixel(16, 12).0, [255, 255, 255, 255]);
    let blur_diags: Vec<_> = diags
        .lock()
        .unwrap()
        .iter()
        .filter(|(code, msg)| {
            *code == rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback
                && msg.contains("LayerBlur")
        })
        .cloned()
        .collect();
    assert_eq!(blur_diags.len(), 1, "degraded LayerBlur diagnostic must emit once across 3 frames: {blur_diags:?}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn headless_script_snap_skips_intermediate_rasterization_and_until_idle_renders_once() {
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("skip-intermediate");
    let script = dir.join("script.json");
    std::fs::write(&script, r#"[{"t": 0.25, "type": "tap", "key": "flip"}]"#).unwrap();

    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
    let make_app = || {
        App::new(AppSpec::new(
            "skip-snap",
            (32.0, 24.0),
            || false,
            |flipped: &bool, _: &mut Cx<bool>| {
                el().key("flip")
                    .w_full()
                    .h_full()
                    .fill(if *flipped { GREEN } else { RED })
                    .on_press(|flipped: &mut bool, tx: &mut Tx| {
                        *flipped = true;
                        tx.instant();
                    })
            },
        ))
        .cpu_first(crate::CpuFirst::Only)
    };

    // 1. Fixed --script + --snap at t=0.5s (31 frames at 60fps): skips frames 0..30, renders frame 30 once!
    let snap_fixed = dir.join("fixed.png");
    let rasters_before = headless_raster_frame_count();
    make_app()
        .args(
            [
                "--script", script.to_str().unwrap(),
                "--at", "0.5",
                "--fps", "60",
                "--scale", "1",
                "--snap", snap_fixed.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .try_run()
        .expect("scripted --snap run must succeed");
    assert_eq!(
        headless_raster_frame_count() - rasters_before,
        1,
        "only snap_frame should rasterize during a 31-frame --script --snap run"
    );
    let fixed_px = crate::tooling::test_png::open(&snap_fixed).unwrap().get_pixel(16, 12).0;
    assert_eq!(fixed_px, [0, 255, 0, 255], "snap_frame must reflect post-script tapped state");

    // 2. --until-idle early stop before snap_frame: renders last_rendered once inside finish_snapshot!
    let snap_idle = dir.join("idle.png");
    let rasters_before = headless_raster_frame_count();
    make_app()
        .args(
            [
                "--script", script.to_str().unwrap(),
                "--until-idle", "0.05",
                "--max-duration", "2.0",
                "--fps", "60",
                "--scale", "1",
                "--snap", snap_idle.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .try_run()
        .expect("--until-idle --snap run must succeed");
    assert_eq!(
        headless_raster_frame_count() - rasters_before,
        1,
        "--until-idle early stop must render last_rendered exactly once in finish_snapshot"
    );
    let idle_px = crate::tooling::test_png::open(&snap_idle).unwrap().get_pixel(16, 12).0;
    assert_eq!(idle_px, [0, 255, 0, 255], "--until-idle snap must capture final post-script pixels");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn classify_headless_gpu_setup_error_only_falls_back_on_missing_adapter() {
    use super::super::frame::{HeadlessGpuInitError, classify_headless_gpu_setup_error};
    use crate::gpu::fallback::Failure;
    use crate::render::SurfaceSetupError;

    let missing = SurfaceSetupError {
        kind: Failure::DeviceCreate,
        message: "no GPU adapter: No suitable graphics adapter found".into(),
    };
    assert_eq!(
        classify_headless_gpu_setup_error(missing),
        HeadlessGpuInitError::NoAdapter("no GPU adapter: No suitable graphics adapter found".into())
    );

    // Shader rejection, OOM, device loss, request_device failure, and unmatched WGPU_ADAPTER_NAME
    // must remain Fatal so lavapipe/WARP errors are never silently masked by CpuPainter.
    for (kind, msg) in [
        (Failure::ShaderRejected, "classic shader rejected by driver"),
        (Failure::OutOfMemory, "out of GPU memory"),
        (Failure::DeviceLost, "device lost"),
        (Failure::DeviceCreate, "failed to create GPU device: LimitExceeded"),
        (Failure::DeviceCreate, r#"no GPU adapter matches WGPU_ADAPTER_NAME="foo""#),
    ] {
        let err = SurfaceSetupError { kind, message: msg.into() };
        assert_eq!(
            classify_headless_gpu_setup_error(err),
            HeadlessGpuInitError::Fatal(msg.into()),
            "must not mask {kind:?}: {msg}"
        );
    }
}
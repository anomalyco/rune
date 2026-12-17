//! End-to-end headless tests for dynamic `rune::open_window` hosting (`--window KEY`,
//! `--snap`, `--tree`, `--script`, `--realtime` `on_ready`, `WindowHandle::close`,
//! duplicate keys, and `--desktop`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_json::{Value, json};

use crate::tooling::{Args, Kind, ScriptEvent, parse_script};
use crate::{App, AppSpec, Color, Cx, El, Key, KeyEvent, RunOptions, WindowHandle, WindowOptions, WindowSpec, col, el, open_window};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rune-open-window-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn script_parser_supports_window_switch_and_per_event_window() {
    let events = parse_script(json!([
        { "t": 0.1, "window": "popout-1" },
        { "t": 0.2, "type": "window", "key": "main" },
        { "t": 0.3, "window": "popout-1", "type": "tap", "key": "btn" }
    ]));
    assert!(matches!(&events[0].kind, Kind::SelectWindow(k) if k == "popout-1"));
    assert!(matches!(&events[0].public().event, ScriptEvent::Window(k) if k == "popout-1"));
    assert!(matches!(&events[1].kind, Kind::SelectWindow(k) if k == "main"));
    // Per-event "window" emits a SelectWindow immediately before Move/Down/Up.
    assert!(matches!(&events[2].kind, Kind::SelectWindow(k) if k == "popout-1"));
    assert!((events[2].t - 0.3).abs() < 1e-9);
    assert!(matches!(&events[3].kind, Kind::Move));
    assert!(matches!(&events[4].kind, Kind::Down));
    assert!(matches!(&events[5].kind, Kind::Up));
}

#[test]
fn scene_open_window_is_hosted_and_captured_by_window_flag() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("scene");
    let snap = dir.join("popout.png");
    let tree = dir.join("popout.json");

    fn popout_spec() -> WindowSpec<()> {
        let app = AppSpec::new("Popout Device", (80.0, 60.0), || (), |_: &(), _: &mut Cx<()>| {
            el().key("device-screen").w_full().h_full().fill(BLUE)
        });
        WindowSpec::new("popout-1", app)
    }

    let main_spec = AppSpec {
        scenes: &[("popout", |_: &mut ()| {
            let _ = open_window(popout_spec());
        })],
        ..AppSpec::new("Main Window", (200.0, 120.0), || (), |_: &(), _: &mut Cx<()>| {
            el().key("main-root").w_full().h_full().fill(RED)
        })
    };

    let args = [
        "--scene", "popout",
        "--window", "popout-1",
        "--scale", "1",
        "--snap", snap.to_str().unwrap(),
        "--tree", tree.to_str().unwrap(),
    ];
    App::new(main_spec).args(args.map(String::from)).try_run().unwrap();

    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (80, 60), "snap uses popout-1's own viewport size, not main's");
    let px = img.get_pixel(40, 30).0;
    assert!(px[2] > 245 && px[0] < 10 && px[1] < 10, "snap captured popout-1's blue fill: {px:?}");

    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_json["title"], "Popout Device");
    let keys: Vec<&str> = tree_json["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert!(keys.contains(&"device-screen"), "tree contains popout-1's element: {keys:?}");
    assert!(!keys.contains(&"main-root"), "tree does not contain main's element: {keys:?}");

    // --size overrides popout-1's viewport when --window popout-1 selects it.
    let sized_snap = dir.join("popout-sized.png");
    let main_spec2 = AppSpec {
        scenes: &[("popout", |_: &mut ()| {
            let _ = open_window(popout_spec());
        })],
        ..AppSpec::new("Main Window", (200.0, 120.0), || (), |_: &(), _: &mut Cx<()>| {
            el().key("main-root").w_full().h_full().fill(RED)
        })
    };
    let sized_args = [
        "--scene", "popout",
        "--window", "popout-1",
        "--size", "100x50",
        "--scale", "1",
        "--snap", sized_snap.to_str().unwrap(),
    ];
    App::new(main_spec2).args(sized_args.map(String::from)).try_run().unwrap();
    let sized_img = crate::tooling::test_png::open(&sized_snap).unwrap();
    assert_eq!(sized_img.dimensions(), (100, 50));

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn script_opens_window_drives_it_and_switches_windows() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("script");
    let script = dir.join("script.json");
    let snap = dir.join("popout.png");
    let tree = dir.join("popout.json");

    std::fs::write(&script, r#"[
        { "t": 0.05, "type": "tap", "key": "open-popout" },
        { "t": 0.20, "type": "tap", "key": "popout-inc" },
        { "t": 0.35, "window": "main", "type": "tap", "key": "main-inc" },
        { "t": 0.50, "window": "popout-1", "type": "key", "name": "Enter" }
    ]"#).unwrap();

    let main_clicks = Arc::new(AtomicUsize::new(0));
    let popout_clicks = Arc::new(AtomicUsize::new(0));
    let popout_keys = Arc::new(AtomicUsize::new(0));

    struct MainState {
        main_clicks: Arc<AtomicUsize>,
        popout_clicks: Arc<AtomicUsize>,
        popout_keys: Arc<AtomicUsize>,
    }
    struct PopoutState {
        clicks: Arc<AtomicUsize>,
        keys: Arc<AtomicUsize>,
        activated: bool,
    }

    fn popout_view(s: &PopoutState, _: &mut Cx<PopoutState>) -> El {
        let fill = if s.activated { GREEN } else { BLUE };
        el().key("popout-inc")
            .w_full()
            .h_full()
            .fill(fill)
            .on_press(|s: &mut PopoutState| {
                s.clicks.fetch_add(1, Ordering::SeqCst);
                s.activated = true;
            })
    }

    fn main_view(_: &MainState, _: &mut Cx<MainState>) -> El {
        col().w_full().h_full().fill(RED)
            .child(el().key("open-popout").size(100.0, 40.0).on_press(|s: &mut MainState| {
                let clicks = s.popout_clicks.clone();
                let keys = s.popout_keys.clone();
                let spec = AppSpec {
                    on_key: Some(|p: &mut PopoutState, ev: &KeyEvent, _| {
                        if ev.key == Key::Enter {
                            p.keys.fetch_add(1, Ordering::SeqCst);
                            true
                        } else {
                            false
                        }
                    }),
                    ..AppSpec::new("Popout", (90.0, 70.0), || PopoutState {
                        clicks: Arc::new(AtomicUsize::new(0)),
                        keys: Arc::new(AtomicUsize::new(0)),
                        activated: false,
                    }, popout_view)
                };
                let app = App::new(spec).init(move || PopoutState { clicks, keys, activated: false });
                let _ = open_window(WindowSpec::from_app("popout-1", app));
            }))
            .child(el().key("main-inc").size(100.0, 40.0).on_press(|s: &mut MainState| {
                s.main_clicks.fetch_add(1, Ordering::SeqCst);
            }))
    }

    let spec = AppSpec::new("Main", (200.0, 120.0), || MainState {
        main_clicks: Arc::new(AtomicUsize::new(0)),
        popout_clicks: Arc::new(AtomicUsize::new(0)),
        popout_keys: Arc::new(AtomicUsize::new(0)),
    }, main_view);
    let mc = main_clicks.clone();
    let pc = popout_clicks.clone();
    let pk = popout_keys.clone();
    let args = [
        "--script", script.to_str().unwrap(),
        "--window", "popout-1",
        "--fps", "20",
        "--scale", "1",
        "--at", "0.65",
        "--snap", snap.to_str().unwrap(),
        "--tree", tree.to_str().unwrap(),
    ];
    App::new(spec)
        .init(move || MainState { main_clicks: mc, popout_clicks: pc, popout_keys: pk })
        .args(args.map(String::from))
        .try_run()
        .unwrap();

    assert_eq!(main_clicks.load(Ordering::SeqCst), 1, "switched back to main and clicked main-inc");
    assert_eq!(popout_clicks.load(Ordering::SeqCst), 1, "clicked popout-inc in dynamically opened popout-1");
    assert_eq!(popout_keys.load(Ordering::SeqCst), 1, "Enter key routed to popout-1 after window switch");

    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (90, 70), "snap uses popout-1's dimensions even when opened mid-script");
    let px = img.get_pixel(45, 35).0;
    assert!(px[1] > 245 && px[0] < 10 && px[2] < 10, "popout-1 turned green after click: {px:?}");

    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_json["title"], "Popout");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn duplicate_key_ignored_until_closed_with_handle_then_reopen_replaces() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("close-reopen");
    let script = dir.join("script.json");
    let snap = dir.join("popout.png");
    let tree = dir.join("popout.json");

    std::fs::write(&script, r#"[
        { "t": 0.05, "type": "tap", "key": "open-v1-and-dup" },
        { "t": 0.20, "window": "main", "type": "tap", "key": "close-v1" },
        { "t": 0.35, "type": "tap", "key": "open-v3" }
    ]"#).unwrap();

    let v1_closed = Arc::new(AtomicBool::new(false));
    let dup_initialized = Arc::new(AtomicBool::new(false));

    struct MainState {
        handle: Option<WindowHandle>,
        v1_closed: Arc<AtomicBool>,
        dup_initialized: Arc<AtomicBool>,
    }

    fn main_view(_: &MainState, _: &mut Cx<MainState>) -> El {
        col().w_full().h_full()
            .child(el().key("open-v1-and-dup").size(100.0, 30.0).on_press(|s: &mut MainState| {
                let closed = s.v1_closed.clone();
                let v1 = App::new(AppSpec::new("V1", (60.0, 40.0), || Arc::new(AtomicBool::new(false)), |_, _| {
                    el().key("v1-body").w_full().h_full().fill(RED)
                }))
                .init(move || closed)
                .on_close(|flag, _| { flag.store(true, Ordering::SeqCst); });
                s.handle = Some(open_window(WindowSpec::from_app("popout-1", v1)));

                // Duplicate key while v1 is open must be ignored (never initialized).
                let dup_flag = s.dup_initialized.clone();
                let dup = App::new(AppSpec::new("Dup", (60.0, 40.0), || (), |_, _| {
                    el().key("dup-body").w_full().h_full().fill(BLUE)
                }))
                .init(move || { dup_flag.store(true, Ordering::SeqCst); });
                let _ = open_window(WindowSpec::from_app("popout-1", dup));
            }))
            .child(el().key("close-v1").size(100.0, 30.0).on_press(|s: &mut MainState| {
                if let Some(h) = s.handle.take() { h.close(); }
            }))
            .child(el().key("open-v3").size(100.0, 30.0).on_press(|_: &mut MainState| {
                let v3 = App::new(AppSpec::new("V3", (70.0, 50.0), || (), |_, _| {
                    el().key("v3-body").w_full().h_full().fill(GREEN)
                }));
                let _ = open_window(WindowSpec::from_app("popout-1", v3));
            }))
    }

    let c1 = v1_closed.clone();
    let d1 = dup_initialized.clone();
    let spec = AppSpec::new("Main", (120.0, 100.0), || MainState {
        handle: None,
        v1_closed: Arc::new(AtomicBool::new(false)),
        dup_initialized: Arc::new(AtomicBool::new(false)),
    }, main_view);
    let args = [
        "--script", script.to_str().unwrap(),
        "--window", "popout-1",
        "--fps", "20",
        "--scale", "1",
        "--at", "0.5",
        "--snap", snap.to_str().unwrap(),
        "--tree", tree.to_str().unwrap(),
    ];
    App::new(spec)
        .init(move || MainState { handle: None, v1_closed: c1, dup_initialized: d1 })
        .args(args.map(String::from))
        .try_run()
        .unwrap();

    assert!(v1_closed.load(Ordering::SeqCst), "WindowHandle::close ran on_close on v1");
    assert!(!dup_initialized.load(Ordering::SeqCst), "duplicate key while open must not initialize");

    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (70, 50), "reopened v3 replaced capture target size");
    let px = img.get_pixel(35, 25).0;
    assert!(px[1] > 245 && px[0] < 10 && px[2] < 10, "reopened v3 is green: {px:?}");

    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_json["title"], "V3");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn on_ready_open_window_under_realtime_is_hosted() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("on-ready");
    let tree = dir.join("ready-popout.json");

    let spec = AppSpec::new("Main", (100.0, 80.0), || (), |_, _| el().key("main").w_full().h_full());
    let args = [
        "--realtime",
        "--fps", "20",
        "--at", "0.15",
        "--window", "ready-win",
        "--tree", tree.to_str().unwrap(),
    ];
    App::new(spec)
        .on_ready(|_| {
            let pop = AppSpec::new("From Ready", (64.0, 48.0), || (), |_, _| el().key("ready-body").w_full().h_full());
            let _ = open_window(WindowSpec::new("ready-win", pop));
        })
        .args(args.map(String::from))
        .try_run()
        .unwrap();

    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_json["title"], "From Ready");
    assert!(tree_json["elements"].as_array().unwrap().iter().any(|e| e["key"] == "ready-body"));

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn missing_window_key_returns_error_for_app_and_run_windows() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("missing");
    let tree = dir.join("missing.json");

    let spec = AppSpec::new("Main", (60.0, 40.0), || (), |_, _| el());
    let err = App::new(spec)
        .args(["--window", "nope", "--tree", tree.to_str().unwrap()].map(String::from))
        .try_run()
        .unwrap_err();
    assert!(err.contains(r#"no window "nope""#), "unexpected error: {err}");

    let err2 = crate::try_run_windows_with_args(
        RunOptions::default(),
        ["--window", "nope", "--tree", tree.to_str().unwrap()].map(String::from),
        |_| vec![WindowSpec::new("main", AppSpec::new("Main", (60.0, 40.0), || (), |_, _| el()))],
    )
    .unwrap_err();
    assert!(err2.contains(r#"no window "nope""#), "unexpected error: {err2}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn run_windows_hosts_dynamic_open_window_selected_by_window_flag() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("run-windows");
    let snap = dir.join("popout.png");
    let tree = dir.join("popout.json");

    let args = [
        "--scene", "popout",
        "--window", "popout-1",
        "--scale", "1",
        "--snap", snap.to_str().unwrap(),
        "--tree", tree.to_str().unwrap(),
    ];
    crate::try_run_windows_with_args(RunOptions::default(), args.map(String::from), |_| {
        let main = AppSpec {
            scenes: &[("popout", |_: &mut ()| {
                let pop = AppSpec::new("Factory Popout", (72.0, 48.0), || (), |_, _| {
                    el().key("factory-popout").w_full().h_full().fill(GREEN)
                });
                let _ = open_window(WindowSpec::new("popout-1", pop));
            })],
            ..AppSpec::new("Main", (160.0, 100.0), || (), |_, _| el().w_full().h_full().fill(RED))
        };
        vec![WindowSpec::new("main", main)]
    })
    .unwrap();

    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (72, 48));
    let px = img.get_pixel(36, 24).0;
    assert!(px[1] > 245 && px[0] < 10 && px[2] < 10, "expected green popout: {px:?}");
    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_json["title"], "Factory Popout");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn desktop_hosts_open_window_composites_selects_and_closes_it() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("desktop");
    let backdrop = dir.join("backdrop.png");
    crate::tooling::test_png::RgbaImage::from_pixel(240, 160, [128, 128, 128, 255]).save(&backdrop).unwrap();

    // 1. Key 'o' opens popout-1 at right(); snap at 0.25 composites both windows, --tree targets popout-1.
    let script = dir.join("script.json");
    let snap = dir.join("desktop.png");
    let tree = dir.join("desktop.json");
    std::fs::write(&script, r#"[
        { "t": 0.1, "type": "key", "name": "o" },
        { "t": 0.3, "window": "main", "type": "key", "name": "c" }
    ]"#).unwrap();

    let handle_slot: Arc<Mutex<Option<WindowHandle>>> = Arc::new(Mutex::new(None));
    let run_case = |at: &str, snap_name: &str, tree_name: &str| {
        let snap_path = dir.join(snap_name);
        let tree_path = dir.join(tree_name);
        let slot = handle_slot.clone();
        *slot.lock().unwrap() = None;
        let args = [
            "--desktop", backdrop.to_str().unwrap(),
            "--script", script.to_str().unwrap(),
            "--window", "popout-1",
            "--scale", "2",
            "--fps", "10",
            "--at", at,
            "--snap", snap_path.to_str().unwrap(),
            "--tree", tree_path.to_str().unwrap(),
        ];
        let run = crate::try_run_windows_with_args_report(RunOptions::default(), args.map(String::from), move |_| {
            let main_spec = AppSpec {
                on_key: Some(|s: &mut Arc<Mutex<Option<WindowHandle>>>, ev: &KeyEvent, _| {
                    match &ev.key {
                        Key::Text(ch) if ch == "o" => {
                            let pop = WindowSpec::new(
                                "popout-1",
                                AppSpec::new("Desktop Popout", (30.0, 30.0), || (), |_, _| {
                                    el().key("desk-pop").w_full().h_full().fill(BLUE)
                                }),
                            )
                            .options(WindowOptions {
                                position: Some((160, 40)),
                                physical_size: Some((60, 60)),
                                ..Default::default()
                            });
                            *s.lock().unwrap() = Some(open_window(pop));
                            true
                        }
                        Key::Text(ch) if ch == "c" => {
                            if let Some(h) = s.lock().unwrap().take() { h.close(); }
                            true
                        }
                        _ => false,
                    }
                }),
                ..AppSpec::new("Main", (50.0, 30.0), || Arc::new(Mutex::new(None)), |_, _| {
                    el().key("desk-main").w_full().h_full().fill(RED)
                })
            };
            let app = App::new(main_spec).init(move || slot);
            vec![WindowSpec::from_app("main", app).options(WindowOptions {
                position: Some((20, 20)),
                physical_size: Some((100, 60)),
                ..Default::default()
            })]
        })
        .unwrap()
        .expect("desktop run returns headless report");
        let img = crate::tooling::test_png::open(&snap_path).unwrap();
        let tree_val: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree_path).unwrap()).unwrap();
        (img, tree_val, run)
    };

    let (open_img, open_tree, open_run) = run_case("0.2", snap.file_name().unwrap().to_str().unwrap(), tree.file_name().unwrap().to_str().unwrap());
    let p_main = open_img.get_pixel(70, 50).0;
    let p_pop = open_img.get_pixel(190, 70).0;
    assert!(p_main[0] > 245 && p_main[2] < 10, "main window is red: {p_main:?}");
    assert!(p_pop[2] > 245 && p_pop[0] < 10, "popout-1 is composited in blue: {p_pop:?}");
    assert_eq!(open_tree["title"], "Desktop Popout");
    let win_keys: Vec<&str> = open_tree["windows"].as_array().unwrap().iter().filter_map(|w| w["key"].as_str()).collect();
    assert_eq!(win_keys, vec!["main", "popout-1"]);
    let pop_frame = open_run.windows_at(0.2).into_iter().find(|f| f.key == "popout-1").unwrap();
    assert!((pop_frame.visible, pop_frame.focused) == (true, true));

    // 2. After 'c' at 0.3 closes popout-1 via WindowHandle::close, backdrop shows at (190, 70) and main regains focus.
    let (closed_img, _, closed_run) = run_case("0.4", "desktop-closed.png", "desktop-closed.json");
    assert_eq!(closed_img.get_pixel(190, 70).0, [128, 128, 128, 255], "popout-1 is gone after WindowHandle::close");
    let frames = closed_run.windows_at(0.4);
    let main_f = frames.iter().find(|f| f.key == "main").unwrap();
    let pop_f = frames.iter().find(|f| f.key == "popout-1").unwrap();
    assert_eq!((main_f.visible, main_f.focused), (true, true));
    assert_eq!((pop_f.visible, pop_f.focused), (false, false));

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn args_help_mentions_open_window() {
    let args = Args::parse_from(["--window", "popout-1", "--snap", "a.png"].map(String::from).into());
    assert_eq!(args.window.as_deref(), Some("popout-1"));
    assert!(args.headless());
}

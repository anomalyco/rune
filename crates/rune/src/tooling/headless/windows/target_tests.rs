//! Deterministic unit and headless end-to-end tests for `--window KEY` scoping in `--script`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_json::Value;

use super::*;
use crate::desktop::displays::VirtualDesktop;
use crate::tooling::{Args, Ev, Kind, Pos};
use crate::{
    App, AppSpec, Color, Cx, El, Key, KeyEvent, Mods, RunOptions, SharedWindowSpec, TextEdit,
    TextStyle, Tx, WindowOptions, WindowSpec, col, el, open_window, text, text_input,
};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rune-window-target-{tag}-{}", std::process::id()));
    if dir.exists() { std::fs::remove_dir_all(&dir).unwrap(); }
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ev_key(kind: Kind, key: &str) -> Ev {
    Ev { t: 0.1, kind, pos: Pos::Key(key.to_owned()) }
}

fn ev_rel(kind: Kind) -> Ev {
    Ev { t: 0.1, kind, pos: Pos::Rel(0.0, 0.0) }
}

fn build_shared_pool(
    args: &Args,
    compose_options: WindowOptions,
    compose_clipped_body: bool,
) -> (WindowPool, VirtualDesktop) {
    struct State {
        clipped: bool,
    }
    fn main_view(_: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().children([
            el().key("main-only").size(60.0, 20.0),
            el().key("body").size(40.0, 20.0),
        ])
    }
    fn compose_view(s: &State, _: &mut Cx<State>) -> El {
        if s.clipped {
            col().w_full().h_full().clip_soft(0.0).children([
                el().size(100.0, 200.0),
                el().key("body").size(100.0, 40.0),
            ])
        } else {
            col().w_full().h_full().children([
                el().key("to").size(120.0, 30.0),
                el().size(120.0, 30.0),
                el().key("body").size(120.0, 40.0),
            ])
        }
    }

    let spec = AppSpec::new("Main", (200.0, 120.0), || State { clipped: false }, main_view);
    let mut app = App::new(spec).init(move || State { clipped: compose_clipped_body });
    let _compose_handle = app.shared_window(
        SharedWindowSpec::new("compose", "Compose", (160.0, 120.0), compose_view)
            .options(compose_options),
    );
    let extra = std::mem::take(&mut app.windows);
    let main_spec: crate::AnyWindowSpec = WindowSpec::from_app("main", app).into();
    let specs: Vec<crate::AnyWindowSpec> = std::iter::once(main_spec).chain(extra).collect();
    let desktop = crate::tooling::try_desktop(args, None).unwrap();
    let wake = HeadlessWake::default();
    let selected = args.window.as_deref().and_then(|k| specs.iter().position(|w| w.key() == k));
    let hosted: Vec<HostedWindow> = specs
        .into_iter()
        .enumerate()
        .map(|(i, w)| w.into_headless(args, selected == Some(i), i == 0, 1.0, true, wake.clone()))
        .collect::<Result<_, _>>()
        .unwrap();
    let mut pool = WindowPool::new(hosted, args, &desktop, 1.0, true, wake).unwrap();
    for w in &mut pool.windows {
        w.app.frame(0.0);
    }
    (pool, desktop)
}

#[test]
fn window_flag_targets_hidden_shared_secondary_window_and_preserves_capture() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--window", "compose", "--scale", "1"].map(String::from).into());
    let hidden = { let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o };
    let (mut pool, desktop) = build_shared_pool(&args, hidden, false);

    assert_eq!(pool.capture, Some(1), "--window compose selects secondary window");
    assert_eq!(pool.active, Some(1), "hidden --window compose still starts script-active");
    assert!(!pool.windows[1].visible(), "window lifecycle visibility is preserved");

    // Key "body" exists in both main (at y=30) and compose (at y=80); must resolve in compose.
    let (idx_move, pt_move) = pool.resolve_script_target(&ev_key(Kind::Move, "body")).unwrap();
    assert_eq!(idx_move, 1);
    assert!((pt_move.0 - 60.0).abs() < 1.0 && (pt_move.1 - 80.0).abs() < 1.0, "got {pt_move:?}");

    let (idx_down, pt_down) = pool.resolve_script_target(&ev_key(Kind::Down, "body")).unwrap();
    assert_eq!(idx_down, 1);
    assert_eq!(pt_down, pt_move);
    assert_eq!(pool.pointer_captured, Some(1));

    // Intervening frame drain / settle_active must not steal focus or drop pointer capture.
    pool.drain_all(&args, &desktop, 0.12, Some(7)).unwrap();
    assert_eq!(pool.active, Some(1), "settle_active keeps hidden --window target active");
    assert_eq!(pool.pointer_captured, Some(1), "settle_active keeps pointer capture across tap hold");

    let (idx_up, _) = pool.resolve_script_target(&ev_rel(Kind::Up)).unwrap();
    assert_eq!(idx_up, 1);
    assert_eq!(pool.pointer_captured, None);

    // Keyboard and focus_key events route to compose, not main.
    let key_ev = ev_rel(Kind::Key(KeyEvent { key: Key::Enter, mods: Mods::default() }, false));
    assert_eq!(pool.resolve_script_target(&key_ev).unwrap().0, 1);
    let focus_ev = ev_rel(Kind::FocusKey { key: "to".into(), ring: true });
    assert_eq!(pool.resolve_script_target(&focus_ev).unwrap().0, 1);

    // await_key lookup is scoped to compose even while hidden.
    assert!(pool.any_has_key("to"), "finds key in hidden --window target");
    assert!(!pool.any_has_key("main-only"), "does not match key from primary window");

    // Missing key in compose errors instead of falling back to main.
    let err = pool.resolve_script_target(&ev_key(Kind::Down, "main-only")).unwrap_err();
    assert!(err.contains(r#"no element with key "main-only""#), "unexpected error: {err}");
    assert_eq!(pool.active, Some(1), "failed lookup does not switch active window to primary");
}

#[test]
fn window_flag_does_not_fall_back_to_primary_when_key_missing_or_clipped() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--window", "compose", "--scale", "1"].map(String::from).into());
    let (mut pool, _) = build_shared_pool(&args, WindowOptions::default(), true);

    assert_eq!(pool.capture, Some(1));
    assert_eq!(pool.active, Some(1));

    let missing = pool.resolve_script_target(&ev_key(Kind::Down, "main-only")).unwrap_err();
    assert!(missing.contains(r#"no element with key "main-only""#), "got {missing}");
    assert_eq!(pool.active, Some(1));

    // "body" is shown in main but clipped out of view in compose: must report compose's diagnostic.
    let clipped = pool.resolve_script_target(&ev_key(Kind::Down, "body")).unwrap_err();
    assert!(clipped.contains("is not shown"), "expected compose visibility error, got: {clipped}");
    assert_eq!(pool.active, Some(1));

    // Drag Pos::Toward must also stay scoped to compose.
    let toward = Ev { t: 0.1, kind: Kind::Move, pos: Pos::Toward("main-only".into(), 0.5) };
    let toward_err = pool.resolve_script_target(&toward).unwrap_err();
    assert!(toward_err.contains(r#"no element with key "main-only""#), "got {toward_err}");
}

#[test]
fn window_flag_dynamic_hidden_target_wins_over_sibling_and_allows_explicit_switch() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--window", "compose", "--scale", "1"].map(String::from).into());
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let main_spec = AppSpec::new("Main", (200.0, 120.0), || (), |_, _| {
        el().key("main-only").size(80.0, 30.0)
    });
    let main = HostedWindow::from_app(
        "main".into(),
        App::new(main_spec),
        WindowOptions::default(),
        None,
        false,
        &args,
        false,
        true,
        1.0,
        true,
        wake.clone(),
    )
    .unwrap();
    let mut pool = WindowPool::new(vec![main], &args, &desktop, 1.0, true, wake).unwrap();
    pool.windows[0].app.frame(0.0);

    // Before compose opens, script events target main so the script can trigger opening it.
    assert_eq!(pool.capture, None);
    assert_eq!(pool.resolve_script_target(&ev_key(Kind::Move, "main-only")).unwrap().0, 0);

    // Opening hidden target "compose" and visible sibling "helper" in the same batch activates "compose".
    let compose_app = AppSpec::new("Compose", (140.0, 90.0), || (), |_, _| {
        el().key("compose-field").size(100.0, 30.0)
    });
    let helper_app = AppSpec::new("Helper", (100.0, 60.0), || (), |_, _| {
        el().key("helper-btn").size(80.0, 20.0)
    });
    drop(open_window(
        WindowSpec::new("compose", compose_app)
            .options({ let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o }),
    ));
    drop(open_window(WindowSpec::new("helper", helper_app)));
    assert!(pool.drain_opened(&args, &desktop, Some(1), false).unwrap());

    assert_eq!(pool.capture, Some(1));
    assert_eq!(pool.active, Some(1), "selected hidden --window target beats visible sibling");
    assert_eq!(pool.resolve_script_target(&ev_key(Kind::Move, "compose-field")).unwrap().0, 1);

    // Explicit script window switch still works back and forth across hidden compose.
    pool.select_window("main").unwrap();
    assert_eq!(pool.active, Some(0));
    assert_eq!(pool.resolve_script_target(&ev_key(Kind::Move, "main-only")).unwrap().0, 0);
    assert!(pool.resolve_script_target(&ev_key(Kind::Move, "compose-field")).is_err());

    pool.select_window("compose").unwrap();
    pool.drain_all(&args, &desktop, 0.2, Some(2)).unwrap();
    assert_eq!(pool.active, Some(1));
    assert_eq!(pool.resolve_script_target(&ev_key(Kind::Move, "compose-field")).unwrap().0, 1);

    // Closing the target window restores focus and key resolution to the remaining visible window.
    pool.windows[1].keep_running = false;
    pool.windows[1].close();
    pool.settle_active();
    assert!(pool.windows[1].finished());
    assert_eq!(pool.resolve_script_target(&ev_key(Kind::Move, "main-only")).unwrap().0, 0);
}

#[test]
fn window_flag_targets_click_through_secondary_window() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--window", "compose", "--scale", "1"].map(String::from).into());
    let click_through = { let mut __o: crate::WindowOptions = Default::default(); __o.click_through = true; __o };
    let (mut pool, desktop) = build_shared_pool(&args, click_through, false);

    assert_eq!(pool.capture, Some(1));
    assert_eq!(pool.active, Some(1));
    pool.drain_all(&args, &desktop, 0.05, Some(1)).unwrap();
    assert_eq!(pool.active, Some(1));
    assert_eq!(pool.resolve_script_target(&ev_key(Kind::Down, "to")).unwrap().0, 1);
}

#[test]
fn without_window_flag_keeps_cross_window_visible_key_fallback() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let (mut pool, _) = build_shared_pool(&args, WindowOptions::default(), false);

    assert_eq!(pool.capture, Some(0));
    assert_eq!(pool.active, Some(0));
    assert_eq!(pool.resolve_script_target(&ev_key(Kind::Move, "to")).unwrap().0, 1);
    assert!(pool.any_has_key("to"));
}

#[test]
fn hidden_shared_compose_window_script_taps_types_ime_and_focuses_secondary() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("hidden-compose-e2e");
    let script = dir.join("compose.json");
    let snap = dir.join("compose.png");
    let tree = dir.join("compose.json.tree");

    std::fs::write(&script, r#"{"events": [
        { "t": 0.05, "hold": 0.05, "type": "tap", "key": "body" },
        { "t": 0.15, "type": "type", "text": "hi", "every": 0.02 },
        { "t": 0.22, "type": "ime", "commit": "!" },
        { "t": 0.25, "focus_key": "to" },
        { "t": 0.28, "type": "type", "text": "ok", "every": 0.02 }
    ]}"#).unwrap();

    struct Out {
        main_body: String,
        compose_to: String,
        compose_body: String,
    }
    struct State {
        main_body: TextEdit,
        to: TextEdit,
        body: TextEdit,
        out: Arc<Mutex<Out>>,
    }

    fn sync_out(s: &State) {
        let mut o = s.out.lock().unwrap();
        o.main_body = s.main_body.text.clone();
        o.compose_to = s.to.text.clone();
        o.compose_body = s.body.text.clone();
    }

    fn main_view(s: &State, _: &mut Cx<State>) -> El {
        sync_out(s);
        col().w_full().h_full().fill(RED).children([
            text_input(&s.main_body, TextStyle::new(14.0, 400.0))
                .on_edit(|s: &mut State| &mut s.main_body)
                .key("body")
                .size(160.0, 32.0),
        ])
    }

    fn compose_view(s: &State, _: &mut Cx<State>) -> El {
        sync_out(s);
        col().w_full().h_full().fill(BLUE).children([
            text_input(&s.to, TextStyle::new(14.0, 400.0))
                .on_edit(|s: &mut State| &mut s.to)
                .key("to")
                .size(140.0, 28.0),
            text_input(&s.body, TextStyle::new(14.0, 400.0))
                .on_edit(|s: &mut State| &mut s.body)
                .key("body")
                .size(140.0, 40.0),
            text(format!("body:{}", s.body.text)).key("body-echo"),
        ])
    }

    let out = Arc::new(Mutex::new(Out {
        main_body: String::new(),
        compose_to: String::new(),
        compose_body: String::new(),
    }));
    let out_init = Arc::clone(&out);
    let spec = AppSpec::new("Mail", (240.0, 140.0), || unreachable!(), main_view);
    let mut app = App::new(spec).init(move || State {
        main_body: TextEdit::new("primary"),
        to: TextEdit::new(""),
        body: TextEdit::new(""),
        out: out_init,
    });
    let _compose = app.shared_window(
        SharedWindowSpec::new("compose", "Compose", (160.0, 100.0), compose_view)
            .options({ let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o }),
    );

    let args = [
        "--window", "compose",
        "--script", script.to_str().unwrap(),
        "--fps", "30",
        "--scale", "1",
        "--at", "0.40",
        "--snap", snap.to_str().unwrap(),
        "--tree", tree.to_str().unwrap(),
    ];
    app.args(args.map(String::from)).try_run().unwrap();

    let final_out = out.lock().unwrap();
    assert_eq!(final_out.main_body, "primary", "primary window field was not modified");
    assert_eq!(final_out.compose_body, "hi!", "tap, type, and IME commit went to compose body");
    assert_eq!(final_out.compose_to, "ok", "focus_key and type went to compose to");

    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (160, 100), "snap uses compose viewport size");
    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_json["title"], "Compose");
    let echo = tree_json["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"] == "body-echo")
        .unwrap();
    assert_eq!(echo["text"], "body:hi!");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn t0_script_event_resolves_key_in_poll_opened_secondary_window() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("t0-poll-open");
    let script = dir.join("script.json");
    let tree = dir.join("tree.json");
    std::fs::write(&script, r#"[{ "t": 0.0, "type": "tap", "key": "target-btn" }]"#).unwrap();

    struct State {
        opened: bool,
        main_hits: Arc<AtomicUsize>,
        compose_hits: Arc<AtomicUsize>,
    }

    fn compose_view(_: &State, _: &mut Cx<State>) -> El {
        el().key("target-btn").w_full().h_full().fill(GREEN).on_press(|s: &mut State| {
            s.compose_hits.fetch_add(1, Ordering::SeqCst);
        })
    }

    fn main_view(_: &State, _: &mut Cx<State>) -> El {
        el().key("target-btn").w_full().h_full().fill(RED).on_press(|s: &mut State| {
            s.main_hits.fetch_add(1, Ordering::SeqCst);
        })
    }

    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        if !s.opened {
            s.opened = true;
            drop(tx.open_shared_window(
                SharedWindowSpec::new("compose", "Compose", (100.0, 60.0), compose_view)
                    .options({ let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o }),
            ));
        }
        false
    }

    let main_hits = Arc::new(AtomicUsize::new(0));
    let compose_hits = Arc::new(AtomicUsize::new(0));
    let mh = Arc::clone(&main_hits);
    let ch = Arc::clone(&compose_hits);
    let spec = AppSpec {
        poll: Some(poll),
        ..AppSpec::new("Main", (120.0, 80.0), || unreachable!(), main_view)
    };
    let args = [
        "--window", "compose",
        "--script", script.to_str().unwrap(),
        "--scale", "1",
        "--at", "0.10",
        "--tree", tree.to_str().unwrap(),
    ];
    App::new(spec)
        .init(move || State { opened: false, main_hits: mh, compose_hits: ch })
        .args(args.map(String::from))
        .try_run()
        .unwrap();

    assert_eq!(main_hits.load(Ordering::SeqCst), 0, "primary target-btn was not pressed");
    assert_eq!(compose_hits.load(Ordering::SeqCst), 1, "t=0 tap resolved in poll-opened compose");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn desktop_window_flag_focuses_selected_window_for_initial_key_resolution() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("desktop-window-flag");
    let backdrop = dir.join("backdrop.png");
    let script = dir.join("script.json");
    let tree = dir.join("tree.json");
    crate::tooling::test_png::RgbaImage::from_pixel(360, 120, [0, 0, 0, 255]).save(&backdrop).unwrap();
    std::fs::write(&script, r#"[
        { "t": 0.05, "type": "tap", "key": "body" },
        { "t": 0.15, "type": "key", "name": "Enter" }
    ]"#).unwrap();

    let hits = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let got_key = Arc::new(AtomicBool::new(false));
    let h_main = Arc::clone(&hits);
    let h_comp = Arc::clone(&hits);
    let h_other = Arc::clone(&hits);
    let k_comp = Arc::clone(&got_key);

    type DeskState = (&'static str, Arc<Mutex<Vec<&'static str>>>, Option<Arc<AtomicBool>>);
    fn desk_view(_: &DeskState, _: &mut Cx<DeskState>) -> El {
        el().key("body").w_full().h_full().fill(BLUE).on_press(|(win_key, log, _): &mut DeskState| {
            log.lock().unwrap().push(*win_key);
        })
    }
    fn desk_key((_, _, key_flag): &mut DeskState, ev: &KeyEvent, _: &mut Tx) -> bool {
        if ev.key == Key::Enter && let Some(flag) = key_flag {
            flag.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }
    let make = |key: &'static str, pos: (i32, i32), on_top: bool, h: Arc<Mutex<Vec<&'static str>>>, k: Option<Arc<AtomicBool>>| {
        let spec = AppSpec {
            on_key: Some(desk_key),
            ..AppSpec::new(key, (80.0, 60.0), || unreachable!(), desk_view)
        };
        let app = App::new(spec).init(move || (key, h, k));
        WindowSpec::from_app(key, app).options({ let mut __o: crate::WindowOptions = Default::default(); __o.borderless = true; __o.always_on_top = on_top; __o.position = Some(pos); __o })
    };

    let args = [
        "--desktop", backdrop.to_str().unwrap(),
        "--window", "compose",
        "--script", script.to_str().unwrap(),
        "--scale", "1",
        "--fps", "20",
        "--at", "0.25",
        "--tree", tree.to_str().unwrap(),
    ];
    crate::try_run_windows_with_args(RunOptions::default(), args.map(String::from), move |_| {
        vec![
            make("main", (10, 20), true, h_main, None),
            make("compose", (120, 20), false, h_comp, Some(k_comp)),
            make("other", (230, 20), false, h_other, None),
        ]
    })
    .unwrap();

    assert_eq!(*hits.lock().unwrap(), vec!["compose"], "tap resolved in --window compose first");
    assert!(got_key.load(Ordering::SeqCst), "Enter reached --window compose");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn probe_order_and_default_target_skip_finished_windows() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let make = |key: &'static str, primary: bool| {
        HostedWindow::from_app(
            key.into(),
            App::new(AppSpec::new(key, (100.0, 80.0), || (), |_: &(), _: &mut Cx<()>| el())),
            WindowOptions::default(),
            None,
            false,
            &args,
            primary,
            primary,
            1.0,
            true,
            wake.clone(),
        )
        .unwrap()
    };
    let mut pool = WindowPool::new(
        vec![make("main", true), make("mid", false), make("top", false)],
        &args,
        &desktop,
        1.0,
        true,
        wake,
    )
    .unwrap();
    pool.z = vec![0, 1, 2];
    pool.active = Some(2);
    pool.capture = Some(0);
    assert_eq!(pool.probe_order(), vec![2, 1, 0]);
    assert_eq!(pool.default_target(), 2);

    // Closing active without settle_active skips it and falls back to live capture.
    pool.windows[2].keep_running = false;
    pool.windows[2].close();
    assert!(pool.windows[2].finished());
    assert_eq!(pool.probe_order(), vec![1, 0]);
    assert_eq!(pool.default_target(), 0);

    // Closing capture as well falls back to the frontmost live window in z-order.
    pool.windows[0].keep_running = false;
    pool.windows[0].close();
    assert!(pool.windows[0].finished());
    assert_eq!(pool.probe_order(), vec![1]);
    assert_eq!(pool.default_target(), 1);

    // Once every window is finished, probe_order is empty and default_target falls back to 0.
    pool.windows[1].keep_running = false;
    pool.windows[1].close();
    assert!(pool.windows[1].finished());
    assert!(pool.probe_order().is_empty());
    assert_eq!(pool.default_target(), 0);
}
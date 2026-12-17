//! Unit and end-to-end headless tests for secondary native windows sharing app state `S`
//! (`App::shared_window`, `Tx::open_shared_window`, `AppHandle::open_shared_window`,
//! `SharedWindowSpec<S>`, cross-window dirty/wake fan-out, per-window focus, close/reopen,
//! `--window KEY`, and `--desktop`).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_json::Value;

use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
use crate::runtime::{Env, Runtime, SharedState};
use crate::{
    App, AppSpec, Color, Cx, El, Key, KeyEvent, Mods, SharedWindowSpec, Spring, TextEdit, TextStyle,
    Tx, WindowHandle, WindowOptions, WindowSpec, col, el, text, text_input,
};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const YELLOW: Color = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rune-shared-window-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn shared_window_spec_is_send_even_for_non_send_state() {
    fn assert_send<T: Send + 'static>() {}
    assert_send::<SharedWindowSpec<Rc<Cell<u32>>>>();
}

#[test]
fn shared_window_state_syncs_wakes_peers_and_drops_secondary_cleanly() {
    struct DropSpy(Rc<Cell<usize>>);
    impl Drop for DropSpy {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    struct State {
        count: usize,
        note: TextEdit,
        _spy: DropSpy,
    }

    fn view_a(s: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 120.0).children([
            el().key(format!("a-count-{}", s.count)).size(80.0, 30.0).on_press(|s: &mut State| {
                s.count += 1;
            }),
            text_input(&s.note, TextStyle::new(14.0, 400.0)).on_edit(|s: &mut State| &mut s.note).key("a-field").size(180.0, 30.0),
            text(format!("A:{}", s.note.text)).key("a-note"),
        ])
    }

    fn view_b(s: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 120.0).children([
            el().key(format!("b-count-{}", s.count)).size(80.0, 30.0).on_press(|s: &mut State| {
                s.count += 10;
            }),
            text_input(&s.note, TextStyle::new(14.0, 400.0)).on_edit(|s: &mut State| &mut s.note).key("b-field").size(180.0, 30.0),
            text(format!("B:{}", s.note.text)).key("b-note"),
        ])
    }

    let drops = Rc::new(Cell::new(0));
    let wakes_a = Arc::new(AtomicUsize::new(0));
    let wakes_b = Arc::new(AtomicUsize::new(0));
    let waker_a = {
        let w = wakes_a.clone();
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); })
    };
    let waker_b = {
        let w = wakes_b.clone();
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); })
    };

    let shared = SharedState::empty();
    let state = State {
        count: 0,
        note: TextEdit::new("init"),
        _spy: DropSpy(drops.clone()),
    };
    let rt_a = Runtime::new(state, view_a, (200.0, 120.0), Env::new(true, 1.0));
    let mut host_a = HostRuntime::from_owned_with_shared(
        Box::new(rt_a),
        Rc::clone(&shared),
        waker_a,
        SharedWindowDefaults::default(),
    );

    let spec_b = SharedWindowSpec::new("inspector", "Inspector", (200.0, 120.0), view_b);
    let mut host_b = HostRuntime::Shared(shared_runtime_for_spec(
        &spec_b,
        Rc::clone(&shared),
        (200.0, 120.0),
        Env::new(true, 1.0),
        waker_b,
        None,
        false,
    ));

    // Initial frame on both windows.
    host_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    assert!(host_a.core().find("a-count-0").is_some());
    assert!(host_b.core().find("b-count-0").is_some());
    assert_eq!(wakes_a.load(Ordering::Relaxed), 0);
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0);

    // Mutate S in Window A via on_press -> Window B wakes and becomes stale; Window A does not wake itself.
    let (ax, ay) = host_a.core().find("a-count-0").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, ax, ay);
        core.pointer_up(app, ax, ay);
        core.frame(app, 1.0 / 60.0);
    });
    assert!(host_a.core().find("a-count-1").is_some());
    assert_eq!(wakes_a.load(Ordering::Relaxed), 0, "origin window does not self-wake");
    assert_eq!(wakes_b.load(Ordering::Relaxed), 1, "peer window wakes when A mutates S");
    assert!(host_b.is_shared_stale(), "peer window is immediately marked stale");

    // Next frame on Window B reflects count == 1 immediately.
    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert!(host_b.core().find("b-count-1").is_some());
    assert!(!host_b.is_shared_stale());

    // Mutate S in Window B via on_press -> Window A wakes and reflects count == 11 on next frame.
    let (bx, by) = host_b.core().find("b-count-1").unwrap();
    host_b.with_driver(&mut |core, app| {
        core.pointer_down(app, bx, by);
        core.pointer_up(app, bx, by);
        core.frame(app, 1.0 / 60.0);
    });
    assert!(host_b.core().find("b-count-11").is_some());
    assert_eq!(wakes_a.load(Ordering::Relaxed), 1, "primary wakes when B mutates S");
    assert!(host_a.is_shared_stale());
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert!(host_a.core().find("a-count-11").is_some());

    // Mutate TextEdit in Window B via text input -> Window A sees the new text AND keeps independent focus.
    host_a.update(|_, tx| tx.focus("a-field", false));
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    host_b.update(|_, tx| tx.focus("b-field", false));
    host_b.with_driver(&mut |core, app| {
        core.frame(app, 1.0 / 60.0);
        core.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
        core.frame(app, 1.0 / 60.0);
    });
    assert!(
        host_a.core().semantic_view().focus_path().is_some_and(|p| p.ends_with("a-field")),
        "Window A keeps its own focus: {:?}",
        host_a.core().semantic_view().focus_path()
    );
    assert!(
        host_b.core().semantic_view().focus_path().is_some_and(|p| p.ends_with("b-field")),
        "Window B keeps its own focus: {:?}",
        host_b.core().semantic_view().focus_path()
    );
    assert!(host_a.is_shared_stale(), "text input mutation in B marks A stale");
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert_eq!(host_a.with_state_ref(|s| s.note.text.clone()), "init!");

    // Closing/dropping Window B drops only Window B — S stays alive and Window A stops waking old B.
    let wakes_b_before_drop = wakes_b.load(Ordering::Relaxed);
    drop(host_b);
    assert_eq!(drops.get(), 0, "dropping secondary window must NOT drop shared S");
    host_a.update(|s, _| s.count += 100);
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert!(host_a.core().find("a-count-111").is_some());
    assert_eq!(
        wakes_b.load(Ordering::Relaxed),
        wakes_b_before_drop,
        "dropped peer is unsubscribed and never woken again"
    );

    // Re-opening a new Window B over the same SharedState immediately sees count == 111.
    let wakes_b2 = Arc::new(AtomicUsize::new(0));
    let waker_b2 = {
        let w = wakes_b2.clone();
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); })
    };
    let mut host_b2 = HostRuntime::Shared(shared_runtime_for_spec(
        &spec_b,
        Rc::clone(&shared),
        (200.0, 120.0),
        Env::new(true, 1.0),
        waker_b2,
        None,
        false,
    ));
    host_b2.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    assert!(host_b2.core().find("b-count-111").is_some());
    drop(host_b2);
    drop(host_a);
    drop(shared);
    assert_eq!(drops.get(), 1, "shared S drops once when last owner drops");
}

#[test]
fn shared_window_startup_syncs_mutations_both_ways_in_headless() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("startup");
    let script = dir.join("script.json");
    let snap = dir.join("inspector.png");
    let tree = dir.join("inspector.json");

    std::fs::write(&script, r#"[
        { "t": 0.05, "window": "main", "type": "tap", "key": "main-inc" },
        { "t": 0.15, "window": "inspector", "type": "tap", "key": "insp-inc" }
    ]"#).unwrap();

    #[derive(Default)]
    struct AppState {
        count: usize,
        seen_in_main: Arc<AtomicUsize>,
        seen_in_insp: Arc<AtomicUsize>,
    }

    fn main_view(s: &AppState, _: &mut Cx<AppState>) -> El {
        s.seen_in_main.store(s.count, Ordering::Relaxed);
        let fill = match s.count {
            0 => RED,
            1 => GREEN,
            _ => BLUE,
        };
        el().key("main-inc").w_full().h_full().fill(fill).motion(Spring::NONE).on_press(|s: &mut AppState| {
            s.count += 1;
        })
    }

    fn insp_view(s: &AppState, _: &mut Cx<AppState>) -> El {
        s.seen_in_insp.store(s.count, Ordering::Relaxed);
        let fill = match s.count {
            0 => RED,
            1 => GREEN,
            _ => BLUE,
        };
        col().w_full().h_full().fill(fill).motion(Spring::NONE).children([
            el().key("insp-inc").size(120.0, 40.0).on_press(|s: &mut AppState| {
                s.count += 10;
            }),
            el().key(format!("insp-count-{}", s.count)).size(40.0, 20.0),
        ])
    }

    let seen_main = Arc::new(AtomicUsize::new(999));
    let seen_insp = Arc::new(AtomicUsize::new(999));
    let sm = seen_main.clone();
    let si = seen_insp.clone();

    let spec = AppSpec::new("Main App", (200.0, 120.0), AppState::default, main_view);
    let mut app = App::new(spec).init(move || AppState {
        count: 0,
        seen_in_main: sm,
        seen_in_insp: si,
    });
    let _insp = app.shared_window(SharedWindowSpec::new("inspector", "Inspector Panel", (140.0, 90.0), insp_view));

    let args = [
        "--window", "inspector",
        "--script", script.to_str().unwrap(),
        "--at", "0.30",
        "--scale", "1",
        "--snap", snap.to_str().unwrap(),
        "--tree", tree.to_str().unwrap(),
    ];
    app.args(args.map(String::from)).try_run().unwrap();

    assert_eq!(seen_main.load(Ordering::Relaxed), 11, "main rebuilt and saw inspector's mutation");
    assert_eq!(seen_insp.load(Ordering::Relaxed), 11, "inspector saw both mutations");

    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (140, 90), "snap uses inspector's own viewport size");
    let px = img.get_pixel(70, 45).0;
    assert!(px[2] > 245 && px[0] < 10 && px[1] < 10, "inspector shows BLUE after mutations: {px:?}");

    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_json["title"], "Inspector Panel");
    let keys: Vec<&str> = tree_json["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert!(keys.contains(&"insp-count-11"), "inspector tree has updated state key: {keys:?}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn shared_window_runtime_open_via_tx_close_and_reopen_in_headless() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("tx-lifecycle");
    let script = dir.join("script.json");
    let snap = dir.join("main.png");
    let tree = dir.join("main.json");

    std::fs::write(&script, r#"[
        { "t": 0.05, "hold": 0.02, "window": "main", "type": "tap", "key": "open-insp" },
        { "t": 0.15, "hold": 0.02, "window": "main", "type": "tap", "key": "main-inc" },
        { "t": 0.25, "hold": 0.02, "window": "inspector", "type": "tap", "key": "insp-inc" },
        { "t": 0.35, "hold": 0.02, "window": "inspector", "type": "tap", "key": "insp-close" },
        { "t": 0.45, "hold": 0.02, "window": "main", "type": "tap", "key": "main-inc" },
        { "t": 0.55, "hold": 0.02, "window": "main", "type": "tap", "key": "open-insp" },
        { "t": 0.65, "hold": 0.02, "window": "inspector", "type": "tap", "key": "insp-inc" }
    ]"#).unwrap();

    struct Log {
        insp_opens: AtomicUsize,
        insp_closes: AtomicUsize,
        insp_counts: Mutex<Vec<usize>>,
        final_main_count: AtomicUsize,
    }

    struct AppState {
        count: usize,
        log: Arc<Log>,
        inspector: Option<WindowHandle>,
    }

    fn insp_view(s: &AppState, _: &mut Cx<AppState>) -> El {
        let mut counts = s.log.insp_counts.lock().unwrap();
        if counts.last().copied() != Some(s.count) {
            counts.push(s.count);
        }
        drop(counts);
        col().w_full().h_full().fill(BLUE).children([
            el().key("insp-inc").size(80.0, 30.0).on_press(|s: &mut AppState| {
                s.count += 10;
            }),
            el().key("insp-close").size(80.0, 30.0).on_press(|_: &mut AppState, tx: &mut Tx| {
                tx.close_window();
            }),
        ])
    }

    fn main_view(s: &AppState, _: &mut Cx<AppState>) -> El {
        s.log.final_main_count.store(s.count, Ordering::Relaxed);
        col().w_full().h_full().fill(if s.count == 23 { GREEN } else { RED }).motion(Spring::NONE).children([
            el().key("open-insp").size(80.0, 30.0).on_press(|s: &mut AppState, tx: &mut Tx| {
                s.log.insp_opens.fetch_add(1, Ordering::Relaxed);
                let h = tx.open_shared_window(
                    SharedWindowSpec::new("inspector", "Detached Inspector", (120.0, 80.0), insp_view)
                        .on_close(|s: &mut AppState, _| {
                            s.log.insp_closes.fetch_add(1, Ordering::Relaxed);
                            s.count += 1;
                            s.inspector = None;
                        }),
                );
                s.inspector = Some(h);
            }),
            el().key("main-inc").size(80.0, 30.0).on_press(|s: &mut AppState| {
                s.count += 1;
            }),
            el().key(format!("main-count-{}", s.count)).size(80.0, 20.0),
        ])
    }

    let log = Arc::new(Log {
        insp_opens: AtomicUsize::new(0),
        insp_closes: AtomicUsize::new(0),
        insp_counts: Mutex::new(Vec::new()),
        final_main_count: AtomicUsize::new(0),
    });
    let log_init = log.clone();

    let spec = AppSpec::new(
        "Main",
        (160.0, 120.0),
        || unreachable!("overridden by App::init"),
        main_view,
    );
    let args = [
        "--script", script.to_str().unwrap(),
        "--at", "0.75",
        "--scale", "1",
        "--snap", snap.to_str().unwrap(),
        "--tree", tree.to_str().unwrap(),
    ];
    App::new(spec)
        .init(move || AppState { count: 0, log: log_init, inspector: None })
        .args(args.map(String::from))
        .try_run()
        .unwrap();

    assert_eq!(log.insp_opens.load(Ordering::Relaxed), 2, "inspector opened twice");
    assert_eq!(log.insp_closes.load(Ordering::Relaxed), 1, "inspector on_close ran once");
    assert_eq!(log.final_main_count.load(Ordering::Relaxed), 23, "main saw full shared sequence");
    let insp_counts = log.insp_counts.lock().unwrap().clone();
    assert!(
        insp_counts.contains(&1) && insp_counts.contains(&11) && insp_counts.contains(&13) && insp_counts.contains(&23),
        "inspector observed live updates across open, close, and reopen: {insp_counts:?}"
    );

    let img = crate::tooling::test_png::open(&snap).unwrap();
    let px = img.get_pixel(140, 100).0;
    assert!(px[1] > 245 && px[0] < 10 && px[2] < 10, "main rendered GREEN for count 23: {px:?}");

    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    let keys: Vec<&str> = tree_json["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert!(keys.contains(&"main-count-23"), "main tree reflects re-opened inspector mutation: {keys:?}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn shared_window_app_handle_open_and_update_syncs_peers() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("handle");
    let snap = dir.join("inspector.png");
    let tree = dir.join("inspector.json");

    struct State {
        value: usize,
    }

    fn main_view(s: &State, _: &mut Cx<State>) -> El {
        el().key(format!("m-{}", s.value)).w_full().h_full().fill(RED)
    }

    fn insp_view(s: &State, _: &mut Cx<State>) -> El {
        let fill = if s.value == 42 { YELLOW } else { BLUE };
        el().key(format!("i-{}", s.value)).w_full().h_full().fill(fill)
    }

    let spec = AppSpec::new("Main", (120.0, 80.0), || State { value: 0 }, main_view);
    let app = App::new(spec);
    let handle = app.handle();
    let _win = handle.open_shared_window(SharedWindowSpec::new("inspector", "Handle Inspector", (100.0, 60.0), insp_view));
    handle.update(|s, _| s.value = 42);

    let args = [
        "--window", "inspector",
        "--scale", "1",
        "--snap", snap.to_str().unwrap(),
        "--tree", tree.to_str().unwrap(),
    ];
    app.args(args.map(String::from)).try_run().unwrap();

    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (100, 60));
    let px = img.get_pixel(50, 30).0;
    assert!(px[0] > 245 && px[1] > 245 && px[2] < 10, "inspector shows YELLOW after handle.update: {px:?}");

    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_json["title"], "Handle Inspector");
    let keys: Vec<&str> = tree_json["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert!(keys.contains(&"i-42"), "inspector tree shows handle.update value: {keys:?}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn shared_window_virtual_desktop_syncs_and_closes_cleanly() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("desktop");
    let backdrop = dir.join("backdrop.png");
    let script = dir.join("script.json");
    let snap = dir.join("desktop.png");

    let img = crate::tooling::test_png::RgbaImage::from_pixel(400, 200, [0, 0, 0, 255]);
    img.save(&backdrop).unwrap();

    std::fs::write(&script, r#"[
        { "t": 0.05, "type": "tap", "key": "a-btn" },
        { "t": 0.15, "type": "tap", "key": "b-btn" }
    ]"#).unwrap();

    #[derive(Default)]
    struct State {
        step: usize,
    }

    fn view_a(s: &State, _: &mut Cx<State>) -> El {
        let fill = match s.step {
            0 => RED,
            1 => GREEN,
            _ => BLUE,
        };
        el().key("a-btn").w_full().h_full().fill(fill).motion(Spring::NONE).on_press(|s: &mut State| {
            s.step = 1;
        })
    }

    fn view_b(s: &State, _: &mut Cx<State>) -> El {
        let fill = match s.step {
            0 => RED,
            1 => GREEN,
            _ => BLUE,
        };
        el().key("b-btn").w_full().h_full().fill(fill).motion(Spring::NONE).on_press(|s: &mut State| {
            s.step = 2;
        })
    }

    let spec = AppSpec::new("Main", (120.0, 100.0), State::default, view_a);
    let mut app = App::new(spec).window_options(WindowOptions {
        borderless: true,
        position: Some((20, 40)),
        ..Default::default()
    });
    let _b = app.shared_window(
        SharedWindowSpec::new("inspector", "Inspector", (120.0, 100.0), view_b).options(WindowOptions {
            borderless: true,
            position: Some((220, 40)),
            ..Default::default()
        }),
    );

    let args = [
        "--desktop", backdrop.to_str().unwrap(),
        "--script", script.to_str().unwrap(),
        "--at", "0.25",
        "--scale", "1",
        "--snap", snap.to_str().unwrap(),
    ];
    app.args(args.map(String::from)).try_run().unwrap();

    let out = crate::tooling::test_png::open(&snap).unwrap();
    let px_a = out.get_pixel(80, 90).0;
    let px_b = out.get_pixel(280, 90).0;
    assert!(px_a[2] > 240 && px_a[0] < 15 && px_a[1] < 15, "Window A reflects Window B's mutation: {px_a:?}");
    assert!(px_b[2] > 240 && px_b[0] < 15 && px_b[1] < 15, "Window B reflects Window A's mutation: {px_b:?}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn shared_window_flatten_and_validate_keys() {
    let spec = AppSpec::new("Main", (200.0, 120.0), || (), |_, _| el());
    let mut app = App::new(spec);
    let _h = app.shared_window(SharedWindowSpec::new("inspector", "Inspector", (120.0, 80.0), |_, _| el()));
    let flat = crate::windows::flatten([WindowSpec::from_app("main", app).boxed()]);
    let keys: Vec<&str> = flat.iter().map(crate::AnyWindowSpec::key).collect();
    assert_eq!(keys, ["main", "inspector"]);
    assert!(!flat[0].is_shared());
    assert!(flat[1].is_shared());
    assert!(crate::windows::validate(&flat).is_ok());

    let spec2 = AppSpec::new("Main", (200.0, 120.0), || (), |_, _| el());
    let mut app2 = App::new(spec2);
    let _dup = app2.shared_window(SharedWindowSpec::new("main", "Dup", (120.0, 80.0), |_, _| el()));
    let flat2 = crate::windows::flatten([WindowSpec::from_app("main", app2).boxed()]);
    assert!(crate::windows::validate(&flat2).is_err(), "duplicate key between primary and shared window is rejected");
}

#[test]
fn shared_window_key_in_single_shared_view_and_all_hooks() {
    #[derive(Default)]
    struct State {
        views: Vec<Option<String>>,
        presses: Vec<Option<String>>,
        polls: Vec<Option<String>>,
        key_captures: Vec<Option<String>>,
        keys: Vec<Option<String>>,
        focuses: Vec<(bool, Option<String>)>,
        mods: Vec<Option<String>>,
        visibilities: Vec<(bool, Option<String>)>,
        imes: Vec<Option<String>>,
        updates: Vec<Option<String>>,
    }

    fn shared_view(s: &State, cx: &mut Cx<State>) -> El {
        let key = cx.window_key().unwrap_or("unbound").to_owned();
        let _ = s.views.len();
        col().size(200.0, 120.0).children([
            el()
                .key(format!("btn-{key}"))
                .size(100.0, 40.0)
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.presses.push(tx.window_key().map(str::to_owned));
                }),
            el().key(format!("caret-{key}")).size(2.0, 18.0).ime_cursor(),
        ])
    }

    fn shared_poll(s: &mut State, _dt: f64, tx: &mut Tx) -> bool {
        s.polls.push(tx.window_key().map(str::to_owned));
        false
    }

    fn shared_key_capture(s: &mut State, _ev: &KeyEvent, tx: &mut Tx) -> bool {
        s.key_captures.push(tx.window_key().map(str::to_owned));
        false
    }

    fn shared_on_key(s: &mut State, _ev: &KeyEvent, tx: &mut Tx) -> bool {
        s.keys.push(tx.window_key().map(str::to_owned));
        true
    }

    fn shared_on_focus(s: &mut State, focused: bool, tx: &mut Tx) {
        s.focuses.push((focused, tx.window_key().map(str::to_owned)));
    }

    fn shared_on_mods(s: &mut State, _mods: Mods, tx: &mut Tx) {
        s.mods.push(tx.window_key().map(str::to_owned));
    }

    fn shared_on_visibility(s: &mut State, visible: bool, tx: &mut Tx) {
        s.visibilities.push((visible, tx.window_key().map(str::to_owned)));
    }

    fn shared_on_ime(s: &mut State, _ime: &crate::Ime, tx: &mut Tx) -> bool {
        s.imes.push(tx.window_key().map(str::to_owned));
        true
    }

    let shared = SharedState::empty();
    let mut rt_main = Runtime::new(State::default(), shared_view, (200.0, 120.0), Env::new(true, 1.0));
    rt_main.set_window_key(Some("main"));
    rt_main.poll = Some(shared_poll);
    rt_main.on_key = Some(shared_on_key);
    let mut host_main = HostRuntime::from_owned_with_shared(
        Box::new(rt_main),
        Rc::clone(&shared),
        Arc::new(|| {}),
        SharedWindowDefaults::default(),
    );

    let make_panel = |key: &str| {
        let spec = SharedWindowSpec::new(key, key, (200.0, 120.0), shared_view)
            .poll(shared_poll)
            .on_key_capture(shared_key_capture)
            .on_key(shared_on_key)
            .on_focus(shared_on_focus)
            .on_mods(shared_on_mods)
            .on_visibility(shared_on_visibility)
            .on_ime(shared_on_ime);
        HostRuntime::Shared(shared_runtime_for_spec(
            &spec,
            Rc::clone(&shared),
            (200.0, 120.0),
            Env::new(true, 1.0),
            Arc::new(|| {}),
            None,
            false,
        ))
    };

    let mut host_p1 = make_panel("panel-1");
    let mut host_p2 = make_panel("panel-2");

    assert_eq!(host_main.core().window_key(), Some("main"));
    assert_eq!(host_p1.core().window_key(), Some("panel-1"));
    assert_eq!(host_p2.core().window_key(), Some("panel-2"));

    // All three windows share one view function yet render distinct keyed trees from Cx::window_key().
    host_main.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_p1.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_p2.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    assert!(host_main.core().find("btn-main").is_some());
    assert!(host_main.core().find("btn-panel-1").is_none());
    assert!(host_p1.core().find("btn-panel-1").is_some());
    assert!(host_p1.core().find("btn-panel-2").is_none());
    assert!(host_p2.core().find("btn-panel-2").is_some());
    assert!(host_p2.core().find("btn-panel-1").is_none());

    // Element handlers in each window receive their own Tx::window_key().
    for (host, btn) in [(&mut host_main, "btn-main"), (&mut host_p1, "btn-panel-1"), (&mut host_p2, "btn-panel-2")] {
        let (x, y) = host.core().find(btn).unwrap();
        host.with_driver(&mut |core, app| {
            core.pointer_down(app, x, y);
            core.pointer_up(app, x, y);
            core.frame(app, 1.0 / 60.0);
        });
    }

    // Hooks (update, poll, on_key_capture, on_key, on_focus, on_mods, on_visibility, on_ime) all see Tx::window_key().
    for host in [&mut host_p1, &mut host_p2] {
        host.update(|s, tx| {
            s.updates.push(tx.window_key().map(str::to_owned));
            tx.request_poll();
        });
        host.with_driver(&mut |core, app| {
            core.frame(app, 1.0 / 60.0);
            core.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
            core.frame(app, 1.0 / 60.0);
            core.window_focus(app, true);
            core.physical_with_fallback(
                app,
                crate::PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }),
                None,
            );
            core.frame(app, 1.0 / 60.0);
            core.ime(crate::Ime::Commit("x".into()));
            core.frame(app, 1.0 / 60.0);
            core.set_live_visible(app, false);
        });
    }

    host_main.with_state_ref(|s| {
        assert_eq!(s.presses, vec![Some("main".into()), Some("panel-1".into()), Some("panel-2".into())]);
        assert_eq!(s.updates, vec![Some("panel-1".into()), Some("panel-2".into())]);
        assert!(s.polls.contains(&Some("main".into())));
        assert!(s.polls.contains(&Some("panel-1".into())));
        assert!(s.polls.contains(&Some("panel-2".into())));
        assert_eq!(s.key_captures, vec![Some("panel-1".into()), Some("panel-2".into())]);
        assert_eq!(s.keys, vec![Some("panel-1".into()), Some("panel-2".into())]);
        assert_eq!(s.focuses, vec![(true, Some("panel-1".into())), (true, Some("panel-2".into()))]);
        assert_eq!(s.mods, vec![Some("panel-1".into()), Some("panel-2".into())]);
        assert_eq!(s.visibilities, vec![(false, Some("panel-1".into())), (false, Some("panel-2".into()))]);
        assert_eq!(s.imes, vec![Some("panel-1".into()), Some("panel-2".into())]);
    });
}

#[test]
fn shared_window_key_standalone_runtime_memo_invalidation_and_clear_chrome() {
    assert_eq!(Tx::default().window_key(), None);

    let memo_builds = Rc::new(Cell::new(0usize));
    let memo_builds_view = memo_builds.clone();
    let cleared_key: Rc<std::cell::RefCell<Option<Option<String>>>> = Rc::new(std::cell::RefCell::new(None));
    let cleared_key_view = cleared_key.clone();

    struct State {
        memo_builds: Rc<Cell<usize>>,
        cleared_key: Rc<std::cell::RefCell<Option<Option<String>>>>,
        tx_key: Option<String>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let mut sub = cx.retype::<()>();
        sub.clear_chrome();
        *s.cleared_key.borrow_mut() = Some(sub.window_key().map(str::to_owned));

        let key = cx.window_key().unwrap_or("unbound").to_owned();
        let builds = s.memo_builds.clone();
        let memo_el = crate::memo("wk-memo", 0u32, || {
            builds.set(builds.get() + 1);
            el().child(el().key(format!("memo-{key}")).size(40.0, 20.0))
        });
        col().size(120.0, 60.0).children([
            el().key(format!("root-{key}")).size(40.0, 20.0),
            memo_el,
        ])
    }

    let mut rt = Runtime::new(
        State { memo_builds: memo_builds_view, cleared_key: cleared_key_view, tx_key: None },
        view,
        (120.0, 60.0),
        Env::default(),
    );
    assert_eq!(rt.window_key(), None);
    rt.frame(0.0);
    assert!(rt.find("root-unbound").is_some());
    assert!(rt.find("memo-unbound").is_some());
    assert_eq!(memo_builds.get(), 1);
    rt.update(|s, tx| s.tx_key = tx.window_key().map(str::to_owned));
    assert_eq!(rt.state.tx_key, None);

    // Setting window_key invalidates view and memos, while clear_chrome still resets it to None.
    rt.set_window_key(Some("panel-9"));
    assert_eq!(rt.window_key(), Some("panel-9"));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("root-panel-9").is_some());
    assert!(rt.find("memo-panel-9").is_some());
    assert_eq!(memo_builds.get(), 2, "changing window_key invalidates memos");
    assert_eq!(*cleared_key.borrow(), Some(None), "clear_chrome resets window_key for staged subviews");
    rt.update_if(|s, tx| { s.tx_key = tx.window_key().map(str::to_owned); false });
    assert_eq!(rt.state.tx_key.as_deref(), Some("panel-9"));

    // Setting the same key again is a no-op.
    let commits_before = rt.stats.commits;
    rt.set_window_key(Some("panel-9"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before);
    assert_eq!(memo_builds.get(), 2);

    // Clearing back to None rebuilds view and memos.
    rt.set_window_key(None);
    assert_eq!(rt.window_key(), None);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("root-unbound").is_some());
    assert!(rt.find("memo-unbound").is_some());
    assert_eq!(memo_builds.get(), 3);
}

#[test]
fn shared_window_headless_primary_and_runtime_opened_windows_see_distinct_window_keys() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("window-key-e2e");
    let script = dir.join("script.json");
    let tree = dir.join("panel-b.json");

    std::fs::write(&script, r#"[
        { "t": 0.05, "hold": 0.02, "window": "main", "type": "tap", "key": "open-panels" },
        { "t": 0.15, "hold": 0.02, "window": "panel-a", "type": "tap", "key": "act-panel-a" },
        { "t": 0.25, "hold": 0.02, "window": "panel-b", "type": "tap", "key": "act-panel-b" },
        { "t": 0.35, "window": "panel-a", "close_request": true }
    ]"#).unwrap();

    struct Log {
        presses: Mutex<Vec<Option<String>>>,
        close_requests: Mutex<Vec<Option<String>>>,
        closes: Mutex<Vec<Option<String>>>,
    }

    struct AppState {
        log: Arc<Log>,
        handles: Vec<WindowHandle>,
    }

    fn shared_panel_view(_s: &AppState, cx: &mut Cx<AppState>) -> El {
        let key = cx.window_key().unwrap_or("missing").to_owned();
        col().w_full().h_full().fill(BLUE).children([
            el().key(format!("act-{key}")).size(100.0, 40.0).on_press(|s: &mut AppState, tx: &mut Tx| {
                s.log.presses.lock().unwrap().push(tx.window_key().map(str::to_owned));
            }),
            el().key(format!("layout-{key}")).size(40.0, 20.0),
        ])
    }

    fn shared_close_request(s: &mut AppState, tx: &mut Tx) -> crate::CloseResponse {
        s.log.close_requests.lock().unwrap().push(tx.window_key().map(str::to_owned));
        crate::CloseResponse::Close
    }

    fn shared_on_close(s: &mut AppState, tx: &mut Tx) {
        s.log.closes.lock().unwrap().push(tx.window_key().map(str::to_owned));
    }

    fn main_view(_s: &AppState, cx: &mut Cx<AppState>) -> El {
        let main_key = cx.window_key().unwrap_or("missing").to_owned();
        col().w_full().h_full().fill(RED).children([
            el().key(format!("primary-{main_key}")).size(40.0, 20.0),
            el().key("open-panels").size(100.0, 40.0).on_press(|s: &mut AppState, tx: &mut Tx| {
                s.log.presses.lock().unwrap().push(tx.window_key().map(str::to_owned));
                for key in ["panel-a", "panel-b"] {
                    let h = tx.open_shared_window(
                        SharedWindowSpec::new(key, key, (140.0, 90.0), shared_panel_view)
                            .on_close_request(shared_close_request)
                            .on_close(shared_on_close),
                    );
                    s.handles.push(h);
                }
            }),
        ])
    }

    let log = Arc::new(Log {
        presses: Mutex::new(Vec::new()),
        close_requests: Mutex::new(Vec::new()),
        closes: Mutex::new(Vec::new()),
    });
    let log_init = log.clone();

    let spec = AppSpec::new("Main", (160.0, 120.0), || unreachable!(), main_view);
    let args = [
        "--window", "panel-b",
        "--script", script.to_str().unwrap(),
        "--at", "0.45",
        "--scale", "1",
        "--tree", tree.to_str().unwrap(),
    ];
    App::new(spec)
        .init(move || AppState { log: log_init, handles: Vec::new() })
        .args(args.map(String::from))
        .try_run()
        .unwrap();

    assert_eq!(
        *log.presses.lock().unwrap(),
        vec![Some("main".into()), Some("panel-a".into()), Some("panel-b".into())],
        "primary and runtime-opened shared windows each report their own Tx::window_key()"
    );
    assert_eq!(*log.close_requests.lock().unwrap(), vec![Some("panel-a".into())]);
    assert_eq!(*log.closes.lock().unwrap(), vec![Some("panel-a".into())]);

    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    let keys: Vec<&str> = tree_json["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert!(keys.contains(&"layout-panel-b"), "panel-b rendered its own layout: {keys:?}");
    assert!(!keys.contains(&"layout-panel-a"), "panel-b did not render panel-a's layout: {keys:?}");

    std::fs::remove_dir_all(&dir).unwrap();
}

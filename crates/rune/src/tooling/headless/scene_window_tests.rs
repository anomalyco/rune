//! Unit and headless tests for [`crate::scene_window`].

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rune_json::Value;

use crate::tooling::{Args, tree_rune_json_core};
use crate::{App, AppSpec, Color, Cx, El, Env, Playground, SharedWindowSpec, Tx, WindowOptions, el};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct ReentrantDrop(Arc<AtomicUsize>);

impl Drop for ReentrantDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::AcqRel);
        crate::scene_window(SharedWindowSpec::new(
            "reentrant-child",
            "Reentrant",
            (40.0, 40.0),
            |_: &(), _: &mut Cx<()>| el(),
        ));
    }
}

fn spec_with_drop<S: 'static>(
    key: &str,
    title: &str,
    size: (f32, f32),
    view: fn(&S, &mut Cx<S>) -> El,
    dropped: Arc<AtomicBool>,
) -> SharedWindowSpec<S> {
    let flag = DropFlag(dropped);
    SharedWindowSpec::new(key, title, size, view).on_ready(move |_| {
        let _keep = &flag;
    })
}

#[derive(Default)]
struct PopoutState {
    popped_out: Option<usize>,
    dup_dropped: Option<Arc<AtomicBool>>,
    empty_dropped: Option<Arc<AtomicBool>>,
    main_dup_dropped: Option<Arc<AtomicBool>>,
    wrong_type_dropped: Option<Arc<AtomicBool>>,
}

struct WrongState;

fn main_view(s: &PopoutState, _cx: &mut Cx<PopoutState>) -> El {
    let tag = match s.popped_out {
        Some(n) => format!("main-popout-{n}"),
        None => "main-plain".to_owned(),
    };
    el().key(tag).w_full().h_full().fill(RED)
}

fn popout_blue_view(s: &PopoutState, cx: &mut Cx<PopoutState>) -> El {
    let win_key = cx.window_key().unwrap_or("none");
    let tag = format!("popout-{win_key}-{}", s.popped_out.unwrap_or(999));
    el().key(tag).w_full().h_full().fill(BLUE)
}

fn popout_green_view(s: &PopoutState, cx: &mut Cx<PopoutState>) -> El {
    let win_key = cx.window_key().unwrap_or("none");
    let tag = format!("alt-{win_key}-{}", s.popped_out.unwrap_or(999));
    el().key(tag).w_full().h_full().fill(GREEN)
}

fn popout_app_spec() -> AppSpec<PopoutState> {
    AppSpec {
        scenes: &[
            ("plain", |s: &mut PopoutState| {
                s.popped_out = None;
            }),
            ("popout", |s: &mut PopoutState| {
                s.popped_out = Some(42);
                crate::scene_window(SharedWindowSpec::new(
                    "popout-0",
                    "Popout 0",
                    (90.0, 60.0),
                    popout_blue_view,
                ));
            }),
            ("popout-with-dups", |s: &mut PopoutState| {
                s.popped_out = Some(7);
                if let Some(flag) = s.empty_dropped.clone() {
                    crate::scene_window(spec_with_drop("", "Empty", (50.0, 50.0), popout_green_view, flag));
                }
                if let Some(flag) = s.main_dup_dropped.clone() {
                    crate::scene_window(spec_with_drop("main", "Dup Main", (50.0, 50.0), popout_green_view, flag));
                }
                crate::scene_window(SharedWindowSpec::new(
                    "popout-0",
                    "First Popout",
                    (90.0, 60.0),
                    popout_blue_view,
                ));
                if let Some(flag) = s.dup_dropped.clone() {
                    crate::scene_window(spec_with_drop("popout-0", "Second Popout", (120.0, 80.0), popout_green_view, flag));
                }
                crate::scene_window(SharedWindowSpec::new(
                    "popout-1",
                    "Popout 1",
                    (70.0, 50.0),
                    popout_green_view,
                ));
            }),
            ("popout-with-wrong-type", |s: &mut PopoutState| {
                s.popped_out = Some(9);
                if let Some(flag) = s.wrong_type_dropped.clone() {
                    crate::scene_window(spec_with_drop::<WrongState>(
                        "wrong",
                        "Wrong",
                        (60.0, 40.0),
                        |_, _| el(),
                        flag,
                    ));
                }
                crate::scene_window(SharedWindowSpec::new(
                    "popout-0",
                    "Valid Popout",
                    (85.0, 55.0),
                    popout_blue_view,
                ));
            }),
        ],
        ..AppSpec::new("Main Window", (200.0, 120.0), PopoutState::default, main_view)
    }
}

fn tree_keys(tree: &Value) -> Vec<&str> {
    tree["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["key"].as_str())
        .collect()
}

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rune-scene-window-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn scene_window_scope_isolates_nested_calls_unwinds_on_panic_and_drops_outside_scope() {
    // Outside any scene setup scope, specs drop immediately and never accumulate in TLS.
    let outside_dropped = Arc::new(AtomicBool::new(false));
    crate::scene_window(spec_with_drop::<()>(
        "stray",
        "Stray",
        (50.0, 50.0),
        |_, _| el(),
        Arc::clone(&outside_dropped),
    ));
    assert!(outside_dropped.load(Ordering::Acquire), "outside-scope spec must drop immediately");

    // Re-entrant Drop outside any scope must not trigger RefCell BorrowMutError.
    let reentrant_outside = Arc::new(AtomicUsize::new(0));
    let guard_outside = ReentrantDrop(Arc::clone(&reentrant_outside));
    crate::scene_window(
        SharedWindowSpec::new("re-out", "ReOut", (40.0, 40.0), |_: &(), _: &mut Cx<()>| el())
            .on_ready(move |_| {
                let _keep = &guard_outside;
            }),
    );
    assert_eq!(reentrant_outside.load(Ordering::Acquire), 1);

    // Nested scopes isolate windows and drop inner specs immediately on panic unwind.
    let inner_dropped = Arc::new(AtomicBool::new(false));
    let inner_reentrant = Arc::new(AtomicUsize::new(0));
    let inner_flag = Arc::clone(&inner_dropped);
    let inner_re = Arc::clone(&inner_reentrant);
    let (_, outer_setup, outer_raw) = crate::with_scene_setup_windows(|| {
        crate::scene_hover("outer-hover");
        crate::scene_window(SharedWindowSpec::new(
            "outer-a",
            "Outer A",
            (60.0, 40.0),
            |_: &(), _: &mut Cx<()>| el(),
        ));
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::with_scene_setup_windows(|| {
                crate::scene_hover("inner-hover");
                crate::scene_window(spec_with_drop::<()>(
                    "inner",
                    "Inner",
                    (60.0, 40.0),
                    |_, _| el(),
                    inner_flag,
                ));
                let rg = ReentrantDrop(inner_re);
                crate::scene_window(
                    SharedWindowSpec::new("inner-re", "InnerRe", (40.0, 40.0), |_: &(), _: &mut Cx<()>| el())
                        .on_ready(move |_| {
                            let _keep = &rg;
                        }),
                );
                panic!("scene boom");
            })
        }));
        assert!(panicked.is_err());
        assert!(inner_dropped.load(Ordering::Acquire), "inner spec must drop during unwind");
        assert_eq!(inner_reentrant.load(Ordering::Acquire), 1);
        crate::scene_focus("outer-focus", true);
        crate::scene_window(SharedWindowSpec::new(
            "outer-b",
            "Outer B",
            (70.0, 50.0),
            |_: &(), _: &mut Cx<()>| el(),
        ));
    });
    assert_eq!(outer_setup.hover.as_deref(), Some("outer-hover"));
    assert_eq!(outer_setup.focus, Some(("outer-focus".into(), true)));
    let keys: Vec<String> = crate::downcast_scene_windows::<()>(outer_raw)
        .into_iter()
        .map(|s| s.key)
        .collect();
    assert_eq!(keys, ["outer-a", "outer-b"]);

    // Subsequent scope starts completely clean.
    let (_, clean_setup, clean_raw) = crate::with_scene_setup_windows(|| {});
    assert!(clean_setup.is_empty());
    assert!(clean_raw.is_empty());
}

#[test]
fn scene_window_downcast_drops_mismatched_state_type_cleanly() {
    let wrong_dropped = Arc::new(AtomicBool::new(false));
    let (_, _, raw) = crate::with_scene_setup_windows(|| {
        crate::scene_window(SharedWindowSpec::new(
            "first",
            "First",
            (60.0, 40.0),
            popout_blue_view,
        ));
        crate::scene_window(spec_with_drop::<WrongState>(
            "wrong",
            "Wrong",
            (60.0, 40.0),
            |_, _| el(),
            Arc::clone(&wrong_dropped),
        ));
        crate::scene_window(SharedWindowSpec::new(
            "second",
            "Second",
            (60.0, 40.0),
            popout_green_view,
        ));
    });
    let matched = crate::downcast_scene_windows::<PopoutState>(raw);
    assert!(wrong_dropped.load(Ordering::Acquire), "mismatched state spec must drop cleanly");
    let keys: Vec<&str> = matched.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["first", "second"]);
}

#[test]
fn scene_window_supports_non_send_state() {
    type LocalState = Rc<Cell<u32>>;
    let (_, _, raw) = crate::with_scene_setup_windows(|| {
        crate::scene_window(SharedWindowSpec::new(
            "local-peer",
            "Local Peer",
            (80.0, 60.0),
            |_: &LocalState, _: &mut Cx<LocalState>| el(),
        ));
    });
    let specs = crate::downcast_scene_windows::<LocalState>(raw);
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].key, "local-peer");
}

#[test]
fn scene_window_pool_hosts_before_first_frame_selects_window_and_dedups() {
    // 1. --scene popout-with-dups --window popout-0 hosts before frame 0, rejects empty/"main"/dup.
    let dup_dropped = Arc::new(AtomicBool::new(false));
    let empty_dropped = Arc::new(AtomicBool::new(false));
    let main_dup_dropped = Arc::new(AtomicBool::new(false));
    let app = App::new(popout_app_spec()).init({
        let dup = Arc::clone(&dup_dropped);
        let empty = Arc::clone(&empty_dropped);
        let main_dup = Arc::clone(&main_dup_dropped);
        move || PopoutState {
            popped_out: None,
            dup_dropped: Some(dup),
            empty_dropped: Some(empty),
            main_dup_dropped: Some(main_dup),
            wrong_type_dropped: None,
        }
    });
    let args = Args::parse_from(
        ["--scene", "popout-with-dups", "--window", "popout-0", "--scale", "1"]
            .map(String::from)
            .into(),
    );
    let desk = super::try_desktop(&args, None).unwrap();
    let wake = super::HeadlessWake::default();
    let main_win = super::HostedWindow::from_app(
        "main".into(),
        app,
        WindowOptions::default(),
        None,
        false,
        &args,
        false,
        true,
        1.0,
        true,
        wake.clone(),
    ).unwrap();
    let mut pool = super::WindowPool::new(vec![main_win], &args, &desk, 1.0, true, wake).unwrap();
    let keys: Vec<&str> = pool.windows.iter().map(|w| w.key.as_str()).collect();
    assert_eq!(keys, ["main", "popout-0", "popout-1"]);
    assert_eq!(pool.capture, Some(1), "--window popout-0 bound before first frame");
    assert_eq!(pool.active, Some(1), "captured popout-0 starts active");
    assert_eq!(pool.windows[1].size, (90.0, 60.0), "first popout-0 wins size");
    assert!(dup_dropped.load(Ordering::Acquire), "duplicate key spec dropped");
    assert!(empty_dropped.load(Ordering::Acquire), "empty key spec dropped");
    assert!(main_dup_dropped.load(Ordering::Acquire), "primary duplicate key spec dropped");

    pool.windows[1].app.frame(0.0);
    let tree = tree_rune_json_core(pool.windows[1].app.rt(), 0.0);
    assert_eq!(tree["title"], "First Popout");
    assert!(tree_keys(&tree).contains(&"popout-popout-0-7"), "popout-0 sees scene state and window_key: {tree}");

    // 2. --size overrides the selected scene_window's viewport size.
    let sized_args = Args::parse_from(
        ["--scene", "popout", "--window", "popout-0", "--size", "130x75", "--scale", "1"]
            .map(String::from)
            .into(),
    );
    let sized_desk = super::try_desktop(&sized_args, None).unwrap();
    let sized_wake = super::HeadlessWake::default();
    let sized_main = super::HostedWindow::from_app(
        "main".into(),
        App::new(popout_app_spec()),
        WindowOptions::default(),
        None,
        false,
        &sized_args,
        false,
        true,
        1.0,
        true,
        sized_wake.clone(),
    ).unwrap();
    let sized_pool = super::WindowPool::new(vec![sized_main], &sized_args, &sized_desk, 1.0, true, sized_wake).unwrap();
    assert_eq!(sized_pool.capture, Some(1));
    assert_eq!(sized_pool.windows[1].size, (130.0, 75.0));

    // 3. Consecutive plain scene run on the same thread has no leaked popout-0.
    let plain_args = Args::parse_from(
        ["--scene", "plain", "--window", "popout-0", "--scale", "1"]
            .map(String::from)
            .into(),
    );
    let plain_desk = super::try_desktop(&plain_args, None).unwrap();
    let plain_wake = super::HeadlessWake::default();
    let plain_main = super::HostedWindow::from_app(
        "main".into(),
        App::new(popout_app_spec()),
        WindowOptions::default(),
        None,
        false,
        &plain_args,
        false,
        true,
        1.0,
        true,
        plain_wake.clone(),
    ).unwrap();
    let plain_pool = super::WindowPool::new(vec![plain_main], &plain_args, &plain_desk, 1.0, true, plain_wake).unwrap();
    let plain_keys: Vec<&str> = plain_pool.windows.iter().map(|w| w.key.as_str()).collect();
    assert_eq!(plain_keys, ["main"], "prior scene_window must not leak into subsequent scene");
    assert_eq!(plain_pool.capture, None);
}

#[test]
fn scene_window_in_init_and_setup_hosts_in_headless_runtime_before_frame_0() {
    fn setup_fn(s: &mut PopoutState, _wake: crate::Waker) {
        s.popped_out = Some(12);
        // Duplicate of init's window key should be skipped.
        crate::scene_window(SharedWindowSpec::new(
            "from-init",
            "Dup Init",
            (40.0, 40.0),
            popout_green_view,
        ));
        crate::scene_window(SharedWindowSpec::new(
            "from-setup",
            "From Setup",
            (80.0, 50.0),
            popout_green_view,
        ));
    }

    let spec = AppSpec {
        setup: Some(setup_fn),
        ..AppSpec::new("Main", (200.0, 120.0), PopoutState::default, main_view)
    };
    let mut app = App::new(spec).init(|| {
        crate::scene_window(SharedWindowSpec::new(
            "from-init",
            "From Init",
            (90.0, 60.0),
            popout_blue_view,
        ));
        // Duplicate of static shared_window should be skipped.
        crate::scene_window(SharedWindowSpec::new(
            "static-win",
            "Dup Static",
            (40.0, 40.0),
            popout_green_view,
        ));
        PopoutState::default()
    });
    let handle = app.handle();
    let _static = app.shared_window(SharedWindowSpec::new(
        "static-win",
        "Static",
        (60.0, 40.0),
        popout_blue_view,
    ));
    let _via_handle = handle.open_shared_window(SharedWindowSpec::new(
        "from-handle",
        "From Handle",
        (60.0, 40.0),
        popout_blue_view,
    ));

    let mut rt = app.headless_runtime((200.0, 120.0), Env::new(true, 1.0));
    assert_eq!(
        rt.shared_window_keys(),
        ["static-win", "from-handle", "from-init", "from-setup"],
        "scene_window from init/setup is hosted in order before the first frame"
    );

    rt.with_window("from-setup", |w| {
        w.frame(0.0);
        assert!(w.find("alt-from-setup-12").is_some());
    })
    .expect("from-setup hosted");
    rt.with_window("from-init", |w| {
        w.frame(0.0);
        assert!(w.find("popout-from-init-12").is_some());
        w.update(|s, _| s.popped_out = Some(77));
    })
    .expect("from-init hosted");
    rt.with_window("from-setup", |w| {
        w.frame(0.0);
        assert!(w.find("alt-from-setup-77").is_some(), "shared state stays synced across peers");
    })
    .expect("from-setup hosted");
}

#[test]
fn scene_window_in_playground_is_scoped_and_dropped_without_opening_live_window() {
    let mut rt = App::new(popout_app_spec())
        .playground(Playground::new())
        .headless_runtime((800.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.open_playground("popout", None);
    assert!(
        rt.shared_window_keys().is_empty(),
        "Playground preview must drop scene_window without opening a live window on real state"
    );
    let (_, _, clean) = crate::with_scene_setup_windows(|| {});
    assert!(clean.is_empty(), "Playground must not leave scene_window specs in TLS");
}

#[test]
fn scene_window_end_to_end_headless_snap_tree_size_and_isolation() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = tmp_dir("e2e");
    let snap = dir.join("popout.png");
    let tree = dir.join("popout.json");

    // 1. --scene popout --window popout-0 captures the shared window at its own viewport size.
    App::new(popout_app_spec())
        .args(
            [
                "--scene", "popout",
                "--window", "popout-0",
                "--scale", "1",
                "--snap", snap.to_str().unwrap(),
                "--tree", tree.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .try_run()
        .unwrap();

    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (90, 60));
    let px = img.get_pixel(45, 30).0;
    assert!(px[2] > 245 && px[0] < 10 && px[1] < 10, "expected blue popout fill, got {px:?}");
    let tree_val: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_val["title"], "Popout 0");
    assert!(tree_keys(&tree_val).contains(&"popout-popout-0-42"));

    // 2. --size overrides popout-0's viewport size, and mismatched state types drop cleanly.
    let wrong_dropped = Arc::new(AtomicBool::new(false));
    let sized_snap = dir.join("popout-sized.png");
    let app_wrong = App::new(popout_app_spec()).init({
        let flag = Arc::clone(&wrong_dropped);
        move || PopoutState {
            wrong_type_dropped: Some(flag),
            ..PopoutState::default()
        }
    });
    app_wrong
        .args(
            [
                "--scene", "popout-with-wrong-type",
                "--window", "popout-0",
                "--size", "110x50",
                "--scale", "1",
                "--snap", sized_snap.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .try_run()
        .unwrap();
    assert!(wrong_dropped.load(Ordering::Acquire));
    let sized_img = crate::tooling::test_png::open(&sized_snap).unwrap();
    assert_eq!(sized_img.dimensions(), (110, 50));

    // 3. --list-windows --scene popout succeeds with scene_window hosted.
    App::new(popout_app_spec())
        .args(["--scene", "popout", "--list-windows"].map(String::from))
        .try_run()
        .unwrap();

    // 4. Consecutive run with --scene plain does not see popout-0 from previous run.
    let missing_tree = dir.join("missing.json");
    let err = App::new(popout_app_spec())
        .args(
            [
                "--scene", "plain",
                "--window", "popout-0",
                "--tree", missing_tree.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .try_run()
        .unwrap_err();
    assert!(err.contains(r#"no window "popout-0""#), "unexpected error: {err}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn scene_window_preserves_el_and_tx_size_budgets() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

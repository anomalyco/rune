//! Deterministic unit and end-to-end regression tests for `Shell::Quit` (`Tx::quit()`) and
//! `App::on_quit_cleanup` handling in headless `WindowPool` runs (issue #4132).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_json::Value;

use super::*;
use crate::tooling::{Args, headless_run};
use crate::{
    App, AppSpec, Color, Cx, El, Key, KeyEvent, QuitCleanup, QuitReason, QuitResponse, Tx,
    WindowHandle, WindowOptions, WindowSpec, el, open_window, text,
};

#[derive(Default)]
struct HookLog {
    events: Vec<String>,
    quit_scopes: Vec<(Option<QuitReason>, bool, bool)>,
    tokens: Vec<QuitCleanup>,
}

struct TestState {
    name: &'static str,
    log: Arc<Mutex<HookLog>>,
    defer_quit_request: bool,
    quit_in_request: bool,
}

fn plain_view(_: &TestState, _: &mut Cx<TestState>) -> El {
    el().key("root").w_full().h_full()
}

fn make_window(
    name: &'static str,
    log: Arc<Mutex<HookLog>>,
    args: &Args,
    wake: HeadlessWake,
    selected: bool,
    configure: impl FnOnce(App<TestState>) -> App<TestState>,
) -> HostedWindow {
    let spec = AppSpec::new(name, (160.0, 90.0), || unreachable!(), plain_view);
    let app = App::new(spec)
        .init(move || TestState {
            name,
            log,
            defer_quit_request: false,
            quit_in_request: false,
        })
        .on_close(|s, _| s.log.lock().unwrap().events.push(format!("{}:on_close", s.name)))
        .on_quit(|s, _| {
            let mut l = s.log.lock().unwrap();
            l.events.push(format!("{}:on_quit", s.name));
            l.quit_scopes.push((crate::quit_reason(), crate::session_ending(), crate::quitting()));
        });
    let app = configure(app);
    HostedWindow::from_app(
        name.into(),
        app,
        WindowOptions::default(),
        None,
        false,
        args,
        selected,
        selected,
        1.0,
        true,
        wake,
    )
    .unwrap()
}

fn default_args() -> Args {
    Args::parse_from(["--scale", "1"].map(String::from).into())
}

fn queue_quit(win: &mut HostedWindow) {
    win.app.rt_mut().shell_request = Some(Shell::Quit);
}

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rune-headless-quit-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn capture_window_tx_quit_bypasses_veto_skips_on_close_and_finishes_keep_running() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));

    let win = make_window("main", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.keep_running().on_quit_request(|s, _| {
            s.log.lock().unwrap().events.push("main:on_quit_request".into());
            QuitResponse::Defer
        })
    });

    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    queue_quit(&mut pool.windows[0]);
    pool.drain_all(&args, &desktop, 0.05, Some(3)).unwrap();

    assert!(pool.exited());
    assert!(pool.quitting());
    assert!(!pool.cleanup_waiting());
    assert!(pool.windows[0].finished());
    assert!(!pool.windows[0].visible());
    assert_eq!(pool.active, None);

    let l = log.lock().unwrap();
    assert_eq!(l.events, vec!["main:on_quit"]);
    assert_eq!(l.quit_scopes, vec![(Some(QuitReason::User), false, true)]);
    assert_eq!(crate::quit_reason(), None, "scoped quit must restore after begin_quit");
}

#[test]
fn multi_window_tx_quit_from_secondary_quits_all_live_windows_and_skips_finished() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));

    let main = make_window("main", Arc::clone(&log), &args, wake.clone(), true, |a| a.keep_running());
    let secondary = make_window("secondary", Arc::clone(&log), &args, wake.clone(), false, |a| a);
    let closed = make_window("closed", Arc::clone(&log), &args, wake.clone(), false, |a| a);

    let mut pool = WindowPool::new(vec![main, secondary, closed], &args, &desktop, 1.0, true, wake).unwrap();
    // Hide main (still live because keep_running=true) and close `closed` permanently.
    pool.windows[0].close();
    assert!(!pool.windows[0].finished(), "keep_running main stays live when closed");
    pool.windows[2].close();
    assert!(pool.windows[2].finished(), "non-keep_running window finishes on close");

    // Secondary (non-capture branch in drain_requests) issues Tx::quit().
    queue_quit(&mut pool.windows[1]);
    pool.drain_all(&args, &desktop, 0.1, Some(6)).unwrap();

    assert!(pool.exited());
    assert!(pool.windows.iter().all(HostedWindow::finished));
    assert_eq!(
        log.lock().unwrap().events,
        vec!["main:on_close", "closed:on_close", "main:on_quit", "secondary:on_quit"],
    );
}

#[test]
fn quit_request_defer_keeps_running_until_follow_up_tx_quit() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));

    let win = make_window("main", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.on_quit_request(|s, _| {
            s.log.lock().unwrap().events.push("main:defer".into());
            QuitResponse::Defer
        })
    });

    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    pool.handle_quit_request(QuitReason::User, 0.0);
    pool.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();
    assert!(!pool.quitting());
    assert!(!pool.exited());
    assert!(pool.windows[0].visible());
    assert_eq!(log.lock().unwrap().events, vec!["main:defer"]);

    queue_quit(&mut pool.windows[0]);
    pool.drain_all(&args, &desktop, 0.05, Some(3)).unwrap();
    assert!(pool.exited());
    assert_eq!(log.lock().unwrap().events, vec!["main:defer", "main:on_quit"]);
}

#[test]
fn tx_quit_inside_on_quit_request_runs_on_quit_once_and_preserves_reason() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();

    // (a) Hook calls tx.quit() while returning Defer on SessionEnd -> overrides veto, preserves
    // SessionEnd reason, skips on_quit_cleanup, runs on_quit once.
    let wake_a = HeadlessWake::default();
    let log_a = Arc::new(Mutex::new(HookLog::default()));
    let win_a = make_window("a", Arc::clone(&log_a), &args, wake_a.clone(), true, |app| {
        app.on_quit_request_with_reason(|s, _, tx| {
            s.defer_quit_request = true;
            s.quit_in_request = true;
            tx.quit();
            QuitResponse::Defer
        })
        .on_quit_cleanup(Duration::from_secs(5), |s, _tok, _| {
            s.log.lock().unwrap().events.push("a:unexpected_cleanup".into());
        })
    });
    let mut pool_a = WindowPool::new(vec![win_a], &args, &desktop, 1.0, true, wake_a).unwrap();
    pool_a.handle_quit_request(QuitReason::SessionEnd, 0.1);
    assert!(pool_a.exited());
    assert_eq!(log_a.lock().unwrap().events, vec!["a:on_quit"]);
    assert_eq!(log_a.lock().unwrap().quit_scopes, vec![(Some(QuitReason::SessionEnd), true, true)]);

    // (b) Hook calls tx.quit() and returns Quit -> on_quit still runs exactly once.
    let wake_b = HeadlessWake::default();
    let log_b = Arc::new(Mutex::new(HookLog::default()));
    let win_b = make_window("b", Arc::clone(&log_b), &args, wake_b.clone(), true, |app| {
        app.on_quit_request(|_, tx| {
            tx.quit();
            QuitResponse::Quit
        })
    });
    let mut pool_b = WindowPool::new(vec![win_b], &args, &desktop, 1.0, true, wake_b).unwrap();
    pool_b.handle_quit_request(QuitReason::User, 0.1);
    pool_b.drain_all(&args, &desktop, 0.1, Some(1)).unwrap();
    assert!(pool_b.exited());
    assert_eq!(log_b.lock().unwrap().events, vec!["b:on_quit"]);
}

#[test]
fn on_quit_cleanup_shares_barrier_respects_keep_visible_and_coalesces_duplicates() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));

    let win_a = make_window("a", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.keep_visible_during_quit_cleanup(true)
            .on_quit_cleanup(Duration::from_secs(1), |s, tok, _| {
                let mut l = s.log.lock().unwrap();
                l.events.push("a:on_quit_cleanup".into());
                l.tokens.push(tok);
            })
    });
    let win_b = make_window("b", Arc::clone(&log), &args, wake.clone(), false, |app| {
        app.on_quit_cleanup(Duration::from_secs(3), |s, tok, _| {
            let mut l = s.log.lock().unwrap();
            l.events.push("b:on_quit_cleanup".into());
            l.tokens.push(tok);
        })
    });

    let mut pool = WindowPool::new(vec![win_a, win_b], &args, &desktop, 1.0, true, wake).unwrap();
    queue_quit(&mut pool.windows[0]);
    pool.drain_all(&args, &desktop, 0.5, Some(1)).unwrap();

    assert!(pool.cleanup_waiting());
    assert!(!pool.exited());
    assert!(pool.windows[0].visible(), "keep_visible_during_quit_cleanup window stays visible");
    assert!(!pool.windows[1].visible(), "default window hides when cleanup starts");
    assert_eq!(
        log.lock().unwrap().events,
        vec!["a:on_quit", "b:on_quit", "a:on_quit_cleanup", "b:on_quit_cleanup"],
    );

    // Repeated quit, close, and user quit_request coalesce without re-running hooks or extending deadline.
    queue_quit(&mut pool.windows[0]);
    pool.windows[1].app.rt_mut().shell_request = Some(Shell::Close);
    pool.handle_quit_request(QuitReason::User, 1.0);
    pool.drain_all(&args, &desktop, 1.0, Some(2)).unwrap();
    assert!(pool.cleanup_waiting());
    assert!(pool.windows[0].visible(), "close during cleanup must not hide kept-visible window");
    assert_eq!(log.lock().unwrap().events.len(), 4);

    // Dropping the first token leaves the shared barrier waiting.
    let tok1 = log.lock().unwrap().tokens.remove(0);
    tok1.finish();
    pool.drain_all(&args, &desktop, 1.2, Some(3)).unwrap();
    assert!(pool.cleanup_waiting());
    assert!(!pool.exited());

    // Dropping the second token finishes the pool before the 3.5 s deadline.
    let tok2 = log.lock().unwrap().tokens.remove(0);
    tok2.finish();
    pool.drain_all(&args, &desktop, 1.25, Some(4)).unwrap();
    assert!(pool.exited());
    assert!(!pool.windows[0].visible());
    assert!(pool.windows.iter().all(HostedWindow::finished));
}

#[test]
fn on_quit_cleanup_times_out_at_max_virtual_deadline_and_session_end_aborts() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();

    // 1. Virtual deadline = start (0.2) + max(0.5, 1.5) = 1.7.
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));
    let w1 = make_window("w1", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.on_quit_cleanup(Duration::from_millis(500), |s, tok, _| {
            s.log.lock().unwrap().tokens.push(tok);
        })
    });
    let w2 = make_window("w2", Arc::clone(&log), &args, wake.clone(), false, |app| {
        app.on_quit_cleanup(Duration::from_millis(1500), |s, tok, _| {
            s.log.lock().unwrap().tokens.push(tok);
        })
    });
    let mut pool = WindowPool::new(vec![w1, w2], &args, &desktop, 1.0, true, wake).unwrap();
    queue_quit(&mut pool.windows[0]);
    pool.drain_all(&args, &desktop, 0.2, Some(1)).unwrap();
    assert!(pool.cleanup_waiting());

    pool.drain_all(&args, &desktop, 1.0, Some(2)).unwrap();
    assert!(pool.cleanup_waiting(), "shorter timeout (0.7) must not expire shared deadline (1.7)");

    pool.drain_all(&args, &desktop, 1.7, Some(3)).unwrap();
    assert!(pool.exited(), "shared max deadline (1.7) ends cleanup wait");
    // Late token completion after timeout is a silent no-op.
    for tok in log.lock().unwrap().tokens.drain(..) {
        tok.finish();
    }

    // 2. SessionEnd during active cleanup aborts immediately without re-running hooks.
    let wake2 = HeadlessWake::default();
    let log2 = Arc::new(Mutex::new(HookLog::default()));
    let w3 = make_window("w3", Arc::clone(&log2), &args, wake2.clone(), true, |app| {
        app.on_quit_cleanup(Duration::from_secs(30), |s, tok, _| {
            let mut l = s.log.lock().unwrap();
            l.events.push("w3:cleanup".into());
            l.tokens.push(tok);
        })
    });
    let mut pool2 = WindowPool::new(vec![w3], &args, &desktop, 1.0, true, wake2).unwrap();
    queue_quit(&mut pool2.windows[0]);
    pool2.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();
    assert!(pool2.cleanup_waiting());
    pool2.handle_quit_request(QuitReason::SessionEnd, 0.1);
    assert!(pool2.exited());
    assert_eq!(log2.lock().unwrap().events, vec!["w3:on_quit", "w3:cleanup"]);
}

#[test]
fn on_quit_cleanup_sync_finish_zero_timeout_and_relaunch_scope() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();

    // Synchronous finish exits on the same drain.
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));
    let w_sync = make_window("sync", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.on_quit_cleanup(Duration::from_secs(5), |_, tok, _| tok.finish())
    });
    let mut pool = WindowPool::new(vec![w_sync], &args, &desktop, 1.0, true, wake).unwrap();
    queue_quit(&mut pool.windows[0]);
    pool.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();
    assert!(pool.exited());

    // Zero timeout exits immediately even if token is retained.
    let wake_z = HeadlessWake::default();
    let log_z = Arc::new(Mutex::new(HookLog::default()));
    let w_zero = make_window("zero", Arc::clone(&log_z), &args, wake_z.clone(), true, |app| {
        app.on_quit_cleanup(Duration::ZERO, |s, tok, _| s.log.lock().unwrap().tokens.push(tok))
    });
    let mut pool_z = WindowPool::new(vec![w_zero], &args, &desktop, 1.0, true, wake_z).unwrap();
    queue_quit(&mut pool_z.windows[0]);
    pool_z.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();
    assert!(pool_z.exited());

    // Shell::Relaunch exits cleanly and records After::Relaunch.
    let wake_r = HeadlessWake::default();
    let log_r = Arc::new(Mutex::new(HookLog::default()));
    let w_rel = make_window("rel", Arc::clone(&log_r), &args, wake_r.clone(), true, |a| a);
    let mut pool_r = WindowPool::new(vec![w_rel], &args, &desktop, 1.0, true, wake_r).unwrap();
    pool_r.windows[0].app.rt_mut().shell_request = Some(Shell::Relaunch);
    pool_r.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();
    assert!(pool_r.exited());
    assert_eq!(pool_r.quit_after(), crate::quit::After::Relaunch);
    assert_eq!(log_r.lock().unwrap().events, vec!["rel:on_quit"]);
}

#[test]
fn headless_script_tx_quit_exits_before_duration_and_flushes_outputs() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("script-single");
    let script = dir.join("script.json");
    let snap = dir.join("snap.png");
    let tree = dir.join("tree.json");
    let clip = dir.join("clip.json");
    std::fs::write(
        &script,
        r#"[{"t": 0.05, "type": "key", "name": "q", "ctrl": true}]"#,
    )
    .unwrap();

    let draws = Arc::new(AtomicUsize::new(0));
    let quits = Arc::new(AtomicUsize::new(0));
    let closes = Arc::new(AtomicUsize::new(0));
    let vetoes = Arc::new(AtomicUsize::new(0));

    struct AppState {
        draws: Arc<AtomicUsize>,
        quits: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        vetoes: Arc<AtomicUsize>,
    }
    fn view(s: &AppState, _: &mut Cx<AppState>) -> El {
        s.draws.fetch_add(1, Ordering::Relaxed);
        el().key("surface")
            .w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.4, b: 0.8, a: 1.0 })
            .child(text("running").key("status"))
    }
    fn on_key(_: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
        let is_ctrl_q = matches!(e.key, Key::Command('q'))
            || (e.mods.ctrl && matches!(&e.key, Key::Text(t) if t.eq_ignore_ascii_case("q")));
        if is_ctrl_q {
            tx.quit();
            return true;
        }
        false
    }

    let (d, q, c, v) = (Arc::clone(&draws), Arc::clone(&quits), Arc::clone(&closes), Arc::clone(&vetoes));
    let spec = AppSpec {
        on_key: Some(on_key),
        ..AppSpec::new("QuitSingle", (120.0, 80.0), || unreachable!(), view)
    };
    let app = App::new(spec)
        .init(move || AppState { draws: d, quits: q, closes: c, vetoes: v })
        .on_quit_request(|s, _| {
            s.vetoes.fetch_add(1, Ordering::Relaxed);
            QuitResponse::Defer
        })
        .on_close(|s, _| { s.closes.fetch_add(1, Ordering::Relaxed); })
        .on_quit(|s, _| { s.quits.fetch_add(1, Ordering::Relaxed); });

    let args = Args::parse_from(
        [
            "--script", script.to_str().unwrap(),
            "--duration", "10",
            "--fps", "60",
            "--scale", "1",
            "--snap", snap.to_str().unwrap(),
            "--tree", tree.to_str().unwrap(),
            "--clip-out", clip.to_str().unwrap(),
        ]
        .map(String::from)
        .into(),
    );
    crate::tooling::headless::try_headless(app, args).unwrap();

    assert_eq!(quits.load(Ordering::Relaxed), 1, "on_quit must run once");
    assert_eq!(closes.load(Ordering::Relaxed), 0, "Tx::quit skips on_close");
    assert_eq!(vetoes.load(Ordering::Relaxed), 0, "Tx::quit bypasses on_quit_request");
    assert!(
        draws.load(Ordering::Relaxed) <= 6,
        "expected early exit well before 600 frames, drew {}",
        draws.load(Ordering::Relaxed),
    );
    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (120, 80));
    let tree_json: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree).unwrap()).unwrap();
    assert_eq!(tree_json["title"], "QuitSingle");
    assert!(clip.exists(), "--clip-out sidecar must flush on early quit");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn headless_realtime_mid_tick_tx_quit_exits_promptly_without_waiting_for_duration() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let quits = Arc::new(AtomicUsize::new(0));
    let q = Arc::clone(&quits);

    let spec = AppSpec::new("QuitRealtime", (100.0, 60.0), || unreachable!(), |_: &Arc<AtomicUsize>, _: &mut Cx<Arc<AtomicUsize>>| {
        el().w_full().h_full()
    });
    let app = App::new(spec)
        .init(move || q)
        .on_quit(|s, _| { s.fetch_add(1, Ordering::Relaxed); });
    let handle = app.handle();

    let worker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        handle.update(|_, tx| tx.quit());
    });

    // --fps 0.2 gives a 5 s frame interval and --duration 30 gives a 30 s cap; mid-tick wake
    // must exit immediately instead of waiting for either the frame tick or --duration.
    let args = Args::parse_from(
        ["--realtime", "--duration", "30", "--fps", "0.2", "--scale", "1"].map(String::from).into(),
    );
    let started = crate::time::now();
    crate::tooling::headless::try_headless(app, args).unwrap();
    let elapsed = started.elapsed();
    worker.join().unwrap();

    assert_eq!(quits.load(Ordering::Relaxed), 1);
    assert!(
        elapsed < Duration::from_secs(3),
        "expected --realtime to exit promptly on Tx::quit(), took {elapsed:?}",
    );
}

#[test]
fn headless_multi_window_secondary_tx_quit_exits_before_duration() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("script-multi");
    let script = dir.join("script.json");
    std::fs::write(
        &script,
        r#"[{"t": 0.05, "window": "child", "type": "tap", "key": "quit-btn"}]"#,
    )
    .unwrap();

    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let frames = Arc::new(AtomicUsize::new(0));
    let log_child = Arc::clone(&log);
    let log_main = Arc::clone(&log);
    let frames_poll = Arc::clone(&frames);

    struct MainState {
        log: Arc<Mutex<Vec<&'static str>>>,
        frames: Arc<AtomicUsize>,
    }
    fn child_view(_: &Arc<Mutex<Vec<&'static str>>>, _: &mut Cx<Arc<Mutex<Vec<&'static str>>>>) -> El {
        el().key("quit-btn").w_full().h_full().on_press(|_: &mut Arc<Mutex<Vec<&'static str>>>, tx: &mut Tx| tx.quit())
    }
    fn main_poll(s: &mut MainState, _: f64, _: &mut Tx) -> bool {
        s.frames.fetch_add(1, Ordering::Relaxed);
        false
    }
    let main_spec = AppSpec {
        poll: Some(main_poll),
        ..AppSpec::new("Main", (120.0, 80.0), || unreachable!(), |_: &MainState, _: &mut Cx<MainState>| el().w_full().h_full())
    };
    let app = App::new(main_spec)
        .init(move || {
            let child_spec = AppSpec::new("Child", (100.0, 60.0), || unreachable!(), child_view);
            let child_app = App::new(child_spec)
                .init(move || log_child)
                .on_quit(|l, _| l.lock().unwrap().push("child:on_quit"));
            let _handle: WindowHandle = open_window(WindowSpec::from_app("child", child_app));
            MainState { log: log_main, frames: frames_poll }
        })
        .on_quit(|s, _| s.log.lock().unwrap().push("main:on_quit"));

    let args = Args::parse_from(
        [
            "--script", script.to_str().unwrap(),
            "--duration", "10",
            "--fps", "60",
            "--scale", "1",
        ]
        .map(String::from)
        .into(),
    );
    crate::tooling::headless::try_headless(app, args).unwrap();

    assert_eq!(*log.lock().unwrap(), vec!["main:on_quit", "child:on_quit"]);
    assert!(
        frames.load(Ordering::Relaxed) <= 10,
        "expected early exit well before 600 frames, polled {}",
        frames.load(Ordering::Relaxed),
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn headless_on_quit_cleanup_holds_until_idle_and_exits_when_token_finishes() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("cleanup-e2e");
    let script = dir.join("script.json");
    let tree = dir.join("tree.json");
    std::fs::write(&script, r#"[{"t": 0.02, "type": "tap", "key": "quit-btn"}]"#).unwrap();

    let ticks = Arc::new(AtomicUsize::new(0));
    let ticks_init = Arc::clone(&ticks);

    struct CleanupApp {
        ticks: Arc<AtomicUsize>,
        saving: bool,
        token: Option<QuitCleanup>,
    }
    fn view(s: &CleanupApp, _: &mut Cx<CleanupApp>) -> El {
        let label = if s.saving { "saving-progress" } else { "idle" };
        el().key("quit-btn")
            .w_full()
            .h_full()
            .on_press(|_: &mut CleanupApp, tx: &mut Tx| tx.quit())
            .child(text(label).key("label"))
    }
    fn poll(s: &mut CleanupApp, _: f64, _: &mut Tx) -> bool {
        let n = s.ticks.fetch_add(1, Ordering::Relaxed) + 1;
        if s.saving && n >= 12
            && let Some(tok) = s.token.take()
        {
            tok.finish();
        }
        false
    }

    let spec = AppSpec {
        poll: Some(poll),
        ..AppSpec::new("CleanupApp", (140.0, 60.0), || unreachable!(), view)
    };
    let app = App::new(spec)
        .init(move || CleanupApp { ticks: ticks_init, saving: false, token: None })
        .keep_visible_during_quit_cleanup(true)
        .on_quit_cleanup(Duration::from_secs(5), |s, tok, _| {
            s.saving = true;
            s.token = Some(tok);
        });

    // --until-idle 0.05 (3 frames) would stop early if IdleStop ignored WaitingCleanup.
    let args = Args::parse_from(
        [
            "--script", script.to_str().unwrap(),
            "--until-idle", "0.05",
            "--duration", "10",
            "--fps", "60",
            "--scale", "1",
            "--tree", tree.to_str().unwrap(),
        ]
        .map(String::from)
        .into(),
    );
    crate::tooling::headless::try_headless(app, args).unwrap();

    let n = ticks.load(Ordering::Relaxed);
    assert!(
        (12..30).contains(&n),
        "expected cleanup to stay alive until tick 12 and exit well before 300s timeout / 600 frames, got {n}",
    );
    let dump = std::fs::read_to_string(&tree).unwrap();
    assert!(dump.contains("saving-progress"), "kept-visible window should render cleanup progress UI: {dump}");
    std::fs::remove_dir_all(&dir).ok();
}

fn make_window_with_handle(
    name: &'static str,
    log: Arc<Mutex<HookLog>>,
    args: &Args,
    wake: HeadlessWake,
    selected: bool,
    configure: impl FnOnce(App<TestState>) -> App<TestState>,
) -> (HostedWindow, crate::AppHandle<TestState>) {
    let spec = AppSpec::new(name, (160.0, 90.0), || unreachable!(), plain_view);
    let app = App::new(spec)
        .init(move || TestState {
            name,
            log,
            defer_quit_request: false,
            quit_in_request: false,
        })
        .on_close(|s, _| s.log.lock().unwrap().events.push(format!("{}:on_close", s.name)))
        .on_quit(|s, _| {
            let mut l = s.log.lock().unwrap();
            l.events.push(format!("{}:on_quit", s.name));
            l.quit_scopes.push((crate::quit_reason(), crate::session_ending(), crate::quitting()));
        });
    let app = configure(app);
    let handle = app.handle();
    let win = HostedWindow::from_app(
        name.into(),
        app,
        WindowOptions::default(),
        None,
        false,
        args,
        selected,
        selected,
        1.0,
        true,
        wake,
    )
    .unwrap();
    (win, handle)
}

#[test]
fn headless_clean_update_handoff_keeps_windows_live_and_exits_with_update_reason() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));
    let (win, handle) = make_window_with_handle("main", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.on_quit_request_with_reason(|s, reason, _| {
            s.log.lock().unwrap().events.push(format!("ask:{reason:?}"));
            QuitResponse::Allow
        })
    });
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();

    let decided = Arc::new(Mutex::new(Vec::<bool>::new()));
    let d = Arc::clone(&decided);
    handle.request_quit_then(QuitReason::Update, move |allow| d.lock().unwrap().push(allow));
    pool.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();

    assert_eq!(*decided.lock().unwrap(), vec![true]);
    assert!(!pool.quitting(), "windows must stay live in HandoffApproved until updater calls quit()");
    assert!(pool.windows[0].visible());
    assert_eq!(
        pool.consent_state(),
        crate::quit::request::QuitConsentState::HandoffApproved {
            reason: QuitReason::Update,
            mac_no: crate::quit::request::PendingMacNo::None,
        },
    );

    // Updater calls handle.quit(): exits with QuitReason::Update WITHOUT re-asking on_quit_request.
    handle.quit();
    pool.drain_all(&args, &desktop, 0.05, Some(1)).unwrap();
    assert!(pool.exited());
    assert_eq!(pool.quit_reason(), Some(QuitReason::Update));
    assert_eq!(log.lock().unwrap().events, vec!["ask:Update", "main:on_quit"]);
    assert_eq!(log.lock().unwrap().quit_scopes, vec![(Some(QuitReason::Update), false, true)]);
}

#[test]
fn headless_multi_window_dirty_deferral_chains_handoff_relaunch_and_cancel() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();

    // Part 1: Window 1 Allow, Window 2 Defer, Window 3 dirty -> save & tx.request_quit() chains
    // to Window 3 -> save & tx.quit() approves Handoff -> handle.cancel_quit() returns to Idle.
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));
    let (w1, h1) = make_window_with_handle("w1", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.on_quit_request(|s, _| {
            s.log.lock().unwrap().events.push("w1:ask".into());
            QuitResponse::Allow
        })
    });
    let (w2, h2) = make_window_with_handle("w2", Arc::clone(&log), &args, wake.clone(), false, |app| {
        app.on_quit_request(|s, _| {
            s.log.lock().unwrap().events.push(format!("w2:ask:{}", s.defer_quit_request));
            if s.defer_quit_request { QuitResponse::Defer } else { QuitResponse::Allow }
        })
    });
    let (w3, h3) = make_window_with_handle("w3", Arc::clone(&log), &args, wake.clone(), false, |app| {
        app.on_quit_request(|s, _| {
            s.log.lock().unwrap().events.push(format!("w3:ask:{}", s.defer_quit_request));
            if s.defer_quit_request { QuitResponse::Defer } else { QuitResponse::Allow }
        })
    });
    h2.update(|s, _| s.defer_quit_request = true);
    h3.update(|s, _| s.defer_quit_request = true);
    let mut pool = WindowPool::new(vec![w1, w2, w3], &args, &desktop, 1.0, true, wake).unwrap();
    pool.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();

    let decisions = Arc::new(Mutex::new(Vec::<bool>::new()));
    let d = Arc::clone(&decisions);
    h1.request_quit_then(QuitReason::Update, move |ok| d.lock().unwrap().push(ok));
    pool.drain_all(&args, &desktop, 0.01, Some(1)).unwrap();
    assert!(decisions.lock().unwrap().is_empty(), "Defer must NOT invoke on_decision yet");
    assert_eq!(crate::quit_reason(), None);

    // Window 2 saves and calls tx.request_quit() -> chains into dirty Window 3!
    h2.update(|s, tx| {
        s.defer_quit_request = false;
        tx.request_quit();
    });
    pool.drain_all(&args, &desktop, 0.02, Some(2)).unwrap();
    assert!(decisions.lock().unwrap().is_empty(), "Window 3 Defer still holds handoff token");

    // Window 3 saves and calls tx.quit() -> resumes handoff and fires on_decision(true)!
    h3.update(|s, tx| {
        s.defer_quit_request = false;
        tx.quit();
    });
    pool.drain_all(&args, &desktop, 0.03, Some(3)).unwrap();
    assert_eq!(*decisions.lock().unwrap(), vec![true]);
    assert!(!pool.quitting(), "HandoffApproved keeps windows live");

    // handle.cancel_quit() from HandoffApproved returns cleanly to Idle.
    h1.cancel_quit();
    pool.drain_all(&args, &desktop, 0.04, Some(4)).unwrap();
    assert_eq!(pool.consent_state(), crate::quit::request::QuitConsentState::Idle);

    // Part 2: Cancel from Deferred via tx.cancel_quit() fires cb(false) & returns to Idle;
    // SessionEnd and superseded request_quit_then also fire cb(false).
    h2.update(|s, _| s.defer_quit_request = true);
    pool.drain_all(&args, &desktop, 0.05, Some(5)).unwrap();
    let d_cancel = Arc::clone(&decisions);
    h1.request_quit_then(QuitReason::Update, move |ok| d_cancel.lock().unwrap().push(ok));
    pool.drain_all(&args, &desktop, 0.06, Some(6)).unwrap();
    h2.update(|_, tx| tx.cancel_quit());
    pool.drain_all(&args, &desktop, 0.07, Some(7)).unwrap();
    assert_eq!(*decisions.lock().unwrap(), vec![true, false]);
    assert_eq!(pool.consent_state(), crate::quit::request::QuitConsentState::Idle);

    let d_sup = Arc::clone(&decisions);
    h1.request_quit_then(QuitReason::Update, move |ok| d_sup.lock().unwrap().push(ok));
    pool.drain_all(&args, &desktop, 0.08, Some(8)).unwrap();
    let d_sess = Arc::clone(&decisions);
    h1.request_quit_then(QuitReason::Update, move |ok| d_sess.lock().unwrap().push(ok));
    pool.drain_all(&args, &desktop, 0.09, Some(9)).unwrap();
    assert_eq!(*decisions.lock().unwrap(), vec![true, false, false], "superseded request fires false");
    pool.handle_quit_request(QuitReason::SessionEnd, 0.10);
    assert_eq!(*decisions.lock().unwrap(), vec![true, false, false, false], "SessionEnd fires false");

    // Part 3: PendingRelaunch latch survives dirty deferral and upgrades tx.quit() into Relaunch.
    let wake_r = HeadlessWake::default();
    let log_r = Arc::new(Mutex::new(HookLog::default()));
    let (rw1, rh1) = make_window_with_handle("rw1", Arc::clone(&log_r), &args, wake_r.clone(), true, |app| {
        app.on_quit_request(|_, _| QuitResponse::Allow)
    });
    let (rw2, rh2) = make_window_with_handle("rw2", Arc::clone(&log_r), &args, wake_r.clone(), false, |app| {
        app.on_quit_request(|s, _| if s.defer_quit_request { QuitResponse::Defer } else { QuitResponse::Allow })
    });
    let (rw3, rh3) = make_window_with_handle("rw3", Arc::clone(&log_r), &args, wake_r.clone(), false, |app| {
        app.on_quit_request(|s, _| if s.defer_quit_request { QuitResponse::Defer } else { QuitResponse::Allow })
    });
    rh2.update(|s, _| s.defer_quit_request = true);
    rh3.update(|s, _| s.defer_quit_request = true);
    let mut pool_r = WindowPool::new(vec![rw1, rw2, rw3], &args, &desktop, 1.0, true, wake_r).unwrap();
    pool_r.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();

    rh1.request_relaunch();
    pool_r.drain_all(&args, &desktop, 0.01, Some(1)).unwrap();
    assert!(!pool_r.quitting());
    rh2.update(|s, tx| { s.defer_quit_request = false; tx.request_quit(); });
    pool_r.drain_all(&args, &desktop, 0.02, Some(2)).unwrap();
    assert!(!pool_r.quitting(), "Window 3 still dirty");
    rh3.update(|s, tx| { s.defer_quit_request = false; tx.quit(); });
    pool_r.drain_all(&args, &desktop, 0.03, Some(3)).unwrap();
    assert!(pool_r.exited());
    assert_eq!(pool_r.quit_after(), crate::quit::After::Relaunch, "PendingRelaunch must upgrade tx.quit()");
}

#[test]
fn headless_last_main_window_close_runs_close_request_quit_request_close_quit_cleanup_in_order() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));

    let (w1, _h1) = make_window_with_handle("w1", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.on_close_request(|s, _| {
            s.log.lock().unwrap().events.push("w1:on_close_request".into());
            crate::CloseResponse::Close
        })
        .on_quit_request(|s, _| {
            s.log.lock().unwrap().events.push("w1:on_quit_request".into());
            QuitResponse::Allow
        })
    });
    let (w2, h2) = make_window_with_handle("w2", Arc::clone(&log), &args, wake.clone(), false, |app| {
        app.on_close_request(|s, _| {
            s.log.lock().unwrap().events.push("w2:on_close_request".into());
            crate::CloseResponse::Close
        })
        .on_quit_request(|s, _| {
            s.log.lock().unwrap().events.push("w2:on_quit_request".into());
            if s.defer_quit_request { QuitResponse::Defer } else { QuitResponse::Allow }
        })
        .on_quit_cleanup(Duration::from_secs(2), |s, tok, _| {
            s.log.lock().unwrap().events.push("w2:on_quit_cleanup".into());
            tok.finish();
        })
    });
    h2.update(|s, _| s.defer_quit_request = true);
    let mut pool = WindowPool::new(vec![w1, w2], &args, &desktop, 1.0, true, wake).unwrap();
    pool.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();

    // Closing 1 of 2 main windows skips on_quit_request completely.
    pool.close_requested_at(0, 0.01);
    assert!(pool.windows[0].finished());
    assert!(!pool.quitting());
    assert_eq!(log.lock().unwrap().events, vec!["w1:on_close_request", "w1:on_close"]);

    // Closing the last main window runs on_close_request -> on_quit_request (defers first).
    log.lock().unwrap().events.clear();
    pool.close_requested_at(1, 0.02);
    assert!(!pool.windows[1].finished(), "deferred on_quit_request keeps last window open");
    assert!(!pool.quitting());
    assert_eq!(log.lock().unwrap().events, vec!["w2:on_close_request", "w2:on_quit_request"]);

    // Now allow and close last main window -> exact order:
    // on_close_request -> on_quit_request -> on_close -> on_quit -> on_quit_cleanup.
    log.lock().unwrap().events.clear();
    h2.update(|s, _| s.defer_quit_request = false);
    pool.drain_all(&args, &desktop, 0.03, Some(1)).unwrap();
    pool.close_requested_at(1, 0.04);
    assert!(pool.exited());
    assert_eq!(
        log.lock().unwrap().events,
        vec![
            "w2:on_close_request",
            "w2:on_quit_request",
            "w2:on_close",
            "w2:on_quit",
            "w2:on_quit_cleanup",
        ],
    );
}

#[test]
fn headless_deferred_relaunch_tx_quit_chains_through_dirty_window_3_without_data_loss() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));

    let (w1, h1) = make_window_with_handle("w1", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.on_quit_request(|_, _| QuitResponse::Allow)
    });
    let (w2, h2) = make_window_with_handle("w2", Arc::clone(&log), &args, wake.clone(), false, |app| {
        app.on_quit_request(|s, _| if s.defer_quit_request { QuitResponse::Defer } else { QuitResponse::Allow })
    });
    let (w3, h3) = make_window_with_handle("w3", Arc::clone(&log), &args, wake.clone(), false, |app| {
        app.on_quit_request(|s, _| {
            s.log.lock().unwrap().events.push(format!("w3:ask:{}", s.defer_quit_request));
            if s.defer_quit_request { QuitResponse::Defer } else { QuitResponse::Allow }
        })
    });
    h2.update(|s, _| s.defer_quit_request = true);
    h3.update(|s, _| s.defer_quit_request = true);
    let mut pool = WindowPool::new(vec![w1, w2, w3], &args, &desktop, 1.0, true, wake).unwrap();
    pool.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();

    // Relaunch requested -> Window 2 defers.
    h1.request_relaunch();
    pool.drain_all(&args, &desktop, 0.01, Some(1)).unwrap();
    assert!(!pool.quitting());

    // Window 2 saves & calls tx.quit() directly -> MUST re-ask remaining windows so dirty Window 3 defers!
    h2.update(|s, tx| {
        s.defer_quit_request = false;
        tx.quit();
    });
    pool.drain_all(&args, &desktop, 0.02, Some(2)).unwrap();
    assert!(!pool.quitting(), "tx.quit() from Window 2 must NOT skip dirty Window 3 during Deferred Relaunch");
    assert_eq!(log.lock().unwrap().events, vec!["w3:ask:true"]);

    // Window 3 saves & calls tx.quit() -> all allow -> exits with After::Relaunch!
    h3.update(|s, tx| {
        s.defer_quit_request = false;
        tx.quit();
    });
    pool.drain_all(&args, &desktop, 0.03, Some(3)).unwrap();
    assert!(pool.exited());
    assert_eq!(pool.quit_after(), crate::quit::After::Relaunch);
}

#[test]
fn headless_tx_quit_inside_window1_hook_during_handoff_still_asks_dirty_window2() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(HookLog::default()));

    let (w1, h1) = make_window_with_handle("w1", Arc::clone(&log), &args, wake.clone(), true, |app| {
        app.on_quit_request(|s, tx| {
            s.log.lock().unwrap().events.push("w1:ask_and_quit".into());
            tx.quit();
            QuitResponse::Allow
        })
    });
    let (w2, h2) = make_window_with_handle("w2", Arc::clone(&log), &args, wake.clone(), false, |app| {
        app.on_quit_request(|s, _| {
            s.log.lock().unwrap().events.push(format!("w2:ask:{}", s.defer_quit_request));
            if s.defer_quit_request { QuitResponse::Defer } else { QuitResponse::Allow }
        })
    });
    h2.update(|s, _| s.defer_quit_request = true);
    let mut pool = WindowPool::new(vec![w1, w2], &args, &desktop, 1.0, true, wake).unwrap();
    pool.drain_all(&args, &desktop, 0.0, Some(0)).unwrap();

    let decided = Arc::new(Mutex::new(Vec::<bool>::new()));
    let d = Arc::clone(&decided);
    h1.request_quit_then(QuitReason::Update, move |ok| d.lock().unwrap().push(ok));
    pool.drain_all(&args, &desktop, 0.01, Some(1)).unwrap();

    assert!(decided.lock().unwrap().is_empty(), "Window 1 tx.quit() must NOT approve handoff before dirty Window 2 is asked");
    assert!(!pool.quitting());
    assert_eq!(log.lock().unwrap().events, vec!["w1:ask_and_quit", "w2:ask:true"]);

    // Window 2 saves & calls tx.quit() -> now handoff approves!
    h2.update(|s, tx| {
        s.defer_quit_request = false;
        tx.quit();
    });
    pool.drain_all(&args, &desktop, 0.02, Some(2)).unwrap();
    assert_eq!(*decided.lock().unwrap(), vec![true]);
    assert!(!pool.quitting(), "HandoffApproved keeps windows live until updater calls quit()");
}

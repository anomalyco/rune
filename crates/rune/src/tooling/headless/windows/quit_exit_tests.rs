//! Regression tests ensuring headless runs and standalone hosted windows execute `App::on_quit`
//! and bounded `App::on_quit_cleanup` before returning on exit or error (#11214).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::tooling::headless::try_headless;
use crate::tooling::{Args, headless_run};
use crate::{
    App, AppHandle, AppSpec, Cx, El, QuitCleanup, QuitReason, QuitResponse, Tx, WindowOptions, el,
    text,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-headless-quit-exit-{tag}-{}-{id}",
            std::process::id(),
        ));
        std::fs::remove_dir_all(&path).ok();
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

type WorkerSlot = Arc<Mutex<Option<std::thread::JoinHandle<()>>>>;

struct OrderState {
    log: Arc<Mutex<Vec<&'static str>>>,
    held: Arc<Mutex<Option<QuitCleanup>>>,
    worker: WorkerSlot,
}

fn spawn_delayed_finish(s: &mut OrderState, tok: QuitCleanup, _: &mut Tx) {
    s.log.lock().unwrap().push("cleanup_start");
    let log_t = Arc::clone(&s.log);
    *s.worker.lock().unwrap() = Some(std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(25));
        log_t.lock().unwrap().push("cleanup_done");
        tok.finish();
    }));
}

impl Drop for OrderState {
    fn drop(&mut self) {
        self.log.lock().unwrap().push("drop");
    }
}

fn root_view<S>(_: &S, _: &mut Cx<S>) -> El {
    el().key("root").w_full().h_full().child(text("ok"))
}

fn default_args() -> Args {
    Args::parse_from(["--scale", "1"].map(String::from).into())
}

fn make_order_window(
    name: &'static str,
    log: Arc<Mutex<Vec<&'static str>>>,
    held: Arc<Mutex<Option<QuitCleanup>>>,
    worker: WorkerSlot,
    args: &Args,
    wake: HeadlessWake,
    configure: impl FnOnce(App<OrderState>) -> App<OrderState>,
) -> (HostedWindow, AppHandle<OrderState>) {
    let spec = AppSpec::new(name, (120.0, 80.0), || unreachable!(), root_view);
    let app = App::new(spec)
        .init(move || OrderState { log, held, worker })
        .on_quit(|s, _| s.log.lock().unwrap().push("on_quit"));
    let app = configure(app);
    let handle = app.handle();
    let win = HostedWindow::from_app(
        name.into(),
        app,
        WindowOptions::default(),
        None,
        false,
        args,
        true,
        true,
        1.0,
        true,
        wake,
    )
    .unwrap();
    (win, handle)
}

fn take_log(log: &Arc<Mutex<Vec<&'static str>>>) -> Vec<&'static str> {
    log.lock().unwrap().clone()
}

#[test]
fn shutdown_for_exit_waits_for_worker_finish_and_update_and_is_idempotent() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();

    // 1. Worker finishes QuitCleanup token directly and wakes wait loop promptly.
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(Vec::new()));
    let held = Arc::new(Mutex::new(None));
    let worker = Arc::new(Mutex::new(None));
    let (win, _) = make_order_window("worker", Arc::clone(&log), Arc::clone(&held), Arc::clone(&worker), &args, wake.clone(), |app| {
        app.on_quit_cleanup(Duration::from_secs(5), spawn_delayed_finish)
    });
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    let started = crate::time::now();
    pool.shutdown_for_exit(&args, &desktop, 0.0);
    assert!(pool.exited());
    assert!(started.elapsed() < Duration::from_secs(2), "worker finish should wake immediately");
    // Second call is a strict no-op.
    pool.shutdown_for_exit(&args, &desktop, 0.5);
    assert_eq!(take_log(&log), vec!["on_quit", "cleanup_start", "cleanup_done"]);
    drop(pool);
    assert_eq!(take_log(&log), vec!["on_quit", "cleanup_start", "cleanup_done", "drop"]);
    if let Some(t) = worker.lock().unwrap().take() {
        t.join().unwrap();
    }

    // 2. Worker finishes token via AppHandle::update; shutdown_for_exit drains updates promptly.
    let wake2 = HeadlessWake::default();
    let log2 = Arc::new(Mutex::new(Vec::new()));
    let held2 = Arc::new(Mutex::new(None));
    let (win2, handle2) = make_order_window("update", Arc::clone(&log2), Arc::clone(&held2), Arc::new(Mutex::new(None)), &args, wake2.clone(), |app| {
        app.on_quit_cleanup(Duration::from_secs(5), |s, tok, _| {
            s.log.lock().unwrap().push("cleanup_start");
            *s.held.lock().unwrap() = Some(tok);
        })
    });
    let mut pool2 = WindowPool::new(vec![win2], &args, &desktop, 1.0, true, wake2).unwrap();
    let log2_ref = Arc::clone(&log2);
    let updater = std::thread::spawn(move || {
        while !log2_ref.lock().unwrap().contains(&"cleanup_start") {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(20));
        handle2.update(|s, _| {
            s.log.lock().unwrap().push("update_done");
            if let Some(tok) = s.held.lock().unwrap().take() {
                tok.finish();
            }
        });
    });
    let started2 = crate::time::now();
    pool2.shutdown_for_exit(&args, &desktop, 0.0);
    updater.join().unwrap();
    assert!(pool2.exited());
    assert!(started2.elapsed() < Duration::from_secs(2));
    assert_eq!(take_log(&log2), vec!["on_quit", "cleanup_start", "update_done"]);
}

#[test]
fn shutdown_for_exit_preserves_existing_deadline_and_handles_non_finite_time() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();

    // Start WaitingCleanup at t = 0.0 with a 5 s deadline, then enter shutdown_for_exit past it.
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(Vec::new()));
    let held = Arc::new(Mutex::new(None));
    let (win, _) = make_order_window("past", Arc::clone(&log), Arc::clone(&held), Arc::new(Mutex::new(None)), &args, wake.clone(), |app| {
        app.on_quit_cleanup(Duration::from_secs(5), |s, tok, _| {
            s.log.lock().unwrap().push("cleanup_start");
            *s.held.lock().unwrap() = Some(tok);
        })
    });
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    pool.begin_quit(QuitReason::User, 0.0);
    assert!(pool.cleanup_waiting());
    let started = crate::time::now();
    pool.shutdown_for_exit(&args, &desktop, 6.0);
    assert!(pool.exited());
    assert!(started.elapsed() < Duration::from_secs(1), "expired deadline must not extend");
    assert_eq!(take_log(&log), vec!["on_quit", "cleanup_start"]);
    drop(held.lock().unwrap().take());

    // Non-finite now_t never revives an already-active finite WaitingCleanup deadline.
    for bad_t in [f64::INFINITY, f64::NAN, f64::NEG_INFINITY] {
        let w = HeadlessWake::default();
        let l = Arc::new(Mutex::new(Vec::new()));
        let h = Arc::new(Mutex::new(None));
        let (win, _) = make_order_window("active-nf", Arc::clone(&l), Arc::clone(&h), Arc::new(Mutex::new(None)), &args, w.clone(), |app| {
            app.on_quit_cleanup(Duration::from_secs(5), |s, tok, _| {
                s.log.lock().unwrap().push("cleanup_start");
                *s.held.lock().unwrap() = Some(tok);
            })
        });
        let mut p = WindowPool::new(vec![win], &args, &desktop, 1.0, true, w).unwrap();
        p.begin_quit(QuitReason::User, 0.0);
        assert!(p.cleanup_waiting());
        let t0 = crate::time::now();
        p.shutdown_for_exit(&args, &desktop, bad_t);
        assert!(p.exited());
        assert!(t0.elapsed() < Duration::from_secs(1), "non-finite now_t={bad_t} must not revive 5 s deadline");
        assert_eq!(take_log(&l), vec!["on_quit", "cleanup_start"]);
        drop(h.lock().unwrap().take());
    }

    // Non-finite now_t on a fresh shutdown falls back cleanly without panicking.
    for bad_t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let w = HeadlessWake::default();
        let l = Arc::new(Mutex::new(Vec::new()));
        let h = Arc::new(Mutex::new(None));
        let (win, _) = make_order_window("nan", Arc::clone(&l), Arc::clone(&h), Arc::new(Mutex::new(None)), &args, w.clone(), |app| {
            app.on_quit_cleanup(Duration::ZERO, |s, tok, _| {
                s.log.lock().unwrap().push("cleanup_zero");
                *s.held.lock().unwrap() = Some(tok);
            })
        });
        let mut p = WindowPool::new(vec![win], &args, &desktop, 1.0, true, w).unwrap();
        p.shutdown_for_exit(&args, &desktop, bad_t);
        assert!(p.exited());
        assert_eq!(take_log(&l), vec!["on_quit", "cleanup_zero"]);
        drop(h.lock().unwrap().take());
    }
}

#[test]
fn shutdown_for_exit_preserves_accepted_session_end_and_shutdown_hosted_windows() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();

    // Empty slice is a fast no-op.
    quit::shutdown_hosted_windows(Vec::new(), &args, 1.0, true, HeadlessWake::default());

    // Accepted SessionEnd skips on_quit_cleanup and avoids repeating on_quit.
    let wake = HeadlessWake::default();
    let log = Arc::new(Mutex::new(Vec::new()));
    let held = Arc::new(Mutex::new(None));
    let (win, _) = make_order_window("sess", Arc::clone(&log), Arc::clone(&held), Arc::new(Mutex::new(None)), &args, wake.clone(), |app| {
        app.on_quit_request(|_, _| QuitResponse::Quit)
            .on_quit_cleanup(Duration::from_secs(5), |s, _tok, _| {
                s.log.lock().unwrap().push("unexpected_cleanup");
            })
    });
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    assert!(pool.handle_quit_request(QuitReason::SessionEnd, 0.1));
    assert!(!pool.quitting());
    pool.shutdown_for_exit(&args, &desktop, 0.2);
    assert!(pool.exited());
    assert_eq!(take_log(&log), vec!["on_quit"]);

    // Standalone HostedWindow runs on_quit, on_quit_cleanup, and then drops.
    let wake2 = HeadlessWake::default();
    let log2 = Arc::new(Mutex::new(Vec::new()));
    let held2 = Arc::new(Mutex::new(None));
    let (win2, _) = make_order_window("standalone", Arc::clone(&log2), Arc::clone(&held2), Arc::new(Mutex::new(None)), &args, wake2.clone(), |app| {
        app.on_quit_cleanup(Duration::from_secs(5), |s, tok, _| {
            s.log.lock().unwrap().push("cleanup_sync");
            tok.finish();
        })
    });
    quit::shutdown_hosted_windows(vec![win2], &args, 1.0, true, wake2);
    assert_eq!(take_log(&log2), vec!["on_quit", "cleanup_sync", "drop"]);

    // Accepted SessionEnd followed by Tx::quit() (which passes QuitReason::User) keeps
    // SessionEnd and skips on_quit_cleanup.
    let wake3 = HeadlessWake::default();
    let log3 = Arc::new(Mutex::new(Vec::new()));
    let held3 = Arc::new(Mutex::new(None));
    let (win3, _) = make_order_window("sess-tx", Arc::clone(&log3), Arc::clone(&held3), Arc::new(Mutex::new(None)), &args, wake3.clone(), |app| {
        app.on_quit_request(|_, _| QuitResponse::Quit)
            .on_quit_cleanup(Duration::from_secs(5), |s, _tok, _| {
                s.log.lock().unwrap().push("unexpected_cleanup");
            })
    });
    let mut pool3 = WindowPool::new(vec![win3], &args, &desktop, 1.0, true, wake3).unwrap();
    assert!(pool3.handle_quit_request(QuitReason::SessionEnd, 0.1));
    pool3.windows[0].app.rt_mut().shell_request = Some(Shell::Quit);
    pool3.drain_all(&args, &desktop, 0.2, Some(1)).unwrap();
    assert!(pool3.exited());
    assert!(!pool3.cleanup_waiting());
    assert_eq!(pool3.quit_reason(), Some(QuitReason::SessionEnd));
    assert_eq!(take_log(&log3), vec!["on_quit"]);
}

#[test]
fn shutdown_for_exit_counts_sync_hook_time_against_timeout() {
    let _opened = OpenedGuard::new();
    let args = default_args();
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();

    struct SyncHookState {
        after_hook: Arc<Mutex<Option<crate::time::Instant>>>,
        held: Arc<Mutex<Option<QuitCleanup>>>,
    }
    let after_hook = Arc::new(Mutex::new(None));
    let held = Arc::new(Mutex::new(None));
    let (ah, h) = (Arc::clone(&after_hook), Arc::clone(&held));
    let spec = AppSpec::new("sync-budget", (120.0, 80.0), || unreachable!(), root_view);
    let app = App::new(spec)
        .init(move || SyncHookState { after_hook: ah, held: h })
        .on_quit_cleanup(Duration::from_millis(250), |s, tok, _| {
            std::thread::sleep(Duration::from_millis(270));
            *s.held.lock().unwrap() = Some(tok);
            *s.after_hook.lock().unwrap() = Some(crate::time::now());
        });
    let win = HostedWindow::from_app(
        "sync-budget".into(),
        app,
        WindowOptions::default(),
        None,
        false,
        &args,
        true,
        true,
        1.0,
        true,
        wake.clone(),
    )
    .unwrap();
    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    pool.shutdown_for_exit(&args, &desktop, 0.0);
    let post_hook = after_hook.lock().unwrap().expect("on_quit_cleanup ran").elapsed();
    assert!(pool.exited());
    assert!(
        post_hook < Duration::from_millis(120),
        "sync hook time must count against 250 ms timeout; waited {post_hook:?} after hook returned",
    );
    drop(held.lock().unwrap().take());
}

#[test]
fn headless_script_wait_s_timeout_runs_quit_cleanup_then_drop_in_order() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let dir = TempDir::new("wait-timeout");
    let script = dir.join("script.json");
    std::fs::write(&script, r#"[{"t": 0.0, "type": "tap", "key": "missing", "wait_s": 0.05}]"#).unwrap();

    let log = Arc::new(Mutex::new(Vec::new()));
    let held = Arc::new(Mutex::new(None));
    let log_init = Arc::clone(&log);
    let held_init = Arc::clone(&held);
    let worker = Arc::new(Mutex::new(None));
    let worker_init = Arc::clone(&worker);

    let err = App::new(AppSpec::new("wait-timeout", (100.0, 60.0), || unreachable!(), root_view))
        .init(move || OrderState { log: log_init, held: held_init, worker: worker_init })
        .on_quit(|s, _| s.log.lock().unwrap().push("on_quit"))
        .on_quit_cleanup(Duration::from_secs(5), spawn_delayed_finish)
        .args(["--script", script.to_str().unwrap(), "--at", "0.1", "--fps", "10", "--scale", "1"].map(String::from))
        .try_run()
        .expect_err("missing key wait_s must return Err");

    if let Some(t) = worker.lock().unwrap().take() {
        t.join().unwrap();
    }
    assert!(err.contains(r#"no element with key "missing" after 0.05 s"#), "unexpected err: {err}");
    assert_eq!(take_log(&log), vec!["on_quit", "cleanup_start", "cleanup_done", "drop"]);
}

#[test]
fn headless_immediate_target_and_post_loop_failures_run_cleanup_once() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let dir = TempDir::new("failures");

    // 1. Immediate missing-key target failure (no wait_s).
    let missing_script = dir.join("missing.json");
    std::fs::write(&missing_script, r#"[{"t": 0.0, "type": "tap", "key": "missing"}]"#).unwrap();
    let log1 = Arc::new(Mutex::new(Vec::new()));
    let held1 = Arc::new(Mutex::new(None));
    let (l1, h1) = (Arc::clone(&log1), Arc::clone(&held1));
    let app1 = App::new(AppSpec::new("missing", (100.0, 60.0), || unreachable!(), root_view))
        .init(move || OrderState { log: l1, held: h1, worker: Arc::new(Mutex::new(None)) })
        .on_quit(|s, _| s.log.lock().unwrap().push("on_quit"))
        .on_quit_cleanup(Duration::from_secs(2), |s, tok, _| {
            s.log.lock().unwrap().push("cleanup");
            tok.finish();
        });
    let args1 = Args::parse_from(
        ["--script", missing_script.to_str().unwrap(), "--frames", "2", "--scale", "1"]
            .map(String::from)
            .into(),
    );
    let msg1 = try_headless(app1, args1).expect_err("missing target must fail").message();
    assert!(msg1.contains("missing"), "unexpected err: {msg1}");
    assert_eq!(take_log(&log1), vec!["on_quit", "cleanup", "drop"]);

    // 2. Post-loop output failure: --clip-out pointing at an existing directory.
    let bad_clip = dir.join("clip-dir.json");
    std::fs::create_dir_all(&bad_clip).unwrap();
    let log2 = Arc::new(Mutex::new(Vec::new()));
    let held2 = Arc::new(Mutex::new(None));
    let (l2, h2) = (Arc::clone(&log2), Arc::clone(&held2));
    let app2 = App::new(AppSpec::new("bad-clip", (100.0, 60.0), || unreachable!(), root_view))
        .init(move || OrderState { log: l2, held: h2, worker: Arc::new(Mutex::new(None)) })
        .on_quit(|s, _| s.log.lock().unwrap().push("on_quit"))
        .on_quit_cleanup(Duration::from_secs(2), |s, tok, _| {
            s.log.lock().unwrap().push("cleanup");
            tok.finish();
        });
    let args2 = Args::parse_from(
        ["--frames", "1", "--scale", "1", "--clip-out", bad_clip.to_str().unwrap()]
            .map(String::from)
            .into(),
    );
    assert!(try_headless(app2, args2).is_err(), "unwritable --clip-out directory must fail");
    assert_eq!(take_log(&log2), vec!["on_quit", "cleanup", "drop"]);
}

#[test]
fn headless_hung_cleanup_times_out_and_returns_original_error() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let dir = TempDir::new("hung");
    let script = dir.join("script.json");
    std::fs::write(&script, r#"[{"t": 0.0, "type": "tap", "key": "missing"}]"#).unwrap();

    struct HungState {
        order: OrderState,
        started: Arc<Mutex<Option<crate::time::Instant>>>,
    }
    let log = Arc::new(Mutex::new(Vec::new()));
    let held = Arc::new(Mutex::new(None));
    let cleanup_started = Arc::new(Mutex::new(None));
    let (l, h, cs) = (Arc::clone(&log), Arc::clone(&held), Arc::clone(&cleanup_started));
    let app = App::new(AppSpec::new("hung", (100.0, 60.0), || unreachable!(), |_: &HungState, _: &mut Cx<HungState>| {
        el().w_full().h_full()
    }))
        .init(move || HungState {
            order: OrderState { log: l, held: h, worker: Arc::new(Mutex::new(None)) },
            started: cs,
        })
        .on_quit(|s, _| s.order.log.lock().unwrap().push("on_quit"))
        .on_quit_cleanup(Duration::from_millis(50), |s, tok, _| {
            *s.started.lock().unwrap() = Some(crate::time::now());
            s.order.log.lock().unwrap().push("cleanup_hung");
            *s.order.held.lock().unwrap() = Some(tok);
        });
    let args = Args::parse_from(
        ["--script", script.to_str().unwrap(), "--frames", "2", "--scale", "1"]
            .map(String::from)
            .into(),
    );
    let err = try_headless(app, args).expect_err("original script error must be returned");
    let elapsed = cleanup_started.lock().unwrap().expect("cleanup must run").elapsed();
    assert!(
        matches!(err, crate::app::StartError::Headless(ref msg) if msg.contains("missing")),
        "expected StartError::Headless mentioning missing key, got {}",
        err.message(),
    );
    assert!(elapsed < Duration::from_secs(2), "hung cleanup must remain bounded, took {elapsed:?}");
    assert_eq!(take_log(&log), vec!["on_quit", "cleanup_hung", "drop"]);
    drop(held.lock().unwrap().take());
}

#[test]
fn headless_tx_quit_is_idempotent_and_session_end_skips_cleanup() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let dir = TempDir::new("idempotent");

    // 1. Tx::quit() during script runs on_quit and on_quit_cleanup strictly once.
    let quit_script = dir.join("quit.json");
    std::fs::write(&quit_script, r#"[{"t": 0.0, "type": "tap", "key": "quit-btn"}]"#).unwrap();
    let quits = Arc::new(AtomicUsize::new(0));
    let cleanups = Arc::new(AtomicUsize::new(0));
    let (q, c) = (Arc::clone(&quits), Arc::clone(&cleanups));
    struct QuitCounts {
        quits: Arc<AtomicUsize>,
        cleanups: Arc<AtomicUsize>,
    }
    let app = App::new(AppSpec::new("idemp", (100.0, 60.0), || unreachable!(), |_: &QuitCounts, _: &mut Cx<QuitCounts>| {
        el().key("quit-btn").w_full().h_full().on_press(|_: &mut QuitCounts, tx: &mut Tx| tx.quit())
    }))
    .init(move || QuitCounts { quits: q, cleanups: c })
    .on_quit(|s, _| { s.quits.fetch_add(1, Ordering::Relaxed); })
    .on_quit_cleanup(Duration::from_secs(2), |s, tok, _| {
        s.cleanups.fetch_add(1, Ordering::Relaxed);
        tok.finish();
    });
    let args = Args::parse_from(
        ["--script", quit_script.to_str().unwrap(), "--frames", "4", "--scale", "1"]
            .map(String::from)
            .into(),
    );
    try_headless(app, args).unwrap();
    assert_eq!(quits.load(Ordering::Relaxed), 1, "on_quit must run once");
    assert_eq!(cleanups.load(Ordering::Relaxed), 1, "on_quit_cleanup must run once");

    // 2. Accepted SessionEnd skips on_quit_cleanup even when a later script step fails.
    let sess_script = dir.join("sess.json");
    std::fs::write(
        &sess_script,
        r#"[{"t": 0.0, "quit_request": "session_end"}, {"t": 0.02, "type": "tap", "key": "missing"}]"#,
    )
    .unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let held = Arc::new(Mutex::new(None));
    let (l, h) = (Arc::clone(&log), Arc::clone(&held));
    let app2 = App::new(AppSpec::new("sess-err", (100.0, 60.0), || unreachable!(), root_view))
        .init(move || OrderState { log: l, held: h, worker: Arc::new(Mutex::new(None)) })
        .on_quit_request(|_, _| QuitResponse::Quit)
        .on_quit(|s, _| s.log.lock().unwrap().push("on_quit"))
        .on_quit_cleanup(Duration::from_secs(5), |s, _tok, _| {
            s.log.lock().unwrap().push("unexpected_cleanup");
        });
    let args2 = Args::parse_from(
        ["--script", sess_script.to_str().unwrap(), "--frames", "4", "--fps", "60", "--scale", "1"]
            .map(String::from)
            .into(),
    );
    assert!(try_headless(app2, args2).is_err(), "later missing key must fail");
    assert_eq!(take_log(&log), vec!["on_quit", "drop"]);
}

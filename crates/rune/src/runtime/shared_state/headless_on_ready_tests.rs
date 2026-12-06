//! Tests for opting into [`crate::App::on_ready`] via
//! [`crate::App::headless_runtime_with_on_ready`] while keeping [`crate::App::headless_runtime`]
//! unchanged (#4106).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::{
    App, AppSpec, CloseResponse, Cx, El, Env, PanicPhase, QuitReason, QuitResponse,
    SharedWindowSpec, Tx, col, el,
};

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[test]
fn default_headless_runtime_skips_and_drops_on_ready() {
    let calls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    let calls_cb = Arc::clone(&calls);
    let guard = DropFlag(Arc::clone(&dropped));

    let size = (160.0, 100.0);
    let app = App::new(AppSpec::new("SkipReady", size, || 0u8, |_, _| el()));
    let handle = app.handle();
    let mut rt = app
        .on_ready(move |_| {
            let _keep = &guard;
            calls_cb.fetch_add(1, Ordering::SeqCst);
            handle.update(|count, _| *count += 1);
        })
        .headless_runtime(size, Env::default());

    assert!(
        dropped.load(Ordering::Acquire),
        "default headless_runtime must drop on_ready without running it"
    );

    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(rt.state, 0);
}

#[test]
fn headless_runtime_with_on_ready_runs_once_after_first_frame_and_applies_update_next_frame() {
    fn view(count: &u8, _: &mut Cx<u8>) -> El {
        let key = if *count == 0 { "loading" } else { "loaded" };
        col()
            .size(160.0, 100.0)
            .child(el().key(key).size(80.0, 40.0))
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let seen_key = Arc::new(Mutex::new(None));
    let seen_ready = Arc::new(AtomicBool::new(true));
    let dropped = Arc::new(AtomicBool::new(false));

    let calls_cb = Arc::clone(&calls);
    let seen_key_cb = Arc::clone(&seen_key);
    let seen_ready_cb = Arc::clone(&seen_ready);
    let guard = DropFlag(Arc::clone(&dropped));

    let size = (160.0, 100.0);
    let app = App::new(AppSpec::new("Ready", size, || 0u8, view));
    let handle = app.handle();
    let mut rt = app
        .on_ready(move |win| {
            let _keep = &guard;
            calls_cb.fetch_add(1, Ordering::SeqCst);
            *seen_key_cb.lock().unwrap() = Some(win.key().to_owned());
            seen_ready_cb.store(win.is_ready(), Ordering::Release);
            handle.update(|count, _| *count += 1);
        })
        .headless_runtime_with_on_ready(size, Env::default());

    assert_eq!(calls.load(Ordering::SeqCst), 0, "on_ready waits for the first frame");
    assert!(!dropped.load(Ordering::Acquire), "on_ready remains armed until first frame");
    assert_eq!(rt.state, 0);

    // Frame 0 renders the loading screen, then fires on_ready once; its AppHandle::update waits.
    rt.frame(0.0);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "on_ready runs right after the first frame");
    assert!(dropped.load(Ordering::Acquire), "on_ready closure drops after firing once");
    assert_eq!(seen_key.lock().unwrap().as_deref(), Some("main"));
    assert!(!seen_ready.load(Ordering::Acquire), "headless WindowHandle has no native surface");
    assert_eq!(rt.state, 0, "update queued in on_ready applies on the next frame, not frame 0");
    assert!(rt.find("loading").is_some(), "first frame must show loading screen");
    assert!(rt.find("loaded").is_none());
    assert!(rt.headless_handle_woken(), "update queued in on_ready arms wake flag");

    // Frame 1 drains the update and commits the loaded view without re-running on_ready.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(rt.find("loaded").is_some());
    assert!(rt.find("loading").is_none());
    assert!(!rt.headless_handle_woken());

    // Subsequent frames never fire on_ready again.
    rt.frame(1.0 / 60.0);
    rt.frame_split(0.0, 1.0 / 60.0);
    assert_eq!(rt.state, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn headless_runtime_with_on_ready_orders_pre_startup_update_view_and_on_ready() {
    struct State {
        phase: u8,
        log: Arc<Mutex<Vec<String>>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.log.lock().unwrap().push(format!("view:{}", s.phase));
        el().key(format!("phase-{}", s.phase)).size(160.0, 100.0)
    }

    let log = Arc::new(Mutex::new(Vec::new()));
    let log_init = Arc::clone(&log);
    let size = (160.0, 100.0);
    let app = App::new(AppSpec::new(
        "Order",
        size,
        || State { phase: 0, log: Arc::new(Mutex::new(Vec::new())) },
        view,
    ))
    .init(move || State { phase: 0, log: log_init });
    let handle = app.handle();
    let log_pre = Arc::clone(&log);
    handle.update(move |s, _| {
        s.phase = 1;
        log_pre.lock().unwrap().push("pre-update".into());
    });

    let log_ready = Arc::clone(&log);
    let handle_ready = handle.clone();
    let mut rt = app
        .on_ready(move |_| {
            log_ready.lock().unwrap().push("on_ready".into());
            let log_post = Arc::clone(&log_ready);
            handle_ready.update(move |s, _| {
                s.phase = 2;
                log_post.lock().unwrap().push("ready-update".into());
            });
        })
        .headless_runtime_with_on_ready(size, Env::default());

    rt.frame(0.0);
    assert_eq!(
        *log.lock().unwrap(),
        ["pre-update", "view:1", "on_ready"],
        "pre-startup updates and initial view commit before on_ready runs"
    );

    rt.frame(1.0 / 60.0);
    assert_eq!(
        *log.lock().unwrap(),
        ["pre-update", "view:1", "on_ready", "ready-update", "view:2"]
    );
    assert!(rt.find("phase-2").is_some());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_runtime_with_on_ready_supports_deferred_worker_fetch_between_frames() {
    fn view(data: &Option<String>, _: &mut Cx<Option<String>>) -> El {
        let key = data.as_deref().unwrap_or("loading");
        el().key(key).size(160.0, 100.0)
    }

    let pending_fetch = Arc::new(Mutex::new(None::<crate::AppHandle<Option<String>>>));
    let pending_cb = Arc::clone(&pending_fetch);

    let size = (160.0, 100.0);
    let app = App::new(AppSpec::new("Fetch", size, || None::<String>, view));
    let handle = app.handle();
    let mut rt = app
        .on_ready(move |_| {
            *pending_cb.lock().unwrap() = Some(handle.clone());
        })
        .headless_runtime_with_on_ready(size, Env::default());

    rt.frame(0.0);
    assert!(rt.find("loading").is_some());
    let fetcher = pending_fetch
        .lock()
        .unwrap()
        .take()
        .expect("on_ready started fetch after first frame");

    std::thread::spawn(move || {
        fetcher.update(|data, _| *data = Some("loaded-item".into()));
    })
    .join()
    .unwrap();

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.as_deref(), Some("loaded-item"));
    assert!(rt.find("loaded-item").is_some());
}

#[test]
fn headless_runtime_with_on_ready_custom_key_content_height_and_update_variants() {
    #[derive(Default)]
    struct State {
        events: Vec<&'static str>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().key(format!("ev-{}", s.events.len())).size(120.0, 60.0)
    }

    let seen_key = Arc::new(Mutex::new(None));
    let seen_key_cb = Arc::clone(&seen_key);
    let app = App::new(AppSpec::new("CustomKey", (120.0, 60.0), State::default, view));
    let handle = app.handle();
    let mut rt = app
        .on_ready(move |win| {
            *seen_key_cb.lock().unwrap() = Some(win.key().to_owned());
            handle.update_if(|s, _| {
                s.events.push("if-false");
                false
            });
            handle.update_urgent(|s, _| {
                s.events.push("urgent");
            });
        })
        .headless_runtime_with_on_ready((120.0, 60.0), Env::default());

    rt.set_window_key(Some("workspace"));
    let h = rt.content_height();
    assert!((h - 60.0).abs() < 1e-3);
    assert!(seen_key.lock().unwrap().is_none(), "content_height must not fire on_ready");

    rt.frame(0.0);
    assert_eq!(seen_key.lock().unwrap().as_deref(), Some("workspace"));
    assert!(rt.state.events.is_empty());

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, ["if-false", "urgent"]);
    assert!(rt.find("ev-2").is_some());
}

#[test]
fn headless_runtime_with_on_ready_materializes_shared_window_and_ignores_secondary_frame() {
    fn main_view(count: &u8, _: &mut Cx<u8>) -> El {
        el().key(format!("main-{count}")).size(200.0, 120.0)
    }
    fn peer_view(count: &u8, _: &mut Cx<u8>) -> El {
        el().key(format!("peer-{count}")).size(120.0, 80.0)
    }

    let primary_calls = Arc::new(AtomicUsize::new(0));
    let secondary_calls = Arc::new(AtomicUsize::new(0));
    let primary_cb = Arc::clone(&primary_calls);
    let secondary_cb = Arc::clone(&secondary_calls);

    let mut app = App::new(AppSpec::new("Main", (200.0, 120.0), || 0u8, main_view));
    let _peer = app.shared_window(
        SharedWindowSpec::new("peer", "Peer", (120.0, 80.0), peer_view).on_ready(move |_| {
            secondary_cb.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let handle = app.handle();
    let mut rt = app
        .on_ready(move |_| {
            primary_cb.fetch_add(1, Ordering::SeqCst);
            let _inspector = handle.open_shared_window(SharedWindowSpec::new(
                "inspector",
                "Inspector",
                (140.0, 90.0),
                peer_view,
            ));
            handle.update(|count, _| *count += 1);
        })
        .headless_runtime_with_on_ready((200.0, 120.0), Env::default());

    // Framing a secondary shared window before the primary's first frame must not trigger primary on_ready.
    let ran_peer = rt.with_window("peer", |w| {
        w.frame(0.0);
    });
    assert!(ran_peer.is_some());
    assert_eq!(primary_calls.load(Ordering::SeqCst), 0);
    assert_eq!(secondary_calls.load(Ordering::SeqCst), 0);

    // Primary's first frame fires on_ready and materializes windows opened via AppHandle right away,
    // while leaving state updates queued for frame 1.
    rt.frame(0.0);
    assert_eq!(primary_calls.load(Ordering::SeqCst), 1);
    assert_eq!(rt.shared_window_keys(), ["peer", "inspector"]);
    assert_eq!(rt.state, 0);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, 1);
    assert_eq!(primary_calls.load(Ordering::SeqCst), 1);
    assert_eq!(secondary_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn headless_runtime_with_on_ready_respects_close_and_quit_before_first_frame() {
    // 1. Deferred close leaves on_ready armed for the first frame.
    let deferred_calls = Arc::new(AtomicUsize::new(0));
    let deferred_cb = Arc::clone(&deferred_calls);
    let mut rt_defer = App::new(AppSpec::new("Defer", (100.0, 60.0), || (), |_, _| el()))
        .on_close_request(|_, _| CloseResponse::Defer)
        .on_ready(move |_| {
            deferred_cb.fetch_add(1, Ordering::SeqCst);
        })
        .headless_runtime_with_on_ready((100.0, 60.0), Env::default());
    assert_eq!(rt_defer.request_close(), CloseResponse::Defer);
    rt_defer.frame(0.0);
    assert_eq!(deferred_calls.load(Ordering::SeqCst), 1);

    // 2. Accepted close before frame 0 drops and skips on_ready.
    let close_calls = Arc::new(AtomicUsize::new(0));
    let close_dropped = Arc::new(AtomicBool::new(false));
    let close_cb = Arc::clone(&close_calls);
    let close_guard = DropFlag(Arc::clone(&close_dropped));
    let mut rt_close = App::new(AppSpec::new("Close", (100.0, 60.0), || (), |_, _| el()))
        .on_ready(move |_| {
            let _keep = &close_guard;
            close_cb.fetch_add(1, Ordering::SeqCst);
        })
        .headless_runtime_with_on_ready((100.0, 60.0), Env::default());
    assert_eq!(rt_close.request_close(), CloseResponse::Close);
    assert!(close_dropped.load(Ordering::Acquire));
    rt_close.frame(0.0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);

    // 3. Accepted quit before frame 0 drops and skips on_ready.
    let quit_calls = Arc::new(AtomicUsize::new(0));
    let quit_dropped = Arc::new(AtomicBool::new(false));
    let quit_cb = Arc::clone(&quit_calls);
    let quit_guard = DropFlag(Arc::clone(&quit_dropped));
    let mut rt_quit = App::new(AppSpec::new("Quit", (100.0, 60.0), || (), |_, _| el()))
        .on_ready(move |_| {
            let _keep = &quit_guard;
            quit_cb.fetch_add(1, Ordering::SeqCst);
        })
        .headless_runtime_with_on_ready((100.0, 60.0), Env::default());
    assert_eq!(rt_quit.request_quit(QuitReason::User), QuitResponse::Quit);
    assert!(quit_dropped.load(Ordering::Acquire));
    rt_quit.frame(0.0);
    assert_eq!(quit_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn headless_runtime_with_on_ready_without_hook_and_frame_split_and_sizes() {
    let mut plain = App::new(AppSpec::new("Plain", (100.0, 60.0), || 0u8, |_, _| el()))
        .headless_runtime_with_on_ready((100.0, 60.0), Env::default());
    plain.frame(0.0);
    plain.frame(1.0 / 60.0);
    assert_eq!(plain.state, 0);

    let split_calls = Arc::new(AtomicUsize::new(0));
    let split_cb = Arc::clone(&split_calls);
    let mut split_rt = App::new(AppSpec::new("Split", (100.0, 60.0), || (), |_, _| el()))
        .on_ready(move |_| {
            split_cb.fetch_add(1, Ordering::SeqCst);
        })
        .headless_runtime_with_on_ready((100.0, 60.0), Env::default());
    split_rt.frame_split(0.0, 0.0);
    split_rt.frame_split(0.0, 1.0 / 60.0);
    split_rt.frame(1.0 / 60.0);
    assert_eq!(split_calls.load(Ordering::SeqCst), 1);

    assert_eq!(std::mem::size_of::<El>(), 192);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_runtime_with_on_ready_panic_recovery_and_once_only_on_unwind() {
    // 1. recover_panics(true) catches the on_ready panic as PanicPhase::Update and does not re-run.
    let recovered_calls = Arc::new(AtomicUsize::new(0));
    let recovered_cb = Arc::clone(&recovered_calls);
    let mut rt_recover = App::new(AppSpec::new("Recover", (200.0, 120.0), || (), |_, _| el()))
        .recover_panics(true)
        .on_ready(move |_| {
            recovered_cb.fetch_add(1, Ordering::SeqCst);
            panic!("boom in on_ready");
        })
        .headless_runtime_with_on_ready((200.0, 120.0), Env::default());

    rt_recover.frame(0.0);
    assert_eq!(recovered_calls.load(Ordering::SeqCst), 1);
    let report = rt_recover.panic_report().expect("panic caught by recover_panics");
    assert_eq!(report.phase(), PanicPhase::Update);
    assert!(report.message().contains("boom in on_ready"));

    rt_recover.recover_panic();
    rt_recover.frame(1.0 / 60.0);
    assert_eq!(recovered_calls.load(Ordering::SeqCst), 1);
    assert!(rt_recover.panic_report().is_none());

    // 2. Without recover_panics, panic unwinds once and on_ready is not retried on later frames.
    let raw_calls = Arc::new(AtomicUsize::new(0));
    let raw_cb = Arc::clone(&raw_calls);
    let mut rt_raw = App::new(AppSpec::new("Raw", (200.0, 120.0), || (), |_, _| el()))
        .on_ready(move |_| {
            raw_cb.fetch_add(1, Ordering::SeqCst);
            panic!("unrecovered on_ready");
        })
        .headless_runtime_with_on_ready((200.0, 120.0), Env::default());

    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt_raw.frame(0.0);
    }));
    assert!(caught.is_err());
    assert_eq!(raw_calls.load(Ordering::SeqCst), 1);

    rt_raw.frame(1.0 / 60.0);
    assert_eq!(raw_calls.load(Ordering::SeqCst), 1);
}
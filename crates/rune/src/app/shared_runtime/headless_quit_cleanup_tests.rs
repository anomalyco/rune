//! Deterministic tests for [`crate::App::on_quit_cleanup`] on headless [`crate::Runtime`] (#4107).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::el::Shell;
use crate::{
    App, AppSpec, CloseResponse, Cx, El, Env, PanicPhase, QuitCleanup, QuitCleanupStatus,
    QuitKeyEvent, QuitKeyResponse, QuitReason, QuitResponse, Runtime, SharedWindowSpec, Tx, col,
    el, text,
};

#[test]
fn issue_4107_repro_synchronous_finish_runs_cleanup_once() {
    static CLEANUPS: AtomicUsize = AtomicUsize::new(0);
    CLEANUPS.store(0, SeqCst);

    let size = (160.0, 100.0);
    let app = App::new(AppSpec::new("Cleanup", size, || (), |_, _| el()));
    let mut rt = app
        .on_quit_cleanup(Duration::from_secs(1), |_, done, _| {
            assert!(crate::quitting());
            assert_eq!(crate::quit_reason(), Some(QuitReason::User));
            assert!(!crate::session_ending());
            CLEANUPS.fetch_add(1, SeqCst);
            done.finish();
        })
        .headless_runtime(size, Env::default());

    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Idle);
    rt.frame(0.0);
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert!(rt.quitted());
    assert!(rt.window_closed());
    assert_eq!(rt.wake_deadline(), None);

    rt.frame(1.0 / 60.0);
    assert_eq!(CLEANUPS.load(SeqCst), 1);

    // Repeated quit requests never re-run cleanup.
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.request_quit(QuitReason::SessionEnd), QuitResponse::Quit);
    assert_eq!(CLEANUPS.load(SeqCst), 1);
    assert_eq!(rt.quit_reason(), Some(QuitReason::User));
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Completed);

    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn implicit_token_drop_completes_cleanup_synchronously() {
    #[derive(Default)]
    struct State {
        log: Vec<&'static str>,
    }

    let mut rt = App::new(AppSpec::new("DropDone", (120.0, 80.0), State::default, |_, _| el()))
        .on_quit(|s, _| s.log.push("on_quit"))
        .on_quit_cleanup(Duration::from_secs(2), |s, _drop_immediately, tx| {
            assert_eq!(tx.window_key(), Some("main"));
            s.log.push("on_quit_cleanup");
        })
        .on_close(|s, _| s.log.push("on_close"))
        .headless_runtime((120.0, 80.0), Env::default());

    rt.frame(0.0);
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert!(rt.window_closed());
    assert_eq!(rt.state.log, ["on_quit", "on_quit_cleanup", "on_close"]);
}

#[test]
fn deferred_or_vetoed_quit_skips_cleanup_until_accepted_and_preserves_relaunch() {
    #[derive(Default)]
    struct State {
        veto: bool,
        cleanups: u32,
        quits: u32,
        closes: u32,
    }

    let mut rt = App::new(AppSpec::new(
        "Deferred",
        (160.0, 100.0),
        || State { veto: true, ..Default::default() },
        |_, _| el(),
    ))
    .on_quit_request_with_reason(|s, _, _| {
        if s.veto { QuitResponse::Defer } else { QuitResponse::Quit }
    })
    .on_quit(|s, _| s.quits += 1)
    .on_quit_cleanup(Duration::from_secs(1), |s, done, tx| {
        s.cleanups += 1;
        tx.relaunch();
        done.finish();
    })
    .on_close(|s, _| s.closes += 1)
    .headless_runtime((160.0, 100.0), Env::default());

    rt.frame(0.0);
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    assert_eq!(rt.request_quit(QuitReason::Unknown), QuitResponse::Defer);
    rt.frame(1.0 / 60.0);
    assert!(!rt.quitted());
    assert!(!rt.window_closed());
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Idle);
    assert_eq!((rt.state.quits, rt.state.cleanups, rt.state.closes), (0, 0, 0));

    // Accepting the quit later fires cleanup strictly once and preserves tx.relaunch().
    rt.state.veto = false;
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert!(rt.quitted());
    assert!(rt.window_closed());
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert_eq!((rt.state.quits, rt.state.cleanups, rt.state.closes), (1, 1, 1));
    assert_eq!(rt.shell_request, Some(Shell::Relaunch));

    // tx.quit() inside a hook returning Defer overrides veto and fires cleanup once.
    let mut forced = App::new(AppSpec::new("Forced", (120.0, 80.0), State::default, |_, _| el()))
        .on_quit_request(|_, tx| {
            tx.quit();
            QuitResponse::Defer
        })
        .on_quit(|s, _| s.quits += 1)
        .on_quit_cleanup(Duration::from_secs(1), |s, done, _| {
            s.cleanups += 1;
            done.finish();
        })
        .on_close(|s, _| s.closes += 1)
        .headless_runtime((120.0, 80.0), Env::default());
    forced.frame(0.0);
    assert_eq!(forced.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(forced.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert_eq!((forced.state.quits, forced.state.cleanups, forced.state.closes), (1, 1, 1));
    assert_eq!(forced.shell_request, None);
}

#[test]
fn async_token_completion_wakes_applies_handle_update_and_defers_window_close() {
    struct State {
        saved: bool,
        token: Arc<Mutex<Option<QuitCleanup>>>,
        log: Vec<String>,
    }

    let token_slot = Arc::new(Mutex::new(None));
    let token_init = Arc::clone(&token_slot);
    let mut app = App::new(AppSpec::new(
        "Async",
        (200.0, 120.0),
        || unreachable!(),
        |_, _| el().size(200.0, 120.0),
    ))
    .init(move || State {
        saved: false,
        token: token_init,
        log: Vec::new(),
    })
    .on_visibility(|s, visible, _| s.log.push(format!("visible:{visible}")))
    .on_close_request(|s, _| {
        s.log.push("main:close_req".into());
        CloseResponse::Defer
    })
    .on_quit(|s, _| s.log.push("main:quit".into()))
    .on_quit_cleanup(Duration::from_secs(2), |s, done, _| {
        s.log.push("main:cleanup".into());
        *s.token.lock().unwrap() = Some(done);
    })
    .on_close(|s, _| {
        s.log.push(format!(
            "main:close:saved={}:quitting={}:reason={:?}",
            s.saved,
            crate::quitting(),
            crate::quit_reason(),
        ));
    });
    let _peer = app.shared_window(
        SharedWindowSpec::new("peer", "Peer", (120.0, 80.0), |_: &State, _| el().size(120.0, 80.0))
            .on_close_request(|s, _| {
                s.log.push("peer:close_req".into());
                CloseResponse::Defer
            })
            .on_close(|s, _| {
                s.log.push(format!("peer:close:quitting={}", crate::quitting()));
            }),
    );
    let handle = app.handle();
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    rt.frame(0.25);
    assert_eq!(rt.shared_window_keys(), ["peer"]);

    // Accept quit at t=0.25s with 2s timeout -> deadline is 2.25s.
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert!(rt.quitted());
    assert_eq!(rt.quit_reason(), Some(QuitReason::User));
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    assert!(!rt.window_closed(), "main on_close waits until cleanup finishes");
    assert_eq!(rt.shared_window_keys(), ["peer"], "secondary windows wait until cleanup finishes");
    let deadline = rt.wake_deadline().expect("active cleanup exposes deadline");
    assert!((deadline - 2.25).abs() < 1e-9);
    assert_eq!(rt.state.log, ["visible:false", "main:quit", "main:cleanup"]);

    // Advance 1.0s (t=1.25s < 2.25s) -> still waiting; repeated quit/close join without side effects.
    rt.frame(1.0);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.request_quit(QuitReason::Unknown), QuitResponse::Quit);
    assert_eq!(rt.request_close(), CloseResponse::Close);
    assert_eq!(rt.wake_deadline(), Some(deadline), "repeated quit must not extend deadline");
    assert!(!rt.window_closed());
    assert_eq!(rt.state.log.len(), 3);

    // Calling request_quit inside a lent secondary window remains a safe no-op returning Defer.
    let inner = rt.with_window("peer", |w| w.request_quit(QuitReason::SessionEnd));
    assert_eq!(inner, Some(QuitResponse::Defer));
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);

    // Simulate background worker flushing state and completing the token.
    assert!(!rt.headless_handle_woken());
    handle.update(|s, _| s.saved = true);
    token_slot.lock().unwrap().take().expect("token stored").finish();
    assert!(rt.headless_handle_woken(), "completing QuitCleanup wakes headless runtime");

    // Next frame drains handle update before completing cleanup and running on_close.
    rt.frame(0.0);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert!(rt.window_closed());
    assert!(rt.shared_window_keys().is_empty());
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(
        rt.state.log,
        [
            "visible:false",
            "main:quit",
            "main:cleanup",
            "main:close:saved=true:quitting=true:reason=Some(User)",
            "peer:close:quitting=true",
        ],
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn async_worker_panic_drops_token_and_completes_cleanup() {
    let token_slot = Arc::new(Mutex::new(None::<QuitCleanup>));
    let token_init = Arc::clone(&token_slot);
    let mut rt = App::new(AppSpec::new(
        "WorkerPanic",
        (120.0, 80.0),
        || Arc::new(Mutex::new(None::<QuitCleanup>)),
        |_, _| el(),
    ))
    .init(move || token_init)
    .on_quit_cleanup(Duration::from_secs(5), |slot, done, _| {
        *slot.lock().unwrap() = Some(done);
    })
    .headless_runtime((120.0, 80.0), Env::default());

    rt.frame(0.0);
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);

    let tok = token_slot.lock().unwrap().take().unwrap();
    let jh = std::thread::spawn(move || {
        let _guard = tok;
        panic!("worker failed while flushing");
    });
    assert!(jh.join().is_err());
    assert!(rt.headless_handle_woken());

    rt.frame(0.0);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert!(rt.window_closed());
}

#[test]
fn timeout_expires_on_virtual_clock_and_completion_wins_on_exact_deadline() {
    // 1. Token held past deadline -> TimedOut; late finish is a silent no-op.
    let held = Arc::new(Mutex::new(None::<QuitCleanup>));
    let held_init = Arc::clone(&held);
    let closes = Arc::new(AtomicUsize::new(0));
    let closes_init = Arc::clone(&closes);
    let mut rt = App::new(AppSpec::new(
        "Timeout",
        (120.0, 80.0),
        || unreachable!(),
        |_, _| el(),
    ))
    .init(move || (held_init, closes_init))
    .on_quit_cleanup(Duration::from_secs(1), |(slot, _), done, _| {
        *slot.lock().unwrap() = Some(done);
    })
    .on_close(|(_, count), _| {
        assert!(crate::quitting());
        assert_eq!(crate::quit_reason(), Some(QuitReason::User));
        count.fetch_add(1, SeqCst);
    })
    .headless_runtime((120.0, 80.0), Env::default());

    rt.frame(0.0);
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);

    rt.frame(0.5);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    assert!(!rt.window_closed());

    rt.frame_split(0.25, 0.25);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::TimedOut);
    assert!(rt.window_closed());
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(closes.load(SeqCst), 1);

    // Late finish after deadline does not wake or alter TimedOut status.
    assert!(!rt.headless_handle_woken());
    held.lock().unwrap().take().unwrap().finish();
    assert!(!rt.headless_handle_woken());
    rt.frame(0.5);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::TimedOut);
    assert_eq!(closes.load(SeqCst), 1);

    // 2. Token finishes before a frame that also reaches the deadline -> Completed wins.
    let tie = Arc::new(Mutex::new(None::<QuitCleanup>));
    let tie_init = Arc::clone(&tie);
    let mut rt_tie = App::new(AppSpec::new("Tie", (120.0, 80.0), || unreachable!(), |_, _| el()))
        .init(move || tie_init)
        .on_quit_cleanup(Duration::from_secs(1), |slot, done, _| {
            *slot.lock().unwrap() = Some(done);
        })
        .headless_runtime((120.0, 80.0), Env::default());

    rt_tie.frame(0.0);
    assert_eq!(rt_tie.request_quit(QuitReason::User), QuitResponse::Quit);
    tie.lock().unwrap().take().unwrap().finish();
    rt_tie.frame(2.0);
    assert_eq!(rt_tie.quit_cleanup_status(), QuitCleanupStatus::Completed);
}

#[test]
fn zero_and_max_timeouts_behave_deterministically() {
    // 1. Duration::ZERO with sync finish -> Completed.
    let mut sync_zero = App::new(AppSpec::new("SyncZero", (100.0, 60.0), || (), |_, _| el()))
        .on_quit_cleanup(Duration::ZERO, |_, done, _| done.finish())
        .headless_runtime((100.0, 60.0), Env::default());
    sync_zero.frame(0.0);
    assert_eq!(sync_zero.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(sync_zero.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert!(sync_zero.window_closed());

    // 2. Duration::ZERO with held token -> TimedOut immediately.
    let held = Arc::new(Mutex::new(None::<QuitCleanup>));
    let held_init = Arc::clone(&held);
    let mut async_zero = App::new(AppSpec::new("AsyncZero", (100.0, 60.0), || unreachable!(), |_, _| el()))
        .init(move || held_init)
        .on_quit_cleanup(Duration::ZERO, |slot, done, _| {
            *slot.lock().unwrap() = Some(done);
        })
        .headless_runtime((100.0, 60.0), Env::default());
    async_zero.frame(0.0);
    assert_eq!(async_zero.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(async_zero.quit_cleanup_status(), QuitCleanupStatus::TimedOut);
    assert!(async_zero.window_closed());
    held.lock().unwrap().take().unwrap().finish();
    assert!(!async_zero.headless_handle_woken());

    // 3. Duration::MAX does not panic or expire prematurely.
    let max_held = Arc::new(Mutex::new(None::<QuitCleanup>));
    let max_init = Arc::clone(&max_held);
    let mut max_rt = App::new(AppSpec::new("MaxDur", (100.0, 60.0), || unreachable!(), |_, _| el()))
        .init(move || max_init)
        .on_quit_cleanup(Duration::MAX, |slot, done, _| {
            *slot.lock().unwrap() = Some(done);
        })
        .headless_runtime((100.0, 60.0), Env::default());
    max_rt.frame(0.0);
    assert_eq!(max_rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(max_rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    max_rt.frame(3600.0);
    assert_eq!(max_rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    max_held.lock().unwrap().take().unwrap().finish();
    max_rt.frame(0.0);
    assert_eq!(max_rt.quit_cleanup_status(), QuitCleanupStatus::Completed);
}

#[test]
fn session_end_skips_cleanup_up_front_and_cuts_active_wait_short() {
    // 1. Initial SessionEnd skips on_quit_cleanup completely.
    #[derive(Default)]
    struct Counts {
        quits: u32,
        cleanups: u32,
        closes: u32,
    }
    let mut rt_skip = App::new(AppSpec::new("Skip", (120.0, 80.0), Counts::default, |_, _| el()))
        .on_quit(|s, _| s.quits += 1)
        .on_quit_cleanup(Duration::from_secs(10), |s, done, _| {
            s.cleanups += 1;
            done.finish();
        })
        .on_close(|s, _| s.closes += 1)
        .headless_runtime((120.0, 80.0), Env::default());
    rt_skip.frame(0.0);
    assert_eq!(rt_skip.request_quit(QuitReason::SessionEnd), QuitResponse::Quit);
    assert_eq!(rt_skip.quit_cleanup_status(), QuitCleanupStatus::Idle);
    assert!(rt_skip.window_closed());
    assert_eq!((rt_skip.state.quits, rt_skip.state.cleanups, rt_skip.state.closes), (1, 0, 1));

    // 2. QuitReason::Unknown is not SessionEnd, so it runs on_quit_cleanup like desktop.
    let mut rt_unknown = App::new(AppSpec::new("Unknown", (120.0, 80.0), Counts::default, |_, _| el()))
        .on_quit_cleanup(Duration::from_secs(1), |s, done, _| {
            assert_eq!(crate::quit_reason(), Some(QuitReason::Unknown));
            s.cleanups += 1;
            done.finish();
        })
        .headless_runtime((120.0, 80.0), Env::default());
    rt_unknown.frame(0.0);
    assert_eq!(rt_unknown.request_quit(QuitReason::Unknown), QuitResponse::Quit);
    assert_eq!(rt_unknown.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert_eq!(rt_unknown.state.cleanups, 1);

    // 3. SessionEnd arriving while Waiting cuts cleanup short immediately.
    let held = Arc::new(Mutex::new(None::<QuitCleanup>));
    let held_init = Arc::clone(&held);
    let close_reasons = Arc::new(Mutex::new(Vec::new()));
    let reasons_init = Arc::clone(&close_reasons);
    let mut app_mid = App::new(AppSpec::new("Mid", (120.0, 80.0), || unreachable!(), |_, _| el()))
        .init(move || (held_init, reasons_init))
        .keep_visible_during_quit_cleanup(true)
        .on_quit_cleanup(Duration::from_secs(30), |(slot, _), done, _| {
            *slot.lock().unwrap() = Some(done);
        })
        .on_close(|(_, reasons), _| {
            reasons.lock().unwrap().push(crate::quit_reason());
        });
    let _peer = app_mid.shared_window(
        SharedWindowSpec::new("peer", "Peer", (100.0, 60.0), |_, _| el()).on_close(|(_, reasons), _| {
            reasons.lock().unwrap().push(crate::quit_reason());
        }),
    );
    let mut rt_mid = app_mid.headless_runtime((120.0, 80.0), Env::default());
    rt_mid.frame(0.0);
    assert_eq!(rt_mid.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt_mid.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    assert!(!rt_mid.window_closed());

    assert_eq!(rt_mid.request_quit(QuitReason::SessionEnd), QuitResponse::Quit);
    assert_eq!(rt_mid.quit_cleanup_status(), QuitCleanupStatus::SessionEnd);
    assert_eq!(rt_mid.quit_reason(), Some(QuitReason::SessionEnd));
    assert!(rt_mid.window_closed());
    assert!(rt_mid.shared_window_keys().is_empty());
    assert_eq!(rt_mid.wake_deadline(), None);
    assert_eq!(
        *close_reasons.lock().unwrap(),
        [Some(QuitReason::SessionEnd), Some(QuitReason::SessionEnd)],
    );

    // Late token finish after SessionEnd is a silent no-op.
    held.lock().unwrap().take().unwrap().finish();
    assert!(!rt_mid.headless_handle_woken());
    assert_eq!(rt_mid.quit_cleanup_status(), QuitCleanupStatus::SessionEnd);
}

#[test]
fn keep_visible_during_quit_cleanup_renders_progress_ui_until_done() {
    struct State {
        saving: bool,
        token: Arc<Mutex<Option<QuitCleanup>>>,
        visibility: Vec<bool>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 100.0).child(if s.saving {
            el().key("saving-progress").size(120.0, 40.0).child(text("Saving..."))
        } else {
            el().key("ready").size(120.0, 40.0)
        })
    }

    let token_slot = Arc::new(Mutex::new(None));
    let token_init = Arc::clone(&token_slot);
    let mut rt = App::new(AppSpec::new("Progress", (200.0, 100.0), || unreachable!(), view))
        .init(move || State {
            saving: false,
            token: token_init,
            visibility: Vec::new(),
        })
        .keep_visible_during_quit_cleanup(true)
        .on_visibility(|s, visible, _| s.visibility.push(visible))
        .on_quit_cleanup(Duration::from_secs(5), |s, done, _| {
            s.saving = true;
            *s.token.lock().unwrap() = Some(done);
        })
        .headless_runtime((200.0, 100.0), Env::default());

    rt.frame(0.0);
    assert!(rt.find("ready").is_some());

    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    assert!(rt.state.visibility.is_empty(), "opted-in window must stay visible during cleanup");

    rt.frame(0.1);
    assert!(rt.find("saving-progress").is_some(), "progress UI renders while cleanup waits");
    assert!(rt.state.visibility.is_empty());

    token_slot.lock().unwrap().take().unwrap().finish();
    rt.frame(0.1);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert!(rt.window_closed());
    assert_eq!(rt.state.visibility, [false]);
}

#[test]
fn drop_without_quit_never_runs_cleanup_and_drop_while_waiting_closes_barrier() {
    let calls = Arc::new(AtomicUsize::new(0));

    // 1. Plain drop with no quit request.
    {
        let c = Arc::clone(&calls);
        let mut rt = App::new(AppSpec::new("NoQuit", (100.0, 60.0), || unreachable!(), |_, _| el()))
            .init(move || c)
            .on_quit_cleanup(Duration::from_secs(1), |c, done, _| {
                c.fetch_add(1, SeqCst);
                done.finish();
            })
            .headless_runtime((100.0, 60.0), Env::default());
        rt.frame(0.0);
    }
    assert_eq!(calls.load(SeqCst), 0);

    // 2. Drop after only a deferred quit request.
    {
        let c = Arc::clone(&calls);
        let mut rt = App::new(AppSpec::new("OnlyDefer", (100.0, 60.0), || unreachable!(), |_, _| el()))
            .init(move || c)
            .on_quit_request(|_, _| QuitResponse::Defer)
            .on_quit_cleanup(Duration::from_secs(1), |c, done, _| {
                c.fetch_add(1, SeqCst);
                done.finish();
            })
            .headless_runtime((100.0, 60.0), Env::default());
        rt.frame(0.0);
        assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    }
    assert_eq!(calls.load(SeqCst), 0);

    // 3. Drop after request_close (window close without request_quit).
    {
        let c = Arc::clone(&calls);
        let mut rt = App::new(AppSpec::new("OnlyClose", (100.0, 60.0), || unreachable!(), |_, _| el()))
            .init(move || c)
            .on_quit_cleanup(Duration::from_secs(1), |c, done, _| {
                c.fetch_add(1, SeqCst);
                done.finish();
            })
            .headless_runtime((100.0, 60.0), Env::default());
        rt.frame(0.0);
        assert_eq!(rt.request_close(), CloseResponse::Close);
    }
    assert_eq!(calls.load(SeqCst), 0);

    // 4. Drop while Waiting closes barrier so late token completion is a silent no-op.
    let held = Arc::new(Mutex::new(None::<QuitCleanup>));
    {
        let slot = Arc::clone(&held);
        let mut rt = App::new(AppSpec::new("DropWait", (100.0, 60.0), || unreachable!(), |_, _| el()))
            .init(move || slot)
            .on_quit_cleanup(Duration::from_secs(5), |slot, done, _| {
                *slot.lock().unwrap() = Some(done);
            })
            .headless_runtime((100.0, 60.0), Env::default());
        rt.frame(0.0);
        assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
        assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    }
    held.lock().unwrap().take().expect("token kept past drop").finish();
}

#[test]
fn main_window_closed_before_quit_runs_cleanup_without_double_on_close() {
    #[derive(Default)]
    struct State {
        log: Vec<String>,
        token: Arc<Mutex<Option<QuitCleanup>>>,
    }

    let token_slot = Arc::new(Mutex::new(None));
    let token_init = Arc::clone(&token_slot);
    let mut rt = App::new(AppSpec::new("ClosedFirst", (120.0, 80.0), || unreachable!(), |_, _| el()))
        .init(move || State { log: Vec::new(), token: token_init })
        .keep_running()
        .on_close(|s, _| s.log.push(format!("close:quitting={}", crate::quitting())))
        .on_quit(|s, _| s.log.push("quit".into()))
        .on_quit_cleanup(Duration::from_secs(2), |s, done, _| {
            s.log.push("cleanup".into());
            *s.token.lock().unwrap() = Some(done);
        })
        .headless_runtime((120.0, 80.0), Env::default());

    rt.frame(0.0);
    assert_eq!(rt.request_close(), CloseResponse::Close);
    assert!(rt.window_closed());
    assert!(!rt.quitted());

    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    token_slot.lock().unwrap().take().unwrap().finish();
    rt.frame(0.0);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert_eq!(rt.state.log, ["close:quitting=false", "quit", "cleanup"]);
}

#[test]
fn pre_frame_zero_quit_with_pending_cleanup_skips_on_ready() {
    let ready_calls = Arc::new(AtomicUsize::new(0));
    let ready_cb = Arc::clone(&ready_calls);
    let held = Arc::new(Mutex::new(None::<QuitCleanup>));
    let held_init = Arc::clone(&held);

    let mut rt = App::new(AppSpec::new("PreReady", (120.0, 80.0), || unreachable!(), |_, _| el()))
        .init(move || held_init)
        .on_ready(move |_| {
            ready_cb.fetch_add(1, SeqCst);
        })
        .on_quit_cleanup(Duration::from_secs(2), |slot, done, _| {
            *slot.lock().unwrap() = Some(done);
        })
        .headless_runtime_with_on_ready((120.0, 80.0), Env::default());

    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Waiting);
    rt.frame(0.5);
    assert_eq!(ready_calls.load(SeqCst), 0, "on_ready must not fire during pending quit cleanup");
    held.lock().unwrap().take().unwrap().finish();
    rt.frame(0.5);
    assert_eq!(rt.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert_eq!(ready_calls.load(SeqCst), 0);
}

#[test]
fn turn_scope_never_nests_across_quit_cleanup_and_close() {
    struct Scoped {
        depth: usize,
        max_depth: usize,
        trace: Rc<RefCell<Vec<&'static str>>>,
    }

    let trace = Rc::new(RefCell::new(Vec::new()));
    let trace_init = Rc::clone(&trace);
    let mut rt = App::new(AppSpec::new("Scoped", (120.0, 80.0), || unreachable!(), |_, _| el()))
        .init(move || Scoped { depth: 0, max_depth: 0, trace: trace_init })
        .turn_scope_with_key(
            |s, _| {
                s.depth += 1;
                s.max_depth = s.max_depth.max(s.depth);
            },
            |s, _| {
                s.depth -= 1;
            },
        )
        .on_visibility(|s, visible, _| {
            assert_eq!(s.depth, 1);
            if !visible {
                s.trace.borrow_mut().push("hidden");
            }
        })
        .on_quit(|s, _| {
            assert_eq!(s.depth, 1);
            s.trace.borrow_mut().push("quit");
        })
        .on_quit_cleanup(Duration::from_secs(1), |s, done, _| {
            assert_eq!(s.depth, 1);
            s.trace.borrow_mut().push("cleanup");
            done.finish();
        })
        .on_close(|s, _| {
            assert_eq!(s.depth, 1);
            s.trace.borrow_mut().push("close");
        })
        .headless_runtime((120.0, 80.0), Env::default());

    rt.frame(0.0);
    trace.borrow_mut().clear();
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.state.depth, 0);
    assert_eq!(rt.state.max_depth, 1);
    assert_eq!(*trace.borrow(), ["hidden", "quit", "cleanup", "close"]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn panic_recovery_and_unrecovered_unwind_in_on_quit_cleanup() {
    // 1. recover_panics(true) catches panic as PanicPhase::Update and drops token -> Completed.
    let mut rt_rec = App::new(AppSpec::new("Rec", (160.0, 100.0), || 0u32, |_, _| el()))
        .recover_panics(true)
        .on_quit_cleanup(Duration::from_secs(2), |count, _done, _| {
            *count += 1;
            panic!("boom in on_quit_cleanup");
        })
        .headless_runtime((160.0, 100.0), Env::default());
    rt_rec.frame(0.0);
    assert_eq!(rt_rec.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt_rec.state, 1);
    assert_eq!(rt_rec.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert!(rt_rec.window_closed());
    let report = rt_rec.panic_report().expect("panic caught");
    assert_eq!(report.phase(), PanicPhase::Update);
    assert!(report.message().contains("boom in on_quit_cleanup"));

    // 2. Without recover_panics, unwind drops token, hook is not retried, next frame settles.
    let mut rt_raw = App::new(AppSpec::new("Raw", (160.0, 100.0), || 0u32, |_, _| el()))
        .on_quit_cleanup(Duration::from_secs(2), |count, _done, _| {
            *count += 1;
            panic!("raw boom in on_quit_cleanup");
        })
        .headless_runtime((160.0, 100.0), Env::default());
    rt_raw.frame(0.0);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt_raw.request_quit(QuitReason::User)
    }));
    assert!(caught.is_err());
    assert_eq!(rt_raw.state, 1);
    assert_eq!(rt_raw.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt_raw.state, 1, "cleanup hook must not retry after unwind");
    rt_raw.frame(0.0);
    assert_eq!(rt_raw.quit_cleanup_status(), QuitCleanupStatus::Completed);
    assert!(rt_raw.window_closed());
}

#[test]
fn standalone_runtime_and_app_without_cleanup_report_idle() {
    let mut standalone = Runtime::new((), |_, _| el(), (100.0, 60.0), Env::default());
    assert_eq!(standalone.quit_cleanup_status(), QuitCleanupStatus::Idle);
    assert_eq!(standalone.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(standalone.quit_cleanup_status(), QuitCleanupStatus::Idle);

    let mut plain = App::new(AppSpec::new("Plain", (100.0, 60.0), || (), |_, _| el()))
        .headless_runtime((100.0, 60.0), Env::default());
    plain.frame(0.0);
    assert_eq!(plain.quit_cleanup_status(), QuitCleanupStatus::Idle);
    assert_eq!(plain.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(plain.quit_cleanup_status(), QuitCleanupStatus::Idle);
}
#[test]
fn headless_runtime_quit_key_dispatches_and_respects_boundaries() {
    let mut standalone = Runtime::new((), |_, _| el(), (120.0, 80.0), Env::default());
    assert_eq!(
        standalone.quit_key(QuitKeyEvent::Pressed),
        QuitKeyResponse::PassThrough
    );

    let mut plain = App::new(AppSpec::new("Plain", (120.0, 80.0), || (), |_, _| el()))
        .headless_runtime((120.0, 80.0), Env::default());
    assert_eq!(
        plain.quit_key(QuitKeyEvent::Pressed),
        QuitKeyResponse::PassThrough
    );

    #[derive(Default)]
    struct HoldState {
        hold_enabled: bool,
        events: Vec<QuitKeyEvent>,
    }

    let mut app = App::new(AppSpec::new(
        "HoldQuit",
        (160.0, 100.0),
        || HoldState {
            hold_enabled: true,
            events: Vec::new(),
        },
        |_, _| el(),
    ))
    .on_quit_key(|s, ev, tx| {
        s.events.push(ev);
        if ev == QuitKeyEvent::Pressed && s.hold_enabled {
            tx.wake_at(tx.clock() + 0.5);
            QuitKeyResponse::Consume
        } else {
            QuitKeyResponse::PassThrough
        }
    });
    let _peer = app.shared_window(SharedWindowSpec::new(
        "peer",
        "Peer",
        (100.0, 60.0),
        |_: &HoldState, _| el(),
    ));
    let mut rt = app.headless_runtime((160.0, 100.0), Env::default());
    rt.frame(0.0);
    rt.frame(0.25);

    assert_eq!(rt.quit_key(QuitKeyEvent::Pressed), QuitKeyResponse::Consume);
    let due = rt.wake_deadline().expect("wake scheduled from on_quit_key");
    assert!((due - 0.75).abs() < 1e-9);
    assert_eq!(
        rt.quit_key(QuitKeyEvent::Released),
        QuitKeyResponse::PassThrough
    );
    assert_eq!(
        rt.quit_key(QuitKeyEvent::Cancelled),
        QuitKeyResponse::PassThrough
    );

    // Runtime toggle off passes through immediately.
    rt.state.hold_enabled = false;
    assert_eq!(
        rt.quit_key(QuitKeyEvent::Pressed),
        QuitKeyResponse::PassThrough
    );
    assert_eq!(
        rt.state.events,
        vec![
            QuitKeyEvent::Pressed,
            QuitKeyEvent::Released,
            QuitKeyEvent::Cancelled,
            QuitKeyEvent::Pressed,
        ]
    );

    // Lent secondary windows and already-quitted runtimes return PassThrough without invoking hook.
    rt.state.hold_enabled = true;
    assert_eq!(
        rt.with_window("peer", |w| w.quit_key(QuitKeyEvent::Pressed)),
        Some(QuitKeyResponse::PassThrough)
    );
    assert_eq!(rt.state.events.len(), 4);

    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(
        rt.quit_key(QuitKeyEvent::Pressed),
        QuitKeyResponse::PassThrough
    );
    assert_eq!(rt.state.events.len(), 4);
}

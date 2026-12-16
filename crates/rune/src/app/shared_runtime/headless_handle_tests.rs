//! Tests for [`crate::AppHandle`] delivery (`update`, `update_if`, `update_urgent`, `wake`,
//! `open_shared_window`) and [`crate::AppSpec::setup`] waker wiring on [`crate::App::headless_runtime`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use crate::{
    App, AppSpec, ClockChangeKind, CloseResponse, Cx, El, Env, FontSmoothing, NetworkKind,
    NetworkStatus, PanicPhase, QuitReason, QuitResponse, Runtime, SharedWindowSpec, Tx, Waker, col,
    el,
};

#[test]
fn handle_update_drains_on_frame_in_order_and_updates_view() {
    #[derive(Default)]
    struct State {
        items: Vec<String>,
        keys: Vec<Option<String>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(800.0, 600.0)
            .child(el().key(format!("items-{}", s.items.len())).size(100.0, 40.0))
    }

    let app = App::new(AppSpec::new("Main", (800.0, 600.0), State::default, view));
    let handle = app.handle();
    // Pre-headless_runtime update stays queued until the first frame.
    handle.update(|s, tx| {
        s.items.push("before-rt".into());
        s.keys.push(tx.window_key().map(str::to_owned));
    });

    let mut rt = app.headless_runtime((800.0, 600.0), Env::default());
    assert!(rt.state.items.is_empty(), "pre-startup update drains on first frame, not before");

    handle.update(|s, tx| {
        s.items.push("from worker".into());
        s.keys.push(tx.window_key().map(str::to_owned));
    });
    // Nested update queued while draining waits for the next frame (never loops in one turn).
    let nested = handle.clone();
    handle.update(move |s, _| {
        s.items.push("outer".into());
        nested.update(|s, _| s.items.push("nested".into()));
    });

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.items, ["before-rt", "from worker", "outer"]);
    assert_eq!(rt.state.keys, [Some("main".into()), Some("main".into())]);
    assert!(rt.find("items-3").is_some(), "view commits drained updates in the same frame");
    assert!(rt.headless_handle_woken(), "nested update arms wake flag for next frame");

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.items, ["before-rt", "from worker", "outer", "nested"]);
    assert!(rt.find("items-4").is_some());
    assert!(!rt.headless_handle_woken());
}

#[test]
fn handle_update_if_false_skips_commit_and_peer_sync_while_applying_tx() {
    #[derive(Default)]
    struct State {
        count: usize,
        noop_runs: usize,
    }

    fn main_view(s: &State, _: &mut Cx<State>) -> El {
        el().key(format!("main-{}", s.count)).size(200.0, 120.0)
    }

    fn peer_view(s: &State, _: &mut Cx<State>) -> El {
        el().key(format!("peer-{}", s.count)).size(160.0, 90.0)
    }

    let mut app = App::new(AppSpec::new("Main", (200.0, 120.0), State::default, main_view));
    let _peer = app.shared_window(SharedWindowSpec::new("peer", "Peer", (160.0, 90.0), peer_view));
    let handle = app.handle();
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());

    rt.frame(0.0);
    let peer_commits_0 = rt
        .with_window("peer", |w| {
            w.frame(0.0);
            w.stats.commits
        })
        .unwrap();
    let main_commits_0 = rt.stats.commits;

    // Returning false does not re-run primary or peer views, while Tx side effects still apply.
    handle.update_if(|s, tx| {
        s.noop_runs += 1;
        tx.wake_after(Duration::from_millis(250));
        tx.open_shared_window(SharedWindowSpec::new("tx-opened", "Tx", (100.0, 60.0), peer_view));
        false
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.noop_runs, 1);
    assert_eq!(rt.stats.commits, main_commits_0, "update_if(false) must not rebuild primary view");
    assert!(rt.wake_deadline().is_some(), "update_if(false) still schedules tx.wake_after");
    assert_eq!(rt.shared_window_keys(), ["peer", "tx-opened"]);
    let peer_commits_1 = rt
        .with_window("peer", |w| {
            w.frame(1.0 / 60.0);
            w.stats.commits
        })
        .unwrap();
    assert_eq!(peer_commits_1, peer_commits_0, "update_if(false) must not dirty peer window");

    // Mixed batch [false, true, false] commits once on primary and syncs peer.
    handle.update_if(|s, _| {
        s.noop_runs += 1;
        false
    });
    handle.update_if(|s, _| {
        s.count = 7;
        true
    });
    handle.update_if(|s, _| {
        s.noop_runs += 1;
        false
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.noop_runs, 3);
    assert_eq!(rt.stats.commits, main_commits_0 + 1);
    assert!(rt.find("main-7").is_some());
    let (peer_commits_2, peer_saw_7) = rt
        .with_window("peer", |w| {
            w.frame(1.0 / 60.0);
            (w.stats.commits, w.find("peer-7").is_some())
        })
        .unwrap();
    assert_eq!(peer_commits_2, peer_commits_0 + 1);
    assert!(peer_saw_7);

    // tx.local_only() commits primary without dirtying peer.
    handle.update(|s, tx| {
        s.count = 8;
        tx.local_only();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, main_commits_0 + 2);
    assert!(rt.find("main-8").is_some());
    let peer_commits_3 = rt
        .with_window("peer", |w| {
            w.frame(1.0 / 60.0);
            w.stats.commits
        })
        .unwrap();
    assert_eq!(peer_commits_3, peer_commits_2, "local_only update must not dirty peer");

    // update_urgent commits state and syncs peer.
    handle.update_urgent(|s, _| s.count = 9);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("main-9").is_some());
    assert_eq!(
        rt.with_window("peer", |w| {
            w.frame(1.0 / 60.0);
            w.find("peer-9").is_some()
        }),
        Some(true)
    );
}

#[test]
fn handle_open_shared_window_hosts_secondary_and_matches_tx_semantics() {
    #[derive(Default)]
    struct State {
        value: usize,
        closes: Vec<Option<String>>,
        update_keys: Vec<Option<String>>,
    }

    fn main_view(s: &State, _: &mut Cx<State>) -> El {
        el().key(format!("main-{}", s.value)).size(300.0, 200.0)
    }

    fn insp_view(s: &State, cx: &mut Cx<State>) -> El {
        let key = cx.window_key().unwrap_or("none");
        el().key(format!("{key}-{}", s.value)).size(160.0, 100.0)
    }

    let app = App::new(AppSpec::new("Main", (300.0, 200.0), State::default, main_view))
        .srgb_blend(false)
        .font_smoothing(FontSmoothing::Off)
        .wheel_glide(false);
    let handle = app.handle();

    // Startup open via AppHandle materializes immediately on headless_runtime,
    // including pre-queued WindowHandle geometry.
    let early = handle.open_shared_window(SharedWindowSpec::new(
        "early",
        "Early",
        (160.0, 100.0),
        insp_view,
    ));
    early.set_position((320, 48));

    let mut rt = app.headless_runtime((300.0, 200.0), Env::new(true, 2.0));
    assert_eq!(rt.shared_window_keys(), ["early"]);
    let early_ok = rt.with_window("early", |w| {
        assert_eq!(w.window_key(), Some("early"));
        assert_eq!(w.viewport, (160.0, 100.0));
        assert_eq!(w.env.scale, 2.0);
        assert!(!w.srgb_blend(), "inherits App::srgb_blend(false)");
        assert_eq!(w.font_smoothing(), FontSmoothing::Off);
        assert!(!w.wheel_glide(), "inherits App::wheel_glide(false)");
        assert_eq!(w.core().window_pixels_for_test(), Some((320, 48)));
        w.frame(0.0);
        w.find("early-0").is_some()
    });
    assert_eq!(early_ok, Some(true));

    // Invalid and duplicate keys are ignored; AppHandle open takes precedence over duplicate Tx open.
    let _empty = handle.open_shared_window(SharedWindowSpec::new("", "Empty", (80.0, 60.0), insp_view));
    let _dup_main = handle.open_shared_window(SharedWindowSpec::new("main", "Dup", (80.0, 60.0), insp_view));
    let _dup_early = handle.open_shared_window(SharedWindowSpec::new("early", "Dup", (80.0, 60.0), insp_view));
    let dyn_win = handle.open_shared_window(
        SharedWindowSpec::new("inspector", "From Handle", (220.0, 140.0), insp_view)
            .srgb_blend(true)
            .on_close(|s, tx| s.closes.push(tx.window_key().map(str::to_owned))),
    );
    let _dup_dyn = handle.open_shared_window(SharedWindowSpec::new(
        "inspector",
        "Dup Handle",
        (90.0, 90.0),
        insp_view,
    ));
    rt.update(|_, tx| {
        tx.open_shared_window(SharedWindowSpec::new("inspector", "From Tx", (90.0, 90.0), insp_view));
    });
    assert_eq!(rt.shared_window_keys(), ["early", "inspector"]);
    let insp_props = rt.with_window("inspector", |w| (w.viewport, w.srgb_blend()));
    assert_eq!(insp_props, Some(((220.0, 140.0), true)));

    // Pre-queued hide on a newly opened handle hides it immediately on frame; show brings it back.
    let hidden_win = handle.open_shared_window(SharedWindowSpec::new(
        "hidden",
        "Hidden",
        (100.0, 80.0),
        insp_view,
    ));
    hidden_win.hide();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.shared_window_keys(), ["early", "inspector"]);
    hidden_win.show();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.shared_window_keys(), ["early", "inspector", "hidden"]);

    // handle.update from inside with_window waits for primary's frame and runs with key "main".
    let from_secondary = handle.clone();
    rt.with_window("inspector", |w| {
        from_secondary.update(|s, tx| {
            s.value = 42;
            s.update_keys.push(tx.window_key().map(str::to_owned));
        });
        w.frame(1.0 / 60.0);
        assert_eq!(w.state.value, 0, "secondary frame must not drain primary AppHandle updates");
    })
    .unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.value, 42);
    assert_eq!(rt.state.update_keys, [Some("main".into())]);
    assert_eq!(
        rt.with_window("inspector", |w| {
            w.frame(1.0 / 60.0);
            w.find("inspector-42").is_some()
        }),
        Some(true)
    );

    // Closing via WindowHandle runs on_close, drops non-keep_running window, and allows reopen.
    dyn_win.close();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.closes, [Some("inspector".into())]);
    assert_eq!(rt.shared_window_keys(), ["early", "hidden"]);

    let _reopened = handle.open_shared_window(SharedWindowSpec::new(
        "inspector",
        "Reopened",
        (180.0, 110.0),
        insp_view,
    ));
    // Direct with_window materializes handle-opened windows without requiring an extra frame.
    let reopened_size = rt.with_window("inspector", |w| w.viewport);
    assert_eq!(reopened_size, Some((180.0, 110.0)));

    // Dropping the runtime closes the shared-window queue so late opens drop immediately.
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    drop(rt);
    let dropped = Arc::new(AtomicBool::new(false));
    let flag = DropFlag(Arc::clone(&dropped));
    let _late = handle.open_shared_window(
        SharedWindowSpec::new("late", "Late", (100.0, 80.0), insp_view)
            .on_created(move |_| drop(flag)),
    );
    assert!(dropped.load(Ordering::Acquire), "late open_shared_window must drop spec after Runtime drops");
}

#[test]
fn handle_update_respects_turn_scope_and_panic_recovery() {
    #[derive(Default)]
    struct State {
        depth: usize,
        max_depth: usize,
        events: Vec<String>,
    }

    fn enter(s: &mut State, key: Option<&str>) {
        s.depth += 1;
        s.max_depth = s.max_depth.max(s.depth);
        s.events.push(format!("enter:{}", key.unwrap_or("none")));
    }

    fn leave(s: &mut State, key: Option<&str>) {
        assert_eq!(s.depth, 1, "turn scope must never nest");
        s.depth -= 1;
        s.events.push(format!("leave:{}", key.unwrap_or("none")));
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().key("root").size(100.0, 60.0)
    }

    let app = App::new(AppSpec::new("Scoped", (100.0, 60.0), State::default, view))
        .turn_scope_with_key(enter, leave)
        .recover_panics(true);
    let handle = app.handle();
    let mut rt = app.headless_runtime((100.0, 60.0), Env::default());
    rt.frame(0.0);
    rt.state.events.clear();

    handle.update(|s, _| {
        assert_eq!(s.depth, 1);
        s.events.push("update-1".into());
    });
    handle.update(|_, _| panic!("worker update boom"));
    handle.update(|s, _| {
        assert_eq!(s.depth, 1);
        s.events.push("update-3".into());
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.depth, 0);
    assert_eq!(rt.state.max_depth, 1);
    assert_eq!(
        rt.state.events,
        [
            "enter:main", "update-1", "leave:main",
            "enter:main", "leave:main",
            "enter:main", "update-3", "leave:main",
            "enter:main", "leave:main",
        ]
    );
    let report = rt.panic_report().expect("panic recovery catches handle.update panic");
    assert_eq!(report.phase(), PanicPhase::Update);
    assert_eq!(report.message(), "worker update boom");

    // Without panic recovery, unwinding does not poison the update queue for later frames.
    let plain = App::new(AppSpec::new("Plain", (100.0, 60.0), State::default, view));
    let plain_handle = plain.handle();
    let mut plain_rt = plain.headless_runtime((100.0, 60.0), Env::default());
    plain_rt.frame(0.0);
    plain_handle.update(|_, _| panic!("unrecovered boom"));
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        plain_rt.frame(1.0 / 60.0);
    }));
    assert!(caught.is_err());
    plain_handle.update(|s, _| s.events.push("recovered-after-unwind".into()));
    plain_rt.frame(1.0 / 60.0);
    assert_eq!(plain_rt.state.events, ["recovered-after-unwind"]);
}

#[test]
fn setup_waker_and_handle_are_thread_safe_and_cancel_cached_timer_frame() {
    #[derive(Default)]
    struct State {
        waker: Option<Waker>,
        polls: usize,
        change_next_poll: bool,
        worker_hits: usize,
    }

    fn setup(s: &mut State, waker: Waker) {
        waker();
        s.waker = Some(waker);
    }

    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        s.polls += 1;
        tx.wake_after(Duration::from_secs(5));
        std::mem::replace(&mut s.change_next_poll, false)
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().key(format!("w-{}", s.worker_hits)).size(200.0, 100.0)
    }

    let mut spec = AppSpec::new("Workers", (200.0, 100.0), State::default, view);
    spec.setup = Some(setup);
    spec.poll = Some(poll);
    let app = App::new(spec);
    let handle = app.handle();
    let mut rt = app.headless_runtime((200.0, 100.0), Env::default());
    assert!(rt.headless_handle_woken(), "setup's synchronous waker() marks wake pending");

    // Install deterministic manual clock so resting_wake enters TimerWake::Asked.
    rt.wall_start = Some(crate::time::now());
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.frame(0.0);
    assert!(!rt.headless_handle_woken(), "frame clears wake flag");
    rt.frame(crate::frame::clock::RESUME_STEP);
    assert!(!rt.animating);

    // Baseline: resting_wake poll that changes state caches its poll so frame does not double-poll.
    rt.state.change_next_poll = true;
    let due = rt.core().wake_deadlines_for_test().last().copied().unwrap();
    rt.frame.test_clock_mut().unwrap().seek(due + 1e-4);
    assert_eq!(rt.resting_wake(), Some(true));
    rt.resting_wake_frame(true);
    let polls_after_rest_wake = rt.state.polls;
    rt.frame(crate::frame::clock::RESUME_STEP);
    assert_eq!(rt.state.polls, polls_after_rest_wake, "without wake, frame consumes cached timer poll");

    // With setup's waker fired from a background thread before frame, cached timer poll is cancelled.
    let waker = rt.state.waker.clone().expect("setup received waker");
    rt.state.change_next_poll = true;
    let due = rt.core().wake_deadlines_for_test().last().copied().unwrap();
    rt.frame.test_clock_mut().unwrap().seek(due + 1e-4);
    assert_eq!(rt.resting_wake(), Some(true));
    rt.resting_wake_frame(true);
    let polls_before_waker_frame = rt.state.polls;

    let bg_waker = Arc::clone(&waker);
    std::thread::spawn(move || bg_waker()).join().unwrap();
    assert!(rt.headless_handle_woken());
    rt.frame(crate::frame::clock::RESUME_STEP);
    assert_eq!(
        rt.state.polls,
        polls_before_waker_frame + 1,
        "setup waker must cancel cached timer frame so poll runs for background work"
    );
    assert!(!rt.headless_handle_woken());

    // Concurrent updates, wakes, and shared window opens from multiple worker threads.
    let done = Arc::new(AtomicUsize::new(0));
    let mut threads = Vec::new();
    for i in 0..4 {
        let h = handle.clone();
        let w = Arc::clone(&waker);
        let d = Arc::clone(&done);
        threads.push(std::thread::spawn(move || {
            for _ in 0..10 {
                h.update(|s, _| s.worker_hits += 1);
            }
            let _win = h.open_shared_window(SharedWindowSpec::new(
                format!("bg-{i}"),
                format!("BG {i}"),
                (100.0, 60.0),
                view,
            ));
            w();
            h.wake();
            d.fetch_add(1, Ordering::Release);
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(done.load(Ordering::Acquire), 4);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.worker_hits, 40);
    assert!(rt.find("w-40").is_some());
    let mut keys: Vec<&str> = rt.shared_window_keys();
    keys.sort_unstable();
    assert_eq!(keys, ["bg-0", "bg-1", "bg-2", "bg-3"]);

    // Firing setup's waker and AppHandle after Runtime drops stays safe.
    drop(rt);
    waker();
    handle.wake();
    handle.update(|s, _| s.worker_hits += 1);
}

#[test]
fn standalone_runtime_and_el_tx_sizes_stay_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    let mut rt = Runtime::new((), |_, _| el().size(40.0, 40.0), (40.0, 40.0), Env::default());
    assert!(!rt.headless_handle_woken());
    assert!(rt.shared_window_keys().is_empty());
    rt.frame(0.0);
    assert!(!rt.headless_handle_woken());
}

#[test]
fn rejected_shared_window_opens_close_handles_with_exact_failures() {
    #[derive(Default)]
    struct State;

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().size(120.0, 80.0)
    }

    fn wrong_view(_: &u32, _: &mut Cx<u32>) -> El {
        el().size(120.0, 80.0)
    }

    let app = App::new(AppSpec::new("Main", (200.0, 100.0), State::default, view));
    let handle = app.handle();
    let mut rt = app.headless_runtime((200.0, 100.0), Env::default());
    rt.frame(0.0);

    // 1. Empty keys fail via both AppHandle and Tx.
    let empty_handle = handle.open_shared_window(SharedWindowSpec::new("", "Empty", (120.0, 80.0), view));
    let mut empty_tx = None;
    rt.update(|_, tx| {
        empty_tx = Some(tx.open_shared_window(SharedWindowSpec::new("", "Empty Tx", (120.0, 80.0), view)));
    });
    let empty_tx = empty_tx.unwrap();
    assert!(empty_handle.is_closed());
    assert_eq!(empty_handle.failure().as_deref(), Some("empty window key"));
    assert!(empty_tx.is_closed());
    assert_eq!(empty_tx.failure().as_deref(), Some("empty window key"));

    // 2. Primary-key collision while primary window is open.
    let dup_primary = handle.open_shared_window(SharedWindowSpec::new("main", "Dup Main", (120.0, 80.0), view));
    rt.frame(1.0 / 60.0);
    assert!(dup_primary.is_closed());
    assert_eq!(dup_primary.failure().as_deref(), Some("a window keyed \"main\" is already open"));

    // 3. Open secondary collision via both AppHandle and Tx.
    let inspector = handle.open_shared_window(SharedWindowSpec::new("inspector", "Inspector", (120.0, 80.0), view));
    rt.frame(1.0 / 60.0);
    assert!(!inspector.is_closed());
    assert_eq!(inspector.failure(), None);

    let dup_sec_handle =
        handle.open_shared_window(SharedWindowSpec::new("inspector", "Dup Inspector", (120.0, 80.0), view));
    let mut dup_sec_tx = None;
    rt.update(|_, tx| {
        dup_sec_tx = Some(tx.open_shared_window(SharedWindowSpec::new(
            "inspector",
            "Dup Inspector Tx",
            (120.0, 80.0),
            view,
        )));
    });
    let dup_sec_tx = dup_sec_tx.unwrap();
    assert!(dup_sec_handle.is_closed());
    assert_eq!(
        dup_sec_handle.failure().as_deref(),
        Some("a window keyed \"inspector\" is already open"),
    );
    assert!(dup_sec_tx.is_closed());
    assert_eq!(
        dup_sec_tx.failure().as_deref(),
        Some("a window keyed \"inspector\" is already open"),
    );
    assert!(!inspector.is_closed());

    // 4. Hidden keep_running window still owns its key and rejects duplicate opens.
    let palette = handle.open_shared_window(
        SharedWindowSpec::new("palette", "Palette", (120.0, 80.0), view).keep_running(),
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.request_close_window("palette"));
    assert!(!palette.is_closed());
    let dup_hidden =
        handle.open_shared_window(SharedWindowSpec::new("palette", "Dup Palette", (120.0, 80.0), view));
    rt.frame(1.0 / 60.0);
    assert!(dup_hidden.is_closed());
    assert_eq!(
        dup_hidden.failure().as_deref(),
        Some("a window keyed \"palette\" is already open"),
    );

    // 5. State type mismatch closes the returned handle with the expected state type name.
    let mut wrong_type = None;
    rt.update(|_, tx| {
        wrong_type = Some(tx.open_shared_window(SharedWindowSpec::<u32>::new(
            "wrong-type",
            "Wrong",
            (120.0, 80.0),
            wrong_view,
        )));
    });
    let wrong_type = wrong_type.unwrap();
    let expected_mismatch = format!(
        "Tx::open_shared_window state type mismatch (expected {})",
        std::any::type_name::<State>(),
    );
    assert!(wrong_type.is_closed());
    assert_eq!(wrong_type.failure().as_deref(), Some(expected_mismatch.as_str()));

    // 6. Post-close opens fail immediately with "parent window is closed" even while a visible
    // secondary window still exists (desktop shared secondaries use `keeps_loop: false`).
    assert_eq!(rt.shared_window_keys(), ["inspector"]);
    assert_eq!(rt.request_close(), CloseResponse::Close);
    let post_close_with_sec_handle = handle.open_shared_window(SharedWindowSpec::new(
        "after-close-with-sec-h",
        "After With Sec",
        (120.0, 80.0),
        view,
    ));
    assert!(post_close_with_sec_handle.is_closed());
    assert_eq!(
        post_close_with_sec_handle.failure().as_deref(),
        Some("parent window is closed"),
    );
    let mut post_close_sec_tx = None;
    rt.with_window("inspector", |w| {
        w.update(|_, tx| {
            post_close_sec_tx = Some(tx.open_shared_window(SharedWindowSpec::new(
                "after-close-sec-tx",
                "After Sec Tx",
                (120.0, 80.0),
                view,
            )));
        });
    });
    let post_close_sec_tx = post_close_sec_tx.unwrap();
    assert!(post_close_sec_tx.is_closed());
    assert_eq!(post_close_sec_tx.failure().as_deref(), Some("parent window is closed"));
    assert_eq!(rt.shared_window_keys(), ["inspector"]);

    // Closing the remaining secondary leaves no visible windows; AppHandle still fails
    // immediately without draining and Tx rejects on drain.
    assert!(rt.request_close_window("inspector"));
    let post_close_handle =
        handle.open_shared_window(SharedWindowSpec::new("after-close-h", "After", (120.0, 80.0), view));
    assert!(post_close_handle.is_closed());
    assert_eq!(post_close_handle.failure().as_deref(), Some("parent window is closed"));
    let mut post_close_tx = None;
    rt.update(|_, tx| {
        post_close_tx = Some(tx.open_shared_window(SharedWindowSpec::new(
            "after-close-tx",
            "After Tx",
            (120.0, 80.0),
            view,
        )));
    });
    let post_close_tx = post_close_tx.unwrap();
    assert!(post_close_tx.is_closed());
    assert_eq!(post_close_tx.failure().as_deref(), Some("parent window is closed"));
    assert!(rt.shared_window_keys().is_empty());

    // 7. Post-quit opens also fail immediately via AppHandle (without draining) and via Tx.
    let mut quit_app = App::new(AppSpec::new("Main", (200.0, 100.0), State::default, view));
    let _quit_sec = quit_app.shared_window(SharedWindowSpec::new("sec", "Sec", (120.0, 80.0), view));
    let quit_handle = quit_app.handle();
    let mut quit_rt = quit_app.headless_runtime((200.0, 100.0), Env::default());
    quit_rt.frame(0.0);
    assert_eq!(quit_rt.request_quit(QuitReason::User), QuitResponse::Quit);
    let post_quit_handle =
        quit_handle.open_shared_window(SharedWindowSpec::new("after-quit-h", "After Quit", (120.0, 80.0), view));
    assert!(post_quit_handle.is_closed());
    assert_eq!(post_quit_handle.failure().as_deref(), Some("parent window is closed"));
    let mut post_quit_tx = None;
    quit_rt.update(|_, tx| {
        post_quit_tx = Some(tx.open_shared_window(SharedWindowSpec::new(
            "after-quit-tx",
            "After Quit Tx",
            (120.0, 80.0),
            view,
        )));
    });
    let post_quit_tx = post_quit_tx.unwrap();
    assert!(post_quit_tx.is_closed());
    assert_eq!(post_quit_tx.failure().as_deref(), Some("parent window is closed"));
}

#[test]
fn network_status_clock_change_and_wall_time_broadcast_and_seed_shared_windows() {
    #[derive(Default)]
    struct State {
        net_events: Vec<(Option<String>, NetworkStatus)>,
        clock_events: Vec<(Option<String>, ClockChangeKind)>,
    }

    fn view(_: &State, cx: &mut Cx<State>) -> El {
        let net = cx.network_status();
        let clock_gen = cx.clock_generation();
        let ms = cx.unix_ms();
        el().key(format!("net-{}-gen-{clock_gen}-ms-{ms}", net.is_online()))
            .size(160.0, 80.0)
    }

    fn on_net(s: &mut State, status: NetworkStatus, tx: &mut Tx) {
        s.net_events.push((tx.window_key().map(str::to_owned), status));
    }

    fn on_clock(s: &mut State, kind: ClockChangeKind, tx: &mut Tx) {
        s.clock_events.push((tx.window_key().map(str::to_owned), kind));
    }

    let mut app = App::new(AppSpec::new("Main", (200.0, 100.0), State::default, view))
        .on_network_change(on_net)
        .on_clock_change(on_clock);
    let _sec = app.shared_window(
        SharedWindowSpec::new("sec", "Sec", (160.0, 80.0), view)
            .on_network_change(on_net)
            .on_clock_change(on_clock),
    );
    let handle = app.handle();
    let mut rt = app.headless_runtime((200.0, 100.0), Env::default());

    rt.frame(0.0);
    rt.with_window("sec", |w| {
        w.frame(0.0);
    });

    // Pin virtual wall clock across primary and existing secondary windows.
    let base = crate::time::UNIX_EPOCH + Duration::from_secs(1_768_435_200);
    rt.set_wall_time(base);
    assert_eq!(rt.wall_time(), base);
    assert_eq!(rt.with_window("sec", |w| w.wall_time()), Some(base));

    // Broadcast set_network_status to primary and existing secondary windows.
    assert!(rt.set_network_status(NetworkStatus::OFFLINE));
    assert!(!rt.set_network_status(NetworkStatus::OFFLINE));
    assert_eq!(rt.network_status(), NetworkStatus::OFFLINE);
    assert_eq!(rt.with_window("sec", |w| w.network_status()), Some(NetworkStatus::OFFLINE));
    assert_eq!(
        rt.state.net_events,
        [
            (Some("main".into()), NetworkStatus::OFFLINE),
            (Some("sec".into()), NetworkStatus::OFFLINE),
        ],
    );

    // Advance virtual wall clock and broadcast notify_clock_change.
    rt.advance_wall_time(Duration::from_secs(90));
    let expected_wall = base + Duration::from_secs(90);
    let expected_ms = 1_768_435_290_000_i64;
    assert_eq!(rt.wall_time(), expected_wall);
    assert_eq!(rt.with_window("sec", |w| w.wall_time()), Some(expected_wall));

    rt.notify_clock_change(ClockChangeKind::TimeZoneChanged);
    assert_eq!(rt.clock_generation(), 1);
    assert_eq!(rt.with_window("sec", |w| w.clock_generation()), Some(1));
    assert_eq!(
        rt.state.clock_events,
        [
            (Some("main".into()), ClockChangeKind::TimeZoneChanged),
            (Some("sec".into()), ClockChangeKind::TimeZoneChanged),
        ],
    );

    rt.frame(0.0);
    assert!(rt.find(&format!("net-false-gen-1-ms-{expected_ms}")).is_some());
    assert_eq!(
        rt.with_window("sec", |w| {
            w.frame(0.0);
            w.find(&format!("net-false-gen-1-ms-{expected_ms}")).is_some()
        }),
        Some(true),
    );

    // Newly opened secondary window inherits active network status and pinned virtual wall clock
    // without firing on_network_change for the initial seed.
    let late_handle = handle.open_shared_window(
        SharedWindowSpec::new("late", "Late", (160.0, 80.0), view)
            .on_network_change(on_net)
            .on_clock_change(on_clock),
    );
    assert_eq!(
        rt.with_window("late", |w| (w.network_status(), w.wall_time())),
        Some((NetworkStatus::OFFLINE, expected_wall)),
    );
    assert!(!late_handle.is_closed());
    assert_eq!(rt.state.net_events.len(), 2, "initial network seed must not fire on_network_change");
    assert_eq!(
        rt.with_window("late", |w| {
            w.frame(0.0);
            w.find(&format!("net-false-gen-0-ms-{expected_ms}")).is_some()
        }),
        Some(true),
    );

    // Subsequent network transition broadcasts to primary, existing, and newly opened windows.
    let wifi = NetworkStatus::online_with(NetworkKind::Wifi);
    assert!(rt.set_network_status(wifi));
    assert_eq!(
        rt.state.net_events,
        [
            (Some("main".into()), NetworkStatus::OFFLINE),
            (Some("sec".into()), NetworkStatus::OFFLINE),
            (Some("main".into()), wifi),
            (Some("sec".into()), wifi),
            (Some("late".into()), wifi),
        ],
    );

    // Closing primary skips primary hooks while syncing primary status and continuing broadcasts
    // to remaining secondary windows.
    assert_eq!(rt.request_close(), CloseResponse::Close);
    rt.state.net_events.clear();
    rt.state.clock_events.clear();
    assert!(rt.set_network_status(NetworkStatus::OFFLINE));
    assert_eq!(rt.network_status(), NetworkStatus::OFFLINE);
    assert_eq!(
        rt.state.net_events,
        [
            (Some("sec".into()), NetworkStatus::OFFLINE),
            (Some("late".into()), NetworkStatus::OFFLINE),
        ],
    );
    rt.notify_clock_change(ClockChangeKind::SystemClockAdjusted);
    assert_eq!(
        rt.state.clock_events,
        [
            (Some("sec".into()), ClockChangeKind::SystemClockAdjusted),
            (Some("late".into()), ClockChangeKind::SystemClockAdjusted),
        ],
    );
}

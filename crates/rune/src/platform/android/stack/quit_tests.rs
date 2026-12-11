//! Host-runnable tests for Android final Activity destruction quit lifecycle hooks
//! (`App::on_quit`, bounded `App::on_quit_cleanup`, scoped `quitting()` / `quit_reason()`,
//! hidden `keep_running` pages, active/detached/parked destroy paths, and config-change retention).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{ANDROID_QUIT_CLEANUP_MAX_WAIT, AndroidQuitCleanupOutcome};
use crate::platform::android::machine::{self, Effect, Event, State};
use crate::platform::android::stack::PageStack;
use crate::{App, AppSpec, QuitCleanup, QuitReason, WindowOptions, WindowSpec, el, open_window};

fn make_stack() -> PageStack {
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack
}

fn drive_shutdown(
    state: &mut State,
    stack: &mut PageStack,
    event: Event,
    cap: Duration,
) -> Option<AndroidQuitCleanupOutcome> {
    let mut outcome = None;
    for effect in machine::step(state, event) {
        match effect {
            Effect::AttachSurface { viewport, scale } | Effect::ResizeSurface { viewport, scale } => {
                stack.set_viewport(viewport, scale);
            }
            Effect::SetVisible(v) => stack.set_host_visible(v),
            Effect::SetActive(a) => stack.set_host_focused(a),
            Effect::Shutdown => {
                outcome = Some(stack.shutdown_with_cleanup_cap(cap));
            }
            _ => {}
        }
    }
    outcome
}

#[test]
fn active_destroy_runs_on_quit_cleanup_and_on_close_with_scoped_quitting_including_hidden_pages() {
    let _ = crate::windows::take_opened();
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let main_log = Arc::clone(&log);
    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), Arc::<Mutex<Vec<String>>>::default, |_, _| el()))
        .init(move || main_log)
        .on_quit(|l: &mut Arc<Mutex<Vec<String>>>, _| {
            l.lock().unwrap().push(format!(
                "main:quit(quitting={},reason={:?})",
                crate::quitting(),
                crate::quit_reason(),
            ));
        })
        .on_quit_cleanup(Duration::from_millis(200), |l: &mut Arc<Mutex<Vec<String>>>, cleanup, _| {
            l.lock().unwrap().push(format!(
                "main:cleanup_start(quitting={})",
                crate::quitting(),
            ));
            let worker_log = Arc::clone(l);
            std::thread::spawn(move || {
                worker_log.lock().unwrap().push("main:cleanup_done".into());
                cleanup.finish();
            });
        })
        .on_close(|l: &mut Arc<Mutex<Vec<String>>>, _| {
            l.lock().unwrap().push(format!(
                "main:close(quitting={})",
                crate::quitting(),
            ));
        });

    let hidden_log = Arc::clone(&log);
    let hidden_app = App::new(AppSpec::new("Hidden", (360.0, 800.0), Arc::<Mutex<Vec<String>>>::default, |_, _| el()))
        .init(move || hidden_log)
        .keep_running()
        .on_quit(|l: &mut Arc<Mutex<Vec<String>>>, _| {
            l.lock().unwrap().push("hidden:quit".into());
        })
        .on_quit_cleanup(Duration::from_millis(200), |l: &mut Arc<Mutex<Vec<String>>>, cleanup, _| {
            l.lock().unwrap().push("hidden:cleanup_sync".into());
            cleanup.finish();
        })
        .on_close(|l: &mut Arc<Mutex<Vec<String>>>, _| {
            l.lock().unwrap().push("hidden:close".into());
        });

    let mut stack = make_stack();
    let hidden_spec = WindowSpec::from_app("hidden", hidden_app)
        .options(WindowOptions { visible: false, ..Default::default() });
    stack.set_initial(vec![
        WindowSpec::from_app("main", main_app).into(),
        hidden_spec.into(),
    ]);

    let top_log = Arc::clone(&log);
    let _top_handle = open_window(
        WindowSpec::new("top", AppSpec::new("Top", (360.0, 800.0), Arc::<Mutex<Vec<String>>>::default, |_, _| el()))
            .state(top_log)
            .on_quit(|l: &mut Arc<Mutex<Vec<String>>>, _| {
                l.lock().unwrap().push("top:quit".into());
            })
            .on_close(|l: &mut Arc<Mutex<Vec<String>>>, _| {
                l.lock().unwrap().push(format!("top:close(quitting={})", crate::quitting()));
            }),
    );
    assert!(stack.pump());
    assert_eq!(stack.visible_keys(), ["main", "top"]);
    assert!(stack.has_live_key("hidden"));
    assert!(!crate::quitting());
    assert_eq!(crate::quit_reason(), None);

    let mut machine = State::default();
    drive_shutdown(&mut machine, &mut stack, Event::Started, Duration::from_millis(200));
    drive_shutdown(&mut machine, &mut stack, Event::Resumed, Duration::from_millis(200));
    drive_shutdown(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
        Duration::from_millis(200),
    );

    let outcome = drive_shutdown(&mut machine, &mut stack, Event::Destroy, Duration::from_millis(200));
    assert_eq!(outcome, Some(AndroidQuitCleanupOutcome::Completed));
    assert!(machine.destroyed);
    assert_eq!(stack.depth(), 0);
    assert!(!crate::quitting(), "scoped quitting() must clear after shutdown");
    assert_eq!(crate::quit_reason(), None, "scoped quit_reason() must clear after shutdown");

    let events = log.lock().unwrap().clone();
    assert_eq!(events.len(), 8, "unexpected lifecycle sequence: {events:?}");
    assert_eq!(
        &events[0..4],
        &[
            format!("main:quit(quitting=true,reason={:?})", Some(QuitReason::Unknown)),
            "hidden:quit".to_owned(),
            "top:quit".to_owned(),
            "main:cleanup_start(quitting=true)".to_owned(),
        ],
        "expected on_quit across all live pages before on_quit_cleanup starts: {events:?}",
    );
    let mut middle = events[4..6].to_vec();
    middle.sort();
    assert_eq!(
        middle,
        vec!["hidden:cleanup_sync".to_owned(), "main:cleanup_done".to_owned()],
        "both sync and async cleanup tokens must finish before on_close runs: {events:?}",
    );
    assert_eq!(
        &events[6..8],
        &["top:close(quitting=true)".to_owned(), "main:close(quitting=true)".to_owned()],
        "visible pages must close top-to-bottom with quitting() == true (hidden page must not run on_close): {events:?}",
    );

    // Second shutdown (e.g. Host::drop after take_bridge_for_shutdown) is a clean idempotent no-op.
    assert_eq!(stack.shutdown_with_cleanup_cap(Duration::from_millis(200)), AndroidQuitCleanupOutcome::NoHooks);
    assert_eq!(*log.lock().unwrap(), events);
}

#[test]
fn config_change_detach_and_reattach_skip_quit_hooks_while_detached_and_parked_destroys_run_them() {
    let _ = crate::windows::take_opened();

    // 1. Config-change detach + reattach preserves runtime without running quit/close hooks,
    //    then final Event::Destroy runs them once.
    {
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let l = Arc::clone(&log);
        let app = App::new(AppSpec::new("Main", (360.0, 800.0), Arc::<Mutex<Vec<&'static str>>>::default, |_, _| el()))
            .init(move || l)
            .on_quit(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("quit"))
            .on_quit_cleanup(Duration::from_millis(50), |l: &mut Arc<Mutex<Vec<&'static str>>>, c, _| {
                l.lock().unwrap().push("cleanup");
                c.finish();
            })
            .on_close(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("close"));

        let mut stack = make_stack();
        stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
        let mut machine = State::default();
        drive_shutdown(&mut machine, &mut stack, Event::Started, Duration::from_millis(100));
        drive_shutdown(&mut machine, &mut stack, Event::Resumed, Duration::from_millis(100));
        drive_shutdown(
            &mut machine,
            &mut stack,
            Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
            Duration::from_millis(100),
        );

        assert_eq!(drive_shutdown(&mut machine, &mut stack, Event::DetachForConfigChange, Duration::from_millis(100)), None);
        assert!(machine.detached && !machine.destroyed);
        assert!(log.lock().unwrap().is_empty(), "config-change detach must never run quit or close hooks");

        assert_eq!(drive_shutdown(&mut machine, &mut stack, Event::ReattachActivity, Duration::from_millis(100)), None);
        assert!(!machine.detached && !machine.destroyed);
        assert!(log.lock().unwrap().is_empty(), "reattach must never run quit or close hooks");

        assert_eq!(
            drive_shutdown(&mut machine, &mut stack, Event::Destroy, Duration::from_millis(100)),
            Some(AndroidQuitCleanupOutcome::Completed),
        );
        assert_eq!(*log.lock().unwrap(), ["quit", "cleanup", "close"]);
    }

    // 2. Detached Event::Destroy runs quit hooks.
    {
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let l = Arc::clone(&log);
        let app = App::new(AppSpec::new("Detached", (360.0, 800.0), Arc::<Mutex<Vec<&'static str>>>::default, |_, _| el()))
            .init(move || l)
            .on_quit(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("quit"))
            .on_close(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("close"));
        let mut stack = make_stack();
        stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
        let mut machine = State::default();
        drive_shutdown(&mut machine, &mut stack, Event::Started, Duration::from_millis(100));
        drive_shutdown(&mut machine, &mut stack, Event::DetachForConfigChange, Duration::from_millis(100));
        assert!(log.lock().unwrap().is_empty());

        assert_eq!(
            drive_shutdown(&mut machine, &mut stack, Event::Destroy, Duration::from_millis(100)),
            Some(AndroidQuitCleanupOutcome::NoHooks),
        );
        assert_eq!(*log.lock().unwrap(), ["quit", "close"]);
    }

    // 3. Parked Event::DestroyParked(token) ignores mismatched tokens and runs quit hooks on match.
    {
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let l = Arc::clone(&log);
        let app = App::new(AppSpec::new("Parked", (360.0, 800.0), Arc::<Mutex<Vec<&'static str>>>::default, |_, _| el()))
            .init(move || l)
            .on_quit(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("quit"))
            .on_quit_cleanup(Duration::from_millis(50), |l: &mut Arc<Mutex<Vec<&'static str>>>, c, _| {
                l.lock().unwrap().push("cleanup");
                c.finish();
            })
            .on_close(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("close"));
        let mut stack = make_stack();
        stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
        let mut machine = State::default();
        drive_shutdown(&mut machine, &mut stack, Event::Started, Duration::from_millis(100));
        drive_shutdown(&mut machine, &mut stack, Event::DetachForConfigChange, Duration::from_millis(100));
        let token = machine.retain_token;
        assert_ne!(token, 0);

        assert_eq!(drive_shutdown(&mut machine, &mut stack, Event::DestroyParked(0), Duration::from_millis(100)), None);
        assert_eq!(drive_shutdown(&mut machine, &mut stack, Event::DestroyParked(token.wrapping_add(1)), Duration::from_millis(100)), None);
        assert!(log.lock().unwrap().is_empty(), "mismatched parked token must not run quit hooks");

        assert_eq!(
            drive_shutdown(&mut machine, &mut stack, Event::DestroyParked(token), Duration::from_millis(100)),
            Some(AndroidQuitCleanupOutcome::Completed),
        );
        assert_eq!(*log.lock().unwrap(), ["quit", "cleanup", "close"]);
    }
}

#[test]
fn quit_cleanup_wait_is_bounded_by_anr_safe_ceiling_and_closes_barrier_for_late_tokens() {
    assert!(
        ANDROID_QUIT_CLEANUP_MAX_WAIT <= Duration::from_secs(2),
        "Android onDestroy cleanup wait ceiling must stay well below Android's ANR threshold",
    );

    #[derive(Default)]
    struct SlowState {
        held: Arc<Mutex<Option<QuitCleanup>>>,
        closed: Arc<AtomicBool>,
    }

    let held: Arc<Mutex<Option<QuitCleanup>>> = Arc::new(Mutex::new(None));
    let closed = Arc::new(AtomicBool::new(false));

    let h = Arc::clone(&held);
    let c = Arc::clone(&closed);
    let app = App::new(AppSpec::new("Slow", (360.0, 800.0), SlowState::default, |_, _| el()))
        .init(move || SlowState { held: h, closed: c })
        .on_quit_cleanup(Duration::from_secs(30), |s: &mut SlowState, cleanup, _| {
            *s.held.lock().unwrap() = Some(cleanup);
        })
        .on_close(|s: &mut SlowState, _| {
            s.closed.store(true, Ordering::Release);
        });

    let mut stack = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    let cap = Duration::from_millis(25);
    let started = Instant::now();
    let outcome = stack.shutdown_with_cleanup_cap(cap);
    let elapsed = started.elapsed();

    assert_eq!(outcome, AndroidQuitCleanupOutcome::TimedOut);
    assert!(elapsed < Duration::from_secs(1), "30s desktop timeout must be capped by ANR ceiling, elapsed={elapsed:?}");
    assert!(closed.load(Ordering::Acquire), "on_close must still run after cleanup timeout");

    // Late completion after barrier close is a safe no-op.
    if let Some(late) = held.lock().unwrap().take() {
        late.finish();
    }

    // Zero timeout with held token skips waiting immediately and still closes the barrier.
    let held_zero: Arc<Mutex<Option<QuitCleanup>>> = Arc::new(Mutex::new(None));
    let hz = Arc::clone(&held_zero);
    let zero_app = App::new(AppSpec::new(
        "Zero",
        (360.0, 800.0),
        Arc::<Mutex<Option<QuitCleanup>>>::default,
        |_, _| el(),
    ))
    .init(move || hz)
    .on_quit_cleanup(Duration::ZERO, |s: &mut Arc<Mutex<Option<QuitCleanup>>>, cleanup, _| {
        *s.lock().unwrap() = Some(cleanup);
    });
    let mut stack_zero = make_stack();
    stack_zero.set_initial(vec![WindowSpec::from_app("main", zero_app).into()]);
    assert_eq!(
        stack_zero.shutdown_with_cleanup_cap(Duration::from_secs(2)),
        AndroidQuitCleanupOutcome::TimedOut,
    );
    drop(held_zero.lock().unwrap().take());
}
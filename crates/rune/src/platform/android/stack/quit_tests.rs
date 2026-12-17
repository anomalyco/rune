//! Host-runnable tests for Android final Activity destruction quit lifecycle hooks
//! (synchronous `App::on_quit`, scoped `quitting()` / `quit_reason()`, hidden `keep_running`
//! pages, skipping blocking `App::on_quit_cleanup`, active/detached/parked destroy paths, and
//! configuration-change retention).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::platform::android::machine::{self, Effect, Event, State};
use crate::platform::android::stack::PageStack;
use crate::{App, AppSpec, QuitReason, WindowOptions, WindowSpec, el, open_window};

fn make_stack() -> PageStack {
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack
}

fn drive_shutdown(state: &mut State, stack: &mut PageStack, event: Event) -> bool {
    let mut shut_down = false;
    for effect in machine::step(state, event) {
        match effect {
            Effect::AttachSurface { viewport, scale } | Effect::ResizeSurface { viewport, scale } => {
                stack.set_viewport(viewport, scale);
            }
            Effect::SetVisible(v) => stack.set_host_visible(v),
            Effect::SetActive(a) => stack.set_host_focused(a),
            Effect::Shutdown => {
                stack.shutdown();
                shut_down = true;
            }
            _ => {}
        }
    }
    shut_down
}

#[test]
fn active_destroy_runs_sync_on_quit_and_visible_on_close_skipping_blocking_cleanup() {
    let _ = crate::windows::take_opened();
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let cleanup_calls = Arc::new(AtomicUsize::new(0));

    #[derive(Default)]
    struct MainState {
        log: Arc<Mutex<Vec<String>>>,
        cleanup_calls: Arc<AtomicUsize>,
    }

    let main_log = Arc::clone(&log);
    let main_cleanup = Arc::clone(&cleanup_calls);
    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), MainState::default, |_, _| el()))
        .init(move || MainState { log: main_log, cleanup_calls: main_cleanup })
        .on_quit(|s: &mut MainState, _| {
            s.log.lock().unwrap().push(format!(
                "main:quit(quitting={},reason={:?})",
                crate::quitting(),
                crate::quit_reason(),
            ));
        })
        .on_quit_cleanup(Duration::from_secs(30), |s: &mut MainState, _cleanup, _| {
            s.cleanup_calls.fetch_add(1, Ordering::SeqCst);
            s.log.lock().unwrap().push("main:cleanup".into());
        })
        .on_close(|s: &mut MainState, _| {
            s.log.lock().unwrap().push(format!(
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
        .on_close(|l: &mut Arc<Mutex<Vec<String>>>, _| {
            l.lock().unwrap().push("hidden:close".into());
        });

    let mut stack = make_stack();
    let hidden_spec = WindowSpec::from_app("hidden", hidden_app)
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o });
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
    drive_shutdown(&mut machine, &mut stack, Event::Started);
    drive_shutdown(&mut machine, &mut stack, Event::Resumed);
    drive_shutdown(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
    );

    assert!(drive_shutdown(&mut machine, &mut stack, Event::Destroy));
    assert!(machine.destroyed);
    assert_eq!(stack.depth(), 0);
    assert_eq!(
        cleanup_calls.load(Ordering::Acquire),
        0,
        "Android onDestroy must skip async on_quit_cleanup so it never blocks the UI thread",
    );
    assert!(!crate::quitting(), "scoped quitting() must clear after shutdown");
    assert_eq!(crate::quit_reason(), None, "scoped quit_reason() must clear after shutdown");

    let events = log.lock().unwrap().clone();
    assert_eq!(
        events,
        vec![
            format!("main:quit(quitting=true,reason={:?})", Some(QuitReason::Unknown)),
            "hidden:quit".to_owned(),
            "top:quit".to_owned(),
            "top:close(quitting=true)".to_owned(),
            "main:close(quitting=true)".to_owned(),
        ],
        "expected synchronous on_quit (all live pages) -> on_close (visible top-to-bottom)",
    );

    // Second shutdown (e.g. Host::drop after take_bridge_for_shutdown) is a clean idempotent no-op.
    stack.shutdown();
    assert_eq!(*log.lock().unwrap(), events);
}

#[test]
fn config_change_detach_and_reattach_skip_on_quit_while_detached_and_parked_destroys_run_it() {
    let _ = crate::windows::take_opened();

    // 1. Config-change detach + reattach preserves runtime without running quit/close hooks,
    //    then final Event::Destroy runs them once.
    {
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let l = Arc::clone(&log);
        let app = App::new(AppSpec::new("Main", (360.0, 800.0), Arc::<Mutex<Vec<&'static str>>>::default, |_, _| el()))
            .init(move || l)
            .on_quit(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("quit"))
            .on_quit_cleanup(Duration::from_secs(10), |l: &mut Arc<Mutex<Vec<&'static str>>>, _c, _| {
                l.lock().unwrap().push("cleanup");
            })
            .on_close(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("close"));

        let mut stack = make_stack();
        stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
        let mut machine = State::default();
        drive_shutdown(&mut machine, &mut stack, Event::Started);
        drive_shutdown(&mut machine, &mut stack, Event::Resumed);
        drive_shutdown(
            &mut machine,
            &mut stack,
            Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
        );

        assert!(!drive_shutdown(&mut machine, &mut stack, Event::DetachForConfigChange));
        assert!(machine.detached && !machine.destroyed);
        assert!(log.lock().unwrap().is_empty(), "config-change detach must never run quit or close hooks");

        assert!(!drive_shutdown(&mut machine, &mut stack, Event::ReattachActivity));
        assert!(!machine.detached && !machine.destroyed);
        assert!(log.lock().unwrap().is_empty(), "reattach must never run quit or close hooks");

        assert!(drive_shutdown(&mut machine, &mut stack, Event::Destroy));
        assert_eq!(*log.lock().unwrap(), ["quit", "close"]);
    }

    // 2. Detached Event::Destroy runs synchronous on_quit and on_close.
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
        drive_shutdown(&mut machine, &mut stack, Event::Started);
        drive_shutdown(&mut machine, &mut stack, Event::DetachForConfigChange);
        assert!(log.lock().unwrap().is_empty());

        assert!(drive_shutdown(&mut machine, &mut stack, Event::Destroy));
        assert_eq!(*log.lock().unwrap(), ["quit", "close"]);
    }

    // 3. Parked Event::DestroyParked(token) ignores mismatched tokens and runs on_quit on match.
    {
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let l = Arc::clone(&log);
        let app = App::new(AppSpec::new("Parked", (360.0, 800.0), Arc::<Mutex<Vec<&'static str>>>::default, |_, _| el()))
            .init(move || l)
            .on_quit(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("quit"))
            .on_quit_cleanup(Duration::from_secs(10), |l: &mut Arc<Mutex<Vec<&'static str>>>, _c, _| {
                l.lock().unwrap().push("cleanup");
            })
            .on_close(|l: &mut Arc<Mutex<Vec<&'static str>>>, _| l.lock().unwrap().push("close"));
        let mut stack = make_stack();
        stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
        let mut machine = State::default();
        drive_shutdown(&mut machine, &mut stack, Event::Started);
        drive_shutdown(&mut machine, &mut stack, Event::DetachForConfigChange);
        let token = machine.retain_token;
        assert_ne!(token, 0);

        assert!(!drive_shutdown(&mut machine, &mut stack, Event::DestroyParked(0)));
        assert!(!drive_shutdown(&mut machine, &mut stack, Event::DestroyParked(token.wrapping_add(1))));
        assert!(log.lock().unwrap().is_empty(), "mismatched parked token must not run quit hooks");

        assert!(drive_shutdown(&mut machine, &mut stack, Event::DestroyParked(token)));
        assert_eq!(*log.lock().unwrap(), ["quit", "close"]);
    }
}
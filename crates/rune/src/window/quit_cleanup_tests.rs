//! Cross-platform host-level tests for `App::on_quit_cleanup`, `WindowSpec::on_quit_cleanup`,
//! `App::keep_visible_during_quit_cleanup`, and `QuitCleanup`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::{
    CleanupStep, abort_quit_cleanup_hosts, begin_quit_cleanup_hosts, cleanup_hosts,
    poll_quit_cleanup_hosts, should_suppress_reopen,
};
use crate::clipboard::MemoryClipboard;
use crate::quit::cleanup::{CleanupDriver, CleanupOutcome};
use crate::quit::{After, Effect, Event, QuitReason, State as QuitState, step as quit_step};
use crate::window::host::any_host::quit_hook_core;
use crate::window::host::app::{TypedWindowApp, WindowApp};
use crate::window::host::lifecycle::{quit_cleanup_hook_core, should_defer_close_for_quit_cleanup};
use crate::window::{AnyHost, Life, WakeEvent};
use crate::{App, AppSpec, QuitCleanup, Tx, WindowSpec, el};

#[derive(Default)]
struct CleanupStateLog {
    name: &'static str,
    events: Rc<RefCell<Vec<String>>>,
    tokens: Rc<RefCell<Vec<QuitCleanup>>>,
    finish_immediately: bool,
    request_relaunch: bool,
    copy_text: Option<&'static str>,
}

fn on_close(s: &mut CleanupStateLog, _: &mut Tx) {
    s.events.borrow_mut().push(format!("{}:on_close", s.name));
}

fn on_quit(s: &mut CleanupStateLog, _: &mut Tx) {
    s.events.borrow_mut().push(format!("{}:on_quit", s.name));
}

fn on_quit_cleanup(s: &mut CleanupStateLog, cleanup: QuitCleanup, tx: &mut Tx) {
    s.events.borrow_mut().push(format!("{}:on_quit_cleanup", s.name));
    if let Some(text) = s.copy_text {
        tx.copy(text);
    }
    if s.request_relaunch {
        tx.relaunch();
    }
    if s.finish_immediately {
        cleanup.finish();
    } else {
        s.tokens.borrow_mut().push(cleanup);
    }
}

struct CleanupHost {
    app: Box<dyn WindowApp>,
    clipboard: crate::clipboard::Client,
    life: Life,
    keeps_loop: bool,
    keep_running: bool,
    closed_for_quit_cleanup: bool,
    name: &'static str,
    events: Rc<RefCell<Vec<String>>>,
    redraws: Rc<RefCell<u32>>,
    relaunch_seen: Rc<RefCell<bool>>,
}

impl CleanupHost {
    fn from_app(
        name: &'static str,
        keeps_loop: bool,
        app: App<CleanupStateLog>,
        events: Rc<RefCell<Vec<String>>>,
        clipboard_mem: &MemoryClipboard,
    ) -> Self {
        let keep_running = app.keep_running;
        let typed = TypedWindowApp::from_app(app, Arc::new(|| {}));
        let mut clipboard = crate::clipboard::Client::default();
        clipboard.use_memory(clipboard_mem);
        let mut life = Life::Unopened;
        life.show();
        Self {
            app: Box::new(typed),
            clipboard,
            life,
            keeps_loop,
            keep_running,
            closed_for_quit_cleanup: false,
            name,
            events,
            redraws: Rc::new(RefCell::new(0)),
            relaunch_seen: Rc::new(RefCell::new(false)),
        }
    }

    fn close_window(&mut self, hold_last_window_visible: bool, quitting: bool) {
        if should_defer_close_for_quit_cleanup(
            quitting,
            self.closed_for_quit_cleanup,
            self.keep_running,
            self.keeps_loop,
            self.app.keep_visible_during_quit_cleanup(),
            hold_last_window_visible,
        ) {
            self.closed_for_quit_cleanup = true;
            self.app.run_on_close();
            self.clipboard.flush_core(self.app.rt_mut());
            return;
        }
        if !self.life.closes(self.keep_running, true) {
            return;
        }
        self.events.borrow_mut().push(format!("{}:hide_on_close", self.name));
        self.closed_for_quit_cleanup = true;
        self.app.run_on_close();
        self.clipboard.flush_core(self.app.rt_mut());
        self.life.finish();
    }

    fn run_cleanup_token(&mut self, token: QuitCleanup) {
        let (redraw, relaunch) =
            quit_cleanup_hook_core(&mut *self.app, &mut self.clipboard, self.life, token);
        if redraw {
            *self.redraws.borrow_mut() += 1;
        }
        if relaunch {
            *self.relaunch_seen.borrow_mut() = true;
        }
    }
}

impl AnyHost for CleanupHost {
    fn resumed(&mut self, _: &ActiveEventLoop) {}
    fn user_event(&mut self, _: &ActiveEventLoop, _: WakeEvent) {}
    fn owns(&self, _: WindowId) -> bool { false }
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    fn finished(&self) -> bool { self.life.finished() }
    fn keeps_loop(&self) -> bool { self.keeps_loop }

    fn vanish(&mut self) {
        if self.life.shown() {
            self.events.borrow_mut().push(format!("{}:vanish", self.name));
        }
    }

    fn quit_hook(&mut self) {
        if quit_hook_core(&mut *self.app, &mut self.clipboard, self.life) {
            *self.redraws.borrow_mut() += 1;
        }
    }

    fn quit_cleanup_timeout(&self) -> Option<Duration> {
        self.app.quit_cleanup_timeout()
    }

    fn keep_visible_during_quit_cleanup(&self) -> bool {
        self.app.keep_visible_during_quit_cleanup()
    }

    fn terminate(&mut self) {
        if !self.life.closes(self.keep_running, true) {
            return;
        }
        self.life.finish();
        if !self.closed_for_quit_cleanup {
            self.closed_for_quit_cleanup = true;
            self.app.run_on_close();
        }
    }
}

fn make_app(
    name: &'static str,
    events: &Rc<RefCell<Vec<String>>>,
    tokens: &Rc<RefCell<Vec<QuitCleanup>>>,
) -> App<CleanupStateLog> {
    let events = events.clone();
    let tokens = tokens.clone();
    App::new(AppSpec::new(name, (320.0, 200.0), CleanupStateLog::default, |_, _| el()))
        .init(move || CleanupStateLog {
            name,
            events: events.clone(),
            tokens: tokens.clone(),
            finish_immediately: false,
            request_relaunch: false,
            copy_text: None,
        })
    .on_close(on_close)
    .on_quit(on_quit)
}

fn step_quit(state: &mut QuitState) -> impl FnMut(Event) -> Vec<Effect> + '_ {
    move |event| {
        let (next, effects) = quit_step(*state, event);
        *state = next;
        effects
    }
}

#[test]
fn zero_cleanup_hooks_exit_synchronously_with_zero_delay() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let tokens = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();

    let host = CleanupHost::from_app("main", true, make_app("main", &events, &tokens), events.clone(), &mem);
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
    let mut driver = CleanupDriver::default();
    let mut quit_state = QuitState::Running;
    let t0 = crate::time::now();

    let step = begin_quit_cleanup_hosts(
        &mut hosts,
        &mut driver,
        After::Exit,
        QuitReason::User,
        false,
        t0,
        None,
        step_quit(&mut quit_state),
        |_, _| panic!("no cleanup hook should run when none is registered"),
    );
    assert_eq!(step, CleanupStep::ExitNow { after: After::Exit, terminate_open: false });
    assert!(!driver.is_active());
    assert_eq!(driver.deadline(), None);
    assert_eq!(*events.borrow(), vec!["main:vanish", "main:on_quit"]);

    // Closing last window with no cleanup hooks still exits synchronously via cleanup_hosts.
    let mut on_display_close = Vec::new();
    let mut h2 = CleanupHost::from_app("solo", true, make_app("solo", &events, &tokens), events.clone(), &mem);
    h2.close_window(false, false);
    let mut hosts2: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(h2))];
    let mut q2 = QuitState::Running;
    assert!(cleanup_hosts(&mut hosts2, &mut on_display_close, true, false, false, step_quit(&mut q2)));
}

#[test]
fn last_main_window_close_runs_on_close_then_on_quit_then_on_quit_cleanup_and_hides_by_default() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let tokens = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);

    let app = make_app("main", &events, &tokens)
        .on_quit_cleanup(Duration::from_secs(5), on_quit_cleanup);
    let mut host = CleanupHost::from_app("main", true, app, events.clone(), &mem);
    host.close_window(true, false);
    assert!(host.finished(), "default mode hides and finishes the closing window immediately");

    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
    let mut driver = CleanupDriver::default();
    let mut quit_state = QuitState::Running;
    let t0 = crate::time::now();

    let step = begin_quit_cleanup_hosts(
        &mut hosts,
        &mut driver,
        After::Exit,
        QuitReason::User,
        true,
        t0,
        Some(Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })),
        step_quit(&mut quit_state),
        |_, tok| {
            events.borrow_mut().push("main:on_quit_cleanup".into());
            tokens.borrow_mut().push(tok);
        },
    );
    assert_eq!(step, CleanupStep::KeepRunning);
    assert!(driver.is_active());
    assert_eq!(driver.deadline(), Some(t0 + Duration::from_secs(5)));
    assert_eq!(
        *events.borrow(),
        vec!["main:hide_on_close", "main:on_close", "main:on_quit", "main:on_quit_cleanup"],
    );

    // Completing token before deadline wakes loop immediately and exits on poll.
    tokens.borrow_mut().pop().unwrap().finish();
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(
        poll_quit_cleanup_hosts(&mut driver, t0 + Duration::from_millis(50)),
        CleanupStep::ExitNow { after: After::Exit, terminate_open: true },
    );
    assert_eq!(driver.state.outcome(), Some(CleanupOutcome::Completed));
}

#[test]
fn last_main_window_close_with_keep_visible_defers_hide_and_never_double_runs_on_close() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let tokens = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();

    let app = make_app("progress", &events, &tokens)
        .on_quit_cleanup(Duration::from_secs(5), on_quit_cleanup)
        .keep_visible_during_quit_cleanup(true);
    let mut host = CleanupHost::from_app("progress", true, app, events.clone(), &mem);
    host.close_window(true, false);
    assert!(!host.finished(), "opted-in last main window must remain shown during cleanup");

    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
    let mut driver = CleanupDriver::default();
    let mut quit_state = QuitState::Running;
    let t0 = crate::time::now();

    let step = begin_quit_cleanup_hosts(
        &mut hosts,
        &mut driver,
        After::Exit,
        QuitReason::User,
        true,
        t0,
        None,
        step_quit(&mut quit_state),
        |_, tok| {
            events.borrow_mut().push("progress:on_quit_cleanup".into());
            tokens.borrow_mut().push(tok);
        },
    );
    assert_eq!(step, CleanupStep::KeepRunning);
    assert_eq!(
        *events.borrow(),
        vec!["progress:on_close", "progress:on_quit", "progress:on_quit_cleanup"],
        "opted-in window must NOT hide/vanish during cleanup",
    );
    assert!(should_suppress_reopen(true, false, driver.is_active()));

    // Once token drops, terminate() runs on exit but MUST NOT invoke on_close a second time.
    tokens.borrow_mut().clear();
    assert_eq!(
        poll_quit_cleanup_hosts(&mut driver, t0 + Duration::from_millis(10)),
        CleanupStep::ExitNow { after: After::Exit, terminate_open: true },
    );
    for h in hosts.iter_mut().flatten() {
        h.vanish();
        h.terminate();
    }
    assert_eq!(
        *events.borrow(),
        vec!["progress:on_close", "progress:on_quit", "progress:on_quit_cleanup", "progress:vanish"],
        "on_close must run strictly once even after terminate()",
    );
}

#[test]
fn multiple_windows_across_app_and_window_spec_share_one_barrier_and_max_deadline() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let tokens = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);

    // Build window A via App and window B via WindowSpec forwarding methods.
    let app_a = make_app("win-a", &events, &tokens)
        .on_quit_cleanup(Duration::from_secs(2), on_quit_cleanup)
        .keep_visible_during_quit_cleanup(true);
    let spec_b = WindowSpec::new(
        "win-b",
        AppSpec::new("win-b", (320.0, 200.0), CleanupStateLog::default, |_, _| el()),
    )
    .state(CleanupStateLog {
        name: "win-b",
        events: events.clone(),
        tokens: tokens.clone(),
        finish_immediately: false,
        request_relaunch: false,
        copy_text: None,
    })
    .on_close(on_close)
    .on_quit(on_quit)
    .on_quit_cleanup(Duration::from_secs(8), on_quit_cleanup);

    let host_a = CleanupHost::from_app("win-a", true, app_a, events.clone(), &mem);
    let host_b = CleanupHost::from_app("win-b", true, spec_b.app, events.clone(), &mem);
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host_a)), Some(Box::new(host_b))];
    let mut driver = CleanupDriver::default();
    let mut quit_state = QuitState::Running;
    let t0 = crate::time::now();

    let mut next_name = ["win-a", "win-b"].into_iter();
    let step = begin_quit_cleanup_hosts(
        &mut hosts,
        &mut driver,
        After::Exit,
        QuitReason::User,
        false,
        t0,
        Some(Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })),
        step_quit(&mut quit_state),
        |_, tok| {
            let name = next_name.next().unwrap();
            events.borrow_mut().push(format!("{name}:on_quit_cleanup"));
            tokens.borrow_mut().push(tok);
        },
    );
    assert_eq!(step, CleanupStep::KeepRunning);
    assert_eq!(driver.deadline(), Some(t0 + Duration::from_secs(8)), "shared deadline is max of registered timeouts");
    assert_eq!(
        *events.borrow(),
        vec![
            "win-b:vanish",
            "win-a:on_quit",
            "win-b:on_quit",
            "win-a:on_quit_cleanup",
            "win-b:on_quit_cleanup",
        ],
        "Tx::quit runs on_quit before on_quit_cleanup without on_close, hiding only non-opted-in windows",
    );

    // Repeated quit during cleanup joins the active quit (idempotent, deadline untouched).
    let repeat = begin_quit_cleanup_hosts(
        &mut hosts,
        &mut driver,
        After::Relaunch,
        QuitReason::User,
        false,
        t0 + Duration::from_secs(5),
        None,
        step_quit(&mut quit_state),
        |_, _| panic!("repeated quit must never re-run on_quit_cleanup"),
    );
    assert_eq!(repeat, CleanupStep::KeepRunning);
    assert_eq!(driver.deadline(), Some(t0 + Duration::from_secs(8)));
    assert_eq!(events.borrow().len(), 5, "on_quit must not run twice");

    // Finish first token -> still waiting on second.
    let t_b = tokens.borrow_mut().pop().unwrap();
    let t_a = tokens.borrow_mut().pop().unwrap();
    t_a.finish();
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert_eq!(poll_quit_cleanup_hosts(&mut driver, t0 + Duration::from_secs(3)), CleanupStep::KeepRunning);

    // Drop second token from a panicking worker thread -> wakes once and exits with Relaunch.
    let jh = std::thread::spawn(move || {
        let _guard = t_b;
        panic!("worker panic");
    });
    assert!(jh.join().is_err());
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(
        poll_quit_cleanup_hosts(&mut driver, t0 + Duration::from_secs(3)),
        CleanupStep::ExitNow { after: After::Relaunch, terminate_open: false },
    );
}

#[test]
fn deadline_expiry_and_session_end_cut_cleanup_short_and_ignore_late_finish() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let tokens = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);

    // 1. Deadline expiry with uncompleted token.
    let app = make_app("slow", &events, &tokens)
        .on_quit_cleanup(Duration::from_secs(3), on_quit_cleanup);
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(
        CleanupHost::from_app("slow", true, app, events.clone(), &mem),
    ))];
    let mut driver = CleanupDriver::default();
    let mut quit_state = QuitState::Running;
    let t0 = crate::time::now();

    let _ = begin_quit_cleanup_hosts(
        &mut hosts,
        &mut driver,
        After::Exit,
        QuitReason::User,
        false,
        t0,
        Some(Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })),
        step_quit(&mut quit_state),
        |_, tok| tokens.borrow_mut().push(tok),
    );
    assert_eq!(poll_quit_cleanup_hosts(&mut driver, t0 + Duration::from_secs(2)), CleanupStep::KeepRunning);
    assert_eq!(
        poll_quit_cleanup_hosts(&mut driver, t0 + Duration::from_secs(3)),
        CleanupStep::ExitNow { after: After::Exit, terminate_open: false },
    );
    assert_eq!(driver.state.outcome(), Some(CleanupOutcome::TimedOut));

    // Late finish after deadline expiry is a harmless no-op (no wake).
    tokens.borrow_mut().pop().unwrap().finish();
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // 2. SessionEnd skips cleanup up front.
    events.borrow_mut().clear();
    let app2 = make_app("sess", &events, &tokens)
        .on_quit_cleanup(Duration::from_secs(10), on_quit_cleanup);
    let mut hosts2: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(
        CleanupHost::from_app("sess", true, app2, events.clone(), &mem),
    ))];
    let mut driver2 = CleanupDriver::default();
    let mut quit_state2 = QuitState::Running;
    assert_eq!(
        begin_quit_cleanup_hosts(
            &mut hosts2,
            &mut driver2,
            After::Exit,
            QuitReason::SessionEnd,
            true,
            t0,
            None,
            step_quit(&mut quit_state2),
            |_, _| panic!("SessionEnd must skip on_quit_cleanup"),
        ),
        CleanupStep::ExitNow { after: After::Exit, terminate_open: true },
    );
    assert_eq!(*events.borrow(), vec!["sess:vanish", "sess:on_quit"]);

    // 3. SessionEnd arriving mid-cleanup cuts wait short immediately.
    let app3 = make_app("mid", &events, &tokens)
        .on_quit_cleanup(Duration::from_secs(30), on_quit_cleanup)
        .keep_visible_during_quit_cleanup(true);
    let mut hosts3: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(
        CleanupHost::from_app("mid", true, app3, events.clone(), &mem),
    ))];
    let mut driver3 = CleanupDriver::default();
    let mut quit_state3 = QuitState::Running;
    let _ = begin_quit_cleanup_hosts(
        &mut hosts3,
        &mut driver3,
        After::Exit,
        QuitReason::User,
        false,
        t0,
        None,
        step_quit(&mut quit_state3),
        |_, tok| tokens.borrow_mut().push(tok),
    );
    assert!(driver3.is_active());
    assert_eq!(
        abort_quit_cleanup_hosts(&mut driver3),
        CleanupStep::ExitNow { after: After::Exit, terminate_open: true },
    );
    assert_eq!(driver3.state.outcome(), Some(CleanupOutcome::SessionEnd));
    tokens.borrow_mut().clear();
}

#[test]
fn quit_cleanup_hook_core_runs_typed_hook_flushes_clipboard_and_reports_redraw_and_relaunch() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let tokens = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();

    let app = App::new(AppSpec::new("typed", (320.0, 200.0), CleanupStateLog::default, |_, _| el()))
        .init({
            let events = events.clone();
            let tokens = tokens.clone();
            move || CleanupStateLog {
                name: "typed",
                events: events.clone(),
                tokens: tokens.clone(),
                finish_immediately: true,
                request_relaunch: true,
                copy_text: Some("saved-id"),
            }
        })
    .on_quit_cleanup(Duration::from_secs(4), on_quit_cleanup);
    let mut host = CleanupHost::from_app("typed", true, app, events.clone(), &mem);
    let barrier = crate::quit::cleanup::CleanupBarrier::new(1, None);
    let tok = barrier.tokens(1).pop().unwrap();
    host.run_cleanup_token(tok);

    assert_eq!(barrier.remaining(), 0, "hook finished token synchronously");
    assert_eq!(*events.borrow(), vec!["typed:on_quit_cleanup"]);
    assert_eq!(*host.redraws.borrow(), 1, "shown host requests redraw for progress UI");
    assert!(*host.relaunch_seen.borrow(), "Tx::relaunch inside on_quit_cleanup is preserved");
    assert_eq!(mem.text().as_deref().map(String::as_str), Some("saved-id"), "clipboard writes flush after hook");
}

#[test]
fn should_suppress_reopen_holds_for_both_hidden_and_visible_cleanup_and_defer_close_policy() {
    assert!(!should_suppress_reopen(false, false, false));
    assert!(should_suppress_reopen(true, false, false));
    assert!(should_suppress_reopen(false, true, false));
    assert!(should_suppress_reopen(false, false, true));

    assert!(should_defer_close_for_quit_cleanup(false, false, false, true, true, true));
    assert!(!should_defer_close_for_quit_cleanup(true, false, false, true, true, true));
    assert!(!should_defer_close_for_quit_cleanup(false, true, false, true, true, true));
    assert!(!should_defer_close_for_quit_cleanup(false, false, true, true, true, true));
    assert!(!should_defer_close_for_quit_cleanup(false, false, false, false, true, true));
    assert!(!should_defer_close_for_quit_cleanup(false, false, false, true, false, true));
    assert!(!should_defer_close_for_quit_cleanup(false, false, false, true, true, false));
}

#[test]
fn interactive_quit_cleanup_honors_deferred_hide_for_fast_exit_handoff() {
    use super::{begin_quit_cleanup_hosts_with_hide, hide_early_for_quit_cleanup};

    // Pure policy checks: deferred hide skips early vanish only for non-SessionEnd fast exits.
    assert!(hide_early_for_quit_cleanup(false, true, false));
    assert!(!hide_early_for_quit_cleanup(false, true, true));
    assert!(hide_early_for_quit_cleanup(true, true, true));
    assert!(hide_early_for_quit_cleanup(false, false, true));

    // Active cleanup with hide_early = false keeps the window visible (no vanish) while hooks run.
    let events = Rc::new(RefCell::new(Vec::new()));
    let tokens = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let app = make_app("main", &events, &tokens)
        .on_quit_cleanup(Duration::from_secs(2), on_quit_cleanup);
    let host = CleanupHost::from_app("main", true, app, events.clone(), &mem);
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
    let mut driver = CleanupDriver::default();
    let mut quit_state = QuitState::Running;
    let step = begin_quit_cleanup_hosts_with_hide(
        &mut hosts,
        &mut driver,
        After::Exit,
        QuitReason::User,
        false,
        false,
        crate::time::now(),
        None,
        step_quit(&mut quit_state),
        |_, token| {
            events.borrow_mut().push("main:on_quit_cleanup".into());
            tokens.borrow_mut().push(token);
        },
    );
    assert_eq!(step, CleanupStep::KeepRunning);
    assert!(
        !events.borrow().iter().any(|e| e.ends_with(":vanish")),
        "deferred hide must keep window visible during interactive quit cleanup: {:?}",
        events.borrow()
    );
    tokens.borrow_mut().clear();

    // Zero-hook immediate exit with hide_early = false also skips vanish so fast_exit hides after last().
    let events2 = Rc::new(RefCell::new(Vec::new()));
    let tokens2 = Rc::new(RefCell::new(Vec::new()));
    let host2 = CleanupHost::from_app(
        "main",
        true,
        make_app("main", &events2, &tokens2),
        events2.clone(),
        &mem,
    );
    let mut hosts2: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host2))];
    let mut driver2 = CleanupDriver::default();
    let mut quit_state2 = QuitState::Running;
    let step2 = begin_quit_cleanup_hosts_with_hide(
        &mut hosts2,
        &mut driver2,
        After::Exit,
        QuitReason::User,
        false,
        false,
        crate::time::now(),
        None,
        step_quit(&mut quit_state2),
        |_, _| {},
    );
    assert_eq!(step2, CleanupStep::ExitNow { after: After::Exit, terminate_open: false });
    assert!(
        !events2.borrow().iter().any(|e| e.ends_with(":vanish")),
        "deferred hide must skip immediate-exit vanish: {:?}",
        events2.borrow()
    );
}

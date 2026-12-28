use std::cell::RefCell;
use std::rc::Rc;

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::{ExitFlags, ExitStep, cleanup_hosts, exiting_hosts, finish_orderly_exiting, focus_requested_host, is_error_exit, quit_hosts, run_display_close};
use crate::clipboard::MemoryClipboard;
use crate::quit::{Effect, Event, State as QuitState, step as quit_step};
use crate::runtime::{Env, Runtime};
use crate::window::host::any_host::quit_hook_core;
use crate::window::host::app::{WindowApp, test_app, test_app_with_close_request};
use crate::window::host::lifecycle::{CloseDecision, ShellCloseAction, close_request_core, take_shell_action};
use crate::window::state::FirstFrame;
use crate::window::{AnyHost, Life, WakeEvent};
use crate::{Cx, El, Tx, el};

#[path = "app_events_close_tests.rs"]
mod close;

struct WindowLog {
    events: Rc<RefCell<Vec<String>>>,
    name: &'static str,
    copy_on_quit: Option<&'static str>,
}

fn view(_: &WindowLog, _: &mut Cx<WindowLog>) -> El { el() }

fn on_close(s: &mut WindowLog, _: &mut Tx) {
    s.events.borrow_mut().push(format!("{}:on_close", s.name));
}

fn on_quit(s: &mut WindowLog, tx: &mut Tx) {
    s.events.borrow_mut().push(format!("{}:on_quit", s.name));
    if let Some(text) = s.copy_on_quit {
        tx.copy(text);
    }
}

/// Host test double using real `TypedWindowApp`, `Life`, `clipboard::Client`, and
/// `quit_hook_core` so both `cleanup_hosts` and `Host::quit_hook_in_turn` are exercised without
/// creating a native window.
struct TestHost {
    app: Box<dyn WindowApp>,
    clipboard: crate::clipboard::Client,
    life: Life,
    keeps_loop: bool,
    keep_running: bool,
    events: Rc<RefCell<Vec<String>>>,
    name: &'static str,
    redraw_asked: Rc<RefCell<u32>>,
    menus_cancelled: Rc<RefCell<u32>>,
    log_drop: bool,
}

impl Drop for TestHost {
    fn drop(&mut self) {
        if self.log_drop {
            self.events.borrow_mut().push(format!("{}:drop", self.name));
        }
    }
}

impl TestHost {
    fn new(
        name: &'static str,
        keeps_loop: bool,
        events: Rc<RefCell<Vec<String>>>,
        clipboard_mem: &MemoryClipboard,
        copy_on_quit: Option<&'static str>,
    ) -> Self {
        let mut rt = Runtime::new(
            WindowLog { events: events.clone(), name, copy_on_quit },
            view,
            (100.0, 100.0),
            Env::default(),
        );
        rt.frame(0.0);
        let app = test_app(rt, Some(on_close), Some(on_quit));
        let mut clipboard = crate::clipboard::Client::default();
        clipboard.use_memory(clipboard_mem);
        let mut life = Life::Unopened;
        life.show();
        Self {
            app,
            clipboard,
            life,
            keeps_loop,
            keep_running: false,
            events,
            name,
            redraw_asked: Rc::new(RefCell::new(0)),
            menus_cancelled: Rc::new(RefCell::new(0)),
            log_drop: false,
        }
    }

    fn with_drop_log(mut self) -> Self {
        self.log_drop = true;
        self
    }

    /// Simulates `Host::close` on a window without `keep_running`: `on_close`, then `Life::Finished`.
    fn close(&mut self) {
        if !self.life.closes(self.keep_running, true) { return; }
        self.app.run_on_close();
        self.clipboard.flush_core(self.app.rt_mut());
        self.life.finish();
    }
}

impl AnyHost for TestHost {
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
            *self.redraw_asked.borrow_mut() += 1;
        }
    }

    fn terminate(&mut self) {
        if !self.life.closes(self.keep_running, true) { return; }
        self.life.finish();
        self.app.run_on_close();
    }

    fn cancel_menus(&mut self) {
        *self.menus_cancelled.borrow_mut() += 1;
    }
}

fn step_quit(state: &mut QuitState) -> impl FnMut(Event) -> Vec<Effect> + '_ {
    move |event| {
        let (next, effects) = quit_step(*state, event);
        *state = next;
        effects
    }
}

#[test]
fn closing_the_only_window_runs_on_close_then_on_quit_once_for_orderly_and_fast_exit() {
    for fast_exit in [false, true] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut host = TestHost::new("main", true, events.clone(), &mem, Some("saved-on-quit"));
        let redraw_asked = host.redraw_asked.clone();
        host.close();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
        let mut quit_state = QuitState::Running;

        let should_exit = cleanup_hosts(&mut hosts, &mut Vec::new(), true, false, fast_exit, step_quit(&mut quit_state));
        assert!(should_exit, "closing the last main window exits the loop (fast_exit={fast_exit})");
        assert_eq!(
            *events.borrow(),
            vec!["main:on_close", "main:on_quit"],
            "fast_exit={fast_exit}",
        );
        assert_eq!(*redraw_asked.borrow(), 0, "a finished window does not request a redraw");
        assert_eq!(mem.text().as_deref().map(String::as_str), Some("saved-on-quit"), "clipboard requests in on_quit flush");
        assert_eq!(hosts[0].is_none(), !fast_exit, "fast exit keeps the finished host undropped");

        // Windows::exiting calls quit_hosts again; hooks already ran, so on_quit must not repeat.
        quit_hosts(&mut hosts, false, true, true, crate::QuitReason::Unknown, step_quit(&mut quit_state));
        assert_eq!(
            *events.borrow(),
            vec!["main:on_close", "main:on_quit"],
            "exiting does not repeat on_quit (fast_exit={fast_exit})",
        );
    }
}

#[test]
fn closing_an_earlier_window_does_not_run_its_on_quit_when_the_last_window_closes() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let mut first = TestHost::new("first", true, events.clone(), &mem, None);
    let second = TestHost::new("second", true, events.clone(), &mem, None);

    // Turn 1: first window closes while second stays open.
    first.close();
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(first)), Some(Box::new(second))];
    let mut quit_state = QuitState::Running;
    assert!(!cleanup_hosts(&mut hosts, &mut Vec::new(), true, false, true, step_quit(&mut quit_state)));
    assert!(hosts[0].is_none(), "a closed window drops while another main window keeps running");
    assert_eq!(*events.borrow(), vec!["first:on_close"]);

    // Turn 2: second (last) window closes.
    hosts[1].as_mut().unwrap().terminate();
    assert!(cleanup_hosts(&mut hosts, &mut Vec::new(), true, false, true, step_quit(&mut quit_state)));
    assert_eq!(*events.borrow(), vec!["first:on_close", "second:on_close", "second:on_quit"]);
}

#[test]
fn closing_the_last_main_window_runs_on_quit_in_it_and_in_open_secondary_windows() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let mut main = TestHost::new("main", true, events.clone(), &mem, None);
    let secondary = TestHost::new("secondary", false, events.clone(), &mem, None);
    let secondary_redraws = secondary.redraw_asked.clone();

    main.close();
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(main)), Some(Box::new(secondary))];
    let mut quit_state = QuitState::Running;

    assert!(cleanup_hosts(&mut hosts, &mut Vec::new(), true, false, false, step_quit(&mut quit_state)));
    assert_eq!(
        *events.borrow(),
        vec![
            "main:on_close",
            "secondary:vanish",
            "main:on_quit",
            "secondary:on_quit",
            "secondary:on_close",
        ],
    );
    assert_eq!(*secondary_redraws.borrow(), 1, "shown secondary window still reports redraw eligibility");
    assert!(hosts.iter().all(Option::is_none), "orderly exit drops all finished hosts afterwards");
}

#[test]
fn lost_display_and_unrequested_loop_exit_bypass_fast_exit_like_startup_error() {
    // Normal quits stay fast: app-requested quit (loop_exiting && quitting), or OS-initiated
    // quit on macOS (!loop_exiting, whether or not the delegate hook set quitting).
    assert!(!is_error_exit(false, false, true, true), "normal Rune quit is not an error exit");
    assert!(!is_error_exit(false, false, false, true), "macOS Cmd-Q is not an error exit");
    assert!(!is_error_exit(false, false, false, false), "macOS OS quit without delegate hook is not an error exit");

    // Error exits: startup failure, captured Wayland display error, or unrequested loop exit
    // (such as X11/Wayland ExitFailure where Rune never started a quit).
    assert!(is_error_exit(true, false, true, false), "startup window failure is an error exit");
    assert!(is_error_exit(false, true, true, false), "lost Wayland display is an error exit");
    assert!(is_error_exit(false, true, true, true), "display error racing a quit still bypasses fast exit");
    assert!(is_error_exit(false, false, true, false), "unrequested loop exit (X11/Wayland ExitFailure) is an error exit");

    // Wayland display error under default fast_exit: skips on_quit, terminate, fast_exit and
    // relaunch so event_loop.run_app returns Err to finish_run (exit 1 in run / Err in try_run).
    for (label, has_startup_error, has_display_error, quitting) in [
        ("startup_error", true, false, false),
        ("wayland_display_error", false, true, false),
        ("x11_or_opaque_exit_failure", false, false, false),
    ] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let host = TestHost::new("main", true, events.clone(), &mem, None);
        let menus_cancelled = host.menus_cancelled.clone();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
        let mut quit_state = QuitState::Running;

        let step = exiting_hosts(
            &mut hosts,
            &mut Vec::new(),
            ExitFlags { has_startup_error, has_display_error, loop_exiting: true, quitting, fast_exit: true },
            step_quit(&mut quit_state),
        );
        assert_eq!(step, ExitStep::Orderly { relaunch: false }, "{label} must bypass fast exit");
        assert!(events.borrow().is_empty(), "{label} must not vanish or run quit/close hooks: {:?}", *events.borrow());
        assert_eq!(*menus_cancelled.borrow(), 1, "{label} still cancels tracking menus");
        assert_eq!(quit_state, QuitState::Running, "{label} leaves quit state untouched");
    }

    // Normal quit under default fast_exit stays fast and runs on_quit.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let host = TestHost::new("main", true, events.clone(), &mem, None);
        let menus_cancelled = host.menus_cancelled.clone();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
        let mut quit_state = QuitState::Quitting { hooks: crate::quit::Hooks::Owed, after: crate::quit::After::Exit, reason: crate::QuitReason::User };

        let step = exiting_hosts(
            &mut hosts,
            &mut Vec::new(),
            ExitFlags { has_startup_error: false, has_display_error: false, loop_exiting: true, quitting: true, fast_exit: true },
            step_quit(&mut quit_state),
        );
        assert_eq!(step, ExitStep::FastExit, "normal quit keeps fast exit");
        assert_eq!(*events.borrow(), vec!["main:vanish", "main:on_quit"]);
        assert_eq!(*menus_cancelled.borrow(), 1);
    }

    // Normal orderly quit with relaunch still relaunches.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let host = TestHost::new("main", true, events.clone(), &mem, None);
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
        let mut quit_state = QuitState::Quitting { hooks: crate::quit::Hooks::Owed, after: crate::quit::After::Relaunch, reason: crate::QuitReason::User };

        let step = exiting_hosts(
            &mut hosts,
            &mut Vec::new(),
            ExitFlags { has_startup_error: false, has_display_error: false, loop_exiting: true, quitting: true, fast_exit: false },
            step_quit(&mut quit_state),
        );
        assert_eq!(step, ExitStep::Orderly { relaunch: true });
        assert_eq!(*events.borrow(), vec!["main:vanish", "main:on_quit"]);
    }
}

fn log_display_close(events: &Rc<RefCell<Vec<String>>>, label: &'static str) -> crate::app::OnDisplayClose {
    let events = events.clone();
    Box::new(move || events.borrow_mut().push(format!("{label}:on_display_close")))
}

#[test]
fn on_display_close_runs_once_after_quit_and_before_hosts_drop_when_last_window_closes() {
    for fast_exit in [false, true] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut host = TestHost::new("main", true, events.clone(), &mem, None).with_drop_log();
        host.close();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
        let mut display_close = vec![log_display_close(&events, "main")];
        let mut quit_state = QuitState::Running;

        assert!(cleanup_hosts(&mut hosts, &mut display_close, true, false, fast_exit, step_quit(&mut quit_state)));
        let expected = if fast_exit {
            vec!["main:on_close", "main:on_quit", "main:on_display_close"]
        } else {
            vec!["main:on_close", "main:on_quit", "main:on_display_close", "main:drop"]
        };
        assert_eq!(*events.borrow(), expected, "fast_exit={fast_exit}");
        assert!(display_close.is_empty(), "hooks drain on first run");

        // Subsequent exiting_hosts must not invoke on_display_close a second time.
        let _ = exiting_hosts(
            &mut hosts,
            &mut display_close,
            ExitFlags { has_startup_error: false, has_display_error: false, loop_exiting: true, quitting: true, fast_exit },
            step_quit(&mut quit_state),
        );
        assert_eq!(*events.borrow(), expected, "exiting does not repeat on_display_close (fast_exit={fast_exit})");
    }
}

#[test]
fn on_display_close_waits_until_last_window_closes_and_runs_earlier_window_hooks_in_order() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let mut first = TestHost::new("first", true, events.clone(), &mem, None).with_drop_log();
    let second = TestHost::new("second", true, events.clone(), &mem, None).with_drop_log();

    first.close();
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(first)), Some(Box::new(second))];
    let mut display_close = vec![
        log_display_close(&events, "first"),
        log_display_close(&events, "second"),
    ];
    let mut quit_state = QuitState::Running;

    // Closing the first window leaves the display open: no display-close hook runs yet.
    assert!(!cleanup_hosts(&mut hosts, &mut display_close, true, false, false, step_quit(&mut quit_state)));
    assert_eq!(*events.borrow(), vec!["first:on_close", "first:drop"]);
    assert_eq!(display_close.len(), 2);

    // Closing the second (last) window runs both hooks in registration order before dropping it.
    hosts[1].as_mut().unwrap().terminate();
    assert!(cleanup_hosts(&mut hosts, &mut display_close, true, false, false, step_quit(&mut quit_state)));
    assert_eq!(
        *events.borrow(),
        vec![
            "first:on_close",
            "first:drop",
            "second:on_close",
            "second:on_quit",
            "first:on_display_close",
            "second:on_display_close",
            "second:drop",
        ],
    );
    assert!(display_close.is_empty());
}

#[test]
fn on_display_close_runs_once_in_exiting_hosts_for_app_quit_os_quit_and_error_exits() {
    // App-requested quit (orderly and fast exit): on_quit runs before on_display_close,
    // and hosts stay alive until exiting_hosts returns.
    for fast_exit in [false, true] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let host = TestHost::new("main", true, events.clone(), &mem, None).with_drop_log();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
        let mut display_close = vec![log_display_close(&events, "main")];
        let mut quit_state = QuitState::Quitting { hooks: crate::quit::Hooks::Owed, after: crate::quit::After::Exit, reason: crate::QuitReason::User };

        let step = exiting_hosts(
            &mut hosts,
            &mut display_close,
            ExitFlags { has_startup_error: false, has_display_error: false, loop_exiting: true, quitting: true, fast_exit },
            step_quit(&mut quit_state),
        );
        assert_eq!(step, if fast_exit { ExitStep::FastExit } else { ExitStep::Orderly { relaunch: false } });
        assert_eq!(*events.borrow(), vec!["main:vanish", "main:on_quit", "main:on_display_close"]);
        assert!(hosts[0].is_some(), "hosts stay alive until after on_display_close");
        run_display_close(&mut display_close);
        assert_eq!(*events.borrow(), vec!["main:vanish", "main:on_quit", "main:on_display_close"]);
    }

    // OS-initiated quit (loop_exiting = false): on_quit, on_close, then on_display_close.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let host = TestHost::new("main", true, events.clone(), &mem, None).with_drop_log();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
        let mut display_close = vec![log_display_close(&events, "main")];
        let mut quit_state = QuitState::Running;

        let step = exiting_hosts(
            &mut hosts,
            &mut display_close,
            ExitFlags { has_startup_error: false, has_display_error: false, loop_exiting: false, quitting: false, fast_exit: false },
            step_quit(&mut quit_state),
        );
        assert_eq!(step, ExitStep::Orderly { relaunch: false });
        assert_eq!(*events.borrow(), vec!["main:vanish", "main:on_quit", "main:on_close", "main:on_display_close"]);
    }

    // Error exits skip on_quit/terminate/fast-exit but still run on_display_close before teardown.
    for (label, has_startup_error, has_display_error) in [
        ("startup_error", true, false),
        ("wayland_display_error", false, true),
        ("unrequested_loop_exit", false, false),
    ] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let host = TestHost::new("main", true, events.clone(), &mem, None).with_drop_log();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
        let mut display_close = vec![log_display_close(&events, "main")];
        let mut quit_state = QuitState::Running;

        let step = exiting_hosts(
            &mut hosts,
            &mut display_close,
            ExitFlags { has_startup_error, has_display_error, loop_exiting: true, quitting: false, fast_exit: true },
            step_quit(&mut quit_state),
        );
        assert_eq!(step, ExitStep::Orderly { relaunch: false }, "{label}");
        assert_eq!(*events.borrow(), vec!["main:on_display_close"], "{label}");
        assert!(hosts[0].is_some(), "{label}: host drops after on_display_close");
    }

    // When event_loop.exiting() is already true during cleanup_hosts, on_display_close waits
    // for exiting_hosts so on_quit runs first.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut host = TestHost::new("main", true, events.clone(), &mem, None);
        host.close();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
        let mut display_close = vec![log_display_close(&events, "main")];
        let mut quit_state = QuitState::Quitting { hooks: crate::quit::Hooks::Owed, after: crate::quit::After::Exit, reason: crate::QuitReason::User };

        assert!(cleanup_hosts(&mut hosts, &mut display_close, false, true, true, step_quit(&mut quit_state)));
        assert_eq!(*events.borrow(), vec!["main:on_close"]);
        assert_eq!(display_close.len(), 1, "deferred until exiting_hosts runs on_quit");
        let step = exiting_hosts(
            &mut hosts,
            &mut display_close,
            ExitFlags { has_startup_error: false, has_display_error: false, loop_exiting: true, quitting: true, fast_exit: true },
            step_quit(&mut quit_state),
        );
        assert_eq!(step, ExitStep::FastExit);
        assert_eq!(*events.borrow(), vec!["main:on_close", "main:on_quit", "main:on_display_close"]);
    }
}

#[test]
fn wayland_deferred_visible_false_windows_keep_loop_alive_and_exit_cleanly_with_main() {
    // 1. All loop-keeping windows deferred at launch (e.g. single window or multi-window all
    // starting with WindowOptions { visible: false } on Wayland): Life::Unopened stays alive
    // so cleanup_hosts must NOT exit the app prematurely.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut main = TestHost::new("main", true, events.clone(), &mem, None);
        main.life = Life::Unopened;
        let mut settings = TestHost::new("settings", false, events.clone(), &mem, None);
        settings.life = Life::Unopened;
        settings.keep_running = true;
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(main)), Some(Box::new(settings))];
        let mut display_close = vec![log_display_close(&events, "main")];
        let mut quit_state = QuitState::Running;

        let should_exit = cleanup_hosts(&mut hosts, &mut display_close, true, false, false, step_quit(&mut quit_state));
        assert!(!should_exit, "an unopened deferred main window must keep the event loop alive");
        assert!(events.borrow().is_empty());
        assert_eq!(display_close.len(), 1);
    }

    // 2. Visible main window + deferred secondary window (App::window with visible: false on
    // Wayland): closing main exits cleanly, runs on_quit on both windows, and does not run
    // on_close on the never-created secondary window.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut main = TestHost::new("main", true, events.clone(), &mem, None);
        main.close();
        let mut settings = TestHost::new("settings", false, events.clone(), &mem, None);
        settings.life = Life::Unopened;
        settings.keep_running = true;
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(main)), Some(Box::new(settings))];
        let mut display_close = vec![log_display_close(&events, "main")];
        let mut quit_state = QuitState::Running;

        let should_exit = cleanup_hosts(&mut hosts, &mut display_close, true, false, false, step_quit(&mut quit_state));
        assert!(should_exit, "closing the last loop-keeping window exits even with a deferred secondary window");
        assert_eq!(
            *events.borrow(),
            vec!["main:on_close", "main:on_quit", "settings:on_quit", "main:on_display_close"],
        );
    }
}

#[test]
fn power_hosts_delivers_to_live_hosts_in_order_and_skips_finished() {
    struct FakeHost {
        name: &'static str,
        finished: bool,
        seen: Vec<crate::PowerEvent>,
    }

    let mut hosts: Vec<Option<Box<FakeHost>>> = vec![
        Some(Box::new(FakeHost { name: "main", finished: false, seen: Vec::new() })),
        None,
        Some(Box::new(FakeHost { name: "closed", finished: true, seen: Vec::new() })),
        Some(Box::new(FakeHost { name: "secondary", finished: false, seen: Vec::new() })),
    ];
    let mut order = Vec::new();
    for event in [crate::PowerEvent::WillSleep, crate::PowerEvent::DidWake { user: true }] {
        super::power_hosts(
            &mut hosts,
            event,
            |h, ev| {
                order.push((h.name, ev));
                h.seen.push(ev);
            },
            |h| h.finished,
        );
    }
    assert_eq!(
        order,
        vec![
            ("main", crate::PowerEvent::WillSleep),
            ("secondary", crate::PowerEvent::WillSleep),
            ("main", crate::PowerEvent::DidWake { user: true }),
            ("secondary", crate::PowerEvent::DidWake { user: true }),
        ],
    );
    assert!(hosts[2].as_ref().unwrap().seen.is_empty(), "finished hosts must not receive power events");
}

#[test]
fn cleanup_and_exiting_run_on_window_released_before_display_close_and_drop() {
    struct ReleaseHost {
        name: &'static str,
        finished: bool,
        keeps_loop: bool,
        released: bool,
        events: Rc<RefCell<Vec<String>>>,
    }

    impl Drop for ReleaseHost {
        fn drop(&mut self) {
            self.release_window_hook();
            self.events.borrow_mut().push(format!("{}:drop", self.name));
        }
    }

    impl AnyHost for ReleaseHost {
        fn resumed(&mut self, _: &ActiveEventLoop) {}
        fn user_event(&mut self, _: &ActiveEventLoop, _: WakeEvent) {}
        fn owns(&self, _: WindowId) -> bool { false }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        fn finished(&self) -> bool { self.finished }
        fn keeps_loop(&self) -> bool { self.keeps_loop }
        fn release_window_hook(&mut self) {
            if !self.released {
                self.released = true;
                self.events.borrow_mut().push(format!("{}:on_window_released", self.name));
            }
        }
    }

    // 1. Secondary window closes while main stays alive -> only secondary releases via drop.
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(ReleaseHost { name: "main", finished: false, keeps_loop: true, released: false, events: events.clone() })),
        Some(Box::new(ReleaseHost { name: "aux", finished: true, keeps_loop: false, released: false, events: events.clone() })),
    ];
    let mut display_close: Vec<crate::app::OnDisplayClose> = vec![{
        let ev = events.clone();
        Box::new(move || ev.borrow_mut().push("on_display_close".into()))
    }];
    let mut quit = QuitState::Running;
    assert!(!cleanup_hosts(&mut hosts, &mut display_close, true, false, false, |ev| {
        let (next, eff) = quit_step(quit, ev);
        quit = next;
        eff
    }));
    assert_eq!(*events.borrow(), vec!["aux:on_window_released", "aux:drop"]);

    // 2. Last main window finishes under fast_exit -> release_window_hook runs before on_display_close
    //    even though fast exit skips dropping hosts.
    events.borrow_mut().clear();
    let mut fast_hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(ReleaseHost { name: "main", finished: true, keeps_loop: true, released: false, events: events.clone() })),
    ];
    let mut fast_display_close: Vec<crate::app::OnDisplayClose> = vec![{
        let ev = events.clone();
        Box::new(move || ev.borrow_mut().push("on_display_close".into()))
    }];
    let mut quit = QuitState::Running;
    assert!(cleanup_hosts(&mut fast_hosts, &mut fast_display_close, true, false, true, |ev| {
        let (next, eff) = quit_step(quit, ev);
        quit = next;
        eff
    }));
    assert_eq!(*events.borrow(), vec!["main:on_window_released", "on_display_close"]);
    // Drop the vec after verifying so the test cleans up cleanly; released flag stays idempotent.
    fast_hosts.clear();
    assert_eq!(*events.borrow(), vec!["main:on_window_released", "on_display_close", "main:drop"]);

    // 3. Programmatic / OS exiting_hosts -> release_window_hook runs before on_display_close and orderly clear.
    events.borrow_mut().clear();
    let mut exit_hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(ReleaseHost { name: "a", finished: false, keeps_loop: true, released: false, events: events.clone() })),
        Some(Box::new(ReleaseHost { name: "b", finished: false, keeps_loop: false, released: false, events: events.clone() })),
    ];
    let mut exit_display_close: Vec<crate::app::OnDisplayClose> = vec![{
        let ev = events.clone();
        Box::new(move || ev.borrow_mut().push("on_display_close".into()))
    }];
    let mut quit = QuitState::Running;
    let step = exiting_hosts(
        &mut exit_hosts,
        &mut exit_display_close,
        ExitFlags {
            has_startup_error: false,
            has_display_error: false,
            loop_exiting: false,
            quitting: false,
            fast_exit: false,
        },
        |ev| {
            let (next, eff) = quit_step(quit, ev);
            quit = next;
            eff
        },
    );
    assert_eq!(step, ExitStep::Orderly { relaunch: false });
    finish_orderly_exiting(&mut exit_hosts, false, || {}, || {}, || {}, || {});
    assert_eq!(
        *events.borrow(),
        vec![
            "a:on_window_released",
            "b:on_window_released",
            "on_display_close",
            "a:drop",
            "b:drop",
        ],
    );
}

#[test]
fn focus_requested_host_routes_by_key_honors_latest_order_and_closing_sender() {
    use std::num::NonZeroU64;

    struct FakeHost {
        key: Option<&'static str>,
        finished: bool,
        shown: bool,
        pending: Option<(NonZeroU64, String)>,
        focus_calls: usize,
    }

    let order = |n| NonZeroU64::new(n).expect("nonzero");
    let run = |hosts: &mut [Option<Box<FakeHost>>]| {
        focus_requested_host(
            hosts,
            |h| h.pending.take(),
            |h| h.finished,
            |h| h.key,
            |h| {
                if !h.shown {
                    return false;
                }
                h.focus_calls += 1;
                true
            },
        )
    };

    // 1. Pop-out requests "main" -> slot 0 focused.
    let mut hosts: Vec<Option<Box<FakeHost>>> = vec![
        Some(Box::new(FakeHost { key: Some("main"), finished: false, shown: true, pending: None, focus_calls: 0 })),
        Some(Box::new(FakeHost { key: None, finished: false, shown: true, pending: None, focus_calls: 0 })),
        Some(Box::new(FakeHost { key: Some("popout"), finished: false, shown: true, pending: Some((order(1), "main".into())), focus_calls: 0 })),
    ];
    assert_eq!(run(&mut hosts), Some(0));
    assert_eq!(hosts[0].as_deref().unwrap().focus_calls, 1);
    assert!(hosts[2].as_deref().unwrap().pending.is_none());

    // 2. Lower slot has newer monotonic order than higher slot -> newer wins.
    hosts[0].as_deref_mut().unwrap().pending = Some((order(5), "popout".into()));
    hosts[2].as_deref_mut().unwrap().pending = Some((order(3), "main".into()));
    assert_eq!(run(&mut hosts), Some(2));
    assert_eq!(hosts[0].as_deref().unwrap().focus_calls, 1);
    assert_eq!(hosts[2].as_deref().unwrap().focus_calls, 1);
    assert!(hosts[0].as_deref().unwrap().pending.is_none());
    assert!(hosts[2].as_deref().unwrap().pending.is_none());

    // 3. Focusing self succeeds.
    hosts[2].as_deref_mut().unwrap().pending = Some((order(6), "popout".into()));
    assert_eq!(run(&mut hosts), Some(2));
    assert_eq!(hosts[2].as_deref().unwrap().focus_calls, 2);

    // 4. Finished sender (`tx.focus_window("main"); tx.close_window()`) still focuses live target.
    hosts[2].as_deref_mut().unwrap().finished = true;
    hosts[2].as_deref_mut().unwrap().pending = Some((order(7), "main".into()));
    assert_eq!(run(&mut hosts), Some(0));
    assert_eq!(hosts[0].as_deref().unwrap().focus_calls, 2);

    // 5. Finished target, unknown key, empty key, and hidden target are all safe no-ops.
    for key in ["popout", "missing", ""] {
        hosts[0].as_deref_mut().unwrap().pending = Some((order(8), key.into()));
        assert_eq!(run(&mut hosts), None);
    }
    hosts[0].as_deref_mut().unwrap().shown = false;
    hosts[0].as_deref_mut().unwrap().pending = Some((order(9), "main".into()));
    assert_eq!(run(&mut hosts), None);
    assert_eq!(hosts[0].as_deref().unwrap().focus_calls, 2);
}

#[test]
fn dispatch_window_txs_hosts_routes_fifo_and_drops_invalid_targets() {
    struct FakeHost {
        key: Option<&'static str>,
        finished: bool,
        pending: Vec<crate::el::WindowTxRequest>,
        received: Vec<usize>,
    }

    let log = Rc::new(RefCell::new(Vec::new()));
    let mk = |key: &str, id: usize| {
        let log = Rc::clone(&log);
        crate::el::WindowTxRequest::new(key, Box::new(move |_: &mut Tx| log.borrow_mut().push(id)))
    };

    let mut hosts: Vec<Option<Box<FakeHost>>> = vec![
        Some(Box::new(FakeHost {
            key: Some("main"),
            finished: false,
            pending: vec![mk("inspector", 1), mk("missing", 99), mk("", 98), mk("inspector", 2)],
            received: Vec::new(),
        })),
        Some(Box::new(FakeHost { key: None, finished: false, pending: Vec::new(), received: Vec::new() })),
        Some(Box::new(FakeHost {
            key: Some("inspector"),
            finished: false,
            pending: vec![mk("main", 3)],
            received: Vec::new(),
        })),
    ];

    let delivered = super::dispatch_window_txs_hosts(
        &mut hosts,
        |h| std::mem::take(&mut h.pending),
        |h| h.finished,
        |h| h.key,
        |h, f| {
            let mut tx = Tx::default();
            f(&mut tx);
            h.received.push(log.borrow().len());
        },
    );
    assert!(delivered);
    assert_eq!(*log.borrow(), vec![1, 2, 3]);
    assert_eq!(hosts[2].as_deref().unwrap().received.len(), 2);
    assert_eq!(hosts[0].as_deref().unwrap().received.len(), 1);

    // Finished sender still delivers to a live target; finished target drops the callback.
    hosts[2].as_deref_mut().unwrap().finished = true;
    hosts[2].as_deref_mut().unwrap().pending.push(mk("main", 4));
    hosts[0].as_deref_mut().unwrap().pending.push(mk("inspector", 5));
    let delivered = super::dispatch_window_txs_hosts(
        &mut hosts,
        |h| std::mem::take(&mut h.pending),
        |h| h.finished,
        |h| h.key,
        |_, f| {
            let mut tx = Tx::default();
            f(&mut tx);
        },
    );
    assert!(delivered);
    assert_eq!(*log.borrow(), vec![1, 2, 3, 4]);
}

#[test]
fn hide_before_quit_hooks_only_defers_for_fast_exit_handoff() {
    use super::exit::hide_before_quit_hooks;
    assert!(hide_before_quit_hooks(true, false));
    assert!(!hide_before_quit_hooks(true, true));
    assert!(hide_before_quit_hooks(false, true));
    assert!(hide_before_quit_hooks(false, false));
}

#[test]
fn native_focus_gate_suppresses_initial_and_duplicate_unfocused_events_until_first_focus() {
    use crate::window::host::Host;

    // Pure gate truth table: blurs before focus or while already unfocused are suppressed;
    // focus gains and blurs after focus deliver.
    assert!(!Host::should_deliver_native_focus(false, false));
    assert!(Host::should_deliver_native_focus(false, true));
    assert!(Host::should_deliver_native_focus(true, false));
    assert!(Host::should_deliver_native_focus(true, true));

    // Mirror a blur-to-close launcher (`on_focus(|_, focused, tx| if !focused { tx.close_window() })`)
    // receiving X11's initial `MapNotify` `Focused(false)`, then focusing, blurring, duplicating
    // blur, and reopening with another pre-focus `Focused(false)` before `Focused(true)`.
    #[derive(Default)]
    struct LauncherFocus {
        app_focus: Vec<bool>,
        el_focus: Vec<bool>,
    }
    fn launcher_view(_: &LauncherFocus, _: &mut Cx<LauncherFocus>) -> El {
        el().key("panel")
            .size(120.0, 80.0)
            .on_window_focus(|s: &mut LauncherFocus, focused, _| s.el_focus.push(focused))
    }

    let mut rt = Runtime::new(LauncherFocus::default(), launcher_view, (120.0, 80.0), Env::default());
    rt.hooks.on_focus = Some(|s, focused, tx| {
        s.app_focus.push(focused);
        if !focused {
            tx.close_window();
        }
    });
    rt.frame(0.0);

    let deliver_native_focus = |rt: &mut Runtime<LauncherFocus>, focused: bool| -> bool {
        if !Host::should_deliver_native_focus(rt.window_focused(), focused) {
            rt.keys_lost();
            return false;
        }
        rt.window_focus(focused);
        rt.frame(0.0);
        true
    };

    // 1. Focused(false) before first focus -> suppressed; launcher never closes.
    assert!(!deliver_native_focus(&mut rt, false));
    assert!(!rt.window_focused());
    assert!(rt.state.app_focus.is_empty());
    assert!(rt.state.el_focus.is_empty());
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::None);

    // 2. Focused(true) -> delivered.
    assert!(deliver_native_focus(&mut rt, true));
    assert!(rt.window_focused());
    assert_eq!(rt.state.app_focus, [true]);
    assert_eq!(rt.state.el_focus, [true]);
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::None);

    // 3. Focused(false) -> delivered once and requests close.
    assert!(deliver_native_focus(&mut rt, false));
    assert!(!rt.window_focused());
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::ProgrammaticClose);

    // 4. Duplicate Focused(false) -> suppressed; does not re-fire callbacks or close again.
    assert!(!deliver_native_focus(&mut rt, false));
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::None);

    // 5. Reopen Focused(false) before focus -> suppressed.
    assert!(!deliver_native_focus(&mut rt, false));
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::None);

    // 6. Reopen Focused(true) -> delivered.
    assert!(deliver_native_focus(&mut rt, true));
    assert!(rt.window_focused());
    assert_eq!(rt.state.app_focus, [true, false, true]);
    assert_eq!(rt.state.el_focus, [true, false, true]);
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::None);

    // 7. Programmatic close/hide while focused (before any blur arrives) resets tracked focus
    //    state so a replacement/reopened window receiving an initial MapNotify Focused(false)
    //    never blur-closes, and still receives Focused(true) once the WM focuses it.
    rt.keys_lost();
    rt.core_mut().reset_window_focus();
    assert!(!rt.window_focused());
    assert!(!deliver_native_focus(&mut rt, false));
    assert_eq!(rt.state.app_focus, [true, false, true]);
    assert_eq!(rt.state.el_focus, [true, false, true]);
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::None);

    assert!(deliver_native_focus(&mut rt, true));
    assert!(rt.window_focused());
    assert_eq!(rt.state.app_focus, [true, false, true, true]);
    assert_eq!(rt.state.el_focus, [true, false, true, true]);
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::None);

    assert!(deliver_native_focus(&mut rt, false));
    assert!(!rt.window_focused());
    assert_eq!(rt.state.app_focus, [true, false, true, true, false]);
    assert_eq!(rt.state.el_focus, [true, false, true, true, false]);
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::ProgrammaticClose);
}

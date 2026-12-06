use super::*;
use crate::window::DriverBridge;

struct CloseRequestState {
    events: Rc<RefCell<Vec<String>>>,
    dirty: bool,
    prompt_open: bool,
    defer_count: u32,
    copy_on_defer: Option<&'static str>,
    title_on_defer: Option<&'static str>,
}

fn close_request_view(s: &CloseRequestState, _: &mut Cx<CloseRequestState>) -> El {
    if s.prompt_open { el().key("save-prompt") } else { el().key("editor") }
}

fn on_close_request_guard(s: &mut CloseRequestState, tx: &mut Tx) -> crate::CloseResponse {
    s.events.borrow_mut().push("on_close_request".into());
    if s.dirty {
        s.prompt_open = true;
        s.defer_count += 1;
        if let Some(copy) = s.copy_on_defer {
            tx.copy(copy);
        }
        if let Some(title) = s.title_on_defer {
            tx.set_title(title);
        }
        crate::CloseResponse::Defer
    } else {
        crate::CloseResponse::Close
    }
}

fn on_close_guard(s: &mut CloseRequestState, _: &mut Tx) {
    s.events.borrow_mut().push("on_close".into());
}

fn on_quit_guard(s: &mut CloseRequestState, _: &mut Tx) {
    s.events.borrow_mut().push("on_quit".into());
}

/// Simulates `Host::close_requested` + `Host::close` using the real `close_request_core`,
/// `TypedWindowApp`, `Life`, `FirstFrame`, and `clipboard::Client`.
struct GuardedHost {
    app: Box<dyn WindowApp>,
    clipboard: crate::clipboard::Client,
    life: Life,
    first_frame: FirstFrame,
    keep_running: bool,
    ends_app: bool,
    redraws: u32,
    hides: u32,
}

impl GuardedHost {
    fn new(
        dirty: bool,
        with_hook: bool,
        keep_running: bool,
        events: Rc<RefCell<Vec<String>>>,
        mem: &MemoryClipboard,
    ) -> Self {
        let mut rt = Runtime::new(
            CloseRequestState {
                events: events.clone(),
                dirty,
                prompt_open: false,
                defer_count: 0,
                copy_on_defer: Some("unsaved-draft"),
                title_on_defer: Some("Save changes?"),
            },
            close_request_view,
            (200.0, 140.0),
            Env::default(),
        );
        rt.frame(0.0);
        let app = test_app_with_close_request(
            rt,
            with_hook.then_some(on_close_request_guard as fn(&mut CloseRequestState, &mut Tx) -> crate::CloseResponse),
            Some(on_close_guard),
            Some(on_quit_guard),
        );
        let mut clipboard = crate::clipboard::Client::default();
        clipboard.use_memory(mem);
        let mut life = Life::Unopened;
        life.show();
        let mut first_frame = FirstFrame::drawn_notified();
        // Arm a pending reveal so `FirstFrame::hide` would visibly mutate it if called.
        let _ = first_frame.request_reveal(true, false, crate::time::now());
        Self {
            app,
            clipboard,
            life,
            first_frame,
            keep_running,
            ends_app: false,
            redraws: 0,
            hides: 0,
        }
    }

    fn close_requested(&mut self, exiting: bool) -> CloseDecision {
        let closes = self.life.closes(self.keep_running, true);
        let decision = close_request_core(
            &mut *self.app,
            &mut self.clipboard,
            closes,
            exiting,
            &mut self.ends_app,
        );
        match decision {
            CloseDecision::Close => self.close(),
            CloseDecision::Defer => {
                if self.life.shown() {
                    self.redraws += 1;
                }
            }
        }
        decision
    }

    /// Programmatic close (`Tx::close_window`, `AppHandle::close`, `WindowHandle::close`):
    /// bypasses `on_close_request`, mutates `first_frame` / hides, runs `on_close`, and finishes
    /// or hides according to `keep_running`.
    fn shell_step(&mut self) -> ShellCloseAction {
        let action = take_shell_action(self.app.rt_mut());
        match action {
            ShellCloseAction::ProgrammaticClose => self.close(),
            ShellCloseAction::UserCloseRequest => { let _ = self.close_requested(false); }
            ShellCloseAction::Quit(_) | ShellCloseAction::Minimize | ShellCloseAction::None => {}
        }
        action
    }

    fn close(&mut self) {
        self.first_frame.hide();
        if !self.life.closes(self.keep_running, true) { return; }
        let _ = std::mem::take(&mut self.ends_app);
        self.hides += 1;
        self.app.run_on_close();
        self.clipboard.flush_core(self.app.rt_mut());
        if self.keep_running {
            self.life.hide(crate::platform::reopen::stamp);
        } else {
            self.life.finish();
        }
    }
}

impl AnyHost for GuardedHost {
    fn resumed(&mut self, _: &ActiveEventLoop) {}
    fn user_event(&mut self, _: &ActiveEventLoop, _: WakeEvent) {}
    fn owns(&self, _: WindowId) -> bool { false }
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    fn finished(&self) -> bool { self.life.finished() }
    fn keeps_loop(&self) -> bool { true }
    fn quit_hook(&mut self) {
        let _ = quit_hook_core(&mut *self.app, &mut self.clipboard, self.life);
    }
    fn terminate(&mut self) {
        if !self.life.closes(self.keep_running, true) { return; }
        self.life.finish();
        self.app.run_on_close();
        self.clipboard.flush_core(self.app.rt_mut());
    }
}

#[test]
fn close_request_defer_keeps_window_open_commits_tx_and_programmatic_close_bypasses() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let mut host = GuardedHost::new(true, true, false, events.clone(), &mem);
    host.ends_app = true;
    let first_frame_before = host.first_frame;
    assert!(first_frame_before.revealing());

    // Native WindowEvent::CloseRequested while dirty -> Defer.
    assert_eq!(host.close_requested(false), CloseDecision::Defer);
    assert!(host.life.shown(), "Defer must keep Life::Shown");
    assert!(!host.life.finished(), "Defer must not finish the host");
    assert_eq!(host.first_frame, first_frame_before, "Defer must not mutate FirstFrame");
    assert_eq!(host.hides, 0, "Defer must not hide the window");
    assert!(!host.ends_app, "Defer must clear ends_app so later closes don't reuse stale fast-exit state");
    assert_eq!(host.redraws, 1, "Defer schedules a redraw to paint the confirmation dialog");
    assert!(host.app.rt().needs_commit(), "state updates in on_close_request mark the view dirty");
    assert_eq!(host.app.rt_mut().host.window_title.take_change(), Some("Save changes?"));
    assert_eq!(mem.text().as_deref().map(String::as_str), Some("unsaved-draft"), "clipboard flushes on Defer");
    assert_eq!(*events.borrow(), vec!["on_close_request"], "on_close must not run on Defer");

    // Next frame commits the deferred dialog into the live tree.
    host.app.frame(0.0);
    assert!(host.app.rt().find("save-prompt").is_some());

    // cleanup_hosts keeps the event loop alive while the window stays open.
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
    let mut display_close = vec![log_display_close(&events, "main")];
    let mut quit_state = QuitState::Running;
    assert!(!cleanup_hosts(&mut hosts, &mut display_close, true, false, false, step_quit(&mut quit_state)));
    assert_eq!(*events.borrow(), vec!["on_close_request"]);
    assert_eq!(display_close.len(), 1);

    // User cancels and presses Close again -> on_close_request runs a second time.
    let mut host = GuardedHost::new(true, true, false, events.clone(), &mem);
    assert_eq!(host.close_requested(false), CloseDecision::Defer);
    assert_eq!(host.close_requested(false), CloseDecision::Defer);
    assert_eq!(host.redraws, 2);

    // User confirms via programmatic close (Tx::close_window / AppHandle::close / WindowHandle::close):
    // bypasses on_close_request and completes through on_close once.
    events.borrow_mut().clear();
    host.close();
    assert!(host.life.finished());
    assert!(!host.first_frame.revealing(), "actual close hides FirstFrame");
    assert_eq!(*events.borrow(), vec!["on_close"], "programmatic close bypasses on_close_request");

    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
    let mut display_close = vec![log_display_close(&events, "main")];
    let mut quit_state = QuitState::Running;
    assert!(cleanup_hosts(&mut hosts, &mut display_close, true, false, false, step_quit(&mut quit_state)));
    assert_eq!(*events.borrow(), vec!["on_close", "on_quit", "main:on_display_close"]);
}

#[test]
fn close_request_close_and_default_no_hook_proceed_through_on_close() {
    // 1. Registered hook returning CloseResponse::Close proceeds to on_close and preserves ends_app.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut host = GuardedHost::new(false, true, false, events.clone(), &mem);
        host.ends_app = true;
        let decision = close_request_core(&mut *host.app, &mut host.clipboard, true, false, &mut host.ends_app);
        assert_eq!(decision, CloseDecision::Close);
        assert!(host.ends_app, "CloseResponse::Close preserves ends_app for Host::close");
        host.close();
        assert!(host.life.finished());
        assert_eq!(*events.borrow(), vec!["on_close_request", "on_close"]);
    }

    // 2. Default (no hook registered) performs no update transaction and closes as before.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut host = GuardedHost::new(true, false, false, events.clone(), &mem);
        host.ends_app = true;
        assert!(!host.app.rt().needs_commit());
        let decision = close_request_core(&mut *host.app, &mut host.clipboard, true, false, &mut host.ends_app);
        assert_eq!(decision, CloseDecision::Close);
        assert!(host.ends_app, "default no-hook preserves ends_app");
        assert!(!host.app.rt().needs_commit(), "default no-hook runs no update transaction");
        host.close();
        assert!(host.life.finished());
        assert_eq!(*events.borrow(), vec!["on_close"]);
    }
}

#[test]
fn close_request_bypassed_when_exiting_terminating_or_already_closed_and_works_with_keep_running() {
    // 1. Exiting loop bypasses on_close_request even when dirty.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut host = GuardedHost::new(true, true, false, events.clone(), &mem);
        assert_eq!(host.close_requested(true), CloseDecision::Close);
        assert!(host.life.finished());
        assert_eq!(*events.borrow(), vec!["on_close"], "exiting loop skips on_close_request");
    }

    // 2. OS teardown (terminate) bypasses on_close_request and runs on_close.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut host = GuardedHost::new(true, true, false, events.clone(), &mem);
        host.terminate();
        assert!(host.life.finished());
        assert_eq!(*events.borrow(), vec!["on_close"], "terminate skips on_close_request");
    }

    // 3. keep_running window: Defer keeps it Shown; Close hides it; once Hidden, CloseRequested skips hook.
    {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let mut host = GuardedHost::new(true, true, true, events.clone(), &mem);
        assert_eq!(host.close_requested(false), CloseDecision::Defer);
        assert!(host.life.shown(), "keep_running Defer keeps window shown");
        assert_eq!(*events.borrow(), vec!["on_close_request"]);

        // Programmatic close hides keep_running window without re-asking on_close_request.
        host.close();
        assert!(matches!(host.life, Life::Hidden { .. }));
        assert_eq!(*events.borrow(), vec!["on_close_request", "on_close"]);

        // Already-hidden keep_running window has closes() == false -> hook does not run.
        assert_eq!(host.close_requested(false), CloseDecision::Close);
        assert_eq!(*events.borrow(), vec!["on_close_request", "on_close"]);
    }
}

#[test]
fn exiting_cancels_wayland_drag_and_tears_down_proxies_with_on_display_close_before_display_closes() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let host = GuardedHost::new(false, false, false, events.clone(), &mem);
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(host))];
    let mut display_close = vec![log_display_close(&events, "main")];
    let mut quit_state = QuitState::Running;
    let step = exiting_hosts(
        &mut hosts,
        &mut display_close,
        ExitFlags {
            has_startup_error: false,
            has_display_error: false,
            loop_exiting: false,
            quitting: false,
            fast_exit: false,
        },
        step_quit(&mut quit_state),
    );
    assert_eq!(step, ExitStep::Orderly { relaunch: false });
    let ev_platform = events.clone();
    finish_orderly_exiting(
        &mut hosts,
        false,
        || {},
        move || ev_platform.borrow_mut().push("wayland_drop_shutdown".into()),
        || {},
        || {},
    );
    assert!(hosts.is_empty(), "all hosts (and their Wayland DropTarget/SerialGuard) dropped before display close");
    let log = events.borrow();
    let close_pos = log.iter().position(|e| e == "on_close").expect("on_close ran");
    let display_close_pos = log.iter().position(|e| e == "main:on_display_close").expect("on_display_close ran");
    let shutdown_pos = log.iter().position(|e| e == "wayland_drop_shutdown").expect("shutdown ran");
    assert!(close_pos < display_close_pos, "terminate/close runs before on_display_close: {:?}", *log);
    assert!(display_close_pos < shutdown_pos, "on_display_close runs before final platform shutdown: {:?}", *log);
}

#[test]
fn unhandled_cmd_w_asks_on_close_request_before_closing() {
    use crate::runtime::Unhandled;
    use crate::{Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode as Code};

    let cmd = Mods { cmd: true, ..Mods::default() };
    let send_cmd_w = |host: &mut GuardedHost| {
        host.app.with_driver(&mut |rt, app| {
            rt.physical_then(
                app,
                PhysicalInput::Key { key: Code::KeyW, mods: cmd, pressed: true, repeat: false, text: None, consumed_mods: Default::default() },
                Some(KeyEvent { key: Key::Command('w'), mods: cmd }),
                None,
                Some(Unhandled::Close),
            );
        });
        host.app.frame(0.0);
        host.shell_step()
    };

    // 1. Dirty window with on_close_request returning Defer stays open and mounts the prompt.
    let events = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let mut host = GuardedHost::new(true, true, false, events.clone(), &mem);
    assert_eq!(send_cmd_w(&mut host), ShellCloseAction::UserCloseRequest);
    assert!(host.life.shown(), "unhandled Cmd+W must keep window open when on_close_request returns Defer");
    assert_eq!(*events.borrow(), vec!["on_close_request"]);
    host.app.frame(0.0);
    assert!(host.app.rt().find("save-prompt").is_some());

    // 2. Clean window (CloseResponse::Close) and unregistered window close through on_close.
    for with_hook in [true, false] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut host = GuardedHost::new(false, with_hook, false, events.clone(), &mem);
        assert_eq!(send_cmd_w(&mut host), ShellCloseAction::UserCloseRequest);
        assert!(host.life.finished());
        let expected = if with_hook { vec!["on_close_request", "on_close"] } else { vec!["on_close"] };
        assert_eq!(*events.borrow(), expected);
    }
}

#[test]
fn assistive_click_on_custom_close_button_asks_on_close_request_before_closing() {
    let mem = crate::clipboard::memory();

    // 1. Dirty window with on_close_request returning Defer stays open and mounts the prompt.
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut host = GuardedHost::new(true, true, false, events.clone(), &mem);
    host.app.rt_mut().set_caption(Some(crate::titlebar::Caption::new(36.0)));
    host.app.frame(0.0);
    assert!(
        host.app.rt_mut().accessibility_action("rune-caption-close", accesskit::Action::Click, None),
        "custom close button must accept AccessKit Click",
    );
    host.app.frame(0.0);
    assert_eq!(host.shell_step(), ShellCloseAction::UserCloseRequest);
    assert!(host.life.shown(), "assistive Click on custom close button must keep window open on Defer");
    assert_eq!(*events.borrow(), vec!["on_close_request"]);
    host.app.frame(0.0);
    assert!(host.app.rt().find("save-prompt").is_some());

    // 2. Clean window (CloseResponse::Close) and unregistered window close through on_close.
    for with_hook in [true, false] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut host = GuardedHost::new(false, with_hook, false, events.clone(), &mem);
        host.app.rt_mut().set_caption(Some(crate::titlebar::Caption::new(36.0)));
        host.app.frame(0.0);
        assert!(host.app.rt_mut().accessibility_action("rune-caption-close", accesskit::Action::Click, None));
        host.app.frame(0.0);
        assert_eq!(host.shell_step(), ShellCloseAction::UserCloseRequest);
        assert!(host.life.finished());
        let expected = if with_hook { vec!["on_close_request", "on_close"] } else { vec!["on_close"] };
        assert_eq!(*events.borrow(), expected);
    }

    // 3. Precedence: Quit > programmatic Shell::Close (bypasses hook) > UserCloseRequest > Minimize.
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 100.0), Env::default());
    rt.update(|_, tx| { tx.minimize(); tx.request_user_close(); });
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::UserCloseRequest);
    rt.update(|_, tx| { tx.request_user_close(); tx.close_window(); });
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::ProgrammaticClose);
    rt.update(|_, tx| { tx.request_user_close(); tx.close_window(); tx.quit(); });
    assert_eq!(take_shell_action(rt.core_mut()), ShellCloseAction::Quit(crate::quit::After::Exit));
}

#[test]
fn orderly_exiting_hides_and_drops_hosts_and_removes_trays_before_warmup_wait() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mem = crate::clipboard::memory();
    let main_host = TestHost::new("main", true, events.clone(), &mem, None).with_drop_log();
    let overlay_host = TestHost::new("overlay", false, events.clone(), &mem, None).with_drop_log();
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(main_host)), Some(Box::new(overlay_host))];
    let mut display_close = vec![log_display_close(&events, "main")];
    let mut quit_state = QuitState::Quitting { hooks: crate::quit::Hooks::Owed, after: crate::quit::After::Exit, reason: crate::QuitReason::User };

    let step = exiting_hosts(
        &mut hosts,
        &mut display_close,
        ExitFlags {
            has_startup_error: false,
            has_display_error: false,
            loop_exiting: true,
            quitting: true,
            fast_exit: false,
        },
        step_quit(&mut quit_state),
    );
    assert_eq!(step, ExitStep::Orderly { relaunch: false });

    finish_orderly_exiting(
        &mut hosts,
        false,
        || events.borrow_mut().push("tray:remove_all".into()),
        || events.borrow_mut().push("platform:shutdown".into()),
        || events.borrow_mut().push("relaunch:spawn".into()),
        || events.borrow_mut().push("instance:exited".into()),
    );
    assert!(hosts.is_empty(), "all window and overlay hosts must be dropped before warm-up wait");

    // Only after exiting finishes and run_app returns does shutdown_prewarm() wait.
    events.borrow_mut().push("warm:shutdown_wait".into());

    assert_eq!(
        *events.borrow(),
        vec![
            "main:vanish",
            "overlay:vanish",
            "main:on_quit",
            "overlay:on_quit",
            "main:on_display_close",
            "main:drop",
            "overlay:drop",
            "tray:remove_all",
            "platform:shutdown",
            "instance:exited",
            "warm:shutdown_wait",
        ],
        "every window, overlay, and tray icon must be hidden/removed before shutdown_prewarm waits",
    );
}

#[test]
fn display_queue_watches_stop_and_drop_strictly_before_on_display_close_on_every_exit() {
    use crate::window::display_queue;
    struct DropLog { events: Rc<RefCell<Vec<String>>>, label: &'static str }
    impl Drop for DropLog {
        fn drop(&mut self) { self.events.borrow_mut().push(self.label.into()); }
    }
    let attach_watch = |events: &Rc<RefCell<Vec<String>>>| {
        display_queue::stop_all();
        display_queue::reset_closed();
        let log = DropLog { events: events.clone(), label: "watch:drop" };
        display_queue::watch_display_queue(move || { let _ = &log; true }, || {})
    };
    // 1. Normal last-window close (orderly and fast_exit).
    for fast_exit in [false, true] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let _watch = attach_watch(&events);
        let mut main = TestHost::new("main", true, events.clone(), &mem, None).with_drop_log();
        main.close();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(main))];
        let mut hooks = vec![log_display_close(&events, "main")];
        let mut q = QuitState::Running;
        assert!(cleanup_hosts(&mut hosts, &mut hooks, true, false, fast_exit, step_quit(&mut q)));
        let expected = if fast_exit {
            vec!["main:on_close", "main:on_quit", "watch:drop", "main:on_display_close"]
        } else {
            vec!["main:on_close", "main:on_quit", "watch:drop", "main:on_display_close", "main:drop"]
        };
        assert_eq!(*events.borrow(), expected, "fast_exit={fast_exit}");
        assert!(!display_queue::has_watches());
    }
    // 2. App quit, OS quit, and error exits via exiting_hosts.
    for (label, flags, expected) in [
        (
            "app_quit",
            ExitFlags { has_startup_error: false, has_display_error: false, loop_exiting: true, quitting: true, fast_exit: false },
            vec!["main:vanish", "main:on_quit", "watch:drop", "main:on_display_close"],
        ),
        (
            "os_quit",
            ExitFlags { has_startup_error: false, has_display_error: false, loop_exiting: false, quitting: false, fast_exit: false },
            vec!["main:vanish", "main:on_quit", "main:on_close", "watch:drop", "main:on_display_close"],
        ),
        (
            "display_error",
            ExitFlags { has_startup_error: false, has_display_error: true, loop_exiting: true, quitting: false, fast_exit: false },
            vec!["watch:drop", "main:on_display_close"],
        ),
    ] {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mem = crate::clipboard::memory();
        let _watch = attach_watch(&events);
        let main = TestHost::new("main", true, events.clone(), &mem, None).with_drop_log();
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(main))];
        let mut hooks = vec![log_display_close(&events, "main")];
        let mut q = QuitState::Running;
        let _ = exiting_hosts(&mut hosts, &mut hooks, flags, step_quit(&mut q));
        assert_eq!(*events.borrow(), expected, "{label}");
        assert!(!display_queue::has_watches());
        assert!(hosts[0].is_some(), "{label}: host drops after on_display_close");
    }
    display_queue::reset_closed();
}

#[test]
fn windows_alt_f4_fallback_resolution_matches_platform_and_modifiers() {
    use crate::window::host::events::{is_windows_close_chord, resolve_window_key_fallback};
    use crate::runtime::Unhandled;
    use crate::{Key, KeyEvent, Mods};

    let alt = Mods { alt: true, ..Mods::default() };
    let alt_f4 = KeyEvent { key: Key::Function(4), mods: alt };
    assert!(is_windows_close_chord(&alt_f4));

    // Windows + closable window => Close (even without WS_SYSMENU, e.g. fullscreen/borderless).
    assert!(matches!(
        resolve_window_key_fallback(Some(&alt_f4), true, true, true),
        Some(Unhandled::Close)
    ));
    assert!(matches!(
        resolve_window_key_fallback(Some(&alt_f4), true, true, false),
        Some(Unhandled::Close)
    ));

    // Close button disabled or non-Windows => no Close fallback.
    assert!(resolve_window_key_fallback(Some(&alt_f4), true, false, true).is_none());
    assert!(resolve_window_key_fallback(Some(&alt_f4), false, true, true).is_none());
    assert!(resolve_window_key_fallback(None, true, true, true).is_none());

    // Extra modifiers or other keys never trigger Close.
    for other in [
        KeyEvent { key: Key::Function(4), mods: Mods::default() },
        KeyEvent { key: Key::Function(4), mods: Mods { alt: true, shift: true, ..Mods::default() } },
        KeyEvent { key: Key::Function(4), mods: Mods { alt: true, ctrl: true, cmd: true, ..Mods::default() } },
        KeyEvent { key: Key::Function(4), mods: Mods { alt: true, logo: true, ..Mods::default() } },
        KeyEvent { key: Key::Function(5), mods: alt },
    ] {
        assert!(!is_windows_close_chord(&other), "unexpected close chord: {other:?}");
        assert!(resolve_window_key_fallback(Some(&other), true, true, true).is_none(), "{other:?}");
    }

    // Alt+Space still resolves to WindowMenu when the window has a system menu (off macOS/iOS).
    let alt_space = KeyEvent { key: Key::Text(" ".into()), mods: alt };
    let expected_menu = !cfg!(any(target_os = "macos", target_os = "ios"));
    assert_eq!(
        matches!(resolve_window_key_fallback(Some(&alt_space), true, true, true), Some(Unhandled::WindowMenu)),
        expected_menu,
    );
    assert!(resolve_window_key_fallback(Some(&alt_space), true, true, false).is_none());
}

#[test]
fn windows_alt_f4_claimed_keeps_window_open_unclaimed_closes_and_wm_close_still_works() {
    use crate::window::host::events::resolve_window_key_fallback;
    use crate::input::host_events::{KeyInput, keyboard_core};
    use crate::{Key, KeyEvent, KeyFallback, Mods, PhysicalInput, PhysicalKeyCode as Code};

    struct ConsoleState {
        events: Rc<RefCell<Vec<String>>>,
        seen: Rc<RefCell<Vec<(bool, bool, Option<KeyFallback>)>>>,
        claim_physical: bool,
        claim_logical: bool,
        dirty: bool,
        prompt_open: bool,
    }

    fn view(s: &ConsoleState, _: &mut Cx<ConsoleState>) -> El {
        if s.prompt_open {
            return el().key("save-prompt");
        }
        el().key("console")
            .focusable(true)
            .on_physical_input(|s: &mut ConsoleState, ev, tx| {
                if let PhysicalInput::Key { key: Code::F4, pressed, repeat, .. } = ev {
                    s.seen.borrow_mut().push((*pressed, *repeat, tx.key_fallback()));
                    return s.claim_physical;
                }
                false
            })
            .on_key(|s: &mut ConsoleState, ev, tx| {
                if ev.key == Key::Function(4) && ev.mods.alt && s.claim_logical {
                    assert_eq!(tx.key_fallback(), Some(KeyFallback::Close));
                    s.events.borrow_mut().push("logical_claimed".into());
                    return true;
                }
                false
            })
    }

    fn close_req(s: &mut ConsoleState, _: &mut Tx) -> crate::CloseResponse {
        s.events.borrow_mut().push("on_close_request".into());
        if s.dirty {
            s.prompt_open = true;
            crate::CloseResponse::Defer
        } else {
            crate::CloseResponse::Close
        }
    }

    fn on_close(s: &mut ConsoleState, _: &mut Tx) {
        s.events.borrow_mut().push("on_close".into());
    }

    let make_host = |claim_physical: bool, claim_logical: bool, dirty: bool, with_hook: bool| {
        let events = Rc::new(RefCell::new(Vec::<String>::new()));
        let seen = Rc::new(RefCell::new(Vec::<(bool, bool, Option<KeyFallback>)>::new()));
        let mem = crate::clipboard::memory();
        let mut rt = Runtime::new(
            ConsoleState { events: events.clone(), seen: seen.clone(), claim_physical, claim_logical, dirty, prompt_open: false },
            view,
            (200.0, 140.0),
            Env::default(),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("console", false));
        rt.frame(0.0);
        assert!(rt.has_focus());
        let app = test_app_with_close_request(
            rt,
            with_hook.then_some(close_req as fn(&mut ConsoleState, &mut Tx) -> crate::CloseResponse),
            Some(on_close),
            None,
        );
        let mut clipboard = crate::clipboard::Client::default();
        clipboard.use_memory(&mem);
        let mut life = Life::Unopened;
        life.show();
        let host = GuardedHost {
            app,
            clipboard,
            life,
            first_frame: FirstFrame::drawn_notified(),
            keep_running: false,
            ends_app: false,
            redraws: 0,
            hides: 0,
        };
        (host, events, seen)
    };

    let send_alt_f4 = |host: &mut GuardedHost, pressed: bool, repeat: bool| {
        let alt = Mods { alt: true, ..Mods::default() };
        let mut logical = pressed.then_some(KeyEvent { key: Key::Function(4), mods: alt });
        let mut unhandled = resolve_window_key_fallback(logical.as_ref(), true, true, true);
        host.app.with_driver(&mut |rt, app| {
            let queued = keyboard_core(
                rt,
                app,
                KeyInput {
                    physical: Some(Code::F4),
                    logical: logical.take(),
                    base: None,
                    mods: alt,
                    pressed,
                    repeat,
                    unhandled: unhandled.take(),
                    text: None,
                    consumed_mods: Default::default(),
                },
            );
            assert!(queued || !pressed);
        });
        host.app.frame(0.0);
        host.shell_step()
    };

    // 1. Focused element claiming Alt+F4 in on_physical_input sees KeyFallback::Close and keeps window open.
    let (mut host, events, seen) = make_host(true, false, false, true);
    assert_eq!(send_alt_f4(&mut host, true, false), ShellCloseAction::None);
    assert_eq!(send_alt_f4(&mut host, true, true), ShellCloseAction::None);
    assert_eq!(send_alt_f4(&mut host, false, false), ShellCloseAction::None);
    assert!(host.life.shown());
    assert!(events.borrow().is_empty());
    assert_eq!(
        *seen.borrow(),
        vec![
            (true, false, Some(KeyFallback::Close)),
            (true, true, None),
            (false, false, None),
        ]
    );
    // Normal WM_CLOSE / titlebar X / SC_CLOSE (Host::close_requested) still closes even when keys are claimed.
    assert_eq!(host.close_requested(false), CloseDecision::Close);
    assert!(host.life.finished());
    assert_eq!(*events.borrow(), vec!["on_close_request", "on_close"]);

    // 2. Logical on_key claiming Alt+F4 also receives KeyFallback::Close and suppresses close.
    let (mut host, events, seen) = make_host(false, true, false, true);
    assert_eq!(send_alt_f4(&mut host, true, false), ShellCloseAction::None);
    assert!(host.life.shown());
    assert_eq!(*seen.borrow(), vec![(true, false, Some(KeyFallback::Close))]);
    assert_eq!(*events.borrow(), vec!["logical_claimed"]);

    // 3. Unclaimed Alt+F4 on a dirty window invokes on_close_request once (Defer); repeat does not re-fire.
    let (mut host, events, seen) = make_host(false, false, true, true);
    assert_eq!(send_alt_f4(&mut host, true, true), ShellCloseAction::None);
    assert_eq!(send_alt_f4(&mut host, false, false), ShellCloseAction::None);
    assert!(events.borrow().is_empty(), "repeat and release must not close");
    assert_eq!(send_alt_f4(&mut host, true, false), ShellCloseAction::UserCloseRequest);
    assert!(host.life.shown());
    assert_eq!(*events.borrow(), vec!["on_close_request"]);
    assert_eq!(
        *seen.borrow(),
        vec![
            (true, true, None),
            (false, false, None),
            (true, false, Some(KeyFallback::Close)),
        ]
    );
    host.app.frame(0.0);
    assert!(host.app.rt().find("save-prompt").is_some());

    // 4. Unclaimed Alt+F4 on clean or unguarded windows closes through on_close.
    for with_hook in [true, false] {
        let (mut host, events, _) = make_host(false, false, false, with_hook);
        assert_eq!(send_alt_f4(&mut host, true, false), ShellCloseAction::UserCloseRequest);
        assert!(host.life.finished());
        let expected = if with_hook { vec!["on_close_request", "on_close"] } else { vec!["on_close"] };
        assert_eq!(*events.borrow(), expected);
    }
}

#[test]
fn vendored_winit_delivers_windows_alt_f4_and_patch_stays_in_sync() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let kb = std::fs::read_to_string(manifest.join("../../vendor/winit/src/platform_impl/windows/keyboard.rs"))
        .expect("read vendor/winit windows/keyboard.rs");
    assert!(
        !kb.contains("Don't dispatch Alt+F4 to the application"),
        "vendor/winit windows/keyboard.rs must dispatch Alt+F4 instead of dropping it",
    );
    let el = std::fs::read_to_string(manifest.join("../../vendor/winit/src/platform_impl/windows/event_loop.rs"))
        .expect("read vendor/winit windows/event_loop.rs");
    assert!(
        el.contains("should_def_window_proc_syskeydown(wparam)"),
        "vendor/winit windows/event_loop.rs must skip DefWindowProcW for WM_SYSKEYDOWN(VK_F4)",
    );
    let patch = std::fs::read_to_string(manifest.join("../../vendor/winit.patch"))
        .expect("read vendor/winit.patch");
    for needle in [
        "should_def_window_proc_syskeydown",
        "-                        // Don't dispatch Alt+F4 to the application.",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves Alt+F4 delivery",
        );
    }
}

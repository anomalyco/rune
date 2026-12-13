//! Cross-platform host tests for `App::on_quit_request` and `QuitResponse`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::clipboard::Client as ClipboardClient;
use crate::el::{El, Tx, el};
use crate::quit::{self, After, Event, Loop, State};
use crate::quit::request::{ConsentAction, ConsentEffect, ConsentEvent, MacReply, QuitConsentState, ReplyDecision, step as request_step};
use crate::runtime::{Cx, Env, Runtime};
use crate::window::app_events::{quit_hosts, quit_request_hosts};
use crate::window::host::app::{WindowApp, test_app_with_requests};
use crate::window::host::lifecycle::{ShellCloseAction, quit_request_core, take_shell_action};
use crate::window::state::Life;

fn shown_life() -> Life {
    let mut life = Life::Unopened;
    life.show();
    life
}
use crate::{App, AppSpec, QuitReason, QuitResponse};

struct QuitHostState {
    name: &'static str,
    dirty: bool,
    prompt: bool,
    copy_text: Option<&'static str>,
    quit_in_hook: bool,
    events: Rc<RefCell<Vec<String>>>,
}

fn quit_view(_: &QuitHostState, _: &mut Cx<QuitHostState>) -> El { el() }

fn on_quit_request_guard(s: &mut QuitHostState, tx: &mut Tx) -> QuitResponse {
    s.events.borrow_mut().push(format!("{}:on_quit_request", s.name));
    if let Some(text) = s.copy_text {
        tx.copy(text);
    }
    if s.quit_in_hook {
        tx.quit();
    }
    if s.dirty {
        s.prompt = true;
        QuitResponse::Defer
    } else {
        QuitResponse::Quit
    }
}

fn on_quit_guard(s: &mut QuitHostState, _: &mut Tx) {
    s.events.borrow_mut().push(format!("{}:on_quit", s.name));
}

struct MockQuitHost {
    app: Box<dyn WindowApp>,
    clipboard: ClipboardClient,
    life: Life,
    is_overlay: bool,
    redraws: u32,
    wakes: u32,
}

impl MockQuitHost {
    fn new(
        name: &'static str,
        dirty: bool,
        with_hook: bool,
        life: Life,
        events: Rc<RefCell<Vec<String>>>,
    ) -> Self {
        let rt = Runtime::new(
            QuitHostState { name, dirty, prompt: false, copy_text: None, quit_in_hook: false, events },
            quit_view,
            (200.0, 120.0),
            Env::default(),
        );
        let app = test_app_with_requests(
            rt,
            None,
            with_hook.then_some(on_quit_request_guard as fn(&mut QuitHostState, &mut Tx) -> QuitResponse),
            None,
            Some(on_quit_guard),
        );
        Self { app, clipboard: ClipboardClient::default(), life, is_overlay: false, redraws: 0, wakes: 0 }
    }

    fn overlay() -> Self {
        let mut h = Self::new("overlay", true, false, shown_life(), Rc::new(RefCell::new(Vec::new())));
        h.is_overlay = true;
        h
    }

    fn ask_quit_request(&mut self, exiting: bool) -> Option<QuitResponse> {
        if self.is_overlay {
            return None;
        }
        let resp = quit_request_core(&mut *self.app, &mut self.clipboard, self.life.finished(), exiting, QuitReason::User)?;
        if resp == QuitResponse::Defer && !self.life.finished() && !exiting {
            if self.life.shown() {
                self.redraws += 1;
            } else {
                self.wakes += 1;
            }
        }
        Some(resp)
    }
}

#[test]
fn quit_request_hosts_asks_in_order_short_circuits_on_defer_and_skips_overlays_and_finished() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut hosts: Vec<Option<Box<MockQuitHost>>> = vec![
        Some(Box::new(MockQuitHost::new("finished", true, true, Life::Finished, events.clone()))),
        Some(Box::new(MockQuitHost::overlay())),
        Some(Box::new(MockQuitHost::new("clean-shown", false, true, shown_life(), events.clone()))),
        Some(Box::new(MockQuitHost::new("dirty-hidden", true, true, Life::Hidden { at: 0 }, events.clone()))),
        Some(Box::new(MockQuitHost::new("windowless-after", true, true, Life::Unopened, events.clone()))),
    ];

    // Hidden keep_running host defers -> short-circuits before windowless-after; finished & overlay skipped.
    let allow = quit_request_hosts(&mut hosts, |h| h.ask_quit_request(false), |h| h.life.finished());
    assert!(!allow, "dirty hidden host must defer the quit");
    assert_eq!(
        *events.borrow(),
        vec!["clean-shown:on_quit_request", "dirty-hidden:on_quit_request"],
        "must ask in registration order, skip finished/overlay, and short-circuit on Defer",
    );
    assert_eq!(hosts[3].as_ref().unwrap().wakes, 1, "hidden host schedules pending wakes on Defer");
    assert!(!quit::quitting(), "Defer must leave rune::quitting() false");

    // When all live hosts return Quit (shown, hidden keep_running, windowless), quit is allowed.
    events.borrow_mut().clear();
    let mut all_clean: Vec<Option<Box<MockQuitHost>>> = vec![
        Some(Box::new(MockQuitHost::new("shown", false, true, shown_life(), events.clone()))),
        Some(Box::new(MockQuitHost::new("hidden", false, true, Life::Hidden { at: 0 }, events.clone()))),
        Some(Box::new(MockQuitHost::new("windowless", false, true, Life::Unopened, events.clone()))),
    ];
    let allow = quit_request_hosts(&mut all_clean, |h| h.ask_quit_request(false), |h| h.life.finished());
    assert!(allow, "when all live hosts return Quit, quit is allowed");
    assert_eq!(
        *events.borrow(),
        vec!["shown:on_quit_request", "hidden:on_quit_request", "windowless:on_quit_request"],
    );
}

#[test]
fn quit_request_defer_flushes_clipboard_requests_redraw_and_leaves_quitting_false() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        QuitHostState {
            name: "doc",
            dirty: true,
            prompt: false,
            copy_text: Some("draft backup"),
            quit_in_hook: false,
            events: events.clone(),
        },
        quit_view,
        (200.0, 120.0),
        Env::default(),
    );
    rt.frame(0.0);
    let mut app = test_app_with_requests(
        rt,
        None,
        Some(on_quit_request_guard),
        None,
        Some(on_quit_guard),
    );
    let mem = crate::clipboard::memory();
    let mut clipboard = ClipboardClient::default();
    clipboard.use_memory(&mem);
    let decision = quit_request_core(&mut *app, &mut clipboard, false, false, QuitReason::User);
    assert_eq!(decision, Some(QuitResponse::Defer));
    assert!(app.rt().needs_commit(), "state updates in on_quit_request mark the view dirty for redraw");
    assert_eq!(mem.text().as_deref().map(String::as_str), Some("draft backup"), "clipboard.flush_core flushed the copy request");
    assert_eq!(*events.borrow(), vec!["doc:on_quit_request"], "on_quit must not run on Defer");
    assert!(!quit::quitting());

    // Exiting loop bypasses on_quit_request completely.
    events.borrow_mut().clear();
    assert_eq!(quit_request_core(&mut *app, &mut clipboard, false, true, QuitReason::User), None);
    assert!(events.borrow().is_empty());
}

#[test]
fn programmatic_quit_relaunch_and_last_window_close_bypass_on_quit_request_and_preserve_relaunch() {
    // 1. Tx::quit inside on_quit_request produces ShellCloseAction::Quit(After::Exit) and
    //    upgrades an in-flight Asking state to ReplyQueued { allow: true }.
    let events = Rc::new(RefCell::new(Vec::new()));
    let rt = Runtime::new(
        QuitHostState {
            name: "doc",
            dirty: true,
            prompt: false,
            copy_text: None,
            quit_in_hook: true,
            events: events.clone(),
        },
        quit_view,
        (200.0, 120.0),
        Env::default(),
    );
    let mut app = test_app_with_requests(rt, None, Some(on_quit_request_guard), None, Some(on_quit_guard));
    let mut clipboard = ClipboardClient::default();
    let mut req_state = QuitConsentState::Idle;
    let _ = request_step(&mut req_state, ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User });
    let decision = quit_request_core(&mut *app, &mut clipboard, false, false, QuitReason::User);
    assert_eq!(decision, Some(QuitResponse::Defer));
    assert_eq!(take_shell_action(app.rt_mut()), ShellCloseAction::Quit(After::Exit));
    let prog: Vec<_> = request_step(&mut req_state, ConsentEvent::ProgrammaticQuit { after: After::Exit }).into_iter().collect();
    assert_eq!(
        prog,
        vec![
            ConsentEffect::ExecuteAction { reason: QuitReason::User, action: ConsentAction::Exit },
            ConsentEffect::ScheduleMacReply,
            ConsentEffect::SuppressExit,
        ],
    );
    // Decided(false) from the Defer return cannot downgrade the upgraded YES reply.
    assert!(request_step(&mut req_state, ConsentEvent::Decided { allow: false }).into_iter().next().is_none());
    let flush: Vec<_> = request_step(&mut req_state, ConsentEvent::FlushReply { loop_state: Loop::Idle }).into_iter().collect();
    assert_eq!(flush, vec![ConsentEffect::SendMacReply { decision: ReplyDecision::Allow(QuitReason::User) }]);
    assert_eq!(MacReply::None, MacReply::None);

    // 2. AppHandle::quit / AppHandle::relaunch record requests.quit directly (never calling on_quit_request),
    //    and quit::step preserves After::Relaunch when a subsequent Exit start arrives.
    let app_for_handle = App::new(AppSpec::new("h", (100.0, 100.0), || (), |_, _| el()))
        .on_quit_request(|_, _| panic!("AppHandle::relaunch must never invoke on_quit_request"));
    let handle = app_for_handle.handle();
    handle.relaunch();
    let (_, _, shared, _) = app_for_handle.into_parts(None);
    let reqs = shared.drain(|_| {});
    assert_eq!(reqs.quit, Some(After::Relaunch));
    let mut qstate = State::Running;
    let (next, _) = quit::step(qstate, Event::Start { ending: false, after: After::Relaunch, reason: QuitReason::User });
    qstate = next;
    let (next, _) = quit::step(qstate, Event::Start { ending: false, after: After::Exit, reason: QuitReason::Unknown });
    qstate = next;
    let (next, effects) = quit::step(qstate, Event::Exited);
    assert_eq!(next, State::Done { reason: QuitReason::User });
    assert_eq!(effects, vec![quit::Effect::Relaunch], "After::Relaunch survives Reply(YES)'s Exit start");

    // 3. quit_hosts (last-window exit / direct quit) runs on_quit without invoking on_quit_request.
    let mut host_list: Vec<Option<Box<dyn crate::window::AnyHost>>> = Vec::new();
    let mut qs = State::Running;
    let _ = quit_hosts(&mut host_list, false, false, false, QuitReason::User, |ev| {
        let (n, eff) = quit::step(qs, ev);
        qs = n;
        eff
    });
    assert!(matches!(qs, State::Quitting { hooks: quit::Hooks::Ran, after: After::Exit, reason: QuitReason::User }));
}

#[test]
fn close_and_quit_hooks_observe_confirmed_tx_window_maximized() {
    let seen = Rc::new(RefCell::new(Vec::<(&'static str, bool)>::new()));
    let mut rt = Runtime::new(seen.clone(), |_, _| el(), (200.0, 120.0), Env::new(true, 1.0));
    rt.set_maximized(true);
    let mut app = test_app_with_requests(
        rt,
        Some(|log, tx| {
            log.borrow_mut().push(("on_close_request", tx.window_maximized()));
            crate::CloseResponse::Close
        }),
        Some(|log, tx| {
            log.borrow_mut().push(("on_quit_request", tx.window_maximized()));
            QuitResponse::Quit
        }),
        Some(|log, tx| log.borrow_mut().push(("on_close", tx.window_maximized()))),
        Some(|log, tx| log.borrow_mut().push(("on_quit", tx.window_maximized()))),
    );
    assert_eq!(app.run_on_close_request(), Some(crate::CloseResponse::Close));
    assert_eq!(app.run_on_quit_request(QuitReason::User), Some(QuitResponse::Quit));
    app.run_on_close();
    assert!(app.run_on_quit());
    assert_eq!(
        *seen.borrow(),
        vec![
            ("on_close_request", true),
            ("on_quit_request", true),
            ("on_close", true),
            ("on_quit", true),
        ],
    );

    // Clearing maximized state is reflected on subsequent hooks.
    app.rt_mut().set_maximized(false);
    seen.borrow_mut().clear();
    app.run_on_close();
    assert_eq!(*seen.borrow(), vec![("on_close", false)]);
}

#[test]
fn on_quit_request_with_reason_receives_exact_reason_through_quit_request_core() {
    let seen = Rc::new(RefCell::new(Vec::<QuitReason>::new()));
    let app = App::new(AppSpec::new("reason-host", (200.0, 120.0), || Rc::new(RefCell::new(Vec::<QuitReason>::new())), |_, _| el()))
        .init({
            let seen = seen.clone();
            move || seen
        })
        .on_quit_request_with_reason(|log, reason, _| {
            log.borrow_mut().push(reason);
            if reason == QuitReason::SessionEnd {
                QuitResponse::Quit
            } else {
                QuitResponse::Defer
            }
        });
    let mut win_app = crate::window::host::app::TypedWindowApp::from_app(app, std::sync::Arc::new(|| {}));
    let mut clipboard = ClipboardClient::default();

    assert_eq!(quit_request_core(&mut win_app, &mut clipboard, false, false, QuitReason::User), Some(QuitResponse::Defer));
    assert_eq!(quit_request_core(&mut win_app, &mut clipboard, false, false, QuitReason::Unknown), Some(QuitResponse::Defer));
    assert_eq!(quit_request_core(&mut win_app, &mut clipboard, false, false, QuitReason::SessionEnd), Some(QuitResponse::Quit));
    assert_eq!(*seen.borrow(), vec![QuitReason::User, QuitReason::Unknown, QuitReason::SessionEnd]);
}

#[test]
fn quit_response_allow_alias_matches_quit_and_tx_handle_consent_queueing() {
    assert_eq!(QuitResponse::Allow, QuitResponse::Quit);
    let label = match QuitResponse::Allow {
        QuitResponse::Quit => "allow",
        QuitResponse::Defer => "defer",
    };
    assert_eq!(label, "allow");

    // Tx consent helpers latch and merge with Relaunch > Exit, Update > User, and last-wins Cancel.
    let mut rt = Runtime::new((), |_, _| el(), (120.0, 80.0), Env::default());
    rt.update(|_, tx| {
        tx.request_quit_with_reason(QuitReason::Update);
        tx.request_relaunch();
    });
    assert_eq!(
        rt.core_mut().take_quit_consent(),
        Some(crate::el::tx::QuitConsentTx::Request {
            after: After::Relaunch,
            reason: QuitReason::Update,
        }),
    );
    rt.update(|_, tx| {
        tx.request_quit();
        tx.cancel_quit();
    });
    assert_eq!(rt.core_mut().take_quit_consent(), Some(crate::el::tx::QuitConsentTx::Cancel));

    // AppHandle::request_quit_then fires false when superseded by another request_quit_then or cancel_quit,
    // and fires false immediately when the host has already closed.
    let app = App::new(AppSpec::new("consent-h", (100.0, 80.0), || (), |_, _| el()));
    let handle = app.handle();
    let decisions = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(&'static str, bool)>::new()));
    let d1 = decisions.clone();
    handle.request_quit_then(QuitReason::Update, move |ok| d1.lock().unwrap().push(("first", ok)));
    let d2 = decisions.clone();
    handle.request_quit_then(QuitReason::Update, move |ok| d2.lock().unwrap().push(("second", ok)));
    assert_eq!(*decisions.lock().unwrap(), vec![("first", false)], "superseded handoff must fire false");
    handle.cancel_quit();
    assert_eq!(
        *decisions.lock().unwrap(),
        vec![("first", false), ("second", false)],
        "cancel_quit must fire false for queued handoff",
    );
    let (_, _, shared, _) = app.into_parts(None);
    shared.core.close_host();
    let d3 = decisions.clone();
    handle.request_quit_then(QuitReason::Update, move |ok| d3.lock().unwrap().push(("closed", ok)));
    assert_eq!(
        *decisions.lock().unwrap(),
        vec![("first", false), ("second", false), ("closed", false)],
        "request_quit_then on closed host must fire false immediately",
    );
}

#[test]
fn last_main_window_close_consent_policy_only_triggers_for_last_non_keep_running_main_host() {
    use crate::window::host::lifecycle::should_ask_quit_consent_on_last_window_close;

    // Last main window with hooks -> ask on_quit_request before hiding/closing.
    assert!(should_ask_quit_consent_on_last_window_close(false, false, false, true, 1, true));
    // Closing 1 of 2 main windows skips on_quit_request.
    assert!(!should_ask_quit_consent_on_last_window_close(false, false, false, true, 2, true));
    // keep_running window only hides, does not end the app.
    assert!(!should_ask_quit_consent_on_last_window_close(false, false, true, true, 1, true));
    // Non-loop-keeping secondary window does not end the app.
    assert!(!should_ask_quit_consent_on_last_window_close(false, false, false, false, 1, true));
    // No on_quit_request hooks registered -> skip.
    assert!(!should_ask_quit_consent_on_last_window_close(false, false, false, true, 1, false));
    // Already quitting or exiting -> skip.
    assert!(!should_ask_quit_consent_on_last_window_close(true, false, false, true, 1, true));
    assert!(!should_ask_quit_consent_on_last_window_close(false, true, false, true, 1, true));
}

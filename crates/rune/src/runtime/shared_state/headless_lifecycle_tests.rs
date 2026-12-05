//! Tests for in-process main-window close requests ([`Runtime::request_close`]) and application
//! quit requests ([`Runtime::request_quit`]) on [`App::headless_runtime`].

use std::cell::RefCell;
use std::rc::Rc;

use crate::el::Shell;
use crate::{
    App, AppSpec, CloseResponse, Cx, El, Env, QuitReason, QuitResponse, Runtime,
    SharedWindowSpec, col, el, text,
};

#[test]
fn request_close_vetoes_commits_dialog_then_allows_and_runs_on_close_once() {
    #[derive(Default)]
    struct Draft {
        dirty: bool,
        show_dialog: bool,
        close_requests: Vec<Option<String>>,
        closes: Vec<(Option<String>, bool)>,
        visibility: Vec<bool>,
    }

    fn view(d: &Draft, _: &mut Cx<Draft>) -> El {
        col().size(400.0, 240.0).child(if d.show_dialog {
            el().key("close-dialog").size(200.0, 80.0).child(text("Save changes?"))
        } else {
            el().key("editor").size(200.0, 80.0)
        })
    }

    let spec = AppSpec::new("Draft", (400.0, 240.0), || Draft { dirty: true, ..Default::default() }, view);
    let app = App::new(spec)
        .on_close_request(|d, tx| {
            d.close_requests.push(tx.window_key().map(str::to_owned));
            if d.dirty {
                d.show_dialog = true;
                CloseResponse::Defer
            } else {
                CloseResponse::Close
            }
        })
        .on_close(|d, tx| {
            d.closes.push((tx.window_key().map(str::to_owned), crate::quitting()));
        })
        .on_visibility(|d, visible, _| {
            d.visibility.push(visible);
        });

    let mut rt = app.headless_runtime((400.0, 240.0), Env::default());
    rt.frame(0.0);
    assert!(!rt.window_closed());
    assert!(!rt.quitted());
    assert_eq!(rt.quit_reason(), None);
    assert!(rt.find("editor").is_some());
    assert!(rt.find("close-dialog").is_none());

    // 1. Vetoed close request: returns Defer, skips on_close, renders dialog on next frame.
    assert_eq!(rt.request_close(), CloseResponse::Defer);
    assert!(!rt.window_closed());
    assert!(!rt.quitted());
    assert_eq!(rt.state.close_requests, [Some("main".into())]);
    assert!(rt.state.closes.is_empty());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("close-dialog").is_some(), "state changes from on_close_request must commit and render");

    // 2. Allowed close request: returns Close, runs on_close once with quitting()=false, marks closed.
    rt.state.dirty = false;
    assert_eq!(rt.request_close(), CloseResponse::Close);
    assert!(rt.window_closed());
    assert!(!rt.quitted(), "request_close records window close without marking the app quitted");
    assert_eq!(rt.quit_reason(), None);
    assert_eq!(rt.state.close_requests, [Some("main".into()), Some("main".into())]);
    assert_eq!(rt.state.closes, [(Some("main".into()), false)]);
    assert_eq!(rt.state.visibility.last().copied(), Some(false));

    // 3. Subsequent request_close is idempotent and does not re-run hooks.
    assert_eq!(rt.request_close(), CloseResponse::Close);
    assert!(rt.window_closed());
    assert_eq!(rt.state.close_requests.len(), 2);
    assert_eq!(rt.state.closes.len(), 1);
}

#[test]
fn request_close_without_hook_and_when_hook_calls_tx_close_window() {
    #[derive(Default)]
    struct State {
        closes: u32,
        requests: u32,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().size(200.0, 100.0)
    }

    // 1. No on_close_request registered -> allows immediately and runs on_close.
    let mut plain = App::new(AppSpec::new("Plain", (200.0, 100.0), State::default, view))
        .on_close(|s, _| s.closes += 1)
        .headless_runtime((200.0, 100.0), Env::default());
    plain.frame(0.0);
    assert_eq!(plain.request_close(), CloseResponse::Close);
    assert!(plain.window_closed());
    assert_eq!(plain.state.closes, 1);

    // 2. Hook returns Defer but calls tx.close_window() -> completes close without losing prior shell_request.
    let mut forced = App::new(AppSpec::new("Forced", (200.0, 100.0), State::default, view))
        .on_close_request(|s, tx| {
            s.requests += 1;
            tx.close_window();
            CloseResponse::Defer
        })
        .on_close(|s, _| s.closes += 1)
        .headless_runtime((200.0, 100.0), Env::default());
    forced.frame(0.0);
    assert_eq!(forced.request_close(), CloseResponse::Close);
    assert!(forced.window_closed());
    assert_eq!(forced.shell_request, None, "tx.close_window() inside on_close_request is consumed by the close");
    assert_eq!(forced.state.requests, 1);
    assert_eq!(forced.state.closes, 1);
}

#[test]
fn request_quit_with_reason_defers_shows_dialog_and_scopes_quit_state_when_allowed() {
    #[derive(Default)]
    struct State {
        unsaved: bool,
        show_quit_dialog: bool,
        log: Vec<String>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(800.0, 600.0).child(if s.show_quit_dialog {
            el().key("quit-dialog").size(300.0, 120.0).child(text("Unsaved work"))
        } else {
            el().key("workspace").size(300.0, 120.0)
        })
    }

    let spec = AppSpec::new("Editor", (800.0, 600.0), || State { unsaved: true, ..Default::default() }, view);
    let app = App::new(spec)
        .on_quit_request_with_reason(|s, reason, tx| {
            s.log.push(format!(
                "req:{:?}:scoped={:?}:ending={}:quitting={}:key={:?}",
                reason,
                crate::quit_reason(),
                crate::session_ending(),
                crate::quitting(),
                tx.window_key(),
            ));
            if s.unsaved {
                s.show_quit_dialog = true;
                QuitResponse::Defer
            } else {
                QuitResponse::Quit
            }
        })
        .on_quit(|s, tx| {
            s.log.push(format!(
                "quit:scoped={:?}:ending={}:quitting={}:key={:?}",
                crate::quit_reason(),
                crate::session_ending(),
                crate::quitting(),
                tx.window_key(),
            ));
        })
        .on_close_request(|s, _| {
            s.log.push("close-req".into());
            CloseResponse::Defer
        })
        .on_close(|s, tx| {
            s.log.push(format!(
                "close:scoped={:?}:ending={}:quitting={}:key={:?}",
                crate::quit_reason(),
                crate::session_ending(),
                crate::quitting(),
                tx.window_key(),
            ));
        });

    let mut rt = app.headless_runtime((800.0, 600.0), Env::default());
    rt.frame(0.0);
    assert!(rt.find("workspace").is_some());
    assert!(rt.find("quit-dialog").is_none());

    // 1. Defer on SessionEnd: renders quit-dialog on next frame, clears scoped quit afterward.
    assert_eq!(rt.request_quit(QuitReason::SessionEnd), QuitResponse::Defer);
    assert!(!rt.quitted());
    assert_eq!(rt.quit_reason(), None);
    assert!(!rt.window_closed());
    assert_eq!(crate::quit_reason(), None);
    assert!(!crate::session_ending());
    assert!(!crate::quitting());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("quit-dialog").is_some());

    // 2. Defer on User as well.
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    assert!(!rt.quitted());
    assert_eq!(rt.quit_reason(), None);

    // 3. Allow on SessionEnd: runs on_quit then on_close (bypassing on_close_request), records quit & closed.
    rt.state.unsaved = false;
    assert_eq!(rt.request_quit(QuitReason::SessionEnd), QuitResponse::Quit);
    assert!(rt.quitted());
    assert_eq!(rt.quit_reason(), Some(QuitReason::SessionEnd));
    assert!(rt.window_closed());
    assert_eq!(crate::quit_reason(), None, "scoped quit must restore after request_quit returns");
    assert!(!crate::session_ending());
    assert!(!crate::quitting());

    assert_eq!(
        rt.state.log,
        vec![
            "req:SessionEnd:scoped=Some(SessionEnd):ending=true:quitting=false:key=Some(\"main\")",
            "req:User:scoped=Some(User):ending=false:quitting=false:key=Some(\"main\")",
            "req:SessionEnd:scoped=Some(SessionEnd):ending=true:quitting=false:key=Some(\"main\")",
            "quit:scoped=Some(SessionEnd):ending=true:quitting=true:key=Some(\"main\")",
            "close:scoped=Some(SessionEnd):ending=true:quitting=true:key=Some(\"main\")",
        ],
    );

    // 4. Subsequent request_quit and request_close are no-ops preserving accepted quit_reason.
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.quit_reason(), Some(QuitReason::SessionEnd));
    assert_eq!(rt.request_close(), CloseResponse::Close);
    assert_eq!(rt.state.log.len(), 5);
}

#[test]
fn request_quit_simple_hook_no_hook_and_tx_quit_override() {
    #[derive(Default)]
    struct State {
        defer: bool,
        seen_reason: Option<QuitReason>,
        quits: u32,
        closes: u32,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().size(200.0, 100.0)
    }

    // 1. Simple `App::on_quit_request` reads `crate::quit_reason()` inside the hook.
    let mut simple = App::new(AppSpec::new("Simple", (200.0, 100.0), || State { defer: true, ..Default::default() }, view))
        .on_quit_request(|s, _| {
            s.seen_reason = crate::quit_reason();
            if s.defer { QuitResponse::Defer } else { QuitResponse::Quit }
        })
        .on_quit(|s, _| s.quits += 1)
        .on_close(|s, _| s.closes += 1)
        .headless_runtime((200.0, 100.0), Env::default());
    assert_eq!(simple.request_quit(QuitReason::Unknown), QuitResponse::Defer);
    assert_eq!(simple.state.seen_reason, Some(QuitReason::Unknown));
    assert!(!simple.quitted());
    simple.state.defer = false;
    assert_eq!(simple.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(simple.state.seen_reason, Some(QuitReason::User));
    assert_eq!(simple.quit_reason(), Some(QuitReason::User));
    assert_eq!((simple.state.quits, simple.state.closes), (1, 1));

    // 2. No `on_quit_request` -> allows immediately and invokes `on_quit` + `on_close`.
    let mut plain = App::new(AppSpec::new("Plain", (200.0, 100.0), State::default, view))
        .on_quit(|s, _| {
            assert!(crate::quitting());
            assert_eq!(crate::quit_reason(), Some(QuitReason::SessionEnd));
            s.quits += 1;
        })
        .on_close(|s, _| s.closes += 1)
        .headless_runtime((200.0, 100.0), Env::default());
    assert_eq!(plain.request_quit(QuitReason::SessionEnd), QuitResponse::Quit);
    assert!(plain.quitted());
    assert!(plain.window_closed());
    assert_eq!(plain.quit_reason(), Some(QuitReason::SessionEnd));
    assert_eq!((plain.state.quits, plain.state.closes), (1, 1));

    // 3. `tx.quit()` inside `on_quit_request` overrides a `QuitResponse::Defer` return.
    let mut forced = App::new(AppSpec::new("Forced", (200.0, 100.0), State::default, view))
        .on_quit_request(|_, tx| {
            tx.quit();
            QuitResponse::Defer
        })
        .on_quit(|s, _| s.quits += 1)
        .on_close(|s, _| s.closes += 1)
        .headless_runtime((200.0, 100.0), Env::default());
    assert_eq!(forced.request_quit(QuitReason::User), QuitResponse::Quit);
    assert!(forced.quitted());
    assert!(forced.window_closed());
    assert_eq!(forced.shell_request, None);
    assert_eq!((forced.state.quits, forced.state.closes), (1, 1));

    // 4. Preserves pre-existing shell_request when deferred without tx.quit().
    let mut deferred = App::new(AppSpec::new("Deferred", (200.0, 100.0), State::default, view))
        .on_quit_request(|_, _| QuitResponse::Defer)
        .headless_runtime((200.0, 100.0), Env::default());
    deferred.shell_request = Some(Shell::Close);
    assert_eq!(deferred.request_quit(QuitReason::User), QuitResponse::Defer);
    assert_eq!(deferred.shell_request, Some(Shell::Close));
}

#[test]
fn request_close_and_request_quit_interact_cleanly_with_secondary_shared_windows() {
    #[derive(Default)]
    struct State {
        veto_quit: bool,
        banner: bool,
        events: Vec<String>,
    }

    fn main_view(s: &State, _: &mut Cx<State>) -> El {
        el().key(if s.banner { "main-banner" } else { "main-idle" }).size(200.0, 100.0)
    }

    fn sec_view(s: &State, cx: &mut Cx<State>) -> El {
        let key = cx.window_key().unwrap_or("none");
        let suffix = if s.banner { "banner" } else { "idle" };
        el().key(format!("{key}-{suffix}")).size(160.0, 100.0)
    }

    let mut app = App::new(AppSpec::new("Multi", (200.0, 100.0), || State { veto_quit: true, ..Default::default() }, main_view))
        .keep_running()
        .on_quit_request(|s, _| {
            s.events.push("main:quit_req".into());
            if s.veto_quit {
                s.banner = true;
                QuitResponse::Defer
            } else {
                QuitResponse::Quit
            }
        })
        .on_quit(|s, _| s.events.push(format!("main:quit:quitting={}", crate::quitting())))
        .on_close(|s, _| s.events.push(format!("main:close:quitting={}", crate::quitting())));

    let _insp = app.shared_window(
        SharedWindowSpec::new("inspector", "Inspector", (160.0, 100.0), sec_view)
            .on_close_request(|s, _| {
                s.events.push("inspector:close_req".into());
                CloseResponse::Defer
            })
            .on_close(|s, tx| {
                s.events.push(format!("inspector:close:{:?}:quitting={}", tx.window_key(), crate::quitting()));
            }),
    );
    let _hidden_kept = app.shared_window(
        SharedWindowSpec::new("palette", "Palette", (160.0, 100.0), sec_view)
            .keep_running()
            .on_close(|s, _| s.events.push(format!("palette:close:quitting={}", crate::quitting()))),
    );

    let mut rt = app.headless_runtime((200.0, 100.0), Env::default());
    rt.frame(0.0);
    rt.with_window("inspector", |w| { w.frame(0.0); }).unwrap();
    assert_eq!(rt.shared_window_keys(), ["inspector", "palette"]);

    // 1. Calling request_close / request_quit inside with_window is a safe no-op returning Defer.
    let inner = rt.with_window("inspector", |w| (w.request_close(), w.request_quit(QuitReason::User)));
    assert_eq!(inner, Some((CloseResponse::Defer, QuitResponse::Defer)));
    assert!(!rt.window_closed());
    assert!(!rt.quitted());
    assert_eq!(rt.shared_window_keys(), ["inspector", "palette"]);

    // 2. Closing a keep_running secondary window hides it now so quit won't re-run its on_close.
    assert!(rt.request_close_window("palette"));
    assert_eq!(rt.shared_window_keys(), ["inspector"]);

    // 3. Deferred request_quit syncs state mutations to open secondary windows and leaves them open.
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    assert!(!rt.quitted());
    assert_eq!(rt.shared_window_keys(), ["inspector"]);
    let synced = rt.with_window("inspector", |w| {
        w.frame(1.0 / 60.0);
        w.find("inspector-banner").is_some()
    });
    assert_eq!(synced, Some(true), "state mutation in on_quit_request must sync to secondary windows");

    // 4. Closing main window first runs main:close once (quitting=false) and leaves inspector open.
    assert_eq!(rt.request_close(), CloseResponse::Close);
    assert!(rt.window_closed());
    assert!(!rt.quitted());
    assert_eq!(rt.shared_window_keys(), ["inspector"]);

    // 5. Allowed request_quit runs main:quit, skips main:close (already closed), and closes inspector
    //    bypassing inspector's vetoing on_close_request (and skipping already-hidden palette).
    rt.state.veto_quit = false;
    assert_eq!(rt.request_quit(QuitReason::SessionEnd), QuitResponse::Quit);
    assert!(rt.quitted());
    assert_eq!(rt.quit_reason(), Some(QuitReason::SessionEnd));
    assert!(rt.window_closed());
    assert!(rt.shared_window_keys().is_empty());

    assert_eq!(
        rt.state.events,
        vec![
            "palette:close:quitting=false",
            "main:quit_req",
            "main:close:quitting=false",
            "main:quit_req",
            "main:quit:quitting=true",
            "inspector:close:Some(\"inspector\"):quitting=true",
        ],
    );
}

#[test]
fn request_close_and_request_quit_run_inside_turn_scope_without_nesting() {
    #[derive(Default)]
    struct Scoped {
        depth: usize,
        max_depth: usize,
        trace: Rc<RefCell<Vec<String>>>,
    }

    fn view(_: &Scoped, _: &mut Cx<Scoped>) -> El {
        el().size(120.0, 80.0)
    }

    let trace = Rc::new(RefCell::new(Vec::new()));
    let trace_init = Rc::clone(&trace);
    let spec = AppSpec::new("Scoped", (120.0, 80.0), || unreachable!(), view);
    let app = App::new(spec)
        .init(move || Scoped { depth: 0, max_depth: 0, trace: trace_init })
        .turn_scope_with_key(
            |s, key| {
                s.depth += 1;
                s.max_depth = s.max_depth.max(s.depth);
                s.trace.borrow_mut().push(format!("enter:{key:?}"));
            },
            |s, key| {
                s.trace.borrow_mut().push(format!("leave:{key:?}"));
                s.depth -= 1;
            },
        )
        .on_close_request(|s, _| {
            assert_eq!(s.depth, 1);
            s.trace.borrow_mut().push("close_req".into());
            CloseResponse::Defer
        })
        .on_quit_request(|s, _| {
            assert_eq!(s.depth, 1);
            s.trace.borrow_mut().push("quit_req".into());
            QuitResponse::Quit
        })
        .on_quit(|s, _| {
            assert_eq!(s.depth, 1);
            s.trace.borrow_mut().push("quit".into());
        })
        .on_close(|s, _| {
            assert_eq!(s.depth, 1);
            s.trace.borrow_mut().push("close".into());
        })
        .on_visibility(|s, visible, _| {
            assert_eq!(s.depth, 1);
            s.trace.borrow_mut().push(format!("visible:{visible}"));
        });

    let mut rt = app.headless_runtime((120.0, 80.0), Env::default());
    rt.frame(0.0);
    trace.borrow_mut().clear();
    assert_eq!(rt.request_close(), CloseResponse::Defer);
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert_eq!(rt.state.depth, 0);
    assert_eq!(rt.state.max_depth, 1, "turn_scope must never nest across close/quit hooks");
    assert_eq!(
        *trace.borrow(),
        vec![
            "enter:Some(\"main\")", "close_req", "leave:Some(\"main\")",
            "enter:Some(\"main\")", "quit_req", "leave:Some(\"main\")",
            "enter:Some(\"main\")", "quit", "leave:Some(\"main\")",
            "enter:Some(\"main\")", "close", "leave:Some(\"main\")",
            "enter:Some(\"main\")", "visible:false", "leave:Some(\"main\")",
        ],
    );
}

#[test]
fn standalone_runtime_records_close_and_quit_state_queries() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0)
    }

    let mut rt_close = Runtime::new((), view, (100.0, 100.0), Env::default());
    assert!(!rt_close.window_closed());
    assert!(!rt_close.quitted());
    assert_eq!(rt_close.quit_reason(), None);
    assert_eq!(rt_close.request_close(), CloseResponse::Close);
    assert!(rt_close.window_closed());
    assert!(!rt_close.quitted());
    assert_eq!(rt_close.quit_reason(), None);

    let mut rt_quit = Runtime::new((), view, (100.0, 100.0), Env::default());
    assert_eq!(rt_quit.request_quit(QuitReason::User), QuitResponse::Quit);
    assert!(rt_quit.quitted());
    assert!(rt_quit.window_closed());
    assert_eq!(rt_quit.quit_reason(), Some(QuitReason::User));
}
//! Deterministic lifecycle tests for `open_window` / `open_shared_window` creation failure,
//! `WindowHandle::is_closed` / `failure`, closed request dropping, `AppHandle` queue teardown,
//! duplicate-key rejection, and `on_open_failed` -> `on_close` callback ordering (#4274).

use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use super::*;
use crate::app::Shared;
use crate::runtime::{Env, SharedState};
use crate::window::geometry::WindowHooks;
use crate::window::host::app::TypedWindowApp;
use crate::window::startup::{
    admit_open_spec, collect_startup_errors, drain_host_shared_windows, reject_pending_opens,
};
use crate::window::{AnyHost, WakeEvent, WindowHandle};
use crate::{App, AppSpec, Cx, El, SharedWindowSpec, Tx, WindowSpec, el};

struct ProbeState {
    events: Arc<Mutex<Vec<String>>>,
    handle: WindowHandle,
    tag: &'static str,
}

fn empty_view(_: &ProbeState, _: &mut Cx<ProbeState>) -> El {
    el().size(120.0, 80.0)
}

fn placeholder_state() -> ProbeState {
    ProbeState {
        events: Arc::new(Mutex::new(Vec::new())),
        handle: WindowHandle::new("placeholder"),
        tag: "placeholder",
    }
}

fn probe_app(
    title: &'static str,
    size: (f32, f32),
    events: Arc<Mutex<Vec<String>>>,
    handle: WindowHandle,
    tag: &'static str,
) -> App<ProbeState> {
    App::new(AppSpec::new(title, size, placeholder_state, empty_view))
        .init(move || ProbeState { events, handle, tag })
}

fn on_open_failed_probe(s: &mut ProbeState, reason: &str, tx: &mut Tx) {
    tx.copy_text_or_html(format!("failed:{reason}"), None);
    s.tag = "after_open_failed";
    s.events.lock().unwrap().push(format!(
        "open_failed:{reason}:closed={}:failure={:?}",
        s.handle.is_closed(),
        s.handle.failure(),
    ));
}

fn on_close_probe(s: &mut ProbeState, _tx: &mut Tx) {
    s.events.lock().unwrap().push(format!(
        "close:{}:closed={}:failure={:?}",
        s.tag,
        s.handle.is_closed(),
        s.handle.failure(),
    ));
}

struct MockKeyedHost {
    key: &'static str,
    keeps_loop: bool,
    shown: bool,
    finished: bool,
    startup_error: Option<String>,
    pending_shared: Vec<crate::AnyWindowSpec>,
}

impl MockKeyedHost {
    fn new(key: &'static str, keeps_loop: bool, shown: bool, finished: bool, startup_error: Option<String>) -> Self {
        Self { key, keeps_loop, shown, finished, startup_error, pending_shared: Vec::new() }
    }
    fn with_pending(key: &'static str, keeps_loop: bool, finished: bool, pending_shared: Vec<crate::AnyWindowSpec>) -> Self {
        Self { key, keeps_loop, shown: false, finished, startup_error: None, pending_shared }
    }
}

impl AnyHost for MockKeyedHost {
    fn owns(&self, _: winit::window::WindowId) -> bool { false }
    fn finished(&self) -> bool { self.finished }
    fn has_shown(&self) -> bool { self.shown }
    fn take_startup_error(&mut self) -> Option<String> { self.startup_error.take() }
    fn keeps_loop(&self) -> bool { self.keeps_loop }
    fn key(&self) -> Option<&str> { Some(self.key) }
    fn has_pending_shared_windows(&self) -> bool { !self.pending_shared.is_empty() }
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
        std::mem::take(&mut self.pending_shared)
    }
    fn wake_deadline(&self) -> Option<crate::time::Instant> { None }
    fn terminate(&mut self) {}
    fn quit_hook(&mut self) {}
    fn vanish(&mut self) {}
    fn cancel_menus(&mut self) {}
    fn reopen_hook(&mut self, _: &winit::event_loop::ActiveEventLoop, _: bool) -> bool { false }
    fn apply_pending(&mut self, _: &winit::event_loop::ActiveEventLoop) {}
    fn reopen(&mut self, _: &winit::event_loop::ActiveEventLoop) {}
    fn new_events(&mut self, _: &winit::event_loop::ActiveEventLoop, _: winit::event::StartCause) {}
    fn about_to_wait(&mut self, _: &winit::event_loop::ActiveEventLoop) -> bool { false }
    fn resumed(&mut self, _: &winit::event_loop::ActiveEventLoop) {}
    fn user_event(&mut self, _: &winit::event_loop::ActiveEventLoop, _: WakeEvent) {}
    fn window_event(&mut self, _: &winit::event_loop::ActiveEventLoop, _: winit::window::WindowId, _: winit::event::WindowEvent) {}
    fn turn_ends(&mut self, _: &winit::event_loop::ActiveEventLoop, _: crate::time::Instant) {}
}

struct DropCounter(Arc<AtomicUsize>);
impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn failed_dynamic_open_runs_open_failed_then_close_once_never_ready_and_closes_handles() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let ready_ran = Arc::new(AtomicBool::new(false));
    let wakes = Arc::new(AtomicUsize::new(0));
    let delivered = Arc::new(AtomicUsize::new(0));

    let handle = WindowHandle::new("tool");
    let handle_for_state = handle.clone();
    let events_for_state = Arc::clone(&events);
    let ready_flag = Arc::clone(&ready_ran);

    let spec = WindowSpec::from_app(
        "tool",
        probe_app("Tool", (320.0, 200.0), events_for_state, handle_for_state, "initial"),
    )
    .on_open_failed(on_open_failed_probe)
    .on_close(on_close_probe)
    .on_ready(move |_| ready_flag.store(true, Ordering::SeqCst));

    let app_handle = spec.app.handle();
    let wake_count = Arc::clone(&wakes);
    let waker: crate::runtime::Waker = Arc::new(move || {
        wake_count.fetch_add(1, Ordering::SeqCst);
    });
    let mut app_mut = spec.app;
    let on_ready = app_mut.on_ready.take();
    let hooks = WindowHooks::new(None, None, None, on_ready);
    let mut typed = TypedWindowApp::from_app(app_mut, Arc::clone(&waker));
    typed.shared.core.connect(Arc::clone(&waker));
    let shared_core = Arc::clone(&typed.shared.core);

    let delivered_cb = Arc::clone(&delivered);
    handle.bind_callback(
        Arc::new(move |_| { delivered_cb.fetch_add(1, Ordering::SeqCst); }),
        3,
    );

    // Pre-queue an AppHandle update before creation fails; it must be dropped when the host ends.
    let pre_drops = Arc::new(AtomicUsize::new(0));
    let pre_guard = DropCounter(Arc::clone(&pre_drops));
    app_handle.update(move |s, _| {
        let _keep = &pre_guard;
        s.events.lock().unwrap().push("stale-update".into());
    });
    let wakes_before_fail = wakes.load(Ordering::SeqCst);

    let mut life = Life::Unopened;
    let mut closed_for_quit_cleanup = false;
    let mut startup_error = None;
    let _mem = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&_mem);

    let finished = finish_create_core(
        FinishCreateState {
            life: &mut life,
            keep_running: false,
            dynamic: true,
            shown: false,
            gpu_loss_failed: false,
            closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
            startup_error: &mut startup_error,
            shared: &shared_core,
            native_handle: &handle,
            app: &mut typed,
            clipboard: &mut clipboard,
        },
        Err("no GPU surface".into()),
    );

    assert!(finished, "failed dynamic first create must finish host");
    assert!(life.finished());
    assert!(!life.closes(false, false), "subsequent close must not re-run on_close");
    assert!(handle.is_closed());
    assert_eq!(handle.failure().as_deref(), Some("no GPU surface"));
    assert_eq!(app_handle.window_error().as_deref(), Some("no GPU surface"));
    assert_eq!(
        startup_error.as_deref(),
        Some("could not create the window tool: no GPU surface"),
    );
    assert_eq!(pre_drops.load(Ordering::SeqCst), 1, "queued AppHandle update must be dropped");
    assert!(!ready_ran.load(Ordering::SeqCst), "on_ready must never run on failed open");
    assert!(hooks.on_ready.is_some(), "on_ready hook stays untouched");

    // Verify callback ordering: on_open_failed first with reason, then on_close seeing mutated state,
    // and both see the handle already closed with failure set.
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "open_failed:no GPU surface:closed=true:failure=Some(\"no GPU surface\")",
            "close:after_open_failed:closed=true:failure=Some(\"no GPU surface\")",
        ],
    );

    // Subsequent requests on the closed WindowHandle and AppHandle drop immediately without waking.
    let delivered_before = delivered.load(Ordering::SeqCst);
    handle.focus();
    handle.show();
    handle.set_position((10, 20));
    handle.set_keep_awake(true);
    assert!(!handle.keeps_awake(), "closed handle must ignore set_keep_awake");
    assert_eq!(delivered.load(Ordering::SeqCst), delivered_before);

    let post_drops = Arc::new(AtomicUsize::new(0));
    let post_guard = DropCounter(Arc::clone(&post_drops));
    app_handle.update(move |s, _| {
        let _keep = &post_guard;
        s.events.lock().unwrap().push("post-close-update".into());
    });
    app_handle.focus();
    app_handle.open();
    assert_eq!(post_drops.load(Ordering::SeqCst), 1, "update on closed AppHandle must drop immediately");
    assert!(!typed.shared.has_updates());
    assert!(!shared_core.asks_window());
    assert_eq!(wakes.load(Ordering::SeqCst), wakes_before_fail, "closed AppHandle must not wake dead slot");

    let child = app_handle.open_shared_window(SharedWindowSpec::new("child", "Child", (80.0, 60.0), empty_view));
    assert!(child.is_closed(), "open_shared_window on closed parent must return a closed handle");
    assert!(child.failure().is_some());

    // Calling finish_create_core again must not fire callbacks a second time.
    let _again = finish_create_core(
        FinishCreateState {
            life: &mut life,
            keep_running: false,
            dynamic: true,
            shown: false,
            gpu_loss_failed: false,
            closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
            startup_error: &mut startup_error,
            shared: &shared_core,
            native_handle: &handle,
            app: &mut typed,
            clipboard: &mut clipboard,
        },
        Err("second error".into()),
    );
    assert_eq!(events.lock().unwrap().len(), 2, "on_open_failed and on_close must run only once");
    assert_eq!(handle.failure().as_deref(), Some("no GPU surface"), "first failure reason preserved");
}

#[test]
fn failed_dynamic_open_runs_on_close_once_even_without_on_open_failed_and_with_keep_running() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let handle = WindowHandle::new("tool");
    let handle_for_state = handle.clone();
    let events_for_state = Arc::clone(&events);

    let app = probe_app("Tool", (240.0, 160.0), events_for_state, handle_for_state, "no_open_failed")
    .keep_running()
    .on_close(on_close_probe);

    let mut typed = TypedWindowApp::from_app(app, Arc::new(|| {}));
    let shared_core = Arc::clone(&typed.shared.core);
    let mut life = Life::Unopened;
    let mut closed_for_quit_cleanup = false;
    let mut startup_error = None;
    let _mem = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&_mem);

    // Even with keep_running = true, dynamic open_window finishes on failed first create.
    let finished = finish_create_core(
        FinishCreateState {
            life: &mut life,
            keep_running: true,
            dynamic: true,
            shown: false,
            gpu_loss_failed: false,
            closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
            startup_error: &mut startup_error,
            shared: &shared_core,
            native_handle: &handle,
            app: &mut typed,
            clipboard: &mut clipboard,
        },
        Err("device lost during setup".into()),
    );

    assert!(finished, "dynamic window with keep_running must still finish on failed first create");
    assert!(life.finished());
    assert!(handle.is_closed());
    assert_eq!(handle.failure().as_deref(), Some("device lost during setup"));
    assert_eq!(
        *events.lock().unwrap(),
        vec!["close:no_open_failed:closed=true:failure=Some(\"device lost during setup\")"],
    );
}

#[test]
fn failed_dynamic_shared_window_runs_hooks_and_preserves_parent_shared_state() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let handle = WindowHandle::new("inspector");
    let primary_rt = crate::runtime::Runtime::new(
        ProbeState { events: Arc::clone(&events), handle: handle.clone(), tag: "shared" },
        empty_view,
        (300.0, 200.0),
        Env::default(),
    );
    let shared_state = SharedState::empty();
    let primary_host = crate::app::shared_runtime::HostRuntime::from_owned_with_shared(
        Box::new(primary_rt),
        Rc::clone(&shared_state),
        Arc::new(|| {}),
        crate::app::shared_runtime::SharedWindowDefaults::default(),
    );

    let secondary_spec = SharedWindowSpec::new("inspector", "Inspector", (200.0, 140.0), empty_view)
        .keep_running()
        .on_open_failed(on_open_failed_probe)
        .on_close(on_close_probe);
    let mut typed = TypedWindowApp::from_shared_spec(secondary_spec, Rc::clone(&shared_state), Arc::new(|| {}));
    let shared_core = Arc::clone(&typed.shared.core);
    let mut life = Life::Unopened;
    let mut closed_for_quit_cleanup = false;
    let mut startup_error = None;
    let _mem = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&_mem);

    let finished = finish_create_core(
        FinishCreateState {
            life: &mut life,
            keep_running: true,
            dynamic: true,
            shown: false,
            gpu_loss_failed: false,
            closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
            startup_error: &mut startup_error,
            shared: &shared_core,
            native_handle: &handle,
            app: &mut typed,
            clipboard: &mut clipboard,
        },
        Err("swapchain unavailable".into()),
    );

    assert!(finished);
    assert!(handle.is_closed());
    assert_eq!(handle.failure().as_deref(), Some("swapchain unavailable"));
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "open_failed:swapchain unavailable:closed=true:failure=Some(\"swapchain unavailable\")",
            "close:after_open_failed:closed=true:failure=Some(\"swapchain unavailable\")",
        ],
    );
    let primary_tag = primary_host.with_state_ref(|s| s.tag);
    assert_eq!(primary_tag, "after_open_failed", "primary window still accesses live shared state");
}
#[test]
fn primary_windowless_host_stays_alive_on_create_failure_and_clears_failure_on_retry() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let handle = WindowHandle::new("main");
    let app = probe_app("Main", (320.0, 200.0), Arc::clone(&events), handle.clone(), "primary")
    .windowless()
    .on_open_failed(on_open_failed_probe)
    .on_close(on_close_probe);

    let app_handle = app.handle();
    let mut typed = TypedWindowApp::from_app(app, Arc::new(|| {}));
    let shared_core = Arc::clone(&typed.shared.core);
    let mut life = Life::Unopened;
    let mut closed_for_quit_cleanup = false;
    let mut startup_error = None;
    let _mem = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&_mem);

    let finished = finish_create_core(
        FinishCreateState {
            life: &mut life,
            keep_running: true,
            dynamic: false,
            shown: false,
            gpu_loss_failed: false,
            closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
            startup_error: &mut startup_error,
            shared: &shared_core,
            native_handle: &handle,
            app: &mut typed,
            clipboard: &mut clipboard,
        },
        Err("transient display error".into()),
    );

    assert!(!finished, "primary windowless/keep_running host must stay alive to retry");
    assert_eq!(life, Life::Unopened);
    assert!(!handle.is_closed());
    assert_eq!(handle.failure().as_deref(), Some("transient display error"));
    assert_eq!(app_handle.window_error().as_deref(), Some("transient display error"));
    assert!(events.lock().unwrap().is_empty(), "terminal hooks must not run while host stays alive");
    assert!(startup_error.is_none());

    // Subsequent successful retry clears failure and window_error.
    let finished_ok = finish_create_core(
        FinishCreateState {
            life: &mut life,
            keep_running: true,
            dynamic: false,
            shown: true,
            gpu_loss_failed: false,
            closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
            startup_error: &mut startup_error,
            shared: &shared_core,
            native_handle: &handle,
            app: &mut typed,
            clipboard: &mut clipboard,
        },
        Ok(()),
    );
    assert!(!finished_ok);
    assert!(!handle.is_closed());
    assert_eq!(handle.failure(), None);
    assert_eq!(app_handle.window_error(), None);
    assert!(events.lock().unwrap().is_empty());
}

#[test]
fn healthy_open_keeps_failure_none_and_does_not_fire_failure_hooks() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let handle = WindowHandle::new("doc");
    let app = probe_app("Doc", (320.0, 200.0), Arc::clone(&events), handle.clone(), "doc")
    .on_open_failed(on_open_failed_probe)
    .on_close(on_close_probe);

    let mut typed = TypedWindowApp::from_app(app, Arc::new(|| {}));
    let shared_core = Arc::clone(&typed.shared.core);
    let mut life = Life::Unopened;
    life.show();
    let mut closed_for_quit_cleanup = false;
    let mut startup_error = None;
    let _mem = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&_mem);

    let finished = finish_create_core(
        FinishCreateState {
            life: &mut life,
            keep_running: false,
            dynamic: true,
            shown: true,
            gpu_loss_failed: false,
            closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
            startup_error: &mut startup_error,
            shared: &shared_core,
            native_handle: &handle,
            app: &mut typed,
            clipboard: &mut clipboard,
        },
        Ok(()),
    );

    assert!(!finished);
    assert!(!handle.is_closed());
    assert_eq!(handle.failure(), None);
    assert!(events.lock().unwrap().is_empty());

    // Normal close marks handle closed with failure() == None.
    handle.mark_closed(None);
    assert!(handle.is_closed());
    assert_eq!(handle.failure(), None);
}

#[test]
fn windowless_app_keeps_running_when_dynamic_window_fails_and_key_is_freed_for_retry() {
    let _drain = crate::windows::take_opened();
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(MockKeyedHost::new("main", true, false, false, None))),
        Some(Box::new(MockKeyedHost::new("tool", true, false, false, None))),
    ];

    // While "tool" is live, duplicate key is rejected and its returned handles are closed.
    let dup_app = App::new(AppSpec::new("Dup", (100.0, 80.0), || (), |_, _| el()));
    let dup_app_handle = dup_app.handle();
    let dup_win_handle = crate::open_window(WindowSpec::from_app("tool", dup_app));
    dup_win_handle.focus();
    assert!(dup_win_handle.headless_pending());
    let dup_spec = crate::windows::take_opened().pop().expect("queued dup spec");

    assert!(admit_open_spec(&hosts, dup_spec, |h| h.finished(), |h| h.key()).is_none());
    assert!(dup_win_handle.is_closed(), "duplicate-key handle must be closed immediately");
    let reason = dup_win_handle.failure().expect("duplicate-key failure reason");
    assert!(reason.contains("tool"), "failure reason must name taken key, got: {reason}");
    assert!(!dup_win_handle.headless_pending(), "queued requests on rejected handle must drop");
    assert!(dup_win_handle.take_headless().is_empty());
    dup_win_handle.show();
    assert!(dup_win_handle.take_headless().is_empty(), "later requests on rejected handle must drop");
    assert_eq!(dup_app_handle.window_error().as_deref(), Some(reason.as_str()));

    let dropped = Arc::new(AtomicUsize::new(0));
    let guard = DropCounter(Arc::clone(&dropped));
    dup_app_handle.update(move |_, _| { let _keep = &guard; });
    assert_eq!(dropped.load(Ordering::SeqCst), 1, "rejected AppHandle must drop updates");

    // Empty key is also rejected with a closed handle and failure reason.
    let empty_handle = crate::open_window(WindowSpec::new("", AppSpec::new("Empty", (80.0, 60.0), || (), |_, _| el())));
    let empty_spec = crate::windows::take_opened().pop().expect("queued empty spec");
    assert!(admit_open_spec(&hosts, empty_spec, |h| h.finished(), |h| h.key()).is_none());
    assert!(empty_handle.is_closed());
    assert_eq!(empty_handle.failure().as_deref(), Some("empty window key"));

    // Simulate failed first create finishing "tool" while windowless "main" stays alive.
    hosts[1] = Some(Box::new(MockKeyedHost::new(
        "tool", true, false, true, Some("could not create the window tool: no surface".into()),
    )));

    let mut any_shown = false;
    let mut startup_error = None;
    let keeps_running = collect_startup_errors(&mut hosts, &mut any_shown, &mut startup_error);
    assert!(keeps_running, "windowless primary host keeps loop alive");
    assert!(startup_error.is_none(), "secondary open failure must not fail the whole app run");

    // Immediate retry with the same key succeeds even before the finished slot is compacted.
    let retry_handle = crate::open_window(WindowSpec::new("tool", AppSpec::new("Tool", (100.0, 80.0), || (), |_, _| el())));
    let retry_spec = crate::windows::take_opened().pop().expect("queued retry spec");
    let admitted = admit_open_spec(&hosts, retry_spec, |h| h.finished(), |h| h.key());
    assert!(admitted.is_some(), "same key must be admitted once failed host finished");
    assert!(!retry_handle.is_closed());
    assert_eq!(retry_handle.failure(), None);
}

#[test]
fn unbound_closed_handle_drops_queued_requests_and_ignores_late_bind() {
    let handle = WindowHandle::new("late");
    handle.focus();
    handle.set_position((5, 6));
    assert!(handle.headless_pending());

    handle.mark_closed(Some("rejected".into()));
    assert!(handle.is_closed());
    assert_eq!(handle.failure().as_deref(), Some("rejected"));
    assert!(!handle.headless_pending());
    assert!(handle.take_headless().is_empty());

    let seen = Arc::new(AtomicUsize::new(0));
    let seen_cb = Arc::clone(&seen);
    handle.bind_callback(
        Arc::new(move |_| { seen_cb.fetch_add(1, Ordering::SeqCst); }),
        9,
    );
    handle.open();
    handle.close();
    assert_eq!(seen.load(Ordering::SeqCst), 0, "late bind_callback must not revive closed handle");
}

#[test]
fn pending_shared_windows_close_when_parent_shared_closes() {
    let shared: Shared<()> = Shared::default();
    let pending = WindowHandle::new("aux");
    assert!(shared.push_shared_window(
        SharedWindowSpec::new("aux", "Aux", (100.0, 80.0), |_, _| el()),
        pending.clone(),
    ));
    assert!(!pending.is_closed());

    shared.close_host();
    assert!(pending.is_closed());
    assert_eq!(pending.failure().as_deref(), Some("parent window is closed"));
}

#[test]
fn shared_window_external_destroy_marks_closed_runs_on_close_once_flushes_clipboard_and_frees_key() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let handle = WindowHandle::new("console");
    let primary_rt = crate::runtime::Runtime::new(
        ProbeState { events: Arc::clone(&events), handle: handle.clone(), tag: "console" },
        empty_view,
        (300.0, 200.0),
        Env::default(),
    );
    let shared_state = SharedState::empty();
    let primary_host = crate::app::shared_runtime::HostRuntime::from_owned_with_shared(
        Box::new(primary_rt),
        Rc::clone(&shared_state),
        Arc::new(|| {}),
        crate::app::shared_runtime::SharedWindowDefaults::default(),
    );

    fn on_close_copy(s: &mut ProbeState, tx: &mut Tx) {
        tx.copy_text_or_html("destroyed-copy".to_owned(), None);
        s.tag = "destroyed";
        s.events.lock().unwrap().push("close".into());
    }

    let secondary_spec = SharedWindowSpec::new("console", "Console", (240.0, 160.0), empty_view)
        .on_close(on_close_copy);
    let mut typed = TypedWindowApp::from_shared_spec(secondary_spec, Rc::clone(&shared_state), Arc::new(|| {}));
    let shared_core = Arc::clone(&typed.shared.core);
    shared_core.set_visible(true);
    handle.set_shown(true);

    let mut life = Life::Unopened;
    life.show();
    let mut closed_for_quit_cleanup = false;
    let mut popup = crate::popup_menu::Presenter::new(Arc::new(|| {}));
    let mut file_dialog = crate::file_dialog::Presenter::new(Arc::new(|| {}));
    let mem = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&mem);

    let outcome = finish_destroyed_core(FinishDestroyedState {
        life: &mut life,
        keep_running: false,
        window_existed: true,
        closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
        shared: &shared_core,
        native_handle: &handle,
        popup: &mut popup,
        file_dialog: &mut file_dialog,
        app: &mut typed,
        clipboard: &mut clipboard,
    });

    assert_eq!(outcome, DestroyedOutcome::Finished { quit_after: None });
    assert!(life.finished());
    assert!(closed_for_quit_cleanup);
    assert!(handle.is_closed(), "external destroy must mark non-keep_running handle closed");
    assert_eq!(handle.failure(), None);
    assert_eq!(*events.lock().unwrap(), vec!["close"]);
    assert_eq!(mem.text().as_deref().map(String::as_str), Some("destroyed-copy"));
    assert_eq!(primary_host.with_state_ref(|s| s.tag), "destroyed");

    // Second call is idempotent and must not re-fire on_close.
    let second = finish_destroyed_core(FinishDestroyedState {
        life: &mut life,
        keep_running: false,
        window_existed: false,
        closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
        shared: &shared_core,
        native_handle: &handle,
        popup: &mut popup,
        file_dialog: &mut file_dialog,
        app: &mut typed,
        clipboard: &mut clipboard,
    });
    assert_eq!(second, DestroyedOutcome::Finished { quit_after: None });
    assert_eq!(events.lock().unwrap().len(), 1);

    // Same key "console" is immediately admitted once the destroyed host finished.
    let hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(MockKeyedHost::new("main", true, true, false, None))),
        Some(Box::new(MockKeyedHost::new("console", false, true, true, None))),
    ];
    let reopen_handle = WindowHandle::new("console");
    let reopen_spec = crate::AnyWindowSpec::shared_secondary(
        SharedWindowSpec::new("console", "Console", (240.0, 160.0), empty_view),
        Rc::clone(&shared_state),
        reopen_handle.clone(),
    );
    assert!(admit_open_spec(&hosts, reopen_spec, |h| h.finished(), |h| h.key()).is_some());
    assert!(!reopen_handle.is_closed());
    assert_eq!(reopen_handle.failure(), None);
}

#[test]
fn keep_running_external_destroy_matrix_preserves_handle_and_recreates_on_reveal() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let handle = WindowHandle::new("panel");
    let app = probe_app("Panel", (260.0, 180.0), Arc::clone(&events), handle.clone(), "panel")
        .keep_running()
        .on_close(on_close_probe);
    let mut typed = TypedWindowApp::from_app(app, Arc::new(|| {}));
    let shared_core = Arc::clone(&typed.shared.core);
    let mut popup = crate::popup_menu::Presenter::new(Arc::new(|| {}));
    let mut file_dialog = crate::file_dialog::Presenter::new(Arc::new(|| {}));
    let mem = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&mem);

    // Shown -> Hidden: runs on_close once, clears visible/shown flags, keeps handle open.
    let mut life = Life::Unopened;
    life.show();
    shared_core.set_visible(true);
    handle.set_shown(true);
    let mut closed_for_quit_cleanup = false;
    let shown_out = finish_destroyed_core(FinishDestroyedState {
        life: &mut life,
        keep_running: true,
        window_existed: true,
        closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
        shared: &shared_core,
        native_handle: &handle,
        popup: &mut popup,
        file_dialog: &mut file_dialog,
        app: &mut typed,
        clipboard: &mut clipboard,
    });
    assert_eq!(shown_out, DestroyedOutcome::KeptRunning { quit_after: None });
    let hidden_stamp = life.hidden_at().expect("Shown must transition to Hidden");
    assert!(!shared_core.is_visible());
    assert!(!handle.native.shown.load(Ordering::Acquire));
    assert!(!handle.is_closed());
    assert_eq!(events.lock().unwrap().len(), 1);

    // Hidden -> Hidden: preserves stamp and does not re-fire on_close.
    let hidden_out = finish_destroyed_core(FinishDestroyedState {
        life: &mut life,
        keep_running: true,
        window_existed: true,
        closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
        shared: &shared_core,
        native_handle: &handle,
        popup: &mut popup,
        file_dialog: &mut file_dialog,
        app: &mut typed,
        clipboard: &mut clipboard,
    });
    assert_eq!(hidden_out, DestroyedOutcome::KeptRunning { quit_after: None });
    assert_eq!(life, Life::Hidden { at: hidden_stamp });
    assert!(!handle.is_closed());
    assert_eq!(events.lock().unwrap().len(), 1);

    // Unopened -> Unopened: keeps handle open and does not fire on_close.
    let mut unopened = Life::Unopened;
    let unopened_out = finish_destroyed_core(FinishDestroyedState {
        life: &mut unopened,
        keep_running: true,
        window_existed: true,
        closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
        shared: &shared_core,
        native_handle: &handle,
        popup: &mut popup,
        file_dialog: &mut file_dialog,
        app: &mut typed,
        clipboard: &mut clipboard,
    });
    assert_eq!(unopened_out, DestroyedOutcome::KeptRunning { quit_after: None });
    assert_eq!(unopened, Life::Unopened);
    assert!(!handle.is_closed());
    assert_eq!(events.lock().unwrap().len(), 1);

    // With self.win cleared, next open()/show() sees Found::Missing and recreates the window.
    let open_effects: Vec<_> = Reveal::Open.effects(Found::Missing).into_iter().collect();
    let show_effects: Vec<_> = Reveal::Show.effects(Found::Missing).into_iter().collect();
    assert!(open_effects.contains(&RevealEffect::Create));
    assert!(show_effects.contains(&RevealEffect::Create));
}

#[test]
fn external_destroy_suppresses_duplicate_on_close_and_surfaces_quit_or_relaunch() {
    let make_case = |on_close: fn(&mut ProbeState, &mut Tx)| {
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let handle = WindowHandle::new("doc");
        let app = probe_app("Doc", (200.0, 140.0), Arc::clone(&events), handle.clone(), "doc")
            .on_close(on_close);
        let typed = TypedWindowApp::from_app(app, Arc::new(|| {}));
        let mem = crate::clipboard::memory();
        let mut clipboard = crate::clipboard::Client::default();
        clipboard.use_memory(&mem);
        (events, handle, typed, mem, clipboard)
    };

    // closed_for_quit_cleanup == true suppresses duplicate on_close.
    let (events, handle, mut typed, _mem, mut clipboard) = make_case(on_close_probe);
    let shared_core = Arc::clone(&typed.shared.core);
    let mut life = Life::Unopened;
    life.show();
    let mut closed_for_quit_cleanup = true;
    let mut popup = crate::popup_menu::Presenter::new(Arc::new(|| {}));
    let mut file_dialog = crate::file_dialog::Presenter::new(Arc::new(|| {}));
    let out = finish_destroyed_core(FinishDestroyedState {
        life: &mut life,
        keep_running: false,
        window_existed: true,
        closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
        shared: &shared_core,
        native_handle: &handle,
        popup: &mut popup,
        file_dialog: &mut file_dialog,
        app: &mut typed,
        clipboard: &mut clipboard,
    });
    assert_eq!(out, DestroyedOutcome::Finished { quit_after: None });
    assert!(life.finished());
    assert!(handle.is_closed());
    assert!(events.lock().unwrap().is_empty(), "already-run quit-cleanup close must not re-fire on_close");

    // Tx::quit() inside on_close surfaces After::Exit.
    fn on_close_quit(_: &mut ProbeState, tx: &mut Tx) { tx.quit(); }
    let (_events_q, handle_q, mut typed_q, _mem_q, mut clipboard_q) = make_case(on_close_quit);
    let shared_q = Arc::clone(&typed_q.shared.core);
    let mut life_q = Life::Unopened;
    life_q.show();
    let mut cleaned_q = false;
    let out_q = finish_destroyed_core(FinishDestroyedState {
        life: &mut life_q,
        keep_running: false,
        window_existed: true,
        closed_for_quit_cleanup: &mut cleaned_q,
        shared: &shared_q,
        native_handle: &handle_q,
        popup: &mut popup,
        file_dialog: &mut file_dialog,
        app: &mut typed_q,
        clipboard: &mut clipboard_q,
    });
    assert_eq!(out_q, DestroyedOutcome::Finished { quit_after: Some(crate::quit::After::Exit) });

    // Tx::relaunch() inside on_close on keep_running surfaces After::Relaunch.
    fn on_close_relaunch(_: &mut ProbeState, tx: &mut Tx) { tx.relaunch(); }
    let (_events_r, handle_r, mut typed_r, _mem_r, mut clipboard_r) = make_case(on_close_relaunch);
    let shared_r = Arc::clone(&typed_r.shared.core);
    let mut life_r = Life::Unopened;
    life_r.show();
    let mut cleaned_r = false;
    let out_r = finish_destroyed_core(FinishDestroyedState {
        life: &mut life_r,
        keep_running: true,
        window_existed: true,
        closed_for_quit_cleanup: &mut cleaned_r,
        shared: &shared_r,
        native_handle: &handle_r,
        popup: &mut popup,
        file_dialog: &mut file_dialog,
        app: &mut typed_r,
        clipboard: &mut clipboard_r,
    });
    assert_eq!(out_r, DestroyedOutcome::KeptRunning { quit_after: Some(crate::quit::After::Relaunch) });
    assert!(!handle_r.is_closed());
}

#[test]
fn drain_host_shared_windows_drains_finished_host_while_primary_lives_and_rejects_otherwise() {
    let shared_state: Rc<SharedState<()>> = SharedState::empty();

    // While a loop-keeping primary host is alive and not quitting, a finished host's pending
    // shared window (queued in on_close) is drained and admissible under the same key.
    let reopen_handle = WindowHandle::new("console");
    let reopen_spec = crate::AnyWindowSpec::shared_secondary(
        SharedWindowSpec::new("console", "Console", (220.0, 140.0), |_, _| el()),
        Rc::clone(&shared_state),
        reopen_handle.clone(),
    );
    let mut live_hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(MockKeyedHost::with_pending("main", true, false, Vec::new()))),
        Some(Box::new(MockKeyedHost::with_pending("console", false, true, vec![reopen_spec]))),
    ];
    let drained = drain_host_shared_windows(&mut live_hosts, false);
    assert_eq!(drained.len(), 1);
    assert!(!reopen_handle.is_closed());
    let spec = drained.into_iter().next().unwrap();
    assert!(admit_open_spec(&live_hosts, spec, |h| h.finished(), |h| h.key()).is_some());

    // When no loop-keeping host remains alive, queued shared windows are rejected cleanly.
    let orphan_handle = WindowHandle::new("console");
    let orphan_spec = crate::AnyWindowSpec::shared_secondary(
        SharedWindowSpec::new("console", "Console", (220.0, 140.0), |_, _| el()),
        Rc::clone(&shared_state),
        orphan_handle.clone(),
    );
    let mut dead_hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(MockKeyedHost::with_pending("main", true, true, Vec::new()))),
        Some(Box::new(MockKeyedHost::with_pending("console", false, true, vec![orphan_spec]))),
    ];
    assert!(drain_host_shared_windows(&mut dead_hosts, false).is_empty());
    assert!(orphan_handle.is_closed());
    assert_eq!(orphan_handle.failure().as_deref(), Some("parent window is closed"));

    // When quitting is already in progress, queued shared windows are also rejected cleanly.
    let quitting_handle = WindowHandle::new("console");
    let quitting_spec = crate::AnyWindowSpec::shared_secondary(
        SharedWindowSpec::new("console", "Console", (220.0, 140.0), |_, _| el()),
        Rc::clone(&shared_state),
        quitting_handle.clone(),
    );
    let mut quitting_hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(MockKeyedHost::with_pending("main", true, false, Vec::new()))),
        Some(Box::new(MockKeyedHost::with_pending("console", false, true, vec![quitting_spec]))),
    ];
    assert!(drain_host_shared_windows(&mut quitting_hosts, true).is_empty());
    assert!(quitting_handle.is_closed());
    assert_eq!(quitting_handle.failure().as_deref(), Some("parent window is closed"));
}

#[test]
fn on_close_queuing_open_shared_window_and_quit_rejects_pending_opens_without_leaking_unbound() {
    let _drain = crate::windows::take_opened();
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let handle = WindowHandle::new("console");
    let primary_rt = crate::runtime::Runtime::new(
        ProbeState { events: Arc::clone(&events), handle: handle.clone(), tag: "console" },
        empty_view,
        (300.0, 200.0),
        Env::default(),
    );
    let shared_state = SharedState::empty();
    let primary_host = crate::app::shared_runtime::HostRuntime::from_owned_with_shared(
        Box::new(primary_rt),
        Rc::clone(&shared_state),
        Arc::new(|| {}),
        crate::app::shared_runtime::SharedWindowDefaults::default(),
    );

    fn on_close_reopen_and_quit(s: &mut ProbeState, tx: &mut Tx) {
        s.handle = tx.open_shared_window(SharedWindowSpec::new("console", "Console", (220.0, 140.0), empty_view));
        tx.quit();
    }

    let secondary_spec = SharedWindowSpec::new("console", "Console", (220.0, 140.0), empty_view)
        .on_close(on_close_reopen_and_quit);
    let mut typed = TypedWindowApp::from_shared_spec(secondary_spec, Rc::clone(&shared_state), Arc::new(|| {}));
    let shared_core = Arc::clone(&typed.shared.core);
    let mut life = Life::Unopened;
    life.show();
    let mut closed_for_quit_cleanup = false;
    let mut popup = crate::popup_menu::Presenter::new(Arc::new(|| {}));
    let mut file_dialog = crate::file_dialog::Presenter::new(Arc::new(|| {}));
    let mem = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&mem);

    let outcome = finish_destroyed_core(FinishDestroyedState {
        life: &mut life,
        keep_running: false,
        window_existed: true,
        closed_for_quit_cleanup: &mut closed_for_quit_cleanup,
        shared: &shared_core,
        native_handle: &handle,
        popup: &mut popup,
        file_dialog: &mut file_dialog,
        app: &mut typed,
        clipboard: &mut clipboard,
    });
    assert_eq!(outcome, DestroyedOutcome::Finished { quit_after: Some(crate::quit::After::Exit) });
    assert!(typed.has_pending_shared_windows());

    let reopen_handle = primary_host.with_state_ref(|s| s.handle.clone());
    assert!(!reopen_handle.is_closed(), "handle waits for turn cleanup until rejected");
    let pending_specs = typed.take_pending_shared_windows();
    assert_eq!(pending_specs.len(), 1);

    let opened_handle = crate::open_window(WindowSpec::new("extra", AppSpec::new("Extra", (120.0, 80.0), || (), |_, _| el())));
    let opened_specs = crate::windows::take_opened();
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(MockKeyedHost::with_pending("main", true, false, Vec::new()))),
        Some(Box::new(MockKeyedHost::with_pending("console", false, true, pending_specs))),
    ];

    // Simulate cleanup.rs rejecting pending opens while event_loop.exiting() or quit_cleanup.is_active().
    reject_pending_opens(&mut hosts, opened_specs);
    assert!(reopen_handle.is_closed(), "shared handle queued alongside Tx::quit must not leak unbound");
    assert_eq!(reopen_handle.failure().as_deref(), Some("parent window is closed"));
    assert!(opened_handle.is_closed(), "open_window handle queued while exiting must close cleanly");
    assert_eq!(opened_handle.failure().as_deref(), Some("parent window is closed"));
}

#[test]
fn el_and_tx_size_invariants_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::{cleanup_hosts, collect_quit_cleanup_hooks};
use crate::app::shared_runtime::SharedPeerGuard;
use crate::quit::{Effect, Event, State as QuitState, step as quit_step};
use crate::window::host::app::{TypedWindowApp, WindowApp};
use crate::window::host::lifecycle::close::should_retire_as_app_owner;
use crate::window::{AnyHost, WakeEvent};
use crate::{App, AppSpec, Cx, El, el};

fn step_quit(state: &mut QuitState) -> impl FnMut(Event) -> Vec<Effect> + '_ {
    move |event| {
        let (next, effects) = quit_step(*state, event);
        *state = next;
        effects
    }
}

/// Host double with explicit retired-owner, main-window, hook and drop logging for
/// `cleanup_hosts` peer-lifecycle tests.
struct PeerHost {
    events: Rc<RefCell<Vec<String>>>,
    name: &'static str,
    keeps_loop: bool,
    retired_owner: bool,
    key: Option<&'static str>,
    has_quit_request_hook: bool,
    cleanup_timeout: Option<Duration>,
    live_peers: Arc<AtomicUsize>,
    finished: Rc<Cell<bool>>,
    terminated: bool,
    log_drop: bool,
}

impl PeerHost {
    #[allow(clippy::too_many_arguments)]
    fn new(
        name: &'static str,
        keeps_loop: bool,
        retired_owner: bool,
        key: Option<&'static str>,
        has_quit_request_hook: bool,
        cleanup_timeout: Option<Duration>,
        live_peers: Arc<AtomicUsize>,
        finished: Rc<Cell<bool>>,
        events: Rc<RefCell<Vec<String>>>,
    ) -> Self {
        Self {
            events,
            name,
            keeps_loop,
            retired_owner,
            key,
            has_quit_request_hook,
            cleanup_timeout,
            live_peers,
            finished,
            terminated: false,
            log_drop: false,
        }
    }

    fn with_drop_log(mut self) -> Self {
        self.log_drop = true;
        self
    }
}

impl Drop for PeerHost {
    fn drop(&mut self) {
        if self.log_drop {
            self.events.borrow_mut().push(format!("{}:drop", self.name));
        }
    }
}

impl AnyHost for PeerHost {
    fn resumed(&mut self, _: &ActiveEventLoop) {}
    fn user_event(&mut self, _: &ActiveEventLoop, _: WakeEvent) {}
    fn owns(&self, _: WindowId) -> bool { false }
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    fn finished(&self) -> bool { self.finished.get() }
    fn keeps_loop(&self) -> bool { self.keeps_loop }
    fn is_retired_owner(&self) -> bool { self.retired_owner }
    fn key(&self) -> Option<&str> { self.key }
    fn has_quit_request(&self) -> bool { self.has_quit_request_hook }
    fn quit_cleanup_timeout(&self) -> Option<Duration> { self.cleanup_timeout }

    fn quit_hook(&mut self) {
        self.events.borrow_mut().push(format!("{}:quit_hook", self.name));
    }

    fn terminate(&mut self) {
        if self.terminated { return; }
        self.terminated = true;
        self.finished.set(true);
        self.events.borrow_mut().push(format!("{}:terminate", self.name));
    }

    fn reap_if_orphaned_owner(&mut self) -> bool {
        if self.retired_owner && !self.finished.get() && self.live_peers.load(Ordering::Acquire) == 0 {
            self.finished.set(true);
            self.events.borrow_mut().push(format!("{}:reaped", self.name));
            true
        } else {
            false
        }
    }
}

#[test]
fn should_retire_as_app_owner_truth_table() {
    for &quitting in &[false, true] {
        for &exiting in &[false, true] {
            for &keep_running in &[false, true] {
                for &already_retired in &[false, true] {
                    for &has_live_peers in &[false, true] {
                        let expected = !quitting
                            && !exiting
                            && !keep_running
                            && !already_retired
                            && has_live_peers;
                        assert_eq!(
                            should_retire_as_app_owner(
                                quitting,
                                exiting,
                                keep_running,
                                already_retired,
                                has_live_peers,
                            ),
                            expected,
                            "quitting={quitting} exiting={exiting} keep_running={keep_running} already_retired={already_retired} has_live_peers={has_live_peers}",
                        );
                    }
                }
            }
        }
    }
    assert!(should_retire_as_app_owner(false, false, false, false, true));
    assert!(!should_retire_as_app_owner(true, false, false, false, true), "quitting");
    assert!(!should_retire_as_app_owner(false, true, false, false, true), "exiting");
    assert!(!should_retire_as_app_owner(false, false, true, false, true), "keep_running");
    assert!(!should_retire_as_app_owner(false, false, false, true, true), "already retired");
    assert!(!should_retire_as_app_owner(false, false, false, false, false), "no live shared peers");
}

#[test]
fn retired_app_owner_stays_for_a_live_peer_then_runs_quit_hooks_on_the_last_main_close() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let live_peers = Arc::new(AtomicUsize::new(1));
    let owner_finished = Rc::new(Cell::new(false));
    let peer_finished = Rc::new(Cell::new(false));
    let owner = PeerHost::new(
        "owner",
        false,
        true,
        None,
        true,
        Some(Duration::from_millis(750)),
        Arc::clone(&live_peers),
        Rc::clone(&owner_finished),
        Rc::clone(&events),
    )
    .with_drop_log();
    let peer = PeerHost::new(
        "peer-1",
        true,
        false,
        Some("peer-1"),
        false,
        None,
        Arc::clone(&live_peers),
        Rc::clone(&peer_finished),
        Rc::clone(&events),
    )
    .with_drop_log();
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(owner)), Some(Box::new(peer))];
    let mut quit_state = QuitState::Running;

    // The keep-alive peer is live: the app keeps running, the retired owner is not reaped or
    // dropped, and its hooks stay visible to the quit subsystem.
    let should_exit = cleanup_hosts(
        &mut hosts,
        &mut Vec::new(),
        true,
        false,
        false,
        step_quit(&mut quit_state),
    );
    assert!(!should_exit, "a live keep-alive peer keeps the app running");
    assert!(!owner_finished.get());
    assert!(!peer_finished.get());
    assert!(hosts[0].is_some(), "retired owner stays in its host slot");
    assert!(hosts[1].is_some(), "live peer stays in its host slot");
    {
        let log = events.borrow();
        assert!(!log.iter().any(|entry| entry == "owner:reaped"), "{log:?}");
        assert!(!log.iter().any(|entry| entry == "owner:drop"), "{log:?}");
    }
    // Inspect the live host slice directly rather than process-global quit atomics so parallel
    // cleanup_hosts tests in this binary cannot race on the shared globals.
    let live_main = hosts.iter().flatten().filter(|h| !h.finished() && h.keeps_loop()).count();
    assert_eq!(live_main, 1, "only the live peer counts as a main host");
    let has_quit_request = hosts.iter().flatten().any(|h| !h.finished() && h.has_quit_request());
    assert!(has_quit_request, "retired owner keeps its quit-request hook visible");
    let allowed = super::quit_request_hosts(
        &mut hosts,
        |h| h.has_quit_request().then_some(crate::QuitResponse::Defer),
        |h| h.finished(),
    );
    assert!(!allowed, "retired owner's quit-request hook can still defer quit");
    let (slots, timeout) = collect_quit_cleanup_hooks(&hosts);
    assert_eq!(slots, vec![0], "retired owner's cleanup hook is still collected");
    assert_eq!(timeout, Duration::from_millis(750));

    // The last main peer finishes: cleanup exits the app and still runs the retired owner's
    // quit hook instead of reaping it away first.
    peer_finished.set(true);
    live_peers.store(0, Ordering::Release);
    events.borrow_mut().clear();
    let should_exit = cleanup_hosts(
        &mut hosts,
        &mut Vec::new(),
        true,
        false,
        false,
        step_quit(&mut quit_state),
    );
    assert!(should_exit, "finishing the last main window exits the app");
    {
        let log = events.borrow();
        assert!(
            log.iter().any(|entry| entry == "owner:quit_hook"),
            "retired owner's quit hook must run on the last main close: {log:?}",
        );
        assert!(
            !log.iter().any(|entry| entry == "owner:reaped"),
            "retired owner must not be reaped on the exit turn: {log:?}",
        );
        assert!(log.iter().any(|entry| entry == "owner:terminate"), "{log:?}");
        assert!(log.iter().any(|entry| entry == "peer-1:terminate"), "{log:?}");
    }
    assert!(hosts.iter().all(Option::is_none), "orderly exit drops both host slots");
}

#[test]
fn orphaned_retired_owner_is_reaped_without_stopping_an_unrelated_root_window() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let live_peers = Arc::new(AtomicUsize::new(0));
    let owner_finished = Rc::new(Cell::new(false));
    let other_finished = Rc::new(Cell::new(false));
    let owner = PeerHost::new(
        "app-a-owner",
        false,
        true,
        None,
        false,
        None,
        Arc::clone(&live_peers),
        Rc::clone(&owner_finished),
        Rc::clone(&events),
    )
    .with_drop_log();
    let other = PeerHost::new(
        "app-b",
        true,
        false,
        Some("main-b"),
        false,
        None,
        Arc::clone(&live_peers),
        Rc::clone(&other_finished),
        Rc::clone(&events),
    )
    .with_drop_log();
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(owner)), Some(Box::new(other))];
    let mut quit_state = QuitState::Running;

    let should_exit = cleanup_hosts(
        &mut hosts,
        &mut Vec::new(),
        true,
        false,
        false,
        step_quit(&mut quit_state),
    );
    assert!(!should_exit, "another root window keeps the event loop running");
    {
        let log = events.borrow();
        assert!(
            log.iter().any(|entry| entry == "app-a-owner:reaped"),
            "orphaned retired owner is reaped: {log:?}",
        );
        assert!(
            !log.iter().any(|entry| entry.starts_with("app-a-owner:quit_hook"))
                && !log.iter().any(|entry| entry.starts_with("app-a-owner:terminate")),
            "reaping an orphan must not quit or terminate the other app: {log:?}",
        );
        assert!(!log.iter().any(|entry| entry == "app-b:reaped"), "{log:?}");
        assert!(!log.iter().any(|entry| entry == "app-b:drop"), "{log:?}");
    }
    assert!(owner_finished.get());
    assert!(!other_finished.get());
    assert!(hosts[0].is_none(), "reaped orphan retired owner is dropped");
    assert!(hosts[1].is_some(), "unrelated root window stays alive");
}

#[test]
fn shared_peer_guard_and_typed_window_apps_distinguish_primary_from_secondary() {
    fn view(_: &(), _: &mut Cx<()>) -> El { el() }

    let primary_app = App::new(AppSpec::new("Primary", (100.0, 100.0), || (), view));
    let mut primary = TypedWindowApp::from_app(primary_app, Arc::new(|| {}));
    let defaults = primary.shared_defaults.clone().expect("primary has shared defaults");
    let secondary_app = App::new(AppSpec::new("Secondary", (100.0, 100.0), || (), view));
    let mut secondary = TypedWindowApp::from_app(secondary_app, Arc::new(|| {}));
    secondary.shared_defaults = Some(defaults.clone());
    assert_eq!(defaults.owner_app_id, primary.shared.core.id());
    assert_ne!(
        defaults.owner_app_id,
        secondary.shared.core.id(),
        "secondary has its own shared core distinct from the owner app id",
    );

    let live = Arc::clone(&defaults.live_peer_count);
    assert_eq!(live.load(Ordering::Acquire), 0);
    assert!(!primary.has_live_shared_peers());
    assert!(!secondary.has_live_shared_peers());

    let first = SharedPeerGuard::new(&live);
    assert_eq!(live.load(Ordering::Acquire), 1);
    assert!(primary.has_live_shared_peers(), "primary sees live shared peers");
    assert!(
        !secondary.has_live_shared_peers(),
        "secondary must report no live peers even while the primary has some",
    );
    let second = SharedPeerGuard::new(&live);
    assert_eq!(live.load(Ordering::Acquire), 2);
    assert!(primary.has_live_shared_peers());
    assert!(!secondary.has_live_shared_peers());
    drop(first);
    assert_eq!(live.load(Ordering::Acquire), 1);
    assert!(primary.has_live_shared_peers());
    drop(second);
    assert_eq!(live.load(Ordering::Acquire), 0);
    assert!(!primary.has_live_shared_peers());
    assert!(!secondary.has_live_shared_peers());

    // Secondary focus points the owner's menu routing at the peer; owner focus clears it.
    primary.set_menu_focus(true);
    assert!(Arc::ptr_eq(&primary.shared.menu_dispatch_target(), &primary.shared));
    secondary.set_menu_focus(true);
    assert!(Arc::ptr_eq(&primary.shared.menu_dispatch_target(), &secondary.shared));
    secondary.set_menu_focus(false);
    assert!(
        Arc::ptr_eq(&primary.shared.menu_dispatch_target(), &primary.shared),
        "blurring a secondary restores owner menu dispatch",
    );
    // A late blur from the owner or a different peer must not clear the newly focused peer.
    secondary.set_menu_focus(true);
    primary.set_menu_focus(false);
    assert!(
        Arc::ptr_eq(&primary.shared.menu_dispatch_target(), &secondary.shared),
        "blurring the owner must not clear the focused peer's target",
    );
    let other_peer = Arc::new(crate::app::Shared::default());
    primary.shared.set_focused_menu_target(Some(&other_peer));
    secondary.set_menu_focus(false);
    assert!(
        Arc::ptr_eq(&primary.shared.menu_dispatch_target(), &other_peer),
        "a late blur from an older peer must not clear a newer focused peer",
    );
    secondary.set_menu_focus(true);
    primary.clear_menu_focus();
    assert!(
        Arc::ptr_eq(&primary.shared.menu_dispatch_target(), &secondary.shared),
        "owner clear_menu_focus must not clear the peer's target",
    );
    secondary.clear_menu_focus();
    assert!(Arc::ptr_eq(&primary.shared.menu_dispatch_target(), &primary.shared));

    secondary.set_menu_focus(true);
    primary.set_menu_focus(true);
    assert!(
        Arc::ptr_eq(&primary.shared.menu_dispatch_target(), &primary.shared),
        "focusing the owner restores owner menu dispatch",
    );
    secondary.set_menu_focus(true);
    secondary.clear_menu_focus();
    assert!(Arc::ptr_eq(&primary.shared.menu_dispatch_target(), &primary.shared));
    let _ = (&mut primary, &mut secondary, &live);
}

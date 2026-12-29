use std::sync::Arc;

use super::*;
use crate::app::Shared;
use crate::{AppSpec, Cx, El, Env, SharedWindowSpec, Tx, el};

fn app() -> App<Vec<u32>> {
    App::new(AppSpec::new("Workspace", (100.0, 100.0), Vec::new, |_, _| el()))
}

fn item(id: &str) -> MenuItem<Vec<u32>> {
    MenuItem::new("Act", |s: &mut Vec<u32>, _| s.push(1)).id(id)
}

fn drain_queued(app: &App<Vec<u32>>, state: &mut Vec<u32>) {
    for update in app.shared.take().updates {
        update(state, &mut Tx::default());
    }
}

#[test]
fn two_menu_guards_keep_the_shared_menu_running_until_the_last_drops() {
    let app = app().menu_item(item("act"));
    let g1 = MenuGuard::attach(&app.shared, true);
    let g2 = MenuGuard::attach(&app.shared, true);
    let handle = app.handle();
    let shared = app.shared.clone();

    {
        let state = shared.menus.hub().core.state.lock().unwrap();
        assert!(state.presence.running(), "two guards keep the menu running");
        assert_eq!(state.descriptions.len(), 1);
    }

    fire(&shared, "act").unwrap();
    let mut state = Vec::new();
    drain_queued(&app, &mut state);
    assert_eq!(state, [1], "first guard dispatches menu actions");

    drop(g1);
    {
        let guard_state = shared.menus.hub().core.state.lock().unwrap();
        assert!(
            guard_state.presence.running(),
            "dropping one of two guards must keep Presence running",
        );
        assert!(!matches!(guard_state.presence, Presence::Absent));
        assert_eq!(
            guard_state.descriptions.len(),
            1,
            "dropping one guard must not clear the shared menu snapshot",
        );
    }
    handle
        .set_menu([item("replaced")])
        .expect("set_menu still succeeds while the second guard is attached");
    assert_eq!(
        shared.menus.hub().core.state.lock().unwrap().descriptions[0].meta.id,
        "replaced",
    );
    fire(&shared, "replaced").unwrap();
    drain_queued(&app, &mut state);
    assert_eq!(state, [1, 1], "fire still dispatches after one guard drops");

    drop(g2);
    {
        let guard_state = shared.menus.hub().core.state.lock().unwrap();
        assert!(
            matches!(guard_state.presence, Presence::Absent),
            "dropping the last guard returns Presence to Absent",
        );
        assert!(
            guard_state.descriptions.is_empty(),
            "dropping the last guard clears the shared descriptions",
        );
    }
    assert_eq!(
        fire(&shared, "replaced"),
        Err(MenuError::NotRunning),
        "fire reports NotRunning once the last guard drops",
    );
}

#[derive(Default)]
struct RouteState {
    seen: Vec<String>,
}

fn route_view(_: &RouteState, _: &mut Cx<RouteState>) -> El {
    el()
}

fn routing_app() -> App<RouteState> {
    App::new(AppSpec::new("Workspace", (200.0, 120.0), RouteState::default, route_view)).menu_item(
        MenuItem::new("Act", |s: &mut RouteState, tx: &mut Tx| {
            let key = tx.window_key().unwrap_or("none").to_owned();
            s.seen.push(key);
            tx.set_title("updated");
        })
        .id("act"),
    )
}

fn closing_app() -> App<RouteState> {
    App::new(AppSpec::new("Workspace", (200.0, 120.0), RouteState::default, route_view)).menu_item(
        MenuItem::new("Close", |s: &mut RouteState, tx: &mut Tx| {
            s.seen.push(tx.window_key().unwrap_or("none").to_owned());
            tx.close_window();
        })
        .id("close"),
    )
}

fn peer_title(rt: &mut crate::Runtime<RouteState>, key: &str) -> Option<String> {
    rt.with_window(key, |w| w.window_title().map(str::to_owned)).flatten()
}

#[test]
fn focused_shared_window_routes_native_menu_picks_end_to_end() {
    let mut app = routing_app();
    let owner_shared = app.shared.clone();
    let _guard = MenuGuard::attach(&owner_shared, true);
    app.shared_window(
        SharedWindowSpec::new("win-2", "win-2", (180.0, 100.0), route_view).keep_app_alive(),
    );
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    rt.window_focus(true);
    assert_eq!(rt.focused_window_key(), Some("main"));
    assert_eq!(rt.shared_window_keys(), ["win-2"]);

    fire(&owner_shared, "act").unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen, ["main"]);
    assert_eq!(rt.window_title(), Some("updated"));
    assert_eq!(peer_title(&mut rt, "win-2").as_deref(), Some("win-2"));

    // Reset titles so the next pick proves it updated the peer, not the primary.
    rt.update(|_, tx| tx.set_title("main-reset"));
    let _ = rt.with_window("win-2", |w| w.update(|_, tx| tx.set_title("peer-reset")));
    rt.frame(1.0 / 60.0);

    rt.update(|_, tx| tx.focus_window("win-2"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.focused_window_key(), Some("win-2"));
    fire(&owner_shared, "act").unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen, ["main", "win-2"]);
    assert_eq!(rt.window_title(), Some("main-reset"), "primary title stays untouched");
    assert_eq!(peer_title(&mut rt, "win-2").as_deref(), Some("updated"));

    rt.update(|_, tx| tx.focus_window("main"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.focused_window_key(), Some("main"));
    fire(&owner_shared, "act").unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen, ["main", "win-2", "main"]);
    assert_eq!(rt.window_title(), Some("updated"));

    // Focusing the peer and closing it makes picks fall back to the owner.
    rt.update(|_, tx| tx.focus_window("win-2"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.focused_window_key(), Some("win-2"));
    assert!(rt.request_close_window("win-2"));
    assert!(rt.shared_window_keys().is_empty());
    fire(&owner_shared, "act").unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.seen,
        ["main", "win-2", "main", "main"],
        "closing the focused peer routes the next pick back to the owner",
    );
}

#[test]
fn closing_the_primary_keeps_routing_menu_picks_to_the_focused_keep_alive_peer() {
    let mut app = routing_app();
    let owner_shared = app.shared.clone();
    let _guard = MenuGuard::attach(&owner_shared, true);
    app.shared_window(
        SharedWindowSpec::new("win-2", "win-2", (180.0, 100.0), route_view).keep_app_alive(),
    );
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    rt.window_focus(true);
    rt.update(|_, tx| tx.focus_window("win-2"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.focused_window_key(), Some("win-2"));

    assert_eq!(rt.request_close(), crate::CloseResponse::Close);
    assert!(rt.window_closed(), "primary window closed");
    assert_eq!(rt.shared_window_keys(), ["win-2"], "keep-alive peer stays open");

    fire(&owner_shared, "act").unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.seen,
        ["win-2"],
        "a pick after primary close still executes in the focused peer",
    );
    assert_eq!(peer_title(&mut rt, "win-2").as_deref(), Some("updated"));
}

#[test]
fn menu_item_calling_close_window_closes_the_focused_peer_not_the_primary() {
    let mut app = closing_app();
    let owner_shared = app.shared.clone();
    let _guard = MenuGuard::attach(&owner_shared, true);
    app.shared_window(
        SharedWindowSpec::new("win-2", "win-2", (180.0, 100.0), route_view).keep_app_alive(),
    );
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    rt.window_focus(true);
    rt.update(|_, tx| tx.focus_window("win-2"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.focused_window_key(), Some("win-2"));

    fire(&owner_shared, "close").unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen, ["win-2"], "close action ran in the focused peer");
    assert!(rt.shared_window_keys().is_empty(), "focused peer closed");
    assert!(!rt.window_closed(), "the primary window must not close");
    assert_eq!(rt.window_title(), Some("Workspace"));

    rt.update(|_, tx| tx.focus_window("main"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.focused_window_key(), Some("main"), "the primary window stays usable");
}

#[test]
fn menu_dispatch_target_falls_back_when_focused_target_closes_or_expires() {
    let owner: Arc<Shared<()>> = Arc::new(Shared::default());
    let target: Arc<Shared<()>> = Arc::new(Shared::default());
    let other: Arc<Shared<()>> = Arc::new(Shared::default());
    assert!(Arc::ptr_eq(&owner.menu_dispatch_target(), &owner));

    owner.set_focused_menu_target(Some(&target));
    assert!(Arc::ptr_eq(&owner.menu_dispatch_target(), &target));
    owner.clear_focused_menu_target_if(&other);
    assert!(
        Arc::ptr_eq(&owner.menu_dispatch_target(), &target),
        "clearing a different target must not clear the focused one",
    );

    target.close_host();
    assert!(
        Arc::ptr_eq(&owner.menu_dispatch_target(), &owner),
        "a closed focused target falls back to the owner",
    );

    let live: Arc<Shared<()>> = Arc::new(Shared::default());
    owner.set_focused_menu_target(Some(&live));
    assert!(Arc::ptr_eq(&owner.menu_dispatch_target(), &live));
    drop(live);
    assert!(
        Arc::ptr_eq(&owner.menu_dispatch_target(), &owner),
        "an expired weak target falls back to the owner",
    );

    let same: Arc<Shared<()>> = Arc::new(Shared::default());
    owner.set_focused_menu_target(Some(&same));
    owner.clear_focused_menu_target_if(&same);
    assert!(
        Arc::ptr_eq(&owner.menu_dispatch_target(), &owner),
        "clearing the matching target restores owner dispatch",
    );
    owner.set_focused_menu_target(Some(&same));
    owner.set_focused_menu_target(None);
    assert!(
        Arc::ptr_eq(&owner.menu_dispatch_target(), &owner),
        "setting None restores owner dispatch",
    );
}

#[test]
fn set_menu_and_app_menu_title_wake_registered_live_menu_peers() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let app = App::new(AppSpec::new("menu-wake", (120.0, 80.0), Vec::<u32>::new, |_, _| el()));
    let _guard = MenuGuard::attach(&app.shared, true);
    let handle = app.handle();

    let owner_wakes = Arc::new(AtomicUsize::new(0));
    let ow = Arc::clone(&owner_wakes);
    app.shared.core.connect(Arc::new(move || { ow.fetch_add(1, Ordering::SeqCst); }));

    let peer: Arc<Shared<Vec<u32>>> = Arc::new(Shared::default());
    let peer_wakes = Arc::new(AtomicUsize::new(0));
    let pw = Arc::clone(&peer_wakes);
    peer.core.connect(Arc::new(move || { pw.fetch_add(1, Ordering::SeqCst); }));
    app.shared.register_menu_peer(&peer.core);
    // Duplicate registration must not double-wake.
    app.shared.register_menu_peer(&peer.core);

    let closed_peer: Arc<Shared<Vec<u32>>> = Arc::new(Shared::default());
    let closed_wakes = Arc::new(AtomicUsize::new(0));
    let cw = Arc::clone(&closed_wakes);
    closed_peer.core.connect(Arc::new(move || { cw.fetch_add(1, Ordering::SeqCst); }));
    app.shared.register_menu_peer(&closed_peer.core);
    closed_peer.close_host();
    // SharedCore::connect fires an initial wake; count only wakes from menu mutations.
    owner_wakes.store(0, Ordering::SeqCst);
    peer_wakes.store(0, Ordering::SeqCst);
    closed_wakes.store(0, Ordering::SeqCst);

    handle
        .set_menu([MenuItem::new("Action", |s: &mut Vec<u32>, _| s.push(1)).id("act")])
        .expect("set_menu succeeds");
    assert_eq!(owner_wakes.load(Ordering::SeqCst), 1);
    assert_eq!(peer_wakes.load(Ordering::SeqCst), 1);
    assert_eq!(closed_wakes.load(Ordering::SeqCst), 0);

    handle.set_app_menu_title(Some("Workspace".into()));
    assert_eq!(owner_wakes.load(Ordering::SeqCst), 2);
    assert_eq!(peer_wakes.load(Ordering::SeqCst), 2);
    assert_eq!(closed_wakes.load(Ordering::SeqCst), 0);
}

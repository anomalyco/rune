//! Headless tests for shared-window peer lifecycle, per-window hooks and defaults inheritance.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use crate::app::shared_runtime::SharedWindowDefaults;
use crate::runtime::Env;
use crate::{
    App, AppSpec, CloseResponse, ColorScheme, Cx, DragOperations, El, FieldMenuRequest, Key,
    KeyEvent, Keymap, Modifier, Mods, PhysicalInput, PhysicalKeyCode as Code, PopupItem, PopupMenu,
    PopupMenuRequest, QuitReason, QuitResponse, Runtime, SharedWindowSpec, TextEdit, TextStyle, Tx,
    WindowHandle, WindowsWindowOptions, col, el, text_input,
};

#[test]
fn shared_window_spec_stays_send_with_all_new_builders_for_non_send_state() {
    struct NotSendState { _rc: Rc<Cell<u32>> }
    fn view(_: &NotSendState, _: &mut Cx<NotSendState>) -> El { el().key("send-root").size(120.0, 80.0) }
    fn on_popup(_: &mut NotSendState, _: PopupMenuRequest, _: &mut Tx) {}
    fn on_field(_: &mut NotSendState, _: FieldMenuRequest, _: &mut Tx) {}
    fn assert_send<T: Send>() {}
    assert_send::<SharedWindowSpec<NotSendState>>();

    let spec = SharedWindowSpec::new("peer-send", "Peer Send", (120.0, 80.0), view)
        .keep_app_alive()
        .on_popup_menu(on_popup)
        .on_field_menu(on_field)
        .in_window_popup_menus(true)
        .on_file_drag(|_: &mut NotSendState, _: bool, _: &mut Tx| {})
        .modifier_keys()
        .tab_visits_controls(true)
        .wheel_glide(false)
        .color_scheme(ColorScheme::Light)
        .windows_window(WindowsWindowOptions::default())
        .on_window(|_: &WindowHandle| {})
        .on_window_released(|_: &WindowHandle| {});
    assert!(spec.keep_app_alive && spec.on_popup_menu.is_some() && spec.on_field_menu.is_some());
    assert_eq!(spec.in_window_popup_menus, Some(true));
    assert!(spec.on_file_drag.is_some() && spec.on_window.is_some() && spec.on_window_released.is_some());
    assert_eq!(spec.modifier_keys, Some(true));
    assert_eq!(spec.tab_visits_controls, Some(true));
    assert_eq!(spec.wheel_glide, Some(false));
    assert_eq!(spec.color_scheme, Some(ColorScheme::Light));

    // Moving the spec to another thread requires a real Send bound even though S is !Send.
    let key = std::thread::spawn(move || spec.key().to_owned()).join().unwrap();
    assert_eq!(key, "peer-send");
}

#[derive(Default)]
struct PeerState {
    value: usize,
    inc_log: Vec<Option<String>>,
    primary_closes: Vec<Option<String>>,
    peer_closes: Vec<Option<String>>,
    close_requests: Vec<Option<String>>,
    veto_peer_a: bool,
}

fn peer_view(s: &PeerState, cx: &mut Cx<PeerState>) -> El {
    let key = cx.window_key().unwrap_or("none").to_owned();
    col().key(format!("{key}-root-{}", s.value)).size(240.0, 180.0)
        .child(el().key(format!("{key}-input")).size(140.0, 24.0).focusable(true))
        .child(el().key(format!("{key}-inc")).size(80.0, 24.0).on_press(|s: &mut PeerState, tx: &mut Tx| {
            s.value += 1;
            s.inc_log.push(tx.window_key().map(str::to_owned));
        }))
}

fn peer_spec(key: &str) -> SharedWindowSpec<PeerState> {
    SharedWindowSpec::new(key, key, (240.0, 180.0), peer_view)
        .on_close(|s, tx| s.peer_closes.push(tx.window_key().map(str::to_owned)))
}

fn click_peer(w: &mut Runtime<PeerState>, key: &str) {
    w.frame(0.0);
    let (x, y) = w.find(key).unwrap_or_else(|| panic!("missing {key}"));
    w.pointer_down(x, y);
    w.pointer_up(x, y);
    w.frame(1.0 / 60.0);
}

#[test]
fn peers_keep_app_alive_after_primary_closes_and_route_reused_main() {
    let mut app = App::new(AppSpec::new("Main", (240.0, 180.0), PeerState::default, peer_view))
        .on_close(|s, tx| s.primary_closes.push(tx.window_key().map(str::to_owned)));
    let _inspector = app.shared_window(peer_spec("inspector"));
    let handle = app.handle();
    let mut rt = app.headless_runtime((240.0, 180.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.window_key(), Some("main"));
    assert!(rt.find("main-root-0").is_some(), "primary view sees Cx::window_key");
    assert_eq!(rt.shared_window_keys(), ["inspector"]);

    // Dynamic peer via AppHandle, keeping the app alive.
    let peer_a = handle.open_shared_window(peer_spec("peer-a").keep_app_alive().on_close_request(|s, tx| {
        s.close_requests.push(tx.window_key().map(str::to_owned));
        if s.veto_peer_a { CloseResponse::Defer } else { CloseResponse::Close }
    }));
    let found_a = rt.with_window("peer-a", |w| {
        w.frame(0.0);
        assert_eq!(w.window_key(), Some("peer-a"));
        w.find("peer-a-root-0").is_some()
    });
    assert_eq!(found_a, Some(true));
    assert!(!peer_a.is_closed() && peer_a.failure().is_none());

    // Dynamic peer via Tx from another shared window.
    let mut peer_b_slot = None;
    rt.with_window("peer-a", |w| {
        w.update(|_, tx| peer_b_slot = Some(tx.open_shared_window(peer_spec("peer-b").keep_app_alive())));
    });
    let peer_b = peer_b_slot.expect("peer-b handle");
    let found_b = rt.with_window("peer-b", |w| {
        w.frame(0.0);
        assert_eq!(w.window_key(), Some("peer-b"));
        w.find("peer-b-root-0").is_some()
    });
    assert_eq!(found_b, Some(true));
    assert!(!peer_b.is_closed() && peer_b.failure().is_none());

    // Shared state mutation in peer-a syncs to peer-b and records Tx::window_key.
    rt.with_window("peer-a", |w| click_peer(w, "peer-a-inc"));
    assert_eq!(rt.state.value, 1);
    assert_eq!(rt.state.inc_log, [Some("peer-a".into())]);
    assert_eq!(rt.with_window("peer-b", |w| { w.frame(0.0); w.find("peer-b-root-1").is_some() }), Some(true));

    // Defer veto on peer-a keeps it open and sees its own window key.
    rt.state.veto_peer_a = true;
    assert!(!rt.request_close_window("peer-a"));
    assert_eq!(rt.state.close_requests, [Some("peer-a".into())]);
    assert!(rt.shared_window_keys().contains(&"peer-a") && rt.state.peer_closes.is_empty());
    assert_eq!(rt.with_window("peer-a", |w| { w.frame(0.0); w.find("peer-a-root-1").is_some() }), Some(true));

    // Closing the primary window leaves keep_app_alive peers open and interactive.
    assert_eq!(rt.request_close(), CloseResponse::Close);
    assert!(rt.window_closed() && !rt.quitted());
    assert_eq!(rt.state.primary_closes, [Some("main".into())]);
    assert!(rt.shared_window_keys().contains(&"peer-a") && rt.shared_window_keys().contains(&"peer-b"));
    rt.with_window("peer-a", |w| click_peer(w, "peer-a-inc"));
    assert_eq!(rt.state.value, 2);
    assert_eq!(rt.state.inc_log.last(), Some(&Some("peer-a".into())));
    assert_eq!(rt.with_window("peer-b", |w| { w.frame(0.0); w.find("peer-b-root-2").is_some() }), Some(true));

    // Opening from peer-a still works through Tx and AppHandle, and may reuse "main".
    let mut peer_c_slot = None;
    let mut reused_main_slot = None;
    rt.with_window("peer-a", |w| {
        w.update(|_, tx| peer_c_slot = Some(tx.open_shared_window(peer_spec("peer-c").keep_app_alive())));
        reused_main_slot = Some(handle.open_shared_window(peer_spec("main").keep_app_alive()));
    });
    let peer_c = peer_c_slot.expect("peer-c handle");
    let reused_main = reused_main_slot.expect("reused main handle");
    assert!(!peer_c.is_closed() && peer_c.failure().is_none());
    assert!(!reused_main.is_closed() && reused_main.failure().is_none());
    assert_eq!(rt.with_window("peer-c", |w| {
        w.frame(0.0);
        w.window_key() == Some("peer-c") && w.find("peer-c-root-2").is_some()
    }), Some(true));
    assert_eq!(rt.with_window("main", |w| {
        w.frame(0.0);
        w.window_key() == Some("main") && w.find("main-root-2").is_some()
    }), Some(true), "reused main key opens a fresh shared window after primary close");

    // Tx::in_window("main", ..) routes to the reused shared window, not the closed primary.
    rt.update(|_, tx| tx.in_window("main", |tx| tx.focus("main-input", true)));
    assert_eq!(rt.with_window("main", |w| {
        w.frame(0.0);
        w.focused_key().as_deref() == Some("main-input")
    }), Some(true), "in_window main focuses the reused shared window element");

    // Tx::focus_window("main") targets the reused shared window as well.
    rt.update(|_, tx| tx.focus_window("peer-b"));
    let _ = rt.with_window("peer-b", |w| w.frame(0.0));
    assert_eq!(rt.focused_window_key(), Some("peer-b"));
    rt.update(|_, tx| tx.focus_window("main"));
    assert_eq!(rt.with_window("main", |w| { w.frame(0.0); w.window_focused() }), Some(true));
    assert_eq!(rt.focused_window_key(), Some("main"));
    assert_eq!(rt.with_window("peer-b", |w| w.window_focused()), Some(false));

    // Closing peer-a, peer-b, peer-c, then the last keep_alive peer closes the open queue even
    // while the auxiliary inspector without keep_app_alive stays open.
    rt.state.veto_peer_a = false;
    assert!(rt.request_close_window("peer-a") && peer_a.is_closed());
    assert_eq!(rt.state.close_requests, [Some("peer-a".into()), Some("peer-a".into())]);
    assert!(rt.state.peer_closes.contains(&Some("peer-a".into())));
    assert!(!rt.shared_window_keys().contains(&"peer-a"));
    assert!(rt.request_close_window("peer-b") && peer_b.is_closed());
    assert!(rt.state.peer_closes.contains(&Some("peer-b".into())));
    assert!(rt.request_close_window("peer-c") && peer_c.is_closed());
    assert!(rt.state.peer_closes.contains(&Some("peer-c".into())));
    assert!(rt.request_close_window("main") && reused_main.is_closed());
    assert!(rt.state.peer_closes.contains(&Some("main".into())));
    assert_eq!(rt.shared_window_keys(), ["inspector"]);

    let after_handle = handle.open_shared_window(peer_spec("after-close"));
    assert!(after_handle.is_closed());
    assert_eq!(after_handle.failure().as_deref(), Some("parent window is closed"));
    let mut after_tx_slot = None;
    rt.with_window("inspector", |w| {
        w.update(|_, tx| after_tx_slot = Some(tx.open_shared_window(peer_spec("after-tx"))));
    });
    let after_tx = after_tx_slot.expect("after-tx handle");
    assert!(after_tx.is_closed());
    assert_eq!(after_tx.failure().as_deref(), Some("parent window is closed"));
    assert_eq!(rt.shared_window_keys(), ["inspector"]);
}

#[derive(Default)]
struct QuitState {
    touched: usize,
    primary_closes: Vec<Option<String>>,
    peer_closes: Vec<Option<String>>,
    close_requests: Vec<Option<String>>,
    quit_requests: Vec<(Option<String>, QuitReason)>,
    quit_hooks: Vec<Option<String>>,
    defer: bool,
}

fn quit_view(s: &QuitState, cx: &mut Cx<QuitState>) -> El {
    let key = cx.window_key().unwrap_or("none").to_owned();
    col().key(format!("{key}-root")).size(200.0, 120.0)
        .child(el().key(format!("{key}-bump")).size(80.0, 24.0).on_press(|s: &mut QuitState| s.touched += 1))
        .child(el().key(format!("{key}-touched-{}", s.touched)).size(80.0, 24.0))
}

#[test]
fn request_quit_while_primary_closed_and_peer_open_defers_then_closes_peer_once() {
    let mut app = App::new(AppSpec::new("Main", (200.0, 120.0), QuitState::default, quit_view))
        .on_quit_request_with_reason(|s, reason, tx| {
            s.quit_requests.push((tx.window_key().map(str::to_owned), reason));
            if s.defer { QuitResponse::Defer } else { QuitResponse::Quit }
        })
        .on_quit(|s, tx| s.quit_hooks.push(tx.window_key().map(str::to_owned)))
        .on_close(|s, tx| s.primary_closes.push(tx.window_key().map(str::to_owned)));
    let peer = app.shared_window(SharedWindowSpec::new("peer", "Peer", (200.0, 120.0), quit_view)
        .keep_app_alive()
        .on_close_request(|s, tx| {
            s.close_requests.push(tx.window_key().map(str::to_owned));
            CloseResponse::Close
        })
        .on_close(|s, tx| s.peer_closes.push(tx.window_key().map(str::to_owned))));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.request_close(), CloseResponse::Close);
    assert!(rt.window_closed());
    assert_eq!(rt.state.primary_closes, [Some("main".into())]);

    rt.state.defer = true;
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    // The retired primary owner has no live window, so its window_key is cleared to None.
    assert_eq!(rt.state.quit_requests, [(None, QuitReason::User)]);
    assert!(!rt.quitted() && rt.state.quit_hooks.is_empty() && rt.state.peer_closes.is_empty());
    assert!(rt.state.close_requests.is_empty() && !peer.is_closed());
    rt.with_window("peer", |w| {
        w.frame(0.0);
        let (x, y) = w.find("peer-bump").expect("peer bump");
        w.pointer_down(x, y);
        w.pointer_up(x, y);
        w.frame(1.0 / 60.0);
    });
    assert_eq!(rt.state.touched, 1);
    assert_eq!(rt.with_window("peer", |w| { w.frame(0.0); w.find("peer-touched-1").is_some() }), Some(true));

    rt.state.defer = false;
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Quit);
    assert!(rt.quitted());
    assert_eq!(rt.quit_reason(), Some(QuitReason::User));
    assert_eq!(rt.state.quit_requests, [
        (None, QuitReason::User),
        (None, QuitReason::User),
    ]);
    assert_eq!(rt.state.quit_hooks, [None]);
    assert_eq!(rt.state.primary_closes, [Some("main".into())], "primary on_close must not run again");
    assert_eq!(rt.state.peer_closes, [Some("peer".into())]);
    assert!(rt.state.close_requests.is_empty(), "quit bypasses peer on_close_request");
    assert!(peer.is_closed() && rt.shared_window_keys().is_empty());
}

#[derive(Default)]
struct AuxState { hits: usize }

fn aux_view(s: &AuxState, cx: &mut Cx<AuxState>) -> El {
    let key = cx.window_key().unwrap_or("none").to_owned();
    col().key(format!("{key}-root-{}", s.hits)).size(200.0, 120.0)
        .child(el().key(format!("{key}-hit")).size(80.0, 24.0).on_press(|s: &mut AuxState| s.hits += 1))
}

#[test]
fn non_peer_auxiliary_window_does_not_keep_open_queue_alive_after_primary_close() {
    let mut app = App::new(AppSpec::new("Main", (200.0, 120.0), AuxState::default, aux_view));
    let _aux = app.shared_window(SharedWindowSpec::new("aux", "Aux", (200.0, 120.0), aux_view));
    let handle = app.handle();
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.request_close(), CloseResponse::Close);
    assert!(rt.window_closed() && !rt.quitted());
    assert_eq!(rt.shared_window_keys(), ["aux"]);

    let after_handle = handle.open_shared_window(SharedWindowSpec::new("after-handle", "After Handle", (200.0, 120.0), aux_view));
    assert!(after_handle.is_closed());
    assert_eq!(after_handle.failure().as_deref(), Some("parent window is closed"));
    let mut after_tx_slot = None;
    rt.with_window("aux", |w| {
        w.frame(0.0);
        w.update(|_, tx| {
            after_tx_slot = Some(tx.open_shared_window(SharedWindowSpec::new("after-tx", "After Tx", (200.0, 120.0), aux_view)));
        });
    });
    let after_tx = after_tx_slot.expect("after-tx handle");
    assert!(after_tx.is_closed());
    assert_eq!(after_tx.failure().as_deref(), Some("parent window is closed"));
    assert_eq!(rt.shared_window_keys(), ["aux"]);
}

#[derive(Default)]
struct MenuState {
    edit: TextEdit,
    primary_popups: Vec<Option<String>>,
    win_b_popups: Vec<Option<String>>,
    win_c_popups: Vec<Option<String>>,
    field_menus: Vec<(Option<String>, Option<String>)>,
    picks: Vec<(Option<String>, Option<String>)>,
}

fn menu_view(s: &MenuState, cx: &mut Cx<MenuState>) -> El {
    col().key(format!("{}-root", cx.window_key().unwrap_or("none"))).size(300.0, 180.0)
        .child(text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("edit").size(200.0, 32.0)
            .on_edit(|s: &mut MenuState| &mut s.edit))
}

fn primary_on_popup(s: &mut MenuState, _: PopupMenuRequest, tx: &mut Tx) {
    s.primary_popups.push(tx.window_key().map(str::to_owned));
}
fn win_b_on_popup(s: &mut MenuState, _: PopupMenuRequest, tx: &mut Tx) {
    s.win_b_popups.push(tx.window_key().map(str::to_owned));
}
fn win_b_on_field(s: &mut MenuState, req: FieldMenuRequest, tx: &mut Tx) {
    s.field_menus.push((tx.window_key().map(str::to_owned), req.field_key().map(str::to_owned)));
}
fn win_c_on_popup(s: &mut MenuState, _: PopupMenuRequest, tx: &mut Tx) {
    s.win_c_popups.push(tx.window_key().map(str::to_owned));
}

fn open_popup(tx: &mut Tx, id: &'static str) {
    tx.popup_menu(PopupMenu::new().item(PopupItem::new(id, "Pick")), (16.0, 16.0), |s: &mut MenuState, picked, tx| {
        s.picks.push((tx.window_key().map(str::to_owned), picked.map(str::to_owned)));
    });
}

#[test]
fn per_window_popup_and_field_menu_hooks_route_to_the_receiving_window() {
    let mut app = App::new(AppSpec::new("Main", (300.0, 180.0), MenuState::default, menu_view))
        .in_window_popup_menus(true)
        .on_popup_menu(primary_on_popup);
    app.shared_window(SharedWindowSpec::new("win-b", "Win B", (300.0, 180.0), menu_view)
        .on_popup_menu(win_b_on_popup).on_field_menu(win_b_on_field));
    app.shared_window(SharedWindowSpec::new("win-c", "Win C", (300.0, 180.0), menu_view)
        .in_window_popup_menus(false).on_popup_menu(win_c_on_popup));
    let mut rt = app.headless_runtime((300.0, 180.0), Env::default());
    rt.frame(0.0);
    let _ = rt.with_window("win-b", |w| w.frame(0.0));
    let _ = rt.with_window("win-c", |w| w.frame(0.0));
    assert_eq!(rt.with_window("win-b", |w| (w.in_window_popup_menus(), w.core().in_window_popup_menus())), Some((true, true)));
    assert_eq!(rt.with_window("win-c", |w| (w.in_window_popup_menus(), w.core().in_window_popup_menus())), Some((false, false)));

    rt.with_window("win-b", |w| { w.update(|_, tx| open_popup(tx, "win-b-pick")); w.frame(0.0); });
    assert_eq!(rt.state.win_b_popups, [Some("win-b".into())]);
    assert!(rt.state.primary_popups.is_empty());
    rt.with_window("win-b", |w| { w.update(|_, tx| tx.resolve_popup_menu(Some("win-b-pick"))); w.frame(0.0); });
    assert_eq!(rt.state.picks, [(Some("win-b".into()), Some("win-b-pick".into()))]);

    // on_field_menu is wired on win-b and takes precedence over on_popup_menu for text fields.
    rt.with_window("win-b", |w| {
        w.update(|s, _| { s.edit.focused = true; s.edit.set_selection(0, 3); });
        w.frame(0.0);
        w.key(KeyEvent::from(Key::ContextMenu));
        w.frame(0.0);
    });
    assert_eq!(rt.state.field_menus, [(Some("win-b".into()), Some("edit".into()))]);
    assert_eq!(rt.state.win_b_popups, [Some("win-b".into())], "on_field_menu keeps precedence");
    rt.with_window("win-b", |w| { w.update(|_, tx| tx.resolve_field_menu(None)); w.frame(0.0); });

    // Primary keeps its own popup routing too.
    rt.update(|_, tx| open_popup(tx, "main-pick"));
    rt.frame(0.0);
    assert_eq!(rt.state.primary_popups, [Some("main".into())]);
    assert_eq!(rt.state.win_b_popups, [Some("win-b".into())]);
    rt.update(|_, tx| tx.resolve_popup_menu(Some("main-pick")));
    rt.frame(0.0);
    assert_eq!(rt.state.picks.last().cloned(), Some((Some("main".into()), Some("main-pick".into()))));

    // Per-window in_window_popup_menus(false) disables in-window routing on native-menu platforms;
    // on platforms without native menus the fallback still routes to win-c's own handler.
    let native_supported = crate::popup_menu_supported();
    rt.with_window("win-c", |w| {
        w.update(|_, tx| open_popup(tx, "c-pick"));
        w.frame(0.0);
        if native_supported {
            assert!(w.popup_menu().is_some(), "override keeps the menu queued for a native host");
        }
    });
    if native_supported {
        assert!(rt.state.win_c_popups.is_empty());
        rt.with_window("win-c", |w| w.cancel_popups());
    } else {
        assert_eq!(rt.state.win_c_popups, [Some("win-c".into())]);
        rt.with_window("win-c", |w| { w.update(|_, tx| tx.resolve_popup_menu(Some("c-pick"))); w.frame(0.0); });
        assert_eq!(rt.state.picks.last().cloned(), Some((Some("win-c".into()), Some("c-pick".into()))));
    }
}

#[derive(Default)]
struct DragState { events: Vec<(Option<String>, bool)> }

fn drag_view(_: &DragState, cx: &mut Cx<DragState>) -> El {
    el().key(format!("{}-root", cx.window_key().unwrap_or("none"))).size(200.0, 120.0)
}

fn on_drag(s: &mut DragState, active: bool, tx: &mut Tx) {
    s.events.push((tx.window_key().map(str::to_owned), active));
}

fn drag_enter_leave(w: &mut Runtime<DragState>, name: &str) {
    w.frame(0.0);
    w.drag_files_with(vec![PathBuf::from(name)], Some((24.0, 24.0)), Mods::default(), DragOperations::ALL);
    w.frame(0.016);
    w.drag_files_leave();
    w.frame(0.016);
}

#[test]
fn shared_window_file_drag_hook_is_per_window_and_isolated() {
    let mut app = App::new(AppSpec::new("Main", (200.0, 120.0), DragState::default, drag_view)).on_file_drag(on_drag);
    app.shared_window(SharedWindowSpec::new("win-b", "Win B", (200.0, 120.0), drag_view).on_file_drag(on_drag));
    app.shared_window(SharedWindowSpec::new("sib", "Sib", (200.0, 120.0), drag_view));
    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    assert!(rt.core().has_drop_targets(), "primary App::on_file_drag creates a drop target");
    assert_eq!(rt.with_window("win-b", |w| w.core().has_drop_targets()), Some(true));
    assert_eq!(rt.with_window("sib", |w| w.core().has_drop_targets()), Some(false));

    rt.with_window("win-b", |w| drag_enter_leave(w, "a.txt"));
    assert_eq!(rt.state.events, [(Some("win-b".into()), true), (Some("win-b".into()), false)],
        "win-b hook fires enter then leave with its own window key");

    // Sibling without on_file_drag must ignore the same drag sequence.
    rt.state.events.clear();
    rt.with_window("sib", |w| drag_enter_leave(w, "b.txt"));
    assert!(rt.state.events.is_empty(), "sibling without on_file_drag must not fire");

    // Primary hook remains isolated to the primary window.
    drag_enter_leave(&mut rt, "c.txt");
    assert_eq!(rt.state.events, [(Some("main".into()), true), (Some("main".into()), false)]);
}

#[derive(Default)]
struct DefaultsState { saved: usize }

fn defaults_view(_: &DefaultsState, _: &mut Cx<DefaultsState>) -> El {
    col().key("root").size(220.0, 140.0).key_context("Editor")
        .on_action_id("editor.save", |s: &mut DefaultsState, _| { s.saved += 1; true })
        .child(el().key("focus").size(100.0, 32.0).focusable(true).autofocus())
}

#[test]
fn shared_windows_inherit_app_defaults_and_apply_per_window_overrides() {
    let keymap = Keymap::new().bind_when("ctrl+g", "Editor", "editor.save");
    let mut app = App::new(AppSpec::new("Main", (220.0, 140.0), DefaultsState::default, defaults_view))
        .color_scheme(ColorScheme::Dark)
        .modifier_keys()
        .media_keys()
        .keymap(keymap)
        .tab_visits_controls(true)
        .wheel_glide(false)
        .in_window_popup_menus(true)
        .app_id("com.example.multi");
    assert_eq!(app.color_scheme, ColorScheme::Dark);
    let defaults = SharedWindowDefaults::from_app(&app);
    assert_eq!(defaults.color_scheme, ColorScheme::Dark);
    assert!(defaults.modifier_keys && defaults.media_keys && defaults.tab_visits_controls);
    assert!(!defaults.wheel_glide && defaults.in_window_popup_menus);
    assert!(defaults.keymap.is_some());
    assert_eq!(defaults.app_id.as_deref(), Some("com.example.multi"));
    assert!(defaults.owner_shared_weak::<DefaultsState>().is_some_and(|weak| weak.upgrade().is_some()));
    assert!(defaults.owner_shared_weak::<u32>().is_none());

    app.shared_window(SharedWindowSpec::new("inherit", "Inherit", (220.0, 140.0), defaults_view));
    app.shared_window(SharedWindowSpec::new("override", "Override", (220.0, 140.0), defaults_view)
        .color_scheme(ColorScheme::Light)
        .tab_visits_controls(false)
        .wheel_glide(true)
        .in_window_popup_menus(false));
    let handle = app.handle();
    let mut rt = app.headless_runtime((220.0, 140.0), Env::default());
    rt.frame(0.0);
    assert!(rt.modifier_keys() && rt.media_keys() && rt.core().kbd.tab_visits_controls);
    assert!(!rt.wheel_glide() && rt.in_window_popup_menus() && rt.keymap().is_some());

    let inherit_ok = rt.with_window("inherit", |w| {
        w.frame(0.0);
        assert_eq!(w.core().host.color_scheme, ColorScheme::Dark);
        assert!(w.modifier_keys() && w.media_keys() && w.core().kbd.tab_visits_controls);
        assert!(!w.wheel_glide() && w.in_window_popup_menus() && w.keymap().is_some());
        w.update(|_, tx| tx.focus("focus", true));
        w.frame(0.0);
        w.key(KeyEvent { key: Key::Command('g'), mods: Mods { ctrl: true, ..Mods::default() } });
        w.frame(0.0);
        true
    });
    assert_eq!(inherit_ok, Some(true));
    assert_eq!(rt.state.saved, 1, "inherited keymap dispatches its action in the shared window");

    let override_ok = rt.with_window("override", |w| {
        w.frame(0.0);
        assert_eq!(w.core().host.color_scheme, ColorScheme::Light);
        assert!(!w.core().kbd.tab_visits_controls && w.wheel_glide() && !w.in_window_popup_menus());
        assert!(w.modifier_keys() && w.media_keys() && w.keymap().is_some());
        true
    });
    assert_eq!(override_ok, Some(true));

    // Sibling and primary keep their settings after the override window ran.
    rt.with_window("inherit", |w| {
        w.frame(0.0);
        assert_eq!(w.core().host.color_scheme, ColorScheme::Dark);
        assert!(w.core().kbd.tab_visits_controls && !w.wheel_glide() && w.in_window_popup_menus());
    });
    assert!(rt.modifier_keys() && rt.media_keys() && rt.core().kbd.tab_visits_controls);
    assert!(!rt.wheel_glide() && rt.in_window_popup_menus() && rt.keymap().is_some());

    // A window opened later still inherits the original app defaults.
    let late = handle.open_shared_window(SharedWindowSpec::new("late", "Late", (220.0, 140.0), defaults_view));
    rt.frame(0.0);
    assert!(!late.is_closed() && late.failure().is_none());
    let late_ok = rt.with_window("late", |w| {
        w.frame(0.0);
        assert_eq!(w.core().host.color_scheme, ColorScheme::Dark);
        assert!(w.core().kbd.tab_visits_controls && !w.wheel_glide() && w.in_window_popup_menus());
        assert!(w.modifier_keys() && w.media_keys() && w.keymap().is_some());
        true
    });
    assert_eq!(late_ok, Some(true));
}

#[derive(Default)]
struct ModState { keys: Vec<(Option<String>, KeyEvent)> }

fn mod_view(_: &ModState, cx: &mut Cx<ModState>) -> El {
    el().key(format!("{}-root", cx.window_key().unwrap_or("none"))).size(160.0, 100.0)
}

fn shift_event(w: &mut Runtime<ModState>, pressed: bool, mods: Mods) -> bool {
    let redraw = w.physical_with_fallback(PhysicalInput::Key {
        key: Code::ShiftLeft, mods, pressed, repeat: false, text: None, consumed_mods: Default::default(),
    }, None);
    w.frame(0.0);
    redraw
}

#[test]
fn shared_window_modifier_keys_override_enables_standalone_modifier_delivery() {
    let mut app = App::new(AppSpec::new("Main", (160.0, 100.0), ModState::default, mod_view));
    app.shared_window(SharedWindowSpec::new("plain", "Plain", (160.0, 100.0), mod_view).on_key(|s, ev, tx| {
        s.keys.push((tx.window_key().map(str::to_owned), ev.clone()));
        true
    }));
    app.shared_window(SharedWindowSpec::new("mod", "Mod", (160.0, 100.0), mod_view)
        .modifier_keys().on_key(|s, ev, tx| {
            s.keys.push((tx.window_key().map(str::to_owned), ev.clone()));
            true
        }));
    let mut rt = app.headless_runtime((160.0, 100.0), Env::default());
    rt.frame(0.0);
    assert!(!rt.modifier_keys());
    assert_eq!(rt.with_window("plain", |w| { w.frame(0.0); w.modifier_keys() }), Some(false));
    assert_eq!(rt.with_window("mod", |w| { w.frame(0.0); w.modifier_keys() }), Some(true));

    rt.with_window("mod", |w| {
        w.frame(0.0);
        assert!(shift_event(w, true, Mods::default()), "modifier press redraws");
        assert!(shift_event(w, false, Mods { shift: true, ..Mods::default() }), "modifier release redraws");
    });
    let modifiers: Vec<(Option<String>, Modifier, bool)> = rt.state.keys.iter()
        .filter_map(|(key, ev)| match ev.key {
            Key::Modifier { modifier, pressed } => Some((key.clone(), modifier, pressed)),
            _ => None,
        })
        .collect();
    assert_eq!(modifiers, [
        (Some("mod".into()), Modifier::ShiftLeft, true),
        (Some("mod".into()), Modifier::ShiftLeft, false),
    ]);
    assert_eq!(rt.state.keys.len(), 2, "only press and release modifier events fire");

    // The sibling without the modifier_keys override ignores standalone modifier keys.
    rt.state.keys.clear();
    rt.with_window("plain", |w| {
        w.frame(0.0);
        let _ = shift_event(w, true, Mods::default());
    });
    assert!(rt.state.keys.is_empty());
}

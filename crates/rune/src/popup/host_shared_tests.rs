//! Tests for shared-state `PopupHost` popups (`open_shared`, `poll_shared`, `App::popup_host`)
//! (#13725).

use std::cell::Cell;
use std::rc::Rc;

use crate::{App, AppSpec, Color, Cx, El, Env, Key, KeyEvent, Mods, Tx, el, text};

use super::super::{
    PopupAnchorRect, PopupDismissReason, PopupGrabPolicy, PopupHost, PopupId, PopupInputKind,
    PopupNotification, PopupOutcome, PopupPlacement, PopupSpec,
};

const BG: Color = Color { r: 0.1, g: 0.1, b: 0.2, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 0.7, b: 0.2, a: 1.0 };

#[test]
fn shared_popup_syncs_window_and_popup_both_ways_via_app_popup_host() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        count: u32,
        popup_id: Option<PopupId>,
        window_seen: Rc<Cell<u32>>,
        popup_seen: Rc<Cell<u32>>,
        dismissed: Vec<PopupDismissReason>,
    }

    fn add(s: &mut State, _: &mut Tx) {
        s.count += 1;
    }

    fn popup_view(s: &State, _: &mut Cx<State>) -> El {
        s.popup_seen.set(s.count);
        el().w_full().h_full().fill(GREEN).child(
            el().key("popup-add")
                .role("button")
                .label(format!("Add ({})", s.count))
                .absolute(10.0, 10.0)
                .size(120.0, 30.0)
                .on_press(add)
                .child(text(format!("count={}", s.count))),
        )
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.window_seen.set(s.count);
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("open-popup")
                    .role("button")
                    .absolute(20.0, 20.0)
                    .size(100.0, 30.0)
                    .on_press(|s: &mut State, _: &mut Tx| {
                        let spec =
                            PopupSpec::new(PopupPlacement::at_point(20.0, 70.0, (200.0, 100.0)));
                        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
                            s.popup_id = Some(h.id());
                        }
                    }),
            )
            .child(
                el().key("win-add")
                    .role("button")
                    .absolute(140.0, 20.0)
                    .size(100.0, 30.0)
                    .on_press(add),
            )
    }

    fn poll(s: &mut State, _: f64, _: &mut Tx) -> bool {
        for note in s.host.poll_events() {
            if let PopupNotification::Dismissed { reason, .. } = note {
                s.dismissed.push(reason);
            }
        }
        false
    }

    let app = App::new(AppSpec {
        poll: Some(poll),
        ..AppSpec::new("shared-popup", (420.0, 260.0), State::default, view)
    })
    .popup_host(|s| &mut s.host);

    let mut rt = app.headless_runtime((420.0, 260.0), Env::default());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.window_seen.get(), 0);

    // Step 1: press "Add 1" in the window -> count = 1.
    rt.click("win-add");
    assert_eq!(rt.state.count, 1);
    assert_eq!(rt.state.window_seen.get(), 1);

    // Step 2: press "Popup" -> popup opens and immediately shows 1.
    rt.click("open-popup");
    let id = rt.state.popup_id.expect("shared popup opened");
    assert!(rt.state.host.has_shared_popups());
    assert_eq!(rt.state.popup_seen.get(), 1);

    // Step 3: press "Add 1" in the popup -> both show 2 on the next frame.
    rt.state
        .host
        .simulate_click_key(id, "popup-add")
        .expect("queue popup click");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.count, 2);
    assert_eq!(rt.state.popup_seen.get(), 2);
    assert_eq!(rt.state.window_seen.get(), 2);

    // Step 4: press "Add 1" in the window -> both show 3 in the same frame.
    rt.click("win-add");
    assert_eq!(rt.state.count, 3);
    assert_eq!(rt.state.window_seen.get(), 3);
    assert_eq!(rt.state.popup_seen.get(), 3);

    // `update_popup_state` never panics on a shared popup and returns false.
    assert!(!rt.state.host.update_popup_state::<State>(id, |s| s.count = 99));
    assert_eq!(rt.state.count, 3);

    // Escape dismisses the shared popup and delivers Dismissed to the app's poll.
    assert!(rt.state.host.simulate_key(id, KeyEvent { key: Key::Escape, mods: Mods::default() }));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.host.has_live_popups());
    assert_eq!(rt.state.dismissed, vec![PopupDismissReason::Escape]);
}

#[test]
fn shared_popup_handler_can_open_submenu_dismiss_self_and_reenter_poll_safely() {
    struct State {
        host: PopupHost,
        count: u32,
        root_id: Option<PopupId>,
        sub_id: Option<PopupId>,
        root_seen: Rc<Cell<u32>>,
        sub_seen: Rc<Cell<u32>>,
        reentrant_empty: bool,
    }

    fn sub_view(s: &State, _: &mut Cx<State>) -> El {
        s.sub_seen.set(s.count);
        el().w_full()
            .h_full()
            .child(
                el().key("sub-inc")
                    .absolute(0.0, 0.0)
                    .size(80.0, 30.0)
                    .on_press(|s: &mut State, _: &mut Tx| {
                        s.count += 10;
                        let (notes, changed) = PopupHost::poll_shared(s, |s| &mut s.host);
                        s.reentrant_empty = notes.is_empty() && !changed;
                    }),
            )
            .child(
                el().key("sub-close")
                    .absolute(0.0, 30.0)
                    .size(80.0, 30.0)
                    .on_press(|s: &mut State, _: &mut Tx| {
                        if let Some(id) = s.sub_id {
                            s.host.dismiss(id, PopupDismissReason::Programmatic);
                        }
                    }),
            )
    }

    fn root_view(s: &State, _: &mut Cx<State>) -> El {
        s.root_seen.set(s.count);
        el().w_full().h_full().child(
            el().key("open-sub")
                .absolute(0.0, 0.0)
                .size(100.0, 30.0)
                .on_press(|s: &mut State, _: &mut Tx| {
                    if let Some(root) = s.root_id {
                        let spec = PopupSpec::nested(
                            root,
                            PopupPlacement::at_point(100.0, 0.0, (100.0, 80.0)),
                        );
                        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, sub_view) {
                            s.sub_id = Some(h.id());
                        }
                    }
                }),
        )
    }

    let mut s = State {
        host: PopupHost::simulated((400.0, 300.0)),
        count: 1,
        root_id: None,
        sub_id: None,
        root_seen: Rc::new(Cell::new(0)),
        sub_seen: Rc::new(Cell::new(0)),
        reentrant_empty: false,
    };

    let root = s
        .host
        .open_shared(
            &PopupSpec::new(PopupPlacement::at_point(10.0, 10.0, (100.0, 60.0))),
            root_view,
        )
        .into_handle()
        .expect("root opens");
    s.root_id = Some(root.id());
    let _ = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    assert_eq!(s.root_seen.get(), 1);

    // Opening a submenu from inside the root popup's handler works without RefCell panics.
    s.host.simulate_click_key(root.id(), "open-sub").expect("click open-sub");
    let _ = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    let sub = s.sub_id.expect("submenu opened from handler");
    assert_eq!(s.sub_seen.get(), 1);

    // Mutating `count` in the submenu updates BOTH submenu and root popup, and re-entrant
    // `poll_shared` is a safe no-op.
    s.host.simulate_click_key(sub, "sub-inc").expect("click sub-inc");
    let (_, mutated) = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    assert!(mutated);
    assert!(s.reentrant_empty);
    assert_eq!(s.count, 11);
    assert_eq!(s.sub_seen.get(), 11);
    assert_eq!(s.root_seen.get(), 11);

    // Dismissing self from inside the submenu's handler leaves the root popup live.
    s.host.simulate_click_key(sub, "sub-close").expect("click sub-close");
    let (notes, _) = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed { id, reason: PopupDismissReason::Programmatic } if *id == sub
    )));
    assert_eq!(s.host.live_ids(), vec![root.id()]);
}

#[test]
fn shared_popup_parent_focus_loss_respects_deferred_keyboard_focus() {
    struct State {
        host: PopupHost,
    }
    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(GREEN)
    }

    // Grabbing shared popup: SimulatedBackend queues Configured + KeyboardFocus(true).
    // Calling handle_parent_focus_changed(false) BEFORE poll_shared drains those events into
    // SharedHostState::deferred_events; PopupHost must still see owns_keyboard_focus() == true
    // and keep the popup open instead of dismissing it with ParentDeactivated (#13825).
    let mut s = State {
        host: PopupHost::simulated((400.0, 300.0)),
    };
    let grabbed = s
        .host
        .open_shared(
            &PopupSpec::new(PopupPlacement::at_point(20.0, 40.0, (160.0, 80.0)))
                .grab(PopupGrabPolicy::PreferGrab),
            popup_view,
        )
        .into_handle()
        .expect("grabbed shared popup");
    assert!(grabbed.grab_attached());

    s.host.handle_parent_focus_changed(false);
    assert!(
        s.host.owns_keyboard_focus(),
        "deferred KeyboardFocus(true) for a shared popup must update owns_keyboard_focus()"
    );
    assert!(
        s.host.state(grabbed.id()).is_some(),
        "grabbing shared popup must not dismiss with ParentDeactivated when focus moves to it"
    );

    let (notes, _) = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    assert!(
        !notes.iter().any(|n| matches!(
            n,
            PopupNotification::Dismissed {
                reason: PopupDismissReason::ParentDeactivated,
                ..
            }
        )),
        "must not emit ParentDeactivated: {notes:?}"
    );
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::KeyboardFocusChanged { id, focused: true } if *id == grabbed.id()
    )));
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Placed { id, .. } if *id == grabbed.id()
    )));
    assert!(s.host.state(grabbed.id()).is_some_and(|st| st.is_mapped()));

    // Non-grabbing shared popup without keyboard focus still dismisses on parent blur.
    let mut plain_state = State {
        host: PopupHost::simulated((400.0, 300.0)),
    };
    let plain = plain_state
        .host
        .open_shared(
            &PopupSpec::new(PopupPlacement::at_point(20.0, 40.0, (160.0, 80.0)))
                .grab(PopupGrabPolicy::None),
            popup_view,
        )
        .into_handle()
        .expect("plain shared popup");
    assert!(!plain.grab_attached());
    plain_state.host.handle_parent_focus_changed(false);
    assert!(!plain_state.host.owns_keyboard_focus());
    assert!(plain_state.host.state(plain.id()).is_none());
    let (plain_notes, _) = PopupHost::poll_shared(&mut plain_state, |s| &mut s.host);
    assert!(plain_notes.iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed {
            id,
            reason: PopupDismissReason::ParentDeactivated
        } if *id == plain.id()
    )));
}

#[test]
fn wayland_compositor_grab_survives_parent_focus_loss_before_popup_enter() {
    use super::super::host::BackendEvent;
    use super::mock_backend_tests::{host_with_mock, sample_placement};

    struct State {
        host: PopupHost,
    }
    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(GREEN)
    }

    // 1. Wayland-style backend: wl_keyboard.leave(parent) arrives while the grabbing popup is
    //    still PendingConfigure and before wl_keyboard.enter(popup) has arrived (#13825).
    let (mut host, shared) = host_with_mock();
    shared.borrow_mut().compositor_owns_grab_deactivation = true;
    let serial = host.record_input_serial(1, 42, PopupInputKind::Pointer);
    let mut s = State { host };

    let grabbed = s
        .host
        .open_shared(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::PreferGrab)
                .trigger_serial(serial),
            popup_view,
        )
        .into_handle()
        .expect("grabbed shared popup");
    assert!(grabbed.grab_attached());

    // Parent loses focus before any BackendEvent::KeyboardFocus reaches the popup host.
    s.host.handle_parent_focus_changed(false);
    assert!(
        s.host.state(grabbed.id()).is_some(),
        "Wayland grabbing popup must stay open when parent loses focus before popup enter"
    );

    // Compositor subsequently delivers configure + keyboard focus; popup maps cleanly.
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id: grabbed.id(),
            serial: 7,
            rect: PopupAnchorRect::new(40.0, 100.0, 180.0, 120.0),
        });
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::KeyboardFocus {
            id: grabbed.id(),
            focused: true,
        });
    let (notes, _) = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    assert!(s.host.owns_keyboard_focus());
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Placed { id, .. } if *id == grabbed.id()
    )));

    // Genuine compositor dismissal still arrives via xdg_popup.popup_done.
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PopupDone { id: grabbed.id() });
    let (notes, _) = PopupHost::poll_shared(&mut s, |s| &mut s.host);
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed {
            id,
            reason: PopupDismissReason::CompositorDone
        } if *id == grabbed.id()
    )));
    assert!(!s.host.has_live_popups());

    // 2. Non-grabbing popup on Wayland still dismisses on parent blur when unfocused.
    let plain = s
        .host
        .open(&PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::None))
        .into_handle()
        .expect("plain popup");
    s.host.handle_parent_focus_changed(false);
    assert!(s.host.state(plain.id()).is_none());
    let notes = s.host.take_notifications();
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed {
            id,
            reason: PopupDismissReason::ParentDeactivated
        } if *id == plain.id()
    )));

    // 3. Default non-Wayland backend (compositor_owns_grab_deactivation = false) keeps dismissing
    //    unfocused popups on handle_parent_focus_changed(false).
    let (mut non_wl_host, non_wl_shared) = host_with_mock();
    assert!(!non_wl_shared.borrow().compositor_owns_grab_deactivation);
    let s2 = non_wl_host.record_input_serial(1, 99, PopupInputKind::Pointer);
    let non_wl_popup = non_wl_host
        .open(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::PreferGrab)
                .trigger_serial(s2),
        )
        .into_handle()
        .expect("non-wayland grabbed popup");
    non_wl_host.handle_parent_focus_changed(false);
    assert!(non_wl_host.state(non_wl_popup.id()).is_none());

    // 4. Native Unix backend capability defaults: Wayland delegates grab deactivation to the
    //    compositor; X11 does not.
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    {
        use super::super::host::PopupBackend;
        use super::super::host::backend::WaylandBackend;
        assert!(WaylandBackend::new(1).compositor_owns_grab_deactivation());
        #[cfg(feature = "x11")]
        {
            use super::super::x11::X11PopupBackend;
            assert!(!X11PopupBackend::new(1).compositor_owns_grab_deactivation());
        }
    }
}

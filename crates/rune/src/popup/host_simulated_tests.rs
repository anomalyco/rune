//! Tests for the display-free simulated `PopupHost` backend and headless integration (#13729).

use crate::{
    App, AppSpec, Color, Cx, El, Env, Key, KeyEvent, Mods, Tx, el, text,
};

use super::super::{
    PopupAction, PopupActionSender, PopupAnchorRect, PopupDismissReason, PopupGrabPolicy,
    PopupHost, PopupNotification, PopupOutcome, PopupPlacement, PopupSpec,
};

const GREEN: Color = Color { r: 0.0, g: 0.8, b: 0.2, a: 1.0 };
const BLUE: Color = Color { r: 0.1, g: 0.2, b: 0.6, a: 1.0 };

#[test]
fn simulated_host_places_flips_repositions_and_nests_within_bounds() {
    let mut host = PopupHost::simulated((300.0, 200.0));
    assert!(host.is_simulated());
    assert!(host.is_native_supported());
    assert_eq!(host.simulated_bounds(), Some(PopupAnchorRect::new(0.0, 0.0, 300.0, 200.0)));

    // Anchor near bottom edge flips upward inside the 300x200 bounds.
    let anchor = PopupAnchorRect::new(20.0, 170.0, 60.0, 20.0);
    let spec = PopupSpec::new(PopupPlacement::below(anchor, (100.0, 80.0), 4.0));
    let root = host
        .open_with(&spec, |_, _| el().w_full().h_full().fill(GREEN))
        .into_handle()
        .expect("simulated root popup opens");
    let notes = host.poll_events();
    assert!(notes.iter().any(|n| matches!(n, PopupNotification::Placed { id, .. } if *id == root.id())));
    let root_rect = host.configured_rect(root.id()).expect("configured root rect");
    assert_eq!(root_rect, PopupAnchorRect::new(20.0, 86.0, 100.0, 80.0));

    // Nested submenu anchored near the right edge of root flips or stays inside 300x200.
    let sub_anchor = PopupAnchorRect::new(0.0, 10.0, 100.0, 24.0);
    let sub_spec = PopupSpec::nested(root.id(), PopupPlacement::right_of(sub_anchor, (120.0, 60.0), 2.0));
    let sub = host
        .open_with(&sub_spec, |_, _| el().w_full().h_full().fill(BLUE))
        .into_handle()
        .expect("simulated nested popup opens");
    let _ = host.poll_events();
    assert_eq!(
        host.root_relative_rect(sub.id()),
        Some(PopupAnchorRect::new(122.0, 96.0, 120.0, 60.0))
    );

    // Tightening bounds and repositioning clamps/flips the submenu to the left of root or slides.
    assert!(host.set_simulated_bounds(PopupAnchorRect::new(0.0, 0.0, 200.0, 200.0)));
    assert!(!host.set_simulated_bounds(PopupAnchorRect::new(0.0, 0.0, 0.0, 100.0)));
    let token = host
        .reposition(sub.id(), PopupPlacement::right_of(sub_anchor, (120.0, 60.0), 2.0))
        .expect("reposition accepted");
    let repo_notes = host.poll_events();
    assert!(repo_notes.iter().any(|n| matches!(
        n,
        PopupNotification::Repositioned { id, token: t, .. } if *id == sub.id() && *t == token
    )));
    let moved = host.root_relative_rect(sub.id()).expect("repositioned rect");
    assert!(moved.right() <= 200.0 + f32::EPSILON, "submenu stayed in bounds: {moved:?}");

    // Rebinding dismisses prior live popups and updates bounds.
    host.bind_simulated(PopupAnchorRect::new(0.0, 0.0, 500.0, 400.0));
    assert!(!host.has_live_popups());
    assert_eq!(host.simulated_bounds(), Some(PopupAnchorRect::new(0.0, 0.0, 500.0, 400.0)));
}

#[test]
fn simulated_host_routes_input_inspects_tree_and_captures_pixels() {
    struct MenuState {
        clicks: u32,
        sender: PopupActionSender,
    }

    fn menu_view(s: &MenuState, _: &mut Cx<MenuState>) -> El {
        el().key("popup-root")
            .w_full()
            .h_full()
            .fill(if s.clicks == 0 { GREEN } else { BLUE })
            .child(
                el().key("item-save")
                    .role("button")
                    .label("Save")
                    .absolute(10.0, 10.0)
                    .size(100.0, 30.0)
                    .on_press(|s: &mut MenuState, tx: &mut Tx| {
                        s.clicks += 1;
                        s.sender.emit("save");
                        tx.instant();
                    })
                    .child(text("Save")),
            )
    }

    let mut host = PopupHost::simulated((400.0, 300.0));
    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 30.0, (140.0, 80.0)))
        .grab(PopupGrabPolicy::RequireGrab);
    let handle = host
        .open_stateful(&spec, |sender| MenuState { clicks: 0, sender }, menu_view)
        .into_handle()
        .expect("grabbed simulated popup opens");
    assert!(handle.grab_attached());

    // Capture flushes the initial configure without consuming buffered notifications.
    let before = host.capture_popup(handle.id()).expect("initial CPU capture");
    assert_eq!((before.width, before.height), (140, 80));
    let sample_idx = (65 * 140 + 120) * 4;
    let px = &before.rgba[sample_idx..sample_idx + 4];
    assert!(px[1] > 150 && px[0] < 30 && px[3] == 255, "expected green popup pixel, got {px:?}");
    assert!(before.to_png().is_some_and(|b| b.starts_with(b"\x89PNG\r\n\x1a\n")));

    // Tree inspection finds the button by key and by accessible role/name.
    assert!(!host.popup_elements(handle.id()).is_empty());
    assert!(host.popup_find(handle.id(), "item-save").is_some());
    assert!(host.popup_find_by_role(handle.id(), "button", "Save").is_ok());

    // Clicking by key fires the handler, emits the action, and repaints the popup.
    host.simulate_click_key(handle.id(), "item-save").expect("click item-save");
    let actions = host.drain_actions();
    assert_eq!(actions.len(), 1);
    assert!(matches!(&actions[0], PopupAction { .. }));
    let after = host.capture_popup(handle.id()).expect("post-click CPU capture");
    let px_after = &after.rgba[sample_idx..sample_idx + 4];
    assert!(px_after[2] > px_after[1] && px_after[3] == 255, "expected blue popup pixel, got {px_after:?}");

    // Escape dismisses the popup and keeps Dismissed buffered for poll_events().
    assert!(host.simulate_key(handle.id(), KeyEvent { key: Key::Escape, mods: Mods::default() }));
    assert!(!host.has_live_popups());
    let notes = host.poll_events();
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed { id, reason: PopupDismissReason::Escape } if *id == handle.id()
    )));

    // Outside click dismisses a newly opened popup.
    let second = host
        .open_with(
            &PopupSpec::new(PopupPlacement::at_point(10.0, 10.0, (80.0, 40.0))),
            |_, _| el().w_full().h_full().fill(GREEN),
        )
        .into_handle()
        .expect("second popup opens");
    assert!(host.simulate_outside_click());
    assert!(!host.has_live_popups());
    assert!(host.poll_events().iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed { id, reason: PopupDismissReason::OutsideClick } if *id == second.id()
    )));
}

#[test]
fn headless_runtime_auto_activates_simulated_popup_host() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        opened: bool,
    }

    fn popup_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().fill(GREEN)
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(BLUE)
    }

    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        if !s.host.has_live_popups() {
            let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 70.0, (200.0, 100.0)));
            if let PopupOutcome::Native(_) = s.host.open_stateful(&spec, |_| (), popup_view) {
                s.opened = true;
            }
        }
        let _ = s.host.poll_events();
        let _ = s.host.schedule_retry_wake(tx);
        false
    }

    let app = App::new(AppSpec {
        poll: Some(poll),
        ..AppSpec::new("popup headless", (420.0, 260.0), State::default, view)
    });
    let mut rt = app.headless_runtime((420.0, 260.0), Env::default());
    rt.frame(1.0 / 60.0);
    assert!(rt.state.host.is_simulated());
    assert_eq!(
        rt.state.host.simulated_bounds(),
        Some(PopupAnchorRect::new(0.0, 0.0, 420.0, 260.0))
    );
    assert!(rt.state.opened);
    let ids = rt.state.host.live_ids();
    assert_eq!(ids.len(), 1);
    let frame = rt.state.host.capture_popup(ids[0]).expect("capture headless popup");
    assert_eq!((frame.width, frame.height), (200, 100));
    assert!(frame.rgba[1] > 150 && frame.rgba[0] < 30 && frame.rgba[3] == 255);
}

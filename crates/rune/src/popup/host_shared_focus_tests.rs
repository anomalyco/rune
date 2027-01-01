//! Cross-surface `Tx::focus` and `Tx::blur` routing tests for shared-state `PopupHost` popups
//! (#13959, #13960).

use crate::{
    App, AppSpec, Cx, El, Env, Key, KeyEvent, KeyModifierState, Mods, PhysicalInput,
    PhysicalKeyCode, Runtime, Tx, el,
};

use super::super::super::{
    PopupAnchorRect, PopupHost, PopupId, PopupOutcome, PopupPlacement, PopupSpec,
};
use super::super::{BackendEvent, host_with_mock};

#[derive(Default)]
struct State {
    host: PopupHost,
    first: Option<PopupId>,
    second: Option<PopupId>,
    events: Vec<(&'static str, bool)>,
    mods_seen: Vec<Mods>,
    popup_press_mods: Vec<Mods>,
}

fn focus_item(key: &'static str, y: f32) -> El {
    el().key(key)
        .role("button")
        .label(key)
        .absolute(0.0, y)
        .size(90.0, 24.0)
        .focusable(true)
        .on_focus_change(move |s: &mut State, focused: bool, _: &mut Tx| {
            s.events.push((key, focused));
        })
}

fn action_btn(key: &'static str, y: f32, f: fn(&mut State, &mut Tx)) -> El {
    el().key(key)
        .role("button")
        .label(key)
        .absolute(100.0, y)
        .size(90.0, 24.0)
        .preserve_focus_on_press(true)
        .on_press(f)
}

fn popup_spec(y: f32) -> PopupSpec {
    PopupSpec::new(PopupPlacement::at_point(16.0, y, (220.0, 120.0)))
        .dismiss_on_outside_click(false)
}

fn open_second(s: &mut State) {
    if let PopupOutcome::Native(handle) = s.host.open_shared(&popup_spec(170.0), second_view) {
        s.second = Some(handle.id());
    }
}

fn first_view(_: &State, _: &mut Cx<State>) -> El {
    el().w_full()
        .h_full()
        .child(focus_item("first-field", 0.0).on_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if matches!(&ev.key, Key::Text(t) if t == "o") {
                open_second(s);
                tx.focus("second-field", false);
                return true;
            }
            false
        }))
        .child(action_btn("open-second", 0.0, |s, tx| {
            open_second(s);
            tx.focus("second-field", false);
        }))
        .child(action_btn("open-focus-win", 30.0, |s, tx| {
            open_second(s);
            tx.focus("win-field", false);
        }))
        .child(action_btn("open-focus-missing", 60.0, |s, tx| {
            open_second(s);
            tx.focus("no-such-key", false);
        }))
        .child(action_btn("blur", 90.0, |_, tx| tx.blur()))
        .child(
            el().key("record-mods")
                .role("button")
                .label("record-mods")
                .absolute(0.0, 90.0)
                .size(90.0, 24.0)
                .preserve_focus_on_press(true)
                .on_press(|s: &mut State, tx: &mut Tx| s.popup_press_mods.push(tx.mods())),
        )
        .child(
            el().key("blur-then-focus-second")
                .role("button")
                .label("blur-then-focus-second")
                .absolute(0.0, 60.0)
                .size(90.0, 24.0)
                .preserve_focus_on_press(true)
                .on_press(|_: &mut State, tx: &mut Tx| {
                    tx.blur();
                    tx.focus("second-field", false);
                }),
        )
}

fn second_view(_: &State, _: &mut Cx<State>) -> El {
    el().w_full().h_full().child(focus_item("second-field", 0.0))
}

fn window_view(_: &State, _: &mut Cx<State>) -> El {
    el().w_full().h_full().child(focus_item("win-field", 0.0))
}

fn settle(rt: &mut Runtime<State>) {
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
}

fn focused_keys(rt: &mut Runtime<State>) -> Vec<String> {
    let mut out: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.focused)
        .map(|e| format!("window:{}", e.key.unwrap_or_default()))
        .collect();
    for (label, id) in [("first", rt.state.first), ("second", rt.state.second)] {
        let Some(id) = id else { continue };
        out.extend(
            rt.state
                .host
                .popup_elements(id)
                .into_iter()
                .filter(|e| e.focused)
                .map(|e| format!("{label}:{}", e.key.unwrap_or_default())),
        );
    }
    out
}

fn setup(initial_focus: &'static str) -> Runtime<State> {
    let app = App::new(AppSpec::new("shared-popup-focus", (400.0, 320.0), State::default, window_view))
        .popup_host(|s| &mut s.host)
        .on_modifiers(|s, mods, _| s.mods_seen.push(mods));
    let mut rt = app.headless_runtime((400.0, 320.0), Env::default());
    settle(&mut rt);
    rt.update(|s, _| {
        if let PopupOutcome::Native(handle) = s.host.open_shared(&popup_spec(40.0), first_view) {
            s.first = Some(handle.id());
        }
    });
    settle(&mut rt);
    rt.update(move |_, tx| tx.focus(initial_focus, false));
    settle(&mut rt);
    rt.state.events.clear();
    rt
}

#[test]
fn popup_handler_focus_waits_for_newly_opened_shared_popup() {
    let mut rt = setup("first-field");
    assert_eq!(focused_keys(&mut rt), vec!["first:first-field"]);
    let first = rt.state.first.expect("first popup open");
    rt.state.host.simulate_click_key(first, "open-second").expect("click open-second");
    settle(&mut rt);
    assert_eq!(focused_keys(&mut rt), vec!["second:second-field"]);
    assert!(rt.state.events.contains(&("first-field", false)), "{:?}", rt.state.events);
    assert!(rt.state.events.contains(&("second-field", true)), "{:?}", rt.state.events);

    let mut rt = setup("win-field");
    assert_eq!(focused_keys(&mut rt), vec!["window:win-field"]);
    let first = rt.state.first.expect("first popup open");
    rt.state.host.simulate_click_key(first, "open-second").expect("click open-second");
    settle(&mut rt);
    assert_eq!(focused_keys(&mut rt), vec!["second:second-field"]);
    assert!(rt.state.events.contains(&("win-field", false)), "{:?}", rt.state.events);
    assert!(rt.state.events.contains(&("second-field", true)), "{:?}", rt.state.events);
}

#[test]
fn popup_handler_focus_via_forwarded_key_waits_for_newly_opened_shared_popup() {
    let mut rt = setup("first-field");
    assert_eq!(focused_keys(&mut rt), vec!["first:first-field"]);
    rt.key(KeyEvent { key: Key::Text("o".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_keys(&mut rt), vec!["second:second-field"]);
    assert!(rt.state.events.contains(&("first-field", false)), "{:?}", rt.state.events);
    assert!(rt.state.events.contains(&("second-field", true)), "{:?}", rt.state.events);
}

#[test]
fn popup_handler_focus_falls_back_to_parent_when_opened_popup_lacks_target() {
    let mut rt = setup("first-field");
    let first = rt.state.first.expect("first popup open");
    rt.state.host.simulate_click_key(first, "open-focus-win").expect("click open-focus-win");
    settle(&mut rt);
    assert_eq!(focused_keys(&mut rt), vec!["window:win-field"]);
    assert!(rt.state.events.contains(&("first-field", false)), "{:?}", rt.state.events);
    assert!(rt.state.events.contains(&("win-field", true)), "{:?}", rt.state.events);
}

#[test]
fn popup_handler_focus_missing_target_after_open_keeps_focus() {
    let mut rt = setup("first-field");
    let first = rt.state.first.expect("first popup open");
    rt.state
        .host
        .simulate_click_key(first, "open-focus-missing")
        .expect("click open-focus-missing");
    settle(&mut rt);
    assert_eq!(focused_keys(&mut rt), vec!["first:first-field"]);
    assert!(rt.state.events.is_empty(), "{:?}", rt.state.events);
}

#[test]
fn tx_blur_drops_focus_across_window_and_shared_popups() {
    // Window -> window
    let mut rt = setup("win-field");
    rt.update(|_, tx| tx.blur());
    settle(&mut rt);
    assert!(focused_keys(&mut rt).is_empty(), "{:?}", focused_keys(&mut rt));
    assert_eq!(rt.state.events, vec![("win-field", false)]);

    // Popup -> same popup
    let mut rt = setup("first-field");
    let first = rt.state.first.expect("first popup open");
    rt.state.host.simulate_click_key(first, "blur").expect("click blur");
    settle(&mut rt);
    assert!(focused_keys(&mut rt).is_empty(), "{:?}", focused_keys(&mut rt));
    assert_eq!(rt.state.events, vec![("first-field", false)]);

    // Window -> popup
    let mut rt = setup("first-field");
    rt.update(|_, tx| tx.blur());
    settle(&mut rt);
    assert!(focused_keys(&mut rt).is_empty(), "{:?}", focused_keys(&mut rt));
    assert_eq!(rt.state.events, vec![("first-field", false)]);

    // Popup -> window
    let mut rt = setup("win-field");
    let first = rt.state.first.expect("first popup open");
    rt.state.host.simulate_click_key(first, "blur").expect("click blur");
    settle(&mut rt);
    assert!(focused_keys(&mut rt).is_empty(), "{:?}", focused_keys(&mut rt));
    assert_eq!(rt.state.events, vec![("win-field", false)]);

    // Popup -> sibling popup
    let mut rt = setup("first-field");
    rt.update(|s, tx| {
        open_second(s);
        tx.focus("second-field", false);
    });
    settle(&mut rt);
    assert_eq!(focused_keys(&mut rt), vec!["second:second-field"]);
    rt.state.events.clear();
    let first = rt.state.first.expect("first popup open");
    rt.state.host.simulate_click_key(first, "blur").expect("click blur");
    settle(&mut rt);
    assert!(focused_keys(&mut rt).is_empty(), "{:?}", focused_keys(&mut rt));
    assert_eq!(rt.state.events, vec![("second-field", false)]);
}

#[test]
fn tx_blur_from_window_stops_forwarding_keys_to_popup() {
    let mut rt = setup("first-field");
    rt.update(|_, tx| tx.blur());
    rt.key(KeyEvent { key: Key::Text("o".into()), mods: Mods::default() });
    settle(&mut rt);
    assert!(rt.state.second.is_none(), "blurred popup must not receive forwarded key");
    assert!(focused_keys(&mut rt).is_empty(), "{:?}", focused_keys(&mut rt));
}

#[test]
fn tx_blur_then_focus_in_same_handler_keeps_new_focus() {
    let mut rt = setup("first-field");
    rt.update(|_, tx| {
        tx.blur();
        tx.focus("win-field", false);
    });
    settle(&mut rt);
    assert_eq!(focused_keys(&mut rt), vec!["window:win-field"]);

    rt.update(|s, _| open_second(s));
    settle(&mut rt);
    let first = rt.state.first.expect("first popup open");
    rt.state
        .host
        .simulate_click_key(first, "blur-then-focus-second")
        .expect("click blur-then-focus-second");
    settle(&mut rt);
    assert_eq!(focused_keys(&mut rt), vec!["second:second-field"]);
}

fn shift_key(pressed: bool, mods: Mods) -> PhysicalInput {
    PhysicalInput::Key {
        key: PhysicalKeyCode::ShiftLeft,
        mods,
        pressed,
        repeat: false,
        text: None,
        consumed_mods: Mods::default(),
    }
}

#[test]
fn on_modifiers_fires_immediately_while_shared_popup_owns_focus() {
    let none = Mods::default();
    let shift = Mods { shift: true, ..Mods::default() };
    let ctrl_alt = Mods { ctrl: true, alt: true, ..Mods::default() };

    for initial_focus in ["win-field", "first-field"] {
        let mut rt = setup(initial_focus);
        rt.state.mods_seen.clear();

        // X11-style order: physical key event carries pre-transition modifiers, followed by
        // `ModifiersChanged` in the same batch before the frame drains.
        for cycle in 0..2 {
            assert!(rt.physical_key_input_with_modifier(shift_key(true, none), None, None, None));
            let _ = rt.physical_observation(PhysicalInput::Modifiers(shift));
            rt.frame(1.0 / 60.0);
            assert_eq!(
                rt.state.mods_seen.len(),
                cycle * 2 + 1,
                "{initial_focus} cycle {cycle} down: {:?}",
                rt.state.mods_seen
            );
            assert_eq!(rt.state.mods_seen.last(), Some(&shift));

            let up_redraw =
                rt.physical_key_input_with_modifier(shift_key(false, shift), None, None, None);
            let mod_redraw = rt.physical_observation(PhysicalInput::Modifiers(none));
            assert!(up_redraw || mod_redraw, "{initial_focus} cycle {cycle} must request redraw");
            rt.frame(1.0 / 60.0);
            assert_eq!(
                rt.state.mods_seen.len(),
                cycle * 2 + 2,
                "{initial_focus} cycle {cycle} up: {:?}",
                rt.state.mods_seen
            );
            assert_eq!(rt.state.mods_seen.last(), Some(&none));
        }

        // Standalone modifier transitions (for example macOS `FlagsChanged`) also fire at once.
        assert!(rt.physical_observation(PhysicalInput::Modifiers(ctrl_alt)));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.mods_seen.last(), Some(&ctrl_alt));
        assert!(rt.physical_observation(PhysicalInput::Modifiers(none)));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.mods_seen, vec![shift, none, shift, none, ctrl_alt, none]);
    }
}

#[test]
fn shared_popup_receives_at_rest_modifier_release_without_sticking() {
    let none = Mods::default();
    let shift = Mods { shift: true, ..Mods::default() };
    let mut rt = setup("first-field");
    let first = rt.state.first.expect("first popup open");

    assert!(rt.physical_key_input_with_modifier(shift_key(true, none), None, None, None));
    let _ = rt.physical_observation(PhysicalInput::Modifiers(shift));
    rt.frame(1.0 / 60.0);
    rt.state.host.simulate_click_key(first, "record-mods").expect("click while held");
    settle(&mut rt);

    // Release Shift while the parent window is at rest.
    let _ = rt.physical_key_input_with_modifier(shift_key(false, shift), None, None, None);
    let _ = rt.physical_observation(PhysicalInput::Modifiers(none));
    rt.frame(1.0 / 60.0);
    rt.state.host.simulate_click_key(first, "record-mods").expect("click after release");
    settle(&mut rt);

    assert_eq!(rt.state.popup_press_mods, vec![shift, none]);
}

#[test]
fn on_modifiers_receives_popup_backend_modifier_events() {
    let none = Mods::default();
    let shift = Mods { shift: true, ..Mods::default() };
    let app = App::new(AppSpec::new("shared-popup-mods", (400.0, 320.0), State::default, window_view))
        .popup_host(|s| &mut s.host)
        .on_modifiers(|s, mods, _| s.mods_seen.push(mods));
    let mut rt = app.headless_runtime((400.0, 320.0), Env::default());
    let (host, mock) = host_with_mock();
    rt.state.host = host;
    settle(&mut rt);

    rt.update(|s, _| {
        if let PopupOutcome::Native(handle) = s.host.open_shared(&popup_spec(40.0), first_view) {
            s.first = Some(handle.id());
        }
    });
    let id = rt.state.first.expect("mock popup open");
    mock.borrow_mut().pending_events.push_back(BackendEvent::Configured {
        id,
        serial: 1,
        rect: PopupAnchorRect::new(16.0, 40.0, 220.0, 120.0),
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("first-field", false));
    settle(&mut rt);
    rt.state.mods_seen.clear();

    // Duplicate Shift-down events collapse into a single `on_modifiers` call.
    for _ in 0..2 {
        mock.borrow_mut().pending_events.push_back(BackendEvent::KeyboardModifiers {
            id,
            mods: shift,
            modifier_state: KeyModifierState::default(),
        });
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mods_seen, vec![shift]);

    mock.borrow_mut().pending_events.push_back(BackendEvent::KeyboardModifiers {
        id,
        mods: none,
        modifier_state: KeyModifierState::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mods_seen, vec![shift, none]);

    // A down-then-up pair arriving in the same poll delivers both transitions in order.
    for mods in [shift, none] {
        mock.borrow_mut().pending_events.push_back(BackendEvent::KeyboardModifiers {
            id,
            mods,
            modifier_state: KeyModifierState::default(),
        });
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mods_seen, vec![shift, none, shift, none]);
}

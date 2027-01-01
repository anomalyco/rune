//! Cross-surface `Tx::focus` routing tests for shared-state `PopupHost` popups (#13960).

use crate::{App, AppSpec, Cx, El, Env, Key, KeyEvent, Mods, Runtime, Tx, el};

use super::super::super::{PopupHost, PopupId, PopupOutcome, PopupPlacement, PopupSpec};

#[derive(Default)]
struct State {
    host: PopupHost,
    first: Option<PopupId>,
    second: Option<PopupId>,
    events: Vec<(&'static str, bool)>,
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
        .popup_host(|s| &mut s.host);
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

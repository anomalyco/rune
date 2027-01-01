//! Single-owner logical focus tests for `El::modal` across a parent window and multiple
//! shared-state `PopupHost` popups (#13899).

use crate::{App, AppSpec, Cx, El, Env, Key, KeyEvent, Mods, Runtime, Tx, el};

use super::super::super::{
    PopupDismissReason, PopupHost, PopupId, PopupOutcome, PopupPlacement, PopupSpec,
};

#[derive(Default)]
struct State {
    host: PopupHost,
    first: Option<PopupId>,
    second: Option<PopupId>,
    modal_in_window: bool,
    modal_in_first: bool,
    modal_in_second: bool,
    autofocus_first: bool,
    inner_modal_in_first: bool,
    refocus_once_on_b_blur: bool,
    heard: Vec<String>,
    keys: Vec<String>,
}

fn btn(key: &'static str, x: f32, y: f32) -> El {
    el().key(key)
        .role("button")
        .label(key)
        .absolute(x, y)
        .size(80.0, 28.0)
        .focusable(true)
        .on_focus_change(move |s: &mut State, on: bool, tx: &mut Tx| {
            s.heard.push(format!("{key} {on}"));
            if key == "b" && !on && s.refocus_once_on_b_blur {
                s.refocus_once_on_b_blur = false;
                tx.focus("a", false);
            }
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            if let Key::Text(t) = &ev.key {
                s.keys.push(format!("{key}:{t}"));
                return true;
            }
            false
        })
}

fn first_view(s: &State, _: &mut Cx<State>) -> El {
    let a = if s.autofocus_first { btn("a", 0.0, 0.0).autofocus() } else { btn("a", 0.0, 0.0) };
    let b = btn("b", 0.0, 36.0);
    let to_parent = el()
        .key("to-parent")
        .role("button")
        .label("to-parent")
        .absolute(90.0, 0.0)
        .size(80.0, 28.0)
        .focusable(true)
        .on_press(|_: &mut State, tx: &mut Tx| tx.focus("behind", false));
    let content = el()
        .key("first-panel")
        .w_full()
        .h_full()
        .child(a)
        .child(b)
        .child(to_parent)
        .children(s.inner_modal_in_first.then(|| {
            el().key("inner-modal")
                .absolute(0.0, 0.0)
                .size(180.0, 80.0)
                .modal(false, |_: &mut State| {})
                .child(btn("m", 0.0, 0.0))
        }));
    if s.modal_in_first { content.modal(false, |_: &mut State| {}) } else { content }
}

fn second_view(s: &State, _: &mut Cx<State>) -> El {
    let content = el().key("second-panel").w_full().h_full().child(btn("c", 0.0, 0.0));
    if s.modal_in_second { content.modal(false, |_: &mut State| {}) } else { content }
}

fn window_view(s: &State, _: &mut Cx<State>) -> El {
    el().w_full()
        .h_full()
        .child(btn("behind", 10.0, 10.0))
        .children(s.modal_in_window.then(|| {
            el().key("blocker")
                .absolute(0.0, 0.0)
                .size(400.0, 300.0)
                .modal(false, |_: &mut State| {})
        }))
}

fn settle(rt: &mut Runtime<State>) {
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
}

fn focused(rt: &mut Runtime<State>) -> Vec<String> {
    let mut out: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.focused)
        .map(|e| format!("window:{}", e.key.unwrap_or_default()))
        .collect();
    for (name, id) in [("first", rt.state.first), ("second", rt.state.second)] {
        let Some(id) = id else { continue };
        out.extend(
            rt.state
                .host
                .popup_elements(id)
                .into_iter()
                .filter(|e| e.focused)
                .map(|e| format!("{name}:{}", e.key.unwrap_or_default())),
        );
    }
    out
}

fn boot(configure: impl FnOnce(&mut State) + 'static) -> Runtime<State> {
    let app = App::new(AppSpec::new("shared-modal-focus", (400.0, 300.0), State::default, window_view))
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    settle(&mut rt);
    rt.update(move |s, _| {
        configure(s);
        let spec = |y| {
            PopupSpec::new(PopupPlacement::at_point(20.0, y, (200.0, 90.0)))
                .dismiss_on_outside_click(false)
        };
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec(50.0), first_view) {
            s.first = Some(h.id());
        }
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec(160.0), second_view) {
            s.second = Some(h.id());
        }
    });
    settle(&mut rt);
    rt
}

#[test]
fn modal_popup_yields_focus_to_sibling_popup_and_keys_follow_owner() {
    let mut rt = boot(|s| s.modal_in_first = true);
    let first = rt.state.first.expect("first popup");
    let second = rt.state.second.expect("second popup");
    assert_eq!(focused(&mut rt), vec!["first:a"]);

    rt.state.heard.clear();
    rt.state.host.simulate_click_key(first, "b").expect("click b");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["first:b"]);
    assert_eq!(rt.state.heard, vec!["a false", "b true"]);

    // Clicking `c` in `second` blurs `first` without `first`'s modal restoring `a`.
    rt.state.heard.clear();
    rt.state.host.simulate_click_key(second, "c").expect("click c");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["second:c"]);
    assert_eq!(rt.state.heard, vec!["c true", "b false"]);

    // Repeated `Tx::focus("c")` stays on `second:c` with no spurious blur/refocus on `first`.
    rt.state.heard.clear();
    rt.update(|_, tx| tx.focus("c", false));
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["second:c"]);
    assert!(rt.state.heard.is_empty(), "unexpected focus churn: {:?}", rt.state.heard);

    // Keys arriving on the parent window route to `second:c`, the single focused element.
    rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.keys, vec!["c:x"]);

    // Clicking back into `first` moves focus and key routing cleanly back to `first:b`.
    rt.state.host.simulate_click_key(first, "b").expect("click b again");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["first:b"]);
    rt.key(KeyEvent { key: Key::Text("y".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.keys, vec!["c:x", "b:y"]);
}

#[test]
fn modal_popup_yields_focus_to_parent_window() {
    let mut rt = boot(|s| s.modal_in_first = true);
    let first = rt.state.first.expect("first popup");
    assert_eq!(focused(&mut rt), vec!["first:a"]);

    // Direct click in the parent window takes focus without `first`'s modal reclaiming it.
    rt.click("behind");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["window:behind"]);
    assert!(!rt.core().shared_popup_owns_focus());

    // Moving back to `first`, then forwarding `Tx::focus("behind")` from inside `first`.
    rt.state.host.simulate_click_key(first, "to-parent").expect("click to-parent");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["window:behind"]);
    assert!(!rt.core().shared_popup_owns_focus());
}

#[test]
fn two_modal_popups_keep_single_focus_and_rescue_on_dismiss() {
    let mut rt = boot(|s| {
        s.modal_in_first = true;
        s.modal_in_second = true;
    });
    let first = rt.state.first.expect("first popup");
    assert_eq!(focused(&mut rt), vec!["second:c"]);

    rt.state.host.simulate_click_key(first, "b").expect("click b");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["first:b"]);

    // Dismissing the focused modal popup lets the remaining open modal popup rescue focus.
    rt.update(move |s, _| {
        s.host.dismiss(first, PopupDismissReason::Programmatic);
        s.first = None;
    });
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["second:c"]);
}

#[test]
fn window_modal_yields_to_shared_popup_and_rescues_on_dismiss() {
    let mut rt = boot(|s| s.modal_in_window = true);
    let first = rt.state.first.expect("first popup");
    assert_eq!(focused(&mut rt), vec!["window:blocker"]);

    rt.state.host.simulate_click_key(first, "b").expect("click b");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["first:b"]);

    rt.update(move |s, _| {
        s.host.dismiss(first, PopupDismissReason::Programmatic);
        s.first = None;
    });
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["window:blocker"]);
}

#[test]
fn modal_popup_with_autofocus_does_not_refocus_when_blurred_by_sibling() {
    let mut rt = boot(|s| {
        s.modal_in_first = true;
        s.autofocus_first = true;
    });
    let second = rt.state.second.expect("second popup");
    assert_eq!(focused(&mut rt), vec!["first:a"]);

    rt.state.host.simulate_click_key(second, "c").expect("click c");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["second:c"]);
}

#[test]
fn closing_modal_in_blurred_popup_does_not_steal_sibling_focus() {
    let mut rt = boot(|_| {});
    let first = rt.state.first.expect("first popup");
    let second = rt.state.second.expect("second popup");

    rt.state.host.simulate_click_key(first, "b").expect("click b");
    settle(&mut rt);
    rt.update(|s, _| s.inner_modal_in_first = true);
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["first:m"]);

    rt.state.host.simulate_click_key(second, "c").expect("click c");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["second:c"]);

    // Closing `first`'s inner modal while `second` owns focus must not return focus to `first:b`.
    rt.update(|s, _| s.inner_modal_in_first = false);
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["second:c"]);
}

#[test]
fn explicit_refocus_during_blur_keeps_single_focus_owner() {
    let mut rt = boot(|s| s.refocus_once_on_b_blur = true);
    let first = rt.state.first.expect("first popup");
    let second = rt.state.second.expect("second popup");

    rt.state.host.simulate_click_key(first, "b").expect("click b");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["first:b"]);

    // `b`'s blur handler calls `tx.focus("a", false)` once; `first:a` must become the sole owner.
    rt.state.host.simulate_click_key(second, "c").expect("click c");
    settle(&mut rt);
    assert_eq!(focused(&mut rt), vec!["first:a"]);
    rt.key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.keys, vec!["a:k"]);
}

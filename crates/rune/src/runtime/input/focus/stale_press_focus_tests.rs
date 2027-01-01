//! Regression tests for queued pointer-press focus (`Action::FocusControl`) when the pressed
//! control is removed or becomes unfocusable before the action drains (#13916).

use super::*;
use crate::{Cx, El, Env, Key, KeyEvent, Mods, col, el, region, region_with};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.core()
        .focused_index()
        .and_then(|i| rt.core().tree.node(i).key.as_deref().map(str::to_owned))
}

fn text_key(s: &str) -> KeyEvent {
    KeyEvent {
        key: Key::Text(s.into()),
        mods: Mods::default(),
    }
}

#[derive(Default)]
struct SwapState {
    swapped: bool,
    keys: usize,
    presses: usize,
    blurs: usize,
    unrelated: usize,
}

fn swap_view(s: &SwapState, is_modal: bool) -> El {
    let mut host = col()
        .key("host")
        .size(240.0, 120.0)
        .focusable(true)
        .on_focus_change(|s: &mut SwapState, focused, _| {
            if !focused {
                s.blurs += 1;
            }
        })
        .on_key(|s: &mut SwapState, ev, _| {
            if ev.key == Key::Text("a".into()) {
                s.keys += 1;
                true
            } else {
                false
            }
        })
        .child(
            col()
                .key(if s.swapped { "after" } else { "before" })
                .child(
                    el().key("btn")
                        .size(100.0, 32.0)
                        .focusable(true)
                        .on_press(|s: &mut SwapState| s.presses += 1),
                ),
        );
    if is_modal {
        host = host.modal(false, |_: &mut SwapState| {});
    }
    host
}

#[test]
fn replaced_pressed_button_in_modal_keeps_dialog_focus_and_keys() {
    let mut rt = Runtime::new(
        SwapState::default(),
        |s, _: &mut Cx<SwapState>| swap_view(s, true),
        (240.0, 120.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("host", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    rt.state.blurs = 0;

    let (bx, by) = rt.find("btn").expect("button present");
    // A queued key before pointer-down forces pending dirty state to commit before the queued
    // `Action::FocusControl` for the old button drains.
    rt.key(text_key("z"));
    rt.pointer_down(bx, by);
    rt.update(|s, _| s.swapped = true);
    rt.pointer_up(bx, by);
    rt.frame(0.0);

    assert_eq!(rt.state.presses, 0, "release must not activate the replacement button");
    assert_eq!(rt.state.blurs, 0, "stale press focus must not blur the dialog");
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));

    rt.key(text_key("a"));
    rt.frame(0.0);
    assert_eq!(rt.state.keys, 1, "dialog must continue receiving keyboard input");

    // A fresh press on the replacement button still focuses and activates it.
    let (nx, ny) = rt.find("btn").expect("replacement button present");
    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("btn"));
}

#[test]
fn replaced_pressed_button_without_modal_keeps_prior_focus() {
    let mut rt = Runtime::new(
        SwapState::default(),
        |s, _: &mut Cx<SwapState>| swap_view(s, false),
        (240.0, 120.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("host", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    rt.state.blurs = 0;

    let (bx, by) = rt.find("btn").expect("button present");
    rt.key(text_key("z"));
    rt.pointer_down(bx, by);
    rt.update(|s, _| s.swapped = true);
    rt.pointer_up(bx, by);
    rt.frame(0.0);

    assert_eq!(rt.state.presses, 0);
    assert_eq!(rt.state.blurs, 0, "stale press focus must not blur the prior owner");
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));

    rt.key(text_key("a"));
    rt.frame(0.0);
    assert_eq!(rt.state.keys, 1);
}

#[test]
fn replaced_pressed_button_with_kept_region_keeps_focus_and_live_region_button_focuses() {
    fn view(s: &SwapState, _: &mut Cx<SwapState>) -> El {
        let swapped = s.swapped;
        col()
            .key("dialog")
            .size(240.0, 120.0)
            .focusable(true)
            .modal(false, |_: &mut SwapState| {})
            .on_key(|s: &mut SwapState, ev, _| {
                if ev.key == Key::Text("a".into()) {
                    s.keys += 1;
                    true
                } else {
                    false
                }
            })
            .child(region_with("slot", swapped, move || {
                col().child(
                    col().key(if swapped { "after" } else { "before" }).child(
                        el().key("btn")
                            .size(100.0, 32.0)
                            .focusable(true)
                            .on_press(|s: &mut SwapState| s.presses += 1),
                    ),
                )
            }))
            .child(region("kept", || {
                col().child(
                    el().key("kept-btn")
                        .size(100.0, 32.0)
                        .focusable(true)
                        .on_press(|s: &mut SwapState| s.presses += 10),
                )
            }))
    }

    let mut rt = Runtime::new(SwapState::default(), view, (240.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("dialog", true));
    rt.frame(0.0);

    let (bx, by) = rt.find("btn").expect("button present");
    rt.key(text_key("z"));
    rt.pointer_down(bx, by);
    rt.update(|s, _| s.swapped = true);
    rt.pointer_up(bx, by);
    rt.frame(0.0);

    assert_eq!(rt.state.presses, 0);
    assert_eq!(focused_key(&rt).as_deref(), Some("dialog"));
    rt.key(text_key("a"));
    rt.frame(0.0);
    assert_eq!(rt.state.keys, 1);

    // Pressing a button inside a kept region across an unrelated routed commit still focuses it.
    let (kx, ky) = rt.find("kept-btn").expect("kept button present");
    rt.key(text_key("z"));
    rt.pointer_down(kx, ky);
    rt.update(|s, _| s.unrelated += 1);
    rt.pointer_up(kx, ky);
    rt.frame(0.0);

    assert_eq!(rt.state.presses, 10);
    assert_eq!(focused_key(&rt).as_deref(), Some("kept-btn"));
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Ineligibility {
    #[default]
    None,
    Disabled,
    Hidden,
    Inert,
    CoveredByModal,
}

#[derive(Default)]
struct GateState {
    gate: Ineligibility,
    keys: usize,
    inner_keys: usize,
}

#[test]
fn pressed_button_becoming_unfocusable_before_drain_drops_stale_focus() {
    fn view(s: &GateState, _: &mut Cx<GateState>) -> El {
        let mut btn = el().key("btn").size(100.0, 32.0).focusable(true);
        match s.gate {
            Ineligibility::Disabled => btn = btn.disabled(true),
            Ineligibility::Hidden => btn = btn.opacity(0.0),
            Ineligibility::Inert => btn = btn.inert(),
            Ineligibility::None | Ineligibility::CoveredByModal => {}
        }
        let mut root = col()
            .key("dialog")
            .size(240.0, 120.0)
            .focusable(true)
            .modal(false, |_: &mut GateState| {})
            .on_key(|s: &mut GateState, ev, _| {
                if ev.key == Key::Text("a".into()) {
                    s.keys += 1;
                    true
                } else {
                    false
                }
            })
            .child(btn);
        if s.gate == Ineligibility::CoveredByModal {
            root = root.child(
                col()
                    .key("inner")
                    .size(160.0, 60.0)
                    .focusable(true)
                    .autofocus()
                    .modal(false, |_: &mut GateState| {})
                    .on_key(|s: &mut GateState, ev, _| {
                        if ev.key == Key::Text("a".into()) {
                            s.inner_keys += 1;
                            true
                        } else {
                            false
                        }
                    }),
            );
        }
        root
    }

    for gate in [
        Ineligibility::Disabled,
        Ineligibility::Hidden,
        Ineligibility::Inert,
        Ineligibility::CoveredByModal,
    ] {
        let mut rt = Runtime::new(GateState::default(), view, (240.0, 120.0), Env::new(false, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("dialog", true));
        rt.frame(0.0);

        let (bx, by) = rt.find("btn").expect("button present");
        rt.key(text_key("z"));
        rt.pointer_down(bx, by);
        rt.update(|s, _| s.gate = gate);
        rt.pointer_up(bx, by);
        rt.frame(0.0);

        let expected = if gate == Ineligibility::CoveredByModal {
            "inner"
        } else {
            "dialog"
        };
        assert_eq!(focused_key(&rt).as_deref(), Some(expected));

        rt.key(text_key("a"));
        rt.frame(0.0);
        if gate == Ineligibility::CoveredByModal {
            assert_eq!(rt.state.inner_keys, 1);
            assert_eq!(rt.state.keys, 0);
        } else {
            assert_eq!(rt.state.keys, 1);
        }
    }
}

#[test]
fn pressed_button_removed_across_frames_in_modal_still_receives_keys() {
    let mut rt = Runtime::new(
        SwapState::default(),
        |s, _: &mut Cx<SwapState>| swap_view(s, true),
        (240.0, 120.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let (bx, by) = rt.find("btn").expect("button present");

    rt.pointer_down(bx, by);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("btn"));

    rt.update(|s, _| s.swapped = true);
    rt.frame(0.0);

    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 0, "release must not activate the replacement button");
    assert!(focused_key(&rt).is_some(), "modal must still hold focus after removing held button");

    rt.key(text_key("a"));
    rt.frame(0.0);
    assert_eq!(rt.state.keys, 1, "dialog must still receive keys after removing held button");
}

#[test]
fn aria_disabled_button_still_receives_press_focus() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 100.0).child(
            el().key("soft-off")
                .size(100.0, 32.0)
                .focusable(true)
                .aria_disabled(true),
        )
    }

    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("soft-off").expect("button present");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("soft-off"));
}

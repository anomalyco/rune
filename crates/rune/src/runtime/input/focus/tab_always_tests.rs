//! Tests for [`El::tab_always`]: per-element (and roving [`El::focus_group`]) opt-in to the
//! restricted `Tab` / `Shift+Tab` ring when Full Keyboard Access is off and
//! [`App::tab_visits_controls`](crate::App::tab_visits_controls) is `false`.

use crate::edit::TextEdit;
use crate::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextStyle, Tx, col, el, row, text_input};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn tab<S: 'static>(rt: &mut Runtime<S>) {
    send_key(rt, Key::Tab, Mods::default());
}

fn shift_tab<S: 'static>(rt: &mut Runtime<S>) {
    send_key(rt, Key::Tab, Mods { shift: true, ..Mods::default() });
}

fn press_btn(key: &'static str) -> El {
    el().key(key).role("button").label(key).size(80.0, 24.0).focusable(true)
}

#[test]
fn tab_always_admits_control_into_restricted_tab_order_and_activates_on_return() {
    #[derive(Default)]
    struct State {
        field: TextEdit,
        pressed: Vec<&'static str>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 240.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(200.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.field),
            )
            .child(press_btn("ordinary").on_press(|s: &mut State| s.pressed.push("ordinary")))
            .child(
                press_btn("return-only")
                    .press_on_return()
                    .on_press(|s: &mut State| s.pressed.push("return-only")),
            )
            .child(
                press_btn("refresh")
                    .press_on_return()
                    .tab_always(true)
                    .on_press(|s: &mut State| s.pressed.push("refresh")),
            )
            .child(
                col().role("list").focus_group()
                    .child(press_btn("row0").focus_selected(true))
                    .child(press_btn("row1")),
            )
            .child(
                press_btn("close")
                    .press_on_return()
                    .tab_always(true)
                    .on_press(|s: &mut State| s.pressed.push("close")),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_full_keyboard_access(false);

    // Forward Tab visits field -> refresh -> row0 -> close -> field, skipping ordinary and return-only.
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("refresh"));

    // Return activates the focused press_on_return control without any dummy on_key handler.
    send_key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.pressed, ["refresh"]);

    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("row0"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("close"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    // Reverse Shift+Tab mirrors the same restricted ring.
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("close"));
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("row0"));
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("refresh"));
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    // With Full Keyboard Access on, ordinary and return-only controls rejoin Tab order.
    rt.set_full_keyboard_access(true);
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("ordinary"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("return-only"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("refresh"));
}

#[test]
fn tab_always_false_clears_opt_in_avoids_cold_alloc_and_updates_keep_epoch() {
    // Setting false on a fresh element must not allocate Cold<FocusSpec>.
    let bare = el().tab_always(false);
    assert!(bare.cold.focus.is_empty(), "tab_always(false) on a fresh El must keep FocusSpec empty");

    fn view(on: &bool, _: &mut Cx<bool>) -> El {
        col().size(240.0, 120.0)
            .child(press_btn("cleared").tab_always(true).tab_always(false))
            .child(press_btn("dynamic").tab_always(*on))
    }

    let mut rt = Runtime::new(false, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_full_keyboard_access(false);

    let epoch_of = |rt: &Runtime<bool>, key: &str| -> u32 {
        rt.core()
            .tree
            .iter_nodes()
            .find(|n| n.key.as_deref() == Some(key))
            .map(|n| n.epoch)
            .unwrap_or_else(|| panic!("missing node '{key}'"))
    };

    // Nothing is reachable when both controls have tab_always == false.
    tab(&mut rt);
    assert_eq!(focused_key(&rt), None);

    let ep0 = epoch_of(&rt, "dynamic");
    rt.update(|on, _| *on = true);
    rt.frame(0.0);
    let ep1 = epoch_of(&rt, "dynamic");
    assert_ne!(ep0, ep1, "flipping tab_always(false -> true) must invalidate retained node epoch");

    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dynamic"));

    // Flipping back to false removes it from restricted Tab order and updates epoch again.
    rt.update(|on, tx| {
        *on = false;
        tx.blur();
    });
    rt.frame(0.0);
    let ep2 = epoch_of(&rt, "dynamic");
    assert_ne!(ep1, ep2, "flipping tab_always(true -> false) must invalidate retained node epoch");

    tab(&mut rt);
    assert_eq!(focused_key(&rt), None);
}

#[test]
fn tab_always_respects_focusability_disabled_tab_index_visibility_and_ordering() {
    #[derive(Default)]
    struct State {
        web: bool,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        if s.web {
            cx.web_focus();
        }
        col().size(300.0, 320.0)
            .child(el().key("not-focusable").role("button").size(80.0, 24.0).tab_always(true))
            .child(
                el().key("opted-out")
                    .role("button")
                    .size(80.0, 24.0)
                    .focusable(false)
                    .tab_always(true)
                    .on_press(|_: &mut State| {}),
            )
            .child(press_btn("disabled").disabled(true).tab_always(true))
            .child(col().disabled(true).child(press_btn("disabled-child").tab_always(true)))
            .child(press_btn("inert-btn").inert().tab_always(true))
            .child(press_btn("hidden").opacity(0.0).tab_always(true))
            .child(el().key("zero").role("button").size(0.0, 0.0).focusable(true).tab_always(true))
            .child(press_btn("neg-tab").tab_index(-1).tab_always(true))
            .child(press_btn("second").tab_always(true))
            .child(press_btn("aria-dis").aria_disabled(true).tab_always(true))
            .child(press_btn("first").tab_index(1).tab_always(true))
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_full_keyboard_access(false);

    // Positive tab_index sorts ahead of document order; aria_disabled stays focusable;
    // unfocusable, focusable(false), disabled, ancestor-disabled, inert, opacity(0), zero-sized,
    // and tab_index(-1) are all excluded.
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("second"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("aria-dis"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));

    // Non-focusable element with tab_always(true) cannot even be focused programmatically.
    rt.update(|_, tx| tx.focus("not-focusable", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));

    // Programmatically focusing tab_index(-1) works, and Tab steps from its document position to "second".
    rt.update(|_, tx| tx.focus("neg-tab", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("neg-tab"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("second"));

    // Even under Cx::web_focus(), focusable(false).tab_always(true) stays excluded.
    // Blurring from "second" keeps it as web_focus's sequential starting point.
    rt.update(|s, tx| {
        s.web = true;
        tx.blur();
    });
    rt.frame(0.0);
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("aria-dis"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("second"));
}

#[test]
fn tab_always_on_focus_group_admits_active_item_without_leaking_to_plain_containers() {
    fn view(selected: &usize, _: &mut Cx<usize>) -> El {
        col().size(400.0, 240.0)
            // Plain container with tab_always(true) must NOT admit un-opted buttons inside it.
            .child(col().key("plain-wrap").tab_always(true).child(press_btn("plain-child")))
            // Non-list focus_group without tab_always stays skipped in restricted mode.
            .child(
                row().role("tablist").focus_group()
                    .child(el().key("skip-tab").role("tab").size(60.0, 24.0).focusable(true).focus_selected(true)),
            )
            // Non-list focus_group whose chosen item opts in directly admits that item.
            .child(
                row().role("toolbar").focus_group()
                    .child(press_btn("tool-opt").focus_selected(true).tab_always(true))
                    .child(press_btn("tool-plain")),
            )
            // Non-list focus_group WITH tab_always(true) admits whichever roving item is active.
            .child(
                row().role("tablist").focus_group().tab_always(true)
                    .child(
                        row().key("tab-a").role("tab").size(90.0, 24.0).focusable(true)
                            .focus_selected(*selected == 0)
                            .on_press(|s: &mut usize| *s = 0)
                            // Nested focusable control inside a tab item is not a roving group item.
                            .child(el().key("tab-a-close").role("button").size(16.0, 16.0).focusable(true)),
                    )
                    .child(
                        el().key("tab-b").role("tab").size(60.0, 24.0).focusable(true)
                            .focus_selected(*selected == 1)
                            .on_press(|s: &mut usize| *s = 1),
                    ),
            )
            .child(press_btn("after").tab_always(true))
    }

    let mut rt = Runtime::new(0_usize, view, (400.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_full_keyboard_access(false);

    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("tool-opt"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("tab-a"));

    // Arrow moves roving focus inside the tablist to tab-b (and tab role follows selection).
    send_key(&mut rt, Key::Right, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("tab-b"));
    assert_eq!(rt.state, 1);

    // Tab advances past tab-a-close (un-opted nested control) to "after", then wraps back through
    // tool-opt to tab-b (the newly selected item of the tab_always focus_group).
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("tool-opt"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("tab-b"));
}

#[test]
fn tab_always_respects_modal_trap_key_layer_and_cx_press_on_return() {
    #[derive(Default)]
    struct State {
        modal_open: bool,
        modal_empty: bool,
        layer_open: bool,
        window_return: bool,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        if s.window_return {
            cx.press_on_return();
        }
        let mut root = col().size(360.0, 280.0)
            .child(press_btn("bg-ordinary"))
            .child(press_btn("bg-opted").tab_always(true));

        if s.modal_open {
            let mut dlg = col().key("dlg").role("dialog").label("Dialog").size(240.0, 140.0).modal_trap()
                .child(press_btn("dlg-ordinary"));
            if !s.modal_empty {
                dlg = dlg
                    .child(press_btn("dlg-refresh").press_on_return().tab_always(true))
                    .child(press_btn("dlg-close").press_on_return().tab_always(true));
            }
            root = root.child(dlg);
        }

        if s.layer_open {
            let layer = col().key("layer").size(200.0, 100.0)
                .key_layer(|_: &mut State, _, _| false)
                .child(press_btn("layer-ordinary"))
                .child(press_btn("layer-a").tab_always(true))
                .child(press_btn("layer-b").tab_always(true));
            root = root.child(layer);
        }

        root
    }

    let mut rt = Runtime::new(State::default(), view, (360.0, 280.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_full_keyboard_access(false);

    // Cx::press_on_return() alone must NOT admit bg-ordinary into restricted Tab order.
    rt.update(|s, _| s.window_return = true);
    rt.frame(0.0);
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("bg-opted"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("bg-opted"));

    // Inside a modal, Tab cycles only the modal's opted-in stops (not bg-opted or dlg-ordinary).
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-refresh"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-close"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-refresh"));
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg-close"));

    // A modal with no restricted Tab stops still traps Tab (never escapes to bg-opted).
    rt.update(|s, _| s.modal_empty = true);
    rt.frame(0.0);
    let before = focused_key(&rt);
    tab(&mut rt);
    assert_ne!(focused_key(&rt).as_deref(), Some("bg-opted"));
    assert_eq!(focused_key(&rt), before);

    // Inside an active key_layer, Tab stays scoped to opted-in stops inside that layer.
    rt.update(|s, _| {
        s.modal_open = false;
        s.modal_empty = false;
        s.layer_open = true;
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("layer-a", true));
    rt.frame(0.0);
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("layer-b"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("layer-a"));
}

#[test]
fn tab_always_avoids_on_key_click_capture_and_preserves_el_and_tx_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    #[derive(Default)]
    struct State {
        child_clicks: usize,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 160.0)
            .child(
                col().key("with-on-key").size(140.0, 50.0).focusable(true)
                    .on_key(|_: &mut State, _, _| false)
                    .child(
                        el().key("on-key-child").size(100.0, 30.0)
                            .on_press(|s: &mut State| s.child_clicks += 1),
                    ),
            )
            .child(
                col().key("with-tab-always").size(140.0, 50.0).focusable(true)
                    .tab_always(true)
                    .child(
                        el().key("tab-always-child").size(100.0, 30.0)
                            .on_press(|s: &mut State| s.child_clicks += 1),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.set_full_keyboard_access(false);

    // Both containers are reachable via restricted Tab.
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("with-on-key"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("with-tab-always"));

    // Clicking an unfocusable child inside an on_key container focuses that ancestor.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    let (kx, ky) = rt.find("on-key-child").unwrap_or_else(|| panic!("missing on-key-child"));
    rt.pointer_down(kx, ky);
    rt.pointer_up(kx, ky);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("with-on-key"));

    // Clicking an unfocusable child inside a tab_always container does NOT capture ancestor focus.
    let (tx, ty) = rt.find("tab-always-child").unwrap_or_else(|| panic!("missing tab-always-child"));
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt), None, "tab_always must not trigger on_key's ancestor click-focus capture");
    assert_eq!(rt.state.child_clicks, 2);
}

#[test]
fn claims_menu_keys_and_defer_to_menu_negotiate_with_menu_shortcuts() {
    assert!(el().claims_menu_keys(false).cold.focus.is_empty());

    #[derive(Clone, Copy)]
    enum Mode { Claim, Pass, Defer }
    struct S {
        claims: bool,
        mode: Mode,
        log: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut crate::Cx<S>) -> crate::El {
        col()
            .size(300.0, 200.0)
            .on_menu_shortcut(|s: &mut S, _, _| {
                s.log.push("menu");
                true
            })
            .on_key(|s: &mut S, _, _| {
                s.log.push("outer");
                true
            })
            .child(
                el().key("term")
                    .size(200.0, 100.0)
                    .focusable(true)
                    .claims_menu_keys(s.claims)
                    .on_key(|s: &mut S, _, tx| {
                        s.log.push("term");
                        match s.mode {
                            Mode::Claim => true,
                            Mode::Pass => false,
                            Mode::Defer => {
                                tx.defer_to_menu();
                                false
                            }
                        }
                    }),
            )
    }

    let mut rt = crate::Runtime::new(
        S { claims: false, mode: Mode::Claim, log: Vec::new() },
        view,
        (300.0, 200.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("term", true));
    rt.frame(0.0);

    let send = |rt: &mut crate::Runtime<S>| {
        rt.state.log.clear();
        rt.key(crate::KeyEvent { key: crate::Key::Command('k'), mods: crate::Mods::default() });
        rt.frame(0.0);
        rt.state.log.clone()
    };

    // Default (false): eager menu shortcut wins before focused view.
    assert_eq!(send(&mut rt), vec!["menu"]);

    // claims_menu_keys(true) + Claim: focused view consumes before menu.
    rt.update(|s, _| { s.claims = true; s.mode = Mode::Claim; });
    rt.frame(0.0);
    assert_eq!(send(&mut rt), vec!["term"]);

    // claims_menu_keys(true) + Pass: bubbles to outer on_key normally.
    rt.update(|s, _| s.mode = Mode::Pass);
    rt.frame(0.0);
    assert_eq!(send(&mut rt), vec!["term", "outer"]);

    // claims_menu_keys(true) + Defer: skips outer on_key and goes straight to menu.
    rt.update(|s, _| s.mode = Mode::Defer);
    rt.frame(0.0);
    assert_eq!(send(&mut rt), vec!["term", "menu"]);
}

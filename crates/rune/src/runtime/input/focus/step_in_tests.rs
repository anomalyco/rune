//! Unit tests for `Tx::focus_next_in` and `Tx::focus_previous_in` (`#7116`):
//! clamped scoped Tab-order stepping across heterogeneous controls, scrolled views,
//! nearest-scope & portal resolution, burst keys, ring modality, and edge cases.

use super::*;
use crate::{
    Color, Cx, El, Env, Key, KeyEvent, Link, Mods, OverlayTarget, Runtime, ScrollSpec, TextEdit,
    TextStyle, Tx, col, el, row, text, text_input,
};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn focused_path<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.core().kbd.focus.owned()
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let core = rt.core();
    let i = core
        .tree
        .nodes
        .iter()
        .position(|n| n.named(key))
        .unwrap_or_else(|| panic!("missing scroll viewport {key:?}"));
    let id = core.tree.nodes[i].id;
    core.scroll.scrolls.get(&id).map_or(0.0, |s| s.offset)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn ctrl(key: &'static str, role: &'static str) -> El {
    el().key(key).role(role).label(key).size(120.0, 28.0).focusable(true)
}

// ---------------------------------------------------------------------------
// Group 1: Settings-page Up/Down archetype across heterogeneous controls + clamp
// ---------------------------------------------------------------------------

#[test]
fn settings_page_up_down_steps_across_controls_and_clamps_at_ends() {
    struct Settings {
        name: TextEdit,
    }
    fn view(s: &Settings, _: &mut Cx<Settings>) -> El {
        col()
            .key("root")
            .size(360.0, 320.0)
            .child(ctrl("outside-before", "button"))
            .child(
                col()
                    .key("settings")
                    .size(320.0, 240.0)
                    .on_key_preview(|_: &mut Settings, ev, tx| match ev.key {
                        Key::Down => {
                            tx.focus_next_in("settings", true);
                            true
                        }
                        Key::Up => {
                            tx.focus_previous_in("settings", true);
                            true
                        }
                        _ => false,
                    })
                    .child(ctrl("sw", "switch"))
                    .child(ctrl("sl", "slider"))
                    .child(ctrl("cb", "combobox"))
                    .child(
                        row()
                            .key("seg")
                            .role("radiogroup")
                            .size(200.0, 28.0)
                            .focus_group()
                            .child(ctrl("opt-a", "radio"))
                            .child(ctrl("opt-b", "radio").focus_selected(true)),
                    )
                    .child(
                        text_input(&s.name, TextStyle::new(14.0, 400.0))
                            .key("name")
                            .size(160.0, 28.0)
                            .on_edit(|st: &mut Settings| &mut st.name),
                    ),
            )
            .child(ctrl("outside-after", "button"))
    }

    let mut rt = Runtime::new(
        Settings { name: TextEdit::new("") },
        view,
        (360.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Start on first control inside settings.
    rt.update(|_, tx| tx.focus("sw", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("sw"));

    // Clamp at start when stepping backward from first stop.
    send_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("sw"));

    // Step forward through switch -> slider -> combobox -> selected focus_group radio -> text_input.
    send_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("sl"));
    send_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("cb"));
    send_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-b"));
    send_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("name"));

    // Clamp at end without wrapping or escaping to outside-after.
    send_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("name"));

    // Step backward cleanly back to switch.
    send_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-b"));
    send_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("cb"));
    send_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("sl"));
    send_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("sw"));
}

// ---------------------------------------------------------------------------
// Group 2: Unfocused/outside entry + Cx::tab_into_view + same-frame scroll reveal
// ---------------------------------------------------------------------------

#[test]
fn outside_entry_and_same_frame_scroll_reveal_and_tab_into_view() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.tab_into_view();
        col()
            .key("root")
            .size(300.0, 260.0)
            .child(ctrl("outside", "button"))
            .child(
                col()
                    .key("vp")
                    .size(260.0, 120.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..10).map(|i| {
                        el().key(format!("row{i}"))
                            .role("button")
                            .label(format!("Row {i}"))
                            .w_full()
                            .h(40.0)
                            .focusable(true)
                    })),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Unfocused -> focus_next_in lands on first stop; focus_previous_in from unfocused lands on last
    // (or visible stop under tab_into_view). At scroll 0, row0..row2 are visible.
    rt.update(|_, tx| tx.focus_next_in("vp", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("row0"));

    // Stepping down past the visible viewport reveals the newly focused row in the SAME frame.
    for expected in ["row1", "row2", "row3", "row4"] {
        rt.update(|_, tx| tx.focus_next_in("vp", true));
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some(expected));
    }
    assert!(
        scroll_offset(&rt, "vp") >= 79.0,
        "stepping into off-screen row4 must reveal it in the same frame; got offset {}",
        scroll_offset(&rt, "vp")
    );

    // Scroll to row5..row7 in view, move focus outside, then enter with focus_next_in:
    // Cx::tab_into_view lands on the first stop in view (row5) rather than jumping back to row0.
    rt.update(|_, tx| tx.scroll_key_to("row5", 0.0));
    for _ in 0..3 {
        rt.frame(0.0);
    }
    rt.update(|_, tx| tx.focus("outside", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside"));

    rt.update(|_, tx| tx.focus_next_in("vp", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("row5"));

    // Move outside again and enter backward: tab_into_view lands on last stop in view (row7).
    rt.update(|_, tx| tx.focus("outside", true));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_previous_in("vp", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("row7"));
}

// ---------------------------------------------------------------------------
// Group 3: Nearest scope, portaled child, and burst Key::Down in one frame
// ---------------------------------------------------------------------------

#[test]
fn nearest_scope_portaled_child_and_burst_keys_in_one_frame() {
    const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut p1_trigger = ctrl("p1-trig", "button");
        p1_trigger = p1_trigger.portal(
            POPOVERS,
            col()
                .key("pop-box")
                .size(140.0, 40.0)
                .child(ctrl("pop-btn", "button")),
        );

        col()
            .key("root")
            .size(400.0, 300.0)
            .child(
                col()
                    .key("pane-a")
                    .size(180.0, 140.0)
                    .child(
                        col()
                            .key("panel")
                            .size(180.0, 120.0)
                            .on_key_preview(|_: &mut (), ev, tx| match ev.key {
                                Key::Down => {
                                    tx.focus_next_in("panel", true);
                                    true
                                }
                                _ => false,
                            })
                            .child(ctrl("a1", "button"))
                            .child(ctrl("a2", "button"))
                            .child(ctrl("a3", "button"))
                            .child(ctrl("a4", "button")),
                    ),
            )
            .child(
                col()
                    .key("pane-b")
                    .size(180.0, 140.0)
                    .child(
                        col()
                            .key("panel")
                            .size(180.0, 120.0)
                            .child(p1_trigger)
                            .child(ctrl("b2", "button")),
                    ),
            )
            .child(
                el().key("overlay-host")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .overlay_target(POPOVERS),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Focus portaled child owned by pane-b/panel -> focus_next_in("panel") resolves pane-b's
    // panel via portal owner and lands on pane-b's first stop ("p1-trig"), not pane-a's.
    rt.update(|_, tx| tx.focus("pop-btn", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("pop-btn"));

    rt.update(|_, tx| tx.focus_next_in("panel", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("p1-trig"));
    assert!(
        focused_path(&rt).as_deref().is_some_and(|p| p.contains("pane-b")),
        "nearest scope through portal owner must resolve pane-b/panel, got {:?}",
        focused_path(&rt)
    );

    rt.update(|_, tx| tx.focus_next_in("panel", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("b2"));

    // Burst three Key::Down events in a single frame inside pane-a/panel: must advance 3 stops
    // (a1 -> a2 -> a3 -> a4) cleanly in one frame.
    rt.update(|_, tx| tx.focus("a1", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("a1"));

    for _ in 0..3 {
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    }
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("a4"));
}

// ---------------------------------------------------------------------------
// Group 4: ring: true vs ring: false modality
// ---------------------------------------------------------------------------

#[test]
fn ring_flag_controls_focus_visible_modality() {
    #[derive(Default)]
    struct Log {
        seen: Vec<(&'static str, bool, bool)>,
    }
    fn view(_: &Log, _: &mut Cx<Log>) -> El {
        col()
            .key("scope")
            .size(240.0, 120.0)
            .child(
                ctrl("b1", "button")
                    .on_focus_change(|s: &mut Log, f, tx| s.seen.push(("b1", f, tx.focus_visible()))),
            )
            .child(
                ctrl("b2", "button")
                    .on_focus_change(|s: &mut Log, f, tx| s.seen.push(("b2", f, tx.focus_visible()))),
            )
            .child(
                ctrl("b3", "button")
                    .on_focus_change(|s: &mut Log, f, tx| s.seen.push(("b3", f, tx.focus_visible()))),
            )
    }

    let mut rt = Runtime::new(Log::default(), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("b1"));
    assert!(rt.core().kbd.focus.keyboard());
    assert_eq!(rt.state.seen.last(), Some(&("b1", true, true)));

    rt.update(|_, tx| tx.focus_next_in("scope", false));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("b2"));
    assert!(!rt.core().kbd.focus.keyboard());
    assert_eq!(rt.state.seen.last(), Some(&("b2", true, false)));

    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("b3"));
    assert!(rt.core().kbd.focus.keyboard());
    assert_eq!(rt.state.seen.last(), Some(&("b3", true, true)));
}

// ---------------------------------------------------------------------------
// Group 5: Edge cases (inert, disabled, tab_index(-1), modal, key_layer,
// inline Link clamp, preserve_host_focus no FocusExit, same-commit disable,
// size_of::<Tx>() <= 400)
// ---------------------------------------------------------------------------

#[test]
fn skips_inert_disabled_and_steps_from_negative_tab_index_and_same_commit_disable() {
    struct State {
        disable_mid: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("scope")
            .size(300.0, 260.0)
            .child(ctrl("first", "button"))
            .child(ctrl("off", "button").disabled(true))
            .child(col().key("inert-box").size(120.0, 30.0).inert().child(ctrl("hidden", "button")))
            .child(ctrl("mid-neg", "button").tab_index(-1))
            .child(ctrl("mid", "button").disabled(s.disable_mid))
            .child(ctrl("last", "button"))
    }

    let mut rt = Runtime::new(State { disable_mid: false }, view, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // From first -> skips disabled ("off"), inert ("hidden"), and tab_index(-1) ("mid-neg") -> lands on "mid".
    rt.update(|_, tx| tx.focus("first", true));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("mid"));

    // From tab_index(-1) anchor ("mid-neg"): next -> "mid", previous -> "first".
    rt.update(|_, tx| tx.focus("mid-neg", true));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("mid"));

    rt.update(|_, tx| tx.focus("mid-neg", true));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_previous_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));

    // Same-commit disable of focused control ("mid") + focus_next_in: must single-step to "last"
    // rather than letting focus_fallback move first and double-stepping.
    rt.update(|_, tx| tx.focus("mid", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("mid"));

    rt.update(|s, tx| {
        s.disable_mid = true;
        tx.focus_next_in("scope", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("last"));
}

#[test]
fn respects_modal_and_key_layer_and_inline_links_and_never_emits_focus_exit() {
    struct State {
        modal_open: bool,
        layer_open: bool,
    }
    fn style() -> TextStyle {
        TextStyle::new(14.0, 400.0).lh(20.0)
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .key("scope")
            .size(320.0, 260.0)
            .child(ctrl("before", "button"))
            .child(
                text("Go alpha or beta now")
                    .key("links")
                    .size(240.0, 28.0)
                    .font(style())
                    .color(Color::WHITE)
                    .focusable(true)
                    .link(Link::new(3..8, "alpha"))
                    .link(Link::new(12..16, "beta"))
                    .on_link(|_: &mut State, _, _| {}),
            )
            .child(ctrl("after", "button"));

        if s.layer_open {
            root = root.child(
                col()
                    .key("layer")
                    .size(200.0, 80.0)
                    .key_layer(|_: &mut State, _, _| false)
                    .child(ctrl("l1", "button"))
                    .child(ctrl("l2", "button")),
            );
        }
        if s.modal_open {
            root = root.child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .size(200.0, 80.0)
                    .modal(false, |_: &mut State| {})
                    .child(ctrl("m1", "button"))
                    .child(ctrl("m2", "button")),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { modal_open: false, layer_open: false },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_preserve_host_focus(true);
    rt.frame(0.0);

    // Inline links step link-by-link before advancing to "after", and clamp at "after" with no FocusExit.
    rt.update(|_, tx| tx.focus("before", true));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("links"));
    assert_eq!(rt.core().edit.link_focus(), Some(0));

    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("links"));
    assert_eq!(rt.core().edit.link_focus(), Some(1));

    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Clamp at last stop under preserve_host_focus(true): never blurs or emits FocusExit.
    rt.core_mut().take_tab_exit();
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
    assert_eq!(rt.core_mut().take_tab_exit(), None);

    // Active key_layer constrains focus_next_in when focus is inside the layer.
    rt.update(|s, tx| {
        s.layer_open = true;
        tx.focus("l1", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("l1"));
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("l2"));
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("l2"), "clamped inside key_layer");

    // Active modal traps focus_next_in within the modal.
    rt.update(|s, _| {
        s.layer_open = false;
        s.modal_open = true;
    });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("m1"));
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("m2"));
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("m2"), "clamped inside modal");

    // `Tx` size invariant stays <= 400 bytes (zero bytes added).
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "size_of::<Tx>() = {}, must stay <= 400",
        std::mem::size_of::<Tx>()
    );
}
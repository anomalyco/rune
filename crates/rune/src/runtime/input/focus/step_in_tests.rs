//! Unit tests for `Tx::focus_next_in` and `Tx::focus_previous_in` (`#7116`):
//! clamped scoped Tab-order stepping across heterogeneous controls, scrolled views,
//! nearest-scope & portal resolution, burst keys, ring modality, and edge cases.

use crate::{
    Color, Cx, El, Env, Key, KeyEvent, Link, Mods, OverlayTarget, Runtime, ScrollSpec, TextEdit,
    TextStyle, Tx, col, el, row, text, text_input,
};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.core()
        .focused_index()
        .and_then(|i| rt.core().tree.nodes[i].key.as_deref().map(str::to_owned))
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

// ---------------------------------------------------------------------------
// Regression tests for modal scope isolation, same-commit disablement in a
// key_layer, nested caret_row_stops clamping, virtual caret commits, and
// immediate TextEdit::focused view updates.
// ---------------------------------------------------------------------------

#[test]
fn background_scope_blocked_by_modal_does_not_step_inside_modal() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(360.0, 260.0)
            .child(
                col()
                    .key("bg-scope")
                    .size(200.0, 100.0)
                    .child(ctrl("bg1", "button"))
                    .child(ctrl("bg2", "button")),
            )
            .child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .size(220.0, 120.0)
                    .modal(false, |_: &mut ()| {})
                    .child(ctrl("m1", "button"))
                    .child(ctrl("m2", "button")),
            )
    }

    let mut rt = Runtime::new((), view, (360.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("m1"));

    // Requesting step inside a scope occluded behind the active modal must fail closed and
    // leave modal focus untouched (never advance m1 -> m2).
    rt.update(|_, tx| tx.focus_next_in("bg-scope", true));
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("m1"),
        "focus_next_in targeting a background scope behind a modal must not advance focus inside the modal"
    );

    rt.update(|_, tx| tx.focus_previous_in("bg-scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("m1"));
}

#[test]
fn disabling_last_control_in_key_layer_same_commit_does_not_escape_layer() {
    struct State {
        disable_only: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("scope")
            .size(320.0, 220.0)
            .child(ctrl("outer-before", "button"))
            .child(
                col()
                    .key("layer")
                    .size(200.0, 80.0)
                    .key_layer(|_: &mut State, _, _| false)
                    .child(ctrl("only-in-layer", "button").disabled(s.disable_only)),
            )
            .child(ctrl("outer-after", "button"))
    }

    let mut rt = Runtime::new(State { disable_only: false }, view, (320.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| tx.focus("only-in-layer", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("only-in-layer"));

    // Disable the sole focusable control inside the key_layer in the same commit as focus_next_in
    // on the enclosing scope: must remain trapped in the key_layer (no escape to outer-after).
    rt.update(|s, tx| {
        s.disable_only = true;
        tx.focus_next_in("scope", true);
    });
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt),
        None,
        "disabling the last control in a key_layer must not let focus_next_in escape to outer controls"
    );
}

#[test]
fn nested_caret_row_stops_host_clamps_strictly_inside_scope() {
    fn style() -> TextStyle {
        TextStyle::new(14.0, 400.0).lh(20.0)
    }
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer-doc")
            .size(340.0, 240.0)
            .focusable(true)
            .selection_group(true)
            .caret_browsing(true)
            .caret_row_stops(true)
            .child(
                row()
                    .key("outer-r0")
                    .size(320.0, 28.0)
                    .child(text("Outer header").key("outer-t0").font(style()).color(Color::WHITE).selectable(true))
                    .child(ctrl("outer-before", "button")),
            )
            .child(
                col()
                    .key("inner-scope")
                    .size(320.0, 120.0)
                    .child(
                        col()
                            .key("inner-doc")
                            .size(300.0, 96.0)
                            .focusable(true)
                            .selection_group(true)
                            .caret_browsing(true)
                            .caret_row_stops(true)
                            .child(
                                row()
                                    .key("in-r0")
                                    .size(300.0, 28.0)
                                    .child(text("Inner zero").key("in-t0").font(style()).color(Color::WHITE).selectable(true))
                                    .child(ctrl("in-b0", "button")),
                            )
                            .child(
                                row()
                                    .key("in-r1")
                                    .size(300.0, 28.0)
                                    .child(text("Inner one").key("in-t1").font(style()).color(Color::WHITE).selectable(true)),
                            ),
                    ),
            )
            .child(
                row()
                    .key("outer-r2")
                    .size(320.0, 28.0)
                    .child(text("Outer footer").key("outer-t2").font(style()).color(Color::WHITE).selectable(true))
                    .child(ctrl("outer-after", "button")),
            )
    }

    let mut rt = Runtime::new((), view, (340.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Enter inner-scope forward: inner-doc@in-t0 -> in-b0 -> inner-doc@in-t1 -> clamp!
    rt.update(|_, tx| tx.focus_next_in("inner-scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-doc"));

    rt.update(|_, tx| tx.focus_next_in("inner-scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("in-b0"));

    rt.update(|_, tx| tx.focus_next_in("inner-scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-doc"));

    // Stepping past inner-doc's final row must clamp inside inner-scope rather than escaping to outer-doc or outer-after.
    rt.update(|_, tx| tx.focus_next_in("inner-scope", true));
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("inner-doc"),
        "nested caret_row_stops host must clamp inside inner-scope instead of delegating to outer-doc"
    );

    // Stepping backward past inner-doc's first row must also clamp inside inner-scope.
    rt.update(|_, tx| tx.focus_previous_in("inner-scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("in-b0"));
    rt.update(|_, tx| tx.focus_previous_in("inner-scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-doc"));
    rt.update(|_, tx| tx.focus_previous_in("inner-scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-doc"));
}

#[test]
fn scoped_caret_traversal_preserves_mounted_virtual_row_layout() {
    fn style() -> TextStyle {
        TextStyle::new(14.0, 400.0).lh(20.0)
    }
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("vlist")
            .w_full()
            .growth(crate::GrowthSpec::default())
            .virtual_overscan(0.0, 0.0)
            .virtual_rows(
                30,
                20.0,
                |_: &(), i| format!("r{i}").into(),
                |_: &(), i| {
                    row().w_full().h(20.0).child(
                        text(format!("row {i:02}"))
                            .key(format!("t{i}"))
                            .font(style())
                            .color(Color::WHITE)
                            .selectable(true),
                    )
                },
            );
        col()
            .key("scope")
            .size(320.0, 140.0)
            .child(
                col()
                    .key("vp")
                    .size(300.0, 100.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("vdoc")
                            .w_full()
                            .focusable(true)
                            .selection_group(true)
                            .caret_browsing(true)
                            .caret_row_stops(true)
                            .child(list),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Step backward from unfocused into the scoped virtual caret host: enters last row (row 29),
    // which triggers synchronous commit_virtual_scroll inside sync_focus_step.
    rt.update(|_, tx| tx.focus_previous_in("scope", true));
    rt.frame(0.0);

    assert_eq!(focused_key(&rt).as_deref(), Some("vdoc"));
    let caret_key = {
        let core = rt.core();
        core.caret_browse_focus_in(&core.tree.nodes)
            .and_then(|(fi, _, _)| core.tree.nodes[fi].key.as_deref().map(str::to_owned))
    };
    assert_eq!(caret_key.as_deref(), Some("t29"), "backward entry must mount and land on final virtual row");
    assert_eq!(
        rt.core().commit.layout.live_count(),
        rt.core().tree.nodes.len(),
        "outer finalizer must not clobber the layout installed by the reentrant virtual scroll commit"
    );
}

#[test]
fn stepping_onto_text_input_without_focus_callback_updates_rendered_view_same_commit() {
    struct Form {
        field: TextEdit,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let status = if s.field.focused { "field-focused" } else { "field-idle" };
        col()
            .key("scope")
            .size(300.0, 160.0)
            .child(ctrl("start", "button"))
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(180.0, 28.0)
                    .on_edit(|f: &mut Form| &mut f.field),
            )
            .child(el().key(status).size(80.0, 20.0))
    }

    let mut rt = Runtime::new(
        Form { field: TextEdit::new("hello") },
        view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.update(|_, tx| tx.focus("start", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("start"));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("field-idle")));

    // Step onto `field` with no `on_focus_change` handler: the model's `TextEdit::focused` flips
    // true and the follow-up commit in the same frame renders `field-focused` immediately.
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert!(rt.state.field.focused);
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("field-focused")),
        "view reading TextEdit::focused must reflect focused state in the same frame without on_focus_change"
    );

    // Step back off `field`: `TextEdit::focused` flips false and renders `field-idle` immediately.
    rt.update(|_, tx| tx.focus_previous_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("start"));
    assert!(!rt.state.field.focused);
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("field-idle")),
        "view reading TextEdit::focused must reflect blurred state in the same frame without on_focus_change"
    );
}

#[test]
fn disabling_focused_control_in_scoped_modal_same_commit_stays_inside_modal() {
    struct State {
        disable_m1: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("scope")
            .size(360.0, 240.0)
            .child(ctrl("outside-before", "button"))
            .child(
                col()
                    .key("host")
                    .size(220.0, 140.0)
                    .child(ctrl("host-bg", "button"))
                    .child(
                        col()
                            .key("drawer")
                            .role("dialog")
                            .size(180.0, 100.0)
                            .modal(false, |_: &mut State| {})
                            .modal_scope("host")
                            .child(ctrl("m1", "button").disabled(s.disable_m1))
                            .child(ctrl("m2", "button")),
                    ),
            )
            .child(ctrl("outside-after", "button"))
    }

    let mut rt = Runtime::new(State { disable_m1: false }, view, (360.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("m1"));

    // Disabling m1 in the same commit as focus_next_in("scope") must stay trapped inside the
    // scoped modal and single-step to m2 (never escape to outside-before or outside-after).
    rt.update(|s, tx| {
        s.disable_m1 = true;
        tx.focus_next_in("scope", true);
    });
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("m2"),
        "same-commit disable inside a scoped modal must step to m2 inside that modal"
    );

    // Stepping forward at the end of the scoped modal must clamp on m2 (no escape outside).
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("m2"));

    // Nested scoped drawer inside a window modal: disabling its last focused control in the same
    // commit must stay trapped inside the drawer rather than escaping to a window-modal sibling.
    struct Nested {
        disable_drawer_btn: bool,
    }
    fn nested_view(s: &Nested, _: &mut Cx<Nested>) -> El {
        col().key("win-dlg").role("dialog").size(360.0, 220.0).modal(false, |_: &mut Nested| {})
            .child(ctrl("win-sibling", "button"))
            .child(
                col().key("drawer-host").size(220.0, 140.0)
                    .child(
                        col().key("nested-drawer").role("dialog").size(180.0, 100.0)
                            .modal(false, |_: &mut Nested| {})
                            .modal_scope("drawer-host")
                            .child(ctrl("d-only", "button").disabled(s.disable_drawer_btn)),
                    ),
            )
    }
    let mut nrt = Runtime::new(Nested { disable_drawer_btn: false }, nested_view, (360.0, 220.0), Env::new(true, 1.0));
    nrt.frame(0.0);
    assert_eq!(focused_key(&nrt).as_deref(), Some("d-only"));
    nrt.update(|s, tx| {
        s.disable_drawer_btn = true;
        tx.focus_next_in("win-dlg", true);
    });
    nrt.frame(0.0);
    assert_ne!(
        focused_key(&nrt).as_deref(),
        Some("win-sibling"),
        "disabling the last control in a nested scoped drawer must not escape to the enclosing window modal"
    );
}

#[test]
fn entering_caret_host_from_or_to_text_input_updates_rendered_view_same_commit() {
    struct Form {
        field: TextEdit,
    }
    fn style() -> TextStyle {
        TextStyle::new(14.0, 400.0).lh(20.0)
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let status = if s.field.focused { "field-focused" } else { "field-idle" };
        col()
            .key("scope")
            .size(320.0, 200.0)
            .child(
                text_input(&s.field, style())
                    .key("field")
                    .size(180.0, 28.0)
                    .on_edit(|f: &mut Form| &mut f.field),
            )
            .child(
                col()
                    .key("doc")
                    .size(280.0, 60.0)
                    .focusable(true)
                    .selection_group(true)
                    .caret_browsing(true)
                    .caret_row_stops(true)
                    .child(
                        row()
                            .key("r0")
                            .size(280.0, 28.0)
                            .child(text("Row zero").key("t0").font(style()).color(Color::WHITE).selectable(true)),
                    ),
            )
            .child(el().key(status).size(80.0, 20.0))
    }

    let mut rt = Runtime::new(
        Form { field: TextEdit::new("hi") },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("field-focused")));

    // Stepping from the text_input into the caret_row_stops host must blur `field.focused` and
    // re-render `field-idle` in the same frame even without any `on_focus_change` handler.
    rt.update(|_, tx| tx.focus_next_in("scope", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("doc"));
    assert!(!rt.state.field.focused);
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("field-idle")),
        "entering a caret host from a text_input must update TextEdit::focused views in the same frame"
    );
}
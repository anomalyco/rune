use super::*;
use crate::runtime::motion::props::{P_PRESS, P_PRESS_OX, P_PRESS_OY, P_PRESS_SCALE};
use crate::{App, AppSpec, Cx, Env, Key, KeyEvent, Keymap, Link, Mods, TextStyle, col, el, text};

#[derive(Default)]
struct SpaceReleaseApp {
    cx_default: bool,
    el_opt_in: bool,
    override_down: bool,
    disabled: bool,
    mounted: bool,
    pressed: Vec<&'static str>,
    pressing: Vec<bool>,
    escaped: usize,
    app_escaped: usize,
}

fn space_release_view(s: &SpaceReleaseApp, cx: &mut Cx<SpaceReleaseApp>) -> El {
    if s.cx_default {
        cx.press_on_space_release();
    }
    let mut root = col()
        .size(200.0, 120.0)
        .on_escape(|st: &mut SpaceReleaseApp, _| st.escaped += 1);
    if s.mounted {
        let mut a = el()
            .key("a")
            .role("button")
            .size(80.0, 30.0)
            .focusable(true)
            .disabled(s.disabled)
            .press(crate::color::Color { r: 1.0, g: 0.0, b: 0.0, a: 0.25 })
            .press_scale(0.9)
            .press_offset(2.0, 3.0)
            .on_pressing_change(|st: &mut SpaceReleaseApp, on, _| st.pressing.push(on))
            .on_press(|st: &mut SpaceReleaseApp| st.pressed.push("a"));
        if s.el_opt_in {
            a = a.press_on_space_release();
        }
        if s.override_down {
            a = a.space_activates_on_release(false);
        }
        root = root.child(a);
    }
    root.child(
        el().key("b")
            .role("button")
            .size(80.0, 30.0)
            .focusable(true)
            .on_press(|st: &mut SpaceReleaseApp| st.pressed.push("b")),
    )
}

fn key_ev(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn space_ev() -> KeyEvent {
    key_ev(Key::Text(" ".into()))
}

fn node_id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> rune_motion::NodeId {
    rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap().id
}

#[test]
fn default_space_down_activation_is_unchanged_and_preserves_el_node_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    assert_eq!(std::mem::size_of::<Node>(), 136, "Node must remain strictly 136 bytes");
    assert!(el().cold.focus.is_empty(), "bare El must keep Cold<FocusSpec> empty");

    let mut rt = Runtime::new(
        SpaceReleaseApp { mounted: true, ..Default::default() },
        space_release_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);

    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["a"], "default Space fires on key-down");
    assert!(rt.state.pressing.is_empty() && !rt.wants_key_up());

    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["a"], "Space key-up must not double-fire default Space-down");
}

#[test]
fn press_on_space_release_holds_press_tracks_ignores_repeats_and_fires_once_on_up() {
    let mut rt = Runtime::new(
        SpaceReleaseApp { el_opt_in: true, mounted: true, ..Default::default() },
        space_release_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);
    let id = node_id_of(&rt, "a");
    assert!(!rt.wants_key_up());

    rt.key(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty(), "Space down must not fire on_press when opted in");
    assert_eq!(rt.state.pressing, [true]);
    assert!(rt.wants_key_up());
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(1.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(0.9));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OX), Some(2.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OY), Some(3.0));

    // Key repeats while held must not activate or re-fire on_pressing_change(true).
    rt.repeat_key(space_ev());
    rt.frame(0.0);
    rt.repeat_key(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty() && rt.state.pressing == [true]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(1.0));

    // Space key-up releases press tracks, delivers on_pressing_change(false), and fires once.
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["a"]);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(1.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OX), Some(0.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OY), Some(0.0));
    assert!(!rt.wants_key_up());

    // Duplicate Space key-up after disarm does nothing.
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["a"]);
    assert_eq!(rt.state.pressing, [true, false]);
}

#[test]
fn cx_press_on_space_release_default_and_per_element_false_override() {
    let mut rt = Runtime::new(
        SpaceReleaseApp { cx_default: true, override_down: true, mounted: true, ..Default::default() },
        space_release_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Button "b" inherits Cx::press_on_space_release().
    rt.update(|_, tx| tx.focus("b", true));
    rt.frame(0.0);
    rt.key(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty() && rt.wants_key_up());
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["b"]);
    assert!(!rt.wants_key_up());

    // Button "a" overrides back to Space-down via space_activates_on_release(false).
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["b", "a"]);
    assert!(rt.state.pressing.is_empty() && !rt.wants_key_up());
}

#[test]
fn armed_space_cancels_without_firing_on_escape_focus_disable_unmount_and_window_blur() {
    let make = || {
        let mut rt = Runtime::new(
            SpaceReleaseApp { el_opt_in: true, mounted: true, ..Default::default() },
            space_release_view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.on_key = Some(|s, ev, _| {
            if ev.key == Key::Escape { s.app_escaped += 1; true } else { false }
        });
        rt.window_focus(true);
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("a", true));
        rt.frame(0.0);
        rt.key(space_ev());
        rt.frame(0.0);
        assert!(rt.state.pressing == [true] && rt.wants_key_up());
        rt
    };

    // 1. Escape cancels armed Space, releases press tracks, and consumes Escape.
    let mut rt = make();
    let id = node_id_of(&rt, "a");
    rt.key(key_ev(Key::Escape));
    rt.frame(0.0);
    assert!(rt.core_mut().kbd.take_key_consumed(), "Escape must be consumed while Space is armed");
    assert_eq!((rt.state.escaped, rt.state.app_escaped), (0, 0));
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 2. Focus change cancels armed Space without firing on_press.
    let mut rt = make();
    let id = node_id_of(&rt, "a");
    rt.key(key_ev(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 3. Disabling the control cancels armed Space without firing on_press.
    let mut rt = make();
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 4. Unmounting the control cancels armed Space without firing on_press.
    let mut rt = make();
    rt.update(|s, _| s.mounted = false);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 5. Window blur (`window_focus(false)`) cancels armed Space without firing on_press.
    let mut rt = make();
    let id = node_id_of(&rt, "a");
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());
}

#[test]
fn escape_cancels_armed_space_before_capture_preview_keymap_and_element_handlers() {
    #[derive(Default)]
    struct EscGuard {
        pressed: usize,
        pressing: Vec<bool>,
        capture_esc: usize,
        preview_esc: usize,
        keymap_esc: usize,
        element_esc: usize,
    }

    fn view(_: &EscGuard, _: &mut Cx<EscGuard>) -> El {
        col()
            .size(200.0, 100.0)
            .key_context("Dialog")
            .on_action_id("dialog.cancel", |s: &mut EscGuard, _| {
                s.keymap_esc += 1;
                true
            })
            .on_key_preview(|s: &mut EscGuard, ev, _| {
                if ev.key == Key::Escape { s.preview_esc += 1; return true; }
                false
            })
            .child(
                el().key("btn")
                    .role("button")
                    .size(80.0, 30.0)
                    .focusable(true)
                    .press(crate::color::Color { r: 1.0, g: 0.0, b: 0.0, a: 0.25 })
                    .press_on_space_release()
                    .on_pressing_change(|s: &mut EscGuard, on, _| s.pressing.push(on))
                    .on_press(|s: &mut EscGuard| s.pressed += 1)
                    .on_key(|s: &mut EscGuard, ev, _| {
                        if ev.key == Key::Escape { s.element_esc += 1; return true; }
                        false
                    }),
            )
    }

    fn capture_esc(s: &mut EscGuard, ev: &KeyEvent, _: &mut Tx) -> bool {
        if ev.key == Key::Escape {
            s.capture_esc += 1;
            return true;
        }
        false
    }

    // 1. With App::on_key_capture + on_key_preview + Keymap + El::on_key all consuming Escape,
    // Escape while Space is armed cancels ArmedSpace first and is consumed.
    let spec = AppSpec::new("EscGuard", (200.0, 100.0), EscGuard::default, view);
    let mut rt = App::new(spec)
        .on_key_capture(capture_esc)
        .headless_runtime((200.0, 100.0), Env::new(true, 1.0))
        .with_keymap(Keymap::new().bind_when("Escape", "Dialog", "dialog.cancel"));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("btn", true));
    rt.frame(0.0);
    let id = node_id_of(&rt, "btn");

    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(1.0));

    rt.key(key_ev(Key::Escape));
    rt.frame(0.0);
    assert!(rt.core_mut().kbd.take_key_consumed());
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert!(!rt.wants_key_up());
    assert_eq!((rt.state.capture_esc, rt.state.preview_esc, rt.state.keymap_esc, rt.state.element_esc), (0, 0, 0, 0));

    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 0, "Space-up after Escape cancel must not fire on_press");

    // Once Space is idle, Escape reaches capture normally.
    rt.key(key_ev(Key::Escape));
    rt.frame(0.0);
    assert_eq!(rt.state.capture_esc, 1);

    // 2. Without capture: Escape while Space is armed still cancels before preview/keymap/element.
    let mut rt2 = Runtime::new(EscGuard::default(), view, (200.0, 100.0), Env::new(true, 1.0))
        .with_keymap(Keymap::new().bind_when("Escape", "Dialog", "dialog.cancel"));
    rt2.frame(0.0);
    rt2.update(|_, tx| tx.focus("btn", true));
    rt2.frame(0.0);
    rt2.key(space_ev());
    rt2.frame(0.0);
    rt2.key(key_ev(Key::Escape));
    rt2.frame(0.0);
    assert_eq!(rt2.state.pressing, [true, false]);
    assert_eq!((rt2.state.preview_esc, rt2.state.keymap_esc, rt2.state.element_esc), (0, 0, 0));
    rt2.key_up(space_ev());
    rt2.frame(0.0);
    assert_eq!(rt2.state.pressed, 0);
}

#[test]
fn armed_space_on_inline_link_cancels_when_tab_moves_to_next_link() {
    #[derive(Default)]
    struct LinkApp {
        opened: Vec<String>,
        pressing: Vec<bool>,
    }

    fn view(_: &LinkApp, _: &mut Cx<LinkApp>) -> El {
        col().size(360.0, 100.0).child(
            text("Open alpha and beta here.")
                .key("para")
                .selectable(true)
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .w(340.0)
                .link(Link::new(5..10, "https://example.com/a"))
                .link(Link::new(15..19, "https://example.com/b"))
                .press_on_space_release()
                .on_pressing_change(|s: &mut LinkApp, on, _| s.pressing.push(on))
                .on_link(|s: &mut LinkApp, url, _| s.opened.push(url.to_owned())),
        )
    }

    let mut rt = Runtime::new(LinkApp::default(), view, (360.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.key(key_ev(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.core().edit.link_focus(), Some(0));

    // Space down -> Space up on link A activates link A once on release.
    rt.key(space_ev());
    rt.frame(0.0);
    assert!(rt.state.opened.is_empty(), "Space down must not activate link A yet");
    assert_eq!(rt.state.pressing, [true]);
    assert!(rt.wants_key_up());
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.opened, ["https://example.com/a"]);
    assert_eq!(rt.state.pressing, [true, false]);

    // Space down on link A -> Tab to link B -> Space up must cancel and NEVER activate link B.
    rt.state.opened.clear();
    rt.state.pressing.clear();
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    assert!(rt.wants_key_up());

    rt.key(key_ev(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.core().edit.link_focus(), Some(1), "Tab moved inline link focus to link B");
    assert_eq!(rt.state.pressing, [true, false], "moving link focus must disarm ArmedSpace");
    assert!(!rt.wants_key_up());

    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.opened.is_empty(), "Space-up after Tab to link B must NOT activate link B");
}

#[test]
fn live_only_on_pressing_change_does_not_suppress_on_press_view_rebuild() {
    let mut probe = Tx::default();
    probe.live_only();
    probe.local_only();
    let saved = crate::el::take_chain_flags(&mut probe);
    assert_eq!(saved, (true, true));
    assert!(!probe.live_only && !probe.local_only, "take_chain_flags must clear both flags");
    crate::el::merge_chain_flags(&mut probe, saved);
    assert!(!probe.live_only && !probe.local_only, "non-local follow-up must clear both flags");

    #[derive(Default)]
    struct LivePressApp {
        count: usize,
        pressing: Vec<bool>,
        leaked_flags: bool,
    }

    fn view(s: &LivePressApp, _: &mut Cx<LivePressApp>) -> El {
        let w = 80.0 + (s.count as f32) * 20.0;
        col().size(240.0, 100.0).child(
            el().key("btn")
                .role("button")
                .size(w, 30.0)
                .focusable(true)
                .press_on_space_release()
                .on_pressing_change(|st: &mut LivePressApp, on, tx| {
                    st.pressing.push(on);
                    tx.live_only();
                    tx.local_only();
                })
                .on_press(|st: &mut LivePressApp, tx: &mut Tx| {
                    st.leaked_flags |= tx.live_only || tx.local_only;
                    st.count += 1;
                }),
        )
    }

    let mut rt = Runtime::new(LivePressApp::default(), view, (240.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("btn", true));
    rt.frame(0.0);

    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    assert_eq!(rt.state.count, 0);

    let commits_before = rt.stats.commits;
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.state.count, 1);
    assert!(!rt.state.leaked_flags, "on_pressing_change live_only/local_only must not leak into on_press");
    assert!(
        rt.stats.commits > commits_before,
        "passive on_pressing_change(false) calling tx.live_only() must not suppress on_press view rebuild"
    );
    let rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("btn")).unwrap().rect;
    assert!((rect[2] - 100.0).abs() < 0.01, "rebuilt view must reflect updated width (got {})", rect[2]);
}
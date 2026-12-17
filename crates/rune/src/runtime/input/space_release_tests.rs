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
    assert_eq!(saved, (true, true, false));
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
    for _ in 0..120 { if !rt.frame(1.0 / 60.0) { break; } }
    let rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("btn")).unwrap().rect;
    assert!((rect[2] - 100.0).abs() < 0.01, "rebuilt view must reflect updated width (got {})", rect[2]);
}
#[test]
fn physical_space_up_without_logical_key_at_rest_disarms_and_resets_press_tracks() {
    #[derive(Default)]
    struct VisualOnlyApp {
        pressed: usize,
    }

    fn view(_: &VisualOnlyApp, _: &mut Cx<VisualOnlyApp>) -> El {
        col().size(200.0, 100.0).child(
            el().key("btn")
                .role("button")
                .size(80.0, 30.0)
                .focusable(true)
                .press(crate::color::Color { r: 1.0, g: 0.0, b: 0.0, a: 0.25 })
                .press_scale(0.9)
                .press_offset(2.0, 3.0)
                .press_on_space_release()
                .on_press(|st: &mut VisualOnlyApp| st.pressed += 1),
        )
    }

    let mut rt = Runtime::new(VisualOnlyApp::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("btn", true));
    rt.frame(0.0);
    let id = node_id_of(&rt, "btn");

    rt.key(space_ev());
    rt.frame(0.0);
    assert!(rt.wants_key_up());
    assert_eq!(rt.state.pressed, 0);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(1.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(0.9));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OX), Some(2.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OY), Some(3.0));
    assert!(!rt.core().commit.dirty, "runtime must be at rest before physical key-up");
    let skips_before = rt.core().frame.live_only_skips;

    let release = crate::PhysicalInput::Key {
        key: crate::PhysicalKeyCode::Space,
        mods: Mods::default(),
        pressed: false,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    };
    let needs_frame = rt.physical_then(release, None, None, None);
    assert!(
        needs_frame,
        "at-rest physical Space key-up without on_pressing_change must request a frame"
    );
    assert!(rt.core().commit.dirty, "disarming armed_space must dirty the local frame");
    assert!(!rt.core().kbd.armed_space.is_held(), "armed_space must transition to Idle");
    assert_eq!(
        rt.core().frame.live_only_skips,
        skips_before,
        "local disarm commit must not bump live_only_skips"
    );

    rt.frame(1.0 / 60.0);
    assert!(!rt.wants_key_up(), "wants_key_up must clear once the disarm commit runs");
    assert_eq!(rt.state.pressed, 0, "physical key-up without logical key must disarm without firing on_press");
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(1.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OX), Some(0.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OY), Some(0.0));
}

#[test]
fn overlapping_space_and_primary_pointer_sequences_keep_pressing_balanced_and_fire_once() {
    let make = || {
        let mut rt = Runtime::new(
            SpaceReleaseApp { el_opt_in: true, mounted: true, ..Default::default() },
            space_release_view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("a", true));
        rt.frame(0.0);
        rt
    };

    // 1. Space down -> pointer down on same control -> Space up -> pointer up.
    let mut rt = make();
    let id = node_id_of(&rt, "a");
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    rt.pointer_down(40.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true], "pointer adoption must not duplicate pressing(true)");
    assert!(!rt.wants_key_up(), "pointer adoption must disarm armed_space");
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(1.0));
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty() && rt.state.pressing == [true]);
    rt.pointer_up(40.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.state.pressed, ["a"]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));

    // 2. Space down -> pointer down on same control -> pointer up -> Space up.
    let mut rt = make();
    rt.key(space_ev());
    rt.frame(0.0);
    rt.pointer_down(40.0, 15.0);
    rt.frame(0.0);
    rt.pointer_up(40.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.state.pressed, ["a"]);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.state.pressed, ["a"], "Space up after adopted pointer release must not double-fire");

    // 3. Pointer down -> Space down -> pointer up -> Space up.
    let mut rt = make();
    rt.pointer_down(40.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true], "Space down while pointer held must not duplicate pressing(true)");
    assert!(!rt.wants_key_up(), "Space down while pointer held must not arm armed_space");
    rt.pointer_up(40.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.state.pressed, ["a"]);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.state.pressed, ["a"]);

    // 4. Pointer down -> Space down -> Space up -> pointer up.
    let mut rt = make();
    rt.pointer_down(40.0, 15.0);
    rt.frame(0.0);
    rt.key(space_ev());
    rt.frame(0.0);
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty() && rt.state.pressing == [true]);
    rt.pointer_up(40.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.state.pressed, ["a"]);

    // 5. Space down -> touch down on same control -> Space up -> touch up.
    let mut rt = make();
    rt.key(space_ev());
    rt.frame(0.0);
    rt.touch(1, crate::TouchPhase::Started, 40.0, 15.0, 0.01);
    rt.frame(0.02);
    assert_eq!(rt.state.pressing, [true]);
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.03);
    assert!(rt.state.pressed.is_empty() && rt.state.pressing == [true]);
    rt.touch(1, crate::TouchPhase::Ended, 40.0, 15.0, 0.04);
    rt.frame(0.05);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.state.pressed, ["a"]);
}

#[test]
fn pointer_down_elsewhere_disarms_armed_space_across_pointer_paths() {
    #[derive(Default)]
    struct OverlapApp {
        pressing_a: Vec<bool>,
        pressing_b: Vec<bool>,
        pressed: Vec<&'static str>,
    }

    fn view(_: &OverlapApp, _: &mut Cx<OverlapApp>) -> El {
        col()
            .size(200.0, 180.0)
            .child(
                el().key("a")
                    .role("button")
                    .size(80.0, 30.0)
                    .focusable(true)
                    .press(crate::color::Color { r: 1.0, g: 0.0, b: 0.0, a: 0.25 })
                    .press_on_space_release()
                    .on_pressing_change(|s: &mut OverlapApp, on, _| s.pressing_a.push(on))
                    .on_press(|s: &mut OverlapApp| s.pressed.push("a")),
            )
            .child(
                el().key("b")
                    .role("button")
                    .size(80.0, 30.0)
                    .preserve_focus_on_press(true)
                    .on_pressing_change(|s: &mut OverlapApp, on, _| s.pressing_b.push(on))
                    .on_press(|s: &mut OverlapApp| s.pressed.push("b")),
            )
            .child(el().key("drag").size(80.0, 30.0).window_drag())
            .child(
                el().key("mod-btn")
                    .size(80.0, 30.0)
                    .on_press_with(Mods::ALT, |s: &mut OverlapApp| s.pressed.push("mod")),
            )
            .child(
                el().key("aria")
                    .role("button")
                    .size(80.0, 30.0)
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .on_press(|s: &mut OverlapApp| s.pressed.push("aria")),
            )
    }

    let make_armed = || {
        let mut rt = Runtime::new(OverlapApp::default(), view, (200.0, 180.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("a", true));
        rt.frame(0.0);
        rt.key(space_ev());
        rt.frame(0.0);
        assert_eq!(rt.state.pressing_a, [true]);
        assert!(rt.wants_key_up());
        rt
    };

    // 1. Primary press on another button (`preserve_focus_on_press` keeps focus on "a")
    //    must still disarm "a" before delivering "b"'s pressing(true).
    let mut rt = make_armed();
    rt.pointer_down(40.0, 45.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing_a, [true, false]);
    assert_eq!(rt.state.pressing_b, [true]);
    assert!(!rt.wants_key_up());
    rt.pointer_up(40.0, 45.0);
    rt.frame(0.0);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing_a, [true, false]);
    assert_eq!(rt.state.pressing_b, [true, false]);
    assert_eq!(rt.state.pressed, ["b"]);

    // 2. Empty-space primary press disarms armed Space.
    let mut rt = make_armed();
    let id_a = node_id_of(&rt, "a");
    rt.pointer_down(150.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing_a, [true, false]);
    assert_eq!(rt.scene.store().target(id_a, P_PRESS), Some(0.0));
    rt.pointer_up(150.0, 15.0);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 3. Bare window-drag region press disarms armed Space.
    let mut rt = make_armed();
    rt.pointer_down(40.0, 75.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing_a, [true, false]);
    rt.pointer_up(40.0, 75.0);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 4. Modified press (Alt+click) disarms armed Space.
    let mut rt = make_armed();
    rt.physical_input(crate::PhysicalInput::Modifiers(Mods::ALT));
    rt.pointer_down(40.0, 105.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing_a, [true, false]);
    rt.pointer_up(40.0, 105.0);
    rt.physical_input(crate::PhysicalInput::Modifiers(Mods::NONE));
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["mod"]);

    // 5. Aria-disabled pressable button disarms armed Space.
    let mut rt = make_armed();
    rt.pointer_down(40.0, 135.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing_a, [true, false]);
    rt.pointer_up(40.0, 135.0);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["aria"]);

    // 6. Middle-button and secondary-button presses disarm armed Space.
    let mut rt = make_armed();
    rt.button_down(150.0, 15.0, crate::PointerButton::Middle);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing_a, [true, false]);
    rt.button_up(150.0, 15.0, crate::PointerButton::Middle);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    let mut rt = make_armed();
    rt.secondary_down(150.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing_a, [true, false]);
    rt.secondary_up(150.0, 15.0);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());
}
#[test]
fn same_frame_space_down_and_pointer_click_never_double_activates() {
    let make = || {
        let mut rt = Runtime::new(
            SpaceReleaseApp { el_opt_in: true, mounted: true, ..Default::default() },
            space_release_view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("a", true));
        rt.frame(0.0);
        rt
    };

    // 1. Space down + full mouse click before frame() -> Space up must not double-activate.
    let mut rt = make();
    rt.key(space_ev());
    rt.pointer_down(40.0, 15.0);
    rt.pointer_up(40.0, 15.0);
    rt.frame(0.0);
    assert!(rt.state.pressing == [true, false] && rt.state.pressed == ["a"] && !rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressing == [true, false] && rt.state.pressed == ["a"]);

    // 2. Pointer down + Space down while held + pointer up before frame() -> Space must not arm.
    let mut rt = make();
    rt.pointer_down(40.0, 15.0);
    rt.key(space_ev());
    rt.pointer_up(40.0, 15.0);
    rt.frame(0.0);
    assert!(rt.state.pressing == [true, false] && rt.state.pressed == ["a"] && !rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressing == [true, false] && rt.state.pressed == ["a"]);

    // 3. Space down + full touch tap before frame() -> Space up must not double-activate.
    let mut rt = make();
    rt.key(space_ev());
    rt.touch(1, crate::TouchPhase::Started, 40.0, 15.0, 0.01);
    rt.touch(1, crate::TouchPhase::Ended, 40.0, 15.0, 0.02);
    rt.frame(0.03);
    assert!(rt.state.pressing == [true, false] && rt.state.pressed == ["a"] && !rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.04);
    assert!(rt.state.pressing == [true, false] && rt.state.pressed == ["a"]);

    // 4. Completed Space-down -> Space-up followed by an independent click (or held pointer-down) keeps both.
    let mut rt = make();
    rt.key(space_ev()); rt.key_up(space_ev());
    rt.pointer_down(40.0, 15.0); rt.pointer_up(40.0, 15.0); rt.frame(0.0);
    assert!(rt.state.pressing == [true, false, true, false] && rt.state.pressed == ["a", "a"] && !rt.wants_key_up());

    let mut rt = make();
    rt.key(space_ev()); rt.key_up(space_ev()); rt.pointer_down(40.0, 15.0); rt.frame(0.0);
    assert!(rt.state.pressing == [true, false, true] && rt.state.pressed == ["a"]);
    rt.pointer_up(40.0, 15.0); rt.frame(0.0);
    assert!(rt.state.pressing == [true, false, true, false] && rt.state.pressed == ["a", "a"]);
}

#[test]
fn touch_gesture_arena_and_active_touch_disarm_and_block_arm_space() {
    #[derive(Default)]
    struct TouchOverlap { pressing: Vec<bool>, pressed: usize, arena_hits: usize, accept_touch: bool }

    fn view(_: &TouchOverlap, _: &mut Cx<TouchOverlap>) -> El {
        col().size(200.0, 100.0)
            .child(
                el().key("a").role("button").size(80.0, 30.0).focusable(true).press_on_space_release()
                    .on_touch(|s: &mut TouchOverlap, _, _| s.accept_touch)
                    .on_pressing_change(|s: &mut TouchOverlap, on, _| s.pressing.push(on))
                    .on_press(|s: &mut TouchOverlap| s.pressed += 1),
            )
            .child(
                el().key("arena").size(80.0, 30.0).on_gesture_arena(
                    |a| { a.add(crate::runtime::input::arena::TapRecognizer::new()); },
                    |s: &mut TouchOverlap, _, _| s.arena_hits += 1,
                ),
            )
    }

    let mut rt = Runtime::new(TouchOverlap::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);

    // 1. Arena-consumed touch disarms armed Space and blocks re-arming while held.
    rt.key(space_ev()); rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    rt.touch(1, crate::TouchPhase::Started, 40.0, 45.0, 0.01); rt.frame(0.02);
    assert!(rt.state.pressing == [true, false] && !rt.wants_key_up());
    rt.key(space_ev()); rt.frame(0.03);
    assert!(rt.state.pressing == [true, false] && !rt.wants_key_up());
    rt.touch(1, crate::TouchPhase::Ended, 40.0, 45.0, 0.04); rt.key_up(space_ev()); rt.frame(0.05);
    assert_eq!(rt.state.pressed, 0);

    // 2. Active plain touch finger (even on empty space) blocks arm_space.
    rt.touch(2, crate::TouchPhase::Started, 150.0, 15.0, 0.10); rt.frame(0.11);
    rt.key(space_ev()); rt.frame(0.12);
    assert!(!rt.wants_key_up() && rt.state.pressing == [true, false]);
    rt.touch(2, crate::TouchPhase::Ended, 150.0, 15.0, 0.13); rt.key_up(space_ev()); rt.frame(0.14);
    assert_eq!(rt.state.pressed, 0);

    // 3. Declined raw on_touch on same button preserves armed Space for press_down adoption (no duplicate true/false).
    rt.state.pressing.clear();
    rt.update(|_, tx| tx.focus("a", true)); rt.frame(0.15);
    rt.key(space_ev()); rt.frame(0.16);
    assert_eq!(rt.state.pressing, [true]);
    rt.touch(3, crate::TouchPhase::Started, 40.0, 15.0, 0.20); rt.frame(0.21);
    assert!(rt.state.pressing == [true] && !rt.wants_key_up());
    rt.key_up(space_ev()); rt.frame(0.22);
    assert!(rt.state.pressing == [true] && rt.state.pressed == 0);
    rt.touch(3, crate::TouchPhase::Ended, 40.0, 15.0, 0.23); rt.frame(0.24);
    assert!(rt.state.pressing == [true, false] && rt.state.pressed == 1);

    // 4. Accepted raw on_touch disarms armed Space cleanly without firing on_press on Space-up.
    rt.state.pressing.clear();
    rt.update(|s, tx| { s.accept_touch = true; tx.focus("a", true); }); rt.frame(0.25);
    rt.key(space_ev()); rt.frame(0.26);
    assert_eq!(rt.state.pressing, [true]);
    rt.touch(4, crate::TouchPhase::Started, 40.0, 15.0, 0.27); rt.frame(0.28);
    assert!(rt.state.pressing == [true, false] && !rt.wants_key_up());
    rt.touch(4, crate::TouchPhase::Ended, 40.0, 15.0, 0.29); rt.key_up(space_ev()); rt.frame(0.30);
    assert_eq!(rt.state.pressed, 1);
}

#[test]
fn pointer_press_disarms_space_before_new_target_drag_and_press_on_down() {
    #[derive(Default)]
    struct OrderApp { log: Vec<&'static str> }

    fn view(_: &OrderApp, _: &mut Cx<OrderApp>) -> El {
        col().size(200.0, 100.0)
            .child(
                el().key("a").role("button").size(80.0, 30.0).focusable(true).press_on_space_release()
                    .on_pressing_change(|s: &mut OrderApp, on, _| s.log.push(if on { "a:on" } else { "a:off" })),
            )
            .child(
                el().key("b").role("button").size(80.0, 30.0).preserve_focus_on_press(true).press_on_down()
                    .on_pressing_change(|s: &mut OrderApp, on, _| s.log.push(if on { "b:on" } else { "b:off" }))
                    .on_drag(|s: &mut OrderApp, d: &mut crate::Drag, _| { if d.phase == crate::Phase::Down { s.log.push("b:drag"); } })
                    .on_press(|s: &mut OrderApp| s.log.push("b:press")),
            )
    }

    let mut rt = Runtime::new(OrderApp::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["a:on"]);

    rt.pointer_down(40.0, 45.0);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["a:on", "a:off", "b:on", "b:drag", "b:press"]);
    rt.pointer_up(40.0, 45.0);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["a:on", "a:off", "b:on", "b:drag", "b:press", "b:off"]);
}

#[test]
fn mid_hold_pressing_change_toggle_never_emits_unmatched_transition() {
    #[derive(Default)]
    struct ToggleApp { with_cb: bool, pressing: Vec<bool> }

    fn view(s: &ToggleApp, _: &mut Cx<ToggleApp>) -> El {
        let mut btn = el().key("a").role("button").size(80.0, 30.0).focusable(true)
            .press_on_space_release().on_press(|_: &mut ToggleApp| {});
        if s.with_cb { btn = btn.on_pressing_change(|st: &mut ToggleApp, on, _| st.pressing.push(on)); }
        col().size(200.0, 60.0).child(btn)
    }

    // 1. Adding on_pressing_change mid-hold emits no unmatched false on cancel and no skipped true on pointer press.
    let mut rt = Runtime::new(ToggleApp::default(), view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);
    rt.key(space_ev());
    rt.frame(0.0);
    rt.update(|s, _| s.with_cb = true);
    rt.frame(0.0);
    rt.key(key_ev(Key::Escape));
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressing.is_empty());

    rt.update(|s, _| s.with_cb = false);
    rt.frame(0.0);
    rt.key(space_ev());
    rt.frame(0.0);
    rt.update(|s, _| s.with_cb = true);
    rt.frame(0.0);
    rt.pointer_down(40.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    rt.pointer_up(40.0, 15.0);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);

    // 2. Removing on_pressing_change mid-hold still delivers paired false via captured fallback.
    rt.state.pressing.clear();
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    rt.update(|s, _| s.with_cb = false);
    rt.frame(0.0);
    rt.pointer_down(150.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    rt.pointer_up(150.0, 15.0);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
}
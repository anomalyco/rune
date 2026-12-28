use std::time::Duration;

use crate::{
    Cx, Drag, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, PointerEvent,
    PointerKind, Runtime, col, el,
};

#[derive(Default)]
struct KeyHoldState {
    presses: Vec<&'static str>,
    pressing: Vec<bool>,
    long_presses: Vec<(PointerEvent, Option<PointerEvent>, bool)>,
    other_keys: Vec<Key>,
    escaped: usize,
    delay: Option<Duration>,
    disabled: bool,
    unmounted: bool,
    drop_long_press: bool,
    space_release: bool,
    touch_only: bool,
    no_on_press: bool,
}

fn key_hold_view(s: &KeyHoldState, cx: &mut Cx<KeyHoldState>) -> El {
    cx.press_on_return();
    let mut root = col()
        .size(300.0, 200.0)
        .on_escape(|st: &mut KeyHoldState, _| st.escaped += 1)
        .on_key(|st: &mut KeyHoldState, ev, _| {
            if matches!(&ev.key, Key::Text(t) if t == "a") {
                st.other_keys.push(ev.key.clone());
                true
            } else {
                false
            }
        });
    if !s.unmounted {
        let mut card = el()
            .key("card")
            .role("button")
            .absolute(20.0, 30.0)
            .size(100.0, 80.0)
            .focusable(true)
            .disabled(s.disabled)
            .on_pressing_change(|st: &mut KeyHoldState, on, _| st.pressing.push(on));
        if !s.no_on_press {
            card = card.on_press(|st: &mut KeyHoldState| st.presses.push("card"));
        }
        if !s.drop_long_press {
            card = card.on_long_press(|st: &mut KeyHoldState, ev, tx| {
                st.long_presses.push((ev, tx.press_point(), tx.by_keys()));
            });
        }
        if let Some(d) = s.delay {
            card = card.long_press_delay(d);
        }
        if s.space_release {
            card = card.press_on_space_release();
        }
        if s.touch_only {
            card = card.long_press_pointer_kinds([PointerKind::Touch]);
        }
        root = root.child(card);
    }
    root.child(
        el().key("plain")
            .role("button")
            .absolute(140.0, 30.0)
            .size(60.0, 40.0)
            .focusable(true)
            .on_press(|st: &mut KeyHoldState| st.presses.push("plain")),
    )
    .child(
        el().key("drag-only")
            .role("button")
            .absolute(210.0, 30.0)
            .size(60.0, 40.0)
            .focusable(true)
            .on_press(|st: &mut KeyHoldState| st.presses.push("drag-only"))
            .on_long_press_drag(|_: &mut KeyHoldState, _: &mut Drag, _| {}),
    )
}

fn enter_ev() -> KeyEvent {
    KeyEvent { key: Key::Enter, mods: Mods::default() }
}

fn space_ev() -> KeyEvent {
    KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() }
}

fn setup(state: KeyHoldState, focus: &str) -> Runtime<KeyHoldState> {
    let mut rt = Runtime::new(state, key_hold_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let key = focus.to_owned();
    rt.update(move |_, tx| tx.focus(key.as_str(), true));
    rt.frame(0.0);
    rt
}

#[test]
fn enter_hold_fires_long_press_once_at_centre_and_suppresses_press_on_release() {
    let mut rt = setup(KeyHoldState::default(), "card");
    assert_eq!(rt.next_wake(), None);
    assert!(!rt.wants_key_up());

    // Enter down (also Android KEYCODE_DPAD_CENTER and tvOS Select) arms the hold without pressing.
    rt.key(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.presses.is_empty());
    assert!(rt.state.long_presses.is_empty());
    assert_eq!(rt.state.pressing, [true]);
    assert!(rt.wants_key_up());
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));

    // Repeats before the threshold neither press, cancel, nor reset the deadline.
    rt.frame(0.25);
    rt.repeat_key(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.presses.is_empty());
    assert!(rt.state.long_presses.is_empty());
    assert_eq!(rt.state.pressing, [true]);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(250)));

    // Reaching the threshold fires on_long_press once at the element's centre with by_keys = true.
    rt.frame(0.25);
    assert_eq!(rt.state.long_presses.len(), 1);
    let (ev, tx_pt, by_keys) = rt.state.long_presses[0];
    assert_eq!((ev.x, ev.y, ev.w, ev.h), (50.0, 40.0, 100.0, 80.0));
    assert_eq!((ev.window_x, ev.window_y), (70.0, 70.0));
    assert_eq!(ev.pointer_kind(), PointerKind::Mouse);
    assert!(!ev.touch());
    assert!(by_keys);
    assert_eq!(tx_pt, Some(ev));
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.next_wake(), None);
    assert!(!rt.wants_key_up());

    // Continued repeats and the eventual key-up must not re-fire on_long_press or fire on_press.
    rt.repeat_key(enter_ev());
    rt.frame(1.0);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.long_presses.len(), 1);
    assert!(rt.state.presses.is_empty());
    assert_eq!(rt.state.pressing, [true, false]);
}

#[test]
fn short_enter_and_space_presses_fire_on_press_once_on_release() {
    let mut rt = setup(
        KeyHoldState { delay: Some(Duration::from_millis(300)), ..Default::default() },
        "card",
    );

    // Short Enter tap (and a stray Space key-up must not release the armed Enter hold).
    rt.key(enter_ev());
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(300)));
    rt.key_up(space_ev());
    rt.frame(0.1);
    assert!(rt.state.presses.is_empty());
    assert!(rt.wants_key_up());

    assert!(rt.key_up(enter_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.presses, ["card"]);
    assert!(rt.state.long_presses.is_empty());
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.next_wake(), None);
    assert!(!rt.wants_key_up());

    // Advancing past the original deadline does not fire on_long_press.
    rt.frame(0.5);
    assert!(rt.state.long_presses.is_empty());

    // Short Space tap also waits for release, then fires once.
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.presses, ["card"]);
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.presses, ["card", "card"]);

    // Held Space fires on_long_press at the custom delay and suppresses on_press on release.
    rt.key(space_ev());
    rt.frame(0.0);
    rt.frame(0.3);
    assert_eq!(rt.state.long_presses.len(), 1);
    assert!(rt.state.long_presses[0].2);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.presses, ["card", "card"]);
}

#[test]
fn space_release_opt_in_combines_with_long_press_and_survives_handler_drop() {
    let mut rt = setup(
        KeyHoldState {
            delay: Some(Duration::from_millis(250)),
            space_release: true,
            ..Default::default()
        },
        "card",
    );

    // Holding Space past threshold fires on_long_press and suppresses on_press on release.
    rt.key(space_ev());
    rt.frame(0.0);
    rt.frame(0.25);
    assert_eq!(rt.state.long_presses.len(), 1);
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.presses.is_empty());

    // Dropping on_long_press mid-hold keeps the opted-in Space-release hold alive.
    rt.key(space_ev());
    rt.frame(0.0);
    rt.update(|s, _| s.drop_long_press = true);
    rt.frame(0.1);
    assert_eq!(rt.next_wake(), None);
    assert!(rt.wants_key_up());
    rt.frame(0.5);
    assert_eq!(rt.state.long_presses.len(), 1);
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.presses, ["card"]);
}

#[test]
fn long_press_only_and_touch_only_pointer_kinds_still_fire_from_keys() {
    let mut rt = setup(
        KeyHoldState {
            delay: Some(Duration::from_millis(200)),
            touch_only: true,
            no_on_press: true,
            ..Default::default()
        },
        "card",
    );

    // Early release fires neither handler.
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.frame(0.1);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.presses.is_empty());
    assert!(rt.state.long_presses.is_empty());

    // Holding Enter still fires even when long_press_pointer_kinds excludes Mouse.
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.frame(0.2);
    assert_eq!(rt.state.long_presses.len(), 1);
    assert!(rt.state.long_presses[0].2);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.presses.is_empty());
}

#[test]
fn controls_without_on_long_press_keep_immediate_key_down_activation() {
    let mut rt = setup(KeyHoldState::default(), "plain");
    rt.key(enter_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.presses, ["plain"]);
    assert!(!rt.wants_key_up());
    assert_eq!(rt.next_wake(), None);
    rt.repeat_key(enter_ev());
    rt.frame(0.0);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.presses, ["plain"]);

    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.presses, ["plain", "plain"]);
    assert!(!rt.wants_key_up());

    // on_long_press_drag alone does not defer keyboard activation.
    rt.update(|_, tx| tx.focus("drag-only", true));
    rt.frame(0.0);
    rt.key(enter_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.presses, ["plain", "plain", "drag-only"]);
    assert!(!rt.wants_key_up());
    assert_eq!(rt.next_wake(), None);
}

#[test]
fn key_long_press_cancels_on_focus_move_other_key_escape_blur_disable_unmount_and_pointer() {
    let mut rt = setup(
        KeyHoldState { delay: Some(Duration::from_millis(250)), ..Default::default() },
        "card",
    );

    // 1. Another key goes down: cancels hold without consuming the other key.
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.other_keys, [Key::Text("a".into())]);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.long_presses.is_empty() && rt.state.presses.is_empty());

    // 2. Unmodified Escape cancels and is consumed before on_escape.
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.escaped, 0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.long_presses.is_empty() && rt.state.presses.is_empty());

    // 3. Focus moves away.
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("plain", true));
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.long_presses.is_empty() && rt.state.presses.is_empty());

    // 4. Window loses focus.
    rt.update(|_, tx| tx.focus("card", true));
    rt.frame(0.0);
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.long_presses.is_empty() && rt.state.presses.is_empty());
    rt.window_focus(true);
    rt.frame(0.0);

    // 5. Physical Enter release with no logical fallback disarms cleanly.
    rt.key(enter_ev());
    rt.frame(0.0);
    let release = PhysicalInput::Key {
        key: PhysicalKeyCode::Enter,
        mods: Mods::default(),
        pressed: false,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    };
    let _ = rt.physical_then(release, None, None, None);
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    assert!(rt.state.long_presses.is_empty() && rt.state.presses.is_empty());

    // 6. Pointer press cancels armed Enter hold.
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.pointer_down(5.0, 5.0);
    rt.pointer_up(5.0, 5.0);
    rt.frame(0.5);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.long_presses.is_empty() && rt.state.presses.is_empty());

    // 7. Element drops on_long_press mid-hold (without space_release).
    rt.update(|_, tx| tx.focus("card", true));
    rt.frame(0.0);
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.update(|s, _| s.drop_long_press = true);
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.long_presses.is_empty() && rt.state.presses.is_empty());

    // 8. Element becomes disabled, then unmounted.
    rt.update(|s, _| s.drop_long_press = false);
    rt.frame(0.0);
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    rt.key_up(enter_ev());
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.disabled = false;
        tx.focus("card", true);
    });
    rt.frame(0.0);
    rt.key(enter_ev());
    rt.frame(0.0);
    rt.update(|s, _| s.unmounted = true);
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    rt.key_up(enter_ev());
    rt.frame(0.0);
    assert!(rt.state.long_presses.is_empty() && rt.state.presses.is_empty());
    // Every armed hold delivered a matching on_pressing_change(false).
    assert_eq!(rt.state.pressing.len() % 2, 0);
    assert!(rt.state.pressing.chunks_exact(2).all(|c| c == [true, false]));
}

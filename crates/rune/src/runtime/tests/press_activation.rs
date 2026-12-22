use std::time::Duration;

use super::*;
use crate::{Drag, Key, KeyEvent, Link, Phase, PointerButton, PressActivation, TouchPhase, text};
use crate::input::press_activation::{PlatformActivation, scope as activation_scope};

#[test]
fn unfocused_window_click_reports_activating_across_drag_and_press_handlers() {
    #[derive(Default)]
    struct Canvas {
        any: Vec<Option<PressActivation>>,
        drag: Vec<(Phase, Option<PressActivation>)>,
        press: Vec<Option<PressActivation>>,
        focus_click: bool,
        vertices: Vec<(f32, f32)>,
    }

    fn view(_: &Canvas, _: &mut Cx<Canvas>) -> El {
        col().size(240.0, 120.0)
            .on_any_press(|c: &mut Canvas, _, _, tx| c.any.push(tx.press_activation()))
            .child(
                el().key("canvas")
                    .size(200.0, 100.0)
                    .on_drag(|c: &mut Canvas, d: &mut Drag, tx| {
                        c.drag.push((d.phase, tx.press_activation()));
                        match d.phase {
                            Phase::Down => c.focus_click = tx.press_activation() == Some(PressActivation::Activating),
                            Phase::Up if !c.focus_click => c.vertices.push((d.x, d.y)),
                            _ => {}
                        }
                    })
                    .on_press(|c: &mut Canvas, tx: &mut Tx| c.press.push(tx.press_activation())),
            )
    }

    // A window that opens without focus counts as unfocused until it reports focus.
    let mut rt = Runtime::new(Canvas::default(), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_move(40.0, 30.0);
    rt.pointer_down(40.0, 30.0);
    rt.pointer_move(42.0, 30.0);
    rt.pointer_up(42.0, 30.0);
    rt.frame(0.0);

    assert_eq!(rt.state.any, vec![Some(PressActivation::Activating)]);
    assert_eq!(
        rt.state.drag,
        vec![
            (Phase::Down, Some(PressActivation::Activating)),
            (Phase::Move, Some(PressActivation::Activating)),
            (Phase::Up, Some(PressActivation::Activating)),
        ]
    );
    assert_eq!(rt.state.press, vec![Some(PressActivation::Activating)]);
    assert!(rt.state.vertices.is_empty(), "activating click must not place a vertex");

    // Once focused and past the activating press, ordinary clicks draw as usual.
    rt.window_focus(true);
    {
        let _s = activation_scope(PlatformActivation::Ordinary);
        rt.pointer_down(80.0, 50.0);
    }
    rt.pointer_up(80.0, 50.0);
    rt.frame(0.0);

    assert_eq!(rt.state.vertices, vec![(80.0, 50.0)]);
    assert_eq!(rt.state.press.last(), Some(&Some(PressActivation::Ordinary)));
}

#[test]
fn platform_verdict_distinguishes_activating_click_from_alt_tab_and_unknown_linux_focus() {
    #[derive(Default)]
    struct State {
        seen: Vec<Option<PressActivation>>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 100.0).child(
            el().key("btn").size(100.0, 50.0).on_press(|s: &mut State, tx: &mut Tx| s.seen.push(tx.press_activation())),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("btn").unwrap();
    rt.pointer_move(x, y);

    // 1. Windows WM_MOUSEACTIVATE / macOS acceptsFirstMouse: focus arrived first, platform says Activating.
    rt.window_focus(true);
    {
        let _s = activation_scope(PlatformActivation::Activating);
        rt.pointer_down(x, y);
    }
    rt.pointer_up(x, y);
    // Second click in the already-focused window is Ordinary.
    {
        let _s = activation_scope(PlatformActivation::Ordinary);
        rt.pointer_down(x, y);
    }
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.seen, vec![Some(PressActivation::Activating), Some(PressActivation::Ordinary)]);
    rt.state.seen.clear();

    // 2. Alt-Tab / Cmd-Tab then click: focus arrived first, platform says Ordinary.
    rt.window_focus(false);
    rt.window_focus(true);
    {
        let _s = activation_scope(PlatformActivation::Ordinary);
        rt.pointer_down(x, y);
    }
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.seen, vec![Some(PressActivation::Ordinary)]);
    rt.state.seen.clear();

    // 3. X11 / Wayland / web: focus arrived first, platform says Unknown -> first press is Unknown, second is Ordinary.
    rt.window_focus(false);
    rt.window_focus(true);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.seen, vec![Some(PressActivation::Unknown), Some(PressActivation::Ordinary)]);
}

#[test]
fn queued_presses_before_one_frame_keep_their_own_activation_answers() {
    #[derive(Default)]
    struct State {
        log: Vec<(&'static str, Option<PressActivation>)>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 100.0)
            .on_any_press(|s: &mut State, _, _, tx| s.log.push(("any", tx.press_activation())))
            .child(
                el().key("target")
                    .size(100.0, 60.0)
                    .on_drag(|s: &mut State, d: &mut Drag, tx| {
                        let tag = match d.phase {
                            Phase::Down => "drag_down",
                            Phase::Move => "drag_move",
                            Phase::Up => "drag_up",
                        };
                        s.log.push((tag, tx.press_activation()));
                    })
                    .on_press(|s: &mut State, tx: &mut Tx| s.log.push(("press", tx.press_activation())))
                    .on_double_press(|s: &mut State, tx: &mut crate::Tx| s.log.push(("double", tx.press_activation()))),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("target").unwrap();
    rt.pointer_move(x, y);

    // Two complete clicks queued before one frame: first is Activating, second is Ordinary.
    rt.window_focus(true);
    {
        let _s = activation_scope(PlatformActivation::Activating);
        rt.pointer_down(x, y);
    }
    rt.pointer_move(x + 1.0, y);
    rt.pointer_up(x + 1.0, y);

    {
        let _s = activation_scope(PlatformActivation::Ordinary);
        rt.pointer_down(x, y);
    }
    rt.pointer_up(x, y);

    rt.frame(0.0);

    assert_eq!(
        rt.state.log,
        vec![
            ("any", Some(PressActivation::Activating)),
            ("drag_down", Some(PressActivation::Activating)),
            ("drag_move", Some(PressActivation::Activating)),
            ("drag_up", Some(PressActivation::Activating)),
            ("press", Some(PressActivation::Activating)),
            ("any", Some(PressActivation::Ordinary)),
            ("drag_down", Some(PressActivation::Ordinary)),
            ("drag_up", Some(PressActivation::Ordinary)),
            ("press", Some(PressActivation::Ordinary)),
            ("double", Some(PressActivation::Ordinary)),
        ]
    );
}

#[test]
fn secondary_middle_extra_button_link_press_on_down_repeat_and_cancel_carry_activation() {
    #[derive(Default)]
    struct State {
        events: Vec<(&'static str, Option<PressActivation>)>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 260.0)
            .child(
                el().key("sec_mid")
                    .size(120.0, 40.0)
                    .on_secondary_press(|s: &mut State, _, tx| s.events.push(("secondary", tx.press_activation())))
                    .on_middle_press(|s: &mut State, tx: &mut crate::Tx| s.events.push(("middle", tx.press_activation())))
                    .on_button(|s: &mut State, _, tx| {
                        s.events.push(("button", tx.press_activation()));
                        true
                    }),
            )
            .child(
                el().key("down_btn")
                    .size(120.0, 40.0)
                    .press_on_down()
                    .on_press(|s: &mut State, tx: &mut Tx| s.events.push(("press_on_down", tx.press_activation()))),
            )
            .child(
                text("Open docs")
                    .key("link_text")
                    .link(Link::new(5..9, "docs"))
                    .on_link(|s: &mut State, _, tx| s.events.push(("link", tx.press_activation())))
                    .on_link_secondary(|s: &mut State, _, _, tx| s.events.push(("link_secondary", tx.press_activation()))),
            )
            .child(
                el().key("repeater")
                    .size(120.0, 40.0)
                    .on_drag(|s: &mut State, d: &mut Drag, tx| {
                        if d.phase == Phase::Down {
                            s.events.push(("rep_down", tx.press_activation()));
                            tx.drag_repeat_after(Duration::from_millis(50));
                        } else if tx.drag_repeat() {
                            s.events.push(("rep_repeat", tx.press_activation()));
                        } else if d.phase == Phase::Up && d.cancelled() {
                            s.events.push(("rep_cancel", tx.press_activation()));
                        }
                    }),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Secondary click while unfocused -> Activating; after focus + second click -> Ordinary.
    let (sx, sy) = rt.find("sec_mid").unwrap();
    rt.secondary_down(sx, sy);
    rt.secondary_up(sx, sy);
    rt.frame(0.0);
    assert_eq!(rt.state.events, vec![("secondary", Some(PressActivation::Activating))]);
    rt.state.events.clear();

    // 2. Middle click right after focus with platform Activating -> Activating.
    rt.window_focus(true);
    {
        let _s = activation_scope(PlatformActivation::Activating);
        rt.button_down(sx, sy, PointerButton::Middle);
    }
    rt.button_up(sx, sy, PointerButton::Middle);
    rt.frame(0.0);
    assert_eq!(rt.state.events, vec![("middle", Some(PressActivation::Activating))]);
    rt.state.events.clear();

    // 3. Extra button (Back) in focused window -> Ordinary.
    rt.button_down(sx, sy, PointerButton::Back);
    rt.button_up(sx, sy, PointerButton::Back);
    rt.frame(0.0);
    assert_eq!(rt.state.events, vec![("button", Some(PressActivation::Ordinary))]);
    rt.state.events.clear();

    // 4. press_on_down after blur -> Activating.
    rt.window_focus(false);
    let (dx, dy) = rt.find("down_btn").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.0);
    assert_eq!(rt.state.events, vec![("press_on_down", Some(PressActivation::Activating))]);
    rt.state.events.clear();

    // 5. Link primary & secondary clicks.
    let (lx, ly) = rt.find("docs").unwrap();
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.window_focus(true);
    {
        let _s = activation_scope(PlatformActivation::Ordinary);
        rt.secondary_down(lx, ly);
    }
    rt.secondary_up(lx, ly);
    rt.frame(0.0);
    assert_eq!(
        rt.state.events,
        vec![
            ("link", Some(PressActivation::Activating)),
            ("link_secondary", Some(PressActivation::Ordinary)),
        ]
    );
    rt.state.events.clear();

    // 6. Drag repeat and cancel (blur mid-drag) preserve the originating press's activation.
    rt.window_focus(false);
    let (rx, ry) = rt.find("repeater").unwrap();
    rt.pointer_move(rx, ry);
    rt.pointer_down(rx, ry);
    rt.frame(0.0);
    rt.frame(0.06);
    rt.window_focus(false); // already unfocused; simulate cancel_pointer directly
    rt.cancel_pointer();
    rt.frame(0.0);
    assert_eq!(
        rt.state.events,
        vec![
            ("rep_down", Some(PressActivation::Activating)),
            ("rep_repeat", Some(PressActivation::Activating)),
            ("rep_cancel", Some(PressActivation::Activating)),
        ]
    );
}

#[test]
fn non_mouse_handlers_see_none_and_touch_does_not_consume_just_focused() {
    #[derive(Default)]
    struct State {
        non_mouse: Vec<(&'static str, Option<PressActivation>)>,
        mouse: Vec<Option<PressActivation>>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(240.0, 200.0)
            .on_window_focus(|s: &mut State, _, tx| s.non_mouse.push(("window_focus", tx.press_activation())))
            .on_any_press(|s: &mut State, _, _, tx| {
                if tx.press_activation().is_none() {
                    s.non_mouse.push(("any_press_touch", tx.press_activation()));
                }
            })
            .child(
                el().key("btn")
                    .size(120.0, 40.0)
                    .focusable(true)
                    .on_focus_change(|s: &mut State, _, tx| s.non_mouse.push(("focus_change", tx.press_activation())))
                    .on_pointer_move_local(|s: &mut State, _, tx| s.non_mouse.push(("move", tx.press_activation())))
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        if tx.touch_tap() || tx.press_point().is_none() {
                            s.non_mouse.push(("non_mouse_press", tx.press_activation()));
                        } else {
                            s.mouse.push(tx.press_activation());
                        }
                    })
                    .on_secondary_press(|s: &mut State, _, tx| s.non_mouse.push(("secondary", tx.press_activation()))),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, _, tx| {
        s.non_mouse.push(("on_key", tx.press_activation()));
        false
    });
    rt.poll = Some(|s, _, tx| {
        s.non_mouse.push(("poll", tx.press_activation()));
        false
    });
    rt.frame(0.0);

    // Update and hover move with no button held see None.
    rt.update(|s, tx| s.non_mouse.push(("update", tx.press_activation())));
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_move(bx, by);
    rt.frame(0.0);

    // Focus the window and press a key (Tab -> focus btn, Space -> activate btn, ContextMenu -> secondary).
    rt.window_focus(true);
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);

    // Touch tap and touch long-press both see None and must NOT advance JustFocused -> Focused.
    rt.touch(1, TouchPhase::Started, bx, by, 0.1);
    rt.touch(1, TouchPhase::Ended, bx, by, 0.15);
    rt.frame(0.05);

    rt.touch(2, TouchPhase::Started, bx, by, 0.3);
    rt.frame(0.6); // fires touch long-press secondary
    rt.touch(2, TouchPhase::Ended, bx, by, 0.95);
    rt.frame(0.05);

    // Accessibility press sees None.
    let btn_path = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("btn")).unwrap().path.clone();
    rt.core_mut().queue_a11y_press(btn_path.to_string());
    rt.frame(0.0);

    assert!(!rt.state.non_mouse.is_empty());
    assert!(
        rt.state.non_mouse.iter().all(|(_, act)| act.is_none()),
        "every non-mouse handler must see None, got: {:?}",
        rt.state.non_mouse
    );

    // First real mouse press after window_focus(true) + touch still sees Unknown (touch did not consume JustFocused).
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert_eq!(rt.state.mouse, vec![Some(PressActivation::Unknown)]);
}

#[test]
fn nonactivating_overlay_reports_ordinary_without_window_focus() {
    #[derive(Default)]
    struct State {
        seen: Vec<Option<PressActivation>>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(120.0, 60.0).child(
            el().key("pill").size(100.0, 40.0).on_press(|s: &mut State, tx: &mut Tx| s.seen.push(tx.press_activation())),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (120.0, 60.0), Env::new(true, 1.0));
    rt.core_mut().host.nonactivating_overlay = true;
    rt.frame(0.0);
    let (x, y) = rt.find("pill").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.seen, vec![Some(PressActivation::Ordinary)]);
}

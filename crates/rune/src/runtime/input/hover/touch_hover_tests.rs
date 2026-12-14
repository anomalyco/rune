use super::*;
use crate::runtime::motion::props::{P_GROUP_LIT, P_GROUP_SCALE, P_HOVER, P_HOVER_SCALE};
use crate::{
    Anim, Color, Cx, El, Env, GesturePhase, HelpLook, Key, KeyEvent, Link, Mods, Runtime,
    ScrollSpec, TextStyle, TouchPhase, WheelEvent, col, el, row, text,
};

const FRAME: f64 = 1.0 / 60.0;

#[derive(Default)]
struct TouchHoverState {
    presses: usize,
    hovers: Vec<usize>,
    hover_changes: Vec<(usize, bool)>,
    link_hovers: Vec<(usize, Option<String>)>,
}

fn list_view(_: &TouchHoverState, cx: &mut Cx<TouchHoverState>) -> El {
    cx.help_look(HelpLook::system(true).delay(0.0).on_focus(true));
    let fade: Anim = rune_motion::Curve::tween(0.12, rune_motion::Easing::EASE_OUT).into();

    let kbd_btn = row()
        .key("kbd_btn")
        .w_full()
        .h(36.0)
        .focusable(true)
        .hover_group()
        .hover(Color::WHITE)
        .hover_scale(1.04)
        .help("Keyboard tip")
        .child(
            el().key("kbd_badge")
                .size(12.0, 12.0)
                .fill(Color::WHITE)
                .group_opacity(0.0, 1.0)
                .group_scale(1.06)
                .group_motion(fade, fade),
        );

    let rows = col().key("rows").w_full().children((0..30usize).map(|i| {
        let badge = el()
            .key(format!("badge-{i}"))
            .size(12.0, 12.0)
            .fill(Color::WHITE)
            .group_opacity(0.0, 1.0)
            .group_scale(1.06)
            .group_motion(fade, fade);
        let leading = if i % 2 == 0 {
            text("Open link here")
                .key(format!("link-{i}"))
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .w(140.0)
                .link(Link::new(5..9, format!("https://example.com/{i}")))
                .on_link_hover(move |s: &mut TouchHoverState, url, _, _| {
                    s.link_hovers.push((i, url.map(str::to_owned)));
                })
        } else {
            el().key(format!("alone-{i}"))
                .size(140.0, 28.0)
                .fill(Color::WHITE)
                .hover_alone()
                .hover(Color::WHITE)
        };
        let mut r = row()
            .key(format!("r{i}"))
            .w_full()
            .h(40.0)
            .hover(Color::WHITE)
            .hover_scale(1.04)
            .hover_group()
            .help(format!("Row tip {i}"))
            .on_hover(move |s: &mut TouchHoverState| s.hovers.push(i))
            .on_hover_change(move |s: &mut TouchHoverState, on, _| {
                s.hover_changes.push((i, on));
            })
            .child(leading)
            .child(badge);
        if i % 2 == 0 {
            r = r.on_press(|s: &mut TouchHoverState| s.presses += 1);
        }
        if i % 3 == 0 {
            r = r.hover_group_shared("shared-row");
        }
        r
    }));

    col()
        .size(240.0, 276.0)
        .child(kbd_btn)
        .child(
            col()
                .key("scroll")
                .size(240.0, 240.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(rows),
        )
}

fn rig() -> Runtime<TouchHoverState> {
    let mut rt = Runtime::new(
        TouchHoverState::default(),
        list_view,
        (240.0, 276.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key}"))
        .id
}

fn assert_no_row_hover(rt: &Runtime<TouchHoverState>, allow_kbd_btn: bool, label: &str) {
    assert!(
        rt.pointer.hovered.is_none(),
        "{label}: hovered={:?}",
        rt.pointer.hovered
    );
    assert!(
        rt.pointer.hover_within.is_empty(),
        "{label}: hover_within={:?}",
        rt.pointer.hover_within
    );
    assert!(
        rt.pointer.hover_hit.is_none(),
        "{label}: hover_hit={:?}",
        rt.pointer.hover_hit
    );
    assert!(
        rt.pointer.link_hover.is_none(),
        "{label}: link_hover present"
    );
    assert!(
        rt.core().hover_snapshot().is_none(),
        "{label}: hover_snapshot must be None"
    );
    assert!(
        rt.core().hovered_alone().is_none(),
        "{label}: hovered_alone must be None"
    );
    assert!(
        rt.core().shared_hovered().is_empty(),
        "{label}: shared_hovered must be empty"
    );
    if !allow_kbd_btn {
        assert!(
            rt.help_tooltip().is_none(),
            "{label}: unexpected tooltip {:?}",
            rt.help_tooltip()
        );
    }
    let store = rt.scene.store();
    for n in &rt.tree.nodes {
        if allow_kbd_btn
            && matches!(n.key.as_deref(), Some("kbd_btn" | "kbd_badge"))
        {
            continue;
        }
        assert_eq!(
            store.target(n.id, P_HOVER).unwrap_or(0.0),
            0.0,
            "{label}: P_HOVER lit on {}",
            n.path
        );
        assert_eq!(
            store.target(n.id, P_HOVER_SCALE).unwrap_or(1.0),
            1.0,
            "{label}: P_HOVER_SCALE lit on {}",
            n.path
        );
        assert_eq!(
            store.target(n.id, P_GROUP_LIT).unwrap_or(0.0),
            0.0,
            "{label}: P_GROUP_LIT lit on {}",
            n.path
        );
        assert_eq!(
            store.target(n.id, P_GROUP_SCALE).unwrap_or(1.0),
            1.0,
            "{label}: P_GROUP_SCALE lit on {}",
            n.path
        );
    }
}

fn fling_up(rt: &mut Runtime<TouchHoverState>, id: u64, x: f32, y0: f32, t0: f64) {
    rt.touch(id, TouchPhase::Started, x, y0, t0);
    rt.frame(FRAME);
    assert_no_row_hover(rt, false, "touch down");
    // Pre-slop nudge (< TOUCH_SLOP).
    rt.touch(id, TouchPhase::Moved, x, y0 - 2.0, t0 + 0.008);
    rt.frame(FRAME);
    assert_no_row_hover(rt, false, "pre-slop");
    // Pan past slop across interactive & passive rows, links, and hover_alone items.
    for step in 1..=6 {
        let y = y0 - 2.0 - step as f32 * 22.0;
        rt.touch(id, TouchPhase::Moved, x, y, t0 + 0.008 + step as f64 * 0.01);
        rt.frame(FRAME);
        assert_no_row_hover(rt, false, &format!("pan step {step}"));
    }
    rt.touch(id, TouchPhase::Ended, x, y0 - 134.0, t0 + 0.072);
    rt.frame(FRAME);
}

#[test]
fn touch_pan_and_momentum_coast_suppress_all_hover_surfaces() {
    let mut rt = rig();
    let scroll = node_id(&rt, "scroll");

    fling_up(&mut rt, 1, 45.0, 230.0, 0.05);

    assert!(
        !rt.pointer.pressing() && rt.pointer.captured_path().is_none(),
        "pan lift must leave no lingering held press"
    );
    assert!(
        rt.pointer.is_touch_coasting(),
        "fling must enter touch-origin coasting: {:?}",
        rt.pointer.touch_scroll()
    );
    let offset_after_pan = rt.scroll.scrolls[&scroll].offset;
    assert!(offset_after_pan > 40.0, "pan scrolled: {offset_after_pan}");

    let mut coast_frames = 0usize;
    for f in 0..90 {
        if rt.pointer.is_touch_coasting() {
            coast_frames += 1;
        }
        assert_no_row_hover(&rt, false, &format!("coast frame {f}"));
        rt.frame(FRAME);
    }
    assert!(coast_frames > 15, "must exercise multi-frame touch coast (got {coast_frames})");
    assert!(
        rt.scroll.scrolls[&scroll].offset > offset_after_pan + 100.0,
        "momentum coast must travel across rows"
    );

    // Let coast settle completely and verify zero lingering hover after settle.
    for f in 0..180 {
        rt.frame(FRAME);
        assert_no_row_hover(&rt, false, &format!("settle frame {f}"));
        if rt.pointer.touch_scroll().is_none() {
            break;
        }
    }
    assert!(rt.pointer.touch_scroll().is_none(), "touch coast settled");
    assert!(rt.state.hovers.is_empty(), "zero on_hover callbacks");
    assert!(rt.state.hover_changes.is_empty(), "zero on_hover_change callbacks");
    assert!(rt.state.link_hovers.is_empty(), "zero on_link_hover callbacks");
}

#[test]
fn synthetic_pointer_during_touch_coast_stays_unlit_while_trackpad_coast_keeps_hover_hold() {
    // Part 1: Stale/synthetic pointer.pos + observe_pointer during touch-origin coast lights zero hover.
    let mut rt = rig();
    fling_up(&mut rt, 1, 45.0, 230.0, 0.05);
    assert!(rt.pointer.is_touch_coasting());

    // Simulate host delivering stale/synthetic pointer observations while coasting.
    let _ = rt.observe_pointer(45.0, 120.0);
    rt.frame(FRAME);
    assert!(rt.pointer.is_touch_coasting());
    assert!(!rt.pointer.hovers(), "touch-origin coast must keep hovers() false");
    assert_eq!(rt.pointer.pos, Some((45.0, 120.0)));
    assert_no_row_hover(&rt, false, "synthetic observe_pointer 1 during touch coast");

    let _ = rt.observe_pointer(45.0, 160.0);
    rt.frame(FRAME);
    assert_no_row_hover(&rt, false, "synthetic observe_pointer 2 during touch coast");
    assert!(rt.state.hovers.is_empty());
    assert!(rt.state.hover_changes.is_empty());
    assert!(rt.state.link_hovers.is_empty());

    // Part 2: Phased trackpad coast (`touch_origin: false`) preserves HoverHold and resolves on settle.
    let mut tp = rig();
    tp.set_trackpad_momentum(true);
    tp.pointer_move(200.0, 136.0); // row 2 (36px header + 100px into scroll, clear of left child)
    tp.frame(FRAME);
    tp.frame(FRAME);
    assert_eq!(tp.state.hover_changes, [(2, true)]);

    tp.wheel_event(
        WheelEvent::new(0.0, -4.0)
            .at(200.0, 136.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    tp.frame(FRAME);
    for _ in 0..5 {
        tp.wheel_event(
            WheelEvent::new(0.0, -4.0)
                .at(200.0, 136.0)
                .phase(GesturePhase::Moved)
                .precise(true),
        );
        tp.frame(FRAME);
    }
    tp.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(200.0, 136.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    assert!(
        matches!(
            tp.pointer.touch_scroll(),
            Some(scroll_touch::TouchScroll::Coasting { touch_origin: false, .. })
        ),
        "trackpad momentum must enter Coasting {{ touch_origin: false }}: {:?}",
        tp.pointer.touch_scroll()
    );
    assert!(!tp.pointer.is_touch_coasting());
    assert!(tp.pointer.hovers());

    let mut held_seen = false;
    for _ in 0..240 {
        tp.frame(FRAME);
        if tp.pointer.touch_scroll().is_some() {
            assert!(
                tp.pointer.hover_hold().held(),
                "trackpad coast must preserve HoverHold while scrolling"
            );
            held_seen = true;
        } else {
            break;
        }
    }
    assert!(held_seen, "trackpad coast ran at least one held frame");
    if let Some(due) = tp.wake_deadline() {
        tp.frame((due - tp.clock).max(0.0));
    }
    tp.frame(FRAME);
    tp.frame(FRAME);
    assert!(!tp.pointer.hover_hold().held(), "HoverHold releases after settle");
    let scroll = node_id(&tp, "scroll");
    let offset = tp.scroll.scrolls[&scroll].offset as f32;
    let landed = ((offset + 100.0) / 40.0) as usize;
    assert_eq!(
        tp.state.hover_changes.last().copied(),
        Some((landed, true)),
        "trackpad coast must resolve hover once to landed row {landed}: {:?}",
        tp.state.hover_changes
    );
}

#[test]
fn mouse_to_touch_to_mouse_recovery_and_keyboard_focus_parity() {
    let mut rt = rig();
    let r2 = node_id(&rt, "r2");
    let kbd_btn = node_id(&rt, "kbd_btn");
    let kbd_badge = node_id(&rt, "kbd_badge");

    // 1. Mouse hovers row 2 cleanly.
    rt.pointer_move(200.0, 136.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    assert_eq!(rt.scene.store().target(r2, P_HOVER), Some(1.0));
    assert_eq!(rt.scene.store().target(r2, P_HOVER_SCALE), Some(1.04));
    assert_eq!(rt.state.hover_changes, [(2, true)]);
    assert!(rt.core().hover_snapshot().is_some());

    // 2. Touch pan + fling immediately leaves row 2 once and suppresses all row hover.
    rt.touch(1, TouchPhase::Started, 45.0, 230.0, 0.20);
    rt.frame(FRAME);
    assert_eq!(rt.scene.store().target(r2, P_HOVER), Some(0.0));
    assert_eq!(rt.scene.store().target(r2, P_HOVER_SCALE), Some(1.0));
    assert_eq!(
        rt.state.hover_changes,
        [(2, true), (2, false)],
        "touch down must emit one immediate leave for mouse-hovered row"
    );
    for step in 1..=6 {
        let y = 230.0 - step as f32 * 22.0;
        rt.touch(1, TouchPhase::Moved, 45.0, y, 0.20 + step as f64 * 0.01);
        rt.frame(FRAME);
    }
    rt.touch(1, TouchPhase::Ended, 45.0, 98.0, 0.27);
    rt.frame(FRAME);
    assert!(rt.pointer.is_touch_coasting());

    // 3. Keyboard focus during touch coast lights keyboard-focused hover_group & OverRef::Focused
    //    tooltip without lighting any scrolled row under the finger.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(FRAME);
    assert!(rt.kbd.focus.keyboard());
    assert_eq!(rt.scene.store().target(kbd_btn, P_HOVER), Some(1.0));
    assert_eq!(rt.scene.store().target(kbd_badge, P_GROUP_LIT), Some(1.0));
    assert_eq!(
        rt.help_tooltip().map(|(t, _)| t),
        Some("Keyboard tip"),
        "OverRef::Focused tooltip must stay intact during touch coast"
    );
    for f in 0..180 {
        assert_no_row_hover(&rt, true, &format!("kbd parity coast frame {f}"));
        assert_eq!(rt.scene.store().target(kbd_btn, P_HOVER), Some(1.0));
        assert_eq!(rt.scene.store().target(kbd_badge, P_GROUP_LIT), Some(1.0));
        rt.frame(FRAME);
        if rt.pointer.touch_scroll().is_none() {
            break;
        }
    }
    assert!(rt.pointer.touch_scroll().is_none(), "touch coast settled");
    assert_eq!(
        rt.state.hover_changes,
        [(2, true), (2, false)],
        "zero hover churn across touch pan and coast"
    );

    // 4. Subsequent mouse move resumes hover cleanly on the row now under the cursor.
    let scroll = node_id(&rt, "scroll");
    let offset = rt.scroll.scrolls[&scroll].offset as f32;
    let expected = ((offset + 100.0) / 40.0) as usize;
    assert_ne!(expected, 2, "list scrolled past row 2");
    rt.pointer_move(200.0, 136.0);
    rt.frame(FRAME);
    rt.frame(FRAME);
    let landed = node_id(&rt, &format!("r{expected}"));
    assert!(rt.pointer.hovers());
    assert_eq!(rt.scene.store().target(landed, P_HOVER), Some(1.0));
    assert_eq!(rt.scene.store().target(landed, P_HOVER_SCALE), Some(1.04));
    assert!(rt.core().hover_snapshot().is_some());
    assert_eq!(
        rt.state.hover_changes,
        [(2, true), (2, false), (expected, true)],
        "mouse move after coast resumes hover cleanly on row {expected}"
    );
}

#[test]
fn release_without_click_drops_held_press_and_clears_pointer_pos() {
    use crate::runtime::input::touch_machine::{TouchEffect, TouchInput, step_touch};

    let mut rt = rig();

    // Touch down on interactive row 2 (`on_press`) so `Press::Held` is actively captured.
    rt.touch(1, TouchPhase::Started, 200.0, 136.0, 0.05);
    rt.frame(FRAME);
    assert!(rt.pointer.pressing(), "touch down on interactive row holds Press::Held");
    assert!(rt.pointer.captured_path().is_some(), "Press::Held captures the row");
    assert_eq!(rt.pointer.pos, Some((200.0, 136.0)));

    // Transition the active touch into `Mode::Menu` without `CommitHold` (matching a
    // `HoldFired { lift_drag: false, secondary: false }` handoff while `Press::Held` is still live).
    let hold_effects = step_touch(
        rt.core_mut().pointer.touch.state_mut(),
        TouchInput::HoldFired { lift_drag: false, secondary: false },
    );
    assert!(
        !hold_effects.into_iter().any(|e| matches!(e, TouchEffect::CommitHold { .. })),
        "secondary=false hold emits no CommitHold"
    );
    assert!(rt.core().touch_in_menu());
    assert!(rt.pointer.pressing(), "Press::Held remains active until ReleaseWithoutClick");
    assert!(rt.pointer.captured_path().is_some());

    // Lifting from `Mode::Menu` emits `TouchEffect::ReleaseWithoutClick`, which must drop
    // `Press::Held` before `pointer_leave()` so `pointer.pos` clears to `None` with no click.
    rt.touch(1, TouchPhase::Ended, 200.0, 136.0, 0.25);
    assert!(!rt.pointer.pressing(), "ReleaseWithoutClick must drop Press::Held");
    assert!(rt.pointer.captured_path().is_none(), "ReleaseWithoutClick must clear capture");
    assert_eq!(
        rt.pointer.pos, None,
        "pointer_leave() after drop_press() must clear pointer.pos"
    );
    assert!(!rt.pointer.left());
    rt.frame(FRAME);
    assert_eq!(rt.state.presses, 0, "ReleaseWithoutClick must not click");
    assert_no_row_hover(&rt, false, "after ReleaseWithoutClick");
}

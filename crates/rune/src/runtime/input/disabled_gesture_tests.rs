//! Disabled input gating (#7296), `aria_disabled` focus preservation (#7249), and mid-gesture
//! cancellation (#7295) across canvas gestures, extra mouse buttons, drags, raw touches, and
//! drag repeats.
use std::time::Duration;

use super::*;
use crate::{
    Cx, Drag, El, Env, MagnifyEvent, Phase, PointerButton, RotateEvent, Runtime, TouchEvent,
    TouchPhase, Tx, WheelEvent, col, el,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DisableMode {
    #[default]
    None,
    Direct,
    Ancestor,
    Aria,
}

#[derive(Default)]
struct BubbleState {
    mode: DisableMode,
    inner_wheel: usize,
    outer_wheel: usize,
    inner_magnify: usize,
    outer_magnify: usize,
    inner_rotate: usize,
    outer_rotate: usize,
    inner_smart: usize,
    outer_smart: usize,
    inner_button: usize,
    outer_button: usize,
    inner_middle: usize,
    outer_middle: usize,
    inner_sec_drag: Vec<Phase>,
    outer_sec_drag: Vec<Phase>,
    inner_touch: Vec<TouchPhase>,
    outer_touch: Vec<TouchPhase>,
}

fn bubble_view(s: &BubbleState, _: &mut Cx<BubbleState>) -> El {
    let mut inner = el()
        .key("inner")
        .size(200.0, 200.0)
        .on_wheel(|s: &mut BubbleState, _, _| {
            s.inner_wheel += 1;
            true
        })
        .on_magnify(|s: &mut BubbleState, _, _| {
            s.inner_magnify += 1;
            true
        })
        .on_rotate(|s: &mut BubbleState, _, _| {
            s.inner_rotate += 1;
            true
        })
        .on_smart_magnify(|s: &mut BubbleState, _, _, _| {
            s.inner_smart += 1;
            true
        })
        .on_button(|s: &mut BubbleState, _, _| {
            s.inner_button += 1;
            true
        })
        .on_middle_press(|s: &mut BubbleState| s.inner_middle += 1)
        .on_drag(|s: &mut BubbleState, d: &mut Drag, _| s.inner_sec_drag.push(d.phase))
        .pointer_buttons([PointerButton::Secondary])
        .on_touch(|s: &mut BubbleState, ev: TouchEvent, _| {
            s.inner_touch.push(ev.phase);
            true
        });
    match s.mode {
        DisableMode::Direct => inner = inner.disabled(true),
        DisableMode::Aria => inner = inner.aria_disabled(true),
        DisableMode::None | DisableMode::Ancestor => {}
    }
    let mut wrap = col().key("wrap").size(200.0, 200.0).child(inner);
    if s.mode == DisableMode::Ancestor {
        wrap = wrap.disabled(true);
    }
    col()
        .key("outer")
        .size(200.0, 200.0)
        .on_wheel(|s: &mut BubbleState, _, _| {
            s.outer_wheel += 1;
            true
        })
        .on_magnify(|s: &mut BubbleState, _, _| {
            s.outer_magnify += 1;
            true
        })
        .on_rotate(|s: &mut BubbleState, _, _| {
            s.outer_rotate += 1;
            true
        })
        .on_smart_magnify(|s: &mut BubbleState, _, _, _| {
            s.outer_smart += 1;
            true
        })
        .on_button(|s: &mut BubbleState, _, _| {
            s.outer_button += 1;
            true
        })
        .on_middle_press(|s: &mut BubbleState| s.outer_middle += 1)
        .on_drag(|s: &mut BubbleState, d: &mut Drag, _| s.outer_sec_drag.push(d.phase))
        .pointer_buttons([PointerButton::Secondary])
        .on_touch(|s: &mut BubbleState, ev: TouchEvent, _| {
            s.outer_touch.push(ev.phase);
            true
        })
        .child(wrap)
}

#[test]
fn disabled_direct_ancestor_and_aria_gate_gestures_and_bubble_to_outer() {
    for mode in [DisableMode::Direct, DisableMode::Ancestor, DisableMode::Aria] {
        let mut rt = Runtime::new(
            BubbleState { mode, ..BubbleState::default() },
            bubble_view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.hears_wheel(), "enabled outer still hears wheel ({mode:?})");
        assert!(rt.core().has_magnify_or_rotate(100.0, 100.0), "enabled outer still claims magnify/rotate ({mode:?})");

        rt.wheel_event(WheelEvent::new(0.0, -24.0).at(100.0, 100.0));
        rt.magnify_event(MagnifyEvent::new(0.25).at(100.0, 100.0));
        rt.rotate_event(RotateEvent::new(15.0).at(100.0, 100.0));
        rt.smart_magnify(100.0, 100.0);
        rt.button_down(100.0, 100.0, PointerButton::Back);
        rt.button_up(100.0, 100.0, PointerButton::Back);
        rt.button_down(100.0, 100.0, PointerButton::Middle);
        rt.button_up(100.0, 100.0, PointerButton::Middle);
        rt.frame(0.0);

        rt.secondary_down(100.0, 100.0);
        rt.pointer_move(130.0, 100.0);
        rt.secondary_up(130.0, 100.0);
        rt.frame(0.0);

        rt.touch(1, TouchPhase::Started, 100.0, 100.0, 0.0);
        rt.touch(1, TouchPhase::Ended, 100.0, 100.0, 0.02);
        rt.frame(0.0);

        assert_eq!(rt.state.inner_wheel, 0, "inner wheel blocked ({mode:?})");
        assert_eq!(rt.state.outer_wheel, 1, "outer wheel receives ({mode:?})");
        assert_eq!(rt.state.inner_magnify, 0, "inner magnify blocked ({mode:?})");
        assert_eq!(rt.state.outer_magnify, 1, "outer magnify receives ({mode:?})");
        assert_eq!(rt.state.inner_rotate, 0, "inner rotate blocked ({mode:?})");
        assert_eq!(rt.state.outer_rotate, 1, "outer rotate receives ({mode:?})");
        assert_eq!(rt.state.inner_smart, 0, "inner smart_magnify blocked ({mode:?})");
        assert_eq!(rt.state.outer_smart, 1, "outer smart_magnify receives ({mode:?})");
        assert_eq!(rt.state.inner_button, 0, "inner button blocked ({mode:?})");
        assert_eq!(rt.state.outer_button, 1, "outer button receives ({mode:?})");
        assert_eq!(rt.state.inner_middle, 0, "inner middle_press blocked ({mode:?})");
        assert_eq!(rt.state.outer_middle, 1, "outer middle_press receives ({mode:?})");
        assert!(rt.state.inner_sec_drag.is_empty(), "inner secondary drag blocked ({mode:?})");
        assert_eq!(rt.state.outer_sec_drag.first(), Some(&Phase::Down), "outer secondary drag starts ({mode:?})");
        assert_eq!(rt.state.outer_sec_drag.last(), Some(&Phase::Up), "outer secondary drag ends ({mode:?})");
        assert!(rt.state.inner_touch.is_empty(), "inner raw touch blocked ({mode:?})");
        assert_eq!(rt.state.outer_touch, vec![TouchPhase::Started, TouchPhase::Ended], "outer touch receives ({mode:?})");
    }

    // When only disabled nodes carry wheel/magnify/rotate handlers, queries return false.
    fn disabled_only(_: &(), _: &mut Cx<()>) -> El {
        el().key("only")
            .size(200.0, 200.0)
            .disabled(true)
            .on_wheel(|_: &mut (), _, _| true)
            .on_magnify(|_: &mut (), _, _| true)
            .on_rotate(|_: &mut (), _, _| true)
    }
    let mut only = Runtime::new((), disabled_only, (200.0, 200.0), Env::new(true, 1.0));
    only.frame(0.0);
    assert!(!only.hears_wheel());
    assert!(!only.core().has_magnify_or_rotate(100.0, 100.0));
}

#[test]
fn aria_disabled_primary_click_preserves_focus_without_holding_press_or_drag() {
    #[derive(Default)]
    struct S {
        presses: usize,
        drags: Vec<Phase>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().key("root").w_full().h_full().child(
            el().key("aria-btn")
                .size(120.0, 60.0)
                .focusable(true)
                .aria_disabled(true)
                .on_press(|s: &mut S| s.presses += 1)
                .on_drag(|s: &mut S, d: &mut Drag, _| s.drags.push(d.phase)),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(40.0, 30.0);
    assert!(!rt.pointer.press.is_held(), "aria_disabled must not hold Press::Held");
    rt.pointer_move(90.0, 30.0);
    rt.pointer_up(90.0, 30.0);
    rt.frame(0.0);
    assert_eq!(rt.kbd.focus.path(), Some("root/aria-btn"), "aria_disabled must remain focusable");
    assert_eq!(rt.state.presses, 0, "aria_disabled must not fire on_press");
    assert!(rt.state.drags.is_empty(), "aria_disabled must not start on_drag");
}

#[test]
fn mid_gesture_disable_cancels_drag_repeat_secondary_drag_raw_touch_and_held_press() {
    // 1. Primary drag + armed drag_repeat_after cancelled on mid-drag disable.
    #[derive(Default)]
    struct DragState {
        disabled: bool,
        events: Vec<(Phase, bool, bool)>,
    }
    fn drag_view(s: &DragState, _: &mut Cx<DragState>) -> El {
        el().key("drag")
            .size(200.0, 200.0)
            .disabled(s.disabled)
            .pointer_buttons([PointerButton::Secondary])
            .on_drag(|s: &mut DragState, d: &mut Drag, tx: &mut Tx| {
                s.events.push((d.phase, d.cancelled(), tx.drag_repeat()));
                if d.phase == Phase::Down {
                    tx.drag_repeat_after(Duration::from_millis(20));
                }
            })
    }

    let mut rt = Runtime::new(DragState::default(), drag_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.events, vec![(Phase::Down, false, false)]);
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.events.last(),
        Some(&(Phase::Up, true, false)),
        "mid-drag disable must emit cancelled Phase::Up"
    );
    let len = rt.state.events.len();
    rt.frame(0.1);
    rt.pointer_move(110.0, 50.0);
    rt.pointer_up(110.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.events.len(), len, "no repeat or trailing move/up after mid-drag disable");

    // 2. Secondary drag cancelled on mid-drag disable.
    let mut rt_sec = Runtime::new(DragState::default(), drag_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_sec.frame(0.0);
    rt_sec.secondary_down(50.0, 50.0);
    rt_sec.pointer_move(80.0, 50.0);
    rt_sec.frame(0.0);
    rt_sec.update(|s, _| s.disabled = true);
    rt_sec.frame(0.0);
    rt_sec.frame(0.0);
    assert_eq!(
        rt_sec.state.events.last(),
        Some(&(Phase::Up, true, false)),
        "mid-gesture disable must cancel active secondary drag"
    );

    // 3. Raw on_touch emits TouchPhase::Cancelled on mid-touch disable.
    #[derive(Default)]
    struct TouchState {
        disabled: bool,
        phases: Vec<TouchPhase>,
    }
    fn touch_view(s: &TouchState, _: &mut Cx<TouchState>) -> El {
        col().key("wrap").size(200.0, 200.0).disabled(s.disabled).child(
            el().key("pad").size(200.0, 200.0).on_touch(|s: &mut TouchState, ev: TouchEvent, _| {
                s.phases.push(ev.phase);
                true
            }),
        )
    }
    let mut rt_touch = Runtime::new(TouchState::default(), touch_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_touch.frame(0.0);
    rt_touch.touch(7, TouchPhase::Started, 60.0, 60.0, 0.0);
    rt_touch.frame(0.0);
    assert_eq!(rt_touch.state.phases, vec![TouchPhase::Started]);
    rt_touch.update(|s, _| s.disabled = true);
    rt_touch.frame(0.0);
    rt_touch.frame(0.0);
    assert_eq!(rt_touch.state.phases, vec![TouchPhase::Started, TouchPhase::Cancelled]);
    rt_touch.touch(7, TouchPhase::Moved, 90.0, 60.0, 0.02);
    rt_touch.touch(7, TouchPhase::Ended, 90.0, 60.0, 0.04);
    rt_touch.frame(0.0);
    assert_eq!(rt_touch.state.phases.len(), 2, "cancelled raw touch ignores trailing events");

    // 4. Held non-drag on_press drops Press::Held on mid-press disable so release never clicks.
    #[derive(Default)]
    struct PressState {
        disabled: bool,
        presses: usize,
    }
    fn press_view(s: &PressState, _: &mut Cx<PressState>) -> El {
        el().key("btn")
            .size(120.0, 60.0)
            .disabled(s.disabled)
            .on_press(|s: &mut PressState| s.presses += 1)
    }
    let mut rt_press = Runtime::new(PressState::default(), press_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_press.frame(0.0);
    rt_press.pointer_down(40.0, 30.0);
    assert!(rt_press.pointer.press.is_held());
    rt_press.update(|s, _| s.disabled = true);
    rt_press.frame(0.0);
    assert!(!rt_press.pointer.press.is_held(), "mid-press disable must drop held non-drag press");
    rt_press.pointer_up(40.0, 30.0);
    rt_press.frame(0.0);
    assert_eq!(rt_press.state.presses, 0, "disabled held press must not click on release");
}
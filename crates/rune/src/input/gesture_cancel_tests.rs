use winit::dpi::PhysicalPosition;
use winit::event::{MouseScrollDelta, TouchPhase as WinitTouchPhase};
use winit::keyboard::ModifiersState;

use super::*;
use crate::{
    Cx, El, Env, GesturePhase, MagnifyEvent, RotateEvent, Runtime, ScrollPos, ScrollSpec,
    TouchPhase, WheelEvent, col, el,
};

#[test]
fn gesture_event_cancelled_defaults_false_and_builder_sets_true() {
    let w_default = WheelEvent::new(0.0, 0.0).phase(GesturePhase::Ended);
    assert!(!w_default.cancelled);
    let w_cancel = w_default.cancelled(true);
    assert_eq!(w_cancel.phase, GesturePhase::Ended);
    assert!(w_cancel.cancelled);
    assert!(!w_cancel.cancelled(false).cancelled);

    let m_default = MagnifyEvent::new(0.0).phase(GesturePhase::Ended);
    assert!(!m_default.cancelled);
    let m_cancel = m_default.cancelled(true);
    assert_eq!(m_cancel.phase, GesturePhase::Ended);
    assert!(m_cancel.cancelled);

    let r_default = RotateEvent::new(0.0).phase(GesturePhase::Ended);
    assert!(!r_default.cancelled);
    let r_cancel = r_default.cancelled(true);
    assert_eq!(r_cancel.phase, GesturePhase::Ended);
    assert!(r_cancel.cancelled);

    // Exhaustive match on GesturePhase stays 3 variants (Began | Moved | Ended).
    let label = |p: GesturePhase| match p {
        GesturePhase::Began => "began",
        GesturePhase::Moved => "moved",
        GesturePhase::Ended => "ended",
    };
    assert_eq!(label(w_cancel.phase), "ended");
}

#[test]
fn gesture_step_distinguishes_ended_from_cancelled() {
    assert_eq!(gesture_step(WinitTouchPhase::Started), (GesturePhase::Began, false));
    assert_eq!(gesture_step(WinitTouchPhase::Moved), (GesturePhase::Moved, false));
    assert_eq!(gesture_step(WinitTouchPhase::Ended), (GesturePhase::Ended, false));
    assert_eq!(gesture_step(WinitTouchPhase::Cancelled), (GesturePhase::Ended, true));
    assert_eq!(gesture_phase(WinitTouchPhase::Cancelled), GesturePhase::Ended);
}

#[test]
fn wheel_pinch_rotate_winit_cancelled_sets_flag_while_normal_lift_does_not() {
    #[derive(Default)]
    struct S {
        wheels: Vec<(GesturePhase, bool, f32)>,
        magnifies: Vec<(GesturePhase, bool, f32)>,
        rotates: Vec<(GesturePhase, bool, f32)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(200.0, 200.0)
            .hit()
            .on_wheel(|s: &mut S, ev, _| {
                s.wheels.push((ev.phase, ev.cancelled, ev.dx));
                true
            })
            .on_magnify(|s: &mut S, ev, _| {
                s.magnifies.push((ev.phase, ev.cancelled, ev.delta));
                true
            })
            .on_rotate(|s: &mut S, ev, _| {
                s.rotates.push((ev.phase, ev.cancelled, ev.degrees));
                true
            })
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    let send_wheel = |rt: &mut Runtime<S>, dx: f64, tp: WinitTouchPhase| {
        let (phase, cancelled) = gesture_step(tp);
        wheel_step(
            rt.core_mut(),
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(dx, 0.0)),
            phase,
            cancelled,
            1.0,
            ModifiersState::empty(),
        );
    };

    // Wheel: cancelled gesture delivers (Ended, true); subsequent normal gesture delivers (Ended, false).
    send_wheel(&mut rt, 0.0, WinitTouchPhase::Started);
    send_wheel(&mut rt, -50.0, WinitTouchPhase::Moved);
    send_wheel(&mut rt, 0.0, WinitTouchPhase::Cancelled);
    rt.frame(0.016);
    send_wheel(&mut rt, 0.0, WinitTouchPhase::Started);
    send_wheel(&mut rt, -50.0, WinitTouchPhase::Moved);
    send_wheel(&mut rt, 0.0, WinitTouchPhase::Ended);
    rt.frame(0.016);

    assert_eq!(
        rt.state.wheels,
        vec![
            (GesturePhase::Began, false, 0.0),
            (GesturePhase::Moved, false, -50.0),
            (GesturePhase::Ended, true, 0.0),
            (GesturePhase::Began, false, 0.0),
            (GesturePhase::Moved, false, -50.0),
            (GesturePhase::Ended, false, 0.0),
        ]
    );

    // Pinch: cancelled gesture delivers (Ended, true) and releases ownership for the next lift.
    for (d, tp) in [
        (0.0, WinitTouchPhase::Started),
        (0.25, WinitTouchPhase::Moved),
        (0.0, WinitTouchPhase::Cancelled),
        (0.0, WinitTouchPhase::Started),
        (0.1, WinitTouchPhase::Moved),
        (0.0, WinitTouchPhase::Ended),
    ] {
        let (phase, cancelled) = gesture_step(tp);
        assert!(magnify(rt.core_mut(), d, phase, cancelled));
    }
    rt.frame(0.016);
    assert_eq!(
        rt.state.magnifies,
        vec![
            (GesturePhase::Began, false, 0.0),
            (GesturePhase::Moved, false, 0.25),
            (GesturePhase::Ended, true, 0.0),
            (GesturePhase::Began, false, 0.0),
            (GesturePhase::Moved, false, 0.1),
            (GesturePhase::Ended, false, 0.0),
        ]
    );

    // Rotation: cancelled gesture delivers (Ended, true) and normal lift delivers (Ended, false).
    for (deg, tp) in [
        (0.0, WinitTouchPhase::Started),
        (12.0, WinitTouchPhase::Moved),
        (0.0, WinitTouchPhase::Cancelled),
        (0.0, WinitTouchPhase::Started),
        (-8.0, WinitTouchPhase::Moved),
        (0.0, WinitTouchPhase::Ended),
    ] {
        let (phase, cancelled) = gesture_step(tp);
        assert!(rotate(rt.core_mut(), deg, phase, cancelled));
    }
    rt.frame(0.016);
    assert_eq!(
        rt.state.rotates,
        vec![
            (GesturePhase::Began, false, 0.0),
            (GesturePhase::Moved, false, 12.0),
            (GesturePhase::Ended, true, 0.0),
            (GesturePhase::Began, false, 0.0),
            (GesturePhase::Moved, false, -8.0),
            (GesturePhase::Ended, false, 0.0),
        ]
    );
}

#[test]
fn cancelled_two_finger_touch_pan_pinch_and_rotate_set_cancelled_flag() {
    #[derive(Default)]
    struct S {
        wheels: Vec<(GesturePhase, bool, bool)>,
        magnifies: Vec<(GesturePhase, bool)>,
        rotates: Vec<(GesturePhase, bool)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(400.0, 400.0)
            .hit()
            .on_wheel(|s: &mut S, ev, _| {
                s.wheels.push((ev.phase, ev.touch, ev.cancelled));
                true
            })
            .on_magnify(|s: &mut S, ev, _| {
                s.magnifies.push((ev.phase, ev.cancelled));
                true
            })
            .on_rotate(|s: &mut S, ev, _| {
                s.rotates.push((ev.phase, ev.cancelled));
                true
            })
    }

    let run = |end_phase: TouchPhase| -> S {
        let mut rt = Runtime::new(S::default(), view, (400.0, 400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        // Two fingers down at (120, 200) and (200, 200) -> mid (160, 200), span 80, angle 0.
        rt.touch(1, TouchPhase::Started, 120.0, 200.0, 0.0);
        rt.touch(2, TouchPhase::Started, 200.0, 200.0, 0.01);
        // Move both fingers past pan slop (>8 pt), span slop (>8 pt), and rotate slop (>5 deg).
        rt.touch(1, TouchPhase::Moved, 150.0, 230.0, 0.02);
        rt.touch(2, TouchPhase::Moved, 260.0, 140.0, 0.03);
        rt.touch(1, end_phase, 150.0, 230.0, 0.04);
        rt.touch(2, end_phase, 260.0, 140.0, 0.05);
        rt.frame(0.016);
        rt.state
    };

    let cancelled = run(TouchPhase::Cancelled);
    assert_eq!(cancelled.wheels.last(), Some(&(GesturePhase::Ended, true, true)));
    assert!(cancelled.wheels[..cancelled.wheels.len() - 1].iter().all(|&(_, t, c)| t && !c));
    assert_eq!(cancelled.magnifies.last(), Some(&(GesturePhase::Ended, true)));
    assert!(cancelled.magnifies[..cancelled.magnifies.len() - 1].iter().all(|&(_, c)| !c));
    assert_eq!(cancelled.rotates.last(), Some(&(GesturePhase::Ended, true)));
    assert!(cancelled.rotates[..cancelled.rotates.len() - 1].iter().all(|&(_, c)| !c));

    let ended = run(TouchPhase::Ended);
    assert_eq!(ended.wheels.last(), Some(&(GesturePhase::Ended, true, false)));
    assert_eq!(ended.magnifies.last(), Some(&(GesturePhase::Ended, false)));
    assert_eq!(ended.rotates.last(), Some(&(GesturePhase::Ended, false)));
}

#[test]
fn cancelled_os_momentum_gesture_does_not_classify_next_began_as_momentum() {
    #[derive(Default)]
    struct S {
        seen: Vec<(GesturePhase, bool, bool)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(200.0, 200.0)
            .hit()
            .on_wheel(|s: &mut S, ev, _| {
                s.seen.push((ev.phase, ev.momentum, ev.cancelled));
                true
            })
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(false); // macOS OS-momentum path
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // 1. Cancelled gesture followed immediately by Began within MOMENTUM_GAP is NOT momentum.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.wheel_event(WheelEvent::new(-40.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Ended).cancelled(true).precise(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.wheel_event(WheelEvent::new(-20.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Moved).precise(true));
    // 2. Normal lift followed immediately by Began within MOMENTUM_GAP IS momentum.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Ended).precise(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    // 3. Interrupting that momentum preserves both momentum == true and cancelled == true.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Ended).cancelled(true).precise(true));
    rt.frame(0.016);

    assert_eq!(
        rt.state.seen,
        vec![
            (GesturePhase::Began, false, false),
            (GesturePhase::Moved, false, false),
            (GesturePhase::Ended, false, true),
            (GesturePhase::Began, false, false),
            (GesturePhase::Moved, false, false),
            (GesturePhase::Ended, false, false),
            (GesturePhase::Began, true, false),
            (GesturePhase::Ended, true, true),
        ]
    );
}

#[test]
fn pointerless_cancelled_wheel_core_clears_momentum_bridge() {
    #[derive(Default)]
    struct S {
        seen: Vec<(GesturePhase, bool, bool)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(200.0, 200.0)
            .hit()
            .on_wheel(|s: &mut S, ev, _| {
                s.seen.push((ev.phase, ev.momentum, ev.cancelled));
                true
            })
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.wheel_event(WheelEvent::new(-30.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.pointer_leave();

    let (phase, cancelled) = gesture_step(WinitTouchPhase::Cancelled);
    let outcome = wheel_from_delta_with_cancel(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
        phase,
        cancelled,
        1.0,
        crate::Mods::default(),
    );
    assert_eq!(outcome, WheelOutcome::Scrolled);

    let ignored = wheel_from_delta_with_cancel(
        rt.core_mut(),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -10.0)),
        GesturePhase::Moved,
        false,
        1.0,
        crate::Mods::default(),
    );
    assert_eq!(ignored, WheelOutcome::Ignored);

    // Directly verify wheel_cancelled() suppresses the OS-momentum bridge on an active gesture.
    rt.pointer_move(100.0, 100.0);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.wheel_event(WheelEvent::new(-30.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.core_mut().wheel_cancelled();
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.frame(0.016);

    assert_eq!(rt.state.seen.last(), Some(&(GesturePhase::Began, false, false)));
}

#[test]
fn cancelled_synthesized_trackpad_scroll_stops_without_momentum_fling() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct S {
        y: Rc<Cell<f32>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let y = s.y.clone();
        col().size(300.0, 300.0).child(
            col()
                .key("list")
                .size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_scroll_offset(move |pos: ScrollPos| y.set(pos.offset[1]))
                .child(el().w_full().h(3000.0)),
        )
    }

    let run = |cancelled: bool| -> (f32, f32) {
        let y = Rc::new(Cell::new(0.0));
        let mut rt = Runtime::new(S { y: y.clone() }, view, (300.0, 300.0), Env::new(true, 1.0));
        rt.set_trackpad_momentum(true);
        rt.frame(0.0);
        rt.pointer_move(150.0, 150.0);
        rt.wheel_event(WheelEvent::new(0.0, -40.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
        rt.frame(1.0 / 60.0);
        for _ in 0..3 {
            rt.wheel_event(WheelEvent::new(0.0, -40.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
            rt.frame(1.0 / 60.0);
        }
        let at_end = y.get();
        rt.wheel_event(
            WheelEvent::new(0.0, 0.0)
                .at(150.0, 150.0)
                .phase(GesturePhase::Ended)
                .cancelled(cancelled)
                .precise(true),
        );
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
        (at_end, y.get())
    };

    let (cancel_at_end, cancel_after) = run(true);
    let (lift_at_end, lift_after) = run(false);
    assert!(
        cancel_at_end > 100.0 && (cancel_after - cancel_at_end).abs() < 1e-3,
        "cancelled trackpad gesture must not fling (at_end={cancel_at_end}, after={cancel_after})"
    );
    assert!(
        lift_after > lift_at_end + 10.0,
        "normal trackpad lift should still coast with momentum (at_end={lift_at_end}, after={lift_after})"
    );
}

#[test]
fn wheel_step_with_meta_forwards_explicit_momentum_and_pointerless_began() {
    fn view(_: &Vec<(GesturePhase, bool)>, _: &mut Cx<Vec<(GesturePhase, bool)>>) -> El {
        el().size(200.0, 200.0).hit().on_wheel(|seen: &mut Vec<(GesturePhase, bool)>, ev, _| {
            seen.push((ev.phase, ev.momentum));
            true
        })
    }

    let send = |rt: &mut Runtime<Vec<(GesturePhase, bool)>>, dx: f64, phase: GesturePhase, momentum: Option<bool>| {
        wheel_step_with_meta(
            rt.core_mut(),
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(dx, 0.0)),
            winit::event::MouseScrollSource::Unknown,
            phase,
            false,
            1.0,
            ModifiersState::empty(),
            None,
            momentum,
        );
    };

    let mut rt = Runtime::new(Vec::new(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // First swipe ends; quick explicit non-momentum (10 ms) starts a fresh finger run.
    send(&mut rt, -20.0, GesturePhase::Began, Some(false));
    send(&mut rt, 0.0, GesturePhase::Ended, Some(false));
    rt.frame(0.01);
    rt.state.clear();
    send(&mut rt, -20.0, GesturePhase::Began, Some(false));
    send(&mut rt, 0.0, GesturePhase::Ended, Some(false));
    rt.frame(0.01);
    assert_eq!(rt.state, vec![(GesturePhase::Began, false), (GesturePhase::Ended, false)]);

    // Late explicit momentum (150 ms) stays momentum and preserves the run.
    rt.frame(0.15);
    rt.state.clear();
    send(&mut rt, -12.0, GesturePhase::Began, Some(true));
    send(&mut rt, -6.0, GesturePhase::Moved, Some(true));
    send(&mut rt, 0.0, GesturePhase::Ended, Some(true));
    rt.frame(0.01);
    assert_eq!(
        rt.state,
        vec![(GesturePhase::Began, true), (GesturePhase::Moved, true), (GesturePhase::Ended, true)]
    );

    // Pointer-less Began honors explicit momentum instead of the 50 ms gap.
    send(&mut rt, -20.0, GesturePhase::Began, Some(false));
    send(&mut rt, 0.0, GesturePhase::Ended, Some(false));
    rt.frame(0.01);
    rt.pointer_leave();
    send(&mut rt, 0.0, GesturePhase::Began, Some(false));
    assert!(!rt.scroll.wheel_momentum());
    send(&mut rt, 0.0, GesturePhase::Ended, Some(false));
    rt.frame(0.15);
    send(&mut rt, 0.0, GesturePhase::Began, Some(true));
    assert!(rt.scroll.wheel_momentum());
}

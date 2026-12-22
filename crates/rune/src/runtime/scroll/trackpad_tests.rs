use super::*;
use crate::el::{col, el, row};
use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind, line_delta_is_notch, wheel_core};
use crate::platform::layer_shell_machine::pointer as ls_pointer;
use crate::{Cx, El, Env, GesturePhase, Mods, Runtime, ScrollPos, ScrollSource, ScrollSpec, WheelEvent};
use std::cell::RefCell;
use std::rc::Rc;
use winit::event::MouseScrollDelta;

const DT: f64 = 1.0 / 60.0;

fn run_step(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect("missing scroll node").id;
    let st = &rt.scroll.scrolls[&id];
    (st.offset, st.x.offset)
}

fn scroll_max<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect("missing scroll node").id;
    let st = &rt.scroll.scrolls[&id];
    (st.max, st.x.max)
}

fn scroll_pinned<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect("missing scroll node").id;
    rt.scroll.scrolls[&id].pinned()
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    for i in 1..=max_frames {
        if !rt.frame(DT) {
            return i;
        }
    }
    panic!("scroll never settled within {max_frames} frames");
}

fn list_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(300.0, 300.0).child(
        col().key("list").size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(3000.0)),
    )
}

fn trackpad_rt() -> Runtime<()> {
    let mut rt = Runtime::new((), list_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    rt
}

#[test]
fn state_machine_velocity_over_window_and_hold_timeout() {
    let id = NodeId(7);
    let mut state = State::Idle;
    assert_eq!(run_step(&mut state, Event::Began { now: 0.0 }), vec![Effect::Catch]);
    assert_eq!(
        run_step(&mut state, Event::Delta { id, horizontal: false, delta: -40.0, now: 0.0 }),
        vec![Effect::StartPan { id, horizontal: false }, Effect::Pan { id, horizontal: false, travel: -40.0 }],
    );
    for step_i in 1..=3 {
        let t = step_i as f64 * 0.016;
        let effects = run_step(&mut state, Event::Delta { id, horizontal: false, delta: -40.0, now: t });
        assert_eq!(effects, vec![Effect::Pan { id, horizontal: false, travel: -40.0 * (step_i + 1) as f32 }]);
    }
    // Lift 16 ms after last move: speed is (-160 - -40) / 0.048 = -2500 pt/s.
    let end = run_step(&mut state, Event::Ended { now: 0.064 });
    assert_eq!(state, State::Idle);
    match end.as_slice() {
        [Effect::End { id: eid, horizontal: false, velocity }] => {
            assert_eq!(*eid, id);
            assert!((*velocity + 2500.0).abs() < 1.0, "expected ~-2500 pt/s, got {velocity}");
        }
        other => panic!("unexpected end effects: {other:?}"),
    }

    // Resting >= 100 ms before lift produces zero velocity.
    run_step(&mut state, Event::Began { now: 1.0 });
    run_step(&mut state, Event::Delta { id, horizontal: false, delta: -40.0, now: 1.0 });
    run_step(&mut state, Event::Delta { id, horizontal: false, delta: -40.0, now: 1.016 });
    let held_end = run_step(&mut state, Event::Ended { now: 1.120 });
    assert_eq!(held_end, vec![Effect::End { id, horizontal: false, velocity: 0.0 }]);
}

#[test]
fn state_machine_direction_reversal_slow_nudge_and_zero_dt_safety() {
    let id = NodeId(3);
    let mut state = State::Idle;
    // Reversing direction mid-swipe flings in the final direction.
    run_step(&mut state, Event::Began { now: 0.0 });
    run_step(&mut state, Event::Delta { id, horizontal: false, delta: -40.0, now: 0.0 });
    run_step(&mut state, Event::Delta { id, horizontal: false, delta: -40.0, now: 0.016 });
    run_step(&mut state, Event::Delta { id, horizontal: false, delta: 20.0, now: 0.032 });
    run_step(&mut state, Event::Delta { id, horizontal: false, delta: 20.0, now: 0.048 });
    match run_step(&mut state, Event::Ended { now: 0.056 }).as_slice() {
        [Effect::End { velocity, .. }] => assert!(*velocity > 1000.0, "expected positive reversed velocity, got {velocity}"),
        other => panic!("unexpected effects: {other:?}"),
    }

    // Same-timestamp events (dt == 0) never divide by zero or produce NaN.
    run_step(&mut state, Event::Began { now: 2.0 });
    run_step(&mut state, Event::Delta { id, horizontal: false, delta: -50.0, now: 2.0 });
    assert_eq!(run_step(&mut state, Event::Ended { now: 2.0 }), vec![Effect::End { id, horizontal: false, velocity: 0.0 }]);

    // Slow positioning below MIN_COAST_VELOCITY releases with 0 velocity.
    run_step(&mut state, Event::Began { now: 3.0 });
    run_step(&mut state, Event::Delta { id, horizontal: false, delta: -0.3, now: 3.0 });
    run_step(&mut state, Event::Delta { id, horizontal: false, delta: -0.3, now: 3.016 });
    assert_eq!(run_step(&mut state, Event::Ended { now: 3.020 }), vec![Effect::End { id, horizontal: false, velocity: 0.0 }]);
}

#[test]
fn state_machine_catch_release_and_lost_transitions() {
    let id = NodeId(9);
    let mut state = State::Idle;
    assert_eq!(run_step(&mut state, Event::Began { now: 0.0 }), vec![Effect::Catch]);
    assert_eq!(run_step(&mut state, Event::Ended { now: 0.01 }), vec![Effect::ReleaseCatch]);
    assert_eq!(state, State::Idle);

    run_step(&mut state, Event::Began { now: 1.0 });
    run_step(&mut state, Event::Delta { id, horizontal: true, delta: 24.0, now: 1.0 });
    assert_eq!(run_step(&mut state, Event::Lost), vec![Effect::End { id, horizontal: true, velocity: 0.0 }]);
    assert_eq!(state, State::Idle);
}

#[test]
fn inv_rubber_band_round_trips_top_bottom_and_clamps_extremes() {
    let forward = |to: f64, max: f64| {
        let edge = to.clamp(0.0, max);
        let over = to - edge;
        edge + over * RUBBER_COEFF / (1.0 + over.abs() * RUBBER_COEFF / RUBBER_DIM)
    };
    for (to, max) in [(-144.0, 500.0), (-20.0, 500.0), (0.0, 500.0), (250.0, 500.0), (644.0, 500.0)] {
        let pulled = forward(to, max);
        let back = inv_rubber_band(pulled, max);
        assert!((back - to).abs() < 1e-6, "round trip mismatch for to={to}: pulled={pulled}, back={back}");
    }
    // Extreme out-of-range offsets remain finite.
    assert!(inv_rubber_band(-1000.0, 500.0).is_finite());
    assert!(inv_rubber_band(2000.0, 500.0).is_finite());
}

#[test]
fn linux_discrete_wheel_notches_glide_and_respect_reduced_motion() {
    let mut rt = trackpad_rt();
    // Regular Linux window: LineDelta(0, -1) -> 120 pt notch via WheelCurve.
    let delta = MouseScrollDelta::LineDelta(0.0, -1.0);
    let notch = line_delta_is_notch(delta, false, true);
    assert!(notch, "whole Linux LineDelta must be classified as a notch");
    wheel_core(rt.core_mut(), WheelInput {
        dx: 0.0, dy: -120.0, ticks: CompactOptF32::some(-1.0), ticks_x: CompactOptF32::some(0.0), unrouted_dy: None, page: false, mods: Mods::default(),
        phase: GesturePhase::Moved, cancelled: false, precise: false, notch, pinch: true, source: WheelSourceKind::Unknown,
    });
    assert!(rt.frame(DT), "first frame after notch starts glide");
    let first = scroll_offset(&rt, "list").0;
    assert!(first > 0.0 && first < 120.0, "Chromium curve moves on frame 0: {first}");
    assert!(rt.frame(DT), "second frame steps mid-glide");
    let mid = scroll_offset(&rt, "list").0;
    assert!(mid > first && mid < 120.0, "notch must glide instead of jumping in one frame: {mid}");
    settle(&mut rt, 30);
    assert!((scroll_offset(&rt, "list").0 - 120.0).abs() < 1e-3);

    // Layer-shell Wayland discrete / value120 wheel notches also glide smoothly.
    let mut ls = ls_pointer::State::default();
    let _ = ls_pointer::step(&mut ls, ls_pointer::Event::AxisSource(ls_pointer::AxisSource::Wheel));
    let _ = ls_pointer::step(&mut ls, ls_pointer::Event::AxisValue120 { axis: ls_pointer::Axis::Vertical, value120: 120 });
    let effects = ls_pointer::step(&mut ls, ls_pointer::Event::Frame { mods: Mods::default(), framed: true });
    let ls_pointer::Effect::Wheel(w) = effects.into_iter().next().expect("layer-shell wheel");
    assert!(w.notch && !w.precise && (w.dy + 120.0).abs() < 1e-3);
    wheel_core(rt.core_mut(), w);
    assert!(rt.frame(DT));
    assert!(rt.frame(DT));
    let mid2 = scroll_offset(&rt, "list").0;
    assert!(mid2 > 120.0 && mid2 < 240.0, "layer-shell value120 notch must glide: {mid2}");
    settle(&mut rt, 30);
    assert!((scroll_offset(&rt, "list").0 - 240.0).abs() < 1e-3);

    // Reduced motion jumps the full notch distance immediately.
    rt.set_system_reduced_motion(true);
    wheel_core(rt.core_mut(), WheelInput {
        dx: 0.0, dy: -120.0, ticks: CompactOptF32::some(-1.0), ticks_x: CompactOptF32::some(0.0), unrouted_dy: None, page: false, mods: Mods::default(),
        phase: GesturePhase::Moved, cancelled: false, precise: false, notch: true, pinch: true, source: WheelSourceKind::Unknown,
    });
    assert!(!rt.frame(DT), "reduced motion must not animate wheel glide");
    assert!((scroll_offset(&rt, "list").0 - 360.0).abs() < 1e-3);
}

#[test]
fn trackpad_swipe_coasts_on_lift_and_settles_idle() {
    struct S { log: Rc<RefCell<Vec<ScrollSource>>> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let log = s.log.clone();
        col().size(300.0, 300.0).child(
            col().key("list").size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_scroll_offset(move |pos: ScrollPos| log.borrow_mut().push(pos.source))
                .child(el().w_full().h(3000.0)),
        )
    }
    let sources = Rc::new(RefCell::new(Vec::<ScrollSource>::new()));
    let mut rt = Runtime::new(S { log: sources.clone() }, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    sources.borrow_mut().clear();

    // 160 pt swipe up over 48 ms (4 deltas of -40 pt at 16 ms intervals), then lift.
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert!(!rt.frame(DT), "while fingers hold, no coast loop runs");
    for _ in 0..3 {
        rt.wheel_event(WheelEvent::new(0.0, -40.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
        assert!(!rt.frame(DT));
    }
    assert!((scroll_offset(&rt, "list").0 - 160.0).abs() < 1e-3);
    assert!(sources.borrow().contains(&ScrollSource::Direct));

    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(DT), "lift with velocity must start momentum coast");
    let after_first = scroll_offset(&rt, "list").0;
    assert!(after_first > 160.0, "must coast past lift offset: {after_first}");

    let frames = settle(&mut rt, 400);
    let final_y = scroll_offset(&rt, "list").0;
    assert!(frames > 10 && final_y > 1000.0 && final_y < 1800.0, "expected natural coast ~1400 pt, got {final_y} in {frames} frames");
    assert!(sources.borrow().contains(&ScrollSource::Momentum));
    assert!(!rt.frame(DT), "must stay idle after settling");
}

#[test]
fn trackpad_pull_past_top_and_bottom_rubber_bands_holds_and_rebounds() {
    struct S { log: Rc<RefCell<Vec<ScrollSource>>> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let log = s.log.clone();
        col().size(300.0, 300.0).child(
            col().key("list").size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_scroll_offset(move |pos: ScrollPos| log.borrow_mut().push(pos.source))
                .child(el().w_full().h(900.0)),
        )
    }
    let sources = Rc::new(RefCell::new(Vec::<ScrollSource>::new()));
    let mut rt = Runtime::new(S { log: sources.clone() }, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    let max = scroll_max(&rt, "list").0;
    assert_eq!(max, 600.0);

    // Pull 144 pt down at the top: rubber-bands to ~-62.7 pt and holds while fingers rest.
    rt.wheel_event(WheelEvent::new(0.0, 48.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 48.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 48.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    let pulled = scroll_offset(&rt, "list").0;
    assert!(pulled < -55.0 && pulled > -70.0, "expected rubber-band near -62.7 pt, got {pulled}");

    // Rest fingers 150 ms: offset stays held at pulled position without drifting back.
    for _ in 0..9 { assert!(!rt.frame(DT)); }
    assert!((scroll_offset(&rt, "list").0 - pulled).abs() < 1e-3, "overscroll must hold while fingers rest");

    // Lift: springs smoothly back to 0.0 with EdgeReturn and settles idle.
    sources.borrow_mut().clear();
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(DT), "lifting from overscroll must rebound");
    let mid = scroll_offset(&rt, "list").0;
    assert!(mid > pulled && mid < 0.0, "expected partial rebound in ({pulled}, 0), got {mid}");
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    assert!(sources.borrow().contains(&ScrollSource::EdgeReturn));

    // Scroll to bottom and pull past bottom end: rubber-bands past max and rebounds to max.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 600.0));
    rt.frame(DT);
    assert_eq!(scroll_offset(&rt, "list").0, 600.0);
    rt.wheel_event(WheelEvent::new(0.0, -72.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -72.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    let past_bottom = scroll_offset(&rt, "list").0;
    assert!(past_bottom > 655.0 && past_bottom < 670.0, "expected bottom overscroll ~662.7 pt, got {past_bottom}");
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "list").0, 600.0);
}

#[test]
fn fast_swipe_into_edge_coasts_overshoots_and_settles_at_end() {
    let mut rt = trackpad_rt();
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 300.0));
    rt.frame(DT);

    // Fast swipe back toward top (positive dy decreases offset).
    rt.wheel_event(WheelEvent::new(0.0, 60.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 60.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 60.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));

    let mut min_y = f64::INFINITY;
    for _ in 0..240 {
        let moving = rt.frame(DT);
        min_y = min_y.min(scroll_offset(&rt, "list").0);
        if !moving { break; }
    }
    assert!(min_y < -10.0, "fast coast into top must overshoot elastically, min_y={min_y}");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0, "must settle cleanly at 0.0");
}

#[test]
fn resting_fingers_before_lift_skips_coast_when_in_bounds() {
    let mut rt = trackpad_rt();
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    // Rest 120 ms before lifting.
    rt.frame(0.12);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt.frame(DT), "lifting after resting >= 100 ms must not coast");
    assert!((scroll_offset(&rt, "list").0 - 80.0).abs() < 1e-3);
}

#[test]
fn horizontal_trackpad_swipe_coasts_and_rubber_bands_at_ends() {
    fn hview(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            row().key("strip").size(300.0, 200.0).scroll_x().child(el().w(2000.0).h(200.0)),
        )
    }
    let mut rt = Runtime::new((), hview, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 100.0);

    // Pull past left edge (dx > 0 moves content right -> negative x.offset).
    rt.wheel_event(WheelEvent::new(50.0, 0.0).at(150.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(50.0, 0.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    assert!(scroll_offset(&rt, "strip").1 < -30.0, "must rubber-band past left edge");
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 100.0).phase(GesturePhase::Ended).precise(true));
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "strip").1, 0.0);

    // Fast horizontal swipe right (dx < 0 increases x.offset) coasts on lift.
    rt.wheel_event(WheelEvent::new(-40.0, 0.0).at(150.0, 100.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(-40.0, 0.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(-40.0, 0.0).at(150.0, 100.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 100.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(DT), "horizontal swipe must coast");
    settle(&mut rt, 300);
    assert!(scroll_offset(&rt, "strip").1 > 500.0, "expected horizontal coast > 500 pt, got {}", scroll_offset(&rt, "strip").1);
}

#[test]
fn coasting_interrupts_immediately_on_next_trackpad_pointer_wheel_or_touch() {
    let start_coast = |rt: &mut Runtime<()>| {
        rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
        rt.frame(DT);
        rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
        rt.frame(DT);
        rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
        assert!(rt.frame(DT), "coast must be active");
    };

    // 1. Primary pointer press halts in-bounds coast immediately.
    let mut rt = trackpad_rt();
    start_coast(&mut rt);
    let at_click = scroll_offset(&rt, "list").0;
    rt.pointer_down(150.0, 150.0);
    rt.pointer_up(150.0, 150.0);
    assert!(settle(&mut rt, 10) <= 8, "pointer press halts coast and eases sub-pixel settle");
    assert!((scroll_offset(&rt, "list").0 - at_click).abs() < 1e-6);

    // 2. Next trackpad Began catches coast without jumping, and Ended releases cleanly.
    let mut rt = trackpad_rt();
    start_coast(&mut rt);
    let at_catch = scroll_offset(&rt, "list").0;
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert!(!rt.frame(DT), "Began must catch and hold coasting");
    assert!((scroll_offset(&rt, "list").0 - at_catch).abs() < 1e-6);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(settle(&mut rt, 10) <= 8);

    // 3. Mouse wheel notch mid-coast cancels coast and hands off cleanly to WheelCurve.
    let mut rt = trackpad_rt();
    start_coast(&mut rt);
    let before_notch = scroll_offset(&rt, "list").0;
    wheel_core(rt.core_mut(), WheelInput {
        dx: 0.0, dy: -120.0, ticks: CompactOptF32::some(-1.0), ticks_x: CompactOptF32::some(0.0), unrouted_dy: None, page: false, mods: Mods::default(),
        phase: GesturePhase::Moved, cancelled: false, precise: false, notch: true, pinch: true, source: WheelSourceKind::Unknown,
    });
    settle(&mut rt, 40);
    assert!((scroll_offset(&rt, "list").0 - (before_notch + 120.0)).abs() < 1.0,
        "wheel notch after coast must land at before_notch + 120 ({}), got {}",
        before_notch + 120.0, scroll_offset(&rt, "list").0);

    // 4. Catching a rebounding overscrolled viewport starts panning with zero jump.
    let mut rt = trackpad_rt();
    rt.wheel_event(WheelEvent::new(0.0, 120.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(DT));
    let mid_bounce = scroll_offset(&rt, "list").0;
    assert!(mid_bounce < -5.0);
    rt.wheel_event(WheelEvent::new(0.0, 1.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    let after_catch_pan = scroll_offset(&rt, "list").0;
    assert!((after_catch_pan - mid_bounce).abs() < 2.0, "catching mid-bounce must not jump: {mid_bounce} -> {after_catch_pan}");
}

#[test]
fn reduced_motion_disables_trackpad_coast_rubber_band_and_snaps_mid_coast() {
    let mut rt = trackpad_rt();
    rt.set_system_reduced_motion(true);

    // Pulling past top clamps to 0 with no rubber-band.
    rt.wheel_event(WheelEvent::new(0.0, 100.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    assert_eq!(scroll_offset(&rt, "list").0, 0.0, "reduced motion must not rubber-band");
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt.frame(DT));

    // Fast swipe scrolls 1:1 and stops dead on lift.
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt.frame(DT), "reduced motion must disable trackpad coast");
    assert_eq!(scroll_offset(&rt, "list").0, 100.0);

    // Enabling reduced motion mid-bounce settles immediately to the edge.
    rt.set_system_reduced_motion(false);
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 120.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(DT));
    assert!(scroll_offset(&rt, "list").0 < -5.0);
    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(DT), "reduced motion mid-bounce must settle immediately");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);

    // Enabling reduced motion mid-pan or while holding a caught rebound clamps trackpad overscroll.
    rt.set_system_reduced_motion(false);
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 120.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    assert!(scroll_offset(&rt, "list").0 < -5.0);
    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(DT), "reduced motion mid-pan must clamp immediately");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt.frame(DT));

    rt.set_system_reduced_motion(false);
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 120.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(DT));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    assert!(scroll_offset(&rt, "list").0 < -5.0);
    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(DT), "reduced motion during caught trackpad hold must clamp immediately");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt.frame(DT));

    // App-side Cx::reduced_motion() also disables trackpad coasting and rubber-band.
    fn cx_reduced(_: &(), cx: &mut Cx<()>) -> El {
        cx.reduced_motion(true);
        col().size(300.0, 300.0).child(
            col().key("list").size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().w_full().h(3000.0)),
        )
    }
    let mut rt_cx = Runtime::new((), cx_reduced, (300.0, 300.0), Env::new(true, 1.0));
    rt_cx.set_trackpad_momentum(true);
    rt_cx.frame(0.0);
    rt_cx.pointer_move(150.0, 150.0);
    rt_cx.wheel_event(WheelEvent::new(0.0, 100.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert_eq!(scroll_offset(&rt_cx, "list").0, 0.0, "Cx::reduced_motion() must prevent rubber-band");
    rt_cx.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt_cx.frame(DT);
    rt_cx.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt_cx.frame(DT);
    rt_cx.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt_cx.frame(DT), "Cx::reduced_motion() must disable coast");
    assert_eq!(scroll_offset(&rt_cx, "list").0, 100.0);
}

#[test]
fn on_wheel_handler_first_refusal_and_declined_queued_gesture_still_coasts() {
    #[derive(Default)]
    struct S { claim: bool, seen: usize }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(300.0, 300.0).child(
            col().key("list").size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_wheel(|s: &mut S, _, _| { s.seen += 1; s.claim })
                .child(el().w_full().h(3000.0)),
        )
    }
    let mut rt = Runtime::new(S { claim: true, seen: 0 }, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);

    // Claimed by on_wheel: list stays at 0 and does not coast.
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt.frame(DT));
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    assert_eq!(rt.state.seen, 3);

    // Declined by on_wheel (queued Action::Wheel path): pans and coasts properly on lift.
    rt.update(|s, _| s.claim = false);
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(DT), "declined queued gesture must coast on lift");
    settle(&mut rt, 300);
    assert!(scroll_offset(&rt, "list").0 > 300.0, "expected coast > 300 pt, got {}", scroll_offset(&rt, "list").0);
}

#[test]
fn nested_scrollers_chain_when_outer_has_room_and_rubber_band_when_both_at_end() {
    fn nested(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("outer").size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().w_full().h(100.0))
                .child(
                    col().key("inner").size(300.0, 150.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(el().w_full().h(500.0)),
                )
                .child(el().w_full().h(1000.0)),
        )
    }
    let mut rt = Runtime::new((), nested, (300.0, 300.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    // Outer scrolled down 80 pt, inner at top (0): pulling down over inner chains to outer.
    rt.update(|_, tx| tx.scroll_to_instant("outer", 0.0, 80.0));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 40.0).at(150.0, 80.0).phase(GesturePhase::Began).precise(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 80.0).phase(GesturePhase::Ended).precise(true));
    rt.frame(DT);
    assert_eq!(scroll_offset(&rt, "outer").0, 40.0, "outer must take the scroll when it has room");
    assert_eq!(scroll_offset(&rt, "inner").0, 0.0);

    // Both outer and inner at 0: pulling down over inner rubber-bands inner and rebounds.
    rt.update(|_, tx| tx.scroll_to_instant("outer", 0.0, 0.0));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 100.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert!(scroll_offset(&rt, "inner").0 < -20.0, "inner must rubber-band when no ancestor has room");
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "inner").0, 0.0);
}

#[test]
fn stick_bottom_unpins_on_trackpad_up_and_repins_when_coast_settles_at_bottom() {
    fn chat(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("chat").size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(el().w_full().h(1200.0)),
        )
    }
    let mut rt = Runtime::new((), chat, (300.0, 300.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    assert!(scroll_pinned(&rt, "chat"));

    // Swipe up into history unpins.
    rt.wheel_event(WheelEvent::new(0.0, 100.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    rt.frame(DT);
    assert!(!scroll_pinned(&rt, "chat"));
    assert!((scroll_offset(&rt, "chat").0 - 800.0).abs() < 1e-3);

    // Fast swipe back to bottom coasts into max, rebounds, and re-pins.
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    settle(&mut rt, 240);
    assert_eq!(scroll_offset(&rt, "chat").0, 900.0);
    assert!(scroll_pinned(&rt, "chat"), "stick_bottom viewport must re-pin after settling at bottom");
}

#[test]
fn focus_loss_rebounds_overscroll_and_rapid_double_swipe_starts_fresh_gesture() {
    let mut rt = trackpad_rt();
    // Focus loss while pulled past top must rebound instead of stranding offset < 0.
    rt.wheel_event(WheelEvent::new(0.0, 120.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert!(scroll_offset(&rt, "list").0 < -30.0);
    rt.window_focus(false);
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);

    // Rapid double-swipe (< 50 ms apart) on Linux starts a fresh non-momentum gesture.
    rt.window_focus(true);
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    rt.frame(DT); // 16 ms < MOMENTUM_GAP (50 ms)
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert!(!rt.scroll.wheel_momentum(), "second swipe on Linux must not be misclassified as OS momentum");
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(DT), "second rapid swipe must still coast on lift");
    settle(&mut rt, 300);
    assert!(scroll_offset(&rt, "list").0 > 200.0);
}

#[test]
fn wayland_layer_shell_finger_scroll_coasts_and_bounces_end_to_end() {
    let mut rt = trackpad_rt();
    let mut ls = ls_pointer::State::default();
    let send_frame = |rt: &mut Runtime<()>, ls: &mut ls_pointer::State, axis_val: Option<f64>, stop: bool| {
        let _ = ls_pointer::step(ls, ls_pointer::Event::AxisSource(ls_pointer::AxisSource::Finger));
        if let Some(v) = axis_val {
            let _ = ls_pointer::step(ls, ls_pointer::Event::Axis { axis: ls_pointer::Axis::Vertical, value: v });
        }
        if stop {
            let _ = ls_pointer::step(ls, ls_pointer::Event::AxisStop { axis: ls_pointer::Axis::Vertical });
        }
        for effect in ls_pointer::step(ls, ls_pointer::Event::Frame { mods: Mods::default(), framed: true }) {
            let ls_pointer::Effect::Wheel(w) = effect;
            let _ = wheel_core(rt.core_mut(), w);
        }
    };

    // Three Wayland finger frames scrolling down (positive Wayland axis = down -> 4.0 * 12 = 48 pt/frame).
    for _ in 0..3 {
        send_frame(&mut rt, &mut ls, Some(4.0), false);
        rt.frame(DT);
    }
    assert!((scroll_offset(&rt, "list").0 - 144.0).abs() < 1e-2);
    send_frame(&mut rt, &mut ls, None, true);
    assert!(rt.frame(DT), "layer-shell finger lift must coast");
    settle(&mut rt, 400);
    assert!(scroll_offset(&rt, "list").0 > 1000.0, "layer-shell finger swipe must coast naturally, got {}", scroll_offset(&rt, "list").0);
}

#[test]
fn app_trackpad_momentum_opt_out_eliminates_rubber_band_and_coasting_on_both_axes() {
    fn board(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("board").size(300.0, 300.0).scroll_xy().child(el().size(3000.0, 3000.0)),
        )
    }

    // Enabled via App::trackpad_momentum(true): rubber-bands past ends and coasts on lift.
    let mut rt_on = crate::App::new(crate::AppSpec::new("tp-on", (300.0, 300.0), || (), board))
        .trackpad_momentum(true)
        .headless_runtime((300.0, 300.0), Env::new(true, 1.0));
    assert!(rt_on.trackpad_momentum());
    rt_on.frame(0.0);
    rt_on.pointer_move(150.0, 150.0);
    rt_on.wheel_event(WheelEvent::new(0.0, 100.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert!(scroll_offset(&rt_on, "board").0 < -20.0, "enabled trackpad_momentum must rubber-band past top");
    rt_on.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt_on.frame(DT), "enabled trackpad_momentum must rebound from top overscroll");
    settle(&mut rt_on, 120);
    assert_eq!(scroll_offset(&rt_on, "board").0, 0.0);

    rt_on.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt_on.frame(DT);
    rt_on.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt_on.frame(DT);
    rt_on.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt_on.frame(DT), "enabled trackpad_momentum must coast on fast lift");
    settle(&mut rt_on, 300);
    assert!(scroll_offset(&rt_on, "board").0 > 300.0, "enabled swipe must coast past direct 100 pt");

    // Opted out via App::trackpad_momentum(false): zero rubber-band at all four edges, zero coasting.
    let mut rt_off = crate::App::new(crate::AppSpec::new("tp-off", (300.0, 300.0), || (), board))
        .trackpad_momentum(false)
        .headless_runtime((300.0, 300.0), Env::new(true, 1.0));
    assert!(!rt_off.trackpad_momentum());
    rt_off.frame(0.0);
    rt_off.pointer_move(150.0, 150.0);

    // Pull past top: stays strictly at 0.0 with zero rebound frames.
    rt_off.wheel_event(WheelEvent::new(0.0, 120.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert_eq!(scroll_offset(&rt_off, "board").0, 0.0, "opted-out trackpad must not rubber-band past top");
    rt_off.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt_off.frame(DT), "opted-out trackpad top pull must produce zero rebound frames");
    assert_eq!(scroll_offset(&rt_off, "board").0, 0.0);

    // Fast vertical swipe + lift: moves exact 1:1 sum (100 pt) with zero coasting frames.
    rt_off.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt_off.frame(DT);
    rt_off.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt_off.frame(DT);
    rt_off.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt_off.frame(DT), "opted-out trackpad vertical swipe must produce zero coasting frames");
    assert_eq!(scroll_offset(&rt_off, "board").0, 100.0);

    // Pull past bottom: stays strictly clamped to max with zero rebound frames.
    let (max_y, max_x) = scroll_max(&rt_off, "board");
    rt_off.update(|_, tx| tx.scroll_to_instant("board", 0.0, max_y as f32));
    rt_off.frame(DT);
    rt_off.wheel_event(WheelEvent::new(0.0, -120.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert_eq!(scroll_offset(&rt_off, "board").0, max_y, "opted-out trackpad must not rubber-band past bottom");
    rt_off.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt_off.frame(DT), "opted-out trackpad bottom pull must produce zero rebound frames");

    // Horizontal pull past left and fast swipe: strictly clamped in [0, max_x], zero coasting.
    rt_off.wheel_event(WheelEvent::new(120.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert_eq!(scroll_offset(&rt_off, "board").1, 0.0, "opted-out trackpad must not rubber-band past left");
    rt_off.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt_off.frame(DT));

    rt_off.wheel_event(WheelEvent::new(-50.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt_off.frame(DT);
    rt_off.wheel_event(WheelEvent::new(-50.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt_off.frame(DT);
    rt_off.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt_off.frame(DT), "opted-out trackpad horizontal swipe must produce zero coasting frames");
    assert_eq!(scroll_offset(&rt_off, "board").1, 100.0);

    rt_off.update(|_, tx| tx.scroll_to_instant("board", max_x as f32, max_y as f32));
    rt_off.frame(DT);
    rt_off.wheel_event(WheelEvent::new(-120.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert_eq!(scroll_offset(&rt_off, "board").1, max_x, "opted-out trackpad must not rubber-band past right");
    rt_off.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt_off.frame(DT));
}

#[test]
fn tx_set_trackpad_momentum_toggles_at_runtime_and_halts_in_flight_bounce_or_coast() {
    let mut rt = trackpad_rt();

    // Toggling while idle asks for no redraw frame.
    assert!(!rt.update_if(|_, tx| { tx.set_trackpad_momentum(false); false }));
    assert!(!rt.trackpad_momentum());

    // Opted-out runtime has zero rubber-band and zero coasting.
    rt.wheel_event(WheelEvent::new(0.0, 100.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt.frame(DT));

    // Re-enable via Tx and start a coasting swipe.
    assert!(!rt.update_if(|_, tx| { tx.set_trackpad_momentum(true); false }));
    assert!(rt.trackpad_momentum());
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 150.0).phase(GesturePhase::Moved).precise(true));
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(rt.frame(DT), "swipe must enter coasting");
    let mid_coast = scroll_offset(&rt, "list").0;

    // Turning trackpad_momentum off mid-coast marks stale and halts coasting immediately.
    assert!(rt.update_if(|_, tx| { tx.set_trackpad_momentum(false); false }), "mid-coast opt-out must mark stale");
    assert!(!rt.frame(DT), "mid-coast opt-out must halt momentum immediately");
    assert_eq!(scroll_offset(&rt, "list").0, mid_coast);

    // Re-enable, pull into negative overscroll, and turn off mid-rebound: clamps cleanly to 0.0.
    rt.update(|_, tx| { tx.scroll_to_instant("list", 0.0, 0.0); tx.set_trackpad_momentum(true); });
    rt.frame(DT);
    rt.wheel_event(WheelEvent::new(0.0, 120.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    assert!(scroll_offset(&rt, "list").0 < -20.0, "pulled into overscroll");
    assert!(rt.update_if(|_, tx| { tx.set_trackpad_momentum(false); false }), "mid-overscroll opt-out must mark stale");
    assert!(!rt.frame(DT), "mid-overscroll opt-out must settle immediately");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0, "overscroll must clamp back to 0.0");

    // Unclaimed on_wheel calling tx.set_trackpad_momentum(false) applies to that very gesture.
    fn observer(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("list").size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_wheel(|_: &mut (), _, tx| {
                    tx.set_trackpad_momentum(false);
                    false
                })
                .child(el().w_full().h(3000.0)),
        )
    }
    let mut rt2 = Runtime::new((), observer, (300.0, 300.0), Env::new(true, 1.0));
    rt2.set_trackpad_momentum(true);
    rt2.frame(0.0);
    rt2.pointer_move(150.0, 150.0);
    rt2.wheel_event(WheelEvent::new(0.0, 100.0).at(150.0, 150.0).phase(GesturePhase::Began).precise(true));
    rt2.wheel_event(WheelEvent::new(0.0, 0.0).at(150.0, 150.0).phase(GesturePhase::Ended).precise(true));
    assert!(!rt2.frame(DT), "unclaimed on_wheel opt-out must prevent rubber-band on the same gesture");
    assert_eq!(scroll_offset(&rt2, "list").0, 0.0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_window_and_shared_defaults_honour_app_trackpad_momentum() {
    use crate::app::shared_runtime::{SharedWindowDefaults, shared_runtime_for_spec};
    use crate::runtime::SharedState;
    use crate::window::{TypedWindowApp, WindowApp};

    let waker: crate::Waker = std::sync::Arc::new(|| {});

    // Unset App uses NATIVE_TRACKPAD_MOMENTUM for native windows.
    let app_default = crate::App::new(crate::AppSpec::new("win-default", (300.0, 300.0), || (), list_view));
    assert_eq!(SharedWindowDefaults::from_app(&app_default).trackpad_momentum, None);
    let win_default = TypedWindowApp::from_app(app_default, waker.clone());
    assert_eq!(win_default.rt().trackpad_momentum(), crate::runtime::NATIVE_TRACKPAD_MOMENTUM);

    // App::trackpad_momentum(false) disables it on native windows and shared secondary windows.
    let app_off = crate::App::new(crate::AppSpec::new("win-off", (300.0, 300.0), || (), list_view))
        .trackpad_momentum(false);
    let defaults_off = SharedWindowDefaults::from_app(&app_off);
    assert_eq!(defaults_off.trackpad_momentum, Some(false));
    let win_off = TypedWindowApp::from_app(app_off, waker.clone());
    assert!(!win_off.rt().trackpad_momentum());
    let shared_off = SharedState::new(());
    shared_off.set_defaults_any(Box::new(defaults_off));
    let shared_rt_off = shared_runtime_for_spec(
        &crate::SharedWindowSpec::new("secondary", "Secondary", (300.0, 300.0), list_view),
        shared_off,
        (300.0, 300.0),
        Env::new(true, 1.0),
        waker.clone(),
        None,
        true,
    );
    assert!(!shared_rt_off.core.trackpad_momentum());

    // App::trackpad_momentum(true) enables it on native windows and shared secondary windows.
    let app_on = crate::App::new(crate::AppSpec::new("win-on", (300.0, 300.0), || (), list_view))
        .trackpad_momentum(true);
    let defaults_on = SharedWindowDefaults::from_app(&app_on);
    assert_eq!(defaults_on.trackpad_momentum, Some(true));
    let win_on = TypedWindowApp::from_app(app_on, waker.clone());
    assert!(win_on.rt().trackpad_momentum());
    let shared_on = SharedState::new(());
    shared_on.set_defaults_any(Box::new(defaults_on));
    let shared_rt_on = shared_runtime_for_spec(
        &crate::SharedWindowSpec::new("secondary", "Secondary", (300.0, 300.0), list_view),
        shared_on,
        (300.0, 300.0),
        Env::new(true, 1.0),
        waker,
        None,
        true,
    );
    assert!(shared_rt_on.core.trackpad_momentum());
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn trackpad_and_horizontal_scroll_prearm_passthrough_retained_scrollport() {
    use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};

    fn vertical_passthrough_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..32usize).map(|i| {
            el().key(format!("row-{i}"))
                .size(180.0, 28.0)
                .fill(crate::Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(91))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 960.0), 0.0));
        el().w_full().h_full().fill(crate::Color { r: 0.08, g: 0.1, b: 0.14, a: 1.0 }).child(
            col()
                .key("list")
                .absolute(10.0, 10.0)
                .size(200.0, 160.0)
                .scroll(ScrollSpec::default())
                .children(rows)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new((), vertical_passthrough_view, (240.0, 190.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.set_trackpad_momentum(true);
    settle(&mut rt, 16);

    // Put the retained scrollport into stationary pass-through (`has_presenter() == true`,
    // `has_active_retained_layers() == false`), matching hidden/fading overlay scrollbars.
    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().expect("present bridge");
        bridge.contents.clear();
        bridge.clear_lazy_pose_arm();
    }
    assert!(!rt.core().paint.has_active_retained_layers());
    assert!(rt.core().paint.has_presenter());

    rt.wheel_event(
        WheelEvent::new(0.0, -24.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.wants_lazy_pose_arm()),
        "trackpad scroll on a stationary passthrough scrollport must request lazy pose arming"
    );

    // Next frame captures and arms `PoseOnly`, so follow-up trackpad deltas stay on `PoseOnly`.
    let _ = rt.frame(DT);
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("pre-armed trackpad scrollport must arm PoseOnly");
    rt.wheel_event(
        WheelEvent::new(0.0, -20.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    rt.present_shutdown();

    // Horizontal wheel on a stationary passthrough scrollport requests lazy pose arming too.
    fn horizontal_passthrough_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(92))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::horizontal(0.0, 960.0), 0.0));
        el().w_full().h_full().fill(crate::Color { r: 0.08, g: 0.1, b: 0.14, a: 1.0 }).child(
            row()
                .key("hlist")
                .absolute(10.0, 10.0)
                .size(200.0, 160.0)
                .scroll_x()
                .child(
                    el().key("wide")
                        .size(960.0, 140.0)
                        .fill(crate::Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 }),
                )
                .retained_layer(spec),
        )
    }

    let mut hrt = Runtime::new((), horizontal_passthrough_view, (240.0, 190.0), Env::new(true, 1.0));
    hrt.set_system_reduced_motion(false);
    settle(&mut hrt, 16);
    {
        let bridge = hrt.core_mut().paint.present.as_deref_mut().expect("present bridge");
        bridge.contents.clear();
        bridge.clear_lazy_pose_arm();
    }
    hrt.wheel_xy(100.0, 100.0, -24.0, 0.0);
    assert!(
        hrt.core()
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.wants_lazy_pose_arm()),
        "horizontal scroll on a stationary passthrough scrollport must request lazy pose arming"
    );
    hrt.present_shutdown();
}

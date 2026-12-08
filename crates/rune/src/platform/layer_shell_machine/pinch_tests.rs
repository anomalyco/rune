use super::{Effect, Event, State, rotation_delta, scale_delta, step};
use crate::input::host_events;
use crate::{Cx, El, Env, GesturePhase, MagnifyEvent, RotateEvent, Runtime, el};

#[test]
fn wayland_pinch_scale_delta_telescopes_and_ignores_invalid_values() {
    let mut prev = 1.0;
    let d1 = scale_delta(&mut prev, 1.5).expect("1.5x");
    assert!((d1 - 0.5).abs() < 1e-12);
    let d2 = scale_delta(&mut prev, 2.0).expect("2.0x");
    assert!((d2 - (2.0 / 1.5 - 1.0)).abs() < 1e-12);

    // Invalid wire scales must not poison prev_scale or emit NaN/Inf.
    for bad in [0.0, -0.25, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(scale_delta(&mut prev, bad), None, "bad scale {bad:?} must be ignored");
    }
    assert_eq!(prev, 2.0);

    let d3 = scale_delta(&mut prev, 0.5).expect("0.5x");
    assert!((d3 - (-0.75)).abs() < 1e-12);
    let product = (1.0 + d1) * (1.0 + d2) * (1.0 + d3);
    assert!((product - 0.5).abs() < 1e-12, "deltas must telescope back to cumulative scale");
}

#[test]
fn wayland_pinch_rotation_negates_cw_to_ccw_and_starts_lazily() {
    assert_eq!(rotation_delta(0.0), None);
    assert_eq!(rotation_delta(f64::NAN), None);
    assert_eq!(rotation_delta(f64::INFINITY), None);
    assert_eq!(rotation_delta(15.0), Some(-15.0));
    assert_eq!(rotation_delta(-9.5), Some(9.5));

    // A pure pinch with zero rotation never emits Rotate effects.
    let mut state = State::Idle;
    let b: Vec<_> = step(&mut state, Event::Begin).into_iter().collect();
    assert_eq!(b, vec![Effect::Pinch { delta: 0.0, phase: GesturePhase::Began, cancelled: false }]);
    let u: Vec<_> = step(&mut state, Event::Update { scale: 1.25, rotation_cw_deg: 0.0 }).into_iter().collect();
    assert_eq!(u, vec![Effect::Pinch { delta: 0.25, phase: GesturePhase::Moved, cancelled: false }]);
    let e: Vec<_> = step(&mut state, Event::End { cancelled: false }).into_iter().collect();
    assert_eq!(e, vec![Effect::Pinch { delta: 0.0, phase: GesturePhase::Ended, cancelled: false }]);

    // Once rotation arrives, Rotate begins lazily, continues as Moved, and ends on End/Reset.
    let _ = step(&mut state, Event::Begin);
    let u1: Vec<_> = step(&mut state, Event::Update { scale: 1.25, rotation_cw_deg: 10.0 }).into_iter().collect();
    assert_eq!(
        u1,
        vec![
            Effect::Pinch { delta: 0.25, phase: GesturePhase::Moved, cancelled: false },
            Effect::Rotate { degrees: -10.0, phase: GesturePhase::Began, cancelled: false },
        ]
    );
    let u2: Vec<_> = step(&mut state, Event::Update { scale: 1.25, rotation_cw_deg: -4.0 }).into_iter().collect();
    assert_eq!(
        u2,
        vec![
            Effect::Pinch { delta: 0.0, phase: GesturePhase::Moved, cancelled: false },
            Effect::Rotate { degrees: 4.0, phase: GesturePhase::Moved, cancelled: false },
        ]
    );
    let end: Vec<_> = step(&mut state, Event::End { cancelled: true }).into_iter().collect();
    assert_eq!(
        end,
        vec![
            Effect::Pinch { delta: 0.0, phase: GesturePhase::Ended, cancelled: true },
            Effect::Rotate { degrees: 0.0, phase: GesturePhase::Ended, cancelled: true },
        ]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn wayland_pinch_idle_updates_reset_and_overlap_behave_cleanly() {
    let mut state = State::Idle;
    assert!(step(&mut state, Event::Update { scale: 1.5, rotation_cw_deg: 5.0 }).is_empty());
    assert!(step(&mut state, Event::End { cancelled: false }).is_empty());
    assert!(step(&mut state, Event::Reset).is_empty());

    let _ = step(&mut state, Event::Begin);
    let _ = step(&mut state, Event::Update { scale: 1.5, rotation_cw_deg: 2.0 });
    let reset: Vec<_> = step(&mut state, Event::Reset).into_iter().collect();
    assert_eq!(
        reset,
        vec![
            Effect::Pinch { delta: 0.0, phase: GesturePhase::Ended, cancelled: true },
            Effect::Rotate { degrees: 0.0, phase: GesturePhase::Ended, cancelled: true },
        ]
    );
    assert_eq!(state, State::Idle);

    // A second Begin without an intervening End cancels the previous gesture first.
    let _ = step(&mut state, Event::Begin);
    let overlap: Vec<_> = step(&mut state, Event::Begin).into_iter().collect();
    assert_eq!(
        overlap,
        vec![
            Effect::Pinch { delta: 0.0, phase: GesturePhase::Ended, cancelled: true },
            Effect::Pinch { delta: 0.0, phase: GesturePhase::Began, cancelled: false },
        ]
    );
}

#[test]
fn wayland_pinch_state_machine_reaches_on_magnify_and_on_rotate() {
    #[derive(Default)]
    struct S {
        zoom: f32,
        angle: f32,
        magnifies: Vec<MagnifyEvent>,
        rotates: Vec<RotateEvent>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(300.0, 200.0)
            .on_magnify(|s: &mut S, ev: MagnifyEvent, _| {
                s.zoom *= 1.0 + ev.delta;
                s.magnifies.push(ev);
                true
            })
            .on_rotate(|s: &mut S, ev: RotateEvent, _| {
                s.angle += ev.degrees;
                s.rotates.push(ev);
                true
            })
    }

    let mut rt = Runtime::new(
        S { zoom: 1.0, angle: 0.0, magnifies: Vec::new(), rotates: Vec::new() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(140.0, 90.0);

    let mut state = State::Idle;
    let events = [
        Event::Begin,
        Event::Update { scale: 1.5, rotation_cw_deg: 0.0 },
        Event::Update { scale: 2.0, rotation_cw_deg: 12.0 },
        Event::End { cancelled: false },
    ];
    for ev in events {
        for effect in step(&mut state, ev) {
            match effect {
                Effect::Pinch { delta, phase, cancelled } => {
                    assert!(host_events::magnify(rt.core_mut(), delta, phase, cancelled));
                }
                Effect::Rotate { degrees, phase, cancelled } => {
                    assert!(host_events::rotate(rt.core_mut(), degrees, phase, cancelled));
                }
            }
        }
    }
    rt.frame(0.016);

    assert_eq!(rt.state.magnifies.len(), 4);
    assert!(rt.state.magnifies.iter().all(|m| !m.wheel && (m.x, m.y) == (140.0, 90.0)));
    assert_eq!(
        rt.state.magnifies.iter().map(|m| m.phase).collect::<Vec<_>>(),
        vec![GesturePhase::Began, GesturePhase::Moved, GesturePhase::Moved, GesturePhase::Ended]
    );
    assert!((rt.state.zoom - 2.0).abs() < 1e-5, "telescoped zoom: {}", rt.state.zoom);

    assert_eq!(rt.state.rotates.len(), 2);
    assert_eq!(
        rt.state.rotates.iter().map(|r| r.phase).collect::<Vec<_>>(),
        vec![GesturePhase::Began, GesturePhase::Ended]
    );
    assert!((rt.state.angle - (-12.0)).abs() < 1e-5, "CCW rotation: {}", rt.state.angle);
}

//! The shared edge pump's own tests: the per-axis plan's epsilons, and each kind's reading of a
//! still frame, another viewport and a changing extent.

use super::*;

/// The pump's phases as one enum, as a drive that takes them whole.
#[derive(Clone, Copy, Debug, PartialEq)]
enum State<T: Copy, const N: usize> {
    Idle,
    Running {
        attempt: Attempt,
        keys: [Option<T>; N],
        last: f64,
        due: f64,
        from: [Option<StepFrom<T>>; N],
    },
    Laying {
        next: Option<Attempt>,
        keys: [Option<T>; N],
        last: f64,
        from: [Option<StepFrom<T>>; N],
        rest: [Option<Rest<T>>; N],
    },
    AtEnd { rest: [Option<Rest<T>>; N] },
}

impl<T: Copy, const N: usize> EdgeState<T, N> for State<T, N> {
    fn idle() -> Self {
        Self::Idle
    }

    fn running(state: Running<T, N>) -> Self {
        Self::Running { attempt: state.attempt, keys: state.keys, last: state.last, due: state.due, from: state.from }
    }

    fn laying(state: Laying<T, N>) -> Self {
        Self::Laying { next: state.next, keys: state.keys, last: state.last, from: state.from, rest: state.rest }
    }

    fn at_end(rest: [Option<Rest<T>>; N]) -> Self {
        Self::AtEnd { rest }
    }

    fn parts(&self) -> Parts<T, N> {
        match *self {
            Self::Idle => Parts::Idle,
            Self::Running { attempt, keys, last, due, from } => Parts::Running(Running { attempt, keys, last, due, from }),
            Self::Laying { next, keys, last, from, rest } => Parts::Laying(Laying { next, keys, last, from, rest }),
            Self::AtEnd { rest } => Parts::AtEnd(rest),
        }
    }
}

/// A drag-shaped one-axis drive over `Option<Target<u8>>`.
struct DragOne;

impl EdgeDrive<Option<Target<u8>>> for DragOne {
    type Key = u8;
    const KIND: Kind = Kind::Drag;

    fn axis(target: Option<Target<u8>>, axis: usize) -> Option<Target<u8>> {
        (axis == 0).then_some(target).flatten()
    }
}

/// A selection-shaped one-axis drive over `Option<Target<u8>>`.
struct SelectOne;

impl EdgeDrive<Option<Target<u8>>> for SelectOne {
    type Key = u8;
    const KIND: Kind = Kind::Selection;

    fn axis(target: Option<Target<u8>>, axis: usize) -> Option<Target<u8>> {
        (axis == 0).then_some(target).flatten()
    }
}

fn target(key: u8, speed: f32, room: f64, offset: f64, max: f64) -> Option<Target<u8>> {
    Some(Target { key, speed, room, offset, max })
}

fn effects<K>(effects: Effects<Effect<K>>) -> Vec<Effect<K>>
where
    K: Copy + PartialEq + std::fmt::Debug,
{
    effects.into_iter().collect()
}

#[test]
fn a_step_snaps_to_the_room_left_and_a_still_frame_waits() {
    let t = target(1, 600.0, 10.0, 90.0, 100.0);
    assert_eq!(
        plan(t, None, 0.02),
        Step::Move { key: 1, by: 10.0, from: Some(StepFrom { key: 1, offset: 90.0, dir: 1 }), ended: Some(Rest { key: 1, max: 100.0 }) },
        "a step within a thousandth of the limit goes exactly there"
    );
    assert_eq!(plan(t, None, 0.0), Step::Waiting, "no time is not a step");
    assert_eq!(plan(target(1, 600.0, 0.0, 100.0, 100.0), None, 0.02), Step::AtEnd(Rest { key: 1, max: 100.0 }));
    assert_eq!(plan(target(1, 0.0, 100.0, 0.0, 100.0), None, 0.02), Step::None, "no direction");
    assert_eq!(plan::<u8>(None, None, 0.02), Step::None);
}

#[test]
fn a_step_something_undid_rests_at_the_end() {
    let was = Some(StepFrom { key: 1, offset: 40.0, dir: -1 });
    let t = target(1, -600.0, 40.0, 40.0, 100.0);
    assert_eq!(plan(t, was, 0.02), Step::AtEnd(Rest { key: 1, max: 100.0 }), "pulled back to where it stepped from");
    let other_direction = target(1, 600.0, 60.0, 40.0, 100.0);
    assert!(
        matches!(plan(other_direction, was, 0.02), Step::Move { by, .. } if by > 0.0),
        "a pointer that changed direction is not stuck"
    );
}

#[test]
fn a_drag_keeps_stepping_through_a_still_frame_and_wakes_again() {
    let mut seq = Seq::default();
    let mut state = State::<u8, 1>::Idle;
    let moved = |now| Event::Moved { now, target: target(1, 600.0, 100.0, 0.0, 100.0) };
    assert_eq!(effects(step::<_, DragOne, _, 1>(&mut seq, &mut state, moved(1.0))), [Effect::WakeAt(1.0)]);
    let State::Running { attempt, .. } = state else { panic!("{state:?}") };
    assert_eq!(
        effects(step::<_, DragOne, _, 1>(&mut seq, &mut state, Event::Due { attempt, now: 1.0, target: target(1, 600.0, 100.0, 0.0, 100.0) })),
        [Effect::WakeAt(1.0)],
        "no time elapsed waits for the next frame without scrolling"
    );
    let State::Running { attempt, .. } = state else { panic!("{state:?}") };
    let stepped = effects(step::<_, DragOne, _, 1>(&mut seq, &mut state, Event::Due { attempt, now: 1.02, target: target(1, 600.0, 100.0, 0.0, 100.0) }));
    assert_eq!(stepped.len(), 2);
    assert!(
        matches!(stepped[0], Effect::Scroll { axis: 0, key: 1, by } if (by - 12.0).abs() < 1e-9),
        "a 20 ms frame steps the full speed: {stepped:?}"
    );
    assert_eq!(stepped[1], Effect::WakeAt(1.02));
    assert!(matches!(state, State::Laying { next: Some(_), .. }));
    assert_eq!(effects(step::<_, DragOne, _, 1>(&mut seq, &mut state, Event::Laid)), [Effect::Follow]);
    assert!(matches!(state, State::Running { .. }));
}

#[test]
fn a_drag_rests_at_an_end_and_goes_on_when_the_extent_grows() {
    let mut seq = Seq::default();
    let mut state = State::<u8, 1>::Idle;
    let _ = step::<_, DragOne, _, 1>(&mut seq, &mut state, Event::Moved { now: 0.0, target: target(1, 600.0, 5.0, 95.0, 100.0) });
    let State::Running { attempt, .. } = state else { panic!("{state:?}") };
    assert_eq!(
        effects(step::<_, DragOne, _, 1>(&mut seq, &mut state, Event::Due { attempt, now: 0.02, target: target(1, 600.0, 5.0, 95.0, 100.0) })),
        [Effect::Scroll { axis: 0, key: 1, by: 5.0 }],
        "the last step asks for no other"
    );
    assert_eq!(effects(step::<_, DragOne, _, 1>(&mut seq, &mut state, Event::Laid)), [Effect::Follow]);
    assert_eq!(state, State::AtEnd { rest: [Some(Rest { key: 1, max: 100.0 })] });
    assert_eq!(
        effects(step::<_, DragOne, _, 1>(&mut seq, &mut state, Event::Extent { now: 0.1, target: target(1, 600.0, 100.0, 100.0, 200.0) })),
        [Effect::WakeAt(0.1)],
        "grown room goes on"
    );
    assert!(matches!(state, State::Running { .. }));
}

#[test]
fn a_selection_lays_its_zero_step_out_and_starts_over_on_another_viewport() {
    let mut seq = Seq::default();
    let mut state = State::<u8, 1>::Idle;
    assert_eq!(
        effects(step::<_, SelectOne, _, 1>(&mut seq, &mut state, Event::Moved { now: 0.0, target: target(1, 600.0, 100.0, 0.0, 100.0) })),
        [Effect::WakeAt(0.0)]
    );
    let State::Running { attempt, .. } = state else { panic!("{state:?}") };
    assert_eq!(
        effects(step::<_, SelectOne, _, 1>(&mut seq, &mut state, Event::Due { attempt, now: 0.0, target: target(1, 600.0, 100.0, 0.0, 100.0) })),
        [Effect::Scroll { axis: 0, key: 1, by: 0.0 }, Effect::WakeAt(0.0)],
        "no time still lays out, so the selection follows this frame's layout"
    );
    let _ = step::<_, SelectOne, _, 1>(&mut seq, &mut state, Event::Laid);
    let State::Running { attempt: first, .. } = state else { panic!("{state:?}") };
    let _ = step::<_, SelectOne, _, 1>(&mut seq, &mut state, Event::Moved { now: 0.01, target: target(2, 600.0, 100.0, 0.0, 100.0) });
    let State::Running { attempt, .. } = state else { panic!("{state:?}") };
    assert_ne!(attempt, first, "another viewport starts over");
}

#[test]
fn a_selection_stops_waiting_when_its_list_shrinks_and_follows_one_that_grows() {
    let mut seq = Seq::default();
    let mut state = State::<u8, 1>::AtEnd { rest: [Some(Rest { key: 1, max: 100.0 })] };
    assert!(
        effects(step::<_, SelectOne, _, 1>(&mut seq, &mut state, Event::Extent { now: 0.1, target: target(2, 600.0, 100.0, 0.0, 100.0) })).is_empty(),
        "another viewport at an end is not the one it waited for"
    );
    assert_eq!(state, State::Idle);
    let mut state = State::<u8, 1>::AtEnd { rest: [Some(Rest { key: 1, max: 100.0 })] };
    let _ = step::<_, SelectOne, _, 1>(&mut seq, &mut state, Event::Extent { now: 0.2, target: target(1, 600.0, 0.0, 80.0, 80.0) });
    assert_eq!(state, State::Idle, "shrunk: the rows it waited for aren't coming");
    let mut state = State::<u8, 1>::AtEnd { rest: [Some(Rest { key: 1, max: 100.0 })] };
    assert_eq!(
        effects(step::<_, SelectOne, _, 1>(&mut seq, &mut state, Event::Extent { now: 0.3, target: target(1, 600.0, 0.0, 150.0, 150.0) })),
        [Effect::Follow],
        "grown with the list already at its new end: the selection follows"
    );
    assert_eq!(state, State::AtEnd { rest: [Some(Rest { key: 1, max: 150.0 })] });
}

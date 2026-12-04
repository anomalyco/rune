//! Frame-paced auto-scroll shared by the two places Rune scrolls a viewport while the pointer
//! holds past its edge: the drag's scroll viewports ([`scroll::drag_edge`](super::scroll::drag_edge))
//! and a selection dragged past its list ([`selection::edge_scroll`](super::selection::edge_scroll)).
//!
//! A drive measures one target per axis (the viewport, its speed, the room left and where it is),
//! and this pump turns those measurements into a state machine: it steps by elapsed frame time
//! (`dt`, capped at [`MAX_STEP`]), clamps to a target's room, snaps a step that comes within a
//! thousandth of the limit, notices a step something undid (a pinned list pulling itself back),
//! and rests at an end without asking for frames until the content changes.
//!
//! The two drives differ only in how they read a move, a still frame and a resting viewport's
//! changing extent ([`Kind`]); everything else is the same machine, so a fix to one is a fix to
//! both. Each drive keeps its own state enum, spelling the same four phases with the fields it
//! wants (a drag's two axes as pairs, a selection's one viewport): [`EdgeState`] is how the pump
//! builds and reads one.

use crate::machine::{Attempt, Effects, Seq};

/// The longest elapsed time a single step covers, so a late frame never jumps.
const MAX_STEP: f64 = 0.05;

/// A step that leaves the offset within this of where the last one started, in the same
/// direction, moved nothing: something is pinning the viewport.
const STUCK: f64 = 1e-9;

/// A step that comes within this of a target's limit snaps to it, and is the last one.
const SNAP: f64 = 1e-3;

/// How a drive reads a pointer move, a still frame and a resting viewport's changing extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum Kind {
    /// A drag over one or two scroll viewports: continuous motion keeps the armed step going, a
    /// frame with no time elapsed waits without scrolling, and a resting axis follows its extent.
    Drag,
    /// A selection dragged past one viewport: a move starts over unless it lands on the same
    /// viewport, a frame with no time elapsed lays its zero step out, a shrunken extent stops the
    /// wait, and a grown one extends the selection over the rows that arrived.
    Selection,
}

/// One axis' measured edge target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct Target<K> {
    /// The viewport (and axis) it scrolls.
    pub(in crate::runtime) key: K,
    /// Signed offset velocity in points per second, positive increasing the offset.
    pub(in crate::runtime) speed: f32,
    /// Remaining scroll room in the direction of `speed`, in points.
    pub(in crate::runtime) room: f64,
    /// Current scroll offset, in points.
    pub(in crate::runtime) offset: f64,
    /// Maximum scroll offset, in points.
    pub(in crate::runtime) max: f64,
}

impl<K> Target<K> {
    /// It has room and a direction to scroll in.
    #[inline]
    fn moves(&self) -> bool {
        self.speed != 0.0 && self.room > 0.0
    }

    /// Its direction: positive raises the offset, negative lowers it.
    #[inline]
    fn dir(&self) -> i8 {
        if self.speed > 0.0 {
            1
        } else if self.speed < 0.0 {
            -1
        } else {
            0
        }
    }
}

/// Where an axis last stepped from: its key, the offset before the step, and its direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct StepFrom<K> {
    pub(in crate::runtime) key: K,
    pub(in crate::runtime) offset: f64,
    /// `0` when the drive's state doesn't keep a step's direction: compare offsets only.
    pub(in crate::runtime) dir: i8,
}

/// Where an axis rests at a limit: its key and the maximum it saw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct Rest<K> {
    pub(in crate::runtime) key: K,
    pub(in crate::runtime) max: f64,
}

/// A drive's measured targets, as the pump reads them.
pub(in crate::runtime) trait EdgeDrive<T: Copy> {
    /// What names the viewport (and axis) an axis' target scrolls.
    type Key: Copy + PartialEq + std::fmt::Debug;

    /// How the pump reads a move, a still frame and an extent change.
    const KIND: Kind;

    /// Axis `axis`'s target, when the pointer is in its edge zone.
    fn axis(target: T, axis: usize) -> Option<Target<Self::Key>>;
}

/// One running phase, as the pump builds it: stepping `keys` as `attempt`, again at `due`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct Running<K, const N: usize> {
    pub(in crate::runtime) attempt: Attempt,
    pub(in crate::runtime) keys: [Option<K>; N],
    pub(in crate::runtime) last: f64,
    pub(in crate::runtime) due: f64,
    pub(in crate::runtime) from: [Option<StepFrom<K>>; N],
}

/// The frame that stepped: once laid out it follows, and steps again as `next` (or rests).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct Laying<K, const N: usize> {
    pub(in crate::runtime) next: Option<Attempt>,
    pub(in crate::runtime) keys: [Option<K>; N],
    pub(in crate::runtime) last: f64,
    pub(in crate::runtime) from: [Option<StepFrom<K>>; N],
    pub(in crate::runtime) rest: [Option<Rest<K>>; N],
}

/// Which of the pump's phases a drive's state is in, with its data.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum Parts<K, const N: usize> {
    Idle,
    Running(Running<K, N>),
    Laying(Laying<K, N>),
    AtEnd([Option<Rest<K>>; N]),
}

/// A drive's state enum: the pump's phases, spelled with the fields the drive wants.
///
/// `K` names a viewport (and axis), `N` the axes the drive can step at once. A drive with an axis
/// whose state doesn't keep a step's direction reports `StepFrom::dir == 0`, so the pump
/// compares offsets only, as that drive always did.
pub(in crate::runtime) trait EdgeState<K: Copy, const N: usize>: Copy {
    /// Nothing is stepping.
    fn idle() -> Self;

    /// Stepping as `state.attempt`, again at `state.due`.
    fn running(state: Running<K, N>) -> Self;

    /// The frame that stepped has `state.next` and rests on `state.rest` once laid out.
    fn laying(state: Laying<K, N>) -> Self;

    /// Held at an edge, resting on `rest`.
    fn at_end(rest: [Option<Rest<K>>; N]) -> Self;

    /// Which phase this is, with its data.
    fn parts(&self) -> Parts<K, N>;
}

pub(in crate::runtime) enum Event<T> {
    /// The pointer moved (or a drag began at the current pointer) at clock time `now`.
    Moved { now: f64, target: T },
    /// The frame at `now` for armed step `attempt`, with freshly measured targets.
    Due { attempt: Attempt, now: f64, target: T },
    /// The frame that stepped has laid out and rebuilt its geometry.
    Laid,
    /// While resting at an end, a layout changed a resting viewport's extent (`max`).
    Extent { now: f64, target: T },
    /// The drag ended, was cancelled, or the pointer left this window.
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum Effect<K> {
    /// Scroll `key` on `axis` by `by` offset points.
    Scroll { axis: usize, key: K, by: f64 },
    /// The frame that stepped laid out: refresh hover, or extend the selection.
    Follow,
    /// Wake at clock time `due` for the next step.
    WakeAt(f64),
}

/// What an axis' target plans for this step.
fn plan<K: Copy + PartialEq>(target: Option<Target<K>>, previous: Option<StepFrom<K>>, dt: f64) -> Step<K> {
    let Some(t) = target.filter(|t| t.speed != 0.0) else {
        return Step::None;
    };
    let rest = Rest { key: t.key, max: t.max };
    if !t.moves() {
        return Step::AtEnd(rest);
    }
    if previous.is_some_and(|p| {
        p.key == t.key && (p.dir == 0 || p.dir == t.dir()) && (t.offset - p.offset).abs() <= STUCK
    }) {
        return Step::AtEnd(rest);
    }
    let raw = f64::from(t.speed) * dt.clamp(0.0, MAX_STEP);
    if raw == 0.0 {
        return Step::Waiting;
    }
    let (by, ended) = if t.room - raw.abs() <= SNAP {
        (t.room.copysign(f64::from(t.speed)), Some(rest))
    } else {
        (raw, None)
    };
    Step::Move { key: t.key, by, from: Some(StepFrom { key: t.key, offset: t.offset, dir: t.dir() }), ended }
}

fn targets<T: Copy, D: EdgeDrive<T>, const N: usize>(target: T) -> [Option<Target<D::Key>>; N] {
    std::array::from_fn(|axis| D::axis(target, axis))
}

fn keys_of<K: Copy, const N: usize>(targets: &[Option<Target<K>>; N]) -> [Option<K>; N] {
    std::array::from_fn(|axis| targets[axis].filter(|t| t.speed != 0.0).map(|t| t.key))
}

/// Each axis' resting end: one with a direction, and `only`'s when it is the viewport the drive
/// was stepping.
fn rest_of<K: Copy + PartialEq, const N: usize>(
    targets: &[Option<Target<K>>; N],
    only: Option<K>,
) -> [Option<Rest<K>>; N] {
    std::array::from_fn(|axis| {
        targets[axis]
            .filter(|t| t.speed != 0.0 && only.is_none_or(|key| key == t.key))
            .map(|t| Rest { key: t.key, max: t.max })
    })
}

/// The state to wait in: resting at an end, or idle when nothing has a direction.
fn settle<K, S, const N: usize>(targets: &[Option<Target<K>>; N], only: Option<K>) -> S
where
    K: Copy + PartialEq,
    S: EdgeState<K, N>,
{
    let rest = rest_of(targets, only);
    if rest.iter().any(Option::is_some) { S::at_end(rest) } else { S::idle() }
}

/// The single axis a [`Kind::Selection`] drive steps, as an array entry.
fn one<T: Copy, const N: usize>(value: Option<T>) -> [Option<T>; N] {
    std::array::from_fn(|axis| if axis == 0 { value } else { None })
}

pub(in crate::runtime) fn step<T, D, S, const N: usize>(
    seq: &mut Seq,
    state: &mut S,
    event: Event<T>,
) -> Effects<Effect<D::Key>>
where
    T: Copy,
    D: EdgeDrive<T>,
    S: EdgeState<D::Key, N>,
{
    match event {
        Event::Moved { now, target } => moved::<T, D, S, N>(seq, state, now, target),
        Event::Due { attempt, now, target } => due::<T, D, S, N>(seq, state, attempt, now, target),
        Event::Laid => laid::<D::Key, S, N>(state),
        Event::Extent { now, target } => extent::<T, D, S, N>(seq, state, now, target),
        Event::Stop => {
            *state = S::idle();
            Effects::none()
        }
    }
}

fn moved<T, D, S, const N: usize>(
    seq: &mut Seq,
    state: &mut S,
    now: f64,
    target: T,
) -> Effects<Effect<D::Key>>
where
    T: Copy,
    D: EdgeDrive<T>,
    S: EdgeState<D::Key, N>,
{
    let targets = targets::<T, D, N>(target);
    if !targets.iter().flatten().any(|t| t.moves()) {
        *state = settle::<D::Key, S, N>(&targets, None);
        return Effects::none();
    }
    let keys = keys_of(&targets);
    if let Kind::Selection = D::KIND {
        // The same viewport already stepping keeps its armed step, however far past its edge
        // the pointer has moved; another viewport starts over.
        if let Parts::Running(running) = state.parts()
            && running.keys == keys
        {
            return Effects::none();
        }
        let attempt = seq.next();
        *state = S::running(Running { attempt, keys, last: now, due: now, from: [None; N] });
        return Effects::one(Effect::WakeAt(now));
    }
    match state.parts() {
        // Keep `last` and `attempt` so continuous mouse motion inside the edge band never
        // starves or resets stepping; clear `from` so a new target or direction isn't
        // misclassified as stuck.
        Parts::Running(running) => {
            *state = S::running(Running {
                attempt: running.attempt,
                keys,
                last: running.last,
                due: running.due,
                from: [None; N],
            });
            Effects::none()
        }
        Parts::Laying(laying) => {
            let wake = laying.next.is_none();
            let attempt = laying.next.unwrap_or_else(|| seq.next());
            *state = S::laying(Laying { next: Some(attempt), keys, last: laying.last, from: [None; N], rest: laying.rest });
            if wake { Effects::one(Effect::WakeAt(now)) } else { Effects::none() }
        }
        Parts::Idle | Parts::AtEnd(_) => {
            let attempt = seq.next();
            *state = S::running(Running { attempt, keys, last: now, due: now, from: [None; N] });
            Effects::one(Effect::WakeAt(now))
        }
    }
}

fn due<T, D, S, const N: usize>(
    seq: &mut Seq,
    state: &mut S,
    attempt: Attempt,
    now: f64,
    target: T,
) -> Effects<Effect<D::Key>>
where
    T: Copy,
    D: EdgeDrive<T>,
    S: EdgeState<D::Key, N>,
{
    let Parts::Running(running) = state.parts() else {
        return Effects::none();
    };
    if running.attempt != attempt || now < running.due {
        return Effects::none();
    }
    let dt = (now - running.last).clamp(0.0, MAX_STEP);
    let targets = targets::<T, D, N>(target);
    match D::KIND {
        Kind::Drag => due_axes::<D::Key, S, N>(seq, state, running.keys, now, dt, &targets, running.from),
        Kind::Selection => due_single::<D::Key, S, N>(seq, state, running.keys, now, dt, &targets, running.from),
    }
}

/// A drag's frame: step every axis under the pointer at once.
fn due_axes<K, S, const N: usize>(
    seq: &mut Seq,
    state: &mut S,
    keys: [Option<K>; N],
    now: f64,
    dt: f64,
    targets: &[Option<Target<K>>; N],
    from: [Option<StepFrom<K>>; N],
) -> Effects<Effect<K>>
where
    K: Copy + PartialEq,
    S: EdgeState<K, N>,
{
    let steps: [Step<K>; N] = std::array::from_fn(|axis| plan(targets[axis], from[axis], dt));
    let mut effects = Effects::none();
    for (axis, step) in steps.iter().enumerate() {
        if let Step::Move { key, by, .. } = *step {
            effects.push(Effect::Scroll { axis, key, by });
        }
    }
    let continuing = steps.iter().any(Step::continues);
    if effects.is_empty() {
        if continuing {
            let attempt = seq.next();
            *state = S::running(Running { attempt, keys, last: now, due: now, from: [None; N] });
            return Effects::one(Effect::WakeAt(now));
        }
        *state = settle::<K, S, N>(targets, None);
        return Effects::none();
    }
    let next = continuing.then(|| seq.next());
    *state = S::laying(Laying {
        next,
        keys,
        last: now,
        from: std::array::from_fn(|axis| steps[axis].from()),
        rest: std::array::from_fn(|axis| steps[axis].rest()),
    });
    if continuing {
        effects.push(Effect::WakeAt(now));
    }
    effects
}

/// A selection's frame: step the one viewport it holds, if the pointer is still at its edge.
fn due_single<K, S, const N: usize>(
    seq: &mut Seq,
    state: &mut S,
    keys: [Option<K>; N],
    now: f64,
    dt: f64,
    targets: &[Option<Target<K>>; N],
    from: [Option<StepFrom<K>>; N],
) -> Effects<Effect<K>>
where
    K: Copy + PartialEq,
    S: EdgeState<K, N>,
{
    let current = keys[0];
    let target = targets[0].filter(|t| current == Some(t.key));
    let step = match plan(target, from[0], dt) {
        // With no time elapsed it lays its zero step out anyway, so the selection follows the
        // layout this frame makes.
        Step::Waiting => target.map_or(Step::Waiting, |t| {
            // Already within a thousandth of the end: the zero step snaps onto it and is the last.
            if t.room <= SNAP {
                Step::Move {
                    key: t.key,
                    by: t.room.copysign(f64::from(t.speed)),
                    from: Some(StepFrom { key: t.key, offset: t.offset, dir: t.dir() }),
                    ended: Some(Rest { key: t.key, max: t.max }),
                }
            } else {
                Step::Move { key: t.key, by: 0.0, from: None, ended: None }
            }
        }),
        step => step,
    };
    match step {
        Step::Move { key, by, from, ended } => {
            *state = S::laying(Laying {
                next: ended.is_none().then(|| seq.next()),
                keys,
                last: now,
                from: one(from),
                rest: one(Some(Rest { key, max: target.map_or(0.0, |t| t.max) })),
            });
            let mut effects = Effects::one(Effect::Scroll { axis: 0, key, by });
            if ended.is_none() {
                effects.push(Effect::WakeAt(now));
            }
            effects
        }
        Step::AtEnd(rest) => {
            *state = S::at_end(one(Some(rest)));
            Effects::none()
        }
        Step::None | Step::Waiting => {
            *state = settle::<K, S, N>(targets, current);
            Effects::none()
        }
    }
}

fn laid<K, S, const N: usize>(state: &mut S) -> Effects<Effect<K>>
where
    K: Copy,
    S: EdgeState<K, N>,
{
    let Parts::Laying(laying) = state.parts() else {
        return Effects::none();
    };
    *state = match laying.next {
        Some(attempt) => S::running(Running {
            attempt,
            keys: laying.keys,
            last: laying.last,
            from: laying.from,
            due: laying.last,
        }),
        None => S::at_end(laying.rest),
    };
    Effects::one(Effect::Follow)
}

fn extent<T, D, S, const N: usize>(
    seq: &mut Seq,
    state: &mut S,
    now: f64,
    target: T,
) -> Effects<Effect<D::Key>>
where
    T: Copy,
    D: EdgeDrive<T>,
    S: EdgeState<D::Key, N>,
{
    let Parts::AtEnd(rest) = state.parts() else {
        return Effects::none();
    };
    let targets = targets::<T, D, N>(target);
    if let Kind::Selection = D::KIND {
        let current = rest[0].map(|r| r.key);
        return match targets[0].filter(|t| current == Some(t.key)) {
            // The content it waited at the end of shrank: rows that arrive later aren't the
            // ones it waited for.
            Some(t) if rest[0].is_some_and(|r| t.max < r.max) => {
                *state = S::idle();
                Effects::none()
            }
            Some(t) if t.moves() => {
                let attempt = seq.next();
                *state = S::running(Running { attempt, keys: keys_of(&targets), last: now, due: now, from: [None; N] });
                Effects::one(Effect::WakeAt(now))
            }
            // Grown with the list already at its new end (one stuck to its bottom follows it):
            // the selection follows the pointer over the rows that came in under it.
            Some(t) if t.speed != 0.0 && rest[0].is_some_and(|r| t.max > r.max) => {
                *state = S::at_end(one(Some(Rest { key: t.key, max: t.max })));
                Effects::one(Effect::Follow)
            }
            _ => {
                *state = settle::<D::Key, S, N>(&targets, current);
                Effects::none()
            }
        };
    }
    if targets.iter().flatten().any(|t| t.moves()) {
        let attempt = seq.next();
        *state = S::running(Running { attempt, keys: keys_of(&targets), last: now, due: now, from: [None; N] });
        Effects::one(Effect::WakeAt(now))
    } else {
        *state = settle::<D::Key, S, N>(&targets, None);
        Effects::none()
    }
}

/// One axis' target planned for a step.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step<K> {
    /// No target, or one with no direction.
    None,
    /// Held at this limit: nothing left to scroll that way.
    AtEnd(Rest<K>),
    /// No time passed: keep asking, without a step.
    Waiting,
    /// Scroll `by` points, optionally reaching `ended`.
    Move { key: K, by: f64, from: Option<StepFrom<K>>, ended: Option<Rest<K>> },
}

impl<K: Copy> Step<K> {
    /// It asks for another frame.
    fn continues(&self) -> bool {
        matches!(self, Self::Waiting | Self::Move { ended: None, .. })
    }

    fn from(&self) -> Option<StepFrom<K>> {
        match *self {
            Self::Move { from, .. } => from,
            _ => None,
        }
    }

    fn rest(&self) -> Option<Rest<K>> {
        match *self {
            Self::AtEnd(rest) | Self::Move { ended: Some(rest), .. } => Some(rest),
            Self::None | Self::Waiting | Self::Move { ended: None, .. } => None,
        }
    }
}

#[cfg(test)]
#[path = "edge_pump/tests.rs"]
mod tests;

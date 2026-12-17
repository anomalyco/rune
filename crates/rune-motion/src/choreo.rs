//! Choreography: stagger, cue-based sequences and phase cycling, run by the render thread.
//!
//! Beats start on *events*, not on summed durations: "when that one arrives", "when it settles",
//! "not before 0.3 s". A spring's physical tail is not its choreographic span (psychopomp
//! `DSL.md`: `settle_in` is ready after 500 ms while its spring is still settling). Cue times
//! that are known in advance (a start, a logical arrival) are scheduled exactly through the
//! store's delays, so a sequence lands on the same frames at any frame rate.

use crate::curve::Anim;
use crate::easing::Easing;
use crate::props::{NodeId, Prop, PropClass, PropId};
use crate::store::{AnimationStore, TrackId};
use crate::value::{Animatable, lanes};

/// Where a stagger ripples from (Motion's `stagger(gap, { from })`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StaggerFrom {
    First,
    Last,
    Center,
    Index(usize),
}

/// Delays for a ripple across `count` items.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stagger {
    pub gap: f32,
    pub from: StaggerFrom,
    pub start: f32,
    /// Optional easing of delays across the ripple (Motion's `ease` option).
    pub ease: Option<Easing>,
}

impl Stagger {
    pub fn new(gap: f32) -> Stagger {
        Stagger { gap, from: StaggerFrom::First, start: 0.0, ease: None }
    }
    pub fn from(mut self, from: StaggerFrom) -> Stagger {
        self.from = from;
        self
    }
    pub fn start(mut self, seconds: f32) -> Stagger {
        self.start = seconds;
        self
    }
    pub fn ease(mut self, easing: Easing) -> Stagger {
        self.ease = Some(easing);
        self
    }

    /// The delay of item `index` out of `count`.
    pub fn delay(&self, index: usize, count: usize) -> f32 {
        let count = count.max(1);
        let origin = match self.from {
            StaggerFrom::First => 0.0,
            StaggerFrom::Last => (count - 1) as f32,
            StaggerFrom::Center => (count - 1) as f32 / 2.0,
            StaggerFrom::Index(i) => i.min(count - 1) as f32,
        };
        let distance = (index as f32 - origin).abs();
        // `origin` lies in `[0, count - 1]`, so the farthest item is one of the two ends:
        // O(1) instead of an O(count) scan per item (O(count²) per stagger).
        let max = origin.max((count - 1) as f32 - origin);
        let d = match self.ease {
            Some(e) if max > 0.0 => e.eval(distance / max) * max,
            _ => distance,
        };
        self.start + d * self.gap
    }
}

/// Shorthand for [`Stagger::delay`].
pub fn stagger(index: usize, count: usize, gap: f32, from: StaggerFrom) -> f32 {
    Stagger::new(gap).from(from).delay(index, count)
}

/// A handle to a step of a [`Choreography`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StepId(u32);

/// What a cue waits for on another step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// The step started.
    Started,
    /// The step's animations logically completed (springs: their duration; tweens: their end).
    Arrived,
    /// Every track the step animated is physically at rest (or was taken over).
    Settled,
}

/// When a step may start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cue {
    after: Option<(StepId, When)>,
    delay: f32,
    not_before: f32,
}

impl Cue {
    /// As soon as the choreography starts.
    pub fn now() -> Cue {
        Cue { after: None, delay: 0.0, not_before: 0.0 }
    }
    /// `t` seconds after the choreography starts.
    pub fn at(t: f32) -> Cue {
        Cue { delay: t, ..Cue::now() }
    }
    pub fn started(step: StepId) -> Cue {
        Cue { after: Some((step, When::Started)), ..Cue::now() }
    }
    pub fn arrived(step: StepId) -> Cue {
        Cue { after: Some((step, When::Arrived)), ..Cue::now() }
    }
    pub fn settled(step: StepId) -> Cue {
        Cue { after: Some((step, When::Settled)), ..Cue::now() }
    }
    /// Wait a further `seconds` after the cue.
    pub fn after(mut self, seconds: f32) -> Cue {
        self.delay += seconds;
        self
    }
    /// Never earlier than `t` seconds after the choreography starts (a causal guard).
    pub fn not_before(mut self, t: f32) -> Cue {
        self.not_before = self.not_before.max(t);
        self
    }
}

#[derive(Clone, Copy, Debug)]
struct Op {
    node: NodeId,
    prop: PropId,
    class: PropClass,
    first: u32,
    lanes: u8,
    anim: Anim,
}

/// A list of property animations, recorded typed and applied untyped.
#[derive(Clone, Debug, Default)]
pub struct Ops {
    ops: Vec<Op>,
    targets: Vec<f32>,
}

impl Ops {
    /// Animate `prop` of `node` to `target`. (If the property has never been set, it is set:
    /// set starting values with `store.set` first.)
    pub fn animate<T: Animatable>(&mut self, node: NodeId, prop: Prop<T>, target: T, anim: impl Into<Anim>) -> &mut Self {
        let l = lanes(&target);
        let first = self.targets.len() as u32;
        self.targets.extend_from_slice(&l[..T::LANES]);
        self.ops.push(Op { node, prop: prop.id, class: prop.class, first, lanes: T::LANES as u8, anim: anim.into() });
        self
    }

    fn has_missing_track(&self, store: &AnimationStore) -> bool {
        self.ops.iter().any(|op| !store.has_raw(op.node, op.prop))
    }

    fn apply(&self, store: &mut AnimationStore, delay: f32, set: bool, out: &mut Vec<(TrackId, u32)>) {
        out.reserve(self.ops.len());
        for op_idx in 0..self.ops.len() {
            out.push(self.apply_one(store, op_idx, delay, set, false));
        }
    }

    fn apply_scheduled(
        &self,
        store: &mut AnimationStore,
        delay: f32,
        step: u32,
        now: f64,
        out: &mut Vec<(TrackId, u32)>,
        pending: &mut Vec<DeferredOp>,
    ) {
        out.reserve(self.ops.len());
        for (op_idx, op) in self.ops.iter().enumerate() {
            if op.anim.delay > 0.0 && !store.has_raw(op.node, op.prop) {
                pending.push(DeferredOp {
                    step,
                    op: op_idx as u32,
                    remaining: f64::from(op.anim.delay),
                    last_time: now,
                });
                continue;
            }
            out.push(self.apply_one(store, op_idx, delay, false, false));
        }
    }

    fn apply_one(
        &self,
        store: &mut AnimationStore,
        op_idx: usize,
        delay: f32,
        set: bool,
        ignore_op_delay: bool,
    ) -> (TrackId, u32) {
        let op = self.ops[op_idx];
        let tg = &self.targets[op.first as usize..op.first as usize + op.lanes as usize];
        let (t, created) = store.ensure(op.node, op.prop, op.class, tg);
        let t = t as usize;
        if set {
            store.set_raw(t as u32, tg);
        } else {
            // `delay` is store time; the op's node may run on a scaled clock.
            let k = store.node_time_scale(op.node);
            let delay = if k > 0.0 { delay * k } else { delay };
            let base_delay = if ignore_op_delay { 0.0 } else { op.anim.delay };
            let anim = Anim { delay: base_delay + delay, ..op.anim };
            let changed = store.animate_raw(t, tg, anim, None);
            if created && !changed {
                store.mark_set_touched(t);
            }
        }
        let id = store.id_of(t);
        store.set_scene_owned(id, false);
        (id, store.epoch(id).unwrap_or(0))
    }
}

/// A first-use op with an explicit `op.anim.delay > 0.0` whose track must not be created until
/// its node-clock delay elapses.
#[derive(Clone, Copy, Debug)]
struct DeferredOp {
    step: u32,
    op: u32,
    remaining: f64,
    last_time: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Waiting,
    /// Started (possibly with a scheduled delay) at absolute `start`; its tracks are `tracks`.
    Running { start: f64, first: u32, count: u32 },
}

#[derive(Clone, Debug)]
struct Step {
    cue: Cue,
    ops: Ops,
    state: State,
}

/// A set of steps that start on cues. Call [`tick`](Self::tick) each frame after setting the
/// store's time and before `store.tick()`.
#[derive(Clone, Debug, Default)]
pub struct Choreography {
    steps: Vec<Step>,
    tracks: Vec<(TrackId, u32)>,
    pending: Vec<DeferredOp>,
    deferred_tracks: Vec<(u32, TrackId, u32)>,
    t0: Option<f64>,
}

impl Choreography {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a step: `c.step(Cue::arrived(a).after(0.05), |s| { s.animate(id, prop::OPACITY, 1.0, SETTLE); })`.
    pub fn step(&mut self, cue: Cue, build: impl FnOnce(&mut Ops)) -> StepId {
        let mut ops = Ops::default();
        build(&mut ops);
        self.steps.push(Step { cue, ops, state: State::Waiting });
        StepId((self.steps.len() - 1) as u32)
    }

    /// A ripple: one step per item, each `stagger.delay(i, n)` after `cue`. Returns the steps.
    pub fn stagger<I>(&mut self, cue: Cue, stagger: Stagger, items: I, mut each: impl FnMut(&mut Ops, I::Item)) -> Vec<StepId>
    where
        I: IntoIterator,
        I::IntoIter: ExactSizeIterator,
    {
        let it = items.into_iter();
        let n = it.len();
        self.steps.reserve(n);
        it.enumerate()
            .map(|(i, item)| {
                let c = cue.after(stagger.delay(i, n));
                self.step(c, |ops| each(ops, item))
            })
            .collect()
    }

    /// When a step started (or will start, if scheduled with a delay).
    pub fn start_time(&self, step: StepId) -> Option<f64> {
        match self.steps.get(step.0 as usize)?.state {
            State::Running { start, .. } => Some(start),
            State::Waiting => None,
        }
    }

    /// Every step started and every track it animated has settled.
    pub fn is_done(&self, store: &AnimationStore) -> bool {
        self.pending.is_empty()
            && self.steps.iter().all(|s| matches!(s.state, State::Running { .. }))
            && all_settled(store, &self.tracks)
            && self.deferred_tracks.iter().all(|&(_, t, epoch)| {
                store.is_settled(t) || store.epoch(t) != Some(epoch)
            })
    }

    /// Starts every step whose cue is due or now known. Cheap when nothing is waiting.
    pub fn tick(&mut self, store: &mut AnimationStore) {
        let now = store.now();
        let t0 = *self.t0.get_or_insert(now);
        self.tick_pending(store, now);
        loop {
            let mut progressed = false;
            for k in 0..self.steps.len() {
                if self.steps[k].state != State::Waiting {
                    continue;
                }
                let cue = self.steps[k].cue;
                let base = match cue.after {
                    None => Some(t0),
                    Some((s, when)) => self.cue_time(store, s, when, now),
                };
                let Some(base) = base else { continue };
                let cue_delay = if cue.delay.is_finite() { f64::from(cue.delay) } else { 0.0 };
                let not_before = if cue.not_before.is_finite() { f64::from(cue.not_before) } else { 0.0 };
                let at = (base + cue_delay).max(t0 + not_before);
                // First-use ops create their track at the target; wait until the cue's time
                // arrives rather than publishing the target value ahead of schedule.
                if at > now && self.steps[k].ops.has_missing_track(store) {
                    continue;
                }
                let raw_delay = (at - now).max(0.0) as f32;
                let delay = if raw_delay.is_finite() { raw_delay } else { 0.0 };
                let first = self.tracks.len() as u32;
                self.steps[k].ops.apply_scheduled(
                    store,
                    delay,
                    k as u32,
                    now,
                    &mut self.tracks,
                    &mut self.pending,
                );
                let count = self.tracks.len() as u32 - first;
                self.steps[k].state = State::Running { start: now + delay as f64, first, count };
                progressed = true;
            }
            if !progressed {
                break;
            }
        }
    }

    fn tick_pending(&mut self, store: &mut AnimationStore, now: f64) {
        if self.pending.is_empty() {
            return;
        }
        let mut i = 0;
        while i < self.pending.len() {
            let d = &mut self.pending[i];
            let op = self.steps[d.step as usize].ops.ops[d.op as usize];
            let dt = (now - d.last_time).max(0.0);
            d.last_time = now;
            let k = f64::from(store.node_time_scale(op.node));
            d.remaining -= dt * k;
            if d.remaining <= 1e-12 {
                let d = self.pending.swap_remove(i);
                let (id, epoch) = self.steps[d.step as usize]
                    .ops
                    .apply_one(store, d.op as usize, 0.0, false, true);
                self.deferred_tracks.push((d.step, id, epoch));
            } else {
                i += 1;
            }
        }
    }

    fn cue_time(&self, store: &AnimationStore, s: StepId, when: When, now: f64) -> Option<f64> {
        let State::Running { start, first, count } = self.steps.get(s.0 as usize)?.state else { return None };
        let tracks = &self.tracks[first as usize..(first + count) as usize];
        match when {
            When::Started => Some(start),
            // A frozen step hasn't a known arrival yet: keep waiting.
            When::Arrived => {
                let mut end = arrival(store, tracks, start);
                for &(_, t, _) in self.deferred_tracks.iter().filter(|&&(step, _, _)| step == s.0) {
                    if let Some(t_end) = store.logical_end(t) {
                        end = end.max(t_end);
                    }
                }
                for d in self.pending.iter().filter(|d| d.step == s.0) {
                    let op = self.steps[d.step as usize].ops.ops[d.op as usize];
                    let k = f64::from(store.node_time_scale(op.node));
                    if k == 0.0 {
                        return None;
                    }
                    end = end.max(now + d.remaining / k);
                }
                Some(end).filter(|t| t.is_finite())
            }
            When::Settled => {
                let settled = all_settled(store, tracks)
                    && !self.pending.iter().any(|d| d.step == s.0)
                    && self.deferred_tracks.iter().filter(|&&(step, _, _)| step == s.0).all(|&(_, t, epoch)| {
                        store.is_settled(t) || store.epoch(t) != Some(epoch)
                    });
                settled.then_some(now)
            }
        }
    }
}

/// Every track is at rest, or was taken over (its epoch moved on).
fn all_settled(store: &AnimationStore, tracks: &[(TrackId, u32)]) -> bool {
    tracks.iter().all(|&(t, epoch)| store.is_settled(t) || store.epoch(t) != Some(epoch))
}

/// The latest logical end among `tracks`, and never before `from`.
fn arrival(store: &AnimationStore, tracks: &[(TrackId, u32)], from: f64) -> f64 {
    tracks.iter().filter_map(|&(t, _)| store.logical_end(t)).fold(from, f64::max)
}

/// SwiftUI `PhaseAnimator`: cycles through phases, animating each from wherever the last one is,
/// advancing when the current phase arrives (or settles). The first phase is the resting pose and
/// is shown without animation. Under Reduce Motion it holds that pose.
#[derive(Clone, Debug)]
pub struct PhaseAnimator {
    phases: Vec<Ops>,
    current: usize,
    advance: When,
    repeat: bool,
    hold: f32,
    tracks: Vec<(TrackId, u32)>,
    next: Next,
}

/// When a [`PhaseAnimator`] moves on from its current phase.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Next {
    /// The first phase isn't shown yet.
    Unstarted,
    /// At store time `at`: the phase's arrival plus the hold.
    At(f64),
    /// The phase started on a stopped clock, so its arrival isn't known yet: asked each tick.
    Frozen,
    /// Once every track the phase started has settled (`When::Settled`).
    Settled,
    /// A [`once`](PhaseAnimator::once) animator is on its last phase.
    Done,
}

impl Next {
    fn at(t: f64) -> Next {
        if t == f64::INFINITY { Next::Frozen } else { Next::At(t) }
    }
}

impl Default for PhaseAnimator {
    fn default() -> Self {
        Self::new()
    }
}

impl PhaseAnimator {
    pub fn new() -> Self {
        PhaseAnimator {
            phases: Vec::new(),
            current: 0,
            advance: When::Arrived,
            repeat: true,
            hold: 0.0,
            tracks: Vec::new(),
            next: Next::Unstarted,
        }
    }
    pub fn phase(mut self, build: impl FnOnce(&mut Ops)) -> Self {
        let mut ops = Ops::default();
        build(&mut ops);
        self.phases.push(ops);
        self
    }
    /// Advance on `When::Arrived` (default) or `When::Settled`.
    pub fn advance_on(mut self, when: When) -> Self {
        self.advance = when;
        self
    }
    /// Pause on each phase for `seconds` after it arrives.
    pub fn hold(mut self, seconds: f32) -> Self {
        self.hold = seconds;
        self
    }
    /// Stop after the last phase instead of cycling back to the first.
    pub fn once(mut self) -> Self {
        self.repeat = false;
        self
    }
    pub fn current(&self) -> usize {
        self.current
    }

    pub fn tick(&mut self, store: &mut AnimationStore) {
        if self.phases.is_empty() {
            return;
        }
        let now = store.now();
        let hold = if self.hold.is_finite() { f64::from(self.hold).max(0.0) } else { 0.0 };
        if self.next == Next::Unstarted {
            self.tracks.clear();
            self.phases[0].apply(store, 0.0, true, &mut self.tracks);
            self.next = Next::At(now);
        }
        if store.reduced_motion() {
            return;
        }
        let at = match self.next {
            Next::At(at) => at,
            // The phase was frozen when it started (`set_node_time_scale(_, 0.0)`): ask again.
            Next::Frozen => match Next::at(arrival(store, &self.tracks, now) + hold) {
                Next::At(at) => {
                    self.next = Next::At(at);
                    at
                }
                _ => return,
            },
            Next::Settled => {
                if all_settled(store, &self.tracks) {
                    self.next = Next::At(now + hold);
                }
                return;
            }
            Next::Unstarted | Next::Done => return,
        };
        if now < at {
            return;
        }
        let next = self.current + 1;
        if next >= self.phases.len() && !self.repeat {
            self.next = Next::Done;
            return;
        }
        self.current = next % self.phases.len();
        self.tracks.clear();
        self.phases[self.current].apply(store, 0.0, false, &mut self.tracks);
        self.next = match self.advance {
            When::Arrived | When::Started => Next::at(arrival(store, &self.tracks, now) + hold),
            When::Settled => Next::Settled,
        };
    }
}

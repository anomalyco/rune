//! How far each presented frame moves animation time. Windows, overlays and the headless hosts
//! share this rule so they can't drift apart.
//!
//! Like Core Animation, a late frame never loses time: motion already running advances by the
//! real gap between this frame's target presentation time and the previous frame's, so after
//! a 49 ms hitch it is where an unbroken cadence would have it. Motion that starts or is
//! retargeted on the frame starts at the frame's time and shows one small step, so it never
//! jumps by the gap. Both happen in one runtime pass ([`Runtime::frame_split`]).
//!
//! A frame can be late because of what it did itself: a commit that took 50 ms presents the
//! motion it started 50 ms after its target. That motion then starts from when it showed, as
//! Core Animation starts what a transaction adds when the transaction commits: the next frame
//! moves it one frame on rather than charging it the overrun ([`FrameClock::presented`]).

use crate::machine::Effects;
#[cfg(any(test, feature = "test-hooks"))]
use crate::runtime::Runtime;
use crate::runtime::{AppDriver, RuntimeCore};
use crate::time::Instant;
use rune_motion::TrackId;

#[doc(hidden)] pub use rune_core::runtime_pods::frame_clock::{MAX_GAP, RESUME_STEP, Step, split};

/// Steps `rt` by a frame `gap` seconds after the last, for hosts without presentation times
/// (the hot loop). Without a wall clock, timers and poll still see the
/// whole gap.
#[cfg(any(test, feature = "test-hooks", feature = "hot"))]
#[doc(hidden)] pub fn advance_by_core(rt: &mut RuntimeCore, app: &mut dyn AppDriver, gap: f64) -> bool {
    let step = split(gap, rt.animating);
    rt.clock += (gap - step.total()).max(0.0);
    rt.frame_split(app, step.catch_up, step.dt)
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline(always)]
#[doc(hidden)] pub fn advance_by<S: 'static>(rt: &mut Runtime<S>, gap: f64) -> bool {
    let (core, mut app) = rt.split_mut();
    advance_by_core(core, &mut app, gap)
}

#[derive(Debug)]
#[doc(hidden)] pub struct FrameClock {
    #[doc(hidden)] pub phase: Phase,
    /// Recycle the allocation between frames. Only Stepped owns pending starts.
    #[doc(hidden)] pub spare: Vec<TrackId>,
    /// Tracks started or retargeted by synchronous zero-dt event commits while other motion was
    /// already running, paired with their commit time, waiting for the next `advance_core`.
    event_starts: Vec<(TrackId, Instant)>,
}

#[derive(Debug)]
#[doc(hidden)] pub enum Phase {
    Idle { last: Instant },
    Stepped { last: Instant, starts: Vec<TrackId> },
    Presented { last: Instant },
}

#[doc(hidden)] pub enum Event {
    Hold(Instant),
    Advance { at: Instant, running: bool },
    Present(Instant),
}

#[doc(hidden)] pub enum Effect<'a> {
    Frame(Step, &'a mut Vec<TrackId>),
    Delay(f64, &'a mut [TrackId]),
}

impl FrameClock {
    #[doc(hidden)] pub fn new(now: Instant) -> Self {
        Self {
            phase: Phase::Idle { last: now },
            spare: Vec::new(),
            event_starts: Vec::new(),
        }
    }

    /// The target time of the last frame the clock stepped to.
    #[doc(hidden)] pub fn last(&self) -> Instant {
        match self.phase {
            Phase::Idle { last } | Phase::Stepped { last, .. } | Phase::Presented { last } => last,
        }
    }

    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    #[doc(hidden)] pub fn step(&mut self, event: Event) -> Effects<Effect<'_>> {
        let last = self.last();
        match event {
            Event::Hold(at) => {
                if let Phase::Stepped { starts, .. } = &mut self.phase {
                    self.spare = std::mem::take(starts);
                }
                let next = last.max(at);
                self.event_starts.retain(|&(_, started_at)| started_at > next);
                self.phase = Phase::Idle { last: next };
                Effects::none()
            }
            Event::Advance { at, running } => {
                let gap = at.saturating_duration_since(last).as_secs_f64();
                let last = last.max(at);
                if let Phase::Stepped { last: target, .. } = &mut self.phase {
                    *target = last;
                } else {
                    self.phase = Phase::Stepped {
                        last,
                        starts: std::mem::take(&mut self.spare),
                    };
                }
                let Phase::Stepped { starts, .. } = &mut self.phase else {
                    unreachable!()
                };
                starts.clear();
                Effects::one(Effect::Frame(split(gap, running), starts))
            }
            Event::Present(done) => {
                let Phase::Stepped { starts, .. } = &mut self.phase else {
                    return Effects::none();
                };
                self.spare = std::mem::take(starts);
                self.phase = Phase::Presented { last };
                if self.spare.is_empty() {
                    return Effects::none();
                }
                let late = done
                    .saturating_duration_since(last)
                    .as_secs_f64()
                    .min(MAX_GAP);
                if late > 0.0 {
                    Effects::one(Effect::Delay(late, &mut self.spare))
                } else {
                    Effects::none()
                }
            }
        }
    }

    /// A frame at `at` that steps no time (prewarm, hidden), or one that caught motion up to
    /// `at`. Display-link targets run ahead of `Instant::now()`, so the clock never goes back.
    #[doc(hidden)] pub fn hold(&mut self, at: Instant) {
        self.step(Event::Hold(at));
    }

    /// The step for a frame presented at `at`. See [`split`].
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    #[doc(hidden)] pub fn begin(&mut self, at: Instant, running: bool) -> (Step, &mut Vec<TrackId>) {
        let Effects::One(Effect::Frame(step, starts)) = self.step(Event::Advance { at, running })
        else {
            unreachable!()
        };
        (step, starts)
    }

    /// Records tracks started or retargeted by a synchronous zero-dt event commit while other
    /// motion was already running, so the next [`Self::advance_core`] delays them past the gap
    /// before `at()` (and caps their first presented step at [`RESUME_STEP`]) while leaving
    /// already-running motion on real elapsed time. Does not call `at` when no track started.
    #[doc(hidden)] pub fn record_event_starts(
        &mut self,
        rt: &RuntimeCore,
        at: impl FnOnce() -> Instant,
    ) {
        let started = rt.scene.store().started();
        if started.is_empty() {
            return;
        }
        let at = at();
        self.event_starts.extend(started.iter().map(|&id| (id, at)));
    }

    /// Whether synchronous zero-dt event commits recorded tracks waiting for the next
    /// [`Self::advance_core`] to delay them past the prior frame gap.
    #[inline]
    #[doc(hidden)] pub fn has_event_starts(&self) -> bool {
        !self.event_starts.is_empty()
    }

    #[doc(hidden)] pub fn frame_step(&mut self, at: Instant, running: bool) -> Step {
        self.event_starts.clear();
        self.begin(at, running).0
    }

    /// Steps `rt` to the frame presented at `at`, in one runtime pass. `compositing`: a
    /// compositor's own animation was still running after the previous frame. Returns whether
    /// anything still animates and the seconds stepped.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn advance<S: 'static>(
        &mut self,
        rt: &mut Runtime<S>,
        at: Instant,
        compositing: bool,
    ) -> (bool, f64) {
        let (core, mut app) = rt.split_mut();
        self.advance_core(core, &mut app, at, compositing)
    }

    #[doc(hidden)] pub fn advance_core(
        &mut self,
        rt: &mut RuntimeCore,
        app: &mut dyn AppDriver,
        at: Instant,
        compositing: bool,
    ) -> (bool, f64) {
        let mut pending = std::mem::take(&mut self.event_starts);
        let (step, starts) = self.begin(at, rt.animating || compositing);
        if !pending.is_empty() {
            apply_event_starts(&mut pending, starts, rt, step, at);
        }
        rt.frame.set_frame_target(at);
        let animating = rt.frame_split(app, step.catch_up, step.dt);
        starts.extend_from_slice(rt.scene.store().started());
        self.event_starts = pending;
        (animating, step.total())
    }

    /// Re-samples an already-stepped frame forward to `at` after an off-thread stall worker
    /// presented newer poses while the main thread was blocked in a handler or `view()`.
    ///
    /// Already-running motion catches up by `min(at - last, MAX_GAP)` without re-running `poll()`,
    /// handlers, or `view()`. Tracks started or retargeted during the slow step are delayed by the
    /// same gap so they keep their first pose instead of jumping ahead.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn resample_after_stall<S: 'static>(
        &mut self,
        rt: &mut Runtime<S>,
        at: Instant,
    ) -> Option<(bool, f64)> {
        let (core, mut app) = rt.split_mut();
        self.resample_after_stall_core(core, &mut app, at)
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn resample_after_stall_core(
        &mut self,
        rt: &mut RuntimeCore,
        app: &mut dyn AppDriver,
        at: Instant,
    ) -> Option<(bool, f64)> {
        let Phase::Stepped { last, starts } = &mut self.phase else {
            return None;
        };
        if at <= *last {
            return None;
        }
        let gap = at.saturating_duration_since(*last).as_secs_f64();
        let step = split(gap, true);
        let total = step.total();
        if total <= 0.0 {
            return None;
        }
        *last = at;
        if !starts.is_empty() {
            rt.scene
                .store_mut()
                .delay(starts, total * f64::from(rt.time_scale));
        }
        rt.frame.set_frame_target(at);
        let animating = rt.resample_motion_after_stall(app, step.catch_up, step.dt);
        starts.extend_from_slice(rt.scene.store().started());
        Some((animating, total))
    }

    /// The frame last stepped to finished at `done`. When that's past its target, the motion it
    /// started holds its first pose for the overrun, so the next frame moves it about a frame
    /// rather than by how late this one was. Motion already running keeps real time.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn presented<S: 'static>(&mut self, rt: &mut Runtime<S>, done: Instant) {
        self.presented_core(rt.core_mut(), done);
    }

    #[doc(hidden)] pub fn presented_core(&mut self, rt: &mut RuntimeCore, done: Instant) {
        if let Effects::One(Effect::Delay(late, starts)) = self.step(Event::Present(done)) {
            rt.scene
                .store_mut()
                .delay(starts, late * f64::from(rt.time_scale));
        }
    }
}

#[inline]
fn event_start_delay(step: Step, at: Instant, started_at: Instant) -> f64 {
    let since = at.saturating_duration_since(started_at).as_secs_f64();
    (step.total() - since.min(step.dt)).max(0.0)
}

/// Delays tracks started by synchronous zero-dt event commits since the last frame so they
/// advance by at most `min(at - started_at, step.dt)` during the upcoming `frame_split`, while
/// keeping already-running tracks on `step.total()`. Appends the tracks to `starts` so a late
/// presentation of their first frame also holds them in [`FrameClock::presented_core`].
#[cold]
#[inline(never)]
fn apply_event_starts(
    pending: &mut Vec<(TrackId, Instant)>,
    starts: &mut Vec<TrackId>,
    rt: &mut RuntimeCore,
    step: Step,
    at: Instant,
) {
    let scale = f64::from(rt.time_scale);
    let first_at = pending[0].1;
    if pending.iter().all(|&(_, t)| t == first_at) {
        starts.extend(pending.drain(..).map(|(id, _)| id));
        let delay = event_start_delay(step, at, first_at);
        if delay > 0.0 {
            rt.scene.store_mut().delay(starts, delay * scale);
        }
    } else {
        // Multiple event timestamps before one frame: walk newest-first so a track retargeted by
        // a later event is delayed once using its latest commit time.
        let store = rt.scene.store_mut();
        let mut seen = (pending.len() > 32).then(|| {
            let mut set = rune_core::fx::FxHashSet::default();
            set.reserve(pending.len());
            set
        });
        for (id, started_at) in pending.drain(..).rev() {
            let is_new = match &mut seen {
                Some(set) => set.insert(id),
                None => !starts.contains(&id),
            };
            if !is_new {
                continue;
            }
            let delay = event_start_delay(step, at, started_at);
            if delay > 0.0 {
                let mut one = [id];
                store.delay(&mut one, delay * scale);
            }
            starts.push(id);
        }
    }
    if pending.capacity() > 64 {
        pending.shrink_to(64);
    }
}

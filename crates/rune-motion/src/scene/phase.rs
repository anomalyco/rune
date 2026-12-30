//! Where a node is in its life: present, entering, or exiting, with the two looks its presence
//! blends between. Each variant carries its own effect data, so a node can't be, say, exiting
//! while an entrance's look is still installed beside it.
//!
//! [`step`] moves the phase and returns what the scene should do, in order, instead of doing it.
//! The scene carries the acts out (`presence::Scene::apply`), so a phase change is plain data in
//! and out, and the one place that reads the effect pair can't disagree with the one that writes
//! it.
//!
//! This crate doesn't depend on rune, so the effects list here is its own small one.

use super::*;

/// Effect lanes: opacity, scale, offset x/y, size-fraction offset x/y, blur, hidden reveal,
/// drawn shape, and opacity fade window `(start, end)`.
pub(super) type Fx = [f32; 11];
pub(super) const FX_ID: Fx = [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0];

pub(super) fn fx_of(e: &Effect) -> Fx {
    let hidden = if e.reveal.is_some() { 1.0 } else { 0.0 };
    [e.opacity, e.scale, e.offset.x, e.offset.y, e.offset_fraction.x, e.offset_fraction.y, e.blur, hidden, e.draw, e.opacity_window.0, e.opacity_window.1]
}

const SPATIAL_LANES: [usize; 7] = [1, 2, 3, 4, 5, 7, 8];
const EFFECTS_LANES: [usize; 2] = [0, 6];

/// Whether `Fx` lane `k` is driven by the separate non-spatial effects curve (`opacity` and
/// `blur`) when `set_transition_opacity_motion` is installed.
#[inline]
const fn is_effects_lane(k: usize) -> bool {
    k == 0 || k == 6
}

/// Exact at both ends: `a` at 0, `b` at 1. Spatial lanes (`scale`, `offset`, `offset_fraction`,
/// `reveal`, `draw`) interpolate by `p_spatial`; effects lanes (`opacity`, `blur`) interpolate by
/// `p_fx`, with lane 0 applying `a`'s opacity window when set.
pub(super) fn lerp_fx_split(a: &Fx, b: &Fx, p_spatial: f32, p_fx: f32) -> Fx {
    let mut out: Fx = core::array::from_fn(|k| {
        let p = if is_effects_lane(k) { p_fx } else { p_spatial };
        a[k] * (1.0 - p) + b[k] * p
    });
    let (lo, hi) = (a[9], a[10]);
    if hi - lo >= crate::transition::MIN_OPACITY_WINDOW && (lo > 0.0 || hi < 1.0) {
        out[0] = if p_fx <= 0.0 {
            a[0]
        } else if p_fx >= 1.0 {
            b[0]
        } else {
            let t = ((p_fx - lo) / (hi - lo)).clamp(0.0, 1.0);
            let s = t * t * (3.0 - 2.0 * t);
            a[0] * (1.0 - s) + b[0] * s
        };
    }
    out
}

/// Exact at both ends: `a` at p = 0, `b` at p = 1. Lane 0 uses `a`'s opacity window when set.
pub(super) fn lerp_fx(a: &Fx, b: &Fx, p: f32) -> Fx {
    lerp_fx_split(a, b, p, p)
}

/// The look at spatial presence `p_spatial` and effects presence `p_fx`. Under Reduce Motion only
/// the opacity fade plays, sampled from `p_fx`.
pub(super) fn sample_fx_split(a: &Fx, b: &Fx, p_spatial: f32, p_fx: f32, reduced: bool) -> Fx {
    if reduced {
        [a[0] * (1.0 - p_fx) + b[0] * p_fx, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0]
    } else {
        lerp_fx_split(a, b, p_spatial, p_fx)
    }
}

#[cfg(test)]
pub(super) fn sample_fx(a: &Fx, b: &Fx, p: f32, reduced: bool) -> Fx {
    sample_fx_split(a, b, p, p, reduced)
}

/// Where a node is in its life, with the looks its presence blends between: `at0` at presence 0
/// (absent) and `at1` at presence 1 (present).
#[derive(Clone, Copy, Debug)]
pub(super) enum Presence {
    /// On screen. `at0` is the look it arrived from, still blended in by the presence tail a
    /// settled entrance leaves behind.
    Present { at0: Fx, at1: Fx },
    /// Entering: drawn at `at0` at presence 0, arriving at `at1` at presence 1.
    Entering { at0: Fx, at1: Fx },
    /// Removed and still drawn until its presence settles: leaving `at1` for `at0`.
    Exiting { at0: Fx, at1: Fx },
}

impl Presence {
    /// A node that has not entered yet: the placeholder a new node is built with, before its
    /// first [`step`].
    pub(super) const LANDED: Presence = Presence::Present { at0: FX_ID, at1: FX_ID };

    /// The looks at presence 0 and at presence 1.
    pub(super) fn pair(&self) -> (&Fx, &Fx) {
        let (Presence::Present { at0, at1 }
        | Presence::Entering { at0, at1 }
        | Presence::Exiting { at0, at1 }) = self;
        (at0, at1)
    }

    /// Both looks, by value.
    pub(super) fn looks(&self) -> (Fx, Fx) {
        (*self.pair().0, *self.pair().1)
    }

    pub(super) fn entering(&self) -> bool {
        matches!(self, Presence::Entering { .. })
    }

    pub(super) fn exiting(&self) -> bool {
        matches!(self, Presence::Exiting { .. })
    }

    /// Entered and on screen: no entrance or exit in flight.
    pub(super) fn resting(&self) -> bool {
        matches!(self, Presence::Present { .. })
    }

    /// The phase apps read, tagged with how many exits the node has had.
    pub(super) fn public(&self, generation: u32) -> Phase {
        match self {
            Presence::Present { .. } => Phase::Present,
            Presence::Entering { .. } => Phase::Entering,
            Presence::Exiting { .. } => Phase::Exiting { generation },
        }
    }
}

/// What asks a node's phase to change.
pub(super) enum Event {
    /// A keyed node appears: entering from `ins` when `animate`, else landing present.
    Mount { ins: Effect, animate: bool, entrance: Anim, fx_entrance: Option<Anim> },
    /// The app brought it back at spatial presence `p` and effects presence `p_fx`
    /// (a re-inserted key, or `reenter`).
    Revive { p: f32, p_fx: f32, ins: Effect, entrance: Anim, fx_entrance: Option<Anim> },
    /// The app made it present at once, with its insertion look.
    Land { ins: Effect },
    /// The app started it fully present from somewhere else (a launch, matched geometry).
    Appear,
    /// The app made it enter in place from the look it already has (Reduce Motion's fade).
    FadeIn { entrance: Anim, fx_entrance: Option<Anim>, allow_blur: bool },
    /// The app removed it at spatial presence `p` and effects presence `p_fx`, leaving with `rem`.
    Exit { p: f32, p_fx: f32, rem: Effect, exit: Anim, fx_exit: Option<Anim> },
    /// All active presence tracks reached their target: an entrance has arrived, an exit is over.
    Settle,
    /// How faded it is: `p` is the effects presence this frame (or spatial presence when no
    /// separate effects track exists), so an exit nobody can see is over.
    Faded { p: f32 },
}

/// What a phase change asks the scene to do, in order.
#[derive(Clone, Copy, Debug)]
pub(super) enum Act {
    /// Land `prop::PRESENCE` on this value.
    Land(f32),
    /// Land `prop::PRESENCE_OPACITY` on this value, creating the track if absent.
    LandFx(f32),
    /// Land `prop::PRESENCE_OPACITY` on this value only if the node already keeps one.
    LandFxIfTracked(f32),
    /// Land `prop::PRESENCE` only when the node keeps no track and already shows this value.
    LandIfNeeded(f32),
    /// Make sure `prop::PRESENCE` holds the node's current look before it runs.
    Ensure,
    /// Make sure `prop::PRESENCE_OPACITY` exists, seeding it at `seed` when newly created.
    EnsureFx(f32),
    /// Run `prop::PRESENCE` to its target.
    Run { target: f32, anim: Anim },
    /// Run `prop::PRESENCE` to its target, scaling any inherited velocity by `vel_scale` after
    /// re-solving its `(at0, at1)` look pair.
    RunScaled { target: f32, anim: Anim, vel_scale: f32 },
    /// Run `prop::PRESENCE_OPACITY` to its target.
    RunFx { target: f32, anim: Anim },
    /// Run `prop::PRESENCE_OPACITY` to its target, scaling any inherited velocity by `vel_scale`
    /// after re-solving its `(at0, at1)` look pair.
    RunFxScaled { target: f32, anim: Anim, vel_scale: f32 },
    /// The node presents again.
    Dirty,
    /// Its transform pivots here (a removal that scales).
    Anchor(Vec2),
    /// What it hides behind while it leaves.
    Reveal(Option<Reveal>),
    /// Report it in this frame's `exited` and unmount it. `Scene::frame` carries this one out
    /// itself, as it collects the list.
    Retire,
    /// Unmount it now, with no exit to play. Nothing follows it.
    Unmount,
    /// Record a motion-trace intent.
    Intent { bits: u32, seconds: f32 },
}

const MAX_ACTS: usize = 10;

/// The acts a step asks for, in order. A split-curve exit asks for at most eight, so they fit
/// inline and nothing here allocates.
pub(super) struct Acts {
    items: [Act; MAX_ACTS],
    len: usize,
}

impl Acts {
    fn none() -> Acts {
        Acts { items: [Act::Dirty; MAX_ACTS], len: 0 }
    }

    fn push(&mut self, act: Act) {
        debug_assert!(self.len < self.items.len(), "phase::Acts overflow");
        if let Some(slot) = self.items.get_mut(self.len) {
            *slot = act;
            self.len += 1;
        }
    }

    fn extend<const N: usize>(&mut self, acts: [Act; N]) {
        for act in acts {
            self.push(act);
        }
    }
}

impl IntoIterator for Acts {
    type Item = Act;
    type IntoIter = core::iter::Take<core::array::IntoIter<Act, MAX_ACTS>>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter().take(self.len)
    }
}

/// Computes the velocity multiplier for a presence track whose `(at0, at1)` look pair changed from
/// `(old0, old1)` to `(new0, new1)` across `lanes`.
///
/// Re-solving an endpoint by dividing by a small `p` or `1 - p` stretches one unit of presence in
/// screen space (and flips its sign for asymmetric transitions like `push` and `slide`). Taking
/// the smallest-magnitude `d_old / d_new` ratio (clamped to `[-1, 1]`, and `0` when active lanes
/// disagree in sign) preserves screen-space velocity on matching lanes without letting any lane
/// overshoot backward or spike in speed.
fn velocity_scale_lanes(old0: &Fx, old1: &Fx, new0: &Fx, new1: &Fx, lanes: &[usize]) -> Option<f32> {
    let mut best: Option<f32> = None;
    for &k in lanes {
        let d_new = new1[k] - new0[k];
        if !d_new.is_finite() || d_new.abs() <= 1e-6 {
            continue;
        }
        let d_old = old1[k] - old0[k];
        let r = d_old / d_new;
        if !r.is_finite() {
            return Some(0.0);
        }
        let r = r.clamp(-1.0, 1.0);
        best = Some(match best {
            None => r,
            Some(prev) if prev * r < 0.0 => 0.0,
            Some(prev) if r.abs() < prev.abs() => r,
            Some(prev) => prev,
        });
    }
    best
}

fn spatial_velocity_scale(old0: &Fx, old1: &Fx, new0: &Fx, new1: &Fx, shared_fx: bool) -> f32 {
    velocity_scale_lanes(old0, old1, new0, new1, &SPATIAL_LANES)
        .or_else(|| shared_fx.then(|| velocity_scale_lanes(old0, old1, new0, new1, &EFFECTS_LANES)).flatten())
        .unwrap_or(1.0)
}

/// Moves `state` one event on, bumping `generation` where a new exit begins, and returns what the
/// scene should do about it.
pub(super) fn step(state: &mut Presence, generation: &mut u32, event: Event) -> Acts {
    use Presence::{Entering, Exiting, Present};
    let mut acts = Acts::none();
    match event {
        Event::Mount { ins, animate, entrance, fx_entrance } => {
            let look = fx_of(&ins);
            if animate {
                acts.extend([Act::Land(0.0), Act::Run { target: 1.0, anim: entrance }]);
                if let Some(fx) = fx_entrance {
                    acts.extend([Act::LandFx(0.0), Act::RunFx { target: 1.0, anim: fx }]);
                }
                let base = entrance.curve.logical_duration();
                let seconds = fx_entrance.map_or(base, |fx| base.max(fx.curve.logical_duration()));
                acts.push(Act::Intent { bits: Intent::TRANSITION | Intent::OPACITY, seconds });
                *state = Entering { at0: look, at1: FX_ID };
            } else {
                acts.push(Act::LandIfNeeded(1.0));
                *state = Present { at0: look, at1: FX_ID };
            }
        }
        Event::Revive { p, p_fx, ins, entrance, fx_entrance } => {
            let (old0, old1) = state.looks();
            // Keep the current look at (p, p_fx), landing exactly on identity at (1, 1). When
            // reviving mid-fade, reset the fade window (lanes 9..=10) to linear as the re-solved
            // opacity lane assumes.
            let mut at0 = fx_of(&ins);
            if p > 0.001 || p_fx > 0.001 {
                let cur = lerp_fx_split(&old0, &old1, p, p_fx);
                // Solve relative to `FX_ID` (as `Event::Exit` does) so the `1e-3` floor leaves
                // lanes already resting at identity (such as scale, draw, and opacity) unchanged.
                if p > 0.001 {
                    let q = (1.0 - p).max(1e-3);
                    for k in SPATIAL_LANES {
                        at0[k] = FX_ID[k] + (cur[k] - FX_ID[k]) / q;
                    }
                }
                if p_fx > 0.001 {
                    let q_fx = (1.0 - p_fx).max(1e-3);
                    for k in EFFECTS_LANES {
                        at0[k] = FX_ID[k] + (cur[k] - FX_ID[k]) / q_fx;
                    }
                    at0[9] = 0.0;
                    at0[10] = 1.0;
                }
            }
            let vel_scale = if p > 0.001 {
                spatial_velocity_scale(&old0, &old1, &at0, &FX_ID, fx_entrance.is_none())
            } else {
                1.0
            };
            *generation += 1;
            *state = Entering { at0, at1: FX_ID };
            acts.extend([Act::Dirty, Act::RunScaled { target: 1.0, anim: entrance, vel_scale }]);
            if let Some(fx) = fx_entrance {
                let vel_scale_fx = if p_fx > 0.001 {
                    velocity_scale_lanes(&old0, &old1, &at0, &FX_ID, &EFFECTS_LANES).unwrap_or(1.0)
                } else {
                    1.0
                };
                acts.extend([Act::EnsureFx(p_fx), Act::RunFxScaled { target: 1.0, anim: fx, vel_scale: vel_scale_fx }]);
            }
            let base = entrance.curve.logical_duration();
            let seconds = fx_entrance.map_or(base, |fx| base.max(fx.curve.logical_duration()));
            acts.push(Act::Intent { bits: Intent::TRANSITION | Intent::OPACITY, seconds });
        }
        Event::Land { ins } => {
            *generation += 1;
            *state = Present { at0: fx_of(&ins), at1: FX_ID };
            acts.extend([Act::Anchor(ins.anchor), Act::Reveal(ins.reveal), Act::Land(1.0), Act::LandFxIfTracked(1.0)]);
        }
        Event::Appear => {
            // Fully present, no presence effect. Only the absent look is replaced: an exit that
            // was under way keeps the look it was leaving from.
            let at1 = state.looks().1;
            *state = Present { at0: FX_ID, at1 };
            acts.extend([Act::Land(1.0), Act::LandFxIfTracked(1.0)]);
        }
        Event::FadeIn { entrance, fx_entrance, allow_blur } => {
            let (mut at0, mut at1) = state.looks();
            if !allow_blur {
                at0[6] = 0.0;
                at1[6] = 0.0;
            }
            *state = Entering { at0, at1 };
            acts.extend([Act::Land(0.0), Act::Run { target: 1.0, anim: entrance }]);
            if let Some(fx) = fx_entrance {
                acts.extend([Act::LandFx(0.0), Act::RunFx { target: 1.0, anim: fx }]);
            }
        }
        Event::Exit { p, p_fx, rem, exit, fx_exit } => {
            if state.exiting() {
                return acts;
            }
            let (old0, old1) = state.looks();
            let cur = lerp_fx_split(&old0, &old1, p, p_fx);
            let unplayed = p < 1e-3;
            let unplayed_fx = p_fx < 1e-3;
            if unplayed_fx && cur[0] < 1.0 / 512.0 {
                // An entrance that hasn't shown anything yet (a delayed one still waiting) has
                // no exit to play.
                acts.push(Act::Unmount);
                return acts;
            }
            let mut target = fx_of(&rem);
            let mut at1 = FX_ID;
            if p < 0.999 {
                if unplayed {
                    // None of the spatial entrance has played: leave from its insertion pose.
                    for k in SPATIAL_LANES {
                        at1[k] = cur[k];
                    }
                } else {
                    let denom = p.max(1e-3);
                    for k in SPATIAL_LANES {
                        at1[k] = target[k] + (cur[k] - target[k]) / denom;
                    }
                }
            }
            if p_fx < 0.999 {
                if unplayed_fx {
                    for k in EFFECTS_LANES {
                        at1[k] = cur[k];
                    }
                } else {
                    // Mid-fade: keep the current look at p_fx, land exactly on the removal effect
                    // at 0. Reset the fade window (lanes 9..=10) to linear as assumed here.
                    target[9] = 0.0;
                    target[10] = 1.0;
                    at1[9] = 0.0;
                    at1[10] = 1.0;
                    let denom = p_fx.max(1e-3);
                    for k in EFFECTS_LANES {
                        at1[k] = target[k] + (cur[k] - target[k]) / denom;
                    }
                }
            }
            *generation += 1;
            *state = Exiting { at0: target, at1 };
            if rem.scale != 1.0 {
                acts.push(Act::Anchor(rem.anchor));
            }
            if rem.reveal.is_some() {
                acts.push(Act::Reveal(rem.reveal));
            }
            acts.push(Act::Dirty);
            if unplayed {
                acts.push(Act::Land(1.0));
                acts.push(Act::Run { target: 0.0, anim: exit });
            } else {
                let vel_scale = spatial_velocity_scale(&old0, &old1, &target, &at1, fx_exit.is_none());
                acts.push(Act::Ensure);
                acts.push(Act::RunScaled { target: 0.0, anim: exit, vel_scale });
            }
            if let Some(fx) = fx_exit {
                if unplayed_fx {
                    acts.push(Act::LandFx(1.0));
                    acts.push(Act::RunFx { target: 0.0, anim: fx });
                } else {
                    let vel_scale_fx = velocity_scale_lanes(&old0, &old1, &target, &at1, &EFFECTS_LANES).unwrap_or(1.0);
                    acts.push(Act::EnsureFx(p_fx));
                    acts.push(Act::RunFxScaled { target: 0.0, anim: fx, vel_scale: vel_scale_fx });
                }
            }
            let base = exit.curve.logical_duration();
            let seconds = fx_exit.map_or(base, |fx| base.max(fx.curve.logical_duration()));
            acts.push(Act::Intent { bits: Intent::TRANSITION | Intent::OPACITY, seconds });
        }
        Event::Settle => match state {
            Present { .. } => {}
            Entering { at0, at1 } => *state = Present { at0: *at0, at1: *at1 },
            Exiting { .. } => acts.push(Act::Retire),
        },
        Event::Faded { p } => {
            // An exit nobody can see is over: presence has faded below one 8-bit step.
            if state.exiting() {
                let (at0, at1) = state.pair();
                if lerp_fx(at0, at1, p)[0] < 1.0 / 255.0 {
                    acts.push(Act::Retire);
                }
            }
        }
    }
    acts
}

#[cfg(test)]
#[path = "phase_tests.rs"]
mod tests;

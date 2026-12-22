//! `Tx::launch` / `Tx::launch_gated` state machine, slot clipping, geometry-driven placeholder
//! clearance, and launch trace events.

#[doc(hidden)] pub mod rise;
#[doc(hidden)] pub use rise::Rise;

use crate::machine::{Attempt, Effects, Seq};

use super::*;

/// A placeholder stays clear at least this long after its input launches text (seconds)...
#[doc(hidden)] pub const PLACEHOLDER_CLEAR: f32 = 0.08;
/// ...and fades back in over this duration once the departing launch clears the source rect (seconds).
#[doc(hidden)] pub const PLACEHOLDER_FADE_IN: f32 = 0.12;
/// The bubble must clear the receiving editor by this much before its placeholder returns (points).
const PLACEHOLDER_CLEARANCE: f32 = 4.0;
/// Maximum trace events buffered between traced frames.
const MAX_TRACE_EVENTS: usize = 64;

/// A launch lifecycle event emitted to the motion trace (`ask`, `takeoff`, `land`, `miss`).
#[derive(Clone, Debug)] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct LaunchTraceEvent {
    pub ev: &'static str,
    pub target: String,
    pub from: Option<[f32; 2]>,
    pub from_clip: Option<[f32; 4]>,
    pub start: Option<[f32; 4]>,
    pub to: Option<[f32; 4]>,
    pub reason: Option<&'static str>,
}

impl LaunchTraceEvent {
    #[doc(hidden)] pub fn miss(target: String, reason: &'static str) -> Self {
        Self { ev: "miss", target, from: None, from_clip: None, start: None, to: None, reason: Some(reason) }
    }

    fn land(target: String) -> Self {
        Self { ev: "land", target, from: None, from_clip: None, start: None, to: None, reason: None }
    }

    fn ask(target: String, from: [f32; 2], from_clip: Option<[f32; 4]>) -> Self {
        Self { ev: "ask", target, from: Some(from), from_clip, start: None, to: None, reason: None }
    }
}

/// Presented visibility of a node after a paint pass, separating missing/unpainted geometry
/// (fail-closed) from a painted box clipped to zero visible area (disjoint).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum VisibleRect {
    Missing,
    ClippedOut,
    Rect([f32; 4]),
}

impl VisibleRect {
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn rect(self) -> Option<[f32; 4]> {
        match self {
            Self::Rect(r) => Some(r),
            Self::Missing | Self::ClippedOut => None,
        }
    }
}

/// Placeholder fade state for the editor that receives launched text: stays at alpha 0 while
/// a launch from `source` still intersects the receiving editor's visible box, then fades in.
///
/// `source` owns the flight. `receiver` is the editor whose placeholder waits: the source
/// itself when it stays mounted, or the input with the same keyed path under the matched ancestor
/// the commit carried it to, so the guard follows the text rather than a node no longer there.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct PlaceholderClear {
    #[doc(hidden)] pub source: NodeId,
    #[doc(hidden)] pub receiver: NodeId,
    #[doc(hidden)] pub launched_at: f64,
    #[doc(hidden)] pub cleared_at: Option<f64>,
}

/// `Tx::launch` and `El::matched` flights: each one from the frame it is asked for until it
/// lands, and the launches still waiting for their destination to mount.
#[derive(Default)]
#[doc(hidden)] pub struct Launches {
    seq: Seq,
    #[doc(hidden)] pub launches: Vec<Launch>,
    /// The editors that recently received (or launched) text, holding their placeholders clear
    /// until the departing element clears their visible rect.
    #[doc(hidden)] pub recent_sources: Vec<PlaceholderClear>,
    /// Lifecycle events queued for the next traced frame (populated only when tracing is on).
    trace_events: Vec<LaunchTraceEvent>,
}

impl Launches {
    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        shrink_vec(&mut self.launches, 16);
        shrink_vec(&mut self.recent_sources, 16);
        shrink_vec(&mut self.trace_events, 16);
    }
}

impl Drop for Launches {
    fn drop(&mut self) {
        for l in self.launches.drain(..) {
            if let Some(gate) = l.into_gate() {
                gate.set(1.0);
            }
        }
    }
}

/// One launch or matched flight, with the attempt that names it while it has no node to fly to
/// yet.
#[doc(hidden)] pub struct Launch {
    attempt: Attempt,
    #[doc(hidden)] pub phase: LaunchPhase,
}

/// Pending launch payload boxed behind [`LaunchPhase::Waiting`] so airborne launches stay compact.
#[doc(hidden)] pub struct WaitingLaunch {
    source: NodeId,
    /// The editor whose placeholder waits, from this commit's pairs; `source` until a handoff.
    receiver: NodeId,
    target: Box<str>,
    clearance: f32,
    from: [f32; 2],
    from_clip: Option<[f32; 4]>,
    source_rect: [f32; 4],
    from_fill: Option<Color>,
    gate: Option<crate::Live<f32>>,
}

/// Where a launch is between being asked for and landing.
#[doc(hidden)] pub enum LaunchPhase {
    /// `Tx::launch`: its source's text was at `from` on screen (inside `from_clip`), and it
    /// waits for the commit that mounts `target`. Its answer carries the attempt back.
    Waiting(Box<WaitingLaunch>),
    /// In the air, at the node it flies to.
    Airborne(Airborne),
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<LaunchPhase>() <= 24);
    assert!(std::mem::size_of::<Launch>() <= 32);
};

/// A flight in the air: a `Tx::launch`, which flies a path of its own, or an `El::matched`
/// flight started under `Tx::unclipped_flights`, which flies the scene's and draws outside
/// every clip until it lands.
#[doc(hidden)] pub enum Airborne {
    Launched(Box<Launched>),
    Unclipped { id: NodeId },
}

/// What moves a launch on, from being asked for to landing.
enum LaunchEvent<'a> {
    /// `Tx::launch` asked for `target` this frame, whose source's text was at `from` on screen.
    Ask { request: Box<WaitingLaunch>, tracing: bool },
    /// A commit builds: hand out the launches waiting for a destination to mount.
    Commit,
    /// The destination the launch `attempt` waited for mounted, and its flight starts there.
    TakeOff { attempt: Attempt, flight: Launched },
    /// It didn't mount, so the launch is over.
    Missed { attempt: Attempt, reason: &'static str, tracing: bool },
    /// An `El::matched` flight on `id` starts (`on`) or stops drawing outside every clip.
    Unclip { id: NodeId, on: bool },
    /// The window's flights are `flying`: the ones in the air that left them landed.
    Flights { flying: &'a [(NodeId, MRect)], tracing: bool },
}

/// What a transition asks its caller to do: find `target`'s node in the commit's tree and start
/// its path from `from`, then feed the flight back as `TakeOff`, or `Missed` when it didn't
/// mount. A launch keeps its attempt while it waits, so a late answer changes nothing.
#[doc(hidden)] pub enum LaunchEffect {
    Mount {
        attempt: Attempt,
        source: NodeId,
        receiver: NodeId,
        target: String,
        clearance: f32,
        from: [f32; 2],
        from_clip: Option<[f32; 4]>,
        source_rect: [f32; 4],
        from_fill: Option<Color>,
        gate: Option<crate::Live<f32>>,
    },
}

impl Launch {
    /// The node it flies to, once it has one.
    #[doc(hidden)] pub fn airborne_id(&self) -> Option<NodeId> {
        match &self.phase {
            LaunchPhase::Waiting(_) => None,
            LaunchPhase::Airborne(Airborne::Launched(flight)) => Some(flight.id),
            LaunchPhase::Airborne(Airborne::Unclipped { id }) => Some(*id),
        }
    }

    fn gate(&self) -> Option<&crate::Live<f32>> {
        match &self.phase {
            LaunchPhase::Waiting(w) => w.gate.as_ref(),
            LaunchPhase::Airborne(Airborne::Launched(flight)) => flight.gate.as_ref(),
            LaunchPhase::Airborne(Airborne::Unclipped { .. }) => None,
        }
    }

    fn take_gate(&mut self) -> Option<crate::Live<f32>> {
        match &mut self.phase {
            LaunchPhase::Waiting(w) => w.gate.take(),
            LaunchPhase::Airborne(Airborne::Launched(flight)) => flight.gate.take(),
            LaunchPhase::Airborne(Airborne::Unclipped { .. }) => None,
        }
    }

    fn into_gate(self) -> Option<crate::Live<f32>> {
        match self.phase {
            LaunchPhase::Waiting(w) => w.gate,
            LaunchPhase::Airborne(Airborne::Launched(flight)) => flight.gate,
            LaunchPhase::Airborne(Airborne::Unclipped { .. }) => None,
        }
    }
}

/// A launch in the air, the offsets outside the scene it flies from (where it was started,
/// plus the motion of theirs it has ridden since), the ones its last frame drew it under (none
/// before its first frame), and how fast they last moved between frames with no commit. Its
/// re-aims folded `folded` of what its flight added to them into its path, when
/// `1 - travel` was `folded_at`.
#[doc(hidden)] pub struct Launched {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub source: NodeId,
    #[doc(hidden)] pub target: String,
    #[doc(hidden)] pub rise: Option<Rise>,
    #[doc(hidden)] pub shift: [f32; 2],
    #[doc(hidden)] pub drawn: Option<Drawn>,
    #[doc(hidden)] pub drift: [f32; 2],
    /// What `shift`, `drawn` and `drift` were before this frame's first paint pass, so a
    /// repaint at the same time and commit starts again from there instead of riding twice.
    #[doc(hidden)] pub pass: Option<Pass>,
    #[doc(hidden)] pub folded: [f32; 2],
    #[doc(hidden)] pub folded_at: [f32; 2],
    /// Source screen clip `[l, t, r, b]` in logical points (the editor slot that launched it).
    #[doc(hidden)] pub from_clip: Option<[f32; 4]>,
    /// Vertical pixels above `from_clip[1]` hidden at takeoff (unrolled smoothly with `travel.x.min(travel.y)`).
    #[doc(hidden)] pub hidden_top: f32,
    /// Visible screen rect of the launching source input `[l, t, r, b]` in logical points.
    #[doc(hidden)] pub source_rect: [f32; 4],
    /// Optional gate held at `0.0` until this flight (and any peers sharing the gate) lands.
    #[doc(hidden)] pub gate: Option<crate::Live<f32>>,
}

/// The offsets outside the scene a launch's frame drew it under, at scene time `at`, after
/// commit `commit`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Drawn {
    offset: [f32; 2],
    at: f64,
    commit: u64,
}

/// A launch's state before its paint passes at scene time `now` after commit `commit`:
/// every pass of that frame starts from it.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Pass {
    now: f64,
    commit: u64,
    drawn: Option<Drawn>,
    shift: [f32; 2],
    drift: [f32; 2],
}

impl Pass {
    /// The `shift` and `drift` after drawing under `offset` at `now` after `commit`: all of
    /// the offsets' move since the last frame with no commit, and on a commit's frame as much of
    /// it as carries on their last speed. The speed is what was ridden, so a commit's jump
    /// never inflates it and a slowing glide slows it.
    fn ride(&self, now: f64, offset: [f32; 2], commit: u64) -> ([f32; 2], [f32; 2]) {
        let Some(last) = self.drawn else { return (self.shift, self.drift) };
        let dt = (now - last.at).max(0.0) as f32;
        let moved: [f32; 2] = [0, 1].map(|k| offset[k] - last.offset[k]);
        let ridden = if last.commit == commit { moved } else { [0, 1].map(|k| ride_on(moved[k], self.drift[k] * dt)) };
        let drift = if dt > 1e-6 { ridden.map(|r| r / dt) } else { self.drift };
        ([0, 1].map(|k| self.shift[k] + ridden[k]), drift)
    }
}

impl Launches {
    #[doc(hidden)] pub fn pending(&self) -> bool { self.launches.iter().any(|l| matches!(l.phase, LaunchPhase::Waiting(_))) }

    /// Sources of the launches still waiting for their destination to mount.
    #[doc(hidden)] pub fn waiting_sources(&self) -> Vec<NodeId> {
        self.launches.iter().filter_map(|l| match &l.phase {
            LaunchPhase::Waiting(w) => Some(w.source),
            _ => None,
        }).collect()
    }

    /// Resolves a waiting launch's receiver from this commit's pairs; it binds at takeoff.
    #[doc(hidden)] pub fn set_waiting_receiver(&mut self, source: NodeId, receiver: NodeId) {
        for launch in &mut self.launches {
            if let LaunchPhase::Waiting(w) = &mut launch.phase
                && w.source == source
            {
                w.receiver = receiver;
            }
        }
    }

    /// Whether any active placeholder guard belongs to an airborne launch whose bubble is still
    /// mounted in `tree`, so a mid-flight card re-match can carry its receiver along.
    #[doc(hidden)] pub fn has_live_airborne_source(&self, tree: &types::TreeState) -> bool {
        !self.recent_sources.is_empty()
            && self.recent_sources.iter().any(|e| self.has_live_airborne_from(e.source, tree))
    }

    fn has_live_airborne_from(&self, source: NodeId, tree: &types::TreeState) -> bool {
        self.launches.iter().any(|l| {
            matches!(&l.phase, LaunchPhase::Airborne(Airborne::Launched(f)) if f.source == source && tree.slot_of_id(f.id).is_some())
        })
    }

    /// Re-binds active placeholder guards when a paired card re-matches mid-flight while its
    /// launched bubble is still live in `tree`.
    #[doc(hidden)] pub fn rebind_recent_receivers(&mut self, tree: &types::TreeState, mut map: impl FnMut(NodeId) -> NodeId) {
        for idx in 0..self.recent_sources.len() {
            let source = self.recent_sources[idx].source;
            if self.has_live_airborne_from(source, tree) {
                self.recent_sources[idx].receiver = map(self.recent_sources[idx].receiver);
            }
        }
        let mut i = 0;
        while i < self.recent_sources.len() {
            let r = self.recent_sources[i].receiver;
            if self.recent_sources[i + 1..].iter().any(|later| later.receiver == r) {
                self.recent_sources.remove(i);
            } else {
                i += 1;
            }
        }
    }

    #[doc(hidden)] pub fn push_trace(&mut self, tracing: bool, ev: LaunchTraceEvent) {
        if tracing && self.trace_events.len() < MAX_TRACE_EVENTS {
            self.trace_events.push(ev);
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn take_trace_events(&mut self) -> Vec<LaunchTraceEvent> {
        std::mem::take(&mut self.trace_events)
    }

    #[doc(hidden)] pub fn release_gates(&self, released: Vec<crate::Live<f32>>) -> bool {
        let mut flipped = false;
        for gate in released {
            let still_held = self
                .launches
                .iter()
                .filter_map(Launch::gate)
                .any(|g| std::sync::Arc::ptr_eq(&g.source, &gate.source));
            if !still_held {
                flipped |= gate.set(1.0);
            }
        }
        flipped
    }

    /// `Tx::launch` asked for `target` this frame, whose source's text was at `from` on screen.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn wait(
        &mut self,
        source: NodeId,
        target: String,
        from: [f32; 2],
        from_clip: Option<[f32; 4]>,
        source_rect: [f32; 4],
        from_fill: Option<Color>,
        gate: Option<crate::Live<f32>>,
        clearance: f32,
        tracing: bool,
    ) {
        let request = Box::new(WaitingLaunch {
            source, receiver: source, target: target.into_boxed_str(), clearance,
            from, from_clip, source_rect, from_fill, gate,
        });
        self.step(LaunchEvent::Ask { request, tracing });
    }

    /// What this commit mounts, in the order they were asked for. Each launch waits for its
    /// answer (`take_off` or `miss`) before it is over.
    #[doc(hidden)] pub fn commit(&mut self) -> Vec<LaunchEffect> { self.step(LaunchEvent::Commit).0.into_iter().collect() }

    /// The destination `attempt` waited for mounted, and `flight` starts at its node.
    #[doc(hidden)] pub fn take_off(&mut self, attempt: Attempt, flight: Launched) {
        self.step(LaunchEvent::TakeOff { attempt, flight });
    }

    /// The destination `attempt` waited for didn't mount, so its launch is over.
    #[doc(hidden)] pub fn miss(&mut self, attempt: Attempt, reason: &'static str, tracing: bool) {
        self.step(LaunchEvent::Missed { attempt, reason, tracing });
    }

    /// Starts (`on`) or drops the entry for `id`'s `El::matched` flight, which draws it outside
    /// every clip until it lands. A `Tx::launch` on the same node draws it so already.
    #[doc(hidden)] pub fn unclip(&mut self, id: NodeId, on: bool) { self.step(LaunchEvent::Unclip { id, on }); }

    /// Drops the flights in the air that landed (left `flying`). Launches still waiting for
    /// their destination stay for the commit that mounts it. Returns whether any gate flipped to 1.
    #[doc(hidden)] pub fn keep(&mut self, flying: &[(NodeId, MRect)], tracing: bool) -> bool {
        self.step(LaunchEvent::Flights { flying, tracing }).1
    }

    /// One transition: the phase each event leaves a launch in, the mount attempts a commit
    /// hands out, and whether any live gate released to `1.0`.
    fn step(&mut self, event: LaunchEvent) -> (Effects<LaunchEffect>, bool) {
        match event {
            LaunchEvent::Ask { request, tracing } => {
                if let Some(g) = &request.gate { g.set(0.0); }
                if tracing {
                    self.push_trace(true, LaunchTraceEvent::ask(request.target.to_string(), request.from, request.from_clip));
                }
                let attempt = self.seq.next();
                self.launches.push(Launch { attempt, phase: LaunchPhase::Waiting(request) });
                (Effects::none(), false)
            }
            LaunchEvent::Commit => {
                let mut mounts = Effects::none();
                for launch in &self.launches {
                    if let LaunchPhase::Waiting(w) = &launch.phase {
                        mounts.push(LaunchEffect::Mount {
                            attempt: launch.attempt,
                            source: w.source,
                            receiver: w.receiver,
                            target: String::from(&*w.target),
                            clearance: w.clearance,
                            from: w.from,
                            from_clip: w.from_clip,
                            source_rect: w.source_rect,
                            from_fill: w.from_fill,
                            gate: w.gate.clone(),
                        });
                    }
                }
                (mounts, false)
            }
            LaunchEvent::TakeOff { attempt, flight } => {
                let waiting = self.launches.iter().position(|l| l.attempt == attempt && matches!(l.phase, LaunchPhase::Waiting(_)));
                let mut flipped = false;
                if let Some(at) = waiting {
                    let to = flight.id;
                    self.launches.remove(at);
                    let mut dropped_gates = Vec::new();
                    self.launches.retain_mut(|l| {
                        let drop_it = l.airborne_id() == Some(to);
                        if drop_it && let Some(g) = l.take_gate() {
                            dropped_gates.push(g);
                        }
                        !drop_it
                    });
                    self.launches.push(Launch { attempt, phase: LaunchPhase::Airborne(Airborne::Launched(Box::new(flight))) });
                    flipped = self.release_gates(dropped_gates);
                }
                (Effects::none(), flipped)
            }
            LaunchEvent::Missed { attempt, reason, tracing } => {
                let mut released = Vec::new();
                let mut missed_targets = Vec::new();
                self.launches.retain_mut(|l| {
                    let drop_it = l.attempt == attempt && matches!(l.phase, LaunchPhase::Waiting(_));
                    if drop_it && let LaunchPhase::Waiting(w) = &mut l.phase {
                        if tracing {
                            missed_targets.push(String::from(std::mem::take(&mut w.target)));
                        }
                        if let Some(g) = w.gate.take() {
                            released.push(g);
                        }
                    }
                    !drop_it
                });
                for target in missed_targets {
                    self.push_trace(tracing, LaunchTraceEvent::miss(target, reason));
                }
                let flipped = self.release_gates(released);
                (Effects::none(), flipped)
            }
            LaunchEvent::Unclip { id, on } => {
                self.launches.retain(|l| !matches!(&l.phase, LaunchPhase::Airborne(Airborne::Unclipped { id: other }) if *other == id));
                if on && !self.flying(id) {
                    let attempt = self.seq.next();
                    self.launches.push(Launch { attempt, phase: LaunchPhase::Airborne(Airborne::Unclipped { id }) });
                }
                (Effects::none(), false)
            }
            LaunchEvent::Flights { flying, tracing } => {
                let mut released = Vec::new();
                let mut landed_targets = Vec::new();
                self.launches.retain_mut(|l| {
                    let keep = l.airborne_id().is_none_or(|id| flying.iter().any(|f| f.0 == id));
                    if !keep && let LaunchPhase::Airborne(Airborne::Launched(f)) = &mut l.phase {
                        if tracing {
                            landed_targets.push(std::mem::take(&mut f.target));
                        }
                        if let Some(g) = f.gate.take() {
                            released.push(g);
                        }
                    }
                    keep
                });
                for target in landed_targets {
                    self.push_trace(tracing, LaunchTraceEvent::land(target));
                }
                let flipped = self.release_gates(released);
                (Effects::none(), flipped)
            }
        }
    }

    /// Draws outside every clip until it lands: a launch, at its own size, or an unclipped
    /// matched flight.
    #[doc(hidden)] pub fn flying(&self, id: NodeId) -> bool { self.launches.iter().any(|l| l.airborne_id() == Some(id)) }

    /// A launch in the air, which flies at its own size.
    #[doc(hidden)] pub fn launched(&self, id: NodeId) -> bool { self.flight(id).is_some() }

    /// Top screen coordinate (logical points) of the launching source rect, if airborne.
    #[doc(hidden)] pub fn source_top(&self, id: NodeId) -> Option<f32> {
        self.flight(id).map(|l| l.source_rect[1])
    }

    /// Remaining top hidden extent (physical pixels) still unrolling on an airborne launch.
    #[doc(hidden)] pub fn slot_hidden_top_px(&self, scene: &Scene, id: NodeId, scale: f32) -> f32 {
        let Some(l) = self.flight(id) else { return 0.0 };
        if l.hidden_top <= 0.5 || l.from_clip.is_none() {
            return 0.0;
        }
        let travel = scene_access::get_custom(scene, id, prop::TRAVEL).map_or(1.0, |v| v.x.min(v.y)).clamp(0.0, 1.0);
        (l.hidden_top * (1.0 - travel) * scale).max(0.0)
    }

    /// Slot clip in physical pixels for an airborne `Tx::launch`: holds the bottom edge at the
    /// launching editor's clip bottom whenever the destination top sits above it (so a rising
    /// prompt can never paint over the toolbar below it), and unrolls lines that started scrolled
    /// above the slot's top edge smoothly with flight progress (`travel.x.min(travel.y)` so
    /// launches whose vertical origin sits near their destination still unroll across x travel).
    #[doc(hidden)] pub fn slot_clip(
        &self,
        scene: &Scene,
        id: NodeId,
        drawn_top_pt: f32,
        dest_top_pt: f32,
        scale: f32,
    ) -> Option<[f32; 4]> {
        let l = self.flight(id)?;
        let fc = l.from_clip?;
        let travel = scene_access::get_custom(scene, id, prop::TRAVEL).map_or(1.0, |v| v.x.min(v.y)).clamp(0.0, 1.0);
        let rem_hidden = l.hidden_top * (1.0 - travel);
        let top_px = if rem_hidden * scale > 0.5 {
            (drawn_top_pt + rem_hidden) * scale
        } else {
            crate::render::NO_CLIP[1]
        };
        // Evaluate bottom clip dynamically against the live destination top so pre-scroll shifts
        // (e.g. attachments or sibling rows appended in the same commit) never falsely drop it.
        // A second launch can be held behind one still leaving the slot.
        // Keep that queue inside the editor even if the list is far away.
        let clips_bottom = l.rise.is_some() || dest_top_pt < fc[3];
        let bot_px = if clips_bottom { fc[3] * scale } else { crate::render::NO_CLIP[3] };
        Some([crate::render::NO_CLIP[0], top_px, crate::render::NO_CLIP[2], bot_px])
    }

    #[doc(hidden)] pub fn has_recent_sources(&self) -> bool { !self.recent_sources.is_empty() }
    #[doc(hidden)] pub fn clear_recent_sources(&mut self) { self.recent_sources.clear(); }
    #[doc(hidden)] pub fn take_recent_sources(&mut self) -> Vec<PlaceholderClear> { std::mem::take(&mut self.recent_sources) }
    #[doc(hidden)] pub fn restore_recent_sources(&mut self, recent: Vec<PlaceholderClear>) { self.recent_sources = recent; }

    /// Updates placeholder clearance after each paint pass: keeps the receiving editor's
    /// placeholder invisible while a launch from `source` overlaps its visible rect plus 4 pt,
    /// then starts the 120 ms smoothstep fade-in once a presented frame is disjoint. Missing
    /// geometry keeps it hidden until landing rather than releasing early, a painted box clipped
    /// to zero area counts as disjoint, and a mid-flight retarget back across the editor holds
    /// alpha at zero again until it re-clears.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn update_placeholder_clearance(
        &mut self,
        visible: impl Fn(NodeId) -> VisibleRect,
        mounted: impl Fn(NodeId) -> bool,
        now: f64,
    ) {
        if self.recent_sources.is_empty() {
            return;
        }
        let mut recent = std::mem::take(&mut self.recent_sources);
        self.step_recent_sources(&mut recent, visible, mounted, now);
        self.recent_sources = recent;
    }

    #[doc(hidden)] pub fn step_recent_sources(
        &self,
        recent: &mut Vec<PlaceholderClear>,
        visible: impl Fn(NodeId) -> VisibleRect,
        mounted: impl Fn(NodeId) -> bool,
        now: f64,
    ) {
        for entry in recent.iter_mut() {
            let still_overlapping = self.launches.iter().any(|l| match &l.phase {
                LaunchPhase::Waiting(w) => w.source == entry.source,
                LaunchPhase::Airborne(Airborne::Launched(f)) if f.source == entry.source => {
                    // Missing/unpainted geometry proves nothing (fail-closed); a painted box
                    // clipped to zero visible pixels has nothing on screen to overlap (disjoint).
                    match (visible(f.id), visible(entry.receiver)) {
                        (VisibleRect::Missing, _) | (_, VisibleRect::Missing) => true,
                        (VisibleRect::ClippedOut, _) | (_, VisibleRect::ClippedOut) => false,
                        (VisibleRect::Rect([fl, ft, fr, fb]), VisibleRect::Rect([el, et, er, eb])) => {
                            if fr <= fl || fb <= ft || er <= el || eb <= et {
                                return true;
                            }
                            fl < er + PLACEHOLDER_CLEARANCE
                                && fr > el - PLACEHOLDER_CLEARANCE
                                && ft < eb + PLACEHOLDER_CLEARANCE
                                && fb > et - PLACEHOLDER_CLEARANCE
                        }
                    }
                }
                _ => false,
            });
            if still_overlapping {
                entry.cleared_at = None;
            } else if entry.cleared_at.is_none() {
                entry.cleared_at = Some(now.max(entry.launched_at + f64::from(PLACEHOLDER_CLEAR)));
            }
        }
        recent.retain(|e| {
            // A binding whose receiving editor left the tree is stale (removal, rollback or a
            // replacement); keep it only while its flight is still landing somewhere.
            let live = self.has_active_launch_from(e.source) || mounted(e.receiver);
            live && e.cleared_at.is_none_or(|c| now - c < f64::from(PLACEHOLDER_FADE_IN))
        });
    }

    fn has_active_launch_from(&self, source: NodeId) -> bool {
        self.launches.iter().any(|l| match &l.phase {
            LaunchPhase::Waiting(w) => w.source == source,
            LaunchPhase::Airborne(Airborne::Launched(f)) => f.source == source,
            _ => false,
        })
    }

    /// The flight source whose guard targets `receiver`, if one holds it (tests).
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn placeholder_bound_to(&self, receiver: NodeId) -> Option<NodeId> {
        self.recent_sources.iter().rev().find(|e| e.receiver == receiver).map(|e| e.source)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn holds_placeholder(&self) -> bool { !self.recent_sources.is_empty() }

    /// Placeholder visibility multiplier for the editor receiving launched text: stays clear
    /// while the departing element still overlaps its visible box (at least 80 ms), then fades
    /// in over 120 ms once clear. `source` owns the flight; `receiver` owns the placeholder.
    #[doc(hidden)] pub fn placeholder_alpha(&self, id: NodeId, now: f64, reduced_motion: bool) -> f32 {
        if reduced_motion { return 1.0; }
        let Some(entry) = self.recent_sources.iter().rev().find(|e| e.receiver == id) else { return 1.0 };
        // Until `update_placeholder_clearance` stamps `cleared_at`, keep alpha strictly 0 so a
        // frame hitch after a fast land can never jump upward and snap back to 0 on the next frame.
        let Some(clear_at) = entry.cleared_at else { return 0.0 };
        let dt = (now - clear_at) as f32;
        if dt <= 0.0 { return 0.0; }
        if dt >= PLACEHOLDER_FADE_IN { return 1.0; }
        let u = dt / PLACEHOLDER_FADE_IN;
        u * u * (3.0 - 2.0 * u)
    }

    /// A placeholder is still clear or fading back in at `now`, so the frame clock must keep
    /// running until it is whole again.
    #[doc(hidden)] pub fn placeholder_fading(&self, now: f64, reduced_motion: bool) -> bool {
        if reduced_motion { return false; }
        self.recent_sources.iter().any(|e| match e.cleared_at {
            Some(c) => now - c < f64::from(PLACEHOLDER_FADE_IN),
            None => true,
        })
    }

    /// `source` launched text at `now`, received by `receiver`: the receiver's placeholder
    /// clears, and takeoffs whose fade is over are forgotten without evicting active peers. A new
    /// launch for the same flight or receiver replaces the old binding, so a retarget keeps one owner.
    #[doc(hidden)] pub fn launched_from(&mut self, source: NodeId, receiver: NodeId, now: f64) {
        self.recent_sources.retain(|e| {
            e.source != source
                && e.receiver != receiver
                && e.cleared_at.is_none_or(|c| now - c < f64::from(PLACEHOLDER_FADE_IN))
        });
        let cleared_at = (!self.has_active_launch_from(source)).then_some(now + f64::from(PLACEHOLDER_CLEAR));
        self.recent_sources.push(PlaceholderClear { source, receiver, launched_at: now, cleared_at });
    }

    /// The launch in the air at `id`, whose own path is what makes it a launch.
    fn flight(&self, id: NodeId) -> Option<&Launched> {
        self.launches.iter().find_map(|l| match &l.phase {
            LaunchPhase::Airborne(Airborne::Launched(f)) if f.id == id => Some(&**f),
            _ => None,
        })
    }

    fn flight_mut(&mut self, id: NodeId) -> Option<&mut Launched> {
        self.launches.iter_mut().find_map(|l| match &mut l.phase {
            LaunchPhase::Airborne(Airborne::Launched(f)) if f.id == id => Some(&mut **f),
            _ => None,
        })
    }

    /// Before its destination's layout moves mid-flight and its path restarts from where it is
    /// drawn: the offset and velocity outside the scene its last frame drew it with, which the
    /// new path takes over, so the restart keeps its place and speed. It then flies on under
    /// the offsets it was last drawn under.
    #[doc(hidden)] pub fn restart(&mut self, scene: &Scene, id: NodeId, target_x: f32) -> [rune_motion::Vec2; 2] {
        let Some(l) = self.flight_mut(id) else { return [rune_motion::Vec2::ZERO; 2] };
        let ([mut ox, oy], [mut vx, vy]) = l.blend(scene);
        // The new path takes over the bend as well as its speed. Never lift twice.
        let carried = l.carried(scene);
        if let Some(rise) = &mut l.rise {
            rise.retarget(scene, id, target_x, &mut ox, &mut vx);
        }
        l.pass = None;
        if let Some(drawn) = l.drawn {
            let travel = scene.store().sample(id, prop::TRAVEL).unwrap_or(rune_motion::Vec2::new(1.0, 1.0));
            (l.folded, l.folded_at) = (carried, [1.0 - travel.x, 1.0 - travel.y]);
            l.shift = drawn.offset;
        }
        [rune_motion::Vec2::new(ox, oy), rune_motion::Vec2::new(vx, vy)]
    }

    /// How much of the scroll under it launch `id` doesn't ride yet: what its flight adds to the
    /// offsets outside the scene, and what its re-aims folded into its path, let go as travel
    /// finishes.
    #[doc(hidden)] pub fn carried(&self, scene: &Scene, id: NodeId) -> [f32; 2] {
        self.flight(id).map_or([0.0; 2], |l| l.carried(scene))
    }

    /// How much its flight adds to the offsets outside the scene it is drawn under, and
    /// how much faster that moves it than they do.
    #[doc(hidden)] pub fn lead(&self, scene: &Scene, id: NodeId) -> [rune_motion::Vec2; 2] {
        let Some(l) = self.flight(id) else { return [rune_motion::Vec2::ZERO; 2] };
        let ([ox, oy], [vx, vy]) = l.blend(scene);
        [rune_motion::Vec2::new(ox, oy), rune_motion::Vec2::new(vx, vy)]
    }

    /// A launch leaves from where its source was seen and flies to where its destination is
    /// now: it starts under the offsets outside the scene it launched against and ends under
    /// this frame's `offset`, blending by its travel. Those offsets also glide on their own
    /// (an animated scroll, a hand), and it rides that motion as the rows around its
    /// destination do, so it keeps pace with a scrolling timeline instead of trailing it:
    /// all of their move between frames with no commit, and on a commit's frame as much as
    /// carries on their last speed. Only the rest, a commit's jump, is blended away.
    ///
    /// A frame can paint more than once (a kept scroll repaints it): each pass starts from the
    /// state before the frame's first, so the last pass alone decides. A `live` of false (an
    /// isolated capture) only reads it.
    #[doc(hidden)] pub fn offset_fix(&mut self, scene: &Scene, id: NodeId, offset: [f32; 2], commit: u64, live: bool) -> [f32; 2] {
        let Some(l) = self.flight_mut(id) else { return [0.0; 2] };
        let now = scene.now();
        let base = match l.pass {
            Some(p) if p.now == now && p.commit == commit => p,
            _ => Pass { now, commit, drawn: l.drawn, shift: l.shift, drift: l.drift },
        };
        let (shift, drift) = base.ride(now, offset, commit);
        if live {
            (l.pass, l.shift, l.drift) = (Some(base), shift, drift);
            l.drawn = Some(Drawn { offset, at: now, commit });
        }
        let travel = scene_access::get_custom(scene, id, prop::TRAVEL).unwrap_or(rune_motion::Vec2::new(1.0, 1.0));
        [(shift[0] - offset[0]) * (1.0 - travel.x), (shift[1] - offset[1]) * (1.0 - travel.y)]
    }
}

/// How much of `moved`, a commit frame's move of the offsets outside the scene, carries on
/// `expected`, the move their last speed makes in that time: up to it, in its direction.
fn ride_on(moved: f32, expected: f32) -> f32 {
    if moved * expected <= 0.0 { 0.0 } else { moved.signum() * moved.abs().min(expected.abs()) }
}

impl Launched {
    #[doc(hidden)] pub fn carried(&self, scene: &Scene) -> [f32; 2] {
        let travel = scene.store().sample(self.id, prop::TRAVEL).unwrap_or(rune_motion::Vec2::new(1.0, 1.0));
        let (blend, _) = self.blend(scene);
        let left = [1.0 - travel.x, 1.0 - travel.y];
        [0, 1].map(|k| blend[k] + if self.folded_at[k] > 1e-4 { self.folded[k] * (left[k] / self.folded_at[k]).clamp(0.0, 1.0) } else { 0.0 })
    }

    /// What its flight adds to the offsets outside the scene it is drawn under, and how much
    /// faster that moves it than they do. Drawn under `offset + (shift - offset) * (1 - travel)`
    /// with `shift` riding the offsets' own motion, so it adds `(offset - shift) * rate`.
    #[doc(hidden)] pub fn blend(&self, scene: &Scene) -> ([f32; 2], [f32; 2]) {
        let Some(Drawn { offset: last, .. }) = self.drawn else { return ([0.0; 2], [0.0; 2]) };
        let travel = scene.store().sample(self.id, prop::TRAVEL).unwrap_or(rune_motion::Vec2::new(1.0, 1.0));
        let rate = scene.store().sample_velocity(self.id, prop::TRAVEL).unwrap_or(rune_motion::Vec2::ZERO);
        let (t, r) = ([travel.x, travel.y], [rate.x, rate.y]);
        let (arc, speed) = self.rise.as_ref().map_or(([0.0; 2], [0.0; 2]), Rise::lead);
        (
            [0, 1].map(|k| arc[k] + (self.shift[k] - last[k]) * (1.0 - t[k])),
            [0, 1].map(|k| speed[k] + (last[k] - self.shift[k]) * r[k]),
        )
    }
}

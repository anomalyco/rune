//! Frame phases and the transitions that order host callbacks.

use crate::machine::Effects;
use crate::time::Instant;
use crate::window::Missed;

/// Final outcome of one [`run`](super::run) call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Outcome {
    /// The gate declined to draw (covered, occluded, suspended, backed off, waiting for a swap
    /// chain slot, or display-link Wait).
    Skipped,
    /// A frame built the same pixels already on screen and skipped presentation.
    Unchanged,
    /// Acquisition, surface reconfiguration, or a forced miss ended the frame without presenting.
    Missed,
    /// Rendering could not prepare its target (e.g. a CPU-boot frame needs the GPU or lacked a
    /// buffer, or the web host rejected unsupported native surfaces) and deferred to the host's
    /// recovery path.
    #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32"))]
    Aborted,
    /// A frame was drawn, submitted/presented, recorded on the clock and interaction tracker, and
    /// settled.
    Presented,
}

/// Which frame path [`FrameHost::gate`](super::FrameHost::gate) selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum GateKind {
    Skip,
    Draw,
    QuietTimer,
    PreStepped,
}

/// Decision returned by [`FrameHost::gate`](super::FrameHost::gate) before touching the surface.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum Gate {
    /// Do not draw a frame this turn.
    Skip,
    /// Normal acquire-before-step frame.
    Draw,
    /// Resting window or overlay woken only by a due timer: step first, and skip acquisition
    /// and presentation when nothing visible changed.
    QuietTimer,
    /// Runtime step already ran before acquiring the surface drawable: either a multi-window
    /// tooling host stepping before compositing visible windows in z-order, or an embedded Apple
    /// `CAMetalLayer` host stepping before waiting on `nextDrawable()`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    PreStepped(StepInfo),
}

impl Gate {
    #[inline(always)]
    #[doc(hidden)] pub fn kind(&self) -> GateKind {
        match self {
            Gate::Skip => GateKind::Skip,
            Gate::Draw => GateKind::Draw,
            Gate::QuietTimer => GateKind::QuietTimer,
            Gate::PreStepped(_) => GateKind::PreStepped,
        }
    }
}

/// Result of [`FrameHost::acquire`](super::FrameHost::acquire).
#[derive(Debug)]
#[doc(hidden)] pub enum Acquire<D> {
    Ready(D),
    Missed(Missed),
}

/// Why an acquired drawable must be dropped and re-acquired after the runtime stepped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ReacquireReason {
    /// Native system materials (e.g. macOS visual effect views) turned on during the step; the
    /// host rebuilds with native materials enabled before re-acquiring.
    #[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows"))]
    NativeMaterials,
    /// A handler changed `Tx::set_srgb_blend`; the surface and renderer reconfigure for the new
    /// target format before re-acquiring.
    Reblend,
    /// A content-sized overlay's committed layout changed height; resize, re-place, and
    /// reconfigure its surface before re-acquiring so the new content presents in the same frame.
    #[cfg(not(target_arch = "wasm32"))]
    ContentResize,
    /// A Metal surface needs `TextureUsages::COPY_SRC` enabled for a mid-frame backdrop copy or
    /// staged frame capture introduced during the runtime step; reconfigure before re-acquiring.
    #[cfg(any(
        all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
        target_vendor = "apple",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ))]
    SurfaceUsage,
}

/// Upper bound on post-step drawable re-acquisitions per frame (one each for content resize,
/// native materials, blend switch, and Metal `COPY_SRC` lazy upgrade).
#[doc(hidden)] pub const MAX_POST_STEP_REACQUIRES: u8 = 4;

/// Result of [`FrameHost::post_step_check`](super::FrameHost::post_step_check).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PostStepCheck {
    /// Keep the current drawable and proceed to sync and render.
    Keep,
    /// Drop the current drawable, reconfigure for `ReacquireReason`, and acquire a replacement.
    Reacquire(ReacquireReason),
    /// Drop the current drawable and treat the frame as missed (used by diagnostic miss hooks).
    #[cfg(any(test, feature = "test-hooks", feature = "frame-profile"))]
    Missed(Missed),
    /// Drop the current drawable without presenting or backing off (Wayland layer-shell
    /// content resize waiting for the compositor's matching `configure`).
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    Hold,
    /// Drop the current drawable without presenting and settle as unchanged (acquire-first
    /// Windows DX12 and macOS Metal frames whose step produced no visual change).
    #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "macos"))]
    Unchanged,
}

/// Result of [`FrameHost::prepare_render`](super::FrameHost::prepare_render).
#[derive(Debug)]
#[doc(hidden)] pub enum RenderPrep<P> {
    Ready(P),
    #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32"))]
    Abort,
}

/// Timing and motion summary carried from the runtime step into sync, render, present and settle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct StepInfo {
    /// Whether the runtime itself (before any compositor pass) reported motion still running.
    #[doc(hidden)] pub runtime_animating: bool,
    /// Whether either the runtime, native layers, or a compositor reported motion still running.
    #[doc(hidden)] pub animating: bool,
    /// Seconds stepped for this frame.
    #[doc(hidden)] pub dt: f64,
    /// CPU milliseconds spent updating and laying out the frame before rendering.
    #[doc(hidden)] pub update_ms: f64,
    /// Display-link target presentation time, when paced.
    #[doc(hidden)] pub presents_at: Option<Instant>,
}

/// Explicit phase of a single host frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Phase {
    Start,
    Gating,
    FrameMoving,
    PreReblending { stepped: bool },
    QuietStepping,
    Acquiring { stepped: bool },
    Stepping,
    PostStepChecking { reacquired: u8 },
    Reacquiring { reacquired: u8 },
    Syncing,
    Preparing,
    Rendering,
    Presenting,
    RecordingPresented,
    Settling,
    Done(Outcome),
}

impl Phase {
    #[inline(always)]
    #[doc(hidden)] pub fn outcome(self) -> Outcome {
        match self {
            Phase::Done(outcome) => outcome,
            other => unreachable!("host_step ended in non-terminal phase {other:?}"),
        }
    }
}

/// Events fed into [`step`] as each host hook finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    Begin,
    Gate(GateKind),
    FrameMoved,
    ReblendOk,
    ReblendFailed,
    QuietUnchanged,
    QuietChanged,
    Acquired,
    AcquireMissed(Missed),
    Stepped,
    PostStepKeep,
    PostStepReacquire(ReacquireReason),
    #[cfg(any(test, feature = "test-hooks", feature = "frame-profile"))]
    PostStepMissed(Missed),
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    PostStepHold,
    #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "macos"))]
    PostStepUnchanged,
    Reacquired,
    ReacquireMissed(Missed),
    Synced,
    Prepared,
    #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32"))]
    PrepareAborted,
    Rendered,
    Presented,
    Recorded,
    Settled,
}

/// Coarse host action returned by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    Gate,
    FrameMove,
    PreReblend,
    QuietStep,
    Unchanged,
    Acquire,
    Step,
    PostStepCheck,
    DropAndReacquire(ReacquireReason),
    #[cfg(any(test, feature = "test-hooks", feature = "frame-profile"))]
    DropAndMiss(Missed),
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    DropAndHold,
    #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "macos"))]
    DropAndUnchanged,
    Missed { missed: Missed, stepped: bool },
    Sync,
    Prepare,
    Render,
    Present,
    RecordPresented,
    Settle,
}

/// Pure transition function for a single host frame.
///
/// The `stepped` flag carried by `PreReblending` and `Acquiring` guarantees that a frame missed
/// after a quiet pre-step or after a post-step reconfiguration never runs the runtime a second
/// time. `PostStepChecking` caps re-acquisition to `MAX_POST_STEP_REACQUIRES` passes.
#[inline]
#[doc(hidden)] pub fn step(phase: &mut Phase, event: Event) -> Effects<Effect> {
    match (*phase, event) {
        (Phase::Start, Event::Begin) => {
            *phase = Phase::Gating;
            Effects::one(Effect::Gate)
        }
        (Phase::Gating, Event::Gate(GateKind::Skip)) => {
            *phase = Phase::Done(Outcome::Skipped);
            Effects::none()
        }
        (Phase::Gating, Event::Gate(GateKind::Draw)) => {
            *phase = Phase::FrameMoving;
            Effects::one(Effect::FrameMove)
        }
        (Phase::Gating, Event::Gate(GateKind::QuietTimer)) => {
            *phase = Phase::QuietStepping;
            Effects::one(Effect::QuietStep)
        }
        (Phase::Gating, Event::Gate(GateKind::PreStepped)) => {
            *phase = Phase::PreReblending { stepped: true };
            Effects::one(Effect::PreReblend)
        }
        (Phase::FrameMoving, Event::FrameMoved) => {
            *phase = Phase::PreReblending { stepped: false };
            Effects::one(Effect::PreReblend)
        }
        (Phase::PreReblending { stepped }, Event::ReblendOk) => {
            *phase = Phase::Acquiring { stepped };
            Effects::one(Effect::Acquire)
        }
        (Phase::PreReblending { stepped }, Event::ReblendFailed) => {
            *phase = Phase::Done(Outcome::Missed);
            Effects::one(Effect::Missed { missed: Missed::Unconfigured, stepped })
        }
        (Phase::QuietStepping, Event::QuietUnchanged) => {
            *phase = Phase::Done(Outcome::Unchanged);
            Effects::one(Effect::Unchanged)
        }
        (Phase::QuietStepping, Event::QuietChanged) => {
            *phase = Phase::Acquiring { stepped: true };
            Effects::one(Effect::Acquire)
        }
        (Phase::Acquiring { stepped: false }, Event::Acquired) => {
            *phase = Phase::Stepping;
            Effects::one(Effect::Step)
        }
        (Phase::Acquiring { stepped: true }, Event::Acquired) => {
            *phase = Phase::PostStepChecking { reacquired: 0 };
            Effects::one(Effect::PostStepCheck)
        }
        (Phase::Acquiring { stepped }, Event::AcquireMissed(missed)) => {
            *phase = Phase::Done(Outcome::Missed);
            Effects::one(Effect::Missed { missed, stepped })
        }
        (Phase::Stepping, Event::Stepped) => {
            *phase = Phase::PostStepChecking { reacquired: 0 };
            Effects::one(Effect::PostStepCheck)
        }
        (Phase::PostStepChecking { .. }, Event::PostStepKeep) => {
            *phase = Phase::Syncing;
            Effects::one(Effect::Sync)
        }
        (Phase::PostStepChecking { reacquired }, Event::PostStepReacquire(reason)) if reacquired < MAX_POST_STEP_REACQUIRES => {
            *phase = Phase::Reacquiring { reacquired: reacquired + 1 };
            Effects::one(Effect::DropAndReacquire(reason))
        }
        (Phase::PostStepChecking { .. }, Event::PostStepReacquire(_)) => {
            *phase = Phase::Syncing;
            Effects::one(Effect::Sync)
        }
        #[cfg(any(test, feature = "test-hooks", feature = "frame-profile"))]
        (Phase::PostStepChecking { .. }, Event::PostStepMissed(missed)) => {
            *phase = Phase::Done(Outcome::Missed);
            Effects::one(Effect::DropAndMiss(missed))
        }
        #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        (Phase::PostStepChecking { .. }, Event::PostStepHold) => {
            *phase = Phase::Done(Outcome::Skipped);
            Effects::one(Effect::DropAndHold)
        }
        #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "macos"))]
        (Phase::PostStepChecking { .. }, Event::PostStepUnchanged) => {
            *phase = Phase::Done(Outcome::Unchanged);
            Effects::one(Effect::DropAndUnchanged)
        }
        (Phase::Reacquiring { reacquired }, Event::Reacquired) => {
            *phase = Phase::PostStepChecking { reacquired };
            Effects::one(Effect::PostStepCheck)
        }
        (Phase::Reacquiring { .. }, Event::ReacquireMissed(missed)) => {
            *phase = Phase::Done(Outcome::Missed);
            Effects::one(Effect::Missed { missed, stepped: true })
        }
        (Phase::Syncing, Event::Synced) => {
            *phase = Phase::Preparing;
            Effects::one(Effect::Prepare)
        }
        (Phase::Preparing, Event::Prepared) => {
            *phase = Phase::Rendering;
            Effects::one(Effect::Render)
        }
        #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32"))]
        (Phase::Preparing, Event::PrepareAborted) => {
            *phase = Phase::Done(Outcome::Aborted);
            Effects::none()
        }
        (Phase::Rendering, Event::Rendered) => {
            *phase = Phase::Presenting;
            Effects::one(Effect::Present)
        }
        (Phase::Presenting, Event::Presented) => {
            *phase = Phase::RecordingPresented;
            Effects::one(Effect::RecordPresented)
        }
        (Phase::RecordingPresented, Event::Recorded) => {
            *phase = Phase::Settling;
            Effects::one(Effect::Settle)
        }
        (Phase::Settling, Event::Settled) => {
            *phase = Phase::Done(Outcome::Presented);
            Effects::none()
        }
        (state, ev) => unreachable!("invalid host_step transition: {state:?} + {ev:?}"),
    }
}

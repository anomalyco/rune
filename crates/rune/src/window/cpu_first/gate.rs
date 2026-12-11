//! `FrameDecision` gating and `LoopOnly` runtime-step dispatch for CPU-first / CPU-only windows.
//!
//! Mirrors [`WindowFrame::gate`](crate::window::host::draw) for [`FrameDecision::LoopOnly`] while
//! keeping [`FrameDecision::PoseOnly`] strictly disabled on CPU: `RuntimeCore::step_retained_pose_only`
//! / `PresentBridge::try_begin_pose_frame` requires an armed GPU buffer and intentionally leaves
//! `rt.instances` un-spliced at the arming offset, whereas `CpuPainter` rasterizes directly from
//! `rt.instances`. Active retained-layer motion therefore runs through `FrameDecision::Full`
//! (`step_retained_present_after_motion` -> `recomposite_from_base`), while idle settled retained
//! layers still admit `LoopOnly` and rigid non-retained scroll glides step in place through
//! `RuntimeCore::loop_step`.

use crate::frame::clock::FrameClock;
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::host::Host;
use crate::window::surface::{FrameDecision, LoopGate, PoseGate, TouchKind, decide_frame_path};

/// Host, window, and runtime inputs evaluated at `CpuFrame::gate` to select [`FrameDecision`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) struct CpuFrameGateInput {
    pub(in crate::window) touch: TouchKind,
    pub(in crate::window) first_frame_ready: bool,
    pub(in crate::window) full_repaint_needed: bool,
    pub(in crate::window) app_wake_pending: bool,
    pub(in crate::window) hidden: bool,
    pub(in crate::window) live_resize: bool,
    pub(in crate::window) tracing: bool,
    pub(in crate::window) virtual_clock: bool,
    pub(in crate::window) window_frame_pending: bool,
    pub(in crate::window) frame_moving: bool,
    pub(in crate::window) compositor_animating: bool,
    pub(in crate::window) compositor_draws_own: bool,
    pub(in crate::window) native_blocking: bool,
    pub(in crate::window) has_active_retained: bool,
    pub(in crate::window) has_busy_retained: bool,
}

/// Selects [`FrameDecision`] for a CPU-rendered frame via [`decide_frame_path`].
///
/// Fails closed to [`FrameDecision::Full`] before the first frame has painted, whenever a full
/// repaint or backing recovery is owed, under a virtual clock, or while retained layers are busy.
pub(in crate::window) fn decide_cpu_frame_path(input: CpuFrameGateInput) -> FrameDecision {
    let loop_gate = LoopGate {
        untouched: input.touch == TouchKind::Untouched,
        app_wake_pending: input.app_wake_pending,
        hidden: input.hidden,
        live_resize: input.live_resize,
        tracing: input.tracing,
        window_frame_pending: input.window_frame_pending,
        frame_moving: input.frame_moving,
        compositor_animating: input.compositor_animating,
        native_blocking: input.native_blocking
            || !input.first_frame_ready
            || input.full_repaint_needed
            || input.virtual_clock,
    };
    let pose_gate = PoseGate {
        touch: input.touch,
        has_active_retained: input.has_active_retained,
        has_busy_retained: input.has_busy_retained,
        runtime_allows_pose: false,
        compositor_draws_own: input.compositor_draws_own,
        srgb_matches: false,
    };
    decide_frame_path(loop_gate, pose_gate)
}

/// Consumes `Win::loop_frame` for a drawn CPU frame, computes [`FrameDecision`] through
/// [`decide_cpu_frame_path`], and records pose-gate rejection telemetry when an active retained
/// layer stays off GPU `PoseOnly`.
pub(in crate::window) fn evaluate_cpu_gate(
    host: &mut Host,
    hidden: bool,
    resizing: bool,
    owed: bool,
    force_full: bool,
) -> FrameDecision {
    #[cfg(target_os = "macos")]
    let rt_native_materials = host.app.rt().paint.native_materials();
    let (has_active_retained, has_busy_retained) = {
        let rt = host.app.rt();
        (
            rt.has_active_retained_layers(),
            rt.has_busy_retained_layers(),
        )
    };
    let (touch, first_frame_ready, live_resize, native_blocking) = match host.win.as_mut() {
        Some(l) => {
            let touch = l.loop_frame.take_touch();
            let first_frame_ready = l.first_frame.ready();
            #[cfg(target_os = "macos")]
            let live_resize =
                !hidden && (resizing || crate::platform::macos::in_live_resize(&l.window));
            #[cfg(not(target_os = "macos"))]
            let live_resize = resizing;
            #[cfg(target_os = "macos")]
            let native_blocking = l.native.materials.requires_sync()
                || l.native.native_views.requires_sync()
                || l.native.dot_cycles.requires_sync()
                || l.native.materials.native() != rt_native_materials;
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            let native_blocking = l.native.materials.native();
            #[cfg(not(any(
                target_os = "macos",
                all(target_os = "windows", feature = "windows-system-material"),
            )))]
            let native_blocking = false;
            (touch, first_frame_ready, live_resize, native_blocking)
        }
        None => (TouchKind::Other, false, resizing, true),
    };
    let tracing = host.is_tracing();
    let app_wake_pending = host.app_woken.is_pending();
    let virtual_clock = host.virtual_clock_enabled() || host.has_pending_virtual_dt();
    let window_frame_pending = host.window_motion_pending();
    let frame_moving = host.window_motion_moving();
    let compositor_animating = host.app.compositor_animating();
    let compositor_draws_own = host.app.compositor_draws_own();
    let decision = decide_cpu_frame_path(CpuFrameGateInput {
        touch,
        first_frame_ready,
        full_repaint_needed: owed || force_full,
        app_wake_pending,
        hidden,
        live_resize,
        tracing,
        virtual_clock,
        window_frame_pending,
        frame_moving,
        compositor_animating,
        compositor_draws_own,
        native_blocking,
        has_active_retained,
        has_busy_retained,
    });
    if has_active_retained && decision != FrameDecision::PoseOnly {
        let wheel_only = touch == TouchKind::WheelOnly;
        let other_input = touch == TouchKind::Other;
        let runtime_pose = host.app.rt().can_pose_only_frame();
        host.app.rt_mut().record_pose_gate_rejection(
            wheel_only,
            other_input,
            runtime_pose,
            live_resize || frame_moving,
            compositor_draws_own,
        );
    }
    decision
}

/// Runtime-step guards verified right before taking the CPU `LoopOnly` fast path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) struct CpuLoopStepGuard {
    pub(in crate::window) hidden: bool,
    pub(in crate::window) resizing: bool,
    pub(in crate::window) virtual_clock: bool,
    pub(in crate::window) app_wake_pending: bool,
}

/// Attempts one [`FrameDecision::LoopOnly`] step via [`crate::window::host::draw::loop_step`].
///
/// Returns `Some((rt.animating, dt))` when `decision == FrameDecision::LoopOnly`, no step guard
/// blocks it, and `RuntimeCore::loop_step` succeeds (mutating `rt.instances` in place under
/// `Phase::Paint` -> `FrameStage::Paint` and advancing `clock`). Otherwise returns `None` without
/// advancing `clock` so the caller falls back cleanly to `CpuFrameBackend::advance_runtime`.
pub(in crate::window) fn try_cpu_loop_step(
    decision: FrameDecision,
    guard: CpuLoopStepGuard,
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    now: Instant,
) -> Option<(bool, f64)> {
    if decision != FrameDecision::LoopOnly
        || guard.hidden
        || guard.resizing
        || guard.virtual_clock
        || guard.app_wake_pending
    {
        return None;
    }
    match crate::window::host::draw::loop_step(clock, rt, now) {
        Ok((_patched, dt)) => Some((rt.animating, dt)),
        Err(_) => None,
    }
}

/// Returns per-frame cache counts for `CpuFrame::settle`, zeroing stale counts from the prior
/// full frame whenever this frame ran `RuntimeCore::loop_step` instead of `RuntimeCore::frame`.
#[inline]
pub(in crate::window) fn settle_cache_counts(
    ran_loop_step: bool,
    rt: &RuntimeCore,
) -> crate::FrameCacheCounts {
    if ran_loop_step {
        crate::FrameCacheCounts::default()
    } else {
        rt.cache_counts()
    }
}

#[cfg(test)]
#[path = "gate_tests.rs"]
mod tests;

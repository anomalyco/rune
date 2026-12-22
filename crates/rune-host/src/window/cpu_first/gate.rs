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
use crate::window::DriverBridge;
use crate::window::host::{Host, WindowApp};
use crate::window::state::Life;
use crate::window::surface::{FrameDecision, LoopGate, PoseGate, TouchKind, decide_frame_path};

/// Host, window, and runtime inputs evaluated at `CpuFrame::gate` to select [`FrameDecision`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct CpuFrameGateInput {
    #[doc(hidden)] pub touch: TouchKind,
    #[doc(hidden)] pub first_frame_ready: bool,
    #[doc(hidden)] pub full_repaint_needed: bool,
    #[doc(hidden)] pub app_wake_pending: bool,
    #[doc(hidden)] pub hidden: bool,
    #[doc(hidden)] pub live_resize: bool,
    #[doc(hidden)] pub tracing: bool,
    #[doc(hidden)] pub virtual_clock: bool,
    #[doc(hidden)] pub window_frame_pending: bool,
    #[doc(hidden)] pub frame_moving: bool,
    #[doc(hidden)] pub compositor_animating: bool,
    #[doc(hidden)] pub compositor_draws_own: bool,
    #[doc(hidden)] pub native_blocking: bool,
    #[doc(hidden)] pub has_active_retained: bool,
    #[doc(hidden)] pub has_busy_retained: bool,
}

/// Selects [`FrameDecision`] for a CPU-rendered frame via [`decide_frame_path`].
///
/// Fails closed to [`FrameDecision::Full`] before the first frame has painted, whenever a full
/// repaint or backing recovery is owed, under a virtual clock, or while retained layers are busy.
#[doc(hidden)] pub fn decide_cpu_frame_path(input: CpuFrameGateInput) -> FrameDecision {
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
#[doc(hidden)] pub fn evaluate_cpu_gate(
    host: &mut Host,
    hidden: bool,
    resizing: bool,
    owed: bool,
    force_full: bool,
) -> FrameDecision {
    #[cfg(target_os = "macos")]
    let rt_native_materials = host.app.rt().paint.native_materials();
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
    let window_frame_pending = host.frame_move_pending();
    let frame_moving = host.frame_move_moving();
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
        has_active_retained: false,
        has_busy_retained: false,
    });
    decision
}

/// Runtime-step guards verified right before taking the CPU `LoopOnly` fast path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct CpuLoopStepGuard {
    #[doc(hidden)] pub hidden: bool,
    #[doc(hidden)] pub resizing: bool,
    #[doc(hidden)] pub virtual_clock: bool,
    #[doc(hidden)] pub app_wake_pending: bool,
}

/// Attempts one [`FrameDecision::LoopOnly`] step via [`crate::window::host::draw::loop_step`].
///
/// Returns `Some((rt.animating, dt))` when `decision == FrameDecision::LoopOnly`, no step guard
/// blocks it, and `RuntimeCore::loop_step` succeeds (mutating `rt.instances` in place under
/// `Phase::Paint` -> `FrameStage::Paint` and advancing `clock`). Otherwise returns `None` without
/// advancing `clock` so the caller falls back cleanly to `CpuFrameBackend::advance_runtime`.
#[doc(hidden)] pub fn try_cpu_loop_step(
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
#[doc(hidden)] pub fn settle_cache_counts(
    ran_loop_step: bool,
    rt: &RuntimeCore,
) -> crate::FrameCacheCounts {
    if ran_loop_step {
        crate::FrameCacheCounts::default()
    } else {
        rt.cache_counts()
    }
}

/// Restores `live_visible` and settles any deferred reveal when a visible, uncovered,
/// unminimized CPU frame passes through [`super::frame_host::CpuFrameState::finish_gate`],
/// matching GPU `WindowFrame::acquire`. Returns `true` when `live_visible` was flipped back on.
/// Evaluates `minimized` lazily so steady live frames avoid querying the windowing backend.
#[doc(hidden)] pub fn restore_cpu_live_visible(
    app: &mut dyn WindowApp,
    hidden: bool,
    life: Life,
    minimized: impl FnOnce() -> bool,
) -> bool {
    if !hidden && life.uncovered() && !app.rt().live_visible() && !minimized() {
        app.set_live_visible(true);
        app.rt_mut().settle_reveal();
        return true;
    }
    false
}

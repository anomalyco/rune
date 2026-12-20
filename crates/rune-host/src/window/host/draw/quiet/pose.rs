//! Loop-only scratch recycling, `loop_step` entry points, and `PoseOnly` frame-path resolution
//! shared by [`super`] (`Gate::QuietTimer`) and `WindowFrame`.

use crate::frame::clock::FrameClock;
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::host::WindowApp;

thread_local! {
    static LOOP_PATCHED_SCRATCH: std::cell::RefCell<Vec<u32>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes the UI-thread persistent `loop_step` patched-indices buffer (preserving capacity).
#[inline]
#[doc(hidden)] pub fn take_loop_patched_scratch() -> Vec<u32> {
    LOOP_PATCHED_SCRATCH.with(|buf| {
        let mut out = std::mem::take(&mut *buf.borrow_mut());
        out.clear();
        out
    })
}

/// Recycles a `loop_step` patched-indices buffer back into the UI-thread scratch slot (bounded).
#[inline]
#[doc(hidden)] pub fn recycle_loop_patched_scratch(mut buf: Vec<u32>) {
    buf.clear();
    if buf.capacity() > 0 && buf.capacity() <= 4096 {
        LOOP_PATCHED_SCRATCH.with(|slot| {
            let mut slot = slot.borrow_mut();
            if buf.capacity() > slot.capacity() {
                *slot = buf;
            }
        });
    }
}

/// A loop-only step for the frame presented at `at` (`Runtime::loop_step`): the instances it
/// wrote and the seconds it stepped, or why it takes an ordinary frame. The frame clock takes
/// the step only when the runtime does.
///
/// Bracketed in [`crate::frame::profile::Phase::Paint`] so `FrameDecision::LoopOnly` instance
/// patching attributes to `FrameStage::Paint` instead of uninstrumented `FrameStage::Runtime`.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub fn loop_step(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    at: Instant,
) -> Result<(Vec<u32>, f64), &'static str> {
    let mut patched = Vec::new();
    let dt = loop_step_into(clock, rt, at, &mut patched)?;
    Ok((patched, dt))
}

/// Zero-allocation steady-state variant of `loop_step` filling caller-owned `patched`.
#[doc(hidden)] pub fn loop_step_into(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    at: Instant,
    patched: &mut Vec<u32>,
) -> Result<f64, &'static str> {
    let dt = at.saturating_duration_since(clock.last()).as_secs_f64();
    {
        let _paint = crate::frame::profile::Scope::new(crate::frame::profile::Phase::Paint);
        rt.loop_step_into(dt, patched)?;
    }
    clock.frame_step(at, true);
    rt.frame.set_frame_target(at);
    Ok(dt)
}

/// Resolved frame-path decision produced by [`resolve_pose_frame_decision`] for
/// `WindowFrame::gate`.
#[doc(hidden)] pub struct ResolvedPoseDecision {
    #[doc(hidden)] pub decision: crate::window::surface::FrameDecision,
    #[doc(hidden)] pub app_wake_pending: bool,
    #[doc(hidden)] pub pose_touch: crate::window::surface::TouchKind,
    #[doc(hidden)] pub has_active_retained: bool,
    #[doc(hidden)] pub runtime_pose: Result<(), crate::present::PoseRejectReason>,
    #[doc(hidden)] pub pre_polled: bool,
}

/// Evaluates `FrameDecision` for a window frame, pre-polling a due non-mutating `poll` timer or
/// pure `app_wake_pending` before disarming an armed `PoseOnly` retained layer while failing
/// closed on `TouchKind::Other` and whenever `pre_poll_for_pose` reports `needs_full`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_pose_frame_decision(
    app: &mut dyn WindowApp,
    app_woken: &crate::window::WakeGate,
    mut loop_gate: crate::window::surface::LoopGate,
    touch: crate::window::surface::TouchKind,
    compositor_draws_own: bool,
    srgb_matches: bool,
    virtual_clock: bool,
) -> ResolvedPoseDecision {
    let has_active_retained = app.rt().has_active_retained_layers();
    if !has_active_retained {
        let has_busy_retained = app.rt().has_busy_retained_layers();
        let decision = crate::window::surface::decide_frame_path(
            loop_gate,
            crate::window::surface::PoseGate {
                touch,
                has_active_retained: false,
                has_busy_retained,
                runtime_allows_pose: false,
                compositor_draws_own,
                srgb_matches,
            },
        );
        return ResolvedPoseDecision {
            decision,
            app_wake_pending: loop_gate.app_wake_pending,
            pose_touch: touch,
            has_active_retained: false,
            runtime_pose: Err(crate::present::PoseRejectReason::NoArmedLayer),
            pre_polled: false,
        };
    }
    let host_clean_except_wake = !loop_gate.hidden
        && !loop_gate.live_resize
        && !loop_gate.tracing
        && !loop_gate.window_frame_pending
        && !loop_gate.frame_moving
        && !loop_gate.compositor_animating
        && !loop_gate.native_blocking
        && !compositor_draws_own
        && srgb_matches
        && !virtual_clock;
    let pose_touch = touch;
    let touch_ok = matches!(
        pose_touch,
        crate::window::surface::TouchKind::Untouched | crate::window::surface::TouchKind::WheelOnly
    );
    let can_drain_app_wake = loop_gate.app_wake_pending && !app.has_updates();
    let mut pre_polled = false;
    let mut pre_poll_needs_full = false;
    if host_clean_except_wake
        && touch_ok
        && (!loop_gate.app_wake_pending || can_drain_app_wake)
        && app.rt().can_pre_poll_for_pose(can_drain_app_wake)
    {
        if can_drain_app_wake {
            app_woken.clear();
        }
        let needs_full = app.driver(|rt, drv| rt.pre_poll_for_pose(drv));
        pre_polled = true;
        pre_poll_needs_full = needs_full;
        if app.rt().host.window_frame.is_some() {
            loop_gate.window_frame_pending = true;
        }
        if !needs_full && !app.has_updates() && !app_woken.is_pending() {
            loop_gate.app_wake_pending = false;
        } else if can_drain_app_wake {
            loop_gate.app_wake_pending = true;
        }
    }
    let has_busy_retained = app.rt().has_busy_retained_layers();
    let runtime_pose = if pre_poll_needs_full {
        Err(crate::present::PoseRejectReason::UnrelatedDirtyOrCommit)
    } else {
        app.rt().can_pose_only_frame()
    };
    let decision = crate::window::surface::decide_frame_path(
        loop_gate,
        crate::window::surface::PoseGate {
            touch: pose_touch,
            has_active_retained: true,
            has_busy_retained,
            runtime_allows_pose: runtime_pose.is_ok(),
            compositor_draws_own,
            srgb_matches,
        },
    );
    ResolvedPoseDecision {
        decision,
        app_wake_pending: loop_gate.app_wake_pending,
        pose_touch,
        has_active_retained: true,
        runtime_pose,
        pre_polled,
    }
}

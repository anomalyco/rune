//! Surface recovery policy and session revalidation: pre-recovery suspension/cancellation gate,
//! DirectComposition target planning, opaque automatic WARP fallback, and Windows session/display
//! revalidation without unconditional device recreation.

#[cfg(target_os = "windows")]
use super::{BackoffEvent, Host};

/// Pre-recovery gate separating close cancellation and `0x0`/minimized suspension from active
/// surface recovery so neither burns bounded `SurfaceRetries`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum RecoveryGate {
    Cancelled,
    Suspended,
    Proceed,
}

pub(in crate::window) const fn recovery_gate(
    finished: bool,
    has_window: bool,
    minimized: bool,
    inner_size: (u32, u32),
) -> RecoveryGate {
    if finished || !has_window {
        RecoveryGate::Cancelled
    } else if minimized || inner_size.0 == 0 || inner_size.1 == 0 {
        RecoveryGate::Suspended
    } else {
        RecoveryGate::Proceed
    }
}

/// Pure decision for a Windows session (`WM_WTSSESSION_CHANGE`) or display (`WM_DISPLAYCHANGE`)
/// surface revalidation pass: never unconditionally recreates a healthy device or visual.
#[cfg(any(test, target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum RevalidateAction {
    Ignore,
    SuspendUntilNonZero,
    KeepHealthy,
    InvalidateAndRedraw,
}

#[cfg(any(test, target_os = "windows"))]
#[allow(clippy::too_many_arguments)]
pub(in crate::window) const fn decide_session_revalidate(
    finished: bool,
    has_window: bool,
    cpu_draws: bool,
    terminal_latched: bool,
    minimized: bool,
    inner_size: (u32, u32),
    gpu_lost: bool,
    handover_valid: bool,
    surface_ok: bool,
) -> RevalidateAction {
    if finished || !has_window || cpu_draws || terminal_latched {
        return RevalidateAction::Ignore;
    }
    if minimized || inner_size.0 == 0 || inner_size.1 == 0 {
        return RevalidateAction::SuspendUntilNonZero;
    }
    if !gpu_lost && handover_valid && surface_ok {
        return RevalidateAction::KeepHealthy;
    }
    RevalidateAction::InvalidateAndRedraw
}

/// Snapshot of an existing Windows DirectComposition `Handover` before surface recovery.
#[cfg(any(test, target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) struct HandoverStatus {
    pub valid: bool,
    pub topmost: bool,
    pub generation: u64,
}

/// Inputs for planning how `Host::reattach` handles the Windows DirectComposition target.
#[cfg(any(test, target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) struct ReattachTargetInput {
    pub mode: crate::gpu::fallback::GpuMode,
    pub transparent: bool,
    pub policy: crate::gpu::fallback::Policy,
    pub env_swapchain: Option<wgpu::Dx12SwapchainKind>,
    pub swapchain_kind: wgpu::Dx12SwapchainKind,
    pub existing_handover: Option<HandoverStatus>,
    pub lost_handover_topmost: Option<bool>,
    pub desired_handover: super::gpu::DcompHandoverPlan,
}

/// Pure DirectComposition target plan for `Host::reattach` on Windows.
#[cfg(any(test, target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum ReattachTargetPlan {
    ReuseHandover,
    ReconstructHandover { drop_existing: bool, topmost: bool },
    WarpHwndFallback { drop_existing: bool },
    PlainHwnd { drop_existing: bool },
}

#[cfg(any(test, target_os = "windows"))]
pub(in crate::window) const fn plan_reattach_target(
    input: ReattachTargetInput,
) -> ReattachTargetPlan {
    let has_existing = input.existing_handover.is_some();
    let prefer_warp_hwnd = matches!(input.mode, crate::gpu::fallback::GpuMode::Software)
        && !input.transparent
        && matches!(input.policy, crate::gpu::fallback::Policy::Automatic)
        && rune_gpu::present_policy::warp_handover_prefers_hwnd(input.env_swapchain);
    if prefer_warp_hwnd {
        return ReattachTargetPlan::WarpHwndFallback { drop_existing: has_existing };
    }
    if !matches!(input.swapchain_kind, wgpu::Dx12SwapchainKind::DxgiFromVisual) {
        return ReattachTargetPlan::PlainHwnd { drop_existing: has_existing };
    }
    let desired_topmost = match input.desired_handover {
        super::gpu::DcompHandoverPlan::Create { topmost } => Some(topmost),
        super::gpu::DcompHandoverPlan::None => match input.existing_handover {
            Some(existing) => Some(existing.topmost),
            None => input.lost_handover_topmost,
        },
    };
    match (input.existing_handover, desired_topmost) {
        (Some(existing), Some(topmost))
            if existing.valid && existing.generation > 0 && existing.topmost == topmost =>
        {
            ReattachTargetPlan::ReuseHandover
        }
        (Some(_), Some(topmost)) => {
            ReattachTargetPlan::ReconstructHandover { drop_existing: true, topmost }
        }
        (None, Some(topmost)) => {
            ReattachTargetPlan::ReconstructHandover { drop_existing: false, topmost }
        }
        (_, None) => ReattachTargetPlan::PlainHwnd { drop_existing: has_existing },
    }
}

/// Whether an automatic opaque Windows `Host::reattach(Hardware)` that resolved to DX12 WARP
/// should release its DirectComposition target and rebuild on a plain HWND swap chain.
#[cfg(any(test, target_os = "windows"))]
pub(in crate::window) fn should_fallback_reattach_to_warp_hwnd(
    transparent: bool,
    policy: crate::gpu::fallback::Policy,
    env_swapchain: Option<wgpu::Dx12SwapchainKind>,
    has_handover: bool,
    info: &wgpu::AdapterInfo,
) -> bool {
    !transparent
        && has_handover
        && matches!(policy, crate::gpu::fallback::Policy::Automatic)
        && rune_gpu::present_policy::warp_handover_prefers_hwnd(env_swapchain)
        && rune_gpu::present_policy::is_dx12_warp(info)
}

#[cfg(target_os = "windows")]
impl Host {
    /// Revalidates this window's GPU and DirectComposition surface after a Windows session
    /// (`WM_WTSSESSION_CHANGE`) or display (`WM_DISPLAYCHANGE`) transition.
    ///
    /// Healthy devices and visuals are never recreated. Lost devices or invalid composition
    /// visuals mark the surface invalid and request a redraw (or remain suspended while `0x0` /
    /// minimized) so normal bounded recovery rebuilds them cleanly.
    pub(in crate::window) fn revalidate_surface(&mut self) {
        let terminal_latched = self.poll_gpu_loss();
        let gpu_lost = self.gpu.as_ref().is_some_and(|(gpu, _)| gpu.is_lost());
        let (cpu_draws, minimized, inner_size, handover_valid, surface_ok) = match self.win.as_ref() {
            Some(w) => {
                let s = w.window.inner_size();
                let cpu_draws = w.native.mode.cpu_draws();
                let handover_valid = if self.life.finished() || cpu_draws || terminal_latched {
                    true
                } else {
                    w.native.mode.is_handover_valid()
                };
                (cpu_draws, w.minimized(), (s.width, s.height), handover_valid, w.surface_ok && w.surface.is_some())
            }
            None => (false, false, (0, 0), true, true),
        };
        match decide_session_revalidate(
            self.life.finished(),
            self.win.is_some(),
            cpu_draws,
            terminal_latched,
            minimized,
            inner_size,
            gpu_lost,
            handover_valid,
            surface_ok,
        ) {
            RevalidateAction::Ignore => {}
            RevalidateAction::SuspendUntilNonZero => {
                if (gpu_lost || !handover_valid)
                    && let Some(w) = self.win.as_mut()
                {
                    w.surface_ok = false;
                    w.backoff_step(BackoffEvent::Lapsed);
                }
            }
            RevalidateAction::KeepHealthy => {
                if self.life.covered_by(crate::window::state::Cover::Surface) {
                    self.life.cover(crate::window::state::Cover::Surface, false);
                    if let Some(w) = self.win.as_mut() {
                        w.backoff_step(BackoffEvent::Uncovered);
                        w.request_redraw();
                    }
                }
            }
            RevalidateAction::InvalidateAndRedraw => {
                if self.life.covered_by(crate::window::state::Cover::Surface) {
                    self.life.cover(crate::window::state::Cover::Surface, false);
                }
                if let Some(w) = self.win.as_mut() {
                    w.surface_ok = false;
                    w.backoff_step(BackoffEvent::Uncovered);
                    w.timer_frame.no_longer_quiet();
                    w.loop_frame.touched();
                    w.request_redraw();
                }
            }
        }
    }
}
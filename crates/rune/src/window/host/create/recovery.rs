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

/// Result of charging a `GpuLossPolicy::Terminal` same-device surface recovery against the
/// window's bounded `SurfaceRetries` budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum TerminalSurfaceRetry {
    Proceed,
    Exhausted,
}

/// Charges one `GpuLossPolicy::Terminal` same-device surface recovery against `surface_retries`
/// using `Policy::Pinned` and `software_available = false` (a terminal window never replaces its
/// device or falls back to software). Exhausts cleanly after `SURFACE_TRIES` failures within the
/// forgiveness window so a broken composition device can never spin in an unbounded retry loop.
pub(in crate::window) fn charge_terminal_surface_retry(
    surface_retries: &mut crate::window::surface::SurfaceRetries,
    now: crate::time::Instant,
) -> TerminalSurfaceRetry {
    match surface_retries.attempt(now, crate::gpu::fallback::Policy::Pinned, false) {
        crate::window::surface::SurfaceStep::Replace { .. } => TerminalSurfaceRetry::Proceed,
        crate::window::surface::SurfaceStep::GiveUp => TerminalSurfaceRetry::Exhausted,
    }
}

/// Bounded retry outcome when a rebinding DirectComposition swap chain's first-present
/// `IDCompositionDevice::Commit` fails.
#[cfg(any(test, target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum RebindCommitFailure {
    RetryAt(crate::time::Instant),
    RetryNow,
    LatchTerminal,
}

/// Plans bounded retry/latch handling after a first-present DirectComposition commit failure.
///
/// Under `GpuLossPolicy::Terminal`, repeated failures are charged against `SurfaceRetries`
/// (`Policy::Pinned`, `software_available = false`): arming backoff while retry budget remains,
/// or consuming the final retry slot and latching terminal `SurfaceFailed` once `SURFACE_TRIES`
/// failures are reached. Under `GpuLossPolicy::Recover`, `Host::replace_lost_surface` owns the
/// replacement retry budget on the next redraw (including WARP HWND fallback or `GiveUp`).
#[cfg(any(test, target_os = "windows"))]
pub(in crate::window) fn on_rebind_commit_failure(
    policy: crate::GpuLossPolicy,
    surface_retries: &mut crate::window::surface::SurfaceRetries,
    now: crate::time::Instant,
    fallback_policy: crate::gpu::fallback::Policy,
    software_available: bool,
) -> RebindCommitFailure {
    surface_retries.note_lost();
    match policy {
        crate::GpuLossPolicy::Terminal => {
            match surface_retries.loss_retry(now, crate::gpu::fallback::Policy::Pinned, false) {
                Some(at) => RebindCommitFailure::RetryAt(at),
                None => {
                    let _ =
                        surface_retries.attempt(now, crate::gpu::fallback::Policy::Pinned, false);
                    RebindCommitFailure::LatchTerminal
                }
            }
        }
        crate::GpuLossPolicy::Recover => {
            match surface_retries.loss_retry(now, fallback_policy, software_available) {
                Some(at) => RebindCommitFailure::RetryAt(at),
                None => RebindCommitFailure::RetryNow,
            }
        }
    }
}

/// Applies a Windows first-present DirectComposition commit failure to `win`, invalidating the
/// broken `Handover`, marking the surface unconfigured, and returning `Some(reason)` when a
/// `GpuLossPolicy::Terminal` window has exhausted its bounded `SurfaceRetries` budget.
#[cfg(target_os = "windows")]
pub(in crate::window) fn handle_rebind_commit_failure(
    win: &mut crate::window::surface::Win,
    handover: crate::platform::win32::dcomp_handover::Handover,
    terminal_policy: bool,
    error: String,
) -> Option<String> {
    eprintln!("rune: the window's new swap chain couldn't take over: {error}");
    handover.invalidate();
    win.native.mode = crate::window::win32::handover::SurfaceMode::Rebinding { handover };
    win.surface_ok = false;
    win.presented = None;
    let policy = if terminal_policy {
        crate::GpuLossPolicy::Terminal
    } else {
        crate::GpuLossPolicy::Recover
    };
    match on_rebind_commit_failure(
        policy,
        &mut win.surface_retries,
        crate::time::now(),
        crate::render::Gpu::env_fallback_policy(),
        crate::gpu::fallback::software_fallback_available(),
    ) {
        RebindCommitFailure::RetryAt(at) => {
            win.backoff_step(BackoffEvent::At(at));
            None
        }
        RebindCommitFailure::RetryNow => {
            win.request_redraw();
            None
        }
        RebindCommitFailure::LatchTerminal => Some(format!(
            "the window's new swap chain couldn't take over: {error}"
        )),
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
    pub env_swapchain: Option<rune_gpu::Dx12SwapchainKind>,
    pub swapchain_kind: rune_gpu::Dx12SwapchainKind,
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
        return ReattachTargetPlan::WarpHwndFallback {
            drop_existing: has_existing,
        };
    }
    if !matches!(
        input.swapchain_kind,
        rune_gpu::Dx12SwapchainKind::DxgiFromVisual
    ) {
        return ReattachTargetPlan::PlainHwnd {
            drop_existing: has_existing,
        };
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
        (Some(_), Some(topmost)) => ReattachTargetPlan::ReconstructHandover {
            drop_existing: true,
            topmost,
        },
        (None, Some(topmost)) => ReattachTargetPlan::ReconstructHandover {
            drop_existing: false,
            topmost,
        },
        (_, None) => ReattachTargetPlan::PlainHwnd {
            drop_existing: has_existing,
        },
    }
}

/// Whether an automatic opaque Windows `Host::reattach(Hardware)` that resolved to DX12 WARP
/// should release its DirectComposition target and rebuild on a plain HWND swap chain.
#[cfg(any(test, target_os = "windows"))]
pub(in crate::window) fn should_fallback_reattach_to_warp_hwnd(
    transparent: bool,
    policy: crate::gpu::fallback::Policy,
    env_swapchain: Option<rune_gpu::Dx12SwapchainKind>,
    has_handover: bool,
    info: &rune_gpu::AdapterInfo,
) -> bool {
    !transparent
        && has_handover
        && matches!(policy, crate::gpu::fallback::Policy::Automatic)
        && rune_gpu::present_policy::warp_handover_prefers_hwnd(env_swapchain)
        && rune_gpu::present_policy::is_dx12_warp(info)
}

#[cfg(target_os = "windows")]
impl Host {
    /// Latches terminal `SurfaceFailed` and fails pending GPU subtree captures once a `Terminal`
    /// window exhausts its bounded `SurfaceRetries` budget on repeated first-present DComp commit
    /// failures.
    pub(in crate::window) fn fail_terminal_rebind_commit(&mut self, reason: String) {
        self.app
            .rt_mut()
            .fail_gpu_subtree_captures(&mut self.subtree_readbacks, &reason);
        self.latch_loss_latch(
            crate::render::loss_latch::GpuFailureKind::SurfaceFailed,
            reason,
        );
    }

    /// Revalidates this window's GPU and DirectComposition surface after a Windows session
    /// (`WM_WTSSESSION_CHANGE`) or display (`WM_DISPLAYCHANGE`) transition.
    ///
    /// Healthy devices and visuals are never recreated. Lost devices or invalid composition
    /// visuals mark the surface invalid and request a redraw (or remain suspended while `0x0` /
    /// minimized) so normal bounded recovery rebuilds them cleanly.
    pub(in crate::window) fn revalidate_surface(&mut self) {
        if let Some(w) = self.win.as_mut() {
            w.invalidate_display_hz();
        }
        let terminal_latched = self.poll_gpu_loss();
        let gpu_lost = self.gpu.as_ref().is_some_and(|(gpu, _)| gpu.is_lost());
        let (cpu_draws, minimized, inner_size, handover_valid, surface_ok) = match self.win.as_ref()
        {
            Some(w) => {
                let s = w.window.inner_size();
                let cpu_draws = w.native.mode.cpu_draws();
                let handover_valid = if self.life.finished() || cpu_draws || terminal_latched {
                    true
                } else {
                    w.native.mode.is_handover_valid()
                };
                (
                    cpu_draws,
                    w.minimized(),
                    (s.width, s.height),
                    handover_valid,
                    w.surface_ok && w.surface.is_some(),
                )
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

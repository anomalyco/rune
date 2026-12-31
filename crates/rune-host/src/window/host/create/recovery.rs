//! Surface recovery policy and session revalidation: pre-recovery suspension/cancellation gate,
//! DirectComposition target planning, opaque automatic WARP fallback, and Windows session/display
//! revalidation without unconditional device recreation.

#[cfg(target_os = "windows")]
use super::BackoffEvent;
use super::Host;

/// Pre-recovery gate separating close cancellation and `0x0`/minimized suspension from active
/// surface recovery so neither burns bounded `SurfaceRetries`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RecoveryGate {
    Cancelled,
    Suspended,
    Proceed,
}

#[doc(hidden)] pub const fn recovery_gate(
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
#[doc(hidden)] pub enum TerminalSurfaceRetry {
    Proceed,
    Exhausted,
}

/// Charges one `GpuLossPolicy::Terminal` same-device surface recovery against `surface_retries`
/// using `Policy::Pinned` and `software_available = false` (a terminal window never replaces its
/// device or falls back to software). Exhausts cleanly after `SURFACE_TRIES` failures within the
/// forgiveness window so a broken composition device can never spin in an unbounded retry loop.
#[doc(hidden)] pub fn charge_terminal_surface_retry(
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
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RebindCommitFailure {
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
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub fn on_rebind_commit_failure(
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
#[doc(hidden)] pub fn handle_rebind_commit_failure(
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
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RevalidateAction {
    Ignore,
    SuspendUntilNonZero,
    KeepHealthy,
    InvalidateAndRedraw,
}

#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub const fn decide_session_revalidate(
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
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct HandoverStatus {
    pub valid: bool,
    pub topmost: bool,
    pub generation: u64,
}

/// Inputs for planning how `Host::reattach` handles the Windows DirectComposition target.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ReattachTargetInput {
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
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ReattachTargetPlan {
    ReuseHandover,
    ReconstructHandover { drop_existing: bool, topmost: bool },
    WarpHwndFallback { drop_existing: bool },
    PlainHwnd { drop_existing: bool },
}

#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub const fn plan_reattach_target(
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
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub fn should_fallback_reattach_to_warp_hwnd(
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
    #[doc(hidden)] pub fn fail_terminal_rebind_commit(&mut self, reason: String) {
        crate::render::runtime_hooks::fail_gpu_subtree_captures(
            self.app.rt_mut(),
            &mut self.subtree_readbacks,
            &reason,
        );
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
    #[doc(hidden)] pub fn revalidate_surface(&mut self) {
        let had_deferred = if let Some(w) = self.win.as_mut() {
            let pending = w.native.settle_pace.get().deadline().is_some();
            w.invalidate_display_hz();
            w.on_settle_pace_display_changed();
            pending
        } else {
            false
        };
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
                let uncovered_now = self.life.covered_by(crate::window::state::Cover::Surface);
                if uncovered_now {
                    self.life.cover(crate::window::state::Cover::Surface, false);
                }
                if (uncovered_now || (had_deferred && self.life.uncovered()))
                    && let Some(w) = self.win.as_mut()
                {
                    if uncovered_now {
                        w.backoff_step(BackoffEvent::Uncovered);
                    }
                    w.request_redraw();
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

/// Updates the window's settled [`RenderTier`](crate::RenderTier) when GPU surface reattach
/// fails after the prior surface and device are gone: settles on
/// [`RenderTier::SoftwareCpu`](crate::RenderTier::SoftwareCpu) when falling back permanently to
/// `CpuPainter`, otherwise clears any stale prior GPU tier back to `None`.
#[doc(hidden)] pub fn apply_reattach_failure_render_tier(
    rt: &mut crate::runtime::RuntimeCore,
    settled_cpu_fallback: bool,
) {
    let next = if settled_cpu_fallback {
        Some(crate::RenderTier::SoftwareCpu)
    } else {
        None
    };
    rt.set_render_tier(next);
    rt.set_gpu_adapter_info(None);
}

/// Clears `gpu_pool` if it still upgrades to the evicted `old_gpu` or to any GPU already marked
/// lost, without dropping a healthy replacement GPU another window already installed.
#[doc(hidden)] pub fn evict_stale_gpu_pool(
    gpu_pool: &std::cell::RefCell<std::sync::Weak<crate::render::Gpu>>,
    old_gpu: Option<&std::sync::Arc<crate::render::Gpu>>,
) -> bool {
    let should_clear = {
        let pool = gpu_pool.borrow();
        match (old_gpu, pool.upgrade()) {
            (Some(old), Some(pooled)) => std::sync::Arc::ptr_eq(&pooled, old) || pooled.is_lost(),
            (None, Some(pooled)) => pooled.is_lost(),
            (_, None) => false,
        }
    };
    if should_clear {
        *gpu_pool.borrow_mut() = std::sync::Weak::default();
    }
    should_clear
}

/// Installs a freshly made device as the window's GPU, attaching the window's terminal latch to it
/// first so a loss on the new device latches (`GpuLossPolicy::Terminal`) and a latch detached by a
/// clean release re-arms, and registering the one-shot `GpuLossPolicy::Recover` wake when the
/// window is `active` (shown).
#[doc(hidden)] pub fn install_gpu(
    slot: &mut Option<(std::sync::Arc<crate::render::Gpu>, crate::render::Renderer)>,
    terminal_loss: &super::TerminalLoss,
    recover_wake: &mut crate::window::host::gpu_loss::RecoverLossWake,
    active: bool,
    gpu: std::sync::Arc<crate::render::Gpu>,
    renderer: crate::render::Renderer,
) {
    terminal_loss.attach_gpu(&gpu);
    recover_wake.bind(active, terminal_loss, &gpu);
    if !gpu.is_lost() {
        rune_core::diagnostic::reset_code(rune_core::diagnostic::DiagnosticCode::GpuDeviceLost);
    }
    *slot = Some((gpu, renderer));
}

#[doc(hidden)] pub fn report_software_fallback(window: Option<&str>) {
    let msg = format!(
        "the GPU device was lost {} times within {} minutes; falling back to the software adapter",
        crate::window::surface::SURFACE_TRIES,
        crate::gpu::fallback::FORGIVE_LOSS.as_secs() / 60,
    );
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::GpuSoftwareFallback,
        window,
        &msg,
    );
}

#[doc(hidden)] pub fn report_surface_replace_retry(window: Option<&str>, error: &str) {
    let msg = format!("could not replace the window's GPU surface, trying again: {error}");
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Error,
        rune_core::diagnostic::DiagnosticCode::GpuSurfaceReplaceRetry,
        window,
        &msg,
    );
}

#[doc(hidden)] pub fn report_surface_give_up(window: Option<&str>, reason: &str) {
    eprintln!("rune: {reason}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Fatal,
        rune_core::diagnostic::DiagnosticCode::GpuSurfaceGiveUp,
        window,
        reason,
    );
}

/// Windows fallback state for a transparent window whose GPU startup or surface recovery failed.
///
/// DirectComposition transparent windows are created with `WS_EX_NOREDIRECTIONBITMAP`, which is
/// fixed at `CreateWindowExW` time and cannot be cleared for GDI `BitBlt`. Falling back to
/// `CpuPainter` therefore recreates the `HWND` once without `WS_EX_NOREDIRECTIONBITMAP` (so
/// `rune-window` enables DWM per-pixel alpha via `DwmEnableBlurBehindWindow`) and opens it on
/// `CpuPainter` with `GpuJob::Failed` so DX12/WARP is never retried in a loop.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum TransparentCpuFallback {
    /// Normal operation: transparent windows open on the GPU / DirectComposition.
    #[default]
    None,
    /// `Host::give_up_surface` exhausted GPU recovery without an `ActiveEventLoop`; recreate the
    /// native window on `CpuPainter` on the next turn with an `ActiveEventLoop`.
    PendingRecreate { reason: String },
    /// Pinned to `CpuPainter` (`GpuJob::Failed`) on a DWM alpha-composited redirection bitmap.
    Active,
}

#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
impl TransparentCpuFallback {
    /// Whether no transparent CPU fallback has been scheduled or activated yet.
    #[inline]
    #[doc(hidden)] pub const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// Whether a deferred native-window recreation onto `CpuPainter` is waiting to run.
    #[inline]
    #[doc(hidden)] pub const fn is_pending(&self) -> bool {
        matches!(self, Self::PendingRecreate { .. })
    }

    /// Whether this window is pinned to `CpuPainter` for transparent presentation.
    #[inline]
    #[doc(hidden)] pub const fn is_active(&self) -> bool {
        matches!(self, Self::Active)
    }

    /// Transitions `PendingRecreate { reason }` to `Active` and returns `reason`, leaving `None`
    /// and `Active` unchanged.
    #[doc(hidden)] pub fn take_pending(&mut self) -> Option<String> {
        if !self.is_pending() {
            return None;
        }
        match std::mem::replace(self, Self::Active) {
            Self::PendingRecreate { reason } => Some(reason),
            Self::None | Self::Active => None,
        }
    }
}

/// Inputs for [`can_demote_surface_to_cpu`] and [`can_fallback_transparent_to_cpu`].
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DemoteCpuInput {
    pub cpu_boot_enabled: bool,
    pub finished: bool,
    pub has_window: bool,
    pub cpu_draws: bool,
    pub launcher: bool,
    pub terminal_policy: bool,
    pub transparent: bool,
    pub hwnd_flip_presented: bool,
    pub policy: crate::gpu::fallback::Policy,
    pub cpu_first: crate::CpuFirst,
}

/// Pure eligibility predicate for demoting a Windows window in place onto `CpuPainter` inside
/// `Host::give_up_surface` instead of tearing the window down.
///
/// Reuses `CpuFirst::opens_on_cpu` for transparency and `CpuFirst::Off` while also excluding
/// builds without `cpu-boot`, finished/torn-down hosts, windows already drawing on CPU (avoiding
/// loops when CPU frame 1 hits a `NeedsGpu` blocker), launchers (`WS_EX_NOREDIRECTIONBITMAP`),
/// `HWND`s that have already presented a plain DXGI flip-model swap chain (where GDI rendering
/// remains forbidden even after swap-chain destruction), `GpuLossPolicy::Terminal`, and pinned
/// adapters (`Policy::Pinned`).
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub const fn can_demote_surface_to_cpu(input: DemoteCpuInput) -> bool {
    input.cpu_boot_enabled
        && !input.finished
        && input.has_window
        && !input.cpu_draws
        && !input.launcher
        && !input.terminal_policy
        && !input.hwnd_flip_presented
        && matches!(input.policy, crate::gpu::fallback::Policy::Automatic)
        && input.cpu_first.opens_on_cpu(input.transparent, false, false)
}

/// Pure eligibility predicate for recreating a Windows transparent window onto `CpuPainter`
/// (without `WS_EX_NOREDIRECTIONBITMAP`) after GPU startup or surface recovery fails.
///
/// Unlike [`can_demote_surface_to_cpu`], `hwnd_flip_presented` is ignored because recreation
/// creates a fresh `HWND`, and `has_window` is checked by the caller so both initial `create_gpu`
/// failures (`has_window == false`) and live `give_up_surface` losses (`has_window == true`) share
/// one policy. Excludes `composition_topmost` (which reserves the caller's DirectComposition
/// `topmost = false` slot), `CpuFirst::Off`, `Policy::Pinned`, `GpuLossPolicy::Terminal`,
/// launchers, and hosts that already scheduled or activated this fallback.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub const fn can_fallback_transparent_to_cpu(
    input: DemoteCpuInput,
    fallback: &TransparentCpuFallback,
    composition_topmost: bool,
) -> bool {
    input.cpu_boot_enabled
        && !input.finished
        && !input.cpu_draws
        && fallback.is_none()
        && !input.launcher
        && !input.terminal_policy
        && input.transparent
        && !composition_topmost
        && matches!(input.policy, crate::gpu::fallback::Policy::Automatic)
        && !matches!(input.cpu_first, crate::CpuFirst::Off)
}

/// Lifecycle outcome when `Host::give_up_surface` tears down a window after GPU recovery (and any
/// eligible in-place CPU fallback) cannot keep it alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum GiveUpOutcome {
    /// Stay alive in `Life::Hidden` so a later `open()` / `show()` can recreate the window
    /// (startup `keep_running` hosts, including `App::windowless()`), or no-op if already finished.
    KeepHidden,
    /// Permanently finish the host so a non-`keep_running` app does not linger as a 0-window
    /// headless process.
    Finish { decrement_main_hosts: bool },
}

/// Decides whether `Host::give_up_surface` keeps the host hidden or finishes it once the window
/// and GPU are torn down. Matches `finish_create_core`: only non-dynamic `keep_running` hosts
/// (which includes `App::windowless()`, since `windowless()` sets `keep_running = true`) stay
/// alive without a window.
#[doc(hidden)] pub const fn decide_give_up_outcome(
    already_finished: bool,
    keep_running: bool,
    dynamic: bool,
    keeps_loop: bool,
) -> GiveUpOutcome {
    if already_finished || (keep_running && !dynamic) {
        GiveUpOutcome::KeepHidden
    } else {
        GiveUpOutcome::Finish { decrement_main_hosts: keeps_loop }
    }
}

impl Host {
    /// Runs `try_create`, retrying an eligible Windows transparent window once on `CpuPainter`
    /// (without `WS_EX_NOREDIRECTIONBITMAP`) if GPU startup fails.
    #[doc(hidden)] pub fn try_create_with_fallback(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        token: Option<String>,
        focus: bool,
    ) -> Result<(), String> {
        let result = self.try_create(event_loop, token, focus);
        #[cfg(target_os = "windows")]
        match result {
            Err(err) => return self.retry_create_transparent_on_cpu(event_loop, focus, err),
            Ok(()) if self.life.finished() => {
                if let Some(err) = self.shared.window_error() {
                    return Err(err);
                }
            }
            Ok(()) => {}
        }
        result
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn demote_cpu_input(&self) -> DemoteCpuInput {
        DemoteCpuInput {
            cpu_boot_enabled: cfg!(feature = "cpu-boot"),
            finished: self.life.finished(),
            has_window: self.win.is_some(),
            cpu_draws: self.win.as_ref().is_some_and(|w| w.native.mode.cpu_draws()),
            launcher: self.launcher(),
            terminal_policy: self.is_terminal_gpu_policy(),
            transparent: self.options.transparent,
            hwnd_flip_presented: self.win.as_ref().is_some_and(|w| w.native.hwnd_flip_presented),
            policy: crate::render::Gpu::env_fallback_policy(),
            cpu_first: self.effective_cpu_first(),
        }
    }

    pub(super) fn give_up_surface_impl(&mut self, reason: String) -> bool {
        self.assert_no_live_frame_texture();
        #[cfg(target_os = "windows")]
        {
            let demote_input = self.demote_cpu_input();
            if can_demote_surface_to_cpu(demote_input) {
                match self.demote_to_cpu() {
                    Ok(()) => {
                        let msg = format!("{reason}; falling back to the CPU renderer");
                        eprintln!("rune: {msg}");
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                            rune_core::diagnostic::DiagnosticSeverity::Degraded,
                            rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
                            self.app.rt().window_key(),
                            &msg,
                        );
                        return false;
                    }
                    Err(err) => {
                        eprintln!("rune: could not fall back to the CPU renderer: {err}");
                    }
                }
            } else if demote_input.has_window
                && can_fallback_transparent_to_cpu(
                    demote_input,
                    &self.transparent_cpu_fallback,
                    self.windows_window.composition_topmost,
                )
            {
                self.schedule_transparent_cpu_fallback(reason);
                return false;
            }
        }
        report_surface_give_up(self.app.rt().window_key(), &reason);
        let was_finished = self.life.finished();
        self.record_live_window_state();
        self.stop_showing();
        self.wind_down();
        self.release_dropping_gpu();
        self.app.rt_mut().set_render_tier(None);
        self.sync_gpu_adapter_info(None);
        self.idle = true;
        // Publish `window_error` before `close_hook` so `App::on_close` can inspect it.
        self.shared.set_window_error(Some(reason));
        if let GiveUpOutcome::Finish { decrement_main_hosts } = decide_give_up_outcome(
            was_finished,
            self.keep_running,
            self.dynamic,
            self.keeps_loop,
        ) {
            if !self.closed_for_quit_cleanup {
                self.closed_for_quit_cleanup = true;
                self.close_hook();
            }
            if !self.try_retire_as_app_owner(false, true) {
                self.finish_host();
                if decrement_main_hosts {
                    crate::quit::cleanup::on_main_host_finished();
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DemoteCpuInput, GiveUpOutcome, TransparentCpuFallback, can_demote_surface_to_cpu,
        can_fallback_transparent_to_cpu, decide_give_up_outcome,
    };
    use crate::CpuFirst;
    use crate::gpu::fallback::Policy;

    #[test]
    fn give_up_outcome_finishes_non_keep_running_and_dynamic_hosts() {
        assert_eq!(
            decide_give_up_outcome(false, false, false, true),
            GiveUpOutcome::Finish { decrement_main_hosts: true }
        );
        assert_eq!(
            decide_give_up_outcome(false, false, false, false),
            GiveUpOutcome::Finish { decrement_main_hosts: false }
        );
        assert_eq!(
            decide_give_up_outcome(false, true, true, false),
            GiveUpOutcome::Finish { decrement_main_hosts: false }
        );
        assert_eq!(
            decide_give_up_outcome(false, true, true, true),
            GiveUpOutcome::Finish { decrement_main_hosts: true }
        );
        // Startup `keep_running` and `App::windowless()` (which sets `keep_running = true`) stay alive.
        assert_eq!(decide_give_up_outcome(false, true, false, true), GiveUpOutcome::KeepHidden);
        assert_eq!(decide_give_up_outcome(false, true, false, false), GiveUpOutcome::KeepHidden);
        // Already-finished hosts are never finished or decremented twice.
        assert_eq!(decide_give_up_outcome(true, false, false, true), GiveUpOutcome::KeepHidden);
    }

    #[test]
    fn give_up_cpu_demotion_respects_policy_transparency_and_state() {
        let base = DemoteCpuInput {
            cpu_boot_enabled: true,
            finished: false,
            has_window: true,
            cpu_draws: false,
            launcher: false,
            terminal_policy: false,
            transparent: false,
            hwnd_flip_presented: false,
            policy: Policy::Automatic,
            cpu_first: CpuFirst::Auto,
        };
        assert!(can_demote_surface_to_cpu(base));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { hwnd_flip_presented: true, ..base }));
        assert!(can_demote_surface_to_cpu(DemoteCpuInput { cpu_first: CpuFirst::Gpu, ..base }));
        assert!(can_demote_surface_to_cpu(DemoteCpuInput { cpu_first: CpuFirst::Only, ..base }));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { cpu_first: CpuFirst::Off, ..base }));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { policy: Policy::Pinned, ..base }));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { transparent: true, ..base }));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { terminal_policy: true, ..base }));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { launcher: true, ..base }));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { cpu_draws: true, ..base }));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { has_window: false, ..base }));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { finished: true, ..base }));
        assert!(!can_demote_surface_to_cpu(DemoteCpuInput { cpu_boot_enabled: false, ..base }));
    }

    #[test]
    fn transparent_cpu_fallback_eligibility_and_state_transitions() {
        let base = DemoteCpuInput {
            cpu_boot_enabled: true,
            finished: false,
            has_window: true,
            cpu_draws: false,
            launcher: false,
            terminal_policy: false,
            transparent: true,
            hwnd_flip_presented: false,
            policy: Policy::Automatic,
            cpu_first: CpuFirst::Auto,
        };
        let none = TransparentCpuFallback::None;
        assert!(can_fallback_transparent_to_cpu(base, &none, false));
        // Initial create_gpu failure has no installed Win yet; callers gate has_window for live loss.
        assert!(can_fallback_transparent_to_cpu(DemoteCpuInput { has_window: false, ..base }, &none, false));
        // Recreating produces a fresh HWND, so a prior flip-model present does not block fallback.
        assert!(can_fallback_transparent_to_cpu(DemoteCpuInput { hwnd_flip_presented: true, ..base }, &none, false));
        assert!(can_fallback_transparent_to_cpu(DemoteCpuInput { cpu_first: CpuFirst::Gpu, ..base }, &none, false));
        assert!(can_fallback_transparent_to_cpu(DemoteCpuInput { cpu_first: CpuFirst::Only, ..base }, &none, false));

        assert!(!can_fallback_transparent_to_cpu(DemoteCpuInput { cpu_first: CpuFirst::Off, ..base }, &none, false));
        assert!(!can_fallback_transparent_to_cpu(DemoteCpuInput { policy: Policy::Pinned, ..base }, &none, false));
        assert!(!can_fallback_transparent_to_cpu(DemoteCpuInput { transparent: false, ..base }, &none, false));
        assert!(!can_fallback_transparent_to_cpu(base, &none, true));
        assert!(!can_fallback_transparent_to_cpu(DemoteCpuInput { terminal_policy: true, ..base }, &none, false));
        assert!(!can_fallback_transparent_to_cpu(DemoteCpuInput { launcher: true, ..base }, &none, false));
        assert!(!can_fallback_transparent_to_cpu(DemoteCpuInput { cpu_draws: true, ..base }, &none, false));
        assert!(!can_fallback_transparent_to_cpu(DemoteCpuInput { finished: true, ..base }, &none, false));
        assert!(!can_fallback_transparent_to_cpu(DemoteCpuInput { cpu_boot_enabled: false, ..base }, &none, false));

        let mut state = TransparentCpuFallback::default();
        assert!(state.is_none() && !state.is_pending() && !state.is_active());
        assert_eq!(state.take_pending(), None);
        assert!(state.is_none());

        state = TransparentCpuFallback::PendingRecreate { reason: "warp lost".into() };
        assert!(!state.is_none() && state.is_pending() && !state.is_active());
        assert!(!can_fallback_transparent_to_cpu(base, &state, false));
        assert_eq!(state.take_pending().as_deref(), Some("warp lost"));
        assert!(!state.is_none() && !state.is_pending() && state.is_active());
        assert!(!can_fallback_transparent_to_cpu(base, &state, false));
        assert_eq!(state.take_pending(), None);
        assert!(state.is_active());
    }
}

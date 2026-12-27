//! Explicit CPU-mode reason and draw-state transitions for the web host (`platform/web/gpu.rs`,
//! `web.rs`, `handover.rs`, `recovery.rs`).
//!
//! Kept under `platform/web_math` so every CPU fallback, context/device loss, restore, and
//! hand-over transition compiles and runs in native exhaustive walks off `wasm32`.

use crate::GpuFallbackStage;
use crate::machine::Effects;
use crate::window::WebStart;

use super::WebDrawKind;

/// Why a full-window web page is currently painting through `CpuCanvas` (`Draw::Cpu`).
///
/// Replaces the bare `failed: bool` on `Draw::Cpu`: only [`CpuReason::PendingGpu`] is still
/// awaiting initial CPU-first GPU startup; every other variant names the specific configured or
/// fallback cause that placed the page on the CPU canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CpuReason {
    /// Initial `CpuFirst::Auto` / `CpuFirst::Gpu` startup: painting on CPU until WebGPU/WebGL2 takes over.
    PendingGpu,
    /// Configured `CpuFirst::Only` (`RUNE_CPU_FIRST=only`): stays on CPU and never asks for GPU.
    CpuOnly,
    /// Initial GPU acquisition, surface configuration, or renderer creation failed
    /// (`GpuFallbackStage::Init`: no backend, rejected software adapter, or setup error).
    InitFailed,
    /// Browser GPU rejected Rune's primary shader (`Renderer::poll_uber_check`).
    ShaderFailed,
    /// GPU hand-over frame did not finish within `FINISH_LIMIT` (`fail_handover_timeout`).
    HandoverTimedOut,
    /// WebGL2 context was lost (`webglcontextlost`), or a WebGL2 restore failed; stays on CPU
    /// until a later `webglcontextrestored` hands back over.
    WebGlLost,
    /// WebGPU device was lost under `GpuLossPolicy::Recover`; drawing on CPU while bounded
    /// `WebGpuRecovery` retries.
    WebGpuRecovering,
    /// Bounded WebGPU device-loss recovery budget exhausted; stays on CPU permanently.
    WebGpuExhausted,
}

impl CpuReason {
    /// Initial CPU reason when a page starts on `CpuCanvas` (`Browser::start_app`).
    pub(crate) const fn for_start(start: WebStart) -> Self {
        match start {
            WebStart::CpuOnly => Self::CpuOnly,
            WebStart::CpuFirst | WebStart::CpuFirstGpu | WebStart::GpuFirst => Self::PendingGpu,
        }
    }

    /// CPU reason recorded when `Browser::gpu_came` fails to build a `GpuSide`.
    pub(crate) const fn on_pending_gpu_failed(restoring: bool) -> Self {
        if restoring {
            Self::WebGlLost
        } else {
            Self::InitFailed
        }
    }

    /// Whether this CPU canvas is still awaiting initial `CpuFirst::Auto` / `CpuFirst::Gpu` GPU hand-over.
    pub(crate) const fn awaits_initial_gpu(self) -> bool {
        matches!(self, Self::PendingGpu)
    }

    /// Whether `maybe_restore_webgl` accepts a `webglcontextrestored` event in this CPU state.
    ///
    /// [`CpuReason::PendingGpu`] is still waiting for the initial startup probe; every other CPU
    /// reason allows WebGL2 restore if a `WebglWatch` is installed on the canvas.
    pub(crate) const fn allows_webgl_restore(self) -> bool {
        !self.awaits_initial_gpu()
    }

    /// Settled window-scoped [`crate::RenderTier`] for a page drawing on `CpuCanvas` for this
    /// reason: `None` while awaiting initial GPU startup (`PendingGpu`) or bounded WebGPU
    /// device-loss recovery (`WebGpuRecovering`), matching `rune-host`, and
    /// `Some(RenderTier::SoftwareCpu)` once settled on the CPU canvas.
    pub(crate) const fn render_tier(self) -> Option<crate::RenderTier> {
        match self {
            Self::PendingGpu | Self::WebGpuRecovering => None,
            Self::CpuOnly
            | Self::InitFailed
            | Self::ShaderFailed
            | Self::HandoverTimedOut
            | Self::WebGlLost
            | Self::WebGpuExhausted => Some(crate::RenderTier::SoftwareCpu),
        }
    }
}

/// Payload-free mirror of `platform::web::gpu::Draw`, carrying [`CpuReason`] when drawing on
/// the CPU canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebDrawMode {
    Cpu(CpuReason),
    HandingOver,
    Gpu,
    ContextLost,
    TerminalFailed,
    Moving,
}

/// Events that transition [`WebDrawMode`] in `platform/web` (`handover.rs`, `recovery.rs`,
/// `frame.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebDrawEvent {
    /// WebGL2 context lost with `LossAction::PauseForRestore`.
    WebGlLostPause,
    /// WebGL2 context lost with `LossAction::FallbackToCpu`; `has_cpu_canvas` is whether
    /// `CpuCanvas::under` succeeded when transitioning from `Gpu`.
    WebGlLostFallback { has_cpu_canvas: bool },
    /// Async WebGPU shader check failed on a CPU-fallback-eligible page; `has_cpu_canvas` is
    /// whether `CpuCanvas::under` succeeded when transitioning from `Gpu`.
    ShaderFailedFallback { has_cpu_canvas: bool },
    /// Post-configure WebGPU swapchain acquisition failed on a CPU-fallback-eligible page;
    /// `has_cpu_canvas` is whether `CpuCanvas::under` succeeded when transitioning from `Gpu`.
    SwapchainFailedFallback { has_cpu_canvas: bool },
    /// `GpuLossPolicy::Terminal` latched (drops any GPU side and moves to `TerminalFailed`).
    TerminalLatch,
    /// `Browser::gpu_came` failed to build a `GpuSide` (`restoring` is `webgl_restoring`).
    PendingGpuFailed { restoring: bool },
    /// `Browser::gpu_came` built a `GpuSide` cleanly (`restoring` is `webgl_restoring`).
    PendingGpuReady { restoring: bool },
    /// `HandoverState` completed (`ReadyToFlip` -> `Done`): GPU canvas revealed, CPU removed.
    HandoverCompleted,
    /// `HandoverState` timed out after `FINISH_LIMIT` (`fail_handover_timeout`).
    HandoverTimedOut,
    /// `HandoverState` hit an uncaptured GPU error before flipping (`fail_handover_gpu_error`).
    HandoverFailed,
    /// WebGPU device lost under `GpuLossPolicy::Recover` with `ScheduleRetry` and
    /// `LossAction::PauseForRestore`.
    WebGpuLostPause,
    /// WebGPU device lost under `GpuLossPolicy::Recover` with `ScheduleRetry` and
    /// `LossAction::FallbackToCpu`; `has_cpu_canvas` is whether `CpuCanvas::under` succeeded
    /// when transitioning from `Gpu`.
    WebGpuLostFallback { has_cpu_canvas: bool },
    /// Bounded WebGPU recovery probe built a replacement `GpuSide` cleanly.
    WebGpuRecovered,
    /// Bounded WebGPU recovery exhausted on a fatal (`GpuFirst` / inline / document) page.
    WebGpuExhaustedFatal,
    /// Bounded WebGPU recovery exhausted on a full-window CPU-fallback-eligible page;
    /// `has_cpu_canvas` is whether `CpuCanvas::under` succeeded when transitioning from `Gpu`.
    WebGpuExhaustedFallback { has_cpu_canvas: bool },
}

/// Side effects the web host carries out for a [`WebDrawMode::step`] transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebDrawEffect {
    /// Drop `Draw::Gpu(side)` into `Draw::ContextLost`, clear `last_presented`, and destroy
    /// `side`.
    PauseForRestore,
    /// Destroy the detached `GpuSide` (used by `TerminalLatch` and `WebGpuExhaustedFatal`).
    ReleaseGpu,
    /// Move `Draw::Gpu` or `Draw::HandingOver` to `Draw::Cpu { reason }`, returning the detached
    /// `GpuSide` for cleanup and clearing `last_presented` when `clear_last_presented` is true.
    EnterCpu { reason: CpuReason, clear_last_presented: bool },
    /// Update an already-`Draw::Cpu` state's reason in place (no `GpuSide` to release).
    SetCpuReason(CpuReason),
    /// `CpuCanvas::under` failed while trying to fall back from `Draw::Gpu`: keep `Draw::Gpu`
    /// and follow the host's fatal / exhausted path.
    FatalNoCpuCanvas,
    /// Install the acquired `GpuSide` directly as `Draw::Gpu` (from `ContextLost`).
    InstallGpu,
    /// Move `Draw::Cpu` to `Draw::HandingOver` with the acquired `GpuSide`.
    StartHandover { restored: bool },
    /// Move `Draw::HandingOver` to `Draw::Gpu` and remove the CPU canvas.
    CompleteHandover,
    /// Emit a permanent GPU fallback notification for the given stage.
    NotifyFallback(GpuFallbackStage),
}

impl WebDrawMode {
    /// Initial CPU draw mode for start.
    #[cfg(test)]
    pub(crate) const fn start_cpu(start: WebStart) -> Self {
        Self::Cpu(CpuReason::for_start(start))
    }

    /// Coarse draw kind used by `web_frame_gate`.
    pub(crate) const fn kind(self) -> WebDrawKind {
        match self {
            Self::Cpu(_) => WebDrawKind::Cpu,
            Self::HandingOver => WebDrawKind::HandingOver,
            Self::Gpu => WebDrawKind::Gpu,
            Self::ContextLost => WebDrawKind::ContextLost,
            Self::TerminalFailed => WebDrawKind::TerminalFailed,
            Self::Moving => WebDrawKind::Moving,
        }
    }

    /// Whether `Browser::maybe_restore_webgl` may start a WebGL2 rebuild from this draw state.
    pub(crate) const fn can_restore_webgl(self) -> bool {
        match self {
            Self::Cpu(reason) => reason.allows_webgl_restore(),
            Self::ContextLost => true,
            Self::HandingOver | Self::Gpu | Self::TerminalFailed | Self::Moving => false,
        }
    }

    /// Whether bounded WebGPU recovery may probe or install a replacement device in this state.
    pub(crate) const fn can_recover_webgpu(self) -> bool {
        matches!(self, Self::Cpu(_) | Self::ContextLost)
    }

    /// Whether a full-window canvas in this draw mode may scale its backing store with browser
    /// pinch-zoom. Excludes temporary startup (`CpuReason::PendingGpu`) and transient recovery or
    /// hand-over states so Wasm linear memory stays bounded until the renderer settles.
    pub(crate) const fn allows_pinch_zoom(self) -> bool {
        match self {
            Self::Gpu => true,
            Self::Cpu(reason) => reason.render_tier().is_some(),
            Self::HandingOver | Self::ContextLost | Self::TerminalFailed | Self::Moving => false,
        }
    }

    /// Maximum `(dpr, pixel_area)` allowed when scaling a backing store for browser pinch-zoom.
    pub(crate) const fn pinch_limits(self) -> (f32, u64) {
        match self {
            Self::Cpu(_) => (
                super::cpu_canvas::CPU_PERMANENT_MAX_DPR,
                super::cpu_canvas::CPU_PERMANENT_HARD_MAX_PIXELS,
            ),
            _ => (f32::INFINITY, super::viewport_keyboard::MAX_PINCH_SURFACE_PIXELS),
        }
    }

    /// Whether `Browser::gpu_came` may accept a resolved GPU device in this draw state.
    ///
    /// Normally waits until the first CPU frame has presented (`presented`) so first-paint
    /// latency is never delayed by GPU setup. When a non-degradable `NeedsGpu` scene blocked CPU
    /// painting before frame 1 (`cpu_blocked_on_gpu`), allows the GPU to take over immediately
    /// instead of deadlocking on a blank canvas.
    pub(crate) const fn can_take_pending_gpu(
        self,
        presented: bool,
        cpu_blocked_on_gpu: bool,
        start: WebStart,
        webgl_restoring: bool,
    ) -> bool {
        let initial_takeover = start.is_cpu_first()
            && matches!(self, Self::Cpu(reason) if reason.awaits_initial_gpu());
        let webgl_restore = webgl_restoring
            && matches!(self, Self::Cpu(_) | Self::ContextLost);
        (presented || cpu_blocked_on_gpu) && (initial_takeover || webgl_restore)
    }

    /// Advances the web draw mode by one `event` and returns the host effects to perform.
    pub(crate) fn step(&mut self, event: WebDrawEvent) -> Effects<WebDrawEffect> {
        match (*self, event) {
            (Self::Gpu, WebDrawEvent::WebGlLostPause | WebDrawEvent::WebGpuLostPause) => {
                *self = Self::ContextLost;
                Effects::one(WebDrawEffect::PauseForRestore)
            }
            (Self::Gpu, WebDrawEvent::WebGlLostFallback { has_cpu_canvas: true }) => {
                *self = Self::Cpu(CpuReason::WebGlLost);
                Effects::one(WebDrawEffect::EnterCpu {
                    reason: CpuReason::WebGlLost,
                    clear_last_presented: true,
                })
            }
            (Self::HandingOver, WebDrawEvent::WebGlLostFallback { .. }) => {
                *self = Self::Cpu(CpuReason::WebGlLost);
                Effects::one(WebDrawEffect::EnterCpu {
                    reason: CpuReason::WebGlLost,
                    clear_last_presented: false,
                })
            }
            (Self::Gpu, WebDrawEvent::ShaderFailedFallback { has_cpu_canvas: true })
            | (Self::HandingOver, WebDrawEvent::ShaderFailedFallback { .. }) => {
                *self = Self::Cpu(CpuReason::ShaderFailed);
                Effects::one(WebDrawEffect::EnterCpu {
                    reason: CpuReason::ShaderFailed,
                    clear_last_presented: true,
                })
            }
            (Self::Gpu, WebDrawEvent::SwapchainFailedFallback { has_cpu_canvas: true })
            | (Self::HandingOver, WebDrawEvent::SwapchainFailedFallback { .. }) => {
                *self = Self::Cpu(CpuReason::InitFailed);
                Effects::one(WebDrawEffect::EnterCpu {
                    reason: CpuReason::InitFailed,
                    clear_last_presented: true,
                })
            }
            (Self::Gpu, WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: true }) => {
                *self = Self::Cpu(CpuReason::WebGpuRecovering);
                Effects::one(WebDrawEffect::EnterCpu {
                    reason: CpuReason::WebGpuRecovering,
                    clear_last_presented: true,
                })
            }
            (Self::HandingOver, WebDrawEvent::WebGpuLostFallback { .. }) => {
                *self = Self::Cpu(CpuReason::WebGpuRecovering);
                Effects::one(WebDrawEffect::EnterCpu {
                    reason: CpuReason::WebGpuRecovering,
                    clear_last_presented: false,
                })
            }
            (Self::Gpu, WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas: true })
            | (Self::HandingOver, WebDrawEvent::WebGpuExhaustedFallback { .. }) => {
                *self = Self::Cpu(CpuReason::WebGpuExhausted);
                Effects::one(WebDrawEffect::EnterCpu {
                    reason: CpuReason::WebGpuExhausted,
                    clear_last_presented: true,
                })
            }
            (Self::Cpu(_), WebDrawEvent::WebGpuExhaustedFallback { .. }) => {
                *self = Self::Cpu(CpuReason::WebGpuExhausted);
                Effects::one(WebDrawEffect::SetCpuReason(CpuReason::WebGpuExhausted))
            }
            (
                Self::Gpu,
                WebDrawEvent::WebGlLostFallback { has_cpu_canvas: false }
                | WebDrawEvent::ShaderFailedFallback { has_cpu_canvas: false }
                | WebDrawEvent::SwapchainFailedFallback { has_cpu_canvas: false }
                | WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: false }
                | WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas: false },
            ) => Effects::one(WebDrawEffect::FatalNoCpuCanvas),
            (Self::HandingOver, WebDrawEvent::HandoverTimedOut) => {
                *self = Self::Cpu(CpuReason::HandoverTimedOut);
                Effects::one(WebDrawEffect::EnterCpu {
                    reason: CpuReason::HandoverTimedOut,
                    clear_last_presented: false,
                })
            }
            (Self::HandingOver, WebDrawEvent::HandoverFailed) => {
                *self = Self::Cpu(CpuReason::InitFailed);
                Effects::one(WebDrawEffect::EnterCpu {
                    reason: CpuReason::InitFailed,
                    clear_last_presented: false,
                })
            }
            (Self::Gpu | Self::HandingOver, WebDrawEvent::TerminalLatch) => {
                *self = Self::TerminalFailed;
                Effects::one(WebDrawEffect::ReleaseGpu)
            }
            (_, WebDrawEvent::TerminalLatch) => {
                *self = Self::TerminalFailed;
                Effects::none()
            }
            (Self::Cpu(_), WebDrawEvent::PendingGpuFailed { restoring }) => {
                let reason = CpuReason::on_pending_gpu_failed(restoring);
                let stage = if restoring {
                    GpuFallbackStage::DeviceLost
                } else {
                    GpuFallbackStage::Init
                };
                *self = Self::Cpu(reason);
                Effects::two(
                    WebDrawEffect::SetCpuReason(reason),
                    WebDrawEffect::NotifyFallback(stage),
                )
            }
            (_, WebDrawEvent::PendingGpuFailed { restoring }) => {
                let stage = if restoring {
                    GpuFallbackStage::DeviceLost
                } else {
                    GpuFallbackStage::Init
                };
                Effects::one(WebDrawEffect::NotifyFallback(stage))
            }
            (Self::ContextLost, WebDrawEvent::PendingGpuReady { .. } | WebDrawEvent::WebGpuRecovered) => {
                *self = Self::Gpu;
                Effects::one(WebDrawEffect::InstallGpu)
            }
            (Self::Cpu(_), WebDrawEvent::PendingGpuReady { restoring }) => {
                *self = Self::HandingOver;
                Effects::one(WebDrawEffect::StartHandover { restored: restoring })
            }
            (Self::Cpu(_), WebDrawEvent::WebGpuRecovered) => {
                *self = Self::HandingOver;
                Effects::one(WebDrawEffect::StartHandover { restored: true })
            }
            (Self::HandingOver, WebDrawEvent::HandoverCompleted) => {
                *self = Self::Gpu;
                Effects::one(WebDrawEffect::CompleteHandover)
            }
            (Self::Gpu | Self::HandingOver, WebDrawEvent::WebGpuExhaustedFatal) => {
                *self = Self::ContextLost;
                Effects::one(WebDrawEffect::ReleaseGpu)
            }
            _ => Effects::none(),
        }
    }
}

#[cfg(test)]
#[path = "draw_mode_tests.rs"]
mod tests;

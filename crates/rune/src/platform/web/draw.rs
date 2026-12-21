//! Web canvas draw ownership (`Draw`) and state transitions driven by
//! `platform::web_math::draw_mode::WebDrawMode`.

use super::{
    cpu_canvas,
    gpu::{DoneBarrier, GpuSide},
    web_math::{
        WebDrawKind,
        draw_mode::{CpuReason, WebDrawEffect, WebDrawEvent, WebDrawMode},
        handover_machine::HandoverState,
    },
};

/// Outcome of applying a CPU-fallback `WebDrawEvent` to [`Draw`].
pub(super) enum CpuFallbackOutcome {
    /// Moved from `Draw::Gpu` or `Draw::HandingOver` to `Draw::Cpu { reason }`, returning the
    /// detached `GpuSide` for cleanup.
    Switched { side: GpuSide, clear_last_presented: bool },
    /// Already in `Draw::Cpu`; updated `reason` in place (no `GpuSide` to release).
    UpdatedReason,
    /// Was in `Draw::Gpu` and `CpuCanvas::under` returned `None`; `Draw::Gpu` stays intact.
    NoCpuCanvas,
    /// Event does not transition the current `Draw` variant (left unchanged).
    Unchanged,
}

/// Boxed transient hand-over payload holding both canvases while the GPU warms up so [`Draw`]
/// stays sized to `max(Cpu, Gpu)` instead of `Cpu + Gpu`.
pub(super) struct HandingOver {
    pub(super) cpu: cpu_canvas::CpuCanvas,
    pub(super) side: GpuSide,
    pub(super) seq: crate::machine::Seq,
    pub(super) state: HandoverState,
    /// `Gpu::error_gen` snapshot when hand-over began; any increment fails hand-over closed.
    pub(super) baseline_error_gen: u64,
    /// Keeps WebGL2's rAF sync poll alive until the active barrier resolves or is dropped.
    pub(super) barrier: Option<DoneBarrier>,
}

/// Who draws the page's frames, and how far the GPU is (the native CPU-first window's
/// `SurfaceMode`, with two canvases for its two surfaces).
pub(super) enum Draw {
    /// The CPU paints into its canvas under the GPU's, which stays see-through and takes the
    /// input. `reason` names why the page is drawing on the CPU (`CpuReason::PendingGpu` while
    /// waiting for initial CPU-first GPU startup, or the configured/fallback/recovery reason).
    Cpu { cpu: cpu_canvas::CpuCanvas, reason: CpuReason },
    /// The GPU is made and its canvas configured, still see-through. `state` drives the
    /// hand-over explicitly (`web_math::handover_machine::HandoverState`): throughout `Building`,
    /// `WaitingChecks`, and `WaitingDone`, the CPU canvas keeps painting animations and input
    /// redraws while zero extra GPU frames are submitted; once `onSubmittedWorkDone` resolves,
    /// `ReadyToFlip` draws an up-to-date GPU frame on the next rAF and swaps canvas visibility.
    HandingOver(Box<HandingOver>),
    Gpu(GpuSide),
    /// WebGL2 context lost on a GPU-first inline or document page that cannot overlay a CPU
    /// canvas; redraws pause until `webglcontextrestored` rebuilds `GpuSide`.
    ContextLost,
    /// `GpuLossPolicy::Terminal` latched: page/canvas stay alive in DOM with no GPU or CPU fallback.
    TerminalFailed,
    /// Only while one state is taken apart for the next: no frame sees it.
    Moving,
}

const _: () = assert!(
    std::mem::size_of::<Draw>()
        < std::mem::size_of::<cpu_canvas::CpuCanvas>() + std::mem::size_of::<GpuSide>()
);

impl Draw {
    pub(super) fn handing_over(
        cpu: cpu_canvas::CpuCanvas,
        side: GpuSide,
        barrier: Option<DoneBarrier>,
    ) -> Self {
        let baseline_error_gen = side.gpu.error_gen();
        Self::HandingOver(Box::new(HandingOver {
            cpu,
            side,
            seq: crate::machine::Seq::default(),
            state: HandoverState::default(),
            baseline_error_gen,
            barrier,
        }))
    }

    pub(super) fn gpu(&self) -> Option<&GpuSide> {
        match self {
            Draw::HandingOver(h) => Some(&h.side),
            Draw::Gpu(side) => Some(side),
            Draw::Cpu { .. } | Draw::ContextLost | Draw::TerminalFailed | Draw::Moving => None,
        }
    }

    pub(super) fn gpu_mut(&mut self) -> Option<&mut GpuSide> {
        match self {
            Draw::HandingOver(h) => Some(&mut h.side),
            Draw::Gpu(side) => Some(side),
            Draw::Cpu { .. } | Draw::ContextLost | Draw::TerminalFailed | Draw::Moving => None,
        }
    }

    pub(super) fn cpu_mut(&mut self) -> Option<&mut cpu_canvas::CpuCanvas> {
        match self {
            Draw::Cpu { cpu, .. } => Some(cpu),
            Draw::HandingOver(h) => Some(&mut h.cpu),
            Draw::Gpu(_) | Draw::ContextLost | Draw::TerminalFailed | Draw::Moving => None,
        }
    }

    pub(super) fn mode(&self) -> WebDrawMode {
        match self {
            Draw::Cpu { reason, .. } => WebDrawMode::Cpu(*reason),
            Draw::HandingOver(_) => WebDrawMode::HandingOver,
            Draw::Gpu(_) => WebDrawMode::Gpu,
            Draw::ContextLost => WebDrawMode::ContextLost,
            Draw::TerminalFailed => WebDrawMode::TerminalFailed,
            Draw::Moving => WebDrawMode::Moving,
        }
    }

    pub(super) fn kind(&self) -> WebDrawKind {
        self.mode().kind()
    }

    pub(super) fn supports_under_alpha(&self, rt_transparent: bool) -> bool {
        match self {
            Draw::Gpu(side) => rt_transparent || side.backend == rune_gpu::Backend::BrowserWebGpu,
            Draw::Cpu { cpu, .. } => cpu.is_transparent(),
            Draw::HandingOver(h) => h.cpu.is_transparent(),
            Draw::ContextLost | Draw::TerminalFailed | Draw::Moving => false,
        }
    }

    pub(super) fn under_alpha_active(&self, rt_transparent: bool) -> bool {
        match self {
            Draw::Gpu(side) => {
                rt_transparent
                    || side.config.alpha_mode == rune_gpu::CompositeAlphaMode::PreMultiplied
            }
            Draw::Cpu { cpu, .. } => cpu.is_transparent(),
            Draw::HandingOver(h) => h.cpu.is_transparent(),
            Draw::ContextLost | Draw::TerminalFailed | Draw::Moving => false,
        }
    }

    pub(super) fn needs_under_alpha_reconfigure(
        &self,
        rt_transparent: bool,
        want_under: bool,
    ) -> bool {
        matches!(
            self,
            Draw::Gpu(side) if super::web_math::web_under_alpha_target(
                side.backend,
                rt_transparent,
                side.config.alpha_mode,
                want_under,
            ).is_some()
        )
    }

    /// Settled CPU [`crate::RenderTier`] when currently drawing on `Draw::Cpu` (`None` while
    /// `PendingGpu`, `WebGpuRecovering`, or outside `Draw::Cpu`).
    pub(super) const fn cpu_render_tier(&self) -> Option<crate::RenderTier> {
        match self {
            Draw::Cpu { reason, .. } => reason.render_tier(),
            _ => None,
        }
    }

    /// Transitions `Draw::Gpu` -> `Draw::ContextLost` via `WebDrawMode::step`, returning the
    /// detached `GpuSide` for cleanup when the transition applies.
    pub(super) fn pause_for_restore(&mut self, event: WebDrawEvent) -> Option<GpuSide> {
        let mut mode = self.mode();
        if mode.step(event).into_iter().next() != Some(WebDrawEffect::PauseForRestore) {
            return None;
        }
        let Draw::Gpu(side) = std::mem::replace(self, Draw::ContextLost) else {
            unreachable!("PauseForRestore only fires from WebDrawMode::Gpu");
        };
        Some(side)
    }

    /// Applies a CPU-fallback `WebDrawEvent` driven by `WebDrawMode::step`. Creates a
    /// replacement `CpuCanvas` under `canvas` only when currently in `Draw::Gpu` and the
    /// event transitions `Gpu` into `Cpu`.
    #[inline(never)]
    pub(super) fn fallback_to_cpu(
        &mut self,
        canvas: Option<&web_sys::HtmlCanvasElement>,
        transparent: bool,
        make_event: &dyn Fn(bool) -> WebDrawEvent,
    ) -> CpuFallbackOutcome {
        let mut mode = self.mode();
        let new_cpu = if matches!(self, Draw::Gpu(_)) {
            let mut probe = mode;
            if matches!(
                probe.step(make_event(true)).into_iter().next(),
                Some(WebDrawEffect::EnterCpu { .. })
            ) {
                canvas.and_then(|c| cpu_canvas::CpuCanvas::under(c, transparent))
            } else {
                None
            }
        } else {
            None
        };
        match mode.step(make_event(new_cpu.is_some())).into_iter().next() {
            Some(WebDrawEffect::EnterCpu { reason, clear_last_presented }) => {
                let side = match std::mem::replace(self, Draw::Moving) {
                    Draw::Gpu(side) => {
                        let mut cpu = new_cpu.expect("EnterCpu from Gpu requires CpuCanvas");
                        if reason == CpuReason::WebGlLost { cpu.disable_gl(); }
                        *self = Draw::Cpu { cpu, reason };
                        side
                    }
                    Draw::HandingOver(h) => {
                        let HandingOver { mut cpu, side, .. } = *h;
                        if reason == CpuReason::WebGlLost { cpu.disable_gl(); }
                        *self = Draw::Cpu { cpu, reason };
                        side
                    }
                    other => {
                        *self = other;
                        return CpuFallbackOutcome::Unchanged;
                    }
                };
                CpuFallbackOutcome::Switched { side, clear_last_presented }
            }
            Some(WebDrawEffect::SetCpuReason(reason)) => {
                if let Draw::Cpu { cpu, reason: slot } = self {
                    if reason == CpuReason::WebGlLost { cpu.disable_gl(); }
                    *slot = reason;
                    CpuFallbackOutcome::UpdatedReason
                } else {
                    CpuFallbackOutcome::Unchanged
                }
            }
            Some(WebDrawEffect::FatalNoCpuCanvas) => CpuFallbackOutcome::NoCpuCanvas,
            _ => CpuFallbackOutcome::Unchanged,
        }
    }

    /// Transitions any draw state to `Draw::TerminalFailed`, unconfiguring any live WebGPU
    /// surface and destroying the GPU device only when `destroy_device` is true.
    pub(super) fn enter_terminal_failed(&mut self, destroy_device: bool) {
        let mut mode = self.mode();
        let release = mode
            .step(WebDrawEvent::TerminalLatch)
            .into_iter()
            .any(|e| e == WebDrawEffect::ReleaseGpu);
        let old = std::mem::replace(self, Draw::TerminalFailed);
        if release {
            match old {
                Draw::Gpu(mut side) => {
                    let _ = super::gpu::unconfigure_surface(&mut side);
                    if destroy_device {
                        side.gpu.device.destroy();
                    }
                    drop(side);
                }
                Draw::HandingOver(mut h) => {
                    let _ = super::gpu::unconfigure_surface(&mut h.side);
                    if destroy_device {
                        h.side.gpu.device.destroy();
                    }
                    drop(h);
                }
                _ => {}
            }
        }
    }

    /// Records a failed `Browser::gpu_came` attempt on `Draw::Cpu` and returns the fallback stage.
    pub(super) fn on_pending_gpu_failed(&mut self, restoring: bool) -> crate::GpuFallbackStage {
        let mut mode = self.mode();
        let mut stage = crate::GpuFallbackStage::Init;
        for effect in mode.step(WebDrawEvent::PendingGpuFailed { restoring }) {
            match effect {
                WebDrawEffect::SetCpuReason(next) => {
                    if let Draw::Cpu { reason, .. } = self {
                        *reason = next;
                    }
                }
                WebDrawEffect::NotifyFallback(s) => stage = s,
                _ => {}
            }
        }
        stage
    }

    /// Drops `Draw::Gpu` / `Draw::HandingOver` into `Draw::ContextLost` when fatal WebGPU
    /// recovery exhausts, returning `true` when a `GpuSide` was destroyed.
    pub(super) fn release_gpu_on_exhausted_fatal(&mut self) -> bool {
        let mut mode = self.mode();
        if mode.step(WebDrawEvent::WebGpuExhaustedFatal).into_iter().next()
            != Some(WebDrawEffect::ReleaseGpu)
        {
            return false;
        }
        match std::mem::replace(self, Draw::ContextLost) {
            Draw::Gpu(side) => {
                side.gpu.device.destroy();
                drop(side);
                true
            }
            Draw::HandingOver(h) => {
                h.side.gpu.device.destroy();
                drop(h);
                true
            }
            other => {
                *self = other;
                false
            }
        }
    }

    /// Completes `Draw::HandingOver` -> `Draw::Gpu` when hand-over finishes, returning the
    /// detached `CpuCanvas` to remove from the DOM.
    pub(super) fn complete_handover(&mut self) -> Option<cpu_canvas::CpuCanvas> {
        let mut mode = self.mode();
        if mode.step(WebDrawEvent::HandoverCompleted).into_iter().next()
            != Some(WebDrawEffect::CompleteHandover)
        {
            return None;
        }
        let Draw::HandingOver(h) = std::mem::replace(self, Draw::Moving) else {
            unreachable!("CompleteHandover only fires from WebDrawMode::HandingOver");
        };
        let HandingOver { cpu, side, .. } = *h;
        *self = Draw::Gpu(side);
        Some(cpu)
    }
}

/// Synchronizes `rt`'s active backend, settled [`crate::RenderTier`], and GPU adapter metadata
/// for `RendererKind::Gpu`.
pub(super) fn sync_rt_gpu(
    rt: &mut crate::runtime::RuntimeCore,
    adapter_info: Option<std::sync::Arc<rune_gpu::AdapterInfo>>,
) {
    let tier = adapter_info.as_deref().map(super::web_math::gpu_recovery::render_tier_for_adapter);
    rt.set_renderer_kind(crate::RendererKind::Gpu);
    rt.set_render_tier(tier);
    rt.set_gpu_adapter_info(adapter_info);
}

/// Synchronizes `rt`'s active backend and settled [`crate::RenderTier`], clearing GPU adapter
/// metadata for `RendererKind::Cpu`. Returns whether the stored tier changed.
pub(super) fn sync_rt_cpu(
    rt: &mut crate::runtime::RuntimeCore,
    tier: Option<crate::RenderTier>,
) -> bool {
    rt.set_renderer_kind(crate::RendererKind::Cpu);
    let changed = rt.set_render_tier(tier);
    rt.set_gpu_adapter_info(None);
    changed
}

/// Propagates the parent canvas's CPU [`crate::RenderTier`] to all in-canvas children currently
/// using `RendererKind::Cpu`, returning whether any child's tier changed.
pub(super) fn sync_cpu_children(
    manager: &mut super::web_math::in_canvas::InCanvasManager,
    tier: Option<crate::RenderTier>,
) -> bool {
    let mut changed = false;
    manager.for_each_rt_mut(|rt| {
        if rt.renderer_kind() == crate::RendererKind::Cpu {
            changed |= rt.set_render_tier(tier);
        }
    });
    changed
}

pub(super) fn draws_need_under_alpha(draws: &[crate::NativeViewDraw]) -> bool {
    draws
        .iter()
        .any(|d| d.placement == crate::NativeViewPlacement::Under)
}

pub(super) fn under_alpha_matches(draw: &Draw, rt: &crate::runtime::RuntimeCore) -> bool {
    !draw.needs_under_alpha_reconfigure(rt.transparent, draws_need_under_alpha(rt.native_views()))
        && rt.paint.suppress_under_punch() == !draw.supports_under_alpha(rt.transparent)
}

pub(super) fn web_native_view_sync_args<'a>(
    rt: &'a crate::runtime::RuntimeCore,
    draw: &Draw,
    size: (u32, u32),
    document: bool,
) -> (&'a [crate::NativeViewDraw], f32, f64, bool, [f64; 2]) {
    let (draws, scale) = crate::native_view::present_draws(rt);
    let s = f64::from(scale.max(1e-3));
    let w = (f64::from(size.0) / s).max(f64::from(rt.viewport.0)).ceil();
    let (doc_y, h) = if document {
        let dy = f64::from(rt.page_offset()) * f64::from(rt.zoom());
        let ph = f64::from(rt.page_height())
            .max(dy + f64::from(size.1) / s)
            .ceil();
        (dy, ph)
    } else {
        (0.0, (f64::from(size.1) / s).max(f64::from(rt.viewport.1)).ceil())
    };
    (draws, scale, doc_y, draw.under_alpha_active(rt.transparent), [w, h])
}

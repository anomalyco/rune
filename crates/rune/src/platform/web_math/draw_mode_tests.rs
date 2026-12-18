use crate::GpuFallbackStage;
use crate::window::WebStart;

use super::*;
use crate::platform::web_math::cpu_canvas::can_take_pending_gpu;

const ALL_CPU_REASONS: [CpuReason; 8] = [
    CpuReason::PendingGpu,
    CpuReason::CpuOnly,
    CpuReason::InitFailed,
    CpuReason::ShaderFailed,
    CpuReason::HandoverTimedOut,
    CpuReason::WebGlLost,
    CpuReason::WebGpuRecovering,
    CpuReason::WebGpuExhausted,
];

const ALL_MODES: [WebDrawMode; 13] = [
    WebDrawMode::Cpu(CpuReason::PendingGpu),
    WebDrawMode::Cpu(CpuReason::CpuOnly),
    WebDrawMode::Cpu(CpuReason::InitFailed),
    WebDrawMode::Cpu(CpuReason::ShaderFailed),
    WebDrawMode::Cpu(CpuReason::HandoverTimedOut),
    WebDrawMode::Cpu(CpuReason::WebGlLost),
    WebDrawMode::Cpu(CpuReason::WebGpuRecovering),
    WebDrawMode::Cpu(CpuReason::WebGpuExhausted),
    WebDrawMode::HandingOver,
    WebDrawMode::Gpu,
    WebDrawMode::ContextLost,
    WebDrawMode::TerminalFailed,
    WebDrawMode::Moving,
];

const ALL_EVENTS: [WebDrawEvent; 22] = [
    WebDrawEvent::WebGlLostPause,
    WebDrawEvent::WebGlLostFallback { has_cpu_canvas: true },
    WebDrawEvent::WebGlLostFallback { has_cpu_canvas: false },
    WebDrawEvent::ShaderFailedFallback { has_cpu_canvas: true },
    WebDrawEvent::ShaderFailedFallback { has_cpu_canvas: false },
    WebDrawEvent::SwapchainFailedFallback { has_cpu_canvas: true },
    WebDrawEvent::SwapchainFailedFallback { has_cpu_canvas: false },
    WebDrawEvent::TerminalLatch,
    WebDrawEvent::PendingGpuFailed { restoring: false },
    WebDrawEvent::PendingGpuFailed { restoring: true },
    WebDrawEvent::PendingGpuReady { restoring: false },
    WebDrawEvent::PendingGpuReady { restoring: true },
    WebDrawEvent::HandoverCompleted,
    WebDrawEvent::HandoverTimedOut,
    WebDrawEvent::HandoverFailed,
    WebDrawEvent::WebGpuLostPause,
    WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: true },
    WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: false },
    WebDrawEvent::WebGpuRecovered,
    WebDrawEvent::WebGpuExhaustedFatal,
    WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas: true },
    WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas: false },
];

/// Literal transcription of origin/dev's `Draw` (with `Cpu { failed: bool }`) across `web.rs`,
/// `handover.rs`, `recovery.rs`, `frame.rs`, and `cpu_canvas.rs`. Calls nothing from
/// `draw_mode` or `cpu_canvas`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DevDraw {
    Cpu { failed: bool },
    HandingOver,
    Gpu,
    ContextLost,
    TerminalFailed,
    Moving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DevEffect {
    PauseForRestore,
    ReleaseGpu,
    EnterCpuFailed { clear_last_presented: bool },
    SetCpuFailed,
    FatalNoCpuCanvas,
    InstallGpu,
    StartHandover { restored: bool },
    CompleteHandover,
    NotifyFallback(GpuFallbackStage),
}

impl DevDraw {
    fn from_projection(mode: WebDrawMode) -> Self {
        match mode {
            WebDrawMode::Cpu(CpuReason::PendingGpu) => Self::Cpu { failed: false },
            WebDrawMode::Cpu(_) => Self::Cpu { failed: true },
            WebDrawMode::HandingOver => Self::HandingOver,
            WebDrawMode::Gpu => Self::Gpu,
            WebDrawMode::ContextLost => Self::ContextLost,
            WebDrawMode::TerminalFailed => Self::TerminalFailed,
            WebDrawMode::Moving => Self::Moving,
        }
    }

    fn start_cpu(start: WebStart) -> Self {
        // web.rs: Draw::Cpu { cpu, failed: self.start == Start::CpuOnly }
        Self::Cpu { failed: start == WebStart::CpuOnly }
    }

    fn kind(self) -> WebDrawKind {
        match self {
            Self::Cpu { .. } => WebDrawKind::Cpu,
            Self::HandingOver => WebDrawKind::HandingOver,
            Self::Gpu => WebDrawKind::Gpu,
            Self::ContextLost => WebDrawKind::ContextLost,
            Self::TerminalFailed => WebDrawKind::TerminalFailed,
            Self::Moving => WebDrawKind::Moving,
        }
    }

    fn can_restore_webgl(self) -> bool {
        // handover.rs: matches!(r.draw, Draw::Cpu { failed: true, .. } | Draw::ContextLost)
        matches!(self, Self::Cpu { failed: true } | Self::ContextLost)
    }

    fn can_recover_webgpu(self) -> bool {
        // recovery.rs: matches!(r.draw, Draw::Cpu { .. } | Draw::ContextLost)
        matches!(self, Self::Cpu { .. } | Self::ContextLost)
    }

    fn can_take_pending_gpu(
        self,
        presented: bool,
        cpu_blocked_on_gpu: bool,
        start: WebStart,
        webgl_restoring: bool,
    ) -> bool {
        // handover.rs + cpu_canvas.rs literal boolean expression
        let is_cpu_first = start.is_cpu_first();
        let cpu_not_failed = matches!(self, Self::Cpu { failed: false });
        let is_cpu_or_context_lost = matches!(self, Self::Cpu { .. } | Self::ContextLost);
        (presented || cpu_blocked_on_gpu)
            && ((is_cpu_first && cpu_not_failed) || (webgl_restoring && is_cpu_or_context_lost))
    }

    fn step(&mut self, event: WebDrawEvent) -> Vec<DevEffect> {
        match event {
            // handover.rs lost_device PauseForRestore & recovery.rs handle_webgpu_loss PauseForRestore
            WebDrawEvent::WebGlLostPause | WebDrawEvent::WebGpuLostPause => match *self {
                Self::Gpu => {
                    *self = Self::ContextLost;
                    vec![DevEffect::PauseForRestore]
                }
                _ => Vec::new(),
            },
            // handover.rs lost_device FallbackToCpu & recovery.rs handle_webgpu_loss FallbackToCpu
            WebDrawEvent::WebGlLostFallback { has_cpu_canvas }
            | WebDrawEvent::WebGpuLostFallback { has_cpu_canvas } => match *self {
                Self::Gpu if has_cpu_canvas => {
                    *self = Self::Cpu { failed: true };
                    vec![DevEffect::EnterCpuFailed { clear_last_presented: true }]
                }
                Self::Gpu => vec![DevEffect::FatalNoCpuCanvas],
                Self::HandingOver => {
                    *self = Self::Cpu { failed: true };
                    vec![DevEffect::EnterCpuFailed { clear_last_presented: false }]
                }
                _ => Vec::new(),
            },
            // handover/loss.rs failed_shader & handle_swapchain_error
            WebDrawEvent::ShaderFailedFallback { has_cpu_canvas }
            | WebDrawEvent::SwapchainFailedFallback { has_cpu_canvas } => match *self {
                Self::HandingOver => {
                    *self = Self::Cpu { failed: true };
                    vec![DevEffect::EnterCpuFailed { clear_last_presented: true }]
                }
                Self::Gpu if has_cpu_canvas => {
                    *self = Self::Cpu { failed: true };
                    vec![DevEffect::EnterCpuFailed { clear_last_presented: true }]
                }
                Self::Gpu => vec![DevEffect::FatalNoCpuCanvas],
                _ => Vec::new(),
            },
            // handover.rs enter_terminal_gpu_loss
            WebDrawEvent::TerminalLatch => {
                let old = *self;
                *self = Self::TerminalFailed;
                if matches!(old, Self::Gpu | Self::HandingOver) {
                    vec![DevEffect::ReleaseGpu]
                } else {
                    Vec::new()
                }
            }
            // handover.rs gpu_came Err(why)
            WebDrawEvent::PendingGpuFailed { restoring } => {
                let mut out = Vec::new();
                if let Self::Cpu { failed } = self {
                    *failed = true;
                    out.push(DevEffect::SetCpuFailed);
                }
                out.push(DevEffect::NotifyFallback(if restoring {
                    GpuFallbackStage::DeviceLost
                } else {
                    GpuFallbackStage::Init
                }));
                out
            }
            // handover.rs gpu_came Ok(side)
            WebDrawEvent::PendingGpuReady { restoring } => match *self {
                Self::ContextLost => {
                    *self = Self::Gpu;
                    vec![DevEffect::InstallGpu]
                }
                Self::Cpu { .. } => {
                    *self = Self::HandingOver;
                    vec![DevEffect::StartHandover { restored: restoring }]
                }
                _ => Vec::new(),
            },
            // frame.rs submit_and_present complete_handover
            WebDrawEvent::HandoverCompleted => match *self {
                Self::HandingOver => {
                    *self = Self::Gpu;
                    vec![DevEffect::CompleteHandover]
                }
                _ => Vec::new(),
            },
            // handover.rs fail_handover_timeout / fail_handover_gpu_error
            WebDrawEvent::HandoverTimedOut | WebDrawEvent::HandoverFailed => match *self {
                Self::HandingOver => {
                    *self = Self::Cpu { failed: true };
                    vec![DevEffect::EnterCpuFailed { clear_last_presented: false }]
                }
                _ => Vec::new(),
            },
            // recovery.rs on_webgpu_recovered Ok(side)
            WebDrawEvent::WebGpuRecovered => match *self {
                Self::ContextLost => {
                    *self = Self::Gpu;
                    vec![DevEffect::InstallGpu]
                }
                Self::Cpu { .. } => {
                    *self = Self::HandingOver;
                    vec![DevEffect::StartHandover { restored: true }]
                }
                _ => Vec::new(),
            },
            // recovery.rs finish_webgpu_exhausted fatal path
            WebDrawEvent::WebGpuExhaustedFatal => match *self {
                Self::Gpu | Self::HandingOver => {
                    *self = Self::ContextLost;
                    vec![DevEffect::ReleaseGpu]
                }
                _ => Vec::new(),
            },
            // recovery.rs finish_webgpu_exhausted fallback path
            WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas } => match *self {
                Self::Gpu if has_cpu_canvas => {
                    *self = Self::Cpu { failed: true };
                    vec![DevEffect::EnterCpuFailed { clear_last_presented: true }]
                }
                Self::Gpu => vec![DevEffect::FatalNoCpuCanvas],
                Self::HandingOver => {
                    *self = Self::Cpu { failed: true };
                    vec![DevEffect::EnterCpuFailed { clear_last_presented: true }]
                }
                Self::Cpu { .. } => {
                    *self = Self::Cpu { failed: true };
                    vec![DevEffect::SetCpuFailed]
                }
                _ => Vec::new(),
            },
        }
    }
}

fn project_effect(effect: WebDrawEffect) -> DevEffect {
    match effect {
        WebDrawEffect::PauseForRestore => DevEffect::PauseForRestore,
        WebDrawEffect::ReleaseGpu => DevEffect::ReleaseGpu,
        WebDrawEffect::EnterCpu { reason, clear_last_presented } => {
            assert!(!reason.awaits_initial_gpu(), "fallback EnterCpu never re-enters PendingGpu: {reason:?}");
            DevEffect::EnterCpuFailed { clear_last_presented }
        }
        WebDrawEffect::SetCpuReason(reason) => {
            assert!(!reason.awaits_initial_gpu(), "SetCpuReason never re-enters PendingGpu: {reason:?}");
            DevEffect::SetCpuFailed
        }
        WebDrawEffect::FatalNoCpuCanvas => DevEffect::FatalNoCpuCanvas,
        WebDrawEffect::InstallGpu => DevEffect::InstallGpu,
        WebDrawEffect::StartHandover { restored } => DevEffect::StartHandover { restored },
        WebDrawEffect::CompleteHandover => DevEffect::CompleteHandover,
        WebDrawEffect::NotifyFallback(stage) => DevEffect::NotifyFallback(stage),
    }
}

fn assert_queries_match(mode: WebDrawMode, dev: DevDraw, ctx: &str) {
    assert_eq!(DevDraw::from_projection(mode), dev, "state projection mismatch: {ctx}");
    assert_eq!(mode.kind(), dev.kind(), "kind mismatch: {ctx}");
    assert_eq!(mode.can_restore_webgl(), dev.can_restore_webgl(), "can_restore_webgl mismatch: {ctx}");
    assert_eq!(mode.can_recover_webgpu(), dev.can_recover_webgpu(), "can_recover_webgpu mismatch: {ctx}");
    for presented in [false, true] {
        for cpu_blocked in [false, true] {
            for start in [WebStart::CpuFirst, WebStart::CpuFirstGpu, WebStart::CpuOnly, WebStart::GpuFirst] {
                for restoring in [false, true] {
                    let expected = dev.can_take_pending_gpu(presented, cpu_blocked, start, restoring);
                    assert_eq!(
                        mode.can_take_pending_gpu(presented, cpu_blocked, start, restoring),
                        expected,
                        "can_take_pending_gpu mismatch ({presented},{cpu_blocked},{start:?},{restoring}): {ctx}",
                    );
                    assert_eq!(
                        can_take_pending_gpu(presented, cpu_blocked, start, mode, restoring),
                        expected,
                        "cpu_canvas::can_take_pending_gpu mismatch: {ctx}",
                    );
                }
            }
        }
    }
}

/// Complete bisimulation over all 13 `WebDrawMode` states and all 19 concrete `WebDrawEvent`s:
/// proves by induction that every finite sequence of events agrees with origin/dev's `failed: bool`
/// on next state, effects, and every reader query.
#[test]
fn every_draw_mode_and_event_matches_dev_s_failed_bool_literally() {
    let mut pairs = 0usize;
    for initial in ALL_MODES {
        assert_queries_match(initial, DevDraw::from_projection(initial), &format!("init {initial:?}"));
        for event in ALL_EVENTS {
            pairs += 1;
            let mut mode = initial;
            let mut dev = DevDraw::from_projection(initial);
            let prod_effects: Vec<DevEffect> = mode.step(event).into_iter().map(project_effect).collect();
            let dev_effects = dev.step(event);
            assert_eq!(prod_effects, dev_effects, "effects for {initial:?} + {event:?}");
            assert_queries_match(mode, dev, &format!("after {initial:?} + {event:?}"));
        }
    }
    assert_eq!(pairs, ALL_MODES.len() * ALL_EVENTS.len());
}

#[derive(Clone, Copy, Debug)]
enum HostOp {
    /// `maybe_restore_webgl` fires on `webglcontextrestored`.
    MaybeRestoreWebGl,
    /// `gpu_came` runs with a ready GPU (assuming frame 1 presented).
    GpuCameOk,
    /// `gpu_came` runs with an error (assuming frame 1 presented).
    GpuCameErr,
    /// Hand-over frame completes (`ReadyToFlip -> Done`).
    HandoverComplete,
    /// Hand-over frame times out (`fail_handover_timeout`).
    HandoverTimeout,
    /// WebGL2 context lost on a full-window page (`FallbackToCpu`).
    WebGlLost,
    /// WebGPU device lost (`ScheduleRetry` + `FallbackToCpu`), or `on_webgpu_recovered` if on CPU/ContextLost.
    WebGpuLossOrRecover,
    /// Bounded WebGPU recovery exhausted (`FallbackToCpu`) or shader rejected (`failed_shader`).
    WebGpuExhausted,
}

const HOST_OPS: [HostOp; 8] = [
    HostOp::MaybeRestoreWebGl,
    HostOp::GpuCameOk,
    HostOp::GpuCameErr,
    HostOp::HandoverComplete,
    HostOp::HandoverTimeout,
    HostOp::WebGlLost,
    HostOp::WebGpuLossOrRecover,
    HostOp::WebGpuExhausted,
];

/// Drives one host operation through production `WebDrawMode` + `can_take_pending_gpu`.
fn apply_prod_host(mode: &mut WebDrawMode, webgl_restoring: &mut bool, start: WebStart, op: HostOp) -> Vec<DevEffect> {
    match op {
        HostOp::MaybeRestoreWebGl => {
            if !*webgl_restoring && mode.can_restore_webgl() {
                *webgl_restoring = true;
            }
            Vec::new()
        }
        HostOp::GpuCameOk => {
            if !can_take_pending_gpu(true, false, start, *mode, *webgl_restoring) {
                return Vec::new();
            }
            let restoring = std::mem::take(webgl_restoring);
            mode.step(WebDrawEvent::PendingGpuReady { restoring }).into_iter().map(project_effect).collect()
        }
        HostOp::GpuCameErr => {
            if !can_take_pending_gpu(true, false, start, *mode, *webgl_restoring) {
                return Vec::new();
            }
            let restoring = std::mem::take(webgl_restoring);
            mode.step(WebDrawEvent::PendingGpuFailed { restoring }).into_iter().map(project_effect).collect()
        }
        HostOp::HandoverComplete => {
            mode.step(WebDrawEvent::HandoverCompleted).into_iter().map(project_effect).collect()
        }
        HostOp::HandoverTimeout => {
            mode.step(WebDrawEvent::HandoverTimedOut).into_iter().map(project_effect).collect()
        }
        HostOp::WebGlLost => {
            let eff: Vec<_> = mode
                .step(WebDrawEvent::WebGlLostFallback { has_cpu_canvas: true })
                .into_iter()
                .map(project_effect)
                .collect();
            if !eff.is_empty() {
                *webgl_restoring = false;
            }
            eff
        }
        HostOp::WebGpuLossOrRecover => {
            if mode.can_recover_webgpu() {
                mode.step(WebDrawEvent::WebGpuRecovered).into_iter().map(project_effect).collect()
            } else {
                mode.step(WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: true })
                    .into_iter()
                    .map(project_effect)
                    .collect()
            }
        }
        HostOp::WebGpuExhausted => {
            mode.step(WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas: true })
                .into_iter()
                .map(project_effect)
                .collect()
        }
    }
}

/// Literal transcription of origin/dev's coupled `Draw` + `webgl_restoring` host paths.
fn apply_dev_host(draw: &mut DevDraw, webgl_restoring: &mut bool, start: WebStart, op: HostOp) -> Vec<DevEffect> {
    match op {
        HostOp::MaybeRestoreWebGl => {
            if !*webgl_restoring && draw.can_restore_webgl() {
                *webgl_restoring = true;
            }
            Vec::new()
        }
        HostOp::GpuCameOk => {
            if !draw.can_take_pending_gpu(true, false, start, *webgl_restoring) {
                return Vec::new();
            }
            let restoring = std::mem::take(webgl_restoring);
            draw.step(WebDrawEvent::PendingGpuReady { restoring })
        }
        HostOp::GpuCameErr => {
            if !draw.can_take_pending_gpu(true, false, start, *webgl_restoring) {
                return Vec::new();
            }
            let restoring = std::mem::take(webgl_restoring);
            draw.step(WebDrawEvent::PendingGpuFailed { restoring })
        }
        HostOp::HandoverComplete => draw.step(WebDrawEvent::HandoverCompleted),
        HostOp::HandoverTimeout => draw.step(WebDrawEvent::HandoverTimedOut),
        HostOp::WebGlLost => {
            let eff = draw.step(WebDrawEvent::WebGlLostFallback { has_cpu_canvas: true });
            if !eff.is_empty() {
                *webgl_restoring = false;
            }
            eff
        }
        HostOp::WebGpuLossOrRecover => {
            if draw.can_recover_webgpu() {
                draw.step(WebDrawEvent::WebGpuRecovered)
            } else {
                draw.step(WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: true })
            }
        }
        HostOp::WebGpuExhausted => draw.step(WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas: true }),
    }
}

/// Exhaustive sequence walk up to length 5 over the coupled host lifecycle (`Draw` +
/// `webgl_restoring`) from `CpuFirst`, `CpuOnly`, and `GpuFirst` starts.
#[test]
fn exhaustive_host_lifecycle_walk_matches_dev_across_all_starts() {
    let starts = [
        (WebStart::CpuFirst, WebDrawMode::start_cpu(WebStart::CpuFirst), DevDraw::start_cpu(WebStart::CpuFirst)),
        (WebStart::CpuFirstGpu, WebDrawMode::start_cpu(WebStart::CpuFirstGpu), DevDraw::start_cpu(WebStart::CpuFirstGpu)),
        (WebStart::CpuOnly, WebDrawMode::start_cpu(WebStart::CpuOnly), DevDraw::start_cpu(WebStart::CpuOnly)),
        (WebStart::GpuFirst, WebDrawMode::Gpu, DevDraw::Gpu),
    ];
    let mut sequences = 0usize;
    for (start, init_mode, init_dev) in starts {
        assert_eq!(DevDraw::from_projection(init_mode), init_dev);
        for len in 0..=5u32 {
            let total = HOST_OPS.len().pow(len);
            for mut code in 0..total {
                sequences += 1;
                let (mut mode, mut prod_restoring) = (init_mode, false);
                let (mut dev, mut dev_restoring) = (init_dev, false);
                for step in 0..len {
                    let op = HOST_OPS[code % HOST_OPS.len()];
                    code /= HOST_OPS.len();
                    let prod_eff = apply_prod_host(&mut mode, &mut prod_restoring, start, op);
                    let dev_eff = apply_dev_host(&mut dev, &mut dev_restoring, start, op);
                    assert_eq!(prod_eff, dev_eff, "effects mismatch at step {step} ({op:?}, start {start:?})");
                    assert_eq!(prod_restoring, dev_restoring, "webgl_restoring mismatch at step {step} ({op:?})");
                    assert_eq!(
                        DevDraw::from_projection(mode),
                        dev,
                        "state mismatch at step {step} ({op:?}, start {start:?})",
                    );
                    assert_eq!(mode.can_restore_webgl(), dev.can_restore_webgl());
                    assert_eq!(mode.can_recover_webgpu(), dev.can_recover_webgpu());
                }
            }
        }
    }
    let expected_per_start: usize = (0..=5u32).map(|len| HOST_OPS.len().pow(len)).sum();
    assert_eq!(sequences, starts.len() * expected_per_start);
}

#[test]
fn every_cpu_fallback_and_startup_path_records_its_own_named_reason() {
    // Initial start modes: CpuFirst/CpuFirstGpu await GPU; CpuOnly stays on CPU without failure.
    assert_eq!(CpuReason::for_start(WebStart::CpuFirst), CpuReason::PendingGpu);
    assert_eq!(CpuReason::for_start(WebStart::CpuFirstGpu), CpuReason::PendingGpu);
    assert_eq!(CpuReason::for_start(WebStart::CpuOnly), CpuReason::CpuOnly);
    assert_eq!(CpuReason::for_start(WebStart::GpuFirst), CpuReason::PendingGpu);
    for reason in ALL_CPU_REASONS {
        assert_eq!(reason.awaits_initial_gpu(), reason == CpuReason::PendingGpu);
        assert_eq!(reason.allows_webgl_restore(), reason != CpuReason::PendingGpu);
    }

    // Initial GPU acquisition failure: PendingGpu -> InitFailed with GpuFallbackStage::Init
    // for both CpuFirst (Auto) and CpuFirstGpu (Gpu), staying alive gracefully on CPU canvas.
    for start in [WebStart::CpuFirst, WebStart::CpuFirstGpu] {
        let mut mode = WebDrawMode::start_cpu(start);
        let eff: Vec<_> = mode.step(WebDrawEvent::PendingGpuFailed { restoring: false }).into_iter().collect();
        assert_eq!(mode, WebDrawMode::Cpu(CpuReason::InitFailed));
        assert_eq!(eff, [
            WebDrawEffect::SetCpuReason(CpuReason::InitFailed),
            WebDrawEffect::NotifyFallback(GpuFallbackStage::Init),
        ]);
    }

    // Normal CPU-first startup -> HandingOver -> Gpu -> WebGL2 loss -> WebGlLost.
    let mut mode = WebDrawMode::start_cpu(WebStart::CpuFirst);
    assert_eq!(
        mode.step(WebDrawEvent::PendingGpuReady { restoring: false }).into_iter().collect::<Vec<_>>(),
        [WebDrawEffect::StartHandover { restored: false }],
    );
    assert_eq!(mode, WebDrawMode::HandingOver);
    assert_eq!(
        mode.step(WebDrawEvent::HandoverCompleted).into_iter().collect::<Vec<_>>(),
        [WebDrawEffect::CompleteHandover],
    );
    assert_eq!(mode, WebDrawMode::Gpu);
    assert_eq!(
        mode.step(WebDrawEvent::WebGlLostFallback { has_cpu_canvas: true }).into_iter().collect::<Vec<_>>(),
        [WebDrawEffect::EnterCpu { reason: CpuReason::WebGlLost, clear_last_presented: true }],
    );
    assert_eq!(mode, WebDrawMode::Cpu(CpuReason::WebGlLost));
    assert!(mode.can_restore_webgl());

    // Failed WebGL2 restore stays WebGlLost and reports DeviceLost stage.
    let eff: Vec<_> = mode.step(WebDrawEvent::PendingGpuFailed { restoring: true }).into_iter().collect();
    assert_eq!(mode, WebDrawMode::Cpu(CpuReason::WebGlLost));
    assert_eq!(eff, [
        WebDrawEffect::SetCpuReason(CpuReason::WebGlLost),
        WebDrawEffect::NotifyFallback(GpuFallbackStage::DeviceLost),
    ]);

    // WebGL2 loss mid-handover enters WebGlLost without clearing last_presented.
    let mut mode = WebDrawMode::HandingOver;
    assert_eq!(
        mode.step(WebDrawEvent::WebGlLostFallback { has_cpu_canvas: false }).into_iter().collect::<Vec<_>>(),
        [WebDrawEffect::EnterCpu { reason: CpuReason::WebGlLost, clear_last_presented: false }],
    );
    assert_eq!(mode, WebDrawMode::Cpu(CpuReason::WebGlLost));

    // Shader rejection enters ShaderFailed from both Gpu and HandingOver.
    for start in [WebDrawMode::Gpu, WebDrawMode::HandingOver] {
        let mut m = start;
        assert_eq!(
            m.step(WebDrawEvent::ShaderFailedFallback { has_cpu_canvas: true }).into_iter().collect::<Vec<_>>(),
            [WebDrawEffect::EnterCpu { reason: CpuReason::ShaderFailed, clear_last_presented: true }],
        );
        assert_eq!(m, WebDrawMode::Cpu(CpuReason::ShaderFailed));
    }

    // Post-configure WebGPU swapchain failure enters InitFailed from both Gpu and HandingOver.
    for start in [WebDrawMode::Gpu, WebDrawMode::HandingOver] {
        let mut m = start;
        assert_eq!(
            m.step(WebDrawEvent::SwapchainFailedFallback { has_cpu_canvas: true }).into_iter().collect::<Vec<_>>(),
            [WebDrawEffect::EnterCpu { reason: CpuReason::InitFailed, clear_last_presented: true }],
        );
        assert_eq!(m, WebDrawMode::Cpu(CpuReason::InitFailed));
    }
    let mut mode = WebDrawMode::HandingOver;
    assert_eq!(
        mode.step(WebDrawEvent::SwapchainFailedFallback { has_cpu_canvas: false }).into_iter().collect::<Vec<_>>(),
        [WebDrawEffect::EnterCpu { reason: CpuReason::InitFailed, clear_last_presented: true }],
    );
    assert_eq!(mode, WebDrawMode::Cpu(CpuReason::InitFailed));

    // Hand-over timeout enters HandoverTimedOut (and ignores non-HandingOver states).
    let mut mode = WebDrawMode::HandingOver;
    assert_eq!(
        mode.step(WebDrawEvent::HandoverTimedOut).into_iter().collect::<Vec<_>>(),
        [WebDrawEffect::EnterCpu { reason: CpuReason::HandoverTimedOut, clear_last_presented: false }],
    );
    assert_eq!(mode, WebDrawMode::Cpu(CpuReason::HandoverTimedOut));

    // Hand-over GPU error enters InitFailed without clearing last_presented (and ignores non-HandingOver states).
    let mut mode = WebDrawMode::HandingOver;
    assert_eq!(
        mode.step(WebDrawEvent::HandoverFailed).into_iter().collect::<Vec<_>>(),
        [WebDrawEffect::EnterCpu { reason: CpuReason::InitFailed, clear_last_presented: false }],
    );
    assert_eq!(mode, WebDrawMode::Cpu(CpuReason::InitFailed));
    assert!(mode.step(WebDrawEvent::HandoverFailed).is_empty());

    // WebGPU loss under Recover enters WebGpuRecovering, then exhaustion upgrades it to WebGpuExhausted.
    let mut mode = WebDrawMode::Gpu;
    assert_eq!(
        mode.step(WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: true }).into_iter().collect::<Vec<_>>(),
        [WebDrawEffect::EnterCpu { reason: CpuReason::WebGpuRecovering, clear_last_presented: true }],
    );
    assert_eq!(mode, WebDrawMode::Cpu(CpuReason::WebGpuRecovering));
    assert!(mode.can_recover_webgpu());
    assert_eq!(
        mode.step(WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas: false }).into_iter().collect::<Vec<_>>(),
        [WebDrawEffect::SetCpuReason(CpuReason::WebGpuExhausted)],
    );
    assert_eq!(mode, WebDrawMode::Cpu(CpuReason::WebGpuExhausted));
}

#[test]
fn pause_terminal_and_missing_cpu_canvas_preserve_invariants() {
    // PauseForRestore only transitions Gpu -> ContextLost; HandingOver and others stay intact.
    for event in [WebDrawEvent::WebGlLostPause, WebDrawEvent::WebGpuLostPause] {
        let mut gpu = WebDrawMode::Gpu;
        assert_eq!(gpu.step(event).into_iter().collect::<Vec<_>>(), [WebDrawEffect::PauseForRestore]);
        assert_eq!(gpu, WebDrawMode::ContextLost);
        for other in [
            WebDrawMode::HandingOver,
            WebDrawMode::Cpu(CpuReason::PendingGpu),
            WebDrawMode::ContextLost,
            WebDrawMode::TerminalFailed,
            WebDrawMode::Moving,
        ] {
            let mut m = other;
            assert!(m.step(event).is_empty());
            assert_eq!(m, other);
        }
    }

    // Missing CpuCanvas under Gpu emits FatalNoCpuCanvas and leaves Gpu untouched.
    for event in [
        WebDrawEvent::WebGlLostFallback { has_cpu_canvas: false },
        WebDrawEvent::ShaderFailedFallback { has_cpu_canvas: false },
        WebDrawEvent::SwapchainFailedFallback { has_cpu_canvas: false },
        WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: false },
        WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas: false },
    ] {
        let mut gpu = WebDrawMode::Gpu;
        assert_eq!(gpu.step(event).into_iter().collect::<Vec<_>>(), [WebDrawEffect::FatalNoCpuCanvas]);
        assert_eq!(gpu, WebDrawMode::Gpu);
    }

    // TerminalLatch moves every state to TerminalFailed, releasing GPU only from Gpu/HandingOver.
    for initial in ALL_MODES {
        let mut m = initial;
        let eff: Vec<_> = m.step(WebDrawEvent::TerminalLatch).into_iter().collect();
        assert_eq!(m, WebDrawMode::TerminalFailed);
        let expect_release = matches!(initial, WebDrawMode::Gpu | WebDrawMode::HandingOver);
        assert_eq!(eff == [WebDrawEffect::ReleaseGpu], expect_release);
        assert!(!m.can_restore_webgl());
        assert!(!m.can_recover_webgpu());
    }

    // WebGpuExhaustedFatal releases GPU into ContextLost only from Gpu/HandingOver.
    for initial in ALL_MODES {
        let mut m = initial;
        let eff: Vec<_> = m.step(WebDrawEvent::WebGpuExhaustedFatal).into_iter().collect();
        if matches!(initial, WebDrawMode::Gpu | WebDrawMode::HandingOver) {
            assert_eq!(eff, [WebDrawEffect::ReleaseGpu]);
            assert_eq!(m, WebDrawMode::ContextLost);
        } else {
            assert!(eff.is_empty());
            assert_eq!(m, initial);
        }
    }
}

#[test]
fn cpu_reason_render_tier_distinguishes_pending_from_settled() {
    for reason in ALL_CPU_REASONS {
        let expected = match reason {
            CpuReason::PendingGpu | CpuReason::WebGpuRecovering => None,
            CpuReason::CpuOnly
            | CpuReason::InitFailed
            | CpuReason::ShaderFailed
            | CpuReason::HandoverTimedOut
            | CpuReason::WebGlLost
            | CpuReason::WebGpuExhausted => Some(crate::RenderTier::SoftwareCpu),
        };
        assert_eq!(reason.render_tier(), expected, "unexpected render_tier for {reason:?}");
    }
}

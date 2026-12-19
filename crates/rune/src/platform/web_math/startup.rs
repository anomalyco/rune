/// Initial retry delay after a refused web surface configuration; doubles per consecutive failure.
pub(crate) const CONFIGURE_RETRY_BASE: std::time::Duration = std::time::Duration::from_millis(50);
/// Consecutive surface configuration failures before waiting for a resize instead of retrying.
pub(crate) const CONFIGURE_MAX_FAILURES: u8 = 5;

/// Health and retry state of a web canvas surface's configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SurfaceHealth {
    /// Configured and ready to draw; `failures` counts prior consecutive failures until a clean present.
    Ready { failures: u8 },
    /// Configure `attempt` is in flight (awaiting its sync or async error-scope outcome).
    Configuring { failures: u8, attempt: crate::machine::Attempt },
    /// Configure `attempt` is in flight and a frame already presented; clears `failures` once `attempt` succeeds.
    ConfiguringPresented { failures: u8, attempt: crate::machine::Attempt },
    /// A configure was refused; a retry timer is armed for `attempt`.
    WaitingRetry { failures: u8, attempt: crate::machine::Attempt },
    /// Exhausted retries; no further configures or draws run until a resize arrives.
    GaveUp,
    /// Intentionally unconfigured while the WebGPU canvas is hidden, occluded, or zero-sized so
    /// the browser releases its swap-buffer pool (`GPUCanvasContext.unconfigure()`). Blocks draws
    /// until the canvas becomes visible again and reconfigures.
    Unconfigured,
}

impl Default for SurfaceHealth {
    fn default() -> Self {
        Self::Ready { failures: 0 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SurfaceHealthEvent {
    /// A configure call was issued with `attempt`.
    Begin(crate::machine::Attempt),
    /// A configure call resolved (synchronously on WebGL2, or via JS error scopes on WebGPU).
    Outcome { attempt: crate::machine::Attempt, error: Option<String> },
    /// The scheduled retry timer fired for `attempt`.
    RetryDue(crate::machine::Attempt),
    /// A frame presented cleanly, ending any run of failures.
    Presented,
    /// The canvas resized to a non-zero extent while visible, allowing a fresh configure.
    Resized,
    /// A covered WebGPU canvas resized to a non-zero extent while hidden or occluded, clearing
    /// `GaveUp` into `Unconfigured` so reveal reconfigures at the new size.
    CoveredResized,
    /// The WebGPU canvas became hidden, occluded, zero-sized, or closed; release its swap buffers.
    Unconfigure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SurfaceHealthEffect {
    /// Issue a new surface configure now.
    Configure,
    /// Call `GPUCanvasContext.unconfigure()` to release Chromium's swap-buffer pool.
    Unconfigure,
    /// Schedule a `RetryDue(attempt)` wake after `delay`.
    ScheduleRetry { attempt: crate::machine::Attempt, delay: std::time::Duration },
    /// Log the first failure in a run.
    ReportFirst(String),
    /// Log that retries ran out and the canvas waits for a resize.
    ReportGaveUp(String),
}

impl SurfaceHealth {
    /// Whether the surface can currently acquire and draw frames.
    pub(crate) fn can_draw(&self) -> bool {
        matches!(self, Self::Ready { .. } | Self::Configuring { .. } | Self::ConfiguringPresented { .. })
    }

    /// Whether the surface was intentionally unconfigured while hidden, occluded, or zero-sized.
    #[inline]
    pub(crate) const fn is_unconfigured(&self) -> bool {
        matches!(self, Self::Unconfigured)
    }

    /// Consumes a due retry attempt when not suspended and returns whether to reconfigure now.
    pub(crate) fn drain_retry(
        &mut self,
        seq: &mut crate::machine::Seq,
        retry_due: &mut Option<crate::machine::Attempt>,
        suspended: bool,
    ) -> bool {
        if suspended { return false; }
        let Some(attempt) = retry_due.take() else { return false };
        self.step(seq, SurfaceHealthEvent::RetryDue(attempt))
            .into_iter()
            .any(|e| matches!(e, SurfaceHealthEffect::Configure))
    }

    pub(crate) fn step(
        &mut self,
        seq: &mut crate::machine::Seq,
        event: SurfaceHealthEvent,
    ) -> crate::machine::Effects<SurfaceHealthEffect> {
        use crate::machine::Effects;
        match (*self, event) {
            (Self::Ready { failures } | Self::Configuring { failures, .. } | Self::ConfiguringPresented { failures, .. } | Self::WaitingRetry { failures, .. }, SurfaceHealthEvent::Begin(attempt)) => {
                *self = Self::Configuring { failures, attempt };
                Effects::none()
            }
            (Self::GaveUp | Self::Unconfigured, SurfaceHealthEvent::Begin(attempt)) => {
                *self = Self::Configuring { failures: 0, attempt };
                Effects::none()
            }
            (Self::Configuring { failures, attempt: expected }, SurfaceHealthEvent::Outcome { attempt, error: None })
                if attempt == expected =>
            {
                *self = Self::Ready { failures };
                Effects::none()
            }
            (Self::ConfiguringPresented { attempt: expected, .. }, SurfaceHealthEvent::Outcome { attempt, error: None })
                if attempt == expected =>
            {
                *self = Self::Ready { failures: 0 };
                Effects::none()
            }
            (
                Self::Configuring { failures, attempt: expected }
                | Self::ConfiguringPresented { failures, attempt: expected },
                SurfaceHealthEvent::Outcome { attempt, error: Some(why) },
            ) if attempt == expected => {
                let next = failures.saturating_add(1);
                if next >= CONFIGURE_MAX_FAILURES {
                    *self = Self::GaveUp;
                    return Effects::one(SurfaceHealthEffect::ReportGaveUp(why));
                }
                let retry = seq.next();
                let delay = CONFIGURE_RETRY_BASE * (1u32 << (next - 1));
                *self = Self::WaitingRetry { failures: next, attempt: retry };
                let schedule = SurfaceHealthEffect::ScheduleRetry { attempt: retry, delay };
                if next == 1 {
                    Effects::two(SurfaceHealthEffect::ReportFirst(why), schedule)
                } else {
                    Effects::one(schedule)
                }
            }
            (Self::WaitingRetry { failures, attempt: expected }, SurfaceHealthEvent::RetryDue(attempt))
                if attempt == expected =>
            {
                *self = Self::Ready { failures };
                Effects::one(SurfaceHealthEffect::Configure)
            }
            (Self::Ready { .. }, SurfaceHealthEvent::Presented) => {
                *self = Self::Ready { failures: 0 };
                Effects::none()
            }
            (Self::Configuring { failures, attempt }, SurfaceHealthEvent::Presented) => {
                *self = Self::ConfiguringPresented { failures, attempt };
                Effects::none()
            }
            (Self::GaveUp | Self::WaitingRetry { .. } | Self::Unconfigured, SurfaceHealthEvent::Resized) => {
                *self = Self::Ready { failures: 0 };
                Effects::none()
            }
            (Self::GaveUp, SurfaceHealthEvent::CoveredResized) => {
                *self = Self::Unconfigured;
                Effects::none()
            }
            (
                Self::Ready { .. }
                | Self::Configuring { .. }
                | Self::ConfiguringPresented { .. }
                | Self::WaitingRetry { .. },
                SurfaceHealthEvent::Unconfigure,
            ) => {
                *self = Self::Unconfigured;
                Effects::one(SurfaceHealthEffect::Unconfigure)
            }
            _ => Effects::none(),
        }
    }
}

/// Whether a hidden, occluded, zero-sized, or closing web canvas should call `unconfigure()` to
/// release browser swap buffers.
///
/// Only `BrowserWebGpu` canvases own a `GPUCanvasContext` backed by Chromium's
/// `WebGPUSwapBufferProvider` pool. WebGL2 canvases (`wgpu::Backend::Gl`) must never call
/// `getContext("webgpu")` or drop their GL context on hide.
#[inline]
pub(crate) const fn should_unconfigure_web_surface(backend: rune_gpu::Backend) -> bool {
    matches!(backend, rune_gpu::Backend::BrowserWebGpu)
}

/// GOB-aligned fallback dimension used by the detached WebGPU swapchain probe only when a canvas
/// starts hidden, detached, or `0x0` (both 128-byte pitch and 128-row Vulkan GOB aligned).
pub(crate) const WEBGPU_PROBE_FALLBACK_DIM: u32 = 128;

/// Computes a document page's `(view, band)` CSS heights from `view` (CSS points), clamping the
/// overscan `skirt` so the physical band height stays within `max_dim` unless `view` itself exceeds
/// it.
#[inline]
pub(crate) fn band_css_for_view(view: f32, scale: f32, skirt: f32, max_dim: u32) -> (f32, f32) {
    let scale = scale.max(1e-3);
    let max = max_dim as f32 / scale;
    let band = (view + 2.0 * skirt).min(max.max(view));
    (view, band)
}

/// Inputs for resolving the physical `(width, height)` that the detached WebGPU swapchain probe
/// should test before locking the host `<canvas>` to `"webgpu"`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WebGpuProbeSizeInput {
    pub(crate) known_physical: Option<(u32, u32)>,
    pub(crate) hidden_or_detached: bool,
    pub(crate) css: (f32, f32),
    pub(crate) inner: (u32, u32),
    pub(crate) spec: (f32, f32),
    pub(crate) scale: f32,
    pub(crate) fit_height: bool,
    pub(crate) document_view_css: Option<f32>,
    pub(crate) document_skirt: f32,
    pub(crate) max_dim: u32,
}

/// Resolves the physical canvas dimensions to probe on a detached WebGPU `<canvas>` before locking
/// the host `<canvas>` to `"webgpu"`, mirroring `setup::start_app` without mutating DOM styles.
///
/// Checks `initial_web_suspended` first (before both document band sizing and `known_physical`)
/// so any hidden, detached, or connected `0x0` canvas (or `0`-width document canvas) always probes
/// GOB-aligned `128x128` instead of stale cached dimensions. Otherwise resolves live physical
/// dimensions from fresh CSS/DPR/document band geometry, using `known_physical` only as height
/// fallback for a visible `fit_height` canvas whose reported height is still `0`.
pub(crate) fn resolve_webgpu_probe_size(input: WebGpuProbeSizeInput) -> (u32, u32) {
    let limit = input.max_dim.max(1);
    let fallback = WEBGPU_PROBE_FALLBACK_DIM.min(limit);
    let suspended = initial_web_suspended(
        input.hidden_or_detached,
        input.css,
        input.fit_height || input.document_view_css.is_some(),
    );
    if suspended {
        return (fallback, fallback);
    }
    if let Some(view) = input.document_view_css {
        let (_, band) = band_css_for_view(view, input.scale, input.document_skirt, limit);
        let (w, h) = super::fix_canvas_size(
            (input.css.0, band),
            (input.inner.0, 0),
            (input.spec.0, band),
            input.scale,
            false,
        );
        return (w.clamp(1, limit), h.clamp(1, limit));
    }
    let inner = if input.fit_height && input.inner.1 == 0 {
        (input.inner.0, input.known_physical.map_or(0, |(_, h)| h))
    } else {
        input.inner
    };
    let (w, h) = super::fix_canvas_size(
        input.css,
        inner,
        input.spec,
        input.scale,
        input.fit_height,
    );
    (w.clamp(1, limit), h.clamp(1, limit))
}

/// Whether a web canvas starts suspended (`display: none`, detached, or `0x0` CSS layout box)
/// so zero-sized hidden canvases never configure WebGPU swap buffers on startup.
#[inline]
pub(crate) fn initial_web_suspended(
    hidden_or_detached: bool,
    css_size: (f32, f32),
    fit_height: bool,
) -> bool {
    hidden_or_detached || css_size.0 <= 0.0 || (!fit_height && css_size.1 <= 0.0)
}

/// Whether a `SurfaceHealthEffect::ReportGaveUp` (or swapchain acquisition failure) should record
/// a pending `Loss::SwapchainError` to trigger CPU fallback or fatal reporting.
///
/// Skips when the GPU device is already lost (so `device.lost` recovery owns it) or when an
/// earlier loss is already queued.
#[inline]
pub(crate) const fn should_report_surface_loss(gpu_lost: bool, has_pending_loss: bool) -> bool {
    !gpu_lost && !has_pending_loss
}

/// Initial wake action at the end of web app or island startup once `start_covered` and
/// `initial_suspended` are resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebStartupWake {
    /// Visible and non-zero at startup: request the initial rAF redraw.
    RequestRedraw,
    /// Suspended at startup (`0x0`, `display: none`, or detached): clear any cached non-zero
    /// `old_size` to `0x0` and re-arm `ResizeObserver` so returning to that same size still emits
    /// `WindowEvent::Resized`.
    ResetCachedSize,
    /// Covered with a non-zero box (hidden tab or occluded): wait for reveal.
    WaitForReveal,
}

/// Chooses the post-startup wake action from `start_covered` and `initial_suspended`.
#[inline]
pub(crate) const fn web_startup_wake(start_covered: bool, initial_suspended: bool) -> WebStartupWake {
    if !start_covered {
        WebStartupWake::RequestRedraw
    } else if initial_suspended {
        WebStartupWake::ResetCachedSize
    } else {
        WebStartupWake::WaitForReveal
    }
}

/// Returns the final `is_intersecting` state from a chronologically ordered
/// `IntersectionObserverEntry` batch (so rapid `[hide, reveal]` batches observe `reveal`).
#[cfg(test)]
#[inline]
pub(crate) fn latest_intersection_is_intersecting(entries: &[bool]) -> Option<bool> {
    let last = entries.len().checked_sub(1)?;
    entries.get(last).copied()
}

/// Whether a web canvas is currently covered (tab hidden, `0x0` / `display: none` suspended, or
/// `IntersectionObserver` occluded) and should keep its WebGPU surface unconfigured rather than
/// retaining swap buffers.
#[inline]
pub(crate) const fn web_surface_covered(hidden: bool, suspended: bool, occluded: bool) -> bool {
    hidden || suspended || occluded
}

/// Whether revealing a GPU canvas after `WindowEvent::Occluded(false)` needs a catch-up
/// reconfigure and full repaint in addition to `step_web_occluded`'s `reveal_redraw`.
///
/// An unconfigured WebGPU surface has released its swap-buffer pool, so revealing it while
/// `!hidden && !suspended` must always reconfigure and force a full repaint even if `Rest` was
/// already `Rested` or no cached layers were evicted.
#[inline]
pub(crate) const fn gpu_reveal_needs_redraw(
    base_reveal_redraw: bool,
    surface_unconfigured: bool,
    hidden: bool,
    suspended: bool,
) -> bool {
    base_reveal_redraw || (!hidden && !suspended && surface_unconfigured)
}

/// Like [`gpu_reveal_needs_redraw`], and also requires a redraw on reveal when Frame 0 has not yet
/// presented (`!presented`, for example when a skipped redraw while occluded cleared `dirty` on an
/// already-configured `Draw::Gpu` surface).
#[inline]
pub(crate) const fn gpu_reveal_needs_redraw_for(
    base_reveal_redraw: bool,
    surface_unconfigured: bool,
    presented: bool,
    hidden: bool,
    suspended: bool,
) -> bool {
    gpu_reveal_needs_redraw(base_reveal_redraw, surface_unconfigured || !presented, hidden, suspended)
}

/// Action `resize_surface` should take for a GPU-backed web canvas on a non-zero resize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebResizeSurfaceAction {
    /// Size did not change and the surface is already configured and healthy.
    Keep,
    /// Update `config` to `size` and configure the surface now.
    Configure { size: (u32, u32) },
    /// Canvas is a covered WebGPU surface (`hidden || occluded`): update `config` to `size` and
    /// keep it unconfigured until revealed so background/offscreen resizes never allocate swap
    /// buffers.
    DeferConfigureWhileCovered { size: (u32, u32) },
}

/// Decides how `resize_surface` updates and configures a web GPU surface for non-zero `next`.
pub(crate) fn plan_web_surface_resize(
    backend: rune_gpu::Backend,
    current: (u32, u32),
    next: (u32, u32),
    document: bool,
    hidden: bool,
    occluded: bool,
    health: SurfaceHealth,
) -> WebResizeSurfaceAction {
    let (kept, reconfigure) = super::should_reconfigure_surface(current, next, document);
    if should_unconfigure_web_surface(backend) && (hidden || occluded) {
        return WebResizeSurfaceAction::DeferConfigureWhileCovered { size: kept };
    }
    if reconfigure || !health.can_draw() {
        WebResizeSurfaceAction::Configure { size: kept }
    } else {
        WebResizeSurfaceAction::Keep
    }
}

/// How long a CPU-first web page draws nothing non-ambient before starting synchronous GPU
/// setup, and the longest after its first CPU frame that it waits for quiet.
pub(crate) const GPU_START_QUIET: std::time::Duration = std::time::Duration::from_millis(250);
pub(crate) const GPU_START_QUIET_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Whether a resolved GPU device must yield a browser macrotask before waking `Wake::Ready`
/// so `gpu_side` (`Renderer::new`) runs in a separate browser task from `try_webgl2`.
///
/// WebGPU resolves from browser promises and warms pipelines asynchronously off the main thread;
/// WebGL2 (`wgpu-core`) resolves `request_adapter` and `request_device` synchronously without
/// yielding, and winit's `EventLoopProxy::send_event` dispatches via `queueMicrotask`.
pub(crate) fn needs_ready_yield(backend: rune_gpu::Backend) -> bool {
    backend == rune_gpu::Backend::Gl
}

/// Which backend a scheduled CPU-first GPU startup timer is waiting to start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GpuStartPhase {
    /// WebGPU advertises async pipeline compilation, so probe WebGPU right after the first frame.
    ProbeWebGpu,
    /// Synchronous WebGPU (no `createRenderPipelineAsync`): wait for quiet before probing WebGPU.
    WaitQuietForWebGpu,
    /// Synchronous WebGL2 (no `navigator.gpu`, or WebGPU probe failed): wait for quiet before
    /// starting WebGL2 setup.
    WaitQuietForWebGl2,
    /// Start WebGL2 on the next browser macrotask without waiting for quiet (non-degradable `NeedsGpu`).
    StartWebGl2Now,
    /// Neither WebGPU nor WebGL2 is available: report no GPU on the next turn.
    NoBackend,
}

/// Explicit state machine scheduling CPU-first GPU acquisition (overlapping async WebGPU probe
/// with pre-Frame-0 font boot when supported, and gating synchronous GPU / WebGL2 setup on a
/// quiet window after the first CPU frame).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GpuStartup {
    #[default]
    Idle,
    /// Early async WebGPU probe started when the canvas is ready (in parallel with pre-Frame-0
    /// font fetch/decode) on browsers that support `createRenderPipelineAsync`.
    ProbingEarly {
        webgl_enabled: bool,
    },
    /// The early pre-Frame-0 WebGPU probe failed; defer synchronous WebGL2 fallback or no-backend
    /// reporting until Frame 0 presents (or hits non-degradable `NeedsGpu`).
    EarlyWebGpuFailed {
        webgl_enabled: bool,
    },
    Scheduled {
        attempt: crate::machine::Attempt,
        first_at: crate::time::Instant,
        drawn_at: crate::time::Instant,
        phase: GpuStartPhase,
        webgl_enabled: bool,
        urgent: bool,
    },
    ProbingWebGpu {
        first_at: crate::time::Instant,
        drawn_at: crate::time::Instant,
        webgl_enabled: bool,
        urgent: bool,
    },
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GpuStartupEvent {
    /// Canvas is ready on a CPU-first page before Frame 0: starts the async WebGPU probe
    /// immediately in parallel with font boot on desktop when
    /// `has_navigator_gpu && compiles_async && !is_mobile`. On mobile, defers until
    /// `FirstPresented` (or non-degradable `NeedsGpu`) so Frame 0 presents first.
    CanvasReady {
        has_navigator_gpu: bool,
        compiles_async: bool,
        webgl_enabled: bool,
        is_mobile: bool,
    },
    FirstPresented {
        at: crate::time::Instant,
        has_navigator_gpu: bool,
        compiles_async: bool,
        webgl_enabled: bool,
    },
    /// A frame hit a non-degradable `NeedsGpu` error that the CPU canvas cannot paint, so GPU
    /// acquisition must start immediately on the next macrotask instead of waiting for frame 1 or
    /// the quiet window.
    NeedsGpu {
        at: crate::time::Instant,
        has_navigator_gpu: bool,
        webgl_enabled: bool,
    },
    FrameDrawn { at: crate::time::Instant },
    CheckDue { attempt: crate::machine::Attempt, now: crate::time::Instant },
    WebGpuSucceeded,
    WebGpuFailed { now: crate::time::Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GpuStartupEffect {
    ScheduleCheck { delay: std::time::Duration, attempt: crate::machine::Attempt },
    AskWebGpu,
    AskWebGl2,
    FailNoBackend,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<GpuStartup>() <= 2 * std::mem::size_of::<crate::time::Instant>() + 8);
    assert!(std::mem::size_of::<GpuStartup>() <= 40);
    assert!(std::mem::size_of::<GpuStartupEvent>() <= std::mem::size_of::<crate::time::Instant>() + 8);
    assert!(std::mem::size_of::<GpuStartupEvent>() <= 24);
    assert!(std::mem::size_of::<GpuStartupEffect>() <= 24);
};

fn quiet_remaining(
    first_at: crate::time::Instant,
    drawn_at: crate::time::Instant,
    now: crate::time::Instant,
) -> Option<std::time::Duration> {
    let since_first = now.saturating_duration_since(first_at);
    if since_first >= GPU_START_QUIET_LIMIT {
        return None;
    }
    let since_draw = now.saturating_duration_since(drawn_at);
    if since_draw >= GPU_START_QUIET {
        return None;
    }
    let until_quiet = GPU_START_QUIET.saturating_sub(since_draw);
    let until_limit = GPU_START_QUIET_LIMIT.saturating_sub(since_first);
    Some(until_quiet.min(until_limit))
}

impl GpuStartup {
    pub(crate) fn step(
        &mut self,
        seq: &mut crate::machine::Seq,
        event: GpuStartupEvent,
    ) -> crate::machine::Effects<GpuStartupEffect> {
        use crate::machine::Effects;
        use std::time::Duration;
        match (*self, event) {
            (
                Self::Idle,
                GpuStartupEvent::CanvasReady {
                    has_navigator_gpu,
                    compiles_async,
                    webgl_enabled,
                    is_mobile,
                },
            ) => {
                if has_navigator_gpu && compiles_async && !is_mobile {
                    *self = Self::ProbingEarly { webgl_enabled };
                    Effects::one(GpuStartupEffect::AskWebGpu)
                } else {
                    Effects::none()
                }
            }
            (Self::ProbingEarly { .. }, GpuStartupEvent::WebGpuSucceeded) => {
                *self = Self::Done;
                Effects::none()
            }
            (Self::ProbingEarly { webgl_enabled }, GpuStartupEvent::WebGpuFailed { .. }) => {
                *self = Self::EarlyWebGpuFailed { webgl_enabled };
                Effects::none()
            }
            (
                Self::ProbingEarly { webgl_enabled },
                GpuStartupEvent::FirstPresented { at, .. },
            ) => {
                *self = Self::ProbingWebGpu {
                    first_at: at,
                    drawn_at: at,
                    webgl_enabled,
                    urgent: false,
                };
                Effects::none()
            }
            (
                Self::ProbingEarly { webgl_enabled },
                GpuStartupEvent::NeedsGpu { at, .. },
            ) => {
                *self = Self::ProbingWebGpu {
                    first_at: at,
                    drawn_at: at,
                    webgl_enabled,
                    urgent: true,
                };
                Effects::none()
            }
            (
                Self::EarlyWebGpuFailed { webgl_enabled },
                GpuStartupEvent::FirstPresented { at, .. },
            ) => {
                let (phase, delay) = if webgl_enabled {
                    (GpuStartPhase::WaitQuietForWebGl2, GPU_START_QUIET)
                } else {
                    (GpuStartPhase::NoBackend, Duration::ZERO)
                };
                let attempt = seq.next();
                *self = Self::Scheduled {
                    attempt,
                    first_at: at,
                    drawn_at: at,
                    phase,
                    webgl_enabled,
                    urgent: false,
                };
                Effects::one(GpuStartupEffect::ScheduleCheck { attempt, delay })
            }
            (
                Self::EarlyWebGpuFailed { webgl_enabled },
                GpuStartupEvent::NeedsGpu { at, .. },
            ) => {
                let phase = if webgl_enabled {
                    GpuStartPhase::StartWebGl2Now
                } else {
                    GpuStartPhase::NoBackend
                };
                let attempt = seq.next();
                *self = Self::Scheduled {
                    attempt,
                    first_at: at,
                    drawn_at: at,
                    phase,
                    webgl_enabled,
                    urgent: true,
                };
                Effects::one(GpuStartupEffect::ScheduleCheck { attempt, delay: Duration::ZERO })
            }
            (
                Self::Idle,
                GpuStartupEvent::FirstPresented { at, has_navigator_gpu, compiles_async, webgl_enabled },
            ) => {
                let (phase, delay) = if has_navigator_gpu && compiles_async {
                    (GpuStartPhase::ProbeWebGpu, Duration::ZERO)
                } else if has_navigator_gpu {
                    (GpuStartPhase::WaitQuietForWebGpu, GPU_START_QUIET)
                } else if webgl_enabled {
                    (GpuStartPhase::WaitQuietForWebGl2, GPU_START_QUIET)
                } else {
                    (GpuStartPhase::NoBackend, Duration::ZERO)
                };
                let attempt = seq.next();
                *self = Self::Scheduled { attempt, first_at: at, drawn_at: at, phase, webgl_enabled, urgent: false };
                Effects::one(GpuStartupEffect::ScheduleCheck { attempt, delay })
            }
            (
                Self::Idle,
                GpuStartupEvent::NeedsGpu { at, has_navigator_gpu, webgl_enabled },
            ) => {
                let phase = if has_navigator_gpu {
                    GpuStartPhase::ProbeWebGpu
                } else if webgl_enabled {
                    GpuStartPhase::StartWebGl2Now
                } else {
                    GpuStartPhase::NoBackend
                };
                let attempt = seq.next();
                *self = Self::Scheduled { attempt, first_at: at, drawn_at: at, phase, webgl_enabled, urgent: true };
                Effects::one(GpuStartupEffect::ScheduleCheck { attempt, delay: Duration::ZERO })
            }
            (
                Self::Scheduled { first_at, drawn_at, phase, webgl_enabled, urgent: false, .. },
                GpuStartupEvent::NeedsGpu { .. },
            ) => {
                let next_phase = match phase {
                    GpuStartPhase::WaitQuietForWebGpu => GpuStartPhase::ProbeWebGpu,
                    GpuStartPhase::WaitQuietForWebGl2 => GpuStartPhase::StartWebGl2Now,
                    other => other,
                };
                let attempt = seq.next();
                *self = Self::Scheduled { attempt, first_at, drawn_at, phase: next_phase, webgl_enabled, urgent: true };
                Effects::one(GpuStartupEffect::ScheduleCheck { attempt, delay: Duration::ZERO })
            }
            (
                Self::ProbingWebGpu { first_at, drawn_at, webgl_enabled, urgent: false },
                GpuStartupEvent::NeedsGpu { .. },
            ) => {
                *self = Self::ProbingWebGpu { first_at, drawn_at, webgl_enabled, urgent: true };
                Effects::none()
            }
            (
                Self::Scheduled { attempt, first_at, drawn_at, phase, webgl_enabled, urgent },
                GpuStartupEvent::FrameDrawn { at },
            ) => {
                *self = Self::Scheduled { attempt, first_at, drawn_at: drawn_at.max(at), phase, webgl_enabled, urgent };
                Effects::none()
            }
            (
                Self::ProbingWebGpu { first_at, drawn_at, webgl_enabled, urgent },
                GpuStartupEvent::FrameDrawn { at },
            ) => {
                *self = Self::ProbingWebGpu { first_at, drawn_at: drawn_at.max(at), webgl_enabled, urgent };
                Effects::none()
            }
            (
                Self::Scheduled { attempt: expected, first_at, drawn_at, phase, webgl_enabled, urgent },
                GpuStartupEvent::CheckDue { attempt, now },
            ) if attempt == expected => match phase {
                GpuStartPhase::ProbeWebGpu => {
                    *self = Self::ProbingWebGpu { first_at, drawn_at, webgl_enabled, urgent };
                    Effects::one(GpuStartupEffect::AskWebGpu)
                }
                GpuStartPhase::WaitQuietForWebGpu => match quiet_remaining(first_at, drawn_at, now) {
                    Some(delay) => {
                        let next = seq.next();
                        *self = Self::Scheduled { attempt: next, first_at, drawn_at, phase, webgl_enabled, urgent };
                        Effects::one(GpuStartupEffect::ScheduleCheck { attempt: next, delay })
                    }
                    None => {
                        *self = Self::ProbingWebGpu { first_at, drawn_at, webgl_enabled, urgent };
                        Effects::one(GpuStartupEffect::AskWebGpu)
                    }
                },
                GpuStartPhase::WaitQuietForWebGl2 => match quiet_remaining(first_at, drawn_at, now) {
                    Some(delay) => {
                        let next = seq.next();
                        *self = Self::Scheduled { attempt: next, first_at, drawn_at, phase, webgl_enabled, urgent };
                        Effects::one(GpuStartupEffect::ScheduleCheck { attempt: next, delay })
                    }
                    None => {
                        *self = Self::Done;
                        Effects::one(GpuStartupEffect::AskWebGl2)
                    }
                },
                GpuStartPhase::StartWebGl2Now => {
                    *self = Self::Done;
                    Effects::one(GpuStartupEffect::AskWebGl2)
                }
                GpuStartPhase::NoBackend => {
                    *self = Self::Done;
                    Effects::one(GpuStartupEffect::FailNoBackend)
                }
            },
            (Self::ProbingWebGpu { .. }, GpuStartupEvent::WebGpuSucceeded) => {
                *self = Self::Done;
                Effects::none()
            }
            (
                Self::ProbingWebGpu { first_at, drawn_at, webgl_enabled, urgent },
                GpuStartupEvent::WebGpuFailed { now },
            ) => {
                if !webgl_enabled {
                    *self = Self::Done;
                    return Effects::one(GpuStartupEffect::FailNoBackend);
                }
                // Always schedule via a macrotask (remaining quiet time, or Duration::ZERO if
                // already quiet or urgent due to non-degradable NeedsGpu) so synchronous WebGL2
                // setup never runs inside requestAdapter's Promise microtask.
                let (phase, delay) = if urgent {
                    (GpuStartPhase::StartWebGl2Now, Duration::ZERO)
                } else {
                    (GpuStartPhase::WaitQuietForWebGl2, quiet_remaining(first_at, drawn_at, now).unwrap_or(Duration::ZERO))
                };
                let attempt = seq.next();
                *self = Self::Scheduled {
                    attempt,
                    first_at,
                    drawn_at,
                    phase,
                    webgl_enabled: true,
                    urgent,
                };
                Effects::one(GpuStartupEffect::ScheduleCheck { attempt, delay })
            }
            _ => Effects::none(),
        }
    }
}

#[cfg(test)]
#[path = "startup_tests.rs"]
mod tests;

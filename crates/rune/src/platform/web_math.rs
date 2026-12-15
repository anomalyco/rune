//! The arithmetic behind the browser shell: the canvas's size in device pixels, when a resize
//! needs the surface configured again, and the band a page's canvas covers. Kept out of
//! `platform/web.rs`, which only builds on `wasm32`, so the tests run headless.
#![cfg_attr(not(test), allow(dead_code))]

pub(crate) mod click_through;
pub(crate) mod cpu_canvas;
pub(crate) mod draw_mode;
pub(crate) mod focus_policy;
pub(crate) mod gpu_recovery;
pub(crate) mod handover_machine;
pub(crate) mod in_canvas;
pub(crate) mod islands;
pub(crate) mod lifecycle;
pub(crate) mod page_fonts;
pub(crate) mod panic;
pub(crate) mod platform_events;
pub(crate) mod pointer_telemetry;
pub(crate) mod present;
pub(crate) mod raf_wake;
pub(crate) mod startup;
pub(crate) mod touch_selection;
pub(crate) mod viewport_keyboard;
pub(crate) mod wasm_worker;

#[allow(unused_imports)]
pub(crate) use startup::{
    CONFIGURE_MAX_FAILURES, CONFIGURE_RETRY_BASE, GPU_START_QUIET, GPU_START_QUIET_LIMIT,
    GpuStartPhase, GpuStartup, GpuStartupEffect, GpuStartupEvent, SurfaceHealth,
    SurfaceHealthEffect, SurfaceHealthEvent, WebResizeSurfaceAction, gpu_reveal_needs_redraw,
    initial_web_suspended, needs_ready_yield, plan_web_surface_resize,
    should_unconfigure_web_surface, web_surface_covered,
};

/// The canvas's size in device pixels. `css` is the canvas's CSS box and `reported` what winit
/// reported for it. A canvas reports pixels, but an emulated device scale reports CSS pixels, so
/// where a side disagrees with the canvas's own box the box wins. A window that fits its content
/// (`fit_height`) keeps the reported height: the app measures its content and sets the height
/// itself, so the box is only as tall as the last frame's content.
pub(crate) fn fix_canvas_size(css: (f32, f32), reported: (u32, u32), spec: (f32, f32), scale: f32, fit_height: bool) -> (u32, u32) {
    let scale = scale.max(1e-3);
    let want = |css: f32| (css * scale).round().max(1.0) as u32;
    // Within a pixel of the box the browser's own number is the box's: it knows the device
    // grid, and a fractional CSS box rounds by a fraction of a pixel either way.
    let fixed = |got: u32, css: f32| {
        if css > 0.0 && (got as f32 - want(css) as f32).abs() > scale.ceil() + 1.0 { want(css) } else { got }
    };
    let (w, h) = css;
    let mut size = reported;
    if w > 0.0 { size.0 = fixed(size.0, w); }
    if !fit_height && h > 0.0 { size.1 = fixed(size.1, h); }
    if size.0 == 0 { size.0 = if w > 0.0 { want(w) } else { want(spec.0) }; }
    if size.1 == 0 { size.1 = if !fit_height && h > 0.0 { want(h) } else { want(spec.1) }; }
    size
}

/// The surface's next size and whether it needs configuring again. `current` is the size it is
/// configured at. A page (`document`) never shrinks its surface: a phone's toolbar expanding
/// shrinks the viewport for a moment mid-scroll, and a web surface configured again destroys and
/// reallocates its swapchain textures in the GPU process right then.
pub(crate) fn should_reconfigure_surface(current: (u32, u32), next: (u32, u32), document: bool) -> ((u32, u32), bool) {
    if next.0 == 0 || next.1 == 0 || next == current { return (current, false); }
    if document && next.0 == current.0 && next.1 < current.1 { return (current, false); }
    (next, true)
}

/// The surface format, optional `view_formats` entry, and render-target format for a web canvas.
///
/// Mirrors native `window::surface::surface_config`:
/// - `srgb_blend == true`: wants a non-sRGB render target (`remove_srgb_suffix`) so the target
///   writes and blends already sRGB-encoded values without encoding a second time.
/// - `srgb_blend == false`: wants an `*Srgb` render target (`add_srgb_suffix`) so the target
///   encodes linear shader outputs once on write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SurfaceFormats {
    pub surface: wgpu::TextureFormat,
    pub view_format: Option<wgpu::TextureFormat>,
    pub render: wgpu::TextureFormat,
}

impl SurfaceFormats {
    /// Whether the renderer must encode sampled sRGB images in the shader (non-sRGB target).
    pub(crate) fn srgb_blend(self) -> bool {
        !self.render.is_srgb()
    }
}

/// Chooses the canvas configuration format and render target format for `srgb_blend`.
///
/// Prefers configuring the surface directly in the wanted format when `supported` lists it
/// (e.g. WebGL2 exposes both `Rgba8UnormSrgb` and `Rgba8Unorm`). Otherwise keeps `preferred`
/// and exposes the wanted twin via `view_format` on backends that support view-format aliasing
/// (WebGPU canvases configure only non-sRGB formats and accept sRGB view formats).
pub(crate) fn select_surface_formats(
    preferred: wgpu::TextureFormat,
    supported: &[wgpu::TextureFormat],
    backend: wgpu::Backend,
    srgb_blend: bool,
) -> SurfaceFormats {
    let wanted = if srgb_blend {
        preferred.remove_srgb_suffix()
    } else {
        preferred.add_srgb_suffix()
    };
    if wanted == preferred {
        return SurfaceFormats { surface: preferred, view_format: None, render: preferred };
    }
    if supported.contains(&wanted) {
        return SurfaceFormats { surface: wanted, view_format: None, render: wanted };
    }
    if backend != wgpu::Backend::Gl {
        return SurfaceFormats { surface: preferred, view_format: Some(wanted), render: wanted };
    }
    SurfaceFormats { surface: preferred, view_format: None, render: preferred }
}

/// The canvas composite alpha mode and resulting runtime transparency for a web surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SurfaceAlpha {
    pub mode: wgpu::CompositeAlphaMode,
    pub transparent: bool,
}

/// Chooses the canvas `CompositeAlphaMode` and effective `RuntimeCore::transparent` for a web
/// surface requesting `transparent`.
///
/// - Opaque apps (`transparent == false`) keep `default_mode` (`Opaque`) so the browser avoids
///   compositing every frame over the page.
/// - Transparent WebGPU canvases select `PreMultiplied` unconditionally: W3C WebGPU guarantees
///   `"premultiplied"` on every `GPUCanvasContext` and `wgpu`'s webgpu backend maps
///   `CompositeAlphaMode::PreMultiplied` to `GpuCanvasAlphaMode::Premultiplied` in
///   `Surface::configure` even though pinned `wgpu 30.0.1`'s `get_capabilities` statically reports
///   only `[Opaque]` (matching `surface_usage` below).
/// - Transparent WebGL2 canvases select `PreMultiplied` when `supported` advertises it (as Rune's
///   vendored `wgpu-hal` does on `webgl` with explicit `{ alpha: true, premultipliedAlpha: true }`
///   context attributes), and otherwise keep `default_mode` (`Opaque`) while keeping runtime
///   transparency enabled so unpatched `wgpu-hal` builds still satisfy `wgpu-core` validation.
pub(crate) fn select_surface_alpha(
    default_mode: wgpu::CompositeAlphaMode,
    supported: &[wgpu::CompositeAlphaMode],
    backend: wgpu::Backend,
    transparent: bool,
) -> SurfaceAlpha {
    if !transparent {
        return SurfaceAlpha { mode: default_mode, transparent: false };
    }
    if supported.contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        || backend == wgpu::Backend::BrowserWebGpu
    {
        return SurfaceAlpha { mode: wgpu::CompositeAlphaMode::PreMultiplied, transparent: true };
    }
    if backend == wgpu::Backend::Gl {
        return SurfaceAlpha { mode: default_mode, transparent: true };
    }
    SurfaceAlpha { mode: default_mode, transparent: false }
}

/// Negotiated WebGPU canvas swapchain format/usage profile from the detached-canvas probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebGpuCanvasProfile {
    pub format_override: Option<wgpu::TextureFormat>,
    pub allow_copy_usage: bool,
}

impl Default for WebGpuCanvasProfile {
    fn default() -> Self {
        Self { format_override: None, allow_copy_usage: true }
    }
}

/// Resolves the base surface format for `backend`, honoring `profile.format_override` on
/// `BrowserWebGpu` when supported by the surface capabilities.
pub(crate) fn resolve_preferred_surface_format(
    default_format: wgpu::TextureFormat,
    supported: &[wgpu::TextureFormat],
    backend: wgpu::Backend,
    profile: WebGpuCanvasProfile,
) -> wgpu::TextureFormat {
    if backend == wgpu::Backend::BrowserWebGpu
        && let Some(override_fmt) = profile.format_override
        && supported.contains(&override_fmt)
    {
        return override_fmt;
    }
    default_format
}

/// Surface texture usages for a web canvas, honoring `profile.allow_copy_usage` on WebGPU.
///
/// WebGPU canvases normally accept `COPY_DST` (retained loop-only frames) and `COPY_SRC`
/// (backdrop copies and drift readback) even though wgpu's capabilities report only
/// `RENDER_ATTACHMENT`. When the detached-canvas probe only passed without copy usages,
/// `allow_copy_usage == false` restricts WebGPU to `RENDER_ATTACHMENT`. WebGL2 runs through
/// `wgpu-core`, which rejects any usage absent from `caps_usages`.
pub(crate) fn surface_usage_with_profile(
    caps_usages: wgpu::TextureUsages,
    backend: wgpu::Backend,
    profile: WebGpuCanvasProfile,
) -> wgpu::TextureUsages {
    let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
    if backend == wgpu::Backend::BrowserWebGpu {
        if profile.allow_copy_usage {
            usage |= wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC;
        }
    } else {
        usage |= caps_usages & wgpu::TextureUsages::COPY_SRC;
    }
    usage
}

/// Default surface texture usages for a web canvas (full WebGPU copy usages enabled).
pub(crate) fn surface_usage(
    caps_usages: wgpu::TextureUsages,
    backend: wgpu::Backend,
) -> wgpu::TextureUsages {
    surface_usage_with_profile(caps_usages, backend, WebGpuCanvasProfile::default())
}

/// Whether `backend` requires explicit `Device::poll` calls to deliver `on_submitted_work_done`
/// and `map_async` callbacks. WebGPU delivers them from browser promises (and `Device::poll` is a
/// no-op there); `wgpu-core`'s WebGL2 backend only fires them when polled.
pub(crate) fn needs_device_poll(backend: wgpu::Backend) -> bool {
    backend != wgpu::Backend::BrowserWebGpu
}

/// GPU backends the web host can attempt for a canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebBackend {
    WebGpu,
    WebGl2,
}

/// Adapter options for a web GPU backend (`WebGPU` with `compatible_surface: None`, or `WebGL2`
/// with `compatible_surface: Some(&surface)`), using the active startup power preference
/// ([`crate::set_gpu_power_preference`]).
///
/// By default `power_preference` is [`wgpu::PowerPreference::None`] so
/// `navigator.gpu.requestAdapter` omits `powerPreference` and lets the browser choose the GPU
/// (e.g. Chromium picks `LowPower` on battery and `HighPerformance` on AC power, avoids forcing
/// an integrated GPU that cannot import textures across to a discrete display GPU on Linux, and
/// avoids Chrome's Windows console warning for explicit `powerPreference`). When an app
/// explicitly configures `LowPower` or `HighPerformance`, that preference is passed through.
pub(crate) fn adapter_options<'a, 'b>(
    compatible_surface: Option<&'a wgpu::Surface<'b>>,
) -> wgpu::RequestAdapterOptions<'a, 'b> {
    adapter_options_with(compatible_surface, crate::gpu::power::current())
}

/// Pure form of [`adapter_options`] parameterized by `power_preference` for unit tests.
pub(crate) fn adapter_options_with<'a, 'b>(
    compatible_surface: Option<&'a wgpu::Surface<'b>>,
    power_preference: wgpu::PowerPreference,
) -> wgpu::RequestAdapterOptions<'a, 'b> {
    wgpu::RequestAdapterOptions {
        power_preference,
        compatible_surface,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }
}

/// Backends to attempt in order, given whether `navigator.gpu` is exposed and whether the
/// `webgl` cargo feature is enabled.
///
/// When `navigator.gpu` is absent (insecure origin, WebGPU disabled by flag while
/// `canvas.getContext("webgpu")` still exists, or a browser without WebGPU), WebGPU is skipped
/// so the canvas is never locked to a `"webgpu"` context before WebGL2 runs. When `navigator.gpu`
/// is present, WebGPU probes for an adapter and device before creating a canvas surface, leaving
/// the canvas free for WebGL2 if either fails.
pub(crate) fn backend_order(has_navigator_gpu: bool, webgl_enabled: bool) -> &'static [WebBackend] {
    match (has_navigator_gpu, webgl_enabled) {
        (true, true) => &[WebBackend::WebGpu, WebBackend::WebGl2],
        (true, false) => &[WebBackend::WebGpu],
        (false, true) => &[WebBackend::WebGl2],
        (false, false) => &[],
    }
}

/// How the web host handles a lost GPU device or WebGL2 context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LossAction {
    /// Fall back to the CPU 2D canvas under the GPU canvas. `recoverable` is true for WebGL2
    /// context loss, where a later `webglcontextrestored` hands back over to WebGL2.
    FallbackToCpu { recoverable: bool },
    /// Drop the lost GPU side and pause rendering until `webglcontextrestored` rebuilds it.
    PauseForRestore,
    /// Show the fatal GPU-lost message and exit the loop.
    #[cfg(target_arch = "wasm32")]
    Fatal,
    /// `GpuLossPolicy::Terminal`: keep the page and canvas alive in the DOM, drop the GPU side,
    /// refuse CPU fallback and WebGL2 restore, publish `window_error`, and wake `poll` once.
    TerminalLatch,
}

/// Whether the `webglcontextlost` listener should call `event.preventDefault()` so the browser
/// can later fire `webglcontextrestored`.
pub(crate) const fn webgl_prevent_default(policy: crate::GpuLossPolicy) -> bool {
    !matches!(policy, crate::GpuLossPolicy::Terminal)
}

/// Decides how the web host responds when the GPU device or WebGL2 context is lost under
/// `policy`.
pub(crate) fn loss_action_for_policy(
    policy: crate::GpuLossPolicy,
    is_webgl: bool,
    gpu_first: bool,
    embedded: bool,
    document: bool,
) -> LossAction {
    if matches!(policy, crate::GpuLossPolicy::Terminal) {
        return LossAction::TerminalLatch;
    }
    loss_action(is_webgl, gpu_first, embedded, document)
}

/// Decides how the web host responds when the GPU device or WebGL2 context is lost under the
/// default `GpuLossPolicy::Recover` policy (while bounded recovery is still available).
///
/// WebGL2 context loss is recoverable when `webglcontextrestored` fires: full-window pages
/// (`!embedded && !document`) fall back to the CPU canvas immediately so they are never blank
/// while waiting (or if restore never arrives), while inline and document pages pause in place
/// until restore.
///
/// WebGPU device loss mirrors that split under bounded `WebGpuRecovery` (3 losses per 5-minute
/// window): full-window CPU-first pages fall back to the CPU canvas while re-acquiring, while
/// `GpuFirst` (`CpuFirst::Off`, inline, and document) pages pause in place (`Draw::ContextLost`)
/// until re-acquisition succeeds or exhausts its retry budget.
pub(crate) fn loss_action(is_webgl: bool, gpu_first: bool, embedded: bool, document: bool) -> LossAction {
    if is_webgl {
        if !embedded && !document {
            LossAction::FallbackToCpu { recoverable: true }
        } else {
            LossAction::PauseForRestore
        }
    } else if gpu_first || embedded || document {
        LossAction::PauseForRestore
    } else {
        LossAction::FallbackToCpu { recoverable: true }
    }
}

/// Web draw state reduced to the facts `WebFrameHost::gate` needs to decide whether a frame runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebDrawKind {
    Cpu,
    HandingOver,
    Gpu,
    ContextLost,
    TerminalFailed,
    Moving,
}

/// Decides whether a web frame skips, steps before acquiring (`Gate::QuietTimer`), or draws
/// (`Gate::Draw`). `HandingOver` always draws so CPU animations stay live during `WaitingDone`.
pub(crate) fn web_frame_gate(
    suspended: bool,
    draw: WebDrawKind,
    quiet_candidate: bool,
) -> crate::frame::host_step::Gate {
    if suspended || matches!(draw, WebDrawKind::ContextLost | WebDrawKind::TerminalFailed | WebDrawKind::Moving) {
        crate::frame::host_step::Gate::Skip
    } else if draw == WebDrawKind::Gpu && quiet_candidate {
        crate::frame::host_step::Gate::QuietTimer
    } else {
        crate::frame::host_step::Gate::Draw
    }
}

/// Whether a web wake (due timer or app wake) runs `covered_wake` directly instead of calling
/// `request_redraw`: browsers pause `requestAnimationFrame` while a tab is hidden, and a
/// zero-size suspended canvas skips drawing in [`web_frame_gate`].
#[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
pub(crate) fn web_wake_covered(hidden: bool, suspended: bool) -> bool {
    hidden || suspended
}

/// Next timer wait target on the web while hidden or suspended: floors overdue/zero timers by
/// one frame interval after `polled_at` so `wake_after(Duration::ZERO)` never spins.
#[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
pub(crate) fn web_hidden_timer_target(deadline: f64, polled_at: f64) -> f64 {
    deadline.max(polled_at + crate::window::TIMER_FRAME.as_secs_f64())
}

/// Whether a presented GPU frame can be recorded in [`crate::window::Presented`] so a later
/// redraw that builds the same pixels skips acquiring and presenting a canvas texture.
pub(crate) fn should_record_presented(
    drawn: bool,
    moving: bool,
    stale: bool,
    has_window_frame: bool,
) -> bool {
    drawn && !moving && !stale && !has_window_frame
}

/// Outcome of one `wgpu::Surface::get_current_texture` call without the texture payload, so
/// acquisition policy can be tested off `wasm32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebAcquireStatus {
    Ready,
    Timeout,
    Occluded,
    OutdatedOrLost,
    Validation,
}

/// Action taken after `get_current_texture` returns [`WebAcquireStatus`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebAcquireAction {
    UseTexture,
    ReconfigureAndRetry,
    Miss(crate::window::Missed),
}

/// Maps a canvas texture acquisition status and remaining reconfigure retries to an action.
///
/// Transient `Timeout` and `Occluded` statuses return missed frames instead of terminating the
/// app; `Outdated` and `Lost` reconfigure once before becoming fatal `Missed::Unconfigured`.
pub(crate) fn web_acquire_action(status: WebAcquireStatus, retries_left: u8) -> WebAcquireAction {
    use crate::window::Missed;
    match status {
        WebAcquireStatus::Ready => WebAcquireAction::UseTexture,
        WebAcquireStatus::Timeout => WebAcquireAction::Miss(Missed::Timeout),
        WebAcquireStatus::Occluded => WebAcquireAction::Miss(Missed::Occluded),
        WebAcquireStatus::OutdatedOrLost if retries_left > 0 => WebAcquireAction::ReconfigureAndRetry,
        WebAcquireStatus::OutdatedOrLost | WebAcquireStatus::Validation => {
            WebAcquireAction::Miss(Missed::Unconfigured)
        }
    }
}

/// How the web host responds inside `FrameHost::on_missed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebMissAction {
    /// Canvas acquisition failed fatally: report the error and end the event loop.
    Fatal,
    /// Surface is occluded: step covered work if unstepped, without requesting another rAF.
    CoveredOnly,
    /// Transient miss: step covered work if unstepped and request a redraw on the next rAF.
    RetryNextFrame,
}

/// Classifies a missed web frame for `WebFrameHost::on_missed`.
pub(crate) fn web_miss_action(missed: crate::window::Missed) -> WebMissAction {
    use crate::window::Missed;
    match missed {
        Missed::Unconfigured => WebMissAction::Fatal,
        Missed::Occluded => WebMissAction::CoveredOnly,
        Missed::Timeout => WebMissAction::RetryNextFrame,
        #[cfg(not(target_arch = "wasm32"))]
        Missed::Outdated => WebMissAction::RetryNextFrame,
    }
}

/// Whether `WebFrameHost::post_step_check` should drop the acquired drawable and reblend.
///
/// Skips re-acquiring when this frame already tried reblending for `rt_srgb` (for example on a
/// WebGL2 surface without an sRGB twin where the chosen format cannot match `rt_srgb`).
pub(crate) fn should_post_step_reblend(
    renderer_srgb: bool,
    rt_srgb: bool,
    reblend_tried: Option<bool>,
) -> bool {
    renderer_srgb != rt_srgb && reblend_tried != Some(rt_srgb)
}

/// How a browser represents `Element.scrollLeft` on a `direction: rtl` container.
///
/// Matches `detectRtlScrollType()` in `platform/web/bridge.js`:
/// - `Negative` (CSSOM View standard: Chromium >= 85, Firefox, Safari >= 15.4): `0` at the right
///   (start) edge, `-max` at the left (end) edge.
/// - `Reverse` (legacy Edge/IE): `0` at the right (start) edge, `+max` at the left (end) edge.
/// - `Default` (legacy Blink/WebKit): `+max` at the right (start) edge, `0` at the left (end) edge.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RtlScrollModel {
    Negative,
    Reverse,
    Default,
}

/// Converts a DOM `Element.scrollLeft` reading into Rune's logical horizontal scroll offset
/// (`0..=max_scroll`, measuring distance from the inline-start edge).
#[cfg(test)]
pub(crate) fn scroll_x_from_dom(
    scroll_left: f32,
    max_scroll: f32,
    rtl: bool,
    model: RtlScrollModel,
) -> f32 {
    if !scroll_left.is_finite() || !max_scroll.is_finite() {
        return 0.0;
    }
    let max = max_scroll.max(0.0);
    let logical = if !rtl {
        scroll_left
    } else {
        match model {
            RtlScrollModel::Negative => -scroll_left,
            RtlScrollModel::Reverse => scroll_left,
            RtlScrollModel::Default => max - scroll_left,
        }
    };
    logical.clamp(0.0, max)
}

/// Converts Rune's logical horizontal scroll offset (`0..=max_scroll`) into the DOM
/// `Element.scrollLeft` value expected by the browser's RTL scroll model.
#[cfg(test)]
pub(crate) fn scroll_x_to_dom(
    offset: f32,
    max_scroll: f32,
    rtl: bool,
    model: RtlScrollModel,
) -> f32 {
    if !offset.is_finite() || !max_scroll.is_finite() {
        return 0.0;
    }
    let max = max_scroll.max(0.0);
    let clamped = offset.clamp(0.0, max);
    if !rtl {
        clamped
    } else {
        match model {
            RtlScrollModel::Negative => if clamped == 0.0 { 0.0 } else { -clamped },
            RtlScrollModel::Reverse => clamped,
            RtlScrollModel::Default => max - clamped,
        }
    }
}

/// Builds the web host's `Runtime` and splits off its shared state, compositor, frame-drawn
/// hook and fonts. Kept out of `platform/web/app.rs` so web startup configuration runs in
/// native unit tests.
pub(crate) type StartedWebRuntime<S> = (
    crate::Runtime<S>,
    std::sync::Arc<crate::app::Shared<S>>,
    Option<Box<dyn crate::compose::Compositor<S>>>,
    Option<crate::frame::encoded::OnFrameDrawn<S>>,
    &'static [&'static [u8]],
);

#[cfg(debug_assertions)]
pub(crate) fn start_web_runtime_with_dev_state<S: 'static>(
    mut app: crate::App<S>,
    viewport: (f32, f32),
    env: crate::Env,
    wake: crate::Waker,
    live_wake: crate::Waker,
    restored_dev_state: Option<Vec<u8>>,
) -> (StartedWebRuntime<S>, Option<crate::app::DevState<S>>) {
    let dev_state = app.dev_state.take();
    let transparent = app.window_options.transparent;
    let color_scheme = app.color_scheme;
    let confirm_leave = app.confirm_leave;
    let preserve_host_focus = focus_policy::resolve_preserve_host_focus(app.preserve_host_focus, app.web_document);
    let compositor = app.compositor.take();
    let on_frame_drawn = app.on_frame_drawn.take();
    let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
    let spec_fonts = app.spec.fonts;
    let (spec, mut state, shared, runtime) = app.into_parts(None);
    if let (Some(ds), Some(bytes)) = (&dev_state, restored_dev_state) {
        if let Some(scope) = runtime.turn_scope {
            struct ScopeGuard<'a, S: 'static> {
                state: &'a mut S,
                scope: crate::app::TurnScope<S>,
            }
            impl<S: 'static> Drop for ScopeGuard<'_, S> {
                fn drop(&mut self) {
                    self.scope.leave(self.state, None);
                }
            }
            scope.enter(&mut *state, None);
            let guard = ScopeGuard { state: &mut *state, scope };
            ds.restore(guard.state, bytes);
        } else {
            ds.restore(&mut state, bytes);
        }
    }
    let mut rt = crate::tooling::runtime_for_configured(&spec, state, viewport, env, wake, Some(runtime));
    rt.core_mut().transparent = transparent;
    rt.core_mut().set_preserve_host_focus(preserve_host_focus);
    rt.core_mut().host.set_color_scheme(color_scheme);
    rt.core_mut().host.confirm_leave.seed(confirm_leave);
    // Live values wake on their own lane so a value already drawn in the frame that published
    // it does not trigger Wake::App's invalidate and redundant redraw.
    rt.set_live_waker(live_wake);
    if let Some(attach) = attach_playground {
        attach(&mut rt, playground, &spec, None, None, true)
            .unwrap_or_else(|e| crate::tooling::die(&e));
    }
    rt.core_mut().set_touch_hold_policy(crate::runtime::TouchHoldPolicy::ConfirmingTimer);
    rt.track_marks = compositor.is_some();
    ((*rt, shared, compositor, on_frame_drawn, spec_fonts), dev_state)
}

pub(crate) fn start_web_runtime<S: 'static>(
    mut app: crate::App<S>,
    viewport: (f32, f32),
    env: crate::Env,
    wake: crate::Waker,
    live_wake: crate::Waker,
) -> StartedWebRuntime<S> {
    #[cfg(debug_assertions)]
    {
        let _ = &mut app;
        start_web_runtime_with_dev_state(app, viewport, env, wake, live_wake, None).0
    }
    #[cfg(not(debug_assertions))]
    {
        let transparent = app.window_options.transparent;
        let color_scheme = app.color_scheme;
        let confirm_leave = app.confirm_leave;
        let preserve_host_focus = focus_policy::resolve_preserve_host_focus(app.preserve_host_focus, app.web_document);
        let compositor = app.compositor.take();
        let on_frame_drawn = app.on_frame_drawn.take();
        let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
        let spec_fonts = app.spec.fonts;
        let (spec, state, shared, runtime) = app.into_parts(None);
        let mut rt = crate::tooling::runtime_for_configured(&spec, state, viewport, env, wake, Some(runtime));
        rt.core_mut().transparent = transparent;
        rt.core_mut().set_preserve_host_focus(preserve_host_focus);
        rt.core_mut().host.set_color_scheme(color_scheme);
        rt.core_mut().host.confirm_leave.seed(confirm_leave);
        // Live values wake on their own lane so a value already drawn in the frame that published
        // it does not trigger Wake::App's invalidate and redundant redraw.
        rt.set_live_waker(live_wake);
        if let Some(attach) = attach_playground {
            attach(&mut rt, playground, &spec, None, None, true)
                .unwrap_or_else(|e| crate::tooling::die(&e));
        }
        rt.core_mut().set_touch_hold_policy(crate::runtime::TouchHoldPolicy::ConfirmingTimer);
        rt.track_marks = compositor.is_some();
        (*rt, shared, compositor, on_frame_drawn, spec_fonts)
    }
}

/// Drains all queued `AppHandle::update` / `update_if` closures from `shared` into `rt`,
/// returning whether any updates were present.
pub(crate) fn drain_runtime_updates<S: 'static>(
    rt: &mut crate::Runtime<S>,
    shared: &crate::app::Shared<S>,
) -> bool {
    drain_runtime_updates_checked(rt, shared).0
}

/// Drains queued `AppHandle::update` / `update_if` closures and returns `(had_updates, any_changed)`
/// so quiet no-op `update_if` batches never discard real `update_if` stale results.
pub(crate) fn drain_runtime_updates_checked<S: 'static>(
    rt: &mut crate::Runtime<S>,
    shared: &crate::app::Shared<S>,
) -> (bool, bool) {
    let updates = shared.take_updates();
    let had_updates = !updates.is_empty();
    let mut any_changed = false;
    for update in updates {
        any_changed |= rt.update_if(update);
    }
    let title_changed = shared.menus.sync_app_menu_title(rt.core_mut());
    (had_updates || title_changed, any_changed || title_changed)
}

/// Drains pre-start shortcut jobs and queued `AppHandle::update` / `update_if` closures on
/// `target` under `shortcuts.receiving()`, then latches any pending `Tx::wake_after` /
/// `Tx::wake_at` deadlines onto the runtime clock so they arm `ControlFlow::WaitUntil` before
/// Frame 0 commits (matching native `Host::resume`'s `drain_startup`).
pub(crate) fn drain_web_startup_updates<T: ?Sized>(
    shortcuts: &crate::shortcuts::Guard,
    target: &mut T,
    drain_updates: impl FnOnce(&mut T) -> bool,
    schedule_pending_wakes: impl FnOnce(&mut T),
) -> bool {
    shortcuts.drain();
    let had_updates = {
        let _receiving = shortcuts.receiving();
        drain_updates(target)
    };
    if had_updates {
        schedule_pending_wakes(target);
    }
    had_updates
}

/// Chooses the web touch hold policy from whether the browser dispatches live touch
/// `contextmenu` while the finger is still down (Android, Linux, ChromeOS) versus deferring it
/// to lift or omitting it (Windows, iOS/iPadOS, macOS).
pub(crate) fn web_touch_hold_policy(live_contextmenu: bool) -> crate::runtime::TouchHoldPolicy {
    if live_contextmenu {
        crate::runtime::TouchHoldPolicy::HostContextMenu
    } else {
        crate::runtime::TouchHoldPolicy::ConfirmingTimer
    }
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &[u8]) -> bool {
    haystack.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn contains_ignore_ascii_case(haystack: &str, needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn is_desktop_autoscroll_platform_token(token: &str) -> bool {
    starts_with_ignore_ascii_case(token, b"win")
        || contains_ignore_ascii_case(token, b"windows")
        || contains_ignore_ascii_case(token, b"linux")
        || contains_ignore_ascii_case(token, b"chrome os")
        || contains_ignore_ascii_case(token, b"chromeos")
        || contains_ignore_ascii_case(token, b"chromium os")
        || contains_ignore_ascii_case(token, b"cros")
}

fn is_disallowed_autoscroll_token(token: &str) -> bool {
    contains_ignore_ascii_case(token, b"android")
        || contains_ignore_ascii_case(token, b"iphone")
        || contains_ignore_ascii_case(token, b"ipad")
        || contains_ignore_ascii_case(token, b"ipod")
        || contains_ignore_ascii_case(token, b"windows phone")
        || contains_ignore_ascii_case(token, b"wince")
}

/// Whether middle-click autoscroll should be enabled for a browser host described by
/// `navigator.userAgentData.platform`, `navigator.platform`, `navigator.userAgent`, and
/// `navigator.userAgentData.mobile`.
///
/// Enabled on desktop Windows, Linux, and ChromeOS; disabled on macOS, iOS/iPadOS, Android,
/// mobile user agents, and unknown platforms. Prefers `uad_platform` when non-empty and not
/// `"Unknown"`.
pub(crate) fn web_autoscroll_enabled(
    uad_platform: &str,
    platform: &str,
    user_agent: &str,
    mobile: bool,
) -> bool {
    if mobile {
        return false;
    }
    let uad = uad_platform.trim();
    if !uad.is_empty() && !uad.eq_ignore_ascii_case("unknown") {
        if is_disallowed_autoscroll_token(uad)
            || contains_ignore_ascii_case(uad, b"mac")
            || contains_ignore_ascii_case(uad, b"ios")
        {
            return false;
        }
        return is_desktop_autoscroll_platform_token(uad);
    }
    let plat = platform.trim();
    let ua = user_agent.trim();
    if is_disallowed_autoscroll_token(plat) || is_disallowed_autoscroll_token(ua) {
        return false;
    }
    if contains_ignore_ascii_case(plat, b"mac")
        || contains_ignore_ascii_case(plat, b"ios")
        || contains_ignore_ascii_case(ua, b"macintosh")
        || contains_ignore_ascii_case(ua, b"mac os")
    {
        return false;
    }
    if !plat.is_empty() {
        return is_desktop_autoscroll_platform_token(plat);
    }
    contains_ignore_ascii_case(ua, b"windows")
        || contains_ignore_ascii_case(ua, b"cros")
        || contains_ignore_ascii_case(ua, b"chromeos")
        || contains_ignore_ascii_case(ua, b"linux")
}

/// Decodes the `\x1f`-delimited hint produced by `bridge.js::navigatorPlatformHint` and returns
/// [`web_autoscroll_enabled`].
pub(crate) fn web_autoscroll_enabled_from_hint(hint: &str) -> bool {
    let mut parts = hint.split('\x1f');
    let uad = parts.next().unwrap_or("");
    let plat = parts.next().unwrap_or("");
    let ua = parts.next().unwrap_or("");
    let mobile = parts.next().unwrap_or("") == "1";
    web_autoscroll_enabled(uad, plat, ua, mobile)
}

/// Maps a browser `PointerEvent.timeStamp` (milliseconds since `timeOrigin`) onto the runtime
/// clock (`rt_now`, seconds since `wall_start`). Clamps future timestamps to `perf_now_ms`, and
/// falls back to `rt_now` (delivery time) when either browser reading is malformed or non-positive.
pub(crate) fn web_touch_event_time(rt_now: f64, event_ts_ms: f64, perf_now_ms: f64) -> f64 {
    if !event_ts_ms.is_finite() || event_ts_ms <= 0.0 || !perf_now_ms.is_finite() || perf_now_ms <= 0.0 {
        return rt_now;
    }
    let clamped = event_ts_ms.min(perf_now_ms);
    rt_now - (perf_now_ms - clamped) / 1000.0
}

/// Whether a resize's frame waits in a queued microtask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ResizeRedraw {
    #[default]
    Idle,
    Queued,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResizeRedrawEvent {
    /// winit's ResizeObserver or scale callback resized the canvas, which clears it.
    Resized,
    /// The queued microtask ran.
    Fired,
    /// A frame is drawing.
    Drawing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResizeRedrawEffect {
    QueueMicrotask,
    Draw,
}

/// A resize's frame is drawn in a microtask after winit's callback returns (it holds the canvas
/// borrowed while it runs), which is still before the browser paints the cleared canvas. A scale
/// change and the resize after it share one microtask, and a frame drawn first makes it a no-op.
pub(crate) fn step_resize_redraw(state: &mut ResizeRedraw, event: ResizeRedrawEvent) -> crate::machine::Effects<ResizeRedrawEffect> {
    use crate::machine::Effects;
    match (*state, event) {
        (ResizeRedraw::Idle, ResizeRedrawEvent::Resized) => { *state = ResizeRedraw::Queued; Effects::one(ResizeRedrawEffect::QueueMicrotask) }
        (ResizeRedraw::Queued, ResizeRedrawEvent::Fired) => { *state = ResizeRedraw::Idle; Effects::one(ResizeRedrawEffect::Draw) }
        (_, ResizeRedrawEvent::Drawing) => { *state = ResizeRedraw::Idle; Effects::none() }
        (ResizeRedraw::Queued, ResizeRedrawEvent::Resized) | (ResizeRedraw::Idle, ResizeRedrawEvent::Fired) => Effects::none(),
    }
}

#[cfg(test)]
#[path = "web_math_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "web_math_dpr_tests.rs"]
mod dpr_tests;

#[cfg(test)]
#[path = "web_startup_tests.rs"]
mod startup_tests;

#[cfg(test)]
#[path = "web_math/frame_host_tests.rs"]
mod frame_host_tests;

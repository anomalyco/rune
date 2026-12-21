//! WebGPU and WebGL2 backend setup, canvas surface configuration, and GPU frame submission.

use std::{cell::{Cell, RefCell}, future::Future, pin::Pin, rc::Rc};
use rune_window::event_loop::EventLoopProxy;
use crate::{render::{Gpu, Renderer}, runtime::RuntimeCore};
pub(super) use super::draw::{CpuFallbackOutcome, Draw};
pub(super) use super::readback::{
    DoneBarrier, FINISH_LIMIT, Readback, drift_wanted, when_done, when_done_or_timeout,
};
mod restore;
pub(super) use restore::{
    acquire_texture, adopt_canvas_gpu, configure_surface, drain_configure_retry,
    has_configure_retry_due, is_unconfigured, on_covered_resized, on_presented, on_resized,
    reblend, surface_health, sync_under_alpha, unconfigure_surface,
};

use super::{Wake, app::{CompositorFrame, WebApp}, health, readback::{PageOnly, poll_until_done}};

/// An acquired web GPU device and canvas surface, plus an optional prebuilt renderer (a Pass-2
/// async-warmed WebGPU renderer from `pipelines::warm` or a verified deferred-link WebGL2 one).
pub(super) struct ReadyGpu {
    pub(super) gpu: Gpu,
    pub(super) surface: rune_gpu::Surface<'static>,
    pub(super) renderer: Option<Renderer>,
}

/// Startup parameters for [`gpu_side`].
pub(super) struct GpuSideConfig {
    pub(super) size: (u32, u32),
    pub(super) start_covered: bool,
    pub(super) transparent: bool,
    pub(super) policy: crate::GpuLossPolicy,
}

/// The GPU's side of the page: its device, the canvas's surface and Rune's renderer.
pub(super) struct GpuSide {
    _gpu_watch: health::GpuWatch,
    pub(super) gpu: Gpu,
    pub(super) surface: rune_gpu::Surface<'static>,
    pub(super) config: rune_gpu::SurfaceConfiguration,
    pub(super) renderer: Renderer,
    pub(super) backend: rune_gpu::Backend,
    pub(super) damage: crate::window::damage::Damage,
    pub(super) subtree_readbacks: crate::render::subtree_readback::SubtreeReadbackQueue,
    window_key: Option<String>,
    configure_gen: Rc<Cell<u64>>,
    checked_acquire_gen: Cell<u64>,
    lost: Rc<RefCell<Option<Loss>>>,
    health: Rc<RefCell<(crate::machine::Seq, super::web_math::SurfaceHealth)>>,
    retry_due: Rc<Cell<Option<crate::machine::Attempt>>>,
    proxy: EventLoopProxy<Wake>,
}

impl GpuSide {
    /// Generation counter incremented on every surface configuration so `Damage` always draws
    /// whole after a resize, blend switch, or outdated-surface reconfigure, including across
    /// asynchronous WebGPU error-scope completion and `Draw::HandingOver -> Draw::Gpu` moves.
    pub(super) fn surface_generation(&self) -> u64 {
        self.configure_gen.get()
    }
}

/// A GPU device or WebGL2 context loss, terminal uncaptured error, or post-configure WebGPU
/// swapchain acquisition error waiting for `Browser::lost_device` or
/// `IslandManager::drain_lost_devices` to handle.
pub(super) enum Loss {
    WebGpu(String),
    WebGl(String),
    /// Terminal uncaptured GPU error already emitted as `DiagnosticCode::GpuUncapturedError`.
    TerminalError(String),
    /// Post-configure WebGPU `getCurrentTexture()` error caught in an error scope (for example a
    /// Vulkan/Dawn SharedImage GOB-alignment failure after a live resize); only this canvas's
    /// swapchain failed, leaving any shared WebGPU device intact for healthy sibling canvases.
    SwapchainError(String),
}

impl Loss {
    pub(super) fn is_webgl(&self) -> bool {
        matches!(self, Loss::WebGl(_))
    }

    pub(super) fn is_device_loss(&self) -> bool {
        matches!(self, Loss::WebGpu(_) | Loss::WebGl(_))
    }

    pub(super) fn reason(&self) -> &str {
        match self {
            Loss::WebGpu(why)
            | Loss::WebGl(why)
            | Loss::TerminalError(why)
            | Loss::SwapchainError(why) => why,
        }
    }

    pub(super) fn emit_diagnostic(&self, window_key: Option<&str>) {
        if self.is_device_loss() {
            health::emit_device_lost(self.is_webgl(), self.reason(), window_key);
        }
    }
}

/// Probes WebGPU for an adapter and device before touching `canvas`.
///
/// Calling `canvas.getContext("webgpu")` permanently locks the canvas to WebGPU even if
/// `requestAdapter` or `requestDevice` then fails, blocking any WebGL2 fallback on the same
/// canvas. wgpu's WebGPU backend does not need a surface to request an adapter or device, so
/// the canvas surface is created only after both succeed.
#[inline(never)]
pub(super) fn try_webgpu<'a>(
    canvas: &'a web_sys::HtmlCanvasElement,
    features: rune_gpu::Features,
    reject_software: bool,
    target: super::surface::ProbeTarget,
) -> Pin<Box<dyn Future<Output = Result<(Gpu, rune_gpu::Surface<'static>), String>> + 'a>> {
    Box::pin(try_webgpu_inner(canvas, features, reject_software, target))
}

#[inline(never)]
async fn try_webgpu_inner(
    canvas: &web_sys::HtmlCanvasElement,
    features: rune_gpu::Features,
    reject_software: bool,
    target: super::surface::ProbeTarget,
) -> Result<(Gpu, rune_gpu::Surface<'static>), String> {
    let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = rune_gpu::Backends::BROWSER_WEBGPU;
    let instance = rune_gpu::Instance::new(descriptor);
    let adapter = instance.request_adapter(&super::web_math::adapter_options(None))
        .await.map_err(|e| e.to_string())?;
    super::web_math::gpu_recovery::check_adapter(&adapter.get_info(), reject_software)?;
    let optional_features = features
        | rune_gpu::Features::DUAL_SOURCE_BLENDING
        | rune_gpu::Features::TEXTURE_COMPRESSION_BC
        | rune_gpu::Features::TEXTURE_COMPRESSION_ASTC;
    let (required_features, experimental_features) =
        crate::gpu::experimental::resolve(adapter.features(), optional_features);
    let required_limits = Gpu::webgpu_required_limits_for(&adapter.limits(), required_features);
    let (device, queue) = adapter.request_device(&rune_gpu::DeviceDescriptor {
        label: Some("rune web"), required_features,
        required_limits, experimental_features,
        memory_hints: Default::default(), trace: Default::default(),
    }).await.map_err(|e| format!("GPU device: {e}"))?;
    if reject_software && health::is_software_device(&device) {
        let summary = health::summary(&device);
        device.destroy();
        return Err(format!("software/fallback WebGPU adapter rejected ({summary})"));
    }
    let max_dim = device.limits().max_texture_dimension_2d.max(1);
    let probe_size = target.resolve_size(canvas, max_dim);
    let profile = match health::probe_webgpu_canvas(
        &device,
        canvas,
        probe_size,
        target.srgb_blend,
        target.transparent,
    )
    .await
    {
        Ok(profile) => profile,
        Err(why) => {
            let summary = health::summary(&device);
            device.destroy();
            return Err(format!(
                "WebGPU canvas swapchain probe failed at {}x{} ({summary}): {why}",
                probe_size.0, probe_size.1
            ));
        }
    };
    let surface = match instance.create_surface(rune_gpu::SurfaceTarget::Canvas(canvas.clone())) {
        Ok(surface) => surface,
        Err(e) => {
            device.destroy();
            return Err(e.to_string());
        }
    };
    let gpu = Gpu::from_device(instance, adapter, device, queue);
    gpu.set_web_canvas_profile(profile);
    Ok((gpu, surface))
}

/// Deprecated WebGL2 fallback entrypoint (retired alongside `wgpu-hal/gles`; browser GPU rendering
/// now requires WebGPU, falling back cleanly to 2D Canvas `CpuPainter` when unavailable).
#[cfg(feature = "webgl")]
pub(super) async fn try_webgl2(
    _canvas: &web_sys::HtmlCanvasElement,
    _features: rune_gpu::Features,
    _quitting: &std::sync::atomic::AtomicBool,
    _reject_software: bool,
) -> Result<(Gpu, rune_gpu::Surface<'static>), String> {
    Err("WebGL2 backend was retired; WebGPU is required".into())
}

/// Acquires a browser GPU backend in priority order behind a `wasm32`-only `!Send`
/// `Pin<Box<dyn Future>>` so callers share one state machine.
#[inline(never)]
pub(super) fn gpu<'a>(
    canvas: web_sys::HtmlCanvasElement,
    features: rune_gpu::Features,
    quitting: &'a std::sync::atomic::AtomicBool,
    reject_software: bool,
    target: super::surface::ProbeTarget,
) -> Pin<Box<dyn Future<Output = Result<(Gpu, rune_gpu::Surface<'static>), String>> + 'a>> {
    Box::pin(gpu_inner(canvas, features, quitting, reject_software, target))
}

#[inline(never)]
async fn gpu_inner(
    canvas: web_sys::HtmlCanvasElement,
    features: rune_gpu::Features,
    quitting: &std::sync::atomic::AtomicBool,
    reject_software: bool,
    target: super::surface::ProbeTarget,
) -> Result<(Gpu, rune_gpu::Surface<'static>), String> {
    #[cfg(not(feature = "webgl"))]
    let _ = quitting;
    let mut webgpu_err = None;
    for &backend in super::web_math::backend_order(health::has_navigator_gpu(), cfg!(feature = "webgl")) {
        match backend {
            super::web_math::WebBackend::WebGpu => match try_webgpu(&canvas, features, reject_software, target).await {
                Ok(pair) => return Ok(pair),
                Err(err) => webgpu_err = Some(err),
            },
            super::web_math::WebBackend::WebGl2 => {
                #[cfg(feature = "webgl")]
                {
                    if webgpu_err.is_some() {
                        super::yield_turn().await;
                        if quitting.load(std::sync::atomic::Ordering::Acquire) {
                            return Err("app quit".into());
                        }
                    }
                    match try_webgl2(&canvas, features, quitting, reject_software).await {
                        Ok(pair) => return Ok(pair),
                        Err(gl_err) => {
                            let webgpu = webgpu_err.as_deref().unwrap_or("navigator.gpu unavailable");
                            return Err(format!("WebGPU ({webgpu}) and WebGL2 ({gl_err}) unavailable"));
                        }
                    }
                }
            }
        }
    }
    let why = webgpu_err.unwrap_or_else(|| "navigator.gpu unavailable".into());
    Err(format!("WebGPU adapter unavailable (HTTPS and WebGPU are required): {why}"))
}

/// The GPU's side for a canvas of `size`: the surface configured, the renderer made, and the
/// text system told its masks are the renderer's to fill from now on. `lost` records the reason
/// and wakes `proxy` if the device is lost.
pub(super) fn gpu_side(
    ready: ReadyGpu,
    init: GpuSideConfig,
    rt: &mut RuntimeCore,
    lost: Rc<RefCell<Option<Loss>>>,
    proxy: EventLoopProxy<Wake>,
) -> Result<GpuSide, String> {
    let ReadyGpu { gpu, surface, renderer: prebuilt } = ready;
    let GpuSideConfig { size, start_covered, transparent, policy } = init;
    let Some((config, format, effective_transparent)) = canvas_config(&gpu, &surface, size, rt.srgb_blend(), transparent) else {
        drop(prebuilt);
        gpu.device.destroy();
        return Err("WebGPU canvas has no supported configuration".into());
    };
    if transparent && !effective_transparent {
        let msg = "web canvas transparency is unavailable on this GPU adapter; using an opaque canvas";
        web_sys::console::warn_1(&format!("rune: {msg}").into());
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceTransparencyUnavailable,
            rt.window_key(),
            msg,
        );
    }
    rt.transparent = effective_transparent;
    let backend = gpu.adapter.get_info().backend;
    let is_gl = backend == rune_gpu::Backend::Gl;
    let watch_lost = lost.clone();
    let watch_proxy = proxy.clone();
    let (restore, _gpu_watch) = health::watch(&gpu.device, gpu.lost_flag(), gpu.error_gen_flag(), policy == crate::GpuLossPolicy::Terminal, move |why, is_device_loss| {
        *watch_lost.borrow_mut() = Some(if !is_device_loss {
            Loss::TerminalError(why)
        } else if is_gl {
            Loss::WebGl(why)
        } else {
            Loss::WebGpu(why)
        });
        watch_proxy.send_event(Wake::App).ok();
    });
    gpu.set_web_restore(restore);
    let mut renderer = match prebuilt {
        Some(mut renderer) => {
            if renderer.format() != format {
                renderer.try_set_format(&gpu.device, format)?;
            }
            renderer
        }
        None => Renderer::try_new(&gpu.device, format)?,
    };
    renderer.attach_gpu(&gpu);
    let check_proxy = proxy.clone();
    renderer.set_uber_check_wake(std::sync::Arc::new(move || {
        check_proxy.send_event(Wake::GpuCheck).ok();
    }));
    renderer.set_srgb_blend(!format.is_srgb());
    renderer.attach_text(&mut rt.text.atlas);
    rt.set_outline_gliding(gpu.outline_gliding());
    // Re-upload every placed glyph row, outline record, and image atlas page on a fresh renderer
    // (for example after a WebGPU device or WebGL2 context restore, where the prior renderer had
    // already cleared `atlas.dirty` and image page dirty rects).
    rt.invalidate_text_atlas();
    rt.images.invalidate();
    let start_unconfigured =
        start_covered && super::web_math::should_unconfigure_web_surface(backend);
    let initial_health = if start_unconfigured {
        super::web_math::SurfaceHealth::Unconfigured
    } else {
        super::web_math::SurfaceHealth::default()
    };
    let side = GpuSide {
        _gpu_watch,
        gpu,
        surface,
        config,
        renderer,
        backend,
        damage: crate::window::damage::Damage::default(),
        subtree_readbacks: Default::default(),
        window_key: rt.window_key().map(str::to_owned),
        configure_gen: Rc::new(Cell::new(0)),
        checked_acquire_gen: Cell::new(0),
        lost,
        health: Rc::new(RefCell::new((crate::machine::Seq::default(), initial_health))),
        retry_due: Rc::new(Cell::new(None)),
        proxy,
    };
    if !start_unconfigured {
        configure_surface(&side);
    }
    Ok(side)
}

/// The canvas's configuration for `size`, the format the renderer draws in (the canvas's, or its
/// sRGB twin directly as on WebGL2 or as a view format on WebGPU for `srgb_blend`), and whether
/// the configured surface composites transparency over the page.
pub(super) fn canvas_config(
    gpu: &Gpu,
    surface: &rune_gpu::Surface<'static>,
    size: (u32, u32),
    srgb_blend: bool,
    transparent: bool,
) -> Option<(rune_gpu::SurfaceConfiguration, rune_gpu::TextureFormat, bool)> {
    let max_dim = gpu.device.limits().max_texture_dimension_2d.max(1);
    let mut config = surface.get_default_config(&gpu.adapter, size.0.clamp(1, max_dim), size.1.clamp(1, max_dim))?;
    config.present_mode = rune_gpu::PresentMode::Fifo;
    let caps = surface.get_capabilities(&gpu.adapter);
    let backend = gpu.adapter.get_info().backend;
    let profile = gpu.web_canvas_profile();
    config.usage = super::web_math::surface_usage_with_profile(caps.usages, backend, profile);
    let preferred = super::web_math::resolve_preferred_surface_format(config.format, &caps.formats, backend, profile);
    let chosen = super::web_math::select_surface_formats(preferred, &caps.formats, backend, srgb_blend);
    config.format = chosen.surface;
    if let Some(view) = chosen.view_format {
        config.view_formats.push(view);
    }
    let alpha = super::web_math::select_surface_alpha(config.alpha_mode, &caps.alpha_modes, backend, transparent);
    config.alpha_mode = alpha.mode;
    Some((config, chosen.render, alpha.transparent))
}

/// GPU frame resources prepared before encoding and submission.
pub(super) struct PreparedGpu {
    frame: rune_gpu::SurfaceTexture,
    encoder: rune_render_core::draw::TrackedEncoder,
    size: (u32, u32),
    armed_loop: bool,
    pub(super) pose_only: bool,
    pub(super) encoded_present_frame_id: Option<crate::present::FrameId>,
    part: Option<Vec<[i32; 4]>>,
    whole_why: Option<&'static str>,
    readback: bool,
    copy: Option<Readback>,
    capture: Option<(crate::frame::capture::GpuCaptureBatch, Option<rune_gpu::Device>)>,
}

/// Resolves effective web `whole_frames` (honoring `globalThis.RUNE_WHOLE_FRAMES`) and releases
/// any resident retained-damage texture before opening a command encoder or branching on pose frames.
pub(super) fn effective_whole_frames_and_release(side: &mut GpuSide, configured: bool) -> bool {
    let force = crate::window::damage::resolve_whole_frames(
        crate::window::damage::web_whole_frames_override(),
        configured,
    );
    let has_retained = side.renderer.core.retained_damage_residency().is_some();
    if super::web_math::present::should_release_retained_for_whole_frames(force, has_retained) {
        side.renderer.core.release_damage_copy();
    }
    force
}

/// Prepares a 16-byte GPU pose-only frame without image uploads, damage diffing, or instance
/// re-upload (`StagedPoseOp::PoseOnly` was already staged on `side.renderer`).
pub(super) fn prepare_gpu_pose_frame(
    side: &mut GpuSide,
    frame: rune_gpu::SurfaceTexture,
    whole_frames: bool,
    encoded_present_frame_id: Option<crate::present::FrameId>,
) -> PreparedGpu {
    let size = (side.config.width, side.config.height);
    let _ = effective_whole_frames_and_release(side, whole_frames);
    side.damage.reset();
    let encoder = side.renderer.core.create_command_encoder(&side.gpu.device, &Default::default());
    PreparedGpu {
        frame,
        encoder,
        size,
        armed_loop: false,
        pose_only: true,
        encoded_present_frame_id,
        part: None,
        whole_why: Some("retained pose"),
        readback: false,
        copy: None,
        capture: None,
    }
}

/// Uploads dirty images, syncs effect slices, registers the renderer's frame wake, plans retained partial damage (or a
/// loop-only `Renderer::arm_loop` frame when `looped` applies), and opens the command encoder.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_gpu_frame(
    side: &mut GpuSide,
    rt: &mut RuntimeCore,
    frame: rune_gpu::SurfaceTexture,
    readback: bool,
    looped: Option<Vec<u32>>,
    compositor_draws_own: bool,
    whole_frames: bool,
    encoded_present_frame_id: Option<crate::present::FrameId>,
    stage_pose_arm: impl FnOnce(&mut GpuSide, &mut RuntimeCore, (u32, u32), bool, bool) -> bool,
) -> PreparedGpu {
    let size = (side.config.width, side.config.height);
    let images_changed = rt.images.pages.iter().any(|p| p.dirty.is_some());
    side.renderer.upload_images(&side.gpu.device, &side.gpu.queue, &mut rt.images);
    #[cfg(feature = "native-surface")]
    crate::render::runtime_hooks::prepare_gpu_surfaces(
        &mut side.renderer,
        &side.gpu.device,
        &side.gpu.queue,
        rt,
        size,
    );
    crate::frame::host_step::sync_effect_slices(&mut side.renderer, rt);
    side.renderer.set_frame_wake(rt.live_wake());
    crate::frame::host_step::watch_element_shaders(&mut side.renderer, &side.gpu, rt);
    // Register the pending instance slice and upload prefix proof BEFORE `arm_loop` so
    // `Uploads::patched_loop_stream_matches` validates the stream generation (matching native
    // `window/host/render.rs`).
    let paint = rt.paint_count();
    let is_loop = looped.is_some();
    let proof = rt.upload_prefix_proof(is_loop);
    rt.note_upload_prefix_submitted(paint, proof, rt.instances.len());
    side.renderer.next_instances_with_prefix(paint, looped.as_deref(), proof, &rt.instances);
    let copy_dst = side.config.usage.contains(rune_gpu::TextureUsages::COPY_DST);
    let swap = side.surface_generation();
    let atlas = crate::window::damage::GlyphAtlas::of(&rt.text.atlas);
    let has_surfaces = !rt.surfaces.is_empty();
    let fade_stops = rt.fade_stops();
    let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
    let force_whole_frames = effective_whole_frames_and_release(side, whole_frames);
    let pose_arming = stage_pose_arm(side, rt, size, images_changed, is_loop);
    let whole_reason = super::web_math::present::web_gpu_whole_damage_reason(
        super::web_math::present::WebGpuDamageGate {
            images_changed,
            has_surfaces,
            compositor_draws_own,
            gpu_whole_reason: side.gpu.whole_frames_reason(),
            force_whole_frames,
            supports_clear: crate::render::supports_clear(clear),
            size_cap_reason: side.renderer.core.damage_size_cap_reason(size, side.config.format),
            scroll_active: rt.web_scroll_damage_active(),
        },
    );
    let (armed_loop, part, whole_why) = if pose_arming {
        side.damage.reset();
        (false, None, Some("retained pose arm"))
    } else if let Some(why) = whole_reason {
        if compositor_draws_own {
            side.damage.reset();
        } else {
            side.damage.note_whole(size, clear, swap, atlas, fade_stops);
        }
        (false, None, Some(why))
    } else {
        let loop_ok = looped.as_deref().is_some_and(|patched| {
            side.damage
                .can_patch_loop(
                    side.renderer.last_instances(),
                    &rt.instances,
                    patched,
                    size,
                    clear,
                    swap,
                    atlas,
                    fade_stops,
                )
                .is_ok()
        });
        let armed_rects = if loop_ok {
            looped.as_deref().and_then(|patched| {
                side.renderer
                    .arm_loop(
                        &side.gpu.device,
                        &side.gpu.queue,
                        paint,
                        &rt.instances,
                        patched,
                        clear,
                        size,
                        side.config.format,
                        copy_dst,
                    )
                    .ok()
            })
        } else {
            None
        };
        if let Some(rects) = armed_rects {
            (true, Some(rects), None)
        } else {
            let skip_prefix = side
                .renderer
                .damage_skip_prefix(rt.upload_prefix_proof(is_loop), &rt.instances);
            match side.damage.plan_with_prefix(
                side.renderer.last_instances(),
                &rt.instances,
                size,
                clear,
                swap,
                atlas,
                fade_stops,
                true,
                skip_prefix,
                false,
            ) {
                crate::window::damage::Plan::All(why) => (false, None, Some(why)),
                crate::window::damage::Plan::Part { draw, present } => {
                    side.renderer.arm_damage_culled(
                        &side.gpu.device,
                        &side.gpu.queue,
                        &rt.instances,
                        &draw,
                        clear,
                        size,
                        side.config.format,
                        copy_dst,
                    );
                    (false, Some(present), None)
                }
            }
        }
    };
    let encoder = side.renderer.core.create_command_encoder(&side.gpu.device, &Default::default());
    PreparedGpu { frame, encoder, size, armed_loop, pose_only: false, encoded_present_frame_id, part, whole_why, readback, copy: None, capture: None }
}

/// Encodes the UI or custom compositor pass (plus optional hand-over drift readback copy) into
/// `prepared.encoder`. Returns `true` when a custom compositor reported it is still animating.
#[allow(clippy::too_many_arguments)]
pub(super) fn encode_gpu_frame(
    side: &mut GpuSide,
    app: &mut dyn WebApp,
    in_canvas: &mut super::windows::WebWindows,
    prepared: &mut PreparedGpu,
    frame_capture: &crate::frame::capture::CaptureClient,
    dt: f64,
    update_ms: f64,
) -> bool {
    let target = prepared.frame.texture.create_view(&rune_gpu::TextureViewDescriptor {
        format: (side.renderer.format() != side.config.format).then_some(side.renderer.format()),
        ..Default::default()
    });
    let comp_animating = if app.has_compositor() && !prepared.armed_loop && !prepared.pose_only {
        app.render_compositor(CompositorFrame {
            device: &side.gpu.device,
            queue: &side.gpu.queue,
            encoder: &mut prepared.encoder,
            target: &target,
            format: side.renderer.format(),
            size: prepared.size,
            dt,
            update_ms,
            ui: &mut side.renderer,
        })
    } else {
        let rt = app.rt_mut();
        let clear = rt.clear_color_for([prepared.size.0 as f32, prepared.size.1 as f32]);
        crate::frame::host_step::draw_ui(&mut side.renderer, &side.gpu, &mut prepared.encoder, &target, rt, prepared.size, clear);
        false
    };
    in_canvas.draw_gpu_over(side, &mut prepared.encoder, &target, prepared.size, &side.proxy);
    // A copy of the frame for counting how many of its pixels the CPU's differ in (drift).
    if prepared.readback && side.config.usage.contains(rune_gpu::TextureUsages::COPY_SRC) {
        let (width, height) = (side.config.width, side.config.height);
        let row = (width * 4).div_ceil(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT) * rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = rune_staging::OwnedBuffer::from(side.gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("rune hand-over readback"),
            size: u64::from(row) * u64::from(height),
            usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        }));
        prepared.encoder.copy_texture_to_buffer(
            prepared.frame.texture.as_image_copy(),
            rune_gpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(height) },
            },
            rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        let poll_device = super::web_math::needs_device_poll(side.backend).then(|| side.gpu.device.clone());
        prepared.copy = Some(Readback {
            buffer,
            row,
            size: (width, height),
            rgba: matches!(side.config.format, rune_gpu::TextureFormat::Rgba8Unorm | rune_gpu::TextureFormat::Rgba8UnormSrgb),
            poll_device,
        });
    }
    let captures = app.rt_mut().take_frame_captures();
    if !captures.is_empty() {
        let scale = app.rt().env.scale;
        let batch = crate::frame::capture::encode_gpu_captures(
            &side.gpu.device,
            &mut prepared.encoder,
            &prepared.frame.texture,
            side.config.usage.contains(rune_gpu::TextureUsages::COPY_SRC),
            side.renderer.format(),
            side.renderer.srgb_blend(),
            prepared.size,
            scale,
            captures,
            &mut |id, res| frame_capture.send(id, res),
        );
        if let Some(batch) = batch {
            let poll_device = super::web_math::needs_device_poll(side.backend).then(|| side.gpu.device.clone());
            prepared.capture = Some((batch, poll_device));
        }
    }
    // Every frame: one drawn whole leaves the kept frame behind.
    let (present_rect, whole_why) = if prepared.pose_only {
        (None, prepared.whole_why)
    } else {
        match (side.renderer.damage_drawn(), prepared.part.take()) {
            (Ok(crate::render::KeptDraw::Partial), part) => (part, prepared.whole_why),
            (Ok(crate::render::KeptDraw::PartialWholePresent), Some(_)) => {
                (None, Some("whole present"))
            }
            (Ok(crate::render::KeptDraw::Whole), Some(_)) => (None, Some("kept behind")),
            (Err(why), Some(_)) => (None, Some(why)),
            (
                Ok(crate::render::KeptDraw::PartialWholePresent | crate::render::KeptDraw::Whole)
                | Err(_),
                None,
            ) => (None, prepared.whole_why),
        }
    };
    app.rt_mut().record_gpu_present_damage(present_rect.as_deref(), whole_why);
    comp_animating
}

/// Submits the encoded GPU commands, runs `before_present` (e.g. `pre_present_notify`), and
/// presents the canvas texture.
pub(super) struct SubmittedGpu {
    pub(super) present_ok: bool,
    pub(super) pose_only: bool,
    pub(super) encoded_present_frame_id: Option<crate::present::FrameId>,
    pub(super) copy: Option<Readback>,
}

pub(super) fn submit_gpu_frame(
    side: &mut GpuSide,
    in_canvas: &super::windows::WebWindows,
    prepared: PreparedGpu,
    frame_capture: &crate::frame::capture::CaptureClient,
    before_present: impl FnOnce(),
) -> SubmittedGpu {
    let PreparedGpu {
        frame,
        mut encoder,
        pose_only,
        encoded_present_frame_id,
        copy,
        capture,
        ..
    } = prepared;
    if side.gpu.is_lost() {
        if let Some((batch, _)) = capture {
            for item in batch.items { frame_capture.send(item.id, Err(crate::CaptureError::DeviceLost)); }
        }
        drop((encoder, frame));
        return SubmittedGpu { present_ok: false, pose_only, encoded_present_frame_id, copy: None };
    }
    in_canvas.before_submit(encoder.encoder_mut());
    side.renderer.core.submit_tracked(&side.gpu.queue, encoder);
    if side.gpu.is_lost() {
        if let Some((batch, _)) = capture {
            for item in batch.items { frame_capture.send(item.id, Err(crate::CaptureError::DeviceLost)); }
        }
        drop(frame);
        return SubmittedGpu { present_ok: false, pose_only, encoded_present_frame_id, copy: None };
    }
    before_present();
    side.gpu.queue.present(frame);
    on_presented(side);
    if let Some((batch, poll_device)) = capture {
        finish_capture(batch, poll_device, frame_capture.sink());
    }
    SubmittedGpu { present_ok: !side.gpu.is_lost(), pose_only, encoded_present_frame_id, copy }
}

fn finish_capture(
    batch: crate::frame::capture::GpuCaptureBatch,
    poll_device: Option<rune_gpu::Device>,
    sink: crate::frame::capture::ReplySink,
) {
    let done = Rc::new(Cell::new(false));
    let batch = Rc::new(batch);
    let state = PageOnly((Rc::clone(&batch), done.clone(), sink));
    batch.readback.buffer().slice(..).map_async(rune_gpu::MapMode::Read, move |result| {
        let PageOnly((batch, mark_done, sink)) = &state;
        mark_done.set(true);
        if result.is_err() {
            for item in &batch.items {
                sink.send(item.id, Err(crate::CaptureError::Failed("buffer map failed".into())));
            }
            return;
        }
        let results = match batch.readback.buffer().slice(..).get_mapped_range() {
            Ok(view) => batch.decode_mapped(&view),
            Err(e) => {
                let err = crate::CaptureError::Failed(e.to_string());
                batch.items.iter().map(|item| (item.id, Err(err.clone()))).collect()
            }
        };
        batch.readback.buffer().unmap();
        for (id, res) in results {
            sink.send(id, res);
        }
    });
    if let Some(device) = poll_device {
        poll_until_done(device, &done, FINISH_LIMIT, None);
    }
}

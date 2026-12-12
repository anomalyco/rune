//! WebGPU and WebGL2 backend setup, canvas surface configuration, and GPU frame submission.

use std::{cell::{Cell, RefCell}, rc::Rc};
use winit::event_loop::EventLoopProxy;
use crate::{render::{Gpu, Renderer}, runtime::RuntimeCore, time::Instant};
pub(super) use super::draw::{CpuFallbackOutcome, Draw};
pub(super) use super::readback::{DoneBarrier, FINISH_LIMIT, Readback, drift_wanted, when_done};
use super::{Wake, app::{CompositorFrame, WebApp}, health, readback::{PageOnly, poll_until_done}};

/// An acquired web GPU device and canvas surface, plus an optional prebuilt renderer (a Pass-2
/// async-warmed WebGPU renderer from `pipelines::warm` or a verified deferred-link WebGL2 one).
pub(super) struct ReadyGpu {
    pub(super) gpu: Gpu,
    pub(super) surface: wgpu::Surface<'static>,
    pub(super) renderer: Option<Renderer>,
}

/// The GPU's side of the page: its device, the canvas's surface and Rune's renderer.
pub(super) struct GpuSide {
    pub(super) gpu: Gpu,
    pub(super) surface: wgpu::Surface<'static>,
    pub(super) config: wgpu::SurfaceConfiguration,
    pub(super) renderer: Renderer,
    pub(super) backend: wgpu::Backend,
    pub(super) damage: crate::window::damage::Damage,
    pub(super) subtree_readbacks: crate::render::subtree_readback::SubtreeReadbackQueue,
    window_key: Option<String>,
    configure_gen: Rc<Cell<u64>>,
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

/// A GPU device or WebGL2 context loss (or terminal uncaptured error) waiting for
/// `Browser::lost_device` or `IslandManager::drain_lost_devices` to handle.
pub(super) enum Loss {
    WebGpu(String),
    WebGl(String),
    /// Terminal uncaptured GPU error already emitted as `DiagnosticCode::GpuUncapturedError`.
    TerminalError(String),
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
            Loss::WebGpu(why) | Loss::WebGl(why) | Loss::TerminalError(why) => why,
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
pub(super) async fn try_webgpu(
    canvas: &web_sys::HtmlCanvasElement,
    features: wgpu::Features,
    reject_software: bool,
) -> Result<(Gpu, wgpu::Surface<'static>), String> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::BROWSER_WEBGPU;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = instance.request_adapter(&super::web_math::adapter_options(None))
        .await.map_err(|e| e.to_string())?;
    super::web_math::gpu_recovery::check_adapter(&adapter.get_info(), reject_software)?;
    let (required_features, experimental_features) = crate::gpu::experimental::resolve(adapter.features(), features | wgpu::Features::TEXTURE_COMPRESSION_BC | wgpu::Features::TEXTURE_COMPRESSION_ASTC);
    let required_limits = Gpu::webgpu_required_limits_for(&adapter.limits(), required_features);
    let (device, queue) = adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rune web"), required_features,
        required_limits, experimental_features,
        memory_hints: Default::default(), trace: Default::default(),
    }).await.map_err(|e| format!("GPU device: {e}"))?;
    if reject_software && health::is_software_device(&device) {
        let summary = health::summary(&device);
        device.destroy();
        return Err(format!("software/fallback WebGPU adapter rejected ({summary})"));
    }
    let surface = match instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone())) {
        Ok(surface) => surface,
        Err(e) => {
            device.destroy();
            return Err(e.to_string());
        }
    };
    Ok((Gpu::from_device(instance, adapter, device, queue), surface))
}

/// Creates a WebGL2 surface and device on `canvas`. Unlike WebGPU, `wgpu-hal`'s WebGL2 backend
/// discovers its adapter from the surface's `WebGL2RenderingContext`, so the surface comes first.
/// Yields a browser macrotask between synchronous stages (`create_surface`, `request_adapter`,
/// `request_device`) so the browser can paint and handle input between them.
#[cfg(feature = "webgl")]
pub(super) async fn try_webgl2(
    canvas: &web_sys::HtmlCanvasElement,
    features: wgpu::Features,
    quitting: &std::sync::atomic::AtomicBool,
    reject_software: bool,
) -> Result<(Gpu, wgpu::Surface<'static>), String> {
    use std::sync::atomic::Ordering;
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::GL;
    let instance = wgpu::Instance::new(descriptor);
    let surface = instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone())).map_err(|e| e.to_string())?;
    super::yield_turn().await;
    if quitting.load(Ordering::Acquire) { return Err("app quit".into()); }
    let adapter = instance.request_adapter(&super::web_math::adapter_options(Some(&surface)))
        .await.map_err(|e| e.to_string())?;
    super::web_math::gpu_recovery::check_adapter(&adapter.get_info(), reject_software)?;
    super::yield_turn().await;
    if quitting.load(Ordering::Acquire) { return Err("app quit".into()); }
    let (required_features, experimental_features) = crate::gpu::experimental::resolve(adapter.features(), features | wgpu::Features::TEXTURE_COMPRESSION_BC | wgpu::Features::TEXTURE_COMPRESSION_ASTC);
    let required_limits = Gpu::webgl2_required_limits_for(&adapter.limits(), required_features);
    let (device, queue) = adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rune web"), required_features,
        required_limits, experimental_features,
        memory_hints: Default::default(), trace: Default::default(),
    }).await.map_err(|e| format!("GPU device: {e}"))?;
    if quitting.load(Ordering::Acquire) {
        device.destroy();
        return Err("app quit".into());
    }
    Ok((Gpu::from_device(instance, adapter, device, queue), surface))
}

pub(super) async fn gpu(
    canvas: web_sys::HtmlCanvasElement,
    features: wgpu::Features,
    quitting: &std::sync::atomic::AtomicBool,
    reject_software: bool,
) -> Result<(Gpu, wgpu::Surface<'static>), String> {
    #[cfg(not(feature = "webgl"))]
    let _ = quitting;
    let mut webgpu_err = None;
    for &backend in super::web_math::backend_order(health::has_navigator_gpu(), cfg!(feature = "webgl")) {
        match backend {
            super::web_math::WebBackend::WebGpu => match try_webgpu(&canvas, features, reject_software).await {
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
#[allow(clippy::too_many_arguments)]
pub(super) fn gpu_side(
    ready: ReadyGpu,
    size: (u32, u32),
    rt: &mut RuntimeCore,
    transparent: bool,
    whole_frames: bool,
    policy: crate::GpuLossPolicy,
    lost: Rc<RefCell<Option<Loss>>>,
    proxy: EventLoopProxy<Wake>,
) -> Result<GpuSide, String> {
    let ReadyGpu { gpu, surface, renderer: prebuilt } = ready;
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
    let is_gl = backend == wgpu::Backend::Gl;
    let watch_proxy = proxy.clone();
    let restore = health::watch(&gpu.device, gpu.lost_flag(), policy == crate::GpuLossPolicy::Terminal, move |why, is_device_loss| {
        *lost.borrow_mut() = Some(if !is_device_loss {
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
    // Re-upload every placed glyph row and outline record on a fresh renderer (for example after
    // a WebGL2 context restore, where a previous renderer had already cleared `atlas.dirty`).
    rt.invalidate_text_atlas();
    let side = GpuSide {
        gpu,
        surface,
        config,
        renderer,
        backend,
        damage: crate::window::damage::Damage::with_whole_frames(whole_frames),
        subtree_readbacks: Default::default(),
        window_key: rt.window_key().map(str::to_owned),
        configure_gen: Rc::new(Cell::new(0)),
        health: Rc::new(RefCell::new((crate::machine::Seq::default(), super::web_math::SurfaceHealth::default()))),
        retry_due: Rc::new(Cell::new(None)),
        proxy,
    };
    configure_surface(&side);
    Ok(side)
}

/// The canvas's configuration for `size`, the format the renderer draws in (the canvas's, or its
/// sRGB twin directly as on WebGL2 or as a view format on WebGPU for `srgb_blend`), and whether
/// the configured surface composites transparency over the page.
pub(super) fn canvas_config(
    gpu: &Gpu,
    surface: &wgpu::Surface<'static>,
    size: (u32, u32),
    srgb_blend: bool,
    transparent: bool,
) -> Option<(wgpu::SurfaceConfiguration, wgpu::TextureFormat, bool)> {
    let max_dim = gpu.device.limits().max_texture_dimension_2d.max(1);
    let mut config = surface.get_default_config(&gpu.adapter, size.0.clamp(1, max_dim), size.1.clamp(1, max_dim))?;
    config.present_mode = wgpu::PresentMode::Fifo;
    let caps = surface.get_capabilities(&gpu.adapter);
    let backend = gpu.adapter.get_info().backend;
    config.usage = super::web_math::surface_usage(caps.usages, backend);
    let chosen = super::web_math::select_surface_formats(config.format, &caps.formats, backend, srgb_blend);
    config.format = chosen.surface;
    if let Some(view) = chosen.view_format {
        config.view_formats.push(view);
    }
    let alpha = super::web_math::select_surface_alpha(config.alpha_mode, &caps.alpha_modes, backend, transparent);
    config.alpha_mode = alpha.mode;
    Some((config, chosen.render, alpha.transparent))
}

/// Reconfigures the canvas surface and rebuilds the renderer when `rt.srgb_blend()` differs from
/// the renderer's current blend mode.
pub(super) fn reblend(side: &mut GpuSide, rt: &mut RuntimeCore) {
    if side.renderer.srgb_blend() == rt.srgb_blend() { return; }
    let caps = side.surface.get_capabilities(&side.gpu.adapter);
    let backend = side.gpu.adapter.get_info().backend;
    let chosen = super::web_math::select_surface_formats(side.config.format, &caps.formats, backend, rt.srgb_blend());
    let mut reconfigure = side.config.format != chosen.surface;
    side.config.format = chosen.surface;
    if let Some(view) = chosen.view_format {
        if !side.config.view_formats.contains(&view) {
            side.config.view_formats.push(view);
            reconfigure = true;
        }
    } else if !side.config.view_formats.is_empty() {
        side.config.view_formats.clear();
        reconfigure = true;
    }
    if reconfigure {
        side.renderer.disarm_pose();
        configure_surface(side);
    }
    if side.renderer.format() != chosen.render {
        side.renderer.disarm_pose();
        crate::window::rebuild_renderer_core(&side.gpu.device, &mut side.renderer, chosen.render, rt);
    }
    side.renderer.set_srgb_blend(chosen.srgb_blend());
}

/// Configures `side.surface` through the guarded web helper and updates `side.health` with its
/// outcome (synchronously on WebGL2, asynchronously on WebGPU).
pub(super) fn configure_surface(side: &GpuSide) {
    use super::web_math::{CONFIGURE_MAX_FAILURES, SurfaceHealthEffect, SurfaceHealthEvent};
    let attempt = {
        let mut h = side.health.borrow_mut();
        let (seq, state) = &mut *h;
        let attempt = seq.next();
        state.step(seq, SurfaceHealthEvent::Begin(attempt));
        attempt
    };
    side.configure_gen.set(side.configure_gen.get().wrapping_add(1));
    let configure_gen = side.configure_gen.clone();
    let health = side.health.clone();
    let retry_due = side.retry_due.clone();
    let proxy = side.proxy.clone();
    let window_key = side.window_key.clone();
    crate::window::configure_then(&side.surface, &side.gpu, &side.config, move |res| {
        let ok = res.is_ok();
        if !ok {
            configure_gen.set(configure_gen.get().wrapping_add(1));
        }
        let effects = {
            let mut h = health.borrow_mut();
            let (seq, state) = &mut *h;
            state.step(seq, SurfaceHealthEvent::Outcome { attempt, error: res.err() })
        };
        if ok {
            rune_core::diagnostic::reset_code_for_window(
                rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                window_key.as_deref(),
            );
        }
        for effect in effects {
            match effect {
                SurfaceHealthEffect::ReportFirst(err) => {
                    let msg = format!("web canvas surface refused configuration: {err}");
                    web_sys::console::error_1(&format!("rune: {msg}").into());
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                        rune_core::diagnostic::DiagnosticSeverity::Error,
                        rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                        window_key.as_deref(),
                        &msg,
                    );
                }
                SurfaceHealthEffect::ReportGaveUp(err) => {
                    let msg = format!("web canvas surface gave up after {CONFIGURE_MAX_FAILURES} failures, waiting for resize: {err}");
                    web_sys::console::error_1(&format!("rune: {msg}").into());
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                        rune_core::diagnostic::DiagnosticSeverity::Error,
                        rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                        window_key.as_deref(),
                        &msg,
                    );
                }
                SurfaceHealthEffect::ScheduleRetry { attempt, delay } => {
                    let retry_due = retry_due.clone();
                    let proxy = proxy.clone();
                    super::after(delay, move || {
                        retry_due.set(Some(attempt));
                        proxy.send_event(Wake::App).ok();
                    });
                }
                SurfaceHealthEffect::Configure => {}
            }
        }
    });
}

/// Runs a due configure retry if the surface is not suspended. Returns `true` when it
/// reconfigured the surface (which clears the canvas and invalidates the last presented frame).
pub(super) fn drain_configure_retry(side: &GpuSide, suspended: bool) -> bool {
    let mut due = side.retry_due.take();
    let should_configure = {
        let mut h = side.health.borrow_mut();
        let (seq, state) = &mut *h;
        state.drain_retry(seq, &mut due, suspended)
    };
    side.retry_due.set(due);
    if should_configure {
        configure_surface(side);
    }
    should_configure
}

pub(super) fn can_draw(side: &GpuSide) -> bool {
    side.health.borrow().1.can_draw()
}

pub(super) fn on_presented(side: &GpuSide) {
    let mut h = side.health.borrow_mut();
    let (seq, state) = &mut *h;
    state.step(seq, super::web_math::SurfaceHealthEvent::Presented);
}

/// Wakes a surface that was retrying or had given up so a resize can reconfigure it.
pub(super) fn on_resized(side: &GpuSide) -> bool {
    let was_blocked = !can_draw(side);
    let mut h = side.health.borrow_mut();
    let (seq, state) = &mut *h;
    state.step(seq, super::web_math::SurfaceHealthEvent::Resized);
    was_blocked
}

/// Acquires the next canvas texture, reconfiguring and retrying once on `Outdated`/`Lost`.
pub(super) fn acquire_texture(side: &mut GpuSide) -> Result<wgpu::SurfaceTexture, crate::window::Missed> {
    if !can_draw(side) || side.config.width == 0 || side.config.height == 0 {
        return Err(crate::window::Missed::Occluded);
    }
    use super::web_math::{WebAcquireAction, WebAcquireStatus, web_acquire_action};
    let mut retries = 1u8;
    loop {
        let (frame, status) = match side.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                (Some(frame), WebAcquireStatus::Ready)
            }
            wgpu::CurrentSurfaceTexture::Timeout => (None, WebAcquireStatus::Timeout),
            wgpu::CurrentSurfaceTexture::Occluded => (None, WebAcquireStatus::Occluded),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                (None, WebAcquireStatus::OutdatedOrLost)
            }
            wgpu::CurrentSurfaceTexture::Validation => (None, WebAcquireStatus::Validation),
        };
        match web_acquire_action(status, retries) {
            WebAcquireAction::UseTexture => return Ok(frame.expect("ready acquisition carries texture")),
            WebAcquireAction::ReconfigureAndRetry => {
                configure_surface(side);
                if !can_draw(side) {
                    return Err(crate::window::Missed::Occluded);
                }
                retries -= 1;
            }
            WebAcquireAction::Miss(missed) => return Err(missed),
        }
    }
}

/// GPU frame resources prepared before encoding and submission.
pub(super) struct PreparedGpu {
    frame: wgpu::SurfaceTexture,
    encoder: wgpu::CommandEncoder,
    size: (u32, u32),
    armed_cycle: bool,
    pub(super) pose_only: bool,
    pub(super) encoded_present_frame_id: Option<crate::present::FrameId>,
    part: Option<Vec<[i32; 4]>>,
    whole_why: Option<&'static str>,
    readback: bool,
    copy: Option<Readback>,
    capture: Option<(crate::frame::capture::GpuCaptureBatch, Option<wgpu::Device>)>,
}

/// Prepares a 16-byte GPU pose-only frame without image uploads, damage diffing, or instance
/// re-upload (`StagedPoseOp::PoseOnly` was already staged on `side.renderer`).
pub(super) fn prepare_gpu_pose_frame(
    side: &mut GpuSide,
    frame: wgpu::SurfaceTexture,
    encoded_present_frame_id: Option<crate::present::FrameId>,
) -> PreparedGpu {
    let size = (side.config.width, side.config.height);
    side.damage.reset();
    let encoder = side.gpu.device.create_command_encoder(&Default::default());
    PreparedGpu {
        frame,
        encoder,
        size,
        armed_cycle: false,
        pose_only: true,
        encoded_present_frame_id,
        part: None,
        whole_why: Some("retained pose"),
        readback: false,
        copy: None,
        capture: None,
    }
}

/// Uploads dirty images, registers the renderer's frame wake, plans retained partial damage (or a
/// cycle-only frame when `tick` applies), and opens the command encoder.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_gpu_frame(
    side: &mut GpuSide,
    rt: &mut RuntimeCore,
    frame: wgpu::SurfaceTexture,
    readback: bool,
    tick: bool,
    compositor_draws_own: bool,
    encoded_present_frame_id: Option<crate::present::FrameId>,
    stage_pose_arm: impl FnOnce(&mut GpuSide, &mut RuntimeCore, (u32, u32), bool, bool) -> bool,
) -> PreparedGpu {
    let size = (side.config.width, side.config.height);
    let images_changed = rt.images.pages.iter().any(|p| p.dirty.is_some());
    side.renderer.upload_images(&side.gpu.device, &side.gpu.queue, &mut rt.images);
    #[cfg(feature = "web-video")]
    side.renderer.prepare_surfaces(&side.gpu.device, &side.gpu.queue, &rt.surfaces, size);
    side.renderer.set_frame_wake(rt.live_wake());
    crate::frame::host_step::watch_element_shaders(&mut side.renderer, &side.gpu, rt);
    // A loop-only step (`runtime/paint/cycle.rs`) writes only the dots it changed; any other frame
    // diffs against the previous instance list (`Damage::plan`) and redraws only changed regions
    // into the renderer's retained texture, then copies or blits it to the canvas.
    let (paint, slots) = rt.cycle_paint();
    let copy_dst = side.config.usage.contains(wgpu::TextureUsages::COPY_DST);
    let swap = side.surface_generation();
    let atlas = crate::window::damage::GlyphAtlas::of(&rt.text.atlas);
    let in_place = !images_changed && !compositor_draws_own;
    #[cfg(feature = "web-video")]
    let in_place = in_place && rt.surfaces.is_empty();
    let fade_stops = rt.fade_stops();
    let pose_arming = stage_pose_arm(side, rt, size, images_changed, tick);
    let (armed_cycle, part, whole_why) = if pose_arming {
        side.damage.reset();
        (false, None, Some("retained pose arm"))
    } else {
        // A spliced versioned shape keeps its indices, so it goes through `Damage::plan`, which diffs
        // the full list and unions old and new bounds; the CPU still skips view, commit, layout, paint.
        let cycle_ok = tick
            && in_place
            && !rt.cycle_shape_spliced()
            && side.renderer.core.held_instances(paint, rt.instances.len()).is_some()
            && side.damage.can_patch_loop(side.renderer.last_instances(), &rt.instances, &slots, size, rt.clear_color_for([size.0 as f32, size.1 as f32]), swap, atlas, fade_stops).is_ok();
        let armed_cycle = cycle_ok
            && side.renderer.arm_cycle(
                &side.gpu.device,
                &side.gpu.queue,
                paint,
                &rt.instances,
                &slots,
                rt.clear_color_for([size.0 as f32, size.1 as f32]),
                size,
                side.config.format,
                copy_dst,
            ).is_ok();
        let (part, whole_why) = if armed_cycle {
            let rects = slots.iter().filter_map(|&slot| {
                let [x, y, w, h] = rt.instances.get(slot as usize)?.rect;
                (w > 0.0 && h > 0.0).then(|| [
                    x.floor().max(0.0) as i32,
                    y.floor().max(0.0) as i32,
                    (x + w).ceil().min(size.0 as f32) as i32,
                    (y + h).ceil().min(size.1 as f32) as i32,
                ])
            }).collect();
            (Some(rects), None)
        } else {
            let skip_prefix = side.renderer.damage_skip_prefix(rt.upload_prefix_proof(false), &rt.instances);
            match side.damage.plan_with_prefix(side.renderer.last_instances(), &rt.instances, size, rt.clear_color_for([size.0 as f32, size.1 as f32]), swap, atlas, fade_stops, in_place, skip_prefix, false) {
                crate::window::damage::Plan::All(why) => {
                    let reason = if images_changed {
                        "image"
                    } else if compositor_draws_own {
                        "compositor"
                    } else {
                        why
                    };
                    (None, Some(reason))
                }
                crate::window::damage::Plan::Part { draw, present } => {
                    side.renderer.arm_damage_culled(
                        &side.gpu.device,
                        &side.gpu.queue,
                        &rt.instances,
                        &draw,
                        rt.clear_color_for([size.0 as f32, size.1 as f32]),
                        size,
                        side.config.format,
                        copy_dst,
                    );
                    (Some(present), None)
                }
            }
        };
        (armed_cycle, part, whole_why)
    };
    side.renderer.next_instances_with_prefix(paint, armed_cycle.then_some(slots), rt.upload_prefix_proof(armed_cycle), &rt.instances);
    let encoder = side.gpu.device.create_command_encoder(&Default::default());
    PreparedGpu { frame, encoder, size, armed_cycle, pose_only: false, encoded_present_frame_id, part, whole_why, readback, copy: None, capture: None }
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
    let target = prepared.frame.texture.create_view(&wgpu::TextureViewDescriptor {
        format: (side.renderer.format() != side.config.format).then_some(side.renderer.format()),
        ..Default::default()
    });
    let comp_animating = if app.has_compositor() && !prepared.armed_cycle && !prepared.pose_only {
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
    if prepared.readback && side.config.usage.contains(wgpu::TextureUsages::COPY_SRC) {
        let (width, height) = (side.config.width, side.config.height);
        let row = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = side.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rune hand-over readback"),
            size: u64::from(row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        prepared.encoder.copy_texture_to_buffer(
            prepared.frame.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(height) },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        let poll_device = super::web_math::needs_device_poll(side.backend).then(|| side.gpu.device.clone());
        prepared.copy = Some(Readback {
            buffer,
            row,
            size: (width, height),
            rgba: matches!(side.config.format, wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb),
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
            side.config.usage.contains(wgpu::TextureUsages::COPY_SRC),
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
            (Ok(crate::render::KeptDraw::Whole), Some(_)) => (None, Some("kept behind")),
            (Err(why), Some(_)) => (None, Some(why)),
            (Ok(crate::render::KeptDraw::Whole) | Err(_), None) => (None, prepared.whole_why),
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
    prepared: PreparedGpu,
    frame_capture: &crate::frame::capture::CaptureClient,
    before_present: impl FnOnce(),
) -> SubmittedGpu {
    let PreparedGpu {
        frame,
        encoder,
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
    side.renderer.submit(&side.gpu.queue, encoder);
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
    poll_device: Option<wgpu::Device>,
    sink: crate::frame::capture::ReplySink,
) {
    let done = Rc::new(Cell::new(false));
    let batch = Rc::new(batch);
    let state = PageOnly((Rc::clone(&batch), done.clone(), sink));
    batch.readback.buffer().slice(..).map_async(wgpu::MapMode::Read, move |result| {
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
        poll_until_done(device, &done, Instant::now() + FINISH_LIMIT);
    }
}

/// Attaches an externally supplied [`Gpu`] (`App::with_gpu`) to `canvas`, verifying the device is
/// live and its adapter can present to the canvas surface.
pub(super) fn adopt_canvas_gpu(gpu: Gpu, canvas: &web_sys::HtmlCanvasElement) -> Result<ReadyGpu, String> {
    if gpu.is_lost() {
        return Err("the provided GPU device was lost before the canvas opened".into());
    }
    let surface = gpu.instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
        .map_err(|e| format!("the provided GPU instance could not create a canvas surface: {e}"))?;
    if !gpu.adapter.is_surface_supported(&surface) {
        let info = gpu.adapter.get_info();
        return Err(format!("the provided GPU adapter ({}, {:?}) cannot present to this canvas surface", info.name, info.backend));
    }
    Ok(ReadyGpu { gpu, surface, renderer: None })
}

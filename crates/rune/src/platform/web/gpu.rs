//! WebGPU and WebGL2 backend setup, canvas surface configuration, GPU frame submission, and
//! hand-over pixel readback.

use std::{cell::{Cell, RefCell}, rc::Rc, time::Duration};
use wasm_bindgen::JsCast;
use winit::event_loop::EventLoopProxy;
use crate::{render::{Gpu, Renderer}, runtime::RuntimeCore, time::Instant};
pub(super) use super::draw::{CpuFallbackOutcome, Draw};
use super::{Wake, app::{CompositorFrame, WebApp}, health};

/// An acquired web GPU device and canvas surface, plus an optional prebuilt renderer whose
/// deferred WebGL2 shader links have already completed and passed verification.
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

/// A GPU device or WebGL2 context loss waiting for `Browser::lost_device` to handle.
pub(super) enum Loss {
    WebGpu(String),
    WebGl(String),
}

impl Loss {
    pub(super) fn is_webgl(&self) -> bool {
        matches!(self, Loss::WebGl(_))
    }

    pub(super) fn reason(&self) -> &str {
        match self {
            Loss::WebGpu(why) | Loss::WebGl(why) => why,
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
    let required_limits = Gpu::webgpu_required_limits(&adapter.limits());
    let (device, queue) = adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rune web"), required_features: adapter.features() & features,
        required_limits, experimental_features: Default::default(),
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
    let required_limits = Gpu::webgl2_required_limits(&adapter.limits());
    let (device, queue) = adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rune web"), required_features: adapter.features() & features,
        required_limits, experimental_features: Default::default(),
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
pub(super) fn gpu_side(
    ready: ReadyGpu,
    size: (u32, u32),
    rt: &mut RuntimeCore,
    transparent: bool,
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
        web_sys::console::warn_1(&"rune: web canvas transparency is unavailable on this GPU adapter; using an opaque canvas".into());
    }
    rt.transparent = effective_transparent;
    let backend = gpu.adapter.get_info().backend;
    let is_gl = backend == wgpu::Backend::Gl;
    let watch_proxy = proxy.clone();
    let restore = health::watch(&gpu.device, gpu.lost_flag(), policy == crate::GpuLossPolicy::Terminal, move |why| {
        *lost.borrow_mut() = Some(if is_gl { Loss::WebGl(why) } else { Loss::WebGpu(why) });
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
    // Re-upload every placed glyph row and outline record on a fresh renderer (for example after
    // a WebGL2 context restore, where a previous renderer had already cleared `atlas.dirty`).
    rt.text.atlas.invalidate();
    let side = GpuSide {
        gpu,
        surface,
        config,
        renderer,
        backend,
        damage: crate::window::damage::Damage::default(),
        subtree_readbacks: Default::default(),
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
        configure_surface(side);
    }
    if side.renderer.format() != chosen.render {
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
    crate::window::configure_then(&side.surface, &side.gpu, &side.config, move |res| {
        if res.is_err() {
            configure_gen.set(configure_gen.get().wrapping_add(1));
        }
        let effects = {
            let mut h = health.borrow_mut();
            let (seq, state) = &mut *h;
            state.step(seq, SurfaceHealthEvent::Outcome { attempt, error: res.err() })
        };
        for effect in effects {
            match effect {
                SurfaceHealthEffect::ReportFirst(err) => {
                    web_sys::console::error_1(&format!("rune: web canvas surface refused configuration: {err}").into());
                }
                SurfaceHealthEffect::ReportGaveUp(err) => {
                    web_sys::console::error_1(&format!(
                        "rune: web canvas surface gave up after {CONFIGURE_MAX_FAILURES} failures, waiting for resize: {err}"
                    ).into());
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
    readback: bool,
    copy: Option<Readback>,
    capture: Option<(crate::frame::capture::GpuCaptureBatch, Option<wgpu::Device>)>,
}

/// Uploads dirty images, registers the renderer's frame wake, plans retained partial damage (or a
/// cycle-only frame when `tick` applies), and opens the command encoder.
pub(super) fn prepare_gpu_frame(
    side: &mut GpuSide,
    rt: &mut RuntimeCore,
    frame: wgpu::SurfaceTexture,
    readback: bool,
    tick: bool,
    compositor_draws_own: bool,
) -> PreparedGpu {
    let size = (side.config.width, side.config.height);
    let images_changed = rt.images.pages.iter().any(|p| p.dirty.is_some());
    side.renderer.upload_images(&side.gpu.device, &side.gpu.queue, &mut rt.images);
    #[cfg(feature = "web-video")]
    side.renderer.prepare_surfaces(&side.gpu.device, &side.gpu.queue, &rt.surfaces, size);
    side.renderer.set_frame_wake(rt.live_wake());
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
    let cycle_ok = tick
        && in_place
        && side.damage.can_patch_loop(&rt.instances, &slots, size, rt.clear_color(), swap, atlas).is_ok();
    let armed_cycle = cycle_ok
        && side.renderer.arm_cycle(
            &side.gpu.device,
            &side.gpu.queue,
            paint,
            &rt.instances,
            &slots,
            rt.clear_color(),
            size,
            side.config.format,
            copy_dst,
        ).is_ok();
    if armed_cycle {
        side.damage.patched(&rt.instances, &slots);
    } else if let crate::window::damage::Plan::Part { draw, .. } = side.damage.plan(
        &rt.instances,
        size,
        rt.clear_color(),
        swap,
        atlas,
        in_place,
    ) {
        side.renderer.arm_damage(
            &side.gpu.device,
            &side.gpu.queue,
            &draw,
            rt.clear_color(),
            size,
            side.config.format,
            copy_dst,
        );
    }
    side.renderer.next_instances(paint, armed_cycle.then_some(slots));
    let encoder = side.gpu.device.create_command_encoder(&Default::default());
    PreparedGpu { frame, encoder, size, armed_cycle, readback, copy: None, capture: None }
}

/// Encodes the UI or custom compositor pass (plus optional hand-over drift readback copy) into
/// `prepared.encoder`. Returns `true` when a custom compositor reported it is still animating.
pub(super) fn encode_gpu_frame(
    side: &mut GpuSide,
    app: &mut dyn WebApp,
    prepared: &mut PreparedGpu,
    frame_capture: &crate::frame::capture::CaptureClient,
    dt: f64,
    update_ms: f64,
) -> bool {
    let target = prepared.frame.texture.create_view(&wgpu::TextureViewDescriptor {
        format: (side.renderer.format() != side.config.format).then_some(side.renderer.format()),
        ..Default::default()
    });
    let comp_animating = if app.has_compositor() && !prepared.armed_cycle {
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
        let clear = rt.clear_color();
        crate::frame::host_step::draw_ui(&mut side.renderer, &side.gpu, &mut prepared.encoder, &target, rt, prepared.size, clear);
        false
    };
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
    side.renderer.damage_drawn().ok();
    comp_animating
}

/// Submits the encoded GPU commands, runs `before_present` (e.g. `pre_present_notify`), and
/// presents the canvas texture.
pub(super) fn submit_gpu_frame(
    side: &mut GpuSide,
    prepared: PreparedGpu,
    frame_capture: &crate::frame::capture::CaptureClient,
    before_present: impl FnOnce(),
) -> Option<Readback> {
    side.renderer.submit(&side.gpu.queue, prepared.encoder);
    before_present();
    side.gpu.queue.present(prepared.frame);
    on_presented(side);
    if let Some((batch, poll_device)) = prepared.capture {
        finish_capture(batch, poll_device, frame_capture.sink());
    }
    prepared.copy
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

/// The GPU's hand-over frame, copied where the CPU can read it.
pub(super) struct Readback {
    buffer: wgpu::Buffer,
    row: u32,
    size: (u32, u32),
    /// The canvas's format is RGBA (the CPU paints BGRA).
    rgba: bool,
    /// Present only on backends whose `map_async` needs explicit `Device::poll` (WebGL2).
    poll_device: Option<wgpu::Device>,
}

impl Readback {
    /// Counts the pixels of `cpu` (BGRA, `size.0 * 4` bytes a row) this frame drew otherwise, and
    /// appends `[differing, of, max]` to `globalThis.__runeDrift` once the copy is mapped.
    pub(super) fn count(self, cpu: Vec<u8>) {
        let Readback { buffer, row, size: (w, h), rgba, poll_device } = self;
        let buffer = Rc::new(buffer);
        let done = Rc::new(Cell::new(false));
        let state = PageOnly((buffer.clone(), done.clone()));
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            let PageOnly((mapped, mark_done)) = &state;
            mark_done.set(true);
            if result.is_err() { return; }
            let (mut differing, mut max) = (0u32, 0u8);
            let mut bbox = [u32::MAX, u32::MAX, 0u32, 0u32];
            let mut worst = [0u32; 8];
            {
                let Ok(gpu) = mapped.slice(..).get_mapped_range() else { return };
                for y in 0..h as usize {
                    let g = &gpu[y * row as usize..y * row as usize + w as usize * 4];
                    let c = &cpu[y * w as usize * 4..(y + 1) * w as usize * 4];
                    for (x, (p, q)) in c.chunks_exact(4).zip(g.chunks_exact(4)).enumerate() {
                        let q = if rgba { [q[2], q[1], q[0]] } else { [q[0], q[1], q[2]] };
                        let d = p[..3].iter().zip(&q).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
                        if d > 1 {
                            let (x, y) = (x as u32, y as u32);
                            bbox = [bbox[0].min(x), bbox[1].min(y), bbox[2].max(x + 1), bbox[3].max(y + 1)];
                        }
                        if d > max { worst = [x as u32, y as u32, u32::from(p[2]), u32::from(p[1]), u32::from(p[0]), u32::from(q[2]), u32::from(q[1]), u32::from(q[0])]; }
                        if d > 0 { differing += 1; max = max.max(d); }
                    }
                }
            }
            mapped.unmap();
            let Ok(list) = js_sys::Reflect::get(&js_sys::global(), &"__runeDrift".into()) else { return };
            if !js_sys::Array::is_array(&list) { return; }
            let list: js_sys::Array = list.unchecked_into();
            let row = js_sys::Array::of3(&differing.into(), &(w * h).into(), &max.into());
            for v in bbox.into_iter().chain(worst) { row.push(&v.into()); }
            list.push(&row);
        });
        if let Some(device) = poll_device {
            poll_until_done(device, &done, Instant::now() + FINISH_LIMIT);
        }
    }
}

/// Whether the page asked for the hand-over's drift (`globalThis.__runeDrift`, an array).
pub(super) fn drift_wanted() -> bool {
    js_sys::Reflect::get(&js_sys::global(), &"__runeDrift".into()).is_ok_and(|v| js_sys::Array::is_array(&v))
}

/// Keeps an active `on_submitted_work_done` callback barrier alive. Dropping it cancels any
/// further WebGL2 rAF polling for that barrier.
pub(super) struct DoneBarrier {
    done: Rc<Cell<bool>>,
}

impl DoneBarrier {
    pub(super) fn is_done(&self) -> bool {
        self.done.get()
    }
}

/// A barrier the GPU's queue marks done once the work submitted so far finishes, waking the loop.
/// On WebGL2 (`wgpu-core`), schedules non-blocking `Device::poll(PollType::Poll)` checks on
/// `requestAnimationFrame` via `GlSyncPoll` until the callback fires or `FINISH_LIMIT` passes;
/// on WebGPU the browser resolves it from its task queue.
pub(super) fn when_done(side: &GpuSide, proxy: &EventLoopProxy<Wake>, event: Wake) -> DoneBarrier {
    let done = Rc::new(Cell::new(false));
    let set = PageOnly((done.clone(), proxy.clone()));
    side.gpu.queue.on_submitted_work_done(move || {
        let PageOnly((done, proxy)) = &set;
        done.set(true);
        proxy.send_event(event).ok();
    });
    if super::web_math::needs_device_poll(side.backend) {
        poll_until_done(side.gpu.device.clone(), &done, Instant::now() + FINISH_LIMIT);
    }
    DoneBarrier { done }
}

/// Drives `wgpu-core` callbacks on WebGL2 from `requestAnimationFrame` turns (WebGL2 sync
/// objects only transition to `SIGNALED` across browser turns, and polling on rAF stays
/// phase-locked to display vsync instead of drifting on a fixed timer). Stops as soon as `flag`
/// flips, is dropped, the device reports an error, or `deadline` passes.
fn poll_until_done(device: wgpu::Device, flag: &Rc<Cell<bool>>, deadline: Instant) {
    use super::web_math::handover_machine::{GlSyncPoll, GlSyncPollEffect, GlSyncPollEvent};

    struct PollLoop {
        device: wgpu::Device,
        weak: std::rc::Weak<Cell<bool>>,
        seq: RefCell<crate::machine::Seq>,
        state: RefCell<GlSyncPoll>,
    }

    fn apply(lp: &Rc<PollLoop>, effects: crate::machine::Effects<GlSyncPollEffect>) {
        for effect in effects {
            match effect {
                GlSyncPollEffect::RequestAnimationFrame { attempt } => {
                    let Some(window) = web_sys::window() else { return };
                    let lp_cb = Rc::clone(lp);
                    let cb = wasm_bindgen::closure::Closure::once_into_js(move || {
                        let event = match lp_cb.weak.upgrade() {
                            Some(flag) if !flag.get() => {
                                GlSyncPollEvent::AnimationFrame { attempt, now: Instant::now() }
                            }
                            _ => GlSyncPollEvent::Cancel,
                        };
                        let eff = lp_cb.state.borrow_mut().step(&mut lp_cb.seq.borrow_mut(), event);
                        apply(&lp_cb, eff);
                    });
                    if window.request_animation_frame(cb.unchecked_ref()).is_err() {
                        let _ = lp.state.borrow_mut().step(&mut lp.seq.borrow_mut(), GlSyncPollEvent::Cancel);
                    }
                }
                GlSyncPollEffect::PollDevice { attempt } => {
                    let device_error = lp.device.poll(wgpu::PollType::Poll).is_err();
                    let completed = lp.weak.upgrade().is_none_or(|flag| flag.get());
                    let eff = lp.state.borrow_mut().step(
                        &mut lp.seq.borrow_mut(),
                        GlSyncPollEvent::Polled {
                            attempt,
                            completed,
                            device_error,
                            now: Instant::now(),
                        },
                    );
                    apply(lp, eff);
                }
            }
        }
    }

    let lp = Rc::new(PollLoop {
        device,
        weak: Rc::downgrade(flag),
        seq: RefCell::new(crate::machine::Seq::default()),
        state: RefCell::new(GlSyncPoll::default()),
    });
    let eff = lp.state.borrow_mut().step(
        &mut lp.seq.borrow_mut(),
        GlSyncPollEvent::Start { deadline },
    );
    apply(&lp, eff);
}

/// A value moved into a callback wgpu wants `Send`. In a page that callback runs on the page's
/// one thread, from a promise.
struct PageOnly<T>(T);
// SAFETY: wasm32 without threads: there is one thread, and every callback runs on it.
#[allow(unsafe_code)]
unsafe impl<T> Send for PageOnly<T> {}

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

/// How long the GPU's hand-over frame may take to finish before the page stays on the CPU.
pub(super) const FINISH_LIMIT: Duration = super::web_math::handover_machine::FINISH_LIMIT;

//! Non-generic setup, teardown, resize, and readback helpers for [`HeadlessStepper`].

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::frame::encoded::FrameReports;
use crate::frame::stage::{HostObservability, StageRegistration, new_host_observability};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, Offscreen, Renderer};
use crate::runtime::RuntimeCore;
use crate::app::FrameSink;
use crate::app::headless_stepper::clamped_dims_px;
use crate::app::headless_stepper::gpu_sink::{GpuSinkDriver, make_headless_target_with_binding};
use crate::app::headless_stepper::rgba::{
    HeadlessStepperConfig, LinearRgbaFrame, RgbaFrame, decode_raw_to_linear_f32,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::app::headless_stepper::timings::GpuTimer;
use crate::app::headless_stepper::timings::{PassTimings, StageAccumulator};
use crate::app::tooling_hooks::decode_readback_to_srgb_rgba8;

use super::{bad_resize, bad_viewport, resolve_stepper_capture_plan};

#[doc(hidden)] pub struct InitStepperCoreArgs<'a> {
    #[doc(hidden)] pub window_key: &'a str,
    #[doc(hidden)] pub chrome: crate::Chrome,
    #[doc(hidden)] pub titlebar: Option<crate::Titlebar>,
    #[doc(hidden)] pub borderless: bool,
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub fit_height: bool,
    #[doc(hidden)] pub color_scheme: crate::ColorScheme,
    #[doc(hidden)] pub resize_anchor: crate::ResizeAnchor,
    #[doc(hidden)] pub layer_cache_budget: Option<u64>,
    #[doc(hidden)] pub has_comp: bool,
    #[doc(hidden)] pub wp: u32,
    #[doc(hidden)] pub hp: u32,
}

#[doc(hidden)] pub struct InitStepperGpu {
    #[doc(hidden)] pub renderer: Box<Renderer>,
    #[doc(hidden)] pub target: Offscreen,
    #[doc(hidden)] pub alpha: Option<AlphaSurface>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub gpu_timer: Option<GpuTimer>,
    #[doc(hidden)] pub target_format: rune_gpu::TextureFormat,
    #[doc(hidden)] pub prev_layer_allocations: u64,
}

#[inline(never)]
#[doc(hidden)] pub fn take_gpu_sink_core(
    sink: Option<Box<dyn crate::app::GpuFrameSink>>,
) -> Result<Option<GpuSinkDriver>, String> {
    sink.map(|s| GpuSinkDriver::try_new(s, 1)).transpose()
}

#[inline(never)]
#[doc(hidden)] pub fn validate_existing_gpu(config: &HeadlessStepperConfig, gpu: &Gpu) -> Result<(), String> {
    config.validate()?;
    if gpu.is_lost() {
        return Err("the provided GPU device was lost before headless stepping started".into());
    }
    Ok(())
}

/// Stack size for headless GPU and renderer initialization so callers on 1 MiB default main-thread
/// stacks (such as Windows/MSVC debug builds) do not overflow during driver or shader setup.
#[cfg(not(target_arch = "wasm32"))]
const STEPPER_INIT_STACK_BYTES: usize = 4 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn run_on_stepper_init_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    #[cfg(any(test, feature = "test-hooks"))]
    let (refuse_classic, refuse_windfoil) = (
        crate::render::shader_check::refuse_classic(),
        crate::render::shader_check::refuse_windfoil(),
    );
    let slot = std::sync::Mutex::new(Some(f));
    let outcome = std::thread::scope(|scope| {
        let spawned = std::thread::Builder::new()
            .name("rune-stepper-init".into())
            .stack_size(STEPPER_INIT_STACK_BYTES)
            .spawn_scoped(scope, || {
                let run = || {
                    let Some(task) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                        return None;
                    };
                    #[cfg(target_vendor = "apple")]
                    let out = rune_objc::autoreleasepool(task);
                    #[cfg(not(target_vendor = "apple"))]
                    let out = task();
                    Some(out)
                };
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    crate::render::shader_check::with_classic_shader_refused(refuse_classic, || {
                        crate::render::shader_check::with_windfoil_shader_refused(
                            refuse_windfoil,
                            run,
                        )
                    })
                }
                #[cfg(not(any(test, feature = "test-hooks")))]
                run()
            });
        match spawned {
            Ok(handle) => Some(handle.join()),
            Err(_) => None,
        }
    });
    match outcome {
        Some(Ok(Some(value))) => value,
        Some(Err(payload)) => std::panic::resume_unwind(payload),
        Some(Ok(None)) | None => match slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
            Some(task) => task(),
            None => unreachable!("stepper init task runs exactly once"),
        },
    }
}

#[inline(never)]
#[doc(hidden)] pub fn create_headless_gpu_and_renderer(
    gpu_sink: Option<&GpuSinkDriver>,
    config: &HeadlessStepperConfig,
    comp_features: rune_gpu::Features,
    has_comp: bool,
) -> Result<(Arc<Gpu>, Box<Renderer>), String> {
    let plan = resolve_stepper_capture_plan(gpu_sink, config.pixel_format, None);
    #[cfg(not(target_arch = "wasm32"))]
    let features = if config.gpu_timestamps && has_comp {
        comp_features
            | rune_gpu::Features::TIMESTAMP_QUERY
            | rune_gpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS
    } else {
        comp_features
    };
    #[cfg(target_arch = "wasm32")]
    let features = {
        let _ = has_comp;
        comp_features
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        let render_format = plan.render_format;
        // `Renderer` is `Send` on all non-Apple native targets; on Apple targets it becomes `!Send`
        // whenever `rune-render/media` is enabled (even without `rune/media` via Cargo feature
        // unification, because `SurfaceImporter` holds `CfRef<CVMetalTextureCache>`). Build and box
        // `Renderer` inside the 4 MiB thread off Apple so only `Box<Renderer>` crosses back; on
        // Apple transfer `Box<WarmRenderer>` and attach via uninlined `Renderer::from_warm_boxed`.
        #[cfg(not(target_vendor = "apple"))]
        {
            run_on_stepper_init_stack(move || {
                Gpu::for_headless_setup(features, |gpu| {
                    Renderer::try_new_classified(&gpu.device, render_format)
                        .map(Box::new)
                        .map_err(crate::render::SurfaceSetupError::from_shader)
                })
            })
            .map_err(|e| e.message)
        }
        #[cfg(target_vendor = "apple")]
        {
            let (gpu, warm) = run_on_stepper_init_stack(move || {
                Gpu::for_headless_setup(features, |gpu| {
                    Renderer::try_new_warm(&gpu.device, render_format)
                        .map(Box::new)
                        .map_err(crate::render::SurfaceSetupError::from_shader)
                })
            })
            .map_err(|e| e.message)?;
            Ok((gpu, Renderer::from_warm_boxed(warm)))
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        Gpu::for_headless_setup(features, |gpu| {
            Renderer::try_new_classified(&gpu.device, plan.render_format)
                .map(Box::new)
                .map_err(crate::render::SurfaceSetupError::from_shader)
        })
        .map_err(|e| e.message)
    }
}

#[inline(never)]
#[doc(hidden)] pub fn validated_dims_px(
    size: (f32, f32),
    scale: f32,
    gpu: &Gpu,
) -> Result<(u32, u32), String> {
    if !size.0.is_finite() || !size.1.is_finite() || size.0 <= 0.0 || size.1 <= 0.0 {
        return Err(bad_viewport(size));
    }
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    Ok(clamped_dims_px(size, scale, max_dim))
}

#[inline(never)]
#[doc(hidden)] pub fn setup_observability_core(
    mut user_obs: crate::frame::stage::WindowObservability,
    on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    window_key: &str,
    fps: f64,
) -> (Rc<RefCell<StageAccumulator>>, HostObservability, FrameReports) {
    let stage_acc = Rc::new(RefCell::new(StageAccumulator::default()));
    let acc_hook = Rc::clone(&stage_acc);
    let mut prev_stage = user_obs.on_frame_stage.take();
    user_obs.on_frame_stage = Some(StageRegistration {
        gate: None,
        hook: Box::new(move |ev| {
            acc_hook.borrow_mut().observe(ev);
            if let Some(prev) = prev_stage.as_mut()
                && prev.gate.as_ref().is_none_or(crate::FrameGate::enabled)
            {
                (prev.hook)(ev);
            }
        }),
    });
    let observability = new_host_observability(user_obs, Some(window_key));
    let mut reports = FrameReports::with_observability(
        on_frame_encoded,
        observability.wants_stages(),
        observability.observation_slot(),
        Some(window_key),
    );
    reports.set_refresh(Some(fps));
    (stage_acc, observability, reports)
}

#[inline(never)]
#[doc(hidden)] pub fn init_gpu_stepper_core(
    rt_core: &mut RuntimeCore,
    gpu: &Gpu,
    prebuilt_renderer: Option<Box<Renderer>>,
    gpu_sink: Option<&GpuSinkDriver>,
    has_frame_sink: bool,
    config: &HeadlessStepperConfig,
    args: InitStepperCoreArgs<'_>,
) -> Result<InitStepperGpu, String> {
    let plan = resolve_stepper_capture_plan(gpu_sink, config.pixel_format, None);
    let target_format = plan.render_format;
    let srgb_blend = plan.srgb_blend;
    let hdr_encode = plan.needs_hdr_pass;
    if !rt_core.has_memory_clipboard() {
        let clipboard = rune_transfer::clipboard::memory();
        rt_core.use_clipboard(&clipboard);
    }
    rt_core.set_window_key(Some(args.window_key));
    rt_core.headless_chrome(args.chrome, args.titlebar, args.borderless);
    rt_core.transparent = args.transparent;
    rt_core.host.set_fit_height(args.fit_height);
    rt_core.host.set_color_scheme(args.color_scheme);
    rt_core.host.set_resize_anchor(args.resize_anchor);
    rt_core.track_marks = args.has_comp;
    rt_core.set_srgb_blend(srgb_blend);

    let mut renderer = match prebuilt_renderer {
        Some(r) => r,
        None => {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let device = &gpu.device;
                #[cfg(not(target_vendor = "apple"))]
                {
                    run_on_stepper_init_stack(move || {
                        Renderer::try_new_classified(device, target_format).map(Box::new)
                    })
                    .map_err(|e| e.message)?
                }
                #[cfg(target_vendor = "apple")]
                {
                    let warm = run_on_stepper_init_stack(move || {
                        Renderer::try_new_warm(device, target_format).map(Box::new)
                    })
                    .map_err(|e| e.message)?;
                    Renderer::from_warm_boxed(warm)
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                Box::new(
                    Renderer::try_new_classified(&gpu.device, target_format)
                        .map_err(|e| e.message)?,
                )
            }
        }
    };
    renderer.attach_gpu(gpu);
    renderer.set_srgb_blend(srgb_blend);
    if let Some(bytes) = args.layer_cache_budget {
        renderer.set_cache_budget(bytes);
    }
    renderer.attach_text(&mut rt_core.text.atlas);

    let has_gpu_sink = gpu_sink.is_some();
    let shutter_active = config
        .shutter
        .is_some_and(crate::app::args::Shutter::is_active);
    let target = make_headless_target_with_binding(
        &gpu.device,
        args.wp,
        args.hp,
        target_format,
        has_gpu_sink,
        !has_gpu_sink || has_frame_sink || hdr_encode || shutter_active,
        hdr_encode,
    );
    let alpha = args
        .transparent
        .then(|| AlphaSurface::new(&gpu.device, target_format, (args.wp, args.hp)));
    #[cfg(not(target_arch = "wasm32"))]
    let gpu_timer = config.gpu_timestamps.then(|| GpuTimer::new(gpu)).flatten();
    let prev_layer_allocations = renderer.layer_stats().allocations;

    Ok(InitStepperGpu {
        renderer,
        target,
        alpha,
        #[cfg(not(target_arch = "wasm32"))]
        gpu_timer,
        target_format,
        prev_layer_allocations,
    })
}

#[inline(never)]
#[doc(hidden)] pub fn drop_sinks_core(
    sink_failed: bool,
    gpu_sink: &mut Option<GpuSinkDriver>,
    frame_sink: &mut Option<Box<dyn FrameSink>>,
    frame_sink_used: bool,
    device: &rune_gpu::Device,
) {
    if !sink_failed {
        if let Some(driver) = gpu_sink.take() {
            drop(driver.finish_all(device));
        }
        if let Some(mut sink) = frame_sink.take()
            && frame_sink_used
        {
            drop(sink.finish());
        }
    }
}

#[inline(never)]
#[doc(hidden)] pub fn finish_sinks_core(
    failed: bool,
    gpu_sink: Option<GpuSinkDriver>,
    frame_sink: Option<Box<dyn FrameSink>>,
    frame_sink_used: bool,
    device: &rune_gpu::Device,
) -> Result<(), String> {
    if failed {
        return Ok(());
    }
    if let Some(driver) = gpu_sink {
        driver.finish_all(device)?;
    }
    if let Some(mut sink) = frame_sink
        && frame_sink_used
    {
        sink.finish()?;
    }
    Ok(())
}

#[inline(never)]
#[doc(hidden)] pub fn decode_rgba_frame_core(
    raw: &[u8],
    format: rune_gpu::TextureFormat,
    premultiplied: bool,
    width: u32,
    height: u32,
) -> RgbaFrame {
    let bytes = decode_readback_to_srgb_rgba8(raw.to_vec(), format, premultiplied);
    RgbaFrame { width, height, bytes }
}

#[inline(never)]
#[doc(hidden)] pub fn decode_linear_rgba_frame_core(
    raw: &[u8],
    format: rune_gpu::TextureFormat,
    width: u32,
    height: u32,
) -> LinearRgbaFrame {
    let raw_bytes = raw.to_vec();
    let rgba = decode_raw_to_linear_f32(&raw_bytes, format);
    LinearRgbaFrame { width, height, rgba, raw_bytes, format }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resize_stepper_core(
    rt_core: &mut RuntimeCore,
    gpu: &Gpu,
    config: &mut HeadlessStepperConfig,
    cur_size: &mut (f32, f32),
    wp: &mut u32,
    hp: &mut u32,
    target: &mut Offscreen,
    alpha: &mut Option<AlphaSurface>,
    target_format: rune_gpu::TextureFormat,
    gpu_sink: &mut Option<GpuSinkDriver>,
    has_frame_sink: bool,
    sink_failed: &mut bool,
    shutter_accum: &mut crate::app::headless_stepper::shutter::ShutterAccumulator,
    #[cfg(not(target_arch = "wasm32"))] target_has_readback_frame: &mut bool,
    #[cfg(not(target_arch = "wasm32"))] cached_raw_readback: &mut Option<Vec<u8>>,
    shutter_active: bool,
    size: (f32, f32),
    scale: f32,
) -> Result<(), String> {
    if !size.0.is_finite()
        || !size.1.is_finite()
        || size.0 <= 0.0
        || size.1 <= 0.0
        || !scale.is_finite()
        || scale <= 0.0
    {
        return Err(bad_resize(size, scale));
    }
    config.scale = scale;
    *cur_size = size;
    rt_core.set_viewport(size, scale);
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    let (new_wp, new_hp) = clamped_dims_px(size, scale, max_dim);
    if (new_wp, new_hp) != (*wp, *hp) {
        if let Some(driver) = gpu_sink.as_mut()
            && let Err(err) = driver.finish_in_flight(&gpu.device)
        {
            *sink_failed = true;
            return Err(err);
        }
        *wp = new_wp;
        *hp = new_hp;
        *target = make_target_core(
            &gpu.device,
            target_format,
            gpu_sink.as_ref(),
            has_frame_sink,
            shutter_active,
            new_wp,
            new_hp,
        );
        if alpha.is_some() {
            *alpha = Some(AlphaSurface::new(&gpu.device, target_format, (new_wp, new_hp)));
        }
    }
    shutter_accum.clear();
    #[cfg(not(target_arch = "wasm32"))]
    {
        *target_has_readback_frame = false;
        *cached_raw_readback = None;
    }
    Ok(())
}

#[inline(never)]
#[doc(hidden)] pub fn export_timings_json_core(
    timings_history: &[PassTimings],
    last_timings: Option<&PassTimings>,
) -> String {
    if !timings_history.is_empty() {
        PassTimings::export_series_json(timings_history)
    } else if let Some(last) = last_timings {
        PassTimings::export_series_json(std::slice::from_ref(last))
    } else {
        "[]".to_owned()
    }
}

#[inline(never)]
#[doc(hidden)] pub fn make_target_core(
    device: &rune_gpu::Device,
    target_format: rune_gpu::TextureFormat,
    gpu_sink: Option<&GpuSinkDriver>,
    has_frame_sink: bool,
    shutter_active: bool,
    width: u32,
    height: u32,
) -> Offscreen {
    let has_gpu_sink = gpu_sink.is_some();
    let hdr_encode = gpu_sink.is_some_and(|d| d.encode().is_hdr());
    let with_readback = !has_gpu_sink || has_frame_sink || hdr_encode || shutter_active;
    make_headless_target_with_binding(
        device,
        width,
        height,
        target_format,
        has_gpu_sink,
        with_readback,
        hdr_encode,
    )
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
#[doc(hidden)] pub fn read_raw_target_bytes_core<'a>(
    rendered_any: bool,
    target_has_readback_frame: bool,
    target: &Offscreen,
    gpu: &Gpu,
    cached_raw_readback: &'a mut Option<Vec<u8>>,
) -> Result<&'a [u8], String> {
    if !rendered_any {
        return Err("no frame has been rendered yet; call step_frame() or seek_to_time() first".into());
    }
    if cached_raw_readback.is_none() {
        if !target_has_readback_frame || !target.has_readback() {
            return Err(
                "CPU pixel readback is unavailable when rendering directly into a zero-readback GpuFrameSink without a companion FrameSink, HDR encode pass, or shutter"
                    .into(),
            );
        }
        if gpu.is_lost() {
            return Err("GPU device was lost before pixel readback".into());
        }
        let raw = target.read(&gpu.device);
        *cached_raw_readback = Some(raw);
    }
    cached_raw_readback
        .as_deref()
        .ok_or_else(|| "missing cached readback buffer".into())
}

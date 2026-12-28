//! Non-generic GPU frame encode, submit, capture, and timing helpers for [`super::HeadlessStepper`].

use std::cell::RefCell;

use crate::frame::encoded::FrameReports;
use crate::frame::host_step::prepare_gpu_resources;
use crate::frame::stage::{FrameStage, StageGuard};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, Offscreen, Renderer};
use crate::runtime::RuntimeCore;
use crate::app::FrameSink;
use crate::app::headless_stepper::gpu_sink::{AcquiredGpuFrame, GpuSinkDriver};
#[cfg(not(target_arch = "wasm32"))]
use crate::app::headless_stepper::rgba::HeadlessStepperConfig;
#[cfg(not(target_arch = "wasm32"))]
use crate::app::headless_stepper::timings::GpuTimer;
use crate::app::headless_stepper::timings::{
    PassTimings, RenderPassTiming, StageAccumulator, sanitize_ms,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::app::tooling_hooks::decode_readback_to_srgb_rgba8;

use super::core::make_target_core;
use super::resolve_stepper_capture_plan;

#[inline(never)]
#[doc(hidden)] pub fn ensure_sinks_healthy_core(sink_failed: bool) -> Result<(), String> {
    if sink_failed {
        return Err("headless stepper sink previously failed; further stepping is aborted".into());
    }
    Ok(())
}

#[inline(never)]
#[doc(hidden)] pub fn fail_pending_captures_core(
    core: &mut RuntimeCore,
    driver: &mut dyn crate::runtime::AppDriver,
    batch: Option<crate::frame::capture::GpuCaptureBatch>,
    reason: &str,
) {
    let err = crate::frame::capture::CaptureError::Failed(reason.to_owned());
    if let Some(batch) = batch {
        batch.fail(err.clone(), &mut |id, res| {
            core.answer_frame_capture(id, res);
        });
    }
    core.cancel_frame_captures(driver, err);
    core.cancel_after_presented(driver);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn sync_blend_mode_core(
    rt_core: &mut RuntimeCore,
    gpu: &Gpu,
    renderer: &mut Renderer,
    target: &mut Offscreen,
    alpha: &mut Option<AlphaSurface>,
    target_format: &mut rune_gpu::TextureFormat,
    gpu_sink: &mut Option<GpuSinkDriver>,
    has_frame_sink: bool,
    sink_failed: &mut bool,
    pixel_format: crate::app::headless_stepper::rgba::HeadlessPixelFormat,
    shutter_active: bool,
    wp: u32,
    hp: u32,
) -> Result<(), String> {
    let plan = resolve_stepper_capture_plan(
        gpu_sink.as_ref(),
        pixel_format,
        Some(rt_core.srgb_blend()),
    );
    rt_core.set_srgb_blend(plan.srgb_blend);
    if *target_format == plan.render_format && renderer.srgb_blend() == plan.srgb_blend {
        return Ok(());
    }
    if let Some(driver) = gpu_sink.as_mut()
        && let Err(err) = driver.finish_in_flight(&gpu.device)
    {
        *sink_failed = true;
        return Err(err);
    }
    if *target_format != plan.render_format {
        *target_format = plan.render_format;
        crate::window::rebuild_renderer_core(&gpu.device, renderer, plan.render_format, rt_core);
        *target = make_target_core(
            &gpu.device,
            *target_format,
            gpu_sink.as_ref(),
            has_frame_sink,
            shutter_active,
            wp,
            hp,
        );
        if alpha.is_some() {
            *alpha = Some(AlphaSurface::new(&gpu.device, plan.render_format, (wp, hp)));
        }
    }
    renderer.set_srgb_blend(plan.srgb_blend);
    Ok(())
}

#[inline(never)]
#[doc(hidden)] pub fn upload_gpu_resources_core(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt_core: &mut RuntimeCore,
    size: (u32, u32),
) -> f64 {
    let upload_start = crate::time::now();
    {
        let _upload = StageGuard::enter(FrameStage::Upload);
        prepare_gpu_resources(renderer, gpu, rt_core, size, false);
        renderer.set_sync_element_shaders(true);
    }
    sanitize_ms(upload_start.elapsed().as_secs_f64() * 1000.0)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn acquire_gpu_sink_frame_core(
    deliver_sinks: bool,
    want_cpu_sink: bool,
    has_pending_captures: bool,
    rt_srgb_blend: bool,
    renderer_srgb_blend: bool,
    pixel_format: crate::app::headless_stepper::rgba::HeadlessPixelFormat,
    scale: f32,
    (wp, hp): (u32, u32),
    sink_index: usize,
    time_s: f64,
    gpu: &Gpu,
    gpu_sink: &mut Option<GpuSinkDriver>,
    sink_failed: &mut bool,
) -> Result<Option<AcquiredGpuFrame>, String> {
    if !deliver_sinks || gpu_sink.is_none() {
        return Ok(None);
    }
    let encode = gpu_sink
        .as_ref()
        .map_or(crate::app::CaptureEncode::Native, GpuSinkDriver::encode);
    let hdr_encode = encode.is_hdr();
    let plan = resolve_stepper_capture_plan(gpu_sink.as_ref(), pixel_format, Some(rt_srgb_blend));
    let mut required_usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT;
    if !hdr_encode && (want_cpu_sink || has_pending_captures) {
        required_usage |= rune_gpu::TextureUsages::COPY_SRC;
    }
    let request = crate::app::GpuFrameRequest {
        width: wp,
        height: hp,
        scale,
        index: sink_index,
        time_s,
        format: plan.sink_format,
        color: encode.color_info(plan.sink_format, renderer_srgb_blend),
        required_usage,
    };
    match gpu_sink
        .as_mut()
        .expect("checked gpu_sink.is_some()")
        .acquire(&gpu.device, request)
    {
        Ok(frame) => Ok(Some(frame)),
        Err(err) => {
            *sink_failed = true;
            Err(err)
        }
    }
}

#[inline(never)]
#[doc(hidden)] pub fn encode_default_ui_pass_core(
    rt_core: &mut RuntimeCore,
    gpu: &Gpu,
    renderer: &mut Renderer,
    encoder: &mut rune_gpu::CommandEncoder,
    view: &rune_gpu::TextureView,
    (wp, hp): (u32, u32),
    #[cfg(not(target_arch = "wasm32"))] gpu_timer: Option<&GpuTimer>,
) -> bool {
    let _encode = StageGuard::enter(FrameStage::Encode);
    let clear = rt_core.clear_color_for([wp as f32, hp as f32]);
    renderer.set_fade_stops(rt_core.fade_stops());
    renderer.set_dither(rt_core.dither());
    renderer.set_element_shaders(rt_core.element_shaders());
    renderer.set_layer_masks(rt_core.layer_masks());
    renderer.set_layer_motion_blurs(rt_core.layer_motion_blurs());
    renderer.set_layer_drop_shadows(rt_core.layer_drop_shadows());
    renderer.set_layer_render_effects(rt_core.layer_render_effects());
    renderer.set_presence_blur_cohort(rt_core.presence_blur_cohort());
    renderer.set_backdrop_filters(rt_core.backdrop_filters());
    renderer.set_backdrop_blur_batching(rt_core.backdrop_blur_batching());
    renderer.set_effect_backdrops(rt_core.effect_backdrops());
    renderer.set_spatial_nodes(rt_core.spatial_nodes());
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt_core.text.atlas, &rt_core.instances, (wp, hp));
    #[cfg(not(target_arch = "wasm32"))]
    let timestamps = gpu_timer.map(GpuTimer::pass_writes);
    #[cfg(target_arch = "wasm32")]
    let timestamps = None;
    #[cfg(not(target_arch = "wasm32"))]
    let recorded = timestamps.is_some();
    #[cfg(target_arch = "wasm32")]
    let recorded = false;
    renderer.draw_timed(encoder, view, clear, timestamps);
    recorded
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn post_draw_encode_core(
    rt_core: &mut RuntimeCore,
    gpu: &Gpu,
    encoder: &mut rune_gpu::CommandEncoder,
    alpha: Option<&AlphaSurface>,
    target: &Offscreen,
    out_texture: &rune_gpu::Texture,
    out_view: &rune_gpu::TextureView,
    target_format: rune_gpu::TextureFormat,
    (wp, hp): (u32, u32),
    scale: f32,
    has_acquired: bool,
    hdr_encode: bool,
    want_cpu_sink: bool,
) -> (Option<f64>, Option<crate::frame::capture::GpuCaptureBatch>, bool) {
    let alpha_ms = alpha.map(|alpha| {
        let alpha_start = crate::time::now();
        alpha.draw(encoder, out_view);
        sanitize_ms(alpha_start.elapsed().as_secs_f64() * 1000.0)
    });

    let captures = rt_core.take_frame_captures();
    let capture_batch = if !captures.is_empty() {
        let src_texture = alpha.map_or(out_texture, AlphaSurface::texture);
        let can_copy = src_texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
        let srgb_blend = rt_core.srgb_blend();
        crate::frame::capture::encode_gpu_captures(
            &gpu.device,
            encoder,
            src_texture,
            can_copy,
            target_format,
            srgb_blend,
            (wp, hp),
            scale,
            captures,
            &mut |id, res| rt_core.answer_frame_capture(id, res),
        )
    } else {
        None
    };

    let copied_to_target = if has_acquired && !hdr_encode {
        if want_cpu_sink {
            encoder.copy_texture_to_texture(
                out_texture.as_image_copy(),
                target.texture().as_image_copy(),
                rune_gpu::Extent3d { width: wp, height: hp, depth_or_array_layers: 1 },
            );
            target.copy(encoder);
            target.has_readback()
        } else {
            false
        }
    } else {
        target.copy(encoder);
        target.has_readback()
    };
    (alpha_ms, capture_batch, copied_to_target)
}

#[doc(hidden)] pub struct SubmitArgs {
    #[doc(hidden)] pub encoder: rune_gpu::CommandEncoder,
    #[doc(hidden)] pub acquired: Option<AcquiredGpuFrame>,
    #[doc(hidden)] pub capture_batch: Option<crate::frame::capture::GpuCaptureBatch>,
    #[doc(hidden)] pub copied_to_target: bool,
    #[doc(hidden)] pub deliver_sinks: bool,
    #[doc(hidden)] pub want_cpu_sink: bool,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub target_format: rune_gpu::TextureFormat,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub wp: u32,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub hp: u32,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub scale: f32,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub sink_index: usize,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub time_s: f64,
    #[doc(hidden)] pub encode_start: crate::time::Instant,
    #[doc(hidden)] pub upload_ms: f64,
    #[doc(hidden)] pub merge_sampled_surfaces: bool,
}

#[doc(hidden)] pub struct SubmitOut {
    #[doc(hidden)] pub submit_ms: f64,
    #[doc(hidden)] pub encode_ms: f64,
    #[doc(hidden)] pub encoded_stamp: Option<crate::time::Instant>,
    #[doc(hidden)] pub gpu_ms: Option<f64>,
}

#[doc(hidden)] pub struct SubmitErr {
    #[doc(hidden)] pub fail_captures: bool,
    #[doc(hidden)] pub batch: Option<crate::frame::capture::GpuCaptureBatch>,
    #[doc(hidden)] pub message: String,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn submit_and_deliver_core(
    rt_core: &mut RuntimeCore,
    gpu: &Gpu,
    renderer: &mut Renderer,
    target: &Offscreen,
    alpha: Option<&AlphaSurface>,
    #[cfg(not(target_arch = "wasm32"))] gpu_timer: Option<&mut GpuTimer>,
    #[cfg(not(target_arch = "wasm32"))] recorded_gpu_timestamps: bool,
    gpu_sink: &mut Option<GpuSinkDriver>,
    frame_sink: &mut Option<Box<dyn FrameSink>>,
    frame_sink_used: &mut bool,
    sink_failed: &mut bool,
    sink_frame_index: &mut usize,
    reports: &mut FrameReports,
    #[cfg(not(target_arch = "wasm32"))] target_has_readback_frame: &mut bool,
    #[cfg(not(target_arch = "wasm32"))] cached_raw_readback: &mut Option<Vec<u8>>,
    mut args: SubmitArgs,
) -> Result<SubmitOut, SubmitErr> {
    #[cfg(not(target_arch = "wasm32"))]
    if recorded_gpu_timestamps
        && let Some(timer) = gpu_timer.as_ref()
        && !timer.needs_deferred_resolve()
    {
        timer.resolve_into(&mut args.encoder);
    }

    if let (Some(gf), Some(driver)) = (args.acquired.as_ref(), gpu_sink.as_mut()) {
        driver.encode_hdr_frame(&gpu.device, &gpu.queue, &mut args.encoder, &target.view, gf);
        if let Err(err) = driver.before_submit(&mut args.encoder, &gf.request) {
            *sink_failed = true;
            return Err(SubmitErr {
                fail_captures: true,
                batch: args.capture_batch,
                message: err,
            });
        }
    }

    let submit_start = crate::time::now();
    {
        let _submit = StageGuard::enter(FrameStage::Submit);
        let _ = renderer.submit(&gpu.queue, args.encoder);
    }
    let submit_ms = sanitize_ms(submit_start.elapsed().as_secs_f64() * 1000.0);
    let encode_ms = sanitize_ms(args.upload_ms + args.encode_start.elapsed().as_secs_f64() * 1000.0);
    let encoded_stamp = if args.merge_sampled_surfaces {
        crate::frame::encoded::stamp_encoded_merged(reports, renderer)
    } else {
        crate::frame::encoded::stamp_encoded(reports, renderer)
    };

    let gpu_sink_err = if let Some(gf) = args.acquired
        && let Some(driver) = gpu_sink.as_mut()
    {
        driver.submitted(&gpu.queue, gf);
        driver.finish_in_flight(&gpu.device).err()
    } else {
        None
    };

    if let Some(batch) = args.capture_batch {
        for (id, res) in batch.finish_blocking(&gpu.device) {
            rt_core.answer_frame_capture(id, res);
        }
    }
    for id in rt_core.take_after_presented() {
        rt_core.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
    }
    if let Some(err) = gpu_sink_err {
        *sink_failed = true;
        return Err(SubmitErr {
            fail_captures: true,
            batch: None,
            message: err,
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    let gpu_ms = if recorded_gpu_timestamps {
        gpu_timer.and_then(|timer| timer.resolve_and_read_ms(&gpu.device, &gpu.queue))
    } else {
        None
    };
    #[cfg(target_arch = "wasm32")]
    let gpu_ms: Option<f64> = None;

    #[cfg(not(target_arch = "wasm32"))]
    { *target_has_readback_frame = args.copied_to_target; }
    #[cfg(target_arch = "wasm32")]
    let _ = args.copied_to_target;

    if args.want_cpu_sink {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (alpha, target, frame_sink, frame_sink_used);
            *sink_failed = true;
            return Err(SubmitErr {
                fail_captures: false,
                batch: None,
                message: "blocking GPU readback is unsupported on web".into(),
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let raw = target.read(&gpu.device);
            let rgba = decode_readback_to_srgb_rgba8(
                raw.clone(),
                args.target_format,
                alpha.is_none(),
            );
            *cached_raw_readback = Some(raw);
            let captured = crate::app::CapturedFrame {
                width: args.wp,
                height: args.hp,
                scale: args.scale,
                index: args.sink_index,
                time_s: args.time_s,
                rgba,
            };
            if let Some(sink) = frame_sink.as_mut()
                && let Err(err) = sink.frame(captured)
            {
                *sink_failed = true;
                return Err(SubmitErr {
                    fail_captures: true,
                    batch: None,
                    message: err,
                });
            }
            *frame_sink_used = true;
        }
    }
    if args.deliver_sinks && (gpu_sink.is_some() || frame_sink.is_some()) {
        *sink_frame_index += 1;
    }

    Ok(SubmitOut { submit_ms, encode_ms, encoded_stamp, gpu_ms })
}

#[doc(hidden)] pub struct FinishTimingsArgs {
    #[doc(hidden)] pub saved_attempt: Option<rune_present::timing::encoded::SavedAttempt>,
    #[doc(hidden)] pub encoded_stamp: Option<crate::time::Instant>,
    #[doc(hidden)] pub frame_start: crate::time::Instant,
    #[doc(hidden)] pub frame_index: u64,
    #[doc(hidden)] pub time_s: f64,
    #[doc(hidden)] pub dt: f64,
    #[doc(hidden)] pub update_ms: f64,
    #[doc(hidden)] pub upload_ms: f64,
    #[doc(hidden)] pub draw_ms: f64,
    #[doc(hidden)] pub alpha_ms: Option<f64>,
    #[doc(hidden)] pub submit_ms: f64,
    #[doc(hidden)] pub encode_ms: f64,
    #[doc(hidden)] pub gpu_ms: Option<f64>,
    #[doc(hidden)] pub has_comp: bool,
    #[doc(hidden)] pub settle_passes: u32,
    #[doc(hidden)] pub settled: bool,
    #[doc(hidden)] pub record: bool,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn finish_timings_core(
    rt_core: &RuntimeCore,
    renderer: &Renderer,
    stage_acc: &RefCell<StageAccumulator>,
    reports: &mut FrameReports,
    prev_layer_allocations: &mut u64,
    cur_frame_index: &mut u64,
    cur_time_s: &mut f64,
    virtual_clock_s: &mut f64,
    rendered_any: &mut bool,
    last_timings: &mut Option<PassTimings>,
    timings_history: &mut Vec<PassTimings>,
    record_history: bool,
    args: FinishTimingsArgs,
) -> PassTimings {
    let cache_counts = rt_core.cache_counts();
    if args.record
        && let Some(saved_attempt) = args.saved_attempt
    {
        reports.set_cache_counts(cache_counts);
        let _ = reports.drawn(args.encoded_stamp, None, args.frame_start, args.update_ms);
        reports.end_attempt(saved_attempt);
    }

    let (layout_ms, paint_ms) = {
        let acc = stage_acc.borrow();
        (acc.layout_ms(), acc.paint_ms())
    };
    let layer_stats = renderer.layer_stats();
    let layer_allocations = layer_stats.allocations.saturating_sub(*prev_layer_allocations);
    *prev_layer_allocations = layer_stats.allocations;

    let extra_passes = u32::try_from(layer_stats.extra_passes).unwrap_or(u32::MAX);
    let mut passes = Vec::with_capacity(4);
    passes.push(RenderPassTiming::new("upload", args.upload_ms, None, 0));
    passes.push(RenderPassTiming::new(
        if args.has_comp { "compositor" } else { "frame" },
        args.draw_ms,
        args.gpu_ms,
        1u32.saturating_add(extra_passes),
    ));
    if let Some(alpha_ms) = args.alpha_ms {
        passes.push(RenderPassTiming::new("alpha", alpha_ms, None, 1));
    }
    passes.push(RenderPassTiming::new("submit", args.submit_ms, None, 0));

    let timings = PassTimings {
        frame_index: args.frame_index,
        time_s: args.time_s,
        update_ms: args.update_ms,
        layout_ms,
        paint_ms,
        encode_ms: args.encode_ms,
        gpu_ms: args.gpu_ms,
        instance_count: u32::try_from(rt_core.instances.len()).unwrap_or(u32::MAX),
        extra_passes,
        layer_targets: u32::try_from(layer_stats.targets).unwrap_or(u32::MAX),
        layer_bytes: layer_stats.bytes,
        layer_allocations,
        cache_hits: cache_counts.memo_hits.saturating_add(cache_counts.paint_hits),
        cache_misses: cache_counts.memo_misses.saturating_add(cache_counts.paint_misses),
        cache_counts,
        settle_passes: args.settle_passes,
        settled: args.settled,
        passes,
    };

    if args.record {
        *cur_frame_index = args.frame_index;
        *cur_time_s = args.time_s;
        *virtual_clock_s += args.dt;
        *rendered_any = true;
        *last_timings = Some(timings.clone());
        if record_history {
            timings_history.push(timings.clone());
        }
    }
    timings
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn deliver_shuttered_sinks_core(
    rt_srgb_blend: bool,
    gpu: &Gpu,
    renderer: &Renderer,
    target: &Offscreen,
    premultiplied: bool,
    target_format: rune_gpu::TextureFormat,
    (wp, hp): (u32, u32),
    config: &HeadlessStepperConfig,
    shutter_accum: &crate::app::headless_stepper::shutter::ShutterAccumulator,
    frame_sink: &mut Option<Box<dyn FrameSink>>,
    frame_sink_used: &mut bool,
    gpu_sink: &mut Option<GpuSinkDriver>,
    sink_failed: &mut bool,
    sink_frame_index: &mut usize,
    time_s: f64,
) -> Result<(), String> {
    ensure_sinks_healthy_core(*sink_failed)?;
    if frame_sink.is_none() && gpu_sink.is_none() {
        return Ok(());
    }
    let sink_index = *sink_frame_index;
    if frame_sink.is_some() {
        let captured = crate::app::CapturedFrame {
            width: wp,
            height: hp,
            scale: config.scale,
            index: sink_index,
            time_s,
            rgba: shutter_accum.resolve_srgb_rgba8(),
        };
        if let Some(sink) = frame_sink.as_mut()
            && let Err(err) = sink.frame(captured)
        {
            *sink_failed = true;
            return Err(err);
        }
        *frame_sink_used = true;
    }
    if gpu_sink.is_some() {
        let encode = gpu_sink
            .as_ref()
            .map_or(crate::app::CaptureEncode::Native, GpuSinkDriver::encode);
        let hdr_encode = encode.is_hdr();
        let plan = resolve_stepper_capture_plan(
            gpu_sink.as_ref(),
            config.pixel_format,
            Some(rt_srgb_blend),
        );
        let srgb_blend = renderer.srgb_blend();
        let required_usage = if hdr_encode {
            rune_gpu::TextureUsages::RENDER_ATTACHMENT
        } else {
            rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST
        };
        let request = crate::app::GpuFrameRequest {
            width: wp,
            height: hp,
            scale: config.scale,
            index: sink_index,
            time_s,
            format: plan.sink_format,
            color: encode.color_info(plan.sink_format, srgb_blend),
            required_usage,
        };
        let Some(driver) = gpu_sink.as_mut() else {
            unreachable!("checked gpu_sink.is_some()");
        };
        let acquired = match driver.acquire(&gpu.device, request) {
            Ok(frame) => frame,
            Err(err) => {
                *sink_failed = true;
                return Err(err);
            }
        };
        let bytes = shutter_accum.resolve_target_bytes(target_format, premultiplied, srgb_blend);
        let bpp = target_format.block_copy_size(None).unwrap_or(4);
        let upload_dst = if hdr_encode { target.texture() } else { &acquired.texture };
        gpu.queue.write_texture(
            upload_dst.as_image_copy(),
            &bytes,
            rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(wp * bpp),
                rows_per_image: None,
            },
            rune_gpu::Extent3d { width: wp, height: hp, depth_or_array_layers: 1 },
        );
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        driver.encode_hdr_frame(&gpu.device, &gpu.queue, &mut encoder, &target.view, &acquired);
        if let Err(err) = driver.before_submit(&mut encoder, &acquired.request) {
            *sink_failed = true;
            return Err(err);
        }
        let _ = gpu.queue.submit([encoder.finish()]);
        driver.submitted(&gpu.queue, acquired);
        if let Err(err) = driver.finish_in_flight(&gpu.device) {
            *sink_failed = true;
            return Err(err);
        }
    }
    *sink_frame_index += 1;
    Ok(())
}
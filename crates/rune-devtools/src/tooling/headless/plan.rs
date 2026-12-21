//! Headless batch playground snapshot runner (`--plan FILE.json|-`).
//!
//! Captures a JSON array of playground shots inside one process, reusing a single app instance,
//! font collection/atlas, GPU device, renderer, and optional [`crate::Compositor`]. Consecutive
//! shots that share the same staged story configuration and advance monotonically in `at` step
//! the already-open stage forward instead of restarting from `t = 0`.

use std::sync::Arc;

use crate::frame::host_step::{draw_ui, prepare_gpu_resources};
use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
use crate::tooling::{Args, StartError, crop, strip};

// Loaded by `#[path = "headless/plan.rs"]`, so child paths are relative to `headless/`.
#[path = "plan/parse.rs"]
#[doc(hidden)] pub mod parse;

use parse::{
    BaselineDefaults, PlanCrop, ResolvedShot, ShotSizing, normalize_out_path, parse_plan_json,
    read_plan_source, resolve_shots,
};

use super::HeadlessWake;
use super::app::HeadlessRenderArgs;
use super::capture::clamped_dims_px;
use super::frame::{SETTLE_PASSES, SettleReadyOutcome, SettleSummary, settle};
use super::windows::HostedWindow;
use super::{paint_traffic_lights, report_traffic_light_overlaps};

/// Identity key for continuing an already-open stage across consecutive monotone `at` shots.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct StageKey {
    #[doc(hidden)] pub story: String,
    #[doc(hidden)] pub variant: Option<String>,
    #[doc(hidden)] pub size_bits: (u32, u32),
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub dark: bool,
    #[doc(hidden)] pub reduce_motion: bool,
    #[doc(hidden)] pub reduce_transparency: bool,
    #[doc(hidden)] pub increase_contrast: bool,
    #[doc(hidden)] pub text_scale_bits: u32,
    #[doc(hidden)] pub fps_bits: u64,
}

#[doc(hidden)] pub struct GpuSurface {
    #[doc(hidden)] pub wp: u32,
    #[doc(hidden)] pub hp: u32,
    #[doc(hidden)] pub format: rune_gpu::TextureFormat,
    #[doc(hidden)] pub target: Offscreen,
    #[doc(hidden)] pub readback: crate::tooling::record::Readback<()>,
    #[doc(hidden)] pub alpha: Option<crate::render::surface_alpha::AlphaSurface>,
}

impl GpuSurface {
    #[doc(hidden)] pub fn new(device: &rune_gpu::Device, wp: u32, hp: u32, format: rune_gpu::TextureFormat, transparent: bool) -> Self {
        let target = Offscreen::with_format(device, wp, hp, format);
        let readback = crate::tooling::record::Readback::new(device, &target, 1);
        let alpha = transparent.then(|| crate::render::surface_alpha::AlphaSurface::new(device, format, (wp, hp)));
        Self { wp, hp, format, target, readback, alpha }
    }
}

#[doc(hidden)] pub struct CachedFrame {
    #[doc(hidden)] pub stage: StageKey,
    #[doc(hidden)] pub frame: usize,
    #[doc(hidden)] pub settled: bool,
    #[doc(hidden)] pub wp: u32,
    #[doc(hidden)] pub hp: u32,
    #[doc(hidden)] pub px: Vec<u8>,
}

/// Executes a headless `--plan` batch capture on `app`, reusing one app, font set, GPU device,
/// renderer, and optional compositor across every shot in the plan.
#[doc(hidden)] pub fn run<S: 'static>(
    key: String,
    app: crate::app::App<S>,
    options: crate::WindowOptions,
    handle: Option<crate::WindowHandle>,
    secondary: bool,
    args: Args,
    scale: f32,
) -> Result<(), StartError> {
    let has_playground = app.playground.as_ref().is_some_and(crate::app::tooling_hooks::ErasedPlayground::is_enabled)
        && app.attach_playground.is_some();
    let spec_size = app.spec.size;
    run_with_window(has_playground, spec_size, args, scale, |init_args, default_scale, default_dark, wake| {
        HostedWindow::from_app(key, app, options, handle, secondary, init_args, true, true, default_scale, default_dark, wake)
    })
}

#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))]
#[cfg_attr(
    not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub fn run_erased(
    source: Box<dyn crate::window::tooling_hooks::HostedWindowSource>,
    args: Args,
    scale: f32,
) -> Result<(), StartError> {
    let has_playground = source.has_playground();
    let spec_size = source.spec_size();
    run_with_window(has_playground, spec_size, args, scale, |init_args, default_scale, default_dark, wake| {
        HostedWindow::from_erased_source(source, init_args, true, true, default_scale, default_dark, wake)
    })
}

#[inline]
#[doc(hidden)] pub fn run_with_window(
    has_playground: bool,
    spec_size: (f32, f32),
    args: Args,
    scale: f32,
    build: impl FnOnce(&Args, f32, bool, HeadlessWake) -> Result<HostedWindow, StartError>,
) -> Result<(), StartError> {
    let mut build = Some(build);
    run_with_window_dyn(
        has_playground,
        spec_size,
        args,
        scale,
        &mut |args: &Args, scale: f32, dark: bool, wake: HeadlessWake| {
            build
                .take()
                .expect("headless plan window builder runs once")(args, scale, dark, wake)
        },
    )
}

#[inline(never)]
fn run_with_window_dyn(
    has_playground: bool,
    spec_size: (f32, f32),
    args: Args,
    scale: f32,
    build: &mut dyn FnMut(&Args, f32, bool, HeadlessWake) -> Result<HostedWindow, StartError>,
) -> Result<(), StartError> {
    let plan_path = args.plan.clone().ok_or_else(|| StartError::Headless("missing --plan path".into()))?;
    let raw_text = read_plan_source(&plan_path).map_err(StartError::Headless)?;
    let raw_shots = parse_plan_json(&raw_text).map_err(StartError::Headless)?;

    if !has_playground {
        return Err(StartError::Headless("--plan requires an enabled App::playground".into()));
    }

    let wall = crate::time::now();
    crate::tooling::interaction::gate::headless();

    let default_size = args.size.unwrap_or(spec_size);
    let default_scale = args.scale.unwrap_or(scale);
    let default_dark = args.theme.as_deref() != Some("light");

    let mut init_args = args.clone();
    init_args.plan = None;
    init_args.playground = Some(None);
    init_args.variant = None;
    init_args.size = Some(default_size);
    init_args.stage = None;

    let wake = HeadlessWake::default();
    let mut win = build(&init_args, default_scale, default_dark, wake.clone())?;

    let result = (|| -> Result<(), StartError> {
        let base = BaselineDefaults {
            size: default_size,
            stage: args.stage,
            scale: default_scale,
            dark: default_dark,
            reduce_motion: win.app.rt().system_reduced_motion(),
            reduce_transparency: win.app.rt().system_reduced_transparency(),
            increase_contrast: win.app.rt().system_increased_contrast(),
            text_scale: win.app.rt().system_text_scale(),
            at: args.at.unwrap_or(0.0),
            fps: args.fps,
            whole_window: args.whole_window,
            settle: args.settle,
            time_scale: win.app.rt().time_scale,
        };
        let shots = resolve_shots(raw_shots, &args, base).map_err(StartError::Headless)?;

        // Validate every (story, variant) pair before spinning up the GPU or writing any PNGs.
        validate_stories(&mut win, &shots).map_err(StartError::Headless)?;

        let initial_srgb = win.app.rt().srgb_blend();
        let mut target_format = if initial_srgb { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
        let (gpu, mut renderer) = init_gpu_and_renderer(&mut win, target_format)?;
        renderer.attach_gpu(&gpu);
        renderer.set_srgb_blend(initial_srgb);
        renderer.attach_text(&mut win.app.rt_mut().text.atlas);

        let max_dim = gpu.device.limits().max_texture_dimension_2d;
        let has_comp = win.app.has_compositor();
        let transparent = win.transparent;
        let mut surface: Option<GpuSurface> = None;
        let mut cached: Option<CachedFrame> = None;
        let mut in_flight = crate::tooling::record::InFlight::new(crate::tooling::record::DEPTH);
        let mut writer = crate::tooling::record::Writer::new((1, 1));
        let mut settle_summary = SettleSummary::default();
        let mut total_frames_stepped: usize = 0;

        for shot in &shots {
            let size = resolve_shot_size(&mut win, shot.sizing, base)?;
            let (wp, hp) = clamped_dims_px(size, shot.scale, max_dim);
            let stage_key = StageKey {
                story: shot.story.clone(),
                variant: shot.variant.clone(),
                size_bits: (size.0.to_bits(), size.1.to_bits()),
                scale_bits: shot.scale.to_bits(),
                dark: shot.dark,
                reduce_motion: shot.reduce_motion,
                reduce_transparency: shot.reduce_transparency,
                increase_contrast: shot.increase_contrast,
                text_scale_bits: shot.text_scale.to_bits(),
                fps_bits: shot.fps.to_bits(),
            };

            let same_stage = cached.as_ref().is_some_and(|c| c.stage == stage_key);
            let can_reuse_pixels = same_stage
                && cached.as_ref().is_some_and(|c| c.frame == shot.target_frame && (c.settled || !shot.settle));

            if !can_reuse_pixels {
                let dt = 1.0 / shot.fps;
                let start_k = if same_stage && let Some(prev) = cached.as_ref() && shot.target_frame > prev.frame {
                    prev.frame + 1
                } else {
                    apply_shot_host_state(&mut win, shot, size, base.time_scale)
                        .map_err(|e| shot_start_err(shot.index, &e))?;
                    0
                };

                let mut final_px = None;
                for k in start_k..=shot.target_frame {
                    let step = if k == 0 { 0.0 } else { dt };
                    let frame_start = crate::time::now();
                    win.shortcuts.drain();
                    win.menus.drain();
                    win.app.drain_updates(&mut win.menus);
                    win.app.frame(step);
                    let is_capture = k == shot.target_frame;
                    let settle_frame = is_capture && shot.settle;
                    if settle_frame {
                        settle_shot_frame(&mut win, &wake, k, shot.at, has_comp, &mut settle_summary);
                    }
                    win.app.open_popup_headless();
                    total_frames_stepped += 1;

                    if is_capture || has_comp || win.app.rt().has_pending_frame_captures() {
                        let update_ms = frame_start.elapsed().as_secs_f64() * 1000.0;
                        let prerendered = if settle_frame && has_comp {
                            Some(render_settled_plan_compositor(
                                &mut win,
                                &gpu,
                                &mut renderer,
                                &mut target_format,
                                &mut surface,
                                &mut in_flight,
                                &wake,
                                k,
                                shot.at,
                                step,
                                update_ms,
                                (wp, hp),
                                transparent,
                                &mut settle_summary,
                            ))
                        } else {
                            sync_srgb_blend(&gpu.device, &mut renderer, win.app.rt_mut(), &mut target_format, &mut surface);
                            if surface.as_ref().is_some_and(|s| s.wp != wp || s.hp != hp || s.format != target_format) {
                                surface = None;
                            }
                            None
                        };
                        let surf = surface.get_or_insert_with(|| GpuSurface::new(&gpu.device, wp, hp, target_format, transparent));
                        let px = render_and_maybe_readback(
                            &mut win, &gpu, &mut renderer, surf, &mut in_flight, has_comp, step, update_ms, shot.scale, is_capture, prerendered,
                        )
                        .map_err(|e| shot_start_err(shot.index, &e))?;
                        if is_capture {
                            final_px = px;
                        }
                    }
                }

                let mut px = final_px.ok_or_else(|| shot_start_err(shot.index, &"missing readback frame"))?;
                if args.chrome_overlay
                    && let Some(lights) = win.app.rt().headless_chrome_current().traffic_light_rects_in(size.0, crate::labels::rtl())
                {
                    paint_traffic_lights(&mut px, wp, hp, shot.scale, &lights);
                    report_traffic_light_overlaps(win.app.rt(), &lights);
                }
                cached = Some(CachedFrame { stage: stage_key, frame: shot.target_frame, settled: shot.settle, wp, hp, px });
            }

            let Some(frame) = cached.as_ref() else {
                return Err(shot_start_err(shot.index, &"missing cached frame"));
            };

            let rect = resolve_crop_rect(win.app.rt(), shot, (frame.wp, frame.hp))
                .map_err(|e| shot_start_err(shot.index, &e))?;
            let out_path = normalize_out_path(&shot.out);
            match rect {
                Some(r) => {
                    let cropped = crop::crop(&frame.px, frame.wp, r);
                    writer.set_size((r[2], r[3]));
                    writer.png(out_path, cropped).map_err(StartError::Headless)?;
                }
                None => {
                    writer.set_size((frame.wp, frame.hp));
                    writer.png(out_path, frame.px.clone()).map_err(StartError::Headless)?;
                }
            }
        }

        win.app.rt_mut().interaction_flush();
        writer.finish().map_err(StartError::Headless)?;
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();

        if let Some(last) = shots.last() {
            let last_size = resolve_shot_size(&mut win, last.sizing, base).unwrap_or(default_size);
            crate::tooling::headless_run::publish(crate::tooling::headless_run::HeadlessRun::from_parts(
                None,
                Vec::new(),
                last.scale,
                last.fps,
                last_size,
                0.0,
                total_frames_stepped,
                last.at,
                None,
                Default::default(),
            ));
        }

        report_summary(&mut win, &gpu, &settle_summary, shots.len(), wall);
        Ok(())
    })();
    super::windows::quit::shutdown_hosted_windows(
        vec![win],
        &init_args,
        default_scale,
        default_dark,
        wake,
    );
    result
}

#[doc(hidden)] pub fn init_gpu_and_renderer(
    win: &mut HostedWindow,
    target_format: rune_gpu::TextureFormat,
) -> Result<(Arc<Gpu>, Renderer), StartError> {
    let features = win.app.compositor_features();
    match win.initial_gpu.take() {
        Some(gpu) => {
            if gpu.is_lost() {
                return Err(StartError::Headless(
                    "the provided GPU device was lost before headless rendering started".into(),
                ));
            }
            let renderer = Renderer::try_new_classified(&gpu.device, target_format)
                .map_err(|e| StartError::Headless(e.message))?;
            Ok((gpu, renderer))
        }
        None => {
            Gpu::for_headless_setup(features, |gpu| {
                Renderer::try_new_classified(&gpu.device, target_format)
                    .map_err(crate::render::SurfaceSetupError::from_shader)
            })
            .map_err(|e| StartError::Headless(e.message))
        }
    }
}

#[doc(hidden)] pub fn report_summary(
    win: &mut HostedWindow,
    gpu: &Gpu,
    settle_summary: &SettleSummary,
    shot_count: usize,
    wall: crate::time::Instant,
) {
    if let Some(line) = settle_summary.timeout_summary_line() {
        eprintln!("{line}");
    }
    if let Some(summary) = win.app.compositor_summary(&gpu.device) {
        eprintln!("{summary}");
    }
    for url in win.app.rt_mut().host.take_url_requests() {
        eprintln!("rune: open_url {url} (headless: not opened)");
    }
    for req in win.app.rt_mut().host.take_path_requests() {
        eprintln!("rune: {} {} (headless: not opened)", req.action.verb(), req.path.display());
    }
    for path in win.app.rt_mut().host.take_quick_look_requests() {
        eprintln!("rune: quick_look_path {} (headless: not previewed)", path.display());
    }
    for req in win.app.rt_mut().host.take_open_with_requests() {
        let paths: Vec<_> = req.paths.iter().map(|p| p.display().to_string()).collect();
        eprintln!(
            "rune: open_paths_with {} [{}] (headless: not opened)",
            req.application.display(),
            paths.join(", "),
        );
    }
    let elapsed = wall.elapsed().as_secs_f64();
    let plural = if shot_count == 1 { "" } else { "s" };
    eprintln!("rune: wrote {shot_count} plan shot{plural} in {elapsed:.2} s wall");
}

/// `shot #{index}: {e}` as a headless start error, outlined so the per-shot loop stays small.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn shot_start_err(index: usize, e: &dyn std::fmt::Display) -> StartError {
    StartError::Headless(format!("shot #{index}: {e}"))
}

#[doc(hidden)] pub fn validate_stories(win: &mut HostedWindow, shots: &[ResolvedShot]) -> Result<(), String> {
    let mut err = None;
    win.app.with_driver(&mut |_, driver| {
        let Some(pg) = driver.playground() else {
            err = Some("--plan requires an enabled App::playground".to_owned());
            return;
        };
        for shot in shots {
            if let Err(msg) = pg.check_story(&shot.story, shot.variant.as_deref()) {
                err = Some(format!("shot #{}: {msg}", shot.index));
                return;
            }
        }
    });
    match err {
        Some(msg) => Err(msg),
        None => Ok(()),
    }
}

#[doc(hidden)] pub fn resolve_shot_size(win: &mut HostedWindow, sizing: ShotSizing, base: BaselineDefaults) -> Result<(f32, f32), StartError> {
    let stage = match sizing {
        ShotSizing::Window(size) => return Ok(size),
        ShotSizing::Stage(stage) => stage,
        ShotSizing::Default => match base.stage {
            Some(stage) => stage,
            None => return Ok(base.size),
        },
    };
    let mut out = None;
    win.app.with_driver(&mut |_, driver| {
        out = driver.playground().map(|p| p.window_size_for_stage(stage));
    });
    out.ok_or_else(|| StartError::Headless("--plan requires an enabled App::playground".into()))
}

#[doc(hidden)] pub fn apply_shot_host_state(
    win: &mut HostedWindow,
    shot: &ResolvedShot,
    size: (f32, f32),
    base_time_scale: f32,
) -> Result<(), String> {
    let mut result = Ok(());
    win.app.with_driver(&mut |rt, driver| {
        rt.set_system_dark(shot.dark);
        rt.set_system_reduced_motion(shot.reduce_motion);
        rt.set_system_reduced_transparency(shot.reduce_transparency);
        rt.set_system_increased_contrast(shot.increase_contrast);
        rt.set_system_text_scale(shot.text_scale);
        rt.set_viewport(size, shot.scale);
        result = rt.prepare_plan_shot(driver, &shot.story, shot.variant.as_deref());
        rt.time_scale = base_time_scale;
    });
    win.size = size;
    result
}

#[doc(hidden)] pub fn settle_shot_frame(
    win: &mut HostedWindow,
    wake: &HeadlessWake,
    k: usize,
    real_t: f64,
    has_comp: bool,
    summary: &mut SettleSummary,
) {
    win.app.settle_layout_passes(SETTLE_PASSES);
    if has_comp {
        return;
    }
    let Some(timeout) = win.app.settle_ready_timeout() else { return };
    let mut animating = false;
    summary.record(settle::wait_settle_ready_app(
        win.app.as_mut(),
        &win.shortcuts,
        &mut win.menus,
        wake,
        k,
        real_t,
        timeout,
        &mut animating,
    ));
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn render_settled_plan_compositor(
    win: &mut HostedWindow,
    gpu: &Gpu,
    renderer: &mut Renderer,
    target_format: &mut rune_gpu::TextureFormat,
    surface: &mut Option<GpuSurface>,
    in_flight: &mut crate::tooling::record::InFlight,
    wake: &HeadlessWake,
    k: usize,
    real_t: f64,
    step: f64,
    update_ms: f64,
    dims: (u32, u32),
    transparent: bool,
    summary: &mut SettleSummary,
) -> rune_gpu::CommandEncoder {
    let encode_pass = |win: &mut HostedWindow,
                       renderer: &mut Renderer,
                       target_format: &mut rune_gpu::TextureFormat,
                       surface: &mut Option<GpuSurface>,
                       dt: f64,
                       pass_update_ms: f64|
     -> rune_gpu::CommandEncoder {
        sync_srgb_blend(&gpu.device, renderer, win.app.rt_mut(), target_format, surface);
        if surface.as_ref().is_some_and(|s| s.wp != dims.0 || s.hp != dims.1 || s.format != *target_format) {
            *surface = None;
        }
        let surf = surface.get_or_insert_with(|| GpuSurface::new(&gpu.device, dims.0, dims.1, *target_format, transparent));
        prepare_gpu_resources(renderer, gpu, win.app.rt_mut(), dims, false);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let view = surf.alpha.as_ref().map_or(&surf.target.view, |a| &a.view);
        let _comp_animating = win.app.render_compositor(HeadlessRenderArgs {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: view,
            format: surf.format,
            size: dims,
            dt,
            update_ms: pass_update_ms,
            ui: renderer,
        });
        encoder
    };
    let ready_timeout = win.app.settle_ready_timeout();
    let has_timeout = ready_timeout.is_some();
    let ready_before_pass = win.app.is_settle_ready();
    let mut encoder = encode_pass(win, renderer, target_format, surface, step, update_ms);
    let (settled, mut ready_now, mut local_work) =
        settle::compositor_pass_settled(win.app.as_mut(), ready_before_pass);
    if settled {
        if has_timeout {
            summary.record(SettleReadyOutcome { ready: true, timed_out: false, wait_ms: 0.0 });
        }
        return encoder;
    }
    let start = crate::time::now();
    let timeout = ready_timeout.unwrap_or(settle::DEFAULT_COMPOSITOR_SETTLE_TIMEOUT);
    let deadline = start.checked_add(timeout);
    let mut extra_passes = 0usize;
    let mut animating = false;
    loop {
        let timed_out = deadline.is_some_and(|d| crate::time::now() >= d);
        let cap_hit = (ready_now || deadline.is_none()) && extra_passes >= settle::MAX_COMPOSITOR_SETTLE_PASSES;
        if timed_out || cap_hit {
            if let Some(outcome) =
                settle::finish_compositor_settle_stop(has_timeout, ready_now, k, real_t, start)
            {
                summary.record(outcome);
            }
            return encoder;
        }
        extra_passes += 1;
        let submission = renderer.submit(&gpu.queue, encoder);
        in_flight.push(submission);
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();
        in_flight.clear();
        if !local_work && !ready_now {
            settle::wait_for_settle_wake(wake, deadline);
        }
        let ready_before = settle::pump_compositor_runtime(
            win.app.as_mut(),
            &win.shortcuts,
            &mut win.menus,
            &mut animating,
        );
        win.app.open_popup_headless();
        encoder = encode_pass(win, renderer, target_format, surface, 0.0, 0.0);
        let status = settle::compositor_pass_settled(win.app.as_mut(), ready_before);
        if status.0 {
            if has_timeout {
                summary.record(SettleReadyOutcome {
                    ready: true,
                    timed_out: false,
                    wait_ms: start.elapsed().as_secs_f64() * 1000.0,
                });
            }
            return encoder;
        }
        ready_now = status.1;
        local_work = status.2;
    }
}

#[doc(hidden)] pub fn sync_srgb_blend(
    device: &rune_gpu::Device,
    renderer: &mut Renderer,
    rt: &mut crate::runtime::RuntimeCore,
    target_format: &mut rune_gpu::TextureFormat,
    surface: &mut Option<GpuSurface>,
) {
    let rt_srgb = rt.srgb_blend();
    if renderer.srgb_blend() == rt_srgb {
        return;
    }
    *target_format = if rt_srgb { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
    crate::window::rebuild_renderer_core(device, renderer, *target_format, rt);
    *surface = None;
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn render_and_maybe_readback(
    win: &mut HostedWindow,
    gpu: &Gpu,
    renderer: &mut Renderer,
    surf: &mut GpuSurface,
    in_flight: &mut crate::tooling::record::InFlight,
    has_comp: bool,
    step: f64,
    update_ms: f64,
    scale: f32,
    read_pixels: bool,
    prerendered: Option<rune_gpu::CommandEncoder>,
) -> Result<Option<Vec<u8>>, String> {
    let (wp, hp) = (surf.wp, surf.hp);
    let view = surf.alpha.as_ref().map_or(&surf.target.view, |a| &a.view);
    let mut encoder = match prerendered {
        Some(encoder) => encoder,
        None => {
            prepare_gpu_resources(renderer, gpu, win.app.rt_mut(), (wp, hp), false);
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            if has_comp {
                let _comp_animating = win.app.render_compositor(HeadlessRenderArgs {
                    device: &gpu.device,
                    queue: &gpu.queue,
                    encoder: &mut encoder,
                    target: view,
                    format: surf.format,
                    size: (wp, hp),
                    dt: step,
                    update_ms,
                    ui: renderer,
                });
            } else {
                let rt = win.app.rt_mut();
                let clear = rt.clear_color_for([wp as f32, hp as f32]);
                draw_ui(renderer, gpu, &mut encoder, view, rt, (wp, hp), clear);
            }
            encoder
        }
    };
    let captures = win.app.rt_mut().take_frame_captures();
    let pending_capture = if !captures.is_empty() {
        let src_texture = surf.alpha.as_ref().map_or(surf.target.texture(), |a| a.texture());
        crate::frame::capture::encode_gpu_captures(
            &gpu.device,
            &mut encoder,
            src_texture,
            true,
            surf.format,
            renderer.srgb_blend(),
            (wp, hp),
            scale,
            captures,
            &mut |id, res| win.app.rt_mut().answer_frame_capture(id, res),
        )
    } else {
        None
    };
    if let Some(alpha) = &surf.alpha {
        alpha.draw(&mut encoder, &surf.target.view);
    }
    if read_pixels {
        let _drained = surf.readback.try_make_room(&gpu.device)?;
        surf.readback.copy(&mut encoder, &surf.target, ());
    }
    let submission = renderer.submit(&gpu.queue, encoder);
    in_flight.push(submission);
    if read_pixels {
        surf.readback.submitted();
    }
    if let Some(batch) = pending_capture {
        for (id, res) in batch.finish_blocking(&gpu.device) {
            win.app.rt_mut().answer_frame_capture(id, res);
        }
    }
    let rt = win.app.rt_mut();
    for id in rt.take_after_presented() {
        rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
    }
    if read_pixels {
        let mut done = surf.readback.try_finish(&gpu.device)?;
        in_flight.clear();
        Ok(done.pop().map(|(_, px)| px))
    } else {
        in_flight.pace(&gpu.device);
        Ok(None)
    }
}

#[doc(hidden)] pub fn resolve_crop_rect(
    rt: &crate::runtime::RuntimeCore,
    shot: &ResolvedShot,
    size_px: (u32, u32),
) -> Result<Option<[u32; 4]>, String> {
    match &shot.crop {
        None => crop::snap_rect_for(rt, true, shot.whole_window, None, shot.scale, size_px),
        Some(PlanCrop::Key(key)) => {
            crop::snap_rect_for(rt, true, shot.whole_window, Some(key), shot.scale, size_px)
        }
        Some(PlanCrop::Rect(rect)) => {
            let base = if shot.whole_window {
                [0, 0, size_px.0, size_px.1]
            } else {
                crop::snap_rect_for(rt, true, false, None, shot.scale, size_px)?
                    .unwrap_or([0, 0, size_px.0, size_px.1])
            };
            let rel = strip::crops_px(&[*rect], shot.scale, (base[2], base[3]))?;
            let Some(&r) = rel.first() else { return Ok(None) };
            Ok(Some([base[0] + r[0], base[1] + r[1], r[2], r[3]]))
        }
    }
}

//! Offscreen deterministic frame loop, timeline resolution and `--chrome` traffic-light checks.

use std::sync::Arc;

use crate::render::{Gpu, Renderer};
use crate::time::Instant;

use super::*;

#[path = "headless/app.rs"] mod app;
#[path = "headless/capture.rs"] mod capture;
#[path = "headless/clip.rs"] mod clip;
#[path = "headless/chrome.rs"] mod chrome;
#[path = "headless/frame.rs"] mod frame;
#[path = "headless/gpu_sink.rs"] mod gpu_sink;
#[path = "headless/hdr_encode.rs"] pub(super) mod hdr_encode;
#[cfg(not(target_arch = "wasm32"))] #[path = "headless/inspect.rs"] mod inspect;
#[cfg(not(target_arch = "wasm32"))] #[path = "headless/overlay.rs"] mod overlay;
#[path = "headless/plan.rs"] mod plan;
#[path = "headless/rgba.rs"] mod rgba;
#[path = "headless/shared.rs"] mod shared;
#[path = "headless/shutter.rs"] mod shutter;
#[path = "headless/stepper.rs"] mod stepper;
#[path = "headless/timeline.rs"] mod timeline;
#[path = "headless/timings.rs"] mod timings;
#[path = "headless/windows.rs"] mod windows;
pub use rgba::{HeadlessPixelFormat, HeadlessStepperConfig, LinearRgbaFrame, RgbaFrame};
pub use shutter::{DEFAULT_SHUTTER_ANGLE, MAX_SHUTTER_SAMPLES, Shutter};
pub use stepper::HeadlessStepper;
pub use timings::{PassTimings, RenderPassTiming};
#[cfg(test)]
use app::HeadlessApp;
use capture::{OutputSink, rebind_capture_target, report_run_summary, resize_capture_target};
pub(super) use chrome::paint_traffic_lights;
#[cfg(test)]
pub(super) use chrome::traffic_light_overlaps;
use chrome::report_traffic_light_overlaps;
use frame::{HeadlessFrame, HeadlessLoop};
pub(crate) use timeline::Timeline;
#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", debug_assertions, test)))] pub(crate) use overlay::headless_overlay_standalone;
pub(crate) use windows::{HostedWindow, OpenedGuard};
use windows::{WindowPool, await_key_in_pool, fire_in_pool};

#[cfg(test)]
pub(crate) use crate::render::surface_alpha::straight_alpha;

#[derive(Clone, Default)]
pub(crate) struct HeadlessWake(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

impl HeadlessWake {
    pub(super) fn waker(&self) -> crate::runtime::Waker {
        let inner = self.0.clone();
        Arc::new(move || {
            let (lock, cvar) = &*inner;
            let Ok(mut notified) = lock.lock() else { return };
            *notified = true;
            drop(notified);
            cvar.notify_one();
        })
    }

    /// Waits up to `dur` for a wake notification, returning `true` when woken by a
    /// notification (including one already pending) and `false` on timeout or a zero wait
    /// with no pending notification.
    pub(super) fn wait_timeout(&self, dur: std::time::Duration) -> bool {
        let (lock, cvar) = &*self.0;
        let Ok(mut notified) = lock.lock() else { return false };
        if *notified {
            *notified = false;
            return true;
        }
        if dur.is_zero() {
            return false;
        }
        let Ok((mut guard, _)) = cvar.wait_timeout(notified, dur) else { return false };
        std::mem::replace(&mut *guard, false)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn wait_indefinitely(&self) {
        let (lock, cvar) = &*self.0;
        let Ok(mut notified) = lock.lock() else { return };
        while !*notified {
            let Ok(guard) = cvar.wait(notified) else { return };
            notified = guard;
        }
        *notified = false;
    }
}

fn wait_for_profiler() -> Instant {
    // RUNE_HEADLESS_WAIT=SECS holds the run before it starts, so a sampling profiler can attach.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(wait) = rune_core::env::var("RUNE_HEADLESS_WAIT").and_then(|s| s.parse::<f64>().ok()).and_then(|secs| std::time::Duration::try_from_secs_f64(secs).ok()) {
        std::thread::sleep(wait);
    }
    crate::time::now()
}

fn try_headless_multi(main: crate::AnyWindowSpec, windows: Vec<crate::AnyWindowSpec>, args: Args, accessory: bool) -> Result<(), StartError> {
    let script = try_read_script(&args).map_err(StartError::Headless)?;
    let displays = try_desktop(&args, script.as_ref()).map_err(StartError::Headless)?.displays();
    crate::window::displays::reset();
    crate::window::displays::remember(&displays);
    headless_window(std::iter::once(main).chain(windows).collect(), &displays, args, crate::RunOptions { accessory })
}

pub fn headless<S: 'static>(app: crate::app::App<S>, args: Args) {
    #[cfg(test)]
    if let Err(error) = try_headless(app, args) {
        panic!("{}", error.message());
    }
    #[cfg(not(test))]
    finish_start(try_headless(app, args));
}

/// `headless`, returning the error when argument/script/scene parsing or GPU/renderer setup fails,
/// when a window whose own arguments aren't headless can't open, or when `--html` fails to write.
pub(crate) fn try_headless<S: 'static>(mut app: crate::app::App<S>, args: Args) -> Result<(), StartError> {
    crate::render::discard_prewarm();
    let _opened = OpenedGuard::new();
    if app.windows.is_empty() && !app.has_pending_headless_overlays() && args.desktop.is_none() {
        let scale = args.scale.unwrap_or(2.0);
        let script = try_read_script(&args).map_err(StartError::Headless)?;
        let displays = try_desktop(&args, script.as_ref()).map_err(StartError::Headless)?.displays();
        crate::window::displays::reset();
        crate::window::displays::remember(&displays);
        if args.list_windows {
            if args.scene.is_some() {
                let main = crate::WindowSpec::from_app("main", app).into();
                return list_windows_with_scene(vec![main], &args, scale);
            }
            println!("main");
            return Ok(());
        }
        let options = app.window_options.clone();
        return headless_window_spec_keyed("main".into(), app, options, None, false, args, scale);
    }
    let windows = std::mem::take(&mut app.windows);
    let accessory = app.accessory;
    let main = crate::WindowSpec::from_app("main", app).into();
    try_headless_multi(main, windows, args, accessory)
}

pub(crate) fn headless_window_spec_keyed<S: 'static>(
    key: String,
    mut app: crate::app::App<S>,
    options: crate::WindowOptions,
    handle: Option<crate::WindowHandle>,
    secondary: bool,
    args: Args,
    scale: f32,
) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    let target_is_self = args.window.as_deref().is_none_or(|k| k == key);
    if target_is_self {
        if let Some((w, h)) = options.physical_size {
            app.spec.size = (w as f32 / scale, h as f32 / scale);
        }
        if args.html.is_some() {
            return crate::tooling::html::export(app, &key, &args);
        }
        if super::discovery::list(&mut app, &args).map_err(StartError::Headless)? { return Ok(()); }
        if args.plan.is_some() { return plan::run(key, app, options, handle, secondary, args, scale); }
        #[cfg(feature = "hot")]
        if args.snap_on_patch.is_some() {
            return crate::hot::snap_window(app, args).map_err(StartError::Headless);
        }
    } else if args.html.is_some() || args.list_scenes || args.list_stories.is_some() || args.plan.is_some() {
        return Err(StartError::Headless(format!("no window {:?}; use --list-windows", args.window.as_deref().unwrap_or(""))));
    }
    let initial_size = args.size.unwrap_or(app.spec.size);
    run_headless_pool(args, scale, initial_size, move |args, scale, dark, wake| {
        Ok(vec![HostedWindow::from_app(key, app, options, handle, secondary, args, target_is_self, true, scale, dark, wake)?])
    })
}

/// Runs a headless session with one or more initial windows when `--window KEY` is waiting for
/// a window opened dynamically via `rune::open_window`.
pub(crate) fn run_headless_windows(windows: Vec<crate::AnyWindowSpec>, args: Args, scale: f32) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    if args.html.is_some() || args.list_scenes || args.list_stories.is_some() || args.plan.is_some() {
        return Err(StartError::Headless(format!("no window {:?}; use --list-windows", args.window.as_deref().unwrap_or(""))));
    }
    let initial_size = args.size.unwrap_or((800.0, 600.0));
    run_headless_pool(args, scale, initial_size, move |args, scale, dark, wake| {
        windows
            .into_iter()
            .enumerate()
            .map(|(i, w)| w.into_headless(args, false, i == 0, scale, dark, wake.clone()))
            .collect()
    })
}

/// Runs a headless session hosting all initial windows together when one or more windows share
/// app state `S`, selecting `selected_index` as the capture target.
pub(crate) fn run_headless_windows_selected(
    windows: Vec<crate::AnyWindowSpec>,
    selected_index: usize,
    args: Args,
    scale: f32,
) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    let initial_size = args.size.unwrap_or((800.0, 600.0));
    let scene_index = if windows.get(selected_index).is_some_and(crate::AnyWindowSpec::is_shared) {
        0
    } else {
        selected_index
    };
    run_headless_pool(args, scale, initial_size, move |args, scale, dark, wake| {
        windows
            .into_iter()
            .enumerate()
            .map(|(i, w)| {
                w.into_headless(args, i == selected_index, i == scene_index, scale, dark, wake.clone())
            })
            .collect()
    })
}

/// Lists static window keys plus any windows opened by `--scene` on window 0.
pub(crate) fn list_windows_with_scene(windows: Vec<crate::AnyWindowSpec>, args: &Args, scale: f32) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    let source = try_read_script(args).map_err(StartError::Headless)?;
    let desktop = try_desktop(args, source.as_ref()).map_err(StartError::Headless)?;
    let dark = args.theme.as_deref() != Some("light");
    let wake = HeadlessWake::default();
    let hosted: Vec<HostedWindow> = windows
        .into_iter()
        .enumerate()
        .map(|(i, w)| w.into_headless(args, false, i == 0, scale, dark, wake.clone()))
        .collect::<Result<_, _>>()?;
    let pool = WindowPool::new(hosted, args, &desktop, scale, dark, wake)?;
    for w in &pool.windows {
        println!("{}", w.key);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn headless_configured<S: 'static>(app: crate::app::App<S>, args: Args, transparent: bool) {
    let options = crate::WindowOptions { transparent, ..app.window_options.clone() };
    let scale = args.scale.unwrap_or(2.0);
    if let Err(error) = headless_window_spec_keyed("main".into(), app, options, None, false, args, scale) {
        panic!("{}", error.message());
    }
}

fn publish_run(args: &Args, script: &[Ev], timeline: &Timeline, scale: f32, size: (f32, f32)) {
    crate::tooling::headless_run::publish(crate::tooling::headless_run::HeadlessRun {
        script: args.script.clone(),
        events: script.iter().map(Ev::public).collect(),
        scale,
        fps: timeline.fps,
        size,
        start: timeline.start_frame as f64 * timeline.dt,
        frames: timeline.frames,
        end: timeline.last_frame as f64 * timeline.dt,
        desktop: None,
        windows: Default::default(),
    });
}

fn dims_px(size: (f32, f32), scale: f32) -> (u32, u32) {
    (((size.0 * scale).round() as u32).max(1), ((size.1 * scale).round() as u32).max(1))
}

fn run_headless_pool(
    args: Args,
    scale: f32,
    fallback_size: (f32, f32),
    build_initial: impl FnOnce(&Args, f32, bool, HeadlessWake) -> Result<Vec<HostedWindow>, StartError>,
) -> Result<(), StartError> {
    if args.headless_inspect_socket() {
        #[cfg(not(target_arch = "wasm32"))]
        return inspect::run(args, scale, build_initial);
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (scale, fallback_size, build_initial);
            return Err(StartError::Headless(
                super::inspect_socket::UNSUPPORTED_PLATFORM_ERROR.into(),
            ));
        }
    }
    let launched = wait_for_profiler();
    #[cfg(all(windows, feature = "frame-profile"))]
    let _ = crate::frame::host_clock::cycles_per_ns();
    crate::tooling::interaction::gate::headless();
    let source = try_read_script(&args).map_err(StartError::Headless)?;
    let script = source.as_ref().map(try_load_script).transpose().map_err(StartError::Headless)?.unwrap_or_default();
    let timeline = Timeline::of(&args, &script).map_err(StartError::Headless)?;
    let dark = args.theme.as_deref() != Some("light");
    if let Some(path) = &args.video {
        let container = crate::tooling::record::Container::of(path).map_err(StartError::Headless)?;
        crate::tooling::record::VideoConfig::from_args(&args, false, Default::default())
            .validate_for(container)
            .map_err(StartError::Headless)?;
    }
    publish_run(&args, &script, &timeline, scale, fallback_size);

    let desktop = try_desktop(&args, source.as_ref()).map_err(StartError::Headless)?;
    let wake = HeadlessWake::default();
    let initial = build_initial(&args, scale, dark, wake.clone())?;
    let state_ms = launched.elapsed().as_secs_f64() * 1000.0;
    let mut pool = WindowPool::new(initial, &args, &desktop, scale, dark, wake.clone())?;
    let runtime_ms = launched.elapsed().as_secs_f64() * 1000.0 - state_ms;

    let size = pool.capture.map_or(fallback_size, |i| pool.windows[i].size);
    if size != fallback_size {
        publish_run(&args, &script, &timeline, scale, size);
    }
    let (wp, hp) = dims_px(size, scale);
    let writer = crate::tooling::record::Writer::new((wp, hp));

    let Timeline { fps, dt, start_frame, frames, snap_frame, ref tree_frames, last_frame } = timeline;
    let t0 = crate::time::now();
    let features = pool.compositor_features();
    let gpu_sink = pool.take_gpu_frame_sink()
        .map(|s| gpu_sink::GpuSinkDriver::try_new(s, crate::tooling::record::DEPTH))
        .transpose().map_err(StartError::Headless)?;
    let cap_win = pool.capture.map(|i| &pool.windows[i]);
    let transparent = cap_win.is_some_and(|w| w.transparent);
    let plan = gpu_sink::resolve_driver_plan(gpu_sink.as_ref(), cap_win.is_none_or(|w| w.app.rt().srgb_blend()));
    let (target_format, srgb_blend) = (plan.render_format, plan.srgb_blend);
    let (gpu, mut renderer) = match pool.take_initial_gpu() {
        Some(gpu) => {
            if gpu.is_lost() {
                return Err(StartError::Headless("the provided GPU device was lost before headless rendering started".into()));
            }
            let renderer = Renderer::try_new_classified(&gpu.device, target_format)
                .map_err(|e| StartError::Headless(e.message))?;
            (gpu, renderer)
        }
        None => {
            let (gpu, renderer) = Gpu::for_headless_setup(features, |gpu| {
                Renderer::try_new_classified(&gpu.device, target_format).map_err(crate::render::SurfaceSetupError::from_shader)
            }).map_err(|e| StartError::Headless(e.message))?;
            (Arc::new(gpu), renderer)
        }
    };
    renderer.attach_gpu(&gpu);
    renderer.set_srgb_blend(srgb_blend);
    if let Some(cap) = pool.capture {
        let rt = pool.windows[cap].app.rt_mut();
        rt.set_srgb_blend(srgb_blend);
        renderer.attach_text(&mut rt.text.atlas);
    }
    let target = gpu_sink::make_initial_target(&gpu.device, wp, hp, plan, &args);
    let alpha = transparent.then(|| crate::render::surface_alpha::AlphaSurface::new(&gpu.device, target_format, (wp, hp)));
    let overlay = if args.keys.is_some() || args.pointer {
        let mut ov = crate::input::keycaps::Overlay::try_new(size, scale, args.keys, args.keys_theme, args.pointer)
            .map_err(StartError::Headless)?;
        ov.set_srgb_blend(srgb_blend);
        let mut ui = Renderer::try_new(&gpu.device, target_format).map_err(StartError::Headless)?;
        ui.set_srgb_blend(srgb_blend);
        Some((ov, ui))
    } else {
        None
    };
    let init_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let gate_out = std::env::var_os("RUNE_MOTION_GATE").map(std::path::PathBuf::from);
    let (mut reports, trace, gate, limits, has_comp) = if let Some(cap) = pool.capture {
        let w = &mut pool.windows[cap];
        let mut reports = crate::frame::encoded::FrameReports::with_observability(
            w.on_frame_encoded.take(),
            w.observability.wants_stages(),
            w.observability.observation_slot(),
            Some(&w.key),
        );
        reports.set_refresh(Some(fps));
        let trace = args.trace.as_ref().map(|p| -> Result<Trace, String> {
            let mut trace = Trace::try_open(p, w.size, fps, scale)?;
            trace.all = args.trace_all;
            Ok(trace)
        }).transpose().map_err(StartError::Headless)?;
        w.app.rt_mut().frame.enable_trace_channels(trace.is_some());
        w.app.rt_mut().scene.store_mut().audit_retargets(trace.is_some());
        let gate = gate_out.as_ref().map(|_| w.app.new_gate(fps));
        (reports, trace, gate, w.limits, w.app.has_compositor())
    } else {
        let mut reports = crate::frame::encoded::FrameReports::default();
        reports.set_refresh(Some(fps));
        (reports, None, None, ((0.0, 0.0), None), false)
    };
    let _ = &mut reports;
    let mut bound_capture = pool.capture;

    let crops_px = strip::crops_px(&args.crops, scale, (wp, hp)).map_err(StartError::Headless)?;
    let gap = (4.0 * scale) as u32;
    let wall = crate::time::now();
    let mut next_ev = 0;
    let has_video = args.video.is_some();
    let pending_sink = pool.take_frame_sink();
    let has_sink = pending_sink.is_some();
    let clip_crop = std::cell::Cell::new(None::<[u32; 4]>);
    let snap_crop = std::cell::Cell::new(None::<[u32; 4]>);
    let cpu_boot = std::cell::RefCell::new(args.cpu_boot.clone().map(|dir| {
        crate::render::cpu_boot::tool::Tool::new(dir, args.cpu_boot_threads, gpu.adapter.get_info().vendor)
    }));
    let mut sink = OutputSink {
        args: &args,
        scale,
        start_frame,
        gap,
        writer,
        pending_sink,
        strip: Vec::new(),
        strip_size: None,
        video_size: None,
        crops_px,
        frames_written: 0,
        snap_crop: &snap_crop,
        clip_crop: &clip_crop,
        cpu_boot: &cpu_boot,
    };

    let mut state = HeadlessLoop {
        launched,
        state_ms,
        runtime_ms,
        init_ms,
        args: &args,
        dark,
        scale,
        size,
        wp,
        hp,
        limits,
        has_comp,
        has_video,
        has_sink,
        start_frame,
        frames,
        snap_frame,
        tree_frames: tree_frames.clone(),
        dt, virtual_clock_s: 0.0, shutter_accum: shutter::ShutterAccumulator::new(),
        desktop: &desktop,
        gpu: &gpu,
        target_format,
        renderer,
        target,
        readback: None,
        gpu_sink,
        gpu_only_frames: 0,
        in_flight: crate::tooling::record::InFlight::new(crate::tooling::record::DEPTH),
        alpha,
        overlay,
        reports,
        trace,
        gate,
        frame_anim: None,
        // As on macOS, a frame change asked for while nothing moves waits a frame to start.
        idle: true,
        early_place: None,
        placed: None,
        wake,
        settle_outcome: None,
        settle_summary: frame::SettleSummary::default(),
        snap_crop: &snap_crop,
        clip_crop: &clip_crop,
        cpu_boot: &cpu_boot,
        crop_locked: false,
        loop_check: super::loop_check::Tally::default(),
        cpu_ms: Vec::new(),
        anim_ms: Vec::new(),
        rest_ms: Vec::new(),
        error: None,
        #[cfg(feature = "frame-profile")]
        profile: crate::frame::profile::Log::new(last_frame + 1),
    };

    if script.iter().find(|e| !matches!(e.kind, Kind::Mark(_) | Kind::SelectWindow(_))).is_some_and(|e| e.t <= 1e-9) {
        if let Some(p) = pool.drain_all(&args, &desktop, 0.0, None)? {
            state.early_place = Some(p);
        }
        for w in &mut pool.windows {
            if !w.finished() {
                w.app.frame(0.0);
                w.app.open_popup_headless();
            }
        }
        pool.drain_opened(&args, &desktop, Some(0), false)?;
    }

    let mut stop = clip::IdleStop::default();
    let mut last_rendered = 0;
    for k in 0..=last_frame {
        if pool.exited() { break; }
        let real_t = k as f64 * dt;
        #[cfg(not(target_arch = "wasm32"))]
        if args.realtime {
            pool.wait_realtime_frame(&args, &desktop, wall, real_t, k, &mut state.early_place)?;
            if pool.exited() { break; }
        }
        let mut frame_start = crate::time::now();
        let script_before = next_ev;
        #[cfg(feature = "frame-profile")]
        let events0 = next_ev;
        while next_ev < script.len() && script[next_ev].t <= real_t + 1e-9 {
            let e = &script[next_ev];
            next_ev += 1;
            if let Some(g) = state.gate.as_mut() && !matches!(e.kind, Kind::Mark(_) | Kind::AwaitKey { .. } | Kind::SelectWindow(_)) {
                g.input("script");
            }
            if let Kind::SelectWindow(key) = &e.kind {
                pool.select_window(key).map_err(StartError::Headless)?;
                continue;
            }
            if let Kind::AwaitKey { key, wait_s } = &e.kind {
                let waited = await_key_in_pool(&mut pool, &state.wake, &args, &desktop, real_t, k, key, *wait_s)?;
                if pool.exited() { break; }
                if waited {
                    frame_start = crate::time::now();
                }
                continue;
            }
            let (target_idx, (x, y)) = pool.resolve_script_target(e)
                .map_err(|msg| StartError::Headless(format!("script: {msg}")))?;
            match &e.kind {
                Kind::Mark(name) if args.realtime => {
                    use std::io::Write as _;
                    println!("rune-mark {name} {}", e.t);
                    std::io::stdout().flush().ok();
                }
                Kind::Mark(_) | Kind::SelectWindow(_) | Kind::AwaitKey { .. } => {}
                Kind::Reopen if !pool.quitting() => {
                    for w in &mut pool.windows {
                        if !w.finished() { w.app.run_reopen(); }
                    }
                }
                Kind::Reopen => {}
                Kind::Power(event) => for w in &mut pool.windows { if !w.finished() { w.app.run_power(*event); } },
                Kind::ClipboardChange => for w in &mut pool.windows { if !w.finished() { w.app.run_clipboard_change(); } },
                Kind::CloseRequest if !pool.quitting() => { pool.windows[target_idx].close_requested(); }
                Kind::CloseRequest => {}
                Kind::QuitRequest(reason) => {
                    pool.handle_quit_request(reason.unwrap_or(crate::QuitReason::User), real_t);
                    if pool.exited() { break; }
                }
                Kind::OpenUrl(url) => pool.windows[target_idx].app.run_open_url(url),
                Kind::OpenFiles(paths) => pool.windows[target_idx].app.run_open_files(paths),
                Kind::Service { message, input } => pool.windows[target_idx].app.run_service(message, input),
                Kind::Prefer(p) => pool.apply_prefs(LivePrefs::from_prefer(*p)),
                Kind::TextScale(s) => pool.apply_prefs(LivePrefs::from_text_scale(*s)),
                Kind::Shortcut(shortcut) => fire_in_pool(&pool, |w| w.shortcuts_core.fire(shortcut))
                    .map_err(|e| StartError::Headless(format!("script shortcut: {e}")))?,
                Kind::Menu(item) => fire_in_pool(&pool, |w| w.menus.fire(item))
                    .map_err(|e| StartError::Headless(format!("script menu: {e}")))?,
                Kind::PopupMenu(picked) => {
                    let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().popup_menu().is_some()).unwrap_or(target_idx);
                    pool.windows[i].app.resolve_popup(picked.as_deref())
                        .map_err(|e| StartError::Headless(format!("script pop-up menu: {e}")))?;
                }
                Kind::FileDialog(path) => {
                    let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().file_dialog().is_some()).unwrap_or(target_idx);
                    pool.windows[i].app.rt_mut().resolve_file_dialog(path.clone())
                        .map_err(|e| StartError::Headless(format!("script file dialog: {e}")))?;
                }
                Kind::FileDialogFiles(paths) => {
                    let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().file_dialog().is_some()).unwrap_or(target_idx);
                    pool.windows[i].app.rt_mut().resolve_file_dialog_files(Some(paths.clone()))
                        .map_err(|e| StartError::Headless(format!("script file dialog: {e}")))?;
                }
                Kind::UserPresence(res) => {
                    let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().user_presence().is_some()).unwrap_or(target_idx);
                    pool.windows[i].app.rt_mut().resolve_user_presence(res.clone())
                        .map_err(|e| StartError::Headless(format!("script user presence: {e}")))?;
                }
                &Kind::Resize(dw, dh) => {
                    let w = &mut pool.windows[target_idx];
                    eased_input::step_resize(w.app.rt_mut(), &mut w.resize_from, (dw, dh), scale);
                    w.size = w.app.rt().window_viewport();
                }
                kind => {
                    pool.windows[target_idx].app.script_input_at(kind, (x, y), e.t);
                }
            }
            if let Some((ov, _)) = state.overlay.as_mut() {
                feed_keycap_overlay(ov, e, x, y);
            }
            pool.drain_opened(&args, &desktop, Some(k), false)?;
        }

        // Frame 0 has drawn: a window runs `on_ready` after its first frame.
        let mut ran_ready = false;
        for i in 0..pool.windows.len() {
            let ready_now = match pool.windows[i].opened_on_frame {
                None => k == 1,
                Some(opened) => k == opened + 1,
            };
            if ready_now && pool.windows[i].on_ready.is_some() {
                pool.windows[i].run_on_ready();
                ran_ready = true;
            }
        }
        if ran_ready {
            pool.drain_opened(&args, &desktop, Some(k), false)?;
        }

        let mut requested_place = pool.drain_all(&args, &desktop, real_t, Some(k))?;
        if pool.exited() { break; }
        let mut bg = 0;
        while bg < pool.windows.len() {
            if pool.capture != Some(bg) {
                let step = if k == 0 || pool.windows[bg].opened_on_frame == Some(k) { 0.0 } else { dt };
                let quitting = pool.quitting();
                pool.windows[bg].step_background(step, real_t, scale, &desktop, quitting);
            }
            bg += 1;
        }
        if let Some(p) = pool.drain_all(&args, &desktop, real_t, Some(k))? {
            requested_place = Some(p);
        }
        if pool.exited() { break; }

        if let Some(cap) = pool.capture {
            if bound_capture != Some(cap) {
                rebind_capture_target(&mut state, &mut sink, &mut pool.windows[cap], &args, &script, &timeline, scale, fps, gate_out.as_ref())
                    .map_err(StartError::Headless)?;
                bound_capture = Some(cap);
            } else if pool.windows[cap].size != state.size {
                resize_capture_target(&mut state, &mut sink, &pool.windows[cap], scale)
                    .map_err(StartError::Headless)?;
            }
        }

        last_rendered = k;
        if let Some(cap) = pool.capture {
            let win = &mut pool.windows[cap];
            #[cfg(feature = "frame-profile")]
            let (alloc0, commits0, cpu0) = {
                crate::frame::profile::take();
                (procwatch::alloc::thread_allocations(), win.app.rt().stats.commits, crate::frame::profile::thread_cpu_mark())
            };
            if !shutter::try_run_shuttered_frame(
                &mut state, win, &mut sink, k, real_t, fps, frame_start, next_ev != script_before, &mut requested_place,
                #[cfg(feature = "frame-profile")] (alloc0, commits0, cpu0, next_ev - events0),
            ) {
                let frame_scope = win.observability.enter_frame(&mut state.reports);
                let saved_attempt = frame_scope.saved_attempt();
                let first_frame = k == 0 || win.opened_on_frame == Some(k);
                let mut deliver = |shot, frame| sink.deliver_frame(shot, frame);
                let mut host = HeadlessFrame {
                    state: &mut state, app: win.app.as_mut(), shared_core: &win.shared_core,
                    shortcuts: &win.shortcuts, menus: &mut win.menus, deliver: &mut deliver,
                    k, first_frame, real_t, frame_start, script_had_events: next_ev != script_before,
                    requested_place, want_pixels: false, first_pixels: false, encoded_stamp: None, frame_scope,
                    #[cfg(feature = "frame-profile")] fp_alloc0: alloc0,
                    #[cfg(feature = "frame-profile")] fp_commits0: commits0,
                    #[cfg(feature = "frame-profile")] fp_cpu0: cpu0,
                    #[cfg(feature = "frame-profile")] fp_events: next_ev - events0,
                };
                crate::frame::host_step::run(&mut host);
                state.reports.end_attempt(saved_attempt);
            }
            if let Some(err) = state.error.take() { return Err(StartError::Headless(err)); }
            win.limits = state.limits;
            win.frame_anim = state.frame_anim;
            win.idle = state.idle;
            win.placed = state.placed.clone();
            if pool.windows[cap].app.rt_mut().take_user_close_request() && !pool.quitting() {
                pool.windows[cap].close_requested();
            }
            if let Some(p) = pool.drain_all(&args, &desktop, real_t, Some(k))? {
                state.early_place = Some(p);
            }
            if pool.exited() { break; }
            // Catch up any visible non-capture window dirtied by the capture window mutating shared `S`.
            for _ in 0..4 {
                let mut stepped = false;
                let mut bg = 0;
                while bg < pool.windows.len() {
                    if pool.capture != Some(bg)
                        && !pool.windows[bg].finished()
                        && pool.windows[bg].visible()
                        && pool.windows[bg].app.rt().needs_commit()
                    {
                        let quitting = pool.quitting();
                        pool.windows[bg].step_background(0.0, real_t, scale, &desktop, quitting);
                        stepped = true;
                    }
                    bg += 1;
                }
                if !stepped {
                    break;
                }
                if let Some(p) = pool.drain_all(&args, &desktop, real_t, Some(k))? {
                    state.early_place = Some(p);
                }
                if pool.exited() { break; }
            }
            if pool.exited() { break; }
        } else if (k == snap_frame && (args.snap.is_some() || args.tree.is_some()))
            || tree_frames.iter().any(|&(f, _)| f == k)
        {
            return Err(StartError::Headless(pool.missing_window_error()));
        }
        let idle = !pool.cleanup_waiting() && pool.capture.is_some()
            && pool.windows.iter().filter(|w| !w.finished()).all(clip::window_idle);
        let can_stop = stop.frame(k, dt, idle, next_ev == script.len(), args.until_idle);
        // Explicit snapshots/tree checkpoints are obligations even if motion already stopped.
        let checkpoints_done = (args.at.is_none() && args.at_mark.is_none() || k >= snap_frame)
            && tree_frames.iter().all(|&(f, _)| k >= f);
        if can_stop && k >= start_frame && checkpoints_done { break; }
    }

    if pool.capture.is_none() {
        return Err(StartError::Headless(pool.missing_window_error()));
    }

    clip::finish_snapshot(&mut state, &mut pool, last_rendered).map_err(StartError::Headless)?;
    state.finish_readbacks(&mut sink).map_err(StartError::Headless)?;
    if let Some(driver) = state.gpu_sink.take() {
        driver.finish_all(&gpu.device).map_err(StartError::Headless)?;
    }
    for w in &mut pool.windows { w.app.rt_mut().interaction_flush(); }
    let written = sink.frames_written + state.gpu_only_frames;
    let video_started = sink.writer.has_video();
    if let Some(video) = sink.writer.finish().map_err(StartError::Headless)? {
        eprintln!("rune: wrote {} ({written} frames at {fps} fps)", video.display());
    }
    if args.video.is_some() && !video_started {
        return Err(StartError::Headless("--video captured no frames; check --start, --frames and the capture window's lifetime".into()));
    }
    rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()).ok();

    let pixel_size = clip_crop.get().map(|r| (r[2], r[3])).or(sink.video_size).or(sink.strip_size).unwrap_or((state.wp, state.hp));
    if let Some(p) = &args.strip {
        write_strip(p, &sink.strip, sink.strip_size.unwrap_or(pixel_size), &sink.crops_px, gap, args.cols).map_err(StartError::Headless)?;
    }
    clip::write(&args, &state, &script[..next_ev], pixel_size, written, stop.idle_at()).map_err(StartError::Headless)?;
    if let (Some(g), Some(p)) = (state.gate.take(), &gate_out) {
        crate::motion_gate::evidence("", &g.rec, Some(p.display().to_string()));
        let text: String = crate::motion_gate::check(&g.rec).iter().map(|f| format!("{f}\n")).collect();
        std::fs::write(p, text).map_err(|e| StartError::Headless(format!("{}: {e}", p.display())))?;
    }

    report_run_summary(&mut state, &mut pool, fps, frames, last_rendered, wall).map_err(StartError::CheckFailed)
}

/// A frame whose pixels are being read back, and where they go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shot {
    pub k: usize,
    pub dump: bool,
    pub video: bool,
    pub sink: bool,
    pub snap: bool,
}

/// Maximum sleep interval between element checks while a keyed script event waits (`wait_s`).
const AWAIT_KEY_POLL_STEP: std::time::Duration = std::time::Duration::from_millis(20);

/// Waits up to `wait_s` wall seconds for an element with `key` to exist, pumping zero-dt frames
/// with the clock stopped so queued updates and `poll` land deterministically. Checks `find`
/// rather than `find_shown` so an element that exists but is clipped or scrolled out of view
/// still reports its own visibility error in `script_point`. Returns `Ok(true)` if it waited,
/// `Ok(false)` if the element was already present.
#[cfg(test)]
fn await_key(
    app: &mut dyn HeadlessApp,
    wake: &HeadlessWake,
    mut pump: impl FnMut(&mut dyn HeadlessApp),
    key: &str,
    wait_s: f64,
) -> Result<bool, String> {
    if app.rt().find(key).is_some() {
        return Ok(false);
    }
    let deadline = script::wait_until(crate::time::now(), wait_s)?;
    loop {
        pump(app);
        if app.rt().find(key).is_some() {
            return Ok(true);
        }
        let remaining = deadline.saturating_duration_since(crate::time::now());
        if remaining.is_zero() {
            return Err(format!("no element with key {key:?} after {wait_s} s"));
        }
        wake.wait_timeout(remaining.min(AWAIT_KEY_POLL_STEP));
    }
}

/// Waits until `deadline` on the wall clock for a `--realtime` frame tick, waking early on
/// `wake` notifications to run `on_wake` (draining queued updates and requests) before waiting
/// out whatever time remains until `deadline`.
#[cfg(all(test, not(target_arch = "wasm32")))]
fn wait_realtime_tick(
    wake: &HeadlessWake,
    deadline: Instant,
    mut on_wake: impl FnMut(),
) {
    loop {
        let remaining = deadline.saturating_duration_since(crate::time::now());
        if remaining.is_zero() {
            break;
        }
        if wake.wait_timeout(remaining) {
            on_wake();
        }
    }
}

#[cfg(test)]
#[path = "headless/await_key_tests.rs"]
mod await_key_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/realtime_tests.rs"]
mod realtime_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/open_window_tests.rs"]
mod open_window_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/shared_window_tests.rs"]
mod shared_window_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/shared_window_local_tests.rs"]
mod shared_window_local_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/scene_window_tests.rs"]
mod scene_window_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/gpu_sink_tests.rs"]
mod gpu_sink_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/hdr_encode_tests.rs"]
mod hdr_encode_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/overlay_tests.rs"]
mod overlay_tests;
#[cfg(test)] #[path = "headless/stepper_tests.rs"] mod stepper_tests;

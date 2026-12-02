//! Offscreen deterministic frame loop, timeline resolution and `--chrome` traffic-light checks.

use std::sync::Arc;

use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;

use super::*;

#[path = "headless/app.rs"]
mod app;
#[path = "headless/capture.rs"]
mod capture;
#[path = "headless/frame.rs"]
mod frame;
#[path = "headless/shared.rs"]
mod shared;
#[path = "headless/windows.rs"]
mod windows;
#[cfg(test)]
use app::HeadlessApp;
use capture::{OutputSink, rebind_capture_target, report_run_summary};
use frame::{HeadlessFrame, HeadlessLoop};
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
            if let Ok(mut notified) = lock.lock() {
                *notified = true;
                cvar.notify_one();
            }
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
    let displays = desktop(&args, read_script(&args).as_ref()).displays();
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

/// `headless`, returning the error when GPU/renderer setup fails, when a window whose own
/// arguments aren't headless can't open, or when `--html` fails to read its template or write.
pub(crate) fn try_headless<S: 'static>(mut app: crate::app::App<S>, args: Args) -> Result<(), StartError> {
    crate::render::discard_prewarm();
    let _opened = OpenedGuard::new();
    if app.windows.is_empty() && args.desktop.is_none() {
        let scale = args.scale.unwrap_or(2.0);
        let displays = desktop(&args, read_script(&args).as_ref()).displays();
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
            return crate::tooling::html::export(app, &args).map_err(StartError::Window);
        }
        if args.list_scenes {
            for (n, _) in app.spec.scenes { println!("{n}"); }
            return Ok(());
        }
        #[cfg(feature = "hot")]
        if args.snap_on_patch.is_some() {
            crate::hot::snap_window(app, args);
            return Ok(());
        }
    } else if args.html.is_some() || args.list_scenes {
        return Err(StartError::Headless(format!("no window {:?}; use --list-windows", args.window.as_deref().unwrap_or(""))));
    }
    let initial_size = args.size.unwrap_or(app.spec.size);
    run_headless_pool(args, scale, initial_size, move |args, scale, dark, wake| {
        vec![HostedWindow::from_app(key, app, options, handle, secondary, args, target_is_self, true, scale, dark, wake)]
    })
    .map_err(StartError::Headless)
}

/// Runs a headless session with one or more initial windows when `--window KEY` is waiting for
/// a window opened dynamically via `rune::open_window`.
pub(crate) fn run_headless_windows(windows: Vec<crate::AnyWindowSpec>, args: Args, scale: f32) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    if args.html.is_some() || args.list_scenes {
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
    .map_err(StartError::Headless)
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
    .map_err(StartError::Headless)
}

/// Lists static window keys plus any windows opened by `--scene` on window 0.
pub(crate) fn list_windows_with_scene(windows: Vec<crate::AnyWindowSpec>, args: &Args, scale: f32) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    let source = read_script(args);
    let desktop = desktop(args, source.as_ref());
    let dark = args.theme.as_deref() != Some("light");
    let wake = HeadlessWake::default();
    let hosted: Vec<HostedWindow> = windows
        .into_iter()
        .enumerate()
        .map(|(i, w)| w.into_headless(args, false, i == 0, scale, dark, wake.clone()))
        .collect();
    let pool = WindowPool::new(hosted, args, &desktop, scale, dark, wake);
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
    build_initial: impl FnOnce(&Args, f32, bool, HeadlessWake) -> Vec<HostedWindow>,
) -> Result<(), String> {
    let launched = wait_for_profiler();
    #[cfg(all(windows, feature = "frame-profile"))]
    let _ = crate::frame::host_clock::cycles_per_ns();
    crate::tooling::interaction::gate::headless();
    let source = read_script(&args);
    let script = source.as_ref().map(load_script).unwrap_or_default();
    let timeline = Timeline::of(&args, &script).unwrap_or_else(|e| die(&e));
    let dark = args.theme.as_deref() != Some("light");
    if let Some(path) = &args.video {
        crate::tooling::record::Container::of(path)?;
    }
    publish_run(&args, &script, &timeline, scale, fallback_size);

    let desktop = desktop(&args, source.as_ref());
    let wake = HeadlessWake::default();
    let initial = build_initial(&args, scale, dark, wake.clone());
    let state_ms = launched.elapsed().as_secs_f64() * 1000.0;
    let mut pool = WindowPool::new(initial, &args, &desktop, scale, dark, wake.clone());
    let runtime_ms = launched.elapsed().as_secs_f64() * 1000.0 - state_ms;

    let size = pool.capture.map_or(fallback_size, |i| pool.windows[i].size);
    if size != fallback_size {
        publish_run(&args, &script, &timeline, scale, size);
    }
    let (wp, hp) = dims_px(size, scale);
    let mut writer = crate::tooling::record::Writer::new((wp, hp));
    if pool.capture.is_some() && let Some(path) = &args.video {
        writer.video(path, timeline.fps).unwrap_or_else(|e| die(&e));
    }

    let Timeline { fps, dt, start_frame, frames, snap_frame, ref tree_frames, last_frame } = timeline;
    let t0 = crate::time::now();
    let features = pool.compositor_features();
    let cap_win = pool.capture.map(|i| &pool.windows[i]);
    let srgb_blend = cap_win.is_none_or(|w| w.app.rt().srgb_blend());
    let transparent = cap_win.is_some_and(|w| w.transparent);
    let target_format = if srgb_blend { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
    let (gpu, mut renderer) = match pool.take_initial_gpu() {
        Some(gpu) => {
            if gpu.is_lost() {
                return Err("the provided GPU device was lost before headless rendering started".into());
            }
            let renderer = Renderer::try_new_classified(&gpu.device, target_format).map_err(|e| e.message)?;
            (gpu, renderer)
        }
        None => {
            let (gpu, renderer) = Gpu::for_headless_setup(features, |gpu| {
                Renderer::try_new_classified(&gpu.device, target_format).map_err(crate::render::SurfaceSetupError::from_shader)
            }).map_err(|e| e.message)?;
            (Arc::new(gpu), renderer)
        }
    };
    renderer.attach_gpu(&gpu);
    renderer.set_srgb_blend(srgb_blend);
    if let Some(cap) = pool.capture {
        renderer.attach_text(&mut pool.windows[cap].app.rt_mut().text.atlas);
    }
    let target = Offscreen::with_format(&gpu.device, wp, hp, target_format);
    let readback = crate::tooling::record::Readback::new(&gpu.device, &target, crate::tooling::record::DEPTH);
    let alpha = transparent.then(|| crate::render::surface_alpha::AlphaSurface::new(&gpu.device, target_format, (wp, hp)));
    let overlay = if args.keys.is_some() || args.pointer {
        let mut ov = crate::input::keycaps::Overlay::new(size, scale, args.keys, args.keys_theme, args.pointer);
        ov.set_srgb_blend(srgb_blend);
        let mut ui = Renderer::try_new(&gpu.device, target_format)?;
        ui.set_srgb_blend(srgb_blend);
        Some((ov, ui))
    } else {
        None
    };
    let init_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let gate_out = std::env::var_os("RUNE_MOTION_GATE").map(std::path::PathBuf::from);
    let (mut reports, trace, gate, limits, has_comp) = if let Some(cap) = pool.capture {
        let w = &mut pool.windows[cap];
        let mut reports = crate::frame::encoded::FrameReports::with_presented_seq(
            w.on_frame_encoded.take(),
            w.observability.wants_stages(),
            Some(&w.key),
        );
        reports.set_refresh(Some(fps));
        let trace = args.trace.as_ref().map(|p| {
            let mut trace = Trace::open(p, w.size, fps, scale);
            trace.all = args.trace_all;
            trace
        });
        w.app.rt_mut().frame.enable_trace_channels(trace.is_some());
        w.app.rt_mut().scene.store_mut().audit_retargets(trace.is_some());
        let gate = gate_out.as_ref().map(|_| w.app.new_gate(fps));
        (reports, trace, gate, w.limits, w.app.has_compositor())
    } else {
        let mut reports = crate::frame::encoded::FrameReports::with_presented_seq(None, false, None);
        reports.set_refresh(Some(fps));
        (reports, None, None, ((0.0, 0.0), None), false)
    };
    let _ = &mut reports;
    let mut bound_capture = pool.capture;

    let crops_px = strip::crops_px(&args.crops, scale, (wp, hp)).unwrap_or_else(|e| die(&e));
    let gap = (4.0 * scale) as u32;
    let wall = crate::time::now();
    let mut next_ev = 0;
    let has_video = writer.has_video();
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
        strip: Vec::new(),
        crops_px,
        frames_written: 0,
        snap_crop: &snap_crop,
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
        start_frame,
        frames,
        snap_frame,
        tree_frames: tree_frames.clone(),
        dt,
        desktop: &desktop,
        gpu: &gpu,
        target_format,
        renderer,
        target,
        readback,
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
        snap_crop: &snap_crop,
        cpu_boot: &cpu_boot,
        loop_check: super::loop_check::Tally::default(),
        cpu_ms: Vec::new(),
        anim_ms: Vec::new(),
        rest_ms: Vec::new(),
        #[cfg(feature = "frame-profile")]
        profile: crate::frame::profile::Log::new(last_frame + 1),
    };

    if script.iter().find(|e| !matches!(e.kind, Kind::Mark(_) | Kind::SelectWindow(_))).is_some_and(|e| e.t <= 1e-9) {
        if let Some(p) = pool.drain_all(&args, &desktop, 0.0, None) {
            state.early_place = Some(p);
        }
        for w in &mut pool.windows {
            w.app.frame(0.0);
            w.app.open_popup_headless();
        }
        pool.drain_opened(&args, &desktop, None, false);
    }

    for k in 0..=last_frame {
        let real_t = k as f64 * dt;
        #[cfg(not(target_arch = "wasm32"))]
        if args.realtime {
            let deadline = std::time::Duration::try_from_secs_f64(real_t)
                .ok()
                .and_then(|wait| wall.checked_add(wait))
                .unwrap_or_else(|| die(&format!("--realtime frame {k}: {real_t} s is beyond the clock")));
            wait_realtime_tick(&state.wake, deadline, || {
                if let Some(place) = pool.drain_all(&args, &desktop, real_t, Some(k)) {
                    state.early_place = Some(place);
                }
            });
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
                pool.select_window(key)?;
                continue;
            }
            if let Kind::AwaitKey { key, wait_s } = &e.kind {
                let waited = await_key_in_pool(&mut pool, &state.wake, &args, &desktop, real_t, k, key, *wait_s)
                    .map_err(|msg| format!("script: {msg}"))?;
                if waited {
                    frame_start = crate::time::now();
                }
                continue;
            }
            let (target_idx, (x, y)) = pool.resolve_script_target(e).unwrap_or_else(|msg| die(&format!("script: {msg}")));
            match &e.kind {
                Kind::Mark(name) if args.realtime => {
                    use std::io::Write as _;
                    println!("rune-mark {name} {}", e.t);
                    std::io::stdout().flush().ok();
                }
                Kind::Mark(_) | Kind::SelectWindow(_) | Kind::AwaitKey { .. } => {}
                Kind::Reopen => {
                    for w in &mut pool.windows {
                        if !w.finished() { w.app.run_reopen(); }
                    }
                }
                Kind::Power(event) => {
                    for w in &mut pool.windows {
                        if !w.finished() { w.app.run_power(*event); }
                    }
                }
                Kind::CloseRequest => { pool.windows[target_idx].close_requested(); }
                Kind::QuitRequest(reason) => {
                    let reason = reason.unwrap_or(crate::QuitReason::User);
                    for w in &mut pool.windows {
                        if !w.finished() && w.app.run_quit_request(reason) == crate::QuitResponse::Defer {
                            break;
                        }
                    }
                }
                Kind::OpenUrl(url) => pool.windows[target_idx].app.run_open_url(url),
                Kind::OpenFiles(paths) => pool.windows[target_idx].app.run_open_files(paths),
                Kind::Shortcut(shortcut) => fire_in_pool(&pool, |w| w.shortcuts_core.fire(shortcut))
                    .unwrap_or_else(|e| die(&format!("script shortcut: {e}"))),
                Kind::Menu(item) => fire_in_pool(&pool, |w| w.menus.fire(item))
                    .unwrap_or_else(|e| die(&format!("script menu: {e}"))),
                Kind::PopupMenu(picked) => {
                    let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().popup_menu().is_some()).unwrap_or(target_idx);
                    pool.windows[i].app.resolve_popup(picked.as_deref()).unwrap_or_else(|e| die(&format!("script pop-up menu: {e}")));
                }
                Kind::FileDialog(path) => {
                    let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().file_dialog().is_some()).unwrap_or(target_idx);
                    pool.windows[i].app.rt_mut().resolve_file_dialog(path.clone()).unwrap_or_else(|e| die(&format!("script file dialog: {e}")));
                }
                Kind::FileDialogFiles(paths) => {
                    let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().file_dialog().is_some()).unwrap_or(target_idx);
                    pool.windows[i].app.rt_mut().resolve_file_dialog_files(Some(paths.clone())).unwrap_or_else(|e| die(&format!("script file dialog: {e}")));
                }
                &Kind::Resize(dw, dh) => {
                    let w = &mut pool.windows[target_idx];
                    eased_input::step_resize(w.app.rt_mut(), &mut w.resize_from, (dw, dh), scale);
                }
                kind => {
                    pool.windows[target_idx].app.script_input(kind, (x, y));
                }
            }
            if let Some((ov, _)) = state.overlay.as_mut() {
                match &e.kind {
                    Kind::Key(key, _) | Kind::PhysicalKey(_, key, _) => ov.key(e.t, key),
                    Kind::Shortcut(chord) => ov.chord(e.t, chord),
                    &Kind::Physical(crate::PhysicalInput::Key { key, mods, pressed: true, .. }) => {
                        if let Ok(chord) = crate::Shortcut::from_physical_key(key, mods) { ov.chord(e.t, &chord) }
                    }
                    Kind::Down => ov.press(e.t, x, y),
                    _ => {}
                }
            }
            pool.drain_opened(&args, &desktop, Some(k), false);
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
            pool.drain_opened(&args, &desktop, Some(k), false);
        }

        let mut requested_place = pool.drain_all(&args, &desktop, real_t, Some(k));
        let mut bg = 0;
        while bg < pool.windows.len() {
            if pool.capture != Some(bg) {
                let step = if k == 0 || pool.windows[bg].opened_on_frame == Some(k) { 0.0 } else { dt };
                pool.windows[bg].step_background(step, real_t, scale, &desktop);
            }
            bg += 1;
        }
        if let Some(p) = pool.drain_all(&args, &desktop, real_t, Some(k)) {
            requested_place = Some(p);
        }

        if bound_capture != pool.capture
            && let Some(cap) = pool.capture
        {
            rebind_capture_target(&mut state, &mut sink, &mut pool.windows[cap], &args, &script, &timeline, scale, fps, gate_out.as_ref());
            bound_capture = Some(cap);
        }

        if let Some(cap) = pool.capture {
            let win = &mut pool.windows[cap];
            #[cfg(feature = "frame-profile")]
            let (alloc0, commits0, cpu0) = {
                crate::frame::profile::take();
                (procwatch::alloc::thread_allocations(), win.app.rt().stats.commits, crate::frame::profile::thread_cpu_mark())
            };
            let seq = state.reports.next_seq();
            let _stage_scope = win.observability.scope_stages(seq);
            let first_frame = k == 0 || win.opened_on_frame == Some(k);
            let mut deliver = |shot, px| sink.deliver(shot, px);
            let mut host = HeadlessFrame {
                state: &mut state,
                app: win.app.as_mut(),
                shared_core: &win.shared_core,
                shortcuts: &win.shortcuts,
                menus: &mut win.menus,
                deliver: &mut deliver,
                k,
                first_frame,
                real_t,
                frame_start,
                script_had_events: next_ev != script_before,
                requested_place,
                want_pixels: false,
                first_pixels: false,
                encoded_stamp: None,
                redraw_stage: crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Redraw),
                #[cfg(feature = "frame-profile")]
                fp_alloc0: alloc0,
                #[cfg(feature = "frame-profile")]
                fp_commits0: commits0,
                #[cfg(feature = "frame-profile")]
                fp_cpu0: cpu0,
                #[cfg(feature = "frame-profile")]
                fp_events: next_ev - events0,
            };
            crate::frame::host_step::run(&mut host);
            win.limits = state.limits;
            win.frame_anim = state.frame_anim;
            win.idle = state.idle;
            win.placed = state.placed.clone();
            if win.app.rt_mut().take_user_close_request() {
                win.close_requested();
            }
            if let Some(p) = pool.drain_all(&args, &desktop, real_t, Some(k)) {
                state.early_place = Some(p);
            }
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
                        pool.windows[bg].step_background(0.0, real_t, scale, &desktop);
                        stepped = true;
                    }
                    bg += 1;
                }
                if !stepped {
                    break;
                }
                if let Some(p) = pool.drain_all(&args, &desktop, real_t, Some(k)) {
                    state.early_place = Some(p);
                }
            }
        } else if (k == snap_frame && (args.snap.is_some() || args.tree.is_some()))
            || tree_frames.iter().any(|&(f, _)| f == k)
        {
            return Err(pool.missing_window_error());
        }
    }

    if pool.capture.is_none() {
        return Err(pool.missing_window_error());
    }

    for (shot, px) in state.readback.finish(&gpu.device) { sink.deliver(shot, px); }
    for w in &mut pool.windows { w.app.rt_mut().interaction_flush(); }
    let written = sink.frames_written;
    if let Some(video) = sink.writer.finish().unwrap_or_else(|e| die(&e)) {
        eprintln!("rune: wrote {} ({written} frames at {fps} fps)", video.display());
    }
    rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()).ok();

    if let Some(p) = &args.strip { write_strip(p, &sink.strip, (state.wp, state.hp), &sink.crops_px, gap, args.cols); }
    if let (Some(g), Some(p)) = (state.gate.take(), &gate_out) {
        crate::motion_gate::evidence("", &g.rec, Some(p.display().to_string()));
        let text: String = crate::motion_gate::check(&g.rec).iter().map(|f| format!("{f}\n")).collect();
        std::fs::write(p, text).unwrap_or_else(|e| die(&format!("{}: {e}", p.display())));
    }

    if !report_run_summary(&mut state, &mut pool, fps, frames, last_frame, wall) {
        std::process::exit(3);
    }
    Ok(())
}

/// Which frames a headless run renders and dumps.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Timeline {
    pub fps: f64,
    pub dt: f64,
    pub start_frame: usize,
    /// Frames dumped from `start_frame` (0 when nothing is dumped).
    pub frames: usize,
    pub snap_frame: usize,
    /// `(frame, index)` pairs from `--tree-at`, in argument order.
    pub tree_frames: Vec<(usize, usize)>,
    pub last_frame: usize,
}

impl Timeline {
    pub(crate) fn of(args: &Args, script: &[Ev]) -> Result<Timeline, String> {
        let mark = |name: &str| script.iter().find_map(|e| matches!(&e.kind, Kind::Mark(n) if n == name).then_some(e.t));
        let resolve = |spec: &String| {
            // Exact names win over offsets, including names such as "step-1" or "end+0.5".
            if let Some(t) = mark(spec) { return Ok(t); }
            let names: Vec<_> = script.iter().filter_map(|e| match &e.kind { Kind::Mark(n) => Some(n.as_str()), _ => None }).collect();
            let known = if names.is_empty() { "none".into() } else { names.join(", ") };
            // Only a complete numeric suffix is an offset. Starting at the first valid sign
            // keeps a scientific exponent's sign inside the number (end-1e-3).
            for (i, _) in spec.char_indices().skip(1).filter(|&(_, c)| c == '+' || c == '-') {
                if let Ok(offset) = spec[i..].parse::<f64>() && offset.is_finite() {
                    let name = &spec[..i];
                    return mark(name).map(|t| (t + offset).max(0.0))
                        .ok_or_else(|| format!("no mark {name:?} in the script (marks: {known})"));
                }
            }
            if spec.contains(['+', '-']) {
                Err(format!("invalid mark time {spec:?}: expected an exact mark name or NAME+SECONDS/NAME-SECONDS (marks: {known})"))
            } else {
                Err(format!("no mark {spec:?} in the script (marks: {known})"))
            }
        };
        let fps = args.fps.max(1.0);
        let dt = 1.0 / fps;
        let start = args.start_mark.as_ref().map_or(Ok(args.start), resolve)?;
        let at = args.at_mark.as_ref().map(resolve).transpose()?.or(args.at);
        let start_frame = (start * fps).round() as usize;
        let script_end = script.last().map_or(0.0, |e| e.t);
        // Output without a length runs to the `end` mark, or one second after the script.
        let until = |t: f64| ((t * fps).round() as usize).saturating_sub(start_frame) + 1;
        let auto = || until(mark("end").unwrap_or(script_end + 1.0));
        let frames = args.frames.unwrap_or_else(|| match (args.duration, args.video.is_some() || args.out.is_some()) {
            (Some(Length::Seconds(d)), _) => (d * fps).round().max(1.0) as usize,
            (Some(Length::Auto), _) | (None, true) => auto(),
            (None, false) => 0,
        });
        let snap_t = at.unwrap_or(if frames > 0 {
            (start_frame + frames - 1) as f64 * dt
        } else if script.is_empty() {
            0.0
        } else {
            script_end + 1.0
        });
        let snap_frame = (snap_t * fps).round() as usize;
        let tree_frames: Vec<(usize, usize)> = args.tree_at.iter().enumerate().map(|(i, spec)| {
            let t = match spec { TreeTime::Seconds(s) => *s, TreeTime::Mark(m) => resolve(m)? };
            Ok(((t * fps).round() as usize, i))
        }).collect::<Result<Vec<_>, String>>()?;
        let max_tree = tree_frames.iter().map(|&(f, _)| f).max().unwrap_or(0);
        let last_frame = snap_frame.max(start_frame + frames.max(1) - 1).max(max_tree);
        Ok(Timeline { fps, dt, start_frame, frames, snap_frame, tree_frames, last_frame })
    }
}

/// A frame whose pixels are being read back, and where they go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shot {
    pub k: usize,
    pub dump: bool,
    pub video: bool,
    pub snap: bool,
}

/// The 4 pt clearance box `[left, top, right, bottom]` around all three traffic lights,
/// whether Close sits on the left (LTR) or the right (RTL).
fn traffic_light_zone(lights: &[[f32; 4]; 3]) -> [f32; 4] {
    let m = 4.0;
    let left = lights.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
    let top = lights.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min);
    let right = lights.iter().map(|r| r[0] + r[2]).fold(f32::NEG_INFINITY, f32::max);
    let bottom = lights.iter().map(|r| r[1] + r[3]).fold(f32::NEG_INFINITY, f32::max);
    [left - m, top - m, right + m, bottom + m]
}

/// Antialiased discs where macOS draws close, minimise and zoom, plus a hairline box 4 pt
/// around them (the clearance an app should keep).
pub(super) fn paint_traffic_lights(px: &mut [u8], w: u32, h: u32, scale: f32, lights: &[[f32; 4]; 3]) {
    const COLORS: [[f32; 3]; 3] = [[255.0, 95.0, 87.0], [254.0, 188.0, 46.0], [40.0, 200.0, 64.0]];
    let mut blend = |x: i64, y: i64, c: [f32; 3], a: f32| {
        if x < 0 || y < 0 || x >= i64::from(w) || y >= i64::from(h) || a <= 0.0 {
            return;
        }
        let i = ((y as u32 * w + x as u32) * 4) as usize;
        for k in 0..3 {
            px[i + k] = (f32::from(px[i + k]) * (1.0 - a) + c[k] * a).round() as u8;
        }
    };
    for (r, c) in lights.iter().zip(COLORS) {
        let (cx, cy, rad) = ((r[0] + r[2] / 2.0) * scale, (r[1] + r[3] / 2.0) * scale, r[2] / 2.0 * scale);
        for y in (cy - rad - 1.0) as i64..=(cy + rad + 1.0) as i64 {
            for x in (cx - rad - 1.0) as i64..=(cx + rad + 1.0) as i64 {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                blend(x, y, c, (rad - d + 0.5).clamp(0.0, 1.0));
            }
        }
    }
    let zone = traffic_light_zone(lights);
    let (x0, y0) = (zone[0] * scale, zone[1] * scale);
    let (x1, y1) = (zone[2] * scale, zone[3] * scale);
    let cyan = [0.0, 200.0, 255.0];
    for x in x0 as i64..=x1 as i64 {
        blend(x, y0 as i64, cyan, 0.8);
        blend(x, y1 as i64, cyan, 0.8);
    }
    for y in y0 as i64..=y1 as i64 {
        blend(x0 as i64, y, cyan, 0.8);
        blend(x1 as i64, y, cyan, 0.8);
    }
}

/// Visible text, icons and controls whose drawn rect comes within 4 pt of a traffic light.
pub(super) fn traffic_light_overlaps(rt: &RuntimeCore, lights: &[[f32; 4]; 3]) -> Vec<(String, [f32; 4])> {
    let zone = traffic_light_zone(lights);
    rt.elements().into_iter().filter_map(|e| {
        let drawn = e.text.is_some() || matches!(e.role, "icon" | "button" | "textbox");
        let v = e.visible;
        let (x1, y1) = (v[0] + v[2], v[1] + v[3]);
        (drawn && e.opacity > 0.01 && v[2] > 0.0 && v[3] > 0.0
            && v[0] < zone[2] && x1 > zone[0] && v[1] < zone[3] && y1 > zone[1])
            .then_some((e.path, e.visible))
    }).collect()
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

/// Lists visible text, icons and controls whose drawn rect comes within 4 pt of a traffic light.
fn report_traffic_light_overlaps(rt: &RuntimeCore, lights: &[[f32; 4]; 3]) {
    let overlaps = traffic_light_overlaps(rt, lights);
    for (path, visible) in &overlaps {
        eprintln!("rune: chrome: {path} overlaps the traffic lights at {:?}", visible.map(r2));
    }
    eprintln!("rune: chrome: traffic lights at {:?}, {} overlapping elements", lights[0].map(r2), overlaps.len());
}

/// Waits until `deadline` on the wall clock for a `--realtime` frame tick, waking early on
/// `wake` notifications to run `on_wake` (draining queued updates and requests) before waiting
/// out whatever time remains until `deadline`.
#[cfg(not(target_arch = "wasm32"))]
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

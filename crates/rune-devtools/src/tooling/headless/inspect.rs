//! Offscreen GPU headless host serving `--inspect-socket` (`rune-inspect` v2 JSON-RPC).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::frame::clock::FrameClock;
use crate::render::{Gpu, Renderer};
use crate::time::Instant;
use crate::tooling::inspect_socket::HostInspectState;
use crate::tooling::inspect_socket::transport::InspectServer;
use crate::tooling::{Args, Length, StartError, dev_tooling_enabled, try_desktop};

use super::HeadlessWake;
use super::gpu_sink::resolve_capture_format;
use super::windows::{HostedWindow, WindowPool};

// This module is loaded by `#[path = "headless/inspect.rs"]`, so child paths resolve beside
// `headless/`.
#[path = "inspect/dispatch.rs"]
#[doc(hidden)] pub mod dispatch;
#[path = "inspect/input.rs"]
#[doc(hidden)] pub mod input;
#[path = "inspect/live.rs"]
#[doc(hidden)] pub mod live;
#[path = "inspect/pacing.rs"]
#[doc(hidden)] pub mod pacing;
#[path = "inspect/surface.rs"]
#[doc(hidden)] pub mod surface;


use dispatch::HeadlessInspectBridge;
use pacing::{
    compute_next_deadline, next_paced_tick, poll_hidden_window, sanitize_tick_dur,
    window_needs_immediate_work, window_should_render_now, window_wants_paced_ticks,
};
use surface::{WindowSurface, render_window};

/// Per-window live inspector state stored on [`HostedWindow`].
#[derive(Debug, Default)]
#[doc(hidden)] pub struct WindowInspectState {
    #[doc(hidden)] pub host: HostInspectState,
    #[doc(hidden)] pub presented_frame: u64,
    #[doc(hidden)] pub presented_counter: Arc<AtomicU64>,
    #[doc(hidden)] pub redraw: bool,
    #[doc(hidden)] pub woken: bool,
    #[doc(hidden)] pub compositor_animating: bool,
}

impl WindowInspectState {
    #[doc(hidden)] pub fn record_present(&mut self) {
        self.presented_frame = self.presented_frame.saturating_add(1);
        self.presented_counter
            .store(self.presented_frame, Ordering::Release);
    }
}

impl HostedWindow {
    /// Whether this headless window has presented at least one frame and is currently resting
    /// with no pending animation, dirty commit, input, readback, redraw, or virtual clock step.
    #[doc(hidden)] pub fn is_inspect_idle(&self) -> bool {
        let rt = self.app.rt();
        self.inspect.presented_frame > 0
            && self.idle
            && !self.app.compositor_animating()
            && !self.inspect.compositor_animating
            && !rt.animating
            && !rt.stale()
            && !rt.has_pending_input()
            && !rt.has_pending_clipboard()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_after_presented()
            && !self.inspect.host.has_pending_virtual_dt()
            && !self.inspect.redraw
            && !self.inspect.woken
            && !self.pending()
            && !self.app.overlay_fading()
            && !self.app.text_idle_owed()
    }
}

/// Runs an offscreen GPU headless host serving `--inspect-socket` until quit, all windows
/// closing, Unix `SIGTERM`, or an optional `--duration` / `--max-duration` cap.
#[inline]
#[doc(hidden)] pub fn run(
    args: Args,
    scale: f32,
    build_initial: impl FnOnce(&Args, f32, bool, HeadlessWake) -> Result<Vec<HostedWindow>, StartError>,
) -> Result<(), StartError> {
    let mut build_initial = Some(build_initial);
    run_dyn(
        args,
        scale,
        &mut |args: &Args, scale: f32, dark: bool, wake: HeadlessWake| {
            build_initial
                .take()
                .expect("headless inspect initial builder runs once")(args, scale, dark, wake)
        },
    )
}

#[inline(never)]
pub(super) fn run_dyn(
    args: Args,
    scale: f32,
    build_initial: &mut dyn FnMut(&Args, f32, bool, HeadlessWake) -> Result<Vec<HostedWindow>, StartError>,
) -> Result<(), StartError> {
    crate::tooling::inspect_socket::check_launch_support(dev_tooling_enabled())
        .map_err(StartError::Headless)?;
    crate::tooling::interaction::gate::headless();

    let socket_path = args
        .inspect_socket
        .clone()
        .ok_or_else(|| StartError::Headless("--inspect-socket needs a non-empty socket path".into()))?;
    let dark = args.theme.as_deref() != Some("light");
    let desktop = try_desktop(&args, None).map_err(StartError::Headless)?;
    let wake = HeadlessWake::default();
    let initial = build_initial(&args, scale, dark, wake.clone())?;
    let mut pool = WindowPool::new(initial, &args, &desktop, scale, dark, wake.clone())?;

    let mut last_t = 0.0;
    let mut started_at: Option<Instant> = None;
    let result = (|| -> Result<(), StartError> {
        let features = pool.compositor_features();
        let (init_format, _) = resolve_capture_format(
            None,
            pool.windows
                .first()
                .is_none_or(|w| w.app.rt().srgb_blend()),
        );
        let (gpu, init_renderer) = match pool.take_initial_gpu() {
            Some(gpu) => {
                if gpu.is_lost() {
                    return Err(StartError::Headless(
                        "the provided GPU device was lost before headless rendering started".into(),
                    ));
                }
                let renderer = Renderer::try_new_classified(&gpu.device, init_format)
                    .map_err(|e| StartError::Headless(e.message))?;
                (gpu, renderer)
            }
            None => {
                Gpu::for_headless_setup(features, |gpu| {
                    Renderer::try_new_classified(&gpu.device, init_format)
                        .map_err(crate::render::SurfaceSetupError::from_shader)
                })
                .map_err(|e| StartError::Headless(e.message))?
            }
        };
        let mut initial_renderer = Some((init_format, init_renderer));

        let server = InspectServer::bind(&socket_path, dev_tooling_enabled(), wake.waker())
            .map_err(StartError::Headless)?;
        let mut bridge = HeadlessInspectBridge::new(server, args.window.clone(), gpu.device.limits().max_texture_dimension_2d);

        let stop_flag = Arc::new(AtomicBool::new(false));
        #[cfg(unix)]
        let _sigterm = unix_sigterm::install(Arc::clone(&stop_flag), wake.waker());

        let wall_start = crate::time::now();
        started_at = Some(wall_start);
        let tick_dur = sanitize_tick_dur(args.fps);
        let run_deadline = max_run_secs(&args)
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .and_then(|d| wall_start.checked_add(d));

        let mut surfaces: Vec<Option<WindowSurface>> = Vec::new();
        let mut clocks: Vec<FrameClock> = Vec::new();
        let mut next_ticks: Vec<Option<Instant>> = Vec::new();
        sync_window_slots(&pool, &mut surfaces, &mut clocks, &mut next_ticks, wall_start);

        // Render frame 0 for all visible initial windows and run `on_ready` before answering the
        // first socket call so clients immediately see a laid-out tree (`frame >= 1`).
        render_initial_frames(
            &gpu,
            &mut initial_renderer,
            &mut pool,
            &mut surfaces,
            &mut clocks,
            &mut next_ticks,
            &args,
            &desktop,
            scale,
            wall_start,
            tick_dur,
        )?;
        super::signal_process_headless_ready();

        loop {
            if stop_flag.load(Ordering::Acquire) || pool.exited() || all_windows_finished(&pool) {
                break;
            }
            let now = crate::time::now();
            if run_deadline.is_some_and(|d| now >= d) {
                break;
            }
            let now_t = now.saturating_duration_since(wall_start).as_secs_f64();
            last_t = now_t;

            drain_pool_into_windows(&mut pool, &args, &desktop, now_t)?;
            if pool.exited() || all_windows_finished(&pool) {
                break;
            }
            sync_window_slots(&pool, &mut surfaces, &mut clocks, &mut next_ticks, now);

            bridge.drain_requests(&mut pool, scale, now, now_t, &mut clocks);

            drain_pool_into_windows(&mut pool, &args, &desktop, now_t)?;
            if pool.exited() || all_windows_finished(&pool) {
                break;
            }
            sync_window_slots(&pool, &mut surfaces, &mut clocks, &mut next_ticks, now);

            let mut rendered_any = false;
            let mut ran_ready = false;
            for i in 0..pool.windows.len() {
                if pool.windows[i].finished() {
                    continue;
                }
                if !pool.windows[i].visible() {
                    if std::mem::take(&mut pool.windows[i].inspect.woken) {
                        poll_hidden_window(&mut pool.windows[i], &mut clocks[i], now);
                        rendered_any = true;
                        if pool.windows[i].app.rt_mut().take_user_close_request() && !pool.quitting() {
                            pool.close_requested_at(i, now_t);
                        }
                    }
                    continue;
                }
                if window_should_render_now(&pool.windows[i], &clocks[i], next_ticks[i], now) {
                    pool.windows[i].inspect.woken = false;
                    render_window(
                        &gpu,
                        &mut initial_renderer,
                        &mut pool.windows[i],
                        &mut surfaces[i],
                        &mut clocks[i],
                        &desktop,
                        scale,
                        now,
                        now_t,
                    )?;
                    rendered_any = true;
                    if pool.windows[i].app.rt_mut().take_user_close_request() && !pool.quitting() {
                        pool.close_requested_at(i, now_t);
                    }
                    if !pool.windows[i].finished() && window_wants_paced_ticks(&pool.windows[i]) {
                        next_ticks[i] = Some(next_paced_tick(next_ticks[i], now, tick_dur));
                    } else {
                        next_ticks[i] = None;
                    }
                    if !pool.windows[i].finished()
                        && pool.windows[i].inspect.presented_frame == 1
                        && pool.windows[i].on_ready.is_some()
                    {
                        pool.windows[i].run_on_ready();
                        ran_ready = true;
                    }
                }
            }

            if rendered_any || ran_ready {
                let post_now = crate::time::now();
                let post_t = post_now.saturating_duration_since(wall_start).as_secs_f64();
                last_t = post_t;
                drain_pool_into_windows(&mut pool, &args, &desktop, post_t)?;
                sync_window_slots(&pool, &mut surfaces, &mut clocks, &mut next_ticks, post_now);
            }

            let post_now = crate::time::now();
            bridge.poll_waits(&mut pool, post_now);

            if stop_flag.load(Ordering::Acquire) || pool.exited() || all_windows_finished(&pool) {
                break;
            }
            if run_deadline.is_some_and(|d| post_now >= d) {
                break;
            }
            if pool.windows.iter().any(window_needs_immediate_work) {
                continue;
            }

            let mut ran_text_idle = false;
            let active = pool.active;
            for idx in active.into_iter().chain((0..pool.windows.len()).filter(move |&i| active != Some(i))) {
                let win = &mut pool.windows[idx];
                if win.finished() {
                    continue;
                }
                if win.app.text_idle_owed() {
                    if win.inspect.presented_frame > 0 {
                        let _stages = win.observability.scope_stages(None);
                        let _ = win.app.text_idle_turn();
                        ran_text_idle = true;
                    } else if active == Some(idx) {
                        break;
                    }
                }
            }
            if ran_text_idle {
                continue;
            }

            let sleep_until = compute_next_deadline(
                &pool,
                &bridge,
                &clocks,
                &next_ticks,
                wall_start,
                run_deadline,
            );
            match sleep_until {
                Some(due) => {
                    let rem = due.saturating_duration_since(crate::time::now());
                    if !rem.is_zero() {
                        wake.wait_timeout(rem);
                    }
                }
                None => wake.wait_indefinitely(),
            }
        }

        bridge.shutdown_with_pool(&mut pool);
        for win in &mut pool.windows {
            win.app.rt_mut().interaction_flush();
        }
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();
        Ok(())
    })();
    // Sample immediately before shutdown so time spent closing the inspector, joining recorders,
    // polling the GPU, or dropping closure state counts against any active cleanup deadline.
    let exit_t = started_at.map_or(last_t, |t0| {
        last_t.max(crate::time::now().saturating_duration_since(t0).as_secs_f64())
    });
    pool.shutdown_for_exit(&args, &desktop, exit_t);
    result
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn render_initial_frames(
    gpu: &Arc<Gpu>,
    initial_renderer: &mut Option<(rune_gpu::TextureFormat, Renderer)>,
    pool: &mut WindowPool,
    surfaces: &mut Vec<Option<WindowSurface>>,
    clocks: &mut Vec<FrameClock>,
    next_ticks: &mut Vec<Option<Instant>>,
    args: &Args,
    desktop: &crate::desktop::displays::VirtualDesktop,
    scale: f32,
    wall_start: Instant,
    tick_dur: Duration,
) -> Result<(), StartError> {
    drain_pool_into_windows(pool, args, desktop, 0.0)?;
    if pool.exited() || all_windows_finished(pool) {
        return Ok(());
    }
    sync_window_slots(pool, surfaces, clocks, next_ticks, wall_start);
    let mut ran_ready = false;
    for i in 0..pool.windows.len() {
        if pool.windows[i].finished() || !pool.windows[i].visible() {
            continue;
        }
        let now = crate::time::now();
        let now_t = now.saturating_duration_since(wall_start).as_secs_f64();
        pool.windows[i].inspect.woken = false;
        render_window(
            gpu,
            initial_renderer,
            &mut pool.windows[i],
            &mut surfaces[i],
            &mut clocks[i],
            desktop,
            scale,
            now,
            now_t,
        )?;
        if pool.windows[i].app.rt_mut().take_user_close_request() && !pool.quitting() {
            pool.close_requested_at(i, now_t);
        }
        if !pool.windows[i].finished() && window_wants_paced_ticks(&pool.windows[i]) {
            next_ticks[i] = Some(next_paced_tick(None, now, tick_dur));
        }
        if !pool.windows[i].finished() && pool.windows[i].on_ready.is_some() {
            pool.windows[i].run_on_ready();
            ran_ready = true;
        }
    }
    if ran_ready {
        let now = crate::time::now();
        let now_t = now.saturating_duration_since(wall_start).as_secs_f64();
        drain_pool_into_windows(pool, args, desktop, now_t)?;
        sync_window_slots(pool, surfaces, clocks, next_ticks, now);
    }
    Ok(())
}

#[doc(hidden)] pub fn drain_pool_into_windows(
    pool: &mut WindowPool,
    args: &Args,
    desktop: &crate::desktop::displays::VirtualDesktop,
    now_t: f64,
) -> Result<(), StartError> {
    if let Some(place) = pool.drain_all(args, desktop, now_t, None)?
        && let Some(cap) = pool.capture
    {
        pool.windows[cap].early_place = Some(place);
    }
    Ok(())
}

#[doc(hidden)] pub fn sync_window_slots(
    pool: &WindowPool,
    surfaces: &mut Vec<Option<WindowSurface>>,
    clocks: &mut Vec<FrameClock>,
    next_ticks: &mut Vec<Option<Instant>>,
    now: Instant,
) {
    while surfaces.len() < pool.windows.len() {
        surfaces.push(None);
        clocks.push(FrameClock::new(now));
        next_ticks.push(None);
    }
}

#[doc(hidden)] pub fn all_windows_finished(pool: &WindowPool) -> bool {
    !pool.windows.is_empty() && pool.windows.iter().all(HostedWindow::finished)
}

#[doc(hidden)] pub fn max_run_secs(args: &Args) -> Option<f64> {
    match (args.duration, args.max_duration) {
        (Some(Length::Seconds(d)), Some(m)) => Some(d.min(m)),
        (Some(Length::Seconds(d)), None) => Some(d),
        (None, Some(m)) => Some(m),
        _ => None,
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
#[path = "inspect/sigterm.rs"]
#[doc(hidden)] pub mod unix_sigterm;

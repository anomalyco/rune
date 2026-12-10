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
mod dispatch;
#[path = "inspect/input.rs"]
mod input;
#[path = "inspect/live.rs"]
mod live;
#[path = "inspect/surface.rs"]
mod surface;

#[cfg(test)]
#[path = "inspect_tests.rs"]
mod tests;

use dispatch::HeadlessInspectBridge;
use surface::{WindowSurface, render_window};

/// Per-window live inspector state stored on [`HostedWindow`].
#[derive(Debug, Default)]
pub(super) struct WindowInspectState {
    pub(super) host: HostInspectState,
    pub(super) presented_frame: u64,
    pub(super) presented_counter: Arc<AtomicU64>,
    pub(super) redraw: bool,
    pub(super) woken: bool,
    pub(super) compositor_animating: bool,
}

impl WindowInspectState {
    pub(super) fn record_present(&mut self) {
        self.presented_frame = self.presented_frame.saturating_add(1);
        self.presented_counter
            .store(self.presented_frame, Ordering::Release);
    }
}

impl HostedWindow {
    /// Whether this headless window has presented at least one frame and is currently resting
    /// with no pending animation, dirty commit, input, readback, redraw, or virtual clock step.
    pub(super) fn is_inspect_idle(&self) -> bool {
        let rt = self.app.rt();
        self.inspect.presented_frame > 0
            && self.idle
            && !self.app.compositor_animating()
            && !self.inspect.compositor_animating
            && !rt.animating
            && !rt.stale()
            && !rt.has_pending_input()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_after_presented()
            && !self.inspect.host.has_pending_virtual_dt()
            && !self.inspect.redraw
            && !self.inspect.woken
            && !self.pending()
            && !self.app.overlay_fading()
    }
}

/// Runs an offscreen GPU headless host serving `--inspect-socket` until quit, all windows
/// closing, Unix `SIGTERM`, or an optional `--duration` / `--max-duration` cap.
pub(super) fn run(
    args: Args,
    scale: f32,
    build_initial: impl FnOnce(&Args, f32, bool, HeadlessWake) -> Result<Vec<HostedWindow>, StartError>,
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
            let (gpu, renderer) = Gpu::for_headless_setup(features, |gpu| {
                Renderer::try_new_classified(&gpu.device, init_format)
                    .map_err(crate::render::SurfaceSetupError::from_shader)
            })
            .map_err(|e| StartError::Headless(e.message))?;
            (Arc::new(gpu), renderer)
        }
    };
    let mut initial_renderer = Some((init_format, init_renderer));

    let server = InspectServer::bind(&socket_path, dev_tooling_enabled(), wake.waker())
        .map_err(StartError::Headless)?;
    let mut bridge = HeadlessInspectBridge::new(server, args.window.clone());

    let stop_flag = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    let _sigterm = unix_sigterm::install(Arc::clone(&stop_flag), wake.waker());

    let wall_start = crate::time::now();
    let fps = if args.fps > 0.0 { args.fps } else { 60.0 };
    let tick_dur = Duration::from_secs_f64(1.0 / fps);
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

    loop {
        if stop_flag.load(Ordering::Acquire) || pool.exited() || all_windows_finished(&pool) {
            break;
        }
        let now = crate::time::now();
        if run_deadline.is_some_and(|d| now >= d) {
            break;
        }
        let now_t = now.saturating_duration_since(wall_start).as_secs_f64();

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
                        pool.windows[i].close_requested();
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
                    pool.windows[i].close_requested();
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
    rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()).ok();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_initial_frames(
    gpu: &Arc<Gpu>,
    initial_renderer: &mut Option<(wgpu::TextureFormat, Renderer)>,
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
            pool.windows[i].close_requested();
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

fn drain_pool_into_windows(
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

fn sync_window_slots(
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

fn all_windows_finished(pool: &WindowPool) -> bool {
    !pool.windows.is_empty() && pool.windows.iter().all(HostedWindow::finished)
}

fn max_run_secs(args: &Args) -> Option<f64> {
    match (args.duration, args.max_duration) {
        (Some(Length::Seconds(d)), Some(m)) => Some(d.min(m)),
        (Some(Length::Seconds(d)), None) => Some(d),
        (None, Some(m)) => Some(m),
        _ => None,
    }
}

fn poll_hidden_window(win: &mut HostedWindow, clock: &mut FrameClock, now: Instant) {
    if !win.inspect.host.virtual_clock_enabled() {
        let gap = now.saturating_duration_since(clock.last()).as_secs_f64();
        if gap > 0.0 {
            win.app.rt_mut().clock += gap;
        }
        clock.hold(now);
    }
    win.app.with_driver(&mut |rt, app| {
        rt.hidden_wake(app);
    });
}

fn window_needs_immediate_render(win: &HostedWindow) -> bool {
    if win.finished() || !win.visible() {
        return false;
    }
    let rt = win.app.rt();
    win.inspect.presented_frame == 0
        || win.inspect.redraw
        || win.inspect.woken
        || win.inspect.host.has_pending_virtual_dt()
        || rt.has_pending_input()
        || rt.has_pending_frame_captures()
        || rt.stale()
}

fn window_needs_immediate_work(win: &HostedWindow) -> bool {
    if win.finished() {
        return false;
    }
    if !win.visible() {
        return win.inspect.woken;
    }
    window_needs_immediate_render(win)
}

fn window_wants_paced_ticks(win: &HostedWindow) -> bool {
    if win.finished() || !win.visible() || win.inspect.host.virtual_clock_enabled() {
        return false;
    }
    let rt = win.app.rt();
    rt.animating
        || win.app.compositor_animating()
        || win.inspect.compositor_animating
        || win.frame_anim.is_some()
        || win.app.overlay_fading()
        || rt.wake_deadline().is_some_and(|due| due <= rt.clock)
}

fn timer_wake_instant(win: &HostedWindow, clock: &FrameClock) -> Option<Instant> {
    if win.finished() || !win.visible() || win.inspect.host.virtual_clock_enabled() {
        return None;
    }
    let rt = win.app.rt();
    let due = rt.wake_deadline()?;
    let wait_s = (due - rt.clock).max(0.0);
    let dur = Duration::try_from_secs_f64(wait_s).ok()?;
    clock.last().checked_add(dur)
}

fn window_should_render_now(
    win: &HostedWindow,
    clock: &FrameClock,
    next_tick: Option<Instant>,
    now: Instant,
) -> bool {
    if window_needs_immediate_render(win) {
        return true;
    }
    if !win.inspect.host.virtual_clock_enabled() {
        if next_tick.is_some_and(|t| now >= t) {
            return true;
        }
        if timer_wake_instant(win, clock).is_some_and(|t| now >= t) {
            return true;
        }
    }
    false
}

fn next_paced_tick(prev: Option<Instant>, now: Instant, tick_dur: Duration) -> Instant {
    match prev {
        Some(t) if t + tick_dur > now => t + tick_dur,
        _ => now + tick_dur,
    }
}

fn compute_next_deadline(
    pool: &WindowPool,
    bridge: &HeadlessInspectBridge,
    clocks: &[FrameClock],
    next_ticks: &[Option<Instant>],
    wall_start: Instant,
    run_deadline: Option<Instant>,
) -> Option<Instant> {
    let mut earliest = bridge.next_deadline();
    let mut consider = |candidate: Option<Instant>| {
        if let Some(t) = candidate {
            earliest = Some(match earliest {
                Some(cur) => cur.min(t),
                None => t,
            });
        }
    };
    consider(run_deadline);
    if let Some(cleanup_t) = pool.cleanup_deadline()
        && let Ok(dur) = Duration::try_from_secs_f64(cleanup_t.max(0.0))
    {
        consider(wall_start.checked_add(dur));
    }
    for (i, win) in pool.windows.iter().enumerate() {
        if win.finished() || !win.visible() || win.inspect.host.virtual_clock_enabled() {
            continue;
        }
        consider(next_ticks.get(i).copied().flatten());
        if let Some(clock) = clocks.get(i) {
            consider(timer_wake_instant(win, clock));
        }
    }
    earliest
}

#[cfg(unix)]
#[allow(unsafe_code)]
mod unix_sigterm {
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread::JoinHandle;

    use crate::runtime::Waker;

    static SIGTERM_LOCK: Mutex<()> = Mutex::new(());
    static SIGTERM_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);
    static IN_SIGTERM_HANDLER: AtomicUsize = AtomicUsize::new(0);

    const BYTE_SIGTERM: u8 = 1;
    const BYTE_SHUTDOWN: u8 = 2;

    #[cfg(any(target_os = "linux", target_os = "l4re", target_os = "hurd"))]
    fn errno_ptr() -> *mut libc::c_int {
        // SAFETY: `__errno_location` returns the calling thread's `errno` slot and is
        // async-signal-safe.
        unsafe { libc::__errno_location() }
    }

    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
    ))]
    fn errno_ptr() -> *mut libc::c_int {
        // SAFETY: `__error` returns the calling thread's `errno` slot and is async-signal-safe.
        unsafe { libc::__error() }
    }

    #[cfg(any(target_os = "android", target_os = "netbsd", target_os = "openbsd"))]
    fn errno_ptr() -> *mut libc::c_int {
        // SAFETY: `__errno` returns the calling thread's `errno` slot and is async-signal-safe.
        unsafe { libc::__errno() }
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "l4re",
        target_os = "hurd",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "android",
        target_os = "netbsd",
        target_os = "openbsd",
    )))]
    fn errno_ptr() -> *mut libc::c_int {
        std::ptr::null_mut()
    }

    extern "C" fn on_sigterm(_sig: libc::c_int) {
        let errno_slot = errno_ptr();
        let saved_errno = if errno_slot.is_null() {
            0
        } else {
            // SAFETY: `errno_slot` is non-null and points to the calling thread's `errno`.
            unsafe { *errno_slot }
        };

        IN_SIGTERM_HANDLER.fetch_add(1, Ordering::SeqCst);
        let fd = SIGTERM_PIPE_WRITE.load(Ordering::SeqCst);
        if fd >= 0 {
            let byte = BYTE_SIGTERM;
            // SAFETY: `libc::write` of 1 byte to a non-blocking pipe fd is async-signal-safe,
            // and `disarm_sigterm` spins until `IN_SIGTERM_HANDLER == 0` before closing `fd`.
            unsafe {
                let _ = libc::write(fd, (&raw const byte).cast(), 1);
            }
        }
        IN_SIGTERM_HANDLER.fetch_sub(1, Ordering::Release);

        if !errno_slot.is_null() {
            // SAFETY: restores the calling thread's original `errno` before returning.
            unsafe {
                *errno_slot = saved_errno;
            }
        }
    }

    /// Disarms `on_sigterm`, restores `SIG_DFL` if our handler is still installed,
    /// and waits for any in-flight signal handler to exit before the caller closes `write_fd`.
    /// Caller must hold `SIGTERM_LOCK`.
    fn disarm_sigterm() {
        SIGTERM_PIPE_WRITE.store(-1, Ordering::SeqCst);
        // SAFETY: queries and conditionally restores the process `SIGTERM` disposition.
        unsafe {
            let mut cur: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGTERM, std::ptr::null(), &raw mut cur) == 0
                && cur.sa_sigaction == on_sigterm as *const () as usize
            {
                let mut dfl: libc::sigaction = std::mem::zeroed();
                dfl.sa_sigaction = libc::SIG_DFL;
                libc::sigemptyset(&raw mut dfl.sa_mask);
                let _ = libc::sigaction(libc::SIGTERM, &raw const dfl, std::ptr::null_mut());
            }
        }
        while IN_SIGTERM_HANDLER.load(Ordering::SeqCst) != 0 {
            std::hint::spin_loop();
        }
    }

    pub(super) struct Guard {
        write_fd: i32,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            {
                let _lock = SIGTERM_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
                disarm_sigterm();
                let reader_finished = self.thread.as_ref().is_some_and(JoinHandle::is_finished);
                // SAFETY: `disarm_sigterm` ensured no signal handler can touch `self.write_fd`;
                // skip the shutdown byte if the reader already exited to avoid `EPIPE`/`SIGPIPE`.
                unsafe {
                    if !reader_finished {
                        let byte = BYTE_SHUTDOWN;
                        let _ = libc::write(self.write_fd, (&raw const byte).cast(), 1);
                    }
                    let _ = libc::close(self.write_fd);
                }
            }
            if let Some(handle) = self.thread.take() {
                handle.join().ok();
            }
        }
    }

    pub(super) fn install(stop: Arc<AtomicBool>, wake: Waker) -> Option<Guard> {
        let _lock = SIGTERM_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        if SIGTERM_PIPE_WRITE.load(Ordering::Acquire) >= 0 {
            return None;
        }
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element array for `libc::pipe`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        let (read_fd, write_fd) = (fds[0], fds[1]);
        // SAFETY: `fcntl` on freshly created pipe descriptors sets `FD_CLOEXEC` and `O_NONBLOCK`.
        let nonblock_ok = unsafe {
            let _ = libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC);
            let _ = libc::fcntl(write_fd, libc::F_SETFD, libc::FD_CLOEXEC);
            let flags = libc::fcntl(write_fd, libc::F_GETFL);
            flags >= 0 && libc::fcntl(write_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
        };
        if !nonblock_ok {
            // SAFETY: closing our own unused pipe descriptors when `O_NONBLOCK` fails.
            unsafe {
                let _ = libc::close(read_fd);
                let _ = libc::close(write_fd);
            }
            return None;
        }

        // Only install if the process hasn't installed a custom SIGTERM handler.
        // SAFETY: zeroed `sigaction` structs are valid inputs for `libc::sigaction`.
        let installed = unsafe {
            let mut prev: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGTERM, std::ptr::null(), &raw mut prev) != 0
                || prev.sa_sigaction != libc::SIG_DFL
            {
                false
            } else {
                SIGTERM_PIPE_WRITE.store(write_fd, Ordering::SeqCst);
                let mut next: libc::sigaction = std::mem::zeroed();
                next.sa_sigaction = on_sigterm as *const () as usize;
                next.sa_flags = libc::SA_RESETHAND | libc::SA_RESTART;
                libc::sigemptyset(&raw mut next.sa_mask);
                if libc::sigaction(libc::SIGTERM, &raw const next, std::ptr::null_mut()) == 0 {
                    true
                } else {
                    SIGTERM_PIPE_WRITE.store(-1, Ordering::SeqCst);
                    false
                }
            }
        };

        if !installed {
            // SAFETY: closing our own unused pipe descriptors.
            unsafe {
                let _ = libc::close(read_fd);
                let _ = libc::close(write_fd);
            }
            return None;
        }

        let thread = std::thread::Builder::new()
            .name("rune-headless-inspect-sig".into())
            .spawn(move || {
                let mut byte = 0u8;
                loop {
                    // SAFETY: `read_fd` is owned exclusively by this thread until closed below.
                    let n = unsafe { libc::read(read_fd, (&raw mut byte).cast(), 1) };
                    if n > 0 {
                        if byte == BYTE_SIGTERM {
                            stop.store(true, Ordering::Release);
                            (wake)();
                        }
                        break;
                    }
                    if n == 0
                        || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                    {
                        break;
                    }
                }
                // SAFETY: `read_fd` is owned exclusively by this thread.
                unsafe {
                    let _ = libc::close(read_fd);
                }
            })
            .ok();

        let Some(thread) = thread else {
            disarm_sigterm();
            // SAFETY: `disarm_sigterm` waited for any in-flight handler to exit before closing fds.
            unsafe {
                let _ = libc::close(read_fd);
                let _ = libc::close(write_fd);
            }
            return None;
        };

        Some(Guard { write_fd, thread: Some(thread) })
    }
}
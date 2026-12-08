//! What the whole app hears, not one window: a quit (`crate::quit`) and a reopen.

use super::*;

/// Drains pending `Tx::focus_window(key)` requests across all hosts (including hosts that finished
/// this turn, so `tx.focus_window("main"); tx.close_window();` or a call inside `on_close` still
/// activates the target), picks the latest request by monotonic order, and focuses the matching
/// live non-finished host. Returns the focused slot when `focus_host` targeted a shown window.
pub(super) fn focus_requested_host<H: ?Sized>(
    hosts: &mut [Option<Box<H>>],
    mut take_request: impl FnMut(&mut H) -> Option<(std::num::NonZeroU64, String)>,
    mut is_finished: impl FnMut(&H) -> bool,
    key_of: impl Fn(&H) -> Option<&str>,
    mut focus_host: impl FnMut(&mut H) -> bool,
) -> Option<usize> {
    let mut latest: Option<(std::num::NonZeroU64, String)> = None;
    for host in hosts.iter_mut().flatten() {
        if let Some((order, key)) = take_request(&mut **host)
            && latest.as_ref().is_none_or(|(prev, _)| order >= *prev)
        {
            latest = Some((order, key));
        }
    }
    let (_, target_key) = latest?;
    if target_key.is_empty() {
        return None;
    }
    let (slot, host) = hosts
        .iter_mut()
        .enumerate()
        .filter_map(|(i, h)| h.as_deref_mut().map(|h| (i, h)))
        .find(|(_, h)| !is_finished(h) && key_of(h) == Some(target_key.as_str()))?;
    focus_host(host).then_some(slot)
}

/// Syncs live `App::on_quit_request` / `App::on_quit_cleanup` hook presence and the live
/// loop-keeping host count into `crate::quit`.
pub(super) fn sync_quit_request_hooks(hosts: &[Option<Box<dyn AnyHost>>]) {
    let mut has_request = false;
    let mut has_cleanup = false;
    let mut live_main_hosts = 0usize;
    for host in hosts.iter().flatten() {
        if host.finished() {
            continue;
        }
        has_request |= host.has_quit_request();
        has_cleanup |= host.quit_cleanup_timeout().is_some();
        if host.keeps_loop() {
            live_main_hosts += 1;
        }
    }
    crate::quit::sync_hooks(has_request, has_cleanup, live_main_hosts);
}

/// Whether `WakeEvent::Reopen` and single-instance activation must be suppressed (during loop
/// exit or once an app quit / interactive quit cleanup phase has begun).
pub(super) const fn should_suppress_reopen(
    quitting: bool,
    exiting: bool,
    cleanup_active: bool,
) -> bool {
    quitting || exiting || cleanup_active
}

/// Outcome returned by the host-level quit-cleanup helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CleanupStep {
    /// Stay in the event loop waiting for outstanding tokens or the shared deadline (or no-op).
    KeepRunning,
    /// Cleanup completed, timed out, was skipped, or was cut short by `SessionEnd`: exit now.
    ExitNow { after: crate::quit::After, terminate_open: bool },
}

/// Collects `(slot, max_timeout)` for every host still in `hosts` with `App::on_quit_cleanup`
/// registered (including a last main window that closed this turn).
pub(super) fn collect_quit_cleanup_hooks(
    hosts: &[Option<Box<dyn AnyHost>>],
) -> (Vec<usize>, std::time::Duration) {
    let mut slots = Vec::new();
    let mut max_timeout = std::time::Duration::ZERO;
    for (slot, host) in hosts.iter().enumerate() {
        if let Some(host) = host.as_deref()
            && let Some(timeout) = host.quit_cleanup_timeout()
        {
            slots.push(slot);
            max_timeout = max_timeout.max(timeout);
        }
    }
    (slots, max_timeout)
}

fn finish_cleanup_effects(
    driver: &mut crate::quit::cleanup::CleanupDriver,
    effects: crate::machine::Effects<crate::quit::cleanup::CleanupEffect>,
) -> CleanupStep {
    use crate::quit::cleanup::{CleanupEffect, CleanupOutcome, CleanupState};
    let mut step = CleanupStep::KeepRunning;
    for effect in effects {
        match effect {
            CleanupEffect::CloseBarrier => driver.close_barrier(),
            CleanupEffect::ExitNow { after, terminate_open } => {
                match driver.state {
                    CleanupState::Done { outcome: CleanupOutcome::Completed, .. } => {
                        crate::marks::mark("quit.cleanup.done");
                    }
                    CleanupState::Done { outcome: CleanupOutcome::TimedOut, .. } => {
                        crate::marks::mark("quit.cleanup.timeout");
                    }
                    CleanupState::Done { outcome: CleanupOutcome::SessionEnd, .. } => {
                        crate::marks::mark("quit.cleanup.session_end");
                    }
                    _ => {}
                }
                step = CleanupStep::ExitNow { after, terminate_open };
            }
            CleanupEffect::DispatchHooks { .. } | CleanupEffect::ArmDeadline { .. } => {}
        }
    }
    step
}

/// Starts or joins an interactive quit cleanup phase across `hosts`.
///
/// Guarantees `on_quit` runs once before any `on_quit_cleanup` hook, hides every window unless it
/// opted into `keep_visible_during_quit_cleanup`, hands each registered hook a `QuitCleanup`
/// token backed by one shared barrier and one bounded deadline (`max` of registered timeouts),
/// skips cleanup on `QuitReason::SessionEnd` or when zero hooks exist, and coalesces repeated
/// quit requests without re-running hooks or extending the deadline.
#[allow(clippy::too_many_arguments)]
pub(super) fn begin_quit_cleanup_hosts(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    driver: &mut crate::quit::cleanup::CleanupDriver,
    after: crate::quit::After,
    reason: crate::QuitReason,
    terminate_open: bool,
    now: crate::time::Instant,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    mut send: impl FnMut(crate::quit::Event) -> Vec<crate::quit::Effect>,
    mut run_cleanup: impl FnMut(&mut dyn AnyHost, crate::QuitCleanup),
) -> CleanupStep {
    use crate::quit::cleanup::{CleanupBarrier, CleanupEffect, CleanupEvent};
    use crate::quit::{Effect, Event};

    let (slots, max_timeout) = collect_quit_cleanup_hooks(hosts);
    let effects = driver.send(CleanupEvent::Start {
        hook_count: slots.len(),
        timeout: max_timeout,
        reason,
        after,
        terminate_open,
        now,
    });
    let mut dispatch_attempt = None;
    let mut immediate_exit = None;
    for effect in effects {
        match effect {
            CleanupEffect::DispatchHooks { attempt } => dispatch_attempt = Some(attempt),
            CleanupEffect::CloseBarrier => driver.close_barrier(),
            CleanupEffect::ExitNow { after, terminate_open } => {
                immediate_exit = Some((after, terminate_open));
            }
            CleanupEffect::ArmDeadline { .. } => {}
        }
    }
    let Some(attempt) = dispatch_attempt else {
        // Either skipped (0 hooks / SessionEnd), coalesced into an active quit, or cut short by
        // a mid-cleanup SessionEnd.
        if immediate_exit.is_some() {
            for host in hosts.iter_mut().flatten() {
                host.vanish();
            }
            crate::marks::mark("quit.hidden");
        }
        for effect in send(Event::Start { ending: false, after, reason }) {
            if effect == Effect::RunHooks {
                for host in hosts.iter_mut().flatten() {
                    host.quit_hook();
                }
                crate::marks::mark("quit.hooks");
                send(Event::HooksRan);
            }
        }
        return match immediate_exit {
            Some((after, terminate_open)) => CleanupStep::ExitNow { after, terminate_open },
            None => CleanupStep::KeepRunning,
        };
    };

    for host in hosts.iter_mut().flatten() {
        host.cancel_menus();
        if !host.keep_visible_during_quit_cleanup() {
            host.vanish();
        }
    }
    crate::marks::mark("quit.hidden");
    for effect in send(Event::Start { ending: false, after, reason }) {
        if effect == Effect::RunHooks {
            for host in hosts.iter_mut().flatten() {
                host.quit_hook();
            }
            crate::marks::mark("quit.hooks");
            send(Event::HooksRan);
        }
    }

    let barrier = CleanupBarrier::new(slots.len(), wake);
    let tokens = barrier.tokens(slots.len());
    driver.set_barrier(Arc::clone(&barrier));
    crate::marks::mark("quit.cleanup.start");
    for (slot, token) in slots.into_iter().zip(tokens) {
        if let Some(Some(host)) = hosts.get_mut(slot) {
            run_cleanup(&mut **host, token);
        }
    }
    let remaining = barrier.remaining();
    let post = driver.send(CleanupEvent::HooksDispatched {
        attempt,
        remaining,
        now,
    });
    finish_cleanup_effects(driver, post)
}

/// Polls an active quit cleanup phase against remaining tokens and `now`.
pub(super) fn poll_quit_cleanup_hosts(
    driver: &mut crate::quit::cleanup::CleanupDriver,
    now: crate::time::Instant,
) -> CleanupStep {
    let effects = driver.poll(now);
    finish_cleanup_effects(driver, effects)
}

/// Cuts an active interactive quit cleanup phase short for an OS `QuitReason::SessionEnd`.
pub(super) fn abort_quit_cleanup_hosts(
    driver: &mut crate::quit::cleanup::CleanupDriver,
) -> CleanupStep {
    let effects = driver.send(crate::quit::cleanup::CleanupEvent::SessionEnd);
    finish_cleanup_effects(driver, effects)
}

/// Syncs quit-request hooks and installs the platform quit listeners into the event loop proxy.
pub(super) fn install_quit(hosts: &[Option<Box<dyn AnyHost>>], proxy: &EventLoopProxy<WakeEvent>) {
    sync_quit_request_hooks(hosts);
    let quit_proxy = proxy.clone();
    let req_proxy = proxy.clone();
    crate::quit::install(
        move |ending| quit_proxy.send_event(WakeEvent::Quit(ending)).is_ok(),
        move || req_proxy.send_event(WakeEvent::QuitRequest).is_ok(),
    );
}

/// Delivers a system [`PowerEvent`](crate::PowerEvent) to every live non-finished host in
/// registration order.
pub(super) fn power_hosts<H: ?Sized>(
    hosts: &mut [Option<Box<H>>],
    event: crate::PowerEvent,
    mut deliver: impl FnMut(&mut H, crate::PowerEvent),
    mut is_finished: impl FnMut(&H) -> bool,
) {
    for host in hosts.iter_mut().flatten() {
        if is_finished(&**host) {
            continue;
        }
        deliver(&mut **host, event);
    }
}

/// Asks live non-finished hosts in registration order until the first host returns
/// `QuitResponse::Defer` (short-circuiting so multiple windows never stack competing prompts)
/// or all return `QuitResponse::Quit`. Returns `true` to allow the quit and `false` to defer.
pub(super) fn quit_request_hosts<H: ?Sized>(
    hosts: &mut [Option<Box<H>>],
    mut ask: impl FnMut(&mut H) -> Option<crate::QuitResponse>,
    mut is_finished: impl FnMut(&H) -> bool,
) -> bool {
    for host in hosts.iter_mut().flatten() {
        if is_finished(&**host) {
            continue;
        }
        if ask(&mut **host) == Some(crate::QuitResponse::Defer) {
            return false;
        }
    }
    true
}

pub(super) fn quit_hosts(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    ending: bool,
    hide: bool,
    exiting: bool,
    reason: crate::QuitReason,
    mut send: impl FnMut(crate::quit::Event) -> Vec<crate::quit::Effect>,
) -> bool {
    use crate::quit::{After, Effect, Event};
    if hide {
        for host in hosts.iter_mut().flatten() { host.vanish(); }
        crate::marks::mark("quit.hidden");
    }
    let mut exit = false;
    for effect in send(Event::Start { ending, after: After::Exit, reason }) {
        match effect {
            Effect::RunHooks => {
                for host in hosts.iter_mut().flatten() { host.quit_hook(); }
                crate::marks::mark("quit.hooks");
                send(Event::HooksRan);
            }
            Effect::CloseAndExit => {
                if !exiting {
                    for host in hosts.iter_mut().flatten() { host.terminate(); }
                    exit = true;
                }
                send(Event::WindowsClosed);
            }
            // Only the loop's end relaunches.
            Effect::Relaunch => {}
        }
    }
    exit
}

/// Runs every registered `App::on_display_close` hook once on the UI thread, in registration
/// order, draining them so later exit steps never invoke them again.
pub(super) fn run_display_close(hooks: &mut Vec<crate::app::OnDisplayClose>) {
    for hook in hooks.drain(..) {
        hook();
    }
}

/// Starts the app's quit when its last main window has finished, runs `App::on_display_close`
/// hooks before dropping finished hosts when the loop is ending (unless `exiting` is already
/// true, in which case `exiting_hosts` runs them after `on_quit`), and returns whether the event
/// loop must exit.
pub(super) fn cleanup_hosts(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    on_display_close: &mut Vec<crate::app::OnDisplayClose>,
    run_quit: bool,
    exiting: bool,
    fast_exit: bool,
    mut send: impl FnMut(crate::quit::Event) -> Vec<crate::quit::Effect>,
) -> bool {
    let no_main = !hosts.iter().flatten().any(|h| h.keeps_loop() && !h.finished());
    if no_main && run_quit {
        for host in hosts.iter_mut().flatten() {
            if host.finished() { host.cancel_menus(); }
        }
        // The app ends with its last main window: every window still in the list (including the
        // one that closed this turn) runs `App::on_quit`, then windows still open close as their
        // close button would. A quit already asked to exit and skips their close hooks; a startup
        // failure ends without running quit hooks.
        quit_hosts(hosts, false, true, false, crate::QuitReason::User, &mut send);
        for host in hosts.iter_mut().flatten() { host.terminate(); }
    }
    if no_main && !exiting {
        for host in hosts.iter_mut().flatten() { host.release_window_hook(); }
        display_queue::stop_all();
        run_display_close(on_display_close);
    }
    // The last window closing ends a fast-exiting app: its host isn't dropped first, which
    // tore down its window, swap chain and device (~37 ms) before the process ended anyway.
    let ending = no_main && fast_exit;
    for host in hosts.iter_mut() {
        if let Some(h) = host.as_mut().filter(|h| h.finished()) {
            h.cancel_menus();
            if !ending { *host = None; }
        }
    }
    sync_quit_request_hooks(hosts);
    no_main
}

/// What `Windows::exiting` does once the event loop starts shutting down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExitStep {
    /// Normal fast exit: hooks ran, menus cancelled; call `crate::quit::end_fast` now.
    FastExit,
    /// Orderly teardown (an app that called `orderly_exit`, or an error exit that must return to
    /// `finish_run`): clear hosts, shut down clipboard, and relaunch when `relaunch` is true.
    Orderly { relaunch: bool },
}

/// Whether `Windows::exiting` is ending because of an error rather than a normal quit:
/// - a startup window creation failure (`has_startup_error`),
/// - a fatal Wayland display error captured from the connection (`has_display_error`), or
/// - winit ending the event loop on its own (`loop_exiting && !quitting`, such as an X11 or
///   Wayland `ExitFailure` where Rune never started a quit).
pub(super) fn is_error_exit(
    has_startup_error: bool,
    has_display_error: bool,
    loop_exiting: bool,
    quitting: bool,
) -> bool {
    has_startup_error || has_display_error || (loop_exiting && !quitting)
}

/// Flags describing why `Windows::exiting` was entered.
#[derive(Clone, Copy, Debug)]
pub(super) struct ExitFlags {
    pub(super) has_startup_error: bool,
    pub(super) has_display_error: bool,
    pub(super) loop_exiting: bool,
    pub(super) quitting: bool,
    pub(super) fast_exit: bool,
}

/// Runs the host-level steps of `Windows::exiting` and decides whether the process ends through
/// fast exit or returns from the event loop for orderly teardown / error reporting.
pub(super) fn exiting_hosts(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    on_display_close: &mut Vec<crate::app::OnDisplayClose>,
    flags: ExitFlags,
    mut send: impl FnMut(crate::quit::Event) -> Vec<crate::quit::Effect>,
) -> ExitStep {
    crate::quit::set_has_quit_request_hooks(false);
    crate::quit::cleanup::reset_globals();
    let error_exit = is_error_exit(flags.has_startup_error, flags.has_display_error, flags.loop_exiting, flags.quitting);
    if !error_exit {
        // Every quit ends here, so the windows still open run `App::on_quit` first, unless the
        // quit's hooks already ran (a Windows logoff, the last window closing).
        let _ = quit_hosts(hosts, false, true, flags.loop_exiting, crate::QuitReason::Unknown, &mut send);
        // Rune didn't ask to exit, so the OS is ending the app: macOS Quit, Cmd-Q, the Dock's
        // Quit, logout. Windows close as their close button would, before the clipboard stops.
        if !flags.loop_exiting {
            for host in hosts.iter_mut().flatten() { host.terminate(); }
        }
    }
    for host in hosts.iter_mut().flatten() { host.cancel_menus(); }
    for host in hosts.iter_mut().flatten() { host.release_window_hook(); }
    display_queue::stop_all();
    run_display_close(on_display_close);
    if !error_exit && flags.fast_exit {
        return ExitStep::FastExit;
    }
    let relaunch = !error_exit
        && send(crate::quit::Event::Exited).contains(&crate::quit::Effect::Relaunch);
    ExitStep::Orderly { relaunch }
}

/// Runs the ordered Wayland surface teardown sequence before `crate::quit::end_fast` ends the
/// process: releases each host's native Wayland surface, reaps closed winit `WindowState`s,
/// shuts down Rune's global Wayland helpers, and performs a bounded `wl_display.sync` roundtrip
/// so the compositor processes every destroy and clears keyboard focus while the client socket is
/// still open. No-op off Wayland.
#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
pub(super) fn prepare_fast_exit_wayland_with(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    wayland: bool,
    reap_winit_windows: impl FnOnce(),
    shutdown_wayland_globals: impl FnOnce(),
    sync_display: impl FnOnce(),
) {
    if !wayland {
        return;
    }
    for host in hosts.iter_mut().flatten() {
        host.release_wayland_surface();
    }
    reap_winit_windows();
    shutdown_wayland_globals();
    sync_display();
}

/// Reaps closed Wayland `WindowState`s from winit, tears down Rune's global Wayland helpers,
/// and (when running on a live Wayland display) waits for a bounded `wl_display.sync` roundtrip.
/// No-op off Unix/Wayland desktop targets.
pub(super) fn finish_wayland_teardown(event_loop: &ActiveEventLoop, has_display_error: bool) {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        winit::platform::wayland::ActiveEventLoopExtWayland::reap_closed_wayland_windows(event_loop);
        crate::platform::wayland::teardown::shutdown_globals();
        if let Ok(display) = winit::raw_window_handle::HasDisplayHandle::display_handle(event_loop) {
            if !has_display_error && is_wayland(event_loop) {
                let _ = crate::platform::wayland::teardown::sync_display(
                    display.as_raw(),
                    crate::platform::wayland::teardown::SYNC_TIMEOUT,
                );
            }
            // Any external `Arc<SharedGlobals>` handle that outlives `finish_orderly_exiting`
            // will drop after winit disconnects `wl_display`; mark it dead now so its `Drop`
            // skips `libwayland-client` calls. Normal exits already dropped the last handle above.
            if let winit::raw_window_handle::RawDisplayHandle::Wayland(wl) = display.as_raw() {
                crate::platform::layer_shell::SharedGlobals::mark_display_dead(wl.display.as_ptr() as usize);
            }
        }
    }
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let _ = (event_loop, has_display_error);
}

/// Tears down Wayland surfaces, helpers, and flushes/syncs the display before fast exit calls
/// `_exit`. No-op off Wayland (Windows, macOS, X11 keep full fast exit with zero teardown work).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn prepare_fast_exit_wayland(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    event_loop: &ActiveEventLoop,
) {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    prepare_fast_exit_wayland_with(
        hosts,
        is_wayland(event_loop),
        || winit::platform::wayland::ActiveEventLoopExtWayland::reap_closed_wayland_windows(event_loop),
        crate::platform::wayland::teardown::shutdown_globals,
        || {
            if let Ok(display) = winit::raw_window_handle::HasDisplayHandle::display_handle(event_loop) {
                let _ = crate::platform::wayland::teardown::sync_display(
                    display.as_raw(),
                    crate::platform::wayland::teardown::SYNC_TIMEOUT,
                );
            }
        },
    );
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let _ = (hosts, event_loop);
}

/// Runs the non-blocking orderly teardown steps inside `Windows::exiting` before the event loop
/// returns and `shutdown_prewarm()` begins its bounded wait: drops every host (windows and
/// overlays), removes every live tray icon so nothing stays visible on screen during a slow or
/// hung warm-up drain, shuts down platform helpers, and hands off relaunch / single-instance exit.
pub(super) fn finish_orderly_exiting(
    hosts: &mut Vec<Option<Box<dyn AnyHost>>>,
    relaunch: bool,
    remove_trays: impl FnOnce(),
    shutdown_platform: impl FnOnce(),
    spawn_relaunch: impl FnOnce(),
    mark_instance_exited: impl FnOnce(),
) {
    hosts.clear();
    remove_trays();
    shutdown_platform();
    if relaunch {
        spawn_relaunch();
    }
    mark_instance_exited();
}

impl Windows {
    /// The app starts to quit (`crate::quit`): every open window (and any window whose close this
    /// turn ended the app) runs `App::on_quit`, once per quit. A session ending now (`ending`)
    /// then closes the windows as their close buttons would, before the loop ends, as a macOS
    /// logout does: the OS may end the process next. With `hide`, every window leaves the screen
    /// first, so the quit looks done the moment it starts and the hooks run unseen.
    pub(super) fn quit(&mut self, event_loop: &ActiveEventLoop, ending: bool, hide: bool) {
        self.cancel_wayland_flash_for_session_end(event_loop);
        let was_cleanup_active = self.quit_cleanup.is_active();
        let cleanup_step = abort_quit_cleanup_hosts(&mut self.quit_cleanup);
        if quit_hosts(
            &mut self.hosts,
            ending,
            hide || was_cleanup_active,
            event_loop.exiting(),
            crate::QuitReason::SessionEnd,
            crate::quit::send,
        ) {
            event_loop.exit();
        } else if let CleanupStep::ExitNow { terminate_open, .. } = cleanup_step {
            self.finish_quit_cleanup_exit(event_loop, terminate_open);
        }
    }

    /// Starts or joins an interactive quit cleanup phase across all hosts.
    pub(super) fn begin_quit_cleanup(
        &mut self,
        event_loop: &ActiveEventLoop,
        after: crate::quit::After,
        reason: crate::QuitReason,
        terminate_open: bool,
    ) {
        let wake_proxy = self.proxy.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            wake_proxy.send_event(WakeEvent::QuitCleanup).ok();
        });
        let step = begin_quit_cleanup_hosts(
            &mut self.hosts,
            &mut self.quit_cleanup,
            after,
            reason,
            terminate_open,
            crate::time::now(),
            Some(wake),
            crate::quit::send,
            |host, token| host.quit_cleanup_hook(event_loop, token),
        );
        if let CleanupStep::ExitNow { terminate_open, .. } = step {
            self.finish_quit_cleanup_exit(event_loop, terminate_open);
        }
    }

    /// Checks whether all outstanding `QuitCleanup` tokens finished or the shared deadline expired.
    pub(super) fn poll_quit_cleanup(&mut self, event_loop: &ActiveEventLoop) {
        if event_loop.exiting() || !self.quit_cleanup.is_active() {
            return;
        }
        if let CleanupStep::ExitNow { terminate_open, .. } =
            poll_quit_cleanup_hosts(&mut self.quit_cleanup, crate::time::now())
        {
            self.finish_quit_cleanup_exit(event_loop, terminate_open);
        }
    }

    pub(super) fn finish_quit_cleanup_exit(
        &mut self,
        event_loop: &ActiveEventLoop,
        terminate_open: bool,
    ) {
        for host in self.hosts.iter_mut().flatten() {
            host.vanish();
        }
        if terminate_open {
            for host in self.hosts.iter_mut().flatten() {
                host.terminate();
            }
        }
        for host in self.hosts.iter_mut().flatten() {
            host.cancel_menus();
        }
        if !crate::quit::programmatic_quit() {
            event_loop.exit();
        }
    }

    /// Handles a pending macOS `NSTerminateLater` quit request: asks live non-finished hosts in
    /// registration order until one defers or all allow, enters the interactive quit cleanup phase
    /// when applicable (replying `NO` so AppKit returns to `kCFRunLoopDefaultMode` while Rune holds
    /// the event loop open), and schedules the single native reply.
    pub(super) fn quit_request(&mut self, event_loop: &ActiveEventLoop) {
        let Some(reason) = crate::quit::quit_request_asking_reason() else {
            return;
        };
        if self.quit_cleanup.is_active() {
            if reason.is_session_end() {
                let _ = abort_quit_cleanup_hosts(&mut self.quit_cleanup);
                for host in self.hosts.iter_mut().flatten() {
                    host.vanish();
                }
                crate::quit::finish_quit_request(true);
            } else {
                crate::quit::finish_quit_request(false);
            }
            return;
        }
        let allow = quit_request_hosts(
            &mut self.hosts,
            |h| {
                if crate::quit::cleanup::has_pending_quit() {
                    return Some(crate::QuitResponse::Quit);
                }
                h.quit_request_hook(event_loop, reason)
            },
            |h| h.finished(),
        );
        let pending = crate::quit::cleanup::take_pending_quit();
        if pending.is_none() && !allow {
            crate::quit::finish_quit_request(false);
            return;
        }
        let after = pending.map_or(crate::quit::After::Exit, |p| p.after);
        let merged_reason = pending.map_or(reason, |p| reason.merge(p.reason));
        let terminate_open = pending.is_none();
        let has_cleanup = !collect_quit_cleanup_hooks(&self.hosts).0.is_empty();
        if !merged_reason.is_session_end() && has_cleanup {
            self.begin_quit_cleanup(event_loop, after, merged_reason, terminate_open);
            crate::quit::finish_quit_request(!self.quit_cleanup.is_active());
            return;
        }
        if after == crate::quit::After::Relaunch {
            let _ = crate::quit::send(crate::quit::Event::Start {
                ending: false,
                after,
                reason: merged_reason,
            });
        }
        crate::quit::finish_quit_request(true);
    }

    /// Delivers a system sleep, wake, or screen-lock transition to every live host's
    /// `App::on_power` hook.
    pub(super) fn power(&mut self, event_loop: &ActiveEventLoop, event: crate::PowerEvent) {
        power_hosts(
            &mut self.hosts,
            event,
            |h, ev| h.power_hook(event_loop, ev),
            |h| h.finished(),
        );
    }

    /// Delivers an OS clipboard change notification to every live host's
    /// `App::on_clipboard_change` hook.
    pub(super) fn clipboard_change(&mut self, event_loop: &ActiveEventLoop) {
        for host in self.hosts.iter_mut().flatten() {
            if !host.finished() {
                host.clipboard_change_hook(event_loop);
            }
        }
    }

    /// The app was reopened: every `on_reopen` hook runs, then, unless one handled it or the
    /// app is an accessory, the default brings back a window when none shows (`reopen::target`).
    pub(super) fn reopen(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let flash_quit_pending = self.deferred_flash_quit.is_pending();
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let flash_quit_pending = false;
        if should_suppress_reopen(
            crate::quit::quitting(),
            event_loop.exiting(),
            self.quit_cleanup.is_active() || flash_quit_pending,
        ) {
            #[cfg(target_os = "linux")]
            crate::open_url::instance::reopen_done();
            return;
        }
        let candidates = |hosts: &[Option<Box<dyn AnyHost>>]| -> Vec<_> {
            hosts.iter().map(|h| h.as_ref().map(|h| h.reopen_candidate()).unwrap_or_default()).collect()
        };
        let has_visible = crate::platform::reopen::has_visible(&candidates(&self.hosts));
        let mut handled = false;
        for host in self.hosts.iter_mut().flatten() {
            handled |= host.reopen_hook(event_loop, has_visible);
        }
        if handled || event_loop.exiting() {
            // Linux: a window the hook opened takes the launch's token; then it goes.
            #[cfg(target_os = "linux")]
            {
                if handled && !event_loop.exiting() {
                    for host in self.hosts.iter_mut().flatten() { host.apply_pending(event_loop); }
                }
                crate::open_url::instance::reopen_done();
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if crate::platform::reopen::accessory() { return; }
        // The default sees what the hooks did, to other windows too.
        for host in self.hosts.iter_mut().flatten() { host.apply_pending(event_loop); }
        if event_loop.exiting() { return; }
        #[cfg(target_os = "macos")]
        crate::platform::reopen::unhide();
        let windows = candidates(&self.hosts);
        if let Some(Some(host)) = crate::platform::reopen::target(&windows).and_then(|i| self.hosts.get_mut(i)) {
            host.reopen(event_loop);
        } else {
            // Linux: a launch that came with an activation token brings a window that already
            // shows forward with it, as the activation that comes with a reopen does on macOS.
            #[cfg(target_os = "linux")]
            if crate::open_url::instance::token_waiting()
                && let Some(Some(host)) = windows.iter().position(|w| w.reopenable && w.visible).and_then(|i| self.hosts.get_mut(i))
            {
                host.reopen(event_loop);
            }
        }
        // Windows: a launch while the app runs brings its front window forward, restored, as
        // AppKit's activation does on macOS; the launch let this process take the foreground.
        #[cfg(target_os = "windows")]
        crate::open_url::instance::raise_front();
        #[cfg(target_os = "linux")]
        crate::open_url::instance::reopen_done();
    }
}

#[cfg(test)]
#[path = "app_events_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "quit_request_tests.rs"]
mod quit_request_tests;

#[cfg(test)]
#[path = "quit_cleanup_tests.rs"]
mod quit_cleanup_tests;

#[cfg(test)]
#[path = "wayland_teardown_tests.rs"]
mod wayland_teardown_tests;

//! Host-level quit and exit steps: `quit_hosts`, last-window cleanup, `Windows::exiting` and the
//! Wayland teardown that runs before fast exit.

use super::*;

/// Flushes the pending Core Animation transaction on macOS after hiding windows so they leave
/// the screen before blocking quit or quit-cleanup hooks run on the UI thread.
pub(super) fn flush_hidden_windows() {
    #[cfg(target_os = "macos")]
    crate::platform::macos::flush_present_transaction();
}

#[doc(hidden)] pub fn quit_hosts(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    ending: bool,
    hide: bool,
    exiting: bool,
    reason: crate::QuitReason,
    mut send: impl FnMut(crate::quit::Event) -> Vec<crate::quit::Effect>,
) -> bool {
    use crate::quit::{After, Effect, Event};
    if hide {
        let mut hid = false;
        for host in hosts.iter_mut().flatten() {
            host.vanish();
            hid = true;
        }
        if hid { flush_hidden_windows(); }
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

/// Whether windows should vanish before quit hooks run: always on orderly quits and normal fast
/// exits, and skipped when `fast_exit_hide_after_last(true)` keeps pixels on screen through
/// `fast_exit`'s final flush for a seamless update handoff.
#[doc(hidden)] pub const fn hide_before_quit_hooks(fast_exit: bool, hide_after_last: bool) -> bool {
    !(fast_exit && hide_after_last)
}

/// Runs every registered `App::on_display_close` hook once on the UI thread, in registration
/// order, draining them so later exit steps never invoke them again.
#[doc(hidden)] pub fn run_display_close(hooks: &mut Vec<crate::app::OnDisplayClose>) {
    for hook in hooks.drain(..) {
        hook();
    }
}

/// Starts the app's quit when its last main window has finished, runs `App::on_display_close`
/// hooks before dropping finished hosts when the loop is ending (unless `exiting` is already
/// true, in which case `exiting_hosts` runs them after `on_quit`), and returns whether the event
/// loop must exit.
#[doc(hidden)] pub fn cleanup_hosts(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    on_display_close: &mut Vec<crate::app::OnDisplayClose>,
    run_quit: bool,
    exiting: bool,
    fast_exit: bool,
    mut send: impl FnMut(crate::quit::Event) -> Vec<crate::quit::Effect>,
) -> bool {
    let no_main = !hosts.iter().flatten().any(|h| h.keeps_loop() && !h.finished());
    if !no_main {
        for host in hosts.iter_mut().flatten() {
            if !host.finished() {
                host.reap_if_orphaned_owner();
            }
        }
    }
    if no_main && run_quit {
        for host in hosts.iter_mut().flatten() {
            if host.finished() { host.cancel_menus(); }
        }
        // The app ends with its last main window: every window still in the list (including the
        // one that closed this turn) runs `App::on_quit`, then windows still open close as their
        // close button would. A quit already asked to exit and skips their close hooks; a startup
        // failure ends without running quit hooks.
        let hide = hide_before_quit_hooks(fast_exit, crate::quit::fast_exit_hides_after_last());
        quit_hosts(hosts, false, hide, false, crate::QuitReason::User, &mut send);
        for host in hosts.iter_mut().flatten() { host.terminate(); }
    }
    if no_main && !exiting {
        for host in hosts.iter_mut().flatten() { host.release_window_hook(); }
        display_queue::stop_all();
        crate::window::shell_hooks::desktop_pointer_shutdown();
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
#[doc(hidden)] pub enum ExitStep {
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
#[doc(hidden)] pub fn is_error_exit(
    has_startup_error: bool,
    has_display_error: bool,
    loop_exiting: bool,
    quitting: bool,
) -> bool {
    has_startup_error || has_display_error || (loop_exiting && !quitting)
}

/// Flags describing why `Windows::exiting` was entered.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct ExitFlags {
    #[doc(hidden)] pub has_startup_error: bool,
    #[doc(hidden)] pub has_display_error: bool,
    #[doc(hidden)] pub loop_exiting: bool,
    #[doc(hidden)] pub quitting: bool,
    #[doc(hidden)] pub fast_exit: bool,
}

/// Runs the host-level steps of `Windows::exiting` and decides whether the process ends through
/// fast exit or returns from the event loop for orderly teardown / error reporting.
#[doc(hidden)] pub fn exiting_hosts(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    on_display_close: &mut Vec<crate::app::OnDisplayClose>,
    flags: ExitFlags,
    mut send: impl FnMut(crate::quit::Event) -> Vec<crate::quit::Effect>,
) -> ExitStep {
    crate::quit::set_has_quit_request_hooks(false);
    crate::quit::reset_quit_request();
    crate::quit::cleanup::reset_globals();
    let error_exit = is_error_exit(flags.has_startup_error, flags.has_display_error, flags.loop_exiting, flags.quitting);
    if !error_exit {
        // Every quit ends here, so the windows still open run `App::on_quit` first, unless the
        // quit's hooks already ran (a Windows logoff, the last window closing).
        let hide = hide_before_quit_hooks(flags.fast_exit, crate::quit::fast_exit_hides_after_last());
        let _ = quit_hosts(hosts, false, hide, flags.loop_exiting, crate::QuitReason::Unknown, &mut send);
        // Rune didn't ask to exit, so the OS is ending the app: macOS Quit, Cmd-Q, the Dock's
        // Quit, logout. Windows close as their close button would, before the clipboard stops.
        if !flags.loop_exiting {
            for host in hosts.iter_mut().flatten() { host.terminate(); }
        }
    }
    for host in hosts.iter_mut().flatten() { host.cancel_menus(); }
    for host in hosts.iter_mut().flatten() { host.release_window_hook(); }
    display_queue::stop_all();
    crate::window::shell_hooks::desktop_pointer_shutdown();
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
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub fn prepare_fast_exit_wayland_with(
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
#[doc(hidden)] pub fn finish_wayland_teardown(event_loop: &ActiveEventLoop, has_display_error: bool) {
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
            if let Some(wl) = winit::platform::wayland::ActiveEventLoopExtWayland::wayland_display_ptr(event_loop) {
                crate::platform::layer_shell::SharedGlobals::mark_display_dead(wl.as_ptr().addr());
            }
        }
    }
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let _ = (event_loop, has_display_error);
}

/// Tears down Wayland surfaces, helpers, and flushes/syncs the display before fast exit calls
/// `_exit`. No-op off Wayland (Windows, macOS, X11 keep full fast exit with zero teardown work).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn prepare_fast_exit_wayland(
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
#[doc(hidden)] pub fn finish_orderly_exiting(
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

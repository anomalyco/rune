#[cfg(not(target_arch = "wasm32"))]
use super::{Effect, Event, cleanup, relaunch, send};

static FAST_EXIT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// How a quitting app ends: fast, unless it asked for an orderly exit (`orderly_exit`).
static ORDERLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether a fast exit keeps windows on screen until `last` finishes (for update handoff) instead
/// of hiding them before `on_quit` and `last`.
static HIDE_AFTER_LAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What a fast exit runs last: once the app has quit, every window has hidden (as the quit
/// started) and run its `App::on_quit`, the clipboard has handed over what it holds, tray icons
/// have left the notification area and a relaunch has started, `last` runs (the app's final
/// durable write, a trace) and the process ends at once. Windows, GPU devices, threads and memory
/// aren't dropped: the OS takes them back, which on Windows skips tens to hundreds of milliseconds
/// of destructors and graphics-driver `DllMain` detach, and a window is gone the moment its quit
/// is done. Every normal quit ends this way unless the app calls [`orderly_exit`]; `fast_exit`
/// only adds `last`. Startup window creation failures and lost display connections bypass fast
/// exit so `try_run` returns the error and `run` prints it to stderr and exits 1. Nothing after
/// a normal event loop exit runs, so whatever the app does there belongs in `last` or its quit
/// hooks. Set it once, before the app runs; a later call does nothing. On the web the page's own
/// lifetime applies instead.
pub fn fast_exit(last: fn()) {
    FAST_EXIT.set(last).ok();
}

/// Tears the process down in order when the app quits instead of ending it at once (the default,
/// [`fast_exit`]): windows, GPU devices and threads are dropped and `run` returns, for an app with
/// work after `run` or destructors that must run. Call it before the app runs.
///
/// Windows, overlays and tray icons are hidden and removed before exit waits for any in-flight
/// background GPU warm-up. Warm-up is cancelled as soon as the event loop begins exiting, and
/// exit waits up to 10 seconds for those warm-up threads to finish so slow driver or shader
/// startup under load drains cleanly and `run` returns. As a last resort against a driver call
/// that is truly hung, if a warm-up thread has still not exited after 10 seconds, Rune logs to
/// stderr and ends the process immediately (`_exit` on Unix, `TerminateProcess` on Windows)
/// without running destructors under the stuck thread or returning from `run`.
pub fn orderly_exit() {
    ORDERLY.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Controls whether a fast exit hides this process's windows after the [`fast_exit`] callback
/// finishes instead of before quit hooks and `last` run.
///
/// Defaults to `false` so normal quits vanish off screen immediately before durable storage
/// flushes. Call `fast_exit_hide_after_last(true)` right before quitting for an in-place update
/// handoff so the outgoing window stays calmly on screen during the final storage/handoff flush
/// (avoiding a blank desktop gap), then orders out and flushes Core Animation immediately before
/// process exit.
pub fn fast_exit_hide_after_last(hide_after_last: bool) {
    HIDE_AFTER_LAST.store(hide_after_last, std::sync::atomic::Ordering::Release);
}

/// Whether fast exit defers window hiding until after `last()` finishes.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn fast_exit_hides_after_last() -> bool {
    HIDE_AFTER_LAST.load(std::sync::atomic::Ordering::Acquire)
}

/// The app's last step before a fast exit: its `fast_exit`, or nothing; none for an orderly exit.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn fast_exit_hook() -> Option<fn()> {
    if ORDERLY.load(std::sync::atomic::Ordering::Relaxed) { return None; }
    Some(FAST_EXIT.get().copied().unwrap_or(|| {}))
}

#[cfg(not(target_arch = "wasm32"))]
fn hide_own_windows_for_fast_exit() {
    // The windows go now, not when the process's threads are torn down (Wayland surfaces were
    // already released and synced in `Windows::exiting` while winit's display handle is in scope).
    #[cfg(target_os = "windows")]
    crate::platform::win32::destroy_own_windows();
    #[cfg(target_os = "macos")]
    super::mac::order_out_own_windows();
}

/// Runs fast-exit window hiding, system teardown, and `last` in the requested order so tests can
/// verify both normal immediate-hide quits and update-handoff hide-after-flush quits without
/// terminating the process.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn run_fast_exit_sequence(
    hide_after_last: bool,
    mut hide: impl FnMut(),
    teardown: impl FnOnce(),
    last: impl FnOnce(),
) {
    if !hide_after_last {
        hide();
    }
    teardown();
    crate::marks::mark("quit.last");
    last();
    if hide_after_last {
        hide();
    }
}

/// A fast exit, once the windows' hooks ran and the loop is ending: what must leave the system
/// tidy goes in order (the clipboard's hand-over, tray icons, a relaunch), then the app's
/// `last`, then the process ends without dropping a window, a device or an allocation.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn end_fast(last: fn()) -> ! {
    run_fast_exit_sequence(
        fast_exit_hides_after_last(),
        hide_own_windows_for_fast_exit,
        || {
            // What the loop's end does for an orderly exit (`event_loop::run_configured`).
            crate::app::tooling_hooks::flush_interaction();
            crate::platform::ready_signal::clear();
            // Fast exit is only invoked by the desktop event loop (`window::handler::lifecycle`).
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            {
                crate::overlay::runtime_hooks::shell_presenters::clipboard_shutdown();
                crate::window::shell_hooks::tray_remove_all();
                crate::overlay::runtime_hooks::shell_presenters::native_menu_shutdown();
            }
            if send(Event::Exited).contains(&Effect::Relaunch) {
                relaunch::spawn();
            }
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            crate::window::shell_hooks::instance_exited();
        },
        last,
    );
    end_process()
}

/// Ends this process now with exit code 0 (3 when `RUNE_LOOP_CHECK=2` found a differing picture,
/// `render::pixel_check`): no destructors, no `atexit`, no DLL detach.
#[cfg(not(target_arch = "wasm32"))]
fn end_process() -> ! {
    let code = if crate::render::loop_pixel_check_failed() { 3 } else { 0 };
    end_process_with_code(code)
}

/// Ends this process immediately with `code`: no destructors, no `atexit`, no DLL detach.
/// Used by fast exit, `exit_deadline`, and orderly/error exits whose GPU warm-up threads stayed
/// wedged in a driver call past the bounded shutdown wait.
#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn end_process_with_code(code: i32) -> ! {
    crate::marks::mark("quit.end");
    // A process ends once each of its threads has run to its end: an idle-priority one (D3D12's
    // shader threads) on a busy machine can hold it for seconds. Raise every thread to above
    // normal without reading descriptions so terminating threads outrank ordinary background work
    // and unnamed or inaccessible threads are never skipped.
    #[cfg(target_os = "windows")]
    crate::platform::win32::raise_all_threads(
        rune_win32::Win32::System::Threading::THREAD_PRIORITY_ABOVE_NORMAL,
    );
    #[cfg(target_os = "windows")]
    // SAFETY: the pseudo-handle names this process; TerminateProcess on it doesn't return.
    unsafe {
        use rune_win32::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), code as u32);
    }
    #[cfg(unix)]
    // SAFETY: `_exit` ends the process without running anything of this process's.
    unsafe { libc::_exit(code) }
    #[allow(unreachable_code)]
    std::process::exit(code)
}

/// A quit still running this long after it started says where it is on stderr, and again as long
/// as it runs: the last step it reached and, on Windows, the threads still alive.
#[cfg(not(target_arch = "wasm32"))]
const QUIT_REPORT_EVERY: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn watch_quit() {
    let started = crate::time::now();
    std::thread::Builder::new().name("rune-quit-watch".into()).spawn(move || loop {
        std::thread::sleep(QUIT_REPORT_EVERY);
        if cleanup::is_active() {
            continue;
        }
        eprintln!("rune: still quitting {} ms after the quit started: {}", started.elapsed().as_millis(), where_the_quit_is());
    }).ok();
}

/// Ends the process `after` from now if it's still alive then, saying on stderr what it was
/// waiting for (the last step it reached, the threads still alive) and marking `quit.deadline`.
/// For an app to call once nothing of its own is left to lose, after its storage has closed, so
/// that a quit always ends.
#[cfg(not(target_arch = "wasm32"))]
pub fn exit_deadline(after: std::time::Duration) {
    std::thread::Builder::new().name("rune-exit-deadline".into()).spawn(move || {
        std::thread::sleep(after);
        eprintln!("rune: the quit didn't end within {} ms of the app's last step, so the process ends itself: {}", after.as_millis(), where_the_quit_is());
        crate::marks::mark("quit.deadline");
        end_process();
    }).ok();
}

/// The quit's last step reached and how long ago, and the process's threads.
#[cfg(not(target_arch = "wasm32"))]
fn where_the_quit_is() -> String {
    let last = crate::marks::marks().into_iter().last().map_or_else(|| "no step".to_owned(), |(name, at)| format!("last step {name}, {} ms ago", at.elapsed().as_millis()));
    #[cfg(target_os = "windows")]
    return format!("{last}; threads: {}", crate::platform::win32::threads_summary());
    #[cfg(not(target_os = "windows"))]
    last
}

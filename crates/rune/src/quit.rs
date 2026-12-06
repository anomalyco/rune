//! The app quitting, as one signal whatever starts it: `Tx::quit` or `AppHandle::quit` from any
//! window, the last window closing, macOS Quit (⌘Q, the Dock, logout and shutdown, which AppKit
//! asks the app delegate about with `applicationShouldTerminate:`), and a Windows logoff or
//! shutdown (`WM_QUERYENDSESSION`, then `WM_ENDSESSION`). Every open window's `App::on_quit`
//! (and that of the last main window whose close ended the app) runs once when it starts, before
//! any remaining window closes for it, and [`quitting`] holds from then
//! on, so a window's `on_close` can tell the app ending from the user closing that one window.
//!
//! One machine ([`State`], [`step`]) holds where the quit is: running, quitting (the windows'
//! hooks owed, then run, whether the app starts again after, `Tx::relaunch`, and why,
//! [`QuitReason`]), closed for a session end, done. The hooks run in the event loop (`Windows`,
//! which carries out the effects). Windows sends its session messages to a window and waits for
//! the answer, and may end the process once every `WM_ENDSESSION` has returned, so the session
//! window (`win32`) wakes the loop and runs it until the hooks have run before it answers; when
//! it comes while a loop handler runs (a modal loop inside one), it can only end that loop and
//! let the hooks run once the handler returns.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;

pub(crate) mod cleanup;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod relaunch;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod request;
#[cfg(target_os = "windows")]
mod win32;

pub use cleanup::QuitCleanup;
pub use cleanup::QuitCleanupStatus;

/// Why the application was asked to quit or is quitting.
///
/// Read with [`quit_reason`] inside [`App::on_quit_request`](crate::App::on_quit_request),
/// [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason),
/// [`App::on_quit`](crate::App::on_quit), and [`App::on_close`](crate::App::on_close), or
/// received directly by [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum QuitReason {
    /// Interactive user quit or app-initiated exit: ⌘Q, Dock Quit, the Quit menu item, closing
    /// the last main window, [`Tx::quit`](crate::Tx::quit),
    /// [`AppHandle::quit`](crate::AppHandle::quit), [`Tx::relaunch`](crate::Tx::relaunch), or
    /// [`AppHandle::relaunch`](crate::AppHandle::relaunch).
    User,
    /// The operating system is ending the login session, restarting, or shutting down (macOS
    /// logout, restart, or shutdown Apple Event; Windows `WM_QUERYENDSESSION` /
    /// `WM_ENDSESSION`).
    SessionEnd,
    /// The quit source could not be determined (for example an external termination event
    /// carrying an unrecognized quit reason, or a platform exit that supplies no reason).
    Unknown,
}

impl QuitReason {
    /// Returns `true` when the operating system is ending the session, restarting, or shutting down.
    pub const fn is_session_end(self) -> bool {
        matches!(self, Self::SessionEnd)
    }

    /// Combines an already-captured reason with a follow-up `Start` or duplicate OS quit request:
    /// concrete reasons (`SessionEnd`, `User`) are never downgraded to `Unknown`, and
    /// `SessionEnd` outranks `User`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) const fn merge(self, next: Self) -> Self {
        match (self, next) {
            (Self::SessionEnd, _) | (_, Self::SessionEnd) => Self::SessionEnd,
            (Self::User, _) | (_, Self::User) => Self::User,
            (Self::Unknown, Self::Unknown) => Self::Unknown,
        }
    }
}

/// macOS Apple Event four-character codes (`CoreServices/AE/AppleEvents.h` and `AERegistry.h`).
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod mac_ae {
    use super::QuitReason;

    /// `'aevt'` (`kCoreEventClass`).
    pub(crate) const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
    /// `'quit'` (`kAEQuitApplication`).
    pub(crate) const QUIT_APPLICATION: u32 = u32::from_be_bytes(*b"quit");
    /// `'why?'` (`kAEQuitReason` / `kEventParamReason`).
    pub(crate) const QUIT_REASON_KEYWORD: u32 = u32::from_be_bytes(*b"why?");

    /// `'logo'` (`kAELogOut`).
    pub(crate) const LOG_OUT: u32 = u32::from_be_bytes(*b"logo");
    /// `'rlgo'` (`kAEReallyLogOut`).
    pub(crate) const REALLY_LOG_OUT: u32 = u32::from_be_bytes(*b"rlgo");
    /// `'rrst'` (`kAEShowRestartDialog`).
    pub(crate) const SHOW_RESTART_DIALOG: u32 = u32::from_be_bytes(*b"rrst");
    /// `'rest'` (`kAERestart`).
    pub(crate) const RESTART: u32 = u32::from_be_bytes(*b"rest");
    /// `'rsdn'` (`kAEShowShutdownDialog`).
    pub(crate) const SHOW_SHUTDOWN_DIALOG: u32 = u32::from_be_bytes(*b"rsdn");
    /// `'shut'` (`kAEShutDown`).
    pub(crate) const SHUT_DOWN: u32 = u32::from_be_bytes(*b"shut");

    /// Classifies an optional `kAEQuitReason` (`'why?'`) four-character code captured from a
    /// macOS `kCoreEventClass`/`kAEQuitApplication` Apple Event inside
    /// `applicationShouldTerminate:`.
    pub(crate) const fn classify_quit_reason(reason_code: Option<u32>) -> QuitReason {
        match reason_code {
            None => QuitReason::User,
            Some(
                LOG_OUT
                | REALLY_LOG_OUT
                | SHOW_RESTART_DIALOG
                | RESTART
                | SHOW_SHUTDOWN_DIALOG
                | SHUT_DOWN,
            ) => QuitReason::SessionEnd,
            Some(_) => QuitReason::Unknown,
        }
    }
}

/// Windows session-end message classification (`WM_QUERYENDSESSION`, `WM_ENDSESSION`).
#[cfg(any(test, target_os = "windows"))]
pub(crate) mod win32_session {
    use super::QuitReason;

    /// `WM_QUERYENDSESSION` (`0x0011`).
    pub(crate) const WM_QUERYENDSESSION: u32 = 0x0011;
    /// `WM_ENDSESSION` (`0x0016`).
    pub(crate) const WM_ENDSESSION: u32 = 0x0016;
    /// `ENDSESSION_CLOSEAPP` (`0x0000_0001`, Restart Manager).
    #[cfg(test)]
    pub(crate) const ENDSESSION_CLOSEAPP: isize = 0x0000_0001;
    /// `ENDSESSION_CRITICAL` (`0x4000_0000`, forced shutdown).
    #[cfg(test)]
    pub(crate) const ENDSESSION_CRITICAL: isize = 0x4000_0000;
    /// `ENDSESSION_LOGOFF` (`0x8000_0000`, user logoff).
    #[cfg(test)]
    pub(crate) const ENDSESSION_LOGOFF: isize = 0x8000_0000_u32 as isize;

    /// Action the hidden `RuneSession` window takes for one Win32 message.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum SessionMessage {
        /// `WM_QUERYENDSESSION`: the session may end; run `App::on_quit` hooks and stay alive in
        /// case another app or the user cancels.
        Query(QuitReason),
        /// `WM_ENDSESSION` with `wParam != 0`: the session is ending now; run hooks and close.
        End(QuitReason),
        /// `WM_ENDSESSION` with `wParam == 0`: shutdown/logoff was cancelled; clear quit state.
        Cancel,
        /// Any other window message; forward to `DefWindowProcW`.
        Other,
    }

    /// Classifies a Win32 message received by the hidden `RuneSession` window.
    pub(crate) const fn classify_message(message: u32, wparam: usize, _lparam: isize) -> SessionMessage {
        match message {
            WM_QUERYENDSESSION => SessionMessage::Query(QuitReason::SessionEnd),
            WM_ENDSESSION if wparam != 0 => SessionMessage::End(QuitReason::SessionEnd),
            WM_ENDSESSION => SessionMessage::Cancel,
            _ => SessionMessage::Other,
        }
    }
}

/// Where the app's quit is.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// The app runs.
    Running,
    /// A quit started; the windows' hooks are owed or ran, what follows the exit, and why.
    Quitting { hooks: Hooks, after: After, reason: QuitReason },
    /// The session ends now (a logoff): the windows closed as their close buttons would, and
    /// the loop is ending.
    Closed { reason: QuitReason },
    /// The loop ended.
    Done { reason: QuitReason },
}

#[cfg(not(target_arch = "wasm32"))]
impl State {
    pub(crate) const fn reason(self) -> Option<QuitReason> {
        match self {
            Self::Running => None,
            Self::Quitting { reason, .. } | Self::Closed { reason } | Self::Done { reason } => Some(reason),
        }
    }
}

/// The windows' `App::on_quit` hooks, for a quit.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hooks {
    /// Not run yet.
    Owed,
    /// Every open window ran its hook.
    Ran,
}

/// What follows a quit's exit: nothing, or the app starting again (`Tx::relaunch`). A relaunch
/// asked during a quit outranks the plain exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum After {
    Exit,
    Relaunch,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// Something asks to quit: `Tx::quit` or `Tx::relaunch`, the last window closing, macOS
    /// terminating, a Windows session query (`ending: false`) or its end (`ending: true`).
    Start { ending: bool, after: After, reason: QuitReason },
    /// The loop ran every window's hook.
    HooksRan,
    /// The loop closed the windows for the session's end (`Effect::CloseAndExit`).
    WindowsClosed,
    /// The system took the quit back (another app refused a logoff): the app runs on.
    #[cfg(any(test, target_os = "windows"))]
    Cancel,
    /// The event loop ended.
    Exited,
}

/// What the loop does for a step, in order.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Every open window runs `App::on_quit`, then the loop sends `Event::HooksRan`.
    RunHooks,
    /// Every open window closes as its close button would, the loop sends
    /// `Event::WindowsClosed` and ends.
    CloseAndExit,
    /// The loop ended for a relaunch: start the app again (`crate::relaunch`).
    Relaunch,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn step(state: State, event: Event) -> (State, Vec<Effect>) {
    use {Effect::*, Event::*, State::*};
    let close = |ending: bool| if ending { vec![CloseAndExit] } else { vec![] };
    match (state, event) {
        (Done { reason }, _) => (Done { reason }, vec![]),
        (Quitting { after: After::Relaunch, reason, .. }, Exited) => (Done { reason }, vec![Relaunch]),
        (Quitting { reason, .. } | Closed { reason }, Exited) => (Done { reason }, vec![]),
        (Running, Exited) => (Done { reason: QuitReason::Unknown }, vec![]),
        // A session ending closed the windows: the system ends the app, and nothing restarts it.
        (Closed { reason }, _) => (Closed { reason }, vec![]),
        (Running, Start { ending, after, reason }) => (
            Quitting { hooks: Hooks::Owed, after, reason },
            [vec![RunHooks], close(ending)].concat(),
        ),
        (Quitting { hooks: Hooks::Owed, after: was, reason: prev }, Start { ending, after, reason }) => (
            Quitting { hooks: Hooks::Owed, after: was.max(after), reason: prev.merge(reason) },
            [vec![RunHooks], close(ending)].concat(),
        ),
        (Quitting { hooks: Hooks::Ran, after: was, reason: prev }, Start { ending, after, reason }) => (
            Quitting { hooks: Hooks::Ran, after: was.max(after), reason: prev.merge(reason) },
            close(ending),
        ),
        (Quitting { after, reason, .. }, HooksRan) => (Quitting { hooks: Hooks::Ran, after, reason }, vec![]),
        (Quitting { reason, .. }, WindowsClosed) => (Closed { reason }, vec![]),
        #[cfg(any(test, target_os = "windows"))]
        (Running | Quitting { .. }, Cancel) => (Running, vec![]),
        (Running, HooksRan | WindowsClosed) => (Running, vec![]),
    }
}

#[cfg(not(target_arch = "wasm32"))]
static STATE: Mutex<State> = Mutex::new(State::Running);
static FAST_EXIT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// How a quitting app ends: fast, unless it asked for an orderly exit (`orderly_exit`).
static ORDERLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Thread-local quit override for headless script replay and isolated unit tests so parallel
/// tests never mutate the process-wide quit state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopedQuit {
    None,
    /// Inside `App::on_quit_request` / `App::on_quit_request_with_reason`: `quitting()` is
    /// `false` and `quit_reason()` is `Some(reason)`.
    Request(QuitReason),
    /// Inside `App::on_quit` / `App::on_close` during a quit: `quitting()` is `true` and
    /// `quit_reason()` is `Some(reason)`.
    Quitting(QuitReason),
}

thread_local! {
    static SCOPED_QUIT: std::cell::Cell<ScopedQuit> = const { std::cell::Cell::new(ScopedQuit::None) };
}

/// Runs `f` with a thread-local quit scope (for headless script delivery and tests), restoring
/// the previous scope on return or unwind.
pub(crate) fn with_scoped_quit<T>(scope: ScopedQuit, f: impl FnOnce() -> T) -> T {
    struct Restore(ScopedQuit);
    impl Drop for Restore {
        fn drop(&mut self) {
            SCOPED_QUIT.set(self.0);
        }
    }
    let _restore = Restore(SCOPED_QUIT.replace(scope));
    f()
}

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

/// The app's last step before a fast exit: its `fast_exit`, or nothing; none for an orderly exit.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn fast_exit_hook() -> Option<fn()> {
    if ORDERLY.load(std::sync::atomic::Ordering::Relaxed) { return None; }
    Some(FAST_EXIT.get().copied().unwrap_or(|| {}))
}
/// A fast exit, once the windows' hooks ran and the loop is ending: what must leave the system
/// tidy goes in order (the clipboard's hand-over, tray icons, a relaunch), then the app's
/// `last`, then the process ends without dropping a window, a device or an allocation.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn end_fast(last: fn()) -> ! {
    // The windows go now, not when the process's threads are torn down (Wayland surfaces were
    // already released and synced in `Windows::exiting` while winit's display handle is in scope).
    #[cfg(target_os = "windows")]
    crate::platform::win32::destroy_own_windows();
    // What the loop's end does for an orderly exit (`event_loop::run_configured`).
    crate::tooling::interaction::flush();
    crate::platform::ready_signal::clear();
    crate::clipboard::shutdown();
    crate::tray::remove_all();
    if send(Event::Exited).contains(&Effect::Relaunch) {
        relaunch::spawn();
    }
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    crate::open_url::instance::exited();
    crate::marks::mark("quit.last");
    last();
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
pub(crate) fn end_process_with_code(code: i32) -> ! {
    crate::marks::mark("quit.end");
    // A process ends once each of its threads has run to its end: an idle-priority one (D3D12's
    // shader threads) on a busy machine can hold it for seconds.
    #[cfg(target_os = "windows")]
    crate::platform::win32::raise_threads(|_| true, windows_sys::Win32::System::Threading::THREAD_PRIORITY_NORMAL);
    #[cfg(target_os = "windows")]
    // SAFETY: the pseudo-handle names this process; TerminateProcess on it doesn't return.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), code as u32);
    }
    #[cfg(unix)]
    // SAFETY: `_exit` ends the process without running anything of this process's.
    unsafe { libc::_exit(code) }
    #[allow(unreachable_code)]
    std::process::exit(code)
}

/// Steps the app's quit, returning what the loop must do.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn send(event: Event) -> Vec<Effect> {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (next, effects) = step(*state, event);
    if *state == State::Running && matches!(next, State::Quitting { .. }) {
        crate::marks::mark("quit.start");
        #[cfg(not(target_arch = "wasm32"))]
        watch_quit();
    }
    *state = next;
    effects
}

/// A quit still running this long after it started says where it is on stderr, and again as long
/// as it runs: the last step it reached and, on Windows, the threads still alive.
#[cfg(not(target_arch = "wasm32"))]
const QUIT_REPORT_EVERY: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(not(target_arch = "wasm32"))]
fn watch_quit() {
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

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn state() -> State { *STATE.lock().unwrap_or_else(|e| e.into_inner()) }

/// Whether the app is quitting: a quit started and the system didn't cancel it. A window's
/// `on_close` that runs while this holds closes because the app ends, so it keeps what it would
/// forget when the user closes it alone (an app reopening its windows next launch keeps that
/// window's place in the list). False while the app runs, including while `App::on_quit_request`
/// is deciding and when the last window closes, whose `on_close` runs before the quit starts.
pub fn quitting() -> bool {
    match SCOPED_QUIT.get() {
        ScopedQuit::Request(_) => false,
        ScopedQuit::Quitting(_) => true,
        ScopedQuit::None => {
            #[cfg(not(target_arch = "wasm32"))]
            { !matches!(state(), State::Running) }
            #[cfg(target_arch = "wasm32")]
            { false }
        }
    }
}

/// Why the app was asked to quit or is quitting, or `None` while the app is running normally.
///
/// Returns `Some(reason)` during [`App::on_quit_request`](crate::App::on_quit_request) /
/// [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason) (while
/// [`quitting`] is still `false`), and throughout [`App::on_quit`](crate::App::on_quit) and
/// [`App::on_close`](crate::App::on_close) once a quit starts. Resets to `None` if a quit
/// request is deferred or if Windows cancels a session shutdown (`WM_ENDSESSION` with
/// `wParam == 0`).
pub fn quit_reason() -> Option<QuitReason> {
    match SCOPED_QUIT.get() {
        ScopedQuit::Request(reason) | ScopedQuit::Quitting(reason) => Some(reason),
        ScopedQuit::None => {
            #[cfg(not(target_arch = "wasm32"))]
            { state().reason().or_else(request::pending_reason) }
            #[cfg(target_arch = "wasm32")]
            { None }
        }
    }
}

/// Whether the operating system is ending the user's session, restarting, or shutting down.
///
/// Equivalent to `quit_reason() == Some(QuitReason::SessionEnd)`. True during macOS logout,
/// restart, or shutdown (`App::on_quit_request`, `App::on_quit`, `App::on_close`) and during
/// Windows `WM_QUERYENDSESSION` / `WM_ENDSESSION` (reset to `false` if Windows cancels the
/// shutdown via `WM_ENDSESSION` with `wParam == 0`).
pub fn session_ending() -> bool {
    quit_reason() == Some(QuitReason::SessionEnd)
}

/// Hooks the system's quit requests into the loop: `send` delivers a quit (`true` when the
/// session ends now and the windows must close) to `Windows`, and `request` wakes the loop on
/// macOS when `applicationShouldTerminate:` defers to registered `App::on_quit_request` hooks.
/// Once per process, on the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn install(
    send: impl Fn(bool) -> bool + 'static,
    request: impl Fn() -> bool + 'static,
) {
    #[cfg(target_os = "windows")]
    { let _ = request; win32::install(send); }
    #[cfg(target_os = "macos")]
    { let _ = send; mac::install(request); }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = (send, request);
}

/// Updates whether any live non-finished host currently has `App::on_quit_request` registered.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn set_has_quit_request_hooks(any: bool) {
    request::set_has_hooks(any);
    #[cfg(target_os = "macos")]
    if any {
        mac::warn_if_foreign_delegate();
    }
}

/// Syncs live `App::on_quit_request` / `App::on_quit_cleanup` hook presence and live main-host
/// count into the quit subsystem.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sync_hooks(has_request: bool, has_cleanup: bool, live_main_hosts: usize) {
    request::set_has_hooks(has_request);
    cleanup::set_hook_state(has_cleanup, live_main_hosts);
    #[cfg(target_os = "macos")]
    if has_request || has_cleanup {
        mac::warn_if_foreign_delegate();
    }
}

/// Returns the captured [`QuitReason`] when an OS quit request is currently waiting for hosts'
/// `on_quit_request` hooks to decide, or `None` otherwise.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn quit_request_asking_reason() -> Option<QuitReason> {
    request::asking_reason()
}

/// Records the hooks' combined decision (`true` = allow quit, `false` = defer) for an in-flight
/// macOS `NSTerminateLater` quit request and schedules the single common-mode reply.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn finish_quit_request(allow: bool) {
    #[cfg(target_os = "macos")]
    mac::finish_quit_request(allow);
    #[cfg(not(target_os = "macos"))]
    let _ = allow;
}

/// Starts a programmatic quit or relaunch (`Tx::quit`, `AppHandle::quit`, `Tx::relaunch`,
/// `AppHandle::relaunch`), preserving any pending OS quit request's reason (such as a macOS
/// session end) or defaulting to [`QuitReason::User`]. Returns `true` when a pending macOS
/// `NSTerminateLater` reply was upgraded to YES and will end the app, so the caller should skip
/// a redundant `event_loop.exit()`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn start_programmatic_quit(after: After) -> bool {
    let reason = request::pending_reason().unwrap_or(QuitReason::User);
    let _ = send(Event::Start { ending: false, after, reason });
    programmatic_quit()
}

/// Requests a programmatic quit or relaunch from a single host or overlay.
///
/// Returns `true` when the caller should exit the event loop synchronously right now (zero
/// cleanup hooks or `QuitReason::SessionEnd`, and no pending macOS `NSTerminateLater` reply
/// suppressing exit). Returns `false` when the quit either was deferred to `Windows` for an
/// active/pending interactive cleanup phase or upgraded a pending macOS terminate reply.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_programmatic_quit(after: After) -> bool {
    let reason = request::pending_reason()
        .or_else(|| state().reason())
        .unwrap_or(QuitReason::User);
    if cleanup::is_active() {
        let _ = send(Event::Start { ending: false, after, reason });
        if after == After::Relaunch {
            cleanup::queue_pending_quit(after, reason, false);
        }
        return false;
    }
    if cleanup::has_hooks() && !reason.is_session_end() {
        cleanup::queue_pending_quit(after, reason, false);
        return false;
    }
    !start_programmatic_quit(after)
}

/// Notifies the quit-request machine that a programmatic quit/relaunch or last-window exit is
/// starting. Returns `true` when a pending macOS `NSTerminateLater` reply was upgraded to YES
/// and will end the app, so the caller should skip a redundant `event_loop.exit()`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn programmatic_quit() -> bool {
    #[cfg(target_os = "macos")]
    { mac::programmatic_quit() }
    #[cfg(not(target_os = "macos"))]
    { false }
}

/// Whether the event loop is inside one of its handlers, on the UI thread: a session message
/// that arrives then (from a modal loop the handler runs) can't run the windows' hooks, and on
/// macOS a queued `replyToApplicationShouldTerminate:` waits until the outermost handler returns.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Loop {
    Idle,
    Handling,
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static LOOP: std::cell::Cell<Loop> = const { std::cell::Cell::new(Loop::Idle) };
}

/// Marks the loop handling an event until the guard drops.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn handling() -> Handling { Handling(LOOP.replace(Loop::Handling)) }

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn loop_state() -> Loop { LOOP.get() }

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Handling(Loop);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Handling {
    fn drop(&mut self) {
        LOOP.set(self.0);
        #[cfg(target_os = "macos")]
        if self.0 == Loop::Idle && !std::thread::panicking() {
            mac::on_loop_idle();
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "quit/tests.rs"]
mod tests;

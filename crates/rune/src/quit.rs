//! The app quitting, as one signal whatever starts it: `Tx::quit` or `AppHandle::quit` from any
//! window, `Tx::request_quit*` or `AppHandle::request_quit*`, the last window closing, macOS Quit
//! (⌘Q, the Dock, logout and shutdown, which AppKit asks the app delegate about with
//! `applicationShouldTerminate:`), and a Windows logoff or shutdown (`WM_QUERYENDSESSION`, then
//! `WM_ENDSESSION`). Every open window's `App::on_quit` (and that of the last main window whose
//! close ended the app) runs once when it starts, before any remaining window closes for it, and
//! [`quitting`] holds from then on, so a window's `on_close` can tell the app ending from the
//! user closing that one window.
//!
//! One machine ([`State`], [`step`]) holds where the quit is: running, quitting (the windows'
//! hooks owed, then run, whether the app starts again after, `Tx::relaunch`, and why,
//! [`QuitReason`]), closed for a session end, done. A second explicit machine
//! ([`request::QuitConsentState`]) coordinates cross-platform `App::on_quit_request` consent,
//! multi-window deferral, pending relaunch/handoff latches, and macOS `NSTerminateLater` replies.
//! The hooks run in the event loop (`Windows`, which carries out the effects). Windows sends its
//! session messages to a window and waits for the answer, and may end the process once every
//! `WM_ENDSESSION` has returned, so the session window (`win32`) wakes the loop and runs it until
//! the hooks have run before it answers; when it comes while a loop handler runs (a modal loop
//! inside one), it can only end that loop and let the hooks run once the handler returns.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

pub(crate) mod cleanup;
#[cfg(target_os = "macos")]
mod mac;
/// macOS Apple Event four-character codes (`CoreServices/AE/AppleEvents.h` and `AERegistry.h`).
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod mac_ae;
mod process;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod relaunch;
pub(crate) mod request;
pub(crate) use request::QuitConsentTx;
#[cfg(target_os = "windows")]
mod win32;
/// Windows session-end message classification (`WM_QUERYENDSESSION`, `WM_ENDSESSION`).
#[cfg(any(test, target_os = "windows"))]
pub(crate) mod win32_session;

pub use cleanup::QuitCleanup;
pub use cleanup::QuitCleanupStatus;
pub use process::{fast_exit, fast_exit_hide_after_last, orderly_exit};
#[cfg(not(target_arch = "wasm32"))]
pub use process::exit_deadline;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use process::{
    end_fast, end_process_with_code, fast_exit_hides_after_last, fast_exit_hook,
};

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
    /// [`Tx::request_quit`](crate::Tx::request_quit),
    /// [`AppHandle::quit`](crate::AppHandle::quit),
    /// [`AppHandle::request_quit`](crate::AppHandle::request_quit),
    /// [`Tx::relaunch`](crate::Tx::relaunch),
    /// [`Tx::request_relaunch`](crate::Tx::request_relaunch),
    /// [`AppHandle::relaunch`](crate::AppHandle::relaunch), or
    /// [`AppHandle::request_relaunch`](crate::AppHandle::request_relaunch).
    User,
    /// An in-app software update is preparing to install and restart the application (for example
    /// via [`AppHandle::request_quit_then`](crate::AppHandle::request_quit_then) or
    /// [`Tx::request_quit_with_reason`](crate::Tx::request_quit_with_reason)).
    Update,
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

    /// Returns `true` when the quit was initiated to install and apply an application update.
    pub const fn is_update(self) -> bool {
        matches!(self, Self::Update)
    }

    /// Combines an already-captured reason with a follow-up `Start` or duplicate quit request:
    /// priority is `SessionEnd > Update > User > Unknown`.
    pub(crate) const fn merge(self, next: Self) -> Self {
        match (self, next) {
            (Self::SessionEnd, _) | (_, Self::SessionEnd) => Self::SessionEnd,
            (Self::Update, _) | (_, Self::Update) => Self::Update,
            (Self::User, _) | (_, Self::User) => Self::User,
            (Self::Unknown, Self::Unknown) => Self::Unknown,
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
const fn clamp_after(after: After, reason: QuitReason) -> After {
    if reason.is_session_end() { After::Exit } else { after }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn step(state: State, event: Event) -> (State, Vec<Effect>) {
    use {Effect::*, Event::*, State::*};
    let close = |ending: bool| if ending { vec![CloseAndExit] } else { vec![] };
    match (state, event) {
        (Done { reason }, _) => (Done { reason }, vec![]),
        (Quitting { after: After::Relaunch, reason, .. }, Exited) if !reason.is_session_end() => {
            (Done { reason }, vec![Relaunch])
        }
        (Quitting { reason, .. } | Closed { reason }, Exited) => (Done { reason }, vec![]),
        (Running, Exited) => (Done { reason: QuitReason::Unknown }, vec![]),
        // A session ending closed the windows: the system ends the app, and nothing restarts it.
        (Closed { reason }, _) => (Closed { reason }, vec![]),
        (Running, Start { ending, after, reason }) => (
            Quitting { hooks: Hooks::Owed, after: clamp_after(after, reason), reason },
            [vec![RunHooks], close(ending)].concat(),
        ),
        (Quitting { hooks: Hooks::Owed, after: was, reason: prev }, Start { ending, after, reason }) => {
            let merged = prev.merge(reason);
            (
                Quitting {
                    hooks: Hooks::Owed,
                    after: clamp_after(was.max(after), merged),
                    reason: merged,
                },
                [vec![RunHooks], close(ending)].concat(),
            )
        }
        (Quitting { hooks: Hooks::Ran, after: was, reason: prev }, Start { ending, after, reason }) => {
            let merged = prev.merge(reason);
            (
                Quitting {
                    hooks: Hooks::Ran,
                    after: clamp_after(was.max(after), merged),
                    reason: merged,
                },
                close(ending),
            )
        }
        (Quitting { after, reason, .. }, HooksRan) => (Quitting { hooks: Hooks::Ran, after, reason }, vec![]),
        (Quitting { reason, .. }, WindowsClosed) => (Closed { reason }, vec![]),
        #[cfg(any(test, target_os = "windows"))]
        (Running | Quitting { .. }, Cancel) => (Running, vec![]),
        (Running, HooksRan | WindowsClosed) => (Running, vec![]),
    }
}

#[cfg(not(target_arch = "wasm32"))]
static STATE: Mutex<State> = Mutex::new(State::Running);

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

/// Steps the app's quit, returning what the loop must do.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn send(event: Event) -> Vec<Effect> {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (next, effects) = step(*state, event);
    if *state == State::Running && matches!(next, State::Quitting { .. }) {
        crate::marks::mark("quit.start");
        process::watch_quit();
    }
    *state = next;
    effects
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
/// request is deferred, while waiting for an update handoff to call `quit()`, or if Windows
/// cancels a session shutdown (`WM_ENDSESSION` with `wParam == 0`).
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

/// Spawns a fresh copy of the current application to start once this process exits, matching
/// [`Tx::relaunch`](crate::Tx::relaunch) and [`AppHandle::relaunch`](crate::AppHandle::relaunch).
///
/// Intended for callers that drive their own exit path (for example after
/// [`App::try_run`](crate::App::try_run)) and want Rune's detached relaunch behavior, including
/// macOS `.app` bundle relaunch without duplicating the Dock icon. No-op on `wasm32` and while
/// [`session_ending`] is `true` (OS logout, restart, or shutdown).
pub fn spawn_relaunch() {
    #[cfg(not(target_arch = "wasm32"))]
    if !session_ending() {
        relaunch::spawn();
    }
}

/// Hooks the system's quit requests into the loop: `send` delivers a quit (`true` when the
/// session ends now and the windows must close) to `Windows`, and `request` wakes the loop with
/// `WakeEvent::QuitRequest` on macOS, Windows, and Linux for cross-platform `App::on_quit_request`
/// consent. Once per process, on the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn install(
    send: impl Fn(bool) -> bool + 'static,
    request: impl Fn() -> bool + Send + Sync + 'static,
) {
    request::set_wake(Arc::new(request));
    #[cfg(target_os = "windows")]
    win32::install(send);
    #[cfg(target_os = "macos")]
    { let _ = send; mac::install(); }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = send;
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

/// Returns `true` when at least one live non-finished host currently registers
/// `App::on_quit_request` / `App::on_quit_request_with_reason`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn has_quit_request_hooks() -> bool {
    request::has_request_hooks()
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

/// Returns `(reason, action, mac)` when a quit consent request is currently waiting for hosts'
/// `on_quit_request` hooks to decide, or `None` otherwise.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn quit_request_asking() -> Option<(QuitReason, request::ConsentAction, request::MacReply)> {
    request::asking()
}

/// Requests a consent-gated quit or relaunch (`Tx::request_quit*`, `Tx::request_relaunch*`,
/// `AppHandle::request_quit`, `AppHandle::request_relaunch`).
///
/// Returns `Some((reason, after))` when no `on_quit_request` hooks are registered and the caller
/// should proceed to exit/relaunch immediately; returns `None` when `WakeEvent::QuitRequest` was
/// queued to consult hosts, a prior `Handoff` was approved, or the app is already quitting.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_app_quit(reason: QuitReason, after: After) -> Option<(QuitReason, After)> {
    let effects = request::send(request::ConsentEvent::AppQuitRequested {
        has_hooks: request::has_request_hooks(),
        quitting: quitting(),
        reason,
        action: request::ConsentAction::from_after(after),
    });
    let (execute, wake, schedule_mac, suppress_exit) = request::drain_effects(effects);
    #[cfg(target_os = "macos")]
    if schedule_mac {
        mac::schedule_reply();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = schedule_mac;
    request::wake_or_fail(wake);
    if suppress_exit {
        if let Some((merged_reason, action)) = execute {
            let _ = send(Event::Start {
                ending: false,
                after: action.after(),
                reason: merged_reason,
            });
        }
        return None;
    }
    execute.map(|(merged_reason, action)| (merged_reason, action.after()))
}

/// Requests a consent-gated update handoff (`AppHandle::request_quit_then`): asks all live hosts'
/// `on_quit_request` hooks (or approves immediately when no hooks exist) and invokes
/// `on_decision(true)` once all hosts allow while keeping windows live until the updater calls
/// `quit()`, or `on_decision(false)` on cancellation, OS session end, or superseding request.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_quit_then(
    reason: QuitReason,
    on_decision: Box<dyn FnOnce(bool) + Send>,
) {
    let token = request::register_callback(on_decision);
    let effects = request::send(request::ConsentEvent::AppQuitRequested {
        has_hooks: request::has_request_hooks(),
        quitting: quitting(),
        reason,
        action: request::ConsentAction::Handoff { token },
    });
    let (_, wake, schedule_mac, _) = request::drain_effects(effects);
    #[cfg(target_os = "macos")]
    if schedule_mac {
        mac::schedule_reply();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = schedule_mac;
    request::wake_or_fail(wake);
}

/// Routes an approved last-main-window `CloseRequested` through `QuitConsentState`
/// (`ConsentAction::CloseLastWindow { slot }`) before hiding or destroying the native window.
/// Returns `true` when consent is now pending via `WakeEvent::QuitRequest`, or `false` when the
/// caller should close the window immediately.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_last_window_close(slot: usize) -> bool {
    let effects = request::send(request::ConsentEvent::AppQuitRequested {
        has_hooks: request::has_request_hooks(),
        quitting: quitting(),
        reason: QuitReason::User,
        action: request::ConsentAction::CloseLastWindow { slot },
    });
    let (execute, wake, schedule_mac, _) = request::drain_effects(effects);
    #[cfg(target_os = "macos")]
    if schedule_mac {
        mac::schedule_reply();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = schedule_mac;
    if wake {
        if request::wake_loop() {
            return true;
        }
        let fail_effects = request::send(request::ConsentEvent::WakeFailed);
        let _ = request::drain_effects(fail_effects);
        return false;
    }
    execute.is_none()
}

/// Cancels a pending deferred quit or approved handoff (`Tx::cancel_quit`, `AppHandle::cancel_quit`),
/// stepping `QuitConsentState` back to `Idle` and invoking any pending handoff callback with `false`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn cancel_quit() {
    let effects = request::send(request::ConsentEvent::CancelQuit);
    let (_, _, schedule_mac, _) = request::drain_effects(effects);
    #[cfg(target_os = "macos")]
    if schedule_mac {
        mac::schedule_reply();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = schedule_mac;
}

/// Records the hosts' combined decision (`true` = all allowed, `false` = a host deferred) for an
/// active `Asking` consent round. Schedules an AppKit reply iff `MacReply::Open`, invokes any
/// approved `Handoff` callback outside locks, and returns `Some((reason, action))` when a
/// non-AppKit exit/relaunch/last-window-close should execute now.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn finish_quit_request(allow: bool) -> Option<(QuitReason, request::ConsentAction)> {
    let effects = request::send(request::ConsentEvent::Decided { allow });
    let (execute, _, schedule_mac, _) = request::drain_effects(effects);
    #[cfg(target_os = "macos")]
    if schedule_mac {
        mac::schedule_reply();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = schedule_mac;
    execute
}

/// Like [`on_os_session_end`], but dispatches any cancelled user decision callbacks off the
/// calling OS FFI callback stack (`WndProc`) inside `catch_unwind` so shutdown is never blocked
/// and a user panic can never unwind across FFI.
#[cfg(target_os = "windows")]
pub(crate) fn on_os_session_end_off_ffi() {
    let _ = request::on_os_session_end_off_ffi();
}

/// Notifies the quit-consent machine that an OS session end arrived (Windows `WM_QUERYENDSESSION`
/// / `WM_ENDSESSION`, etc.), cancelling any pending handoff callback with `false`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_os_session_end() {
    let effects = request::send(request::ConsentEvent::OsSessionEnd);
    let (_, _, schedule_mac, _) = request::drain_effects(effects);
    #[cfg(target_os = "macos")]
    if schedule_mac {
        mac::schedule_reply();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = schedule_mac;
}

/// Resets quit-consent state on event-loop exit, firing `false` for any unresolved handoff token.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn reset_quit_request() {
    let schedule_mac = request::reset();
    #[cfg(target_os = "macos")]
    if schedule_mac {
        mac::schedule_reply();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = schedule_mac;
}

/// Requests an unconditional programmatic quit or relaunch (`Tx::quit`, `AppHandle::quit`,
/// `Tx::relaunch`, `AppHandle::relaunch`) from a single host or overlay.
///
/// Preserves any pending `ConsentAction::Handoff` (resuming consent through remaining dirty
/// windows and firing `on_decision(true)` once all allow, keeping windows live until the updater
/// calls `quit()`), upgrades `After::Exit` to `After::Relaunch` when `Deferred` held a pending
/// relaunch, and carries any `HandoffApproved` `QuitReason` (such as `QuitReason::Update`) into
/// `Event::Start`.
///
/// Returns `true` when the caller should exit the event loop synchronously right now.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_programmatic_quit(after: After) -> bool {
    request_programmatic_quit_with_reason(after, QuitReason::User)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_programmatic_quit_with_reason(after: After, default_reason: QuitReason) -> bool {
    if cleanup::is_active() {
        let reason = request::pending_reason()
            .or_else(|| state().reason())
            .unwrap_or(default_reason);
        let _ = send(Event::Start { ending: false, after, reason });
        if after == After::Relaunch {
            cleanup::queue_pending_quit(after, reason, false);
        }
        return false;
    }
    // Preserve interactive `on_quit_cleanup` when a hook inside macOS `Asking { mac: Open }`
    // calls `tx.quit()` / `tx.relaunch()`: let `Windows::quit_request` start cleanup and reply
    // `NO` to AppKit so cleanup finishes in default run-loop mode.
    if let Some((ask_reason, ask_action, request::MacReply::Open)) = request::asking()
        && ask_action.token().is_none()
        && cleanup::has_hooks()
        && !ask_reason.is_session_end()
    {
        let merged_after = ask_action.merge_resume(after).after();
        cleanup::queue_pending_quit(merged_after, ask_reason, false);
        return false;
    }
    let (outcome, schedule_mac) = request::on_programmatic_quit(after);
    #[cfg(target_os = "macos")]
    if schedule_mac {
        mac::schedule_reply();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = schedule_mac;
    if outcome.deferred_to_handoff {
        return false;
    }
    let reason = outcome
        .reason
        .or_else(|| state().reason())
        .unwrap_or(default_reason);
    let effective_after = outcome.after;
    if cleanup::has_hooks() && !reason.is_session_end() {
        cleanup::queue_pending_quit(effective_after, reason, false);
        return false;
    }
    let _ = send(Event::Start { ending: false, after: effective_after, reason });
    !outcome.suppress_exit
}

/// Notifies the quit-request machine that a programmatic quit/relaunch or last-window exit is
/// ending the event loop now. Returns `true` when a pending macOS `NSTerminateLater` reply was
/// upgraded to YES and will end the app, so the caller should skip a redundant
/// `event_loop.exit()`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn programmatic_quit() -> bool {
    let (outcome, schedule_mac) = request::on_programmatic_quit(After::Exit);
    #[cfg(target_os = "macos")]
    if schedule_mac {
        mac::schedule_reply();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = schedule_mac;
    outcome.suppress_exit
}

/// Whether the event loop is inside one of its handlers, on the UI thread: a session message
/// that arrives then (from a modal loop the handler runs) can't run the windows' hooks, and on
/// macOS a queued `replyToApplicationShouldTerminate:` waits until the outermost handler returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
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
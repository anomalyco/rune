//! Process-wide desktop quit-consent store, event-loop waker, and side-table callback registry.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::machine::Effects;

use super::{
    After, ConsentAction, ConsentEffect, ConsentEvent, ConsentToken, MacReply, QuitConsentState,
    QuitReason, step_with_cleanup,
};

#[doc(hidden)] pub type WakeRequest = Arc<dyn Fn() -> bool + Send + Sync>;
#[doc(hidden)] pub type DecisionCallback = Box<dyn FnOnce(bool) + Send>;

static REQUEST: Mutex<QuitConsentState> = Mutex::new(QuitConsentState::Idle);
static HAS_HOOKS: AtomicBool = AtomicBool::new(false);
static WAKE_REQUEST: Mutex<Option<WakeRequest>> = Mutex::new(None);
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
static CALLBACKS: Mutex<Vec<(ConsentToken, DecisionCallback)>> = Mutex::new(Vec::new());

/// Outcome of stepping [`QuitConsentState`] for an unconditional programmatic quit/relaunch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ProgrammaticOutcome {
    #[doc(hidden)] pub after: After,
    #[doc(hidden)] pub reason: Option<QuitReason>,
    #[doc(hidden)] pub deferred_to_handoff: bool,
    #[doc(hidden)] pub suppress_exit: bool,
}

#[doc(hidden)] pub fn set_wake(wake: WakeRequest) {
    let prev = crate::sync::lock_unpoisoned(&WAKE_REQUEST).replace(wake);
    drop(prev);
}

#[doc(hidden)] pub fn wake_loop() -> bool {
    let wake = crate::sync::lock_unpoisoned(&WAKE_REQUEST).clone();
    wake.is_some_and(|f| f())
}

#[doc(hidden)] pub fn register_callback(cb: DecisionCallback) -> ConsentToken {
    let token = ConsentToken(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed));
    crate::sync::lock_unpoisoned(&CALLBACKS).push((token, cb));
    token
}

#[doc(hidden)] pub fn take_callback(token: ConsentToken) -> Option<DecisionCallback> {
    let mut list = crate::sync::lock_unpoisoned(&CALLBACKS);
    list.iter()
        .position(|(t, _)| *t == token)
        .map(|idx| list.swap_remove(idx).1)
}

#[doc(hidden)] pub fn resolve_callback(token: ConsentToken, allow: bool) {
    if let Some(cb) = take_callback(token) {
        cb(allow);
    }
}

/// Invokes cancelled/resolved user decision callbacks off an OS FFI stack (`WndProc` or
/// `applicationShouldTerminate:`) on a detached thread inside `catch_unwind` so a slow or
/// panicking callback can never block OS shutdown or unwind across FFI.
#[cfg(any(target_os = "windows", target_os = "macos"))]
#[doc(hidden)] pub fn resolve_callbacks_off_ffi(callbacks: Vec<(DecisionCallback, bool)>) {
    if callbacks.is_empty() {
        return;
    }
    let invoke_all = |batch: Vec<(DecisionCallback, bool)>| {
        for (cb, allow) in batch {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(allow)));
        }
    };
    let shared = Arc::new(Mutex::new(callbacks));
    let worker = Arc::clone(&shared);
    if std::thread::Builder::new()
        .name("rune-quit-cancel".into())
        .spawn(move || {
            let batch = std::mem::take(&mut *crate::sync::lock_unpoisoned(&worker));
            invoke_all(batch);
        })
        .is_err()
    {
        // Extreme OS resource exhaustion: still invoke callbacks inside catch_unwind so
        // waiters are never silently dropped while guaranteeing no panic unwinds across FFI.
        let batch = std::mem::take(&mut *crate::sync::lock_unpoisoned(&shared));
        invoke_all(batch);
    }
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn on_os_session_end_off_ffi() -> bool {
    let effects = send(ConsentEvent::OsSessionEnd);
    let mut pending = Vec::new();
    let mut schedule_mac = false;
    for effect in effects {
        match effect {
            ConsentEffect::ResolveToken { token, allow } => {
                if let Some(cb) = take_callback(token) {
                    pending.push((cb, allow));
                }
            }
            ConsentEffect::ScheduleMacReply => schedule_mac = true,
            _ => {}
        }
    }
    resolve_callbacks_off_ffi(pending);
    schedule_mac
}

#[doc(hidden)] pub fn set_has_hooks(any: bool) {
    HAS_HOOKS.store(any, Ordering::Release);
}

#[doc(hidden)] pub fn has_request_hooks() -> bool {
    HAS_HOOKS.load(Ordering::Acquire)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub fn has_mac_terminate_hooks() -> bool {
    HAS_HOOKS.load(Ordering::Acquire) || crate::quit::cleanup::has_hooks()
}

#[doc(hidden)] pub fn asking() -> Option<(QuitReason, ConsentAction, MacReply)> {
    crate::sync::lock_unpoisoned(&REQUEST).asking()
}

#[doc(hidden)] pub fn pending_reason() -> Option<QuitReason> {
    crate::sync::lock_unpoisoned(&REQUEST).pending_reason()
}

#[doc(hidden)] pub fn send(event: ConsentEvent) -> Effects<ConsentEffect> {
    let mut state = crate::sync::lock_unpoisoned(&REQUEST);
    step_with_cleanup(
        &mut state,
        event,
        HAS_HOOKS.load(Ordering::Acquire),
        crate::quit::cleanup::has_hooks(),
        crate::quit::cleanup::is_active(),
    )
}

/// Runs token callbacks (outside any lock) and returns `(execute_action, wake_needed,
/// schedule_mac_reply, suppress_exit)`.
#[doc(hidden)] pub fn drain_effects(
    effects: Effects<ConsentEffect>,
) -> (Option<(QuitReason, ConsentAction)>, bool, bool, bool) {
    let mut execute = None;
    let mut wake = false;
    let mut schedule_mac = false;
    let mut suppress_exit = false;
    for effect in effects {
        match effect {
            ConsentEffect::ResolveToken { token, allow } => resolve_callback(token, allow),
            ConsentEffect::ExecuteAction { reason, action } => execute = Some((reason, action)),
            ConsentEffect::WakeLoop => wake = true,
            ConsentEffect::ScheduleMacReply => schedule_mac = true,
            ConsentEffect::SuppressExit => suppress_exit = true,
            ConsentEffect::ReturnMacNow
            | ConsentEffect::WakeAndReturnMacLater
            | ConsentEffect::ReturnMacLater
            | ConsentEffect::SendMacReply { .. } => {}
        }
    }
    (execute, wake, schedule_mac, suppress_exit)
}

#[doc(hidden)] pub fn wake_or_fail(wake: bool) {
    if wake && !wake_loop() {
        let effects = send(ConsentEvent::WakeFailed);
        let _ = drain_effects(effects);
    }
}

#[doc(hidden)] pub fn on_programmatic_quit(after: After) -> (ProgrammaticOutcome, bool) {
    let effects = send(ConsentEvent::ProgrammaticQuit { after });
    let (execute, wake, schedule_mac, suppress_exit) = drain_effects(effects);
    wake_or_fail(wake);
    let outcome = match execute {
        Some((reason, action)) => ProgrammaticOutcome {
            after: action.after(),
            reason: Some(reason),
            deferred_to_handoff: false,
            suppress_exit,
        },
        None => ProgrammaticOutcome {
            after,
            reason: None,
            deferred_to_handoff: suppress_exit,
            suppress_exit,
        },
    };
    (outcome, schedule_mac)
}

#[doc(hidden)] pub fn reset() -> bool {
    let effects = send(ConsentEvent::Reset);
    let (_, _, schedule_mac, _) = drain_effects(effects);
    let dangling = std::mem::take(&mut *crate::sync::lock_unpoisoned(&CALLBACKS));
    for (_, cb) in dangling {
        cb(false);
    }
    schedule_mac
}
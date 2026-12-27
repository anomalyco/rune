use super::session::{AsIvars, LIVE, SessionPhase};
use rune_objc::app_kit::{NSApplication, NSEvent, NSEventMask, NSEventType};
use rune_objc::foundation::NSThread;
use rune_objc::{AnyObject, RcBlock, Retained};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

const ESCAPE_KEYCODE: u16 = 53;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EscapeDecision {
    PassThrough,
    Consume { cancel_active: bool },
}

#[derive(Default)]
pub(super) struct EscapeMonitor {
    token: Option<Retained<AnyObject>>,
}

impl Drop for EscapeMonitor {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            // SAFETY: `token` came from `NSEvent::add_local_monitor` on the main thread and is
            // removed at most once here on the main thread.
            unsafe { NSEvent::remove_monitor(&token) };
        }
    }
}

thread_local! {
    // Tracks an Escape press that cancelled a live drag so its auto-repeats and release do not
    // leak into app key handlers.
    static EAT_ESCAPE_UP: Cell<bool> = const { Cell::new(false) };
    // Timestamp bits of the cancelling Escape `KeyDown` observed by the local monitor so that
    // exact event is swallowed once if AppKit also forwards it to winit, never a fresh press.
    static CANCEL_EVENT_TIME: Cell<Option<u64>> = const { Cell::new(None) };
}

pub(super) fn reset_escape_state() {
    EAT_ESCAPE_UP.with(|eat| eat.set(false));
    CANCEL_EVENT_TIME.with(|ts| ts.set(None));
}

pub(super) fn step_escape_filter(
    phase: Option<SessionPhase>,
    eat_escape_up: &mut bool,
    pressed: bool,
    repeat: bool,
) -> EscapeDecision {
    if phase == Some(SessionPhase::Active) {
        if pressed {
            *eat_escape_up = true;
            return EscapeDecision::Consume {
                cancel_active: true,
            };
        }
        if *eat_escape_up {
            *eat_escape_up = false;
            return EscapeDecision::Consume {
                cancel_active: false,
            };
        }
        return EscapeDecision::PassThrough;
    }
    // While `Escaped`, `Ended`, or idle, only swallow auto-repeats and the matching latched
    // release of the Escape that cancelled a drag — never a fresh non-repeat Escape press.
    if *eat_escape_up {
        if !pressed {
            *eat_escape_up = false;
            return EscapeDecision::Consume {
                cancel_active: false,
            };
        }
        if repeat {
            return EscapeDecision::Consume {
                cancel_active: false,
            };
        }
        *eat_escape_up = false;
    }
    EscapeDecision::PassThrough
}

fn is_escape_key_down(ev: &NSEvent) -> bool {
    ev.event_type() == NSEventType::KeyDown && ev.key_code() == Some(ESCAPE_KEYCODE)
}

pub(super) fn primary_mouse_button_down() -> bool {
    NSEvent::pressed_mouse_buttons() & 1 != 0
}

fn event_time_bits(ts: f64) -> Option<u64> {
    (ts > 0.0).then(|| ts.to_bits())
}

fn current_event_time_bits() -> Option<u64> {
    if !NSThread::is_main_thread() {
        return None;
    }
    // SAFETY: verified above that we are on the macOS main thread.
    let app = unsafe { NSApplication::shared_application() };
    event_time_bits(app.current_event()?.timestamp())
}

/// Retires a stale live session whose mouse button is already up. Leaves `Source` alive in
/// `LIVE` (now `Ended` and inert) until `begin_in` replaces it so AppKit's unretained
/// `NSDraggingSource` delegate stays valid if `ended` fires later (e.g. after a slide-back
/// animation). Clones outside the borrow before `cancel_stale` runs the `done` callback.
fn retire_stale_session(
    slot: &RefCell<Option<impl AsIvars + Clone>>,
    eat_escape_up: &Cell<bool>,
    phase: SessionPhase,
) {
    let stale = slot.borrow().as_ref().cloned();
    if phase == SessionPhase::Active {
        eat_escape_up.set(false);
    }
    if let Some(stale) = stale {
        stale.as_ivars().cancel_stale();
    }
}

pub(super) fn detect_escape_on(
    slot: &RefCell<Option<impl AsIvars + Clone>>,
    eat_escape_up: &Cell<bool>,
    cancel_event_time: &Cell<Option<u64>>,
    event_time: Option<u64>,
    mouse_down: impl FnOnce() -> bool,
) {
    let Some(phase) = slot.borrow().as_ref().map(|s| s.as_ivars().phase.get()) else {
        return;
    };
    if phase == SessionPhase::Ended {
        return;
    }
    if !mouse_down() {
        cancel_event_time.set(None);
        retire_stale_session(slot, eat_escape_up, phase);
        return;
    }
    if phase == SessionPhase::Active
        && slot
            .borrow()
            .as_ref()
            .is_some_and(|s| s.as_ivars().cancel_active())
    {
        eat_escape_up.set(true);
        cancel_event_time.set(event_time);
    }
}

fn on_escape_detected(event_time: Option<u64>) {
    LIVE.with(|live| {
        EAT_ESCAPE_UP.with(|eat| {
            CANCEL_EVENT_TIME.with(|ts| {
                detect_escape_on(live, eat, ts, event_time, primary_mouse_button_down);
            })
        })
    });
}

pub(super) fn install_escape_monitor() -> EscapeMonitor {
    let local = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        let raw = event.as_ptr();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: AppKit passes a live `NSEvent` pointer to the local monitor on main.
            let ev = unsafe { event.as_ref() };
            if is_escape_key_down(ev) {
                on_escape_detected(
                    (!ev.is_a_repeat().unwrap_or(false))
                        .then(|| ev.timestamp())
                        .and_then(event_time_bits),
                );
            }
        }))
        .is_err()
        {
            eprintln!("rune: drag-out local escape monitor panicked");
        }
        raw
    });
    // SAFETY: main thread; `local` returns the live incoming `event` unchanged so AppKit's drag
    // loop still sees Escape; AppKit copies the block and `EscapeMonitor::drop` removes the token.
    let token = unsafe { NSEvent::add_local_monitor(NSEventMask::KeyDown, &local) };
    EscapeMonitor { token }
}

pub(super) fn consume_escape_on(
    slot: &RefCell<Option<impl AsIvars + Clone>>,
    eat_escape_up: &Cell<bool>,
    cancel_event_time: &Cell<Option<u64>>,
    event_time: Option<u64>,
    pressed: bool,
    repeat: bool,
    mouse_down: impl FnOnce() -> bool,
) -> bool {
    let mut phase = slot.borrow().as_ref().map(|s| s.as_ivars().phase.get());
    if let Some(live_phase @ (SessionPhase::Active | SessionPhase::Escaped)) = phase
        && !mouse_down()
    {
        retire_stale_session(slot, eat_escape_up, live_phase);
        phase = Some(SessionPhase::Ended);
    }
    let pending_ts = cancel_event_time.take();
    if pressed && !repeat && pending_ts.is_some() && pending_ts == event_time {
        return true;
    }
    let mut flag = eat_escape_up.get();
    let decision = step_escape_filter(phase, &mut flag, pressed, repeat);
    eat_escape_up.set(flag);
    match decision {
        EscapeDecision::PassThrough => false,
        EscapeDecision::Consume { cancel_active } => {
            if cancel_active && let Some(s) = slot.borrow().as_ref() {
                s.as_ivars().cancel_active();
            }
            true
        }
    }
}

/// Intercepts an Escape key event delivered through winit while a macOS drag-out session is live
/// (or swallows the matching auto-repeat / release of an Escape that just cancelled a drag).
pub fn consume_escape(pressed: bool, repeat: bool) -> bool {
    let event_time = current_event_time_bits();
    LIVE.with(|live| {
        EAT_ESCAPE_UP.with(|eat| {
            CANCEL_EVENT_TIME.with(|ts| {
                consume_escape_on(
                    live,
                    eat,
                    ts,
                    event_time,
                    pressed,
                    repeat,
                    primary_mouse_button_down,
                )
            })
        })
    })
}

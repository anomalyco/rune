//! Pure touch long-press hold timer state machine (`rune::machine`), stepped by [`step_hold`].
use crate::machine::{Attempt, Effects, Seq};

/// A finger held still this long (seconds) opens the menu under it (Chromium's
/// `long_press_time_in_ms`).
#[doc(hidden)] pub const LONG_PRESS: f64 = 0.5;
/// Fallback hold deadline (seconds) behind the browser's live `contextmenu` event under
/// `TouchHoldPolicy::HostContextMenu`: clears Android's longest Touch & Hold accessibility delay
/// (1500 ms + 100 ms tap timeout) while still guaranteeing a long press if a browser never sends
/// `contextmenu` (spoofed UA, embedded WebView, or kiosk).
#[doc(hidden)] pub const HOST_HOLD_FALLBACK: f64 = 1.7;

/// How a touch hold timer turns into a secondary press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub enum TouchHoldPolicy {
    /// Fire the secondary press directly when `clock >= due` (native hosts and headless default).
    #[default]
    DirectTimer,
    /// When `clock >= due`, wait one low-priority host turn (`TouchHoldCommand::Confirm`) so any
    /// queued release or move drains before confirming the hold (web iOS/iPadOS, Windows, macOS).
    ConfirmingTimer,
    /// Trust the browser's live `contextmenu` event (`HoldEvent::HostHold`) while arming a
    /// `HOST_HOLD_FALLBACK` confirming timer behind it so a wrong platform guess still gets a
    /// long press and no hold ever fires twice (web Android, Linux, ChromeOS).
    HostContextMenu,
}

/// Host-side command emitted when a web touch hold enters or leaves confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TouchHoldCommand {
    /// Schedule a low-priority confirmation turn for `attempt`.
    Confirm(Attempt),
    /// Cancel any pending confirmation turn.
    Cancel,
}

/// Long-press state for the active finger, stepped by [`step_hold`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum HoldState {
    /// No hold timer is armed (no finger down, or the finger moved to drag/pan/window-drag).
    #[default]
    Idle,
    /// Finger is still within `TOUCH_SLOP`; hold is due at `due` on the runtime clock.
    Armed { attempt: Attempt, due: f64 },
    /// Under `ConfirmingTimer`, `due` elapsed and the host is draining queued input on a
    /// low-priority turn before confirming `attempt`.
    Confirming { attempt: Attempt },
    /// A long press fired for this finger.
    Fired,
}

impl HoldState {
    /// Next wake deadline on the runtime clock while a hold timer is armed; `None` otherwise.
    #[inline]
    #[doc(hidden)] pub fn deadline(self) -> Option<f64> {
        match self {
            HoldState::Armed { due, .. } => Some(due),
            HoldState::Idle | HoldState::Confirming { .. } | HoldState::Fired => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum HoldEvent {
    /// A hold-eligible touch began at runtime clock `now` with event timestamp `event_time` and
    /// configured long-press delay `delay` (seconds).
    Start { now: f64, event_time: f64, policy: TouchHoldPolicy, delay: f64 },
    /// A frame ticked at runtime clock `now`.
    Tick { now: f64, policy: TouchHoldPolicy },
    /// The host's low-priority confirmation turn ran for `attempt`.
    Confirm { attempt: Attempt },
    /// The browser dispatched a live touch `contextmenu` event for the active finger.
    HostHold,
    /// The finger moved past `TOUCH_SLOP`, lifted, or was cancelled.
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum HoldEffect {
    /// Schedule a wake at `due` on the runtime clock.
    WakeAt(f64),
    /// Ask the host to yield a low-priority turn and reply with `HoldEvent::Confirm { attempt }`.
    ConfirmHold(Attempt),
    /// Cancel any pending host confirmation turn.
    CancelConfirm,
    /// Fire the secondary press now.
    Fire,
}

/// Validates a host-supplied touch long-press delay in seconds: positive finite values override
/// [`LONG_PRESS`]; zero, negative, or non-finite values fall back to [`LONG_PRESS`].
#[inline]
#[doc(hidden)] pub fn sanitize_long_press(secs: f64) -> Option<f64> {
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

/// Hold timeout duration for `policy` and host-configured `long_press` delay (`long_press` or
/// [`LONG_PRESS`] for direct/confirming timers, at least `HOST_HOLD_FALLBACK` behind the browser's
/// live `contextmenu` under `HostContextMenu`).
#[inline]
#[doc(hidden)] pub fn hold_duration(policy: TouchHoldPolicy, long_press: f64) -> f64 {
    let base = sanitize_long_press(long_press).unwrap_or(LONG_PRESS);
    match policy {
        TouchHoldPolicy::DirectTimer | TouchHoldPolicy::ConfirmingTimer => base,
        TouchHoldPolicy::HostContextMenu => HOST_HOLD_FALLBACK.max(base),
    }
}

/// Computes the hold deadline on the runtime clock. Under web policies (`ConfirmingTimer` and
/// `HostContextMenu`), subtracts `event_processing_delay = now - event_time` only when
/// `0 < delay < timeout`, matching Chromium's `TimeoutGestureHandler::Start`
/// (`kCompensateGestureDetectorTimeouts` with `kCompensateGestureTimeoutsForLongDelayedSequences = false`):
/// a malformed/future timestamp or a press delayed by `>= timeout` arms a full `timeout` instead
/// of firing immediately.
#[doc(hidden)] pub fn compensated_hold_due(now: f64, event_time: f64, policy: TouchHoldPolicy, long_press: f64) -> f64 {
    let timeout = hold_duration(policy, long_press);
    if policy == TouchHoldPolicy::DirectTimer || !event_time.is_finite() {
        return now + timeout;
    }
    let delay = now - event_time;
    if delay > 0.0 && delay < timeout { now + (timeout - delay) } else { now + timeout }
}

/// Pure transition function for touch long-press recognition.
#[doc(hidden)] pub fn step_hold(seq: &mut Seq, state: &mut HoldState, event: HoldEvent) -> Effects<HoldEffect> {
    match event {
        HoldEvent::Start { now, event_time, policy, delay } => {
            let cancel = matches!(*state, HoldState::Confirming { .. });
            let attempt = seq.next();
            let due = compensated_hold_due(now, event_time, policy, delay);
            *state = HoldState::Armed { attempt, due };
            if cancel {
                Effects::two(HoldEffect::CancelConfirm, HoldEffect::WakeAt(due))
            } else {
                Effects::one(HoldEffect::WakeAt(due))
            }
        }
        HoldEvent::Tick { now, policy } => match *state {
            HoldState::Armed { attempt, due } if now >= due => match policy {
                TouchHoldPolicy::DirectTimer => {
                    *state = HoldState::Fired;
                    Effects::one(HoldEffect::Fire)
                }
                TouchHoldPolicy::ConfirmingTimer | TouchHoldPolicy::HostContextMenu => {
                    *state = HoldState::Confirming { attempt };
                    Effects::one(HoldEffect::ConfirmHold(attempt))
                }
            },
            _ => Effects::none(),
        },
        HoldEvent::Confirm { attempt } => match *state {
            HoldState::Confirming { attempt: expected } if expected == attempt => {
                *state = HoldState::Fired;
                Effects::one(HoldEffect::Fire)
            }
            _ => Effects::none(),
        },
        HoldEvent::HostHold => match *state {
            HoldState::Armed { .. } => {
                *state = HoldState::Fired;
                Effects::one(HoldEffect::Fire)
            }
            HoldState::Confirming { .. } => {
                *state = HoldState::Fired;
                Effects::two(HoldEffect::CancelConfirm, HoldEffect::Fire)
            }
            HoldState::Idle | HoldState::Fired => Effects::none(),
        },
        HoldEvent::Cancel => {
            let cancel = matches!(*state, HoldState::Confirming { .. });
            *state = HoldState::Idle;
            if cancel { Effects::one(HoldEffect::CancelConfirm) } else { Effects::none() }
        }
    }
}

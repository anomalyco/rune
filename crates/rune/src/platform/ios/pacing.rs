//! Pure, clock-injected watchdog and 60 Hz fallback pacing state machine for iOS `DisplayLink`.
//!
//! On headless iOS simulators where `CADisplayLink` never delivers callbacks, an unpaused link
//! would otherwise stay silent forever and leave `RuneView` blank. This machine arms a short
//! watchdog ([`WATCHDOG_TIMEOUT`]) when the link unpauses, falls back to chained 60 Hz deadlines
//! ([`FALLBACK_PERIOD`]) if `CADisplayLink` stays silent, preserves the next eligible 60 Hz
//! deadline across short pause/resume cycles, and yields back to `CADisplayLink` immediately if a
//! native callback ever arrives.
//!
//! Kept free of UIKit, QuartzCore, and libdispatch so every transition runs headless on every host
//! with a deterministic clock.

use std::time::Duration;

use crate::machine::{Attempt, Effects, Seq};
use crate::time::Instant;

/// How long an unpaused `CADisplayLink` may stay silent before simulator fallback pacing engages.
pub(crate) const WATCHDOG_TIMEOUT: Duration = Duration::from_millis(250);

/// Target frame interval for main-queue fallback pacing (60 Hz).
pub(crate) const FALLBACK_PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 60);

/// Explicit pacing mode of an iOS `DisplayLink`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// Link is paused and `CADisplayLink` has neither delivered a tick nor timed out into
    /// fallback pacing.
    #[default]
    Paused,
    /// Link is unpaused; waiting up to [`WATCHDOG_TIMEOUT`] for the first `CADisplayLink` tick.
    Watching { attempt: Attempt, due: Instant },
    /// `CADisplayLink` delivered at least one native tick and is actively driving frames.
    NativeRunning,
    /// `CADisplayLink` delivered at least one native tick earlier and is currently paused.
    NativePaused,
    /// `CADisplayLink` stayed silent past [`WATCHDOG_TIMEOUT`]; main-queue timers pace frames at
    /// 60 Hz with chained deadlines.
    Fallback { attempt: Attempt, due: Instant },
    /// Fallback pacing was active and is now paused; `next_due` preserves the next eligible 60 Hz
    /// frame time across short pause/resume cycles.
    FallbackPaused { next_due: Instant },
    /// Link was invalidated on view teardown; terminal state ignoring all future events.
    Invalidated,
}

/// Inputs driving [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// `DisplayLink::set_paused(false)` was called at `now`.
    Resume { now: Instant },
    /// `DisplayLink::set_paused(true)` was called.
    Pause,
    /// A real `CADisplayLink` callback fired on the main thread.
    NativeTick,
    /// A timer scheduled by [`Effect::ScheduleTimer`] fired on the main queue at `now`.
    TimerFired { attempt: Attempt, now: Instant },
    /// `DisplayLink::invalidate()` was called during view teardown.
    Invalidate,
}

/// Declarative side effects the iOS display-link shell executes in response to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Schedule a one-shot main-queue timer after `delay` carrying fencing token `attempt`.
    ///
    /// When paired with [`Effect::DeliverTick`], this effect is always emitted first so the next
    /// 60 Hz tick stays armed even if delivering the current frame panics (matching `CADisplayLink`
    /// retrying on the following vsync).
    ScheduleTimer { attempt: Attempt, delay: Duration },
    /// Deliver `Event::DisplayLinkTick` to `RuneView` on the main thread.
    DeliverTick,
}

/// Bundled state and fencing-token generator held by iOS `DisplayLink`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pacer {
    pub(crate) state: State,
    seq: Seq,
}

impl Pacer {
    pub(crate) fn step(&mut self, event: Event) -> Effects<Effect> {
        step(&mut self.seq, &mut self.state, event)
    }
}

fn next_deadline(due: Instant, now: Instant) -> Instant {
    due.checked_add(FALLBACK_PERIOD)
        .filter(|&next| next > now)
        .unwrap_or_else(|| now.checked_add(FALLBACK_PERIOD).unwrap_or(now))
}

/// Pure transition for iOS `DisplayLink` watchdog and 60 Hz simulator fallback pacing.
pub(crate) fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    if matches!(*state, State::Invalidated) {
        return Effects::none();
    }

    match (*state, event) {
        (_, Event::Invalidate) => {
            *state = State::Invalidated;
            Effects::none()
        }
        (State::Paused, Event::Resume { now }) => {
            let attempt = seq.next();
            let due = now.checked_add(WATCHDOG_TIMEOUT).unwrap_or(now);
            *state = State::Watching { attempt, due };
            Effects::one(Effect::ScheduleTimer {
                attempt,
                delay: due.saturating_duration_since(now),
            })
        }
        (State::NativePaused, Event::Resume { .. }) => {
            *state = State::NativeRunning;
            Effects::none()
        }
        (State::FallbackPaused { next_due }, Event::Resume { now }) => {
            let attempt = seq.next();
            let due = next_due.max(now);
            let delay = due.saturating_duration_since(now);
            *state = State::Fallback { attempt, due };
            Effects::one(Effect::ScheduleTimer { attempt, delay })
        }
        (
            State::Watching { .. } | State::NativeRunning | State::Fallback { .. },
            Event::Resume { .. },
        ) => Effects::none(),
        (State::Watching { .. }, Event::Pause) => {
            *state = State::Paused;
            Effects::none()
        }
        (State::NativeRunning, Event::Pause) => {
            *state = State::NativePaused;
            Effects::none()
        }
        (State::Fallback { due, .. }, Event::Pause) => {
            *state = State::FallbackPaused { next_due: due };
            Effects::none()
        }
        (State::Paused | State::NativePaused | State::FallbackPaused { .. }, Event::Pause) => {
            Effects::none()
        }
        (State::Watching { .. } | State::Fallback { .. }, Event::NativeTick) => {
            *state = State::NativeRunning;
            Effects::none()
        }
        (State::Paused | State::FallbackPaused { .. }, Event::NativeTick) => {
            *state = State::NativePaused;
            Effects::none()
        }
        (State::NativeRunning | State::NativePaused, Event::NativeTick) => Effects::none(),
        (
            State::Watching { attempt, due } | State::Fallback { attempt, due },
            Event::TimerFired {
                attempt: fired,
                now,
            },
        ) if fired == attempt => {
            if now < due {
                let next_attempt = seq.next();
                let delay = due.saturating_duration_since(now);
                *state = match *state {
                    State::Watching { .. } => State::Watching {
                        attempt: next_attempt,
                        due,
                    },
                    _ => State::Fallback {
                        attempt: next_attempt,
                        due,
                    },
                };
                return Effects::one(Effect::ScheduleTimer {
                    attempt: next_attempt,
                    delay,
                });
            }
            let next_due = next_deadline(due, now);
            let next_attempt = seq.next();
            let delay = next_due.saturating_duration_since(now);
            *state = State::Fallback {
                attempt: next_attempt,
                due: next_due,
            };
            Effects::two(
                Effect::ScheduleTimer {
                    attempt: next_attempt,
                    delay,
                },
                Effect::DeliverTick,
            )
        }
        (_, Event::TimerFired { .. }) => Effects::none(),
        (State::Invalidated, _) => Effects::none(),
    }
}
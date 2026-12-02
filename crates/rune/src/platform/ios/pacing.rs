//! Pure, clock-injected `CADisplayLink` pacing for iOS `DisplayLink` and `RuneView`:
//!
//! 1. **Simulator fallback watchdog (`Pacer`)**: on headless iOS simulators where `CADisplayLink`
//!    never delivers callbacks, arms a short watchdog ([`WATCHDOG_TIMEOUT`]) when the link
//!    unpauses, falls back to chained 60 Hz deadlines ([`FALLBACK_PERIOD`]) if `CADisplayLink`
//!    stays silent, preserves the next eligible 60 Hz deadline across short pause/resume cycles,
//!    and yields back to `CADisplayLink` immediately if a native callback ever arrives.
//! 2. **Target-timestamp pacer (`TargetPacer`) & touch latency math**: converts
//!    `CADisplayLink.targetTimestamp` and `UITouch.timestamp` (both `CFTimeInterval` seconds on
//!    the `CACurrentMediaTime` / `mach_absolute_time` clock) onto [`crate::time::Instant`] with
//!    monotonic clamping across steady frames, clock jitter, wrap/jump glitches, pause/resume
//!    cycles, and fallback timer ticks.
//!
//! Kept free of UIKit and libdispatch so every transition runs headless on every host with a
//! deterministic clock.

#![cfg_attr(target_os = "ios", allow(unsafe_code))]

use std::time::Duration;

use crate::machine::{Attempt, Effects, Seq};
use crate::time::Instant;

/// How long an unpaused `CADisplayLink` may stay silent before simulator fallback pacing engages.
pub(crate) const WATCHDOG_TIMEOUT: Duration = Duration::from_millis(250);

/// Target frame interval for main-queue fallback pacing (60 Hz).
pub(crate) const FALLBACK_PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 60);

/// Maximum forward lead accepted from `CADisplayLink.targetTimestamp - CACurrentMediaTime()`.
/// Covers every real iOS refresh rate down to 10 Hz ProMotion LTPO (100 ms) while clamping
/// discontinuous or bogus forward jumps before they can push animation time into the future.
pub(crate) const MAX_TARGET_LEAD_SECS: f64 = 0.100;

/// Maximum backward age accepted when mapping `UITouch.timestamp` onto [`Instant`].
/// Guards against zero/uninitialized timestamps or bogus clock discontinuities while keeping
/// legitimate queued touch events intact.
pub(crate) const MAX_TOUCH_AGE_SECS: f64 = 5.0;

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

/// Explicit phase of the `CADisplayLink.targetTimestamp` -> [`Instant`] monotonic pacer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum TargetPhase {
    /// No frame has been paced yet.
    #[default]
    Idle,
    /// Actively pacing frames after reaching `last_target`; `last_media` records the previous
    /// `CADisplayLink` target in `CACurrentMediaTime` seconds when the last tick came from the
    /// display link.
    Active {
        last_target: Instant,
        last_media: Option<f64>,
    },
    /// Paused (idle rest, backgrounded, or detached) after reaching `last_target`. Preserves
    /// `last_target` so a rapid resume never steps the frame clock backwards, while dropping the
    /// prior `CFTimeInterval` anchor across the pause.
    Paused { last_target: Instant },
}

/// Output of [`TargetPacer::next_target`] for one rendered frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PacedFrame {
    /// Monotonic presentation target passed to `LayerHost::frame_at` and `FrameClock`.
    pub(crate) target: Instant,
    /// `true` when `target` was anchored from a valid `CADisplayLink` target timestamp; `false`
    /// when a fallback timer tick or invalid/zero link timestamp fell back to `now`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) from_display_link: bool,
}

/// Monotonic `CADisplayLink.targetTimestamp` -> [`Instant`] pacer for one `RuneView`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TargetPacer {
    phase: TargetPhase,
}

impl TargetPacer {
    /// Current explicit phase of the target pacer.
    #[cfg(test)]
    #[inline]
    pub(crate) const fn phase(&self) -> TargetPhase {
        self.phase
    }

    /// Last monotonically clamped frame target emitted by this pacer, if any.
    #[cfg(test)]
    #[inline]
    pub(crate) const fn last_target(&self) -> Option<Instant> {
        match self.phase {
            TargetPhase::Idle => None,
            TargetPhase::Active { last_target, .. } | TargetPhase::Paused { last_target } => {
                Some(last_target)
            }
        }
    }

    /// Marks the display link as paused (idle settle, backgrounding, or detach), preserving the
    /// monotonic floor while discarding any stale media-clock anchor.
    pub(crate) fn pause(&mut self) {
        self.phase = match self.phase {
            TargetPhase::Idle => TargetPhase::Idle,
            TargetPhase::Active { last_target, .. } | TargetPhase::Paused { last_target } => {
                TargetPhase::Paused { last_target }
            }
        };
    }

    /// Computes the monotonic presentation [`Instant`] for a frame arriving at wall time `now`
    /// with `CACurrentMediaTime()` equal to `media_now` and optional `CADisplayLink` target
    /// `target_timestamp`.
    ///
    /// - Valid finite positive `target_timestamp` (with finite non-negative `media_now`) maps
    ///   `lead = (target_timestamp - media_now).clamp(0.0, MAX_TARGET_LEAD_SECS)` ahead of `now`.
    /// - Missing (`None`, e.g. simulator fallback timer tick) or invalid (`<= 0.0` / non-finite)
    ///   timestamps fall back cleanly to `now`.
    /// - Every returned target is monotonically clamped to `>= last_target`, so clock skew,
    ///   wraps, pause/resume bursts, or interleaved fallback ticks never regress animation time.
    pub(crate) fn next_target(
        &mut self,
        now: Instant,
        media_now: f64,
        target_timestamp: Option<f64>,
    ) -> PacedFrame {
        let prev_target = match self.phase {
            TargetPhase::Idle => None,
            TargetPhase::Active { last_target, .. } | TargetPhase::Paused { last_target } => {
                Some(last_target)
            }
        };

        let (candidate, from_display_link, next_media) = match target_timestamp {
            Some(ts) if ts.is_finite() && ts > 0.0 && media_now.is_finite() && media_now >= 0.0 => {
                let raw_lead = ts - media_now;
                let lead = if raw_lead.is_finite() {
                    raw_lead.clamp(0.0, MAX_TARGET_LEAD_SECS)
                } else {
                    0.0
                };
                let candidate = now + Duration::from_secs_f64(lead);
                (candidate, true, Some(ts))
            }
            _ => (now, false, None),
        };

        let target = prev_target.map_or(candidate, |prev| candidate.max(prev));
        self.phase = TargetPhase::Active {
            last_target: target,
            last_media: next_media,
        };
        PacedFrame {
            target,
            from_display_link,
        }
    }
}

/// Resolves a usable `CFTimeInterval` presentation target from a `CADisplayLink` callback.
///
/// Prefers `target_timestamp` (iOS 10+, exact on variable-refresh ProMotion panels), falls back
/// to `timestamp + duration` when `target_timestamp` is unavailable/zero while both are valid,
/// and returns `None` when neither is valid (for example on simulators reporting all zeros).
#[inline]
pub(crate) fn resolve_display_link_target(
    target_timestamp: f64,
    timestamp: f64,
    duration: f64,
) -> Option<f64> {
    if target_timestamp.is_finite() && target_timestamp > 0.0 {
        return Some(target_timestamp);
    }
    if timestamp.is_finite() && timestamp > 0.0 && duration.is_finite() && duration > 0.0 {
        let sum = timestamp + duration;
        if sum.is_finite() && sum > 0.0 {
            return Some(sum);
        }
    }
    None
}

/// Converts a UIKit `UITouch.timestamp` (`touch_media_secs`, in `CACurrentMediaTime` seconds)
/// into a monotonic [`Instant`] anchored at `(now, media_now)`.
///
/// - Non-positive or non-finite timestamps (such as `0.0` from synthesized background cancels)
///   fall back to `now`.
/// - Timestamps at or ahead of `media_now` (clock read skew) clamp to `now`.
/// - Ages exceeding [`MAX_TOUCH_AGE_SECS`] clamp to `now - MAX_TOUCH_AGE_SECS` (or `now` if
///   `Instant` cannot represent an earlier time).
pub(crate) fn touch_instant(now: Instant, media_now: f64, touch_media_secs: f64) -> Instant {
    if !media_now.is_finite()
        || media_now < 0.0
        || !touch_media_secs.is_finite()
        || touch_media_secs <= 0.0
    {
        return now;
    }
    let age = media_now - touch_media_secs;
    if !age.is_finite() || age <= 0.0 {
        return now;
    }
    let clamped = age.min(MAX_TOUCH_AGE_SECS);
    now.checked_sub(Duration::from_secs_f64(clamped)).unwrap_or(now)
}

/// Computes touch-to-frame latency from a touch's arrival `Instant` (`touch_at`, mapped from
/// `UITouch.timestamp`) to a frame's presentation `Instant` (`frame_target`, mapped from
/// `CADisplayLink.targetTimestamp`, or submission time when presentation overruns).
#[cfg_attr(not(test), allow(dead_code))]
#[inline]
pub(crate) fn touch_to_frame_latency(touch_at: Instant, frame_target: Instant) -> Duration {
    frame_target.saturating_duration_since(touch_at)
}

#[cfg(target_os = "ios")]
#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    fn CACurrentMediaTime() -> f64;
}

/// Reads Apple's Core Animation monotonic media clock (`CACurrentMediaTime()`, in seconds), the
/// same clock domain as `CADisplayLink.targetTimestamp` and `UITouch.timestamp`.
#[cfg(target_os = "ios")]
#[inline]
pub(super) fn current_media_time() -> f64 {
    // SAFETY: `CACurrentMediaTime` is a thread-safe C function with no preconditions.
    unsafe { CACurrentMediaTime() }
}
//! Pure, clock-injected `CADisplayLink` pacing for iOS `DisplayLink`, `RuneView`, and embedded
//! [`LayerHost`](https://docs.rs/rune) hosts:
//!
//! 1. **Fallback & post-foreground watchdog (`Pacer`)**: arms a short watchdog
//!    ([`WATCHDOG_TIMEOUT`], 250 ms) on initial resume (for cold starts and headless simulators
//!    where `CADisplayLink` never fires) and again after an explicit [`Event::Foreground`]
//!    (scene foreground or layer reattach), while keeping ordinary idle pause/resume strictly
//!    zero-timer once a native tick has arrived. When `CADisplayLink` stays silent past the
//!    deadline, emits [`Effect::WatchdogTripped`] (carrying a structured [`WatchdogReport`] and
//!    emitting [`DiagnosticCode::DisplayLinkWatchdogTripped`] via `rune::on_diagnostic`), falls
//!    back to chained 60 Hz deadlines ([`FALLBACK_PERIOD`]), preserves the next eligible 60 Hz
//!    deadline across short pause/resume cycles, and yields back to `CADisplayLink` immediately
//!    if a native callback arrives.
//! 2. **Target-timestamp pacer (`TargetPacer`) & touch latency math**: converts
//!    `CADisplayLink.targetTimestamp` and `UITouch.timestamp` (both `CFTimeInterval` seconds on
//!    the `CACurrentMediaTime` / `mach_absolute_time` clock) onto [`rune_core::time::Instant`] with
//!    monotonic clamping across steady frames, clock jitter, wrap/jump glitches, pause/resume
//!    cycles, and fallback timer ticks.
//!
//! Kept free of UIKit and libdispatch so every transition compiles and runs headless on every
//! platform with a deterministic clock.

use std::fmt;
use std::time::Duration;

use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem};
use rune_core::machine::{Attempt, Effects, Seq};
use rune_core::time::Instant;

/// How long an unpaused `CADisplayLink` may stay silent before fallback pacing engages.
pub const WATCHDOG_TIMEOUT: Duration = Duration::from_millis(250);

/// Target frame interval for main-queue fallback pacing (60 Hz).
pub const FALLBACK_PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 60);

/// Maximum forward lead accepted from `CADisplayLink.targetTimestamp - CACurrentMediaTime()`.
/// Covers every real iOS refresh rate down to 10 Hz ProMotion LTPO (100 ms) while clamping
/// discontinuous or bogus forward jumps before they can push animation time into the future.
pub const MAX_TARGET_LEAD_SECS: f64 = 0.100;

/// Minimum plausible display refresh period accepted from `CADisplayLink` (240 Hz).
pub const MIN_REFRESH_PERIOD_SECS: f64 = 1.0 / 240.0;

/// Default display refresh period assumed before a native `CADisplayLink` tick reports one
/// (60 Hz), and upper bound for resolved refresh periods when dropped frames stretch
/// `targetTimestamp - timestamp`.
pub const DEFAULT_REFRESH_PERIOD_SECS: f64 = 1.0 / 60.0;

/// Maximum backward age accepted when mapping `UITouch.timestamp` onto [`Instant`].
/// Guards against zero/uninitialized timestamps or bogus clock discontinuities while keeping
/// legitimate queued touch events intact.
pub const MAX_TOUCH_AGE_SECS: f64 = 5.0;

/// Why the display-link watchdog was armed before a missed native tick tripped it.
///
/// Distinguishes an initial cold start (or headless simulator where `CADisplayLink` never fires)
/// from a post-foreground / post-reattach stall after returning from the background.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WatchdogReason {
    /// Initial startup before any native `CADisplayLink` tick has been observed.
    InitialStart,
    /// Re-armed after an explicit [`Event::Foreground`] (scene foreground or layer reattach).
    PostForeground,
}

impl WatchdogReason {
    /// Stable `snake_case` label for logs and diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InitialStart => "initial_start",
            Self::PostForeground => "post_foreground",
        }
    }
}

impl fmt::Display for WatchdogReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured report emitted once when the display-link watchdog expires without receiving a
/// native `CADisplayLink` callback and switches pacing to 60 Hz main-queue fallback timers.
///
/// Receiving this report (via [`Effect::WatchdogTripped`] or
/// [`DiagnosticCode::DisplayLinkWatchdogTripped`]) confirms the main thread was alive enough to
/// run the watchdog timer callback and records `elapsed` vs. `timeout`, `reason`, and
/// `had_native_tick` so embedded hosts can distinguish a missed native `CADisplayLink` tick from
/// an OS watchdog termination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchdogReport {
    /// Why the watchdog was armed ([`WatchdogReason::InitialStart`] or
    /// [`WatchdogReason::PostForeground`]).
    pub reason: WatchdogReason,
    /// Fencing attempt token of the watchdog timer that expired.
    pub attempt: Attempt,
    /// Configured watchdog deadline duration ([`WATCHDOG_TIMEOUT`], 250 ms).
    pub timeout: Duration,
    /// Actual elapsed duration from when the watchdog was armed until the timer fired
    /// (always `>= timeout`; values well above `timeout` indicate main-thread scheduling lag).
    pub elapsed: Duration,
    /// Whether at least one native `CADisplayLink` tick was observed before this trip.
    /// `true` on a physical device whose display link previously worked and then stalled after
    /// foreground/reattach; `false` on a cold start or headless simulator where native ticks
    /// never arrived.
    pub had_native_tick: bool,
    /// Cumulative 1-based count of watchdog trips observed by this [`Pacer`] instance.
    pub trip_count: u32,
}

impl WatchdogReport {
    /// Formats a structured one-line diagnostic summary describing the watchdog trip.
    pub fn diagnostic_message(&self) -> String {
        format!(
            "display-link watchdog tripped ({}; elapsed={}ms, timeout={}ms, had_native_tick={}, trip={}): falling back to 60 Hz timer pacing",
            self.reason,
            self.elapsed.as_millis(),
            self.timeout.as_millis(),
            self.had_native_tick,
            self.trip_count,
        )
    }

    /// Emits [`DiagnosticCode::DisplayLinkWatchdogTripped`] via Rune's diagnostic pipeline
    /// (`rune::on_diagnostic` / `rune::tap_diagnostics`).
    ///
    /// [`Pacer::step`] and [`Pacer::step_with_window`] call this automatically; callers using
    /// [`Pacer::step_pure`] under a mutex should call this after releasing the lock.
    pub fn emit_diagnostic(&self, window: Option<&str>) {
        let msg = self.diagnostic_message();
        rune_core::diagnostic::emit(
            DiagnosticSubsystem::Surface,
            DiagnosticSeverity::Degraded,
            DiagnosticCode::DisplayLinkWatchdogTripped,
            window,
            &msg,
        );
    }
}

/// Explicit pacing mode of an iOS `DisplayLink` or embedded host pacer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Link is paused and `CADisplayLink` has neither delivered a tick nor timed out into
    /// fallback pacing.
    #[default]
    Paused,
    /// Link is paused after an explicit [`Event::Foreground`] (scene foreground or layer
    /// reattach); the next [`Event::Resume`] arms a fresh [`WATCHDOG_TIMEOUT`] window with
    /// [`WatchdogReason::PostForeground`] while keeping the link timer-free until resumed.
    PausedPostForeground,
    /// Link is unpaused; waiting up to [`WATCHDOG_TIMEOUT`] for a `CADisplayLink` tick.
    Watching {
        attempt: Attempt,
        armed_at: Instant,
        due: Instant,
        reason: WatchdogReason,
    },
    /// `CADisplayLink` delivered at least one native tick in the current foreground session and
    /// is actively driving frames.
    NativeRunning,
    /// `CADisplayLink` delivered at least one native tick in the current foreground session and
    /// is currently paused; ordinary [`Event::Resume`] returns directly to [`Self::NativeRunning`]
    /// with zero timers.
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

/// Inputs driving [`Pacer`] and [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// `CADisplayLink` was unpaused (`set_paused(false)`) at `now`.
    Resume { now: Instant },
    /// `CADisplayLink` was paused (`set_paused(true)`).
    Pause,
    /// The host scene returned to the foreground or reattached its rendering layer at `now`.
    ///
    /// Re-arms the [`WATCHDOG_TIMEOUT`] (250 ms) native-tick watchdog without adding timers to
    /// ordinary idle pause/resume cycles: if currently paused, marks the pacer so the next
    /// [`Event::Resume`] arms the watchdog; if already running, arms the watchdog immediately.
    /// Idempotent when called back-to-back (for example on both scene foreground and layer
    /// reattach).
    Foreground { now: Instant },
    /// A real `CADisplayLink` callback fired on the main thread.
    NativeTick,
    /// A timer scheduled by [`Effect::ScheduleTimer`] fired on the main queue at `now`.
    TimerFired { attempt: Attempt, now: Instant },
    /// `CADisplayLink` was invalidated during view teardown.
    Invalidate,
}

/// Declarative side effects the display-link shell executes in response to [`Pacer::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Schedule a one-shot main-queue timer after `delay` carrying fencing token `attempt`.
    ///
    /// When paired with [`Effect::DeliverTick`], this effect is always emitted first so the next
    /// 60 Hz tick stays armed even if delivering the current frame panics (matching `CADisplayLink`
    /// retrying on the following vsync).
    ScheduleTimer { attempt: Attempt, delay: Duration },
    /// The 250 ms native-tick watchdog expired without receiving a native `CADisplayLink` tick
    /// and pacing transitioned into 60 Hz fallback mode.
    WatchdogTripped(WatchdogReport),
    /// Deliver a frame tick to the hosted view on the main thread.
    DeliverTick,
}

/// Bundled state, fencing-token generator, and trip counters held by `DisplayLink` or an embedded
/// host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pacer {
    pub state: State,
    seq: Seq,
    had_native_tick: bool,
    trip_count: u32,
}

impl Pacer {
    /// Creates a new paused [`Pacer`].
    pub const fn new() -> Self {
        Self {
            state: State::Paused,
            seq: Seq::new(),
            had_native_tick: false,
            trip_count: 0,
        }
    }

    /// Current explicit pacing [`State`].
    #[inline]
    pub const fn state(&self) -> State {
        self.state
    }

    /// Whether at least one native `CADisplayLink` tick has ever been observed by this pacer.
    #[inline]
    pub const fn had_native_tick(&self) -> bool {
        self.had_native_tick
    }

    /// Total number of watchdog trips observed by this pacer.
    #[inline]
    pub const fn trip_count(&self) -> u32 {
        self.trip_count
    }

    /// Advances the pacer, returning declarative [`Effect`]s and automatically emitting
    /// [`DiagnosticCode::DisplayLinkWatchdogTripped`] via `rune::on_diagnostic` whenever the
    /// watchdog trips.
    pub fn step(&mut self, event: Event) -> Effects<Effect> {
        self.step_with_window(event, None)
    }

    /// Like [`Self::step`], tagging any emitted [`DiagnosticCode::DisplayLinkWatchdogTripped`]
    /// diagnostic with `window`.
    pub fn step_with_window(&mut self, event: Event, window: Option<&str>) -> Effects<Effect> {
        let (effects, tripped) = self.step_inner(event);
        if let Some(report) = tripped {
            report.emit_diagnostic(window);
        }
        effects
    }

    /// Pure state transition without emitting global diagnostics.
    ///
    /// Use this when stepping a [`Pacer`] inside a mutex lock and then call
    /// [`WatchdogReport::emit_diagnostic`] on any [`Effect::WatchdogTripped`] after releasing the
    /// lock so diagnostic hooks never run while holding an internal mutex.
    pub fn step_pure(&mut self, event: Event) -> Effects<Effect> {
        self.step_inner(event).0
    }

    fn step_inner(&mut self, event: Event) -> (Effects<Effect>, Option<WatchdogReport>) {
        step_raw(
            &mut self.seq,
            &mut self.state,
            &mut self.had_native_tick,
            &mut self.trip_count,
            event,
        )
    }
}

fn next_deadline(due: Instant, now: Instant) -> Instant {
    due.checked_add(FALLBACK_PERIOD)
        .filter(|&next| next > now)
        .unwrap_or_else(|| now.checked_add(FALLBACK_PERIOD).unwrap_or(now))
}

fn arm_watchdog(
    seq: &mut Seq,
    state: &mut State,
    now: Instant,
    reason: WatchdogReason,
) -> Effects<Effect> {
    let attempt = seq.next();
    let due = now.checked_add(WATCHDOG_TIMEOUT).unwrap_or(now);
    *state = State::Watching {
        attempt,
        armed_at: now,
        due,
        reason,
    };
    Effects::one(Effect::ScheduleTimer {
        attempt,
        delay: due.saturating_duration_since(now),
    })
}

fn step_raw(
    seq: &mut Seq,
    state: &mut State,
    had_native_tick: &mut bool,
    trip_count: &mut u32,
    event: Event,
) -> (Effects<Effect>, Option<WatchdogReport>) {
    if matches!(*state, State::Invalidated) {
        return (Effects::none(), None);
    }

    match (*state, event) {
        (_, Event::Invalidate) => {
            *state = State::Invalidated;
            (Effects::none(), None)
        }
        (State::Paused, Event::Resume { now }) => (
            arm_watchdog(seq, state, now, WatchdogReason::InitialStart),
            None,
        ),
        (State::PausedPostForeground, Event::Resume { now }) => (
            arm_watchdog(seq, state, now, WatchdogReason::PostForeground),
            None,
        ),
        (State::NativePaused, Event::Resume { .. }) => {
            *state = State::NativeRunning;
            (Effects::none(), None)
        }
        (State::FallbackPaused { next_due }, Event::Resume { now }) => {
            let attempt = seq.next();
            let due = next_due.max(now);
            let delay = due.saturating_duration_since(now);
            *state = State::Fallback { attempt, due };
            (Effects::one(Effect::ScheduleTimer { attempt, delay }), None)
        }
        (
            State::Watching { .. } | State::NativeRunning | State::Fallback { .. },
            Event::Resume { .. },
        ) => (Effects::none(), None),
        (
            State::Watching {
                reason: WatchdogReason::PostForeground,
                ..
            },
            Event::Pause,
        ) => {
            *state = State::PausedPostForeground;
            (Effects::none(), None)
        }
        (
            State::Watching {
                reason: WatchdogReason::InitialStart,
                ..
            },
            Event::Pause,
        ) => {
            *state = State::Paused;
            (Effects::none(), None)
        }
        (State::NativeRunning, Event::Pause) => {
            *state = State::NativePaused;
            (Effects::none(), None)
        }
        (State::Fallback { due, .. }, Event::Pause) => {
            *state = State::FallbackPaused { next_due: due };
            (Effects::none(), None)
        }
        (
            State::Paused
            | State::PausedPostForeground
            | State::NativePaused
            | State::FallbackPaused { .. },
            Event::Pause,
        ) => (Effects::none(), None),
        (State::NativePaused | State::FallbackPaused { .. }, Event::Foreground { .. }) => {
            *state = State::PausedPostForeground;
            (Effects::none(), None)
        }
        (State::NativeRunning | State::Fallback { .. }, Event::Foreground { now }) => (
            arm_watchdog(seq, state, now, WatchdogReason::PostForeground),
            None,
        ),
        (
            State::Paused | State::PausedPostForeground | State::Watching { .. },
            Event::Foreground { .. },
        ) => (Effects::none(), None),
        (State::Watching { .. } | State::Fallback { .. }, Event::NativeTick) => {
            *had_native_tick = true;
            *state = State::NativeRunning;
            (Effects::none(), None)
        }
        (State::PausedPostForeground, Event::NativeTick) => {
            *had_native_tick = true;
            // A late native tick arriving while still paused does not confirm live cadence after
            // resume; keep `PausedPostForeground` so the next `Event::Resume` still arms the
            // 250 ms post-foreground watchdog.
            (Effects::none(), None)
        }
        (State::Paused | State::FallbackPaused { .. }, Event::NativeTick) => {
            *had_native_tick = true;
            *state = State::NativePaused;
            (Effects::none(), None)
        }
        (State::NativeRunning | State::NativePaused, Event::NativeTick) => {
            *had_native_tick = true;
            (Effects::none(), None)
        }
        (
            State::Watching {
                attempt,
                armed_at,
                due,
                reason,
            },
            Event::TimerFired {
                attempt: fired,
                now,
            },
        ) if fired == attempt => {
            if now < due {
                let next_attempt = seq.next();
                let delay = due.saturating_duration_since(now);
                *state = State::Watching {
                    attempt: next_attempt,
                    armed_at,
                    due,
                    reason,
                };
                return (
                    Effects::one(Effect::ScheduleTimer {
                        attempt: next_attempt,
                        delay,
                    }),
                    None,
                );
            }
            *trip_count = trip_count.saturating_add(1);
            let report = WatchdogReport {
                reason,
                attempt,
                timeout: WATCHDOG_TIMEOUT,
                elapsed: now.saturating_duration_since(armed_at),
                had_native_tick: *had_native_tick,
                trip_count: *trip_count,
            };
            let next_due = next_deadline(due, now);
            let next_attempt = seq.next();
            let delay = next_due.saturating_duration_since(now);
            *state = State::Fallback {
                attempt: next_attempt,
                due: next_due,
            };
            let mut effects = Effects::two(
                Effect::ScheduleTimer {
                    attempt: next_attempt,
                    delay,
                },
                Effect::WatchdogTripped(report),
            );
            effects.push(Effect::DeliverTick);
            (effects, Some(report))
        }
        (
            State::Fallback { attempt, due },
            Event::TimerFired {
                attempt: fired,
                now,
            },
        ) if fired == attempt => {
            if now < due {
                let next_attempt = seq.next();
                let delay = due.saturating_duration_since(now);
                *state = State::Fallback {
                    attempt: next_attempt,
                    due,
                };
                return (
                    Effects::one(Effect::ScheduleTimer {
                        attempt: next_attempt,
                        delay,
                    }),
                    None,
                );
            }
            let next_due = next_deadline(due, now);
            let next_attempt = seq.next();
            let delay = next_due.saturating_duration_since(now);
            *state = State::Fallback {
                attempt: next_attempt,
                due: next_due,
            };
            (
                Effects::two(
                    Effect::ScheduleTimer {
                        attempt: next_attempt,
                        delay,
                    },
                    Effect::DeliverTick,
                ),
                None,
            )
        }
        (_, Event::TimerFired { .. }) => (Effects::none(), None),
        (State::Invalidated, _) => (Effects::none(), None),
    }
}

/// Pure stateless transition for iOS `DisplayLink` watchdog and 60 Hz fallback pacing.
///
/// Prefer [`Pacer::step`] (or [`Pacer::step_pure`]) so `had_native_tick` and `trip_count` are
/// tracked across transitions.
pub fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    let mut had_native_tick = matches!(
        *state,
        State::NativeRunning | State::NativePaused | State::PausedPostForeground
    );
    let mut trip_count = 0;
    step_raw(seq, state, &mut had_native_tick, &mut trip_count, event).0
}

/// Explicit phase of the `CADisplayLink.targetTimestamp` -> [`Instant`] monotonic pacer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TargetPhase {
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
pub struct PacedFrame {
    /// Monotonic presentation target passed to `LayerHost::frame_at` and `FrameClock`.
    pub target: Instant,
    /// `true` when `target` was anchored from a valid `CADisplayLink` target timestamp; `false`
    /// when a fallback timer tick or invalid/zero link timestamp fell back to `now`.
    pub from_display_link: bool,
}

/// Monotonic `CADisplayLink.targetTimestamp` -> [`Instant`] pacer for `RuneView` or an embedded
/// `LayerHost`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TargetPacer {
    phase: TargetPhase,
}

impl TargetPacer {
    /// Current explicit phase of the target pacer.
    #[inline]
    pub const fn phase(&self) -> TargetPhase {
        self.phase
    }

    /// Last monotonically clamped frame target emitted by this pacer, if any.
    #[inline]
    pub const fn last_target(&self) -> Option<Instant> {
        match self.phase {
            TargetPhase::Idle => None,
            TargetPhase::Active { last_target, .. } | TargetPhase::Paused { last_target } => {
                Some(last_target)
            }
        }
    }

    /// Marks the display link as paused (idle settle, backgrounding, or detach), preserving the
    /// monotonic floor while discarding any stale media-clock anchor.
    pub fn pause(&mut self) {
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
    pub fn next_target(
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
                let candidate = Duration::try_from_secs_f64(lead)
                    .ok()
                    .and_then(|d| now.checked_add(d))
                    .unwrap_or(now);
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
pub fn resolve_display_link_target(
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

/// Resolves the active display refresh period (in seconds) from a `CADisplayLink` callback.
///
/// Prefers `target_timestamp - timestamp` when `timestamp > 0.0` and the delta is in
/// `(0.0, MAX_TARGET_LEAD_SECS]` (detecting 60 Hz Low Power Mode on 120 Hz ProMotion panels while
/// capping multi-frame hitches at `DEFAULT_REFRESH_PERIOD_SECS`), falls back to `duration` in the
/// same valid range when the timestamp delta is stale or missing, and returns `None` otherwise.
#[inline]
pub fn resolve_display_link_period(
    target_timestamp: f64,
    timestamp: f64,
    duration: f64,
) -> Option<f64> {
    if timestamp.is_finite() && timestamp > 0.0 && target_timestamp.is_finite() {
        let delta = target_timestamp - timestamp;
        if delta.is_finite() && delta > 0.0 && delta <= MAX_TARGET_LEAD_SECS {
            return Some(delta.clamp(MIN_REFRESH_PERIOD_SECS, DEFAULT_REFRESH_PERIOD_SECS));
        }
    }
    if duration.is_finite() && duration > 0.0 && duration <= MAX_TARGET_LEAD_SECS {
        return Some(duration.clamp(MIN_REFRESH_PERIOD_SECS, DEFAULT_REFRESH_PERIOD_SECS));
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
pub fn touch_instant(now: Instant, media_now: f64, touch_media_secs: f64) -> Instant {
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
    now.checked_sub(Duration::from_secs_f64(clamped))
        .unwrap_or(now)
}

/// Computes touch-to-frame latency from a touch's arrival `Instant` (`touch_at`, mapped from
/// `UITouch.timestamp`) to a frame's presentation `Instant` (`frame_target`, mapped from
/// `CADisplayLink.targetTimestamp`, or submission time when presentation overruns).
#[inline]
pub fn touch_to_frame_latency(touch_at: Instant, frame_target: Instant) -> Duration {
    frame_target.saturating_duration_since(touch_at)
}

#[cfg(test)]
#[path = "ios_tests.rs"]
mod tests;
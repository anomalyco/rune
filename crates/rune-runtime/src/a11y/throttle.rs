//! Motion-deferral and commit-pacing state machine for desktop AccessKit tree updates.
//!
//! At rest every host turn syncs tree changes immediately. While non-streaming motion runs
//! (scroll momentum, pointer/payload drag, layout/size springs, window motion, or non-streaming
//! animation tracks), geometry-only updates hold in [`State::Defer`] without firing a Frame-0
//! sync or arming an 80 ms mid-animation wake timer (exposing only the [`MOTION_MAX_DEFER`]
//! 1000 ms safety-cap deadline), flushing once motion clears or when the 1000 ms cap expires so
//! screen readers never starve). Pure `GROWTH | REVEAL` streaming and back-to-back unprompted
//! background/poll commits (`CommitWhy::POLL | CommitWhy::RETAINED` without `CommitWhy::INPUT`
//! or layout reset) are paced to [`SYNC_INTERVAL`] (80 ms, adaptive up to
//! [`MAX_ADAPTIVE_INTERVAL`]). Urgent semantic changes (activation, held announcement, discrete
//! semantic user input commits with `CommitWhy::INPUT`, live-text edit, focus/proxy-focus move,
//! modal/`a11y_modal` toggle, live-region update, focused input edit, caret-browse selection,
//! `Tx::announce`) always flush immediately (0 ms), while geometry-only drag/hover input commits
//! stay deferred during active motion.
#![cfg_attr(not(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))), allow(dead_code))]

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

/// Minimum spacing between non-urgent desktop AccessKit syncs during active streaming or
/// back-to-back background poll commits (12.5 Hz).
#[doc(hidden)] pub const SYNC_INTERVAL: Duration = Duration::from_millis(80);

/// Upper bound for adaptive non-urgent cooldown spacing when accessibility tree building and
/// platform dispatch are slow (8× backoff at >= 8 ms syncs, capped at 600 ms).
#[doc(hidden)] pub const MAX_ADAPTIVE_INTERVAL: Duration = Duration::from_millis(600);

/// Safety cap for deferring geometry-only accessibility syncs during genuinely perpetual motion
/// (such as infinite loop animations or sustained drag/scroll) so screen readers never starve.
#[doc(hidden)] pub const MOTION_MAX_DEFER: Duration = Duration::from_millis(1000);

/// Effective non-urgent pacing interval adapted from the previous total sync duration
/// (tree update + platform dispatch) so a slow sync backs off cleanly (8× once sync work reaches
/// 8 ms, e.g. 25 ms -> 200 ms, while fast < 8 ms syncs stay at [`SYNC_INTERVAL`]).
#[inline]
#[doc(hidden)] pub fn adaptive_interval(last_sync_dur: Duration) -> Duration {
    let scaled = if last_sync_dur >= Duration::from_millis(8) {
        last_sync_dur.saturating_mul(8)
    } else {
        last_sync_dur.saturating_mul(2)
    };
    SYNC_INTERVAL.max(scaled).min(MAX_ADAPTIVE_INTERVAL)
}

/// Mode of the desktop AccessKit motion-deferral and commit pacer.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// At rest: every turn's changes sync immediately.
    #[default]
    Rest,
    /// Geometry-only updates are deferred while active motion runs (`motion == true` and
    /// `!urgent`). Never arms an 80 ms mid-animation timer: exposes only the guaranteed
    /// [`MOTION_MAX_DEFER`] (1000 ms) safety-cap deadline `cap_due` via [`Self::deadline`] so
    /// finite animations flush cleanly on settle while genuinely perpetual motion can never
    /// starve assistive clients even across `Unchanged` turns.
    Defer { cap_due: Instant },
    /// Synced while `GROWTH | REVEAL` streaming was active at `last_sync`;
    /// no update is currently held.
    Cooldown { last_sync: Instant },
    /// A non-urgent turn arrived inside the streaming cooldown window; sync waits until
    /// `due`, an urgent change, or streaming settling.
    Holding { due: Instant },
    /// Synced after an unprompted background/poll commit at `last_sync`; no update is currently
    /// held (`deadline() == None`), and a follow-up non-urgent commit inside [`SYNC_INTERVAL`]
    /// coalesces into [`Self::HoldingCommit`].
    CommitCooldown { last_sync: Instant },
    /// A non-urgent background/poll commit arrived inside [`Self::CommitCooldown`]; sync waits
    /// until `due` or an urgent change.
    HoldingCommit { due: Instant },
}

impl State {
    /// Wake deadline for a held update, so the event loop flushes even when frames stop arriving
    /// or remain `FrameOutcome::Unchanged`. In [`State::Defer`] this is strictly the
    /// [`MOTION_MAX_DEFER`] (1000 ms) safety cap — never an 80 ms mid-animation timer.
    #[cfg(any(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")), any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)]
    pub fn deadline(&self) -> Option<Instant> {
        match *self {
            Self::Defer { cap_due: due } | Self::Holding { due } | Self::HoldingCommit { due } => {
                Some(due)
            }
            Self::Rest | Self::Cooldown { .. } | Self::CommitCooldown { .. } => None,
        }
    }

    /// True while geometry-only updates are held in [`State::Defer`] waiting for motion to settle.
    #[cfg(any(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")), any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)]
    pub fn is_deferred(&self) -> bool {
        matches!(*self, Self::Defer { .. })
    }

    /// Resets the pacer back to [`State::Rest`] without emitting effects.
    #[inline]
    #[doc(hidden)]
    pub fn reset(&mut self) {
        for Effect::SyncNow in step(self, Event::Reset) {}
    }

    /// Updates the post-sync anchor after tree building and platform `dispatch()` complete so
    /// slow synchronous UIA/AX calls start their next cooldown or deferral window *after*
    /// returning rather than before starting. Callers that kept bounds deferred on a mid-motion
    /// urgent sync (`BoundsMode::DeferInMotion`) must skip this so `State::Defer::cap_due` is
    /// only extended once geometry actually flushes.
    #[inline]
    #[doc(hidden)] pub fn record_sync_finished(&mut self, finished_at: Instant) {
        match self {
            Self::Cooldown { last_sync } | Self::CommitCooldown { last_sync } => {
                *last_sync = finished_at;
            }
            Self::Defer { cap_due } => {
                *cap_due = finished_at + MOTION_MAX_DEFER;
            }
            Self::Rest | Self::Holding { .. } | Self::HoldingCommit { .. } => {}
        }
    }
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    /// End of a host turn while the accessibility tree is active.
    Turn {
        now: Instant,
        /// A scroll viewport has ongoing motion or a pointer/payload drag is active.
        motion: bool,
        /// Unprompted streaming text growth or reveal (`AnimSource::GROWTH | AnimSource::REVEAL`)
        /// is active, pacing non-urgent token commits identically to motion.
        streaming: bool,
        /// Activation, held announcement, input/non-streaming commit, live-text change, focus
        /// move, modal toggle, caret-browse selection change, live-region update, or
        /// `Tx::announce` requires an immediate flush even during motion or streaming.
        urgent: bool,
    },
    /// End of a host turn carrying an unprompted background/poll commit without active scroll,
    /// drag, or `GROWTH | REVEAL` streaming.
    PollCommit {
        now: Instant,
        /// Activation, held announcement, live-text edit, focus/proxy-focus move, modal /
        /// `a11y_modal` toggle, live-region update, caret-browse selection change, or
        /// `Tx::announce` requires an immediate flush (0 ms).
        urgent: bool,
    },
    /// Tree deactivated or surface reset: drop any held sync deadline.
    Reset,
}

/// Action the desktop adapter carries out after [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Pull pending tree changes from `RuntimeCore` and send them to the platform adapter.
    SyncNow,
}

/// Whether `event` triggers the [`MOTION_MAX_DEFER`] safety-cap flush from [`State::Defer`],
/// which must emit updated bounds even while non-streaming motion remains active (including when
/// an urgent semantic turn arrives at or past `cap_due`).
#[inline]
#[doc(hidden)] pub fn is_defer_deadline(state: State, event: Event) -> bool {
    matches!(
        (state, event),
        (State::Defer { cap_due }, Event::Turn { now, motion: true, .. }) if now >= cap_due
    )
}

/// Pure transition for [`State`] using [`SYNC_INTERVAL`].
#[inline]
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    step_with_interval(state, event, SYNC_INTERVAL)
}

/// Pure transition for [`State`] using a caller-supplied pacing `interval` (typically
/// [`adaptive_interval`]).
#[doc(hidden)] pub fn step_with_interval(
    state: &mut State,
    event: Event,
    interval: Duration,
) -> Effects<Effect> {
    match event {
        Event::Reset => {
            *state = State::Rest;
            Effects::none()
        }
        Event::Turn {
            now,
            motion: false,
            streaming: false,
            urgent,
        } => match *state {
            State::Rest | State::Defer { .. } | State::Cooldown { .. } | State::Holding { .. } => {
                *state = State::Rest;
                Effects::one(Effect::SyncNow)
            }
            State::CommitCooldown { .. } | State::HoldingCommit { .. } if urgent => {
                *state = State::Rest;
                Effects::one(Effect::SyncNow)
            }
            State::CommitCooldown { last_sync } => {
                if now >= last_sync + interval {
                    *state = State::Rest;
                    Effects::one(Effect::SyncNow)
                } else {
                    Effects::none()
                }
            }
            State::HoldingCommit { due } => {
                if now >= due {
                    *state = State::Rest;
                    Effects::one(Effect::SyncNow)
                } else {
                    Effects::none()
                }
            }
        },
        Event::Turn {
            now,
            motion: true,
            urgent: true,
            ..
        } => {
            let cap_due = match *state {
                State::Defer { cap_due } if now < cap_due => cap_due,
                _ => now + MOTION_MAX_DEFER,
            };
            *state = State::Defer { cap_due };
            Effects::one(Effect::SyncNow)
        }
        Event::Turn {
            now,
            motion: true,
            urgent: false,
            ..
        } => match *state {
            State::Defer { cap_due } => {
                if now >= cap_due {
                    *state = State::Defer { cap_due: now + MOTION_MAX_DEFER };
                    Effects::one(Effect::SyncNow)
                } else {
                    Effects::none()
                }
            }
            State::Rest
            | State::Cooldown { .. }
            | State::Holding { .. }
            | State::CommitCooldown { .. }
            | State::HoldingCommit { .. } => {
                *state = State::Defer { cap_due: now + MOTION_MAX_DEFER };
                Effects::none()
            }
        },
        Event::Turn {
            now,
            motion: false,
            streaming: true,
            urgent: true,
        } => {
            *state = State::Cooldown { last_sync: now };
            Effects::one(Effect::SyncNow)
        }
        Event::Turn {
            now,
            motion: false,
            streaming: true,
            urgent: false,
        } => match *state {
            State::Rest | State::Defer { .. } => {
                *state = State::Cooldown { last_sync: now };
                Effects::one(Effect::SyncNow)
            }
            State::Cooldown { last_sync } | State::CommitCooldown { last_sync } => {
                let due = last_sync + interval;
                if now >= due {
                    *state = State::Cooldown { last_sync: now };
                    Effects::one(Effect::SyncNow)
                } else {
                    *state = State::Holding { due };
                    Effects::none()
                }
            }
            State::Holding { due } | State::HoldingCommit { due } => {
                if now >= due {
                    *state = State::Cooldown { last_sync: now };
                    Effects::one(Effect::SyncNow)
                } else {
                    *state = State::Holding { due };
                    Effects::none()
                }
            }
        },
        Event::PollCommit { now, urgent: true } => {
            *state = State::CommitCooldown { last_sync: now };
            Effects::one(Effect::SyncNow)
        }
        Event::PollCommit { now, urgent: false } => match *state {
            State::Rest | State::Defer { .. } => {
                *state = State::CommitCooldown { last_sync: now };
                Effects::one(Effect::SyncNow)
            }
            State::Cooldown { last_sync } | State::CommitCooldown { last_sync } => {
                let due = last_sync + interval;
                if now >= due {
                    *state = State::CommitCooldown { last_sync: now };
                    Effects::one(Effect::SyncNow)
                } else {
                    *state = State::HoldingCommit { due };
                    Effects::none()
                }
            }
            State::Holding { due } | State::HoldingCommit { due } => {
                if now >= due {
                    *state = State::CommitCooldown { last_sync: now };
                    Effects::one(Effect::SyncNow)
                } else {
                    *state = State::HoldingCommit { due };
                    Effects::none()
                }
            }
        },
    }
}

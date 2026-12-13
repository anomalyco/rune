//! Motion- and commit-pacing state machine for desktop AccessKit tree updates.
//!
//! At rest every host turn syncs tree changes immediately. While a scroll viewport moves, a
//! pointer/payload drag is active, or unprompted streaming text growth/reveal runs, non-urgent
//! updates (scroll offsets, sticky bounds, live-only drag motion, streaming token commits) are
//! paced to at most once per [`SYNC_INTERVAL`] (80 ms, 12.5 Hz). Back-to-back unprompted
//! background/poll commits (`CommitWhy::POLL | CommitWhy::RETAINED` without `CommitWhy::INPUT`
//! or layout reset) are paced to the same 80 ms window even without `GROWTH | REVEAL` motion:
//! the first commit syncs immediately and enters [`State::CommitCooldown`] (`deadline() == None`),
//! unchanged follow-up turns stay in [`State::CommitCooldown`] without arming a wake timer,
//! consecutive non-urgent commits inside 80 ms coalesce into [`State::HoldingCommit`] with a
//! guaranteed wake deadline, and urgent changes (activation, held announcement, input commit,
//! live-text update, focus/proxy-focus move, modal/`a11y_modal` toggle, live-region update,
//! caret-browse selection, `Tx::announce`) always flush immediately (0 ms).
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

/// Minimum spacing between non-urgent desktop AccessKit syncs during active scroll, drag,
/// streaming, or back-to-back background poll commits (12.5 Hz).
pub(crate) const SYNC_INTERVAL: Duration = Duration::from_millis(80);

/// Upper bound for adaptive non-urgent cooldown spacing when platform accessibility dispatch is
/// slow (`SYNC_INTERVAL.max(last_sync_dur * 2)`).
pub(crate) const MAX_ADAPTIVE_INTERVAL: Duration = Duration::from_millis(250);

/// Effective non-urgent pacing interval adapted from the previous platform dispatch duration so a
/// slow synchronous UIA/AX call can never immediately expire its own cooldown.
#[inline]
pub(crate) fn adaptive_interval(last_sync_dur: Duration) -> Duration {
    SYNC_INTERVAL
        .max(last_sync_dur.saturating_mul(2))
        .min(MAX_ADAPTIVE_INTERVAL)
}

/// Mode of the desktop AccessKit motion and commit pacer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// At rest: every turn's changes sync immediately.
    #[default]
    Rest,
    /// Synced while scroll, drag, or `GROWTH | REVEAL` streaming was active at `last_sync`;
    /// no update is currently held.
    Cooldown { last_sync: Instant },
    /// A non-urgent turn arrived inside the motion/streaming cooldown window; sync waits until
    /// `due`, an urgent change, or motion/streaming settling.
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
    /// Wake deadline for a held update, so the event loop flushes even when frames stop arriving.
    #[inline]
    pub(crate) fn deadline(&self) -> Option<Instant> {
        match *self {
            Self::Holding { due } | Self::HoldingCommit { due } => Some(due),
            Self::Rest | Self::Cooldown { .. } | Self::CommitCooldown { .. } => None,
        }
    }

    /// Resets the pacer back to [`State::Rest`] without emitting effects.
    #[inline]
    pub(crate) fn reset(&mut self) {
        for Effect::SyncNow in step(self, Event::Reset) {}
    }

    /// Updates `last_sync` after platform `dispatch()` completes so slow synchronous UIA/AX calls
    /// start their cooldown window *after* returning rather than before starting.
    #[inline]
    pub(crate) fn record_sync_finished(&mut self, finished_at: Instant) {
        match self {
            Self::Cooldown { last_sync } | Self::CommitCooldown { last_sync } => {
                *last_sync = finished_at;
            }
            Self::Rest | Self::Holding { .. } | Self::HoldingCommit { .. } => {}
        }
    }
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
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
pub(crate) enum Effect {
    /// Pull pending tree changes from `RuntimeCore` and send them to the platform adapter.
    SyncNow,
}

/// Pure transition for [`State`] using [`SYNC_INTERVAL`].
#[inline]
pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    step_with_interval(state, event, SYNC_INTERVAL)
}

/// Pure transition for [`State`] using a caller-supplied pacing `interval` (typically
/// [`adaptive_interval`]).
pub(crate) fn step_with_interval(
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
            State::Rest | State::Cooldown { .. } | State::Holding { .. } => {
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
            now, urgent: true, ..
        } => {
            *state = State::Cooldown { last_sync: now };
            Effects::one(Effect::SyncNow)
        }
        Event::Turn {
            now, urgent: false, ..
        } => match *state {
            State::Rest => {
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
            State::Rest => {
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

#[cfg(test)]
#[path = "throttle_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "throttle_pacing_tests.rs"]
mod pacing_tests;

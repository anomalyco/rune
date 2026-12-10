//! Motion-pacing state machine for desktop AccessKit tree updates.
//!
//! At rest every host turn syncs tree changes immediately. While a scroll viewport moves, a
//! pointer/payload drag is active, or unprompted streaming text growth/reveal runs, non-urgent
//! updates (scroll offsets, sticky bounds, live-only drag motion, streaming token commits) are
//! paced to at most once per [`SYNC_INTERVAL`] (80 ms, 12.5 Hz). Urgent changes (activation, held
//! announcement, input/non-streaming commit, live-text update, focus move, modal toggle,
//! caret-browse selection, `Tx::announce`) and settling (`motion == false && streaming == false`)
//! always flush immediately so assistive clients never miss an event or remain stale.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

/// Minimum spacing between non-urgent desktop AccessKit syncs during active scroll or drag (12.5 Hz).
pub(crate) const SYNC_INTERVAL: Duration = Duration::from_millis(80);

/// Mode of the desktop AccessKit motion pacer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// At rest: every turn's changes sync immediately.
    #[default]
    Rest,
    /// Synced while scroll or drag was active at `last_sync`; no update is currently held.
    Cooldown { last_sync: Instant },
    /// A non-urgent turn arrived inside the cooldown window; sync waits until `due`,
    /// an urgent change, or motion settling.
    Holding { due: Instant },
}

impl State {
    /// Wake deadline for a held update, so the event loop flushes even when frames stop arriving.
    #[inline]
    pub(crate) fn deadline(&self) -> Option<Instant> {
        match *self {
            Self::Holding { due } => Some(due),
            Self::Rest | Self::Cooldown { .. } => None,
        }
    }

    /// Resets the pacer back to [`State::Rest`] without emitting effects.
    #[inline]
    pub(crate) fn reset(&mut self) {
        for Effect::SyncNow in step(self, Event::Reset) {}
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
        /// move, modal toggle, caret-browse selection change, or `Tx::announce` requires an
        /// immediate flush even during motion or streaming.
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

/// Pure transition for [`State`].
pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::Reset => {
            *state = State::Rest;
            Effects::none()
        }
        Event::Turn { motion: false, streaming: false, .. } => {
            *state = State::Rest;
            Effects::one(Effect::SyncNow)
        }
        Event::Turn { now, urgent: true, .. } => {
            *state = State::Cooldown { last_sync: now };
            Effects::one(Effect::SyncNow)
        }
        Event::Turn { now, urgent: false, .. } => match *state {
            State::Rest => {
                *state = State::Cooldown { last_sync: now };
                Effects::one(Effect::SyncNow)
            }
            State::Cooldown { last_sync } => {
                let due = last_sync + SYNC_INTERVAL;
                if now >= due {
                    *state = State::Cooldown { last_sync: now };
                    Effects::one(Effect::SyncNow)
                } else {
                    *state = State::Holding { due };
                    Effects::none()
                }
            }
            State::Holding { due } => {
                if now >= due {
                    *state = State::Cooldown { last_sync: now };
                    Effects::one(Effect::SyncNow)
                } else {
                    Effects::none()
                }
            }
        },
    }
}

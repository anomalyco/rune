//! Explicit multi-island idle warmup scheduler for `platform/web` (tested natively off `wasm32`).
//!
//! Tracks live presented web `platform::web::input::Bridge` waiters by `(WaiterId,
//! Arc<SharedCore>)`. The first presented non-quitting bridge schedules Stage 1; subsequent islands
//! join as waiters without resetting the schedule; dropping one island while another live island
//! remains keeps warmup running; dropping or quitting the last live waiter resets to `Cold`,
//! cancels any pending idle callback, and drops the scratch runtime so `0 B` stays retained.

use std::sync::{Arc, atomic::Ordering};

use crate::app::SharedCore;
use crate::machine::{Attempt, Effects, Seq};
use crate::runtime::WarmupStage;

/// Timeout passed to `requestIdleCallback(due, { timeout })` (ms).
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) const IDLE_TIMEOUT_MS: u32 = 200;

/// Fallback `setTimeout(due, delay)` delay when `requestIdleCallback` is unavailable (Safari, ms).
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) const FALLBACK_DELAY_MS: u32 = 50;

/// Stable identity for one presented web input bridge registered with [`InputWarmup`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WaiterId(pub(crate) u64);

/// Explicit lifecycle state of the one-shot browser input warmup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// Not yet scheduled, or reset after all waiters left/quit or shutdown ran.
    #[default]
    Cold,
    /// Waiting on idle callback `attempt` to execute `stage`.
    Scheduled { attempt: Attempt, stage: WarmupStage },
    /// All three warmup stages completed for this Wasm module instance.
    Warmed,
}

/// Inputs driving [`InputWarmup::step`].
pub(crate) enum Event {
    /// A web bridge presented Frame 1 (`self.drawn && !self.r.presented`) and registers itself as
    /// a live waiter.
    Presented { waiter: WaiterId, shared: Arc<SharedCore> },
    /// A registered web bridge dropped.
    Unregister { waiter: WaiterId },
    /// The scheduled idle callback for `attempt` fired.
    IdleDue { attempt: Attempt },
    /// Fatal panic or explicit `rune::web::shutdown()`.
    Shutdown,
}

/// Side effects requested by [`InputWarmup::step`], executed in order by `platform/web/input/warmup.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Arm a one-shot idle callback for `attempt`.
    ScheduleIdle { attempt: Attempt },
    /// Cancel any currently armed idle callback.
    CancelIdle,
    /// Run `stage` on the isolated scratch runtime.
    RunStage(WarmupStage),
    /// Drop the scratch runtime immediately so `0 B` stays retained.
    DropScratch,
    /// Emit `crate::marks::mark("web.input.warmed")` after the final stage finishes.
    MarkWarmed,
}

/// Multi-island idle input warmup scheduler.
#[derive(Default)]
pub(crate) struct InputWarmup {
    seq: Seq,
    state: State,
    waiters: Vec<(WaiterId, Arc<SharedCore>)>,
    next_waiter: u64,
}

impl InputWarmup {
    /// Allocates a fresh non-zero [`WaiterId`] for a presenting bridge.
    pub(crate) fn alloc_waiter(&mut self) -> WaiterId {
        self.next_waiter = self.next_waiter.wrapping_add(1).max(1);
        WaiterId(self.next_waiter)
    }

    /// Current warmup state.
    #[inline]
    pub(crate) fn state(&self) -> State {
        self.state
    }

    #[cfg(test)]
    pub(crate) fn waiter_count(&self) -> usize {
        self.waiters.len()
    }

    fn prune_quitting(&mut self) {
        self.waiters.retain(|(_, shared)| !shared.quitting.load(Ordering::Acquire));
    }

    fn reset_if_scheduled(&mut self) -> Effects<Effect> {
        if matches!(self.state, State::Scheduled { .. }) {
            let _ = self.seq.next();
            self.state = State::Cold;
            Effects::two(Effect::CancelIdle, Effect::DropScratch)
        } else {
            self.state = State::Cold;
            Effects::none()
        }
    }

    /// Advances the scheduler on `event` and returns the ordered effects to carry out.
    pub(crate) fn step(&mut self, event: Event) -> Effects<Effect> {
        match event {
            Event::Presented { waiter, shared } => {
                if matches!(self.state, State::Warmed) {
                    return Effects::none();
                }
                self.prune_quitting();
                if !shared.quitting.load(Ordering::Acquire) {
                    if let Some(entry) = self.waiters.iter_mut().find(|(id, _)| *id == waiter) {
                        entry.1 = shared;
                    } else {
                        self.waiters.push((waiter, shared));
                    }
                }
                if self.waiters.is_empty() {
                    return match self.state {
                        State::Scheduled { .. } => self.reset_if_scheduled(),
                        State::Cold | State::Warmed => Effects::none(),
                    };
                }
                match self.state {
                    State::Cold => {
                        let attempt = self.seq.next();
                        self.state = State::Scheduled { attempt, stage: WarmupStage::FIRST };
                        Effects::one(Effect::ScheduleIdle { attempt })
                    }
                    State::Scheduled { .. } | State::Warmed => Effects::none(),
                }
            }
            Event::Unregister { waiter } => {
                self.waiters.retain(|(id, _)| *id != waiter);
                self.prune_quitting();
                if self.waiters.is_empty() && matches!(self.state, State::Scheduled { .. }) {
                    self.reset_if_scheduled()
                } else {
                    Effects::none()
                }
            }
            Event::IdleDue { attempt } => {
                let State::Scheduled { attempt: expected, stage } = self.state else {
                    return Effects::none();
                };
                if expected != attempt {
                    return Effects::none();
                }
                self.prune_quitting();
                if self.waiters.is_empty() {
                    return self.reset_if_scheduled();
                }
                let mut effects = Effects::one(Effect::RunStage(stage));
                if let Some(next_stage) = stage.next() {
                    let next_attempt = self.seq.next();
                    self.state = State::Scheduled { attempt: next_attempt, stage: next_stage };
                    effects.push(Effect::ScheduleIdle { attempt: next_attempt });
                } else {
                    self.state = State::Warmed;
                    self.waiters = Vec::new();
                    effects.push(Effect::DropScratch);
                    effects.push(Effect::MarkWarmed);
                }
                effects
            }
            Event::Shutdown => {
                self.waiters = Vec::new();
                self.reset_if_scheduled()
            }
        }
    }
}

#[cfg(test)]
#[path = "input_warmup_tests.rs"]
mod tests;

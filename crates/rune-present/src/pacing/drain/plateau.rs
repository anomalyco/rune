//! Plateau confirmation, skip-probe hold window, and exponential-backoff tracking for
//! [`PresentDrain`].

use std::time::Duration;

use super::{DrainPhase, MAX_STATIC_FLOOR_PERIODS, PresentDrain};

/// Consecutive fast on-time frames required after a skip probe drops lag into the floor band
/// before counting it as improved, clearing `failed_plateau`, and resetting backoff.
pub const PROBE_HOLD_FRAMES: u16 = 30;

/// Consecutive fast on-time frames required outside a skip-probe hold before clearing an
/// established `failed_plateau` or active rebound backoff.
pub const PLATEAU_CLEAR_CONFIRM_FRAMES: u16 = 30;

/// Consecutive skip-probe rebounds (within [`PROBE_HOLD_FRAMES`]) required to confirm a new
/// `failed_plateau` or latch `floor` when no direct unchanged probe has occurred yet.
pub const PLATEAU_REBOUND_CONFIRM: u8 = 2;

/// Initial frame cooldown before retrying a probe skip when a lower lag was previously observed
/// on this display but the previous probe skip did not reduce lag.
pub const INITIAL_COOLDOWN: u16 = 4;

/// Maximum exponential-backoff cooldown between unsuccessful probe skips.
pub const MAX_COOLDOWN: u16 = 480;

#[inline]
const fn next_backoff_cooldown(current: u16) -> u16 {
    if current < 32 {
        current.saturating_mul(2)
    } else if current < 60 {
        60
    } else {
        let doubled = current.saturating_mul(2);
        if doubled > MAX_COOLDOWN {
            MAX_COOLDOWN
        } else {
            doubled
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ProbeHold {
    lag_before: Duration,
    remaining: u16,
}

/// Zero-allocation tracker for skip-probe holds, rebound confirmation streaks, sustained on-time
/// clearing hysteresis, and the currently latched non-drainable `failed_plateau`.
#[derive(Clone, Copy, Debug)]
pub(super) struct PlateauTracker {
    awaiting_skip_probe: bool,
    pending_hold: Option<ProbeHold>,
    rebound_streak: u8,
    clear_streak: u16,
    failed_plateau: Option<Duration>,
}

impl PlateauTracker {
    pub(super) const fn new() -> Self {
        Self {
            awaiting_skip_probe: false,
            pending_hold: None,
            rebound_streak: 0,
            clear_streak: 0,
            failed_plateau: None,
        }
    }

    pub(super) const fn failed_plateau(&self) -> Option<Duration> {
        self.failed_plateau
    }

    const fn has_active_backoff(&self) -> bool {
        self.failed_plateau.is_some() || self.rebound_streak > 0
    }

    pub(super) fn above_plateau(&self, lag: Duration, threshold: Duration) -> bool {
        self.failed_plateau
            .is_some_and(|p| lag > p.saturating_add(threshold))
    }

    pub(super) fn should_defer(&self, lag_before: Duration, threshold: Duration) -> bool {
        self.failed_plateau.is_some() && !self.above_plateau(lag_before, threshold)
    }

    pub(super) fn arm_probe(&mut self, from_skip: bool) {
        self.awaiting_skip_probe = from_skip;
    }

    pub(super) fn clear_awaiting_skip(&mut self) {
        self.awaiting_skip_probe = false;
    }

    pub(super) fn reset_hold_remaining(&mut self) {
        if let Some(hold) = &mut self.pending_hold {
            hold.remaining = PROBE_HOLD_FRAMES;
        }
    }

    pub(super) fn reset_clear_streak(&mut self) {
        self.clear_streak = 0;
    }

    fn set_plateau(&mut self, plateau: Option<Duration>) {
        self.failed_plateau = plateau;
        self.rebound_streak = 0;
        self.clear_streak = 0;
    }

    fn note_on_time_clear(&mut self) -> bool {
        self.clear_streak = self.clear_streak.saturating_add(1);
        if self.clear_streak >= PLATEAU_CLEAR_CONFIRM_FRAMES {
            self.set_plateau(None);
            true
        } else {
            false
        }
    }

    pub(super) fn cancel_hold_inconclusive(&mut self) -> bool {
        self.clear_streak = 0;
        let had = self.pending_hold.take().is_some();
        if had {
            self.rebound_streak = 0;
        }
        had
    }

    pub(super) fn reset_after_gap(&mut self) -> bool {
        self.clear_streak = 0;
        self.rebound_streak = 0;
        self.pending_hold.take().is_some()
    }

    pub(super) fn reset_queue(&mut self) {
        self.awaiting_skip_probe = false;
        self.pending_hold = None;
        self.rebound_streak = 0;
        self.clear_streak = 0;
    }

    pub(super) fn reset_for_display(&mut self) {
        *self = Self::new();
    }
}

impl PresentDrain {
    fn record_partial_improvement(&mut self, lag: Duration, next_cd: u16, threshold: Duration) {
        self.drain_probes_improved = self.drain_probes_improved.saturating_add(1);
        let below = self.plateau.should_defer(lag, threshold);
        self.phase = if below {
            DrainPhase::monitoring(next_cd, next_cd)
        } else {
            let chained = if self.plateau.has_active_backoff() {
                next_cd
            } else {
                INITIAL_COOLDOWN
            };
            DrainPhase::PendingSkip {
                lag_before: lag,
                next_cooldown: chained,
            }
        };
    }

    fn record_unchanged_probe(
        &mut self,
        lag: Duration,
        lag_before: Duration,
        next_cd: u16,
        hw_period: Duration,
        improve: Duration,
    ) {
        self.drain_probes_unchanged = self.drain_probes_unchanged.saturating_add(1);
        let seen_lower = self
            .min_seen_lag
            .is_some_and(|m| m.saturating_add(improve) <= lag);
        if !seen_lower && lag <= hw_period.saturating_mul(MAX_STATIC_FLOOR_PERIODS) {
            self.floor = lag;
            self.reset_steady_lag_window();
            self.plateau.set_plateau(None);
            self.drain_floor_latches = self.drain_floor_latches.saturating_add(1);
            self.phase = DrainPhase::default();
        } else {
            self.plateau.set_plateau(Some(lag.min(lag_before)));
            self.phase = DrainPhase::monitoring(next_cd, next_backoff_cooldown(next_cd));
        }
    }

    pub(super) fn on_on_time_non_probe(&mut self, seq: u64) {
        self.deferred_spike = false;
        if let Some(mut hold) = self.plateau.pending_hold {
            if hold.remaining <= 1 {
                self.plateau.pending_hold = None;
                self.plateau.set_plateau(None);
                self.drain_probes_improved = self.drain_probes_improved.saturating_add(1);
                self.phase = DrainPhase::default();
            } else {
                hold.remaining -= 1;
                self.plateau.pending_hold = Some(hold);
                self.phase = DrainPhase::monitoring(0, self.phase.next_cooldown());
            }
            return;
        }
        if !self.plateau.has_active_backoff()
            || (seq > self.confirm_after_seq && self.plateau.note_on_time_clear())
        {
            self.phase = DrainPhase::default();
            return;
        }
        match self.phase {
            DrainPhase::Monitoring {
                cooldown_left,
                next_cooldown,
                ..
            } => {
                self.phase = DrainPhase::monitoring(cooldown_left, next_cooldown);
            }
            DrainPhase::PendingSkip { next_cooldown, .. } => {
                self.phase = DrainPhase::monitoring(next_cooldown, next_cooldown);
            }
            DrainPhase::Deferred { .. } | DrainPhase::AwaitingProbe { .. } => {}
        }
    }

    pub(super) fn on_confirmed_late(
        &mut self,
        lag: Duration,
        next_cd: u16,
        hw_period: Duration,
        threshold: Duration,
        improve: Duration,
    ) {
        let Some(hold) = self.plateau.pending_hold.take() else {
            self.phase = DrainPhase::PendingSkip {
                lag_before: lag,
                next_cooldown: next_cd,
            };
            return;
        };
        self.plateau.clear_streak = 0;
        if lag.saturating_add(improve) <= hold.lag_before {
            self.record_partial_improvement(lag, next_cd, threshold);
        } else if self.plateau.failed_plateau.is_some()
            || self.plateau.rebound_streak.saturating_add(1) >= PLATEAU_REBOUND_CONFIRM
        {
            let rebound = lag.min(hold.lag_before);
            self.record_unchanged_probe(rebound, hold.lag_before, next_cd, hw_period, improve);
        } else {
            self.plateau.rebound_streak = self.plateau.rebound_streak.saturating_add(1);
            self.drain_probes_unchanged = self.drain_probes_unchanged.saturating_add(1);
            self.phase = DrainPhase::monitoring(next_cd, next_backoff_cooldown(next_cd));
        }
    }

    pub(super) fn on_probe_presented(
        &mut self,
        lag: Duration,
        lag_before: Duration,
        next_cd: u16,
        hw_period: Duration,
        threshold: Duration,
        improve: Duration,
        is_late: bool,
    ) {
        let from_skip = self.plateau.awaiting_skip_probe;
        self.plateau.awaiting_skip_probe = false;
        self.last_pre_skip_lag = Some(lag_before);
        self.last_post_skip_lag = Some(lag);
        if !is_late {
            if from_skip {
                self.plateau.pending_hold = Some(ProbeHold {
                    lag_before,
                    remaining: PROBE_HOLD_FRAMES - 1,
                });
                self.plateau.clear_streak = 0;
                self.phase = DrainPhase::monitoring(0, next_cd);
            } else {
                self.drain_probes_improved = self.drain_probes_improved.saturating_add(1);
                let cleared =
                    !self.plateau.has_active_backoff() || self.plateau.note_on_time_clear();
                self.phase = if cleared {
                    DrainPhase::default()
                } else {
                    DrainPhase::monitoring(next_cd, next_cd)
                };
            }
            return;
        }
        self.plateau.clear_streak = 0;
        if lag.saturating_add(improve) <= lag_before {
            self.record_partial_improvement(lag, next_cd, threshold);
        } else {
            self.record_unchanged_probe(lag, lag_before, next_cd, hw_period, improve);
        }
    }
}

//! Pure, clock-injected presentation-queue drain tracker for macOS `DisplayLink`.
//!
//! A display-synced `CAMetalLayer` (`displaySyncEnabled = YES`, async presentation) displays
//! submitted drawables in FIFO order, one per hardware refresh, with queue capacity
//! `desired_maximum_frame_latency` (`1` or `2` drawables behind the currently scanning-out frame).
//! After a single slow frame (CPU or GPU), one or two drawables can sit queued behind the display;
//! while the window continues submitting one drawable per refresh, `depth` stays constant forever
//! (`depth + 1 - 1 = depth`), leaving every frame 1–2 refreshes behind `FrameEncoded::presents_at`.
//!
//! [`PresentDrain`] closes the loop using actual Metal presentation timestamps
//! (`MTLDrawable::presentedTime` vs `presents_at`):
//! - Ignores frames whose own post-acquire CPU work overran `hw_period` (`cpu_work >= hw_period`),
//!   so a single self-healing slow frame never triggers an extra skipped refresh, while subsequent
//!   fast frames (even if `nextDrawable()` blocked waiting for the full pool) still count.
//! - After [`LATE_CONFIRM_FRAMES`] consecutive fast frames land at least `3/4 * hw_period` past
//!   `floor + target`, arms a single tick skip (`TickDecision::Skip`) so the FIFO drains by one
//!   drawable without consecutive double-skips.
//! - Credits natural idle/sparse gaps (`target - last_target >= 7/4 * hw_period`, `rested`, or
//!   `Opportunity::Now`) as draining a slot, keeping sparse pacing (such as 50 fps `NativeSurface`
//!   at 60 Hz, `ambient_fps`, and Low Power Mode) free of extra dropped frames.
//! - Never suppresses one-shot urgent frame admission (`UrgentNow`); leaves the pending skip armed
//!   for the next normal tick.
//! - Ignores completions from frames submitted before the skip (`seq <= after_seq`) so stale
//!   in-flight drawables cannot cause overshoot.
//! - When the first post-skip fast frame drops lag by at least `hw_period / 2`, immediately chains
//!   another single skip if still late (draining `frame_latency(2)` from 2 -> 1 -> 0 smoothly).
//! - If a skip fails to reduce lag and no lower lag has ever been seen on the current display,
//!   latches `floor` (up to [`MAX_STATIC_FLOOR_PERIODS`] refreshes) so displays with a constant
//!   `output.hostTime` / `presentedTime` offset probe at most once. If a lower lag *was* seen
//!   previously (e.g. a transient GPU blip during the probe or sustained overload), backs off
//!   exponentially (`4 -> 8 -> 16 -> 32 -> 60` frames) until lag improves or returns on time.
//! - When draining repeatedly relapses within [`STABLE_WINDOW`] ([`RELAPSE_LIMIT`] times) or
//!   still fails after reaching [`MAX_COOLDOWN`], holds one refresh deeper (`floor + hw_period`,
//!   still draining extra lag such as depth 2 -> 1) and re-probes `floor` rarely
//!   ([`INITIAL_HOLD`] ..= [`MAX_HOLD`]) until a full [`STABLE_WINDOW`] runs cleanly.

use std::time::Duration;

use rune_core::time::Instant;

/// Fixed ring capacity for recent `(drawable_seq, presentedTime)` completions shared with
/// `frame::present_time::metal_log::Log`.
#[cfg(not(target_arch = "wasm32"))]
pub const PACING_RING_CAP: usize = 8;

/// Zero-allocation ring of recent `(drawable_seq, presentedTime)` completions for closed-loop
/// macOS display-link queue draining. Never wakes the main run loop.
#[cfg(not(target_arch = "wasm32"))]
pub struct PacingRing {
    entries: [(u64, f64); PACING_RING_CAP],
    head: usize,
    len: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for PacingRing {
    fn default() -> Self {
        Self {
            entries: [(0, 0.0); PACING_RING_CAP],
            head: 0,
            len: 0,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl PacingRing {
    pub fn push(&mut self, seq: u64, at: f64) {
        if self.len == PACING_RING_CAP {
            self.entries[self.head] = (seq, at);
            self.head = (self.head + 1) % PACING_RING_CAP;
        } else {
            self.entries[(self.head + self.len) % PACING_RING_CAP] = (seq, at);
            self.len += 1;
        }
    }

    pub fn drain_into(&mut self, out: &mut [(u64, f64); PACING_RING_CAP]) -> usize {
        let count = self.len;
        for (i, slot) in out.iter_mut().take(count).enumerate() {
            *slot = self.entries[(self.head + i) % PACING_RING_CAP];
        }
        self.head = 0;
        self.len = 0;
        count
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }
}

/// Fixed ring capacity for in-flight `(drawable_seq, target, overran_cpu)` entries.
/// `CAMetalLayer` holds at most 3 drawables (`frame_latency(2)`), so 8 covers overlapping frames
/// and delayed completion callbacks without heap allocation.
const IN_FLIGHT_CAP: usize = 8;

/// Consecutive fast late frames required before arming a drain skip from `Monitoring`.
pub const LATE_CONFIRM_FRAMES: u8 = 2;

/// Initial frame cooldown before retrying a probe skip when a lower lag was previously observed on
/// this display but the previous probe skip did not reduce lag.
pub const INITIAL_COOLDOWN: u8 = 4;

/// Maximum exponential-backoff cooldown between unsuccessful probe skips.
pub const MAX_COOLDOWN: u8 = 60;

/// Maximum static clock offset (in multiples of `hw_period`) latched as `floor` when no lower lag
/// has ever been observed on the current display.
const MAX_STATIC_FLOOR_PERIODS: u32 = 4;

/// How long the lower queue depth (`floor`) must stay free of confirmed lag after a successful
/// drain (or while holding) before [`PresentDrain`] returns to `Stability::Nominal`.
pub const STABLE_WINDOW: Duration = Duration::from_secs(3);

/// Confirmed relapses into sustained lag within [`STABLE_WINDOW`] of a drain before holding one
/// refresh deeper (`floor + hw_period`) instead of skipping again.
pub const RELAPSE_LIMIT: u8 = 2;

/// Initial hold duration before re-probing whether the lower queue depth stays stable again.
pub const INITIAL_HOLD: Duration = Duration::from_secs(15);

/// Maximum exponential-backoff hold duration between stability re-probes.
pub const MAX_HOLD: Duration = Duration::from_secs(240);

/// Stability guard around [`DrainPhase`] so tight-lead displays that repeatedly slip back into a
/// 1-refresh deeper queue hold that depth and re-probe rarely instead of oscillating forever.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stability {
    /// Drain normally all the way down to `floor`.
    #[default]
    Nominal,
    /// Drained cleanly to `floor` at `recovered_at`; if `RELAPSE_LIMIT` relapses occur before
    /// `STABLE_WINDOW` elapses cleanly, transition to `Holding`.
    Watching {
        relapses: u8,
        recovered_at: Instant,
        hold: Duration,
    },
    /// Hold at `held_lag` (at most `floor + hw_period`). Extra lag above `held_lag` (e.g.
    /// depth 2 -> 1) still drains immediately; `floor` is re-probed once `shown >= probe_at`.
    Holding {
        held_lag: Duration,
        probe_at: Instant,
        hold: Duration,
        clean_since: Option<Instant>,
    },
    /// Hold timer expired; actively draining down to `floor` once to test stability.
    Probing { hold: Duration },
}

#[inline]
fn late_threshold(hw_period: Duration) -> Duration {
    hw_period * 3 / 4
}

#[inline]
fn improve_margin(hw_period: Duration) -> Duration {
    hw_period / 2
}

#[inline]
fn natural_gap_threshold(hw_period: Duration) -> Duration {
    hw_period * 7 / 4
}

/// Whether `DisplayLinkCore::claim` should draw on a permitted hardware tick or skip it once to
/// drain a queued drawable from `CAMetalLayer`'s FIFO.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickDecision {
    Draw,
    Skip,
}

/// Phase of [`PresentDrain`]'s closed-loop lag controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainPhase {
    /// Observing completed frames for sustained lag behind `presents_at`.
    Monitoring {
        consecutive_late: u8,
        cooldown_left: u8,
        next_cooldown: u8,
    },
    /// Sustained lag confirmed; skip the next consecutive normal hardware tick.
    PendingSkip {
        lag_before: Duration,
        next_cooldown: u8,
    },
    /// One refresh has been skipped (or credited from a natural gap) after `after_seq`; ignore
    /// pre-skip completions (`seq <= after_seq`) and inspect the first post-skip fast frame.
    AwaitingProbe {
        after_seq: u64,
        lag_before: Duration,
        next_cooldown: u8,
    },
}

impl Default for DrainPhase {
    fn default() -> Self {
        Self::Monitoring {
            consecutive_late: 0,
            cooldown_left: 0,
            next_cooldown: INITIAL_COOLDOWN,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct InFlightEntry {
    seq: u64,
    target: Instant,
    overran_cpu: bool,
}

/// Closed-loop presentation-queue drain state machine embedded in `DisplayLinkCore`.
#[derive(Clone, Debug)]
pub struct PresentDrain {
    in_flight: [Option<InFlightEntry>; IN_FLIGHT_CAP],
    head: usize,
    len: usize,
    last_submitted_seq: u64,
    phase: DrainPhase,
    min_seen_lag: Option<Duration>,
    floor: Duration,
    stability: Stability,
}

impl Default for PresentDrain {
    fn default() -> Self {
        Self::new()
    }
}

impl PresentDrain {
    pub const fn new() -> Self {
        Self {
            in_flight: [None; IN_FLIGHT_CAP],
            head: 0,
            len: 0,
            last_submitted_seq: 0,
            phase: DrainPhase::Monitoring {
                consecutive_late: 0,
                cooldown_left: 0,
                next_cooldown: INITIAL_COOLDOWN,
            },
            min_seen_lag: None,
            floor: Duration::ZERO,
            stability: Stability::Nominal,
        }
    }

    #[doc(hidden)]
    pub const fn phase(&self) -> DrainPhase {
        self.phase
    }

    pub(crate) fn restore_phase(&mut self, phase: DrainPhase) {
        self.phase = phase;
    }

    #[doc(hidden)]
    pub const fn floor(&self) -> Duration {
        self.floor
    }

    #[doc(hidden)]
    pub const fn min_seen_lag(&self) -> Option<Duration> {
        self.min_seen_lag
    }

    #[doc(hidden)]
    pub const fn is_holding(&self) -> bool {
        matches!(self.stability, Stability::Holding { .. })
    }

    /// Clears in-flight correlations and active drain state while preserving the learned display
    /// `floor` / `min_seen_lag` (used on `DisplayLink::stop` and surface replacement).
    pub fn reset_queue(&mut self) {
        self.in_flight = [None; IN_FLIGHT_CAP];
        self.head = 0;
        self.len = 0;
        self.phase = DrainPhase::default();
    }

    /// Resets everything including display-specific `floor` / `min_seen_lag` (used when moving to
    /// a different display or when the hardware refresh period changes significantly).
    pub fn reset_for_display(&mut self) {
        self.reset_queue();
        self.min_seen_lag = None;
        self.floor = Duration::ZERO;
        self.stability = Stability::Nominal;
    }

    /// Cancels an armed skip without discarding learned display baselines (used when presenting
    /// synchronously with `presentsWithTransaction = YES` or during live resize).
    pub fn cancel_pending_skip(&mut self) {
        if let DrainPhase::PendingSkip { next_cooldown, .. } = self.phase {
            self.phase = DrainPhase::Monitoring {
                consecutive_late: 0,
                cooldown_left: 0,
                next_cooldown,
            };
        }
    }

    /// Records a submitted async display-synced frame (`Opportunity::Tick(target)`).
    /// `cpu_work` must be post-acquire CPU work (excluding `nextDrawable()` blocking waits).
    pub fn record_submitted(
        &mut self,
        drawable_seq: u64,
        target: Instant,
        cpu_work: Duration,
        hw_period: Duration,
    ) {
        if drawable_seq == 0 || hw_period.is_zero() {
            return;
        }
        let entry = InFlightEntry {
            seq: drawable_seq,
            target,
            overran_cpu: cpu_work >= hw_period,
        };
        if self.len == IN_FLIGHT_CAP {
            self.in_flight[self.head] = Some(entry);
            self.head = (self.head + 1) % IN_FLIGHT_CAP;
        } else {
            let tail = (self.head + self.len) % IN_FLIGHT_CAP;
            self.in_flight[tail] = Some(entry);
            self.len += 1;
        }
        self.last_submitted_seq = self.last_submitted_seq.max(drawable_seq);
    }

    fn pop_matching(&mut self, seq: u64) -> Option<InFlightEntry> {
        while self.len > 0 {
            let entry = self.in_flight[self.head]?;
            if entry.seq > seq {
                return None;
            }
            self.in_flight[self.head] = None;
            self.head = (self.head + 1) % IN_FLIGHT_CAP;
            self.len -= 1;
            if entry.seq == seq {
                return Some(entry);
            }
        }
        None
    }

    /// Applies one completed Metal drawable (`Some(presented_at)` for displayed drawables, `None`
    /// for drawables discarded with `presentedTime == 0.0`).
    pub fn record_presented(
        &mut self,
        drawable_seq: u64,
        presented_at: Option<Instant>,
        hw_period: Duration,
    ) {
        if drawable_seq == 0 || hw_period.is_zero() {
            return;
        }
        let Some(entry) = self.pop_matching(drawable_seq) else {
            return;
        };
        let Some(shown) = presented_at else {
            // Metal discarded this presented drawable itself, already draining one FIFO slot.
            match self.phase {
                DrainPhase::Monitoring {
                    cooldown_left,
                    next_cooldown,
                    ..
                } => {
                    self.phase = DrainPhase::Monitoring {
                        consecutive_late: 0,
                        cooldown_left,
                        next_cooldown,
                    };
                }
                DrainPhase::PendingSkip { next_cooldown, .. } => {
                    self.phase = DrainPhase::Monitoring {
                        consecutive_late: 0,
                        cooldown_left: 0,
                        next_cooldown,
                    };
                }
                DrainPhase::AwaitingProbe {
                    after_seq,
                    next_cooldown,
                    ..
                } if entry.seq > after_seq => {
                    self.phase = DrainPhase::Monitoring {
                        consecutive_late: 0,
                        cooldown_left: 0,
                        next_cooldown,
                    };
                }
                DrainPhase::AwaitingProbe { .. } => {}
            }
            return;
        };

        let lag = shown.saturating_duration_since(entry.target);
        let threshold = late_threshold(hw_period);
        let improve = improve_margin(hw_period);

        if entry.overran_cpu {
            if let DrainPhase::AwaitingProbe {
                after_seq,
                next_cooldown,
                ..
            } = self.phase
                && entry.seq > after_seq
            {
                // The post-skip probe frame itself stalled on CPU: treat probe as inconclusive.
                self.phase = DrainPhase::Monitoring {
                    consecutive_late: 0,
                    cooldown_left: 0,
                    next_cooldown,
                };
            }
            return;
        }

        self.min_seen_lag = Some(self.min_seen_lag.map_or(lag, |m| m.min(lag)));
        if lag < self.floor {
            self.floor = lag;
            if let Stability::Holding { held_lag, .. } = &mut self.stability {
                *held_lag = (*held_lag).min(self.floor.saturating_add(hw_period));
            }
        }

        if let DrainPhase::AwaitingProbe { after_seq, .. } = self.phase
            && entry.seq <= after_seq
        {
            return;
        }

        let floor_late = lag.saturating_sub(self.floor) > threshold;
        self.advance_stability(shown, floor_late);

        let baseline = match self.stability {
            Stability::Holding { held_lag, .. } => held_lag.max(self.floor),
            Stability::Nominal | Stability::Watching { .. } | Stability::Probing { .. } => {
                self.floor
            }
        };
        let is_late = lag.saturating_sub(baseline) > threshold;

        match self.phase {
            DrainPhase::Monitoring {
                mut consecutive_late,
                mut cooldown_left,
                next_cooldown,
            } => {
                if !is_late {
                    self.phase = DrainPhase::default();
                    if let Stability::Probing { hold } = self.stability {
                        // A natural gap or `reset_queue` settled the display on `floor` before the
                        // probe skip fired; watch it cleanly before dropping back to `Nominal`.
                        self.stability = Stability::Watching {
                            relapses: RELAPSE_LIMIT.saturating_sub(1),
                            recovered_at: shown,
                            hold: next_hold(hold),
                        };
                    }
                    return;
                }
                if cooldown_left > 0 {
                    cooldown_left -= 1;
                    self.phase = DrainPhase::Monitoring {
                        consecutive_late: 0,
                        cooldown_left,
                        next_cooldown,
                    };
                    return;
                }
                consecutive_late = consecutive_late.saturating_add(1);
                if consecutive_late >= LATE_CONFIRM_FRAMES {
                    if !self.confirm_relapse_or_hold(lag, shown, hw_period, threshold) {
                        self.phase = DrainPhase::default();
                        return;
                    }
                    self.phase = DrainPhase::PendingSkip {
                        lag_before: lag,
                        next_cooldown,
                    };
                } else {
                    self.phase = DrainPhase::Monitoring {
                        consecutive_late,
                        cooldown_left: 0,
                        next_cooldown,
                    };
                }
            }
            DrainPhase::PendingSkip { .. } => {}
            DrainPhase::AwaitingProbe {
                lag_before,
                next_cooldown,
                ..
            } => {
                if !is_late {
                    self.note_probe_recovered(shown);
                    self.phase = DrainPhase::default();
                    return;
                }
                if lag.saturating_add(improve) <= lag_before {
                    // Skipping drained at least one refresh, and lag is still above threshold:
                    // chain the next single-refresh skip without waiting for another confirm pair.
                    self.phase = DrainPhase::PendingSkip {
                        lag_before: lag,
                        next_cooldown: INITIAL_COOLDOWN,
                    };
                    return;
                }
                let probe_lag = lag.min(lag_before);
                if let Stability::Probing { hold } = self.stability {
                    let doubled = next_hold(hold);
                    self.enter_hold(probe_lag, shown, hw_period, doubled);
                    self.phase = DrainPhase::default();
                    return;
                }
                let seen_lower = self
                    .min_seen_lag
                    .is_some_and(|m| m.saturating_add(improve) <= probe_lag);
                let max_floor = hw_period.saturating_mul(MAX_STATIC_FLOOR_PERIODS);
                if !seen_lower && probe_lag <= max_floor {
                    // No lower lag has ever been seen on this display and skipping failed to
                    // shrink it: latch the static clock/pipeline offset so we probe only once.
                    self.floor = probe_lag;
                    self.stability = Stability::Nominal;
                    self.phase = DrainPhase::default();
                } else {
                    let doubled = next_cooldown.saturating_mul(2).min(MAX_COOLDOWN);
                    if next_cooldown >= MAX_COOLDOWN
                        && !matches!(self.stability, Stability::Holding { .. })
                    {
                        self.enter_hold(probe_lag, shown, hw_period, INITIAL_HOLD);
                    }
                    self.phase = DrainPhase::Monitoring {
                        consecutive_late: 0,
                        cooldown_left: next_cooldown,
                        next_cooldown: doubled,
                    };
                }
            }
        }
    }

    fn advance_stability(&mut self, shown: Instant, floor_late: bool) {
        match self.stability {
            Stability::Nominal | Stability::Probing { .. } => {}
            Stability::Watching { recovered_at, .. } => {
                if !floor_late && shown.saturating_duration_since(recovered_at) >= STABLE_WINDOW {
                    self.stability = Stability::Nominal;
                }
            }
            Stability::Holding {
                probe_at,
                hold,
                ref mut clean_since,
                ..
            } => {
                if !floor_late {
                    let since = *clean_since.get_or_insert(shown);
                    if shown.saturating_duration_since(since) >= STABLE_WINDOW {
                        self.stability = Stability::Nominal;
                    }
                } else {
                    *clean_since = None;
                    if shown >= probe_at && matches!(self.phase, DrainPhase::Monitoring { .. }) {
                        self.stability = Stability::Probing { hold };
                    }
                }
            }
        }
    }

    /// Returns `true` if a drain skip should still be armed, or `false` if we entered `Holding`
    /// and the current lag is already within `held_lag + threshold`.
    fn confirm_relapse_or_hold(
        &mut self,
        lag: Duration,
        shown: Instant,
        hw_period: Duration,
        threshold: Duration,
    ) -> bool {
        let Stability::Watching {
            relapses,
            recovered_at,
            hold,
        } = self.stability
        else {
            return true;
        };
        if shown.saturating_duration_since(recovered_at) >= STABLE_WINDOW {
            self.stability = Stability::Nominal;
            return true;
        }
        let next = relapses.saturating_add(1);
        if next < RELAPSE_LIMIT {
            self.stability = Stability::Watching {
                relapses: next,
                recovered_at,
                hold,
            };
            return true;
        }
        let held_lag = self.enter_hold(lag, shown, hw_period, hold);
        lag.saturating_sub(held_lag) > threshold
    }

    fn note_probe_recovered(&mut self, shown: Instant) {
        self.stability = match self.stability {
            Stability::Nominal => Stability::Watching {
                relapses: 0,
                recovered_at: shown,
                hold: INITIAL_HOLD,
            },
            Stability::Watching { relapses, hold, .. } => Stability::Watching {
                relapses,
                recovered_at: shown,
                hold,
            },
            Stability::Probing { hold } => Stability::Watching {
                relapses: RELAPSE_LIMIT.saturating_sub(1),
                recovered_at: shown,
                hold: next_hold(hold),
            },
            Stability::Holding { .. } => self.stability,
        };
    }

    fn enter_hold(
        &mut self,
        lag: Duration,
        shown: Instant,
        hw_period: Duration,
        hold: Duration,
    ) -> Duration {
        let held_lag = lag
            .min(self.floor.saturating_add(hw_period))
            .max(self.floor);
        self.stability = Stability::Holding {
            held_lag,
            probe_at: shown + hold,
            hold,
            clean_since: None,
        };
        held_lag
    }

    /// Credits a rested gap (`Opportunity::Now`) as having already let the display drain at least
    /// one refresh.
    pub fn on_gap(&mut self) {
        match self.phase {
            DrainPhase::PendingSkip {
                lag_before,
                next_cooldown,
            } => {
                self.phase = DrainPhase::AwaitingProbe {
                    after_seq: self.last_submitted_seq,
                    lag_before,
                    next_cooldown,
                };
            }
            DrainPhase::Monitoring {
                cooldown_left,
                next_cooldown,
                ..
            } => {
                self.phase = DrainPhase::Monitoring {
                    consecutive_late: 0,
                    cooldown_left,
                    next_cooldown,
                };
            }
            DrainPhase::AwaitingProbe { .. } => {}
        }
    }

    /// Evaluates a permitted hardware tick opportunity (`Opportunity::Tick(target)`).
    pub fn on_tick_opportunity(
        &mut self,
        last_target: Option<Instant>,
        target: Instant,
        hw_period: Duration,
        was_rested: bool,
        urgent: bool,
    ) -> TickDecision {
        if hw_period.is_zero() {
            return TickDecision::Draw;
        }
        let natural_gap = was_rested
            || last_target.is_none_or(|prev| {
                target.saturating_duration_since(prev) >= natural_gap_threshold(hw_period)
            });
        match self.phase {
            DrainPhase::PendingSkip {
                lag_before,
                next_cooldown,
            } => {
                if natural_gap {
                    self.phase = DrainPhase::AwaitingProbe {
                        after_seq: self.last_submitted_seq,
                        lag_before,
                        next_cooldown,
                    };
                    TickDecision::Draw
                } else if urgent {
                    TickDecision::Draw
                } else {
                    self.phase = DrainPhase::AwaitingProbe {
                        after_seq: self.last_submitted_seq,
                        lag_before,
                        next_cooldown,
                    };
                    TickDecision::Skip
                }
            }
            DrainPhase::Monitoring {
                cooldown_left,
                next_cooldown,
                ..
            } => {
                if natural_gap {
                    self.phase = DrainPhase::Monitoring {
                        consecutive_late: 0,
                        cooldown_left,
                        next_cooldown,
                    };
                }
                TickDecision::Draw
            }
            DrainPhase::AwaitingProbe { .. } => TickDecision::Draw,
        }
    }
}

#[inline]
fn next_hold(hold: Duration) -> Duration {
    hold.saturating_mul(2).min(MAX_HOLD)
}

#[cfg(test)]
#[path = "drain_tests.rs"]
mod tests;

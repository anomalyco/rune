//! Pure, clock-injected Win11 compositor-clock presentation pacer (`CompositorPacer`) and
//! `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` preservation guard (`FlipSequentialGuard`).
//!
//! Kept `#![forbid(unsafe_code)]` and free of Win32 / DXGI handles so every state transition,
//! mixed-refresh throttling rule, quiet-tick rollback, and failure-streak degradation path runs
//! deterministically in headless unit tests on every host.

use std::time::Duration;

use rune_core::time::Instant;

use super::display_link::{UrgentAdmission, UrgentEvent, step_urgent};

/// Default monitor refresh rate assumed when the OS reports no valid display frequency.
pub const DEFAULT_FALLBACK_HZ: f64 = 60.0;

/// Default refresh period corresponding to [`DEFAULT_FALLBACK_HZ`] (~16.67 ms).
pub const DEFAULT_FALLBACK_PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 60);

/// Lower bound for a plausible display refresh rate in Hz.
pub const MIN_VALID_HZ: f64 = 15.0;

/// Upper bound for a plausible display refresh rate in Hz.
pub const MAX_VALID_HZ: f64 = 1_000.0;

/// Consecutive compositor-clock timeouts or wait errors before degrading to [`CompositorPacerState::Fallback`].
pub const MAX_CONSECUTIVE_FAILURES: u8 = 3;

/// Converts an optional display refresh rate in Hz to a validated frame period, falling back to
/// [`DEFAULT_FALLBACK_PERIOD`] when missing, non-finite, or outside `MIN_VALID_HZ..=MAX_VALID_HZ`.
pub fn period_from_hz(hz: Option<f64>) -> Duration {
    match hz {
        Some(rate) if rate.is_finite() && (MIN_VALID_HZ..=MAX_VALID_HZ).contains(&rate) => {
            Duration::from_secs_f64(1.0 / rate)
        }
        _ => DEFAULT_FALLBACK_PERIOD,
    }
}

/// Early-wake jitter tolerance (`10%` of `period`) used with phase-locked `next_due` pacing so
/// native refresh ticks with normal OS scheduling jitter are never dropped while higher-Hz mixed
/// DWM clocks (120/144/165/240 Hz on a 60 Hz monitor) never overshoot the monitor's refresh rate.
pub fn tick_jitter_margin(period: Duration) -> Duration {
    period / 10
}

/// Minimum inter-claim spacing (`90%` of `period`, clamped to at least 1 ms) when no phase-locked
/// deadline is active yet.
pub fn min_tick_gap(period: Duration) -> Duration {
    period
        .saturating_sub(tick_jitter_margin(period))
        .max(Duration::from_millis(1))
}

/// Operating mode of [`CompositorPacer`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompositorPacerState {
    /// Not subscribed to the shared compositor clock (0 idle wakeups, 0 DWM calls).
    #[default]
    Idle,
    /// Actively pacing 1 present per compositor vblank tick (subject to `min_tick_gap`).
    Active,
    /// Degraded after consecutive compositor-clock timeouts or errors; host falls back to
    /// `Slot` / `UnpacedPresent` until a surface reconfigure or explicit reset.
    Fallback,
}

/// Reason [`CompositorPacer::claim`] declined to admit a frame right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositorSkip {
    /// Already claimed or presented on this compositor `tick_seq`.
    SameTick,
    /// Mixed-refresh monitor floor (`min_tick_gap`) skipped an intermediate higher-Hz DWM tick.
    TargetGap,
    /// Pacer is degraded in [`CompositorPacerState::Fallback`].
    Fallback,
}

/// Frame admission decision returned by [`CompositorPacer::claim`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositorAdmission {
    /// Woken from rest (`>= period` since last claim/present): draw immediately without waiting
    /// a full vblank, then pace subsequent frames at 1 per tick.
    RestedNow,
    /// Admitted on a new compositor clock tick (`tick_seq`).
    Tick { tick_seq: u64 },
    /// Bypassed `Wait` once because [`UrgentAdmission::Armed`] was set.
    UrgentNow,
    /// Wait for the next eligible compositor clock tick.
    Wait(CompositorSkip),
}

impl CompositorAdmission {
    /// Whether this decision permits drawing a frame now.
    #[inline]
    pub const fn admitted(self) -> bool {
        !matches!(self, Self::Wait(_))
    }

    /// Whether this decision bypassed `Wait` via one-shot urgent admission.
    #[inline]
    pub const fn urgent_admitted(self) -> bool {
        matches!(self, Self::UrgentNow)
    }

    /// The compositor tick sequence carried by [`Self::Tick`], if any.
    #[inline]
    pub const fn tick_seq(self) -> Option<u64> {
        match self {
            Self::Tick { tick_seq } => Some(tick_seq),
            Self::RestedNow | Self::UrgentNow | Self::Wait(_) => None,
        }
    }
}

/// Whether the current `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` present may use preserving partial-damage
/// copy-ring restores and `Present1` dirty rects, or must fail closed to a whole present + reseed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FlipSequentialDecision {
    /// `true` when presenting mid-vblank on the same tick or without a confirmed vblank gap:
    /// callers must pass `CopyRingTarget::NonPreserving` (copying whole `"last frame"` and
    /// reseeding all 3 buffers) AND skip `hal.set_present_rects(...)` so DX12 calls whole
    /// `Present(0, 0)`.
    pub force_whole_present_and_reseed: bool,
}

impl FlipSequentialDecision {
    /// Paced 1-per-tick (or rested) present: back-buffer ring order is preserved.
    pub const PRESERVING: Self = Self {
        force_whole_present_and_reseed: false,
    };

    /// Mid-vblank / same-tick / unconfirmed present: fail closed to whole present and reseed.
    pub const FORCE_WHOLE: Self = Self {
        force_whole_present_and_reseed: true,
    };

    /// Whether `CopyRingTarget::Preserving` is safe for this present.
    #[inline]
    pub const fn allows_preserving_copy_ring(self) -> bool {
        !self.force_whole_present_and_reseed
    }

    /// Whether DX12 `Present1` dirty rects (`hal.set_present_rects`) are safe for this present.
    #[inline]
    pub const fn allows_present_rects(self) -> bool {
        !self.force_whole_present_and_reseed
    }
}

/// Tracks presented compositor tick identity and wall timestamp to protect
/// `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` back-buffer ring history under `PresentMode::Mailbox`.
///
/// Under `Mailbox` (`SyncInterval = 0`), a second present within the same vblank overwrites the
/// queued back buffer before DWM scans it out, breaking sequential ring assumptions if partial
/// copy-ring restores or `Present1` dirty rects were used. When paced strictly 1-per-tick
/// (`current_tick > last_presented_tick`) or after rest (`elapsed >= 1.5 * period`), the prior
/// frame has retired cleanly and preserving partial damage remains valid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FlipSequentialGuard {
    last_presented_tick: Option<u64>,
    last_presented_at: Option<Instant>,
}

impl FlipSequentialGuard {
    /// Creates an empty guard with no prior present history.
    pub const fn new() -> Self {
        Self {
            last_presented_tick: None,
            last_presented_at: None,
        }
    }

    /// Clears present history (e.g. after swap-chain recreation or resize).
    pub fn reset(&mut self) {
        self.last_presented_tick = None;
        self.last_presented_at = None;
    }

    /// Last presented compositor tick sequence, if known.
    #[inline]
    pub const fn last_presented_tick(&self) -> Option<u64> {
        self.last_presented_tick
    }

    /// Timestamp of the last completed present, if any.
    #[inline]
    pub const fn last_presented_at(&self) -> Option<Instant> {
        self.last_presented_at
    }

    /// Evaluates whether presenting at `(current_tick, now)` with monitor `period` may preserve
    /// `FLIP_SEQUENTIAL` ring history or must fail closed to whole present + copy-ring reseed.
    pub fn evaluate(
        &self,
        current_tick: Option<u64>,
        now: Instant,
        period: Duration,
    ) -> FlipSequentialDecision {
        let Some(last_at) = self.last_presented_at else {
            return FlipSequentialDecision::PRESERVING;
        };
        let elapsed = now.saturating_duration_since(last_at);
        let rested_threshold = period.saturating_add(period / 2);
        if elapsed >= rested_threshold {
            return FlipSequentialDecision::PRESERVING;
        }
        if let (Some(cur), Some(prev)) = (current_tick, self.last_presented_tick)
            && cur > prev
        {
            return FlipSequentialDecision::PRESERVING;
        }
        FlipSequentialDecision::FORCE_WHOLE
    }

    /// Records a completed present at `at` associated with optional compositor `tick_seq`.
    pub fn note_presented(&mut self, tick_seq: Option<u64>, at: Instant) {
        self.last_presented_tick = tick_seq;
        self.last_presented_at = Some(at);
    }
}

/// Snapshot of pre-claim pacing state so an unchanged quiet `DisplayTick` can roll back its
/// tentative claim without consuming the vblank slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompositorPacerRollback {
    state: CompositorPacerState,
    last_claimed_tick: Option<u64>,
    last_claim_at: Option<Instant>,
    next_due: Option<Instant>,
    urgent: UrgentAdmission,
}

/// Pure, clock-injected compositor-clock pacing state machine for Win11 `PresentMode::Mailbox`.
#[derive(Clone, Debug)]
pub struct CompositorPacer {
    state: CompositorPacerState,
    period: Duration,
    last_claimed_tick: Option<u64>,
    last_claim_at: Option<Instant>,
    next_due: Option<Instant>,
    last_presented_at: Option<Instant>,
    urgent: UrgentAdmission,
    failure_streak: u8,
    flip_guard: FlipSequentialGuard,
}

impl CompositorPacer {
    /// Creates a new idle pacer configured with `display_hz` (falling back to 60 Hz when unset or
    /// invalid).
    pub fn new(display_hz: Option<f64>) -> Self {
        Self {
            state: CompositorPacerState::Idle,
            period: period_from_hz(display_hz),
            last_claimed_tick: None,
            last_claim_at: None,
            next_due: None,
            last_presented_at: None,
            urgent: UrgentAdmission::Idle,
            failure_streak: 0,
            flip_guard: FlipSequentialGuard::new(),
        }
    }

    #[inline]
    pub const fn state(&self) -> CompositorPacerState {
        self.state
    }

    #[inline]
    pub const fn is_active(&self) -> bool {
        matches!(self.state, CompositorPacerState::Active)
    }

    #[inline]
    pub const fn is_fallback(&self) -> bool {
        matches!(self.state, CompositorPacerState::Fallback)
    }

    #[inline]
    pub const fn is_usable(&self) -> bool {
        !matches!(self.state, CompositorPacerState::Fallback)
    }

    #[inline]
    pub const fn period(&self) -> Duration {
        self.period
    }

    #[inline]
    pub fn refresh_hz(&self) -> f64 {
        1.0 / self.period.as_secs_f64()
    }

    #[inline]
    pub const fn failure_streak(&self) -> u8 {
        self.failure_streak
    }

    #[inline]
    pub const fn flip_guard(&self) -> &FlipSequentialGuard {
        &self.flip_guard
    }

    /// Updates the monitor refresh-rate floor used for mixed-refresh throttling and rested-wake
    /// detection.
    pub fn set_display_hz(&mut self, display_hz: Option<f64>) {
        let next_period = period_from_hz(display_hz);
        if self.period != next_period {
            self.period = next_period;
            self.next_due = None;
        }
    }

    /// Arms one-shot urgent admission so the next [`Self::claim`] may bypass `Wait` once.
    pub fn admit_once(&mut self) {
        let _ = step_urgent(&mut self.urgent, UrgentEvent::Request);
    }

    /// Whether one-shot urgent admission is currently armed.
    #[inline]
    pub const fn is_urgent(&self) -> bool {
        matches!(self.urgent, UrgentAdmission::Armed)
    }

    /// Consumes any armed one-shot urgent admission, returning whether one was pending.
    pub fn take_urgent(&mut self) -> bool {
        !step_urgent(&mut self.urgent, UrgentEvent::Consume).is_empty()
    }

    /// Whether enough time (`>= period`) has elapsed since the last claim and present that a
    /// wake from rest should draw immediately without waiting a full vblank.
    pub fn is_rested(&self, now: Instant) -> bool {
        let claim_rested = self
            .last_claim_at
            .is_none_or(|t| now.saturating_duration_since(t) >= self.period);
        let present_rested = self
            .last_presented_at
            .is_none_or(|t| now.saturating_duration_since(t) >= self.period);
        claim_rested && present_rested
    }

    /// Whether a quiet timer wake should step before subscribing to the compositor clock so an
    /// unchanged timer frame causes zero clock wakeups.
    pub fn defers_start(&self, now: Instant) -> bool {
        self.state == CompositorPacerState::Idle && !self.is_urgent() && self.is_rested(now)
    }

    /// Snapshots pre-claim state before a tentative frame claim.
    pub const fn rollback_snapshot(&self) -> CompositorPacerRollback {
        CompositorPacerRollback {
            state: self.state,
            last_claimed_tick: self.last_claimed_tick,
            last_claim_at: self.last_claim_at,
            next_due: self.next_due,
            urgent: self.urgent,
        }
    }

    /// Restores pre-claim state after an unchanged quiet `DisplayTick` declined to present.
    pub fn unclaim(&mut self, rollback: CompositorPacerRollback) {
        self.state = rollback.state;
        self.last_claimed_tick = rollback.last_claimed_tick;
        self.last_claim_at = rollback.last_claim_at;
        self.next_due = rollback.next_due;
        self.urgent = rollback.urgent;
    }

    fn advance_phase_due(&mut self, now: Instant) {
        let next = self
            .next_due
            .and_then(|due| due.checked_add(self.period))
            .filter(|&n| n > now)
            .or_else(|| now.checked_add(self.period));
        self.next_due = next;
    }

    /// Evaluates one frame admission against the shared clock's current `clock_tick_seq`.
    pub fn claim(
        &mut self,
        clock_tick_seq: u64,
        from_display_tick: bool,
        now: Instant,
    ) -> (CompositorAdmission, CompositorPacerRollback) {
        let rollback = self.rollback_snapshot();
        if self.state == CompositorPacerState::Fallback {
            return (CompositorAdmission::Wait(CompositorSkip::Fallback), rollback);
        }
        let jitter = tick_jitter_margin(self.period);
        let rested = self.is_rested(now);
        let tick_advanced = self
            .last_claimed_tick
            .is_none_or(|prev| clock_tick_seq > prev);
        let gap_ok = match self.next_due {
            Some(due) => due.saturating_duration_since(now) <= jitter,
            None => self
                .last_claim_at
                .is_none_or(|prev| now.saturating_duration_since(prev) >= min_tick_gap(self.period)),
        };
        if self
            .last_claimed_tick
            .is_some_and(|prev| clock_tick_seq > prev)
            || (from_display_tick && tick_advanced)
        {
            self.failure_streak = 0;
        }
        let urgent = self.take_urgent();

        if self.state == CompositorPacerState::Idle {
            let single_step_live_tick = self
                .last_claimed_tick
                .is_some_and(|prev| clock_tick_seq == prev.saturating_add(1))
                && self
                    .last_claim_at
                    .is_some_and(|prev| now.saturating_duration_since(prev) < self.period.saturating_mul(2));
            if tick_advanced && gap_ok && (!rested || single_step_live_tick) {
                self.state = CompositorPacerState::Active;
                self.last_claimed_tick = Some(clock_tick_seq);
                self.last_claim_at = Some(now);
                self.advance_phase_due(now);
                return (
                    CompositorAdmission::Tick {
                        tick_seq: clock_tick_seq,
                    },
                    rollback,
                );
            }
            if rested {
                self.state = CompositorPacerState::Active;
                self.last_claimed_tick = Some(clock_tick_seq);
                self.last_claim_at = Some(now);
                self.next_due = now.checked_add(self.period);
                return (CompositorAdmission::RestedNow, rollback);
            }
            if urgent {
                self.state = CompositorPacerState::Active;
                self.last_claimed_tick = Some(clock_tick_seq);
                self.last_claim_at = Some(now);
                self.next_due = now.checked_add(self.period);
                return (CompositorAdmission::UrgentNow, rollback);
            }
            // Not rested and no new eligible tick yet: enter Active so the caller subscribes and
            // wakes on the upcoming vblank tick instead of dropping the redraw.
            self.state = CompositorPacerState::Active;
            let skip = if !tick_advanced {
                CompositorSkip::SameTick
            } else {
                CompositorSkip::TargetGap
            };
            return (CompositorAdmission::Wait(skip), rollback);
        }

        // `CompositorPacerState::Active`
        if tick_advanced && gap_ok {
            self.last_claimed_tick = Some(clock_tick_seq);
            self.last_claim_at = Some(now);
            self.advance_phase_due(now);
            (
                CompositorAdmission::Tick {
                    tick_seq: clock_tick_seq,
                },
                rollback,
            )
        } else if !from_display_tick && rested {
            self.last_claimed_tick = Some(clock_tick_seq);
            self.last_claim_at = Some(now);
            self.next_due = now.checked_add(self.period);
            (CompositorAdmission::RestedNow, rollback)
        } else if urgent {
            self.last_claimed_tick = Some(clock_tick_seq);
            self.last_claim_at = Some(now);
            self.next_due = now.checked_add(self.period);
            (CompositorAdmission::UrgentNow, rollback)
        } else {
            let skip = if !tick_advanced {
                CompositorSkip::SameTick
            } else {
                CompositorSkip::TargetGap
            };
            (CompositorAdmission::Wait(skip), rollback)
        }
    }

    /// Evaluates [`FlipSequentialGuard`] for a present at `(current_tick, now)`.
    pub fn evaluate_flip_guard(
        &self,
        current_tick: Option<u64>,
        now: Instant,
    ) -> FlipSequentialDecision {
        self.flip_guard.evaluate(current_tick, now, self.period)
    }

    /// Records a completed presentation at `at` for the actual compositor `tick_seq` sampled at
    /// presentation time. Advancing `last_claimed_tick` to `max(last_claimed_tick, tick_seq)`
    /// ensures a slow frame admitted on tick `T` that finishes and presents on tick `T + 1`
    /// cannot permit a second non-urgent present in tick `T + 1`.
    pub fn note_presented(&mut self, tick_seq: Option<u64>, at: Instant) {
        self.last_presented_at = Some(at);
        if let Some(actual_tick) = tick_seq {
            self.last_claimed_tick = Some(
                self.last_claimed_tick
                    .map_or(actual_tick, |prev| prev.max(actual_tick)),
            );
        }
        self.flip_guard.note_presented(tick_seq, at);
    }

    /// Records a healthy compositor clock tick, clearing any prior timeout/error streak.
    pub fn on_clock_tick(&mut self) {
        self.failure_streak = 0;
    }

    /// Records one compositor-clock timeout (`WAIT_TIMEOUT`). Returns `true` when the failure
    /// streak reaches [`MAX_CONSECUTIVE_FAILURES`] and degrades into [`CompositorPacerState::Fallback`].
    pub fn on_clock_timeout(&mut self) -> bool {
        self.record_clock_failure()
    }

    /// Records one compositor-clock error (`WAIT_FAILED` / unexpected status). Returns `true` when
    /// the failure streak reaches [`MAX_CONSECUTIVE_FAILURES`] and degrades into
    /// [`CompositorPacerState::Fallback`].
    pub fn on_clock_error(&mut self) -> bool {
        self.record_clock_failure()
    }

    fn record_clock_failure(&mut self) -> bool {
        if self.state == CompositorPacerState::Fallback {
            return false;
        }
        self.failure_streak = self.failure_streak.saturating_add(1);
        if self.failure_streak >= MAX_CONSECUTIVE_FAILURES {
            self.state = CompositorPacerState::Fallback;
            let _ = self.take_urgent();
            true
        } else {
            false
        }
    }

    /// Transitions an idle pacer into [`CompositorPacerState::Active`] (no-op in `Fallback`).
    pub fn activate(&mut self) {
        if self.state == CompositorPacerState::Idle {
            self.state = CompositorPacerState::Active;
        }
    }

    /// Immediately transitions an active pacer back to [`CompositorPacerState::Idle`] with zero
    /// coasting ticks, preserving `flip_guard` and recent present timestamps so an immediate
    /// follow-up wake respects the current vblank boundary.
    pub fn coast_immediate(&mut self) {
        if self.state == CompositorPacerState::Active {
            self.state = CompositorPacerState::Idle;
        }
    }

    /// Hard stop (hide, minimize, cover, backoff, or drop): clears urgent admission and leaves
    /// [`CompositorPacerState::Active`] immediately. Preserves [`CompositorPacerState::Fallback`]
    /// until [`Self::reset`] or [`Self::recover`] is called.
    pub fn stop(&mut self) {
        let _ = self.take_urgent();
        if self.state == CompositorPacerState::Active {
            self.state = CompositorPacerState::Idle;
        }
    }

    /// Recovers from [`CompositorPacerState::Fallback`] (e.g. after display change or wake).
    pub fn recover(&mut self) {
        self.failure_streak = 0;
        if self.state == CompositorPacerState::Fallback {
            self.state = CompositorPacerState::Idle;
        }
    }

    /// Clears `FlipSequentialGuard` history after swap-chain resize or reconfiguration.
    pub fn reset_flip_guard(&mut self) {
        self.flip_guard.reset();
    }

    /// Full reset for a newly created or reattached surface.
    pub fn reset(&mut self) {
        self.state = CompositorPacerState::Idle;
        self.last_claimed_tick = None;
        self.last_claim_at = None;
        self.next_due = None;
        self.last_presented_at = None;
        let _ = self.take_urgent();
        self.failure_streak = 0;
        self.flip_guard.reset();
    }

    /// Expected time of the next paced refresh tick after `now`.
    pub fn tick_after(&self, now: Instant) -> Instant {
        now.checked_add(self.period).unwrap_or(now)
    }
}

#[cfg(test)]
#[path = "compositor_clock_tests.rs"]
mod tests;
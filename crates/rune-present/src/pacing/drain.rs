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
//! - Filters transitional display-link intervals (such as ProMotion 60/80 Hz ramp ticks on a
//!   120 Hz link where `tick_interval` differs from `hw_period` by more than `hw_period / 4`)
//!   without mutating `floor`, `min_seen_lag`, `consecutive_late`, or `AwaitingProbe`.
//! - Requires [`FLOOR_LOWER_CONFIRM_FRAMES`] consecutive steady-interval fast frames (unbroken by
//!   gaps, transitional intervals, discards, or CPU overruns) to record or lower `min_seen_lag`
//!   and to lower an established `floor`, preventing 1–2 early or ramp blips from poisoning the
//!   baseline or wiping a latched offset.
//! - If a skip fails to reduce lag and no confirmed lower lag exists on the current display,
//!   latches `floor` (up to [`MAX_STATIC_FLOOR_PERIODS`] refreshes) so displays with a constant
//!   `output.hostTime` / `presentedTime` offset probe at most once. If a lower lag *was* confirmed,
//!   records `failed_plateau` and backs off exponentially (`4 -> 8 -> 16 -> 32 -> 60 -> 120 -> 240
//!   -> 480` frames) while interactive, pauses same-plateau retries (`DrainPhase::Deferred`) when
//!   unsteered (no recent input or precise scroll), still bypasses cooldown/deferral immediately
//!   for excess lag above `failed_plateau + 3/4 * hw_period`, and draws the first interactive tick
//!   before re-probing (capped at [`MAX_COOLDOWN`]).
//! - After a skip probe drops lag back into the floor band (`lag - floor <= 3/4 * hw_period`),
//!   requires [`PROBE_HOLD_FRAMES`] consecutive fast on-time frames (ignoring transitional ramp
//!   ticks) before counting the probe as improved, clearing `failed_plateau`, or resetting backoff.
//!   If lag rebounds back to the pre-skip band (`lag + hw_period / 2 > lag_before`) for
//!   [`LATE_CONFIRM_FRAMES`] consecutive fast frames during that window, counts the probe as
//!   unchanged without arming another skip so `failed_plateau` stays intact, backoff grows, and
//!   unsteered streams defer. CPU overruns, Metal discards, and natural gaps during the hold window
//!   mark the probe inconclusive without clearing `failed_plateau`.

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

/// Consecutive steady-interval fast frames below `floor` required before lowering an established
/// `floor`, preventing 1–2 frame ProMotion ramp blips from wiping a latched offset.
pub const FLOOR_LOWER_CONFIRM_FRAMES: u8 = 3;

/// Consecutive fast on-time frames required after a skip probe drops lag back into the floor band
/// before counting the probe as improved, clearing `failed_plateau`, and resetting backoff to
/// [`INITIAL_COOLDOWN`].
pub const PROBE_HOLD_FRAMES: u16 = 30;

/// Initial frame cooldown before retrying a probe skip when a lower lag was previously observed on
/// this display but the previous probe skip did not reduce lag.
pub const INITIAL_COOLDOWN: u16 = 4;

/// Maximum exponential-backoff cooldown between unsuccessful probe skips.
pub const MAX_COOLDOWN: u16 = 480;

/// Maximum static clock offset (in multiples of `hw_period`) latched as `floor` when no lower lag
/// has ever been observed on the current display.
const MAX_STATIC_FLOOR_PERIODS: u32 = 4;

#[inline]
fn late_threshold(hw_period: Duration) -> Duration {
    hw_period
        .checked_mul(3)
        .map_or_else(|| hw_period.saturating_sub(hw_period / 4), |d| d / 4)
}

#[inline]
fn improve_margin(hw_period: Duration) -> Duration {
    hw_period / 2
}

#[inline]
fn natural_gap_threshold(hw_period: Duration) -> Duration {
    hw_period.checked_mul(7).map_or_else(
        || hw_period.saturating_add(late_threshold(hw_period)),
        |d| d / 4,
    )
}

#[inline]
fn is_transitional_interval(tick_interval: Option<Duration>, hw_period: Duration) -> bool {
    tick_interval.is_some_and(|interval| interval.abs_diff(hw_period) > hw_period / 4)
}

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

#[inline]
const fn duration_us_u32(d: Duration) -> u32 {
    let us = d.as_micros();
    if us > u32::MAX as u128 {
        u32::MAX
    } else {
        us as u32
    }
}

/// Zero-allocation snapshot of [`PresentDrain`] gauges and monotonic probe counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DrainDiagnostics {
    pub drain_floor_us: u32,
    pub drain_plateau_us: u32,
    pub drain_last_pre_skip_lag_us: u32,
    pub drain_last_post_skip_lag_us: u32,
    pub drain_probes_improved: u64,
    pub drain_probes_unchanged: u64,
    pub drain_probes_inconclusive: u64,
    pub drain_floor_latches: u64,
}

impl DrainDiagnostics {
    /// Combines monotonic probe counters across `DisplayLink` recreation while keeping `other`'s
    /// latest observed gauges.
    #[inline]
    pub const fn saturating_add(self, other: Self) -> Self {
        Self {
            drain_floor_us: other.drain_floor_us,
            drain_plateau_us: other.drain_plateau_us,
            drain_last_pre_skip_lag_us: other.drain_last_pre_skip_lag_us,
            drain_last_post_skip_lag_us: other.drain_last_post_skip_lag_us,
            drain_probes_improved: self
                .drain_probes_improved
                .saturating_add(other.drain_probes_improved),
            drain_probes_unchanged: self
                .drain_probes_unchanged
                .saturating_add(other.drain_probes_unchanged),
            drain_probes_inconclusive: self
                .drain_probes_inconclusive
                .saturating_add(other.drain_probes_inconclusive),
            drain_floor_latches: self
                .drain_floor_latches
                .saturating_add(other.drain_floor_latches),
        }
    }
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
        cooldown_left: u16,
        next_cooldown: u16,
    },
    /// Sustained lag confirmed; skip the next consecutive normal hardware tick.
    PendingSkip {
        lag_before: Duration,
        next_cooldown: u16,
    },
    /// One refresh has been skipped (or credited from a natural gap) after `after_seq`; ignore
    /// pre-skip completions (`seq <= after_seq`) and inspect the first post-skip fast frame.
    AwaitingProbe {
        after_seq: u64,
        lag_before: Duration,
        next_cooldown: u16,
    },
    /// Repeat probe at `failed_plateau` paused while unsteered (no recent input or precise scroll).
    Deferred { next_cooldown: u16 },
}

impl DrainPhase {
    #[inline]
    const fn monitoring(cooldown_left: u16, next_cooldown: u16) -> Self {
        Self::Monitoring {
            consecutive_late: 0,
            cooldown_left,
            next_cooldown,
        }
    }

    #[inline]
    const fn next_cooldown(self) -> u16 {
        match self {
            Self::Monitoring { next_cooldown, .. }
            | Self::PendingSkip { next_cooldown, .. }
            | Self::AwaitingProbe { next_cooldown, .. }
            | Self::Deferred { next_cooldown } => next_cooldown,
        }
    }
}

impl Default for DrainPhase {
    fn default() -> Self {
        Self::monitoring(0, INITIAL_COOLDOWN)
    }
}

#[derive(Clone, Copy, Debug)]
struct InFlightEntry {
    seq: u64,
    target: Instant,
    overran_cpu: bool,
    transitional: bool,
}

#[derive(Clone, Copy, Debug)]
struct ProbeHold {
    lag_before: Duration,
    remaining: u16,
}

/// Closed-loop presentation-queue drain state machine embedded in `DisplayLinkCore`.
#[derive(Clone, Debug)]
pub struct PresentDrain {
    in_flight: [Option<InFlightEntry>; IN_FLIGHT_CAP],
    head: usize,
    len: usize,
    last_submitted_seq: u64,
    phase: DrainPhase,
    awaiting_skip_probe: bool,
    pending_hold: Option<ProbeHold>,
    min_seen_lag: Option<Duration>,
    floor: Duration,
    steady_lags: [Duration; FLOOR_LOWER_CONFIRM_FRAMES as usize],
    steady_lag_len: u8,
    confirm_after_seq: u64,
    deferred_after_seq: u64,
    deferred_spike: bool,
    failed_plateau: Option<Duration>,
    last_pre_skip_lag: Option<Duration>,
    last_post_skip_lag: Option<Duration>,
    drain_probes_improved: u64,
    drain_probes_unchanged: u64,
    drain_probes_inconclusive: u64,
    drain_floor_latches: u64,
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
            awaiting_skip_probe: false,
            pending_hold: None,
            min_seen_lag: None,
            floor: Duration::ZERO,
            steady_lags: [Duration::ZERO; FLOOR_LOWER_CONFIRM_FRAMES as usize],
            steady_lag_len: 0,
            confirm_after_seq: 0,
            deferred_after_seq: 0,
            deferred_spike: false,
            failed_plateau: None,
            last_pre_skip_lag: None,
            last_post_skip_lag: None,
            drain_probes_improved: 0,
            drain_probes_unchanged: 0,
            drain_probes_inconclusive: 0,
            drain_floor_latches: 0,
        }
    }

    #[doc(hidden)]
    pub const fn phase(&self) -> DrainPhase {
        self.phase
    }

    pub(crate) fn restore_phase(&mut self, phase: DrainPhase) {
        self.phase = phase;
        self.deferred_spike = false;
        if !matches!(phase, DrainPhase::AwaitingProbe { .. }) {
            self.awaiting_skip_probe = false;
        }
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
    pub const fn failed_plateau(&self) -> Option<Duration> {
        self.failed_plateau
    }

    /// Returns a zero-allocation snapshot of current drain gauges and monotonic probe counters.
    pub const fn diagnostics(&self) -> DrainDiagnostics {
        DrainDiagnostics {
            drain_floor_us: duration_us_u32(self.floor),
            drain_plateau_us: match self.failed_plateau {
                Some(d) => duration_us_u32(d),
                None => 0,
            },
            drain_last_pre_skip_lag_us: match self.last_pre_skip_lag {
                Some(d) => duration_us_u32(d),
                None => 0,
            },
            drain_last_post_skip_lag_us: match self.last_post_skip_lag {
                Some(d) => duration_us_u32(d),
                None => 0,
            },
            drain_probes_improved: self.drain_probes_improved,
            drain_probes_unchanged: self.drain_probes_unchanged,
            drain_probes_inconclusive: self.drain_probes_inconclusive,
            drain_floor_latches: self.drain_floor_latches,
        }
    }

    #[inline]
    fn reset_steady_lag_window(&mut self) {
        self.steady_lag_len = 0;
    }

    #[inline]
    fn cancel_pending_hold_inconclusive(&mut self) {
        if self.pending_hold.take().is_some() {
            self.drain_probes_inconclusive = self.drain_probes_inconclusive.saturating_add(1);
        }
    }

    #[inline]
    fn reset_after_gap(&mut self) {
        self.steady_lag_len = 0;
        self.cancel_pending_hold_inconclusive();
        self.confirm_after_seq = self.confirm_after_seq.max(self.last_submitted_seq);
        self.deferred_spike = false;
        if matches!(self.phase, DrainPhase::Deferred { .. }) {
            self.deferred_after_seq = self.deferred_after_seq.max(self.last_submitted_seq);
        }
    }

    fn push_steady_lag(&mut self, lag: Duration) -> Option<Duration> {
        let len = self.steady_lag_len as usize;
        if len < self.steady_lags.len() {
            self.steady_lags[len] = lag;
            self.steady_lag_len += 1;
            if (self.steady_lag_len as usize) < self.steady_lags.len() {
                return None;
            }
        } else {
            self.steady_lags.copy_within(1.., 0);
            self.steady_lags[len - 1] = lag;
        }
        self.steady_lags.into_iter().max()
    }

    #[inline]
    fn above_plateau(&self, lag: Duration, threshold: Duration) -> bool {
        self.failed_plateau
            .is_some_and(|p| lag > p.saturating_add(threshold))
    }

    fn record_partial_improvement(
        &mut self,
        lag: Duration,
        next_cooldown: u16,
        threshold: Duration,
    ) {
        self.drain_probes_improved = self.drain_probes_improved.saturating_add(1);
        self.phase = if self.failed_plateau.is_none() || self.above_plateau(lag, threshold) {
            let chained_cooldown = if self.failed_plateau.is_some() {
                next_cooldown
            } else {
                INITIAL_COOLDOWN
            };
            DrainPhase::PendingSkip {
                lag_before: lag,
                next_cooldown: chained_cooldown,
            }
        } else {
            DrainPhase::monitoring(next_cooldown, next_cooldown)
        };
    }

    fn record_unchanged_probe(
        &mut self,
        lag: Duration,
        lag_before: Duration,
        next_cooldown: u16,
        hw_period: Duration,
        improve: Duration,
    ) {
        self.drain_probes_unchanged = self.drain_probes_unchanged.saturating_add(1);
        let seen_lower = self
            .min_seen_lag
            .is_some_and(|m| m.saturating_add(improve) <= lag);
        let max_floor = hw_period.saturating_mul(MAX_STATIC_FLOOR_PERIODS);
        if !seen_lower && lag <= max_floor {
            // No lower lag has been confirmed on this display and skipping failed to
            // shrink it: latch the static clock/pipeline offset so we probe only once.
            self.floor = lag;
            self.reset_steady_lag_window();
            self.failed_plateau = None;
            self.drain_floor_latches = self.drain_floor_latches.saturating_add(1);
            self.phase = DrainPhase::default();
        } else {
            self.failed_plateau = Some(lag.min(lag_before));
            let stepped = next_backoff_cooldown(next_cooldown);
            self.phase = DrainPhase::monitoring(next_cooldown, stepped);
        }
    }

    /// Clears in-flight correlations and active drain state while preserving the learned display
    /// `floor` / `min_seen_lag` and `(failed_plateau, next_cooldown)` backoff state (used on
    /// `DisplayLink::stop` and surface replacement).
    pub fn reset_queue(&mut self) {
        self.in_flight = [None; IN_FLIGHT_CAP];
        self.head = 0;
        self.len = 0;
        self.awaiting_skip_probe = false;
        self.pending_hold = None;
        self.reset_steady_lag_window();
        self.confirm_after_seq = 0;
        self.deferred_after_seq = 0;
        self.deferred_spike = false;
        self.phase = DrainPhase::monitoring(0, self.phase.next_cooldown());
    }

    /// Resets everything display-specific including `floor`, `min_seen_lag`, `failed_plateau`,
    /// backoff state, and last probe gauges while keeping lifetime monotonic probe counters intact
    /// (used when moving to a different display or when the hardware refresh period changes).
    pub fn reset_for_display(&mut self) {
        self.in_flight = [None; IN_FLIGHT_CAP];
        self.head = 0;
        self.len = 0;
        self.phase = DrainPhase::default();
        self.awaiting_skip_probe = false;
        self.pending_hold = None;
        self.min_seen_lag = None;
        self.floor = Duration::ZERO;
        self.reset_steady_lag_window();
        self.confirm_after_seq = 0;
        self.deferred_after_seq = 0;
        self.deferred_spike = false;
        self.failed_plateau = None;
        self.last_pre_skip_lag = None;
        self.last_post_skip_lag = None;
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
        self.record_submitted_with_interval(drawable_seq, target, cpu_work, hw_period, None);
    }

    /// Like [`Self::record_submitted`], tagging frames whose delivered display-link `tick_interval`
    /// deviates from `hw_period` by more than `hw_period / 4` as transitional so ramp ticks do not
    /// perturb `floor`, `min_seen_lag`, `consecutive_late`, or `AwaitingProbe`.
    pub fn record_submitted_with_interval(
        &mut self,
        drawable_seq: u64,
        target: Instant,
        cpu_work: Duration,
        hw_period: Duration,
        tick_interval: Option<Duration>,
    ) {
        if drawable_seq == 0 || hw_period.is_zero() {
            return;
        }
        let entry = InFlightEntry {
            seq: drawable_seq,
            target,
            overran_cpu: cpu_work >= hw_period,
            transitional: is_transitional_interval(tick_interval, hw_period),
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
        if entry.transitional {
            self.reset_steady_lag_window();
            return;
        }
        let Some(shown) = presented_at else {
            self.reset_steady_lag_window();
            self.cancel_pending_hold_inconclusive();
            // Metal discarded this presented drawable itself, already draining one FIFO slot.
            match self.phase {
                DrainPhase::Monitoring {
                    cooldown_left,
                    next_cooldown,
                    ..
                } => {
                    self.phase = DrainPhase::monitoring(cooldown_left, next_cooldown);
                }
                DrainPhase::PendingSkip { next_cooldown, .. } => {
                    self.phase = DrainPhase::monitoring(0, next_cooldown);
                }
                DrainPhase::AwaitingProbe {
                    after_seq,
                    next_cooldown,
                    ..
                } if entry.seq > after_seq => {
                    self.awaiting_skip_probe = false;
                    self.drain_probes_inconclusive =
                        self.drain_probes_inconclusive.saturating_add(1);
                    self.phase = DrainPhase::monitoring(0, next_cooldown);
                }
                DrainPhase::Deferred { .. } => self.deferred_spike = false,
                DrainPhase::AwaitingProbe { .. } => {}
            }
            return;
        };

        let lag = shown.saturating_duration_since(entry.target);
        let threshold = late_threshold(hw_period);
        let improve = improve_margin(hw_period);

        if entry.overran_cpu {
            self.reset_steady_lag_window();
            self.cancel_pending_hold_inconclusive();
            self.deferred_spike = false;
            if let DrainPhase::AwaitingProbe {
                after_seq,
                next_cooldown,
                ..
            } = self.phase
                && entry.seq > after_seq
            {
                self.awaiting_skip_probe = false;
                // The post-skip probe frame itself stalled on CPU: treat probe as inconclusive.
                self.drain_probes_inconclusive = self.drain_probes_inconclusive.saturating_add(1);
                self.phase = DrainPhase::monitoring(0, next_cooldown);
            }
            return;
        }

        if entry.seq > self.confirm_after_seq
            && let Some(confirmed) = self.push_steady_lag(lag)
        {
            self.min_seen_lag = Some(self.min_seen_lag.map_or(confirmed, |m| m.min(confirmed)));
            self.floor = self.floor.min(confirmed);
        }

        let is_late = lag.saturating_sub(self.floor) > threshold;
        if !is_late && !matches!(self.phase, DrainPhase::AwaitingProbe { .. }) {
            self.deferred_spike = false;
            if let Some(mut hold) = self.pending_hold {
                if hold.remaining <= 1 {
                    self.pending_hold = None;
                    self.drain_probes_improved = self.drain_probes_improved.saturating_add(1);
                    self.failed_plateau = None;
                    self.phase = DrainPhase::default();
                } else {
                    hold.remaining -= 1;
                    self.pending_hold = Some(hold);
                    self.phase = DrainPhase::monitoring(0, self.phase.next_cooldown());
                }
                return;
            }
            if self.failed_plateau.is_none() || entry.seq > self.confirm_after_seq {
                self.failed_plateau = None;
                self.phase = DrainPhase::default();
            } else if let DrainPhase::Monitoring {
                cooldown_left,
                next_cooldown,
                ..
            } = self.phase
            {
                self.phase = DrainPhase::monitoring(cooldown_left, next_cooldown);
            }
            return;
        }

        match self.phase {
            DrainPhase::Monitoring {
                mut consecutive_late,
                mut cooldown_left,
                next_cooldown,
            } => {
                if cooldown_left > 0 && !self.above_plateau(lag, threshold) {
                    cooldown_left -= 1;
                    self.phase = DrainPhase::monitoring(cooldown_left, next_cooldown);
                    return;
                }
                consecutive_late = consecutive_late.saturating_add(1);
                if consecutive_late >= LATE_CONFIRM_FRAMES {
                    if let Some(hold) = self.pending_hold.take() {
                        if lag.saturating_add(improve) <= hold.lag_before {
                            self.record_partial_improvement(lag, next_cooldown, threshold);
                        } else {
                            self.record_unchanged_probe(
                                lag.min(hold.lag_before),
                                hold.lag_before,
                                next_cooldown,
                                hw_period,
                                improve,
                            );
                        }
                    } else {
                        self.phase = DrainPhase::PendingSkip {
                            lag_before: lag,
                            next_cooldown,
                        };
                    }
                } else {
                    if let Some(hold) = &mut self.pending_hold {
                        hold.remaining = PROBE_HOLD_FRAMES;
                    }
                    self.phase = DrainPhase::Monitoring {
                        consecutive_late,
                        cooldown_left,
                        next_cooldown,
                    };
                }
            }
            DrainPhase::PendingSkip { .. } => {}
            DrainPhase::Deferred { .. } => {
                if entry.seq > self.deferred_after_seq {
                    self.deferred_spike = self.above_plateau(lag, threshold);
                }
            }
            DrainPhase::AwaitingProbe {
                after_seq,
                lag_before,
                next_cooldown,
            } => {
                if entry.seq <= after_seq {
                    return;
                }
                let from_skip = self.awaiting_skip_probe;
                self.awaiting_skip_probe = false;
                self.last_pre_skip_lag = Some(lag_before);
                self.last_post_skip_lag = Some(lag);
                if !is_late {
                    if from_skip {
                        self.pending_hold = Some(ProbeHold {
                            lag_before,
                            remaining: PROBE_HOLD_FRAMES - 1,
                        });
                        self.phase = DrainPhase::monitoring(0, next_cooldown);
                    } else {
                        self.drain_probes_improved = self.drain_probes_improved.saturating_add(1);
                        self.failed_plateau = None;
                        self.phase = DrainPhase::default();
                    }
                    return;
                }
                if lag.saturating_add(improve) <= lag_before {
                    // Skipping drained at least one refresh, and lag is still above threshold:
                    // chain the next single-refresh skip only while still above any known
                    // non-drainable plateau.
                    self.record_partial_improvement(lag, next_cooldown, threshold);
                    return;
                }
                self.record_unchanged_probe(lag, lag_before, next_cooldown, hw_period, improve);
            }
        }
    }

    /// Credits a rested gap (`Opportunity::Now`) as having already let the display drain at least
    /// one refresh.
    pub fn on_gap(&mut self) {
        self.reset_after_gap();
        match self.phase {
            DrainPhase::PendingSkip {
                lag_before,
                next_cooldown,
            } => {
                self.awaiting_skip_probe = false;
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
                self.phase = DrainPhase::monitoring(cooldown_left, next_cooldown);
            }
            DrainPhase::AwaitingProbe { .. } | DrainPhase::Deferred { .. } => {}
        }
    }

    /// Evaluates a permitted hardware tick opportunity (`Opportunity::Tick(target)`), allowing
    /// backoff retries at a known non-drainable plateau (interactive stream).
    pub fn on_tick_opportunity(
        &mut self,
        last_target: Option<Instant>,
        target: Instant,
        hw_period: Duration,
        was_rested: bool,
        urgent: bool,
    ) -> TickDecision {
        self.on_tick_opportunity_with_input(
            last_target,
            target,
            hw_period,
            was_rested,
            urgent,
            true,
        )
    }

    /// Like [`Self::on_tick_opportunity`], pausing repeat probe skips at `failed_plateau` while
    /// `interactive` is false (no recent user input or precise scroll). Natural gaps and excess
    /// lag above `failed_plateau + 3/4 * hw_period` remain eligible; the first interactive tick
    /// draws before re-confirming a retry capped at [`MAX_COOLDOWN`].
    pub fn on_tick_opportunity_with_input(
        &mut self,
        last_target: Option<Instant>,
        target: Instant,
        hw_period: Duration,
        was_rested: bool,
        urgent: bool,
        interactive: bool,
    ) -> TickDecision {
        if hw_period.is_zero() {
            return TickDecision::Draw;
        }
        let natural_gap = was_rested
            || last_target.is_none_or(|prev| {
                target.saturating_duration_since(prev) >= natural_gap_threshold(hw_period)
            });
        if natural_gap {
            self.reset_after_gap();
        }
        match self.phase {
            DrainPhase::PendingSkip {
                lag_before,
                next_cooldown,
            } => {
                if urgent && !natural_gap {
                    return TickDecision::Draw;
                }
                if !natural_gap
                    && !interactive
                    && self.failed_plateau.is_some()
                    && !self.above_plateau(lag_before, late_threshold(hw_period))
                {
                    self.deferred_after_seq = self.last_submitted_seq;
                    self.deferred_spike = false;
                    self.phase = DrainPhase::Deferred { next_cooldown };
                    return TickDecision::Draw;
                }
                self.awaiting_skip_probe = !natural_gap;
                self.phase = DrainPhase::AwaitingProbe {
                    after_seq: self.last_submitted_seq,
                    lag_before,
                    next_cooldown,
                };
                if natural_gap {
                    TickDecision::Draw
                } else {
                    TickDecision::Skip
                }
            }
            DrainPhase::Monitoring {
                cooldown_left,
                next_cooldown,
                ..
            } => {
                if natural_gap {
                    self.phase = DrainPhase::monitoring(cooldown_left, next_cooldown);
                }
                TickDecision::Draw
            }
            DrainPhase::Deferred { next_cooldown } => {
                let spike = self.deferred_spike;
                self.deferred_spike = false;
                if interactive {
                    self.phase = DrainPhase::monitoring(0, MAX_COOLDOWN);
                } else if spike {
                    self.phase = DrainPhase::Monitoring {
                        consecutive_late: 1,
                        cooldown_left: 0,
                        next_cooldown,
                    };
                }
                TickDecision::Draw
            }
            DrainPhase::AwaitingProbe { .. } => TickDecision::Draw,
        }
    }
}

#[cfg(test)]
#[path = "drain_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "drain_plateau_tests.rs"]
mod plateau_tests;

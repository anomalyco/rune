//! Tick freshness, spacing, rest, and opportunity admission rules for macOS `DisplayLink` pacing.

use std::time::Duration;

use super::machine::LinkState;
use crate::timing::surface_stats::Pacing;
use rune_core::time::Instant;

/// Why a display-link tick was not admitted on [`super::DisplayLinkCore::claim_with_skip`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacingSkip {
    /// Tick fired too long ago (`tick_is_fresh` false) or its target is already in the past.
    Stale,
    /// Tick arrived too soon after an unpaced/late submission (`<= min_present_gap`).
    SubmitGap,
    /// Tick's target did not advance by `min_gap` past `last_target` (duplicate tick or rate cap).
    TargetGap,
    /// Closed-loop presentation-queue drain skipped this tick once to clear queued latency.
    Drain,
}

/// When a surface's next frame draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opportunity {
    /// On this tick, which presents at its target.
    Tick(Instant),
    /// At once, aimed at no tick (`rested`).
    Now,
    /// At once via one-shot urgent admission, bypassing `Wait` once by advancing `last_target`
    /// to `now`.
    UrgentNow,
    /// On a later tick.
    Wait,
}

impl Opportunity {
    /// The frame's target presentation time if it draws now (`None` when aimed at no tick), or
    /// `None` when it waits.
    pub fn target(self) -> Option<Option<Instant>> {
        match self {
            Self::Tick(target) => Some(Some(target)),
            Self::Now | Self::UrgentNow => Some(None),
            Self::Wait => None,
        }
    }

    /// Whether this opportunity bypassed display-link `Wait` via one-shot urgent admission.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn urgent_admitted(self) -> bool {
        matches!(self, Self::UrgentNow)
    }
}

/// A fresh tick wins. Without one, a surface that has rested draws at once rather than wait
/// for the link to start or tick, which after idle took one to two refreshes.
#[doc(hidden)]
pub fn opportunity(
    tick: Option<Instant>,
    last: Option<Instant>,
    last_target: Option<Instant>,
    now: Instant,
    period: Duration,
) -> Opportunity {
    // A late render followed by an on-time tick must skip, not submit two frames
    // together. Also discard stale callbacks after main-thread stalls.
    match tick {
        Some(target) if permits(last, last_target, target, now, period) => {
            Opportunity::Tick(target)
        }
        _ if rested(last, last_target, now, period) => Opportunity::Now,
        _ => Opportunity::Wait,
    }
}

#[doc(hidden)]
pub fn permits(
    last: Option<Instant>,
    last_target: Option<Instant>,
    target: Instant,
    now: Instant,
    period: Duration,
) -> bool {
    permits_paced(last, last_target, target, now, period, period)
}

/// Minimum lead time before `output.hostTime` (`target`) required to build and submit a frame
/// for that refresh without missing scanout.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn min_tick_lead(hw_period: Duration) -> Duration {
    hw_period / 4
}

/// Whether a CoreVideo tick that fired `tick_age` ago targeting a scanout `target_lead` in the
/// future is still fresh enough to drive a frame right now.
///
/// Rejects ancient/stalled ticks (`tick_age >= hw_period`), ticks without sufficient lead time
/// before scanout (`target_lead <= min_tick_lead(hw_period)`), and coasting ticks so close to
/// the upcoming hardware refresh (`tick_age > hw_period * 3 / 4`) that submitting now would
/// collide with `min_present_gap` on the next tick. Valid mid-interval ticks whose `target` still
/// has ample lead time are accepted rather than discarded at `hw_period / 4`.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn tick_is_fresh(
    tick_age: Duration,
    target_lead: Duration,
    hw_period: Duration,
    was_coasting: bool,
) -> bool {
    if hw_period.is_zero() {
        return false;
    }
    let min_lead = min_tick_lead(hw_period);
    let max_age = if was_coasting {
        hw_period * 3 / 4
    } else {
        hw_period.saturating_sub(Duration::from_micros(500).min(min_lead))
    };
    tick_age <= max_age && target_lead > min_lead
}

/// Like [`tick_is_fresh`], using the active freshness window during active precise trackpad
/// scrolling (`PixelDelta` direct/momentum deltas) so `Coasting -> Active` transitions on
/// unphased smooth-scroll streams do not stall on the idle coasting cutoff while still rejecting
/// genuinely stale or low-lead ticks and preserving zero-CPU idle coasting once scrolling ends.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn tick_is_fresh_for_scroll(
    tick_age: Duration,
    target_lead: Duration,
    hw_period: Duration,
    was_coasting: bool,
    precise_scroll: bool,
) -> bool {
    tick_is_fresh(tick_age, target_lead, hw_period, was_coasting && !precise_scroll)
}

/// Consecutive high-lead ticks (`target_lead >= hw_period / 2`) required before `TickAim`
/// returns from `NextRefresh` to `Current`, preventing microsecond drift or jitter across
/// `min_tick_lead` from oscillating the predicted scanout time.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub const AIM_RETURN_CONFIRM_TICKS: u8 = 4;

/// A resolved hardware display tick carrying both its unshifted hardware target (used for
/// spacing and `PresentDrain`) and its aimed scanout target (reported in `Opportunity::Tick` for
/// animation sampling and `rested` checks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickTarget {
    /// Unshifted hardware target timestamp (`CADisplayLink.targetTimestamp` / `output.hostTime`).
    pub raw: Instant,
    /// Predicted scanout target (`raw` or `raw + hw_period` when seen too close to `raw`).
    pub aim: Instant,
}

impl TickTarget {
    /// A tick whose aimed scanout equals its unshifted hardware target.
    #[inline]
    pub const fn exact(target: Instant) -> Self {
        Self {
            raw: target,
            aim: target,
        }
    }
}

/// Hysteretic aim mode choosing whether a tick's predicted scanout stays on its own refresh or
/// steps one refresh forward.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TickAim {
    /// Tick has enough lead for its own refresh (`offset = 0`).
    #[default]
    Current,
    /// Tick arrived too close to its own refresh (or too aged while still within one period);
    /// aim one refresh further on (`offset = hw_period`). `clean_ticks` counts consecutive fresh
    /// ticks with `target_lead >= hw_period / 2`.
    NextRefresh { clean_ticks: u8 },
}

/// Advances `state` with hysteresis and returns the aim offset from the tick's raw hardware
/// target, or `None` once the tick is at least a full refresh old while not `fresh`.
///
/// Enters `NextRefresh` whenever `!fresh` (e.g. `target_lead <= min_tick_lead`, `hw_period / 4`)
/// and returns to `Current` only after `AIM_RETURN_CONFIRM_TICKS` consecutive fresh ticks at or
/// above `hw_period / 2` lead (or immediately on a fresh high-lead tick when `rested` is true).
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn step_tick_aim(
    state: &mut TickAim,
    tick_age: Duration,
    target_lead: Duration,
    hw_period: Duration,
    fresh: bool,
    rested: bool,
) -> Option<Duration> {
    if hw_period.is_zero() || (!fresh && tick_age >= hw_period) {
        return None;
    }
    if !fresh {
        *state = TickAim::NextRefresh { clean_ticks: 0 };
        return Some(hw_period);
    }
    match *state {
        TickAim::Current => Some(Duration::ZERO),
        TickAim::NextRefresh { clean_ticks } => {
            if target_lead >= hw_period / 2 {
                let next = clean_ticks.saturating_add(1);
                if rested || next >= AIM_RETURN_CONFIRM_TICKS {
                    *state = TickAim::Current;
                    Some(Duration::ZERO)
                } else {
                    *state = TickAim::NextRefresh { clean_ticks: next };
                    Some(hw_period)
                }
            } else {
                *state = TickAim::NextRefresh { clean_ticks: 0 };
                Some(hw_period)
            }
        }
    }
}

/// What a tick still draws for, as an offset from its own target: its own refresh while it is
/// `fresh`, the refresh after when it was seen too late to make its own, or nothing once a newer
/// tick is due.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn tick_aim(tick_age: Duration, hw_period: Duration, fresh: bool) -> Option<Duration> {
    if fresh {
        Some(Duration::ZERO)
    } else {
        (tick_age < hw_period).then_some(hw_period)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn permits_paced_with_reason(
    last: Option<Instant>,
    last_raw_target: Option<Instant>,
    last_tick: Option<(Instant, Instant)>,
    tick: TickTarget,
    now: Instant,
    period: Duration,
    hw_period: Duration,
) -> Result<(), PacingSkip> {
    // Reject back-to-back burst submissions right after a very late present or idle restart
    // without halving 60 Hz to a 30 Hz cliff (or 120 Hz to 60 Hz) when a paced frame finishes
    // within its refresh budget (e.g. 15 ms at 60 Hz leaving 1.67 ms before the next tick, even
    // when a delayed display-link callback caused `presented(at)` to slightly pass `orig_target`).
    // `min_gap` always compares the unshifted hardware target (`tick.raw`) so an aim shift from
    // `TickAim` cannot reject a distinct refresh as `TargetGap`, while staleness checks
    // `tick.aim` so a late tick still within one period aiming at the next refresh is admitted.
    // `min_present_gap` (capped at 2 ms, scaling down as `period / 4` above 125 Hz) guards
    // against duplicate or burst fires immediately after an unpaced/urgent/overrun present.
    const MAX_MIN_PRESENT_GAP: Duration = Duration::from_millis(2);
    let min_present_gap = (period / 4).min(MAX_MIN_PRESENT_GAP);
    let min_gap = if period == hw_period {
        period * 3 / 4
    } else {
        period.saturating_sub(hw_period.min(period) / 4)
    };
    if now >= tick.aim {
        return Err(PacingSkip::Stale);
    }
    // For a paced tick whose work stayed within its refresh budget, space against its prior
    // unshifted hardware target (`orig_raw`) rather than a late `now`-shifted `last_target`.
    let spacing_target = last_tick
        .map(|(_, orig_raw)| orig_raw)
        .or(last_raw_target);
    if !spacing_target.is_none_or(|prev| tick.raw >= prev + min_gap) {
        return Err(PacingSkip::TargetGap);
    }
    let tick_advancing = last_tick.is_some_and(|(claimed_at, orig_raw)| {
        tick.raw >= orig_raw + min_gap && now.saturating_duration_since(claimed_at) >= min_gap
    });
    if !last.is_none_or(|last| {
        now.saturating_duration_since(last) > min_present_gap || (tick_advancing && now > last)
    }) {
        return Err(PacingSkip::SubmitGap);
    }
    Ok(())
}

fn permits_paced(
    last: Option<Instant>,
    last_target: Option<Instant>,
    target: Instant,
    now: Instant,
    period: Duration,
    hw_period: Duration,
) -> bool {
    permits_paced_with_reason(
        last,
        last_target,
        None,
        TickTarget::exact(target),
        now,
        period,
        hw_period,
    )
    .is_ok()
}

/// Whether the last frame has surely reached the display: its target has passed, and a whole
/// refresh has gone by since it was submitted, plus half of one for the GPU. Another frame then
/// can't queue behind it, so one at once costs no pacing: it shows at the next refresh.
pub fn rested(
    last: Option<Instant>,
    last_target: Option<Instant>,
    now: Instant,
    period: Duration,
) -> bool {
    last_target.is_none_or(|target| target <= now)
        && last.is_none_or(|last| now.saturating_duration_since(last) >= period * 3 / 2)
}

/// A link that is not actively driving frames (`Stopped` or `Coasting`) can decide whether a
/// quiet timer frame changes anything before bumping to `Active` whenever `rested` holds.
pub fn defers_start(
    state: LinkState,
    last: Option<Instant>,
    last_target: Option<Instant>,
    now: Instant,
    period: Duration,
) -> bool {
    !state.active() && rested(last, last_target, now, period)
}

/// How a surface's frames are paced, from its link's state (or the lack of one).
pub fn pacing_of(state: Option<LinkState>, failure: Option<i32>, moving: bool) -> Pacing {
    match (state, failure) {
        (Some(state), _) if state.active() => Pacing::DisplayLink,
        (None, Some(status)) => Pacing::Failed(status),
        _ if moving => Pacing::Unpaced,
        _ => Pacing::Idle,
    }
}

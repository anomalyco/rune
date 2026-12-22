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

/// What a tick still draws for, as an offset from its own target: its own refresh while it is
/// `fresh`, the refresh after when it was seen too late to make its own, or nothing once a newer
/// tick is due.
///
/// Dropping a late tick left nothing to draw on until the next one. On a display whose ticks all
/// arrive late every second refresh was then shown, during motion too, with the main thread idle:
/// the next tick is late as well, and `rested` lets it draw only because one was missed. Aimed a
/// refresh further on, each tick keeps its frame; the spacing rules still refuse a second frame for
/// the same refresh when the tick after comes on time.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn tick_aim(tick_age: Duration, hw_period: Duration, fresh: bool) -> Option<Duration> {
    if fresh {
        Some(Duration::ZERO)
    } else {
        (tick_age < hw_period).then_some(hw_period)
    }
}

pub(super) fn permits_paced_with_reason(
    last: Option<Instant>,
    last_target: Option<Instant>,
    last_tick: Option<(Instant, Instant)>,
    target: Instant,
    now: Instant,
    period: Duration,
    hw_period: Duration,
) -> Result<(), PacingSkip> {
    // Reject back-to-back burst submissions right after a very late present or idle restart
    // without halving 60 Hz to a 30 Hz cliff (or 120 Hz to 60 Hz) when a paced frame finishes
    // within its refresh budget (e.g. 15 ms at 60 Hz leaving 1.67 ms before the next tick, even
    // when a delayed display-link callback caused `presented(at)` to slightly pass `orig_target`).
    // `min_gap` on `target` enforces the refresh-rate cadence (including ambient/thermal caps),
    // while `min_present_gap` (capped at 2 ms, scaling down as `period / 4` above 125 Hz) guards
    // against duplicate or burst fires immediately after an unpaced/urgent/overrun present.
    const MAX_MIN_PRESENT_GAP: Duration = Duration::from_millis(2);
    let min_present_gap = (period / 4).min(MAX_MIN_PRESENT_GAP);
    let min_gap = if period == hw_period {
        period * 3 / 4
    } else {
        period.saturating_sub(hw_period.min(period) / 4)
    };
    if now >= target {
        return Err(PacingSkip::Stale);
    }
    // For a paced tick whose work stayed within its refresh budget, space against its prior
    // hardware target (`orig_target`) rather than a late `now`-shifted `last_target` so a delayed
    // callback (e.g. +6 ms offset + 15 ms work at 60 Hz submitting at 21 ms) still admits the
    // next 33.33 ms refresh instead of skipping against 21 + 12.5 ms.
    let spacing_target = last_tick
        .map(|(_, orig_target)| orig_target)
        .or(last_target);
    if !spacing_target.is_none_or(|prev| target >= prev + min_gap) {
        return Err(PacingSkip::TargetGap);
    }
    let tick_advancing = last_tick.is_some_and(|(claimed_at, orig_target)| {
        target >= orig_target + min_gap && now.saturating_duration_since(claimed_at) >= min_gap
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
    permits_paced_with_reason(last, last_target, None, target, now, period, hw_period).is_ok()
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

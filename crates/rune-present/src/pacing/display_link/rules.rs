//! Pure state machines (`LinkState`, `UrgentAdmission`, `ThermalState`) and refresh-cadence /
//! tick-freshness rules for macOS `DisplayLink`.

use std::time::Duration;

use crate::timing::surface_stats::Pacing;
use rune_core::machine::Effects;
use rune_core::time::Instant;

/// Low Power Mode caps frame pacing at 60 Hz on high-refresh displays (both built-in ProMotion
/// panels where CoreVideo still reports 120 Hz and external high-refresh displays).
pub const LOW_POWER_FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);
/// Unsteered frame cap under `ThermalState::Serious` (30 Hz: halves 60 Hz, quarters 120 Hz,
/// and paces 100 Hz external displays at 25 Hz).
pub const THERMAL_SERIOUS_AMBIENT_FRAME: Duration = Duration::from_nanos(1_000_000_000 / 30);
/// Steered frame cap under `ThermalState::Critical` (30 Hz).
pub const THERMAL_CRITICAL_STEERED_FRAME: Duration = Duration::from_nanos(1_000_000_000 / 30);
/// Unsteered frame cap under `ThermalState::Critical` (20 Hz: evenly divides 60, 100, and 120 Hz).
pub const THERMAL_CRITICAL_AMBIENT_FRAME: Duration = Duration::from_nanos(1_000_000_000 / 20);
/// How often an active display link re-polls macOS Low Power Mode and thermal state so long
/// continuous streams adapt mid-stream without stopping the link.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub const POWER_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// macOS thermal pressure levels (`NSProcessInfoThermalState`), kept platform-independent so
/// every pacing transition runs headless on every host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThermalState {
    /// Cool / normal operating temperature: no thermal cap.
    #[default]
    Nominal,
    /// Mild thermal pressure: user-steered motion stays at full display rate; unsteered motion
    /// caps at 60 Hz (`LOW_POWER_FRAME`).
    Fair,
    /// High thermal pressure (e.g. a fanless laptop under sustained GPU load): steered motion
    /// caps at 60 Hz and unsteered motion caps at 30 Hz.
    Serious,
    /// Critical thermal pressure: steered motion caps at 30 Hz and unsteered motion caps at 20 Hz.
    Critical,
}

impl ThermalState {
    /// Base cap applied to all frames (including user-steered motion) under this thermal state.
    pub fn steered_period(self) -> Option<Duration> {
        match self {
            Self::Nominal | Self::Fair => None,
            Self::Serious => Some(LOW_POWER_FRAME),
            Self::Critical => Some(THERMAL_CRITICAL_STEERED_FRAME),
        }
    }

    /// Cap applied to unsteered (ambient) frames under this thermal state.
    pub fn ambient_period(self) -> Option<Duration> {
        match self {
            Self::Nominal => None,
            Self::Fair => Some(LOW_POWER_FRAME),
            Self::Serious => Some(THERMAL_SERIOUS_AMBIENT_FRAME),
            Self::Critical => Some(THERMAL_CRITICAL_AMBIENT_FRAME),
        }
    }
}

/// Whether the display link should re-read macOS Low Power Mode and thermal state at `now`.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn power_poll_due(last_check: Option<Instant>, now: Instant) -> bool {
    last_check.is_none_or(|at| now.saturating_duration_since(at) >= POWER_POLL_INTERVAL)
}

pub use super::super::frame_cap::{STEERED_IDLE, SteeredRun};
pub use super::super::frame_cap::{Steering, SteeringEvent, step_steering};

/// How long a running display link coasts after a visible window settles idle before stopping.
/// Matches Chromium's `ExternalBeginFrameSourceMac` (`kMaxKeepAliveCount = 20`) and
/// `ImageTransportSurfaceOverlayMacEGL` (`kMaxKeepAliveCounter = 8`).
pub const KEEP_ALIVE: Duration = Duration::from_millis(150);
/// How long an active precise trackpad scroll (`PixelDelta` direct/momentum deltas) keeps the
/// `Coasting -> Active` tick-freshness window at the active cutoff if no `Ended` phase arrives.
pub const PRECISE_SCROLL_WINDOW: Duration = Duration::from_millis(100);
pub const KEEP_ALIVE_MIN_TICKS: u8 = 8;
pub const KEEP_ALIVE_MAX_TICKS: u8 = 30;

/// Number of idle ticks the link keeps running (~150 ms) before stopping: ~9 at 60 Hz, ~18 at
/// 120 Hz, ~30 at 240 Hz.
pub fn keep_alive_ticks(period: Duration) -> u8 {
    let period_ns = period.as_nanos();
    if period_ns == 0 {
        return KEEP_ALIVE_MAX_TICKS;
    }
    let ticks = (KEEP_ALIVE.as_nanos() + period_ns / 2) / period_ns;
    ticks.clamp(
        u128::from(KEEP_ALIVE_MIN_TICKS),
        u128::from(KEEP_ALIVE_MAX_TICKS),
    ) as u8
}

/// The display link's operating mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LinkState {
    /// CoreVideo's display link is stopped. No callbacks fire and no main-thread wakes arrive.
    #[default]
    Stopped,
    /// CoreVideo's display link is running and driving frames. Each tick wakes the main thread
    /// when no wake is already pending.
    Active,
    /// CoreVideo's display link stays running briefly after a visible frame settles idle so the
    /// next stream event (trackpad wheel delta, `NativeSurface` push) resumes without a cold
    /// `CVDisplayLinkStart`. Coasting ticks refresh the period and target without waking the main
    /// thread, drawing, or presenting; when `ticks_left` hits zero, one wake asks the main
    /// thread to stop the link (`CVDisplayLinkStop`, zero redraws).
    Coasting { ticks_left: u8 },
}

impl LinkState {
    /// Whether the display link actively drives redraws (false in `Coasting` and `Stopped`).
    pub fn active(self) -> bool {
        matches!(self, Self::Active)
    }

    /// Whether CoreVideo's underlying link is currently started (`Active` or `Coasting`).
    pub fn hardware_running(self) -> bool {
        !matches!(self, Self::Stopped)
    }
}

/// What happens to a display link's mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkEvent {
    /// A frame needs pacing (`DisplayLink::start` / `DisplayLink::next_frame`).
    Start,
    /// CoreVideo refused `CVDisplayLinkStart` after `LinkEffect::StartLink`.
    StartFailed,
    /// A visible window settled idle after presenting.
    Coast { period: Duration },
    /// One display tick fired while coasting.
    #[doc(hidden)]
    CoastTick,
    /// The main thread received a wake after coasting expired and checks whether to stop.
    StopIfExpired,
    /// Hard stop (occlusion, hide, minimize, missed frame/backoff, `Resized(0, 0)`, prewarm,
    /// device lost, or `Drop`).
    Stop,
}

/// What the caller carries out for a `LinkState` transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkEffect {
    /// Call `CVDisplayLinkStart`, recheck Low Power Mode, and arm active callback wakes.
    StartLink,
    /// Switch an already-running coasting link back to active callback wakes (no
    /// `CVDisplayLinkStart`).
    ResumeActive,
    /// Switch an already-running link to coasting for `ticks_left` ticks (no
    /// `CVDisplayLinkStop`, no redraws).
    ArmCoast { ticks_left: u8 },
    /// Send one main-thread wake so the host calls `StopIfExpired` (`CVDisplayLinkStop`, zero
    /// redraws).
    #[doc(hidden)]
    WakeToStop,
    /// Call `CVDisplayLinkStop` and clear callback state.
    StopLink,
}

/// Pure transition for `LinkState`.
pub fn step(state: &mut LinkState, event: LinkEvent) -> Effects<LinkEffect> {
    match (*state, event) {
        (LinkState::Stopped, LinkEvent::Start) => {
            *state = LinkState::Active;
            Effects::one(LinkEffect::StartLink)
        }
        (LinkState::Coasting { .. }, LinkEvent::Start) => {
            *state = LinkState::Active;
            Effects::one(LinkEffect::ResumeActive)
        }
        (LinkState::Active, LinkEvent::Start) => Effects::none(),
        (LinkState::Active, LinkEvent::StartFailed) => {
            *state = LinkState::Stopped;
            Effects::none()
        }
        (LinkState::Active | LinkState::Coasting { .. }, LinkEvent::Coast { period }) => {
            let ticks_left = keep_alive_ticks(period);
            *state = LinkState::Coasting { ticks_left };
            Effects::one(LinkEffect::ArmCoast { ticks_left })
        }
        (LinkState::Stopped, LinkEvent::Coast { .. }) => Effects::none(),
        (LinkState::Coasting { ticks_left }, LinkEvent::CoastTick) if ticks_left > 1 => {
            *state = LinkState::Coasting {
                ticks_left: ticks_left - 1,
            };
            Effects::none()
        }
        (LinkState::Coasting { ticks_left: 1 }, LinkEvent::CoastTick) => {
            *state = LinkState::Coasting { ticks_left: 0 };
            Effects::one(LinkEffect::WakeToStop)
        }
        (LinkState::Coasting { ticks_left: 0 }, LinkEvent::StopIfExpired) => {
            *state = LinkState::Stopped;
            Effects::one(LinkEffect::StopLink)
        }
        (LinkState::Active | LinkState::Coasting { .. }, LinkEvent::Stop) => {
            *state = LinkState::Stopped;
            Effects::one(LinkEffect::StopLink)
        }
        _ => Effects::none(),
    }
}

/// Whether a one-shot urgent frame admission is armed to bypass `Opportunity::Wait` once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UrgentAdmission {
    /// Normal display-link pacing applies.
    #[default]
    Idle,
    /// One urgent frame has been requested; duplicate requests coalesce here and the next frame
    /// claim or hard stop consumes it.
    Armed,
}

/// What happens to [`UrgentAdmission`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrgentEvent {
    /// An urgent wake or update asked for the next frame not to wait for a display tick.
    Request,
    /// A frame claim or hard stop consumed any pending one-shot admission.
    Consume,
}

/// What [`step_urgent`] authorizes on a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrgentEffect {
    /// Bypass `Opportunity::Wait` once for this claim by advancing `last_target` to `now`.
    AdmitOnce,
}

/// Pure transition for [`UrgentAdmission`].
pub fn step_urgent(state: &mut UrgentAdmission, event: UrgentEvent) -> Effects<UrgentEffect> {
    match (*state, event) {
        (UrgentAdmission::Idle | UrgentAdmission::Armed, UrgentEvent::Request) => {
            *state = UrgentAdmission::Armed;
            Effects::none()
        }
        (UrgentAdmission::Armed, UrgentEvent::Consume) => {
            *state = UrgentAdmission::Idle;
            Effects::one(UrgentEffect::AdmitOnce)
        }
        (UrgentAdmission::Idle, UrgentEvent::Consume) => Effects::none(),
    }
}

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
    let spacing_target = last_tick.map(|(_, orig_target)| orig_target).or(last_target);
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
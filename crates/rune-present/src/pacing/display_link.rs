//! Pure, clock-injected state machine and pacing rules for macOS `DisplayLink`.
//!
//! Kept free of CoreVideo / Objective-C so every transition and multi-second stream test runs
//! headless on every host with a deterministic clock.

use std::time::Duration;

use super::drain::{PresentDrain, TickDecision};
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

pub use super::frame_cap::{STEERED_IDLE, SteeredRun};
pub use super::frame_cap::{Steering, SteeringEvent, step_steering};

/// How long a running display link coasts after a visible window settles idle before stopping.
/// Matches Chromium's `ExternalBeginFrameSourceMac` (`kMaxKeepAliveCount = 20`) and
/// `ImageTransportSurfaceOverlayMacEGL` (`kMaxKeepAliveCounter = 8`).
pub const KEEP_ALIVE: Duration = Duration::from_millis(150);
/// How long an active precise trackpad scroll (`PixelDelta` direct/momentum deltas) keeps the
/// `Coasting -> Active` tick-freshness window at `hw_period / 2` if no `Ended` phase arrives.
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

/// Why a display-link tick was not admitted on [`DisplayLinkCore::claim_with_skip`].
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

/// Whether a CoreVideo tick that fired `tick_age` ago is still fresh enough to drive a frame
/// right now. While `LinkState::Coasting`, CoreVideo updates `target` on every vsync without
/// waking the main thread; because `output.hostTime` sits 1.4-2 refreshes ahead of `now`, an
/// input arriving 8-15 ms after a coasting tick still satisfies `now < target`. Drawing on
/// that stale tick submits out of phase with vsync, causing back-to-back double frames and
/// skipped next refreshes. Rejecting stale coasting ticks older than `hw_period / 4` (or active
/// ticks older than `hw_period / 2`) lets the already-resumed `Active` link lock cleanly onto
/// the upcoming vsync.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn tick_is_fresh(tick_age: Duration, hw_period: Duration, was_coasting: bool) -> bool {
    let limit = if was_coasting {
        hw_period / 4
    } else {
        hw_period / 2
    };
    tick_age <= limit
}

/// Like [`tick_is_fresh`], using the active `hw_period / 2` freshness window during active
/// precise trackpad scrolling (`PixelDelta` direct/momentum deltas) so `Coasting -> Active`
/// transitions between continuous scroll reports do not stall on the tighter `hw_period / 4`
/// idle coasting cutoff (2.08 ms at 120 Hz, 4.17 ms at 60 Hz) while still rejecting genuinely
/// stale late-refresh ticks and preserving zero-CPU idle coasting once scrolling ends.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn tick_is_fresh_for_scroll(
    tick_age: Duration,
    hw_period: Duration,
    was_coasting: bool,
    precise_scroll: bool,
) -> bool {
    tick_is_fresh(tick_age, hw_period, was_coasting && !precise_scroll)
}

fn permits_paced_with_reason(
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

/// Pure, clock-injected core of macOS display-link pacing.
#[derive(Clone, Debug)]
pub struct DisplayLinkCore {
    state: LinkState,
    last_present: Option<Instant>,
    last_target: Option<Instant>,
    /// Prior paced `Opportunity::Tick` identity `(claimed_at, orig_target)` tracked separately
    /// from late-submit `last_present` / bumped `last_target`; cleared on `Now`, `UrgentNow`,
    /// drain skip, hard `stop`, or a frame whose own work (`at - claimed_at`) reached `period`,
    /// and preserved across slight target overruns from delayed callback delivery and `Coasting`.
    last_tick: Option<(Instant, Instant)>,
    /// Active precise trackpad scroll window (`PixelDelta` direct/momentum deltas).
    precise_scroll_until: Option<Instant>,
    period: Duration,
    capped: bool,
    thermal: ThermalState,
    ambient_period: Option<Duration>,
    unfocused_period: Option<Duration>,
    focused: bool,
    steering: Steering,
    urgent: UrgentAdmission,
    drain: PresentDrain,
}

impl DisplayLinkCore {
    pub fn new(period: Duration) -> Self {
        Self {
            state: LinkState::Stopped,
            last_present: None,
            last_target: None,
            last_tick: None,
            precise_scroll_until: None,
            period,
            capped: false,
            thermal: ThermalState::Nominal,
            ambient_period: None,
            unfocused_period: None,
            focused: true,
            steering: Steering::Ambient,
            urgent: UrgentAdmission::Idle,
            drain: PresentDrain::new(),
        }
    }

    pub fn state(&self) -> LinkState {
        self.state
    }
    pub fn paced(&self) -> bool {
        self.state.active()
    }
    pub fn hardware_running(&self) -> bool {
        self.state.hardware_running()
    }
    pub fn hw_period(&self) -> Duration {
        self.period
    }

    pub fn frame_period(&self) -> Duration {
        let mut period = self.period;
        if self.capped {
            period = period.max(LOW_POWER_FRAME);
        }
        if let Some(thermal) = self.thermal.steered_period() {
            period = period.max(thermal);
        }
        period
    }

    /// Longest active pacing cap at `now` (Low Power Mode, thermal pressure, and—when
    /// unsteered—opt-in `ambient_period` and `unfocused_period`), or `None` when uncapped.
    pub fn cap_period_at(&self, now: Instant) -> Option<Duration> {
        let mut cap: Option<Duration> = None;
        let mut apply = |d: Duration| cap = Some(cap.map_or(d, |cur| cur.max(d)));
        if self.capped {
            apply(LOW_POWER_FRAME);
        }
        if let Some(thermal) = self.thermal.steered_period() {
            apply(thermal);
        }
        if !self.steering.is_steered(now) {
            if let Some(thermal) = self.thermal.ambient_period() {
                apply(thermal);
            }
            if let Some(ambient) = self.ambient_period {
                apply(ambient);
            }
            if !self.focused
                && let Some(unfocused) = self.unfocused_period
            {
                apply(unfocused);
            }
        }
        cap
    }

    /// Effective frame period at `now`: steered frames use [`Self::frame_period`], while
    /// unsteered frames compose monotonically with thermal ambient caps, opt-in
    /// `ambient_period`, and (when unfocused) opt-in `unfocused_period` so the lowest active
    /// rate (longest frame period) wins.
    pub fn frame_period_at(&self, now: Instant) -> Duration {
        self.cap_period_at(now)
            .map_or(self.period, |cap| self.period.max(cap))
    }

    pub fn refresh_hz(&self) -> f64 {
        1.0 / self.frame_period().as_secs_f64()
    }

    pub fn set_period(&mut self, period: Duration) {
        if !period.is_zero() {
            if self.period.abs_diff(period) > Duration::from_millis(1) {
                self.drain.reset_for_display();
            }
            self.period = period;
        }
    }

    pub fn set_capped(&mut self, capped: bool) {
        self.capped = capped;
    }

    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn set_thermal(&mut self, thermal: ThermalState) {
        self.thermal = thermal;
    }

    #[doc(hidden)]
    pub fn thermal(&self) -> ThermalState {
        self.thermal
    }

    pub fn set_ambient_period(&mut self, period: Option<Duration>) {
        self.ambient_period = period.filter(|p| !p.is_zero());
    }

    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn set_unfocused_period(&mut self, period: Option<Duration>) {
        self.unfocused_period = period.filter(|p| !p.is_zero());
    }

    /// Updates whether the window currently holds focus. Losing focus drops any stale steered
    /// run immediately so ambient, unfocused, and thermal caps take effect on the next tick;
    /// live pointer/wheel/touch input over an unfocused window still calls `note_input` and
    /// lifts the cap immediately.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        if !focused {
            let _ = step_steering(&mut self.steering, SteeringEvent::FocusLost);
        }
    }

    #[doc(hidden)]
    pub fn focused(&self) -> bool {
        self.focused
    }

    pub fn note_input(&mut self, at: Instant) {
        let _ = step_steering(&mut self.steering, SteeringEvent::Input { at });
    }

    /// Updates active precise trackpad scroll state (`PixelDelta` direct/momentum deltas) at `at`.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn note_precise_scroll(&mut self, at: Instant, active: bool) {
        self.precise_scroll_until = if active {
            Some(at + PRECISE_SCROLL_WINDOW)
        } else {
            None
        };
    }

    /// Whether a precise trackpad scroll gesture/momentum stream is active at `now`.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn is_precise_scrolling(&self, now: Instant) -> bool {
        self.precise_scroll_until.is_some_and(|until| now <= until)
    }

    #[doc(hidden)]
    pub fn steering(&self) -> Steering {
        self.steering
    }

    pub fn start(&mut self) -> Effects<LinkEffect> {
        step(&mut self.state, LinkEvent::Start)
    }

    pub fn start_failed(&mut self) {
        let _ = step(&mut self.state, LinkEvent::StartFailed);
    }

    pub fn coast(&mut self) -> Effects<LinkEffect> {
        // CoreVideo fires coasting ticks at the hardware refresh period, so compute the
        // ~150 ms budget from `self.period` even when an ambient or Low Power cap is active.
        step(
            &mut self.state,
            LinkEvent::Coast {
                period: self.period,
            },
        )
    }

    #[doc(hidden)]
    pub fn coast_tick(&mut self) -> Effects<LinkEffect> {
        step(&mut self.state, LinkEvent::CoastTick)
    }

    pub fn stop_if_expired(&mut self, callback_expired: bool) -> Effects<LinkEffect> {
        if callback_expired && matches!(self.state, LinkState::Coasting { .. }) {
            self.state = LinkState::Coasting { ticks_left: 0 };
        }
        step(&mut self.state, LinkEvent::StopIfExpired)
    }

    /// Arms one-shot urgent admission so the next `claim` may bypass `Opportunity::Wait`
    /// once by advancing `last_target` to `now`. Duplicate calls coalesce into one admission.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn admit_once(&mut self) {
        let _ = step_urgent(&mut self.urgent, UrgentEvent::Request);
    }

    /// Consumes any pending one-shot urgent admission, returning whether one was armed.
    pub fn take_urgent(&mut self) -> bool {
        !step_urgent(&mut self.urgent, UrgentEvent::Consume).is_empty()
    }

    /// Whether a one-shot urgent admission is currently armed.
    pub fn is_urgent(&self) -> bool {
        self.urgent == UrgentAdmission::Armed
    }

    pub fn stop(&mut self) -> Effects<LinkEffect> {
        let _ = self.take_urgent();
        self.last_tick = None;
        self.precise_scroll_until = None;
        self.drain.reset_queue();
        step(&mut self.state, LinkEvent::Stop)
    }

    pub fn note_submitted(&mut self, drawable_seq: u64, target: Instant, cpu_work: Duration) {
        self.drain
            .record_submitted(drawable_seq, target, cpu_work, self.period);
    }

    pub fn note_presented(&mut self, drawable_seq: u64, presented_at: Option<Instant>) {
        self.drain
            .record_presented(drawable_seq, presented_at, self.period);
    }

    pub fn note_transactional_frame(&mut self) {
        self.drain.cancel_pending_skip();
    }

    pub fn reset_drain(&mut self) {
        self.drain.reset_queue();
    }

    pub fn reset_display_drain(&mut self) {
        self.drain.reset_for_display();
    }

    #[doc(hidden)]
    pub fn drain(&self) -> &PresentDrain {
        &self.drain
    }

    pub fn claim(&mut self, tick: Option<Instant>, now: Instant) -> Opportunity {
        self.claim_with_skip(tick, false, now).0
    }

    /// Claims one display opportunity and attributes any rejected tick to a [`PacingSkip`] reason
    /// without allocating.
    pub fn claim_with_skip(
        &mut self,
        tick: Option<Instant>,
        stale_tick: bool,
        now: Instant,
    ) -> (Opportunity, Option<PacingSkip>) {
        let period = self.frame_period_at(now);
        let urgent = self.take_urgent();
        let (candidate, rejected_reason) = match tick {
            Some(target) => match permits_paced_with_reason(
                self.last_present,
                self.last_target,
                self.last_tick,
                target,
                now,
                period,
                self.period,
            ) {
                Ok(()) => (Opportunity::Tick(target), None),
                Err(reason) if rested(self.last_present, self.last_target, now, period) => {
                    (Opportunity::Now, Some(reason))
                }
                Err(reason) => (Opportunity::Wait, Some(reason)),
            },
            None if rested(self.last_present, self.last_target, now, period) => {
                (Opportunity::Now, None)
            }
            None => (Opportunity::Wait, stale_tick.then_some(PacingSkip::Stale)),
        };
        let (next, skip) = match candidate {
            Opportunity::Tick(target) => {
                let was_rested = rested(self.last_present, self.last_target, now, self.period);
                match self.drain.on_tick_opportunity(
                    self.last_target,
                    target,
                    self.period,
                    was_rested,
                    urgent,
                ) {
                    TickDecision::Draw => (Opportunity::Tick(target), None),
                    TickDecision::Skip => {
                        // Reserve this skipped vsync slot for the queued drawable draining out of
                        // CAMetalLayer's FIFO so a mid-refresh wake cannot slip Opportunity::Now
                        // into the gap before the next tick.
                        self.last_target = Some(target);
                        self.last_tick = None;
                        return (Opportunity::Wait, Some(PacingSkip::Drain));
                    }
                }
            }
            Opportunity::Now => {
                self.drain.on_gap();
                (Opportunity::Now, None)
            }
            Opportunity::Wait if urgent => (Opportunity::UrgentNow, None),
            Opportunity::Wait => (Opportunity::Wait, rejected_reason),
            Opportunity::UrgentNow => (Opportunity::UrgentNow, None),
        };
        match next {
            Opportunity::Tick(target) => {
                self.last_target = Some(target);
                self.last_tick = Some((now, target));
            }
            Opportunity::Now | Opportunity::UrgentNow => {
                self.last_target = Some(now);
                self.last_tick = None;
            }
            Opportunity::Wait => {}
        }
        (next, skip)
    }

    /// Re-admits a frame woken by a Metal GPU-slot completion before the next display-link tick.
    ///
    /// If a newer fresh tick has already arrived, normal [`Self::claim_with_skip`] runs on it.
    /// Otherwise, if the originally granted `retry_target` is still ahead and no intervening frame
    /// has advanced `last_target`, reuses that target without allowing duplicate submissions for
    /// the same refresh. If the contended attempt was immediate (`Now` / `UrgentNow`), re-admits
    /// once when `retry_urgent` or still `rested`.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn claim_slot_retry(
        &mut self,
        tick: Option<Instant>,
        stale_tick: bool,
        now: Instant,
        retry_target: Option<Instant>,
        retry_urgent: bool,
    ) -> (Opportunity, Option<PacingSkip>) {
        if tick.is_some() {
            let (opp, skip) = self.claim_with_skip(tick, stale_tick, now);
            if opp != Opportunity::Wait {
                return (opp, skip);
            }
        }
        if let Some(orig_target) = retry_target {
            if now < orig_target && self.last_target == Some(orig_target) {
                let _ = self.take_urgent();
                return (Opportunity::Tick(orig_target), None);
            }
        } else if retry_urgent && !self.is_urgent() {
            self.admit_once();
        }
        self.claim_with_skip(None, stale_tick, now)
    }

    pub fn defers_start(&self, now: Instant) -> bool {
        !self.is_urgent()
            && defers_start(
                self.state,
                self.last_present,
                self.last_target,
                now,
                self.frame_period_at(now),
            )
    }

    pub fn tick_after(&self, now: Instant) -> Instant {
        now + self.frame_period_at(now)
    }

    pub fn presented(&mut self, at: Instant) {
        let period = self.frame_period_at(at);
        // Only clear `last_tick` when the frame's own elapsed work reached `period`. A delayed
        // callback that finishes within its refresh budget (e.g. +6 ms offset + 15 ms work at
        // 60 Hz, or +4 ms offset + 7 ms work at 120 Hz) may pass `orig_target` while still
        // advancing cleanly onto the next distinct hardware refresh tick using `orig_target`.
        if let Some((claimed_at, _)) = self.last_tick
            && at.saturating_duration_since(claimed_at) >= period
        {
            self.last_tick = None;
        }
        self.last_present = Some(at);
        // A frame submitted after its target cannot scan out before `at`; advance `last_target`
        // for `rested()` and overrun/unpaced spacing so a stale tick cannot immediately stack a
        // second drawable behind a late frame.
        if let Some(target) = &mut self.last_target
            && at > *target
        {
            *target = at;
        }
        let _ = step_steering(&mut self.steering, SteeringEvent::Presented { at });
    }
}

#[cfg(test)]
#[path = "display_link_urgent_tests.rs"]
mod urgent_tests;

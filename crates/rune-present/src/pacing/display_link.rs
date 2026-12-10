//! Pure, clock-injected state machine and pacing rules for macOS `DisplayLink`.
//!
//! Kept free of CoreVideo / Objective-C so every transition and multi-second stream test runs
//! headless on every host with a deterministic clock.

use std::time::Duration;

use super::drain::{DrainPhase, PresentDrain, TickDecision};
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

fn permits_paced(
    last: Option<Instant>,
    last_target: Option<Instant>,
    target: Instant,
    now: Instant,
    period: Duration,
    hw_period: Duration,
) -> bool {
    // Reject back-to-back burst submissions right after a very late present or idle restart
    // without halving 60 Hz to a 30 Hz cliff when a frame takes 13-14.5 ms (> 75% of 16.67 ms).
    // CoreVideo's `output.hostTime` is ~1.4-2 refreshes ahead of `now`, so an on-time tick for
    // the next refresh arrives while `last_target` is still in the future. `min_gap` on `target`
    // enforces the refresh-rate cadence (including ambient/thermal caps), while `min_present_gap`
    // (capped at 2 ms, scaling down as `period / 4` above 125 Hz) guards only against duplicate
    // or burst fires immediately after a present.
    const MAX_MIN_PRESENT_GAP: Duration = Duration::from_millis(2);
    let min_present_gap = (period / 4).min(MAX_MIN_PRESENT_GAP);
    let min_gap = if period == hw_period {
        period * 3 / 4
    } else {
        period.saturating_sub(hw_period.min(period) / 4)
    };
    now < target
        && last_target.is_none_or(|last| target >= last + min_gap)
        && last.is_none_or(|last| now.saturating_duration_since(last) > min_present_gap)
}

fn opportunity_paced(
    tick: Option<Instant>,
    last: Option<Instant>,
    last_target: Option<Instant>,
    now: Instant,
    period: Duration,
    hw_period: Duration,
) -> Opportunity {
    match tick {
        Some(target) if permits_paced(last, last_target, target, now, period, hw_period) => {
            Opportunity::Tick(target)
        }
        _ if rested(last, last_target, now, period) => Opportunity::Now,
        _ => Opportunity::Wait,
    }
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

/// Saved pre-claim pacing state returned by [`DisplayLinkCore::claim_with_rollback`] so an
/// unchanged quiet display tick can release its tentative vsync slot without presenting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaimRollback {
    last_target: Option<Instant>,
    urgent: UrgentAdmission,
    drain_phase: DrainPhase,
}

/// Pure, clock-injected core of macOS display-link pacing.
#[derive(Clone, Debug)]
pub struct DisplayLinkCore {
    state: LinkState,
    last_present: Option<Instant>,
    last_target: Option<Instant>,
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

    /// Snapshot of pre-claim pacing state so an unchanged quiet `DisplayTick` can roll back a
    /// tentative claim without consuming the vsync slot or advancing `last_target`.
    pub fn claim_with_rollback(
        &mut self,
        tick: Option<Instant>,
        now: Instant,
    ) -> (Opportunity, ClaimRollback) {
        let rollback = ClaimRollback {
            last_target: self.last_target,
            urgent: self.urgent,
            drain_phase: self.drain.phase(),
        };
        let opp = self.claim(tick, now);
        (opp, rollback)
    }

    /// Restores pacing state after an unchanged quiet `DisplayTick` declined to acquire or
    /// present a drawable, so a real input arriving later in the same refresh interval can still
    /// claim this vsync slot.
    pub fn unclaim(&mut self, rollback: ClaimRollback) {
        self.last_target = rollback.last_target;
        self.urgent = rollback.urgent;
        self.drain.restore_phase(rollback.drain_phase);
    }

    pub fn claim(&mut self, tick: Option<Instant>, now: Instant) -> Opportunity {
        let period = self.frame_period_at(now);
        let urgent = self.take_urgent();
        let next = match opportunity_paced(
            tick,
            self.last_present,
            self.last_target,
            now,
            period,
            self.period,
        ) {
            Opportunity::Tick(target) => {
                let was_rested = rested(self.last_present, self.last_target, now, self.period);
                match self.drain.on_tick_opportunity(
                    self.last_target,
                    target,
                    self.period,
                    was_rested,
                    urgent,
                ) {
                    TickDecision::Draw => Opportunity::Tick(target),
                    TickDecision::Skip => {
                        // Reserve this skipped vsync slot for the queued drawable draining out of
                        // CAMetalLayer's FIFO so a mid-refresh wake cannot slip Opportunity::Now
                        // into the gap before the next tick.
                        self.last_target = Some(target);
                        return Opportunity::Wait;
                    }
                }
            }
            Opportunity::Now => {
                self.drain.on_gap();
                Opportunity::Now
            }
            Opportunity::Wait if urgent => Opportunity::UrgentNow,
            other => other,
        };
        match next {
            Opportunity::Tick(target) => self.last_target = Some(target),
            Opportunity::Now | Opportunity::UrgentNow => self.last_target = Some(now),
            Opportunity::Wait => {}
        }
        next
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
        self.last_present = Some(at);
        // A frame submitted after its target cannot scan out before `at`; advance `last_target`
        // so a stale tick cannot immediately stack a second drawable behind a late frame.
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

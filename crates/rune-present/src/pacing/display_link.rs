//! Pure, clock-injected state machine and pacing rules for macOS `DisplayLink`.
//!
//! Kept free of CoreVideo / Objective-C so every transition and multi-second stream test runs
//! headless on every host with a deterministic clock.

mod machine;
mod rules;

use std::time::Duration;

use super::drain::{DrainPhase, PresentDrain, TickDecision};
use rune_core::machine::Effects;
use rune_core::time::Instant;

pub use super::frame_cap::{STEERED_IDLE, SteeredRun};
pub use super::frame_cap::{Steering, SteeringEvent, step_steering};
pub use machine::{
    KEEP_ALIVE, KEEP_ALIVE_MAX_TICKS, KEEP_ALIVE_MIN_TICKS, LOW_POWER_FRAME, LinkEffect, LinkEvent,
    LinkState, POWER_POLL_INTERVAL, PRECISE_SCROLL_WINDOW, THERMAL_CRITICAL_AMBIENT_FRAME,
    THERMAL_CRITICAL_STEERED_FRAME, THERMAL_SERIOUS_AMBIENT_FRAME, ThermalState, UrgentAdmission,
    UrgentEffect, UrgentEvent, keep_alive_ticks, power_poll_due, step, step_urgent,
};
pub use rules::{
    AIM_RETURN_CONFIRM_TICKS, Opportunity, PacingSkip, TickAim, TickTarget, defers_start,
    min_tick_lead, pacing_of, rested, step_tick_aim, tick_aim, tick_is_fresh,
    tick_is_fresh_for_scroll,
};
#[doc(hidden)]
pub use rules::{opportunity, permits};

/// Saved pre-claim pacing state returned by [`DisplayLinkCore::rollback_snapshot`] /
/// [`DisplayLinkCore::claim_with_rollback`] so an unchanged quiet display tick can release its
/// tentative vsync slot without presenting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaimRollback {
    last_target: Option<Instant>,
    last_raw_target: Option<Instant>,
    last_tick: Option<(Instant, Instant)>,
    last_claimed_raw: Option<(Instant, Instant)>,
    aim: TickAim,
    urgent: UrgentAdmission,
    drain_phase: DrainPhase,
}

/// Pure, clock-injected core of macOS display-link pacing.
#[derive(Clone, Debug)]
pub struct DisplayLinkCore {
    state: LinkState,
    last_present: Option<Instant>,
    last_target: Option<Instant>,
    /// Unshifted hardware target of the most recent tick claim (or `now` on `Now` / `UrgentNow`,
    /// bumped to `at` on CPU overrun `>= period`), used by spacing and `PresentDrain` so `TickAim`
    /// shifts never drop a tick or look like extra latency.
    last_raw_target: Option<Instant>,
    /// Prior paced `Opportunity::Tick` identity `(claimed_at, orig_raw)` tracked separately from
    /// late-submit `last_present` / bumped `last_target`; cleared on `Now`, `UrgentNow`, drain
    /// skip, hard `stop`, or a frame whose own work (`at - claimed_at`) reached `period`, and
    /// preserved across slight target overruns from delayed callback delivery and `Coasting`.
    last_tick: Option<(Instant, Instant)>,
    /// `(aim, raw)` of the most recent `Opportunity::Tick` claim so `note_submitted` records the
    /// unshifted hardware target even when `aim` was shifted one refresh forward.
    last_claimed_raw: Option<(Instant, Instant)>,
    /// Hysteretic aim mode for mapping a hardware tick's raw target to its predicted scanout.
    aim: TickAim,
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
            last_raw_target: None,
            last_tick: None,
            last_claimed_raw: None,
            aim: TickAim::Current,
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

    fn base_cap(&self) -> Option<Duration> {
        let mut cap = self.capped.then_some(LOW_POWER_FRAME);
        if let Some(thermal) = self.thermal.steered_period() {
            cap = Some(cap.map_or(thermal, |cur| cur.max(thermal)));
        }
        cap
    }

    pub fn frame_period(&self) -> Duration {
        self.base_cap()
            .map_or(self.period, |cap| self.period.max(cap))
    }

    /// Longest active pacing cap at `now` (Low Power Mode, thermal pressure, and—when
    /// unsteered—opt-in `ambient_period` and `unfocused_period`), or `None` when uncapped.
    pub fn cap_period_at(&self, now: Instant) -> Option<Duration> {
        let mut cap = self.base_cap();
        let mut apply = |d: Duration| cap = Some(cap.map_or(d, |cur| cur.max(d)));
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
                self.aim = TickAim::Current;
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

    /// Pauses an active or coasting link immediately (`LinkEvent::CoastImmediate`) for backends
    /// whose hardware link pauses and resumes synchronously on the main run loop (macOS 14+
    /// `CADisplayLink`), preserving pacing history (`last_tick`, `precise_scroll_until`, `drain`,
    /// `urgent`) without arming `KEEP_ALIVE` coasting ticks.
    pub fn coast_immediate(&mut self) -> Effects<LinkEffect> {
        step(&mut self.state, LinkEvent::CoastImmediate)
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
        self.last_claimed_raw = None;
        self.precise_scroll_until = None;
        self.drain.reset_queue();
        step(&mut self.state, LinkEvent::Stop)
    }

    pub fn note_submitted(&mut self, drawable_seq: u64, target: Instant, cpu_work: Duration) {
        let drain_target = match self.last_claimed_raw {
            Some((aim, raw)) if aim == target => raw,
            _ => target,
        };
        self.drain
            .record_submitted(drawable_seq, drain_target, cpu_work, self.period);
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
        self.aim = TickAim::Current;
    }

    /// Advances the hysteretic [`TickAim`] state for a resolved tick and returns its aim offset.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn aim_tick(
        &mut self,
        tick_age: Duration,
        target_lead: Duration,
        fresh: bool,
        now: Instant,
    ) -> Option<Duration> {
        let was_rested = rested(self.last_present, self.last_target, now, self.period);
        step_tick_aim(
            &mut self.aim,
            tick_age,
            target_lead,
            self.period,
            fresh,
            was_rested,
        )
    }

    #[doc(hidden)]
    pub fn drain(&self) -> &PresentDrain {
        &self.drain
    }

    /// Snapshots pre-claim pacing state before a tentative claim.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn rollback_snapshot(&self) -> ClaimRollback {
        ClaimRollback {
            last_target: self.last_target,
            last_raw_target: self.last_raw_target,
            last_tick: self.last_tick,
            last_claimed_raw: self.last_claimed_raw,
            aim: self.aim,
            urgent: self.urgent,
            drain_phase: self.drain.phase(),
        }
    }

    /// Restores only the hysteretic [`TickAim`] mode after a duplicate or burst tick was rejected.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn restore_aim(&mut self, rollback: ClaimRollback) {
        self.aim = rollback.aim;
    }

    /// Snapshot of pre-claim pacing state so an unchanged quiet `DisplayTick` can roll back a
    /// tentative claim without consuming the vsync slot or advancing `last_target`.
    pub fn claim_with_rollback(
        &mut self,
        tick: Option<Instant>,
        now: Instant,
    ) -> (Opportunity, ClaimRollback) {
        let rollback = self.rollback_snapshot();
        let opp = self.claim(tick, now);
        (opp, rollback)
    }

    /// Restores pacing state after an unchanged quiet `DisplayTick` declined to acquire or
    /// present a drawable, so a real input arriving later in the same refresh interval can still
    /// claim this vsync slot.
    pub fn unclaim(&mut self, rollback: ClaimRollback) {
        self.last_target = rollback.last_target;
        self.last_raw_target = rollback.last_raw_target;
        self.last_tick = rollback.last_tick;
        self.last_claimed_raw = rollback.last_claimed_raw;
        self.aim = rollback.aim;
        self.urgent = rollback.urgent;
        self.drain.restore_phase(rollback.drain_phase);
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
        self.claim_tick_with_skip(tick.map(TickTarget::exact), stale_tick, now)
    }

    /// Like [`Self::claim_with_skip`], separating the unshifted hardware target (used for spacing
    /// and `PresentDrain`) from the aimed scanout target returned in `Opportunity::Tick`.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn claim_tick_with_skip(
        &mut self,
        tick: Option<TickTarget>,
        stale_tick: bool,
        now: Instant,
    ) -> (Opportunity, Option<PacingSkip>) {
        let period = self.frame_period_at(now);
        let urgent = self.take_urgent();
        let (candidate, rejected_reason) = match tick {
            Some(resolved) => match rules::permits_paced_with_reason(
                self.last_present,
                self.last_raw_target,
                self.last_tick,
                resolved,
                now,
                period,
                self.period,
            ) {
                Ok(()) => (Opportunity::Tick(resolved.aim), None),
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
            Opportunity::Tick(aim) => {
                let raw = tick.map_or(aim, |resolved| resolved.raw);
                let was_rested = rested(self.last_present, self.last_target, now, self.period);
                match self.drain.on_tick_opportunity(
                    self.last_raw_target,
                    raw,
                    self.period,
                    was_rested,
                    urgent,
                ) {
                    TickDecision::Draw => (Opportunity::Tick(aim), None),
                    TickDecision::Skip => {
                        // Reserve the unshifted slot for spacing, and hold `last_target` past
                        // this skipped refresh (even on tight-lead displays where `raw` passes a
                        // few ms after `now`) so a mid-refresh wake cannot slip `Opportunity::Now`
                        // in before the next tick.
                        self.last_raw_target = Some(raw);
                        self.last_target = Some(aim.max(now + self.period));
                        self.last_tick = None;
                        self.last_claimed_raw = None;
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
            Opportunity::Tick(aim) => {
                let raw = tick.map_or(aim, |resolved| resolved.raw);
                self.last_raw_target = Some(raw);
                self.last_target = Some(aim);
                self.last_tick = Some((now, raw));
                self.last_claimed_raw = Some((aim, raw));
            }
            Opportunity::Now | Opportunity::UrgentNow => {
                self.last_raw_target = Some(now);
                self.last_target = Some(now);
                self.last_tick = None;
                self.last_claimed_raw = None;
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
        self.claim_tick_slot_retry(
            tick.map(TickTarget::exact),
            stale_tick,
            now,
            retry_target,
            retry_urgent,
        )
    }

    /// Like [`Self::claim_slot_retry`], taking a separated [`TickTarget`].
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub fn claim_tick_slot_retry(
        &mut self,
        tick: Option<TickTarget>,
        stale_tick: bool,
        now: Instant,
        retry_target: Option<Instant>,
        retry_urgent: bool,
    ) -> (Opportunity, Option<PacingSkip>) {
        if tick.is_some() {
            let (opp, skip) = self.claim_tick_with_skip(tick, stale_tick, now);
            if opp != Opportunity::Wait {
                return (opp, skip);
            }
        }
        if let Some(orig_target) = retry_target {
            if now < orig_target && self.last_target == Some(orig_target) {
                let _ = self.take_urgent();
                return (Opportunity::Tick(orig_target), None);
            }
            if !retry_urgent && !self.is_urgent() {
                return (Opportunity::Wait, stale_tick.then_some(PacingSkip::Stale));
            }
        }
        if retry_urgent && !self.is_urgent() {
            self.admit_once();
        }
        self.claim_tick_with_skip(None, stale_tick, now)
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
        // 60 Hz, or +4 ms offset + 7 ms work at 120 Hz) may pass `orig_raw` while still advancing
        // cleanly onto the next distinct hardware refresh tick using `orig_raw`.
        if let Some((claimed_at, _)) = self.last_tick
            && at.saturating_duration_since(claimed_at) >= period
        {
            self.last_tick = None;
        }
        self.last_present = Some(at);
        // A frame submitted after its target cannot scan out before `at`; advance `last_target`
        // for `rested()` and (once the frame overran `period`) `last_raw_target` for overrun
        // spacing so a stale tick cannot immediately stack a second drawable behind a late frame.
        if let Some(target) = &mut self.last_target
            && at > *target
        {
            *target = at;
        }
        if self.last_tick.is_none()
            && let Some(raw) = &mut self.last_raw_target
            && at > *raw
        {
            *raw = at;
        }
        let _ = step_steering(&mut self.steering, SteeringEvent::Presented { at });
    }
}

#[cfg(test)]
#[path = "display_link_urgent_tests.rs"]
mod urgent_tests;

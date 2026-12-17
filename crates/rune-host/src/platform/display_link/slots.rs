//! Display-link slot updates, frame admission, and transitions between active and idle pacing.

use std::sync::Arc;
use std::time::Duration;

use winit::window::Window;

use super::backend::{NativeBackend, resolve_tick};
use super::stats::duration_us_u32;
use super::{DisplayLink, LastClaim, Opportunity};
use crate::platform::display_link_machine::{
    LinkEffect, PROMOTION_WATCHDOG_DEGRADED_PERIOD_NS, PROMOTION_WATCHDOG_DEGRADED_TICKS,
    PromotionWatchdog, PromotionWatchdogEffect, PromotionWatchdogEvent, power_poll_due,
    step_promotion_watchdog,
};
use crate::platform::promotion::{ProMotionWatchdog, ca_actual_period_ns};
use crate::time::Instant;

impl DisplayLink {
    /// Updates the display binding on move/resize/scale changes, or rebuilds if a sleep/wake or
    /// screen-parameter notification marked the link stale. Clears `*slot` on failure.
    #[doc(hidden)] pub fn update_slot(slot: &mut Option<Self>, window: &Window) {
        let Some(pacing) = slot.as_mut() else {
            return;
        };
        pacing.update_display(window);
        if pacing.is_broken() {
            *slot = None;
        }
    }

    /// Unconditionally rebuilds an existing link on uncover / `WindowEvent::Occluded(false)` (even
    /// when `CGDirectDisplayID` and `NSView*` are unchanged), or creates a new link if missing.
    #[doc(hidden)] pub fn rebuild_or_create_slot(
        slot: &mut Option<Self>,
        window: &Window,
        wake: &crate::runtime::Waker,
        configure: impl FnOnce(Self) -> Self,
    ) {
        if let Some(pacing) = slot.as_mut() {
            if !pacing.rebuild(window) {
                *slot = None;
            }
        } else {
            *slot = Self::new(window, Arc::clone(wake)).map(configure);
        }
    }

    /// Rebuilds the link if a sleep/wake or screen-parameter notification marked it stale. Clears
    /// `*slot` on failure and returns `true` when a previously active link broke so the host draws
    /// a fallback turn and arms `TIMER_FRAME` backoff.
    #[doc(hidden)] pub fn refresh_stale_slot(slot: &mut Option<Self>, window: &Window) -> bool {
        let Some(pacing) = slot.as_mut() else {
            return false;
        };
        if !pacing.wake_signal.take_stale() {
            return false;
        }
        let was_active = pacing.core.paced();
        if !pacing.rebuild(window) {
            *slot = None;
            return was_active;
        }
        false
    }

    /// Refreshes if stale, invokes `before_claim`, claims the next display opportunity, and clears
    /// `*slot` to `None` if `CVDisplayLinkStart` fails so `DisplayLink::retry` recovers it.
    #[doc(hidden)] pub fn next_frame_slot(
        slot: &mut Option<Self>,
        window: &Window,
        before_claim: impl FnOnce(&mut Self),
    ) -> Opportunity {
        Self::next_frame_slot_with_retry(slot, window, None, before_claim)
    }

    /// Like [`Self::next_frame_slot`], also supporting re-admission of a contended GPU-slot retry
    /// woken by `MetalSurface`'s off-thread completion callback before the next display-link tick.
    #[doc(hidden)] pub fn next_frame_slot_with_retry(
        slot: &mut Option<Self>,
        window: &Window,
        slot_retry: Option<(Option<Instant>, bool)>,
        before_claim: impl FnOnce(&mut Self),
    ) -> Opportunity {
        let Some(pacing) = slot.as_mut() else {
            return Opportunity::Now;
        };
        if pacing.wake_signal.take_stale() && !pacing.rebuild(window) {
            *slot = None;
            return Opportunity::Now;
        }
        before_claim(pacing);
        let (opp, rebuild_link) = pacing.next_frame_with_retry(slot_retry);
        if pacing.is_broken() {
            *slot = None;
            return Opportunity::Now;
        }
        if rebuild_link {
            pacing.stats.record_watchdog_rebuild();
            let rebuild_ok = pacing.rebuild_inner(window, false);
            if !rebuild_ok {
                let _ = pacing.core.take_urgent();
                *slot = None;
            }
            return resolve_watchdog_rebuild_opportunity(opp, rebuild_ok);
        }
        opp
    }

    /// Starts a previously deferred quiet-timer frame's link, clearing `*slot` on failure.
    #[doc(hidden)] pub fn start_deferred_slot(slot: &mut Option<Self>, window: &Window) {
        let _ = Self::next_frame_slot(slot, window, |_| {});
    }

    /// Refreshes if stale and starts/resumes the link, clearing `*slot` on failure.
    #[doc(hidden)] pub fn start_slot(slot: &mut Option<Self>, window: &Window) -> bool {
        let Some(pacing) = slot.as_mut() else {
            return false;
        };
        if pacing.wake_signal.take_stale() && !pacing.rebuild(window) {
            *slot = None;
            return false;
        }
        if pacing.start() {
            true
        } else {
            if pacing.is_broken() {
                *slot = None;
            }
            false
        }
    }

    /// Starts or resumes the link into `Active`; false if Core Video refused `CVDisplayLinkStart`
    /// or this handle is already broken/detached.
    #[doc(hidden)] pub fn start(&mut self) -> bool {
        if !self.attachment.is_attached() {
            return false;
        }
        self.sync_period();
        for effect in self.core.start() {
            match effect {
                LinkEffect::StartLink => {
                    self.ca_phase_shift = false;
                    match self.backend.as_ref().map(NativeBackend::is_ca) {
                        Some(true) => {
                            self.callback.arm_active();
                            // Refresh power/thermal (when due) and sync CAFrameRateRange BEFORE
                            // unpausing so the very first tick fires at the right cadence.
                            let now = crate::time::now();
                            if power_poll_due(self.last_power_check, now) {
                                self.refresh_power_state(now);
                            } else {
                                self.sync_promotion(now);
                            }
                            self.prev_watchdog_tick = None;
                            if let Some(backend) = &mut self.backend {
                                backend.unpause_ca();
                            }
                            self.wake_signal.set_hw_running(true);
                            self.wake_signal.set_active(true);
                        }
                        Some(false) => {
                            self.callback.arm_active();
                            let status = self
                                .backend
                                .as_ref()
                                .and_then(NativeBackend::start_cv)
                                .unwrap_or(-1);
                            if status != 0 {
                                self.record_attachment_failure("start", status);
                                return false;
                            }
                            self.wake_signal.set_hw_running(true);
                            self.wake_signal.set_active(true);
                            self.refresh_power_state(crate::time::now());
                        }
                        None => {
                            self.record_attachment_failure("start", -1);
                            return false;
                        }
                    }
                }
                LinkEffect::ResumeActive => {
                    self.callback.arm_active();
                    self.wake_signal.set_active(true);
                    self.sync_promotion(crate::time::now());
                }
                LinkEffect::ArmCoast { .. } | LinkEffect::StopLink | LinkEffect::WakeToStop => {}
            }
        }
        true
    }

    /// Arms one-shot urgent admission so the next frame may bypass `Opportunity::Wait` once.
    /// Duplicate calls before the next frame coalesce into a single admission.
    #[doc(hidden)] pub fn admit_once(&mut self) {
        self.core.admit_once();
    }

    /// Consumes any pending one-shot urgent admission when a frame draws without `next_frame`.
    #[doc(hidden)] pub fn consume_urgent(&mut self) {
        let _ = self.core.take_urgent();
    }

    /// Whether a one-shot urgent admission is currently armed.
    #[doc(hidden)] pub fn is_urgent(&self) -> bool {
        self.core.is_urgent()
    }

    /// Claims one display opportunity: a tick and its target presentation time, or at once
    /// when the surface has rested (`rested`) or one-shot urgent admission bypassed `Wait`.
    /// Consume before rendering so a tick arriving during rendering can queue the next opportunity.
    fn observe_promotion_watchdog(
        &mut self,
        now: Instant,
        raw_target: u64,
        raw_fired: u64,
        consumed: Option<(u64, u64)>,
    ) -> bool {
        let Some((seq, _)) = consumed else {
            return false;
        };
        if !self.backend.as_ref().is_some_and(NativeBackend::is_ca) {
            return false;
        }
        let tick_secs = if raw_target != 0 {
            f64::from_bits(raw_target)
        } else if raw_fired != 0 {
            f64::from_bits(raw_fired)
        } else {
            return false;
        };
        if !tick_secs.is_finite() || tick_secs <= 0.0 {
            return false;
        }
        let Some((prev_seq, prev_secs)) = self.prev_watchdog_tick else {
            self.prev_watchdog_tick = Some((seq, tick_secs));
            return false;
        };
        if seq <= prev_seq {
            return false;
        }
        let callbacks = (seq - prev_seq) / 2;
        self.prev_watchdog_tick = Some((seq, tick_secs));
        let Some(actual_period_ns) = ca_actual_period_ns(prev_secs, tick_secs, callbacks) else {
            return false;
        };
        // Before a degraded tick can trigger `RebuildLink`, refresh Low Power Mode and thermal
        // state so a system power transition within the last second never causes a false rebuild.
        if actual_period_ns >= PROMOTION_WATCHDOG_DEGRADED_PERIOD_NS
            && matches!(
                self.watchdog,
                PromotionWatchdog::Observing { degraded_ticks, .. }
                    if degraded_ticks.saturating_add(1) >= PROMOTION_WATCHDOG_DEGRADED_TICKS
            )
        {
            self.refresh_power_state(now);
        }
        let now_ns = self.watchdog_now_ns(now);
        let link_state = self.core.state();
        let focused = self.focus_tracked && self.core.focused();
        let capped = self.core.capped();
        let thermal = self.core.thermal();
        let has_active_cap = self.core.cap_period_at(now).is_some();
        let screen_max_hz = self.screen_max_hz;
        let effect = step_promotion_watchdog(
            &mut self.watchdog,
            PromotionWatchdogEvent::Tick {
                actual_period_ns,
                now_ns,
                link_state,
                focused,
                capped,
                thermal,
                has_active_cap,
                screen_max_hz,
            },
        );
        effect == PromotionWatchdogEffect::RebuildLink
    }

    fn next_frame_with_retry(
        &mut self,
        slot_retry: Option<(Option<Instant>, bool)>,
    ) -> (Opportunity, bool) {
        self.last_claim = None;
        let was_coasting = !self.core.paced();
        let had_slot_retry = slot_retry.is_some();
        if !self.start() {
            self.last_tick_interval = None;
            let _ = self.core.take_urgent();
            self.stats.record_claim(
                Opportunity::Now,
                None,
                had_slot_retry,
                crate::frame::stage::obs_active(),
            );
            return (Opportunity::Now, false);
        }
        let (raw_target, raw_fired, consumed) = self.callback.take_target_seq();
        let actual_period_ns = consumed
            .is_some()
            .then(|| self.callback.take_actual_period_ns())
            .flatten();
        let target_lagged = consumed.is_some() && self.callback.take_target_lagged();
        let reclaimed_interval = self.unclaimed_tick_interval.take();
        let claimed_interval = if let Some((seq, _)) = consumed {
            actual_period_ns
                .map(Duration::from_nanos)
                .or_else(|| reclaimed_interval.and_then(|(s, d)| (s == seq).then_some(d)))
        } else {
            self.unclaimed_tick_interval = reclaimed_interval;
            None
        };
        let now = crate::time::now();
        if power_poll_due(self.last_power_check, now) {
            self.refresh_power_state(now);
        }
        self.sync_period();
        let precise_scroll = self.core.is_precise_scrolling(now);
        let hw_period = self.core.hw_period();
        let prev_phase_shift = self.ca_phase_shift;
        let resolved = resolve_tick(
            self.backend.as_ref(),
            now,
            raw_target,
            raw_fired,
            self.callback.host_frequency,
            hw_period,
            was_coasting,
            precise_scroll,
            &mut self.ca_phase_shift,
        );
        if raw_target != 0 {
            self.stats.record_tick_sample(
                resolved.phase_shifted,
                resolved.tick_age_us,
                resolved.raw_lead_us,
                claimed_interval.map(duration_us_u32),
            );
        }
        let rollback = self.core.rollback_snapshot();
        let (opportunity, skip) = match slot_retry {
            Some((retry_target, retry_urgent)) => self.core.claim_slot_retry(
                resolved.target,
                resolved.stale,
                now,
                retry_target,
                retry_urgent,
            ),
            None => self
                .core
                .claim_with_skip(resolved.target, resolved.stale, now),
        };
        self.stats.record_claim(
            opportunity,
            skip,
            had_slot_retry,
            crate::frame::stage::obs_active(),
        );
        let (watchdog_cpu_work, consumed_cpu_work) = if consumed.is_some() {
            take_watchdog_cpu_work(&mut self.last_cpu_work, opportunity)
        } else {
            (None, None)
        };
        if let Some(claimed_target) = opportunity.target() {
            self.last_claim = Some(LastClaim {
                rollback,
                consumed,
                claimed_interval,
                ca_phase_shift: prev_phase_shift,
                consumed_cpu_work,
            });
            if claimed_target.is_some() {
                if consumed.is_some() {
                    self.last_tick_interval = claimed_interval;
                } else if !slot_retry.is_some_and(|(rt, _)| rt == claimed_target) {
                    self.last_tick_interval = None;
                }
            } else {
                self.last_tick_interval = None;
            }
        } else {
            self.last_tick_interval = None;
        }
        #[cfg(feature = "frame-profile")]
        if let Some(reason) = skip {
            crate::frame::live_log::pacing_skip(reason);
        }
        let desired = self.sync_promotion(now);
        let legacy_rebuild =
            self.observe_promotion_watchdog(now, raw_target, raw_fired, consumed);
        let cadence_rebuild = consumed.is_some()
            && self.cadence_watchdog.observe(
                now,
                self.backend.as_ref().is_some_and(NativeBackend::is_ca) && self.core.paced(),
                desired,
                hw_period,
                actual_period_ns.map(Duration::from_nanos),
                watchdog_cpu_work,
                target_lagged,
            );
        let rebuild_link = cadence_rebuild
            || admit_legacy_watchdog_rebuild(
                &mut self.cadence_watchdog,
                now,
                hw_period,
                watchdog_cpu_work,
                legacy_rebuild,
            );
        (opportunity, rebuild_link)
    }

    /// Rolls back the tentative claim from `next_frame_slot` when a quiet `DisplayTick` produced
    /// no visual change and skipped acquiring/presenting a drawable.
    #[doc(hidden)] pub fn unclaim(&mut self) {
        self.last_tick_interval = None;
        if let Some(claim) = self.last_claim.take() {
            self.core.unclaim(claim.rollback);
            restore_unclaimed_pacing_state(
                &mut self.ca_phase_shift,
                &mut self.last_cpu_work,
                claim.ca_phase_shift,
                claim.consumed_cpu_work,
            );
            if let Some((seq, prev)) = claim.consumed {
                self.callback.unconsume(seq, prev);
                self.unclaimed_tick_interval = claim.claimed_interval.map(|d| (seq, d));
            }
            self.stats.record_unclaim();
        }
    }

    /// On macOS 14+ (`CADisplayLink` on `NSRunLoop.mainRunLoop`), pauses immediately so settling
    /// idle produces zero main-thread coasting wakeups and drops any ProMotion vote at once
    /// (`setPaused:` is an in-process run-loop toggle without `CVDisplayLink` thread-start latency).
    ///
    /// On macOS 12–13 (`CVDisplayLink`), keeps the background thread coasting briefly (~150 ms)
    /// with zero draws and zero presents while dropping any ProMotion vote immediately. A stopped
    /// link stays stopped.
    #[doc(hidden)] pub fn coast(&mut self) {
        self.last_claim = None;
        self.last_cpu_work = None;
        self.ca_phase_shift = false;
        self.last_tick_interval = None;
        self.cadence_watchdog.reset_streak();
        self.sync_period();
        if self.backend.as_ref().is_some_and(NativeBackend::is_ca) {
            // Step `LinkEvent::CoastImmediate` without clearing pacing history (`last_tick`,
            // `precise_scroll_until`, `drain`, `urgent`) or any unclaimed fresh tick snapshot so
            // resuming on the next input, scroll, or animation paces cleanly on frame 0.
            for effect in self.core.coast_immediate() {
                if effect == LinkEffect::StopLink {
                    self.stop_backend();
                    self.prev_watchdog_tick = None;
                    self.wake_signal.set_hw_running(false);
                    self.callback.pause_stopped();
                }
            }
            return;
        }
        for effect in self.core.coast() {
            if let LinkEffect::ArmCoast { ticks_left } = effect {
                self.callback.arm_coast(ticks_left);
                self.wake_signal.set_active(false);
            }
        }
        self.sync_promotion(crate::time::now());
    }

    /// Stops a coasting link once its keep-alive tick budget hits zero (zero redraws).
    #[doc(hidden)] pub fn stop_expired(&mut self) -> bool {
        let expired = self.callback.coast_expired();
        let mut stopped = false;
        for effect in self.core.stop_if_expired(expired) {
            if effect == LinkEffect::StopLink {
                self.stop_backend();
                self.prev_watchdog_tick = None;
                self.unclaimed_tick_interval = None;
                self.wake_signal.set_hw_running(false);
                self.callback.reset();
                stopped = true;
            }
        }
        stopped
    }

    /// Hard-stops the link immediately (occlusion, hide, minimize, backoff, zero resize,
    /// prewarm, device loss, or drop).
    #[doc(hidden)] pub fn stop(&mut self) {
        self.last_claim = None;
        self.prev_watchdog_tick = None;
        self.last_cpu_work = None;
        self.ca_phase_shift = false;
        self.last_tick_interval = None;
        self.unclaimed_tick_interval = None;
        self.cadence_watchdog.reset_streak();
        for effect in self.core.stop() {
            if effect == LinkEffect::StopLink {
                self.stop_backend();
            }
        }
        self.wake_signal.set_hw_running(false);
        self.callback.reset();
        if let Some(backend) = &mut self.backend {
            backend.clear_cv_promotion();
        }
    }
}

/// Selects the prior-frame CPU work passed to `ProMotionWatchdog::observe` on a consumed tick.
/// Consumes `last_cpu_work` only when `opportunity` admits a frame (`target().is_some()`), and
/// passes it by copy on `Opportunity::Wait` so skipped ticks never wipe the prior CPU sample.
#[doc(hidden)] pub fn take_watchdog_cpu_work(
    last_cpu_work: &mut Option<Duration>,
    opportunity: Opportunity,
) -> (Option<Duration>, Option<Duration>) {
    if opportunity.target().is_some() {
        let taken = last_cpu_work.take();
        (taken, taken)
    } else {
        (*last_cpu_work, None)
    }
}

/// Restores `ca_phase_shift` and any consumed `last_cpu_work` sample when `unclaim()` rolls back
/// an unchanged quiet display tick.
#[doc(hidden)] pub fn restore_unclaimed_pacing_state(
    ca_phase_shift: &mut bool,
    last_cpu_work: &mut Option<Duration>,
    saved_phase_shift: bool,
    consumed_cpu_work: Option<Duration>,
) {
    *ca_phase_shift = saved_phase_shift;
    if last_cpu_work.is_none() {
        *last_cpu_work = consumed_cpu_work;
    }
}

/// Gates a legacy 12-tick `PromotionWatchdog` rebuild against CPU overrun and the shared
/// `ProMotionWatchdog` exponential cooldown, feeding any admitted rebuild back into the shared
/// backoff clock so neither watchdog can bypass cooldown.
#[doc(hidden)] pub fn admit_legacy_watchdog_rebuild(
    cadence_watchdog: &mut ProMotionWatchdog,
    now: Instant,
    hw_period: Duration,
    cpu_work: Option<Duration>,
    legacy_requested: bool,
) -> bool {
    if !legacy_requested {
        return false;
    }
    if !cpu_work.is_some_and(|work| work < hw_period) || cadence_watchdog.in_cooldown(now) {
        return false;
    }
    cadence_watchdog.note_rebuild(now);
    true
}

/// Resolves the admitted frame opportunity after a watchdog-triggered `DisplayLink::rebuild`.
/// When rebuild fails while `opportunity` was `Opportunity::Wait`, promotes to `Opportunity::Now`
/// so the host draws a fallback frame and arms retry instead of stranding the window without an
/// active display link.
#[doc(hidden)] pub fn resolve_watchdog_rebuild_opportunity(
    opportunity: Opportunity,
    rebuild_ok: bool,
) -> Opportunity {
    if !rebuild_ok && matches!(opportunity, Opportunity::Wait) {
        Opportunity::Now
    } else {
        opportunity
    }
}

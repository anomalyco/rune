//! One drawable submission per display tick. Metal's drawable pool is not a frame clock:
//! acquisition may return immediately even with FIFO presentation enabled. The exception is a
//! frame after rest, such as the first after a key press: it draws at once (`rested`).
//!
//! On macOS 14+ (runtime-checked via `-[NSView respondsToSelector:@selector(displayLinkWithTarget:selector:)]`),
//! frame pacing and ProMotion `CAFrameRateRange` hints are unified onto a single main-run-loop
//! `NSView` `CADisplayLink` (`NSRunLoopCommonModes`), avoiding both a background `CVDisplayLink`
//! thread and a duplicate second link. On macOS 12–13 or views without an `NSView`, `CVDisplayLink`
//! remains the runtime fallback.
//!
//! When a visible window settles idle after presenting, macOS 14+ `CADisplayLink` pauses
//! immediately (`setPaused(true)`) with zero main-thread coasting wakeups and drops any ProMotion
//! vote at once, while macOS 12–13 `CVDisplayLink` coasts briefly (`LinkState::Coasting`, ~150 ms)
//! on its background thread without waking the main thread (and still drops ProMotion immediately,
//! voting only in `LinkState::Active`) so trackpad wheel deltas and steady `NativeSurface` pushes
//! resume without CoreVideo thread-restart stalls. Low Power Mode caps frame pacing
//! at 60 Hz across both built-in ProMotion panels and high-refresh external displays; thermal
//! pressure (`NSProcessInfo.thermalState`) steps pacing down automatically and active links re-poll
//! both once a second.

mod backend;
mod callback;
mod slots;
#[cfg(test)]
mod tests;
mod timing;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use winit::platform::macos::MonitorHandleExtMacOS;
use winit::window::Window;

use self::backend::{NativeBackend, create_backend, host_clock_frequency, power_state};
use self::callback::{Callback, INITIAL_PERIOD_NS};
use self::timing::millihertz_period_ns;
pub(crate) use super::display_link_machine::Opportunity;
use super::display_link_machine::{
    ClaimRollback, DisplayLinkCore, DrainDiagnostics, LinkEffect, PacingSkip, PromotionWatchdog,
    PromotionWatchdogEvent, pacing_of, step_promotion_watchdog,
};
use super::macos::display_link_recovery::{
    AttachmentEffect, AttachmentEvent, AttachmentState, DisplayWakeObserver, WakeSignal, retry_due,
    step_attachment,
};
use super::promotion::{
    FrameRateRange, ProMotionWatchdog, compute_promotion_range, effective_refresh_hz, hz_period_ns,
    is_sub_60_cap, screen_max_refresh_hz,
};
use crate::time::Instant;

static NEXT_DISPLAY_LINK_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
const fn skip_to_pacing_code(skip: PacingSkip) -> crate::frame::stage::FramePacingCode {
    match skip {
        PacingSkip::Stale => crate::frame::stage::FramePacingCode::SkipStale,
        PacingSkip::SubmitGap => crate::frame::stage::FramePacingCode::SkipSubmitGap,
        PacingSkip::TargetGap => crate::frame::stage::FramePacingCode::SkipTargetGap,
        PacingSkip::Drain => crate::frame::stage::FramePacingCode::SkipDrain,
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

/// Zero-allocation monotonic display-link admission, unclaim, skip, and transactional counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DisplayLinkStats {
    pub admitted_tick: u64,
    pub admitted_rested: u64,
    pub admitted_urgent: u64,
    pub admitted_slot_retry: u64,
    pub quiet_unclaimed: u64,
    pub display_link_skips_stale: u64,
    pub display_link_skips_submit_gap: u64,
    pub display_link_skips_target_gap: u64,
    pub display_link_skips_drain: u64,
    pub transactional_presents: u64,
    pub drain: DrainDiagnostics,
    pub last_pacing_code: crate::frame::stage::FramePacingCode,
    pending_gate_skips: [u32; 4],
}

impl DisplayLinkStats {
    pub(crate) fn record_claim(
        &mut self,
        opp: Opportunity,
        skip: Option<PacingSkip>,
        slot_retry: bool,
        observe_gate_skips: bool,
    ) {
        if let Some(reason) = skip {
            match reason {
                PacingSkip::Stale => {
                    self.display_link_skips_stale = self.display_link_skips_stale.saturating_add(1);
                    if observe_gate_skips {
                        self.pending_gate_skips[0] = self.pending_gate_skips[0].saturating_add(1);
                    }
                }
                PacingSkip::SubmitGap => {
                    self.display_link_skips_submit_gap =
                        self.display_link_skips_submit_gap.saturating_add(1);
                    if observe_gate_skips {
                        self.pending_gate_skips[1] = self.pending_gate_skips[1].saturating_add(1);
                    }
                }
                PacingSkip::TargetGap => {
                    self.display_link_skips_target_gap =
                        self.display_link_skips_target_gap.saturating_add(1);
                    if observe_gate_skips {
                        self.pending_gate_skips[2] = self.pending_gate_skips[2].saturating_add(1);
                    }
                }
                PacingSkip::Drain => {
                    self.display_link_skips_drain = self.display_link_skips_drain.saturating_add(1);
                    if observe_gate_skips {
                        self.pending_gate_skips[3] = self.pending_gate_skips[3].saturating_add(1);
                    }
                }
            }
        }
        match opp {
            Opportunity::Wait => {
                self.last_pacing_code = skip.map_or(
                    crate::frame::stage::FramePacingCode::Unknown,
                    skip_to_pacing_code,
                );
            }
            Opportunity::Tick(_) | Opportunity::Now | Opportunity::UrgentNow if slot_retry => {
                self.admitted_slot_retry = self.admitted_slot_retry.saturating_add(1);
                self.last_pacing_code = crate::frame::stage::FramePacingCode::SlotRetry;
            }
            Opportunity::Tick(_) => {
                self.admitted_tick = self.admitted_tick.saturating_add(1);
                self.last_pacing_code = crate::frame::stage::FramePacingCode::Tick;
            }
            Opportunity::Now => {
                self.admitted_rested = self.admitted_rested.saturating_add(1);
                self.last_pacing_code = crate::frame::stage::FramePacingCode::RestedNow;
            }
            Opportunity::UrgentNow => {
                self.admitted_urgent = self.admitted_urgent.saturating_add(1);
                self.last_pacing_code = crate::frame::stage::FramePacingCode::UrgentNow;
            }
        }
    }

    pub(crate) fn record_unclaim(&mut self) {
        self.quiet_unclaimed = self.quiet_unclaimed.saturating_add(1);
        self.last_pacing_code = crate::frame::stage::FramePacingCode::QuietUnclaimed;
    }

    pub(crate) fn record_transactional(&mut self) {
        self.transactional_presents = self.transactional_presents.saturating_add(1);
    }

    pub(crate) fn drain_gate_skips(
        &mut self,
        mut emit: impl FnMut(crate::frame::stage::FramePacingCode),
    ) {
        let codes = [
            crate::frame::stage::FramePacingCode::SkipStale,
            crate::frame::stage::FramePacingCode::SkipSubmitGap,
            crate::frame::stage::FramePacingCode::SkipTargetGap,
            crate::frame::stage::FramePacingCode::SkipDrain,
        ];
        for (slot, code) in self.pending_gate_skips.iter_mut().zip(codes) {
            let count = std::mem::take(slot);
            for _ in 0..count {
                emit(code);
            }
        }
    }

    pub(crate) const fn saturating_add(self, other: Self) -> Self {
        Self {
            admitted_tick: self.admitted_tick.saturating_add(other.admitted_tick),
            admitted_rested: self.admitted_rested.saturating_add(other.admitted_rested),
            admitted_urgent: self.admitted_urgent.saturating_add(other.admitted_urgent),
            admitted_slot_retry: self
                .admitted_slot_retry
                .saturating_add(other.admitted_slot_retry),
            quiet_unclaimed: self.quiet_unclaimed.saturating_add(other.quiet_unclaimed),
            display_link_skips_stale: self
                .display_link_skips_stale
                .saturating_add(other.display_link_skips_stale),
            display_link_skips_submit_gap: self
                .display_link_skips_submit_gap
                .saturating_add(other.display_link_skips_submit_gap),
            display_link_skips_target_gap: self
                .display_link_skips_target_gap
                .saturating_add(other.display_link_skips_target_gap),
            display_link_skips_drain: self
                .display_link_skips_drain
                .saturating_add(other.display_link_skips_drain),
            transactional_presents: self
                .transactional_presents
                .saturating_add(other.transactional_presents),
            drain: self.drain.saturating_add(other.drain),
            last_pacing_code: other.last_pacing_code,
            pending_gate_skips: [0; 4],
        }
    }

    pub(crate) const fn to_snapshot(
        self,
        producer_id: u64,
        hw_period: Duration,
        effective_period: Duration,
    ) -> crate::frame::stage::PacingFastPathSnapshot {
        let mut snap = crate::frame::stage::PacingFastPathSnapshot::new().with_producer(producer_id);
        snap.hw_period_us = duration_us_u32(hw_period);
        snap.effective_period_us = duration_us_u32(effective_period);
        snap.admitted_tick = self.admitted_tick;
        snap.admitted_rested = self.admitted_rested;
        snap.admitted_urgent = self.admitted_urgent;
        snap.admitted_slot_retry = self.admitted_slot_retry;
        snap.quiet_unclaimed = self.quiet_unclaimed;
        snap.display_link_skips_stale = self.display_link_skips_stale;
        snap.display_link_skips_submit_gap = self.display_link_skips_submit_gap;
        snap.display_link_skips_target_gap = self.display_link_skips_target_gap;
        snap.display_link_skips_drain = self.display_link_skips_drain;
        snap.transactional_presents = self.transactional_presents;
        snap.drain_floor_us = self.drain.drain_floor_us;
        snap.drain_plateau_us = self.drain.drain_plateau_us;
        snap.drain_last_pre_skip_lag_us = self.drain.drain_last_pre_skip_lag_us;
        snap.drain_last_post_skip_lag_us = self.drain.drain_last_post_skip_lag_us;
        snap.drain_probes_improved = self.drain.drain_probes_improved;
        snap.drain_probes_unchanged = self.drain.drain_probes_unchanged;
        snap.drain_probes_inconclusive = self.drain.drain_probes_inconclusive;
        snap.drain_floor_latches = self.drain.drain_floor_latches;
        snap
    }
}

pub(crate) struct DisplayLink {
    id: u64,
    observers: Option<DisplayWakeObserver>,
    backend: Option<NativeBackend>,
    // Stable heap allocation; `CVDisplayLink` is always stopped, callback-detached, and dropped
    // before `callback` is freed, and `CaDisplayLinkTarget` shares only this atomic-only `Arc`.
    callback: Arc<Callback>,
    wake_signal: Arc<WakeSignal>,
    attachment: AttachmentState,
    core: DisplayLinkCore,
    display: Option<u32>,
    screen_max_hz: Option<f64>,
    last_power_check: Option<Instant>,
    /// Saved rollback for the most recent `next_frame_with_retry` claim so an unchanged quiet
    /// `DisplayTick` can release the vsync slot without advancing `last_target` or losing the tick
    /// or its delivered interval.
    last_claim: Option<(ClaimRollback, Option<(u64, u64)>, Option<Duration>)>,
    /// True only once the host explicitly configures/updates window focus (`with_focused` or
    /// `set_focused`), keeping unfocused non-activating overlays out of watchdog rebuilds.
    focus_tracked: bool,
    watchdog: PromotionWatchdog,
    watchdog_origin: Instant,
    /// Previous `(callback_seq, target_or_fired_secs)` sample used to measure actual inter-callback
    /// cadence; cleared on pause, stop, detach, and rebuild so resume gaps are never counted.
    prev_watchdog_tick: Option<(u64, f64)>,
    stats: DisplayLinkStats,
    cadence_watchdog: ProMotionWatchdog,
    last_cpu_work: Option<Duration>,
    pub(super) last_tick_interval: Option<Duration>,
    pub(super) unclaimed_tick_interval: Option<(u64, Duration)>,
}

static CREATE_FAILED: AtomicBool = AtomicBool::new(false);
/// The last creation or `start()` failure's CoreVideo status (cleared once one succeeds), and when it failed.
static LAST_FAILURE: Mutex<Option<(i32, Instant)>> = Mutex::new(None);

fn record_failure(what: &str, status: i32, now: Instant) {
    if !CREATE_FAILED.swap(true, Ordering::Relaxed) {
        eprintln!("display link {what} failed: {status}");
    }
    *crate::sync::lock_unpoisoned(&LAST_FAILURE) = Some((status, now));
}

fn clear_failure() {
    if CREATE_FAILED.swap(false, Ordering::Relaxed) {
        eprintln!("display link created once a display woke");
    }
    *crate::sync::lock_unpoisoned(&LAST_FAILURE) = None;
}

/// Why the last display link couldn't be made or started, while no creation has succeeded since.
pub(crate) fn failure() -> Option<i32> {
    crate::sync::lock_unpoisoned(&LAST_FAILURE).map(|(status, _)| status)
}

/// How a surface's frames are paced, from its display link (or the lack of one).
pub(crate) fn pacing(
    link: Option<&DisplayLink>,
    moving: bool,
) -> crate::frame::surface_stats::Pacing {
    let status = link
        .and_then(|l| l.attachment.failure_status())
        .or_else(failure);
    pacing_of(
        link.filter(|l| !l.is_broken())
            .map(|link| link.core.state()),
        status,
        moving,
    )
}

impl DisplayLink {
    /// True only while actively driving redraws (`LinkState::Active`); false while `Coasting` or `Stopped`.
    pub(crate) fn paced(&self) -> bool {
        self.core.paced()
    }

    fn synced_core(&self) -> DisplayLinkCore {
        let mut core = self.core.clone();
        core.set_period(Duration::from_nanos(
            self.callback.period_ns.load(Ordering::Relaxed),
        ));
        core
    }

    pub(crate) fn refresh_hz(&self) -> f64 {
        self.synced_core().refresh_hz()
    }

    fn sync_period(&mut self) {
        let ns = self.callback.period_ns.load(Ordering::Relaxed);
        self.core.set_period(Duration::from_nanos(ns));
    }

    fn desired_promotion_range(&self, active: bool, now: Instant) -> Option<FrameRateRange> {
        active
            .then(|| {
                let cap_period = self.core.cap_period_at(now);
                let hz =
                    effective_refresh_hz(self.core.hw_period(), cap_period, self.screen_max_hz);
                compute_promotion_range(hz, true, is_sub_60_cap(cap_period))
            })
            .flatten()
    }

    fn sync_promotion(&mut self, now: Instant) -> Option<FrameRateRange> {
        // Vote ProMotion and hardware sub-60 Hz `CAFrameRateRange`s strictly in `LinkState::Active`
        // (never `Coasting` or `Stopped`) so ProMotion drops immediately when motion settles.
        let active = self.core.paced();
        let desired = self.desired_promotion_range(active, now);
        if let Some(backend) = &mut self.backend {
            backend.sync_promotion(active, desired);
        }
        desired
    }

    fn reassert_promotion(&mut self, now: Instant) {
        let active = self.core.paced();
        let desired = self.desired_promotion_range(active, now);
        if let Some(backend) = &mut self.backend {
            backend.reassert_promotion(active, desired);
        }
    }

    pub(super) fn reset_watchdog(&mut self) {
        let _ = step_promotion_watchdog(&mut self.watchdog, PromotionWatchdogEvent::Reset);
        self.cadence_watchdog.reset();
    }

    pub(super) fn watchdog_now_ns(&self, now: Instant) -> u64 {
        u64::try_from(now.saturating_duration_since(self.watchdog_origin).as_nanos())
            .unwrap_or(u64::MAX)
    }

    /// Whether a non-zero CoreVideo status broke this handle and its `Option<DisplayLink>` slot
    /// should be cleared to `None` so `DisplayLink::retry` recreates it.
    pub(crate) fn is_broken(&self) -> bool {
        self.attachment.is_broken()
    }

    pub(crate) fn new(window: &Window, wake: crate::runtime::Waker) -> Option<Self> {
        let observer_wake = Arc::clone(&wake);
        let callback = Arc::new(Callback::new(wake, host_clock_frequency()));
        let backend = match create_backend(window, &callback) {
            Ok(backend) => {
                clear_failure();
                backend
            }
            Err((what, status)) => {
                record_failure(what, status, crate::time::now());
                return None;
            }
        };
        let wake_signal = Arc::new(WakeSignal::default());
        let observers = DisplayWakeObserver::new(window, Arc::clone(&wake_signal), observer_wake);
        let mut pacing = Self {
            id: NEXT_DISPLAY_LINK_ID.fetch_add(1, Ordering::Relaxed),
            observers,
            backend: Some(backend),
            callback,
            wake_signal,
            attachment: AttachmentState::Attached,
            core: DisplayLinkCore::new(Duration::from_nanos(INITIAL_PERIOD_NS)),
            display: None,
            screen_max_hz: None,
            last_power_check: None,
            last_claim: None,
            focus_tracked: false,
            watchdog: PromotionWatchdog::Idle,
            watchdog_origin: crate::time::now(),
            prev_watchdog_tick: None,
            stats: DisplayLinkStats::default(),
            cadence_watchdog: ProMotionWatchdog::new(),
            last_cpu_work: None,
            last_tick_interval: None,
            unclaimed_tick_interval: None,
        };
        pacing.apply_display(window);
        Some(pacing)
    }

    /// A surface presenting without a display link (its creation or `start()` failed while the
    /// displays slept) tries again after each present, at most once per `RETRY_COOLDOWN`.
    pub(crate) fn retry(window: &Window, wake: crate::runtime::Waker) -> Option<Self> {
        if !retry_due(
            *crate::sync::lock_unpoisoned(&LAST_FAILURE),
            crate::time::now(),
        ) {
            return None;
        }
        Self::new(window, wake)
    }

    fn stop_backend(&mut self) {
        if let Some(backend) = &mut self.backend {
            backend.stop();
        }
    }

    fn stop_and_detach_link(&mut self) {
        if let Some(backend) = self.backend.take() {
            backend.detach();
        }
        self.callback.reset();
        self.prev_watchdog_tick = None;
        self.unclaimed_tick_interval = None;
        self.wake_signal.set_hw_running(false);
    }

    fn reset_core_for_rebuild(&mut self) {
        self.last_claim = None;
        self.prev_watchdog_tick = None;
        self.last_cpu_work = None;
        self.last_tick_interval = None;
        self.unclaimed_tick_interval = None;
        self.cadence_watchdog.reset_streak();
        for effect in self.core.stop() {
            if effect == LinkEffect::StopLink {
                self.stop_backend();
            }
        }
        self.core.reset_display_drain();
    }

    fn record_attachment_failure(&mut self, what: &str, status: i32) {
        self.last_claim = None;
        self.last_tick_interval = None;
        self.unclaimed_tick_interval = None;
        let now = crate::time::now();
        for effect in step_attachment(&mut self.attachment, AttachmentEvent::Failed { status }) {
            match effect {
                AttachmentEffect::StopAndDetachLink => self.stop_and_detach_link(),
                AttachmentEffect::ResetCore => {
                    self.core.start_failed();
                    let _ = self.core.take_urgent();
                    self.core.reset_display_drain();
                }
                AttachmentEffect::RecordFailure { status } => record_failure(what, status, now),
                AttachmentEffect::ClearFailure
                | AttachmentEffect::CreateLink { .. }
                | AttachmentEffect::RestartLink => {}
            }
        }
    }

    fn detach(&mut self) {
        for effect in step_attachment(&mut self.attachment, AttachmentEvent::Detach) {
            if effect == AttachmentEffect::StopAndDetachLink {
                self.stop_and_detach_link();
            }
        }
        // Defensive guarantee: even after an unwind, no link outlives `Drop` referencing `callback`.
        self.stop_and_detach_link();
    }

    /// Unconditionally stops/detaches or invalidates the current display link and recreates it for
    /// `window` — even when `CGDirectDisplayID` and `NSView*` stay unchanged after sleep/wake.
    fn rebuild(&mut self, window: &Window) -> bool {
        self.rebuild_inner(window, true)
    }

    /// Rebuilds the native display link, optionally resetting the ProMotion cadence watchdog
    /// (`true` for external wake/display/occlusion/view rebuilds, `false` for watchdog-initiated
    /// rebuilds so cooldown and per-display rebuild budgets are preserved).
    pub(super) fn rebuild_inner(&mut self, window: &Window, reset_watchdog: bool) -> bool {
        if reset_watchdog {
            self.reset_watchdog();
        }
        self.prev_watchdog_tick = None;
        let _ = self.wake_signal.take_stale();
        let was_active = self.core.paced();
        let mut create_restart = None;
        for effect in step_attachment(
            &mut self.attachment,
            AttachmentEvent::Rebuild { was_active },
        ) {
            match effect {
                AttachmentEffect::StopAndDetachLink => self.stop_and_detach_link(),
                AttachmentEffect::ResetCore => self.reset_core_for_rebuild(),
                AttachmentEffect::CreateLink { restart } => create_restart = Some(restart),
                AttachmentEffect::ClearFailure
                | AttachmentEffect::RestartLink
                | AttachmentEffect::RecordFailure { .. } => {}
            }
        }
        let Some(restart) = create_restart else {
            return self.attachment.is_attached();
        };
        match create_backend(window, &self.callback) {
            Ok(new_backend) => {
                self.backend = Some(new_backend);
                self.display = None;
                let mut should_restart = false;
                for effect in
                    step_attachment(&mut self.attachment, AttachmentEvent::Rebuilt { restart })
                {
                    match effect {
                        AttachmentEffect::ClearFailure => clear_failure(),
                        AttachmentEffect::RestartLink => should_restart = true,
                        AttachmentEffect::StopAndDetachLink
                        | AttachmentEffect::ResetCore
                        | AttachmentEffect::CreateLink { .. }
                        | AttachmentEffect::RecordFailure { .. } => {}
                    }
                }
                self.apply_display(window);
                if should_restart {
                    return self.start();
                }
                true
            }
            Err((what, status)) => {
                self.record_attachment_failure(what, status);
                false
            }
        }
    }

    /// AppKit monitor lookup is only needed on creation and display/visibility changes.
    fn update_display(&mut self, window: &Window) {
        if self.wake_signal.take_stale() {
            let _ = self.rebuild(window);
            return;
        }
        self.apply_display(window);
    }

    fn apply_display(&mut self, window: &Window) {
        if self
            .backend
            .as_ref()
            .is_some_and(|b| b.ca_view_mismatch(window))
        {
            let _ = self.rebuild(window);
            return;
        }
        self.screen_max_hz = screen_max_refresh_hz(window);
        let monitor = window.current_monitor();
        let display = monitor.as_ref().map(|m| m.native_id());
        let previous_display = self.display;
        let changed = display != previous_display;
        let hardware_running = self.core.hardware_running();
        let nominal = self
            .backend
            .as_mut()
            .and_then(|b| b.apply_cv_display(window, display, changed, hardware_running));
        if changed {
            self.display = display;
            self.core.reset_display_drain();
            if previous_display.is_some() {
                self.reset_watchdog();
            }
        }
        if (changed || !self.core.hardware_running())
            && let Some(ns) = nominal
                .or_else(|| {
                    monitor
                        .as_ref()
                        .and_then(|m| m.refresh_rate_millihertz())
                        .and_then(millihertz_period_ns)
                })
                .or_else(|| self.screen_max_hz.and_then(hz_period_ns))
        {
            self.callback.period_ns.store(ns, Ordering::Relaxed);
            self.core.set_period(Duration::from_nanos(ns));
        }
        self.refresh_power_state(crate::time::now());
    }

    fn refresh_power_state(&mut self, now: Instant) {
        let (low_power, thermal) = power_state();
        self.core.set_capped(low_power);
        self.core.set_thermal(thermal);
        self.last_power_check = Some(now);
        self.sync_promotion(now);
    }

    /// Whether a frame that may draw nothing (a timer's, on a resting surface) can decide that
    /// before starting or resuming the link: it's not actively pacing, and `next_frame` would
    /// answer `Now` whenever asked from here on.
    pub(crate) fn defers_start(&self, now: Instant) -> bool {
        self.synced_core().defers_start(now)
    }

    /// The tick after `now`, as if the link were running.
    pub(crate) fn tick_after(&self, now: Instant) -> Instant {
        self.synced_core().tick_after(now)
    }

    pub(crate) fn with_ambient_period(mut self, period: Option<Duration>) -> Self {
        self.core.set_ambient_period(period);
        self
    }

    pub(crate) fn with_unfocused_period(mut self, period: Option<Duration>) -> Self {
        self.core.set_unfocused_period(period);
        self
    }

    pub(crate) fn with_focused(mut self, focused: bool) -> Self {
        self.focus_tracked = true;
        self.core.set_focused(focused);
        self
    }

    pub(crate) fn set_focused(&mut self, focused: bool) {
        let was_focused = self.focus_tracked && self.core.focused();
        self.focus_tracked = true;
        self.core.set_focused(focused);
        let now = crate::time::now();
        if focused {
            if !was_focused {
                self.reset_watchdog();
            }
            self.reassert_promotion(now);
        } else {
            self.sync_promotion(now);
        }
    }

    pub(crate) fn note_input(&mut self, at: Instant) {
        self.core.note_input(at);
        self.sync_promotion(at);
    }

    pub(crate) fn note_precise_scroll(&mut self, at: Instant, active: bool) {
        self.core.note_precise_scroll(at, active);
    }

    pub(crate) fn presented(&mut self, at: Instant) {
        self.last_claim = None;
        self.core.presented(at);
        self.sync_promotion(at);
    }

    pub(crate) fn note_submitted(
        &mut self,
        drawable_seq: u64,
        target: Instant,
        cpu_work: Duration,
    ) {
        self.last_cpu_work = Some(cpu_work);
        let tick_interval = self.last_tick_interval.take();
        self.sync_period();
        self.core
            .note_submitted_with_interval(drawable_seq, target, cpu_work, tick_interval);
    }

    pub(crate) fn note_presented(&mut self, drawable_seq: u64, presented_at: Option<Instant>) {
        self.sync_period();
        self.core.note_presented(drawable_seq, presented_at);
    }

    pub(crate) fn note_transactional_frame(&mut self) {
        self.last_cpu_work = None;
        self.last_tick_interval = None;
        self.cadence_watchdog.reset_streak();
        self.core.note_transactional_frame();
        self.stats.record_transactional();
    }

    pub(crate) fn reset_drain(&mut self) {
        self.core.reset_drain();
    }

    #[inline]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    #[inline]
    pub(crate) fn stats(&self) -> DisplayLinkStats {
        let mut stats = self.stats;
        stats.drain = self.core.drain_diagnostics();
        stats
    }

    #[inline]
    pub(crate) fn last_pacing_code(&self) -> crate::frame::stage::FramePacingCode {
        self.stats.last_pacing_code
    }

    #[inline]
    pub(crate) fn drain_gate_skips(
        &mut self,
        emit: impl FnMut(crate::frame::stage::FramePacingCode),
    ) {
        self.stats.drain_gate_skips(emit);
    }

    #[inline]
    pub(crate) fn hw_period(&self) -> Duration {
        self.synced_core().hw_period()
    }

    #[inline]
    pub(crate) fn effective_period_at(&self, now: Instant) -> Duration {
        self.synced_core().frame_period_at(now)
    }

    /// Exports this display link's monotonic pacing counters as a `PacingFastPathSnapshot`
    /// with zero heap allocations.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn pacing_snapshot(&self, now: Instant) -> crate::frame::stage::PacingFastPathSnapshot {
        let core = self.synced_core();
        self.stats()
            .to_snapshot(self.id, core.hw_period(), core.frame_period_at(now))
    }
}

impl Drop for DisplayLink {
    fn drop(&mut self) {
        drop(self.observers.take());
        self.detach();
    }
}

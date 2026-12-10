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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use winit::platform::macos::MonitorHandleExtMacOS;
use winit::window::Window;

use self::backend::{
    NativeBackend, create_backend, host_clock_frequency, power_state, resolve_tick,
};
use self::callback::{Callback, INITIAL_PERIOD_NS};
use self::timing::millihertz_period_ns;
pub(crate) use super::display_link_machine::Opportunity;
use super::display_link_machine::{
    ClaimRollback, DisplayLinkCore, LinkEffect, pacing_of, power_poll_due, tick_is_fresh_for_scroll,
};
use super::macos::display_link_recovery::{
    AttachmentEffect, AttachmentEvent, AttachmentState, DisplayWakeObserver, WakeSignal, retry_due,
    step_attachment,
};
use super::promotion::{
    compute_promotion_range, effective_refresh_hz, hz_period_ns, is_sub_60_cap,
    screen_max_refresh_hz,
};
use crate::time::Instant;

pub(crate) struct DisplayLink {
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
    /// `DisplayTick` can release the vsync slot without advancing `last_target` or losing the tick.
    last_claim: Option<(ClaimRollback, Option<(u64, u64)>)>,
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

    fn sync_promotion(&mut self, now: Instant) {
        // Vote ProMotion and hardware sub-60 Hz `CAFrameRateRange`s strictly in `LinkState::Active`
        // (never `Coasting` or `Stopped`) so ProMotion drops immediately when motion settles.
        let active = self.core.paced();
        let desired = active
            .then(|| {
                let cap_period = self.core.cap_period_at(now);
                let hz =
                    effective_refresh_hz(self.core.hw_period(), cap_period, self.screen_max_hz);
                compute_promotion_range(hz, true, is_sub_60_cap(cap_period))
            })
            .flatten();
        if let Some(backend) = &mut self.backend {
            backend.sync_promotion(active, desired);
        }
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
        let observers = DisplayWakeObserver::new(Arc::clone(&wake_signal), observer_wake);
        let mut pacing = Self {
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
        self.wake_signal.set_hw_running(false);
    }

    fn reset_core_for_rebuild(&mut self) {
        self.last_claim = None;
        for effect in self.core.stop() {
            if effect == LinkEffect::StopLink {
                self.stop_backend();
            }
        }
        self.core.reset_display_drain();
    }

    fn record_attachment_failure(&mut self, what: &str, status: i32) {
        self.last_claim = None;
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
        let changed = display != self.display;
        let hardware_running = self.core.hardware_running();
        let nominal = self
            .backend
            .as_mut()
            .and_then(|b| b.apply_cv_display(window, display, changed, hardware_running));
        if changed {
            self.display = display;
            self.core.reset_display_drain();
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

    /// Starts or resumes the link into `Active`; false if Core Video refused `CVDisplayLinkStart`
    /// or this handle is already broken/detached.
    pub(crate) fn start(&mut self) -> bool {
        if !self.attachment.is_attached() {
            return false;
        }
        self.sync_period();
        for effect in self.core.start() {
            match effect {
                LinkEffect::StartLink => match self.backend.as_ref().map(NativeBackend::is_ca) {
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
                        if let Some(backend) = &mut self.backend {
                            backend.unpause_ca();
                        }
                        self.wake_signal.set_hw_running(true);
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
                        self.refresh_power_state(crate::time::now());
                    }
                    None => {
                        self.record_attachment_failure("start", -1);
                        return false;
                    }
                },
                LinkEffect::ResumeActive => {
                    self.callback.arm_active();
                    self.sync_promotion(crate::time::now());
                }
                LinkEffect::ArmCoast { .. } | LinkEffect::StopLink | LinkEffect::WakeToStop => {}
            }
        }
        true
    }

    /// Arms one-shot urgent admission so the next frame may bypass `Opportunity::Wait` once.
    /// Duplicate calls before the next frame coalesce into a single admission.
    pub(crate) fn admit_once(&mut self) {
        self.core.admit_once();
    }

    /// Consumes any pending one-shot urgent admission when a frame draws without `next_frame`.
    pub(crate) fn consume_urgent(&mut self) {
        let _ = self.core.take_urgent();
    }

    /// Whether a one-shot urgent admission is currently armed.
    pub(crate) fn is_urgent(&self) -> bool {
        self.core.is_urgent()
    }

    /// Claims one display opportunity: a tick and its target presentation time, or at once
    /// when the surface has rested (`rested`) or one-shot urgent admission bypassed `Wait`.
    /// Consume before rendering so a tick arriving during rendering can queue the next opportunity.
    fn next_frame_with_retry(
        &mut self,
        slot_retry: Option<(Option<Instant>, bool)>,
    ) -> Opportunity {
        self.last_claim = None;
        let was_coasting = !self.core.paced();
        if !self.start() {
            let _ = self.core.take_urgent();
            return Opportunity::Now;
        }
        let (raw_target, raw_fired, consumed) = self.callback.take_target_seq();
        let now = crate::time::now();
        if power_poll_due(self.last_power_check, now) {
            self.refresh_power_state(now);
        }
        self.sync_period();
        let precise_scroll = self.core.is_precise_scrolling(now);
        let hw_period = self.core.hw_period();
        let (tick, stale_tick) = resolve_tick(
            self.backend.as_ref(),
            now,
            raw_target,
            raw_fired,
            self.callback.host_frequency,
            |age, lead| {
                tick_is_fresh_for_scroll(age, lead, hw_period, was_coasting, precise_scroll)
            },
        );
        let rollback = self.core.rollback_snapshot();
        let (opportunity, skip) = match slot_retry {
            Some((retry_target, retry_urgent)) => {
                self.core
                    .claim_slot_retry(tick, stale_tick, now, retry_target, retry_urgent)
            }
            None => self.core.claim_with_skip(tick, stale_tick, now),
        };
        if opportunity.target().is_some() {
            self.last_claim = Some((rollback, consumed));
        }
        #[cfg(feature = "frame-profile")]
        if let Some(reason) = skip {
            crate::frame::live_log::pacing_skip(reason);
        }
        #[cfg(not(feature = "frame-profile"))]
        let _ = skip;
        self.sync_promotion(now);
        opportunity
    }

    /// Rolls back the tentative claim from `next_frame_slot` when a quiet `DisplayTick` produced
    /// no visual change and skipped acquiring/presenting a drawable.
    pub(crate) fn unclaim(&mut self) {
        if let Some((rollback, consumed)) = self.last_claim.take() {
            self.core.unclaim(rollback);
            if let Some((seq, prev)) = consumed {
                self.callback.unconsume(seq, prev);
            }
        }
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
        self.core.set_focused(focused);
        self
    }

    pub(crate) fn set_focused(&mut self, focused: bool) {
        self.core.set_focused(focused);
        self.sync_promotion(crate::time::now());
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
        self.sync_period();
        self.core.note_submitted(drawable_seq, target, cpu_work);
    }

    pub(crate) fn note_presented(&mut self, drawable_seq: u64, presented_at: Option<Instant>) {
        self.sync_period();
        self.core.note_presented(drawable_seq, presented_at);
    }

    pub(crate) fn note_transactional_frame(&mut self) {
        self.core.note_transactional_frame();
    }

    pub(crate) fn reset_drain(&mut self) {
        self.core.reset_drain();
    }

    /// On macOS 14+ (`CADisplayLink` on `NSRunLoop.mainRunLoop`), pauses immediately so settling
    /// idle produces zero main-thread coasting wakeups and drops any ProMotion vote at once
    /// (`setPaused:` is an in-process run-loop toggle without `CVDisplayLink` thread-start latency).
    ///
    /// On macOS 12–13 (`CVDisplayLink`), keeps the background thread coasting briefly (~150 ms)
    /// with zero draws and zero presents while dropping any ProMotion vote immediately. A stopped
    /// link stays stopped.
    pub(crate) fn coast(&mut self) {
        self.last_claim = None;
        self.sync_period();
        if self.backend.as_ref().is_some_and(NativeBackend::is_ca) {
            // Step `LinkEvent::CoastImmediate` without clearing pacing history (`last_tick`,
            // `precise_scroll_until`, `drain`, `urgent`) or any unclaimed fresh tick snapshot so
            // resuming on the next input, scroll, or animation paces cleanly on frame 0.
            for effect in self.core.coast_immediate() {
                if effect == LinkEffect::StopLink {
                    self.stop_backend();
                    self.wake_signal.set_hw_running(false);
                    self.callback.pause_stopped();
                }
            }
            return;
        }
        for effect in self.core.coast() {
            if let LinkEffect::ArmCoast { ticks_left } = effect {
                self.callback.arm_coast(ticks_left);
            }
        }
        self.sync_promotion(crate::time::now());
    }

    /// Stops a coasting link once its keep-alive tick budget hits zero (zero redraws).
    pub(crate) fn stop_expired(&mut self) -> bool {
        let expired = self.callback.coast_expired();
        let mut stopped = false;
        for effect in self.core.stop_if_expired(expired) {
            if effect == LinkEffect::StopLink {
                self.stop_backend();
                self.wake_signal.set_hw_running(false);
                self.callback.reset();
                stopped = true;
            }
        }
        stopped
    }

    /// Hard-stops the link immediately (occlusion, hide, minimize, backoff, zero resize,
    /// prewarm, device loss, or drop).
    pub(crate) fn stop(&mut self) {
        self.last_claim = None;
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

impl Drop for DisplayLink {
    fn drop(&mut self) {
        drop(self.observers.take());
        self.detach();
    }
}

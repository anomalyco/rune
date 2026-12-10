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
//! When a visible window settles idle after presenting, the link coasts briefly (`LinkState::Coasting`,
//! ~150 ms) without waking the main thread, drawing, or presenting, so trackpad wheel deltas and
//! steady `NativeSurface` pushes resume without cold start stalls. Low Power Mode caps frame pacing
//! at 60 Hz across both built-in ProMotion panels and high-refresh external displays; thermal
//! pressure (`NSProcessInfo.thermalState`) steps pacing down automatically and active links re-poll
//! both once a second.
#![allow(deprecated)] // CVDisplayLink fallback supports macOS 12–13 alongside winit.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVDisplayLink, CVGetCurrentHostTime, CVGetHostClockFrequency, CVOptionFlags, CVReturn, CVTime, CVTimeFlags, CVTimeStamp, CVTimeStampFlags};
use winit::{platform::macos::MonitorHandleExtMacOS, window::Window};

use crate::time::Instant;
use super::display_link_machine::{ClaimRollback, DisplayLinkCore, LinkEffect, ThermalState, pacing_of, power_poll_due, tick_is_fresh};
pub(crate) use super::display_link_machine::Opportunity;
use super::macos::display_link_recovery::{
    AttachmentEffect, AttachmentEvent, AttachmentState, DisplayWakeObserver, WakeSignal, retry_due,
    step_attachment,
};
use super::promotion::{
    CaDisplayLink, PromotionHint, ca_period_ns, compute_promotion_range, current_media_time,
    effective_refresh_hz, hz_period_ns, media_target_time, media_tick_age, resolve_ca_target_secs,
    screen_max_refresh_hz,
};

const INITIAL_PERIOD_NS: u64 = 1_000_000_000 / 60;
const MODE_ACTIVE: u8 = 0;
const MODE_EXPIRED: u8 = 1;

fn coast_code(ticks_left: u8) -> u8 { ticks_left.saturating_add(MODE_EXPIRED) }

struct Callback {
    /// Even-odd sequence lock protecting `(target, fired_at)` for wait-free single-writer
    /// CoreVideo updates and coherent single-reader consumption on the main thread.
    seq: AtomicU64,
    consumed_seq: AtomicU64,
    target: AtomicU64,
    fired_at: AtomicU64,
    period_ns: AtomicU64,
    /// `MODE_ACTIVE` (0) = active wakes; `MODE_EXPIRED` (1) = coasting expired, stop pending;
    /// `n + 1` = coasting with `n` ticks left.
    coast: AtomicU8,
    /// Coalesces active-mode wakes until the main thread consumes `target`.
    wake_pending: AtomicBool,
    wake: crate::runtime::Waker,
    host_frequency: f64,
}

impl Callback {
    fn arm_active(&self) {
        self.coast.store(MODE_ACTIVE, Ordering::SeqCst);
        self.wake_pending.store(false, Ordering::SeqCst);
    }

    fn arm_coast(&self, ticks_left: u8) {
        self.coast.store(coast_code(ticks_left), Ordering::SeqCst);
        self.wake_pending.store(false, Ordering::SeqCst);
    }

    fn coast_expired(&self) -> bool {
        self.coast.load(Ordering::Acquire) == MODE_EXPIRED
    }

    /// Clears `wake_pending` before reading a coherent `(target, fired_at)` snapshot so a tick
    /// arriving after this read is guaranteed to wake the main thread and never pairs a stale
    /// target with a newer fire timestamp.
    #[cfg(test)]
    fn take_target(&self) -> (u64, u64) {
        let (target, fired_at, _) = self.take_target_seq();
        (target, fired_at)
    }

    /// Like `take_target`, also returning `Some((consumed_seq, prev_consumed_seq))` so an
    /// unchanged quiet display tick can restore the tick if no newer tick has arrived.
    fn take_target_seq(&self) -> (u64, u64, Option<(u64, u64)>) {
        self.wake_pending.store(false, Ordering::SeqCst);
        loop {
            let s1 = self.seq.load(Ordering::SeqCst);
            let prev = self.consumed_seq.load(Ordering::Relaxed);
            if s1 == prev {
                return (0, 0, None);
            }
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let target = self.target.load(Ordering::Relaxed);
            let fired_at = self.fired_at.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::SeqCst);
            if s1 == s2 {
                self.consumed_seq.store(s1, Ordering::Relaxed);
                return (target, fired_at, Some((s1, prev)));
            }
        }
    }

    /// Restores `consumed_seq` back to `prev` if no newer tick has overwritten `consumed`.
    fn unconsume(&self, consumed: u64, prev: u64) {
        if self.seq.load(Ordering::Acquire) == consumed {
            match self.consumed_seq.compare_exchange(consumed, prev, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) | Err(_) => {}
            }
        }
    }

    fn reset(&self) {
        self.coast.store(MODE_ACTIVE, Ordering::Relaxed);
        self.wake_pending.store(false, Ordering::Relaxed);
        let cur = self.seq.load(Ordering::Relaxed);
        self.consumed_seq.store(cur, Ordering::Relaxed);
        self.target.store(0, Ordering::Relaxed);
        self.fired_at.store(0, Ordering::Relaxed);
    }

    /// Handles one CoreVideo tick on the callback thread; returns whether to wake the main thread.
    fn on_tick(&self, target: u64, fired_at: u64) -> bool {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        self.target.store(target, Ordering::Relaxed);
        self.fired_at.store(fired_at, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::SeqCst);
        let prev = self.coast.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |m| {
            (m > MODE_EXPIRED).then(|| m - 1)
        });
        match prev {
            Ok(m) => m - 1 == MODE_EXPIRED,
            Err(MODE_ACTIVE) => !self.wake_pending.swap(true, Ordering::SeqCst),
            Err(_) => false,
        }
    }
}

enum NativeBackend {
    /// macOS 14+: single main-run-loop `NSView` `CADisplayLink` driving frame pacing and
    /// `CAFrameRateRange` ProMotion votes without a `CVDisplayLink` thread.
    Ca(CaDisplayLink),
    /// macOS 12–13 (or headless views without `NSView`): background-thread `CVDisplayLink`
    /// fallback paired with `PromotionHint`.
    Cv { link: CFRetained<CVDisplayLink>, promotion: PromotionHint },
}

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
    /// Saved rollback for the most recent `next_frame` claim so an unchanged quiet `DisplayTick`
    /// can release the vsync slot without advancing `last_target` or losing the tick.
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

fn create_cv_link(callback: &Callback) -> Result<CFRetained<CVDisplayLink>, (&'static str, i32)> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: valid out pointer; the Create Rule transfers one retained reference on status == 0.
    let status = unsafe { CVDisplayLink::create_with_active_cg_displays(NonNull::from(&mut raw)) };
    if status != 0 {
        return Err(("creation", status));
    }
    let Some(raw) = NonNull::new(raw) else {
        return Err(("creation", -1));
    };
    // SAFETY: `create_with_active_cg_displays` succeeded (`status == 0`), so non-null `raw` is a
    // +1 retained `CVDisplayLink` per the Create Rule.
    let link = unsafe { CFRetained::from_raw(raw) };
    // SAFETY: `tick` matches `CVDisplayLinkOutputCallback`, and `callback` stays at a stable heap
    // address (accessed only through interior-mutable atomics) until `detach_cv_link` stops
    // `link`, clears its output callback, and releases `link`.
    let status = unsafe {
        link.set_output_callback(Some(tick), std::ptr::from_ref(callback).cast_mut().cast())
    };
    if status != 0 {
        return Err(("callback", status));
    }
    Ok(link)
}

fn detach_cv_link(link: &CVDisplayLink) {
    // Unconditionally stop even when `DisplayLinkCore` believes the link is already `Stopped` so
    // CoreVideo joins any active callback thread before we detach `tick` and free `Box<Callback>`.
    link.stop();
    // SAFETY: passing `None` and null user info detaches the output callback so CoreVideo cannot
    // invoke `tick` with a dangling `Callback` pointer while releasing `CFRetained<CVDisplayLink>`.
    unsafe {
        link.set_output_callback(None, std::ptr::null_mut());
    }
}

/// Why the last display link couldn't be made or started, while no creation has succeeded since.
pub(crate) fn failure() -> Option<i32> { crate::sync::lock_unpoisoned(&LAST_FAILURE).map(|(status, _)| status) }

/// How a surface's frames are paced, from its display link (or the lack of one).
pub(crate) fn pacing(link: Option<&DisplayLink>, moving: bool) -> crate::frame::surface_stats::Pacing {
    let status = link.and_then(|l| l.attachment.failure_status()).or_else(failure);
    pacing_of(link.filter(|l| !l.is_broken()).map(|link| link.core.state()), status, moving)
}

/// Reads macOS Low Power Mode and thermal pressure (`NSProcessInfo`), applying to both
/// built-in and external displays.
fn power_state() -> (bool, ThermalState) {
    use objc2_foundation::{NSObjectProtocol, NSProcessInfo, NSProcessInfoThermalState};
    let info = NSProcessInfo::processInfo();
    let low_power = info.respondsToSelector(objc2::sel!(isLowPowerModeEnabled))
        && info.isLowPowerModeEnabled();
    let thermal = if info.respondsToSelector(objc2::sel!(thermalState)) {
        match info.thermalState() {
            NSProcessInfoThermalState::Fair => ThermalState::Fair,
            NSProcessInfoThermalState::Serious => ThermalState::Serious,
            NSProcessInfoThermalState::Critical => ThermalState::Critical,
            _ => ThermalState::Nominal,
        }
    } else {
        ThermalState::Nominal
    };
    (low_power, thermal)
}

unsafe extern "C-unwind" fn tick(
    _: NonNull<CVDisplayLink>, _: NonNull<CVTimeStamp>, output: NonNull<CVTimeStamp>,
    _: CVOptionFlags, _: NonNull<CVOptionFlags>, context: *mut c_void,
) -> CVReturn {
    // SAFETY: CoreVideo borrows the boxed context until DisplayLink::drop stops the link.
    let callback = unsafe { &*context.cast::<Callback>() };
    // SAFETY: CoreVideo provides a valid timestamp for this callback invocation.
    let output = unsafe { output.as_ref() };
    if let Some(ns) = cv_period_ns(output.videoRefreshPeriod, output.videoTimeScale) {
        callback.period_ns.store(ns, Ordering::Relaxed);
    }
    let host_now = CVGetCurrentHostTime();
    let target = if output.flags & CVTimeStampFlags::HostTimeValid.0 != 0 {
        output.hostTime
    } else {
        host_now + (callback.period_ns.load(Ordering::Relaxed) as f64 * 1e-9 * callback.host_frequency) as u64
    };
    // Coalesce a backed-up event loop; missed refreshes never become a catch-up burst.
    // Never call Window::request_redraw here: winit synchronously waits on the main
    // thread on macOS, which can itself be waiting in CVDisplayLinkStop.
    if callback.on_tick(target, host_now) { (callback.wake)(); }
    0
}

fn on_ca_tick(callback: &Callback, timestamp: f64, target_timestamp: f64, duration: f64) {
    if let Some(ns) = ca_period_ns(timestamp, target_timestamp, duration) {
        callback.period_ns.store(ns, Ordering::Relaxed);
    }
    let media_now = current_media_time();
    let fallback_ns = callback.period_ns.load(Ordering::Relaxed);
    let target_secs =
        resolve_ca_target_secs(target_timestamp, timestamp, duration, media_now, fallback_ns);
    let target_bits = if target_secs.is_finite() && target_secs > 0.0 { target_secs.to_bits() } else { 0 };
    let fired_bits = if media_now.is_finite() && media_now > 0.0 { media_now.to_bits() } else { 0 };
    if callback.on_tick(target_bits, fired_bits) { (callback.wake)(); }
}

fn create_backend(window: &Window, callback: &Arc<Callback>) -> Result<NativeBackend, (&'static str, i32)> {
    let cb = Arc::clone(callback);
    if let Some(ca) = CaDisplayLink::new(window, move |ts, target_ts, dur| on_ca_tick(&cb, ts, target_ts, dur)) {
        return Ok(NativeBackend::Ca(ca));
    }
    Ok(NativeBackend::Cv { link: create_cv_link(callback)?, promotion: PromotionHint::new(window) })
}

impl DisplayLink {
    /// True only while actively driving redraws (`LinkState::Active`); false while `Coasting` or `Stopped`.
    pub(crate) fn paced(&self) -> bool { self.core.paced() }

    pub(crate) fn refresh_hz(&self) -> f64 {
        let period = Duration::from_nanos(self.callback.period_ns.load(Ordering::Relaxed));
        let mut core = self.core.clone();
        core.set_period(period);
        core.refresh_hz()
    }

    fn sync_period(&mut self) {
        let ns = self.callback.period_ns.load(Ordering::Relaxed);
        self.core.set_period(Duration::from_nanos(ns));
    }

    fn sync_promotion(&mut self, now: Instant) {
        let running = self.core.hardware_running();
        let desired = running.then(|| {
            let hz = effective_refresh_hz(
                self.core.hw_period(),
                self.core.cap_period_at(now),
                self.screen_max_hz,
            );
            compute_promotion_range(hz, true)
        }).flatten();
        match &mut self.backend {
            Some(NativeBackend::Ca(ca)) if running => ca.set_desired_range(desired),
            Some(NativeBackend::Cv { promotion, .. }) => promotion.sync(desired),
            Some(NativeBackend::Ca(_)) | None => {}
        }
    }

    /// Whether a non-zero CoreVideo status broke this handle and its `Option<DisplayLink>` slot
    /// should be cleared to `None` so `DisplayLink::retry` recreates it.
    pub(crate) fn is_broken(&self) -> bool { self.attachment.is_broken() }

    pub(crate) fn new(window: &Window, wake: crate::runtime::Waker) -> Option<Self> {
        let observer_wake = Arc::clone(&wake);
        let callback = Arc::new(Callback {
            seq: AtomicU64::new(0),
            consumed_seq: AtomicU64::new(0),
            target: AtomicU64::new(0),
            fired_at: AtomicU64::new(0),
            period_ns: AtomicU64::new(INITIAL_PERIOD_NS),
            coast: AtomicU8::new(MODE_ACTIVE),
            wake_pending: AtomicBool::new(false),
            wake,
            host_frequency: CVGetHostClockFrequency(),
        });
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
        if !retry_due(*crate::sync::lock_unpoisoned(&LAST_FAILURE), crate::time::now()) { return None; }
        Self::new(window, wake)
    }

    /// Updates the display binding on move/resize/scale changes, or rebuilds if a sleep/wake or
    /// screen-parameter notification marked the link stale. Clears `*slot` on failure.
    pub(crate) fn update_slot(slot: &mut Option<Self>, window: &Window) {
        let Some(pacing) = slot.as_mut() else { return };
        pacing.update_display(window);
        if pacing.is_broken() {
            *slot = None;
        }
    }

    /// Unconditionally rebuilds an existing link on uncover / `WindowEvent::Occluded(false)` (even
    /// when `CGDirectDisplayID` and `NSView*` are unchanged), or creates a new link if missing.
    pub(crate) fn rebuild_or_create_slot(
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
    pub(crate) fn refresh_stale_slot(slot: &mut Option<Self>, window: &Window) -> bool {
        let Some(pacing) = slot.as_mut() else { return false };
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
    pub(crate) fn next_frame_slot(
        slot: &mut Option<Self>,
        window: &Window,
        before_claim: impl FnOnce(&mut Self),
    ) -> Opportunity {
        let Some(pacing) = slot.as_mut() else { return Opportunity::Now };
        if pacing.wake_signal.take_stale() && !pacing.rebuild(window) {
            *slot = None;
            return Opportunity::Now;
        }
        before_claim(pacing);
        let opp = pacing.next_frame();
        if pacing.is_broken() {
            *slot = None;
        }
        opp
    }

    /// Starts a previously deferred quiet-timer frame's link, clearing `*slot` on failure.
    pub(crate) fn start_deferred_slot(slot: &mut Option<Self>, window: &Window) {
        drop(Self::next_frame_slot(slot, window, |_| {}));
    }

    /// Refreshes if stale and starts/resumes the link, clearing `*slot` on failure.
    pub(crate) fn start_slot(slot: &mut Option<Self>, window: &Window) -> bool {
        let Some(pacing) = slot.as_mut() else { return false };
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

    fn stop_backend(&mut self) {
        match &mut self.backend {
            Some(NativeBackend::Ca(ca)) => ca.set_paused(true),
            Some(NativeBackend::Cv { link, promotion }) => {
                link.stop();
                promotion.sync(None);
            }
            None => {}
        }
    }

    fn stop_and_detach_link(&mut self) {
        if let Some(backend) = self.backend.take() {
            match backend {
                NativeBackend::Ca(mut ca) => ca.invalidate(),
                NativeBackend::Cv { link, mut promotion } => {
                    detach_cv_link(&link);
                    drop(link);
                    promotion.invalidate();
                }
            }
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
        let now = crate::time::now();
        for effect in step_attachment(&mut self.attachment, AttachmentEvent::Failed { status }) {
            match effect {
                AttachmentEffect::StopAndDetachLink => self.stop_and_detach_link(),
                AttachmentEffect::ResetCore => {
                    self.core.start_failed();
                    drop(self.core.take_urgent());
                    self.core.reset_display_drain();
                }
                AttachmentEffect::RecordFailure { status } => record_failure(what, status, now),
                AttachmentEffect::ClearFailure | AttachmentEffect::CreateLink { .. } | AttachmentEffect::RestartLink => {}
            }
        }
    }

    fn detach(&mut self) {
        for effect in step_attachment(&mut self.attachment, AttachmentEvent::Detach) {
            if effect == AttachmentEffect::StopAndDetachLink { self.stop_and_detach_link(); }
        }
        // Defensive guarantee: even after an unwind, no link outlives `Drop` referencing `callback`.
        self.stop_and_detach_link();
    }

    /// Unconditionally stops/detaches or invalidates the current display link and recreates it for
    /// `window` — even when `CGDirectDisplayID` and `NSView*` stay unchanged after sleep/wake.
    fn rebuild(&mut self, window: &Window) -> bool {
        drop(self.wake_signal.take_stale());
        let was_active = self.core.paced();
        let mut create_restart = None;
        for effect in step_attachment(&mut self.attachment, AttachmentEvent::Rebuild { was_active }) {
            match effect {
                AttachmentEffect::StopAndDetachLink => self.stop_and_detach_link(),
                AttachmentEffect::ResetCore => self.reset_core_for_rebuild(),
                AttachmentEffect::CreateLink { restart } => create_restart = Some(restart),
                AttachmentEffect::ClearFailure | AttachmentEffect::RestartLink | AttachmentEffect::RecordFailure { .. } => {}
            }
        }
        let Some(restart) = create_restart else { return self.attachment.is_attached(); };
        match create_backend(window, &self.callback) {
            Ok(new_backend) => {
                self.backend = Some(new_backend);
                self.display = None;
                let mut should_restart = false;
                for effect in step_attachment(&mut self.attachment, AttachmentEvent::Rebuilt { restart }) {
                    match effect {
                        AttachmentEffect::ClearFailure => clear_failure(),
                        AttachmentEffect::RestartLink => should_restart = true,
                        AttachmentEffect::StopAndDetachLink | AttachmentEffect::ResetCore | AttachmentEffect::CreateLink { .. } | AttachmentEffect::RecordFailure { .. } => {}
                    }
                }
                self.apply_display(window);
                if should_restart { return self.start(); }
                true
            }
            Err((what, status)) => { self.record_attachment_failure(what, status); false }
        }
    }

    /// AppKit monitor lookup is only needed on creation and display/visibility changes.
    fn update_display(&mut self, window: &Window) {
        if self.wake_signal.take_stale() {
            drop(self.rebuild(window));
            return;
        }
        self.apply_display(window);
    }

    fn apply_display(&mut self, window: &Window) {
        if let Some(NativeBackend::Ca(ca)) = &self.backend
            && !ca.matches_view(window)
        {
            drop(self.rebuild(window));
            return;
        }
        self.screen_max_hz = screen_max_refresh_hz(window);
        let monitor = window.current_monitor();
        let display = monitor.as_ref().map(|m| m.native_id());
        let changed = display != self.display;
        let nominal = match &mut self.backend {
            Some(NativeBackend::Cv { link, promotion }) => {
                promotion.set_view(window);
                if changed && let Some(display) = display {
                    link.set_current_cg_display(display);
                }
                (changed || !self.core.hardware_running())
                    .then(|| nominal_period_ns(link.nominal_output_video_refresh_period()))
                    .flatten()
            }
            Some(NativeBackend::Ca(_)) | None => None,
        };
        if changed {
            self.display = display;
            self.core.reset_display_drain();
        }
        if (changed || !self.core.hardware_running())
            && let Some(ns) = nominal
                .or_else(|| monitor.as_ref().and_then(|m| m.refresh_rate_millihertz()).and_then(millihertz_period_ns))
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
                LinkEffect::StartLink => match &mut self.backend {
                    Some(NativeBackend::Ca(_)) => {
                        self.callback.arm_active();
                        // Refresh power/thermal and sync CAFrameRateRange BEFORE unpausing.
                        self.refresh_power_state(crate::time::now());
                        if let Some(NativeBackend::Ca(ca)) = &mut self.backend {
                            ca.set_paused(false);
                        }
                        self.wake_signal.set_hw_running(true);
                    }
                    Some(NativeBackend::Cv { link, .. }) => {
                        self.callback.arm_active();
                        let status = link.start();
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
    pub(crate) fn admit_once(&mut self) { self.core.admit_once(); }

    /// Consumes any pending one-shot urgent admission when a frame draws without `next_frame`.
    pub(crate) fn consume_urgent(&mut self) { drop(self.core.take_urgent()); }

    /// Whether a one-shot urgent admission is currently armed.
    pub(crate) fn is_urgent(&self) -> bool { self.core.is_urgent() }

    /// Claims one display opportunity: a tick and its target presentation time, or at once
    /// when the surface has rested (`rested`) or one-shot urgent admission bypassed `Wait`.
    /// Consume before rendering so a tick arriving during rendering can queue the next opportunity.
    pub(crate) fn next_frame(&mut self) -> Opportunity {
        self.last_claim = None;
        let was_coasting = !self.core.paced();
        if !self.start() {
            drop(self.core.take_urgent());
            return Opportunity::Now;
        }
        let (raw_target, raw_fired, consumed) = self.callback.take_target_seq();
        let now = crate::time::now();
        if power_poll_due(self.last_power_check, now) {
            self.refresh_power_state(now);
        }
        self.sync_period();
        let tick = (raw_target != 0).then(|| match &self.backend {
            Some(NativeBackend::Ca(_)) => {
                let media_now = current_media_time();
                let age = media_tick_age(media_now, f64::from_bits(raw_fired));
                let target = media_target_time(now, media_now, f64::from_bits(raw_target));
                let lead = target.saturating_duration_since(now);
                tick_is_fresh(age, lead, self.core.hw_period(), was_coasting).then_some(target)
            }
            Some(NativeBackend::Cv { .. }) | None => {
                let host_now = CVGetCurrentHostTime();
                let age = if raw_fired != 0 && host_now >= raw_fired {
                    Duration::from_secs_f64((host_now - raw_fired) as f64 / self.callback.host_frequency)
                } else {
                    Duration::ZERO
                };
                let target = target_time(now, host_now, raw_target, self.callback.host_frequency);
                let lead = target.saturating_duration_since(now);
                tick_is_fresh(age, lead, self.core.hw_period(), was_coasting).then_some(target)
            }
        }).flatten();
        let (opportunity, rollback) = self.core.claim_with_rollback(tick, now);
        if opportunity.target().is_some() {
            self.last_claim = Some((rollback, consumed));
        }
        self.sync_promotion(now);
        opportunity
    }

    /// Rolls back the tentative claim from `next_frame` when a quiet `DisplayTick` produced no
    /// visual change and skipped acquiring/presenting a drawable.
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
        let mut core = self.core.clone();
        core.set_period(Duration::from_nanos(self.callback.period_ns.load(Ordering::Relaxed)));
        core.defers_start(now)
    }

    /// The tick after `now`, as if the link were running.
    pub(crate) fn tick_after(&self, now: Instant) -> Instant {
        let mut core = self.core.clone();
        core.set_period(Duration::from_nanos(self.callback.period_ns.load(Ordering::Relaxed)));
        core.tick_after(now)
    }

    pub(crate) fn with_ambient_period(mut self, period: Option<Duration>) -> Self { self.core.set_ambient_period(period); self }
    pub(crate) fn with_unfocused_period(mut self, period: Option<Duration>) -> Self { self.core.set_unfocused_period(period); self }
    pub(crate) fn with_focused(mut self, focused: bool) -> Self { self.core.set_focused(focused); self }
    pub(crate) fn set_focused(&mut self, focused: bool) { self.core.set_focused(focused); self.sync_promotion(crate::time::now()); }
    pub(crate) fn note_input(&mut self, at: Instant) { self.core.note_input(at); self.sync_promotion(at); }
    pub(crate) fn presented(&mut self, at: Instant) { self.last_claim = None; self.core.presented(at); self.sync_promotion(at); }
    pub(crate) fn note_submitted(&mut self, drawable_seq: u64, target: Instant, cpu_work: Duration) { self.sync_period(); self.core.note_submitted(drawable_seq, target, cpu_work); }
    pub(crate) fn note_presented(&mut self, drawable_seq: u64, presented_at: Option<Instant>) { self.sync_period(); self.core.note_presented(drawable_seq, presented_at); }

    pub(crate) fn note_transactional_frame(&mut self) { self.core.note_transactional_frame(); }

    pub(crate) fn reset_drain(&mut self) { self.core.reset_drain(); }

    /// Keeps an active link coasting briefly (~150 ms) with zero draws and zero presents after
    /// a visible window settles idle. A stopped link stays stopped.
    pub(crate) fn coast(&mut self) {
        self.last_claim = None;
        self.sync_period();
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
        if let Some(NativeBackend::Cv { promotion, .. }) = &mut self.backend {
            promotion.sync(None);
        }
    }
}

impl Drop for DisplayLink {
    fn drop(&mut self) {
        drop(self.observers.take());
        self.detach();
    }
}

fn cv_period_ns(value: i64, scale: i32) -> Option<u64> {
    if value <= 0 || scale <= 0 { return None; }
    let period = Duration::try_from_secs_f64(value as f64 / scale as f64).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

fn nominal_period_ns(time: CVTime) -> Option<u64> {
    if time.flags & CVTimeFlags::IsIndefinite.0 != 0 { return None; }
    cv_period_ns(time.timeValue, time.timeScale)
}

fn millihertz_period_ns(mhz: u32) -> Option<u64> {
    if mhz == 0 { return None; }
    let period = Duration::try_from_secs_f64(1000.0 / f64::from(mhz)).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

fn target_time(now: Instant, host_now: u64, host_target: u64, frequency: f64) -> Instant {
    let delta = Duration::from_secs_f64(host_target.abs_diff(host_now) as f64 / frequency);
    if host_target >= host_now { now + delta } else { now - delta }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_time_converts_future_and_past_host_timestamps() {
        let t = crate::time::now();
        let ms = |n| t + Duration::from_millis(n);
        assert_eq!(target_time(t, 100, 116, 1000.0), ms(16));
        assert_eq!(target_time(ms(32), 132, 116, 1000.0), ms(16));
    }

    #[test]
    fn nominal_and_monitor_refresh_periods_seed_the_display_rate() {
        let ns_120 = nominal_period_ns(CVTime { timeValue: 1, timeScale: 120, flags: 0 }).unwrap();
        assert!((1.0 / Duration::from_nanos(ns_120).as_secs_f64() - 120.0).abs() < 0.01);
        let ns_ntsc = nominal_period_ns(CVTime { timeValue: 1001, timeScale: 60000, flags: 0 }).unwrap();
        assert!((1.0 / Duration::from_nanos(ns_ntsc).as_secs_f64() - 59.94).abs() < 0.01);
        assert_eq!(nominal_period_ns(CVTime { timeValue: 1, timeScale: 120, flags: CVTimeFlags::IsIndefinite.0 }), None);
        assert_eq!(nominal_period_ns(CVTime { timeValue: 0, timeScale: 120, flags: 0 }), None);
        assert_eq!(nominal_period_ns(CVTime { timeValue: 1, timeScale: 0, flags: 0 }), None);
        assert_eq!(millihertz_period_ns(120_000), Some(ns_120));
        assert_eq!(millihertz_period_ns(0), None);
    }

    #[test]
    fn callback_coasting_refreshes_target_silently_and_wakes_once_on_expiry() {
        let cb = Callback {
            seq: AtomicU64::new(0),
            consumed_seq: AtomicU64::new(0),
            target: AtomicU64::new(0),
            fired_at: AtomicU64::new(0),
            period_ns: AtomicU64::new(INITIAL_PERIOD_NS),
            coast: AtomicU8::new(MODE_ACTIVE),
            wake_pending: AtomicBool::new(false),
            wake: Arc::new(|| {}),
            host_frequency: 1_000_000_000.0,
        };
        // Active mode coalesces wakes until take_target consumes them.
        assert!(cb.on_tick(100, 10));
        assert!(!cb.on_tick(200, 20));
        assert_eq!(cb.take_target(), (200, 20));
        assert!(cb.on_tick(300, 30));

        // Coasting for 3 ticks keeps refreshing target without waking until tick 3.
        cb.arm_coast(3);
        assert!(!cb.coast_expired());
        assert!(!cb.on_tick(400, 40));
        assert!(!cb.coast_expired());
        assert!(!cb.on_tick(500, 50));
        assert!(!cb.coast_expired());
        assert!(cb.on_tick(600, 60), "final coasting tick sends one wake to stop");
        assert!(cb.coast_expired());
        assert!(!cb.on_tick(700, 70), "further ticks after expiry send no extra wakes");

        // Resuming Active before stop_expired preserves the fresh target and re-arms wakes.
        cb.arm_active();
        assert!(!cb.coast_expired());
        assert_eq!(cb.take_target(), (700, 70));
        assert_eq!(cb.take_target(), (0, 0), "consuming twice without a new tick returns (0, 0)");
        assert!(cb.on_tick(800, 80), "next active tick wakes cleanly with no lost wake");
    }

    #[test]
    fn callback_concurrent_on_tick_and_take_target_never_tears_snapshot() {
        let cb = Arc::new(Callback {
            seq: AtomicU64::new(0),
            consumed_seq: AtomicU64::new(0),
            target: AtomicU64::new(0),
            fired_at: AtomicU64::new(0),
            period_ns: AtomicU64::new(INITIAL_PERIOD_NS),
            coast: AtomicU8::new(MODE_ACTIVE),
            wake_pending: AtomicBool::new(false),
            wake: Arc::new(|| {}),
            host_frequency: 1_000_000_000.0,
        });
        let writer_cb = Arc::clone(&cb);
        let writer = std::thread::spawn(move || {
            for i in 1..=20_000u64 {
                writer_cb.on_tick(i * 1000 + 24, i * 1000);
            }
        });
        let mut last_fired = 0u64;
        while !writer.is_finished() {
            let (target, fired) = cb.take_target();
            if target != 0 {
                assert_eq!(target, fired + 24, "target and fired_at must come from the same tick");
                assert!(fired >= last_fired, "tick timestamps must not move backwards");
                last_fired = fired;
            }
        }
        writer.join().unwrap();
        let (target, fired) = cb.take_target();
        if target != 0 {
            assert_eq!(target, fired + 24, "final snapshot must stay coherent");
        }
    }

    #[test]
    fn failure_and_pacing_tolerate_poisoned_last_failure_mutex() {
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = LAST_FAILURE.lock().unwrap();
            panic!("poison last_failure");
        })).is_err());
        assert!(LAST_FAILURE.is_poisoned());
        let _ = failure();
        let _ = pacing(None, true);
        LAST_FAILURE.clear_poison();
    }

    #[test]
    fn detach_cv_link_is_safe_and_idempotent_while_stopped() {
        let cb = Box::new(Callback {
            seq: AtomicU64::new(0),
            consumed_seq: AtomicU64::new(0),
            target: AtomicU64::new(0),
            fired_at: AtomicU64::new(0),
            period_ns: AtomicU64::new(INITIAL_PERIOD_NS),
            coast: AtomicU8::new(MODE_ACTIVE),
            wake_pending: AtomicBool::new(false),
            wake: Arc::new(|| {}),
            host_frequency: CVGetHostClockFrequency(),
        });
        let Ok(link) = create_cv_link(&cb) else {
            // Headless Mac / all displays asleep: CoreVideo has no active CGDisplay to attach.
            return;
        };
        detach_cv_link(&link);
        detach_cv_link(&link);
        drop(link);
        drop(cb);
    }

    #[test]
    fn on_ca_tick_updates_period_coalesces_wakes_and_coasts_cleanly() {
        use std::sync::atomic::AtomicUsize;
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let cb = Callback {
            seq: AtomicU64::new(0),
            consumed_seq: AtomicU64::new(0),
            target: AtomicU64::new(0),
            fired_at: AtomicU64::new(0),
            period_ns: AtomicU64::new(INITIAL_PERIOD_NS),
            coast: AtomicU8::new(MODE_ACTIVE),
            wake_pending: AtomicBool::new(false),
            wake: Arc::new(move || { wakes_cb.fetch_add(1, Ordering::SeqCst); }),
            host_frequency: CVGetHostClockFrequency(),
        };
        let period_120 = 1.0 / 120.0;
        on_ca_tick(&cb, 100.0, 100.0 + period_120, period_120);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        let ns_120 = cb.period_ns.load(Ordering::Relaxed);
        assert!((1.0 / Duration::from_nanos(ns_120).as_secs_f64() - 120.0).abs() < 0.01);

        // Coalesced second active tick updates target without an extra wake.
        on_ca_tick(&cb, 100.0 + period_120, 100.0 + 2.0 * period_120, period_120);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        let (target_bits, fired_bits) = cb.take_target();
        assert_eq!(f64::from_bits(target_bits), 100.0 + 2.0 * period_120);
        assert!(f64::from_bits(fired_bits) > 0.0);

        // Coasting suppresses wakes until the final tick expires.
        cb.arm_coast(2);
        on_ca_tick(&cb, 101.0, 101.0 + period_120, period_120);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(!cb.coast_expired());
        on_ca_tick(&cb, 101.0 + period_120, 101.0 + 2.0 * period_120, period_120);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        assert!(cb.coast_expired());
    }

}

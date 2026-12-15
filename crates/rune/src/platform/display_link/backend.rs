#![allow(deprecated)] // CVDisplayLink fallback supports macOS 12–13 alongside winit.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVDisplayLink, CVGetCurrentHostTime, CVGetHostClockFrequency, CVOptionFlags, CVReturn,
    CVTimeStamp, CVTimeStampFlags,
};
use winit::window::Window;

use super::callback::Callback;
use super::timing::{cv_period_ns, nominal_period_ns, target_time};
use crate::platform::display_link_machine::{ThermalState, tick_is_fresh_for_scroll};
use crate::platform::promotion::{
    CaDisplayLink, CaTickResolution, FrameRateRange, PromotionHint, ca_actual_interval_ns,
    ca_period_ns, current_media_time, promotion_hint_range, resolve_ca_target_secs,
    resolve_ca_tick,
};
use crate::time::Instant;

pub(super) enum NativeBackend {
    /// macOS 14+: single main-run-loop `NSView` `CADisplayLink` driving frame pacing and
    /// `CAFrameRateRange` ProMotion votes without a `CVDisplayLink` thread.
    Ca(CaDisplayLink),
    /// macOS 12–13 (or headless views without `NSView`): background-thread `CVDisplayLink`
    /// fallback paired with `PromotionHint`.
    Cv {
        link: CFRetained<CVDisplayLink>,
        promotion: PromotionHint,
    },
}

impl NativeBackend {
    pub(super) fn is_ca(&self) -> bool {
        matches!(self, Self::Ca(_))
    }

    pub(super) fn unpause_ca(&mut self) {
        if let Self::Ca(ca) = self {
            ca.set_paused(false);
        }
    }

    pub(super) fn start_cv(&self) -> Option<i32> {
        match self {
            Self::Cv { link, .. } => Some(link.start()),
            Self::Ca(_) => None,
        }
    }

    pub(super) fn sync_promotion(&mut self, active: bool, desired: Option<FrameRateRange>) {
        let desired = active.then_some(desired).flatten();
        match self {
            Self::Ca(ca) => ca.set_desired_range(desired),
            Self::Cv { promotion, .. } => {
                // `PromotionHint` is a sidecar `CADisplayLink` used only to vote > 60 Hz ProMotion
                // beside `CVDisplayLink`; sub-60 Hz ranges only pace callbacks on `CaDisplayLink`
                // and must not allocate a sidecar link on 60 Hz displays.
                promotion.sync(promotion_hint_range(desired));
            }
        }
    }

    /// Re-asserts an active `CAFrameRateRange` vote on `CADisplayLink` (for example on window
    /// focus gain) by bouncing through `CAFrameRateRangeDefault` when `desired.is_some()` so both
    /// `CaLinkState` and QuartzCore perform a real transition into `NSDisplayLink1`.
    pub(super) fn reassert_promotion(&mut self, active: bool, desired: Option<FrameRateRange>) {
        let desired = active.then_some(desired).flatten();
        match self {
            Self::Ca(ca) => {
                if desired.is_some() {
                    ca.set_desired_range(None);
                }
                ca.set_desired_range(desired);
            }
            Self::Cv { promotion, .. } => {
                promotion.sync(promotion_hint_range(desired));
            }
        }
    }

    pub(super) fn stop(&mut self) {
        match self {
            Self::Ca(ca) => {
                ca.set_paused(true);
                ca.set_desired_range(None);
            }
            Self::Cv { link, promotion } => {
                link.stop();
                promotion.sync(None);
            }
        }
    }

    pub(super) fn detach(self) {
        match self {
            Self::Ca(mut ca) => ca.invalidate(),
            Self::Cv {
                link,
                mut promotion,
            } => {
                detach_cv_link(&link);
                drop(link);
                promotion.invalidate();
            }
        }
    }

    pub(super) fn clear_cv_promotion(&mut self) {
        if let Self::Cv { promotion, .. } = self {
            promotion.sync(None);
        }
    }

    pub(super) fn ca_view_mismatch(&self, window: &Window) -> bool {
        matches!(self, Self::Ca(ca) if !ca.matches_view(window))
    }

    pub(super) fn apply_cv_display(
        &mut self,
        window: &Window,
        display: Option<u32>,
        changed: bool,
        hardware_running: bool,
    ) -> Option<u64> {
        match self {
            Self::Cv { link, promotion } => {
                promotion.set_view(window);
                if changed && let Some(display) = display {
                    link.set_current_cg_display(display);
                }
                (changed || !hardware_running)
                    .then(|| nominal_period_ns(link.nominal_output_video_refresh_period()))
                    .flatten()
            }
            Self::Ca(_) => None,
        }
    }
}

pub(super) fn host_clock_frequency() -> f64 {
    CVGetHostClockFrequency()
}

pub(super) fn create_cv_link(
    callback: &Callback,
) -> Result<CFRetained<CVDisplayLink>, (&'static str, i32)> {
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

pub(super) fn detach_cv_link(link: &CVDisplayLink) {
    // Unconditionally stop even when `DisplayLinkCore` believes the link is already `Stopped` so
    // CoreVideo joins any active callback thread before we detach `tick` and free `Box<Callback>`.
    link.stop();
    // SAFETY: passing `None` and null user info detaches the output callback so CoreVideo cannot
    // invoke `tick` with a dangling `Callback` pointer while releasing `CFRetained<CVDisplayLink>`.
    unsafe {
        link.set_output_callback(None, std::ptr::null_mut());
    }
}

/// Reads macOS Low Power Mode and thermal pressure (`NSProcessInfo`), applying to both
/// built-in and external displays.
pub(super) fn power_state() -> (bool, ThermalState) {
    use objc2_foundation::{NSObjectProtocol, NSProcessInfo, NSProcessInfoThermalState};
    let info = NSProcessInfo::processInfo();
    let low_power =
        info.respondsToSelector(objc2::sel!(isLowPowerModeEnabled)) && info.isLowPowerModeEnabled();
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
    _: NonNull<CVDisplayLink>,
    _: NonNull<CVTimeStamp>,
    output: NonNull<CVTimeStamp>,
    _: CVOptionFlags,
    _: NonNull<CVOptionFlags>,
    context: *mut c_void,
) -> CVReturn {
    // SAFETY: CoreVideo borrows the boxed context until DisplayLink::drop stops the link.
    let callback = unsafe { &*context.cast::<Callback>() };
    if callback.is_stopped() {
        return 0;
    }
    // SAFETY: CoreVideo provides a valid timestamp for this callback invocation.
    let output = unsafe { output.as_ref() };
    if let Some(ns) = cv_period_ns(output.videoRefreshPeriod, output.videoTimeScale) {
        callback.period_ns.store(ns, Ordering::Relaxed);
    }
    let host_now = CVGetCurrentHostTime();
    let target = if output.flags & CVTimeStampFlags::HostTimeValid.0 != 0 {
        output.hostTime
    } else {
        host_now
            + (callback.period_ns.load(Ordering::Relaxed) as f64 * 1e-9 * callback.host_frequency)
                as u64
    };
    // Coalesce a backed-up event loop; missed refreshes never become a catch-up burst.
    // Never call Window::request_redraw here: winit synchronously waits on the main
    // thread on macOS, which can itself be waiting in CVDisplayLinkStop.
    if callback.on_tick(target, host_now) {
        (callback.wake)();
    }
    0
}

pub(super) fn on_ca_tick(
    callback: &Callback,
    timestamp: f64,
    target_timestamp: f64,
    duration: f64,
) {
    if callback.is_stopped() {
        return;
    }
    if let Some(ns) = ca_period_ns(timestamp, target_timestamp, duration) {
        callback.period_ns.store(ns, Ordering::Relaxed);
    }
    callback.actual_period_ns.store(
        ca_actual_interval_ns(timestamp, target_timestamp).unwrap_or(0),
        Ordering::Relaxed,
    );
    let media_now = current_media_time();
    let target_lagged = target_timestamp.is_finite()
        && target_timestamp > 0.0
        && media_now.is_finite()
        && target_timestamp <= media_now;
    callback
        .target_lagged
        .store(target_lagged, Ordering::Relaxed);
    let fallback_ns = callback.period_ns.load(Ordering::Relaxed);
    let target_secs = resolve_ca_target_secs(
        target_timestamp,
        timestamp,
        duration,
        media_now,
        fallback_ns,
    );
    let target_bits = if target_secs.is_finite() && target_secs > 0.0 {
        target_secs.to_bits()
    } else {
        0
    };
    let fired_bits = if media_now.is_finite() && media_now > 0.0 {
        media_now.to_bits()
    } else {
        0
    };
    if callback.on_tick(target_bits, fired_bits) {
        (callback.wake)();
    }
}

pub(super) fn create_backend(
    window: &Window,
    callback: &Arc<Callback>,
) -> Result<NativeBackend, (&'static str, i32)> {
    let cb = Arc::clone(callback);
    if let Some(ca) = CaDisplayLink::new(window, move |ts, target_ts, dur| {
        on_ca_tick(&cb, ts, target_ts, dur)
    }) {
        return Ok(NativeBackend::Ca(ca));
    }
    Ok(NativeBackend::Cv {
        link: create_cv_link(callback)?,
        promotion: PromotionHint::new(window),
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_tick(
    backend: Option<&NativeBackend>,
    now: Instant,
    raw_target: u64,
    raw_fired: u64,
    host_frequency: f64,
    hw_period: Duration,
    was_coasting: bool,
    precise_scroll: bool,
    ca_phase_shift: &mut bool,
) -> CaTickResolution {
    if raw_target == 0 {
        return CaTickResolution {
            target: None,
            stale: false,
            phase_shifted: false,
            tick_age_us: 0,
            raw_lead_us: 0,
        };
    }
    match backend {
        Some(NativeBackend::Ca(_)) => resolve_ca_tick(
            now,
            current_media_time(),
            raw_target,
            raw_fired,
            hw_period,
            was_coasting,
            precise_scroll,
            ca_phase_shift,
        ),
        Some(NativeBackend::Cv { .. }) | None => {
            let host_now = CVGetCurrentHostTime();
            let age = if raw_fired != 0 && host_now >= raw_fired {
                Duration::from_secs_f64((host_now - raw_fired) as f64 / host_frequency)
            } else {
                Duration::ZERO
            };
            let target = target_time(now, host_now, raw_target, host_frequency);
            let lead = target.saturating_duration_since(now);
            let tick_age_us = age.as_micros().min(u128::from(u32::MAX)) as u32;
            let raw_lead_us = if host_frequency.is_finite() && host_frequency > 0.0 {
                let delta_us = if raw_target >= host_now {
                    (raw_target - host_now) as f64 / host_frequency * 1_000_000.0
                } else {
                    -((host_now - raw_target) as f64 / host_frequency * 1_000_000.0)
                };
                delta_us
                    .round()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
            } else {
                0
            };
            if tick_is_fresh_for_scroll(age, lead, hw_period, was_coasting, precise_scroll) {
                CaTickResolution {
                    target: Some(target),
                    stale: false,
                    phase_shifted: false,
                    tick_age_us,
                    raw_lead_us,
                }
            } else {
                CaTickResolution {
                    target: None,
                    stale: true,
                    phase_shifted: false,
                    tick_age_us,
                    raw_lead_us,
                }
            }
        }
    }
}

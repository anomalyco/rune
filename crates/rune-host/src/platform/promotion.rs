//! macOS 14+ unified `NSView` `CADisplayLink` adapter and ProMotion `CAFrameRateRange` policy.
//!
//! On macOS 14+ (runtime-checked via `-[NSView respondsToSelector:@selector(displayLinkWithTarget:selector:)]`),
//! [`CaDisplayLink`] attaches a single `CADisplayLink` on `NSRunLoop.mainRunLoop` in
//! `NSRunLoopCommonModes` to drive BOTH frame pacing (via `timestamp` / `targetTimestamp` /
//! `duration` on the `CACurrentMediaTime` clock) AND ProMotion `preferredFrameRateRange` votes,
//! eliminating the background `CVDisplayLink` thread and duplicate second link on 120 Hz panels.
//!
//! When an active unified link is uncapped at `<= 60.5 Hz` (60 Hz panels) or capped in the 60 Hz
//! band (Low Power Mode, `ThermalState::Fair` unsteered, or `ThermalState::Serious` steered),
//! `preferredFrameRateRange` resets to `CAFrameRateRangeDefault` (`{0, 0, 0}`) while the link stays
//! unpaused to pace frames. When an explicit sub-60 Hz cap is active (`ambient_fps`,
//! `unfocused_fps`, `ThermalState::Serious` 30 Hz ambient, or `ThermalState::Critical` 30 Hz
//! steered / 20 Hz ambient) — even on 60 Hz panels — `preferredFrameRateRange` votes a bounded
//! sub-60 Hz range so QuartzCore delivers ticks at the capped cadence in hardware instead of waking
//! `NSRunLoop.mainRunLoop` at 60/120 Hz. Pausing (`paused = true`) stops ticks and votes immediately
//! on settle, and `invalidate()` detaches from the run loop and releases `CADisplayLink`'s strong
//! retain on its target so no retain cycle forms.
//!
//! On macOS 12–13 (or headless views without `NSView`), `DisplayLink` falls back to
//! `CVDisplayLink` paired with [`PromotionHint`].

use std::time::Duration;

use super::display_link_machine::{min_tick_lead, tick_is_fresh_for_scroll};
use crate::machine::Effects;
use crate::time::Instant;

/// Refresh-rate threshold above which a ProMotion `CAFrameRateRange` vote is requested.
///
/// Sits half a hertz above 60 Hz so exact 60 Hz panels, 59.94 Hz NTSC outputs, slight EDID pixel
/// clock drift, and nanosecond integer truncation from `LOW_POWER_FRAME`
/// (`1_000_000_000 / 60 = 16_666_666 ns`, ~`60.0000024 Hz`) all evaluate to `None`.
#[doc(hidden)] pub const HIGH_REFRESH_THRESHOLD_HZ: f64 = 60.5;

/// Refresh-rate threshold below which an explicit rate cap votes a hardware sub-60 Hz
/// `CAFrameRateRange` on `CaDisplayLink`.
///
/// Sits half a hertz below 60 Hz so 59.94 Hz NTSC outputs, 60 Hz panels, and 60 Hz Low Power Mode
/// caps stay in the `CAFrameRateRangeDefault` band while explicit sub-60 Hz caps (`ambient_fps`,
/// `unfocused_fps`, `ThermalState::Serious` 30 Hz ambient, and `ThermalState::Critical` 30 Hz
/// steered / 20 Hz ambient) pace in hardware.
#[doc(hidden)] pub const SUB_60_THRESHOLD_HZ: f64 = 59.5;

/// Lower floor in Hz for bounded sub-60 Hz `CAFrameRateRange` votes so
/// `1.0 <= minimum <= preferred <= maximum` always holds under QuartzCore's contract.
#[doc(hidden)] pub const MIN_CAPPED_HZ: f32 = 1.0;

/// Default minimum rate in `CAFrameRateRange` for active high-refresh motion on ProMotion panels.
/// Clamped down to `maximum` for displays between 60.5 Hz and 80 Hz (e.g. 72 Hz / 75 Hz) so
/// `minimum <= preferred <= maximum` always holds.
#[doc(hidden)] pub const PROMOTION_MIN_HZ: f32 = 80.0;

/// Defensive upper bound in Hz so extreme finite inputs cannot overflow `f32` to infinity.
#[doc(hidden)] pub const MAX_PROMOTION_HZ: f64 = 1000.0;

/// ABI-compatible layout matching QuartzCore's `CAFrameRateRange` (`{CAFrameRateRange=fff}`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct FrameRateRange {
    #[doc(hidden)] pub minimum: f32,
    #[doc(hidden)] pub maximum: f32,
    #[doc(hidden)] pub preferred: f32,
}

impl FrameRateRange {
    /// Matches QuartzCore's `CAFrameRateRangeDefault` (`{0.0, 0.0, 0.0}`), instructing Core
    /// Animation to use the system default rate with no high-refresh ProMotion vote.
    #[doc(hidden)] pub const DEFAULT: Self = Self { minimum: 0.0, maximum: 0.0, preferred: 0.0 };
}

/// Resolves an optional `CAFrameRateRange` vote into the concrete range applied to a unified
/// `CADisplayLink`: `Some(range)` applies either a high-refresh ProMotion vote (`> 60.5 Hz`) or a
/// bounded hardware sub-60 Hz cap (`< 59.5 Hz`), while `None` resets to [`FrameRateRange::DEFAULT`]
/// for uncapped 60 Hz panels and 60 Hz caps without pausing frame pacing.
#[doc(hidden)] pub fn resolved_frame_rate_range(desired: Option<FrameRateRange>) -> FrameRateRange {
    desired.unwrap_or(FrameRateRange::DEFAULT)
}

/// Converts a positive finite refresh rate in Hz into a non-zero frame period in nanoseconds.
#[doc(hidden)] pub fn hz_period_ns(hz: f64) -> Option<u64> {
    if !hz.is_finite() || hz <= 0.0 { return None; }
    let period = Duration::try_from_secs_f64(1.0 / hz).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

/// Computes the actual delivered cadence interval (`target_timestamp - timestamp`) in nanoseconds
/// from a `CADisplayLink` callback, rejecting non-finite, zero, negative, or `> 1.0 s` readings.
///
/// Unlike [`ca_period_ns`] (which stays anchored to `CADisplayLink.duration` so `DisplayLinkCore`'s
/// nominal `hw_period` and 120 Hz budget remain intact), this exposes the real spacing QuartzCore
/// scheduled for the upcoming presentation so [`ProMotionWatchdog`] can detect a wedged link.
#[doc(hidden)] pub fn ca_actual_interval_ns(timestamp: f64, target_timestamp: f64) -> Option<u64> {
    if !timestamp.is_finite()
        || timestamp <= 0.0
        || !target_timestamp.is_finite()
        || target_timestamp <= timestamp
    {
        return None;
    }
    let delta = target_timestamp - timestamp;
    if !delta.is_finite() || delta <= 0.0 || delta > 1.0 {
        return None;
    }
    let period = Duration::try_from_secs_f64(delta).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

/// Computes a display refresh period in nanoseconds from `CADisplayLink` `CFTimeInterval`
/// properties (`duration`, falling back to `target_timestamp - timestamp`).
///
/// Prefers `duration` so a single dropped/stalled frame stretching `target_timestamp - timestamp`
/// does not corrupt `DisplayLinkCore`'s hardware refresh period, and rejects non-finite, zero,
/// negative, or `> 1.0 s` readings.
#[doc(hidden)] pub fn ca_period_ns(timestamp: f64, target_timestamp: f64, duration: f64) -> Option<u64> {
    if duration.is_finite() && duration > 0.0 && duration <= 1.0 {
        let period = Duration::try_from_secs_f64(duration).ok()?;
        u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
    } else {
        ca_actual_interval_ns(timestamp, target_timestamp)
    }
}

/// Measures the average inter-callback period in nanoseconds between two `CACurrentMediaTime`
/// timestamps (`targetTimestamp` or callback fire time) across `callbacks` `CADisplayLink`
/// invocations (`>= 1`).
///
/// Dividing by `callbacks` prevents main-thread coalescing (for example, 2 healthy 120 Hz ticks
/// coalesced during a 16 ms render) from masquerading as a 60 Hz wedge, while catching
/// `NSDisplayLink1` wedging at 60 Hz even when nominal `CADisplayLink.duration` still reports
/// `8.33 ms` (`120 Hz`).
#[doc(hidden)] pub fn ca_actual_period_ns(
    prev_secs: f64,
    curr_secs: f64,
    callbacks: u64,
) -> Option<u64> {
    if callbacks == 0
        || !prev_secs.is_finite()
        || !curr_secs.is_finite()
        || prev_secs <= 0.0
        || curr_secs <= prev_secs
    {
        return None;
    }
    let delta = (curr_secs - prev_secs) / callbacks as f64;
    if !delta.is_finite() || delta <= 0.0 || delta > 1.0 {
        return None;
    }
    let period = Duration::try_from_secs_f64(delta).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

/// Resolves the upcoming presentation timestamp in `CACurrentMediaTime` seconds (`CFTimeInterval`)
/// from a `CADisplayLink` callback, preferring `target_timestamp`, falling back to
/// `timestamp + duration`, and finally `media_now + fallback_period_ns`.
#[doc(hidden)] pub fn resolve_ca_target_secs(
    target_timestamp: f64,
    timestamp: f64,
    duration: f64,
    media_now: f64,
    fallback_period_ns: u64,
) -> f64 {
    if target_timestamp.is_finite() && target_timestamp > 0.0 {
        return target_timestamp;
    }
    if timestamp.is_finite() && timestamp > 0.0 && duration.is_finite() && duration > 0.0 {
        let sum = timestamp + duration;
        if sum.is_finite() && sum > 0.0 {
            return sum;
        }
    }
    if media_now.is_finite() && media_now > 0.0 {
        let fallback = media_now + (fallback_period_ns as f64 * 1e-9);
        if fallback.is_finite() && fallback > 0.0 {
            return fallback;
        }
    }
    0.0
}

/// Converts a `CADisplayLink` target timestamp (`media_target`, in `CACurrentMediaTime` seconds)
/// into a monotonic [`Instant`] anchored at `(now, media_now)`.
#[doc(hidden)] pub fn media_target_time(now: Instant, media_now: f64, media_target: f64) -> Instant {
    if !media_now.is_finite() || !media_target.is_finite() {
        return now;
    }
    let Ok(delta) = Duration::try_from_secs_f64((media_target - media_now).abs()) else {
        return now;
    };
    if media_target >= media_now {
        now.checked_add(delta).unwrap_or(now)
    } else {
        now.checked_sub(delta).unwrap_or(now)
    }
}

/// Elapsed time since a `CADisplayLink` callback fired at `media_fired` (`CACurrentMediaTime`
/// seconds), clamped to `Duration::ZERO` on missing/skewed timestamps.
#[doc(hidden)] pub fn media_tick_age(media_now: f64, media_fired: f64) -> Duration {
    if media_fired > 0.0
        && media_fired.is_finite()
        && media_now.is_finite()
        && media_now >= media_fired
    {
        Duration::try_from_secs_f64(media_now - media_fired).unwrap_or(Duration::ZERO)
    } else {
        Duration::ZERO
    }
}

#[inline]
const fn duration_us_u32(d: Duration) -> u32 {
    let us = d.as_micros();
    if us > u32::MAX as u128 { u32::MAX } else { us as u32 }
}

#[inline]
fn secs_to_i32_us(secs: f64) -> i32 {
    if !secs.is_finite() {
        return 0;
    }
    (secs * 1_000_000.0)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Resolved `CADisplayLink` tick snapshot on the `CACurrentMediaTime` clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CaTickResolution {
    #[doc(hidden)] pub target: Option<Instant>,
    #[doc(hidden)] pub stale: bool,
    #[doc(hidden)] pub phase_shifted: bool,
    #[doc(hidden)] pub tick_age_us: u32,
    #[doc(hidden)] pub raw_lead_us: i32,
}

/// Resolves one `CADisplayLink` `(raw_target, raw_fired)` snapshot on the `CACurrentMediaTime`
/// clock with phase-invariant callback-age freshness and hysteretic VSync-grid target projection.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_ca_tick(
    now: Instant,
    media_now: f64,
    raw_target: u64,
    raw_fired: u64,
    hw_period: Duration,
    was_coasting: bool,
    precise_scroll: bool,
    phase_shift: &mut bool,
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
    let raw_target_secs = f64::from_bits(raw_target);
    let media_fired = f64::from_bits(raw_fired);
    if hw_period.is_zero()
        || !raw_target_secs.is_finite()
        || raw_target_secs <= 0.0
        || !media_now.is_finite()
    {
        return CaTickResolution {
            target: None,
            stale: true,
            phase_shifted: false,
            tick_age_us: 0,
            raw_lead_us: 0,
        };
    }
    let raw_lead_secs = raw_target_secs - media_now;
    let raw_lead_us = secs_to_i32_us(raw_lead_secs);
    let min_lead = min_tick_lead(hw_period);

    if raw_fired == 0 || !media_fired.is_finite() || media_fired <= 0.0 {
        let target = media_target_time(now, media_now, raw_target_secs);
        let lead = target.saturating_duration_since(now);
        let fresh = tick_is_fresh_for_scroll(
            Duration::ZERO,
            lead,
            hw_period,
            was_coasting,
            precise_scroll,
        );
        return CaTickResolution {
            target: fresh.then_some(target),
            stale: !fresh,
            phase_shifted: false,
            tick_age_us: 0,
            raw_lead_us,
        };
    }

    let age = media_tick_age(media_now, media_fired);
    let tick_age_us = duration_us_u32(age);
    if age > hw_period.saturating_sub(min_lead) {
        return CaTickResolution {
            target: None,
            stale: true,
            phase_shifted: false,
            tick_age_us,
            raw_lead_us,
        };
    }

    let hw_secs = hw_period.as_secs_f64();
    let min_lead_secs = min_lead.as_secs_f64();
    let exit_lead_secs = (hw_period / 2).as_secs_f64();
    if raw_lead_secs <= min_lead_secs {
        *phase_shift = true;
    } else if raw_lead_secs >= exit_lead_secs {
        *phase_shift = false;
    }

    if !*phase_shift {
        return CaTickResolution {
            target: Some(media_target_time(now, media_now, raw_target_secs)),
            stale: false,
            phase_shifted: false,
            tick_age_us,
            raw_lead_us,
        };
    }

    let period_eps = ((media_now.abs().max(raw_target_secs.abs()).max(1.0)
        * (16.0 * f64::EPSILON))
        / hw_secs)
        .max(1e-9);
    let deficit = (media_now + min_lead_secs) - raw_target_secs;
    let projected_secs = if deficit < 0.0 {
        raw_target_secs + hw_secs
    } else if deficit <= hw_secs * (16.0 + period_eps) {
        let steps = ((deficit / hw_secs) - period_eps).ceil().max(1.0);
        raw_target_secs + steps * hw_secs
    } else {
        let rem = deficit.rem_euclid(hw_secs);
        let aligned = if rem.is_finite() {
            let advance = if rem <= hw_secs * period_eps { 0.0 } else { hw_secs - rem };
            media_now + min_lead_secs + advance
        } else {
            f64::NAN
        };
        if aligned.is_finite() && aligned > media_now {
            aligned
        } else {
            media_now + hw_secs
        }
    };
    CaTickResolution {
        target: Some(media_target_time(now, media_now, projected_secs)),
        stale: false,
        phase_shifted: true,
        tick_age_us,
        raw_lead_us,
    }
}

/// Pure deduplication and lifecycle tracker for a unified macOS 14+ `CADisplayLink`.
///
/// Starts paused with [`FrameRateRange::DEFAULT`] so 60 Hz panels emit zero
/// `setPreferredFrameRateRange:` writes, active 120 Hz ProMotion streams emit only on real range
/// changes, pausing invalidates cached non-default votes so the next unpause always re-asserts
/// `preferredFrameRateRange`, and post-invalidation calls are strict no-ops.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct CaLinkState {
    #[doc(hidden)] pub paused: bool,
    #[doc(hidden)] pub supports_range: bool,
    #[doc(hidden)] pub applied_range: Option<FrameRateRange>,
    #[doc(hidden)] pub invalidated: bool,
}

impl CaLinkState {
    #[doc(hidden)] pub const fn new(supports_range: bool) -> Self {
        Self {
            paused: true,
            supports_range,
            applied_range: Some(FrameRateRange::DEFAULT),
            invalidated: false,
        }
    }

    /// Returns `Some(range)` iff `setPreferredFrameRateRange:` should be sent to `CADisplayLink`.
    #[doc(hidden)] pub fn set_desired_range(
        &mut self,
        desired: Option<FrameRateRange>,
    ) -> Option<FrameRateRange> {
        if self.invalidated || !self.supports_range {
            return None;
        }
        let next = resolved_frame_rate_range(desired);
        if self.applied_range != Some(next) {
            self.applied_range = Some(next);
            Some(next)
        } else {
            None
        }
    }

    /// Like [`Self::set_desired_range`], also returning `pause_bracket = !self.paused` so live
    /// `preferredFrameRateRange` mutations on a running `CADisplayLink` are bracketed with
    /// `setPaused: true` / `setPaused: false`.
    #[doc(hidden)] pub fn plan_range_update(
        &mut self,
        desired: Option<FrameRateRange>,
    ) -> Option<(FrameRateRange, bool)> {
        let range = self.set_desired_range(desired)?;
        Some((range, !self.paused))
    }

    /// Returns `true` iff `setPaused:` should be sent to `CADisplayLink`.
    ///
    /// Transitioning to `paused == true` invalidates any cached non-default `applied_range` so the
    /// next unpause always re-emits `setPreferredFrameRateRange:` (or writes
    /// `CAFrameRateRangeDefault` if a cap or 60 Hz panel took effect while paused) while keeping
    /// steady 60 Hz panels at zero range writes.
    #[doc(hidden)] pub fn set_paused(&mut self, paused: bool) -> bool {
        if self.invalidated || self.paused == paused {
            return false;
        }
        self.paused = paused;
        if paused && self.applied_range != Some(FrameRateRange::DEFAULT) {
            self.applied_range = None;
        }
        true
    }

    /// Marks the link invalidated; returns `true` once on the live -> invalidated transition.
    #[doc(hidden)] pub fn invalidate(&mut self) -> bool {
        if self.invalidated {
            return false;
        }
        self.invalidated = true;
        self.paused = true;
        self.applied_range = None;
        true
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn is_paused(&self) -> bool {
        self.paused
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn is_invalidated(&self) -> bool {
        self.invalidated
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn applied_range(&self) -> Option<FrameRateRange> {
        self.applied_range
    }
}

/// Whether an active pacing cap itself targets a sub-60 Hz cadence (`< SUB_60_THRESHOLD_HZ`).
///
/// Checking `cap_period` directly (rather than only `cap_period.is_some()` alongside
/// `effective_refresh_hz`) prevents lifting a 30 Hz cap to a 60 Hz cap from staying pinned at
/// 30 Hz when `screen_max_hz` is `None` and `hw_period` briefly reflects the prior 33.3 ms tick,
/// and avoids spurious sub-60 Hz votes on 48/50 Hz panels under a 60 Hz cap.
#[doc(hidden)] pub fn is_sub_60_cap(cap_period: Option<Duration>) -> bool {
    cap_period
        .filter(|p| !p.is_zero())
        .is_some_and(|p| (1.0 / p.as_secs_f64()) < SUB_60_THRESHOLD_HZ)
}

/// Filters a resolved `CAFrameRateRange` to high-refresh ProMotion votes (`> 60.5 Hz`) for the
/// `CVDisplayLink` sidecar [`PromotionHint`], so sub-60 Hz hardware pacing ranges apply only to
/// `CaDisplayLink` and never allocate a sidecar `CADisplayLink` on 60 Hz displays.
#[doc(hidden)] pub fn promotion_hint_range(desired: Option<FrameRateRange>) -> Option<FrameRateRange> {
    desired.filter(|r| f64::from(r.maximum) > HIGH_REFRESH_THRESHOLD_HZ)
}

/// Computes the desired QuartzCore `CAFrameRateRange` for an effective display refresh rate.
///
/// Returns `None` (`CAFrameRateRangeDefault`) when idle or coasting (`!active`), when
/// `refresh_hz` is non-finite/zero/negative or below `MIN_CAPPED_HZ` (`1.0 Hz`), when no sub-60 Hz
/// cap is active at or below `HIGH_REFRESH_THRESHOLD_HZ`, or when the effective rate sits in the
/// 60 Hz band (`SUB_60_THRESHOLD_HZ..=HIGH_REFRESH_THRESHOLD_HZ`, including Low Power Mode and
/// 59.94/60 Hz outputs).
///
/// Above `HIGH_REFRESH_THRESHOLD_HZ`, returns a ProMotion range (`80.0.min(max)..=max`). When
/// `sub_60_cap` is true and `MIN_CAPPED_HZ <= refresh_hz < SUB_60_THRESHOLD_HZ` (e.g.
/// `ambient_fps`, `unfocused_fps`, `ThermalState::Serious` 30 Hz ambient, or
/// `ThermalState::Critical` 30 Hz steered / 20 Hz ambient — even on 60 Hz displays), returns a
/// bounded sub-60 Hz range (`1.0 <= minimum <= preferred <= maximum <= refresh_hz as f32`) so
/// QuartzCore paces `CADisplayLink` in hardware instead of waking the main run loop at 60/120 Hz.
#[doc(hidden)] pub fn compute_promotion_range(
    refresh_hz: f64,
    active: bool,
    sub_60_cap: bool,
) -> Option<FrameRateRange> {
    if !active || !refresh_hz.is_finite() || refresh_hz <= 0.0 {
        return None;
    }
    if refresh_hz > HIGH_REFRESH_THRESHOLD_HZ {
        let upper = refresh_hz.min(MAX_PROMOTION_HZ);
        let max_hz = upper.round().min(upper) as f32;
        let min_hz = PROMOTION_MIN_HZ.min(max_hz);
        return Some(FrameRateRange {
            minimum: min_hz,
            maximum: max_hz,
            preferred: max_hz,
        });
    }
    if sub_60_cap && refresh_hz >= f64::from(MIN_CAPPED_HZ) && refresh_hz < SUB_60_THRESHOLD_HZ {
        let upper = refresh_hz.min(MAX_PROMOTION_HZ);
        let target_hz = upper.round().min(upper).max(f64::from(MIN_CAPPED_HZ)) as f32;
        let min_hz = (target_hz * 0.5).floor().clamp(MIN_CAPPED_HZ, target_hz);
        return Some(FrameRateRange {
            minimum: min_hz,
            maximum: target_hz,
            preferred: target_hz,
        });
    }
    None
}

/// Resolves the effective target refresh rate (in Hz) by starting from the display's hardware
/// maximum (`screen_max_hz` from `NSScreen.maximumFramesPerSecond` when available, falling back
/// to `hw_period`) and applying the active pacing cap (`cap_period` from Low Power Mode, thermal
/// pressure, `ambient_period`, or `unfocused_period`).
///
/// Using `screen_max_hz` when valid ensures a ProMotion panel that temporarily throttled its
/// `CVDisplayLink` period to 16.67 ms can still vote to ramp back up to 120 Hz, while a window
/// moved onto a 60 Hz external monitor drops its vote immediately.
#[doc(hidden)] pub fn effective_refresh_hz(
    hw_period: Duration,
    cap_period: Option<Duration>,
    screen_max_hz: Option<f64>,
) -> f64 {
    let panel_hz = screen_max_hz
        .filter(|hz| hz.is_finite() && *hz > 0.0)
        .unwrap_or_else(|| {
            if hw_period.is_zero() {
                0.0
            } else {
                1.0 / hw_period.as_secs_f64()
            }
        });
    if panel_hz <= 0.0 || !panel_hz.is_finite() {
        return 0.0;
    }
    match cap_period.filter(|p| !p.is_zero()) {
        Some(cap) => panel_hz.min(1.0 / cap.as_secs_f64()),
        None => panel_hz,
    }
}

/// Explicit lifecycle phase of the macOS 14+ ProMotion `CADisplayLink` rate-hint handle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum PromotionState {
    /// No `CADisplayLink` exists yet (zero overhead on 60 Hz displays and before first `> 60 Hz`
    /// activity).
    #[default]
    Uninitialized,
    /// Runtime selector check determined the OS lacks macOS 14+ `NSView` `CADisplayLink` or
    /// `setPreferredFrameRateRange:`; never re-probed.
    Unsupported,
    /// A `CADisplayLink` is registered on `NSRunLoop.mainRunLoop` (`NSRunLoopCommonModes`) and
    /// currently paused (`paused = true`), retaining the last applied range to skip redundant
    /// range writes on resume.
    Paused { last_range: Option<FrameRateRange> },
    /// A `CADisplayLink` is unpaused (`paused = false`) casting `range` as its frame-rate vote.
    Active { range: FrameRateRange },
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum PromotionEvent {
    /// Reconcile the link with the desired rate range (`None` means paused / no vote).
    Sync(Option<FrameRateRange>),
    /// Host created, registered, configured, and unpaused the `CADisplayLink` with `range`.
    Attached { range: FrameRateRange },
    /// Host discovered the required macOS 14+ Objective-C selector is unavailable.
    MarkUnsupported,
    /// Tear down any live `CADisplayLink` (view changed or `DisplayLink` dropped).
    Invalidate,
}

/// Imperative QuartzCore actions returned by [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum PromotionEffect {
    /// Lazily create `NSView.displayLinkWithTarget:selector:`, add to `NSRunLoop.mainRunLoop` in
    /// `NSRunLoopCommonModes`, set `range`, and unpause.
    Create { range: FrameRateRange },
    /// Update `CADisplayLink.preferredFrameRateRange`.
    SetRange(FrameRateRange),
    /// Update `CADisplayLink.paused`.
    SetPaused(bool),
    /// Call `CADisplayLink.invalidate` and release the link and stateless target.
    Invalidate,
}

/// Pure transition for [`PromotionState`].
#[doc(hidden)] pub fn step(state: &mut PromotionState, event: PromotionEvent) -> Effects<PromotionEffect> {
    match (*state, event) {
        (PromotionState::Unsupported, _) => Effects::none(),
        (_, PromotionEvent::MarkUnsupported) => {
            *state = PromotionState::Unsupported;
            Effects::none()
        }
        (PromotionState::Uninitialized, PromotionEvent::Sync(Some(range))) => {
            Effects::one(PromotionEffect::Create { range })
        }
        (PromotionState::Uninitialized, PromotionEvent::Attached { range }) => {
            *state = PromotionState::Active { range };
            Effects::none()
        }
        (PromotionState::Uninitialized, PromotionEvent::Sync(None) | PromotionEvent::Invalidate) => {
            Effects::none()
        }
        (PromotionState::Paused { .. }, PromotionEvent::Sync(None)) => Effects::none(),
        (PromotionState::Paused { last_range }, PromotionEvent::Sync(Some(range))) => {
            *state = PromotionState::Active { range };
            if last_range == Some(range) {
                Effects::one(PromotionEffect::SetPaused(false))
            } else {
                Effects::two(PromotionEffect::SetRange(range), PromotionEffect::SetPaused(false))
            }
        }
        (PromotionState::Active { range: current }, PromotionEvent::Sync(Some(next))) => {
            if current == next {
                Effects::none()
            } else {
                *state = PromotionState::Active { range: next };
                Effects::one(PromotionEffect::SetRange(next))
            }
        }
        (PromotionState::Active { range }, PromotionEvent::Sync(None)) => {
            *state = PromotionState::Paused { last_range: Some(range) };
            Effects::one(PromotionEffect::SetPaused(true))
        }
        (PromotionState::Paused { .. } | PromotionState::Active { .. }, PromotionEvent::Invalidate) => {
            *state = PromotionState::Uninitialized;
            Effects::one(PromotionEffect::Invalidate)
        }
        (PromotionState::Paused { .. } | PromotionState::Active { .. }, PromotionEvent::Attached { .. }) => {
            Effects::none()
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[path = "promotion/native.rs"]
#[doc(hidden)] pub mod native;

#[cfg(target_os = "macos")]
#[doc(hidden)] pub use native::{CaDisplayLink, PromotionHint, current_media_time, screen_max_refresh_hz};


/// Consecutive slow active `CADisplayLink` ticks (`actual_period >= hw_period * 3 / 2`) required
/// while voting ProMotion (`preferred > HIGH_REFRESH_THRESHOLD_HZ`) within CPU budget before
/// [`ProMotionWatchdog`] requests a `DisplayLink::rebuild`.
#[doc(hidden)] pub const WATCHDOG_WEDGED_TICKS: u8 = 6;

/// Exponential cooldown schedule gating consecutive [`ProMotionWatchdog`] rebuilds so OS-enforced
/// 60 Hz caps (Accessibility "Limit Frame Rate", Low Power Mode, AirPlay mirroring) never thrash.
#[doc(hidden)] pub const WATCHDOG_COOLDOWNS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(30),
];

/// Pure, clock-injected closed-loop watchdog detecting a wedged macOS 14+ ProMotion
/// `CADisplayLink`.
///
/// Triggers a rebuild when an active `CaDisplayLink` voting `preferred > HIGH_REFRESH_THRESHOLD_HZ`
/// (`60.5 Hz`) with prior CPU work `< hw_period` delivers `actual_period >= hw_period * 3 / 2`
/// (`>= 12.5 ms` on a 120 Hz panel, catching `16.67 ms` and `25.00 ms` ticks) for
/// [`WATCHDOG_WEDGED_TICKS`] consecutive active ticks. Consecutive rebuilds back off along
/// [`WATCHDOG_COOLDOWNS`] and reset immediately on any tick with `actual_period < hw_period * 3 / 2`
/// or an explicit uncover / sleep-wake / Space-change rebuild.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ProMotionWatchdog {
    #[doc(hidden)] pub slow_streak: u8,
    #[doc(hidden)] pub backoff_step: usize,
    #[doc(hidden)] pub cooldown_until: Option<Instant>,
}

impl ProMotionWatchdog {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { slow_streak: 0, backoff_step: 0, cooldown_until: None }
    }

    /// Clears the consecutive slow-tick streak while preserving any active OS-cap backoff
    /// (called on idle pause/stop or transactional live-resize frames).
    #[doc(hidden)] pub fn reset_streak(&mut self) {
        self.slow_streak = 0;
    }

    /// Resets streak and exponential backoff completely (called on any healthy `< 1.5x` tick or
    /// explicit uncover / sleep-wake / Space-change / monitor-change rebuild).
    #[doc(hidden)] pub fn reset(&mut self) {
        self.slow_streak = 0;
        self.backoff_step = 0;
        self.cooldown_until = None;
    }

    /// Records one consumed `CADisplayLink` tick observation and returns `true` when the caller
    /// should rebuild the display link.
    ///
    /// - Missing/invalid `actual_period` without `target_lagged` breaks the consecutive streak
    ///   without losing active backoff.
    /// - Any healthy tick (`actual_period < hw_period * 3 / 2` and `!target_lagged`) resets
    ///   streak and exponential backoff immediately, even on non-voting ticks.
    /// - Counting toward a rebuild requires `is_slow || target_lagged`, an active `CaDisplayLink`,
    ///   a ProMotion vote (`preferred > HIGH_REFRESH_THRESHOLD_HZ`), and a measured prior frame
    ///   CPU duration strictly below `hw_period` (`Some(work) if work < hw_period`).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn observe(
        &mut self,
        now: Instant,
        active_ca: bool,
        desired: Option<FrameRateRange>,
        hw_period: Duration,
        actual_period: Option<Duration>,
        cpu_work: Option<Duration>,
        target_lagged: bool,
    ) -> bool {
        let hw_ns = hw_period.as_nanos();
        if hw_ns == 0 {
            self.slow_streak = 0;
            return false;
        }
        let actual_ns = actual_period.map(|d| d.as_nanos()).filter(|&ns| ns > 0);
        let is_slow = actual_ns.is_some_and(|ns| ns.saturating_mul(2) >= hw_ns.saturating_mul(3));
        if !is_slow && !target_lagged {
            if actual_ns.is_some() {
                self.reset();
            } else {
                self.slow_streak = 0;
            }
            return false;
        }
        let voting_high = active_ca
            && desired.is_some_and(|r| {
                let pref = f64::from(r.preferred);
                pref.is_finite() && pref > HIGH_REFRESH_THRESHOLD_HZ
            });
        if !voting_high || !cpu_work.is_some_and(|work| work < hw_period) {
            self.slow_streak = 0;
            return false;
        }
        self.slow_streak = self.slow_streak.saturating_add(1);
        if self.slow_streak < WATCHDOG_WEDGED_TICKS {
            return false;
        }
        if self.in_cooldown(now) {
            return false;
        }
        self.note_rebuild(now);
        true
    }

    /// Whether this watchdog is currently inside its exponential rebuild backoff cooldown.
    #[doc(hidden)] pub fn in_cooldown(&self, now: Instant) -> bool {
        self.cooldown_until.is_some_and(|until| now < until)
    }

    /// Advances the shared exponential rebuild backoff clock after a rebuild so neither
    /// `ProMotionWatchdog` nor the legacy inter-callback watchdog can bypass cooldown.
    #[doc(hidden)] pub fn note_rebuild(&mut self, now: Instant) {
        self.slow_streak = 0;
        let idx = self.backoff_step.min(WATCHDOG_COOLDOWNS.len() - 1);
        let cooldown = WATCHDOG_COOLDOWNS[idx];
        self.backoff_step = (self.backoff_step + 1).min(WATCHDOG_COOLDOWNS.len() - 1);
        self.cooldown_until = Some(now.checked_add(cooldown).unwrap_or(now));
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn slow_streak(&self) -> u8 { self.slow_streak }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn backoff_step(&self) -> usize { self.backoff_step }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn cooldown_until(&self) -> Option<Instant> { self.cooldown_until }
}

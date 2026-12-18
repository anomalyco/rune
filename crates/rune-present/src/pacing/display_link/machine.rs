//! Thermal/power frame-cap policy and pure state machines (`LinkState`, `UrgentAdmission`) for
//! macOS `DisplayLink` pacing.

use std::time::Duration;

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

/// How long a running display link coasts after a visible window settles idle before stopping.
/// Matches Chromium's `ExternalBeginFrameSourceMac` (`kMaxKeepAliveCount = 20`) and
/// `ImageTransportSurfaceOverlayMacEGL` (`kMaxKeepAliveCounter = 8`).
pub const KEEP_ALIVE: Duration = Duration::from_millis(150);
/// How long an active precise trackpad scroll (`PixelDelta` direct/momentum deltas) keeps the
/// `Coasting -> Active` tick-freshness window at `hw_period / 2` if no `Ended` phase arrives.
pub const PRECISE_SCROLL_WINDOW: Duration = Duration::from_millis(100);
/// Hardware-refresh multiplier for the macOS pacing-only grace window after an unphased continuous
/// (`PixelDelta`) wheel event (smooth-scrolling mice, scroll utilities, synthetic streams).
pub const UNPHASED_SCROLL_GRACE_MULTIPLIER: u32 = 3;
/// Minimum unphased continuous-scroll pacing grace so 60 Hz smooth-scroll mice (~16.7 ms plus
/// jitter) survive inter-event gaps on 120–240 Hz displays without pushing integer-nanosecond
/// `3 * (1s / 120)` (`24_999_999 ns`) onto a 4th refresh tick.
pub const UNPHASED_SCROLL_GRACE_MIN: Duration = Duration::from_millis(24);
/// Maximum unphased continuous-scroll pacing grace so lower-refresh displays settle promptly.
pub const UNPHASED_SCROLL_GRACE_MAX: Duration = Duration::from_millis(50);

/// Grace duration to hold display-link pacing warm after an unphased continuous wheel event on a
/// display with hardware refresh `period` (3 refreshes, clamped to 24–50 ms).
pub fn unphased_scroll_grace(period: Duration) -> Duration {
    let base = if period.is_zero() {
        LOW_POWER_FRAME
    } else {
        period
    };
    base.saturating_mul(UNPHASED_SCROLL_GRACE_MULTIPLIER)
        .clamp(UNPHASED_SCROLL_GRACE_MIN, UNPHASED_SCROLL_GRACE_MAX)
}

/// Update to apply to `DisplayLinkCore`'s pacing-only unphased continuous-scroll grace window
/// after the runtime has processed a wheel event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnphasedScrollAction {
    /// Extend the short grace window (`at + unphased_scroll_grace(period)`).
    Hold,
    /// Clear any active grace window immediately (a phased gesture began or ended).
    Clear,
    /// Leave the grace window unchanged (notched wheel, zero/non-finite delta, or a `Moved` event
    /// already tracked by an active phased gesture).
    Ignore,
}

/// Classifies a wheel event for the pacing-only unphased continuous-scroll grace window without
/// altering runtime phased-gesture state.
pub fn classify_unphased_scroll(
    is_pixel_delta: bool,
    dx: f64,
    dy: f64,
    is_phase_boundary: bool,
    wheel_gesture_active: bool,
) -> UnphasedScrollAction {
    if is_phase_boundary {
        UnphasedScrollAction::Clear
    } else if is_pixel_delta
        && !wheel_gesture_active
        && dx.is_finite()
        && dy.is_finite()
        && (dx != 0.0 || dy != 0.0)
    {
        UnphasedScrollAction::Hold
    } else {
        UnphasedScrollAction::Ignore
    }
}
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
    /// Whether the display link actively drives redraws and is eligible to cast a ProMotion
    /// frame-rate vote (false in `Coasting` and `Stopped`).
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
    /// A visible window settled idle after presenting on a `CVDisplayLink` backend that needs
    /// brief keep-alive coasting to avoid thread-restart stalls.
    Coast { period: Duration },
    /// A visible window settled idle on a backend whose hardware link pauses and resumes
    /// synchronously with zero thread-start latency (macOS 14+ `CADisplayLink` on
    /// `NSRunLoop.mainRunLoop`): stop immediately instead of coasting for [`KEEP_ALIVE`].
    CoastImmediate,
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
        (
            LinkState::Active | LinkState::Coasting { .. },
            LinkEvent::Stop | LinkEvent::CoastImmediate,
        ) => {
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

/// Minimum display refresh rate (Hz) expected to deliver ProMotion high-refresh cadence
/// (`119.0 Hz` covers 120 Hz ProMotion and 119.88 Hz 2x NTSC panels while excluding 60/75/90/100 Hz).
pub const PROMOTION_WATCHDOG_MIN_SCREEN_HZ: f64 = 119.0;
/// Measured inter-callback period threshold (`>= 15 ms`, i.e. `<= 66.7 Hz`) classified as
/// degraded when expecting 120 Hz ProMotion (even if nominal `CADisplayLink.duration` still
/// reports `8.33 ms`).
pub const PROMOTION_WATCHDOG_DEGRADED_PERIOD_NS: u64 = 15_000_000;
/// Measured inter-callback period threshold (`< 11 ms`, i.e. `> 90.9 Hz`) classified as healthy
/// ProMotion cadence that resets both consecutive degraded ticks and display-epoch rebuild budget.
pub const PROMOTION_WATCHDOG_HEALTHY_PERIOD_NS: u64 = 11_000_000;
/// Consecutive degraded ticks required before requesting a `CADisplayLink` rebuild
/// (`12 * 16.67 ms ≈ 200 ms`).
pub const PROMOTION_WATCHDOG_DEGRADED_TICKS: u8 = 12;
/// Cooldown after a watchdog-triggered rebuild before observing degraded ticks again (`5 s`).
pub const PROMOTION_WATCHDOG_COOLDOWN_NS: u64 = 5_000_000_000;
/// Maximum watchdog-triggered rebuilds per display epoch before entering `Exhausted` so a
/// user-locked 60 Hz OS override or battery/system mode never thrashes.
pub const PROMOTION_WATCHDOG_MAX_REBUILDS: u8 = 2;

/// Explicit cadence watchdog for macOS 14+ `CADisplayLink` ProMotion streams.
///
/// Detects when AppKit's `NSDisplayLink1` wedges at `<= 66.7 Hz` (`>= 15 ms` tick duration) on a
/// `>= 119 Hz` ProMotion panel despite the link being `Active`, focused, uncapped, and thermally
/// `Nominal`, then requests at most [`PROMOTION_WATCHDOG_MAX_REBUILDS`] rebuilds per display epoch
/// separated by [`PROMOTION_WATCHDOG_COOLDOWN_NS`] before entering [`Self::Exhausted`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PromotionWatchdog {
    /// No degraded streak and zero rebuilds spent on the current display epoch.
    #[default]
    Idle,
    /// Tracking consecutive degraded ticks on a ProMotion display while preserving the number of
    /// rebuilds already spent in this display epoch.
    Observing {
        degraded_ticks: u8,
        rebuilds_on_display: u8,
    },
    /// Waiting out post-rebuild cooldown before observing degraded ticks again.
    Cooldown {
        until_ns: u64,
        rebuilds_on_display: u8,
    },
    /// Display-epoch rebuild budget exhausted (for example, a user-locked 60 Hz OS override);
    /// remains inert until a healthy `< 11 ms` tick arrives or the display/focus epoch resets.
    Exhausted,
}

/// Inputs to [`step_promotion_watchdog`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PromotionWatchdogEvent {
    /// One `CADisplayLink` callback interval measured on the main thread (`actual_period_ns` is
    /// the measured inter-callback delta, not nominal `CADisplayLink.duration`).
    Tick {
        actual_period_ns: u64,
        now_ns: u64,
        link_state: LinkState,
        focused: bool,
        capped: bool,
        thermal: ThermalState,
        has_active_cap: bool,
        screen_max_hz: Option<f64>,
    },
    /// Display changed, external rebuild ran, window regained focus, or window unoccluded.
    Reset,
}

/// Action requested by [`step_promotion_watchdog`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromotionWatchdogEffect {
    /// No action needed.
    None,
    /// Recreate the native `CADisplayLink` to recover a wedged ProMotion registration.
    RebuildLink,
}

/// Pure transition for [`PromotionWatchdog`].
pub fn step_promotion_watchdog(
    state: &mut PromotionWatchdog,
    event: PromotionWatchdogEvent,
) -> PromotionWatchdogEffect {
    match event {
        PromotionWatchdogEvent::Reset => {
            *state = PromotionWatchdog::Idle;
            PromotionWatchdogEffect::None
        }
        PromotionWatchdogEvent::Tick {
            actual_period_ns,
            now_ns,
            link_state,
            focused,
            capped,
            thermal,
            has_active_cap,
            screen_max_hz,
        } => {
            if actual_period_ns == 0 {
                return PromotionWatchdogEffect::None;
            }
            if link_state == LinkState::Active
                && actual_period_ns < PROMOTION_WATCHDOG_HEALTHY_PERIOD_NS
            {
                *state = PromotionWatchdog::Idle;
                return PromotionWatchdogEffect::None;
            }
            let eligible = link_state == LinkState::Active
                && focused
                && !capped
                && thermal == ThermalState::Nominal
                && !has_active_cap
                && screen_max_hz
                    .is_some_and(|hz| hz.is_finite() && hz >= PROMOTION_WATCHDOG_MIN_SCREEN_HZ);
            if !eligible || actual_period_ns < PROMOTION_WATCHDOG_DEGRADED_PERIOD_NS {
                if let PromotionWatchdog::Observing {
                    rebuilds_on_display,
                    ..
                } = *state
                {
                    *state = if rebuilds_on_display == 0 {
                        PromotionWatchdog::Idle
                    } else {
                        PromotionWatchdog::Observing {
                            degraded_ticks: 0,
                            rebuilds_on_display,
                        }
                    };
                }
                return PromotionWatchdogEffect::None;
            }
            match *state {
                PromotionWatchdog::Idle => {
                    *state = PromotionWatchdog::Observing {
                        degraded_ticks: 1,
                        rebuilds_on_display: 0,
                    };
                    PromotionWatchdogEffect::None
                }
                PromotionWatchdog::Observing {
                    degraded_ticks,
                    rebuilds_on_display,
                } => {
                    let next_ticks = degraded_ticks.saturating_add(1);
                    if next_ticks >= PROMOTION_WATCHDOG_DEGRADED_TICKS {
                        let next_rebuilds = rebuilds_on_display.saturating_add(1);
                        *state = if next_rebuilds >= PROMOTION_WATCHDOG_MAX_REBUILDS {
                            PromotionWatchdog::Exhausted
                        } else {
                            PromotionWatchdog::Cooldown {
                                until_ns: now_ns.saturating_add(PROMOTION_WATCHDOG_COOLDOWN_NS),
                                rebuilds_on_display: next_rebuilds,
                            }
                        };
                        PromotionWatchdogEffect::RebuildLink
                    } else {
                        *state = PromotionWatchdog::Observing {
                            degraded_ticks: next_ticks,
                            rebuilds_on_display,
                        };
                        PromotionWatchdogEffect::None
                    }
                }
                PromotionWatchdog::Cooldown {
                    until_ns,
                    rebuilds_on_display,
                } => {
                    if now_ns >= until_ns {
                        *state = PromotionWatchdog::Observing {
                            degraded_ticks: 1,
                            rebuilds_on_display,
                        };
                    }
                    PromotionWatchdogEffect::None
                }
                PromotionWatchdog::Exhausted => PromotionWatchdogEffect::None,
            }
        }
    }
}

#[cfg(test)]
#[path = "machine_tests.rs"]
mod tests;

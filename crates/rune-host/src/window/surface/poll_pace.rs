//! Desktop (Windows, Linux/BSD): paces a shown, uncovered window's or overlay's poll-driven
//! frames (`Tx::wake_after(Duration::ZERO)`) onto the display's refresh grid instead of holding
//! them to the 60 Hz `TIMER_FRAME` floor.
//!
//! Follows Chromium's `VSyncProviderWin` (`ui/gl/vsync_provider_win.cc`) and
//! `DelayBasedTimeSource` (`components/viz/common/frame_sinks/delay_based_time_source.cc`):
//! - While no poll timer is armed (idle), stays `Idle` / `Cached` with no deadline and asks for
//!   zero frames.
//! - When a poll asks sooner than `TIMER_FRAME`, aligns sub-refresh asks onto the display's
//!   refresh grid (`next_tick`, with Chromium's 500 us judder guard so early timer wakes or
//!   vblank-timestamp jitter never double-tick, and per-frame build time never accumulates).
//! - Once armed for a poll, keeps its deadline fixed until that poll fires, the runtime's wake
//!   changes, or the window hides/covers/moves - so `wake_deadline` and `new_events` always agree.
//! - On Windows 11 22H2+ (SV3+), `DwmGetCompositionTimingInfo` tracks the fastest active display
//!   rather than necessarily the window's monitor, so `resolve_grid` uses DWM's hardware grid when
//!   it agrees with the window's monitor refresh rate and falls back to the window's monitor
//!   period on mixed-rate displays.
//! - On Linux/BSD (Wayland and X11), `monitor_grid` builds a phase-locked grid from the monitor's
//!   reported refresh rate (`wl_output.mode` or XRandR via winit / layer-shell), preserving phase
//!   across `REFRESH_TTL` re-samples and falling back to `TIMER_FRAME` (60 Hz) when unknown.

#![cfg_attr(
    not(any(
        test, feature = "test-hooks",
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )),
    allow(dead_code)
)]

use std::time::Duration;

use crate::machine::Effects;
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::surface::{
    TIMER_FRAME, motion_wake_wall_core, poll_wake_wall_core, timer_deadline_core,
};

/// How often an active pacer re-samples DWM timing and the window's monitor refresh rate.
#[doc(hidden)] pub const REFRESH_TTL: Duration = Duration::from_secs(1);

/// Chromium's `DelayBasedTimeSource::kMaxJudderAllowed` (500 us): if a wake lands within this
/// window before the next grid tick, advance one more interval instead of firing a double tick.
#[doc(hidden)] pub const JUDDER_GUARD: Duration = Duration::from_micros(500);

/// Valid refresh-period bounds (10 Hz ..= 1000 Hz), rejecting driver bugs such as a 29 us
/// `qpcRefreshPeriod` (Chromium `TryGetVSyncParamsFromDwmCompInfo`).
#[doc(hidden)] pub const MIN_REFRESH: Duration = Duration::from_millis(1);
#[doc(hidden)] pub const MAX_REFRESH: Duration = Duration::from_millis(100);

/// Valid QPC frequency bounds (1 kHz ..= 100 GHz), rejecting bogus zero, tiny, or overflowed
/// virtualized/RDP counter frequencies.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
const MIN_QPC_FREQ: i64 = 1_000;
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
const MAX_QPC_FREQ: i64 = 100_000_000_000;

/// Maximum tolerated age of a past `qpcVBlank` timestamp relative to `qpc_now` before the sample
/// is rejected as stale (e.g. a frozen VM/RDP DWM counter).
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
const MAX_VBLANK_AGE: Duration = Duration::from_secs(1);

/// Display refresh timing for snapping poll ticks onto the vblank grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct VSyncGrid {
    /// Known vblank phase anchor (`qpcVBlank` or synthetic anchor on mixed-rate monitors).
    #[doc(hidden)] pub timebase: Instant,
    /// One display refresh period (e.g. 8.333 ms at 120 Hz, 6.061 ms at 165 Hz).
    #[doc(hidden)] pub interval: Duration,
}

/// Explicit state machine for Windows poll pacing on one window or overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PollPace {
    /// No paced poll tick is pending and no display grid is cached.
    #[default]
    Idle,
    /// No paced poll tick is pending, keeping the window's display grid warm across turns
    /// (such as between `new_events` and `WM_PAINT`) until `REFRESH_TTL`, hide or move.
    Cached {
        grid: VSyncGrid,
        sampled_at: Instant,
    },
    /// A poll asked for a frame within the next display refresh; the loop wakes at `at`.
    Armed {
        polled: Instant,
        due: Instant,
        at: Instant,
        grid: VSyncGrid,
        sampled_at: Instant,
    },
    /// Neither DWM nor the monitor yielded a valid refresh rate; falls back to `TIMER_FRAME`
    /// until `REFRESH_TTL` or a display change.
    Fallback {
        sampled_at: Instant,
    },
}

/// Events driving [`PollPace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PollPaceEvent {
    /// Sync with the runtime's current poll wake before the loop sleeps (`turn_ends`).
    Sync {
        now: Instant,
        active: bool,
        poll: Option<(Instant, Instant)>,
    },
    /// The OS answered [`PollPaceEffect::SampleGrid`] with the resolved grid (or `None`).
    Grid {
        now: Instant,
        polled: Instant,
        due: Instant,
        grid: Option<VSyncGrid>,
    },
    /// The window hid, minimized, or became covered: stop pacing and drop cached display timing.
    Reset,
    /// The window moved or changed scale/monitor: drop cached display timing so the next sync
    /// samples the new monitor.
    DisplayChanged,
}

/// Effects requested by [`PollPace::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PollPaceEffect {
    /// Sample DWM composition timing and the window's monitor refresh rate, then feed
    /// [`PollPaceEvent::Grid`] back into [`PollPace::step`].
    SampleGrid { polled: Instant, due: Instant },
}

impl PollPace {
    /// Steps the pacer state machine for `event`, returning any OS query effect to run.
    #[doc(hidden)] pub fn step(&mut self, event: PollPaceEvent) -> Effects<PollPaceEffect> {
        match event {
            PollPaceEvent::Reset | PollPaceEvent::DisplayChanged => {
                *self = PollPace::Idle;
                Effects::none()
            }
            PollPaceEvent::Sync { active: false, .. } => {
                *self = PollPace::Idle;
                Effects::none()
            }
            PollPaceEvent::Sync { now, active: true, poll: None } => {
                *self = match *self {
                    PollPace::Armed { grid, sampled_at, .. }
                    | PollPace::Cached { grid, sampled_at }
                        if now < sampled_at + REFRESH_TTL =>
                    {
                        PollPace::Cached { grid, sampled_at }
                    }
                    PollPace::Fallback { sampled_at } if now < sampled_at + REFRESH_TTL => {
                        PollPace::Fallback { sampled_at }
                    }
                    _ => PollPace::Idle,
                };
                Effects::none()
            }
            PollPaceEvent::Sync { now, active: true, poll: Some((polled, due)) } => {
                // Timers at or beyond TIMER_FRAME (including wakes after idle) keep their own
                // time without querying DWM or snapping to vblank.
                if due >= polled + TIMER_FRAME {
                    *self = match *self {
                        PollPace::Armed { grid, sampled_at, .. }
                        | PollPace::Cached { grid, sampled_at }
                            if now < sampled_at + REFRESH_TTL =>
                        {
                            PollPace::Cached { grid, sampled_at }
                        }
                        PollPace::Fallback { sampled_at } if now < sampled_at + REFRESH_TTL => {
                            PollPace::Fallback { sampled_at }
                        }
                        _ => PollPace::Idle,
                    };
                    return Effects::none();
                }
                match *self {
                    PollPace::Armed {
                        polled: armed_polled,
                        due: armed_due,
                        grid,
                        sampled_at,
                        ..
                    } => {
                        // Keep an already-armed tick fixed until it fires or changes so
                        // `wake_deadline` and `new_events` always agree.
                        if armed_polled == polled && armed_due == due {
                            return Effects::none();
                        }
                        if now < sampled_at + REFRESH_TTL {
                            let at = pace_deadline(polled, due, grid);
                            *self = PollPace::Armed { polled, due, at, grid, sampled_at };
                            return Effects::none();
                        }
                        Effects::one(PollPaceEffect::SampleGrid { polled, due })
                    }
                    PollPace::Cached { grid, sampled_at } if now < sampled_at + REFRESH_TTL => {
                        let at = pace_deadline(polled, due, grid);
                        *self = PollPace::Armed { polled, due, at, grid, sampled_at };
                        Effects::none()
                    }
                    PollPace::Fallback { sampled_at } if now < sampled_at + REFRESH_TTL => {
                        Effects::none()
                    }
                    PollPace::Idle | PollPace::Cached { .. } | PollPace::Fallback { .. } => {
                        Effects::one(PollPaceEffect::SampleGrid { polled, due })
                    }
                }
            }
            PollPaceEvent::Grid { now, polled, due, grid } => {
                match grid.filter(|g| valid_period(g.interval)) {
                    Some(grid) => {
                        let at = pace_deadline(polled, due, grid);
                        *self = PollPace::Armed { polled, due, at, grid, sampled_at: now };
                    }
                    None => {
                        *self = PollPace::Fallback { sampled_at: now };
                    }
                }
                Effects::none()
            }
        }
    }

    /// The last sampled display grid, so re-sampling on a mixed-rate monitor keeps phase.
    #[doc(hidden)] pub fn previous_grid(&self) -> Option<VSyncGrid> {
        match *self {
            PollPace::Cached { grid, .. } | PollPace::Armed { grid, .. } => Some(grid),
            PollPace::Idle | PollPace::Fallback { .. } => None,
        }
    }

    /// Syncs with `rt`'s current poll wake at `now`, invoking `sample` only when the machine
    /// emits [`PollPaceEffect::SampleGrid`]. Passes the last sampled grid (so monitor-only grids
    /// keep phase across `REFRESH_TTL`) and the poll's wall timestamp (so a fresh synthetic grid
    /// anchors to the poll rather than firing early after a frame build).
    #[doc(hidden)] pub fn sync_with(
        &mut self,
        rt: &RuntimeCore,
        now: Instant,
        active: bool,
        mut sample: impl FnMut(Option<VSyncGrid>, Instant) -> Option<VSyncGrid>,
    ) {
        let poll = poll_wake_wall_core(rt).and_then(|(polled, due)| Some((polled?, due)));
        let previous = self.previous_grid();
        for effect in self.step(PollPaceEvent::Sync { now, active, poll }) {
            match effect {
                PollPaceEffect::SampleGrid { polled, due } => {
                    let grid = sample(previous, polled);
                    let _ = self.step(PollPaceEvent::Grid { now, polled, due, grid });
                }
            }
        }
    }

    /// The runtime's paced poll-only deadline (without motion-owned wakes) when active.
    #[doc(hidden)] pub fn poll_only_deadline(&self, rt: &RuntimeCore) -> Option<Instant> {
        poll_wake_wall_core(rt).map(|(polled, due)| match (polled, *self) {
            (
                Some(polled),
                PollPace::Armed { polled: armed_polled, due: armed_due, at, .. },
            ) if armed_polled == polled && armed_due == due => at,
            (Some(polled), _) => due.max(polled + TIMER_FRAME),
            (None, _) => due,
        })
    }

    /// The runtime's next timer deadline as both `wake_deadline` and `new_events` see it.
    /// Pure read: never mutates state or calls the OS, so both callers always agree.
    #[doc(hidden)] pub fn deadline_for(&self, rt: &RuntimeCore, active: bool) -> Option<Instant> {
        if !active {
            return timer_deadline_core(rt);
        }
        self.poll_only_deadline(rt).into_iter().chain(motion_wake_wall_core(rt)).min()
    }
}

fn pace_deadline(polled: Instant, due: Instant, grid: VSyncGrid) -> Instant {
    if due < polled + grid.interval {
        next_tick(polled, grid)
    } else {
        due
    }
}

fn valid_period(period: Duration) -> bool {
    period >= MIN_REFRESH && period <= MAX_REFRESH
}

#[doc(hidden)] pub fn periods_match(a: Duration, b: Duration) -> bool {
    let diff = a.abs_diff(b).as_nanos();
    let max = a.max(b).as_nanos();
    max > 0 && diff * 20 <= max // within 5%
}

/// Converts a non-negative tick count at `freq` ticks/second into a `Duration` without
/// silent `u128 -> u64` truncation or multiplication overflow.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
fn ticks_to_duration(ticks: u128, freq: u128) -> Option<Duration> {
    let ns = ticks.checked_mul(1_000_000_000)? / freq;
    u64::try_from(ns).ok().map(Duration::from_nanos)
}

/// Converts an optional monitor refresh rate in millihertz into a validated frame period
/// within `MIN_REFRESH..=MAX_REFRESH` (10 Hz ..= 1000 Hz), falling back to `TIMER_FRAME` (60 Hz)
/// when unknown or invalid (such as Win32's 1 Hz virtual RDP sentinel).
#[doc(hidden)] pub fn validated_refresh_interval(monitor_mhz: Option<u32>) -> Duration {
    monitor_mhz
        .filter(|&mhz| mhz >= 10_000)
        .map(|mhz| Duration::from_nanos(1_000_000_000_000u64 / u64::from(mhz)))
        .filter(|&d| valid_period(d))
        .unwrap_or(TIMER_FRAME)
}

/// Validates raw `DWM_TIMING_INFO` + QPC values and converts them to a [`VSyncGrid`] on `now`'s
/// clock, matching Chromium's `TryGetVSyncParamsFromDwmCompInfo` (`ui/gl/vsync_provider_win.cc`)
/// while also rejecting zero `qpc_vblank`, non-positive `qpc_now`, absurd frequencies, and
/// stale or future phase skew.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub fn dwm_grid_from_raw(
    now: Instant,
    qpc_now: i64,
    qpc_freq: i64,
    qpc_vblank: u64,
    qpc_refresh_period: u64,
    rate_num: u32,
    rate_den: u32,
) -> Option<VSyncGrid> {
    if !(MIN_QPC_FREQ..=MAX_QPC_FREQ).contains(&qpc_freq)
        || qpc_now <= 0
        || qpc_vblank == 0
        || qpc_vblank > i64::MAX as u64
        || qpc_refresh_period > i64::MAX as u64
    {
        return None;
    }
    let freq = qpc_freq as u128;
    let rate_interval = (rate_num > 0 && rate_den > 0)
        .then(|| ticks_to_duration(u128::from(rate_den), u128::from(rate_num)))
        .flatten();
    let qpc_interval = ticks_to_duration(u128::from(qpc_refresh_period), freq)?;
    let interval = if qpc_interval < MIN_REFRESH
        || rate_interval.is_some_and(|r| !r.is_zero() && qpc_interval < r / 2)
    {
        rate_interval?
    } else {
        qpc_interval
    };
    if !valid_period(interval) {
        return None;
    }
    let delta_ticks = i128::from(qpc_vblank as i64) - i128::from(qpc_now);
    let delta = ticks_to_duration(delta_ticks.unsigned_abs(), freq)?;
    let timebase = if delta_ticks > 0 {
        if delta > interval {
            return None;
        }
        now.checked_add(delta)?
    } else {
        if delta > MAX_VBLANK_AGE {
            return None;
        }
        now.checked_sub(delta)?
    };
    Some(VSyncGrid { timebase, interval })
}

/// Computes the next display vblank deadline after `now` from raw `DWM_TIMING_INFO` + QPC values,
/// falling back cleanly to `now + TIMER_FRAME` (60 Hz) whenever any field is invalid.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn next_vblank_from_raw(
    now: Instant,
    qpc_now: i64,
    qpc_freq: i64,
    qpc_vblank: u64,
    qpc_refresh_period: u64,
    rate_num: u32,
    rate_den: u32,
) -> Instant {
    dwm_grid_from_raw(
        now,
        qpc_now,
        qpc_freq,
        qpc_vblank,
        qpc_refresh_period,
        rate_num,
        rate_den,
    )
    .map_or(now + TIMER_FRAME, |grid| next_tick(now, grid))
}

/// Resolves the window's display vblank grid from DWM timing and the window's monitor refresh
/// rate in millihertz, following Chromium's `VSyncProviderWin` mixed-rate monitor rules.
#[doc(hidden)] pub fn resolve_grid(
    dwm: Option<VSyncGrid>,
    monitor_mhz: Option<u32>,
    previous: Option<VSyncGrid>,
    anchor: Instant,
) -> Option<VSyncGrid> {
    let dwm = dwm.filter(|g| valid_period(g.interval));
    let monitor = monitor_mhz
        .filter(|&mhz| mhz >= 1_000)
        .map(|mhz| Duration::from_nanos(1_000_000_000_000u64 / u64::from(mhz)))
        .filter(|&d| valid_period(d));
    match (dwm, monitor) {
        (Some(dwm), Some(mon)) if periods_match(dwm.interval, mon) => Some(dwm),
        (_, Some(mon)) => {
            let timebase = previous
                .filter(|prev| periods_match(prev.interval, mon))
                .map_or(anchor, |prev| prev.timebase);
            Some(VSyncGrid { timebase, interval: mon })
        }
        (Some(dwm), None) => Some(dwm),
        (None, None) => None,
    }
}

/// Resolves a phase-locked display refresh grid from the monitor's refresh rate in millihertz
/// (Linux/BSD Wayland `wl_output.mode` or X11 XRandR), preserving the previous grid's phase
/// across re-samples on the same monitor and returning `None` (60 Hz `TIMER_FRAME` fallback) when
/// unknown or invalid.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub fn monitor_grid(
    monitor_mhz: Option<u32>,
    previous: Option<VSyncGrid>,
    anchor: Instant,
) -> Option<VSyncGrid> {
    resolve_grid(None, monitor_mhz, previous, anchor)
}

/// Picks the monitor refresh rate in millihertz from `current` (if the window's monitor is
/// known), or from the sole monitor in `available` when `current` is `None` (such as Wayland
/// before `wl_surface.enter` arrives). On multi-monitor setups with unknown placement, returns
/// `None` rather than guessing the wrong display.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub fn pick_refresh_mhz(
    current: Option<Option<u32>>,
    available: impl IntoIterator<Item = Option<u32>>,
) -> Option<u32> {
    match current {
        Some(mhz) => mhz,
        None => {
            let mut iter = available.into_iter();
            let only = iter.next()?;
            iter.next().is_none().then_some(only).flatten()
        }
    }
}

/// Reads the refresh rate in millihertz of `window`'s current monitor without querying
/// `available_monitors` unless `current_monitor` is `None`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn window_refresh_mhz(window: &winit::window::Window) -> Option<u32> {
    match window.current_monitor() {
        Some(monitor) => monitor.refresh_rate_millihertz(),
        None => pick_refresh_mhz(None, window.available_monitors().map(|m| m.refresh_rate_millihertz())),
    }
}

/// The earliest tick `timebase + k * interval` at or after `target` (Chromium's
/// `base::TimeTicks::SnappedToNextTick`).
#[doc(hidden)] pub fn snap_to_next_tick(target: Instant, grid: VSyncGrid) -> Instant {
    let period_ns = grid.interval.as_nanos();
    debug_assert!(period_ns > 0);
    if period_ns == 0 {
        return target;
    }
    let add_ns = if target >= grid.timebase {
        let diff = target.saturating_duration_since(grid.timebase).as_nanos();
        let rem = diff % period_ns;
        if rem == 0 { 0 } else { period_ns - rem }
    } else {
        let diff = grid.timebase.saturating_duration_since(target).as_nanos();
        diff % period_ns
    };
    u64::try_from(add_ns)
        .ok()
        .and_then(|ns| target.checked_add(Duration::from_nanos(ns)))
        .unwrap_or(target)
}

/// The next display tick strictly after `anchor` on `grid`, advancing an extra interval when
/// `anchor` falls within `JUDDER_GUARD` (500 us, clamped to `interval / 4`) of the snapped
/// tick so early timer wakes or vblank jitter never double-tick (Chromium's
/// `DelayBasedTimeSource::PostNextTickTask`).
#[doc(hidden)] pub fn next_tick(anchor: Instant, grid: VSyncGrid) -> Instant {
    let mut tick = snap_to_next_tick(anchor, grid);
    let guard = JUDDER_GUARD.min(grid.interval / 4);
    if anchor.checked_add(guard).is_some_and(|guarded| guarded >= tick) {
        tick = tick.checked_add(grid.interval).unwrap_or(tick);
    }
    tick
}

//! The display's refresh grid, from DWM: when presentations happen. A video picks its picture
//! for the refresh a frame will show at, rather than the moment the frame was built, so the
//! wobble in when frames are built never shows a picture twice or skips one.

#![allow(unsafe_code)]

use crate::lock::lock;
use rune_core::time::Instant;
use std::sync::Mutex;
use std::time::Duration;
use windows_sys::Win32::Graphics::Dwm::DWM_TIMING_INFO;
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// How long a reading of the grid (or a fallback cooldown) is trusted before it's read again.
const FRESH: Duration = Duration::from_secs(1);
/// A frame built now presents at the first refresh at least this far ahead.
const BUILD: Duration = Duration::from_millis(2);
const DEFAULT_PERIOD: Duration = Duration::from_nanos(16_666_667);

/// Valid refresh-period bounds (10 Hz ..= 1000 Hz), rejecting driver bugs such as a 29 us
/// `qpcRefreshPeriod` or a 1 Hz virtual RDP sentinel.
const MIN_REFRESH: Duration = Duration::from_millis(1);
const MAX_REFRESH: Duration = Duration::from_millis(100);

/// Valid QPC frequency bounds (1 kHz ..= 100 GHz).
const MIN_QPC_FREQ: i64 = 1_000;
const MAX_QPC_FREQ: i64 = 100_000_000_000;

/// Maximum tolerated age of a past `qpcVBlank` timestamp relative to `qpc_now` before rejecting
/// the sample as stale.
const MAX_VBLANK_AGE: Duration = Duration::from_secs(1);

type GetTiming = unsafe extern "system" fn(isize, *mut DWM_TIMING_INFO) -> i32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Grid {
    read: Instant,
    vblank: Instant,
    period: Duration,
}

/// Cached DWM refresh grid with explicit stale expiration and failure cooldown so a dead or
/// bogus VM/RDP DWM sample expires stale phase and falls back to the bounded 60 Hz cadence
/// without hammering `DwmGetCompositionTimingInfo` every frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GridCache {
    #[default]
    Empty,
    Valid(Grid),
    Fallback {
        checked_at: Instant,
    },
}

impl GridCache {
    fn resolve(&mut self, now: Instant, mut sample: impl FnMut(Instant) -> Option<Grid>) -> Option<Grid> {
        match *self {
            GridCache::Valid(g) if now.saturating_duration_since(g.read) < FRESH => return Some(g),
            GridCache::Fallback { checked_at } if now.saturating_duration_since(checked_at) < FRESH => {
                return None;
            }
            GridCache::Empty | GridCache::Valid(_) | GridCache::Fallback { .. } => {}
        }
        match sample(now) {
            Some(g) => {
                *self = GridCache::Valid(g);
                Some(g)
            }
            None => {
                *self = GridCache::Fallback { checked_at: now };
                None
            }
        }
    }
}

static GRID: Mutex<GridCache> = Mutex::new(GridCache::Empty);

fn grid() -> Option<Grid> {
    let now = rune_core::time::now();
    lock(&GRID).resolve(now, read)
}

fn ticks_to_duration(ticks: u128, freq: u128) -> Option<Duration> {
    let ns = ticks.checked_mul(1_000_000_000)? / freq;
    u64::try_from(ns).ok().map(Duration::from_nanos)
}

fn valid_period(period: Duration) -> bool {
    period >= MIN_REFRESH && period <= MAX_REFRESH
}

/// Validates raw `DWM_TIMING_INFO` + QPC values and converts them to a [`Grid`] on `now`'s clock
/// using checked arithmetic only: rejects zero `qpc_vblank`, non-positive `qpc_now`, wrapped
/// values above `i64::MAX`, absurd periods/frequencies, and stale or future phase skew so bogus
/// VM/RDP samples never panic (`now - ticks(ago)`).
fn grid_from_raw(
    now: Instant,
    qpc_now: i64,
    qpc_freq: i64,
    qpc_vblank: u64,
    qpc_refresh_period: u64,
    rate_num: u32,
    rate_den: u32,
) -> Option<Grid> {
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
    let period = if qpc_interval < MIN_REFRESH
        || rate_interval.is_some_and(|r| !r.is_zero() && qpc_interval < r / 2)
    {
        rate_interval?
    } else {
        qpc_interval
    };
    if !valid_period(period) {
        return None;
    }
    let delta_ticks = i128::from(qpc_vblank as i64) - i128::from(qpc_now);
    let delta = ticks_to_duration(delta_ticks.unsigned_abs(), freq)?;
    let vblank = if delta_ticks > 0 {
        if delta > period {
            return None;
        }
        now.checked_add(delta)?
    } else {
        if delta > MAX_VBLANK_AGE {
            return None;
        }
        now.checked_sub(delta)?
    };
    Some(Grid { read: now, vblank, period })
}

fn read(now: Instant) -> Option<Grid> {
    static TIMING: std::sync::OnceLock<Option<GetTiming>> = std::sync::OnceLock::new();
    // SAFETY: dwmapi's documented entry point at its documented signature.
    let get = (*TIMING.get_or_init(|| unsafe {
        super::mf::symbol(
            super::mf::system_library("dwmapi.dll")?,
            c"DwmGetCompositionTimingInfo",
        )
    }))?;
    // SAFETY: `DWM_TIMING_INFO` is a plain Win32 C struct where all-zero bytes are valid.
    let mut info: DWM_TIMING_INFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
    let (mut qpc, mut frequency) = (0i64, 0i64);
    // SAFETY: plain reads into locals.
    unsafe {
        if get(0, &mut info) < 0
            || QueryPerformanceCounter(&mut qpc) == 0
            || QueryPerformanceFrequency(&mut frequency) == 0
        {
            return None;
        }
    }
    grid_from_raw(
        now,
        qpc,
        frequency,
        info.qpcVBlank,
        info.qpcRefreshPeriod,
        info.rateRefresh.uiNumerator,
        info.rateRefresh.uiDenominator,
    )
}

fn period_for(grid: Option<Grid>) -> Duration {
    grid.map_or(DEFAULT_PERIOD, |g| g.period)
}

fn snap_with_grid(t: Instant, grid: Option<Grid>) -> Instant {
    let Some(g) = grid else { return t };
    let Some(target) = t.checked_add(BUILD) else { return t };
    let period = g.period.as_nanos();
    if period == 0 {
        return t;
    }
    let add_ns = if target >= g.vblank {
        let since = target.saturating_duration_since(g.vblank).as_nanos();
        let rem = since % period;
        if rem == 0 { 0 } else { period - rem }
    } else {
        let ahead = g.vblank.saturating_duration_since(target).as_nanos();
        ahead % period
    };
    u64::try_from(add_ns)
        .ok()
        .and_then(|ns| target.checked_add(Duration::from_nanos(ns)))
        .unwrap_or(target)
}

/// The display's refresh period.
pub(super) fn period() -> Duration {
    period_for(grid())
}

/// The refresh a frame built at `t` presents at: the first at least `BUILD` after it.
pub(super) fn snap(t: Instant) -> Instant {
    snap_with_grid(t, grid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_from_raw_accepts_valid_past_and_immediate_upcoming_vblank() {
        let now = rune_core::time::now();
        let freq = 10_000_000i64; // 10 MHz
        // 120 Hz (83_333 ticks = 8.3333 ms), last vblank 4 ms ago.
        let g = grid_from_raw(now, 1_000_000, freq, 960_000, 83_333, 120, 1).expect("valid 120 Hz");
        assert_eq!(g.period, Duration::from_nanos(8_333_300));
        assert_eq!(g.vblank, now.checked_sub(Duration::from_millis(4)).unwrap());

        // Upcoming vblank 3 ms ahead (<= 8.333 ms period) is accepted cleanly.
        let upcoming = grid_from_raw(now, 1_000_000, freq, 1_030_000, 83_333, 120, 1).expect("upcoming");
        assert_eq!(upcoming.vblank, now + Duration::from_millis(3));

        // Driver bug: 29 us qpcRefreshPeriod falls back to valid rateRefresh (165 Hz).
        let fb = grid_from_raw(now, 1_000_000, freq, 1_000_000, 290, 165, 1).expect("rate fallback");
        assert_eq!(fb.period, Duration::from_nanos(1_000_000_000 / 165));
    }

    #[test]
    fn grid_from_raw_rejects_zero_wrapped_future_stale_and_absurd_samples_without_panicking() {
        let now = rune_core::time::now();
        let freq = 10_000_000i64; // 10 MHz
        let period_60 = 166_667u64;

        // Zero qpcVBlank (RDP/headless bug that previously panicked in `now - ticks(ago)`).
        assert_eq!(grid_from_raw(now, i64::MAX / 2, freq, 0, period_60, 60, 1), None);
        // Non-positive qpc_now.
        assert_eq!(grid_from_raw(now, 0, freq, 1_000_000, period_60, 60, 1), None);
        assert_eq!(grid_from_raw(now, -5, freq, 1_000_000, period_60, 60, 1), None);
        // Wrapped u64 > i64::MAX for qpcVBlank or qpcRefreshPeriod.
        assert_eq!(grid_from_raw(now, 1_000_000, freq, i64::MAX as u64 + 1, period_60, 60, 1), None);
        assert_eq!(grid_from_raw(now, 1_000_000, freq, 1_000_000, i64::MAX as u64 + 1, 60, 1), None);
        // Future phase beyond one refresh period (e.g. 50 ms ahead on 60 Hz).
        assert_eq!(grid_from_raw(now, 1_000_000, freq, 1_500_000, period_60, 60, 1), None);
        // Stale phase beyond MAX_VBLANK_AGE (e.g. 2 s behind qpc_now).
        assert_eq!(grid_from_raw(now, 50_000_000, freq, 30_000_000, period_60, 60, 1), None);
        // Absurd period: 1 Hz virtual RDP sentinel (1 s > MAX_REFRESH), zero with no rateRefresh,
        // or huge i64::MAX period that would overflow u64 ns if naively truncated.
        assert_eq!(grid_from_raw(now, 1_000_000, freq, 1_000_000, 10_000_000, 1, 1), None);
        assert_eq!(grid_from_raw(now, 1_000_000, freq, 1_000_000, 0, 0, 0), None);
        assert_eq!(grid_from_raw(now, 1_000_000, freq, 1_000_000, i64::MAX as u64, 0, 0), None);
        // Absurd QPC frequency: zero, negative, sub-1 kHz, or above 100 GHz.
        assert_eq!(grid_from_raw(now, 1_000_000, 0, 1_000_000, period_60, 60, 1), None);
        assert_eq!(grid_from_raw(now, 1_000_000, -10_000_000, 1_000_000, period_60, 60, 1), None);
        assert_eq!(grid_from_raw(now, 1_000_000, 1, 1_000_000, period_60, 60, 1), None);
        assert_eq!(grid_from_raw(now, 1_000_000, i64::MAX, 1_000_000, period_60, 60, 1), None);
    }

    #[test]
    fn stale_grid_expires_to_bounded_60hz_fallback_and_recovers() {
        let t0 = rune_core::time::now();
        let valid_120 = Grid {
            read: t0,
            vblank: t0,
            period: Duration::from_nanos(8_333_333),
        };
        let mut cache = GridCache::default();
        let mut calls = 0u32;

        // Initial read caches 120 Hz grid.
        let g = cache.resolve(t0, |_| {
            calls += 1;
            Some(valid_120)
        });
        assert_eq!(g, Some(valid_120));
        assert_eq!(period_for(g), valid_120.period);
        assert_eq!(calls, 1);

        // Within FRESH, cache hits without re-querying DWM.
        let g2 = cache.resolve(t0 + Duration::from_millis(500), |_| {
            calls += 1;
            None
        });
        assert_eq!(g2, Some(valid_120));
        assert_eq!(calls, 1);

        // Once FRESH expires and DWM returns None (e.g. RDP disconnect), stale grid expires
        // cleanly and falls back to bounded 60 Hz DEFAULT_PERIOD instead of retaining stale phase.
        let t1 = t0 + FRESH;
        let expired = cache.resolve(t1, |_| {
            calls += 1;
            None
        });
        assert_eq!(expired, None);
        assert_eq!(period_for(expired), DEFAULT_PERIOD);
        assert_eq!(snap_with_grid(t1, expired), t1);
        assert_eq!(calls, 2);

        // Fallback cooldown prevents hammering DWM during FRESH.
        let cooled = cache.resolve(t1 + Duration::from_millis(400), |_| {
            calls += 1;
            Some(valid_120)
        });
        assert_eq!(cooled, None);
        assert_eq!(calls, 2);

        // After FRESH elapses, a valid DWM sample restores hardware grid tracking cleanly.
        let t2 = t1 + FRESH;
        let recovered = Grid {
            read: t2,
            vblank: t2,
            period: Duration::from_nanos(16_666_667),
        };
        let g3 = cache.resolve(t2, |_| {
            calls += 1;
            Some(recovered)
        });
        assert_eq!(g3, Some(recovered));
        assert_eq!(calls, 3);
    }

    #[test]
    fn snap_with_grid_aligns_past_and_upcoming_vblanks_without_overflow() {
        let t0 = rune_core::time::now();
        let period = Duration::from_millis(16);
        let past_grid = Grid { read: t0, vblank: t0, period };
        // t0 + BUILD (2 ms) snaps forward to t0 + 16 ms.
        assert_eq!(snap_with_grid(t0, Some(past_grid)), t0 + period);
        // Upcoming vblank 5 ms ahead: t0 + 2 ms < t0 + 5 ms -> snaps to t0 + 5 ms.
        let upcoming = Grid { read: t0, vblank: t0 + Duration::from_millis(5), period };
        assert_eq!(snap_with_grid(t0, Some(upcoming)), t0 + Duration::from_millis(5));
        // No grid -> returns t unchanged.
        assert_eq!(snap_with_grid(t0, None), t0);
    }
}

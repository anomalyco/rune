//! Windows DX12 / DXGI actual presentation timestamps for `App::on_frame_presented`.
//!
//! Reads `IDXGISwapChain::GetLastPresentCount` after each flip-model `Present` and polls
//! `IDXGISwapChain::GetFrameStatistics` (falling back to `IDXGISwapChainMedia::GetFrameStatisticsMedia`
//! if `GetFrameStatistics` returns `DXGI_ERROR_UNSUPPORTED`) to obtain the hardware `SyncQPCTime`
//! when that frame actually scanned out to the display.
//!
//! Because DXGI's frame-statistics API exposes only the most recently completed present rather
//! than a per-frame callback queue:
//! - An exact `PresentCount` match with `PresentRefreshCount == SyncRefreshCount` reports
//!   `Some(Instant)` mapped directly from `SyncQPCTime` onto `crate::time::now()` via
//!   `QueryPerformanceCounter` / `QueryPerformanceFrequency`. When those refresh counts differ,
//!   `SyncQPCTime` is shifted by the wrapping signed vblank delta using the display refresh rate
//!   when it is valid and bounded (and does not extrapolate past poll time), or reported as `None`
//!   rather than attributing another refresh's timestamp.
//! - Any older pending frame strictly behind `stats.PresentCount` (dropped by DWM before scanout
//!   or overwritten in DXGI's single slot before polling) reports `None` rather than fabricating a
//!   timestamp, unblocking newer landed frames in strict submission order.
//! - `DXGI_ERROR_FRAME_STATISTICS_DISJOINT` (expected on the first call or after a mode change)
//!   retries once immediately to clear the latch.
//! - `DXGI_ERROR_UNSUPPORTED` disables polling for the current swap chain and drops pending entries
//!   without faking callbacks.
//! - While frames are in flight, a bounded poll deadline (`4..=8 ms`) wakes the loop until either
//!   all frames land or `SETTLE_TIMEOUT` (150 ms) expires; once idle, zero wake deadlines exist.

#![allow(unsafe_code)]

use std::time::Duration;

use rune_gpu::win_com::{
    DXGI_ERROR_FRAME_STATISTICS_DISJOINT, DXGI_ERROR_UNSUPPORTED, DXGI_FRAME_STATISTICS,
    DXGI_FRAME_STATISTICS_MEDIA, DxWrapper, IDXGISwapChain3, IDXGISwapChainMedia,
};
use rune_win32::Win32::System::Performance::{
    QueryPerformanceCounter, QueryPerformanceFrequency,
};

use crate::time::Instant;

/// Sanity bound on QPC-to-now delta to reject bogus or uninitialized driver timestamps.
#[doc(hidden)] pub const MAX_CLOCK_SKEW: Duration = Duration::from_secs(60);

/// Maximum forward `PresentCount` jump accepted in one step before treating the counter as
/// reset or out-of-window.
const MAX_COUNT_WINDOW: u32 = 1024;

/// Maximum signed vblank gap (`|PresentRefreshCount - SyncRefreshCount|`) extrapolated from
/// `SyncQPCTime` using `refresh_hz`. Larger gaps indicate a stale/disjoint sync sample, an
/// unpopulated counter, or a display mode switch; report `None` rather than extrapolating far.
#[doc(hidden)] pub const MAX_REFRESH_DELTA: u32 = 64;

/// Valid display refresh bounds (10 Hz ..= 1000 Hz) for refresh-delta extrapolation, matching
/// `poll_pace::{MIN_REFRESH, MAX_REFRESH}` and rejecting Win32 `DEVMODEW` default-rate sentinels
/// (`0` and `1` Hz).
const MIN_REFRESH_HZ: f64 = 10.0;
const MAX_REFRESH_HZ: f64 = 1000.0;

/// Bounds on the idle-settle poll cadence while waiting for an in-flight DXGI present to scan out.
#[doc(hidden)] pub const MIN_POLL_INTERVAL: Duration = Duration::from_millis(4);
#[doc(hidden)] pub const MAX_POLL_INTERVAL: Duration = Duration::from_millis(8);

/// Maximum wait after the most recent tracked present before giving up (for example when the
/// window is occluded, minimized, or on a disconnected/RDP output) so idle CPU stays zero.
#[doc(hidden)] pub const SETTLE_TIMEOUT: Duration = crate::frame::present_time::SETTLE;

/// Raw DXGI frame statistics fields needed for presentation correlation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RawDxgiStats {
    #[doc(hidden)] pub present_count: u32,
    #[doc(hidden)] pub present_refresh_count: u32,
    #[doc(hidden)] pub sync_refresh_count: u32,
    #[doc(hidden)] pub sync_qpc_time: i64,
}

impl RawDxgiStats {
    /// Extracts correlation fields from a standard `DXGI_FRAME_STATISTICS` sample.
    #[doc(hidden)] pub fn from_std(stats: &DXGI_FRAME_STATISTICS) -> Self {
        Self {
            present_count: stats.PresentCount,
            present_refresh_count: stats.PresentRefreshCount,
            sync_refresh_count: stats.SyncRefreshCount,
            sync_qpc_time: stats.SyncQPCTime,
        }
    }

    /// Extracts correlation fields from a `DXGI_FRAME_STATISTICS_MEDIA` sample.
    #[doc(hidden)] pub fn from_media(stats: &DXGI_FRAME_STATISTICS_MEDIA) -> Self {
        Self {
            present_count: stats.PresentCount,
            present_refresh_count: stats.PresentRefreshCount,
            sync_refresh_count: stats.SyncRefreshCount,
            sync_qpc_time: stats.SyncQPCTime,
        }
    }
}

/// Result of one non-blocking DXGI frame-statistics query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum StatsRead {
    /// A populated sample returned by DXGI.
    Sample(RawDxgiStats),
    /// No completed presentation available yet (or transient disjoint/occlusion error).
    Pending,
    /// This swap chain does not support DXGI frame statistics (`DXGI_ERROR_UNSUPPORTED`).
    Unsupported,
}

/// Narrow testable seam over `IDXGISwapChain3` and the Windows QPC clock.
#[doc(hidden)] pub trait DxgiStatsSeam {
    fn last_present_count(&self) -> Option<u32>;
    fn frame_statistics(&self) -> StatsRead;
    fn qpc_clock(&self) -> Option<(i64, i64)>;
}

/// Live `IDXGISwapChain3` implementation of [`DxgiStatsSeam`].
struct SwapChainSeam<'a>(&'a IDXGISwapChain3);

impl DxgiStatsSeam for SwapChainSeam<'_> {
    fn last_present_count(&self) -> Option<u32> {
        // SAFETY: `self.0` is a live `IDXGISwapChain3` borrowed while the surface is alive.
        unsafe { self.0.GetLastPresentCount() }.ok()
    }

    fn frame_statistics(&self) -> StatsRead {
        // SAFETY: `self.0` is a live `IDXGISwapChain3` with valid out-parameter.
        let read_std = || unsafe {
            let mut stats = DXGI_FRAME_STATISTICS::default();
            self.0.GetFrameStatistics(&mut stats).map(|()| RawDxgiStats::from_std(&stats))
        };
        match read_std() {
            Ok(sample) => StatsRead::Sample(sample),
            Err(err) if err == DXGI_ERROR_FRAME_STATISTICS_DISJOINT => match read_std() {
                Ok(sample) => StatsRead::Sample(sample),
                Err(_) => StatsRead::Pending,
            },
            Err(err) if err == DXGI_ERROR_UNSUPPORTED => {
                // DirectComposition flip swap chains may expose `IDXGISwapChainMedia`.
                let Ok(media) = self.0.cast::<IDXGISwapChainMedia>() else {
                    return StatsRead::Unsupported;
                };
                // SAFETY: `media` is a live `IDXGISwapChainMedia` interface on the same swap chain.
                let read_media = || unsafe {
                    let mut stats = DXGI_FRAME_STATISTICS_MEDIA::default();
                    media
                        .GetFrameStatisticsMedia(&mut stats)
                        .map(|()| RawDxgiStats::from_media(&stats))
                };
                match read_media() {
                    Ok(sample) => StatsRead::Sample(sample),
                    Err(e) if e == DXGI_ERROR_FRAME_STATISTICS_DISJOINT => {
                        match read_media() {
                            Ok(sample) => StatsRead::Sample(sample),
                            Err(_) => StatsRead::Pending,
                        }
                    }
                    Err(e) if e == DXGI_ERROR_UNSUPPORTED => StatsRead::Unsupported,
                    Err(_) => StatsRead::Pending,
                }
            }
            Err(_) => StatsRead::Pending,
        }
    }

    fn qpc_clock(&self) -> Option<(i64, i64)> {
        let (mut qpc, mut freq) = (0i64, 0i64);
        // SAFETY: plain out-pointers; both Win32 APIs have no preconditions.
        let ok = unsafe {
            QueryPerformanceCounter(&mut qpc) != 0 && QueryPerformanceFrequency(&mut freq) != 0
        };
        (ok && qpc > 0 && freq > 0).then_some((qpc, freq))
    }
}

/// Converts a DXGI `SyncQPCTime` tick count to a Rust [`Instant`] using paired `now` /
/// `QueryPerformanceCounter` / `QueryPerformanceFrequency` readings.
///
/// Rejects non-positive frequencies or timestamps and deltas exceeding [`MAX_CLOCK_SKEW`].
#[doc(hidden)] pub fn qpc_to_instant(
    now: Instant,
    qpc_now: i64,
    qpc_freq: i64,
    sync_qpc: i64,
) -> Option<Instant> {
    if qpc_freq <= 0 || qpc_now <= 0 || sync_qpc <= 0 {
        return None;
    }
    let delta_ticks = i128::from(sync_qpc) - i128::from(qpc_now);
    let delta_ns = delta_ticks.unsigned_abs().checked_mul(1_000_000_000)? / (qpc_freq as u128);
    if delta_ns > MAX_CLOCK_SKEW.as_nanos() {
        return None;
    }
    let delta = Duration::from_nanos(delta_ns as u64);
    if delta_ticks >= 0 {
        now.checked_add(delta)
    } else {
        now.checked_sub(delta)
    }
}

/// Resolves a matched DXGI frame-statistics sample onto a Rust [`Instant`].
///
/// When `present_refresh_count == sync_refresh_count`, converts `sync_qpc_time` directly via
/// [`qpc_to_instant`]. When the display refresh and scheduler sync refresh differ, extrapolates
/// `sync_qpc_time + (present_refresh_count - sync_refresh_count) / refresh_hz` across `u32`
/// wraparound only when `refresh_hz` is in [`MIN_REFRESH_HZ`]`..=`[`MAX_REFRESH_HZ`], the signed
/// refresh delta fits within [`MAX_REFRESH_DELTA`], neither count is an unpopulated zero, and the
/// adjusted instant does not lie after `now`, beyond [`MAX_CLOCK_SKEW`], or before QPC epoch;
/// otherwise returns `None` instead of reporting another refresh's timestamp.
#[doc(hidden)] pub fn stats_presented_at(
    now: Instant,
    qpc_now: i64,
    qpc_freq: i64,
    stats: RawDxgiStats,
    refresh_hz: Option<f64>,
) -> Option<Instant> {
    if stats.present_refresh_count == stats.sync_refresh_count {
        return qpc_to_instant(now, qpc_now, qpc_freq, stats.sync_qpc_time);
    }
    if qpc_freq <= 0 || qpc_now <= 0 || stats.sync_qpc_time <= 0 {
        return None;
    }
    let delta_refreshes = stats.present_refresh_count.wrapping_sub(stats.sync_refresh_count) as i32;
    let abs_delta = delta_refreshes.unsigned_abs();
    if abs_delta > MAX_REFRESH_DELTA {
        return None;
    }
    // Reject an unpopulated zero refresh count paired with a small positive count while still
    // permitting a wrapped `u32::MAX -> 0` (or `0 <- u32::MAX`) transition across the seam.
    if (stats.present_refresh_count == 0 && delta_refreshes < 0)
        || (stats.sync_refresh_count == 0 && delta_refreshes > 0)
    {
        return None;
    }
    let hz =
        refresh_hz.filter(|hz| hz.is_finite() && (MIN_REFRESH_HZ..=MAX_REFRESH_HZ).contains(hz))?;
    let sync_delta_ticks = i128::from(stats.sync_qpc_time) - i128::from(qpc_now);
    let sync_delta_abs_ns =
        sync_delta_ticks.unsigned_abs().checked_mul(1_000_000_000)? / (qpc_freq as u128);
    if sync_delta_abs_ns > MAX_CLOCK_SKEW.as_nanos() {
        return None;
    }
    let sync_delta_ns =
        if sync_delta_ticks >= 0 { sync_delta_abs_ns as i128 } else { -(sync_delta_abs_ns as i128) };
    let offset_abs_ns = ((f64::from(abs_delta) * 1_000_000_000.0) / hz).round() as u128;
    let offset_ns =
        if delta_refreshes >= 0 { offset_abs_ns as i128 } else { -(offset_abs_ns as i128) };
    let total_delta_ns = sync_delta_ns.checked_add(offset_ns)?;
    if total_delta_ns > 0 || total_delta_ns.unsigned_abs() > MAX_CLOCK_SKEW.as_nanos() {
        return None;
    }
    let sync_qpc_ns = (i128::from(stats.sync_qpc_time) * 1_000_000_000) / i128::from(qpc_freq);
    if sync_qpc_ns.checked_add(offset_ns)? <= 0 {
        return None;
    }
    now.checked_sub(Duration::from_nanos(total_delta_ns.unsigned_abs() as u64))
}

/// Poll cadence for waiting on an in-flight DXGI frame: half a display refresh clamped to
/// `4..=8 ms` so 60 Hz and 120 Hz+ panels settle within 1–2 wakes without spinning.
#[doc(hidden)] pub fn poll_interval(refresh_hz: Option<f64>) -> Duration {
    let Some(hz) = refresh_hz.filter(|hz| hz.is_finite() && *hz > 0.0) else {
        return MAX_POLL_INTERVAL;
    };
    let half_period_ns = (500_000_000.0 / hz).round().clamp(0.0, u64::MAX as f64) as u64;
    Duration::from_nanos(half_period_ns).clamp(MIN_POLL_INTERVAL, MAX_POLL_INTERVAL)
}

/// Mode of [`DxgiPresentTracker`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// No in-flight tracked presents; idle with no wake deadline.
    #[default]
    Idle,
    /// At least one tracked present is waiting for `GetFrameStatistics` to advance.
    Waiting {
        last_submitted: Instant,
        next_poll: Instant,
    },
    /// This swap chain reported `DXGI_ERROR_UNSUPPORTED`; disabled until the swap chain resets.
    Unsupported,
}

/// Outcome of polling [`DxgiPresentTracker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PollAction {
    /// No new completions; keep waiting if entries remain.
    KeepWaiting,
    /// One or more completions were pushed to `out`.
    Completed,
    /// Swap chain does not support DXGI stats or `SETTLE_TIMEOUT` elapsed: caller should drop
    /// remaining waiting entries without faking callbacks so the window stays idle.
    StopWaiting,
}

/// Per-window DXGI presentation timestamp tracker owned by Windows `Win::native`.
#[derive(Default)]
#[doc(hidden)] pub struct DxgiPresentTracker {
    #[doc(hidden)] pub state: State,
    /// Most recent `GetLastPresentCount()` mapped to a monotonic `u64` across `u32` wraparound.
    #[doc(hidden)] pub last_present_raw: Option<(u32, u64)>,
    /// Highest unwrapped `PresentCount` already resolved from `GetFrameStatistics`.
    #[doc(hidden)] pub last_stats_count: Option<u64>,
    /// Whether `last_present_raw` tracks DXGI's current `PresentCount` with zero intervening
    /// untracked/failed/occluded presents or settle timeouts.
    #[doc(hidden)] pub predictable: bool,
    /// Scratch buffer for `waiting_drawables`, reused to avoid per-frame allocations.
    #[doc(hidden)] pub pending_scratch: Vec<u64>,
    /// Scratch buffer for completions, reused to avoid per-frame allocations.
    #[doc(hidden)] pub completions_scratch: Vec<(u64, Option<Instant>)>,
}

impl DxgiPresentTracker {
    /// Whether [`Self::record_pending_present`] can predict the next monotonic `PresentCount`
    /// without synchronously querying `IDXGISwapChain::GetLastPresentCount` after an off-thread
    /// present (true on `Unsupported`, or once a synchronous `record_present` seeded
    /// `last_present_raw` with no intervening untracked/failed present or settle timeout).
    #[inline]
    #[doc(hidden)] pub fn can_record_pending_present(&self) -> bool {
        matches!(self.state, State::Unsupported)
            || (self.predictable && self.last_present_raw.is_some())
    }

    /// Invalidates optimistic `PresentCount` prediction while preserving `last_present_raw` for
    /// `u32` wraparound continuity, so the next tracked frame re-seeds synchronously.
    #[inline]
    #[doc(hidden)] pub fn note_untracked_present(&mut self) {
        self.predictable = false;
    }

    /// Pushes an expired `next_poll` forward by `poll_interval` (capped at `SETTLE_TIMEOUT`) when
    /// polling is deferred because an off-thread `Present1` is still running, avoiding a busy-spin
    /// on [`Self::next_deadline`].
    #[doc(hidden)] pub fn defer_poll_while_in_flight(
        &mut self,
        now: Instant,
        refresh_hz: Option<f64>,
    ) {
        if let State::Waiting { last_submitted, next_poll } = self.state
            && now >= next_poll
        {
            let expire = last_submitted + SETTLE_TIMEOUT;
            self.state = State::Waiting {
                last_submitted,
                next_poll: (now + poll_interval(refresh_hz)).min(expire),
            };
        }
    }

    /// Advances the tracked `PresentCount` by one for an off-thread present queued after
    /// `last_present_raw` was seeded by a prior synchronous frame.
    #[doc(hidden)] pub fn record_pending_present(
        &mut self,
        now: Instant,
        refresh_hz: Option<f64>,
    ) -> Option<u64> {
        if matches!(self.state, State::Unsupported) || !self.predictable {
            return None;
        }
        let (prev_raw, prev_u64) = self.last_present_raw?;
        let raw = prev_raw.wrapping_add(1);
        let unwrapped = prev_u64 + 1;
        self.last_present_raw = Some((raw, unwrapped));
        self.state = State::Waiting {
            last_submitted: now,
            next_poll: now + poll_interval(refresh_hz),
        };
        Some(unwrapped)
    }

    /// Records the `PresentCount` of a just-presented frame on `surface`.
    #[doc(hidden)] pub fn record_present(
        &mut self,
        surface: &rune_gpu::Surface<'_>,
        now: Instant,
        refresh_hz: Option<f64>,
    ) -> Option<u64> {
        if matches!(self.state, State::Unsupported) {
            return None;
        }
        let Some(swap_chain) = surface.swap_chain() else {
            self.predictable = false;
            return None;
        };
        self.record_present_with(&SwapChainSeam(&swap_chain), now, refresh_hz)
    }

    /// Testable core of [`Self::record_present`].
    #[doc(hidden)] pub fn record_present_with(
        &mut self,
        seam: &impl DxgiStatsSeam,
        now: Instant,
        refresh_hz: Option<f64>,
    ) -> Option<u64> {
        if matches!(self.state, State::Unsupported) {
            return None;
        }
        let Some(raw) = seam.last_present_count() else {
            self.predictable = false;
            return None;
        };
        let unwrapped = match self.last_present_raw {
            None => {
                if raw == 0 {
                    self.predictable = false;
                    return None;
                }
                u64::from(raw)
            }
            Some((prev_raw, prev_u64)) => {
                let delta = raw.wrapping_sub(prev_raw);
                if delta == 0 || delta > MAX_COUNT_WINDOW {
                    self.predictable = false;
                    return None;
                }
                prev_u64 + u64::from(delta)
            }
        };
        self.last_present_raw = Some((raw, unwrapped));
        self.predictable = true;
        self.state = State::Waiting {
            last_submitted: now,
            next_poll: now + poll_interval(refresh_hz),
        };
        Some(unwrapped)
    }

    /// Polls `surface`'s DXGI swap chain and applies any landed presentation timestamps directly
    /// to `reports`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn poll_surface(
        &mut self,
        surface: &rune_gpu::Surface<'_>,
        reports: &mut crate::frame::presented::FramePresentReports,
        after: &crate::frame::after_presented::AfterPresentedTracker,
        extra_pending: &[u64],
        now: Instant,
        refresh_hz: Option<f64>,
        after_out: &mut Vec<(u64, Option<Instant>)>,
    ) -> bool {
        after_out.clear();
        if !reports.has_pending() && !after.has_pending_drawable() && extra_pending.is_empty() {
            if matches!(self.state, State::Waiting { .. }) {
                self.state = State::Idle;
            }
            return false;
        }
        if matches!(self.state, State::Unsupported) {
            reports.drop_pending();
            return true;
        }
        let Some(swap_chain) = surface.swap_chain() else {
            return false;
        };
        let mut pending = std::mem::take(&mut self.pending_scratch);
        let mut completions = std::mem::take(&mut self.completions_scratch);
        reports.waiting_drawables(&mut pending);
        after.extend_waiting_drawables(&mut pending);
        for &seq in extra_pending {
            if !pending.contains(&seq) {
                pending.push(seq);
            }
        }
        completions.clear();
        let action = self.poll_with(
            &SwapChainSeam(&swap_chain),
            now,
            refresh_hz,
            &pending,
            &mut completions,
        );
        let mut stopped = false;
        match action {
            PollAction::Completed => {
                after_out.extend_from_slice(&completions);
                reports.apply_completions(completions.drain(..));
            }
            PollAction::StopWaiting => {
                reports.drop_pending();
                stopped = true;
            }
            PollAction::KeepWaiting => {}
        }
        self.pending_scratch = pending;
        self.completions_scratch = completions;
        stopped
    }

    /// Testable core of [`Self::poll_surface`].
    #[doc(hidden)] pub fn poll_with(
        &mut self,
        seam: &impl DxgiStatsSeam,
        now: Instant,
        refresh_hz: Option<f64>,
        pending: &[u64],
        out: &mut Vec<(u64, Option<Instant>)>,
    ) -> PollAction {
        if pending.is_empty() {
            if matches!(self.state, State::Waiting { .. }) {
                self.state = State::Idle;
            }
            return PollAction::KeepWaiting;
        }
        if matches!(self.state, State::Unsupported) {
            return PollAction::StopWaiting;
        }
        match seam.frame_statistics() {
            StatsRead::Unsupported => {
                self.state = State::Unsupported;
                return PollAction::StopWaiting;
            }
            StatsRead::Sample(stats) => {
                if let Some(stats_u64) = self.unwrap_stats_count(stats)
                    && self.last_stats_count.is_none_or(|prev| stats_u64 >= prev)
                    && pending.iter().any(|&p| p <= stats_u64)
                {
                    let presented_at = seam.qpc_clock().and_then(|(qpc_now, qpc_freq)| {
                        stats_presented_at(now, qpc_now, qpc_freq, stats, refresh_hz)
                    });
                    let mut all_resolved = true;
                    for &p in pending {
                        if p == stats_u64 {
                            out.push((p, presented_at));
                        } else if p < stats_u64 {
                            // Superseded/dropped before scanout or overwritten before poll:
                            // never fabricate a timestamp, and unblock newer landed frames.
                            out.push((p, None));
                        } else {
                            all_resolved = false;
                        }
                    }
                    self.last_stats_count = Some(stats_u64);
                    if all_resolved {
                        self.state = State::Idle;
                    } else if let State::Waiting { last_submitted, .. } = self.state {
                        let interval = poll_interval(refresh_hz);
                        self.state = State::Waiting {
                            last_submitted,
                            next_poll: (now + interval).min(last_submitted + SETTLE_TIMEOUT),
                        };
                    }
                    return PollAction::Completed;
                }
            }
            StatsRead::Pending => {}
        }

        if let State::Waiting { last_submitted, next_poll } = self.state {
            let expire = last_submitted + SETTLE_TIMEOUT;
            if now >= expire {
                self.state = State::Idle;
                self.predictable = false;
                return PollAction::StopWaiting;
            }
            if now >= next_poll {
                self.state = State::Waiting {
                    last_submitted,
                    next_poll: (now + poll_interval(refresh_hz)).min(expire),
                };
            }
        }
        PollAction::KeepWaiting
    }

    fn unwrap_stats_count(&self, stats: RawDxgiStats) -> Option<u64> {
        if stats.sync_qpc_time <= 0 {
            return None;
        }
        let (last_raw, last_u64) = self.last_present_raw?;
        // A fresh swap chain reports PresentCount == 0 before any frame has scanned out; only
        // accept 0 after the u32 counter has wrapped past u32::MAX.
        if stats.present_count == 0 && last_u64 <= u64::from(u32::MAX) {
            return None;
        }
        let signed_diff = stats.present_count.wrapping_sub(last_raw) as i32;
        if signed_diff <= 0 {
            let behind = u32::try_from(-signed_diff).ok()?;
            if behind > MAX_COUNT_WINDOW {
                return None;
            }
            last_u64.checked_sub(u64::from(behind))
        } else {
            let ahead = u32::try_from(signed_diff).ok()?;
            if ahead > MAX_COUNT_WINDOW {
                return None;
            }
            last_u64.checked_add(u64::from(ahead))
        }
    }

    /// Next event-loop wake deadline while waiting for an in-flight DXGI frame to scan out, or
    /// `None` when idle or unsupported.
    #[doc(hidden)] pub fn next_deadline(&self) -> Option<Instant> {
        match self.state {
            State::Waiting { next_poll, .. } => Some(next_poll),
            State::Idle | State::Unsupported => None,
        }
    }

    /// Transitions `Waiting` back to `Idle` once no pending frames remain, preserving
    /// `Unsupported` and the swap chain's `PresentCount` baseline.
    #[doc(hidden)] pub fn clear_waiting(&mut self) {
        if matches!(self.state, State::Waiting { .. }) {
            self.state = State::Idle;
        }
    }

    /// Clears all state when the swap chain is replaced, lost, hidden, or released.
    #[doc(hidden)] pub fn reset(&mut self) {
        self.state = State::Idle;
        self.last_present_raw = None;
        self.last_stats_count = None;
        self.predictable = false;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_unsupported(&self) -> bool {
        matches!(self.state, State::Unsupported)
    }
}

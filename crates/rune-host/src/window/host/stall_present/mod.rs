//! Off-thread spatial-node redraw of the last committed frame while the app thread is stalled.
//!
//! When a macOS Metal window finishes presenting a frame with active spatial-node motion tracks,
//! it arms a dedicated per-window helper thread (spawned lazily on first use, `0` threads for idle
//! apps). If the app thread starts its next frame on time, the lease is revoked before the stall
//! threshold elapses and the worker never draws. If a callback blocks the app thread past the
//! threshold, the worker samples the analytic [`SpatialMotionPath`](rune_present::spatial_motion::SpatialMotionPath)s,
//! updates `spatial_buf`, replays the committed frame, and calls `wait_until_scheduled` before
//! handing ownership safely back to the main thread.
//!
//! Opt out at launch with `RUNE_OFF_THREAD_REDRAW=0` (or `off` / `false`).

#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(
        test,
        all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::frame::present_time::slot::PresentedTimeSlot;
use crate::time::Instant;

pub(crate) mod hit;
#[cfg(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop")))]
mod macos;
pub(crate) mod quads;
pub(crate) mod snapshot;
#[cfg(test)]
mod tests;

#[cfg(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop")))]
pub(crate) use macos::StallPresent;

/// Maximum buffered off-thread frame records kept before the worker self-disarms, leaving headroom
/// inside `FramePresentReports`'s 64-entry correlation queue.
pub(crate) const MAX_STALL_RECORDS: usize = 48;

/// Backoff delay when `get_current_texture()` reports `Timeout` (in-flight slot busy).
#[cfg_attr(
    not(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))),
    allow(dead_code)
)]
pub(crate) const TIMEOUT_RETRY: Duration = Duration::from_millis(2);

/// Parses `RUNE_OFF_THREAD_REDRAW`: enabled by default unless set to `0`, `false`, `off`, or `no`.
#[inline]
pub(crate) fn parse_enabled_env(val: Option<&str>) -> bool {
    let Some(raw) = val else { return true };
    let v = raw.trim();
    !(v == "0"
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("no"))
}

/// Cached launch-time opt-out check for `RUNE_OFF_THREAD_REDRAW`.
#[cfg_attr(
    not(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))),
    allow(dead_code)
)]
pub(crate) fn off_thread_redraw_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let val = rune_core::env::var("RUNE_OFF_THREAD_REDRAW");
        parse_enabled_env(val.as_deref())
    })
}

/// Grace margin added past one display refresh period before the helper thread assumes the app
/// thread is blocked and draws a stall frame.
#[inline]
pub(crate) fn stall_grace(period: Duration) -> Duration {
    (period / 4).clamp(Duration::from_millis(2), Duration::from_millis(4))
}

/// Timing state from a revoked `stall_present` lease whose worker drew at least one frame, used
/// to align the main thread's first frame back onto the same refresh grid without stepping behind
/// the last pose shown on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StallHandoff {
    /// Display-link target (`FrameClock::last()`) of the committed frame that armed the lease.
    pub anchor: Instant,
    /// Display refresh period defining the worker's `anchor + n * period` sample grid.
    pub period: Duration,
    /// Lead between the armed frame's submit time and `anchor`.
    pub lead: Duration,
    /// Latest `sample_at` actually presented by the worker during the revoked epoch, if any.
    pub last_sample_at: Option<Instant>,
}

/// Floors `at` onto the refresh grid `anchor + n * period` (`n >= 0`).
///
/// Returns `anchor` when `at <= anchor`, and falls back to `at` when `period` is zero.
#[inline]
pub(crate) fn floor_to_refresh_grid(anchor: Instant, period: Duration, at: Instant) -> Instant {
    if at <= anchor {
        return anchor;
    }
    let period_ns = period.as_nanos();
    if period_ns == 0 {
        return at;
    }
    let rem_ns = at.saturating_duration_since(anchor).as_nanos() % period_ns;
    // `rem_ns < period_ns`, so the quotient fits in `u64` (bounded by `period.as_secs()`) and
    // subtracting `rem` from `at` stays `>= anchor` with exact integer precision.
    let rem = Duration::new(
        (rem_ns / 1_000_000_000) as u64,
        (rem_ns % 1_000_000_000) as u32,
    );
    at.checked_sub(rem).unwrap_or(anchor)
}

/// Rounds `at` to the nearest point on the refresh grid `anchor + n * period` (`n >= 0`),
/// breaking exact half-period ties upward.
///
/// Returns `anchor` when `at <= anchor`, and falls back to `at` when `period` is zero.
#[inline]
pub(crate) fn round_to_refresh_grid(anchor: Instant, period: Duration, at: Instant) -> Instant {
    if at <= anchor {
        return anchor;
    }
    let period_ns = period.as_nanos();
    if period_ns == 0 {
        return at;
    }
    let floored = floor_to_refresh_grid(anchor, period, at);
    let rem_ns = at.saturating_duration_since(floored).as_nanos();
    if rem_ns >= period_ns.div_ceil(2) {
        floored.checked_add(period).unwrap_or(floored)
    } else {
        floored
    }
}

/// Computes the analytic motion sample instant for one off-thread stall frame.
///
/// Snaps `started + lead` down to the display refresh grid `anchor + n * period` so wake-up
/// jitter inside a refresh does not produce uneven motion steps, while a wake-up that is a whole
/// refresh (or more) late still skips ahead to the current refresh slot. Clamps against
/// `prev_sample` so sample times within an epoch never move backward.
#[inline]
pub(crate) fn stall_sample_time(
    anchor: Instant,
    period: Duration,
    started: Instant,
    lead: Duration,
    prev_sample: Option<Instant>,
) -> Instant {
    let raw = started.checked_add(lead).unwrap_or(started);
    let snapped = floor_to_refresh_grid(anchor, period, raw);
    match prev_sample {
        Some(prev) => snapped.max(prev),
        None => snapped,
    }
}

/// Returns the next wake-up instant `first_due + k * period` (`k >= 1`) strictly after `now`,
/// preserving the refresh phase across overrun turns and `TIMEOUT_RETRY` backoffs.
#[inline]
pub(crate) fn advance_due(first_due: Instant, period: Duration, now: Instant) -> Instant {
    if period.is_zero() {
        return now;
    }
    let next = first_due.checked_add(period).unwrap_or(now);
    if next > now {
        return next;
    }
    let floored = floor_to_refresh_grid(first_due, period, now);
    floored.checked_add(period).unwrap_or(now)
}

/// Eligibility inputs required before arming an off-thread spatial-node redraw lease.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    not(any(
        test,
        all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]
pub(crate) struct StallGate {
    pub enabled: bool,
    pub shown: bool,
    pub uncovered: bool,
    pub minimized: bool,
    pub finished: bool,
    pub hidden_frame: bool,
    pub live_resize: bool,
    pub transactional: bool,
    pub surface_ok: bool,
    pub cpu_draws: bool,
    pub gpu_lost: bool,
    pub has_compositor: bool,
    pub has_offscreen_pass: bool,
    pub has_corners: bool,
    pub has_native_overlays: bool,
    pub virtual_clock: bool,
    pub window_moving: bool,
    pub needs_commit: bool,
    pub has_pending_captures: bool,
    pub has_pending_after_presented: bool,
    pub has_surfaces: bool,
    pub async_pipelines_pending: bool,
}

#[cfg_attr(
    not(any(
        test,
        all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]
impl StallGate {
    #[inline]
    pub(crate) const fn eligible(self) -> bool {
        self.enabled
            && self.shown
            && self.uncovered
            && !self.minimized
            && !self.finished
            && !self.hidden_frame
            && !self.live_resize
            && !self.transactional
            && self.surface_ok
            && !self.cpu_draws
            && !self.gpu_lost
            && !self.has_compositor
            && !self.has_offscreen_pass
            && !self.has_corners
            && !self.has_native_overlays
            && !self.virtual_clock
            && !self.window_moving
            && !self.needs_commit
            && !self.has_pending_captures
            && !self.has_pending_after_presented
            && !self.has_surfaces
            && !self.async_pipelines_pending
    }
}

/// One frame presented by the helper thread, drained on the main thread into `FrameReports`,
/// `FramePresentReports`, and [`hit::StallHitHistory`].
#[derive(Clone, Debug)]
pub(crate) struct StallFrameRecord {
    /// Swizzled `CAMetalLayer` sequence number when the layer present hook is installed.
    pub drawable_seq: Option<u64>,
    pub started: Instant,
    pub encoded: Instant,
    pub present_returned: Instant,
    /// Analytic sample instant used to flatten the spatial snapshot for this frame.
    pub sample_at: Instant,
    /// Optional lock-free `MTLDrawable.presentedTime` slot populated when Metal scans out or skips.
    pub presented_slot: Option<Arc<PresentedTimeSlot>>,
}

/// Outcome returned by [`StallLeaseCore::revoke`].
#[derive(Debug, Default)]
pub(crate) struct RevokeOutcome {
    #[cfg_attr(not(test), allow(dead_code))]
    pub was_armed: bool,
    pub drew_any: bool,
    pub records: Vec<StallFrameRecord>,
}

/// Next action reported by a worker iteration to [`StallLeaseCore::finish_turn`].
#[derive(Clone, Debug)]
pub(crate) enum TurnOutcome {
    /// Continue pacing; wake again at `next_due`.
    Continue {
        next_due: Instant,
        wrote_gpu: bool,
        record: Option<StallFrameRecord>,
    },
    /// Stop replaying this epoch (settled, horizon reached, occluded, outdated, or cancelled).
    Disarm {
        wrote_gpu: bool,
        record: Option<StallFrameRecord>,
    },
}

/// Work claimed by the helper thread from [`StallLeaseCore::wait_next`].
pub(crate) enum WorkerWake<T> {
    Run {
        epoch: u64,
        due: Instant,
        payload: Arc<T>,
    },
    Shutdown,
}

struct LeaseState<T> {
    armed: Option<(Arc<T>, Instant)>,
    in_flight: bool,
    drew_any: bool,
    records: Vec<StallFrameRecord>,
    shutdown: bool,
}

/// Platform-neutral, deadlock-free synchronization core for the single-worker stall lease.
///
/// # Locking invariant
///
/// Neither thread performs GPU, Metal, or AppKit calls while holding `state`. Retired `Arc<T>`
/// payloads are always dropped **outside** the mutex. The worker never waits on the main thread;
/// `revoke` only waits for at most one already-started `in_flight` worker turn to finish.
#[cfg_attr(
    not(any(
        test,
        all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]
pub(crate) struct StallLeaseCore<T> {
    epoch: AtomicU64,
    has_records: AtomicBool,
    state: Mutex<LeaseState<T>>,
    wake_cv: Condvar,
    done_cv: Condvar,
}

#[cfg_attr(
    not(any(
        test,
        all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]
impl<T> StallLeaseCore<T> {
    pub(crate) fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            has_records: AtomicBool::new(false),
            state: Mutex::new(LeaseState {
                armed: None,
                in_flight: false,
                drew_any: false,
                records: Vec::new(),
                shutdown: false,
            }),
            wake_cv: Condvar::new(),
            done_cv: Condvar::new(),
        }
    }

    /// Current lease epoch (checked lock-free by the worker to abort promptly on revoke).
    #[inline]
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Lock-free hint whether buffered [`StallFrameRecord`]s are waiting to be drained.
    #[inline]
    pub(crate) fn has_pending_records(&self) -> bool {
        self.has_records.load(Ordering::Acquire)
    }

    /// Arms `payload` to fire at `first_due`, replacing any prior armed payload.
    ///
    /// Waits for any in-flight turn from a previous epoch first so two epochs never overlap.
    pub(crate) fn arm(&self, payload: T, first_due: Instant) -> u64 {
        let payload = Arc::new(payload);
        let (epoch, retired) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
            let retired = st.armed.take();
            while st.in_flight {
                st = self.done_cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if !st.shutdown {
                st.armed = Some((payload, first_due));
                st.drew_any = false;
            }
            self.wake_cv.notify_one();
            (epoch, retired)
        };
        drop(retired);
        epoch
    }

    /// Revokes any armed payload, waits for an in-flight worker turn (if any) to complete, and
    /// returns whether the worker wrote GPU state along with any buffered frame records.
    pub(crate) fn revoke(&self) -> RevokeOutcome {
        let (outcome, retired) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            self.epoch.fetch_add(1, Ordering::AcqRel);
            let retired = st.armed.take();
            let was_armed = retired.is_some() || st.in_flight || st.drew_any;
            self.wake_cv.notify_one();
            while st.in_flight {
                st = self.done_cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            let drew_any = std::mem::replace(&mut st.drew_any, false);
            let records = std::mem::take(&mut st.records);
            self.has_records.store(false, Ordering::Release);
            (
                RevokeOutcome {
                    was_armed,
                    drew_any,
                    records,
                },
                retired,
            )
        };
        drop(retired);
        outcome
    }

    /// Drains buffered frame records without revoking the active lease.
    pub(crate) fn drain_records(&self, out: &mut Vec<StallFrameRecord>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.records.is_empty() {
            out.append(&mut st.records);
        }
        self.has_records.store(false, Ordering::Release);
    }

    /// Marks the core shut down, revokes any armed payload, and wakes the worker to exit.
    pub(crate) fn begin_shutdown(&self) -> RevokeOutcome {
        let (outcome, retired) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.shutdown = true;
            self.epoch.fetch_add(1, Ordering::AcqRel);
            let retired = st.armed.take();
            let was_armed = retired.is_some() || st.in_flight || st.drew_any;
            self.wake_cv.notify_all();
            while st.in_flight {
                st = self.done_cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            let drew_any = std::mem::replace(&mut st.drew_any, false);
            let records = std::mem::take(&mut st.records);
            self.has_records.store(false, Ordering::Release);
            (
                RevokeOutcome {
                    was_armed,
                    drew_any,
                    records,
                },
                retired,
            )
        };
        drop(retired);
        outcome
    }

    /// Blocks the worker until an armed payload reaches its `due` instant or shutdown is requested.
    pub(crate) fn wait_next(&self) -> WorkerWake<T> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if st.shutdown {
                return WorkerWake::Shutdown;
            }
            let Some((_, due)) = &st.armed else {
                st = self.wake_cv.wait(st).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let due = *due;
            let now = crate::time::now();
            if now < due {
                let wait = due.saturating_duration_since(now);
                let (next_st, _) = self
                    .wake_cv
                    .wait_timeout(st, wait)
                    .unwrap_or_else(|e| e.into_inner());
                st = next_st;
                continue;
            }
            let Some((payload, due)) = st.armed.as_ref().map(|(p, d)| (Arc::clone(p), *d)) else {
                continue;
            };
            let epoch = self.epoch.load(Ordering::Acquire);
            st.in_flight = true;
            return WorkerWake::Run {
                epoch,
                due,
                payload,
            };
        }
    }

    /// Completes one `in_flight` worker turn and wakes any waiting `revoke` / `arm` / `shutdown`.
    pub(crate) fn finish_turn(&self, epoch: u64, outcome: TurnOutcome) {
        let retired = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.in_flight = false;
            let (wrote_gpu, record, next_due) = match outcome {
                TurnOutcome::Continue {
                    next_due,
                    wrote_gpu,
                    record,
                } => (wrote_gpu, record, Some(next_due)),
                TurnOutcome::Disarm { wrote_gpu, record } => (wrote_gpu, record, None),
            };
            if wrote_gpu {
                st.drew_any = true;
            }
            if let Some(rec) = record
                && st.records.len() < MAX_STALL_RECORDS
            {
                st.records.push(rec);
                self.has_records.store(true, Ordering::Release);
            }
            let full = st.records.len() >= MAX_STALL_RECORDS;
            let mut retired = None;
            if self.epoch.load(Ordering::Acquire) == epoch {
                match next_due.filter(|_| !full && !st.shutdown) {
                    Some(due) => {
                        if let Some((_, slot_due)) = st.armed.as_mut() {
                            *slot_due = due;
                        }
                    }
                    None => {
                        retired = st.armed.take();
                    }
                }
            }
            self.done_cv.notify_all();
            retired
        };
        drop(retired);
    }
}

/// Zero-cost placeholder on non-macOS / non-Metal / `test-gpu-noop` builds.
#[cfg(not(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))))]
#[derive(Default)]
pub(crate) struct StallPresent;

#[cfg(not(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))))]
impl super::Host {
    #[inline(always)]
    #[allow(dead_code)]
    pub(crate) fn stall_present_active(&self) -> bool { false }

    #[inline(always)]
    #[allow(dead_code)]
    pub(crate) fn revoke_stall_present_for_draw(&mut self) -> Option<StallHandoff> { None }

    #[inline(always)]
    pub(crate) fn revoke_stall_present(&mut self) {}

    #[inline(always)]
    pub(crate) fn shutdown_stall_present(&mut self) {}

    #[inline(always)]
    #[allow(dead_code)]
    pub(crate) fn drain_stall_present_records(&mut self) {}

    #[inline(always)]
    pub(crate) fn enter_stall_hit_pose(
        &mut self,
    ) -> Option<crate::runtime::paint::spatial::pose::SavedSpatialPose> {
        None
    }

    #[inline(always)]
    #[allow(dead_code)]
    pub(crate) fn maybe_arm_stall_present(
        &mut self,
        _submitted: Instant,
        _corners: f32,
        _transactional: bool,
        _live_resize: bool,
        _hidden_frame: bool,
    ) {
    }
}

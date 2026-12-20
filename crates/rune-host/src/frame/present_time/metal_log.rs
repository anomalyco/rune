#[cfg(all(target_os = "macos", any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks")))]
use super::Presented;
use super::{instant_at, metal_presented_instant};
use crate::frame::stage::CompletedPresentTime;
use crate::time::Instant;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::platform::present_drain::{PACING_RING_CAP, PacingRing};

/// Maximum inter-present gap counted as an active frame cadence interval rather than an idle rest.
const MAX_CADENCE_GAP_SECS: f64 = 0.5;
const MAX_CADENCE_GAP: Duration = Duration::from_millis(500);
/// Consecutive presents closer than 2 ms indicate display bunching.
const BUNCHED_THRESHOLD_SECS: f64 = 0.002;
/// Fixed ring capacity for in-flight `(drawable_seq, frame_seq, target)` observation entries.
const OBS_SUBMITTED_CAP: usize = 16;
/// Sentinel stored in `Log::last_burst_target_ns` when no prior FIFO tick target is active.
const NO_BURST_TARGET: i64 = i64::MIN;

/// Hooked Metal layers whose [`Log`] currently requires `addPresentedHandler:`.
/// Read lock-free on `nextDrawable`'s fast path; updated only under [`HANDLER_GATE`].
static ACTIVE_HANDLERS: AtomicUsize = AtomicUsize::new(0);

/// Leaf lock serializing `needs_handler` and `hooked_count` transitions against
/// [`ACTIVE_HANDLERS`]. Never locks `Log::pacing`, `Log::callback_presented`, or `LAYERS`.
static HANDLER_GATE: Mutex<()> = Mutex::new(());

/// Current count of hooked Metal layers requiring an `addPresentedHandler:` callback.
#[inline]
#[doc(hidden)] pub fn active_handlers() -> usize {
    ACTIVE_HANDLERS.load(Ordering::Acquire)
}

/// Monotonic scanout cadence counters tracked per Metal layer with zero heap allocations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ScanoutSnapshot {
    pub presented: u64,
    pub metal_skipped_drawables: u64,
    pub bunched_under_2ms: u64,
    pub missed_over_1p5x: u64,
}

impl ScanoutSnapshot {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn saturating_add(self, other: Self) -> Self {
        Self {
            presented: self.presented.saturating_add(other.presented),
            metal_skipped_drawables: self
                .metal_skipped_drawables
                .saturating_add(other.metal_skipped_drawables),
            bunched_under_2ms: self
                .bunched_under_2ms
                .saturating_add(other.bunched_under_2ms),
            missed_over_1p5x: self.missed_over_1p5x.saturating_add(other.missed_over_1p5x),
        }
    }
}

struct ScanoutTracker {
    counts: ScanoutSnapshot,
    last_presented_secs: Option<f64>,
    expected_period_secs: f64,
}

impl Default for ScanoutTracker {
    fn default() -> Self {
        Self {
            counts: ScanoutSnapshot::default(),
            last_presented_secs: None,
            expected_period_secs: 1.0 / 60.0,
        }
    }
}

impl ScanoutTracker {
    fn record(&mut self, at: f64) {
        if at.is_finite() && at > 0.0 {
            self.counts.presented = self.counts.presented.saturating_add(1);
            if let Some(prev) = self.last_presented_secs {
                let dt = at - prev;
                if dt >= 0.0 {
                    if dt < BUNCHED_THRESHOLD_SECS {
                        self.counts.bunched_under_2ms =
                            self.counts.bunched_under_2ms.saturating_add(1);
                    } else if self.expected_period_secs > 0.0
                        && dt > self.expected_period_secs * 1.5
                        && dt <= MAX_CADENCE_GAP_SECS
                    {
                        self.counts.missed_over_1p5x =
                            self.counts.missed_over_1p5x.saturating_add(1);
                    }
                }
            }
            self.last_presented_secs = Some(at);
        } else {
            self.counts.metal_skipped_drawables =
                self.counts.metal_skipped_drawables.saturating_add(1);
            self.last_presented_secs = None;
        }
    }
}

/// Fixed-capacity observation completion ring and submitted-frame correlation table (zero heap allocs).
struct ObsPresentState {
    completed: [(u64, Option<Instant>); PACING_RING_CAP],
    completed_head: usize,
    completed_len: usize,
    submitted: [(u64, u64, Option<Instant>); OBS_SUBMITTED_CAP],
    submitted_head: usize,
    submitted_len: usize,
    prev_shown: Option<Instant>,
}

impl Default for ObsPresentState {
    fn default() -> Self {
        Self {
            completed: [(0, None); PACING_RING_CAP],
            completed_head: 0,
            completed_len: 0,
            submitted: [(0, 0, None); OBS_SUBMITTED_CAP],
            submitted_head: 0,
            submitted_len: 0,
            prev_shown: None,
        }
    }
}

impl ObsPresentState {
    fn clear(&mut self) {
        self.completed_head = 0;
        self.completed_len = 0;
        self.submitted_head = 0;
        self.submitted_len = 0;
        self.prev_shown = None;
    }

    fn push_completed(&mut self, drawable_seq: u64, shown: Option<Instant>) {
        if self.completed_len == PACING_RING_CAP {
            self.completed_head = (self.completed_head + 1) % PACING_RING_CAP;
            self.completed_len -= 1;
        }
        let idx = (self.completed_head + self.completed_len) % PACING_RING_CAP;
        self.completed[idx] = (drawable_seq, shown);
        self.completed_len += 1;
    }

    fn push_submitted(&mut self, drawable_seq: u64, frame_seq: u64, target: Option<Instant>) {
        if self.submitted_len == OBS_SUBMITTED_CAP {
            self.submitted_head = (self.submitted_head + 1) % OBS_SUBMITTED_CAP;
            self.submitted_len -= 1;
        }
        let idx = (self.submitted_head + self.submitted_len) % OBS_SUBMITTED_CAP;
        self.submitted[idx] = (drawable_seq, frame_seq, target);
        self.submitted_len += 1;
    }

    fn take_submitted(&mut self, drawable_seq: u64) -> Option<(u64, Option<Instant>)> {
        while self.submitted_len > 0 {
            let (d_seq, frame_seq, target) = self.submitted[self.submitted_head];
            if d_seq > drawable_seq {
                return None;
            }
            self.submitted_head = (self.submitted_head + 1) % OBS_SUBMITTED_CAP;
            self.submitted_len -= 1;
            if d_seq == drawable_seq {
                return Some((frame_seq, target));
            }
        }
        None
    }

    fn newest_submitted_drawable(&self) -> Option<u64> {
        if self.submitted_len == 0 {
            return None;
        }
        let last = (self.submitted_head + self.submitted_len - 1) % OBS_SUBMITTED_CAP;
        Some(self.submitted[last].0)
    }

    fn drain_ready_completed(
        &mut self,
        out: &mut [(u64, Option<Instant>); PACING_RING_CAP],
    ) -> usize {
        let Some(max_submitted) = self.newest_submitted_drawable() else {
            return 0;
        };
        let mut count = 0usize;
        while self.completed_len > 0 && count < PACING_RING_CAP {
            let entry = self.completed[self.completed_head];
            if entry.0 > max_submitted {
                break;
            }
            out[count] = entry;
            self.completed_head = (self.completed_head + 1) % PACING_RING_CAP;
            self.completed_len -= 1;
            count += 1;
        }
        count
    }
}

#[derive(Default)]
struct PacingAndScanout {
    ring: PacingRing,
    scanout: ScanoutTracker,
    obs: ObsPresentState,
}

#[inline]
fn signed_us_diff(shown: Instant, target: Instant) -> i32 {
    if shown >= target {
        shown
            .duration_since(target)
            .as_micros()
            .min(i32::MAX as u128) as i32
    } else {
        -(target
            .duration_since(shown)
            .as_micros()
            .min(i32::MAX as u128) as i32)
    }
}

/// Bounded completion buffer and wake flag for `App::on_frame_presented` and
/// `Tx::after_presented`, synchronized under one mutex so turning the watch off once drained
/// never races a Metal presented handler.
#[derive(Default)]
#[doc(hidden)] pub struct CallbackBuffer {
    entries: VecDeque<(u64, f64)>,
    watch: bool,
}

/// Drawables acquired and presented on a hooked layer.
#[doc(hidden)] pub struct Log {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    next: AtomicU64,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    acquired: AtomicU64,
    /// `(seq, presentedTime)`: host seconds, 0 for a skipped drawable. Kept only while tracing.
    presented: Mutex<Vec<(u64, f64)>>,
    traced: bool,
    /// `(seq, presentedTime)` for `App::on_frame_presented` and `Tx::after_presented`,
    /// independent of tracing and shadow.
    callback_presented: Mutex<CallbackBuffer>,
    /// True when `App::on_frame_presented` is permanently registered on this log.
    callbacks_permanent: bool,
    /// True while completions should be buffered into `callback_presented` (either
    /// permanently for `App::on_frame_presented`, or temporarily for `Tx::after_presented`).
    callbacks: AtomicBool,
    /// True strictly while a gated `FrameObservation` consumer is active for this window.
    obs_active: AtomicBool,
    /// The newest drawable that reached the screen with a positive `presentedTime`.
    on_screen: AtomicU64,
    /// The newest drawable whose Metal presented handler ran (including `presentedTime == 0.0`).
    landed: AtomicU64,
    /// The newest drawable Metal reported skipped (`presentedTime == 0.0`).
    skipped: AtomicU64,
    /// Wake the main run loop when a drawable's presented handler runs (`Shadow`).
    watch: AtomicBool,
    /// Wake the main run loop when a drawable is reported skipped during launch
    /// (`LaunchDisplay`).
    watch_skip: AtomicBool,
    /// True while consecutive display-synced FIFO acquires stay inside `PresentDrain`'s
    /// `7/4 * hw_period` natural-gap window.
    sustained_burst: AtomicBool,
    /// Cached result of [`Self::compute_needs_handler`]; starts `true` until `on_screen > 0`.
    needs_handler: AtomicBool,
    /// Number of live `LayerHook` instances attached to this log (guarded by [`HANDLER_GATE`]).
    hooked_count: AtomicUsize,
    /// Reference instant for encoding `last_burst_target_ns` as signed nanoseconds.
    burst_epoch: Instant,
    /// Last FIFO display-link target relative to `burst_epoch`, or [`NO_BURST_TARGET`].
    last_burst_target_ns: AtomicI64,
    /// Recent `(seq, presentedTime)` completions for display-link queue draining, scanout
    /// cadence counters, and gated `CompletedPresentTime` delivery.
    pacing: Mutex<PacingAndScanout>,
}

impl Default for Log {
    fn default() -> Self {
        Self::new(true, false)
    }
}

impl Log {
    /// A log recording for `--trace` (`traced`), `App::on_frame_presented` (`callbacks`),
    /// `Tx::after_presented` (toggled via [`set_after_presented_active`]), launch display
    /// tracking (`on_screen` / `skipped` / `frame.first.on_display`), and/or transparent
    /// shadow resampling (`landed` / `watch`).
    #[doc(hidden)] pub fn new(traced: bool, callbacks: bool) -> Self {
        Log {
            next: AtomicU64::new(0),
            acquired: AtomicU64::new(0),
            presented: Mutex::new(Vec::new()),
            traced,
            callback_presented: Mutex::new(CallbackBuffer::default()),
            callbacks_permanent: callbacks,
            callbacks: AtomicBool::new(callbacks),
            obs_active: AtomicBool::new(false),
            on_screen: AtomicU64::new(0),
            landed: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            watch: AtomicBool::new(false),
            watch_skip: AtomicBool::new(false),
            sustained_burst: AtomicBool::new(false),
            needs_handler: AtomicBool::new(true),
            hooked_count: AtomicUsize::new(0),
            burst_epoch: crate::time::now(),
            last_burst_target_ns: AtomicI64::new(NO_BURST_TARGET),
            pacing: Mutex::new(PacingAndScanout::default()),
        }
    }

    /// A log that tracks displayed/skipped drawables and `frame.first.on_display` without
    /// tracing or a permanent `App::on_frame_presented` hook.
    #[doc(hidden)] pub fn untraced() -> Self {
        Self::new(false, false)
    }

    /// Whether this log currently requires `addPresentedHandler:` on newly acquired drawables.
    #[inline]
    #[doc(hidden)] pub fn needs_handler(&self) -> bool {
        self.needs_handler.load(Ordering::Acquire)
    }

    /// Whether temporary `Tx::after_presented` / retained-present callback buffering is active
    /// (always `false` when `App::on_frame_presented` permanently owns this log).
    #[inline]
    #[doc(hidden)] pub fn has_temporary_callbacks(&self) -> bool {
        !self.callbacks_permanent && self.callbacks.load(Ordering::Relaxed)
    }

    /// Registers a newly attached `LayerHook` with the process-wide active-handler count.
    #[doc(hidden)] pub fn attach_hook(&self) {
        let _gate = crate::sync::lock_unpoisoned(&HANDLER_GATE);
        self.hooked_count.fetch_add(1, Ordering::Relaxed);
        if self.needs_handler.load(Ordering::Relaxed) {
            ACTIVE_HANDLERS.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Unregisters a dropped `LayerHook` from the process-wide active-handler count.
    #[doc(hidden)] pub fn detach_hook(&self) {
        let _gate = crate::sync::lock_unpoisoned(&HANDLER_GATE);
        let prev = self.hooked_count.fetch_sub(1, Ordering::Relaxed);
        debug_assert!(prev > 0);
        if self.needs_handler.load(Ordering::Relaxed) {
            let prev_active = ACTIVE_HANDLERS.fetch_sub(1, Ordering::AcqRel);
            debug_assert!(prev_active > 0);
        }
    }

    #[inline]
    fn compute_needs_handler(&self) -> bool {
        self.traced
            || self.callbacks_permanent
            || self.on_screen.load(Ordering::Acquire) == 0
            || self.callbacks.load(Ordering::Acquire)
            || self.obs_active.load(Ordering::Acquire)
            || self.watch.load(Ordering::Acquire)
            || self.watch_skip.load(Ordering::Acquire)
            || self.sustained_burst.load(Ordering::Acquire)
    }

    fn recompute_needs_handler(&self) {
        if self.traced || self.callbacks_permanent {
            return;
        }
        let _gate = crate::sync::lock_unpoisoned(&HANDLER_GATE);
        let want = self.compute_needs_handler();
        if want == self.needs_handler.load(Ordering::Relaxed) {
            return;
        }
        let hooked = self.hooked_count.load(Ordering::Relaxed);
        if want {
            if hooked > 0 {
                ACTIVE_HANDLERS.fetch_add(hooked, Ordering::AcqRel);
            }
            self.needs_handler.store(true, Ordering::Release);
        } else {
            self.needs_handler.store(false, Ordering::Release);
            if hooked > 0 {
                let prev = ACTIVE_HANDLERS.fetch_sub(hooked, Ordering::AcqRel);
                debug_assert!(prev >= hooked);
            }
        }
    }

    #[inline]
    fn set_flag(&self, flag: &AtomicBool, on: bool) {
        if flag.load(Ordering::Relaxed) != on && flag.swap(on, Ordering::AcqRel) != on {
            self.recompute_needs_handler();
        }
    }

    /// Updates the sustained-burst gate before a macOS drawable acquire using `PresentDrain`'s
    /// `7/4 * hw_period` natural-gap threshold. Reacquires carrying the same display-link `target`
    /// preserve the current burst state; non-tick, hidden, live-resize, transactional, or non-FIFO
    /// acquires pass `None` to clear it immediately.
    #[doc(hidden)] pub fn note_fifo_acquire(&self, target: Option<Instant>, hw_period: Option<Duration>) {
        let Some((target, hw_period)) = target.zip(hw_period).filter(|(_, p)| !p.is_zero()) else {
            if self.last_burst_target_ns.load(Ordering::Relaxed) != NO_BURST_TARGET {
                self.last_burst_target_ns.store(NO_BURST_TARGET, Ordering::Relaxed);
            }
            self.set_flag(&self.sustained_burst, false);
            return;
        };
        let target_ns = if target >= self.burst_epoch {
            target.duration_since(self.burst_epoch).as_nanos().min(i64::MAX as u128) as i64
        } else {
            -(self.burst_epoch.duration_since(target).as_nanos().min(i64::MAX as u128) as i64)
        };
        let prev_ns = self.last_burst_target_ns.load(Ordering::Relaxed);
        if prev_ns == target_ns {
            return;
        }
        self.last_burst_target_ns.store(target_ns, Ordering::Relaxed);
        let threshold_ns = hw_period.as_nanos().saturating_mul(7) / 4;
        let is_burst = prev_ns != NO_BURST_TARGET
            && target_ns > prev_ns
            && u128::from(target_ns.abs_diff(prev_ns)) < threshold_ns;
        self.set_flag(&self.sustained_burst, is_burst);
    }

    /// Allocates the next drawable sequence without updating the one-shot `acquired` slot
    /// (used when attaching `addPresentedHandler:` directly to an already-acquired drawable).
    #[doc(hidden)] pub fn claim_drawable_seq(&self) -> u64 {
        self.next.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Allocates and stores the next acquired drawable sequence number.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn claim_drawable(&self) -> u64 {
        let seq = self.claim_drawable_seq();
        self.acquired.store(seq, Ordering::Release);
        seq
    }

    /// Records one completed drawable `(seq, presentedTime)` using `clock` for host-time
    /// conversion, returning whether the main run loop should be woken (`wake_main`).
    #[doc(hidden)] pub fn record_presented_with(
        &self,
        seq: u64,
        at: f64,
        clock: impl FnOnce() -> (Instant, f64),
    ) -> bool {
        let mut clock = Some(clock);
        let mut clock_sample: Option<(Instant, f64)> = None;
        let mut sample_clock = || -> (Instant, f64) {
            *clock_sample.get_or_insert_with(|| {
                let f = clock.take().expect("clock invoked at most once");
                f()
            })
        };
        let obs_on = self.obs_active.load(Ordering::Acquire);
        let obs_instant = if obs_on {
            if at.is_finite() && at > 0.0 {
                let (now, media_now) = sample_clock();
                metal_presented_instant(now, media_now, at)
            } else {
                None
            }
        } else {
            None
        };
        if self.traced {
            crate::sync::lock_unpoisoned(&self.presented).push((seq, at));
            super::notify_present_waiters();
        }
        {
            let mut pacing = crate::sync::lock_unpoisoned(&self.pacing);
            pacing.ring.push(seq, at);
            pacing.scanout.record(at);
            if obs_on {
                pacing.obs.push_completed(seq, obs_instant);
            }
        }
        let mut wake = false;
        if self.callbacks.load(Ordering::Acquire) {
            let mut buf = crate::sync::lock_unpoisoned(&self.callback_presented);
            if self.callbacks_permanent || self.callbacks.load(Ordering::Acquire) {
                if buf.entries.len() >= crate::frame::presented::MAX_PENDING {
                    buf.entries.pop_front();
                }
                buf.entries.push_back((seq, at));
                wake |= buf.watch;
            }
        }
        self.landed.fetch_max(seq, Ordering::AcqRel);
        wake |= self.watch.load(Ordering::Acquire);
        if at.is_finite() && at > 0.0 {
            crate::marks::on_display(|| {
                let (now, media_now) = sample_clock();
                instant_at(now, media_now, at)
            });
            if self.on_screen.fetch_max(seq, Ordering::AcqRel) == 0 && seq > 0 {
                self.recompute_needs_handler();
            }
        } else {
            self.skipped.fetch_max(seq, Ordering::AcqRel);
            wake |= self.watch_skip.load(Ordering::Acquire);
        }
        wake
    }

    /// Snapshot of cumulative monotonic scanout cadence counters (`presented`,
    /// `metal_skipped_drawables`, `bunched_under_2ms`, `missed_over_1p5x`).
    #[doc(hidden)] pub fn scanout_snapshot(&self) -> ScanoutSnapshot {
        crate::sync::lock_unpoisoned(&self.pacing).scanout.counts
    }

    /// Updates the expected display period used to classify `missed_over_1p5x` scanout gaps.
    #[doc(hidden)] pub fn set_expected_period(&self, period: Duration) {
        let secs = period.as_secs_f64();
        if secs.is_finite() && secs > 0.0 {
            crate::sync::lock_unpoisoned(&self.pacing)
                .scanout
                .expected_period_secs = secs;
        }
    }

    /// Enables or disables gated `FrameObservation::PresentedTime` buffering on this log.
    /// Costs one relaxed atomic load when the state is unchanged.
    #[doc(hidden)] pub fn set_obs_active(&self, active: bool) {
        if self.obs_active.load(Ordering::Relaxed) == active {
            return;
        }
        let changed = {
            let mut pacing = crate::sync::lock_unpoisoned(&self.pacing);
            let was = self.obs_active.swap(active, Ordering::AcqRel);
            if !active {
                pacing.obs.clear();
            }
            was != active
        };
        if changed {
            self.recompute_needs_handler();
        }
    }

    /// Records a submitted `(drawable_seq, frame_seq, target)` mapping for gated
    /// `FrameObservation::PresentedTime` correlation. Zero-cost when observation is inactive.
    #[doc(hidden)] pub fn record_obs_submitted(
        &self,
        drawable_seq: u64,
        frame_seq: u64,
        target: Option<Instant>,
    ) {
        if !self.obs_active.load(Ordering::Acquire) {
            return;
        }
        crate::sync::lock_unpoisoned(&self.pacing)
            .obs
            .push_submitted(drawable_seq, frame_seq, target);
    }

    /// Drains completed drawables correlated to submitted frames and delivers
    /// [`CompletedPresentTime`] samples with zero heap allocations.
    #[doc(hidden)] pub fn drain_obs_presented(&self, mut deliver: impl FnMut(CompletedPresentTime)) {
        if !self.obs_active.load(Ordering::Acquire) {
            return;
        }
        let mut raw = [(0u64, None::<Instant>); PACING_RING_CAP];
        let mut ready = [CompletedPresentTime::default(); PACING_RING_CAP];
        let mut ready_len = 0usize;
        {
            let mut pacing = crate::sync::lock_unpoisoned(&self.pacing);
            let count = pacing.obs.drain_ready_completed(&mut raw);
            for &(drawable_seq, shown_opt) in &raw[..count] {
                let matched = pacing.obs.take_submitted(drawable_seq);
                match shown_opt {
                    Some(shown) => {
                        let present_dt_us = pacing
                            .obs
                            .prev_shown
                            .and_then(|prev| shown.checked_duration_since(prev))
                            .filter(|&dt| dt <= MAX_CADENCE_GAP)
                            .map(|dt| dt.as_micros().min(u128::from(u32::MAX)) as u32);
                        pacing.obs.prev_shown = Some(shown);
                        if let Some((frame_seq, target)) = matched {
                            ready[ready_len] = CompletedPresentTime {
                                seq: frame_seq,
                                present_dt_us,
                                target_lag_us: target.map(|t| signed_us_diff(shown, t)),
                            };
                            ready_len += 1;
                        }
                    }
                    None => {
                        pacing.obs.prev_shown = None;
                    }
                }
            }
        }
        for sample in &ready[..ready_len] {
            deliver(*sample);
        }
    }

    /// Drains traced completions into `out` using `clock`.
    #[cfg(all(target_os = "macos", any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks")))]
    #[doc(hidden)] pub fn take_with(
        &self,
        out: &mut Vec<Presented>,
        clock: impl FnOnce() -> (Instant, f64),
    ) {
        let mut presented = crate::sync::lock_unpoisoned(&self.presented);
        if presented.is_empty() {
            return;
        }
        let (now, media_now) = clock();
        out.extend(
            presented
                .drain(..)
                .map(|(seq, at)| (seq, metal_presented_instant(now, media_now, at))),
        );
    }

    /// Drains callback completions into `out` and updates `watch`.
    #[doc(hidden)] pub fn poll_and_watch_with(
        &self,
        out: &mut Vec<(u64, Option<Instant>)>,
        watch: bool,
        clock: impl FnOnce() -> (Instant, f64),
    ) {
        let mut buf = crate::sync::lock_unpoisoned(&self.callback_presented);
        buf.watch = watch;
        if buf.entries.is_empty() {
            return;
        }
        let (now, media_now) = clock();
        out.extend(
            buf.entries
                .drain(..)
                .map(|(seq, at)| (seq, metal_presented_instant(now, media_now, at))),
        );
    }

    /// Drains callback completions with `drawable_seq <= max_drawable_seq` into `out`, leaving
    /// newer (not-yet-registered) completions buffered for a later drain pass, and updates `watch`.
    #[doc(hidden)] pub fn poll_and_watch_up_to_with(
        &self,
        out: &mut Vec<(u64, Option<Instant>)>,
        watch: bool,
        max_drawable_seq: u64,
        clock: impl FnOnce() -> (Instant, f64),
    ) {
        let mut buf = crate::sync::lock_unpoisoned(&self.callback_presented);
        buf.watch = watch;
        if !buf.entries.iter().any(|&(seq, _)| seq <= max_drawable_seq) {
            return;
        }
        let (now, media_now) = clock();
        let mut i = 0;
        while i < buf.entries.len() {
            if buf.entries[i].0 <= max_drawable_seq {
                if let Some((seq, at)) = buf.entries.remove(i) {
                    out.push((seq, metal_presented_instant(now, media_now, at)));
                }
            } else {
                i += 1;
            }
        }
    }

    /// Drains recent `(drawable_seq, presented_at)` completions for display-link queue
    /// draining without heap allocation or run-loop wakes.
    #[doc(hidden)] pub fn poll_pacing_with(
        &self,
        mut on_entry: impl FnMut(u64, Option<Instant>),
        clock: impl FnOnce() -> (Instant, f64),
    ) {
        let mut raw = [(0u64, 0.0f64); PACING_RING_CAP];
        let count = crate::sync::lock_unpoisoned(&self.pacing)
            .ring
            .drain_into(&mut raw);
        if count == 0 {
            return;
        }
        let (now, media_now) = clock();
        for &(seq, at) in &raw[..count] {
            on_entry(seq, metal_presented_instant(now, media_now, at));
        }
    }

    /// Discards unconsumed display-link pacing completions (e.g. after surface replacement).
    #[doc(hidden)] pub fn clear_pacing(&self) {
        {
            let mut pacing = crate::sync::lock_unpoisoned(&self.pacing);
            pacing.ring.clear();
            pacing.obs.clear();
            pacing.scanout.last_presented_secs = None;
        }
        self.note_fifo_acquire(None, None);
    }

    /// Updates the callback watch flag directly.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn set_callback_watch(&self, watch: bool) {
        crate::sync::lock_unpoisoned(&self.callback_presented).watch = watch;
    }

    /// Enables or disables temporary callback buffering for one-shot `Tx::after_presented`
    /// waits when no permanent `App::on_frame_presented` hook is registered.
    ///
    /// Disabling always turns `callbacks` and `watch` off so unrelated future drawables cannot
    /// keep waking the main loop while no consumer is waiting, while leaving any already-buffered
    /// unread `seq > max_seq` entries (retained by [`Self::poll_and_watch_up_to_with`]) intact for
    /// a subsequent drain. Call [`Self::clear_callbacks`] to discard buffered entries explicitly
    /// on teardown or surface replacement.
    #[doc(hidden)] pub fn set_after_presented_active(&self, active: bool) {
        if self.callbacks_permanent {
            return;
        }
        let changed = {
            let mut buf = crate::sync::lock_unpoisoned(&self.callback_presented);
            if active {
                buf.watch = true;
                !self.callbacks.swap(true, Ordering::AcqRel)
            } else {
                let was = self.callbacks.swap(false, Ordering::AcqRel);
                buf.watch = false;
                was
            }
        };
        if changed {
            self.recompute_needs_handler();
        }
    }

    /// Disables temporary callback buffering and discards any unread buffered completions (for
    /// example on window hide, close, or surface replacement). No-op when a permanent
    /// `App::on_frame_presented` hook owns the log.
    #[doc(hidden)] pub fn clear_callbacks(&self) {
        if self.callbacks_permanent {
            return;
        }
        let changed = {
            let mut buf = crate::sync::lock_unpoisoned(&self.callback_presented);
            let was = self.callbacks.swap(false, Ordering::AcqRel);
            buf.watch = false;
            buf.entries.clear();
            was
        };
        if changed {
            self.recompute_needs_handler();
        }
    }

    /// The drawable the last `nextDrawable` returned, once.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn acquired(&self) -> Option<u64> {
        if self.acquired.load(Ordering::Acquire) == 0 {
            return None;
        }
        Some(self.acquired.swap(0, Ordering::AcqRel)).filter(|seq| *seq != 0)
    }

    /// The drawable the last `nextDrawable` returned (0 before the first).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn last_acquired(&self) -> u64 {
        self.next.load(Ordering::Acquire)
    }

    /// The newest drawable Metal reported on screen with a positive `presentedTime` (0 before the first).
    #[doc(hidden)] pub fn on_screen(&self) -> u64 {
        self.on_screen.load(Ordering::Acquire)
    }

    /// The newest drawable whose Metal presented handler ran, including `presentedTime == 0.0`
    /// (0 before the first).
    #[doc(hidden)] pub fn landed(&self) -> u64 {
        self.landed.load(Ordering::Acquire)
    }

    /// The newest drawable Metal reported skipped (`presentedTime == 0.0`, 0 before the first).
    #[doc(hidden)] pub fn skipped(&self) -> u64 {
        self.skipped.load(Ordering::Acquire)
    }

    /// While on, each drawable whose presented handler runs wakes the main run loop (`Shadow`).
    #[doc(hidden)] pub fn watch(&self, on: bool) {
        self.set_flag(&self.watch, on);
    }

    /// While on, a skipped drawable (`presentedTime == 0.0`) wakes the main run loop so
    /// launch recovery can react without waiting for another event.
    #[doc(hidden)] pub fn watch_skip(&self, on: bool) {
        self.set_flag(&self.watch_skip, on);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn callback_watching(&self) -> bool {
        crate::sync::lock_unpoisoned(&self.callback_presented).watch
    }
}
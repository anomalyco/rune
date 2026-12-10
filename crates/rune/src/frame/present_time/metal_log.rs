#[cfg(target_os = "macos")]
use super::Presented;
use super::{instant_at, metal_presented_instant};
use crate::time::Instant;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::platform::present_drain::{PACING_RING_CAP, PacingRing};

/// Bounded completion buffer and wake flag for `App::on_frame_presented` and
/// `Tx::after_presented`, synchronized under one mutex so turning the watch off once drained
/// never races a Metal presented handler.
#[derive(Default)]
struct CallbackBuffer {
    entries: VecDeque<(u64, f64)>,
    watch: bool,
}

/// Drawables acquired and presented on a hooked layer.
pub(crate) struct Log {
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
    /// Recent `(seq, presentedTime)` completions for display-link queue draining.
    pacing: Mutex<PacingRing>,
}

impl Default for Log {
    fn default() -> Self { Self::new(true, false) }
}

impl Log {
    /// A log recording for `--trace` (`traced`), `App::on_frame_presented` (`callbacks`),
    /// `Tx::after_presented` (toggled via [`set_after_presented_active`]), launch display
    /// tracking (`on_screen` / `skipped` / `frame.first.on_display`), and/or transparent
    /// shadow resampling (`landed` / `watch`).
    pub(crate) fn new(traced: bool, callbacks: bool) -> Self {
        Log {
            next: AtomicU64::new(0),
            acquired: AtomicU64::new(0),
            presented: Mutex::new(Vec::new()),
            traced,
            callback_presented: Mutex::new(CallbackBuffer::default()),
            callbacks_permanent: callbacks,
            callbacks: AtomicBool::new(callbacks),
            on_screen: AtomicU64::new(0),
            landed: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            watch: AtomicBool::new(false),
            watch_skip: AtomicBool::new(false),
            pacing: Mutex::new(PacingRing::default()),
        }
    }

    /// A log that tracks displayed/skipped drawables and `frame.first.on_display` without
    /// tracing or a permanent `App::on_frame_presented` hook.
    pub(crate) fn untraced() -> Self { Self::new(false, false) }

    /// Allocates and stores the next acquired drawable sequence number.
    #[cfg(target_os = "macos")]
    pub(super) fn claim_drawable(&self) -> u64 {
        let seq = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.acquired.store(seq, Ordering::Release);
        seq
    }

    /// Records one completed drawable `(seq, presentedTime)` using `clock` for host-time
    /// conversion, returning whether the main run loop should be woken (`wake_main`).
    pub(crate) fn record_presented_with(
        &self,
        seq: u64,
        at: f64,
        clock: impl FnOnce() -> (Instant, f64),
    ) -> bool {
        if self.traced { crate::sync::lock_unpoisoned(&self.presented).push((seq, at)); }
        crate::sync::lock_unpoisoned(&self.pacing).push(seq, at);
        let mut wake = false;
        if self.callbacks.load(Ordering::Acquire) {
            let mut buf = crate::sync::lock_unpoisoned(&self.callback_presented);
            if buf.entries.len() >= crate::frame::presented::MAX_PENDING {
                buf.entries.pop_front();
            }
            buf.entries.push_back((seq, at));
            wake |= buf.watch;
        }
        self.landed.fetch_max(seq, Ordering::AcqRel);
        wake |= self.watch.load(Ordering::Acquire);
        if at.is_finite() && at > 0.0 {
            crate::marks::on_display(|| {
                let (now, media_now) = clock();
                instant_at(now, media_now, at)
            });
            self.on_screen.fetch_max(seq, Ordering::AcqRel);
        } else {
            self.skipped.fetch_max(seq, Ordering::AcqRel);
            wake |= self.watch_skip.load(Ordering::Acquire);
        }
        wake
    }

    /// Drains traced completions into `out` using `clock`.
    #[cfg(target_os = "macos")]
    pub(super) fn take_with(
        &self,
        out: &mut Vec<Presented>,
        clock: impl FnOnce() -> (Instant, f64),
    ) {
        let mut presented = crate::sync::lock_unpoisoned(&self.presented);
        if presented.is_empty() { return; }
        let (now, media_now) = clock();
        out.extend(
            presented
                .drain(..)
                .map(|(seq, at)| (seq, metal_presented_instant(now, media_now, at))),
        );
    }

    /// Drains callback completions into `out` and updates `watch`.
    pub(crate) fn poll_and_watch_with(
        &self,
        out: &mut Vec<(u64, Option<Instant>)>,
        watch: bool,
        clock: impl FnOnce() -> (Instant, f64),
    ) {
        let mut buf = crate::sync::lock_unpoisoned(&self.callback_presented);
        buf.watch = watch;
        if buf.entries.is_empty() { return; }
        let (now, media_now) = clock();
        out.extend(
            buf.entries
                .drain(..)
                .map(|(seq, at)| (seq, metal_presented_instant(now, media_now, at))),
        );
    }

    /// Drains recent `(drawable_seq, presented_at)` completions for display-link queue
    /// draining without heap allocation or run-loop wakes.
    pub(crate) fn poll_pacing_with(
        &self,
        mut on_entry: impl FnMut(u64, Option<Instant>),
        clock: impl FnOnce() -> (Instant, f64),
    ) {
        let mut raw = [(0u64, 0.0f64); PACING_RING_CAP];
        let count = crate::sync::lock_unpoisoned(&self.pacing).drain_into(&mut raw);
        if count == 0 { return; }
        let (now, media_now) = clock();
        for &(seq, at) in &raw[..count] {
            on_entry(seq, metal_presented_instant(now, media_now, at));
        }
    }

    /// Discards unconsumed display-link pacing completions (e.g. after surface replacement).
    pub(crate) fn clear_pacing(&self) {
        crate::sync::lock_unpoisoned(&self.pacing).clear();
    }

    /// Updates the callback watch flag directly.
    #[cfg(target_os = "macos")]
    pub(crate) fn set_callback_watch(&self, watch: bool) {
        crate::sync::lock_unpoisoned(&self.callback_presented).watch = watch;
    }

    /// Enables or disables temporary callback buffering for one-shot `Tx::after_presented`
    /// waits when no permanent `App::on_frame_presented` hook is registered.
    pub(crate) fn set_after_presented_active(&self, active: bool) {
        if self.callbacks_permanent {
            return;
        }
        let mut buf = crate::sync::lock_unpoisoned(&self.callback_presented);
        if active {
            buf.watch = true;
            self.callbacks.store(true, Ordering::Release);
        } else {
            self.callbacks.store(false, Ordering::Release);
            buf.watch = false;
            buf.entries.clear();
        }
    }

    /// The drawable the last `nextDrawable` returned, once.
    #[cfg(target_os = "macos")]
    pub(crate) fn acquired(&self) -> Option<u64> {
        Some(self.acquired.swap(0, Ordering::AcqRel)).filter(|seq| *seq != 0)
    }

    /// The drawable the last `nextDrawable` returned (0 before the first).
    #[cfg(target_os = "macos")]
    pub(crate) fn last_acquired(&self) -> u64 { self.next.load(Ordering::Acquire) }

    /// The newest drawable Metal reported on screen with a positive `presentedTime` (0 before the first).
    pub(crate) fn on_screen(&self) -> u64 { self.on_screen.load(Ordering::Acquire) }

    /// The newest drawable whose Metal presented handler ran, including `presentedTime == 0.0`
    /// (0 before the first).
    pub(crate) fn landed(&self) -> u64 { self.landed.load(Ordering::Acquire) }

    /// The newest drawable Metal reported skipped (`presentedTime == 0.0`, 0 before the first).
    pub(crate) fn skipped(&self) -> u64 { self.skipped.load(Ordering::Acquire) }

    /// While on, each drawable whose presented handler runs wakes the main run loop (`Shadow`).
    pub(crate) fn watch(&self, on: bool) { self.watch.store(on, Ordering::Release); }

    /// While on, a skipped drawable (`presentedTime == 0.0`) wakes the main run loop so
    /// launch recovery can react without waiting for another event.
    pub(crate) fn watch_skip(&self, on: bool) { self.watch_skip.store(on, Ordering::Release); }

    #[cfg(test)]
    pub(crate) fn callback_watching(&self) -> bool {
        crate::sync::lock_unpoisoned(&self.callback_presented).watch
    }
}

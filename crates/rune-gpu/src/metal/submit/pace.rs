//! Per-surface and queue-wide in-flight frame pacing and the off-thread completion waiter.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use rune_alloc::SmallBuf;
use rune_objc::autoreleasepool;
use rune_objc::metal::MTLSharedEvent;
use rune_core::sync::{Condvar, Mutex};

use crate::pace_state::{self, PaceThreadEvent};

use super::super::{Obj, Shared};
use super::{completed, value_retired};

/// Frames the CPU may run ahead of the GPU by default (3-drawable triple buffering).
pub(in super::super) const IN_FLIGHT: usize = 2;

/// Slice length used by the off-thread pace waiter so device loss, command-buffer errors, or
/// teardown wake promptly without polling busy loops.
const PACE_WAIT_SLICE_MS: u64 = 50;

/// Idle duration after which an empty `"rune-metal-pace"` waiter thread exits cleanly and
/// transitions `PaceThreadState` back to `Stopped` for lazy respawn on the next contended frame.
const PACE_IDLE_EXIT: Duration = Duration::from_secs(15);

/// Outcome of draining a surface's in-flight submissions before `CAMetalLayer` reconfiguration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum DrainOutcome {
    /// No tracked in-flight work remains for the surface on a live device.
    Drained,
    /// A pending submission waits on an external `MTLEvent`; refused to block.
    ExternalWait,
    /// The device is lost; pending work cannot be safely drained on this device.
    DeviceLost,
}

/// A presented frame tracked for per-surface in-flight pacing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct FrameEntry {
    pub(in super::super) surface_id: u64,
    pub(in super::super) value: u64,
    pub(in super::super) transaction: bool,
}

/// Computes `(wait_target, newest_async)` for a synchronous `presentsWithTransaction = YES`
/// acquisition on `surface_id`:
/// - `newest_async`: newest unretired non-transactional frame value on `surface_id`, which must
///   drain before acquiring a transactional drawable so an older async present cannot overtake
///   the Core Animation transaction.
/// - `pace_target`: when `count >= limit` (`limit = max_in_flight.max(1)`), the
///   `(count - limit)`-th matching frame value so fewer than `limit` frames remain in flight.
/// - `wait_target`: maximum of `newest_async` and `pace_target`, if either is present.
pub(super) fn transactional_pace_target(
    frames: &VecDeque<FrameEntry>,
    surface_id: u64,
    max_in_flight: usize,
) -> (Option<u64>, Option<u64>) {
    let limit = max_in_flight.max(1);
    let mut count = 0usize;
    let mut newest_async: Option<u64> = None;
    for f in frames.iter().filter(|f| f.surface_id == surface_id) {
        count += 1;
        if !f.transaction {
            newest_async = Some(newest_async.map_or(f.value, |cur| cur.max(f.value)));
        }
    }
    let pace_target = if count >= limit {
        frames
            .iter()
            .filter(|f| f.surface_id == surface_id)
            .nth(count - limit)
            .map(|f| f.value)
    } else {
        None
    };
    let wait_target = match (newest_async, pace_target) {
        (Some(a), Some(p)) => Some(a.max(p)),
        (a, p) => a.or(p),
    };
    (wait_target, newest_async)
}

/// Optional wake callback registered on a `MetalSurface` and snapshotted at arm time into an
/// [`ArmedPaceWake`].
#[derive(Clone)]
pub(in super::super) enum PaceWake {
    Plain(Arc<dyn Fn() + Send + Sync>),
    /// Captures the live retry ticket at `arm_pace_wake` time so a completion leaving `PaceWaiter`
    /// before a fallback acquire advances the ticket can only ever post the ticket it armed on.
    Ticketed {
        ticket: Arc<AtomicU64>,
        wake: Arc<dyn Fn(u64) + Send + Sync>,
    },
}

/// Arm-time snapshot of a [`PaceWake`] stored in `PaceWaitTarget` and fired off-thread.
pub(in super::super) enum ArmedPaceWake {
    Plain(Arc<dyn Fn() + Send + Sync>),
    Ticketed {
        ticket: u64,
        wake: Arc<dyn Fn(u64) + Send + Sync>,
    },
}

impl PaceWake {
    pub(in super::super) fn new(f: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::Plain(f)
    }

    pub(in super::super) fn ticketed(
        ticket: Arc<AtomicU64>,
        wake: Arc<dyn Fn(u64) + Send + Sync>,
    ) -> Self {
        Self::Ticketed { ticket, wake }
    }

    /// Captures the active ticket (if ticketed) at the moment the waiter is armed.
    pub(in super::super) fn arm(&self) -> ArmedPaceWake {
        match self {
            Self::Plain(f) => ArmedPaceWake::Plain(Arc::clone(f)),
            Self::Ticketed { ticket, wake } => ArmedPaceWake::Ticketed {
                ticket: ticket.load(Ordering::Acquire),
                wake: Arc::clone(wake),
            },
        }
    }
}

impl ArmedPaceWake {
    pub(in super::super) fn run(&self) {
        match self {
            Self::Plain(f) => f(),
            Self::Ticketed { ticket, wake } => wake(*ticket),
        }
    }
}

impl std::fmt::Debug for PaceWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PaceWake")
    }
}

impl std::fmt::Debug for ArmedPaceWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plain(_) => f.write_str("ArmedPaceWake::Plain"),
            Self::Ticketed { ticket, .. } => f
                .debug_struct("ArmedPaceWake::Ticketed")
                .field("ticket", ticket)
                .finish_non_exhaustive(),
        }
    }
}

struct PaceWaitTarget {
    surface_id: u64,
    value: u64,
    wake: Option<ArmedPaceWake>,
}

#[derive(Default)]
struct PaceWaiterInner {
    waiters: Vec<PaceWaitTarget>,
    closed: bool,
}

/// Lazily spawned off-thread completion waiter shared by surfaces on one device. Never holds an
/// `Arc<Shared>` across waits; whenever both locks are required, callers strictly acquire
/// `Shared::state` before `PaceWaiter::inner` (never the reverse).
pub(super) struct PaceWaiter {
    inner: Mutex<PaceWaiterInner>,
    ready: Condvar,
}

impl PaceWaiter {
    fn new() -> Self {
        Self {
            inner: Mutex::new(PaceWaiterInner::default()),
            ready: Condvar::new(),
        }
    }

    fn arm(
        &self,
        surface_id: u64,
        value: u64,
        wake: Option<ArmedPaceWake>,
    ) -> Result<Option<ArmedPaceWake>, Option<ArmedPaceWake>> {
        let mut inner = self.inner.lock();
        if inner.closed {
            return Err(wake);
        }
        let displaced = if let Some(existing) = inner
            .waiters
            .iter_mut()
            .find(|w| w.surface_id == surface_id)
        {
            if value < existing.value {
                existing.value = value;
            }
            if wake.is_some() {
                std::mem::replace(&mut existing.wake, wake)
            } else {
                None
            }
        } else {
            inner.waiters.push(PaceWaitTarget {
                surface_id,
                value,
                wake,
            });
            None
        };
        self.ready.notify_one();
        Ok(displaced)
    }

    /// Moves every waiter whose target satisfies `cleared` into `ready`; returns `false` if closed.
    fn take_ready(
        &self,
        cleared: impl Fn(u64) -> bool,
        ready: &mut SmallBuf<ArmedPaceWake, 4>,
    ) -> bool {
        ready.clear();
        let mut inner = self.inner.lock();
        if inner.closed {
            return false;
        }
        let mut i = 0;
        while i < inner.waiters.len() {
            if cleared(inner.waiters[i].value) {
                if let Some(wake) = inner.waiters.swap_remove(i).wake {
                    ready.push(wake);
                }
            } else {
                i += 1;
            }
        }
        true
    }

    fn cancel(&self, surface_id: u64) {
        let mut removed: SmallBuf<PaceWaitTarget, 4> = SmallBuf::new();
        {
            let mut inner = self.inner.lock();
            let mut i = 0;
            while i < inner.waiters.len() {
                if inner.waiters[i].surface_id == surface_id {
                    removed.push(inner.waiters.swap_remove(i));
                } else {
                    i += 1;
                }
            }
        }
        drop(removed);
    }

    pub(super) fn close(&self) {
        let removed = {
            let mut inner = self.inner.lock();
            inner.closed = true;
            let waiters = std::mem::take(&mut inner.waiters);
            self.ready.notify_all();
            waiters
        };
        drop(removed);
    }
}

struct SendEvent(Obj<MTLSharedEvent>);
super::super::send_sync!(SendEvent);

fn pace_waiter_loop(weak: Weak<Shared>, event: SendEvent, waiter: Arc<PaceWaiter>) {
    let event = event.0;
    let mut ready: SmallBuf<ArmedPaceWake, 4> = SmallBuf::new();
    loop {
        let target = loop {
            let timed_out = {
                let inner = waiter.inner.lock();
                if inner.closed {
                    return;
                }
                if let Some(min_val) = inner.waiters.iter().map(|w| w.value).min() {
                    break min_val;
                }
                let (_inner, result) = waiter.ready.wait_timeout(inner, PACE_IDLE_EXIT);
                result.timed_out()
            };
            if !timed_out {
                continue;
            }
            let Some(shared) = weak.upgrade() else {
                return;
            };
            // Acquire locks in strict `Shared::state -> PaceWaiter::inner` order to re-check
            // emptiness atomically with transitioning `PaceThreadState` back to `Stopped`.
            let (should_exit, retired) = {
                let mut st = shared.lock();
                let mut inner = waiter.inner.lock();
                if inner.closed {
                    (true, None)
                } else if inner.waiters.is_empty() {
                    inner.closed = true;
                    let retired = if st.pace_thread.is_running_with(|cur| Arc::ptr_eq(cur, &waiter)) {
                        pace_state::step(&mut st.pace_thread, PaceThreadEvent::IdleTimeout)
                    } else {
                        None
                    };
                    (true, retired)
                } else {
                    (false, None)
                }
            };
            drop(retired);
            drop(shared);
            if should_exit {
                return;
            }
        };
        // Drain Objective-C autoreleases after each active wait/retire turn without holding a pool
        // open while parked in `PACE_IDLE_EXIT`.
        let Some((retired, oldest_pending, now_signaled, lost_now)) = autoreleasepool(|| {
            let signaled = event.signaled_value() >= target
                || event.wait_until_signaled_value(target, PACE_WAIT_SLICE_MS);
            let shared = weak.upgrade()?;
            if signaled {
                shared.wait_cbs_through(target);
                shared.retire_inner(true, false);
            } else if shared.lost.lock().message.is_none() {
                shared.reap_if_any_completed_through(target);
            }
            let now_signaled = event.signaled_value();
            let (retired, oldest_pending, lost_now) = {
                let mut st = shared.lock();
                st.prune_retired_frames(now_signaled);
                let lost = shared.lost.lock().message.is_some();
                (st.retired, st.retire.front().map(|p| p.value), lost)
            };
            drop(shared);
            Some((retired, oldest_pending, now_signaled, lost_now))
        }) else {
            return;
        };
        let cleared =
            |val: u64| lost_now || value_retired(val, retired, now_signaled, oldest_pending);
        if !cleared(target) {
            continue;
        }
        if !waiter.take_ready(cleared, &mut ready) {
            return;
        }
        for wake in std::mem::take(&mut ready) {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake.run())).is_err() {
                rune_core::eprintln_lossy!("rune-gpu: Metal pace wake callback panicked");
            }
        }
    }
}

impl Shared {
    /// Prunes already-retired frames and returns `(count, oldest_value)` for `surface_id` (or
    /// across all surfaces when `None`), returning `None` after clearing tracked frames if the
    /// device is lost.
    fn active_in_flight(&self, surface_id: Option<u64>) -> Option<(usize, Option<u64>)> {
        let signaled = self.event.signaled_value();
        let mut st = self.lock();
        if self.lost.lock().message.is_some() {
            st.frames.clear();
            return None;
        }
        st.prune_retired_frames(signaled);
        Some(st.in_flight_frames(surface_id))
    }

    /// Blocking in-flight pacing for offscreen benchmarks: waits until fewer than `max_in_flight`
    /// frames remain unretired, then retires completed command buffers.
    fn pace_wait_surface(&self, surface_id: Option<u64>, max_in_flight: usize) {
        let limit = max_in_flight.max(1);
        let Some((count, Some(at))) = self.active_in_flight(surface_id) else {
            return;
        };
        if count < limit {
            return;
        }
        if self.event.signaled_value() < at && !self.event.wait_until_signaled_value(at, 1000)
        {
            if self.reap_if_any_completed_through(at) {
                let signaled = self.event.signaled_value();
                self.lock().prune_retired_frames(signaled);
            }
            return;
        }
        self.wait_cbs_through(at);
        self.retire_inner(true, false);
        let signaled = self.event.signaled_value();
        self.lock().prune_retired_frames(signaled);
    }

    /// Blocking pacing across the device queue (used by offscreen benchmarks).
    pub(in super::super) fn pace(&self) {
        self.pace_wait_surface(None, IN_FLIGHT);
    }

    /// Blocking per-surface pacing for synchronous `presentsWithTransaction = YES` frames.
    ///
    /// Drains every unretired non-transactional frame on `surface_id` (so an older async present
    /// cannot overtake the Core Animation transaction) while preserving steady-state transactional
    /// pipelining up to `max_in_flight`. Uses a bounded `MTLSharedEvent` wait so off-thread
    /// event-gated async frames drain cleanly without deadlocking.
    ///
    /// Returns `None` once no unretired non-transactional frame remains on `surface_id`, or
    /// `Some(target)` with the newest unretired non-transactional submission value if waiting
    /// timed out or another non-transactional frame arrived concurrently during the wait.
    pub(in super::super) fn pace_transactional_surface(
        &self,
        surface_id: u64,
        max_in_flight: usize,
    ) -> Option<u64> {
        let wait_target = {
            let signaled = self.event.signaled_value();
            let mut st = self.lock();
            if self.lost.lock().message.is_some() {
                st.frames.clear();
                return None;
            }
            st.prune_retired_frames(signaled);
            let (wait_target, _) =
                transactional_pace_target(&st.frames, surface_id, max_in_flight);
            wait_target
        };
        if let Some(at) = wait_target {
            let signaled = self.event.signaled_value() >= at
                || self.event.wait_until_signaled_value(at, 1000);
            if signaled {
                self.wait_cbs_through(at);
                self.retire_inner(true, false);
            } else {
                self.reap_if_any_completed_through(at);
            }
            let now_signaled = self.event.signaled_value();
            let mut st = self.lock();
            if self.lost.lock().message.is_some() {
                st.frames.clear();
                return None;
            }
            st.prune_retired_frames(now_signaled);
            return st
                .frames
                .iter()
                .filter(|f| f.surface_id == surface_id && !f.transaction)
                .map(|f| f.value)
                .max();
        }
        None
    }

    /// Whether this device has already been marked lost or destroyed.
    #[inline]
    pub(in super::super) fn is_lost(&self) -> bool {
        self.lost.lock().message.is_some()
    }

    /// Drains every unretired submission on `surface_id` before reconfiguring its `CAMetalLayer`.
    ///
    /// Returns [`DrainOutcome::Drained`] once no tracked in-flight work remains for `surface_id`
    /// on a live device, [`DrainOutcome::DeviceLost`] when the device is lost, or
    /// [`DrainOutcome::ExternalWait`] when a pending submission waits on an external `MTLEvent`.
    pub(in super::super) fn drain_surface(&self, surface_id: u64) -> DrainOutcome {
        let target = {
            let signaled = self.event.signaled_value();
            let mut st = self.lock();
            if self.lost.lock().message.is_some() {
                st.frames.clear();
                return DrainOutcome::DeviceLost;
            }
            st.prune_retired_frames(signaled);
            let Some(value) = st
                .frames
                .iter()
                .filter(|f| f.surface_id == surface_id)
                .map(|f| f.value)
                .max()
            else {
                return DrainOutcome::Drained;
            };
            // Mirror `wait_texture_idle`: refuse to block when any pending buffer up to `value`
            // waits on an external `MTLEvent`, whose signaler may live on this thread or another API.
            if st
                .retire
                .iter()
                .any(|p| p.value <= value && p.has_external_wait && !completed(&p.cb))
            {
                return DrainOutcome::ExternalWait;
            }
            value
        };
        self.wait_cbs_through(target);
        self.retire_inner(true, false);
        let signaled = self.event.signaled_value();
        let mut st = self.lock();
        st.prune_retired_frames(signaled);
        if self.lost.lock().message.is_some() {
            st.frames.clear();
            return DrainOutcome::DeviceLost;
        }
        if st.frames.iter().any(|f| f.surface_id == surface_id) {
            DrainOutcome::ExternalWait
        } else {
            DrainOutcome::Drained
        }
    }

    /// Non-blocking per-surface in-flight gate: returns `Ok(())` when `surface_id` has room for
    /// another in-flight frame, or `Err(oldest_value)` without blocking when `max_in_flight`
    /// presented frames have not yet retired.
    pub(in super::super) fn try_pace_surface(
        &self,
        surface_id: u64,
        max_in_flight: usize,
    ) -> Result<(), u64> {
        let Some((count, oldest)) = self.active_in_flight(Some(surface_id)) else {
            return Ok(());
        };
        if count < max_in_flight.max(1) {
            return Ok(());
        }
        match oldest {
            Some(at) => Err(at),
            None => Ok(()),
        }
    }

    /// Oldest unretired presented frame value for `surface_id`, if any.
    pub(in super::super) fn oldest_in_flight_surface(&self, surface_id: u64) -> Option<u64> {
        self.active_in_flight(Some(surface_id))
            .and_then(|(_, oldest)| oldest)
    }

    /// Arms off-thread retirement and optional wake notification when `surface_id`'s oldest
    /// in-flight submission (`target`) finishes on the GPU.
    pub(in super::super) fn arm_pace_wake(
        self: &Arc<Self>,
        surface_id: u64,
        target: u64,
        mut wake: Option<ArmedPaceWake>,
    ) {
        let (displaced_wake, displaced_waiter) = {
            let mut st = self.lock();
            if let Some(existing) = st.pace_thread.running() {
                match existing.arm(surface_id, target, wake) {
                    Ok(old_wake) => {
                        drop(st);
                        drop(old_wake);
                        return;
                    }
                    Err(returned) => wake = returned,
                }
            }
            let waiter = Arc::new(PaceWaiter::new());
            let old_wake = match waiter.arm(surface_id, target, wake) {
                Ok(old_wake) => old_wake,
                Err(returned) => {
                    debug_assert!(false, "fresh PaceWaiter must not be closed");
                    drop(st);
                    drop(returned);
                    return;
                }
            };
            let weak = Arc::downgrade(self);
            let event = SendEvent(self.event.clone());
            let thread_waiter = Arc::clone(&waiter);
            if std::thread::Builder::new()
                .name("rune-metal-pace".into())
                .spawn(move || pace_waiter_loop(weak, event, thread_waiter))
                .is_err()
            {
                drop(st);
                drop(old_wake);
                return;
            }
            (old_wake, pace_state::step(&mut st.pace_thread, PaceThreadEvent::Spawned(waiter)))
        };
        drop(displaced_wake);
        if let Some(old) = displaced_waiter {
            old.close();
        }
    }

    /// Drops any pending off-thread wake registration for `surface_id`.
    pub(in super::super) fn cancel_pace_wake(&self, surface_id: u64) {
        let waiter = self.lock().pace_thread.running().cloned();
        if let Some(waiter) = waiter {
            waiter.cancel(surface_id);
        }
    }
}

#[cfg(test)]
mod pace_wake_tests {
    use super::*;

    #[test]
    fn pace_waiter_captures_ticket_at_arm_time_across_fallback_acquire() {
        let current_ticket = Arc::new(AtomicU64::new(1));
        let posted = Arc::new(Mutex::new(Vec::new()));
        let posted_cb = Arc::clone(&posted);
        let pace_wake = PaceWake::ticketed(
            Arc::clone(&current_ticket),
            Arc::new(move |ticket| posted_cb.lock().push(ticket)),
        );
        let waiter = PaceWaiter::new();

        // Arm A on ticket 1; completion A leaves the waiter before executing its callback.
        assert!(waiter.arm(7, 10, Some(pace_wake.arm())).is_ok());
        let mut ready_a = SmallBuf::new();
        assert!(waiter.take_ready(|v| v <= 10, &mut ready_a));
        assert_eq!(ready_a.len(), 1);
        assert!(!ready_a.spilled());

        // Before A's callback runs, a fallback acquire advances the ticket to 2 and arms B.
        current_ticket.store(2, Ordering::Release);
        assert!(waiter.arm(7, 11, Some(pace_wake.arm())).is_ok());

        // A's delayed callback must only ever post ticket 1 (never B's ticket 2).
        for wake in ready_a {
            wake.run();
        }
        assert_eq!(*posted.lock(), vec![1]);

        // B's own completion posts ticket 2 cleanly.
        let mut ready_b = SmallBuf::new();
        assert!(waiter.take_ready(|v| v <= 11, &mut ready_b));
        for wake in ready_b {
            wake.run();
        }
        assert_eq!(*posted.lock(), vec![1, 2]);
    }

    #[test]
    fn pace_waiter_arm_racing_idle_timeout_preserves_wake_for_respawn() {
        let waiter = PaceWaiter::new();
        let fired = Arc::new(AtomicU64::new(0));
        let fired_cb = Arc::clone(&fired);
        let wake = PaceWake::new(Arc::new(move || {
            fired_cb.fetch_add(1, Ordering::Relaxed);
        }));

        // Idle timeout closes an empty waiter; a racing `arm` gets its wake back cleanly for respawn.
        waiter.close();
        let returned = waiter
            .arm(9, 42, Some(wake.arm()))
            .expect_err("closed waiter must return wake for respawn");
        let fresh = PaceWaiter::new();
        assert!(fresh.arm(9, 42, returned).is_ok());

        let mut ready = SmallBuf::new();
        assert!(fresh.take_ready(|v| v <= 42, &mut ready));
        assert_eq!(ready.len(), 1);
        for w in ready {
            w.run();
        }
        assert_eq!(fired.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn pace_waiter_cancel_drops_removed_wakes_outside_lock_inline_and_spilled() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};

        struct DropProbe {
            waiter: Arc<PaceWaiter>,
            dropped: Arc<AtomicUsize>,
            saw_locked: Arc<AtomicBool>,
        }
        impl Drop for DropProbe {
            fn drop(&mut self) {
                if self.waiter.inner.try_lock().is_none() {
                    self.saw_locked.store(true, Ordering::Relaxed);
                }
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }

        let waiter = Arc::new(PaceWaiter::new());
        let dropped = Arc::new(AtomicUsize::new(0));
        let saw_locked = Arc::new(AtomicBool::new(false));
        let make_wake = || {
            let probe = DropProbe {
                waiter: Arc::clone(&waiter),
                dropped: Arc::clone(&dropped),
                saw_locked: Arc::clone(&saw_locked),
            };
            ArmedPaceWake::Plain(Arc::new(move || {
                let _keep = &probe;
            }))
        };

        // Empty cancel is a no-op.
        waiter.cancel(99);
        assert_eq!(dropped.load(Ordering::Relaxed), 0);

        // Single armed surface (inline path): removed and dropped outside `inner`, sibling kept.
        let sibling_fired = Arc::new(AtomicUsize::new(0));
        let sibling_cb = Arc::clone(&sibling_fired);
        assert!(waiter.arm(1, 10, Some(make_wake())).is_ok());
        assert!(
            waiter
                .arm(
                    2,
                    20,
                    Some(ArmedPaceWake::Plain(Arc::new(move || {
                        sibling_cb.fetch_add(1, Ordering::Relaxed);
                    }))),
                )
                .is_ok()
        );
        waiter.cancel(1);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        assert!(
            !saw_locked.load(Ordering::Relaxed),
            "wake dropped while holding PaceWaiter::inner"
        );

        // >4 matching entries for one surface (spill path): all 6 removed and dropped outside lock.
        {
            let mut inner = waiter.inner.lock();
            for i in 0..6u64 {
                inner.waiters.push(PaceWaitTarget {
                    surface_id: 3,
                    value: 30 + i,
                    wake: Some(make_wake()),
                });
            }
        }
        waiter.cancel(3);
        assert_eq!(dropped.load(Ordering::Relaxed), 7);
        assert!(
            !saw_locked.load(Ordering::Relaxed),
            "spilled wakes dropped while holding PaceWaiter::inner"
        );

        // Sibling surface 2 survived both cancels and still fires on `take_ready`.
        let mut ready = SmallBuf::new();
        assert!(waiter.take_ready(|v| v <= 20, &mut ready));
        assert_eq!(ready.len(), 1);
        for w in ready {
            w.run();
        }
        assert_eq!(sibling_fired.load(Ordering::Relaxed), 1);

        // Verify `take_ready` stays inline up to 4 wakes, spills past 4, and `take` resets inline.
        let mut buf = SmallBuf::new();
        for sid in 10..14u64 {
            assert!(waiter.arm(sid, 100, Some(make_wake())).is_ok());
        }
        assert!(waiter.take_ready(|v| v <= 100, &mut buf));
        assert_eq!(buf.len(), 4);
        assert!(!buf.spilled());
        assert_eq!(std::mem::take(&mut buf).into_iter().count(), 4);
        assert!(!buf.spilled());
        for sid in 20..26u64 {
            assert!(waiter.arm(sid, 200, Some(make_wake())).is_ok());
        }
        assert!(waiter.take_ready(|v| v <= 200, &mut buf));
        assert_eq!(buf.len(), 6);
        assert!(buf.spilled());
        assert_eq!(std::mem::take(&mut buf).into_iter().count(), 6);
        assert!(!buf.spilled());
        assert_eq!(dropped.load(Ordering::Relaxed), 17);
        assert!(!saw_locked.load(Ordering::Relaxed));
    }

    #[test]
    fn keep_clear_for_reuse_avoids_sustained_thrash_and_shrinks_idle_spikes() {
        let mut small = super::super::Keep::with_capacity(64);
        small.push(Arc::new(1u8));
        small.clear_for_reuse();
        assert_eq!(small.capacity(), 64, "steady capacity <= 512 must not reallocate");

        // Sustained 600-entry frames keep working capacity without per-frame grow/shrink thrash.
        let mut sustained = super::super::Keep::with_capacity(1024);
        let tex_use = Arc::new(super::super::TextureUses::new());
        for _ in 0..5 {
            for _ in 0..600 {
                sustained.push(Arc::new(1u8));
                sustained.use_texture(&tex_use);
            }
            sustained.clear_for_reuse();
            assert_eq!(tex_use.active(), 0);
            assert!(
                sustained.capacity() >= 1024,
                "sustained 600-entry frames must retain working capacity, got {}",
                sustained.capacity(),
            );
        }

        // Four consecutive small-use recycles (> 512 cap, <= cap / 4 used) shrink down to <= 128 each.
        for i in 0..4 {
            sustained.push(Arc::new(1u8));
            sustained.use_texture(&tex_use);
            sustained.clear_for_reuse();
            if i < 3 {
                assert!(sustained.capacity() >= 1024, "must wait 4 small frames before shrinking");
            }
        }
        assert!(
            sustained.capacity() <= 256,
            "moderate spike must shrink after 4 consecutive small frames, got {}",
            sustained.capacity(),
        );

        // Hard spike (> 2048) shrinks immediately on the first small-use recycle.
        let mut hard_spike = super::super::Keep::with_capacity(4096);
        hard_spike.push(Arc::new(1u8));
        hard_spike.clear_for_reuse();
        assert!(
            hard_spike.capacity() <= 128,
            "hard spike (> 2048) must shrink immediately on small recycle, got {}",
            hard_spike.capacity(),
        );
    }
}

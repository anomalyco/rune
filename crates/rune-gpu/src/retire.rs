//! Tracks GPU completion callback batches currently executing outside internal sync locks so
//! concurrent `PollType::Wait` callers wait for dequeued callbacks through `target_serial`
//! without self-deadlocking or forming cross-thread wait-for cycles.

#![forbid(unsafe_code)]

use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use rune_alloc::SmallBuf;
use rune_core::time::Instant;

/// Maximum single `Condvar::wait_timeout` duration (`4_294_967_294` ms ≈ `49.71` days): 1 ms below
/// `u32::MAX` ms so Windows `dur2timeout` (which maps `>= u32::MAX` ms to `INFINITE` and rounds
/// sub-millisecond nanoseconds up) always waits finitely. `CallbackRetireTracker::wait` loops and
/// recomputes the remaining duration when a clamped slice expires.
const MAX_WAKE_WAIT: Duration = Duration::from_millis((u32::MAX - 1) as u64);

#[inline]
fn clamp_wait_slice(rem: Duration) -> (Duration, bool) {
    if rem > MAX_WAKE_WAIT { (MAX_WAKE_WAIT, true) } else { (rem, false) }
}

struct ActiveRetire {
    id: u64,
    min_serial: u64,
    owner: ThreadId,
}

#[derive(Default)]
struct RetireState {
    next_id: u64,
    active: Vec<ActiveRetire>,
    waiters: Vec<(u64, ThreadId, u64)>,
}

/// Per-device tracker coordinating in-flight callback retirements with blocking `PollType::Wait`.
#[derive(Default)]
pub(crate) struct CallbackRetireTracker {
    state: Mutex<RetireState>,
    cv: Condvar,
}

/// Runs pre-sorted `(serial, batch)` items in order, advancing `guard` to the next serial as
/// each finishes and dropping `guard` once the final batch containing a callback completes.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn run_sorted_batches<T>(
    mut guard: Option<CallbackRetireGuard<'_>>,
    batches: Vec<(u64, T)>,
    has_cb: impl Fn(&T) -> bool,
    mut run: impl FnMut(T),
) {
    let mut remaining = batches.iter().filter(|(_, b)| has_cb(b)).count();
    let mut iter = batches.into_iter().peekable();
    while let Some((_, batch)) = iter.next() {
        let had_cb = has_cb(&batch);
        run(batch);
        if had_cb { remaining -= 1; }
        if remaining == 0 {
            guard = None;
        } else if let Some(g) = guard.as_ref() && let Some((next, _)) = iter.peek() {
            g.advance_min_serial(*next);
        }
    }
}

/// RAII guard keeping an executing callback batch visible until it finishes or unwinds.
pub(crate) struct CallbackRetireGuard<'a> {
    tracker: &'a CallbackRetireTracker,
    id: u64,
}

impl CallbackRetireGuard<'_> {
    /// Advances the batch's lowest still-running submission serial once all callbacks strictly
    /// below `next_serial` have finished, waking waiters whose target is now satisfied.
    pub(crate) fn advance_min_serial(&self, next_serial: u64) {
        let notify = {
            let mut guard = self.tracker.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.active.iter_mut().find(|e| e.id == self.id)
                && next_serial > entry.min_serial
            {
                entry.min_serial = next_serial;
                !guard.waiters.is_empty()
            } else {
                false
            }
        };
        if notify {
            self.tracker.cv.notify_all();
        }
    }
}

impl Drop for CallbackRetireGuard<'_> {
    fn drop(&mut self) {
        let notify = {
            let mut guard = self.tracker.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = guard.active.iter().position(|e| e.id == self.id) {
                guard.active.swap_remove(pos);
                !guard.waiters.is_empty()
            } else {
                false
            }
        };
        if notify {
            self.tracker.cv.notify_all();
        }
    }
}

struct WaiterGuard<'a> {
    tracker: &'a CallbackRetireTracker,
    id: u64,
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.tracker.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard.waiters.iter().position(|&(id, _, _)| id == self.id) {
            guard.waiters.swap_remove(pos);
        }
    }
}

/// True when `start` is `target` or reaches `target` through active wait-for edges
/// (`thread -> waited serial -> active entry with min_serial <= serial -> owner`).
fn reaches_thread(state: &RetireState, start: ThreadId, target: ThreadId) -> bool {
    if start == target {
        return true;
    }
    if state.waiters.is_empty() || !state.active.iter().any(|e| e.owner == target) {
        return false;
    }
    let mut visited: SmallBuf<ThreadId, 8> = SmallBuf::new();
    visited.push(start);
    let mut idx = 0;
    while idx < visited.len() {
        let cur = visited[idx];
        idx += 1;
        for &(_, waiter, waited_serial) in &state.waiters {
            if waiter != cur {
                continue;
            }
            for entry in &state.active {
                if entry.min_serial <= waited_serial {
                    if entry.owner == target {
                        return true;
                    }
                    if !visited.iter().any(|&id| id == entry.owner) {
                        visited.push(entry.owner);
                    }
                }
            }
        }
    }
    false
}

fn has_acyclic_blocker(state: &RetireState, me: ThreadId, target_serial: u64) -> bool {
    state.active.iter().any(|entry| {
        entry.min_serial <= target_serial && !reaches_thread(state, entry.owner, me)
    })
}

impl CallbackRetireTracker {
    /// Returns `true` when any callback batch is currently executing on any thread.
    #[cfg(target_os = "windows")]
    pub(crate) fn has_any_active(&self) -> bool {
        !self.state.lock().unwrap_or_else(|e| e.into_inner()).active.is_empty()
    }

    /// Returns `true` when the calling thread currently owns an active callback batch.
    #[cfg(target_os = "windows")]
    pub(crate) fn has_active_on_current_thread(&self) -> bool {
        let me = std::thread::current().id();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .iter()
            .any(|e| e.owner == me)
    }

    /// Returns `true` when any executing callback batch still has `min_serial <= target_serial`.
    #[cfg(target_os = "windows")]
    pub(crate) fn has_active_le(&self, target_serial: u64) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .iter()
            .any(|e| e.min_serial <= target_serial)
    }

    /// Registers an executing callback batch whose lowest submission serial is `min_serial`.
    pub(crate) fn begin(&self, min_serial: u64) -> CallbackRetireGuard<'_> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = guard.next_id;
        guard.next_id = guard.next_id.wrapping_add(1);
        guard.active.push(ActiveRetire {
            id,
            min_serial,
            owner: std::thread::current().id(),
        });
        CallbackRetireGuard { tracker: self, id }
    }

    /// Waits until every active callback batch with `min_serial <= target_serial` (excluding
    /// batches whose owner reaches the calling thread in a wait-for cycle) finishes or advances
    /// past `target_serial`. Returns `false` on timeout.
    pub(crate) fn wait(&self, target_serial: u64, deadline: Option<Instant>) -> bool {
        let me = std::thread::current().id();
        // Declared before the loop's mutex guard so the lock always drops before `WaiterGuard`.
        let (_waiter, notify) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !has_acyclic_blocker(&guard, me, target_serial) {
                return true;
            }
            let id = guard.next_id;
            guard.next_id = guard.next_id.wrapping_add(1);
            guard.waiters.push((id, me, target_serial));
            let notify = guard.waiters.len() > 1;
            (WaiterGuard { tracker: self, id }, notify)
        };
        // Notify outside the lock; the loop re-locks and re-checks before waiting.
        if notify {
            self.cv.notify_all();
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while has_acyclic_blocker(&guard, me, target_serial) {
            match deadline {
                None => guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner()),
                Some(end) => {
                    let Some(rem) = end.checked_duration_since(rune_core::time::now()) else {
                        return false;
                    };
                    if rem.is_zero() {
                        return false;
                    }
                    let (slice, clamped) = clamp_wait_slice(rem);
                    let (next, res) =
                        self.cv.wait_timeout(guard, slice).unwrap_or_else(|e| e.into_inner());
                    guard = next;
                    if res.timed_out() && !clamped && rune_core::time::now() >= end {
                        return !has_acyclic_blocker(&guard, me, target_serial);
                    }
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::thread;
    use std::time::Duration;

    use super::{
        ActiveRetire, CallbackRetireTracker, MAX_WAKE_WAIT, RetireState, clamp_wait_slice,
        reaches_thread,
    };

    fn wait_for_waiters(tracker: &CallbackRetireTracker, count: usize) {
        let end = rune_core::time::now() + Duration::from_secs(5);
        while tracker.state.lock().unwrap().waiters.len() < count {
            assert!(rune_core::time::now() < end, "timed out waiting for {count} waiter(s)");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn clamp_wait_slice_stays_below_windows_infinite() {
        let max_ms = Duration::from_millis((u32::MAX - 1) as u64);
        assert_eq!(MAX_WAKE_WAIT, max_ms);
        assert_eq!(MAX_WAKE_WAIT.subsec_nanos() % 1_000_000, 0);
        assert_eq!(clamp_wait_slice(Duration::ZERO), (Duration::ZERO, false));
        assert_eq!(clamp_wait_slice(Duration::from_nanos(1)), (Duration::from_nanos(1), false));
        assert_eq!(clamp_wait_slice(max_ms), (max_ms, false));
        for rem in [max_ms + Duration::from_nanos(1), Duration::from_millis(u32::MAX as u64), Duration::MAX] {
            let (slice, clamped) = clamp_wait_slice(rem);
            assert_eq!((slice, clamped), (max_ms, true));
            let rounded_ms = slice.as_millis() + u128::from(slice.subsec_nanos() % 1_000_000 != 0);
            assert!(rounded_ms < u128::from(u32::MAX));
        }
    }

    #[test]
    fn advance_drop_and_zero_deadline_behavior() {
        let tracker = CallbackRetireTracker::default();
        let solo = tracker.begin(1);
        solo.advance_min_serial(4);
        drop(solo);
        assert!(tracker.wait(4, Some(rune_core::time::now())));
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        thread::scope(|s| {
            let g = tracker.begin(1);
            assert!(!s.spawn(|| tracker.wait(1, Some(rune_core::time::now()))).join().unwrap());
            let t_adv = s.spawn(|| tracker.wait(2, Some(deadline)));
            wait_for_waiters(&tracker, 1);
            g.advance_min_serial(3);
            assert!(t_adv.join().unwrap());
            let t_drop = s.spawn(|| tracker.wait(3, Some(deadline)));
            wait_for_waiters(&tracker, 1);
            drop(g);
            assert!(t_drop.join().unwrap());
        });
    }

    #[test]
    fn cycle_registration_wakes_waiter_and_spills_visited() {
        let tracker = CallbackRetireTracker::default();
        let b = Barrier::new(2);
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        thread::scope(|s| {
            let g3 = tracker.begin(3);
            let t1 = s.spawn(|| { let _g = tracker.begin(1); b.wait(); tracker.wait(2, Some(deadline)) });
            let t2 = s.spawn(|| { let _g = tracker.begin(2); b.wait(); wait_for_waiters(&tracker, 1); tracker.wait(3, Some(deadline)) });
            assert!(t1.join().unwrap());
            drop(g3);
            assert!(t2.join().unwrap());
        });
        let ids: Vec<_> = (0..10).map(|_| thread::spawn(|| thread::current().id()).join().unwrap()).collect();
        let mut state = RetireState::default();
        for (i, &id) in ids.iter().enumerate() {
            state.active.push(ActiveRetire { id: i as u64, min_serial: i as u64, owner: id });
            if i + 1 < ids.len() { state.waiters.push((i as u64, id, (i + 1) as u64)); }
        }
        assert!(reaches_thread(&state, ids[0], ids[9]));
        assert!(!reaches_thread(&state, ids[9], ids[0]));
    }
}

//! Tracks GPU completion callback batches currently executing outside internal sync locks so
//! concurrent `PollType::Wait` callers wait for dequeued callbacks through `target_serial`
//! without self-deadlocking or forming cross-thread wait-for cycles.

#![forbid(unsafe_code)]

use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;

use rune_core::time::Instant;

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
        let mut guard = self.tracker.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.active.iter_mut().find(|e| e.id == self.id)
            && next_serial > entry.min_serial
        {
            entry.min_serial = next_serial;
            self.tracker.cv.notify_all();
        }
    }
}

impl Drop for CallbackRetireGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.tracker.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard.active.iter().position(|e| e.id == self.id) {
            guard.active.swap_remove(pos);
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
    let mut visited = vec![start];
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
                    if !visited.contains(&entry.owner) {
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
        let _waiter = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !has_acyclic_blocker(&guard, me, target_serial) {
                return true;
            }
            let id = guard.next_id;
            guard.next_id = guard.next_id.wrapping_add(1);
            guard.waiters.push((id, me, target_serial));
            self.cv.notify_all();
            WaiterGuard { tracker: self, id }
        };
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
                    let (next, res) = self.cv.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
                    guard = next;
                    if res.timed_out() {
                        return !has_acyclic_blocker(&guard, me, target_serial);
                    }
                }
            }
        }
        true
    }
}

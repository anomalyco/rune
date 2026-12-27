//! Command-buffer retirement, ordered callback dispatch, `Device::poll`, and shared-texture
//! idle waits.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread::ThreadId;
use std::time::Duration;

use rune_core::sync::{Condvar, Mutex};
use rune_core::time::Instant;
use rune_objc::autoreleasepool;
use rune_objc::metal::MTLCommandBuffer;

use crate::retire::{CallbackRetireGuard, CallbackRetireTracker};

use super::BufferMapCallback;
use super::super::device::Lost;
use super::super::trim::{IDLE_QUEUE_SHRINK_CAP, TRIM_PENDING_NONE, TRIM_PENDING_REST};
use super::super::{Obj, Shared};
use super::{Callback, Keep, Pending, SPARE_KEEPS, State, TextureUses, completed, failed};

const CB_POLL_INITIAL: Duration = Duration::from_micros(50);
const CB_POLL_MAX: Duration = Duration::from_millis(1);

static SHARED_TEXTURE_WAITS: AtomicU64 = AtomicU64::new(0);

pub(in super::super) fn shared_texture_waits() -> u64 {
    SHARED_TEXTURE_WAITS.load(Ordering::Relaxed)
}

fn remaining_until(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(rune_core::time::now())
        .filter(|rem| !rem.is_zero())
}

fn poll_until(mut ready: impl FnMut() -> bool, deadline: Instant) -> bool {
    let mut sleep_for = CB_POLL_INITIAL;
    while !ready() {
        let Some(rem) = remaining_until(deadline) else {
            return false;
        };
        std::thread::sleep(rem.min(sleep_for));
        sleep_for = sleep_for.saturating_mul(2).min(CB_POLL_MAX);
    }
    true
}

/// Borrowed callback-dispatch fields of [`State`], allowing unit tests to exercise concurrent
/// dispatch without unrelated fields holding non-`Send` Objective-C pointers.
struct DispatchView<'a> {
    retired: u64,
    callbacks: &'a mut VecDeque<(u64, Callback)>,
    running: &'a mut usize,
    dispatch: &'a mut Option<(ThreadId, u64)>,
}

trait DispatchState {
    fn dispatch_view(&mut self) -> DispatchView<'_>;
}

impl DispatchState for State {
    fn dispatch_view(&mut self) -> DispatchView<'_> {
        DispatchView {
            retired: self.retired,
            callbacks: &mut self.callbacks,
            running: &mut self.running,
            dispatch: &mut self.dispatch,
        }
    }
}

/// Wakes lower-serial waiters when an active dispatch turn steps off a higher-serial callback
/// (onto a prepended priority-0 device-lost callback, or on exit/unwind), so they re-check and
/// wait on their own `target` in [`CallbackRetireTracker`] rather than the higher serial.
///
/// Lock ordering: `state` -> `seq` (strict leaf lock).
struct DispatchStep {
    waiters: AtomicUsize,
    seq: Mutex<u64>,
    cv: Condvar,
}

static DISPATCH_STEP: DispatchStep = DispatchStep {
    waiters: AtomicUsize::new(0),
    seq: Mutex::new(0),
    cv: Condvar::new(),
};

struct StepWaiter {
    seq: u64,
}

impl DispatchStep {
    /// Registers interest in the next dispatch transition while the caller holds `state`.
    fn begin_wait(&self) -> StepWaiter {
        self.waiters.fetch_add(1, Ordering::Relaxed);
        let seq = *self.seq.lock();
        StepWaiter { seq }
    }

    /// Signals active [`StepWaiter`]s while the caller holds `state`.
    fn notify(&self) {
        if self.waiters.load(Ordering::Relaxed) == 0 {
            return;
        }
        let mut seq = self.seq.lock();
        *seq = seq.wrapping_add(1);
        drop(seq);
        self.cv.notify_all();
    }
}

impl StepWaiter {
    fn wait(self, deadline: Option<Instant>) -> bool {
        let mut seq = DISPATCH_STEP.seq.lock();
        while *seq == self.seq {
            match deadline {
                None => seq = DISPATCH_STEP.cv.wait(seq),
                Some(end) => {
                    let Some(rem) = remaining_until(end) else {
                        return false;
                    };
                    let (next, res) = DISPATCH_STEP.cv.wait_timeout(seq, rem);
                    seq = next;
                    if res.timed_out() {
                        return *seq != self.seq;
                    }
                }
            }
        }
        true
    }
}

impl Drop for StepWaiter {
    fn drop(&mut self) {
        DISPATCH_STEP.waiters.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Tracks the active single-threaded callback dispatch turn so `State::dispatch`, `State::running`,
/// and the [`CallbackRetireTracker`] entry always clear cleanly on return or unwind.
///
/// Lock ordering: `state` -> `lost` / `tracker` / `DISPATCH_STEP.seq` (leaf locks). `retire` drops
/// strictly after releasing `state` so waking waiters observe the updated `State` immediately.
struct DispatchGuard<'a, S: DispatchState> {
    state: &'a Mutex<S>,
    active: bool,
    retire: Option<(u64, CallbackRetireGuard<'a>)>,
}

impl<'a, S: DispatchState> DispatchGuard<'a, S> {
    /// Installs or updates the tracker guard while holding `state`, avoiding any window where
    /// `State::dispatch` is set without a matching active entry covering `serial`.
    fn track(&mut self, tracker: &'a CallbackRetireTracker, serial: u64) {
        match &mut self.retire {
            Some((cur, guard)) if serial > *cur => {
                guard.advance_min_serial(serial);
                *cur = serial;
            }
            Some((cur, _)) if serial == *cur => {}
            slot => {
                // `record_lost` can prepend priority-0 callbacks while a higher-serial callback
                // is running; register the lower serial before dropping the previous guard so
                // concurrent waiters never observe an empty tracker between them.
                let next = tracker.begin(serial);
                let prev = slot.replace((serial, next));
                drop(prev);
            }
        }
    }
}

impl<S: DispatchState> Drop for DispatchGuard<'_, S> {
    fn drop(&mut self) {
        if self.active {
            let mut st = self.state.lock();
            let view = st.dispatch_view();
            debug_assert!(*view.running > 0);
            debug_assert!(view.dispatch.is_some());
            *view.running = view.running.saturating_sub(1);
            *view.dispatch = None;
            DISPATCH_STEP.notify();
        }
        // `self.retire` drops after `drop` returns, once `st` is unlocked.
    }
}

/// Drains currently ready callbacks in order, outside `state`, on one thread at a time. When
/// `up_to` is `Some(max)`, stops once the front callback serial exceeds `max`, leaving
/// higher-serial callbacks queued for their own waiters or `PollType::Poll`.
///
/// Claiming and releasing `State::dispatch` under `state` atomically with inspecting `callbacks`
/// ensures a callback pushed or retired while another thread is finishing its loop is never
/// stranded.
fn dispatch_ready<S: DispatchState>(
    state: &Mutex<S>,
    lost: &Mutex<Lost>,
    tracker: &CallbackRetireTracker,
    up_to: Option<u64>,
) {
    let me = std::thread::current().id();
    let mut guard = DispatchGuard {
        state,
        active: false,
        retire: None,
    };
    loop {
        let next = {
            let mut st = state.lock();
            let view = st.dispatch_view();
            if !guard.active && view.dispatch.is_some() {
                return;
            }
            let is_lost = lost.lock().message.is_some();
            let ready = view.callbacks.front().is_some_and(|(at, _)| {
                (is_lost || *at <= view.retired) && up_to.is_none_or(|max| *at <= max)
            });
            if ready && let Some((at, callback)) = view.callbacks.pop_front() {
                if !guard.active {
                    *view.running += 1;
                    guard.active = true;
                }
                let prev = view.dispatch.replace((me, at));
                guard.track(tracker, at);
                if prev.is_some() {
                    DISPATCH_STEP.notify();
                }
                Some((callback, is_lost))
            } else {
                if guard.active {
                    debug_assert!(*view.running > 0);
                    *view.running = view.running.saturating_sub(1);
                    *view.dispatch = None;
                    guard.active = false;
                    DISPATCH_STEP.notify();
                }
                None
            }
        };
        let Some((callback, is_lost)) = next else {
            // `guard` drops here with `active == false`, releasing `retire` after `state` is
            // unlocked so waiters immediately observe cleared `State::dispatch` and `running`.
            break;
        };
        match callback {
            Callback::Map(f) => f(if is_lost {
                Err(crate::types::BufferAsyncError)
            } else {
                Ok(())
            }),
            Callback::Done(f) => f(),
            Callback::Lost(f, reason, message) => f(reason, message),
        }
    }
}

enum CallbackWait {
    Tracker(u64),
    Step(StepWaiter),
    Drain,
}

/// Waits until no callback through `target` is still executing on another thread (or queued ready
/// behind an in-flight dispatch turn or a panicked dispatcher), returning `false` on timeout.
fn wait_callbacks_through<S: DispatchState>(
    state: &Mutex<S>,
    lost: &Mutex<Lost>,
    tracker: &CallbackRetireTracker,
    target: u64,
    deadline: Option<Instant>,
) -> bool {
    let me = std::thread::current().id();
    loop {
        let action = {
            let mut st = state.lock();
            let view = st.dispatch_view();
            let is_lost = lost.lock().message.is_some();
            let has_ready = view
                .callbacks
                .front()
                .is_some_and(|(at, _)| (is_lost || *at <= view.retired) && *at <= target);
            match *view.dispatch {
                Some((owner, _)) if owner == me => return true,
                Some((_, serial)) if serial <= target => CallbackWait::Tracker(target),
                // A priority-0 device-lost callback can sit behind a higher-serial callback
                // already running. Wait only for this single callback step to finish or unwind so
                // we re-check and wait on `target` instead of blocking on later higher-serial
                // callbacks.
                Some(_) if has_ready => {
                    if deadline.is_some_and(|end| remaining_until(end).is_none()) {
                        return false;
                    }
                    CallbackWait::Step(DISPATCH_STEP.begin_wait())
                }
                Some(_) => return true,
                None if has_ready => CallbackWait::Drain,
                None => return true,
            }
        };
        match action {
            CallbackWait::Tracker(serial) => {
                if !tracker.wait(serial, deadline) {
                    return false;
                }
            }
            CallbackWait::Step(waiter) => {
                if !waiter.wait(deadline) {
                    return false;
                }
            }
            CallbackWait::Drain => {
                // No thread owns dispatch (for example, after a prior dispatcher panicked
                // mid-batch); drain ready callbacks through `target` only so higher-serial
                // callbacks stay queued for their own waiters or `PollType::Poll`.
                dispatch_ready(state, lost, tracker, Some(target));
            }
        }
    }
}

impl Shared {
    /// `callback` once the work submitted so far finished; at once (in order) on a lost device.
    pub(in super::super) fn after(&self, callback: Callback) {
        let lost = {
            let mut st = self.lock();
            let at = st.last;
            st.callbacks.push_back((at, callback));
            self.lost.lock().message.is_some()
        };
        if lost {
            self.dispatch();
        }
    }

    pub(in super::super) fn map_after_work(&self, callback: BufferMapCallback) {
        self.after(Callback::Map(callback));
    }

    /// Releases what completed command buffers used and runs the callbacks waiting on them.
    /// One at a time, outside the lock: callbacks may call back into the device. Returns the
    /// value it retired up to.
    pub(in super::super) fn retire(&self) -> u64 {
        self.retire_inner(false, true)
    }

    /// Releases what completed command buffers used, as `retire` does, but leaves the callbacks
    /// waiting on them queued for the next `Device::poll` or `Queue::submit`: for writes
    /// (`Queue::write_buffer`, `Queue::write_texture`, `Staging`'s in-place writers) that only
    /// need completed buffers' keep lists gone, whose caller may hold a lock a callback takes.
    pub(in super::super) fn reap(&self) -> u64 {
        self.retire_inner(false, false)
    }

    /// Waits for committed command buffers referencing `uses` to complete, then reaps them without
    /// running callbacks so an Apple Silicon shared texture can be updated via `replaceRegion`
    /// without opening a `MTLBlitCommandEncoder`.
    ///
    /// Returns `false` immediately without waiting when any reference is held outside submitted
    /// work (an open encoder, finished-unsubmitted command buffer, or queued `Uploads` blit).
    pub(in super::super) fn wait_texture_idle(&self, uses: &Arc<TextureUses>) -> bool {
        if uses.active() == 0 {
            return true;
        }
        self.reap();
        if uses.active() == 0 {
            return true;
        }
        let target = {
            let mut st = self.lock();
            let total = uses.active();
            if total == 0 {
                return true;
            }
            let in_retire: usize = st
                .retire
                .iter()
                .map(|p| p.keep.texture_use_count(uses))
                .sum();
            let in_held: usize = st
                .held
                .as_ref()
                .map_or(0, |h| h.keep.texture_use_count(uses));
            let submitted = in_retire + in_held;
            if submitted == 0 || total > submitted {
                return false;
            }
            // Refuse to block when any pending or held buffer up to `target` waits on an
            // external `MTLEvent`: its signaler may live on another queue or API, so blocking
            // here could stall unboundedly; fall back to staging instead.
            if in_held > 0 {
                let Some(held) = st.held.as_ref() else {
                    return false;
                };
                if held.has_external_wait
                    || st
                        .retire
                        .iter()
                        .any(|p| p.has_external_wait && !completed(&p.cb))
                {
                    return false;
                }
                let value = held.value;
                self.flush_held(&mut st);
                value
            } else {
                let Some(value) = st
                    .retire
                    .iter()
                    .rev()
                    .find(|p| p.keep.uses_texture(uses))
                    .map(|p| p.value)
                else {
                    return false;
                };
                if st
                    .retire
                    .iter()
                    .any(|p| p.value <= value && p.has_external_wait && !completed(&p.cb))
                {
                    return false;
                }
                value
            }
        };
        SHARED_TEXTURE_WAITS.fetch_add(1, Ordering::Relaxed);
        self.wait_cbs_through(target);
        self.retire_inner(true, false);
        uses.active() == 0
    }

    /// The front command buffer, taken off once complete (`check_unsignaled`: see
    /// `retire_inner`). One that failed loses the device under the same lock where the retired
    /// value moves past it: no one sees the work retired before the loss, and the loss's callback
    /// goes first in line.
    fn pop_completed(&self, st: &mut State, signaled: u64) -> Option<Pending> {
        if !st
            .retire
            .front()
            .is_some_and(|p| p.value <= signaled && completed(&p.cb))
        {
            return None;
        }
        let p = st.retire.pop_front()?;
        if let Some(message) = failed(&p.cb) {
            self.record_lost(st, crate::types::DeviceLostReason::Unknown, message);
        }
        st.retired = st.retired.max(p.value);
        Some(p)
    }

    /// Retires completed command buffers from the front of `st.retire`. When `check_unsignaled`
    /// is false, skips `cb.status()` on command buffers whose shared-event value has not yet
    /// signaled (a command buffer cannot complete before its signal); after `waitUntilCompleted`
    /// it checks every entry so an errored buffer that skipped its signal still retires. Runs the
    /// callbacks retired work owes only when `run_callbacks` (`reap` leaves them queued).
    pub(super) fn retire_inner(&self, check_unsignaled: bool, run_callbacks: bool) -> u64 {
        let done = self.retire_completed(check_unsignaled, true).map_or(0, |(retired, _)| retired);
        if run_callbacks {
            self.dispatch();
        }
        done
    }

    /// Non-blockingly reaps completed command buffers without running callbacks. Returns `Some`
    /// with the observed `State::last` once drained, or `None` if `Shared::state` was contended.
    pub(in super::super) fn try_reap(&self) -> Option<u64> {
        self.retire_completed(false, false).map(|(_, last)| last)
    }

    fn retire_completed(&self, check_unsignaled: bool, blocking: bool) -> Option<(u64, u64)> {
        let signaled = if check_unsignaled {
            u64::MAX
        } else {
            self.event.signaled_value()
        };
        // Declare `reap_guard` before `emptied` so an unwind drops `emptied` before
        // `reap_in_flight` decrements (without running `finish_pending_trim` while unwinding).
        let mut reap_guard = None;
        let mut emptied: Option<Keep> = None;
        let result = loop {
            let pending = {
                let mut st = if blocking {
                    self.lock()
                } else if let Some(st) = self.state.try_lock() {
                    st
                } else {
                    break None;
                };
                if let Some(keep) = emptied.take()
                    && st.spare.len() < SPARE_KEEPS
                {
                    st.spare.push(keep);
                }
                match self.pop_completed(&mut st, signaled) {
                    Some(p) => {
                        if reap_guard.is_none() {
                            reap_guard = Some(self.trim.begin_reap());
                        }
                        p
                    }
                    None => break Some((st.retired, st.last)),
                }
            };
            let Pending {
                cb,
                mut keep,
                drawable,
                ..
            } = pending;
            // Drop the completed command buffer before any object it referenced without retaining,
            // draining Objective-C autoreleases promptly on headless and worker threads.
            autoreleasepool(|| {
                drop(cb);
                drop(drawable);
                keep.clear_for_reuse_with_pool(Some(&self.pool));
            });
            if keep.capacity() > 0 {
                emptied = Some(keep);
            }
        };
        drop(emptied);
        if let Some((retired, _)) = result {
            self.trim.upload_ring.retire_completed(retired, blocking);
        }
        if let Some(guard) = reap_guard {
            self.finish_reap(guard);
        }
        result
    }

    /// Checks queue emptiness under `state.try_lock()` and consumes any armed deferred trim whose
    /// target serial has retired. Returns `(mode, last, dropped_keeps)` so the caller drops
    /// `dropped_keeps` outside `state` inside an autoreleasepool.
    pub(in super::super) fn take_idle_pending_trim(&self) -> Option<(u8, u64, Vec<Keep>)> {
        if !self.trim.pending.is_armed_seq_cst() {
            return None;
        }
        let mut st = self.state.try_lock()?;
        if self.trim.active_reaps() != 0
            || self.recording.load(Ordering::Acquire) != 0
            || !st.queue_empty()
            || st.clears.is_some()
            || st.uploads.is_some()
        {
            return None;
        }
        let last = st.last;
        let mode = self.trim.pending.take(st.retired, last);
        if mode == TRIM_PENDING_NONE {
            return None;
        }
        let dropped_keeps = if mode >= TRIM_PENDING_REST {
            std::mem::take(&mut st.spare)
        } else {
            Vec::new()
        };
        if st.retire.capacity() > IDLE_QUEUE_SHRINK_CAP {
            st.retire.shrink_to_fit();
        }
        if st.callbacks.capacity() > IDLE_QUEUE_SHRINK_CAP {
            st.callbacks.shrink_to_fit();
        }
        if st.frames.is_empty() && st.frames.capacity() > IDLE_QUEUE_SHRINK_CAP {
            st.frames.shrink_to_fit();
        }
        Some((mode, last, dropped_keeps))
    }

    /// Reaps completed command buffers without running callbacks when at least one pending buffer
    /// through `target` has already reached `Completed` or `Error` (for example an errored buffer
    /// that skipped its shared-event signal).
    pub(super) fn reap_if_any_completed_through(&self, target: u64) -> bool {
        let any_done = {
            let st = self.lock();
            st.retire
                .iter()
                .any(|p| p.value <= target && completed(&p.cb))
        };
        if any_done {
            self.retire_inner(true, false);
        }
        any_done
    }

    /// Runs the callbacks retired work owes, in order, outside the state lock (they may call back
    /// into the device), on one thread at a time: one that finds another (or itself, from a
    /// callback) running them leaves them to it, which runs what retires meanwhile too. On a lost
    /// device every one runs, as WebGPU's "lose the device" completes what waits on it: work-done
    /// callbacks as done, mappings failing (their data can't be right).
    pub(in super::super) fn dispatch(&self) {
        dispatch_ready(&self.state, &self.lost, &self.callback_retires, None);
    }

    fn wait_callbacks_through(&self, target: u64, deadline: Option<Instant>) -> bool {
        wait_callbacks_through(&self.state, &self.lost, &self.callback_retires, target, deadline)
    }

    fn finish_wait(&self, force_idle: bool) -> crate::types::PollStatus {
        self.trim_spares_guarded(force_idle, force_idle);
        if force_idle {
            self.trim_submit_pool();
        }
        let empty = self.lock().queue_empty();
        if empty {
            self.finish_pending_trim();
            crate::types::PollStatus::QueueEmpty
        } else {
            crate::types::PollStatus::WaitSucceeded
        }
    }

    pub(in super::super) fn poll(
        &self,
        poll: crate::types::PollType<u64>,
    ) -> Result<crate::types::PollStatus, crate::types::PollError> {
        let crate::types::PollType::Wait {
            submission_index,
            timeout,
        } = poll
        else {
            // Empty only as of the value retire ran callbacks up to: work finishing after it
            // still has callbacks to run, so the caller polls again.
            let done = self.retire();
            self.trim_spares_guarded(false, false);
            let idle = {
                let st = self.lock();
                done >= st.last && st.queue_empty()
            };
            if idle {
                self.finish_pending_trim();
            }
            return Ok(if idle {
                crate::types::PollStatus::QueueEmpty
            } else {
                crate::types::PollStatus::Poll
            });
        };
        let last = {
            let mut st = self.lock();
            self.flush_held(&mut st);
            st.last
        };
        let target = submission_index.unwrap_or(last);
        if target > last {
            return Err(crate::types::PollError::WrongSubmissionIndex(target, last));
        }
        let deadline = timeout.and_then(|d| rune_core::time::now().checked_add(d));
        if let Some(t) = timeout {
            if t.is_zero() {
                let done = self.retire();
                if done < target || !self.wait_callbacks_through(target, deadline) {
                    self.trim_spares_guarded(false, false);
                    return Err(crate::types::PollError::Timeout);
                }
                return Ok(self.finish_wait(submission_index.is_none()));
            }
            let ms = u64::try_from(t.as_millis()).unwrap_or(u64::MAX).max(1);
            if self.event.signaled_value() < target
                && !self.event.wait_until_signaled_value(target, ms)
            {
                return Err(crate::types::PollError::Timeout);
            }
        }
        // Wait until Metal marks every command buffer through `target` completed: the shared event
        // signals on the GPU before Metal finishes completing the command buffer, so retiring or
        // dropping resources on the event alone frees them while the command buffer still tracks them.
        if !self.wait_cbs_through_until(target, deadline) {
            self.trim_spares_guarded(false, false);
            return Err(crate::types::PollError::Timeout);
        }
        self.retire_inner(true, true);
        if !self.wait_callbacks_through(target, deadline) {
            self.trim_spares_guarded(false, false);
            return Err(crate::types::PollError::Timeout);
        }
        Ok(self.finish_wait(submission_index.is_none()))
    }

    /// Waits until Metal marks every pending command buffer through `target` completed.
    pub(super) fn wait_cbs_through(&self, target: u64) {
        let _ = self.wait_cbs_through_until(target, None);
    }

    /// Waits until Metal marks every pending command buffer through `target` completed, returning
    /// `false` if `deadline` expires first.
    fn wait_cbs_through_until(&self, target: u64, deadline: Option<Instant>) -> bool {
        loop {
            let cb = {
                let st = self.lock();
                st.retire
                    .iter()
                    .find(|p| p.value <= target && !completed(&p.cb))
                    .map(|p| p.cb.clone())
            };
            let Some(cb) = cb else {
                return true;
            };
            let Some(end) = deadline else {
                #[allow(unsafe_code)]
                // SAFETY: Every command buffer in `st.retire` was already committed by `commit_pending`.
                unsafe {
                    cb.wait_until_completed();
                }
                continue;
            };
            // `MTLCommandBuffer` has no timed wait and rejects `addCompletedHandler:` after
            // commit; poll `status()` in short bounded slices until `cb` completes or `end`
            // expires.
            if !poll_until(|| completed(&cb), end) {
                return false;
            }
        }
    }

    /// Takes the front command buffer off if complete, as one thread's retire does, and nothing
    /// more (no callbacks): for tests.
    #[cfg(test)]
    pub(in super::super) fn retire_one(&self) -> bool {
        let mut st = self.lock();
        self.pop_completed(&mut st, u64::MAX).is_some()
    }

    /// Pending command buffers waiting for completion, for tests.
    pub(in super::super) fn pending_cbs(&self) -> Vec<(u64, Obj<MTLCommandBuffer>)> {
        self.lock()
            .retire
            .iter()
            .map(|p| (p.value, p.cb.clone()))
            .collect()
    }
}

#[cfg(test)]
#[path = "retire_tests.rs"]
mod tests;

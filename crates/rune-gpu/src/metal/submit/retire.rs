//! Command-buffer retirement, ordered callback dispatch, `Device::poll`, and shared-texture
//! idle waits.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::sync::Mutex;
use rune_core::time::Instant;
use rune_objc::metal::MTLCommandBuffer;

use crate::retire::{CallbackRetireGuard, CallbackRetireTracker};

use super::BufferMapCallback;
use super::super::device::Lost;
use super::super::{Obj, Shared};
use super::{Callback, Keep, Pending, SPARE_KEEPS, State, TextureUses, completed, failed};

static SHARED_TEXTURE_WAITS: AtomicU64 = AtomicU64::new(0);

pub(in super::super) fn shared_texture_waits() -> u64 {
    SHARED_TEXTURE_WAITS.load(Ordering::Relaxed)
}

/// Tracks the active single-threaded callback dispatch turn so `State::dispatch`, `State::running`,
/// and the [`CallbackRetireTracker`] entry always clear cleanly on return or unwind.
///
/// Lock ordering: `state` -> `lost` / `tracker` (internal). `retire` drops strictly after
/// releasing `state` so waking waiters observe the updated `State` immediately.
struct DispatchGuard<'a> {
    state: &'a Mutex<State>,
    active: bool,
    retire: Option<(u64, CallbackRetireGuard<'a>)>,
}

impl<'a> DispatchGuard<'a> {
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

impl Drop for DispatchGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut st = self.state.lock();
            debug_assert!(st.running > 0);
            debug_assert!(st.dispatch.is_some());
            st.running = st.running.saturating_sub(1);
            st.dispatch = None;
        }
        // `self.retire` drops after `drop` returns, once `st` is unlocked.
    }
}

/// Drains all currently ready callbacks in order, outside `state`, on one thread at a time.
///
/// Claiming and releasing `State::dispatch` under `state` atomically with inspecting `callbacks`
/// ensures a callback pushed or retired while another thread is finishing its loop is never
/// stranded.
fn dispatch_ready(state: &Mutex<State>, lost: &Mutex<Lost>, tracker: &CallbackRetireTracker) {
    let me = std::thread::current().id();
    let mut guard = DispatchGuard {
        state,
        active: false,
        retire: None,
    };
    loop {
        let next = {
            let mut st = state.lock();
            if !guard.active && st.dispatch.is_some() {
                return;
            }
            let is_lost = lost.lock().message.is_some();
            let ready = st
                .callbacks
                .front()
                .is_some_and(|(at, _)| is_lost || *at <= st.retired);
            if ready && let Some((at, callback)) = st.callbacks.pop_front() {
                if !guard.active {
                    st.running += 1;
                    guard.active = true;
                }
                st.dispatch = Some((me, at));
                guard.track(tracker, at);
                Some((callback, is_lost))
            } else {
                if guard.active {
                    debug_assert!(st.running > 0);
                    st.running = st.running.saturating_sub(1);
                    st.dispatch = None;
                    guard.active = false;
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

/// Waits until no callback through `target` is still executing on another thread (or queued ready
/// behind an in-flight dispatch turn or a panicked dispatcher), returning `false` on timeout.
fn wait_callbacks_through(
    state: &Mutex<State>,
    lost: &Mutex<Lost>,
    tracker: &CallbackRetireTracker,
    target: u64,
    deadline: Option<Instant>,
) -> bool {
    let me = std::thread::current().id();
    loop {
        let wait_serial = {
            let st = state.lock();
            let is_lost = lost.lock().message.is_some();
            let has_ready = st
                .callbacks
                .front()
                .is_some_and(|(at, _)| (is_lost || *at <= st.retired) && *at <= target);
            match st.dispatch {
                Some((owner, _)) if owner == me => return true,
                Some((_, serial)) if serial <= target => Some(target),
                // A priority-0 device-lost callback can sit behind a higher-serial callback
                // already running; wait for that turn to advance or finish so it can drain.
                Some((_, serial)) if has_ready => Some(serial),
                Some(_) => return true,
                None if has_ready => None,
                None => return true,
            }
        };
        match wait_serial {
            Some(serial) => {
                if !tracker.wait(serial, deadline) {
                    return false;
                }
            }
            None => {
                // No thread owns dispatch (for example, after a prior dispatcher panicked
                // mid-batch); drain ready callbacks before re-checking.
                dispatch_ready(state, lost, tracker);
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
        let signaled = if check_unsignaled {
            u64::MAX
        } else {
            self.event.signaled_value()
        };
        let mut emptied: Option<Keep> = None;
        let done = loop {
            let pending = {
                let mut st = self.lock();
                if let Some(keep) = emptied.take()
                    && st.spare.len() < SPARE_KEEPS
                {
                    st.spare.push(keep);
                }
                match self.pop_completed(&mut st, signaled) {
                    Some(p) => p,
                    None => break st.retired,
                }
            };
            let Pending {
                cb,
                mut keep,
                drawable,
                ..
            } = pending;
            // Drop the completed command buffer before any object it referenced without retaining.
            drop(cb);
            drop(drawable);
            keep.clear_for_reuse_with_pool(Some(&self.pool));
            if keep.capacity() > 0 {
                emptied = Some(keep);
            }
        };
        if run_callbacks {
            self.dispatch();
        }
        done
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
        dispatch_ready(&self.state, &self.lost, &self.callback_retires);
    }

    fn wait_callbacks_through(&self, target: u64, deadline: Option<Instant>) -> bool {
        wait_callbacks_through(&self.state, &self.lost, &self.callback_retires, target, deadline)
    }

    fn finish_wait(&self, force_idle: bool) -> crate::types::PollStatus {
        self.trim_spares(force_idle);
        if force_idle {
            self.trim_submit_pool();
        }
        let st = self.lock();
        if st.queue_empty() {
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
            self.trim_spares(false);
            let st = self.lock();
            let idle = done >= st.last && st.queue_empty();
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
                    self.trim_spares(false);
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
        self.wait_cbs_through(target);
        self.retire_inner(true, true);
        if !self.wait_callbacks_through(target, deadline) {
            self.trim_spares(false);
            return Err(crate::types::PollError::Timeout);
        }
        Ok(self.finish_wait(submission_index.is_none()))
    }

    /// Waits until Metal marks every pending command buffer through `target` completed.
    pub(super) fn wait_cbs_through(&self, target: u64) {
        loop {
            let cb = {
                let st = self.lock();
                st.retire
                    .iter()
                    .find(|p| p.value <= target && !completed(&p.cb))
                    .map(|p| p.cb.clone())
            };
            let Some(cb) = cb else {
                break;
            };
            cb.wait_until_completed();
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

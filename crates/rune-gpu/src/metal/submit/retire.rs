//! Command-buffer retirement, ordered callback dispatch, `Device::poll`, and shared-texture
//! idle waits.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::rc::autoreleasepool;
use objc2_metal::{MTLCommandBuffer, MTLSharedEvent};
use wgpu::custom::BufferMapCallback;

#[cfg(test)]
use super::super::Obj;
use super::super::Shared;
use super::{Callback, Keep, Pending, SPARE_KEEPS, State, completed, failed};

/// Clears `State::running` and `State::dispatching` if a dispatched callback unwinds.
struct DispatchGuard<'a> {
    shared: &'a Shared,
    active: bool,
}

impl Drop for DispatchGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let notify = {
                let mut st = self.shared.lock();
                debug_assert!(st.running > 0);
                st.running -= 1;
                st.dispatching = None;
                st.dispatch_waiters > 0
            };
            if notify {
                self.shared.dispatch_done.notify_all();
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
    pub(in super::super) fn wait_texture_idle(&self, uses: &Arc<AtomicUsize>) -> bool {
        if uses.load(Ordering::Acquire) == 0 {
            return true;
        }
        self.reap();
        if uses.load(Ordering::Acquire) == 0 {
            return true;
        }
        let target = {
            let mut st = self.lock();
            let total = uses.load(Ordering::Acquire);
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
        self.wait_cbs_through(target);
        self.retire_inner(true, false);
        uses.load(Ordering::Acquire) == 0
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
            self.record_lost(st, wgpu::DeviceLostReason::Unknown, message);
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
            self.event.signaledValue()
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
            // Worker threads may have no outer Objective-C autorelease pool.
            autoreleasepool(|_| {
                drop(cb);
                drop(drawable);
                keep.clear_for_reuse();
            });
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
        let mut current = {
            let mut st = self.lock();
            if st.dispatching.is_some() {
                return;
            }
            let Some(next) = self.pop_ready_callback(&mut st) else {
                return;
            };
            st.dispatching = Some(std::thread::current().id());
            st.running += 1;
            next
        };
        let mut guard = DispatchGuard {
            shared: self,
            active: true,
        };
        loop {
            let (callback, lost) = current;
            autoreleasepool(|_| match callback {
                Callback::Map(f) => f(if lost {
                    Err(wgpu::BufferAsyncError)
                } else {
                    Ok(())
                }),
                Callback::Done(f) => f(),
                Callback::BlasCompact(blas, generation, f) => {
                    super::super::ray_query::finish_prepare_compact(&blas, generation, lost, f)
                }
                Callback::Lost(f, reason, message) => f(reason, message),
            });
            let mut st = self.lock();
            if let Some(next) = self.pop_ready_callback(&mut st) {
                current = next;
            } else {
                // Clear `dispatching` under the same lock that saw no ready callback so a
                // concurrent `retire`, `after`, or `mark_lost` cannot strand a new callback.
                debug_assert!(st.running > 0);
                st.running -= 1;
                st.dispatching = None;
                let notify = st.dispatch_waiters > 0;
                guard.active = false;
                drop(st);
                if notify {
                    self.dispatch_done.notify_all();
                }
                break;
            }
        }
    }

    fn pop_ready_callback(&self, st: &mut State) -> Option<(Callback, bool)> {
        let (retired, lost) = (st.retired, self.lost.lock().message.is_some());
        if st
            .callbacks
            .front()
            .is_some_and(|(at, _)| lost || *at <= retired)
        {
            st.callbacks.pop_front().map(|(_, cb)| (cb, lost))
        } else {
            None
        }
    }

    /// Waits for another thread's active `dispatch` loop to drain queued callbacks at or before
    /// `target` (or all queued callbacks on a lost device), skipping reentrant calls from the
    /// dispatching thread itself. Does not block solely on an already-popped callback when no
    /// further callback `<= target` is queued, preserving
    /// `poll_is_not_queue_empty_while_another_thread_runs_a_callback`.
    fn wait_queued_callbacks_through(
        &self,
        target: u64,
        deadline: Option<rune_core::time::Instant>,
    ) {
        let me = std::thread::current().id();
        loop {
            let mut st = self.lock();
            let lost = self.lost.lock().message.is_some();
            let queued = st
                .callbacks
                .front()
                .is_some_and(|(at, _)| lost || (*at <= target && *at <= st.retired));
            if !queued {
                return;
            }
            match st.dispatching {
                Some(owner) if owner == me => return,
                None => {
                    drop(st);
                    self.dispatch();
                    continue;
                }
                Some(_) => {}
            }
            st.dispatch_waiters += 1;
            let timed_out = if let Some(end) = deadline {
                let now = rune_core::time::now();
                if now >= end {
                    st.dispatch_waiters -= 1;
                    return;
                }
                let (guard, res) = self
                    .dispatch_done
                    .wait_timeout(st, end.saturating_duration_since(now))
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st = guard;
                res.timed_out()
            } else {
                st = self
                    .dispatch_done
                    .wait(st)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                false
            };
            st.dispatch_waiters -= 1;
            if timed_out {
                return;
            }
        }
    }

    pub(in super::super) fn poll(
        &self,
        poll: wgpu::wgt::PollType<u64>,
    ) -> Result<wgpu::PollStatus, wgpu::PollError> {
        let wgpu::wgt::PollType::Wait {
            submission_index,
            timeout,
        } = poll
        else {
            // Check unsignaled front buffers too (O(1) `status()` read) so an errored command
            // buffer that skipped its `MTLSharedEvent` signal still retires and fires
            // `Callback::Lost`. Empty only as of the value retire ran callbacks up to.
            let done = self.retire_inner(true, true);
            self.trim_spares(false);
            let st = self.lock();
            let idle = done >= st.last && st.queue_empty();
            return Ok(if idle {
                wgpu::PollStatus::QueueEmpty
            } else {
                wgpu::PollStatus::Poll
            });
        };
        let last = {
            let mut st = self.lock();
            self.flush_held(&mut st);
            st.last
        };
        let target = submission_index.unwrap_or(last);
        if target > last {
            return Err(wgpu::PollError::WrongSubmissionIndex(target, last));
        }
        let mut deadline = None;
        if let Some(t) = timeout {
            if t.is_zero() {
                let done = self.retire_inner(true, true);
                if done < target {
                    self.trim_spares(false);
                    return Err(wgpu::PollError::Timeout);
                }
                self.trim_spares(submission_index.is_none());
                let st = self.lock();
                return Ok(if st.queue_empty() {
                    wgpu::PollStatus::QueueEmpty
                } else {
                    wgpu::PollStatus::WaitSucceeded
                });
            }
            const POLL_WAIT_SLICE_MS: u64 = 50;
            deadline = rune_core::time::now().checked_add(t);
            let mut remaining = t;
            while self.event.signaledValue() < target {
                let slice_ms = u64::try_from(remaining.as_millis())
                    .unwrap_or(u64::MAX)
                    .clamp(1, POLL_WAIT_SLICE_MS);
                if self
                    .event
                    .waitUntilSignaledValue_timeoutMS(target, slice_ms)
                {
                    break;
                }
                // An errored command buffer can skip its shared-event signal; retire it so
                // `Callback::Lost` runs and a finished `target` succeeds instead of timing out.
                let done = self.retire_inner(true, true);
                if done >= target {
                    break;
                }
                match deadline {
                    Some(end) => {
                        let now = rune_core::time::now();
                        if now >= end {
                            self.trim_spares(false);
                            return Err(wgpu::PollError::Timeout);
                        }
                        remaining = end.saturating_duration_since(now);
                    }
                    None => remaining = std::time::Duration::from_millis(POLL_WAIT_SLICE_MS),
                }
            }
        }
        // Wait until Metal marks every command buffer through `target` completed: the shared event
        // signals on the GPU before Metal finishes completing the command buffer, so retiring or
        // dropping resources on the event alone frees them while the command buffer still tracks them.
        self.wait_cbs_through(target);
        self.retire_inner(true, true);
        self.wait_queued_callbacks_through(target, deadline);
        self.trim_spares(submission_index.is_none());
        let st = self.lock();
        Ok(if st.queue_empty() {
            wgpu::PollStatus::QueueEmpty
        } else {
            wgpu::PollStatus::WaitSucceeded
        })
    }

    /// Arms the currently held (uncommitted) frame command buffer to retire itself via
    /// `addCompletedHandler` once `Queue::present` (or `flush_held`) commits it and the GPU
    /// finishes, avoiding wakes or polling before `st.held` commits.
    ///
    /// Returns `true` when `st.held` is armed (calling `fallback_wake` only if an earlier buffer
    /// is still running when `held` completes or a callback unwinds) or when no committed work or
    /// undispatched ready callback remains. Returns `false` when already-committed work is pending
    /// with no held buffer, so the caller should wake its waiter thread.
    #[allow(unsafe_code)]
    pub(in super::super) fn arm_retire_when_done(
        self: &Arc<Self>,
        fallback_wake: &Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        let mut st = self.lock();
        if let Some(held) = st.held.as_mut() {
            if !held.retire_armed {
                held.retire_armed = true;
                let value = held.value;
                let weak = Arc::downgrade(self);
                let fallback = Arc::clone(fallback_wake);
                let block = block2::RcBlock::new(
                    move |_cb: std::ptr::NonNull<
                        objc2::runtime::ProtocolObject<dyn MTLCommandBuffer>,
                    >| {
                        let Some(shared) = weak.upgrade() else {
                            return;
                        };
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let done = shared.retire_inner(true, true);
                            shared.trim_spares(false);
                            done
                        }));
                        // Never block Metal's completion queue inside `Shared::drop` if the last
                        // external handle dropped while another command buffer is still in flight.
                        let off_thread_drop = Arc::strong_count(&shared) == 1 && {
                            let st = shared.lock();
                            !st.retire.is_empty() || st.held.is_some()
                        };
                        if off_thread_drop {
                            drop(
                                std::thread::Builder::new()
                                    .name("rune-metal-drop".into())
                                    .spawn(move || drop(shared)),
                            );
                        } else {
                            drop(shared);
                        }
                        match res {
                            Ok(done) if done >= value => {}
                            _ => fallback(),
                        }
                    },
                );
                // SAFETY: `held.cb` is an uncommitted `MTLCommandBuffer`; Metal copies `block` and
                // invokes it once after `held.cb` reaches `Completed` or `Error`.
                unsafe { held.cb.addCompletedHandler(block2::RcBlock::as_ptr(&block)) };
            }
            return true;
        }
        let lost = self.lost.lock().message.is_some();
        let has_ready_cb = st.dispatching.is_none()
            && st
                .callbacks
                .front()
                .is_some_and(|(at, _)| lost || *at <= st.retired);
        st.retire.is_empty() && !has_ready_cb
    }

    /// Waits on `self.event` (up to `slice_ms`) for already-committed command buffers without
    /// flushing `st.held`, retires completed work, and arms `st.held` if one is waiting to
    /// present. Returns `Ok(QueueEmpty)` when the caller may park with no timer.
    pub(in super::super) fn wait_and_retire(
        self: &Arc<Self>,
        slice_ms: u64,
        fallback_wake: &Arc<dyn Fn() + Send + Sync>,
    ) -> Result<wgpu::PollStatus, crate::health::PollFailed> {
        let target = {
            let st = self.lock();
            if self.lost.lock().message.is_some() {
                drop(st);
                self.retire_inner(true, true);
                return Err(crate::health::PollFailed::Lost);
            }
            st.retire.back().map(|p| p.value)
        };
        if let Some(target) = target {
            let signaled = self.event.signaledValue() >= target
                || self
                    .event
                    .waitUntilSignaledValue_timeoutMS(target, slice_ms.max(1));
            if signaled {
                self.wait_cbs_through(target);
            }
            self.retire_inner(true, true);
        } else {
            self.dispatch();
        }
        self.trim_spares(false);
        if self.lost.lock().message.is_some() {
            return Err(crate::health::PollFailed::Lost);
        }
        Ok(if self.arm_retire_when_done(fallback_wake) {
            wgpu::PollStatus::QueueEmpty
        } else {
            wgpu::PollStatus::Poll
        })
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
            cb.waitUntilCompleted();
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
    #[cfg(test)]
    pub(in super::super) fn pending_cbs(&self) -> Vec<(u64, Obj<dyn MTLCommandBuffer>)> {
        self.lock()
            .retire
            .iter()
            .map(|p| (p.value, p.cb.clone()))
            .collect()
    }
}

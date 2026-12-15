//! Command-buffer retirement, ordered callback dispatch, `Device::poll`, and shared-texture
//! idle waits.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use objc2_metal::{MTLCommandBuffer, MTLSharedEvent};
use wgpu::custom::BufferMapCallback;

#[cfg(test)]
use super::super::Obj;
use super::super::Shared;
use super::{Callback, Keep, Pending, SPARE_KEEPS, State, TextureUses, completed, failed};

static SHARED_TEXTURE_WAITS: AtomicU64 = AtomicU64::new(0);

pub(in super::super) fn shared_texture_waits() -> u64 {
    SHARED_TEXTURE_WAITS.load(Ordering::Relaxed)
}

/// Decrements `State::running` when a dispatched callback returns or unwinds.
struct RunningCallback<'a>(&'a Shared);

impl Drop for RunningCallback<'_> {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        debug_assert!(st.running > 0);
        st.running -= 1;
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
        let Some(_turn) = self.dispatch.try_lock() else {
            return;
        };
        loop {
            let (next, lost) = {
                let mut st = self.lock();
                let (retired, lost) = (st.retired, self.lost.lock().message.is_some());
                let next = if st
                    .callbacks
                    .front()
                    .is_some_and(|(at, _)| lost || *at <= retired)
                {
                    st.running += 1;
                    st.callbacks.pop_front()
                } else {
                    None
                };
                (next, lost)
            };
            let Some((_, callback)) = next else {
                break;
            };
            let _running = RunningCallback(self);
            match callback {
                Callback::Map(f) => f(if lost {
                    Err(wgpu::BufferAsyncError)
                } else {
                    Ok(())
                }),
                Callback::Done(f) => f(),
                #[cfg(feature = "metal-ray-query")]
                Callback::BlasCompact(blas, generation, f) => {
                    super::super::ray_query::finish_prepare_compact(&blas, generation, lost, f)
                }
                Callback::Lost(f, reason, message) => f(reason, message),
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
            // Empty only as of the value retire ran callbacks up to: work finishing after it
            // still has callbacks to run, so the caller polls again.
            let done = self.retire();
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
        if let Some(t) = timeout {
            if t.is_zero() {
                let done = self.retire();
                if done < target {
                    self.trim_spares(false);
                    return Err(wgpu::PollError::Timeout);
                }
                let force_idle = submission_index.is_none();
                self.trim_spares(force_idle);
                if force_idle {
                    self.trim_submit_pool();
                }
                let st = self.lock();
                return Ok(if st.queue_empty() {
                    wgpu::PollStatus::QueueEmpty
                } else {
                    wgpu::PollStatus::WaitSucceeded
                });
            }
            let ms = u64::try_from(t.as_millis()).unwrap_or(u64::MAX).max(1);
            if self.event.signaledValue() < target
                && !self.event.waitUntilSignaledValue_timeoutMS(target, ms)
            {
                return Err(wgpu::PollError::Timeout);
            }
        }
        // Wait until Metal marks every command buffer through `target` completed: the shared event
        // signals on the GPU before Metal finishes completing the command buffer, so retiring or
        // dropping resources on the event alone frees them while the command buffer still tracks them.
        self.wait_cbs_through(target);
        self.retire_inner(true, true);
        let force_idle = submission_index.is_none();
        self.trim_spares(force_idle);
        if force_idle {
            self.trim_submit_pool();
        }
        let st = self.lock();
        Ok(if st.queue_empty() {
            wgpu::PollStatus::QueueEmpty
        } else {
            wgpu::PollStatus::WaitSucceeded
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

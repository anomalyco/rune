//! Batch-locked staging buffer writer (`Staging::write_batch`).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::{Chunk, Inner, ReturnedQueue, Staging, StagingAtomics};

#[cfg(not(target_arch = "wasm32"))]
struct SubmitGuard<'a> {
    staging: &'a Staging,
    active: bool,
    in_flight_seq: Option<u64>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for SubmitGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut s = self.staging.lock();
            if let Some(seq) = self.in_flight_seq.take() {
                s.completed_submit_seq = s.completed_submit_seq.max(seq);
            }
            if s.submit_queue.is_empty() && s.completed_submit_seq >= s.next_submit_seq {
                self.staging.shared.atomics.submit_queued.store(false, Ordering::Release);
            }
            s.submitting_thread = None;
            self.staging.shared.submit_cv.notify_all();
        }
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmSubmitGuard<'a> {
    staging: &'a Staging,
    active: bool,
    in_flight_seq: Option<u64>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for WasmSubmitGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut s = self.staging.lock();
            if let Some(seq) = self.in_flight_seq.take() {
                s.completed_submit_seq = s.completed_submit_seq.max(seq);
            }
            if s.submit_queue.is_empty() && s.completed_submit_seq >= s.next_submit_seq {
                self.staging.shared.atomics.submit_queued.store(false, Ordering::Release);
            }
            s.submitting = false;
        }
    }
}

impl Inner {
    /// Returns the latest queued or popped-but-unfinished submit sequence to wait for.
    #[inline]
    pub(crate) fn pending_submit_target(&self) -> Option<(rune_gpu::Queue, u64)> {
        (self.completed_submit_seq < self.next_submit_seq)
            .then(|| (self.queue.clone(), self.next_submit_seq))
    }

    pub(crate) fn enqueue_submit_cmd(
        &mut self,
        atomics: &StagingAtomics,
        cmd: rune_gpu::CommandBuffer,
    ) -> (rune_gpu::Queue, u64) {
        self.next_submit_seq += 1;
        let seq = self.next_submit_seq;
        self.submit_queue.push_back((seq, cmd));
        atomics.submit_queued.store(true, Ordering::Release);
        (self.queue.clone(), seq)
    }

    /// Encodes all pending writes into a finished command buffer, appends it to `submit_queue` in
    /// strict FIFO order, and increments `stats.submits`. Callers must drop `StagingShared::inner`
    /// and `retired` before calling [`Staging::flush_submit_queue`].
    pub(crate) fn prepare_submit(
        &mut self,
        atomics: &Arc<StagingAtomics>,
        returned: &Arc<ReturnedQueue>,
        retired: &mut Vec<Chunk>,
    ) -> Option<(rune_gpu::Queue, u64)> {
        if self.pending.is_empty() {
            return None;
        }
        // Publish `submit_queued = true` BEFORE `encode` clears `busy = false` (both `Release`);
        // readers load `busy` (`Acquire`) first and `submit_queued` (`Acquire`) second, so they
        // cannot observe both `false` during the handoff on x86_64 or ARM64.
        atomics.submit_queued.store(true, Ordering::Release);
        let mut encoder = self.device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
            label: Some("rune uploads"),
        });
        self.encode(&mut encoder, atomics, returned, retired);
        self.stats.submits += 1;
        Some(self.enqueue_submit_cmd(atomics, encoder.finish()))
    }
    pub(crate) fn stage_buffer_write(
        &mut self,
        buffer: &rune_gpu::Buffer,
        offset: u64,
        data: &[u8],
        atomics: &Arc<StagingAtomics>,
        returned: &Arc<ReturnedQueue>,
        retired: &mut Vec<Chunk>,
    ) {
        let size = data.len() as u64;
        let (src, at) = self.stage(size, rune_gpu::MAP_ALIGNMENT, atomics, returned, retired, |view| {
            view.slice(..data.len()).copy_from_slice(data);
        });
        self.push_buffer_write(src, at, size, buffer, offset);
    }
}

/// Batch-locked writer returned by [`Staging::write_batch`], holding `Staging`'s mutex at most
/// once across multiple buffer writes and dropping any retired chunks after releasing the lock.
pub struct StagingWriteGuard<'a> {
    staging: &'a Staging,
    #[cfg(not(target_arch = "wasm32"))]
    guard: Option<std::sync::MutexGuard<'a, Inner>>,
    #[cfg(not(target_arch = "wasm32"))]
    retired: Vec<Chunk>,
    #[cfg(not(target_arch = "wasm32"))]
    direct: (u64, u64),
}

impl Staging {
    /// Drains `submit_queue` through `queue.submit` in strict FIFO order without holding
    /// `StagingShared::inner` across `queue.submit`. Reentrant calls from a callback running on
    /// the submitting thread return immediately and are drained by the outer loop right after the
    /// active `queue.submit` returns; concurrent threads wait until `target_seq` is submitted.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn flush_submit_queue(&self, queue: &rune_gpu::Queue, target_seq: u64) {
        let me = std::thread::current().id();
        let mut guard = SubmitGuard { staging: self, active: false, in_flight_seq: None };
        let mut s = self.lock();
        loop {
            if s.submitting_thread == Some(me) {
                return;
            }
            if s.submitting_thread.is_some() {
                if s.completed_submit_seq >= target_seq {
                    return;
                }
                s = self
                    .shared
                    .submit_cv
                    .wait(s)
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let Some((seq, cmd)) = s.submit_queue.pop_front() else {
                if s.completed_submit_seq >= s.next_submit_seq {
                    self.shared.atomics.submit_queued.store(false, Ordering::Release);
                }
                return;
            };
            s.submitting_thread = Some(me);
            guard.active = true;
            guard.in_flight_seq = Some(seq);
            drop(s);
            queue.submit([cmd]);
            s = self.lock();
            guard.in_flight_seq = None;
            s.completed_submit_seq = s.completed_submit_seq.max(seq);
            loop {
                if let Some((next_seq, next_cmd)) = s.submit_queue.pop_front() {
                    guard.in_flight_seq = Some(next_seq);
                    drop(s);
                    queue.submit([next_cmd]);
                    s = self.lock();
                    guard.in_flight_seq = None;
                    s.completed_submit_seq = s.completed_submit_seq.max(next_seq);
                } else {
                    if s.completed_submit_seq >= s.next_submit_seq {
                        self.shared.atomics.submit_queued.store(false, Ordering::Release);
                    }
                    s.submitting_thread = None;
                    guard.active = false;
                    self.shared.submit_cv.notify_all();
                    return;
                }
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn flush_submit_queue(&self, queue: &rune_gpu::Queue, _target_seq: u64) {
        let mut guard = WasmSubmitGuard { staging: self, active: false, in_flight_seq: None };
        let mut s = self.lock();
        if s.submitting {
            return;
        }
        s.submitting = true;
        guard.active = true;
        while let Some((seq, cmd)) = s.submit_queue.pop_front() {
            guard.in_flight_seq = Some(seq);
            drop(s);
            queue.submit([cmd]);
            s = self.lock();
            guard.in_flight_seq = None;
            s.completed_submit_seq = s.completed_submit_seq.max(seq);
        }
        if s.completed_submit_seq >= s.next_submit_seq {
            self.shared.atomics.submit_queued.store(false, Ordering::Release);
        }
        s.submitting = false;
        guard.active = false;
    }

    /// Runs `f` under `self.lock()`, auto-submitting any `MAX_PENDING` overflow strictly after
    /// releasing `self.lock()` and dropping retired chunks so callbacks dispatched inside
    /// `Queue::submit` cannot deadlock by re-entering `Staging`.
    pub(crate) fn with_stage_lock<R>(
        &self,
        size: u64,
        f: impl FnOnce(&mut Inner, &Arc<StagingAtomics>, &Arc<ReturnedQueue>, &mut Vec<Chunk>) -> R,
    ) -> R {
        enum Step<R> {
            Submit(rune_gpu::Queue, u64),
            Done(R),
        }
        let mut f = Some(f);
        loop {
            let mut retired = Vec::new();
            let step = {
                let mut s = self.lock();
                if s.needs_auto_submit(size)
                    && let Some((queue, seq)) =
                        s.prepare_submit(&self.shared.atomics, &self.shared.returned, &mut retired)
                {
                    Step::Submit(queue, seq)
                } else {
                    Step::Done(f.take().expect("stage closure runs once")(
                        &mut s,
                        &self.shared.atomics,
                        &self.shared.returned,
                        &mut retired,
                    ))
                }
            };
            drop(retired);
            match step {
                Step::Submit(queue, seq) => self.flush_submit_queue(&queue, seq),
                Step::Done(out) => return out,
            }
        }
    }

    /// Returns a batch-locked writer that holds `Staging`'s mutex at most once across multiple
    /// `write_buffer` calls and drops any retired chunks after unlocking.
    pub fn write_batch(&self) -> StagingWriteGuard<'_> {
        StagingWriteGuard {
            staging: self,
            #[cfg(not(target_arch = "wasm32"))]
            guard: None,
            #[cfg(not(target_arch = "wasm32"))]
            retired: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            direct: (0, 0),
        }
    }
}

impl StagingWriteGuard<'_> {
    /// Stages a write of `data` to `buffer` at `offset` (both multiples of 4) under the batch lock.
    pub fn write_buffer(&mut self, buffer: &rune_gpu::Buffer, offset: u64, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if let Some(direct) = rune_gpu::direct::try_direct() {
            // Never invoke an external Direct callback while holding Staging's mutex.
            #[cfg(not(target_arch = "wasm32"))]
            self.guard.take();
            if direct(buffer, offset, data) {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.direct.0 += 1;
                    self.direct.1 += data.len() as u64;
                }
                #[cfg(target_arch = "wasm32")]
                self.staging.lock().stats.record_direct(data.len() as u64);
                return;
            }
        }
        #[cfg(target_arch = "wasm32")]
        self.staging.write_buffer_wasm(buffer, offset, data);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let size = data.len() as u64;
            loop {
                let prepared = {
                    let s = self.guard.get_or_insert_with(|| self.staging.lock());
                    if s.needs_auto_submit(size) {
                        s.prepare_submit(
                            &self.staging.shared.atomics,
                            &self.staging.shared.returned,
                            &mut self.retired,
                        )
                    } else {
                        None
                    }
                };
                if let Some((queue, seq)) = prepared {
                    self.guard.take();
                    self.retired.clear();
                    self.staging.flush_submit_queue(&queue, seq);
                    continue;
                }
                let s = self.guard.as_mut().expect("staging guard just initialized");
                s.stage_buffer_write(
                    buffer,
                    offset,
                    data,
                    &self.staging.shared.atomics,
                    &self.staging.shared.returned,
                    &mut self.retired,
                );
                break;
            }
        }
    }
}

impl Drop for StagingWriteGuard<'_> {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.direct.0 > 0 {
                let s = self.guard.get_or_insert_with(|| self.staging.lock());
                s.stats.direct += self.direct.0;
                s.stats.writes += self.direct.0;
                s.stats.bytes += self.direct.1;
            }
            self.guard.take();
            self.retired.clear();
        }
    }
}

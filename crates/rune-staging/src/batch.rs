//! Batch-locked staging buffer writer (`Staging::write_batch`).

use std::sync::Arc;

use crate::{Chunk, Inner, ReturnedQueue, Staging, StagingAtomics};

impl Inner {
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
    /// Runs `f` under `self.lock()`, auto-submitting any `MAX_PENDING` overflow strictly after
    /// releasing `self.lock()` and dropping retired chunks so callbacks dispatched inside
    /// `Queue::submit` cannot deadlock by re-entering `Staging`.
    pub(crate) fn with_stage_lock<R>(
        &self,
        size: u64,
        f: impl FnOnce(&mut Inner, &Arc<StagingAtomics>, &Arc<ReturnedQueue>, &mut Vec<Chunk>) -> R,
    ) -> R {
        enum Step<R> {
            Submit(rune_gpu::Queue, rune_gpu::CommandBuffer),
            Done(R),
        }
        let mut f = Some(f);
        loop {
            let mut retired = Vec::new();
            let step = {
                let mut s = self.lock();
                if s.needs_auto_submit(size)
                    && let Some((queue, cmd)) =
                        s.prepare_submit(&self.shared.atomics, &self.shared.returned, &mut retired)
                {
                    Step::Submit(queue, cmd)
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
                Step::Submit(queue, cmd) => {
                    queue.submit([cmd]);
                }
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
                if let Some((queue, cmd)) = prepared {
                    self.guard.take();
                    self.retired.clear();
                    queue.submit([cmd]);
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

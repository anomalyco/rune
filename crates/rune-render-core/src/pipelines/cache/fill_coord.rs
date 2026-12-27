//! Per-device single-flight background coordinator for Windfoil `R8Unorm` atlas fill-pipeline
//! compilation (`FillPass::build_pipeline`).
//!
//! On Linux/Android hardware Vulkan, compiling the `R8Unorm` fill PSO synchronously on the first
//! glyph mask stalls the UI thread for ~200-300 ms on a cold driver cache. Starting compilation on
//! a single on-demand `rune-fill-pipeline` worker as soon as Windfoil adopts its shader and
//! `PipelineLayout` overlaps driver PSO compilation with Frame 1 while keeping `FillPass` GPU
//! uniform/instance buffers lazy.
//!
//! # Lock ordering
//!
//! - `CoordInner::state` may invoke `check_cache` / `publish` (which briefly lock
//!   `DevicePipelineCache::store`), never the reverse.
//! - `InFlightFill::outcome` and `FillApprovalInner::state` are leaf locks and are never acquired
//!   while `CoordInner::state` or `DevicePipelineCache::store` is held (nor while holding each
//!   other).
//! - GPU handles (`T`, `FillWork<T>`), thread spawns, `post_publish`, and `JoinHandle::join`
//!   always execute outside all locks.

#[cfg(target_arch = "wasm32")]
impl super::DevicePipelineCache {
    pub(crate) fn join_fill_pipeline(
        &self,
        _key: super::types::UberKey,
    ) -> Option<rune_gpu::RenderPipeline> {
        None
    }

    pub(crate) fn is_fill_coordinator_shutdown(&self) -> bool {
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod approval;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::VecDeque;
    use std::sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use std::thread::JoinHandle;

    use rune_core::fx::FxHashMap;

    use super::super::DevicePipelineCache;
    use super::super::types::UberKey;
    use super::approval::{FillApproval, FillApprovalGuard};

    /// Result of publishing a compiled fill pipeline into [`DevicePipelineCache`], distinguishing
    /// a successful write from one rejected by concurrent cache eviction or teardown so GPU
    /// handles always drop outside all locks.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test)),
        allow(dead_code)
    )]
    pub(crate) enum FillPublishOutcome<T> {
        Published(Option<T>),
        Rejected(T),
    }

    /// Closures defining one background fill-pipeline compilation job.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test)),
        allow(dead_code)
    )]
    pub(crate) struct FillWork<T> {
        /// Compiles the fill pipeline outside all locks, honoring `cancel`.
        pub(crate) build: Box<dyn FnOnce(&AtomicBool) -> Option<T> + Send + 'static>,
        /// Publishes the built pipeline into `DevicePipelineCache::store` while the coordinator
        /// holds its state lock, returning any displaced/uninserted handle to drop outside locks.
        pub(crate) publish: Box<dyn FnOnce(T) -> FillPublishOutcome<T> + Send + 'static>,
        /// Runs outside all locks after a successful uncancelled publish (e.g. async disk-cache
        /// flush).
        pub(crate) post_publish: Box<dyn FnOnce() + Send + 'static>,
    }

    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test)),
        allow(dead_code)
    )]
    enum FillOutcome<T> {
        Running,
        Ready(T),
        Aborted,
    }

    struct InFlightFill<T> {
        cancel: AtomicBool,
        approval: Option<FillApproval>,
        #[cfg(test)]
        waiters: std::sync::atomic::AtomicUsize,
        outcome: Mutex<FillOutcome<T>>,
        ready: Condvar,
    }

    impl<T> InFlightFill<T> {
        #[cfg_attr(
            not(any(target_os = "linux", target_os = "android", test)),
            allow(dead_code)
        )]
        fn new(approval: Option<FillApproval>) -> Self {
            Self {
                cancel: AtomicBool::new(false),
                approval,
                #[cfg(test)]
                waiters: std::sync::atomic::AtomicUsize::new(0),
                outcome: Mutex::new(FillOutcome::Running),
                ready: Condvar::new(),
            }
        }

        fn finish(&self, mut value: Option<T>) {
            {
                let mut guard = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(*guard, FillOutcome::Running) {
                    *guard = match value.take() {
                        Some(v) => FillOutcome::Ready(v),
                        None => FillOutcome::Aborted,
                    };
                }
                self.ready.notify_all();
            }
            drop(value);
        }
    }

    impl<T: Clone> InFlightFill<T> {
        fn wait(&self) -> Option<T> {
            let mut guard = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
            while matches!(*guard, FillOutcome::Running) {
                guard = self.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            match &*guard {
                FillOutcome::Ready(v) => Some(v.clone()),
                FillOutcome::Aborted | FillOutcome::Running => None,
            }
        }
    }

    struct QueuedFill<T> {
        #[cfg_attr(
            not(any(target_os = "linux", target_os = "android", test)),
            allow(dead_code)
        )]
        key: UberKey,
        slot: Arc<InFlightFill<T>>,
        work: Option<FillWork<T>>,
    }

    struct CoordState<T> {
        entries: FxHashMap<UberKey, Arc<InFlightFill<T>>>,
        queue: VecDeque<QueuedFill<T>>,
        active: Option<(UberKey, Arc<InFlightFill<T>>)>,
        worker_active: bool,
        #[cfg_attr(
            not(any(target_os = "linux", target_os = "android", test)),
            allow(dead_code)
        )]
        worker_gen: u64,
        worker_handle: Option<JoinHandle<()>>,
        spawning_count: usize,
        retired: Vec<JoinHandle<()>>,
        joining_count: usize,
        shutdown: bool,
    }

    impl<T> Default for CoordState<T> {
        fn default() -> Self {
            Self {
                entries: FxHashMap::default(),
                queue: VecDeque::new(),
                active: None,
                worker_active: false,
                worker_gen: 0,
                worker_handle: None,
                spawning_count: 0,
                retired: Vec::new(),
                joining_count: 0,
                shutdown: false,
            }
        }
    }

    impl<T> CoordState<T> {
        fn remove_matching_entry(
            &mut self,
            key: UberKey,
            slot: &Arc<InFlightFill<T>>,
        ) -> Option<Arc<InFlightFill<T>>> {
            if self.entries.get(&key).is_some_and(|e| Arc::ptr_eq(e, slot)) {
                self.entries.remove(&key)
            } else {
                None
            }
        }
    }

    struct CoordInner<T> {
        state: Mutex<CoordState<T>>,
        worker_cv: Condvar,
    }

    impl<T> CoordInner<T> {
        fn new() -> Self {
            Self {
                state: Mutex::new(CoordState::default()),
                worker_cv: Condvar::new(),
            }
        }

        fn mark_shutdown(&self) {
            let mut aborted_slots = Vec::new();
            let mut dropped_works = Vec::new();
            let mut dropped_entries = Vec::new();
            let mut approvals = Vec::new();
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.shutdown = true;
                if let Some((_, active_slot)) = &st.active {
                    active_slot.cancel.store(true, Ordering::Release);
                    approvals.extend(active_slot.approval.iter().cloned());
                }
                while let Some(mut q) = st.queue.pop_front() {
                    q.slot.cancel.store(true, Ordering::Release);
                    aborted_slots.push(q.slot);
                    if let Some(w) = q.work.take() {
                        dropped_works.push(w);
                    }
                }
                for (_, slot) in st.entries.drain() {
                    slot.cancel.store(true, Ordering::Release);
                    approvals.extend(slot.approval.iter().cloned());
                    dropped_entries.push(slot);
                }
                self.worker_cv.notify_all();
            }
            for approval in approvals {
                approval.wake_for_cancel();
            }
            drop(dropped_works);
            for slot in aborted_slots {
                slot.finish(None);
            }
            drop(dropped_entries);
        }

        fn shutdown_and_join(&self) {
            self.mark_shutdown();
            let cur_tid = std::thread::current().id();
            loop {
                let handle = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(h) = st.retired.pop() {
                            if h.thread().id() == cur_tid {
                                drop(h);
                                continue;
                            }
                            st.joining_count += 1;
                            break Some(h);
                        }
                        if !st.worker_active && st.spawning_count == 0 && st.joining_count == 0 {
                            break None;
                        }
                        if st
                            .worker_handle
                            .as_ref()
                            .is_some_and(|h| h.thread().id() == cur_tid)
                        {
                            break None;
                        }
                        st = self.worker_cv.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                };
                let Some(h) = handle else {
                    return;
                };
                h.join().ok();
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.joining_count -= 1;
                self.worker_cv.notify_all();
            }
        }
    }

    impl<T: Clone + Send + 'static> CoordInner<T> {
        #[cfg_attr(
            not(any(target_os = "linux", target_os = "android", test)),
            allow(dead_code)
        )]
        fn submit_inner(
            self: &Arc<Self>,
            key: UberKey,
            check_cache: impl FnOnce() -> Option<T>,
            make_work: impl FnOnce() -> FillWork<T>,
            gated: bool,
        ) -> (bool, Option<FillApprovalGuard>) {
            let mut ready_handles = Vec::new();
            let mut cached_hit = None;
            let mut approval_guard = None;
            let spawn_gen = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.shutdown {
                    return (false, None);
                }
                if let Some(cached) = check_cache() {
                    cached_hit = Some(cached);
                    None
                } else if st.entries.contains_key(&key) {
                    return (false, None);
                } else {
                    let mut i = 0;
                    while i < st.retired.len() {
                        if st.retired[i].is_finished() {
                            ready_handles.push(st.retired.swap_remove(i));
                        } else {
                            i += 1;
                        }
                    }
                    if !ready_handles.is_empty() {
                        st.joining_count += ready_handles.len();
                    }

                    let work = make_work();
                    let approval = gated.then(|| {
                        let (approval, guard) = FillApproval::new_pair();
                        approval_guard = Some(guard);
                        approval
                    });
                    let slot = Arc::new(InFlightFill::new(approval));
                    st.entries.insert(key, Arc::clone(&slot));
                    st.queue.push_back(QueuedFill {
                        key,
                        slot,
                        work: Some(work),
                    });
                    if !st.worker_active {
                        st.worker_active = true;
                        st.worker_gen = st.worker_gen.wrapping_add(1);
                        st.spawning_count += 1;
                        Some(st.worker_gen)
                    } else {
                        None
                    }
                }
            };

            if let Some(cached) = cached_hit {
                drop(cached);
                return (false, None);
            }

            let reaped = ready_handles.len();
            for handle in ready_handles {
                handle.join().ok();
            }
            if reaped > 0 {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.joining_count -= reaped;
                self.worker_cv.notify_all();
            }

            if let Some(worker_gen) = spawn_gen {
                let inner = Arc::clone(self);
                match std::thread::Builder::new()
                    .name("rune-fill-pipeline".into())
                    .spawn(move || inner.run_worker(worker_gen))
                {
                    Ok(handle) => {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.spawning_count -= 1;
                        if st.worker_active && st.worker_gen == worker_gen {
                            st.worker_handle = Some(handle);
                        } else {
                            st.retired.push(handle);
                        }
                        self.worker_cv.notify_all();
                    }
                    Err(_) => {
                        let mut failed_slots = Vec::new();
                        let mut dropped_works = Vec::new();
                        {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            st.spawning_count -= 1;
                            if st.worker_active && st.worker_gen == worker_gen {
                                st.worker_active = false;
                            }
                            while let Some(mut q) = st.queue.pop_front() {
                                q.slot.cancel.store(true, Ordering::Release);
                                st.remove_matching_entry(q.key, &q.slot);
                                failed_slots.push(q.slot);
                                if let Some(w) = q.work.take() {
                                    dropped_works.push(w);
                                }
                            }
                            self.worker_cv.notify_all();
                        }
                        drop(approval_guard);
                        drop(dropped_works);
                        for slot in failed_slots {
                            slot.finish(None);
                        }
                        return (false, None);
                    }
                }
            }

            (true, approval_guard)
        }

        #[cfg_attr(
            not(any(target_os = "linux", target_os = "android", test)),
            allow(dead_code)
        )]
        fn run_worker(self: Arc<Self>, worker_gen: u64) {
            struct WorkerGuard<T> {
                inner: Arc<CoordInner<T>>,
                worker_gen: u64,
                active: Option<(UberKey, Arc<InFlightFill<T>>)>,
                completed_cleanly: bool,
            }

            impl<T> Drop for WorkerGuard<T> {
                fn drop(&mut self) {
                    if self.completed_cleanly {
                        return;
                    }
                    let mut aborted_slots: Vec<Arc<InFlightFill<T>>> = Vec::new();
                    let mut dropped_works = Vec::new();
                    let mut removed_entries = Vec::new();
                    let active_taken = self.active.take();
                    if let Some((_, slot)) = &active_taken {
                        slot.cancel.store(true, Ordering::Release);
                    }
                    {
                        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some((key, slot)) = active_taken {
                            removed_entries.extend(st.remove_matching_entry(key, &slot));
                            aborted_slots.push(slot);
                        }
                        if let Some((key, slot)) = st.active.take() {
                            slot.cancel.store(true, Ordering::Release);
                            removed_entries.extend(st.remove_matching_entry(key, &slot));
                            if !aborted_slots.iter().any(|s| Arc::ptr_eq(s, &slot)) {
                                aborted_slots.push(slot);
                            }
                        }
                        while let Some(mut q) = st.queue.pop_front() {
                            q.slot.cancel.store(true, Ordering::Release);
                            removed_entries.extend(st.remove_matching_entry(q.key, &q.slot));
                            aborted_slots.push(q.slot);
                            if let Some(w) = q.work.take() {
                                dropped_works.push(w);
                            }
                        }
                        if st.worker_active && st.worker_gen == self.worker_gen {
                            st.worker_active = false;
                            if let Some(h) = st.worker_handle.take() {
                                st.retired.push(h);
                            }
                        }
                        self.inner.worker_cv.notify_all();
                    }
                    drop(dropped_works);
                    for slot in aborted_slots {
                        slot.finish(None);
                    }
                    drop(removed_entries);
                }
            }

            let mut guard = WorkerGuard {
                inner: Arc::clone(&self),
                worker_gen,
                active: None,
                completed_cleanly: false,
            };

            loop {
                let mut skipped_slots = Vec::new();
                let mut skipped_works = Vec::new();
                let mut removed_entries = Vec::new();
                let next = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let mut popped = None;
                    if !st.shutdown {
                        while let Some(mut q) = st.queue.pop_front() {
                            if !q.slot.cancel.load(Ordering::Acquire)
                                && let Some(work) = q.work.take()
                            {
                                st.active = Some((q.key, Arc::clone(&q.slot)));
                                popped = Some((q.key, q.slot, work));
                                break;
                            }
                            q.slot.cancel.store(true, Ordering::Release);
                            removed_entries.extend(st.remove_matching_entry(q.key, &q.slot));
                            skipped_slots.push(q.slot);
                            if let Some(work) = q.work.take() {
                                skipped_works.push(work);
                            }
                        }
                    }
                    if popped.is_none() {
                        if st.worker_active && st.worker_gen == worker_gen {
                            st.worker_active = false;
                            if let Some(h) = st.worker_handle.take() {
                                st.retired.push(h);
                            }
                        }
                        self.worker_cv.notify_all();
                    }
                    popped
                };
                drop(skipped_works);
                for slot in skipped_slots {
                    slot.finish(None);
                }
                drop(removed_entries);

                let Some((key, slot, work)) = next else {
                    guard.completed_cleanly = true;
                    return;
                };

                guard.active = Some((key, Arc::clone(&slot)));
                let FillWork {
                    build,
                    publish,
                    post_publish,
                } = work;
                let already_rejected = slot
                    .approval
                    .as_ref()
                    .is_some_and(FillApproval::is_rejected);
                let built = if already_rejected {
                    slot.cancel.store(true, Ordering::Release);
                    None
                } else {
                    build(&slot.cancel)
                };
                let built = match (built, &slot.approval) {
                    (Some(v), Some(approval)) if !approval.wait_until_decided(&slot.cancel) => {
                        slot.cancel.store(true, Ordering::Release);
                        drop(v);
                        None
                    }
                    (built, _) => built,
                };

                let (result, drop_a, drop_b, drop_entry) = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let still_wanted = !st.shutdown && !slot.cancel.load(Ordering::Acquire);
                    let (res, drop_a, drop_b, drop_entry) = match built {
                        Some(v) if still_wanted => match publish(v.clone()) {
                            FillPublishOutcome::Published(displaced) => {
                                (Some(v), displaced, None, None)
                            }
                            FillPublishOutcome::Rejected(uninserted) => {
                                slot.cancel.store(true, Ordering::Release);
                                let entry = st.remove_matching_entry(key, &slot);
                                (None, Some(v), Some(uninserted), entry)
                            }
                        },
                        Some(v) => (None, Some(v), None, st.remove_matching_entry(key, &slot)),
                        None => (None, None, None, st.remove_matching_entry(key, &slot)),
                    };
                    st.active = None;
                    (res, drop_a, drop_b, drop_entry)
                };
                drop((drop_a, drop_b, drop_entry));

                if result.is_some() && !slot.cancel.load(Ordering::Acquire) {
                    post_publish();
                }
                let final_result = if !slot.cancel.load(Ordering::Acquire) {
                    result
                } else {
                    None
                };
                slot.finish(final_result);
                guard.active = None;
            }
        }
    }

    /// Per-device single-flight coordinator for background `FillPass::build_pipeline` warmup.
    ///
    /// Deduplicates concurrent warmup requests per [`UberKey`] onto a single background worker
    /// thread, lets synchronous callers await an in-flight build via [`Self::join_or_take`], and
    /// shuts down and joins any live worker on [`Drop`] ahead of `wgpu::Device` teardown.
    pub(crate) struct FillPipelineCoordinator<T = rune_gpu::RenderPipeline> {
        inner: Arc<CoordInner<T>>,
    }

    impl<T> Drop for FillPipelineCoordinator<T> {
        fn drop(&mut self) {
            self.inner.shutdown_and_join();
        }
    }

    impl<T> FillPipelineCoordinator<T> {
        pub(crate) fn new() -> Self {
            Self {
                inner: Arc::new(CoordInner::new()),
            }
        }

        /// Non-blocking shutdown called from `DevicePipelineCache::evict`: rejects future
        /// submissions, cancels active/queued work, and drops queued/completed entries outside
        /// locks.
        pub(crate) fn mark_shutdown(&self) {
            self.inner.mark_shutdown();
        }

        /// Whether this coordinator has been marked shut down (eviction or teardown).
        pub(crate) fn is_shutdown(&self) -> bool {
            self.inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .shutdown
        }

        /// Cancels active/queued work and joins any live/retired worker thread before device
        /// teardown.
        pub(crate) fn shutdown_and_join(&self) {
            self.inner.shutdown_and_join();
        }

        #[cfg(test)]
        pub(crate) fn wait_for_waiters_for_test(&self, key: UberKey, expected: usize) {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            while !st.shutdown
                && st
                    .entries
                    .get(&key)
                    .map_or(0, |s| s.waiters.load(Ordering::Acquire))
                    < expected
            {
                st = self
                    .inner
                    .worker_cv
                    .wait(st)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    impl<T: Clone + Send + 'static> FillPipelineCoordinator<T> {
        /// Deduplicates warmup submissions for `key` onto the single background worker thread.
        /// Returns `true` if a new warmup job was enqueued, or `false` if `key` is already cached,
        /// already in flight, shut down, or the worker thread failed to spawn.
        #[cfg_attr(
            not(any(target_os = "linux", target_os = "android", test)),
            allow(dead_code)
        )]
        pub(crate) fn submit(
            &self,
            key: UberKey,
            check_cache: impl FnOnce() -> Option<T>,
            make_work: impl FnOnce() -> FillWork<T>,
        ) -> bool {
            let (submitted, guard) = self.inner.submit_inner(key, check_cache, make_work, false);
            debug_assert!(guard.is_none());
            drop(guard);
            submitted
        }

        /// Enqueues a speculative warmup job gated by the returned [`FillApprovalGuard`].
        /// Returns `Some(guard)` when a new job was enqueued, or `None` when `key` is already
        /// cached, already in flight, shut down, or the worker thread failed to spawn.
        #[cfg_attr(
            not(any(target_os = "linux", target_os = "android", test)),
            allow(dead_code)
        )]
        pub(crate) fn submit_gated(
            &self,
            key: UberKey,
            check_cache: impl FnOnce() -> Option<T>,
            make_work: impl FnOnce() -> FillWork<T>,
        ) -> Option<FillApprovalGuard> {
            self.inner.submit_inner(key, check_cache, make_work, true).1
        }

        /// Waits on an in-flight warmup for `key` (or takes its completed result if already
        /// finished) and removes the tracking slot. Rechecks cancellation/shutdown state under the
        /// coordinator lock before returning so evicted/torn-down pipelines are never handed out.
        pub(crate) fn join_or_take(&self, key: UberKey) -> Option<T> {
            let slot = {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.shutdown {
                    return None;
                }
                let slot = st.entries.get(&key).cloned()?;
                #[cfg(test)]
                {
                    slot.waiters.fetch_add(1, Ordering::AcqRel);
                    self.inner.worker_cv.notify_all();
                }
                slot
            };
            let result = slot.wait();
            let (out, removed, discarded) = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let removed = st.remove_matching_entry(key, &slot);
                if st.shutdown || slot.cancel.load(Ordering::Acquire) {
                    (None, removed, result)
                } else {
                    (result, removed, None)
                }
            };
            drop((removed, discarded));
            out
        }
    }

    impl DevicePipelineCache {
        /// Awaits any in-flight background fill-pipeline warmup for `key`, re-checking the cache
        /// if the worker published just before this call. Returns `None` if evicted or shut down.
        pub(crate) fn join_fill_pipeline(&self, key: UberKey) -> Option<rune_gpu::RenderPipeline> {
            if self.is_evicted() {
                return None;
            }
            let joined = self.fill_coordinator.join_or_take(key);
            if self.is_evicted() {
                drop(joined);
                return None;
            }
            joined.or_else(|| self.get_fill_pipeline(key))
        }

        /// Whether this device's fill-pipeline coordinator has been shut down.
        pub(crate) fn is_fill_coordinator_shutdown(&self) -> bool {
            self.fill_coordinator.is_shutdown()
        }

        /// Marks the fill-pipeline coordinator shut down without evicting the cache from the
        /// global registry, so unit tests can exercise `ensure_fill_pass` returning unready.
        #[cfg(test)]
        pub(crate) fn mark_fill_coordinator_shutdown_for_test(&self) {
            self.fill_coordinator.mark_shutdown();
        }
    }
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "linux", target_os = "android", test)
))]
pub(crate) use approval::FillApprovalGuard;
#[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
pub(crate) use approval::should_warm_fill_pipeline;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::*;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "fill_coord_tests.rs"]
mod tests;

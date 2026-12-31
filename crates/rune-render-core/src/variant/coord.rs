//! Per-device single-worker coordinator for background pinned-pipeline compilation.
//!
//! When multiple [`super::super::Renderer`] instances share one `wgpu::Device` and start together
//! (for example a Wayland layer-shell panel and a full-output background layer, or panels on two
//! outputs), [`PinnedCoordinator`] deduplicates concurrent builds for the same `(format,
//! precompiled)` key onto one shared job and serializes distinct keys onto one on-demand
//! `rune-pinned-pipelines` worker thread. This eliminates duplicate shader compilation and keeps a
//! second worker thread from pinning an extra glibc malloc arena on Linux/Vulkan for the lifetime
//! of the process.
//!
//! # Lock ordering
//!
//! - `PinnedCoordinator::state` may invoke `check_cache` / `publish` (which briefly lock
//!   `DevicePipelineCache::store`), never the reverse.
//! - `SharedJob::outcome` is a leaf lock and is never acquired while `PinnedCoordinator::state` or
//!   `DevicePipelineCache::store` is held.
//! - GPU handles (`T`, `PinnedWork<T>`), thread spawns, and `JoinHandle::join` always execute
//!   outside all locks.

use std::collections::VecDeque;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;

/// Cache key for a per-device pinned-pipeline compilation job (`(format, precompiled, windfoil)`).
#[cfg_attr(
    not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        test
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PinnedKey {
    pub(crate) format: rune_gpu::TextureFormat,
    pub(crate) precompiled: bool,
    pub(crate) windfoil: bool,
    /// Bitmask of `PINNED_SLOT_*` entries requested by this build.
    pub(crate) mask: u16,
}

/// Outcome of [`PinnedWork::publish`], distinguishing a successful cache write from a write
/// rejected by concurrent cache eviction or teardown so evicted pipelines are never returned to
/// waiters as success and always drop outside all locks.
#[cfg_attr(
    not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "linux",
        test
    )),
    allow(dead_code)
)]
pub(crate) enum PublishOutcome<T> {
    /// Cache write succeeded (or the compiled set was empty on a live cache); carries any
    /// displaced prior entry for the coordinator to drop outside all locks.
    Published(Option<T>),
    /// Cache write was rejected (e.g., concurrent `DevicePipelineCache::evict` or dropped cache);
    /// carries the uninserted value to drop outside all locks. The coordinator aborts the job and
    /// skips `post_publish`.
    Rejected(T),
}

/// Work closures for one pinned-pipeline build job on the shared worker.
#[cfg_attr(
    not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "linux",
        test
    )),
    allow(dead_code)
)]
pub(crate) struct PinnedWork<T> {
    /// Compiles the pinned pipelines outside all locks, aborting early when `cancel` becomes true.
    pub(crate) build: Box<dyn FnOnce(&AtomicBool) -> Option<T> + Send + 'static>,
    /// Inserts the finished pipelines into `DevicePipelineCache::store` while `PinnedCoordinator`
    /// holds its state lock, distinguishing a successful write (`PublishOutcome::Published`) from
    /// a write rejected by concurrent eviction (`PublishOutcome::Rejected`) so the coordinator
    /// drops GPU handles outside all locks and never reports evicted pipelines as success.
    pub(crate) publish: Box<dyn FnOnce(T) -> PublishOutcome<T> + Send + 'static>,
    /// Runs outside all locks after a successful uncancelled `publish` (e.g. Vulkan disk-cache flush).
    pub(crate) post_publish: Box<dyn FnOnce() + Send + 'static>,
}

/// Result of [`PinnedCoordinator::submit`].
#[cfg_attr(
    not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "linux",
        test
    )),
    allow(dead_code)
)]
pub(crate) enum SubmitOutcome<T> {
    /// Already present in the device pipeline cache; no worker needed.
    Hit(T),
    /// Attached to an in-flight or newly queued job on the shared worker.
    InFlight(Arc<SharedJob<T>>),
    /// Coordinator is shut down or the worker thread failed to spawn.
    Unavailable,
}

enum JobOutcome<T> {
    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            test
        )),
        allow(dead_code)
    )]
    Running,
    Ready(T),
    Aborted,
}

/// Shared handle to a single in-flight pinned-pipeline build on [`PinnedCoordinator`].
pub(crate) struct SharedJob<T> {
    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            test
        )),
        allow(dead_code)
    )]
    key: PinnedKey,
    cancel: AtomicBool,
    outcome: Mutex<JobOutcome<T>>,
    ready: Condvar,
}

impl<T> SharedJob<T> {
    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            test
        )),
        allow(dead_code)
    )]
    fn new(key: PinnedKey) -> Self {
        Self {
            key,
            cancel: AtomicBool::new(false),
            outcome: Mutex::new(JobOutcome::Running),
            ready: Condvar::new(),
        }
    }

    /// Transitions `Running` -> `Ready`/`Aborted` and wakes every waiter. Any ignored value is
    /// dropped outside `self.outcome`.
    fn finish(&self, value: Option<T>) {
        let mut value = value;
        {
            let mut guard = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*guard, JobOutcome::Running) {
                *guard = match value.take() {
                    Some(v) => JobOutcome::Ready(v),
                    None => JobOutcome::Aborted,
                };
            }
            self.ready.notify_all();
        }
        drop(value);
    }
}

impl<T: Clone> SharedJob<T> {
    /// Non-blocking poll for completion: `None` while still running, `Some(Some(v))` on success,
    /// `Some(None)` if cancelled, failed to spawn, or panicked.
    pub(crate) fn try_take(&self) -> Option<Option<T>> {
        let guard = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        match &*guard {
            JobOutcome::Running => None,
            JobOutcome::Ready(v) => Some(Some(v.clone())),
            JobOutcome::Aborted => Some(None),
        }
    }

    /// Blocks until the shared build finishes, returning `Some(v)` on success or `None` if aborted.
    pub(crate) fn wait(&self) -> Option<T> {
        let mut guard = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        while matches!(*guard, JobOutcome::Running) {
            guard = self.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        match &*guard {
            JobOutcome::Ready(v) => Some(v.clone()),
            JobOutcome::Aborted | JobOutcome::Running => None,
        }
    }
}

struct QueuedJob<T> {
    job: Arc<SharedJob<T>>,
    waiters: usize,
    work: Option<PinnedWork<T>>,
}

struct ActiveJob<T> {
    job: Arc<SharedJob<T>>,
    waiters: usize,
}

struct CoordState<T> {
    current: Option<ActiveJob<T>>,
    queue: VecDeque<QueuedJob<T>>,
    worker_active: bool,
    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            test
        )),
        allow(dead_code)
    )]
    worker_gen: u64,
    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            test
        )),
        allow(dead_code)
    )]
    worker_handle: Option<JoinHandle<()>>,
    spawning_count: usize,
    retired: Vec<JoinHandle<()>>,
    joining_count: usize,
    shutdown: bool,
}

impl<T> Default for CoordState<T> {
    fn default() -> Self {
        Self {
            current: None,
            queue: VecDeque::new(),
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
    fn has_live_jobs(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|a| a.waiters > 0 && !a.job.cancel.load(Ordering::Acquire))
            || self
                .queue
                .iter()
                .any(|q| q.waiters > 0 && !q.job.cancel.load(Ordering::Acquire))
    }
}

#[inline(never)]
fn take_finished_handles(
    retired: &mut Vec<JoinHandle<()>>,
    joining_count: &mut usize,
) -> Vec<JoinHandle<()>> {
    let mut ready = Vec::new();
    let mut i = 0;
    while i < retired.len() {
        if retired[i].is_finished() {
            ready.push(retired.swap_remove(i));
        } else {
            i += 1;
        }
    }
    if !ready.is_empty() {
        *joining_count += ready.len();
    }
    ready
}

/// Per-device coordinator that deduplicates concurrent pinned-pipeline builds for the same key
/// and runs queued builds sequentially on one on-demand `rune-pinned-pipelines` worker thread.
pub(crate) struct PinnedCoordinator<T> {
    state: Mutex<CoordState<T>>,
    worker_cv: Condvar,
}

impl<T> Default for PinnedCoordinator<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PinnedCoordinator<T> {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(CoordState::default()),
            worker_cv: Condvar::new(),
        }
    }

    pub(crate) fn is_idle(&self) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !st.worker_active
            && st.spawning_count == 0
            && st.joining_count == 0
            && st.retired.is_empty()
            && st.current.is_none()
            && st.queue.is_empty()
    }

    /// Detaches one renderer waiting on `job`. Only cancels `job` (and removes it from `queue` if
    /// not yet started) when the final active waiter detaches with `cancel_if_last == true`.
    pub(crate) fn detach_waiter(&self, job: &Arc<SharedJob<T>>, cancel_if_last: bool) {
        let mut dropped_work = None;
        let mut abort_queued = false;
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cur) = &mut st.current
                && Arc::ptr_eq(&cur.job, job)
            {
                cur.waiters = cur.waiters.saturating_sub(1);
                if cur.waiters == 0 && cancel_if_last {
                    cur.job.cancel.store(true, Ordering::Release);
                }
            } else if let Some(pos) = st.queue.iter().position(|q| Arc::ptr_eq(&q.job, job)) {
                st.queue[pos].waiters = st.queue[pos].waiters.saturating_sub(1);
                if st.queue[pos].waiters == 0 && cancel_if_last {
                    if let Some(mut removed) = st.queue.remove(pos) {
                        removed.job.cancel.store(true, Ordering::Release);
                        dropped_work = removed.work.take();
                        abort_queued = true;
                    }
                }
            }
        }
        drop(dropped_work);
        if abort_queued {
            job.finish(None);
        }
    }

    /// Joins any retired worker handles whose threads have already exited without blocking.
    pub(crate) fn reap_finished(&self) {
        let ready = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let s = &mut *st;
            take_finished_handles(&mut s.retired, &mut s.joining_count)
        };
        let count = ready.len();
        for handle in ready {
            handle.join().ok();
        }
        if count > 0 {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.joining_count -= count;
            self.worker_cv.notify_all();
        }
    }

    /// Joins every spawned worker once no live uncancelled jobs remain on this coordinator.
    /// If a sibling renderer still owns an active job on the shared worker, reaps only already-
    /// finished retired handles and returns without stalling on sibling work.
    pub(crate) fn join_if_idle(&self) {
        loop {
            let handle = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(pos) =
                        st.retired.iter().position(|h| !st.has_live_jobs() || h.is_finished())
                    {
                        let h = st.retired.swap_remove(pos);
                        st.joining_count += 1;
                        break Some(h);
                    }
                    if st.has_live_jobs() {
                        break None;
                    }
                    if !st.worker_active && st.spawning_count == 0 && st.joining_count == 0 {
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

    /// Non-blocking shutdown called from `DevicePipelineCache::evict`: rejects future submissions,
    /// cancels the active job, aborts queued jobs, and drops queued work outside the lock.
    pub(crate) fn mark_shutdown(&self) {
        let mut aborted_jobs = Vec::new();
        let mut dropped_works = Vec::new();
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.shutdown = true;
            if let Some(cur) = &st.current {
                cur.job.cancel.store(true, Ordering::Release);
            }
            while let Some(mut q) = st.queue.pop_front() {
                q.job.cancel.store(true, Ordering::Release);
                aborted_jobs.push(q.job);
                if let Some(w) = q.work.take() {
                    dropped_works.push(w);
                }
            }
            self.worker_cv.notify_all();
        }
        drop(dropped_works);
        for job in aborted_jobs {
            job.finish(None);
        }
    }

    /// Cancels all active/queued builds and joins every spawned worker before device teardown.
    pub(crate) fn shutdown_and_join(&self) {
        self.mark_shutdown();
        self.join_if_idle();
    }
}

impl<T: Clone + Send + 'static> PinnedCoordinator<T> {
    /// Looks up `key` in the device cache or in-flight/queued builds atomically under the
    /// coordinator lock. Attaches to an existing live job without spawning a thread; otherwise
    /// enqueues `make_work()` and starts the single on-demand worker if none is running.
    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            test
        )),
        allow(dead_code)
    )]
    #[inline]
    pub(crate) fn submit(
        self: &Arc<Self>,
        key: PinnedKey,
        check_cache: impl FnOnce() -> Option<T>,
        make_work: impl FnOnce() -> PinnedWork<T>,
    ) -> SubmitOutcome<T> {
        let mut check_cache = Some(check_cache);
        let mut make_work = Some(make_work);
        self.submit_inner(
            key,
            &mut || check_cache.take().and_then(|f| f()),
            &mut || make_work.take().map(|f| f()).expect("make_work called once"),
        )
    }

    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            test
        )),
        allow(dead_code)
    )]
    #[inline(never)]
    fn submit_inner(
        self: &Arc<Self>,
        key: PinnedKey,
        check_cache: &mut dyn FnMut() -> Option<T>,
        make_work: &mut dyn FnMut() -> PinnedWork<T>,
    ) -> SubmitOutcome<T> {
        let ready_handles;
        let (job, spawn_gen) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.shutdown {
                return SubmitOutcome::Unavailable;
            }
            if let Some(cached) = check_cache() {
                return SubmitOutcome::Hit(cached);
            }
            if let Some(cur) = &mut st.current
                && cur.job.key == key
                && cur.waiters > 0
                && !cur.job.cancel.load(Ordering::Acquire)
            {
                cur.waiters += 1;
                return SubmitOutcome::InFlight(Arc::clone(&cur.job));
            }
            if let Some(queued) = st.queue.iter_mut().find(|q| {
                q.job.key == key && q.waiters > 0 && !q.job.cancel.load(Ordering::Acquire)
            }) {
                queued.waiters += 1;
                return SubmitOutcome::InFlight(Arc::clone(&queued.job));
            }

            let job = Arc::new(SharedJob::new(key));
            let work = make_work();
            st.queue.push_back(QueuedJob {
                job: Arc::clone(&job),
                waiters: 1,
                work: Some(work),
            });
            let spawn_gen = if !st.worker_active {
                st.worker_active = true;
                st.worker_gen = st.worker_gen.wrapping_add(1);
                st.spawning_count += 1;
                Some(st.worker_gen)
            } else {
                None
            };
            let s = &mut *st;
            ready_handles = take_finished_handles(&mut s.retired, &mut s.joining_count);
            (job, spawn_gen)
        };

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
            let coord = Arc::clone(self);
            match std::thread::Builder::new()
                .name("rune-pinned-pipelines".into())
                .spawn(move || coord.run_worker(worker_gen))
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
                    let mut failed_jobs = Vec::new();
                    let mut dropped_works = Vec::new();
                    {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.spawning_count -= 1;
                        if st.worker_active && st.worker_gen == worker_gen {
                            st.worker_active = false;
                        }
                        while let Some(mut q) = st.queue.pop_front() {
                            q.job.cancel.store(true, Ordering::Release);
                            failed_jobs.push(q.job);
                            if let Some(w) = q.work.take() {
                                dropped_works.push(w);
                            }
                        }
                        self.worker_cv.notify_all();
                    }
                    drop(dropped_works);
                    for failed in failed_jobs {
                        failed.finish(None);
                    }
                    return SubmitOutcome::Unavailable;
                }
            }
        }

        SubmitOutcome::InFlight(job)
    }

    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            test
        )),
        allow(dead_code)
    )]
    fn run_worker(self: Arc<Self>, worker_gen: u64) {
        struct WorkerGuard<T> {
            coord: Arc<PinnedCoordinator<T>>,
            worker_gen: u64,
            active: Option<Arc<SharedJob<T>>>,
            completed_cleanly: bool,
        }

        impl<T> Drop for WorkerGuard<T> {
            fn drop(&mut self) {
                if self.completed_cleanly {
                    return;
                }
                let mut aborted_jobs = Vec::new();
                let mut dropped_works = Vec::new();
                if let Some(job) = self.active.take() {
                    job.cancel.store(true, Ordering::Release);
                    aborted_jobs.push(job);
                }
                {
                    let mut st = self.coord.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(cur) = st.current.take() {
                        cur.job.cancel.store(true, Ordering::Release);
                        if !aborted_jobs.iter().any(|j| Arc::ptr_eq(j, &cur.job)) {
                            aborted_jobs.push(cur.job);
                        }
                    }
                    while let Some(mut q) = st.queue.pop_front() {
                        q.job.cancel.store(true, Ordering::Release);
                        aborted_jobs.push(q.job);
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
                    self.coord.worker_cv.notify_all();
                }
                drop(dropped_works);
                for job in aborted_jobs {
                    job.finish(None);
                }
            }
        }

        let mut guard = WorkerGuard {
            coord: Arc::clone(&self),
            worker_gen,
            active: None,
            completed_cleanly: false,
        };

        loop {
            let mut skipped_jobs = Vec::new();
            let mut skipped_works = Vec::new();
            let next = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let mut popped = None;
                if !st.shutdown {
                    while let Some(mut q) = st.queue.pop_front() {
                        if q.waiters > 0
                            && !q.job.cancel.load(Ordering::Acquire)
                            && let Some(work) = q.work.take()
                        {
                            st.current = Some(ActiveJob {
                                job: Arc::clone(&q.job),
                                waiters: q.waiters,
                            });
                            popped = Some((q.job, work));
                            break;
                        }
                        q.job.cancel.store(true, Ordering::Release);
                        skipped_jobs.push(q.job);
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
            for skipped in skipped_jobs {
                skipped.finish(None);
            }

            let Some((job, work)) = next else {
                guard.completed_cleanly = true;
                return;
            };

            guard.active = Some(Arc::clone(&job));
            let PinnedWork { build, publish, post_publish } = work;
            let built = build(&job.cancel);

            let (result, drop_a, drop_b) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let still_wanted = !st.shutdown && !job.cancel.load(Ordering::Acquire);
                let (res, drop_a, drop_b) = match built {
                    Some(v) if still_wanted => match publish(v.clone()) {
                        PublishOutcome::Published(displaced) => (Some(v), displaced, None),
                        PublishOutcome::Rejected(uninserted) => {
                            job.cancel.store(true, Ordering::Release);
                            (None, Some(v), Some(uninserted))
                        }
                    },
                    Some(v) => (None, Some(v), None),
                    None => (None, None, None),
                };
                st.current = None;
                (res, drop_a, drop_b)
            };
            drop((drop_a, drop_b));

            if result.is_some() && !job.cancel.load(Ordering::Acquire) {
                post_publish();
            }
            let final_result = if !job.cancel.load(Ordering::Acquire) { result } else { None };
            job.finish(final_result);
            guard.active = None;
        }
    }
}

#[cfg(test)]
#[path = "coord_tests.rs"]
mod tests;

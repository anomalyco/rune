//! Shared GOP-batched thumbnail strip worker pool, priority scheduler, and idle decoder pool.

use super::ThumbnailStripError;
use super::batch::{BatchState, PHASE_DONE, PHASE_QUEUED, ThumbnailStripHandle};
use super::cache::{ThumbnailAssetId, ThumbnailStripCache};
use super::decoder::{GopDecoderFactory, GopDecoderSession};
use super::request::{
    StripBatchStats, StripCancelToken, StripSampleEvent, StripScopeId, ThumbnailPoolConfig,
    ThumbnailPoolStats, ThumbnailSlotState, ThumbnailStripRequest,
};
use crate::lock::lock;
use crate::video::WakerSlot;
use std::cmp::{Ordering as CmpOrdering, Reverse};
use rune_core::HashMap;
use std::collections::{BinaryHeap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
use std::sync::{Arc, Mutex};

struct IdleDecoder {
    asset_id: ThumbnailAssetId,
    session: Box<dyn GopDecoderSession>,
}

struct QueuedBatch {
    priority: u32,
    seq: u64,
    batch: Arc<BatchState>,
}

impl PartialEq for QueuedBatch {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}

impl Eq for QueuedBatch {}

impl Ord for QueuedBatch {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.priority.cmp(&other.priority).then_with(|| Reverse(self.seq).cmp(&Reverse(other.seq)))
    }
}

impl PartialOrd for QueuedBatch {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

struct QueueState {
    heap: BinaryHeap<QueuedBatch>,
    active_workers: usize,
    next_seq: u64,
    shutdown: bool,
}

impl QueueState {
    fn new() -> Self {
        Self { heap: BinaryHeap::new(), active_workers: 0, next_seq: 0, shutdown: false }
    }

    fn prune_cancelled(&mut self, pruned: &mut Vec<Arc<BatchState>>) {
        if self.heap.is_empty() {
            return;
        }
        let drained = std::mem::take(&mut self.heap);
        for item in drained {
            if item.batch.cancel.is_cancelled() {
                pruned.push(item.batch);
            } else {
                self.heap.push(item);
            }
        }
    }
}

pub(super) struct PoolInner {
    pub(super) config: ThumbnailPoolConfig,
    pub(super) cache: ThumbnailStripCache,
    pub(super) factory: Arc<dyn GopDecoderFactory>,
    queue: Mutex<QueueState>,
    scopes: Mutex<HashMap<StripScopeId, Arc<AtomicU64>>>,
    idle_decoders: Mutex<VecDeque<IdleDecoder>>,
    shutdown: AtomicBool,
    global_generation: Arc<AtomicU64>,
    total_batches_submitted: AtomicU64,
    pub(super) total_batches_completed: AtomicU64,
    pub(super) total_batches_cancelled: Arc<AtomicU64>,
    pub(super) total_gop_batches_executed: AtomicU64,
    pub(super) total_seeks_saved: AtomicU64,
}

impl PoolInner {
    fn scope_atomic(&self, scope: StripScopeId) -> Arc<AtomicU64> {
        let mut scopes = lock(&self.scopes);
        Arc::clone(scopes.entry(scope).or_insert_with(|| Arc::new(AtomicU64::new(0))))
    }

    pub(super) fn checkout_decoder(
        &self,
        asset_id: ThumbnailAssetId,
    ) -> Option<Box<dyn GopDecoderSession>> {
        if self.shutdown.load(Ordering::SeqCst) {
            return None;
        }
        let mut idle = lock(&self.idle_decoders);
        if self.shutdown.load(Ordering::SeqCst) {
            return None;
        }
        let pos = idle.iter().rposition(|entry| entry.asset_id == asset_id)?;
        idle.remove(pos).map(|entry| entry.session)
    }

    pub(super) fn checkin_decoder(
        &self,
        asset_id: ThumbnailAssetId,
        session: Box<dyn GopDecoderSession>,
    ) {
        let max_idle = self.config.max_idle_decoders;
        if max_idle == 0 || self.shutdown.load(Ordering::SeqCst) {
            drop(session);
            return;
        }
        let dropped_session = {
            let mut idle = lock(&self.idle_decoders);
            if self.shutdown.load(Ordering::SeqCst) {
                Some(session)
            } else {
                idle.push_back(IdleDecoder { asset_id, session });
                if idle.len() > max_idle {
                    idle.pop_front().map(|entry| entry.session)
                } else {
                    None
                }
            }
        };
        drop(dropped_session);
    }

    fn clear_idle_decoders(&self) -> usize {
        let drained: VecDeque<IdleDecoder> = {
            let mut idle = lock(&self.idle_decoders);
            std::mem::take(&mut *idle)
        };
        let count = drained.len();
        drop(drained);
        count
    }

    fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let drained_heap = {
            let mut q = lock(&self.queue);
            q.shutdown = true;
            std::mem::take(&mut q.heap)
        };
        let _ = self.global_generation.fetch_add(1, Ordering::AcqRel);
        for item in drained_heap {
            item.batch.cancel_if_queued();
        }
        let _ = self.clear_idle_decoders();
    }

    fn prune_cancelled_queued(&self) {
        let mut pruned = Vec::new();
        {
            let mut q = lock(&self.queue);
            q.prune_cancelled(&mut pruned);
        }
        for batch in pruned {
            batch.cancel_if_queued();
        }
    }

    fn effective_max_workers(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        {
            1
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.config.max_workers.max(1)
        }
    }
}

struct PoolOwner {
    inner: Arc<PoolInner>,
}

impl Drop for PoolOwner {
    fn drop(&mut self) {
        self.inner.shutdown();
    }
}

/// Shared, pooled GOP-batched video thumbnail strip decoder (`samples_at_timestamps`).
///
/// Cloning is O(1) (`Arc` handle) so take grids, filmstrips, and timeline clips share one bounded
/// LRU cache, worker pool, and idle decoder pool. Dropping the last pool handle invokes
/// [`Self::shutdown`], cancelling queued and in-flight work and releasing parked idle decoders.
#[derive(Clone)]
pub struct ThumbnailStripPool {
    owner: Arc<PoolOwner>,
}

impl fmt::Debug for ThumbnailStripPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailStripPool")
            .field("config", &self.inner().config)
            .field("stats", &self.stats())
            .finish()
    }
}

impl ThumbnailStripPool {
    fn inner(&self) -> &Arc<PoolInner> {
        &self.owner.inner
    }

    /// Creates a new [`ThumbnailStripPool`] with its own [`ThumbnailStripCache`] enforcing
    /// `config.cache_budget`.
    #[must_use]
    pub fn new(config: ThumbnailPoolConfig, factory: Arc<dyn GopDecoderFactory>) -> Self {
        let cache = ThumbnailStripCache::new(config.cache_budget);
        Self::with_cache(config, cache, factory)
    }

    /// Creates a new [`ThumbnailStripPool`] sharing an existing [`ThumbnailStripCache`].
    #[must_use]
    pub fn with_cache(
        config: ThumbnailPoolConfig,
        cache: ThumbnailStripCache,
        factory: Arc<dyn GopDecoderFactory>,
    ) -> Self {
        let inner = Arc::new(PoolInner {
            config,
            cache,
            factory,
            queue: Mutex::new(QueueState::new()),
            // Strip scope ids are internal, trusted keys: Fx hashing.
            scopes: Mutex::new(HashMap::default()),
            idle_decoders: Mutex::new(VecDeque::new()),
            shutdown: AtomicBool::new(false),
            global_generation: Arc::new(AtomicU64::new(0)),
            total_batches_submitted: AtomicU64::new(0),
            total_batches_completed: AtomicU64::new(0),
            total_batches_cancelled: Arc::new(AtomicU64::new(0)),
            total_gop_batches_executed: AtomicU64::new(0),
            total_seeks_saved: AtomicU64::new(0),
        });
        Self { owner: Arc::new(PoolOwner { inner }) }
    }

    /// Returns the shared [`ThumbnailStripCache`].
    #[must_use]
    pub fn cache(&self) -> &ThumbnailStripCache {
        &self.inner().cache
    }

    /// Returns the pool's [`ThumbnailPoolConfig`].
    #[must_use]
    pub fn config(&self) -> ThumbnailPoolConfig {
        self.inner().config
    }

    /// Returns the current global cancellation generation.
    #[must_use]
    pub fn global_generation(&self) -> u64 {
        self.inner().global_generation.load(Ordering::Acquire)
    }

    /// Returns the current cancellation generation for `scope`.
    #[must_use]
    pub fn scope_generation(&self, scope: StripScopeId) -> u64 {
        self.inner().scope_atomic(scope).load(Ordering::Acquire)
    }

    /// Advances `scope`'s generation, immediately cancelling all queued and in-flight batches from
    /// earlier generations in `scope` (for example during timeline scroll or zoom).
    pub fn advance_scope(&self, scope: StripScopeId) -> u64 {
        let atomic = self.inner().scope_atomic(scope);
        let next = atomic.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.inner().prune_cancelled_queued();
        next
    }

    /// Advances the pool's global generation, immediately cancelling every queued and in-flight
    /// batch from earlier generations across all scopes and takes (for example on shot change).
    pub fn advance_global_generation(&self) -> u64 {
        let next = self.inner().global_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.inner().prune_cancelled_queued();
        next
    }

    /// Submits a GOP-batched thumbnail strip decode request to the shared worker pool.
    ///
    /// Cached exact frames settle immediately on the calling thread; uncached timestamps are
    /// grouped per GOP so each GOP decodes in a single forward pass on a pooled worker.
    #[must_use]
    pub fn samples_at_timestamps(&self, request: ThumbnailStripRequest) -> ThumbnailStripHandle {
        self.submit(request, false)
    }

    /// Executes a GOP-batched thumbnail strip decode synchronously on the calling thread using the
    /// shared cache, GOP planner, progressive callbacks, and idle decoder pool.
    #[must_use]
    pub fn samples_at_timestamps_sync(
        &self,
        request: ThumbnailStripRequest,
    ) -> ThumbnailStripHandle {
        self.submit(request, true)
    }

    /// Evicts all cached thumbnails and warm idle decoders belonging to `asset_id`. Returns the
    /// number of cached thumbnails evicted.
    pub fn evict_asset(&self, asset_id: ThumbnailAssetId) -> usize {
        let evicted_decoders: Vec<Box<dyn GopDecoderSession>> = {
            let mut idle = lock(&self.inner().idle_decoders);
            let mut removed = Vec::new();
            let mut idx = 0usize;
            while idx < idle.len() {
                if idle[idx].asset_id == asset_id {
                    if let Some(entry) = idle.remove(idx) {
                        removed.push(entry.session);
                    }
                } else {
                    idx += 1;
                }
            }
            removed
        };
        drop(evicted_decoders);
        self.inner().cache.evict_asset(asset_id)
    }

    /// Drops all warm idle decoder sessions parked in the pool. Returns the count dropped.
    pub fn clear_idle_decoders(&self) -> usize {
        self.inner().clear_idle_decoders()
    }

    /// Shuts down the pool, cancelling every queued and in-flight batch and releasing all idle
    /// decoder sessions. Subsequent requests fail immediately with
    /// [`ThumbnailStripError::PoolShutdown`].
    pub fn shutdown(&self) {
        self.inner().shutdown();
    }

    /// Returns a point-in-time operational telemetry snapshot for the pool and its shared cache.
    #[must_use]
    pub fn stats(&self) -> ThumbnailPoolStats {
        let inner = self.inner();
        let (active_workers, queued_batches) = {
            let q = lock(&inner.queue);
            (q.active_workers, q.heap.len())
        };
        let idle_decoders = lock(&inner.idle_decoders).len();
        ThumbnailPoolStats {
            active_workers,
            queued_batches,
            idle_decoders,
            global_generation: inner.global_generation.load(Ordering::Acquire),
            total_batches_submitted: inner.total_batches_submitted.load(Ordering::Acquire),
            total_batches_completed: inner.total_batches_completed.load(Ordering::Acquire),
            total_batches_cancelled: inner.total_batches_cancelled.load(Ordering::Acquire),
            total_gop_batches_executed: inner.total_gop_batches_executed.load(Ordering::Acquire),
            total_seeks_saved: inner.total_seeks_saved.load(Ordering::Acquire),
            cache: inner.cache.stats(),
        }
    }

    fn submit(&self, request: ThumbnailStripRequest, synchronous: bool) -> ThumbnailStripHandle {
        let inner = self.inner();
        inner.total_batches_submitted.fetch_add(1, Ordering::AcqRel);

        let expected_global_gen = inner.global_generation.load(Ordering::Acquire);
        let (scope_gen, generation) = match request.scope {
            Some(scope_id) => {
                let atomic = inner.scope_atomic(scope_id);
                let expected = if request.replace_scope {
                    let next = atomic.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                    inner.prune_cancelled_queued();
                    next
                } else {
                    atomic.load(Ordering::Acquire)
                };
                (Some((atomic, expected)), expected)
            }
            None => (None, expected_global_gen),
        };

        let cancel = StripCancelToken::new(
            Arc::clone(&inner.global_generation),
            expected_global_gen,
            scope_gen,
        );

        let progressive = request.progressive.unwrap_or(inner.config.progressive_keyframes);
        let total_slots = request.timestamps.len();
        let is_shutdown = inner.shutdown.load(Ordering::SeqCst);
        let initial_error = if is_shutdown {
            Some(ThumbnailStripError::PoolShutdown)
        } else {
            request.size_spec.validate().err()
        };

        let mut slots = Vec::with_capacity(total_slots);
        let mut pending_decode = Vec::new();
        let mut initial_events = Vec::new();
        let mut completed = 0usize;
        let mut ready_count = 0usize;
        let mut preview_count = 0usize;
        let mut cache_hits = 0usize;
        let mut preview_hits = 0usize;

        if let Some(ref err) = initial_error {
            for idx in 0..total_slots {
                slots.push(ThumbnailSlotState::Failed(err.clone()));
                initial_events.push(StripSampleEvent::Failed { slot: idx, error: err.clone() });
            }
            completed = total_slots;
        } else {
            for (idx, &pts) in request.timestamps.iter().enumerate() {
                if pts.is_negative() {
                    let err = ThumbnailStripError::InvalidTimestamp(pts);
                    slots.push(ThumbnailSlotState::Failed(err.clone()));
                    initial_events.push(StripSampleEvent::Failed { slot: idx, error: err });
                    completed += 1;
                    continue;
                }
                match inner.cache.get_best(
                    request.asset_id,
                    pts,
                    request.size_spec,
                    progressive,
                ) {
                    Some(sample) if sample.quality.is_exact() => {
                        slots.push(ThumbnailSlotState::Ready(sample.clone()));
                        initial_events.push(StripSampleEvent::Ready { slot: idx, sample });
                        completed += 1;
                        ready_count += 1;
                        cache_hits += 1;
                    }
                    Some(sample) => {
                        slots.push(ThumbnailSlotState::Preview(sample.clone()));
                        initial_events.push(StripSampleEvent::Preview { slot: idx, sample });
                        preview_count += 1;
                        preview_hits += 1;
                        pending_decode.push((idx, pts));
                    }
                    None => {
                        slots.push(ThumbnailSlotState::Pending);
                        pending_decode.push((idx, pts));
                    }
                }
            }
        }

        let needs_decode = !pending_decode.is_empty();
        let batch_stats = StripBatchStats {
            total_slots,
            cache_hits,
            preview_hits,
            gop_batches_planned: 0,
            gop_batches_decoded: 0,
            seeks_saved: 0,
            frames_decoded: 0,
            previews_delivered: preview_hits,
            cancelled: false,
        };

        let state = Arc::new(BatchState {
            asset_id: request.asset_id,
            timestamps: request.timestamps,
            pending_decode,
            size_spec: request.size_spec,
            progressive,
            viewport_center: request.viewport_center,
            generation,
            cancel,
            phase: AtomicU8::new(if needs_decode { PHASE_QUEUED } else { PHASE_DONE }),
            completed: AtomicUsize::new(completed),
            ready_count: AtomicUsize::new(ready_count),
            preview_count: AtomicUsize::new(preview_count),
            wake_gen: AtomicU64::new(0),
            slots: Mutex::new(slots),
            stats: Mutex::new(batch_stats),
            on_sample: request.on_sample,
            waker: WakerSlot::default(),
            pool_cancelled_counter: Arc::clone(&inner.total_batches_cancelled),
            #[cfg(not(target_arch = "wasm32"))]
            done_lock: Mutex::new(!needs_decode),
            #[cfg(not(target_arch = "wasm32"))]
            done_cv: Condvar::new(),
        });

        if let Some(waker) = request.waker {
            state.waker.set(waker);
        }

        for event in initial_events {
            state.emit_event(event);
        }

        if !needs_decode {
            inner.total_batches_completed.fetch_add(1, Ordering::AcqRel);
            state.finish_done();
        } else if synchronous {
            state.run(inner);
        } else {
            match enqueue_batch(inner, Arc::clone(&state), request.priority) {
                EnqueueOutcome::Enqueued => {}
                EnqueueOutcome::AlreadyCancelled => state.cancel_if_queued(),
                EnqueueOutcome::Shutdown => {
                    if state.fail_if_queued(&ThumbnailStripError::PoolShutdown) {
                        inner.total_batches_completed.fetch_add(1, Ordering::AcqRel);
                    }
                }
                EnqueueOutcome::SpawnFailed => {
                    if state.cancel.is_cancelled() {
                        state.cancel_if_queued();
                    } else if state.fail_if_queued(&ThumbnailStripError::DecodeFailed(
                        "couldn't start a thumbnail strip worker".to_string(),
                    )) {
                        inner.total_batches_completed.fetch_add(1, Ordering::AcqRel);
                    }
                }
            }
        }

        ThumbnailStripHandle::from_state(state)
    }
}

enum EnqueueOutcome {
    Enqueued,
    AlreadyCancelled,
    Shutdown,
    SpawnFailed,
}

fn enqueue_batch(pool: &Arc<PoolInner>, batch: Arc<BatchState>, priority: u32) -> EnqueueOutcome {
    if batch.cancel.is_cancelled() {
        return EnqueueOutcome::AlreadyCancelled;
    }
    let submitted = Arc::clone(&batch);
    let mut pruned = Vec::new();
    let should_spawn = {
        let mut q = lock(&pool.queue);
        if q.shutdown || pool.shutdown.load(Ordering::SeqCst) {
            return EnqueueOutcome::Shutdown;
        }
        q.prune_cancelled(&mut pruned);
        let seq = q.next_seq;
        q.next_seq = q.next_seq.wrapping_add(1);
        q.heap.push(QueuedBatch { priority, seq, batch });
        let max_workers = pool.effective_max_workers();
        if q.active_workers < max_workers {
            q.active_workers += 1;
            true
        } else {
            false
        }
    };
    for cancelled in pruned {
        cancelled.cancel_if_queued();
    }
    if !should_spawn {
        return EnqueueOutcome::Enqueued;
    }

    let pool_for_worker = Arc::clone(pool);
    if rune_core::task::spawn("rune-thumbnail-strip", move || worker_loop(pool_for_worker)).is_ok()
    {
        return EnqueueOutcome::Enqueued;
    }

    settle_after_spawn_failure(pool, &submitted)
}

fn settle_after_spawn_failure(pool: &PoolInner, submitted: &Arc<BatchState>) -> EnqueueOutcome {
    let drained: Vec<Arc<BatchState>> = {
        let mut q = lock(&pool.queue);
        q.active_workers = q.active_workers.saturating_sub(1);
        if q.active_workers > 0 {
            return EnqueueOutcome::Enqueued;
        }
        std::mem::take(&mut q.heap).into_iter().map(|item| item.batch).collect()
    };
    let spawn_err = ThumbnailStripError::DecodeFailed(
        "couldn't start a thumbnail strip worker".to_string(),
    );
    let mut submitted_in_drained = false;
    for queued in drained {
        if Arc::ptr_eq(&queued, submitted) {
            submitted_in_drained = true;
            continue;
        }
        if queued.cancel.is_cancelled() {
            queued.cancel_if_queued();
        } else if queued.fail_if_queued(&spawn_err) {
            pool.total_batches_completed.fetch_add(1, Ordering::AcqRel);
        }
    }
    if submitted_in_drained {
        EnqueueOutcome::SpawnFailed
    } else {
        EnqueueOutcome::Enqueued
    }
}

fn worker_loop(pool: Arc<PoolInner>) {
    struct WorkerGuard {
        pool: Arc<PoolInner>,
        active: bool,
    }

    impl Drop for WorkerGuard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let respawn = {
                let mut q = lock(&self.pool.queue);
                if q.heap.is_empty() || q.shutdown {
                    q.active_workers = q.active_workers.saturating_sub(1);
                    false
                } else {
                    true
                }
            };
            if respawn {
                let next_pool = Arc::clone(&self.pool);
                if rune_core::task::spawn("rune-thumbnail-strip", move || worker_loop(next_pool))
                    .is_err()
                {
                    let drained: Vec<Arc<BatchState>> = {
                        let mut q = lock(&self.pool.queue);
                        q.active_workers = q.active_workers.saturating_sub(1);
                        if q.active_workers == 0 {
                            std::mem::take(&mut q.heap).into_iter().map(|i| i.batch).collect()
                        } else {
                            Vec::new()
                        }
                    };
                    let restart_err = ThumbnailStripError::DecodeFailed(
                        "couldn't restart thumbnail strip worker".to_string(),
                    );
                    for batch in drained {
                        if batch.cancel.is_cancelled() {
                            batch.cancel_if_queued();
                        } else if batch.fail_if_queued(&restart_err) {
                            self.pool.total_batches_completed.fetch_add(1, Ordering::AcqRel);
                        }
                    }
                }
            }
        }
    }

    let mut guard = WorkerGuard { pool: Arc::clone(&pool), active: true };
    loop {
        let next = {
            let mut q = lock(&pool.queue);
            if q.shutdown {
                q.active_workers = q.active_workers.saturating_sub(1);
                guard.active = false;
                return;
            }
            match q.heap.pop() {
                Some(item) => item.batch,
                None => {
                    q.active_workers = q.active_workers.saturating_sub(1);
                    guard.active = false;
                    return;
                }
            }
        };
        next.run(&pool);
    }
}
//! Per-batch slot state machine, progressive delivery, GOP execution, and RAII strip handles.

use super::ThumbnailStripError;
use super::cache::{ThumbnailAssetId, ThumbnailCacheKey, ThumbnailQuality, ThumbnailSample};
use super::decoder::{DecodedThumbnail, GopDecodeRequest};
use super::gop::plan_gop_batches;
use super::pool::PoolInner;
use super::request::{
    StripBatchStats, StripCancelToken, StripSampleCallback, StripSampleEvent, ThumbnailSlotState,
};
use super::sizing::ThumbnailSizeSpec;
use crate::clock::RationalTime;
use crate::lock::lock;
use crate::video::WakerSlot;
// Target timestamps are internal, trusted keys: Fx hashing.
use rune_core::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
use std::sync::{Arc, Mutex};

pub(super) const PHASE_QUEUED: u8 = 0;
pub(super) const PHASE_RUNNING: u8 = 1;
pub(super) const PHASE_DONE: u8 = 2;

pub(super) struct BatchState {
    pub(super) asset_id: ThumbnailAssetId,
    pub(super) timestamps: Vec<RationalTime>,
    pub(super) pending_decode: Vec<(usize, RationalTime)>,
    pub(super) size_spec: ThumbnailSizeSpec,
    pub(super) progressive: bool,
    pub(super) viewport_center: Option<RationalTime>,
    pub(super) generation: u64,
    pub(super) cancel: StripCancelToken,
    pub(super) phase: AtomicU8,
    pub(super) completed: AtomicUsize,
    pub(super) ready_count: AtomicUsize,
    pub(super) preview_count: AtomicUsize,
    pub(super) wake_gen: AtomicU64,
    pub(super) slots: Mutex<Vec<ThumbnailSlotState>>,
    pub(super) stats: Mutex<StripBatchStats>,
    pub(super) on_sample: Option<StripSampleCallback>,
    pub(super) waker: WakerSlot,
    pub(super) pool_cancelled_counter: Arc<AtomicU64>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) done: Arc<(Mutex<bool>, Condvar)>,
}

impl BatchState {
    pub(super) fn emit_event(&self, event: StripSampleEvent) {
        if let Some(ref callback) = self.on_sample {
            drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                callback(event);
            })));
        }
    }

    pub(super) fn tell_caught(&self, wake_gen: u64) {
        drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.waker.tell(wake_gen);
        })));
    }

    fn bump_wake(&self) {
        let wake_gen = self.wake_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.tell_caught(wake_gen);
    }

    pub(super) fn cancel(&self) {
        self.cancel.cancel();
        self.cancel_if_queued();
    }

    pub(super) fn cancel_if_queued(&self) {
        if self
            .phase
            .compare_exchange(PHASE_QUEUED, PHASE_DONE, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.pool_cancelled_counter.fetch_add(1, Ordering::AcqRel);
            self.settle_cancelled_remaining(true);
        }
    }

    fn apply_preview(&self, slot_indices: &[usize], sample: &ThumbnailSample) -> usize {
        let mut events = Vec::new();
        {
            let mut slots = lock(&self.slots);
            for &idx in slot_indices {
                if let Some(slot) = slots.get_mut(idx)
                    && slot.is_pending()
                {
                    *slot = ThumbnailSlotState::Preview(sample.clone());
                    self.preview_count.fetch_add(1, Ordering::AcqRel);
                    events.push(StripSampleEvent::Preview { slot: idx, sample: sample.clone() });
                }
            }
        }
        let applied = events.len();
        if applied > 0 {
            {
                let mut stats = lock(&self.stats);
                stats.previews_delivered = stats.previews_delivered.saturating_add(applied);
            }
            for event in events {
                self.emit_event(event);
            }
            self.bump_wake();
        }
        applied
    }

    fn apply_ready(&self, slot_indices: &[usize], sample: &ThumbnailSample) -> usize {
        let mut events = Vec::new();
        {
            let mut slots = lock(&self.slots);
            for &idx in slot_indices {
                if let Some(slot) = slots.get_mut(idx)
                    && !slot.is_settled()
                {
                    let was_preview = slot.is_preview();
                    *slot = ThumbnailSlotState::Ready(sample.clone());
                    if was_preview {
                        self.preview_count.fetch_sub(1, Ordering::AcqRel);
                    }
                    self.ready_count.fetch_add(1, Ordering::AcqRel);
                    self.completed.fetch_add(1, Ordering::AcqRel);
                    events.push(StripSampleEvent::Ready { slot: idx, sample: sample.clone() });
                }
            }
        }
        let applied = events.len();
        if applied > 0 {
            for event in events {
                self.emit_event(event);
            }
            self.bump_wake();
        }
        applied
    }

    fn fail_slots_with(
        &self,
        slot_indices: impl IntoIterator<Item = usize>,
        mut make_error: impl FnMut() -> ThumbnailStripError,
    ) {
        let mut events = Vec::new();
        let mut cached_error: Option<ThumbnailStripError> = None;
        {
            let mut slots = lock(&self.slots);
            for idx in slot_indices {
                if let Some(slot) = slots.get_mut(idx)
                    && !slot.is_settled()
                {
                    let error = cached_error.get_or_insert_with(&mut make_error);
                    let was_preview = slot.is_preview();
                    *slot = ThumbnailSlotState::Failed(error.clone());
                    if was_preview {
                        self.preview_count.fetch_sub(1, Ordering::AcqRel);
                    }
                    self.completed.fetch_add(1, Ordering::AcqRel);
                    events.push(StripSampleEvent::Failed { slot: idx, error: error.clone() });
                }
            }
        }
        if !events.is_empty() {
            for event in events {
                self.emit_event(event);
            }
            self.bump_wake();
        }
    }

    pub(super) fn fail_if_queued(&self, error: &ThumbnailStripError) -> bool {
        if self
            .phase
            .compare_exchange(PHASE_QUEUED, PHASE_RUNNING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.fail_all_unsettled(error, true);
            true
        } else {
            false
        }
    }

    fn fail_all_unsettled(&self, error: &ThumbnailStripError, signal_now: bool) {
        self.fail_slots_with(0..self.timestamps.len(), || error.clone());
        self.finish_done_with(signal_now);
    }

    fn settle_cancelled_remaining(&self, signal_now: bool) {
        let mut events = Vec::new();
        {
            let mut slots = lock(&self.slots);
            for (idx, slot) in slots.iter_mut().enumerate() {
                if !slot.is_settled() {
                    let was_preview = slot.is_preview();
                    *slot = ThumbnailSlotState::Cancelled;
                    if was_preview {
                        self.preview_count.fetch_sub(1, Ordering::AcqRel);
                    }
                    self.completed.fetch_add(1, Ordering::AcqRel);
                    events.push(StripSampleEvent::Cancelled { slot: idx });
                }
            }
        }
        {
            let mut stats = lock(&self.stats);
            stats.cancelled = true;
        }
        for event in events {
            self.emit_event(event);
        }
        self.finish_done_with(signal_now);
    }

    pub(super) fn finish_done(&self) {
        self.finish_done_with(true);
    }

    fn finish_done_with(&self, signal_now: bool) {
        self.phase.store(PHASE_DONE, Ordering::Release);
        let (ready, failed, cancelled) = {
            let slots = lock(&self.slots);
            let mut r = 0usize;
            let mut f = 0usize;
            let mut c = 0usize;
            for slot in slots.iter() {
                match slot {
                    ThumbnailSlotState::Ready(_) => r += 1,
                    ThumbnailSlotState::Failed(_) => f += 1,
                    ThumbnailSlotState::Cancelled => c += 1,
                    ThumbnailSlotState::Pending | ThumbnailSlotState::Preview(_) => {}
                }
            }
            (r, f, c)
        };
        self.emit_event(StripSampleEvent::BatchFinished {
            generation: self.generation,
            ready,
            failed,
            cancelled,
        });
        self.bump_wake();
        #[cfg(not(target_arch = "wasm32"))]
        if signal_now {
            signal_done(&self.done);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = signal_now;
    }

    pub(super) fn run_on_worker(batch: Arc<Self>, pool: &PoolInner) {
        #[cfg(not(target_arch = "wasm32"))]
        struct WorkerDoneGuard(Option<Arc<(Mutex<bool>, Condvar)>>);
        #[cfg(not(target_arch = "wasm32"))]
        impl Drop for WorkerDoneGuard {
            fn drop(&mut self) {
                if let Some(ref done) = self.0 {
                    signal_done(done);
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        let mut done_guard = WorkerDoneGuard(Some(Arc::clone(&batch.done)));
        // Rebind after `done_guard` so `Arc<BatchState>` drops strictly before `done` is signaled,
        // both normally and during unwind.
        let owned_batch = batch;
        let ran = owned_batch.run_inner(pool, false);
        #[cfg(not(target_arch = "wasm32"))]
        if !ran {
            done_guard.0 = None;
        }
        #[cfg(target_arch = "wasm32")]
        let _ = ran;
    }

    pub(super) fn run(&self, pool: &PoolInner) {
        let _ = self.run_inner(pool, true);
    }

    fn run_inner(&self, pool: &PoolInner, signal_now: bool) -> bool {
        if self
            .phase
            .compare_exchange(PHASE_QUEUED, PHASE_RUNNING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }

        struct BatchRunGuard<'a> {
            batch: &'a BatchState,
            signal_now: bool,
        }
        impl Drop for BatchRunGuard<'_> {
            fn drop(&mut self) {
                if self.batch.phase.load(Ordering::Acquire) != PHASE_DONE {
                    if self.batch.cancel.is_cancelled() {
                        self.batch.pool_cancelled_counter.fetch_add(1, Ordering::AcqRel);
                        self.batch.settle_cancelled_remaining(self.signal_now);
                    } else {
                        self.batch.fail_all_unsettled(
                            &ThumbnailStripError::DecodeFailed(
                                "thumbnail strip worker panicked".to_string(),
                            ),
                            self.signal_now,
                        );
                    }
                }
            }
        }
        let _guard = BatchRunGuard { batch: self, signal_now };

        if self.cancel.is_cancelled() {
            pool.total_batches_cancelled.fetch_add(1, Ordering::AcqRel);
            self.settle_cancelled_remaining(signal_now);
            return true;
        }

        let mut session = match pool.checkout_decoder(self.asset_id) {
            Some(existing) => existing,
            None => match pool.factory.open(self.asset_id) {
                Ok(opened) => opened,
                Err(ThumbnailStripError::Cancelled) => {
                    pool.total_batches_cancelled.fetch_add(1, Ordering::AcqRel);
                    self.settle_cancelled_remaining(signal_now);
                    return true;
                }
                Err(err) => {
                    let mapped = match err {
                        ThumbnailStripError::DecoderOpenFailed(_) => err,
                        other => ThumbnailStripError::DecoderOpenFailed(other.to_string()),
                    };
                    pool.total_batches_completed.fetch_add(1, Ordering::AcqRel);
                    self.fail_all_unsettled(&mapped, signal_now);
                    return true;
                }
            },
        };

        if self.cancel.is_cancelled() {
            pool.checkin_decoder(self.asset_id, session);
            pool.total_batches_cancelled.fetch_add(1, Ordering::AcqRel);
            self.settle_cancelled_remaining(signal_now);
            return true;
        }

        let gop_index = session.gop_index();
        let pending_pts: Vec<RationalTime> =
            self.pending_decode.iter().map(|&(_, pts)| pts).collect();
        let plan = plan_gop_batches(&pending_pts, &gop_index, pool.config.fallback_gop_window);
        let seeks_saved = plan.seeks_saved();

        {
            let mut stats = lock(&self.stats);
            stats.gop_batches_planned = plan.batches.len();
            stats.seeks_saved = seeks_saved;
        }
        pool.total_seeks_saved.fetch_add(seeks_saved as u64, Ordering::AcqRel);

        let batch_order = match self.viewport_center {
            Some(center) => plan.batch_order_for_viewport(center),
            None => (0..plan.batches.len()).collect(),
        };

        let mut was_cancelled = false;
        let mut target_slots: HashMap<RationalTime, Vec<usize>> = HashMap::default();
        let mut all_gop_slots: Vec<usize> = Vec::new();
        for batch_idx in batch_order {
            if self.cancel.is_cancelled() {
                was_cancelled = true;
                break;
            }
            let gop_batch = &plan.batches[batch_idx];
            target_slots.clear();
            target_slots.reserve(gop_batch.targets.len());
            all_gop_slots.clear();
            all_gop_slots.reserve(gop_batch.slot_count());

            for target in &gop_batch.targets {
                let mut orig_slots = Vec::with_capacity(target.slots.len());
                for &local_idx in &target.slots {
                    if let Some(&(orig_slot, _)) = self.pending_decode.get(local_idx) {
                        orig_slots.push(orig_slot);
                        all_gop_slots.push(orig_slot);
                    }
                }
                drop(target_slots.insert(target.pts, orig_slots));
            }

            let request = GopDecodeRequest {
                asset_id: self.asset_id,
                seek_pts: gop_batch.seek_pts,
                next_keyframe_pts: gop_batch.next_keyframe_pts,
                targets: gop_batch.target_timestamps(),
                size_spec: self.size_spec,
                emit_keyframe_preview: self.progressive,
            };

            let decode_res = session.decode_gop_batch(&request, &self.cancel, &mut |decoded| {
                self.handle_decoded_frame(
                    pool,
                    decoded,
                    request.seek_pts,
                    &request.targets,
                    &target_slots,
                );
            });

            {
                let mut stats = lock(&self.stats);
                stats.gop_batches_decoded = stats.gop_batches_decoded.saturating_add(1);
            }
            pool.total_gop_batches_executed.fetch_add(1, Ordering::AcqRel);

            match decode_res {
                Ok(()) => {
                    if self.cancel.is_cancelled() {
                        was_cancelled = true;
                        break;
                    }
                    self.fail_slots_with(all_gop_slots.iter().copied(), || {
                        ThumbnailStripError::DecodeFailed(
                            "decoder did not produce frame for requested timestamp".to_string(),
                        )
                    });
                }
                Err(ThumbnailStripError::Cancelled) => {
                    was_cancelled = true;
                    break;
                }
                Err(err) => {
                    if self.cancel.is_cancelled() {
                        was_cancelled = true;
                        break;
                    }
                    self.fail_slots_with(all_gop_slots.iter().copied(), || err.clone());
                }
            }
        }

        pool.checkin_decoder(self.asset_id, session);

        if was_cancelled || self.cancel.is_cancelled() {
            pool.total_batches_cancelled.fetch_add(1, Ordering::AcqRel);
            self.settle_cancelled_remaining(signal_now);
        } else {
            pool.total_batches_completed.fetch_add(1, Ordering::AcqRel);
            self.finish_done_with(signal_now);
        }
        true
    }

    fn handle_decoded_frame(
        &self,
        pool: &PoolInner,
        decoded: DecodedThumbnail,
        seek_pts: RationalTime,
        gop_targets: &[RationalTime],
        target_slots: &HashMap<RationalTime, Vec<usize>>,
    ) {
        if self.cancel.is_cancelled() {
            return;
        }
        let sample = ThumbnailSample {
            asset_id: self.asset_id,
            requested_pts: decoded.requested_pts,
            actual_pts: decoded.actual_pts,
            frame: decoded.frame,
            layout: decoded.layout,
            quality: decoded.quality,
        };
        match sample.quality {
            ThumbnailQuality::Exact => {
                let key =
                    ThumbnailCacheKey::exact(self.asset_id, sample.requested_pts, self.size_spec);
                let _outcome = pool.cache.insert(key, sample.clone());
                if let Some(slots) = target_slots.get(&sample.requested_pts) {
                    let applied = self.apply_ready(slots, &sample);
                    if applied > 0 {
                        let mut stats = lock(&self.stats);
                        stats.frames_decoded = stats.frames_decoded.saturating_add(1);
                    }
                }
            }
            ThumbnailQuality::KeyframePreview => {
                if sample.requested_pts == seek_pts {
                    let key = ThumbnailCacheKey::preview(self.asset_id, seek_pts, self.size_spec);
                    let _outcome = pool.cache.insert(key, sample.clone());
                    for &target_pts in gop_targets {
                        if let Some(slots) = target_slots.get(&target_pts) {
                            let mut preview_sample = sample.clone();
                            preview_sample.requested_pts = target_pts;
                            let _ = self.apply_preview(slots, &preview_sample);
                        }
                    }
                } else {
                    let key = ThumbnailCacheKey::preview(
                        self.asset_id,
                        sample.requested_pts,
                        self.size_spec,
                    );
                    let _outcome = pool.cache.insert(key, sample.clone());
                    if let Some(slots) = target_slots.get(&sample.requested_pts) {
                        let _ = self.apply_preview(slots, &sample);
                    }
                }
            }
        }
    }
}

struct StripHandleInner {
    state: Arc<BatchState>,
}

impl Drop for StripHandleInner {
    fn drop(&mut self) {
        self.state.cancel();
    }
}

/// Handle to a running or completed `samples_at_timestamps` strip batch.
///
/// Cheap to clone (`Arc`). Dropping the last clone cancels any remaining unsettled timestamps so
/// scrolled-out filmstrips release decoder capacity immediately.
#[derive(Clone)]
pub struct ThumbnailStripHandle {
    inner: Arc<StripHandleInner>,
}

impl fmt::Debug for ThumbnailStripHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailStripHandle")
            .field("len", &self.len())
            .field("completed", &self.completed())
            .field("ready", &self.ready_count())
            .field("previews", &self.preview_count())
            .field("is_done", &self.is_done())
            .field("is_cancelled", &self.is_cancelled())
            .finish()
    }
}

impl ThumbnailStripHandle {
    pub(super) fn from_state(state: Arc<BatchState>) -> Self {
        Self { inner: Arc::new(StripHandleInner { state }) }
    }

    /// Total number of requested timestamp slots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.state.timestamps.len()
    }

    /// Returns `true` when zero timestamps were requested.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.state.timestamps.is_empty()
    }

    /// Returns `true` once every slot has reached a terminal state.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.inner.state.phase.load(Ordering::Acquire) == PHASE_DONE
    }

    /// Returns `true` if this batch was cancelled explicitly or via scope/global generation.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.state.cancel.is_cancelled()
    }

    /// Number of slots settled (`Ready`, `Failed`, or `Cancelled`).
    #[must_use]
    pub fn completed(&self) -> usize {
        self.inner.state.completed.load(Ordering::Acquire)
    }

    /// Number of slots currently in [`ThumbnailSlotState::Ready`].
    #[must_use]
    pub fn ready_count(&self) -> usize {
        self.inner.state.ready_count.load(Ordering::Acquire)
    }

    /// Number of slots currently displaying a progressive [`ThumbnailSlotState::Preview`].
    #[must_use]
    pub fn preview_count(&self) -> usize {
        self.inner.state.preview_count.load(Ordering::Acquire)
    }

    /// Generation under which this batch was issued (scope generation if scoped, else global).
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.inner.state.generation
    }

    /// Original requested timestamps in caller slot order.
    #[must_use]
    pub fn requested_timestamps(&self) -> &[RationalTime] {
        &self.inner.state.timestamps
    }

    /// Clones the current [`ThumbnailSlotState`] for `index`, or `None` if out of bounds.
    #[must_use]
    pub fn slot(&self, index: usize) -> Option<ThumbnailSlotState> {
        lock(&self.inner.state.slots).get(index).cloned()
    }

    /// Snapshots all slot states in caller order.
    #[must_use]
    pub fn slots(&self) -> Vec<ThumbnailSlotState> {
        lock(&self.inner.state.slots).clone()
    }

    /// Returns per-batch GOP planning, seek-saving, and cache-hit statistics.
    #[must_use]
    pub fn stats(&self) -> StripBatchStats {
        *lock(&self.inner.state.stats)
    }

    /// Installs or replaces the [`rune_core::Waker`] notified on progress and completion.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.inner.state.waker.set(waker);
        let wake_gen = self.inner.state.wake_gen.load(Ordering::Acquire);
        self.inner.state.tell_caught(wake_gen);
    }

    /// Cancels any timestamps not yet decoded. Already-ready slots remain readable.
    pub fn cancel(&self) {
        self.inner.state.cancel();
    }

    /// Blocks the calling thread until every slot settles on native targets. Non-blocking on
    /// `wasm32`.
    pub fn wait(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (done_lock, done_cv) = &*self.inner.state.done;
            let mut done = lock(done_lock);
            while !*done {
                done = done_cv.wait(done).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn signal_done(done: &(Mutex<bool>, Condvar)) {
    let mut flag = lock(&done.0);
    *flag = true;
    done.1.notify_all();
}
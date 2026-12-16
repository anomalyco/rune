//! Consumer-side queries for [`ThreadedPresenter`]: sync, hit tests, published frames, stats, and fences.

use std::sync::Arc;

use rune_core::sync::lock_unpoisoned;

use super::{Command, ThreadedPresenter};
use crate::feedback::{MAX_RELEASED_FENCES, PresenterFeedback};
use crate::frame::{FrameStatus, FrameTiming, PresentCadenceStats, PresentedFrame};
use crate::machine::PresentState;
use crate::query::{HitOutcome, HitQuery};
#[cfg(any(feature = "retained-layers", test))]
use crate::query::{HitRejectReason, HitTimestampTrust};
#[cfg(any(feature = "retained-layers", test))]
use crate::registry::TargetRegistry;
use crate::types::{FrameId, ResourceFence};

impl ThreadedPresenter {
    /// Blocks until the presenter thread finishes processing all commands submitted before this
    /// call (including any `FrameObserver` callbacks). Returns `false` if shut down or if the
    /// worker thread terminated unexpectedly.
    pub fn sync(&self) -> bool {
        let ticket = {
            let mut guard = lock_unpoisoned(&self.inbox.state);
            if guard.shutdown {
                return false;
            }
            guard.next_sync_ticket = guard.next_sync_ticket.saturating_add(1);
            let t = guard.next_sync_ticket;
            guard.queue.push_back(Command::Sync { ticket: t });
            self.inbox.wake.notify_one();
            t
        };

        let mut pub_guard = lock_unpoisoned(&self.published.state);
        while pub_guard.sync_done < ticket && !pub_guard.stopped {
            pub_guard = match self.published.changed.wait(pub_guard) {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
        }
        pub_guard.sync_done >= ticket
    }

    /// Resolves a pointer query immediately against the published bounded history ring without
    /// waiting for the presenter thread's next tick.
    pub fn hit_test(&self, query: &HitQuery) -> HitOutcome {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.hit_test(query, &guard.targets)
    }

    #[cfg(any(feature = "retained-layers", test))]
    pub(crate) fn select_frame_for_query(
        &self,
        query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust, Arc<TargetRegistry>), HitRejectReason>
    {
        let guard = lock_unpoisoned(&self.published.state);
        let (frame, trust) = guard.history.select_frame_for_query(query)?;
        Ok((frame, trust, Arc::clone(&guard.targets)))
    }

    pub fn state(&self) -> PresentState {
        let guard = lock_unpoisoned(&self.published.state);
        guard.state
    }

    pub fn is_idle(&self) -> bool {
        self.state().is_idle()
    }

    /// Zero-copy `Arc` handle to the latest published frame.
    pub fn latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.latest().cloned()
    }

    /// Zero-copy `Arc` handle to the retained published frame matching `frame_id`, if still in the
    /// bounded history ring.
    pub fn frame(&self, frame_id: FrameId) -> Option<Arc<PresentedFrame>> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.get(frame_id).cloned()
    }

    pub fn frame_status(&self, frame_id: FrameId) -> Option<FrameStatus> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.status_of(frame_id)
    }

    pub fn frame_timing(&self, frame_id: FrameId) -> Option<FrameTiming> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.timing_of(frame_id)
    }

    /// Returns owned snapshots of all retained frames materialized with their current status/timing.
    pub fn recent_frames(&self) -> Vec<PresentedFrame> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.materialize_all()
    }

    pub fn history_evictions(&self) -> u64 {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.evictions()
    }

    pub fn stats(&self) -> PresentCadenceStats {
        let guard = lock_unpoisoned(&self.published.state);
        guard.stats.clone()
    }

    /// Number of non-spurious work/timer wakeups executed by the presenter thread.
    /// Remains constant while [`PresentState::Idle`].
    pub fn worker_wakeups(&self) -> u64 {
        let guard = lock_unpoisoned(&self.published.state);
        guard.worker_wakeups
    }

    pub fn active_fence_count(&self) -> usize {
        let guard = lock_unpoisoned(&self.published.state);
        guard.active_fences
    }

    pub fn drain_feedback(&self) -> Vec<PresenterFeedback> {
        let mut guard = lock_unpoisoned(&self.published.state);
        let mut out: Vec<PresenterFeedback> = guard.feedback.drain(..).collect();
        if guard.feedback.capacity() > 256 {
            guard.feedback.shrink_to(64);
        }
        let fences = guard.released_fences.drain_all(|_| true);
        if !fences.is_empty() {
            out.push(PresenterFeedback::ResourcesReleased { fences });
        }
        out
    }

    /// `true` when un-drained released GPU resource fences spilled past `4,096` into overflow.
    pub fn has_fence_backpressure(&self) -> bool {
        let guard = lock_unpoisoned(&self.published.state);
        guard.released_fences.has_backpressure()
    }

    /// Number of pending released GPU resource fence tokens across primary and overflow buffers.
    pub fn pending_released_fence_count(&self) -> usize {
        let guard = lock_unpoisoned(&self.published.state);
        guard.released_fences.pending_len()
    }

    /// Drains all unpinned released resource fences losslessly (primary + overflow).
    pub fn drain_released_fences(&self) -> Vec<ResourceFence> {
        let mut guard = lock_unpoisoned(&self.published.state);
        guard.released_fences.drain_all(|_| true)
    }

    /// Drains up to `max_count` unpinned released resource fences without discarding the rest.
    pub fn drain_released_fences_batch(&self, max_count: usize) -> Vec<ResourceFence> {
        let mut guard = lock_unpoisoned(&self.published.state);
        guard
            .released_fences
            .drain_batch(max_count, |_| true, MAX_RELEASED_FENCES)
    }
}

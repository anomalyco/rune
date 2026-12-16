//! Host scanout feedback correlation and presented-frame confirmation for [`PresentBridge`].

use rune_core::time::Instant;

use super::super::latch::used;
use super::super::{Executor, MAX_PENDING_HOST_FRAMES, PendingHostFrame, PresentBridge};
use crate::frame::FrameStatus;
use crate::types::FrameId;

#[cfg(not(target_arch = "wasm32"))]
fn sync_if_ok<T, E>(
    t: &crate::threaded::ThreadedPresenter,
    f: impl FnOnce(&crate::threaded::ThreadedPresenter) -> Result<T, E>,
) -> bool {
    f(t).is_ok() && {
        let _ = t.sync();
        true
    }
}

impl PresentBridge {
    /// Records predicted scanout target (`presents_at` matching `FrameEncoded::presents_at()`) and
    /// correlates `(frame_seq, drawable_seq)` with the currently composited [`FrameId`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn note_host_frame_encoded(
        &mut self,
        frame_seq: Option<u64>,
        drawable_seq: Option<u64>,
        presents_at: Option<Instant>,
    ) {
        if !used() {
            return;
        }
        self.note_host_frame_encoded_cold(frame_seq, drawable_seq, presents_at);
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn note_host_frame_encoded_cold(
        &mut self,
        frame_seq: Option<u64>,
        drawable_seq: Option<u64>,
        presents_at: Option<Instant>,
    ) {
        let Some(present_frame_id) = self.last_composited_frame_id else {
            return;
        };
        self.note_host_frame_encoded_for_id_cold(
            present_frame_id,
            frame_seq,
            drawable_seq,
            presents_at,
        );
    }

    /// Records predicted scanout target and `(frame_seq, drawable_seq)` correlation for the
    /// exact `present_frame_id` latched when this frame was prepared (never re-querying latest).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn note_host_frame_encoded_for_id(
        &mut self,
        present_frame_id: FrameId,
        frame_seq: Option<u64>,
        drawable_seq: Option<u64>,
        presents_at: Option<Instant>,
    ) {
        if !used() {
            return;
        }
        self.note_host_frame_encoded_for_id_cold(
            present_frame_id,
            frame_seq,
            drawable_seq,
            presents_at,
        );
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn note_host_frame_encoded_for_id_cold(
        &mut self,
        present_frame_id: FrameId,
        frame_seq: Option<u64>,
        drawable_seq: Option<u64>,
        presents_at: Option<Instant>,
    ) {
        // Stamp predicted scanout deadline at most once per FrameId so re-presenting an unchanged
        // settled frame does not push its display deadline forward to a future vsync.
        if let Some(target) = presents_at
            && self.last_target_stamped_frame_id != Some(present_frame_id)
        {
            let target_s = self.secs_for_instant(target);
            if self.set_frame_target_present(present_frame_id, target_s) {
                self.last_target_stamped_frame_id = Some(present_frame_id);
            }
        }
        if frame_seq.is_none() && drawable_seq.is_none() {
            return;
        }
        if self.pending_present.len() >= MAX_PENDING_HOST_FRAMES {
            self.pending_present.pop_front();
        }
        self.pending_present.push_back(PendingHostFrame {
            frame_seq,
            drawable_seq,
            present_frame_id,
        });
    }

    /// Stamps `frame_id`'s predicted scanout deadline directly from [`crate::timing::encoded::FrameEncoded`].
    #[inline]
    pub fn record_frame_encoded(
        &mut self,
        frame_id: FrameId,
        encoded: &crate::timing::encoded::FrameEncoded,
    ) -> bool {
        used() && self.record_frame_encoded_cold(frame_id, encoded)
    }

    #[cold]
    #[inline(never)]
    fn record_frame_encoded_cold(
        &mut self,
        frame_id: FrameId,
        encoded: &crate::timing::encoded::FrameEncoded,
    ) -> bool {
        encoded.presents_at().is_some_and(|target| {
            let target_s = self.secs_for_instant(target);
            self.set_frame_target_present_cold(frame_id, target_s)
        })
    }

    /// Feeds [`crate::timing::presented::FramePresented`] feedback into the presenter for `frame_id`.
    ///
    /// Leaves the frame `Submitted` when `presented.presented_at()` is `None` (matching `#4728`
    /// semantics for swap chains like DXGI that can omit overwritten timestamps).
    #[inline]
    pub fn record_frame_presented(
        &mut self,
        frame_id: FrameId,
        presented: &crate::timing::presented::FramePresented,
    ) -> bool {
        used() && self.record_frame_presented_cold(frame_id, presented)
    }

    #[cold]
    #[inline(never)]
    fn record_frame_presented_cold(
        &mut self,
        frame_id: FrameId,
        presented: &crate::timing::presented::FramePresented,
    ) -> bool {
        presented.presented_at().is_some_and(|actual| {
            let actual_s = self.secs_for_instant(actual);
            self.confirm_presented_cold(frame_id, actual_s)
        })
    }

    /// Applies a completed platform drawable outcome (`Presented(Some(at))`, `Presented(None)`, or
    /// explicit compositor `Discarded`) by matching `drawable_seq` in `pending_present`.
    /// Matches a [`crate::timing::presented::FramePresented`] by its correlated [`crate::timing::encoded::FrameEncoded::seq`].
    fn take_pending_present(
        &mut self,
        pred: impl Fn(&PendingHostFrame) -> bool,
    ) -> Option<PendingHostFrame> {
        let pos = self.pending_present.iter().position(pred)?;
        self.pending_present.remove(pos)
    }

    #[inline]
    pub fn record_frame_presented_by_seq(
        &mut self,
        presented: &crate::timing::presented::FramePresented,
    ) -> bool {
        used() && self.record_frame_presented_by_seq_cold(presented)
    }

    #[cold]
    #[inline(never)]
    fn record_frame_presented_by_seq_cold(
        &mut self,
        presented: &crate::timing::presented::FramePresented,
    ) -> bool {
        let Some(entry) = self.take_pending_present(|p| p.frame_seq == Some(presented.seq()))
        else {
            return false;
        };
        self.record_frame_presented_cold(entry.present_frame_id, presented)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub fn apply_drawable_outcome(
        &mut self,
        drawable_seq: u64,
        outcome: crate::timing::presented::PresentedOutcome,
    ) -> bool {
        used() && self.apply_drawable_outcome_cold(drawable_seq, outcome)
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn apply_drawable_outcome_cold(
        &mut self,
        drawable_seq: u64,
        outcome: crate::timing::presented::PresentedOutcome,
    ) -> bool {
        let Some(entry) = self.take_pending_present(|p| p.drawable_seq == Some(drawable_seq))
        else {
            return false;
        };
        use crate::timing::presented::PresentedOutcome;
        let id = entry.present_frame_id;
        match outcome {
            PresentedOutcome::Presented(Some(actual)) => {
                let actual_s = self.secs_for_instant(actual);
                self.confirm_presented(id, actual_s)
            }
            PresentedOutcome::Presented(None) => {
                // Keep `Submitted` status; retire GPU fences for completed slot without discarding.
                self.retire_gpu_frame(id);
                false
            }
            PresentedOutcome::Discarded => {
                // Only discard a FrameId when no sibling drawable for that same settled FrameId is
                // still pending and it has not already been confirmed on screen.
                let keep = self
                    .pending_present
                    .iter()
                    .any(|p| p.present_frame_id == id)
                    || self.frame_status(id) == Some(FrameStatus::Confirmed);
                !keep && self.mark_discarded(id)
            }
        }
    }

    #[inline]
    pub fn set_frame_target_present(&mut self, frame_id: FrameId, target_present_s: f64) -> bool {
        used() && self.set_frame_target_present_cold(frame_id, target_present_s)
    }

    #[cold]
    #[inline(never)]
    fn set_frame_target_present_cold(&mut self, frame_id: FrameId, target_present_s: f64) -> bool {
        dispatch_exec!(
            &mut self.executor,
            p => p.set_frame_target_present(frame_id, target_present_s),
            t => t.set_frame_target_present(frame_id, target_present_s).is_ok()
        )
    }

    #[inline]
    pub fn confirm_presented(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        used() && self.confirm_presented_cold(frame_id, actual_present_s)
    }

    #[cold]
    #[inline(never)]
    fn confirm_presented_cold(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        let ok = dispatch_exec!(
            &mut self.executor,
            p => p.confirm_presented(frame_id, actual_present_s),
            t => sync_if_ok(t, |t| t.confirm_presented(frame_id, actual_present_s))
        );
        if ok
            && !self.has_confirmed_frame
            && self.frame_status(frame_id) == Some(FrameStatus::Confirmed)
        {
            self.has_confirmed_frame = true;
        }
        ok
    }

    #[inline]
    pub fn mark_discarded(&mut self, frame_id: FrameId) -> bool {
        used() && self.mark_discarded_cold(frame_id)
    }

    #[cold]
    #[inline(never)]
    fn mark_discarded_cold(&mut self, frame_id: FrameId) -> bool {
        dispatch_exec!(
            &mut self.executor,
            p => p.mark_discarded(frame_id),
            t => sync_if_ok(t, |t| t.mark_discarded(frame_id))
        )
    }

    /// Marks every `FrameId` in `lo..=hi` (excluding `keep`) discarded using at most one worker
    /// sync round-trip, clamped to the newest `2 * MAX_HISTORY_CAPACITY` frames so long pauses
    /// never overflow the bounded worker control queue.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn mark_discarded_range(&mut self, lo: FrameId, hi: FrameId, keep: &[FrameId]) {
        if !used() {
            return;
        }
        self.mark_discarded_range_cold(lo, hi, keep);
    }

    #[cold]
    #[inline(never)]
    #[cfg(not(target_arch = "wasm32"))]
    fn mark_discarded_range_cold(&mut self, lo: FrameId, hi: FrameId, keep: &[FrameId]) {
        if hi.0 < lo.0 {
            return;
        }
        let max_span = (crate::types::MAX_HISTORY_CAPACITY as u64).saturating_mul(2);
        let start = hi.0.saturating_sub(max_span).max(lo.0);
        match &mut self.executor {
            Executor::Inline(p) => {
                for raw in start..=hi.0 {
                    let id = FrameId(raw);
                    if !keep.contains(&id) {
                        let _ = p.mark_discarded(id);
                    }
                }
            }
            Executor::Threaded(t) => {
                let mut sent = false;
                for raw in start..=hi.0 {
                    let id = FrameId(raw);
                    if !keep.contains(&id) && t.mark_discarded(id).is_ok() {
                        sent = true;
                    }
                }
                if sent {
                    let _ = t.sync();
                }
            }
        }
    }

    #[inline]
    pub fn retire_gpu_frame(&mut self, frame_id: FrameId) {
        if !used() {
            return;
        }
        self.retire_gpu_frame_cold(frame_id);
    }

    #[cold]
    #[inline(never)]
    fn retire_gpu_frame_cold(&mut self, frame_id: FrameId) {
        dispatch_exec!(
            &mut self.executor,
            p => p.retire_gpu_frame(frame_id),
            t => { t.retire_gpu_frame(frame_id).ok(); }
        );
    }
}

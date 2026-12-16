//! Priority-bounded presenter feedback queue and lossless deduplicated resource fence release
//! buffers with soft-cap backpressure and secondary overflow draining.

use std::collections::VecDeque;

use super::geom::PrefetchHint;
use super::patch::{FallbackRejection, ScrollReport, SnapshotReason};
use super::types::{FrameId, ResourceFence};

/// Upper bound on buffered non-fence feedback notifications so a stalled app cannot grow unbounded.
pub(crate) const MAX_FEEDBACK_QUEUE: usize = 1024;

/// Soft batch capacity for [`ReleasedFenceQueue`]'s primary buffer.
///
/// Released GPU resource fence tokens past this threshold spill losslessly into the secondary
/// overflow store and raise backpressure (`has_backpressure() == true`) instead of discarding
/// tokens, so un-drained GPU textures or atlas slots can never leak permanently.
pub(crate) const MAX_RELEASED_FENCES: usize = 4096;

/// Advisory and lifecycle feedback produced by a presenter for the app thread.
#[derive(Clone, Debug, PartialEq)]
pub enum PresenterFeedback {
    /// Incremental stream invalidated; app should submit a fresh authoritative [`crate::SceneSnapshot`].
    SnapshotRequested { reason: SnapshotReason },
    /// GPU/atlas resource tokens no longer pinned by the committed scene or any in-flight GPU frame.
    ResourcesReleased { fences: Vec<ResourceFence> },
    /// Cumulative presenter scroll state used by the app to build [`crate::ScrollCommitCorrection`].
    ScrollUpdated(ScrollReport),
    /// Velocity-projected advisory asking the app to expand a layer's [`crate::PopulatedRange`].
    PrefetchRequested(PrefetchHint),
    /// Opt-in layer carried an excluded Phase 1 trait and remained on the standard paint path.
    LayerFallback(FallbackRejection),
    /// Active spring and scroll momentum settled; presenter transitioned to [`crate::PresentState::Idle`].
    Settled { frame_id: FrameId, at_s: f64 },
}

#[inline]
fn is_critical_feedback(item: &PresenterFeedback) -> bool {
    matches!(
        item,
        PresenterFeedback::SnapshotRequested { .. } | PresenterFeedback::ResourcesReleased { .. }
    )
}

/// Inserts `item` into a bounded feedback queue using priority eviction so lower-priority
/// advisories (`ScrollUpdated`, `PrefetchRequested`, `Settled`, `LayerFallback`) can NEVER evict
/// a pending `SnapshotRequested` or `ResourcesReleased` notification.
pub(crate) fn push_feedback_bounded(
    queue: &mut VecDeque<PresenterFeedback>,
    item: PresenterFeedback,
    max_len: usize,
) {
    let cap = max_len.max(1);
    if queue.len() >= cap {
        if let Some(pos) = queue.iter().position(|f| {
            matches!(
                f,
                PresenterFeedback::ScrollUpdated(_) | PresenterFeedback::PrefetchRequested(_)
            )
        }) {
            queue.remove(pos);
        } else if let Some(pos) = queue.iter().position(|f| {
            matches!(
                f,
                PresenterFeedback::Settled { .. } | PresenterFeedback::LayerFallback(_)
            )
        }) {
            queue.remove(pos);
        } else if is_critical_feedback(&item) {
            if let Some(pos) = queue
                .iter()
                .position(|f| matches!(f, PresenterFeedback::SnapshotRequested { .. }))
            {
                queue.remove(pos);
            } else {
                queue.pop_front();
            }
        } else {
            // Preserve critical recovery/release entries by dropping the incoming advisory.
            return;
        }
    }
    queue.push_back(item);
}

/// Lossless, deduplicated queue for released GPU [`ResourceFence`] tokens.
///
/// Keeps up to `MAX_RELEASED_FENCES` (`4,096`) sorted tokens in `primary`. Any unique released
/// tokens beyond `soft_cap` spill into `overflow` (setting `has_backpressure() == true`) rather
/// than being dropped, and remain drainable either in bounded chunks via [`Self::drain_batch`] or
/// all at once via [`Self::drain_all`]. When empty or below hysteresis thresholds, backing buffers
/// shrink cleanly.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReleasedFenceQueue {
    primary: Vec<ResourceFence>,
    overflow: Vec<ResourceFence>,
}

impl ReleasedFenceQueue {
    /// Returns `true` when unique un-drained released fences exceeded `MAX_RELEASED_FENCES` and
    /// spilled into the lossless secondary overflow buffer.
    #[inline]
    pub(crate) fn has_backpressure(&self) -> bool {
        !self.overflow.is_empty()
    }

    /// Total pending unique released fence tokens across primary and overflow buffers.
    #[inline]
    pub(crate) fn pending_len(&self) -> usize {
        self.primary.len().saturating_add(self.overflow.len())
    }

    /// Appends released resource fences with deduplication, pruning any re-pinned token before
    /// spilling excess unique tokens losslessly into `overflow`.
    pub(crate) fn push_filtering(
        &mut self,
        mut incoming: Vec<ResourceFence>,
        soft_cap: usize,
        is_released: impl Fn(ResourceFence) -> bool,
    ) {
        if incoming.is_empty() {
            return;
        }
        let cap = soft_cap.max(1);
        self.primary.append(&mut incoming);
        if self.primary.len() > 64 || !self.overflow.is_empty() {
            rune_core::sort::small_sort_unstable_by(&mut self.primary, |a, b| a < b);
            self.primary.dedup();
        }
        if self.primary.len() > cap || !self.overflow.is_empty() {
            self.primary.retain(|&f| is_released(f));
            self.overflow.retain(|&f| is_released(f));
            if !self.overflow.is_empty() {
                self.primary.append(&mut self.overflow);
                rune_core::sort::small_sort_unstable_by(&mut self.primary, |a, b| a < b);
                self.primary.dedup();
            }
            if self.primary.len() > cap {
                self.overflow = self.primary.split_off(cap);
            } else {
                self.shrink_empty_overflow();
            }
        }
    }

    /// Filters out tokens that were re-pinned before draining, promoting overflow back into
    /// `primary` up to `soft_cap`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn retain(&mut self, is_released: impl Fn(ResourceFence) -> bool, soft_cap: usize) {
        if self.primary.is_empty() && self.overflow.is_empty() {
            return;
        }
        self.primary.retain(|&f| is_released(f));
        if !self.overflow.is_empty() {
            self.overflow.retain(|&f| is_released(f));
            self.promote_overflow(soft_cap.max(1));
        }
    }

    /// Drains every sorted, deduplicated fence across both `primary` and `overflow`, keeping only
    /// tokens with `is_released(fence) == true`, with `shrink_to` hysteresis. Never drops tokens.
    pub(crate) fn drain_all(
        &mut self,
        is_released: impl Fn(ResourceFence) -> bool,
    ) -> Vec<ResourceFence> {
        if self.primary.is_empty() && self.overflow.is_empty() {
            return Vec::new();
        }
        let mut out = core::mem::take(&mut self.primary);
        if !self.overflow.is_empty() {
            let mut extra = core::mem::take(&mut self.overflow);
            out.append(&mut extra);
        }
        rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a < b);
        out.dedup();
        out.retain(|&f| is_released(f));
        if out.capacity() > 256 && out.len() <= 64 {
            out.shrink_to(64);
        }
        out
    }

    /// Secondary bounded drain returning up to `max_count` unique released fences per call while
    /// preserving all remaining tokens in `primary`/`overflow` without loss.
    pub(crate) fn drain_batch(
        &mut self,
        max_count: usize,
        is_released: impl Fn(ResourceFence) -> bool,
        soft_cap: usize,
    ) -> Vec<ResourceFence> {
        if max_count == 0 || (self.primary.is_empty() && self.overflow.is_empty()) {
            return Vec::new();
        }
        let cap = soft_cap.max(1);
        rune_core::sort::small_sort_unstable_by(&mut self.primary, |a, b| a < b);
        self.primary.dedup();
        self.primary.retain(|&f| is_released(f));
        if self.primary.len() < max_count && !self.overflow.is_empty() {
            self.overflow.retain(|&f| is_released(f));
            self.primary.append(&mut self.overflow);
            rune_core::sort::small_sort_unstable_by(&mut self.primary, |a, b| a < b);
            self.primary.dedup();
        }
        let take = max_count.min(self.primary.len());
        let out: Vec<ResourceFence> = self.primary.drain(..take).collect();
        self.promote_overflow(cap);
        if self.primary.len() > cap {
            let mut tail = self.primary.split_off(cap);
            if self.overflow.is_empty() {
                self.overflow = tail;
            } else {
                tail.append(&mut self.overflow);
                rune_core::sort::small_sort_unstable_by(&mut tail, |a, b| a < b);
                tail.dedup();
                self.overflow = tail;
            }
        }
        if self.primary.capacity() > 256 && self.primary.len() <= 64 {
            self.primary.shrink_to(64);
        }
        out
    }

    fn promote_overflow(&mut self, cap: usize) {
        if self.overflow.is_empty() {
            self.shrink_empty_overflow();
            return;
        }
        let room = cap.saturating_sub(self.primary.len());
        if room > 0 {
            let move_n = room.min(self.overflow.len());
            self.primary.extend(self.overflow.drain(..move_n));
        }
        self.shrink_empty_overflow();
    }

    #[inline]
    fn shrink_empty_overflow(&mut self) {
        if self.overflow.is_empty() && self.overflow.capacity() > 0 {
            self.overflow = Vec::new();
        }
    }
}

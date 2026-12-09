//! Priority-bounded presenter feedback queue and deduplicated resource fence release buffers.

use std::collections::VecDeque;

use super::geom::PrefetchHint;
use super::patch::{FallbackRejection, ScrollReport, SnapshotReason};
use super::types::{FrameId, ResourceFence};

/// Upper bound on buffered non-fence feedback notifications so a stalled app cannot grow unbounded.
pub(crate) const MAX_FEEDBACK_QUEUE: usize = 1024;

/// Upper bound on buffered released resource fence tokens before oldest entries drop.
pub(crate) const MAX_RELEASED_FENCES: usize = 4096;

/// Advisory and lifecycle feedback produced by a presenter for the app thread.
#[derive(Clone, Debug, PartialEq)]
pub enum PresenterFeedback {
    /// Incremental stream invalidated; app should submit a fresh authoritative [`crate::present::SceneSnapshot`].
    SnapshotRequested { reason: SnapshotReason },
    /// GPU/atlas resource tokens no longer pinned by the committed scene or any in-flight GPU frame.
    ResourcesReleased { fences: Vec<ResourceFence> },
    /// Cumulative presenter scroll state used by the app to build [`crate::present::ScrollCommitCorrection`].
    ScrollUpdated(ScrollReport),
    /// Velocity-projected advisory asking the app to expand a layer's [`crate::present::PopulatedRange`].
    PrefetchRequested(PrefetchHint),
    /// Opt-in layer carried an excluded Phase 1 trait and remained on the standard paint path.
    LayerFallback(FallbackRejection),
    /// Active spring and scroll momentum settled; presenter transitioned to [`crate::present::PresentState::Idle`].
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

/// Appends released resource fences with deduplication and a hard capacity ceiling.
pub(crate) fn push_released_fences_bounded(
    buf: &mut Vec<ResourceFence>,
    mut incoming: Vec<ResourceFence>,
    max_len: usize,
) {
    if incoming.is_empty() {
        return;
    }
    buf.append(&mut incoming);
    if buf.len() > 64 {
        buf.sort_unstable();
        buf.dedup();
    }
    if buf.len() > max_len {
        let drop_n = buf.len() - max_len;
        buf.drain(..drop_n);
    }
}

/// Drains sorted, deduplicated fences with `shrink_to` hysteresis, filtering out any token that
/// was re-pinned before draining (`is_released(fence) == false`).
pub(crate) fn drain_fences_with_hysteresis(
    buf: &mut Vec<ResourceFence>,
    is_released: impl Fn(ResourceFence) -> bool,
) -> Vec<ResourceFence> {
    if buf.is_empty() {
        return Vec::new();
    }
    let mut out = core::mem::take(buf);
    out.sort_unstable();
    out.dedup();
    out.retain(|&f| is_released(f));
    if out.capacity() > 256 && out.len() <= 64 {
        out.shrink_to(64);
    }
    out
}

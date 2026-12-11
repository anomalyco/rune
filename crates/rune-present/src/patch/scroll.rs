//! Scroll commit and progress reports exchanged between the app and the presenter.

use rune_motion::Vec2;

use crate::geom::ClampedEdges;
use crate::types::RetainedLayerId;

#[cfg(doc)]
use crate::geom::PopulatedRange;
#[cfg(doc)]
use super::PropertyUpdate;

/// How an app-committed scroll offset merges with in-flight presenter scroll deltas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScrollCommitMode {
    /// Preserve unacknowledged presenter scroll delta (`presenter_delta_total - acked_delta`)
    /// on top of `committed_offset` so layout anchor adjustments apply without double-scrolling.
    #[default]
    Reconcile,
    /// Authoritative programmatic jump: discard momentum, rebase cumulative delta to zero,
    /// advance `scroll_epoch`, and snap to `committed_offset` (still clamped to [`PopulatedRange`]).
    AuthoritativeJump,
}

/// App-thread scroll commit correction sent inside a [`PropertyUpdate::ScrollCommit`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollCommitCorrection {
    /// Scroll offset committed by the app (including any anchor correction).
    pub committed_offset: Vec2,
    /// Cumulative presenter scroll delta already folded into `committed_offset`, copied from
    /// the latest [`ScrollReport::cumulative_presenter_delta`] processed by the app.
    pub acked_presenter_delta: [f64; 2],
    /// Monotonic scroll epoch fencing out pre-snapshot and pre-jump acknowledgements.
    /// For [`ScrollCommitMode::AuthoritativeJump`], `0` applies unconditionally.
    pub scroll_epoch: u64,
    /// Monotonic [`ScrollReport::seq`] acknowledged by this commit.
    pub acked_seq: u64,
    pub mode: ScrollCommitMode,
}

impl ScrollCommitCorrection {
    /// Builds a reconciling correction from the last [`ScrollReport`] folded into `committed_offset`.
    #[inline]
    pub fn reconcile_from(report: &ScrollReport, committed_offset: Vec2) -> Self {
        Self {
            committed_offset,
            acked_presenter_delta: report.cumulative_presenter_delta,
            scroll_epoch: report.scroll_epoch,
            acked_seq: report.seq,
            mode: ScrollCommitMode::Reconcile,
        }
    }

    /// Builds an unconditional authoritative jump canceling active momentum and rebasing delta.
    #[inline]
    pub fn authoritative_jump(committed_offset: Vec2, acked_seq: u64) -> Self {
        Self::authoritative_jump_in_epoch(committed_offset, 0, acked_seq)
    }

    /// Builds an epoch-fenced authoritative jump rejected if `scroll_epoch` predates the live epoch.
    #[inline]
    pub fn authoritative_jump_in_epoch(
        committed_offset: Vec2,
        scroll_epoch: u64,
        acked_seq: u64,
    ) -> Self {
        Self {
            committed_offset,
            acked_presenter_delta: [0.0, 0.0],
            scroll_epoch,
            acked_seq,
            mode: ScrollCommitMode::AuthoritativeJump,
        }
    }
}

/// Scroll progress emitted by the presenter so the app can reconcile commits without double-applying
/// already-presented scroll deltas or mixing pre/post-recovery epochs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollReport {
    pub layer: RetainedLayerId,
    /// Monotonic epoch of the scroll track that produced this report.
    pub scroll_epoch: u64,
    pub seq: u64,
    pub presented_offset: Vec2,
    pub cumulative_presenter_delta: [f64; 2],
    pub velocity: Vec2,
    pub clamped_edges: ClampedEdges,
}

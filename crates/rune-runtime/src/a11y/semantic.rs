//! Monotonic accessibility tree revisions (`SemanticRevision`) and runtime-side action fencing
//! (`SemanticActionFence`, `SemanticActionRejection`, `QueuedActionFence`).

use std::fmt;

use rune_a11y::NodeId as AkId;
use rune_motion::NodeId;

/// Monotonic per-runtime revision assigned to each emitted accessibility `TreeUpdate`.
///
/// `SemanticRevision::NONE` (`0`) indicates no tree update has been emitted yet (or a link has been
/// deactivated before publishing a fresh tree). Revisions assigned to updates start at `1` and
/// never reset backwards across deactivation/reactivation or surface re-adoption on the same
/// runtime, so stale actions from an earlier client generation never collide with a new one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[doc(hidden)] pub struct SemanticRevision(u64);

impl SemanticRevision {
    /// Sentinel representing the absence of any published revision.
    #[doc(hidden)] pub const NONE: Self = Self(0);

    /// Wraps a raw revision counter.
    #[inline]
    #[doc(hidden)] pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// True when no revision has been published (`self == Self::NONE`).
    #[inline]
    #[doc(hidden)] pub const fn is_none(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Display for SemanticRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.0)
    }
}

/// Runtime-side staleness fence applied when admitting and executing an accessibility action.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum SemanticActionFence {
    /// No revision token supplied (direct or legacy caller). Live mount, non-exiting, and modal
    /// allowance checks still run at both intake and execution time.
    #[default]
    Unfenced,
    /// Action must belong to the active tree generation (`rev >= reset_revision` and
    /// `rev <= current_revision`), target a node present in the active published tree, and target
    /// a live, allowed, non-exiting retained element. Incremental node mutations (label, value,
    /// caret, bounds, or scroll offset changes) within the same generation keep the action valid
    /// so repeat scrolls, dictation/braille edits, and clicks on moving or relabeled controls are
    /// never dropped.
    Generation(SemanticRevision),
}

impl SemanticActionFence {
    /// True when the action carries a [`SemanticRevision`] generation token.
    #[inline]
    #[doc(hidden)] pub const fn is_revisioned(self) -> bool {
        !matches!(self, Self::Unfenced)
    }
}

/// Reason the runtime rejected an accessibility action before mutating state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SemanticActionRejection {
    /// No accessibility tree is active, or no initial revision has been emitted yet.
    InactiveTree,
    /// A full tree reset/activation is pending or `Cx::a11y_active` requires a commit first.
    ResetPending,
    /// Action revision is zero, predates the latest reset, or exceeds `current`.
    StaleRevision {
        requested: SemanticRevision,
        current: SemanticRevision,
    },
    /// Target node is `ROOT`, absent from the published/live tree, replaced, exiting, or occluded.
    NodeUnmounted { target: AkId },
    /// Target node is live and satisfies the fence, but is disabled, read-only, or rejects the action.
    Unsupported,
}

/// Execution-time fence stored on queued accessibility actions inside `ActionQueue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct QueuedActionFence {
    #[doc(hidden)] pub target: AkId,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub fence: SemanticActionFence,
}

impl QueuedActionFence {
    /// True when the queued action is tied to a client-published [`SemanticRevision`] generation.
    #[inline]
    #[doc(hidden)] pub const fn is_revisioned(self) -> bool {
        self.fence.is_revisioned()
    }
}

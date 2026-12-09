//! Revisioned semantic tree update contract (`SemanticRevision`, `SemanticUpdate`, `SemanticDelta`)
//! and runtime-side action fencing (`SemanticActionFence`, `SemanticActionRejection`).
//!
//! All types here are concrete value types with stable `accesskit::NodeId` identifiers — no `dyn`
//! getters per node or per primitive. Platform adapters (Windows UIA, macOS NSAccessibility, Linux
//! AT-SPI, iOS UIAccessibility, Android TalkBack) stay at the edge and keep their native mapping.

use std::fmt;

use accesskit::{Node as AkNode, NodeId as AkId, TreeId, TreeInfo, TreeUpdate};
use rune_motion::NodeId;

use super::tree::Changes;

/// Monotonic per-runtime revision assigned to each emitted accessibility tree update.
///
/// `SemanticRevision::NONE` (`0`) indicates no tree update has been emitted yet (or a link has been
/// deactivated before publishing a fresh tree). Revisions assigned to updates start at `1` and
/// never reset backwards across deactivation/reactivation or surface re-adoption on the same
/// runtime, so stale actions from an earlier client generation never collide with a new one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SemanticRevision(u64);

impl SemanticRevision {
    /// Sentinel representing the absence of any published revision.
    pub(crate) const NONE: Self = Self(0);

    /// Wraps a raw revision counter.
    #[inline]
    pub(crate) const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw monotonic counter (`0` when [`Self::NONE`]).
    #[inline]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn get(self) -> u64 {
        self.0
    }

    /// True when no revision has been published (`self == Self::NONE`).
    #[inline]
    pub(crate) const fn is_none(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Display for SemanticRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.0)
    }
}

/// Whether a [`SemanticUpdate`] replaces the entire semantic tree or patches a prior revision.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum SemanticUpdateKind {
    /// Complete snapshot emitted on initial activation or client-requested reset.
    /// Consumers clear previously retained nodes before inserting [`SemanticUpdate::deltas`].
    Full {
        tree: TreeInfo,
        /// `true` when this runtime had already published an earlier revision (re-activation,
        /// deactivate + reactivate, or surface re-adoption).
        reset: bool,
    },
    /// Incremental delta batch built against `base` (`base < revision`).
    Incremental { base: SemanticRevision },
}

/// One atomic semantic mutation inside a [`SemanticUpdate`].
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum SemanticDelta {
    /// Node entered the semantic tree at this revision (also used for every node in a `Full` update).
    Insert { id: AkId, node: AkNode },
    /// Existing node's semantic properties, children, bounds, or transform changed at this revision.
    Change { id: AkId, node: AkNode },
    /// Node left the semantic tree at this revision.
    Remove { id: AkId },
    /// Accessibility focus moved to `id` at this revision (emitted on the focus-only fast path and
    /// whenever focus moves during an incremental update).
    Focus { id: AkId },
}

/// Revisioned semantic projection for one frame turn.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct SemanticUpdate {
    /// Monotonically increasing non-zero revision of this update.
    pub(crate) revision: SemanticRevision,
    /// Snapshot (`Full` / `Reset`) vs incremental delta (`Incremental { base }`).
    pub(crate) kind: SemanticUpdateKind,
    /// Target tree identifier (`TreeId::ROOT`).
    pub(crate) tree_id: TreeId,
    /// Active accessibility focus node id at `revision`.
    pub(crate) focus: AkId,
    /// Ordered atomic deltas producing `revision`.
    pub(crate) deltas: Vec<SemanticDelta>,
    /// Summary flags for host notifications not raised automatically by AccessKit (e.g. WinEvents).
    pub(crate) changes: Changes,
}

#[cfg_attr(not(test), allow(dead_code))]
impl SemanticUpdate {
    /// True when this update is a full snapshot (either initial or reset).
    #[inline]
    pub(crate) const fn is_full(&self) -> bool {
        matches!(self.kind, SemanticUpdateKind::Full { .. })
    }

    /// True when this update resets a previously published semantic tree.
    #[inline]
    pub(crate) const fn is_reset(&self) -> bool {
        matches!(self.kind, SemanticUpdateKind::Full { reset: true, .. })
    }

    /// Prior revision patched by an incremental update, or `None` for a full snapshot.
    #[inline]
    pub(crate) const fn base_revision(&self) -> Option<SemanticRevision> {
        match self.kind {
            SemanticUpdateKind::Full { .. } => None,
            SemanticUpdateKind::Incremental { base } => Some(base),
        }
    }

    /// Converts this update into an AccessKit [`TreeUpdate`] without cloning nodes.
    /// `Remove` deltas are dropped (AccessKit prunes unreachable subtrees from parent `children`),
    /// and `Focus` is carried on `TreeUpdate::focus`.
    pub(crate) fn into_tree_update(self) -> TreeUpdate {
        let tree = match self.kind {
            SemanticUpdateKind::Full { tree, .. } => Some(tree),
            SemanticUpdateKind::Incremental { .. } => None,
        };
        let node_count = self
            .deltas
            .iter()
            .filter(|d| {
                matches!(
                    d,
                    SemanticDelta::Insert { .. } | SemanticDelta::Change { .. }
                )
            })
            .count();
        let mut nodes = Vec::with_capacity(node_count);
        for delta in self.deltas {
            match delta {
                SemanticDelta::Insert { id, node } | SemanticDelta::Change { id, node } => {
                    nodes.push((id, node));
                }
                SemanticDelta::Remove { .. } | SemanticDelta::Focus { .. } => {}
            }
        }
        TreeUpdate {
            nodes,
            tree,
            tree_id: self.tree_id,
            focus: self.focus,
        }
    }
}

/// Runtime-side staleness fence applied when admitting and executing an accessibility action.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum SemanticActionFence {
    /// No revision token supplied (direct or legacy caller). Live mount, non-exiting, and modal
    /// allowance checks still run at both intake and execution time.
    #[default]
    Unfenced,
    /// Target node must belong to the active tree generation (`rev >= reset_revision` and
    /// `rev <= current_revision`), still exist in the last published tree, and not have been
    /// re-revisioned (`node_revision <= rev`). Safe for async platform adapters during unrelated
    /// sibling updates (such as a live clock tick).
    NodeCurrent(SemanticRevision),
    /// Strict tree-wide fence: the active tree's latest published revision must equal `rev`, no
    /// full reset or unpublished commit/live-text change may be pending, and the target node must
    /// still be live in both the published and retained trees.
    Exact(SemanticRevision),
}

impl SemanticActionFence {
    /// True when the action carries a [`SemanticRevision`] token (`NodeCurrent` or `Exact`).
    #[inline]
    pub(crate) const fn is_revisioned(self) -> bool {
        !matches!(self, Self::Unfenced)
    }
}

/// Reason the runtime rejected an accessibility action before mutating state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SemanticActionRejection {
    /// No accessibility tree is active, or no initial revision has been emitted yet.
    InactiveTree,
    /// A full tree reset/activation is pending or `Cx::a11y_active` requires a commit first.
    ResetPending,
    /// Action revision is zero, predates the latest reset, exceeds `current`, or fails `Exact`.
    StaleRevision {
        requested: SemanticRevision,
        current: SemanticRevision,
    },
    /// Target node was inserted or modified at a newer revision than `requested`.
    NodeReRevisioned {
        target: AkId,
        requested: SemanticRevision,
        node_revision: SemanticRevision,
    },
    /// Target node is `ROOT`, absent from the published/live tree, replaced, exiting, or occluded.
    NodeUnmounted { target: AkId },
    /// Runtime committed layout/tree or live-text changes after `current` that have not been
    /// published as a new semantic revision yet (`SemanticActionFence::Exact`).
    UnpublishedCommit { current: SemanticRevision },
    /// Target node is live and satisfies the fence, but is disabled, read-only, or rejects the action.
    Unsupported,
}

/// Execution-time fence stored on queued accessibility actions inside `ActionQueue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QueuedActionFence {
    pub(crate) target: AkId,
    pub(crate) node_id: NodeId,
    pub(crate) fence: SemanticActionFence,
}

impl QueuedActionFence {
    /// True when the queued action is tied to a client-published [`SemanticRevision`].
    #[inline]
    pub(crate) const fn is_revisioned(self) -> bool {
        self.fence.is_revisioned()
    }
}

/// Static-dispatch output buffer shared by `a11y_update` (`AccessKit`) and `a11y_semantic_update`
/// (`Semantic`), avoiding intermediate `Vec<SemanticDelta>` allocations on the hot AccessKit path.
pub(super) enum DeltaBuf {
    AccessKit(Vec<(AkId, AkNode)>),
    #[cfg_attr(not(test), allow(dead_code))]
    Semantic(Vec<SemanticDelta>),
}

/// Result produced by `tree::update_core` before unwrapping into either `TreeUpdate` or
/// `SemanticUpdate`.
pub(super) enum ProducedUpdate {
    AccessKit(TreeUpdate),
    #[cfg_attr(not(test), allow(dead_code))]
    Semantic(SemanticUpdate),
}

impl DeltaBuf {
    #[inline]
    pub(super) fn new(semantic: bool) -> Self {
        if semantic {
            Self::Semantic(Vec::new())
        } else {
            Self::AccessKit(Vec::new())
        }
    }

    #[inline]
    pub(super) fn with_capacity(semantic: bool, cap: usize) -> Self {
        if semantic {
            Self::Semantic(Vec::with_capacity(cap))
        } else {
            Self::AccessKit(Vec::with_capacity(cap))
        }
    }

    #[inline]
    pub(super) fn is_semantic(&self) -> bool {
        matches!(self, Self::Semantic(_))
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        match self {
            Self::AccessKit(v) => v.len(),
            Self::Semantic(v) => v.len(),
        }
    }

    #[inline]
    pub(super) fn push_insert(&mut self, id: AkId, node: AkNode) {
        match self {
            Self::AccessKit(v) => v.push((id, node)),
            Self::Semantic(v) => v.push(SemanticDelta::Insert { id, node }),
        }
    }

    #[inline]
    pub(super) fn push_change(&mut self, id: AkId, node: AkNode) {
        match self {
            Self::AccessKit(v) => v.push((id, node)),
            Self::Semantic(v) => v.push(SemanticDelta::Change { id, node }),
        }
    }

    #[inline]
    pub(super) fn push_remove(&mut self, id: AkId) {
        if let Self::Semantic(v) = self {
            v.push(SemanticDelta::Remove { id });
        }
    }

    #[inline]
    pub(super) fn push_focus(&mut self, id: AkId) {
        if let Self::Semantic(v) = self {
            v.push(SemanticDelta::Focus { id });
        }
    }

    /// Replaces an already-recorded node entry for `id` in place, or appends a `Change` delta.
    pub(super) fn upsert_change(&mut self, id: AkId, node: AkNode) {
        match self {
            Self::AccessKit(v) => {
                if let Some((_, existing)) = v.iter_mut().find(|(k, _)| *k == id) {
                    *existing = node;
                } else {
                    v.push((id, node));
                }
            }
            Self::Semantic(v) => {
                for delta in v.iter_mut() {
                    match delta {
                        SemanticDelta::Insert {
                            id: k,
                            node: existing,
                        }
                        | SemanticDelta::Change {
                            id: k,
                            node: existing,
                        } if *k == id => {
                            *existing = node;
                            return;
                        }
                        _ => {}
                    }
                }
                v.push(SemanticDelta::Change { id, node });
            }
        }
    }

    /// Sorts trailing `Remove` deltas added since `start` by raw node id for deterministic order.
    pub(super) fn sort_trailing_removes(&mut self, start: usize) {
        if let Self::Semantic(v) = self
            && start < v.len()
        {
            v[start..].sort_unstable_by_key(|d| match d {
                SemanticDelta::Remove { id } => id.0,
                _ => u64::MAX,
            });
        }
    }

    #[inline]
    pub(super) fn finish(
        self,
        revision: SemanticRevision,
        kind: Option<(TreeInfo, bool)>,
        base: SemanticRevision,
        focus: AkId,
        changes: Changes,
    ) -> ProducedUpdate {
        match self {
            Self::AccessKit(nodes) => ProducedUpdate::AccessKit(TreeUpdate {
                nodes,
                tree: kind.map(|(info, _)| info),
                tree_id: TreeId::ROOT,
                focus,
            }),
            Self::Semantic(deltas) => ProducedUpdate::Semantic(SemanticUpdate {
                revision,
                kind: match kind {
                    Some((tree, reset)) => SemanticUpdateKind::Full { tree, reset },
                    None => SemanticUpdateKind::Incremental { base },
                },
                tree_id: TreeId::ROOT,
                focus,
                deltas,
                changes,
            }),
        }
    }
}

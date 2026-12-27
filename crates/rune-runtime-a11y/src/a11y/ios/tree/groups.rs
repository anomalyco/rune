//! Named non-root container groups (`UIAccessibilityContainerTypeSemanticGroup`) spanning
//! contiguous ranges of flattened [`super::IosElement`]s.

use std::ops::Range;

use rune_a11y::{Node, NodeId};

use super::super::IosFrame;
use super::walk::compute_frame;
use super::{IosWalker, WalkAcc};

/// A labelled, non-root container (such as a `ScrollView` or `Group`) that wraps one or more
/// emitted [`super::IosElement`]s as a UIKit semantic group.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub struct IosGroup {
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub label: String,
    #[doc(hidden)] pub identifier: Option<String>,
    #[doc(hidden)] pub frame: IosFrame,
    /// Contiguous half-open range into `IosAdapter::elements()` emitted by this container's
    /// descendants. Nested groups have nested ranges, ordered outermost-first (pre-order).
    #[doc(hidden)] pub range: Range<usize>,
}

/// Records `node` as an [`IosGroup`] when it carries a direct label and emitted at least one
/// descendant element since `before`.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_group(
    walker: &IosWalker<'_>,
    id: NodeId,
    node: &Node,
    raw_frame: Option<IosFrame>,
    clip: Option<IosFrame>,
    is_focused: bool,
    before: usize,
    acc: &mut WalkAcc,
) {
    let end = acc.elements.len();
    if end <= before {
        return;
    }
    let Some(label) = walker.direct_label(node) else {
        return;
    };
    let Some((frame, _)) = compute_frame(raw_frame, clip, is_focused) else {
        return;
    };
    acc.groups.push(IosGroup {
        node_id: id,
        label,
        identifier: node.author_id().map(str::to_owned),
        frame,
        range: before..end,
    });
}

/// Converts post-order recorded groups into pre-order (`range.start` ascending, `range.end`
/// descending, outer before inner when two nested groups span the exact same element range).
pub(super) fn finalize_groups(groups: &mut [IosGroup]) {
    if groups.len() < 2 {
        return;
    }
    groups.reverse();
    groups.sort_by(|a, b| {
        a.range
            .start
            .cmp(&b.range.start)
            .then_with(|| b.range.end.cmp(&a.range.end))
    });
}

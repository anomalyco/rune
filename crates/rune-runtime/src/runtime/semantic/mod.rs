//! Narrow, non-`dyn` runtime boundary (`SemanticView`, `SemanticHost`) exposed to `crate::a11y`.
//! Keeping this adapter and the thin `RuntimeCore` forwarders (`forward.rs`) inside `runtime`
//! eliminates external `impl RuntimeCore` blocks and direct private-field reads from `a11y/`.

use crate::runtime::RuntimeCore;

#[doc(hidden)] pub mod forward;
#[doc(hidden)] pub mod hooks;
#[doc(hidden)] pub mod host;
#[doc(hidden)] pub mod host_bridge;
#[doc(hidden)] pub mod link;
#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)] pub mod throttle;
#[cfg(not(any(feature = "a11y-tree", test)))]
#[doc(hidden)] pub mod throttle {
    #[doc(hidden)] pub use super::host_bridge::MOTION_MAX_DEFER;
}
#[doc(hidden)] pub mod view;

pub use link::AccessibilityLink;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub use hooks::A11yWalkStats;
#[doc(hidden)]
pub use hooks::{
    A11yAct, A11yAuditOptions, A11yAuditRule, A11yIssue, A11yModalMask, A11ySourceLocation, A11yTreeSlot,
    ANNOUNCER, Changes, DelegateAct, Line, QueuedActionFence, ROOT,
    SelectTextAct, SemanticActionFence, SemanticActionRejection, SemanticRevision, TOOLTIP,
    covered, element_id, link_id, split_id,
};
#[doc(hidden)]
pub use host_bridge::*;

/// Order-sensitive non-zero hash over active modal `(node_id, optional_host_id)` pairs; returns
/// `0` only when no modal layer is active.
#[inline]
#[doc(hidden)] pub fn hash_modal_layers(layers: impl ExactSizeIterator<Item = (u64, Option<u64>)>) -> u64 {
    let len = layers.len();
    if len == 0 {
        return 0;
    }
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (len as u64);
    for (id, host) in layers {
        h = (h.rotate_left(5) ^ id).wrapping_mul(0x517c_c1b7_2722_0a95);
        let (has_host, host_id) = match host {
            Some(hid) => (1u64, hid),
            None => (0u64, 0u64),
        };
        h = (h.rotate_left(5) ^ has_host).wrapping_mul(0x517c_c1b7_2722_0a95);
        h = (h.rotate_left(5) ^ host_id).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    h.max(1)
}

/// Read-only, `Copy`, pointer-sized view over [`RuntimeCore`] for accessibility tree walks,
/// fingerprints, node building, text extraction, and relation queries.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct SemanticView<'a> {
    core: &'a RuntimeCore,
}

impl<'a> SemanticView<'a> {
    /// Whether non-editable static selectable text emits child `Role::TextRun` nodes.
    #[inline(always)]
    #[doc(hidden)] pub fn a11y_expand_static_text_runs(self) -> bool {
        self.core.host.a11y_expand_static_text_runs
    }
}

/// Narrow mutable boundary over [`RuntimeCore`] for accessibility lifecycle, tree-cache updates,
/// announcement delivery, system-preference refreshes, and action queueing/execution.
#[doc(hidden)] pub struct SemanticHost<'a> {
    core: &'a mut RuntimeCore,
}

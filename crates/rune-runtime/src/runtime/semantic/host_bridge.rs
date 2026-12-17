//! Channel, adapter-handler, and environment-configuration bridge between `rune-runtime` core
//! and platform accessibility hosts (`a11y_host`, `window`, `overlay`, `a11y`).
//!
//! Kept inside `runtime::semantic` with zero dependency on `crate::a11y::tree` internals or
//! `crate::a11y::dump` so host crates can depend solely on `rune-runtime` core once
//! `rune-runtime-a11y` splits out. `crate::a11y` (and `a11y_stub` when `a11y-tree` is off)
//! re-exports these items verbatim so existing callers compile unchanged.

#![forbid(unsafe_code)]

#[cfg(any(feature = "a11y-tree", test))]
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[cfg(any(feature = "a11y-tree", test))]
use rune_a11y::{
    A11yTree as CanonicalTree, ActionRequest, BridgeChangeHandler, DeactivationHandler, NodeId,
    SharedA11yTree, TreeId,
};
#[cfg(any(feature = "a11y-tree", test))]
#[cfg(any(
    test,
    feature = "test-helpers",
    all(
        feature = "accessibility",
        any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "android",
        ),
    ),
))]
use rune_a11y::{ActionHandler, ActivationHandler, TreeUpdate};

#[cfg(any(feature = "a11y-tree", test))]
use super::hooks::{SemanticActionFence, SemanticRevision};

/// Safety cap for deferring geometry-only accessibility syncs during genuinely perpetual motion
/// (such as infinite loop animations or sustained drag/scroll) so screen readers never starve.
#[doc(hidden)]
pub const MOTION_MAX_DEFER: Duration = Duration::from_millis(1000);

/// Parses `RUNE_DISABLE_A11Y`: returns `true` for `"1"`, `"true"`, `"on"`, or `"yes"`
/// (trimmed, ASCII case-insensitive) and `false` for `"0"`, `"false"`, `"off"`, `"no"`,
/// empty, or unknown values.
#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
pub fn parse_disable_a11y_env(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "1"
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("yes")
}

/// Whether OS accessibility is disabled for this process via `RUNE_DISABLE_A11Y`.
///
/// Cached once per process in a [`OnceLock`] via [`rune_core::env::var`] (default `false`).
/// When `true`, desktop OS accessibility adapters and host/overlay `FrameStage::A11y` turns
/// are skipped so assistive tools never latch accessibility active, while direct
/// [`crate::Runtime::accessibility_tree`] calls remain unaffected.
#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
pub fn env_a11y_disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| {
        rune_core::env::var("RUNE_DISABLE_A11Y")
            .as_deref()
            .is_some_and(parse_disable_a11y_env)
    })
}

/// Always `true` when `a11y-tree` is compiled out.
#[cfg(not(any(feature = "a11y-tree", test)))]
#[doc(hidden)]
#[inline(always)]
pub const fn env_a11y_disabled() -> bool {
    true
}

/// Platform-bridge commit target allowing `sync_in_place` to mutate the shared canonical
/// [`CanonicalTree`] under the active adapter's change handler without allocating an intermediate
/// `TreeUpdate` `Vec`.
#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
pub trait TreeCommitTarget {
    /// Commits a full tree build: `apply_reset` populates a newly adopted tree with no diff
    /// callbacks; `apply_diff` diffs against an already-active tree through `BridgeChangeHandler`.
    fn commit_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut CanonicalTree),
        apply_diff: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
    );

    /// Commits an incremental, scroll-only, or focus-only transaction directly onto `shared`.
    fn commit_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
    );
}

/// No-op placeholder for the platform-bridge commit target when `a11y-tree` is disabled.
#[cfg(not(any(feature = "a11y-tree", test)))]
#[doc(hidden)]
pub trait TreeCommitTarget {}

/// An action queued by an adapter handler: a standard AccessKit [`ActionRequest`] or a per-axis
/// scroll-offset update (`None` leaves that axis untouched at its live runtime offset).
#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
pub enum InboxAction {
    Request(ActionRequest),
    SetScrollOffset {
        target_tree: TreeId,
        target_node: NodeId,
        x: Option<f64>,
        y: Option<f64>,
    },
}

/// An action request queued by an adapter handler paired with its runtime staleness fence.
#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
pub struct QueuedAction {
    #[doc(hidden)]
    pub action: InboxAction,
    #[doc(hidden)]
    pub fence: SemanticActionFence,
}

/// Pending inbox items drained by `AccessibilityLink::take`, preserving `published_revision`.
#[cfg(any(feature = "a11y-tree", test))]
#[derive(Default)]
#[doc(hidden)]
pub struct PendingInbox {
    #[doc(hidden)]
    pub asked: Asked,
    #[doc(hidden)]
    pub actions: Vec<QueuedAction>,
    #[doc(hidden)]
    pub settings: bool,
}

/// What the adapter's handlers heard since the host last looked.
#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
#[derive(Default)]
pub struct Inbox {
    #[doc(hidden)]
    pub asked: Asked,
    #[doc(hidden)]
    pub actions: Vec<QueuedAction>,
    /// The system's accessibility settings or colours changed (reduced motion, a contrast
    /// theme): the runtime reads them again.
    #[doc(hidden)]
    pub settings: bool,
    /// Latest [`SemanticRevision`] emitted through this link, used to tag async adapter actions.
    #[doc(hidden)]
    pub published_revision: SemanticRevision,
}

#[cfg(any(feature = "a11y-tree", test))]
impl Inbox {
    #[doc(hidden)]
    pub fn activate(&mut self) {
        self.asked = match self.asked {
            Asked::Deactivate | Asked::Reactivate => Asked::Reactivate,
            Asked::Nothing | Asked::Activate => Asked::Activate,
        };
    }

    #[doc(hidden)]
    pub fn deactivate(&mut self) {
        self.asked = Asked::Deactivate;
        self.actions.clear();
        self.published_revision = SemanticRevision::NONE;
    }

    #[doc(hidden)]
    pub fn push_action(&mut self, request: ActionRequest) {
        let fence = SemanticActionFence::Generation(self.published_revision);
        self.actions.push(QueuedAction {
            action: InboxAction::Request(request),
            fence,
        });
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn published_revision_for_test(&self) -> SemanticRevision {
        self.published_revision
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn push_action_for_test(&mut self, request: ActionRequest) {
        self.push_action(request);
    }

    #[doc(hidden)]
    pub fn push_partial_scroll_offset(
        &mut self,
        target_tree: TreeId,
        target_node: NodeId,
        x: Option<f64>,
        y: Option<f64>,
    ) {
        let fence = SemanticActionFence::Generation(self.published_revision);
        self.actions.push(QueuedAction {
            action: InboxAction::SetScrollOffset {
                target_tree,
                target_node,
                x,
                y,
            },
            fence,
        });
    }

    #[doc(hidden)]
    pub fn take_pending(&mut self) -> PendingInbox {
        PendingInbox {
            asked: std::mem::take(&mut self.asked),
            actions: std::mem::take(&mut self.actions),
            settings: std::mem::take(&mut self.settings),
        }
    }
}

/// What a client asked of the runtime's tree in this turn.
#[cfg(any(feature = "a11y-tree", test))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum Asked {
    #[default]
    Nothing,
    Activate,
    Deactivate,
    /// A new activation followed a deactivation. The old client's pending actions still expire.
    Reactivate,
}

/// The queue between the adapter's handlers (any thread) and the host's thread.
#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
pub struct Shared {
    #[doc(hidden)]
    pub inbox: Mutex<Inbox>,
    #[doc(hidden)]
    pub wake: crate::Waker,
}

#[cfg(any(feature = "a11y-tree", test))]
impl Shared {
    #[doc(hidden)]
    pub fn push(&self, f: impl FnOnce(&mut Inbox)) {
        self.enqueue(f);
        self.wake();
    }

    #[doc(hidden)]
    pub fn enqueue(&self, f: impl FnOnce(&mut Inbox)) {
        if let Ok(mut inbox) = self.inbox.lock() {
            f(&mut inbox);
        }
    }

    #[doc(hidden)]
    pub fn wake(&self) {
        (self.wake)();
    }
}

#[cfg(any(feature = "a11y-tree", test))]
#[cfg(any(
    test,
    feature = "test-helpers",
    all(
        feature = "accessibility",
        any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "android",
        ),
    ),
))]
#[doc(hidden)]
pub struct Activation(#[doc(hidden)] pub Arc<Shared>);

#[cfg(any(feature = "a11y-tree", test))]
#[cfg(any(
    test,
    feature = "test-helpers",
    all(
        feature = "accessibility",
        any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "android",
        ),
    ),
))]
impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        // The host's thread builds the tree on the wake; the adapter answers with a
        // placeholder until then.
        self.0.push(Inbox::activate);
        None
    }
}

#[cfg(any(feature = "a11y-tree", test))]
#[cfg(any(
    test,
    feature = "test-helpers",
    all(
        feature = "accessibility",
        any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "android",
        ),
    ),
))]
#[doc(hidden)]
pub struct Actions(#[doc(hidden)] pub Arc<Shared>);

#[cfg(any(feature = "a11y-tree", test))]
#[cfg(any(
    test,
    feature = "test-helpers",
    all(
        feature = "accessibility",
        any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "android",
        ),
    ),
))]
impl ActionHandler for Actions {
    fn do_action(&mut self, request: ActionRequest) {
        self.0.push(|i| i.push_action(request));
    }
}

#[cfg(any(feature = "a11y-tree", test))]
#[doc(hidden)]
pub struct Deactivation(#[doc(hidden)] pub Arc<Shared>);

#[cfg(any(feature = "a11y-tree", test))]
impl DeactivationHandler for Deactivation {
    fn deactivate_accessibility(&mut self) {
        self.0.push(Inbox::deactivate);
    }
}

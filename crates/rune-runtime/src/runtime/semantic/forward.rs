//! Thin `RuntimeCore` accessibility forwarders delegating to `crate::a11y` through
//! [`SemanticView`] and [`SemanticHost`].

use crate::a11y::{Action as Ak, ActionData, ActionRequest, Role, TreeUpdate};

use super::{SemanticHost, SemanticView};
use crate::a11y::actions::A11yAct;
use crate::a11y::node::A11yModalMask;
use crate::a11y::semantic::QueuedActionFence;
#[cfg(any(test, feature = "test-helpers"))]
use crate::a11y::semantic::{SemanticActionFence, SemanticActionRejection, SemanticRevision};
use crate::a11y::tree::Changes;
use crate::el::Tx;
use crate::runtime::{AppDriver, RuntimeCore};

/// Thin forwarding methods on [`RuntimeCore`] keeping existing runtime, host, web-mirror, and
/// public `Runtime<S>` call sites compatible while all accessibility logic lives in `crate::a11y`
/// over [`SemanticView`] / [`SemanticHost`].
impl RuntimeCore {
    #[inline(always)]
    #[doc(hidden)] pub fn semantic_view(&self) -> SemanticView<'_> {
        SemanticView { core: self }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn semantic_host(&mut self) -> SemanticHost<'_> {
        SemanticHost { core: self }
    }

    /// An assistive client asked for this surface's tree: the next update holds all of it.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_activate(&mut self, name: &str) {
        crate::a11y::tree::activate(&mut self.semantic_host(), name);
    }

    /// Whether first activation still owes one view build while covered.
    #[inline]
    #[doc(hidden)] pub fn a11y_activation_build_pending(&self) -> bool {
        crate::a11y::tree::activation_build_pending(self.semantic_view())
    }

    /// Clears the first-activation covered-build debt once a frame has committed.
    #[inline]
    #[doc(hidden)] pub fn clear_a11y_activation_build(&mut self) {
        crate::a11y::tree::clear_activation_build(&mut self.semantic_host());
    }

    /// Nobody listens any more: drop the tree and stop building it.
    #[inline]
    #[doc(hidden)] pub fn a11y_deactivate(&mut self) {
        crate::a11y::tree::deactivate(&mut self.semantic_host());
    }

    /// Whether a view that called `Cx::a11y_active` last saw a different active state.
    #[inline]
    #[doc(hidden)] pub fn a11y_view_changed(&self) -> bool {
        crate::a11y::tree::view_changed(self.semantic_view())
    }

    /// Whether an assistive client has activated this runtime's accessibility tree.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn a11y_active(&self) -> bool {
        crate::a11y::tree::active(self.semantic_view())
    }

    /// Whether continuous scroll or drag motion is active (used to pace desktop AccessKit turns).
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(feature = "accessibility", target_os = "windows"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn a11y_motion_active(&self) -> bool {
        self.semantic_view().motion_active()
    }

    /// Whether non-streaming motion (scroll, drag, layout springs, window move, or non-streaming
    /// animation tracks) is active.
    #[cfg_attr(
        not(any(any(test, feature = "test-helpers"), all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn a11y_non_streaming_motion_active(&self) -> bool {
        self.semantic_view().non_streaming_motion_active()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn has_live_size_springs(&self) -> bool {
        self.frame.live_size_springs
    }

    /// Whether streaming text growth/reveal (`AnimSource::GROWTH | AnimSource::REVEAL`) is active.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_streaming_active(&self) -> bool {
        crate::a11y::tree::streaming_active(self.semantic_view())
    }

    /// `O(1)` check for changes that must flush immediately even while scroll or drag motion runs.
    #[cfg_attr(
        not(any(any(test, feature = "test-helpers"), all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn a11y_urgent(&self) -> bool {
        crate::a11y::tree::urgent(self.semantic_view())
    }

    /// What the last update changed that AccessKit doesn't announce.
    #[cfg_attr(
        not(all(feature = "accessibility", target_os = "windows")),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)]
    pub fn a11y_changes(&self) -> Changes {
        crate::a11y::tree::changes(self.semantic_view())
    }

    /// Latest published [`SemanticRevision`] for this runtime (`NONE` before first update).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_revision(&self) -> SemanticRevision {
        crate::a11y::tree::current_revision(self.semantic_view())
    }

    /// The update to send the adapter, when the tree is active and something it shows changed.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_update(&mut self) -> Option<TreeUpdate> {
        crate::a11y::tree::update(&mut self.semantic_host())
    }

    /// The whole tree now, whether or not a client listens: `--tree` and tests read it.
    #[inline]
    pub fn accessibility_tree(&self) -> TreeUpdate {
        crate::a11y::tree::accessibility_tree(self.semantic_view())
    }

    /// [`Runtime::accessibility_tree`] as nested JSON, as `--tree` writes it under
    /// `"accessibility"`.
    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline]
    pub fn accessibility_json(&self) -> serde_json::Value {
        crate::a11y::tree::accessibility_json(self.semantic_view())
    }

    /// Runs the default accessibility audit over the current frame.
    #[inline]
    pub fn a11y_audit(&self) -> Vec<crate::a11y::A11yIssue> {
        crate::a11y::audit::audit(self.semantic_view(), &crate::a11y::A11yAuditOptions::new())
    }

    /// Runs the accessibility audit over the current frame with explicit options.
    #[inline]
    pub fn a11y_audit_with(&self, options: &crate::a11y::A11yAuditOptions) -> Vec<crate::a11y::A11yIssue> {
        crate::a11y::audit::audit(self.semantic_view(), options)
    }

    /// Runs the accessibility audit for `--inspect-socket`, optionally redacting secure details.
    #[cfg_attr(
        any(
            target_arch = "wasm32",
            not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))
        ),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn a11y_audit_redacted(
        &self,
        options: &crate::a11y::A11yAuditOptions,
        redact_secure: bool,
    ) -> Vec<crate::a11y::A11yIssue> {
        crate::a11y::audit::audit_redacted(self.semantic_view(), options, redact_secure)
    }

    /// Queues what `request` asks for its frame (unfenced).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_action(&mut self, request: &ActionRequest) -> bool {
        crate::a11y::actions::action(&mut self.semantic_host(), request)
    }

    /// Queues `request` checked against `fence` on the runtime side before mutating state.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_action_fenced(
        &mut self,
        request: &ActionRequest,
        fence: SemanticActionFence,
    ) -> Result<(), SemanticActionRejection> {
        crate::a11y::actions::action_fenced(&mut self.semantic_host(), request, fence)
    }

    /// Re-verifies a queued accessibility action fence right before executing it during drain.
    #[inline]
    #[doc(hidden)] pub fn verify_queued_a11y_fence(&self, fence: QueuedActionFence) -> bool {
        crate::a11y::actions::verify_queued_fence(self.semantic_view(), fence)
    }

    /// Nearest live, enabled, allowed strict ancestor of `i` with `El::on_a11y_action`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_action_ancestor(&self, i: usize) -> Option<usize> {
        crate::a11y::actions::action_ancestor(self.semantic_view(), i)
    }

    /// Queues a delegated accessibility action for node `i` when eligible.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn queue_a11y_delegate(&mut self, i: usize, action: Ak) -> bool {
        crate::a11y::actions::queue_delegate(&mut self.semantic_host(), i, action)
    }

    /// Asks what an assistive client would of the element (or inline link) whose key is `key`.
    #[inline]
    pub fn accessibility_action(
        &mut self,
        key: &str,
        action: Ak,
        data: Option<ActionData>,
    ) -> bool {
        crate::a11y::actions::accessibility_action(&mut self.semantic_host(), key, action, data)
    }

    /// Runs a queued accessibility action in its frame.
    #[inline]
    #[doc(hidden)] pub fn run_a11y(
        &mut self,
        app: &mut dyn AppDriver,
        path: String,
        act: A11yAct,
        tx: &mut Tx,
    ) -> bool {
        crate::a11y::actions::run(&mut self.semantic_host(), app, path, act, tx)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_role(&self, i: usize) -> Option<Role> {
        crate::a11y::node::role(self.semantic_view(), i)
    }

    #[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn a11y_role_description(&self, i: usize) -> Option<&str> {
        crate::a11y::node::role_description(self.semantic_view(), i)
    }

    #[inline]
    #[doc(hidden)] pub fn a11y_active_descendant(&self, i: usize) -> Option<usize> {
        crate::a11y::node::active_descendant(self.semantic_view(), i)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_related_target(&self, i: usize, key: &str) -> Option<usize> {
        crate::a11y::node::related_target(self.semantic_view(), i, key)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_portal_owned(&self, i: usize) -> Vec<usize> {
        crate::a11y::node::portal_owned(self.semantic_view(), i)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_modal_mask(&self) -> Option<A11yModalMask> {
        crate::a11y::node::modal_mask(self.semantic_view())
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn a11y_warn_nameless(&self) {
        crate::a11y::node::warn_nameless(self.semantic_view());
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_keyed(&self, i: usize, key: &str) -> Option<usize> {
        crate::a11y::node::keyed(self.semantic_view(), i, key)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_words(&self, j: usize) -> String {
        crate::a11y::node::words(self.semantic_view(), j)
    }

    #[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn a11y_help_name(&self, i: usize) -> Option<std::borrow::Cow<'_, str>> {
        crate::a11y::node::help_name(self.semantic_view(), i)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_help_description(
        &self,
        i: usize,
        name: Option<&str>,
    ) -> Option<std::borrow::Cow<'_, str>> {
        crate::a11y::node::help_description(self.semantic_view(), i, name)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_virtual_set_pos(
        &self,
        i: usize,
        parent_role: Role,
    ) -> Option<(usize, Option<usize>, bool)> {
        crate::a11y::tree::virtual_set_pos(self.semantic_view(), i, parent_role)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn a11y_caret_active_descendant(&self, host: usize) -> Option<usize> {
        crate::a11y::text::caret_active_descendant(self.semantic_view(), host)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_stamp_nodes_len(&self) -> usize {
        crate::a11y::tree::stamp_nodes_len(self.semantic_view())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_walk_builds_key_index(&self) -> bool {
        crate::a11y::tree::walk_builds_key_index(self.semantic_view())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_last_walk_stats(&self) -> crate::a11y::tree::A11yWalkStats {
        crate::a11y::tree::last_walk_stats(self.semantic_view())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_lines(
        &self,
        i: usize,
    ) -> Option<(
        std::borrow::Cow<'_, str>,
        Vec<crate::a11y::text::runs::Line>,
    )> {
        crate::a11y::text::node_lines(self.semantic_view(), i)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_uses_long_field(&self, i: usize) -> bool {
        crate::a11y::text::uses_long_field(self.semantic_view(), i)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_lines_box_print(&self, i: usize, w: &crate::a11y::tree::Walk) -> u64 {
        crate::a11y::text::lines_box_print(self.semantic_view(), i, w)
    }
}

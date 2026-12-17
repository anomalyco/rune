//! Accessibility on the OS side: each window and overlay gets an AccessKit platform adapter
//! (UI Automation on Windows, NSAccessibility on macOS, AT-SPI on Linux, TalkBack on Android,
//! UIAccessibility on iOS). The adapter's handlers run wherever the OS calls them; they only
//! queue what they heard and wake the host, whose thread then activates the runtime's tree
//! (`a11y/tree.rs`), runs the actions and sends tree updates. Until a client asks, the runtime
//! builds nothing.
#![cfg_attr(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android", target_os = "ios"))), allow(dead_code))]

use std::sync::{Arc, Mutex};



use crate::a11y_ext::SemanticHostA11yExt;
use crate::runtime::Runtime;

#[doc(hidden)] pub use semantic::{SemanticActionFence, SemanticActionRejection, SemanticRevision};

#[doc(hidden)] pub mod actions;
#[cfg(any(target_os = "android", target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod android;
#[doc(hidden)] pub mod audit;
pub use audit::{A11yAuditOptions, A11yAuditRule, A11yIssue};
#[doc(hidden)] pub mod config;
#[doc(hidden)]
pub use config::env_a11y_disabled;
use config::log;
#[doc(hidden)] pub use rune_runtime::a11y::covered;
#[doc(hidden)] pub mod dump;
#[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod ios;
#[doc(hidden)] pub mod key_index;
#[doc(hidden)] pub mod node;
#[doc(hidden)] pub mod roles;
#[doc(hidden)] pub mod semantic;
#[doc(hidden)] pub mod text;
#[doc(hidden)]
pub mod throttle;
#[doc(hidden)]
pub mod tree;


#[doc(hidden)] pub use rune_runtime::a11y::announcement;
#[doc(hidden)] pub use announcement::Announcement;
#[cfg(any(test, feature = "test-helpers"))]
use announcement::MAX_QUEUED_PER_LANE;
pub use rune_a11y::{
    A11yTree, Action, ActionData, ActionHandler, ActionMask, ActionRequest, ActivationHandler,
    Affine, AriaCurrent, AutoComplete, BridgeChangeHandler, ChangeFlags, CustomAction,
    DeactivationHandler, FilterResult, HasPopup, Invalid, ListStyle, Live, Node, NodeEntry,
    NodeFlags, NodeId, NodeRef, Orientation, Point, Rect, Role, ScrollHint, ScrollUnit,
    SharedA11yTree, Size, SortDirection, TextDirection, TextPosition, TextSelection, Toggled,
    Tree, TreeId, TreeInfo, TreeUpdate, UpdateKind, Vec2, common_filter,
    common_filter_with_root_exception,
};
pub use roles::intern_role;

use crate::runtime::semantic::host_bridge::{Asked, InboxAction, PendingInbox};
#[cfg(any(test, feature = "test-helpers"))]
use crate::runtime::semantic::host_bridge::QueuedAction;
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
pub use crate::runtime::semantic::host_bridge::{Actions, Activation};
#[doc(hidden)]
pub use crate::runtime::semantic::host_bridge::{Deactivation, Inbox, Shared};

/// The platform-free half of a surface's adapter: what its handlers heard, and whether the
/// runtime's tree has been sent through it. A runtime outlives its surfaces (a window closed and
/// opened again gets a new adapter), and its tree only diffs against what the adapter it last
/// fed holds, so a new link drops that tree on first touch: nothing is sent through it until
/// its own client asks, and the update then holds the whole tree. Tests drive one in place of
/// an OS adapter.
pub struct AccessibilityLink {
    #[doc(hidden)]
    pub shared: Arc<Shared>,
    #[doc(hidden)] pub adopted: bool,
}

impl Default for AccessibilityLink {
    fn default() -> Self { Self::with_wake(Arc::new(|| {})) }
}

impl AccessibilityLink {
    /// A link no OS adapter wakes: tests call [`AccessibilityLink::activate`] themselves.
    pub fn new() -> Self { Self::default() }

    #[doc(hidden)]
    pub fn with_wake(wake: crate::Waker) -> Self {
        AccessibilityLink { shared: Arc::new(Shared { inbox: Mutex::default(), wake }), adopted: false }
    }

    /// What an assistive client's first request does: the next update holds the whole tree.
    pub fn activate(&self) { self.shared.push(Inbox::activate); }

    /// Drops the active tree when the assistive client disconnects or turns off.
    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "ios"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn deactivate(&self) { self.shared.push(Inbox::deactivate); }

    /// Queues one AccessKit action request tagged with the link's latest published
    /// [`SemanticRevision`] generation (`Generation`) and wakes the host to run it on the next frame.
    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "ios"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn queue_action(&self, request: ActionRequest) {
        self.shared.push(|i| i.push_action(request));
    }

    /// Queues a batch of AccessKit action requests under one lock with a single host wake.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn queue_actions(&self, requests: impl IntoIterator<Item = ActionRequest>) {
        self.shared.push(|i| { for req in requests { i.push_action(req); } });
    }

    /// Queues one per-axis scroll-offset update (`None` leaves that axis untouched) tagged with
    /// the link's latest published [`SemanticRevision`] generation.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn queue_partial_scroll_offset(&self, target_tree: rune_a11y::TreeId, target_node: rune_a11y::NodeId, x: Option<f64>, y: Option<f64>) {
        self.shared.push(|i| i.push_partial_scroll_offset(target_tree, target_node, x, y));
    }

    /// Queues one AccessKit action request tagged with an explicit [`SemanticRevision`] generation.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn queue_action_at_revision(&self, request: ActionRequest, revision: SemanticRevision) {
        self.shared.push(|i| {
            i.actions.push(QueuedAction { action: InboxAction::Request(request), fence: SemanticActionFence::Generation(revision) });
        });
    }

    /// Latest [`SemanticRevision`] published through this link (`NONE` before initial sync or
    /// after deactivation).
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn published_revision(&self) -> SemanticRevision {
        self.shared.inbox.lock().map_or(SemanticRevision::NONE, |i| i.published_revision)
    }

    /// Marks OS accessibility settings dirty so the runtime re-samples them on the next turn.
    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "ios"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn notify_settings_changed(&self) {
        self.shared.push(|i| i.settings = true);
    }

    /// Runs what the link heard on `rt`, then returns the tree's changes for the adapter, as a
    /// host's turn does. `name` names the root when the runtime has no window title.
    #[inline(always)]
    pub fn service<S: 'static>(&mut self, rt: &mut Runtime<S>, name: &str) -> Option<TreeUpdate> {
        self.service_core(rt.core_mut(), name)
    }

    fn service_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> Option<TreeUpdate> {
        self.receive(rt, name);
        self.update(rt)
    }

    /// The runtime's tree belonged to an earlier adapter: drop it before this link reads or
    /// writes it.
    fn adopt(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        if !std::mem::replace(&mut self.adopted, true) {
            if let Ok(mut inbox) = self.shared.inbox.lock() {
                inbox.published_revision = SemanticRevision::NONE;
            }
            rt.a11y_deactivate();
        }
    }

    fn record_published_revision(&self, rev: SemanticRevision) {
        if let Ok(mut inbox) = self.shared.inbox.lock()
            && inbox.asked == Asked::Nothing
        {
            inbox.published_revision = rev;
        }
    }

    #[doc(hidden)] pub fn take(&self) -> PendingInbox {
        self.shared.inbox.lock().map(|mut i| i.take_pending()).unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn receive_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        self.receive(rt, name)
    }

    #[doc(hidden)]
    #[allow(private_interfaces)]
    pub fn receive(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        let inbox = self.take();
        let view_was_current = (!self.adopted || inbox.asked != Asked::Nothing)
            && !rt.a11y_view_changed();
        self.adopt(rt);
        let mut host = rt.semantic_host();
        let mut queued = false;
        if inbox.settings {
            queued |= host.refresh_system_preferences();
        }
        match inbox.asked {
            Asked::Activate | Asked::Reactivate => {
                if inbox.asked == Asked::Reactivate {
                    host.clear_a11y_proxy_actions();
                    host.clear_revisioned_a11y_actions();
                }
                tree::activate(&mut host, name);
                queued |= tree::activation_build_pending(host.view());
            }
            Asked::Deactivate => tree::deactivate(&mut host),
            Asked::Nothing => {}
        }
        if log() && inbox.asked != Asked::Nothing {
            let said = if inbox.asked == Asked::Deactivate { "deactivated" } else { "activated" };
            eprintln!("rune: a11y {name:?}: {said}");
        }
        // Hidden surfaces can keep an outdated view until shown. Wake only on the change.
        queued |= view_was_current && tree::view_changed(host.view());
        for item in &inbox.actions {
            let result = if host.a11y().is_some() {
                match &item.action {
                    InboxAction::Request(req) => actions::action_fenced(&mut host, req, item.fence),
                    InboxAction::SetScrollOffset { target_tree, target_node, x, y } => {
                        actions::set_scroll_offset_fenced(&mut host, *target_tree, *target_node, *x, *y, item.fence)
                    }
                }
            } else {
                Err(SemanticActionRejection::InactiveTree)
            };
            let ran = result.is_ok();
            if log() {
                let (ak, target_node) = match &item.action {
                    InboxAction::Request(req) => (req.action, req.target_node),
                    InboxAction::SetScrollOffset { target_node, .. } => (rune_a11y::Action::SetScrollOffset, *target_node),
                };
                match result {
                    Ok(()) => eprintln!("rune: a11y {name:?}: {ak:?} on {target_node:?} queued"),
                    Err(reason) => eprintln!("rune: a11y {name:?}: {ak:?} on {target_node:?} refused ({reason:?})"),
                }
            }
            queued |= ran;
        }
        queued
    }

    /// True while an unprocessed deactivation or reactivation waits in `inbox`, so `update` and
    /// `update_paced` do not emit an incremental delta (`tree: None`) to a deactivated or freshly
    /// re-created `Placeholder` adapter before `receive` runs.
    fn has_pending_reset(&self) -> bool {
        self.shared
            .inbox
            .lock()
            .is_ok_and(|i| matches!(i.asked, Asked::Deactivate | Asked::Reactivate))
    }

    #[doc(hidden)] pub fn update(&mut self, rt: &mut crate::runtime::RuntimeCore) -> Option<TreeUpdate> {
        self.update_with_bounds(rt, tree::BoundsMode::Emit)
    }

    fn update_with_bounds(&mut self, rt: &mut crate::runtime::RuntimeCore, bounds: tree::BoundsMode) -> Option<TreeUpdate> {
        self.adopt(rt);
        if self.has_pending_reset() { return None; }
        let started = log().then(crate::time::now);
        let (update, revision) = tree::update_with_revision(&mut rt.semantic_host(), bounds)?;
        self.record_published_revision(revision);
        if let Some(t) = started { eprintln!("rune: a11y update ({revision}): {} nodes in {:.0} us", update.nodes.len(), t.elapsed().as_secs_f64() * 1e6); }
        Some(update)
    }

    /// Paced variant of [`Self::update`] for desktop window turns: during active scroll, drag,
    /// streaming, or back-to-back background poll commits, non-urgent updates wait up to
    /// [`throttle::SYNC_INTERVAL`] (80 ms), while urgent changes (activation, held announcements,
    /// user input commits, live-text updates, focus/proxy-focus/caret moves, modal/`a11y_modal`
    /// toggles, live-region updates, `Tx::announce`) and motion/streaming settling flush at once.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn update_paced(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        now: crate::time::Instant,
    ) -> Option<TreeUpdate> {
        self.update_paced_with_interval(rt, throttle, now, throttle::SYNC_INTERVAL)
    }

    #[cfg_attr(
        not(any(
            any(test, feature = "test-helpers"),
            all(
                feature = "accessibility",
                any(
                    target_os = "windows",
                    target_os = "macos",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "ios"
                )
            )
        )),
        allow(dead_code)
    )]
    #[doc(hidden)]
    #[allow(private_interfaces)]
    pub fn sync_in_place(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        target: &mut dyn tree::TreeCommitTarget,
    ) -> bool {
        self.sync_in_place_with_bounds(rt, tree::BoundsMode::Emit, target)
    }

    #[cfg_attr(
        not(any(
            any(test, feature = "test-helpers"),
            all(
                feature = "accessibility",
                any(
                    target_os = "windows",
                    target_os = "macos",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "ios"
                )
            )
        )),
        allow(dead_code)
    )]
    fn sync_in_place_with_bounds(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        bounds: tree::BoundsMode,
        target: &mut dyn tree::TreeCommitTarget,
    ) -> bool {
        self.adopt(rt);
        if self.has_pending_reset() {
            return false;
        }
        let started = log().then(crate::time::now);
        let mut record = |rev| self.record_published_revision(rev);
        let Some(revision) =
            tree::sync_in_place(&mut rt.semantic_host(), bounds, target, &mut record)
        else {
            return false;
        };
        if let Some(t) = started {
            eprintln!(
                "rune: a11y sync ({revision}) in {:.0} us",
                t.elapsed().as_secs_f64() * 1e6
            );
        }
        true
    }

    /// Evaluates the desktop pacing state machine and returns `Some(bounds_mode)` when a sync
    /// should execute now, or `None` when deferred/inactive.
    #[cfg_attr(
        not(any(
            any(test, feature = "test-helpers"),
            all(
                feature = "accessibility",
                any(target_os = "windows", target_os = "macos", target_os = "linux")
            )
        )),
        allow(dead_code)
    )]
    fn should_sync_paced(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        now: crate::time::Instant,
        interval: std::time::Duration,
    ) -> Option<tree::BoundsMode> {
        self.adopt(rt);
        if !rt.a11y_active() || self.has_pending_reset() {
            throttle.reset();
            return None;
        }
        let live_visible = rt.live_visible();
        if live_visible {
            rt.reset_covered_a11y();
        }
        let dragging = rt.pointer_captured() || rt.is_app_dragging() || rt.has_active_drag_out();
        let view = rt.semantic_view();
        let mut streaming = live_visible && tree::streaming_active(view);
        let mut motion = live_visible && view.non_streaming_motion_active();
        let pending_commit = tree::has_pending_commit(view);
        if streaming
            && !dragging
            && !rt.a11y_scroll_active()
            && !rt.host.window_motion_moving()
        {
            motion = false;
        }
        let commit_free_streaming = streaming
            && !pending_commit
            && !matches!(*throttle, throttle::State::Holding { .. });
        let dirty = tree::dirty_state_for_turn(view, dragging);
        if commit_free_streaming {
            if matches!(*throttle, throttle::State::Cooldown { last_sync } if now < last_sync + interval)
                && !dirty.urgent_semantic_dirty
            {
                return None;
            }
            if !(dirty.urgent_semantic_dirty && matches!(*throttle, throttle::State::Cooldown { .. }))
            {
                motion = true;
                streaming = false;
            }
        }
        let settling_motion = !motion
            && !streaming
            && matches!(
                *throttle,
                throttle::State::Defer { .. }
                    | throttle::State::Cooldown { .. }
                    | throttle::State::Holding { .. }
            );
        let event = if !motion
            && !streaming
            && !settling_motion
            && tree::is_background_poll_commit(view)
        {
            throttle::Event::PollCommit {
                now,
                urgent: dirty.urgent_semantic_dirty,
            }
        } else {
            let urgent = if motion {
                dirty.urgent_semantic_dirty
            } else {
                *throttle != throttle::State::Rest && tree::urgent_from_dirty(view, dirty)
            };
            throttle::Event::Turn {
                now,
                motion,
                streaming,
                urgent,
            }
        };
        let deadline_flush = throttle::is_defer_deadline(*throttle, event);
        let mut sync = false;
        for throttle::Effect::SyncNow in throttle::step_with_interval(throttle, event, interval) {
            sync = true;
        }
        sync.then_some(if deadline_flush {
            tree::BoundsMode::ForceFlush
        } else if matches!(*throttle, throttle::State::Defer { .. }) {
            tree::BoundsMode::DeferInMotion
        } else {
            tree::BoundsMode::Emit
        })
    }

    #[cfg_attr(
        not(all(
            feature = "accessibility",
            any(target_os = "windows", target_os = "macos", target_os = "linux")
        )),
        allow(dead_code)
    )]
    #[doc(hidden)]
    #[allow(private_interfaces, private_bounds)]
    pub fn sync_paced_in_place(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        last_sync_dur: &mut std::time::Duration,
        mut now_fn: impl FnMut() -> crate::time::Instant,
        target: &mut dyn tree::TreeCommitTarget,
        after_sync: impl FnOnce(&crate::runtime::RuntimeCore),
    ) -> bool {
        let interval = throttle::adaptive_interval(*last_sync_dur);
        let sync_start = now_fn();
        let Some(bounds) = self.should_sync_paced(rt, throttle, sync_start, interval) else {
            return false;
        };
        if self.sync_in_place_with_bounds(rt, bounds, target) {
            after_sync(rt);
            let finished_at = now_fn();
            *last_sync_dur = finished_at.saturating_duration_since(sync_start);
            if bounds != tree::BoundsMode::DeferInMotion {
                throttle.record_sync_finished(finished_at);
            }
            true
        } else {
            false
        }
    }

    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn update_paced_with_interval(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        now: crate::time::Instant,
        interval: std::time::Duration,
    ) -> Option<TreeUpdate> {
        let bounds = self.should_sync_paced(rt, throttle, now, interval)?;
        self.update_with_bounds(rt, bounds)
    }

    /// Runs paced tree building and `dispatch`, recording the full combined
    /// `update_paced_with_interval + dispatch` duration into `last_sync_dur` so
    /// [`throttle::adaptive_interval`] reflects total accessibility work.
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn sync_paced_with(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        last_sync_dur: &mut std::time::Duration,
        mut now_fn: impl FnMut() -> crate::time::Instant,
        dispatch: impl FnOnce(&crate::runtime::RuntimeCore, TreeUpdate),
    ) -> bool {
        let interval = throttle::adaptive_interval(*last_sync_dur);
        let sync_start = now_fn();
        let Some(bounds) = self.should_sync_paced(rt, throttle, sync_start, interval) else {
            return false;
        };
        if let Some(update) = self.update_with_bounds(rt, bounds) {
            dispatch(rt, update);
            let finished_at = now_fn();
            *last_sync_dur = finished_at.saturating_duration_since(sync_start);
            if bounds != tree::BoundsMode::DeferInMotion {
                throttle.record_sync_finished(finished_at);
            }
            true
        } else {
            false
        }
    }
}

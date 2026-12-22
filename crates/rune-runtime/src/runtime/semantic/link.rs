//! Platform-free half of a surface's accessibility adapter ([`AccessibilityLink`]).
//!
//! Kept in `rune-runtime` core so platform host crates (`a11y_host`, future `rune-host`) compile
//! strictly on top of `rune-runtime` with zero dependency on `rune-runtime-a11y`. Concrete tree
//! builds, action resolution, desktop sync-pacing classification, and `RUNE_A11Y_LOG` dispatch
//! lazily through [`super::hooks::a11y`].

#![forbid(unsafe_code)]

/// Outcome of draining [`AccessibilityLink`]'s inbox without conflating accepted accessibility
/// actions with stale-activation, view-change, or preference-change redraw requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct ReceiveOutcome {
    /// An accepted action, preference change, or stale activation/view change requires a frame.
    pub needs_redraw: bool,
    /// At least one accessibility action from the inbox was accepted and queued for dispatch.
    pub action_queued: bool,
}

#[cfg(any(feature = "a11y-tree", test))]
mod active {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use rune_a11y::{Action, ActionRequest, TreeUpdate};
    #[cfg(any(test, feature = "test-helpers"))]
    use rune_a11y::{NodeId, TreeId};

    #[cfg(any(test, feature = "test-helpers"))]
    use crate::runtime::semantic::hooks::SemanticActionFence;
    use crate::a11y::batch::{PreparedBatch, RecycledBatchBufs};
    use crate::runtime::semantic::hooks::{
        self, BoundsMode, PacedTurn, SemanticActionRejection, SemanticRevision,
    };
    #[cfg(any(test, feature = "test-helpers"))]
    use crate::runtime::semantic::host_bridge::QueuedAction;
    use crate::runtime::semantic::host_bridge::{
        Asked, Inbox, InboxAction, PendingInbox, Shared, TreeCommitTarget,
    };
    use crate::runtime::semantic::throttle;
    use crate::runtime::{Runtime, RuntimeCore};
    use crate::time::Instant;

    /// The platform-free half of a surface's adapter: what its handlers heard, and whether the
    /// runtime's tree has been sent through it. A runtime outlives its surfaces (a window closed
    /// and opened again gets a new adapter), and its tree only diffs against what the adapter it
    /// last fed holds, so a new link drops that tree on first touch: nothing is sent through it
    /// until its own client asks, and the update then holds the whole tree. Tests drive one in
    /// place of an OS adapter.
    pub struct AccessibilityLink {
        #[doc(hidden)]
        pub shared: Arc<Shared>,
        #[doc(hidden)]
        pub adopted: bool,
    }

    impl Default for AccessibilityLink {
        fn default() -> Self {
            Self::with_wake(Arc::new(|| {}))
        }
    }

    impl AccessibilityLink {
        /// A link no OS adapter wakes: tests call [`AccessibilityLink::activate`] themselves.
        pub fn new() -> Self {
            Self::default()
        }

        #[doc(hidden)]
        pub fn with_wake(wake: crate::Waker) -> Self {
            AccessibilityLink {
                shared: Arc::new(Shared {
                    inbox: Mutex::default(),
                    wake,
                }),
                adopted: false,
            }
        }

        /// What an assistive client's first request does: the next update holds the whole tree.
        pub fn activate(&self) {
            self.shared.push(Inbox::activate);
        }

        /// Drops the active tree when the assistive client disconnects or turns off.
        #[cfg_attr(
            not(any(
                all(feature = "accessibility", target_os = "ios"),
                any(test, feature = "test-helpers")
            )),
            allow(dead_code)
        )]
        #[doc(hidden)]
        pub fn deactivate(&self) {
            self.shared.push(Inbox::deactivate);
        }

        /// Queues one AccessKit action request tagged with the link's latest published
        /// [`SemanticRevision`] generation (`Generation`) and wakes the host to run it on the next
        /// frame.
        #[cfg_attr(
            not(any(
                all(feature = "accessibility", target_os = "ios"),
                any(test, feature = "test-helpers")
            )),
            allow(dead_code)
        )]
        #[doc(hidden)]
        pub fn queue_action(&self, request: ActionRequest) {
            self.shared.push(|i| i.push_action(request));
        }

        /// Queues a batch of AccessKit action requests under one lock with a single host wake.
        #[cfg(any(test, feature = "test-helpers"))]
        #[doc(hidden)]
        pub fn queue_actions(&self, requests: impl IntoIterator<Item = ActionRequest>) {
            self.shared.push(|i| {
                for req in requests {
                    i.push_action(req);
                }
            });
        }

        /// Queues one per-axis scroll-offset update (`None` leaves that axis untouched) tagged
        /// with the link's latest published [`SemanticRevision`] generation.
        #[cfg(any(test, feature = "test-helpers"))]
        #[doc(hidden)]
        pub fn queue_partial_scroll_offset(
            &self,
            target_tree: TreeId,
            target_node: NodeId,
            x: Option<f64>,
            y: Option<f64>,
        ) {
            self.shared
                .push(|i| i.push_partial_scroll_offset(target_tree, target_node, x, y));
        }

        /// Queues one AccessKit action request tagged with an explicit [`SemanticRevision`]
        /// generation.
        #[cfg(any(test, feature = "test-helpers"))]
        #[doc(hidden)]
        pub fn queue_action_at_revision(
            &self,
            request: ActionRequest,
            revision: SemanticRevision,
        ) {
            self.shared.push(|i| {
                i.actions.push(QueuedAction {
                    action: InboxAction::Request(request),
                    fence: SemanticActionFence::Generation(revision),
                });
            });
        }

        /// Latest [`SemanticRevision`] published through this link (`NONE` before initial sync or
        /// after deactivation).
        #[cfg(any(test, feature = "test-helpers"))]
        #[doc(hidden)]
        pub fn published_revision(&self) -> SemanticRevision {
            self.shared
                .inbox
                .lock()
                .map_or(SemanticRevision::NONE, |i| i.published_revision)
        }

        /// Marks OS accessibility settings dirty so the runtime re-samples them on the next turn.
        #[cfg_attr(
            not(any(
                all(feature = "accessibility", target_os = "ios"),
                any(test, feature = "test-helpers")
            )),
            allow(dead_code)
        )]
        #[doc(hidden)]
        pub fn notify_settings_changed(&self) {
            self.shared.push(|i| i.settings = true);
        }

        /// Runs what the link heard on `rt`, then returns the tree's changes for the adapter, as a
        /// host's turn does. `name` names the root when the runtime has no window title.
        #[inline(always)]
        pub fn service<S: 'static>(&mut self, rt: &mut Runtime<S>, name: &str) -> Option<TreeUpdate> {
            self.service_core(rt.core_mut(), name)
        }

        fn service_core(&mut self, rt: &mut RuntimeCore, name: &str) -> Option<TreeUpdate> {
            self.receive(rt, name);
            self.update(rt)
        }

        /// The runtime's tree belonged to an earlier adapter: drop it before this link reads or
        /// writes it.
        fn adopt(&mut self, rt: &mut RuntimeCore) {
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

        #[doc(hidden)]
        pub fn take(&self) -> PendingInbox {
            self.shared
                .inbox
                .lock()
                .map(|mut i| i.take_pending())
                .unwrap_or_default()
        }

        #[cfg(any(test, feature = "test-helpers"))]
        #[doc(hidden)]
        pub fn receive_core(&mut self, rt: &mut RuntimeCore, name: &str) -> bool {
            self.receive(rt, name)
        }

        #[doc(hidden)]
        #[allow(private_interfaces)]
        pub fn receive(&mut self, rt: &mut RuntimeCore, name: &str) -> bool {
            self.receive_detail(rt, name).needs_redraw
        }

        /// Drains the pending inbox, reporting separately whether a frame is needed and whether at
        /// least one accessibility action was accepted and queued for dispatch.
        #[doc(hidden)]
        #[allow(private_interfaces)]
        pub fn receive_detail(
            &mut self,
            rt: &mut RuntimeCore,
            name: &str,
        ) -> super::ReceiveOutcome {
            let inbox = self.take();
            let view_was_current =
                (!self.adopted || inbox.asked != Asked::Nothing) && !rt.a11y_view_changed();
            self.adopt(rt);
            let hooks = hooks::a11y();
            let mut host = rt.semantic_host();
            let mut needs_redraw = false;
            let mut action_queued = false;
            if inbox.settings {
                needs_redraw |= host.refresh_system_preferences();
            }
            match inbox.asked {
                Asked::Activate | Asked::Reactivate => {
                    if inbox.asked == Asked::Reactivate {
                        host.clear_a11y_proxy_actions();
                        host.clear_revisioned_a11y_actions();
                    }
                    (hooks.activate)(&mut host, name);
                    needs_redraw |= (hooks.activation_build_pending)(host.view());
                }
                Asked::Deactivate => (hooks.deactivate)(&mut host),
                Asked::Nothing => {}
            }
            if (hooks.log_enabled)() && inbox.asked != Asked::Nothing {
                let said = if inbox.asked == Asked::Deactivate {
                    "deactivated"
                } else {
                    "activated"
                };
                eprintln!("rune: a11y {name:?}: {said}");
            }
            // Hidden surfaces can keep an outdated view until shown. Wake only on the change.
            needs_redraw |= view_was_current && (hooks.view_changed)(host.view());
            for item in &inbox.actions {
                let result = if host.a11y_slot().is_some() {
                    match &item.action {
                        InboxAction::Request(req) => {
                            (hooks.action_fenced)(&mut host, req, item.fence)
                        }
                        InboxAction::SetScrollOffset {
                            target_tree,
                            target_node,
                            x,
                            y,
                        } => (hooks.set_scroll_offset_fenced)(
                            &mut host,
                            *target_tree,
                            *target_node,
                            *x,
                            *y,
                            item.fence,
                        ),
                    }
                } else {
                    Err(SemanticActionRejection::InactiveTree)
                };
                let ran = result.is_ok();
                if (hooks.log_enabled)() {
                    let (ak, target_node) = match &item.action {
                        InboxAction::Request(req) => (req.action, req.target_node),
                        InboxAction::SetScrollOffset { target_node, .. } => {
                            (Action::SetScrollOffset, *target_node)
                        }
                    };
                    match result {
                        Ok(()) => {
                            eprintln!("rune: a11y {name:?}: {ak:?} on {target_node:?} queued")
                        }
                        Err(reason) => eprintln!(
                            "rune: a11y {name:?}: {ak:?} on {target_node:?} refused ({reason:?})"
                        ),
                    }
                }
                action_queued |= ran;
                needs_redraw |= ran;
            }
            super::ReceiveOutcome {
                needs_redraw,
                action_queued,
            }
        }

        /// True while an unprocessed deactivation or reactivation waits in `inbox`, so `update`
        /// and `update_paced` do not emit an incremental delta (`tree: None`) to a deactivated or
        /// freshly re-created `Placeholder` adapter before `receive` runs.
        fn has_pending_reset(&self) -> bool {
            self.shared
                .inbox
                .lock()
                .is_ok_and(|i| matches!(i.asked, Asked::Deactivate | Asked::Reactivate))
        }

        #[doc(hidden)]
        pub fn update(&mut self, rt: &mut RuntimeCore) -> Option<TreeUpdate> {
            self.update_with_bounds(rt, BoundsMode::Emit)
        }

        fn update_with_bounds(
            &mut self,
            rt: &mut RuntimeCore,
            bounds: BoundsMode,
        ) -> Option<TreeUpdate> {
            self.adopt(rt);
            if self.has_pending_reset() {
                return None;
            }
            let hooks = hooks::a11y();
            let started = (hooks.log_enabled)().then(crate::time::now);
            let (update, revision) =
                (hooks.update_with_revision)(&mut rt.semantic_host(), bounds)?;
            self.record_published_revision(revision);
            if let Some(t) = started {
                eprintln!(
                    "rune: a11y update ({revision}): {} nodes in {:.0} us",
                    update.nodes.len(),
                    t.elapsed().as_secs_f64() * 1e6
                );
            }
            Some(update)
        }

        /// Paced variant of [`Self::update`] for desktop window turns: during active scroll, drag,
        /// streaming, or back-to-back background poll commits, non-urgent updates wait up to
        /// [`throttle::SYNC_INTERVAL`] (80 ms), while urgent changes (activation, held
        /// announcements, user input commits, live-text updates, focus/proxy-focus/caret moves,
        /// modal/`a11y_modal` toggles, live-region updates, `Tx::announce`) and motion/streaming
        /// settling flush at once.
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline]
        #[doc(hidden)]
        pub fn update_paced(
            &mut self,
            rt: &mut RuntimeCore,
            throttle: &mut throttle::State,
            now: Instant,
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
            rt: &mut RuntimeCore,
            target: &mut dyn TreeCommitTarget,
        ) -> bool {
            self.sync_in_place_with_bounds(rt, BoundsMode::Emit, target)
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
            rt: &mut RuntimeCore,
            bounds: BoundsMode,
            target: &mut dyn TreeCommitTarget,
        ) -> bool {
            self.adopt(rt);
            if self.has_pending_reset() {
                return false;
            }
            let hooks = hooks::a11y();
            let started = (hooks.log_enabled)().then(crate::time::now);
            let mut record = |rev| self.record_published_revision(rev);
            let Some(revision) =
                (hooks.sync_in_place)(&mut rt.semantic_host(), bounds, target, &mut record)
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
            rt: &mut RuntimeCore,
            throttle: &mut throttle::State,
            now: Instant,
            interval: Duration,
        ) -> Option<BoundsMode> {
            self.adopt(rt);
            if !rt.a11y_active() || self.has_pending_reset() {
                throttle.reset();
                return None;
            }
            let live_visible = rt.live_visible();
            if live_visible {
                rt.reset_covered_a11y();
            }
            let turn = PacedTurn {
                live_visible,
                dragging: rt.pointer_captured()
                    || rt.is_app_dragging()
                    || rt.has_active_drag_out(),
                scroll_active: rt.a11y_scroll_active(),
                window_motion_moving: rt.host.window_motion_moving(),
            };
            (hooks::a11y().paced_bounds_mode)(rt.semantic_view(), throttle, now, interval, turn)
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
            rt: &mut RuntimeCore,
            throttle: &mut throttle::State,
            last_sync_dur: &mut Duration,
            mut now_fn: impl FnMut() -> Instant,
            target: &mut dyn TreeCommitTarget,
            after_sync: impl FnOnce(&RuntimeCore),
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
                if bounds != BoundsMode::DeferInMotion {
                    throttle.record_sync_finished(finished_at);
                }
                true
            } else {
                false
            }
        }

        /// Extracts a `Send`able [`PreparedBatch`] without locking [`rune_a11y::SharedA11yTree`],
        /// recording its monotonic revision before returning for asynchronous worker submission.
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
        #[doc(hidden)]
        #[allow(private_interfaces)]
        pub fn prepare_batch(&mut self, rt: &mut RuntimeCore) -> Option<PreparedBatch> {
            let mut bufs = RecycledBatchBufs::default();
            self.prepare_batch_with_bounds(rt, BoundsMode::Emit, &mut bufs)
        }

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
        #[doc(hidden)]
        #[allow(private_interfaces)]
        pub fn prepare_batch_with_bufs(
            &mut self,
            rt: &mut RuntimeCore,
            bufs: &mut RecycledBatchBufs,
        ) -> Option<PreparedBatch> {
            self.prepare_batch_with_bounds(rt, BoundsMode::Emit, bufs)
        }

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
        fn prepare_batch_with_bounds(
            &mut self,
            rt: &mut RuntimeCore,
            bounds: BoundsMode,
            bufs: &mut RecycledBatchBufs,
        ) -> Option<PreparedBatch> {
            self.adopt(rt);
            if self.has_pending_reset() {
                return None;
            }
            let hooks = hooks::a11y();
            let started = (hooks.log_enabled)().then(crate::time::now);
            let mut record = |rev| self.record_published_revision(rev);
            let prepared =
                (hooks.prepare_batch)(&mut rt.semantic_host(), bounds, bufs, &mut record)?;
            if let Some(t) = started {
                eprintln!(
                    "rune: a11y prepare ({}) in {:.0} us",
                    prepared.revision,
                    t.elapsed().as_secs_f64() * 1e6
                );
            }
            Some(prepared)
        }

        /// Paced variant of [`Self::prepare_batch`] for desktop hosts dispatching batches onto the
        /// lazy off-thread `rune-a11y` worker without blocking on [`rune_a11y::SharedA11yTree`].
        #[cfg_attr(
            not(all(
                feature = "accessibility",
                any(target_os = "windows", target_os = "macos", target_os = "linux")
            )),
            allow(dead_code)
        )]
        #[doc(hidden)]
        #[allow(private_interfaces)]
        pub fn prepare_batch_paced(
            &mut self,
            rt: &mut RuntimeCore,
            throttle: &mut throttle::State,
            last_sync_dur: &mut Duration,
            mut now_fn: impl FnMut() -> Instant,
            bufs: &mut RecycledBatchBufs,
        ) -> Option<PreparedBatch> {
            let interval = throttle::adaptive_interval(*last_sync_dur);
            let sync_start = now_fn();
            let bounds = self.should_sync_paced(rt, throttle, sync_start, interval)?;
            let prepared = self.prepare_batch_with_bounds(rt, bounds, bufs)?;
            let finished_at = now_fn();
            *last_sync_dur = finished_at.saturating_duration_since(sync_start);
            if bounds != BoundsMode::DeferInMotion {
                throttle.record_sync_finished(finished_at);
            }
            Some(prepared)
        }

        #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
        #[doc(hidden)]
        pub fn update_paced_with_interval(
            &mut self,
            rt: &mut RuntimeCore,
            throttle: &mut throttle::State,
            now: Instant,
            interval: Duration,
        ) -> Option<TreeUpdate> {
            let bounds = self.should_sync_paced(rt, throttle, now, interval)?;
            self.update_with_bounds(rt, bounds)
        }

        /// Runs paced tree building and `dispatch`, recording the full combined
        /// `update_paced_with_interval + dispatch` duration into `last_sync_dur` so
        /// [`throttle::adaptive_interval`] reflects total accessibility work.
        #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
        #[doc(hidden)]
        pub fn sync_paced_with(
            &mut self,
            rt: &mut RuntimeCore,
            throttle: &mut throttle::State,
            last_sync_dur: &mut Duration,
            mut now_fn: impl FnMut() -> Instant,
            dispatch: impl FnOnce(&RuntimeCore, TreeUpdate),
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
                if bounds != BoundsMode::DeferInMotion {
                    throttle.record_sync_finished(finished_at);
                }
                true
            } else {
                false
            }
        }
    }
}

#[cfg(not(any(feature = "a11y-tree", test)))]
#[allow(dead_code)]
mod stub {
    use crate::a11y::TreeUpdate;
    use crate::runtime::Runtime;

    /// No-op accessibility link when `a11y-tree` is disabled.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct AccessibilityLink;

    impl AccessibilityLink {
        /// A no-op link when `a11y-tree` is disabled.
        #[inline(always)]
        pub fn new() -> Self {
            Self
        }

        /// No-op when `a11y-tree` is disabled.
        #[inline(always)]
        pub fn activate(&self) {}

        /// Always returns `None` when `a11y-tree` is disabled.
        #[inline(always)]
        pub fn service<S: 'static>(
            &mut self,
            _rt: &mut Runtime<S>,
            _name: &str,
        ) -> Option<TreeUpdate> {
            None
        }
    }
}

#[cfg(any(feature = "a11y-tree", test))]
pub use active::AccessibilityLink;
#[cfg(not(any(feature = "a11y-tree", test)))]
pub use stub::AccessibilityLink;

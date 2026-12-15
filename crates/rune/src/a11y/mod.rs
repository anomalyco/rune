//! Accessibility on the OS side: each window and overlay gets an AccessKit platform adapter
//! (UI Automation on Windows, NSAccessibility on macOS, AT-SPI on Linux, TalkBack on Android,
//! UIAccessibility on iOS). The adapter's handlers run wherever the OS calls them; they only
//! queue what they heard and wake the host, whose thread then activates the runtime's tree
//! (`a11y/tree.rs`), runs the actions and sends tree updates. Until a client asks, the runtime
//! builds nothing.
#![cfg_attr(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android", target_os = "ios"))), allow(dead_code))]

use std::sync::{Arc, Mutex};

#[cfg(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android"))))]
use rune_a11y::{ActionHandler, ActivationHandler};
use rune_a11y::{ActionRequest, DeactivationHandler, TreeUpdate};

use crate::runtime::Runtime;

pub(crate) use semantic::{SemanticActionFence, SemanticActionRejection, SemanticRevision};

pub(crate) mod actions;
#[cfg(test)]
mod actions_tests;
#[cfg(any(target_os = "android", target_os = "ios", test))]
pub(crate) mod android;
#[cfg(test)]
mod announce_tests;
#[cfg(test)]
mod aria_tests;
#[cfg(test)]
mod auto_complete_tests;
#[cfg(test)]
mod checked_tests;
pub(crate) mod config;
#[cfg(test)]
mod config_tests;
pub(crate) use config::env_a11y_disabled;
use config::log;
pub(crate) mod covered;
#[cfg(test)]
mod covered_tests;
#[cfg(test)]
mod current_tests;
#[cfg(test)]
mod custom_actions_tests;
#[cfg(any(feature = "json", target_arch = "wasm32", test))]
pub(crate) mod dump;
#[cfg(test)]
mod dump_tests;
#[cfg(test)]
mod help_name_tests;
#[cfg(any(target_os = "ios", test))]
pub(crate) mod ios;
#[cfg(test)]
mod ios_tests;
pub(crate) mod key_index;
#[cfg(test)]
mod macos_tests;
pub(crate) mod node;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod proxy_tests;
#[cfg(test)]
mod role_description_tests;
pub(crate) mod roles;
pub(crate) mod semantic;
#[cfg(test)]
mod semantic_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_support;
pub(crate) mod text;
pub(crate) mod throttle;
pub(crate) mod tree;
#[cfg(test)]
mod tree_tests;
#[cfg(test)]
mod unix_tests;
#[cfg(test)]
mod virtual_set_pos_tests;

#[cfg(any(all(feature = "accessibility", target_os = "macos"), test))]
mod macos;

/// Installs the macOS `NSApplication` hooks for `AXManualAccessibility` and
/// `AXEnhancedUserInterface` once per process so assistive and window-management clients
/// can activate Rune's accessibility tree before querying any window's `NSView`.
#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(crate) fn install_macos_app_accessibility() {
    if !env_a11y_disabled() { macos::install_app_accessibility(); }
}
/// Whether macOS reports an active assistive client (VoiceOver, Switch Control, or app-level AX).
#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(crate) fn macos_assistive_client_active() -> bool { !env_a11y_disabled() && macos::assistive_client_active() }
#[cfg(all(not(feature = "accessibility"), target_os = "macos"))]
pub(crate) fn macos_assistive_client_active() -> bool { false }

/// Whether the OS reports an active screen reader (VoiceOver / Switch Control /
/// `AXEnhancedUserInterface` on macOS, `SPI_GETSCREENREADER` on Windows, or AT-SPI
/// `ScreenReaderEnabled` on Linux); `AXManualAccessibility`-only tools return `false`.
#[cfg_attr(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux"))), allow(dead_code))]
pub(crate) fn system_screen_reader_active() -> bool {
    if env_a11y_disabled() { return false; }
    #[cfg(all(feature = "accessibility", target_os = "macos"))]
    return macos::screen_reader_active();
    #[cfg(all(feature = "accessibility", target_os = "windows"))]
    return crate::platform::win32::screen_reader();
    #[cfg(all(feature = "accessibility", target_os = "linux"))]
    return unix::screen_reader_active();
    #[allow(unreachable_code)]
    false
}
#[cfg(all(feature = "accessibility", target_os = "linux"))]
mod unix;
#[cfg(all(feature = "accessibility", target_os = "windows"))]
mod windows;

mod announcement;
pub(crate) use announcement::Announcement;
#[cfg(test)]
use announcement::MAX_QUEUED_PER_LANE;
pub use roles::intern_role;

/// An action queued by an adapter handler: a standard AccessKit [`ActionRequest`] or a per-axis
/// scroll-offset update (`None` leaves that axis untouched at its live runtime offset).
enum InboxAction {
    Request(ActionRequest),
    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "windows"), test)), allow(dead_code))]
    SetScrollOffset { target_tree: rune_a11y::TreeId, target_node: rune_a11y::NodeId, x: Option<f64>, y: Option<f64> },
}

/// An action request queued by an adapter handler paired with its runtime staleness fence.
struct QueuedAction {
    action: InboxAction,
    fence: SemanticActionFence,
}

/// Pending inbox items drained by [`AccessibilityLink::take`], preserving `published_revision`.
#[derive(Default)]
struct PendingInbox {
    asked: Asked,
    actions: Vec<QueuedAction>,
    settings: bool,
}

/// What the adapter's handlers heard since the host last looked.
#[derive(Default)]
pub(crate) struct Inbox {
    asked: Asked,
    actions: Vec<QueuedAction>,
    /// The system's accessibility settings or colours changed (reduced motion, a contrast
    /// theme): the runtime reads them again.
    settings: bool,
    /// Latest [`SemanticRevision`] emitted through this link, used to tag async adapter actions.
    published_revision: SemanticRevision,
}

impl Inbox {
    fn activate(&mut self) {
        self.asked = match self.asked {
            Asked::Deactivate | Asked::Reactivate => Asked::Reactivate,
            Asked::Nothing | Asked::Activate => Asked::Activate,
        };
    }

    #[cfg_attr(not(any(all(feature = "accessibility", any(target_os = "windows", target_os = "linux", target_os = "ios", target_os = "macos")), test)), allow(dead_code))]
    fn deactivate(&mut self) {
        self.asked = Asked::Deactivate;
        self.actions.clear();
        self.published_revision = SemanticRevision::NONE;
    }

    fn push_action(&mut self, request: ActionRequest) {
        let fence = SemanticActionFence::Generation(self.published_revision);
        self.actions.push(QueuedAction { action: InboxAction::Request(request), fence });
    }

    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "windows"), test)), allow(dead_code))]
    fn push_partial_scroll_offset(&mut self, target_tree: rune_a11y::TreeId, target_node: rune_a11y::NodeId, x: Option<f64>, y: Option<f64>) {
        let fence = SemanticActionFence::Generation(self.published_revision);
        self.actions.push(QueuedAction { action: InboxAction::SetScrollOffset { target_tree, target_node, x, y }, fence });
    }

    fn take_pending(&mut self) -> PendingInbox {
        PendingInbox {
            asked: std::mem::take(&mut self.asked),
            actions: std::mem::take(&mut self.actions),
            settings: std::mem::take(&mut self.settings),
        }
    }
}

/// What a client asked of the runtime's tree in this turn.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(not(any(all(feature = "accessibility", any(target_os = "windows", target_os = "linux", target_os = "ios", target_os = "macos")), test)), allow(dead_code))]
enum Asked {
    #[default]
    Nothing,
    Activate,
    Deactivate,
    /// A new activation followed a deactivation. The old client's pending actions still expire.
    Reactivate,
}

/// The queue between the adapter's handlers (any thread) and the host's thread.
pub(crate) struct Shared {
    inbox: Mutex<Inbox>,
    wake: crate::Waker,
}

impl Shared {
    fn push(&self, f: impl FnOnce(&mut Inbox)) {
        self.enqueue(f);
        self.wake();
    }

    fn enqueue(&self, f: impl FnOnce(&mut Inbox)) {
        if let Ok(mut inbox) = self.inbox.lock() {
            f(&mut inbox);
        }
    }

    fn wake(&self) {
        (self.wake)();
    }
}

#[cfg(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android"))))]
pub(super) struct Activation(pub(super) Arc<Shared>);
#[cfg(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android"))))]
impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        // The host's thread builds the tree on the wake; the adapter answers with a
        // placeholder until then.
        self.0.push(Inbox::activate);
        None
    }
}

#[cfg(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android"))))]
pub(super) struct Actions(pub(super) Arc<Shared>);
#[cfg(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android"))))]
impl ActionHandler for Actions {
    fn do_action(&mut self, request: ActionRequest) {
        self.0.push(|i| i.push_action(request));
    }
}

#[cfg_attr(not(all(feature = "accessibility", target_os = "linux")), allow(dead_code))]
struct Deactivation(Arc<Shared>);
impl DeactivationHandler for Deactivation {
    fn deactivate_accessibility(&mut self) {
        self.0.push(Inbox::deactivate);
    }
}

/// The platform-free half of a surface's adapter: what its handlers heard, and whether the
/// runtime's tree has been sent through it. A runtime outlives its surfaces (a window closed and
/// opened again gets a new adapter), and its tree only diffs against what the adapter it last
/// fed holds, so a new link drops that tree on first touch: nothing is sent through it until
/// its own client asks, and the update then holds the whole tree. Tests drive one in place of
/// an OS adapter.
pub struct AccessibilityLink {
    pub(super) shared: Arc<Shared>,
    adopted: bool,
}

impl Default for AccessibilityLink {
    fn default() -> Self { Self::with_wake(Arc::new(|| {})) }
}

impl AccessibilityLink {
    /// A link no OS adapter wakes: tests call [`AccessibilityLink::activate`] themselves.
    pub fn new() -> Self { Self::default() }

    pub(crate) fn with_wake(wake: crate::Waker) -> Self {
        AccessibilityLink { shared: Arc::new(Shared { inbox: Mutex::default(), wake }), adopted: false }
    }

    /// What an assistive client's first request does: the next update holds the whole tree.
    pub fn activate(&self) { self.shared.push(Inbox::activate); }

    /// Drops the active tree when the assistive client disconnects or turns off.
    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "ios"), test)), allow(dead_code))]
    pub(crate) fn deactivate(&self) { self.shared.push(Inbox::deactivate); }

    /// Queues one AccessKit action request tagged with the link's latest published
    /// [`SemanticRevision`] generation (`Generation`) and wakes the host to run it on the next frame.
    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "ios"), test)), allow(dead_code))]
    pub(crate) fn queue_action(&self, request: ActionRequest) {
        self.shared.push(|i| i.push_action(request));
    }

    /// Queues a batch of AccessKit action requests under one lock with a single host wake.
    #[cfg(test)]
    pub(crate) fn queue_actions(&self, requests: impl IntoIterator<Item = ActionRequest>) {
        self.shared.push(|i| { for req in requests { i.push_action(req); } });
    }

    /// Queues one per-axis scroll-offset update (`None` leaves that axis untouched) tagged with
    /// the link's latest published [`SemanticRevision`] generation.
    #[cfg(test)]
    pub(crate) fn queue_partial_scroll_offset(&self, target_tree: rune_a11y::TreeId, target_node: rune_a11y::NodeId, x: Option<f64>, y: Option<f64>) {
        self.shared.push(|i| i.push_partial_scroll_offset(target_tree, target_node, x, y));
    }

    /// Queues one AccessKit action request tagged with an explicit [`SemanticRevision`] generation.
    #[cfg(test)]
    pub(crate) fn queue_action_at_revision(&self, request: ActionRequest, revision: SemanticRevision) {
        self.shared.push(|i| {
            i.actions.push(QueuedAction { action: InboxAction::Request(request), fence: SemanticActionFence::Generation(revision) });
        });
    }

    /// Latest [`SemanticRevision`] published through this link (`NONE` before initial sync or
    /// after deactivation).
    #[cfg(test)]
    pub(crate) fn published_revision(&self) -> SemanticRevision {
        self.shared.inbox.lock().map_or(SemanticRevision::NONE, |i| i.published_revision)
    }

    /// Marks OS accessibility settings dirty so the runtime re-samples them on the next turn.
    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "ios"), test)), allow(dead_code))]
    pub(crate) fn notify_settings_changed(&self) {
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

    fn take(&self) -> PendingInbox {
        self.shared.inbox.lock().map(|mut i| i.take_pending()).unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn receive_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        self.receive(rt, name)
    }

    pub(super) fn receive(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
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

    pub(super) fn update(&mut self, rt: &mut crate::runtime::RuntimeCore) -> Option<TreeUpdate> {
        self.update_with_flush(rt, false)
    }

    fn update_with_flush(&mut self, rt: &mut crate::runtime::RuntimeCore, flush_bounds: bool) -> Option<TreeUpdate> {
        self.adopt(rt);
        if self.has_pending_reset() { return None; }
        let started = log().then(crate::time::now);
        let (update, revision) = tree::update_with_revision(&mut rt.semantic_host(), flush_bounds)?;
        self.record_published_revision(revision);
        if let Some(t) = started { eprintln!("rune: a11y update ({revision}): {} nodes in {:.0} us", update.nodes.len(), t.elapsed().as_secs_f64() * 1e6); }
        Some(update)
    }

    /// Paced variant of [`Self::update`] for desktop window turns: during active scroll, drag,
    /// streaming, or back-to-back background poll commits, non-urgent updates wait up to
    /// [`throttle::SYNC_INTERVAL`] (80 ms), while urgent changes (activation, held announcements,
    /// user input commits, live-text updates, focus/proxy-focus/caret moves, modal/`a11y_modal`
    /// toggles, live-region updates, `Tx::announce`) and motion/streaming settling flush at once.
    #[cfg(test)]
    #[inline]
    pub(super) fn update_paced(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        now: crate::time::Instant,
    ) -> Option<TreeUpdate> {
        self.update_paced_with_interval(rt, throttle, now, throttle::SYNC_INTERVAL)
    }

    #[cfg_attr(not(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))), allow(dead_code))]
    pub(super) fn update_paced_with_interval(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        now: crate::time::Instant,
        interval: std::time::Duration,
    ) -> Option<TreeUpdate> {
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
            // Preserve an active post-commit streaming cooldown across interleaved commit-free
            // frames (both quiet and urgent) so subsequent streaming commits still pace against
            // `interval` instead of converting `Cooldown` into `Defer` and bypassing backoff.
            if matches!(*throttle, throttle::State::Cooldown { last_sync } if now < last_sync + interval)
                && !dirty.urgent_semantic_dirty
            {
                return None;
            }
            if !(dirty.urgent_semantic_dirty && matches!(*throttle, throttle::State::Cooldown { .. })) {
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
            throttle::Event::Turn { now, motion, streaming, urgent }
        };
        let deadline_flush = throttle::is_defer_deadline(*throttle, event);
        let mut sync = false;
        for throttle::Effect::SyncNow in throttle::step_with_interval(throttle, event, interval) { sync = true; }
        if !sync { return None; }
        self.update_with_flush(rt, deadline_flush)
    }

    /// Runs paced tree building and `dispatch`, recording the full combined
    /// `update_paced_with_interval + dispatch` duration into `last_sync_dur` so
    /// [`throttle::adaptive_interval`] reflects total accessibility work.
    #[cfg_attr(not(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))), allow(dead_code))]
    pub(super) fn sync_paced_with(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        last_sync_dur: &mut std::time::Duration,
        mut now_fn: impl FnMut() -> crate::time::Instant,
        dispatch: impl FnOnce(&crate::runtime::RuntimeCore, TreeUpdate),
    ) -> bool {
        let interval = throttle::adaptive_interval(*last_sync_dur);
        let sync_start = now_fn();
        if let Some(update) = self.update_paced_with_interval(rt, throttle, sync_start, interval) {
            dispatch(rt, update);
            let finished_at = now_fn();
            *last_sync_dur = finished_at.saturating_duration_since(sync_start);
            throttle.record_sync_finished(finished_at);
            true
        } else {
            false
        }
    }
}

/// One surface's platform adapter.
#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
pub(crate) struct Adapter {
    link: AccessibilityLink,
    throttle: throttle::State,
    last_sync_dur: std::time::Duration,
    #[cfg(target_os = "windows")]
    inner: windows::Adapter,
    #[cfg(target_os = "macos")]
    inner: macos::Adapter,
    #[cfg(target_os = "linux")]
    inner: unix::Adapter,
}

#[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
impl Adapter {
    /// An adapter for `window`, waking its host with `wake`.
    #[allow(unused_variables)]
    pub(crate) fn new(window: &winit::window::Window, wake: crate::Waker) -> Option<Self> {
        if env_a11y_disabled() { return None; }
        let link = AccessibilityLink::with_wake(wake);
        #[cfg(target_os = "windows")]
        return windows::Adapter::new(window, Activation(link.shared.clone()), Actions(link.shared.clone()))
            .map(|inner| Adapter { link, throttle: throttle::State::default(), last_sync_dur: std::time::Duration::ZERO, inner });
        #[cfg(target_os = "macos")]
        return macos::Adapter::new(window, Activation(link.shared.clone()), Actions(link.shared.clone()))
            .map(|inner| Adapter { link, throttle: throttle::State::default(), last_sync_dur: std::time::Duration::ZERO, inner });
        #[cfg(target_os = "linux")]
        return Self::surface(link);
    }

    /// An adapter for a surface with no winit window (a Linux layer surface), on platforms where
    /// the tree needs no window handle.
    #[allow(unused_variables, dead_code)]
    pub(crate) fn windowless(wake: crate::Waker) -> Option<Self> {
        Self::windowless_gated(wake, env_a11y_disabled())
    }

    #[allow(unused_variables, dead_code)]
    pub(crate) fn windowless_gated(wake: crate::Waker, env_disabled: bool) -> Option<Self> {
        if env_disabled { return None; }
        #[cfg(target_os = "linux")]
        return Self::surface(AccessibilityLink::with_wake(wake));
        #[cfg(not(target_os = "linux"))]
        None
    }

    #[cfg(target_os = "linux")]
    fn surface(link: AccessibilityLink) -> Option<Self> {
        let shared = &link.shared;
        let inner = unix::Adapter::new(Activation(shared.clone()), Actions(shared.clone()), Deactivation(shared.clone()));
        Some(Adapter { link, throttle: throttle::State::default(), last_sync_dur: std::time::Duration::ZERO, inner })
    }

    fn send(&mut self, update: TreeUpdate) {
        self.inner.update(update);
    }

    /// The window gained or lost key focus. Windows tracks it from the window's own messages.
    #[allow(unused_variables)]
    pub(crate) fn focus(&mut self, focused: bool) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        self.inner.focus(focused);
    }

    /// Where the surface is on screen, outer frame and content, in physical pixels: AT-SPI
    /// places the tree from it.
    #[allow(unused_variables)]
    pub(crate) fn bounds(&mut self, outer: [f64; 4], inner: [f64; 4]) {
        #[cfg(target_os = "linux")]
        self.inner.bounds(outer, inner);
    }

    /// Runs what the adapter heard on `rt`, then sends the tree's changes. Returns whether
    /// actions were queued, which need a frame. `name` names the root when the runtime has no
    /// window title.
    pub(crate) fn service_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        let queued = self.receive_core(rt, name);
        self.sync_immediate(rt);
        queued
    }

    /// Runs what the adapter heard on `rt`: activation, deactivation and actions. True when
    /// an action was queued for the next frame.
    pub(crate) fn receive_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        let queued = self.link.receive(rt, name);
        if !rt.a11y_active() {
            self.throttle.reset();
            self.last_sync_dur = std::time::Duration::ZERO;
            #[cfg(target_os = "windows")]
            self.inner.clear_pending_events();
            #[cfg(target_os = "macos")]
            self.inner.deactivate();
        } else {
            #[cfg(target_os = "macos")]
            self.inner.ensure_active();
        }
        queued
    }

    /// Tells assistive clients the window's content changed, so one that looked before this
    /// adapter existed asks again.
    #[cfg(target_os = "windows")]
    pub(crate) fn notify_structure(&self) {
        self.inner.notify(tree::Changes { structure: true, moved: false }, false, crate::time::now());
    }

    /// Wake deadline for a deferred scroll/drag/poll tree update (or Windows/macOS idle
    /// deactivation lease / debounced root WinEvent), so `Host::wake_deadline` flushes even when
    /// redraws stop arriving.
    pub(crate) fn sync_deadline(&self) -> Option<crate::time::Instant> {
        let throttle = self.throttle.deadline();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            let min_opt = |a: Option<crate::time::Instant>, b: Option<crate::time::Instant>| match (a, b) {
                (Some(x), Some(y)) => Some(x.min(y)),
                (x, y) => x.or(y),
            };
            let due = min_opt(throttle, self.inner.idle_deadline());
            #[cfg(target_os = "windows")]
            return min_opt(due, self.inner.pending_win_event_deadline());
            #[cfg(target_os = "macos")]
            return due;
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        throttle
    }

    /// True while geometry-only updates are deferred in [`throttle::State::Defer`] waiting for
    /// active motion to settle.
    pub(crate) fn is_deferred(&self) -> bool {
        self.throttle.is_deferred()
    }

    /// Sends the tree's changes since the last update, deferring geometry-only updates while
    /// non-streaming motion runs and pacing streaming / background poll commits adaptively.
    pub(crate) fn sync_core(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let now = crate::time::now();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if self.inner.try_deactivate_idle(now) {
            #[cfg(target_os = "windows")]
            self.inner.clear_pending_events();
            self.throttle.reset();
            self.last_sync_dur = std::time::Duration::ZERO;
            return;
        }
        let synced = self.link.sync_paced_with(
            rt,
            &mut self.throttle,
            &mut self.last_sync_dur,
            crate::time::now,
            |rt, update| {
                self.inner.update(update);
                #[cfg(target_os = "windows")]
                self.inner.notify(rt.a11y_changes(), rt.a11y_motion_active(), crate::time::now());
                #[cfg(not(target_os = "windows"))]
                let _ = rt;
            },
        );
        if !synced {
            #[cfg(target_os = "windows")]
            if rt.a11y_motion_active() {
                self.inner.defer_pending_events_for_motion();
            } else {
                self.inner.flush_pending_events(now);
            }
        }
    }

    fn sync_immediate(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let now = crate::time::now();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if self.inner.try_deactivate_idle(now) {
            #[cfg(target_os = "windows")]
            self.inner.clear_pending_events();
            self.throttle.reset();
            self.last_sync_dur = std::time::Duration::ZERO;
            return;
        }
        self.throttle.reset();
        let sync_start = crate::time::now();
        if let Some(update) = self.link.update(rt) {
            self.dispatch(rt, update);
            self.last_sync_dur = crate::time::now().saturating_duration_since(sync_start);
        } else {
            #[cfg(target_os = "windows")]
            if rt.a11y_motion_active() {
                self.inner.defer_pending_events_for_motion();
            } else {
                self.inner.flush_pending_events(now);
            }
        }
    }

    #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
    fn dispatch(&mut self, rt: &crate::runtime::RuntimeCore, update: TreeUpdate) {
        self.send(update);
        #[cfg(target_os = "windows")]
        self.inner.notify(rt.a11y_changes(), rt.a11y_motion_active(), crate::time::now());
    }
}

/// Uninhabited desktop accessibility adapter when OS accessibility is compiled out
/// (`accessibility` feature disabled, or targets without a desktop AccessKit adapter).
///
/// Lets LLVM prove `Option<Adapter>` is always `None` so host accessibility dispatch and
/// `a11y::tree` fold away completely from lean builds while [`Runtime::accessibility_tree`]
/// stays available when called directly.
#[cfg(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux"))))]
#[allow(dead_code)]
pub(crate) enum Adapter {}

#[cfg(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux"))))]
#[allow(dead_code)]
impl Adapter {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[inline(always)] pub(crate) fn new(_window: &winit::window::Window, _wake: crate::Waker) -> Option<Self> { None }
    #[inline(always)] pub(crate) fn windowless(_wake: crate::Waker) -> Option<Self> { None }
    #[inline(always)] pub(crate) fn windowless_gated(_wake: crate::Waker, _env_disabled: bool) -> Option<Self> { None }
    #[inline(always)] pub(crate) fn focus(&mut self, _focused: bool) { match *self {} }
    #[inline(always)] pub(crate) fn bounds(&mut self, _outer: [f64; 4], _inner: [f64; 4]) { match *self {} }
    #[inline(always)] pub(crate) fn service_core(&mut self, _rt: &mut crate::runtime::RuntimeCore, _name: &str) -> bool { match *self {} }
    #[inline(always)] pub(crate) fn receive_core(&mut self, _rt: &mut crate::runtime::RuntimeCore, _name: &str) -> bool { match *self {} }
    #[cfg(target_os = "windows")]
    #[inline(always)] pub(crate) fn notify_structure(&self) { match *self {} }
    #[inline(always)] pub(crate) fn sync_deadline(&self) -> Option<crate::time::Instant> { match *self {} }
    #[inline(always)] pub(crate) fn is_deferred(&self) -> bool { match *self {} }
    #[inline(always)] pub(crate) fn sync_core(&mut self, _rt: &mut crate::runtime::RuntimeCore) { match *self {} }
}

//! Accessibility on the OS side: each window and overlay gets an AccessKit platform adapter
//! (UI Automation on Windows, NSAccessibility on macOS, AT-SPI on Linux, TalkBack on Android,
//! UIAccessibility on iOS). The adapter's handlers run wherever the OS calls them; they only
//! queue what they heard and wake the host, whose thread then activates the runtime's tree
//! (`a11y/tree.rs`), runs the actions and sends tree updates. Until a client asks, the runtime
//! builds nothing.
#![cfg_attr(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android", target_os = "ios"))), allow(dead_code))]

use std::sync::{Arc, Mutex};

#[cfg(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android"))))]
use accesskit::{ActionHandler, ActivationHandler};
use accesskit::{ActionRequest, DeactivationHandler, TreeUpdate};

use crate::runtime::Runtime;

pub(crate) use semantic::{SemanticActionFence, SemanticActionRejection, SemanticRevision};

pub(crate) mod actions;
#[cfg(test)]
mod actions_tests;
pub(crate) mod android;
#[cfg(test)]
mod announce_tests;
#[cfg(test)]
mod aria_tests;
#[cfg(test)]
mod auto_complete_tests;
#[cfg(test)]
mod checked_tests;
#[cfg(test)]
mod current_tests;
#[cfg(test)]
mod custom_actions_tests;
pub(crate) mod dump;
#[cfg(test)]
mod dump_tests;
#[cfg(test)]
mod help_name_tests;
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
    macos::install_app_accessibility();
}
/// Whether macOS reports an active assistive client (VoiceOver, Switch Control, or app-level AX).
#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(crate) fn macos_assistive_client_active() -> bool { macos::assistive_client_active() }
#[cfg(all(not(feature = "accessibility"), target_os = "macos"))]
pub(crate) fn macos_assistive_client_active() -> bool { false }
#[cfg(all(feature = "accessibility", target_os = "linux"))]
mod unix;
#[cfg(all(feature = "accessibility", target_os = "windows"))]
mod windows;

pub use roles::intern_role;

/// Maximum pending announcements retained per politeness lane behind the active slot.
/// Bounding each lane independently keeps memory `O(1)` under bursty handlers while ensuring
/// polite traffic can never evict assertive alerts.
const MAX_QUEUED_PER_LANE: usize = 8;

/// `Tx::announce`'s window-scoped live-region state, which draws nothing.
///
/// Within an undelivered frame/delivery cycle, `LiveRegion::Assertive` preempts an undelivered
/// `LiveRegion::Polite` slot (pushing the displaced message back to the front of its polite lane),
/// and additional announcements queue in bounded per-politeness FIFO lanes (`Assertive` strictly
/// ahead of `Polite`). Native `a11y_update` drains one announcement per update so asynchronous
/// assistive clients (UIA, AT-SPI, TalkBack) can read the active node before it advances. `said`
/// flips parity on each delivered transition so repeating the same words still changes the name.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Announcement {
    text: String,
    how: crate::LiveRegion,
    said: u32,
    at: Option<crate::time::Instant>,
    delivered: bool,
    frame_sealed: bool,
    pending_assertive: std::collections::VecDeque<String>,
    pending_polite: std::collections::VecDeque<String>,
}

impl Default for Announcement {
    fn default() -> Self {
        Self {
            text: String::new(),
            how: crate::LiveRegion::Off,
            said: 0,
            at: None,
            delivered: true,
            frame_sealed: false,
            pending_assertive: std::collections::VecDeque::new(),
            pending_polite: std::collections::VecDeque::new(),
        }
    }
}

impl Announcement {
    pub(crate) fn say(&mut self, text: String, how: crate::LiveRegion, consumer_active: bool) {
        if how == crate::LiveRegion::Off || text.trim().is_empty() {
            return;
        }
        let now = crate::time::now();
        // When no accessibility consumer is active and a full frame has completed since the prior
        // batch, start a fresh batch so headless `accessibility_tree()` snapshots reflect later
        // frames instead of pinning an un-drained earlier announcement.
        if !consumer_active && self.frame_sealed {
            self.pending_assertive.clear();
            self.pending_polite.clear();
            self.install(text, how, now);
            return;
        }
        self.frame_sealed = false;
        if self.delivered {
            if self.has_queued() {
                self.enqueue(text, how);
                self.at = Some(now);
            } else {
                self.install(text, how, now);
            }
            return;
        }
        if how == crate::LiveRegion::Assertive && self.how == crate::LiveRegion::Polite {
            let displaced = std::mem::replace(&mut self.text, text);
            if self.pending_polite.len() < MAX_QUEUED_PER_LANE {
                self.pending_polite.push_front(displaced);
            }
            self.how = crate::LiveRegion::Assertive;
            self.at = Some(now);
            return;
        }
        self.enqueue(text, how);
        self.at = Some(now);
    }

    fn install(&mut self, text: String, how: crate::LiveRegion, now: crate::time::Instant) {
        self.text = text;
        self.how = how;
        self.said = self.said.wrapping_add(1);
        self.at = Some(now);
        self.delivered = false;
        self.frame_sealed = false;
    }

    fn enqueue(&mut self, text: String, how: crate::LiveRegion) {
        let lane = match how {
            crate::LiveRegion::Assertive => &mut self.pending_assertive,
            crate::LiveRegion::Polite => &mut self.pending_polite,
            crate::LiveRegion::Off => return,
        };
        while lane.len() >= MAX_QUEUED_PER_LANE {
            lane.pop_front();
        }
        lane.push_back(text);
    }

    pub(crate) fn said(&self) -> u32 { self.said }

    pub(crate) fn has_queued(&self) -> bool {
        !self.pending_assertive.is_empty() || !self.pending_polite.is_empty()
    }

    pub(crate) fn mark_delivered(&mut self) {
        self.delivered = true;
    }

    pub(crate) fn seal_frame(&mut self) {
        self.frame_sealed = true;
    }

    /// Promotes the next queued announcement (`Assertive` before `Polite`, FIFO within each lane)
    /// once the active slot has been delivered. Returns `true` when promoted.
    pub(crate) fn advance_if_delivered(&mut self) -> bool {
        if !self.delivered {
            return false;
        }
        let next = self
            .pending_assertive
            .pop_front()
            .map(|text| (text, crate::LiveRegion::Assertive))
            .or_else(|| {
                self.pending_polite
                    .pop_front()
                    .map(|text| (text, crate::LiveRegion::Polite))
            });
        let Some((text, how)) = next else {
            return false;
        };
        self.install(text, how, crate::time::now());
        true
    }

    /// Drains unseen active and queued announcements in priority order (`Assertive` before
    /// `Polite`) for hosts with independent per-politeness live regions (web DOM mirror).
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn drain_pending_for_cursor(
        &mut self,
        cursor: &mut u32,
    ) -> Vec<(String, crate::LiveRegion)> {
        if self.said == *cursor && !self.has_queued() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.said != *cursor {
            if let Some(item) = self.words() {
                out.push(item);
            }
            self.delivered = true;
        }
        while self.advance_if_delivered() {
            if let Some(item) = self.words() {
                out.push(item);
            }
            self.delivered = true;
        }
        *cursor = self.said;
        out
    }

    /// Said in the last moments: a reader that attached as it was said should still hear it.
    pub(crate) fn recent(&self) -> bool {
        self.at.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1500))
    }

    /// The live region's name and politeness, if anything was said. Every other call ends in
    /// a zero-width space, which readers don't speak, so a repeat still changes the name.
    pub(crate) fn words(&self) -> Option<(String, crate::LiveRegion)> {
        if self.text.trim().is_empty() { return None; }
        let mark = if self.said.is_multiple_of(2) { "\u{200B}" } else { "" };
        Some(([self.text.as_str(), mark].concat(), self.how))
    }
}

/// An action queued by an adapter handler: a standard AccessKit [`ActionRequest`] or a per-axis
/// scroll-offset update (`None` leaves that axis untouched at its live runtime offset).
enum InboxAction {
    Request(ActionRequest),
    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "windows"), test)), allow(dead_code))]
    SetScrollOffset { target_tree: accesskit::TreeId, target_node: accesskit::NodeId, x: Option<f64>, y: Option<f64> },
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
    fn push_partial_scroll_offset(&mut self, target_tree: accesskit::TreeId, target_node: accesskit::NodeId, x: Option<f64>, y: Option<f64>) {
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
    pub(crate) fn queue_partial_scroll_offset(&self, target_tree: accesskit::TreeId, target_node: accesskit::NodeId, x: Option<f64>, y: Option<f64>) {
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
                    InboxAction::SetScrollOffset { target_node, .. } => (accesskit::Action::SetScrollOffset, *target_node),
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
        self.adopt(rt);
        if self.has_pending_reset() {
            return None;
        }
        let started = log().then(crate::time::now);
        let (update, revision) = tree::update_with_revision(&mut rt.semantic_host())?;
        self.record_published_revision(revision);
        if let Some(t) = started { eprintln!("rune: a11y update ({revision}): {} nodes in {:.0} us", update.nodes.len(), t.elapsed().as_secs_f64() * 1e6); }
        Some(update)
    }

    /// Paced variant of [`Self::update`] for desktop window turns: during active scroll, drag,
    /// streaming, or back-to-back background poll commits, non-urgent updates wait up to
    /// [`throttle::SYNC_INTERVAL`] (80 ms), while urgent changes (activation, held announcements,
    /// user input commits, live-text updates, focus/proxy-focus/caret moves, modal/`a11y_modal`
    /// toggles, live-region updates, `Tx::announce`) and motion/streaming settling flush at once.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) fn update_paced(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        now: crate::time::Instant,
    ) -> Option<TreeUpdate> {
        self.adopt(rt);
        if !rt.a11y_active() || self.has_pending_reset() {
            throttle.reset();
            return None;
        }
        let motion = rt.a11y_motion_active();
        let streaming = rt.a11y_streaming_active();
        let view = rt.semantic_view();
        let settling_motion = !motion
            && !streaming
            && matches!(
                *throttle,
                throttle::State::Cooldown { .. } | throttle::State::Holding { .. }
            );
        let event = if !motion
            && !streaming
            && !settling_motion
            && tree::is_background_poll_commit(view)
        {
            let urgent = tree::poll_commit_urgent(view);
            throttle::Event::PollCommit { now, urgent }
        } else {
            let urgent = *throttle != throttle::State::Rest && rt.a11y_urgent();
            throttle::Event::Turn { now, motion, streaming, urgent }
        };
        let mut sync = false;
        for throttle::Effect::SyncNow in throttle::step(throttle, event) {
            sync = true;
        }
        if !sync {
            return None;
        }
        self.update(rt)
    }
}

/// One surface's platform adapter.
pub(crate) struct Adapter {
    link: AccessibilityLink,
    throttle: throttle::State,
    #[cfg(all(feature = "accessibility", target_os = "windows"))]
    inner: windows::Adapter,
    #[cfg(all(feature = "accessibility", target_os = "macos"))]
    inner: macos::Adapter,
    #[cfg(all(feature = "accessibility", target_os = "linux"))]
    inner: unix::Adapter,
}

impl Adapter {
    /// An adapter for `window`, waking its host with `wake`. `None` where Rune has no adapter
    /// (the `accessibility` feature off, the web, iOS).
    #[allow(unused_variables)]
    pub(crate) fn new(window: &winit::window::Window, wake: crate::Waker) -> Option<Self> {
        let link = AccessibilityLink::with_wake(wake);
        #[cfg(all(feature = "accessibility", target_os = "windows"))]
        return windows::Adapter::new(window, Activation(link.shared.clone()), Actions(link.shared.clone()))
            .map(|inner| Adapter { link, throttle: throttle::State::default(), inner });
        #[cfg(all(feature = "accessibility", target_os = "macos"))]
        return macos::Adapter::new(window, Activation(link.shared.clone()), Actions(link.shared.clone()))
            .map(|inner| Adapter { link, throttle: throttle::State::default(), inner });
        #[cfg(all(feature = "accessibility", target_os = "linux"))]
        return Self::surface(link);
        #[allow(unreachable_code)]
        None
    }

    /// An adapter for a surface with no winit window (a Linux layer surface), on platforms where
    /// the tree needs no window handle.
    #[allow(unused_variables, dead_code)]
    pub(crate) fn windowless(wake: crate::Waker) -> Option<Self> {
        #[cfg(all(feature = "accessibility", target_os = "linux"))]
        return Self::surface(AccessibilityLink::with_wake(wake));
        #[allow(unreachable_code)]
        None
    }

    #[cfg(all(feature = "accessibility", target_os = "linux"))]
    fn surface(link: AccessibilityLink) -> Option<Self> {
        let shared = &link.shared;
        let inner = unix::Adapter::new(Activation(shared.clone()), Actions(shared.clone()), Deactivation(shared.clone()));
        Some(Adapter { link, throttle: throttle::State::default(), inner })
    }

    #[allow(unused_variables)]
    fn send(&mut self, update: TreeUpdate) {
        #[cfg(feature = "accessibility")]
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        self.inner.update(update);
    }

    /// The window gained or lost key focus. Windows tracks it from the window's own messages.
    #[allow(unused_variables)]
    pub(crate) fn focus(&mut self, focused: bool) {
        #[cfg(all(feature = "accessibility", any(target_os = "macos", target_os = "linux")))]
        self.inner.focus(focused);
    }

    /// Where the surface is on screen, outer frame and content, in physical pixels: AT-SPI
    /// places the tree from it.
    #[allow(unused_variables)]
    pub(crate) fn bounds(&mut self, outer: [f64; 4], inner: [f64; 4]) {
        #[cfg(all(feature = "accessibility", target_os = "linux"))]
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
    /// an action was queued for the next frame. Windows hosts call it from the wake, not from
    /// `about_to_wait`, where a redraw request would wait for the loop's next wake.
    pub(crate) fn receive_core(&mut self, rt: &mut crate::runtime::RuntimeCore, name: &str) -> bool {
        let queued = self.link.receive(rt, name);
        if !rt.a11y_active() {
            self.throttle.reset();
            #[cfg(all(feature = "accessibility", target_os = "macos"))]
            self.inner.deactivate();
        } else {
            #[cfg(all(feature = "accessibility", target_os = "macos"))]
            self.inner.ensure_active();
        }
        queued
    }

    /// Tells assistive clients the window's content changed, so one that looked before this
    /// adapter existed asks again.
    #[cfg(target_os = "windows")]
    pub(crate) fn notify_structure(&self) {
        #[cfg(all(feature = "accessibility", target_os = "windows"))]
        self.inner.notify(tree::Changes { structure: true, moved: false });
    }

    /// Wake deadline for a deferred scroll/drag/poll tree update (or Windows/macOS idle
    /// deactivation lease), so `Host::wake_deadline` flushes even when redraws stop arriving.
    pub(crate) fn sync_deadline(&self) -> Option<crate::time::Instant> {
        let throttle = self.throttle.deadline();
        #[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos")))]
        {
            match (throttle, self.inner.idle_deadline()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        }
        #[cfg(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos"))))]
        throttle
    }

    /// Sends the tree's changes since the last update, pacing non-urgent updates during active
    /// scroll, drag, streaming, or back-to-back poll commits to [`throttle::SYNC_INTERVAL`].
    pub(crate) fn sync_core(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        let now = crate::time::now();
        #[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos")))]
        if self.inner.try_deactivate_idle(now) {
            self.throttle.reset();
            return;
        }
        if let Some(update) = self.link.update_paced(rt, &mut self.throttle, now) {
            self.dispatch(rt, update);
        }
    }

    fn sync_immediate(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        #[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos")))]
        if self.inner.try_deactivate_idle(crate::time::now()) {
            self.throttle.reset();
            return;
        }
        self.throttle.reset();
        if let Some(update) = self.link.update(rt) {
            self.dispatch(rt, update);
        }
    }

    #[cfg_attr(not(all(feature = "accessibility", target_os = "windows")), allow(unused_variables))]
    fn dispatch(&mut self, rt: &crate::runtime::RuntimeCore, update: TreeUpdate) {
        self.send(update);
        #[cfg(all(feature = "accessibility", target_os = "windows"))]
        self.inner.notify(rt.a11y_changes());
    }
}

/// `RUNE_A11Y_LOG=1`: log activations, actions and updates to stderr.
pub(super) fn log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_A11Y_LOG").is_some_and(|v| v != "0"))
}


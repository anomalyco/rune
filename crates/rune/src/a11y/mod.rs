//! Accessibility on the OS side: each window and overlay gets an AccessKit platform adapter
//! (UI Automation on Windows, NSAccessibility on macOS, AT-SPI on Linux, TalkBack on Android,
//! UIAccessibility on iOS). The adapter's handlers run wherever the OS calls them; they only
//! queue what they heard and wake the host, whose thread then activates the runtime's tree
//! (`a11y/tree.rs`), runs the actions and sends tree updates. Until a client asks, the runtime
//! builds nothing.
#![cfg_attr(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android", target_os = "ios"))), allow(dead_code))]

use std::sync::{Arc, Mutex};

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, TreeUpdate};

use crate::runtime::Runtime;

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
mod key_index;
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
mod virtual_set_pos_tests;

#[cfg(all(feature = "accessibility", target_os = "macos"))]
mod macos;
#[cfg(all(feature = "accessibility", target_os = "linux"))]
mod unix;
#[cfg(all(feature = "accessibility", target_os = "windows"))]
mod windows;

pub use roles::{intern_role, known_roles};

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
        Some((format!("{}{mark}", self.text), self.how))
    }
}

/// What the adapter's handlers heard since the host last looked.
#[derive(Default)]
pub(crate) struct Inbox {
    asked: Asked,
    actions: Vec<ActionRequest>,
    /// The system's accessibility settings or colours changed (reduced motion, a contrast
    /// theme): the runtime reads them again.
    settings: bool,
}

impl Inbox {
    fn activate(&mut self) {
        self.asked = match self.asked {
            Asked::Deactivate | Asked::Reactivate => Asked::Reactivate,
            Asked::Nothing | Asked::Activate => Asked::Activate,
        };
    }

    #[cfg_attr(not(all(feature = "accessibility", any(target_os = "linux", target_os = "ios"))), allow(dead_code))]
    fn deactivate(&mut self) {
        self.asked = Asked::Deactivate;
        self.actions.clear();
    }
}

/// What a client asked of the runtime's tree in this turn.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(not(all(feature = "accessibility", any(target_os = "linux", target_os = "ios"))), allow(dead_code))]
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
        if let Ok(mut inbox) = self.inbox.lock() { f(&mut inbox); }
        (self.wake)();
    }
}

pub(super) struct Activation(pub(super) Arc<Shared>);
impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        // The host's thread builds the tree on the wake; the adapter answers with a
        // placeholder until then.
        self.0.push(Inbox::activate);
        None
    }
}

pub(super) struct Actions(pub(super) Arc<Shared>);
impl ActionHandler for Actions {
    fn do_action(&mut self, request: ActionRequest) {
        self.0.push(|i| i.actions.push(request));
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

    /// Queues one AccessKit action request and wakes the host to run it on the next frame.
    #[cfg_attr(not(any(all(feature = "accessibility", target_os = "ios"), test)), allow(dead_code))]
    pub(crate) fn queue_action(&self, request: ActionRequest) {
        self.shared.push(|i| i.actions.push(request));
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
        if !std::mem::replace(&mut self.adopted, true) { rt.a11y_deactivate(); }
    }

    fn take(&self) -> Inbox {
        self.shared.inbox.lock().map(|mut i| std::mem::take(&mut *i)).unwrap_or_default()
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
        let mut queued = false;
        if inbox.settings {
            let was_dirty = rt.commit.dirty;
            rt.set_system_reduced_motion(crate::platform::preferences::reduced_motion());
            rt.set_system_caret_blink(crate::platform::caret_blink::current());
            let contrast = crate::platform::preferences::contrast();
            rt.set_system_contrast(contrast);
            rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(contrast.is_some()));
            rt.set_system_text_scale(crate::platform::text_scale::current());
            rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
            queued |= !was_dirty && rt.commit.dirty;
        }
        match inbox.asked {
            Asked::Activate | Asked::Reactivate => {
                if inbox.asked == Asked::Reactivate { rt.clear_a11y_proxy_actions(); }
                rt.a11y_activate(name);
                queued |= rt.a11y_activation_build_pending();
            }
            Asked::Deactivate => rt.a11y_deactivate(),
            Asked::Nothing => {}
        }
        if log() && inbox.asked != Asked::Nothing {
            let said = if inbox.asked == Asked::Deactivate { "deactivated" } else { "activated" };
            eprintln!("rune: a11y {name:?}: {said}");
        }
        // Hidden surfaces can keep an outdated view until shown. Wake only on the change.
        queued |= view_was_current && rt.a11y_view_changed();
        for request in &inbox.actions {
            let ran = rt.host.a11y().is_some() && rt.a11y_action(request);
            if log() { eprintln!("rune: a11y {name:?}: {:?} on {:?} {}", request.action, request.target_node, if ran { "queued" } else { "refused" }); }
            queued |= ran;
        }
        queued
    }

    pub(super) fn update(&mut self, rt: &mut crate::runtime::RuntimeCore) -> Option<TreeUpdate> {
        self.adopt(rt);
        let started = log().then(crate::time::now);
        let update = rt.a11y_update()?;
        if let Some(t) = started { eprintln!("rune: a11y update: {} nodes in {:.0} us", update.nodes.len(), t.elapsed().as_secs_f64() * 1e6); }
        Some(update)
    }

    /// Paced variant of [`Self::update`] for desktop window turns: during active scroll or drag,
    /// non-urgent updates wait up to [`throttle::SYNC_INTERVAL`] (80 ms), while urgent changes
    /// (activation, held announcements, commits, live-text updates, focus/caret moves,
    /// `Tx::announce`) and settling flush immediately.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) fn update_paced(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        throttle: &mut throttle::State,
        now: crate::time::Instant,
    ) -> Option<TreeUpdate> {
        self.adopt(rt);
        if !rt.a11y_active() {
            throttle.reset();
            return None;
        }
        let motion = rt.a11y_motion_active();
        let urgent = motion && *throttle != throttle::State::Rest && rt.a11y_urgent();
        let mut sync = false;
        for throttle::Effect::SyncNow in throttle::step(throttle, throttle::Event::Turn { now, motion, urgent }) {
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

    /// Wake deadline for a deferred scroll/drag tree update, so `Host::wake_deadline` flushes
    /// even when redraws stop arriving while motion stays active.
    pub(crate) fn sync_deadline(&self) -> Option<crate::time::Instant> {
        self.throttle.deadline()
    }

    /// Sends the tree's changes since the last update, pacing non-urgent updates during active
    /// scroll or drag to [`throttle::SYNC_INTERVAL`].
    pub(crate) fn sync_core(&mut self, rt: &mut crate::runtime::RuntimeCore) {
        if let Some(update) = self.link.update_paced(rt, &mut self.throttle, crate::time::now()) {
            self.dispatch(rt, update);
        }
    }

    fn sync_immediate(&mut self, rt: &mut crate::runtime::RuntimeCore) {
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
fn log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_A11Y_LOG").is_some_and(|v| v != "0"))
}


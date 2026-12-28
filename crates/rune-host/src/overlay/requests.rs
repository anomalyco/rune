//! What other threads ask of an overlay, applied on its next event-loop turn, and the
//! requests that change a live window's native options.

use std::time::Duration;

use crate::el::Tx;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::time::Instant;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::OverlayCore;

#[doc(hidden)] pub type Update<T> = Box<dyn FnOnce(&mut T, &mut Tx) -> bool + Send>;

/// One-shot callback queued through `OverlayHandle::after_hidden`.
#[doc(hidden)] pub type AfterHidden<T> = Box<dyn FnOnce(&mut T, &mut Tx) + Send>;

/// One-shot callback queued through `OverlayHandle::after_presented`.
#[doc(hidden)] pub type AfterPresented<T> = Box<dyn FnOnce(&mut T, crate::PresentedOutcome, &mut Tx) + Send>;

/// One-shot callback queued through `OverlayHandle::after_committed`.
#[doc(hidden)] pub type AfterCommitted<T> = Box<dyn FnOnce(&mut T, super::CommittedOutcome, &mut Tx) + Send>;

/// Takes the answer to `OverlayHandle::activation_token`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub type TokenReply = Box<dyn FnOnce(Option<String>) + Send>;

/// Pending handle callbacks (`OverlayHandle::update`, `after_hidden`, `activation_token`), plus
/// whether the overlay is still open to receive them. Once `Closed` (when the overlay closes,
/// terminates, or drops, or on a disconnected web handle), late callers receive `f` back to drop
/// or answer outside the mutex.
#[doc(hidden)] pub enum Queue<F> {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Open(Vec<F>),
    Closed,
}

impl<F> Default for Queue<F> {
    fn default() -> Self { Self::Open(Vec::new()) }
}

impl<F> Queue<F> {
    /// Queues `f` while open, or returns it back when closed so the caller handles or drops it
    /// outside the mutex.
    #[doc(hidden)] pub fn push(&mut self, f: F) -> Option<F> {
        match self {
            Self::Open(pending) => {
                pending.push(f);
                None
            }
            Self::Closed => Some(f),
        }
    }

    /// Takes every queued item while keeping the queue in its current state.
    #[doc(hidden)] pub fn take(&mut self) -> Vec<F> {
        match self {
            Self::Open(pending) => std::mem::take(pending),
            Self::Closed => Vec::new(),
        }
    }

    /// Transitions to `Closed` and returns every previously queued item.
    #[doc(hidden)] pub fn close(&mut self) -> Vec<F> {
        match std::mem::replace(self, Self::Closed) {
            Self::Open(pending) => pending,
            Self::Closed => Vec::new(),
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        match self {
            Self::Open(pending) => pending.is_empty(),
            Self::Closed => true,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn len(&self) -> usize {
        match self {
            Self::Open(pending) => pending.len(),
            Self::Closed => 0,
        }
    }
}

#[doc(hidden)] pub type UpdateQueue<T> = Queue<Update<T>>;
#[doc(hidden)] pub type AfterHiddenQueue<T> = Queue<AfterHidden<T>>;
#[doc(hidden)] pub type AfterPresentedQueue<T> = Queue<AfterPresented<T>>;
#[doc(hidden)] pub type AfterCommittedQueue<T> = Queue<AfterCommitted<T>>;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub type TokenQueue = Queue<TokenReply>;

/// `OverlayHandle::request_keys` or `release_keys`; the latest of the two in a turn wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum KeyRequest {
    Take,
    Release,
}

/// Source polled without blocking for one committed `OverlayHandle::activation_token` request.
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub enum TokenSource {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    Wayland(crate::platform::layer_shell::PendingActivationToken),
    #[cfg(any(test, feature = "test-hooks"))]
    Mock(Box<dyn FnMut() -> crate::platform::layer_shell_machine::activation::TokenPoll>),
}

#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
impl TokenSource {
    fn dispatch(&mut self) -> crate::platform::layer_shell_machine::activation::TokenPoll {
        match self {
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            Self::Wayland(token) => token.dispatch(),
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(poll) => poll(),
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn is_live(&self) -> bool {
        match self {
            Self::Wayland(token) => token.is_live(),
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(_) => true,
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn has_pending_events(&self) -> bool {
        match self {
            Self::Wayland(token) => token.has_pending_events(),
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(_) => false,
        }
    }
}

#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub struct InFlightToken {
    source: TokenSource,
    state: crate::platform::layer_shell_machine::activation::State,
    reply: Option<TokenReply>,
}

/// Owned subsystem state for in-flight non-blocking `OverlayHandle::activation_token` requests
/// inside [`OverlayCore`]. Independent of `LayerSurface` so hiding the overlay or releasing
/// exclusive keyboard focus in the same turn never blocks or cancels committed token replies.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct ActivationTokens {
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    in_flight: Vec<InFlightToken>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl ActivationTokens {
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    fn push(&mut self, source: TokenSource, reply: TokenReply, now: Instant) {
        use crate::platform::layer_shell_machine::activation::{State, TIMEOUT};
        self.in_flight.push(InFlightToken {
            source,
            state: State::Pending { deadline: now + TIMEOUT },
            reply: Some(reply),
        });
    }

    #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
        #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        return self.in_flight.iter().filter_map(|token| token.state.deadline()).min();
        #[cfg(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        None
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn has_live_wayland(&self) -> bool {
        self.in_flight.iter().any(|token| token.state.is_pending() && token.source.is_live())
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn has_pending_wayland_events(&self) -> bool {
        self.in_flight.iter().any(|token| token.state.is_pending() && token.source.has_pending_events())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn in_flight_len(&self) -> usize {
        self.in_flight.len()
    }

    fn poll(&mut self, now: Instant) -> Vec<(TokenReply, Option<String>)> {
        #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            use crate::platform::layer_shell_machine::activation::{Effect, Event, TokenPoll, step};
            if self.in_flight.is_empty() {
                return Vec::new();
            }
            let mut completed = Vec::new();
            let mut remaining = Vec::with_capacity(self.in_flight.len());
            for mut entry in std::mem::take(&mut self.in_flight) {
                let event = match entry.source.dispatch() {
                    TokenPoll::Done(Some(token)) => Event::Done(token),
                    TokenPoll::Done(None) => Event::Failed,
                    TokenPoll::Pending => Event::Tick { now },
                };
                for effect in step(&mut entry.state, event) {
                    let Effect::Complete(answer) = effect;
                    if let Some(reply) = entry.reply.take() {
                        completed.push((reply, answer));
                    }
                }
                if entry.state.is_pending() {
                    remaining.push(entry);
                }
            }
            self.in_flight = remaining;
            completed
        }
        #[cfg(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        {
            let _ = now;
            Vec::new()
        }
    }

    fn cancel_all(&mut self) -> Vec<TokenReply> {
        #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            use crate::platform::layer_shell_machine::activation::{Effect, Event, step};
            let mut cancelled = Vec::with_capacity(self.in_flight.len());
            for mut entry in std::mem::take(&mut self.in_flight) {
                for Effect::Complete(_) in step(&mut entry.state, Event::Cancel) {
                    if let Some(reply) = entry.reply.take() {
                        cancelled.push(reply);
                    }
                }
            }
            cancelled
        }
        #[cfg(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        Vec::new()
    }
}

/// A show or a hide, fading the window's alpha over its duration (zero: at once; see
/// `OverlayHandle::fade_in` and `fade_out` for where windows fade).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Visibility {
    Show(Duration),
    Hide(Duration),
}

#[derive(Default)]
#[doc(hidden)] pub struct Requests {
    pub input: Option<crate::OverlayInput>,
    pub follow_pointer: Option<bool>,
    pub placement: Option<Option<crate::OverlayPlacement>>,
    pub pointer_edge: Option<crate::PointerEdgePolicy>,
    pub pointer_insets: Option<[f32; 4]>,
    pub display: Option<crate::DisplayTarget>,
    /// `request_keys` or `release_keys`: the latest wins.
    pub keys: Option<KeyRequest>,
    /// Move to the display under the pointer now (`OverlayHandle::refollow_pointer`).
    pub refollow: bool,
    /// The latest show or hide wins.
    pub visibility: Option<Visibility>,
    pub edge: Option<super::ScreenEdge>,
    pub margin: Option<f32>,
    pub align: Option<(crate::Align, f32)>,
    pub size: Option<(f32, f32)>,
    /// The content's new size, for an overlay that fits its content and is on screen.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub fit_size: Option<(f32, f32)>,
    pub macos_level: Option<isize>,
    pub window_backdrop: Option<crate::WindowBackdrop>,
    pub exclude_from_capture: Option<bool>,
    pub xwayland_input: Option<bool>,
    pub inhibit_idle: Option<bool>,
    pub inhibit_shortcuts: Option<bool>,
    pub suspend_during_file_dialog: Option<bool>,
    pub outside: Option<Option<crate::OutsideArea>>,
    pub wayland_layer: Option<crate::WaylandLayer>,
    pub exclusive_zone: Option<crate::ExclusiveZone>,
    pub span_edge: Option<bool>,
    pub span_insets: Option<Option<(f32, f32)>>,
    /// `OverlayHandle::activation_token` replies, started before this turn's show, hide, or
    /// `release_keys`, while the surface may still have the keys.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub tokens: TokenQueue,
    /// The `setup` waker fired.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub woken: bool,
    /// A poll-only wake fired (for example, a child popup event on a layer-shell overlay); runs
    /// `poll` without invalidating or redrawing the overlay unless `poll` changes visible state.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub poll: bool,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
impl Requests {
    #[doc(hidden)] pub fn has_pending(&self) -> bool {
        self.input.is_some() || self.follow_pointer.is_some() || self.placement.is_some()
            || self.pointer_edge.is_some() || self.pointer_insets.is_some() || self.display.is_some() || self.keys.is_some()
            || self.refollow
            || self.visibility.is_some() || self.edge.is_some() || self.margin.is_some()
            || self.align.is_some() || self.size.is_some() || self.fit_size.is_some()
            || self.macos_level.is_some() || self.window_backdrop.is_some()
            || self.exclude_from_capture.is_some() || self.xwayland_input.is_some()
            || self.inhibit_idle.is_some() || self.inhibit_shortcuts.is_some()
            || self.suspend_during_file_dialog.is_some()
            || self.outside.is_some() || self.wayland_layer.is_some()
            || self.exclusive_zone.is_some() || self.span_edge.is_some()
            || self.span_insets.is_some() || !self.tokens.is_empty() || self.woken || self.poll
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl Requests {
    /// Whether the latest request shows (`Some(true)`) or hides the overlay.
    pub fn visible(&self) -> Option<bool> { self.visibility.map(|v| matches!(v, Visibility::Show(_))) }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl OverlayCore {
    /// Starts every activation-token request in `pending` on the live surface while shown
    /// (non-blocking on Wayland layer-shell) or answers it immediately with `None` otherwise.
    #[doc(hidden)] pub fn start_tokens(&mut self, pending: Vec<TokenReply>, now: Instant) {
        if pending.is_empty() { return; }
        let mut immediate = Vec::new();
        for reply in pending {
            if !self.presence.shown() {
                immediate.push(reply);
                continue;
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if let Some(token) = match self.surface.live() {
                Some(super::Live { backing: super::Backing::Layer(layer), .. }) => layer.start_activation_token(),
                _ => self.pending_layer.layer().and_then(|layer| layer.start_activation_token()),
            } {
                self.activation_tokens.push(TokenSource::Wayland(token), reply, now);
                continue;
            }
            #[cfg(any(test, feature = "test-hooks"))]
            if let Some(factory) = &mut self.test_activation_source
                && let Some(source) = factory()
            {
                self.activation_tokens.push(source, reply, now);
                continue;
            }
            immediate.push(reply);
        }
        #[cfg(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        let _ = now;
        for reply in immediate { reply(None); }
    }

    /// Takes every queued `OverlayHandle::activation_token` reply and starts it while the
    /// surface is still shown and live (or answers `None` otherwise), outside the requests mutex.
    #[doc(hidden)] pub fn start_queued_tokens(&mut self, now: Instant) {
        let pending = self.shared.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner).tokens.take();
        self.start_tokens(pending, now);
    }

    /// Dispatches in-flight non-blocking activation-token replies without reading the Wayland
    /// socket and expires any request past its fallback deadline, running finished callbacks
    /// outside all locks.
    #[doc(hidden)] pub fn poll_activation_tokens(&mut self, now: Instant) {
        let completed = self.activation_tokens.poll(now);
        for (reply, token) in completed {
            reply(token);
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn has_live_wayland_activation_tokens(&self) -> bool {
        self.activation_tokens.has_live_wayland()
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn has_pending_wayland_activation_token_events(&self) -> bool {
        self.activation_tokens.has_pending_wayland_events()
    }

    /// Answers every queued `OverlayHandle::activation_token` reply once with `None`, outside
    /// the requests mutex (used when tearing down a closed/refused surface or finishing a hide).
    /// Already-committed in-flight Wayland token requests keep waiting for their `done` reply.
    #[doc(hidden)] pub fn drain_tokens_none(&self) {
        let pending = self.shared.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner).tokens.take();
        for reply in pending { reply(None); }
    }

    /// Marks the overlay closed for token requests, cancels every in-flight Wayland token
    /// request, and answers all in-flight and queued replies once with `None`; later calls on
    /// any surviving handle answer `None` immediately.
    #[doc(hidden)] pub fn close_tokens(&mut self) {
        let queued = self.shared.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner).tokens.close();
        let in_flight = self.activation_tokens.cancel_all();
        for reply in in_flight { reply(None); }
        for reply in queued { reply(None); }
    }

    /// Keeps the window out of screen recordings, or lets recorders see it again. A window
    /// made later (Wayland recreates on hide) starts from the same option.
    #[doc(hidden)] pub fn set_capture_exclusion(&mut self, exclude: bool) {
        self.options.exclude_from_capture = exclude;
        #[cfg(target_os = "macos")]
        let support = self.panel.as_ref().map(|panel| panel.set_capture_exclusion(exclude));
        #[cfg(target_os = "windows")]
        let support = self.native.as_mut().map(|native| native.set_capture_exclusion(exclude));
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let support: Option<crate::OverlaySupport> = None;
        if let Some(support) = support { crate::sync::lock_unpoisoned(&self.shared.native).1.capture_exclusion = support; }
    }
}

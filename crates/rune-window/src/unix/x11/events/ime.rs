//! X11 XIM request processing and caret-spot deferral.
//!
//! In libX11's `ximcp` backend (`_XimProtoSetICValues`, `_XimProtoReset`, `_XimProtoCreateIC`),
//! synchronous IC requests set `ic->private.proto.waitCallback = True` while waiting for their
//! reply and clear it on return without draining `ic->private.proto.pend_cb_que`. Any preedit
//! callback packet (`XIM_PREEDIT_START`, `XIM_PREEDIT_DRAW`, `XIM_PREEDIT_DONE`) already sitting
//! in the Xlib queue or arriving during that wait is parked until a later XIM packet arrives for
//! the same IC, causing in-progress Chinese/Korean compositions to appear stale or be lost when
//! focus moves away.
//!
//! To avoid triggering that trap without relying on private libX11 internals, this module:
//! 1. Drains already-arrived XIM events before every synchronous `XSetICValues` /
//!    `set_ime_allowed` call (leaving idle `XPending` gated when no request is pending).
//! 2. Coalesces and defers `XNSpotLocation` updates while a filtered `KeyPress` is awaiting a
//!    reply, while a preedit session is active, or briefly after a `Commit` without a trailing
//!    `End` (such as IBus Hangul keeping preedit open across syllables).

use std::time::Duration;

use rune_core::FxHashMap;
use rune_core::time::Instant;

use super::super::xim::{ImeEvent, ImeRequest, XimDrainedEvent};
use super::X11EventProcessor;

/// Upper bound on deferring a queued `XNSpotLocation` update while waiting for an IM server to
/// answer a filtered `KeyPress` (which may be silently swallowed, e.g. a layout-toggle key) or
/// to follow a `Commit` with either `End` or the next syllable's `Update`.
pub(crate) const SPOT_DEFER_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SpotPhase {
    #[default]
    Idle,
    /// One or more `KeyPress` events were consumed by `XFilterEvent` without a reply yet.
    AwaitingKeyReply { pending_presses: u32, deadline: Instant },
    /// An XIM preedit session is open on the wire (`Start` or non-empty `Update` observed).
    Composing { pending_presses: u32, last_press_deadline: Option<Instant> },
    /// `Commit` arrived while composing without a trailing `End` yet.
    Settling { pending_presses: u32, deadline: Instant },
}

#[derive(Debug, Clone, Copy, Default)]
struct WindowSpotState {
    phase: SpotPhase,
    pending: Option<(i16, i16)>,
    last_sent: Option<(i16, i16)>,
}

impl WindowSpotState {
    fn expire(&mut self, now: Instant) {
        if let SpotPhase::AwaitingKeyReply { deadline, .. } | SpotPhase::Settling { deadline, .. } =
            self.phase
            && now >= deadline
        {
            self.phase = SpotPhase::Idle;
        }
    }

    fn is_ready(&mut self, now: Instant) -> bool {
        self.expire(now);
        matches!(self.phase, SpotPhase::Idle)
    }
}

/// Per-window gate that coalesces `XNSpotLocation` updates and holds them off while libX11's
/// synchronous `XSetICValues` could trap incoming XIM preedit callbacks.
#[derive(Debug, Default)]
pub(crate) struct ImeSpotGate {
    windows: FxHashMap<u32, WindowSpotState>,
}

impl ImeSpotGate {
    #[inline]
    pub(crate) fn has_pending_spots(&self) -> bool {
        self.windows.values().any(|state| state.pending.is_some())
    }

    pub(crate) fn clear(&mut self) {
        self.windows.clear();
    }

    pub(crate) fn remove_window(&mut self, win: u32) {
        self.windows.remove(&win);
    }

    pub(crate) fn on_disabled(&mut self, win: u32) {
        if let Some(state) = self.windows.get_mut(&win) {
            state.phase = SpotPhase::Idle;
            state.pending = None;
            state.last_sent = None;
        }
    }

    pub(crate) fn on_enabled(&mut self, win: u32) {
        if let Some(state) = self.windows.get_mut(&win) {
            state.phase = SpotPhase::Idle;
            state.last_sent = None;
        }
    }

    pub(crate) fn on_unfocused(&mut self, win: u32) {
        if let Some(state) = self.windows.get_mut(&win) {
            state.phase = SpotPhase::Idle;
            state.pending = None;
        }
    }

    pub(crate) fn queue_spot(&mut self, win: u32, x: i16, y: i16) {
        let state = self.windows.entry(win).or_default();
        if state.last_sent == Some((x, y)) {
            state.pending = None;
        } else {
            state.pending = Some((x, y));
        }
    }

    pub(crate) fn on_filtered_key_press(&mut self, win: u32, now: Instant) {
        let deadline = now + SPOT_DEFER_TIMEOUT;
        let state = self.windows.entry(win).or_default();
        state.phase = match state.phase {
            SpotPhase::Idle => SpotPhase::AwaitingKeyReply { pending_presses: 1, deadline },
            SpotPhase::AwaitingKeyReply { pending_presses, deadline: prev }
            | SpotPhase::Settling { pending_presses, deadline: prev } => {
                let base = if prev <= now { 0 } else { pending_presses };
                SpotPhase::AwaitingKeyReply { pending_presses: base.saturating_add(1), deadline }
            }
            SpotPhase::Composing { pending_presses, last_press_deadline } => {
                let base = if last_press_deadline.is_some_and(|prev| prev <= now) {
                    0
                } else {
                    pending_presses
                };
                SpotPhase::Composing {
                    pending_presses: base.saturating_add(1),
                    last_press_deadline: Some(deadline),
                }
            }
        };
    }

    pub(crate) fn on_drained_event(
        &mut self,
        item: &XimDrainedEvent,
        is_active: bool,
        now: Instant,
    ) {
        match item {
            XimDrainedEvent::Ime(win, ev) => self.on_ime_event(*win, ev, is_active, now),
            XimDrainedEvent::Commit(win, _) => self.on_commit(*win, is_active, now),
            XimDrainedEvent::ReplayedKey { window, pressed, .. } => {
                self.on_replayed_key(*window, *pressed, now);
            }
        }
    }

    pub(crate) fn on_ime_event(
        &mut self,
        win: u32,
        ev: &ImeEvent,
        is_active: bool,
        now: Instant,
    ) {
        match ev {
            ImeEvent::Enabled => {}
            ImeEvent::Disabled => {
                if let Some(state) = self.windows.get_mut(&win) {
                    state.phase = SpotPhase::Idle;
                    state.last_sent = None;
                }
            }
            ImeEvent::Start => {
                if !is_active {
                    if let Some(state) = self.windows.get_mut(&win) {
                        state.phase = SpotPhase::Idle;
                    }
                    return;
                }
                let state = self.windows.entry(win).or_default();
                state.phase = match state.phase {
                    SpotPhase::AwaitingKeyReply { pending_presses, deadline }
                    | SpotPhase::Settling { pending_presses, deadline } => SpotPhase::Composing {
                        pending_presses,
                        last_press_deadline: (pending_presses > 0).then_some(deadline),
                    },
                    SpotPhase::Composing { .. } => state.phase,
                    SpotPhase::Idle => {
                        SpotPhase::Composing { pending_presses: 0, last_press_deadline: None }
                    }
                };
            }
            ImeEvent::Update(text, _) => {
                if !is_active || text.is_empty() {
                    return;
                }
                let state = self.windows.entry(win).or_default();
                state.phase = match state.phase {
                    SpotPhase::AwaitingKeyReply { pending_presses, deadline }
                    | SpotPhase::Settling { pending_presses, deadline } => {
                        let rem = pending_presses.saturating_sub(1);
                        SpotPhase::Composing {
                            pending_presses: rem,
                            last_press_deadline: (rem > 0).then_some(deadline),
                        }
                    }
                    SpotPhase::Composing { pending_presses, last_press_deadline } => {
                        let rem = pending_presses.saturating_sub(1);
                        SpotPhase::Composing {
                            pending_presses: rem,
                            last_press_deadline: if rem > 0 { last_press_deadline } else { None },
                        }
                    }
                    SpotPhase::Idle => {
                        SpotPhase::Composing { pending_presses: 0, last_press_deadline: None }
                    }
                };
            }
            ImeEvent::End => {
                let Some(state) = self.windows.get_mut(&win) else {
                    return;
                };
                state.phase = match state.phase {
                    SpotPhase::Composing { pending_presses, last_press_deadline } => {
                        let rem = pending_presses.saturating_sub(1);
                        match last_press_deadline {
                            Some(deadline) if rem > 0 && deadline > now => {
                                SpotPhase::AwaitingKeyReply { pending_presses: rem, deadline }
                            }
                            _ => SpotPhase::Idle,
                        }
                    }
                    SpotPhase::Settling { pending_presses, deadline } => {
                        if pending_presses > 0 && deadline > now {
                            SpotPhase::AwaitingKeyReply { pending_presses, deadline }
                        } else {
                            SpotPhase::Idle
                        }
                    }
                    other => other,
                };
            }
        }
    }

    fn on_commit(&mut self, win: u32, is_active: bool, now: Instant) {
        let Some(state) = self.windows.get_mut(&win) else {
            return;
        };
        if !is_active {
            state.phase = SpotPhase::Idle;
            return;
        }
        state.phase = match state.phase {
            SpotPhase::Composing { pending_presses, .. }
            | SpotPhase::Settling { pending_presses, .. } => SpotPhase::Settling {
                pending_presses: pending_presses.saturating_sub(1),
                deadline: now + SPOT_DEFER_TIMEOUT,
            },
            SpotPhase::AwaitingKeyReply { pending_presses, deadline } => {
                let rem = pending_presses.saturating_sub(1);
                if rem > 0 && deadline > now {
                    SpotPhase::AwaitingKeyReply { pending_presses: rem, deadline }
                } else {
                    SpotPhase::Idle
                }
            }
            SpotPhase::Idle => SpotPhase::Idle,
        };
    }

    fn on_replayed_key(&mut self, win: u32, pressed: bool, now: Instant) {
        if !pressed {
            return;
        }
        let Some(state) = self.windows.get_mut(&win) else {
            return;
        };
        state.phase = match state.phase {
            SpotPhase::AwaitingKeyReply { pending_presses, deadline } => {
                let rem = pending_presses.saturating_sub(1);
                if rem > 0 && deadline > now {
                    SpotPhase::AwaitingKeyReply { pending_presses: rem, deadline }
                } else {
                    SpotPhase::Idle
                }
            }
            SpotPhase::Composing { pending_presses, last_press_deadline } => {
                let rem = pending_presses.saturating_sub(1);
                SpotPhase::Composing {
                    pending_presses: rem,
                    last_press_deadline: if rem > 0 { last_press_deadline } else { None },
                }
            }
            SpotPhase::Settling { pending_presses, deadline } => {
                SpotPhase::Settling { pending_presses: pending_presses.saturating_sub(1), deadline }
            }
            SpotPhase::Idle => SpotPhase::Idle,
        };
    }

    pub(crate) fn has_ready_spot(
        &mut self,
        now: Instant,
        mut is_allowed: impl FnMut(u32) -> bool,
    ) -> bool {
        self.windows
            .iter_mut()
            .any(|(&win, state)| state.pending.is_some() && is_allowed(win) && state.is_ready(now))
    }

    /// Invokes `send(win, x, y)` for every window whose queued spot is ready to apply at `now`.
    /// Returning `false` from `send` leaves the spot queued (for example when IME is not allowed).
    pub(crate) fn drain_ready_spots(
        &mut self,
        now: Instant,
        mut send: impl FnMut(u32, i16, i16) -> bool,
    ) -> bool {
        let mut sent = false;
        for (&win, state) in &mut self.windows {
            let Some((x, y)) = state.pending else {
                continue;
            };
            if !state.is_ready(now) {
                continue;
            }
            if send(win, x, y) {
                state.pending = None;
                state.last_sent = Some((x, y));
                sent = true;
            }
        }
        sent
    }

    /// Returns the shortest wait until a deferred spot for an allowed window becomes ready, or
    /// `None` when no timed deferral is holding a queued spot.
    pub(crate) fn next_timeout(
        &self,
        now: Instant,
        mut is_allowed: impl FnMut(u32) -> bool,
    ) -> Option<Duration> {
        let mut best: Option<Duration> = None;
        for (&win, state) in &self.windows {
            if state.pending.is_none() || !is_allowed(win) {
                continue;
            }
            let wait = match state.phase {
                SpotPhase::Idle => Duration::ZERO,
                SpotPhase::AwaitingKeyReply { deadline, .. }
                | SpotPhase::Settling { deadline, .. } => deadline.saturating_duration_since(now),
                SpotPhase::Composing { .. } => continue,
            };
            best = Some(best.map_or(wait, |cur| cur.min(wait)));
        }
        best
    }
}

impl X11EventProcessor {
    pub(crate) fn next_ime_spot_timeout(&self, now: Instant) -> Option<Duration> {
        let xim = self.xim.as_ref()?;
        self.ime_spots.next_timeout(now, |win| xim.is_ime_allowed(win))
    }

    pub(super) fn collect_ime_events(&mut self) {
        let Some(xim) = self.xim.as_ref() else {
            return;
        };
        let mut now = None;
        while let Some((win, ev)) = xim.try_recv_event() {
            let is_active = self.active_window == Some(win) && xim.is_ime_allowed(win);
            let ts = *now.get_or_insert_with(rune_core::time::now);
            self.ime_spots.on_ime_event(win, &ev, is_active, ts);
            let generation = self.ime_generations.get(&win).copied().unwrap_or(0);
            self.pending_xim_drained.push_back((XimDrainedEvent::Ime(win, ev), generation));
        }
    }

    pub(crate) fn process_ime_requests(&mut self) {
        self.collect_ime_events();
        let first = self.ime_rx.try_recv().ok();
        if first.is_none() && !self.ime_spots.has_pending_spots() {
            return;
        }
        let mut next = first;
        while let Some(req) = next {
            match req {
                ImeRequest::Position(win, x, y) => {
                    if self.xim.is_some() {
                        self.ime_spots.queue_spot(win, x, y);
                    }
                }
                ImeRequest::Allow(win, allowed) => {
                    // Drain already-arrived XIM protocol events before synchronous Xlib calls
                    // (`Xutf8ResetIC` / `XCreateIC`) so libX11 does not trap pending preedit
                    // callbacks behind `waitCallback = True` in `pend_cb_que`.
                    self.collect_xim_queue();
                    let was_allowed =
                        self.xim.as_ref().is_some_and(|xim| xim.is_ime_allowed(win));
                    if !allowed {
                        self.composing_windows.remove(&win);
                        self.ime_spots.on_disabled(win);
                    } else if !was_allowed {
                        self.bump_ime_generation(win);
                        self.ime_spots.on_enabled(win);
                    }
                    if let Some(xim) = self.xim.as_mut() {
                        xim.set_ime_allowed(win, allowed);
                        self.xim_needs_poll = true;
                    }
                    self.collect_ime_events();
                    if !allowed {
                        self.bump_ime_generation(win);
                    }
                }
            }
            next = self.ime_rx.try_recv().ok();
        }
        if self.ime_spots.has_pending_spots() {
            self.flush_ready_ime_spots(rune_core::time::now());
        }
        self.collect_ime_events();
    }

    fn flush_ready_ime_spots(&mut self, now: Instant) {
        let has_candidate = match self.xim.as_ref() {
            Some(xim) => self.ime_spots.has_ready_spot(now, |win| xim.is_ime_allowed(win)),
            None => {
                self.ime_spots.clear();
                return;
            }
        };
        if !has_candidate {
            return;
        }
        // Drain any `_XIM_PROTOCOL` packets already buffered in Xlib or readable on the XIM
        // socket before calling `XSetICValues`, updating `ime_spots` if a composition just began.
        self.collect_xim_queue();
        let Some(xim) = self.xim.as_mut() else {
            self.ime_spots.clear();
            return;
        };
        let sent = self.ime_spots.drain_ready_spots(now, |win, x, y| {
            if !xim.is_ime_allowed(win) {
                return false;
            }
            xim.set_spot(win, x, y);
            true
        });
        if sent {
            self.xim_needs_poll = true;
        }
    }

    /// Collects queued XIM queue items (callbacks, commits, and replayed keys), tagging each with
    /// its window's current IME generation so later permission/focus transitions can suppress
    /// stale items per callback.
    pub(crate) fn collect_xim_queue(&mut self) {
        let drained = match self.xim.as_mut() {
            Some(xim) => xim.drain_xim_events(),
            None => {
                self.xim_needs_poll = false;
                return;
            }
        };
        self.xim_needs_poll = false;
        if !drained.is_empty() {
            let now = rune_core::time::now();
            for item in drained {
                let win = match &item {
                    XimDrainedEvent::Ime(w, _) | XimDrainedEvent::Commit(w, _) => *w,
                    XimDrainedEvent::ReplayedKey { window, .. } => *window,
                };
                let is_active = self.active_window == Some(win)
                    && self.xim.as_ref().is_some_and(|xim| xim.is_ime_allowed(win));
                self.ime_spots.on_drained_event(&item, is_active, now);
                let generation = self.ime_generations.get(&win).copied().unwrap_or(0);
                self.pending_xim_drained.push_back((item, generation));
            }
        }
        self.collect_ime_events();
    }
}

#[cfg(test)]
#[path = "ime_tests.rs"]
mod tests;

//! Focusing an already-mapped Wayland window with `xdg_activation_v1`.
//!
//! winit 0.30 uses an activation token only while creating a window (`focus_window` is a no-op on
//! Wayland). This binds `xdg_activation_v1` on winit's display connection in a private queue so
//! a window can:
//! - activate immediately when given an explicit forwarded token (`XDG_ACTIVATION_TOKEN`,
//!   notification click, global shortcut, or `WindowHandle::activate`), and
//! - request a fresh `xdg_activation_token_v1` non-blockingly using the latest per-seat input
//!   serial (`platform::wayland::serial`), requesting `wl_surface`, and `app_id`, then call
//!   `xdg_activation_v1.activate` once `done` arrives (waking winit through `wayland_wake` only
//!   while the request is in flight, with a bounded timeout fallback to `request_user_attention`).

use std::collections::hash_map::Entry;

use rustc_hash::FxHashMap;
use wayland_backend::client::{ObjectId, WaylandError};
use wayland_client::protocol::wl_callback::WlCallback;
use wayland_client::protocol::wl_fixes::WlFixes;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use winit::window::Window;

use crate::machine::{Attempt, Effects, Seq};
use crate::open_url::Link;
use crate::open_url::wayland::{ExternalLinkEffect, ExternalLinkEvent, ExternalLinkQueue};
use crate::platform::wayland::activation::{
    self, Effect, Event, InputContext, StartFlush, State as ActivationState, Wire,
    begin_token_request,
};
use crate::platform::wayland::drain_queue;
use crate::time::Instant;

mod bind;
mod flash;
mod slot;

pub(crate) use slot::ActivatorSlot;

/// Result of one activation action or non-blocking poll step for a Wayland window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Activated with a token, started/continuing an async token request, or cancelled.
    Handled,
    /// No token was available or obtained; fall back to `request_user_attention`.
    RequestAttention,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenOwner {
    Window(Attempt),
    ExternalLink(Attempt),
    Flash(Attempt),
}

#[derive(Default)]
struct QueueState {
    registry_sync_done: bool,
    activation_globals: Vec<u32>,
    activation_global_name: Option<u32>,
    seat_globals: FxHashMap<u32, u32>,
    wl_fixes: Option<WlFixes>,
    seats: FxHashMap<u32, WlSeat>,
    completed_window: Vec<(Attempt, String)>,
    completed_links: Vec<(Attempt, String)>,
    completed_flash_tokens: Vec<(Attempt, String)>,
    completed_flash_syncs: Vec<Attempt>,
    tearing_down: bool,
}

fn release_seat(conn: &Connection, seat: WlSeat) {
    if seat.version() >= 5 {
        seat.release();
    } else {
        conn.backend().destroy_object(&seat.id()).ok();
    }
}

fn is_fatal_wayland_error(err: &WaylandError) -> bool {
    match err {
        WaylandError::Io(io) => !matches!(
            io.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ),
        WaylandError::Protocol(_) => true,
    }
}

fn is_fatal_error(flush: Option<&WaylandError>, last: Option<&WaylandError>) -> bool {
    flush.is_some_and(is_fatal_wayland_error) || last.is_some_and(is_fatal_wayland_error)
}

impl Dispatch<WlRegistry, ()> for QueueState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        match event {
            wl_registry::Event::Global { name, interface, version } => {
                if interface == XdgActivationV1::interface().name && version >= 1 {
                    state.activation_globals.push(name);
                } else if interface == WlSeat::interface().name {
                    state.seat_globals.insert(name, version);
                } else if interface == WlFixes::interface().name
                    && state.wl_fixes.is_none()
                    && version >= 1
                {
                    state.wl_fixes = Some(registry.bind::<WlFixes, _, _>(name, 1, qh, ()));
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.activation_globals.retain(|n| *n != name);
                if state.activation_global_name == Some(name) {
                    state.activation_global_name = None;
                }
                state.seat_globals.remove(&name);
                if let Some(seat) = state.seats.remove(&name) {
                    release_seat(conn, seat);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlFixes, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &WlFixes,
        _: <WlFixes as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, u32> for QueueState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationV1, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &XdgActivationV1,
        _: <XdgActivationV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationTokenV1, TokenOwner> for QueueState {
    fn event(
        state: &mut Self,
        _: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        owner: &TokenOwner,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if let xdg_activation_token_v1::Event::Done { token } = event {
            match *owner {
                TokenOwner::Window(attempt) => state.completed_window.push((attempt, token)),
                TokenOwner::ExternalLink(attempt) => state.completed_links.push((attempt, token)),
                TokenOwner::Flash(attempt) => state.completed_flash_tokens.push((attempt, token)),
            }
        }
    }
}

struct TokenWire<'a> {
    conn: &'a Connection,
    queue: &'a mut EventQueue<QueueState>,
    state: &'a mut QueueState,
    activation: &'a XdgActivationV1,
    owner: TokenOwner,
    seat: Option<&'a WlSeat>,
    source_surface: &'a WlSurface,
    token: Option<XdgActivationTokenV1>,
}

impl Wire for TokenWire<'_> {
    fn get_activation_token(&mut self) {
        self.token = Some(self.activation.get_activation_token(&self.queue.handle(), self.owner));
    }

    fn set_serial(&mut self, serial: u32) {
        if let (Some(token), Some(seat)) = (&self.token, self.seat) {
            token.set_serial(serial, seat);
        }
    }

    fn set_surface(&mut self) {
        if let Some(token) = &self.token {
            token.set_surface(self.source_surface);
        }
    }

    fn set_app_id(&mut self, app_id: &str) {
        if let Some(token) = &self.token {
            token.set_app_id(app_id.to_owned());
        }
    }

    fn commit(&mut self) {
        if let Some(token) = &self.token {
            token.commit();
        }
    }

    fn flush_start(&mut self) -> StartFlush {
        let flush_err = self.queue.flush().err();
        if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
            StartFlush::Fatal
        } else {
            StartFlush::Sent
        }
    }

    fn destroy_token(&mut self) {
        if let Some(token) = self.token.take() {
            token.destroy();
        }
    }

    fn drain_pending(&mut self) {
        let _ = drain_queue(self.queue, self.state);
    }

    fn flush(&mut self) {
        self.queue.flush().ok();
    }
}

struct BoundParts {
    conn: Connection,
    registry: WlRegistry,
    queue: EventQueue<QueueState>,
    state: QueueState,
    activation: XdgActivationV1,
    surface: WlSurface,
    seq: Seq,
    flash_machine: crate::platform::wayland::flash::State,
}

/// One window's activation binding, made on first use and kept with the window.
pub(crate) struct Activator {
    conn: Connection,
    registry: Option<WlRegistry>,
    queue: EventQueue<QueueState>,
    state: QueueState,
    activation: XdgActivationV1,
    surface: WlSurface,
    machine: ActivationState,
    seq: Seq,
    pending_token: Option<(Attempt, XdgActivationTokenV1)>,
    link_queue: ExternalLinkQueue<Link>,
    pending_link_tokens: Vec<(Attempt, XdgActivationTokenV1)>,
    flash_machine: crate::platform::wayland::flash::State,
    pending_flash_token: Option<(Attempt, XdgActivationTokenV1)>,
    pending_flash_sync: Option<(Attempt, WlCallback)>,
    dead: bool,
}

impl Activator {
    fn from_bound(parts: BoundParts) -> Self {
        Self {
            conn: parts.conn,
            registry: Some(parts.registry),
            queue: parts.queue,
            state: parts.state,
            activation: parts.activation,
            surface: parts.surface,
            machine: ActivationState::Idle,
            seq: parts.seq,
            pending_token: None,
            link_queue: ExternalLinkQueue::default(),
            pending_link_tokens: Vec::new(),
            flash_machine: parts.flash_machine,
            pending_flash_token: None,
            pending_flash_sync: None,
            dead: false,
        }
    }

    /// None off Wayland or when the compositor lacks `xdg_activation_v1`.
    pub fn new(window: &Window) -> Option<Activator> {
        let (conn, surface) = bind::wayland_connection_from_window(window)?;
        Self::from_connection(conn, surface)
    }

    pub(crate) fn from_connection(conn: Connection, surface: WlSurface) -> Option<Activator> {
        if conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error) {
            return None;
        }
        let mut queue = conn.new_event_queue::<QueueState>();
        let mut state = QueueState::default();
        let registry = conn.display().get_registry(&queue.handle(), ());
        if queue.roundtrip(&mut state).is_err() {
            state.tearing_down = true;
            let wl_fixes = state.wl_fixes.take();
            bind::destroy_registry(&conn, registry, wl_fixes);
            if drain_queue(&mut queue, &mut state) {
                queue.flush().ok();
            }
            return None;
        }
        if !drain_queue(&mut queue, &mut state) {
            state.tearing_down = true;
            let wl_fixes = state.wl_fixes.take();
            bind::destroy_registry(&conn, registry, wl_fixes);
            return None;
        }
        let Some(activation_global_name) = state.activation_globals.first().copied() else {
            state.tearing_down = true;
            let wl_fixes = state.wl_fixes.take();
            bind::destroy_registry(&conn, registry, wl_fixes);
            if drain_queue(&mut queue, &mut state) {
                queue.flush().ok();
            }
            return None;
        };
        let activation = registry.bind::<XdgActivationV1, _, _>(
            activation_global_name,
            1,
            &queue.handle(),
            (),
        );
        state.activation_global_name = Some(activation_global_name);
        Some(Self::from_bound(BoundParts {
            conn,
            registry,
            queue,
            state,
            activation,
            surface,
            seq: Seq::default(),
            flash_machine: crate::platform::wayland::flash::State::Idle,
        }))
    }

    fn can_request_token(&self) -> bool {
        !self.dead
            && self.state.activation_global_name.is_some()
            && self.conn.backend().last_error().is_none()
    }

    fn drain_events(&mut self) {
        if !drain_queue(&mut self.queue, &mut self.state)
            || self.conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error)
        {
            self.dead = true;
        }
    }

    fn ensure_seat(&mut self, seat_name: u32) -> Option<WlSeat> {
        let slot = match self.state.seats.entry(seat_name) {
            Entry::Occupied(entry) => return Some(entry.get().clone()),
            Entry::Vacant(slot) => slot,
        };
        let registry = self.registry.as_ref()?;
        let version = *self.state.seat_globals.get(&seat_name)?;
        let seat = registry.bind::<WlSeat, _, _>(
            seat_name,
            version.min(5),
            &self.queue.handle(),
            seat_name,
        );
        Some(slot.insert(seat).clone())
    }

    fn destroy_pending_token(&mut self, expected: Attempt) {
        if !self.pending_token.as_ref().is_some_and(|(cur, _)| *cur == expected) {
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        if let Some((_, token)) = self.pending_token.take() {
            token.destroy();
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }

    fn start_token(
        &mut self,
        attempt: Attempt,
        input: InputContext,
        source_obj: Option<ObjectId>,
        app_id: Option<&str>,
    ) -> bool {
        if !self.can_request_token() {
            return false;
        }
        let Some(seat) = self.ensure_seat(input.seat) else {
            return false;
        };
        let source_surface = source_obj
            .and_then(|id| WlSurface::from_id(&self.conn, id).ok())
            .unwrap_or_else(|| self.surface.clone());
        let mut wire = TokenWire {
            conn: &self.conn,
            queue: &mut self.queue,
            state: &mut self.state,
            activation: &self.activation,
            owner: TokenOwner::Window(attempt),
            seat: Some(&seat),
            source_surface: &source_surface,
            token: None,
        };
        let started = begin_token_request(&mut wire, Some(input.serial), app_id);
        let token = wire.token.take();
        drop(wire);
        if !started {
            if self.conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error) {
                self.dead = true;
            }
            return false;
        }
        self.pending_token = token.map(|tok| (attempt, tok));
        self.pending_token.is_some()
    }

    fn apply_effects(
        &mut self,
        effects: Effects<Effect>,
        mut source_obj: Option<ObjectId>,
        app_id: Option<&str>,
    ) -> Outcome {
        let mut outcome = Outcome::Handled;
        for effect in effects {
            match effect {
                Effect::DestroyToken { attempt } => {
                    self.destroy_pending_token(attempt);
                }
                Effect::RequestToken { attempt, input } => {
                    if !self.start_token(attempt, input, source_obj.take(), app_id) {
                        let fallback = activation::step(
                            &mut self.seq,
                            &mut self.machine,
                            Event::TokenFailed { attempt },
                        );
                        if self.apply_effects(fallback, None, None) == Outcome::RequestAttention {
                            outcome = Outcome::RequestAttention;
                        }
                    }
                }
                Effect::Activate { token } => {
                    if !self.dead && self.state.activation_global_name.is_some() {
                        self.activation.activate(token, &self.surface);
                        let flush_err = self.queue.flush().err();
                        if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
                            self.dead = true;
                        }
                    }
                }
                Effect::RequestAttention => {
                    outcome = Outcome::RequestAttention;
                }
            }
        }
        outcome
    }

    /// Activates the window with an explicit token, or starts a non-blocking `xdg_activation_v1`
    /// token request using `input`.
    pub fn request_activation(
        &mut self,
        token: Option<String>,
        input: Option<(InputContext, Option<ObjectId>)>,
        app_id: Option<&str>,
        allow_async_token: bool,
        now: Instant,
    ) -> Outcome {
        self.drain_events();
        let (input_ctx, source_obj) = match input {
            Some((ctx, obj)) => (Some(ctx), obj),
            None => (None, None),
        };
        let can_request_token = allow_async_token && self.can_request_token();
        let effects = activation::step(
            &mut self.seq,
            &mut self.machine,
            Event::Activate {
                token,
                input: input_ctx,
                can_request_token,
                now,
            },
        );
        self.apply_effects(effects, source_obj, app_id)
    }

    fn destroy_link_token(&mut self, expected: Attempt) {
        let Some(pos) = self.pending_link_tokens.iter().position(|(cur, _)| *cur == expected) else {
            return;
        };
        let _ = drain_queue(&mut self.queue, &mut self.state);
        let (_, token) = self.pending_link_tokens.swap_remove(pos);
        token.destroy();
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }

    fn start_link_token(
        &mut self,
        attempt: Attempt,
        input: Option<(InputContext, Option<ObjectId>)>,
    ) -> bool {
        if !self.can_request_token() {
            return false;
        }
        let (seat, serial, source_surface) = match input {
            Some((ctx, source_obj)) => {
                if let Some(seat) = self.ensure_seat(ctx.seat) {
                    let surface = source_obj
                        .and_then(|id| WlSurface::from_id(&self.conn, id).ok())
                        .unwrap_or_else(|| self.surface.clone());
                    (Some(seat), Some(ctx.serial), surface)
                } else {
                    // Seat was removed before binding: never pass a stale serial.
                    (None, None, self.surface.clone())
                }
            }
            None => (None, None, self.surface.clone()),
        };
        let mut wire = TokenWire {
            conn: &self.conn,
            queue: &mut self.queue,
            state: &mut self.state,
            activation: &self.activation,
            owner: TokenOwner::ExternalLink(attempt),
            seat: seat.as_ref(),
            source_surface: &source_surface,
            token: None,
        };
        // Omit set_app_id for external handlers: we do not know the target browser's app_id.
        let started = begin_token_request(&mut wire, serial, None);
        let token = wire.token.take();
        drop(wire);
        if !started {
            if self.conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error) {
                self.dead = true;
            }
            return false;
        }
        if let Some(tok) = token {
            self.pending_link_tokens.push((attempt, tok));
            true
        } else {
            false
        }
    }

    fn apply_link_effects(
        &mut self,
        effects: Vec<ExternalLinkEffect<Link>>,
        mut input: Option<(InputContext, Option<ObjectId>)>,
        ready: &mut Vec<(Link, Option<String>)>,
    ) {
        for effect in effects {
            match effect {
                ExternalLinkEffect::RequestToken { attempt } => {
                    if !self.start_link_token(attempt, input.take()) {
                        let fallback = self.link_queue.step(ExternalLinkEvent::TokenStartFailed { attempt });
                        self.apply_link_effects(fallback, None, ready);
                    }
                }
                ExternalLinkEffect::DestroyToken { attempt } => {
                    self.destroy_link_token(attempt);
                }
                ExternalLinkEffect::Launch { link, token } => {
                    ready.push((link, token));
                }
            }
        }
    }

    /// Starts a non-blocking `xdg_activation_v1` token request for opening an external link, or
    /// returns the link immediately with `None` if async token acquisition is unavailable.
    pub fn request_external_link(
        &mut self,
        link: Link,
        input: Option<(InputContext, Option<ObjectId>)>,
        allow_async_token: bool,
        now: Instant,
    ) -> Vec<(Link, Option<String>)> {
        self.drain_events();
        let can_request_token = allow_async_token && self.can_request_token();
        let effects = self.link_queue.step(ExternalLinkEvent::Enqueue {
            link,
            can_request_token,
            now,
        });
        let mut ready = Vec::new();
        self.apply_link_effects(effects, input, &mut ready);
        ready
    }

    /// Dispatches already-read events without blocking and ticks any pending external-link
    /// deadlines, returning links ready to launch (with their token or `None` on fallback).
    pub fn poll_external_links(&mut self, now: Instant) -> Vec<(Link, Option<String>)> {
        if !self.link_queue.has_pending() {
            return Vec::new();
        }
        self.drain_events();
        let mut ready = Vec::new();
        let completed = std::mem::take(&mut self.state.completed_links);
        for (attempt, token) in completed {
            let effects = self.link_queue.step(ExternalLinkEvent::TokenDone { attempt, token });
            self.apply_link_effects(effects, None, &mut ready);
        }
        if !self.link_queue.has_pending() {
            return ready;
        }
        let flush_err = self.queue.flush().err();
        if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
            self.dead = true;
        }
        let effects = if !self.can_request_token() {
            self.link_queue.step(ExternalLinkEvent::FlushAll)
        } else {
            self.link_queue.step(ExternalLinkEvent::Tick { now })
        };
        self.apply_link_effects(effects, None, &mut ready);
        ready
    }

    /// Drains any already-delivered external-link tokens, then destroys every remaining unanswered
    /// `xdg_activation_token_v1` proxy and returns all remaining links for immediate launch
    /// without a token.
    pub fn flush_external_links(&mut self) -> Vec<(Link, Option<String>)> {
        if !self.link_queue.has_pending() {
            return Vec::new();
        }
        self.drain_events();
        let mut ready = Vec::new();
        let completed = std::mem::take(&mut self.state.completed_links);
        for (attempt, token) in completed {
            let effects = self.link_queue.step(ExternalLinkEvent::TokenDone { attempt, token });
            self.apply_link_effects(effects, None, &mut ready);
        }
        if self.link_queue.has_pending() {
            let effects = self.link_queue.step(ExternalLinkEvent::FlushAll);
            self.apply_link_effects(effects, None, &mut ready);
        }
        ready
    }

    /// Dispatches already-read events without blocking and ticks any pending timeout deadline.
    pub fn poll(&mut self, now: Instant) -> Outcome {
        if !self.machine.is_pending() {
            return Outcome::Handled;
        }
        self.drain_events();
        let completed = std::mem::take(&mut self.state.completed_window);
        for (attempt, token) in completed {
            let effects = activation::step(
                &mut self.seq,
                &mut self.machine,
                Event::TokenDone { attempt, token },
            );
            let outcome = self.apply_effects(effects, None, None);
            if outcome == Outcome::RequestAttention {
                return Outcome::RequestAttention;
            }
        }
        if !self.machine.is_pending() {
            return Outcome::Handled;
        }
        let flush_err = self.queue.flush().err();
        if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
            self.dead = true;
        }
        if !self.can_request_token() {
            if let Some(attempt) = self.machine.attempt() {
                let effects = activation::step(
                    &mut self.seq,
                    &mut self.machine,
                    Event::TokenFailed { attempt },
                );
                return self.apply_effects(effects, None, None);
            }
            return Outcome::Handled;
        }
        let effects = activation::step(&mut self.seq, &mut self.machine, Event::Tick { now });
        self.apply_effects(effects, None, None)
    }

    /// Cancels any in-flight activation or flash request without requesting user attention.
    pub fn cancel(&mut self) {
        self.cancel_flash();
        if !self.machine.is_pending() {
            return;
        }
        let effects = activation::step(&mut self.seq, &mut self.machine, Event::Cancel);
        let _ = self.apply_effects(effects, None, None);
    }

    pub fn needs_wake_on_read(&self) -> bool {
        (self.machine.is_pending()
            || self.link_queue.has_pending()
            || self.flash_machine.is_pending())
            && !self.dead
    }

    pub fn has_pending_events(&self) -> bool {
        self.needs_wake_on_read() && self.queue.prepare_read().is_none()
    }

    pub fn deadline(&self) -> Option<Instant> {
        [self.machine.deadline(), self.link_queue.deadline(), self.flash_machine.deadline()]
            .into_iter()
            .flatten()
            .min()
    }
}

impl Drop for Activator {
    fn drop(&mut self) {
        self.state.tearing_down = true;
        if crate::platform::wayland::foreign_connection_is_dead(&self.conn) {
            crate::platform::wayland::forget_foreign_connection(&self.conn);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        if let Some((_, token)) = self.pending_token.take() {
            token.destroy();
        }
        for (_, token) in self.pending_link_tokens.drain(..) {
            token.destroy();
        }
        self.drop_flash_proxies();
        for (_, seat) in self.state.seats.drain() {
            release_seat(&self.conn, seat);
        }
        self.activation.destroy();
        if let Some(registry) = self.registry.take() {
            let wl_fixes = self.state.wl_fixes.take();
            bind::destroy_registry(&self.conn, registry, wl_fixes);
        }
        if drain_queue(&mut self.queue, &mut self.state) {
            self.queue.flush().ok();
        }
    }
}

#[cfg(test)]
#[path = "activation_tests.rs"]
mod tests;

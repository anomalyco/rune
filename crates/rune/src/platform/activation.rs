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

use std::collections::HashMap;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId, WaylandError};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use winit::window::Window;

use crate::machine::{Attempt, Effects, Seq};
use crate::platform::wayland::activation::{
    self, Effect, Event, InputContext, StartFlush, State as ActivationState, Wire,
    begin_token_request,
};
use crate::time::Instant;

/// Result of one activation action or non-blocking poll step for a Wayland window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Activated with a token, started/continuing an async token request, or cancelled.
    Handled,
    /// No token was available or obtained; fall back to `request_user_attention`.
    RequestAttention,
}

#[derive(Default)]
struct QueueState {
    activation_global_name: Option<u32>,
    seats: HashMap<u32, WlSeat>,
    completed: Vec<(Attempt, String)>,
    tearing_down: bool,
}

fn release_seat(conn: &Connection, seat: WlSeat) {
    if seat.version() >= 5 {
        seat.release();
    } else {
        conn.backend().destroy_object(&seat.id()).ok();
    }
}

fn destroy_globals(conn: &Connection, globals: GlobalList) {
    let registry_id = globals.registry().id();
    globals.destroy();
    conn.backend().destroy_object(&registry_id).ok();
}

fn drain_queue(queue: &mut EventQueue<QueueState>, state: &mut QueueState) -> bool {
    loop {
        match queue.dispatch_pending(state) {
            Ok(0) => return true,
            Ok(_) | Err(DispatchError::BadMessage { .. }) => {}
            Err(_) => return false,
        }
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

impl Dispatch<WlRegistry, GlobalListContents> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = event {
            if state.activation_global_name == Some(name) {
                state.activation_global_name = None;
            }
            if let Some(seat) = state.seats.remove(&name) {
                release_seat(conn, seat);
            }
        }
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

impl Dispatch<XdgActivationTokenV1, Attempt> for QueueState {
    fn event(
        state: &mut Self,
        _: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        attempt: &Attempt,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.completed.push((*attempt, token));
        }
    }
}

struct TokenWire<'a> {
    conn: &'a Connection,
    queue: &'a mut EventQueue<QueueState>,
    state: &'a mut QueueState,
    activation: &'a XdgActivationV1,
    attempt: Attempt,
    seat: &'a WlSeat,
    source_surface: &'a WlSurface,
    token: Option<XdgActivationTokenV1>,
}

impl Wire for TokenWire<'_> {
    fn get_activation_token(&mut self) {
        self.token = Some(self.activation.get_activation_token(&self.queue.handle(), self.attempt));
    }

    fn set_serial(&mut self, serial: u32) {
        if let Some(token) = &self.token {
            token.set_serial(serial, self.seat);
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

/// Per-window Wayland `xdg_activation_v1` slot: unbound until first activation, then either
/// bound or marked unavailable so compositors without `xdg_activation_v1` never repeat roundtrips.
#[derive(Default)]
pub(crate) enum ActivatorSlot {
    #[default]
    Unbound,
    Ready(Box<Activator>),
    Unavailable,
}

impl ActivatorSlot {
    fn ensure(&mut self, window: &Window) -> Option<&mut Activator> {
        if matches!(self, Self::Unbound) {
            *self = match Activator::new(window) {
                Some(activator) => Self::Ready(Box::new(activator)),
                None => Self::Unavailable,
            };
        }
        match self {
            Self::Ready(activator) => Some(activator),
            Self::Unbound | Self::Unavailable => None,
        }
    }

    pub(crate) fn request_activation(
        &mut self,
        window: &Window,
        token: Option<String>,
        input: Option<(InputContext, Option<ObjectId>)>,
        app_id: Option<&str>,
        allow_async_token: bool,
        now: Instant,
    ) -> Outcome {
        let no_explicit_token = token.is_none();
        let Some(activator) = self.ensure(window) else {
            return if no_explicit_token { Outcome::RequestAttention } else { Outcome::Handled };
        };
        activator.request_activation(token, input, app_id, allow_async_token, now)
    }

    pub(crate) fn poll(&mut self, now: Instant) -> Outcome {
        match self {
            Self::Ready(activator) => activator.poll(now),
            Self::Unbound | Self::Unavailable => Outcome::Handled,
        }
    }

    pub(crate) fn cancel(&mut self) {
        if let Self::Ready(activator) = self {
            activator.cancel();
        }
    }

    pub(crate) fn needs_wake_on_read(&self) -> bool {
        matches!(self, Self::Ready(activator) if activator.needs_wake_on_read())
    }

    pub(crate) fn has_pending_events(&self) -> bool {
        matches!(self, Self::Ready(activator) if activator.has_pending_events())
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Ready(activator) => activator.deadline(),
            Self::Unbound | Self::Unavailable => None,
        }
    }
}

/// One window's activation binding, made on first use and kept with the window.
pub(crate) struct Activator {
    conn: Connection,
    globals: Option<GlobalList>,
    queue: EventQueue<QueueState>,
    state: QueueState,
    activation: XdgActivationV1,
    surface: WlSurface,
    machine: ActivationState,
    seq: Seq,
    pending_token: Option<(Attempt, XdgActivationTokenV1)>,
    dead: bool,
}

impl Activator {
    /// None off Wayland or when the compositor lacks `xdg_activation_v1`.
    #[allow(unsafe_code)]
    pub fn new(window: &Window) -> Option<Activator> {
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) = (
            window.display_handle().ok()?.as_raw(),
            window.window_handle().ok()?.as_raw(),
        ) else {
            return None;
        };
        // SAFETY: winit owns this `wl_display` and keeps it alive for the event loop, which
        // outlives every window; a foreign backend never closes it.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<QueueState>(&conn).ok()?;
        let activation_global_name = globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == XdgActivationV1::interface().name)
                .map(|g| g.name)
        });
        let Some(activation_global_name) = activation_global_name else {
            destroy_globals(&conn, globals);
            let mut state = QueueState::default();
            let _ = drain_queue(&mut queue, &mut state);
            queue.flush().ok();
            return None;
        };
        let Ok(activation) = globals.bind::<XdgActivationV1, _, _>(&queue.handle(), 1..=1, ()) else {
            destroy_globals(&conn, globals);
            let mut state = QueueState::default();
            let _ = drain_queue(&mut queue, &mut state);
            queue.flush().ok();
            return None;
        };
        // SAFETY: the pointer is the live `wl_surface` proxy winit created for this window, and
        // the activator is dropped before the window.
        let Ok(id) = (unsafe {
            ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast())
        }) else {
            activation.destroy();
            destroy_globals(&conn, globals);
            let mut state = QueueState::default();
            let _ = drain_queue(&mut queue, &mut state);
            queue.flush().ok();
            return None;
        };
        let Ok(surface) = WlSurface::from_id(&conn, id) else {
            activation.destroy();
            destroy_globals(&conn, globals);
            let mut state = QueueState::default();
            let _ = drain_queue(&mut queue, &mut state);
            queue.flush().ok();
            return None;
        };
        let state = QueueState {
            activation_global_name: Some(activation_global_name),
            ..Default::default()
        };
        Some(Activator {
            conn,
            globals: Some(globals),
            queue,
            state,
            activation,
            surface,
            machine: ActivationState::Idle,
            seq: Seq::default(),
            pending_token: None,
            dead: false,
        })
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
        if let Some(seat) = self.state.seats.get(&seat_name) {
            return Some(seat.clone());
        }
        let globals = self.globals.as_ref()?;
        let version = globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.name == seat_name && g.interface == WlSeat::interface().name)
                .map(|g| g.version)
        })?;
        let seat = globals.registry().bind::<WlSeat, _, _>(
            seat_name,
            version.min(5),
            &self.queue.handle(),
            seat_name,
        );
        self.state.seats.insert(seat_name, seat.clone());
        Some(seat)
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
            attempt,
            seat: &seat,
            source_surface: &source_surface,
            token: None,
        };
        let started = begin_token_request(&mut wire, input.serial, app_id);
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

    /// Dispatches already-read events without blocking and ticks any pending timeout deadline.
    pub fn poll(&mut self, now: Instant) -> Outcome {
        if !self.machine.is_pending() {
            return Outcome::Handled;
        }
        self.drain_events();
        let completed = std::mem::take(&mut self.state.completed);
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

    /// Cancels any in-flight token request without activating or requesting user attention.
    pub fn cancel(&mut self) {
        if !self.machine.is_pending() {
            return;
        }
        let effects = activation::step(&mut self.seq, &mut self.machine, Event::Cancel);
        let _ = self.apply_effects(effects, None, None);
    }

    pub fn needs_wake_on_read(&self) -> bool {
        self.machine.is_pending() && !self.dead
    }

    pub fn has_pending_events(&self) -> bool {
        self.needs_wake_on_read() && self.queue.prepare_read().is_none()
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.machine.deadline()
    }
}

impl Drop for Activator {
    fn drop(&mut self) {
        self.state.tearing_down = true;
        let _ = drain_queue(&mut self.queue, &mut self.state);
        if let Some((_, token)) = self.pending_token.take() {
            token.destroy();
        }
        let seats: Vec<WlSeat> = self.state.seats.drain().map(|(_, s)| s).collect();
        for seat in seats {
            release_seat(&self.conn, seat);
        }
        self.activation.destroy();
        if let Some(globals) = self.globals.take() {
            destroy_globals(&self.conn, globals);
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }
}

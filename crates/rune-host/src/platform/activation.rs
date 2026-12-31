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

use rune_core::fx::FxHashMap;
use rune_wayland::backend::WaylandError;
use rune_wayland::protocol::wl_callback::WlCallback;
use rune_wayland::protocol::wl_fixes::WlFixes;
use rune_wayland::protocol::wl_registry::WlRegistry;
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, EventQueue, Proxy};
use rune_wayland::xdg::activation::v1::client::xdg_activation_token_v1::XdgActivationTokenV1;
use rune_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use winit::window::Window;

use crate::machine::{Attempt, Seq};
use rune_el::open_url::Link;
use crate::app::shell_hooks::ExternalLinkQueue;
use crate::platform::wayland::activation::{State as ActivationState, StartFlush, Wire};
use crate::platform::wayland::drain_queue;
use crate::time::Instant;

#[doc(hidden)] pub mod bind;
mod dispatch;
#[doc(hidden)] pub mod flash;
mod links;
#[doc(hidden)] pub mod slot;
#[doc(hidden)] pub mod window;

#[doc(hidden)] pub use slot::ActivatorSlot;

/// Result of one activation action or non-blocking poll step for a Wayland window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Outcome {
    /// Activated with a token, started/continuing an async token request, or cancelled.
    Handled,
    /// No token was available or obtained; fall back to `request_user_attention`.
    RequestAttention,
}

/// An outgoing external-app launch waiting on a Wayland `xdg_activation_v1` token.
#[doc(hidden)] pub enum ExternalLaunch {
    Link(Link),
    #[cfg(feature = "desktop-shell")]
    Path(rune_el::open_path::PathRequest),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TokenOwner {
    Window(Attempt),
    ExternalLink(Attempt),
    Flash(Attempt),
}

#[derive(Default)]
#[doc(hidden)] pub struct QueueState {
    registry_sync_done: bool,
    activation_globals: Vec<u32>,
    activation_global_name: Option<u32>,
    seat_globals: FxHashMap<u32, u32>,
    #[doc(hidden)] pub wl_fixes: Option<WlFixes>,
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

struct TokenWire<'a> {
    #[doc(hidden)] pub conn: &'a Connection,
    #[doc(hidden)] pub queue: &'a mut EventQueue<QueueState>,
    state: &'a mut QueueState,
    #[doc(hidden)] pub activation: &'a XdgActivationV1,
    #[doc(hidden)] pub owner: TokenOwner,
    #[doc(hidden)] pub seat: Option<&'a WlSeat>,
    #[doc(hidden)] pub source_surface: &'a WlSurface,
    #[doc(hidden)] pub token: Option<XdgActivationTokenV1>,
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

#[doc(hidden)] pub fn forget_if_foreign(conn: &Connection, owned: bool) {
    if !owned {
        crate::platform::wayland::forget_foreign_connection(conn);
    }
}

struct BoundParts {
    liveness: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[doc(hidden)] pub conn: Connection,
    owned: bool,
    #[doc(hidden)] pub registry: WlRegistry,
    #[doc(hidden)] pub queue: EventQueue<QueueState>,
    state: QueueState,
    #[doc(hidden)] pub activation: XdgActivationV1,
    #[doc(hidden)] pub surface: WlSurface,
    seq: Seq,
    flash_machine: crate::platform::wayland::flash::State,
}

/// One window's activation binding, made on first use and kept with the window.
#[doc(hidden)] pub struct Activator {
    #[doc(hidden)] pub liveness: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[doc(hidden)] pub conn: Connection,
    #[doc(hidden)] pub owned: bool,
    #[doc(hidden)] pub registry: Option<WlRegistry>,
    #[doc(hidden)] pub queue: EventQueue<QueueState>,
    #[doc(hidden)] pub state: QueueState,
    #[doc(hidden)] pub activation: XdgActivationV1,
    #[doc(hidden)] pub surface: WlSurface,
    #[doc(hidden)] pub machine: ActivationState,
    #[doc(hidden)] pub seq: Seq,
    #[doc(hidden)] pub pending_token: Option<(Attempt, XdgActivationTokenV1)>,
    #[doc(hidden)] pub link_queue: ExternalLinkQueue<ExternalLaunch>,
    #[doc(hidden)] pub pending_link_tokens: Vec<(Attempt, XdgActivationTokenV1)>,
    #[doc(hidden)] pub flash_machine: crate::platform::wayland::flash::State,
    #[doc(hidden)] pub pending_flash_token: Option<(Attempt, XdgActivationTokenV1)>,
    #[doc(hidden)] pub pending_flash_sync: Option<(Attempt, WlCallback)>,
    #[doc(hidden)] pub dead: bool,
}

impl Activator {
    fn from_bound(parts: BoundParts) -> Self {
        Self {
            liveness: parts.liveness,
            conn: parts.conn,
            owned: parts.owned,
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

    #[doc(hidden)] pub fn is_dead(&self) -> bool {
        self.dead
            || !self.liveness.load(std::sync::atomic::Ordering::Acquire)
            || crate::platform::wayland::foreign_connection_is_dead(&self.conn)
    }

    /// None off Wayland or when the compositor lacks `xdg_activation_v1`.
    pub fn new(window: &Window) -> Option<Activator> {
        let (conn, surface) = bind::wayland_connection_from_window(window)?;
        Self::from_connection_inner(conn, surface, true)
    }

    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn from_connection(conn: Connection, surface: WlSurface) -> Option<Activator> {
        Self::from_connection_inner(conn, surface, false)
    }

    fn from_connection_inner(conn: Connection, surface: WlSurface, owned: bool) -> Option<Activator> {
        let liveness =
            crate::platform::wayland::teardown::display_liveness(conn.backend().display_ptr() as usize);
        if !liveness.load(std::sync::atomic::Ordering::Acquire)
            || conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error)
        {
            if !liveness.load(std::sync::atomic::Ordering::Acquire)
                || crate::platform::wayland::foreign_connection_is_dead(&conn)
            {
                forget_if_foreign(&conn, owned);
            }
            return None;
        }
        let mut queue = conn.new_event_queue::<QueueState>();
        let mut state = QueueState::default();
        let registry = conn.display().get_registry(&queue.handle(), ());
        if queue.roundtrip(&mut state).is_err() {
            state.tearing_down = true;
            if !liveness.load(std::sync::atomic::Ordering::Acquire)
                || crate::platform::wayland::foreign_connection_is_dead(&conn)
            {
                forget_if_foreign(&conn, owned);
                return None;
            }
            let wl_fixes = state.wl_fixes.take();
            bind::destroy_registry(&conn, registry, wl_fixes);
            if drain_queue(&mut queue, &mut state) {
                queue.flush().ok();
            }
            return None;
        }
        if !drain_queue(&mut queue, &mut state) {
            state.tearing_down = true;
            if !liveness.load(std::sync::atomic::Ordering::Acquire)
                || crate::platform::wayland::foreign_connection_is_dead(&conn)
            {
                forget_if_foreign(&conn, owned);
                return None;
            }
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
            liveness,
            conn,
            owned,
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
        !self.is_dead()
            && self.state.activation_global_name.is_some()
            && self.conn.backend().last_error().is_none()
    }

    fn drain_events(&mut self) {
        if self.is_dead() {
            self.dead = true;
            return;
        }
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

    pub fn needs_wake_on_read(&self) -> bool {
        (self.machine.is_pending()
            || self.link_queue.has_pending()
            || self.flash_machine.is_pending())
            && !self.is_dead()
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
        if self.is_dead() {
            self.dead = true;
            forget_if_foreign(&self.conn, self.owned);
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

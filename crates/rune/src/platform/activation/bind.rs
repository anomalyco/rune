//! Non-blocking Wayland registry discovery (`wl_display.get_registry` + `wl_display.sync`) for
//! bounded `WindowHandle::flash(true)` confirmation before `Activator` is bound.

use std::time::Duration;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_fixes::WlFixes;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use winit::window::Window;

use crate::machine::Seq;
use crate::platform::wayland::activation::StartFlush;
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::flash::{
    self, Effect as FlashEffect, Event as FlashEvent, Latch, RegistryWire, State as FlashState,
    begin_registry_discovery,
};
use crate::time::Instant;

use super::{Activator, BoundParts, QueueState, is_fatal_error, is_fatal_wayland_error};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegistrySyncTag;

impl Dispatch<WlCallback, RegistrySyncTag> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &RegistrySyncTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.registry_sync_done = true;
        }
    }
}

/// Extracts a guest `Connection` over winit's `wl_display` and a proxy for `window`'s `wl_surface`
/// without performing any Wayland socket I/O. Returns `None` off Wayland.
#[allow(unsafe_code)]
pub(super) fn wayland_connection_from_window(window: &Window) -> Option<(Connection, WlSurface)> {
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) = (
        window.display_handle().ok()?.as_raw(),
        window.window_handle().ok()?.as_raw(),
    ) else {
        return None;
    };
    if crate::platform::wayland::teardown::is_display_dead(display.display.as_ptr() as usize) {
        return None;
    }
    // SAFETY: winit owns this `wl_display` and keeps it alive for the event loop, which
    // outlives every window; a foreign backend never closes it.
    let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    // SAFETY: the pointer is the live `wl_surface` proxy winit created for this window, and
    // the activator / pending bind is dropped before the window.
    let id = unsafe {
        ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()).ok()?
    };
    let surface = WlSurface::from_id(&conn, id).ok()?;
    Some((conn, surface))
}

/// Destroys a `wl_registry` proxy cleanly on `conn`, using `wl_fixes.destroy_registry` when the
/// compositor advertised `wl_fixes` (matching `wayland_client::globals::GlobalList::destroy`).
pub(super) fn destroy_registry(
    conn: &Connection,
    registry: WlRegistry,
    wl_fixes: Option<WlFixes>,
) {
    let registry_id = registry.id();
    if let Some(fixes) = wl_fixes {
        fixes.destroy_registry(&registry);
        conn.backend().destroy_object(&registry_id).ok();
        fixes.destroy();
    } else {
        conn.backend().destroy_object(&registry_id).ok();
    }
}

struct BindWire<'a> {
    conn: &'a Connection,
    queue: &'a mut EventQueue<QueueState>,
    state: &'a mut QueueState,
    registry: Option<WlRegistry>,
    sync: Option<WlCallback>,
    fatal: bool,
}

impl RegistryWire for BindWire<'_> {
    fn get_registry(&mut self) {
        self.registry = Some(self.conn.display().get_registry(&self.queue.handle(), ()));
    }

    fn display_sync(&mut self) {
        self.sync = Some(self.conn.display().sync(&self.queue.handle(), RegistrySyncTag));
    }

    fn flush_registry(&mut self) -> StartFlush {
        let flush_err = self.queue.flush().err();
        if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
            self.fatal = true;
            StartFlush::Fatal
        } else {
            StartFlush::Sent
        }
    }

    fn destroy_sync(&mut self) {
        if let Some(cb) = self.sync.take()
            && !self.state.registry_sync_done
            && cb.is_alive()
        {
            self.conn.backend().destroy_object(&cb.id()).ok();
        }
    }

    fn destroy_registry(&mut self) {
        if let Some(registry) = self.registry.take() {
            let wl_fixes = self.state.wl_fixes.take();
            destroy_registry(self.conn, registry, wl_fixes);
        }
    }

    fn drain_pending(&mut self) {
        if !drain_queue(self.queue, self.state) {
            self.fatal = true;
        }
    }

    fn flush(&mut self) {
        self.queue.flush().ok();
    }
}

struct PendingBindInner {
    display_ptr: usize,
    conn: Connection,
    registry: Option<WlRegistry>,
    sync: Option<WlCallback>,
    queue: EventQueue<QueueState>,
    state: QueueState,
    surface: WlSurface,
    seq: Seq,
    flash_machine: FlashState,
    dead: bool,
}

impl PendingBindInner {
    fn is_dead(&self) -> bool {
        self.dead
            || crate::platform::wayland::teardown::is_display_dead(self.display_ptr)
            || crate::platform::wayland::foreign_connection_is_dead(&self.conn)
    }

    fn destroy_proxies(mut self) {
        self.state.tearing_down = true;
        if self.is_dead() {
            self.dead = true;
            crate::platform::wayland::forget_foreign_connection(&self.conn);
            return;
        }
        let _drained_before = drain_queue(&mut self.queue, &mut self.state);
        if let Some(cb) = self.sync.take()
            && !self.state.registry_sync_done
            && cb.is_alive()
        {
            self.conn.backend().destroy_object(&cb.id()).ok();
        }
        if let Some(registry) = self.registry.take() {
            let wl_fixes = self.state.wl_fixes.take();
            destroy_registry(&self.conn, registry, wl_fixes);
        }
        if drain_queue(&mut self.queue, &mut self.state) {
            self.queue.flush().ok();
        }
    }
}

/// Outcome of polling an in-flight non-blocking registry discovery bind.
pub(super) enum BindPoll {
    StillBinding(PendingBind),
    Ready(Box<Activator>),
    Unavailable,
    Aborted(Latch),
}

/// In-flight non-blocking `wl_display.get_registry` + `wl_display.sync` discovery for a window's
/// first bounded `flash(true)` request.
pub(crate) struct PendingBind {
    inner: Option<PendingBindInner>,
}

impl PendingBind {
    /// Queues `wl_display.get_registry` + `wl_display.sync` and flushes non-blockingly under the
    /// `wait` deadline starting at `now`. Returns `None` on a fatal Wayland connection error.
    pub(super) fn start(
        conn: Connection,
        surface: WlSurface,
        wait: Duration,
        now: Instant,
        latch: Latch,
    ) -> Option<Self> {
        let display_ptr = conn.backend().display_ptr() as usize;
        if wait.is_zero()
            || crate::platform::wayland::teardown::is_display_dead(display_ptr)
            || conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error)
        {
            if crate::platform::wayland::teardown::is_display_dead(display_ptr)
                || crate::platform::wayland::foreign_connection_is_dead(&conn)
            {
                crate::platform::wayland::forget_foreign_connection(&conn);
            }
            return None;
        }
        let mut seq = Seq::default();
        let mut flash_machine = FlashState::idle_for(latch);
        let effects =
            flash::step(&mut seq, &mut flash_machine, FlashEvent::StartWhileBinding { wait, now });
        let mut should_begin = false;
        for effect in effects {
            if matches!(effect, FlashEffect::BeginRegistry { .. }) {
                should_begin = true;
            }
        }
        if !should_begin {
            return None;
        }
        let mut queue = conn.new_event_queue::<QueueState>();
        let mut state = QueueState::default();
        let mut wire = BindWire {
            conn: &conn,
            queue: &mut queue,
            state: &mut state,
            registry: None,
            sync: None,
            fatal: false,
        };
        let started = begin_registry_discovery(&mut wire);
        let registry = wire.registry.take();
        let sync = wire.sync.take();
        let fatal = wire.fatal;
        drop(wire);
        if fatal || !started {
            if crate::platform::wayland::teardown::is_display_dead(display_ptr)
                || crate::platform::wayland::foreign_connection_is_dead(&conn)
            {
                crate::platform::wayland::forget_foreign_connection(&conn);
            }
            return None;
        }
        let (registry, sync) = match (registry, sync) {
            (Some(registry), Some(sync)) => (registry, sync),
            (registry, sync) => {
                if crate::platform::wayland::teardown::is_display_dead(display_ptr)
                    || crate::platform::wayland::foreign_connection_is_dead(&conn)
                {
                    crate::platform::wayland::forget_foreign_connection(&conn);
                    return None;
                }
                if let Some(cb) = sync
                    && cb.is_alive()
                {
                    conn.backend().destroy_object(&cb.id()).ok();
                }
                if let Some(reg) = registry {
                    destroy_registry(&conn, reg, state.wl_fixes.take());
                }
                queue.flush().ok();
                return None;
            }
        };
        Some(Self {
            inner: Some(PendingBindInner {
                display_ptr,
                conn,
                registry: Some(registry),
                sync: Some(sync),
                queue,
                state,
                surface,
                seq,
                flash_machine,
                dead: false,
            }),
        })
    }

    /// Dispatches already-read registry events without blocking and advances or times out the
    /// discovery roundtrip. When `dispatch_flash` is `true`, promoting to `Ready` immediately steps
    /// `RegistryDone { supported: true, now }`; when `false`, the caller is about to start a fresh
    /// flash request on the promoted `Activator`.
    pub(super) fn poll(mut self, now: Instant, dispatch_flash: bool) -> BindPoll {
        let Some(mut inner) = self.inner.take() else {
            return BindPoll::Unavailable;
        };
        if inner.is_dead() {
            inner.dead = true;
            inner.destroy_proxies();
            return BindPoll::Unavailable;
        }
        if !inner.flash_machine.is_pending() {
            let latch = inner.flash_machine.latch();
            inner.destroy_proxies();
            return BindPoll::Aborted(latch);
        }
        if !drain_queue(&mut inner.queue, &mut inner.state)
            || inner.conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error)
        {
            inner.dead = true;
            inner.destroy_proxies();
            return BindPoll::Unavailable;
        }
        if inner.state.registry_sync_done {
            let Some(name) = inner.state.activation_globals.first().copied() else {
                for effect in flash::step(
                    &mut inner.seq,
                    &mut inner.flash_machine,
                    FlashEvent::RegistryDone { supported: false, now },
                ) {
                    debug_assert!(matches!(effect, FlashEffect::DestroyRegistry { .. }));
                }
                inner.destroy_proxies();
                return BindPoll::Unavailable;
            };
            let Some(registry) = inner.registry.take() else {
                inner.destroy_proxies();
                return BindPoll::Unavailable;
            };
            // `wl_callback.done` is a destructor event; drop our handle without destroy_object.
            drop(inner.sync.take());
            let activation =
                registry.bind::<XdgActivationV1, _, _>(name, 1, &inner.queue.handle(), ());
            inner.state.activation_global_name = Some(name);
            let flash_machine = if dispatch_flash {
                inner.flash_machine
            } else {
                FlashState::idle_for(inner.flash_machine.latch())
            };
            let mut activator = Activator::from_bound(BoundParts {
                display_ptr: inner.display_ptr,
                conn: inner.conn,
                registry,
                queue: inner.queue,
                state: inner.state,
                activation,
                surface: inner.surface,
                seq: inner.seq,
                flash_machine,
            });
            if dispatch_flash {
                activator.finish_flash_registry_bound(now);
            }
            return BindPoll::Ready(Box::new(activator));
        }
        let flush_err = inner.queue.flush().err();
        if is_fatal_error(flush_err.as_ref(), inner.conn.backend().last_error().as_ref()) {
            inner.destroy_proxies();
            return BindPoll::Unavailable;
        }
        let mut destroy = false;
        for effect in flash::step(&mut inner.seq, &mut inner.flash_machine, FlashEvent::Tick { now })
        {
            if matches!(effect, FlashEffect::DestroyRegistry { .. }) {
                destroy = true;
            }
        }
        if destroy || !inner.flash_machine.is_pending() {
            let latch = inner.flash_machine.latch();
            inner.destroy_proxies();
            return BindPoll::Aborted(latch);
        }
        self.inner = Some(inner);
        BindPoll::StillBinding(self)
    }

    /// Updates the queued flash request while reusing the already-in-flight `wl_registry` +
    /// `wl_display.sync`. Returns `Ok(blocks_close)` if still pending, or `Err(latch)` if cancelled
    /// by a zero `wait`.
    pub(super) fn restart_flash(&mut self, wait: Duration, now: Instant) -> Result<bool, Latch> {
        let Some(inner) = self.inner.as_mut() else {
            return Err(Latch::Ready);
        };
        let mut destroy = false;
        for effect in flash::step(
            &mut inner.seq,
            &mut inner.flash_machine,
            FlashEvent::StartWhileBinding { wait, now },
        ) {
            if matches!(effect, FlashEffect::DestroyRegistry { .. }) {
                destroy = true;
            }
        }
        if destroy || !inner.flash_machine.is_pending() {
            let latch = inner.flash_machine.latch();
            if let Some(owned) = self.inner.take() {
                owned.destroy_proxies();
            }
            return Err(latch);
        }
        Ok(inner.flash_machine.blocks_close())
    }

    /// Cancels the pending flash request and destroys the in-flight registry + callback proxies,
    /// returning the preserved timeout latch.
    pub(super) fn cancel(mut self) -> Latch {
        let Some(mut inner) = self.inner.take() else {
            return Latch::Ready;
        };
        for effect in flash::step(&mut inner.seq, &mut inner.flash_machine, FlashEvent::Cancel) {
            debug_assert!(matches!(effect, FlashEffect::DestroyRegistry { .. }));
        }
        let latch = inner.flash_machine.latch();
        inner.destroy_proxies();
        latch
    }

    /// Clears the per-window timeout latch when the window is shown again while discovery is pending.
    pub(super) fn note_flash_shown(&mut self) {
        if let Some(inner) = self.inner.as_mut() {
            let effects = flash::step(&mut inner.seq, &mut inner.flash_machine, FlashEvent::Shown);
            debug_assert!(effects.into_iter().next().is_none());
        }
    }

    pub(super) fn flash_blocks_close(&self) -> bool {
        self.inner.as_ref().is_some_and(|i| i.flash_machine.blocks_close())
    }

    pub(super) fn needs_wake_on_read(&self) -> bool {
        self.inner.as_ref().is_some_and(|i| !i.is_dead() && i.flash_machine.is_pending())
    }

    pub(super) fn has_pending_events(&self) -> bool {
        self.inner.as_ref().is_some_and(|i| {
            !i.is_dead() && i.flash_machine.is_pending() && i.queue.prepare_read().is_none()
        })
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.inner.as_ref().and_then(|i| i.flash_machine.deadline())
    }
}

impl Drop for PendingBind {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            inner.destroy_proxies();
        }
    }
}
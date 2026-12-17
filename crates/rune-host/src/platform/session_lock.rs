//! Wayland `ext_session_lock_v1` wire implementation sharing winit's `wl_display`.
//!
//! Uses a private `EventQueue` on `SharedGlobals`'s foreign `Connection` (zero background
//! threads), woken by winit's `set_wake_on_wayland_read`. Lock surfaces on per-overlay queues
//! share the single active `ext_session_lock_v1` through [`SharedSessionLock`] on `SharedGlobals`.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_wayland::backend::WaylandError;
use rune_wayland::protocol::wl_callback::{self, WlCallback};
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle};
use rune_wayland::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use rune_wayland::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1;
use winit::raw_window_handle::WaylandDisplayHandle;

use super::layer_shell::{self, SharedGlobals};
use super::layer_shell_machine::connection;
use super::session_lock_machine::{self, Effect, Event, State, SurfaceReject};
use crate::app::shell_hooks::SessionLockEvent;

/// Maximum time an orderly exit waits for an in-flight `unlock_and_destroy` + `wl_display.sync`
/// roundtrip before giving up on a frozen compositor.
#[doc(hidden)] pub const UNLOCK_SYNC_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Why attaching a lock surface to the shared active lock failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum AttachError {
    /// No active `Locking` or `Locked` session lock exists on this display.
    NoActiveLock,
    /// The targeted `wl_output` already has a lock surface on this lock (`duplicate_output`).
    DuplicateOutput,
    /// The targeted `wl_output` global is no longer advertised.
    OutputGone,
}

/// Per-surface lock binding returned to a `LayerSurface` created with `WaylandSurface::SessionLock`.
#[doc(hidden)] pub struct AttachedLockSurface {
    #[doc(hidden)] pub lock_surface: ExtSessionLockSurfaceV1,
    #[doc(hidden)] pub surface_id: u64,
    #[doc(hidden)] pub output_id: u32,
    /// Flips to `false` the instant the owning lock ends (`unlock_and_destroy`, `finished`, or
    /// fatal display error) so the overlay stops presenting immediately.
    #[doc(hidden)] pub alive: Arc<AtomicBool>,
    /// Flips to `true` when `finished` arrived before `locked` (compositor refused the lock),
    /// telling unconfigured lock surfaces not to send `ext_session_lock_surface_v1.destroy`.
    #[doc(hidden)] pub refused: Arc<AtomicBool>,
}

#[doc(hidden)] pub struct ActiveWireLock {
    #[doc(hidden)] pub lock_id: u64,
    #[doc(hidden)] pub lock: ExtSessionLockV1,
    alive: Arc<AtomicBool>,
    #[doc(hidden)] pub refused: Arc<AtomicBool>,
}

#[doc(hidden)] pub struct SharedLockInner {
    state: State,
    next_lock_id: u64,
    next_surface_id: u64,
    #[doc(hidden)] pub active: Option<ActiveWireLock>,
}

impl Default for SharedLockInner {
    fn default() -> Self {
        Self {
            state: State::Idle,
            next_lock_id: 1,
            next_surface_id: 1,
            active: None,
        }
    }
}

/// Per-display shared session-lock state held on [`SharedGlobals`].
///
/// Lock ordering invariant: never call into `SharedGlobals` while holding `self.inner`.
#[derive(Default)]
#[doc(hidden)] pub struct SharedSessionLock {
    inner: Mutex<SharedLockInner>,
}

impl SharedSessionLock {
    /// Attaches a new `ext_session_lock_surface_v1` for `surface` on `output_id` to the active
    /// lock. Enforces at most one lock surface per output.
    #[doc(hidden)] pub fn attach_surface(
        &self,
        globals: &SharedGlobals,
        surface: &WlSurface,
        output_id: u32,
        qh: &QueueHandle<layer_shell::State>,
    ) -> Result<AttachedLockSurface, AttachError> {
        // Resolve `wl_output` BEFORE locking `self.inner` to preserve strict lock ordering.
        let output = globals.output(output_id).ok_or(AttachError::OutputGone)?;
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let surface_id = inner.next_surface_id;
        inner.next_surface_id = inner.next_surface_id.wrapping_add(1).max(1);
        let effects = session_lock_machine::step(
            &mut inner.state,
            Event::AttachSurface { output_id, surface_id },
        );
        for effect in effects {
            match effect {
                Effect::CreateLockSurface { lock_id, .. } => {
                    let Some(active) = inner.active.as_ref().filter(|a| a.lock_id == lock_id) else {
                        let _ = session_lock_machine::step(&mut inner.state, Event::SurfaceDropped { surface_id });
                        return Err(AttachError::NoActiveLock);
                    };
                    let lock_surface = active.lock.get_lock_surface(surface, &output, qh, ());
                    return Ok(AttachedLockSurface {
                        lock_surface,
                        surface_id,
                        output_id,
                        alive: Arc::clone(&active.alive),
                        refused: Arc::clone(&active.refused),
                    });
                }
                Effect::RejectSurface { reason: SurfaceReject::DuplicateOutput, .. } => {
                    return Err(AttachError::DuplicateOutput);
                }
                Effect::RejectSurface { reason: SurfaceReject::NoActiveLock, .. } => {
                    return Err(AttachError::NoActiveLock);
                }
                _ => {}
            }
        }
        Err(AttachError::NoActiveLock)
    }

    /// Records `ext_session_lock_surface_v1.configure(serial, width, height)` in the state
    /// machine and returns `true` when the caller should send `ack_configure(serial)`.
    #[doc(hidden)] pub fn note_configured(&self, surface_id: u64, serial: u32, width: u32, height: u32) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        session_lock_machine::step(
            &mut inner.state,
            Event::SurfaceConfigured { surface_id, serial, width, height },
        )
        .into_iter()
        .any(|effect| matches!(effect, Effect::AckConfigure { .. }))
    }

    /// Removes `surface_id` from the active lock's surface list when a lock overlay drops.
    /// Never unlocks or ends the session lock.
    #[doc(hidden)] pub fn detach_surface(&self, surface_id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = session_lock_machine::step(&mut inner.state, Event::SurfaceDropped { surface_id });
    }

    /// Removes any surface entry tracking `output_id` when `wl_registry.global_remove` fires.
    #[doc(hidden)] pub fn note_output_removed(&self, output_id: u32) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = session_lock_machine::step(&mut inner.state, Event::OutputRemoved { output_id });
    }

    fn alloc_lock_id(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = inner.next_lock_id;
        inner.next_lock_id = inner.next_lock_id.wrapping_add(1).max(1);
        id
    }

    fn is_active(&self) -> bool {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).state.is_active()
    }

    #[doc(hidden)] pub fn is_unlocking(&self) -> bool {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).state.is_unlocking()
    }
}

struct LockTag(u64);
struct UnlockSyncTag(u64);

#[doc(hidden)] pub enum QueuedWireEvent {
    Locked(u64),
    Finished(u64),
    UnlockSyncDone(u64),
}

#[derive(Default)]
#[doc(hidden)] pub struct LockQueueState {
    events: VecDeque<QueuedWireEvent>,
}

impl Dispatch<ExtSessionLockV1, LockTag> for LockQueueState {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        &LockTag(lock_id): &LockTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => state.events.push_back(QueuedWireEvent::Locked(lock_id)),
            ext_session_lock_v1::Event::Finished => state.events.push_back(QueuedWireEvent::Finished(lock_id)),
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, UnlockSyncTag> for LockQueueState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        &UnlockSyncTag(lock_id): &UnlockSyncTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.events.push_back(QueuedWireEvent::UnlockSyncDone(lock_id));
        }
    }
}

/// Outcome returned by [`SessionLockWire`] calls to [`crate::window::session_lock`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WireOutcome {
    /// An event for the currently active lock's callback.
    Active(SessionLockEvent),
    /// A duplicate `lock_session` call was rejected; notify only the new caller.
    Duplicate(String),
}

/// Event-loop-thread driver for `ext_session_lock_v1` on winit's shared `wl_display`.
///
/// Dropping this struct while a lock is held intentionally sends **neither** `unlock_and_destroy`
/// nor `destroy`, preserving the protocol's fail-closed security guarantee.
#[doc(hidden)] pub struct SessionLockWire {
    #[doc(hidden)] pub globals: Arc<SharedGlobals>,
    #[doc(hidden)] pub queue: EventQueue<LockQueueState>,
    #[doc(hidden)] pub queue_state: LockQueueState,
    #[doc(hidden)] pub unlock_sync: Option<(u64, WlCallback)>,
    #[doc(hidden)] pub seen_drain_gen: u64,
    #[doc(hidden)] pub flush_pending: bool,
    #[doc(hidden)] pub dead: bool,
}

impl SessionLockWire {
    /// Connects to `display`'s shared Wayland globals without binding `ext_session_lock_manager_v1`.
    #[doc(hidden)] pub fn new(display: WaylandDisplayHandle) -> Option<Self> {
        let globals = SharedGlobals::acquire_display(display)?;
        let queue = globals.conn().new_event_queue::<LockQueueState>();
        let seen_drain_gen = globals.inner_drain_gen();
        Some(Self {
            globals,
            queue,
            queue_state: LockQueueState::default(),
            unlock_sync: None,
            seen_drain_gen,
            flush_pending: false,
            dead: false,
        })
    }

    /// True while the compositor advertises `ext_session_lock_manager_v1` and the display is alive.
    #[doc(hidden)] pub fn is_supported(&self) -> bool {
        !self.dead && self.globals.has_session_lock_manager()
    }

    /// True while a lock is `Locking`, `Locked`, or `Unlocking` and the connection is alive.
    #[doc(hidden)] pub fn needs_wayland_wake(&self) -> bool {
        !self.dead && self.globals.session_lock().is_active()
    }

    /// Syscall-free check for queued lock/sync events or a deferred flush retry.
    #[doc(hidden)] pub fn has_pending_events(&self) -> bool {
        self.needs_wayland_wake()
            && (self.flush_pending
                || self.globals.has_pending_events(
                    self.seen_drain_gen,
                    self.queue.prepare_read().is_none(),
                ))
    }

    /// Marks this wire and its shared foreign `Connection` dead without calling into
    /// `libwayland-client`, so dropping either skips all proxy teardown once `wl_display` fails
    /// or is closed by winit.
    #[doc(hidden)] pub fn mark_dead(&mut self) {
        self.dead = true;
        self.globals.mark_dead();
    }

    /// True while `unlock_and_destroy` has been sent and `wl_display.sync` is still pending.
    #[doc(hidden)] pub fn is_unlocking(&self) -> bool {
        !self.dead && !self.globals.is_dead() && self.globals.session_lock().is_unlocking()
    }

    /// Requests a new `ext_session_lock_v1` lock.
    #[doc(hidden)] pub fn request_lock(&mut self) -> Vec<WireOutcome> {
        if self.dead {
            return vec![WireOutcome::Active(SessionLockEvent::ConnectionLost)];
        }
        if self.display_is_fatal(None, None) {
            let mut out = self.handle_connection_failed();
            if out.is_empty() {
                out.push(WireOutcome::Active(SessionLockEvent::ConnectionLost));
            }
            return out;
        }
        let manager = self.globals.session_lock_manager();
        let supported = manager.is_some();
        let lock_id = self.globals.session_lock().alloc_lock_id();
        let effects = {
            let shared = self.globals.session_lock();
            let mut inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            session_lock_machine::step(&mut inner.state, Event::RequestLock { lock_id, supported })
        };
        let mut out = Vec::new();
        for effect in effects {
            match effect {
                Effect::CreateLock { lock_id } => {
                    let Some(mgr) = manager.as_ref() else {
                        out.push(WireOutcome::Active(SessionLockEvent::Unsupported("compositor does not advertise ext_session_lock_manager_v1".into())));
                        continue;
                    };
                    let lock = mgr.lock(&self.queue.handle(), LockTag(lock_id));
                    {
                        let shared = self.globals.session_lock();
                        let mut inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        inner.active = Some(ActiveWireLock {
                            lock_id,
                            lock,
                            alive: Arc::new(AtomicBool::new(true)),
                            refused: Arc::new(AtomicBool::new(false)),
                        });
                    }
                    if !self.flush_or_defer() {
                        out.extend(self.handle_connection_failed());
                    }
                }
                Effect::RejectDuplicate => {
                    out.push(WireOutcome::Duplicate("a session lock is already active".into()));
                }
                Effect::EmitConnectionLost => {
                    out.push(WireOutcome::Active(SessionLockEvent::ConnectionLost));
                }
                Effect::EmitUnsupported => {
                    out.push(WireOutcome::Active(SessionLockEvent::Unsupported("compositor does not advertise ext_session_lock_manager_v1".into())));
                }
                _ => {}
            }
        }
        out
    }

    /// Requests unlocking the currently held `Locked` session.
    #[doc(hidden)] pub fn request_unlock(&mut self) -> Vec<WireOutcome> {
        if self.dead {
            return Vec::new();
        }
        if self.display_is_fatal(None, None) {
            return self.handle_connection_failed();
        }
        let effects = {
            let shared = self.globals.session_lock();
            let mut inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            session_lock_machine::step(&mut inner.state, Event::RequestUnlock)
        };
        self.apply_effects(effects)
    }

    /// Dispatches queued Wayland events without blocking on the socket.
    #[doc(hidden)] pub fn dispatch(&mut self) -> Vec<WireOutcome> {
        if self.dead {
            return Vec::new();
        }
        let inner_err = self.globals.move_inner_queue().err().map(DispatchError::Backend);
        let dispatch_err = self.queue.dispatch_pending(&mut self.queue_state).err().or(inner_err);
        self.globals.flush_globals_queue();
        self.seen_drain_gen = self.globals.inner_drain_gen();

        let mut out = Vec::new();
        while let Some(ev) = self.queue_state.events.pop_front() {
            let machine_event = match ev {
                QueuedWireEvent::Locked(lock_id) => Event::CompositorLocked { lock_id },
                QueuedWireEvent::Finished(lock_id) => Event::CompositorFinished { lock_id },
                QueuedWireEvent::UnlockSyncDone(lock_id) => {
                    if self.unlock_sync.as_ref().is_some_and(|(id, _)| *id == lock_id) {
                        self.unlock_sync = None;
                    }
                    Event::UnlockSyncDone { lock_id }
                }
            };
            let effects = {
                let shared = self.globals.session_lock();
                let mut inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                session_lock_machine::step(&mut inner.state, machine_event)
            };
            out.extend(self.apply_effects(effects));
        }

        let flush_err = if self.flush_pending || !out.is_empty() {
            match self.queue.flush() {
                Ok(()) => {
                    self.flush_pending = false;
                    None
                }
                Err(WaylandError::Io(ref err)) if err.kind() == ErrorKind::WouldBlock => {
                    self.flush_pending = true;
                    None
                }
                Err(err) => {
                    self.flush_pending = false;
                    Some(err)
                }
            }
        } else {
            None
        };

        if self.display_is_fatal(dispatch_err, flush_err) {
            out.extend(self.handle_connection_failed());
        }
        out
    }

    /// Waits for an in-flight `unlock_and_destroy` + `wl_display.sync` roundtrip to flush and
    /// complete before event-loop exit, handling `WouldBlock` on a full socket.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn wait_for_unlock_sync(&mut self, timeout: Duration) -> Vec<WireOutcome> {
        let mut out = Vec::new();
        if !self.is_unlocking() {
            return out;
        }
        let deadline = crate::time::now() + timeout;
        loop {
            out.extend(self.dispatch());
            if !self.is_unlocking() || self.dead {
                break;
            }
            let want_write = match self.queue.flush() {
                Ok(()) => {
                    self.flush_pending = false;
                    false
                }
                Err(WaylandError::Io(ref err)) if err.kind() == ErrorKind::WouldBlock => {
                    self.flush_pending = true;
                    true
                }
                Err(_) => {
                    out.extend(self.handle_connection_failed());
                    break;
                }
            };
            if self.display_is_fatal(None, None) {
                out.extend(self.handle_connection_failed());
                break;
            }
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let Some(remaining) = deadline.checked_duration_since(crate::time::now()) else {
                drop(guard);
                break;
            };
            let wait_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            let events = libc::POLLIN | if want_write { libc::POLLOUT } else { 0 };
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events,
                revents: 0,
            };
            // SAFETY: `pfd.fd` is the live display socket borrowed by `guard`.
            let ret = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                drop(guard);
                if err.kind() == ErrorKind::Interrupted {
                    continue;
                }
                out.extend(self.handle_connection_failed());
                break;
            }
            if ret == 0 {
                drop(guard);
                break;
            }
            if pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(ref err))
                        if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                    Err(_) => {
                        out.extend(self.handle_connection_failed());
                        break;
                    }
                }
            } else {
                drop(guard);
            }
        }
        out
    }

    fn apply_effects(&mut self, effects: crate::machine::Effects<Effect>) -> Vec<WireOutcome> {
        let mut out = Vec::new();
        let mut need_flush = false;
        for effect in effects {
            match effect {
                Effect::StopPresenting { lock_id } => {
                    let shared = self.globals.session_lock();
                    let inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(active) = inner.active.as_ref().filter(|a| a.lock_id == lock_id) {
                        active.alive.store(false, Ordering::Release);
                    }
                }
                Effect::DestroyUnheldLock { lock_id } => {
                    let lock = {
                        let shared = self.globals.session_lock();
                        let mut inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if inner.active.as_ref().is_some_and(|a| a.lock_id == lock_id) {
                            inner.active.take()
                        } else {
                            None
                        }
                    };
                    if let Some(active) = lock {
                        active.alive.store(false, Ordering::Release);
                        active.refused.store(true, Ordering::Release);
                        active.lock.destroy();
                        need_flush = true;
                    }
                }
                Effect::UnlockAndDestroyLock { lock_id } => {
                    let lock = {
                        let shared = self.globals.session_lock();
                        let mut inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if inner.active.as_ref().is_some_and(|a| a.lock_id == lock_id) {
                            inner.active.take()
                        } else {
                            None
                        }
                    };
                    if let Some(active) = lock {
                        active.alive.store(false, Ordering::Release);
                        active.lock.unlock_and_destroy();
                        need_flush = true;
                    }
                }
                Effect::SendUnlockSync { lock_id } => {
                    if let Some((_, prev)) = self.unlock_sync.take() {
                        self.globals.conn().backend().destroy_object(&prev.id()).ok();
                    }
                    let cb = self.globals.conn().display().sync(&self.queue.handle(), UnlockSyncTag(lock_id));
                    self.unlock_sync = Some((lock_id, cb));
                    need_flush = true;
                }
                Effect::EmitLocked => out.push(WireOutcome::Active(SessionLockEvent::Locked)),
                Effect::EmitFinished => out.push(WireOutcome::Active(SessionLockEvent::Finished)),
                Effect::EmitConnectionLost => out.push(WireOutcome::Active(SessionLockEvent::ConnectionLost)),
                Effect::EmitUnlocked => out.push(WireOutcome::Active(SessionLockEvent::Unlocked)),
                Effect::EmitUnsupported => {
                    out.push(WireOutcome::Active(SessionLockEvent::Unsupported("compositor does not advertise ext_session_lock_manager_v1".into())));
                }
                Effect::RejectDuplicate => {
                    out.push(WireOutcome::Duplicate("a session lock is already active".into()));
                }
                Effect::CreateLock { .. }
                | Effect::CreateLockSurface { .. }
                | Effect::RejectSurface { .. }
                | Effect::AckConfigure { .. }
                | Effect::DetachOutputSurface { .. } => {}
            }
        }
        if need_flush && !self.flush_or_defer() {
            out.extend(self.handle_connection_failed());
        }
        out
    }

    fn flush_or_defer(&mut self) -> bool {
        match self.queue.flush() {
            Ok(()) => {
                self.flush_pending = false;
                true
            }
            Err(WaylandError::Io(ref err)) if err.kind() == ErrorKind::WouldBlock => {
                self.flush_pending = true;
                true
            }
            Err(_) => {
                self.flush_pending = false;
                false
            }
        }
    }

    fn display_is_fatal(&self, dispatch_err: Option<DispatchError>, flush_err: Option<WaylandError>) -> bool {
        let (kind, _) = super::layer_shell::classify_turn_error(
            dispatch_err,
            flush_err,
            self.globals.conn().backend().last_error(),
        );
        kind.is_some_and(connection::is_fatal)
    }

    fn handle_connection_failed(&mut self) -> Vec<WireOutcome> {
        self.dead = true;
        self.globals.mark_dead();
        self.flush_pending = false;
        if let Some((_, cb)) = self.unlock_sync.take() {
            self.globals.conn().backend().destroy_object(&cb.id()).ok();
        }
        let effects = {
            let shared = self.globals.session_lock();
            let mut inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(active) = inner.active.as_ref() {
                active.alive.store(false, Ordering::Release);
            }
            session_lock_machine::step(&mut inner.state, Event::ConnectionFailed)
        };
        let mut out = Vec::new();
        for effect in effects {
            if effect == Effect::EmitConnectionLost {
                out.push(WireOutcome::Active(SessionLockEvent::ConnectionLost));
            }
        }
        out
    }
}

impl Drop for SessionLockWire {
    fn drop(&mut self) {
        // Fail-closed: NEVER send `unlock_and_destroy` or `destroy` on a held `ext_session_lock_v1`.
        if self.dead || self.globals.is_dead() {
            self.globals.mark_dead();
            if let Some((_, cb)) = self.unlock_sync.take() {
                std::mem::forget(cb);
            }
            return;
        }
        // Only destroy any unanswered local `wl_callback` proxy so `EventQueue` releases cleanly.
        if let Some((_, cb)) = self.unlock_sync.take() {
            self.globals.conn().backend().destroy_object(&cb.id()).ok();
        }
        let _ = crate::platform::wayland::drain_queue(&mut self.queue, &mut self.queue_state);
    }
}

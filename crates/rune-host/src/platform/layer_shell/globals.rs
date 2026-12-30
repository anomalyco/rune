//! Per-display shared Wayland globals for layer-shell overlays and behind-window blur.
//!
//! `wl_compositor` has no destructor request in Wayland, and `wl_registry` can only be destroyed on
//! the compositor when `wl_fixes` is advertised (which compositors such as niri do not). Binding a
//! fresh `wl_registry` and `wl_compositor` on every overlay show therefore leaks both objects on
//! the compositor for the life of the process.
//!
//! `SharedGlobals` creates one foreign `Connection`, one `wl_registry`, and one bound proxy per
//! singleton global (`wl_compositor`, `zwlr_layer_shell_v1`, `wp_cursor_shape_manager_v1`,
//! `zwp_idle_inhibit_manager_v1`, `zwp_keyboard_shortcuts_inhibit_manager_v1`,
//! `zwp_text_input_manager_v3`, `xdg_activation_v1`,
//! `ext_background_effect_manager_v1` or `org_kde_kwin_blur_manager`) and per requested
//! `wl_output` for each `wl_display`, sharing them across all `LayerSurface`, `SurfaceBlur`,
//! `PendingActivationToken`, and overlay holders on that display and tearing them down cleanly
//! once the last holder drops.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_wayland::backend::{Backend, WaylandError};
use rune_wayland::globals::registry_queue_init;
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_region::WlRegion;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_wayland::ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1;
use rune_wayland::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
use rune_wayland::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
#[cfg(feature = "kde-blur")]
use rune_wayland::plasma::blur::client::org_kde_kwin_blur::OrgKdeKwinBlur;
#[cfg(feature = "kde-blur")]
use rune_wayland::plasma::blur::client::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager;
use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
use winit::raw_window_handle::WaylandDisplayHandle;

use super::super::layer_shell_machine::connection;
use super::super::layer_shell_machine::globals_pool::{DisplayPool, DrainTracker};
use super::dead::{classify_turn_error, format_wayland_error};
use super::seat::{self as seat_router, SeatRouter, SeatRouterState};
use crate::platform::wayland::backdrop::policy::{CompositorProtocol, choose_protocol};
use crate::platform::wayland::drop::watch::destroy_globals;

mod protocols;
mod seat;
#[doc(hidden)] pub mod state;

#[doc(hidden)] pub use state::{OutsidePixelSource, OutputGlobal, ReleasedOutputs};
use state::{
    GlobalsInner, GlobalsState, destroy_shell, drain_queue, release_kde_appmenu_manager,
    release_output, release_pointer_gestures, release_shm,
};

static POOL: OnceLock<DisplayPool<SharedGlobals>> = OnceLock::new();

#[doc(hidden)] pub fn pool() -> &'static DisplayPool<SharedGlobals> {
    crate::platform::wayland::teardown::register_display_dead_hook(
        crate::platform::wayland::teardown::DisplayDeadSlot::LayerShell,
        mark_display_dead_pool,
    );
    POOL.get_or_init(DisplayPool::new)
}

#[cold]
#[inline(never)]
fn mark_display_dead_pool(display: usize) {
    if let Some(pool) = POOL.get() {
        pool.close(display, SharedGlobals::mark_dead);
    }
}

/// Shared per-display Wayland registry, `wl_compositor`, optional layer-shell and blur
/// managers, and bound outputs. Held by every live `LayerSurface`, `SurfaceBlur`, in-flight
/// `PendingActivationToken`, and overlay `SharedGlobalsHandle` on the same `wl_display`.
#[doc(hidden)] pub struct SharedGlobals {
    #[doc(hidden)] pub display: usize,
    #[doc(hidden)] pub liveness: Arc<AtomicBool>,
    #[doc(hidden)] pub conn: Connection,
    #[doc(hidden)] pub compositor: WlCompositor,
    #[doc(hidden)] pub drain_tracker: DrainTracker,
    #[doc(hidden)] pub globals_dirty: AtomicBool,
    #[doc(hidden)] pub seat_dirty: AtomicBool,
    #[doc(hidden)] pub seat_registry_dirty: AtomicBool,
    #[doc(hidden)] pub fatal: AtomicBool,
    #[doc(hidden)] pub released_outputs: Arc<ReleasedOutputs>,
    #[doc(hidden)] pub session_lock: Arc<crate::platform::session_lock::SharedSessionLock>,
    #[doc(hidden)] pub seat_qh: QueueHandle<SeatRouterState>,
    /// Shared globals queue and registry. Lock order: `inner` -> `seats` (never `seats` -> `inner`).
    #[doc(hidden)] pub inner: Mutex<GlobalsInner>,
    /// Shared per-display `wl_seat` router (leaf lock).
    #[doc(hidden)] pub seats: Mutex<SeatRouter>,
}

/// Keeps a display connection's shared globals (layer-shell and backdrop blur) alive across
/// overlay hide/show cycles without retaining any per-surface Wayland objects.
#[derive(Clone)]
#[doc(hidden)] pub struct SharedGlobalsHandle(#[allow(dead_code)] Arc<SharedGlobals>);

impl SharedGlobals {
    #[doc(hidden)] pub fn handle(self: &Arc<Self>) -> SharedGlobalsHandle {
        SharedGlobalsHandle(self.clone())
    }

    /// Acquires the shared globals for `display` without requiring `zwlr_layer_shell_v1`, creating
    /// them with one `registry_queue_init` roundtrip on first use and reusing them on every
    /// subsequent surface on the same `wl_display`.
    #[doc(hidden)] pub fn acquire_display(display: WaylandDisplayHandle) -> Option<Arc<Self>> {
        Self::acquire_inner(display, None)
    }

    /// Acquires the shared globals for `display` and binds `zwlr_layer_shell_v1` (at most once per
    /// display), returning `None` when the compositor lacks layer-shell or the connection failed.
    #[doc(hidden)] pub fn acquire(
        display: WaylandDisplayHandle,
        namespace: &str,
    ) -> Option<(Arc<Self>, ZwlrLayerShellV1)> {
        let shared = Self::acquire_inner(display, Some(namespace))?;
        let shell = shared.layer_shell()?;
        Some((shared, shell))
    }

    fn acquire_inner(display: WaylandDisplayHandle, namespace: Option<&str>) -> Option<Arc<Self>> {
        let key = display.display.as_ptr() as usize;
        let shared = pool().acquire(
            key,
            |existing| !existing.is_dead(),
            || Self::connect(display, namespace),
            Self::mark_dead,
        )?;
        let mut inner = shared.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        shared.drain_globals_queue(&mut inner);
        drop(inner);
        if shared.is_dead() {
            if let Some(namespace) = namespace
                && let Some(reason) = shared.conn.backend().last_error().and_then(|e| format_wayland_error(&e))
            {
                let msg = format!("Wayland layer surface '{namespace}' failed: the display connection failed: {reason}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::OverlayUnavailable,
                    Some(namespace),
                    &msg,
                );
            }
            return None;
        }
        Some(shared)
    }

    #[allow(unsafe_code)]
    fn connect(display: WaylandDisplayHandle, namespace: Option<&str>) -> Option<Self> {
        // SAFETY: winit owns this `wl_display` for the life of the event loop, which outlives
        // every overlay, window, and shared-globals holder; a foreign backend never closes it.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = match registry_queue_init::<GlobalsState>(&conn) {
            Ok(pair) => pair,
            Err(_) => {
                if let Some(namespace) = namespace
                    && let Some(reason) = conn.backend().last_error().and_then(|e| format_wayland_error(&e))
                {
                    let msg = format!("Wayland layer surface '{namespace}' failed: the display connection failed: {reason}");
                    eprintln!("rune: {msg}");
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                        rune_core::diagnostic::DiagnosticSeverity::Error,
                        rune_core::diagnostic::DiagnosticCode::OverlayUnavailable,
                        Some(namespace),
                        &msg,
                    );
                }
                return None;
            }
        };
        let qh = queue.handle();
        let Ok(compositor) = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()) else {
            destroy_globals(&conn, globals);
            let _ = drain_queue(&mut queue, &mut GlobalsState::default());
            queue.flush().ok();
            return None;
        };
        let seat_queue = conn.new_event_queue::<SeatRouterState>();
        let seat_qh = seat_queue.handle();
        let released_outputs = Arc::new(ReleasedOutputs::default());
        let session_lock = Arc::new(crate::platform::session_lock::SharedSessionLock::default());
        let state = GlobalsState {
            released_outputs: released_outputs.clone(),
            session_lock: session_lock.clone(),
            seat_qh: Some(seat_qh.clone()),
            ..GlobalsState::default()
        };
        let display_ptr = display.display.as_ptr() as usize;
        let liveness = crate::platform::wayland::teardown::display_liveness(display_ptr);
        Some(Self {
            display: display_ptr,
            liveness,
            conn,
            compositor,
            drain_tracker: DrainTracker::new(),
            globals_dirty: AtomicBool::new(true),
            seat_dirty: AtomicBool::new(false),
            seat_registry_dirty: AtomicBool::new(false),
            fatal: AtomicBool::new(false),
            released_outputs,
            session_lock,
            seat_qh,
            inner: Mutex::new(GlobalsInner {
                globals: Some(globals),
                queue,
                state,
            }),
            seats: Mutex::new(SeatRouter::new(seat_queue)),
        })
    }

    #[doc(hidden)] pub fn conn(&self) -> &Connection {
        &self.conn
    }

    #[doc(hidden)] pub fn compositor(&self) -> &WlCompositor {
        &self.compositor
    }

    /// Returns the shared `zwlr_layer_shell_v1`, binding it at most once while advertised.
    #[doc(hidden)] pub fn layer_shell(&self) -> Option<ZwlrLayerShellV1> {
        self.bind_singleton("zwlr_layer_shell_v1", 4, |s| &mut s.shell)
    }

    #[doc(hidden)] pub fn released_outputs(&self) -> Arc<ReleasedOutputs> {
        self.released_outputs.clone()
    }

    /// Current `wl_output.mode` refresh rate in millihertz for `id`, if reported.
    #[doc(hidden)] pub fn output_refresh_mhz(&self, id: u32) -> Option<u32> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.state.output_refresh_mhz.get(&id).copied()
    }

    /// True while `wl_output` global `id` is still advertised in the shared registry.
    #[doc(hidden)] pub fn has_output(&self, id: u32) -> bool {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| list.iter().any(|g| g.name == id && g.interface == "wl_output"))
        })
    }

    #[doc(hidden)] pub fn session_lock(&self) -> &Arc<crate::platform::session_lock::SharedSessionLock> {
        &self.session_lock
    }

    #[doc(hidden)] pub fn has_session_lock_manager(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                list.iter().any(|g| g.interface == "ext_session_lock_manager_v1" && g.version >= 1)
            })
        })
    }

    #[doc(hidden)] pub fn session_lock_manager(&self) -> Option<ExtSessionLockManagerV1> {
        self.bind_singleton("ext_session_lock_manager_v1", 1, |s| &mut s.session_lock_manager)
    }

    #[doc(hidden)] pub fn inner_drain_gen(&self) -> u64 {
        self.drain_tracker.generation()
    }

    #[doc(hidden)] pub fn has_pending_events(&self, seen_gen: u64, c_queue_pending: bool) -> bool {
        self.drain_tracker.has_pending(seen_gen, c_queue_pending)
    }

    /// True once this shared connection has hit a fatal Wayland error or been marked dead on
    /// display teardown. Never calls into `libwayland-client`.
    #[doc(hidden)] pub fn is_dead(&self) -> bool {
        is_connection_dead(&self.fatal, &self.conn) || !self.liveness.load(Ordering::Acquire)
    }

    /// Marks this shared foreign connection dead so `Drop` skips all `libwayland-client` calls.
    #[doc(hidden)] pub fn mark_dead(&self) {
        self.fatal.store(true, Ordering::Release);
    }

    /// Marks every live `SharedGlobals` created for `display` (`wl_display` pointer address) dead
    /// — including any evicted/retired entry still held by a caller and any concurrent in-flight
    /// connection — so drops during error exit or after `wl_display_disconnect` never touch freed
    /// display memory.
    #[inline]
    #[doc(hidden)] pub fn mark_display_dead(display: usize) {
        crate::platform::wayland::teardown::run_display_dead_hook(
            crate::platform::wayland::teardown::DisplayDeadSlot::LayerShell,
            display,
        );
    }

    fn mark_blur_dead(&self, state: &mut GlobalsState) {
        self.fatal.store(true, Ordering::Release);
        #[cfg(feature = "kde-blur")]
        let had_kde = state.kde_blur.is_some();
        #[cfg(not(feature = "kde-blur"))]
        let had_kde = false;
        if state.ext_blur_capable || had_kde {
            state.ext_blur_capable = false;
            #[cfg(feature = "kde-blur")]
            if let Some((_, kde)) = state.kde_blur.take() {
                self.conn.backend().destroy_object(&kde.id()).ok();
            }
            state.blur_capability_gen = state.blur_capability_gen.wrapping_add(1);
        }
    }

    fn blur_protocol_locked(&self, state: &GlobalsState) -> CompositorProtocol {
        if self.is_dead() {
            return CompositorProtocol::None;
        }
        #[cfg(feature = "kde-blur")]
        let has_kde = state.kde_blur.is_some();
        #[cfg(not(feature = "kde-blur"))]
        let has_kde = false;
        choose_protocol(state.ext_blur.is_some(), state.ext_blur_capable, has_kde)
    }

    /// Moves any events waiting in the shared libwayland C queue into their target Rust
    /// `EventQueue`s and bumps the drain generation without running `GlobalsState` destructors
    /// yet, so a surface's own `wl_surface.enter` / `wl_surface.leave` events from the same read
    /// dispatch while bound `WlOutput` `ObjectData` is still live.
    fn note_inner_moved(&self, moved: usize) {
        if moved > 0 {
            self.globals_dirty.store(true, Ordering::Release);
            self.seat_dirty.store(true, Ordering::Release);
            self.drain_tracker.note_inner_drain(moved);
        }
    }

    #[doc(hidden)] pub fn move_inner_queue(&self) -> Result<usize, WaylandError> {
        let moved = self.conn.backend().dispatch_inner_queue()?;
        self.note_inner_moved(moved);
        Ok(moved)
    }

    /// True when the shared libwayland C queue was moved into peer queues and `SeatRouter` has
    /// not yet drained its own `EventQueue` since then.
    #[doc(hidden)] pub fn seat_queue_dirty(&self) -> bool {
        self.seat_dirty.load(Ordering::Acquire)
    }

    /// Moves events from the shared libwayland C queue into every peer Rust `EventQueue` (marking
    /// `globals_dirty`, `seat_dirty`, and advancing `DrainTracker` whenever any event moved) and
    /// then dispatches `queue` once without dropping queued events on a backend error.
    #[doc(hidden)] pub fn dispatch_peer_pending<S>(
        &self,
        queue: &mut rune_wayland::EventQueue<S>,
        state: &mut S,
    ) -> Result<usize, rune_wayland::DispatchError> {
        let (moved, res) = queue.dispatch_pending_with_moved(state);
        self.note_inner_moved(moved);
        res
    }

    /// Moves events from the shared libwayland C queue into peer queues (updating dirty flags and
    /// `DrainTracker` only for newly moved C-queue events) and drains all pending events from `queue`.
    #[doc(hidden)] pub fn drain_peer_queue<S>(
        &self,
        queue: &mut rune_wayland::EventQueue<S>,
        state: &mut S,
    ) -> bool {
        loop {
            let (moved, res) = queue.dispatch_pending_with_moved(state);
            self.note_inner_moved(moved);
            match res {
                Ok(_) => return true,
                Err(rune_wayland::DispatchError::BadMessage { .. }) => {}
                Err(_) => return false,
            }
        }
    }

    fn finish_globals_drain(&self, inner: &mut GlobalsInner) {
        self.globals_dirty.store(false, Ordering::Release);
        let res = drain_queue(&mut inner.queue, &mut inner.state);
        if res.moved > 0 {
            self.seat_dirty.store(true, Ordering::Release);
            self.drain_tracker.note_inner_drain(res.moved);
        }
        if !inner.state.pending_seat_events.is_empty() {
            self.seat_registry_dirty.store(true, Ordering::Release);
        }
        if res.any {
            inner.queue.flush().ok();
        }
        if res.fatal || self.is_dead() {
            self.mark_blur_dead(&mut inner.state);
        }
    }

    /// Drains any pending `wl_seat` / seat-manager registry events into `SeatRouter` in FIFO order.
    #[doc(hidden)] pub fn sync_seat_registry(&self) {
        if !self.seat_registry_dirty.load(Ordering::Acquire) {
            return;
        }
        let mut serials = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let pending = std::mem::take(&mut inner.state.pending_seat_events);
            self.seat_registry_dirty.store(false, Ordering::Release);
            if pending.is_empty() {
                return;
            }
            if self.is_dead() {
                seat_router::forget_dead_registry_events(pending);
                return;
            }
            let mut router = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            router.apply_registry_events(&self.conn, pending, &mut serials);
        }
        seat_router::flush_serial_events(self.display, serials);
    }

    /// Drains any pending registry, `wl_output`, or blur-capability events on the shared globals
    /// queue and flushes any binds or releases they queued. Fast-paths with one atomic load when
    /// no inner-queue events have moved since the last globals drain.
    #[doc(hidden)] pub fn flush_globals_queue(&self) {
        if self.globals_dirty.load(Ordering::Acquire) {
            let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.finish_globals_drain(&mut guard);
        }
        self.sync_seat_registry();
    }

    /// Moves any events waiting in the shared libwayland queue into their target Rust
    /// `EventQueue`s, bumps the drain generation so peer queues stay wakeable, and drains any
    /// registry/output/blur events routed to the shared globals queue.
    #[doc(hidden)] pub fn dispatch_inner_queue(&self) -> Result<usize, WaylandError> {
        let moved = self.move_inner_queue()?;
        if self.globals_dirty.load(Ordering::Acquire)
            && let Ok(mut guard) = self.inner.try_lock()
        {
            self.finish_globals_drain(&mut guard);
        }
        self.sync_seat_registry();
        Ok(moved)
    }

    fn drain_globals_queue(&self, inner: &mut GlobalsInner) {
        match self.conn.backend().dispatch_inner_queue() {
            Ok(moved) => self.note_inner_moved(moved),
            Err(_) => self.mark_blur_dead(&mut inner.state),
        }
        self.finish_globals_drain(inner);
    }

    fn bind_singleton<I>(
        &self,
        interface: &str,
        max_version: u32,
        slot: impl FnOnce(&mut GlobalsState) -> &mut Option<(u32, I)>,
    ) -> Option<I>
    where
        I: Proxy + Clone + 'static,
        GlobalsState: Dispatch<I, ()>,
    {
        if self.is_dead() {
            return None;
        }
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        if self.is_dead() {
            return None;
        }
        let inner = &mut *inner;
        let slot = slot(&mut inner.state);
        if let Some((_, existing)) = slot.as_ref() {
            return Some(existing.clone());
        }
        let globals = inner.globals.as_ref()?;
        let (name, version) = globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == interface && g.version >= 1)
                .map(|g| (g.name, g.version.min(max_version)))
        })?;
        if self.is_dead() {
            return None;
        }
        let bound = globals.registry().bind::<I, _, _>(name, version, &inner.queue.handle(), ());
        *slot = Some((name, bound.clone()));
        Some(bound)
    }

    /// Binds `ext_background_effect_manager_v1` (with one initial `capabilities` roundtrip) or
    /// `org_kde_kwin_blur_manager` at most once per display, returning the current capability
    /// generation. Subsequent shows on the same display bind nothing and perform no roundtrip.
    #[doc(hidden)] pub fn ensure_blur_bound(&self) -> u64 {
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        self.drain_globals_queue(inner);
        if inner.state.blur_initialized || self.is_dead() {
            return inner.state.blur_capability_gen;
        }
        inner.state.blur_initialized = true;
        let Some(globals) = inner.globals.as_ref() else {
            return inner.state.blur_capability_gen;
        };
        let (ext_global, kde_global) = globals.contents().with_list(|list| {
            let ext = list
                .iter()
                .find(|g| g.interface == "ext_background_effect_manager_v1" && g.version >= 1)
                .map(|g| g.name);
            #[cfg(feature = "kde-blur")]
            let kde = list
                .iter()
                .find(|g| g.interface == "org_kde_kwin_blur_manager" && g.version >= 1)
                .map(|g| g.name);
            #[cfg(not(feature = "kde-blur"))]
            let kde: Option<u32> = None;
            (ext, kde)
        });
        let qh = inner.queue.handle();
        if let Some(name) = ext_global {
            // Staging protocol guard: bind strictly at version 1.
            let manager = globals
                .registry()
                .bind::<ExtBackgroundEffectManagerV1, _, _>(name, 1, &qh, ());
            inner.state.ext_blur = Some((name, manager));
            // Receive the initial `capabilities` event advertised immediately on bind.
            // `roundtrip` moves buffered events from the shared libwayland C queue into peer
            // Rust queues too, so bump the drain tracker so sibling queues still report pending.
            let ok = inner.queue.roundtrip(&mut inner.state).is_ok();
            self.drain_tracker.note_inner_drain(1);
            self.seat_dirty.store(true, Ordering::Release);
            if !inner.state.pending_seat_events.is_empty() {
                self.seat_registry_dirty.store(true, Ordering::Release);
            }
            self.globals_dirty.store(false, Ordering::Release);
            if !ok || self.is_dead() {
                self.mark_blur_dead(&mut inner.state);
            } else {
                inner.queue.flush().ok();
            }
        } else {
            #[cfg(feature = "kde-blur")]
            if let Some(name) = kde_global {
                // Fall back to legacy KWin blur only when `ext_background_effect_manager_v1` is absent.
                let manager = globals
                    .registry()
                    .bind::<OrgKdeKwinBlurManager, _, _>(name, 1, &qh, ());
                inner.state.kde_blur = Some((name, manager));
                inner.queue.flush().ok();
            }
            #[cfg(not(feature = "kde-blur"))]
            let _ = kde_global;
        }
        inner.state.blur_capability_gen
    }

    #[doc(hidden)] pub fn dispatch_blur(&self) -> (CompositorProtocol, u64) {
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        if !self.is_dead() {
            self.drain_globals_queue(inner);
        }
        (self.blur_protocol_locked(&inner.state), inner.state.blur_capability_gen)
    }

    #[doc(hidden)] pub fn blur_needs_wake_on_read(&self) -> bool {
        !self.is_dead()
            && self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).state.ext_blur.is_some()
    }

    #[doc(hidden)] pub fn blur_has_pending_events(&self, last_capability_gen: u64) -> bool {
        if self.is_dead() {
            return false;
        }
        if self.globals_dirty.load(Ordering::Acquire) {
            return true;
        }
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.state.blur_capability_gen != last_capability_gen || inner.queue.prepare_read().is_none()
    }

    #[doc(hidden)] pub fn create_region(&self) -> Option<WlRegion> {
        if self.is_dead() {
            return None;
        }
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(self.compositor.create_region(&inner.queue.handle(), ()))
    }

    #[doc(hidden)] pub fn create_blur_region(&self) -> Option<WlRegion> {
        self.create_region()
    }

    #[doc(hidden)] pub fn ext_get_background_effect(&self, surface: &WlSurface) -> Option<ExtBackgroundEffectSurfaceV1> {
        if self.is_dead() {
            return None;
        }
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_, manager) = inner.state.ext_blur.as_ref()?;
        Some(manager.get_background_effect(surface, &inner.queue.handle(), ()))
    }

    #[cfg(feature = "kde-blur")]
    #[doc(hidden)] pub fn kde_create_blur(&self, surface: &WlSurface) -> Option<OrgKdeKwinBlur> {
        if self.is_dead() {
            return None;
        }
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_, manager) = inner.state.kde_blur.as_ref()?;
        Some(manager.create(surface, &inner.queue.handle(), ()))
    }

    #[cfg(feature = "kde-blur")]
    #[doc(hidden)] pub fn kde_unset_blur(&self, surface: &WlSurface) {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, manager)) = inner.state.kde_blur.as_ref() {
            manager.unset(surface);
        }
    }

    #[doc(hidden)] pub fn flush_blur(&self) {
        if self.is_dead() {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.queue.flush().is_err() || self.is_dead() {
            self.mark_blur_dead(&mut inner.state);
        }
    }
}

fn is_connection_dead(fatal: &AtomicBool, conn: &Connection) -> bool {
    if fatal.load(Ordering::Acquire) {
        return true;
    }
    let (kind, _) = classify_turn_error(None, None, conn.backend().last_error());
    kind.is_some_and(connection::is_fatal)
}

fn forget_dead_proxies(conn: &Connection, inner: &mut GlobalsInner) {
    std::mem::forget(inner.state.ext_blur.take());
    #[cfg(feature = "kde-blur")]
    std::mem::forget(inner.state.kde_blur.take());
    std::mem::forget(inner.state.kde_appmenu.take());
    std::mem::forget(inner.state.text_input_manager.take());
    std::mem::forget(inner.state.cursor_shapes.take());
    std::mem::forget(inner.state.pointer_gestures.take());
    std::mem::forget(inner.state.tablet_manager.take());
    std::mem::forget(inner.state.fractional_scale_manager.take());
    std::mem::forget(inner.state.viewporter.take());
    std::mem::forget(inner.state.single_pixel_buffer_manager.take());
    std::mem::forget(inner.state.data_device_manager.take());
    std::mem::forget(inner.state.shm.take());
    std::mem::forget(inner.state.idle_inhibit_manager.take());
    std::mem::forget(inner.state.shortcuts_inhibit_manager.take());
    std::mem::forget(inner.state.activation.take());
    std::mem::forget(inner.state.session_lock_manager.take());
    for (_, output) in inner.state.outputs.drain() {
        std::mem::forget(output);
    }
    std::mem::forget(inner.state.subcompositor.take());
    std::mem::forget(inner.state.shell.take());
    std::mem::forget(inner.globals.take());
    crate::platform::wayland::forget_foreign_connection(conn);
}

impl Drop for SharedGlobals {
    fn drop(&mut self) {
        pool().release(self.display, self);
        let dead = self.is_dead();
        let inner = self.inner.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        let seats = self.seats.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        if dead {
            seat_router::forget_dead_registry_events(std::mem::take(&mut inner.state.pending_seat_events));
            seats.forget_dead();
            forget_dead_proxies(&self.conn, inner);
            return;
        }
        if self.conn.backend().dispatch_inner_queue().is_err()
            || drain_queue(&mut inner.queue, &mut inner.state).fatal
            || is_connection_dead(&self.fatal, &self.conn)
        {
            self.fatal.store(true, Ordering::Release);
            seat_router::forget_dead_registry_events(std::mem::take(&mut inner.state.pending_seat_events));
            seats.forget_dead();
            forget_dead_proxies(&self.conn, inner);
            return;
        }
        let pending = std::mem::take(&mut inner.state.pending_seat_events);
        let mut serials = Vec::new();
        seats.apply_registry_events(&self.conn, pending, &mut serials);
        seats.release_all(&self.conn);
        seat_router::flush_serial_events(self.display, serials);
        let backend = self.conn.backend();
        if let Some((_, ext)) = inner.state.ext_blur.take() {
            ext.destroy();
        }
        #[cfg(feature = "kde-blur")]
        if let Some((_, kde)) = inner.state.kde_blur.take() {
            backend.destroy_object(&kde.id()).ok();
        }
        if let Some((_, mgr)) = inner.state.kde_appmenu.take() {
            release_kde_appmenu_manager(&self.conn, mgr);
        }
        if let Some((_, tim)) = inner.state.text_input_manager.take() {
            tim.destroy();
        }
        if let Some((_, shapes)) = inner.state.cursor_shapes.take() {
            shapes.destroy();
        }
        if let Some((_, pg)) = inner.state.pointer_gestures.take() {
            release_pointer_gestures(&self.conn, pg);
        }
        if let Some((_, tm)) = inner.state.tablet_manager.take() {
            tm.destroy();
        }
        if let Some((_, mgr)) = inner.state.fractional_scale_manager.take() {
            mgr.destroy();
        }
        if let Some((_, vp)) = inner.state.viewporter.take() {
            vp.destroy();
        }
        if let Some((_, mgr)) = inner.state.single_pixel_buffer_manager.take() {
            mgr.destroy();
        }
        if let Some((_, mgr)) = inner.state.data_device_manager.take() {
            backend.destroy_object(&mgr.id()).ok();
        }
        if let Some((_, shm)) = inner.state.shm.take() {
            release_shm(&self.conn, shm);
        }
        if let Some((_, mgr)) = inner.state.idle_inhibit_manager.take() {
            mgr.destroy();
        }
        if let Some((_, mgr)) = inner.state.shortcuts_inhibit_manager.take() {
            mgr.destroy();
        }
        if let Some((_, act)) = inner.state.activation.take() {
            act.destroy();
        }
        if let Some((_, mgr)) = inner.state.session_lock_manager.take() {
            mgr.destroy();
        }
        for (_, output) in inner.state.outputs.drain() {
            release_output(&self.conn, output);
        }
        if let Some((_, sub)) = inner.state.subcompositor.take() {
            sub.destroy();
        }
        if let Some((_, shell)) = inner.state.shell.take() {
            destroy_shell(&self.conn, shell);
        }
        backend.destroy_object(&self.compositor.id()).ok();
        if let Some(globals) = inner.globals.take() {
            destroy_globals(&self.conn, globals);
        }
        self.conn.backend().dispatch_inner_queue().ok();
        let _ = drain_queue(&mut inner.queue, &mut inner.state);
        inner.queue.flush().ok();
    }
}

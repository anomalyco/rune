//! Wayland wire backend for `platform/wayland/transient`: one shared `zxdg_importer_v2` and
//! `xdg_wm_dialog_v1` binding per `wl_display` on a private event queue, plus per-window
//! [`TransientGuard`]s dropped strictly before the window's `xdg_toplevel` and `wl_surface`.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::LocalKey;
use std::time::Duration;

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use rune_core::fx::{FxHashMap, FxHashSet};
use rune_core::linux_wayland::backend::{Backend, ObjectId, WaylandError};
use rune_core::linux_wayland::globals::{GlobalList, GlobalListContents, registry_queue_init};
use rune_core::linux_wayland::protocol::wl_callback::{self, WlCallback};
use rune_core::linux_wayland::protocol::wl_registry::WlRegistry;
use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
use rune_core::linux_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use rune_core::linux_wayland::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1;
use rune_core::linux_wayland::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1;
use rune_core::linux_wayland::xdg::foreign::zv2::client::zxdg_imported_v2::{self, ZxdgImportedV2};
use rune_core::linux_wayland::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2;
use rune_core::linux_wayland::xdg::shell::client::xdg_toplevel::XdgToplevel;
use winit::platform::wayland::WindowExtWayland;
use winit::window::Window;

use super::{SyncResult, classify_foreign_import, validate_foreign_handle};
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::drop::watch::destroy_globals;
use crate::window::spec::{TransientOutcome, TransientParent};

/// Empty no-op [`wayland_client::Dispatch`] impls for globals/managers whose events are unused.
macro_rules! noop_wayland_dispatch {
    ($state:ty => $(($proxy:ty, $udata:ty)),+ $(,)?) => {
        $(impl rune_core::linux_wayland::Dispatch<$proxy, $udata> for $state {
            fn event(
                _: &mut Self, _: &$proxy, _: <$proxy as rune_core::linux_wayland::Proxy>::Event,
                _: &$udata, _: &rune_core::linux_wayland::Connection, _: &rune_core::linux_wayland::QueueHandle<Self>,
            ) {}
        })+
    };
}
#[cfg(all(any(test, feature = "native-file-dialog"), target_os = "linux"))]
pub(in crate::platform::wayland) use noop_wayland_dispatch;

/// Liveness flag for a per-display foreign Wayland queue (`Rc<Cell<bool>>` vs `Arc<AtomicBool>`).
pub(in crate::platform::wayland) trait DeadFlag: Clone {
    fn new_alive() -> Self;
    fn is_set(&self) -> bool;
    fn set_dead(&self);
}

impl DeadFlag for Rc<Cell<bool>> {
    fn new_alive() -> Self { Self::new(Cell::new(false)) }
    fn is_set(&self) -> bool { self.get() }
    fn set_dead(&self) { self.set(true); }
}

impl DeadFlag for Arc<AtomicBool> {
    fn new_alive() -> Self { Self::new(AtomicBool::new(false)) }
    fn is_set(&self) -> bool { self.load(Ordering::Acquire) }
    fn set_dead(&self) { self.store(true, Ordering::Release); }
}

/// Shared foreign-display `Connection`, `GlobalList`, `EventQueue`, and dead-display teardown.
pub(in crate::platform::wayland) struct ForeignQueue<S, D: DeadFlag> {
    pub(in crate::platform::wayland) conn: Connection,
    pub(in crate::platform::wayland) globals: Option<GlobalList>,
    pub(in crate::platform::wayland) queue: EventQueue<S>,
    pub(in crate::platform::wayland) state: S,
    pub(in crate::platform::wayland) dead: D,
}

impl<S, D: DeadFlag> ForeignQueue<S, D> {
    pub(in crate::platform::wayland) fn new(
        conn: Connection, globals: Option<GlobalList>, queue: EventQueue<S>, state: S,
    ) -> Self {
        Self { conn, globals, queue, state, dead: D::new_alive() }
    }

    pub(in crate::platform::wayland) fn is_dead(&self) -> bool {
        self.dead.is_set() || crate::platform::wayland::foreign_connection_is_dead(&self.conn)
    }

    pub(in crate::platform::wayland) fn mark_dead(&self) { self.dead.set_dead(); }

    pub(in crate::platform::wayland) fn check_alive(&self) -> bool {
        if self.is_dead() { self.mark_dead(); false } else { true }
    }

    pub(in crate::platform::wayland) fn drain(&mut self) -> bool {
        if drain_queue(&mut self.queue, &mut self.state) { true } else { self.mark_dead(); false }
    }

    pub(in crate::platform::wayland) fn flush_checked(&mut self) {
        if self.queue.flush().is_err() && crate::platform::wayland::foreign_connection_is_dead(&self.conn) {
            self.mark_dead();
        }
    }

    pub(in crate::platform::wayland) fn teardown(&mut self, destroy_bound: impl FnOnce(&mut S)) {
        if self.is_dead() {
            self.mark_dead();
            crate::platform::wayland::forget_foreign_connection(&self.conn);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        destroy_bound(&mut self.state);
        if let Some(globals) = self.globals.take() {
            destroy_globals(&self.conn, globals);
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }
}

pub(in crate::platform::wayland) enum ForeignSlot<C> {
    Unavailable,
    Live(Box<C>),
}

pub(in crate::platform::wayland) fn take_tls_map<K, V>(
    slot: &'static LocalKey<RefCell<FxHashMap<K, V>>>,
) -> FxHashMap<K, V> {
    slot.try_with(|cell| cell.try_borrow_mut().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default())
        .unwrap_or_default()
}

pub(in crate::platform::wayland) fn mark_slot_dead<C>(
    slot: &'static LocalKey<RefCell<FxHashMap<usize, ForeignSlot<C>>>>,
    display_ptr: usize,
    mark: impl FnOnce(&C),
) {
    slot.try_with(|c| {
        if let Ok(c) = c.try_borrow() && let Some(ForeignSlot::Live(ctrl)) = c.get(&display_ptr) {
            mark(ctrl);
        }
    }).ok();
}

#[cfg(test)]
pub(in crate::platform::wayland) fn has_slot<C>(
    slot: &'static LocalKey<RefCell<FxHashMap<usize, ForeignSlot<C>>>>, display_ptr: usize,
) -> bool {
    slot.try_with(|c| c.borrow().contains_key(&display_ptr)).unwrap_or(false)
}

#[cfg(test)]
pub(in crate::platform::wayland) fn is_slot_dead<C>(
    slot: &'static LocalKey<RefCell<FxHashMap<usize, ForeignSlot<C>>>>,
    display_ptr: usize,
    is_dead: impl FnOnce(&C) -> bool,
) -> bool {
    slot.try_with(|c| matches!(c.borrow().get(&display_ptr), Some(ForeignSlot::Live(ctrl)) if is_dead(ctrl)))
        .unwrap_or(false)
}

/// Maximum time we wait on `wl_display.sync` to observe an immediate `zxdg_imported_v2.destroyed`.
const SYNC_TIMEOUT: Duration = Duration::from_millis(250);

thread_local! {
    /// One cached `zxdg_importer_v2` / `xdg_wm_dialog_v1` controller per `wl_display` pointer on
    /// the UI thread, torn down in `shutdown` strictly before winit closes the display.
    static CONTROLLERS: RefCell<FxHashMap<usize, ForeignSlot<DisplayTransient>>> = RefCell::new(FxHashMap::default());
}

#[derive(Default)]
struct QueueState {
    destroyed: FxHashSet<ObjectId>,
    done_callbacks: FxHashSet<ObjectId>,
}

noop_wayland_dispatch!(
    QueueState => (WlRegistry, GlobalListContents), (ZxdgImporterV2, ()), (XdgWmDialogV1, ()), (XdgDialogV1, ()),
);

impl Dispatch<WlCallback, ()> for QueueState {
    fn event(state: &mut Self, proxy: &WlCallback, event: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.done_callbacks.insert(proxy.id());
        }
    }
}

impl Dispatch<ZxdgImportedV2, ()> for QueueState {
    fn event(state: &mut Self, proxy: &ZxdgImportedV2, event: zxdg_imported_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if matches!(event, zxdg_imported_v2::Event::Destroyed) {
            state.destroyed.insert(proxy.id());
        }
    }
}

/// Shared per-display `zxdg_importer_v2` + `xdg_wm_dialog_v1` controller reused across windows
/// and recreate cycles.
struct DisplayTransient {
    fq: ForeignQueue<QueueState, Arc<AtomicBool>>,
    importer: Option<ZxdgImporterV2>,
    wm_dialog: Option<XdgWmDialogV1>,
}

impl DisplayTransient {
    #[allow(unsafe_code)]
    fn open(display_ptr: *mut c_void) -> ForeignSlot<Self> {
        // SAFETY: winit owns this `wl_display` for the event loop, which outlives every window,
        // and `shutdown` drops every controller before winit closes it.
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        let Ok((globals, mut queue)) = registry_queue_init::<QueueState>(&conn) else {
            return ForeignSlot::Unavailable;
        };
        let importer = globals.bind::<ZxdgImporterV2, _, _>(&queue.handle(), 1..=1, ()).ok();
        let wm_dialog = globals.bind::<XdgWmDialogV1, _, _>(&queue.handle(), 1..=1, ()).ok();
        let globals = if importer.is_none() && wm_dialog.is_none() {
            destroy_globals(&conn, globals);
            None
        } else {
            Some(globals)
        };
        let mut state = QueueState::default();
        let _ = drain_queue(&mut queue, &mut state);
        queue.flush().ok();
        ForeignSlot::Live(Box::new(Self {
            fq: ForeignQueue::new(conn, globals, queue, state),
            importer,
            wm_dialog,
        }))
    }

    #[allow(unsafe_code)]
    fn wrap_surface(&self, surface_ptr: NonNull<c_void>) -> Option<WlSurface> {
        // SAFETY: `surface_ptr` is the live `wl_surface` winit created for this window and is
        // borrowed strictly within this synchronous UI-thread call.
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface_ptr.as_ptr().cast()) }.ok()?;
        WlSurface::from_id(&self.fq.conn, id).ok()
    }

    #[allow(unsafe_code)]
    fn wrap_toplevel(&self, toplevel_ptr: NonNull<c_void>) -> Option<XdgToplevel> {
        // SAFETY: `toplevel_ptr` is the live `xdg_toplevel` winit created for this window and is
        // borrowed strictly within this synchronous UI-thread call.
        let id = unsafe { ObjectId::from_ptr(XdgToplevel::interface(), toplevel_ptr.as_ptr().cast()) }.ok()?;
        XdgToplevel::from_id(&self.fq.conn, id).ok()
    }

    #[allow(unsafe_code)]
    fn sync_roundtrip(&mut self, timeout: Duration) -> SyncResult {
        if !self.fq.check_alive() {
            return SyncResult::Failed;
        }
        let callback = self.fq.conn.display().sync(&self.fq.queue.handle(), ());
        let cb_id = callback.id();
        self.fq.state.done_callbacks.remove(&cb_id);
        let deadline = crate::time::now() + timeout;

        let result = loop {
            if !drain_queue(&mut self.fq.queue, &mut self.fq.state) {
                break SyncResult::Failed;
            }
            if self.fq.state.done_callbacks.remove(&cb_id) {
                break SyncResult::Done;
            }
            let want_write = match self.fq.queue.flush() {
                Ok(()) => false,
                Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => true,
                Err(_) => break SyncResult::Failed,
            };
            if self.fq.conn.backend().last_error().is_some() {
                break SyncResult::Failed;
            }
            let Some(guard) = self.fq.queue.prepare_read() else { continue };
            let Some(remaining) = deadline.checked_duration_since(crate::time::now()) else {
                drop(guard);
                break SyncResult::TimedOut;
            };
            let wait_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            let events = libc::POLLIN | if want_write { libc::POLLOUT } else { 0 };
            let mut pfd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events, revents: 0 };
            // SAFETY: `pfd.fd` is the live display socket borrowed by `guard`.
            let ret = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                drop(guard);
                if err.kind() == ErrorKind::Interrupted { continue; }
                break SyncResult::Failed;
            }
            if ret == 0 {
                drop(guard);
                break SyncResult::TimedOut;
            }
            if pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(err))
                        if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                    Err(_) => break SyncResult::Failed,
                }
            } else {
                drop(guard);
            }
        };

        if result != SyncResult::Done {
            if !self.fq.check_alive() || !self.fq.drain() {
                return result;
            }
            if !self.fq.state.done_callbacks.remove(&cb_id) {
                self.fq.conn.backend().destroy_object(&cb_id).ok();
            }
            if !self.fq.drain() {
                return result;
            }
            self.fq.flush_checked();
        }
        result
    }

    fn set_modal(&mut self, child_toplevel: Option<NonNull<c_void>>) -> Option<XdgDialogV1> {
        if !self.fq.check_alive() { return None; }
        let wm_dialog = self.wm_dialog.as_ref()?;
        let toplevel = self.wrap_toplevel(child_toplevel?)?;
        let dialog = wm_dialog.get_xdg_dialog(&toplevel, &self.fq.queue.handle(), ());
        dialog.set_modal();
        self.fq.flush_checked();
        Some(dialog)
    }

    fn destroy_proxies(&mut self, dialog: Option<XdgDialogV1>, imported: Option<ZxdgImportedV2>) {
        if !self.fq.check_alive() { return; }
        if let Some(dialog) = dialog { dialog.destroy(); }
        if let Some(imported) = imported {
            let id = imported.id();
            self.fq.state.destroyed.remove(&id);
            imported.destroy();
            if !self.fq.drain() { return; }
            self.fq.state.destroyed.remove(&id);
        } else if !self.fq.drain() {
            return;
        }
        self.fq.flush_checked();
    }
}

impl Drop for DisplayTransient {
    fn drop(&mut self) {
        let (wm_dialog, importer) = (&mut self.wm_dialog, &mut self.importer);
        self.fq.teardown(|state| {
            state.destroyed.clear();
            state.done_callbacks.clear();
            if let Some(dialog_mgr) = wm_dialog.take() { dialog_mgr.destroy(); }
            if let Some(importer) = importer.take() { importer.destroy(); }
        });
    }
}

/// Keeps a Wayland window's `zxdg_imported_v2` and `xdg_dialog_v1` proxies alive for the
/// window's lifetime and destroys them strictly before the window's `xdg_toplevel` and
/// `wl_surface` drop.
pub(crate) struct TransientGuard {
    display_ptr: usize,
    dead: Arc<AtomicBool>,
    dialog: Option<XdgDialogV1>,
    imported: Option<ZxdgImportedV2>,
}

impl Drop for TransientGuard {
    fn drop(&mut self) {
        let (mut dialog, mut imported) = (self.dialog.take(), self.imported.take());
        if (dialog.is_none() && imported.is_none()) || self.dead.load(Ordering::Acquire) {
            return;
        }
        CONTROLLERS.try_with(|controllers| {
            if let Ok(mut controllers) = controllers.try_borrow_mut()
                && let Some(ForeignSlot::Live(controller)) = controllers.get_mut(&self.display_ptr)
            {
                controller.destroy_proxies(dialog.take(), imported.take());
            }
        }).ok();
        if self.dead.load(Ordering::Acquire) { return; }
        if let Some(dialog) = dialog { dialog.destroy(); }
        if let Some(imported) = imported { imported.destroy(); }
    }
}

pub(in crate::platform::wayland) enum RawParent<'a> {
    Foreign(&'a str),
    Toplevel(NonNull<c_void>),
}

fn register_teardown() {
    crate::platform::wayland::teardown::register_display_dead_hook(
        crate::platform::wayland::teardown::DisplayDeadSlot::Transient,
        mark_display_dead,
    );
    crate::platform::wayland::teardown::register_shutdown_hook(
        crate::platform::wayland::teardown::ShutdownSlot::Transient,
        shutdown,
    );
}

fn with_live_controller(
    display_ptr: usize,
    raw_display: *mut c_void,
    f: impl FnOnce(&mut DisplayTransient) -> (Option<TransientGuard>, TransientOutcome),
) -> (Option<TransientGuard>, TransientOutcome) {
    CONTROLLERS.with(|controllers| {
        let mut controllers = controllers.borrow_mut();
        let ForeignSlot::Live(controller) = controllers
            .entry(display_ptr)
            .or_insert_with(|| {
                register_teardown();
                DisplayTransient::open(raw_display)
            })
        else {
            return (None, TransientOutcome::Unsupported);
        };
        if !controller.fq.check_alive() {
            return (None, TransientOutcome::Unsupported);
        }
        f(controller)
    })
}

pub(in crate::platform::wayland) fn attach_raw(
    display: RawDisplayHandle,
    child_window: RawWindowHandle,
    child_toplevel: Option<NonNull<c_void>>,
    parent: RawParent<'_>,
    modal: bool,
) -> (Option<TransientGuard>, TransientOutcome) {
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(child_surface)) =
        (display, child_window)
    else {
        return (None, TransientOutcome::Unsupported);
    };
    let raw_display = display.display.as_ptr().cast();
    let display_ptr = raw_display as usize;

    match parent {
        RawParent::Foreign(handle) => {
            let Ok(handle) = validate_foreign_handle(handle) else {
                return (None, TransientOutcome::ParentGone);
            };
            with_live_controller(display_ptr, raw_display, |controller| {
                let (Some(importer), Some(surface)) = (
                    controller.importer.as_ref(),
                    controller.wrap_surface(child_surface.surface),
                ) else {
                    return (None, TransientOutcome::Unsupported);
                };
                let imported = importer.import_toplevel(handle.to_owned(), &controller.fq.queue.handle(), ());
                let imported_id = imported.id();
                controller.fq.state.destroyed.remove(&imported_id);
                imported.set_parent_of(&surface);
                let sync = controller.sync_roundtrip(SYNC_TIMEOUT);
                let destroyed = controller.fq.state.destroyed.remove(&imported_id);
                let outcome = classify_foreign_import(destroyed, sync);
                if outcome != TransientOutcome::Applied {
                    controller.destroy_proxies(None, Some(imported));
                    return (None, outcome);
                }
                let dialog = modal.then(|| controller.set_modal(child_toplevel)).flatten();
                (
                    Some(TransientGuard {
                        display_ptr,
                        dead: Arc::clone(&controller.fq.dead),
                        dialog,
                        imported: Some(imported),
                    }),
                    TransientOutcome::Applied,
                )
            })
        }
        RawParent::Toplevel(parent_toplevel) => {
            let Some(child_toplevel_ptr) = child_toplevel else {
                return (None, TransientOutcome::Unsupported);
            };
            if child_toplevel_ptr == parent_toplevel {
                return (None, TransientOutcome::ParentGone);
            }
            with_live_controller(display_ptr, raw_display, |controller| {
                let (Some(child), Some(parent)) = (
                    controller.wrap_toplevel(child_toplevel_ptr),
                    controller.wrap_toplevel(parent_toplevel),
                ) else {
                    return (None, TransientOutcome::Unsupported);
                };
                child.set_parent(Some(&parent));
                let dialog = modal.then(|| controller.set_modal(Some(child_toplevel_ptr))).flatten();
                controller.fq.flush_checked();
                let guard = dialog.map(|dialog| TransientGuard {
                    display_ptr,
                    dead: Arc::clone(&controller.fq.dead),
                    dialog: Some(dialog),
                    imported: None,
                });
                (guard, TransientOutcome::Applied)
            })
        }
    }
}

/// Attaches a newly created Wayland `window` to `parent` (and optionally marks it modal) before
/// its first buffer commit.
pub(crate) fn attach(
    window: &Window,
    parent: &TransientParent,
    modal: bool,
) -> (Option<TransientGuard>, TransientOutcome) {
    let (Some(display_ptr), Some(surface_ptr)) =
        (window.wayland_display_ptr(), window.wayland_surface_ptr())
    else {
        return (None, TransientOutcome::Unsupported);
    };
    let display = RawDisplayHandle::Wayland(raw_window_handle::WaylandDisplayHandle::new(display_ptr));
    let child_handle = RawWindowHandle::Wayland(raw_window_handle::WaylandWindowHandle::new(surface_ptr));
    let child_toplevel = window.xdg_toplevel();
    match parent {
        TransientParent::WaylandXdgForeign(handle) => {
            attach_raw(display, child_handle, child_toplevel, RawParent::Foreign(handle), modal)
        }
        TransientParent::X11Window(_) => (None, TransientOutcome::Unsupported),
        TransientParent::Window(parent_handle) => {
            let Some(parent_window) = parent_handle.native_window() else {
                return (None, TransientOutcome::ParentGone);
            };
            if parent_window.wayland_display_ptr() != Some(display_ptr) {
                return (None, TransientOutcome::Unsupported);
            }
            // Same-app non-modal parenting executes directly on `rune-window`'s primary
            // `xdg_toplevel` with zero foreign connections and zero `ObjectId::from_ptr`.
            if !modal {
                return if window.set_wayland_parent(Some(&parent_window)) {
                    (None, TransientOutcome::Applied)
                } else {
                    (None, TransientOutcome::ParentGone)
                };
            }
            let Some(parent_toplevel) = parent_window.xdg_toplevel() else {
                return (None, TransientOutcome::Unsupported);
            };
            attach_raw(display, child_handle, child_toplevel, RawParent::Toplevel(parent_toplevel), modal)
        }
    }
}

/// Marks the cached transient controller for `display_ptr` dead so `Drop` and surviving
/// [`TransientGuard`]s skip `libwayland-client` teardown after a fatal display error or once winit
/// has closed `wl_display`.
pub(crate) fn mark_display_dead(display_ptr: usize) {
    mark_slot_dead(&CONTROLLERS, display_ptr, |c| c.fq.mark_dead());
}

/// Drops every cached per-display `zxdg_importer_v2` / `xdg_wm_dialog_v1` controller strictly
/// before winit closes `wl_display`.
pub(crate) fn shutdown() {
    drop(take_tls_map(&CONTROLLERS));
}

#[cfg(test)]
pub(crate) fn has_controller(display_ptr: usize) -> bool {
    has_slot(&CONTROLLERS, display_ptr)
}

#[cfg(test)]
pub(crate) fn is_display_dead(display_ptr: usize) -> bool {
    is_slot_dead(&CONTROLLERS, display_ptr, |c| c.fq.is_dead())
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
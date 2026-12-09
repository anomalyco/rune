//! Wayland wire backend for `platform/wayland/transient`: one shared `zxdg_importer_v2` and
//! `xdg_wm_dialog_v1` binding per `wl_display` on a private event queue, plus per-window
//! [`TransientGuard`]s dropped strictly before the window's `xdg_toplevel` and `wl_surface`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId, WaylandError};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1;
use wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1;
use wayland_protocols::xdg::foreign::zv2::client::zxdg_imported_v2::{self, ZxdgImportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2;
use wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel;
use winit::platform::wayland::WindowExtWayland;
use winit::window::Window;

use super::{SyncResult, classify_foreign_import, validate_foreign_handle};
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::drop::watch::destroy_globals;
use crate::window::spec::{TransientOutcome, TransientParent};

/// Maximum time we wait on `wl_display.sync` to observe an immediate `zxdg_imported_v2.destroyed`.
const SYNC_TIMEOUT: Duration = Duration::from_millis(250);

thread_local! {
    /// One cached `zxdg_importer_v2` / `xdg_wm_dialog_v1` controller per `wl_display` pointer on
    /// the UI thread, torn down in `shutdown` strictly before winit closes the display.
    static CONTROLLERS: RefCell<HashMap<usize, DisplaySlot>> = RefCell::new(HashMap::new());
}

enum DisplaySlot {
    Failed,
    Live(Box<DisplayTransient>),
}

#[derive(Default)]
struct QueueState {
    destroyed: HashSet<ObjectId>,
    done_callbacks: HashSet<ObjectId>,
}

impl Dispatch<WlRegistry, GlobalListContents> for QueueState {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlCallback, ()> for QueueState {
    fn event(
        state: &mut Self,
        proxy: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.done_callbacks.insert(proxy.id());
        }
    }
}

impl Dispatch<ZxdgImporterV2, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &ZxdgImporterV2,
        _: <ZxdgImporterV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgImportedV2, ()> for QueueState {
    fn event(
        state: &mut Self,
        proxy: &ZxdgImportedV2,
        event: zxdg_imported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, zxdg_imported_v2::Event::Destroyed) {
            state.destroyed.insert(proxy.id());
        }
    }
}

impl Dispatch<XdgWmDialogV1, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &XdgWmDialogV1,
        _: <XdgWmDialogV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgDialogV1, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &XdgDialogV1,
        _: <XdgDialogV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Shared per-display `zxdg_importer_v2` + `xdg_wm_dialog_v1` controller reused across windows
/// and recreate cycles.
struct DisplayTransient {
    conn: Connection,
    globals: Option<GlobalList>,
    queue: EventQueue<QueueState>,
    state: QueueState,
    importer: Option<ZxdgImporterV2>,
    wm_dialog: Option<XdgWmDialogV1>,
    dead: Arc<AtomicBool>,
}

impl DisplayTransient {
    #[allow(unsafe_code)]
    fn open(display_ptr: *mut c_void) -> DisplaySlot {
        // SAFETY: winit owns this `wl_display` for the event loop, which outlives every window,
        // and `shutdown` drops every controller before winit closes it.
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        let Ok((globals, mut queue)) = registry_queue_init::<QueueState>(&conn) else {
            return DisplaySlot::Failed;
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
        DisplaySlot::Live(Box::new(Self {
            conn,
            globals,
            queue,
            state,
            importer,
            wm_dialog,
            dead: Arc::new(AtomicBool::new(false)),
        }))
    }

    fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Acquire)
            || crate::platform::wayland::foreign_connection_is_dead(&self.conn)
    }

    fn mark_dead(&self) {
        self.dead.store(true, Ordering::Release);
    }

    #[allow(unsafe_code)]
    fn wrap_surface(&self, surface_ptr: NonNull<c_void>) -> Option<WlSurface> {
        // SAFETY: `surface_ptr` is the live `wl_surface` winit created for this window and is
        // borrowed strictly within this synchronous UI-thread call.
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface_ptr.as_ptr().cast()) }.ok()?;
        WlSurface::from_id(&self.conn, id).ok()
    }

    #[allow(unsafe_code)]
    fn wrap_toplevel(&self, toplevel_ptr: NonNull<c_void>) -> Option<XdgToplevel> {
        // SAFETY: `toplevel_ptr` is the live `xdg_toplevel` winit created for this window and is
        // borrowed strictly within this synchronous UI-thread call.
        let id = unsafe { ObjectId::from_ptr(XdgToplevel::interface(), toplevel_ptr.as_ptr().cast()) }.ok()?;
        XdgToplevel::from_id(&self.conn, id).ok()
    }

    #[allow(unsafe_code)]
    fn sync_roundtrip(&mut self, timeout: Duration) -> SyncResult {
        if self.is_dead() {
            self.mark_dead();
            return SyncResult::Failed;
        }
        let callback = self.conn.display().sync(&self.queue.handle(), ());
        let cb_id = callback.id();
        self.state.done_callbacks.remove(&cb_id);
        let deadline = crate::time::now() + timeout;

        let result = loop {
            if !drain_queue(&mut self.queue, &mut self.state) {
                break SyncResult::Failed;
            }
            if self.state.done_callbacks.remove(&cb_id) {
                break SyncResult::Done;
            }
            let want_write = match self.queue.flush() {
                Ok(()) => false,
                Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => true,
                Err(_) => break SyncResult::Failed,
            };
            if self.conn.backend().last_error().is_some() {
                break SyncResult::Failed;
            }
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let Some(remaining) = deadline.checked_duration_since(crate::time::now()) else {
                drop(guard);
                break SyncResult::TimedOut;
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
            if self.is_dead() {
                self.mark_dead();
                return result;
            }
            if !drain_queue(&mut self.queue, &mut self.state) {
                self.mark_dead();
                return result;
            }
            if !self.state.done_callbacks.remove(&cb_id) {
                self.conn.backend().destroy_object(&cb_id).ok();
            }
            if !drain_queue(&mut self.queue, &mut self.state) {
                self.mark_dead();
                return result;
            }
            if self.queue.flush().is_err()
                && crate::platform::wayland::foreign_connection_is_dead(&self.conn)
            {
                self.mark_dead();
            }
        }
        result
    }

    fn set_modal(&mut self, child_toplevel: Option<NonNull<c_void>>) -> Option<XdgDialogV1> {
        if self.is_dead() {
            self.mark_dead();
            return None;
        }
        let wm_dialog = self.wm_dialog.as_ref()?;
        let toplevel_ptr = child_toplevel?;
        let toplevel = self.wrap_toplevel(toplevel_ptr)?;
        let dialog = wm_dialog.get_xdg_dialog(&toplevel, &self.queue.handle(), ());
        dialog.set_modal();
        if self.queue.flush().is_err()
            && crate::platform::wayland::foreign_connection_is_dead(&self.conn)
        {
            self.mark_dead();
        }
        Some(dialog)
    }

    fn destroy_proxies(
        &mut self,
        dialog: Option<XdgDialogV1>,
        imported: Option<ZxdgImportedV2>,
    ) {
        if self.is_dead() {
            self.mark_dead();
            return;
        }
        if let Some(dialog) = dialog {
            dialog.destroy();
        }
        if let Some(imported) = imported {
            let id = imported.id();
            self.state.destroyed.remove(&id);
            imported.destroy();
            if !drain_queue(&mut self.queue, &mut self.state) {
                self.mark_dead();
                return;
            }
            self.state.destroyed.remove(&id);
        } else if !drain_queue(&mut self.queue, &mut self.state) {
            self.mark_dead();
            return;
        }
        if self.queue.flush().is_err()
            && crate::platform::wayland::foreign_connection_is_dead(&self.conn)
        {
            self.mark_dead();
        }
    }
}

impl Drop for DisplayTransient {
    fn drop(&mut self) {
        if self.is_dead() {
            self.mark_dead();
            crate::platform::wayland::forget_foreign_connection(&self.conn);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.state.destroyed.clear();
        self.state.done_callbacks.clear();
        if let Some(dialog_mgr) = self.wm_dialog.take() {
            dialog_mgr.destroy();
        }
        if let Some(importer) = self.importer.take() {
            importer.destroy();
        }
        if let Some(globals) = self.globals.take() {
            destroy_globals(&self.conn, globals);
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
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
        let mut dialog = self.dialog.take();
        let mut imported = self.imported.take();
        if (dialog.is_none() && imported.is_none()) || self.dead.load(Ordering::Acquire) {
            return;
        }
        CONTROLLERS
            .try_with(|controllers| {
                if let Ok(mut controllers) = controllers.try_borrow_mut()
                    && let Some(DisplaySlot::Live(controller)) = controllers.get_mut(&self.display_ptr)
                {
                    controller.destroy_proxies(dialog.take(), imported.take());
                }
            })
            .ok();
        if self.dead.load(Ordering::Acquire) {
            return;
        }
        if let Some(dialog) = dialog {
            dialog.destroy();
        }
        if let Some(imported) = imported {
            imported.destroy();
        }
    }
}

pub(in crate::platform::wayland) enum RawParent<'a> {
    Foreign(&'a str),
    Toplevel(NonNull<c_void>),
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
    let display_ptr = display.display.as_ptr() as usize;

    match parent {
        RawParent::Foreign(handle) => {
            let Ok(handle) = validate_foreign_handle(handle) else {
                return (None, TransientOutcome::ParentGone);
            };
            CONTROLLERS.with(|controllers| {
                let mut controllers = controllers.borrow_mut();
                let slot = controllers
                    .entry(display_ptr)
                    .or_insert_with(|| DisplayTransient::open(display.display.as_ptr().cast()));
                let DisplaySlot::Live(controller) = slot else {
                    return (None, TransientOutcome::Unsupported);
                };
                if controller.is_dead() {
                    controller.mark_dead();
                    return (None, TransientOutcome::Unsupported);
                }
                let Some(importer) = controller.importer.as_ref() else {
                    return (None, TransientOutcome::Unsupported);
                };
                let Some(surface) = controller.wrap_surface(child_surface.surface) else {
                    return (None, TransientOutcome::Unsupported);
                };
                let imported = importer.import_toplevel(handle.to_owned(), &controller.queue.handle(), ());
                let imported_id = imported.id();
                controller.state.destroyed.remove(&imported_id);
                imported.set_parent_of(&surface);
                let sync = controller.sync_roundtrip(SYNC_TIMEOUT);
                let destroyed = controller.state.destroyed.remove(&imported_id);
                let outcome = classify_foreign_import(destroyed, sync);
                if outcome != TransientOutcome::Applied {
                    controller.destroy_proxies(None, Some(imported));
                    return (None, outcome);
                }
                let dialog = if modal {
                    controller.set_modal(child_toplevel)
                } else {
                    None
                };
                (
                    Some(TransientGuard {
                        display_ptr,
                        dead: Arc::clone(&controller.dead),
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
            CONTROLLERS.with(|controllers| {
                let mut controllers = controllers.borrow_mut();
                let slot = controllers
                    .entry(display_ptr)
                    .or_insert_with(|| DisplayTransient::open(display.display.as_ptr().cast()));
                let DisplaySlot::Live(controller) = slot else {
                    return (None, TransientOutcome::Unsupported);
                };
                if controller.is_dead() {
                    controller.mark_dead();
                    return (None, TransientOutcome::Unsupported);
                }
                let (Some(child), Some(parent)) = (
                    controller.wrap_toplevel(child_toplevel_ptr),
                    controller.wrap_toplevel(parent_toplevel),
                ) else {
                    return (None, TransientOutcome::Unsupported);
                };
                child.set_parent(Some(&parent));
                let dialog = if modal {
                    controller.set_modal(Some(child_toplevel_ptr))
                } else {
                    None
                };
                if controller.queue.flush().is_err()
                    && crate::platform::wayland::foreign_connection_is_dead(&controller.conn)
                {
                    controller.mark_dead();
                }
                let guard = dialog.map(|dialog| TransientGuard {
                    display_ptr,
                    dead: Arc::clone(&controller.dead),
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
    let (Ok(display), Ok(child_handle)) = (window.display_handle(), window.window_handle()) else {
        return (None, TransientOutcome::Unsupported);
    };
    let child_toplevel = window.xdg_toplevel();
    match parent {
        TransientParent::WaylandXdgForeign(handle) => {
            attach_raw(display.as_raw(), child_handle.as_raw(), child_toplevel, RawParent::Foreign(handle), modal)
        }
        TransientParent::X11Window(_) => (None, TransientOutcome::Unsupported),
        TransientParent::Window(parent_handle) => {
            let Some(parent_window) = parent_handle.native_window() else {
                return (None, TransientOutcome::ParentGone);
            };
            let Ok(parent_display) = parent_window.display_handle() else {
                return (None, TransientOutcome::Unsupported);
            };
            if parent_display.as_raw() != display.as_raw() {
                return (None, TransientOutcome::Unsupported);
            }
            let Some(parent_toplevel) = parent_window.xdg_toplevel() else {
                return (None, TransientOutcome::Unsupported);
            };
            attach_raw(
                display.as_raw(),
                child_handle.as_raw(),
                child_toplevel,
                RawParent::Toplevel(parent_toplevel),
                modal,
            )
        }
    }
}

/// Marks the cached transient controller for `display_ptr` dead so `Drop` and surviving
/// [`TransientGuard`]s skip `libwayland-client` teardown after a fatal display error or once winit
/// has closed `wl_display`.
pub(crate) fn mark_display_dead(display_ptr: usize) {
    CONTROLLERS
        .try_with(|controllers| {
            if let Ok(controllers) = controllers.try_borrow()
                && let Some(DisplaySlot::Live(controller)) = controllers.get(&display_ptr)
            {
                controller.mark_dead();
            }
        })
        .ok();
}

/// Drops every cached per-display `zxdg_importer_v2` / `xdg_wm_dialog_v1` controller strictly
/// before winit closes `wl_display`.
pub(crate) fn shutdown() {
    let controllers = CONTROLLERS
        .try_with(|controllers| {
            controllers
                .try_borrow_mut()
                .map(|mut map| std::mem::take(&mut *map))
                .unwrap_or_default()
        })
        .unwrap_or_default();
    drop(controllers);
}

#[cfg(test)]
pub(crate) fn has_controller(display_ptr: usize) -> bool {
    CONTROLLERS
        .try_with(|controllers| controllers.borrow().contains_key(&display_ptr))
        .unwrap_or(false)
}

#[cfg(test)]
pub(crate) fn is_display_dead(display_ptr: usize) -> bool {
    CONTROLLERS
        .try_with(|controllers| {
            matches!(
                controllers.borrow().get(&display_ptr),
                Some(DisplaySlot::Live(controller)) if controller.is_dead()
            )
        })
        .unwrap_or(false)
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;

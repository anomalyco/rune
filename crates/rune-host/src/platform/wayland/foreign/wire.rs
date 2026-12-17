//! The `zxdg_exporter_v2` wire for `platform/wayland/foreign`: one shared exporter per
//! `wl_display` and one export per shown Wayland window on winit's `wl_display`, on a shared
//! private event queue. Each `handle` event lands in that queue whenever winit reads the socket
//! and routes by `zxdg_exported_v2` object ID; `parent` drains it without reading, so nothing
//! blocks after the display's single initial bind.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
use std::rc::Rc;

use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};
use rune_core::fx::FxHashMap;
use rune_wayland::backend::{Backend, ObjectId};
use rune_wayland::globals::{GlobalListContents, registry_queue_init};
use rune_wayland::protocol::wl_registry::WlRegistry;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_wayland::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
use rune_wayland::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;
use winit::window::Window;

use super::{Effect, Event, State, step};
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::drop::watch::destroy_globals;
use crate::platform::wayland::transient::wire::{
    ForeignQueue, ForeignSlot, noop_wayland_dispatch,
};

thread_local! {
    /// One shared `zxdg_exporter_v2` slot per `wl_display` pointer on the UI thread.
    #[doc(hidden)] pub static CONTROLLERS: RefCell<FxHashMap<usize, ForeignSlot<DisplayExporter>>> = RefCell::new(FxHashMap::default());
    /// Each Wayland window's export, by its `wl_surface` pointer, on the UI thread.
    #[doc(hidden)] pub static EXPORTS: RefCell<FxHashMap<usize, Export>> = RefCell::new(FxHashMap::default());
    /// The focused window's surface, whose handle a dialog's parent names.
    static FOCUSED: Cell<Option<usize>> = const { Cell::new(None) };
}

#[derive(Default)]
#[doc(hidden)] pub struct QueueState {
    #[doc(hidden)] pub handles: FxHashMap<ObjectId, String>,
}

noop_wayland_dispatch!(QueueState => (WlRegistry, GlobalListContents), (ZxdgExporterV2, ()));

impl Dispatch<ZxdgExportedV2, ()> for QueueState {
    fn event(state: &mut Self, proxy: &ZxdgExportedV2, event: zxdg_exported_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zxdg_exported_v2::Event::Handle { handle } = event && proxy.is_alive() {
            state.handles.insert(proxy.id(), handle);
        }
    }
}

/// Shared per-display `zxdg_exporter_v2` binding reused across all windows and hide/show cycles.
#[doc(hidden)] pub struct DisplayExporter {
    #[doc(hidden)] pub fq: ForeignQueue<QueueState, Rc<Cell<bool>>>,
    #[doc(hidden)] pub exporter: ZxdgExporterV2,
}

impl DisplayExporter {
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn open(display_ptr: *mut std::ffi::c_void) -> Option<ForeignSlot<Self>> {
        // SAFETY: winit owns this `wl_display` for the event loop, which outlives every window,
        // and `shutdown` drops every controller before winit closes it.
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<QueueState>(&conn).ok()?;
        let Ok(exporter) = globals.bind::<ZxdgExporterV2, _, _>(&queue.handle(), 1..=1, ()) else {
            destroy_globals(&conn, globals);
            let mut state = QueueState::default();
            let _ = drain_queue(&mut queue, &mut state);
            queue.flush().ok();
            return Some(ForeignSlot::Unavailable);
        };
        queue.flush().ok();
        Some(ForeignSlot::Live(Box::new(Self {
            fq: ForeignQueue::new(conn, Some(globals), queue, QueueState::default()),
            exporter,
        })))
    }

    #[doc(hidden)] pub fn export_toplevel(&mut self, surface: &WlSurface) -> Option<ZxdgExportedV2> {
        if !self.fq.check_alive() { return None; }
        let exported = self.exporter.export_toplevel(surface, &self.fq.queue.handle(), ());
        self.fq.state.handles.remove(&exported.id());
        self.fq.flush_checked();
        Some(exported)
    }

    fn destroy_exported(&mut self, exported: ZxdgExportedV2, flush: bool) {
        if !self.fq.check_alive() { return; }
        let id = exported.id();
        self.fq.state.handles.remove(&id);
        exported.destroy();
        if !self.fq.drain() { return; }
        self.fq.state.handles.remove(&id);
        if flush { self.fq.flush_checked(); }
    }

    fn take_handle(&mut self, id: &ObjectId) -> Option<String> {
        if !self.fq.check_alive() || !self.fq.drain() { return None; }
        self.fq.state.handles.remove(id)
    }
}

impl Drop for DisplayExporter {
    fn drop(&mut self) {
        let exporter = &self.exporter;
        self.fq.teardown(|state| {
            state.handles.clear();
            exporter.destroy();
        });
    }
}

/// One window's export: its state, display key, foreign `wl_surface`, and active export proxy.
#[doc(hidden)] pub struct Export {
    state: State,
    #[doc(hidden)] pub display_ptr: usize,
    #[doc(hidden)] pub dead: Option<Rc<Cell<bool>>>,
    #[doc(hidden)] pub surface: Option<WlSurface>,
    exported: Option<ZxdgExportedV2>,
}

impl Export {
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn new(display: WaylandDisplayHandle, handle: WaylandWindowHandle) -> Self {
        let display_ptr = display.display.as_ptr() as usize;
        let bound = CONTROLLERS.with(|controllers| {
            let mut controllers = controllers.borrow_mut();
            let slot = match controllers.entry(display_ptr) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let slot = DisplayExporter::open(display.display.as_ptr().cast())?;
                    entry.insert(slot)
                }
            };
            let ForeignSlot::Live(controller) = slot else {
                return None;
            };
            if !controller.fq.check_alive() { return None; }
            // SAFETY: the pointer is the live `wl_surface` winit made for this window, and the
            // export is dropped when the window hides (or in `shutdown`), before the surface goes.
            let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }.ok()?;
            let surface = WlSurface::from_id(&controller.fq.conn, id).ok()?;
            Some((surface, Rc::clone(&controller.fq.dead)))
        });
        let (surface, dead) = match bound {
            Some((surface, dead)) => (Some(surface), Some(dead)),
            None => (None, None),
        };
        Self { state: State::default(), display_ptr, dead, surface, exported: None }
    }

    fn is_dead(&self) -> bool {
        self.dead.as_ref().is_some_and(|dead| dead.get())
    }

    #[doc(hidden)] pub fn step(&mut self, event: Event) {
        let effects = step(&mut self.state, event);
        self.apply(effects);
    }

    fn apply(&mut self, effects: impl IntoIterator<Item = Effect>) {
        let mut iter = effects.into_iter().peekable();
        if iter.peek().is_none() { return; }
        if self.is_dead() {
            self.exported = None;
            return;
        }
        CONTROLLERS.with(|controllers| {
            let mut controllers = controllers.borrow_mut();
            let destroy_prev = |controllers: &mut FxHashMap<usize, ForeignSlot<DisplayExporter>>,
                                display_ptr: usize, dead: bool, prev: Option<ZxdgExportedV2>, flush: bool| {
                if let Some(exported) = prev {
                    if let Some(ForeignSlot::Live(c)) = controllers.get_mut(&display_ptr) {
                        c.destroy_exported(exported, flush);
                    } else if !dead {
                        exported.destroy();
                    }
                }
            };
            for effect in iter {
                match effect {
                    Effect::Export => {
                        destroy_prev(&mut controllers, self.display_ptr, self.is_dead(), self.exported.take(), false);
                        if let (Some(surface), Some(ForeignSlot::Live(c))) =
                            (self.surface.as_ref(), controllers.get_mut(&self.display_ptr))
                        {
                            self.exported = c.export_toplevel(surface);
                        }
                    }
                    Effect::Destroy => {
                        destroy_prev(&mut controllers, self.display_ptr, self.is_dead(), self.exported.take(), true);
                    }
                }
            }
        });
    }

    #[doc(hidden)] pub fn handle(&mut self) -> Option<String> {
        if self.is_dead() { return None; }
        let incoming = self.exported.as_ref().and_then(|exported| {
            let id = exported.id();
            CONTROLLERS.try_with(|controllers| {
                let mut controllers = controllers.borrow_mut();
                let ForeignSlot::Live(c) = controllers.get_mut(&self.display_ptr)? else { return None };
                c.take_handle(&id)
            }).ok().flatten()
        });
        if self.is_dead() { return None; }
        if let Some(handle) = incoming {
            self.step(Event::Handle(handle));
        }
        self.state.handle().map(str::to_owned)
    }
}

impl Drop for Export {
    fn drop(&mut self) {
        let Some(exported) = self.exported.take() else { return };
        if self.is_dead() { return; }
        let mut remaining = Some(exported);
        CONTROLLERS.try_with(|controllers| {
            if let Ok(mut controllers) = controllers.try_borrow_mut()
                && let Some(ForeignSlot::Live(c)) = controllers.get_mut(&self.display_ptr)
                && let Some(exported) = remaining.take()
            {
                c.destroy_exported(exported, false);
            }
        }).ok();
        if let Some(exported) = remaining && !self.is_dead() {
            exported.destroy();
        }
    }
}

fn register_teardown() {
    crate::platform::wayland::teardown::register_display_dead_hook(
        crate::platform::wayland::teardown::DisplayDeadSlot::Foreign,
        mark_display_dead,
    );
    crate::platform::wayland::teardown::register_shutdown_hook(
        crate::platform::wayland::teardown::ShutdownSlot::Foreign,
        shutdown,
    );
}

#[doc(hidden)] pub fn window_focus_raw(
    display: RawDisplayHandle,
    window: RawWindowHandle,
    focused: bool,
) {
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) = (display, window) else { return };
    let key = handle.surface.as_ptr() as usize;
    if !focused {
        FOCUSED.with(|f| if f.get() == Some(key) { f.set(None) });
        return;
    }
    register_teardown();
    FOCUSED.with(|f| f.set(Some(key)));
    EXPORTS.with(|exports| {
        let mut exports = exports.borrow_mut();
        let export = exports.entry(key).or_insert_with(|| Export::new(display, handle));
        let can_export = export.surface.is_some();
        export.step(Event::Focused { can_export });
    });
}

#[doc(hidden)] pub fn window_hidden_raw(window: RawWindowHandle) {
    let RawWindowHandle::Wayland(handle) = window else { return };
    let key = handle.surface.as_ptr() as usize;
    FOCUSED.with(|f| if f.get() == Some(key) { f.set(None) });
    let removed = EXPORTS.with(|exports| exports.borrow_mut().remove(&key));
    if let Some(mut export) = removed {
        export.step(Event::Hidden);
    }
}

/// A Wayland window gained or lost focus: a focused one exports, once, and names the parent.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub fn window_focus(window: &Window, focused: bool) {
    use winit::platform::wayland::WindowExtWayland;
    let (Some(display), Some(surface)) =
        (window.wayland_display_ptr(), window.wayland_surface_ptr())
    else {
        return;
    };
    window_focus_raw(
        RawDisplayHandle::Wayland(WaylandDisplayHandle::new(display)),
        RawWindowHandle::Wayland(WaylandWindowHandle::new(surface)),
        focused,
    );
}

/// A Wayland window is hiding or closing: its export goes with it.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub fn window_hidden(window: &Window) {
    use winit::platform::wayland::WindowExtWayland;
    let Some(surface) = window.wayland_surface_ptr() else { return };
    window_hidden_raw(RawWindowHandle::Wayland(WaylandWindowHandle::new(surface)));
}

/// The focused window's handle, for a portal dialog's `parent_window`.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub fn parent() -> Option<String> {
    let key = FOCUSED.try_with(Cell::get).ok().flatten()?;
    EXPORTS.try_with(|exports| exports.borrow_mut().get_mut(&key).and_then(Export::handle)).ok().flatten()
}

/// Marks the shared exporter for `display_ptr` dead so `Drop` and active exports skip
/// `libwayland-client` teardown after a fatal display error or once winit has closed `wl_display`.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub fn mark_display_dead(display_ptr: usize) {
    CONTROLLERS
        .try_with(|c| {
            let Ok(c) = c.try_borrow() else { return };
            if let Some(ForeignSlot::Live(ctrl)) = c.get(&display_ptr) {
                ctrl.fq.mark_dead();
            }
        })
        .ok();
}

/// Drops every export and shared exporter strictly before winit closes `wl_display`.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
#[doc(hidden)] pub fn shutdown() {
    FOCUSED.try_with(|f| f.set(None)).ok();
    drop(
        EXPORTS
            .try_with(|cell| {
                cell.try_borrow_mut().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default()
            })
            .unwrap_or_default(),
    );
    drop(
        CONTROLLERS
            .try_with(|cell| {
                cell.try_borrow_mut().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default()
            })
            .unwrap_or_default(),
    );
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn has_controller(display_ptr: usize) -> bool {
    CONTROLLERS.try_with(|c| c.borrow().contains_key(&display_ptr)).unwrap_or(false)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn is_display_dead(display_ptr: usize) -> bool {
    CONTROLLERS
        .try_with(|c| {
            matches!(c.borrow().get(&display_ptr), Some(ForeignSlot::Live(ctrl)) if ctrl.fq.is_dead())
        })
        .unwrap_or(false)
}

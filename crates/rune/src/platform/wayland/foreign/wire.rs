//! The `zxdg_exporter_v2` wire for `platform/wayland/foreign`: one export per shown Wayland
//! window on winit's `wl_display`, on its own event queue. Its `handle` event lands in that queue
//! whenever winit reads the socket; `parent` drains it without reading, so nothing blocks.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;
use winit::window::Window;

use super::{Effect, Event, State, step};
use crate::platform::wayland::drop::watch::destroy_globals;

thread_local! {
    /// Each Wayland window's export, by its `wl_surface` pointer, on the UI thread.
    static EXPORTS: RefCell<HashMap<usize, Export>> = RefCell::new(HashMap::new());
    /// The focused window's surface, whose handle a dialog's parent names.
    static FOCUSED: Cell<Option<usize>> = const { Cell::new(None) };
}

#[derive(Default)]
struct QueueState {
    handle: Option<String>,
}

impl Dispatch<WlRegistry, GlobalListContents> for QueueState {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZxdgExporterV2, ()> for QueueState {
    fn event(_: &mut Self, _: &ZxdgExporterV2, _: <ZxdgExporterV2 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZxdgExportedV2, ()> for QueueState {
    fn event(state: &mut Self, _: &ZxdgExportedV2, event: zxdg_exported_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zxdg_exported_v2::Event::Handle { handle } = event { state.handle = Some(handle); }
    }
}

/// The exporter bound for one window, and the export while it lasts.
struct Binding {
    conn: Connection,
    globals: Option<GlobalList>,
    queue: EventQueue<QueueState>,
    state: QueueState,
    exporter: ZxdgExporterV2,
    surface: WlSurface,
    exported: Option<ZxdgExportedV2>,
}

impl Binding {
    /// None when the compositor lacks `zxdg_exporter_v2` (or the window isn't Wayland).
    #[allow(unsafe_code)]
    fn new(window: &Window) -> Option<Binding> {
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) =
            (window.display_handle().ok()?.as_raw(), window.window_handle().ok()?.as_raw())
        else {
            return None;
        };
        // SAFETY: winit owns this `wl_display` for the event loop, which outlives every window, and
        // `shutdown` drops every binding before winit closes it.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<QueueState>(&conn).ok()?;
        let Ok(exporter) = globals.bind::<ZxdgExporterV2, _, _>(&queue.handle(), 1..=1, ()) else {
            destroy_globals(&conn, globals);
            queue.flush().ok();
            return None;
        };
        // SAFETY: the pointer is the live `wl_surface` winit made for this window, and the binding
        // is dropped when the window hides, before the surface goes.
        let surface = unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }
            .ok()
            .and_then(|id| WlSurface::from_id(&conn, id).ok());
        let Some(surface) = surface else {
            exporter.destroy();
            destroy_globals(&conn, globals);
            queue.flush().ok();
            return None;
        };
        Some(Binding { conn, globals: Some(globals), queue, state: QueueState::default(), exporter, surface, exported: None })
    }

    fn apply(&mut self, effects: impl IntoIterator<Item = Effect>) {
        for effect in effects {
            match effect {
                Effect::Export => {
                    self.state.handle = None;
                    self.exported = Some(self.exporter.export_toplevel(&self.surface, &self.queue.handle(), ()));
                }
                Effect::Destroy => {
                    if let Some(exported) = self.exported.take() { exported.destroy(); }
                }
            }
        }
        self.queue.flush().ok();
    }

    /// The handle, if the compositor's answer has been read off the socket by now.
    fn take_handle(&mut self) -> Option<String> {
        self.queue.dispatch_pending(&mut self.state).ok();
        self.state.handle.take()
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(exported) = self.exported.take() { exported.destroy(); }
        self.exporter.destroy();
        if let Some(globals) = self.globals.take() { destroy_globals(&self.conn, globals); }
        self.queue.flush().ok();
    }
}

/// One window's export: its state, and the binding when the compositor offers the protocol.
struct Export {
    state: State,
    binding: Option<Binding>,
}

impl Export {
    fn step(&mut self, event: Event) {
        let effects = step(&mut self.state, event);
        if let Some(binding) = self.binding.as_mut() { binding.apply(effects); }
    }

    fn handle(&mut self) -> Option<String> {
        if let Some(handle) = self.binding.as_mut().and_then(Binding::take_handle) {
            self.step(Event::Handle(handle));
        }
        self.state.handle().map(str::to_owned)
    }
}

fn surface_key(window: &Window) -> Option<usize> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Wayland(handle) => Some(handle.surface.as_ptr() as usize),
        _ => None,
    }
}

/// A Wayland window gained or lost focus: a focused one exports, once, and names the parent.
pub(crate) fn window_focus(window: &Window, focused: bool) {
    let Some(key) = surface_key(window) else { return };
    if !focused {
        FOCUSED.with(|f| if f.get() == Some(key) { f.set(None) });
        return;
    }
    FOCUSED.with(|f| f.set(Some(key)));
    EXPORTS.with(|exports| {
        let mut exports = exports.borrow_mut();
        let export = exports.entry(key).or_insert_with(|| Export { state: State::default(), binding: Binding::new(window) });
        let can_export = export.binding.is_some();
        export.step(Event::Focused { can_export });
    });
}

/// A Wayland window is hiding or closing: its export goes with it.
pub(crate) fn window_hidden(window: &Window) {
    let Some(key) = surface_key(window) else { return };
    FOCUSED.with(|f| if f.get() == Some(key) { f.set(None) });
    EXPORTS.with(|exports| {
        if let Some(mut export) = exports.borrow_mut().remove(&key) { export.step(Event::Hidden); }
    });
}

/// The focused window's handle, for a portal dialog's `parent_window`.
pub(crate) fn parent() -> Option<String> {
    let key = FOCUSED.try_with(Cell::get).ok().flatten()?;
    EXPORTS.try_with(|exports| exports.borrow_mut().get_mut(&key).and_then(Export::handle)).ok().flatten()
}

/// Drops every export strictly before winit closes `wl_display`.
pub(crate) fn shutdown() {
    FOCUSED.try_with(|f| f.set(None)).ok();
    EXPORTS.try_with(|exports| exports.borrow_mut().clear()).ok();
}

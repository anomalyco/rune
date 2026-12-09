//! The `zxdg_exporter_v2` wire for `platform/wayland/foreign`: one shared exporter per
//! `wl_display` and one export per shown Wayland window on winit's `wl_display`, on a shared
//! private event queue. Each `handle` event lands in that queue whenever winit reads the socket
//! and routes by `zxdg_exported_v2` object ID; `parent` drains it without reading, so nothing
//! blocks after the display's single initial bind.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle,
    WaylandWindowHandle,
};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;
use winit::window::Window;

use super::{Effect, Event, State, step};
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::drop::watch::destroy_globals;

thread_local! {
    /// One shared `zxdg_exporter_v2` slot per `wl_display` pointer on the UI thread.
    static CONTROLLERS: RefCell<HashMap<usize, DisplaySlot>> = RefCell::new(HashMap::new());
    /// Each Wayland window's export, by its `wl_surface` pointer, on the UI thread.
    static EXPORTS: RefCell<HashMap<usize, Export>> = RefCell::new(HashMap::new());
    /// The focused window's surface, whose handle a dialog's parent names.
    static FOCUSED: Cell<Option<usize>> = const { Cell::new(None) };
}

enum DisplaySlot {
    Unavailable,
    Live(Box<DisplayExporter>),
}

#[derive(Default)]
struct QueueState {
    handles: HashMap<ObjectId, String>,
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

impl Dispatch<ZxdgExporterV2, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &ZxdgExporterV2,
        _: <ZxdgExporterV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgExportedV2, ()> for QueueState {
    fn event(
        state: &mut Self,
        proxy: &ZxdgExportedV2,
        event: zxdg_exported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_exported_v2::Event::Handle { handle } = event
            && proxy.is_alive()
        {
            state.handles.insert(proxy.id(), handle);
        }
    }
}

/// Shared per-display `zxdg_exporter_v2` binding reused across all windows and hide/show cycles.
struct DisplayExporter {
    conn: Connection,
    globals: Option<GlobalList>,
    queue: EventQueue<QueueState>,
    state: QueueState,
    exporter: ZxdgExporterV2,
    dead: Rc<Cell<bool>>,
}

impl DisplayExporter {
    #[allow(unsafe_code)]
    fn open(display_ptr: *mut std::ffi::c_void) -> Option<DisplaySlot> {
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
            return Some(DisplaySlot::Unavailable);
        };
        queue.flush().ok();
        Some(DisplaySlot::Live(Box::new(Self {
            conn,
            globals: Some(globals),
            queue,
            state: QueueState::default(),
            exporter,
            dead: Rc::new(Cell::new(false)),
        })))
    }

    fn is_dead(&self) -> bool {
        self.dead.get() || crate::platform::wayland::foreign_connection_is_dead(&self.conn)
    }

    fn mark_dead(&self) {
        self.dead.set(true);
    }

    fn export_toplevel(&mut self, surface: &WlSurface) -> Option<ZxdgExportedV2> {
        if self.is_dead() {
            self.mark_dead();
            return None;
        }
        let exported = self.exporter.export_toplevel(surface, &self.queue.handle(), ());
        self.state.handles.remove(&exported.id());
        if self.queue.flush().is_err()
            && crate::platform::wayland::foreign_connection_is_dead(&self.conn)
        {
            self.mark_dead();
        }
        Some(exported)
    }

    fn destroy_exported(&mut self, exported: ZxdgExportedV2, flush: bool) {
        if self.is_dead() {
            self.mark_dead();
            return;
        }
        let id = exported.id();
        self.state.handles.remove(&id);
        exported.destroy();
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.mark_dead();
            return;
        }
        self.state.handles.remove(&id);
        if flush
            && self.queue.flush().is_err()
            && crate::platform::wayland::foreign_connection_is_dead(&self.conn)
        {
            self.mark_dead();
        }
    }

    fn take_handle(&mut self, id: &ObjectId) -> Option<String> {
        if self.is_dead() {
            self.mark_dead();
            return None;
        }
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.mark_dead();
            return None;
        }
        self.state.handles.remove(id)
    }
}

impl Drop for DisplayExporter {
    fn drop(&mut self) {
        if self.is_dead() {
            self.mark_dead();
            crate::platform::wayland::forget_foreign_connection(&self.conn);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.state.handles.clear();
        self.exporter.destroy();
        if let Some(globals) = self.globals.take() {
            destroy_globals(&self.conn, globals);
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }
}

/// One window's export: its state, display key, foreign `wl_surface`, and active export proxy.
struct Export {
    state: State,
    display_ptr: usize,
    dead: Option<Rc<Cell<bool>>>,
    surface: Option<WlSurface>,
    exported: Option<ZxdgExportedV2>,
}

impl Export {
    #[allow(unsafe_code)]
    fn new(display: WaylandDisplayHandle, handle: WaylandWindowHandle) -> Self {
        let display_ptr = display.display.as_ptr() as usize;
        let bound = CONTROLLERS.with(|controllers| {
            let mut controllers = controllers.borrow_mut();
            if !controllers.contains_key(&display_ptr)
                && let Some(slot) = DisplayExporter::open(display.display.as_ptr().cast())
            {
                controllers.insert(display_ptr, slot);
            }
            let Some(DisplaySlot::Live(controller)) = controllers.get(&display_ptr) else {
                return None;
            };
            if controller.is_dead() {
                controller.mark_dead();
                return None;
            }
            // SAFETY: the pointer is the live `wl_surface` winit made for this window, and the
            // export is dropped when the window hides (or in `shutdown`), before the surface goes.
            let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }.ok()?;
            let surface = WlSurface::from_id(&controller.conn, id).ok()?;
            Some((surface, Rc::clone(&controller.dead)))
        });
        let (surface, dead) = match bound {
            Some((surface, dead)) => (Some(surface), Some(dead)),
            None => (None, None),
        };
        Self {
            state: State::default(),
            display_ptr,
            dead,
            surface,
            exported: None,
        }
    }

    fn is_dead(&self) -> bool {
        self.dead.as_ref().is_some_and(|dead| dead.get())
    }

    fn step(&mut self, event: Event) {
        let effects = step(&mut self.state, event);
        self.apply(effects);
    }

    fn apply(&mut self, effects: impl IntoIterator<Item = Effect>) {
        let mut iter = effects.into_iter().peekable();
        if iter.peek().is_none() {
            return;
        }
        if self.is_dead() {
            self.exported = None;
            return;
        }
        CONTROLLERS.with(|controllers| {
            let mut controllers = controllers.borrow_mut();
            for effect in iter {
                match effect {
                    Effect::Export => {
                        if let Some(prev) = self.exported.take() {
                            if let Some(DisplaySlot::Live(controller)) = controllers.get_mut(&self.display_ptr) {
                                controller.destroy_exported(prev, false);
                            } else if !self.is_dead() {
                                prev.destroy();
                            }
                        }
                        if let (Some(surface), Some(DisplaySlot::Live(controller))) =
                            (self.surface.as_ref(), controllers.get_mut(&self.display_ptr))
                        {
                            self.exported = controller.export_toplevel(surface);
                        }
                    }
                    Effect::Destroy => {
                        if let Some(exported) = self.exported.take() {
                            if let Some(DisplaySlot::Live(controller)) = controllers.get_mut(&self.display_ptr) {
                                controller.destroy_exported(exported, true);
                            } else if !self.is_dead() {
                                exported.destroy();
                            }
                        }
                    }
                }
            }
        });
    }

    fn handle(&mut self) -> Option<String> {
        if self.is_dead() {
            return None;
        }
        let incoming = self.exported.as_ref().and_then(|exported| {
            let id = exported.id();
            CONTROLLERS
                .try_with(|controllers| {
                    let mut controllers = controllers.borrow_mut();
                    let DisplaySlot::Live(controller) = controllers.get_mut(&self.display_ptr)? else {
                        return None;
                    };
                    controller.take_handle(&id)
                })
                .ok()
                .flatten()
        });
        if self.is_dead() {
            return None;
        }
        if let Some(handle) = incoming {
            self.step(Event::Handle(handle));
        }
        self.state.handle().map(str::to_owned)
    }
}

impl Drop for Export {
    fn drop(&mut self) {
        let Some(exported) = self.exported.take() else { return };
        if self.is_dead() {
            return;
        }
        let mut remaining = Some(exported);
        CONTROLLERS
            .try_with(|controllers| {
                if let Ok(mut controllers) = controllers.try_borrow_mut()
                    && let Some(DisplaySlot::Live(controller)) = controllers.get_mut(&self.display_ptr)
                    && let Some(exported) = remaining.take()
                {
                    controller.destroy_exported(exported, false);
                }
            })
            .ok();
        if let Some(exported) = remaining
            && !self.is_dead()
        {
            exported.destroy();
        }
    }
}

pub(in crate::platform::wayland) fn window_focus_raw(
    display: RawDisplayHandle,
    window: RawWindowHandle,
    focused: bool,
) {
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) = (display, window)
    else {
        return;
    };
    let key = handle.surface.as_ptr() as usize;
    if !focused {
        FOCUSED.with(|f| if f.get() == Some(key) { f.set(None) });
        return;
    }
    FOCUSED.with(|f| f.set(Some(key)));
    EXPORTS.with(|exports| {
        let mut exports = exports.borrow_mut();
        let export = exports.entry(key).or_insert_with(|| Export::new(display, handle));
        let can_export = export.surface.is_some();
        export.step(Event::Focused { can_export });
    });
}

fn window_hidden_raw(window: RawWindowHandle) {
    let RawWindowHandle::Wayland(handle) = window else { return };
    let key = handle.surface.as_ptr() as usize;
    FOCUSED.with(|f| if f.get() == Some(key) { f.set(None) });
    let export = EXPORTS.with(|exports| exports.borrow_mut().remove(&key));
    if let Some(mut export) = export {
        export.step(Event::Hidden);
    }
}

/// A Wayland window gained or lost focus: a focused one exports, once, and names the parent.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
pub(crate) fn window_focus(window: &Window, focused: bool) {
    let (Ok(display), Ok(handle)) = (window.display_handle(), window.window_handle()) else {
        return;
    };
    window_focus_raw(display.as_raw(), handle.as_raw(), focused);
}

/// A Wayland window is hiding or closing: its export goes with it.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
pub(crate) fn window_hidden(window: &Window) {
    let Ok(handle) = window.window_handle() else { return };
    window_hidden_raw(handle.as_raw());
}

/// The focused window's handle, for a portal dialog's `parent_window`.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
pub(crate) fn parent() -> Option<String> {
    let key = FOCUSED.try_with(Cell::get).ok().flatten()?;
    EXPORTS.try_with(|exports| exports.borrow_mut().get_mut(&key).and_then(Export::handle)).ok().flatten()
}

/// Marks the shared exporter for `display_ptr` dead so `Drop` and active exports skip
/// `libwayland-client` teardown after a fatal display error or once winit has closed `wl_display`.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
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

/// Drops every export and shared exporter strictly before winit closes `wl_display`.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
pub(crate) fn shutdown() {
    FOCUSED.try_with(|f| f.set(None)).ok();
    let exports = EXPORTS
        .try_with(|exports| {
            exports
                .try_borrow_mut()
                .map(|mut map| std::mem::take(&mut *map))
                .unwrap_or_default()
        })
        .unwrap_or_default();
    drop(exports);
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
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use raw_window_handle::{
        RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
    };
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_compositor::WlCompositor;
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

    use super::{CONTROLLERS, EXPORTS, has_controller, is_display_dead, mark_display_dead, parent, shutdown, window_focus_raw, window_hidden_raw};
    use crate::platform::wayland::wire_test_support::{
        host_read_once, push_str, push_u32, send_done, send_msg, u32_at,
    };

    #[derive(Default)]
    struct HostState;

    impl Dispatch<WlRegistry, GlobalListContents> for HostState {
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
    impl Dispatch<WlCompositor, ()> for HostState {
        fn event(
            _: &mut Self,
            _: &WlCompositor,
            _: <WlCompositor as Proxy>::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSurface, ()> for HostState {
        fn event(
            _: &mut Self,
            _: &WlSurface,
            _: <WlSurface as Proxy>::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum WireOp {
        DestroyExport(u32),
        DestroyExporter(u32),
    }

    #[derive(Default)]
    struct ServerLog {
        registries: usize,
        syncs: usize,
        exporter_binds: usize,
        exporter_id: u32,
        ops: Vec<WireOp>,
    }

    struct MockCompositor {
        log: Arc<Mutex<ServerLog>>,
        export_rx: mpsc::Receiver<(u32, u32)>,
        op_rx: mpsc::Receiver<WireOp>,
        thread: std::thread::JoinHandle<()>,
    }

    fn spawn_mock_compositor(mut server: UnixStream, offer_exporter: bool) -> MockCompositor {
        let log = Arc::new(Mutex::new(ServerLog::default()));
        let log_thread = Arc::clone(&log);
        let (export_tx, export_rx) = mpsc::channel();
        let (op_tx, op_rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut registries = Vec::<u32>::new();
            let mut exported_ids = Vec::<u32>::new();
            let mut exporter_id = 0u32;
            let mut header = [0u8; 8];
            while server.read_exact(&mut header).is_ok() {
                let sender_id = u32_at(&header, 0);
                let word1 = u32_at(&header, 4);
                let (size, opcode) = ((word1 >> 16) as usize, (word1 & 0xffff) as u16);
                if size < 8 {
                    break;
                }
                let mut payload = vec![0u8; size - 8];
                if server.read_exact(&mut payload).is_err() {
                    break;
                }
                if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                    let reg_id = u32_at(&payload, 0);
                    registries.push(reg_id);
                    log_thread.lock().unwrap().registries += 1;
                    let mut globals = vec![(1u32, "wl_compositor", 6u32)];
                    if offer_exporter {
                        globals.push((2, "zxdg_exporter_v2", 1));
                    }
                    for (name, iface, ver) in globals {
                        let mut p = Vec::new();
                        push_u32(&mut p, name);
                        push_str(&mut p, iface);
                        push_u32(&mut p, ver);
                        send_msg(&mut server, reg_id, 0, &p).ok();
                    }
                } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                    log_thread.lock().unwrap().syncs += 1;
                    send_done(&mut server, u32_at(&payload, 0), 0).ok();
                } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                    let name = u32_at(&payload, 0);
                    let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                    if payload.len() >= off + 4 && name == 2 {
                        exporter_id = u32_at(&payload, off);
                        let mut guard = log_thread.lock().unwrap();
                        guard.exporter_binds += 1;
                        guard.exporter_id = exporter_id;
                    }
                } else if sender_id == exporter_id && exporter_id != 0 {
                    if opcode == 0 {
                        let op = WireOp::DestroyExporter(exporter_id);
                        log_thread.lock().unwrap().ops.push(op);
                        op_tx.send(op).ok();
                    } else if opcode == 1 && payload.len() >= 8 {
                        let exp_id = u32_at(&payload, 0);
                        let surf_id = u32_at(&payload, 4);
                        exported_ids.push(exp_id);
                        export_tx.send((exp_id, surf_id)).ok();
                    }
                } else if exported_ids.contains(&sender_id) && opcode == 0 {
                    let op = WireOp::DestroyExport(sender_id);
                    log_thread.lock().unwrap().ops.push(op);
                    op_tx.send(op).ok();
                }
            }
        });
        MockCompositor { log, export_rx, op_rx, thread }
    }

    fn display_handle(host: &Connection) -> RawDisplayHandle {
        RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).expect("wl_display ptr"),
        ))
    }

    fn window_handle(surface: &WlSurface) -> RawWindowHandle {
        RawWindowHandle::Wayland(WaylandWindowHandle::new(
            NonNull::new(surface.id().as_ptr().cast()).expect("wl_surface ptr"),
        ))
    }

    #[test]
    fn shared_exporter_routes_handles_per_window_and_reopens_without_roundtrips() -> std::io::Result<()> {
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let mut server_tx = server.try_clone()?;
        let MockCompositor { log, export_rx, op_rx, thread: server_thread } = spawn_mock_compositor(server, true);

        let host = Connection::from_socket(client).expect("socket connection");
        let (host_globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
        let host_qh = host_queue.handle();
        let compositor = host_globals.bind::<WlCompositor, _, _>(&host_qh, 1..=6, ()).expect("compositor");
        let s1 = compositor.create_surface(&host_qh, ());
        let s2 = compositor.create_surface(&host_qh, ());
        host_queue.flush().expect("flush surfaces");

        let (base_regs, base_syncs) = {
            let g = log.lock().unwrap();
            (g.registries, g.syncs)
        };
        let display = display_handle(&host);
        let w1 = window_handle(&s1);
        let w2 = window_handle(&s2);

        window_focus_raw(display, w1, true);
        let (exp1, surf1) = export_rx.recv_timeout(Duration::from_secs(2)).expect("w1 export");
        assert_eq!(surf1, s1.id().protocol_id());
        assert_eq!(parent(), None);

        // Second window reuses the cached DisplayExporter with zero new registry/sync roundtrips.
        window_focus_raw(display, w2, true);
        let (exp2, surf2) = export_rx.recv_timeout(Duration::from_secs(2)).expect("w2 export");
        assert_eq!(surf2, s2.id().protocol_id());
        {
            let g = log.lock().unwrap();
            assert_eq!(g.registries - base_regs, 1);
            assert_eq!(g.syncs - base_syncs, 1);
            assert_eq!(g.exporter_binds, 1);
        }

        // Send both handles in one batch and verify routing by ZxdgExportedV2 ObjectId.
        let mut h1 = Vec::new();
        push_str(&mut h1, "handle-w1");
        send_msg(&mut server_tx, exp1, 0, &h1)?;
        let mut h2 = Vec::new();
        push_str(&mut h2, "handle-w2");
        send_msg(&mut server_tx, exp2, 0, &h2)?;
        host_read_once(&host);

        assert_eq!(parent().as_deref(), Some("handle-w2"));
        window_focus_raw(display, w1, true);
        assert_eq!(parent().as_deref(), Some("handle-w1"));
        assert_eq!(parent().as_deref(), Some("handle-w1"));
        window_focus_raw(display, w1, false);
        assert_eq!(parent(), None);

        // Hiding w1 destroys exp1; reopening w1 exports again with zero new roundtrips.
        window_hidden_raw(w1);
        assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).expect("exp1 destroy"), WireOp::DestroyExport(exp1));
        window_focus_raw(display, w1, true);
        let (exp3, surf3) = export_rx.recv_timeout(Duration::from_secs(2)).expect("w1 re-export");
        assert_eq!(surf3, s1.id().protocol_id());
        {
            let g = log.lock().unwrap();
            assert_eq!(g.registries - base_regs, 1);
            assert_eq!(g.syncs - base_syncs, 1);
            assert_eq!(g.exporter_binds, 1);
        }

        // Shutdown destroys active ZxdgExportedV2 proxies before ZxdgExporterV2.
        shutdown();
        let exporter_id = log.lock().unwrap().exporter_id;
        let mut seen_exporter_destroy = false;
        while !seen_exporter_destroy {
            if op_rx.recv_timeout(Duration::from_secs(2)).expect("teardown op") == WireOp::DestroyExporter(exporter_id) {
                seen_exporter_destroy = true;
            }
        }
        {
            let g = log.lock().unwrap();
            let pos_exp2 = g.ops.iter().position(|&op| op == WireOp::DestroyExport(exp2)).expect("exp2 destroyed");
            let pos_exp3 = g.ops.iter().position(|&op| op == WireOp::DestroyExport(exp3)).expect("exp3 destroyed");
            let pos_exporter = g.ops.iter().position(|&op| op == WireOp::DestroyExporter(exporter_id)).expect("exporter destroyed");
            assert!(pos_exp2 < pos_exporter && pos_exp3 < pos_exporter);
        }

        drop(s1);
        drop(s2);
        drop(compositor);
        drop(host_globals);
        drop(host_queue);
        drop(host);
        drop(server_tx);
        server_thread.join().unwrap();
        Ok(())
    }

    #[test]
    fn unavailable_exporter_is_cached_per_display_across_windows_and_reopens() -> std::io::Result<()> {
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let MockCompositor { log, thread: server_thread, .. } = spawn_mock_compositor(server, false);

        let host = Connection::from_socket(client).expect("socket connection");
        let (host_globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
        let host_qh = host_queue.handle();
        let compositor = host_globals.bind::<WlCompositor, _, _>(&host_qh, 1..=6, ()).expect("compositor");
        let s1 = compositor.create_surface(&host_qh, ());
        let s2 = compositor.create_surface(&host_qh, ());
        host_queue.flush().expect("flush surfaces");

        let (base_regs, base_syncs) = {
            let g = log.lock().unwrap();
            (g.registries, g.syncs)
        };
        let display = display_handle(&host);
        let w1 = window_handle(&s1);
        let w2 = window_handle(&s2);

        window_focus_raw(display, w1, true);
        assert_eq!(parent(), None);
        window_hidden_raw(w1);
        window_focus_raw(display, w1, true);
        window_focus_raw(display, w2, true);
        assert_eq!(parent(), None);
        {
            let g = log.lock().unwrap();
            assert_eq!(g.registries - base_regs, 1);
            assert_eq!(g.syncs - base_syncs, 1);
            assert_eq!(g.exporter_binds, 0);
        }

        shutdown();
        drop(s1);
        drop(s2);
        drop(compositor);
        drop(host_globals);
        drop(host_queue);
        drop(host);
        server_thread.join().unwrap();
        Ok(())
    }

    #[test]
    fn mark_display_dead_skips_wire_destroys_disarms_ops_and_shutdown_clears_for_reentry() -> std::io::Result<()> {
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let mut server_tx = server.try_clone()?;
        let MockCompositor { log, export_rx, op_rx, thread: server_thread } =
            spawn_mock_compositor(server, true);

        let host = Connection::from_socket(client).expect("socket connection");
        let (host_globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
        let host_qh = host_queue.handle();
        let compositor = host_globals.bind::<WlCompositor, _, _>(&host_qh, 1..=6, ()).expect("compositor");
        let s1 = compositor.create_surface(&host_qh, ());
        let s2 = compositor.create_surface(&host_qh, ());
        host_queue.flush().expect("flush surfaces");

        let display = display_handle(&host);
        let display_ptr = host.display().id().as_ptr() as usize;
        let w1 = window_handle(&s1);
        let w2 = window_handle(&s2);

        window_focus_raw(display, w1, true);
        let (exp1, _) = export_rx.recv_timeout(Duration::from_secs(2)).expect("w1 export");
        let mut h1 = Vec::new();
        push_str(&mut h1, "handle-before-dead");
        send_msg(&mut server_tx, exp1, 0, &h1)?;
        host_read_once(&host);
        assert_eq!(parent().as_deref(), Some("handle-before-dead"));
        assert!(has_controller(display_ptr));
        assert!(!is_display_dead(display_ptr));

        mark_display_dead(display_ptr);
        assert!(is_display_dead(display_ptr));
        assert_eq!(parent(), None);

        window_hidden_raw(w1);
        window_focus_raw(display, w2, true);
        shutdown();
        assert!(!has_controller(display_ptr));
        assert!(!is_display_dead(display_ptr));

        host.roundtrip().expect("roundtrip after dead teardown");
        assert!(export_rx.try_recv().is_err(), "dead display must not issue new export_toplevel");
        assert!(log.lock().unwrap().ops.is_empty(), "dead display must skip destroy requests");

        // Re-entering on the same display pointer after shutdown creates a fresh live exporter.
        window_focus_raw(display, w2, true);
        let (exp2, surf2) = export_rx.recv_timeout(Duration::from_secs(2)).expect("w2 re-export");
        assert_eq!(surf2, s2.id().protocol_id());
        assert!(has_controller(display_ptr));
        assert!(!is_display_dead(display_ptr));
        assert_eq!(log.lock().unwrap().exporter_binds, 2);

        shutdown();
        let new_exporter_id = log.lock().unwrap().exporter_id;
        while op_rx.recv_timeout(Duration::from_secs(2)).expect("reentry destroy op")
            != WireOp::DestroyExporter(new_exporter_id)
        {}
        assert!(log.lock().unwrap().ops.contains(&WireOp::DestroyExport(exp2)));

        drop((s1, s2, compositor, host_globals, host_queue, host, server_tx));
        server_thread.join().unwrap();
        Ok(())
    }

    #[test]
    fn dead_export_drop_skips_destroy_when_controllers_clear_first_and_after_host_disconnect() -> std::io::Result<()> {
        // 1. Reverse TLS teardown order: CONTROLLERS cleared before EXPORTS while socket is open.
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let MockCompositor { log, export_rx, thread: server_thread, .. } =
            spawn_mock_compositor(server, true);
        let host = Connection::from_socket(client).expect("socket connection");
        let (host_globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
        let host_qh = host_queue.handle();
        let compositor = host_globals.bind::<WlCompositor, _, _>(&host_qh, 1..=6, ()).expect("compositor");
        let s1 = compositor.create_surface(&host_qh, ());
        host_queue.flush().expect("flush surface");

        let display = display_handle(&host);
        let display_ptr = host.display().id().as_ptr() as usize;
        window_focus_raw(display, window_handle(&s1), true);
        let _ = export_rx.recv_timeout(Duration::from_secs(2)).expect("s1 export");

        mark_display_dead(display_ptr);
        CONTROLLERS.with(|controllers| controllers.borrow_mut().clear());
        EXPORTS.with(|exports| exports.borrow_mut().clear());
        host.roundtrip().expect("roundtrip after reverse clear");
        assert!(log.lock().unwrap().ops.is_empty());
        shutdown();
        drop((s1, compositor, host_globals, host_queue, host));
        server_thread.join().unwrap();

        // 2. Clean wl_display_disconnect (last_error() stays None) before shutdown.
        let (client2, server2) = UnixStream::pair()?;
        let MockCompositor { export_rx: export_rx2, thread: server_thread2, .. } =
            spawn_mock_compositor(server2, true);
        let host2 = Connection::from_socket(client2).expect("socket connection 2");
        let (host_globals2, host_queue2) = registry_queue_init::<HostState>(&host2).expect("host globals 2");
        let host_qh2 = host_queue2.handle();
        let compositor2 = host_globals2.bind::<WlCompositor, _, _>(&host_qh2, 1..=6, ()).expect("compositor 2");
        let s2 = compositor2.create_surface(&host_qh2, ());
        host_queue2.flush().expect("flush surface 2");

        let display2 = display_handle(&host2);
        let display_ptr2 = host2.display().id().as_ptr() as usize;
        window_focus_raw(display2, window_handle(&s2), true);
        let _ = export_rx2.recv_timeout(Duration::from_secs(2)).expect("s2 export");
        assert!(host2.backend().last_error().is_none());

        mark_display_dead(display_ptr2);
        drop((s2, compositor2, host_globals2, host_queue2, host2));
        server_thread2.join().unwrap();

        shutdown();
        assert!(!has_controller(display_ptr2));
        assert_eq!(parent(), None);
        Ok(())
    }
}

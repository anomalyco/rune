//! The `zxdg_exporter_v2` wire for `platform/wayland/foreign`: one shared exporter per
//! `wl_display` and one export per shown Wayland window on winit's `wl_display`, on a shared
//! private event queue. Each `handle` event lands in that queue whenever winit reads the socket
//! and routes by `zxdg_exported_v2` object ID; `parent` drains it without reading, so nothing
//! blocks after the display's single initial bind.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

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
        })))
    }

    fn export_toplevel(&mut self, surface: &WlSurface) -> ZxdgExportedV2 {
        let exported = self.exporter.export_toplevel(surface, &self.queue.handle(), ());
        self.state.handles.remove(&exported.id());
        self.queue.flush().ok();
        exported
    }

    fn destroy_exported(&mut self, exported: ZxdgExportedV2, flush: bool) {
        let id = exported.id();
        self.state.handles.remove(&id);
        exported.destroy();
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.state.handles.remove(&id);
        if flush {
            self.queue.flush().ok();
        }
    }

    fn take_handle(&mut self, id: &ObjectId) -> Option<String> {
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.state.handles.remove(id)
    }
}

impl Drop for DisplayExporter {
    fn drop(&mut self) {
        if crate::platform::wayland::foreign_connection_is_dead(&self.conn) {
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
    surface: Option<WlSurface>,
    exported: Option<ZxdgExportedV2>,
}

impl Export {
    #[allow(unsafe_code)]
    fn new(display: WaylandDisplayHandle, handle: WaylandWindowHandle) -> Self {
        let display_ptr = display.display.as_ptr() as usize;
        let surface = CONTROLLERS.with(|controllers| {
            let mut controllers = controllers.borrow_mut();
            if !controllers.contains_key(&display_ptr)
                && let Some(slot) = DisplayExporter::open(display.display.as_ptr().cast())
            {
                controllers.insert(display_ptr, slot);
            }
            let Some(DisplaySlot::Live(controller)) = controllers.get(&display_ptr) else {
                return None;
            };
            // SAFETY: the pointer is the live `wl_surface` winit made for this window, and the
            // export is dropped when the window hides (or in `shutdown`), before the surface goes.
            let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }.ok()?;
            WlSurface::from_id(&controller.conn, id).ok()
        });
        Self {
            state: State::default(),
            display_ptr,
            surface,
            exported: None,
        }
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
        CONTROLLERS.with(|controllers| {
            let mut controllers = controllers.borrow_mut();
            for effect in iter {
                match effect {
                    Effect::Export => {
                        if let Some(prev) = self.exported.take() {
                            if let Some(DisplaySlot::Live(controller)) = controllers.get_mut(&self.display_ptr) {
                                controller.destroy_exported(prev, false);
                            } else {
                                prev.destroy();
                            }
                        }
                        if let (Some(surface), Some(DisplaySlot::Live(controller))) =
                            (self.surface.as_ref(), controllers.get_mut(&self.display_ptr))
                        {
                            self.exported = Some(controller.export_toplevel(surface));
                        }
                    }
                    Effect::Destroy => {
                        if let Some(exported) = self.exported.take() {
                            if let Some(DisplaySlot::Live(controller)) = controllers.get_mut(&self.display_ptr) {
                                controller.destroy_exported(exported, true);
                            } else {
                                exported.destroy();
                            }
                        }
                    }
                }
            }
        });
    }

    fn handle(&mut self) -> Option<String> {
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
        if let Some(handle) = incoming {
            self.step(Event::Handle(handle));
        }
        self.state.handle().map(str::to_owned)
    }
}

impl Drop for Export {
    fn drop(&mut self) {
        let Some(exported) = self.exported.take() else { return };
        let mut remaining = Some(exported);
        CONTROLLERS
            .try_with(|controllers| {
                let mut controllers = controllers.borrow_mut();
                if let Some(DisplaySlot::Live(controller)) = controllers.get_mut(&self.display_ptr)
                    && let Some(exported) = remaining.take()
                {
                    controller.destroy_exported(exported, false);
                }
            })
            .ok();
        if let Some(exported) = remaining {
            exported.destroy();
        }
    }
}

fn window_focus_raw(display: RawDisplayHandle, window: RawWindowHandle, focused: bool) {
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

/// Drops every export and shared exporter strictly before winit closes `wl_display`.
#[cfg_attr(not(feature = "native-file-dialog"), allow(dead_code))]
pub(crate) fn shutdown() {
    FOCUSED.try_with(|f| f.set(None)).ok();
    let exports = EXPORTS
        .try_with(|exports| std::mem::take(&mut *exports.borrow_mut()))
        .unwrap_or_default();
    drop(exports);
    let controllers = CONTROLLERS
        .try_with(|controllers| std::mem::take(&mut *controllers.borrow_mut()))
        .unwrap_or_default();
    drop(controllers);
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

    use super::{parent, shutdown, window_focus_raw, window_hidden_raw};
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
}

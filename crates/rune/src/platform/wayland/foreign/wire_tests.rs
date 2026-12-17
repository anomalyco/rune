use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};
use rune_core::linux_wayland::globals::{GlobalListContents, registry_queue_init};
use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
use rune_core::linux_wayland::protocol::wl_registry::WlRegistry;
use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
use rune_core::linux_wayland::{Connection, Proxy};

use super::{
    CONTROLLERS, EXPORTS, has_controller, is_display_dead, mark_display_dead, parent, shutdown,
    window_focus_raw, window_hidden_raw,
};
use crate::platform::wayland::transient::wire::noop_wayland_dispatch;
use crate::platform::wayland::wire_test_support::{
    host_read_once, push_str, push_u32, send_done, send_msg, u32_at,
};

#[derive(Default)]
struct HostState;

noop_wayland_dispatch!(
    HostState => (WlRegistry, GlobalListContents), (WlCompositor, ()), (WlSurface, ()),
);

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
fn shared_exporter_routes_handles_per_window_and_reopens_without_roundtrips() -> std::io::Result<()>
{
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let MockCompositor { log, export_rx, op_rx, thread: server_thread } =
        spawn_mock_compositor(server, true);

    let host = Connection::from_socket(client).expect("socket connection");
    let (host_globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let host_qh = host_queue.handle();
    let compositor =
        host_globals.bind::<WlCompositor, _, _>(&host_qh, 1..=6, ()).expect("compositor");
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
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).expect("exp1 destroy"),
        WireOp::DestroyExport(exp1)
    );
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
        if op_rx.recv_timeout(Duration::from_secs(2)).expect("teardown op")
            == WireOp::DestroyExporter(exporter_id)
        {
            seen_exporter_destroy = true;
        }
    }
    {
        let g = log.lock().unwrap();
        let pos_exp2 =
            g.ops.iter().position(|&op| op == WireOp::DestroyExport(exp2)).expect("exp2 destroyed");
        let pos_exp3 =
            g.ops.iter().position(|&op| op == WireOp::DestroyExport(exp3)).expect("exp3 destroyed");
        let pos_exporter = g
            .ops
            .iter()
            .position(|&op| op == WireOp::DestroyExporter(exporter_id))
            .expect("exporter destroyed");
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
    let compositor =
        host_globals.bind::<WlCompositor, _, _>(&host_qh, 1..=6, ()).expect("compositor");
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
fn mark_display_dead_skips_wire_destroys_disarms_ops_and_shutdown_clears_for_reentry()
-> std::io::Result<()> {
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let MockCompositor { log, export_rx, op_rx, thread: server_thread } =
        spawn_mock_compositor(server, true);

    let host = Connection::from_socket(client).expect("socket connection");
    let (host_globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let host_qh = host_queue.handle();
    let compositor =
        host_globals.bind::<WlCompositor, _, _>(&host_qh, 1..=6, ()).expect("compositor");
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
fn dead_export_drop_skips_destroy_when_controllers_clear_first_and_after_host_disconnect()
-> std::io::Result<()> {
    // 1. Reverse TLS teardown order: CONTROLLERS cleared before EXPORTS while socket is open.
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let MockCompositor { log, export_rx, thread: server_thread, .. } =
        spawn_mock_compositor(server, true);
    let host = Connection::from_socket(client).expect("socket connection");
    let (host_globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let host_qh = host_queue.handle();
    let compositor =
        host_globals.bind::<WlCompositor, _, _>(&host_qh, 1..=6, ()).expect("compositor");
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
    let (host_globals2, host_queue2) =
        registry_queue_init::<HostState>(&host2).expect("host globals 2");
    let host_qh2 = host_queue2.handle();
    let compositor2 =
        host_globals2.bind::<WlCompositor, _, _>(&host_qh2, 1..=6, ()).expect("compositor 2");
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
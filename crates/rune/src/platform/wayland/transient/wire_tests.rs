use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};
use rune_wayland::globals::{GlobalListContents, registry_queue_init};
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_wayland::xdg::shell::client::xdg_surface::{self, XdgSurface};
use rune_wayland::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use rune_wayland::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use super::{RawParent, attach_raw, has_controller, is_display_dead, mark_display_dead, shutdown};
use crate::platform::wayland::wire_test_support::{push_str, push_u32, send_done, send_msg, u32_at};
use crate::window::spec::TransientOutcome;

#[derive(Default)]
struct HostState;

impl Dispatch<WlRegistry, GlobalListContents> for HostState {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlCompositor, ()> for HostState {
    fn event(_: &mut Self, _: &WlCompositor, _: <WlCompositor as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<WlSurface, ()> for HostState {
    fn event(_: &mut Self, _: &WlSurface, _: <WlSurface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<XdgWmBase, ()> for HostState {
    fn event(_: &mut Self, _: &XdgWmBase, _: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<XdgSurface, ()> for HostState {
    fn event(_: &mut Self, _: &XdgSurface, _: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<XdgToplevel, ()> for HostState {
    fn event(_: &mut Self, _: &XdgToplevel, _: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WireOp {
    Import { id: u32, handle: String },
    SetParentOf { imported: u32, surface: u32 },
    DestroyImported(u32),
    DestroyImporter(u32),
    GetDialog { dialog: u32, toplevel: u32 },
    SetModal(u32),
    DestroyDialog(u32),
    DestroyWmDialog(u32),
    ToplevelSetParent { child: u32, parent: u32 },
}

#[derive(Default)]
struct ServerLog {
    registries: usize,
    importer_binds: usize,
    wm_dialog_binds: usize,
    importer_id: u32,
    wm_dialog_id: u32,
    ops: Vec<WireOp>,
}

struct MockCompositor {
    log: Arc<Mutex<ServerLog>>,
    op_rx: mpsc::Receiver<WireOp>,
    thread: std::thread::JoinHandle<()>,
}

fn read_wl_string(payload: &[u8], offset: usize) -> String {
    if payload.len() < offset + 4 {
        return String::new();
    }
    let len = u32_at(payload, offset) as usize;
    let start = offset + 4;
    let end = (start + len.saturating_sub(1)).min(payload.len());
    String::from_utf8_lossy(&payload[start..end]).into_owned()
}

fn spawn_mock_compositor(
    mut server: UnixStream,
    offer_importer: bool,
    offer_wm_dialog: bool,
    reject_handle: Option<&'static str>,
) -> MockCompositor {
    let log = Arc::new(Mutex::new(ServerLog::default()));
    let log_thread = Arc::clone(&log);
    let (op_tx, op_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut registries = Vec::<u32>::new();
        let mut xdg_surfaces = Vec::<u32>::new();
        let mut toplevels = Vec::<u32>::new();
        let mut imported_ids = Vec::<u32>::new();
        let mut dialog_ids = Vec::<u32>::new();
        let mut wm_base_id = 0u32;
        let mut importer_id = 0u32;
        let mut wm_dialog_id = 0u32;
        let mut header = [0u8; 8];
        let record = |op: WireOp| {
            log_thread.lock().unwrap().ops.push(op.clone());
            op_tx.send(op).ok();
        };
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
                let mut globals = vec![(1u32, "wl_compositor", 6u32), (2, "xdg_wm_base", 5)];
                if offer_importer {
                    globals.push((3, "zxdg_importer_v2", 1));
                }
                if offer_wm_dialog {
                    globals.push((4, "xdg_wm_dialog_v1", 1));
                }
                for (name, iface, ver) in globals {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                send_done(&mut server, u32_at(&payload, 0), 0).ok();
            } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if payload.len() >= off + 4 {
                    let bound = u32_at(&payload, off);
                    match name {
                        2 => wm_base_id = bound,
                        3 => {
                            importer_id = bound;
                            let mut g = log_thread.lock().unwrap();
                            g.importer_binds += 1;
                            g.importer_id = bound;
                        }
                        4 => {
                            wm_dialog_id = bound;
                            let mut g = log_thread.lock().unwrap();
                            g.wm_dialog_binds += 1;
                            g.wm_dialog_id = bound;
                        }
                        _ => {}
                    }
                }
            } else if sender_id == wm_base_id && wm_base_id != 0 && opcode == 2 && payload.len() >= 8 {
                xdg_surfaces.push(u32_at(&payload, 0));
            } else if xdg_surfaces.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                toplevels.push(u32_at(&payload, 0));
            } else if toplevels.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                record(WireOp::ToplevelSetParent {
                    child: sender_id,
                    parent: u32_at(&payload, 0),
                });
            } else if sender_id == importer_id && importer_id != 0 {
                if opcode == 0 {
                    record(WireOp::DestroyImporter(importer_id));
                } else if opcode == 1 && payload.len() >= 8 {
                    let id = u32_at(&payload, 0);
                    let handle = read_wl_string(&payload, 4);
                    imported_ids.push(id);
                    let should_reject = reject_handle == Some(handle.as_str());
                    record(WireOp::Import { id, handle });
                    if should_reject {
                        send_msg(&mut server, id, 0, &[]).ok();
                    }
                }
            } else if imported_ids.contains(&sender_id) {
                if opcode == 0 {
                    record(WireOp::DestroyImported(sender_id));
                } else if opcode == 1 && payload.len() >= 4 {
                    record(WireOp::SetParentOf {
                        imported: sender_id,
                        surface: u32_at(&payload, 0),
                    });
                }
            } else if sender_id == wm_dialog_id && wm_dialog_id != 0 {
                if opcode == 0 {
                    record(WireOp::DestroyWmDialog(wm_dialog_id));
                } else if opcode == 1 && payload.len() >= 8 {
                    let dialog = u32_at(&payload, 0);
                    let toplevel = u32_at(&payload, 4);
                    dialog_ids.push(dialog);
                    record(WireOp::GetDialog { dialog, toplevel });
                }
            } else if dialog_ids.contains(&sender_id) {
                if opcode == 0 {
                    record(WireOp::DestroyDialog(sender_id));
                } else if opcode == 1 {
                    record(WireOp::SetModal(sender_id));
                }
            }
        }
    });
    MockCompositor { log, op_rx, thread }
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

fn toplevel_ptr(toplevel: &XdgToplevel) -> NonNull<std::ffi::c_void> {
    NonNull::new(toplevel.id().as_ptr().cast()).expect("xdg_toplevel ptr")
}

fn wait_for(rx: &mpsc::Receiver<WireOp>, pred: impl Fn(&WireOp) -> bool) -> WireOp {
    loop {
        let op = rx.recv_timeout(Duration::from_secs(2)).expect("expected wire op");
        if pred(&op) {
            return op;
        }
    }
}

#[test]
fn foreign_import_attaches_parent_and_modal_and_tears_down_in_order() -> std::io::Result<()> {
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let MockCompositor { log, op_rx, thread } = spawn_mock_compositor(server, true, true, Some("revoked"));

    let host = Connection::from_socket(client).expect("socket connection");
    let (globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let qh = host_queue.handle();
    let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).expect("compositor");
    let wm_base = globals.bind::<XdgWmBase, _, _>(&qh, 1..=5, ()).expect("wm_base");
    let surf = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    host_queue.flush().expect("flush");

    let display = display_handle(&host);
    let win = window_handle(&surf);
    let tl = Some(toplevel_ptr(&toplevel));

    let (guard, outcome) = attach_raw(display, win, tl, RawParent::Foreign("portal-handle-1"), true);
    assert_eq!(outcome, TransientOutcome::Applied);
    assert!(guard.is_some());

    let modal_op = wait_for(&op_rx, |op| matches!(op, WireOp::SetModal(_)));
    let WireOp::SetModal(dialog_id) = modal_op else { unreachable!() };
    {
        let g = log.lock().unwrap();
        assert_eq!(g.importer_binds, 1);
        assert_eq!(g.wm_dialog_binds, 1);
        assert!(g.ops.iter().any(|op| matches!(op, WireOp::Import { handle, .. } if handle == "portal-handle-1")));
        assert!(g.ops.iter().any(|op| matches!(op, WireOp::SetParentOf { surface, .. } if *surface == surf.id().protocol_id())));
        assert!(g.ops.iter().any(|op| matches!(op, WireOp::GetDialog { dialog, toplevel: t } if *dialog == dialog_id && *t == toplevel.id().protocol_id())));
    }

    drop(guard);
    let _ = wait_for(&op_rx, |op| matches!(op, WireOp::DestroyImported(_)));
    {
        let g = log.lock().unwrap();
        let pos_dialog = g.ops.iter().position(|op| *op == WireOp::DestroyDialog(dialog_id)).expect("dialog destroyed");
        let pos_imported = g.ops.iter().position(|op| matches!(op, WireOp::DestroyImported(_))).expect("imported destroyed");
        assert!(pos_dialog < pos_imported);
    }

    let base_regs = log.lock().unwrap().registries;
    let (rejected_guard, rejected_outcome) = attach_raw(display, win, tl, RawParent::Foreign("revoked"), true);
    assert_eq!(rejected_outcome, TransientOutcome::ParentGone);
    assert!(rejected_guard.is_none());
    let _ = wait_for(&op_rx, |op| matches!(op, WireOp::DestroyImported(_)));
    {
        let g = log.lock().unwrap();
        assert_eq!(g.registries, base_regs);
        assert_eq!(g.importer_binds, 1);
        assert_eq!(g.wm_dialog_binds, 1);
    }

    shutdown();
    let importer_id = log.lock().unwrap().importer_id;
    let _ = wait_for(&op_rx, |op| *op == WireOp::DestroyImporter(importer_id));

    drop((toplevel, xdg_surf, surf, wm_base, compositor, globals, host_queue, host));
    thread.join().unwrap();
    Ok(())
}

#[test]
fn in_process_toplevel_parent_works_even_without_xdg_importer() -> std::io::Result<()> {
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let MockCompositor { log, op_rx, thread } = spawn_mock_compositor(server, false, true, None);

    let host = Connection::from_socket(client).expect("socket connection");
    let (globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let qh = host_queue.handle();
    let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).expect("compositor");
    let wm_base = globals.bind::<XdgWmBase, _, _>(&qh, 1..=5, ()).expect("wm_base");
    let parent_surf = compositor.create_surface(&qh, ());
    let parent_xdg = wm_base.get_xdg_surface(&parent_surf, &qh, ());
    let parent_tl = parent_xdg.get_toplevel(&qh, ());
    let child_surf = compositor.create_surface(&qh, ());
    let child_xdg = wm_base.get_xdg_surface(&child_surf, &qh, ());
    let child_tl = child_xdg.get_toplevel(&qh, ());
    host_queue.flush().expect("flush");

    let display = display_handle(&host);
    let child_win = window_handle(&child_surf);

    let (foreign_guard, foreign_outcome) = attach_raw(
        display,
        child_win,
        Some(toplevel_ptr(&child_tl)),
        RawParent::Foreign("some-handle"),
        false,
    );
    assert_eq!(foreign_outcome, TransientOutcome::Unsupported);
    assert!(foreign_guard.is_none());

    let (self_guard, self_outcome) = attach_raw(
        display,
        child_win,
        Some(toplevel_ptr(&child_tl)),
        RawParent::Toplevel(toplevel_ptr(&child_tl)),
        false,
    );
    assert_eq!(self_outcome, TransientOutcome::ParentGone);
    assert!(self_guard.is_none());

    let (guard, outcome) = attach_raw(
        display,
        child_win,
        Some(toplevel_ptr(&child_tl)),
        RawParent::Toplevel(toplevel_ptr(&parent_tl)),
        true,
    );
    assert_eq!(outcome, TransientOutcome::Applied);
    assert!(guard.is_some());

    let _ = wait_for(&op_rx, |op| matches!(op, WireOp::SetModal(_)));
    {
        let g = log.lock().unwrap();
        assert!(g.ops.contains(&WireOp::ToplevelSetParent {
            child: child_tl.id().protocol_id(),
            parent: parent_tl.id().protocol_id(),
        }));
    }

    drop(guard);
    shutdown();
    drop((child_tl, child_xdg, child_surf, parent_tl, parent_xdg, parent_surf, wm_base, compositor, globals, host_queue, host));
    thread.join().unwrap();
    Ok(())
}

#[test]
fn mark_display_dead_skips_wire_destroys_disarms_attach_and_shutdown_clears_for_reentry() -> std::io::Result<()> {
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let MockCompositor { log, op_rx, thread } = spawn_mock_compositor(server, true, true, None);

    let host = Connection::from_socket(client).expect("socket connection");
    let (globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let qh = host_queue.handle();
    let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).expect("compositor");
    let wm_base = globals.bind::<XdgWmBase, _, _>(&qh, 1..=5, ()).expect("wm_base");
    let parent_surf = compositor.create_surface(&qh, ());
    let parent_xdg = wm_base.get_xdg_surface(&parent_surf, &qh, ());
    let parent_tl = parent_xdg.get_toplevel(&qh, ());
    let surf = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    host_queue.flush().expect("flush");

    let display = display_handle(&host);
    let display_ptr = host.display().id().as_ptr() as usize;
    let win = window_handle(&surf);
    let tl = Some(toplevel_ptr(&toplevel));

    let (guard, outcome) = attach_raw(display, win, tl, RawParent::Foreign("portal-handle-dead"), true);
    assert_eq!(outcome, TransientOutcome::Applied);
    assert!(guard.is_some());
    let _ = wait_for(&op_rx, |op| matches!(op, WireOp::SetModal(_)));
    assert!(has_controller(display_ptr));
    assert!(!is_display_dead(display_ptr));

    mark_display_dead(display_ptr);
    assert!(is_display_dead(display_ptr));

    let (dead_foreign_guard, dead_foreign_outcome) =
        attach_raw(display, win, tl, RawParent::Foreign("after-dead"), true);
    assert!(dead_foreign_guard.is_none());
    assert_eq!(dead_foreign_outcome, TransientOutcome::Unsupported);

    let (dead_tl_guard, dead_tl_outcome) =
        attach_raw(display, win, tl, RawParent::Toplevel(toplevel_ptr(&parent_tl)), true);
    assert!(dead_tl_guard.is_none());
    assert_eq!(dead_tl_outcome, TransientOutcome::Unsupported);

    // Clear controllers before dropping the surviving TransientGuard (matches post-run_app exit).
    shutdown();
    assert!(!has_controller(display_ptr));
    assert!(!is_display_dead(display_ptr));
    drop(guard);

    host.roundtrip().expect("roundtrip after dead teardown");
    {
        let g = log.lock().unwrap();
        assert!(!g.ops.iter().any(|op| matches!(
            op,
            WireOp::DestroyDialog(_)
                | WireOp::DestroyImported(_)
                | WireOp::DestroyImporter(_)
                | WireOp::DestroyWmDialog(_)
                | WireOp::ToplevelSetParent { .. }
        )));
        assert!(!g.ops.iter().any(|op| matches!(op, WireOp::Import { handle, .. } if handle == "after-dead")));
    }

    // Re-entering on the same display pointer after shutdown allocates a fresh live controller.
    let (re_guard, re_outcome) = attach_raw(display, win, tl, RawParent::Foreign("reentry-handle"), false);
    assert_eq!(re_outcome, TransientOutcome::Applied);
    assert!(re_guard.is_some());
    assert!(has_controller(display_ptr));
    assert!(!is_display_dead(display_ptr));
    assert_eq!(log.lock().unwrap().importer_binds, 2);

    drop(re_guard);
    shutdown();
    let new_importer_id = log.lock().unwrap().importer_id;
    let _ = wait_for(&op_rx, |op| *op == WireOp::DestroyImporter(new_importer_id));

    drop((toplevel, xdg_surf, surf, parent_tl, parent_xdg, parent_surf, wm_base, compositor, globals, host_queue, host));
    thread.join().unwrap();
    Ok(())
}

#[test]
fn mark_display_dead_survives_host_disconnect_before_shutdown_and_guard_drop() -> std::io::Result<()> {
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let MockCompositor { op_rx, thread, .. } = spawn_mock_compositor(server, true, true, None);

    let host = Connection::from_socket(client).expect("socket connection");
    let (globals, host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let qh = host_queue.handle();
    let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).expect("compositor");
    let wm_base = globals.bind::<XdgWmBase, _, _>(&qh, 1..=5, ()).expect("wm_base");
    let surf = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    host_queue.flush().expect("flush");

    let display = display_handle(&host);
    let display_ptr = host.display().id().as_ptr() as usize;
    let win = window_handle(&surf);
    let tl = Some(toplevel_ptr(&toplevel));

    let (guard, outcome) = attach_raw(display, win, tl, RawParent::Foreign("portal-disconnect"), true);
    assert_eq!(outcome, TransientOutcome::Applied);
    assert!(guard.is_some());
    let _ = wait_for(&op_rx, |op| matches!(op, WireOp::SetModal(_)));
    assert!(host.backend().last_error().is_none());

    // Simulate clean wl_display_disconnect (last_error() stays None) before shutdown/guard drop.
    mark_display_dead(display_ptr);
    drop((toplevel, xdg_surf, surf, wm_base, compositor, globals, host_queue, host));
    thread.join().unwrap();

    shutdown();
    assert!(!has_controller(display_ptr));
    drop(guard);
    Ok(())
}

#[test]
fn foreign_import_notifies_once_when_parent_later_destroyed_and_not_after_teardown() -> std::io::Result<()> {
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let MockCompositor { op_rx, thread, .. } = spawn_mock_compositor(server, true, false, Some("revoked"));

    let host = Connection::from_socket(client).expect("socket connection");
    let (globals, mut host_queue) = registry_queue_init::<HostState>(&host).expect("host globals");
    let qh = host_queue.handle();
    let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).expect("compositor");
    let wm_base = globals.bind::<XdgWmBase, _, _>(&qh, 1..=5, ()).expect("wm_base");
    let surf = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    host_queue.flush().expect("flush");

    let display = display_handle(&host);
    let win = window_handle(&surf);
    let tl = Some(toplevel_ptr(&toplevel));

    // Initial rejection remains distinct (no guard, ParentGone, no watcher armed).
    let (rejected, rejected_outcome) = attach_raw(display, win, tl, RawParent::Foreign("revoked"), false);
    assert_eq!(rejected_outcome, TransientOutcome::ParentGone);
    assert!(rejected.is_none());
    assert!(!super::needs_wake_on_read());

    // Live child receives exactly one notification when the peer revokes the export later.
    let (guard, outcome) = attach_raw(display, win, tl, RawParent::Foreign("live-parent"), false);
    assert_eq!(outcome, TransientOutcome::Applied);
    let guard = guard.expect("live guard");
    let WireOp::Import { id: imported_id, .. } =
        wait_for(&op_rx, |op| matches!(op, WireOp::Import { handle, .. } if handle == "live-parent"))
    else {
        unreachable!();
    };
    let hits = Arc::new(Mutex::new(0usize));
    let hits_cb = Arc::clone(&hits);
    guard.on_parent_lost(move || *hits_cb.lock().unwrap() += 1);
    assert!(super::needs_wake_on_read());

    send_msg(&mut server_tx, imported_id, 0, &[]).expect("send destroyed");
    send_msg(&mut server_tx, imported_id, 0, &[]).expect("send duplicate destroyed");
    let mut hs = HostState;
    host_queue.roundtrip(&mut hs).expect("read destroyed");
    assert!(super::has_pending_events());
    super::dispatch_pending();
    super::dispatch_pending();
    assert_eq!(*hits.lock().unwrap(), 1);
    assert!(!super::needs_wake_on_read());
    drop(guard);

    // Dropping the guard before dispatch suppresses any queued or subsequent notification.
    let (guard2, outcome2) = attach_raw(display, win, tl, RawParent::Foreign("teardown-parent"), false);
    assert_eq!(outcome2, TransientOutcome::Applied);
    let guard2 = guard2.expect("second guard");
    let WireOp::Import { id: imported_id2, .. } =
        wait_for(&op_rx, |op| matches!(op, WireOp::Import { handle, .. } if handle == "teardown-parent"))
    else {
        unreachable!();
    };
    let hits2 = Arc::new(Mutex::new(0usize));
    let hits2_cb = Arc::clone(&hits2);
    guard2.on_parent_lost(move || *hits2_cb.lock().unwrap() += 1);
    send_msg(&mut server_tx, imported_id2, 0, &[]).expect("send destroyed before teardown");
    host_queue.roundtrip(&mut hs).expect("read destroyed before teardown");
    drop(guard2);
    super::dispatch_pending();
    assert_eq!(*hits2.lock().unwrap(), 0);
    assert!(!super::needs_wake_on_read());

    shutdown();
    drop(server_tx);
    drop((toplevel, xdg_surf, surf, wm_base, compositor, globals, host_queue, host));
    thread.join().unwrap();
    Ok(())
}

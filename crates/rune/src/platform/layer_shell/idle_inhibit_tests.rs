use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use wayland_client::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::LayerSurface;
use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::layer_shell_machine::readiness::CloseKind;
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::OverlayOptions;

fn placement() -> Placement {
    Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    }
}

fn str_at(buf: &[u8], offset: usize) -> Option<(String, usize)> {
    let len = u32_at(buf, offset) as usize;
    let start = offset + 4;
    let padded = (len + 3) & !3;
    if len == 0 || start + padded > buf.len() {
        return None;
    }
    let s = String::from_utf8_lossy(&buf[start..start + len - 1]).into_owned();
    Some((s, start + padded))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WireEvent {
    BindManager { global_name: u32, manager_id: u32 },
    DestroyManager { manager_id: u32 },
    CreateInhibitor { manager_id: u32, inhibitor_id: u32, surface_id: u32 },
    DestroyInhibitor { inhibitor_id: u32 },
    SurfaceCommit { surface_id: u32 },
    DestroyLayer { layer_id: u32 },
    DestroySurface { surface_id: u32 },
}

#[derive(Default)]
struct WireLog {
    events: Mutex<Vec<WireEvent>>,
    notify: Condvar,
}

impl WireLog {
    fn push(&self, event: WireEvent) {
        let mut events = self.events.lock().unwrap();
        events.push(event);
        self.notify.notify_all();
    }

    fn wait_for(&self, pred: impl Fn(&[WireEvent]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut events = self.events.lock().unwrap();
        while !pred(&events) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                panic!("timed out waiting for wire event; recorded: {:?}", *events);
            };
            let (next, _) = self.notify.wait_timeout(events, remaining).unwrap();
            events = next;
        }
    }

    fn snapshot(&self) -> Vec<WireEvent> {
        self.events.lock().unwrap().clone()
    }
}

fn spawn_compositor(
    mut server: UnixStream,
    advertise_manager: bool,
    auto_configure: bool,
) -> (Arc<WireLog>, std::thread::JoinHandle<()>) {
    let log = Arc::new(WireLog::default());
    let out = log.clone();
    let handle = std::thread::spawn(move || {
        let mut registries = HashSet::<u32>::new();
        let mut compositors = HashSet::<u32>::new();
        let mut shells = HashSet::<u32>::new();
        let mut managers = HashSet::<u32>::new();
        let mut inhibitors = HashSet::<u32>::new();
        let mut surfaces = HashSet::<u32>::new();
        let mut layers = HashSet::<u32>::new();
        let mut serial = 1u32;
        let mut header = [0u8; 8];

        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let size = (word1 >> 16) as usize;
            let opcode = (word1 & 0xffff) as u16;
            if size < 8 {
                break;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                break;
            }

            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                let reg_id = u32_at(&payload, 0);
                registries.insert(reg_id);
                let mut globals: Vec<(u32, &str, u32)> = vec![
                    (1, "wl_compositor", 6),
                    (2, "zwlr_layer_shell_v1", 4),
                    (3, "wl_output", 4),
                ];
                if advertise_manager {
                    globals.push((4, "zwp_idle_inhibit_manager_v1", 1));
                }
                for (name, iface, ver) in globals {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
            } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let global_name = u32_at(&payload, 0);
                let Some((iface, after_str)) = str_at(&payload, 4) else {
                    continue;
                };
                let new_id_off = after_str + 4;
                if payload.len() < new_id_off + 4 {
                    continue;
                }
                let new_id = u32_at(&payload, new_id_off);
                match iface.as_str() {
                    "wl_compositor" => {
                        compositors.insert(new_id);
                    }
                    "zwlr_layer_shell_v1" => {
                        shells.insert(new_id);
                    }
                    "zwp_idle_inhibit_manager_v1" => {
                        managers.insert(new_id);
                        out.push(WireEvent::BindManager { global_name, manager_id: new_id });
                    }
                    _ => {}
                }
            } else if compositors.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                surfaces.insert(u32_at(&payload, 0));
            } else if shells.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                let layer_id = u32_at(&payload, 0);
                layers.insert(layer_id);
                if auto_configure {
                    let mut cfg = Vec::new();
                    push_u32(&mut cfg, serial);
                    serial += 1;
                    push_u32(&mut cfg, 200);
                    push_u32(&mut cfg, 100);
                    send_msg(&mut server, layer_id, 0, &cfg).ok();
                }
            } else if managers.contains(&sender_id) && opcode == 0 {
                managers.remove(&sender_id);
                out.push(WireEvent::DestroyManager { manager_id: sender_id });
            } else if managers.contains(&sender_id) && opcode == 1 && payload.len() >= 8 {
                let inhibitor_id = u32_at(&payload, 0);
                let surface_id = u32_at(&payload, 4);
                inhibitors.insert(inhibitor_id);
                out.push(WireEvent::CreateInhibitor {
                    manager_id: sender_id,
                    inhibitor_id,
                    surface_id,
                });
            } else if inhibitors.contains(&sender_id) && opcode == 0 {
                inhibitors.remove(&sender_id);
                out.push(WireEvent::DestroyInhibitor { inhibitor_id: sender_id });
            } else if layers.contains(&sender_id) && opcode == 7 {
                layers.remove(&sender_id);
                out.push(WireEvent::DestroyLayer { layer_id: sender_id });
            } else if surfaces.contains(&sender_id) && opcode == 6 {
                out.push(WireEvent::SurfaceCommit { surface_id: sender_id });
            } else if surfaces.contains(&sender_id) && opcode == 0 {
                surfaces.remove(&sender_id);
                out.push(WireEvent::DestroySurface { surface_id: sender_id });
            }
        }
    });
    (log, handle)
}

fn display_handle(host: &Connection) -> RawDisplayHandle {
    RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ))
}

#[test]
fn inhibitor_created_before_first_commit_and_destroyed_before_role_and_surface() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (log, server_thread) = spawn_compositor(server, true, true);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = display_handle(&host);
    let options = OverlayOptions { inhibit_idle: true, ..OverlayOptions::default() };

    let layer = LayerSurface::new(display, "awake", placement(), false, &options, None, false)
        .expect("layer surface");
    assert!(layer.supports_idle_inhibit());
    let surface_id = layer.surface.id().protocol_id();
    let layer_id = layer.layer().id().protocol_id();
    let inhibitor_weak = Arc::downgrade(
        layer
            .state
            .idle_inhibitor
            .as_ref()
            .expect("inhibitor created")
            .object_data()
            .unwrap(),
    );
    let shared_weaks = layer.globals.optional_object_data();

    drop(layer);
    assert!(inhibitor_weak.upgrade().is_none(), "inhibitor ObjectData leaked on drop");
    for (name, weak) in &shared_weaks {
        assert!(weak.upgrade().is_none(), "{name} ObjectData leaked after last holder dropped");
    }

    drop(host);
    server_thread.join().unwrap();

    let events = log.snapshot();
    let bind_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::BindManager { global_name: 4, .. }))
        .expect("manager bound");
    let create_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::CreateInhibitor { surface_id: sid, .. } if *sid == surface_id))
        .expect("inhibitor created for overlay wl_surface");
    let first_commit_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::SurfaceCommit { surface_id: sid } if *sid == surface_id))
        .expect("initial wl_surface.commit");
    let destroy_inhibitor_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::DestroyInhibitor { .. }))
        .expect("inhibitor destroyed");
    let destroy_layer_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::DestroyLayer { layer_id: lid } if *lid == layer_id))
        .expect("layer role destroyed");
    let destroy_surface_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::DestroySurface { surface_id: sid } if *sid == surface_id))
        .expect("wl_surface destroyed");
    let destroy_manager_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::DestroyManager { .. }))
        .expect("manager destroyed with last holder");

    assert!(bind_idx < create_idx, "bind before create_inhibitor: {events:?}");
    assert!(create_idx < first_commit_idx, "create_inhibitor before first commit: {events:?}");
    assert!(destroy_inhibitor_idx < destroy_layer_idx, "inhibitor destroyed before role: {events:?}");
    assert!(destroy_inhibitor_idx < destroy_surface_idx, "inhibitor destroyed before wl_surface: {events:?}");
    assert!(destroy_layer_idx < destroy_surface_idx, "role destroyed before wl_surface: {events:?}");
    assert!(destroy_surface_idx < destroy_manager_idx, "manager destroyed after surface: {events:?}");
    Ok(())
}

#[test]
fn set_inhibit_idle_toggles_without_commit_and_re_inhibits_across_hide_and_show() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (log, server_thread) = spawn_compositor(server, true, true);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = display_handle(&host);
    let default_opts = OverlayOptions::default();

    let mut first = LayerSurface::new(display, "toggle-1", placement(), false, &default_opts, None, false)
        .expect("first surface");
    let holder = first.globals_handle();
    let first_sid = first.surface.id().protocol_id();
    // Reading support must not bind the manager.
    assert!(first.supports_idle_inhibit());
    log.wait_for(|ev| ev.iter().any(|e| *e == WireEvent::SurfaceCommit { surface_id: first_sid }));
    assert!(
        !log.snapshot().iter().any(|e| matches!(e, WireEvent::BindManager { .. })),
        "reading capability must not bind manager"
    );

    // Enable -> binds manager once and creates inhibitor with no extra commit.
    assert!(first.set_inhibit_idle(true));
    assert!(first.set_inhibit_idle(true), "idempotent second enable");
    let first_inhibitor_weak = Arc::downgrade(
        first
            .state
            .idle_inhibitor
            .as_ref()
            .expect("inhibitor created")
            .object_data()
            .unwrap(),
    );
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::CreateInhibitor { .. })).count() == 1);

    // Disable -> destroys inhibitor with no extra commit.
    assert!(first.set_inhibit_idle(false));
    assert!(first.set_inhibit_idle(false), "idempotent second disable");
    assert!(first_inhibitor_weak.upgrade().is_none(), "inhibitor ObjectData dropped on disable");
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::DestroyInhibitor { .. })).count() == 1);

    // Re-enable -> reuses same manager binding and creates a second inhibitor with no extra commit.
    assert!(first.set_inhibit_idle(true));
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::CreateInhibitor { .. })).count() == 2);

    // Hide first surface and show a second with inhibit_idle: true -> reuses same manager binding.
    drop(first);
    let awake_opts = OverlayOptions { inhibit_idle: true, ..OverlayOptions::default() };
    let second = LayerSurface::new(display, "toggle-2", placement(), false, &awake_opts, None, false)
        .expect("second surface");
    let second_sid = second.surface.id().protocol_id();
    drop(second);
    drop(holder);
    drop(host);
    server_thread.join().unwrap();

    let events = log.snapshot();
    assert_eq!(
        events.iter().filter(|e| matches!(e, WireEvent::BindManager { .. })).count(),
        1,
        "manager bound at most once across toggles and hide/show: {events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| matches!(e, WireEvent::DestroyManager { .. })).count(),
        1,
        "manager destroyed once when last holder drops: {events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| matches!(e, WireEvent::SurfaceCommit { surface_id } if *surface_id == first_sid)).count(),
        1,
        "toggling inhibit_idle must send zero wl_surface.commit requests: {events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| matches!(e, WireEvent::CreateInhibitor { .. })).count(),
        3,
        "2 on first surface + 1 on re-shown second surface: {events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| matches!(e, WireEvent::DestroyInhibitor { .. })).count(),
        3,
        "every created inhibitor destroyed once: {events:?}"
    );
    let second_create = events
        .iter()
        .position(|e| matches!(e, WireEvent::CreateInhibitor { surface_id, .. } if *surface_id == second_sid))
        .expect("second surface inhibitor created");
    let second_commit = events
        .iter()
        .position(|e| matches!(e, WireEvent::SurfaceCommit { surface_id } if *surface_id == second_sid))
        .expect("second surface initial commit");
    assert!(second_create < second_commit, "re-shown surface creates inhibitor before its first commit");
    Ok(())
}

#[test]
fn nothing_bound_or_sent_without_manager_or_when_never_asked() -> std::io::Result<()> {
    // Case A: compositor advertises manager, overlay never asks.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, server_thread) = spawn_compositor(server, true, true);
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions::default();
        let mut layer = LayerSurface::new(display, "never-asked", placement(), false, &opts, None, false)
            .expect("layer surface");
        assert!(layer.supports_idle_inhibit());
        assert!(layer.set_inhibit_idle(false));
        drop(layer);
        drop(host);
        server_thread.join().unwrap();

        let events = log.snapshot();
        assert!(!events.iter().any(|e| matches!(e, WireEvent::BindManager { .. })), "must not bind: {events:?}");
        assert!(!events.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { .. })), "must not create: {events:?}");
    }

    // Case B: compositor does not advertise manager, overlay asks and toggles.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, server_thread) = spawn_compositor(server, false, true);
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions { inhibit_idle: true, ..OverlayOptions::default() };
        let mut layer = LayerSurface::new(display, "no-manager", placement(), false, &opts, None, false)
            .expect("layer surface succeeds without idle inhibit manager");
        assert!(!layer.supports_idle_inhibit());
        assert!(!layer.set_inhibit_idle(true));
        assert!(!layer.set_inhibit_idle(false));
        assert!(!layer.set_inhibit_idle(true));
        drop(layer);
        drop(host);
        server_thread.join().unwrap();

        let events = log.snapshot();
        assert!(!events.iter().any(|e| matches!(e, WireEvent::BindManager { .. })), "must not bind: {events:?}");
        assert!(!events.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { .. })), "must not create: {events:?}");
        assert!(!events.iter().any(|e| matches!(e, WireEvent::DestroyInhibitor { .. })), "must not destroy: {events:?}");
    }
    Ok(())
}

#[test]
fn manager_withdrawal_keeps_existing_inhibitor_blocks_new_ones_and_recovers_on_readvertise() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (log, server_thread) = spawn_compositor(server, true, true);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = display_handle(&host);
    let opts = OverlayOptions { inhibit_idle: true, ..OverlayOptions::default() };

    let mut layer = LayerSurface::new(display, "withdraw", placement(), false, &opts, None, false)
        .expect("layer surface");
    let reg_id = layer.globals.registry_id().protocol_id();
    let first_inhibitor_id = layer.state.idle_inhibitor.as_ref().expect("inhibitor 1").id().protocol_id();
    log.wait_for(|ev| ev.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { inhibitor_id, .. } if *inhibitor_id == first_inhibitor_id)));

    // Compositor withdraws zwp_idle_inhibit_manager_v1 (global 4).
    send_msg(&mut server_tx, reg_id, 1, &4u32.to_ne_bytes())?;
    host_read_once(&host);
    assert!(!layer.supports_idle_inhibit(), "withdrawn manager reports Unsupported");
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::DestroyManager { .. })).count() == 1);

    // Existing inhibitor must stay valid across global_remove and repeated enable asks.
    assert!(layer.state.idle_inhibitor.is_some(), "inhibitor made before global_remove stays valid");
    assert!(!layer.set_inhibit_idle(true), "still Unsupported while withdrawn");
    assert!(layer.state.idle_inhibitor.is_some(), "existing inhibitor still held");

    // Releasing destroys the pre-withdrawal inhibitor once; asking again while withdrawn creates none.
    assert!(!layer.set_inhibit_idle(false));
    assert!(layer.state.idle_inhibitor.is_none());
    log.wait_for(|ev| ev.iter().any(|e| *e == WireEvent::DestroyInhibitor { inhibitor_id: first_inhibitor_id }));
    assert!(!layer.set_inhibit_idle(true), "no inhibitor created while manager withdrawn");
    assert!(layer.state.idle_inhibitor.is_none());

    // Compositor re-advertises zwp_idle_inhibit_manager_v1 as global 12.
    let mut announce = Vec::new();
    push_u32(&mut announce, 12);
    push_str(&mut announce, "zwp_idle_inhibit_manager_v1");
    push_u32(&mut announce, 1);
    send_msg(&mut server_tx, reg_id, 0, &announce)?;
    host_read_once(&host);

    // Reading support detects it without binding yet.
    assert!(layer.supports_idle_inhibit());
    assert_eq!(
        log.snapshot().iter().filter(|e| matches!(e, WireEvent::BindManager { .. })).count(),
        1,
        "supports_idle_inhibit must not bind replacement manager"
    );

    // Asking now binds replacement global 12 and creates a fresh inhibitor.
    assert!(layer.set_inhibit_idle(true));
    assert!(layer.state.idle_inhibitor.is_some());
    log.wait_for(|ev| ev.iter().any(|e| matches!(e, WireEvent::BindManager { global_name: 12, .. })));
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::CreateInhibitor { .. })).count() == 2);

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();

    let events = log.snapshot();
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::BindManager { .. })).count(), 2);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::DestroyManager { .. })).count(), 2);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::CreateInhibitor { .. })).count(), 2);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::DestroyInhibitor { .. })).count(), 2);
    Ok(())
}

#[test]
fn ordering_of_ask_let_go_configure_closed_and_withdrawal_destroys_at_most_once() -> std::io::Result<()> {
    // Subcase 1: ask before configure, configure arrives, closed arrives, post-closed ask, drop.
    {
        let (client, server) = UnixStream::pair()?;
        let mut server_tx = server.try_clone()?;
        let (log, server_thread) = spawn_compositor(server, true, false);
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions::default();

        let mut layer = LayerSurface::new(display, "order-1", placement(), false, &opts, None, false)
            .expect("unconfigured layer");
        let layer_id = layer.layer().id().protocol_id();
        assert!(!layer.is_configured());
        assert!(layer.set_inhibit_idle(true), "ask before configure");

        // Send configure, dispatch -> still holds the same single inhibitor.
        let mut cfg = Vec::new();
        push_u32(&mut cfg, 1);
        push_u32(&mut cfg, 200);
        push_u32(&mut cfg, 100);
        send_msg(&mut server_tx, layer_id, 0, &cfg)?;
        host_read_once(&host);
        let _ = layer.dispatch();
        assert!(layer.is_configured());
        assert!(layer.state.idle_inhibitor.is_some());

        // Compositor sends zwlr_layer_surface_v1.closed -> inhibitor destroyed once.
        send_msg(&mut server_tx, layer_id, 1, &[])?;
        host_read_once(&host);
        let _ = layer.dispatch();
        // Finish the close-sync roundtrip so readiness transitions to Ended(Closed).
        host_read_once(&host);
        let changes = layer.dispatch();
        assert_eq!(changes.closed, Some(CloseKind::Closed));
        assert!(layer.state.idle_inhibitor.is_none());

        // Post-closed asks must not create a new inhibitor.
        let _ = layer.set_inhibit_idle(true);
        let _ = layer.set_inhibit_idle(false);
        assert!(layer.state.idle_inhibitor.is_none());

        drop(layer);
        drop(host);
        drop(server_tx);
        server_thread.join().unwrap();

        assert_wire_invariants(&log.snapshot());
    }

    // Subcase 2: inhibitor created before initial commit, closed arrives before configure, drop.
    {
        let (client, server) = UnixStream::pair()?;
        let mut server_tx = server.try_clone()?;
        let (log, server_thread) = spawn_compositor(server, true, false);
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions { inhibit_idle: true, ..OverlayOptions::default() };

        let mut layer = LayerSurface::new(display, "order-2", placement(), false, &opts, None, false)
            .expect("unconfigured awake layer");
        let layer_id = layer.layer().id().protocol_id();
        let reg_id = layer.globals.registry_id().protocol_id();

        // Withdraw manager and close surface before configure ever arrives.
        send_msg(&mut server_tx, reg_id, 1, &4u32.to_ne_bytes())?;
        send_msg(&mut server_tx, layer_id, 1, &[])?;
        host_read_once(&host);
        let _ = layer.dispatch();
        assert!(layer.state.idle_inhibitor.is_none());

        let _ = layer.set_inhibit_idle(true);
        drop(layer);
        drop(host);
        drop(server_tx);
        server_thread.join().unwrap();

        assert_wire_invariants(&log.snapshot());
    }

    Ok(())
}

/// Checks wire-level invariants on every recorded event stream: at most one live inhibitor per
/// surface at any point, every created inhibitor is destroyed exactly once, and every inhibitor
/// is destroyed strictly before its surface role and `wl_surface`.
fn assert_wire_invariants(events: &[WireEvent]) {
    let mut live_inhibitors = HashSet::<u32>::new();
    let mut destroyed_inhibitors = HashSet::<u32>::new();
    let mut surface_active_inhibitor = HashMap::<u32, u32>::new();
    let mut destroyed_surfaces = HashSet::<u32>::new();
    let mut created = 0usize;
    let mut destroyed = 0usize;

    for ev in events {
        match *ev {
            WireEvent::CreateInhibitor { inhibitor_id, surface_id, .. } => {
                assert!(!destroyed_surfaces.contains(&surface_id), "created after surface destroy: {events:?}");
                assert!(
                    surface_active_inhibitor.insert(surface_id, inhibitor_id).is_none(),
                    "surface {surface_id} held two inhibitors at once: {events:?}"
                );
                assert!(live_inhibitors.insert(inhibitor_id));
                created += 1;
            }
            WireEvent::DestroyInhibitor { inhibitor_id } => {
                assert!(live_inhibitors.remove(&inhibitor_id), "destroyed non-live inhibitor {inhibitor_id}: {events:?}");
                assert!(destroyed_inhibitors.insert(inhibitor_id), "destroyed inhibitor twice: {events:?}");
                surface_active_inhibitor.retain(|_, id| *id != inhibitor_id);
                destroyed += 1;
            }
            WireEvent::DestroyLayer { .. } => {
                assert!(live_inhibitors.is_empty(), "inhibitor still alive when role destroyed: {events:?}");
            }
            WireEvent::DestroySurface { surface_id } => {
                assert!(!surface_active_inhibitor.contains_key(&surface_id), "inhibitor still alive when surface destroyed: {events:?}");
                destroyed_surfaces.insert(surface_id);
            }
            WireEvent::BindManager { .. } | WireEvent::DestroyManager { .. } | WireEvent::SurfaceCommit { .. } => {}
        }
    }
    assert_eq!(created, destroyed, "every created inhibitor must be destroyed once: {events:?}");
    assert!(live_inhibitors.is_empty());
}

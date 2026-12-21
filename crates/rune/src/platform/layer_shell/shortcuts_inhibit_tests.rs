use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::LayerSurface;
use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::layer_shell_machine::readiness::CloseKind;
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::{KeyPolicy, OverlayInput, OverlayOptions};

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
    BindSeat { seat_id: u32 },
    ReleaseSeat { seat_id: u32 },
    GetKeyboard { seat_id: u32, keyboard_id: u32 },
    ReleaseKeyboard { keyboard_id: u32 },
    BindManager { global_name: u32, manager_id: u32 },
    DestroyManager { manager_id: u32 },
    CreateInhibitor { manager_id: u32, inhibitor_id: u32, surface_id: u32, seat_id: u32 },
    DestroyInhibitor { inhibitor_id: u32 },
    SetKeyboardInteractivity { layer_id: u32, mode: u32 },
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
        let deadline = crate::time::now() + Duration::from_secs(2);
        let mut events = self.events.lock().unwrap();
        while !pred(&events) {
            let Some(remaining) = deadline.checked_duration_since(crate::time::now()) else {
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

struct CompositorConfig {
    advertise_manager: bool,
    advertise_seat: bool,
    layer_shell_version: u32,
    auto_configure: bool,
    send_active_on_inhibit: bool,
}

impl Default for CompositorConfig {
    fn default() -> Self {
        Self {
            advertise_manager: true,
            advertise_seat: true,
            layer_shell_version: 4,
            auto_configure: true,
            send_active_on_inhibit: true,
        }
    }
}

fn spawn_compositor(
    mut server: UnixStream,
    cfg: CompositorConfig,
) -> (Arc<WireLog>, std::thread::JoinHandle<()>) {
    let log = Arc::new(WireLog::default());
    let out = log.clone();
    let handle = std::thread::spawn(move || {
        let mut registries = HashSet::<u32>::new();
        let mut compositors = HashSet::<u32>::new();
        let mut shells = HashSet::<u32>::new();
        let mut seats = HashSet::<u32>::new();
        let mut keyboards = HashSet::<u32>::new();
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
                    (2, "zwlr_layer_shell_v1", cfg.layer_shell_version),
                    (3, "wl_output", 4),
                ];
                if cfg.advertise_seat {
                    globals.push((4, "wl_seat", 8));
                }
                if cfg.advertise_manager {
                    globals.push((5, "zwp_keyboard_shortcuts_inhibit_manager_v1", 1));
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
                    "wl_seat" => {
                        seats.insert(new_id);
                        out.push(WireEvent::BindSeat { seat_id: new_id });
                        // Advertise Pointer (1) | Keyboard (2).
                        send_msg(&mut server, new_id, 0, &3u32.to_ne_bytes()).ok();
                    }
                    "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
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
                if cfg.auto_configure {
                    let mut c = Vec::new();
                    push_u32(&mut c, serial);
                    serial += 1;
                    push_u32(&mut c, 200);
                    push_u32(&mut c, 100);
                    send_msg(&mut server, layer_id, 0, &c).ok();
                }
            } else if seats.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                let keyboard_id = u32_at(&payload, 0);
                keyboards.insert(keyboard_id);
                out.push(WireEvent::GetKeyboard { seat_id: sender_id, keyboard_id });
            } else if seats.contains(&sender_id) && opcode == 3 {
                seats.remove(&sender_id);
                out.push(WireEvent::ReleaseSeat { seat_id: sender_id });
            } else if keyboards.contains(&sender_id) && opcode == 0 {
                keyboards.remove(&sender_id);
                out.push(WireEvent::ReleaseKeyboard { keyboard_id: sender_id });
            } else if managers.contains(&sender_id) && opcode == 0 {
                managers.remove(&sender_id);
                out.push(WireEvent::DestroyManager { manager_id: sender_id });
            } else if managers.contains(&sender_id) && opcode == 1 && payload.len() >= 12 {
                let inhibitor_id = u32_at(&payload, 0);
                let surface_id = u32_at(&payload, 4);
                let seat_id = u32_at(&payload, 8);
                inhibitors.insert(inhibitor_id);
                out.push(WireEvent::CreateInhibitor {
                    manager_id: sender_id,
                    inhibitor_id,
                    surface_id,
                    seat_id,
                });
                if cfg.send_active_on_inhibit {
                    send_msg(&mut server, inhibitor_id, 0, &[]).ok();
                }
            } else if inhibitors.contains(&sender_id) && opcode == 0 {
                inhibitors.remove(&sender_id);
                out.push(WireEvent::DestroyInhibitor { inhibitor_id: sender_id });
            } else if layers.contains(&sender_id) && opcode == 4 && payload.len() >= 4 {
                out.push(WireEvent::SetKeyboardInteractivity {
                    layer_id: sender_id,
                    mode: u32_at(&payload, 0),
                });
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

fn has_live_inhibitor(layer: &LayerSurface) -> bool {
    crate::sync::lock_unpoisoned(&layer.state.shortcuts_inhibit).inhibitor.is_some()
}

fn inhibitor_proto_id(layer: &LayerSurface) -> u32 {
    crate::sync::lock_unpoisoned(&layer.state.shortcuts_inhibit)
        .inhibitor
        .as_ref()
        .expect("live shortcuts inhibitor")
        .id()
        .protocol_id()
}

#[test]
fn inhibit_shortcuts_binds_manager_once_uses_surface_seat_and_destroys_before_keyboard_seat_role_and_surface()
-> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (log, server_thread) = spawn_compositor(server, CompositorConfig::default());
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = display_handle(&host);
    let options = OverlayOptions {
        keys: KeyPolicy::Exclusive,
        inhibit_shortcuts: true,
        ..OverlayOptions::default()
    };

    let mut layer = LayerSurface::new(display, "shortcuts-1", placement(), false, &options, None, false)
        .expect("layer surface");
    assert!(layer.supports_shortcuts_inhibit());
    let surface_id = layer.surface.id().protocol_id();
    let seat_id = layer.seat().expect("bound wl_seat").id().protocol_id();
    let layer_id = layer.layer().id().protocol_id();
    let inhibitor_id = inhibitor_proto_id(&layer);

    // Wait for initial creation + wl_seat capabilities, then dispatch so wl_keyboard is bound
    // and the compositor's `active` / `inactive` events are handled cleanly.
    log.wait_for(|ev| {
        ev.iter().any(|e| {
            matches!(
                e,
                WireEvent::CreateInhibitor { inhibitor_id: id, surface_id: sid, seat_id: seat, .. }
                if *id == inhibitor_id && *sid == surface_id && *seat == seat_id
            )
        })
    });
    send_msg(&mut server_tx, inhibitor_id, 1, &[])?;
    host_read_once(&host);
    let _ = layer.dispatch();
    log.wait_for(|ev| ev.iter().any(|e| matches!(e, WireEvent::GetKeyboard { seat_id: s, .. } if *s == seat_id)));

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();

    let events = log.snapshot();
    assert_wire_invariants(&events);

    let bind_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::BindManager { global_name: 5, .. }))
        .expect("BindManager");
    let create_idx = events
        .iter()
        .position(|e| {
            matches!(
                e,
                WireEvent::CreateInhibitor { inhibitor_id: id, surface_id: sid, seat_id: seat, .. }
                if *id == inhibitor_id && *sid == surface_id && *seat == seat_id
            )
        })
        .expect("CreateInhibitor with surface's own seat");
    let first_commit_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::SurfaceCommit { surface_id: sid } if *sid == surface_id))
        .expect("initial SurfaceCommit");
    let destroy_inhibitor_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::DestroyInhibitor { inhibitor_id: id } if *id == inhibitor_id))
        .expect("DestroyInhibitor");
    let release_kbd_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::ReleaseKeyboard { .. }))
        .expect("ReleaseKeyboard");
    let release_seat_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::ReleaseSeat { seat_id: s } if *s == seat_id))
        .expect("ReleaseSeat");
    let destroy_layer_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::DestroyLayer { layer_id: lid } if *lid == layer_id))
        .expect("DestroyLayer");
    let destroy_surface_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::DestroySurface { surface_id: sid } if *sid == surface_id))
        .expect("DestroySurface");
    let destroy_manager_idx = events
        .iter()
        .position(|e| matches!(e, WireEvent::DestroyManager { .. }))
        .expect("DestroyManager on last holder drop");

    assert!(bind_idx < create_idx);
    assert!(create_idx < first_commit_idx, "inhibitor created before initial commit");
    assert!(destroy_inhibitor_idx < release_kbd_idx, "inhibitor destroyed before wl_keyboard.release");
    assert!(release_kbd_idx < release_seat_idx, "wl_keyboard released before wl_seat.release");
    assert!(destroy_layer_idx < destroy_surface_idx, "role destroyed before wl_surface.destroy");
    assert!(destroy_surface_idx < release_seat_idx, "shared wl_seat released with SharedGlobals after wl_surface.destroy");
    assert!(release_seat_idx < destroy_manager_idx, "shared wl_seat released before shared manager destroy");
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::BindManager { .. })).count(), 1);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::DestroyManager { .. })).count(), 1);
    Ok(())
}

#[test]
fn set_inhibit_shortcuts_toggles_without_commit_and_re_inhibits_across_hide_and_show() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (log, server_thread) = spawn_compositor(server, CompositorConfig::default());
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = display_handle(&host);
    let on_demand = OverlayOptions { keys: KeyPolicy::OnDemand, ..OverlayOptions::default() };

    let mut first = LayerSurface::new(display, "toggle-1", placement(), false, &on_demand, None, false)
        .expect("first surface");
    let first_surface_id = first.surface.id().protocol_id();
    let first_seat_id = first.seat().expect("seat 1").id().protocol_id();
    log.wait_for(|ev| ev.contains(&WireEvent::SurfaceCommit { surface_id: first_surface_id }));

    // Reading support must not bind the manager.
    assert!(first.supports_shortcuts_inhibit());
    assert_eq!(
        log.snapshot().iter().filter(|e| matches!(e, WireEvent::BindManager { .. })).count(),
        0,
        "supports_shortcuts_inhibit must read registry without binding manager"
    );

    let commits_before_toggles = log.snapshot().len();

    // Enable -> binds manager once and creates inhibitor without committing.
    assert!(first.set_inhibit_shortcuts(true));
    assert!(first.set_inhibit_shortcuts(true), "idempotent second enable");
    let first_inhibitor_id = inhibitor_proto_id(&first);
    log.wait_for(|ev| {
        ev.iter().any(|e| {
            matches!(
                e,
                WireEvent::CreateInhibitor { inhibitor_id, surface_id, seat_id, .. }
                if *inhibitor_id == first_inhibitor_id && *surface_id == first_surface_id && *seat_id == first_seat_id
            )
        })
    });

    // Disable -> destroys inhibitor without committing.
    assert!(first.set_inhibit_shortcuts(false));
    assert!(first.set_inhibit_shortcuts(false), "idempotent second disable");
    assert!(!has_live_inhibitor(&first));
    log.wait_for(|ev| ev.contains(&WireEvent::DestroyInhibitor { inhibitor_id: first_inhibitor_id }));

    // Re-enable on same surface -> creates a second inhibitor without rebinding the manager.
    assert!(first.set_inhibit_shortcuts(true));
    let second_inhibitor_id = inhibitor_proto_id(&first);
    log.wait_for(|ev| {
        ev.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { inhibitor_id, .. } if *inhibitor_id == second_inhibitor_id))
    });

    let commits_during_toggles = log.snapshot()[commits_before_toggles..]
        .iter()
        .filter(|e| matches!(e, WireEvent::SurfaceCommit { surface_id } if *surface_id == first_surface_id))
        .count();
    assert_eq!(commits_during_toggles, 0, "toggling inhibit_shortcuts must send zero wl_surface.commit requests");

    // Hide first surface and show a second with inhibit_shortcuts: true -> reuses same manager binding.
    let globals_keepalive = first.globals_handle();
    drop(first);
    let opts2 = OverlayOptions {
        keys: KeyPolicy::OnDemand,
        inhibit_shortcuts: true,
        ..OverlayOptions::default()
    };
    let second = LayerSurface::new(display, "toggle-2", placement(), false, &opts2, None, false)
        .expect("second surface");
    let second_surface_id = second.surface.id().protocol_id();
    let second_seat_id = second.seat().expect("seat 2").id().protocol_id();
    assert_eq!(first_seat_id, second_seat_id, "second surface reuses shared wl_seat");
    log.wait_for(|ev| {
        ev.iter().any(|e| {
            matches!(
                e,
                WireEvent::CreateInhibitor { surface_id, seat_id, .. }
                if *surface_id == second_surface_id && *seat_id == second_seat_id
            )
        })
    });

    drop(second);
    drop(globals_keepalive);
    drop(host);
    server_thread.join().unwrap();

    let events = log.snapshot();
    assert_wire_invariants(&events);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::BindManager { .. })).count(), 1);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::CreateInhibitor { .. })).count(), 3);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::DestroyInhibitor { .. })).count(), 3);
    Ok(())
}

#[test]
fn never_asked_absent_manager_and_no_keys_bind_and_send_nothing() -> std::io::Result<()> {
    // Case 1: manager advertised, key-taking surface, never asked -> binds and sends nothing.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, server_thread) = spawn_compositor(server, CompositorConfig::default());
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions { keys: KeyPolicy::Exclusive, ..OverlayOptions::default() };
        let mut layer = LayerSurface::new(display, "never-asked", placement(), false, &opts, None, false)
            .expect("layer surface");
        assert!(layer.supports_shortcuts_inhibit());
        assert!(layer.set_inhibit_shortcuts(false));
        drop(layer);
        drop(host);
        server_thread.join().unwrap();

        let events = log.snapshot();
        assert!(!events.iter().any(|e| matches!(e, WireEvent::BindManager { .. })));
        assert!(!events.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { .. })));
    }

    // Case 2: manager absent -> reports Unsupported and sends nothing.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, server_thread) = spawn_compositor(
            server,
            CompositorConfig { advertise_manager: false, ..CompositorConfig::default() },
        );
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions {
            keys: KeyPolicy::Exclusive,
            inhibit_shortcuts: true,
            ..OverlayOptions::default()
        };
        let mut layer = LayerSurface::new(display, "no-mgr", placement(), false, &opts, None, false)
            .expect("layer surface");
        assert!(!layer.supports_shortcuts_inhibit());
        assert!(!layer.set_inhibit_shortcuts(true));
        assert!(!layer.set_inhibit_shortcuts(false));
        assert!(!has_live_inhibitor(&layer));
        drop(layer);
        drop(host);
        server_thread.join().unwrap();

        let events = log.snapshot();
        assert!(!events.iter().any(|e| matches!(e, WireEvent::BindManager { .. })));
        assert!(!events.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { .. })));
    }

    // Case 3: manager advertised, KeyPolicy::None + OverlayInput::All (binds a wl_seat for pointer
    // only!) -> reports Unsupported, binds NO manager, sends NO inhibitor.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, server_thread) = spawn_compositor(server, CompositorConfig::default());
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions {
            keys: KeyPolicy::None,
            input: OverlayInput::All,
            inhibit_shortcuts: true,
            ..OverlayOptions::default()
        };
        let mut layer = LayerSurface::new(display, "no-keys", placement(), true, &opts, None, false)
            .expect("layer surface");
        assert!(layer.seat().is_some(), "pointer input still binds wl_seat");
        assert!(!layer.supports_shortcuts_inhibit(), "KeyPolicy::None must report Unsupported");
        assert!(!layer.set_inhibit_shortcuts(true));
        assert!(!layer.set_inhibit_shortcuts(false));
        assert!(!has_live_inhibitor(&layer));
        drop(layer);
        drop(host);
        server_thread.join().unwrap();

        let events = log.snapshot();
        assert!(!events.iter().any(|e| matches!(e, WireEvent::BindManager { .. })));
        assert!(!events.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { .. })));
    }

    // Case 4: manager advertised, KeyPolicy::OnDemand on layer-shell v3 (cannot take keys) ->
    // reports Unsupported, binds NO manager, sends NO inhibitor.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, server_thread) = spawn_compositor(
            server,
            CompositorConfig { layer_shell_version: 3, ..CompositorConfig::default() },
        );
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions {
            keys: KeyPolicy::OnDemand,
            inhibit_shortcuts: true,
            ..OverlayOptions::default()
        };
        let mut layer = LayerSurface::new(display, "v3-ondemand", placement(), false, &opts, None, false)
            .expect("layer surface");
        assert!(!layer.supports_shortcuts_inhibit());
        assert!(!layer.set_inhibit_shortcuts(true));
        assert!(!has_live_inhibitor(&layer));
        drop(layer);
        drop(host);
        server_thread.join().unwrap();

        let events = log.snapshot();
        assert!(!events.iter().any(|e| matches!(e, WireEvent::BindManager { .. })));
        assert!(!events.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { .. })));
    }

    // Case 5: manager advertised, no wl_seat global -> reports Unsupported, binds NO manager.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, server_thread) = spawn_compositor(
            server,
            CompositorConfig { advertise_seat: false, ..CompositorConfig::default() },
        );
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions {
            keys: KeyPolicy::Exclusive,
            inhibit_shortcuts: true,
            ..OverlayOptions::default()
        };
        let mut layer = LayerSurface::new(display, "no-seat", placement(), false, &opts, None, false)
            .expect("layer surface");
        assert!(!layer.supports_shortcuts_inhibit());
        assert!(!layer.set_inhibit_shortcuts(true));
        assert!(!has_live_inhibitor(&layer));
        drop(layer);
        drop(host);
        server_thread.join().unwrap();

        let events = log.snapshot();
        assert!(!events.iter().any(|e| matches!(e, WireEvent::BindManager { .. })));
        assert!(!events.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { .. })));
    }

    Ok(())
}

#[test]
fn manager_withdrawal_keeps_existing_inhibitor_blocks_new_ones_and_recovers_on_readvertise()
-> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (log, server_thread) = spawn_compositor(server, CompositorConfig::default());
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = display_handle(&host);
    let opts = OverlayOptions {
        keys: KeyPolicy::Exclusive,
        inhibit_shortcuts: true,
        ..OverlayOptions::default()
    };

    let mut layer = LayerSurface::new(display, "withdraw", placement(), false, &opts, None, false)
        .expect("layer surface");
    let reg_id = layer.globals.registry_id().protocol_id();
    let first_inhibitor_id = inhibitor_proto_id(&layer);
    log.wait_for(|ev| {
        ev.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { inhibitor_id, .. } if *inhibitor_id == first_inhibitor_id))
    });

    // Compositor withdraws zwp_keyboard_shortcuts_inhibit_manager_v1 (global 5).
    send_msg(&mut server_tx, reg_id, 1, &5u32.to_ne_bytes())?;
    host_read_once(&host);
    assert!(!layer.supports_shortcuts_inhibit(), "withdrawn manager reports Unsupported");
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::DestroyManager { .. })).count() == 1);

    // Existing inhibitor stays valid across global_remove and repeated enable asks.
    assert!(has_live_inhibitor(&layer));
    assert!(!layer.set_inhibit_shortcuts(true));
    assert!(has_live_inhibitor(&layer));

    // Releasing destroys the pre-withdrawal inhibitor once; asking while withdrawn creates none.
    assert!(!layer.set_inhibit_shortcuts(false));
    assert!(!has_live_inhibitor(&layer));
    log.wait_for(|ev| ev.contains(&WireEvent::DestroyInhibitor { inhibitor_id: first_inhibitor_id }));
    assert!(!layer.set_inhibit_shortcuts(true));
    assert!(!has_live_inhibitor(&layer));

    // Compositor re-advertises zwp_keyboard_shortcuts_inhibit_manager_v1 as global 12.
    let mut announce = Vec::new();
    push_u32(&mut announce, 12);
    push_str(&mut announce, "zwp_keyboard_shortcuts_inhibit_manager_v1");
    push_u32(&mut announce, 1);
    send_msg(&mut server_tx, reg_id, 0, &announce)?;
    host_read_once(&host);

    // Reading support detects it without binding yet.
    assert!(layer.supports_shortcuts_inhibit());
    assert_eq!(
        log.snapshot().iter().filter(|e| matches!(e, WireEvent::BindManager { .. })).count(),
        1,
        "supports_shortcuts_inhibit must not bind replacement manager"
    );

    // Asking binds replacement global 12 and creates a fresh inhibitor.
    assert!(layer.set_inhibit_shortcuts(true));
    assert!(has_live_inhibitor(&layer));
    log.wait_for(|ev| ev.iter().any(|e| matches!(e, WireEvent::BindManager { global_name: 12, .. })));
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::CreateInhibitor { .. })).count() == 2);

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();

    let events = log.snapshot();
    assert_wire_invariants(&events);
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
        let (log, server_thread) = spawn_compositor(
            server,
            CompositorConfig { auto_configure: false, ..CompositorConfig::default() },
        );
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions { keys: KeyPolicy::Exclusive, ..OverlayOptions::default() };

        let mut layer = LayerSurface::new(display, "order-1", placement(), false, &opts, None, false)
            .expect("unconfigured layer");
        let layer_id = layer.layer().id().protocol_id();
        assert!(!layer.is_configured());
        assert!(layer.set_inhibit_shortcuts(true), "ask before configure");
        assert!(has_live_inhibitor(&layer));

        // Send configure -> still holds the same single inhibitor.
        let mut cfg = Vec::new();
        push_u32(&mut cfg, 1);
        push_u32(&mut cfg, 200);
        push_u32(&mut cfg, 100);
        send_msg(&mut server_tx, layer_id, 0, &cfg)?;
        host_read_once(&host);
        let _ = layer.dispatch();
        assert!(layer.is_configured());
        assert!(has_live_inhibitor(&layer));

        // Compositor sends zwlr_layer_surface_v1.closed -> inhibitor destroyed once.
        // Async server events (wl_seat.capabilities / inhibitor.active) may arrive ahead of the
        // CloseSync wl_callback.done reply, so pump until the close sync finishes.
        send_msg(&mut server_tx, layer_id, 1, &[])?;
        let mut closed = None;
        for _ in 0..8 {
            host_read_once(&host);
            let changes = layer.dispatch();
            if changes.closed.is_some() {
                closed = changes.closed;
                break;
            }
        }
        assert_eq!(closed, Some(CloseKind::Closed));
        assert!(!has_live_inhibitor(&layer));

        // Post-closed asks must not create a new inhibitor.
        let _ = layer.set_inhibit_shortcuts(true);
        let _ = layer.set_inhibit_shortcuts(false);
        assert!(!has_live_inhibitor(&layer));

        drop(layer);
        drop(host);
        drop(server_tx);
        server_thread.join().unwrap();

        assert_wire_invariants(&log.snapshot());
    }

    // Subcase 2: inhibitor created before initial commit, manager withdrawn and closed before configure.
    {
        let (client, server) = UnixStream::pair()?;
        let mut server_tx = server.try_clone()?;
        let (log, server_thread) = spawn_compositor(
            server,
            CompositorConfig { auto_configure: false, ..CompositorConfig::default() },
        );
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions {
            keys: KeyPolicy::Exclusive,
            inhibit_shortcuts: true,
            ..OverlayOptions::default()
        };

        let mut layer = LayerSurface::new(display, "order-2", placement(), false, &opts, None, false)
            .expect("unconfigured layer");
        let layer_id = layer.layer().id().protocol_id();
        let reg_id = layer.globals.registry_id().protocol_id();

        send_msg(&mut server_tx, reg_id, 1, &5u32.to_ne_bytes())?;
        send_msg(&mut server_tx, layer_id, 1, &[])?;
        host_read_once(&host);
        let _ = layer.dispatch();
        assert!(!has_live_inhibitor(&layer));

        let _ = layer.set_inhibit_shortcuts(true);
        drop(layer);
        drop(host);
        drop(server_tx);
        server_thread.join().unwrap();

        assert_wire_invariants(&log.snapshot());
    }

    Ok(())
}

#[test]
fn watchdog_stall_release_destroys_shortcuts_inhibitor_and_recovers_on_request_keys() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (log, server_thread) = spawn_compositor(server, CompositorConfig::default());
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = display_handle(&host);
    let opts = OverlayOptions {
        keys: KeyPolicy::Exclusive,
        inhibit_shortcuts: true,
        ..OverlayOptions::default()
    };

    let mut layer = LayerSurface::new(display, "watchdog-inhibit", placement(), false, &opts, None, true)
        .expect("exclusive layer surface");
    let layer_id = layer.layer().id().protocol_id();
    let first_inhibitor_id = inhibitor_proto_id(&layer);
    log.wait_for(|ev| {
        ev.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { inhibitor_id, .. } if *inhibitor_id == first_inhibitor_id))
    });

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    layer.watch_exclusive_keys_with_stall(
        Arc::new(move || {
            w.fetch_add(1, Ordering::Release);
        }),
        true,
        Duration::from_millis(60),
    );
    // Simulate a compositor that holds keyboard focus without emitting wl_keyboard.leave.
    layer.state.keyboard_focus = super::keyboard::FocusState::Focused;

    let mut released = false;
    for _ in 0..200 {
        if layer
            .key_watchdog
            .as_ref()
            .is_some_and(super::key_watchdog::KeyWatchdog::is_released_pending)
            && wakes.load(Ordering::Acquire) >= 1
        {
            released = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(released, "watchdog must release exclusive keys and wake loop after stall timeout");

    // While the loop is still stalled (before dispatch), the watchdog must already have sent
    // zwp_keyboard_shortcuts_inhibitor_v1.destroy and set_keyboard_interactivity(None).
    log.wait_for(|ev| {
        ev.contains(&WireEvent::DestroyInhibitor { inhibitor_id: first_inhibitor_id })
            && ev.contains(&WireEvent::SetKeyboardInteractivity { layer_id, mode: 0 })
    });
    assert!(!has_live_inhibitor(&layer));

    // When the event loop resumes, dispatch delivers blur and does not double-destroy.
    let changes = layer.dispatch();
    assert!(changes.input.iter().any(|ev| matches!(ev, super::Input::Focus(false))));
    assert!(!layer.has_keyboard_focus());

    // Calling request_keys() while inhibit_shortcuts is still true restores a fresh inhibitor.
    assert!(layer.request_keys(), "compositor sent no leave so request_keys refocuses immediately");
    assert!(has_live_inhibitor(&layer));
    let second_inhibitor_id = inhibitor_proto_id(&layer);
    assert_ne!(second_inhibitor_id, first_inhibitor_id);
    log.wait_for(|ev| {
        ev.iter().any(|e| matches!(e, WireEvent::CreateInhibitor { inhibitor_id, .. } if *inhibitor_id == second_inhibitor_id))
    });

    drop(layer);
    drop(host);
    server_thread.join().unwrap();

    let events = log.snapshot();
    assert_wire_invariants(&events);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::CreateInhibitor { .. })).count(), 2);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::DestroyInhibitor { .. })).count(), 2);
    Ok(())
}

/// Checks wire-level invariants on every recorded event stream: at most one live inhibitor per
/// surface at any point, every created inhibitor is destroyed exactly once, and every inhibitor
/// is destroyed strictly before its surface's keyboard release, seat release, role destroy, and
/// `wl_surface.destroy`.
fn assert_wire_invariants(events: &[WireEvent]) {
    let mut live_inhibitors = HashSet::<u32>::new();
    let mut destroyed_inhibitors = HashSet::<u32>::new();
    let mut surface_active_inhibitor = HashMap::<u32, u32>::new();
    let mut seat_active_inhibitor = HashMap::<u32, u32>::new();
    let mut kbd_seat = HashMap::<u32, u32>::new();
    let mut destroyed_surfaces = HashSet::<u32>::new();
    let mut released_seats = HashSet::<u32>::new();
    let mut created = 0usize;
    let mut destroyed = 0usize;

    for ev in events {
        match *ev {
            WireEvent::GetKeyboard { seat_id, keyboard_id } => {
                kbd_seat.insert(keyboard_id, seat_id);
            }
            WireEvent::CreateInhibitor { inhibitor_id, surface_id, seat_id, .. } => {
                assert!(!destroyed_surfaces.contains(&surface_id), "created after surface destroy: {events:?}");
                assert!(!released_seats.contains(&seat_id), "created after seat release: {events:?}");
                assert!(
                    surface_active_inhibitor.insert(surface_id, inhibitor_id).is_none(),
                    "surface {surface_id} held two inhibitors at once: {events:?}"
                );
                seat_active_inhibitor.insert(seat_id, inhibitor_id);
                assert!(live_inhibitors.insert(inhibitor_id));
                created += 1;
            }
            WireEvent::DestroyInhibitor { inhibitor_id } => {
                assert!(live_inhibitors.remove(&inhibitor_id), "destroyed non-live inhibitor {inhibitor_id}: {events:?}");
                assert!(destroyed_inhibitors.insert(inhibitor_id), "destroyed inhibitor twice: {events:?}");
                surface_active_inhibitor.retain(|_, id| *id != inhibitor_id);
                seat_active_inhibitor.retain(|_, id| *id != inhibitor_id);
                destroyed += 1;
            }
            WireEvent::ReleaseKeyboard { keyboard_id } => {
                if let Some(seat_id) = kbd_seat.get(&keyboard_id) {
                    assert!(
                        !seat_active_inhibitor.contains_key(seat_id),
                        "inhibitor still alive when wl_keyboard released: {events:?}"
                    );
                }
            }
            WireEvent::ReleaseSeat { seat_id } => {
                assert!(
                    !seat_active_inhibitor.contains_key(&seat_id),
                    "inhibitor still alive when wl_seat released: {events:?}"
                );
                released_seats.insert(seat_id);
            }
            WireEvent::DestroyLayer { .. } => {
                assert!(live_inhibitors.is_empty(), "inhibitor still alive when role destroyed: {events:?}");
            }
            WireEvent::DestroySurface { surface_id } => {
                assert!(
                    !surface_active_inhibitor.contains_key(&surface_id),
                    "inhibitor still alive when surface destroyed: {events:?}"
                );
                destroyed_surfaces.insert(surface_id);
            }
            WireEvent::BindSeat { .. }
            | WireEvent::BindManager { .. }
            | WireEvent::DestroyManager { .. }
            | WireEvent::SetKeyboardInteractivity { .. }
            | WireEvent::SurfaceCommit { .. } => {}
        }
    }
    assert_eq!(created, destroyed, "every created inhibitor must be destroyed once: {events:?}");
    assert!(live_inhibitors.is_empty());
}

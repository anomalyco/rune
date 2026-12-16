use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune_core::linux_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::LayerSurface;
use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::layer_shell_machine::scale::SurfaceScale;
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::OverlayOptions;

fn placement() -> Placement {
    Placement {
        size: (1241.0, 40.0),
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
    BindFractionalManager { global_name: u32, manager_id: u32 },
    DestroyFractionalManager { manager_id: u32 },
    BindViewporter { global_name: u32, viewporter_id: u32 },
    DestroyViewporter { viewporter_id: u32 },
    GetFractionalScale { manager_id: u32, fractional_id: u32, surface_id: u32 },
    DestroyFractionalScale { fractional_id: u32 },
    GetViewport { viewporter_id: u32, viewport_id: u32, surface_id: u32 },
    DestroyViewport { viewport_id: u32 },
    SetDestination { viewport_id: u32, width: i32, height: i32 },
    SetBufferScale { surface_id: u32, scale: i32 },
    SurfaceCommit { surface_id: u32 },
    DestroyLayer { surface_id: u32 },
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

fn spawn_compositor(
    mut server: UnixStream,
    advertise_fractional: bool,
    advertise_viewporter: bool,
) -> (Arc<WireLog>, std::thread::JoinHandle<()>) {
    let log = Arc::new(WireLog::default());
    let out = log.clone();
    let handle = std::thread::spawn(move || {
        let mut registries = HashSet::<u32>::new();
        let mut compositors = HashSet::<u32>::new();
        let mut shells = HashSet::<u32>::new();
        let mut frac_managers = HashSet::<u32>::new();
        let mut viewporters = HashSet::<u32>::new();
        let mut fractional_scales = HashSet::<u32>::new();
        let mut viewports = HashSet::<u32>::new();
        let mut surfaces = HashSet::<u32>::new();
        let mut layers = HashMap::<u32, u32>::new();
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
                if advertise_fractional {
                    globals.push((4, "wp_fractional_scale_manager_v1", 1));
                }
                if advertise_viewporter {
                    globals.push((5, "wp_viewporter", 1));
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
                    "wp_fractional_scale_manager_v1" => {
                        frac_managers.insert(new_id);
                        out.push(WireEvent::BindFractionalManager { global_name, manager_id: new_id });
                    }
                    "wp_viewporter" => {
                        viewporters.insert(new_id);
                        out.push(WireEvent::BindViewporter { global_name, viewporter_id: new_id });
                    }
                    _ => {}
                }
            } else if compositors.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                surfaces.insert(u32_at(&payload, 0));
            } else if shells.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                layers.insert(u32_at(&payload, 0), u32_at(&payload, 4));
            } else if frac_managers.contains(&sender_id) && opcode == 0 {
                frac_managers.remove(&sender_id);
                out.push(WireEvent::DestroyFractionalManager { manager_id: sender_id });
            } else if frac_managers.contains(&sender_id) && opcode == 1 && payload.len() >= 8 {
                let fractional_id = u32_at(&payload, 0);
                let surface_id = u32_at(&payload, 4);
                fractional_scales.insert(fractional_id);
                out.push(WireEvent::GetFractionalScale {
                    manager_id: sender_id,
                    fractional_id,
                    surface_id,
                });
            } else if viewporters.contains(&sender_id) && opcode == 0 {
                viewporters.remove(&sender_id);
                out.push(WireEvent::DestroyViewporter { viewporter_id: sender_id });
            } else if viewporters.contains(&sender_id) && opcode == 1 && payload.len() >= 8 {
                let viewport_id = u32_at(&payload, 0);
                let surface_id = u32_at(&payload, 4);
                viewports.insert(viewport_id);
                out.push(WireEvent::GetViewport {
                    viewporter_id: sender_id,
                    viewport_id,
                    surface_id,
                });
            } else if fractional_scales.contains(&sender_id) && opcode == 0 {
                fractional_scales.remove(&sender_id);
                out.push(WireEvent::DestroyFractionalScale { fractional_id: sender_id });
            } else if viewports.contains(&sender_id) && opcode == 0 {
                viewports.remove(&sender_id);
                out.push(WireEvent::DestroyViewport { viewport_id: sender_id });
            } else if viewports.contains(&sender_id) && opcode == 2 && payload.len() >= 8 {
                let width = u32_at(&payload, 0) as i32;
                let height = u32_at(&payload, 4) as i32;
                out.push(WireEvent::SetDestination { viewport_id: sender_id, width, height });
            } else if opcode == 7 && let Some(surface_id) = layers.remove(&sender_id) {
                out.push(WireEvent::DestroyLayer { surface_id });
            } else if surfaces.contains(&sender_id) && opcode == 8 && payload.len() >= 4 {
                let scale = u32_at(&payload, 0) as i32;
                out.push(WireEvent::SetBufferScale { surface_id: sender_id, scale });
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

fn send_configure(server_tx: &mut UnixStream, layer_id: u32, serial: u32, w: u32, h: u32) -> std::io::Result<()> {
    let mut cfg = Vec::new();
    push_u32(&mut cfg, serial);
    push_u32(&mut cfg, w);
    push_u32(&mut cfg, h);
    send_msg(server_tx, layer_id, 0, &cfg)
}

#[test]
fn fractional_scale_150_and_180_sets_buffer_scale_one_and_viewport_destination_and_tears_down_cleanly() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (log, server_thread) = spawn_compositor(server, true, true);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = display_handle(&host);
    let opts = OverlayOptions::default();

    let mut bar = LayerSurface::new(display, "bar", placement(), false, &opts, None, false)
        .expect("bar layer surface");
    let popout = LayerSurface::new(display, "popout", placement(), false, &opts, None, false)
        .expect("popout layer surface");
    assert!(bar.uses_fractional_scale());
    assert!(popout.uses_fractional_scale());

    let bar_surface_id = bar.surface.id().protocol_id();
    let bar_layer_id = bar.layer().id().protocol_id();
    let bar_frac_id = bar.state.fractional_scale.as_ref().expect("wp_fractional_scale_v1").id().protocol_id();
    let bar_vp_id = bar.state.viewport.as_ref().expect("wp_viewport").id().protocol_id();

    let bar_frac_weak = Arc::downgrade(bar.state.fractional_scale.as_ref().unwrap().object_data().unwrap());
    let bar_vp_weak = Arc::downgrade(bar.state.viewport.as_ref().unwrap().object_data().unwrap());
    let shared_weaks = bar.globals.optional_object_data();

    // Wait until both surfaces' initial commits reached the mock compositor.
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::SurfaceCommit { .. })).count() >= 2);

    // Compositor advertises both legacy preferred_buffer_scale(2) and fractional 180 (1.5x).
    send_msg(&mut server_tx, bar_surface_id, 2, &2i32.to_ne_bytes())?;
    send_msg(&mut server_tx, bar_frac_id, 0, &180u32.to_ne_bytes())?;
    send_configure(&mut server_tx, bar_layer_id, 1, 1241, 40)?;
    host_read_once(&host);
    let changes = bar.dispatch();
    assert_eq!(changes.size, Some((1241, 40)));
    assert_eq!(changes.scale, Some(SurfaceScale::Fractional(180)));

    let commits_before_apply = log.snapshot().iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: bar_surface_id }).count();
    bar.apply_scale_and_size((1241.0, 40.0), SurfaceScale::Fractional(180));
    bar.queue.flush().unwrap();
    assert_eq!(bar.current_scale().buffer_size((1241.0, 40.0), 8192), (1862, 60));
    log.wait_for(|ev| ev.contains(&WireEvent::SetDestination { viewport_id: bar_vp_id, width: 1241, height: 40 }));

    // Compositor changes preferred_scale to 150 (1.25x) and resends preferred_buffer_scale(2).
    send_msg(&mut server_tx, bar_surface_id, 2, &2i32.to_ne_bytes())?;
    send_msg(&mut server_tx, bar_frac_id, 0, &150u32.to_ne_bytes())?;
    host_read_once(&host);
    let changes = bar.dispatch();
    assert_eq!(changes.scale, Some(SurfaceScale::Fractional(150)));
    bar.apply_scale_and_size((1241.0, 40.0), SurfaceScale::Fractional(150));
    assert_eq!(bar.current_scale().buffer_size((1241.0, 40.0), 8192), (1551, 50));

    // Logical resize to 1241x80 sends updated wp_viewport.set_destination without extra commits.
    bar.apply_scale_and_size((1241.0, 80.0), SurfaceScale::Fractional(150));
    bar.queue.flush().unwrap();
    assert_eq!(bar.current_scale().buffer_size((1241.0, 80.0), 8192), (1551, 100));
    log.wait_for(|ev| ev.contains(&WireEvent::SetDestination { viewport_id: bar_vp_id, width: 1241, height: 80 }));
    let commits_after_apply = log.snapshot().iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: bar_surface_id }).count();
    assert_eq!(commits_before_apply, commits_after_apply, "apply_scale_and_size must not commit on its own");

    drop(popout);
    drop(bar);
    assert!(bar_frac_weak.upgrade().is_none(), "wp_fractional_scale_v1 ObjectData leaked");
    assert!(bar_vp_weak.upgrade().is_none(), "wp_viewport ObjectData leaked");
    for (name, weak) in &shared_weaks {
        assert!(weak.upgrade().is_none(), "{name} ObjectData leaked after last holder dropped");
    }

    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();

    let events = log.snapshot();
    assert_eq!(
        events.iter().filter(|e| matches!(e, WireEvent::BindFractionalManager { .. })).count(),
        1,
        "wp_fractional_scale_manager_v1 must bind once per display: {events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| matches!(e, WireEvent::BindViewporter { .. })).count(),
        1,
        "wp_viewporter must bind once per display: {events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| matches!(e, WireEvent::SetBufferScale { surface_id, .. } if *surface_id == bar_surface_id)).collect::<Vec<_>>(),
        vec![&WireEvent::SetBufferScale { surface_id: bar_surface_id, scale: 1 }],
        "fractional surface must keep wl_surface.set_buffer_scale(1): {events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| matches!(e, WireEvent::SetDestination { viewport_id, .. } if *viewport_id == bar_vp_id)).collect::<Vec<_>>(),
        vec![
            &WireEvent::SetDestination { viewport_id: bar_vp_id, width: 1241, height: 40 },
            &WireEvent::SetDestination { viewport_id: bar_vp_id, width: 1241, height: 80 },
        ],
        "unexpected viewport destinations: {events:?}"
    );
    assert_wire_invariants(&events);
    Ok(())
}

#[test]
fn integer_fallback_when_either_or_both_globals_are_absent() -> std::io::Result<()> {
    for (adv_frac, adv_vp) in [(false, false), (true, false), (false, true)] {
        let (client, server) = UnixStream::pair()?;
        let mut server_tx = server.try_clone()?;
        let (log, server_thread) = spawn_compositor(server, adv_frac, adv_vp);
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = display_handle(&host);
        let opts = OverlayOptions::default();

        let mut layer = LayerSurface::new(display, "fallback", placement(), false, &opts, None, false)
            .expect("fallback layer surface");
        assert!(!layer.uses_fractional_scale(), "expected integer fallback for ({adv_frac}, {adv_vp})");
        assert!(layer.state.fractional_scale.is_none());
        assert!(layer.state.viewport.is_none());

        let surface_id = layer.surface.id().protocol_id();
        let layer_id = layer.layer().id().protocol_id();
        send_msg(&mut server_tx, surface_id, 2, &2i32.to_ne_bytes())?;
        send_configure(&mut server_tx, layer_id, 1, 320, 64)?;
        host_read_once(&host);
        let changes = layer.dispatch();
        assert_eq!(changes.size, Some((320, 64)));
        assert_eq!(changes.scale, Some(SurfaceScale::Integer(2)));

        layer.apply_scale_and_size((320.0, 64.0), SurfaceScale::Integer(2));
        layer.queue.flush().unwrap();
        assert_eq!(layer.current_scale().buffer_size((320.0, 64.0), 8192), (640, 128));
        log.wait_for(|ev| ev.contains(&WireEvent::SetBufferScale { surface_id, scale: 2 }));

        drop(layer);
        drop(host);
        drop(server_tx);
        server_thread.join().unwrap();

        let events = log.snapshot();
        assert!(
            !events.iter().any(|e| matches!(e, WireEvent::BindFractionalManager { .. } | WireEvent::BindViewporter { .. })),
            "must not bind either global when the other is absent ({adv_frac}, {adv_vp}): {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, WireEvent::GetFractionalScale { .. } | WireEvent::GetViewport { .. } | WireEvent::SetDestination { .. })),
            "must not use fractional/viewport objects in fallback ({adv_frac}, {adv_vp}): {events:?}"
        );
        assert_wire_invariants(&events);
    }
    Ok(())
}

#[test]
fn global_remove_destroys_shared_globals_falls_back_for_new_surfaces_and_recovers_on_readvertise() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (log, server_thread) = spawn_compositor(server, true, true);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = display_handle(&host);
    let opts = OverlayOptions::default();

    let layer1 = LayerSurface::new(display, "l1", placement(), false, &opts, None, false)
        .expect("layer1");
    assert!(layer1.uses_fractional_scale());
    let holder = layer1.globals_handle();
    let reg_id = layer1.globals.registry_id().protocol_id();
    log.wait_for(|ev| ev.iter().any(|e| matches!(e, WireEvent::GetViewport { .. })));

    // Withdraw wp_fractional_scale_manager_v1 (global 4); SharedGlobals must destroy its proxy.
    send_msg(&mut server_tx, reg_id, 1, &4u32.to_ne_bytes())?;
    host_read_once(&host);
    let mut layer2 = LayerSurface::new(display, "l2", placement(), false, &opts, None, false)
        .expect("layer2");
    assert!(!layer2.uses_fractional_scale(), "new surface falls back to integer while manager withdrawn");
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::DestroyFractionalManager { .. })).count() == 1);

    // Withdraw wp_viewporter (global 5); SharedGlobals must destroy its proxy too.
    send_msg(&mut server_tx, reg_id, 1, &5u32.to_ne_bytes())?;
    host_read_once(&host);
    let _ = layer2.dispatch();
    log.wait_for(|ev| ev.iter().filter(|e| matches!(e, WireEvent::DestroyViewporter { .. })).count() == 1);

    // Re-advertise both globals as 14 and 15; a new surface uses fractional scaling again.
    for (name, iface) in [(14u32, "wp_fractional_scale_manager_v1"), (15u32, "wp_viewporter")] {
        let mut p = Vec::new();
        push_u32(&mut p, name);
        push_str(&mut p, iface);
        push_u32(&mut p, 1);
        send_msg(&mut server_tx, reg_id, 0, &p)?;
    }
    host_read_once(&host);
    let mut layer3 = LayerSurface::new(display, "l3", placement(), false, &opts, None, false)
        .expect("layer3");
    assert!(layer3.uses_fractional_scale(), "fractional scaling recovers once both globals return");
    let l3_frac_id = layer3.state.fractional_scale.as_ref().expect("l3 frac").id().protocol_id();
    let l3_vp_id = layer3.state.viewport.as_ref().expect("l3 vp").id().protocol_id();
    send_msg(&mut server_tx, l3_frac_id, 0, &180u32.to_ne_bytes())?;
    host_read_once(&host);
    let changes = layer3.dispatch();
    assert_eq!(changes.scale, Some(SurfaceScale::Fractional(180)));
    layer3.apply_scale_and_size((400.0, 50.0), SurfaceScale::Fractional(180));
    layer3.queue.flush().unwrap();
    log.wait_for(|ev| ev.contains(&WireEvent::SetDestination { viewport_id: l3_vp_id, width: 400, height: 50 }));

    drop(layer3);
    drop(layer2);
    drop(layer1);
    drop(holder);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();

    let events = log.snapshot();
    assert!(events.iter().any(|e| matches!(e, WireEvent::BindFractionalManager { global_name: 14, .. })));
    assert!(events.iter().any(|e| matches!(e, WireEvent::BindViewporter { global_name: 15, .. })));
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::BindFractionalManager { .. })).count(), 2);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::DestroyFractionalManager { .. })).count(), 2);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::BindViewporter { .. })).count(), 2);
    assert_eq!(events.iter().filter(|e| matches!(e, WireEvent::DestroyViewporter { .. })).count(), 2);
    assert_wire_invariants(&events);
    Ok(())
}

/// Verifies wire lifecycle invariants: every `wp_fractional_scale_v1` and `wp_viewport` is
/// created at most once per surface, destroyed exactly once strictly before its role and
/// `wl_surface`, and every bound manager/viewporter is destroyed once.
fn assert_wire_invariants(events: &[WireEvent]) {
    let mut live_frac = HashMap::<u32, u32>::new();
    let mut live_vp = HashMap::<u32, u32>::new();
    let mut live_frac_mgr = HashSet::<u32>::new();
    let mut live_vp_mgr = HashSet::<u32>::new();
    let mut surface_has_frac = HashSet::<u32>::new();
    let mut surface_has_vp = HashSet::<u32>::new();
    let mut destroyed_surfaces = HashSet::<u32>::new();

    for ev in events {
        match *ev {
            WireEvent::BindFractionalManager { manager_id, .. } => {
                assert!(live_frac_mgr.insert(manager_id), "duplicate manager id {manager_id}: {events:?}");
            }
            WireEvent::DestroyFractionalManager { manager_id } => {
                assert!(live_frac_mgr.remove(&manager_id), "destroyed unknown manager {manager_id}: {events:?}");
            }
            WireEvent::BindViewporter { viewporter_id, .. } => {
                assert!(live_vp_mgr.insert(viewporter_id), "duplicate viewporter id {viewporter_id}: {events:?}");
            }
            WireEvent::DestroyViewporter { viewporter_id } => {
                assert!(live_vp_mgr.remove(&viewporter_id), "destroyed unknown viewporter {viewporter_id}: {events:?}");
            }
            WireEvent::GetFractionalScale { manager_id, fractional_id, surface_id } => {
                assert!(live_frac_mgr.contains(&manager_id), "get_fractional_scale on dead manager {manager_id}: {events:?}");
                assert!(!destroyed_surfaces.contains(&surface_id), "fractional created after surface destroy: {events:?}");
                assert!(surface_has_frac.insert(surface_id), "two wp_fractional_scale_v1 on surface {surface_id}: {events:?}");
                assert!(live_frac.insert(fractional_id, surface_id).is_none());
            }
            WireEvent::DestroyFractionalScale { fractional_id } => {
                let surface_id = live_frac.remove(&fractional_id).expect("destroyed non-live fractional_scale");
                surface_has_frac.remove(&surface_id);
            }
            WireEvent::GetViewport { viewporter_id, viewport_id, surface_id } => {
                assert!(live_vp_mgr.contains(&viewporter_id), "get_viewport on dead viewporter {viewporter_id}: {events:?}");
                assert!(!destroyed_surfaces.contains(&surface_id), "viewport created after surface destroy: {events:?}");
                assert!(surface_has_vp.insert(surface_id), "two wp_viewport on surface {surface_id}: {events:?}");
                assert!(live_vp.insert(viewport_id, surface_id).is_none());
            }
            WireEvent::DestroyViewport { viewport_id } => {
                let surface_id = live_vp.remove(&viewport_id).expect("destroyed non-live viewport");
                surface_has_vp.remove(&surface_id);
            }
            WireEvent::SetDestination { viewport_id, width, height } => {
                assert!(live_vp.contains_key(&viewport_id), "set_destination on dead viewport {viewport_id}: {events:?}");
                assert!(width > 0 && height > 0, "non-positive viewport destination ({width}, {height}): {events:?}");
            }
            WireEvent::SetBufferScale { surface_id, scale } => {
                assert!(!destroyed_surfaces.contains(&surface_id), "set_buffer_scale after destroy: {events:?}");
                assert!(scale >= 1, "invalid buffer scale {scale}: {events:?}");
            }
            WireEvent::DestroySurface { surface_id } => {
                assert!(!surface_has_frac.contains(&surface_id), "wp_fractional_scale_v1 still alive at surface destroy: {events:?}");
                assert!(!surface_has_vp.contains(&surface_id), "wp_viewport still alive at surface destroy: {events:?}");
                destroyed_surfaces.insert(surface_id);
            }
            WireEvent::DestroyLayer { surface_id } => {
                assert!(!surface_has_frac.contains(&surface_id), "wp_fractional_scale_v1 still alive at layer destroy: {events:?}");
                assert!(!surface_has_vp.contains(&surface_id), "wp_viewport still alive at layer destroy: {events:?}");
            }
            WireEvent::SurfaceCommit { .. } => {}
        }
    }
    assert!(live_frac.is_empty(), "leaked wp_fractional_scale_v1: {live_frac:?}");
    assert!(live_vp.is_empty(), "leaked wp_viewport: {live_vp:?}");
    assert!(live_frac_mgr.is_empty(), "leaked wp_fractional_scale_manager_v1: {live_frac_mgr:?}");
    assert!(live_vp_mgr.is_empty(), "leaked wp_viewporter: {live_vp_mgr:?}");
}

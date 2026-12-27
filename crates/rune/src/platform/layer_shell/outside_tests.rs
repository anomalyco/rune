use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::globals::SharedGlobals;
use super::{Input, LayerSurface};
use crate::el::Align;
use crate::overlay::wayland_layer::WaylandLayerConfig;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::{ExclusiveZone, OutsideArea, OverlayInput, OverlayOptions, OverlayPlacement, PointerButton, WaylandLayer};

fn placement() -> Placement {
    Placement {
        size: (320.0, 240.0),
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

fn fixed_u32(v: f32) -> u32 {
    ((v * 256.0) as i32) as u32
}

#[derive(Clone, Copy, Debug)]
struct ServerCaps {
    layer_shell: bool,
    viewporter: bool,
    single_pixel: bool,
    shm: bool,
    seat: bool,
    auto_configure_overlay: bool,
    auto_configure_catcher: bool,
}

impl Default for ServerCaps {
    fn default() -> Self {
        Self {
            layer_shell: true,
            viewporter: true,
            single_pixel: true,
            shm: true,
            seat: true,
            auto_configure_overlay: true,
            auto_configure_catcher: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WireEvent {
    Bind { iface: String, global_name: u32, id: u32 },
    GetLayerSurface { layer_id: u32, surface_id: u32, output_id: u32, layer: u32, namespace: String },
    LayerAnchor { layer_id: u32, anchor: u32 },
    LayerSize { layer_id: u32, width: u32, height: u32 },
    LayerExclusiveZone { layer_id: u32, zone: i32 },
    LayerKeyboardInteractivity { layer_id: u32, mode: u32 },
    GetViewport { viewport_id: u32, surface_id: u32 },
    SetDestination { viewport_id: u32, width: i32, height: i32 },
    CreateSinglePixel { buffer_id: u32, rgba: [u32; 4] },
    CreateShmPool { pool_id: u32, size: i32 },
    CreateShmBuffer { buffer_id: u32, width: i32, height: i32, stride: i32, format: u32 },
    DestroyShmPool { pool_id: u32 },
    SurfaceAttach { surface_id: u32, buffer_id: u32 },
    SurfaceInputRegion { surface_id: u32, rects: Vec<[i32; 4]> },
    SurfaceCommit { surface_id: u32 },
    GetPointer { pointer_id: u32 },
    ReleasePointer { pointer_id: u32 },
    GetTouch { touch_id: u32 },
    ReleaseTouch { touch_id: u32 },
    DestroyViewport { viewport_id: u32 },
    DestroyLayer { layer_id: u32 },
    DestroySurface { surface_id: u32 },
    DestroyBuffer { buffer_id: u32 },
}

#[derive(Default)]
struct ServerShared {
    events: Vec<WireEvent>,
    pointer_ids: Vec<u32>,
    touch_ids: Vec<u32>,
    output_ids: Vec<u32>,
    layer_by_ns: HashMap<String, (u32, u32)>, // ns -> (layer_id, surface_id)
}

#[derive(Default)]
struct WireLog {
    shared: Mutex<ServerShared>,
    notify: Condvar,
}

impl WireLog {
    fn update(&self, f: impl FnOnce(&mut ServerShared)) {
        let mut s = self.shared.lock().unwrap();
        f(&mut s);
        self.notify.notify_all();
    }

    fn wait_for(&self, pred: impl Fn(&ServerShared) -> bool) -> ServerShared {
        let deadline = crate::time::now() + Duration::from_secs(2);
        let mut s = self.shared.lock().unwrap();
        while !pred(&s) {
            let Some(remaining) = deadline.checked_duration_since(crate::time::now()) else {
                panic!("timed out waiting for wire condition; events: {:?}", s.events);
            };
            let (next, _) = self.notify.wait_timeout(s, remaining).unwrap();
            s = next;
        }
        ServerShared {
            events: s.events.clone(),
            pointer_ids: s.pointer_ids.clone(),
            touch_ids: s.touch_ids.clone(),
            output_ids: s.output_ids.clone(),
            layer_by_ns: s.layer_by_ns.clone(),
        }
    }

    fn events(&self) -> Vec<WireEvent> {
        self.shared.lock().unwrap().events.clone()
    }
}

fn spawn_compositor(
    mut server: UnixStream,
    caps: ServerCaps,
) -> (Arc<WireLog>, UnixStream, std::thread::JoinHandle<()>) {
    let tx_stream = server.try_clone().expect("clone server socket");
    let log = Arc::new(WireLog::default());
    let out = log.clone();
    let handle = std::thread::spawn(move || {
        let mut registries = HashSet::<u32>::new();
        let mut compositors = HashSet::<u32>::new();
        let mut shells = HashSet::<u32>::new();
        let mut viewporters = HashSet::<u32>::new();
        let mut viewports = HashSet::<u32>::new();
        let mut single_pixels = HashSet::<u32>::new();
        let mut shms = HashSet::<u32>::new();
        let mut shm_pools = HashSet::<u32>::new();
        let mut buffers = HashSet::<u32>::new();
        let mut seats = HashSet::<u32>::new();
        let mut pointers = HashSet::<u32>::new();
        let mut touches = HashSet::<u32>::new();
        let mut surfaces = HashSet::<u32>::new();
        let mut layers = HashSet::<u32>::new();
        let mut region_rects = HashMap::<u32, Vec<[i32; 4]>>::new();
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
                    (3, "wl_output", 4),
                ];
                if caps.layer_shell {
                    globals.push((2, "zwlr_layer_shell_v1", 4));
                }
                if caps.seat {
                    globals.push((4, "wl_seat", 8));
                }
                if caps.viewporter {
                    globals.push((5, "wp_viewporter", 1));
                }
                if caps.single_pixel {
                    globals.push((6, "wp_single_pixel_buffer_manager_v1", 1));
                }
                if caps.shm {
                    globals.push((7, "wl_shm", 2));
                }
                for (name, iface, ver) in globals {
                    let mut body = Vec::new();
                    push_u32(&mut body, name);
                    push_str(&mut body, iface);
                    push_u32(&mut body, ver);
                    send_msg(&mut server, reg_id, 0, &body).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                let mut done = Vec::new();
                push_u32(&mut done, serial);
                serial += 1;
                send_msg(&mut server, cb_id, 0, &done).ok();
            } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 12 {
                let global_name = u32_at(&payload, 0);
                let Some((iface, next)) = str_at(&payload, 4) else { continue };
                if next + 8 > payload.len() {
                    continue;
                }
                let new_id = u32_at(&payload, next + 4);
                match iface.as_str() {
                    "wl_compositor" => { compositors.insert(new_id); }
                    "zwlr_layer_shell_v1" => { shells.insert(new_id); }
                    "wp_viewporter" => { viewporters.insert(new_id); }
                    "wp_single_pixel_buffer_manager_v1" => { single_pixels.insert(new_id); }
                    "wl_shm" => { shms.insert(new_id); }
                    "wl_output" => {
                        out.update(|s| s.output_ids.push(new_id));
                    }
                    "wl_seat" => {
                        seats.insert(new_id);
                        // Advertise Pointer (1) | Touch (4).
                        let mut body = Vec::new();
                        push_u32(&mut body, 1 | 4);
                        send_msg(&mut server, new_id, 0, &body).ok();
                    }
                    _ => {}
                }
                out.update(|s| s.events.push(WireEvent::Bind { iface, global_name, id: new_id }));
            } else if compositors.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                surfaces.insert(u32_at(&payload, 0));
            } else if compositors.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                region_rects.insert(u32_at(&payload, 0), Vec::new());
            } else if region_rects.contains_key(&sender_id) && opcode == 1 && payload.len() >= 16 {
                let rect = [
                    u32_at(&payload, 0) as i32,
                    u32_at(&payload, 4) as i32,
                    u32_at(&payload, 8) as i32,
                    u32_at(&payload, 12) as i32,
                ];
                if let Some(list) = region_rects.get_mut(&sender_id) {
                    list.push(rect);
                }
            } else if region_rects.contains_key(&sender_id) && opcode == 0 {
                region_rects.remove(&sender_id);
            } else if shells.contains(&sender_id) && opcode == 0 && payload.len() >= 20 {
                let layer_id = u32_at(&payload, 0);
                let surface_id = u32_at(&payload, 4);
                let output_id = u32_at(&payload, 8);
                let layer = u32_at(&payload, 12);
                let namespace = str_at(&payload, 16).map(|(s, _)| s).unwrap_or_default();
                layers.insert(layer_id);
                let is_catcher = namespace.contains("catcher");
                out.update(|s| {
                    s.layer_by_ns.insert(namespace.clone(), (layer_id, surface_id));
                    s.events.push(WireEvent::GetLayerSurface {
                        layer_id,
                        surface_id,
                        output_id,
                        layer,
                        namespace: namespace.clone(),
                    });
                });
                let should_cfg = if is_catcher {
                    caps.auto_configure_catcher
                } else {
                    caps.auto_configure_overlay
                };
                if should_cfg {
                    let (w, h) = if is_catcher { (1920, 1080) } else { (320, 240) };
                    let mut cfg = Vec::new();
                    push_u32(&mut cfg, serial);
                    serial += 1;
                    push_u32(&mut cfg, w);
                    push_u32(&mut cfg, h);
                    send_msg(&mut server, layer_id, 0, &cfg).ok();
                }
            } else if layers.contains(&sender_id) {
                match opcode {
                    0 if payload.len() >= 8 => {
                        let width = u32_at(&payload, 0);
                        let height = u32_at(&payload, 4);
                        out.update(|s| s.events.push(WireEvent::LayerSize { layer_id: sender_id, width, height }));
                    }
                    1 if payload.len() >= 4 => {
                        let anchor = u32_at(&payload, 0);
                        out.update(|s| s.events.push(WireEvent::LayerAnchor { layer_id: sender_id, anchor }));
                    }
                    2 if payload.len() >= 4 => {
                        let zone = u32_at(&payload, 0) as i32;
                        out.update(|s| s.events.push(WireEvent::LayerExclusiveZone { layer_id: sender_id, zone }));
                    }
                    4 if payload.len() >= 4 => {
                        let mode = u32_at(&payload, 0);
                        out.update(|s| s.events.push(WireEvent::LayerKeyboardInteractivity { layer_id: sender_id, mode }));
                    }
                    7 => {
                        layers.remove(&sender_id);
                        out.update(|s| s.events.push(WireEvent::DestroyLayer { layer_id: sender_id }));
                    }
                    _ => {}
                }
            } else if viewporters.contains(&sender_id) && opcode == 1 && payload.len() >= 8 {
                let viewport_id = u32_at(&payload, 0);
                let surface_id = u32_at(&payload, 4);
                viewports.insert(viewport_id);
                out.update(|s| s.events.push(WireEvent::GetViewport { viewport_id, surface_id }));
            } else if viewports.contains(&sender_id) {
                match opcode {
                    0 => {
                        viewports.remove(&sender_id);
                        out.update(|s| s.events.push(WireEvent::DestroyViewport { viewport_id: sender_id }));
                    }
                    2 if payload.len() >= 8 => {
                        let width = u32_at(&payload, 0) as i32;
                        let height = u32_at(&payload, 4) as i32;
                        out.update(|s| s.events.push(WireEvent::SetDestination { viewport_id: sender_id, width, height }));
                    }
                    _ => {}
                }
            } else if single_pixels.contains(&sender_id) && opcode == 1 && payload.len() >= 20 {
                let buffer_id = u32_at(&payload, 0);
                let rgba = [
                    u32_at(&payload, 4),
                    u32_at(&payload, 8),
                    u32_at(&payload, 12),
                    u32_at(&payload, 16),
                ];
                buffers.insert(buffer_id);
                out.update(|s| s.events.push(WireEvent::CreateSinglePixel { buffer_id, rgba }));
            } else if shms.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let pool_id = u32_at(&payload, 0);
                let size = u32_at(&payload, 4) as i32;
                shm_pools.insert(pool_id);
                out.update(|s| s.events.push(WireEvent::CreateShmPool { pool_id, size }));
            } else if shm_pools.contains(&sender_id) {
                match opcode {
                    0 if payload.len() >= 24 => {
                        let buffer_id = u32_at(&payload, 0);
                        let width = u32_at(&payload, 8) as i32;
                        let height = u32_at(&payload, 12) as i32;
                        let stride = u32_at(&payload, 16) as i32;
                        let format = u32_at(&payload, 20);
                        buffers.insert(buffer_id);
                        out.update(|s| s.events.push(WireEvent::CreateShmBuffer { buffer_id, width, height, stride, format }));
                    }
                    1 => {
                        shm_pools.remove(&sender_id);
                        out.update(|s| s.events.push(WireEvent::DestroyShmPool { pool_id: sender_id }));
                    }
                    _ => {}
                }
            } else if buffers.contains(&sender_id) && opcode == 0 {
                buffers.remove(&sender_id);
                out.update(|s| s.events.push(WireEvent::DestroyBuffer { buffer_id: sender_id }));
            } else if seats.contains(&sender_id) {
                match opcode {
                    0 if payload.len() >= 4 => {
                        let pointer_id = u32_at(&payload, 0);
                        pointers.insert(pointer_id);
                        out.update(|s| {
                            s.pointer_ids.push(pointer_id);
                            s.events.push(WireEvent::GetPointer { pointer_id });
                        });
                    }
                    2 if payload.len() >= 4 => {
                        let touch_id = u32_at(&payload, 0);
                        touches.insert(touch_id);
                        out.update(|s| {
                            s.touch_ids.push(touch_id);
                            s.events.push(WireEvent::GetTouch { touch_id });
                        });
                    }
                    _ => {}
                }
            } else if pointers.contains(&sender_id) && opcode == 1 {
                pointers.remove(&sender_id);
                out.update(|s| s.events.push(WireEvent::ReleasePointer { pointer_id: sender_id }));
            } else if touches.contains(&sender_id) && opcode == 0 {
                touches.remove(&sender_id);
                out.update(|s| s.events.push(WireEvent::ReleaseTouch { touch_id: sender_id }));
            } else if surfaces.contains(&sender_id) {
                match opcode {
                    0 => {
                        surfaces.remove(&sender_id);
                        out.update(|s| s.events.push(WireEvent::DestroySurface { surface_id: sender_id }));
                    }
                    1 if payload.len() >= 4 => {
                        let buffer_id = u32_at(&payload, 0);
                        out.update(|s| s.events.push(WireEvent::SurfaceAttach { surface_id: sender_id, buffer_id }));
                    }
                    // wl_surface.set_input_region is opcode 5 (opcode 4 is set_opaque_region).
                    5 if payload.len() >= 4 => {
                        let region_id = u32_at(&payload, 0);
                        let rects = region_rects.get(&region_id).cloned().unwrap_or_default();
                        out.update(|s| s.events.push(WireEvent::SurfaceInputRegion { surface_id: sender_id, rects }));
                    }
                    6 => {
                        out.update(|s| s.events.push(WireEvent::SurfaceCommit { surface_id: sender_id }));
                    }
                    _ => {}
                }
            }
        }
    });
    (log, tx_stream, handle)
}

fn display_for(host: &Connection) -> (RawDisplayHandle, WaylandDisplayHandle) {
    let wl = WaylandDisplayHandle::new(NonNull::new(host.display().id().as_ptr().cast()).unwrap());
    (RawDisplayHandle::Wayland(wl), wl)
}

#[test]
fn probe_does_not_bind_catcher_managers() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (log, _tx, server_thread) = spawn_compositor(server, ServerCaps::default());
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let (_, wl) = display_for(&host);

    let globals = SharedGlobals::acquire_display(wl).expect("acquire_display");
    assert!(globals.supports_outside_catcher());
    let events = log.events();
    assert!(!events.iter().any(|e| matches!(
        e,
        WireEvent::Bind { iface, .. }
            if matches!(iface.as_str(), "zwlr_layer_shell_v1" | "wp_viewporter" | "wp_single_pixel_buffer_manager_v1" | "wl_shm")
    )), "probe must not bind optional managers: {events:?}");

    drop(globals);
    drop(host);
    drop(_tx);
    server_thread.join().ok();
    Ok(())
}

#[test]
fn catcher_maps_after_own_configure_updates_holes_alone_and_destroys_in_order() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (log, mut tx, server_thread) = spawn_compositor(
        server,
        ServerCaps { auto_configure_catcher: false, ..ServerCaps::default() },
    );
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let (display, _) = display_for(&host);

    let opts = OverlayOptions { input: OverlayInput::All, ..Default::default() };
    let mut layer = LayerSurface::new(display, "popover", placement(), true, &opts, Some(3), false)
        .expect("overlay layer surface");
    let holes1 = OutsideArea { holes: vec![[100.2, 50.8, 320.0, 240.0]], bands: [0.0; 4] };
    layer.configure_outside("popover-catcher".into(), Some(holes1));

    // Overlay not yet configured -> catcher must not be created yet.
    let before_cfg = log.events();
    assert!(!before_cfg.iter().any(|e| matches!(e, WireEvent::GetLayerSurface { namespace, .. } if namespace == "popover-catcher")));

    // Dispatch overlay's initial configure -> catcher is created bufferless on same output & layer.
    while !layer.is_configured() {
        host_read_once(&host);
        let _ = layer.dispatch();
    }
    let state = log.wait_for(|s| s.layer_by_ns.contains_key("popover-catcher"));
    let (catcher_layer, catcher_surface) = state.layer_by_ns["popover-catcher"];
    let (_, overlay_surface) = state.layer_by_ns["popover"];

    // Wait for catcher's initial bufferless commit.
    let s1 = log.wait_for(|s| {
        s.events.contains(&WireEvent::SurfaceCommit { surface_id: catcher_surface })
    });
    assert!(s1.events.iter().any(|e| matches!(
        e,
        WireEvent::GetLayerSurface { layer_id, output_id, layer: 3, namespace, .. }
            if *layer_id == catcher_layer && *output_id != 0 && namespace == "popover-catcher"
    )));
    assert!(s1.events.contains(&WireEvent::LayerAnchor { layer_id: catcher_layer, anchor: 1 | 2 | 4 | 8 }));
    assert!(s1.events.contains(&WireEvent::LayerSize { layer_id: catcher_layer, width: 0, height: 0 }));
    assert!(s1.events.contains(&WireEvent::LayerExclusiveZone { layer_id: catcher_layer, zone: 0 }));
    assert!(s1.events.contains(&WireEvent::LayerKeyboardInteractivity { layer_id: catcher_layer, mode: 0 }));
    // No buffer attached before catcher's own configure!
    assert!(!s1.events.iter().any(|e| matches!(e, WireEvent::SurfaceAttach { surface_id, .. } if *surface_id == catcher_surface)));

    // Send catcher configure(1920, 1080) -> attaches 1x1 transparent single-pixel buffer, sets
    // viewport destination, and sets subtracted hole input region.
    let mut cfg = Vec::new();
    push_u32(&mut cfg, 99);
    push_u32(&mut cfg, 1920);
    push_u32(&mut cfg, 1080);
    send_msg(&mut tx, catcher_layer, 0, &cfg)?;
    host_read_once(&host);
    let _ = layer.dispatch();

    // Wait for the map commit (2nd catcher commit) so attach, set_destination, and input region
    // have all been read by the mock compositor thread before inspecting s2 or counting commits.
    let s2 = log.wait_for(|s| {
        s.events.iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: catcher_surface }).count() >= 2
    });
    assert!(s2.events.iter().any(|e| matches!(e, WireEvent::SurfaceAttach { surface_id, buffer_id } if *surface_id == catcher_surface && *buffer_id != 0)));
    assert!(s2.events.iter().any(|e| matches!(e, WireEvent::CreateSinglePixel { rgba: [0, 0, 0, 0], .. })));
    assert!(s2.events.iter().any(|e| matches!(e, WireEvent::SetDestination { width: 1920, height: 1080, .. })));

    // Update holes: sends one commit of catcher alone, zero commits of overlay!
    let overlay_commits_before = log
        .events()
        .iter()
        .filter(|e| **e == WireEvent::SurfaceCommit { surface_id: overlay_surface })
        .count();
    let catcher_commits_before = log
        .events()
        .iter()
        .filter(|e| **e == WireEvent::SurfaceCommit { surface_id: catcher_surface })
        .count();
    layer.set_outside(Some(OutsideArea { holes: vec![[0.0, 0.0, 1920.0, 40.0], [200.0, 50.0, 320.0, 240.0]], bands: [0.0; 4] }));
    let s3 = log.wait_for(|s| {
        s.events.iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: catcher_surface }).count()
            > catcher_commits_before
    });
    let overlay_commits_after = s3
        .events
        .iter()
        .filter(|e| **e == WireEvent::SurfaceCommit { surface_id: overlay_surface })
        .count();
    assert_eq!(overlay_commits_after, overlay_commits_before, "hole update must not commit overlay surface");

    // set_outside(None) destroys viewport and role first, then surface and buffer.
    layer.set_outside(None);
    let s4 = log.wait_for(|s| {
        s.events.iter().any(|e| matches!(e, WireEvent::DestroyBuffer { .. }))
    });
    let vp_pos = s4.events.iter().position(|e| matches!(e, WireEvent::DestroyViewport { .. })).unwrap();
    let role_pos = s4.events.iter().position(|e| *e == WireEvent::DestroyLayer { layer_id: catcher_layer }).unwrap();
    let surf_pos = s4.events.iter().position(|e| *e == WireEvent::DestroySurface { surface_id: catcher_surface }).unwrap();
    let buf_pos = s4.events.iter().position(|e| matches!(e, WireEvent::DestroyBuffer { .. })).unwrap();
    assert!(vp_pos < role_pos && role_pos < surf_pos && surf_pos < buf_pos, "unexpected teardown order: {:?}", &s4.events[vp_pos..=buf_pos]);

    drop(layer);
    drop(host);
    drop(tx);
    server_thread.join().ok();
    Ok(())
}

#[test]
fn catcher_pointer_and_touch_fire_without_leaking_and_bind_release_seat_for_input_none() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (log, mut tx, server_thread) = spawn_compositor(server, ServerCaps::default());
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let (display, _) = display_for(&host);

    // Overlay takes NO pointer input of its own; catcher must bind pointer+touch and release them.
    let opts = OverlayOptions { input: OverlayInput::None, ..Default::default() };
    let mut layer = LayerSurface::new(display, "popover", placement(), false, &opts, Some(3), false)
        .expect("overlay layer surface");
    layer.configure_outside(
        "popover-catcher".into(),
        Some(OutsideArea { holes: vec![[400.0, 200.0, 320.0, 240.0]], bands: [0.0; 4] }),
    );

    // Wait for overlay configure, catcher create + configure + map, and pointer/touch binds.
    let mut mapped_catcher = None;
    let deadline = crate::time::now() + Duration::from_secs(2);
    while crate::time::now() < deadline {
        host_read_once(&host);
        let _ = layer.dispatch();
        let snap = log.shared.lock().unwrap();
        if let Some(&(_, cs)) = snap.layer_by_ns.get("popover-catcher")
            && !snap.pointer_ids.is_empty()
            && !snap.touch_ids.is_empty()
            && snap.events.iter().any(|e| matches!(e, WireEvent::SurfaceAttach { surface_id, .. } if *surface_id == cs))
        {
            mapped_catcher = Some((cs, snap.pointer_ids[0], snap.touch_ids[0]));
            break;
        }
    }
    let (catcher_surface, pointer_id, touch_id) = mapped_catcher.expect("catcher mapped with pointer & touch");

    // 1. Clean pointer press + release outside hole fires OutsidePress(Primary) with no overlay Move/Button.
    let mut enter = Vec::new();
    push_u32(&mut enter, 10);
    push_u32(&mut enter, catcher_surface);
    push_u32(&mut enter, fixed_u32(50.0));
    push_u32(&mut enter, fixed_u32(50.0));
    send_msg(&mut tx, pointer_id, 0, &enter)?;
    let mut down = Vec::new();
    push_u32(&mut down, 11);
    push_u32(&mut down, 100);
    push_u32(&mut down, 0x110); // BTN_LEFT
    push_u32(&mut down, 1);     // Pressed
    send_msg(&mut tx, pointer_id, 3, &down)?;
    let mut up = Vec::new();
    push_u32(&mut up, 12);
    push_u32(&mut up, 110);
    push_u32(&mut up, 0x110);
    push_u32(&mut up, 0); // Released
    send_msg(&mut tx, pointer_id, 3, &up)?;

    host_read_once(&host);
    let changes = layer.dispatch();
    assert_eq!(changes.input.len(), 1);
    assert!(matches!(changes.input[0], Input::OutsidePress(p) if p.button == PointerButton::Primary));

    // 2. Drag from catcher into hole [400..720, 200..440] reports nothing.
    send_msg(&mut tx, pointer_id, 3, &down)?;
    let mut motion = Vec::new();
    push_u32(&mut motion, 115);
    push_u32(&mut motion, fixed_u32(500.0));
    push_u32(&mut motion, fixed_u32(300.0));
    send_msg(&mut tx, pointer_id, 2, &motion)?;
    send_msg(&mut tx, pointer_id, 3, &up)?;
    host_read_once(&host);
    let drag_changes = layer.dispatch();
    assert!(drag_changes.input.is_empty(), "drag ending in hole must not fire");

    // 3. Single-finger touch tap on catcher outside holes fires OutsidePress(Primary).
    let mut tdown = Vec::new();
    push_u32(&mut tdown, 20);
    push_u32(&mut tdown, 200);
    push_u32(&mut tdown, catcher_surface);
    push_u32(&mut tdown, 7); // touch id
    push_u32(&mut tdown, fixed_u32(80.0));
    push_u32(&mut tdown, fixed_u32(80.0));
    send_msg(&mut tx, touch_id, 0, &tdown)?;
    let mut tup = Vec::new();
    push_u32(&mut tup, 21);
    push_u32(&mut tup, 210);
    push_u32(&mut tup, 7);
    send_msg(&mut tx, touch_id, 1, &tup)?;
    host_read_once(&host);
    let touch_changes = layer.dispatch();
    assert_eq!(touch_changes.input.len(), 1);
    assert!(matches!(touch_changes.input[0], Input::OutsidePress(p) if p.button == PointerButton::Primary));

    // 3b. Hole updates during an in-flight pointer press preserve it if still outside, cancel if covered.
    let mut motion_out = Vec::new();
    push_u32(&mut motion_out, 215);
    push_u32(&mut motion_out, fixed_u32(50.0));
    push_u32(&mut motion_out, fixed_u32(50.0));
    send_msg(&mut tx, pointer_id, 2, &motion_out)?;
    send_msg(&mut tx, pointer_id, 3, &down)?;
    host_read_once(&host);
    assert!(layer.dispatch().input.is_empty());
    layer.set_outside(Some(OutsideArea { holes: vec![[400.0, 200.0, 320.0, 300.0]], bands: [0.0; 4] }));
    send_msg(&mut tx, pointer_id, 3, &up)?;
    host_read_once(&host);
    let keep_changes = layer.dispatch();
    assert_eq!(keep_changes.input.len(), 1);
    assert!(matches!(keep_changes.input[0], Input::OutsidePress(p) if p.button == PointerButton::Primary));

    send_msg(&mut tx, pointer_id, 3, &down)?;
    host_read_once(&host);
    assert!(layer.dispatch().input.is_empty());
    layer.set_outside(Some(OutsideArea { holes: vec![[0.0, 0.0, 100.0, 100.0]], bands: [0.0; 4] }));
    send_msg(&mut tx, pointer_id, 3, &up)?;
    host_read_once(&host);
    assert!(layer.dispatch().input.is_empty(), "hole update covering pointer press must cancel it");

    // 3c. Same for touch: hole update outside keeps the tap armed; covering hole cancels it.
    let mut tdown2 = Vec::new();
    push_u32(&mut tdown2, 22);
    push_u32(&mut tdown2, 220);
    push_u32(&mut tdown2, catcher_surface);
    push_u32(&mut tdown2, 8);
    push_u32(&mut tdown2, fixed_u32(200.0));
    push_u32(&mut tdown2, fixed_u32(200.0));
    send_msg(&mut tx, touch_id, 0, &tdown2)?;
    host_read_once(&host);
    assert!(layer.dispatch().input.is_empty());
    layer.set_outside(Some(OutsideArea { holes: vec![[0.0, 0.0, 120.0, 120.0]], bands: [0.0; 4] }));
    let mut tup2 = Vec::new();
    push_u32(&mut tup2, 23);
    push_u32(&mut tup2, 230);
    push_u32(&mut tup2, 8);
    send_msg(&mut tx, touch_id, 1, &tup2)?;
    host_read_once(&host);
    let touch_keep = layer.dispatch();
    assert_eq!(touch_keep.input.len(), 1);
    assert!(matches!(touch_keep.input[0], Input::OutsidePress(p) if p.button == PointerButton::Primary));

    send_msg(&mut tx, touch_id, 0, &tdown2)?;
    host_read_once(&host);
    assert!(layer.dispatch().input.is_empty());
    layer.set_outside(Some(OutsideArea { holes: vec![[150.0, 150.0, 100.0, 100.0]], bands: [0.0; 4] }));
    send_msg(&mut tx, touch_id, 1, &tup2)?;
    host_read_once(&host);
    assert!(layer.dispatch().input.is_empty(), "hole update covering touch press must cancel it");

    // 4. Disabling catcher releases pointer and touch since overlay itself takes no input.
    layer.set_outside(None);
    let s_rel = log.wait_for(|s| {
        s.events.contains(&WireEvent::ReleasePointer { pointer_id })
            && s.events.contains(&WireEvent::ReleaseTouch { touch_id })
    });
    assert!(s_rel.events.contains(&WireEvent::ReleasePointer { pointer_id }));
    assert!(s_rel.events.contains(&WireEvent::ReleaseTouch { touch_id }));

    drop(layer);
    drop(host);
    drop(tx);
    server_thread.join().ok();
    Ok(())
}

#[test]
fn catcher_falls_back_to_wl_shm_when_single_pixel_absent_and_skips_when_viewporter_or_pixel_missing() -> std::io::Result<()> {
    // Case 1: wl_shm fallback when wp_single_pixel_buffer_manager_v1 is absent.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, _tx, server_thread) = spawn_compositor(
            server,
            ServerCaps { single_pixel: false, ..ServerCaps::default() },
        );
        let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
        let (display, _) = display_for(&host);
        let opts = OverlayOptions::default();
        let mut layer = LayerSurface::new(display, "popover", placement(), true, &opts, Some(3), false)
            .expect("overlay layer");
        assert!(layer.supports_outside());
        layer.configure_outside("popover-catcher".into(), Some(OutsideArea::default()));

        let deadline = crate::time::now() + Duration::from_secs(2);
        while crate::time::now() < deadline {
            host_read_once(&host);
            let _ = layer.dispatch();
            if log.events().iter().any(|e| matches!(e, WireEvent::CreateShmBuffer { width: 1, height: 1, stride: 4, format: 0, .. })) {
                break;
            }
        }
        let events = log.events();
        assert!(events.iter().any(|e| matches!(e, WireEvent::CreateShmBuffer { width: 1, height: 1, stride: 4, format: 0, .. })));
        assert!(events.iter().any(|e| matches!(e, WireEvent::DestroyShmPool { .. })), "wl_shm_pool should be destroyed after creating buffer");

        // Drop destroys catcher cleanly before overlay surface.
        drop(layer);
        let done = log.wait_for(|s| s.events.iter().any(|e| matches!(e, WireEvent::DestroyBuffer { .. })));
        assert!(done.events.iter().any(|e| matches!(e, WireEvent::DestroyViewport { .. })));
        drop(host);
        drop(_tx);
        server_thread.join().ok();
    }

    // Case 2: No viewporter -> no catcher made and neither pixel manager bound.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, _tx, server_thread) = spawn_compositor(
            server,
            ServerCaps { viewporter: false, ..ServerCaps::default() },
        );
        let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
        let (display, _) = display_for(&host);
        let opts = OverlayOptions::default();
        let mut layer = LayerSurface::new(display, "popover", placement(), true, &opts, Some(3), false)
            .expect("overlay layer");
        assert!(!layer.supports_outside());
        layer.configure_outside("popover-catcher".into(), Some(OutsideArea::default()));
        while !layer.is_configured() {
            host_read_once(&host);
            let _ = layer.dispatch();
        }
        let events = log.events();
        assert!(!events.iter().any(|e| matches!(e, WireEvent::GetLayerSurface { namespace, .. } if namespace == "popover-catcher")));
        assert!(!events.iter().any(|e| matches!(e, WireEvent::Bind { iface, .. } if iface == "wp_single_pixel_buffer_manager_v1" || iface == "wl_shm")));
        drop(layer);
        drop(host);
        drop(_tx);
        server_thread.join().ok();
    }

    // Case 3: No single-pixel and no wl_shm -> no catcher made and viewporter not bound.
    {
        let (client, server) = UnixStream::pair()?;
        let (log, _tx, server_thread) = spawn_compositor(
            server,
            ServerCaps { single_pixel: false, shm: false, ..ServerCaps::default() },
        );
        let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
        let (display, _) = display_for(&host);
        let opts = OverlayOptions::default();
        let mut layer = LayerSurface::new(display, "popover", placement(), true, &opts, Some(3), false)
            .expect("overlay layer");
        assert!(!layer.supports_outside());
        layer.configure_outside("popover-catcher".into(), Some(OutsideArea::default()));
        while !layer.is_configured() {
            host_read_once(&host);
            let _ = layer.dispatch();
        }
        let events = log.events();
        assert!(!events.iter().any(|e| matches!(e, WireEvent::GetLayerSurface { namespace, .. } if namespace == "popover-catcher")));
        assert!(!events.iter().any(|e| matches!(e, WireEvent::Bind { iface, .. } if iface == "wp_viewporter")));
        drop(layer);
        drop(host);
        drop(_tx);
        server_thread.join().ok();
    }

    Ok(())
}

#[test]
fn catcher_follows_overlay_exclusive_zone_updates_live_and_subtracts_bands() -> std::io::Result<()> {
    let cases = [
        (ExclusiveZone::None, Some(OverlayPlacement::Rect { x: 0.0, y: 0.0, width: 320.0, height: 240.0 }), 0),
        (ExclusiveZone::Reserve(42), None, 0),
        (ExclusiveZone::Ignore, None, -1),
        (ExclusiveZone::Auto, Some(OverlayPlacement::FullScreen), -1),
    ];
    for (zone_policy, opt_placement, expected_zone) in cases {
        let (client, server) = UnixStream::pair()?;
        let (log, _tx, server_thread) = spawn_compositor(
            server,
            ServerCaps { auto_configure_catcher: false, ..ServerCaps::default() },
        );
        let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
        let (display, _) = display_for(&host);
        let opts = OverlayOptions { placement: opt_placement, ..Default::default() };
        let cfg = WaylandLayerConfig { layer: WaylandLayer::Top, exclusive_zone: zone_policy, span_edge: false, span_insets: None };
        let mut layer = LayerSurface::new_with_layer_config(display, "card", placement(), true, &opts, cfg, Some(3), false)
            .expect("overlay layer");
        layer.configure_outside("card-catcher".into(), Some(OutsideArea::default()));
        while !layer.is_configured() {
            host_read_once(&host);
            let _ = layer.dispatch();
        }
        let st = log.wait_for(|s| s.layer_by_ns.contains_key("card-catcher"));
        let (cl, cs) = st.layer_by_ns["card-catcher"];
        let s1 = log.wait_for(|s| s.events.contains(&WireEvent::SurfaceCommit { surface_id: cs }));
        assert!(s1.events.contains(&WireEvent::LayerAnchor { layer_id: cl, anchor: 1 | 2 | 4 | 8 }));
        assert!(s1.events.contains(&WireEvent::LayerSize { layer_id: cl, width: 0, height: 0 }));
        assert!(
            s1.events.contains(&WireEvent::LayerExclusiveZone { layer_id: cl, zone: expected_zone }),
            "expected catcher zone {expected_zone} for ({zone_policy:?}, {opt_placement:?}): {:?}",
            s1.events
        );
        drop(layer);
        drop(host);
        drop(_tx);
        server_thread.join().ok();
    }

    // Verify bottom band of 10 on 1000x600 configure, live resize, and live set_layer_config / set_placement zone updates.
    let (client, server) = UnixStream::pair()?;
    let (log, mut tx, server_thread) = spawn_compositor(
        server,
        ServerCaps { auto_configure_catcher: false, ..ServerCaps::default() },
    );
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let (display, _) = display_for(&host);
    let rect_place = Some(OverlayPlacement::Rect { x: 10.0, y: 10.0, width: 320.0, height: 240.0 });
    let opts = OverlayOptions { placement: rect_place, ..Default::default() };
    let cfg = WaylandLayerConfig { layer: WaylandLayer::Top, exclusive_zone: ExclusiveZone::None, span_edge: false, span_insets: None };
    let mut layer = LayerSurface::new_with_layer_config(display, "card", placement(), true, &opts, cfg, Some(3), false)
        .expect("overlay layer");
    layer.configure_outside("card-catcher".into(), Some(OutsideArea { holes: Vec::new(), bands: [0.0, 0.0, 10.0, 0.0] }));
    while !layer.is_configured() {
        host_read_once(&host);
        let _ = layer.dispatch();
    }
    let st = log.wait_for(|s| s.layer_by_ns.contains_key("card-catcher"));
    let (cl, cs) = st.layer_by_ns["card-catcher"];

    let mut cfg_msg = Vec::new();
    push_u32(&mut cfg_msg, 50);
    push_u32(&mut cfg_msg, 1000);
    push_u32(&mut cfg_msg, 600);
    send_msg(&mut tx, cl, 0, &cfg_msg)?;
    host_read_once(&host);
    let _ = layer.dispatch();
    let mapped = log.wait_for(|s| {
        s.events.contains(&WireEvent::SurfaceInputRegion { surface_id: cs, rects: vec![[0, 0, 1000, 590]] })
    });
    assert!(mapped.events.contains(&WireEvent::LayerExclusiveZone { layer_id: cl, zone: 0 }));

    // Resize clear area to 1000x550 -> bottom band shifts to y 540..550.
    let mut rsz = Vec::new();
    push_u32(&mut rsz, 51);
    push_u32(&mut rsz, 1000);
    push_u32(&mut rsz, 550);
    send_msg(&mut tx, cl, 0, &rsz)?;
    host_read_once(&host);
    let _ = layer.dispatch();
    log.wait_for(|s| {
        s.events.contains(&WireEvent::SurfaceInputRegion { surface_id: cs, rects: vec![[0, 0, 1000, 540]] })
    });

    // Commits so far: initial bufferless (1), map (2), resize (3).
    log.wait_for(|s| s.events.iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: cs }).count() == 3);

    // Live set_layer_config: None (0) -> Ignore (-1, commit 4) -> Reserve(36) (0, commit 5);
    // Reserve(48) and Auto keep catcher zone 0 and must not emit zone requests or commits.
    layer.set_layer_config(WaylandLayerConfig { exclusive_zone: ExclusiveZone::Ignore, ..cfg });
    log.wait_for(|s| s.events.iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: cs }).count() == 4);
    layer.set_layer_config(WaylandLayerConfig { exclusive_zone: ExclusiveZone::Reserve(36), ..cfg });
    log.wait_for(|s| s.events.iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: cs }).count() == 5);
    layer.set_layer_config(WaylandLayerConfig { exclusive_zone: ExclusiveZone::Reserve(48), ..cfg });
    layer.set_layer_config(WaylandLayerConfig { exclusive_zone: ExclusiveZone::Auto, ..cfg });

    // Live set_placement under Auto: Rect (0) -> FullScreen (-1, commit 6) -> Rect (0, commit 7).
    layer.set_placement(Some(OverlayPlacement::FullScreen));
    log.wait_for(|s| s.events.iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: cs }).count() == 6);
    layer.set_placement(rect_place);
    let final_snap = log.wait_for(|s| {
        s.events.iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: cs }).count() == 7
    });
    let catcher_zones: Vec<i32> = final_snap.events.iter().filter_map(|e| match *e {
        WireEvent::LayerExclusiveZone { layer_id, zone } if layer_id == cl => Some(zone),
        _ => None,
    }).collect();
    assert_eq!(catcher_zones, vec![0, -1, 0, -1, 0]);
    let catcher_commits = final_snap.events.iter().filter(|e| **e == WireEvent::SurfaceCommit { surface_id: cs }).count();
    assert_eq!(catcher_commits, 7, "unchanged catcher zone must not commit");

    drop(layer);
    drop(host);
    drop(tx);
    server_thread.join().ok();
    Ok(())
}

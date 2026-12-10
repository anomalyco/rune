use std::collections::HashMap;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use wayland_client::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::layer_shell_machine::activation::TokenPoll;
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::{KeyPolicy, OverlayOptions};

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

#[derive(Clone, Copy)]
enum MockBlur {
    None,
    Ext { initial_caps: u32 },
    Kde,
}

#[derive(Default)]
struct WireCounts {
    get_registry: usize,
    registries: Vec<u32>,
    syncs: usize,
    binds: HashMap<String, usize>,
    shell_destroyed: usize,
    cursor_shape_destroyed: usize,
    text_input_destroyed: usize,
    activation_destroyed: usize,
    ext_manager_ids: Vec<u32>,
    ext_blur_destroyed: usize,
    ext_blur_surfaces_created: usize,
    ext_blur_surfaces_destroyed: usize,
    ext_blur_region_sets: usize,
    kde_blur_created: usize,
    kde_blur_unset: usize,
    outputs_released: usize,
    fixes_destroy_registry: usize,
    fixes_destroyed: usize,
}

fn spawn_counting_compositor(
    server: UnixStream,
    with_wl_fixes: bool,
) -> (Arc<Mutex<WireCounts>>, std::thread::JoinHandle<()>) {
    spawn_counting_compositor_with(server, with_wl_fixes, true, MockBlur::None)
}

fn spawn_counting_compositor_with(
    mut server: UnixStream,
    with_wl_fixes: bool,
    with_layer_shell: bool,
    blur: MockBlur,
) -> (Arc<Mutex<WireCounts>>, std::thread::JoinHandle<()>) {
    let counts = Arc::new(Mutex::new(WireCounts::default()));
    let out = counts.clone();
    let handle = std::thread::spawn(move || {
        let mut registries: Vec<u32> = Vec::new();
        let mut shell_ids: Vec<u32> = Vec::new();
        let mut cursor_shape_ids: Vec<u32> = Vec::new();
        let mut text_input_ids: Vec<u32> = Vec::new();
        let mut activation_ids: Vec<u32> = Vec::new();
        let mut output_ids: Vec<u32> = Vec::new();
        let mut fixes_ids: Vec<u32> = Vec::new();
        let mut token_ids: Vec<u32> = Vec::new();
        let mut ext_manager_ids: Vec<u32> = Vec::new();
        let mut ext_surface_ids: Vec<u32> = Vec::new();
        let mut kde_manager_ids: Vec<u32> = Vec::new();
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
                registries.push(reg_id);
                {
                    let mut c = out.lock().unwrap();
                    c.get_registry += 1;
                    c.registries.push(reg_id);
                }
                let mut globals: Vec<(u32, &str, u32)> = vec![
                    (1, "wl_compositor", 6),
                    (3, "wl_seat", 8),
                    (4, "wp_cursor_shape_manager_v1", 1),
                    (5, "wl_output", 4),
                    (6, "zwp_text_input_manager_v3", 1),
                    (7, "xdg_activation_v1", 1),
                ];
                if with_layer_shell {
                    globals.push((2, "zwlr_layer_shell_v1", 4));
                }
                if with_wl_fixes {
                    globals.push((8, "wl_fixes", 1));
                }
                match blur {
                    MockBlur::None => {}
                    MockBlur::Ext { .. } => globals.push((10, "ext_background_effect_manager_v1", 1)),
                    MockBlur::Kde => globals.push((10, "org_kde_kwin_blur_manager", 1)),
                }
                for (name, iface, ver) in globals {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                out.lock().unwrap().syncs += 1;
                let cb_id = u32_at(&payload, 0);
                send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
            } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let Some((iface, after_str)) = str_at(&payload, 4) else {
                    continue;
                };
                let new_id_off = after_str + 4;
                if payload.len() < new_id_off + 4 {
                    continue;
                }
                let new_id = u32_at(&payload, new_id_off);
                *out.lock().unwrap().binds.entry(iface.clone()).or_insert(0) += 1;
                match iface.as_str() {
                    "zwlr_layer_shell_v1" => shell_ids.push(new_id),
                    "wl_seat" => {
                        send_msg(&mut server, new_id, 0, &7u32.to_ne_bytes()).ok();
                    }
                    "wp_cursor_shape_manager_v1" => cursor_shape_ids.push(new_id),
                    "wl_output" => output_ids.push(new_id),
                    "zwp_text_input_manager_v3" => text_input_ids.push(new_id),
                    "xdg_activation_v1" => activation_ids.push(new_id),
                    "wl_fixes" => fixes_ids.push(new_id),
                    "ext_background_effect_manager_v1" => {
                        ext_manager_ids.push(new_id);
                        out.lock().unwrap().ext_manager_ids.push(new_id);
                        if let MockBlur::Ext { initial_caps } = blur {
                            send_msg(&mut server, new_id, 0, &initial_caps.to_ne_bytes()).ok();
                        }
                    }
                    "org_kde_kwin_blur_manager" => kde_manager_ids.push(new_id),
                    _ => {}
                }
            } else if shell_ids.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                let layer_id = u32_at(&payload, 0);
                let mut cfg = Vec::new();
                push_u32(&mut cfg, 1);
                push_u32(&mut cfg, 200);
                push_u32(&mut cfg, 100);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
            } else if shell_ids.contains(&sender_id) && opcode == 1 {
                out.lock().unwrap().shell_destroyed += 1;
            } else if cursor_shape_ids.contains(&sender_id) && opcode == 0 {
                out.lock().unwrap().cursor_shape_destroyed += 1;
            } else if text_input_ids.contains(&sender_id) && opcode == 0 {
                out.lock().unwrap().text_input_destroyed += 1;
            } else if activation_ids.contains(&sender_id) && opcode == 0 {
                out.lock().unwrap().activation_destroyed += 1;
            } else if activation_ids.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                token_ids.push(u32_at(&payload, 0));
            } else if token_ids.contains(&sender_id) && opcode == 3 {
                let mut done = Vec::new();
                push_str(&mut done, "shared-token");
                send_msg(&mut server, sender_id, 0, &done).ok();
            } else if output_ids.contains(&sender_id) && opcode == 0 {
                out.lock().unwrap().outputs_released += 1;
            } else if fixes_ids.contains(&sender_id) && opcode == 0 {
                out.lock().unwrap().fixes_destroyed += 1;
            } else if fixes_ids.contains(&sender_id) && opcode == 1 {
                out.lock().unwrap().fixes_destroy_registry += 1;
            } else if ext_manager_ids.contains(&sender_id) && opcode == 0 {
                out.lock().unwrap().ext_blur_destroyed += 1;
            } else if ext_manager_ids.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                ext_surface_ids.push(u32_at(&payload, 0));
                out.lock().unwrap().ext_blur_surfaces_created += 1;
            } else if ext_surface_ids.contains(&sender_id) && opcode == 0 {
                out.lock().unwrap().ext_blur_surfaces_destroyed += 1;
            } else if ext_surface_ids.contains(&sender_id) && opcode == 1 {
                out.lock().unwrap().ext_blur_region_sets += 1;
            } else if kde_manager_ids.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                out.lock().unwrap().kde_blur_created += 1;
            } else if kde_manager_ids.contains(&sender_id) && opcode == 1 {
                out.lock().unwrap().kde_blur_unset += 1;
            }
        }
    });
    (counts, handle)
}

#[test]
fn showing_and_hiding_binds_no_global_again_with_or_without_wl_fixes() -> std::io::Result<()> {
    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let popout_opts = OverlayOptions::default();
    let launcher_opts = OverlayOptions { keys: KeyPolicy::Exclusive, ..OverlayOptions::default() };

    for with_wl_fixes in [false, true] {
        let (client, server) = UnixStream::pair()?;
        let (counts, server_thread) = spawn_counting_compositor(server, with_wl_fixes);
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));

        // 1. Show a persistent bar surface and retain an overlay handle (matching `OverlayCore`).
        let bar = super::super::LayerSurface::new(display, "bar", placement, true, &popout_opts, Some(5), false)
            .expect("bar configured");
        let overlay_holder = bar.globals_handle();

        // 2. Repeatedly show and hide popouts and launchers (including activation tokens) while
        //    the bar is visible.
        for i in 0..5 {
            let popout = super::super::LayerSurface::new(display, "popout", placement, true, &popout_opts, Some(5), false)
                .expect("popout configured");
            let surface_weak = Arc::downgrade(popout.surface.object_data().unwrap());
            let layer_weak = Arc::downgrade(popout.layer().object_data().unwrap());
            drop(popout);
            assert!(surface_weak.upgrade().is_none(), "popout {i} wl_surface leaked on hide");
            assert!(layer_weak.upgrade().is_none(), "popout {i} layer surface leaked on hide");
        }
        for _ in 0..3 {
            let launcher = super::super::LayerSurface::new(display, "launcher", placement, true, &launcher_opts, Some(5), false)
                .expect("launcher configured");
            let mut token = launcher.start_activation_token().expect("activation token");
            drop(launcher);
            loop {
                match token.dispatch() {
                    TokenPoll::Done(tok) => {
                        assert_eq!(tok.as_deref(), Some("shared-token"));
                        break;
                    }
                    TokenPoll::Pending => host_read_once(&host),
                }
            }
            drop(token);
        }

        // Capture weak refs to every shared global's ObjectData before hiding the bar.
        let shared_weaks = {
            let mut v = vec![
                ("registry", bar.globals.registry_object_data().expect("registry data")),
                ("compositor", Arc::downgrade(bar.globals.compositor().object_data().unwrap())),
                ("shell", Arc::downgrade(bar.globals.layer_shell().expect("shell").object_data().unwrap())),
            ];
            v.extend(bar.globals.optional_object_data());
            v
        };

        // 3. Hide the bar so 0 live LayerSurfaces exist, while `overlay_holder` keeps shared
        //    globals alive (single-overlay launcher/menu case). Show and hide 3 more times.
        drop(bar);
        for _ in 0..3 {
            let single = super::super::LayerSurface::new(display, "single", placement, true, &launcher_opts, Some(5), false)
                .expect("single overlay configured");
            drop(single);
        }

        // Shared globals must still be alive before the last holder drops.
        {
            let c = counts.lock().unwrap();
            assert_eq!(c.shell_destroyed, 0, "shared globals must not tear down while a holder lives (wl_fixes={with_wl_fixes})");
        }

        // 4. Drop the last holder; every shared global must tear down cleanly.
        drop(overlay_holder);
        for (name, weak) in &shared_weaks {
            assert!(weak.upgrade().is_none(), "{name} ObjectData still alive after last holder dropped (wl_fixes={with_wl_fixes})");
        }

        drop(host);
        server_thread.join().unwrap();

        let c = counts.lock().unwrap();
        assert_eq!(c.get_registry, 1, "expected exactly 1 wl_registry (wl_fixes={with_wl_fixes})");
        for iface in [
            "wl_compositor",
            "zwlr_layer_shell_v1",
            "wp_cursor_shape_manager_v1",
            "wl_output",
            "zwp_text_input_manager_v3",
            "xdg_activation_v1",
        ] {
            assert_eq!(
                c.binds.get(iface).copied().unwrap_or(0),
                1,
                "expected exactly 1 bind of {iface} across all show/hide cycles (wl_fixes={with_wl_fixes})"
            );
        }
        assert_eq!(c.shell_destroyed, 1, "expected 1 zwlr_layer_shell_v1.destroy (wl_fixes={with_wl_fixes})");
        assert_eq!(c.cursor_shape_destroyed, 1, "expected 1 wp_cursor_shape_manager_v1.destroy (wl_fixes={with_wl_fixes})");
        assert_eq!(c.text_input_destroyed, 1, "expected 1 zwp_text_input_manager_v3.destroy (wl_fixes={with_wl_fixes})");
        assert_eq!(c.activation_destroyed, 1, "expected 1 xdg_activation_v1.destroy (wl_fixes={with_wl_fixes})");
        assert_eq!(c.outputs_released, 1, "expected 1 wl_output.release (wl_fixes={with_wl_fixes})");
        let expected_fixes = usize::from(with_wl_fixes);
        assert_eq!(c.fixes_destroy_registry, expected_fixes, "wl_fixes.destroy_registry count (wl_fixes={with_wl_fixes})");
        assert_eq!(c.fixes_destroyed, expected_fixes, "wl_fixes.destroy count (wl_fixes={with_wl_fixes})");
    }
    Ok(())
}

#[test]
fn peer_surface_reports_pending_events_after_sibling_drains_shared_connection() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (_counts, server_thread) = spawn_counting_compositor(server, false);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();

    let mut a = super::super::LayerSurface::new(display, "peer-a", placement, false, &options, None, false)
        .expect("peer a");
    let mut b = super::super::LayerSurface::new(display, "peer-b", placement, false, &options, None, false)
        .expect("peer b");
    while (!a.is_configured() || !b.is_configured()) && a.is_live() && b.is_live() {
        host_read_once(&host);
        let _ = a.dispatch();
        let _ = b.dispatch();
    }
    assert!(a.is_configured() && b.is_configured());
    assert!(!a.has_pending_events());
    assert!(!b.has_pending_events());

    // Queue a preferred_buffer_scale event only for surface B, then dispatch surface A first.
    let b_surface_id = b.surface.id().protocol_id();
    send_msg(&mut server_tx, b_surface_id, 2, &2u32.to_ne_bytes())?;
    host_read_once(&host);

    // Dispatching A drains the shared libwayland C queue, moving B's event into B's Rust buffer.
    let changes_a = a.dispatch();
    assert_eq!(changes_a.scale, None);
    assert!(!a.has_pending_events(), "surface A already drained its queue");
    assert!(
        b.has_pending_events(),
        "surface B must still report pending events after sibling A drained the shared C queue"
    );

    let changes_b = b.dispatch();
    assert_eq!(changes_b.scale, Some(crate::platform::layer_shell_machine::scale::SurfaceScale::Integer(2)));
    assert!(!b.has_pending_events());

    drop(b);
    drop(a);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn global_remove_releases_cached_output_and_rebinds_replacement() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (counts, server_thread) = spawn_counting_compositor(server, false);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();

    let first = super::super::LayerSurface::new(display, "out-1", placement, false, &options, Some(5), false)
        .expect("first output surface");
    let reg_proto_id = first.globals.registry_id().protocol_id();
    let holder = first.globals_handle();
    drop(first);

    // Compositor unplugs output 5 and plugs in output 9.
    send_msg(&mut server_tx, reg_proto_id, 1, &5u32.to_ne_bytes())?;
    let mut new_out = Vec::new();
    push_u32(&mut new_out, 9);
    push_str(&mut new_out, "wl_output");
    push_u32(&mut new_out, 4);
    send_msg(&mut server_tx, reg_proto_id, 0, &new_out)?;
    host_read_once(&host);

    // Requesting removed output 5 must not return a stale proxy; requesting output 9 binds it once.
    let second = super::super::LayerSurface::new(display, "out-2", placement, false, &options, Some(9), false)
        .expect("replacement output surface");
    assert!(second.globals.output(5).is_none(), "removed output 5 must return None");
    let third = super::super::LayerSurface::new(display, "out-3", placement, false, &options, Some(9), false)
        .expect("reused replacement output surface");
    drop(third);
    drop(second);
    drop(holder);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();

    let c = counts.lock().unwrap();
    assert_eq!(c.get_registry, 1);
    assert_eq!(c.binds.get("wl_output").copied().unwrap_or(0), 2, "output 5 once, output 9 once");
    assert_eq!(c.outputs_released, 2, "both output 5 (on global_remove) and output 9 (on drop) released");
    Ok(())
}

#[test]
fn rapid_output_rebind_reusing_protocol_id_preserves_released_lookup_for_peer_queue() -> std::io::Result<()> {
    use crate::platform::layer_shell_machine::readiness::CloseKind;

    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (_counts, server_thread) = spawn_counting_compositor(server, false);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();

    let mut peer_a = super::super::LayerSurface::new(display, "hotplug-a", placement, false, &options, None, false)
        .expect("peer a");
    let mut peer_b = super::super::LayerSurface::new(display, "hotplug-b", placement, false, &options, None, false)
        .expect("peer b");
    while (!peer_a.is_configured() || !peer_b.is_configured()) && peer_a.is_live() && peer_b.is_live() {
        host_read_once(&host);
        let _ = peer_a.dispatch();
        let _ = peer_b.dispatch();
    }

    let out5 = peer_a.globals.output(5).expect("bound output 5");
    let out5_proto_id = out5.id().protocol_id();
    drop(out5);
    let reg_proto_id = peer_a.globals.registry_id().protocol_id();
    let b_surface_id = peer_b.surface.id().protocol_id();
    let b_layer_id = peer_b.layer().id().protocol_id();

    // Queue enter(5), leave(5), closed for peer_b alongside GlobalRemove(5), then let peer_a
    // drain first so SharedGlobals releases output 5 while peer_b's events stay buffered.
    send_msg(&mut server_tx, b_surface_id, 0, &out5_proto_id.to_ne_bytes())?;
    send_msg(&mut server_tx, b_surface_id, 1, &out5_proto_id.to_ne_bytes())?;
    send_msg(&mut server_tx, b_layer_id, 1, &[])?;
    send_msg(&mut server_tx, reg_proto_id, 1, &5u32.to_ne_bytes())?;
    host_read_once(&host);
    assert_eq!(peer_a.dispatch().closed, None);

    // Before peer_b dispatches, compositor deletes out5_proto_id and announces replacement
    // output 9, which SharedGlobals binds onto the reused protocol_id.
    send_msg(&mut server_tx, 1, 1, &out5_proto_id.to_ne_bytes())?;
    let mut new_out = Vec::new();
    push_u32(&mut new_out, 9);
    push_str(&mut new_out, "wl_output");
    push_u32(&mut new_out, 4);
    send_msg(&mut server_tx, reg_proto_id, 0, &new_out)?;
    host_read_once(&host);
    host.backend().dispatch_inner_queue().ok();
    assert_eq!(peer_a.dispatch().closed, None);

    let out9 = peer_a.globals.output(9).expect("bound replacement output 9");
    assert_eq!(
        out9.id().protocol_id(),
        out5_proto_id,
        "replacement output 9 must reuse deleted client protocol_id {out5_proto_id}",
    );
    assert_eq!(
        peer_b.globals.released_outputs().lookup(out5_proto_id),
        Some(5),
        "binding replacement output 9 must not forget released (proto_id, 5) before peer_b drains",
    );

    // Peer B now dispatches its buffered pre-release enter/leave/closed and still resolves 5.
    let b_changes = peer_b.dispatch();
    assert_eq!(b_changes.closed, Some(CloseKind::OutputGone));
    assert!(!peer_b.is_live());

    drop(out9);
    drop(peer_b);
    drop(peer_a);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn a_translucent_overlay_shown_again_binds_nothing_for_its_blur() -> std::io::Result<()> {
    use crate::WindowBackdrop;
    use crate::platform::wayland::backdrop::SurfaceBlur;
    use crate::platform::wayland::backdrop::region::RegionSpec;

    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();

    for (label, blur_mode, expected_mgr_binds, expected_active) in [
        ("none", MockBlur::None, 0usize, WindowBackdrop::None),
        ("ext", MockBlur::Ext { initial_caps: 1 }, 1usize, WindowBackdrop::Blur),
        ("kde", MockBlur::Kde, 1usize, WindowBackdrop::Blur),
    ] {
        let (client, server) = UnixStream::pair()?;
        let (counts, server_thread) = spawn_counting_compositor_with(server, false, true, blur_mode);
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));

        let show = || {
            let surface = super::super::LayerSurface::new(display, "menu", placement, true, &options, Some(5), false)
                .expect("menu");
            let (raw_display, raw_window) = surface.raw_handles();
            let mut blur = SurfaceBlur::from_raw_handles(raw_display, raw_window).expect("blur controller");
            let outcome = blur.sync_backdrop(
                WindowBackdrop::Blur,
                true,
                Some(wgpu::CompositeAlphaMode::PreMultiplied),
                false,
                RegionSpec::from_surface((200, 100), 1.0, 0.0),
                &[],
                false,
                1.0,
                true,
                false,
            );
            assert_eq!(outcome.active, expected_active, "blur mode {label}");
            let holder = surface.globals_handle();
            drop(blur);
            drop(surface);
            holder
        };

        let snapshot = || {
            host.roundtrip().unwrap();
            let c = counts.lock().unwrap();
            let ext_binds = c.binds.get("ext_background_effect_manager_v1").copied().unwrap_or(0);
            let kde_binds = c.binds.get("org_kde_kwin_blur_manager").copied().unwrap_or(0);
            (c.get_registry, c.binds.get("wl_compositor").copied().unwrap_or(0), ext_binds + kde_binds, c.syncs)
        };

        let holder = show();
        let (reg1, comp1, mgr1, sync1) = snapshot();
        assert_eq!((reg1, comp1, mgr1), (1, 1, expected_mgr_binds), "first show counts ({label})");

        for _ in 0..5 {
            let _ = show();
        }
        let (reg6, comp6, mgr6, sync6) = snapshot();
        assert_eq!((reg6, comp6, mgr6), (1, 1, expected_mgr_binds), "six-show counts ({label})");
        // Only the second `snapshot()`'s own `host.roundtrip()` adds a sync; the 5 repeat shows add 0.
        assert_eq!(sync6 - sync1, 1, "repeat shows must send 0 wl_display.sync roundtrips ({label})");

        drop(holder);
        drop(host);
        server_thread.join().unwrap();

        let c = counts.lock().unwrap();
        if matches!(blur_mode, MockBlur::Ext { .. }) {
            assert_eq!(c.ext_blur_destroyed, 1, "ext blur manager destroyed once on last holder drop");
            assert_eq!(c.ext_blur_surfaces_created, 6);
            assert_eq!(c.ext_blur_surfaces_destroyed, 6);
        } else if matches!(blur_mode, MockBlur::Kde) {
            assert_eq!(c.kde_blur_created, 6);
            assert_eq!(c.kde_blur_unset, 6);
        }
    }
    Ok(())
}

#[test]
fn a_hidden_translucent_overlay_rests_after_a_hotplug() -> std::io::Result<()> {
    use crate::platform::wayland::backdrop::SurfaceBlur;
    use crate::window::wayland_wake::{Effect, Event, State, step};

    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (counts, server_thread) = spawn_counting_compositor(server, false);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));

    // A prewarmed overlay before its first show: a live layer surface, hidden, with its blur.
    let mut hidden = super::super::LayerSurface::new(display, "launcher", placement, true, &options, Some(5), false)
        .expect("launcher");
    let (raw_display, raw_window) = hidden.raw_handles();
    let mut blur = SurfaceBlur::from_raw_handles(raw_display, raw_window).expect("blur controller");
    host.roundtrip().unwrap();
    let _ = hidden.drain();
    let _ = blur.poll_capability_change();
    assert!(!hidden.has_pending_events() && !blur.has_pending_events(), "at rest before the hotplug");

    // A display is plugged in: every wl_registry the client made is told of the new wl_output.
    let registries = counts.lock().unwrap().registries.clone();
    assert_eq!(registries.len(), 1, "expected one shared wl_registry");
    for registry in registries {
        let mut global = Vec::new();
        push_u32(&mut global, 9);
        push_str(&mut global, "wl_output");
        push_u32(&mut global, 4);
        send_msg(&mut server_tx, registry, 0, &global)?;
    }
    host.roundtrip().unwrap();

    // 100 turns of the loop in which the compositor says nothing more.
    let (mut wake, mut wakes) = (State::Watching, 0);
    for _ in 0..100 {
        let _ = hidden.drain();
        let _ = blur.poll_capability_change();
        let has_pending_events = hidden.has_pending_events() || blur.has_pending_events();
        for effect in step(&mut wake, Event::AboutToWait { wake_on_read: true, has_pending_events }) {
            if effect == Effect::SendWake {
                wakes += 1;
            }
        }
        let _ = step(&mut wake, Event::WakeReceived);
    }

    drop(blur);
    drop(hidden);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    assert_eq!(wakes, 0, "turns of 100 that sent WakeEvent::LayerPending");
    Ok(())
}

#[test]
fn a_hidden_translucent_overlay_dispatches_blur_capability_changes_and_rests() -> std::io::Result<()> {
    use crate::WindowBackdrop;
    use crate::platform::wayland::backdrop::SurfaceBlur;
    use crate::platform::wayland::backdrop::region::RegionSpec;
    use crate::window::wayland_wake::{Effect, Event, State, step};

    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (counts, server_thread) =
        spawn_counting_compositor_with(server, false, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));

    let mut hidden = super::super::LayerSurface::new(display, "prewarm-blur", placement, true, &options, Some(5), false)
        .expect("prewarm-blur");
    let (raw_display, raw_window) = hidden.raw_handles();
    let mut blur = SurfaceBlur::from_raw_handles(raw_display, raw_window).expect("blur controller");
    let sync = |blur: &mut SurfaceBlur| {
        blur.sync_backdrop(
            WindowBackdrop::Blur,
            true,
            Some(wgpu::CompositeAlphaMode::PreMultiplied),
            false,
            RegionSpec::from_surface((200, 100), 1.0, 0.0),
            &[],
            false,
            1.0,
            true,
            false,
        )
    };
    assert_eq!(sync(&mut blur).active, WindowBackdrop::Blur);
    host.roundtrip().unwrap();
    let _ = hidden.drain();
    assert!(!hidden.has_pending_events() && !blur.has_pending_events());

    let ext_mgr_id = counts.lock().unwrap().ext_manager_ids[0];

    // 1. Compositor revokes blur capability while the prewarmed overlay is hidden.
    send_msg(&mut server_tx, ext_mgr_id, 0, &0u32.to_ne_bytes())?;
    host.roundtrip().unwrap();
    let _ = hidden.drain();
    // Even after `hidden.drain()` drained the shared globals queue, `blur` must still report
    // pending work until `poll_capability_change` + `sync_backdrop` observe the capability change.
    assert!(blur.has_pending_events(), "surface blur must notice capability change drained by peer");
    assert!(blur.poll_capability_change(), "revoked capability must trigger re-sync");
    assert_eq!(sync(&mut blur).active, WindowBackdrop::None);

    let (mut wake, mut wakes) = (State::Watching, 0);
    for _ in 0..100 {
        let _ = hidden.drain();
        if blur.poll_capability_change() {
            let _ = sync(&mut blur);
        }
        let has_pending_events = hidden.has_pending_events() || blur.has_pending_events();
        for effect in step(&mut wake, Event::AboutToWait { wake_on_read: true, has_pending_events }) {
            if effect == Effect::SendWake {
                wakes += 1;
            }
        }
        let _ = step(&mut wake, Event::WakeReceived);
    }
    assert_eq!(wakes, 0, "hidden overlay must rest after syncing capability revocation");

    // 2. Compositor re-enables blur capability while still hidden; the blur region is re-applied
    //    and flushed ready for the first show, and the hidden loop rests again.
    send_msg(&mut server_tx, ext_mgr_id, 0, &1u32.to_ne_bytes())?;
    host.roundtrip().unwrap();
    let _ = hidden.drain();
    assert!(blur.poll_capability_change(), "restored capability must trigger re-sync");
    assert_eq!(sync(&mut blur).active, WindowBackdrop::Blur);
    assert!(!hidden.has_pending_events() && !blur.has_pending_events());

    host.roundtrip().unwrap();
    {
        let c = counts.lock().unwrap();
        assert_eq!(c.ext_blur_surfaces_created, 2, "blur surface created initially and recreated on re-grant");
        assert_eq!(c.ext_blur_surfaces_destroyed, 1, "blur surface destroyed on capability revocation");
        assert_eq!(c.ext_blur_region_sets, 2, "blur region set initially and re-applied on re-grant");
    }

    drop(blur);
    drop(hidden);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn blur_works_without_layer_shell_and_tears_down_cleanly_without_shutdown() -> std::io::Result<()> {
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_compositor::WlCompositor;
    use wayland_client::protocol::wl_registry::WlRegistry;
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Dispatch, QueueHandle};
    use winit::raw_window_handle::{RawWindowHandle, WaylandWindowHandle};

    use crate::WindowBackdrop;
    use crate::platform::wayland::backdrop::SurfaceBlur;
    use crate::platform::wayland::backdrop::region::RegionSpec;

    struct HostState;
    impl Dispatch<WlRegistry, GlobalListContents> for HostState {
        fn event(_: &mut Self, _: &WlRegistry, _: wayland_client::protocol::wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlCompositor, ()> for HostState {
        fn event(_: &mut Self, _: &WlCompositor, _: <WlCompositor as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlSurface, ()> for HostState {
        fn event(_: &mut Self, _: &WlSurface, _: <WlSurface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    let (client, server) = UnixStream::pair()?;
    let (counts, server_thread) =
        spawn_counting_compositor_with(server, false, false, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let (globals, queue) = registry_queue_init::<HostState>(&host).expect("host registry");
    let compositor = globals.bind::<WlCompositor, _, _>(&queue.handle(), 1..=6, ()).expect("compositor");
    let surface = compositor.create_surface(&queue.handle(), ());
    queue.flush().ok();

    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let window = RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(surface.id().as_ptr().cast()).unwrap(),
    ));

    let mut blur = SurfaceBlur::from_raw_handles(display, window).expect("blur without layer-shell");
    // Attempting a layer surface on a compositor without zwlr_layer_shell_v1 fails cleanly and
    // reuses SharedGlobals without creating a second registry or re-binding wl_compositor.
    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    assert!(matches!(
        super::super::LayerSurface::new(display, "no-shell", placement, true, &OverlayOptions::default(), None, false),
        Err(super::super::NewError::Unavailable),
    ));

    let outcome = blur.sync_backdrop(
        WindowBackdrop::Blur,
        true,
        Some(wgpu::CompositeAlphaMode::PreMultiplied),
        false,
        RegionSpec::from_surface((200, 100), 1.0, 0.0),
        &[],
        false,
        1.0,
        false,
        false,
    );
    assert_eq!(outcome.active, WindowBackdrop::Blur);

    // Dropping `blur` without calling `backdrop::shutdown()` tears down the shared controller
    // strictly before `host` closes the display (matching stack-unwind order on panic).
    drop(blur);
    surface.destroy();
    queue.flush().ok();
    drop(compositor);
    drop(globals);
    drop(queue);
    drop(host);
    server_thread.join().unwrap();

    let c = counts.lock().unwrap();
    // 1 registry + 1 compositor from the test harness `host`, plus 1 shared between blur & layer-shell check.
    assert_eq!(c.get_registry, 2);
    assert_eq!(c.binds.get("wl_compositor").copied().unwrap_or(0), 2);
    assert_eq!(c.ext_blur_destroyed, 1);
    assert_eq!(c.ext_blur_surfaces_created, 1);
    assert_eq!(c.ext_blur_surfaces_destroyed, 1);
    assert_eq!(c.ext_blur_region_sets, 1);
    Ok(())
}

#[test]
fn dead_display_drops_shared_globals_without_sending_destroys_or_touching_closed_display() -> std::io::Result<()> {
    // 1. Marked dead while the socket is still readable: Drop must release the pool slot without
    //    sending any destroy/release requests on the wire (fails on the unguarded drop).
    let (client, server) = UnixStream::pair()?;
    let (counts, server_thread) =
        spawn_counting_compositor_with(server, true, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let wl = WaylandDisplayHandle::new(NonNull::new(host.display().id().as_ptr().cast()).unwrap());
    let key = wl.display.as_ptr() as usize;
    let globals = super::SharedGlobals::acquire_display(wl).expect("acquire_display");
    assert!(globals.layer_shell().is_some(), "layer shell bound");
    let _ = globals.ensure_blur_bound();
    assert!(globals.output(5).is_some(), "output 5 bound");
    host.roundtrip().unwrap();

    super::SharedGlobals::mark_display_dead(key);
    assert!(globals.is_dead());
    drop(globals);
    assert!(super::pool().get(key).is_none(), "dead globals still release their pool entry");

    host.roundtrip().unwrap();
    drop(host);
    server_thread.join().unwrap();
    {
        let c = counts.lock().unwrap();
        assert_eq!(c.ext_blur_destroyed, 0, "dead drop must not destroy ext_background_effect_manager_v1");
        assert_eq!(c.shell_destroyed, 0, "dead drop must not destroy zwlr_layer_shell_v1");
        assert_eq!(c.outputs_released, 0, "dead drop must not release wl_output");
        assert_eq!(c.fixes_destroy_registry, 0, "dead drop must not invoke wl_fixes.destroy_registry");
        assert_eq!(c.fixes_destroyed, 0, "dead drop must not destroy wl_fixes");
    }

    // 2. Real compositor disconnect followed by closing the owning host Connection
    //    (wl_display_disconnect) BEFORE dropping SharedGlobals: Drop must consult last_error()
    //    via is_dead() and forget the foreign Connection instead of touching the freed wl_display.
    let (client2, server2) = UnixStream::pair()?;
    let server2_ctl = server2.try_clone()?;
    let (_counts2, server_thread2) =
        spawn_counting_compositor_with(server2, false, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host2) = Connection::from_socket(client2) else {
        return Ok(());
    };
    let wl2 = WaylandDisplayHandle::new(NonNull::new(host2.display().id().as_ptr().cast()).unwrap());
    let globals2 = super::SharedGlobals::acquire_display(wl2).expect("acquire_display 2");
    assert!(globals2.layer_shell().is_some());
    let _ = globals2.ensure_blur_bound();

    server2_ctl.shutdown(std::net::Shutdown::Both)?;
    host_read_once(&host2);
    assert!(globals2.dispatch_inner_queue().is_err(), "foreign backend observes fatal disconnect");
    assert!(globals2.is_dead(), "is_dead reports fatal last_error without manual mark_dead");

    drop(host2);
    drop(globals2);
    drop(server2_ctl);
    server_thread2.join().unwrap();
    Ok(())
}

#[test]
fn mark_display_dead_marks_evicted_retired_shared_globals_before_display_close() -> std::io::Result<()> {
    use std::sync::atomic::Ordering;

    // 1. Live socket: an evicted/retired SharedGlobals still held by a caller is no longer
    //    returned by pool().get(key), yet mark_display_dead(key) must mark BOTH retired and
    //    current instances dead so neither sends destroy/release requests on drop.
    let (client, server) = UnixStream::pair()?;
    let (counts, server_thread) =
        spawn_counting_compositor_with(server, true, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let wl = WaylandDisplayHandle::new(NonNull::new(host.display().id().as_ptr().cast()).unwrap());
    let key = wl.display.as_ptr() as usize;

    let retired = super::SharedGlobals::acquire_display(wl).expect("acquire retired");
    assert!(retired.layer_shell().is_some());
    assert!(retired.ensure_blur_bound() >= 1);
    assert!(retired.output(5).is_some());

    // Evict `retired` by temporarily flipping its fatal flag, acquire a replacement, then clear
    // the flag to model an unmarked retired instance still owned by a long-lived wire holder.
    retired.fatal.store(true, Ordering::Release);
    let current = super::SharedGlobals::acquire_display(wl).expect("acquire current");
    retired.fatal.store(false, Ordering::Release);
    assert!(!Arc::ptr_eq(&retired, &current));
    assert!(super::pool().get(key).is_some_and(|g| Arc::ptr_eq(&g, &current)));
    assert!(!retired.is_dead());
    assert!(!current.is_dead());
    assert!(current.layer_shell().is_some());
    host.roundtrip().unwrap();

    super::SharedGlobals::mark_display_dead(key);
    assert!(retired.is_dead(), "mark_display_dead must mark retired SharedGlobals dead");
    assert!(current.is_dead(), "mark_display_dead must mark current SharedGlobals dead");

    drop(retired);
    drop(current);
    assert!(super::pool().get(key).is_none());

    host.roundtrip().unwrap();
    drop(host);
    server_thread.join().unwrap();
    {
        let c = counts.lock().unwrap();
        assert_eq!(c.ext_blur_destroyed, 0, "retired/current dead drop must not destroy ext blur");
        assert_eq!(c.shell_destroyed, 0, "retired/current dead drop must not destroy layer shell");
        assert_eq!(c.outputs_released, 0, "retired/current dead drop must not release wl_output");
        assert_eq!(c.fixes_destroy_registry, 0, "retired/current dead drop must not invoke wl_fixes");
    }

    // 2. Closed wl_display: close host Connection BEFORE dropping the retired SharedGlobals
    //    marked dead via mark_display_dead(key); must not touch freed wl_display memory.
    let (client2, server2) = UnixStream::pair()?;
    let (_counts2, server_thread2) =
        spawn_counting_compositor_with(server2, false, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host2) = Connection::from_socket(client2) else {
        return Ok(());
    };
    let wl2 = WaylandDisplayHandle::new(NonNull::new(host2.display().id().as_ptr().cast()).unwrap());
    let key2 = wl2.display.as_ptr() as usize;

    let retired2 = super::SharedGlobals::acquire_display(wl2).expect("acquire retired2");
    assert!(retired2.layer_shell().is_some());
    retired2.fatal.store(true, Ordering::Release);
    let current2 = super::SharedGlobals::acquire_display(wl2).expect("acquire current2");
    retired2.fatal.store(false, Ordering::Release);
    assert!(!Arc::ptr_eq(&retired2, &current2));

    super::SharedGlobals::mark_display_dead(key2);
    drop(host2);
    drop(current2);
    drop(retired2);
    server_thread2.join().unwrap();
    Ok(())
}

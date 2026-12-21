use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::mpsc;
use std::time::Duration;

use rune_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use crate::el::Align;
use crate::overlay::wayland_layer::WaylandLayerConfig;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::{ExclusiveZone, OverlayOptions, WaylandLayer};

#[derive(Debug, PartialEq, Eq)]
enum WireRequest {
    GetLayerSurface { layer_id: u32, layer: u32 },
    SetSize { width: u32, height: u32 },
    SetAnchor(u32),
    SetExclusiveZone(i32),
    SetMargin { top: i32, right: i32, bottom: i32, left: i32 },
    SetLayer(u32),
    AckConfigure(u32),
}

fn spawn_bar_compositor(
    mut server: UnixStream,
    layer_shell_version: u32,
) -> (mpsc::Receiver<WireRequest>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut registry_id = 0u32;
        let mut shell_id = 0u32;
        let mut layer_id = 0u32;
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let size = (word1 >> 16) as usize;
            let opcode = (word1 & 0xffff) as u16;
            if size < 8 { break; }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() { break; }
            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                registry_id = u32_at(&payload, 0);
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 6u32),
                    (2, "zwlr_layer_shell_v1", layer_shell_version),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, registry_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
            } else if sender_id == registry_id && registry_id != 0 && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let str_len = u32_at(&payload, 4) as usize;
                let str_padded = (str_len + 3) & !3;
                let new_id_off = 8 + str_padded + 4;
                if name == 2 && payload.len() >= new_id_off + 4 {
                    shell_id = u32_at(&payload, new_id_off);
                }
            } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 16 {
                // zwlr_layer_shell_v1.get_layer_surface(id, surface, output, layer, namespace)
                layer_id = u32_at(&payload, 0);
                let layer = u32_at(&payload, 12);
                tx.send(WireRequest::GetLayerSurface { layer_id, layer }).ok();
            } else if sender_id == layer_id && layer_id != 0 {
                match opcode {
                    0 if payload.len() >= 8 => {
                        tx.send(WireRequest::SetSize {
                            width: u32_at(&payload, 0),
                            height: u32_at(&payload, 4),
                        }).ok();
                    }
                    1 if payload.len() >= 4 => {
                        tx.send(WireRequest::SetAnchor(u32_at(&payload, 0))).ok();
                    }
                    2 if payload.len() >= 4 => {
                        tx.send(WireRequest::SetExclusiveZone(u32_at(&payload, 0) as i32)).ok();
                    }
                    3 if payload.len() >= 16 => {
                        tx.send(WireRequest::SetMargin {
                            top: u32_at(&payload, 0) as i32,
                            right: u32_at(&payload, 4) as i32,
                            bottom: u32_at(&payload, 8) as i32,
                            left: u32_at(&payload, 12) as i32,
                        }).ok();
                    }
                    6 if payload.len() >= 4 => {
                        tx.send(WireRequest::AckConfigure(u32_at(&payload, 0))).ok();
                    }
                    8 if payload.len() >= 4 => {
                        tx.send(WireRequest::SetLayer(u32_at(&payload, 0))).ok();
                    }
                    _ => {}
                }
            }
        }
    });
    (rx, handle)
}

fn recv_n(rx: &mpsc::Receiver<WireRequest>, n: usize) -> Vec<WireRequest> {
    (0..n).map(|_| rx.recv_timeout(Duration::from_secs(2)).expect("wire request")).collect()
}

#[test]
fn top_bar_sends_top_layer_full_width_zero_size_anchors_exclusive_zone_and_receives_output_configure() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (rx, server_thread) = spawn_bar_compositor(server, 4);

    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let at = Placement { size: (800.0, 44.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Center, inset: 8.0 };
    let cfg = WaylandLayerConfig {
        layer: WaylandLayer::Top,
        exclusive_zone: ExclusiveZone::Reserve(44),
        span_edge: true,
        span_insets: None,
    };
    let mut layer = super::LayerSurface::new_with_layer_config(
        display,
        "status-bar",
        at,
        true,
        &OverlayOptions::default(),
        cfg,
        None,
        false,
    )
    .expect("bar layer surface");
    assert!(layer.supports_set_layer(), "v4 layer shell supports live set_layer");

    let initial = recv_n(&rx, 5);
    let layer_id = match initial[0] {
        WireRequest::GetLayerSurface { layer_id, layer } => {
            assert_eq!(layer, 2, "WaylandLayer::Top must send zwlr_layer_shell_v1::Layer::Top (2)");
            layer_id
        }
        ref other => panic!("expected GetLayerSurface, got {other:?}"),
    };
    assert_eq!(initial[1], WireRequest::SetExclusiveZone(44));
    assert_eq!(initial[2], WireRequest::SetSize { width: 0, height: 44 });
    // Top (1) | Left (4) | Right (8) = 13
    assert_eq!(initial[3], WireRequest::SetAnchor(1 | 4 | 8));
    assert_eq!(initial[4], WireRequest::SetMargin { top: 0, right: 8, bottom: 0, left: 8 });

    // Compositor configures the bar at the output's width minus side insets.
    let mut cfg_payload = Vec::new();
    push_u32(&mut cfg_payload, 42);
    push_u32(&mut cfg_payload, 1904);
    push_u32(&mut cfg_payload, 44);
    send_msg(&mut server_tx, layer_id, 0, &cfg_payload)?;
    host_read_once(&host);
    let changes = layer.dispatch();
    assert_eq!(changes.size, Some((1904, 44)));
    assert!(layer.is_configured());
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), WireRequest::AckConfigure(42));

    // Live update on v4 sends set_layer(Overlay = 3) and set_exclusive_zone(-1) in place.
    layer.set_layer_config(WaylandLayerConfig {
        layer: WaylandLayer::Overlay,
        exclusive_zone: ExclusiveZone::Ignore,
        span_edge: true,
        span_insets: None,
    });
    layer.place(at);
    layer.commit();
    let updated = recv_n(&rx, 5);
    assert_eq!(updated[0], WireRequest::SetLayer(3));
    assert_eq!(updated[1], WireRequest::SetExclusiveZone(-1));
    assert_eq!(updated[2], WireRequest::SetSize { width: 0, height: 44 });
    assert_eq!(updated[3], WireRequest::SetAnchor(1 | 4 | 8));
    assert_eq!(updated[4], WireRequest::SetMargin { top: 0, right: 8, bottom: 0, left: 8 });

    // Live asymmetric signed span_insets update sends set_margin in place without recreating.
    layer.set_layer_config(WaylandLayerConfig {
        layer: WaylandLayer::Overlay,
        exclusive_zone: ExclusiveZone::Ignore,
        span_edge: true,
        span_insets: Some((-42.0, 0.0)),
    });
    layer.place(at);
    layer.commit();
    let asym = recv_n(&rx, 4);
    assert_eq!(asym[0], WireRequest::SetExclusiveZone(-1));
    assert_eq!(asym[1], WireRequest::SetSize { width: 0, height: 44 });
    assert_eq!(asym[2], WireRequest::SetAnchor(1 | 4 | 8));
    assert_eq!(asym[3], WireRequest::SetMargin { top: 0, right: 0, bottom: 0, left: -42 });

    // Clearing span_insets restores symmetric inset (8, 8) in place.
    layer.set_layer_config(WaylandLayerConfig {
        layer: WaylandLayer::Overlay,
        exclusive_zone: ExclusiveZone::Ignore,
        span_edge: true,
        span_insets: None,
    });
    layer.place(at);
    layer.commit();
    let cleared = recv_n(&rx, 4);
    assert_eq!(cleared[3], WireRequest::SetMargin { top: 0, right: 8, bottom: 0, left: 8 });

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn left_dock_sends_zero_height_and_v1_layer_shell_reports_no_live_set_layer() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (rx, server_thread) = spawn_bar_compositor(server, 1);

    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let at = Placement { size: (56.0, 400.0), edge: ScreenEdge::Left, margin: 0.0, align: Align::Center, inset: 0.0 };
    let cfg = WaylandLayerConfig {
        layer: WaylandLayer::Bottom,
        exclusive_zone: ExclusiveZone::Reserve(56),
        span_edge: true,
        span_insets: None,
    };
    let mut layer = super::LayerSurface::new_with_layer_config(
        display,
        "left-dock",
        at,
        true,
        &OverlayOptions::default(),
        cfg,
        None,
        false,
    )
    .expect("dock layer surface");
    assert!(!layer.supports_set_layer(), "v1 layer shell must report supports_set_layer() == false");

    let initial = recv_n(&rx, 5);
    let layer_id = match initial[0] {
        WireRequest::GetLayerSurface { layer_id, layer } => {
            assert_eq!(layer, 1, "WaylandLayer::Bottom must send Layer::Bottom (1)");
            layer_id
        }
        ref other => panic!("expected GetLayerSurface, got {other:?}"),
    };
    assert_eq!(initial[1], WireRequest::SetExclusiveZone(56));
    assert_eq!(initial[2], WireRequest::SetSize { width: 56, height: 0 });
    // Top (1) | Bottom (2) | Left (4) = 7
    assert_eq!(initial[3], WireRequest::SetAnchor(1 | 2 | 4));
    assert_eq!(initial[4], WireRequest::SetMargin { top: 0, right: 0, bottom: 0, left: 0 });

    let mut cfg_payload = Vec::new();
    push_u32(&mut cfg_payload, 9);
    push_u32(&mut cfg_payload, 56);
    push_u32(&mut cfg_payload, 1080);
    send_msg(&mut server_tx, layer_id, 0, &cfg_payload)?;
    host_read_once(&host);
    let changes = layer.dispatch();
    assert_eq!(changes.size, Some((56, 1080)));
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), WireRequest::AckConfigure(9));

    // Even if set_layer_config is called on v1, it must never emit v2 opcode 8 (set_layer).
    layer.set_layer_config(WaylandLayerConfig {
        layer: WaylandLayer::Top,
        exclusive_zone: ExclusiveZone::None,
        span_edge: true,
        span_insets: None,
    });
    layer.place(at);
    layer.commit();
    let updated = recv_n(&rx, 4);
    assert_eq!(updated[0], WireRequest::SetExclusiveZone(0));
    assert_eq!(updated[1], WireRequest::SetSize { width: 56, height: 0 });
    assert_eq!(updated[2], WireRequest::SetAnchor(1 | 2 | 4));
    assert_eq!(updated[3], WireRequest::SetMargin { top: 0, right: 0, bottom: 0, left: 0 });

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum StagedReq {
    GetLayerSurface { layer_id: u32, layer: u32 },
    SetSize { width: u32, height: u32 },
    SetAnchor(u32),
    SetExclusiveZone(i32),
    SetMargin { top: i32, right: i32, bottom: i32, left: i32 },
    SetKeyboardInteractivity(u32),
    AckConfigure(u32),
    SetLayer(u32),
    SetBufferScale(i32),
    SetDestination { width: i32, height: i32 },
    SurfaceCommit,
}

fn spawn_staging_compositor(
    mut server: UnixStream,
) -> (mpsc::Receiver<StagedReq>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut registry_id = 0u32;
        let mut shell_id = 0u32;
        let mut viewporter_id = 0u32;
        let mut viewport_id = 0u32;
        let mut surface_id = 0u32;
        let mut layer_id = 0u32;
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let size = (word1 >> 16) as usize;
            let opcode = (word1 & 0xffff) as u16;
            if size < 8 { break; }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() { break; }
            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                registry_id = u32_at(&payload, 0);
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 6u32),
                    (2, "zwlr_layer_shell_v1", 4),
                    (3, "wp_fractional_scale_manager_v1", 1),
                    (4, "wp_viewporter", 1),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, registry_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
            } else if sender_id == registry_id && registry_id != 0 && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let str_len = u32_at(&payload, 4) as usize;
                let str_padded = (str_len + 3) & !3;
                let new_id_off = 8 + str_padded + 4;
                if payload.len() >= new_id_off + 4 {
                    let new_id = u32_at(&payload, new_id_off);
                    if name == 2 {
                        shell_id = new_id;
                    } else if name == 4 {
                        viewporter_id = new_id;
                    }
                }
            } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 16 {
                layer_id = u32_at(&payload, 0);
                surface_id = u32_at(&payload, 4);
                let layer = u32_at(&payload, 12);
                tx.send(StagedReq::GetLayerSurface { layer_id, layer }).ok();
            } else if sender_id == viewporter_id && viewporter_id != 0 && opcode == 1 && payload.len() >= 8 {
                viewport_id = u32_at(&payload, 0);
            } else if sender_id == viewport_id && viewport_id != 0 && opcode == 2 && payload.len() >= 8 {
                tx.send(StagedReq::SetDestination {
                    width: u32_at(&payload, 0) as i32,
                    height: u32_at(&payload, 4) as i32,
                }).ok();
            } else if sender_id == surface_id && surface_id != 0 && opcode == 8 && payload.len() >= 4 {
                tx.send(StagedReq::SetBufferScale(u32_at(&payload, 0) as i32)).ok();
            } else if sender_id == surface_id && surface_id != 0 && opcode == 6 {
                tx.send(StagedReq::SurfaceCommit).ok();
            } else if sender_id == layer_id && layer_id != 0 {
                match opcode {
                    0 if payload.len() >= 8 => {
                        tx.send(StagedReq::SetSize {
                            width: u32_at(&payload, 0),
                            height: u32_at(&payload, 4),
                        }).ok();
                    }
                    1 if payload.len() >= 4 => {
                        tx.send(StagedReq::SetAnchor(u32_at(&payload, 0))).ok();
                    }
                    2 if payload.len() >= 4 => {
                        tx.send(StagedReq::SetExclusiveZone(u32_at(&payload, 0) as i32)).ok();
                    }
                    3 if payload.len() >= 16 => {
                        tx.send(StagedReq::SetMargin {
                            top: u32_at(&payload, 0) as i32,
                            right: u32_at(&payload, 4) as i32,
                            bottom: u32_at(&payload, 8) as i32,
                            left: u32_at(&payload, 12) as i32,
                        }).ok();
                    }
                    4 if payload.len() >= 4 => {
                        tx.send(StagedReq::SetKeyboardInteractivity(u32_at(&payload, 0))).ok();
                    }
                    6 if payload.len() >= 4 => {
                        tx.send(StagedReq::AckConfigure(u32_at(&payload, 0))).ok();
                    }
                    8 if payload.len() >= 4 => {
                        tx.send(StagedReq::SetLayer(u32_at(&payload, 0))).ok();
                    }
                    _ => {}
                }
            }
        }
    });
    (rx, handle)
}

fn recv_staged(rx: &mpsc::Receiver<StagedReq>, n: usize) -> Vec<StagedReq> {
    (0..n).map(|_| rx.recv_timeout(Duration::from_secs(2)).expect("staged wire request")).collect()
}

fn send_configure(server_tx: &mut UnixStream, layer_id: u32, serial: u32, width: u32, height: u32) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, width);
    push_u32(&mut payload, height);
    send_msg(server_tx, layer_id, 0, &payload)
}

#[test]
fn staged_geometry_and_viewport_wait_for_flush_and_survive_intervening_commits() -> std::io::Result<()> {
    use crate::platform::layer_shell_machine::scale::SurfaceScale;
    use crate::{KeyPolicy, OverlayPlacement};

    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (rx, server_thread) = spawn_staging_compositor(server);

    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let at = Placement { size: (600.0, 1080.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Start, inset: 0.0 };
    let options = OverlayOptions {
        keys: KeyPolicy::Exclusive,
        placement: Some(OverlayPlacement::Rect { x: 661.0, y: 0.0, width: 600.0, height: 1080.0 }),
        ..Default::default()
    };
    let cfg = WaylandLayerConfig {
        layer: WaylandLayer::Top,
        exclusive_zone: ExclusiveZone::Auto,
        span_edge: false,
        span_insets: None,
    };
    let mut layer = super::LayerSurface::new_with_layer_config(
        display,
        "staged-overlay",
        at,
        true,
        &options,
        cfg,
        None,
        false,
    )
    .expect("staged layer surface");
    assert!(!layer.has_staged());
    assert!(layer.uses_fractional_scale());

    let initial = recv_staged(&rx, 7);
    let layer_id = match initial[0] {
        StagedReq::GetLayerSurface { layer_id, layer: 2 } => layer_id,
        ref other => panic!("expected GetLayerSurface(Top), got {other:?}"),
    };
    assert_eq!(initial[6], StagedReq::SurfaceCommit);

    send_configure(&mut server_tx, layer_id, 1, 600, 1080)?;
    host_read_once(&host);
    let _ = layer.dispatch();
    assert_eq!(recv_staged(&rx, 1), vec![StagedReq::AckConfigure(1)]);

    // Post-configure layer, placement, and scale updates stay staged without touching the wire.
    layer.set_layer_config(WaylandLayerConfig {
        layer: WaylandLayer::Overlay,
        exclusive_zone: ExclusiveZone::Ignore,
        span_edge: false,
        span_insets: None,
    });
    layer.set_placement(None);
    layer.place(Placement { size: (1920.0, 1080.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Start, inset: 0.0 });
    layer.stage_scale_and_size((1920.0, 1080.0), SurfaceScale::Fractional(180));
    assert!(layer.has_staged());
    assert_eq!(layer.current_scale(), SurfaceScale::Fractional(180));
    assert_eq!(layer.state.surface_origin, Some((661.0, 0.0)));
    layer.flush_checked();
    assert!(rx.recv_timeout(Duration::from_millis(40)).is_err(), "staged updates must not emit before flush");

    // Key interactivity and raw non-staged commits must not leak staged geometry or destination.
    let _ = layer.request_keys();
    assert_eq!(recv_staged(&rx, 2), vec![StagedReq::SetKeyboardInteractivity(1), StagedReq::SurfaceCommit]);
    assert!(layer.has_staged());
    let _ = layer.release_keys();
    assert_eq!(recv_staged(&rx, 2), vec![StagedReq::SetKeyboardInteractivity(0), StagedReq::SurfaceCommit]);
    assert!(layer.has_staged());
    layer.commit_without_staged();
    assert_eq!(recv_staged(&rx, 1), vec![StagedReq::SurfaceCommit]);
    assert!(layer.has_staged());

    // Flushing ahead of the buffer commit delivers every staged update in one commit.
    assert!(layer.flush_staged());
    assert!(!layer.has_staged());
    assert!(!layer.flush_staged());
    assert_eq!(layer.state.surface_origin, Some((0.0, 0.0)));
    layer.surface.commit();
    layer.flush_checked();
    assert_eq!(
        recv_staged(&rx, 8),
        vec![
            StagedReq::SetLayer(3),
            StagedReq::SetExclusiveZone(-1),
            StagedReq::SetSize { width: 1920, height: 1080 },
            StagedReq::SetAnchor(1 | 4),
            StagedReq::SetMargin { top: 0, right: 0, bottom: 0, left: 0 },
            StagedReq::SetBufferScale(1),
            StagedReq::SetDestination { width: 1920, height: 1080 },
            StagedReq::SurfaceCommit,
        ],
    );

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn request_size_configure_sends_only_size_until_flush_staged() -> std::io::Result<()> {
    use crate::OverlayPlacement;

    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (rx, server_thread) = spawn_staging_compositor(server);

    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let at = Placement { size: (300.0, 80.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Start, inset: 0.0 };
    let options = OverlayOptions {
        placement: Some(OverlayPlacement::Rect { x: 100.0, y: 20.0, width: 300.0, height: 80.0 }),
        ..Default::default()
    };
    let mut layer = super::LayerSurface::new_with_layer_config(
        display,
        "fit-overlay",
        at,
        true,
        &options,
        WaylandLayerConfig::default(),
        None,
        false,
    )
    .expect("fit layer surface");

    let initial = recv_staged(&rx, 7);
    let layer_id = match initial[0] {
        StagedReq::GetLayerSurface { layer_id, .. } => layer_id,
        ref other => panic!("expected GetLayerSurface, got {other:?}"),
    };
    send_configure(&mut server_tx, layer_id, 1, 300, 80)?;
    host_read_once(&host);
    let _ = layer.dispatch();
    assert_eq!(recv_staged(&rx, 1), vec![StagedReq::AckConfigure(1)]);

    // Non-stretched resize sends only SetSize + SurfaceCommit; changed margin stays staged.
    layer.set_placement(None);
    layer.request_size_configure(Placement {
        size: (420.0, 120.0),
        edge: ScreenEdge::Top,
        margin: 40.0,
        align: Align::Start,
        inset: 24.0,
    });
    layer.commit_without_staged();
    assert_eq!(
        recv_staged(&rx, 2),
        vec![StagedReq::SetSize { width: 420, height: 120 }, StagedReq::SurfaceCommit],
    );
    assert!(layer.has_staged());

    assert!(layer.flush_staged());
    assert!(!layer.has_staged());
    layer.surface.commit();
    layer.flush_checked();
    assert_eq!(
        recv_staged(&rx, 5),
        vec![
            StagedReq::SetExclusiveZone(0),
            StagedReq::SetSize { width: 420, height: 120 },
            StagedReq::SetAnchor(1 | 4),
            StagedReq::SetMargin { top: 40, right: 0, bottom: 0, left: 24 },
            StagedReq::SurfaceCommit,
        ],
    );

    // Stretched resize with a changed anchor emits SetAnchor before SetSize, keeping margins staged.
    layer.set_layer_config(WaylandLayerConfig { span_edge: true, ..Default::default() });
    layer.request_size_configure(Placement {
        size: (56.0, 400.0),
        edge: ScreenEdge::Left,
        margin: 12.0,
        align: Align::Center,
        inset: 8.0,
    });
    layer.commit_without_staged();
    assert_eq!(
        recv_staged(&rx, 3),
        vec![
            StagedReq::SetAnchor(1 | 2 | 4),
            StagedReq::SetSize { width: 56, height: 0 },
            StagedReq::SurfaceCommit,
        ],
    );
    assert!(layer.has_staged());

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn repeated_stretched_request_size_configure_tracks_last_sent_anchor_without_flush() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (rx, server_thread) = spawn_staging_compositor(server);

    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let top_at = Placement { size: (800.0, 44.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Center, inset: 8.0 };
    let cfg = WaylandLayerConfig {
        layer: WaylandLayer::Top,
        exclusive_zone: ExclusiveZone::Reserve(44),
        span_edge: true,
        span_insets: None,
    };
    let mut layer = super::LayerSurface::new_with_layer_config(
        display,
        "stretched-fit",
        top_at,
        true,
        &OverlayOptions::default(),
        cfg,
        None,
        false,
    )
    .expect("stretched layer surface");

    let initial = recv_staged(&rx, 7);
    let layer_id = match initial[0] {
        StagedReq::GetLayerSurface { layer_id, .. } => layer_id,
        ref other => panic!("expected GetLayerSurface, got {other:?}"),
    };
    // Initial flush sent Top | Left | Right (13).
    assert_eq!(initial[4], StagedReq::SetAnchor(1 | 4 | 8));
    send_configure(&mut server_tx, layer_id, 1, 1904, 44)?;
    host_read_once(&host);
    let _ = layer.dispatch();
    assert_eq!(recv_staged(&rx, 1), vec![StagedReq::AckConfigure(1)]);

    // Same top anchor: omit SetAnchor and send only SetSize + SurfaceCommit.
    layer.request_size_configure(Placement { size: (800.0, 52.0), ..top_at });
    layer.commit_without_staged();
    assert_eq!(
        recv_staged(&rx, 2),
        vec![StagedReq::SetSize { width: 0, height: 52 }, StagedReq::SurfaceCommit],
    );

    // top -> left: must emit SetAnchor(Top|Bottom|Left) before SetSize(56, 0).
    let left_at = Placement { size: (56.0, 400.0), edge: ScreenEdge::Left, margin: 4.0, align: Align::Center, inset: 6.0 };
    layer.request_size_configure(left_at);
    layer.commit_without_staged();
    assert_eq!(
        recv_staged(&rx, 3),
        vec![
            StagedReq::SetAnchor(1 | 2 | 4),
            StagedReq::SetSize { width: 56, height: 0 },
            StagedReq::SurfaceCommit,
        ],
    );

    // Repeated left with matching anchor: omit SetAnchor.
    layer.request_size_configure(Placement { size: (64.0, 400.0), ..left_at });
    layer.commit_without_staged();
    assert_eq!(
        recv_staged(&rx, 2),
        vec![StagedReq::SetSize { width: 64, height: 0 }, StagedReq::SurfaceCommit],
    );

    // left -> top without an intervening flush_staged: must emit SetAnchor(Top|Left|Right)
    // before SetSize(0, 48) even though catcher.overlay_layout.anchor still holds Top.
    layer.request_size_configure(Placement { size: (800.0, 48.0), ..top_at });
    layer.commit_without_staged();
    assert_eq!(
        recv_staged(&rx, 3),
        vec![
            StagedReq::SetAnchor(1 | 4 | 8),
            StagedReq::SetSize { width: 0, height: 48 },
            StagedReq::SurfaceCommit,
        ],
    );
    assert!(layer.has_staged());

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn flush_staged_geometry_only_keeps_scale_and_destination_until_flush_staged() -> std::io::Result<()> {
    use crate::platform::layer_shell_machine::scale::SurfaceScale;
    use crate::OverlayPlacement;

    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (rx, server_thread) = spawn_staging_compositor(server);

    let Ok(host) = Connection::from_socket(client) else { return Ok(()); };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let at = Placement { size: (601.0, 100.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Start, inset: 0.0 };
    let options = OverlayOptions {
        placement: Some(OverlayPlacement::Rect { x: 10.0, y: 20.0, width: 601.0, height: 100.0 }),
        ..Default::default()
    };
    let cfg = WaylandLayerConfig {
        layer: WaylandLayer::Top,
        exclusive_zone: ExclusiveZone::Auto,
        span_edge: false,
        span_insets: None,
    };
    let mut layer = super::LayerSurface::new_with_layer_config(
        display,
        "geom-only",
        at,
        true,
        &options,
        cfg,
        None,
        false,
    )
    .expect("layer surface");

    let initial = recv_staged(&rx, 7);
    let layer_id = match initial[0] {
        StagedReq::GetLayerSurface { layer_id, .. } => layer_id,
        ref other => panic!("expected GetLayerSurface, got {other:?}"),
    };
    send_configure(&mut server_tx, layer_id, 1, 601, 100)?;
    host_read_once(&host);
    let _ = layer.dispatch();
    assert_eq!(recv_staged(&rx, 1), vec![StagedReq::AckConfigure(1)]);

    // Stage layer, placement, and scale/viewport together.
    layer.set_layer_config(WaylandLayerConfig {
        layer: WaylandLayer::Overlay,
        exclusive_zone: ExclusiveZone::Ignore,
        span_edge: false,
        span_insets: None,
    });
    layer.set_placement(None);
    layer.place(Placement { size: (640.0, 120.0), edge: ScreenEdge::Top, margin: 8.0, align: Align::Start, inset: 12.0 });
    layer.stage_scale_and_size((640.0, 120.0), SurfaceScale::Fractional(180));
    assert!(layer.has_staged_geometry());
    assert!(layer.has_staged());

    // Bufferless geometry-only commit emits layer + placement only; scale/viewport stays staged.
    layer.commit_staged_geometry_only();
    assert!(!layer.has_staged_geometry());
    assert!(layer.has_staged());
    assert!(!layer.flush_staged_geometry_only());
    assert_eq!(
        recv_staged(&rx, 6),
        vec![
            StagedReq::SetLayer(3),
            StagedReq::SetExclusiveZone(-1),
            StagedReq::SetSize { width: 640, height: 120 },
            StagedReq::SetAnchor(1 | 4),
            StagedReq::SetMargin { top: 8, right: 0, bottom: 0, left: 12 },
            StagedReq::SurfaceCommit,
        ],
    );

    // Full flush_staged (as run before buffer present) emits the remaining buffer scale + destination.
    assert!(layer.flush_staged());
    assert!(!layer.has_staged());
    layer.surface.commit();
    layer.flush_checked();
    assert_eq!(
        recv_staged(&rx, 3),
        vec![
            StagedReq::SetBufferScale(1),
            StagedReq::SetDestination { width: 640, height: 120 },
            StagedReq::SurfaceCommit,
        ],
    );

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

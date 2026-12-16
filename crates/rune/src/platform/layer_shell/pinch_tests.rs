//! Wire-level tests for `zwp_pointer_gestures_v1` / `zwp_pointer_gesture_pinch_v1` on a
//! Wayland layer-shell surface, verifying that `begin`/`update`/`end` convert cumulative scale into
//! incremental deltas, negate clockwise rotation to counterclockwise, reach `El::on_magnify` and
//! `El::on_rotate`, ignore foreign surfaces, and tear down cleanly on drop.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use rune_core::linux_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::{Input, LayerSurface};
use crate::el::Align;
use crate::input::host_events;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::{Cx, El, Env, GesturePhase, MagnifyEvent, OverlayOptions, RotateEvent, Runtime, el};

fn fixed(v: f64) -> u32 {
    (v * 256.0).round() as i32 as u32
}

/// Sends `wl_pointer.enter` (opcode 0) + `wl_pointer.frame` (opcode 5).
fn send_pointer_enter(
    tx: &mut UnixStream,
    pointer_id: u32,
    serial: u32,
    surface_id: u32,
    x: f64,
    y: f64,
) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, surface_id);
    push_u32(&mut payload, fixed(x));
    push_u32(&mut payload, fixed(y));
    send_msg(tx, pointer_id, 0, &payload)?;
    send_msg(tx, pointer_id, 5, &[])
}

/// Sends `zwp_pointer_gesture_pinch_v1.begin` (opcode 0).
fn send_pinch_begin(
    tx: &mut UnixStream,
    pinch_id: u32,
    serial: u32,
    time: u32,
    surface_id: u32,
    fingers: u32,
) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, time);
    push_u32(&mut payload, surface_id);
    push_u32(&mut payload, fingers);
    send_msg(tx, pinch_id, 0, &payload)
}

/// Sends `zwp_pointer_gesture_pinch_v1.update` (opcode 1).
fn send_pinch_update(
    tx: &mut UnixStream,
    pinch_id: u32,
    time: u32,
    dx: f64,
    dy: f64,
    scale: f64,
    rotation_cw_deg: f64,
) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, time);
    push_u32(&mut payload, fixed(dx));
    push_u32(&mut payload, fixed(dy));
    push_u32(&mut payload, fixed(scale));
    push_u32(&mut payload, fixed(rotation_cw_deg));
    send_msg(tx, pinch_id, 1, &payload)
}

/// Sends `zwp_pointer_gesture_pinch_v1.end` (opcode 2).
fn send_pinch_end(
    tx: &mut UnixStream,
    pinch_id: u32,
    serial: u32,
    time: u32,
    cancelled: i32,
) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, time);
    push_u32(&mut payload, cancelled as u32);
    send_msg(tx, pinch_id, 2, &payload)
}

#[test]
fn zwp_pointer_gesture_pinch_begin_update_end_reaches_on_magnify() -> std::io::Result<()> {
    let (client, mut server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;

    let got_pinch_request = Arc::new(AtomicU32::new(0));
    let pinch_destroyed = Arc::new(AtomicBool::new(false));
    let gestures_released = Arc::new(AtomicBool::new(false));
    let got_pinch_srv = Arc::clone(&got_pinch_request);
    let pinch_destroyed_srv = Arc::clone(&pinch_destroyed);
    let gestures_released_srv = Arc::clone(&gestures_released);

    let server_thread = std::thread::spawn(move || {
        let mut registry_id = 0u32;
        let mut shell_id = 0u32;
        let mut gestures_id = 0u32;
        let mut pinch_id = 0u32;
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
                registry_id = u32_at(&payload, 0);
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 6u32),
                    (2, "zwlr_layer_shell_v1", 4),
                    (3, "wl_seat", 8),
                    (4, "zwp_pointer_gestures_v1", 3),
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
                    } else if name == 3 {
                        // Pointer capability (1)
                        send_msg(&mut server, new_id, 0, &1u32.to_ne_bytes()).ok();
                    } else if name == 4 {
                        gestures_id = new_id;
                    }
                }
            } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 4 {
                let layer_id = u32_at(&payload, 0);
                let mut cfg = Vec::new();
                push_u32(&mut cfg, 1);
                push_u32(&mut cfg, 300);
                push_u32(&mut cfg, 200);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
            } else if sender_id == gestures_id && gestures_id != 0 {
                if opcode == 1 && payload.len() >= 8 {
                    // zwp_pointer_gestures_v1.get_pinch_gesture(id, pointer)
                    pinch_id = u32_at(&payload, 0);
                    got_pinch_srv.store(pinch_id, Ordering::Release);
                } else if opcode == 2 {
                    // zwp_pointer_gestures_v1.release()
                    gestures_released_srv.store(true, Ordering::Release);
                }
            } else if sender_id == pinch_id && pinch_id != 0 && opcode == 0 {
                // zwp_pointer_gesture_pinch_v1.destroy()
                pinch_destroyed_srv.store(true, Ordering::Release);
            }
        }
    });

    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = Placement {
        size: (300.0, 200.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();
    let mut layer = LayerSurface::new(display, "test-pinch", placement, true, &options, None, false)
        .expect("layer surface");
    while !layer.is_configured() && layer.is_live() {
        host_read_once(&host);
        let _ = layer.dispatch();
    }
    assert!(layer.is_configured());

    let pointer_id = layer.state.pointer.as_ref().expect("bound wl_pointer").id().protocol_id();
    let pinch_id = layer
        .state
        .pinch_gesture
        .as_ref()
        .expect("bound zwp_pointer_gesture_pinch_v1")
        .id()
        .protocol_id();
    let surface_id = layer.surface.id().protocol_id();

    // Flush and verify the mock compositor saw get_pinch_gesture for this pointer.
    layer.queue.flush().ok();
    let foreign_surface = layer.globals.compositor().create_surface(&layer.queue.handle(), ());
    let foreign_surface_id = foreign_surface.id().protocol_id();
    layer.queue.flush().ok();

    // 1. A pinch targeting a foreign surface must be ignored.
    send_pointer_enter(&mut server_tx, pointer_id, 1, surface_id, 120.0, 80.0)?;
    send_pinch_begin(&mut server_tx, pinch_id, 2, 100, foreign_surface_id, 2)?;
    send_pinch_update(&mut server_tx, pinch_id, 110, 0.0, 0.0, 1.5, 10.0)?;
    send_pinch_end(&mut server_tx, pinch_id, 3, 120, 0)?;

    // 2. A pinch targeting our surface converts cumulative scale (1.0 -> 1.5 -> 2.0) into
    //    incremental deltas (+0.5, +1/3) and negates CW rotation (+15 deg -> -15 deg CCW).
    send_pinch_begin(&mut server_tx, pinch_id, 4, 200, surface_id, 2)?;
    send_pinch_update(&mut server_tx, pinch_id, 210, 0.0, 0.0, 1.5, 0.0)?;
    send_pinch_update(&mut server_tx, pinch_id, 220, 0.0, 0.0, 2.0, 15.0)?;
    send_pinch_end(&mut server_tx, pinch_id, 5, 230, 0)?;
    host_read_once(&host);

    let batch = layer.dispatch().input;

    #[derive(Default)]
    struct S {
        zoom: f32,
        angle: f32,
        magnifies: Vec<MagnifyEvent>,
        rotates: Vec<RotateEvent>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(300.0, 200.0)
            .on_magnify(|s: &mut S, ev: MagnifyEvent, _| {
                s.zoom *= 1.0 + ev.delta;
                s.magnifies.push(ev);
                true
            })
            .on_rotate(|s: &mut S, ev: RotateEvent, _| {
                s.angle += ev.degrees;
                s.rotates.push(ev);
                true
            })
    }

    let mut rt = Runtime::new(
        S { zoom: 1.0, angle: 0.0, magnifies: Vec::new(), rotates: Vec::new() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for ev in batch {
        match ev {
            Input::Move(x, y) => rt.pointer_move(x, y),
            Input::Pinch { delta, phase, cancelled } => {
                assert!(host_events::magnify(rt.core_mut(), delta, phase, cancelled));
            }
            Input::Rotate { degrees, phase, cancelled } => {
                assert!(host_events::rotate(rt.core_mut(), degrees, phase, cancelled));
            }
            _ => {}
        }
    }
    rt.frame(0.016);

    assert_eq!(rt.state.magnifies.len(), 4, "begin + 2 updates + end: {:?}", rt.state.magnifies);
    assert!(
        rt.state.magnifies.iter().all(|m| !m.wheel && (m.x, m.y) == (120.0, 80.0)),
        "all magnify events must carry wheel == false at pointer (120, 80): {:?}",
        rt.state.magnifies
    );
    assert_eq!(
        rt.state.magnifies.iter().map(|m| m.phase).collect::<Vec<_>>(),
        vec![GesturePhase::Began, GesturePhase::Moved, GesturePhase::Moved, GesturePhase::Ended]
    );
    assert!(rt.state.magnifies.iter().all(|m| !m.cancelled));
    assert!((rt.state.magnifies[0].delta - 0.0).abs() < 1e-5);
    assert!((rt.state.magnifies[1].delta - 0.5).abs() < 1e-5);
    assert!((rt.state.magnifies[2].delta - (2.0 / 1.5 - 1.0)).abs() < 1e-5);
    assert!((rt.state.magnifies[3].delta - 0.0).abs() < 1e-5);
    assert!((rt.state.zoom - 2.0).abs() < 1e-4, "zoom must telescope to 2.0x, got {}", rt.state.zoom);

    assert_eq!(rt.state.rotates.len(), 2, "lazy rotation Began + Ended: {:?}", rt.state.rotates);
    assert_eq!(
        rt.state.rotates.iter().map(|r| r.phase).collect::<Vec<_>>(),
        vec![GesturePhase::Began, GesturePhase::Ended]
    );
    assert!((rt.state.angle - (-15.0)).abs() < 1e-4, "CW 15 deg must map to -15 deg CCW");

    foreign_surface.destroy();
    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();

    assert_eq!(got_pinch_request.load(Ordering::Acquire), pinch_id);
    assert!(pinch_destroyed.load(Ordering::Acquire), "Drop must send zwp_pointer_gesture_pinch_v1.destroy");
    assert!(gestures_released.load(Ordering::Acquire), "SharedGlobals drop must send zwp_pointer_gestures_v1.release");
    Ok(())
}

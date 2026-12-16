//! Wire-level tests for `wl_touch` events on a Wayland layer-shell surface, verifying that
//! `wl_touch.cancel` emits `Input::Cancel` (never `Input::Button(false)` or `Input::Leave`) and
//! that an idle cancel emits nothing.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;

use rune_core::linux_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::{Input, LayerSurface};
use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::OverlayOptions;

fn describe(input: &[Input]) -> Vec<String> {
    input
        .iter()
        .map(|ev| match ev {
            Input::Move(x, y) => format!("move({x},{y})"),
            Input::Button(down) => format!("button({down})"),
            Input::Leave => "leave".into(),
            Input::Cancel => "cancel".into(),
            _ => "other".into(),
        })
        .collect()
}

/// Sends `wl_touch.down` (opcode 0) on `touch_id` for `surface_id` at logical `(x, y)`.
#[allow(clippy::too_many_arguments)]
fn send_touch_down(
    tx: &mut UnixStream,
    touch_id: u32,
    serial: u32,
    time: u32,
    surface_id: u32,
    id: i32,
    x: i32,
    y: i32,
) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, time);
    push_u32(&mut payload, surface_id);
    push_u32(&mut payload, id as u32);
    push_u32(&mut payload, (x << 8) as u32);
    push_u32(&mut payload, (y << 8) as u32);
    send_msg(tx, touch_id, 0, &payload)
}

/// Sends `wl_touch.up` (opcode 1) on `touch_id`.
fn send_touch_up(tx: &mut UnixStream, touch_id: u32, serial: u32, time: u32, id: i32) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, time);
    push_u32(&mut payload, id as u32);
    send_msg(tx, touch_id, 1, &payload)
}

/// Sends `wl_touch.motion` (opcode 2) on `touch_id` at logical `(x, y)`.
fn send_touch_motion(tx: &mut UnixStream, touch_id: u32, time: u32, id: i32, x: i32, y: i32) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, time);
    push_u32(&mut payload, id as u32);
    push_u32(&mut payload, (x << 8) as u32);
    push_u32(&mut payload, (y << 8) as u32);
    send_msg(tx, touch_id, 2, &payload)
}

/// Sends `wl_touch.cancel` (opcode 4) on `touch_id`.
fn send_touch_cancel(tx: &mut UnixStream, touch_id: u32) -> std::io::Result<()> {
    send_msg(tx, touch_id, 4, &[])
}

#[test]
fn wl_touch_cancel_emits_input_cancel_never_release_and_idle_cancel_is_ignored() -> std::io::Result<()> {
    let (client, mut server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;

    let server_thread = std::thread::spawn(move || {
        let mut registry_id = 0u32;
        let mut shell_id = 0u32;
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
                        // Pointer (1) | Touch (4)
                        send_msg(&mut server, new_id, 0, &5u32.to_ne_bytes()).ok();
                    }
                }
            } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 4 {
                let layer_id = u32_at(&payload, 0);
                let mut cfg = Vec::new();
                push_u32(&mut cfg, 1);
                push_u32(&mut cfg, 200);
                push_u32(&mut cfg, 100);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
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
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();
    let mut layer = LayerSurface::new(display, "test-touch-cancel", placement, true, &options, None, false)
        .expect("layer surface");
    while !layer.is_configured() && layer.is_live() {
        host_read_once(&host);
        let _ = layer.dispatch();
    }
    assert!(layer.is_configured());

    let touch_id = layer.state.touch.as_ref().expect("bound wl_touch").id().protocol_id();
    let surface_id = layer.surface.id().protocol_id();

    // 1. Cancel with no active finger emits nothing (does not disrupt pointer drags).
    send_touch_cancel(&mut server_tx, touch_id)?;
    host_read_once(&host);
    assert!(describe(&layer.dispatch().input).is_empty(), "idle wl_touch.cancel must emit nothing");

    // 2. Touch down -> drag motion -> wl_touch.cancel emits Move, Button(true), Move, Cancel
    //    (and never Button(false) or Leave).
    send_touch_down(&mut server_tx, touch_id, 10, 100, surface_id, 0, 10, 12)?;
    send_touch_motion(&mut server_tx, touch_id, 110, 0, 34, 18)?;
    send_touch_cancel(&mut server_tx, touch_id)?;
    host_read_once(&host);
    let got = describe(&layer.dispatch().input);
    assert_eq!(
        got,
        vec!["move(10,12)", "button(true)", "move(34,18)", "cancel"],
        "wl_touch.cancel must produce Input::Cancel instead of Leave + Button(false)"
    );

    // 3. A subsequent normal tap after cancel produces Move, Button(true), Button(false), Leave.
    send_touch_down(&mut server_tx, touch_id, 11, 200, surface_id, 1, 20, 25)?;
    send_touch_up(&mut server_tx, touch_id, 12, 220, 1)?;
    host_read_once(&host);
    assert_eq!(
        describe(&layer.dispatch().input),
        vec!["move(20,25)", "button(true)", "button(false)", "leave"],
        "a normal tap after cancel must deliver press, release, and leave"
    );

    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

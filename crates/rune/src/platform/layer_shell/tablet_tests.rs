//! Wire-level test for `zwp_tablet_manager_v2` / `zwp_tablet_seat_v2` / `zwp_tablet_tool_v2` on a
//! Wayland layer-shell surface with no `wl_pointer` capability (matching compositors such as niri
//! that deliver stylus input exclusively through `tablet-v2`).

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use rune_wayland::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{self, Shape},
    wp_cursor_shape_manager_v1,
};
use rune_wayland::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2, zwp_tablet_pad_group_v2, zwp_tablet_pad_ring_v2,
    zwp_tablet_pad_strip_v2, zwp_tablet_pad_v2, zwp_tablet_seat_v2, zwp_tablet_tool_v2,
    zwp_tablet_v2,
};
use rune_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::{Input, LayerSurface};
use crate::el::{Align, Cursor};
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::wayland::wire_test_support::{
    host_read_once, push_str, push_u32, send_msg, u32_at,
};
use crate::{OverlayOptions, PointerButton};

const BTN_STYLUS: u32 = 0x14b;
const BTN_STYLUS2: u32 = 0x14c;

// Server-allocated Wayland object IDs live in 0xff00_0000..=0xffff_ffff.
const TABLET_ID: u32 = 0xff00_0001;
const TOOL_ID: u32 = 0xff00_0002;
const PAD_ID: u32 = 0xff00_0003;
const PAD_GROUP_ID: u32 = 0xff00_0004;
const PAD_RING_ID: u32 = 0xff00_0005;
const PAD_STRIP_ID: u32 = 0xff00_0006;

fn fixed(v: f64) -> u32 {
    (v * 256.0).round() as i32 as u32
}

#[derive(Default)]
struct Observed {
    tablet_seat_id: AtomicU32,
    tool_shape_id: AtomicU32,
    set_shape_serial: AtomicU32,
    set_shape_value: AtomicU32,
    ring_destroyed: AtomicBool,
    strip_destroyed: AtomicBool,
    group_destroyed: AtomicBool,
    pad_destroyed: AtomicBool,
    tool_destroyed: AtomicBool,
    tablet_destroyed: AtomicBool,
    tablet_seat_destroyed: AtomicBool,
    tablet_mgr_destroyed: AtomicBool,
}

#[test]
fn tablet_v2_tool_routes_press_buttons_cursor_and_cleans_up_pad_objects() -> std::io::Result<()> {
    let (client, mut server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;

    let obs = Arc::new(Observed::default());
    let obs_srv = Arc::clone(&obs);

    let server_thread = std::thread::spawn(move || {
        let mut registry_id = 0u32;
        let mut shell_id = 0u32;
        let mut tablet_mgr_id = 0u32;
        let mut shape_mgr_id = 0u32;
        let mut tablet_seat_id = 0u32;
        let mut tool_shape_id = 0u32;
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
                    (4, "zwp_tablet_manager_v2", 1),
                    (5, "wp_cursor_shape_manager_v1", 1),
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
                    match name {
                        2 => shell_id = new_id,
                        // Advertise zero seat capabilities (no wl_pointer, no wl_touch).
                        3 => {
                            send_msg(&mut server, new_id, 0, &0u32.to_ne_bytes()).ok();
                        }
                        4 => tablet_mgr_id = new_id,
                        5 => shape_mgr_id = new_id,
                        _ => {}
                    }
                }
            } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 4 {
                let layer_id = u32_at(&payload, 0);
                let mut cfg = Vec::new();
                push_u32(&mut cfg, 1);
                push_u32(&mut cfg, 300);
                push_u32(&mut cfg, 200);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
            } else if sender_id == tablet_mgr_id && tablet_mgr_id != 0 {
                if opcode == zwp_tablet_manager_v2::REQ_GET_TABLET_SEAT_OPCODE && payload.len() >= 8 {
                    tablet_seat_id = u32_at(&payload, 0);
                    obs_srv.tablet_seat_id.store(tablet_seat_id, Ordering::Release);
                } else if opcode == zwp_tablet_manager_v2::REQ_DESTROY_OPCODE {
                    obs_srv.tablet_mgr_destroyed.store(true, Ordering::Release);
                }
            } else if sender_id == shape_mgr_id && shape_mgr_id != 0 {
                if opcode == wp_cursor_shape_manager_v1::REQ_GET_TABLET_TOOL_V2_OPCODE
                    && payload.len() >= 8
                    && u32_at(&payload, 4) == TOOL_ID
                {
                    tool_shape_id = u32_at(&payload, 0);
                    obs_srv.tool_shape_id.store(tool_shape_id, Ordering::Release);
                }
            } else if sender_id == tool_shape_id
                && tool_shape_id != 0
                && opcode == wp_cursor_shape_device_v1::REQ_SET_SHAPE_OPCODE
                && payload.len() >= 8
            {
                obs_srv.set_shape_serial.store(u32_at(&payload, 0), Ordering::Release);
                obs_srv.set_shape_value.store(u32_at(&payload, 4), Ordering::Release);
            } else if sender_id == tablet_seat_id
                && tablet_seat_id != 0
                && opcode == zwp_tablet_seat_v2::REQ_DESTROY_OPCODE
            {
                obs_srv.tablet_seat_destroyed.store(true, Ordering::Release);
            } else if sender_id == PAD_RING_ID && opcode == zwp_tablet_pad_ring_v2::REQ_DESTROY_OPCODE {
                obs_srv.ring_destroyed.store(true, Ordering::Release);
            } else if sender_id == PAD_STRIP_ID && opcode == zwp_tablet_pad_strip_v2::REQ_DESTROY_OPCODE {
                obs_srv.strip_destroyed.store(true, Ordering::Release);
            } else if sender_id == PAD_GROUP_ID && opcode == zwp_tablet_pad_group_v2::REQ_DESTROY_OPCODE {
                obs_srv.group_destroyed.store(true, Ordering::Release);
            } else if sender_id == PAD_ID && opcode == zwp_tablet_pad_v2::REQ_DESTROY_OPCODE {
                obs_srv.pad_destroyed.store(true, Ordering::Release);
            } else if sender_id == TOOL_ID && opcode == zwp_tablet_tool_v2::REQ_DESTROY_OPCODE {
                obs_srv.tool_destroyed.store(true, Ordering::Release);
            } else if sender_id == TABLET_ID && opcode == zwp_tablet_v2::REQ_DESTROY_OPCODE {
                obs_srv.tablet_destroyed.store(true, Ordering::Release);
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
    let mut layer =
        LayerSurface::new(display, "test-tablet", placement, true, &options, None, false)
            .expect("layer surface");
    while (!layer.is_configured()
        || layer.globals.primary_seat_device_ids().and_then(|d| d.tablet_seat).is_none())
        && layer.is_live()
    {
        host_read_once(&host);
        let _ = layer.dispatch();
    }
    assert!(layer.is_configured());
    assert!(layer.pointer_id().is_none(), "seat advertised no wl_pointer capability");
    let tablet_seat_id = layer
        .globals
        .primary_seat_device_ids()
        .and_then(|d| d.tablet_seat)
        .expect("bound zwp_tablet_seat_v2");
    let surface_id = layer.surface.id().protocol_id();

    let foreign_surface = layer.globals.compositor().create_surface(&layer.queue.handle(), ());
    let foreign_id = foreign_surface.id().protocol_id();
    layer.queue.flush().ok();

    // Announce tablet, tool, and a pad with a group containing a ring and strip, then remove pad.
    send_msg(&mut server_tx, tablet_seat_id, zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE, &TABLET_ID.to_ne_bytes())?;
    send_msg(&mut server_tx, tablet_seat_id, zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE, &TOOL_ID.to_ne_bytes())?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_TYPE_OPCODE, &u32::from(zwp_tablet_tool_v2::Type::Eraser).to_ne_bytes())?;
    send_msg(&mut server_tx, tablet_seat_id, zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE, &PAD_ID.to_ne_bytes())?;
    send_msg(&mut server_tx, PAD_ID, zwp_tablet_pad_v2::EVT_GROUP_OPCODE, &PAD_GROUP_ID.to_ne_bytes())?;
    send_msg(&mut server_tx, PAD_GROUP_ID, zwp_tablet_pad_group_v2::EVT_RING_OPCODE, &PAD_RING_ID.to_ne_bytes())?;
    send_msg(&mut server_tx, PAD_GROUP_ID, zwp_tablet_pad_group_v2::EVT_STRIP_OPCODE, &PAD_STRIP_ID.to_ne_bytes())?;
    send_msg(&mut server_tx, PAD_GROUP_ID, zwp_tablet_pad_group_v2::EVT_DONE_OPCODE, &[])?;
    send_msg(&mut server_tx, PAD_ID, zwp_tablet_pad_v2::EVT_REMOVED_OPCODE, &[])?;

    // 1. Foreign surface proximity + down must be ignored.
    let mut p = Vec::new();
    push_u32(&mut p, 10);
    push_u32(&mut p, TABLET_ID);
    push_u32(&mut p, foreign_id);
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_PROXIMITY_IN_OPCODE, &p)?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_DOWN_OPCODE, &11u32.to_ne_bytes())?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_FRAME_OPCODE, &100u32.to_ne_bytes())?;

    // 2. Our surface: proximity_in + down (before motion) + motion(120, 80) + frame.
    p.clear();
    push_u32(&mut p, 20);
    push_u32(&mut p, TABLET_ID);
    push_u32(&mut p, surface_id);
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_PROXIMITY_IN_OPCODE, &p)?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_DOWN_OPCODE, &21u32.to_ne_bytes())?;
    p.clear();
    push_u32(&mut p, fixed(120.0));
    push_u32(&mut p, fixed(80.0));
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_MOTION_OPCODE, &p)?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_PRESSURE_OPCODE, &65_535u32.to_ne_bytes())?;
    p.clear();
    p.extend_from_slice(&((12.5_f64 * 256.0) as i32).to_ne_bytes());
    p.extend_from_slice(&((-20.0_f64 * 256.0) as i32).to_ne_bytes());
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_TILT_OPCODE, &p)?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_ROTATION_OPCODE, &((-45.0_f64 * 256.0) as i32).to_ne_bytes())?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_SLIDER_OPCODE, &(-65_535i32).to_ne_bytes())?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_FRAME_OPCODE, &200u32.to_ne_bytes())?;

    host_read_once(&host);
    let enter_batch = layer.dispatch().input;
    let enter_tel = enter_batch.iter().find_map(|ev| match ev {
        Input::PointerTelemetry(Some(t)) => Some(*t),
        _ => None,
    }).expect("expected scoped PointerTelemetry in enter batch");
    assert_eq!(enter_tel.kind, crate::PointerKind::Pen);
    assert_eq!(enter_tel.id, u64::from(TOOL_ID));
    let m = enter_tel.metrics.expect("expected stylus metrics");
    assert_eq!(m.pressure, Some(1.0));
    assert_eq!((m.tilt_x, m.tilt_y, m.twist), (12.5, -20.0, 315.0));
    assert_eq!(m.tangential_pressure, Some(-1.0));
    assert!(m.eraser && !m.barrel);
    assert!(matches!(enter_batch.last(), Some(Input::PointerTelemetry(None))), "telemetry scope must close after frame");
    assert!(
        enter_batch.iter().any(|ev| matches!(ev, Input::Move(x, y) if (*x, *y) == (120.0, 80.0))),
        "expected Move(120, 80) in enter batch (len={})",
        enter_batch.len()
    );
    assert!(
        !enter_batch.iter().any(|ev| matches!(ev, Input::Move(x, y) if (*x, *y) == (0.0, 0.0))),
        "must not emit synthetic Move(0, 0) before same-frame motion"
    );
    assert!(
        enter_batch.iter().any(|ev| matches!(ev, Input::Button(true))),
        "expected primary press from tip down (len={})",
        enter_batch.len()
    );

    // 3. Setting the cursor while the pen is in proximity targets the tool's cursor-shape device.
    layer.set_cursor(Cursor::Pointer);

    // 4. Drag motion, tip up, BTN_STYLUS (secondary), BTN_STYLUS2 (middle), and proximity_out.
    p.clear();
    push_u32(&mut p, fixed(140.0));
    push_u32(&mut p, fixed(90.0));
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_MOTION_OPCODE, &p)?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_UP_OPCODE, &[])?;
    for (serial, btn, pressed) in [
        (22u32, BTN_STYLUS, 1u32),
        (23, BTN_STYLUS, 0),
        (24, BTN_STYLUS2, 1),
        (25, BTN_STYLUS2, 0),
    ] {
        p.clear();
        push_u32(&mut p, serial);
        push_u32(&mut p, btn);
        push_u32(&mut p, pressed);
        send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_BUTTON_OPCODE, &p)?;
    }
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_PROXIMITY_OUT_OPCODE, &[])?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_FRAME_OPCODE, &220u32.to_ne_bytes())?;
    send_msg(&mut server_tx, TOOL_ID, zwp_tablet_tool_v2::EVT_REMOVED_OPCODE, &[])?;
    send_msg(&mut server_tx, TABLET_ID, zwp_tablet_v2::EVT_REMOVED_OPCODE, &[])?;

    host_read_once(&host);
    let rest_batch = layer.dispatch().input;
    assert!(rest_batch.iter().any(|ev| matches!(ev, Input::Move(x, y) if (*x, *y) == (140.0, 90.0))), "expected Move(140, 90)");
    assert!(rest_batch.iter().any(|ev| matches!(ev, Input::Button(false))), "expected tip release");
    assert!(rest_batch.iter().any(|ev| matches!(ev, Input::Secondary(true))), "expected BTN_STYLUS press");
    assert!(rest_batch.iter().any(|ev| matches!(ev, Input::Secondary(false))), "expected BTN_STYLUS release");
    assert!(rest_batch.iter().any(|ev| matches!(ev, Input::ExtraButton(PointerButton::Middle, true))), "expected BTN_STYLUS2 press");
    assert!(rest_batch.iter().any(|ev| matches!(ev, Input::ExtraButton(PointerButton::Middle, false))), "expected BTN_STYLUS2 release");
    assert!(rest_batch.iter().any(|ev| matches!(ev, Input::Leave)), "expected Leave on proximity_out");
    assert!(!rest_batch.iter().any(|ev| matches!(ev, Input::Cancel)), "clean release must not cancel");

    foreign_surface.destroy();
    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();

    assert_eq!(obs.tablet_seat_id.load(Ordering::Acquire), tablet_seat_id);
    assert_ne!(obs.tool_shape_id.load(Ordering::Acquire), 0, "expected get_tablet_tool_v2");
    assert_eq!(obs.set_shape_serial.load(Ordering::Acquire), 20);
    assert_eq!(obs.set_shape_value.load(Ordering::Acquire), u32::from(Shape::Pointer));
    assert!(obs.ring_destroyed.load(Ordering::Acquire), "pad ring must be destroyed");
    assert!(obs.strip_destroyed.load(Ordering::Acquire), "pad strip must be destroyed");
    assert!(obs.group_destroyed.load(Ordering::Acquire), "pad group must be destroyed");
    assert!(obs.pad_destroyed.load(Ordering::Acquire), "pad must be destroyed");
    assert!(obs.tool_destroyed.load(Ordering::Acquire), "tool must be destroyed");
    assert!(obs.tablet_destroyed.load(Ordering::Acquire), "tablet must be destroyed");
    assert!(obs.tablet_seat_destroyed.load(Ordering::Acquire), "tablet_seat must be destroyed");
    assert!(obs.tablet_mgr_destroyed.load(Ordering::Acquire), "tablet_manager must be destroyed");
    Ok(())
}

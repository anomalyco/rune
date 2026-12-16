//! Safe Unix-socket-pair mock-compositor wire tests for Wayland `xdg_popup` `wl_pointer` and
//! `wl_keyboard` input routing, motion coalescing, scroll-axis framing, outside-click dismissal,
//! nested parent/child focus transfer, mailbox priority, and lazy seat release when closed.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rune_core::linux_wayland::globals::registry_queue_init;
use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
use rune_core::linux_wayland::protocol::wl_keyboard;
use rune_core::linux_wayland::protocol::wl_pointer;
use rune_core::linux_wayland::protocol::wl_seat;
use rune_core::linux_wayland::{Connection, Proxy};

use super::dispatch::QueueState;
use super::types::{MAX_PENDING_EVENTS_PER_HOST, WireKeyEvent, WirePopupEvent, WirePopupKey};
use crate::platform::wayland::wire_test_support::{
    push_str, push_u32, send_done, send_msg, u32_at,
};
use crate::popup::PopupId;
use crate::{GesturePhase, Key, KeyEvent, PhysicalKeyCode, PointerButton};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const KEY_ESC: u32 = 1;
const KEY_TAB: u32 = 15;
const KEY_ENTER: u32 = 28;
const KEY_SPACE: u32 = 57;
const KEY_DOWN: u32 = 108;

fn push_i32(buf: &mut Vec<u8>, v: i32) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

fn push_fixed(buf: &mut Vec<u8>, v: f32) {
    push_i32(buf, (v * 256.0).round() as i32);
}

#[derive(Debug, PartialEq, Eq)]
enum SeatOp {
    GetPointer(u32),
    GetKeyboard(u32),
    ReleasePointer(u32),
    ReleaseKeyboard(u32),
}

enum ServerCmd {
    PtrEnter {
        ptr: u32,
        serial: u32,
        surface: u32,
        x: f32,
        y: f32,
    },
    PtrMotion {
        ptr: u32,
        time: u32,
        x: f32,
        y: f32,
    },
    PtrLeave {
        ptr: u32,
        serial: u32,
        surface: u32,
    },
    PtrButton {
        ptr: u32,
        serial: u32,
        button: u32,
        pressed: bool,
    },
    PtrAxisSource {
        ptr: u32,
        source: u32,
    },
    PtrAxisValue120 {
        ptr: u32,
        axis: u32,
        value120: i32,
    },
    PtrAxis {
        ptr: u32,
        time: u32,
        axis: u32,
        value: f32,
    },
    PtrAxisStop {
        ptr: u32,
        time: u32,
        axis: u32,
    },
    PtrFrame {
        ptr: u32,
    },
    KbdEnter {
        kbd: u32,
        serial: u32,
        surface: u32,
    },
    KbdLeave {
        kbd: u32,
        serial: u32,
        surface: u32,
    },
    KbdModifiers {
        kbd: u32,
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    KbdKey {
        kbd: u32,
        serial: u32,
        key: u32,
        state: u32,
    },
}

fn send_cmd(server: &mut UnixStream, cmd: ServerCmd) {
    let mut p = Vec::new();
    match cmd {
        ServerCmd::PtrEnter {
            ptr,
            serial,
            surface,
            x,
            y,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, surface);
            push_fixed(&mut p, x);
            push_fixed(&mut p, y);
            send_msg(server, ptr, wl_pointer::EVT_ENTER_OPCODE, &p).ok();
        }
        ServerCmd::PtrMotion { ptr, time, x, y } => {
            push_u32(&mut p, time);
            push_fixed(&mut p, x);
            push_fixed(&mut p, y);
            send_msg(server, ptr, wl_pointer::EVT_MOTION_OPCODE, &p).ok();
        }
        ServerCmd::PtrLeave {
            ptr,
            serial,
            surface,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, surface);
            send_msg(server, ptr, wl_pointer::EVT_LEAVE_OPCODE, &p).ok();
        }
        ServerCmd::PtrButton {
            ptr,
            serial,
            button,
            pressed,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, 10);
            push_u32(&mut p, button);
            push_u32(&mut p, u32::from(pressed));
            send_msg(server, ptr, wl_pointer::EVT_BUTTON_OPCODE, &p).ok();
        }
        ServerCmd::PtrAxisSource { ptr, source } => {
            push_u32(&mut p, source);
            send_msg(server, ptr, wl_pointer::EVT_AXIS_SOURCE_OPCODE, &p).ok();
        }
        ServerCmd::PtrAxisValue120 {
            ptr,
            axis,
            value120,
        } => {
            push_u32(&mut p, axis);
            push_i32(&mut p, value120);
            send_msg(server, ptr, wl_pointer::EVT_AXIS_VALUE120_OPCODE, &p).ok();
        }
        ServerCmd::PtrAxis {
            ptr,
            time,
            axis,
            value,
        } => {
            push_u32(&mut p, time);
            push_u32(&mut p, axis);
            push_fixed(&mut p, value);
            send_msg(server, ptr, wl_pointer::EVT_AXIS_OPCODE, &p).ok();
        }
        ServerCmd::PtrAxisStop { ptr, time, axis } => {
            push_u32(&mut p, time);
            push_u32(&mut p, axis);
            send_msg(server, ptr, wl_pointer::EVT_AXIS_STOP_OPCODE, &p).ok();
        }
        ServerCmd::PtrFrame { ptr } => {
            send_msg(server, ptr, wl_pointer::EVT_FRAME_OPCODE, &[]).ok();
        }
        ServerCmd::KbdEnter {
            kbd,
            serial,
            surface,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, surface);
            push_u32(&mut p, 0); // empty wl_array of pressed keys
            send_msg(server, kbd, wl_keyboard::EVT_ENTER_OPCODE, &p).ok();
        }
        ServerCmd::KbdLeave {
            kbd,
            serial,
            surface,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, surface);
            send_msg(server, kbd, wl_keyboard::EVT_LEAVE_OPCODE, &p).ok();
        }
        ServerCmd::KbdModifiers {
            kbd,
            depressed,
            latched,
            locked,
            group,
        } => {
            push_u32(&mut p, 1);
            push_u32(&mut p, depressed);
            push_u32(&mut p, latched);
            push_u32(&mut p, locked);
            push_u32(&mut p, group);
            send_msg(server, kbd, wl_keyboard::EVT_MODIFIERS_OPCODE, &p).ok();
        }
        ServerCmd::KbdKey {
            kbd,
            serial,
            key,
            state,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, 20);
            push_u32(&mut p, key);
            push_u32(&mut p, state);
            send_msg(server, kbd, wl_keyboard::EVT_KEY_OPCODE, &p).ok();
        }
    }
}

struct SeatServer {
    op_rx: mpsc::Receiver<SeatOp>,
    cmd_tx: Option<mpsc::Sender<ServerCmd>>,
    handle: Option<thread::JoinHandle<bool>>,
}

impl SeatServer {
    fn send(&self, cmd: ServerCmd) {
        if let Some(tx) = self.cmd_tx.as_ref() {
            tx.send(cmd).ok();
        }
    }

    fn finish(mut self) {
        drop(self.cmd_tx.take());
        if let Some(handle) = self.handle.take() {
            let saw_eof = handle.join().expect("seat server thread panicked");
            assert!(
                saw_eof,
                "seat server exited via channel close while client socket was still open"
            );
        }
    }
}

impl Drop for SeatServer {
    fn drop(&mut self) {
        drop(self.cmd_tx.take());
        if let Some(handle) = self.handle.take() {
            handle.join().ok();
        }
    }
}

fn spawn_seat_server(mut server: UnixStream) -> SeatServer {
    let (op_tx, op_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<ServerCmd>();
    server
        .set_read_timeout(Some(Duration::from_millis(10)))
        .ok();
    let handle = thread::spawn(move || -> bool {
        let mut registry_id = 0u32;
        let mut seat_id = 0u32;
        let mut ptr_id = 0u32;
        let mut kbd_id = 0u32;
        let mut header = [0u8; 8];
        loop {
            let mut cmd_closed = false;
            loop {
                match cmd_rx.try_recv() {
                    Ok(cmd) => send_cmd(&mut server, cmd),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        cmd_closed = true;
                        break;
                    }
                }
            }
            match server.read_exact(&mut header) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if cmd_closed {
                        return false;
                    }
                    continue;
                }
                Err(_) => return true,
            }
            let sender = u32_at(&header, 0);
            let w1 = u32_at(&header, 4);
            let (size, opcode) = ((w1 >> 16) as usize, (w1 & 0xffff) as u16);
            if size < 8 {
                return false;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                return true;
            }
            if sender == 1 && opcode == 1 && payload.len() >= 4 {
                registry_id = u32_at(&payload, 0);
                for (name, iface, ver) in [(1u32, "wl_compositor", 6u32), (3, "wl_seat", 8)] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, registry_id, 0, &p).ok();
                }
            } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    send_cmd(&mut server, cmd);
                }
                send_done(&mut server, u32_at(&payload, 0), 0).ok();
            } else if sender == registry_id && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if name == 3 && payload.len() >= off + 4 {
                    seat_id = u32_at(&payload, off);
                    let mut p = Vec::new();
                    push_u32(&mut p, 3); // Pointer | Keyboard
                    send_msg(&mut server, seat_id, wl_seat::EVT_CAPABILITIES_OPCODE, &p).ok();
                }
            } else if sender == seat_id {
                if opcode == wl_seat::REQ_GET_POINTER_OPCODE && payload.len() >= 4 {
                    ptr_id = u32_at(&payload, 0);
                    op_tx.send(SeatOp::GetPointer(ptr_id)).ok();
                } else if opcode == wl_seat::REQ_GET_KEYBOARD_OPCODE && payload.len() >= 4 {
                    kbd_id = u32_at(&payload, 0);
                    op_tx.send(SeatOp::GetKeyboard(kbd_id)).ok();
                }
            } else if sender == ptr_id && opcode == wl_pointer::REQ_RELEASE_OPCODE {
                op_tx.send(SeatOp::ReleasePointer(ptr_id)).ok();
            } else if sender == kbd_id && opcode == wl_keyboard::REQ_RELEASE_OPCODE {
                op_tx.send(SeatOp::ReleaseKeyboard(kbd_id)).ok();
            }
        }
    });
    SeatServer {
        op_rx,
        cmd_tx: Some(cmd_tx),
        handle: Some(handle),
    }
}

fn drain_host(state: &mut QueueState, host_id: u64) -> Vec<WirePopupEvent> {
    state
        .events_by_host
        .remove(&host_id)
        .map(|q| q.into_iter().collect())
        .unwrap_or_default()
}

#[test]
fn wire_pointer_wheel_keyboard_outside_click_coalescing_and_lazy_release() -> std::io::Result<()> {
    let (client, server_sock) = UnixStream::pair()?;
    let server = spawn_seat_server(server_sock);
    let conn = Connection::from_socket(client).expect("socket");
    let (globals, mut queue) = registry_queue_init::<QueueState>(&conn).expect("globals");
    let qh = queue.handle();
    let compositor = globals
        .bind::<WlCompositor, _, _>(&qh, 1..=6, ())
        .expect("compositor");

    let mut state = QueueState::new();
    state.bind_seat(globals.registry(), &qh, 3, 8);
    queue.roundtrip(&mut state).expect("seat caps roundtrip");
    // Zero wl_pointer / wl_keyboard bindings while no popup is open.
    assert!(server.op_rx.try_recv().is_err());

    let k_root = WirePopupKey {
        host_id: 1,
        popup_id: PopupId::from_raw(1),
    };
    let k_child = WirePopupKey {
        host_id: 1,
        popup_id: PopupId::from_raw(2),
    };
    let k_other = WirePopupKey {
        host_id: 99,
        popup_id: PopupId::from_raw(9),
    };
    let root_wl = compositor.create_surface(&qh, k_root);
    let child_wl = compositor.create_surface(&qh, k_child);
    let parent_wl = compositor.create_surface(&qh, k_other);
    state
        .surface_to_popup
        .insert(root_wl.id().protocol_id(), k_root);
    state
        .surface_to_popup
        .insert(child_wl.id().protocol_id(), k_child);
    state.active_hosts.insert(1, 2);

    state.sync_seat_input(&conn, &qh, true);
    queue.roundtrip(&mut state).expect("bind input roundtrip");
    let mut ptr_id = 0u32;
    let mut kbd_id = 0u32;
    for op in server.op_rx.try_iter() {
        match op {
            SeatOp::GetPointer(id) => ptr_id = id,
            SeatOp::GetKeyboard(id) => kbd_id = id,
            _ => {}
        }
    }
    assert_ne!(ptr_id, 0);
    assert_ne!(kbd_id, 0);

    // 1. Pointer enter + consecutive motions coalesce + primary/secondary/middle buttons +
    //    value120 discrete wheel + finger continuous wheel + parent->child focus transfer +
    //    outside click on parent_wl.
    let root_sid = root_wl.id().protocol_id();
    let child_sid = child_wl.id().protocol_id();
    let parent_sid = parent_wl.id().protocol_id();
    for cmd in [
        ServerCmd::PtrEnter {
            ptr: ptr_id,
            serial: 1,
            surface: root_sid,
            x: 10.0,
            y: 20.0,
        },
        ServerCmd::PtrMotion {
            ptr: ptr_id,
            time: 1,
            x: 12.0,
            y: 22.0,
        },
        ServerCmd::PtrMotion {
            ptr: ptr_id,
            time: 2,
            x: 16.0,
            y: 28.0,
        },
        ServerCmd::PtrMotion {
            ptr: ptr_id,
            time: 3,
            x: 24.5,
            y: 36.25,
        },
        ServerCmd::PtrButton {
            ptr: ptr_id,
            serial: 10,
            button: BTN_LEFT,
            pressed: true,
        },
        ServerCmd::PtrButton {
            ptr: ptr_id,
            serial: 11,
            button: BTN_RIGHT,
            pressed: true,
        },
        ServerCmd::PtrButton {
            ptr: ptr_id,
            serial: 12,
            button: BTN_MIDDLE,
            pressed: false,
        },
        ServerCmd::PtrAxisSource {
            ptr: ptr_id,
            source: 0,
        },
        ServerCmd::PtrAxisValue120 {
            ptr: ptr_id,
            axis: 0,
            value120: 120,
        },
        ServerCmd::PtrFrame { ptr: ptr_id },
        ServerCmd::PtrAxisSource {
            ptr: ptr_id,
            source: 1,
        },
        ServerCmd::PtrAxis {
            ptr: ptr_id,
            time: 4,
            axis: 0,
            value: 5.0,
        },
        ServerCmd::PtrFrame { ptr: ptr_id },
        ServerCmd::PtrAxisStop {
            ptr: ptr_id,
            time: 5,
            axis: 0,
        },
        ServerCmd::PtrFrame { ptr: ptr_id },
        ServerCmd::PtrEnter {
            ptr: ptr_id,
            serial: 13,
            surface: child_sid,
            x: 8.0,
            y: 14.0,
        },
        ServerCmd::PtrEnter {
            ptr: ptr_id,
            serial: 14,
            surface: parent_sid,
            x: 2.0,
            y: 2.0,
        },
        ServerCmd::PtrButton {
            ptr: ptr_id,
            serial: 15,
            button: BTN_LEFT,
            pressed: false,
        },
        ServerCmd::PtrButton {
            ptr: ptr_id,
            serial: 16,
            button: BTN_RIGHT,
            pressed: false,
        },
        ServerCmd::PtrButton {
            ptr: ptr_id,
            serial: 17,
            button: BTN_LEFT,
            pressed: true,
        },
        ServerCmd::PtrLeave {
            ptr: ptr_id,
            serial: 18,
            surface: parent_sid,
        },
    ] {
        server.send(cmd);
    }
    queue.roundtrip(&mut state).expect("pointer roundtrip");
    let evs = drain_host(&mut state, 1);

    let motions: Vec<(f32, f32)> = evs
        .iter()
        .filter_map(|e| match *e {
            WirePopupEvent::PointerMotion { x, y, .. } => Some((x, y)),
            _ => None,
        })
        .collect();
    assert_eq!(
        motions,
        vec![(24.5, 36.25)],
        "consecutive motions must coalesce"
    );
    assert!(evs.contains(&WirePopupEvent::PointerButton {
        id: k_root.popup_id,
        seat: 3,
        serial: 10,
        button: PointerButton::Primary,
        pressed: true,
        x: 24.5,
        y: 36.25,
    }));
    assert!(evs.contains(&WirePopupEvent::PointerButton {
        id: k_root.popup_id,
        seat: 3,
        serial: 11,
        button: PointerButton::Secondary,
        pressed: true,
        x: 24.5,
        y: 36.25,
    }));
    assert!(evs.contains(&WirePopupEvent::PointerButton {
        id: k_root.popup_id,
        seat: 3,
        serial: 12,
        button: PointerButton::Middle,
        pressed: false,
        x: 24.5,
        y: 36.25,
    }));
    let wheels: Vec<_> = evs
        .iter()
        .filter_map(|e| match e {
            WirePopupEvent::PointerWheel { wheel, .. } => Some(*wheel),
            _ => None,
        })
        .collect();
    assert_eq!(wheels.len(), 3);
    assert!(!wheels[0].precise && wheels[0].dy == -120.0);
    assert!(wheels[1].precise && wheels[1].phase == GesturePhase::Began && wheels[1].dy < 0.0);
    assert!(wheels[2].phase == GesturePhase::Ended);
    // Parent -> child direct enter emitted PointerLeave(root) strictly before PointerEnter(child).
    let leave_root = evs
        .iter()
        .position(|e| {
            *e == WirePopupEvent::PointerLeave {
                id: k_root.popup_id,
            }
        })
        .expect("leave root");
    let enter_child = evs
        .iter()
        .position(|e| {
            *e == WirePopupEvent::PointerEnter {
                id: k_child.popup_id,
                x: 8.0,
                y: 14.0,
            }
        })
        .expect("enter child");
    assert!(leave_root < enter_child);
    // Only the pressed button on parent_wl emitted OutsidePointerPress (not releases serial 15/16).
    let outside_count = evs
        .iter()
        .filter(|e| matches!(e, WirePopupEvent::OutsidePointerPress))
        .count();
    assert_eq!(outside_count, 1);

    // 2. Keyboard enter, Shift modifier, ArrowDown/Tab/Space/Enter/Escape, and mailbox priority.
    for cmd in [
        ServerCmd::KbdEnter {
            kbd: kbd_id,
            serial: 30,
            surface: root_sid,
        },
        ServerCmd::KbdModifiers {
            kbd: kbd_id,
            depressed: 1,
            latched: 0,
            locked: 0,
            group: 0,
        },
        ServerCmd::KbdKey {
            kbd: kbd_id,
            serial: 31,
            key: KEY_DOWN,
            state: 1,
        },
        ServerCmd::KbdKey {
            kbd: kbd_id,
            serial: 32,
            key: KEY_TAB,
            state: 1,
        },
        ServerCmd::KbdKey {
            kbd: kbd_id,
            serial: 33,
            key: KEY_SPACE,
            state: 1,
        },
        ServerCmd::KbdKey {
            kbd: kbd_id,
            serial: 34,
            key: KEY_ENTER,
            state: 1,
        },
        ServerCmd::KbdKey {
            kbd: kbd_id,
            serial: 35,
            key: KEY_ESC,
            state: 1,
        },
        ServerCmd::KbdLeave {
            kbd: kbd_id,
            serial: 36,
            surface: root_sid,
        },
    ] {
        server.send(cmd);
    }
    queue.roundtrip(&mut state).expect("kbd roundtrip");
    let kevs = drain_host(&mut state, 1);
    assert!(kevs.iter().any(|e| matches!(
        e,
        WirePopupEvent::KeyboardModifiers { mods, .. } if mods.shift
    )));
    let keys: Vec<(Option<PhysicalKeyCode>, Option<Key>)> = kevs
        .iter()
        .filter_map(|e| match e {
            WirePopupEvent::KeyboardKey(k) => {
                Some((k.physical, k.logical.as_ref().map(|l| l.key.clone())))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        keys,
        vec![
            (Some(PhysicalKeyCode::ArrowDown), Some(Key::Down)),
            (Some(PhysicalKeyCode::Tab), Some(Key::Tab)),
            (Some(PhysicalKeyCode::Space), Some(Key::Text(" ".into()))),
            (Some(PhysicalKeyCode::Enter), Some(Key::Enter)),
            (Some(PhysicalKeyCode::Escape), Some(Key::Escape)),
        ]
    );

    // 3. Mailbox priority: initial Escape press survives flooding with evictable events.
    state.push_event(
        1,
        WirePopupEvent::KeyboardKey(Box::new(WireKeyEvent {
            id: k_root.popup_id,
            seat: 3,
            serial: 99,
            physical: Some(PhysicalKeyCode::Escape),
            logical: Some(KeyEvent::from(Key::Escape)),
            text: None,
            consumed_mods: Default::default(),
            logical_modifier: None,
            mods: Default::default(),
            modifier_state: Default::default(),
            pressed: true,
            repeat: false,
        })),
    );
    for i in 0..(MAX_PENDING_EVENTS_PER_HOST + 24) {
        state.push_event(
            1,
            WirePopupEvent::PointerEnter {
                id: k_root.popup_id,
                x: i as f32,
                y: 0.0,
            },
        );
    }
    let flood = drain_host(&mut state, 1);
    assert_eq!(flood.len(), MAX_PENDING_EVENTS_PER_HOST);
    assert!(flood.iter().any(|e| matches!(
        e,
        WirePopupEvent::KeyboardKey(k)
            if k.serial == 99
                && matches!(k.logical, Some(KeyEvent { key: Key::Escape, .. }))
    )));

    // 4. Tiered mailbox eviction: button release, key release, pointer leave, keyboard blur, and
    //    `Configured` all survive a > MAX_PENDING_EVENTS_PER_HOST wheel/scale/modifier flood.
    let wheel_sample = wheels[0];
    state.push_event(
        1,
        WirePopupEvent::Configured {
            id: k_root.popup_id,
            serial: 501,
            x: 10,
            y: 20,
            width: 180,
            height: 120,
        },
    );
    state.push_event(
        1,
        WirePopupEvent::PointerButton {
            id: k_root.popup_id,
            seat: 3,
            serial: 502,
            button: PointerButton::Primary,
            pressed: false,
            x: 12.0,
            y: 14.0,
        },
    );
    state.push_event(
        1,
        WirePopupEvent::KeyboardKey(Box::new(WireKeyEvent {
            id: k_root.popup_id,
            seat: 3,
            serial: 503,
            physical: Some(PhysicalKeyCode::Enter),
            logical: Some(KeyEvent::from(Key::Enter)),
            text: None,
            consumed_mods: Default::default(),
            logical_modifier: None,
            mods: Default::default(),
            modifier_state: Default::default(),
            pressed: false,
            repeat: false,
        })),
    );
    state.push_event(
        1,
        WirePopupEvent::PointerLeave {
            id: k_root.popup_id,
        },
    );
    state.push_event(
        1,
        WirePopupEvent::PointerCancel {
            id: k_root.popup_id,
        },
    );
    state.push_event(
        1,
        WirePopupEvent::KeyboardFocus {
            id: k_root.popup_id,
            focused: false,
        },
    );
    for i in 0..(MAX_PENDING_EVENTS_PER_HOST + 48) {
        let noisy = match i % 3 {
            0 => WirePopupEvent::PointerWheel {
                id: k_root.popup_id,
                x: 12.0,
                y: 14.0,
                wheel: wheel_sample,
            },
            1 => WirePopupEvent::PreferredFractionalScale {
                id: k_root.popup_id,
                scale_factor: 1.25,
            },
            _ => WirePopupEvent::KeyboardModifiers {
                id: k_root.popup_id,
                mods: Default::default(),
                modifier_state: Default::default(),
            },
        };
        state.push_event(1, noisy);
    }
    let tiered = drain_host(&mut state, 1);
    assert_eq!(tiered.len(), MAX_PENDING_EVENTS_PER_HOST);
    assert!(
        tiered
            .iter()
            .any(|e| matches!(e, WirePopupEvent::Configured { serial: 501, .. }))
    );
    assert!(tiered.iter().any(|e| matches!(
        e,
        WirePopupEvent::PointerButton {
            serial: 502,
            pressed: false,
            ..
        }
    )));
    assert!(tiered.iter().any(|e| matches!(
        e,
        WirePopupEvent::KeyboardKey(k) if k.serial == 503 && !k.pressed
    )));
    assert!(tiered.contains(&WirePopupEvent::PointerLeave {
        id: k_root.popup_id
    }));
    assert!(tiered.contains(&WirePopupEvent::PointerCancel {
        id: k_root.popup_id
    }));
    assert!(tiered.contains(&WirePopupEvent::KeyboardFocus {
        id: k_root.popup_id,
        focused: false,
    }));

    // 5. Post-leave button release still delivers to the popup holding the press capture.
    for cmd in [
        ServerCmd::PtrEnter {
            ptr: ptr_id,
            serial: 60,
            surface: root_sid,
            x: 18.0,
            y: 24.0,
        },
        ServerCmd::PtrButton {
            ptr: ptr_id,
            serial: 61,
            button: BTN_LEFT,
            pressed: true,
        },
        ServerCmd::PtrMotion {
            ptr: ptr_id,
            time: 62,
            x: 30.0,
            y: 32.0,
        },
        ServerCmd::PtrLeave {
            ptr: ptr_id,
            serial: 63,
            surface: root_sid,
        },
        ServerCmd::PtrButton {
            ptr: ptr_id,
            serial: 64,
            button: BTN_LEFT,
            pressed: false,
        },
    ] {
        server.send(cmd);
    }
    queue
        .roundtrip(&mut state)
        .expect("post-leave release roundtrip");
    let cap_evs = drain_host(&mut state, 1);
    assert!(cap_evs.contains(&WirePopupEvent::PointerButton {
        id: k_root.popup_id,
        seat: 3,
        serial: 64,
        button: PointerButton::Primary,
        pressed: false,
        x: 30.0,
        y: 32.0,
    }));

    // 6. Closing last popup releases wl_pointer and wl_keyboard immediately.
    state.sync_seat_input(&conn, &qh, false);
    queue.roundtrip(&mut state).expect("release roundtrip");
    let released: Vec<SeatOp> = server.op_rx.try_iter().collect();
    assert!(released.contains(&SeatOp::ReleasePointer(ptr_id)));
    assert!(released.contains(&SeatOp::ReleaseKeyboard(kbd_id)));

    drop((
        state, root_wl, child_wl, parent_wl, compositor, qh, globals, queue, conn,
    ));
    server.finish();
    Ok(())
}

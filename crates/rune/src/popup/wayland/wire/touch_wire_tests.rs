//! Safe Unix-socket-pair mock-compositor wire tests for Wayland `xdg_popup` `wl_touch`
//! binding, lazy release, tap/motion/up/cancel routing, motion coalescing, outside-tap
//! dismissal, capability loss cancellation, and bounded mailbox eviction priority.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rune_wayland::globals::registry_queue_init;
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_seat;
use rune_wayland::protocol::wl_touch;
use rune_wayland::{Connection, Proxy};

use super::dispatch::QueueState;
use super::input::seat_touch_id;
use super::types::{MAX_PENDING_EVENTS_PER_HOST, WirePopupEvent, WirePopupKey};
use crate::platform::wayland::wire_test_support::{
    push_str, push_u32, send_done, send_msg, u32_at,
};
use crate::popup::PopupId;
use crate::runtime::TouchPhase;

fn push_i32(buf: &mut Vec<u8>, v: i32) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

fn push_fixed(buf: &mut Vec<u8>, v: f32) {
    push_i32(buf, (v * 256.0).round() as i32);
}

#[derive(Debug, PartialEq, Eq)]
enum TouchSeatOp {
    GetTouch(u32),
    ReleaseTouch(u32),
}

enum TouchServerCmd {
    Caps(u32),
    Down {
        touch: u32,
        serial: u32,
        surface: u32,
        id: i32,
        x: f32,
        y: f32,
    },
    Motion {
        touch: u32,
        id: i32,
        x: f32,
        y: f32,
    },
    Up {
        touch: u32,
        serial: u32,
        id: i32,
    },
    Frame {
        touch: u32,
    },
    Cancel {
        touch: u32,
    },
}

fn send_cmd(server: &mut UnixStream, seat_id: u32, cmd: TouchServerCmd) {
    let mut p = Vec::new();
    match cmd {
        TouchServerCmd::Caps(bits) => {
            push_u32(&mut p, bits);
            send_msg(server, seat_id, wl_seat::EVT_CAPABILITIES_OPCODE, &p).ok();
        }
        TouchServerCmd::Down {
            touch,
            serial,
            surface,
            id,
            x,
            y,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, 10);
            push_u32(&mut p, surface);
            push_i32(&mut p, id);
            push_fixed(&mut p, x);
            push_fixed(&mut p, y);
            send_msg(server, touch, wl_touch::EVT_DOWN_OPCODE, &p).ok();
        }
        TouchServerCmd::Motion { touch, id, x, y } => {
            push_u32(&mut p, 12);
            push_i32(&mut p, id);
            push_fixed(&mut p, x);
            push_fixed(&mut p, y);
            send_msg(server, touch, wl_touch::EVT_MOTION_OPCODE, &p).ok();
        }
        TouchServerCmd::Up { touch, serial, id } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, 14);
            push_i32(&mut p, id);
            send_msg(server, touch, wl_touch::EVT_UP_OPCODE, &p).ok();
        }
        TouchServerCmd::Frame { touch } => {
            send_msg(server, touch, wl_touch::EVT_FRAME_OPCODE, &[]).ok();
        }
        TouchServerCmd::Cancel { touch } => {
            send_msg(server, touch, wl_touch::EVT_CANCEL_OPCODE, &[]).ok();
        }
    }
}

struct TouchSeatServer {
    op_rx: mpsc::Receiver<TouchSeatOp>,
    cmd_tx: Option<mpsc::Sender<TouchServerCmd>>,
    handle: Option<thread::JoinHandle<bool>>,
}

impl TouchSeatServer {
    fn send(&self, cmd: TouchServerCmd) {
        if let Some(tx) = self.cmd_tx.as_ref() {
            tx.send(cmd).ok();
        }
    }

    fn finish(mut self) {
        drop(self.cmd_tx.take());
        if let Some(handle) = self.handle.take() {
            let saw_eof = handle.join().expect("touch seat server panicked");
            assert!(
                saw_eof,
                "touch seat server exited via channel close while client socket was still open"
            );
        }
    }
}

impl Drop for TouchSeatServer {
    fn drop(&mut self) {
        drop(self.cmd_tx.take());
        if let Some(handle) = self.handle.take() {
            handle.join().ok();
        }
    }
}

fn spawn_touch_seat_server(mut server: UnixStream) -> TouchSeatServer {
    let (op_tx, op_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<TouchServerCmd>();
    server
        .set_read_timeout(Some(Duration::from_millis(10)))
        .ok();
    let handle = thread::spawn(move || -> bool {
        let mut registry_id = 0u32;
        let mut seat_id = 0u32;
        let mut touch_id = 0u32;
        let mut header = [0u8; 8];
        loop {
            let mut cmd_closed = false;
            loop {
                match cmd_rx.try_recv() {
                    Ok(cmd) => send_cmd(&mut server, seat_id, cmd),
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
                    send_cmd(&mut server, seat_id, cmd);
                }
                send_done(&mut server, u32_at(&payload, 0), 0).ok();
            } else if sender == registry_id && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if name == 3 && payload.len() >= off + 4 {
                    seat_id = u32_at(&payload, off);
                    let mut p = Vec::new();
                    push_u32(&mut p, 4); // Capability::Touch
                    send_msg(&mut server, seat_id, wl_seat::EVT_CAPABILITIES_OPCODE, &p).ok();
                }
            } else if sender == seat_id
                && opcode == wl_seat::REQ_GET_TOUCH_OPCODE
                && payload.len() >= 4
            {
                touch_id = u32_at(&payload, 0);
                op_tx.send(TouchSeatOp::GetTouch(touch_id)).ok();
            } else if sender == touch_id && opcode == wl_touch::REQ_RELEASE_OPCODE {
                op_tx.send(TouchSeatOp::ReleaseTouch(touch_id)).ok();
            }
        }
    });
    TouchSeatServer {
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
fn wire_touch_down_motion_coalesce_up_outside_cancel_and_lazy_release() -> std::io::Result<()> {
    let (client, server_sock) = UnixStream::pair()?;
    let server = spawn_touch_seat_server(server_sock);
    let conn = Connection::from_socket(client).expect("socket");
    let (globals, mut queue) = registry_queue_init::<QueueState>(&conn).expect("globals");
    let qh = queue.handle();
    let compositor = globals
        .bind::<WlCompositor, _, _>(&qh, 1..=6, ())
        .expect("compositor");

    let mut state = QueueState::new();
    state.bind_seat(globals.registry(), &qh, 3, 8);
    queue.roundtrip(&mut state).expect("seat caps roundtrip");
    // No `wl_touch` binding while no popup is open.
    assert!(server.op_rx.try_recv().is_err());

    let k_popup = WirePopupKey {
        host_id: 1,
        popup_id: PopupId::from_raw(10),
    };
    let k_other_host = WirePopupKey {
        host_id: 2,
        popup_id: PopupId::from_raw(20),
    };
    let surf_popup = compositor.create_surface(&qh, k_popup);
    let surf_other_host = compositor.create_surface(&qh, k_other_host);
    let surf_parent = compositor.create_surface(
        &qh,
        WirePopupKey {
            host_id: 99,
            popup_id: PopupId::from_raw(99),
        },
    );
    state
        .surface_to_popup
        .insert(surf_popup.id().protocol_id(), k_popup);
    state
        .surface_to_popup
        .insert(surf_other_host.id().protocol_id(), k_other_host);
    state.active_hosts.insert(1, 1);
    state.active_hosts.insert(2, 1);

    state.sync_seat_input(&conn, &qh, true);
    queue.roundtrip(&mut state).expect("get_touch roundtrip");
    let touch = match server
        .op_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("get_touch")
    {
        TouchSeatOp::GetTouch(id) => id,
        other => panic!("expected GetTouch, got {other:?}"),
    };

    // 1. Tap + coalesced motion + up on popup surface delivers logical coordinates and serial,
    // and broadcasts OutsidePointerPress to other active hosts.
    server.send(TouchServerCmd::Down {
        touch,
        serial: 501,
        surface: surf_popup.id().protocol_id(),
        id: 0,
        x: 42.5,
        y: 35.0,
    });
    server.send(TouchServerCmd::Frame { touch });
    server.send(TouchServerCmd::Motion {
        touch,
        id: 0,
        x: 44.0,
        y: 36.0,
    });
    server.send(TouchServerCmd::Motion {
        touch,
        id: 0,
        x: 48.0,
        y: 38.0,
    });
    server.send(TouchServerCmd::Frame { touch });
    server.send(TouchServerCmd::Up {
        touch,
        serial: 502,
        id: 0,
    });
    server.send(TouchServerCmd::Frame { touch });
    queue.roundtrip(&mut state).expect("tap roundtrip");

    let tid0 = seat_touch_id(3, 0);
    assert_eq!(
        drain_host(&mut state, 1),
        vec![
            WirePopupEvent::Touch {
                id: k_popup.popup_id,
                seat: 3,
                serial: 501,
                touch_id: tid0,
                phase: TouchPhase::Started,
                x: 42.5,
                y: 35.0,
            },
            WirePopupEvent::Touch {
                id: k_popup.popup_id,
                seat: 3,
                serial: 0,
                touch_id: tid0,
                phase: TouchPhase::Moved,
                x: 48.0,
                y: 38.0,
            },
            WirePopupEvent::Touch {
                id: k_popup.popup_id,
                seat: 3,
                serial: 502,
                touch_id: tid0,
                phase: TouchPhase::Ended,
                x: 48.0,
                y: 38.0,
            },
        ]
    );
    assert_eq!(
        drain_host(&mut state, 2),
        vec![WirePopupEvent::OutsidePointerPress]
    );

    // 2. Touch down on parent surface emits OutsidePointerPress to all hosts without active touch.
    server.send(TouchServerCmd::Down {
        touch,
        serial: 503,
        surface: surf_parent.id().protocol_id(),
        id: 1,
        x: 10.0,
        y: 10.0,
    });
    server.send(TouchServerCmd::Up {
        touch,
        serial: 504,
        id: 1,
    });
    queue.roundtrip(&mut state).expect("outside tap roundtrip");
    assert_eq!(
        drain_host(&mut state, 1),
        vec![WirePopupEvent::OutsidePointerPress]
    );
    assert_eq!(
        drain_host(&mut state, 2),
        vec![WirePopupEvent::OutsidePointerPress]
    );

    // 3. `wl_touch.cancel` cancels every active popup contact and ignores subsequent stale motion/up.
    server.send(TouchServerCmd::Down {
        touch,
        serial: 505,
        surface: surf_popup.id().protocol_id(),
        id: 2,
        x: 12.0,
        y: 20.0,
    });
    server.send(TouchServerCmd::Cancel { touch });
    server.send(TouchServerCmd::Motion {
        touch,
        id: 2,
        x: 99.0,
        y: 99.0,
    });
    server.send(TouchServerCmd::Up {
        touch,
        serial: 506,
        id: 2,
    });
    queue.roundtrip(&mut state).expect("cancel roundtrip");
    let tid2 = seat_touch_id(3, 2);
    assert_eq!(
        drain_host(&mut state, 1),
        vec![
            WirePopupEvent::Touch {
                id: k_popup.popup_id,
                seat: 3,
                serial: 505,
                touch_id: tid2,
                phase: TouchPhase::Started,
                x: 12.0,
                y: 20.0,
            },
            WirePopupEvent::Touch {
                id: k_popup.popup_id,
                seat: 3,
                serial: 0,
                touch_id: tid2,
                phase: TouchPhase::Cancelled,
                x: 12.0,
                y: 20.0,
            },
        ]
    );
    let _ = drain_host(&mut state, 2);

    // 4. Losing `Capability::Touch` mid-touch cancels active popup contacts and releases `wl_touch`.
    server.send(TouchServerCmd::Down {
        touch,
        serial: 507,
        surface: surf_popup.id().protocol_id(),
        id: 3,
        x: 18.0,
        y: 24.0,
    });
    server.send(TouchServerCmd::Caps(0));
    queue.roundtrip(&mut state).expect("cap loss roundtrip");
    assert!(state.needs_flush, "releasing wl_touch on cap loss must request flush");
    state.needs_flush = false;
    queue.flush().expect("flush cap loss release");
    let tid3 = seat_touch_id(3, 3);
    assert_eq!(
        drain_host(&mut state, 1),
        vec![
            WirePopupEvent::Touch {
                id: k_popup.popup_id,
                seat: 3,
                serial: 507,
                touch_id: tid3,
                phase: TouchPhase::Started,
                x: 18.0,
                y: 24.0,
            },
            WirePopupEvent::Touch {
                id: k_popup.popup_id,
                seat: 3,
                serial: 0,
                touch_id: tid3,
                phase: TouchPhase::Cancelled,
                x: 18.0,
                y: 24.0,
            },
        ]
    );
    assert_eq!(
        server
            .op_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("release on cap loss"),
        TouchSeatOp::ReleaseTouch(touch)
    );

    // 5. Re-gaining `Capability::Touch` re-binds `wl_touch`, and closing all popups releases it.
    server.send(TouchServerCmd::Caps(4));
    queue.roundtrip(&mut state).expect("cap regain roundtrip");
    assert!(state.needs_flush, "re-binding wl_touch on cap regain must request flush");
    state.needs_flush = false;
    queue.flush().expect("flush cap regain get_touch");
    let touch2 = match server
        .op_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("rebind touch")
    {
        TouchSeatOp::GetTouch(id) => id,
        other => panic!("expected GetTouch, got {other:?}"),
    };
    state.sync_seat_input(&conn, &qh, false);
    queue.roundtrip(&mut state).expect("lazy release roundtrip");
    assert_eq!(
        server
            .op_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("release on popup close"),
        TouchSeatOp::ReleaseTouch(touch2)
    );

    drop((surf_popup, surf_other_host, surf_parent, compositor, state, globals, queue, conn));
    server.finish();
    Ok(())
}

#[test]
fn touch_eviction_tier_preserves_releases_and_cancels_over_noisy_motion() {
    let mut state = QueueState::new();
    let id = PopupId::from_raw(7);
    let tid = seat_touch_id(1, 0);
    // Fill mailbox with alternating motion for two touch ids (so they don't coalesce into 1).
    for i in 0..MAX_PENDING_EVENTS_PER_HOST {
        state.push_event(
            1,
            WirePopupEvent::Touch {
                id,
                seat: 1,
                serial: 0,
                touch_id: seat_touch_id(1, (i % 2) as i32),
                phase: TouchPhase::Moved,
                x: i as f32,
                y: 10.0,
            },
        );
    }
    state.push_event(
        1,
        WirePopupEvent::Touch {
            id,
            seat: 1,
            serial: 99,
            touch_id: tid,
            phase: TouchPhase::Ended,
            x: 50.0,
            y: 10.0,
        },
    );
    let events = drain_host(&mut state, 1);
    assert_eq!(events.len(), MAX_PENDING_EVENTS_PER_HOST);
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            WirePopupEvent::Touch {
                phase: TouchPhase::Ended,
                serial: 99,
                ..
            }
        )),
        "Critical Touch(Ended) must evict Noisy Touch(Moved) instead of being dropped"
    );
}

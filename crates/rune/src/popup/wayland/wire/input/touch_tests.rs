//! Safe Unix-socket-pair mock-compositor wire tests for Wayland `xdg_popup` `wl_touch` binding,
//! routing, outside-press dismissal, cancellation, capability loss, and mailbox eviction tiers.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rune_wayland::globals::{GlobalList, registry_queue_init};
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::protocol::{wl_seat, wl_touch};
use rune_wayland::{Connection, EventQueue, Proxy};

use super::super::dispatch::QueueState;
use super::super::types::{EvictionTier, WirePopupEvent, WirePopupKey};
use super::popup_touch_id;
use crate::TouchPhase;
use crate::platform::wayland::wire_test_support::{
    push_str, push_u32, send_done, send_msg, u32_at,
};
use crate::popup::PopupId;

const SEAT_NAME: u32 = 3;
const CAP_TOUCH: u32 = 0x4;

fn push_i32(buf: &mut Vec<u8>, v: i32) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

fn push_fixed(buf: &mut Vec<u8>, v: f32) {
    push_i32(buf, (v * 256.0).round() as i32);
}

enum Cmd {
    Caps(u32),
    Down {
        serial: u32,
        sid: u32,
        id: i32,
        x: f32,
        y: f32,
    },
    Motion {
        id: i32,
        x: f32,
        y: f32,
    },
    Up {
        serial: u32,
        id: i32,
    },
    Cancel,
}

fn send_cmd(server: &mut UnixStream, seat_id: u32, touch_id: u32, cmd: Cmd) {
    let mut p = Vec::new();
    match cmd {
        Cmd::Caps(caps) => {
            if seat_id == 0 {
                return;
            }
            push_u32(&mut p, caps);
            send_msg(server, seat_id, wl_seat::EVT_CAPABILITIES_OPCODE, &p).ok();
        }
        Cmd::Down {
            serial,
            sid,
            id,
            x,
            y,
        } => {
            if touch_id == 0 {
                return;
            }
            push_u32(&mut p, serial);
            push_u32(&mut p, 1);
            push_u32(&mut p, sid);
            push_i32(&mut p, id);
            push_fixed(&mut p, x);
            push_fixed(&mut p, y);
            send_msg(server, touch_id, wl_touch::EVT_DOWN_OPCODE, &p).ok();
        }
        Cmd::Motion { id, x, y } => {
            if touch_id == 0 {
                return;
            }
            push_u32(&mut p, 2);
            push_i32(&mut p, id);
            push_fixed(&mut p, x);
            push_fixed(&mut p, y);
            send_msg(server, touch_id, wl_touch::EVT_MOTION_OPCODE, &p).ok();
        }
        Cmd::Up { serial, id } => {
            if touch_id == 0 {
                return;
            }
            push_u32(&mut p, serial);
            push_u32(&mut p, 3);
            push_i32(&mut p, id);
            send_msg(server, touch_id, wl_touch::EVT_UP_OPCODE, &p).ok();
        }
        Cmd::Cancel => {
            if touch_id == 0 {
                return;
            }
            send_msg(server, touch_id, wl_touch::EVT_CANCEL_OPCODE, &p).ok();
        }
    }
}

struct MockServer {
    cmd_tx: Option<mpsc::Sender<Cmd>>,
    released: Arc<AtomicUsize>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        drop(self.cmd_tx.take());
        if let Some(handle) = self.handle.take() {
            handle.join().ok();
        }
    }
}

fn spawn_server(mut server: UnixStream) -> MockServer {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let released = Arc::new(AtomicUsize::new(0));
    let released_bg = Arc::clone(&released);
    server
        .set_read_timeout(Some(Duration::from_millis(10)))
        .ok();
    let handle = thread::spawn(move || {
        let (mut registry_id, mut seat_id, mut touch_id) = (0u32, 0u32, 0u32);
        let mut header = [0u8; 8];
        loop {
            match server.read_exact(&mut header) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    loop {
                        match cmd_rx.try_recv() {
                            Ok(cmd) => send_cmd(&mut server, seat_id, touch_id, cmd),
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => return,
                        }
                    }
                    continue;
                }
                Err(_) => return,
            }
            let sender = u32_at(&header, 0);
            let w1 = u32_at(&header, 4);
            let (size, opcode) = ((w1 >> 16) as usize, (w1 & 0xffff) as u16);
            if size < 8 {
                return;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                return;
            }
            if sender == 1 && opcode == 1 && payload.len() >= 4 {
                registry_id = u32_at(&payload, 0);
                for (name, iface, ver) in [(1u32, "wl_compositor", 6u32), (SEAT_NAME, "wl_seat", 8)]
                {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, registry_id, 0, &p).ok();
                }
            } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    send_cmd(&mut server, seat_id, touch_id, cmd);
                }
                send_done(&mut server, u32_at(&payload, 0), 0).ok();
            } else if sender == registry_id && opcode == 0 && payload.len() >= 8 {
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if u32_at(&payload, 0) == SEAT_NAME && payload.len() >= off + 4 {
                    seat_id = u32_at(&payload, off);
                    let mut p = Vec::new();
                    push_u32(&mut p, CAP_TOUCH);
                    send_msg(&mut server, seat_id, wl_seat::EVT_CAPABILITIES_OPCODE, &p).ok();
                }
            } else if sender == seat_id
                && opcode == wl_seat::REQ_GET_TOUCH_OPCODE
                && payload.len() >= 4
            {
                touch_id = u32_at(&payload, 0);
            } else if touch_id != 0
                && sender == touch_id
                && opcode == wl_touch::REQ_RELEASE_OPCODE
            {
                released_bg.fetch_add(1, Ordering::SeqCst);
                touch_id = 0;
            }
        }
    });
    MockServer {
        cmd_tx: Some(cmd_tx),
        released,
        handle: Some(handle),
    }
}

struct TouchRig {
    state: QueueState,
    root: WirePopupKey,
    root_sid: u32,
    parent_sid: u32,
    _surfaces: [WlSurface; 2],
    _compositor: WlCompositor,
    _globals: GlobalList,
    queue: EventQueue<QueueState>,
    conn: Connection,
    server: MockServer,
}

impl TouchRig {
    fn new() -> std::io::Result<Self> {
        let (client, server_sock) = UnixStream::pair()?;
        let server = spawn_server(server_sock);
        let conn = Connection::from_socket(client).expect("socket");
        let (globals, mut queue) = registry_queue_init::<QueueState>(&conn).expect("globals");
        let qh = queue.handle();
        let compositor = globals
            .bind::<WlCompositor, _, _>(&qh, 1..=6, ())
            .expect("compositor");
        let mut state = QueueState::new();
        state.bind_seat(globals.registry(), &qh, SEAT_NAME, 8);
        queue.roundtrip(&mut state).expect("caps roundtrip");
        assert!(state.seats[&SEAT_NAME].has_touch);
        assert!(
            state.seats[&SEAT_NAME].touch.is_none(),
            "wl_touch must bind lazily only while popup input is attached"
        );

        let root = WirePopupKey {
            host_id: 1,
            popup_id: PopupId::from_raw(1),
        };
        let parent_key = WirePopupKey {
            host_id: 99,
            popup_id: PopupId::from_raw(9),
        };
        let root_wl = compositor.create_surface(&qh, root);
        let parent_wl = compositor.create_surface(&qh, parent_key);
        let root_sid = root_wl.id().protocol_id();
        let parent_sid = parent_wl.id().protocol_id();
        state.surface_to_popup.insert(root_sid, root);
        state.active_hosts.insert(1, 1);
        state.active_hosts.insert(2, 1);
        state.sync_seat_input(&conn, &qh, true);
        queue.roundtrip(&mut state).expect("touch bind roundtrip");
        assert!(state.seats[&SEAT_NAME].touch.is_some());

        Ok(Self {
            state,
            root,
            root_sid,
            parent_sid,
            _surfaces: [root_wl, parent_wl],
            _compositor: compositor,
            _globals: globals,
            queue,
            conn,
            server,
        })
    }

    fn send(&mut self, cmds: impl IntoIterator<Item = Cmd>) {
        if let Some(tx) = self.server.cmd_tx.as_ref() {
            for cmd in cmds {
                tx.send(cmd).ok();
            }
        }
        self.queue.roundtrip(&mut self.state).expect("roundtrip");
    }

    fn drain(&mut self, host_id: u64) -> Vec<WirePopupEvent> {
        self.state
            .events_by_host
            .remove(&host_id)
            .map(|q| q.into_iter().collect())
            .unwrap_or_default()
    }
}

fn touch_ev(
    id: PopupId,
    slot: i32,
    serial: u32,
    phase: TouchPhase,
    x: f32,
    y: f32,
) -> WirePopupEvent {
    WirePopupEvent::Touch {
        id,
        touch_id: popup_touch_id(SEAT_NAME, slot),
        seat: SEAT_NAME,
        serial,
        phase,
        x,
        y,
    }
}

#[test]
fn wl_touch_routes_down_motion_up_and_outside_press_and_releases_lazily() -> std::io::Result<()> {
    let mut rig = TouchRig::new()?;
    let pid = rig.root.popup_id;

    rig.send([
        Cmd::Down {
            serial: 41,
            sid: rig.root_sid,
            id: 0,
            x: 30.0,
            y: 25.0,
        },
        Cmd::Motion {
            id: 0,
            x: 34.5,
            y: 27.0,
        },
        Cmd::Up { serial: 42, id: 0 },
    ]);

    assert_eq!(
        rig.drain(1),
        vec![
            touch_ev(pid, 0, 41, TouchPhase::Started, 30.0, 25.0),
            touch_ev(pid, 0, 0, TouchPhase::Moved, 34.5, 27.0),
            touch_ev(pid, 0, 42, TouchPhase::Ended, 34.5, 27.0),
        ]
    );
    assert_eq!(rig.drain(2), vec![WirePopupEvent::OutsidePointerPress]);
    assert!(rig.state.seats[&SEAT_NAME].input.touch.is_empty());

    // Touching a non-popup surface broadcasts OutsidePointerPress and ignores later motion/up.
    rig.send([
        Cmd::Down {
            serial: 50,
            sid: rig.parent_sid,
            id: 1,
            x: 10.0,
            y: 10.0,
        },
        Cmd::Motion {
            id: 1,
            x: 12.0,
            y: 12.0,
        },
        Cmd::Up { serial: 51, id: 1 },
    ]);
    assert_eq!(rig.drain(1), vec![WirePopupEvent::OutsidePointerPress]);
    assert_eq!(rig.drain(2), vec![WirePopupEvent::OutsidePointerPress]);

    // Detaching input releases the wl_touch proxy cleanly via wl_touch.release.
    let qh = rig.queue.handle();
    rig.state.sync_seat_input(&rig.conn, &qh, false);
    rig.queue.roundtrip(&mut rig.state).expect("release roundtrip");
    assert!(rig.state.seats[&SEAT_NAME].touch.is_none());
    assert_eq!(rig.server.released.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn wl_touch_cancel_capability_loss_destroy_and_seat_removal_clean_up() -> std::io::Result<()> {
    let mut rig = TouchRig::new()?;
    let pid = rig.root.popup_id;

    // Cancel clears all active contacts in deterministic slot order; trailing Up is ignored.
    rig.send([
        Cmd::Down {
            serial: 10,
            sid: rig.root_sid,
            id: 2,
            x: 50.0,
            y: 40.0,
        },
        Cmd::Down {
            serial: 11,
            sid: rig.root_sid,
            id: 0,
            x: 20.0,
            y: 15.0,
        },
        Cmd::Cancel,
        Cmd::Up { serial: 12, id: 0 },
    ]);
    assert_eq!(
        rig.drain(1),
        vec![
            touch_ev(pid, 2, 10, TouchPhase::Started, 50.0, 40.0),
            touch_ev(pid, 0, 11, TouchPhase::Started, 20.0, 15.0),
            touch_ev(pid, 0, 0, TouchPhase::Cancelled, 20.0, 15.0),
            touch_ev(pid, 2, 0, TouchPhase::Cancelled, 50.0, 40.0),
        ]
    );

    // Destroying the popup drops its tracked contact without emitting a spurious cancel.
    rig.send([Cmd::Down {
        serial: 20,
        sid: rig.root_sid,
        id: 3,
        x: 10.0,
        y: 10.0,
    }]);
    let _ = rig.drain(1);
    rig.state.clear_focus_for_popup(rig.root);
    assert!(rig.state.seats[&SEAT_NAME].input.touch.is_empty());
    rig.send([Cmd::Up { serial: 21, id: 3 }]);
    assert!(rig.drain(1).is_empty());

    // Dropping Capability::Touch while a finger is down cancels the contact and releases wl_touch.
    rig.send([
        Cmd::Down {
            serial: 30,
            sid: rig.root_sid,
            id: 4,
            x: 60.0,
            y: 35.0,
        },
        Cmd::Caps(0),
    ]);
    rig.queue.roundtrip(&mut rig.state).expect("cap drop flush");
    assert_eq!(
        rig.drain(1),
        vec![
            touch_ev(pid, 4, 30, TouchPhase::Started, 60.0, 35.0),
            touch_ev(pid, 4, 0, TouchPhase::Cancelled, 60.0, 35.0),
        ]
    );
    assert!(rig.state.seats[&SEAT_NAME].touch.is_none());
    assert_eq!(rig.server.released.load(Ordering::SeqCst), 1);

    // Re-adding Capability::Touch re-binds, and remove_seat cancels active contacts.
    rig.send([Cmd::Caps(CAP_TOUCH)]);
    rig.queue.roundtrip(&mut rig.state).expect("rebind flush");
    rig.send([Cmd::Down {
        serial: 40,
        sid: rig.root_sid,
        id: 5,
        x: 12.0,
        y: 18.0,
    }]);
    let _ = rig.drain(1);
    rig.state.remove_seat(SEAT_NAME, &rig.conn);
    assert_eq!(
        rig.drain(1),
        vec![
            touch_ev(pid, 5, 0, TouchPhase::Cancelled, 12.0, 18.0),
            WirePopupEvent::SeatRemoved { seat: SEAT_NAME },
        ]
    );
    Ok(())
}

#[test]
fn touch_event_eviction_tiers_protect_end_and_cancel() {
    let pid = PopupId::from_raw(7);
    assert_eq!(
        touch_ev(pid, 0, 0, TouchPhase::Moved, 1.0, 2.0).eviction_tier(),
        EvictionTier::Noisy
    );
    assert_eq!(
        touch_ev(pid, 0, 1, TouchPhase::Started, 1.0, 2.0).eviction_tier(),
        EvictionTier::EnterOrPress
    );
    assert_eq!(
        touch_ev(pid, 0, 2, TouchPhase::Ended, 1.0, 2.0).eviction_tier(),
        EvictionTier::Critical
    );
    assert_eq!(
        touch_ev(pid, 0, 0, TouchPhase::Cancelled, 1.0, 2.0).eviction_tier(),
        EvictionTier::Critical
    );
}

//! Deterministic wire and state-machine tests for Wayland `xdg_popup` off-popup pointer capture,
//! hover reconciliation, pre-transition modifier synchronization, and dead-key `Escape` reset.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rune_core::linux_wayland::globals::{GlobalList, registry_queue_init};
use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
use rune_core::linux_wayland::protocol::{wl_keyboard, wl_pointer, wl_seat};
use rune_core::linux_wayland::{Connection, EventQueue, Proxy};

use super::super::dispatch::QueueState;
use super::super::keymap::SeatKeymap;
use super::super::types::{
    SeatEntry, StagedConfigure, StagedGeometry, WirePopupEvent, WirePopupKey, WirePopupPhase,
    WireScaleState,
};
use super::{
    KeyboardFocusEvent, PointerFocusEvent, SeatInputState, SeatKeyboardFocus, SeatPointerFocus,
    SeatPressedButtons, apply_keyboard_focus_event, apply_pointer_focus_event,
};
use crate::platform::layer_shell_machine::frame_callback;
use crate::platform::wayland::wire_test_support::{
    push_str, push_u32, send_done, send_msg, u32_at,
};
use crate::popup::PopupId;
use crate::{Key, KeyEvent, Mods, PhysicalKeyCode, PointerButton};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const KEY_ESC: u32 = 1;
const KEY_LEFTBRACE: u32 = 26;
const KEY_A: u32 = 30;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_RIGHTSHIFT: u32 = 54;

const MINIMAL_DEAD_KEYMAP: &str = r#"xkb_keymap {
    xkb_keycodes "dead_test" { minimum = 8; maximum = 255; <ESC> = 9; <AD11> = 34; <AC01> = 38; };
    xkb_types "dead_test" { type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; }; };
    xkb_compat "dead_test" {};
    xkb_symbols "dead_test" {
        key <ESC>  { [ Escape ] };
        key <AD11> { [ dead_acute ] };
        key <AC01> { [ a ] };
    };
};"#;

const MINIMAL_COMPOSE: &str = "<dead_acute> <a> : \"á\" aacute\n";

fn push_fixed(buf: &mut Vec<u8>, v: f32) {
    buf.extend_from_slice(&((v * 256.0).round() as i32).to_ne_bytes());
}

fn ptr_btn(
    id: PopupId,
    serial: u32,
    button: PointerButton,
    pressed: bool,
    x: f32,
    y: f32,
) -> WirePopupEvent {
    WirePopupEvent::PointerButton {
        id,
        seat: 3,
        serial,
        button,
        pressed,
        x,
        y,
    }
}

fn ptr_leave(id: PopupId) -> WirePopupEvent {
    WirePopupEvent::PointerLeave { id }
}

fn ptr_cancel(id: PopupId) -> WirePopupEvent {
    WirePopupEvent::PointerCancel { id }
}

fn ptr_enter(id: PopupId, x: f32, y: f32) -> WirePopupEvent {
    WirePopupEvent::PointerEnter { id, x, y }
}

enum Cmd {
    PtrEnter(u32, f32, f32),
    PtrMotion(f32, f32),
    PtrLeave(u32),
    PtrButton(u32, u32, bool),
    KbdEnter(u32, Vec<u32>),
    KbdLeave(u32),
    KbdMods(u32),
    KbdKey(u32, u32, u32),
}

fn send_cmd(server: &mut UnixStream, ptr_id: u32, kbd_id: u32, cmd: Cmd) {
    let mut p = Vec::new();
    match cmd {
        Cmd::PtrEnter(surface, x, y) => {
            push_u32(&mut p, 1);
            push_u32(&mut p, surface);
            push_fixed(&mut p, x);
            push_fixed(&mut p, y);
            send_msg(server, ptr_id, wl_pointer::EVT_ENTER_OPCODE, &p).ok();
        }
        Cmd::PtrMotion(x, y) => {
            push_u32(&mut p, 2);
            push_fixed(&mut p, x);
            push_fixed(&mut p, y);
            send_msg(server, ptr_id, wl_pointer::EVT_MOTION_OPCODE, &p).ok();
        }
        Cmd::PtrLeave(surface) => {
            push_u32(&mut p, 3);
            push_u32(&mut p, surface);
            send_msg(server, ptr_id, wl_pointer::EVT_LEAVE_OPCODE, &p).ok();
        }
        Cmd::PtrButton(serial, button, pressed) => {
            push_u32(&mut p, serial);
            push_u32(&mut p, 4);
            push_u32(&mut p, button);
            push_u32(&mut p, u32::from(pressed));
            send_msg(server, ptr_id, wl_pointer::EVT_BUTTON_OPCODE, &p).ok();
        }
        Cmd::KbdEnter(surface, keys) => {
            push_u32(&mut p, 5);
            push_u32(&mut p, surface);
            push_u32(&mut p, (keys.len() * 4) as u32);
            for k in keys {
                push_u32(&mut p, k);
            }
            send_msg(server, kbd_id, wl_keyboard::EVT_ENTER_OPCODE, &p).ok();
        }
        Cmd::KbdLeave(surface) => {
            push_u32(&mut p, 6);
            push_u32(&mut p, surface);
            send_msg(server, kbd_id, wl_keyboard::EVT_LEAVE_OPCODE, &p).ok();
        }
        Cmd::KbdMods(depressed) => {
            push_u32(&mut p, 7);
            push_u32(&mut p, depressed);
            push_u32(&mut p, 0);
            push_u32(&mut p, 0);
            push_u32(&mut p, 0);
            send_msg(server, kbd_id, wl_keyboard::EVT_MODIFIERS_OPCODE, &p).ok();
        }
        Cmd::KbdKey(serial, key, state) => {
            push_u32(&mut p, serial);
            push_u32(&mut p, 8);
            push_u32(&mut p, key);
            push_u32(&mut p, state);
            send_msg(server, kbd_id, wl_keyboard::EVT_KEY_OPCODE, &p).ok();
        }
    }
}

struct MockServer {
    cmd_tx: Option<mpsc::Sender<Cmd>>,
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
    server
        .set_read_timeout(Some(Duration::from_millis(10)))
        .ok();
    let handle = thread::spawn(move || {
        let (mut registry_id, mut seat_id, mut ptr_id, mut kbd_id) = (0u32, 0u32, 0u32, 0u32);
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
                    if ptr_id != 0 && kbd_id != 0 {
                        loop {
                            match cmd_rx.try_recv() {
                                Ok(cmd) => send_cmd(&mut server, ptr_id, kbd_id, cmd),
                                Err(mpsc::TryRecvError::Empty) => break,
                                Err(mpsc::TryRecvError::Disconnected) => return,
                            }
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
                for (name, iface, ver) in [(1u32, "wl_compositor", 6u32), (3, "wl_seat", 8)] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, registry_id, 0, &p).ok();
                }
            } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                if ptr_id != 0 && kbd_id != 0 {
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        send_cmd(&mut server, ptr_id, kbd_id, cmd);
                    }
                }
                send_done(&mut server, u32_at(&payload, 0), 0).ok();
            } else if sender == registry_id && opcode == 0 && payload.len() >= 8 {
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if u32_at(&payload, 0) == 3 && payload.len() >= off + 4 {
                    seat_id = u32_at(&payload, off);
                    let mut p = Vec::new();
                    push_u32(&mut p, 3);
                    send_msg(&mut server, seat_id, wl_seat::EVT_CAPABILITIES_OPCODE, &p).ok();
                }
            } else if sender == seat_id && payload.len() >= 4 {
                if opcode == wl_seat::REQ_GET_POINTER_OPCODE {
                    ptr_id = u32_at(&payload, 0);
                } else if opcode == wl_seat::REQ_GET_KEYBOARD_OPCODE {
                    kbd_id = u32_at(&payload, 0);
                }
            }
        }
    });
    MockServer {
        cmd_tx: Some(cmd_tx),
        handle: Some(handle),
    }
}

struct Rig {
    state: QueueState,
    root: WirePopupKey,
    child: WirePopupKey,
    other_host: WirePopupKey,
    root_sid: u32,
    child_sid: u32,
    other_host_sid: u32,
    parent_sid: u32,
    _surfaces: [WlSurface; 4],
    _compositor: WlCompositor,
    _globals: GlobalList,
    queue: EventQueue<QueueState>,
    _conn: Connection,
    server: MockServer,
}

impl Rig {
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
        state.bind_seat(globals.registry(), &qh, 3, 8);
        queue.roundtrip(&mut state).expect("caps roundtrip");

        let mk = |h, p| WirePopupKey {
            host_id: h,
            popup_id: PopupId::from_raw(p),
        };
        let (root, child, other_host, parent_key) = (mk(1, 1), mk(1, 2), mk(2, 3), mk(99, 9));
        let root_wl = compositor.create_surface(&qh, root);
        let child_wl = compositor.create_surface(&qh, child);
        let other_host_wl = compositor.create_surface(&qh, other_host);
        let parent_wl = compositor.create_surface(&qh, parent_key);
        let (root_sid, child_sid, other_host_sid, parent_sid) = (
            root_wl.id().protocol_id(),
            child_wl.id().protocol_id(),
            other_host_wl.id().protocol_id(),
            parent_wl.id().protocol_id(),
        );
        state.surface_to_popup.insert(root_sid, root);
        state.surface_to_popup.insert(child_sid, child);
        state.surface_to_popup.insert(other_host_sid, other_host);
        state.active_hosts.insert(1, 2);
        state.active_hosts.insert(2, 1);
        state.sync_seat_input(&conn, &qh, true);
        queue.roundtrip(&mut state).expect("input roundtrip");

        Ok(Self {
            state,
            root,
            child,
            other_host,
            root_sid,
            child_sid,
            other_host_sid,
            parent_sid,
            _surfaces: [root_wl, child_wl, other_host_wl, parent_wl],
            _compositor: compositor,
            _globals: globals,
            queue,
            _conn: conn,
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

fn staged_done() -> StagedConfigure {
    StagedConfigure {
        parent_popup: None,
        parent_geometry: None,
        root_surface_id: None,
        grab_seat: Some(3),
        requested_width: 100,
        requested_height: 80,
        shadow_insets: 0,
        phase: WirePopupPhase::Done,
        pending: StagedGeometry::None,
        scale_state: WireScaleState::Integer {
            sent_buffer_scale: Some(1),
        },
        frame_state: frame_callback::State::default(),
    }
}

#[test]
fn off_popup_release_reconciles_hover_without_wedging() -> std::io::Result<()> {
    let mut rig = Rig::new()?;
    let (r, c, o, p) = (
        rig.root_sid,
        rig.child_sid,
        rig.other_host_sid,
        rig.parent_sid,
    );
    let (rid, cid, oid) = (
        rig.root.popup_id,
        rig.child.popup_id,
        rig.other_host.popup_id,
    );

    // 1. Release after `Leave` delivers release then `PointerLeave(root)` (no hover wedge).
    rig.send([
        Cmd::PtrEnter(r, 10.0, 12.0),
        Cmd::PtrButton(1, BTN_LEFT, true),
        Cmd::PtrMotion(22.0, 26.0),
        Cmd::PtrLeave(r),
    ]);
    let _ = rig.drain(1);
    rig.send([Cmd::PtrButton(2, BTN_LEFT, false)]);
    assert_eq!(
        rig.drain(1),
        vec![
            ptr_btn(rid, 2, PointerButton::Primary, false, 22.0, 26.0),
            ptr_leave(rid)
        ]
    );
    assert_eq!(
        rig.state.seats[&3].input.pressed_buttons,
        SeatPressedButtons::None
    );

    // 2. Release while hovering same-host sibling leaves `root` and re-enters `child`.
    rig.send([
        Cmd::PtrEnter(r, 15.0, 16.0),
        Cmd::PtrButton(3, BTN_LEFT, true),
        Cmd::PtrEnter(c, 4.0, 5.0),
    ]);
    let _ = rig.drain(1);
    rig.send([Cmd::PtrButton(4, BTN_LEFT, false)]);
    assert_eq!(
        rig.drain(1),
        vec![
            ptr_btn(rid, 4, PointerButton::Primary, false, 15.0, 16.0),
            ptr_leave(rid),
            ptr_enter(cid, 4.0, 5.0),
        ]
    );

    // 3. Release while hovering a different host leaves `root` without duplicating other-host enter.
    rig.send([
        Cmd::PtrEnter(r, 7.0, 8.0),
        Cmd::PtrButton(5, BTN_LEFT, true),
        Cmd::PtrEnter(o, 9.0, 10.0),
    ]);
    let _ = rig.drain(1);
    let _ = rig.drain(2);
    rig.send([Cmd::PtrButton(6, BTN_LEFT, false)]);
    assert_eq!(
        rig.drain(1),
        vec![
            ptr_btn(rid, 6, PointerButton::Primary, false, 7.0, 8.0),
            ptr_leave(rid)
        ]
    );
    assert!(rig.drain(2).is_empty());

    // 4. Press while `Outside` (no enter on parent, no capture) emits OutsidePointerPress.
    rig.send([Cmd::PtrLeave(o), Cmd::PtrButton(7, BTN_LEFT, true)]);
    assert_eq!(
        rig.state.seats[&3].input.pointer_focus,
        SeatPointerFocus::Outside
    );
    assert_eq!(rig.drain(1), vec![WirePopupEvent::OutsidePointerPress]);
    assert_eq!(
        rig.drain(2),
        vec![ptr_leave(oid), WirePopupEvent::OutsidePointerPress]
    );

    // 5. Press on parent surface after capture clears emits OutsidePointerPress.
    rig.send([
        Cmd::PtrEnter(p, 1.0, 1.0),
        Cmd::PtrButton(8, BTN_LEFT, true),
    ]);
    assert_eq!(rig.drain(1), vec![WirePopupEvent::OutsidePointerPress]);
    Ok(())
}

#[test]
fn chorded_off_popup_press_lost_release_done_and_reset_keep_capture_clean() -> std::io::Result<()> {
    let mut rig = Rig::new()?;
    let (r, c, p) = (rig.root_sid, rig.child_sid, rig.parent_sid);
    let (rid, cid) = (rig.root.popup_id, rig.child.popup_id);

    // 1. Chorded BTN_RIGHT while BTN_LEFT captures `root` stays on `root` (no premature
    //    OutsidePointerPress) and reconciles hover back.
    rig.send([
        Cmd::PtrEnter(r, 12.0, 14.0),
        Cmd::PtrButton(1, BTN_LEFT, true),
        Cmd::PtrEnter(p, 2.0, 2.0),
    ]);
    let _ = rig.drain(1);
    rig.send([Cmd::PtrButton(2, BTN_RIGHT, true)]);
    assert_eq!(
        rig.drain(1),
        vec![
            ptr_btn(rid, 2, PointerButton::Secondary, true, 12.0, 14.0),
            ptr_leave(rid)
        ]
    );

    // Releasing both buttons ends capture; a subsequent parent press emits OutsidePointerPress.
    rig.send([
        Cmd::PtrButton(3, BTN_RIGHT, false),
        Cmd::PtrButton(4, BTN_LEFT, false),
        Cmd::PtrButton(5, BTN_LEFT, true),
    ]);
    let after = rig.drain(1);
    assert!(after.contains(&ptr_btn(
        rid,
        3,
        PointerButton::Secondary,
        false,
        12.0,
        14.0
    )));
    assert!(after.contains(&ptr_btn(rid, 4, PointerButton::Primary, false, 12.0, 14.0)));
    assert_eq!(after.last(), Some(&WirePopupEvent::OutsidePointerPress));

    // 2. Lost release recovery: pressing the same BTN_LEFT again on `child` synthetically releases
    //    `root` and captures on `child`.
    rig.send([
        Cmd::PtrEnter(r, 10.0, 10.0),
        Cmd::PtrButton(6, BTN_LEFT, true),
        Cmd::PtrEnter(c, 3.0, 4.0),
    ]);
    let _ = rig.drain(1);
    rig.send([Cmd::PtrButton(7, BTN_LEFT, true)]);
    assert_eq!(
        rig.drain(1),
        vec![
            ptr_btn(rid, 0, PointerButton::Primary, false, 10.0, 10.0),
            ptr_leave(rid),
            ptr_enter(cid, 3.0, 4.0),
            ptr_btn(cid, 7, PointerButton::Primary, true, 3.0, 4.0),
        ]
    );

    // 3. `WirePopupPhase::Done` drops stale capture before routing a press on `parent`.
    rig.state.staged.insert(rig.child, staged_done());
    rig.send([
        Cmd::PtrEnter(p, 1.0, 1.0),
        Cmd::PtrButton(8, BTN_RIGHT, true),
    ]);
    assert_eq!(
        rig.drain(1),
        vec![ptr_leave(cid), WirePopupEvent::OutsidePointerPress]
    );
    rig.state.staged.remove(&rig.child);

    // 4. `Reset { emit_leave: true }` clears held capture (single or chorded) and emits
    //    `PointerCancel` — never a synthetic `PointerButton` release or duplicate `PointerLeave`.
    //    Idle hover without capture still emits `PointerLeave`.
    rig.send([
        Cmd::PtrEnter(r, 6.0, 7.0),
        Cmd::PtrButton(9, BTN_LEFT, true),
        Cmd::PtrButton(10, BTN_RIGHT, true),
    ]);
    let _ = rig.drain(1);
    apply_pointer_focus_event(
        &mut rig.state,
        3,
        PointerFocusEvent::Reset { emit_leave: true },
    );
    assert_eq!(rig.drain(1), vec![ptr_cancel(rid)]);
    assert_eq!(
        rig.state.seats[&3].input.pressed_buttons,
        SeatPressedButtons::None
    );
    rig.send([Cmd::PtrButton(11, BTN_LEFT, false)]);
    assert!(rig.drain(1).is_empty());
    rig.send([Cmd::PtrEnter(r, 6.0, 7.0)]);
    let _ = rig.drain(1);
    apply_pointer_focus_event(
        &mut rig.state,
        3,
        PointerFocusEvent::Reset { emit_leave: true },
    );
    assert_eq!(rig.drain(1), vec![ptr_leave(rid)]);

    // 5. `Reset { emit_leave: true }` after `Leave` (or while hovering `child` during capture on
    //    `root`) cancels `root`'s runtime capture (plus `PointerLeave` for hovered `child`).
    rig.send([
        Cmd::PtrEnter(r, 8.0, 9.0),
        Cmd::PtrButton(12, BTN_LEFT, true),
        Cmd::PtrLeave(r),
    ]);
    let _ = rig.drain(1);
    apply_pointer_focus_event(
        &mut rig.state,
        3,
        PointerFocusEvent::Reset { emit_leave: true },
    );
    assert_eq!(rig.drain(1), vec![ptr_cancel(rid)]);
    assert_eq!(
        rig.state.seats[&3].input.pressed_buttons,
        SeatPressedButtons::None
    );

    rig.send([
        Cmd::PtrEnter(r, 8.0, 9.0),
        Cmd::PtrButton(13, BTN_LEFT, true),
        Cmd::PtrEnter(c, 2.0, 3.0),
    ]);
    let _ = rig.drain(1);
    apply_pointer_focus_event(
        &mut rig.state,
        3,
        PointerFocusEvent::Reset { emit_leave: true },
    );
    assert_eq!(rig.drain(1), vec![ptr_cancel(rid), ptr_leave(cid)]);
    assert_eq!(
        rig.state.seats[&3].input.pressed_buttons,
        SeatPressedButtons::None
    );

    // 6. `PopupDestroyed` clears only that popup's capture; `Reset { emit_leave: false }` is silent.
    rig.send([
        Cmd::PtrEnter(r, 4.0, 4.0),
        Cmd::PtrButton(11, BTN_LEFT, true),
    ]);
    let _ = rig.drain(1);
    apply_pointer_focus_event(
        &mut rig.state,
        3,
        PointerFocusEvent::PopupDestroyed { key: rig.child },
    );
    assert_ne!(
        rig.state.seats[&3].input.pressed_buttons,
        SeatPressedButtons::None
    );
    apply_pointer_focus_event(
        &mut rig.state,
        3,
        PointerFocusEvent::Reset { emit_leave: false },
    );
    assert!(rig.drain(1).is_empty());
    assert_eq!(
        rig.state.seats[&3].input.pressed_buttons,
        SeatPressedButtons::None
    );
    Ok(())
}

#[test]
fn wire_modifiers_sync_before_keys_and_pointer_without_duplicates() -> std::io::Result<()> {
    let mut rig = Rig::new()?;
    let (r, c) = (rig.root_sid, rig.child_sid);
    let (rid, cid) = (rig.root.popup_id, rig.child.popup_id);

    // 1. `wl_keyboard.enter` carrying `KEY_LEFTSHIFT` syncs Shift before `wl_keyboard.modifiers`.
    rig.send([Cmd::KbdEnter(r, vec![KEY_LEFTSHIFT])]);
    let enter_evs = rig.drain(1);
    assert_eq!(enter_evs.len(), 2);
    assert_eq!(
        enter_evs[0],
        WirePopupEvent::KeyboardFocus {
            id: rid,
            focused: true
        }
    );
    assert!(matches!(
        enter_evs[1],
        WirePopupEvent::KeyboardModifiers { id, mods, .. } if id == rid && mods.shift
    ));

    // 2. Dual Shift stays active across ShiftLeft release; ShiftRight release clears ahead of key;
    //    trailing authoritative `wl_keyboard.modifiers(0)` is deduplicated.
    rig.send([
        Cmd::KbdKey(1, KEY_RIGHTSHIFT, 1),
        Cmd::KbdKey(2, KEY_LEFTSHIFT, 0),
        Cmd::KbdKey(3, KEY_RIGHTSHIFT, 0),
        Cmd::KbdMods(0),
    ]);
    let dual = rig.drain(1);
    let mod_evs: Vec<bool> = dual
        .iter()
        .filter_map(|e| match e {
            WirePopupEvent::KeyboardModifiers { mods, .. } => Some(mods.shift),
            _ => None,
        })
        .collect();
    assert_eq!(mod_evs, vec![false]);
    let key_shifts: Vec<(u32, bool)> = dual
        .iter()
        .filter_map(|e| match e {
            WirePopupEvent::KeyboardKey(k) => Some((k.serial, k.mods.shift)),
            _ => None,
        })
        .collect();
    assert_eq!(key_shifts, vec![(1, true), (2, true), (3, false)]);

    // 3. Unfocused `child` syncs modifiers before `PointerEnter` while keeping motion coalescing.
    rig.send([
        Cmd::KbdKey(4, KEY_LEFTSHIFT, 1),
        Cmd::PtrEnter(c, 1.0, 1.0),
        Cmd::PtrMotion(2.0, 2.0),
        Cmd::PtrMotion(5.0, 6.0),
    ]);
    let ptr_evs = rig.drain(1);
    let child_mod = ptr_evs
        .iter()
        .position(|e| matches!(e, WirePopupEvent::KeyboardModifiers { id, mods, .. } if *id == cid && mods.shift))
        .expect("child modifier sync");
    let child_enter = ptr_evs
        .iter()
        .position(|e| matches!(e, WirePopupEvent::PointerEnter { id, .. } if *id == cid))
        .expect("child enter");
    assert!(child_mod < child_enter);
    let child_motions: Vec<(f32, f32)> = ptr_evs
        .iter()
        .filter_map(|e| match *e {
            WirePopupEvent::PointerMotion { id, x, y } if id == cid => Some((x, y)),
            _ => None,
        })
        .collect();
    assert_eq!(child_motions, vec![(5.0, 6.0)]);

    // 4. Modifier change while `child` is hovered syncs ahead of the next `PointerMotion`.
    rig.send([Cmd::KbdMods(0), Cmd::PtrMotion(9.0, 9.0)]);
    let motion_sync = rig.drain(1);
    assert!(matches!(
        motion_sync.as_slice(),
        [
            WirePopupEvent::KeyboardModifiers { id: id1, mods: m1, .. },
            WirePopupEvent::KeyboardModifiers { id: id2, mods: m2, .. },
            WirePopupEvent::PointerMotion { id: id3, x, y },
        ] if *id1 == rid && *m1 == Mods::default()
            && *id2 == cid && *m2 == Mods::default()
            && *id3 == cid && *x == 9.0 && *y == 9.0
    ));

    // 5. Unconfirmed pending Shift clears on `KbdLeave` to `Outside`.
    rig.send([Cmd::KbdKey(5, KEY_LEFTSHIFT, 1), Cmd::KbdLeave(r)]);
    let _ = rig.drain(1);
    assert!(!rig.state.seats[&3].input.keymap.current_mods().0.shift);

    // 6. Empty `wl_keyboard.enter.keys` clears stale depressed Shift on handoff `root -> child`,
    //    while keeping Shift active when `KEY_LEFTSHIFT` is present in `enter.keys`.
    rig.send([Cmd::KbdEnter(r, Vec::new()), Cmd::KbdMods(1 << 0)]);
    let _ = rig.drain(1);
    rig.send([Cmd::KbdEnter(c, Vec::new())]);
    let handoff = rig.drain(1);
    assert_eq!(handoff.len(), 3);
    assert!(matches!(
        handoff[2],
        WirePopupEvent::KeyboardModifiers { id, mods, .. } if id == cid && !mods.shift
    ));
    rig.send([Cmd::KbdMods(1 << 0)]);
    let _ = rig.drain(1);
    rig.send([Cmd::KbdEnter(r, vec![KEY_LEFTSHIFT])]);
    let held_handoff = rig.drain(1);
    assert_eq!(held_handoff.len(), 3);
    assert!(matches!(
        held_handoff[2],
        WirePopupEvent::KeyboardModifiers { id, mods, .. } if id == rid && mods.shift
    ));
    Ok(())
}

#[test]
fn wire_dead_key_escape_cancels_and_dismisses_and_pointer_press_resets_compose()
-> std::io::Result<()> {
    let Some(km) = SeatKeymap::from_in_memory_for_test(MINIMAL_DEAD_KEYMAP, Some(MINIMAL_COMPOSE))
    else {
        return Ok(());
    };
    let mut rig = Rig::new()?;
    rig.state.seats.get_mut(&3).expect("seat").input.keymap = km;
    let r = rig.root_sid;

    rig.send([
        Cmd::KbdEnter(r, Vec::new()),
        Cmd::KbdKey(1, KEY_LEFTBRACE, 1),
        Cmd::KbdKey(2, KEY_ESC, 1),
        Cmd::KbdKey(3, KEY_ESC, 2),
        Cmd::KbdKey(4, KEY_ESC, 0),
        Cmd::KbdKey(5, KEY_A, 1),
    ]);
    let logicals: Vec<(u32, Option<Key>, Option<String>)> = rig
        .drain(1)
        .into_iter()
        .filter_map(|e| match e {
            WirePopupEvent::KeyboardKey(k) => {
                Some((k.serial, k.logical.as_ref().map(|l| l.key.clone()), k.text))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        logicals,
        vec![
            (1, None, None),
            (2, Some(Key::Escape), Some("\x1b".into())),
            (3, Some(Key::Escape), Some("\x1b".into())),
            (4, Some(Key::Escape), None),
            (5, Some(Key::Text("a".into())), Some("a".into())),
        ]
    );

    // Pointer press resets pending compose so `a` stays plain and Escape dismisses immediately.
    rig.send([
        Cmd::PtrEnter(r, 5.0, 5.0),
        Cmd::KbdKey(6, KEY_LEFTBRACE, 1),
        Cmd::PtrButton(7, BTN_LEFT, true),
        Cmd::KbdKey(8, KEY_A, 1),
        Cmd::KbdKey(9, KEY_LEFTBRACE, 1),
        Cmd::PtrButton(10, BTN_LEFT, false),
        Cmd::PtrButton(11, BTN_LEFT, true),
        Cmd::KbdKey(12, KEY_ESC, 1),
    ]);
    let keys: Vec<(u32, Option<PhysicalKeyCode>, Option<KeyEvent>)> = rig
        .drain(1)
        .into_iter()
        .filter_map(|e| match e {
            WirePopupEvent::KeyboardKey(k) => Some((k.serial, k.physical, k.logical)),
            _ => None,
        })
        .collect();
    assert_eq!(
        keys,
        vec![
            (6, Some(PhysicalKeyCode::BracketLeft), None),
            (
                8,
                Some(PhysicalKeyCode::KeyA),
                Some(KeyEvent::from(Key::Text("a".into())))
            ),
            (9, Some(PhysicalKeyCode::BracketLeft), None),
            (
                12,
                Some(PhysicalKeyCode::Escape),
                Some(KeyEvent::from(Key::Escape))
            ),
        ]
    );
    Ok(())
}

#[test]
fn destroying_unrelated_popup_preserves_other_seat_compose() -> std::io::Result<()> {
    let Some((km3, km4)) =
        SeatKeymap::from_in_memory_for_test(MINIMAL_DEAD_KEYMAP, Some(MINIMAL_COMPOSE)).zip(
            SeatKeymap::from_in_memory_for_test(MINIMAL_DEAD_KEYMAP, Some(MINIMAL_COMPOSE)),
        )
    else {
        return Ok(());
    };
    let mut rig = Rig::new()?;
    rig.state.seats.get_mut(&3).expect("seat 3").input.keymap = km3;
    let seat_proxy = rig.state.seats[&3].seat.clone();
    rig.state.seats.insert(
        4,
        SeatEntry {
            seat: seat_proxy,
            has_pointer: false,
            has_keyboard: true,
            pointer: None,
            keyboard: None,
            input: SeatInputState {
                keymap: km4,
                ..SeatInputState::default()
            },
        },
    );

    rig.send([Cmd::KbdEnter(rig.root_sid, Vec::new())]);
    apply_keyboard_focus_event(
        &mut rig.state,
        4,
        KeyboardFocusEvent::EnterPopup { key: rig.child },
    );
    let _ = rig.drain(1);

    // Start a dead-key sequence on both seat 3 (`root`) and seat 4 (`child`).
    rig.send([Cmd::KbdKey(1, KEY_LEFTBRACE, 1)]);
    assert_eq!(
        rig.state
            .seats
            .get_mut(&4)
            .expect("seat 4")
            .input
            .keymap
            .translate_key(KEY_LEFTBRACE, true, false)
            .logical,
        None
    );
    let _ = rig.drain(1);

    // Destroying `child` resets seat 4's focus/compose, leaving seat 3's composition intact.
    rig.state.clear_focus_for_popup(rig.child);
    assert_eq!(
        rig.state.seats[&4].input.keyboard_focus,
        SeatKeyboardFocus::Outside
    );
    assert_eq!(
        rig.state
            .seats
            .get_mut(&4)
            .expect("seat 4")
            .input
            .keymap
            .translate_key(KEY_A, true, false)
            .text
            .as_deref(),
        Some("a")
    );
    rig.send([Cmd::KbdKey(2, KEY_A, 1)]);
    let composed: Vec<Option<String>> = rig
        .drain(1)
        .into_iter()
        .filter_map(|e| match e {
            WirePopupEvent::KeyboardKey(k) if k.serial == 2 => Some(k.text),
            _ => None,
        })
        .collect();
    assert_eq!(composed, vec![Some("á".into())]);

    // Destroying `root` resets seat 3's composition once its own focused popup is destroyed.
    rig.send([Cmd::KbdKey(3, KEY_LEFTBRACE, 1)]);
    let _ = rig.drain(1);
    rig.state.clear_focus_for_popup(rig.root);
    assert_eq!(
        rig.state.seats[&3].input.keyboard_focus,
        SeatKeyboardFocus::Outside
    );
    assert_eq!(
        rig.state
            .seats
            .get_mut(&3)
            .expect("seat 3")
            .input
            .keymap
            .translate_key(KEY_A, true, false)
            .text
            .as_deref(),
        Some("a")
    );

    // Grab-routed focus also resets only when the routed popup itself is destroyed.
    apply_keyboard_focus_event(
        &mut rig.state,
        4,
        KeyboardFocusEvent::EnterNonPopup {
            surface: 99,
            routed: Some(rig.root),
        },
    );
    let _ = rig
        .state
        .seats
        .get_mut(&4)
        .expect("seat 4")
        .input
        .keymap
        .translate_key(KEY_LEFTBRACE, true, false);
    apply_keyboard_focus_event(
        &mut rig.state,
        4,
        KeyboardFocusEvent::PopupDestroyed(rig.child),
    );
    assert_eq!(
        rig.state
            .seats
            .get_mut(&4)
            .expect("seat 4")
            .input
            .keymap
            .translate_key(KEY_A, true, false)
            .text
            .as_deref(),
        Some("á")
    );
    let _ = rig
        .state
        .seats
        .get_mut(&4)
        .expect("seat 4")
        .input
        .keymap
        .translate_key(KEY_LEFTBRACE, true, false);
    apply_keyboard_focus_event(
        &mut rig.state,
        4,
        KeyboardFocusEvent::PopupDestroyed(rig.root),
    );
    assert_eq!(
        rig.state
            .seats
            .get_mut(&4)
            .expect("seat 4")
            .input
            .keymap
            .translate_key(KEY_A, true, false)
            .text
            .as_deref(),
        Some("a")
    );

    rig.state.seats.remove(&4);
    Ok(())
}

//! Unit and safe Unix-socket-pair wire tests for `#7997` Hyprland grabbing popup keyboard
//! routing, KWin same-batch `leave(parent) -> enter(popup)` zero-blur hold, nested grabbing
//! submenu handoff (`P1 -> P2 -> P1`), and two-stage parent key / IME suppression.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rune_core::linux_wayland::globals::registry_queue_init;
use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
use rune_core::linux_wayland::protocol::wl_keyboard;
use rune_core::linux_wayland::protocol::wl_seat;
use rune_core::linux_wayland::{Connection, Proxy};
use winit::event::{DeviceId, ElementState, Ime, KeyEvent as WinitKeyEvent, WindowEvent};
use winit::keyboard::{Key as WinitKey, KeyCode, KeyLocation, NativeKey, PhysicalKey};

use super::dispatch::QueueState;
use super::input::{
    KeyboardFocusEffect, KeyboardFocusEvent, ParentKeySuppressor, SeatKeyboardFocus,
    step_keyboard_focus,
};
use super::types::{
    GrabEntry, StagedConfigure, StagedGeometry, WirePopupEvent, WirePopupKey, WirePopupPhase,
    WireScaleState,
};
use super::{classify_parent_event, consume_parent_event_on_state};
use crate::platform::layer_shell_machine::frame_callback;
use crate::platform::wayland::wire_test_support::{
    push_str, push_u32, send_done, send_msg, u32_at,
};
use crate::popup::PopupId;
use crate::{Key, PhysicalKeyCode};

const KEY_ESC: u32 = 1;
const KEY_DOWN: u32 = 108;
const KEY_A: u32 = 30;

fn key_id(host_id: u64, popup_id: u64) -> WirePopupKey {
    WirePopupKey {
        host_id,
        popup_id: PopupId::from_raw(popup_id),
    }
}

fn winit_key_event(code: KeyCode, pressed: bool, repeat: bool) -> WindowEvent {
    WindowEvent::KeyboardInput {
        device_id: DeviceId::dummy(),
        event: WinitKeyEvent {
            physical_key: PhysicalKey::Code(code),
            logical_key: WinitKey::Unidentified(NativeKey::Unidentified),
            text: None,
            location: KeyLocation::Standard,
            state: if pressed {
                ElementState::Pressed
            } else {
                ElementState::Released
            },
            repeat,
            text_with_all_modifiers: None,
            key_without_modifiers: WinitKey::Unidentified(NativeKey::Unidentified),
        },
        is_synthetic: false,
    }
}

fn eval_parent_event(state: &mut QueueState, surface_id: u32, event: &WindowEvent) -> bool {
    let Some(kind) = classify_parent_event(event) else {
        return false;
    };
    consume_parent_event_on_state(state, surface_id, kind)
}

fn staged_mapped(
    parent_popup: Option<PopupId>,
    root_surface_id: Option<u32>,
    grab_seat: Option<u32>,
) -> StagedConfigure {
    StagedConfigure {
        parent_popup,
        parent_geometry: None,
        root_surface_id,
        grab_seat,
        requested_width: 160,
        requested_height: 120,
        shadow_insets: 0,
        phase: WirePopupPhase::Mapped {
            width: 160,
            height: 120,
        },
        pending: StagedGeometry::None,
        scale_state: WireScaleState::Integer {
            sent_buffer_scale: Some(1),
        },
        frame_state: frame_callback::State::default(),
    }
}

#[test]
fn keyboard_focus_kwin_same_batch_leave_parent_enter_popup_avoids_spurious_blur() {
    let p1 = key_id(1, 1);
    let mut focus = SeatKeyboardFocus::Outside;

    // 1. Compositor initially entered parent surface 10 while P1 holds the grab.
    let e1: Vec<_> = step_keyboard_focus(
        &mut focus,
        KeyboardFocusEvent::EnterNonPopup {
            surface: 10,
            routed: Some(p1),
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        e1,
        vec![KeyboardFocusEffect::Focus {
            key: p1,
            focused: true,
        }]
    );
    assert_eq!(
        focus,
        SeatKeyboardFocus::OnNonPopup {
            surface: 10,
            routed: Some(p1),
        }
    );

    // 2. KWin sends leave(parent=10) followed in the same batch by enter(P1): zero spurious blur!
    let e2: Vec<_> = step_keyboard_focus(
        &mut focus,
        KeyboardFocusEvent::LeaveNonPopup { surface: 10 },
    )
    .into_iter()
    .collect();
    assert!(e2.is_empty());
    assert_eq!(
        focus,
        SeatKeyboardFocus::PendingNonPopupLeave {
            surface: 10,
            routed: p1,
        }
    );
    let e3: Vec<_> =
        step_keyboard_focus(&mut focus, KeyboardFocusEvent::EnterPopup { key: p1 })
            .into_iter()
            .collect();
    assert!(e3.is_empty(), "same-batch enter(P1) must emit zero blur or duplicate focus");
    assert_eq!(focus, SeatKeyboardFocus::OnPopup { key: p1 });
}

#[test]
fn keyboard_focus_pending_leave_flushes_to_outside_when_no_popup_enter_follows() {
    let p1 = key_id(1, 1);
    let mut focus = SeatKeyboardFocus::OnNonPopup {
        surface: 10,
        routed: Some(p1),
    };
    assert!(
        step_keyboard_focus(&mut focus, KeyboardFocusEvent::LeaveNonPopup { surface: 10 })
            .is_empty()
    );
    assert_eq!(focus.active_popup(), None);

    let flushed: Vec<_> = step_keyboard_focus(&mut focus, KeyboardFocusEvent::FlushPendingLeave)
        .into_iter()
        .collect();
    assert_eq!(
        flushed,
        vec![KeyboardFocusEffect::Focus {
            key: p1,
            focused: false,
        }]
    );
    assert_eq!(focus, SeatKeyboardFocus::Outside);
}

#[test]
fn keyboard_focus_nested_grab_handoff_preserves_parent_surface_across_destroy() {
    let p1 = key_id(1, 1);
    let p2 = key_id(1, 2);
    let mut focus = SeatKeyboardFocus::OnNonPopup {
        surface: 10,
        routed: Some(p1),
    };

    // P2 opens on top of P1 -> ReconcileGrab blurs P1 and focuses P2.
    let to_p2: Vec<_> = step_keyboard_focus(
        &mut focus,
        KeyboardFocusEvent::ReconcileGrab { routed: Some(p2) },
    )
    .into_iter()
    .collect();
    assert_eq!(
        to_p2,
        vec![
            KeyboardFocusEffect::Focus {
                key: p1,
                focused: false,
            },
            KeyboardFocusEffect::Focus {
                key: p2,
                focused: true,
            },
        ]
    );
    assert_eq!(
        focus,
        SeatKeyboardFocus::OnNonPopup {
            surface: 10,
            routed: Some(p2),
        }
    );

    // P2 is destroyed: PopupDestroyed MUST preserve surface 10 so ReconcileGrab restores P1!
    assert!(step_keyboard_focus(&mut focus, KeyboardFocusEvent::PopupDestroyed(p2)).is_empty());
    assert_eq!(
        focus,
        SeatKeyboardFocus::OnNonPopup {
            surface: 10,
            routed: None,
        }
    );
    let back_to_p1: Vec<_> = step_keyboard_focus(
        &mut focus,
        KeyboardFocusEvent::ReconcileGrab { routed: Some(p1) },
    )
    .into_iter()
    .collect();
    assert_eq!(
        back_to_p1,
        vec![KeyboardFocusEffect::Focus {
            key: p1,
            focused: true,
        }]
    );
    assert_eq!(
        focus,
        SeatKeyboardFocus::OnNonPopup {
            surface: 10,
            routed: Some(p1),
        }
    );
}

#[test]
fn parent_key_suppressor_handles_press_repeat_post_dismiss_release_and_focus_clear() {
    let mut sup = ParentKeySuppressor::default();
    assert!(!sup.has_active());

    // Key held before popup opened is NEVER suppressed on client-side repeat OR release while
    // popup is routed (otherwise the key would stick down on the parent window).
    assert!(!sup.consume_parent_key(10, Some(KEY_A), true, true, true));
    assert!(!sup.has_active());
    assert!(!sup.consume_parent_key(10, Some(KEY_A), false, false, true));

    // Stage 1: wire routed Escape press; popup immediately closes (all_focused_routed = false).
    sup.note_routed_press(10, KEY_ESC);
    assert!(sup.has_active());
    // Stage 2: parent receives press, client-side repeat, then post-dismiss release — all suppressed!
    assert!(sup.consume_parent_key(10, Some(KEY_ESC), true, false, false));
    assert!(sup.consume_parent_key(10, Some(KEY_ESC), true, true, false));
    assert!(sup.consume_parent_key(10, Some(KEY_ESC), false, false, false));
    assert!(!sup.has_active());
    // Next Escape press reaches parent normally.
    assert!(!sup.consume_parent_key(10, Some(KEY_ESC), true, false, false));

    // Ordering B (parent press arrives slightly ahead of wire press while routed): delayed wire
    // press must NOT create a phantom second suppression after release.
    assert!(sup.consume_parent_key(10, Some(KEY_DOWN), true, false, true));
    sup.note_routed_press(10, KEY_DOWN);
    assert!(sup.consume_parent_key(10, Some(KEY_DOWN), false, false, true));
    assert!(!sup.has_active());
    assert!(!sup.consume_parent_key(10, Some(KEY_DOWN), true, false, false));

    // Clear on Focused(false) removes only that surface's entries, leaving other surfaces intact.
    sup.note_routed_press(10, KEY_ESC);
    sup.note_routed_press(20, KEY_DOWN);
    sup.clear_surface(10);
    assert!(!sup.consume_parent_key(10, Some(KEY_ESC), false, false, false));
    assert!(sup.consume_parent_key(20, Some(KEY_DOWN), false, false, false));
    assert!(!sup.has_active());
}

enum KbdCmd {
    Enter { kbd: u32, serial: u32, surface: u32 },
    Leave { kbd: u32, serial: u32, surface: u32 },
    Modifiers { kbd: u32, depressed: u32 },
    Key { kbd: u32, serial: u32, key: u32, state: u32 },
}

struct TwoSeatServer {
    kbd_rx: mpsc::Receiver<(u32, u32)>,
    cmd_tx: Option<mpsc::Sender<KbdCmd>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TwoSeatServer {
    fn send(&self, cmd: KbdCmd) {
        if let Some(tx) = &self.cmd_tx {
            tx.send(cmd).ok();
        }
    }
}

impl Drop for TwoSeatServer {
    fn drop(&mut self) {
        self.cmd_tx.take();
        if let Some(h) = self.handle.take() {
            drop(h.join());
        }
    }
}

fn send_kbd_cmd(server: &mut UnixStream, cmd: KbdCmd) {
    let mut p = Vec::new();
    match cmd {
        KbdCmd::Enter {
            kbd,
            serial,
            surface,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, surface);
            push_u32(&mut p, 0);
            send_msg(server, kbd, wl_keyboard::EVT_ENTER_OPCODE, &p).ok();
        }
        KbdCmd::Leave {
            kbd,
            serial,
            surface,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, surface);
            send_msg(server, kbd, wl_keyboard::EVT_LEAVE_OPCODE, &p).ok();
        }
        KbdCmd::Modifiers { kbd, depressed } => {
            push_u32(&mut p, 1);
            push_u32(&mut p, depressed);
            push_u32(&mut p, 0);
            push_u32(&mut p, 0);
            push_u32(&mut p, 0);
            send_msg(server, kbd, wl_keyboard::EVT_MODIFIERS_OPCODE, &p).ok();
        }
        KbdCmd::Key {
            kbd,
            serial,
            key,
            state,
        } => {
            push_u32(&mut p, serial);
            push_u32(&mut p, 10);
            push_u32(&mut p, key);
            push_u32(&mut p, state);
            send_msg(server, kbd, wl_keyboard::EVT_KEY_OPCODE, &p).ok();
        }
    }
}

fn spawn_two_seat_server(mut server: UnixStream) -> TwoSeatServer {
    let (kbd_tx, kbd_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<KbdCmd>();
    let handle = thread::spawn(move || {
        server
            .set_read_timeout(Some(Duration::from_millis(5)))
            .expect("timeout");
        let mut seat_by_obj = std::collections::HashMap::<u32, u32>::new();
        let mut hdr = [0u8; 8];
        loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                send_kbd_cmd(&mut server, cmd);
            }
            match server.read_exact(&mut hdr) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(_) => break,
            }
            let sender = u32_at(&hdr, 0);
            let word = u32_at(&hdr, 4);
            let op = (word & 0xffff) as u16;
            let len = (word >> 16) as usize;
            let mut body = vec![0u8; len.saturating_sub(8)];
            if !body.is_empty() && server.read_exact(&mut body).is_err() {
                break;
            }
            if sender == 1 && op == 0 {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    send_kbd_cmd(&mut server, cmd);
                }
                let cb = u32_at(&body, 0);
                send_done(&mut server, cb, 0).ok();
            } else if sender == 1 && op == 1 {
                let reg = u32_at(&body, 0);
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 6u32),
                    (3, "wl_seat", 8),
                    (4, "wl_seat", 8),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg, 0, &p).ok();
                }
            } else if sender != 1 && op == 0 && body.len() >= 16 {
                let name = u32_at(&body, 0);
                let slen = u32_at(&body, 4) as usize;
                let pad = (slen + 3) & !3;
                let new_id = u32_at(&body, 8 + pad + 4);
                if name == 3 || name == 4 {
                    seat_by_obj.insert(new_id, name);
                    let mut p = Vec::new();
                    push_u32(&mut p, 2); // Keyboard only
                    send_msg(&mut server, new_id, wl_seat::EVT_CAPABILITIES_OPCODE, &p).ok();
                }
            } else if let Some(&seat_name) = seat_by_obj.get(&sender)
                && op == wl_seat::REQ_GET_KEYBOARD_OPCODE
            {
                let kbd_id = u32_at(&body, 0);
                kbd_tx.send((seat_name, kbd_id)).ok();
            }
        }
    });
    TwoSeatServer {
        kbd_rx,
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
fn wire_hyprland_grab_routing_nested_handoff_ime_suppression_and_seat_isolation()
-> std::io::Result<()> {
    let (client, server_sock) = UnixStream::pair()?;
    let server = spawn_two_seat_server(server_sock);
    let conn = Connection::from_socket(client).expect("socket");
    let (globals, mut queue) = registry_queue_init::<QueueState>(&conn).expect("globals");
    let qh = queue.handle();
    let compositor = globals
        .bind::<WlCompositor, _, _>(&qh, 1..=6, ())
        .expect("compositor");

    let mut state = QueueState::new();
    state.bind_seat(globals.registry(), &qh, 3, 8);
    state.bind_seat(globals.registry(), &qh, 4, 8);
    queue.roundtrip(&mut state).expect("seat caps");

    let p1 = key_id(1, 1);
    let p2 = key_id(1, 2);
    let parent_wl = compositor.create_surface(&qh, key_id(99, 1));
    let other_toplevel_wl = compositor.create_surface(&qh, key_id(99, 2));
    let p1_wl = compositor.create_surface(&qh, p1);
    let p2_wl = compositor.create_surface(&qh, p2);
    let parent_sid = parent_wl.id().protocol_id();
    let other_sid = other_toplevel_wl.id().protocol_id();
    state.surface_to_popup.insert(p1_wl.id().protocol_id(), p1);
    state.surface_to_popup.insert(p2_wl.id().protocol_id(), p2);
    state
        .staged
        .insert(p1, staged_mapped(None, Some(parent_sid), Some(3)));
    state
        .staged
        .insert(p2, staged_mapped(Some(p1.popup_id), Some(parent_sid), Some(3)));
    state.grab_stack.push(GrabEntry {
        key: p1,
        seat: 3,
        root_surface_id: Some(parent_sid),
    });

    state.sync_seat_input(&conn, &qh, true);
    queue.roundtrip(&mut state).expect("bind keyboards");
    let mut kbd3 = 0u32;
    let mut kbd4 = 0u32;
    for (seat, kbd) in server.kbd_rx.try_iter() {
        if seat == 3 {
            kbd3 = kbd;
        } else if seat == 4 {
            kbd4 = kbd;
        }
    }
    assert!(kbd3 != 0 && kbd4 != 0);

    // 1. Hyprland keeps keyboard focus on parent_sid on seat 3; Shift + ArrowDown route to P1.
    server.send(KbdCmd::Enter {
        kbd: kbd3,
        serial: 1,
        surface: parent_sid,
    });
    server.send(KbdCmd::Modifiers {
        kbd: kbd3,
        depressed: 1, // Shift
    });
    server.send(KbdCmd::Key {
        kbd: kbd3,
        serial: 2,
        key: KEY_DOWN,
        state: 1, // Pressed
    });
    queue.roundtrip(&mut state).expect("hyprland route");
    let evs = drain_host(&mut state, 1);
    assert!(evs.contains(&WirePopupEvent::KeyboardFocus {
        id: p1.popup_id,
        focused: true,
    }));
    assert!(evs.iter().any(|e| matches!(
        e,
        WirePopupEvent::KeyboardModifiers { id, mods, .. } if *id == p1.popup_id && mods.shift
    )));
    assert!(evs.iter().any(|e| matches!(
        e,
        WirePopupEvent::KeyboardKey(k)
            if k.id == p1.popup_id && k.physical == Some(PhysicalKeyCode::ArrowDown) && k.pressed
    )));

    // Pre-grab held key (KeyA) was NOT suppressed on press, so its client-side repeat and final
    // release MUST pass through to the parent window untouched while ArrowDown IS suppressed.
    assert!(!eval_parent_event(
        &mut state,
        parent_sid,
        &winit_key_event(KeyCode::KeyA, true, true)
    ));
    assert!(!eval_parent_event(
        &mut state,
        parent_sid,
        &winit_key_event(KeyCode::KeyA, false, false)
    ));

    // Parent window suppresses routed ArrowDown press, repeat, and IME Preedit/Commit;
    // other toplevel (other_sid) is completely untouched!
    assert!(eval_parent_event(
        &mut state,
        parent_sid,
        &winit_key_event(KeyCode::ArrowDown, true, false)
    ));
    assert!(eval_parent_event(
        &mut state,
        parent_sid,
        &winit_key_event(KeyCode::ArrowDown, true, true)
    ));
    assert!(eval_parent_event(
        &mut state,
        parent_sid,
        &WindowEvent::Ime(Ime::Preedit("a".into(), Some((0, 1))))
    ));
    assert!(eval_parent_event(
        &mut state,
        parent_sid,
        &WindowEvent::Ime(Ime::Commit("a".into()))
    ));
    assert!(!eval_parent_event(
        &mut state,
        parent_sid,
        &WindowEvent::Ime(Ime::Enabled)
    ));
    assert!(!eval_parent_event(
        &mut state,
        other_sid,
        &winit_key_event(KeyCode::KeyA, true, false)
    ));
    assert!(!eval_parent_event(
        &mut state,
        other_sid,
        &WindowEvent::Ime(Ime::Commit("x".into()))
    ));

    // 2. Nested grabbing submenu P2 opens -> P1 blurs, P2 focuses AND receives synced Shift mods!
    state.grab_stack.push(GrabEntry {
        key: p2,
        seat: 3,
        root_surface_id: Some(parent_sid),
    });
    state.reconcile_seat_grab_routing(3);
    let handoff_to_p2 = drain_host(&mut state, 1);
    assert_eq!(handoff_to_p2.len(), 3);
    assert_eq!(
        handoff_to_p2[0],
        WirePopupEvent::KeyboardFocus {
            id: p1.popup_id,
            focused: false,
        }
    );
    assert_eq!(
        handoff_to_p2[1],
        WirePopupEvent::KeyboardFocus {
            id: p2.popup_id,
            focused: true,
        }
    );
    assert!(matches!(
        handoff_to_p2[2],
        WirePopupEvent::KeyboardModifiers { id, mods, .. } if id == p2.popup_id && mods.shift
    ));

    // 3. Ungrabbed seat 4 enters parent_sid: seat 4 keys MUST NOT route to P2 or be swallowed.
    server.send(KbdCmd::Enter {
        kbd: kbd4,
        serial: 10,
        surface: parent_sid,
    });
    server.send(KbdCmd::Key {
        kbd: kbd4,
        serial: 11,
        key: KEY_A,
        state: 1,
    });
    queue.roundtrip(&mut state).expect("ungrabbed seat");
    assert!(drain_host(&mut state, 1).is_empty());
    assert!(
        !eval_parent_event(&mut state, parent_sid, &winit_key_event(KeyCode::KeyA, true, false)),
        "ungrabbed second seat key press must not be swallowed by seat 3 grab"
    );
    server.send(KbdCmd::Leave {
        kbd: kbd4,
        serial: 12,
        surface: parent_sid,
    });
    queue.roundtrip(&mut state).expect("seat 4 leave");

    // 4. P2 closes -> focus + synced modifiers cleanly return to P1!
    let _ = state.remove_grab_entry(p2);
    state.clear_focus_for_popup(p2);
    state.reconcile_seat_grab_routing(3);
    let back = drain_host(&mut state, 1);
    assert!(back.contains(&WirePopupEvent::KeyboardFocus {
        id: p1.popup_id,
        focused: true,
    }));
    assert!(back.iter().any(|e| matches!(
        e,
        WirePopupEvent::KeyboardModifiers { id, mods, .. } if *id == p1.popup_id && mods.shift
    )));

    // 5. Post-dismiss Escape press on wire -> P1 closes -> parent still suppresses Escape press &
    //    release and ArrowDown release cleanly, then Focused(false) clears any remainder!
    server.send(KbdCmd::Key {
        kbd: kbd3,
        serial: 20,
        key: KEY_ESC,
        state: 1,
    });
    queue.roundtrip(&mut state).expect("esc press");
    let esc_evs = drain_host(&mut state, 1);
    assert!(esc_evs.iter().any(|e| matches!(
        e,
        WirePopupEvent::KeyboardKey(k)
            if k.id == p1.popup_id && matches!(k.logical.as_ref().map(|l| &l.key), Some(Key::Escape))
    )));
    let _ = state.remove_grab_entry(p1);
    state.clear_focus_for_popup(p1);
    state.reconcile_seat_grab_routing(3);
    assert!(eval_parent_event(
        &mut state,
        parent_sid,
        &winit_key_event(KeyCode::Escape, true, false)
    ));
    assert!(eval_parent_event(
        &mut state,
        parent_sid,
        &winit_key_event(KeyCode::Escape, false, false)
    ));
    assert!(eval_parent_event(
        &mut state,
        parent_sid,
        &winit_key_event(KeyCode::ArrowDown, false, false)
    ));
    assert!(!state.key_suppressor.has_active());

    // 6. KWin post-leave key/modifiers flush PendingNonPopupLeave before handling key.
    state.grab_stack.push(GrabEntry {
        key: p1,
        seat: 3,
        root_surface_id: Some(parent_sid),
    });
    state.reconcile_seat_grab_routing(3);
    let _ = drain_host(&mut state, 1);
    server.send(KbdCmd::Leave {
        kbd: kbd3,
        serial: 30,
        surface: parent_sid,
    });
    server.send(KbdCmd::Key {
        kbd: kbd3,
        serial: 31,
        key: KEY_A,
        state: 1,
    });
    queue.roundtrip(&mut state).expect("post-leave key");
    let post_leave = drain_host(&mut state, 1);
    assert_eq!(
        post_leave,
        vec![WirePopupEvent::KeyboardFocus {
            id: p1.popup_id,
            focused: false,
        }]
    );
    Ok(())
}

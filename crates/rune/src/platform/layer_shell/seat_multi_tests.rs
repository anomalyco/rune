use std::io::Write;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::time::Duration;

use rune_wayland::{Connection, Proxy};
use winit::platform::wayland::{
    WaylandSerialEvent, clear_test_serial_display, latest_input_serial, record_test_serial_event,
};
use winit::raw_window_handle::{WaylandDisplayHandle, WaylandWindowHandle};

use super::seat_tests::{
    MINIMAL_KEYMAP, WireOp, display_of, pump_until, send_keymap, spawn_seat_compositor,
    test_placement,
};
use super::{Input, LayerSurface, Over, repeat, touch, xkb};
use crate::platform::wayland::wire_test_support::{host_read_once, push_u32, send_msg};
use crate::{KeyPolicy, OutsideArea, OverlayInput, OverlayOptions};

fn append_wire_msg(out: &mut Vec<u8>, sender_id: u32, opcode: u16, words: &[u32]) {
    let total = 8 + words.len() * 4;
    push_u32(out, sender_id);
    push_u32(out, ((total as u32) << 16) | u32::from(opcode));
    for &w in words {
        push_u32(out, w);
    }
}

const AZERTY_KEYMAP: &str = r#"xkb_keymap {
    xkb_keycodes "test" { minimum = 8; maximum = 255; <LFSH> = 50; <AD01> = 24; };
    xkb_types "test" {
        type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
        type "ALPHABETIC" {
            modifiers = Shift;
            map[Shift] = Level2;
            level_name[Level1] = "Base";
            level_name[Level2] = "Caps";
        };
    };
    xkb_compat "test" {};
    xkb_symbols "test" {
        key <LFSH> { [ Shift_L ] };
        key <AD01> { type = "ALPHABETIC", [ a, A ] };
        modifier_map Shift { <LFSH> };
    };
};"#;

#[test]
fn peer_shortcuts_inhibit_poll_does_not_lose_seat_wakeup() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (counts, srv) = spawn_seat_compositor(server, vec![(3, 7)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::None, ..Default::default() };

    let mut overlay = LayerSurface::new(display, "wake", test_placement(), true, &opts, None, false).expect("overlay");
    pump_until(&host, &mut [&mut overlay], |ss| ss[0].is_configured() && ss[0].pointer_id().is_some());
    let ptr_id = overlay.pointer_id().unwrap();
    let surf_id = overlay.surface.id().protocol_id();

    let dummy_surface = overlay.globals.compositor().create_surface(&overlay.queue.handle(), ());
    let wl_display = WaylandDisplayHandle::new(NonNull::new(host.display().id().as_ptr().cast()).unwrap());
    let wl_window = WaylandWindowHandle::new(NonNull::new(dummy_surface.id().as_ptr().cast()).unwrap());
    let (mut guard, _) = rune_host::platform::shortcuts_inhibit::wayland::WaylandGuard::acquire_raw(
        wl_display,
        wl_window,
    )
    .expect("acquire WaylandGuard");
    assert_eq!(counts.wait_for(|c| c.ops.contains(&WireOp::CreateInhibitor)).binds.get("wl_seat").copied(), Some(1));

    let mut enter = Vec::new();
    append_wire_msg(&mut enter, ptr_id, 0, &[1, surf_id, 5 << 8, 5 << 8]);
    tx.write_all(&enter)?;
    host_read_once(&host);
    drop(overlay.dispatch());
    assert!(!overlay.has_pending_events());

    // Queue pointer motion into the shared C queue, then poll WaylandGuard FIRST so the peer
    // queue drains the shared C queue into SeatRouter's Rust queue.
    let mut motion = Vec::new();
    append_wire_msg(&mut motion, ptr_id, 2, &[10, 77 << 8, 88 << 8]);
    tx.write_all(&motion)?;
    host_read_once(&host);
    assert!(guard.poll().is_ok());

    assert!(overlay.queue.prepare_read().is_some(), "peer poll drained the shared C queue");
    assert!(overlay.has_pending_events(), "overlay must stay wakeable after peer poll drained seat queue");
    let got = overlay.dispatch().input;
    assert!(
        got.iter().any(|e| matches!(e, Input::Move(x, y) if (*x - 77.0).abs() < 1e-3 && (*y - 88.0).abs() < 1e-3)),
        "expected Move(77, 88) after peer poll, got {} events",
        got.len()
    );
    assert!(!overlay.has_pending_events());

    drop(guard);
    dummy_surface.destroy();
    drop(overlay);
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn drop_with_live_catcher_inhibitor_and_ime_preserves_wire_order() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (counts, srv) = spawn_seat_compositor(server, vec![(3, 7)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions {
        input: OverlayInput::None,
        keys: KeyPolicy::Exclusive,
        inhibit_shortcuts: true,
        ..Default::default()
    };

    let mut layer = LayerSurface::new(display, "order", test_placement(), false, &opts, Some(14), true)
        .expect("layer");
    pump_until(&host, &mut [&mut layer], |ss| {
        ss[0].is_configured()
            && ss[0].keyboard_id().is_some()
            && ss[0].globals.seat_device_ids(3).and_then(|d| d.text_input).is_some()
    });
    layer.configure_outside("order-catcher".into(), Some(OutsideArea { holes: vec![], bands: [0.0; 4] }));
    counts.wait_for(|c| c.layer_surfaces >= 2 && c.get_pointer >= 1);
    host_read_once(&host);
    drop(layer.dispatch());
    counts.wait_for(|c| c.surface_attaches >= 1);
    let ti_id = layer.globals.seat_device_ids(3).unwrap().text_input.unwrap();
    let surf_id = layer.surface.id().protocol_id();

    send_msg(&mut tx, ti_id, 0, &surf_id.to_ne_bytes())?; // zwp_text_input_v3.enter
    host_read_once(&host);
    drop(layer.dispatch());
    drop(layer.sync_ime(rune_host::input::host_events::ImeStep {
        cancel: false,
        set_allowed: Some(true),
        set_purpose: None,
        cursor_area: None,
    }));
    let pre = counts.wait_for(|c| {
        c.ops.contains(&WireOp::CreateInhibitor)
            && c.ops.contains(&WireOp::TextInputEnable)
            && c.ops.contains(&WireOp::TextInputCommit)
    });
    let pre_len = pre.ops.len();

    drop(layer);
    let post = counts.wait_for(|c| c.ops.contains(&WireOp::ReleaseSeat));
    let tail = &post.ops[pre_len..];
    let pos = |op: WireOp| tail.iter().position(|&x| x == op).unwrap_or_else(|| panic!("missing {op:?} in {tail:?}"));
    let destroy_inh = pos(WireOp::DestroyInhibitor);
    let ti_disable = pos(WireOp::TextInputDisable);
    let ti_commit = tail[ti_disable + 1..]
        .iter()
        .position(|&x| x == WireOp::TextInputCommit)
        .map(|i| ti_disable + 1 + i)
        .unwrap_or_else(|| panic!("missing TextInputCommit after disable in {tail:?}"));
    let ti_destroy = pos(WireOp::TextInputDestroy);
    let release_kbd = pos(WireOp::ReleaseKeyboard);
    let release_seat = pos(WireOp::ReleaseSeat);

    assert!(destroy_inh < ti_disable, "DestroyInhibitor before TextInputDisable: {tail:?}");
    assert!(ti_disable < ti_commit, "TextInputDisable before TextInputCommit: {tail:?}");
    assert!(ti_commit < ti_destroy, "TextInputCommit before TextInputDestroy: {tail:?}");
    assert!(ti_commit < release_kbd, "TextInputCommit before ReleaseKeyboard: {tail:?}");
    assert!(ti_destroy < release_seat && release_kbd < release_seat, "ReleaseSeat last: {tail:?}");

    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn removed_seat_ignores_same_read_queued_enter_and_serial() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (counts, srv) = spawn_seat_compositor(server, vec![(3, 3)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let display_ptr = host.display().id().as_ptr() as usize;
    record_test_serial_event(display_ptr, WaylandSerialEvent::SeatAdded { seat: 3 });

    let opts = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::OnDemand, ..Default::default() };
    let mut layer = LayerSurface::new(display, "stale", test_placement(), true, &opts, None, false).expect("layer");
    pump_until(&host, &mut [&mut layer], |ss| {
        ss[0].is_configured() && ss[0].pointer_id().is_some() && ss[0].keyboard_id().is_some()
    });
    let reg_id = counts.wait_for(|c| c.registry_id != 0).registry_id;
    let ptr_id = layer.pointer_id().unwrap();
    let kbd_id = layer.keyboard_id().unwrap();
    let surf_id = layer.surface.id().protocol_id();

    let mut init = Vec::new();
    append_wire_msg(&mut init, kbd_id, 1, &[10, surf_id, 0]);
    append_wire_msg(&mut init, kbd_id, 3, &[11, 100, 16, 1]);
    tx.write_all(&init)?;
    host_read_once(&host);
    drop(layer.dispatch());
    assert!(layer.has_keyboard_focus());
    assert_eq!(latest_input_serial(display_ptr).map(|s| s.serial), Some(11));

    // Send global_remove(3) followed immediately by enter/key/button on seat 3 in one flush.
    let mut burst = Vec::new();
    append_wire_msg(&mut burst, reg_id, 1, &[3]);
    append_wire_msg(&mut burst, kbd_id, 1, &[20, surf_id, 0]);
    append_wire_msg(&mut burst, kbd_id, 3, &[21, 110, 16, 1]);
    append_wire_msg(&mut burst, ptr_id, 0, &[22, surf_id, 5 << 8, 5 << 8]);
    append_wire_msg(&mut burst, ptr_id, 3, &[23, 120, 0x110, 1]);
    tx.write_all(&burst)?;
    host_read_once(&host);
    drop(layer.dispatch());

    assert!(!layer.has_keyboard_focus(), "removed seat must not regain keyboard focus");
    assert!(layer.state.keyboard_seat.is_none());
    assert_eq!(layer.state.over, Over::Outside);
    assert!(layer.state.pointer_seat.is_none());
    assert_eq!(latest_input_serial(display_ptr), None, "removed seat must not recreate serial entry");

    clear_test_serial_display(display_ptr);
    drop(layer);
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn multiseat_touch_cancel_and_remove_preserve_surviving_seat_finger_zero() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (counts, srv) = spawn_seat_compositor(server, vec![(3, 4), (4, 4)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::None, ..Default::default() };

    let mut layer = LayerSurface::new(display, "touch", test_placement(), true, &opts, None, false).expect("layer");
    pump_until(&host, &mut [&mut layer], |ss| {
        ss[0].is_configured()
            && ss[0].globals.seat_device_ids(3).and_then(|d| d.touch).is_some()
            && ss[0].globals.seat_device_ids(4).and_then(|d| d.touch).is_some()
    });
    let reg_id = counts.wait_for(|c| c.registry_id != 0).registry_id;
    let t3 = layer.globals.seat_device_ids(3).unwrap().touch.unwrap();
    let t4 = layer.globals.seat_device_ids(4).unwrap().touch.unwrap();
    let surf_id = layer.surface.id().protocol_id();

    // 1. Both seats press finger id=0; Seat 3 cancels; Seat 4 continues moving and lifting.
    let mut down = Vec::new();
    append_wire_msg(&mut down, t3, 0, &[1, 10, surf_id, 0, 10 << 8, 10 << 8]);
    append_wire_msg(&mut down, t4, 0, &[2, 11, surf_id, 0, 20 << 8, 20 << 8]);
    tx.write_all(&down)?;
    host_read_once(&host);
    drop(layer.dispatch());

    send_msg(&mut tx, t3, 4, &[])?; // wl_touch.cancel on seat 3
    host_read_once(&host);
    let after_cancel = layer.dispatch().input;
    assert!(after_cancel.iter().any(|e| matches!(e, Input::Cancel)));
    assert!(!layer.state.fingers.contains_key(&3));
    assert_eq!(layer.state.fingers.get(&4), Some(&touch::State::Down { id: 0 }));

    let mut move_up = Vec::new();
    append_wire_msg(&mut move_up, t4, 2, &[12, 0, 50 << 8, 60 << 8]);
    append_wire_msg(&mut move_up, t4, 1, &[3, 13, 0]);
    tx.write_all(&move_up)?;
    host_read_once(&host);
    let got = layer.dispatch().input;
    assert!(got.iter().any(|e| matches!(e, Input::Move(x, y) if (*x - 50.0).abs() < 1e-3 && (*y - 60.0).abs() < 1e-3)));
    assert!(got.iter().any(|e| matches!(e, Input::Button(false))));
    assert!(got.iter().any(|e| matches!(e, Input::Leave)));
    assert!(layer.state.fingers.is_empty());

    // 2. Both seats press finger id=0 again; Seat 3 is removed; Seat 4 remains intact.
    let mut down2 = Vec::new();
    append_wire_msg(&mut down2, t3, 0, &[4, 20, surf_id, 0, 15 << 8, 15 << 8]);
    append_wire_msg(&mut down2, t4, 0, &[5, 21, surf_id, 0, 25 << 8, 25 << 8]);
    tx.write_all(&down2)?;
    host_read_once(&host);
    drop(layer.dispatch());

    send_msg(&mut tx, reg_id, 1, &3u32.to_ne_bytes())?;
    host_read_once(&host);
    drop(layer.dispatch());
    assert!(!layer.state.fingers.contains_key(&3));
    assert_eq!(layer.state.fingers.get(&4), Some(&touch::State::Down { id: 0 }));

    let mut move_up2 = Vec::new();
    append_wire_msg(&mut move_up2, t4, 2, &[22, 0, 80 << 8, 90 << 8]);
    append_wire_msg(&mut move_up2, t4, 1, &[6, 23, 0]);
    tx.write_all(&move_up2)?;
    host_read_once(&host);
    let got2 = layer.dispatch().input;
    assert!(got2.iter().any(|e| matches!(e, Input::Move(x, y) if (*x - 80.0).abs() < 1e-3 && (*y - 90.0).abs() < 1e-3)));
    assert!(got2.iter().any(|e| matches!(e, Input::Button(false))));
    assert!(got2.iter().any(|e| matches!(e, Input::Leave)));

    drop(layer);
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn multiseat_keyboard_isolates_keymap_modifiers_and_repeat_policy() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (counts, srv) = spawn_seat_compositor(server, vec![(3, 2), (4, 2)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions { input: OverlayInput::None, keys: KeyPolicy::OnDemand, ..Default::default() };

    let mut layer = LayerSurface::new(display, "kbd", test_placement(), false, &opts, None, false).expect("layer");
    pump_until(&host, &mut [&mut layer], |ss| {
        ss[0].is_configured()
            && ss[0].globals.seat_device_ids(3).and_then(|d| d.keyboard).is_some()
            && ss[0].globals.seat_device_ids(4).and_then(|d| d.keyboard).is_some()
    });
    let reg_id = counts.wait_for(|c| c.registry_id != 0).registry_id;
    let k3 = layer.globals.seat_device_ids(3).unwrap().keyboard.unwrap();
    let k4 = layer.globals.seat_device_ids(4).unwrap().keyboard.unwrap();
    let surf_id = layer.surface.id().protocol_id();
    let has_xkb = xkb::Context::new().is_some();

    // Seat 3: QWERTY (q/Q), Shift depressed, 50/s after 15ms; enter and press AD01 (16).
    send_keymap(&tx, k3, MINIMAL_KEYMAP)?;
    let mut s3 = Vec::new();
    append_wire_msg(&mut s3, k3, 4, &[1, 1, 0, 0, 0]);
    append_wire_msg(&mut s3, k3, 5, &[50, 15]);
    append_wire_msg(&mut s3, k3, 1, &[2, surf_id, 0]);
    append_wire_msg(&mut s3, k3, 3, &[3, 10, 16, 1]);
    tx.write_all(&s3)?;
    host_read_once(&host);
    drop(layer.dispatch());

    // Seat 4: AZERTY (a/A), no Shift, repeat disabled (rate=0); enters, presses AD01, leaves.
    send_keymap(&tx, k4, AZERTY_KEYMAP)?;
    let mut s4 = Vec::new();
    append_wire_msg(&mut s4, k4, 4, &[4, 0, 0, 0, 0]);
    append_wire_msg(&mut s4, k4, 5, &[0, 999]);
    append_wire_msg(&mut s4, k4, 1, &[5, surf_id, 0]);
    append_wire_msg(&mut s4, k4, 3, &[6, 11, 16, 1]);
    append_wire_msg(&mut s4, k4, 3, &[7, 12, 16, 0]);
    tx.write_all(&s4)?;
    host_read_once(&host);
    let s4_in = layer.dispatch().input;
    assert!(s4_in.iter().all(|e| !matches!(e, Input::Focus(false))));
    assert_eq!(layer.state.keyboards[&3].mod_state.map(|m| m.depressed), Some(1));
    assert_eq!(layer.state.keyboards[&4].mod_state.map(|m| m.depressed), Some(0));
    assert_eq!(layer.state.keyboards[&4].repeat, repeat::State::Idle { policy: repeat::Policy::Disabled });
    assert!(layer.state.focused_seats.contains(&3) && layer.state.focused_seats.contains(&4));

    if has_xkb {
        assert!(
            s4_in.iter().any(|e| matches!(
                e,
                Input::Physical(crate::PhysicalInput::Key { pressed: true, repeat: false, text: Some(t), mods, .. }, ..)
                if t == "a" && !mods.shift
            )),
            "Seat 4 press should use Seat 4's own AZERTY keymap"
        );
    }

    // Seat 4 leaves while Seat 3 remains focused and repeating.
    let mut s4_leave = Vec::new();
    append_wire_msg(&mut s4_leave, k4, 2, &[8, surf_id]);
    tx.write_all(&s4_leave)?;
    host_read_once(&host);
    let after_s4_leave = layer.dispatch().input;
    assert!(after_s4_leave.iter().all(|e| !matches!(e, Input::Focus(false))), "Seat 4 leave must not blur Seat 3");
    assert!(layer.has_keyboard_focus());
    assert!(layer.state.focused_seats.contains(&3) && !layer.state.focused_seats.contains(&4));

    // Seat 4 is removed while Seat 3 remains focused and repeating.
    send_msg(&mut tx, reg_id, 1, &4u32.to_ne_bytes())?;
    host_read_once(&host);
    let after_s4_rm = layer.dispatch().input;
    assert!(after_s4_rm.iter().all(|e| !matches!(e, Input::Focus(false))), "Seat 4 remove must not blur Seat 3");
    assert!(layer.has_keyboard_focus());
    assert!(!layer.state.keyboards.contains_key(&4));

    if has_xkb {
        assert!(layer.repeat_deadline().is_some(), "Seat 4 enter/press/leave/remove must not cancel Seat 3 repeat");
        assert!(matches!(
            layer.state.keyboards[&3].repeat,
            repeat::State::Holding { delay, interval, .. }
            if delay == Duration::from_millis(15) && interval == Duration::from_millis(20)
        ));
        let mut saw_repeat_q = false;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(10));
            let repeated = layer.dispatch().input;
            if repeated.iter().any(|e| matches!(
                e,
                Input::Physical(crate::PhysicalInput::Key { pressed: true, repeat: true, text: Some(t), mods, .. }, ..)
                if t == "Q" && mods.shift
            )) {
                saw_repeat_q = true;
                break;
            }
        }
        assert!(saw_repeat_q, "Seat 3 repeat must still produce shifted 'Q' after Seat 4 activity and removal");
    }

    // A fresh key press on Seat 3 still uses Seat 3's keymap and Shift modifier.
    let mut s3_next = Vec::new();
    append_wire_msg(&mut s3_next, k3, 3, &[10, 20, 16, 1]);
    tx.write_all(&s3_next)?;
    host_read_once(&host);
    let s3_next_in = layer.dispatch().input;
    if has_xkb {
        assert!(s3_next_in.iter().any(|e| matches!(
            e,
            Input::Physical(crate::PhysicalInput::Key { pressed: true, repeat: false, text: Some(t), mods, .. }, ..)
            if t == "Q" && mods.shift
        )));
    }

    // Seat 3 leaves -> surface blurs and Seat 3's repeat stops.
    let mut s3_leave = Vec::new();
    append_wire_msg(&mut s3_leave, k3, 2, &[9, surf_id]);
    tx.write_all(&s3_leave)?;
    host_read_once(&host);
    let after_s3 = layer.dispatch().input;
    assert!(after_s3.iter().any(|e| matches!(e, Input::Focus(false))));
    assert!(!layer.has_keyboard_focus());
    assert!(layer.state.focused_seats.is_empty());
    assert!(layer.repeat_deadline().is_none());
    assert!(matches!(layer.state.keyboards[&3].repeat, repeat::State::Idle { .. }));

    drop(layer);
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn multiseat_pointer_catcher_click_stays_outside_press_while_other_seat_hovers_overlay() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (counts, srv) = spawn_seat_compositor(server, vec![(3, 1), (4, 1)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::None, ..Default::default() };

    let mut layer = LayerSurface::new(display, "ptr-split", test_placement(), true, &opts, Some(14), false)
        .expect("layer");
    pump_until(&host, &mut [&mut layer], |ss| {
        ss[0].is_configured()
            && ss[0].globals.seat_device_ids(3).and_then(|d| d.pointer).is_some()
            && ss[0].globals.seat_device_ids(4).and_then(|d| d.pointer).is_some()
    });
    let p3 = layer.globals.seat_device_ids(3).unwrap().pointer.unwrap();
    let p4 = layer.globals.seat_device_ids(4).unwrap().pointer.unwrap();
    let overlay_surf = layer.surface.id().protocol_id();

    layer.configure_outside("ptr-catcher".into(), Some(OutsideArea { holes: vec![], bands: [0.0; 4] }));
    let snap = counts.wait_for(|c| c.layer_surfaces >= 2);
    let catcher_surf = snap.layer_surface_wl_ids.iter().copied().find(|&id| id != overlay_surf).expect("catcher wl_surface");
    host_read_once(&host);
    drop(layer.dispatch());
    counts.wait_for(|c| c.surface_attaches >= 1);

    // Seat 3 occupies the catcher; Seat 4 enters the overlay (so summary `over` is Overlay).
    let mut enters = Vec::new();
    append_wire_msg(&mut enters, p3, 0, &[1, catcher_surf, 50 << 8, 50 << 8]);
    append_wire_msg(&mut enters, p4, 0, &[2, overlay_surf, 10 << 8, 10 << 8]);
    tx.write_all(&enters)?;
    host_read_once(&host);
    drop(layer.dispatch());
    assert!(matches!(layer.state.over, Over::Overlay { .. }));

    // Seat 3 clicks -> must produce OutsidePress, never an overlay Button.
    let mut click3 = Vec::new();
    append_wire_msg(&mut click3, p3, 3, &[3, 100, 0x110, 1]);
    append_wire_msg(&mut click3, p3, 3, &[4, 110, 0x110, 0]);
    tx.write_all(&click3)?;
    host_read_once(&host);
    let got3 = layer.dispatch().input;
    assert!(got3.iter().any(|e| matches!(e, Input::OutsidePress(p) if p.button == crate::PointerButton::Primary)));
    assert!(got3.iter().all(|e| !matches!(e, Input::Button(_))));

    // Seat 4 clicks -> must produce overlay Button, never OutsidePress.
    let mut click4 = Vec::new();
    append_wire_msg(&mut click4, p4, 3, &[5, 120, 0x110, 1]);
    append_wire_msg(&mut click4, p4, 3, &[6, 130, 0x110, 0]);
    tx.write_all(&click4)?;
    host_read_once(&host);
    let got4 = layer.dispatch().input;
    assert!(got4.iter().any(|e| matches!(e, Input::Button(true))));
    assert!(got4.iter().any(|e| matches!(e, Input::Button(false))));
    assert!(got4.iter().all(|e| !matches!(e, Input::OutsidePress(_))));

    drop(layer);
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn multiseat_pointer_axis_accumulators_and_modifiers_are_isolated() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (_counts, srv) = spawn_seat_compositor(server, vec![(3, 3), (4, 3)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::OnDemand, ..Default::default() };

    let mut layer = LayerSurface::new(display, "axis", test_placement(), true, &opts, None, false)
        .expect("layer");
    pump_until(&host, &mut [&mut layer], |ss| {
        ss[0].is_configured()
            && ss[0].globals.seat_device_ids(3).is_some_and(|d| d.pointer.is_some() && d.keyboard.is_some())
            && ss[0].globals.seat_device_ids(4).is_some_and(|d| d.pointer.is_some() && d.keyboard.is_some())
    });
    let d3 = layer.globals.seat_device_ids(3).unwrap();
    let d4 = layer.globals.seat_device_ids(4).unwrap();
    let (p3, k3) = (d3.pointer.unwrap(), d3.keyboard.unwrap());
    let (p4, k4) = (d4.pointer.unwrap(), d4.keyboard.unwrap());
    let surf_id = layer.surface.id().protocol_id();
    let has_xkb = xkb::Context::new().is_some();

    send_keymap(&tx, k3, MINIMAL_KEYMAP)?;
    send_keymap(&tx, k4, MINIMAL_KEYMAP)?;
    let mut setup = Vec::new();
    append_wire_msg(&mut setup, k3, 4, &[1, 1, 0, 0, 0]); // Seat 3: Shift
    append_wire_msg(&mut setup, k4, 4, &[2, 0, 0, 0, 0]); // Seat 4: no Shift
    append_wire_msg(&mut setup, p3, 0, &[3, surf_id, 10 << 8, 10 << 8]);
    append_wire_msg(&mut setup, p3, 4, &[100, 0, 10 << 8]); // Seat 3 vertical +10 (no frame yet)
    tx.write_all(&setup)?;
    host_read_once(&host);
    let initial = layer.dispatch().input;
    assert!(initial.iter().all(|e| !matches!(e, Input::Wheel(_))), "unframed axis must stay pending");

    // Seat 4 enters and flushes its own axis (-25) -> must not reset or consume Seat 3's axis.
    let mut s4_scroll = Vec::new();
    append_wire_msg(&mut s4_scroll, p4, 0, &[4, surf_id, 20 << 8, 20 << 8]);
    append_wire_msg(&mut s4_scroll, p4, 4, &[110, 0, (-25i32 << 8) as u32]);
    append_wire_msg(&mut s4_scroll, p4, 5, &[]);
    tx.write_all(&s4_scroll)?;
    host_read_once(&host);
    let wheels4: Vec<_> = layer.dispatch().input.into_iter().filter_map(|e| match e {
        Input::Wheel(w) => Some(w),
        _ => None,
    }).collect();
    assert_eq!(wheels4.len(), 1);
    assert!((wheels4[0].dy - 25.0).abs() < 1e-2, "Seat 4 dy={}", wheels4[0].dy);
    assert!(!wheels4[0].mods.shift);

    // Seat 3 flushes its frame -> receives its preserved +10 scroll (-10 dy, gain 1.0) with Shift.
    let mut s3_frame = Vec::new();
    append_wire_msg(&mut s3_frame, p3, 5, &[]);
    tx.write_all(&s3_frame)?;
    host_read_once(&host);
    let wheels3: Vec<_> = layer.dispatch().input.into_iter().filter_map(|e| match e {
        Input::Wheel(w) => Some(w),
        _ => None,
    }).collect();
    assert_eq!(wheels3.len(), 1);
    assert!((wheels3[0].dy + 10.0).abs() < 1e-2, "Seat 3 dy={}", wheels3[0].dy);
    if has_xkb {
        assert!(wheels3[0].mods.shift, "Seat 3 frame must use Seat 3's Shift modifier");
    }

    // Seat 4 leaving does not clear Seat 3's pending axis; Seat 3 leaving prunes it.
    let mut leaves = Vec::new();
    append_wire_msg(&mut leaves, p3, 4, &[120, 0, 10 << 8]);
    append_wire_msg(&mut leaves, p4, 1, &[5, surf_id]);
    tx.write_all(&leaves)?;
    host_read_once(&host);
    drop(layer.dispatch());
    assert!(layer.state.pointer_axes.contains_key(&3));

    send_msg(&mut tx, p3, 1, &[6u32.to_ne_bytes(), surf_id.to_ne_bytes()].concat())?;
    host_read_once(&host);
    drop(layer.dispatch());
    assert!(layer.state.pointer_axes.is_empty());

    drop(layer);
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

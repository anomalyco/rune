use super::{CapturedSerial, InputKind, SerialEffect, SerialEvent, SerialState, step};

#[test]
fn seat_capabilities_request_and_release_pointer_touch_and_keyboard_only_when_advertised() {
    let mut s = SerialState::default();
    assert!(step(&mut s, SerialEvent::SeatAdded { seat: 1 }).is_empty());

    // Empty capabilities bind nothing.
    assert!(step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: false, touch: false, keyboard: false }).is_empty());

    // Pointer added.
    assert_eq!(
        step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: false }),
        vec![SerialEffect::GetPointer { seat: 1 }]
    );
    // Duplicate capability announcement is idempotent.
    assert!(step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: false }).is_empty());

    // Touch and keyboard added alongside pointer.
    assert_eq!(
        step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: true, keyboard: true }),
        vec![SerialEffect::GetTouch { seat: 1 }, SerialEffect::GetKeyboard { seat: 1 }]
    );

    // Record pointer press, then lose pointer capability -> releases pointer and clears serial.
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 44, pressed: true });
    assert_eq!(s.latest_for_surface(10), Some(CapturedSerial { seat: 1, serial: 44, kind: InputKind::Pointer }));

    assert_eq!(
        step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: false, touch: true, keyboard: true }),
        vec![SerialEffect::ReleasePointer { seat: 1 }]
    );
    assert_eq!(s.latest_for_surface(10), None);

    // Lose keyboard capability -> releases keyboard.
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 77, pressed: true });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 77, kind: InputKind::Keyboard }));
    assert_eq!(
        step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: false, touch: true, keyboard: false }),
        vec![SerialEffect::ReleaseKeyboard { seat: 1 }]
    );
    assert_eq!(s.latest_input(), None);

    // Seat removal releases remaining touch.
    assert_eq!(
        step(&mut s, SerialEvent::SeatRemoved { seat: 1 }),
        vec![SerialEffect::ReleaseTouch { seat: 1 }]
    );
}

#[test]
fn multi_seat_touch_pointer_and_keyboard_separate_drag_press_from_selection_serials() {
    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: true, keyboard: true });
    step(&mut s, SerialEvent::Capabilities { seat: 2, pointer: true, touch: false, keyboard: false });

    // Seat 1 presses surface 100 with serial 11.
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 100 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 11, pressed: true });
    // Seat 2 presses surface 200 with serial 22.
    step(&mut s, SerialEvent::PointerEnter { seat: 2, surface: 200 });
    step(&mut s, SerialEvent::PointerButton { seat: 2, serial: 22, pressed: true });

    assert_eq!(s.latest_for_surface(100), Some(CapturedSerial { seat: 1, serial: 11, kind: InputKind::Pointer }));
    assert_eq!(s.latest_for_surface(200), Some(CapturedSerial { seat: 2, serial: 22, kind: InputKind::Pointer }));
    assert_eq!(s.latest_for_surface(300), None);

    // Later touch down on surface 100 supersedes the older pointer press on surface 100.
    step(&mut s, SerialEvent::TouchDown { seat: 1, surface: 100, id: 0, serial: 33 });
    assert_eq!(s.latest_for_surface(100), Some(CapturedSerial { seat: 1, serial: 33, kind: InputKind::Touch }));

    // Button release and keyboard keys update latest_input() for selection requests without
    // overwriting the press-only drag serial.
    step(&mut s, SerialEvent::PointerButton { seat: 2, serial: 23, pressed: false });
    assert_eq!(s.latest_for_surface(200), Some(CapturedSerial { seat: 2, serial: 22, kind: InputKind::Pointer }));
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 2, serial: 23, kind: InputKind::Pointer }));

    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 99, pressed: true });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 99, kind: InputKind::Keyboard }));
    assert_eq!(s.latest_for_surface(100), Some(CapturedSerial { seat: 1, serial: 33, kind: InputKind::Touch }));

    // Pointer leave clears focus; a lifted or cancelled finger (which used to clear an
    // unbounded per-id map) keeps the last touch-down serial for drag start and changes nothing.
    step(&mut s, SerialEvent::PointerLeave { seat: 2, surface: 200 });
    step(&mut s, SerialEvent::TouchUp { seat: 1, id: 0 });
    step(&mut s, SerialEvent::TouchCancel { seat: 1 });
}

#[test]
fn buffered_press_in_private_queue_supersedes_previous_press_when_drained_before_start_drag() {
    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: false });
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 55 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 10, pressed: true });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 11, pressed: false });

    assert_eq!(s.latest_for_surface(55), Some(CapturedSerial { seat: 1, serial: 10, kind: InputKind::Pointer }));

    let buffered_private_queue = [
        SerialEvent::PointerButton { seat: 1, serial: 20, pressed: true },
    ];
    let used = s.drain_pending_and_read(55, buffered_private_queue);
    assert_eq!(used, Some(CapturedSerial { seat: 1, serial: 20, kind: InputKind::Pointer }));
}

#[test]
fn buffered_keyboard_and_pointer_release_update_selection_serial_without_overwriting_drag_press() {
    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: true });
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 70 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 100, pressed: true });
    assert_eq!(s.latest_for_surface(70), Some(CapturedSerial { seat: 1, serial: 100, kind: InputKind::Pointer }));
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 100, kind: InputKind::Pointer }));

    // Pointer release updates latest_input for primary selection while keeping drag press serial 100.
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 101, pressed: false });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 101, kind: InputKind::Pointer }));
    assert_eq!(s.latest_for_surface(70), Some(CapturedSerial { seat: 1, serial: 100, kind: InputKind::Pointer }));

    // Keyboard press and release (Shift+Arrow / Ctrl+A) advance latest_input without touching drag press.
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 200, pressed: true });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 200, kind: InputKind::Keyboard }));
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 201, pressed: false });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 201, kind: InputKind::Keyboard }));
    assert_eq!(s.latest_for_surface(70), Some(CapturedSerial { seat: 1, serial: 100, kind: InputKind::Pointer }));
}

#[test]
fn latest_activation_input_captures_source_surface_for_keyboard_pointer_and_touch() {
    use crate::platform::wayland::activation::InputContext;

    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: true, keyboard: true });
    assert_eq!(s.latest_activation_input(), None);

    // Key press in window A (surface 10) records seat, serial, and window A as requesting surface.
    step(&mut s, SerialEvent::KeyboardEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 300, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 300, source_surface: Some(10) })
    );

    // Pointer click in window B (surface 20) supersedes with surface 20.
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 20 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 301, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 301, source_surface: Some(20) })
    );

    // Touch down on surface 30 supersedes with surface 30.
    step(&mut s, SerialEvent::TouchDown { seat: 1, surface: 30, id: 1, serial: 302 });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 302, source_surface: Some(30) })
    );

    // Keyboard leave clears keyboard focus so a later key without enter has source_surface: None.
    step(&mut s, SerialEvent::KeyboardLeave { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 303, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 303, source_surface: None })
    );
}

#[test]
fn stale_activation_serials_clear_on_seat_removal_capability_loss_leave_focus_loss_and_surface_destroy() {
    use crate::platform::wayland::activation::InputContext;

    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: true, keyboard: true });
    step(&mut s, SerialEvent::Capabilities { seat: 2, pointer: true, touch: false, keyboard: true });

    // 1. Pointer leave clears that surface's pointer serial.
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 400, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 400, source_surface: Some(10) })
    );
    step(&mut s, SerialEvent::PointerLeave { seat: 1, surface: 10 });
    assert_eq!(s.latest_activation_input(), None);

    // 2. Keyboard leave clears that surface's keyboard serial.
    step(&mut s, SerialEvent::KeyboardEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 401, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 401, source_surface: Some(10) })
    );
    step(&mut s, SerialEvent::KeyboardLeave { seat: 1, surface: 10 });
    assert_eq!(s.latest_activation_input(), None);

    // 3. WindowFocusLost clears keyboard serials even when wl_keyboard.enter was never re-emitted.
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 402, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 402, source_surface: None })
    );
    step(&mut s, SerialEvent::WindowFocusLost { surface: 10 });
    assert_eq!(s.latest_activation_input(), None);

    // 4. Losing seat capability clears the serial of that device kind.
    step(&mut s, SerialEvent::TouchDown { seat: 1, surface: 10, id: 0, serial: 403 });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 403, source_surface: Some(10) })
    );
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: true });
    assert_eq!(s.latest_activation_input(), None);

    // 5. Seat removal clears that seat's serial and falls back to any remaining live seat (or None).
    step(&mut s, SerialEvent::PointerEnter { seat: 2, surface: 20 });
    step(&mut s, SerialEvent::PointerButton { seat: 2, serial: 404, pressed: true });
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 405, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 405, source_surface: Some(10) })
    );
    step(&mut s, SerialEvent::SeatRemoved { seat: 1 });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 2, serial: 404, source_surface: Some(20) })
    );
    step(&mut s, SerialEvent::SeatRemoved { seat: 2 });
    assert_eq!(s.latest_activation_input(), None);

    // 6. Surface destruction discards any remaining serial referencing the dead surface.
    step(&mut s, SerialEvent::Capabilities { seat: 3, pointer: true, touch: false, keyboard: false });
    step(&mut s, SerialEvent::PointerEnter { seat: 3, surface: 30 });
    step(&mut s, SerialEvent::PointerButton { seat: 3, serial: 406, pressed: true });
    assert_eq!(s.latest_for_surface(30).map(|c| c.serial), Some(406));
    step(&mut s, SerialEvent::SurfaceDestroyed { surface: 30 });
    assert_eq!(s.latest_activation_input(), None);
    assert_eq!(s.latest_for_surface(30), None);
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
#[allow(unsafe_code)]
fn real_libwayland_about_to_wait_dispatch_drains_serial_queue_and_closes_keymap_fds() -> std::io::Result<()> {
    use std::io::{ErrorKind, Read};
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use wayland_client::Connection;

    use crate::platform::wayland::pipe::unix::make_pipe;
    use crate::platform::wayland::wire_test_support::{push_str, push_u32, send_msg, u32_at};
    use crate::window::wayland_wake;

    fn send_msg_with_fd(
        stream: &UnixStream,
        sender_id: u32,
        opcode: u16,
        payload: &[u8],
        fd: RawFd,
    ) -> std::io::Result<()> {
        let total = 8 + payload.len();
        let mut msg = Vec::with_capacity(total);
        push_u32(&mut msg, sender_id);
        push_u32(&mut msg, ((total as u32) << 16) | u32::from(opcode));
        msg.extend_from_slice(payload);

        let mut iov = libc::iovec {
            iov_base: msg.as_mut_ptr().cast(),
            iov_len: msg.len(),
        };
        // SAFETY: pure size computation for one `RawFd` ancillary payload.
        let cmsg_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
        let mut cmsg_buf = [0usize; 8];
        assert!(cmsg_space <= std::mem::size_of_val(&cmsg_buf));

        // SAFETY: `msghdr` is a POD C struct; all-zero bits are valid before initializing fields.
        let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1 as _;
        hdr.msg_control = cmsg_buf.as_mut_ptr().cast();
        hdr.msg_controllen = cmsg_space as _;

        // SAFETY: `cmsg_buf` is aligned to `usize` and verified large enough for `cmsg_space`.
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&hdr);
            assert!(!cmsg.is_null());
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
            std::ptr::copy_nonoverlapping(
                (&fd as *const RawFd).cast::<u8>(),
                libc::CMSG_DATA(cmsg),
                std::mem::size_of::<RawFd>(),
            );
        }

        loop {
            // SAFETY: `stream` is a live Unix socket and `hdr` points to live stack/vec buffers.
            let sent = unsafe { libc::sendmsg(stream.as_raw_fd(), &hdr, 0) };
            if sent >= 0 {
                assert_eq!(sent as usize, msg.len());
                return Ok(());
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
    fn pipe_saw_eof(read_fd: &OwnedFd) -> bool {
        let mut byte = 0u8;
        loop {
            // SAFETY: `read_fd` is a live open non-blocking pipe descriptor and `byte` is writable.
            let n = unsafe { libc::read(read_fd.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) };
            if n == 0 {
                return true;
            }
            if n > 0 {
                panic!("unexpected data written to keymap probe pipe");
            }
            let err = std::io::Error::last_os_error();
            match err.kind() {
                ErrorKind::Interrupted => continue,
                ErrorKind::WouldBlock => return false,
                other => panic!("unexpected pipe read error: {other:?}"),
            }
        }
    }

    let (client, mut server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let pointer_id = Arc::new(AtomicU32::new(0));
    let keyboard_id = Arc::new(AtomicU32::new(0));
    let pointer_id_srv = pointer_id.clone();
    let keyboard_id_srv = keyboard_id.clone();

    let server_thread = std::thread::spawn(move || {
        let mut registry_id = 0u32;
        let mut seat_id = 0u32;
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
                // wl_display.get_registry
                registry_id = u32_at(&payload, 0);
                let mut p = Vec::new();
                push_u32(&mut p, 1);
                push_str(&mut p, "wl_seat");
                push_u32(&mut p, 5);
                if send_msg(&mut server, registry_id, 0, &p).is_err() {
                    break;
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                // wl_display.sync -> wl_callback.done
                let cb_id = u32_at(&payload, 0);
                if send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).is_err() {
                    break;
                }
            } else if sender_id == registry_id && registry_id != 0 && opcode == 0 && payload.len() >= 8 {
                // wl_registry.bind(name, interface, version, id)
                let name = u32_at(&payload, 0);
                let str_len = u32_at(&payload, 4) as usize;
                let str_padded = (str_len + 3) & !3;
                let new_id_off = 8 + str_padded + 4;
                if name == 1 && payload.len() >= new_id_off + 4 {
                    seat_id = u32_at(&payload, new_id_off);
                    // Pointer (1) | Keyboard (2)
                    if send_msg(&mut server, seat_id, 0, &3u32.to_ne_bytes()).is_err() {
                        break;
                    }
                }
            } else if sender_id == seat_id && seat_id != 0 && payload.len() >= 4 {
                match opcode {
                    // wl_seat.get_pointer
                    0 => pointer_id_srv.store(u32_at(&payload, 0), Ordering::Release),
                    // wl_seat.get_keyboard
                    1 => keyboard_id_srv.store(u32_at(&payload, 0), Ordering::Release),
                    _ => {}
                }
            }
        }
    });

    let Ok(host) = Connection::from_socket(client) else {
        drop(server_tx);
        server_thread.join().ok();
        return Ok(());
    };
    let mut host_queue = host.new_event_queue::<()>();
    let display_ptr = host.backend().display_ptr() as usize;
    let guard = super::wire::attach(display_ptr).expect("attach serial listener");

    // Roundtrip on the host queue so the mock compositor receives get_pointer and get_keyboard.
    host_queue.roundtrip(&mut ()).expect("initial host roundtrip");
    let ptr_id = pointer_id.load(Ordering::Acquire);
    let kbd_id = keyboard_id.load(Ordering::Acquire);
    assert_ne!(ptr_id, 0, "serial listener must bind wl_pointer");
    assert_ne!(kbd_id, 0, "serial listener must bind wl_keyboard");

    // Turn 1: compositor sends wl_keyboard.keymap (carrying a pipe write end) plus pointer motion
    // and button events while no winit WindowEvent or serial read occurs (layer-shell-only app).
    let (read_fd1, write_fd1) = make_pipe().expect("make_pipe 1");
    let mut keymap_payload = Vec::new();
    push_u32(&mut keymap_payload, 1); // wl_keyboard::KeymapFormat::XkbV1
    push_u32(&mut keymap_payload, 0); // size
    send_msg_with_fd(&server_tx, kbd_id, 0, &keymap_payload, write_fd1.as_raw_fd())?;
    drop(write_fd1);

    for i in 0..32u32 {
        let mut motion = Vec::new();
        push_u32(&mut motion, 10 + i);
        push_u32(&mut motion, (i * 4) << 8);
        push_u32(&mut motion, (i * 2) << 8);
        send_msg(&mut server_tx, ptr_id, 2, &motion)?; // wl_pointer.motion
        send_msg(&mut server_tx, ptr_id, 5, &[])?; // wl_pointer.frame
    }
    let mut btn = Vec::new();
    push_u32(&mut btn, 777); // serial
    push_u32(&mut btn, 100); // time
    push_u32(&mut btn, 272); // BTN_LEFT
    push_u32(&mut btn, 1); // pressed
    send_msg(&mut server_tx, ptr_id, 3, &btn)?; // wl_pointer.button
    send_msg(&mut server_tx, ptr_id, 5, &[])?; // wl_pointer.frame

    // Host reads from wl_display (as winit does on a layer-shell turn), filling the serial queue.
    host_queue.roundtrip(&mut ()).expect("turn 1 host roundtrip");
    assert!(
        super::wire::has_pending_events(display_ptr),
        "host read must leave unread seat events in the serial listener queue before turn dispatch",
    );
    assert!(
        !pipe_saw_eof(&read_fd1),
        "keymap fd remains open in libwayland until the serial listener queue is dispatched",
    );

    // End-of-turn Wayland dispatch (called by Windows::about_to_wait) drains the serial queue.
    wayland_wake::dispatch_pending_queues(&mut []);
    assert!(
        !super::wire::has_pending_events(display_ptr),
        "about_to_wait Wayland queue dispatch must drain pointer and keymap events",
    );
    assert!(
        pipe_saw_eof(&read_fd1),
        "wl_keyboard.keymap fd must close (EOF on pipe read end) after turn dispatch",
    );
    assert_eq!(
        super::wire::latest_input(display_ptr),
        Some(CapturedSerial { seat: 1, serial: 777, kind: InputKind::Pointer }),
    );

    // Turn 2: a subsequent keymap reload and keyboard key also drain and close cleanly.
    let (read_fd2, write_fd2) = make_pipe().expect("make_pipe 2");
    send_msg_with_fd(&server_tx, kbd_id, 0, &keymap_payload, write_fd2.as_raw_fd())?;
    drop(write_fd2);
    let mut key = Vec::new();
    push_u32(&mut key, 888); // serial
    push_u32(&mut key, 200); // time
    push_u32(&mut key, 30); // KEY_A
    push_u32(&mut key, 1); // pressed
    send_msg(&mut server_tx, kbd_id, 3, &key)?; // wl_keyboard.key

    host_queue.roundtrip(&mut ()).expect("turn 2 host roundtrip");
    assert!(super::wire::has_pending_events(display_ptr));
    assert!(!pipe_saw_eof(&read_fd2));

    wayland_wake::dispatch_pending_queues(&mut []);
    assert!(!super::wire::has_pending_events(display_ptr));
    assert!(pipe_saw_eof(&read_fd2));
    assert_eq!(
        super::wire::latest_input(display_ptr),
        Some(CapturedSerial { seat: 1, serial: 888, kind: InputKind::Keyboard }),
    );

    // The unwatched serial listener must still never trigger wayland_wake on its own.
    let mut wake_state = wayland_wake::State::default();
    let effects = wayland_wake::about_to_wait(&mut wake_state, &[], false, false);
    assert!(effects.is_empty());
    assert_eq!(wake_state, wayland_wake::State::Inactive);

    drop(guard);
    assert!(!super::wire::has_listeners());
    drop(host_queue);
    drop(host);
    drop(server_tx);
    server_thread.join().ok();
    Ok(())
}

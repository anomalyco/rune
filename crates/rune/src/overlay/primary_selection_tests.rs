use super::OverlayHost;
use crate::overlay::OverlaySpec;
use crate::overlay::presence::Presence;
use crate::window::DriverBridge;
use crate::{AppSpec, Cx, El, col};

#[test]
fn hidden_and_shown_overlay_primary_due_serves_without_drawing() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(40.0, 20.0)
    }

    let app = AppSpec::new("primary-due", (40.0, 20.0), || (), view);
    let spec = OverlaySpec::new("primary-due", app.size, view);
    let (mut host, _) = OverlayHost::new(spec, (), &app, Default::default());
    host.app.frame(0.0);

    // Hidden overlay: primary_due serves the request immediately without dirtying or committing.
    assert!(!host.core.presence.shown());
    assert!(host.core.frameless());
    host.core.dirty = false;
    let commits_before = host.app.rt().stats.commits;
    crate::runtime::hooks::register_selection();
    crate::clipboard::register_clipboard();
    host.app.rt_mut().edit.primary.source = Some(7);
    assert!(!host.app.rt_mut().primary_text_wanted(6), "another claim");
    assert!(host.app.rt_mut().primary_text_wanted(7));
    host.core.primary_due(host.app.as_mut());
    assert!(!host.app.rt().edit.primary.wanted, "the text was built in the turn it was asked for");
    assert!(!host.core.dirty, "serving primary selection must not dirty a hidden overlay");
    assert_eq!(host.app.rt().stats.commits, commits_before, "serving primary selection must draw no frame");
    #[cfg(target_os = "linux")]
    assert!(host.app.rt().edit.primary.served.is_none(), "and handed to the backend");
    #[cfg(not(target_os = "linux"))]
    assert!(host.app.rt_mut().edit.primary.served.take().is_some());

    // Shown, idle overlay: primary_due also serves in the same turn without dirtying or drawing.
    host.core.presence = Presence::Shown { occluded: false };
    host.core.dirty = false;
    host.core.idle = true;
    assert!(!host.core.frameless());
    assert!(host.app.rt_mut().primary_text_wanted(7));
    host.core.primary_due(host.app.as_mut());
    assert!(!host.app.rt().edit.primary.wanted, "shown idle overlay builds text in the same turn");
    assert!(!host.core.dirty, "shown idle overlay does not need a frame to serve primary selection");
    assert_eq!(host.app.rt().stats.commits, commits_before);
    #[cfg(target_os = "linux")]
    assert!(host.app.rt().edit.primary.served.is_none());
    #[cfg(not(target_os = "linux"))]
    assert!(host.app.rt_mut().edit.primary.served.take().is_some());
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{ErrorKind, Read};
    use std::os::fd::{AsRawFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
    use wayland_client::Connection;

    use super::*;
    use crate::platform::wayland::pipe::ReadOutcome;
    use crate::platform::wayland::pipe::unix::{CancelToken, make_pipe, read_fd_bounded};
    use crate::platform::wayland::primary_selection::wire as primary_wire;
    use crate::platform::wayland::serial::wire as serial_wire;
    use crate::platform::wayland::wire_test_support::{
        host_read_once, push_str, push_u32, send_done, send_msg, u32_at,
    };
    use crate::window::{AnyHost, wayland_wake};

    #[test]
    fn a_hidden_overlay_hands_over_its_primary_selection_when_asked() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            col().size(40.0, 20.0)
        }
        let app = AppSpec::new("primary", (40.0, 20.0), || (), view);
        let spec = OverlaySpec::new("primary", app.size, view);
        let (mut host, _) = OverlayHost::new(spec, (), &app, Default::default());
        host.app.frame(0.0);
        host.core.dirty = false;
        let commits = host.app.rt().stats.commits;

        crate::runtime::hooks::register_selection();
        crate::clipboard::register_clipboard();
        host.app.rt_mut().edit.primary.source = Some(7);
        assert!(!host.primary_text_wanted(6), "another claim");
        assert!(host.primary_text_wanted(7));
        assert!(!host.app.rt().edit.primary.wanted, "the text was built in the turn it was asked for");
        assert!(host.app.rt().edit.primary.served.is_none(), "and handed to the backend");
        assert!(!host.core.dirty, "hidden overlay did not need to draw");
        assert_eq!(host.app.rt().stats.commits, commits);

        // Shown and idle, and shown and occluded, both hand over in the same turn too.
        for occluded in [false, true] {
            host.core.presence = Presence::Shown { occluded };
            host.core.dirty = false;
            host.core.idle = true;
            assert!(host.primary_text_wanted(7));
            assert!(!host.app.rt().edit.primary.wanted);
            assert!(host.app.rt().edit.primary.served.is_none());
            assert!(!host.core.dirty);
            assert_eq!(host.app.rt().stats.commits, commits);
        }
    }

    #[test]
    fn clipboard_due_serves_primary_wanted_while_hidden_without_drawing() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            col().size(40.0, 20.0)
        }
        let app = AppSpec::new("primary-cb", (40.0, 20.0), || (), view);
        let spec = OverlaySpec::new("primary-cb", app.size, view);
        let (mut host, _) = OverlayHost::new(spec, (), &app, Default::default());
        host.app.frame(0.0);
        host.core.dirty = false;
        let commits = host.app.rt().stats.commits;

        crate::runtime::hooks::register_selection();
        crate::clipboard::register_clipboard();
        host.app.rt_mut().edit.primary.source = Some(9);
        host.app.rt_mut().edit.primary.wanted = true;
        host.core.clipboard_due(host.app.as_mut());
        assert!(!host.app.rt().edit.primary.wanted);
        assert!(host.app.rt().edit.primary.served.is_none());
        assert!(!host.core.dirty);
        assert_eq!(host.app.rt().stats.commits, commits);
    }

    #[allow(unsafe_code)]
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

    struct PrimaryWireShutdown;
    impl Drop for PrimaryWireShutdown {
        fn drop(&mut self) {
            primary_wire::shutdown();
        }
    }

    /// End-to-end mock-compositor Wayland wire test: a hidden `OverlayHost` that claimed the
    /// primary selection serves a peer's `zwp_primary_selection_source_v1.send` request through
    /// `wayland_wake::dispatch_pending_queues` in the same turn, writing the UTF-8 text to the
    /// peer's pipe without showing or drawing a frame.
    #[test]
    fn wayland_hidden_overlay_serves_peer_primary_selection_send_without_drawing() -> std::io::Result<()> {
        primary_wire::shutdown();
        let (client, mut server) = UnixStream::pair()?;
        server.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut server_tx = server.try_clone()?;
        let pointer_id = Arc::new(AtomicU32::new(0));
        let pointer_id_srv = Arc::clone(&pointer_id);
        let (set_sel_tx, set_sel_rx) = mpsc::channel::<(u32, u32)>();

        let server_thread = std::thread::spawn(move || -> std::io::Result<()> {
            let mut registries = Vec::<u32>::new();
            let mut seats = Vec::<u32>::new();
            let mut manager_id = 0u32;
            let mut device_id = 0u32;
            let mut header = [0u8; 8];
            loop {
                match server.read_exact(&mut header) {
                    Ok(()) => {}
                    Err(err) if err.kind() == ErrorKind::UnexpectedEof => break,
                    Err(err) => return Err(err),
                }
                let sender_id = u32_at(&header, 0);
                let word1 = u32_at(&header, 4);
                let size = (word1 >> 16) as usize;
                let opcode = (word1 & 0xffff) as u16;
                if size < 8 {
                    break;
                }
                let mut payload = vec![0u8; size - 8];
                server.read_exact(&mut payload)?;
                if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                    // wl_display.get_registry
                    let reg_id = u32_at(&payload, 0);
                    registries.push(reg_id);
                    for (name, iface, ver) in [
                        (1u32, "wl_seat", 5u32),
                        (2u32, "zwp_primary_selection_device_manager_v1", 1u32),
                    ] {
                        let mut p = Vec::new();
                        push_u32(&mut p, name);
                        push_str(&mut p, iface);
                        push_u32(&mut p, ver);
                        send_msg(&mut server, reg_id, 0, &p)?;
                    }
                } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                    // wl_display.sync -> wl_callback.done
                    send_done(&mut server, u32_at(&payload, 0), 0)?;
                } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                    // wl_registry.bind(name, interface, version, id)
                    let name = u32_at(&payload, 0);
                    let str_len = u32_at(&payload, 4) as usize;
                    let str_padded = (str_len + 3) & !3;
                    let new_id_off = 8 + str_padded + 4;
                    if payload.len() >= new_id_off + 4 {
                        let new_id = u32_at(&payload, new_id_off);
                        if name == 1 {
                            seats.push(new_id);
                            // wl_seat.capabilities(Pointer = 1)
                            send_msg(&mut server, new_id, 0, &1u32.to_ne_bytes())?;
                        } else if name == 2 {
                            manager_id = new_id;
                        }
                    }
                } else if seats.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                    // wl_seat.get_pointer
                    pointer_id_srv.store(u32_at(&payload, 0), Ordering::Release);
                } else if sender_id == manager_id && manager_id != 0 && opcode == 1 && payload.len() >= 8 {
                    // zwp_primary_selection_device_manager_v1.get_device(id, seat)
                    device_id = u32_at(&payload, 0);
                } else if sender_id == device_id && device_id != 0 && opcode == 0 && payload.len() >= 8 {
                    // zwp_primary_selection_device_v1.set_selection(source, serial)
                    set_sel_tx.send((u32_at(&payload, 0), u32_at(&payload, 4))).ok();
                }
            }
            Ok(())
        });

        let Ok(host) = Connection::from_socket(client) else {
            drop(server_tx);
            server_thread.join().ok();
            return Ok(());
        };
        let _shutdown = PrimaryWireShutdown;
        let mut host_queue = host.new_event_queue::<()>();
        let display_ptr = host.backend().display_ptr() as usize;
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.backend().display_ptr().cast()).expect("wl_display ptr"),
        ));
        primary_wire::ensure_for_display(display);
        host_queue.roundtrip(&mut ()).expect("roundtrip after bind");

        let ptr_id = pointer_id.load(Ordering::Acquire);
        assert_ne!(ptr_id, 0, "serial listener must bind wl_pointer");

        // Feed a pointer press serial so zwp_primary_selection_device_v1.set_selection has one.
        let mut btn = Vec::new();
        push_u32(&mut btn, 42); // serial
        push_u32(&mut btn, 1); // time
        push_u32(&mut btn, 0x110); // BTN_LEFT
        push_u32(&mut btn, 1); // Pressed
        send_msg(&mut server_tx, ptr_id, 3, &btn)?;
        host_read_once(&host);
        serial_wire::drain_all();
        assert_eq!(serial_wire::latest_input(display_ptr).map(|c| c.serial), Some(42));

        struct Doc {
            picked: String,
            reads: Arc<AtomicUsize>,
            views: Arc<AtomicUsize>,
        }
        fn view(doc: &Doc, _: &mut Cx<Doc>) -> El {
            doc.views.fetch_add(1, Ordering::AcqRel);
            col().size(120.0, 40.0)
        }
        let reads = Arc::new(AtomicUsize::new(0));
        let views = Arc::new(AtomicUsize::new(0));
        let app_spec = AppSpec::new("primary-wire", (120.0, 40.0), || (), |_, _| col().size(120.0, 40.0));
        let (mut overlay_host, handle) = OverlayHost::new(
            OverlaySpec::new("primary-wire", (120.0, 40.0), view),
            Doc { picked: "from hidden overlay".into(), reads: Arc::clone(&reads), views: Arc::clone(&views) },
            &app_spec,
            Default::default(),
        );
        overlay_host.app.frame(0.0);
        handle.update(|_, tx| {
            tx.offer_primary_selection(|doc: &Doc| {
                doc.reads.fetch_add(1, Ordering::AcqRel);
                doc.picked.clone()
            });
        });
        let _ = overlay_host.app.drain_updates();
        overlay_host.app.frame(0.0);
        assert!(overlay_host.app.rt().edit.primary.claim);
        overlay_host.core.clipboard.flush_core(overlay_host.app.rt_mut());
        assert!(overlay_host.app.rt().edit.primary.source.is_some());
        assert!(primary_wire::needs_wake_on_read(), "owned source keeps wake_on_wayland_read armed while hidden");
        assert_eq!(reads.load(Ordering::Acquire), 0, "lazy claim must not build text until a peer asks");

        let (wire_source_id, serial) = set_sel_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("compositor receives set_selection");
        assert_ne!(wire_source_id, 0);
        assert_eq!(serial, 42);

        // Overlay is hidden (no surface, no drawn frames). A peer requests our selection via send.
        assert!(!overlay_host.core.presence.shown());
        assert!(overlay_host.core.frameless());
        let views_before = views.load(Ordering::Acquire);

        let (read_fd, write_fd) = make_pipe().expect("make_pipe");
        let mut send_payload = Vec::new();
        push_str(&mut send_payload, "text/plain;charset=utf-8");
        send_msg_with_fd(&server_tx, wire_source_id, 0, &send_payload, write_fd.as_raw_fd())?;
        drop(write_fd);

        host_read_once(&host);
        let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(overlay_host))];
        wayland_wake::dispatch_pending_queues(&mut hosts);

        let cancel = CancelToken::new().expect("cancel token");
        let outcome = read_fd_bounded(read_fd, &cancel, 4096, Duration::from_secs(2));
        assert_eq!(
            outcome,
            Some(ReadOutcome::Bytes(b"from hidden overlay".to_vec())),
            "hidden overlay must write its primary selection to the peer pipe without waiting to draw",
        );
        assert_eq!(reads.load(Ordering::Acquire), 1, "provider built text once for the peer");
        assert_eq!(views.load(Ordering::Acquire), views_before, "hidden overlay must not rebuild or draw a frame");

        drop(hosts);
        drop(_shutdown);
        assert!(
            !serial_wire::has_listeners(),
            "primary-selection shutdown must release its serial listener",
        );
        // Drop every handle to the client `Connection` (`host_queue` holds a clone) so
        // `wl_display_disconnect` closes the socket and the mock compositor observes EOF.
        drop(host_queue);
        drop(host);
        drop(server_tx);
        server_thread
            .join()
            .expect("mock compositor thread panicked")
            .expect("mock compositor must observe EOF after client connection teardown");
        Ok(())
    }
}

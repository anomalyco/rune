use std::path::PathBuf;

use super::super::offer::{
    MIME_TEXT_PLAIN, MIME_TEXT_UTF8, SelectionKind, match_mime, uri_list_from_paths,
};
use super::wire::OfferTable;

#[test]
fn uri_list_round_trips_through_the_drop_parser() {
    let paths = vec![PathBuf::from("/tmp/My Export 录.csv"), PathBuf::from("/home/a/100%#?.txt")];
    let list = uri_list_from_paths(&paths);
    assert_eq!(
        std::str::from_utf8(&list).unwrap(),
        "file:///tmp/My%20Export%20%E5%BD%95.csv\r\nfile:///home/a/100%25%23%3F.txt\r\n"
    );
    assert_eq!(crate::clipboard::uri_list::parse(&list), paths);
}

#[test]
fn data_control_retains_primary_selection_offer_independently_of_clipboard() {
    let mut table: OfferTable<&'static str> = OfferTable::new();
    table.add_seat(1);

    // Peer advertises CLIPBOARD offer (pid 10) and PRIMARY offer (pid 20).
    table.register_offer(10, "clip-offer");
    table.offer_mime(10, MIME_TEXT_UTF8.to_owned());
    assert!(table.set_seat_offer(1, SelectionKind::Clipboard, Some((10, "clip-offer"))).is_empty());

    table.register_offer(20, "primary-offer");
    table.offer_mime(20, "text/plain; charset=utf-8".to_owned());
    table.offer_mime(20, "application/x-term".to_owned());
    assert!(table.set_seat_offer(1, SelectionKind::Primary, Some((20, "primary-offer"))).is_empty());

    // Both offers stay live and match their own advertised MIME types.
    let (clip, clip_mimes) = table.current_offer(SelectionKind::Clipboard).expect("clipboard offer");
    assert_eq!(*clip, "clip-offer");
    assert_eq!(match_mime(clip_mimes, MIME_TEXT_UTF8), Some(MIME_TEXT_UTF8));

    let (pri, pri_mimes) = table.current_offer(SelectionKind::Primary).expect("primary offer");
    assert_eq!(*pri, "primary-offer");
    assert_eq!(match_mime(pri_mimes, MIME_TEXT_UTF8), Some("text/plain; charset=utf-8"));
    assert_eq!(match_mime(pri_mimes, MIME_TEXT_PLAIN), Some("text/plain; charset=utf-8"));
    assert_eq!(match_mime(pri_mimes, "application/x-term"), Some("application/x-term"));
    assert_eq!(match_mime(pri_mimes, "image/png"), None);

    // Replacing PRIMARY destroys only the old primary offer, leaving CLIPBOARD intact.
    table.register_offer(21, "primary-offer-2");
    table.offer_mime(21, MIME_TEXT_PLAIN.to_owned());
    let destroyed = table.set_seat_offer(1, SelectionKind::Primary, Some((21, "primary-offer-2")));
    assert_eq!(destroyed, vec!["primary-offer"]);
    assert_eq!(table.current_offer(SelectionKind::Clipboard).map(|(o, _)| *o), Some("clip-offer"));
    assert_eq!(table.current_offer(SelectionKind::Primary).map(|(o, _)| *o), Some("primary-offer-2"));

    // Clearing PRIMARY destroys the current primary offer without touching CLIPBOARD.
    assert_eq!(table.set_seat_offer(1, SelectionKind::Primary, None), vec!["primary-offer-2"]);
    assert!(table.current_offer(SelectionKind::Primary).is_none());
    assert_eq!(table.current_offer(SelectionKind::Clipboard).map(|(o, _)| *o), Some("clip-offer"));

    // Removing the seat cleans up remaining unreferenced offers.
    assert_eq!(table.remove_seat(1), vec!["clip-offer"]);
    assert!(table.current_offer(SelectionKind::Clipboard).is_none());
}

#[test]
fn data_control_preserves_primary_offer_while_another_seat_references_it() {
    let mut table: OfferTable<&'static str> = OfferTable::new();
    table.add_seat(1);
    table.add_seat(2);
    table.register_offer(30, "shared-primary");
    table.offer_mime(30, MIME_TEXT_UTF8.to_owned());
    assert!(table.set_seat_offer(1, SelectionKind::Primary, Some((30, "shared-primary"))).is_empty());
    assert!(table.set_seat_offer(2, SelectionKind::Primary, Some((30, "shared-primary"))).is_empty());

    assert!(table.remove_seat(1).is_empty(), "seat 2 still holds offer 30");
    assert_eq!(table.current_offer(SelectionKind::Primary).map(|(o, _)| *o), Some("shared-primary"));
    assert_eq!(table.remove_seat(2), vec!["shared-primary"]);
}

#[test]
fn window_device_is_absent_and_not_alive_without_held_clipboard() {
    assert!(super::DataControlBoard::window_device().is_none());
    let detached = super::DataControlBoard { worker: None };
    assert!(detached.is_window_device());
    assert!(!super::Backend::is_alive(&detached));
}

mod data_control_keep_alive_tests {
    use std::collections::{HashSet, VecDeque};
    use std::io::{ErrorKind, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::time::Duration;

    use rune_wayland::Connection;

    use super::super::DataControlBoard;
    use super::super::super::native::WorkerSlot;
    use super::super::super::offer::{ClipboardOffer, MIME_TEXT_UTF8};
    use super::super::super::{Backend, Purpose, Reply, Request};
    use crate::pipe::unix::StopSignal;

    fn push_u32(buf: &mut Vec<u8>, v: u32) {
        buf.extend_from_slice(&v.to_ne_bytes());
    }
    fn push_str(buf: &mut Vec<u8>, s: &str) {
        let bytes = s.as_bytes();
        push_u32(buf, (bytes.len() + 1) as u32);
        buf.extend_from_slice(bytes);
        buf.push(0);
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
    }
    fn send_msg(stream: &mut UnixStream, sender_id: u32, opcode: u16, payload: &[u8]) -> std::io::Result<()> {
        let total = 8 + payload.len();
        let mut msg = Vec::with_capacity(total);
        push_u32(&mut msg, sender_id);
        push_u32(&mut msg, ((total as u32) << 16) | u32::from(opcode));
        msg.extend_from_slice(payload);
        stream.write_all(&msg)
    }
    fn u32_at(buf: &[u8], offset: usize) -> u32 {
        u32::from_ne_bytes([buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]])
    }


    fn str_at(buf: &[u8], offset: usize) -> Option<(String, usize)> {
        let len = u32_at(buf, offset) as usize;
        let start = offset + 4;
        let padded = (len + 3) & !3;
        if len == 0 || start + padded > buf.len() {
            return None;
        }
        let s = String::from_utf8_lossy(&buf[start..start + len - 1]).into_owned();
        Some((s, start + padded))
    }

    #[allow(unsafe_code)]
    fn recv_chunk(
        stream: &UnixStream,
        buf: &mut Vec<u8>,
        fds: &mut VecDeque<OwnedFd>,
    ) -> std::io::Result<usize> {
        let mut tmp = [0u8; 4096];
        let mut iov = libc::iovec { iov_base: tmp.as_mut_ptr().cast(), iov_len: tmp.len() };
        let mut cmsg_buf = [0usize; 16];
        // SAFETY: POD C struct zero-initialization.
        let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1 as _;
        hdr.msg_control = cmsg_buf.as_mut_ptr().cast();
        hdr.msg_controllen = std::mem::size_of_val(&cmsg_buf) as _;
        let n = loop {
            // SAFETY: live socket and buffers.
            let r = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut hdr, libc::MSG_CMSG_CLOEXEC) };
            if r >= 0 {
                break r as usize;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != ErrorKind::Interrupted {
                return Err(err);
            }
        };
        if n == 0 {
            return Ok(0);
        }
        buf.extend_from_slice(&tmp[..n]);
        // SAFETY: iterate valid control messages returned by kernel.
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&hdr);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let data_len =
                        ((*cmsg).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
                    let count = data_len / std::mem::size_of::<RawFd>();
                    let ptr = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                    for i in 0..count {
                        let raw = ptr.add(i).read_unaligned();
                        fds.push_back(OwnedFd::from_raw_fd(raw));
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&hdr, cmsg);
            }
        }
        Ok(n)
    }

    #[derive(Default)]
    struct MockState {
        selection_text: String,
        primary_supported: bool,
        seat_version: u32,
        ignore_sync_after: Option<usize>,
        seat_releases: usize,
        sync_count: usize,
        connects: usize,
        disconnects: usize,
        owned_source: Option<u32>,
        owned_primary_source: Option<u32>,
        cancel_requested: bool,
        cancel_wake: Option<Arc<StopSignal>>,
    }

    struct MockCompositor {
        state: Arc<Mutex<MockState>>,
        changed: Arc<Condvar>,
        threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    }

    impl MockCompositor {
        fn new(initial_text: &str) -> Arc<Self> {
            Self::with_primary(initial_text, true)
        }

        fn with_primary(initial_text: &str, primary_supported: bool) -> Arc<Self> {
            Arc::new(Self {
                state: Arc::new(Mutex::new(MockState {
                    selection_text: initial_text.into(),
                    primary_supported,
                    seat_version: 5,
                    ..MockState::default()
                })),
                changed: Arc::new(Condvar::new()),
                threads: Mutex::new(Vec::new()),
            })
        }

        fn with_seat_version(initial_text: &str, seat_version: u32) -> Arc<Self> {
            let mock = Self::with_primary(initial_text, true);
            mock.state.lock().unwrap().seat_version = seat_version;
            mock
        }

        fn set_ignore_sync_after(&self, limit: Option<usize>) {
            self.state.lock().unwrap().ignore_sync_after = limit;
        }

        fn seat_releases(&self) -> usize {
            self.state.lock().unwrap().seat_releases
        }

        fn sync_count(&self) -> usize {
            self.state.lock().unwrap().sync_count
        }

        fn set_text(&self, text: &str) {
            self.state.lock().unwrap().selection_text = text.into();
        }

        fn connects(&self) -> usize {
            self.state.lock().unwrap().connects
        }

        fn disconnects(&self) -> usize {
            self.state.lock().unwrap().disconnects
        }

        fn wait_disconnects(&self, expected: usize, timeout: Duration) -> bool {
            let deadline = rune_core::time::now() + timeout;
            let mut s = self.state.lock().unwrap();
            while s.disconnects < expected {
                let rem = deadline.saturating_duration_since(rune_core::time::now());
                if rem.is_zero() {
                    return false;
                }
                s = self.changed.wait_timeout(s, rem).unwrap().0;
            }
            true
        }

        fn wait_owned(&self, timeout: Duration) -> bool {
            let deadline = rune_core::time::now() + timeout;
            let mut s = self.state.lock().unwrap();
            while s.owned_source.is_none() {
                let rem = deadline.saturating_duration_since(rune_core::time::now());
                if rem.is_zero() {
                    return false;
                }
                s = self.changed.wait_timeout(s, rem).unwrap().0;
            }
            true
        }

        fn wait_owned_primary(&self, timeout: Duration) -> bool {
            let deadline = rune_core::time::now() + timeout;
            let mut s = self.state.lock().unwrap();
            while s.owned_primary_source.is_none() {
                let rem = deadline.saturating_duration_since(rune_core::time::now());
                if rem.is_zero() {
                    return false;
                }
                s = self.changed.wait_timeout(s, rem).unwrap().0;
            }
            true
        }

        fn cancel_owned(&self) {
            let mut s = self.state.lock().unwrap();
            s.cancel_requested = true;
            if let Some(wake) = &s.cancel_wake {
                wake.signal();
            }
        }

        #[allow(unsafe_code)]
        fn connect(&self) -> Option<Connection> {
            let (client, mut server) = UnixStream::pair().ok()?;
            let conn = Connection::from_socket(client).ok()?;
            let wake = Arc::new(StopSignal::new()?);
            {
                let mut s = self.state.lock().unwrap();
                s.connects += 1;
                s.owned_source = None;
                s.owned_primary_source = None;
                s.cancel_requested = false;
                s.cancel_wake = Some(Arc::clone(&wake));
                self.changed.notify_all();
            }
            let state = Arc::clone(&self.state);
            let changed = Arc::clone(&self.changed);
            let handle = std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut fds = VecDeque::new();
                let mut registries = HashSet::new();
                let mut managers = HashSet::new();
                let mut seats = HashSet::new();
                let mut devices = HashSet::new();
                let mut offers = HashSet::new();
                let mut syncs = 0usize;
                // Server-allocated Wayland IDs must start at WL_SERVER_ID_START (0xff00_0000).
                let mut next_offer_id: u32 = 0xff00_0000;
                let sfd = server.as_raw_fd();
                let wfd = wake.poll_fd();

                loop {
                    let mut pfds = [
                        libc::pollfd { fd: sfd, events: libc::POLLIN, revents: 0 },
                        libc::pollfd { fd: wfd, events: libc::POLLIN, revents: 0 },
                    ];
                    // SAFETY: both descriptors remain open for the lifetime of this server loop.
                    let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                    if ret < 0 {
                        if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if pfds[1].revents != 0 {
                        wake.drain();
                        let cancel_id = {
                            let mut s = state.lock().unwrap();
                            if s.cancel_requested {
                                s.cancel_requested = false;
                                s.owned_source.take().or_else(|| s.owned_primary_source.take())
                            } else {
                                None
                            }
                        };
                        if let Some(source_id) = cancel_id {
                            // ext_data_control_source_v1.cancelled (opcode 1, no args)
                            send_msg(&mut server, source_id, 1, &[]).ok();
                        }
                    }
                    if pfds[0].revents & libc::POLLIN != 0 {
                        match recv_chunk(&server, &mut buf, &mut fds) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        let mut pos = 0;
                        while buf.len() - pos >= 8 {
                            let sender = u32_at(&buf, pos);
                            let word1 = u32_at(&buf, pos + 4);
                            let size = (word1 >> 16) as usize;
                            let opcode = (word1 & 0xffff) as u16;
                            if size < 8 || buf.len() - pos < size {
                                break;
                            }
                            let payload = &buf[pos + 8..pos + size];
                            pos += size;

                            if sender == 1 && opcode == 1 && payload.len() >= 4 {
                                let reg_id = u32_at(payload, 0);
                                registries.insert(reg_id);
                                let seat_version = state.lock().unwrap().seat_version;
                                for (name, iface, ver) in [
                                    (1u32, "ext_data_control_manager_v1", 1u32),
                                    (2u32, "wl_seat", seat_version),
                                ] {
                                    let mut p = Vec::new();
                                    push_u32(&mut p, name);
                                    push_str(&mut p, iface);
                                    push_u32(&mut p, ver);
                                    send_msg(&mut server, reg_id, 0, &p).ok();
                                }
                            } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                                syncs += 1;
                                let ignore = {
                                    let mut s = state.lock().unwrap();
                                    s.sync_count += 1;
                                    s.ignore_sync_after.is_some_and(|limit| syncs > limit)
                                };
                                if !ignore {
                                    let cb_id = u32_at(payload, 0);
                                    send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
                                    send_msg(&mut server, 1, 1, &cb_id.to_ne_bytes()).ok();
                                }
                            } else if registries.contains(&sender)
                                && opcode == 0
                                && payload.len() >= 8
                            {
                                if let Some((iface, after_str)) = str_at(payload, 4)
                                    && payload.len() >= after_str + 8
                                {
                                    let new_id = u32_at(payload, after_str + 4);
                                    if iface == "ext_data_control_manager_v1" {
                                        managers.insert(new_id);
                                    } else if iface == "wl_seat" {
                                        seats.insert(new_id);
                                    }
                                }
                            } else if seats.contains(&sender) && opcode == 3 {
                                state.lock().unwrap().seat_releases += 1;
                            } else if managers.contains(&sender)
                                && opcode == 1
                                && payload.len() >= 8
                            {
                                // ext_data_control_manager_v1.get_data_device(id, seat)
                                let dev_id = u32_at(payload, 0);
                                devices.insert(dev_id);
                                let offer_id = next_offer_id;
                                next_offer_id += 1;
                                offers.insert(offer_id);
                                send_msg(&mut server, dev_id, 0, &offer_id.to_ne_bytes()).ok();
                                let mut mime_p = Vec::new();
                                push_str(&mut mime_p, MIME_TEXT_UTF8);
                                send_msg(&mut server, offer_id, 0, &mime_p).ok();
                                send_msg(&mut server, dev_id, 1, &offer_id.to_ne_bytes()).ok();
                                if state.lock().unwrap().primary_supported {
                                    // ext_data_control_device_v1.primary_selection(None) (opcode 3)
                                    send_msg(&mut server, dev_id, 3, &0u32.to_ne_bytes()).ok();
                                }
                            } else if offers.contains(&sender) && opcode == 0 {
                                // ext_data_control_offer_v1.receive(mime, fd)
                                if let Some(fd) = fds.pop_front() {
                                    let mut file = std::fs::File::from(fd);
                                    let bytes =
                                        state.lock().unwrap().selection_text.as_bytes().to_vec();
                                    file.write_all(&bytes).ok();
                                }
                            } else if devices.contains(&sender)
                                && opcode == 0
                                && payload.len() >= 4
                            {
                                // ext_data_control_device_v1.set_selection(source)
                                let source_id = u32_at(payload, 0);
                                let mut s = state.lock().unwrap();
                                s.owned_source = (source_id != 0).then_some(source_id);
                                changed.notify_all();
                            } else if devices.contains(&sender)
                                && opcode == 2
                                && payload.len() >= 4
                            {
                                // ext_data_control_device_v1.set_primary_selection(source)
                                let source_id = u32_at(payload, 0);
                                let mut s = state.lock().unwrap();
                                s.owned_primary_source = (source_id != 0).then_some(source_id);
                                changed.notify_all();
                            }
                        }
                        if pos > 0 {
                            buf.drain(..pos);
                        }
                    } else if pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
                    {
                        break;
                    }
                }
                let mut s = state.lock().unwrap();
                s.disconnects += 1;
                changed.notify_all();
            });
            self.threads.lock().unwrap().push(handle);
            Some(conn)
        }
    }

    impl Drop for MockCompositor {
        fn drop(&mut self) {
            if let Some(wake) = self.state.lock().unwrap().cancel_wake.clone() {
                wake.signal();
            }
            for h in self.threads.lock().unwrap().drain(..) {
                h.join().ok();
            }
        }
    }

    fn read_clipboard(slot: &WorkerSlot) -> Option<String> {
        let (reply, rx) = mpsc::channel();
        assert!(slot.send(Request::Read {
            purpose: Purpose::Read(1),
            reply,
            wake: Arc::new(|| {}),
        }));
        match rx.recv_timeout(Duration::from_secs(3)).expect("read reply") {
            Reply::Content { content, .. } => {
                let t = content.text().to_owned();
                (!t.is_empty()).then_some(t)
            }
            _ => panic!("unexpected reply"),
        }
    }

    fn wayland_available() -> bool {
        let Ok((client, _server)) = UnixStream::pair() else { return false };
        Connection::from_socket(client).is_ok()
    }

    #[test]
    fn data_control_idle_teardown_disconnects_and_reconnects_on_second_paste() {
        if !wayland_available() {
            return;
        }
        let mock = MockCompositor::new("first paste");
        let mock_open = Arc::clone(&mock);
        let slot = WorkerSlot::new(move || {
            let conn = mock_open.connect()?;
            DataControlBoard::open_with_connection(conn)
        });
        slot.set_keep_alive(Some(Duration::from_millis(40)));

        assert_eq!(read_clipboard(&slot).as_deref(), Some("first paste"));
        assert_eq!(mock.connects(), 1);

        assert!(slot.wait_idle(Duration::from_secs(3)), "clipboard worker should exit after idle time");
        assert!(mock.wait_disconnects(1, Duration::from_secs(3)), "mock should observe Wayland client disconnect");
        assert!(!slot.is_running());

        mock.set_text("second paste");
        assert_eq!(read_clipboard(&slot).as_deref(), Some("second paste"));
        assert_eq!(mock.connects(), 2);
        assert!(slot.wait_idle(Duration::from_secs(3)), "second clipboard worker should exit after idle time");
        assert!(mock.wait_disconnects(2, Duration::from_secs(3)), "mock should observe second disconnect");
    }

    #[test]
    fn data_control_stays_connected_while_owned_and_exits_after_cancelled() {
        if !wayland_available() {
            return;
        }
        let mock = MockCompositor::new("");
        let mock_open = Arc::clone(&mock);
        let slot = WorkerSlot::new(move || {
            let conn = mock_open.connect()?;
            DataControlBoard::open_with_connection(conn)
        });
        slot.set_keep_alive(Some(Duration::from_millis(30)));

        let lost = Arc::new(AtomicBool::new(false));
        let lost_cb = Arc::clone(&lost);
        let offer = ClipboardOffer::new().text("owned selection").on_lost(move || {
            lost_cb.store(true, Ordering::SeqCst);
        });
        let (reply, rx) = mpsc::channel();
        assert!(slot.send_write_direct(offer, crate::clipboard::ClipboardOfferToken::next(), reply));
        rx.recv_timeout(Duration::from_secs(3)).expect("write reply").expect("write ok");
        assert!(mock.wait_owned(Duration::from_secs(3)), "mock should receive set_selection");

        // Must stay alive and connected while selection is owned.
        std::thread::sleep(Duration::from_millis(100));
        assert!(slot.is_running());
        assert_eq!(mock.disconnects(), 0);
        assert!(!lost.load(Ordering::SeqCst));

        // Compositor cancels our source; on_lost fires and both threads exit after keep_alive.
        mock.cancel_owned();
        assert!(slot.wait_idle(Duration::from_secs(3)), "both threads should exit after cancelled");
        assert!(mock.wait_disconnects(1, Duration::from_secs(3)), "mock should observe disconnect after cancelled");
        assert!(lost.load(Ordering::SeqCst));
    }

    #[test]
    fn data_control_keep_alive_none_keeps_both_threads_and_connection() {
        if !wayland_available() {
            return;
        }
        let mock = MockCompositor::new("stays connected");
        let mock_open = Arc::clone(&mock);
        let slot = WorkerSlot::new(move || {
            let conn = mock_open.connect()?;
            DataControlBoard::open_with_connection(conn)
        });
        assert_eq!(slot.keep_alive(), None);

        assert_eq!(read_clipboard(&slot).as_deref(), Some("stays connected"));
        std::thread::sleep(Duration::from_millis(80));
        assert!(slot.is_running());
        assert_eq!(mock.disconnects(), 0);

        slot.shutdown();
        assert!(mock.wait_disconnects(1, Duration::from_secs(3)), "shutdown should disconnect");
    }

    #[test]
    fn data_control_writes_and_reads_primary_selection_without_touching_clipboard() {
        if !wayland_available() {
            return;
        }
        let mock = MockCompositor::new("clipboard stays intact");
        let conn = mock.connect().expect("connect mock compositor");
        let mut board =
            DataControlBoard::open_primary_with_connection(conn).expect("open primary data control");

        board
            .write_primary_text("primary selection text".into())
            .expect("write primary selection");
        assert!(
            mock.wait_owned_primary(Duration::from_secs(3)),
            "mock should receive set_primary_selection"
        );
        assert_eq!(board.primary_text().as_deref(), Some("primary selection text"));
        assert_eq!(board.text().as_deref().map(String::as_str), Some("clipboard stays intact"));
        assert!(board.holds_selection());

        mock.cancel_owned();
        let deadline = rune_core::time::now() + Duration::from_secs(3);
        while board.holds_selection() && rune_core::time::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!board.holds_selection(), "primary selection cancellation should release ownership");
    }

    #[test]
    fn open_primary_rejects_compositor_without_primary_selection_event() {
        if !wayland_available() {
            return;
        }
        let mock = MockCompositor::with_primary("clipboard only", false);
        let conn = mock.connect().expect("connect mock compositor");
        assert!(
            DataControlBoard::open_primary_with_connection(conn).is_none(),
            "compositor omitting initial primary_selection must fall back instead of silently dropping writes"
        );
    }

    #[test]
    fn data_control_skips_wl_seat_release_on_v4_and_sends_it_on_v5() {
        if !wayland_available() {
            return;
        }
        for (version, expected_releases) in [(4u32, 0usize), (5u32, 1usize)] {
            let mock = MockCompositor::with_seat_version("", version);
            let conn = mock.connect().expect("connect mock compositor");
            let board = DataControlBoard::open_with_connection(conn).expect("open data control");
            drop(board);
            assert!(mock.wait_disconnects(1, Duration::from_secs(2)));
            assert_eq!(mock.seat_releases(), expected_releases, "wl_seat v{version}");
        }
    }

    #[test]
    fn roundtrip_bounded_times_out_and_joins_on_stalled_compositor() {
        if !wayland_available() {
            return;
        }
        use rune_wayland::protocol::{wl_callback, wl_registry};
        use rune_wayland::{Dispatch, QueueHandle};

        struct SyncState;
        impl Dispatch<wl_registry::WlRegistry, ()> for SyncState {
            fn event(
                _: &mut Self,
                _: &wl_registry::WlRegistry,
                _: wl_registry::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for SyncState {
            fn event(
                _: &mut Self,
                _: &wl_callback::WlCallback,
                event: wl_callback::Event,
                done: &Arc<AtomicBool>,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(event, wl_callback::Event::Done { .. }) {
                    done.store(true, Ordering::Release);
                }
            }
        }

        let mock = MockCompositor::with_seat_version("", 4);
        // Stall on the very first wl_display.sync (answer zero syncs).
        mock.set_ignore_sync_after(Some(0));
        let conn = mock.connect().expect("connect mock compositor");
        let started = rune_core::time::now();
        let worker = std::thread::spawn(move || {
            let mut queue = conn.new_event_queue::<SyncState>();
            let qh = queue.handle();
            let registry = conn.display().get_registry(&qh, ());
            let mut state = SyncState;
            let ok = super::super::protocol::roundtrip_bounded(
                &conn,
                &mut queue,
                &mut state,
                Duration::from_millis(60),
            );
            drop((registry, queue, conn));
            ok
        });
        let ok = worker.join().expect("roundtrip thread should join cleanly");
        let elapsed = started.elapsed();
        assert!(!ok, "stalled compositor sync must fail via bounded timeout");
        assert!(elapsed < Duration::from_secs(1), "bounded roundtrip took {elapsed:?}");
        assert!(mock.wait_disconnects(1, Duration::from_secs(2)));
        assert!(mock.sync_count() >= 1);
    }

    #[test]
    fn data_control_writes_multi_mime_primary_offer_without_touching_clipboard() {
        if !wayland_available() {
            return;
        }
        let mock = MockCompositor::new("clipboard stays intact");
        let conn = mock.connect().expect("connect mock compositor");
        let mut board =
            DataControlBoard::open_primary_with_connection(conn).expect("open primary data control");

        let lost_first = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lost_first_cb = Arc::clone(&lost_first);
        let first = ClipboardOffer::new()
            .mime("text/uri-list", b"file:///tmp/a.txt\r\n".to_vec())
            .text("/tmp/a.txt")
            .on_lost(move || lost_first_cb.store(true, Ordering::SeqCst));
        board.write_primary_offer(&first).expect("write multi-MIME primary offer");
        assert!(mock.wait_owned_primary(Duration::from_secs(3)));

        assert_eq!(
            board.read_primary_format("text/uri-list").as_deref(),
            Some(&b"file:///tmp/a.txt\r\n"[..]),
        );
        assert_eq!(
            board.read_primary_format(MIME_TEXT_UTF8).as_deref(),
            Some(&b"/tmp/a.txt"[..]),
        );
        assert_eq!(board.text().as_deref().map(String::as_str), Some("clipboard stays intact"));

        // Replacing PRIMARY fires the first offer's `on_lost` and leaves CLIPBOARD untouched.
        let second = ClipboardOffer::new()
            .mime("text/uri-list", b"file:///tmp/b.txt\r\n".to_vec())
            .text("/tmp/b.txt");
        board.write_primary_offer(&second).expect("replace multi-MIME primary offer");
        assert!(lost_first.load(Ordering::SeqCst));
        assert_eq!(
            board.read_primary_format("text/uri-list").as_deref(),
            Some(&b"file:///tmp/b.txt\r\n"[..]),
        );
        assert_eq!(board.text().as_deref().map(String::as_str), Some("clipboard stays intact"));
    }
}
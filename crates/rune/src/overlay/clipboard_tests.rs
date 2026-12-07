//! Deterministic mock-Wayland tests for Proposal 1 focused clipboard ownership (#3773):
//!
//! - Layer-shell-only apps with no regular window own a clipboard `wl_data_source` directly on
//!   winit's `wl_display` via `wl_data_device.set_selection` with zero persistent threads
//!   (`!native_worker_started()`, `!drop::has_watch(display_ptr)`) even when the compositor
//!   advertises `ext_data_control_manager_v1`.
//! - The owned `wl_data_source` outlives closing the originating overlay: copy -> drop overlay
//!   -> `wl_data_source.send` still serves the text through `wayland_wake::dispatch_pending_queues`.
//! - `wl_data_source.cancelled` and replacement writes destroy the old source, fire `on_lost`,
//!   ignore stale `cancelled` events, and disarm `needs_clipboard_wake()`.
//! - Unfocused writes (before input or after `wl_keyboard.leave` / `wl_pointer.leave`, including
//!   without a prior `enter`) return `false` for worker fallback without firing `on_lost`.
//! - Dead foreign-display teardowns (`mark_display_dead` and compositor EOF) skip
//!   `libwayland-client` proxy destroy/release calls (consistent with #3776).

use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_compositor::{self, WlCompositor};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

use super::OverlayHost;
use crate::overlay::OverlaySpec;
use crate::platform::wayland::drop as drop_wire;
use crate::platform::wayland::drop::watch::destroy_globals;
use crate::platform::wayland::pipe::ReadOutcome;
use crate::platform::wayland::pipe::unix::{CancelToken, make_pipe, read_fd_bounded};
use crate::platform::wayland::serial::wire as serial_wire;
use crate::platform::wayland::wire_test_support::{
    host_read_once, push_str, push_u32, send_done, send_msg, u32_at,
};
use crate::window::{AnyHost, DriverBridge, wayland_wake};
use crate::{AppSpec, ClipboardOffer, Cx, El, col};

#[derive(Debug, Clone, PartialEq, Eq)]
enum WireReq {
    CreateSource(u32),
    Offer { source: u32, mime: String },
    SetSelection { source: u32, serial: u32 },
    DestroySource(u32),
    ReleaseDevice(u32),
    BindDataControl(u32),
    OfferAccept { offer: u32, serial: u32 },
    OfferSetActions { offer: u32, actions: u32, preferred: u32 },
    OfferDestroy(u32),
}

struct HostState;

impl Dispatch<WlRegistry, GlobalListContents> for HostState {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlCompositor, ()> for HostState {
    fn event(_: &mut Self, _: &WlCompositor, _: wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlSurface, ()> for HostState {
    fn event(_: &mut Self, _: &WlSurface, _: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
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

struct WireShutdownGuard;
impl Drop for WireShutdownGuard {
    fn drop(&mut self) {
        drop_wire::shutdown();
    }
}

struct MockCompositor {
    host: Connection,
    host_queue: wayland_client::EventQueue<HostState>,
    host_globals: Option<wayland_client::globals::GlobalList>,
    compositor: Option<WlCompositor>,
    surface: Option<WlSurface>,
    surface_id: u32,
    display_ptr: usize,
    display: RawDisplayHandle,
    server_tx: Option<UnixStream>,
    pointer_id: Arc<AtomicU32>,
    keyboard_id: Arc<AtomicU32>,
    device_id: Arc<AtomicU32>,
    reqs: Arc<Mutex<Vec<WireReq>>>,
    req_rx: mpsc::Receiver<WireReq>,
    server_thread: Option<std::thread::JoinHandle<std::io::Result<()>>>,
    _shutdown: WireShutdownGuard,
}

impl MockCompositor {
    fn start(advertise_data_device: bool) -> std::io::Result<Option<Self>> {
        drop_wire::shutdown();
        let (client, mut server) = UnixStream::pair()?;
        server.set_read_timeout(Some(Duration::from_secs(10)))?;
        let server_tx = server.try_clone()?;
        let pointer_id = Arc::new(AtomicU32::new(0));
        let keyboard_id = Arc::new(AtomicU32::new(0));
        let device_id = Arc::new(AtomicU32::new(0));
        let ptr_srv = Arc::clone(&pointer_id);
        let kbd_srv = Arc::clone(&keyboard_id);
        let dev_srv = Arc::clone(&device_id);
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let reqs_srv = Arc::clone(&reqs);
        let (req_tx, req_rx) = mpsc::channel();

        let server_thread = std::thread::spawn(move || -> std::io::Result<()> {
            let mut registries = HashSet::<u32>::new();
            let mut seats = HashSet::<u32>::new();
            let mut managers = HashSet::<u32>::new();
            let mut devices = HashSet::<u32>::new();
            let mut sources = HashSet::<u32>::new();
            let mut header = [0u8; 8];
            let record = |r: WireReq| {
                reqs_srv.lock().unwrap().push(r.clone());
                req_tx.send(r).ok();
            };
            loop {
                match server.read_exact(&mut header) {
                    Ok(()) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
                        ) =>
                    {
                        break;
                    }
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
                    let reg_id = u32_at(&payload, 0);
                    registries.insert(reg_id);
                    let mut globals: Vec<(u32, &str, u32)> = vec![
                        (1, "wl_seat", 5),
                        (3, "wl_compositor", 4),
                        (4, "ext_data_control_manager_v1", 1),
                    ];
                    if advertise_data_device {
                        globals.push((2, "wl_data_device_manager", 3));
                    }
                    for (name, iface, ver) in globals {
                        let mut p = Vec::new();
                        push_u32(&mut p, name);
                        push_str(&mut p, iface);
                        push_u32(&mut p, ver);
                        send_msg(&mut server, reg_id, 0, &p)?;
                    }
                } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                    send_done(&mut server, u32_at(&payload, 0), 0)?;
                } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                    let name = u32_at(&payload, 0);
                    let str_len = u32_at(&payload, 4) as usize;
                    let str_padded = (str_len + 3) & !3;
                    let new_id_off = 8 + str_padded + 4;
                    if payload.len() >= new_id_off + 4 {
                        let new_id = u32_at(&payload, new_id_off);
                        match name {
                            1 => {
                                seats.insert(new_id);
                                // wl_seat.capabilities(Pointer | Keyboard = 3)
                                send_msg(&mut server, new_id, 0, &3u32.to_ne_bytes())?;
                            }
                            2 => {
                                managers.insert(new_id);
                            }
                            4 => {
                                record(WireReq::BindDataControl(new_id));
                            }
                            _ => {}
                        }
                    }
                } else if seats.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                    ptr_srv.store(u32_at(&payload, 0), Ordering::Release);
                } else if seats.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                    kbd_srv.store(u32_at(&payload, 0), Ordering::Release);
                } else if managers.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                    let src_id = u32_at(&payload, 0);
                    sources.insert(src_id);
                    record(WireReq::CreateSource(src_id));
                } else if managers.contains(&sender_id) && opcode == 1 && payload.len() >= 8 {
                    let dev_id = u32_at(&payload, 0);
                    devices.insert(dev_id);
                    dev_srv.store(dev_id, Ordering::Release);
                } else if devices.contains(&sender_id) && opcode == 1 && payload.len() >= 8 {
                    record(WireReq::SetSelection {
                        source: u32_at(&payload, 0),
                        serial: u32_at(&payload, 4),
                    });
                } else if devices.contains(&sender_id) && opcode == 2 {
                    record(WireReq::ReleaseDevice(sender_id));
                } else if sources.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                    let len = u32_at(&payload, 0) as usize;
                    if len > 0 && 4 + len <= payload.len() {
                        let mime = String::from_utf8_lossy(&payload[4..4 + len - 1]).into_owned();
                        record(WireReq::Offer { source: sender_id, mime });
                    }
                } else if sources.contains(&sender_id) && opcode == 1 {
                    record(WireReq::DestroySource(sender_id));
                } else if sender_id >= 0xff00_0000 {
                    match opcode {
                        0 if payload.len() >= 4 => record(WireReq::OfferAccept {
                            offer: sender_id,
                            serial: u32_at(&payload, 0),
                        }),
                        2 => record(WireReq::OfferDestroy(sender_id)),
                        4 if payload.len() >= 8 => record(WireReq::OfferSetActions {
                            offer: sender_id,
                            actions: u32_at(&payload, 0),
                            preferred: u32_at(&payload, 4),
                        }),
                        _ => {}
                    }
                }
            }
            Ok(())
        });

        let Ok(host) = Connection::from_socket(client) else {
            drop(server_tx);
            server_thread.join().ok();
            return Ok(None);
        };
        let shutdown = WireShutdownGuard;
        let (host_globals, mut host_queue) = registry_queue_init::<HostState>(&host)
            .expect("host registry init");
        let qh = host_queue.handle();
        let compositor = host_globals
            .bind::<WlCompositor, _, _>(&qh, 1..=4, ())
            .expect("bind wl_compositor");
        let surface = compositor.create_surface(&qh, ());
        let surface_id = surface.id().protocol_id();
        host_queue.roundtrip(&mut HostState).expect("initial host roundtrip");

        let display_ptr = host.backend().display_ptr() as usize;
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.backend().display_ptr().cast()).expect("wl_display ptr"),
        ));

        Ok(Some(Self {
            host,
            host_queue,
            host_globals: Some(host_globals),
            compositor: Some(compositor),
            surface: Some(surface),
            surface_id,
            display_ptr,
            display,
            server_tx: Some(server_tx),
            pointer_id,
            keyboard_id,
            device_id,
            reqs,
            req_rx,
            server_thread: Some(server_thread),
            _shutdown: shutdown,
        }))
    }

    fn bind_clipboard(&mut self) {
        drop_wire::ensure_clipboard_for_display(self.display);
        self.host_queue.roundtrip(&mut HostState).expect("roundtrip after bind");
    }

    fn roundtrip(&mut self) {
        self.host_queue.roundtrip(&mut HostState).expect("roundtrip");
    }

    fn send_keyboard_enter(&mut self, serial: u32) -> std::io::Result<()> {
        let kbd = self.keyboard_id.load(Ordering::Acquire);
        assert_ne!(kbd, 0, "serial listener must bind wl_keyboard");
        let mut p = Vec::new();
        push_u32(&mut p, serial);
        push_u32(&mut p, self.surface_id);
        push_u32(&mut p, 0); // empty keys array
        send_msg(self.server_tx.as_mut().unwrap(), kbd, 1, &p)
    }

    fn send_keyboard_leave(&mut self, serial: u32) -> std::io::Result<()> {
        let kbd = self.keyboard_id.load(Ordering::Acquire);
        let mut p = Vec::new();
        push_u32(&mut p, serial);
        push_u32(&mut p, self.surface_id);
        send_msg(self.server_tx.as_mut().unwrap(), kbd, 2, &p)
    }

    fn send_keyboard_key(&mut self, serial: u32, key: u32, pressed: bool) -> std::io::Result<()> {
        let kbd = self.keyboard_id.load(Ordering::Acquire);
        assert_ne!(kbd, 0, "serial listener must bind wl_keyboard");
        let mut p = Vec::new();
        push_u32(&mut p, serial);
        push_u32(&mut p, 1);
        push_u32(&mut p, key);
        push_u32(&mut p, u32::from(pressed));
        send_msg(self.server_tx.as_mut().unwrap(), kbd, 3, &p)
    }

    fn send_pointer_enter(&mut self, serial: u32) -> std::io::Result<()> {
        let ptr = self.pointer_id.load(Ordering::Acquire);
        assert_ne!(ptr, 0, "serial listener must bind wl_pointer");
        let mut p = Vec::new();
        push_u32(&mut p, serial);
        push_u32(&mut p, self.surface_id);
        push_u32(&mut p, 0);
        push_u32(&mut p, 0);
        send_msg(self.server_tx.as_mut().unwrap(), ptr, 0, &p)
    }

    fn send_pointer_leave(&mut self, serial: u32) -> std::io::Result<()> {
        let ptr = self.pointer_id.load(Ordering::Acquire);
        let mut p = Vec::new();
        push_u32(&mut p, serial);
        push_u32(&mut p, self.surface_id);
        send_msg(self.server_tx.as_mut().unwrap(), ptr, 1, &p)
    }

    fn send_pointer_button(&mut self, serial: u32, pressed: bool) -> std::io::Result<()> {
        let ptr = self.pointer_id.load(Ordering::Acquire);
        assert_ne!(ptr, 0, "serial listener must bind wl_pointer");
        let mut p = Vec::new();
        push_u32(&mut p, serial);
        push_u32(&mut p, 1);
        push_u32(&mut p, 0x110);
        push_u32(&mut p, u32::from(pressed));
        send_msg(self.server_tx.as_mut().unwrap(), ptr, 3, &p)
    }

    fn send_source_send(&self, source_id: u32, mime: &str, fd: RawFd) -> std::io::Result<()> {
        let mut p = Vec::new();
        push_str(&mut p, mime);
        send_msg_with_fd(self.server_tx.as_ref().unwrap(), source_id, 1, &p, fd)
    }

    fn send_source_cancelled(&mut self, source_id: u32) -> std::io::Result<()> {
        send_msg(self.server_tx.as_mut().unwrap(), source_id, 2, &[])
    }

    fn send_foreign_drag_enter(&mut self, offer_id: u32, serial: u32, mime: &str) -> std::io::Result<()> {
        let dev = self.device_id.load(Ordering::Acquire);
        assert_ne!(dev, 0, "clipboard controller must bind wl_data_device");
        let tx = self.server_tx.as_mut().unwrap();
        send_msg(tx, dev, 0, &offer_id.to_ne_bytes())?; // data_offer
        let mut mp = Vec::new();
        push_str(&mut mp, mime);
        send_msg(tx, offer_id, 0, &mp)?; // offer
        send_msg(tx, offer_id, 1, &1u32.to_ne_bytes())?; // source_actions(copy)
        let mut enter = Vec::new();
        push_u32(&mut enter, serial);
        push_u32(&mut enter, self.surface_id);
        push_u32(&mut enter, 10 << 8);
        push_u32(&mut enter, 20 << 8);
        push_u32(&mut enter, offer_id);
        send_msg(tx, dev, 1, &enter) // enter
    }

    fn send_drag_motion(&mut self, time: u32, x: u32, y: u32) -> std::io::Result<()> {
        let dev = self.device_id.load(Ordering::Acquire);
        let mut p = Vec::new();
        push_u32(&mut p, time);
        push_u32(&mut p, x << 8);
        push_u32(&mut p, y << 8);
        send_msg(self.server_tx.as_mut().unwrap(), dev, 3, &p)
    }

    fn send_drag_leave(&mut self) -> std::io::Result<()> {
        let dev = self.device_id.load(Ordering::Acquire);
        send_msg(self.server_tx.as_mut().unwrap(), dev, 2, &[])
    }

    fn send_drag_drop(&mut self) -> std::io::Result<()> {
        let dev = self.device_id.load(Ordering::Acquire);
        send_msg(self.server_tx.as_mut().unwrap(), dev, 4, &[])
    }

    fn wait_set_selection(&self) -> (u32, u32) {
        let deadline = crate::time::now() + Duration::from_secs(2);
        loop {
            let rem = deadline.saturating_duration_since(crate::time::now());
            match self.req_rx.recv_timeout(rem) {
                Ok(WireReq::SetSelection { source, serial }) => return (source, serial),
                Ok(_) => {}
                Err(err) => panic!("timed out waiting for wl_data_device.set_selection: {err}"),
            }
        }
    }

    fn wait_destroy_source(&self, expected: u32) {
        let deadline = crate::time::now() + Duration::from_secs(2);
        if self.reqs.lock().unwrap().contains(&WireReq::DestroySource(expected)) {
            return;
        }
        loop {
            let rem = deadline.saturating_duration_since(crate::time::now());
            match self.req_rx.recv_timeout(rem) {
                Ok(WireReq::DestroySource(id)) if id == expected => return,
                Ok(_) => {}
                Err(err) => panic!("timed out waiting for wl_data_source.destroy({expected}): {err}"),
            }
        }
    }

    fn finish(mut self, shutdown_server_socket: bool) {
        drop_wire::shutdown();
        if let Some(surface) = self.surface.take() {
            surface.destroy();
        }
        if let Some(comp) = self.compositor.take() {
            self.host.backend().destroy_object(&comp.id()).ok();
        }
        if let Some(globals) = self.host_globals.take() {
            destroy_globals(&self.host, globals);
        }
        self.host_queue.flush().ok();
        if shutdown_server_socket && let Some(tx) = &self.server_tx {
            tx.shutdown(std::net::Shutdown::Both).ok();
        }
        drop(self.server_tx.take());
        drop(self.host_queue);
        drop(self.host);
        if let Some(thread) = self.server_thread.take() {
            thread
                .join()
                .expect("mock compositor thread panicked")
                .expect("mock compositor socket closed cleanly");
        }
    }
}

/// Layer-shell-only app (zero regular windows): copy from a keyboard-focused overlay writes
/// directly via `wl_data_device.set_selection` with zero clipboard worker or `WaylandWatch`
/// threads (even when `ext_data_control_manager_v1` is advertised), outlives dropping the
/// overlay, serves `wl_data_source.send` through `wayland_wake::dispatch_pending_queues`, and
/// frees the source on `cancelled`.
#[test]
fn wayland_overlay_copy_survives_close_serves_send_and_frees_on_cancelled_with_zero_threads() -> std::io::Result<()> {
    let Some(mut mock) = MockCompositor::start(true)? else {
        return Ok(());
    };
    mock.bind_clipboard();
    assert!(drop_wire::has_controller(mock.display_ptr));
    assert!(!drop_wire::has_watch(mock.display_ptr), "clipboard binding must not spawn WaylandWatch");
    assert!(serial_wire::has_listeners(), "clipboard binding must attach serial::wire");
    assert!(!drop_wire::needs_clipboard_wake(), "no wake_on_wayland_read before owning a selection");

    // Keyboard focus and Ctrl+C serial on the overlay surface.
    mock.send_keyboard_enter(76)?;
    mock.send_keyboard_key(77, 46, true)?;
    host_read_once(&mock.host);

    let copy_ok = Arc::new(AtomicBool::new(false));
    let copy_ok_cb = Arc::clone(&copy_ok);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(120.0, 40.0)
    }
    let app_spec = AppSpec::new("overlay-copy", (120.0, 40.0), || (), view);
    let (mut overlay_host, handle) = OverlayHost::new(
        OverlaySpec::new("overlay-copy", (120.0, 40.0), view),
        (),
        &app_spec,
        Default::default(),
    );
    overlay_host.app.frame(0.0);
    handle.update(move |_, tx| {
        let flag = Arc::clone(&copy_ok_cb);
        tx.copy_then("copied from overlay", move |_: &mut (), res, _| {
            flag.store(res.is_ok(), Ordering::Release);
        });
    });
    let _ = overlay_host.app.drain_updates();
    overlay_host.app.frame(0.0);
    assert!(overlay_host.app.rt().copy_request.is_some());

    overlay_host.core.clipboard.flush_core(overlay_host.app.rt_mut());
    assert!(overlay_host.app.rt().copy_request.is_none());
    assert!(
        !crate::clipboard::native_worker_started(),
        "focused Wayland copy must not spawn rune-clipboard or rune-wl-clip",
    );
    assert!(!drop_wire::has_watch(mock.display_ptr), "copy must not spawn WaylandWatch");
    assert!(drop_wire::owns_clipboard());
    assert!(drop_wire::needs_clipboard_wake(), "owned wl_data_source must arm wake_on_wayland_read");

    // Confirm `Tx::copy_then` callback receives Ok(()) on the next receive pass.
    assert!(overlay_host.core.clipboard.receive_core(overlay_host.app.rt_mut()));
    let _ = overlay_host.app.drain_updates();
    overlay_host.app.frame(0.0);
    assert!(copy_ok.load(Ordering::Acquire), "copy_then must resolve Ok(()) on focused write");

    let (source_id, serial) = mock.wait_set_selection();
    assert_ne!(source_id, 0);
    assert_eq!(serial, 77);
    {
        let log = mock.reqs.lock().unwrap();
        assert!(log.contains(&WireReq::CreateSource(source_id)));
        assert!(log.contains(&WireReq::Offer { source: source_id, mime: "text/plain;charset=utf-8".into() }));
        assert!(log.contains(&WireReq::Offer { source: source_id, mime: "text/plain".into() }));
        assert!(!log.iter().any(|r| matches!(r, WireReq::BindDataControl(_))));
    }

    // Close the overlay completely and deliver wl_keyboard.leave.
    drop(handle);
    drop(overlay_host);
    mock.send_keyboard_leave(78)?;
    host_read_once(&mock.host);
    let mut no_hosts: Vec<Option<Box<dyn AnyHost>>> = Vec::new();
    wayland_wake::dispatch_pending_queues(&mut no_hosts);
    assert!(drop_wire::owns_clipboard(), "owned wl_data_source must outlive closing the overlay");
    assert!(drop_wire::needs_clipboard_wake(), "wake_on_wayland_read must stay armed after overlay closes");

    // Another client pastes: mock compositor sends wl_data_source.send on the display connection.
    let (read_fd, write_fd) = make_pipe().expect("make_pipe");
    mock.send_source_send(source_id, "text/plain;charset=utf-8", write_fd.as_raw_fd())?;
    drop(write_fd);
    host_read_once(&mock.host);
    wayland_wake::dispatch_pending_queues(&mut no_hosts);

    let cancel = CancelToken::new().expect("cancel token");
    let outcome = read_fd_bounded(read_fd, &cancel, 4096, Duration::from_secs(2));
    assert_eq!(
        outcome,
        Some(ReadOutcome::Bytes(b"copied from overlay".to_vec())),
        "peer send must still be served after the overlay that copied has closed",
    );

    // Another client takes the clipboard: wl_data_source.cancelled destroys the source and disarms wake.
    mock.send_source_cancelled(source_id)?;
    host_read_once(&mock.host);
    wayland_wake::dispatch_pending_queues(&mut no_hosts);
    mock.wait_destroy_source(source_id);
    assert!(!drop_wire::owns_clipboard());
    assert!(!drop_wire::needs_clipboard_wake(), "cancelled source must disarm wake_on_wayland_read");
    assert!(!crate::clipboard::native_worker_started());

    mock.finish(false);
    assert!(!serial_wire::has_listeners(), "shutdown must release serial listener");
    Ok(())
}

/// Pointer-serial writes (e.g. context-menu copy), selection replacement destroying the old source
/// and firing `on_lost`, and ignoring a stale `cancelled` for the superseded source.
#[test]
fn wayland_pointer_copy_replacement_destroys_old_source_and_ignores_stale_cancelled() -> std::io::Result<()> {
    let Some(mut mock) = MockCompositor::start(true)? else {
        return Ok(());
    };
    mock.bind_clipboard();

    mock.send_pointer_enter(87)?;
    mock.send_pointer_button(88, true)?;
    host_read_once(&mock.host);

    let lost1 = Arc::new(AtomicUsize::new(0));
    let lost1_cb = Arc::clone(&lost1);
    let offer1 = ClipboardOffer::new()
        .text("first")
        .on_lost(move || { lost1_cb.fetch_add(1, Ordering::AcqRel); });
    assert!(drop_wire::try_write_focused(&offer1, false));
    let (src1, ser1) = mock.wait_set_selection();
    assert_eq!(ser1, 88);
    assert_eq!(lost1.load(Ordering::Acquire), 0);

    // Replace with second focused write on pointer release serial 89.
    mock.send_pointer_button(89, false)?;
    host_read_once(&mock.host);
    let lost2 = Arc::new(AtomicUsize::new(0));
    let lost2_cb = Arc::clone(&lost2);
    let offer2 = ClipboardOffer::new()
        .text("second")
        .on_lost(move || { lost2_cb.fetch_add(1, Ordering::AcqRel); });
    assert!(drop_wire::try_write_focused(&offer2, false));
    let (src2, ser2) = mock.wait_set_selection();
    assert_eq!(ser2, 89);
    assert_ne!(src1, src2);
    mock.wait_destroy_source(src1);
    assert_eq!(lost1.load(Ordering::Acquire), 1, "superseded offer must fire on_lost once");
    assert_eq!(lost2.load(Ordering::Acquire), 0);

    // Late cancelled for src1 must not drop src2.
    mock.send_source_cancelled(src1)?;
    host_read_once(&mock.host);
    drop_wire::dispatch_pending_clipboard();
    assert!(drop_wire::owns_clipboard());
    assert_eq!(lost2.load(Ordering::Acquire), 0);

    // Cancelled for src2 drops it and fires lost2 once.
    mock.send_source_cancelled(src2)?;
    host_read_once(&mock.host);
    drop_wire::dispatch_pending_clipboard();
    mock.wait_destroy_source(src2);
    assert!(!drop_wire::owns_clipboard());
    assert_eq!(lost2.load(Ordering::Acquire), 1);

    mock.finish(false);
    Ok(())
}

/// Unfocused writes (before any input, or after leave — including when a secondary keyboard or
/// pointer bound without a re-emitted `enter`) fall back (`false`) without firing `on_lost`.
#[test]
fn wayland_unfocused_write_falls_back_without_firing_on_lost() -> std::io::Result<()> {
    let Some(mut mock) = MockCompositor::start(true)? else {
        return Ok(());
    };
    mock.bind_clipboard();

    let lost = Arc::new(AtomicUsize::new(0));
    let lost_cb = Arc::clone(&lost);
    let offer = ClipboardOffer::new()
        .text("unfocused")
        .on_lost(move || { lost_cb.fetch_add(1, Ordering::AcqRel); });
    assert!(!drop_wire::try_write_focused(&offer, false), "no serial yet must fall back");
    assert_eq!(lost.load(Ordering::Acquire), 0, "fallback must keep on_lost armed");

    // Key without prior wl_keyboard.enter followed by wl_keyboard.leave clears stale serial.
    mock.send_keyboard_key(55, 46, true)?;
    mock.send_keyboard_leave(56)?;
    host_read_once(&mock.host);
    assert!(!drop_wire::try_write_focused(&offer, false), "post-keyboard-leave must fall back");
    assert_eq!(lost.load(Ordering::Acquire), 0);

    // Pointer button without prior wl_pointer.enter followed by wl_pointer.leave clears stale serial.
    mock.send_pointer_button(57, true)?;
    mock.send_pointer_leave(58)?;
    host_read_once(&mock.host);
    assert!(!drop_wire::try_write_focused(&offer, false), "post-pointer-leave must fall back");
    assert_eq!(lost.load(Ordering::Acquire), 0);

    mock.finish(false);
    Ok(())
}

/// When a foreign `wl_display` is marked dead (`#3776` guard), `drop::shutdown()` must skip all
/// `wl_data_source.destroy` / `wl_data_device.release` calls and release its serial listener entry.
#[test]
fn wayland_dead_display_skips_clipboard_proxy_destroy_and_release() -> std::io::Result<()> {
    let Some(mut mock) = MockCompositor::start(true)? else {
        return Ok(());
    };
    mock.bind_clipboard();

    mock.send_keyboard_enter(90)?;
    mock.send_keyboard_key(91, 46, true)?;
    host_read_once(&mock.host);

    let offer = ClipboardOffer::new().text("before disconnect");
    assert!(drop_wire::try_write_focused(&offer, false));
    let (source_id, _) = mock.wait_set_selection();
    assert!(drop_wire::needs_clipboard_wake());

    // Simulate display failure / post-disconnect teardown while the socket is still inspectable.
    drop_wire::mark_display_dead(mock.display_ptr);
    assert!(!drop_wire::needs_clipboard_wake(), "dead display must disarm wake_on_wayland_read");
    assert!(!drop_wire::owns_clipboard());

    let fallback_lost = Arc::new(AtomicUsize::new(0));
    let fallback_lost_cb = Arc::clone(&fallback_lost);
    let fallback_offer = ClipboardOffer::new()
        .text("after dead")
        .on_lost(move || { fallback_lost_cb.fetch_add(1, Ordering::AcqRel); });
    assert!(!drop_wire::try_write_focused(&fallback_offer, false));
    assert_eq!(fallback_lost.load(Ordering::Acquire), 0);

    drop_wire::shutdown();
    assert!(!drop_wire::has_controller(mock.display_ptr));
    assert!(!serial_wire::has_listeners());

    // Roundtrip on `host` flushes any queued client requests so missing destroy/release is proven.
    mock.roundtrip();
    let log = mock.reqs.lock().unwrap().clone();
    assert!(
        !log.contains(&WireReq::DestroySource(source_id)),
        "dead display teardown must skip wl_data_source.destroy: {log:?}",
    );
    assert!(
        !log.iter().any(|r| matches!(r, WireReq::ReleaseDevice(_))),
        "dead display teardown must skip wl_data_device.release: {log:?}",
    );

    mock.finish(true);
    Ok(())
}

/// Real compositor socket EOF transitions the controller dead, fires `on_lost`, disarms wake, and
/// tears down cleanly without touching a broken `wl_display`.
#[test]
fn wayland_compositor_eof_abandons_owned_clipboard_cleanly() -> std::io::Result<()> {
    let Some(mut mock) = MockCompositor::start(true)? else {
        return Ok(());
    };
    mock.bind_clipboard();

    mock.send_keyboard_enter(100)?;
    mock.send_keyboard_key(101, 46, true)?;
    host_read_once(&mock.host);

    let lost = Arc::new(AtomicUsize::new(0));
    let lost_cb = Arc::clone(&lost);
    let offer = ClipboardOffer::new()
        .text("eof test")
        .on_lost(move || { lost_cb.fetch_add(1, Ordering::AcqRel); });
    assert!(drop_wire::try_write_focused(&offer, false));
    let _ = mock.wait_set_selection();

    // Force socket EOF from the mock compositor side.
    if let Some(tx) = mock.server_tx.take() {
        tx.shutdown(std::net::Shutdown::Both).ok();
    }
    if let Some(thread) = mock.server_thread.take() {
        thread.join().ok();
    }
    host_read_once(&mock.host);
    drop_wire::dispatch_pending_clipboard();

    assert!(!drop_wire::owns_clipboard());
    assert!(!drop_wire::needs_clipboard_wake());
    assert_eq!(lost.load(Ordering::Acquire), 1, "EOF must fire on_lost for abandoned selection");

    drop_wire::shutdown();
    assert!(!serial_wire::has_listeners());
    drop(mock.surface.take());
    drop(mock.compositor.take());
    drop(mock.host_globals.take());
    drop(mock.host_queue);
    drop(mock.host);
    Ok(())
}

/// Compositors lacking `wl_data_device_manager` cache unavailability cleanly without crashing.
#[test]
fn wayland_missing_data_device_manager_caches_unavailability() -> std::io::Result<()> {
    let Some(mut mock) = MockCompositor::start(false)? else {
        return Ok(());
    };
    mock.bind_clipboard();
    assert!(!drop_wire::has_controller(mock.display_ptr));
    assert!(!serial_wire::has_listeners());
    // Repeat call hits the negative cache with zero error.
    drop_wire::ensure_clipboard_for_display(mock.display);
    assert!(!drop_wire::has_controller(mock.display_ptr));
    mock.finish(false);
    Ok(())
}

/// Regression test for #4240: display-lifetime clipboard `wl_data_device` (no regular window
/// registered) must never send `accept(serial, nil)` or `set_actions(0, 0)` when a drag enters an
/// unowned surface (such as a layer-shell overlay), must destroy on pre-drop `leave`, and must
/// keep a dropped offer alive past `drop` + `leave` until the next `enter`.
#[test]
fn wayland_display_clipboard_ignores_foreign_surface_drag_offers() -> std::io::Result<()> {
    let Some(mut mock) = MockCompositor::start(true)? else {
        return Ok(());
    };
    mock.bind_clipboard();

    // 1. Plain-text drag over unowned surface followed by motion + leave (no drop).
    let text_offer = 0xff00_0000u32;
    mock.send_foreign_drag_enter(text_offer, 171, "text/plain;charset=utf-8")?;
    mock.send_drag_motion(10, 24, 30)?;
    host_read_once(&mock.host);
    drop_wire::dispatch_pending_clipboard();
    mock.roundtrip();
    {
        let log = mock.reqs.lock().unwrap();
        assert!(!log.iter().any(|r| matches!(r, WireReq::OfferAccept { .. })), "unexpected accept: {log:?}");
        assert!(!log.iter().any(|r| matches!(r, WireReq::OfferSetActions { .. })), "unexpected set_actions: {log:?}");
        assert!(!log.contains(&WireReq::OfferDestroy(text_offer)), "must not destroy before leave: {log:?}");
    }
    mock.send_drag_leave()?;
    host_read_once(&mock.host);
    drop_wire::dispatch_pending_clipboard();
    mock.roundtrip();
    {
        let log = mock.reqs.lock().unwrap();
        assert!(log.contains(&WireReq::OfferDestroy(text_offer)), "must destroy after pre-drop leave: {log:?}");
        assert!(!log.iter().any(|r| matches!(r, WireReq::OfferAccept { .. })), "unexpected accept: {log:?}");
        assert!(!log.iter().any(|r| matches!(r, WireReq::OfferSetActions { .. })), "unexpected set_actions: {log:?}");
    }

    // 2. text/uri-list drag dropped on unowned surface: keep offer past drop + post-drop leave
    // so wlroots does not cancel the accepting sibling wl_data_device's transfer.
    let uri_offer = 0xff00_0001u32;
    mock.send_foreign_drag_enter(uri_offer, 172, "text/uri-list")?;
    mock.send_drag_drop()?;
    mock.send_drag_leave()?;
    host_read_once(&mock.host);
    drop_wire::dispatch_pending_clipboard();
    mock.roundtrip();
    {
        let log = mock.reqs.lock().unwrap();
        assert!(!log.iter().any(|r| matches!(r, WireReq::OfferAccept { .. })), "unexpected accept: {log:?}");
        assert!(!log.iter().any(|r| matches!(r, WireReq::OfferSetActions { .. })), "unexpected set_actions: {log:?}");
        assert!(!log.contains(&WireReq::OfferDestroy(uri_offer)), "must keep dropped offer past leave: {log:?}");
    }

    // 3. Next drag enter replaces and destroys the previous dropped foreign offer.
    let next_offer = 0xff00_0002u32;
    mock.send_foreign_drag_enter(next_offer, 173, "text/plain")?;
    host_read_once(&mock.host);
    drop_wire::dispatch_pending_clipboard();
    mock.roundtrip();
    {
        let log = mock.reqs.lock().unwrap();
        assert!(log.contains(&WireReq::OfferDestroy(uri_offer)), "next enter must destroy previous dropped offer: {log:?}");
        assert!(!log.contains(&WireReq::OfferDestroy(next_offer)), "active foreign offer stays alive: {log:?}");
        assert!(!log.iter().any(|r| matches!(r, WireReq::OfferAccept { .. })), "unexpected accept: {log:?}");
        assert!(!log.iter().any(|r| matches!(r, WireReq::OfferSetActions { .. })), "unexpected set_actions: {log:?}");
    }

    // 4. Focused clipboard write (#3801) on the same display controller remains intact.
    mock.send_keyboard_enter(174)?;
    mock.send_keyboard_key(175, 46, true)?;
    host_read_once(&mock.host);
    assert!(drop_wire::try_write_focused(&ClipboardOffer::new().text("still works"), false));
    let (_, serial) = mock.wait_set_selection();
    assert_eq!(serial, 175);

    mock.finish(true);
    Ok(())
}
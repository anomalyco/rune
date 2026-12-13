//! Deterministic mock-Wayland wire tests for cross-window `rune::app_drag` delivery (#3839).
//!
//! Covers:
//! - Full v3 cross-window `app_drag` lifecycle over a real `UnixStream::pair()` Wayland socket
//!   paired with two live headless `rune::Runtime` instances (`El::on_drag_payload` ->
//!   `El::on_payload_hover` -> `El::on_payload_drop_as` -> `PayloadDragOutcome::Dropped`),
//!   verifying zero `wl_data_offer.receive` pipe reads and `Hover` coalescing.
//! - Releasing outside every Rune window (`leave` -> `wl_data_source.cancelled`) reports
//!   `PayloadDragOutcome::ReleasedOutside { screen: None }` and never retries `start_drag` for
//!   the same `AppDragId`.
//! - Foreign Rune process isolation: offers advertising an unknown `application/x-rune-app-drag-*`
//!   MIME are rejected (`accept(None)`, `set_actions(0, 0)`) with zero queued steps.
//! - External `wl_data_source.send(mime, fd)` closes the pipe write end immediately with 0-byte
//!   EOF (zero writer threads, zero data leaked outside the process).
//! - Local cancellation (`sync_app_drag(None)`) emits `Leave`, destroys offer and source, and
//!   emits no duplicate `End`.
//! - v3 `drop` without a final `wl_data_offer.action` skips `wl_data_offer.finish()` to avoid
//!   `invalid_finish` protocol errors while still delivering `AppDragStep::Drop`.
//! - v2 compositor omits `set_actions` / `finish` and destroys `wl_data_source` immediately on drop.
//! - Dead foreign-display teardown (`mark_display_dead`, #3776) skips `libwayland-client` proxy
//!   destruction calls cleanly.

use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_compositor::{self, WlCompositor};
use wayland_client::protocol::wl_data_device;
use wayland_client::protocol::wl_data_device_manager;
use wayland_client::protocol::wl_data_offer;
use wayland_client::protocol::wl_data_source;
use wayland_client::protocol::wl_pointer;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};

use super::super::super::app_drag::{
    APP_DRAG_ACTIONS, APP_DRAG_MIME_PREFIX, APP_DRAG_PREFERRED_ACTION, AppDragStep,
};
use super::super::super::machine::{DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE};
use super::super::super::watch::destroy_globals;
use super::super::{mark_display_dead, shutdown};
use super::{
    active_app_drag_mime_for_display, begin_app_drag_for_display, has_active_app_drag_for_display,
    install_for_display_surface, pump_display, sync_app_drag_for_display,
    take_app_drag_for_display, take_file_steps_for_display,
};
use crate::app_drag::{alloc_drag_id, reset_global_for_test};
use crate::platform::wayland::pipe::unix::make_pipe;
use crate::platform::wayland::serial::wire as serial_wire;
use crate::platform::wayland::wire_test_support::{
    push_str, push_u32, send_done, send_msg, u32_at,
};
use crate::{Cx, DragPayload, El, Env, PayloadDragOutcome, PayloadHoverPhase, Runtime, Tx, el};

/// First server-allocated Wayland object ID (`WL_SERVER_ID_START` in `libwayland-client`).
const SERVER_OFFER_BASE: u32 = 0xff00_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
enum WireReq {
    CreateSource(u32),
    SourceOffer { source: u32, mime: String },
    SourceSetActions { source: u32, actions: u32 },
    SourceDestroy(u32),
    StartDrag { source: u32, origin: u32, icon: u32, serial: u32 },
    DeviceRelease(u32),
    OfferAccept { offer: u32, serial: u32, mime: Option<String> },
    OfferReceive,
    OfferSetActions { offer: u32, actions: u32, preferred: u32 },
    OfferFinish(u32),
    OfferDestroy(u32),
}

struct HostState;

impl Dispatch<WlRegistry, GlobalListContents> for HostState {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlCompositor, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct WireCleanupGuard;

impl Drop for WireCleanupGuard {
    fn drop(&mut self) {
        shutdown();
        reset_global_for_test();
    }
}

fn wl_fixed(v: f32) -> u32 {
    ((f64::from(v) * 256.0).round() as i32) as u32
}

fn read_wl_str(payload: &[u8], offset: usize) -> Option<String> {
    if payload.len() < offset + 4 {
        return None;
    }
    let len = u32_at(payload, offset) as usize;
    if len == 0 || offset + 4 + len > payload.len() {
        return None;
    }
    Some(String::from_utf8_lossy(&payload[offset + 4..offset + 4 + len - 1]).into_owned())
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

    let mut iov = libc::iovec { iov_base: msg.as_mut_ptr().cast(), iov_len: msg.len() };
    // SAFETY: pure size computation for one `RawFd` ancillary payload.
    let cmsg_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut cmsg_buf = [0usize; 8];
    assert!(cmsg_space <= std::mem::size_of_val(&cmsg_buf));

    // SAFETY: `msghdr` is a POD C struct; zero-init is valid before setting fields.
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    hdr.msg_iov = &mut iov;
    hdr.msg_iovlen = 1 as _;
    hdr.msg_control = cmsg_buf.as_mut_ptr().cast();
    hdr.msg_controllen = cmsg_space as _;

    // SAFETY: `cmsg_buf` is aligned and verified large enough for `cmsg_space`.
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
        // SAFETY: `stream` is an open Unix socket and `hdr` references live stack/vec buffers.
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

struct MockCompositor {
    // Foreign-display guards drop before `host` disconnects `wl_display` (even during unwind).
    _serial_guard: Option<serial_wire::SerialGuard>,
    _cleanup: WireCleanupGuard,
    surface_b: Option<WlSurface>,
    surface_a: Option<WlSurface>,
    compositor: Option<WlCompositor>,
    host_globals: Option<GlobalList>,
    host_queue: Option<EventQueue<HostState>>,
    host: Option<Connection>,
    surface_a_id: u32,
    surface_b_id: u32,
    display_ptr: usize,
    server_write: Option<Arc<Mutex<UnixStream>>>,
    pointer_id: Arc<AtomicU32>,
    device_id: Arc<AtomicU32>,
    offers_known: Arc<Mutex<HashSet<u32>>>,
    next_offer: u32,
    reqs: Arc<Mutex<Vec<WireReq>>>,
    req_rx: mpsc::Receiver<WireReq>,
    server_thread: Option<std::thread::JoinHandle<std::io::Result<()>>>,
}

impl MockCompositor {
    fn start(manager_version: u32) -> std::io::Result<Option<Self>> {
        shutdown();
        reset_global_for_test();
        let (client, mut server_read) = UnixStream::pair()?;
        server_read.set_read_timeout(Some(Duration::from_secs(10)))?;
        let server_write = Arc::new(Mutex::new(server_read.try_clone()?));
        let server_write_srv = Arc::clone(&server_write);
        let pointer_id = Arc::new(AtomicU32::new(0));
        let device_id = Arc::new(AtomicU32::new(0));
        let ptr_srv = Arc::clone(&pointer_id);
        let dev_srv = Arc::clone(&device_id);
        let offers_known = Arc::new(Mutex::new(HashSet::<u32>::new()));
        let offers_srv = Arc::clone(&offers_known);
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
                match server_read.read_exact(&mut header) {
                    Ok(()) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            ErrorKind::UnexpectedEof
                                | ErrorKind::ConnectionReset
                                | ErrorKind::BrokenPipe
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
                server_read.read_exact(&mut payload)?;

                if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                    let reg_id = u32_at(&payload, 0);
                    registries.insert(reg_id);
                    let globals = [
                        (1u32, "wl_seat", 5u32),
                        (2u32, "wl_data_device_manager", manager_version),
                        (3u32, "wl_compositor", 4u32),
                    ];
                    let mut tx = server_write_srv.lock().unwrap();
                    for (name, iface, ver) in globals {
                        let mut p = Vec::new();
                        push_u32(&mut p, name);
                        push_str(&mut p, iface);
                        push_u32(&mut p, ver);
                        send_msg(&mut tx, reg_id, wl_registry::EVT_GLOBAL_OPCODE, &p)?;
                    }
                } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                    let mut tx = server_write_srv.lock().unwrap();
                    send_done(&mut tx, u32_at(&payload, 0), 0)?;
                } else if registries.contains(&sender_id)
                    && opcode == wl_registry::REQ_BIND_OPCODE
                    && payload.len() >= 8
                {
                    let name = u32_at(&payload, 0);
                    let str_len = u32_at(&payload, 4) as usize;
                    let str_padded = (str_len + 3) & !3;
                    let new_id_off = 8 + str_padded + 4;
                    if payload.len() >= new_id_off + 4 {
                        let new_id = u32_at(&payload, new_id_off);
                        match name {
                            1 => {
                                seats.insert(new_id);
                                let mut tx = server_write_srv.lock().unwrap();
                                // wl_seat.capabilities(Pointer = 1)
                                send_msg(
                                    &mut tx,
                                    new_id,
                                    wl_seat::EVT_CAPABILITIES_OPCODE,
                                    &1u32.to_ne_bytes(),
                                )?;
                            }
                            2 => {
                                managers.insert(new_id);
                            }
                            _ => {}
                        }
                    }
                } else if seats.contains(&sender_id)
                    && opcode == wl_seat::REQ_GET_POINTER_OPCODE
                    && payload.len() >= 4
                {
                    ptr_srv.store(u32_at(&payload, 0), Ordering::Release);
                } else if managers.contains(&sender_id)
                    && opcode == wl_data_device_manager::REQ_CREATE_DATA_SOURCE_OPCODE
                    && payload.len() >= 4
                {
                    let src_id = u32_at(&payload, 0);
                    sources.insert(src_id);
                    record(WireReq::CreateSource(src_id));
                } else if managers.contains(&sender_id)
                    && opcode == wl_data_device_manager::REQ_GET_DATA_DEVICE_OPCODE
                    && payload.len() >= 8
                {
                    let dev_id = u32_at(&payload, 0);
                    devices.insert(dev_id);
                    dev_srv.store(dev_id, Ordering::Release);
                } else if devices.contains(&sender_id) {
                    if opcode == wl_data_device::REQ_START_DRAG_OPCODE && payload.len() >= 16 {
                        record(WireReq::StartDrag {
                            source: u32_at(&payload, 0),
                            origin: u32_at(&payload, 4),
                            icon: u32_at(&payload, 8),
                            serial: u32_at(&payload, 12),
                        });
                    } else if opcode == wl_data_device::REQ_RELEASE_OPCODE {
                        record(WireReq::DeviceRelease(sender_id));
                    }
                } else if sources.contains(&sender_id) {
                    match opcode {
                        wl_data_source::REQ_OFFER_OPCODE => {
                            if let Some(mime) = read_wl_str(&payload, 0) {
                                record(WireReq::SourceOffer { source: sender_id, mime });
                            }
                        }
                        wl_data_source::REQ_DESTROY_OPCODE => record(WireReq::SourceDestroy(sender_id)),
                        wl_data_source::REQ_SET_ACTIONS_OPCODE if payload.len() >= 4 => {
                            record(WireReq::SourceSetActions {
                                source: sender_id,
                                actions: u32_at(&payload, 0),
                            });
                        }
                        _ => {}
                    }
                } else if offers_srv.lock().unwrap().contains(&sender_id) {
                    match opcode {
                        wl_data_offer::REQ_ACCEPT_OPCODE if payload.len() >= 8 => {
                            record(WireReq::OfferAccept {
                                offer: sender_id,
                                serial: u32_at(&payload, 0),
                                mime: read_wl_str(&payload, 4),
                            });
                        }
                        wl_data_offer::REQ_RECEIVE_OPCODE => record(WireReq::OfferReceive),
                        wl_data_offer::REQ_DESTROY_OPCODE => record(WireReq::OfferDestroy(sender_id)),
                        wl_data_offer::REQ_FINISH_OPCODE => record(WireReq::OfferFinish(sender_id)),
                        wl_data_offer::REQ_SET_ACTIONS_OPCODE if payload.len() >= 8 => {
                            record(WireReq::OfferSetActions {
                                offer: sender_id,
                                actions: u32_at(&payload, 0),
                                preferred: u32_at(&payload, 4),
                            });
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        });

        let Ok(host) = Connection::from_socket(client) else {
            drop(server_write);
            server_thread.join().ok();
            return Ok(None);
        };
        let cleanup = WireCleanupGuard;
        let (host_globals, mut host_queue) =
            registry_queue_init::<HostState>(&host).expect("host registry init");
        let qh = host_queue.handle();
        let compositor =
            host_globals.bind::<WlCompositor, _, _>(&qh, 1..=4, ()).expect("bind wl_compositor");
        let surface_a = compositor.create_surface(&qh, ());
        let surface_b = compositor.create_surface(&qh, ());
        let surface_a_id = surface_a.id().protocol_id();
        let surface_b_id = surface_b.id().protocol_id();
        host_queue.roundtrip(&mut HostState).expect("initial host roundtrip");

        let display_ptr = host.backend().display_ptr() as usize;
        let serial_guard = serial_wire::attach(display_ptr);
        assert!(serial_guard.is_some(), "serial listener must attach");
        host_queue.roundtrip(&mut HostState).expect("serial bind roundtrip");
        serial_wire::drain_display(display_ptr);
        host_queue.roundtrip(&mut HostState).expect("serial get_pointer roundtrip");

        Ok(Some(Self {
            _serial_guard: serial_guard,
            _cleanup: cleanup,
            surface_b: Some(surface_b),
            surface_a: Some(surface_a),
            compositor: Some(compositor),
            host_globals: Some(host_globals),
            host_queue: Some(host_queue),
            host: Some(host),
            surface_a_id,
            surface_b_id,
            display_ptr,
            server_write: Some(server_write),
            pointer_id,
            device_id,
            offers_known,
            next_offer: SERVER_OFFER_BASE,
            reqs,
            req_rx,
            server_thread: Some(server_thread),
        }))
    }

    fn send(&self, sender: u32, opcode: u16, payload: &[u8]) {
        let mut tx = self.server_write.as_ref().unwrap().lock().unwrap();
        send_msg(&mut tx, sender, opcode, payload).expect("send mock wayland message");
    }

    fn roundtrip(&mut self) {
        self.host_queue.as_mut().expect("host queue").roundtrip(&mut HostState).expect("roundtrip");
    }

    fn sync_and_pump(&mut self) -> bool {
        self.roundtrip();
        let lost = pump_display(self.display_ptr);
        self.roundtrip();
        lost
    }

    fn record_press(&mut self, surface_id: u32, serial: u32) {
        let ptr = self.pointer_id.load(Ordering::Acquire);
        assert_ne!(ptr, 0, "serial listener must have bound wl_pointer");
        let mut enter = Vec::new();
        push_u32(&mut enter, serial.saturating_sub(1));
        push_u32(&mut enter, surface_id);
        push_u32(&mut enter, wl_fixed(10.0));
        push_u32(&mut enter, wl_fixed(10.0));
        self.send(ptr, wl_pointer::EVT_ENTER_OPCODE, &enter);
        let mut btn = Vec::new();
        push_u32(&mut btn, serial);
        push_u32(&mut btn, 1);
        push_u32(&mut btn, 0x110); // BTN_LEFT
        push_u32(&mut btn, 1); // Pressed
        self.send(ptr, wl_pointer::EVT_BUTTON_OPCODE, &btn);
        self.roundtrip();
        serial_wire::drain_display(self.display_ptr);
    }

    fn announce_offer(&mut self, mimes: &[&str], source_actions: Option<u32>, action: Option<u32>) -> u32 {
        let dev = self.device_id.load(Ordering::Acquire);
        assert_ne!(dev, 0, "controller must have bound wl_data_device");
        let offer_id = self.next_offer;
        self.next_offer += 1;
        self.offers_known.lock().unwrap().insert(offer_id);
        self.send(dev, wl_data_device::EVT_DATA_OFFER_OPCODE, &offer_id.to_ne_bytes());
        for mime in mimes {
            let mut p = Vec::new();
            push_str(&mut p, mime);
            self.send(offer_id, wl_data_offer::EVT_OFFER_OPCODE, &p);
        }
        if let Some(bits) = source_actions {
            self.send(offer_id, wl_data_offer::EVT_SOURCE_ACTIONS_OPCODE, &bits.to_ne_bytes());
        }
        if let Some(bit) = action {
            self.send(offer_id, wl_data_offer::EVT_ACTION_OPCODE, &bit.to_ne_bytes());
        }
        offer_id
    }

    fn send_enter(&self, serial: u32, surface_id: u32, x: f32, y: f32, offer_id: u32) {
        let dev = self.device_id.load(Ordering::Acquire);
        let mut p = Vec::new();
        push_u32(&mut p, serial);
        push_u32(&mut p, surface_id);
        push_u32(&mut p, wl_fixed(x));
        push_u32(&mut p, wl_fixed(y));
        push_u32(&mut p, offer_id);
        self.send(dev, wl_data_device::EVT_ENTER_OPCODE, &p);
    }

    fn send_motion(&self, time: u32, x: f32, y: f32) {
        let dev = self.device_id.load(Ordering::Acquire);
        let mut p = Vec::new();
        push_u32(&mut p, time);
        push_u32(&mut p, wl_fixed(x));
        push_u32(&mut p, wl_fixed(y));
        self.send(dev, wl_data_device::EVT_MOTION_OPCODE, &p);
    }

    fn send_leave(&self) {
        let dev = self.device_id.load(Ordering::Acquire);
        self.send(dev, wl_data_device::EVT_LEAVE_OPCODE, &[]);
    }

    fn send_drop(&self) {
        let dev = self.device_id.load(Ordering::Acquire);
        self.send(dev, wl_data_device::EVT_DROP_OPCODE, &[]);
    }

    fn send_offer_action(&self, offer_id: u32, action: u32) {
        self.send(offer_id, wl_data_offer::EVT_ACTION_OPCODE, &action.to_ne_bytes());
    }

    fn send_source_cancelled(&self, source_id: u32) {
        self.send(source_id, wl_data_source::EVT_CANCELLED_OPCODE, &[]);
    }

    fn send_source_finished(&self, source_id: u32) {
        self.send(source_id, wl_data_source::EVT_DND_FINISHED_OPCODE, &[]);
    }

    fn send_source_send(&self, source_id: u32, mime: &str, fd: RawFd) {
        let mut p = Vec::new();
        push_str(&mut p, mime);
        let tx = self.server_write.as_ref().unwrap().lock().unwrap();
        send_msg_with_fd(&tx, source_id, wl_data_source::EVT_SEND_OPCODE, &p, fd)
            .expect("send wl_data_source.send");
    }

    fn wait_req(&self, pred: impl Fn(&WireReq) -> bool, label: &str) -> WireReq {
        if let Some(found) = self.reqs.lock().unwrap().iter().find(|r| pred(r)).cloned() {
            return found;
        }
        let deadline = crate::time::now() + Duration::from_secs(2);
        loop {
            let rem = deadline.saturating_duration_since(crate::time::now());
            match self.req_rx.recv_timeout(rem) {
                Ok(req) if pred(&req) => return req,
                Ok(_) => {}
                Err(err) => panic!("timed out waiting for {label}: {err}"),
            }
        }
    }

    fn teardown(
        &mut self,
        shutdown_server_socket: bool,
    ) -> Option<std::thread::JoinHandle<std::io::Result<()>>> {
        self._serial_guard = None;
        shutdown();
        if let Some(host) = self.host.as_ref() {
            if let Some(s) = self.surface_b.take() { s.destroy(); }
            if let Some(s) = self.surface_a.take() { s.destroy(); }
            if let Some(comp) = self.compositor.take() {
                host.backend().destroy_object(&comp.id()).ok();
            }
            if let Some(globals) = self.host_globals.take() { destroy_globals(host, globals); }
        }
        if let Some(queue) = self.host_queue.as_mut() { queue.flush().ok(); }
        if shutdown_server_socket && let Some(tx) = &self.server_write {
            tx.lock().unwrap_or_else(|e| e.into_inner()).shutdown(std::net::Shutdown::Both).ok();
        }
        self.server_write = None;
        self.host_queue = None;
        self.host = None;
        self.server_thread.take()
    }

    fn finish(mut self, shutdown_server_socket: bool) {
        if let Some(thread) = self.teardown(shutdown_server_socket) {
            thread
                .join()
                .expect("mock compositor thread panicked")
                .expect("mock compositor socket closed cleanly");
        }
    }
}

impl Drop for MockCompositor {
    fn drop(&mut self) {
        if let Some(thread) = self.teardown(true) {
            thread.join().ok();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TabToken(u64);

#[test]
fn cross_window_v3_app_drag_delivers_typed_payload_with_zero_pipe_reads() {
    let Some(mut mock) = MockCompositor::start(3).expect("start mock compositor") else {
        return;
    };
    let wakes = Arc::new(AtomicUsize::new(0));
    let w1 = Arc::clone(&wakes);
    let w2 = Arc::clone(&wakes);
    let _target_a = install_for_display_surface(
        mock.display_ptr,
        mock.surface_a_id,
        Arc::new(move || { w1.fetch_add(1, Ordering::Relaxed); }),
    )
    .expect("install window A");
    let _target_b = install_for_display_surface(
        mock.display_ptr,
        mock.surface_b_id,
        Arc::new(move || { w2.fetch_add(1, Ordering::Relaxed); }),
    )
    .expect("install window B");
    mock.roundtrip();

    // Two headless runtimes with NO screen coordinates (`screen_at` is `None`, like Wayland).
    #[derive(Default)]
    struct SrcState {
        outcomes: Vec<PayloadDragOutcome>,
    }
    #[derive(Default)]
    struct DstState {
        phases: Vec<PayloadHoverPhase>,
        dropped: Vec<(TabToken, f32, f32)>,
    }
    fn src_view(_: &SrcState, _: &mut Cx<SrcState>) -> El {
        el().key("tab")
            .size(100.0, 40.0)
            .on_drag_payload(|_: &SrcState| Some(DragPayload::new(TabToken(77))))
            .on_payload_drag_end(|s: &mut SrcState, outcome, _: &mut Tx| s.outcomes.push(outcome))
    }
    fn dst_view(_: &DstState, _: &mut Cx<DstState>) -> El {
        el().key("dock")
            .size(200.0, 200.0)
            .on_payload_hover(|s: &mut DstState, h, _: &mut Tx| s.phases.push(h.phase()))
            .on_payload_drop_as::<DstState, TabToken>(|s, tok, pt, _| {
                s.dropped.push((tok.clone(), pt.x, pt.y));
            })
    }

    let mut rt_a = Runtime::new(SrcState::default(), src_view, (200.0, 200.0), Env::new(true, 1.0));
    let mut rt_b = Runtime::new(DstState::default(), dst_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    // Press and drag past threshold on Window A.
    mock.record_press(mock.surface_a_id, 42);
    rt_a.pointer_down(10.0, 10.0);
    rt_a.pointer_move(30.0, 10.0);
    rt_a.frame(1.0 / 60.0);
    let drag_id = crate::app_drag::global_id().expect("app_drag must be active");
    assert_eq!(rt_a.core().app_drag_screen_point(30.0, 10.0), None, "Wayland has no screen coords");

    let obj_a = mock.surface_a.as_ref().unwrap().id();
    assert!(begin_app_drag_for_display(mock.display_ptr, mock.surface_a_id, obj_a.clone(), drag_id));
    assert!(
        !begin_app_drag_for_display(mock.display_ptr, mock.surface_a_id, obj_a, drag_id),
        "second begin for same drag_id must be ignored"
    );
    let mime = active_app_drag_mime_for_display(mock.display_ptr).expect("active private mime");
    assert!(mime.starts_with(APP_DRAG_MIME_PREFIX));

    let WireReq::StartDrag { source: src_id, origin, icon, serial } =
        mock.wait_req(|r| matches!(r, WireReq::StartDrag { .. }), "start_drag")
    else {
        unreachable!()
    };
    assert_eq!(origin, mock.surface_a_id);
    assert_eq!(icon, 0);
    assert_eq!(serial, 42);
    assert!(mock.reqs.lock().unwrap().contains(&WireReq::CreateSource(src_id)));
    assert!(mock.reqs.lock().unwrap().contains(&WireReq::SourceOffer {
        source: src_id,
        mime: mime.clone(),
    }));
    assert!(mock.reqs.lock().unwrap().contains(&WireReq::SourceSetActions {
        source: src_id,
        actions: APP_DRAG_ACTIONS,
    }));

    // Compositor delivers offer to Window A, then moves to Window B with two motions (coalesced).
    assert!(super::super::needs_wayland_wake());
    let offer_a = mock.announce_offer(&[&mime], Some(APP_DRAG_ACTIONS), Some(DND_ACTION_MOVE));
    mock.send_enter(100, mock.surface_a_id, 30.0, 10.0, offer_a);
    assert!(!mock.sync_and_pump());
    assert!(super::super::has_pending_wayland_events(), "queued AppDragStep must request wake");
    assert_eq!(
        take_app_drag_for_display(mock.display_ptr, mock.surface_a_id),
        vec![AppDragStep::Hover { drag_id, at: (30.0, 10.0) }]
    );
    assert!(!super::super::has_pending_wayland_events());
    assert!(take_file_steps_for_display(mock.display_ptr, mock.surface_a_id).is_empty());

    mock.send_leave();
    let offer_b = mock.announce_offer(&[&mime], Some(APP_DRAG_ACTIONS), None);
    mock.send_enter(101, mock.surface_b_id, 50.0, 60.0, offer_b);
    mock.send_offer_action(offer_b, DND_ACTION_MOVE);
    mock.send_motion(10, 70.0, 80.0);
    mock.send_motion(20, 75.5, 85.25);
    assert!(!mock.sync_and_pump());

    assert_eq!(
        take_app_drag_for_display(mock.display_ptr, mock.surface_a_id),
        vec![AppDragStep::Leave { drag_id }]
    );
    rt_a.pointer_leave();
    let steps_b = take_app_drag_for_display(mock.display_ptr, mock.surface_b_id);
    assert_eq!(steps_b, vec![AppDragStep::Hover { drag_id, at: (75.5, 85.25) }]);
    rt_b.pointer_move(75.5, 85.25);
    rt_b.frame(1.0 / 60.0);
    assert_eq!(rt_b.state.phases, vec![PayloadHoverPhase::Enter]);

    // Drop on Window B.
    mock.send_drop();
    assert!(!mock.sync_and_pump());
    assert_eq!(
        take_app_drag_for_display(mock.display_ptr, mock.surface_b_id),
        vec![AppDragStep::Drop { drag_id, at: (75.5, 85.25) }]
    );
    rt_b.pointer_up(75.5, 85.25);
    rt_b.frame(2.0 / 60.0);
    rt_a.frame(2.0 / 60.0);

    assert_eq!(rt_b.state.dropped, vec![(TabToken(77), 75.5, 85.25)]);
    assert_eq!(rt_a.state.outcomes, vec![PayloadDragOutcome::Dropped]);

    // Verify wire protocol: offer finished + destroyed, ZERO pipe receives.
    let _ = mock.wait_req(|r| *r == WireReq::OfferFinish(offer_b), "offer.finish");
    let _ = mock.wait_req(|r| *r == WireReq::OfferDestroy(offer_b), "offer.destroy");
    assert!(
        !mock.reqs.lock().unwrap().contains(&WireReq::OfferReceive),
        "private app_drag must never invoke wl_data_offer.receive"
    );

    // Compositor finishes source -> source destroyed, no spurious End step on Window A.
    mock.send_source_finished(src_id);
    assert!(!mock.sync_and_pump());
    let _ = mock.wait_req(|r| *r == WireReq::SourceDestroy(src_id), "source.destroy");
    assert!(take_app_drag_for_display(mock.display_ptr, mock.surface_a_id).is_empty());
    assert!(!has_active_app_drag_for_display(mock.display_ptr));

    drop(_target_b);
    drop(_target_a);
    mock.finish(false);
}

#[test]
fn release_outside_foreign_mime_rejection_and_external_send_eof() {
    let Some(mut mock) = MockCompositor::start(3).expect("start mock compositor") else {
        return;
    };
    let _target_a =
        install_for_display_surface(mock.display_ptr, mock.surface_a_id, Arc::new(|| {}))
            .expect("install window A");
    mock.roundtrip();

    // 1. Foreign Rune process MIME must be rejected without queueing app_drag or file steps.
    let foreign_mime = format!("{APP_DRAG_MIME_PREFIX}deadbeef-1234-99");
    let foreign_offer = mock.announce_offer(&[&foreign_mime], Some(DND_ACTION_COPY), None);
    mock.send_enter(1, mock.surface_a_id, 12.0, 12.0, foreign_offer);
    assert!(!mock.sync_and_pump());
    let _ = mock.wait_req(
        |r| *r == WireReq::OfferAccept { offer: foreign_offer, serial: 1, mime: None },
        "reject foreign mime",
    );
    let _ = mock.wait_req(
        |r| {
            *r == WireReq::OfferSetActions {
                offer: foreign_offer,
                actions: DND_ACTION_NONE,
                preferred: DND_ACTION_NONE,
            }
        },
        "clear actions on foreign mime",
    );
    assert!(take_app_drag_for_display(mock.display_ptr, mock.surface_a_id).is_empty());
    assert!(take_file_steps_for_display(mock.display_ptr, mock.surface_a_id).is_empty());
    mock.send_leave();
    assert!(!mock.sync_and_pump());

    // 2. Start our own drag, test external wl_data_source.send returns immediate 0-byte EOF,
    //    then leave + cancelled -> End { outside: true }.
    let drag_id = alloc_drag_id();
    mock.record_press(mock.surface_a_id, 77);
    let obj_a = mock.surface_a.as_ref().unwrap().id();
    assert!(begin_app_drag_for_display(mock.display_ptr, mock.surface_a_id, obj_a.clone(), drag_id));
    let mime = active_app_drag_mime_for_display(mock.display_ptr).expect("active mime");
    let WireReq::StartDrag { source: src_id, .. } =
        mock.wait_req(|r| matches!(r, WireReq::StartDrag { .. }), "start_drag")
    else {
        unreachable!()
    };

    let (read_fd, write_fd) = make_pipe().expect("make pipe");
    mock.send_source_send(src_id, &mime, write_fd.as_raw_fd());
    drop(write_fd);
    assert!(!mock.sync_and_pump());
    let mut file = std::fs::File::from(read_fd);
    let mut buf = Vec::new();
    let n = file.read_to_end(&mut buf).expect("read external send pipe");
    assert_eq!(n, 0, "external wl_data_source.send must close immediately with 0 bytes");

    let offer = mock.announce_offer(&[&mime], Some(APP_DRAG_ACTIONS), Some(DND_ACTION_MOVE));
    mock.send_enter(2, mock.surface_a_id, 5.0, 5.0, offer);
    assert!(!mock.sync_and_pump());
    let _ = take_app_drag_for_display(mock.display_ptr, mock.surface_a_id);
    mock.send_leave();
    assert!(!mock.sync_and_pump());
    assert_eq!(
        take_app_drag_for_display(mock.display_ptr, mock.surface_a_id),
        vec![AppDragStep::Leave { drag_id }]
    );

    mock.send_source_cancelled(src_id);
    assert!(!mock.sync_and_pump());
    assert_eq!(
        take_app_drag_for_display(mock.display_ptr, mock.surface_a_id),
        vec![AppDragStep::End { drag_id, outside: true }]
    );
    let _ = mock.wait_req(|r| *r == WireReq::SourceDestroy(src_id), "source.destroy");
    assert!(
        !begin_app_drag_for_display(mock.display_ptr, mock.surface_a_id, obj_a, drag_id),
        "must not restart cancelled drag_id before global_id clears"
    );

    drop(_target_a);
    mock.finish(false);
}

#[test]
fn local_cancel_and_v3_drop_without_final_action_skip_finish() {
    let Some(mut mock) = MockCompositor::start(3).expect("start mock compositor") else {
        return;
    };
    let _target_a =
        install_for_display_surface(mock.display_ptr, mock.surface_a_id, Arc::new(|| {}))
            .expect("install A");
    let _target_b =
        install_for_display_surface(mock.display_ptr, mock.surface_b_id, Arc::new(|| {}))
            .expect("install B");
    mock.roundtrip();

    // Local cancellation (e.g. Escape key delivered to runtime).
    let d1 = alloc_drag_id();
    mock.record_press(mock.surface_a_id, 10);
    let obj_a = mock.surface_a.as_ref().unwrap().id();
    assert!(begin_app_drag_for_display(mock.display_ptr, mock.surface_a_id, obj_a.clone(), d1));
    let m1 = active_app_drag_mime_for_display(mock.display_ptr).expect("mime 1");
    let WireReq::StartDrag { source: s1, .. } =
        mock.wait_req(|r| matches!(r, WireReq::StartDrag { .. }), "start_drag 1")
    else {
        unreachable!()
    };
    let o1 = mock.announce_offer(&[&m1], Some(APP_DRAG_ACTIONS), Some(DND_ACTION_MOVE));
    mock.send_enter(1, mock.surface_b_id, 20.0, 20.0, o1);
    assert!(!mock.sync_and_pump());
    let _ = take_app_drag_for_display(mock.display_ptr, mock.surface_b_id);

    sync_app_drag_for_display(mock.display_ptr, None);
    mock.roundtrip();
    assert_eq!(
        take_app_drag_for_display(mock.display_ptr, mock.surface_b_id),
        vec![AppDragStep::Leave { drag_id: d1 }]
    );
    assert!(take_app_drag_for_display(mock.display_ptr, mock.surface_a_id).is_empty());
    let _ = mock.wait_req(|r| *r == WireReq::OfferDestroy(o1), "destroy o1");
    let _ = mock.wait_req(|r| *r == WireReq::SourceDestroy(s1), "destroy s1");

    // v3 drop with SelectedAction::None must NOT send wl_data_offer.finish().
    let d2 = alloc_drag_id();
    mock.record_press(mock.surface_a_id, 11);
    assert!(begin_app_drag_for_display(mock.display_ptr, mock.surface_a_id, obj_a, d2));
    let m2 = active_app_drag_mime_for_display(mock.display_ptr).expect("mime 2");
    let o2 = mock.announce_offer(&[&m2], Some(APP_DRAG_ACTIONS), None);
    mock.send_enter(2, mock.surface_b_id, 15.0, 25.0, o2);
    mock.send_drop();
    assert!(!mock.sync_and_pump());
    let steps = take_app_drag_for_display(mock.display_ptr, mock.surface_b_id);
    assert_eq!(
        steps,
        vec![
            AppDragStep::Hover { drag_id: d2, at: (15.0, 25.0) },
            AppDragStep::Drop { drag_id: d2, at: (15.0, 25.0) },
        ]
    );
    let _ = mock.wait_req(|r| *r == WireReq::OfferDestroy(o2), "destroy o2");
    assert!(
        !mock.reqs.lock().unwrap().contains(&WireReq::OfferFinish(o2)),
        "must not call wl_data_offer.finish when selected action is None"
    );

    drop(_target_b);
    drop(_target_a);
    mock.finish(false);
}

#[test]
fn v2_compositor_omits_v3_requests_and_destroys_source_on_drop() {
    let Some(mut mock) = MockCompositor::start(2).expect("start v2 mock compositor") else {
        return;
    };
    let _target_a =
        install_for_display_surface(mock.display_ptr, mock.surface_a_id, Arc::new(|| {}))
            .expect("install A");
    let _target_b =
        install_for_display_surface(mock.display_ptr, mock.surface_b_id, Arc::new(|| {}))
            .expect("install B");
    mock.roundtrip();

    let drag_id = alloc_drag_id();
    mock.record_press(mock.surface_a_id, 55);
    let obj_a = mock.surface_a.as_ref().unwrap().id();
    assert!(begin_app_drag_for_display(mock.display_ptr, mock.surface_a_id, obj_a, drag_id));
    let mime = active_app_drag_mime_for_display(mock.display_ptr).expect("mime");
    let WireReq::StartDrag { source: src_id, .. } =
        mock.wait_req(|r| matches!(r, WireReq::StartDrag { .. }), "v2 start_drag")
    else {
        unreachable!()
    };
    let offer = mock.announce_offer(&[&mime], None, None);
    mock.send_enter(9, mock.surface_b_id, 33.0, 44.0, offer);
    mock.send_drop();
    assert!(!mock.sync_and_pump());

    let steps = take_app_drag_for_display(mock.display_ptr, mock.surface_b_id);
    assert_eq!(
        steps,
        vec![
            AppDragStep::Hover { drag_id, at: (33.0, 44.0) },
            AppDragStep::Drop { drag_id, at: (33.0, 44.0) },
        ]
    );
    let _ = mock.wait_req(|r| *r == WireReq::OfferDestroy(offer), "v2 offer destroy");
    let _ = mock.wait_req(|r| *r == WireReq::SourceDestroy(src_id), "v2 source destroy");
    let recorded = mock.reqs.lock().unwrap().clone();
    assert!(!recorded.iter().any(|r| matches!(
        r,
        WireReq::SourceSetActions { .. } | WireReq::OfferSetActions { .. } | WireReq::OfferFinish(_)
    )));
    assert_eq!(APP_DRAG_PREFERRED_ACTION, DND_ACTION_MOVE);

    drop(_target_b);
    drop(_target_a);
    mock.finish(false);
}

#[test]
fn dead_foreign_display_skips_app_drag_proxy_destruction() {
    let Some(mut mock) = MockCompositor::start(3).expect("start mock compositor") else {
        return;
    };
    let target_a =
        install_for_display_surface(mock.display_ptr, mock.surface_a_id, Arc::new(|| {}))
            .expect("install A");
    mock.roundtrip();

    let drag_id = alloc_drag_id();
    mock.record_press(mock.surface_a_id, 88);
    let obj_a = mock.surface_a.as_ref().unwrap().id();
    assert!(begin_app_drag_for_display(mock.display_ptr, mock.surface_a_id, obj_a, drag_id));
    let WireReq::StartDrag { source: src_id, .. } =
        mock.wait_req(|r| matches!(r, WireReq::StartDrag { .. }), "start_drag")
    else {
        unreachable!()
    };

    // Simulate winit closing/losing the foreign wl_display (#3776).
    mark_display_dead(mock.display_ptr);
    assert!(pump_display(mock.display_ptr), "pump must report lost on dead display");
    assert_eq!(
        take_app_drag_for_display(mock.display_ptr, mock.surface_a_id),
        vec![AppDragStep::End { drag_id, outside: false }]
    );
    drop(target_a);
    mock.roundtrip();
    let recorded = mock.reqs.lock().unwrap().clone();
    assert!(
        !recorded.contains(&WireReq::SourceDestroy(src_id)),
        "dead foreign display must forget wl_data_source instead of calling destroy"
    );
    assert!(
        !recorded.iter().any(|r| matches!(r, WireReq::DeviceRelease(_))),
        "dead foreign display must not release wl_data_device"
    );
    mock.finish(true);
}
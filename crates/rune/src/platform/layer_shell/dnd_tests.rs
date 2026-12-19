use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune_wayland::Connection;
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::{Input, LayerSurface};
use crate::drag_out::{DragImage, DragItem, DragOutStart, DragOutcome};
use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::wayland::pipe::ReadOutcome;
use crate::platform::wayland::pipe::unix::{CancelToken, make_pipe, read_fd_bounded};
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::window::FileStep;
use crate::{KeyPolicy, OverlayInput, OverlayOptions};

pub(super) fn placement() -> Placement {
    Placement {
        size: (320.0, 120.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    }
}

pub(super) fn fixed_u32(v: f32) -> u32 {
    ((v * 256.0) as i32) as u32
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
    // SAFETY: pure size calculation for one RawFd ancillary payload.
    let cmsg_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut cmsg_buf = [0usize; 8];
    assert!(cmsg_space <= std::mem::size_of_val(&cmsg_buf));
    // SAFETY: POD C struct zero-initialization.
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    hdr.msg_iov = &mut iov;
    hdr.msg_iovlen = 1 as _;
    hdr.msg_control = cmsg_buf.as_mut_ptr().cast();
    hdr.msg_controllen = cmsg_space as _;
    // SAFETY: cmsg_buf is properly aligned and sized for cmsg_space.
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
        // SAFETY: stream and hdr buffers are live.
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

/// Reads bytes and any SCM_RIGHTS fds from `stream` into `buf` and `fds`.
#[allow(unsafe_code)]
fn recv_chunk(stream: &UnixStream, buf: &mut Vec<u8>, fds: &mut Vec<OwnedFd>) -> std::io::Result<usize> {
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
                let data_len = ((*cmsg).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
                let count = data_len / std::mem::size_of::<RawFd>();
                let ptr = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                for i in 0..count {
                    let raw = ptr.add(i).read_unaligned();
                    fds.push(OwnedFd::from_raw_fd(raw));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&hdr, cmsg);
        }
    }
    Ok(n)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DndWire {
    Bind { iface: String, version: u32 },
    GetDataDevice { device_id: u32, seat_id: u32 },
    DataDeviceRelease { device_id: u32 },
    OfferAccept { offer_id: u32, serial: u32, mime: Option<String> },
    OfferSetActions { offer_id: u32, actions: u32, preferred: u32 },
    OfferReceive { offer_id: u32, mime: String },
    OfferFinish { offer_id: u32 },
    OfferDestroy { offer_id: u32 },
    CreateDataSource { source_id: u32 },
    SourceOffer { source_id: u32, mime: String },
    SourceSetActions { source_id: u32, actions: u32 },
    SourceDestroy { source_id: u32 },
    StartDrag { device_id: u32, source_id: u32, origin_id: u32, icon_id: u32, serial: u32 },
    ViewportSetDestination { width: i32, height: i32 },
}

#[derive(Default)]
pub(super) struct ServerState {
    pub(super) events: Vec<DndWire>,
    surface_id: u32,
    pub(super) surface_ids: Vec<u32>,
    pointer_id: u32,
    keyboard_id: u32,
    pub(super) data_device_id: u32,
    source_id: u32,
    receive_payload: Option<Vec<u8>>,
}

pub(super) struct WireLog {
    pub(super) shared: Mutex<ServerState>,
    notify: Condvar,
}

impl WireLog {
    fn new(receive_payload: Option<Vec<u8>>) -> Self {
        Self {
            shared: Mutex::new(ServerState { receive_payload, ..ServerState::default() }),
            notify: Condvar::new(),
        }
    }

    fn update(&self, f: impl FnOnce(&mut ServerState)) {
        let mut s = self.shared.lock().unwrap();
        f(&mut s);
        self.notify.notify_all();
    }

    pub(super) fn wait_for(&self, pred: impl Fn(&ServerState) -> bool) -> Vec<DndWire> {
        let deadline = crate::time::now() + Duration::from_secs(2);
        let mut s = self.shared.lock().unwrap();
        while !pred(&s) {
            let Some(rem) = deadline.checked_duration_since(crate::time::now()) else {
                panic!("timed out waiting for wire event; got: {:?}", s.events);
            };
            let (next, _) = self.notify.wait_timeout(s, rem).unwrap();
            s = next;
        }
        s.events.clone()
    }
}

pub(super) fn spawn_dnd_compositor(
    server: UnixStream,
    ddm_version: u32,
    receive_payload: Option<Vec<u8>>,
) -> (Arc<WireLog>, UnixStream, std::thread::JoinHandle<()>) {
    let tx = server.try_clone().expect("clone server");
    let log = Arc::new(WireLog::new(receive_payload));
    let out = log.clone();
    let handle = std::thread::spawn(move || {
        let mut srv_write = server.try_clone().expect("clone write");
        let mut buf = Vec::new();
        let mut fds = Vec::new();
        let mut registries = HashSet::<u32>::new();
        let mut compositors = HashSet::<u32>::new();
        let mut shells = HashSet::<u32>::new();
        let mut seats = HashSet::<u32>::new();
        let mut ddms = HashSet::<u32>::new();
        let mut shms = HashSet::<u32>::new();
        let mut devices = HashSet::<u32>::new();
        let mut sources = HashSet::<u32>::new();
        let mut viewporters = HashSet::<u32>::new();
        let mut viewports = HashSet::<u32>::new();
        let mut offer_ids: HashSet<u32> =
            HashSet::from([0xff00_0000, 0xff00_0001, 0xff00_0002, 0xff00_0003]);
        let mut layer_surfaces = HashMap::<u32, u32>::new();

        while let Ok(n) = recv_chunk(&server, &mut buf, &mut fds) {
            if n == 0 {
                break;
            }
            while buf.len() >= 8 {
                let sender = u32_at(&buf, 0);
                let word1 = u32_at(&buf, 4);
                let size = (word1 >> 16) as usize;
                let opcode = (word1 & 0xffff) as u16;
                if size < 8 || buf.len() < size {
                    break;
                }
                let payload = buf[8..size].to_vec();
                buf.drain(..size);

                if sender == 1 && opcode == 1 && payload.len() >= 4 {
                    let reg = u32_at(&payload, 0);
                    registries.insert(reg);
                    let globals: &[(u32, &str, u32)] = &[
                        (1, "wl_compositor", 6),
                        (2, "zwlr_layer_shell_v1", 4),
                        (3, "wl_seat", 8),
                        (4, "wl_data_device_manager", ddm_version),
                        (5, "wl_shm", 2),
                        (6, "wp_viewporter", 1),
                    ];
                    for &(name, iface, ver) in globals {
                        let mut p = Vec::new();
                        push_u32(&mut p, name);
                        push_str(&mut p, iface);
                        push_u32(&mut p, ver);
                        send_msg(&mut srv_write, reg, 0, &p).ok();
                    }
                } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                    let cb = u32_at(&payload, 0);
                    send_msg(&mut srv_write, cb, 0, &0u32.to_ne_bytes()).ok();
                } else if registries.contains(&sender) && opcode == 0 && payload.len() >= 8 {
                    let Some((iface, after)) = str_at(&payload, 4) else { continue };
                    if payload.len() < after + 8 { continue; }
                    let ver = u32_at(&payload, after);
                    let new_id = u32_at(&payload, after + 4);
                    out.update(|s| s.events.push(DndWire::Bind { iface: iface.clone(), version: ver }));
                    match iface.as_str() {
                        "wl_compositor" => { compositors.insert(new_id); }
                        "zwlr_layer_shell_v1" => { shells.insert(new_id); }
                        "wl_seat" => {
                            seats.insert(new_id);
                            // Pointer (1) | Keyboard (2) | Touch (4)
                            send_msg(&mut srv_write, new_id, 0, &7u32.to_ne_bytes()).ok();
                        }
                        "wl_data_device_manager" => { ddms.insert(new_id); }
                        "wl_shm" => { shms.insert(new_id); }
                        "wp_viewporter" => { viewporters.insert(new_id); }
                        _ => {}
                    }
                } else if compositors.contains(&sender) && opcode == 0 && payload.len() >= 4 {
                    let sid = u32_at(&payload, 0);
                    out.update(|s| {
                        if s.surface_id == 0 {
                            s.surface_id = sid;
                        }
                        s.surface_ids.push(sid);
                    });
                } else if shms.contains(&sender) && opcode == 0 {
                    // wl_shm.create_pool carries an SCM_RIGHTS memfd; pop it so fd queue stays aligned.
                    if !fds.is_empty() {
                        drop(fds.remove(0));
                    }
                } else if shells.contains(&sender) && opcode == 0 && payload.len() >= 12 {
                    let lid = u32_at(&payload, 0);
                    let sid = u32_at(&payload, 4);
                    layer_surfaces.insert(lid, sid);
                    let mut cfg = Vec::new();
                    push_u32(&mut cfg, 1);
                    push_u32(&mut cfg, 320);
                    push_u32(&mut cfg, 120);
                    send_msg(&mut srv_write, lid, 0, &cfg).ok();
                } else if seats.contains(&sender) && payload.len() >= 4 {
                    let id = u32_at(&payload, 0);
                    match opcode {
                        0 => out.update(|s| s.pointer_id = id),
                        1 => out.update(|s| s.keyboard_id = id),
                        _ => {}
                    }
                } else if ddms.contains(&sender) && payload.len() >= 4 {
                    match opcode {
                        0 => {
                            let src_id = u32_at(&payload, 0);
                            sources.insert(src_id);
                            out.update(|s| {
                                s.source_id = src_id;
                                s.events.push(DndWire::CreateDataSource { source_id: src_id });
                            });
                        }
                        1 if payload.len() >= 8 => {
                            let dev_id = u32_at(&payload, 0);
                            let seat_id = u32_at(&payload, 4);
                            devices.insert(dev_id);
                            out.update(|s| {
                                if s.data_device_id == 0 {
                                    s.data_device_id = dev_id;
                                }
                                s.events.push(DndWire::GetDataDevice { device_id: dev_id, seat_id });
                            });
                        }
                        _ => {}
                    }
                } else if devices.contains(&sender) {
                    match opcode {
                        0 if payload.len() >= 16 => {
                            let source_id = u32_at(&payload, 0);
                            let origin_id = u32_at(&payload, 4);
                            let icon_id = u32_at(&payload, 8);
                            let serial = u32_at(&payload, 12);
                            out.update(|s| {
                                s.events.push(DndWire::StartDrag {
                                    device_id: sender,
                                    source_id,
                                    origin_id,
                                    icon_id,
                                    serial,
                                });
                            });
                        }
                        2 => {
                            out.update(|s| s.events.push(DndWire::DataDeviceRelease { device_id: sender }));
                        }
                        _ => {}
                    }
                } else if sources.contains(&sender) {
                    match opcode {
                        0 => {
                            if let Some((mime, _)) = str_at(&payload, 0) {
                                out.update(|s| s.events.push(DndWire::SourceOffer { source_id: sender, mime }));
                            }
                        }
                        1 => {
                            out.update(|s| s.events.push(DndWire::SourceDestroy { source_id: sender }));
                        }
                        2 if payload.len() >= 4 => {
                            let actions = u32_at(&payload, 0);
                            out.update(|s| s.events.push(DndWire::SourceSetActions { source_id: sender, actions }));
                        }
                        _ => {}
                    }
                } else if viewporters.contains(&sender) && opcode == 1 && payload.len() >= 4 {
                    viewports.insert(u32_at(&payload, 0));
                } else if viewports.contains(&sender) && opcode == 2 && payload.len() >= 8 {
                    let w = u32_at(&payload, 0) as i32;
                    let h = u32_at(&payload, 4) as i32;
                    out.update(|s| s.events.push(DndWire::ViewportSetDestination { width: w, height: h }));
                } else if offer_ids.contains(&sender) {
                    match opcode {
                        0 if payload.len() >= 8 => {
                            let serial = u32_at(&payload, 0);
                            let mime = str_at(&payload, 4).map(|(s, _)| s);
                            out.update(|s| s.events.push(DndWire::OfferAccept { offer_id: sender, serial, mime }));
                        }
                        1 => {
                            let mime = str_at(&payload, 0).map(|(s, _)| s).unwrap_or_default();
                            let fd = (!fds.is_empty()).then(|| fds.remove(0));
                            let bytes = out.shared.lock().unwrap().receive_payload.clone();
                            if let (Some(fd), Some(bytes)) = (fd, bytes) {
                                let mut file = std::fs::File::from(fd);
                                file.write_all(&bytes).ok();
                            }
                            out.update(|s| s.events.push(DndWire::OfferReceive { offer_id: sender, mime }));
                        }
                        2 => {
                            offer_ids.remove(&sender);
                            out.update(|s| s.events.push(DndWire::OfferDestroy { offer_id: sender }));
                        }
                        3 => {
                            out.update(|s| s.events.push(DndWire::OfferFinish { offer_id: sender }));
                        }
                        4 if payload.len() >= 8 => {
                            let actions = u32_at(&payload, 0);
                            let preferred = u32_at(&payload, 4);
                            out.update(|s| {
                                s.events.push(DndWire::OfferSetActions { offer_id: sender, actions, preferred });
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
    });
    (log, tx, handle)
}

#[test]
fn layer_shell_v1_data_device_is_destroyed_client_side_and_shm_is_not_bound_eagerly() {
    let (client, server) = UnixStream::pair().expect("socketpair");
    let (log, tx, handle) = spawn_dnd_compositor(server, 1, None);
    let conn = Connection::from_socket(client).expect("wayland conn");
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ));
    let opts = OverlayOptions { input: OverlayInput::All, ..Default::default() };
    let mut layer = LayerSurface::new(display, "dnd-v1", placement(), true, &opts, None, false).unwrap();

    let events = log.wait_for(|s| s.data_device_id != 0);
    assert!(events.iter().any(|e| matches!(e, DndWire::Bind { iface, version: 1 } if iface == "wl_data_device_manager")));
    assert!(!events.iter().any(|e| matches!(e, DndWire::Bind { iface, .. } if iface == "wl_shm")),
        "wl_shm must NOT be bound until a drag icon needs it");

    host_read_once(&conn);
    let _ = layer.dispatch();
    drop(layer);

    // Sync roundtrip to flush teardown, then verify v1 never sent wl_data_device.release.
    let mut q = conn.new_event_queue::<()>();
    q.roundtrip(&mut ()).ok();
    let events = log.shared.lock().unwrap().events.clone();
    assert!(!events.iter().any(|e| matches!(e, DndWire::DataDeviceRelease { .. })),
        "wl_data_device v1 has no release request and must be destroyed client-side");

    drop(q);
    drop(conn);
    drop(tx);
    handle.join().ok();
}

#[test]
fn layer_shell_file_drop_delivers_hover_move_and_drop_and_rejects_non_uri_offers() {
    let (client, server) = UnixStream::pair().expect("socketpair");
    let (log, mut tx, handle) = spawn_dnd_compositor(server, 3, Some(b"file:///tmp/photo.png\r\n".to_vec()));
    let conn = Connection::from_socket(client).expect("wayland conn");
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ));
    let opts = OverlayOptions { input: OverlayInput::All, ..Default::default() };
    let mut layer = LayerSurface::new(display, "dnd-drop", placement(), true, &opts, None, false).unwrap();

    log.wait_for(|s| s.data_device_id != 0 && s.surface_id != 0);
    let (dev_id, surface_id) = {
        let s = log.shared.lock().unwrap();
        (s.data_device_id, s.surface_id)
    };

    // 1. Send an unsupported offer (application/octet-stream only) -> rejected with accept(None) + set_actions(0, 0).
    let bad_offer = 0xff00_0000u32;
    send_msg(&mut tx, dev_id, 0, &bad_offer.to_ne_bytes()).unwrap(); // data_offer
    let mut p = Vec::new();
    push_str(&mut p, "application/octet-stream");
    send_msg(&mut tx, bad_offer, 0, &p).unwrap(); // offer
    let mut enter = Vec::new();
    push_u32(&mut enter, 10); // serial
    push_u32(&mut enter, surface_id);
    push_u32(&mut enter, fixed_u32(15.0));
    push_u32(&mut enter, fixed_u32(25.0));
    push_u32(&mut enter, bad_offer);
    send_msg(&mut tx, dev_id, 1, &enter).unwrap(); // enter
    host_read_once(&conn);
    let changes = layer.dispatch();
    assert!(!changes.input.iter().any(|i| matches!(i, Input::FileDrop(_))));
    log.wait_for(|s| {
        s.events.iter().any(|e| matches!(e, DndWire::OfferAccept { offer_id, mime: None, .. } if *offer_id == bad_offer))
            && s.events.iter().any(|e| matches!(
                e,
                DndWire::OfferSetActions { offer_id, actions: 0, preferred: 0 } if *offer_id == bad_offer
            ))
    });

    // 2. Send a text/uri-list offer with Copy action -> Enter, Motion, Drop.
    let good_offer = 0xff00_0001u32;
    send_msg(&mut tx, dev_id, 0, &good_offer.to_ne_bytes()).unwrap(); // data_offer
    let mut p = Vec::new();
    push_str(&mut p, "text/uri-list");
    send_msg(&mut tx, good_offer, 0, &p).unwrap(); // offer
    send_msg(&mut tx, good_offer, 2, &1u32.to_ne_bytes()).unwrap(); // action(Copy)
    let mut enter = Vec::new();
    push_u32(&mut enter, 11);
    push_u32(&mut enter, surface_id);
    push_u32(&mut enter, fixed_u32(30.0));
    push_u32(&mut enter, fixed_u32(40.0));
    push_u32(&mut enter, good_offer);
    send_msg(&mut tx, dev_id, 1, &enter).unwrap(); // enter
    host_read_once(&conn);
    let _ = layer.dispatch();

    // Wait for background reader to receive the pipe payload from mock server.
    log.wait_for(|s| s.events.iter().any(|e| matches!(e, DndWire::OfferReceive { offer_id, .. } if *offer_id == good_offer)));
    let mut got_enter = false;
    for _ in 0..40 {
        let changes = layer.dispatch();
        if changes.input.iter().any(|i| matches!(
            i,
            Input::FileDrop(FileStep::EnterWith { paths, at: (x, y), .. })
                if *paths == vec![PathBuf::from("/tmp/photo.png")] && (*x, *y) == (30.0, 40.0)
        )) {
            got_enter = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(got_enter, "layer surface must emit FileStep::Enter after reading text/uri-list");

    // Motion + Drop.
    let mut motion = Vec::new();
    push_u32(&mut motion, 100);
    push_u32(&mut motion, fixed_u32(55.0));
    push_u32(&mut motion, fixed_u32(65.0));
    send_msg(&mut tx, dev_id, 3, &motion).unwrap(); // motion
    send_msg(&mut tx, dev_id, 4, &[]).unwrap(); // drop
    host_read_once(&conn);
    let changes = layer.dispatch();
    assert!(changes.input.iter().any(|i| matches!(
        i,
        Input::FileDrop(FileStep::DropWith { paths, at: (x, y), operation: Some(crate::DragOperation::Copy), .. })
            if *paths == vec![PathBuf::from("/tmp/photo.png")] && (*x, *y) == (55.0, 65.0)
    )));
    log.wait_for(|s| {
        s.events.iter().any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == good_offer))
            && s.events.iter().any(|e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == good_offer))
    });

    // Drop layer surface -> v3 data device sends release.
    drop(layer);
    log.wait_for(|s| s.events.iter().any(|e| matches!(e, DndWire::DataDeviceRelease { device_id } if *device_id == dev_id)));

    drop(conn);
    drop(tx);
    handle.join().ok();
}

#[test]
fn layer_shell_drag_out_uses_press_serial_viewport_icon_streams_pipe_and_reports_outcome() {
    let (client, server) = UnixStream::pair().expect("socketpair");
    let (log, mut tx, handle) = spawn_dnd_compositor(server, 3, None);
    let conn = Connection::from_socket(client).expect("wayland conn");
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ));
    let opts = OverlayOptions {
        input: OverlayInput::All,
        keys: KeyPolicy::OnDemand,
        ..Default::default()
    };
    let mut layer = LayerSurface::new(display, "dnd-src", placement(), true, &opts, None, false).unwrap();

    log.wait_for(|s| s.data_device_id != 0 && s.surface_id != 0);
    host_read_once(&conn);
    let _ = layer.dispatch();
    log.wait_for(|s| s.pointer_id != 0 && s.keyboard_id != 0);
    let (surface_id, pointer_id, keyboard_id) = {
        let s = log.shared.lock().unwrap();
        (s.surface_id, s.pointer_id, s.keyboard_id)
    };

    // Pointer enters surface and presses BTN_LEFT with serial 77; a later keyboard enter + key
    // press (serial 99) must NOT overwrite the pointer press serial for start_drag.
    let mut ptr_enter = Vec::new();
    push_u32(&mut ptr_enter, 70);
    push_u32(&mut ptr_enter, surface_id);
    push_u32(&mut ptr_enter, fixed_u32(20.0));
    push_u32(&mut ptr_enter, fixed_u32(20.0));
    send_msg(&mut tx, pointer_id, 0, &ptr_enter).unwrap();
    let mut ptr_btn = Vec::new();
    push_u32(&mut ptr_btn, 77); // serial
    push_u32(&mut ptr_btn, 100); // time
    push_u32(&mut ptr_btn, 272); // BTN_LEFT
    push_u32(&mut ptr_btn, 1); // pressed
    send_msg(&mut tx, pointer_id, 3, &ptr_btn).unwrap();
    let mut kbd_enter = Vec::new();
    push_u32(&mut kbd_enter, 98);
    push_u32(&mut kbd_enter, surface_id);
    push_u32(&mut kbd_enter, 0); // empty keys array
    send_msg(&mut tx, keyboard_id, 1, &kbd_enter).unwrap();
    let mut kbd_key = Vec::new();
    push_u32(&mut kbd_key, 99);
    push_u32(&mut kbd_key, 101);
    push_u32(&mut kbd_key, 42); // LeftShift
    push_u32(&mut kbd_key, 1); // pressed
    send_msg(&mut tx, keyboard_id, 3, &kbd_key).unwrap();
    host_read_once(&conn);
    let _ = layer.dispatch();

    let outcomes = Arc::new(Mutex::new(Vec::<DragOutcome>::new()));
    let out_cb = outcomes.clone();
    let icon_img = DragImage::rgba(30, 15, &[255u8; 30 * 15 * 4]).unwrap();
    let start = DragOutStart {
        path: "#0/tile".into(),
        item: DragItem::new().file("/tmp/export.txt").allow_move().image(icon_img),
        rect: [0.0, 0.0, 20.0, 10.0],
        bounds: [0.0, 0.0, 20.0, 10.0],
        press: (10.0, 5.0),
    };
    // Fractional 1.5x scale should upload the 30x15 buffer with wp_viewport destination 20x10.
    layer.begin_drag(start, None, 1.5, Box::new(move |o| out_cb.lock().unwrap().push(o)));

    let events = log.wait_for(|s| s.events.iter().any(|e| matches!(e, DndWire::StartDrag { .. })));
    let source_id = log.shared.lock().unwrap().source_id;
    assert!(events.iter().any(|e| matches!(
        e,
        DndWire::StartDrag { source_id: sid, origin_id, icon_id, serial: 77, .. }
            if *sid == source_id && *origin_id == surface_id && *icon_id != 0
    )), "start_drag must use pointer press serial 77 and attach icon surface: {events:?}");
    assert!(events.iter().any(|e| matches!(
        e,
        DndWire::ViewportSetDestination { width: 20, height: 10 }
    )), "fractional-scale drag icon must set wp_viewport destination: {events:?}");
    assert!(events.iter().any(|e| matches!(e, DndWire::SourceOffer { mime, .. } if mime == "text/uri-list")));
    assert!(events.iter().any(|e| matches!(e, DndWire::SourceSetActions { actions: 3, .. })));

    // Server asks for text/uri-list via wl_data_source.send(mime, write_fd), then finishes with Move.
    let (read_fd, write_fd) = make_pipe().expect("pipe");
    let mut send_p = Vec::new();
    push_str(&mut send_p, "text/uri-list");
    send_msg_with_fd(&tx, source_id, 1, &send_p, write_fd.as_raw_fd()).unwrap();
    drop(write_fd);
    host_read_once(&conn);
    let _ = layer.dispatch();

    // `make_pipe()` sets `O_NONBLOCK` on `read_fd`; poll until the background writer reaches EOF.
    let cancel = CancelToken::new().expect("cancel token");
    let received = read_fd_bounded(read_fd, &cancel, 1024, Duration::from_secs(2));
    assert_eq!(received, Some(ReadOutcome::Bytes(b"file:///tmp/export.txt\r\n".to_vec())));

    send_msg(&mut tx, source_id, 5, &2u32.to_ne_bytes()).unwrap(); // action(Move)
    send_msg(&mut tx, source_id, 3, &[]).unwrap(); // dnd_drop_performed
    send_msg(&mut tx, source_id, 4, &[]).unwrap(); // dnd_finished
    host_read_once(&conn);
    let _ = layer.dispatch();

    assert_eq!(*outcomes.lock().unwrap(), vec![DragOutcome::Moved]);
    log.wait_for(|s| s.events.iter().any(|e| matches!(e, DndWire::SourceDestroy { source_id: sid } if *sid == source_id)));

    drop(layer);
    drop(conn);
    drop(tx);
    handle.join().ok();
}

#[test]
fn layer_shell_foreign_enter_does_not_reject_and_drop_cancels_active_drag() {
    let (client, server) = UnixStream::pair().expect("socketpair");
    let (log, mut tx, handle) = spawn_dnd_compositor(server, 3, None);
    let conn = Connection::from_socket(client).expect("wayland conn");
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ));
    let opts = OverlayOptions { input: OverlayInput::All, ..Default::default() };
    let mut layer = LayerSurface::new(display, "dnd-foreign", placement(), true, &opts, None, false).unwrap();
    let other_opts = OverlayOptions { input: OverlayInput::None, ..Default::default() };
    let other = LayerSurface::new(display, "dnd-sibling", placement(), false, &other_opts, None, false).unwrap();

    log.wait_for(|s| s.data_device_id != 0 && s.surface_ids.len() >= 2);
    host_read_once(&conn);
    let _ = layer.dispatch();
    log.wait_for(|s| s.pointer_id != 0);
    let (dev_id, surface_id, other_surface_id, pointer_id) = {
        let s = log.shared.lock().unwrap();
        (s.data_device_id, s.surface_ids[0], s.surface_ids[1], s.pointer_id)
    };

    // Foreign surface (a real sibling wl_surface on the same display): enter must NOT send
    // accept(None) or set_actions(0, 0) so sibling drop acceptance is never clobbered.
    let foreign_offer = 0xff00_0000u32;
    send_msg(&mut tx, dev_id, 0, &foreign_offer.to_ne_bytes()).unwrap();
    let mut p = Vec::new();
    push_str(&mut p, "text/uri-list");
    send_msg(&mut tx, foreign_offer, 0, &p).unwrap();
    let mut enter = Vec::new();
    push_u32(&mut enter, 20);
    push_u32(&mut enter, other_surface_id);
    push_u32(&mut enter, fixed_u32(10.0));
    push_u32(&mut enter, fixed_u32(10.0));
    push_u32(&mut enter, foreign_offer);
    send_msg(&mut tx, dev_id, 1, &enter).unwrap();
    send_msg(&mut tx, dev_id, 2, &[]).unwrap(); // leave
    host_read_once(&conn);
    let _ = layer.dispatch();

    let events = log.wait_for(|s| {
        s.events.iter().any(|e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == foreign_offer))
    });
    assert!(!events.iter().any(|e| matches!(e, DndWire::OfferAccept { offer_id, .. } if *offer_id == foreign_offer)));
    assert!(!events.iter().any(|e| matches!(e, DndWire::OfferSetActions { offer_id, .. } if *offer_id == foreign_offer)));

    // Start a drag and drop the LayerSurface mid-drag -> done receives Cancelled once.
    let mut ptr_enter = Vec::new();
    push_u32(&mut ptr_enter, 80);
    push_u32(&mut ptr_enter, surface_id);
    push_u32(&mut ptr_enter, fixed_u32(10.0));
    push_u32(&mut ptr_enter, fixed_u32(10.0));
    send_msg(&mut tx, pointer_id, 0, &ptr_enter).unwrap();
    let mut ptr_btn = Vec::new();
    push_u32(&mut ptr_btn, 81);
    push_u32(&mut ptr_btn, 100);
    push_u32(&mut ptr_btn, 272);
    push_u32(&mut ptr_btn, 1);
    send_msg(&mut tx, pointer_id, 3, &ptr_btn).unwrap();
    host_read_once(&conn);
    let _ = layer.dispatch();

    let outcomes = Arc::new(Mutex::new(Vec::<DragOutcome>::new()));
    let out_cb = outcomes.clone();
    let start = DragOutStart {
        path: "#0/tile".into(),
        item: DragItem::new().text("hello"),
        rect: [0.0, 0.0, 20.0, 10.0],
        bounds: [0.0, 0.0, 20.0, 10.0],
        press: (10.0, 5.0),
    };
    layer.begin_drag(start, None, 1.0, Box::new(move |o| out_cb.lock().unwrap().push(o)));
    log.wait_for(|s| s.events.iter().any(|e| matches!(e, DndWire::StartDrag { serial: 81, .. })));

    drop(layer);
    assert_eq!(*outcomes.lock().unwrap(), vec![DragOutcome::Cancelled]);

    // Drop every foreign-display `LayerSurface` before disconnecting `conn` (`wl_display_disconnect`).
    drop(other);
    drop(conn);
    drop(tx);
    handle.join().ok();
}

#[test]
fn layer_shell_drop_negotiates_source_actions_feedback_and_deferred_ask_finish() {
    let (client, server) = UnixStream::pair().expect("socketpair");
    let (log, mut tx, handle) = spawn_dnd_compositor(server, 3, Some(b"file:///tmp/ask.txt\r\n".to_vec()));
    let conn = Connection::from_socket(client).expect("wayland conn");
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ));
    let opts = OverlayOptions { input: OverlayInput::All, ..Default::default() };
    let mut layer = LayerSurface::new(display, "dnd-ask", placement(), true, &opts, None, false).unwrap();

    log.wait_for(|s| s.data_device_id != 0 && s.surface_id != 0);
    let (dev_id, surface_id) = {
        let s = log.shared.lock().unwrap();
        (s.data_device_id, s.surface_id)
    };

    let offer = 0xff00_0000u32;
    let all_bits = 1u32 | 2u32 | 4u32; // Copy | Move | Ask
    send_msg(&mut tx, dev_id, 0, &offer.to_ne_bytes()).unwrap(); // data_offer
    let mut p = Vec::new();
    push_str(&mut p, "text/uri-list");
    send_msg(&mut tx, offer, 0, &p).unwrap(); // offer
    send_msg(&mut tx, offer, 1, &all_bits.to_ne_bytes()).unwrap(); // source_actions(Copy|Move|Ask)
    send_msg(&mut tx, offer, 2, &1u32.to_ne_bytes()).unwrap(); // action(Copy)
    let mut enter = Vec::new();
    push_u32(&mut enter, 30);
    push_u32(&mut enter, surface_id);
    push_u32(&mut enter, fixed_u32(12.0));
    push_u32(&mut enter, fixed_u32(18.0));
    push_u32(&mut enter, offer);
    send_msg(&mut tx, dev_id, 1, &enter).unwrap(); // enter
    host_read_once(&conn);
    let _ = layer.dispatch();

    log.wait_for(|s| s.events.iter().any(|e| matches!(e, DndWire::OfferReceive { offer_id, .. } if *offer_id == offer)));
    let mut got_enter = false;
    for _ in 0..40 {
        let changes = layer.dispatch();
        if changes.input.iter().any(|i| matches!(
            i,
            Input::FileDrop(FileStep::EnterWith { paths, allowed, operation: Some(crate::DragOperation::Copy), .. })
                if *paths == vec![PathBuf::from("/tmp/ask.txt")]
                    && *allowed == (crate::DragOperations::COPY | crate::DragOperations::MOVE | crate::DragOperations::ASK)
        )) {
            got_enter = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(got_enter, "layer surface must forward source_actions and initial action in EnterWith");

    // App declares DropFeedback::ask().accepts(COPY | MOVE | ASK) -> sends set_actions(7, 4).
    let fb = crate::DropFeedback::ask().accepts(
        crate::DragOperations::COPY | crate::DragOperations::MOVE | crate::DragOperations::ASK,
    );
    layer.set_drop_feedback(Some(&fb));
    log.wait_for(|s| {
        s.events.iter().any(|e| matches!(
            e,
            DndWire::OfferSetActions { offer_id, actions: 7, preferred: 4 } if *offer_id == offer
        ))
    });

    // Compositor selects Ask, user drops, and compositor sends immediate post-drop Leave.
    send_msg(&mut tx, offer, 2, &4u32.to_ne_bytes()).unwrap(); // action(Ask)
    send_msg(&mut tx, dev_id, 4, &[]).unwrap(); // drop
    send_msg(&mut tx, dev_id, 2, &[]).unwrap(); // leave
    host_read_once(&conn);
    let changes = layer.dispatch();
    assert!(changes.input.iter().any(|i| matches!(
        i,
        Input::FileDrop(FileStep::DropWith { paths, operation: Some(crate::DragOperation::Ask), .. })
            if *paths == vec![PathBuf::from("/tmp/ask.txt")]
    )));
    // Offer must stay alive (no finish/destroy yet).
    {
        let s = log.shared.lock().unwrap();
        assert!(!s.events.iter().any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer)));
        assert!(!s.events.iter().any(|e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == offer)));
    }

    // User picks Move in the in-window menu -> set_actions(2, 2), finish, destroy.
    layer.finish_drop(Some(crate::DragOperation::Move));
    let events = log.wait_for(|s| {
        s.events.iter().any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer))
            && s.events.iter().any(|e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == offer))
    });
    assert!(events.iter().any(|e| matches!(
        e,
        DndWire::OfferSetActions { offer_id, actions: 2, preferred: 2 } if *offer_id == offer
    )));

    drop(layer);
    drop(conn);
    drop(tx);
    handle.join().ok();
}
#[test]
fn layer_shell_multiple_overlays_share_one_data_device_and_deliver_to_later_overlay() {
    let (client, server) = UnixStream::pair().expect("socketpair");
    let (log, mut tx, handle) = spawn_dnd_compositor(server, 3, Some(b"file:///tmp/second.png\r\n".to_vec()));
    let conn = Connection::from_socket(client).expect("wayland conn");
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr().cast()).unwrap(),
    ));
    let opts = OverlayOptions { input: OverlayInput::All, ..Default::default() };
    let passive_opts = OverlayOptions { input: OverlayInput::None, ..Default::default() };
    let mut first = LayerSurface::new(display, "dnd-first", placement(), true, &opts, None, false).unwrap();
    let mut second = LayerSurface::new(display, "dnd-second", placement(), true, &opts, None, false).unwrap();
    let passive = LayerSurface::new(display, "dnd-passive", placement(), false, &passive_opts, None, false).unwrap();

    let mut q = conn.new_event_queue::<()>();
    q.roundtrip(&mut ()).ok();
    let (dev_id, second_surface_id, get_device_count) = {
        let s = log.shared.lock().unwrap();
        let count = s.events.iter().filter(|e| matches!(e, DndWire::GetDataDevice { .. })).count();
        (s.data_device_id, s.surface_ids[1], count)
    };
    assert_ne!(dev_id, 0);
    assert_eq!(get_device_count, 1, "interactive layer surfaces must share one wl_data_device");
    let _ = first.dispatch();
    let _ = second.dispatch();

    // Drag arrives on the single shared device targeting the second overlay's surface.
    let offer = 0xff00_0000u32;
    let copy_move = 1u32 | 2u32;
    send_msg(&mut tx, dev_id, 0, &offer.to_ne_bytes()).unwrap(); // data_offer
    let mut p = Vec::new();
    push_str(&mut p, "text/uri-list");
    send_msg(&mut tx, offer, 0, &p).unwrap(); // offer
    send_msg(&mut tx, offer, 1, &copy_move.to_ne_bytes()).unwrap(); // source_actions(Copy|Move)
    send_msg(&mut tx, offer, 2, &1u32.to_ne_bytes()).unwrap(); // action(Copy)
    let mut enter = Vec::new();
    push_u32(&mut enter, 50);
    push_u32(&mut enter, second_surface_id);
    push_u32(&mut enter, fixed_u32(12.0));
    push_u32(&mut enter, fixed_u32(24.0));
    push_u32(&mut enter, offer);
    send_msg(&mut tx, dev_id, 1, &enter).unwrap(); // enter
    host_read_once(&conn);
    assert!(!first.dispatch().input.iter().any(|i| matches!(i, Input::FileDrop(_))));

    // Even when the first overlay pumps the pipe-reader reply, the second stays pending and gets it.
    log.wait_for(|s| s.events.iter().any(|e| matches!(e, DndWire::OfferReceive { offer_id, .. } if *offer_id == offer)));
    let mut got_enter = false;
    for _ in 0..40 {
        assert!(!first.dispatch().input.iter().any(|i| matches!(i, Input::FileDrop(_))));
        if second.has_pending_events() {
            let changes = second.dispatch();
            if changes.input.iter().any(|i| matches!(
                i,
                Input::FileDrop(FileStep::EnterWith { paths, at: (x, y), .. })
                    if *paths == vec![PathBuf::from("/tmp/second.png")] && (*x, *y) == (12.0, 24.0)
            )) {
                got_enter = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(got_enter, "second overlay must receive EnterWith on the shared wl_data_device");

    // Second overlay updates feedback; first overlay's rejection must not clobber it.
    let fb = crate::DropFeedback::move_files().accepts(
        crate::DragOperations::COPY | crate::DragOperations::MOVE,
    );
    second.set_drop_feedback(Some(&fb));
    first.set_drop_feedback(Some(&crate::DropFeedback::none()));
    q.roundtrip(&mut ()).ok();
    {
        let events = &log.shared.lock().unwrap().events;
        assert!(events.iter().any(|e| matches!(
            e,
            DndWire::OfferSetActions { offer_id, actions: 3, preferred: 2 } if *offer_id == offer
        )));
        assert!(!events.iter().any(|e| matches!(e, DndWire::OfferAccept { offer_id, mime: None, .. } if *offer_id == offer)));
        assert!(!events.iter().any(|e| matches!(
            e,
            DndWire::OfferSetActions { offer_id, actions: 0, preferred: 0 } if *offer_id == offer
        )));
    }

    // Action update + motion reach the second overlay after the first overlay pumps the queue.
    send_msg(&mut tx, offer, 2, &2u32.to_ne_bytes()).unwrap(); // action(Move)
    let mut motion = Vec::new();
    push_u32(&mut motion, 120);
    push_u32(&mut motion, fixed_u32(40.0));
    push_u32(&mut motion, fixed_u32(50.0));
    send_msg(&mut tx, dev_id, 3, &motion).unwrap(); // motion
    host_read_once(&conn);
    assert!(!first.dispatch().input.iter().any(|i| matches!(i, Input::FileDrop(_))));
    assert!(second.has_pending_events());
    let changes = second.dispatch();
    assert!(changes.input.iter().any(|i| matches!(
        i,
        Input::FileDrop(FileStep::MoveWith { at: (x, y), operation: Some(crate::DragOperation::Move), .. })
            if (*x, *y) == (40.0, 50.0)
    )));

    // Dropping the first overlay mid-drag keeps the shared device alive for the drop on the second.
    drop(first);
    q.roundtrip(&mut ()).ok();
    assert!(!log.shared.lock().unwrap().events.iter().any(|e| matches!(e, DndWire::DataDeviceRelease { .. })));

    send_msg(&mut tx, dev_id, 4, &[]).unwrap(); // drop
    host_read_once(&conn);
    let changes = second.dispatch();
    assert!(changes.input.iter().any(|i| matches!(
        i,
        Input::FileDrop(FileStep::DropWith { paths, at: (x, y), operation: Some(crate::DragOperation::Move), .. })
            if *paths == vec![PathBuf::from("/tmp/second.png")] && (*x, *y) == (40.0, 50.0)
    )));
    log.wait_for(|s| {
        s.events.iter().any(|e| matches!(e, DndWire::OfferFinish { offer_id } if *offer_id == offer))
            && s.events.iter().any(|e| matches!(e, DndWire::OfferDestroy { offer_id } if *offer_id == offer))
    });

    // Dropping the last interactive overlay releases the shared device even while passive stays live.
    drop(second);
    log.wait_for(|s| s.events.iter().any(|e| matches!(e, DndWire::DataDeviceRelease { device_id } if *device_id == dev_id)));

    drop(q);
    drop(passive);
    drop(conn);
    drop(tx);
    handle.join().ok();
}
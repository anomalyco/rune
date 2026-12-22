use std::collections::HashMap;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::repeat;
use super::{Input, LayerSurface, keymap, xkb};
use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::{KeyPolicy, OverlayInput, OverlayOptions};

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

fn send_msg_with_fd(
    stream: &UnixStream,
    sender_id: u32,
    opcode: u16,
    payload: &[u8],
    fd: std::os::fd::RawFd,
) -> std::io::Result<()> {
    let total = 8 + payload.len();
    let mut msg = Vec::with_capacity(total);
    push_u32(&mut msg, sender_id);
    push_u32(&mut msg, ((total as u32) << 16) | u32::from(opcode));
    msg.extend_from_slice(payload);

    let mut iov = libc::iovec { iov_base: msg.as_mut_ptr().cast(), iov_len: msg.len() };
    // SAFETY: pure size calculation for one RawFd ancillary payload.
    let cmsg_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<std::os::fd::RawFd>() as u32) } as usize;
    let mut cmsg_buf = [0usize; 8];
    assert!(cmsg_space <= std::mem::size_of_val(&cmsg_buf));
    // SAFETY: POD C struct zero-initialization.
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    hdr.msg_iov = &mut iov;
    hdr.msg_iovlen = 1 as _;
    hdr.msg_control = cmsg_buf.as_mut_ptr().cast();
    hdr.msg_controllen = cmsg_space as _;
    // SAFETY: cmsg_buf is aligned and sized for cmsg_space.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&hdr);
        assert!(!cmsg.is_null());
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<std::os::fd::RawFd>() as u32) as _;
        std::ptr::copy_nonoverlapping(
            (&fd as *const std::os::fd::RawFd).cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<std::os::fd::RawFd>(),
        );
    }
    loop {
        // SAFETY: stream and hdr buffers remain valid for the duration of sendmsg.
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

pub(super) fn send_keymap(stream: &UnixStream, keyboard_id: u32, src: &str) -> std::io::Result<()> {
    // SAFETY: memfd_create creates a fresh anonymous close-on-exec memory descriptor.
    let raw = unsafe { libc::memfd_create(c"rune-seat-test-keymap".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(raw >= 0, "memfd_create failed");
    // SAFETY: raw is exclusively owned here.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut file = std::fs::File::from(fd);
    let bytes = format!("{src}\0");
    std::io::Write::write_all(&mut file, bytes.as_bytes())?;
    let mut payload = Vec::new();
    push_u32(&mut payload, 1); // KeymapFormat::XkbV1
    push_u32(&mut payload, bytes.len() as u32);
    send_msg_with_fd(stream, keyboard_id, 0, &payload, file.as_raw_fd())
}

pub(super) const MINIMAL_KEYMAP: &str = r#"xkb_keymap {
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
        key <AD01> { type = "ALPHABETIC", [ q, Q ] };
        modifier_map Shift { <LFSH> };
    };
};"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WireOp {
    CreateInhibitor,
    DestroyInhibitor,
    TextInputEnable,
    TextInputDisable,
    TextInputCommit,
    TextInputDestroy,
    ReleaseKeyboard,
    ReleaseSeat,
}

#[derive(Default, Clone)]
pub(super) struct SeatCounts {
    pub(super) registry_id: u32,
    pub(super) binds: HashMap<String, usize>,
    pub(super) get_pointer: usize,
    pub(super) get_touch: usize,
    pub(super) get_keyboard: usize,
    pub(super) get_text_input: usize,
    pub(super) get_cursor_shape: usize,
    pub(super) get_pinch: usize,
    pub(super) layer_surfaces: usize,
    pub(super) layer_surface_wl_ids: Vec<u32>,
    pub(super) surface_attaches: usize,
    pub(super) released_seats: Vec<u32>,
    pub(super) released_pointers: Vec<u32>,
    pub(super) released_touches: Vec<u32>,
    pub(super) released_keyboards: Vec<u32>,
    pub(super) destroyed_text_inputs: Vec<u32>,
    pub(super) ops: Vec<WireOp>,
}

pub(super) struct SyncCounts {
    inner: Mutex<SeatCounts>,
    cv: Condvar,
}

impl SyncCounts {
    fn new() -> Arc<Self> {
        Arc::new(Self { inner: Mutex::new(SeatCounts::default()), cv: Condvar::new() })
    }

    fn update(&self, f: impl FnOnce(&mut SeatCounts)) {
        let mut g = self.inner.lock().unwrap();
        f(&mut g);
        self.cv.notify_all();
    }

    pub(super) fn wait_for(&self, pred: impl Fn(&SeatCounts) -> bool) -> SeatCounts {
        let g = self.inner.lock().unwrap();
        let (g, res) = self
            .cv
            .wait_timeout_while(g, Duration::from_secs(3), |s| !pred(s))
            .unwrap();
        assert!(!res.timed_out(), "timed out waiting for mock compositor state");
        g.clone()
    }
}

pub(super) fn spawn_seat_compositor(
    mut server: UnixStream,
    seats: Vec<(u32, u32)>, // (global_name, caps_bits)
) -> (Arc<SyncCounts>, std::thread::JoinHandle<()>) {
    let counts = SyncCounts::new();
    let out = Arc::clone(&counts);
    let handle = std::thread::spawn(move || {
        let mut reg_id = 0u32;
        let mut comp_id = 0u32;
        let mut shell_id = 0u32;
        let mut shape_mgr = 0u32;
        let mut pinch_mgr = 0u32;
        let mut ti_mgr = 0u32;
        let mut inh_mgr = 0u32;
        let mut surface_ids = Vec::<u32>::new();
        let mut inh_ids = Vec::<u32>::new();
        let mut seat_ids = Vec::<u32>::new();
        let mut ptr_ids = Vec::<u32>::new();
        let mut touch_ids = Vec::<u32>::new();
        let mut kbd_ids = Vec::<u32>::new();
        let mut ti_ids = Vec::<u32>::new();
        let mut serial = 1u32;
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender = u32_at(&header, 0);
            let w1 = u32_at(&header, 4);
            let size = (w1 >> 16) as usize;
            let op = (w1 & 0xffff) as u16;
            if size < 8 { break; }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() { break; }
            if sender == 1 && op == 1 && payload.len() >= 4 {
                reg_id = u32_at(&payload, 0);
                out.update(|c| c.registry_id = reg_id);
                let mut globals: Vec<(u32, &str, u32)> = vec![
                    (1, "wl_compositor", 6),
                    (2, "zwlr_layer_shell_v1", 4),
                    (10, "wp_cursor_shape_manager_v1", 1),
                    (11, "zwp_pointer_gestures_v1", 3),
                    (12, "zwp_text_input_manager_v3", 1),
                    (13, "zwp_keyboard_shortcuts_inhibit_manager_v1", 1),
                    (14, "wl_output", 4),
                    (15, "wp_viewporter", 1),
                    (16, "wp_single_pixel_buffer_manager_v1", 1),
                ];
                for &(name, _) in &seats {
                    globals.push((name, "wl_seat", 8));
                }
                for (name, iface, ver) in globals {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg_id, 0, &p).ok();
                }
            } else if sender == 1 && op == 0 && payload.len() >= 4 {
                let cb = u32_at(&payload, 0);
                send_msg(&mut server, cb, 0, &0u32.to_ne_bytes()).ok();
            } else if sender == reg_id && reg_id != 0 && op == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let Some((iface, after)) = str_at(&payload, 4) else { continue };
                if payload.len() < after + 8 { continue; }
                let new_id = u32_at(&payload, after + 4);
                out.update(|c| *c.binds.entry(iface.clone()).or_insert(0) += 1);
                match iface.as_str() {
                    "wl_compositor" => comp_id = new_id,
                    "zwlr_layer_shell_v1" => shell_id = new_id,
                    "wp_cursor_shape_manager_v1" => shape_mgr = new_id,
                    "zwp_pointer_gestures_v1" => pinch_mgr = new_id,
                    "zwp_text_input_manager_v3" => ti_mgr = new_id,
                    "zwp_keyboard_shortcuts_inhibit_manager_v1" => inh_mgr = new_id,
                    "wl_seat" => {
                        seat_ids.push(new_id);
                        let caps = seats.iter().find(|&&(n, _)| n == name).map_or(7, |&(_, c)| c);
                        send_msg(&mut server, new_id, 0, &caps.to_ne_bytes()).ok();
                    }
                    _ => {}
                }
            } else if sender == comp_id && comp_id != 0 && op == 0 && payload.len() >= 4 {
                surface_ids.push(u32_at(&payload, 0));
            } else if surface_ids.contains(&sender) && op == 1 && payload.len() >= 4 && u32_at(&payload, 0) != 0 {
                out.update(|c| c.surface_attaches += 1);
            } else if sender == shell_id && shell_id != 0 && op == 0 && payload.len() >= 8 {
                let layer_id = u32_at(&payload, 0);
                let wl_surf_id = u32_at(&payload, 4);
                out.update(|c| {
                    c.layer_surfaces += 1;
                    c.layer_surface_wl_ids.push(wl_surf_id);
                });
                let mut cfg = Vec::new();
                push_u32(&mut cfg, serial);
                serial += 1;
                push_u32(&mut cfg, 200);
                push_u32(&mut cfg, 100);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
            } else if sender == shape_mgr && shape_mgr != 0 && op == 1 {
                out.update(|c| c.get_cursor_shape += 1);
            } else if sender == pinch_mgr && pinch_mgr != 0 && op == 1 {
                out.update(|c| c.get_pinch += 1);
            } else if sender == ti_mgr && ti_mgr != 0 && op == 1 && payload.len() >= 4 {
                ti_ids.push(u32_at(&payload, 0));
                out.update(|c| c.get_text_input += 1);
            } else if sender == inh_mgr && inh_mgr != 0 && op == 1 && payload.len() >= 4 {
                inh_ids.push(u32_at(&payload, 0));
                out.update(|c| c.ops.push(WireOp::CreateInhibitor));
            } else if inh_ids.contains(&sender) && op == 0 {
                out.update(|c| c.ops.push(WireOp::DestroyInhibitor));
            } else if seat_ids.contains(&sender) {
                match op {
                    0 if payload.len() >= 4 => {
                        ptr_ids.push(u32_at(&payload, 0));
                        out.update(|c| c.get_pointer += 1);
                    }
                    1 if payload.len() >= 4 => {
                        kbd_ids.push(u32_at(&payload, 0));
                        out.update(|c| c.get_keyboard += 1);
                    }
                    2 if payload.len() >= 4 => {
                        touch_ids.push(u32_at(&payload, 0));
                        out.update(|c| c.get_touch += 1);
                    }
                    3 => out.update(|c| {
                        c.released_seats.push(sender);
                        c.ops.push(WireOp::ReleaseSeat);
                    }),
                    _ => {}
                }
            } else if ptr_ids.contains(&sender) && op == 1 {
                out.update(|c| c.released_pointers.push(sender));
            } else if touch_ids.contains(&sender) && op == 0 {
                out.update(|c| c.released_touches.push(sender));
            } else if kbd_ids.contains(&sender) && op == 0 {
                out.update(|c| {
                    c.released_keyboards.push(sender);
                    c.ops.push(WireOp::ReleaseKeyboard);
                });
            } else if ti_ids.contains(&sender) {
                match op {
                    0 => out.update(|c| {
                        c.destroyed_text_inputs.push(sender);
                        c.ops.push(WireOp::TextInputDestroy);
                    }),
                    1 => out.update(|c| c.ops.push(WireOp::TextInputEnable)),
                    2 => out.update(|c| c.ops.push(WireOp::TextInputDisable)),
                    7 => out.update(|c| c.ops.push(WireOp::TextInputCommit)),
                    _ => {}
                }
            }
        }
    });
    (counts, handle)
}

pub(super) fn test_placement() -> Placement {
    Placement { size: (200.0, 100.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Start, inset: 0.0 }
}

pub(super) fn display_of(host: &Connection) -> RawDisplayHandle {
    RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ))
}

pub(super) fn pump_until(host: &Connection, surfaces: &mut [&mut LayerSurface], pred: impl Fn(&[&mut LayerSurface]) -> bool) {
    let deadline = crate::time::now() + Duration::from_secs(3);
    while crate::time::now() < deadline && !pred(surfaces) {
        host_read_once(host);
        for s in surfaces.iter_mut() {
            drop(s.dispatch());
        }
    }
    assert!(pred(surfaces), "timed out waiting for surface readiness");
}

#[test]
fn shared_seat_deduplicates_binds_routes_strictly_and_refcounts_devices() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (counts, srv) = spawn_seat_compositor(server, vec![(3, 7)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);

    // Non-interactive surface binds zero wl_seat globals.
    let passive_opts = OverlayOptions { input: OverlayInput::None, keys: KeyPolicy::None, ..Default::default() };
    let passive = LayerSurface::new(display, "passive", test_placement(), false, &passive_opts, None, false)
        .expect("passive");
    assert!(passive.seat().is_none(), "non-interactive surface must not bind wl_seat");
    host.roundtrip().unwrap();
    assert_eq!(counts.wait_for(|_| true).binds.get("wl_seat").copied().unwrap_or(0), 0);
    drop(passive);

    let bar_opts = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::None, ..Default::default() };
    let key_opts = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::OnDemand, ..Default::default() };
    let mut bar = LayerSurface::new(display, "bar", test_placement(), true, &bar_opts, None, false).expect("bar");
    let mut ov1 = LayerSurface::new(display, "ov1", test_placement(), true, &key_opts, None, false).expect("ov1");
    let mut ov2 = LayerSurface::new(display, "ov2", test_placement(), true, &key_opts, None, false).expect("ov2");
    pump_until(&host, &mut [&mut bar, &mut ov1, &mut ov2], |ss| {
        ss.iter().all(|s| s.is_configured())
            && ss[0].pointer_id().is_some()
            && ss[0].touch_id().is_some()
            && ss[1].keyboard_id().is_some()
            && ss[0].pinch_gesture_id().is_some()
    });
    let keepalive = bar.globals_handle();

    let seat_id = bar.seat().expect("shared seat").id().protocol_id();
    assert_eq!(ov1.seat().unwrap().id().protocol_id(), seat_id);
    assert_eq!(ov2.seat().unwrap().id().protocol_id(), seat_id);
    let ptr_id = bar.pointer_id().unwrap();
    let kbd_id = ov1.keyboard_id().unwrap();
    let bar_surf = bar.surface.id().protocol_id();
    let ov1_surf = ov1.surface.id().protocol_id();

    let snap = counts.wait_for(|c| {
        c.get_pointer >= 1 && c.get_touch >= 1 && c.get_keyboard >= 1 && c.get_text_input >= 1
    });
    assert_eq!(snap.binds.get("wl_seat").copied().unwrap_or(0), 1);
    assert_eq!(snap.get_pointer, 1);
    assert_eq!(snap.get_touch, 1);
    assert_eq!(snap.get_keyboard, 1);
    assert_eq!(snap.get_text_input, 1);
    assert_eq!(snap.get_cursor_shape, 1);
    assert_eq!(snap.get_pinch, 1);

    // One keymap fd is compiled once across both keyboard overlays.
    let has_xkb = xkb::Context::new().is_some();
    keymap::clear_cache_for_test();
    send_keymap(&tx, kbd_id, MINIMAL_KEYMAP)?;
    host_read_once(&host);
    drop(ov1.dispatch());
    drop(ov2.dispatch());
    if has_xkb {
        assert_eq!(keymap::compilations_for_test(), 1, "keymap must compile once across overlays");
    }

    // Pointer motion on bar reaches bar once and never leaks to ov1/ov2.
    let mut enter = Vec::new();
    for w in [1u32, bar_surf, 10 << 8, 20 << 8] { push_u32(&mut enter, w); }
    send_msg(&mut tx, ptr_id, 0, &enter)?;
    let mut motion = Vec::new();
    for w in [10u32, 30 << 8, 40 << 8] { push_u32(&mut motion, w); }
    send_msg(&mut tx, ptr_id, 2, &motion)?;
    // Keyboard enter + press on ov1 reaches ov1 only.
    let mut kenter = Vec::new();
    for w in [2u32, ov1_surf, 0] { push_u32(&mut kenter, w); }
    send_msg(&mut tx, kbd_id, 1, &kenter)?;
    let mut kpress = Vec::new();
    for w in [3u32, 11, 16, 1] { push_u32(&mut kpress, w); } // AD01 (16 + 8 = 24)
    send_msg(&mut tx, kbd_id, 3, &kpress)?;
    host_read_once(&host);

    let bar_in = bar.dispatch().input;
    let ov1_in = ov1.dispatch().input;
    let ov2_in = ov2.dispatch().input;
    assert_eq!(bar_in.iter().filter(|e| matches!(e, Input::Move(..))).count(), 2);
    assert!(ov1_in.iter().all(|e| !matches!(e, Input::Move(..))));
    assert!(ov2_in.iter().all(|e| !matches!(e, Input::Move(..))));
    assert!(ov1_in.iter().any(|e| matches!(e, Input::Focus(true))));
    if has_xkb {
        assert_eq!(ov1_in.iter().filter(|e| matches!(e, Input::Physical(crate::PhysicalInput::Key { pressed: true, .. }, ..))).count(), 1);
    }
    assert!(bar_in.iter().all(|e| !matches!(e, Input::Physical(crate::PhysicalInput::Key { .. }, ..) | Input::Focus(_))));
    assert!(ov2_in.iter().all(|e| !matches!(e, Input::Physical(crate::PhysicalInput::Key { .. }, ..) | Input::Focus(_))));

    // Closing 1 of 2 keyboard overlays keeps wl_keyboard, text_input, wl_pointer, and wl_seat alive.
    drop(ov1);
    host.roundtrip().unwrap();
    let s1 = counts.wait_for(|_| true);
    assert!(s1.released_keyboards.is_empty());
    assert!(s1.destroyed_text_inputs.is_empty());
    assert!(s1.released_pointers.is_empty());
    assert!(s1.released_seats.is_empty());

    // Closing the 2nd keyboard overlay releases wl_keyboard + text_input; bar keeps wl_pointer + wl_seat.
    drop(ov2);
    let s2 = counts.wait_for(|c| c.released_keyboards.len() == 1 && c.destroyed_text_inputs.len() == 1);
    assert!(s2.released_pointers.is_empty());
    assert!(s2.released_touches.is_empty());
    assert!(s2.released_seats.is_empty());

    // Closing bar releases wl_pointer + wl_touch; keepalive holds wl_seat until last holder drops.
    drop(bar);
    let s3 = counts.wait_for(|c| c.released_pointers.len() == 1 && c.released_touches.len() == 1);
    assert!(s3.released_seats.is_empty());

    drop(keepalive);
    let s4 = counts.wait_for(|c| c.released_seats == vec![seat_id]);
    assert_eq!(s4.released_seats, vec![seat_id]);

    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn multiseat_global_remove_cleans_removed_seat_without_disturbing_survivor() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (counts, srv) = spawn_seat_compositor(server, vec![(3, 3), (4, 3)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::OnDemand, ..Default::default() };

    let mut a = LayerSurface::new(display, "a", test_placement(), true, &opts, None, false).expect("a");
    let mut b = LayerSurface::new(display, "b", test_placement(), true, &opts, None, false).expect("b");
    pump_until(&host, &mut [&mut a, &mut b], |ss| {
        ss.iter().all(|s| s.is_configured())
            && ss[0].globals.seat_device_ids(3).is_some_and(|d| d.pointer.is_some() && d.keyboard.is_some())
            && ss[0].globals.seat_device_ids(4).is_some_and(|d| d.pointer.is_some() && d.keyboard.is_some())
    });
    let reg_id = counts.wait_for(|c| c.registry_id != 0).registry_id;
    let d3 = a.globals.seat_device_ids(3).unwrap();
    let d4 = a.globals.seat_device_ids(4).unwrap();
    let a_surf = a.surface.id().protocol_id();
    let b_surf = b.surface.id().protocol_id();

    let mut p_enter_a = Vec::new();
    for w in [1u32, a_surf, 5 << 8, 5 << 8] { push_u32(&mut p_enter_a, w); }
    send_msg(&mut tx, d3.pointer.unwrap(), 0, &p_enter_a)?;
    let mut k_enter_a = Vec::new();
    for w in [2u32, a_surf, 0] { push_u32(&mut k_enter_a, w); }
    send_msg(&mut tx, d3.keyboard.unwrap(), 1, &k_enter_a)?;

    let mut p_enter_b = Vec::new();
    for w in [3u32, b_surf, 6 << 8, 6 << 8] { push_u32(&mut p_enter_b, w); }
    send_msg(&mut tx, d4.pointer.unwrap(), 0, &p_enter_b)?;
    let mut k_enter_b = Vec::new();
    for w in [4u32, b_surf, 0] { push_u32(&mut k_enter_b, w); }
    send_msg(&mut tx, d4.keyboard.unwrap(), 1, &k_enter_b)?;
    host_read_once(&host);
    drop(a.dispatch());
    drop(b.dispatch());
    assert!(a.has_keyboard_focus() && b.has_keyboard_focus());

    // Remove seat 3 via wl_registry.global_remove(3).
    send_msg(&mut tx, reg_id, 1, &3u32.to_ne_bytes())?;
    host_read_once(&host);
    let a_after = a.dispatch().input;
    let b_after = b.dispatch().input;
    assert!(!a.has_keyboard_focus());
    assert_eq!(a.state.over, super::Over::Outside);
    assert!(a.state.pointer_seat.is_none());
    assert!(a_after.iter().any(|e| matches!(e, Input::Focus(false))));
    assert!(b.has_keyboard_focus(), "surviving seat 4 must keep keyboard focus");
    assert_eq!(b.state.pointer_seat, Some(4));
    assert!(b_after.iter().all(|e| !matches!(e, Input::Focus(false) | Input::Leave)));

    let snap = counts.wait_for(|c| {
        c.released_seats.contains(&d3.seat)
            && c.released_pointers.contains(&d3.pointer.unwrap())
            && c.released_keyboards.contains(&d3.keyboard.unwrap())
    });
    assert!(!snap.released_seats.contains(&d4.seat));
    assert!(!snap.released_pointers.contains(&d4.pointer.unwrap()));
    assert!(!snap.released_keyboards.contains(&d4.keyboard.unwrap()));

    // Seat 4 remains live and delivers pointer motion to b.
    let mut motion_b = Vec::new();
    for w in [20u32, 42 << 8, 24 << 8] { push_u32(&mut motion_b, w); }
    send_msg(&mut tx, d4.pointer.unwrap(), 2, &motion_b)?;
    host_read_once(&host);
    assert!(b.dispatch().input.iter().any(|e| matches!(e, Input::Move(x, y) if (*x - 42.0).abs() < 1e-3 && (*y - 24.0).abs() < 1e-3)));

    drop(a);
    drop(b);
    counts.wait_for(|c| c.released_seats.contains(&d4.seat));
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn late_keyboard_overlay_receives_cached_keymap_modifiers_and_repeat_info() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (counts, srv) = spawn_seat_compositor(server, vec![(3, 2)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions { input: OverlayInput::None, keys: KeyPolicy::OnDemand, ..Default::default() };

    let mut ov1 = LayerSurface::new(display, "ov1", test_placement(), false, &opts, None, false).expect("ov1");
    pump_until(&host, &mut [&mut ov1], |ss| ss[0].is_configured() && ss[0].keyboard_id().is_some());
    let kbd_id = ov1.keyboard_id().unwrap();

    let has_xkb = xkb::Context::new().is_some();
    keymap::clear_cache_for_test();
    send_keymap(&tx, kbd_id, MINIMAL_KEYMAP)?;
    let mut mods = Vec::new();
    for w in [1u32, 1, 0, 0, 0] { push_u32(&mut mods, w); } // Shift depressed
    send_msg(&mut tx, kbd_id, 4, &mods)?;
    let mut rep = Vec::new();
    push_u32(&mut rep, 50u32); // rate = 50/s
    push_u32(&mut rep, 123u32); // delay = 123ms
    send_msg(&mut tx, kbd_id, 5, &rep)?;
    host_read_once(&host);
    drop(ov1.dispatch());

    // Open ov2 after initial keymap/modifiers/repeat_info with NO new server events for them.
    let mut ov2 = LayerSurface::new(display, "ov2", test_placement(), false, &opts, None, false).expect("ov2");
    assert!(ov2.has_pending_events(), "late keyboard overlay must be seeded immediately");
    let ov2_surf = ov2.surface.id().protocol_id();
    let mut kenter = Vec::new();
    for w in [2u32, ov2_surf, 0] { push_u32(&mut kenter, w); }
    send_msg(&mut tx, kbd_id, 1, &kenter)?;
    let mut kpress = Vec::new();
    for w in [3u32, 15, 16, 1] { push_u32(&mut kpress, w); } // AD01 with Shift -> "Q"
    send_msg(&mut tx, kbd_id, 3, &kpress)?;
    let mut krel = Vec::new();
    for w in [4u32, 16, 16, 0] { push_u32(&mut krel, w); }
    send_msg(&mut tx, kbd_id, 3, &krel)?;
    host_read_once(&host);

    let ov2_in = ov2.dispatch().input;
    let kb3 = ov2.state.keyboards.get(&3).expect("seat 3 keyboard state");
    assert_eq!(kb3.repeat, repeat::State::Idle { policy: repeat::Policy::from_wayland(50, 123) });
    assert!(kb3.mod_state.is_some_and(|m| m.depressed == 1));
    if has_xkb {
        assert_eq!(keymap::compilations_for_test(), 1, "late overlay must reuse compiled keymap cache");
        assert!(
            ov2_in.iter().any(|e| matches!(
                e,
                Input::Physical(crate::PhysicalInput::Key { pressed: true, text: Some(t), mods, .. }, ..)
                if t == "Q" && mods.shift
            )),
            "expected shifted 'Q' from cached keymap+modifiers, got {:?}",
            ov2_in.len()
        );
    }
    assert_eq!(counts.wait_for(|c| c.get_keyboard >= 1).get_keyboard, 1);

    drop(ov2);
    drop(ov1);
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn keyboard_enter_emits_entered_keys_and_defers_until_keymap() -> std::io::Result<()> {
    use crate::{Modifier, PhysicalInput, PhysicalKeyCode};

    const ALT_KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "test" { minimum = 8; maximum = 255; <TAB> = 23; <LALT> = 64; <RALT> = 108; };
        xkb_types "test" {
            virtual_modifiers Alt, LevelThree;
            type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
        };
        xkb_compat "test" {
            virtual_modifiers Alt, LevelThree;
            interpret Alt_L+AnyOf(all) { virtualModifier = Alt; action = SetMods(modifiers=modMapMods); };
            interpret ISO_Level3_Shift+AnyOf(all) { virtualModifier = LevelThree; action = SetMods(modifiers=modMapMods); };
        };
        xkb_symbols "test" {
            key <TAB> { [ Tab ] };
            key <LALT> { [ Alt_L ] };
            key <RALT> { [ ISO_Level3_Shift ] };
            modifier_map Mod1 { <LALT> };
            modifier_map Mod5 { <RALT> };
        };
    };"#;

    let send_enter = |tx: &mut UnixStream, kbd_id, serial, surf, keys: &[u32]| {
        let mut payload = Vec::new();
        push_u32(&mut payload, serial);
        push_u32(&mut payload, surf);
        push_u32(&mut payload, (keys.len() * 4) as u32);
        for &k in keys { push_u32(&mut payload, k); }
        send_msg(tx, kbd_id, 1, &payload)
    };
    let send_leave = |tx: &mut UnixStream, kbd_id, serial, surf| {
        let mut payload = Vec::new();
        push_u32(&mut payload, serial);
        push_u32(&mut payload, surf);
        send_msg(tx, kbd_id, 2, &payload)
    };
    let send_key = |tx: &mut UnixStream, kbd_id, serial, time, key, state| {
        let mut payload = Vec::new();
        for w in [serial, time, key, state] { push_u32(&mut payload, w); }
        send_msg(tx, kbd_id, 3, &payload)
    };

    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (_, srv) = spawn_seat_compositor(server, vec![(3, 2)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions { input: OverlayInput::None, keys: KeyPolicy::Exclusive, ..Default::default() };
    let mut ov = LayerSurface::new(display, "entered", test_placement(), false, &opts, None, false).expect("ov");
    pump_until(&host, &mut [&mut ov], |ss| ss[0].is_configured() && ss[0].keyboard_id().is_some());
    let kbd_id = ov.keyboard_id().unwrap();
    let surf = ov.surface.id().protocol_id();
    let has_xkb = xkb::Context::new().is_some();

    // 1. Enter before keymap buffers scancodes; leave clears them.
    send_enter(&mut tx, kbd_id, 1, surf, &[56, 15])?;
    host_read_once(&host);
    let pre = ov.dispatch().input;
    assert!(pre.iter().any(|e| matches!(e, Input::Focus(true))));
    assert!(pre.iter().all(|e| !matches!(e, Input::EnteredKeys(_))));
    assert_eq!(ov.state.keyboards.get(&3).unwrap().pending_entered_keys, [56, 15]);
    send_leave(&mut tx, kbd_id, 2, surf)?;
    host_read_once(&host);
    drop(ov.dispatch());
    assert!(ov.state.keyboards.get(&3).unwrap().pending_entered_keys.is_empty());

    // 2. Enter before keymap strips keys released pre-keymap, then flushes when keymap compiles.
    send_enter(&mut tx, kbd_id, 3, surf, &[56, 100, 15])?;
    send_key(&mut tx, kbd_id, 4, 10, 15, 0)?; // Tab released before keymap
    host_read_once(&host);
    drop(ov.dispatch());
    assert_eq!(ov.state.keyboards.get(&3).unwrap().pending_entered_keys, [56, 100]);
    send_keymap(&tx, kbd_id, ALT_KEYMAP)?;
    host_read_once(&host);
    let after_km = ov.dispatch().input;
    if has_xkb {
        assert!(ov.state.keyboards.get(&3).unwrap().pending_entered_keys.is_empty());
        assert!(after_km.iter().any(|e| matches!(
            e,
            Input::EnteredKeys(keys)
                if keys.as_slice() == [(PhysicalKeyCode::AltLeft, None), (PhysicalKeyCode::AltRight, Some(Modifier::AltGraph))]
        )));
    }
    send_leave(&mut tx, kbd_id, 5, surf)?;
    host_read_once(&host);
    drop(ov.dispatch());

    // 3. With keymap loaded, Focus(true) -> EnteredKeys -> Physical(Key release) arrive in order.
    send_enter(&mut tx, kbd_id, 6, surf, &[56, 15])?;
    send_key(&mut tx, kbd_id, 7, 20, 56, 0)?;
    host_read_once(&host);
    let got = ov.dispatch().input;
    if has_xkb {
        let focus_idx = got.iter().position(|e| matches!(e, Input::Focus(true))).expect("focus");
        let entered_idx = got
            .iter()
            .position(|e| matches!(
                e,
                Input::EnteredKeys(keys) if keys.as_slice() == [(PhysicalKeyCode::AltLeft, None), (PhysicalKeyCode::Tab, None)]
            ))
            .expect("entered keys");
        let rel_idx = got
            .iter()
            .position(|e| matches!(
                e,
                Input::Physical(PhysicalInput::Key { key: PhysicalKeyCode::AltLeft, pressed: false, .. }, ..)
            ))
            .expect("alt release");
        assert!(focus_idx < entered_idx && entered_idx < rel_idx);
    }

    drop(ov);
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

#[test]
fn multi_seat_seeded_modifiers_clear_only_on_unreleased_seat_exit() -> std::io::Result<()> {
    use crate::{Modifier, PhysicalKeyCode};

    const ALT_KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "test" { minimum = 8; maximum = 255; <TAB> = 23; <LALT> = 64; <RALT> = 108; };
        xkb_types "test" { type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; }; };
        xkb_compat "test" {};
        xkb_symbols "test" {
            key <TAB> { [ Tab ] };
            key <LALT> { [ Alt_L ] };
            key <RALT> { [ ISO_Level3_Shift ] };
            modifier_map Mod1 { <LALT> };
        };
    };"#;

    let send_enter = |tx: &mut UnixStream, kbd_id, serial, surf, keys: &[u32]| {
        let mut payload = Vec::new();
        push_u32(&mut payload, serial);
        push_u32(&mut payload, surf);
        push_u32(&mut payload, (keys.len() * 4) as u32);
        for &k in keys { push_u32(&mut payload, k); }
        send_msg(tx, kbd_id, 1, &payload)
    };
    let send_leave = |tx: &mut UnixStream, kbd_id, serial, surf| {
        let mut payload = Vec::new();
        push_u32(&mut payload, serial);
        push_u32(&mut payload, surf);
        send_msg(tx, kbd_id, 2, &payload)
    };
    let send_key = |tx: &mut UnixStream, kbd_id, serial, time, key, state| {
        let mut payload = Vec::new();
        for w in [serial, time, key, state] { push_u32(&mut payload, w); }
        send_msg(tx, kbd_id, 3, &payload)
    };

    let (client, server) = UnixStream::pair()?;
    let mut tx = server.try_clone()?;
    let (_, srv) = spawn_seat_compositor(server, vec![(3, 3), (4, 2)]);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_of(&host);
    let opts = OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::OnDemand, ..Default::default() };
    let mut ov = LayerSurface::new(display, "multi-seed", test_placement(), true, &opts, None, false).expect("ov");
    pump_until(&host, &mut [&mut ov], |ss| {
        ss[0].is_configured()
            && ss[0].globals.seat_device_ids(3).is_some_and(|d| d.keyboard.is_some() && d.pointer.is_some())
            && ss[0].globals.seat_device_ids(4).is_some_and(|d| d.keyboard.is_some())
    });
    let ptr_a = ov.globals.seat_device_ids(3).unwrap().pointer.unwrap();
    let kbd_a = ov.globals.seat_device_ids(3).unwrap().keyboard.unwrap();
    let kbd_b = ov.globals.seat_device_ids(4).unwrap().keyboard.unwrap();
    let surf = ov.surface.id().protocol_id();
    let has_xkb = xkb::Context::new().is_some();

    send_keymap(&tx, kbd_a, ALT_KEYMAP)?;
    send_keymap(&tx, kbd_b, ALT_KEYMAP)?;
    send_enter(&mut tx, kbd_a, 1, surf, &[])?;
    host_read_once(&host);
    drop(ov.dispatch());

    // 1. Seat B enters holding AltLeft + Tab, then leaves while seat A stays focused:
    //    emits ClearEnteredKeys([AltLeft]) (not Tab) and no Focus(false).
    send_enter(&mut tx, kbd_b, 2, surf, &[56, 15])?;
    host_read_once(&host);
    let entered = ov.dispatch().input;
    if has_xkb {
        assert!(entered.iter().any(|e| matches!(
            e,
            Input::EnteredKeys(keys) if keys.as_slice() == [(PhysicalKeyCode::AltLeft, None), (PhysicalKeyCode::Tab, None)]
        )));
    }
    send_leave(&mut tx, kbd_b, 3, surf)?;
    host_read_once(&host);
    let left = ov.dispatch().input;
    assert!(left.iter().all(|e| !matches!(e, Input::Focus(false))));
    if has_xkb {
        assert!(left.iter().any(|e| matches!(
            e,
            Input::ClearEnteredKeys(keys) if keys.as_slice() == [(PhysicalKeyCode::AltLeft, None)]
        )));
    }

    // 2. Seat B enters holding AltLeft + Tab, releases AltLeft, then leaves: no ClearEnteredKeys.
    send_enter(&mut tx, kbd_b, 4, surf, &[56, 15])?;
    send_key(&mut tx, kbd_b, 5, 10, 56, 0)?;
    host_read_once(&host);
    drop(ov.dispatch());
    send_leave(&mut tx, kbd_b, 6, surf)?;
    host_read_once(&host);
    let left_after_rel = ov.dispatch().input;
    assert!(left_after_rel.iter().all(|e| !matches!(e, Input::ClearEnteredKeys(_) | Input::Focus(false))));

    // 3. When seat A also holds AltLeft seeded, seat B leaving does not emit ClearEnteredKeys.
    send_leave(&mut tx, kbd_a, 7, surf)?;
    send_enter(&mut tx, kbd_a, 8, surf, &[56])?;
    send_enter(&mut tx, kbd_b, 9, surf, &[56])?;
    host_read_once(&host);
    drop(ov.dispatch());
    send_leave(&mut tx, kbd_b, 10, surf)?;
    host_read_once(&host);
    let left_shared = ov.dispatch().input;
    assert!(left_shared.iter().all(|e| !matches!(e, Input::ClearEnteredKeys(_) | Input::Focus(false))));

    // 4. Seat A physically presses AltLeft, seat B enters holding AltLeft and leaves while A stays
    //    focused: must NOT emit ClearEnteredKeys, and seat A's subsequent release still emits.
    send_leave(&mut tx, kbd_a, 11, surf)?;
    send_enter(&mut tx, kbd_a, 12, surf, &[])?;
    send_key(&mut tx, kbd_a, 13, 20, 56, 1)?;
    send_enter(&mut tx, kbd_b, 14, surf, &[56])?;
    host_read_once(&host);
    drop(ov.dispatch());
    send_leave(&mut tx, kbd_b, 15, surf)?;
    host_read_once(&host);
    let left_while_a_live = ov.dispatch().input;
    assert!(left_while_a_live.iter().all(|e| !matches!(e, Input::ClearEnteredKeys(_) | Input::Focus(false))));
    send_key(&mut tx, kbd_a, 16, 21, 56, 0)?;
    host_read_once(&host);
    let a_rel = ov.dispatch().input;
    if has_xkb {
        assert!(a_rel.iter().any(|e| matches!(
            e,
            Input::Physical(crate::PhysicalInput::Key { key: PhysicalKeyCode::AltLeft, pressed: false, .. }, ..)
        )));
    }

    // 5. Overlapping seeded seats: A and B both enter holding AltLeft (A enters second so A is
    //    keyboard_seat). A releases AltLeft + sends modifiers(0) -> emits re-seed EnteredKeys and
    //    keeps merged Modifiers.alt == true while B still holds AltLeft. Then B releases AltLeft ->
    //    emits B's release with NO re-seed.
    let send_mods = |tx: &mut UnixStream, kbd_id, serial, depressed| {
        let mut payload = Vec::new();
        for w in [serial, depressed, 0, 0, 0] { push_u32(&mut payload, w); }
        send_msg(tx, kbd_id, 4, &payload)
    };
    send_leave(&mut tx, kbd_a, 17, surf)?;
    send_enter(&mut tx, kbd_b, 18, surf, &[56])?;
    send_mods(&mut tx, kbd_b, 19, 8)?;
    send_enter(&mut tx, kbd_a, 20, surf, &[56])?;
    send_mods(&mut tx, kbd_a, 21, 8)?;
    host_read_once(&host);
    drop(ov.dispatch());

    send_key(&mut tx, kbd_a, 22, 30, 56, 0)?;
    send_mods(&mut tx, kbd_a, 23, 0)?;
    host_read_once(&host);
    let after_a_rel = ov.dispatch().input;
    if has_xkb {
        let rel_idx = after_a_rel
            .iter()
            .position(|e| matches!(
                e,
                Input::Physical(crate::PhysicalInput::Key { key: PhysicalKeyCode::AltLeft, pressed: false, .. }, ..)
            ))
            .expect("seat A AltLeft release");
        let reseed_idx = after_a_rel
            .iter()
            .position(|e| matches!(
                e,
                Input::EnteredKeys(keys) if keys.as_slice() == [(PhysicalKeyCode::AltLeft, None)]
            ))
            .expect("re-seed AltLeft for seat B");
        assert!(rel_idx < reseed_idx, "re-seed must follow seat A release");
        assert!(
            after_a_rel
                .iter()
                .all(|e| !matches!(e, Input::Physical(crate::PhysicalInput::Modifiers(m), ..) if !m.alt)),
            "merged Modifiers must keep alt true while seat B still holds AltLeft"
        );
    }

    // 5b. Seat A clicking primary button while seat B still holds AltLeft must keep merged alt.
    let mut p_enter = Vec::new();
    for w in [24u32, surf, 10 << 8, 10 << 8] { push_u32(&mut p_enter, w); }
    send_msg(&mut tx, ptr_a, 0, &p_enter)?;
    let mut p_btn = Vec::new();
    for w in [25u32, 31, 0x110, 1] { push_u32(&mut p_btn, w); }
    send_msg(&mut tx, ptr_a, 3, &p_btn)?;
    host_read_once(&host);
    let after_ptr = ov.dispatch().input;
    if has_xkb {
        assert!(after_ptr.iter().any(|e| matches!(e, Input::Physical(crate::PhysicalInput::Modifiers(m), ..) if m.alt)));
    }

    send_key(&mut tx, kbd_b, 26, 32, 56, 0)?;
    send_mods(&mut tx, kbd_b, 27, 0)?;
    host_read_once(&host);
    let after_b_rel = ov.dispatch().input;
    if has_xkb {
        assert!(after_b_rel.iter().any(|e| matches!(
            e,
            Input::Physical(crate::PhysicalInput::Key { key: PhysicalKeyCode::AltLeft, pressed: false, .. }, ..)
        )));
        assert!(after_b_rel.iter().all(|e| !matches!(e, Input::EnteredKeys(_))));
        assert!(after_b_rel.iter().any(|e| matches!(
            e,
            Input::Physical(crate::PhysicalInput::Modifiers(m), ..) if !m.alt
        )));
    }

    // 6. Overlapping live AltGraph (no Mods flag): A and B press 100, A releases (re-seeding B),
    //    then B leaves while A stays focused -> emits ClearEnteredKeys for AltGraph.
    send_key(&mut tx, kbd_a, 28, 40, 100, 1)?;
    send_key(&mut tx, kbd_b, 29, 41, 100, 1)?;
    send_key(&mut tx, kbd_a, 30, 42, 100, 0)?;
    host_read_once(&host);
    drop(ov.dispatch());
    send_leave(&mut tx, kbd_b, 31, surf)?;
    host_read_once(&host);
    let after_ag_leave = ov.dispatch().input;
    if has_xkb {
        assert!(after_ag_leave.iter().any(|e| matches!(
            e,
            Input::ClearEnteredKeys(keys) if keys.as_slice() == [(PhysicalKeyCode::AltRight, Some(Modifier::AltGraph))]
        )));
    }

    drop(ov);
    drop(host);
    drop(tx);
    srv.join().unwrap();
    Ok(())
}

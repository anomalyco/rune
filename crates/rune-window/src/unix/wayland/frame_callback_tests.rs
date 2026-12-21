//! Deterministic tests for Wayland `wl_surface.frame` / `wl_callback.done` pacing.

use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use rune_wayland::protocol::{
    wl_callback, wl_display, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface,
};
use rune_wayland::xdg::shell::client::{xdg_surface, xdg_toplevel};
use rune_wayland::{Connection, ObjectId, Proxy};

use crate::event::{ElementState, MouseButton, WindowEvent};
use crate::platform::wayland::WindowExtWayland;
use crate::unix::QueuedEvent;
use crate::window::WindowAttributes;

use super::event_loop::WaylandEventLoop;
use super::window::FrameCallbackState;

const XDG_TOPLEVEL_STATE_SUSPENDED: u32 = 9;
const WL_SEAT_CAPABILITY_POINTER: u32 = 1;
const WL_SEAT_CAPABILITY_KEYBOARD: u32 = 2;
const WL_SEAT_CAPABILITY_TOUCH: u32 = 4;
const WL_POINTER_AXIS_VERTICAL: u32 = 0;
const WL_POINTER_BUTTON_RELEASED: u32 = 0;
const WL_POINTER_BUTTON_PRESSED: u32 = 1;
const BTN_LEFT: u32 = 0x110;

#[test]
fn frame_callback_state_transition_table() {
    let mut state = FrameCallbackState::None;
    let mut next_id = 0u64;

    // Before initial configure, neither redrawing nor arming a callback is allowed.
    assert!(!state.can_redraw(false));
    assert!(!state.take_redraw_ready(false));
    assert_eq!(state.begin_request(false, &mut next_id), None);
    assert_eq!(state, FrameCallbackState::None);
    assert_eq!(next_id, 0);

    // After initial configure, redraw is immediately allowed without a callback in flight.
    assert!(state.can_redraw(true));
    assert!(state.take_redraw_ready(true));
    assert_eq!(state, FrameCallbackState::None);

    // None -> Requested allocates monotonic ID 1; duplicate requests are no-ops.
    assert_eq!(state.begin_request(true, &mut next_id), Some(1));
    assert_eq!(state, FrameCallbackState::Requested { id: 1 });
    assert!(!state.can_redraw(true));
    assert!(!state.take_redraw_ready(true));
    assert_eq!(state.begin_request(true, &mut next_id), None);
    assert_eq!(next_id, 1);

    // Stale or unknown callback IDs are ignored.
    assert!(!state.on_done(0));
    assert!(!state.on_done(2));
    assert_eq!(state, FrameCallbackState::Requested { id: 1 });
    assert!(!state.can_redraw(true));

    // Matching callback ID moves Requested -> Received; duplicate done is ignored.
    assert!(state.on_done(1));
    assert_eq!(state, FrameCallbackState::Received);
    assert!(!state.on_done(1));
    assert!(state.can_redraw(true));

    // Consuming a ready redraw resets Received -> None.
    assert!(state.take_redraw_ready(true));
    assert_eq!(state, FrameCallbackState::None);

    // Received may also transition directly to Requested if a frame is presented without redraw.
    assert_eq!(state.begin_request(true, &mut next_id), Some(2));
    assert!(state.on_done(2));
    assert_eq!(state.begin_request(true, &mut next_id), Some(3));
    assert_eq!(state, FrameCallbackState::Requested { id: 3 });

    // Cancellation (e.g. SUSPENDED -> visible) clears the in-flight request; late done is ignored.
    state.cancel();
    assert_eq!(state, FrameCallbackState::None);
    assert!(state.can_redraw(true));
    assert!(!state.on_done(3));
    assert_eq!(state.begin_request(true, &mut next_id), Some(4));
    assert_eq!(next_id, 4);

    // Repeated cancel while idle is a no-op.
    state.cancel();
    state.cancel();
    assert_eq!(state, FrameCallbackState::None);

    // Counter wrap skips 0 so callback IDs remain non-zero.
    state.cancel();
    next_id = u64::MAX;
    assert_eq!(state.begin_request(true, &mut next_id), Some(1));
    assert_eq!(next_id, 1);
}

fn read_wire_msg(stream: &mut UnixStream) -> Option<(u32, u16, Vec<u8>)> {
    let mut header = [0u8; 8];
    match stream.read(&mut header[..1]) {
        Ok(0) => return None,
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::WouldBlock => return None,
        Err(err) => panic!("mock wayland server read error: {err}"),
    }
    stream.set_nonblocking(false).expect("set blocking");
    stream.read_exact(&mut header[1..]).expect("read wire header tail");
    let sender = u32::from_ne_bytes([header[0], header[1], header[2], header[3]]);
    let size_op = u32::from_ne_bytes([header[4], header[5], header[6], header[7]]);
    let size = (size_op >> 16) as usize;
    let opcode = (size_op & 0xffff) as u16;
    assert!(size >= 8, "invalid wire message size {size}");
    let mut payload = vec![0u8; size - 8];
    if !payload.is_empty() {
        stream.read_exact(&mut payload).expect("read wire payload");
    }
    stream.set_nonblocking(true).expect("restore nonblocking");
    Some((sender, opcode, payload))
}

fn read_u32(payload: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes([
        payload[offset],
        payload[offset + 1],
        payload[offset + 2],
        payload[offset + 3],
    ])
}

fn drain_wire_msgs(stream: &mut UnixStream) -> Vec<(u32, u16, Vec<u8>)> {
    stream.set_nonblocking(true).expect("set nonblocking");
    let mut out = Vec::new();
    while let Some(msg) = read_wire_msg(stream) {
        out.push(msg);
    }
    stream.set_nonblocking(false).expect("set blocking");
    out
}

fn send_wire_words(stream: &mut UnixStream, sender: u32, opcode: u16, words: &[u32]) {
    let size = ((2 + words.len()) * 4) as u32;
    let mut buf = Vec::with_capacity(size as usize);
    buf.extend_from_slice(&sender.to_ne_bytes());
    buf.extend_from_slice(&((size << 16) | u32::from(opcode)).to_ne_bytes());
    for &word in words {
        buf.extend_from_slice(&word.to_ne_bytes());
    }
    stream.write_all(&buf).expect("write wire event");
}

fn send_registry_global(
    stream: &mut UnixStream,
    registry_id: u32,
    name: u32,
    interface: &str,
    version: u32,
) {
    let bytes = interface.as_bytes();
    let str_len = (bytes.len() + 1) as u32;
    let padded = (str_len as usize).next_multiple_of(4);
    let size = (8 + 4 + 4 + padded + 4) as u32;
    let mut buf = Vec::with_capacity(size as usize);
    buf.extend_from_slice(&registry_id.to_ne_bytes());
    buf.extend_from_slice(&((size << 16) | u32::from(wl_registry::EVT_GLOBAL_OPCODE)).to_ne_bytes());
    buf.extend_from_slice(&name.to_ne_bytes());
    buf.extend_from_slice(&str_len.to_ne_bytes());
    buf.extend_from_slice(bytes);
    buf.push(0);
    buf.resize(buf.len() + (padded - bytes.len() - 1), 0);
    buf.extend_from_slice(&version.to_ne_bytes());
    stream.write_all(&buf).expect("write wl_registry.global");
}

fn send_callback_done(stream: &mut UnixStream, cb_id: u32, timestamp: u32) {
    send_wire_words(stream, cb_id, wl_callback::EVT_DONE_OPCODE, &[timestamp]);
    send_wire_words(stream, 1, wl_display::EVT_DELETE_ID_OPCODE, &[cb_id]);
}

fn send_xdg_configure(
    stream: &mut UnixStream,
    toplevel_id: u32,
    xdg_surface_id: u32,
    width: i32,
    height: i32,
    states: &[u32],
    serial: u32,
) {
    let mut words = Vec::with_capacity(3 + states.len());
    words.push(width as u32);
    words.push(height as u32);
    words.push((states.len() * 4) as u32);
    words.extend_from_slice(states);
    send_wire_words(stream, toplevel_id, xdg_toplevel::EVT_CONFIGURE_OPCODE, &words);
    send_wire_words(stream, xdg_surface_id, xdg_surface::EVT_CONFIGURE_OPCODE, &[serial]);
}

fn send_pointer_axis_frame(stream: &mut UnixStream, pointer_id: u32, time: u32, fixed_delta: i32) {
    send_wire_words(
        stream,
        pointer_id,
        wl_pointer::EVT_AXIS_OPCODE,
        &[time, WL_POINTER_AXIS_VERTICAL, fixed_delta as u32],
    );
    send_wire_words(stream, pointer_id, wl_pointer::EVT_FRAME_OPCODE, &[]);
}

fn frame_request_ids(msgs: &[(u32, u16, Vec<u8>)], surface_id: u32) -> Vec<u32> {
    msgs.iter()
        .filter(|(sender, opcode, payload)| {
            *sender == surface_id && *opcode == wl_surface::REQ_FRAME_OPCODE && payload.len() == 4
        })
        .map(|(_, _, payload)| read_u32(payload, 0))
        .collect()
}

fn read_blocking_msg(stream: &mut UnixStream) -> std::io::Result<(u32, u16, Vec<u8>)> {
    let mut header = [0u8; 8];
    stream.read_exact(&mut header)?;
    let sender = u32::from_ne_bytes([header[0], header[1], header[2], header[3]]);
    let size_op = u32::from_ne_bytes([header[4], header[5], header[6], header[7]]);
    let size = (size_op >> 16) as usize;
    let opcode = (size_op & 0xffff) as u16;
    assert!(size >= 8, "invalid wire message size {size}");
    let mut payload = vec![0u8; size - 8];
    if !payload.is_empty() {
        stream.read_exact(&mut payload)?;
    }
    Ok((sender, opcode, payload))
}

#[test]
fn wayland_frame_callback_paces_redraws_and_recovers_on_unsuspend_and_close() {
    let Ok((client, mut server)) = UnixStream::pair() else {
        return;
    };
    server.set_read_timeout(Some(Duration::from_secs(5))).expect("set read timeout");
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };

    let handshake = thread::spawn(move || -> Result<UnixStream, String> {
        let mut registry_id = 0u32;
        let mut sync_count = 0u32;
        while sync_count < 2 {
            let (sender, opcode, payload) = match read_blocking_msg(&mut server) {
                Ok(msg) => msg,
                Err(err) => {
                    server.shutdown(Shutdown::Both).ok();
                    drop(server);
                    return Err(format!("mock handshake failed after {sync_count}/2 syncs: {err}"));
                }
            };
            if sender == 1 && opcode == wl_display::REQ_GET_REGISTRY_OPCODE {
                registry_id = read_u32(&payload, 0);
                send_registry_global(&mut server, registry_id, 1, "wl_compositor", 6);
                send_registry_global(&mut server, registry_id, 2, "xdg_wm_base", 6);
                send_registry_global(&mut server, registry_id, 3, "wl_seat", 5);
            } else if sender == registry_id && registry_id != 0 && opcode == wl_registry::REQ_BIND_OPCODE {
                let name = read_u32(&payload, 0);
                let str_len = read_u32(&payload, 4) as usize;
                let padded = str_len.next_multiple_of(4);
                let new_id = read_u32(&payload, 12 + padded);
                if name == 3 {
                    send_wire_words(
                        &mut server,
                        new_id,
                        wl_seat::EVT_CAPABILITIES_OPCODE,
                        &[WL_SEAT_CAPABILITY_POINTER],
                    );
                }
            } else if sender == 1 && opcode == wl_display::REQ_SYNC_OPCODE {
                let cb_id = read_u32(&payload, 0);
                send_callback_done(&mut server, cb_id, sync_count);
                sync_count += 1;
            }
        }
        Ok(server)
    });

    let event_loop_res = WaylandEventLoop::<()>::from_connection(conn);
    let mut server = handshake
        .join()
        .expect("handshake thread panicked")
        .expect("mock handshake failed");
    let mut event_loop = event_loop_res.expect("init event loop");
    event_loop.conn.flush().expect("flush initial requests");
    let _ = drain_wire_msgs(&mut server);

    let active = event_loop.make_active_loop();
    let window = active.create_window(WindowAttributes::default()).expect("create window");
    let window_id = window.id();
    let _ = drain_wire_msgs(&mut server);

    let (surface_id, xdg_surface_id, xdg_toplevel_id, pointer_id, redraw_flag) = {
        let st = event_loop.state.borrow();
        let win = st.windows.get(&window_id).expect("window state").lock().unwrap();
        let ptr_id = st
            .seats
            .values()
            .find_map(|s| s.pointer.as_ref().map(|p| p.pointer.id().protocol_id()))
            .expect("wl_pointer bound");
        let flag = st.redraw_flags.get(&window_id).expect("redraw flag").clone();
        (
            win.wl_surface.id().protocol_id(),
            win.xdg_surface.id().protocol_id(),
            win.xdg_toplevel.id().protocol_id(),
            ptr_id,
            flag,
        )
    };

    // Pre-configure `pre_present_notify` is a no-op and redraws stay blocked.
    window.pre_present_notify();
    window.request_redraw();
    assert!(frame_request_ids(&drain_wire_msgs(&mut server), surface_id).is_empty());
    assert!(!event_loop.state.borrow().has_pending_redraws());
    assert!(event_loop.state.borrow().take_ready_redraws().is_empty());

    // Initial configure unblocks redraw and lets pointer enter the surface.
    send_xdg_configure(&mut server, xdg_toplevel_id, xdg_surface_id, 800, 600, &[], 1);
    send_wire_words(
        &mut server,
        pointer_id,
        wl_pointer::EVT_ENTER_OPCODE,
        &[10, surface_id, 16 << 8, 16 << 8],
    );
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll initial configure");
    assert!(event_loop.state.borrow().has_pending_redraws());
    assert_eq!(event_loop.state.borrow().take_ready_redraws(), vec![window_id]);
    assert!(!redraw_flag.load(Ordering::Acquire));
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    let _ = drain_wire_msgs(&mut server);

    // First `pre_present_notify` emits one `wl_surface.frame`; duplicate is a no-op.
    window.pre_present_notify();
    window.pre_present_notify();
    let cb1_ids = frame_request_ids(&drain_wire_msgs(&mut server), surface_id);
    assert_eq!(cb1_ids.len(), 1);
    let cb1_id = cb1_ids[0];
    let cb1_obj_id: ObjectId = event_loop
        .state
        .borrow()
        .windows
        .get(&window_id)
        .unwrap()
        .lock()
        .unwrap()
        .pending_frame_callback
        .as_ref()
        .expect("pending frame callback")
        .1
        .id();
    assert!(event_loop.conn.object_info(cb1_obj_id.clone()).is_ok());

    // Multiple scroll axis frames and redraw requests stay coalesced while cb1 is in flight.
    send_pointer_axis_frame(&mut server, pointer_id, 100, 12 * 256);
    send_pointer_axis_frame(&mut server, pointer_id, 108, 18 * 256);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll axis events");
    let wheel_count = event_loop
        .state
        .borrow_mut()
        .events_sink
        .drain()
        .filter(|ev| matches!(ev, QueuedEvent::Window { event: WindowEvent::MouseWheel { .. }, .. }))
        .count();
    assert_eq!(wheel_count, 2);

    window.request_redraw();
    event_loop.poll_once(Some(Duration::ZERO)).expect("drain initial wake pipe");
    assert!(!event_loop.state.borrow().has_pending_redraws());
    assert!(event_loop.state.borrow().take_ready_redraws().is_empty());
    assert!(redraw_flag.load(Ordering::Acquire));

    // Repeated `request_redraw` while already dirty writes no extra wake-pipe byte.
    event_loop.state.borrow_mut().dispatched_events = false;
    window.request_redraw();
    window.request_redraw();
    event_loop.poll_once(Some(Duration::ZERO)).expect("poll coalesced redraw");
    assert!(!event_loop.state.borrow().dispatched_events);
    assert!(!event_loop.state.borrow().has_pending_redraws());
    assert!(redraw_flag.load(Ordering::Acquire));

    // `wl_callback.done` wakes the loop and releases one coalesced redraw.
    send_callback_done(&mut server, cb1_id, 116);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll cb1 done");
    assert!(event_loop.state.borrow().dispatched_events);
    assert!(event_loop.state.borrow().has_pending_redraws());
    assert!(event_loop.conn.object_info(cb1_obj_id).is_err());
    assert_eq!(event_loop.state.borrow().take_ready_redraws(), vec![window_id]);
    assert!(event_loop.state.borrow().take_ready_redraws().is_empty());
    assert!(!redraw_flag.load(Ordering::Acquire));

    // `wl_callback.done` while idle records `Received` without waking `dispatched_events`.
    window.pre_present_notify();
    let cb2_ids = frame_request_ids(&drain_wire_msgs(&mut server), surface_id);
    assert_eq!(cb2_ids.len(), 1);
    event_loop.state.borrow_mut().dispatched_events = false;
    send_callback_done(&mut server, cb2_ids[0], 132);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll idle cb2 done");
    assert!(!event_loop.state.borrow().dispatched_events);
    assert!(!event_loop.state.borrow().has_pending_redraws());
    assert_eq!(
        event_loop
            .state
            .borrow()
            .windows
            .get(&window_id)
            .unwrap()
            .lock()
            .unwrap()
            .frame_callback_state,
        FrameCallbackState::Received
    );

    // `SUSPENDED -> visible` cancels an in-flight callback so redraws cannot stall.
    window.pre_present_notify();
    let cb3_ids = frame_request_ids(&drain_wire_msgs(&mut server), surface_id);
    assert_eq!(cb3_ids.len(), 1);
    let cb3_id = cb3_ids[0];
    let cb3_obj_id = event_loop
        .state
        .borrow()
        .windows
        .get(&window_id)
        .unwrap()
        .lock()
        .unwrap()
        .pending_frame_callback
        .as_ref()
        .expect("pending cb3")
        .1
        .id();
    window.request_redraw();
    event_loop.poll_once(Some(Duration::ZERO)).expect("drain wake pipe");
    send_xdg_configure(
        &mut server,
        xdg_toplevel_id,
        xdg_surface_id,
        800,
        600,
        &[XDG_TOPLEVEL_STATE_SUSPENDED],
        2,
    );
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll suspended");
    let occluded_true = event_loop
        .state
        .borrow_mut()
        .events_sink
        .drain()
        .any(|ev| matches!(ev, QueuedEvent::Window { event: WindowEvent::Occluded(true), .. }));
    assert!(occluded_true);
    assert!(!event_loop.state.borrow().has_pending_redraws());

    send_xdg_configure(&mut server, xdg_toplevel_id, xdg_surface_id, 800, 600, &[], 3);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll unsuspended");
    let occluded_false = event_loop
        .state
        .borrow_mut()
        .events_sink
        .drain()
        .any(|ev| matches!(ev, QueuedEvent::Window { event: WindowEvent::Occluded(false), .. }));
    assert!(occluded_false);
    assert!(event_loop.conn.object_info(cb3_obj_id).is_err());
    assert!(event_loop.state.borrow().has_pending_redraws());
    assert_eq!(event_loop.state.borrow().take_ready_redraws(), vec![window_id]);

    // Late `done` for the cancelled callback is ignored cleanly.
    send_callback_done(&mut server, cb3_id, 148);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll late cb3 done");
    let _ = drain_wire_msgs(&mut server);

    // `cancel_present_notify` (e.g. uncommitted/failed present) restores immediate redraw and
    // ignores stale `wl_callback.done` for the cancelled callback ID.
    window.pre_present_notify();
    let cb_cancel_ids = frame_request_ids(&drain_wire_msgs(&mut server), surface_id);
    assert_eq!(cb_cancel_ids.len(), 1);
    let cb_cancel_id = cb_cancel_ids[0];
    let (cb_cancel_seq, cb_cancel_obj_id) = {
        let st = event_loop.state.borrow();
        let win = st.windows.get(&window_id).unwrap().lock().unwrap();
        let (seq, cb) = win.pending_frame_callback.as_ref().expect("pending cb_cancel");
        assert!(!win.can_redraw());
        (*seq, cb.id())
    };
    window.request_redraw();
    event_loop.poll_once(Some(Duration::ZERO)).expect("drain wake pipe before cancel");
    assert!(!event_loop.state.borrow().has_pending_redraws());

    window.cancel_present_notify();
    assert!(event_loop.conn.object_info(cb_cancel_obj_id).is_err());
    {
        let st = event_loop.state.borrow();
        let mut win = st.windows.get(&window_id).unwrap().lock().unwrap();
        assert!(win.can_redraw());
        assert_eq!(win.frame_callback_state, FrameCallbackState::None);
        assert!(win.pending_frame_callback.is_none());
        assert!(!win.frame_callback_received(cb_cancel_seq));
    }
    assert!(event_loop.state.borrow().has_pending_redraws());
    assert_eq!(event_loop.state.borrow().take_ready_redraws(), vec![window_id]);
    send_callback_done(&mut server, cb_cancel_id, 156);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll stale cancelled done");
    window.cancel_present_notify();

    // Closing the window before `done` destroys the pending `WlCallback` and destroys `wl_surface`.
    window.pre_present_notify();
    let cb4_ids = frame_request_ids(&drain_wire_msgs(&mut server), surface_id);
    assert_eq!(cb4_ids.len(), 1);
    let cb4_id = cb4_ids[0];
    let cb4_obj_id = event_loop
        .state
        .borrow()
        .windows
        .get(&window_id)
        .unwrap()
        .lock()
        .unwrap()
        .pending_frame_callback
        .as_ref()
        .expect("pending cb4")
        .1
        .id();
    assert!(event_loop.conn.object_info(cb4_obj_id.clone()).is_ok());

    drop(window);
    drop(active);
    let removed = event_loop.state.borrow_mut().take_closed_windows();
    assert_eq!(removed.len(), 1);
    drop(removed);

    assert!(event_loop.conn.object_info(cb4_obj_id).is_err());
    let close_msgs = drain_wire_msgs(&mut server);
    assert!(
        close_msgs
            .iter()
            .any(|(sender, opcode, _)| *sender == surface_id && *opcode == wl_surface::REQ_DESTROY_OPCODE),
        "expected wl_surface.destroy on close"
    );

    send_callback_done(&mut server, cb4_id, 164);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll late cb4 done");
}

fn wl_fixed(value: f64) -> u32 {
    (value * 256.0).round() as i32 as u32
}

fn send_pointer_frame(stream: &mut UnixStream, pointer_id: u32) {
    send_wire_words(stream, pointer_id, wl_pointer::EVT_FRAME_OPCODE, &[]);
}

#[test]
fn wayland_pointer_position_survives_keyboard_leave_and_tracks_active_seat() {
    let Ok((client, mut server)) = UnixStream::pair() else {
        return;
    };
    server.set_read_timeout(Some(Duration::from_secs(5))).expect("set read timeout");
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };

    let handshake = thread::spawn(move || -> Result<UnixStream, String> {
        let mut registry_id = 0u32;
        let mut sync_count = 0u32;
        while sync_count < 2 {
            let (sender, opcode, payload) = match read_blocking_msg(&mut server) {
                Ok(msg) => msg,
                Err(err) => {
                    server.shutdown(Shutdown::Both).ok();
                    drop(server);
                    return Err(format!("mock handshake failed after {sync_count}/2 syncs: {err}"));
                }
            };
            if sender == 1 && opcode == wl_display::REQ_GET_REGISTRY_OPCODE {
                registry_id = read_u32(&payload, 0);
                send_registry_global(&mut server, registry_id, 1, "wl_compositor", 6);
                send_registry_global(&mut server, registry_id, 2, "xdg_wm_base", 6);
                send_registry_global(&mut server, registry_id, 3, "wl_seat", 5);
                send_registry_global(&mut server, registry_id, 4, "wl_seat", 5);
            } else if sender == registry_id && registry_id != 0 && opcode == wl_registry::REQ_BIND_OPCODE {
                let name = read_u32(&payload, 0);
                let padded = (read_u32(&payload, 4) as usize).next_multiple_of(4);
                let new_id = read_u32(&payload, 12 + padded);
                if name == 3 {
                    send_wire_words(
                        &mut server,
                        new_id,
                        wl_seat::EVT_CAPABILITIES_OPCODE,
                        &[WL_SEAT_CAPABILITY_POINTER | WL_SEAT_CAPABILITY_KEYBOARD],
                    );
                } else if name == 4 {
                    send_wire_words(
                        &mut server,
                        new_id,
                        wl_seat::EVT_CAPABILITIES_OPCODE,
                        &[WL_SEAT_CAPABILITY_POINTER],
                    );
                }
            } else if sender == 1 && opcode == wl_display::REQ_SYNC_OPCODE {
                send_callback_done(&mut server, read_u32(&payload, 0), sync_count);
                sync_count += 1;
            }
        }
        Ok(server)
    });

    let event_loop_res = WaylandEventLoop::<()>::from_connection(conn);
    let mut server = handshake
        .join()
        .expect("handshake thread panicked")
        .expect("mock handshake failed");
    let mut event_loop = event_loop_res.expect("init event loop");
    event_loop.conn.flush().expect("flush initial requests");
    let _ = drain_wire_msgs(&mut server);

    let active = event_loop.make_active_loop();
    let win1 = active.create_window(WindowAttributes::default()).expect("create win1");
    let win2 = active.create_window(WindowAttributes::default()).expect("create win2");
    let wl1 = win1.inner.as_wayland().unwrap();
    let wl2 = win2.inner.as_wayland().unwrap();
    let (id1, surf1_id, surf2_id) =
        (win1.id(), wl1.wayland_surface_protocol_id(), wl2.wayland_surface_protocol_id());
    event_loop.conn.flush().expect("flush windows");
    let _ = drain_wire_msgs(&mut server);

    let (ptr1_id, kb1_id, seat1_obj_id, ptr2_id, seat2_id, cursor_surface_id) = {
        let st = event_loop.state.borrow();
        let seat1 = st.seats.values().find(|s| s.global_name == 3).expect("seat 1 bound");
        let seat2 = st.seats.values().find(|s| s.global_name == 4).expect("seat 2 bound");
        let p1 = seat1.pointer.as_ref().expect("seat 1 pointer");
        let p2 = seat2.pointer.as_ref().expect("seat 2 pointer");
        (
            p1.pointer.id().protocol_id(),
            seat1.keyboard.as_ref().map(|k| k.keyboard.id().protocol_id()),
            seat1.seat.id(),
            p2.pointer.id().protocol_id(),
            seat2.seat.id().protocol_id(),
            p1.cursor_surface.as_ref().map(|s| s.id().protocol_id()),
        )
    };

    #[derive(Debug, PartialEq)]
    enum PtrEv { Move(f64, f64), Press, Release, Left }
    let collect_ptr = |events: Vec<QueuedEvent>| -> Vec<PtrEv> {
        events.into_iter().filter_map(|ev| match ev {
            QueuedEvent::Window { window_id, event } if window_id == id1 => match event {
                WindowEvent::CursorMoved { position, .. } => Some(PtrEv::Move(position.x, position.y)),
                WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => Some(PtrEv::Press),
                WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => Some(PtrEv::Release),
                WindowEvent::CursorLeft { .. } => Some(PtrEv::Left),
                _ => None,
            },
            _ => None,
        }).collect()
    };

    assert_eq!(wl1.wayland_pointer_position(), None);
    assert_eq!(wl2.wayland_pointer_position(), None);

    // Enter and motion store the latest surface-local logical position.
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_ENTER_OPCODE, &[10, surf1_id, wl_fixed(12.5), wl_fixed(34.25)]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll enter 1");
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    let _ = drain_wire_msgs(&mut server);
    assert_eq!(wl1.wayland_pointer_position(), Some((12.5, 34.25)));
    assert_eq!(win1.wayland_pointer_position(), Some((12.5, 34.25)));

    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_MOTION_OPCODE, &[11, wl_fixed(40.0), wl_fixed(20.5)]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll motion 1");
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    assert_eq!(wl1.wayland_pointer_position(), Some((40.0, 20.5)));

    // Focused stationary press emits no spurious `CursorMoved`.
    if let Some(kb_id) = kb1_id {
        send_wire_words(&mut server, kb_id, wl_keyboard::EVT_ENTER_OPCODE, &[12, surf1_id, 0]);
        event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll kbd enter");
        let evs: Vec<_> = event_loop.state.borrow_mut().events_sink.drain().collect();
        assert!(evs.iter().any(|ev| matches!(ev, QueuedEvent::Window { window_id, event: WindowEvent::Focused(true) } if *window_id == id1)));
    } else {
        assert!(wl1.state.lock().unwrap().add_seat_focus(seat1_obj_id.clone()));
    }
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_BUTTON_OPCODE, &[13, 19, BTN_LEFT, WL_POINTER_BUTTON_PRESSED]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll focused button");
    assert_eq!(collect_ptr(event_loop.state.borrow_mut().events_sink.drain().collect()), vec![PtrEv::Press]);

    // Blur keeps the entered position; an orphaned release emits no `CursorMoved` and does not
    // consume `needs_cursor_resync`, even if keyboard focus returns before the next press.
    if let Some(kb_id) = kb1_id {
        send_wire_words(&mut server, kb_id, wl_keyboard::EVT_LEAVE_OPCODE, &[14, surf1_id]);
        event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll kbd leave");
        let evs: Vec<_> = event_loop.state.borrow_mut().events_sink.drain().collect();
        assert!(evs.iter().any(|ev| matches!(ev, QueuedEvent::Window { window_id, event: WindowEvent::Focused(false) } if *window_id == id1)));
    } else {
        assert!(wl1.state.lock().unwrap().remove_seat_focus(&seat1_obj_id));
    }
    assert_eq!(wl1.wayland_pointer_position(), Some((40.0, 20.5)));

    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_BUTTON_OPCODE, &[15, 20, BTN_LEFT, WL_POINTER_BUTTON_RELEASED]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll orphan release");
    assert_eq!(collect_ptr(event_loop.state.borrow_mut().events_sink.drain().collect()), vec![PtrEv::Release]);

    if let Some(kb_id) = kb1_id {
        send_wire_words(&mut server, kb_id, wl_keyboard::EVT_ENTER_OPCODE, &[16, surf1_id, 0]);
        event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll kbd refocus");
        event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    } else {
        assert!(wl1.state.lock().unwrap().add_seat_focus(seat1_obj_id.clone()));
    }
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_BUTTON_OPCODE, &[17, 21, BTN_LEFT, WL_POINTER_BUTTON_PRESSED]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll post-refocus press");
    assert_eq!(
        collect_ptr(event_loop.state.borrow_mut().events_sink.drain().collect()),
        vec![PtrEv::Move(40.0, 20.5), PtrEv::Press],
    );

    // Same-batch blur -> stationary press -> motion preserves the press's coordinates before motion.
    if let Some(kb_id) = kb1_id {
        send_wire_words(&mut server, kb_id, wl_keyboard::EVT_LEAVE_OPCODE, &[18, surf1_id]);
    } else {
        assert!(wl1.state.lock().unwrap().remove_seat_focus(&seat1_obj_id));
    }
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_BUTTON_OPCODE, &[19, 22, BTN_LEFT, WL_POINTER_BUTTON_PRESSED]);
    send_pointer_frame(&mut server, ptr1_id);
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_MOTION_OPCODE, &[23, wl_fixed(70.0), wl_fixed(80.0)]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll batch press+motion");
    assert_eq!(
        collect_ptr(event_loop.state.borrow_mut().events_sink.drain().collect()),
        vec![PtrEv::Move(40.0, 20.5), PtrEv::Press, PtrEv::Move(70.0, 80.0)],
    );
    assert_eq!(wl1.wayland_pointer_position(), Some((70.0, 80.0)));

    // Same-batch blur -> stationary press -> leave preserves the press before `CursorLeft`.
    if let Some(kb_id) = kb1_id {
        send_wire_words(&mut server, kb_id, wl_keyboard::EVT_ENTER_OPCODE, &[20, surf1_id, 0]);
        send_wire_words(&mut server, kb_id, wl_keyboard::EVT_LEAVE_OPCODE, &[21, surf1_id]);
    } else {
        assert!(wl1.state.lock().unwrap().add_seat_focus(seat1_obj_id.clone()));
        assert!(wl1.state.lock().unwrap().remove_seat_focus(&seat1_obj_id));
    }
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_BUTTON_OPCODE, &[22, 24, BTN_LEFT, WL_POINTER_BUTTON_PRESSED]);
    send_pointer_frame(&mut server, ptr1_id);
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_LEAVE_OPCODE, &[23, surf1_id]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll batch press+leave");
    assert_eq!(
        collect_ptr(event_loop.state.borrow_mut().events_sink.drain().collect()),
        vec![PtrEv::Move(70.0, 80.0), PtrEv::Press, PtrEv::Left],
    );
    assert_eq!(wl1.wayland_pointer_position(), None);

    // Motion after blur clears `needs_cursor_resync`, so a following press emits no duplicate move.
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_ENTER_OPCODE, &[24, surf1_id, wl_fixed(10.0), wl_fixed(10.0)]);
    send_pointer_frame(&mut server, ptr1_id);
    if let Some(kb_id) = kb1_id {
        send_wire_words(&mut server, kb_id, wl_keyboard::EVT_ENTER_OPCODE, &[25, surf1_id, 0]);
        send_wire_words(&mut server, kb_id, wl_keyboard::EVT_LEAVE_OPCODE, &[26, surf1_id]);
    }
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll reenter+blur");
    if kb1_id.is_none() {
        assert!(wl1.state.lock().unwrap().add_seat_focus(seat1_obj_id.clone()));
        assert!(wl1.state.lock().unwrap().remove_seat_focus(&seat1_obj_id));
    }
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    let _ = drain_wire_msgs(&mut server);
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_MOTION_OPCODE, &[25, wl_fixed(25.0), wl_fixed(30.0)]);
    send_pointer_frame(&mut server, ptr1_id);
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_BUTTON_OPCODE, &[27, 26, BTN_LEFT, WL_POINTER_BUTTON_PRESSED]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll motion+press");
    assert_eq!(
        collect_ptr(event_loop.state.borrow_mut().events_sink.drain().collect()),
        vec![PtrEv::Move(25.0, 30.0), PtrEv::Press],
    );

    // Multi-seat: motion and button events promote the acting pointer to the back.
    send_wire_words(&mut server, ptr2_id, wl_pointer::EVT_ENTER_OPCODE, &[28, surf1_id, wl_fixed(90.0), wl_fixed(15.0)]);
    send_pointer_frame(&mut server, ptr2_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll enter 2");
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    let _ = drain_wire_msgs(&mut server);
    assert_eq!(wl1.wayland_pointer_position(), Some((90.0, 15.0)));

    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_MOTION_OPCODE, &[27, wl_fixed(42.0), wl_fixed(22.0)]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll motion seat 1");
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    assert_eq!(wl1.wayland_pointer_position(), Some((42.0, 22.0)));

    send_wire_words(&mut server, ptr2_id, wl_pointer::EVT_MOTION_OPCODE, &[28, wl_fixed(95.0), wl_fixed(18.0)]);
    send_pointer_frame(&mut server, ptr2_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll motion seat 2");
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    assert_eq!(wl1.wayland_pointer_position(), Some((95.0, 18.0)));

    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_BUTTON_OPCODE, &[29, 29, BTN_LEFT, WL_POINTER_BUTTON_PRESSED]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll button seat 1");
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    assert_eq!(wl1.wayland_pointer_position(), Some((42.0, 22.0)));

    // Direct enter onto another window without prior leave evicts seat 1 from win1 only.
    send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_ENTER_OPCODE, &[30, surf2_id, wl_fixed(7.5), wl_fixed(9.0)]);
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll enter win2");
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    let _ = drain_wire_msgs(&mut server);
    assert_eq!(wl2.wayland_pointer_position(), Some((7.5, 9.0)));
    assert_eq!(wl1.wayland_pointer_position(), Some((95.0, 18.0)));

    // Non-finite positions are rejected; entering a foreign surface or leaving clears win2.
    wl2.state.lock().unwrap().entered_pointers[0].position.x = f64::NAN;
    assert_eq!(wl2.wayland_pointer_position(), None);
    if let Some(foreign_id) = cursor_surface_id {
        send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_ENTER_OPCODE, &[31, foreign_id, wl_fixed(1.0), wl_fixed(1.0)]);
    } else {
        send_wire_words(&mut server, ptr1_id, wl_pointer::EVT_LEAVE_OPCODE, &[31, surf2_id]);
    }
    send_pointer_frame(&mut server, ptr1_id);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll clear win2");
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    assert!(wl2.state.lock().unwrap().entered_pointers.is_empty());

    // Dropping seat 2's pointer capability removes its entry from win1.
    send_wire_words(&mut server, seat2_id, wl_seat::EVT_CAPABILITIES_OPCODE, &[0]);
    event_loop.poll_once(Some(Duration::from_millis(200))).expect("poll seat2 drop pointer");
    event_loop.state.borrow_mut().events_sink.drain().for_each(drop);
    assert_eq!(wl1.wayland_pointer_position(), None);

    drop(win2);
    drop(win1);
    drop(active);
    let _ = event_loop.state.borrow_mut().take_closed_windows();
}

#[test]
fn windowless_event_loop_defers_seat_device_binds_until_create_window() {
    let Ok((client, mut server)) = UnixStream::pair() else {
        return;
    };
    server.set_read_timeout(Some(Duration::from_secs(5))).expect("set read timeout");
    let Ok(conn) = Connection::from_socket(client) else {
        return;
    };

    let handshake = thread::spawn(move || -> Result<(UnixStream, u32, Vec<(u32, u16, Vec<u8>)>), String> {
        let mut registry_id = 0u32;
        let mut seat_id = 0u32;
        let mut sync_count = 0u32;
        let mut seen = Vec::new();
        while sync_count < 2 {
            let (sender, opcode, payload) = read_blocking_msg(&mut server)
                .map_err(|e| format!("handshake failed after {sync_count}/2 syncs: {e}"))?;
            seen.push((sender, opcode, payload.clone()));
            if sender == 1 && opcode == wl_display::REQ_GET_REGISTRY_OPCODE {
                registry_id = read_u32(&payload, 0);
                send_registry_global(&mut server, registry_id, 1, "wl_compositor", 6);
                send_registry_global(&mut server, registry_id, 2, "xdg_wm_base", 6);
                send_registry_global(&mut server, registry_id, 3, "wl_seat", 5);
                #[cfg(feature = "wayland-full")]
                send_registry_global(&mut server, registry_id, 4, "zwp_text_input_manager_v3", 1);
            } else if sender == registry_id && registry_id != 0 && opcode == wl_registry::REQ_BIND_OPCODE {
                let name = read_u32(&payload, 0);
                let padded = (read_u32(&payload, 4) as usize).next_multiple_of(4);
                let new_id = read_u32(&payload, 12 + padded);
                if name == 3 {
                    seat_id = new_id;
                    let caps = WL_SEAT_CAPABILITY_POINTER | WL_SEAT_CAPABILITY_KEYBOARD | WL_SEAT_CAPABILITY_TOUCH;
                    send_wire_words(&mut server, new_id, wl_seat::EVT_CAPABILITIES_OPCODE, &[caps]);
                }
            } else if sender == 1 && opcode == wl_display::REQ_SYNC_OPCODE {
                send_callback_done(&mut server, read_u32(&payload, 0), sync_count);
                sync_count += 1;
            }
        }
        Ok((server, seat_id, seen))
    });

    let event_loop = WaylandEventLoop::<()>::from_connection(conn).expect("init event loop");
    let (mut server, seat_id, mut msgs) = handshake.join().expect("join").expect("handshake");
    assert_ne!(seat_id, 0, "wl_seat global must be bound");
    event_loop.conn.flush().expect("flush");
    msgs.extend(drain_wire_msgs(&mut server));

    let count_op = |list: &[(u32, u16, Vec<u8>)], op: u16| {
        list.iter().filter(|(s, o, _)| *s == seat_id && *o == op).count()
    };
    assert_eq!(count_op(&msgs, wl_seat::REQ_GET_POINTER_OPCODE), 0, "no get_pointer before create_window");
    assert_eq!(count_op(&msgs, wl_seat::REQ_GET_KEYBOARD_OPCODE), 0, "no get_keyboard before create_window");
    assert_eq!(count_op(&msgs, wl_seat::REQ_GET_TOUCH_OPCODE), 0, "no get_touch before create_window");
    {
        let st = event_loop.state.borrow();
        let seat = st.seats.values().next().expect("seat state");
        assert!(!st.seats_activated);
        assert!(seat.capabilities.contains(wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard | wl_seat::Capability::Touch));
        assert!(seat.pointer.is_none() && seat.keyboard.is_none() && seat.touch.is_none());
        #[cfg(feature = "wayland-full")]
        assert!(seat.text_input.is_none());
    }

    // Live serial forwarding works while windowless (e.g. from layer_shell's shared seat).
    let display_ptr = event_loop.conn.backend().display_ptr() as usize;
    crate::platform::wayland::record_live_serial_event(display_ptr, crate::platform::wayland::WaylandSerialEvent::PointerEnter { seat: 3, surface: 99 });
    crate::platform::wayland::record_live_serial_event(display_ptr, crate::platform::wayland::WaylandSerialEvent::PointerButton { seat: 3, serial: 77, pressed: true });
    assert_eq!(crate::platform::wayland::latest_input_serial(display_ptr).map(|s| s.serial), Some(77));

    // Creating the first window activates all cached seat capabilities at once.
    let active = event_loop.make_active_loop();
    let window = active.create_window(WindowAttributes::default()).expect("create window");
    event_loop.conn.flush().expect("flush after create_window");
    let after = drain_wire_msgs(&mut server);
    assert_eq!(count_op(&after, wl_seat::REQ_GET_POINTER_OPCODE), 1);
    assert_eq!(count_op(&after, wl_seat::REQ_GET_KEYBOARD_OPCODE), 1);
    assert_eq!(count_op(&after, wl_seat::REQ_GET_TOUCH_OPCODE), 1);
    assert!(event_loop.state.borrow().seats_activated);

    drop(window);
    drop(active);
    let _ = event_loop.state.borrow_mut().take_closed_windows();
}

use super::positioner::{
    ParentGeometry, XdgPositionerParams, buffer_scale_for_factor, requires_viewport_scale,
};
use crate::platform::wayland::serial::{CapturedSerial, InputKind, SerialEvent, SerialState, step as serial_step};
use crate::popup::{
    PopupAnchorEdge, PopupAnchorRect, PopupConstraintAdjustment, PopupGravity, PopupPlacement,
};

#[test]
fn positioner_translates_csd_origin_and_reverses_configure() {
    // Under sctk-adwaita CSD, window geometry starts at (0, -35) above inner content origin (0, 0).
    let csd = ParentGeometry::from_raw(0, -35, 800, 635);
    let placement = PopupPlacement::below(
        PopupAnchorRect::new(50.0, 10.0, 100.0, 28.0),
        (220.0, 150.0),
        6.0,
    )
    .reactive(true);

    let params = XdgPositionerParams::from_placement(&placement, 2.0, 5, Some(csd)).expect("valid");
    // Effective anchor y = 10 - 6 = 4; relative to window geometry origin -35 => 4 - (-35) = 39.
    assert_eq!(params.anchor_x, 50);
    assert_eq!(params.anchor_y, 39);
    assert_eq!(params.anchor_width, 100);
    assert_eq!(params.anchor_height, 40);
    assert_eq!(params.buffer_scale, 2);
    assert!(!params.needs_viewport_scale);
    // Compositor returns popup at window-geometry (50, 79) => content-local (50, 44) (= 10 + 28 + 6).
    assert_eq!(csd.configure_to_content(50, 79), (50, 44));
}

#[test]
fn positioner_always_clamps_to_parent_geometry_and_handles_both_sided_spill() {
    // Anchor overflows BOTH top (start = -10) and bottom (end = 60 inside parent height 40).
    let tiny = ParentGeometry::zero_origin(100, 40);
    let anchor = PopupAnchorRect::new(10.0, 0.0, 20.0, 40.0);

    let bottom_anchored = PopupPlacement::below(anchor, (80.0, 50.0), 10.0);
    let pb = XdgPositionerParams::from_placement(&bottom_anchored, 1.0, 5, Some(tiny)).expect("pb");
    assert_eq!((pb.anchor_y, pb.anchor_height), (0, 40));
    assert_eq!(pb.offset_y, 10, "Bottom anchor must spill positive bottom delta even when top also overflowed");

    let top_anchored = PopupPlacement::above(anchor, (80.0, 50.0), 10.0);
    let pt = XdgPositionerParams::from_placement(&top_anchored, 1.0, 5, Some(tiny)).expect("pt");
    assert_eq!((pt.anchor_y, pt.anchor_height), (0, 40));
    assert_eq!(pt.offset_y, -10, "Top anchor must spill negative top delta even when bottom also overflowed");

    // Horizontal simultaneous spill.
    let narrow = ParentGeometry::zero_origin(30, 100);
    let wide_anchor = PopupAnchorRect::new(0.0, 10.0, 30.0, 20.0);
    let right = PopupPlacement::right_of(wide_anchor, (80.0, 40.0), 7.0);
    let pr = XdgPositionerParams::from_placement(&right, 1.0, 5, Some(narrow)).expect("pr");
    assert_eq!(pr.offset_x, 7);
    let left = PopupPlacement::left_of(wide_anchor, (80.0, 40.0), 7.0);
    let pl = XdgPositionerParams::from_placement(&left, 1.0, 5, Some(narrow)).expect("pl");
    assert_eq!(pl.offset_x, -7);
}

#[test]
fn positioner_v1_v2_and_fractional_scale_viewport_contract() {
    let point = PopupPlacement::at_point(12.0, 24.0, (140.0, 80.0))
        .reactive(true)
        .parent_size(400.0, 300.0)
        .parent_configure_serial(9);

    let v2 = XdgPositionerParams::from_placement(&point, 1.0, 2, None).expect("v2");
    assert_eq!((v2.anchor_width, v2.anchor_height), (1, 1));
    assert!(!v2.reactive && v2.parent_size.is_none() && v2.parent_configure_serial.is_none());

    // Fractional scale (1.5x) keeps wl_surface buffer_scale = 1 (pairs with wp_viewport).
    let frac = XdgPositionerParams::from_placement(&point, 1.5, 5, None).expect("frac");
    assert_eq!(frac.buffer_scale, 1);
    assert!(frac.needs_viewport_scale);
    assert!(requires_viewport_scale(1.25));
    assert!(!requires_viewport_scale(2.0));
    assert_eq!(buffer_scale_for_factor(1.5), 2);
    assert_eq!(frac.anchor, PopupAnchorEdge::TopLeft);
    assert_eq!(frac.gravity, PopupGravity::BottomRight);
    assert_eq!(frac.constraints, PopupConstraintAdjustment::DEFAULT);

    let bad = PopupPlacement::new(PopupAnchorRect::new(0.0, 0.0, 10.0, 10.0), (0.0, 40.0));
    assert_eq!(XdgPositionerParams::from_placement(&bad, 1.0, 5, None), None);
}

#[test]
fn serial_state_popup_grab_is_press_only_and_surface_scoped() {
    let mut s = SerialState::default();
    let _ = serial_step(&mut s, SerialEvent::SeatAdded { seat: 3 });
    let _ = serial_step(&mut s, SerialEvent::PointerEnter { seat: 3, surface: 10 });
    // Release alone never yields a grab serial.
    let _ = serial_step(&mut s, SerialEvent::PointerButton { seat: 3, serial: 1, pressed: false });
    assert_eq!(s.latest_popup_grab_for_surface(10), None);
    // Press yields serial strictly for surface 10, never surface 20.
    let _ = serial_step(&mut s, SerialEvent::PointerButton { seat: 3, serial: 2, pressed: true });
    assert_eq!(
        s.latest_popup_grab_for_surface(10),
        Some(CapturedSerial { seat: 3, serial: 2, kind: InputKind::Pointer })
    );
    assert_eq!(s.latest_popup_grab_for_surface(20), None);
    // Subsequent release does NOT overwrite press serial 2.
    let _ = serial_step(&mut s, SerialEvent::PointerButton { seat: 3, serial: 3, pressed: false });
    assert_eq!(s.latest_popup_grab_for_surface(10).map(|c| c.serial), Some(2));
    // Keyboard key press on surface 20 yields key serial only for surface 20; release ignored.
    let _ = serial_step(&mut s, SerialEvent::KeyboardEnter { seat: 3, surface: 20 });
    let _ = serial_step(&mut s, SerialEvent::KeyboardKey { seat: 3, serial: 4, pressed: true });
    let _ = serial_step(&mut s, SerialEvent::KeyboardKey { seat: 3, serial: 5, pressed: false });
    assert_eq!(
        s.latest_popup_grab_for_surface(20),
        Some(CapturedSerial { seat: 3, serial: 4, kind: InputKind::Keyboard })
    );
    let _ = serial_step(&mut s, SerialEvent::WindowFocusLost { surface: 20 });
    assert_eq!(s.latest_popup_grab_for_surface(20), None);
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wire_tests {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use raw_window_handle::{AppKitDisplayHandle, RawDisplayHandle, WaylandDisplayHandle};
    use rune_core::linux_wayland::globals::{GlobalList, GlobalListContents, registry_queue_init};
    use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
    use rune_core::linux_wayland::protocol::wl_registry::{self, WlRegistry};
    use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
    use rune_core::linux_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
    use rune_core::linux_wayland::xdg::shell::client::xdg_surface::{self, XdgSurface};
    use rune_core::linux_wayland::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

    use super::super::positioner::ParentGeometry;
    use super::super::wire::{
        MAX_PENDING_EVENTS_PER_HOST, RawOpenParams, WireGrabRequest, WirePopupEvent, WirePopupKey,
        ack_configure, destroy_popup, drain_events, drain_pending_and_wake, open_raw,
        register_display_thread, reposition, set_host_waker, shutdown,
    };
    use crate::platform::wayland::wire_test_support::{
        host_read_once, push_str, push_u32, send_done, send_msg, u32_at,
    };
    use crate::popup::{PopupAnchorRect, PopupFallbackReason, PopupId, PopupPlacement};

    #[derive(Default)]
    struct HostState;

    impl Dispatch<WlRegistry, GlobalListContents> for HostState {
        fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlCompositor, ()> for HostState {
        fn event(_: &mut Self, _: &WlCompositor, _: <WlCompositor as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlSurface, ()> for HostState {
        fn event(_: &mut Self, _: &WlSurface, _: <WlSurface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<XdgWmBase, ()> for HostState {
        fn event(_: &mut Self, _: &XdgWmBase, _: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<XdgSurface, ()> for HostState {
        fn event(_: &mut Self, _: &XdgSurface, _: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Op {
        GetPointer,
        GetKeyboard,
        Pong(u32),
        PositionerAnchorRect(i32, i32, i32, i32),
        PositionerSize(i32, i32),
        PositionerReactive,
        PositionerDestroy(u32),
        GetPopup { xdg_surface: u32, popup: u32, parent: u32, positioner: u32 },
        Grab { popup: u32, serial: u32 },
        Reposition { popup: u32, token: u32 },
        AckConfigure { xdg_surface: u32, serial: u32 },
        WindowGeometry { xdg_surface: u32, w: i32, h: i32 },
        SurfaceCommit(u32),
        DestroyPopup(u32),
        DestroyXdgSurface(u32),
        DestroyWlSurface(u32),
        DestroyWmBase(u32),
    }

    fn i32_at(buf: &[u8], off: usize) -> i32 {
        i32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    }
    fn push_i32(buf: &mut Vec<u8>, v: i32) {
        buf.extend_from_slice(&v.to_ne_bytes());
    }

    enum ServerCmd {
        Ping(u32),
        ConfigurePopup { popup: u32, xdg_surface: u32, x: i32, y: i32, w: i32, h: i32, serial: u32 },
        Repositioned { popup: u32, token: u32 },
        PopupDone { popup: u32 },
        PreferredScale { surface: u32, factor: i32 },
    }

    struct MockServer {
        op_rx: mpsc::Receiver<Op>,
        cmd_tx: Option<mpsc::Sender<ServerCmd>>,
        violations: Arc<Mutex<Vec<String>>>,
        thread: Option<std::thread::JoinHandle<bool>>,
    }

    impl MockServer {
        fn send(&self, cmd: ServerCmd) {
            if let Some(tx) = self.cmd_tx.as_ref() {
                tx.send(cmd).ok();
            }
        }

        fn finish(mut self) {
            drop(self.cmd_tx.take());
            if let Some(thread) = self.thread.take() {
                let saw_eof = thread.join().expect("mock server thread panicked");
                assert!(saw_eof, "mock server exited via channel close while client socket was still open");
            }
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            drop(self.cmd_tx.take());
            if let Some(thread) = self.thread.take() {
                thread.join().ok();
            }
        }
    }

    /// Owns the client-side Wayland `Connection`, `EventQueue`, `GlobalList`, and parent proxies
    /// so `shutdown()` runs before `Connection` drops and every connection clone drops before
    /// `MockServer` joins (including while unwinding from a panic).
    struct HostGuard {
        _parent_xdg: Option<XdgSurface>,
        _parent_wl: Option<WlSurface>,
        _wm_base: Option<XdgWmBase>,
        _compositor: Option<WlCompositor>,
        _qh: Option<QueueHandle<HostState>>,
        _globals: Option<GlobalList>,
        _host_queue: Option<EventQueue<HostState>>,
        conn: Connection,
    }

    impl HostGuard {
        fn bare(client: UnixStream) -> Self {
            let conn = Connection::from_socket(client).expect("socket");
            Self {
                _parent_xdg: None,
                _parent_wl: None,
                _wm_base: None,
                _compositor: None,
                _qh: None,
                _globals: None,
                _host_queue: None,
                conn,
            }
        }

        fn with_parent(
            client: UnixStream,
            wm_base_max_ver: u32,
        ) -> (Self, NonNull<std::ffi::c_void>, u32) {
            let conn = Connection::from_socket(client).expect("socket");
            let (globals, host_queue) = registry_queue_init::<HostState>(&conn).expect("globals");
            let qh = host_queue.handle();
            let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).expect("compositor");
            let wm_base = globals
                .bind::<XdgWmBase, _, _>(&qh, 1..=wm_base_max_ver, ())
                .expect("wm_base");
            let parent_wl = compositor.create_surface(&qh, ());
            let parent_xdg = wm_base.get_xdg_surface(&parent_wl, &qh, ());
            let parent_xdg_ptr =
                NonNull::new(parent_xdg.id().as_ptr().cast()).expect("parent xdg ptr");
            let parent_xdg_id = parent_xdg.id().protocol_id();
            conn.flush().ok();
            let guard = Self {
                _parent_xdg: Some(parent_xdg),
                _parent_wl: Some(parent_wl),
                _wm_base: Some(wm_base),
                _compositor: Some(compositor),
                _qh: Some(qh),
                _globals: Some(globals),
                _host_queue: Some(host_queue),
                conn,
            };
            (guard, parent_xdg_ptr, parent_xdg_id)
        }

        fn display_ptr(&self) -> usize {
            self.conn.display().id().as_ptr() as usize
        }

        fn display_handle(&self) -> RawDisplayHandle {
            display_handle(&self.conn)
        }
    }

    impl Drop for HostGuard {
        fn drop(&mut self) {
            shutdown();
        }
    }

    fn spawn_server(mut server: UnixStream, wm_base_version: Option<u32>) -> MockServer {
        let (op_tx, op_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::channel::<ServerCmd>();
        let violations = Arc::new(Mutex::new(Vec::<String>::new()));
        let viol_thread = Arc::clone(&violations);
        server.set_read_timeout(Some(Duration::from_millis(20))).ok();
        let thread = std::thread::spawn(move || -> bool {
            let mut registries = Vec::<u32>::new();
            let mut compositors = Vec::<u32>::new();
            let mut wm_bases = Vec::<u32>::new();
            let mut seats = Vec::<u32>::new();
            let mut surfaces = Vec::<u32>::new();
            let mut positioners = Vec::<u32>::new();
            let mut xdg_surfaces = Vec::<u32>::new();
            let mut popup_parent_xdg = HashMap::<u32, u32>::new();
            let mut popup_own_xdg = HashMap::<u32, u32>::new();
            let mut grab_stack = Vec::<u32>::new();
            let mut header = [0u8; 8];

            loop {
                let mut cmd_closed = false;
                loop {
                    match cmd_rx.try_recv() {
                        Ok(cmd) => match cmd {
                            ServerCmd::Ping(serial) => {
                                if let Some(&wb) = wm_bases.last() {
                                    let mut p = Vec::new();
                                    push_u32(&mut p, serial);
                                    send_msg(&mut server, wb, 0, &p).ok();
                                }
                            }
                            ServerCmd::ConfigurePopup { popup, xdg_surface, x, y, w, h, serial } => {
                                let mut p = Vec::new();
                                push_i32(&mut p, x);
                                push_i32(&mut p, y);
                                push_i32(&mut p, w);
                                push_i32(&mut p, h);
                                send_msg(&mut server, popup, 0, &p).ok();
                                let mut s = Vec::new();
                                push_u32(&mut s, serial);
                                send_msg(&mut server, xdg_surface, 0, &s).ok();
                            }
                            ServerCmd::Repositioned { popup, token } => {
                                let mut p = Vec::new();
                                push_u32(&mut p, token);
                                send_msg(&mut server, popup, 2, &p).ok();
                            }
                            ServerCmd::PopupDone { popup } => {
                                send_msg(&mut server, popup, 1, &[]).ok();
                            }
                            ServerCmd::PreferredScale { surface, factor } => {
                                let mut p = Vec::new();
                                push_i32(&mut p, factor);
                                send_msg(&mut server, surface, 2, &p).ok();
                            }
                        },
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            cmd_closed = true;
                            break;
                        }
                    }
                }
                match server.read_exact(&mut header) {
                    Ok(()) => {}
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                        if cmd_closed {
                            return false;
                        }
                        continue;
                    }
                    Err(_) => return true,
                }
                let sender = u32_at(&header, 0);
                let word1 = u32_at(&header, 4);
                let (size, opcode) = ((word1 >> 16) as usize, (word1 & 0xffff) as u16);
                if size < 8 {
                    return false;
                }
                let mut payload = vec![0u8; size - 8];
                if server.read_exact(&mut payload).is_err() {
                    return true;
                }
                if sender == 1 && opcode == 1 && payload.len() >= 4 {
                    let reg = u32_at(&payload, 0);
                    registries.push(reg);
                    let mut globals = vec![(1u32, "wl_compositor", 6u32), (3, "wl_seat", 5)];
                    if let Some(ver) = wm_base_version {
                        globals.push((2, "xdg_wm_base", ver));
                    }
                    for (name, iface, ver) in globals {
                        let mut p = Vec::new();
                        push_u32(&mut p, name);
                        push_str(&mut p, iface);
                        push_u32(&mut p, ver);
                        send_msg(&mut server, reg, 0, &p).ok();
                    }
                } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                    send_done(&mut server, u32_at(&payload, 0), 0).ok();
                } else if registries.contains(&sender) && opcode == 0 && payload.len() >= 8 {
                    let name = u32_at(&payload, 0);
                    let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                    if payload.len() >= off + 4 {
                        let bound = u32_at(&payload, off);
                        match name {
                            1 => compositors.push(bound),
                            2 => wm_bases.push(bound),
                            3 => {
                                seats.push(bound);
                                let mut p = Vec::new();
                                push_u32(&mut p, 3); // pointer | keyboard
                                send_msg(&mut server, bound, 0, &p).ok();
                            }
                            _ => {}
                        }
                    }
                } else if seats.contains(&sender) {
                    match opcode {
                        0 => { op_tx.send(Op::GetPointer).ok(); }
                        1 => { op_tx.send(Op::GetKeyboard).ok(); }
                        _ => {}
                    }
                } else if compositors.contains(&sender) && opcode == 0 && payload.len() >= 4 {
                    surfaces.push(u32_at(&payload, 0));
                } else if wm_bases.contains(&sender) {
                    match opcode {
                        0 => { op_tx.send(Op::DestroyWmBase(sender)).ok(); }
                        1 if payload.len() >= 4 => positioners.push(u32_at(&payload, 0)),
                        2 if payload.len() >= 8 => xdg_surfaces.push(u32_at(&payload, 0)),
                        3 if payload.len() >= 4 => { op_tx.send(Op::Pong(u32_at(&payload, 0))).ok(); }
                        _ => {}
                    }
                } else if positioners.contains(&sender) {
                    match opcode {
                        0 => { op_tx.send(Op::PositionerDestroy(sender)).ok(); }
                        1 if payload.len() >= 8 => {
                            op_tx.send(Op::PositionerSize(i32_at(&payload, 0), i32_at(&payload, 4))).ok();
                        }
                        2 if payload.len() >= 16 => {
                            op_tx.send(Op::PositionerAnchorRect(
                                i32_at(&payload, 0),
                                i32_at(&payload, 4),
                                i32_at(&payload, 8),
                                i32_at(&payload, 12),
                            )).ok();
                        }
                        7 => { op_tx.send(Op::PositionerReactive).ok(); }
                        _ => {}
                    }
                } else if xdg_surfaces.contains(&sender) {
                    match opcode {
                        0 => { op_tx.send(Op::DestroyXdgSurface(sender)).ok(); }
                        2 if payload.len() >= 12 => {
                            let popup = u32_at(&payload, 0);
                            let parent = u32_at(&payload, 4);
                            popup_parent_xdg.insert(popup, parent);
                            popup_own_xdg.insert(popup, sender);
                            op_tx.send(Op::GetPopup {
                                xdg_surface: sender,
                                popup,
                                parent,
                                positioner: u32_at(&payload, 8),
                            }).ok();
                        }
                        3 if payload.len() >= 16 => {
                            op_tx.send(Op::WindowGeometry {
                                xdg_surface: sender,
                                w: i32_at(&payload, 8),
                                h: i32_at(&payload, 12),
                            }).ok();
                        }
                        4 if payload.len() >= 4 => {
                            op_tx.send(Op::AckConfigure { xdg_surface: sender, serial: u32_at(&payload, 0) }).ok();
                        }
                        _ => {}
                    }
                } else if popup_parent_xdg.contains_key(&sender) {
                    match opcode {
                        0 => {
                            if grab_stack.contains(&sender) && grab_stack.last() != Some(&sender) {
                                viol_thread.lock().unwrap().push(format!(
                                    "not_the_topmost_popup on destroy({sender}), stack={grab_stack:?}"
                                ));
                            }
                            grab_stack.retain(|&p| p != sender);
                            op_tx.send(Op::DestroyPopup(sender)).ok();
                        }
                        1 if payload.len() >= 8 => {
                            let expected_parent = grab_stack.last().and_then(|top| popup_own_xdg.get(top).copied());
                            let actual_parent = popup_parent_xdg.get(&sender).copied();
                            if let Some(exp) = expected_parent
                                && actual_parent != Some(exp)
                            {
                                viol_thread.lock().unwrap().push(format!(
                                    "not_the_topmost_popup on grab({sender}): parent={actual_parent:?}, expected={exp}"
                                ));
                            }
                            grab_stack.push(sender);
                            op_tx.send(Op::Grab { popup: sender, serial: u32_at(&payload, 4) }).ok();
                        }
                        2 if payload.len() >= 8 => {
                            op_tx.send(Op::Reposition { popup: sender, token: u32_at(&payload, 4) }).ok();
                        }
                        _ => {}
                    }
                } else if surfaces.contains(&sender) {
                    match opcode {
                        0 => { op_tx.send(Op::DestroyWlSurface(sender)).ok(); }
                        6 => { op_tx.send(Op::SurfaceCommit(sender)).ok(); }
                        _ => {}
                    }
                }
            }
        });
        MockServer { op_rx, cmd_tx: Some(cmd_tx), violations, thread: Some(thread) }
    }

    fn display_handle(host: &Connection) -> RawDisplayHandle {
        RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).expect("wl_display ptr"),
        ))
    }

    fn collect_until(rx: &mpsc::Receiver<Op>, pred: impl Fn(&Op) -> bool) -> Vec<Op> {
        let mut seen = Vec::new();
        loop {
            let op = rx.recv_timeout(Duration::from_secs(2)).expect("expected wire op");
            let done = pred(&op);
            seen.push(op);
            if done {
                return seen;
            }
        }
    }

    #[test]
    #[allow(unsafe_code)]
    fn non_wayland_and_missing_protocol_and_off_ui_thread_rejected() -> std::io::Result<()> {
        shutdown();
        let placement = PopupPlacement::at_point(0.0, 0.0, (80.0, 40.0));
        let key = WirePopupKey { host_id: 1, popup_id: PopupId::from_raw(1) };

        // SAFETY: AppKit display handle is rejected before dereferencing any pointer.
        let non_wl = unsafe {
            open_raw(
                RawDisplayHandle::AppKit(AppKitDisplayHandle::new()),
                RawOpenParams {
                    key,
                    parent_xdg_surface: None,
                    parent_geometry: None,
                    parent_popup: None,
                    placement: &placement,
                    scale_factor: 1.0,
                    grab: None,
                    passive: false,
                    shadow_insets: 0.0,
                },
            )
        };
        assert_eq!(non_wl, Err(PopupFallbackReason::UnsupportedBackend));

        let (client, server) = UnixStream::pair()?;
        let mock = spawn_server(server, None);
        let host = HostGuard::bare(client);
        let ptr = host.display_ptr();
        register_display_thread(ptr);

        // Off-UI-thread call fails with OffUiThread BEFORE wrapping the foreign wl_display!
        let off_thread_res = std::thread::spawn(move || {
            let raw = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
                NonNull::new(ptr as *mut std::ffi::c_void).expect("non-null"),
            ));
            // SAFETY: rejected by `verify_display_thread` prior to touching `wl_display`.
            unsafe {
                open_raw(
                    raw,
                    RawOpenParams {
                        key,
                        parent_xdg_surface: None,
                        parent_geometry: None,
                        parent_popup: None,
                        placement: &placement,
                        scale_factor: 1.0,
                        grab: None,
                        passive: false,
                        shadow_insets: 0.0,
                    },
                )
            }
        })
        .join()
        .expect("join");
        assert_eq!(off_thread_res, Err(PopupFallbackReason::OffUiThread));

        // SAFETY: `host` is live on this owning thread and `shutdown()` runs before `drop(host)`.
        let missing = unsafe {
            open_raw(
                host.display_handle(),
                RawOpenParams {
                    key,
                    parent_xdg_surface: None,
                    parent_geometry: None,
                    parent_popup: None,
                    placement: &placement,
                    scale_factor: 1.0,
                    grab: None,
                    passive: false,
                    shadow_insets: 0.0,
                },
            )
        };
        assert_eq!(missing, Err(PopupFallbackReason::MissingCompositorProtocol));

        shutdown();
        drop(host);
        mock.finish();
        Ok(())
    }

    #[test]
    #[allow(unsafe_code)]
    fn wire_seat_before_grab_csd_wake_topmost_stack_and_mailbox_priority() -> std::io::Result<()> {
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let mock = spawn_server(server, Some(5));
        let (host, parent_xdg_ptr, parent_xdg_id) = HostGuard::with_parent(client, 5);
        let ptr = host.display_ptr();
        register_display_thread(ptr);

        let wakes = Rc::new(Cell::new(0u32));
        let wakes_cb = Rc::clone(&wakes);
        let waker: Rc<dyn Fn()> = Rc::new(move || wakes_cb.set(wakes_cb.get() + 1));
        set_host_waker(ptr, 10, Some(waker));

        let root_key = WirePopupKey { host_id: 10, popup_id: PopupId::from_raw(1) };
        let csd = ParentGeometry::from_raw(0, -35, 600, 435);
        let placement = PopupPlacement::below(
            PopupAnchorRect::new(20.0, 30.0, 100.0, 24.0),
            (180.0, 120.0),
            4.0,
        )
        .reactive(true);

        // SAFETY: `host` and `parent_xdg` are live on this owning thread; `shutdown()` runs before drop.
        let opened = unsafe {
            open_raw(
                host.display_handle(),
                RawOpenParams {
                    key: root_key,
                    parent_xdg_surface: Some(parent_xdg_ptr),
                    parent_geometry: Some(csd),
                    parent_popup: None,
                    placement: &placement,
                    scale_factor: 2.0,
                    grab: Some(WireGrabRequest { seat: 3, serial: 555, required: true }),
                    passive: false,
                    shadow_insets: 0.0,
                },
            )
        }
        .expect("open root xdg_popup");
        assert!(opened.grab_attached && opened.protocol_version == 5);

        let ops = collect_until(&mock.op_rx, |op| matches!(op, Op::SurfaceCommit(_)));
        let (root_xdg_id, root_popup_id, pos_id) = ops
            .iter()
            .find_map(|op| match *op {
                Op::GetPopup { xdg_surface, popup, parent, positioner } if parent == parent_xdg_id => {
                    Some((xdg_surface, popup, positioner))
                }
                _ => None,
            })
            .expect("get_popup");
        let ptr_idx = ops.iter().position(|op| *op == Op::GetPointer).expect("get_pointer");
        let kb_idx = ops.iter().position(|op| *op == Op::GetKeyboard).expect("get_keyboard");
        let get_popup_idx = ops.iter().position(|op| matches!(op, Op::GetPopup { .. })).expect("get_popup idx");
        let grab_idx = ops.iter().position(|op| *op == Op::Grab { popup: root_popup_id, serial: 555 }).expect("grab");
        let commit_idx = ops.iter().position(|op| matches!(op, Op::SurfaceCommit(_))).expect("commit");
        assert!(ptr_idx < get_popup_idx && kb_idx < get_popup_idx, "seat input must bind before get_popup/grab");
        assert!(grab_idx < commit_idx, "grab must precede commit");
        // CSD origin (0, -35): anchor_y = (30 - 4) - (-35) = 61, height = 24 + 8 = 32.
        assert!(ops.contains(&Op::PositionerAnchorRect(20, 61, 100, 32)));
        assert!(ops.contains(&Op::PositionerSize(180, 120)));
        assert!(ops.contains(&Op::PositionerReactive));
        assert!(ops.contains(&Op::PositionerDestroy(pos_id)));

        // Unconfigured root popup rejects nested child with ParentPopupNotMapped.
        let child_key = WirePopupKey { host_id: 10, popup_id: PopupId::from_raw(2) };
        // SAFETY: `host` is live on this owning thread.
        let early_child = unsafe {
            open_raw(
                host.display_handle(),
                RawOpenParams {
                    key: child_key,
                    parent_xdg_surface: None,
                    parent_geometry: None,
                    parent_popup: Some(root_key.popup_id),
                    placement: &placement,
                    scale_factor: 2.0,
                    grab: None,
                    passive: false,
                    shadow_insets: 0.0,
                },
            )
        };
        assert_eq!(early_child, Err(PopupFallbackReason::ParentPopupNotMapped));

        // Second host trying to open a grabbing root on the same wl_display hits GrabNotTopmost.
        let other_host_key = WirePopupKey { host_id: 99, popup_id: PopupId::from_raw(1) };
        // SAFETY: `host` and `parent_xdg` are live on this owning thread.
        let conflict = unsafe {
            open_raw(
                host.display_handle(),
                RawOpenParams {
                    key: other_host_key,
                    parent_xdg_surface: Some(parent_xdg_ptr),
                    parent_geometry: Some(csd),
                    parent_popup: None,
                    placement: &placement,
                    scale_factor: 2.0,
                    grab: Some(WireGrabRequest { seat: 3, serial: 556, required: true }),
                    passive: false,
                    shadow_insets: 0.0,
                },
            )
        };
        assert_eq!(conflict, Err(PopupFallbackReason::GrabNotTopmost));

        // Ping -> pong + configure -> wake callback fires & translates CSD origin back (-35).
        mock.send(ServerCmd::Ping(909));
        mock.send(ServerCmd::ConfigurePopup {
            popup: root_popup_id,
            xdg_surface: root_xdg_id,
            x: 20,
            y: 93, // 93 + (-35) = 58 content-local (= 30 + 24 + 4)
            w: 180,
            h: 120,
            serial: 77,
        });
        for _ in 0..5 {
            host_read_once(&host.conn);
            drain_pending_and_wake(ptr);
            if wakes.get() > 0 {
                break;
            }
        }
        assert!(wakes.get() >= 1, "host waker must fire when wire events enqueue");
        let received = drain_events(ptr, 10);
        assert!(received.contains(&WirePopupEvent::Configured {
            id: root_key.popup_id,
            serial: 77,
            x: 20,
            y: 58,
            width: 180,
            height: 120,
        }));
        assert!(drain_events(ptr, 99).is_empty());
        let _ = collect_until(&mock.op_rx, |op| *op == Op::Pong(909));

        ack_configure(ptr, root_key, 77, 180.0, 120.0);
        let ack_ops = collect_until(&mock.op_rx, |op| matches!(op, Op::WindowGeometry { .. }));
        assert!(ack_ops.contains(&Op::AckConfigure { xdg_surface: root_xdg_id, serial: 77 }));

        // Reposition v5.
        reposition(ptr, root_key, &placement, 2.0, 123, Some(csd)).expect("reposition");
        let _ = collect_until(&mock.op_rx, |op| *op == Op::Reposition { popup: root_popup_id, token: 123 });
        mock.send(ServerCmd::Repositioned { popup: root_popup_id, token: 123 });
        let mut repo_ev = Vec::new();
        for _ in 0..5 {
            host_read_once(&host.conn);
            repo_ev.extend(drain_events(ptr, 10));
            if repo_ev.contains(&WirePopupEvent::Repositioned { id: root_key.popup_id, token: 123 }) {
                break;
            }
        }
        assert!(repo_ev.contains(&WirePopupEvent::Repositioned { id: root_key.popup_id, token: 123 }));

        // Open grabbing nested child now that root is configured; test direct root destroy unwinds
        // grab_stack topmost-first (child before root, zero protocol violations!).
        // SAFETY: `host` is live on this owning thread.
        let child = unsafe {
            open_raw(
                host.display_handle(),
                RawOpenParams {
                    key: child_key,
                    parent_xdg_surface: None,
                    parent_geometry: None,
                    parent_popup: Some(root_key.popup_id),
                    placement: &placement,
                    scale_factor: 2.0,
                    grab: Some(WireGrabRequest { seat: 3, serial: 557, required: true }),
                    passive: false,
                    shadow_insets: 0.0,
                },
            )
        }
        .expect("open nested grabbed child");
        assert!(child.grab_attached);
        let child_ops = collect_until(&mock.op_rx, |op| matches!(op, Op::SurfaceCommit(_)));
        let child_popup_id = child_ops
            .iter()
            .find_map(|op| match *op {
                Op::GetPopup { popup, parent, .. } if parent == root_xdg_id => Some(popup),
                _ => None,
            })
            .expect("nested popup");
        let child_surf_id = child_ops
            .iter()
            .find_map(|op| match *op {
                Op::SurfaceCommit(s) => Some(s),
                _ => None,
            })
            .expect("child surface");

        // Mailbox priority: accumulate > MAX_PENDING_EVENTS_PER_HOST before draining host 10,
        // fenced by Ping(777) -> Pong(777) so all events land in the same bounded VecDeque.
        mock.send(ServerCmd::PopupDone { popup: child_popup_id });
        for _ in 0..(MAX_PENDING_EVENTS_PER_HOST + 20) {
            mock.send(ServerCmd::PreferredScale { surface: child_surf_id, factor: 2 });
        }
        mock.send(ServerCmd::Ping(777));
        for _ in 0..16 {
            host_read_once(&host.conn);
            drain_pending_and_wake(ptr);
            if mock.op_rx.try_iter().any(|op| op == Op::Pong(777)) {
                break;
            }
        }
        let drained = drain_events(ptr, 10);
        assert_eq!(drained.len(), MAX_PENDING_EVENTS_PER_HOST);
        assert!(drained.contains(&WirePopupEvent::PopupDone { id: child_key.popup_id }));

        // Destroying root while grabbed child is above it unwinds grab_stack topmost-first and
        // preserves strict xdg_popup -> xdg_surface -> wl_surface order per popup.
        destroy_popup(ptr, root_key);
        let teardown = collect_until(&mock.op_rx, |op| matches!(op, Op::DestroyWlSurface(s) if *s != child_surf_id));
        let c_p = teardown.iter().position(|op| *op == Op::DestroyPopup(child_popup_id)).expect("child popup");
        let c_x = teardown.iter().position(|op| matches!(op, Op::DestroyXdgSurface(x) if *x != root_xdg_id)).expect("child xdg");
        let c_w = teardown.iter().position(|op| *op == Op::DestroyWlSurface(child_surf_id)).expect("child wl");
        let r_p = teardown.iter().position(|op| *op == Op::DestroyPopup(root_popup_id)).expect("root popup");
        let r_x = teardown.iter().position(|op| *op == Op::DestroyXdgSurface(root_xdg_id)).expect("root xdg");
        assert!(c_p < c_x && c_x < c_w && c_w < r_p && r_p < r_x);

        shutdown();
        let _ = collect_until(&mock.op_rx, |op| matches!(op, Op::DestroyWmBase(_)));
        assert!(mock.violations.lock().unwrap().is_empty(), "protocol violations: {:?}", *mock.violations.lock().unwrap());

        drop(host);
        mock.finish();
        Ok(())
    }

    #[test]
    #[allow(unsafe_code)]
    fn xdg_shell_v2_reports_reposition_unsupported() -> std::io::Result<()> {
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let mock = spawn_server(server, Some(2));
        let (host, parent_ptr, _) = HostGuard::with_parent(client, 2);

        let key = WirePopupKey { host_id: 20, popup_id: PopupId::from_raw(1) };
        let placement = PopupPlacement::at_point(10.0, 10.0, (120.0, 60.0)).reactive(true);
        // SAFETY: `host` and `parent_xdg` are live on this thread; `shutdown()` runs before drop.
        let opened = unsafe {
            open_raw(
                host.display_handle(),
                RawOpenParams {
                    key,
                    parent_xdg_surface: Some(parent_ptr),
                    parent_geometry: None,
                    parent_popup: None,
                    placement: &placement,
                    scale_factor: 1.0,
                    grab: None,
                    passive: false,
                    shadow_insets: 0.0,
                },
            )
        }
        .expect("open v2");
        let ops = collect_until(&mock.op_rx, |op| matches!(op, Op::SurfaceCommit(_)));
        assert!(!ops.contains(&Op::PositionerReactive));
        assert_eq!(reposition(opened.display_ptr, key, &placement, 1.0, 1, None), Err(PopupFallbackReason::RepositionUnsupported));

        shutdown();
        assert!(mock.violations.lock().unwrap().is_empty());
        drop(host);
        mock.finish();
        Ok(())
    }
}
use super::positioner::{XdgPositionerParams, buffer_scale_for_factor};
use crate::popup::{
    PopupAnchorEdge, PopupAnchorRect, PopupConstraintAdjustment, PopupGravity, PopupPlacement,
};

#[test]
fn positioner_translates_gap_and_v3_fields() {
    let placement = PopupPlacement::below(
        PopupAnchorRect::new(50.0, 40.0, 100.0, 28.0),
        (220.4, 150.6),
        6.0,
    )
    .offset(2.0, -1.0)
    .reactive(true)
    .parent_size(800.0, 600.0)
    .parent_configure_serial(42);

    let v5 = XdgPositionerParams::from_placement(&placement, 1.5, 5).expect("valid v5");
    assert_eq!(v5.width, 220);
    assert_eq!(v5.height, 151);
    assert_eq!(v5.anchor_x, 50);
    assert_eq!(v5.anchor_y, 34);
    assert_eq!(v5.anchor_width, 100);
    assert_eq!(v5.anchor_height, 40);
    assert_eq!(v5.anchor, PopupAnchorEdge::BottomLeft);
    assert_eq!(v5.gravity, PopupGravity::BottomRight);
    assert_eq!(v5.constraints, PopupConstraintAdjustment::DEFAULT);
    assert_eq!(v5.offset_x, 2);
    assert_eq!(v5.offset_y, -1);
    assert!(v5.reactive);
    assert_eq!(v5.parent_size, Some((800, 600)));
    assert_eq!(v5.parent_configure_serial, Some(42));
    assert_eq!(v5.buffer_scale, 2);
}

#[test]
fn positioner_clamps_anchor_to_parent_geometry_and_spills_offset() {
    // Anchor touches bottom edge of parent (y=170, h=30 inside parent height=200) with 8pt gap.
    let placement = PopupPlacement::below(
        PopupAnchorRect::new(10.0, 170.0, 80.0, 30.0),
        (120.0, 90.0),
        8.0,
    )
    .parent_size(300.0, 200.0);

    let params = XdgPositionerParams::from_placement(&placement, 2.0, 5).expect("clamped");
    assert!(params.anchor_y >= 0);
    assert!(params.anchor_y + params.anchor_height <= 200);
    // Clipped 8pt bottom gap spills into offset_y so visual gap stays intact.
    assert_eq!(params.offset_y, 8);
    assert_eq!(params.buffer_scale, 2);
}

#[test]
fn positioner_v1_v2_enforces_nonzero_anchor_and_omits_v3_fields() {
    let point = PopupPlacement::at_point(12.0, 24.0, (140.0, 80.0))
        .reactive(true)
        .parent_size(400.0, 300.0)
        .parent_configure_serial(9);

    let v2 = XdgPositionerParams::from_placement(&point, 1.0, 2).expect("valid v2");
    assert_eq!(v2.anchor_width, 1);
    assert_eq!(v2.anchor_height, 1);
    assert!(!v2.reactive);
    assert_eq!(v2.parent_size, None);
    assert_eq!(v2.parent_configure_serial, None);

    let v3 = XdgPositionerParams::from_placement(&point, 1.0, 3).expect("valid v3");
    assert_eq!(v3.anchor_width, 0);
    assert_eq!(v3.anchor_height, 0);
    assert!(v3.reactive);
    assert_eq!(v3.parent_size, Some((400, 300)));
    assert_eq!(v3.parent_configure_serial, Some(9));
}

#[test]
fn positioner_rejects_invalid_and_sanitizes_buffer_scale() {
    let bad = PopupPlacement::new(PopupAnchorRect::new(0.0, 0.0, 10.0, 10.0), (0.0, 40.0));
    assert_eq!(XdgPositionerParams::from_placement(&bad, 1.0, 5), None);
    assert_eq!(buffer_scale_for_factor(1.0), 1);
    assert_eq!(buffer_scale_for_factor(1.25), 2);
    assert_eq!(buffer_scale_for_factor(1.5), 2);
    assert_eq!(buffer_scale_for_factor(2.0), 2);
    assert_eq!(buffer_scale_for_factor(2.5), 3);
    assert_eq!(buffer_scale_for_factor(0.0), 1);
    assert_eq!(buffer_scale_for_factor(f32::NAN), 1);
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wire_tests {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use std::sync::mpsc;
    use std::time::Duration;

    use raw_window_handle::{AppKitDisplayHandle, RawDisplayHandle, WaylandDisplayHandle};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_compositor::WlCompositor;
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
    use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
    use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

    use super::super::wire::{
        WireGrabRequest, WirePopupEvent, WirePopupKey, ack_configure, destroy_popup, drain_events,
        open_raw, reposition, shutdown, with_raw_surface,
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
        Pong(u32),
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
    }

    fn spawn_server(
        mut server: UnixStream,
        wm_base_version: Option<u32>,
    ) -> (mpsc::Receiver<Op>, mpsc::Sender<ServerCmd>, std::thread::JoinHandle<()>) {
        let (op_tx, op_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::channel::<ServerCmd>();
        server.set_read_timeout(Some(Duration::from_millis(20))).ok();
        let thread = std::thread::spawn(move || {
            let mut registries = Vec::<u32>::new();
            let mut compositors = Vec::<u32>::new();
            let mut wm_bases = Vec::<u32>::new();
            let mut surfaces = Vec::<u32>::new();
            let mut positioners = Vec::<u32>::new();
            let mut xdg_surfaces = Vec::<u32>::new();
            let mut popups = Vec::<u32>::new();
            let mut header = [0u8; 8];

            loop {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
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
                    }
                }
                match server.read_exact(&mut header) {
                    Ok(()) => {}
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                        continue;
                    }
                    Err(_) => break,
                }
                let sender = u32_at(&header, 0);
                let word1 = u32_at(&header, 4);
                let (size, opcode) = ((word1 >> 16) as usize, (word1 & 0xffff) as u16);
                if size < 8 {
                    break;
                }
                let mut payload = vec![0u8; size - 8];
                if server.read_exact(&mut payload).is_err() {
                    break;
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
                                let mut p = Vec::new();
                                push_u32(&mut p, 3); // pointer | keyboard
                                send_msg(&mut server, bound, 0, &p).ok();
                            }
                            _ => {}
                        }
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
                        7 => { op_tx.send(Op::PositionerReactive).ok(); }
                        _ => {}
                    }
                } else if xdg_surfaces.contains(&sender) {
                    match opcode {
                        0 => { op_tx.send(Op::DestroyXdgSurface(sender)).ok(); }
                        2 if payload.len() >= 12 => {
                            let popup = u32_at(&payload, 0);
                            popups.push(popup);
                            op_tx.send(Op::GetPopup {
                                xdg_surface: sender,
                                popup,
                                parent: u32_at(&payload, 4),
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
                            op_tx.send(Op::AckConfigure {
                                xdg_surface: sender,
                                serial: u32_at(&payload, 0),
                            }).ok();
                        }
                        _ => {}
                    }
                } else if popups.contains(&sender) {
                    match opcode {
                        0 => { op_tx.send(Op::DestroyPopup(sender)).ok(); }
                        1 if payload.len() >= 8 => {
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
        (op_rx, cmd_tx, thread)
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
    fn non_wayland_display_returns_unsupported_backend() {
        let key = WirePopupKey { host_id: 1, popup_id: PopupId::from_raw(1) };
        let non_wl = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
        let res = open_raw(
            key,
            non_wl,
            None,
            None,
            &PopupPlacement::at_point(0.0, 0.0, (80.0, 40.0)),
            1.0,
            None,
        );
        assert_eq!(res, Err(PopupFallbackReason::UnsupportedBackend));
    }

    #[test]
    fn missing_xdg_wm_base_returns_missing_protocol() -> std::io::Result<()> {
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let (_rx, _tx, thread) = spawn_server(server, None);
        let host = Connection::from_socket(client).expect("socket");
        let key = WirePopupKey { host_id: 1, popup_id: PopupId::from_raw(1) };
        let res = open_raw(
            key,
            display_handle(&host),
            None,
            None,
            &PopupPlacement::at_point(0.0, 0.0, (80.0, 40.0)),
            1.0,
            None,
        );
        assert_eq!(res, Err(PopupFallbackReason::MissingCompositorProtocol));
        shutdown();
        drop(host);
        thread.join().ok();
        Ok(())
    }

    #[test]
    fn xdg_popup_grab_configure_reposition_nested_ping_and_destroy_order() -> std::io::Result<()> {
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let (op_rx, cmd_tx, thread) = spawn_server(server, Some(5));

        let host = Connection::from_socket(client).expect("socket");
        let (globals, host_queue) = registry_queue_init::<HostState>(&host).expect("globals");
        let qh = host_queue.handle();
        let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).expect("compositor");
        let wm_base = globals.bind::<XdgWmBase, _, _>(&qh, 1..=5, ()).expect("wm_base");
        let parent_wl = compositor.create_surface(&qh, ());
        let parent_xdg = wm_base.get_xdg_surface(&parent_wl, &qh, ());
        let parent_xdg_ptr = NonNull::new(parent_xdg.id().as_ptr().cast()).expect("parent xdg ptr");
        let parent_xdg_id = parent_xdg.id().protocol_id();
        host.flush().ok();

        let root_key = WirePopupKey { host_id: 10, popup_id: PopupId::from_raw(1) };
        let placement = PopupPlacement::below(
            PopupAnchorRect::new(20.0, 30.0, 100.0, 24.0),
            (180.0, 120.0),
            4.0,
        )
        .reactive(true);
        let opened = open_raw(
            root_key,
            display_handle(&host),
            Some(parent_xdg_ptr),
            None,
            &placement,
            2.0,
            Some(WireGrabRequest { seat: 3, serial: 555, required: true }),
        )
        .expect("open root xdg_popup");
        assert!(opened.grab_attached);
        assert_eq!(opened.protocol_version, 5);
        assert!(with_raw_surface(opened.display_ptr, root_key, |_| true).unwrap_or(false));

        let ops = collect_until(&op_rx, |op| matches!(op, Op::SurfaceCommit(_)));
        let (root_xdg_id, root_popup_id, pos_id) = ops
            .iter()
            .find_map(|op| match *op {
                Op::GetPopup { xdg_surface, popup, parent, positioner } if parent == parent_xdg_id => {
                    Some((xdg_surface, popup, positioner))
                }
                _ => None,
            })
            .expect("get_popup targeting parent xdg_surface");
        let grab_idx = ops.iter().position(|op| *op == Op::Grab { popup: root_popup_id, serial: 555 }).expect("grab");
        let commit_idx = ops.iter().position(|op| matches!(op, Op::SurfaceCommit(_))).expect("commit");
        assert!(grab_idx < commit_idx, "xdg_popup.grab must precede initial wl_surface.commit");
        assert!(ops.contains(&Op::PositionerSize(180, 120)));
        assert!(ops.contains(&Op::PositionerReactive));
        assert!(ops.contains(&Op::PositionerDestroy(pos_id)));

        // Ping -> pong + configure -> ack_configure + set_window_geometry.
        cmd_tx.send(ServerCmd::Ping(909)).ok();
        cmd_tx.send(ServerCmd::ConfigurePopup {
            popup: root_popup_id,
            xdg_surface: root_xdg_id,
            x: 20,
            y: 58,
            w: 180,
            h: 120,
            serial: 77,
        }).ok();
        let mut received = Vec::new();
        for _ in 0..5 {
            host_read_once(&host);
            received.extend(drain_events(opened.display_ptr, 10));
            if received.iter().any(|e| matches!(e, WirePopupEvent::Configured { serial: 77, .. })) {
                break;
            }
        }
        assert!(received.contains(&WirePopupEvent::Configured {
            id: root_key.popup_id,
            serial: 77,
            x: 20,
            y: 58,
            width: 180,
            height: 120,
        }));
        // Unrelated host_id never receives host 10's events.
        assert!(drain_events(opened.display_ptr, 99).is_empty());
        let pong_ops = collect_until(&op_rx, |op| *op == Op::Pong(909));
        assert!(pong_ops.contains(&Op::Pong(909)));

        ack_configure(opened.display_ptr, root_key, 77, 180.0, 120.0);
        let ack_ops = collect_until(&op_rx, |op| matches!(op, Op::WindowGeometry { .. }));
        assert!(ack_ops.contains(&Op::AckConfigure { xdg_surface: root_xdg_id, serial: 77 }));
        assert!(ack_ops.contains(&Op::WindowGeometry { xdg_surface: root_xdg_id, w: 180, h: 120 }));

        // Reposition v5.
        reposition(opened.display_ptr, root_key, &placement, 2.0, 123).expect("reposition");
        let _ = collect_until(&op_rx, |op| *op == Op::Reposition { popup: root_popup_id, token: 123 });
        cmd_tx.send(ServerCmd::Repositioned { popup: root_popup_id, token: 123 }).ok();
        let mut repo_events = Vec::new();
        for _ in 0..5 {
            host_read_once(&host);
            repo_events.extend(drain_events(opened.display_ptr, 10));
            if repo_events.contains(&WirePopupEvent::Repositioned { id: root_key.popup_id, token: 123 }) {
                break;
            }
        }
        assert!(repo_events.contains(&WirePopupEvent::Repositioned { id: root_key.popup_id, token: 123 }));

        // Nested child popup parents directly to root popup's xdg_surface.
        let child_key = WirePopupKey { host_id: 10, popup_id: PopupId::from_raw(2) };
        let child = open_raw(
            child_key,
            display_handle(&host),
            None,
            Some(root_key.popup_id),
            &placement,
            2.0,
            None,
        )
        .expect("open nested child");
        let child_ops = collect_until(&op_rx, |op| matches!(op, Op::SurfaceCommit(_)));
        let child_popup_id = child_ops
            .iter()
            .find_map(|op| match *op {
                Op::GetPopup { popup, parent, .. } if parent == root_xdg_id => Some(popup),
                _ => None,
            })
            .expect("nested popup parented to root popup xdg_surface");

        // PopupDone event delivery.
        cmd_tx.send(ServerCmd::PopupDone { popup: child_popup_id }).ok();
        let mut done_events = Vec::new();
        for _ in 0..5 {
            host_read_once(&host);
            done_events.extend(drain_events(child.display_ptr, 10));
            if done_events.contains(&WirePopupEvent::PopupDone { id: child_key.popup_id }) {
                break;
            }
        }
        assert!(done_events.contains(&WirePopupEvent::PopupDone { id: child_key.popup_id }));

        // Destroy child explicitly, verifying strict xdg_popup -> xdg_surface -> wl_surface order.
        destroy_popup(child.display_ptr, child_key);
        let teardown = collect_until(&op_rx, |op| matches!(op, Op::DestroyWlSurface(_)));
        let p_i = teardown.iter().position(|op| *op == Op::DestroyPopup(child_popup_id)).expect("destroy popup");
        let x_i = teardown.iter().position(|op| matches!(op, Op::DestroyXdgSurface(_))).expect("destroy xdg_surface");
        let w_i = teardown.iter().position(|op| matches!(op, Op::DestroyWlSurface(_))).expect("destroy wl_surface");
        assert!(p_i < x_i && x_i < w_i);

        // Shutdown destroys remaining root popup strictly before xdg_wm_base.destroy().
        shutdown();
        let end_ops = collect_until(&op_rx, |op| matches!(op, Op::DestroyWmBase(_)));
        let root_d = end_ops.iter().position(|op| *op == Op::DestroyPopup(root_popup_id)).expect("root destroy");
        let wm_d = end_ops.iter().position(|op| matches!(op, Op::DestroyWmBase(_))).expect("wm_base destroy");
        assert!(root_d < wm_d);

        drop(host);
        thread.join().ok();
        Ok(())
    }

    #[test]
    fn xdg_shell_v2_reports_reposition_unsupported() -> std::io::Result<()> {
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let (op_rx, _cmd_tx, thread) = spawn_server(server, Some(2));
        let host = Connection::from_socket(client).expect("socket");
        let (globals, host_queue) = registry_queue_init::<HostState>(&host).expect("globals");
        let qh = host_queue.handle();
        let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).expect("compositor");
        let wm_base = globals.bind::<XdgWmBase, _, _>(&qh, 1..=2, ()).expect("wm_base");
        let parent_wl = compositor.create_surface(&qh, ());
        let parent_xdg = wm_base.get_xdg_surface(&parent_wl, &qh, ());
        let parent_ptr = NonNull::new(parent_xdg.id().as_ptr().cast()).expect("parent ptr");
        host.flush().ok();

        let key = WirePopupKey { host_id: 20, popup_id: PopupId::from_raw(1) };
        let placement = PopupPlacement::at_point(10.0, 10.0, (120.0, 60.0)).reactive(true);
        let opened = open_raw(key, display_handle(&host), Some(parent_ptr), None, &placement, 1.0, None)
            .expect("open v2");
        let ops = collect_until(&op_rx, |op| matches!(op, Op::SurfaceCommit(_)));
        assert!(!ops.contains(&Op::PositionerReactive));

        let err = reposition(opened.display_ptr, key, &placement, 1.0, 1);
        assert_eq!(err, Err(PopupFallbackReason::RepositionUnsupported));

        shutdown();
        drop(host);
        thread.join().ok();
        Ok(())
    }
}
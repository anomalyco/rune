use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::Duration;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

use crate::open_url::Link;
use crate::open_url::wayland::EXTERNAL_TOKEN_TIMEOUT;
use crate::platform::wayland::activation::InputContext;
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};

use super::Activator;

#[derive(Default)]
struct SurfaceSetup;

impl Dispatch<WlRegistry, GlobalListContents> for SurfaceSetup {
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

impl Dispatch<WlCompositor, ()> for SurfaceSetup {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: <WlCompositor as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for SurfaceSetup {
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

#[allow(dead_code)]
#[derive(Debug, PartialEq, Eq)]
enum TokenWireOp {
    SetSerial { token_id: u32, serial: u32 },
    SetAppId { token_id: u32 },
    SetSurface { token_id: u32 },
    Commit { token_id: u32 },
    Destroy { token_id: u32 },
}

fn link(url: &str) -> Link {
    Link { url: url.into(), same_tab: false, opened: None }
}

fn create_test_surface(conn: &Connection) -> (wayland_client::globals::GlobalList, wayland_client::EventQueue<SurfaceSetup>, WlCompositor, WlSurface) {
    let (globals, queue) = registry_queue_init::<SurfaceSetup>(conn).expect("surface registry");
    let compositor = globals.bind::<WlCompositor, _, _>(&queue.handle(), 1..=4, ()).expect("bind compositor");
    let surface = compositor.create_surface(&queue.handle(), ());
    queue.flush().ok();
    (globals, queue, compositor, surface)
}

#[test]
#[allow(unsafe_code)]
fn external_link_wire_sends_serial_surface_without_app_id_destroys_on_done_timeout_flush_and_seat_remove() -> std::io::Result<()> {
    let (client, mut server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (op_tx, op_rx) = mpsc::channel::<TokenWireOp>();
    let (reg_tx, reg_rx) = mpsc::channel::<u32>();

    let server_thread = std::thread::spawn(move || {
        let mut registries = Vec::<u32>::new();
        let mut activation_ids = Vec::<u32>::new();
        let mut token_ids = Vec::<u32>::new();
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let (size, opcode) = ((word1 >> 16) as usize, (word1 & 0xffff) as u16);
            if size < 8 { break; }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() { break; }

            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                let reg_id = u32_at(&payload, 0);
                registries.push(reg_id);
                reg_tx.send(reg_id).ok();
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 4u32),
                    (2, "wl_seat", 5),
                    (3, "xdg_activation_v1", 1),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                send_msg(&mut server, u32_at(&payload, 0), 0, &0u32.to_ne_bytes()).ok();
            } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if payload.len() >= off + 4 && name == 3 {
                    activation_ids.push(u32_at(&payload, off));
                }
            } else if activation_ids.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                token_ids.push(u32_at(&payload, 0));
            } else if token_ids.contains(&sender_id) {
                match opcode {
                    0 if payload.len() >= 4 => {
                        op_tx.send(TokenWireOp::SetSerial { token_id: sender_id, serial: u32_at(&payload, 0) }).ok();
                    }
                    1 => { op_tx.send(TokenWireOp::SetAppId { token_id: sender_id }).ok(); }
                    2 => { op_tx.send(TokenWireOp::SetSurface { token_id: sender_id }).ok(); }
                    3 => { op_tx.send(TokenWireOp::Commit { token_id: sender_id }).ok(); }
                    4 => { op_tx.send(TokenWireOp::Destroy { token_id: sender_id }).ok(); }
                    _ => {}
                }
            }
        }
    });

    let Ok(conn) = Connection::from_socket(client) else { return Ok(()); };
    let (globals, queue, compositor, surface) = create_test_surface(&conn);
    let _surface_reg = reg_rx.recv_timeout(Duration::from_secs(2)).expect("surface registry");
    // The activator on a backend of its own over the host's display, as `Activator::new` makes it
    // over winit's: the host's read (`host_read_once`) then leaves its events in its queue.
    // SAFETY: `conn` owns the `wl_display` and outlives `guest`.
    let guest = Connection::from_backend(unsafe { Backend::from_foreign_display(conn.backend().display_ptr()) });
    // SAFETY: the pointer is the live `wl_surface` proxy `create_test_surface` made, kept until the end.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.id().as_ptr()) }.expect("surface id");
    let guest_surface = WlSurface::from_id(&guest, id).expect("guest surface");
    let mut activator = Activator::from_connection(guest, guest_surface).expect("activator bound");
    let activator_reg = reg_rx.recv_timeout(Duration::from_secs(2)).expect("activator registry");
    let t0 = crate::time::now();

    // 1. Happy path: request with input serial -> set_serial + set_surface + commit (no set_app_id),
    //    compositor replies done -> delivers token and destroys the token proxy.
    let input = Some((InputContext { seat: 2, serial: 77, source_surface: None }, None));
    assert!(activator.request_external_link(link("https://example.com/1"), input.clone(), true, t0).is_empty());
    assert!(activator.needs_wake_on_read());
    assert_eq!(activator.deadline(), Some(t0 + EXTERNAL_TOKEN_TIMEOUT));

    let op1 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let op2 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let op3 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let tok1 = match op1 {
        TokenWireOp::SetSerial { token_id, serial } => {
            assert_eq!(serial, 77);
            token_id
        }
        other => panic!("expected SetSerial, got {other:?}"),
    };
    assert_eq!(op2, TokenWireOp::SetSurface { token_id: tok1 });
    assert_eq!(op3, TokenWireOp::Commit { token_id: tok1 });

    let mut done = Vec::new();
    push_str(&mut done, "live-kwin-token");
    send_msg(&mut server_tx, tok1, 0, &done)?;
    host_read_once(&conn);
    assert!(activator.has_pending_events());
    let launched = activator.poll_external_links(t0 + Duration::from_millis(5));
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].0.url, "https://example.com/1");
    assert_eq!(launched[0].1.as_deref(), Some("live-kwin-token"));
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        TokenWireOp::Destroy { token_id: tok1 },
        "token proxy must be destroyed after done"
    );
    assert!(!activator.needs_wake_on_read());

    // 2. Timeout fallback: compositor never answers -> timeout delivers link without token AND
    //    destroys the unanswered token proxy on the wire.
    assert!(activator.request_external_link(link("https://example.com/timeout"), input.clone(), true, t0).is_empty());
    let op1 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let _op2 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let _op3 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let tok2 = match op1 {
        TokenWireOp::SetSerial { token_id, .. } => token_id,
        other => panic!("expected SetSerial, got {other:?}"),
    };
    let timed_out = activator.poll_external_links(t0 + EXTERNAL_TOKEN_TIMEOUT);
    assert_eq!(timed_out.len(), 1);
    assert_eq!(timed_out[0].0.url, "https://example.com/timeout");
    assert_eq!(timed_out[0].1, None);
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        TokenWireOp::Destroy { token_id: tok2 },
        "unanswered token proxy must be destroyed on timeout"
    );

    // 3. Flush on terminal GPU loss / hide / close: destroys unanswered token proxy and delivers link.
    assert!(activator.request_external_link(link("https://example.com/flush"), input.clone(), true, t0).is_empty());
    let op1 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let _op2 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let _op3 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let tok3 = match op1 {
        TokenWireOp::SetSerial { token_id, .. } => token_id,
        other => panic!("expected SetSerial, got {other:?}"),
    };
    let flushed = activator.flush_external_links();
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].0.url, "https://example.com/flush");
    assert_eq!(flushed[0].1, None);
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        TokenWireOp::Destroy { token_id: tok3 },
        "unanswered token proxy must be destroyed on flush"
    );

    // 4. Seat removed via wl_registry.global_remove: requesting with that stale seat omits set_serial
    //    (sends only set_surface + commit) and Drop destroys the unanswered token proxy cleanly.
    send_msg(&mut server_tx, activator_reg, 1, &2u32.to_ne_bytes())?;
    host_read_once(&conn);
    assert!(activator.request_external_link(link("https://example.com/no-seat"), input.clone(), true, t0).is_empty());
    let first = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let tok4 = match first {
        TokenWireOp::SetSurface { token_id } => token_id,
        other => panic!("expected SetSurface without SetSerial after seat removal, got {other:?}"),
    };
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        TokenWireOp::Commit { token_id: tok4 }
    );
    drop(activator);
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        TokenWireOp::Destroy { token_id: tok4 },
        "unanswered token proxy must be destroyed on Activator drop"
    );

    // Everything holding the host's backend goes, so the socket closes and the server thread ends.
    drop((surface, compositor, queue, globals));
    drop(conn);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

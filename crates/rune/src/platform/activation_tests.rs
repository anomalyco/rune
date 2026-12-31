use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::Duration;

use rune_wayland::globals::{GlobalListContents, registry_queue_init};
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_wayland::protocol::wl_surface::{self, WlSurface};
use rune_wayland::backend::{Backend, ObjectId};
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};

use crate::open_url::Link;
use crate::open_url::wayland::EXTERNAL_TOKEN_TIMEOUT;
use crate::platform::wayland::activation::InputContext;
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};

use super::{Activator, ActivatorSlot, ExternalLaunch};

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
        _: <WlCompositor as rune_wayland::Proxy>::Event,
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

fn link(url: &str) -> ExternalLaunch {
    ExternalLaunch::Link(Link {
        url: url.into(),
        same_tab: false,
        in_app: false,
        redact_logs: false,
        opened: None,
    })
}

fn expect_link_url(launch: &ExternalLaunch) -> &str {
    match launch {
        ExternalLaunch::Link(link) => &link.url,
        #[cfg(feature = "desktop-shell")]
        ExternalLaunch::Path(req) => panic!("expected ExternalLaunch::Link, got Path({req:?})"),
    }
}

fn create_test_surface(conn: &Connection) -> (rune_wayland::globals::GlobalList, rune_wayland::EventQueue<SurfaceSetup>, WlCompositor, WlSurface) {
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
    assert_eq!(expect_link_url(&launched[0].0), "https://example.com/1");
    assert_eq!(launched[0].1.as_deref(), Some("live-kwin-token"));
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        TokenWireOp::Destroy { token_id: tok1 },
        "token proxy must be destroyed after done"
    );
    assert!(!activator.needs_wake_on_read());

    // 1b. Path reveal shares the same token queue: sends set_serial + set_surface + commit
    //     (no set_app_id), delivers the token on done, and destroys the token proxy.
    #[cfg(feature = "desktop-shell")]
    {
        use rune_el::open_path::{PathAction, PathRequest};
        let req = PathRequest { path: "/tmp/notes.txt".into(), action: PathAction::Reveal };
        assert!(activator.request_external_link(ExternalLaunch::Path(req.clone()), input.clone(), true, t0).is_empty());
        let op1 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let op2 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let op3 = op_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let tok_path = match op1 {
            TokenWireOp::SetSerial { token_id, serial } => {
                assert_eq!(serial, 77);
                token_id
            }
            other => panic!("expected SetSerial for reveal_path, got {other:?}"),
        };
        assert_eq!(op2, TokenWireOp::SetSurface { token_id: tok_path });
        assert_eq!(op3, TokenWireOp::Commit { token_id: tok_path });
        let mut done = Vec::new();
        push_str(&mut done, "reveal-kwin-token");
        send_msg(&mut server_tx, tok_path, 0, &done)?;
        host_read_once(&conn);
        let launched = activator.poll_external_links(t0 + Duration::from_millis(5));
        assert_eq!(launched.len(), 1);
        match &launched[0].0 {
            ExternalLaunch::Path(got) => assert_eq!(got, &req),
            ExternalLaunch::Link(l) => panic!("expected Path, got Link({})", l.url),
        }
        assert_eq!(launched[0].1.as_deref(), Some("reveal-kwin-token"));
        assert_eq!(
            op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            TokenWireOp::Destroy { token_id: tok_path },
        );
        assert!(!activator.needs_wake_on_read());
    }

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
    assert_eq!(expect_link_url(&timed_out[0].0), "https://example.com/timeout");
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
    assert_eq!(expect_link_url(&flushed[0].0), "https://example.com/flush");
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

#[allow(dead_code)]
#[derive(Debug, PartialEq, Eq)]
enum FlashWireOp {
    SetSerial { token_id: u32 },
    SetAppId { token_id: u32 },
    SetSurface { token_id: u32 },
    Commit { token_id: u32 },
    Destroy { token_id: u32 },
    Activate { token: String },
    DisplaySync { callback_id: u32 },
}

fn read_wl_string(payload: &[u8]) -> String {
    if payload.len() < 4 {
        return String::new();
    }
    let len = u32_at(payload, 0) as usize;
    if len == 0 || payload.len() < 4 + len {
        return String::new();
    }
    let bytes = &payload[4..4 + len - 1];
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
#[allow(unsafe_code)]
fn flash_wire_completes_after_activate_and_sync_handles_empty_token_timeout_latch_and_cancel() -> std::io::Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (client, mut server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (op_tx, op_rx) = mpsc::channel::<FlashWireOp>();
    let hold_sync = Arc::new(AtomicBool::new(false));
    let hold_sync_srv = Arc::clone(&hold_sync);

    let server_thread = std::thread::spawn(move || {
        let mut registries = Vec::<u32>::new();
        let mut activation_ids = Vec::<u32>::new();
        let mut token_ids = Vec::<u32>::new();
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let (size, opcode) = ((word1 >> 16) as usize, (word1 & 0xffff) as u16);
            if size < 8 {
                break;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                break;
            }

            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                let reg_id = u32_at(&payload, 0);
                registries.push(reg_id);
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 4u32),
                    (3, "xdg_activation_v1", 1),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                if hold_sync_srv.load(Ordering::Acquire) {
                    op_tx.send(FlashWireOp::DisplaySync { callback_id: cb_id }).ok();
                } else {
                    send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
                }
            } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if payload.len() >= off + 4 && name == 3 {
                    activation_ids.push(u32_at(&payload, off));
                }
            } else if activation_ids.contains(&sender_id) {
                match opcode {
                    1 if payload.len() >= 4 => token_ids.push(u32_at(&payload, 0)),
                    2 => {
                        op_tx.send(FlashWireOp::Activate { token: read_wl_string(&payload) }).ok();
                    }
                    _ => {}
                }
            } else if token_ids.contains(&sender_id) {
                match opcode {
                    0 => { op_tx.send(FlashWireOp::SetSerial { token_id: sender_id }).ok(); }
                    1 => { op_tx.send(FlashWireOp::SetAppId { token_id: sender_id }).ok(); }
                    2 => { op_tx.send(FlashWireOp::SetSurface { token_id: sender_id }).ok(); }
                    3 => { op_tx.send(FlashWireOp::Commit { token_id: sender_id }).ok(); }
                    4 => { op_tx.send(FlashWireOp::Destroy { token_id: sender_id }).ok(); }
                    _ => {}
                }
            }
        }
    });

    let Ok(conn) = Connection::from_socket(client) else { return Ok(()); };
    let (globals, queue, compositor, surface) = create_test_surface(&conn);
    // SAFETY: `conn` owns the `wl_display` and outlives `guest`.
    let guest = Connection::from_backend(unsafe { Backend::from_foreign_display(conn.backend().display_ptr()) });
    // SAFETY: `surface` stays alive until after `activator` is dropped.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.id().as_ptr()) }.expect("surface id");
    let guest_surface = WlSurface::from_id(&guest, id).expect("guest surface");
    let mut activator = Activator::from_connection(guest, guest_surface).expect("activator bound");
    hold_sync.store(true, Ordering::Release);

    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);

    // 1. Happy path: set_surface + commit (no serial/app_id) -> done -> destroy + activate + sync
    //    -> wl_callback.done unblocks close and clears wake/deadline.
    assert!(activator.request_flash(wait, t0));
    assert!(activator.flash_blocks_close());
    assert!(activator.needs_wake_on_read());
    assert_eq!(activator.deadline(), Some(t0 + wait));

    let tok1 = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        FlashWireOp::SetSurface { token_id } => token_id,
        other => panic!("expected SetSurface without SetSerial/SetAppId, got {other:?}"),
    };
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Commit { token_id: tok1 });

    let mut done = Vec::new();
    push_str(&mut done, "flash-tok-1");
    send_msg(&mut server_tx, tok1, 0, &done)?;
    host_read_once(&conn);
    activator.poll_flash(t0 + Duration::from_millis(5));
    assert!(activator.flash_blocks_close(), "must keep waiting until wl_callback.done");
    assert_eq!(activator.deadline(), Some(t0 + wait), "sync must share original deadline");

    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Destroy { token_id: tok1 });
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        FlashWireOp::Activate { token: "flash-tok-1".into() }
    );
    let cb1 = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        FlashWireOp::DisplaySync { callback_id } => callback_id,
        other => panic!("expected DisplaySync after Activate, got {other:?}"),
    };

    send_msg(&mut server_tx, cb1, 0, &0u32.to_ne_bytes())?;
    host_read_once(&conn);
    activator.poll_flash(t0 + Duration::from_millis(10));
    assert!(!activator.flash_blocks_close());
    assert!(!activator.needs_wake_on_read());
    assert_eq!(activator.deadline(), None);

    // 2. Empty token completes immediately without activate or sync.
    assert!(activator.request_flash(wait, t0));
    let tok2 = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        FlashWireOp::SetSurface { token_id } => token_id,
        other => panic!("expected SetSurface, got {other:?}"),
    };
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Commit { token_id: tok2 });
    let mut empty = Vec::new();
    push_str(&mut empty, "");
    send_msg(&mut server_tx, tok2, 0, &empty)?;
    host_read_once(&conn);
    activator.poll_flash(t0 + Duration::from_millis(1));
    assert!(!activator.flash_blocks_close());
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Destroy { token_id: tok2 });
    assert!(op_rx.try_recv().is_err(), "empty token must not send activate or sync");

    // 3. Timeout destroys unanswered token and latches; subsequent request sends non-blockingly
    //    with flash_blocks_close() == false, and completing it clears the latch.
    assert!(activator.request_flash(wait, t0));
    let tok3 = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        FlashWireOp::SetSurface { token_id } => token_id,
        other => panic!("expected SetSurface, got {other:?}"),
    };
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Commit { token_id: tok3 });
    activator.poll_flash(t0 + wait);
    assert!(!activator.flash_blocks_close());
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Destroy { token_id: tok3 });

    let t1 = t0 + Duration::from_secs(6);
    assert!(!activator.request_flash(wait, t1), "latched window must not block close");
    assert!(activator.needs_wake_on_read(), "probe request stays non-blocking on the wire");
    let tok4 = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        FlashWireOp::SetSurface { token_id } => token_id,
        other => panic!("expected SetSurface, got {other:?}"),
    };
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Commit { token_id: tok4 });
    let mut recovered = Vec::new();
    push_str(&mut recovered, "recovered");
    send_msg(&mut server_tx, tok4, 0, &recovered)?;
    host_read_once(&conn);
    activator.poll_flash(t1 + Duration::from_millis(1));
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Destroy { token_id: tok4 });
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        FlashWireOp::Activate { token: "recovered".into() }
    );
    let cb4 = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        FlashWireOp::DisplaySync { callback_id } => callback_id,
        other => panic!("expected DisplaySync, got {other:?}"),
    };
    send_msg(&mut server_tx, cb4, 0, &0u32.to_ne_bytes())?;
    host_read_once(&conn);
    activator.poll_flash(t1 + Duration::from_millis(2));

    // Latch cleared: next request blocks again; cancel_flash stops waiting cleanly.
    assert!(activator.request_flash(wait, t1 + Duration::from_secs(1)));
    let tok5 = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        FlashWireOp::SetSurface { token_id } => token_id,
        other => panic!("expected SetSurface, got {other:?}"),
    };
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Commit { token_id: tok5 });
    activator.cancel_flash();
    assert!(!activator.flash_blocks_close());
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), FlashWireOp::Destroy { token_id: tok5 });

    drop(activator);
    drop((surface, compositor, queue, globals));
    drop(conn);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[allow(unsafe_code)]
fn guest_pair(conn: &Connection, surface: &WlSurface) -> (Connection, WlSurface) {
    // SAFETY: caller keeps `conn` (the display owner) alive past the returned guest connection.
    let guest =
        Connection::from_backend(unsafe { Backend::from_foreign_display(conn.backend().display_ptr()) });
    // SAFETY: caller keeps `surface` alive past the returned guest surface proxy.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.id().as_ptr()) }
        .expect("surface id");
    let guest_surface = WlSurface::from_id(&guest, id).expect("guest surface");
    (guest, guest_surface)
}

#[derive(Debug, PartialEq, Eq)]
enum BindWireOp {
    GetRegistry { reg_id: u32 },
    DisplaySync { callback_id: u32 },
    BindActivation { reg_id: u32 },
    FixesDestroyRegistry { reg_id: u32 },
    FixesDestroy,
    SetSurface { token_id: u32 },
    Commit { token_id: u32 },
    DestroyToken { token_id: u32 },
    Activate { token: String },
}

fn spawn_async_bind_server(
    mut server: UnixStream,
    hold_registry: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> (mpsc::Receiver<BindWireOp>, std::thread::JoinHandle<()>) {
    use std::sync::atomic::Ordering;
    let (op_tx, op_rx) = mpsc::channel::<BindWireOp>();
    let handle = std::thread::spawn(move || {
        let mut registries = Vec::<u32>::new();
        let mut activation_ids = Vec::<u32>::new();
        let mut fixes_ids = Vec::<u32>::new();
        let mut token_ids = Vec::<u32>::new();
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let (size, opcode) = ((word1 >> 16) as usize, (word1 & 0xffff) as u16);
            if size < 8 {
                break;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                break;
            }
            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                let reg_id = u32_at(&payload, 0);
                registries.push(reg_id);
                if hold_registry.load(Ordering::Acquire) {
                    op_tx.send(BindWireOp::GetRegistry { reg_id }).ok();
                } else {
                    let mut p = Vec::new();
                    push_u32(&mut p, 1);
                    push_str(&mut p, "wl_compositor");
                    push_u32(&mut p, 4);
                    send_msg(&mut server, reg_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let callback_id = u32_at(&payload, 0);
                if hold_registry.load(Ordering::Acquire) {
                    op_tx.send(BindWireOp::DisplaySync { callback_id }).ok();
                } else {
                    send_msg(&mut server, callback_id, 0, &0u32.to_ne_bytes()).ok();
                }
            } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if payload.len() >= off + 4 {
                    let new_id = u32_at(&payload, off);
                    if name == 3 {
                        activation_ids.push(new_id);
                        op_tx.send(BindWireOp::BindActivation { reg_id: sender_id }).ok();
                    } else if name == 4 {
                        fixes_ids.push(new_id);
                    }
                }
            } else if fixes_ids.contains(&sender_id) {
                match opcode {
                    0 => { op_tx.send(BindWireOp::FixesDestroy).ok(); }
                    1 if payload.len() >= 4 => {
                        op_tx.send(BindWireOp::FixesDestroyRegistry { reg_id: u32_at(&payload, 0) }).ok();
                    }
                    _ => {}
                }
            } else if activation_ids.contains(&sender_id) {
                match opcode {
                    1 if payload.len() >= 4 => token_ids.push(u32_at(&payload, 0)),
                    2 => {
                        op_tx.send(BindWireOp::Activate { token: read_wl_string(&payload) }).ok();
                    }
                    _ => {}
                }
            } else if token_ids.contains(&sender_id) {
                match opcode {
                    2 => { op_tx.send(BindWireOp::SetSurface { token_id: sender_id }).ok(); }
                    3 => { op_tx.send(BindWireOp::Commit { token_id: sender_id }).ok(); }
                    4 => { op_tx.send(BindWireOp::DestroyToken { token_id: sender_id }).ok(); }
                    _ => {}
                }
            }
        }
    });
    (op_rx, handle)
}

fn send_global(server: &mut UnixStream, reg_id: u32, name: u32, iface: &str, ver: u32) -> std::io::Result<()> {
    let mut p = Vec::new();
    push_u32(&mut p, name);
    push_str(&mut p, iface);
    push_u32(&mut p, ver);
    send_msg(server, reg_id, 0, &p)
}

#[test]
fn flash_slot_unbound_binding_times_out_at_flash_wait_when_sync_never_arrives() -> std::io::Result<()> {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let hold = Arc::new(AtomicBool::new(false));
    let (op_rx, server_thread) = spawn_async_bind_server(server, hold.clone());

    let Ok(conn) = Connection::from_socket(client) else { return Ok(()); };
    let (globals, queue, compositor, surface) = create_test_surface(&conn);
    hold.store(true, Ordering::Release);

    let mut slot = ActivatorSlot::default();
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);
    let (guest, guest_surface) = guest_pair(&conn, &surface);

    // Must return immediately without blocking even though the compositor never replies to sync.
    assert!(slot.request_flash_from_connection(guest, guest_surface, wait, t0));
    assert!(slot.flash_blocks_close());
    assert!(slot.needs_wake_on_read());
    assert_eq!(slot.deadline(), Some(t0 + wait));

    let reg_id = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        BindWireOp::GetRegistry { reg_id } => reg_id,
        other => panic!("expected GetRegistry, got {other:?}"),
    };
    let cb_id = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        BindWireOp::DisplaySync { callback_id } => callback_id,
        other => panic!("expected DisplaySync, got {other:?}"),
    };

    slot.poll_flash(t0 + Duration::from_millis(4999));
    assert!(slot.flash_blocks_close());
    assert_eq!(slot.deadline(), Some(t0 + wait));

    // Strictly at flash_wait: times out, destroys proxies locally, and latches UnboundTimedOut.
    slot.poll_flash(t0 + wait);
    assert!(!slot.flash_blocks_close());
    assert!(!slot.needs_wake_on_read());
    assert_eq!(slot.deadline(), None);

    // Late compositor reply after SIGCONT for the destroyed registry/callback must not fault.
    send_global(&mut server_tx, reg_id, 3, "xdg_activation_v1", 1)?;
    send_msg(&mut server_tx, cb_id, 0, &0u32.to_ne_bytes())?;
    host_read_once(&conn);

    // Preserved latch: next cold flash sends a non-blocking probe with flash_blocks_close == false.
    let t1 = t0 + Duration::from_secs(6);
    let (guest2, guest_surface2) = guest_pair(&conn, &surface);
    assert!(!slot.request_flash_from_connection(guest2, guest_surface2, wait, t1));
    assert!(!slot.flash_blocks_close());
    assert!(slot.needs_wake_on_read());
    slot.cancel_flash();
    assert!(!slot.needs_wake_on_read());

    // note_flash_shown clears UnboundTimedOut back to Unbound.
    slot.note_flash_shown();
    let (guest3, guest_surface3) = guest_pair(&conn, &surface);
    assert!(slot.request_flash_from_connection(guest3, guest_surface3, wait, t1));
    assert!(slot.flash_blocks_close());

    drop(slot);
    drop((surface, compositor, queue, globals));
    drop(conn);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn flash_slot_unbound_binding_advertises_activation_and_resolves_before_deadline() -> std::io::Result<()> {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let hold = Arc::new(AtomicBool::new(false));
    let (op_rx, server_thread) = spawn_async_bind_server(server, hold.clone());

    let Ok(conn) = Connection::from_socket(client) else { return Ok(()); };
    let (globals, queue, compositor, surface) = create_test_surface(&conn);
    hold.store(true, Ordering::Release);

    let mut slot = ActivatorSlot::default();
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);
    let (guest, guest_surface) = guest_pair(&conn, &surface);

    assert!(slot.request_flash_from_connection(guest, guest_surface, wait, t0));
    let reg_id = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        BindWireOp::GetRegistry { reg_id } => reg_id,
        other => panic!("expected GetRegistry, got {other:?}"),
    };
    let reg_cb = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        BindWireOp::DisplaySync { callback_id } => callback_id,
        other => panic!("expected DisplaySync, got {other:?}"),
    };

    // Repeating flash(true) while still Binding reuses the existing wl_registry (no 2nd GetRegistry).
    let t_retry = t0 + Duration::from_millis(1);
    let (unused_guest, unused_surface) = guest_pair(&conn, &surface);
    assert!(slot.request_flash_from_connection(unused_guest, unused_surface, wait, t_retry));
    assert_eq!(slot.deadline(), Some(t_retry + wait));
    assert!(op_rx.try_recv().is_err(), "must not emit a second GetRegistry while Binding");

    // Server advertises xdg_activation_v1 + sync.done -> binds and immediately queues flash token.
    send_global(&mut server_tx, reg_id, 3, "xdg_activation_v1", 1)?;
    send_msg(&mut server_tx, reg_cb, 0, &0u32.to_ne_bytes())?;
    host_read_once(&conn);
    assert!(slot.has_pending_events());
    slot.poll_flash(t_retry + Duration::from_millis(2));
    assert!(slot.flash_blocks_close());
    assert_eq!(slot.deadline(), Some(t_retry + wait));

    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        BindWireOp::BindActivation { reg_id }
    );
    let tok = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        BindWireOp::SetSurface { token_id } => token_id,
        other => panic!("expected SetSurface, got {other:?}"),
    };
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), BindWireOp::Commit { token_id: tok });

    let mut done = Vec::new();
    push_str(&mut done, "cold-start-token");
    send_msg(&mut server_tx, tok, 0, &done)?;
    host_read_once(&conn);
    slot.poll_flash(t_retry + Duration::from_millis(4));
    assert!(slot.flash_blocks_close());
    assert_eq!(slot.deadline(), Some(t_retry + wait));

    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), BindWireOp::DestroyToken { token_id: tok });
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        BindWireOp::Activate { token: "cold-start-token".into() }
    );
    let sync_cb = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        BindWireOp::DisplaySync { callback_id } => callback_id,
        other => panic!("expected DisplaySync after Activate, got {other:?}"),
    };

    send_msg(&mut server_tx, sync_cb, 0, &0u32.to_ne_bytes())?;
    host_read_once(&conn);
    slot.poll_flash(t_retry + Duration::from_millis(6));
    assert!(!slot.flash_blocks_close());
    assert!(!slot.needs_wake_on_read());
    assert_eq!(slot.deadline(), None);

    drop(slot);
    drop((surface, compositor, queue, globals));
    drop(conn);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn flash_slot_unbound_binding_without_activation_fails_fast_as_unavailable() -> std::io::Result<()> {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let hold = Arc::new(AtomicBool::new(false));
    let (op_rx, server_thread) = spawn_async_bind_server(server, hold.clone());

    let Ok(conn) = Connection::from_socket(client) else { return Ok(()); };
    let (globals, queue, compositor, surface) = create_test_surface(&conn);
    hold.store(true, Ordering::Release);

    let mut slot = ActivatorSlot::default();
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);
    let (guest, guest_surface) = guest_pair(&conn, &surface);

    assert!(slot.request_flash_from_connection(guest, guest_surface, wait, t0));
    let reg_id = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        BindWireOp::GetRegistry { reg_id } => reg_id,
        other => panic!("expected GetRegistry, got {other:?}"),
    };
    let reg_cb = match op_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        BindWireOp::DisplaySync { callback_id } => callback_id,
        other => panic!("expected DisplaySync, got {other:?}"),
    };

    // Advertise wl_fixes and wl_seat, NO xdg_activation_v1, then finish sync.
    send_global(&mut server_tx, reg_id, 2, "wl_seat", 5)?;
    send_global(&mut server_tx, reg_id, 4, "wl_fixes", 1)?;
    send_msg(&mut server_tx, reg_cb, 0, &0u32.to_ne_bytes())?;
    host_read_once(&conn);

    // Fails fast 1 ms after start (does NOT wait for the 5 s deadline) and destroys registry via wl_fixes.
    slot.poll_flash(t0 + Duration::from_millis(1));
    assert!(!slot.flash_blocks_close());
    assert!(!slot.needs_wake_on_read());
    assert_eq!(slot.deadline(), None);
    assert_eq!(
        op_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        BindWireOp::FixesDestroyRegistry { reg_id }
    );
    assert_eq!(op_rx.recv_timeout(Duration::from_secs(2)).unwrap(), BindWireOp::FixesDestroy);

    // Cached Unavailable: subsequent flash(true) returns false without issuing another GetRegistry.
    let (guest2, guest_surface2) = guest_pair(&conn, &surface);
    assert!(!slot.request_flash_from_connection(guest2, guest_surface2, wait, t0 + Duration::from_millis(2)));
    assert!(op_rx.try_recv().is_err(), "Unavailable slot must not repeat GetRegistry");

    drop(slot);
    drop((surface, compositor, queue, globals));
    drop(conn);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}
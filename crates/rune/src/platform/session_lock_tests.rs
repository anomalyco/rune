use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use rune_core::linux_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::{SessionLockWire, WireOutcome};
use crate::platform::layer_shell::{LayerSurface, NewError};
use crate::platform::layer_shell_machine::readiness::CloseKind;
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_done, send_msg, u32_at};
use crate::{OverlayOptions, SessionLockEvent};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ServerEvent {
    ManagerBound { manager_id: u32 },
    LockRequested { lock_id: u32 },
    LockDestroy { lock_id: u32 },
    LockUnlockAndDestroy { lock_id: u32 },
    GetLockSurface { lock_id: u32, lock_surface_id: u32, wl_surface_id: u32, output_obj_id: u32 },
    LockSurfaceAckConfigure { lock_surface_id: u32, serial: u32 },
    LockSurfaceDestroy { lock_surface_id: u32 },
    SurfaceCommit { wl_surface_id: u32 },
    SyncRequested { callback_id: u32 },
}

pub(crate) struct MockLockCompositor {
    server_tx: UnixStream,
    rx: mpsc::Receiver<ServerEvent>,
    manager_destroyed: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MockLockCompositor {
    pub(crate) fn spawn(advertise_manager: bool, outputs: Vec<u32>, auto_reply_sync: bool) -> std::io::Result<(Connection, RawDisplayHandle, WaylandDisplayHandle, Self)> {
        let (client, mut server) = UnixStream::pair()?;
        let server_tx = server.try_clone()?;
        let (tx, rx) = mpsc::channel();
        let manager_destroyed = Arc::new(AtomicUsize::new(0));
        let manager_destroyed_srv = Arc::clone(&manager_destroyed);
        let handle = std::thread::spawn(move || {
            let mut registry_id = 0u32;
            let mut compositor_id = 0u32;
            let mut manager_id = 0u32;
            let mut lock_ids: Vec<u32> = Vec::new();
            let mut lock_surface_ids: Vec<u32> = Vec::new();
            let mut wl_surface_ids: Vec<u32> = Vec::new();
            let mut header = [0u8; 8];
            while server.read_exact(&mut header).is_ok() {
                let sender_id = u32_at(&header, 0);
                let word1 = u32_at(&header, 4);
                let size = (word1 >> 16) as usize;
                let opcode = (word1 & 0xffff) as u16;
                if size < 8 { break; }
                let mut payload = vec![0u8; size - 8];
                if server.read_exact(&mut payload).is_err() { break; }

                if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                    // wl_display.get_registry
                    registry_id = u32_at(&payload, 0);
                    let mut globals: Vec<(u32, &str, u32)> = vec![(1, "wl_compositor", 6)];
                    if advertise_manager {
                        globals.push((2, "ext_session_lock_manager_v1", 1));
                    }
                    for &out in &outputs {
                        globals.push((out, "wl_output", 4));
                    }
                    for (name, iface, ver) in globals {
                        let mut p = Vec::new();
                        push_u32(&mut p, name);
                        push_str(&mut p, iface);
                        push_u32(&mut p, ver);
                        send_msg(&mut server, registry_id, 0, &p).ok();
                    }
                } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                    // wl_display.sync
                    let cb_id = u32_at(&payload, 0);
                    if auto_reply_sync {
                        send_done(&mut server, cb_id, 0).ok();
                    } else {
                        // Always reply to registry_queue_init's sync while manager is not yet bound.
                        if manager_id == 0 {
                            send_done(&mut server, cb_id, 0).ok();
                        } else {
                            tx.send(ServerEvent::SyncRequested { callback_id: cb_id }).ok();
                        }
                    }
                } else if sender_id == registry_id && registry_id != 0 && opcode == 0 && payload.len() >= 8 {
                    // wl_registry.bind(name, interface_str, version, new_id)
                    let name = u32_at(&payload, 0);
                    let str_len = u32_at(&payload, 4) as usize;
                    let str_padded = (str_len + 3) & !3;
                    let new_id_off = 8 + str_padded + 4;
                    if payload.len() >= new_id_off + 4 {
                        let new_id = u32_at(&payload, new_id_off);
                        if name == 1 {
                            compositor_id = new_id;
                        } else if name == 2 && advertise_manager {
                            manager_id = new_id;
                            tx.send(ServerEvent::ManagerBound { manager_id }).ok();
                        }
                    }
                } else if sender_id == compositor_id && compositor_id != 0 && opcode == 0 && payload.len() >= 4 {
                    // wl_compositor.create_surface
                    wl_surface_ids.push(u32_at(&payload, 0));
                } else if sender_id == manager_id && manager_id != 0 && opcode == 0 {
                    // ext_session_lock_manager_v1.destroy (opcode 0)
                    manager_destroyed_srv.fetch_add(1, Ordering::Release);
                } else if sender_id == manager_id && manager_id != 0 && opcode == 1 && payload.len() >= 4 {
                    // ext_session_lock_manager_v1.lock (opcode 1)
                    let lock_id = u32_at(&payload, 0);
                    lock_ids.push(lock_id);
                    tx.send(ServerEvent::LockRequested { lock_id }).ok();
                } else if lock_ids.contains(&sender_id) {
                    match opcode {
                        0 => { tx.send(ServerEvent::LockDestroy { lock_id: sender_id }).ok(); }
                        1 if payload.len() >= 12 => {
                            let lock_surface_id = u32_at(&payload, 0);
                            let wl_surface_id = u32_at(&payload, 4);
                            let output_obj_id = u32_at(&payload, 8);
                            lock_surface_ids.push(lock_surface_id);
                            tx.send(ServerEvent::GetLockSurface {
                                lock_id: sender_id,
                                lock_surface_id,
                                wl_surface_id,
                                output_obj_id,
                            }).ok();
                        }
                        2 => { tx.send(ServerEvent::LockUnlockAndDestroy { lock_id: sender_id }).ok(); }
                        _ => {}
                    }
                } else if lock_surface_ids.contains(&sender_id) {
                    match opcode {
                        0 => { tx.send(ServerEvent::LockSurfaceDestroy { lock_surface_id: sender_id }).ok(); }
                        1 if payload.len() >= 4 => {
                            let serial = u32_at(&payload, 0);
                            tx.send(ServerEvent::LockSurfaceAckConfigure { lock_surface_id: sender_id, serial }).ok();
                        }
                        _ => {}
                    }
                } else if wl_surface_ids.contains(&sender_id) && opcode == 6 {
                    // wl_surface.commit (opcode 6)
                    tx.send(ServerEvent::SurfaceCommit { wl_surface_id: sender_id }).ok();
                }
            }
        });
        let conn = Connection::from_socket(client).expect("wayland test socket");
        let wl_handle = WaylandDisplayHandle::new(
            NonNull::new(conn.display().id().as_ptr().cast()).expect("non-null wl_display"),
        );
        let raw = RawDisplayHandle::Wayland(wl_handle);
        // Trigger initial registry_queue_init via SessionLockWire::new in callers; registry_id arrives then.
        let comp = Self { server_tx, rx, manager_destroyed, handle: Some(handle) };
        Ok((conn, raw, wl_handle, comp))
    }

    fn send_locked(&mut self, lock_id: u32) -> std::io::Result<()> {
        send_msg(&mut self.server_tx, lock_id, 0, &[])
    }

    fn send_finished(&mut self, lock_id: u32) -> std::io::Result<()> {
        send_msg(&mut self.server_tx, lock_id, 1, &[])
    }

    fn send_configure(&mut self, lock_surface_id: u32, serial: u32, w: u32, h: u32) -> std::io::Result<()> {
        let mut p = Vec::with_capacity(12);
        push_u32(&mut p, serial);
        push_u32(&mut p, w);
        push_u32(&mut p, h);
        send_msg(&mut self.server_tx, lock_surface_id, 0, &p)
    }

    fn send_global_remove(&mut self, registry_id: u32, name: u32) -> std::io::Result<()> {
        send_msg(&mut self.server_tx, registry_id, 1, &name.to_ne_bytes())
    }

    fn send_sync_done(&mut self, callback_id: u32) -> std::io::Result<()> {
        send_done(&mut self.server_tx, callback_id, 0)
    }

    fn disconnect(&mut self) -> std::io::Result<()> {
        self.server_tx.shutdown(std::net::Shutdown::Both)
    }

    pub(crate) fn next_event(&self) -> ServerEvent {
        self.rx.recv_timeout(Duration::from_secs(2)).expect("expected wire event from client")
    }

    pub(crate) fn try_next_event(&self, wait: Duration) -> Option<ServerEvent> {
        self.rx.recv_timeout(wait).ok()
    }

    pub(crate) fn manager_destroyed(&self) -> usize {
        self.manager_destroyed.load(Ordering::Acquire)
    }

    pub(crate) fn finish(self, conn: Connection) {
        drop(conn);
        self.finish_without_conn();
    }

    pub(crate) fn finish_without_conn(mut self) {
        drop(self.server_tx);
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
    }
}

#[test]
fn wire_lock_surface_configure_ack_locked_unlock_and_sync_roundtrip() -> std::io::Result<()> {
    let (conn, raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10, 20], false)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.is_supported());
    assert!(!wire.needs_wayland_wake());

    // 1. Request lock: binds ext_session_lock_manager_v1 once and sends lock().
    assert!(wire.request_lock().is_empty());
    assert!(wire.needs_wayland_wake());
    assert!(matches!(comp.next_event(), ServerEvent::ManagerBound { .. }));
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };

    // Calling unlock before `locked` must be ignored and send nothing.
    assert!(wire.request_unlock().is_empty());
    assert_eq!(comp.try_next_event(Duration::from_millis(50)), None);

    // 2. Create lock surface for output 10: sends get_lock_surface, NO commit before configure!
    let options = OverlayOptions::default();
    let mut surface = LayerSurface::new_session_lock(raw, "lock-10", true, &options, 10)
        .expect("lock surface created");
    let lock_surface_id = match comp.next_event() {
        ServerEvent::GetLockSurface { lock_id: lid, lock_surface_id, .. } => {
            assert_eq!(lid, lock_id);
            lock_surface_id
        }
        other => panic!("expected GetLockSurface, got {other:?}"),
    };
    // Duplicate lock surface on same output must be rejected client-side.
    let dup = LayerSurface::new_session_lock(raw, "lock-10-dup", true, &options, 10);
    assert!(matches!(dup, Err(NewError::DuplicateOutput)));
    // Ensure no premature wl_surface.commit or duplicate get_lock_surface hit the wire.
    assert_eq!(comp.try_next_event(Duration::from_millis(50)), None);

    // 3. Compositor sends configure(77, 1920, 1080) -> client ack_configure(77).
    comp.send_configure(lock_surface_id, 77, 1920, 1080)?;
    host_read_once(&conn);
    let changes = surface.dispatch();
    assert_eq!(changes.size, Some((1920, 1080)));
    assert!(surface.is_configured());
    assert!(surface.can_present());
    assert_eq!(
        comp.next_event(),
        ServerEvent::LockSurfaceAckConfigure { lock_surface_id, serial: 77 },
    );

    // 4. Compositor sends locked -> WireOutcome::Active(Locked).
    comp.send_locked(lock_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);

    // 5. Explicit unlock -> stops presenting immediately, sends unlock_and_destroy + sync.
    assert!(wire.request_unlock().is_empty());
    assert!(wire.is_unlocking());
    assert!(!surface.can_present(), "must stop presenting immediately after unlock");
    assert!(!surface.frame_ready(), "frame_ready must be false once lock ended");
    assert_eq!(comp.next_event(), ServerEvent::LockUnlockAndDestroy { lock_id });
    let cb_id = match comp.next_event() {
        ServerEvent::SyncRequested { callback_id } => callback_id,
        other => panic!("expected SyncRequested, got {other:?}"),
    };

    // 6. Compositor answers sync -> Unlocked!
    comp.send_sync_done(cb_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Unlocked)]);
    assert!(!wire.is_unlocking());
    assert!(!wire.needs_wayland_wake());

    // 7. Second lock cycle reuses the same ext_session_lock_manager_v1 (no second ManagerBound).
    drop(surface);
    let _ = comp.next_event(); // LockSurfaceDestroy
    assert!(wire.request_lock().is_empty());
    assert!(matches!(comp.next_event(), ServerEvent::LockRequested { .. }));

    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_finished_before_locked_destroys_lock_and_skips_unconfigured_surface_destroy() -> std::io::Result<()> {
    let (conn, raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10], true)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };

    let options = OverlayOptions::default();
    let surface = LayerSurface::new_session_lock(raw, "lock-refused", true, &options, 10)
        .expect("lock surface");
    assert!(matches!(comp.next_event(), ServerEvent::GetLockSurface { .. }));

    // Compositor refuses lock before `locked` and before any `configure`.
    comp.send_finished(lock_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Finished)]);
    assert_eq!(comp.next_event(), ServerEvent::LockDestroy { lock_id });

    // Dropping the unconfigured lock surface of a refused lock must NOT send wire destroy.
    drop(surface);
    assert_eq!(comp.try_next_event(Duration::from_millis(80)), None);

    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_finished_after_locked_sends_unlock_and_destroy_not_destroy() -> std::io::Result<()> {
    let (conn, _raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10], true)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };
    comp.send_locked(lock_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);

    comp.send_finished(lock_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Finished)]);
    assert_eq!(comp.next_event(), ServerEvent::LockUnlockAndDestroy { lock_id });

    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_dropping_held_lock_or_surface_never_unlocks() -> std::io::Result<()> {
    let (conn, raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10], true)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };
    let options = OverlayOptions::default();
    let mut surface = LayerSurface::new_session_lock(raw, "lock-held", true, &options, 10)
        .expect("lock surface");
    let lock_surface_id = match comp.next_event() {
        ServerEvent::GetLockSurface { lock_surface_id, .. } => lock_surface_id,
        other => panic!("expected GetLockSurface, got {other:?}"),
    };
    comp.send_configure(lock_surface_id, 1, 800, 600)?;
    comp.send_locked(lock_id)?;
    host_read_once(&conn);
    let _ = surface.dispatch();
    assert_eq!(comp.next_event(), ServerEvent::LockSurfaceAckConfigure { lock_surface_id, serial: 1 });
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);

    // Dropping the lock surface destroys the surface only, NEVER the lock.
    drop(surface);
    assert_eq!(comp.next_event(), ServerEvent::LockSurfaceDestroy { lock_surface_id });
    assert_eq!(comp.try_next_event(Duration::from_millis(60)), None);

    // Dropping SessionLockWire while Locked must send NEITHER destroy NOR unlock_and_destroy.
    drop(wire);
    assert_eq!(comp.try_next_event(Duration::from_millis(80)), None);

    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_output_removal_ends_lock_surface_without_failing_lock() -> std::io::Result<()> {
    let (conn, raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10, 20], true)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    let registry_id = wire.globals.registry_id().protocol_id();
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };
    comp.send_locked(lock_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);

    let options = OverlayOptions::default();
    let mut s20 = LayerSurface::new_session_lock(raw, "lock-20", true, &options, 20)
        .expect("lock surface on output 20");
    let ls20 = match comp.next_event() {
        ServerEvent::GetLockSurface { lock_surface_id, .. } => lock_surface_id,
        other => panic!("expected GetLockSurface, got {other:?}"),
    };
    comp.send_configure(ls20, 5, 1920, 1080)?;
    host_read_once(&conn);
    let _ = s20.dispatch();
    assert_eq!(comp.next_event(), ServerEvent::LockSurfaceAckConfigure { lock_surface_id: ls20, serial: 5 });

    // Unplug output 20 while locked.
    comp.send_global_remove(registry_id, 20)?;
    host_read_once(&conn);
    let changes = s20.dispatch();
    assert_eq!(changes.closed, Some(CloseKind::OutputGone));
    assert!(wire.needs_wayland_wake(), "session lock stays active after one output unplugs");

    drop(s20);
    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_compositor_without_manager_reports_unsupported() -> std::io::Result<()> {
    let (conn, _raw, wl_handle, comp) = MockLockCompositor::spawn(false, vec![10], true)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(!wire.is_supported());
    let outcomes = wire.request_lock();
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(outcomes[0], WireOutcome::Active(SessionLockEvent::Unsupported(_))));
    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_wait_for_unlock_sync_completes_roundtrip_on_exit() -> std::io::Result<()> {
    let (conn, _raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10], false)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };
    comp.send_locked(lock_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);

    assert!(wire.request_unlock().is_empty());
    assert_eq!(comp.next_event(), ServerEvent::LockUnlockAndDestroy { lock_id });
    let cb_id = match comp.next_event() {
        ServerEvent::SyncRequested { callback_id } => callback_id,
        other => panic!("expected SyncRequested, got {other:?}"),
    };
    // Answer sync asynchronously from another thread while wait_for_unlock_sync polls.
    let mut tx_clone = comp.server_tx.try_clone()?;
    let answerer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        send_done(&mut tx_clone, cb_id, 0).ok();
    });
    let outcomes = wire.wait_for_unlock_sync(Duration::from_secs(2));
    answerer.join().unwrap();
    assert_eq!(outcomes, vec![WireOutcome::Active(SessionLockEvent::Unlocked)]);
    assert!(!wire.is_unlocking());

    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_connection_lost_while_locked_reports_connection_lost_and_sends_nothing() -> std::io::Result<()> {
    let (conn, raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10], true)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };
    let options = OverlayOptions::default();
    let mut surface = LayerSurface::new_session_lock(raw, "lock-drop-conn", true, &options, 10)
        .expect("lock surface");
    let lock_surface_id = match comp.next_event() {
        ServerEvent::GetLockSurface { lock_surface_id, .. } => lock_surface_id,
        other => panic!("expected GetLockSurface, got {other:?}"),
    };
    comp.send_configure(lock_surface_id, 1, 1920, 1080)?;
    comp.send_locked(lock_id)?;
    host_read_once(&conn);
    let _ = surface.dispatch();
    assert_eq!(comp.next_event(), ServerEvent::LockSurfaceAckConfigure { lock_surface_id, serial: 1 });
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);
    assert!(surface.can_present());

    // Close the compositor's end while Locked: must report ConnectionLost (not Finished),
    // stop presenting immediately, and send no unlock or destroy request.
    comp.disconnect()?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::ConnectionLost)]);
    assert!(!surface.can_present());
    assert!(!wire.needs_wayland_wake());
    assert!(!wire.is_supported());
    assert!(wire.dispatch().is_empty(), "ConnectionLost must be emitted at most once");
    assert_eq!(comp.try_next_event(Duration::from_millis(60)), None);

    // Requesting a new lock on the dead connection reports ConnectionLost, not Unsupported.
    assert_eq!(wire.request_lock(), vec![WireOutcome::Active(SessionLockEvent::ConnectionLost)]);

    drop(surface);
    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_connection_lost_while_locking_reports_connection_lost() -> std::io::Result<()> {
    let (conn, _raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10], true)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    assert!(matches!(comp.next_event(), ServerEvent::LockRequested { .. }));

    // Disconnect before `locked` arrives.
    comp.disconnect()?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::ConnectionLost)]);
    assert_eq!(comp.try_next_event(Duration::from_millis(60)), None);
    assert_eq!(wire.request_lock(), vec![WireOutcome::Active(SessionLockEvent::ConnectionLost)]);

    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_connection_lost_while_unlocking_before_sync_reports_connection_lost() -> std::io::Result<()> {
    let (conn, _raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10], false)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };
    comp.send_locked(lock_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);

    assert!(wire.request_unlock().is_empty());
    assert!(wire.is_unlocking());
    assert_eq!(comp.next_event(), ServerEvent::LockUnlockAndDestroy { lock_id });
    assert!(matches!(comp.next_event(), ServerEvent::SyncRequested { .. }));

    // Close the compositor's end before answering the unlock sync roundtrip.
    comp.disconnect()?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::ConnectionLost)]);
    assert!(!wire.is_unlocking());
    assert!(!wire.needs_wayland_wake());
    assert_eq!(wire.request_lock(), vec![WireOutcome::Active(SessionLockEvent::ConnectionLost)]);

    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_wait_for_unlock_sync_reports_connection_lost_on_disconnect() -> std::io::Result<()> {
    let (conn, _raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10], false)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };
    comp.send_locked(lock_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);

    assert!(wire.request_unlock().is_empty());
    assert_eq!(comp.next_event(), ServerEvent::LockUnlockAndDestroy { lock_id });
    assert!(matches!(comp.next_event(), ServerEvent::SyncRequested { .. }));

    let tx_clone = comp.server_tx.try_clone()?;
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        tx_clone.shutdown(std::net::Shutdown::Both).ok();
    });
    let outcomes = wire.wait_for_unlock_sync(Duration::from_secs(2));
    killer.join().unwrap();
    assert_eq!(outcomes, vec![WireOutcome::Active(SessionLockEvent::ConnectionLost)]);
    assert!(!wire.is_unlocking());

    drop(wire);
    comp.finish(conn);
    Ok(())
}

#[test]
fn wire_drop_on_dead_or_closed_display_skips_callback_and_manager_destroy() -> std::io::Result<()> {
    use crate::platform::layer_shell::SharedGlobals;

    // 1. Dead display while the socket is still readable: dropping SessionLockWire with a pending
    //    unlock-sync wl_callback must neither destroy_object the callback nor send manager.destroy.
    let (conn, _raw, wl_handle, mut comp) = MockLockCompositor::spawn(true, vec![10], false)?;
    let mut wire = SessionLockWire::new(wl_handle).expect("wire connects");
    assert!(wire.request_lock().is_empty());
    let _ = comp.next_event(); // ManagerBound
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };
    comp.send_locked(lock_id)?;
    host_read_once(&conn);
    assert_eq!(wire.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);

    assert!(wire.request_unlock().is_empty());
    assert_eq!(comp.next_event(), ServerEvent::LockUnlockAndDestroy { lock_id });
    assert!(matches!(comp.next_event(), ServerEvent::SyncRequested { .. }));
    let pending_cb = wire.unlock_sync.as_ref().expect("pending unlock sync callback").1.clone();

    SharedGlobals::mark_display_dead(wl_handle.display.as_ptr() as usize);
    assert!(!wire.is_unlocking(), "dead globals skips exit unlock sync wait");
    drop(wire);
    assert!(pending_cb.is_alive(), "dead SessionLockWire::drop must not destroy_object pending wl_callback");
    assert_eq!(comp.try_next_event(Duration::from_millis(40)), None);
    let mgr_destroyed = Arc::clone(&comp.manager_destroyed);
    comp.finish(conn);
    assert_eq!(
        mgr_destroyed.load(Ordering::Acquire),
        0,
        "dead drop must not send ext_session_lock_manager_v1.destroy"
    );

    // 2. Real compositor disconnect followed by closing conn (wl_display_disconnect) BEFORE
    //    dropping SessionLockWire with an unanswered unlock-sync wl_callback.
    let (conn2, _raw2, wl_handle2, mut comp2) = MockLockCompositor::spawn(true, vec![10], false)?;
    let mut wire2 = SessionLockWire::new(wl_handle2).expect("wire2 connects");
    assert!(wire2.request_lock().is_empty());
    let _ = comp2.next_event();
    let lock_id2 = match comp2.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested, got {other:?}"),
    };
    comp2.send_locked(lock_id2)?;
    host_read_once(&conn2);
    assert_eq!(wire2.dispatch(), vec![WireOutcome::Active(SessionLockEvent::Locked)]);

    assert!(wire2.request_unlock().is_empty());
    assert_eq!(comp2.next_event(), ServerEvent::LockUnlockAndDestroy { lock_id: lock_id2 });
    assert!(matches!(comp2.next_event(), ServerEvent::SyncRequested { .. }));
    assert!(wire2.unlock_sync.is_some());

    comp2.disconnect()?;
    host_read_once(&conn2);
    assert!(wire2.globals.move_inner_queue().is_err(), "foreign backend observes disconnect");
    assert!(wire2.globals.is_dead());

    // Close the owning wl_display BEFORE dropping SessionLockWire (and its last SharedGlobals Arc).
    drop(conn2);
    drop(wire2);
    comp2.finish_without_conn();
    Ok(())
}

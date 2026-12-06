use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use super::*;
use crate::overlay::{OverlayHost, PendingOverlay};
use crate::session_lock::HandleState;
use crate::window::startup::drain_overlay_batches;
use crate::window::{AnyHost, WakeGate};
use crate::{AppSpec, OverlaySpec, WaylandSurface, el};

#[test]
fn non_wayland_controller_reports_unsupported_and_never_locks() {
    let mut ctrl = SessionLockController::default();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let handle = Arc::new(HandleState::default());
    ctrl.handle_command(HubCommand::Lock {
        on_event: Box::new(move |ev| sink.lock().unwrap().push(ev)),
        handle: Arc::clone(&handle),
    });
    assert!(!handle.is_locked());
    let got = events.lock().unwrap();
    assert_eq!(got.len(), 1);
    assert!(matches!(got[0], SessionLockEvent::Unsupported(_)));
    assert!(!ctrl.needs_wayland_wake());
    assert!(!ctrl.has_pending_wayland_events());
}

#[test]
fn unlock_without_active_lock_is_a_no_op() {
    let mut ctrl = SessionLockController::default();
    ctrl.handle_command(HubCommand::Unlock { target: None });
    ctrl.handle_command(HubCommand::Unlock { target: Some(Arc::new(HandleState::default())) });
    assert_eq!(ctrl.fallback_state, State::Idle);
}

#[test]
fn fallback_connection_lost_reports_connection_lost_not_unsupported() {
    let mut ctrl = SessionLockController::default();
    let _ = session_lock_machine::step(&mut ctrl.fallback_state, Event::ConnectionFailed);
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let handle = Arc::new(HandleState::default());
    ctrl.handle_command(HubCommand::Lock {
        on_event: Box::new(move |ev| sink.lock().unwrap().push(ev)),
        handle: Arc::clone(&handle),
    });
    assert!(!handle.is_locked());
    assert_eq!(*events.lock().unwrap(), vec![SessionLockEvent::ConnectionLost]);
}

#[test]
fn drain_overlay_batches_polls_lock_after_each_batch_take_and_skips_when_empty() {
    struct Harness {
        pending_lock: Arc<Mutex<bool>>,
        pending_overlays: Arc<Mutex<Vec<&'static str>>>,
        lock_active: bool,
        log: Vec<String>,
    }

    // Empty queue must not poll the session lock at all.
    let mut idle = Harness {
        pending_lock: Arc::new(Mutex::new(false)),
        pending_overlays: Arc::new(Mutex::new(Vec::new())),
        lock_active: false,
        log: Vec::new(),
    };
    drain_overlay_batches(
        &mut idle,
        |h| std::mem::take(&mut *h.pending_overlays.lock().unwrap()),
        |h| h.log.push("poll".into()),
        |h, batch| h.log.push(format!("connect:{batch:?}")),
    );
    assert!(idle.log.is_empty(), "empty overlay queue should never poll");

    // Batch 1 ("bar") connects while a worker thread queues a lock followed by a lock overlay.
    let mut state = Harness {
        pending_lock: Arc::new(Mutex::new(false)),
        pending_overlays: Arc::new(Mutex::new(vec!["bar"])),
        lock_active: false,
        log: Vec::new(),
    };
    drain_overlay_batches(
        &mut state,
        |h| {
            let batch = std::mem::take(&mut *h.pending_overlays.lock().unwrap());
            h.log.push(if batch.is_empty() {
                "take:empty".into()
            } else {
                format!("take:{}", batch.join(","))
            });
            batch
        },
        |h| {
            h.log.push("poll".into());
            if std::mem::take(&mut *h.pending_lock.lock().unwrap()) {
                h.lock_active = true;
            }
        },
        |h, batch| {
            h.log.push(format!("connect:{}", batch.join(",")));
            for item in batch {
                match item {
                    "bar" => {
                        let lock_q = Arc::clone(&h.pending_lock);
                        let overlay_q = Arc::clone(&h.pending_overlays);
                        std::thread::spawn(move || {
                            *lock_q.lock().unwrap() = true;
                            overlay_q.lock().unwrap().push("lock");
                        })
                        .join()
                        .unwrap();
                    }
                    "lock" => {
                        assert!(
                            h.lock_active,
                            "lock pushed before lock overlay must be polled before connecting it"
                        );
                    }
                    other => panic!("unexpected overlay {other}"),
                }
            }
        },
    );

    assert_eq!(
        state.log,
        vec![
            "take:bar",
            "poll",
            "connect:bar",
            "take:lock",
            "poll",
            "connect:lock",
            "take:empty",
        ]
    );
}

#[test]
fn prepare_session_lock_app_wake_snapshots_requests_and_preserves_later_wakes() {
    let app = AppSpec::new("lock-test", (200.0, 100.0), || (), |_, _| el());

    // Normal layer overlays skip staging and never ask for a session-lock poll.
    let layer_spec = OverlaySpec::new("bar", (100.0, 32.0), |_: &(), _| el());
    let (mut layer_host, layer_handle) = OverlayHost::new(layer_spec, (), &app, Default::default());
    let layer_gate = WakeGate::new();
    let layer_wakes = Arc::new(AtomicUsize::new(0));
    let layer_wakes_cb = Arc::clone(&layer_wakes);
    let layer_wake = layer_gate.waker(move || {
        layer_wakes_cb.fetch_add(1, Ordering::Relaxed);
        true
    });
    layer_host.set_app_wake_gate(layer_gate.clone());
    layer_host.connect(
        layer_wake,
        Arc::new(|| {}),
        Arc::new(|| {}),
        Rc::new(RefCell::new(Weak::new())),
    );
    layer_handle.show();
    assert!(layer_gate.is_pending());
    assert!(!layer_host.prepare_session_lock_app_wake());
    assert!(layer_gate.is_pending(), "non-lock overlay must leave WakeGate untouched");
    assert!(!layer_host.has_staged_show());

    // SessionLock overlays clear WakeGate and snapshot pending requests before polling the lock.
    let lock_spec = OverlaySpec::new("lock", (200.0, 100.0), |_: &(), _| el())
        .options(Default::default())
        .wayland(WaylandSurface::SessionLock);
    let (mut lock_host, lock_handle) = OverlayHost::new(lock_spec, (), &app, Default::default());
    let lock_gate = WakeGate::new();
    let lock_wakes = Arc::new(AtomicUsize::new(0));
    let lock_wakes_cb = Arc::clone(&lock_wakes);
    let lock_wake = lock_gate.waker(move || {
        lock_wakes_cb.fetch_add(1, Ordering::Relaxed);
        true
    });
    lock_host.set_app_wake_gate(lock_gate.clone());
    lock_host.connect(
        lock_wake,
        Arc::new(|| {}),
        Arc::new(|| {}),
        Rc::new(RefCell::new(Weak::new())),
    );
    // `connect()` posted the initial wake, so `WakeGate` is already pending (coalesced wake).
    let wakes_before = lock_wakes.load(Ordering::Relaxed);
    assert!(lock_gate.is_pending());

    // A worker calls `lock_session` + `lock_handle.show()` while the earlier wake is in flight.
    lock_handle.show();
    assert_eq!(lock_wakes.load(Ordering::Relaxed), wakes_before, "show coalesced into in-flight wake");

    assert!(lock_host.prepare_session_lock_app_wake());
    assert!(lock_host.has_staged_show(), "pending show must be snapshotted before polling lock");
    assert!(!lock_gate.is_pending(), "WakeGate must clear before lock poll so later requests re-wake");

    // Any request arriving during or after the lock poll must post a fresh wake.
    lock_handle.hide();
    assert!(lock_gate.is_pending(), "post-prepare request must re-arm WakeGate");
    assert_eq!(
        lock_wakes.load(Ordering::Relaxed),
        wakes_before + 1,
        "post-prepare request must emit a fresh wake"
    );
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn deliver_connection_lost_clears_handle_locked_and_active_slot() {
    let mut ctrl = SessionLockController::default();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let handle = Arc::new(HandleState::default());
    let handle_in_cb = Arc::clone(&handle);
    let locked_during_cb = Arc::new(Mutex::new(Vec::new()));
    let locked_sink = Arc::clone(&locked_during_cb);
    ctrl.active = Some((
        Box::new(move |ev| {
            locked_sink.lock().unwrap().push(handle_in_cb.is_locked());
            sink.lock().unwrap().push(ev);
        }),
        Arc::clone(&handle),
    ));

    ctrl.deliver_wire_outcomes(vec![WireOutcome::Active(SessionLockEvent::Locked)], None);
    assert!(handle.is_locked());
    assert!(ctrl.active.is_some());

    ctrl.deliver_wire_outcomes(vec![WireOutcome::Active(SessionLockEvent::ConnectionLost)], None);
    assert!(!handle.is_locked());
    assert!(ctrl.active.is_none());
    assert_eq!(
        *events.lock().unwrap(),
        vec![SessionLockEvent::Locked, SessionLockEvent::ConnectionLost],
    );
    assert_eq!(*locked_during_cb.lock().unwrap(), vec![true, false]);
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn wayland_wire_lock_overlay_queued_during_earlier_batch_attaches_to_requested_lock() -> std::io::Result<()> {
    use crate::OverlayOptions;
    use crate::platform::layer_shell::LayerSurface;
    use crate::platform::session_lock::tests::{MockLockCompositor, ServerEvent};

    enum QueuedOverlay {
        Bar,
        Lock(u32),
    }

    let (conn, raw, wl_handle, comp) = MockLockCompositor::spawn(true, vec![10], true)?;
    let mut ctrl = SessionLockController {
        wire: SessionLockWire::new(wl_handle),
        ..Default::default()
    };

    let hub_queue: Arc<Mutex<Vec<HubCommand>>> = Arc::new(Mutex::new(Vec::new()));
    let pending_overlays: Arc<Mutex<Vec<QueuedOverlay>>> =
        Arc::new(Mutex::new(vec![QueuedOverlay::Bar]));
    let events: Arc<Mutex<Vec<SessionLockEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let mut attached: Option<LayerSurface> = None;

    // Initial poll, matching `Windows::cleanup` before `connect_requested_overlays`.
    ctrl.poll_commands(std::mem::take(&mut *hub_queue.lock().unwrap()));

    let mut harness = (&mut ctrl, &hub_queue, &pending_overlays, &events, &mut attached);
    drain_overlay_batches(
        &mut harness,
        |(_, _, overlays, _, _)| std::mem::take(&mut *overlays.lock().unwrap()),
        |(ctrl, hub_q, _, _, _)| {
            let cmds = std::mem::take(&mut *hub_q.lock().unwrap());
            ctrl.poll_commands(cmds);
        },
        |(_, hub_q, overlays, events, attached), batch| {
            for item in batch {
                match item {
                    QueuedOverlay::Bar => {
                        let hub_q = Arc::clone(hub_q);
                        let overlays = Arc::clone(overlays);
                        let events = Arc::clone(events);
                        std::thread::spawn(move || {
                            hub_q.lock().unwrap().push(HubCommand::Lock {
                                on_event: Box::new(move |ev| events.lock().unwrap().push(ev)),
                                handle: Arc::new(HandleState::default()),
                            });
                            overlays.lock().unwrap().push(QueuedOverlay::Lock(10));
                        })
                        .join()
                        .unwrap();
                    }
                    QueuedOverlay::Lock(output_id) => {
                        let surface = LayerSurface::new_session_lock(
                            raw,
                            "lock",
                            true,
                            &OverlayOptions::default(),
                            output_id,
                        )
                        .expect("lock overlay must attach after inter-batch session lock poll");
                        **attached = Some(surface);
                    }
                }
            }
        },
    );

    assert!(attached.is_some(), "lock surface should have attached");
    assert!(matches!(comp.next_event(), ServerEvent::ManagerBound { .. }));
    let lock_id = match comp.next_event() {
        ServerEvent::LockRequested { lock_id } => lock_id,
        other => panic!("expected LockRequested after ManagerBound, got {other:?}"),
    };
    match comp.next_event() {
        ServerEvent::GetLockSurface { lock_id: got_lock_id, .. } => {
            assert_eq!(got_lock_id, lock_id, "lock surface must bind to the newly requested lock");
        }
        other => panic!("expected GetLockSurface on lock {lock_id}, got {other:?}"),
    }
    assert!(
        events.lock().unwrap().is_empty(),
        "no Unsupported or Finished event should be delivered"
    );

    drop(attached);
    drop(ctrl);
    comp.finish(conn);
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn release_wayland_drops_wire_while_display_is_live() -> std::io::Result<()> {
    use crate::platform::session_lock::tests::{MockLockCompositor, ServerEvent};

    let (conn, _raw, wl_handle, comp) = MockLockCompositor::spawn(true, vec![10], true)?;
    let mut ctrl = SessionLockController {
        wire: SessionLockWire::new(wl_handle),
        ..Default::default()
    };
    let handle = Arc::new(HandleState::default());
    ctrl.handle_command(HubCommand::Lock {
        on_event: Box::new(|_| {}),
        handle,
    });
    assert!(matches!(comp.next_event(), ServerEvent::ManagerBound { .. }));
    assert!(matches!(comp.next_event(), ServerEvent::LockRequested { .. }));

    // Normal orderly exit releases `wire` before `conn` (`wl_display`) closes so manager teardown
    // runs while the display is still valid (without sending unlock_and_destroy / destroy on lock).
    ctrl.release_wayland();
    assert!(ctrl.wire.is_none());
    conn.roundtrip().expect("roundtrip while display is still live");
    assert_eq!(comp.manager_destroyed(), 1, "live release_wayland tears down manager cleanly");
    assert_eq!(comp.try_next_event(std::time::Duration::from_millis(40)), None);

    comp.finish(conn);
    drop(ctrl);
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn forget_wayland_skips_libwayland_after_display_close_without_exiting_or_pool_lookup() -> std::io::Result<()> {
    use crate::platform::layer_shell::SharedGlobals;
    use crate::platform::session_lock::tests::{MockLockCompositor, ServerEvent};

    // 1. Live socket: forget_wayland marks both the wire and its SharedGlobals dead directly
    //    (without calling exiting(), release_wayland(), or SharedGlobals::mark_display_dead) so
    //    neither the wire nor any sibling Arc<SharedGlobals> sends destroy requests.
    let (conn, _raw, wl_handle, comp) = MockLockCompositor::spawn(true, vec![10], true)?;
    let mut ctrl = SessionLockController {
        wire: SessionLockWire::new(wl_handle),
        ..Default::default()
    };
    let sibling_globals = SharedGlobals::acquire_display(wl_handle).expect("sibling globals");
    ctrl.handle_command(HubCommand::Lock {
        on_event: Box::new(|_| {}),
        handle: Arc::new(HandleState::default()),
    });
    assert!(matches!(comp.next_event(), ServerEvent::ManagerBound { .. }));
    assert!(matches!(comp.next_event(), ServerEvent::LockRequested { .. }));

    ctrl.forget_wayland();
    assert!(ctrl.wire.is_none());
    assert!(sibling_globals.is_dead(), "forget_wayland must directly mark SharedGlobals dead");
    drop(sibling_globals);

    conn.roundtrip().expect("roundtrip on live display");
    assert_eq!(comp.manager_destroyed(), 0, "forget_wayland must not send manager.destroy");
    assert_eq!(comp.try_next_event(std::time::Duration::from_millis(40)), None);
    comp.finish(conn);
    drop(ctrl);

    // 2. Closed wl_display (#4105 regression): disconnect conn WITHOUT calling exiting() or
    //    SharedGlobals::mark_display_dead(), then call forget_wayland() and drop ctrl.
    let (conn2, _raw2, wl_handle2, comp2) = MockLockCompositor::spawn(true, vec![10], false)?;
    let mut ctrl2 = SessionLockController {
        wire: SessionLockWire::new(wl_handle2),
        ..Default::default()
    };
    ctrl2.handle_command(HubCommand::Lock {
        on_event: Box::new(|_| {}),
        handle: Arc::new(HandleState::default()),
    });
    assert!(matches!(comp2.next_event(), ServerEvent::ManagerBound { .. }));
    assert!(matches!(comp2.next_event(), ServerEvent::LockRequested { .. }));

    drop(conn2);
    ctrl2.forget_wayland();
    assert!(ctrl2.wire.is_none());
    drop(ctrl2);
    comp2.finish_without_conn();

    // 3. mark_display_dead() marks wire + SharedGlobals dead in place (used when exiting() detects
    //    has_display_error even if display_handle lookup fails).
    let (conn3, _raw3, wl_handle3, comp3) = MockLockCompositor::spawn(true, vec![10], true)?;
    let mut ctrl3 = SessionLockController {
        wire: SessionLockWire::new(wl_handle3),
        ..Default::default()
    };
    let sibling3 = SharedGlobals::acquire_display(wl_handle3).expect("sibling3 globals");
    ctrl3.handle_command(HubCommand::Lock {
        on_event: Box::new(|_| {}),
        handle: Arc::new(HandleState::default()),
    });
    assert!(matches!(comp3.next_event(), ServerEvent::ManagerBound { .. }));
    assert!(matches!(comp3.next_event(), ServerEvent::LockRequested { .. }));

    ctrl3.mark_display_dead();
    assert!(ctrl3.wire.is_some());
    assert!(sibling3.is_dead(), "mark_display_dead must mark SharedGlobals dead in place");
    drop(sibling3);
    drop(ctrl3);
    conn3.roundtrip().expect("roundtrip on live display 3");
    assert_eq!(comp3.manager_destroyed(), 0, "marked-dead drop must not send manager.destroy");
    comp3.finish(conn3);
    Ok(())
}

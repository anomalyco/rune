use std::sync::{Arc, Mutex};

use super::*;
use crate::session_lock::HandleState;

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

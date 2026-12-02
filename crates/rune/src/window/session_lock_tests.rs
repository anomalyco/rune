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

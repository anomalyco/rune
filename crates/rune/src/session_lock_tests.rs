use super::*;

#[test]
fn dropping_handle_never_enqueues_unlock() {
    let local_hub = Hub::new();
    let handle = local_hub.push_lock(Box::new(|_| {}));
    assert!(!handle.is_locked());
    let commands = local_hub.drain();
    assert_eq!(commands.len(), 1);
    assert!(matches!(commands[0], HubCommand::Lock { .. }));

    drop(handle);
    assert!(local_hub.drain().is_empty(), "dropping SessionLockHandle must never enqueue unlock");
}

#[test]
fn handle_locked_state_tracks_atomic_flag_across_clones() {
    let state = Arc::new(HandleState::default());
    let handle = SessionLockHandle::new(Arc::clone(&state));
    let clone = handle.clone();
    assert!(!handle.is_locked());
    assert!(!clone.is_locked());

    state.set_locked(true);
    assert!(handle.is_locked());
    assert!(clone.is_locked());

    state.set_locked(false);
    assert!(!handle.is_locked());
    assert!(!clone.is_locked());
}

#[test]
fn session_lock_supported_defaults_to_false_without_connected_wayland_display() {
    assert!(!session_lock_supported());
}

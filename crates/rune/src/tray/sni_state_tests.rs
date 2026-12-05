use super::*;

#[test]
fn host_shown_from_state_truth_table() {
    assert!(!host_shown_from_state(false, false));
    assert!(!host_shown_from_state(false, true));
    assert!(!host_shown_from_state(true, false));
    assert!(host_shown_from_state(true, true));
}

#[test]
fn host_state_starts_unknown_and_emits_first_resolution() {
    let mut absent = HostState::default();
    assert_eq!(absent.host_shown(), None);
    assert_eq!(absent.apply(HostInput::WatcherAbsent), Some(false));
    assert_eq!(absent.host_shown(), Some(false));

    let mut no_host = HostState::default();
    assert_eq!(no_host.apply(HostInput::WatcherQueried { host_registered: false }), Some(false));
    assert_eq!(no_host.host_shown(), Some(false));

    let mut with_host = HostState::default();
    assert_eq!(with_host.apply(HostInput::WatcherQueried { host_registered: true }), Some(true));
    assert_eq!(with_host.host_shown(), Some(true));
}

#[test]
fn host_state_deduplicates_and_tracks_watcher_lifecycle() {
    let mut state = HostState::default();

    // GNOME without AppIndicator: None -> Some(false).
    assert_eq!(state.apply(HostInput::WatcherAbsent), Some(false));
    assert_eq!(state.host_shown(), Some(false));
    // Repeated absence emits nothing.
    assert_eq!(state.apply(HostInput::WatcherAbsent), None);

    // Watcher appears with no host yet: stays Some(false) without duplicate event.
    assert_eq!(state.apply(HostInput::WatcherQueried { host_registered: false }), None);
    assert_eq!(state.host_shown(), Some(false));

    // Host registers: Some(false) -> Some(true), emits HostChanged(true).
    assert_eq!(state.apply(HostInput::HostRegistered), Some(true));
    assert_eq!(state.host_shown(), Some(true));

    // Duplicate true -> true transitions emit nothing.
    assert_eq!(state.apply(HostInput::HostRegistered), None);
    assert_eq!(state.apply(HostInput::WatcherQueried { host_registered: true }), None);
    assert_eq!(state.host_shown(), Some(true));

    // Watcher disappears: Some(true) -> Some(false), emits HostChanged(false).
    assert_eq!(state.apply(HostInput::WatcherAbsent), Some(false));
    assert_eq!(state.host_shown(), Some(false));

    // Watcher returns with a host already registered: Some(false) -> Some(true).
    assert_eq!(state.apply(HostInput::WatcherQueried { host_registered: true }), Some(true));
    assert_eq!(state.host_shown(), Some(true));

    // Unregister fallback moves Some(true) -> Some(false) and deduplicates repeats.
    assert_eq!(state.apply(HostInput::HostUnregistered), Some(false));
    assert_eq!(state.apply(HostInput::HostUnregistered), None);
    assert_eq!(state.host_shown(), Some(false));
}

#[test]
fn host_state_handles_watcher_transfer_and_multi_host_unregister() {
    let mut state = HostState::Resolved(true);

    // One of two hosts unregisters, but re-query shows another host is still registered.
    assert_eq!(state.apply(HostInput::WatcherQueried { host_registered: true }), None);
    assert_eq!(state.host_shown(), Some(true));

    // Direct watcher transfer to a new owner with no host drops to false.
    assert_eq!(state.apply(HostInput::WatcherQueried { host_registered: false }), Some(false));
    assert_eq!(state.host_shown(), Some(false));
}

#[test]
fn classify_watcher_owner_change_filters_name_and_emptiness() {
    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    assert_eq!(classify_watcher_owner_change(WATCHER, ":1.42", WATCHER), Some(true));
    assert_eq!(classify_watcher_owner_change(WATCHER, "", WATCHER), Some(false));
    assert_eq!(classify_watcher_owner_change("org.example.Other", ":1.42", WATCHER), None);
    assert_eq!(classify_watcher_owner_change("org.example.Other", "", WATCHER), None);
}

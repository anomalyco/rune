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

fn sample_model(menu: Vec<TrayItem>, menu_on_primary_click: bool) -> SniModel {
    SniModel {
        id: "dev.rune.test".into(),
        title: "Churn".into(),
        tooltip: String::new(),
        icon_name: String::new(),
        pixmaps: vec![(1, 1, vec![255, 1, 2, 3])],
        menu: DbusMenu::new(menu),
        menu_on_primary_click,
        token: None,
        host: HostState::Unknown,
    }
}

#[test]
fn sni_model_set_menu_deduplicates_layout_updated_and_tracks_item_is_menu() {
    let menu = || {
        vec![
            TrayItem::action("open", "Open"),
            TrayItem::Separator,
            TrayItem::action("quit", "Quit"),
        ]
    };
    let mut model = sample_model(menu(), false);
    assert_eq!(model.host.host_shown(), None);
    assert_eq!(model.menu.revision(), 1);

    // Repeating the initial menu emits no LayoutUpdated and keeps revision at 1.
    assert_eq!(model.set_menu(menu()), None);
    assert_eq!(model.menu.revision(), 1);

    // Modifying the menu emits LayoutUpdated and advances revision once.
    let updated = vec![
        TrayItem::action("open", "Open"),
        TrayItem::check("mute", "Mute", true),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit"),
    ];
    assert_eq!(
        model.set_menu(updated.clone()),
        Some(SniSignal::LayoutUpdated { item_is_menu_changed: false })
    );
    assert_eq!(model.menu.revision(), 2);
    assert_eq!(model.set_menu(updated), None);
    assert_eq!(model.menu.revision(), 2);

    // With menu_on_primary_click enabled, ItemIsMenu flips only on empty <-> non-empty changes.
    let mut primary = sample_model(Vec::new(), true);
    assert!(!primary.item_is_menu());
    assert_eq!(primary.set_menu(Vec::new()), None);
    assert_eq!(primary.menu.revision(), 1);

    assert_eq!(
        primary.set_menu(vec![TrayItem::action("quit", "Quit")]),
        Some(SniSignal::LayoutUpdated { item_is_menu_changed: true })
    );
    assert!(primary.item_is_menu());
    assert_eq!(primary.menu.revision(), 2);

    assert_eq!(primary.set_menu(vec![TrayItem::action("quit", "Quit")]), None);
    assert_eq!(primary.menu.revision(), 2);

    assert_eq!(
        primary.set_menu(vec![TrayItem::action("quit", "Exit")]),
        Some(SniSignal::LayoutUpdated { item_is_menu_changed: false })
    );
    assert!(primary.item_is_menu());
    assert_eq!(primary.menu.revision(), 3);

    assert_eq!(
        primary.set_menu(Vec::new()),
        Some(SniSignal::LayoutUpdated { item_is_menu_changed: true })
    );
    assert!(!primary.item_is_menu());
    assert_eq!(primary.menu.revision(), 4);
    assert_eq!(primary.set_menu(Vec::new()), None);
    assert_eq!(primary.menu.revision(), 4);
}

#[test]
fn sni_model_property_setters_skip_signals_when_unchanged() {
    let mut model = sample_model(Vec::new(), false);

    // Tooltip starts empty: empty repeat is a no-op; first "Idle" emits once; repeats skip.
    assert_eq!(model.set_tooltip(String::new()), None);
    assert_eq!(model.set_tooltip("Idle".into()), Some(SniSignal::NewToolTip));
    assert_eq!(model.tooltip, "Idle");
    assert_eq!(model.set_tooltip("Idle".into()), None);
    assert_eq!(model.set_tooltip("Working".into()), Some(SniSignal::NewToolTip));
    assert_eq!(model.tooltip, "Working");
    assert_eq!(model.set_tooltip(String::new()), Some(SniSignal::NewToolTip));
    assert_eq!(model.tooltip, "");
    assert_eq!(model.set_tooltip(String::new()), None);

    // Title deduplicates equal values.
    assert_eq!(model.set_title("Churn".into()), None);
    assert_eq!(model.set_title("42%".into()), Some(SniSignal::NewTitle));
    assert_eq!(model.title, "42%");
    assert_eq!(model.set_title("42%".into()), None);

    // Icon name deduplicates equal values.
    assert_eq!(model.set_icon_name(String::new()), None);
    assert_eq!(model.set_icon_name("app-symbolic".into()), Some(SniSignal::NewIcon));
    assert_eq!(model.icon_name, "app-symbolic");
    assert_eq!(model.set_icon_name("app-symbolic".into()), None);

    // Icon pixmaps deduplicate equal buffers and emit when pixels or scale variants change.
    assert_eq!(model.set_pixmaps(vec![(1, 1, vec![255, 1, 2, 3])]), None);
    assert_eq!(model.set_pixmaps(vec![(1, 1, vec![255, 9, 2, 3])]), Some(SniSignal::NewIcon));
    assert_eq!(model.pixmaps, vec![(1, 1, vec![255, 9, 2, 3])]);
    assert_eq!(model.set_pixmaps(vec![(1, 1, vec![255, 9, 2, 3])]), None);
    assert_eq!(
        model.set_pixmaps(vec![(1, 1, vec![255, 9, 2, 3]), (2, 1, vec![0; 8])]),
        Some(SniSignal::NewIcon)
    );
}

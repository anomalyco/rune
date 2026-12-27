use super::*;
use rune_dbus::EncodeBody;

fn menu() -> DbusMenu {
    DbusMenu::new(vec![
        TrayItem::action("show", "Show"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit").enabled(false),
    ])
}

fn decode_layout_value(val: &Value) -> Layout {
    let [Value::I32(id), props, Value::Array(sig, children)] =
        val.as_struct().expect("layout struct")
    else {
        panic!("unexpected layout value: {val:?}");
    };
    assert_eq!(sig.as_str(), "v");
    let props = VarDict::try_from(props.clone()).expect("layout props vardict");
    (*id, props, children.to_vec())
}

fn decode_shortcut_value(val: &Value) -> Vec<Vec<String>> {
    let (sig, outer) = val.as_array().expect("shortcut array");
    assert_eq!(sig.as_str(), "as");
    outer
        .iter()
        .map(|entry| Vec::<String>::try_from(entry.clone()).expect("shortcut inner strings"))
        .collect()
}

#[test]
fn the_layout_has_the_dbusmenu_shape() {
    assert_eq!(<(u32, Layout) as EncodeBody>::body_signature().as_str(), "u(ia{sv}av)");
    let (id, props, children) = layout(&menu(), ROOT);
    assert_eq!(id, ROOT);
    assert!(props.contains_key("children-display"));
    assert_eq!(children.len(), 3);
}

#[test]
fn items_carry_label_type_and_enabled() {
    let menu = menu();
    let ids: Vec<i32> = menu.ids().collect();
    let show = properties(&menu, ids[0]);
    assert_eq!(show.get("type").and_then(Value::as_str), Some("standard"));
    assert_eq!(show.get("label").and_then(Value::as_str), Some("Show"));
    assert_eq!(show.get("enabled").and_then(Value::as_bool), Some(true));
    let sep = properties(&menu, ids[1]);
    assert_eq!(sep.get("type").and_then(Value::as_str), Some("separator"));
    let quit = properties(&menu, ids[2]);
    assert_eq!(quit.get("type").and_then(Value::as_str), Some("standard"));
    assert_eq!(quit.get("enabled").and_then(Value::as_bool), Some(false));
    assert!(properties(&menu, 9).is_empty());
    let underscored = DbusMenu::new(vec![TrayItem::action("open", "open_file")]);
    let props = properties(&underscored, underscored.ids().next().unwrap());
    assert_eq!(props.get("label").and_then(Value::as_str), Some("open__file"));
}

#[test]
fn menu_updates_preserve_item_ids_and_dispatch_clicks_by_assigned_id() {
    let spec = TraySpec::new("t", "T", super::super::TrayIcon::rgba(1, 1, vec![1, 2, 3, 4]))
        .menu(vec![TrayItem::action("show", "Show"), TrayItem::Separator, TrayItem::action("quit", "Quit")]);
    let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
    let model = Arc::new(Mutex::new(Model {
        id: spec.id, title: spec.title, tooltip: spec.tooltip, icon_name: spec.icon_name,
        pixmaps, menu: DbusMenu::new(spec.menu), menu_on_primary_click: spec.menu_on_primary_click,
        token: None,
        host: HostState::Unknown,
    }));
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let dbus_menu = Menu { model: model.clone(), on_event: Arc::new(move |e| seen.lock().unwrap().push(e)) };

    let before: Vec<i32> = dbus_menu.get_group_properties(Vec::new(), Vec::new()).into_iter().map(|(id, _)| id).collect();
    assert_eq!(before.len(), 3);
    let (show_id, sep_id, quit_id) = (before[0], before[1], before[2]);

    model.lock().unwrap().menu.update(vec![
        TrayItem::action("show", "Show"),
        TrayItem::action("disconnect", "Disconnect"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit"),
    ]);
    let (rev, _) = dbus_menu.get_layout(ROOT, -1, Vec::new());
    assert_eq!(rev, 2);
    let after: Vec<i32> = dbus_menu.get_group_properties(Vec::new(), Vec::new()).into_iter().map(|(id, _)| id).collect();
    assert_eq!(after.len(), 4);
    let disconnect_id = after[1];
    assert_eq!(after[0], show_id);
    assert_eq!(after[2], sep_id);
    assert_eq!(after[3], quit_id);
    assert!(!before.contains(&disconnect_id));

    dbus_menu.clicked(disconnect_id, "clicked");
    dbus_menu.clicked(sep_id, "clicked");
    dbus_menu.clicked(quit_id, "clicked");
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::Menu("disconnect".into()), TrayEvent::Menu("quit".into())]);
}

#[test]
fn the_icon_is_argb_in_network_order() {
    let icon = TrayIcon::rgba(1, 1, vec![1, 2, 3, 4]);
    assert_eq!(pixmaps_from_icon(&icon).unwrap(), vec![(1, 1, vec![4, 1, 2, 3])]);
    assert_eq!(pixmaps_from_icon(&TrayIcon::rgba(0, 0, Vec::new())).unwrap(), Vec::new());
    assert!(matches!(pixmaps_from_icon(&TrayIcon::rgba(u32::MAX, 1, Vec::new())), Err(TrayError::Backend(_))));
}

#[test]
fn multi_scale_icon_publishes_all_non_empty_pixmaps_in_order() {
    let icon = TrayIcon::rgba(1, 1, vec![1, 2, 3, 4])
        .with_rgba(2, 1, vec![10, 20, 30, 40, 50, 60, 70, 80]);
    assert_eq!(
        pixmaps_from_icon(&icon).unwrap(),
        vec![
            (1, 1, vec![4, 1, 2, 3]),
            (2, 1, vec![40, 10, 20, 30, 80, 50, 60, 70]),
        ]
    );
    let overflow = TrayIcon::rgba(1, 1, vec![1, 2, 3, 4]).with_rgba(u32::MAX, 1, Vec::new());
    assert!(matches!(pixmaps_from_icon(&overflow), Err(TrayError::Backend(_))));
}

fn item(icon_name: &str) -> Item {
    let spec = TraySpec::new("t", "T", TrayIcon::rgba(1, 1, vec![1, 2, 3, 4])).icon_name(icon_name);
    let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
    let model = Model { id: spec.id, title: spec.title, tooltip: spec.tooltip, icon_name: spec.icon_name,
        pixmaps, menu: DbusMenu::new(spec.menu), menu_on_primary_click: spec.menu_on_primary_click, token: None, host: HostState::Unknown };
    Item { model: Arc::new(Mutex::new(model)), on_event: Arc::new(|_| {}) }
}

#[test]
fn the_icon_name_is_served_and_empty_until_set() {
    assert_eq!(item("").icon_name(), "");
    assert_eq!(item("my-app-symbolic").icon_name(), "my-app-symbolic");
    assert_eq!(item("my-app-symbolic").icon_pixmap(), vec![(1, 1, vec![4, 1, 2, 3])]);
}

#[test]
fn item_serves_live_icon_icon_name_and_title_updates() {
    let it = item("");
    assert_eq!(it.title(), "T");
    assert_eq!(it.icon_name(), "");
    assert_eq!(it.icon_pixmap(), vec![(1, 1, vec![4, 1, 2, 3])]);

    {
        let mut m = it.model.lock().unwrap();
        m.pixmaps = pixmaps_from_icon(&TrayIcon::rgba(1, 1, vec![10, 20, 30, 255])).unwrap();
        m.icon_name = "alert-symbolic".into();
        m.title = "42%".into();
    }
    assert_eq!(it.icon_pixmap(), vec![(1, 1, vec![255, 10, 20, 30])]);
    assert_eq!(it.icon_name(), "alert-symbolic");
    assert_eq!(it.title(), "42%");

    {
        let mut m = it.model.lock().unwrap();
        m.icon_name.clear();
        m.title.clear();
    }
    assert_eq!(it.icon_name(), "");
    assert_eq!(it.title(), "");
}

#[test]
fn check_items_emit_toggle_properties_and_dispatch_clicks() {
    let spec = TraySpec::new("t", "T", TrayIcon::rgba(1, 1, vec![1, 2, 3, 4])).menu(vec![
        TrayItem::check("hud", "Show_HUD", false),
        TrayItem::check("locked", "Locked", true).enabled(false),
    ]);
    let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
    let model = Arc::new(Mutex::new(Model {
        id: spec.id, title: spec.title, tooltip: spec.tooltip, icon_name: spec.icon_name,
        pixmaps, menu: DbusMenu::new(spec.menu), menu_on_primary_click: spec.menu_on_primary_click,
        token: None,
        host: HostState::Unknown,
    }));
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let dbus_menu = Menu { model: model.clone(), on_event: Arc::new(move |e| seen.lock().unwrap().push(e)) };

    let group = dbus_menu.get_group_properties(Vec::new(), Vec::new());
    assert_eq!(group.len(), 2);
    let (hud_id, hud_props) = &group[0];
    let (locked_id, locked_props) = &group[1];
    assert_eq!(hud_props.get("toggle-type").and_then(Value::as_str), Some("checkmark"));
    assert_eq!(hud_props.get("toggle-state").and_then(Value::as_i32), Some(0));
    assert_eq!(hud_props.get("enabled").and_then(Value::as_bool), Some(true));
    assert_eq!(hud_props.get("label").and_then(Value::as_str), Some("Show__HUD"));
    assert_eq!(locked_props.get("toggle-type").and_then(Value::as_str), Some("checkmark"));
    assert_eq!(locked_props.get("toggle-state").and_then(Value::as_i32), Some(1));
    assert_eq!(locked_props.get("enabled").and_then(Value::as_bool), Some(false));

    dbus_menu.clicked(*hud_id, "clicked");
    dbus_menu.clicked(*locked_id, "clicked");
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::Menu("hud".into())]);

    model.lock().unwrap().menu.update(vec![
        TrayItem::check("hud", "Show_HUD", true),
        TrayItem::check("locked", "Locked", true).enabled(false),
    ]);
    let toggled = dbus_menu.get_property(*hud_id, "toggle-state".into()).unwrap();
    assert_eq!(toggled.as_i32(), Some(1));
}

#[test]
fn about_to_show_emits_menu_opened_and_reports_synchronous_updates() {
    let spec = TraySpec::new("t", "T", TrayIcon::rgba(1, 1, vec![1, 2, 3, 4]))
        .menu(vec![TrayItem::action("stale", "Stale")]);
    let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
    let model = Arc::new(Mutex::new(Model {
        id: spec.id, title: spec.title, tooltip: spec.tooltip, icon_name: spec.icon_name,
        pixmaps, menu: DbusMenu::new(spec.menu), menu_on_primary_click: spec.menu_on_primary_click,
        token: None,
        host: HostState::Unknown,
    }));
    let events = Arc::new(Mutex::new(Vec::new()));
    let next_menu: Arc<Mutex<Option<Vec<TrayItem>>>> = Arc::new(Mutex::new(None));
    let cb_model = model.clone();
    let cb_events = events.clone();
    let cb_next = next_menu.clone();
    let dbus_menu = Menu {
        model: model.clone(),
        on_event: Arc::new(move |ev| {
            cb_events.lock().unwrap().push(ev.clone());
            if ev == TrayEvent::MenuOpened
                && let Some(items) = cb_next.lock().unwrap().clone()
            {
                cb_model.lock().unwrap().menu.update(items);
            }
        }),
    };

    // Non-root ids do not emit MenuOpened and never claim an update.
    assert!(!dbus_menu.about_to_show(1));
    assert_eq!(dbus_menu.about_to_show_group(vec![1, 2]), (Vec::new(), Vec::new()));
    assert!(events.lock().unwrap().is_empty());

    // Root AboutToShow emits MenuOpened and returns false when the menu did not change.
    assert!(!dbus_menu.about_to_show(ROOT));
    assert_eq!(dbus_menu.about_to_show_group(vec![ROOT, 1]), (Vec::new(), Vec::new()));
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::MenuOpened, TrayEvent::MenuOpened]);

    // Synchronous menu update inside MenuOpened makes AboutToShow return true and is
    // immediately visible to GetLayout.
    *next_menu.lock().unwrap() = Some(vec![TrayItem::action("fresh", "Fresh")]);
    assert!(dbus_menu.about_to_show(ROOT));
    let (rev, _) = dbus_menu.get_layout(ROOT, -1, Vec::new());
    assert_eq!(rev, 2);
    let props = dbus_menu.get_group_properties(Vec::new(), Vec::new());
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].1.get("label").and_then(Value::as_str), Some("Fresh"));

    // Writing an equal menu inside MenuOpened keeps the revision and returns false.
    assert!(!dbus_menu.about_to_show(ROOT));
    assert_eq!(dbus_menu.get_layout(ROOT, -1, Vec::new()).0, 2);

    // Duplicate ROOT ids in AboutToShowGroup fire MenuOpened once and report ROOT as updated.
    *next_menu.lock().unwrap() = Some(vec![TrayItem::action("fresher", "Fresher")]);
    let before_count = events.lock().unwrap().len();
    assert_eq!(dbus_menu.about_to_show_group(vec![ROOT, ROOT, 1]), (vec![ROOT], Vec::new()));
    assert_eq!(events.lock().unwrap().len(), before_count + 1);
    assert_eq!(dbus_menu.get_layout(ROOT, -1, Vec::new()).0, 3);

    // Equal update in AboutToShowGroup reports no update.
    assert_eq!(dbus_menu.about_to_show_group(vec![ROOT, ROOT, 1]), (Vec::new(), Vec::new()));
    assert_eq!(dbus_menu.get_layout(ROOT, -1, Vec::new()).0, 3);
}

#[test]
fn about_to_show_catches_panicking_callback() {
    let spec = TraySpec::new("t", "T", TrayIcon::rgba(1, 1, vec![1, 2, 3, 4]));
    let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
    let model = Arc::new(Mutex::new(Model {
        id: spec.id, title: spec.title, tooltip: spec.tooltip, icon_name: spec.icon_name,
        pixmaps, menu: DbusMenu::new(spec.menu), menu_on_primary_click: spec.menu_on_primary_click,
        token: None,
        host: HostState::Unknown,
    }));
    let dbus_menu = Menu {
        model,
        on_event: Arc::new(|_| panic!("boom")),
    };
    assert!(!dbus_menu.about_to_show(ROOT));
}

#[test]
fn remove_all_closes_live_channels_immediately() {
    let stop = Arc::new(StopSignal::new().unwrap());
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).push((id, Arc::clone(&stop)));
    assert!(!stop.is_stopped());
    remove_all();
    assert!(stop.is_stopped(), "remove_all must stop live SNI workers so D-Bus disconnects at once");
}

#[test]
fn item_is_menu_tracks_flag_and_non_empty_menu() {
    let make_item = |flag: bool, menu: Vec<TrayItem>| {
        let spec = TraySpec::new("t", "T", TrayIcon::rgba(1, 1, vec![1, 2, 3, 4]))
            .menu_on_primary_click(flag)
            .menu(menu);
        let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
        let model = Model {
            id: spec.id,
            title: spec.title,
            tooltip: spec.tooltip,
            icon_name: spec.icon_name,
            pixmaps,
            menu: DbusMenu::new(spec.menu),
            menu_on_primary_click: spec.menu_on_primary_click,
            token: None,
            host: HostState::Unknown,
        };
        Item { model: Arc::new(Mutex::new(model)), on_event: Arc::new(|_| {}) }
    };

    // Flag off: always false even with menu items.
    let off = make_item(false, vec![TrayItem::action("quit", "Quit")]);
    assert!(!off.item_is_menu());

    // Flag on with empty menu: false until items are added.
    let on = make_item(true, Vec::new());
    assert!(!on.item_is_menu());

    on.model.lock().unwrap().menu.update(vec![TrayItem::action("quit", "Quit")]);
    assert!(on.item_is_menu());

    on.model.lock().unwrap().menu.update(Vec::new());
    assert!(!on.item_is_menu());
}

#[test]
fn apply_host_input_unlocks_model_before_callback_deduplicates_and_catches_panics() {
    let spec = TraySpec::new("t", "T", TrayIcon::rgba(1, 1, vec![1, 2, 3, 4]));
    let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
    let model = Arc::new(Mutex::new(Model {
        id: spec.id,
        title: spec.title,
        tooltip: spec.tooltip,
        icon_name: spec.icon_name,
        pixmaps,
        menu: DbusMenu::new(spec.menu),
        menu_on_primary_click: spec.menu_on_primary_click,
        token: None,
        host: HostState::Unknown,
    }));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let cb_model = model.clone();
    let cb_seen = seen.clone();
    let on_event: Handler = Arc::new(move |ev| {
        // Reading host_shown inside the HostChanged callback must not deadlock and must see the
        // updated value immediately.
        let current = cb_model.lock().unwrap().host.host_shown();
        cb_seen.lock().unwrap().push((ev, current));
    });

    assert_eq!(model.lock().unwrap().host.host_shown(), None);
    apply_host_input(&model, &on_event, HostInput::WatcherAbsent);
    apply_host_input(&model, &on_event, HostInput::WatcherQueried { host_registered: false });
    apply_host_input(&model, &on_event, HostInput::HostRegistered);
    apply_host_input(&model, &on_event, HostInput::WatcherQueried { host_registered: true });
    apply_host_input(&model, &on_event, HostInput::WatcherAbsent);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (TrayEvent::HostChanged(false), Some(false)),
            (TrayEvent::HostChanged(true), Some(true)),
            (TrayEvent::HostChanged(false), Some(false)),
        ]
    );

    let panicking: Handler = Arc::new(|_| panic!("boom"));
    apply_host_input(&model, &panicking, HostInput::HostRegistered);
    assert_eq!(model.lock().unwrap().host.host_shown(), Some(true));
}

#[test]
fn dbusmenu_wire_layout_encodes_nested_submenus_depth_and_aas_shortcuts() {
    let sc_q: crate::Shortcut =
        crate::Shortcut::parse_on("mod+q", crate::KeyPlatform::Linux).unwrap();
    let sc_p: crate::Shortcut =
        crate::Shortcut::parse_on("mod+shift+p", crate::KeyPlatform::Linux).unwrap();
    let spec = TraySpec::new("t", "T", TrayIcon::rgba(1, 1, vec![1, 2, 3, 4])).menu(vec![
        TrayItem::submenu(
            "Recent",
            vec![
                TrayItem::action("doc1", "Alpha.md"),
                TrayItem::check("pin", "Pin", true).key_equivalent(sc_p),
            ],
        ),
        TrayItem::submenu("Empty", Vec::new()),
        TrayItem::submenu("Locked", vec![TrayItem::action("secret", "Secret")]).enabled(false),
        TrayItem::action("quit", "Quit").key_equivalent(sc_q),
    ]);
    let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
    let model = Arc::new(Mutex::new(Model {
        id: spec.id,
        title: spec.title,
        tooltip: spec.tooltip,
        icon_name: spec.icon_name,
        pixmaps,
        menu: DbusMenu::new(spec.menu),
        menu_on_primary_click: spec.menu_on_primary_click,
        token: None,
        host: HostState::Unknown,
    }));
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let dbus_menu =
        Menu { model: model.clone(), on_event: Arc::new(move |e| seen.lock().unwrap().push(e)) };

    // recursion_depth = 0 returns only the requested node with no children.
    let (_, (root_id, _, zero_children)) = dbus_menu.get_layout(ROOT, 0, Vec::new());
    assert_eq!(root_id, ROOT);
    assert!(zero_children.is_empty());

    // recursion_depth = 1 returns direct children without expanding nested submenus.
    let (_, (_, _, shallow_children)) = dbus_menu.get_layout(ROOT, 1, Vec::new());
    assert_eq!(shallow_children.len(), 4);
    let recent_shallow = decode_layout_value(&shallow_children[0]);
    assert_eq!(
        recent_shallow.1.get("children-display").and_then(Value::as_str),
        Some("submenu")
    );
    assert!(recent_shallow.2.is_empty());

    // Lazy fetch of a specific submenu node expands its children.
    let recent_id = recent_shallow.0;
    let (_, (fetched_id, _, recent_kids)) = dbus_menu.get_layout(recent_id, 1, Vec::new());
    assert_eq!(fetched_id, recent_id);
    assert_eq!(recent_kids.len(), 2);
    let doc1_node = decode_layout_value(&recent_kids[0]);
    let pin_node = decode_layout_value(&recent_kids[1]);
    let pin_shortcut = pin_node.1.get("shortcut").expect("pin shortcut property");
    assert_eq!(pin_shortcut.value_signature().unwrap().as_str(), "aas");
    assert_eq!(
        decode_shortcut_value(pin_shortcut),
        vec![vec!["Control".to_owned(), "Shift".to_owned(), "p".to_owned()]]
    );

    // Full recursive layout (-1) expands all levels and encodes Quit's shortcut as aas.
    let (_, (_, _, full_children)) = dbus_menu.get_layout(ROOT, -1, Vec::new());
    let empty_node = decode_layout_value(&full_children[1]);
    assert_eq!(
        empty_node.1.get("children-display").and_then(Value::as_str),
        Some("submenu")
    );
    assert!(empty_node.2.is_empty());

    let locked_node = decode_layout_value(&full_children[2]);
    let secret_node = decode_layout_value(&locked_node.2[0]);

    let quit_node = decode_layout_value(&full_children[3]);
    let quit_shortcut = quit_node.1.get("shortcut").expect("quit shortcut property");
    assert_eq!(quit_shortcut.value_signature().unwrap().as_str(), "aas");
    assert_eq!(
        decode_shortcut_value(quit_shortcut),
        vec![vec!["Control".to_owned(), "q".to_owned()]]
    );

    // Clicking nested enabled items dispatches; submenu headers & disabled-submenu items do not.
    dbus_menu.clicked(recent_id, "clicked");
    dbus_menu.clicked(doc1_node.0, "clicked");
    dbus_menu.clicked(pin_node.0, "clicked");
    dbus_menu.clicked(secret_node.0, "clicked");
    dbus_menu.clicked(quit_node.0, "clicked");
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            TrayEvent::Menu("doc1".into()),
            TrayEvent::Menu("pin".into()),
            TrayEvent::Menu("quit".into()),
        ]
    );
}

#[test]
fn native_setters_enqueue_commands_only_on_changes() {
    let icon = TrayIcon::rgba(1, 1, vec![1, 2, 3, 255]);
    let menu = || {
        vec![
            TrayItem::action("open", "Open"),
            TrayItem::Separator,
            TrayItem::action("quit", "Quit"),
        ]
    };
    let spec = TraySpec::new("dev.rune.churn", "Churn", icon.clone()).menu(menu());
    let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
    let model = Arc::new(Mutex::new(Model {
        id: spec.id,
        title: spec.title,
        tooltip: spec.tooltip,
        icon_name: spec.icon_name,
        pixmaps,
        menu: DbusMenu::new(spec.menu),
        menu_on_primary_click: spec.menu_on_primary_click,
        token: None,
        host: HostState::Unknown,
    }));
    let (tx, rx) = wake_channel().unwrap();
    let native = Native {
        id: 0,
        model: model.clone(),
        commands: Some(tx),
        stop: None,
        done: std::sync::Mutex::new(None),
        worker: None,
    };

    // Initial no-op updates enqueue nothing and leave revision at 1.
    native.set_menu(menu());
    native.set_tooltip(String::new());
    native.set_title("Churn".into());
    native.set_icon(icon).unwrap();
    native.set_icon_name(String::new());
    assert_eq!(rx.try_recv(), TryRecv::Empty);
    assert_eq!(model.lock().unwrap().menu.revision(), 1);

    // Distinct updates enqueue their matching signals once; repeated calls enqueue nothing.
    native.set_tooltip("Idle".into());
    assert_eq!(rx.try_recv(), TryRecv::Item(Command::NewToolTip));
    native.set_tooltip("Idle".into());
    assert_eq!(rx.try_recv(), TryRecv::Empty);

    native.set_menu(vec![TrayItem::action("quit", "Quit")]);
    assert_eq!(
        rx.try_recv(),
        TryRecv::Item(Command::LayoutUpdated { item_is_menu_changed: false })
    );
    assert_eq!(model.lock().unwrap().menu.revision(), 2);
    native.set_menu(vec![TrayItem::action("quit", "Quit")]);
    assert_eq!(rx.try_recv(), TryRecv::Empty);
    assert_eq!(model.lock().unwrap().menu.revision(), 2);

    native.set_title("Busy".into());
    assert_eq!(rx.try_recv(), TryRecv::Item(Command::NewTitle));
    native.set_title("Busy".into());
    assert_eq!(rx.try_recv(), TryRecv::Empty);

    let alert = TrayIcon::rgba(1, 1, vec![255, 0, 0, 255]);
    native.set_icon(alert.clone()).unwrap();
    assert_eq!(rx.try_recv(), TryRecv::Item(Command::NewIcon));
    native.set_icon(alert).unwrap();
    assert_eq!(rx.try_recv(), TryRecv::Empty);

    native.set_icon_name("alert-symbolic".into());
    assert_eq!(rx.try_recv(), TryRecv::Item(Command::NewIcon));
    native.set_icon_name("alert-symbolic".into());
    assert_eq!(rx.try_recv(), TryRecv::Empty);
}

#[test]
fn menu_click_exposes_and_consumes_xdg_activation_token() {
    let spec = TraySpec::new("t", "T", super::super::TrayIcon::rgba(1, 1, vec![1, 2, 3, 4]))
        .menu(vec![TrayItem::action("open", "Open")]);
    let pixmaps = pixmaps_from_icon(&spec.icon).unwrap();
    let model = Arc::new(Mutex::new(Model {
        id: spec.id, title: spec.title, tooltip: spec.tooltip, icon_name: spec.icon_name,
        pixmaps, menu: DbusMenu::new(spec.menu), menu_on_primary_click: spec.menu_on_primary_click,
        token: None,
        host: HostState::Unknown,
    }));
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let on_event: Handler = Arc::new(move |e| {
        let first = super::super::Tray::take_activation_token();
        let second = super::super::Tray::take_activation_token();
        seen.lock().unwrap().push((e, first, second));
    });
    let item = Item { model: model.clone(), on_event: on_event.clone() };
    let dbus_menu = Menu { model: model.clone(), on_event };
    let open_id = dbus_menu.get_group_properties(Vec::new(), Vec::new())[0].0;

    // Without a token, a menu click receives None.
    dbus_menu.clicked(open_id, "clicked");
    // With a token, the menu click receives it once and a later Activate never gets a stale one.
    item.provide_xdg_activation_token("tok-1".into());
    dbus_menu.clicked(open_id, "clicked");
    assert_eq!(super::super::Tray::take_activation_token(), None);
    item.activate();

    // Even when a callback ignores the token, the menu click still consumes and clears it.
    let ignoring = Menu { model, on_event: Arc::new(|_| {}) };
    item.provide_xdg_activation_token("tok-2".into());
    ignoring.clicked(open_id, "clicked");
    assert_eq!(super::super::Tray::take_activation_token(), None);
    item.activate();

    assert_eq!(
        *events.lock().unwrap(),
        vec![
            (TrayEvent::Menu("open".into()), None, None),
            (TrayEvent::Menu("open".into()), Some("tok-1".into()), None),
            (TrayEvent::Activate { token: None }, None, None),
            (TrayEvent::Activate { token: None }, None, None),
        ]
    );
}
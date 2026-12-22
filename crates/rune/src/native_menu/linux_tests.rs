use std::sync::{Arc, Mutex};

use super::dbusmenu::{
    DBUSMENU_ROOT, DbusMenu, DbusMenuUpdate, DbusMenuValue, MenuSink, WindowMenuModel,
    dispatch_event, dispatch_event_group,
};
use super::{
    ExportState, LinuxEntry, MAX_SUBMENU_DEPTH, REGISTRAR_BUS_NAME, WindowBusStatus,
    classify_registrar_owner_change, format_dbusmenu_label, plan_linux_menu_bar,
};
use crate::native_menu::Description;
use crate::native_menu::plan::find_accelerator;
use crate::{Key, KeyEvent, KeyPlatform, MenuItem, Mods, PhysicalKeyCode, Shortcut};

fn split_items(items: Vec<MenuItem<()>>) -> Vec<Description> {
    let mut actions = Vec::new();
    items.into_iter().map(|i| i.split(&mut actions)).collect()
}

fn linux_shortcut(accel: &str) -> Shortcut {
    Shortcut::parse_on(accel, KeyPlatform::Linux).unwrap()
}

fn find_id_by_label(menu: &DbusMenu, parent: i32, want: &str) -> Option<i32> {
    for &id in menu.children_of(parent) {
        let props = menu.properties(id, &[]);
        if props.iter().any(|(k, v)| *k == "label" && *v == DbusMenuValue::Str(want.into())) {
            return Some(id);
        }
        if let Some(found) = find_id_by_label(menu, id, want) {
            return Some(found);
        }
    }
    None
}

#[test]
fn top_level_ranking_omits_macos_only_locations_and_chains_after() {
    let items = vec![
        MenuItem::about("About App", |_, _| {}).id("about"),
        MenuItem::new("App Item", |_, _| {}).id("app-only"),
        MenuItem::new("Dock Item", |_, _| {}).id("dock-only").dock(),
        MenuItem::new("Guide", |_, _| {}).id("help-guide").menu("Help"),
        MenuItem::new("Minimize", |_, _| {}).id("win-min").menu("Window"),
        MenuItem::new("Tools A", |_, _| {}).id("tools-a").menu("Tools"),
        MenuItem::new("View A", |_, _| {}).id("view-a").menu("View"),
        MenuItem::new("Undo", |_, _| {}).id("edit-undo").menu("Edit"),
        MenuItem::new("Open", |_, _| {}).id("file-open").menu("File"),
        MenuItem::new("Open Recent", |_, _| {})
            .id("file-recent")
            .menu("File")
            .after("file-open"),
        MenuItem::new("Open Workspace", |_, _| {})
            .id("file-ws")
            .menu("File")
            .after("file-open"),
        MenuItem::new("Missing Anchor", |_, _| {})
            .id("file-end")
            .menu("File")
            .after("does-not-exist"),
    ];
    let plan = plan_linux_menu_bar(&split_items(items), None, |name| format!("L:{name}"));
    let names: Vec<&str> = plan.tops.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["File", "Edit", "Tools", "View", "Window", "Help"]);
    assert_eq!(plan.tops[0].label, "L:File");

    let file_ids: Vec<&str> = plan.tops[0]
        .entries
        .iter()
        .filter_map(|e| match e {
            LinuxEntry::Action { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(file_ids, ["file-open", "file-recent", "file-ws", "file-end"]);
}

#[test]
fn dbusmenu_label_escaping_mnemonics_and_cjk_fallback() {
    assert_eq!(format_dbusmenu_label("Save_As", None), "Save__As");
    assert_eq!(format_dbusmenu_label("Copy\0\tPaste", None), "Copy Paste");
    assert_eq!(format_dbusmenu_label("Open & Save", Some('o')), "_Open & Save");
    assert_eq!(format_dbusmenu_label("Save_As", Some('a')), "S_ave__As");
    assert_eq!(format_dbusmenu_label("ファイル", Some('f')), "ファイル(_F)");
    assert_eq!(format_dbusmenu_label("Save", Some('_')), "Save");
    assert_eq!(format_dbusmenu_label("Save", Some('&')), "Save");
    assert_eq!(format_dbusmenu_label("Save", Some(' ')), "Save");

    // First item's `menu_access_key` in a top-level menu wins.
    let items = vec![
        MenuItem::new("New", |_, _| {}).id("new").menu("File").menu_access_key('f'),
        MenuItem::new("Open", |_, _| {}).id("open").menu("File").menu_access_key('i'),
    ];
    let plan = plan_linux_menu_bar(&split_items(items), None, str::to_owned);
    assert_eq!(plan.tops[0].label, "_File");
}

#[test]
fn shortcuts_serialize_for_dbusmenu_and_match_enabled_accelerators_only() {
    let save_sc = linux_shortcut("mod+s");
    let disabled_sc = linux_shortcut("mod+d");
    let nested_disabled_sc = linux_shortcut("mod+k");

    let items = vec![
        MenuItem::new("Save", |_, _| {})
            .id("save")
            .menu("File")
            .key_equivalent(save_sc.clone())
            .keys_first(),
        MenuItem::new("Disabled", |_, _| {})
            .id("disabled")
            .menu("File")
            .key_equivalent(disabled_sc.clone())
            .enabled(false),
        MenuItem::submenu(
            "Disabled Sub",
            [MenuItem::new("Nested", |_, _| {})
                .id("nested")
                .key_equivalent(nested_disabled_sc.clone())],
        )
        .id("sub")
        .menu("File")
        .enabled(false),
    ];

    let plan = plan_linux_menu_bar(&split_items(items), None, str::to_owned);
    let mut menu = DbusMenu::new();
    let _ = menu.update(&plan);
    let save_id = find_id_by_label(&menu, DBUSMENU_ROOT, "Save").unwrap();
    let props = menu.properties(save_id, &[]);
    assert!(props.iter().any(|(k, v)| {
        *k == "shortcut"
            && *v == DbusMenuValue::Shortcut(vec![vec!["Control".into(), "s".into()]])
    }));

    // Disabled submenu propagates `enabled = false` to descendants.
    let nested_id = find_id_by_label(&menu, DBUSMENU_ROOT, "Nested").unwrap();
    assert_eq!(menu.action_id(nested_id), None);
    let nested_props = menu.properties(nested_id, &["enabled".into()]);
    assert_eq!(nested_props, vec![("enabled", DbusMenuValue::Bool(false))]);

    let mods = Mods {
        ctrl: true,
        cmd: !cfg!(any(target_os = "macos", target_os = "ios")),
        ..Mods::default()
    };
    let ev_s = KeyEvent { key: Key::Command('s'), mods };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyS), Some(&ev_s), mods, false),
        Some(("save", true)),
    );
    let ev_d = KeyEvent { key: Key::Command('d'), mods };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyD), Some(&ev_d), mods, false),
        None,
    );
    let ev_k = KeyEvent { key: Key::Command('k'), mods };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyK), Some(&ev_k), mods, false),
        None,
    );
}

#[test]
fn three_way_diff_unchanged_properties_changed_and_layout_updated() {
    let sc = linux_shortcut("mod+s");
    let make_plan = |enabled: bool, checked: Option<bool>, with_sc: bool, extra: bool| {
        let mut save = MenuItem::new("Save", |_, _| {}).id("save").menu("File").enabled(enabled);
        if let Some(c) = checked {
            save = save.checked(c);
        }
        if with_sc {
            save = save.key_equivalent(sc.clone());
        }
        let mut items = vec![save, MenuItem::separator().menu("File")];
        if extra {
            items.push(MenuItem::new("Quit", |_, _| {}).id("quit").menu("File"));
        }
        plan_linux_menu_bar(&split_items(items), None, str::to_owned)
    };

    let mut menu = DbusMenu::new();
    assert_eq!(menu.revision(), 1);
    assert_eq!(menu.update(&plan_linux_menu_bar(&[], None, str::to_owned)), DbusMenuUpdate::Unchanged);
    assert_eq!(menu.revision(), 1);

    let p1 = make_plan(true, Some(false), true, false);
    assert_eq!(
        menu.update(&p1),
        DbusMenuUpdate::LayoutUpdated { revision: 2, parent: DBUSMENU_ROOT }
    );
    let save_id_1 = find_id_by_label(&menu, DBUSMENU_ROOT, "Save").unwrap();

    // Identical update: Unchanged, revision stays 2.
    assert_eq!(menu.update(&p1), DbusMenuUpdate::Unchanged);
    assert_eq!(menu.revision(), 2);

    // Property-only update (checked false -> true, enabled true -> false, shortcut removed):
    // PropertiesChanged, revision stays 2, node ID stays identical.
    let p2 = make_plan(false, Some(true), false, false);
    match menu.update(&p2) {
        DbusMenuUpdate::PropertiesChanged(props) => {
            assert_eq!(menu.revision(), 2);
            assert_eq!(find_id_by_label(&menu, DBUSMENU_ROOT, "Save"), Some(save_id_1));
            assert_eq!(props.updated.len(), 1);
            assert_eq!(props.updated[0].0, save_id_1);
            assert!(props.updated[0].1.contains(&("enabled", DbusMenuValue::Bool(false))));
            assert!(props.updated[0].1.contains(&("toggle-state", DbusMenuValue::Int(1))));
            assert_eq!(props.removed, vec![(save_id_1, vec!["shortcut"])]);
        }
        other => panic!("expected PropertiesChanged, got {other:?}"),
    }

    // Switching checkable (`Check` -> `Action`) changes NodeKind, so it allocates a fresh ID
    // and emits LayoutUpdated (protecting libdbusmenu-qt from stale checkability caches).
    let p3 = make_plan(true, None, false, false);
    assert_eq!(
        menu.update(&p3),
        DbusMenuUpdate::LayoutUpdated { revision: 3, parent: DBUSMENU_ROOT }
    );
    let save_id_2 = find_id_by_label(&menu, DBUSMENU_ROOT, "Save").unwrap();
    assert_ne!(save_id_1, save_id_2);

    // Adding a sibling emits LayoutUpdated and increments revision.
    let p4 = make_plan(true, None, false, true);
    assert_eq!(
        menu.update(&p4),
        DbusMenuUpdate::LayoutUpdated { revision: 4, parent: DBUSMENU_ROOT }
    );
    assert_eq!(find_id_by_label(&menu, DBUSMENU_ROOT, "Save"), Some(save_id_2));
}

#[test]
fn sink_overwritten_even_when_update_is_unchanged() {
    let plan = plan_linux_menu_bar(
        &split_items(vec![MenuItem::new("Open", |_, _| {}).id("open").menu("File")]),
        None,
        str::to_owned,
    );
    let hits = Arc::new(Mutex::new(Vec::<(&'static str, String)>::new()));
    let h1 = hits.clone();
    let sink1: MenuSink = Arc::new(move |id| h1.lock().unwrap().push(("v1", id.to_owned())));
    let h2 = hits.clone();
    let sink2: MenuSink = Arc::new(move |id| h2.lock().unwrap().push(("v2", id.to_owned())));

    let model = Mutex::new(WindowMenuModel::new());
    assert!(matches!(
        model.lock().unwrap().apply(&plan, sink1),
        DbusMenuUpdate::LayoutUpdated { .. }
    ));
    let open_id = find_id_by_label(model.lock().unwrap().menu(), DBUSMENU_ROOT, "Open").unwrap();

    // Pre-order `ids()` lists top-level File menu and its Open child.
    let all_ids: Vec<i32> = model.lock().unwrap().menu().ids().collect();
    assert_eq!(all_ids.len(), 2);
    assert!(all_ids.contains(&open_id));

    // Second apply with identical menu MUST still replace `sink1` with `sink2`.
    assert_eq!(model.lock().unwrap().apply(&plan, sink2), DbusMenuUpdate::Unchanged);
    dispatch_event(&model, open_id, "clicked");
    assert_eq!(*hits.lock().unwrap(), vec![("v2", "open".to_owned())]);

    // Clearing the sink on detach prevents late clicks from firing.
    model.lock().unwrap().clear_sink();
    dispatch_event(&model, open_id, "clicked");
    assert_eq!(hits.lock().unwrap().len(), 1);
}

#[test]
fn event_dispatch_drops_lock_catches_panics_and_filters_disabled_and_unknown() {
    let items = vec![
        MenuItem::new("Run", |_, _| {}).id("run").menu("File"),
        MenuItem::new("Panic", |_, _| {}).id("boom").menu("File"),
        MenuItem::separator().menu("File"),
        MenuItem::submenu("Off", [MenuItem::new("Child", |_, _| {}).id("child")])
            .id("off")
            .menu("File")
            .enabled(false),
    ];
    let plan = plan_linux_menu_bar(&split_items(items), None, str::to_owned);
    let model = Arc::new(Mutex::new(WindowMenuModel::new()));
    let fired = Arc::new(Mutex::new(Vec::<String>::new()));

    let model_for_sink = model.clone();
    let fired_for_sink = fired.clone();
    let sink: MenuSink = Arc::new(move |id| {
        // Re-locking `model` inside the callback proves `dispatch_event` dropped the lock first.
        let _rev = model_for_sink.lock().unwrap().menu().revision();
        if id == "boom" {
            panic!("intentional test panic");
        }
        fired_for_sink.lock().unwrap().push(id.to_owned());
    });

    model.lock().unwrap().apply(&plan, sink);
    let (run_id, boom_id, child_id, file_id) = {
        let guard = model.lock().unwrap();
        let m = guard.menu();
        (
            find_id_by_label(m, DBUSMENU_ROOT, "Run").unwrap(),
            find_id_by_label(m, DBUSMENU_ROOT, "Panic").unwrap(),
            find_id_by_label(m, DBUSMENU_ROOT, "Child").unwrap(),
            find_id_by_label(m, DBUSMENU_ROOT, "File").unwrap(),
        )
    };

    // Non-clicked events and non-action/disabled nodes do not fire.
    dispatch_event(&model, run_id, "hovered");
    dispatch_event(&model, DBUSMENU_ROOT, "clicked");
    dispatch_event(&model, file_id, "clicked");
    dispatch_event(&model, child_id, "clicked");
    assert!(fired.lock().unwrap().is_empty());

    // Panicking callback is caught and does not poison the mutex; subsequent clicks succeed.
    let errors = dispatch_event_group(
        &model,
        &[(9999, "clicked"), (boom_id, "clicked"), (run_id, "clicked")],
    );
    assert_eq!(errors, vec![9999]);
    assert_eq!(*fired.lock().unwrap(), vec!["run".to_owned()]);

    // AboutToShow / AboutToShowGroup contract.
    let guard = model.lock().unwrap();
    assert!(!guard.about_to_show(DBUSMENU_ROOT));
    assert!(!guard.about_to_show(file_id));
    assert_eq!(
        guard.about_to_show_group(&[DBUSMENU_ROOT, file_id, 4242]),
        (Vec::new(), vec![4242])
    );
}

#[test]
fn submenu_nesting_is_bounded_by_max_depth() {
    let mut item = MenuItem::new("DeepLeaf", |_, _| {}).id("deep-leaf");
    for level in 0..(MAX_SUBMENU_DEPTH + 4) {
        item = MenuItem::submenu(format!("Sub{level}"), [item]).id(format!("sub-{level}"));
    }
    let plan = plan_linux_menu_bar(&split_items(vec![item.menu("File")]), None, str::to_owned);
    let mut menu = DbusMenu::new();
    let _ = menu.update(&plan);
    assert_eq!(
        find_id_by_label(&menu, DBUSMENU_ROOT, "DeepLeaf"),
        None,
        "descendants deeper than MAX_SUBMENU_DEPTH must be omitted",
    );
    assert!(plan.accelerators.is_empty());
}

#[test]
fn export_state_truth_table_requires_all_four_conditions() {
    for bits in 0u8..16 {
        let state = ExportState {
            has_menu: (bits & 1) != 0,
            bus_served: (bits & 2) != 0,
            window_announced: (bits & 4) != 0,
            registrar_owned: (bits & 8) != 0,
        };
        assert_eq!(
            state.is_exported(),
            bits == 0b1111,
            "ExportState({state:?}) must be exported iff all 4 conditions hold"
        );
    }

    assert_eq!(classify_registrar_owner_change(REGISTRAR_BUS_NAME, ":1.55"), Some(true));
    assert_eq!(classify_registrar_owner_change(REGISTRAR_BUS_NAME, ""), Some(false));
    assert_eq!(classify_registrar_owner_change("org.other.Service", ":1.55"), None);

    // D-Bus disconnect immediately clears both `served` and `registrar_owned`.
    let status = WindowBusStatus::default();
    assert!(!status.is_served());
    assert!(!status.is_registrar_owned());
    assert!(!status.is_disconnected());
    status.set_served(true);
    status.set_registrar_owned(true);
    assert!(status.is_served());
    assert!(status.is_registrar_owned());
    status.mark_disconnected();
    assert!(status.is_disconnected());
    assert!(!status.is_served());
    assert!(!status.is_registrar_owned());
}

#[test]
fn plan_linux_menu_bar_app_menu_title_places_app_items_at_slot_zero() {
    let items = vec![
        MenuItem::about("About App", |_, _| {}).id("about").menu_access_key('a'),
        MenuItem::new("Settings", |_, _| {})
            .id("settings")
            .key_equivalent(linux_shortcut("ctrl+p")),
        MenuItem::new("Dock Action", |_, _| {}).id("dock").dock(),
        MenuItem::new("Undo", |_, _| {}).id("edit-undo").menu("Edit"),
        MenuItem::new("Open", |_, _| {}).id("file-open").menu("File"),
    ];
    let descriptions = split_items(items);

    // Default None and blank titles omit Location::App unchanged.
    for title in [None, Some(""), Some(" \t\n ")] {
        let plan = plan_linux_menu_bar(&descriptions, title, str::to_owned);
        let names: Vec<&str> = plan.tops.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["File", "Edit"]);
        assert!(plan.accelerators.is_empty());
    }

    // Opt-in title exports Location::App at index 0 ahead of File and Edit in DbusMenu too.
    let plan = plan_linux_menu_bar(&descriptions, Some("App"), str::to_owned);
    let names: Vec<&str> = plan.tops.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["App", "File", "Edit"]);
    assert_eq!(plan.tops[0].label, "_App");
    assert_eq!(plan.accelerators.len(), 1);
    assert_eq!(plan.accelerators[0].id, "settings");

    let mut menu = DbusMenu::new();
    let _ = menu.update(&plan);
    let top_labels: Vec<String> = menu
        .children_of(DBUSMENU_ROOT)
        .iter()
        .filter_map(|&id| {
            menu.properties(id, &[]).into_iter().find_map(|(k, v)| match (k, v) {
                ("label", DbusMenuValue::Str(s)) => Some(s),
                _ => None,
            })
        })
        .collect();
    assert_eq!(top_labels, ["_App", "File", "Edit"]);
    assert!(find_id_by_label(&menu, DBUSMENU_ROOT, "About App").is_some());
    assert!(find_id_by_label(&menu, DBUSMENU_ROOT, "Dock Action").is_none());
}
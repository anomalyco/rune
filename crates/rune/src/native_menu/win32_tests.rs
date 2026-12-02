use crate::{Key, KeyEvent, KeyPlatform, MenuItem, Mods, PhysicalKeyCode, Shortcut};

use super::{
    COMMAND_BASE, COMMAND_MAX, CommandTable, EntryPlan, FLAG_CHECKED, FLAG_GRAYED, FLAG_POPUP,
    FLAG_STRING, action_flags, escape_title, find_accelerator, format_item_label, menu_command_id,
    plan_menu_bar, submenu_flags, top_menu_flags,
};
use crate::native_menu::Description;

fn split_items(items: Vec<MenuItem<()>>) -> Vec<Description> {
    let mut actions = Vec::new();
    items.into_iter().map(|i| i.split(&mut actions)).collect()
}

fn win_shortcut(accel: &str) -> Shortcut {
    Shortcut::parse_on(accel, KeyPlatform::Windows).unwrap()
}

#[test]
fn label_escaping_and_accelerator_hint_formatting() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);

    assert_eq!(escape_title("Save & Close"), "Save && Close");
    assert_eq!(escape_title("Tab\tHere"), "Tab Here");
    assert_eq!(format_item_label("Copy & Paste", None), "Copy && Paste");

    let ctrl_b = win_shortcut("mod+b");
    assert_eq!(
        format_item_label("Toggle Sidebar", Some(&ctrl_b)),
        format!("Toggle Sidebar\t{}", ctrl_b.menu_keycaps().join("+")),
    );
    if !cfg!(target_os = "macos") {
        assert_eq!(format_item_label("Toggle Sidebar", Some(&ctrl_b)), "Toggle Sidebar\tCtrl+B");
        let ctrl_shift_d = win_shortcut("mod+shift+d");
        assert_eq!(format_item_label("Playground", Some(&ctrl_shift_d)), "Playground\tCtrl+Shift+D");
    }
}

#[test]
fn win32_item_and_submenu_flags_encode_enabled_and_checked_state() {
    assert_eq!(action_flags(true, false), FLAG_STRING);
    assert_eq!(action_flags(false, false), FLAG_STRING | FLAG_GRAYED);
    assert_eq!(action_flags(true, true), FLAG_STRING | FLAG_CHECKED);
    assert_eq!(action_flags(false, true), FLAG_STRING | FLAG_GRAYED | FLAG_CHECKED);

    assert_eq!(submenu_flags(true, false), FLAG_STRING | FLAG_POPUP);
    assert_eq!(submenu_flags(false, false), FLAG_STRING | FLAG_POPUP | FLAG_GRAYED);
    assert_eq!(submenu_flags(true, true), FLAG_STRING | FLAG_POPUP | FLAG_CHECKED);
    assert_eq!(submenu_flags(false, true), FLAG_STRING | FLAG_POPUP | FLAG_GRAYED | FLAG_CHECKED);
    assert_eq!(top_menu_flags(), FLAG_STRING | FLAG_POPUP);
}

#[test]
fn command_table_allocates_looks_up_and_refuses_disabled_or_out_of_range_ids() {
    let mut table = CommandTable::default();
    let first = table.alloc("sidebar".into(), true).unwrap();
    let second = table.alloc("inspector".into(), false).unwrap();
    let third = table.alloc("console".into(), true).unwrap();

    assert_eq!(first, COMMAND_BASE);
    assert_eq!(second, COMMAND_BASE + 1);
    assert_eq!(third, COMMAND_BASE + 2);
    assert_eq!(table.len(), 3);

    assert_eq!(table.lookup(first), Some("sidebar"));
    assert_eq!(table.lookup(second), None, "disabled item must not dispatch");
    assert_eq!(table.lookup(third), Some("console"));
    assert_eq!(table.lookup(COMMAND_BASE - 1), None);
    assert_eq!(table.lookup(COMMAND_BASE + 3), None);
    assert_eq!(table.lookup(0), None);
    assert_eq!(table.lookup(COMMAND_MAX), None);

    // WM_COMMAND parsing accepts menu notifications in COMMAND_BASE..=COMMAND_MAX with lparam == 0.
    assert_eq!(menu_command_id(usize::from(first), 0), Some(first));
    assert_eq!(menu_command_id(usize::from(COMMAND_MAX), 0), Some(COMMAND_MAX));
    assert_eq!(menu_command_id(usize::from(first), 1), None, "child control HWND in lparam");
    assert_eq!(menu_command_id((1 << 16) | usize::from(first), 0), None, "non-menu notify code");
    assert_eq!(menu_command_id(1, 0), None, "below COMMAND_BASE");
    assert_eq!(menu_command_id(usize::from(COMMAND_MAX) + 1, 0), None, "above COMMAND_MAX");
}

#[test]
fn plan_groups_orders_anchors_and_propagates_disabled_submenus() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);

    let items = vec![
        // macOS-only locations are omitted from the Win32 menu bar.
        MenuItem::about("About App", |_, _| {}).id("about"),
        MenuItem::new("Preferences", |_, _| {}).id("prefs"),
        MenuItem::new("Dock Action", |_, _| {}).id("dock").dock(),
        // Named menus given out of standard order: Help, View, Tools, File, Edit, Window.
        MenuItem::new("Docs", |_, _| {}).id("docs").menu("Help"),
        MenuItem::new("Sidebar", |_, _| {})
            .id("sidebar")
            .menu("View")
            .checked(true)
            .key_equivalent(win_shortcut("mod+b")),
        MenuItem::separator().menu("View"),
        MenuItem::new("After Sidebar 1", |_, _| {})
            .id("after-1")
            .menu("View")
            .after("sidebar"),
        MenuItem::new("After Sidebar 2", |_, _| {})
            .id("after-2")
            .menu("View")
            .after("sidebar"),
        MenuItem::new("Unknown Anchor", |_, _| {})
            .id("unknown-anchor")
            .menu("View")
            .after("paste:"),
        MenuItem::submenu(
            "Disabled Group",
            [MenuItem::new("Blocked Leaf", |_, _| {})
                .id("blocked")
                .key_equivalent(win_shortcut("mod+k"))],
        )
        .id("disabled-group")
        .enabled(false)
        .menu("View"),
        MenuItem::new("Run Script", |_, _| {}).id("run").menu("Tools"),
        MenuItem::new("New", |_, _| {}).id("new").menu("File"),
        MenuItem::new("Copy", |_, _| {}).id("copy").menu("Edit"),
        MenuItem::new("Minimize", |_, _| {}).id("min").menu("Window"),
    ];
    let descriptions = split_items(items);
    let plan = plan_menu_bar(&descriptions, |name| {
        if name == "View" { "Ansicht & Layout".into() } else { name.into() }
    });

    let top_names: Vec<&str> = plan.tops.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(top_names, ["File", "Edit", "View", "Tools", "Window", "Help"]);
    let view = &plan.tops[2];
    assert_eq!(view.title, "Ansicht && Layout");

    // Chained `after("sidebar")` items follow Sidebar in order, before the separator; unknown
    // anchor appends at the end (before the disabled submenu which came after it).
    assert_eq!(view.entries.len(), 6);
    let EntryPlan::Action { command_id: sidebar_cmd, flags: sidebar_flags, .. } = &view.entries[0] else {
        panic!("expected Sidebar action");
    };
    assert_eq!(*sidebar_flags, action_flags(true, true));
    assert_eq!(plan.commands.lookup(*sidebar_cmd), Some("sidebar"));

    let EntryPlan::Action { command_id: after1_cmd, .. } = &view.entries[1] else { panic!() };
    let EntryPlan::Action { command_id: after2_cmd, .. } = &view.entries[2] else { panic!() };
    assert_eq!(plan.commands.lookup(*after1_cmd), Some("after-1"));
    assert_eq!(plan.commands.lookup(*after2_cmd), Some("after-2"));
    assert_eq!(view.entries[3], EntryPlan::Separator);
    let EntryPlan::Action { command_id: unknown_cmd, .. } = &view.entries[4] else { panic!() };
    assert_eq!(plan.commands.lookup(*unknown_cmd), Some("unknown-anchor"));

    // Disabled submenu grays itself and its child, suppresses child lookup and accelerator.
    let EntryPlan::Submenu { flags: sub_flags, children, .. } = &view.entries[5] else { panic!() };
    assert_eq!(*sub_flags, submenu_flags(false, false));
    let EntryPlan::Action { command_id: blocked_cmd, flags: blocked_flags, .. } = &children[0] else {
        panic!()
    };
    assert_eq!(*blocked_flags, action_flags(false, false));
    assert_eq!(plan.commands.lookup(*blocked_cmd), None);
    assert_eq!(plan.accelerators.len(), 1);
    assert_eq!(plan.accelerators[0].id, "sidebar");

    // A snapshot with only App/Dock items produces an empty bar plan so no bar attaches.
    let mac_only = split_items(vec![
        MenuItem::about("About", |_, _| {}),
        MenuItem::new("Dock", |_, _| {}).dock(),
    ]);
    let empty_plan = plan_menu_bar(&mac_only, str::to_owned);
    assert!(empty_plan.tops.is_empty());
    assert_eq!(empty_plan.commands.len(), 0);
}

#[test]
fn accelerator_matching_respects_keys_first_enabled_and_layouts() {
    let items = vec![
        MenuItem::new("Sidebar", |_, _| {})
            .id("sidebar")
            .menu("View")
            .key_equivalent(win_shortcut("ctrl+b")),
        MenuItem::new("Inspector", |_, _| {})
            .id("inspector")
            .menu("View")
            .key_equivalent(win_shortcut("ctrl+shift+i"))
            .keys_first(),
        MenuItem::new("Reload", |_, _| {})
            .id("reload")
            .menu("View")
            .key_equivalent(win_shortcut("f5")),
        MenuItem::new("Zoom In", |_, _| {})
            .id("zoom-in")
            .menu("View")
            .key_equivalent(win_shortcut("ctrl+=")),
        MenuItem::new("Disabled", |_, _| {})
            .id("disabled")
            .menu("View")
            .enabled(false)
            .key_equivalent(win_shortcut("ctrl+d")),
    ];
    let plan = plan_menu_bar(&split_items(items), str::to_owned);

    let ctrl = Mods { ctrl: true, cmd: !cfg!(target_os = "macos"), ..Mods::default() };
    let ctrl_shift = Mods { shift: true, ..ctrl };

    // Logical letter match works even when physical key differs (e.g. Dvorak Ctrl+B).
    let logical_b = KeyEvent { key: Key::Command('b'), mods: ctrl };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyN), Some(&logical_b), ctrl),
        Some(("sidebar", false)),
    );
    // Physical KeyB typing 'x' on Dvorak must NOT falsely fire Ctrl+B.
    let logical_x = KeyEvent { key: Key::Command('x'), mods: ctrl };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyB), Some(&logical_x), ctrl),
        None,
    );
    // keys_first propagates cleanly.
    let logical_i = KeyEvent { key: Key::Command('i'), mods: ctrl_shift };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyI), Some(&logical_i), ctrl_shift),
        Some(("inspector", true)),
    );
    // Non-letter keys (F5, Ctrl+=) match by physical key + modifiers.
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::F5), None, Mods::default()),
        Some(("reload", false)),
    );
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::Equal), None, ctrl),
        Some(("zoom-in", false)),
    );
    // Disabled item never matches.
    let logical_d = KeyEvent { key: Key::Command('d'), mods: ctrl };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyD), Some(&logical_d), ctrl),
        None,
    );
}

#[cfg(target_os = "windows")]
#[test]
#[allow(unsafe_code)]
fn win32_hmenu_tree_builds_popups_labels_flags_and_command_ids() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuItemID, GetMenuState, GetMenuStringW, GetSubMenu, MF_BYPOSITION,
        MF_CHECKED, MF_GRAYED, MF_SEPARATOR,
    };

    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);

    let items = vec![
        MenuItem::new("Toggle Sidebar", |_, _| {})
            .id("sidebar")
            .menu("View")
            .checked(true)
            .key_equivalent("mod+b".parse().unwrap()),
        MenuItem::separator().menu("View"),
        MenuItem::submenu(
            "Panes",
            [
                MenuItem::new("Inspector", |_, _| {}).id("inspector"),
                MenuItem::new("Locked", |_, _| {}).id("locked").enabled(false),
            ],
        )
        .menu("View"),
    ];
    let plan = plan_menu_bar(&split_items(items), |name| crate::labels::label(crate::Label::Menu(name)));
    // SAFETY: builds a Win32 menu bar on this thread and inspects it with standard read-only APIs;
    // `OwnedMenu` destroys the entire tree on drop without creating any window.
    unsafe {
        let bar = super::imp::build_bar(&plan).unwrap().expect("non-empty bar");
        assert_eq!(GetMenuItemCount(bar.0), 1);

        let mut buf = [0u16; 128];
        let len = GetMenuStringW(bar.0, 0, buf.as_mut_ptr(), buf.len() as i32, MF_BYPOSITION);
        assert_eq!(String::from_utf16_lossy(&buf[..len as usize]), "View");

        let view = GetSubMenu(bar.0, 0);
        assert!(!view.is_null());
        assert_eq!(GetMenuItemCount(view), 3);

        // Item 0: Toggle Sidebar (checked, with Ctrl+B accelerator hint).
        let len = GetMenuStringW(view, 0, buf.as_mut_ptr(), buf.len() as i32, MF_BYPOSITION);
        assert_eq!(String::from_utf16_lossy(&buf[..len as usize]), "Toggle Sidebar\tCtrl+B");
        let state = GetMenuState(view, 0, MF_BYPOSITION);
        assert_ne!(state & MF_CHECKED, 0);
        assert_eq!(state & MF_GRAYED, 0);
        let cmd_id = GetMenuItemID(view, 0) as u16;
        assert_eq!(plan.commands.lookup(cmd_id), Some("sidebar"));

        // Item 1: Separator.
        let sep_state = GetMenuState(view, 1, MF_BYPOSITION);
        assert_ne!(sep_state & MF_SEPARATOR, 0);

        // Item 2: Nested submenu "Panes" with Inspector (enabled) and Locked (grayed).
        let panes = GetSubMenu(view, 2);
        assert!(!panes.is_null());
        assert_eq!(GetMenuItemCount(panes), 2);
        let inspector_id = GetMenuItemID(panes, 0) as u16;
        let locked_id = GetMenuItemID(panes, 1) as u16;
        assert_eq!(plan.commands.lookup(inspector_id), Some("inspector"));
        assert_eq!(plan.commands.lookup(locked_id), None);
        assert_ne!(GetMenuState(panes, 1, MF_BYPOSITION) & MF_GRAYED, 0);
    }
}

#[cfg(target_os = "windows")]
#[test]
fn windows_menu_guard_accepts_set_menu_without_unsupported_error() {
    use crate::{App, AppSpec, el};
    let app = App::new(AppSpec::new("WinMenu", (200.0, 100.0), Vec::<u32>::new, |_, _| el()))
        .menu_item(MenuItem::new("Sidebar", |s: &mut Vec<u32>, _| s.push(1)).id("sidebar").menu("View"));
    let _guard = crate::native_menu::MenuGuard::attach(&app.shared, false);
    assert!(app.handle().take_menu_errors().is_empty());
    app.handle()
        .set_menu([MenuItem::new("Inspector", |s: &mut Vec<u32>, _| s.push(2))
            .id("inspector")
            .menu("View")
            .checked(true)])
        .unwrap();
    assert!(app.handle().take_menu_errors().is_empty());
}

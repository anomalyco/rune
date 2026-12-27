use crate::{Key, KeyEvent, KeyPlatform, MenuItem, Mods, PhysicalKeyCode, Shortcut};

use super::{
    COMMAND_BASE, COMMAND_MAX, CommandTable, EntryPlan, FLAG_CHECKED, FLAG_GRAYED, FLAG_POPUP,
    FLAG_STRING, MAX_SUBMENU_DEPTH, action_flags, escape_title, find_accelerator, format_item_label,
    menu_command_id, plan_menu_bar, plan_menu_bar_from, submenu_flags, top_menu_flags,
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
    let plan = plan_menu_bar(&descriptions, None, |name| {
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
    let empty_plan = plan_menu_bar(&mac_only, None, str::to_owned);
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
    let plan = plan_menu_bar(&split_items(items), None, str::to_owned);

    let ctrl = Mods { ctrl: true, cmd: !cfg!(target_os = "macos"), ..Mods::default() };
    let ctrl_shift = Mods { shift: true, ..ctrl };

    // Logical letter match works even when physical key differs (e.g. Dvorak Ctrl+B).
    let logical_b = KeyEvent { key: Key::Command('b'), mods: ctrl };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyN), Some(&logical_b), ctrl, false),
        Some(("sidebar", false)),
    );
    // Physical KeyB typing 'x' on Dvorak must NOT falsely fire Ctrl+B.
    let logical_x = KeyEvent { key: Key::Command('x'), mods: ctrl };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyB), Some(&logical_x), ctrl, false),
        None,
    );
    // keys_first propagates cleanly.
    let logical_i = KeyEvent { key: Key::Command('i'), mods: ctrl_shift };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyI), Some(&logical_i), ctrl_shift, false),
        Some(("inspector", true)),
    );
    // Non-letter keys (F5, Ctrl+=) match by physical key + modifiers.
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::F5), None, Mods::default(), false),
        Some(("reload", false)),
    );
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::Equal), None, ctrl, false),
        Some(("zoom-in", false)),
    );
    // Disabled item never matches.
    let logical_d = KeyEvent { key: Key::Command('d'), mods: ctrl };
    assert_eq!(
        find_accelerator(&plan.accelerators, Some(PhysicalKeyCode::KeyD), Some(&logical_d), ctrl, false),
        None,
    );
}

#[cfg(target_os = "windows")]
#[test]
#[allow(unsafe_code)]
fn win32_hmenu_tree_builds_popups_labels_flags_and_command_ids() {
    use rune_win32::Win32::UI::WindowsAndMessaging::{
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
    let plan = plan_menu_bar(&split_items(items), None, |name| crate::labels::label(crate::Label::Menu(name)));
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

#[test]
fn access_key_formatting_preserves_literal_ampersands_and_handles_missing_and_unicode() {
    use super::{format_item_label_with_access_key, format_title_with_access_key};

    assert_eq!(format_title_with_access_key("File", Some('f')), "&File");
    assert_eq!(format_title_with_access_key("File", Some('F')), "&File");
    assert_eq!(format_title_with_access_key("Save As", Some('a')), "S&ave As");
    assert_eq!(format_title_with_access_key("Save & Close", None), "Save && Close");
    assert_eq!(format_title_with_access_key("Save & Close", Some('c')), "Save && &Close");
    assert_eq!(format_title_with_access_key("Save & Close", Some('s')), "&Save && Close");
    assert_eq!(format_title_with_access_key("Tab\tHere", Some('h')), "Tab &Here");
    assert_eq!(format_title_with_access_key("ファイル", Some('f')), "ファイル(&F)");
    assert_eq!(format_title_with_access_key("ファイル(F)", Some('f')), "ファイル(&F)");
    assert_eq!(format_title_with_access_key("Öffnen", Some('ö')), "&Öffnen");

    // Control characters, whitespace, and '&' are ignored, leaving literal escaping intact.
    for invalid in [' ', '\t', '\n', '\0', '&'] {
        assert_eq!(format_title_with_access_key("Save & Close", Some(invalid)), "Save && Close");
    }

    let ctrl_s = win_shortcut("mod+s");
    assert_eq!(
        format_item_label_with_access_key("Save & Close", Some('c'), Some(&ctrl_s)),
        format!("Save && &Close\t{}", ctrl_s.menu_keycaps().join("+")),
    );
}

#[test]
fn plan_menu_bar_applies_top_level_item_and_submenu_access_keys() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);

    let items = vec![
        MenuItem::new("New", |_, _| {})
            .access_key('n')
            .menu("File")
            .menu_access_key('f'),
        MenuItem::new("Save & Close", |_, _| {})
            .access_key('c')
            .menu("File")
            // Second top-level access key in the same menu does not override the first.
            .menu_access_key('x'),
        MenuItem::submenu(
            "Export",
            [MenuItem::new("PDF", |_, _| {}).access_key('p')],
        )
        .access_key('e')
        .menu("File"),
        // Menu without menu_access_key keeps literal escaping.
        MenuItem::new("Copy & Paste", |_, _| {}).menu("Edit & More"),
    ];
    let plan = plan_menu_bar(&split_items(items), None, |name| name.to_owned());
    assert_eq!(plan.tops.len(), 2);
    assert_eq!(plan.tops[0].title, "&File");
    assert!(matches!(&plan.tops[0].entries[0], EntryPlan::Action { label, .. } if label == "&New"));
    assert!(matches!(&plan.tops[0].entries[1], EntryPlan::Action { label, .. } if label == "Save && &Close"));
    assert!(matches!(
        &plan.tops[0].entries[2],
        EntryPlan::Submenu { label, children, .. }
            if label == "&Export"
                && matches!(&children[0], EntryPlan::Action { label, .. } if label == "&PDF")
    ));
    assert_eq!(plan.tops[1].title, "Edit && More");
    assert!(matches!(&plan.tops[1].entries[0], EntryPlan::Action { label, .. } if label == "Copy && Paste"));

    // Default PopupItem / PopupMenu access_key builders remain strictly additive.
    let plain = crate::PopupItem::new("save", "Save & Close");
    assert_eq!(plain.access_key_char(), None);
    let keyed = plain.clone().access_key('c');
    assert_eq!(keyed.access_key_char(), Some('c'));
    assert_eq!(keyed.title(), "Save & Close");
    assert_eq!(keyed.id(), "save");
    assert_eq!(crate::PopupItem::new("bad", "Bad").access_key('&').access_key_char(), None);
    let sub = crate::PopupMenu::new().access_key('m');
    assert_eq!(sub.access_key_char(), Some('m'));
}

#[cfg(target_os = "windows")]
#[test]
#[allow(unsafe_code)]
fn windows_has_native_menubar_tracks_actual_attached_hmenu() {
    use crate::{App, AppSpec, el};
    use rune_win32::Win32::Foundation::HWND;
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GetMenu, IsWindowVisible, SetMenu, WS_OVERLAPPEDWINDOW,
    };
    use winit::platform::windows::create_standalone_hwnd;

    struct HiddenWindow(HWND);
    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: destroys the hidden test window created on this thread.
                unsafe { DestroyWindow(self.0) };
            }
        }
    }

    let hwnd = create_standalone_hwnd(WS_OVERLAPPEDWINDOW, 0, [0, 0, 200, 100], false)
        .expect("create_standalone_hwnd failed") as HWND;
    // SAFETY: `hwnd` is a live window just created on this thread.
    assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
    let win = HiddenWindow(hwnd);

    let app = App::new(AppSpec::new("WinMenubarCheck", (200.0, 100.0), || (), |_, _| el()));
    let handle = app.handle();
    let mut guard = crate::native_menu::MenuGuard::attach(&app.shared, false);

    // Unattached (e.g. custom-titlebar or borderless window): no native menu bar.
    assert!(!guard.has_native_menubar());

    // Controller attached, but no top-level Win32 menus yet: still no attached HMENU.
    guard.attach_hwnd(win.0);
    assert!(!guard.has_native_menubar(), "controller presence alone must not report a native menubar");
    // SAFETY: read-only query on the live test window.
    assert!(unsafe { GetMenu(win.0) }.is_null());

    // Without `app_menu_title`, App/Dock entries produce an empty Win32 plan: no attached HMENU.
    handle.set_menu([MenuItem::new("About", |_, _| {})]).unwrap();
    guard.drain();
    assert!(!guard.has_native_menubar());

    // Opting in via `set_app_menu_title` attaches a live slot-0 HMENU; blank clears it again.
    handle.set_app_menu_title(Some("MyApp".into()));
    guard.drain();
    assert!(guard.has_native_menubar());
    handle.set_app_menu_title(Some("   ".into()));
    guard.drain();
    assert!(!guard.has_native_menubar());

    // Installing a named top-level menu attaches a live HMENU.
    handle.set_menu([MenuItem::new("Open", |_, _| {}).id("open").menu("File")]).unwrap();
    guard.drain();
    assert!(guard.has_native_menubar());
    // SAFETY: read-only query on the live test window.
    assert!(!unsafe { GetMenu(win.0) }.is_null());

    // Clearing all menus removes the HMENU even though the controller remains subclassed.
    handle.set_menu(Vec::<MenuItem<()>>::new()).unwrap();
    guard.drain();
    assert!(!guard.has_native_menubar());
    // SAFETY: read-only query on the live test window.
    assert!(unsafe { GetMenu(win.0) }.is_null());

    // Externally stripping the window menu (e.g. custom chrome) flips has_native_menubar false.
    handle.set_menu([MenuItem::new("Save", |_, _| {}).id("save").menu("File")]).unwrap();
    guard.drain();
    assert!(guard.has_native_menubar());
    // SAFETY: detaches the HMENU from the hidden test window; `guard` still owns cleanup on Drop.
    assert_ne!(unsafe { SetMenu(win.0, std::ptr::null_mut()) }, 0);
    assert!(!guard.has_native_menubar());

    // Detaching the window controller (custom-titlebar / borderless / teardown) clears everything.
    handle.set_menu([MenuItem::new("Close", |_, _| {}).id("close").menu("File")]).unwrap();
    guard.drain();
    assert!(guard.has_native_menubar());
    guard.detach_window();
    assert!(!guard.has_native_menubar());
    // SAFETY: read-only query on the live test window.
    assert!(unsafe { GetMenu(win.0) }.is_null());

    drop(guard);
    drop(win);
}

#[test]
fn plan_menu_bar_app_menu_title_places_app_items_at_slot_zero() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);

    let items = vec![
        MenuItem::about("About App", |_, _| {}).id("about").menu_access_key('a'),
        MenuItem::new("Settings", |_, _| {})
            .id("settings")
            .key_equivalent(win_shortcut("ctrl+p")),
        MenuItem::new("Dock Action", |_, _| {}).id("dock").dock(),
        MenuItem::new("Undo", |_, _| {}).id("edit-undo").menu("Edit"),
        MenuItem::new("Open", |_, _| {}).id("file-open").menu("File"),
    ];
    let descriptions = split_items(items);

    // Default None and empty/whitespace titles omit Location::App unchanged.
    for title in [None, Some(""), Some("  \t ")] {
        let plan = plan_menu_bar(&descriptions, title, str::to_owned);
        let names: Vec<&str> = plan.tops.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["File", "Edit"]);
        assert!(plan.accelerators.is_empty());
    }

    // Opt-in title places Location::App at index 0 ahead of File and Edit, keeping shortcuts and
    // access keys while still omitting Location::Dock.
    let plan = plan_menu_bar(&descriptions, Some("App"), str::to_owned);
    let names: Vec<&str> = plan.tops.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["App", "File", "Edit"]);
    assert_eq!(plan.tops[0].title, "&App");
    assert_eq!(plan.tops[0].entries.len(), 2);
    assert!(matches!(&plan.tops[0].entries[0], EntryPlan::Action { label, .. } if label == "About App"));
    assert_eq!(plan.accelerators.len(), 1);
    assert_eq!(plan.accelerators[0].id, "settings");
}

#[test]
fn submenu_nesting_is_bounded_by_max_depth() {
    let mut item = MenuItem::new("DeepLeaf", |_, _| {})
        .id("deep-leaf")
        .key_equivalent(win_shortcut("ctrl+d"));
    for level in 0..(MAX_SUBMENU_DEPTH + 4) {
        item = MenuItem::submenu(format!("Sub{level}"), [item]).id(format!("sub-{level}"));
    }
    let plan = plan_menu_bar(&split_items(vec![item.menu("File")]), None, str::to_owned);
    assert!(plan.accelerators.is_empty(), "descendants deeper than MAX_SUBMENU_DEPTH must be omitted");
    assert_eq!(plan.commands.lookup(1), None);
}
#[test]
fn command_table_rotates_and_wraps_without_colliding_with_previous_bar() {
    let before = split_items(vec![
        MenuItem::new("Close", |_, _| {}).id("close").menu("File"),
        MenuItem::new("Undo", |_, _| {}).id("undo").menu("Edit"),
        MenuItem::new("Redo", |_, _| {}).id("redo").menu("Edit"),
    ]);
    let after = split_items(vec![
        MenuItem::new("Reopen", |_, _| {}).id("reopen").menu("File"),
        MenuItem::new("Close", |_, _| {}).id("close").menu("File"),
        MenuItem::new("Undo", |_, _| {}).id("undo").menu("Edit"),
        MenuItem::new("Redo", |_, _| {}).id("redo").menu("Edit"),
    ]);

    let first = plan_menu_bar(&before, None, str::to_owned);
    let second = plan_menu_bar_from(&after, None, first.commands.next_start(), str::to_owned);

    // Old Redo id resolves to Redo in the previous table and never maps to Undo in the new table.
    let old_redo_id = COMMAND_BASE + 2;
    assert_eq!(first.commands.lookup(old_redo_id), Some("redo"));
    assert_eq!(second.commands.lookup(old_redo_id), None);
    assert!(second.commands.has_enabled("redo"));
    assert!(!second.commands.has_enabled("missing"));
    assert_eq!(second.commands.lookup(COMMAND_BASE + 3), Some("reopen"));
    assert_eq!(second.commands.lookup(COMMAND_BASE + 6), Some("redo"));

    // Wrapping past COMMAND_MAX returns cleanly to COMMAND_BASE and rejects out-of-range ids.
    let mut wrapped = CommandTable::with_start(COMMAND_MAX - COMMAND_BASE);
    let last = wrapped.alloc("last".into(), true);
    let first_wrapped = wrapped.alloc("wrapped".into(), true);
    let disabled = wrapped.alloc("disabled".into(), false);
    assert_eq!(last, Some(COMMAND_MAX));
    assert_eq!(first_wrapped, Some(COMMAND_BASE));
    assert_eq!(disabled, Some(COMMAND_BASE + 1));
    assert_eq!(wrapped.lookup(COMMAND_MAX), Some("last"));
    assert_eq!(wrapped.lookup(COMMAND_BASE), Some("wrapped"));
    assert_eq!(wrapped.lookup(COMMAND_BASE + 1), None);
    assert_eq!(wrapped.lookup(COMMAND_BASE + 2), None);
    assert_eq!(wrapped.lookup(COMMAND_BASE - 1), None);
    assert_eq!(wrapped.lookup(COMMAND_MAX + 1), None);
    assert!(!wrapped.has_enabled("disabled"));
    assert_eq!(wrapped.next_start(), 2);
}

#[test]
fn shortcut_hint_overrides_display_without_registering_accelerator() {
    use super::format_item_label_with_hint;

    let ctrl_s = win_shortcut("mod+s");
    assert_eq!(
        format_item_label_with_hint("Palette", Some('p'), None, Some("Ctrl+Shift+P / F1")),
        "&Palette\tCtrl+Shift+P / F1",
    );
    assert_eq!(
        format_item_label_with_hint("Save", None, Some(&ctrl_s), Some("Ctrl+S & F2\tAlt")),
        "Save\tCtrl+S && F2 Alt",
    );
    assert_eq!(
        format_item_label_with_hint("Save", None, Some(&ctrl_s), Some("")),
        format!("Save\t{}", ctrl_s.menu_keycaps().join("+")),
    );

    let item: MenuItem<()> = MenuItem::new("Palette", |_, _| {})
        .menu("View")
        .shortcut_hint("Ctrl+Shift+P / F1");
    assert_eq!(item.shortcut_hint_text(), Some("Ctrl+Shift+P / F1"));
    assert_eq!(item.key_equivalent_shortcut(), None);
    assert_eq!(item.clone().shortcut_hint("").shortcut_hint_text(), None);

    let plan = plan_menu_bar(&split_items(vec![item]), None, str::to_owned);
    assert!(plan.accelerators.is_empty(), "display-only shortcut_hint must not register accelerators");
}

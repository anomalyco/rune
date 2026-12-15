use rune::{
    Cx, El, Env, Key, KeyEvent, MenuItem as NativeMenuItem, Mods, Runtime, Shortcut, TextEdit,
    TextStyle, col, text_input,
};

use super::{Menubar, MenubarState, native_menu_bar};
use crate::{Button, Kit, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
}

fn live_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element `{key}`"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    settle(rt);
}

fn mod_event(c: char) -> KeyEvent {
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    KeyEvent {
        key: Key::Command(c),
        mods: Mods { shift: false, cmd: true, alt: false, ctrl: !mac, logo: mac },
    }
}

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &serde_json::Value, state: &str) -> bool {
    node.get("states")
        .and_then(|s| s.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(state)))
}

struct DemoApp {
    menubar: MenubarState,
    editor: TextEdit,
    wrap: bool,
    minimap: bool,
    save_enabled: bool,
    consume_keys_first: bool,
    modal_open: bool,
    use_native_helper: bool,
    explicit_app_title: Option<&'static str>,
    actions: Vec<String>,
}

impl Default for DemoApp {
    fn default() -> Self {
        Self {
            menubar: MenubarState::new(),
            editor: TextEdit::new("hello"),
            wrap: true,
            minimap: false,
            save_enabled: true,
            consume_keys_first: false,
            modal_open: false,
            use_native_helper: false,
            explicit_app_title: None,
            actions: Vec::new(),
        }
    }
}

fn build_app_menu(s: &DemoApp) -> Vec<NativeMenuItem<DemoApp>> {
    let sc_new: Shortcut = "mod+n".parse().unwrap();
    let sc_save: Shortcut = "mod+s".parse().unwrap();
    let sc_print: Shortcut = "mod+p".parse().unwrap();
    let sc_legacy: Shortcut = "mod+l".parse().unwrap();
    let sc_undo: Shortcut = "mod+k".parse().unwrap();

    vec![
        // macOS-only App & Dock entries must be omitted from the in-window bar.
        NativeMenuItem::about("About Demo", |s: &mut DemoApp, _| s.actions.push("about".into())),
        NativeMenuItem::new("Dock Ping", |s: &mut DemoApp, _| s.actions.push("dock-ping".into()))
            .dock(),
        // Intentionally out of desktop order (Help, View, Window, Edit, File) to verify sorting.
        NativeMenuItem::new("Documentation", |s: &mut DemoApp, _| s.actions.push("help-docs".into()))
            .id("help-docs")
            .menu("Help"),
        NativeMenuItem::new("Word Wrap", |s: &mut DemoApp, _| {
            s.wrap = !s.wrap;
            s.actions.push("view-wrap".into());
        })
        .id("view-wrap")
        .menu("View")
        .checked(s.wrap),
        NativeMenuItem::new("Minimap", |s: &mut DemoApp, _| {
            s.minimap = !s.minimap;
            s.actions.push("view-minimap".into());
        })
        .id("view-minimap")
        .menu("View")
        .checked(s.minimap),
        NativeMenuItem::new("Zoom Window", |s: &mut DemoApp, _| s.actions.push("win-zoom".into()))
            .id("win-zoom")
            .menu("Window"),
        NativeMenuItem::new("Undo", |s: &mut DemoApp, _| s.actions.push("edit-undo".into()))
            .id("edit-undo")
            .menu("Edit")
            .menu_access_key('e')
            .key_equivalent(sc_undo)
            .keys_first(),
        NativeMenuItem::new("Cut", |s: &mut DemoApp, _| s.actions.push("edit-cut".into()))
            .id("edit-cut")
            .menu("Edit"),
        NativeMenuItem::new("New", |s: &mut DemoApp, _| s.actions.push("file-new".into()))
            .id("file-new")
            .menu("File")
            .menu_access_key('f')
            .access_key('n')
            .key_equivalent(sc_new),
        NativeMenuItem::new("Save", |s: &mut DemoApp, _| s.actions.push("file-save".into()))
            .id("file-save")
            .menu("File")
            .access_key('s')
            .key_equivalent(sc_save)
            .enabled(s.save_enabled),
        // Anchored directly after `file-new` so it must land between `New` and `Save`.
        NativeMenuItem::new("Save As", |s: &mut DemoApp, _| s.actions.push("file-save-as".into()))
            .id("file-save-as")
            .menu("File")
            .after("file-new"),
        NativeMenuItem::separator().menu("File"),
        NativeMenuItem::new("Print", |s: &mut DemoApp, _| s.actions.push("file-print".into()))
            .id("file-print")
            .menu("File")
            .key_equivalent(sc_print)
            .enabled(false),
        NativeMenuItem::submenu(
            "Export",
            [
                NativeMenuItem::submenu(
                    "Formats",
                    [
                        NativeMenuItem::with_action("PDF", |s: &mut DemoApp, _| {
                            s.actions.push("export-pdf".into());
                        })
                        .id("export-pdf"),
                        NativeMenuItem::with_action("SVG", |s: &mut DemoApp, _| {
                            s.actions.push("export-svg".into());
                        })
                        .id("export-svg"),
                    ],
                ),
                NativeMenuItem::separator(),
                NativeMenuItem::new("Quick Export", |s: &mut DemoApp, _| {
                    s.actions.push("export-quick".into());
                })
                .id("export-quick"),
            ],
        )
        .menu("File"),
        NativeMenuItem::submenu(
            "Legacy",
            [NativeMenuItem::new("Old Import", |s: &mut DemoApp, _| {
                s.actions.push("legacy-import".into());
            })
            .id("legacy-import")
            .key_equivalent(sc_legacy)],
        )
        .menu("File")
        .enabled(false),
    ]
}

fn demo_view(s: &DemoApp, cx: &mut Cx<DemoApp>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let items = build_app_menu(s);

    let bar_opt = if s.use_native_helper {
        native_menu_bar("app-bar", &items, &s.menubar, |s: &mut DemoApp| &mut s.menubar, cx, &k, &mut layer)
    } else {
        Some(
            Menubar::from_menu_items("app-bar", &items, &s.menubar, |s: &mut DemoApp| &mut s.menubar)
                .label("Application menu")
                .alt_activation(true)
                .build(&k, &mut layer),
        )
    };

    if s.modal_open {
        layer.push(
            col()
                .key("modal-dialog")
                .role("dialog")
                .size(200.0, 120.0)
                .modal(true, |s: &mut DemoApp| s.modal_open = false)
                .child(Button::new("Close").build(&k).key("modal-close")),
        );
    }

    let mut content = col().key("content").w_full().h_full().gap(8.0);
    if let Some(bar) = bar_opt {
        content = content.child(bar);
    }
    content = content.child(
        text_input(&s.editor, TextStyle::new(13.0, 400.0))
            .key("editor")
            .size(220.0, 28.0)
            .single_line()
            .on_edit(|s: &mut DemoApp| &mut s.editor),
    );
    root(content, layer)
}

fn make_rt(state: DemoApp) -> Runtime<DemoApp> {
    let mut rt = Runtime::new(state, demo_view, (800.0, 500.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| {
        s.consume_keys_first && ev.key == Key::Command('k') && ev.mods.cmd
    });
    settle(&mut rt);
    rt
}

#[test]
fn multi_level_tree_preserves_order_shortcuts_checks_disabled_separators_and_submenus() {
    let mut rt = make_rt(DemoApp::default());

    // 1. Top-level menu order is File, Edit, View, Window, Help; App/Dock items are omitted.
    let tree = rt.accessibility_json();
    let bar = find_a11y(&tree, "app-bar").expect("menubar node");
    let trigger_names: Vec<&str> = bar
        .get("children")
        .and_then(|c| c.as_array())
        .expect("menubar triggers")
        .iter()
        .filter_map(|child| child.get("name").and_then(|n| n.as_str()))
        .collect();
    assert_eq!(trigger_names, ["File", "Edit", "View", "Window", "Help"]);

    // 2. Click File: verify `after` ordering (New -> Save As -> Save), shortcut hint, disabled Print, disabled Legacy.
    click_key(&mut rt, "app-bar-menu-File-trigger");
    let new_y = live_el(&rt, "app-bar-item-file-new").expect("New").rect[1];
    let save_as_y = live_el(&rt, "app-bar-item-file-save-as").expect("Save As").rect[1];
    let save_y = live_el(&rt, "app-bar-item-file-save").expect("Save").rect[1];
    assert!(new_y < save_as_y && save_as_y < save_y, "Save As must sit between New and Save");

    let expected_save_hint = "mod+s".parse::<Shortcut>().unwrap().menu_display();
    let open_tree = rt.accessibility_json();
    let save_node = find_a11y(&open_tree, "app-bar-item-file-save").expect("Save a11y");
    assert_eq!(save_node.get("shortcut").and_then(|v| v.as_str()), Some(expected_save_hint.as_str()));
    assert_eq!(save_node.get("role").and_then(|v| v.as_str()), Some("menu-item"));

    let print_node = find_a11y(&open_tree, "app-bar-item-file-print").expect("Print a11y");
    assert!(has_state(print_node, "disabled"), "disabled item exposes disabled state");
    click_key(&mut rt, "app-bar-item-file-print");
    assert!(rt.state.actions.is_empty(), "clicking disabled item must not fire action");

    let legacy_node = find_a11y(&open_tree, "app-bar-sub-0-6").expect("Legacy submenu a11y");
    assert!(has_state(legacy_node, "disabled"), "disabled submenu exposes disabled state");

    // 3. Open 2-level nested submenu (File -> Export -> Formats -> PDF) via pointer clicks and pick PDF.
    click_key(&mut rt, "app-bar-sub-0-5");
    assert!(live_el(&rt, "app-bar-sub-0-5-0").is_some(), "Export submenu opened with Formats row");
    click_key(&mut rt, "app-bar-sub-0-5-0");
    assert!(live_el(&rt, "app-bar-item-export-pdf").is_some(), "Formats nested submenu opened with PDF");
    click_key(&mut rt, "app-bar-item-export-pdf");
    assert_eq!(rt.state.actions, ["export-pdf"]);
    assert!(!rt.state.menubar.is_open(), "picking nested item closes menubar");

    // 4. Open View: verify checkable items (checked=true and checked=false) and toggle Word Wrap.
    click_key(&mut rt, "app-bar-menu-View-trigger");
    let view_tree = rt.accessibility_json();
    let wrap_node = find_a11y(&view_tree, "app-bar-item-view-wrap").expect("Word Wrap a11y");
    let minimap_node = find_a11y(&view_tree, "app-bar-item-view-minimap").expect("Minimap a11y");
    assert_eq!(wrap_node.get("role").and_then(|v| v.as_str()), Some("menu-item-check-box"));
    assert!(has_state(wrap_node, "checked"), "Word Wrap starts checked");
    assert_eq!(minimap_node.get("role").and_then(|v| v.as_str()), Some("menu-item-check-box"));
    assert!(has_state(minimap_node, "unchecked"), "Minimap starts unchecked");

    click_key(&mut rt, "app-bar-item-view-wrap");
    assert!(!rt.state.wrap, "clicking Word Wrap toggled state");
    assert_eq!(rt.state.actions, ["export-pdf", "view-wrap"]);
    assert!(!rt.state.menubar.is_open());

    // Reopen View to confirm updated checkmark state flows straight from the single MenuItem list.
    click_key(&mut rt, "app-bar-menu-View-trigger");
    let view_tree_after = rt.accessibility_json();
    let wrap_after = find_a11y(&view_tree_after, "app-bar-item-view-wrap").expect("Word Wrap after");
    assert!(has_state(wrap_after, "unchecked"), "Word Wrap reflects updated unchecked state");
}

#[test]
fn keyboard_navigation_opens_submenus_steps_menus_and_dispatches_actions() {
    let mut rt = make_rt(DemoApp::default());

    // Open File via Alt+F mnemonic access key.
    rt.key(KeyEvent { key: Key::Text("f".into()), mods: Mods { alt: true, ..Default::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.menubar.open_menu(), Some("app-bar-menu-File"));
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-item-file-new"));

    // Arrow down past Save As, Save, (skip separator & disabled Print) -> lands on Export submenu.
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-item-file-save-as"));
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-item-file-save"));
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-sub-0-5"));

    // Right opens Export submenu, Right again opens Formats submenu, Down selects SVG, Enter dispatches.
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-sub-0-5-0"));
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-item-export-pdf"));

    // Left closes Formats and returns focus to Formats row; Escape closes Export and returns focus to Export row.
    press_key(&mut rt, Key::Left);
    assert!(live_el(&rt, "app-bar-item-export-pdf").is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-sub-0-5-0"));
    press_key(&mut rt, Key::Escape);
    assert!(live_el(&rt, "app-bar-sub-0-5-0").is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-sub-0-5"));

    // Right from a non-submenu item (Save) steps to Edit, and Enter runs Undo.
    press_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-item-file-save"));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.menubar.open_menu(), Some("app-bar-menu-Edit"));
    assert_eq!(focused_key(&rt).as_deref(), Some("app-bar-item-edit-undo"));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.actions, ["edit-undo"]);
    assert!(!rt.state.menubar.is_open());
}

#[test]
fn key_equivalents_route_eager_and_keys_first_and_respect_disabled_and_modals() {
    let mut rt = make_rt(DemoApp::default());

    // Focus the text input: eager `mod+s` still dispatches Save ahead of the field.
    rt.update(|_, tx| tx.focus("editor", true));
    settle(&mut rt);
    rt.key(mod_event('s'));
    settle(&mut rt);
    assert_eq!(rt.state.actions, ["file-save"]);

    // Disabled item (`mod+p`) and item inside disabled submenu (`mod+l`) never dispatch.
    rt.key(mod_event('p'));
    rt.key(mod_event('l'));
    settle(&mut rt);
    assert_eq!(rt.state.actions, ["file-save"]);

    // Disabling Save dynamically removes its shortcut on the next frame.
    rt.update(|s, _| s.save_enabled = false);
    settle(&mut rt);
    rt.key(mod_event('s'));
    settle(&mut rt);
    assert_eq!(rt.state.actions, ["file-save"]);

    // `keys_first` item (`mod+k`, Undo): when window `on_key` consumes it, menu action does not run.
    rt.update(|s, _| s.consume_keys_first = true);
    settle(&mut rt);
    rt.key(mod_event('k'));
    settle(&mut rt);
    assert_eq!(rt.state.actions, ["file-save"]);

    // When window `on_key` declines it, `keys_first` fallback dispatches Undo.
    rt.update(|s, _| s.consume_keys_first = false);
    settle(&mut rt);
    rt.key(mod_event('k'));
    settle(&mut rt);
    assert_eq!(rt.state.actions, ["file-save", "edit-undo"]);

    // An active modal blocks background menubar shortcuts.
    rt.update(|s, _| {
        s.save_enabled = true;
        s.modal_open = true;
    });
    settle(&mut rt);
    rt.key(mod_event('s'));
    settle(&mut rt);
    assert_eq!(rt.state.actions, ["file-save", "edit-undo"]);
}

#[test]
fn native_menu_bar_mounts_only_when_cx_has_native_menubar_is_false() {
    let mut rt = make_rt(DemoApp { use_native_helper: true, ..DemoApp::default() });

    // Default headless `has_native_menubar` is false: in-window Menubar is mounted and active.
    assert!(live_el(&rt, "app-bar").is_some());
    assert!(live_el(&rt, "app-bar-menu-File-trigger").is_some());
    rt.key(mod_event('s'));
    settle(&mut rt);
    assert_eq!(rt.state.actions, ["file-save"]);

    // When OS supplies a native menu bar, `native_menu_bar` omits the in-window bar and shortcuts.
    rt.set_has_native_menubar(true);
    settle(&mut rt);
    assert!(live_el(&rt, "app-bar").is_none());
    rt.key(mod_event('s'));
    settle(&mut rt);
    assert_eq!(rt.state.actions, ["file-save"], "no in-window shortcut fires while native bar owns it");

    // Switching back (e.g. custom-titlebar mode) restores the in-window fallback bar cleanly.
    rt.set_has_native_menubar(false);
    settle(&mut rt);
    assert!(live_el(&rt, "app-bar").is_some());
    click_key(&mut rt, "app-bar-menu-File-trigger");
    click_key(&mut rt, "app-bar-item-file-new");
    assert_eq!(rt.state.actions, ["file-save", "file-new"]);
}

#[test]
fn from_menu_items_with_app_title_places_app_menu_at_slot_zero_and_treats_blank_as_none() {
    fn render_with_title(app_title: Option<&'static str>) -> Runtime<DemoApp> {
        fn view(s: &DemoApp, _cx: &mut Cx<DemoApp>) -> El {
            let k = Kit::neutral(true);
            let mut layer = Vec::new();
            let items = build_app_menu(s);
            let bar = Menubar::from_menu_items_with_app_title(
                "app-bar",
                &items,
                s.explicit_app_title,
                &s.menubar,
                |s: &mut DemoApp| &mut s.menubar,
            )
            .build(&k, &mut layer);
            root(col().w_full().h_full().child(bar), layer)
        }
        let state = DemoApp { explicit_app_title: app_title, ..DemoApp::default() };
        let mut rt = Runtime::new(state, view, (800.0, 500.0), Env::new(true, 1.0));
        settle(&mut rt);
        rt
    }

    // Default None and empty/whitespace titles omit MenuLocation::App unchanged.
    for blank in [None, Some(""), Some("  \t\n ")] {
        let rt = render_with_title(blank);
        let tree = rt.accessibility_json();
        let bar = find_a11y(&tree, "app-bar").expect("menubar node");
        let trigger_names: Vec<&str> = bar
            .get("children")
            .and_then(|c| c.as_array())
            .expect("menubar triggers")
            .iter()
            .filter_map(|child| child.get("name").and_then(|n| n.as_str()))
            .collect();
        assert_eq!(trigger_names, ["File", "Edit", "View", "Window", "Help"]);
    }

    // Non-empty app_title places MenuLocation::App at slot 0 ahead of File and Edit, omits Dock,
    // and dispatches its items when picked.
    let mut rt = render_with_title(Some("  App  "));
    let tree = rt.accessibility_json();
    let bar = find_a11y(&tree, "app-bar").expect("menubar node");
    let trigger_names: Vec<&str> = bar
        .get("children")
        .and_then(|c| c.as_array())
        .expect("menubar triggers")
        .iter()
        .filter_map(|child| child.get("name").and_then(|n| n.as_str()))
        .collect();
    assert_eq!(trigger_names, ["App", "File", "Edit", "View", "Window", "Help"]);

    let app_x = live_el(&rt, "app-bar-menu-App-trigger").expect("App trigger").rect[0];
    let file_x = live_el(&rt, "app-bar-menu-File-trigger").expect("File trigger").rect[0];
    assert!(app_x < file_x, "slot-0 App menu must sit strictly left of File");

    click_key(&mut rt, "app-bar-menu-App-trigger");
    assert!(live_el(&rt, "app-bar-item-About Demo").is_some());
    assert!(live_el(&rt, "app-bar-item-Dock Ping").is_none());
    click_key(&mut rt, "app-bar-item-About Demo");
    assert_eq!(rt.state.actions, ["about"]);
}

#[test]
fn native_menu_bar_forwards_cx_app_menu_title_dynamically() {
    let mut rt = make_rt(DemoApp { use_native_helper: true, ..DemoApp::default() });

    // Default Cx::app_menu_title() is None: App items omitted, File sits at index 0.
    assert!(live_el(&rt, "app-bar-menu-Rune-trigger").is_none());
    let tree = rt.accessibility_json();
    let bar = find_a11y(&tree, "app-bar").expect("menubar node");
    let initial_names: Vec<&str> = bar
        .get("children")
        .and_then(|c| c.as_array())
        .expect("menubar triggers")
        .iter()
        .filter_map(|child| child.get("name").and_then(|n| n.as_str()))
        .collect();
    assert_eq!(initial_names, ["File", "Edit", "View", "Window", "Help"]);

    // Setting app_menu_title mounts slot 0 ahead of File and fires MenuLocation::App actions.
    rt.set_app_menu_title(Some("Rune"));
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let bar = find_a11y(&tree, "app-bar").expect("menubar node");
    let titled_names: Vec<&str> = bar
        .get("children")
        .and_then(|c| c.as_array())
        .expect("menubar triggers")
        .iter()
        .filter_map(|child| child.get("name").and_then(|n| n.as_str()))
        .collect();
    if cfg!(target_os = "ios") {
        assert_eq!(titled_names, ["File", "Edit", "View", "Window", "Help"]);
        assert!(live_el(&rt, "app-bar-menu-Rune-trigger").is_none());
    } else {
        assert_eq!(titled_names, ["Rune", "File", "Edit", "View", "Window", "Help"]);
        assert!(live_el(&rt, "app-bar-menu-Rune-trigger").is_some());
        click_key(&mut rt, "app-bar-menu-Rune-trigger");
        click_key(&mut rt, "app-bar-item-About Demo");
        assert_eq!(rt.state.actions, ["about"]);
    }

    // Clearing via whitespace restores default ordering without slot 0.
    rt.set_app_menu_title(Some("   "));
    settle(&mut rt);
    assert!(live_el(&rt, "app-bar-menu-Rune-trigger").is_none());
}

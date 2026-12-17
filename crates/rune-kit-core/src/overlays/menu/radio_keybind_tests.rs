//! Unit tests for #7909: `MenuItem::radio`, focusable `MenuItem::aria_disabled`,
//! `MenuItem::a11y_description`, `MenuItem::shortcut_keybind` / `Menu::keybind_shortcuts` /
//! `Menubar::keybind_shortcuts`, and `Menubar::{native, attach_shortcuts, into_menus}`.

use rune::{
    Cx, El, Env, Key, KeyEvent, MenuItem as NativeMenuItem, Mods, Runtime, Shortcut, col, el, text,
};
use rune::rune_json::Value;

use crate::{
    Button, Keybind, Kit, Menu, MenuCheckPlacement, MenuEntry, MenuItem, Menubar, MenubarMenu,
    MenubarState, root,
};

fn settled<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El, size: (f32, f32)) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn find_key<S>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element key `{key}`"))
}

fn find_under<S>(rt: &Runtime<S>, row_key: &str, child_key: &str) -> Option<rune::runtime::ElementInfo> {
    let prefix = format!("{}/", find_key(rt, row_key).path);
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(child_key) && e.path.starts_with(&prefix))
}

fn focused<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn press<S>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_key(rt, key).target;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_a11y_state(node: &Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|s| s.iter().any(|v| v == state))
}

fn has_nested_role(node: &Value, role: &str) -> bool {
    node["children"].as_array().is_some_and(|kids| {
        kids.iter().any(|c| c["role"] == role || has_nested_role(c, role))
    })
}

#[test]
fn menu_item_radio_emits_menuitemradio_and_centered_6pt_dot_in_16pt_slot() {
    fn view(leading: &bool, _: &mut Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let placement = if *leading {
            MenuCheckPlacement::Leading
        } else {
            MenuCheckPlacement::Trailing
        };
        let trigger = Menu::new("theme")
            .check_placement(placement)
            .trigger(Button::new("Theme").build(&k))
            .item(MenuItem::new("Light").key("light").radio(true))
            .item(MenuItem::new("Dark").key("dark").radio(false))
            .item(MenuItem::new("Reset").key("reset"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    for leading in [false, true] {
        let rt = settled(leading, view, (360.0, 280.0));
        let tree = rt.accessibility_json();

        let light = find_a11y(&tree, "light").expect("light");
        assert_eq!(light["role"], "menu-item-radio");
        assert!(has_a11y_state(light, "checked"));

        let dark = find_a11y(&tree, "dark").expect("dark");
        assert_eq!(dark["role"], "menu-item-radio");
        assert!(has_a11y_state(dark, "unchecked"));

        let ind = find_under(&rt, "light", "indicator").expect("light indicator");
        assert!((ind.rect[2] - 16.0).abs() < 0.01 && (ind.rect[3] - 16.0).abs() < 0.01);
        let dot = find_under(&rt, "light", "radio-dot").expect("light radio-dot");
        assert!((dot.rect[2] - 6.0).abs() < 0.01 && (dot.rect[3] - 6.0).abs() < 0.01);
        assert!((dot.opacity - 1.0).abs() < 0.01);
        // Centered inside the 16 pt slot: (16 - 6) / 2 = 5 pt inset on both axes.
        assert!((dot.rect[0] - (ind.rect[0] + 5.0)).abs() < 0.25);
        assert!((dot.rect[1] - (ind.rect[1] + 5.0)).abs() < 0.25);

        let off_dot = find_under(&rt, "dark", "radio-dot").expect("dark radio-dot");
        assert!(off_dot.opacity < 0.01, "unchecked radio dot must be hidden");
    }
}

#[test]
fn menu_item_aria_disabled_is_focusable_dimmed_and_blocks_select_submenu_and_mnemonics() {
    #[derive(Default)]
    struct App {
        selected: usize,
        sub_opened: bool,
        open_menu: Option<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let file = Menu::new("file")
            .item(MenuItem::new("New").key("new").access_key('n').on_select(|a: &mut App| a.selected += 1))
            .item(
                MenuItem::new("Export")
                    .key("export")
                    .access_key('e')
                    .aria_disabled(true)
                    .help("Save the file first")
                    .submenu(vec![MenuEntry::item(MenuItem::new("PDF"))], s.sub_opened)
                    .on_submenu(|a: &mut App, open| a.sub_opened = open)
                    .on_select(|a: &mut App| a.selected += 10),
            )
            .item(MenuItem::new("Hard Disabled").key("hard").disabled(true))
            .item(MenuItem::new("Close").key("close").on_select(|a: &mut App| a.selected += 100));
        let only_aria_disabled = Menu::new("locked").item(
            MenuItem::new("Locked Action")
                .key("locked-item")
                .aria_disabled(true)
                .on_select(|a: &mut App| a.selected += 1000),
        );
        let bar = Menubar::new("bar")
            .open(s.open_menu.as_deref())
            .on_open_change(|a: &mut App, next| a.open_menu = next.map(str::to_owned))
            .menu(MenubarMenu::new("File", file))
            .menu(MenubarMenu::new("Locked", only_aria_disabled))
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(12.0).child(bar), layer)
    }

    let mut rt = settled(App { open_menu: Some("file".into()), ..App::default() }, view, (420.0, 300.0));
    rt.update(|_, tx| tx.focus("new", true));
    rt.frame(0.0);

    // Arrow Down lands on aria_disabled "export"; visually dimmed and announces disabled state.
    press(&mut rt, Key::Down);
    assert_eq!(focused(&rt).as_deref(), Some("export"));
    let export_el = find_key(&rt, "export");
    assert!(export_el.focusable && export_el.disabled);
    assert!(export_el.layer_opacity < 0.9, "aria_disabled item must be dimmed");
    let tree = rt.accessibility_json();
    let export_a11y = find_a11y(&tree, "export").expect("export a11y");
    assert!(has_a11y_state(export_a11y, "disabled"));

    // Enter, Space, mnemonic 'e', and pointer click all do nothing on aria_disabled item
    // (avoid pressing Right inside a Menubar before clicking because Menubar switches top-level
    // menus on unhandled Right Arrow).
    press(&mut rt, Key::Enter);
    press(&mut rt, Key::Text(" ".into()));
    press(&mut rt, Key::Text("e".into()));
    click(&mut rt, "export");
    assert_eq!(rt.state.selected, 0);
    assert!(!rt.state.sub_opened);

    // Next Down skips hard-disabled "hard" and lands on "close".
    rt.update(|_, tx| tx.focus("export", true));
    rt.frame(0.0);
    press(&mut rt, Key::Down);
    assert_eq!(focused(&rt).as_deref(), Some("close"));

    // Pressing Right on the aria_disabled submenu item does not open its submenu.
    rt.update(|_, tx| tx.focus("export", true));
    rt.frame(0.0);
    press(&mut rt, Key::Right);
    assert!(!rt.state.sub_opened);

    // EnabledSlot::from_menu counts aria_disabled as focusable: opening the "locked" menu focuses "locked-item".
    rt.update(|a, _| a.open_menu = None);
    rt.frame(0.0);
    click(&mut rt, "locked-button");
    rt.frame(0.0);
    assert_eq!(rt.state.open_menu.as_deref(), Some("locked"));
    assert_eq!(focused(&rt).as_deref(), Some("locked-item"));
}

#[test]
fn menu_item_a11y_description_emits_description_without_second_visual_line() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Menu::new("actions")
            .trigger(Button::new("Actions").build(&k))
            .item(MenuItem::new("Plain").key("plain"))
            .item(MenuItem::new("Purge").key("purge").a11y_description("Removes cached files"))
            .item(
                MenuItem::new("Beta")
                    .key("beta")
                    .a11y_description("Experimental feature")
                    .badge("New"),
            )
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let rt = settled((), view, (360.0, 280.0));
    let plain_h = find_key(&rt, "plain").rect[3];
    let purge_h = find_key(&rt, "purge").rect[3];
    assert!(
        (purge_h - plain_h).abs() < 0.01,
        "a11y_description must keep single-line row height (plain={plain_h}, purge={purge_h})",
    );
    assert!(find_under(&rt, "purge", "description").is_none());
    assert!(find_under(&rt, "purge", "text").is_none());

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "purge").expect("purge")["description"], "Removes cached files");
    assert_eq!(find_a11y(&tree, "beta").expect("beta")["description"], "Experimental feature, New");
}

#[test]
fn keybind_shortcuts_render_chips_with_zero_nested_group_in_a11y() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub = vec![MenuEntry::item(MenuItem::new("Sub Save").key("sub-save").shortcut("Ctrl+S"))];
        let trigger = Menu::new("cmds")
            .keybind_shortcuts(true)
            .trigger(Button::new("Cmds").build(&k))
            .item(
                MenuItem::new("Palette")
                    .key("palette")
                    .shortcut_keybind(Keybind::new(&["Ctrl", "K"])),
            )
            .item(MenuItem::new("Find").key("find").shortcut("Ctrl+F"))
            .item(MenuItem::new("More").key("more").submenu(sub, true))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let rt = settled((), view, (460.0, 300.0));

    // All three render keycap chips (`key0`, `key1`) inside `shortcut`.
    for row_key in ["palette", "find", "sub-save"] {
        assert!(find_under(&rt, row_key, "shortcut").is_some(), "missing shortcut in `{row_key}`");
        assert!(find_under(&rt, row_key, "key0").is_some(), "missing key0 chip in `{row_key}`");
        assert!(find_under(&rt, row_key, "key1").is_some(), "missing key1 chip in `{row_key}`");
    }

    // Accessibility tree exposes shortcut_hint and ZERO nested `role="group"` inside `role="menuitem"`.
    let tree = rt.accessibility_json();
    let palette = find_a11y(&tree, "palette").expect("palette");
    assert_eq!(palette["role"], "menu-item");
    assert_eq!(palette["shortcut"], "Ctrl+K");
    assert!(!has_nested_role(palette, "group"), "menuitem must not contain nested group: {palette}");

    let find = find_a11y(&tree, "find").expect("find");
    assert_eq!(find["shortcut"], "Ctrl+F");
    assert!(!has_nested_role(find, "group"), "menuitem must not contain nested group: {find}");

    let sub_save = find_a11y(&tree, "sub-save").expect("sub-save");
    assert_eq!(sub_save["shortcut"], "Ctrl+S");
    assert!(!has_nested_role(sub_save, "group"), "submenu item must not contain nested group: {sub_save}");
}

#[test]
fn menubar_native_attach_shortcuts_into_menus_and_keybind_shortcuts() {
    #[derive(Default)]
    struct App {
        bar: MenubarState,
        saved: usize,
        detached: bool,
    }

    fn native_items() -> Vec<NativeMenuItem<App>> {
        vec![
            NativeMenuItem::new("Save", |s: &mut App, _| s.saved += 1)
                .id("save")
                .menu("File")
                .key_equivalent("mod+s".parse::<Shortcut>().expect("shortcut")),
        ]
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let items = native_items();
        let mut layer = Vec::new();
        let content = if s.detached {
            let mut bar = Menubar::native("app", &items, &s.bar, |a: &mut App| &mut a.bar, cx)
                .expect("headless has_native_menubar() is false");
            let host = bar.attach_shortcuts(el().key("custom-host").size(200.0, 40.0));
            let menus = bar.into_menus();
            assert_eq!(menus.len(), 1);
            assert_eq!(menus[0].label(), "File");
            let menu = menus.into_iter().next().unwrap().into_menu();
            let trigger = menu.trigger(text("Custom File")).open(false).build(&k, &mut layer);
            col().child(host).child(trigger)
        } else {
            let bar = Menubar::native("app", &items, &s.bar, |a: &mut App| &mut a.bar, cx)
                .expect("headless has_native_menubar() is false")
                .keybind_shortcuts(true)
                .build(&k, &mut layer);
            col().child(bar)
        };
        root(content.w_full().h_full().padding(12.0), layer)
    }

    // 1. Menubar::native + keybind_shortcuts(true) renders auto keycaps with zero nested role="group".
    let mut rt = settled(App::default(), view, (420.0, 260.0));
    click(&mut rt, "app-menu-File-button");
    rt.frame(0.0);
    assert!(find_under(&rt, "app-item-save", "key0").is_some());
    assert!(find_under(&rt, "app-item-save", "key1").is_some());
    let tree = rt.accessibility_json();
    let save = find_a11y(&tree, "app-item-save").expect("app-item-save");
    assert!(!has_nested_role(save, "group"), "native keybind chip must stay a11y_hidden: {save}");

    // 2. Detached custom titlebar via attach_shortcuts + into_menus keeps Cmd/Ctrl+S active.
    let mut rt_det = settled(App { detached: true, ..App::default() }, view, (420.0, 260.0));
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    rt_det.key(KeyEvent {
        key: Key::Command('s'),
        mods: Mods { shift: false, cmd: true, alt: false, ctrl: !mac, logo: mac },
    });
    rt_det.frame(0.0);
    assert_eq!(rt_det.state.saved, 1, "attach_shortcuts must keep native menu shortcuts firing");
}
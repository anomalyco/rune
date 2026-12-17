use rune::{
    ChromeInsets, Cx, Direction, El, Env, Key, KeyEvent, Mods, PointerButton, Runtime, col, el,
    row,
};

use crate::{
    Button, ButtonVariant, ControlSize, Kit, Menu, MenuEntry, MenuItem, Menubar, MenubarMenu,
    Placement, WindowTitlebar, root,
};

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

fn focused_visible<S: 'static>(rt: &Runtime<S>) -> bool {
    rt.elements().into_iter().find(|e| e.focused).is_some_and(|e| e.focus_visible)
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

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node.get("states")
        .and_then(|s| s.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(state)))
}

#[derive(Default)]
struct CompactApp {
    compact: bool,
    open: Option<String>,
    share_open: bool,
    cloud_open: bool,
    non_blocking: bool,
    rtl: bool,
    alt_activation: bool,
    focus_return: Option<&'static str>,
    leading_disabled: bool,
    changes: Vec<Option<String>>,
    selected: Vec<String>,
    canvas_clicks: usize,
    canvas_secondary: usize,
    canvas_middle: usize,
}

fn build_compact_bar(s: &CompactApp, k: &Kit) -> Menubar {
    let cloud_entries = vec![MenuEntry::item(
        MenuItem::new("Drive").key("cloud-drive").on_select(|s: &mut CompactApp| {
            s.selected.push("cloud-drive".into());
            s.open = None;
        }),
    )];
    let share_entries = vec![
        MenuEntry::item(MenuItem::new("Mail").key("share-mail").on_select(|s: &mut CompactApp| {
            s.selected.push("share-mail".into());
            s.open = None;
        })),
        MenuEntry::item(
            MenuItem::new("Cloud")
                .key("share-cloud")
                .submenu(cloud_entries, s.cloud_open)
                .on_submenu(|s: &mut CompactApp, open| s.cloud_open = open),
        ),
    ];

    let file = Menu::new("file")
        .item(MenuItem::new("New").key("file-new").on_select(|s: &mut CompactApp| {
            s.selected.push("file-new".into());
            s.open = None;
        }))
        .item(MenuItem::new("Read-only").key("file-disabled").disabled(true))
        .item(
            MenuItem::new("Share")
                .key("file-share")
                .submenu(share_entries, s.share_open)
                .on_submenu(|s: &mut CompactApp, open| s.share_open = open),
        )
        .item(MenuItem::new("Save").key("file-save").on_select(|s: &mut CompactApp| {
            s.selected.push("file-save".into());
            s.open = None;
        }));

    let edit = Menu::new("edit")
        .label("Edit commands")
        .item(MenuItem::new("Undo").key("edit-undo").on_select(|s: &mut CompactApp| {
            s.selected.push("edit-undo".into());
            s.open = None;
        }))
        .item(MenuItem::new("Redo").key("edit-redo").on_select(|s: &mut CompactApp| {
            s.selected.push("edit-redo".into());
            s.open = None;
        }));

    let view = Menu::new("view")
        .placement(Placement::BottomStart)
        .min_width(180.0)
        .item(MenuItem::new("Zoom In").key("view-zoom").on_select(|s: &mut CompactApp| {
            s.selected.push("view-zoom".into());
            s.open = None;
        }));

    let mut bar = Menubar::new("compact-bar")
        .label("Application menu")
        .control_size(ControlSize::Small)
        .open(s.open.as_deref())
        .non_blocking_dismiss(s.non_blocking)
        .alt_activation(s.alt_activation)
        .on_open_change_tx(|s: &mut CompactApp, open: Option<&str>, tx| {
            s.open = open.map(str::to_owned);
            s.changes.push(s.open.clone());
            tx.instant();
        });
    if let Some(target) = s.focus_return {
        bar = bar.focus_return(target);
    }
    if s.compact {
        let trigger = Button::new("Menu")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .expanded(s.open.is_some())
            .build(k)
            .key("compact-btn");
        bar = bar.compact_trigger(trigger);
    }
    if s.leading_disabled {
        bar = bar.menu(MenubarMenu::placeholder("leading", "Leading"));
    }
    bar.menu(MenubarMenu::new("File", file).access_key('f'))
        .menu(MenubarMenu::new("Edit", edit).access_key('e'))
        .menu(MenubarMenu::placeholder("format", "Format"))
        .menu(MenubarMenu::new("Tools", Menu::new("tools")).disabled(true))
        .menu(MenubarMenu::new("View", view).access_key('v'))
}

fn compact_view(s: &CompactApp, _: &mut Cx<CompactApp>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let bar = build_compact_bar(s, &k).build(&k, &mut layer);

    let editor = Button::new("Editor").build(&k).key("editor");
    let canvas = el()
        .key("canvas")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_press(|s: &mut CompactApp| s.canvas_clicks += 1)
        .on_secondary_press(|s: &mut CompactApp, _, _| s.canvas_secondary += 1)
        .on_middle_press(|s: &mut CompactApp| s.canvas_middle += 1);

    let body = col()
        .w_full()
        .h_full()
        .child(row().w_full().h(36.0).pl(24.0).pr(12.0).center_y().gap(12.0).child(bar).child(editor))
        .child(canvas);
    let tree = root(body, layer);
    if s.rtl { tree.dir(Direction::Rtl) } else { tree }
}

fn make_rt(state: CompactApp) -> Runtime<CompactApp> {
    let mut rt = Runtime::new(state, compact_view, (640.0, 480.0), Env::new(true, 1.0));
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    rt
}

#[test]
fn compact_trigger_open_close_anchor_and_outside_dismiss() {
    let mut rt = make_rt(CompactApp { compact: true, ..Default::default() });

    // Only the single compact trigger is mounted; individual slot triggers are absent.
    assert!(live_el(&rt, "compact-bar-trigger").is_some());
    assert!(live_el(&rt, "compact-btn").is_some());
    for slot_key in ["file-trigger", "edit-trigger", "format-trigger", "tools-trigger", "view-trigger"] {
        assert!(live_el(&rt, slot_key).is_none(), "slot trigger `{slot_key}` must stay collapsed");
    }

    // Clicking the compact trigger opens the first enabled slot (`file`) anchored below it.
    let trigger_rect = live_el(&rt, "compact-bar-trigger").unwrap().rect;
    click_key(&mut rt, "compact-bar-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(live_el(&rt, "compact-bar-scrim").is_some());
    let file_rect = live_el(&rt, "file-menu").expect("file-menu mounted").rect;
    assert!(
        (file_rect[0] - trigger_rect[0]).abs() <= 1.0,
        "menu must align horizontally with compact trigger: menu={file_rect:?} trigger={trigger_rect:?}"
    );
    assert!(
        file_rect[1] >= trigger_rect[1] + trigger_rect[3] - 0.5,
        "menu must open below compact trigger: menu={file_rect:?} trigger={trigger_rect:?}"
    );

    // Re-clicking the compact trigger toggles the open menu closed.
    click_key(&mut rt, "compact-bar-trigger");
    assert_eq!(rt.state.open, None);
    assert!(live_el(&rt, "file-menu").is_none());
    assert!(live_el(&rt, "compact-bar-scrim").is_none());

    // Primary, secondary, and middle clicks outside dismiss and swallow by default.
    click_key(&mut rt, "compact-bar-trigger");
    rt.pointer_down(500.0, 300.0);
    rt.pointer_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.canvas_clicks, 0);

    click_key(&mut rt, "compact-bar-trigger");
    rt.secondary_down(500.0, 300.0);
    rt.secondary_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.canvas_secondary, 0);

    click_key(&mut rt, "compact-bar-trigger");
    rt.button_down(500.0, 300.0, PointerButton::Middle);
    rt.button_up(500.0, 300.0, PointerButton::Middle);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.canvas_middle, 0);

    // Non-blocking dismiss: clicking compact trigger while cycled to `edit` toggles closed once,
    // and clicking outside dismisses while passing the click through to the canvas.
    rt.update(|s, _| {
        s.non_blocking = true;
        s.open = Some("edit".into());
        s.changes.clear();
    });
    settle(&mut rt);
    assert!(live_el(&rt, "compact-bar-scrim").is_none());
    click_key(&mut rt, "compact-bar-trigger");
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.changes, vec![None]);

    click_key(&mut rt, "compact-bar-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    rt.pointer_down(500.0, 300.0);
    rt.pointer_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.canvas_clicks, 1);
}

#[test]
fn compact_trigger_left_right_cycling_wraps_skips_disabled_and_respects_submenus() {
    let mut rt = make_rt(CompactApp { compact: true, ..Default::default() });
    let trigger_rect = live_el(&rt, "compact-bar-trigger").unwrap().rect;

    // Focus compact trigger; Up opens the first enabled slot focused on its last enabled item.
    rt.update(|_, tx| tx.focus("compact-bar-trigger", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("compact-btn"));

    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-save"));

    // Right steps File -> Edit and anchors Edit to the same compact trigger.
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-undo"));
    let edit_rect = live_el(&rt, "edit-menu").expect("edit-menu mounted").rect;
    assert!(
        (edit_rect[0] - trigger_rect[0]).abs() <= 1.0,
        "cycled Edit menu must stay anchored to compact trigger: menu={edit_rect:?} trigger={trigger_rect:?}"
    );
    assert!(edit_rect[1] >= trigger_rect[1] + trigger_rect[3] - 0.5);

    // Right skips disabled Format and Tools to open View, preserving Menu::min_width.
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("view"));
    assert_eq!(focused_key(&rt).as_deref(), Some("view-zoom"));
    let view_rect = live_el(&rt, "view-menu").expect("view-menu mounted").rect;
    assert!(view_rect[2] >= 180.0 - 0.1, "Menu::min_width must be preserved: {view_rect:?}");
    assert!((view_rect[0] - trigger_rect[0]).abs() <= 1.0);

    // Right wraps View -> File; Left wraps backward File -> View -> Edit -> File.
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-new"));

    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("view"));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-new"));

    // Down to Share (skipping disabled item); Right opens Share submenu instead of cycling to Edit.
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.share_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("share-mail"));

    // Right on nested Cloud submenu opens Cloud instead of cycling top-level menus.
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("share-cloud"));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.share_open && rt.state.cloud_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("cloud-drive"));

    // Left peels Cloud then Share before cycling top-level menus (`file` -> `view`).
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.share_open && !rt.state.cloud_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("share-cloud"));

    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(!rt.state.share_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));

    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("view"));

    // Right on a submenu leaf (`share-mail`) closes the open submenu and cycles to Edit.
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Right);
    assert!(rt.state.share_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("share-mail"));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert!(!rt.state.share_open);

    // Escape peels open nested submenus innermost-first, then closes and returns focus to the
    // compact trigger with a visible keyboard ring.
    press_key(&mut rt, Key::Left);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Right);
    assert!(rt.state.share_open && rt.state.cloud_open);

    press_key(&mut rt, Key::Escape);
    assert!(rt.state.share_open && !rt.state.cloud_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.share_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("compact-btn"));
    assert!(focused_visible(&rt));
}

#[test]
fn compact_trigger_rtl_swaps_cycling_and_submenu_arrows() {
    let mut rt = make_rt(CompactApp { compact: true, rtl: true, ..Default::default() });
    rt.update(|_, tx| tx.focus("compact-bar-trigger", true));
    settle(&mut rt);

    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-new"));

    // In RTL, Left cycles forward (File -> Edit -> View) and Right cycles backward.
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("view"));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    // In RTL, Left on Share opens its submenu and Right closes it before cycling backward.
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.share_open);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(!rt.state.share_open);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("view"));
}

#[test]
fn compact_trigger_accessibility_roles_controls_and_split_parity() {
    let mut rt = make_rt(CompactApp { compact: true, ..Default::default() });

    // Closed state: menubar has one direct menu-item child; controls is omitted while unmounted.
    let closed_tree = rt.accessibility_json();
    let bar = find_a11y(&closed_tree, "compact-bar").expect("menubar node");
    assert_eq!(bar["role"], "menu-bar");
    assert_eq!(bar["name"], "Application menu");
    let children = bar["children"].as_array().expect("menubar children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["key"], "compact-btn");
    assert_eq!(children[0]["role"], "menu-item");
    assert_eq!(children[0]["name"], "Menu");
    assert_eq!(children[0]["hasPopup"], "menu");
    assert!(!has_state(&children[0], "expanded"));
    assert!(children[0].get("controls").is_none());

    // Open File, then cycle Right to Edit: expanded stays true and controls follows active menu.
    click_key(&mut rt, "compact-bar-trigger");
    let file_tree = rt.accessibility_json();
    let file_trigger = find_a11y(&file_tree, "compact-btn").expect("compact trigger");
    assert!(has_state(file_trigger, "expanded"));
    assert_eq!(file_trigger["controls"], rune::rune_json::json!(["file-menu"]));
    assert_eq!(find_a11y(&file_tree, "file-menu").expect("file menu")["name"], "File");

    press_key(&mut rt, Key::Right);
    let edit_tree = rt.accessibility_json();
    let edit_trigger = find_a11y(&edit_tree, "compact-btn").expect("compact trigger");
    assert!(has_state(edit_trigger, "expanded"));
    assert_eq!(edit_trigger["controls"], rune::rune_json::json!(["edit-menu"]));
    assert_eq!(find_a11y(&edit_tree, "edit-menu").expect("edit menu")["name"], "Edit commands");

    // Web mirror exposes `menubar` with a single direct `menuitem` and omits `*-trigger` wrapper.
    let web = rt.a11y_json();
    let web_nodes: Vec<rune::rune_json::Value> = rune::rune_json::parse_owned(&web).expect("valid web mirror json").into_array().expect("json array");
    let bar_idx = web_nodes
        .iter()
        .position(|n| n.get("i").and_then(|v| v.as_str()) == Some("compact-bar") && n.get("o").and_then(|v| v.as_str()) == Some("menubar"))
        .unwrap_or_else(|| panic!("missing menubar in web mirror: {web}"));
    assert!(
        web_nodes.iter().all(|n| {
            n.get("i").and_then(|v| v.as_str()).is_none_or(|id| !id.ends_with("-trigger"))
        }),
        "anchor wrapper must be omitted in web mirror: {web}"
    );
    let direct_items: Vec<&str> = web_nodes
        .iter()
        .filter(|n| n.get("a").and_then(|v| v.as_u64()) == Some(bar_idx as u64) && n.get("o").and_then(|v| v.as_str()) == Some("menuitem"))
        .filter_map(|n| n.get("t").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(direct_items, vec!["Menu"]);

    // Split `build_triggers` + `build_overlay` in compact mode matches monolithic `build` a11y.
    struct SplitPair {
        open: Option<String>,
        split: bool,
    }
    fn pair_view(s: &SplitPair, _: &mut Cx<SplitPair>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let make = || {
            let trigger = Button::new("Menu")
                .variant(ButtonVariant::Ghost)
                .expanded(s.open.is_some())
                .build(&k)
                .key("pair-compact-btn");
            Menubar::new("pair-bar")
                .label("Application menu")
                .compact_trigger(trigger)
                .open(s.open.as_deref())
                .on_open_change(|s: &mut SplitPair, open| s.open = open.map(str::to_owned))
                .menu(MenubarMenu::new("File", Menu::new("file").item(MenuItem::new("New").key("f-new"))))
                .menu(MenubarMenu::new("Edit", Menu::new("edit").label("Edit commands").item(MenuItem::new("Undo").key("e-undo"))))
        };
        let bar = if s.split {
            let triggers = make().build_triggers(&k);
            make().build_overlay(&k, &mut layer);
            triggers
        } else {
            make().build(&k, &mut layer)
        };
        let titlebar = WindowTitlebar::from_insets(ChromeInsets::default())
            .height(36.0)
            .leading(bar)
            .title("Document")
            .build(&k);
        root(col().w_full().h_full().child(col().w_full().h(36.0).clip_soft(0.0).child(titlebar)), layer)
    }

    for open in [None, Some("file"), Some("edit")] {
        let mut mono = Runtime::new(
            SplitPair { open: open.map(str::to_owned), split: false },
            pair_view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        let mut split = Runtime::new(
            SplitPair { open: open.map(str::to_owned), split: true },
            pair_view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        settle(&mut mono);
        settle(&mut split);
        assert_eq!(mono.accessibility_json(), split.accessibility_json(), "open={open:?}");
    }
}

#[test]
fn compact_trigger_alt_activation_focus_return_and_disabled_edge_cases() {
    let mut rt = make_rt(CompactApp {
        compact: true,
        alt_activation: true,
        leading_disabled: true,
        ..Default::default()
    });

    // Leading disabled placeholder is skipped; clicking opens File.
    click_key(&mut rt, "compact-bar-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("compact-btn"));

    // F10 from Editor arms compact trigger and latches keyboard cues; Escape returns to Editor.
    rt.update(|_, tx| tx.focus("editor", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("compact-btn"));
    assert!(focused_visible(&rt));
    assert!(rt.keyboard_cues());

    press_key(&mut rt, Key::Escape);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(!rt.keyboard_cues());

    // Alt+E opens Edit directly anchored to the compact trigger; F10 closes and restores Editor.
    rt.key(KeyEvent { key: Key::Text("e".into()), mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-undo"));
    assert!(rt.keyboard_cues());

    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(!rt.keyboard_cues());

    // Explicit Menubar::focus_return targets Editor on Escape.
    rt.update(|s, _| s.focus_return = Some("editor"));
    settle(&mut rt);
    click_key(&mut rt, "compact-bar-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));

    // All-disabled compact bar disables the compact trigger and omits controls.
    #[derive(Default)]
    struct AllDisabled {
        open: Option<String>,
    }
    fn disabled_view(s: &AllDisabled, _: &mut Cx<AllDisabled>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Button::new("Menu").build(&k).key("disabled-compact-btn");
        let bar = Menubar::new("disabled-bar")
            .compact_trigger(trigger)
            .open(s.open.as_deref())
            .on_open_change(|s: &mut AllDisabled, open| s.open = open.map(str::to_owned))
            .menu(MenubarMenu::placeholder("format", "Format"))
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(bar), layer)
    }
    let mut dis_rt = Runtime::new(AllDisabled::default(), disabled_view, (320.0, 200.0), Env::new(true, 1.0));
    settle(&mut dis_rt);
    let dis_tree = dis_rt.accessibility_json();
    let dis_btn = find_a11y(&dis_tree, "disabled-compact-btn").expect("disabled compact trigger");
    assert!(has_state(dis_btn, "disabled"));
    assert!(dis_btn.get("controls").is_none());
    click_key(&mut dis_rt, "disabled-bar-trigger");
    assert_eq!(dis_rt.state.open, None);

    // Single enabled slot in compact mode stays open on Left/Right without spurious callbacks.
    #[derive(Default)]
    struct SingleCompact {
        open: Option<String>,
        changes: usize,
    }
    fn single_view(s: &SingleCompact, _: &mut Cx<SingleCompact>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Button::new("Menu").build(&k).key("solo-compact-btn");
        let bar = Menubar::new("solo-compact")
            .compact_trigger(trigger)
            .open(s.open.as_deref())
            .on_open_change(|s: &mut SingleCompact, open| {
                s.open = open.map(str::to_owned);
                s.changes += 1;
            })
            .menu(MenubarMenu::new("File", Menu::new("file").item(MenuItem::new("New").key("n"))))
            .menu(MenubarMenu::placeholder("help", "Help"))
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(bar), layer)
    }
    let mut solo = Runtime::new(
        SingleCompact { open: Some("file".into()), changes: 0 },
        single_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut solo);
    press_key(&mut solo, Key::Right);
    press_key(&mut solo, Key::Left);
    assert_eq!(solo.state.open.as_deref(), Some("file"));
    assert_eq!(solo.state.changes, 0);
}

#[test]
fn default_expanded_menubar_parity_preserved() {
    let mut rt = make_rt(CompactApp { compact: false, ..Default::default() });

    // Without `.compact_trigger(...)`, every slot renders its own trigger anchor.
    assert!(live_el(&rt, "compact-bar-trigger").is_none());
    for slot_key in ["file-trigger", "edit-trigger", "format-trigger", "tools-trigger", "view-trigger"] {
        assert!(live_el(&rt, slot_key).is_some(), "expanded slot trigger `{slot_key}` must mount");
    }

    // Click File, hover-switch to Edit, and cycle Right to View (skipping disabled slots).
    click_key(&mut rt, "file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    let (ex, ey) = rt.find("edit-trigger").unwrap();
    rt.pointer_move(ex, ey);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    let edit_trigger_rect = live_el(&rt, "edit-trigger").unwrap().rect;
    let edit_menu_rect = live_el(&rt, "edit-menu").unwrap().rect;
    assert!((edit_menu_rect[0] - edit_trigger_rect[0]).abs() <= 1.0);

    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("view"));
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("view-button"));
}
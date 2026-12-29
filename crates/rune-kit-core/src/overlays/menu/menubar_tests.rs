use rune::{
    Cx, Direction, El, Env, Key, KeyEvent, Mods, PointerButton, Runtime, ScrollSpec, col, el, row,
    text,
};

use crate::{ControlSize, Kit, Menu, MenuEntry, MenuItem, Menubar, MenubarMenu, Placement, root};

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
struct BarApp {
    open: Option<String>,
    share_open: bool,
    cloud_open: bool,
    non_blocking: bool,
    wheel_dismiss: bool,
    rtl: bool,
    keyboard_focus_only: bool,
    blur_on_close: bool,
    focus_on_save: Option<&'static str>,
    last_tx_kfo: Option<bool>,
    window_keys: Vec<Key>,
    changes: Vec<Option<String>>,
    selected: Vec<String>,
    canvas_clicks: usize,
    canvas_secondary: usize,
    canvas_middle: usize,
    tx_announced: bool,
}

fn bar_view(s: &BarApp, cx: &mut Cx<BarApp>) -> El {
    if s.keyboard_focus_only {
        cx.keyboard_focus_only();
    }
    let k = Kit::neutral(true);
    let mut layer = Vec::new();

    let cloud_entries = vec![MenuEntry::item(
        MenuItem::new("Drive").key("cloud-drive").on_select(|s: &mut BarApp| {
            s.selected.push("cloud-drive".into());
            s.open = None;
        }),
    )];
    let share_entries = vec![
        MenuEntry::item(
            MenuItem::new("Mail").key("share-mail").on_select(|s: &mut BarApp| {
                s.selected.push("share-mail".into());
                s.open = None;
            }),
        ),
        MenuEntry::item(
            MenuItem::new("Cloud")
                .key("share-cloud")
                .submenu(cloud_entries, s.cloud_open)
                .on_submenu(|s: &mut BarApp, open| s.cloud_open = open),
        ),
    ];

    let file = Menu::new("file")
        .item(MenuItem::new("New").key("file-new").on_select(|s: &mut BarApp| {
            s.selected.push("file-new".into());
            s.open = None;
        }))
        .separator_keyed("file-sep")
        .item(MenuItem::new("Read-only").key("file-disabled").disabled(true))
        .item(
            MenuItem::new("Share")
                .key("file-share")
                .submenu(share_entries, s.share_open)
                .on_submenu(|s: &mut BarApp, open| s.share_open = open),
        )
        .item(MenuItem::new("Save").key("file-save").on_select_tx(|s: &mut BarApp, tx| {
            s.selected.push("file-save".into());
            s.open = None;
            if let Some(target) = s.focus_on_save {
                tx.focus(target, true);
            }
        }));

    let edit = Menu::new("edit")
        .label("Edit commands")
        .item(MenuItem::new("Undo").key("edit-undo").on_select(|s: &mut BarApp| {
            s.selected.push("edit-undo".into());
            s.open = None;
        }))
        .item(MenuItem::new("Redo").key("edit-redo").on_select(|s: &mut BarApp| {
            s.selected.push("edit-redo".into());
            s.open = None;
        }));

    let view_menu = Menu::new("view")
        .standard()
        .placement(Placement::BottomEnd)
        .min_width(180.0)
        .item(MenuItem::new("Zoom In").key("view-zoom").on_select(|s: &mut BarApp| {
            s.selected.push("view-zoom".into());
        }));

    let custom_view_trigger =
        row().key("custom-view-btn").h(24.0).px(8.0).center_y().child(text("View"));

    let bar = Menubar::new("main-bar")
        .label("Application menu")
        .control_size(ControlSize::Regular)
        .gap(4.0)
        .open(s.open.as_deref())
        .non_blocking_dismiss(s.non_blocking)
        .wheel_dismiss_outside(s.wheel_dismiss)
        .on_open_change_tx(|s: &mut BarApp, open: Option<&str>, tx| {
            s.open = open.map(str::to_owned);
            s.changes.push(s.open.clone());
            s.last_tx_kfo = Some(tx.keyboard_focus_only());
            s.tx_announced = true;
            if open.is_none() && s.blur_on_close {
                tx.blur();
            }
            tx.instant();
        })
        .menu(MenubarMenu::new("File", file))
        .menu(MenubarMenu::new("Edit", edit))
        .menu(MenubarMenu::placeholder("format", "Format").help("Formatting comes later"))
        .menu(
            MenubarMenu::new("Tools", Menu::new("tools"))
                .disabled(true)
                .help("Tools coming soon"),
        )
        .menu(MenubarMenu::new("View", view_menu).trigger(custom_view_trigger).help("View options"))
        .build(&k, &mut layer);

    let canvas = col()
        .key("scroller")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(
            el().key("canvas")
                .w_full()
                .h(900.0)
                .on_press(|s: &mut BarApp| s.canvas_clicks += 1)
                .on_secondary_press(|s: &mut BarApp, _, _| s.canvas_secondary += 1)
                .on_middle_press(|s: &mut BarApp| s.canvas_middle += 1),
        );

    let body = col()
        .w_full()
        .h_full()
        .child(row().w_full().h(36.0).px(12.0).center_y().child(bar))
        .child(canvas)
        .children(s.keyboard_focus_only.then(|| {
            el().key("opt-in-btn")
                .role("button")
                .label("Opt in")
                .absolute(420.0, 160.0)
                .size(120.0, 28.0)
                .focusable(true)
                .focus_on_press()
        }));
    let tree = root(body, layer);
    if s.rtl { tree.dir(Direction::Rtl) } else { tree }
}

fn make_rt(state: BarApp) -> Runtime<BarApp> {
    let mut rt = Runtime::new(state, bar_view, (640.0, 480.0), Env::new(true, 1.0));
    rt.set_full_keyboard_access(true);
    rt.set_wheel_glide(false);
    settle(&mut rt);
    rt
}

#[test]
fn click_opens_toggles_and_hover_switches_enabled_siblings_only() {
    let mut rt = make_rt(BarApp::default());

    // Hovering while closed never opens a menu.
    let (fx, fy) = rt.find("file-trigger").unwrap();
    let (ex, ey) = rt.find("edit-trigger").unwrap();
    let (fmt_x, fmt_y) = rt.find("format-trigger").unwrap();
    let (vx, vy) = rt.find("view-trigger").unwrap();
    rt.pointer_move(ex, ey);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert!(rt.state.changes.is_empty());

    // Move to File and click: opens immediately on pointer down without showing a keyboard ring.
    rt.pointer_move(fx, fy);
    settle(&mut rt);
    rt.pointer_down(fx, fy);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.tx_announced);
    assert!(live_el(&rt, "file-menu").is_some());
    assert!(live_el(&rt, "main-bar-scrim").is_some());
    assert!(!focused_visible(&rt), "pointer open must not show keyboard focus ring");
    rt.pointer_up(fx, fy);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"), "pointer up must not double-toggle");

    // Hovering Edit switches immediately without a second click.
    rt.pointer_move(ex, ey);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert!(live_el(&rt, "file-menu").is_none());
    assert!(live_el(&rt, "edit-menu").is_some());
    assert!(!focused_visible(&rt), "hover switch must not show keyboard focus ring");

    // Hovering disabled Format placeholder keeps Edit open.
    rt.pointer_move(fmt_x, fmt_y);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));

    // Hovering custom View trigger switches to View and preserves its standard Menu min_width.
    rt.pointer_move(vx, vy);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("view"));
    let view_rect = live_el(&rt, "view-menu").unwrap().rect;
    assert!(view_rect[2] >= 180.0 - 0.1, "Menu::min_width must be preserved: {view_rect:?}");

    // Clicking the currently open trigger toggles it closed.
    click_key(&mut rt, "view-trigger");
    assert_eq!(rt.state.open, None);
    assert!(live_el(&rt, "view-menu").is_none());
    assert!(live_el(&rt, "main-bar-scrim").is_none());
}

#[test]
fn pointer_already_resting_on_sibling_does_not_hijack_programmatic_open() {
    let mut rt = make_rt(BarApp::default());
    let (ex, ey) = rt.find("edit-trigger").unwrap();
    rt.pointer_move(ex, ey);
    settle(&mut rt);

    rt.update(|s, _| s.open = Some("file".into()));
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.changes.is_empty(), "resting pointer must not fire a spurious hover switch");
}

#[test]
fn outside_clicks_dismiss_and_swallow_by_default_while_sibling_click_switches() {
    let mut rt = make_rt(BarApp { open: Some("file".into()), share_open: true, ..Default::default() });

    // Clicking directly on sibling Edit trigger without prior hover switches in one click and
    // closes open controlled submenus.
    click_key(&mut rt, "edit-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert!(!rt.state.share_open);
    assert_eq!(rt.state.canvas_clicks, 0);

    // Clicking a separator or disabled row inside the open menu does NOT dismiss it.
    rt.update(|s, _| s.open = Some("file".into()));
    settle(&mut rt);
    click_key(&mut rt, "file-sep");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    click_key(&mut rt, "file-disabled");
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    // Primary click outside dismisses and swallows.
    rt.pointer_down(500.0, 300.0);
    rt.pointer_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.canvas_clicks, 0);

    // Secondary click outside dismisses and swallows.
    rt.update(|s, _| s.open = Some("file".into()));
    settle(&mut rt);
    rt.secondary_down(500.0, 300.0);
    rt.secondary_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.canvas_secondary, 0);

    // Middle click outside dismisses and swallows.
    rt.update(|s, _| s.open = Some("file".into()));
    settle(&mut rt);
    rt.button_down(500.0, 300.0, PointerButton::Middle);
    rt.button_up(500.0, 300.0, PointerButton::Middle);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.canvas_middle, 0);

    // Clicking a disabled placeholder while open dismisses rather than opening the placeholder.
    rt.update(|s, _| s.open = Some("file".into()));
    settle(&mut rt);
    click_key(&mut rt, "format-trigger");
    assert_eq!(rt.state.open, None);
}

#[test]
fn non_blocking_dismiss_passes_outside_clicks_through_and_keeps_menu_and_triggers_live() {
    let mut rt = make_rt(BarApp {
        open: Some("file".into()),
        share_open: true,
        non_blocking: true,
        ..Default::default()
    });
    assert!(live_el(&rt, "main-bar-scrim").is_none());

    // Clicking a disabled row inside the menu keeps it open.
    click_key(&mut rt, "file-disabled");
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    // Clicking an item inside an open submenu selects it without premature outside dismissal.
    click_key(&mut rt, "share-mail");
    assert_eq!(rt.state.selected, vec!["share-mail"]);
    assert!(!rt.state.share_open);
    assert_eq!(rt.state.open, None);

    // Clicking sibling trigger switches directly.
    rt.update(|s, _| {
        s.open = Some("file".into());
        s.changes.clear();
    });
    settle(&mut rt);
    click_key(&mut rt, "edit-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert_eq!(rt.state.changes, vec![Some("edit".into())]);

    // Clicking active trigger toggles closed exactly once.
    rt.state.changes.clear();
    click_key(&mut rt, "edit-trigger");
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.changes, vec![None]);

    // Outside Back/Forward/Other buttons leave the menu open, matching the blocking scrim.
    rt.update(|s, _| s.open = Some("file".into()));
    settle(&mut rt);
    for btn in [PointerButton::Back, PointerButton::Forward, PointerButton::Other(6)] {
        rt.button_down(500.0, 300.0, btn);
        rt.button_up(500.0, 300.0, btn);
        settle(&mut rt);
        assert_eq!(rt.state.open.as_deref(), Some("file"), "outside {btn:?} must keep menu open");
    }

    // Clicking outside canvas dismisses AND passes the click through to the canvas.
    rt.pointer_down(500.0, 300.0);
    rt.pointer_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.canvas_clicks, 1);
}

#[test]
fn wheel_dismiss_outside_dismisses_and_forwards_scroll_when_enabled() {
    let scroll_y = |rt: &Runtime<BarApp>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("canvas"))
            .map_or(-1.0, |e| e.scrolled[1])
    };

    // Default (false): outside wheel stays swallowed and menu remains open.
    let mut rt = make_rt(BarApp { open: Some("file".into()), ..Default::default() });
    rt.wheel(500.0, 300.0, -80.0);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(scroll_y(&rt), 0.0);

    // Enabled (true): outside wheel dismisses and scrolls canvas underneath.
    rt.update(|s, _| s.wheel_dismiss = true);
    settle(&mut rt);
    rt.wheel(500.0, 300.0, -80.0);
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert!(scroll_y(&rt) > 0.0, "expected canvas to scroll after wheel dismiss");
}

#[test]
fn keyboard_navigation_skips_disabled_respects_submenus_and_escape_order() {
    let mut rt = make_rt(BarApp::default());

    // Focus File trigger; Right steps across enabled triggers skipping disabled Format/Tools.
    rt.update(|_, tx| tx.focus("file-trigger", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));

    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-button"));

    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("custom-view-btn"));

    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));

    // Up opens File focused on its last enabled item (`file-save`).
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-save"));

    // Right on a plain item steps to Edit and focuses its first item (`edit-undo`).
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-undo"));

    // Right skips disabled Format and Tools to open View.
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("view"));
    assert_eq!(focused_key(&rt).as_deref(), Some("view-zoom"));

    // Left wraps back to Edit, then File.
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-new"));

    // Navigate to Share submenu trigger (skips disabled item) and open with Right instead of
    // switching to Edit.
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.share_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("share-mail"));

    // Left inside Share closes only the submenu and returns focus to Share.
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(!rt.state.share_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));

    // Open two nested submenus: Escape peels them off innermost-first, then closes File and
    // restores focus to File's trigger with a keyboard ring.
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("share-cloud"));
    press_key(&mut rt, Key::Right);
    assert!(rt.state.cloud_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("cloud-drive"));

    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.cloud_open);
    assert!(rt.state.share_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("share-cloud"));

    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.share_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));

    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));
}

#[test]
fn escape_closes_hover_opened_innermost_submenu_even_when_focus_is_in_parent_menu() {
    let mut rt = make_rt(BarApp {
        open: Some("file".into()),
        share_open: true,
        cloud_open: true,
        ..Default::default()
    });
    rt.update(|_, tx| tx.focus("file-new", true));
    settle(&mut rt);

    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.cloud_open);
    assert!(rt.state.share_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.share_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
}

#[test]
fn rtl_swaps_left_and_right_stepping_and_submenu_arrows() {
    let mut rt = make_rt(BarApp { rtl: true, ..Default::default() });
    rt.update(|_, tx| tx.focus("file-trigger", true));
    settle(&mut rt);

    // Open File with Enter.
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-new"));

    // In RTL, Left is forward (File -> Edit -> View).
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("view"));

    // Right is backward (View -> Edit -> File).
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    // In RTL, Left on Share opens its submenu and Right closes it back to Share.
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));
    press_key(&mut rt, Key::Left);
    assert!(rt.state.share_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    press_key(&mut rt, Key::Right);
    assert!(!rt.state.share_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
}

#[test]
fn disabled_placeholder_shows_help_tooltip_and_rejects_open_key() {
    let mut rt = make_rt(BarApp { open: Some("format".into()), ..Default::default() });
    assert!(live_el(&rt, "format-menu").is_none(), "disabled slot must never open");
    assert!(live_el(&rt, "main-bar-scrim").is_none());

    // Hovering disabled Format shows its tooltip after help_delay.
    let (x, y) = rt.find("format-trigger").unwrap();
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(rt.help_delay + 0.05);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Formatting comes later"));

    // Unknown open key leaves all menus closed.
    rt.update(|s, _| s.open = Some("does-not-exist".into()));
    settle(&mut rt);
    assert!(live_el(&rt, "main-bar-scrim").is_none());
}

#[test]
fn single_enabled_menu_left_right_stays_open_without_spurious_change() {
    #[derive(Default)]
    struct Single {
        open: Option<String>,
        changes: usize,
    }
    fn view(s: &Single, _: &mut Cx<Single>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let bar = Menubar::new("solo")
            .open(s.open.as_deref())
            .on_open_change(|s: &mut Single, open| {
                s.open = open.map(str::to_owned);
                s.changes += 1;
            })
            .menu(MenubarMenu::new("File", Menu::new("file").item(MenuItem::new("New").key("n"))))
            .menu(MenubarMenu::placeholder("help", "Help"))
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(bar), layer)
    }
    let mut rt = Runtime::new(Single { open: Some("file".into()), changes: 0 }, view, (320.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(rt.state.changes, 0);
}

#[test]
fn accessibility_tree_exposes_menubar_direct_menuitems_states_and_menu_names() {
    let mut rt = make_rt(BarApp { open: Some("file".into()), ..Default::default() });
    let tree = rt.accessibility_json();
    let bar = find_a11y(&tree, "main-bar").expect("menubar node");
    assert_eq!(bar["role"], "menu-bar");
    assert_eq!(bar["name"], "Application menu");

    // Presentational anchor wrappers (`*-trigger`) are omitted so `menu-item` triggers are direct
    // children of `menu-bar`.
    let children = bar["children"].as_array().expect("menubar children");
    let keys: Vec<Option<&str>> = children.iter().map(|c| c.get("key").and_then(|k| k.as_str())).collect();
    assert_eq!(
        keys,
        vec![
            Some("file-button"),
            Some("edit-button"),
            Some("format-button"),
            Some("tools-button"),
            Some("custom-view-btn"),
        ]
    );
    for child in children {
        assert_eq!(child["role"], "menu-item");
        assert_eq!(child["hasPopup"], "menu");
    }

    assert!(has_state(&children[0], "expanded"));
    assert_eq!(children[0]["controls"], rune::rune_json::json!(["file-menu"]));
    assert!(!has_state(&children[1], "expanded"));
    assert!(has_state(&children[2], "disabled"));
    assert!(children[2].get("controls").is_none());

    // Open menu inherits slot label when `Menu::label` is unset.
    let file_menu = find_a11y(&tree, "file-menu").expect("file menu");
    assert_eq!(file_menu["role"], "menu");
    assert_eq!(file_menu["name"], "File");

    // Explicit `Menu::label` overrides the slot label.
    rt.update(|s, _| s.open = Some("edit".into()));
    settle(&mut rt);
    let tree2 = rt.accessibility_json();
    let edit_menu = find_a11y(&tree2, "edit-menu").expect("edit menu");
    assert_eq!(edit_menu["name"], "Edit commands");

    // Web mirror exposes `menubar` and direct `menuitem` roles without `*-trigger` wrappers.
    let web = rt.a11y_json();
    let web_nodes: Vec<rune::rune_json::Value> = rune::rune_json::parse_owned(&web).expect("valid web mirror json").into_array().expect("json array");
    let bar_idx = web_nodes
        .iter()
        .position(|n| n.get("i").and_then(|v| v.as_str()) == Some("main-bar") && n.get("o").and_then(|v| v.as_str()) == Some("menubar"))
        .unwrap_or_else(|| panic!("missing menubar in web mirror: {web}"));
    assert!(
        web_nodes.iter().all(|n| {
            n.get("i").and_then(|v| v.as_str()).is_none_or(|id| !id.ends_with("-trigger"))
                && n.get("p").and_then(|v| v.as_str()).is_none_or(|p| !p.ends_with("-trigger"))
        }),
        "anchor wrapper must be omitted in web mirror: {web}"
    );
    let direct_items: Vec<&str> = web_nodes
        .iter()
        .filter(|n| n.get("a").and_then(|v| v.as_u64()) == Some(bar_idx as u64) && n.get("o").and_then(|v| v.as_str()) == Some("menuitem"))
        .filter_map(|n| n.get("t").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(direct_items, vec!["File", "Edit", "Format", "Tools", "View"]);
}

#[test]
fn keyboard_focus_only_pointer_dismiss_drops_focus_and_preserves_window_shortcuts() {
    let mut rt = make_rt(BarApp { keyboard_focus_only: true, ..Default::default() });
    rt.on_key = Some(|s, ev, _| {
        s.window_keys.push(ev.key.clone());
        false
    });

    // Pointer open + re-click active trigger (blocking scrim) drops focus so Space hits window on_key.
    click_key(&mut rt, "file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(rt.state.last_tx_kfo, Some(true));
    click_key(&mut rt, "file-trigger");
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt), None, "re-clicking active trigger must drop focus");
    press_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.open, None, "Space must not reopen menubar trigger after pointer dismiss");
    assert_eq!(rt.state.window_keys, vec![Key::Text(" ".into())]);

    // Primary, secondary, middle, wheel, and disabled-placeholder clicks on scrim all drop focus.
    click_key(&mut rt, "file-trigger");
    rt.pointer_down(500.0, 300.0);
    rt.pointer_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    click_key(&mut rt, "file-trigger");
    rt.secondary_down(500.0, 300.0);
    rt.secondary_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    // Even after arrowing inside the menu (keyboard modality), middle/wheel/re-click drop focus.
    click_key(&mut rt, "file-trigger");
    press_key(&mut rt, Key::Down);
    assert!(focused_visible(&rt));
    rt.button_down(500.0, 300.0, PointerButton::Middle);
    rt.button_up(500.0, 300.0, PointerButton::Middle);
    settle(&mut rt);
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    rt.update(|s, _| s.wheel_dismiss = true);
    settle(&mut rt);
    click_key(&mut rt, "file-trigger");
    press_key(&mut rt, Key::Down);
    rt.wheel(500.0, 300.0, -80.0);
    settle(&mut rt);
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    click_key(&mut rt, "file-trigger");
    press_key(&mut rt, Key::Down);
    click_key(&mut rt, "file-trigger");
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    click_key(&mut rt, "file-trigger");
    click_key(&mut rt, "format-trigger");
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    // Selecting a menu item by pointer (same-frame and split down/up) drops focus without tx.blur().
    click_key(&mut rt, "file-trigger");
    click_key(&mut rt, "file-new");
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt), None, "same-frame pointer item select must drop focus");

    click_key(&mut rt, "file-trigger");
    let (nx, ny) = rt.find("file-new").unwrap();
    rt.pointer_move(nx, ny);
    settle(&mut rt);
    rt.pointer_down(nx, ny);
    rt.frame(0.0);
    rt.pointer_up(nx, ny);
    settle(&mut rt);
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    // Hover-switching to a sibling menu and selecting an item by pointer drops focus.
    click_key(&mut rt, "file-trigger");
    let (ex, ey) = rt.find("edit-trigger").unwrap();
    rt.pointer_move(ex, ey);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    click_key(&mut rt, "edit-undo");
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    // Selecting a submenu item by pointer drops focus.
    click_key(&mut rt, "file-trigger");
    rt.update(|s, _| s.share_open = true);
    settle(&mut rt);
    let (sx, sy) = rt.find("share-mail").unwrap();
    rt.pointer_move(sx, sy);
    settle(&mut rt);
    click_key(&mut rt, "share-mail");
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    // Non-blocking dismiss: trigger re-click and canvas click drop focus; focus_on_press keeps focus.
    rt.update(|s, _| s.non_blocking = true);
    settle(&mut rt);
    click_key(&mut rt, "file-trigger");
    click_key(&mut rt, "file-trigger");
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    click_key(&mut rt, "file-trigger");
    rt.pointer_down(500.0, 300.0);
    rt.pointer_up(500.0, 300.0);
    settle(&mut rt);
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));
    assert_eq!(rt.state.canvas_clicks, 1);

    click_key(&mut rt, "file-trigger");
    click_key(&mut rt, "opt-in-btn");
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-in-btn"));
}

#[test]
fn keyboard_focus_only_preserves_keyboard_return_explicit_focus_and_tx_blur_override() {
    let mut rt = make_rt(BarApp { keyboard_focus_only: true, ..Default::default() });

    // Keyboard open + Escape still returns focus to the trigger with its keyboard ring.
    rt.update(|_, tx| tx.focus("file-trigger", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));

    // Keyboard open + Enter on an item still returns focus to the trigger with its ring.
    press_key(&mut rt, Key::Enter);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));

    // Pointer open + Escape returns focus to the trigger with its ring.
    rt.update(|_, tx| tx.blur());
    settle(&mut rt);
    click_key(&mut rt, "file-trigger");
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));

    // Explicit tx.focus inside an item's on_select_tx wins over pointer-dismiss drop.
    rt.update(|s, tx| {
        s.focus_on_save = Some("edit-trigger");
        tx.blur();
    });
    settle(&mut rt);
    click_key(&mut rt, "file-trigger");
    click_key(&mut rt, "file-save");
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-button"));
    assert!(focused_visible(&rt));

    // Without Cx::keyboard_focus_only(), pointer re-click keeps returning focus unless on_open_change_tx blurs.
    let mut default_rt = make_rt(BarApp::default());
    click_key(&mut default_rt, "file-trigger");
    assert_eq!(default_rt.state.last_tx_kfo, Some(false));
    click_key(&mut default_rt, "file-trigger");
    assert_eq!(focused_key(&default_rt).as_deref(), Some("file-button"));
    assert!(!focused_visible(&default_rt));

    default_rt.update(|s, _| s.blur_on_close = true);
    settle(&mut default_rt);
    click_key(&mut default_rt, "file-trigger");
    click_key(&mut default_rt, "file-trigger");
    assert_eq!(focused_key(&default_rt), None, "tx.blur() in on_open_change_tx must beat scrim return_focus");

    default_rt.update(|s, _| s.non_blocking = true);
    settle(&mut default_rt);
    click_key(&mut default_rt, "file-trigger");
    click_key(&mut default_rt, "file-trigger");
    assert_eq!(focused_key(&default_rt), None, "tx.blur() in on_open_change_tx must beat trigger return_focus");
}

#[test]
fn keyboard_focus_only_empty_menu_and_opt_in_trigger_focus_policy() {
    #[derive(Default)]
    struct Edge {
        open: Option<String>,
    }
    fn view(s: &Edge, cx: &mut Cx<Edge>) -> El {
        cx.keyboard_focus_only();
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let opt_in = row().key("opt-custom-btn").h(24.0).px(8.0).center_y().focus_on_press().child(text("Opt"));
        let bar = Menubar::new("edge-bar")
            .open(s.open.as_deref())
            .on_open_change(|s: &mut Edge, open| s.open = open.map(str::to_owned))
            .menu(MenubarMenu::new("Empty", Menu::new("empty")))
            .menu(
                MenubarMenu::new("Opt", Menu::new("opt").item(MenuItem::new("Go").key("opt-go").on_select(|s: &mut Edge| s.open = None)))
                    .trigger(opt_in),
            )
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(bar), layer)
    }
    let mut rt = Runtime::new(Edge::default(), view, (360.0, 200.0), Env::new(true, 1.0));
    rt.set_full_keyboard_access(true);
    settle(&mut rt);

    // Empty menu opened by pointer does not focus its trigger under Cx::keyboard_focus_only().
    click_key(&mut rt, "empty-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("empty"));
    assert_eq!(focused_key(&rt), None);
    click_key(&mut rt, "empty-trigger");
    assert_eq!((rt.state.open.as_deref(), focused_key(&rt)), (None, None));

    // Empty menu opened by keyboard still focuses its trigger with a keyboard ring.
    rt.update(|_, tx| tx.focus("empty-trigger", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.open.as_deref(), Some("empty"));
    assert_eq!(focused_key(&rt).as_deref(), Some("empty-button"));
    assert!(focused_visible(&rt));
    press_key(&mut rt, Key::Escape);

    // Custom trigger opted in with focus_on_press() still receives focus on pointer re-click.
    rt.update(|_, tx| tx.blur());
    settle(&mut rt);
    click_key(&mut rt, "opt-trigger");
    click_key(&mut rt, "opt-trigger");
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-custom-btn"));
}
#[test]
fn held_press_and_slide_switches_menus_and_keeps_hover_open() {
    let mut rt = make_rt(BarApp::default());
    let (fx, fy) = rt.find("file-trigger").unwrap();
    let (ex, ey) = rt.find("edit-trigger").unwrap();

    // Press down on File and KEEP the primary button held while sliding to Edit and back.
    rt.pointer_move(fx, fy);
    settle(&mut rt);
    rt.pointer_down(fx, fy);
    settle(&mut rt);
    assert!(rt.pressing(), "primary button remains held");
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    rt.pointer_move(ex, ey);
    settle(&mut rt);
    assert!(rt.pressing(), "primary button still held during slide");
    assert_eq!(rt.state.open.as_deref(), Some("edit"), "held press-and-slide must switch File -> Edit");
    assert!(live_el(&rt, "edit-menu").is_some());

    // Sliding back to File while still held switches back without needing release first.
    rt.pointer_move(fx, fy);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"), "held press-and-slide must switch Edit -> File");

    // Releasing on Edit after sliding does not close the switched menu.
    rt.pointer_move(ex, ey);
    settle(&mut rt);
    rt.pointer_up(ex, ey);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
}

#[test]
fn held_press_and_drag_opens_submenu_and_nested_submenu() {
    let mut rt = make_rt(BarApp::default());
    let (fx, fy) = rt.find("file-trigger").unwrap();

    // Press down on File and keep the primary button held while dragging to Share.
    rt.pointer_move(fx, fy);
    settle(&mut rt);
    rt.pointer_down(fx, fy);
    settle(&mut rt);
    assert!(rt.pressing(), "primary button remains held");
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    let (sx, sy) = rt.find("file-share").unwrap();
    rt.pointer_move(sx, sy);
    rt.frame(0.05);
    assert!(!rt.state.share_open, "brief pass while held must still wait for hover delay");
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.pressing(), "primary button still held over Share");
    assert!(rt.state.share_open, "resting on submenu row while held must open it");
    assert!(live_el(&rt, "share-mail").is_some());

    // Dragging into the open submenu onto a nested submenu row opens it while still held.
    let (cx, cy) = rt.find("share-cloud").unwrap();
    rt.pointer_move(cx, cy);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.pressing(), "primary button still held over Cloud");
    assert!(rt.state.cloud_open, "resting on nested submenu row while held must open it");
    assert!(live_el(&rt, "cloud-drive").is_some());

    // Dragging to a plain sibling row and resting closes the open submenu while still held.
    let (nx, ny) = rt.find("file-new").unwrap();
    rt.pointer_move(nx, ny);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(!rt.state.share_open, "resting on sibling row while held must close submenu");

    // Dragging back onto Share reopens it, and releasing there leaves both menus open.
    rt.pointer_move(sx, sy);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.share_open);
    rt.pointer_up(sx, sy);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.share_open);
}
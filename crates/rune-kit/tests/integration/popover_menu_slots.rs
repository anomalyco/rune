use rune::{Cx, El, Env, Key, KeyEvent, Mods, PointerPress, Runtime, col, el, row, text};
use rune_kit::{Kit, Menu, MenuEntry, MenuItem, Popover, Progress, context_menu, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find<S>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key `{key}`"))
}

fn find_under<S>(rt: &Runtime<S>, parent_key: &str, child_key: &str) -> rune::runtime::ElementInfo {
    let prefix = format!("{}/", find(rt, parent_key).path);
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(child_key) && e.path.starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing child `{child_key}` under `{parent_key}`"))
}

#[test]
fn popover_width_min_width_and_max_width_override_default_clamp() {
    #[derive(Clone, Copy)]
    struct Case {
        body_w: f32,
        min_w: Option<f32>,
        max_w: Option<f32>,
        width: Option<f32>,
    }

    fn view(c: &Case, _: &mut Cx<Case>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut pop = Popover::new("pop")
            .trigger(el().key("trig").size(40.0, 20.0))
            .padding(0.0)
            .child(el().key("inner").w(c.body_w).h(24.0))
            .open(true);
        if let Some(w) = c.min_w {
            pop = pop.min_width(w);
        }
        if let Some(w) = c.max_w {
            pop = pop.max_width(w);
        }
        if let Some(w) = c.width {
            pop = pop.width(w);
        }
        let trigger = pop.build(&k, &mut layer);
        root(col().w_full().h_full().padding(20.0).child(trigger), layer)
    }

    let measure = |case: Case| -> f32 {
        let mut rt = Runtime::new(case, view, (640.0, 400.0), Env::new(true, 1.0));
        settle(&mut rt);
        find(&rt, "pop-content").target[2]
    };

    // Unconfigured defaults stay clamped to PopoverMetrics (200..320).
    assert!((measure(Case { body_w: 80.0, min_w: None, max_w: None, width: None }) - 200.0).abs() < 0.5);
    assert!((measure(Case { body_w: 500.0, min_w: None, max_w: None, width: None }) - 320.0).abs() < 0.5);

    // Public Popover::width allows both narrower (< 200) and wider (> 320) fixed surfaces.
    assert!((measure(Case { body_w: 80.0, min_w: None, max_w: None, width: Some(150.0) }) - 150.0).abs() < 0.5);
    assert!((measure(Case { body_w: 80.0, min_w: None, max_w: None, width: Some(340.0) }) - 340.0).abs() < 0.5);
    // width overrides min_width and max_width.
    assert!((measure(Case { body_w: 80.0, min_w: Some(120.0), max_w: Some(400.0), width: Some(260.0) }) - 260.0).abs() < 0.5);

    // min_width lets compact swatch popovers shrink below 200 pt and expand past 320 pt when higher.
    assert!((measure(Case { body_w: 140.0, min_w: Some(120.0), max_w: None, width: None }) - 140.0).abs() < 0.5);
    assert!((measure(Case { body_w: 80.0, min_w: Some(120.0), max_w: None, width: None }) - 120.0).abs() < 0.5);
    assert!((measure(Case { body_w: 80.0, min_w: Some(360.0), max_w: None, width: None }) - 360.0).abs() < 0.5);

    // max_width allows wider popovers (> 320) and narrow caps (< 200) without getting stuck at 200.
    assert!((measure(Case { body_w: 420.0, min_w: None, max_w: Some(360.0), width: None }) - 360.0).abs() < 0.5);
    assert!((measure(Case { body_w: 240.0, min_w: None, max_w: Some(160.0), width: None }) - 160.0).abs() < 0.5);
    assert!((measure(Case { body_w: 130.0, min_w: Some(100.0), max_w: Some(160.0), width: None }) - 130.0).abs() < 0.5);
}

#[test]
fn menu_max_width_clamps_long_descriptions_and_preserves_default_unbounded() {
    #[derive(Clone, Copy)]
    struct Case {
        max_w: Option<f32>,
        standard: bool,
        context: bool,
    }

    const LONG_DESC: &str = "Synchronise every workspace index, cached symbol table, and background task across devices";

    fn view(c: &Case, _: &mut Cx<Case>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut menu = if c.context {
            context_menu("m", el().size(120.0, 40.0), Some(PointerPress { x: 40.0, y: 20.0 }))
        } else {
            Menu::new("m").trigger(text("Menu")).open(true)
        };
        if c.standard {
            menu = menu.standard();
        }
        if let Some(w) = c.max_w {
            menu = menu.max_width(w);
        }
        let body = menu
            .item(MenuItem::new("Sync workspace").key("sync").description(LONG_DESC).shortcut("Ctrl+S"))
            .item(MenuItem::new("Quit").key("quit").shortcut("Ctrl+Q"))
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(body), layer)
    }

    // Default (no max_width) grows past 220 pt to fit the long description.
    let mut rt_unbounded = Runtime::new(Case { max_w: None, standard: false, context: false }, view, (900.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt_unbounded);
    let unbounded_w = find(&rt_unbounded, "m-menu").rect[2];
    assert!(unbounded_w > 300.0, "default menu should grow to fit long description, got {unbounded_w}");

    // With max_width(220.0), compact, standard, and context menus clamp to 220 pt and truncate descriptions.
    for case in [
        Case { max_w: Some(220.0), standard: false, context: false },
        Case { max_w: Some(220.0), standard: true, context: false },
        Case { max_w: Some(220.0), standard: false, context: true },
    ] {
        let mut rt = Runtime::new(case, view, (900.0, 400.0), Env::new(true, 1.0));
        settle(&mut rt);
        let surface = find(&rt, "m-menu").rect;
        assert!((surface[2] - 220.0).abs() < 0.5, "surface width should clamp to 220, got {surface:?}");
        let desc = find_under(&rt, "sync", "description");
        assert!(desc.text_cut, "long description should truncate inside max_width(220)");
        let sync_sc = find_under(&rt, "sync", "shortcut").rect;
        let quit_sc = find_under(&rt, "quit", "shortcut").rect;
        assert!(
            sync_sc[0] + sync_sc[2] <= surface[0] + surface[2] + 0.5,
            "shortcut {sync_sc:?} must stay inside clamped surface {surface:?}"
        );
        assert!(
            ((sync_sc[0] + sync_sc[2]) - (quit_sc[0] + quit_sc[2])).abs() < 0.5,
            "shortcuts stay aligned under max_width: {sync_sc:?} vs {quit_sc:?}"
        );
    }

    // max_width narrower than the 160 pt default min_width is honored without also setting min_width.
    let mut rt_narrow = Runtime::new(Case { max_w: Some(120.0), standard: false, context: false }, view, (900.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt_narrow);
    let narrow_w = find(&rt_narrow, "m-menu").rect[2];
    assert!((narrow_w - 120.0).abs() < 0.5, "max_width(120) should not be trapped at 160, got {narrow_w}");
}

#[test]
fn menu_entry_custom_renders_in_root_and_submenu_and_keyboard_skips_non_focusable_rows() {
    #[derive(Default)]
    struct App {
        picked: Option<&'static str>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let progress_row = col()
            .key("custom-progress")
            .px(12.0)
            .py(6.0)
            .gap(4.0)
            .child(text("Indexing…").font(k.ty.small).color(k.c.text_muted))
            .child(Progress::new(Some(0.45)).build(&k));
        let sub_status = row()
            .key("sub-custom-status")
            .px(12.0)
            .py(6.0)
            .child(text("Up to date").font(k.ty.small).color(k.c.text_muted));
        let body = Menu::new("overflow")
            .trigger(text("More"))
            .item(MenuItem::new("First").key("first").on_select(|s: &mut App| s.picked = Some("first")))
            .custom(progress_row)
            .item(
                MenuItem::new("Sync")
                    .key("sync-sub")
                    .submenu(
                        vec![
                            MenuEntry::Custom(sub_status),
                            MenuEntry::Separator,
                            MenuEntry::item(MenuItem::new("Sync now").key("sync-now")),
                        ],
                        true,
                    )
                    .on_select(|s: &mut App| s.picked = Some("sync-sub")),
            )
            .open(true)
            .on_close(|_: &mut App| {})
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(body), layer)
    }

    let mut rt = Runtime::new(App::default(), view, (640.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);

    let first = find(&rt, "first").rect;
    let custom = find(&rt, "custom-progress").rect;
    let second = find(&rt, "sync-sub").rect;
    assert!(custom[3] > 0.0, "custom row should lay out with positive height: {custom:?}");
    assert!(custom[1] >= first[1] + first[3] - 0.5 && second[1] >= custom[1] + custom[3] - 0.5, "custom row sits between items");
    assert!((custom[2] - first[2]).abs() < 0.5, "custom row stretches to match item width: {custom:?} vs {first:?}");

    let sub_custom = find(&rt, "sub-custom-status").rect;
    let sub_item = find(&rt, "sync-now").rect;
    assert!(sub_custom[3] > 0.0 && sub_item[1] >= sub_custom[1] + sub_custom[3] - 0.5, "MenuEntry::Custom lays out inside submenu");

    // Arrow Down skips the non-focusable custom row and lands on `sync-sub`.
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(find(&rt, "first").focused);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(find(&rt, "sync-sub").focused, "Down should skip non-focusable custom row to land on sync-sub");
}

#[test]
fn menu_item_help_shows_tooltip_on_hover_and_respects_description_priority() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let body = Menu::new("files")
            .trigger(text("Files"))
            .item(MenuItem::new("…/menu.rs").key("truncated").help("crates/rune-kit/src/overlays/menu/mod.rs"))
            .item(
                MenuItem::new("Export")
                    .key("with-desc")
                    .description("Save as PDF")
                    .help("Exports the current document"),
            )
            .item(MenuItem::new("Locked").key("disabled-help").disabled(true).help("Read-only workspace"))
            .item(MenuItem::new("Blank").key("blank-help").help("   "))
            .open(true)
            .on_close(|_: &mut ()| {})
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(body), layer)
    }

    let mut rt = Runtime::new((), view, (480.0, 320.0), Env::new(true, 1.0));
    settle(&mut rt);

    let truncated = find(&rt, "truncated");
    assert_eq!(truncated.help.as_deref(), Some("crates/rune-kit/src/overlays/menu/mod.rs"));
    assert_eq!(find(&rt, "with-desc").help.as_deref(), Some("Exports the current document"));
    assert_eq!(find(&rt, "disabled-help").help.as_deref(), Some("Read-only workspace"));
    assert_eq!(find(&rt, "blank-help").help, None, "blank help should not attach a tooltip");

    // Hovering the menu item opens Rune's help tooltip after the hover delay.
    let cx = truncated.rect[0] + truncated.rect[2] * 0.5;
    let cy = truncated.rect[1] + truncated.rect[3] * 0.5;
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    rt.frame(rt.help_delay + 0.1);
    assert_eq!(
        rt.help_tooltip().map(|(t, _)| t),
        Some("crates/rune-kit/src/overlays/menu/mod.rs"),
        "hovering a MenuItem with .help(...) shows its tooltip"
    );

    // Disabled items with .help(...) also show their tooltip on hover.
    let disabled = find(&rt, "disabled-help");
    rt.pointer_move(disabled.rect[0] + disabled.rect[2] * 0.5, disabled.rect[1] + disabled.rect[3] * 0.5);
    rt.frame(0.0);
    rt.frame(rt.help_delay + 0.1);
    assert_eq!(
        rt.help_tooltip().map(|(t, _)| t),
        Some("Read-only workspace"),
        "hovering a disabled MenuItem with .help(...) shows its tooltip"
    );

    // Accessibility: help supplies description when none was set, and explicit description wins.
    let nodes = rune::rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let find_a11y = |name: &str| {
        nodes
            .iter()
            .find(|v| v["t"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("missing a11y node {name:?}: {nodes:?}"))
    };
    assert_eq!(find_a11y("…/menu.rs")["d"].as_str(), Some("crates/rune-kit/src/overlays/menu/mod.rs"));
    assert_eq!(find_a11y("Export")["d"].as_str(), Some("Save as PDF"));
    assert_eq!(find_a11y("Locked")["d"].as_str(), Some("Read-only workspace"));
    assert!(find_a11y("Blank")["d"].is_null());
}

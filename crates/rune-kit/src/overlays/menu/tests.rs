use rune::{Cx, Direction, El, Env, Icon, PointerPress, Runtime, col, el, text};

use crate::{Kit, Menu, MenuEntry, MenuItem, context_menu, root};

static TEST_ICON: Icon = Icon {
    name: "menu-test-icon",
    view: 16.0,
    body: r#"<path d="M2 8H14" stroke="currentColor"/>"#,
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
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key `{key}`"))
}

fn find_under<S>(rt: &Runtime<S>, row_key: &str, child_key: &str) -> Option<rune::runtime::ElementInfo> {
    let prefix = format!("{}/", find_key(rt, row_key).path);
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(child_key) && e.path.starts_with(&prefix))
}

fn shortcut_right<S>(rt: &Runtime<S>, row_key: &str) -> f32 {
    let r = find_under(rt, row_key, "shortcut")
        .unwrap_or_else(|| panic!("missing shortcut in `{row_key}`"))
        .rect;
    r[0] + r[2]
}

fn shortcut_left<S>(rt: &Runtime<S>, row_key: &str) -> f32 {
    find_under(rt, row_key, "shortcut")
        .unwrap_or_else(|| panic!("missing shortcut in `{row_key}`"))
        .rect[0]
}

#[test]
fn mixed_checkable_plain_and_submenu_shortcuts_align_to_one_trailing_edge() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub = vec![MenuEntry::item(MenuItem::new("HTTP/2"))];
        let body = Menu::new("view")
            .trigger(text("View"))
            .item(MenuItem::new("Select All").key("select-all").shortcut("Ctrl+A"))
            .item(MenuItem::new("Show Hidden Files").key("hidden").shortcut("Ctrl+H").checked(true))
            .item(MenuItem::new("Word Wrap").key("wrap").shortcut("Alt+Z").checked(false))
            .item(MenuItem::new("Find").key("find").icon(&TEST_ICON).shortcut("Ctrl+F"))
            .item(MenuItem::new("Format").key("format").description("Reformat file").shortcut("Ctrl+Shift+I"))
            .item(MenuItem::new("HTTP version").key("http").shortcut("HTTP/2").submenu(sub, false))
            .item(MenuItem::new("Refresh").key("refresh"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(body), layer)
    }

    let rt = settled((), view, (640.0, 480.0));
    let row = find_key(&rt, "select-all").rect;
    // Compact row: pr(6) + trailing slot(16) + row gap(8) = 30 pt from row right edge.
    let expected_right = row[0] + row[2] - 30.0;
    for key in ["select-all", "hidden", "wrap", "find", "format", "http"] {
        let right = shortcut_right(&rt, key);
        assert!(
            (right - expected_right).abs() < 0.01,
            "shortcut in `{key}` ended at x={right}, expected {expected_right}"
        );
    }

    // Check indicator, submenu chevron slot, and plain trailing slots share the same x column.
    let ind_x = find_under(&rt, "hidden", "indicator").unwrap().rect[0];
    let wrap_ind_x = find_under(&rt, "wrap", "indicator").unwrap().rect[0];
    let plain_slot_x = find_under(&rt, "select-all", "trailing-slot").unwrap().rect[0];
    let refresh_slot_x = find_under(&rt, "refresh", "trailing-slot").unwrap().rect[0];
    let chevron_x = find_under(&rt, "http", "chevron").unwrap().rect[0];
    assert!((wrap_ind_x - ind_x).abs() < 0.01);
    assert!((plain_slot_x - ind_x).abs() < 0.01);
    assert!((refresh_slot_x - ind_x).abs() < 0.01);
    assert!((chevron_x - ind_x).abs() < 0.01);
}

#[test]
fn standard_appearance_and_context_menu_align_shortcuts_across_mixed_items() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let std_menu = Menu::new("std")
            .standard()
            .trigger(text("Standard"))
            .item(MenuItem::new("Select All").key("std-plain").shortcut("Ctrl+A"))
            .item(MenuItem::new("Show Hidden").key("std-checked").shortcut("Ctrl+H").checked(true))
            .item(MenuItem::new("Export").key("std-sub").shortcut("Ctrl+E").submenu(vec![MenuEntry::item(MenuItem::new("PDF"))], false))
            .open(true)
            .build(&k, &mut layer);
        let ctx_menu = context_menu("ctx", el().size(200.0, 40.0), Some(PointerPress { x: 320.0, y: 20.0 }))
            .item(MenuItem::new("Select All").key("ctx-plain").shortcut("Ctrl+A"))
            .item(MenuItem::new("Show Hidden").key("ctx-checked").shortcut("Ctrl+H").checked(true))
            .item(MenuItem::new("Export").key("ctx-sub").shortcut("Ctrl+E").submenu(vec![MenuEntry::item(MenuItem::new("PDF"))], false))
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(std_menu).child(ctx_menu), layer)
    }

    let rt = settled((), view, (720.0, 480.0));
    let std_row = find_key(&rt, "std-plain").rect;
    // Standard row: px(8) + trailing slot(16) + row gap(8) = 32 pt from row right edge.
    let std_expected = std_row[0] + std_row[2] - 32.0;
    for key in ["std-plain", "std-checked", "std-sub"] {
        let right = shortcut_right(&rt, key);
        assert!(
            (right - std_expected).abs() < 0.01,
            "standard shortcut in `{key}` ended at x={right}, expected {std_expected}"
        );
    }

    let ctx_row = find_key(&rt, "ctx-plain").rect;
    let ctx_expected = ctx_row[0] + ctx_row[2] - 30.0;
    for key in ["ctx-plain", "ctx-checked", "ctx-sub"] {
        let right = shortcut_right(&rt, key);
        assert!(
            (right - ctx_expected).abs() < 0.01,
            "context menu shortcut in `{key}` ended at x={right}, expected {ctx_expected}"
        );
    }
}

#[test]
fn plain_menu_without_checks_or_submenus_reserves_no_trailing_slot() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let body = Menu::new("edit")
            .trigger(text("Edit"))
            .item(MenuItem::new("Cut").key("cut").shortcut("Ctrl+X"))
            .item(MenuItem::new("Copy").key("copy").shortcut("Ctrl+C"))
            .item(MenuItem::new("Paste").key("paste").shortcut("Ctrl+V"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(body), layer)
    }

    let rt = settled((), view, (480.0, 320.0));
    let row = find_key(&rt, "cut").rect;
    let expected_right = row[0] + row[2] - 6.0;
    for key in ["cut", "copy", "paste"] {
        assert!(find_under(&rt, key, "trailing-slot").is_none(), "plain menu must not add trailing-slot to `{key}`");
        let right = shortcut_right(&rt, key);
        assert!(
            (right - expected_right).abs() < 0.01,
            "plain shortcut in `{key}` ended at x={right}, expected {expected_right}"
        );
    }
}

#[test]
fn nested_submenu_computes_its_own_trailing_slots_independently() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let plain_sub = vec![
            MenuEntry::item(MenuItem::new("PDF").key("sub-pdf").shortcut("Ctrl+1")),
            MenuEntry::item(MenuItem::new("PNG").key("sub-png").shortcut("Ctrl+2")),
        ];
        let mixed_sub = vec![
            MenuEntry::item(MenuItem::new("HTTP/1.1").key("sub-h1").shortcut("1").checked(true)),
            MenuEntry::item(MenuItem::new("HTTP/2").key("sub-h2").shortcut("2")),
        ];
        let body = Menu::new("file")
            .trigger(text("File"))
            .item(MenuItem::new("Save").key("save").shortcut("Ctrl+S"))
            .item(MenuItem::new("Export").key("export").shortcut("Ctrl+E").submenu(plain_sub, true))
            .item(MenuItem::new("Protocol").key("proto").submenu(mixed_sub, true))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(body), layer)
    }

    let rt = settled((), view, (800.0, 480.0));
    // Parent menu reserves 1 trailing slot for its submenu chevrons.
    let save_row = find_key(&rt, "save").rect;
    let parent_expected = save_row[0] + save_row[2] - 30.0;
    assert!((shortcut_right(&rt, "save") - parent_expected).abs() < 0.01);
    assert!((shortcut_right(&rt, "export") - parent_expected).abs() < 0.01);

    // Plain submenu reserves 0 trailing slots.
    let pdf_row = find_key(&rt, "sub-pdf").rect;
    let plain_sub_expected = pdf_row[0] + pdf_row[2] - 6.0;
    assert!(find_under(&rt, "sub-pdf", "trailing-slot").is_none());
    assert!((shortcut_right(&rt, "sub-pdf") - plain_sub_expected).abs() < 0.01);
    assert!((shortcut_right(&rt, "sub-png") - plain_sub_expected).abs() < 0.01);

    // Mixed submenu reserves 1 trailing slot for its checked item.
    let h1_row = find_key(&rt, "sub-h1").rect;
    let mixed_sub_expected = h1_row[0] + h1_row[2] - 30.0;
    assert!((shortcut_right(&rt, "sub-h1") - mixed_sub_expected).abs() < 0.01);
    assert!((shortcut_right(&rt, "sub-h2") - mixed_sub_expected).abs() < 0.01);
}

#[test]
fn rtl_menu_aligns_shortcuts_at_physical_left_trailing_edge() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub = vec![MenuEntry::item(MenuItem::new("Sub"))];
        let body = Menu::new("rtl-view")
            .trigger(text("View"))
            .item(MenuItem::new("Select All").key("select-all").shortcut("Ctrl+A"))
            .item(MenuItem::new("Show Hidden").key("hidden").shortcut("Ctrl+H").checked(true))
            .item(MenuItem::new("Find").key("find").icon(&TEST_ICON).shortcut("Ctrl+F"))
            .item(MenuItem::new("More").key("more").shortcut("Ctrl+M").submenu(sub, false))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(body), layer).dir(Direction::Rtl)
    }

    let rt = settled((), view, (640.0, 480.0));
    let expected_left = shortcut_left(&rt, "hidden");
    for key in ["select-all", "hidden", "find", "more"] {
        let left = shortcut_left(&rt, key);
        assert!(
            (left - expected_left).abs() < 0.01,
            "RTL shortcut in `{key}` started at x={left}, expected {expected_left}"
        );
    }
}

#[test]
fn item_with_both_check_and_submenu_reserves_two_trailing_columns() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let body = Menu::new("both")
            .trigger(text("Menu"))
            .item(MenuItem::new("Both").key("both-item").shortcut("Ctrl+1").checked(true).submenu(vec![MenuEntry::item(MenuItem::new("Option"))], false))
            .item(MenuItem::new("Checked").key("checked-item").shortcut("Ctrl+2").checked(false))
            .item(MenuItem::new("Submenu").key("sub-item").shortcut("Ctrl+3").submenu(vec![MenuEntry::item(MenuItem::new("Option"))], false))
            .item(MenuItem::new("Plain").key("plain-item").shortcut("Ctrl+4"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(body), layer)
    }

    let rt = settled((), view, (640.0, 480.0));
    let row = find_key(&rt, "both-item").rect;
    // pr(6) + chevron(16) + gap(8) + indicator(16) + gap(8) = 54 pt from row right edge.
    let expected_right = row[0] + row[2] - 54.0;
    for key in ["both-item", "checked-item", "sub-item", "plain-item"] {
        let right = shortcut_right(&rt, key);
        assert!(
            (right - expected_right).abs() < 0.01,
            "two-column shortcut in `{key}` ended at x={right}, expected {expected_right}"
        );
    }
}

#[test]
fn narrow_clamped_menu_keeps_shortcuts_aligned_when_labels_truncate() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let body = Menu::new("narrow")
            .trigger(text("View"))
            .item(
                MenuItem::new("A very long plain menu item label that must truncate inside a narrow window")
                    .key("long-plain")
                    .shortcut("Ctrl+A"),
            )
            .item(MenuItem::new("Show Hidden").key("hidden").shortcut("Ctrl+H").checked(true))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(8.0).child(body), layer)
    }

    let rt = settled((), view, (210.0, 300.0));
    let long_label = find_under(&rt, "long-plain", "label").unwrap();
    assert!(long_label.text_cut, "long plain label should truncate in a narrow window");
    let plain_right = shortcut_right(&rt, "long-plain");
    let checked_right = shortcut_right(&rt, "hidden");
    assert!(
        (plain_right - checked_right).abs() < 0.01,
        "truncated plain shortcut ({plain_right}) must align with checked shortcut ({checked_right})"
    );
}
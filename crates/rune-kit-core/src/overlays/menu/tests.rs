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

#[test]
fn context_menu_shortcut_aligns_flush_when_submenu_has_no_shortcut() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let colours = vec![MenuEntry::item(MenuItem::new("Yellow"))];
        let body = context_menu("ctx-align", el().size(200.0, 40.0), Some(PointerPress { x: 160.0, y: 20.0 }))
            .item(MenuItem::new("Add note").key("add-note"))
            .item(MenuItem::new("Colour").key("colour").submenu(colours, false))
            .item(MenuItem::new("Remove strike-through").key("remove").shortcut("⌫"))
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(body), layer)
    }

    let rt = settled((), view, (640.0, 480.0));
    let row = find_key(&rt, "remove").rect;
    let expected_right = row[0] + row[2] - 6.0; // Compact row: pr(6), no trailing slot reserved.
    let right = shortcut_right(&rt, "remove");
    assert!((right - expected_right).abs() < 0.01, "shortcut ended at x={right}, expected {expected_right}");
    let chevron = find_under(&rt, "colour", "chevron").unwrap().rect;
    assert!((right - (chevron[0] + chevron[2])).abs() < 0.01, "shortcut must align with lone submenu chevron");
    assert!(find_under(&rt, "remove", "trailing-slot").is_none());
    assert!(find_under(&rt, "add-note", "trailing-slot").is_none());
}

#[test]
fn standard_menu_aligns_shortcuts_flush_with_lone_accessories() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub = vec![MenuEntry::item(MenuItem::new("PDF"))];
        let std_menu = Menu::new("std-flush")
            .standard()
            .trigger(text("File"))
            .item(MenuItem::new("Open...").key("open").shortcut("Ctrl+O"))
            .item(MenuItem::new("Open recent").key("recent").submenu(sub, false))
            .item(MenuItem::new("Show grid").key("grid").checked(true))
            .item(MenuItem::new("Close tab").key("close").shortcut("Ctrl+W"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(std_menu), layer)
    }

    let rt = settled((), view, (640.0, 480.0));
    let open_row = find_key(&rt, "open").rect;
    let std_expected = open_row[0] + open_row[2] - 8.0; // Standard row: px(8), no trailing slot reserved.
    for key in ["open", "close"] {
        assert!(find_under(&rt, key, "trailing-slot").is_none());
        let right = shortcut_right(&rt, key);
        assert!((right - std_expected).abs() < 0.01, "standard shortcut in `{key}` ended at x={right}, expected {std_expected}");
    }
    let chevron = find_under(&rt, "recent", "chevron").unwrap().rect;
    let ind = find_under(&rt, "grid", "indicator").unwrap().rect;
    assert!((chevron[0] + chevron[2] - std_expected).abs() < 0.01);
    assert!((ind[0] + ind[2] - std_expected).abs() < 0.01);
}

#[test]
fn rtl_menu_aligns_shortcut_flush_with_lone_submenu_chevron() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let colours = vec![MenuEntry::item(MenuItem::new("Yellow"))];
        let rtl_menu = Menu::new("rtl-flush")
            .trigger(text("Edit"))
            .item(MenuItem::new("Add note").key("rtl-note"))
            .item(MenuItem::new("Colour").key("rtl-colour").submenu(colours, false))
            .item(MenuItem::new("Remove strike-through").key("rtl-remove").shortcut("⌫"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(rtl_menu), layer).dir(Direction::Rtl)
    }

    let rt = settled((), view, (640.0, 480.0));
    let rtl_remove = shortcut_left(&rt, "rtl-remove");
    let rtl_chevron = find_under(&rt, "rtl-colour", "chevron").unwrap().rect[0];
    assert!((rtl_remove - rtl_chevron).abs() < 0.01, "RTL shortcut left ({rtl_remove}) must align with chevron ({rtl_chevron})");
    assert!(find_under(&rt, "rtl-remove", "trailing-slot").is_none());
}

#[test]
fn dual_accessory_without_shortcut_keeps_checks_aligned_and_plain_shortcuts_flush() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub = || vec![MenuEntry::item(MenuItem::new("Option"))];
        let flush = Menu::new("dual-flush")
            .trigger(text("Dual Flush"))
            .item(MenuItem::new("Both").key("df-both").checked(true).submenu(sub(), false))
            .item(MenuItem::new("Checked").key("df-checked").checked(true))
            .item(MenuItem::new("Plain").key("df-plain").shortcut("Ctrl+P"))
            .open(true)
            .build(&k, &mut layer);
        let aligned = Menu::new("dual-aligned")
            .trigger(text("Dual Aligned"))
            .item(MenuItem::new("Both").key("da-both").checked(true).submenu(sub(), false))
            .item(MenuItem::new("Checked").key("da-checked").checked(true).shortcut("Ctrl+2"))
            .item(MenuItem::new("Plain").key("da-plain").shortcut("Ctrl+4"))
            .open(true)
            .build(&k, &mut layer);
        let sub_meta = Menu::new("dual-sub-meta")
            .trigger(text("Dual Sub Meta"))
            .item(MenuItem::new("Both").key("ds-both").checked(true).submenu(sub(), false))
            .item(MenuItem::new("Checked").key("ds-checked").checked(true))
            .item(MenuItem::new("Sub").key("ds-sub").shortcut("Ctrl+3").submenu(sub(), false))
            .item(MenuItem::new("Plain").key("ds-plain").shortcut("Ctrl+4"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(flush).child(el().mt(160.0).child(aligned)).child(el().mt(160.0).child(sub_meta)), layer)
    }

    let rt = settled((), view, (720.0, 720.0));
    // (dual=true, meta_check=false, meta_sub=false) -> trailing_slots=0, checkmarks aligned.
    let df_row = find_key(&rt, "df-plain").rect;
    assert!((shortcut_right(&rt, "df-plain") - (df_row[0] + df_row[2] - 6.0)).abs() < 0.01);
    assert!(find_under(&rt, "df-plain", "trailing-slot").is_none());
    assert!(find_under(&rt, "df-plain", "chevron-slot").is_none());
    assert!((find_under(&rt, "df-both", "indicator").unwrap().rect[0] - find_under(&rt, "df-checked", "indicator").unwrap().rect[0]).abs() < 0.01);

    // (dual=true, meta_check=true, meta_sub=false) -> trailing_slots=2, checkmarks + shortcuts aligned.
    let da_row = find_key(&rt, "da-plain").rect;
    let da_expected = da_row[0] + da_row[2] - 54.0;
    assert!((shortcut_right(&rt, "da-checked") - da_expected).abs() < 0.01);
    assert!((shortcut_right(&rt, "da-plain") - da_expected).abs() < 0.01);
    assert!((find_under(&rt, "da-both", "indicator").unwrap().rect[0] - find_under(&rt, "da-checked", "indicator").unwrap().rect[0]).abs() < 0.01);

    // (dual=true, meta_check=false, meta_sub=true) -> trailing_slots=1, checkmarks + chevrons + shortcuts aligned.
    let ds_row = find_key(&rt, "ds-plain").rect;
    let ds_expected = ds_row[0] + ds_row[2] - 30.0;
    assert!((shortcut_right(&rt, "ds-sub") - ds_expected).abs() < 0.01);
    assert!((shortcut_right(&rt, "ds-plain") - ds_expected).abs() < 0.01);
    assert!(find_under(&rt, "ds-plain", "trailing-slot").is_some());
    assert!(find_under(&rt, "ds-plain", "indicator-slot").is_none());
    assert!(find_under(&rt, "ds-checked", "chevron-slot").is_some());
    assert!((find_under(&rt, "ds-both", "indicator").unwrap().rect[0] - find_under(&rt, "ds-checked", "indicator").unwrap().rect[0]).abs() < 0.01);
    let ds_both_chev = find_under(&rt, "ds-both", "chevron").unwrap().rect;
    let ds_sub_chev = find_under(&rt, "ds-sub", "chevron").unwrap().rect;
    assert!((ds_both_chev[0] + ds_both_chev[2] - (ds_row[0] + ds_row[2] - 6.0)).abs() < 0.01);
    assert!((ds_sub_chev[0] - ds_both_chev[0]).abs() < 0.01);
}

#[test]
fn split_build_trigger_and_overlay_escape_clipped_memo_panel_and_close_submenus() {
    use std::cell::Cell;
    use std::rc::Rc;
    use rune::{Key, KeyEvent, Mods};
    use rune::rune_json::Value;
    use crate::Button;

    fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
        if node.get("key").and_then(Value::as_str) == Some(key) {
            return Some(node);
        }
        node.get("children")
            .and_then(Value::as_array)
            .and_then(|kids| kids.iter().find_map(|k| find_a11y(k, key)))
    }

    fn a11y_list<'a>(node: &'a Value, field: &str) -> Vec<&'a str> {
        node.get(field)
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }

    struct App {
        open: bool,
        sub_open: bool,
        picked: Vec<String>,
        memo_builds: Rc<Cell<usize>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let builds = s.memo_builds.clone();
        let open = s.open;
        let kit_memo = k.clone();

        let panel = rune::memo("menu-panel", open, move || {
            builds.set(builds.get() + 1);
            let btn = Button::new("Actions")
                .on_press(|s: &mut App| s.open = !s.open)
                .build(&kit_memo)
                .key("actions-btn");
            let trigger = Menu::new("actions").trigger(btn).open(open).build_trigger(&kit_memo);
            col().pt(12.0).pl(16.0).w(180.0).h(48.0).clip_soft(0.0).child(trigger)
        });

        let mut layer = Vec::new();
        let sub = vec![MenuEntry::item(
            MenuItem::new("Export PDF")
                .key("export-pdf")
                .on_select(|s: &mut App| {
                    s.picked.push("pdf".into());
                    s.open = false;
                }),
        )];
        Menu::new("actions")
            .label("Actions menu")
            .open(s.open)
            .on_close(|s: &mut App| s.open = false)
            .item(MenuItem::new("Rename").key("rename").on_select(|s: &mut App| {
                s.picked.push("rename".into());
                s.open = false;
            }))
            .item(
                MenuItem::new("Export")
                    .key("export")
                    .submenu(sub, s.sub_open)
                    .on_submenu(|s: &mut App, o| s.sub_open = o),
            )
            .item(MenuItem::new("Delete").key("delete"))
            .build_overlay(&k, &mut layer);

        root(col().w_full().h_full().child(panel), layer)
    }

    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App { open: false, sub_open: false, picked: Vec::new(), memo_builds: memo_builds.clone() },
        view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(memo_builds.get(), 1);
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("actions-menu")));

    let closed_a11y = rt.accessibility_json();
    let btn_a11y = find_a11y(&closed_a11y, "actions-btn").expect("trigger button in a11y");
    assert_eq!(btn_a11y["hasPopup"].as_str(), Some("menu"));
    assert!(a11y_list(btn_a11y, "controls").is_empty(), "closed overlay omits dangling controls ref");
    assert!(a11y_list(btn_a11y, "states").contains(&"collapsed"));

    // Click memoized trigger to open root-mounted menu escaping the 48 pt clipped panel.
    let btn_rect = find_key(&rt, "actions-btn").rect;
    rt.pointer_down(btn_rect[0] + 10.0, btn_rect[1] + 10.0);
    rt.pointer_up(btn_rect[0] + 10.0, btn_rect[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.open);
    let open_builds = memo_builds.get();

    let menu_el = find_key(&rt, "actions-menu");
    assert!(menu_el.rect[1] >= btn_rect[1] + btn_rect[3] - 0.5, "menu sits below trigger");
    assert!(menu_el.rect[1] + menu_el.rect[3] > 48.0, "menu extends past clipped panel");
    assert!((menu_el.visible[3] - menu_el.rect[3]).abs() < 0.5, "root menu must not be clipped");
    let open_a11y = rt.accessibility_json();
    let open_btn = find_a11y(&open_a11y, "actions-btn").expect("open trigger button in a11y");
    assert_eq!(a11y_list(open_btn, "controls"), ["actions-menu"]);
    assert!(a11y_list(open_btn, "states").contains(&"expanded"));

    // Opening a controlled submenu inside the overlay does not rebuild the memoized trigger panel.
    rt.update(|s, _| s.sub_open = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(memo_builds.get(), open_builds);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("export-pdf") && !e.exiting));

    // Picking a root item closes controlled submenus, closes menu, and returns focus to trigger.
    let rename = find_key(&rt, "rename").rect;
    rt.pointer_down(rename[0] + 10.0, rename[1] + 10.0);
    rt.pointer_up(rename[0] + 10.0, rename[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open);
    assert!(!rt.state.sub_open, "selecting an item must close open controlled submenus");
    assert_eq!(rt.state.picked, ["rename"]);
    let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_eq!(focused.as_deref(), Some("actions-btn"));

    // Escape closes menu + controlled submenu and returns focus to trigger button.
    rt.update(|s, _| {
        s.open = true;
        s.sub_open = true;
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open);
    assert!(!rt.state.sub_open);
    let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_eq!(focused.as_deref(), Some("actions-btn"));

    // Monolithic Menu::build and split build_trigger + build_overlay emit identical a11y trees.
    fn pair_view(split: &bool, _: &mut Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let btn = Button::new("File").build(&k).key("file-btn");
        let trigger = if *split {
            let t = Menu::new("file").trigger(btn).open(true).build_trigger(&k);
            Menu::new("file")
                .label("File")
                .open(true)
                .item(MenuItem::new("New"))
                .item(MenuItem::new("Revert").disabled(true))
                .build_overlay(&k, &mut layer);
            t
        } else {
            Menu::new("file")
                .label("File")
                .trigger(btn)
                .open(true)
                .item(MenuItem::new("New"))
                .item(MenuItem::new("Revert").disabled(true))
                .build(&k, &mut layer)
        };
        root(col().w_full().h_full().child(trigger), layer)
    }
    let mut mono = Runtime::new(false, pair_view, (400.0, 300.0), Env::new(true, 1.0));
    mono.frame(0.0);
    let mut split = Runtime::new(true, pair_view, (400.0, 300.0), Env::new(true, 1.0));
    split.frame(0.0);
    assert_eq!(split.accessibility_json(), mono.accessibility_json());
}

#[test]
fn split_context_menu_leaves_trigger_unannotated_and_anchors_to_point() {
    use rune::rune_json::Value;

    fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
        if node.get("key").and_then(Value::as_str) == Some(key) {
            return Some(node);
        }
        node.get("children")
            .and_then(Value::as_array)
            .and_then(|kids| kids.iter().find_map(|k| find_a11y(k, key)))
    }

    fn view(point: &Option<PointerPress>, _: &mut Cx<Option<PointerPress>>) -> El {
        let k = Kit::neutral(true);
        let area = el().key("canvas-area").role("button").label("Canvas").size(240.0, 160.0);
        let trigger = context_menu("ctx", area, *point).build_trigger(&k);
        let bare = Menu::new("bare").build_trigger(&k);
        let mut layer = Vec::new();
        context_menu("ctx", el(), *point)
            .item(MenuItem::new("Copy").key("ctx-copy"))
            .on_close(|p: &mut Option<PointerPress>| *p = None)
            .build_overlay(&k, &mut layer);
        root(col().w_full().h_full().child(trigger).child(bare), layer)
    }

    let mut rt = Runtime::new(None, view, (480.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("bare-trigger")));
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("ctx-menu")));
    let closed_tree = rt.accessibility_json();
    let closed_area = find_a11y(&closed_tree, "canvas-area").expect("canvas in a11y");
    assert!(closed_area.get("hasPopup").is_none());
    assert!(closed_area.get("controls").is_none());

    rt.update(|p, _| *p = Some(PointerPress { x: 140.0, y: 90.0 }));
    rt.frame(1.0 / 60.0);
    let open_tree = rt.accessibility_json();
    // Point-anchored modal context menu prunes unrelated background nodes (unlike dropdown triggers).
    assert!(find_a11y(&open_tree, "ctx-menu").is_some(), "context menu in a11y");
    assert!(find_a11y(&open_tree, "canvas-area").is_none(), "background pruned behind point modal");
    let menu_rect = find_key(&rt, "ctx-menu").rect;
    assert!((menu_rect[0] - 140.0).abs() < 1.0 && (menu_rect[1] - 90.0).abs() < 1.0, "menu_rect={menu_rect:?}");

    // Even when built with an active point (open == true), build_trigger leaves the trigger unannotated.
    fn trigger_only(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let area = el().key("canvas-area").role("button").label("Canvas").size(240.0, 160.0);
        let trigger = context_menu("ctx", area, Some(PointerPress { x: 140.0, y: 90.0 })).build_trigger(&k);
        root(col().w_full().h_full().child(trigger), Vec::new())
    }
    let mut trig_rt = Runtime::new((), trigger_only, (480.0, 320.0), Env::new(true, 1.0));
    trig_rt.frame(0.0);
    let trig_tree = trig_rt.accessibility_json();
    let trig_area = find_a11y(&trig_tree, "canvas-area").expect("trigger-only canvas in a11y");
    assert!(trig_area.get("hasPopup").is_none(), "context menu trigger must stay unannotated");
    assert!(trig_area.get("controls").is_none(), "context menu trigger must have no controls");
    assert!(
        trig_area.get("states").and_then(Value::as_array).is_none_or(|s| {
            !s.iter().any(|v| matches!(v.as_str(), Some("expanded" | "collapsed")))
        }),
        "context menu trigger must not report expanded/collapsed"
    );
}

#[test]
fn styled_menu_matches_headless_menu_roles_keys_and_disabled_skip() {
    use rune::{HasPopup, Key, KeyEvent, Mods};
    use rune::rune_json::Value;

    #[derive(Default)]
    struct Local {
        open: bool,
        wrap: bool,
        picked: Vec<String>,
    }

    fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    fn has_state(n: &Value, state: &str) -> bool {
        n["states"].as_array().is_some_and(|a| a.iter().any(|s| s == state))
    }

    fn styled_view(s: &Local, _: &mut Cx<Local>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Menu::new("edit")
            .label("Edit actions")
            .trigger(el().key("edit-btn").role("button").label("Edit").size(64.0, 24.0))
            .open(s.open)
            .build_trigger(&k);
        Menu::new("edit")
            .label("Edit actions")
            .open(s.open)
            .item(
                MenuItem::new("Undo")
                    .shortcut("Ctrl+Z")
                    .on_select(|s: &mut Local| s.picked.push("undo".into())),
            )
            .item(MenuItem::new("Redo").disabled(true))
            .item(
                MenuItem::new("Word wrap")
                    .checked(s.wrap)
                    .on_select(|s: &mut Local| s.wrap = !s.wrap),
            )
            .item(
                MenuItem::new("Export")
                    .key("custom-export")
                    .badge("Beta")
                    .submenu(vec![MenuEntry::item(MenuItem::new("PDF"))], false),
            )
            .on_close(|s: &mut Local| s.open = false)
            .build_overlay(&k, &mut layer);
        root(col().size(360.0, 260.0).child(trigger), layer)
    }

    fn headless_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .child(
                crate::headless::Menu::new("h")
                    .label("Edit actions")
                    .item(crate::headless::MenuItem::new("undo", "Undo").shortcut("Ctrl+Z").help("Revert last edit"))
                    .item(crate::headless::MenuItem::new("redo", "Redo").disabled(true))
                    .item(crate::headless::MenuItem::new("wrap", "Word wrap").checked(true))
                    .item(crate::headless::MenuItem::new("sort", "By name").radio(true))
                    .item(
                        crate::headless::MenuItem::new("export", "Export")
                            .description("Beta")
                            .expanded(false)
                            .has_popup(HasPopup::Menu)
                            .controls("export-sub"),
                    )
                    .render_item(|st| rune::row().size(120.0, 24.0).child(text(st.label)))
                    .build(),
            )
            .child(el().key("export-sub").role("menu").label("Export submenu").size(10.0, 10.0))
    }

    // Verify new additive headless::MenuItem setters produce standard WAI-ARIA metadata.
    let h_rt = settled((), headless_view, (360.0, 260.0));
    let h_tree = h_rt.accessibility_json();
    let h_menu = find_a11y(&h_tree, "h-menu").expect("headless menu");
    assert_eq!((&h_menu["role"], &h_menu["name"]), (&Value::from("menu"), &Value::from("Edit actions")));
    let h_undo = find_a11y(&h_tree, "h-menu-item-undo").expect("headless undo");
    assert_eq!(h_undo["role"], "menu-item");
    assert_eq!(h_undo["shortcut"], "Ctrl+Z");
    assert_eq!(h_undo["description"], "Revert last edit");
    assert!(has_state(find_a11y(&h_tree, "h-menu-item-redo").unwrap(), "disabled"));
    let h_wrap = find_a11y(&h_tree, "h-menu-item-wrap").expect("headless checkbox");
    assert_eq!(h_wrap["role"], "menu-item-check-box");
    assert!(has_state(h_wrap, "checked"));
    let h_sort = find_a11y(&h_tree, "h-menu-item-sort").expect("headless radio");
    assert_eq!(h_sort["role"], "menu-item-radio");
    assert!(has_state(h_sort, "checked"));
    let h_export = find_a11y(&h_tree, "h-menu-item-export").expect("headless submenu item");
    assert_eq!(h_export["description"], "Beta");
    assert_eq!(h_export["hasPopup"], "menu");
    assert_eq!(h_export["controls"], rune::rune_json::json!(["export-sub"]));
    assert!(has_state(h_export, "collapsed"));
    assert_eq!(h_menu["activeDescendant"], "h-menu-item-wrap", "checked item wins default active focus");

    // Verify styled Menu matches headless roles, keeps golden a11y shape and key paths,
    // and skips disabled items during keyboard navigation.
    let mut rt = settled(Local::default(), styled_view, (360.0, 260.0));
    assert!(has_state(find_a11y(&rt.accessibility_json(), "edit-btn").unwrap(), "collapsed"));
    rt.update(|s, _| s.open = true);
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    let btn = find_a11y(&tree, "edit-btn").expect("trigger visible");
    assert_eq!(btn["hasPopup"], "menu");
    assert_eq!(btn["controls"], rune::rune_json::json!(["edit-menu"]));
    assert!(has_state(btn, "expanded"));

    let s_menu = find_a11y(&tree, "edit-menu").expect("styled menu");
    assert_eq!((&s_menu["role"], &s_menu["name"]), (&h_menu["role"], &h_menu["name"]));
    assert!(s_menu.get("orientation").is_none(), "preserve menu.json golden shape");
    assert!(s_menu.get("activeDescendant").is_none(), "preserve menu.json golden shape");

    let s_undo = find_a11y(&tree, "edit-item0").expect("positional key edit-item0");
    assert_eq!(s_undo["role"], h_undo["role"]);
    assert_eq!(s_undo["shortcut"], "Ctrl+Z");
    assert!(s_undo.get("position").is_none(), "preserve menu.json golden shape");
    assert!(has_state(find_a11y(&tree, "edit-item1").unwrap(), "disabled"));
    let s_wrap = find_a11y(&tree, "edit-item2").expect("checkable item");
    assert_eq!(s_wrap["role"], h_wrap["role"]);
    assert!(has_state(s_wrap, "unchecked"));
    let s_export = find_a11y(&tree, "custom-export").expect("custom item key preserved");
    assert_eq!(s_export["description"], "Beta");
    assert!(has_state(s_export, "collapsed"));

    // First Down reveals the hidden focus highlight on edit-item0 after a non-keyboard open
    // (matching NSMenu); second Down skips disabled edit-item1 -> edit-item2; Enter toggles wrap.
    assert!(find_key(&rt, "edit-item0").focused);
    assert!(!find_key(&rt, "edit-item0").focus_visible);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(find_key(&rt, "edit-item0").focused);
    assert!(find_key(&rt, "edit-item0").focus_visible, "first Down reveals focus highlight");
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(find_key(&rt, "edit-item2").focused, "Down must skip disabled edit-item1");
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.wrap, "Enter activates checkable menuitemcheckbox");

    // Up skips back over disabled edit-item1 -> edit-item0; Enter invokes Undo; Escape closes.
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(find_key(&rt, "edit-item0").focused, "Up must skip disabled edit-item1");
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.picked, ["undo"]);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open, "Escape dismisses open menu");
}

#[test]
fn boundary_keeps_open_menu_inside_keyed_area_and_empty_clears_it() {
    #[derive(Clone, Copy)]
    struct State {
        boundary: Option<&'static str>,
        clear_after: bool,
        split: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut menu = Menu::new("m").open(true).at(20.0, 150.0);
        if let Some(b) = s.boundary {
            menu = menu.boundary(b);
        }
        if s.clear_after {
            menu = menu.boundary("");
        }
        for i in 0..6 {
            menu = menu.item(MenuItem::new(format!("Item {i}")).key(format!("m-item-{i}")));
        }
        let mut body = el().key("body").w_full().h_full().child(el().key("free").w_full().h(180.0));
        if s.split {
            menu.build_overlay(&k, &mut layer);
        } else {
            body = body.child(menu.build(&k, &mut layer));
        }
        root(body, layer)
    }

    fn menu_rect(state: State) -> [f32; 4] {
        let rt = settled(state, view, (300.0, 300.0));
        rt.elements()
            .into_iter()
            .find(|e| e.role == "menu")
            .expect("open menu")
            .rect
    }

    // Default (unset boundary): 6-item menu opened at y = 150 reaches below the 180 px area.
    let unbounded = menu_rect(State { boundary: None, clear_after: false, split: false });
    assert!(unbounded[1] + unbounded[3] > 180.5, "unbounded menu should extend below 180 px, got {unbounded:?}");

    // With boundary("free"): stays inside the [0, 180] keyed area (via both build and build_overlay).
    let bounded = menu_rect(State { boundary: Some("free"), clear_after: false, split: false });
    assert!(bounded[1] >= -0.5, "bounded menu top should stay within boundary, got {bounded:?}");
    assert!(bounded[1] + bounded[3] <= 180.5, "bounded menu bottom should stay within 180 px, got {bounded:?}");

    let bounded_split = menu_rect(State { boundary: Some("free"), clear_after: false, split: true });
    assert_eq!(bounded_split, bounded, "split build_overlay should apply the same boundary as build");

    // Passing an empty string clears a previously configured boundary, restoring default placement.
    let cleared = menu_rect(State { boundary: Some("free"), clear_after: true, split: false });
    assert_eq!(cleared, unbounded, "empty boundary should restore default window clamping");

    // A missing boundary key falls back to full-window placement.
    let missing = menu_rect(State { boundary: Some("no-such-area"), clear_after: false, split: false });
    assert_eq!(missing, unbounded, "missing boundary key should fall back to window clamping");
}

#[test]
fn menu_exposes_separators_and_groups_labeled_items() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Menu::new("m")
            .trigger(text("Open"))
            .item(MenuItem::new("Cut").key("cut"))
            .separator()
            .group_label("Share")
            .item(MenuItem::new("Copy").key("copy"))
            .item(MenuItem::new("Email").key("email"))
            .separator()
            .group_label("Danger")
            .item(MenuItem::new("Delete").key("delete"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }
    fn find<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v.get("key").and_then(|k| k.as_str()) == Some(key) { return Some(v); }
        v.get("children")?.as_array()?.iter().find_map(|c| find(c, key))
    }
    let rt = settled((), view, (320.0, 320.0));
    assert_eq!(find_key(&rt, "sep1").role, "separator");
    assert_eq!(find_key(&rt, "sep5").role, "separator");
    let lbl = find_key(&rt, "label2").rect;
    let copy = find_key(&rt, "copy").rect;
    assert!((copy[1] - (lbl[1] + lbl[3])).abs() < 0.5, "grouping preserves exact vertical layout");

    let tree = rt.accessibility_json();
    assert_eq!(find(&tree, "sep1").expect("sep1")["role"], "splitter");
    assert_eq!(find(&tree, "sep5").expect("sep5")["role"], "splitter");
    assert!(find(&tree, "label2").is_none(), "group label row is hidden from a11y tree");
    assert!(find(&tree, "label6").is_none(), "group label row is hidden from a11y tree");
    let share = find(&tree, "group2").expect("group2");
    assert_eq!((share["role"].as_str(), share["name"].as_str()), (Some("group"), Some("Share")));
    assert!(find(share, "copy").is_some() && find(share, "email").is_some());
    let danger = find(&tree, "group6").expect("group6");
    assert_eq!((danger["role"].as_str(), danger["name"].as_str()), (Some("group"), Some("Danger")));
    assert!(find(danger, "delete").is_some());
    let rows = find(&tree, "rows").expect("rows");
    assert!(rows["children"].as_array().unwrap().iter().all(|c| c["role"] != "label"));
}

#[test]
fn menu_omits_empty_accessible_groups_and_keeps_hidden_labels() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Menu::new("m")
            .trigger(text("Open"))
            .group_label("EmptyBeforeLabel")
            .group_label("Populated")
            .item(MenuItem::new("Copy").key("copy"))
            .group_label("EmptyBeforeSep")
            .separator()
            .group_label("EmptyBeforeCustom")
            .custom(text("Syncing").key("custom-row").h(20.0))
            .item(MenuItem::new("AfterCustom").key("after-custom"))
            .group_label("TrailingEmpty")
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }
    fn find<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v.get("key").and_then(|k| k.as_str()) == Some(key) {
            return Some(v);
        }
        v.get("children")?.as_array()?.iter().find_map(|c| find(c, key))
    }
    let rt = settled((), view, (320.0, 480.0));
    let els = rt.elements();
    for empty in ["group0", "group3", "group5", "group8"] {
        assert!(els.iter().all(|e| e.key.as_deref() != Some(empty)), "unexpected {empty}");
    }
    let ys: Vec<f32> = [
        "label0",
        "label1",
        "copy",
        "label3",
        "sep4",
        "label5",
        "custom-row",
        "after-custom",
        "label8",
    ]
    .into_iter()
    .map(|k| find_key(&rt, k).rect[1])
    .collect();
    assert!(ys.windows(2).all(|w| w[0] < w[1]), "visual row order preserved: {ys:?}");

    let tree = rt.accessibility_json();
    for key in ["label0", "label1", "label3", "label5", "label8"] {
        assert!(find_key(&rt, key).rect[3] > 0.0, "visual {key} row stays mounted");
        assert!(find(&tree, key).is_none(), "{key} stays hidden from a11y tree");
    }
    let rows = find(&tree, "rows").expect("rows");
    let child_keys: Vec<_> =
        rows["children"].as_array().unwrap().iter().map(|c| c["key"].as_str()).collect();
    assert_eq!(child_keys, [Some("group1"), Some("sep4"), Some("custom-row"), Some("after-custom")]);
    let group1 = find(&tree, "group1").expect("group1");
    assert_eq!(
        (group1["role"].as_str(), group1["name"].as_str()),
        (Some("group"), Some("Populated")),
    );
    assert_eq!(group1["children"].as_array().unwrap().len(), 1);
    assert!(find(group1, "copy").is_some());
}

use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn sort_dir_cycling_and_ordering() {
    assert_eq!(next_sort(None, "name"), SortDir::Ascending);
    assert_eq!(next_sort(Some(("name", SortDir::Ascending)), "name"), SortDir::Descending);
    assert_eq!(next_sort(Some(("name", SortDir::Descending)), "name"), SortDir::Ascending);
    assert_eq!(next_sort(Some(("name", SortDir::Descending)), "size"), SortDir::Ascending);

    assert_eq!(cycle_sort_optional(None, "a"), Some(SortDir::Ascending));
    assert_eq!(cycle_sort_optional(Some(("a", SortDir::Ascending)), "a"), Some(SortDir::Descending));
    assert_eq!(cycle_sort_optional(Some(("a", SortDir::Descending)), "a"), None);

    assert_eq!(SortDir::Ascending.apply(Ordering::Less), Ordering::Less);
    assert_eq!(SortDir::Descending.apply(Ordering::Less), Ordering::Greater);
}

#[test]
fn row_and_cell_selection_handle_modifiers_and_rtl() {
    let ids = ["r0", "r1", "r2", "r3"];
    let id_at = |i: usize| ids[i].to_owned();
    let mut sel = HashSet::new();
    let (mut cur, mut anc) = (None, None);
    let plain = Mods::default();
    let shift = Mods { shift: true, ..plain };
    let cmd = Mods { cmd: true, ..plain };

    let (_, a) = apply_row_click(&mut sel, &mut cur, &mut anc, None, 1, true, plain, id_at);
    assert_eq!(sel, HashSet::from(["r1".to_owned()]));
    apply_row_click(&mut sel, &mut cur, &mut anc, Some(a), 3, true, shift, id_at);
    assert_eq!(sel, HashSet::from(["r1".into(), "r2".into(), "r3".into()]));
    apply_row_click(&mut sel, &mut cur, &mut anc, Some(a), 2, true, cmd, id_at);
    assert_eq!(sel, HashSet::from(["r1".into(), "r3".into()]));

    let mut cells = CellSelection::default();
    cells.select(CellCoord::new(0, 1));
    let ev_right = KeyEvent { key: Key::Right, mods: plain };
    assert_eq!(cells.handle_key(&ev_right, Direction::Ltr, 4, 3, 2), Some(CellCoord::new(0, 2)));
    assert_eq!(cells.handle_key(&ev_right, Direction::Rtl, 4, 3, 2), Some(CellCoord::new(0, 1)));
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::Down, mods: shift }, Direction::Ltr, 4, 3, 2),
        Some(CellCoord::new(1, 1))
    );
    assert_eq!(cells.range(), Some((CellCoord::new(0, 1), CellCoord::new(1, 1))));
}

#[test]
fn column_ordering_and_midpoint_reorder_preserve_hidden_columns() {
    let declared = ["a", "b", "c", "d"];
    let order = vec!["c".into(), "unknown".into(), "a".into(), "c".into()];
    assert_eq!(ordered_column_indices(&declared, &order), vec![2, 0, 1, 3]);

    let all = vec!["a".into(), "b".into(), "c".into(), "d".into()];
    let vis = vec!["a".into(), "c".into(), "d".into()];
    assert_eq!(
        reorder_visible_columns(&all, &vis, 0, 2),
        Some(vec!["b".into(), "c".into(), "d".into(), "a".into()])
    );
    assert_eq!(reorder_visible_columns(&all, &vis, 0, 0), None);
    assert_eq!(target_column_slot(&[100.0, 100.0, 100.0], 0, 110.0), 1);
    assert_eq!(target_column_slot(&[100.0, 100.0, 100.0], 2, -210.0), 0);
    assert_eq!(clamp_column_width(20.0, 48.0, 200.0), 48.0);
    assert_eq!(clamp_column_width(300.0, 48.0, 200.0), 200.0);
}

#[test]
fn treegrid_key_decoder_handles_ltr_and_rtl() {
    let rows = [
        TableRowNesting::branch(0, false),
        TableRowNesting::branch(0, true),
        TableRowNesting::leaf(1),
    ];
    let right = KeyEvent { key: Key::Right, mods: Mods::default() };
    let left = KeyEvent { key: Key::Left, mods: Mods::default() };
    assert_eq!(
        decide_treegrid_key(&right, Direction::Ltr, false, 0, 3, |i| rows[i]),
        TreeGridKeyAction::Toggle { row: 0, open: true }
    );
    assert_eq!(
        decide_treegrid_key(&right, Direction::Ltr, false, 1, 3, |i| rows[i]),
        TreeGridKeyAction::Move { target: 2 }
    );
    assert_eq!(
        decide_treegrid_key(&left, Direction::Ltr, false, 2, 3, |i| rows[i]),
        TreeGridKeyAction::Move { target: 1 }
    );
    assert_eq!(
        decide_treegrid_key(&left, Direction::Ltr, false, 1, 3, |i| rows[i]),
        TreeGridKeyAction::Toggle { row: 1, open: false }
    );
    // RTL swaps Left/Right.
    assert_eq!(
        decide_treegrid_key(&left, Direction::Rtl, false, 0, 3, |i| rows[i]),
        TreeGridKeyAction::Toggle { row: 0, open: true }
    );
}

#[test]
fn aria_table_helpers_emit_expected_roles_and_coords() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let hdr = aria_row(row().key("hdr"), None, None, None).child(
            aria_column_header(row().key("col-a").size(80.0, 24.0), "Name", Some(SortDir::Ascending), Some(1))
                .child(text("Name")),
        );
        let body = aria_row(
            row().key("row-1"),
            Some(true),
            Some(1),
            Some(TableRowNesting::branch(0, true)),
        )
        .child(aria_cell(row().key("cell-1").size(80.0, 24.0), true, Some(1), None).child(text("Alpha")));
        let static_cell = aria_cell(row().key("static-cell").size(80.0, 24.0), false, Some(1), Some(2)).child(text("Static"));
        col()
            .child(aria_table(col().key("tg"), TableRole::TreeGrid, Some("Files"), Some(10), Some(2)).child(hdr).child(body))
            .child(aria_table(col().key("tbl"), TableRole::Table, Some("Summary"), None, None).child(aria_row(row().key("sr"), None, None, None).child(static_cell)))
    }

    let mut rt = Runtime::new((), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "tg").unwrap()["role"], "tree-grid");
    assert_eq!(find_a11y(&tree, "col-a").unwrap()["role"], "column-header");
    assert_eq!(find_a11y(&tree, "row-1").unwrap()["level"], 1);
    assert_eq!(find_a11y(&tree, "cell-1").unwrap()["role"], "grid-cell");
    assert_eq!(find_a11y(&tree, "tbl").unwrap()["role"], "table");
    assert_eq!(find_a11y(&tree, "static-cell").unwrap()["role"], "cell");
}

#[test]
fn cell_selection_press_extend_and_row_queries() {
    let mut cells = CellSelection::default();
    let plain = Mods::default();
    let shift = Mods { shift: true, ..plain };

    assert_eq!(cells.press(CellCoord::new(1, 1), plain), CellCoord::new(1, 1));
    assert_eq!(cells.active, Some(CellCoord::new(1, 1)));
    assert_eq!(cells.anchor, Some(CellCoord::new(1, 1)));
    assert!(cells.is_active(CellCoord::new(1, 1)));
    assert!(cells.contains(CellCoord::new(1, 1)));
    assert!(!cells.contains(CellCoord::new(1, 2)));
    assert_eq!(cells.active_col_for_row(1), Some(1));
    assert_eq!(cells.active_col_for_row(2), None);
    assert_eq!(cells.selected_cols_for_row(1), Some((1, 1)));
    assert_eq!(cells.selected_cols_for_row(0), None);

    // Shift-press extends from existing anchor into a 3x2 rectangle.
    assert_eq!(cells.press(CellCoord::new(3, 2), shift), CellCoord::new(3, 2));
    assert_eq!(cells.anchor, Some(CellCoord::new(1, 1)));
    assert_eq!(cells.active, Some(CellCoord::new(3, 2)));
    assert_eq!(cells.range(), Some((CellCoord::new(1, 1), CellCoord::new(3, 2))));
    assert_eq!(cells.active_col_for_row(3), Some(2));
    assert_eq!(cells.selected_cols_for_row(2), Some((1, 2)));
    assert!(cells.contains(CellCoord::new(2, 1)));
    assert!(!cells.contains(CellCoord::new(2, 0)));

    // Reverse extension normalizes top-left..bottom-right bounds.
    cells.extend_to(CellCoord::new(0, 0));
    assert_eq!(cells.range(), Some((CellCoord::new(0, 0), CellCoord::new(1, 1))));
    assert_eq!(cells.selected_cols_for_row(0), Some((0, 1)));

    // Plain press collapses selection back to a single cell.
    cells.press(CellCoord::new(2, 0), plain);
    assert_eq!(cells.range(), Some((CellCoord::new(2, 0), CellCoord::new(2, 0))));
}

#[test]
fn aria_cell_selected_emits_selected_and_unselected_only_for_gridcells() {
    fn has_state(v: &rune::rune_json::Value, state: &str) -> bool {
        v["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let grid_row = aria_row(row().key("gr"), None, Some(1), None)
            .child(
                aria_cell_selected(
                    row().key("gc-sel").size(60.0, 24.0),
                    true,
                    Some(1),
                    None,
                    Some(true),
                )
                .child(text("On")),
            )
            .child(
                aria_cell_selected(
                    row().key("gc-off").size(60.0, 24.0),
                    true,
                    Some(2),
                    Some(2),
                    Some(false),
                )
                .child(text("Off")),
            )
            .child(
                aria_cell_selected(
                    row().key("gc-unset").size(60.0, 24.0),
                    true,
                    Some(4),
                    None,
                    None,
                )
                .child(text("Unset")),
            );
        let static_row = aria_row(row().key("sr"), None, Some(1), None).child(
            aria_cell_selected(
                row().key("sc-sel").size(60.0, 24.0),
                false,
                Some(1),
                None,
                Some(true),
            )
            .child(text("Static")),
        );
        col()
            .child(
                aria_table(col().key("g"), TableRole::Grid, Some("Grid"), Some(1), Some(4))
                    .child(grid_row),
            )
            .child(
                aria_table(col().key("t"), TableRole::Table, Some("Static"), Some(1), Some(1))
                    .child(static_row),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();

    let gc_sel = find_a11y(&tree, "gc-sel").expect("gc-sel");
    assert_eq!(gc_sel["role"], "grid-cell");
    assert_eq!(gc_sel["columnIndex"], 1);
    assert!(has_state(gc_sel, "selected"));
    assert!(!has_state(gc_sel, "unselected"));

    let gc_off = find_a11y(&tree, "gc-off").expect("gc-off");
    assert_eq!(gc_off["role"], "grid-cell");
    assert_eq!(gc_off["columnIndex"], 2);
    assert_eq!(gc_off["columnSpan"], 2);
    assert!(has_state(gc_off, "unselected"));
    assert!(!has_state(gc_off, "selected"));

    let gc_unset = find_a11y(&tree, "gc-unset").expect("gc-unset");
    assert_eq!(gc_unset["role"], "grid-cell");
    assert_eq!(gc_unset["columnIndex"], 4);
    assert!(!has_state(gc_unset, "selected"));
    assert!(!has_state(gc_unset, "unselected"));

    let sc_sel = find_a11y(&tree, "sc-sel").expect("sc-sel");
    assert_eq!(sc_sel["role"], "cell");
    assert!(!has_state(sc_sel, "selected"));
    assert!(!has_state(sc_sel, "unselected"));
}

#[test]
fn cell_selection_handle_key_accepts_real_cmd_ctrl_home_end_and_rejects_unrelated_mods() {
    let plain = Mods::default();
    let mac_cmd = Mods { cmd: true, logo: true, ..plain };
    let mac_cmd_shift = Mods { shift: true, ..mac_cmd };
    let win_ctrl = Mods { cmd: true, ctrl: true, ..plain };
    let win_ctrl_shift = Mods { shift: true, ..win_ctrl };
    let ctrl_only = Mods { ctrl: true, ..plain };
    let logo_only = Mods { logo: true, ..plain };
    let alt_only = Mods { alt: true, ..plain };
    let alt_cmd_logo = Mods { alt: true, ..mac_cmd };
    let alt_cmd_ctrl = Mods { alt: true, ..win_ctrl };

    let mut cells = CellSelection::default();
    cells.select(CellCoord::new(3, 2));

    // Real macOS Cmd+End / Cmd+Home ({ cmd: true, logo: true }).
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::End, mods: mac_cmd }, Direction::Ltr, 10, 5, 4),
        Some(CellCoord::new(9, 4))
    );
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::Home, mods: mac_cmd }, Direction::Ltr, 10, 5, 4),
        Some(CellCoord::new(0, 0))
    );

    // Real Windows/Linux Ctrl+End / Ctrl+Home ({ cmd: true, ctrl: true }).
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::End, mods: win_ctrl }, Direction::Ltr, 10, 5, 4),
        Some(CellCoord::new(9, 4))
    );
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::Home, mods: win_ctrl }, Direction::Ltr, 10, 5, 4),
        Some(CellCoord::new(0, 0))
    );

    // Shift + real Cmd/Ctrl extends the selection rectangle to grid bounds.
    cells.select(CellCoord::new(2, 1));
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::End, mods: mac_cmd_shift }, Direction::Ltr, 10, 5, 4),
        Some(CellCoord::new(9, 4))
    );
    assert_eq!(cells.range(), Some((CellCoord::new(2, 1), CellCoord::new(9, 4))));

    cells.select(CellCoord::new(5, 3));
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::Home, mods: win_ctrl_shift }, Direction::Ltr, 10, 5, 4),
        Some(CellCoord::new(0, 0))
    );
    assert_eq!(cells.range(), Some((CellCoord::new(0, 0), CellCoord::new(5, 3))));

    // Standalone Ctrl / Logo on Home/End also jump to grid bounds.
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::End, mods: ctrl_only }, Direction::Ltr, 10, 5, 4),
        Some(CellCoord::new(9, 4))
    );
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::Home, mods: logo_only }, Direction::Ltr, 10, 5, 4),
        Some(CellCoord::new(0, 0))
    );

    // Alt combinations on Home/End and any Cmd/Ctrl/Logo on arrows/PageUp/PageDown are rejected.
    let snapshot = cells;
    for ev in [
        KeyEvent { key: Key::Home, mods: alt_only },
        KeyEvent { key: Key::End, mods: alt_only },
        KeyEvent { key: Key::End, mods: alt_cmd_logo },
        KeyEvent { key: Key::Home, mods: alt_cmd_ctrl },
        KeyEvent { key: Key::Down, mods: mac_cmd },
        KeyEvent { key: Key::Right, mods: win_ctrl },
        KeyEvent { key: Key::Up, mods: ctrl_only },
        KeyEvent { key: Key::Left, mods: logo_only },
        KeyEvent { key: Key::PageDown, mods: mac_cmd },
        KeyEvent { key: Key::PageUp, mods: win_ctrl },
    ] {
        assert_eq!(
            cells.handle_key(&ev, Direction::Ltr, 10, 5, 4),
            None,
            "expected {ev:?} to be rejected"
        );
    }
    assert_eq!(cells, snapshot);
}

#[test]
fn aria_row_header_emits_role_name_and_column_index_across_table_roles() {
    fn has_state(v: &rune::rune_json::Value, state: &str) -> bool {
        v["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let table_row = aria_row(row().key("tbl-r"), None, Some(1), None)
            .child(
                aria_row_header(row().key("rh-table").size(80.0, 24.0), "Messages", Some(1))
                    .child(text("Msgs")),
            )
            .child(aria_cell(row().key("c-table").size(80.0, 24.0), false, Some(2), None).child(text("12")));
        let grid_row = aria_row(row().key("grid-r"), Some(false), Some(1), None)
            .child(
                aria_row_header(row().key("rh-grid").size(80.0, 24.0), "Messages", Some(1))
                    .child(text("Msgs")),
            )
            .child(aria_cell(row().key("c-grid").size(80.0, 24.0), true, Some(2), None).child(text("12")));
        let tree_row = aria_row(
            row().key("tg-r"),
            Some(false),
            Some(1),
            Some(TableRowNesting::leaf(0)),
        )
        .child(
            aria_row_header(row().key("rh-treegrid").size(80.0, 24.0), "Messages", Some(1))
                .child(text("Msgs")),
        )
        .child(aria_cell(row().key("c-treegrid").size(80.0, 24.0), true, Some(2), None).child(text("12")));
        col()
            .child(
                aria_table(col().key("t"), TableRole::Table, Some("Static"), Some(1), Some(2))
                    .child(table_row),
            )
            .child(
                aria_table(col().key("g"), TableRole::Grid, Some("Grid"), Some(1), Some(2))
                    .child(grid_row),
            )
            .child(
                aria_table(col().key("tg"), TableRole::TreeGrid, Some("Tree"), Some(1), Some(2))
                    .child(tree_row),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();

    for key in ["rh-table", "rh-grid", "rh-treegrid"] {
        let rh = find_a11y(&tree, key).expect(key);
        assert_eq!(rh["role"], "row-header");
        assert_eq!(rh["name"], "Messages");
        assert_eq!(rh["columnIndex"], 1);
        assert!(rh.get("sort").is_none());
        assert!(!has_state(rh, "selected"));
        assert!(!has_state(rh, "unselected"));
    }
}

#[test]
fn aria_row_header_blank_label_derives_name_and_preserves_optional_index_and_spans() {
    fn has_state(v: &rune::rune_json::Value, state: &str) -> bool {
        v["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let empty_row = aria_row(row().key("r-empty"), None, Some(1), None).child(
            aria_row_header(row().key("rh-empty").size(80.0, 24.0), "", Some(1))
                .child(text("Revenue")),
        );
        let spaces_row = aria_row(row().key("r-spaces"), None, Some(2), None).child(
            aria_row_header(row().key("rh-spaces").size(80.0, 24.0), "   ", Some(1))
                .child(text("Revenue")),
        );
        let no_col_row = aria_row(row().key("r-nocol"), None, Some(3), None).child(
            aria_row_header(row().key("rh-nocol").size(80.0, 24.0), "Totals", None)
                .child(text("Totals")),
        );
        let span_row = aria_row(row().key("r-span"), None, Some(4), None)
            .child(
                aria_row_header(row().key("rh-span").size(80.0, 48.0), "Merged", Some(1))
                    .row_span(2)
                    .column_span(2)
                    .child(text("Merged")),
            )
            .child(
                aria_cell(row().key("c-sibling").size(80.0, 24.0), false, Some(3), None)
                    .child(text("220")),
            );
        aria_table(col().key("tbl"), TableRole::Table, Some("Financials"), Some(4), Some(3))
            .child(empty_row)
            .child(spaces_row)
            .child(no_col_row)
            .child(span_row)
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();

    for key in ["rh-empty", "rh-spaces"] {
        let rh = find_a11y(&tree, key).expect(key);
        assert_eq!(rh["role"], "row-header");
        assert_eq!(rh["name"], "Revenue");
        assert_eq!(rh["columnIndex"], 1);
        assert!(rh.get("sort").is_none());
        assert!(!has_state(rh, "selected"));
        assert!(!has_state(rh, "unselected"));
    }

    let no_col = find_a11y(&tree, "rh-nocol").expect("rh-nocol");
    assert_eq!(no_col["role"], "row-header");
    assert_eq!(no_col["name"], "Totals");
    assert!(no_col.get("columnIndex").is_none());

    let span = find_a11y(&tree, "rh-span").expect("rh-span");
    assert_eq!(span["role"], "row-header");
    assert_eq!(span["name"], "Merged");
    assert_eq!(span["columnIndex"], 1);
    assert_eq!(span["rowSpan"], 2);
    assert_eq!(span["columnSpan"], 2);

    let sibling = find_a11y(&tree, "c-sibling").expect("c-sibling");
    assert_eq!(sibling["role"], "cell");
    assert_eq!(sibling["name"], "220");
    assert_eq!(sibling["columnIndex"], 3);
    assert!(sibling.get("rowSpan").is_none());
    assert!(sibling.get("columnSpan").is_none());
}

#[test]
fn table_guards_overflow_non_finite_widths_treegrid_bounds_and_tsv_fill_cap() {
    let plain = Mods::default();
    let mut cells = CellSelection::default();
    cells.select(CellCoord::new(5, usize::MAX - 1));
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::Right, mods: plain }, Direction::Ltr, 10, usize::MAX, 1),
        Some(CellCoord::new(5, usize::MAX - 1))
    );
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::Left, mods: plain }, Direction::Ltr, 10, usize::MAX, 1),
        Some(CellCoord::new(5, usize::MAX - 2))
    );
    assert_eq!(
        cells.handle_key(&KeyEvent { key: Key::Left, mods: plain }, Direction::Rtl, 10, usize::MAX, 1),
        Some(CellCoord::new(5, usize::MAX - 1))
    );
    assert_eq!(
        cells.handle_key(
            &KeyEvent { key: Key::PageDown, mods: plain },
            Direction::Ltr,
            10,
            usize::MAX,
            usize::MAX,
        ),
        Some(CellCoord::new(9, usize::MAX - 1))
    );
    assert_eq!(
        cells.handle_key(
            &KeyEvent { key: Key::PageDown, mods: plain },
            Direction::Ltr,
            usize::MAX,
            usize::MAX,
            usize::MAX,
        ),
        Some(CellCoord::new(usize::MAX - 1, usize::MAX - 1))
    );
    assert_eq!(
        cells.handle_key(
            &KeyEvent { key: Key::Down, mods: plain },
            Direction::Ltr,
            usize::MAX,
            usize::MAX,
            1,
        ),
        Some(CellCoord::new(usize::MAX - 1, usize::MAX - 1))
    );

    assert_eq!(clamp_column_width(f32::NAN, 48.0, 200.0), 48.0);
    assert_eq!(clamp_column_width(f32::INFINITY, 48.0, 200.0), 200.0);
    assert_eq!(clamp_column_width(f32::NEG_INFINITY, 48.0, 200.0), 48.0);
    assert_eq!(clamp_column_width(100.0, 200.0, 48.0), 200.0);
    assert_eq!(clamp_column_width(140.0, 48.0, f32::INFINITY), 140.0);
    assert_eq!(clamp_column_width(f32::INFINITY, 48.0, f32::INFINITY), 48.0);
    assert_eq!(clamp_column_width(f32::NAN, f32::NAN, f32::NAN), 0.0);
    assert_eq!(clamp_column_width(100.0, f32::INFINITY, 200.0), 100.0);
    assert_eq!(clamp_column_width(100.0, 48.0, f32::NEG_INFINITY), 48.0);
    assert_eq!(clamp_column_width(-10.0, -5.0, -1.0), 0.0);

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(target_column_slot(&[100.0, 100.0, 100.0], 1, bad), 1);
        assert_eq!(target_column_slot(&[100.0, bad, 100.0], 2, 10.0), 2);
    }
    assert_eq!(target_column_slot(&[f32::MAX, f32::MAX], 1, 0.0), 1);

    let rows = [TableRowNesting::branch(0, true), TableRowNesting::leaf(1)];
    assert_eq!(first_child_row(usize::MAX, 0, rows.len(), |i| rows[i]), None);
    assert_eq!(first_child_row(rows.len(), 0, rows.len(), |i| rows[i]), None);
    assert_eq!(first_child_row(usize::MAX, 0, usize::MAX, |_| TableRowNesting::leaf(1)), None);
    assert_eq!(
        parent_row_of(rows.len(), TableRowNesting::leaf(1), rows.len(), |i| rows[i]),
        None
    );
    assert_eq!(
        parent_row_of(rows.len() + 5, TableRowNesting::leaf(1).parent(0), rows.len(), |i| rows[i]),
        None
    );
    assert_eq!(parent_row_of(0, TableRowNesting::leaf(1), 0, |i| rows[i]), None);

    assert!(
        plan_tsv_paste_in_range(
            CellCoord::new(0, 0),
            Some((CellCoord::new(0, 0), CellCoord::new(usize::MAX - 1, usize::MAX - 1))),
            usize::MAX,
            usize::MAX,
            "x",
        )
        .is_empty()
    );
    assert!(
        plan_tsv_paste_in_range(
            CellCoord::new(0, 0),
            Some((CellCoord::new(0, 0), CellCoord::new(1024, 1024))),
            2000,
            2000,
            "x",
        )
        .is_empty()
    );
    assert_eq!(
        plan_tsv_paste_in_range(
            CellCoord::new(0, 0),
            Some((CellCoord::new(0, 0), CellCoord::new(1, 1))),
            4,
            4,
            "x",
        )
        .len(),
        4
    );
}

#[test]
fn plan_tsv_paste_in_range_enforces_fill_byte_budget() {
    const _: () = assert!(tsv::MAX_TSV_FILL_CELLS == 1_024 * 1_024);
    let max_bytes = tsv::MAX_TSV_FILL_BYTES;

    // 1_048_576 * 1_024 (~1 GiB) fits MAX_TSV_FILL_CELLS but exceeds MAX_TSV_FILL_BYTES.
    let one_kb = "a".repeat(1_024);
    assert!(
        plan_tsv_paste_in_range(
            CellCoord::new(0, 0),
            Some((CellCoord::new(0, 0), CellCoord::new(1_023, 1_023))),
            1_024,
            1_024,
            &one_kb,
        )
        .is_empty()
    );

    // 1_024 * (MAX / 1_024 + 1) exceeds the byte budget.
    let over_chunk = "b".repeat(max_bytes / 1_024 + 1);
    assert!(
        plan_tsv_paste_in_range(
            CellCoord::new(0, 0),
            Some((CellCoord::new(0, 0), CellCoord::new(1_023, 0))),
            1_024,
            1,
            &over_chunk,
        )
        .is_empty()
    );

    // Exact boundary: 2 * (MAX / 2) bytes succeeds.
    let half = "c".repeat(max_bytes / 2);
    let exact = plan_tsv_paste_in_range(
        CellCoord::new(0, 0),
        Some((CellCoord::new(0, 0), CellCoord::new(0, 1))),
        1,
        2,
        &half,
    );
    assert_eq!(exact.len(), 2);
    assert_eq!(exact[0].0, CellCoord::new(0, 0));
    assert_eq!(exact[1].0, CellCoord::new(0, 1));
    assert_eq!(exact[0].1.len(), max_bytes / 2);
    assert_eq!(exact[1].1.len(), max_bytes / 2);
    drop(exact);
    drop(half);

    // Single-cell (1x1) paste skips the multi-cell fill guard.
    let single = plan_tsv_paste_in_range(
        CellCoord::new(1, 2),
        Some((CellCoord::new(1, 2), CellCoord::new(1, 2))),
        4,
        4,
        &one_kb,
    );
    assert_eq!(single, [(CellCoord::new(1, 2), one_kb)]);
}

#[test]
fn ordered_and_visible_column_indices_handle_fast_paths_duplicates_and_large_tables() {
    assert!(ordered_column_indices(&[], &[]).is_empty());
    assert!(ordered_column_indices(&[], &["missing".to_owned()]).is_empty());
    assert_eq!(ordered_column_indices(&["a", "b", "c"], &[]), vec![0, 1, 2]);

    // Duplicate declared IDs preserve first-match order on both linear and indexed lookup paths,
    // while duplicate and unknown order entries are skipped and unlisted indices follow in order.
    let small_dup = ["k", "dup", "m", "dup", "n"];
    let small_order: Vec<String> =
        ["dup", "ghost", "dup", "n", "k"].into_iter().map(str::to_owned).collect();
    assert_eq!(ordered_column_indices(&small_dup, &small_order), vec![1, 4, 0, 2, 3]);

    let medium_dup = ["c0", "dup", "c2", "dup", "c4", "c5", "c6", "c7", "dup", "c9"];
    let short_order: Vec<String> =
        ["dup", "ghost", "c9", "dup"].into_iter().map(str::to_owned).collect();
    assert_eq!(
        ordered_column_indices(&medium_dup, &short_order),
        vec![1, 9, 0, 2, 3, 4, 5, 6, 7, 8]
    );
    let indexed_order: Vec<String> =
        ["dup", "ghost", "c9", "dup", "c5"].into_iter().map(str::to_owned).collect();
    assert_eq!(
        ordered_column_indices(&medium_dup, &indexed_order),
        vec![1, 9, 5, 0, 2, 3, 4, 6, 7, 8]
    );

    // Inline `[u64; 2]` bitset boundary (128) and heap spill (> 128), touching both word edges.
    for count in [128_usize, 135_usize] {
        let owned: Vec<String> = (0..count).map(|i| format!("c{i}")).collect();
        let declared: Vec<&str> = owned.iter().map(String::as_str).collect();
        assert_eq!(ordered_column_indices(&declared, &[]), (0..count).collect::<Vec<_>>());

        let picks = [count - 1, 64, 63, 0, count - 1, 127];
        let mut order: Vec<String> = picks.iter().map(|&i| format!("c{i}")).collect();
        order.push("unknown".to_owned());

        let mut expected = vec![count - 1, 64, 63, 0];
        if count - 1 != 127 {
            expected.push(127);
        }
        for i in 0..count {
            if !picks.contains(&i) {
                expected.push(i);
            }
        }
        assert_eq!(ordered_column_indices(&declared, &order), expected);
    }

    let mut state = TableState::new();
    assert_eq!(state.visible_column_indices(&medium_dup), (0..10).collect::<Vec<_>>());
    state.set_column_order(["dup", "ghost", "c9", "dup", "c5"]);
    assert_eq!(state.visible_column_indices(&medium_dup), vec![1, 9, 5, 0, 2, 3, 4, 6, 7, 8]);
    state.hide_column("dup");
    state.hide_column("c5");
    state.hide_column("absent");
    assert_eq!(state.visible_column_indices(&medium_dup), vec![9, 0, 2, 4, 6, 7]);
    state.reset_column_order();
    assert_eq!(state.visible_column_indices(&medium_dup), vec![0, 2, 4, 6, 7, 9]);
}

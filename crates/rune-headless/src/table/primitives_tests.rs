use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

use super::*;

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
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

//! Unit and headless runtime tests for clearing row and 2D cell selection, cursor, range anchor,
//! and focus state on [`TableState`] without losing column widths, order, visibility, or sort.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;

use rune::{Cx, El, Env, Mods, PhysicalInput, Runtime, col, row, text};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn row_click_point<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect;
    (r[0] + r[2] - 10.0, r[1] + r[3] * 0.5)
}

#[test]
fn reset_selection_preserves_columns_and_sort_while_clearing_row_and_cell_state() {
    let mut st = TableState::new();
    st.toggle_sort("name");
    st.set_column_order(["size", "name", "kind"]);
    st.hide_column("kind");
    st.set_column_width("name", 180.0, 40.0, 400.0);

    let ids = ["r0", "r1", "r2", "r3"];
    st.click_row(ids.len(), 1, true, Mods::default(), |i| ids[i].into());
    st.click_row(ids.len(), 3, true, Mods { shift: true, ..Mods::default() }, |i| ids[i].into());
    st.press_cell(CellCoord::new(1, 0), Mods::default());
    assert!(st.drag_over_cell(CellCoord::new(2, 1)));

    assert_eq!(st.selected_row_count(), 3);
    assert_eq!(st.row_cursor(), Some("r3"));
    assert_eq!(st.row_anchor(), Some("r1"));
    assert_eq!(st.focused_row(), Some(2));
    assert_eq!(st.active_cell(), Some(CellCoord::new(2, 1)));
    assert!(st.is_cell_dragging());

    st.reset_selection();

    assert_eq!(st.selected_row_count(), 0);
    assert_eq!(st.row_cursor(), None);
    assert_eq!(st.row_anchor(), None);
    assert_eq!(st.focused_row(), None);
    assert_eq!(st.active_cell(), None);
    assert_eq!(st.cells().anchor, None);
    assert!(!st.is_cell_dragging());

    assert_eq!(st.sort(), Some(("name", SortDir::Ascending)));
    assert_eq!(st.column_order(), ["size", "name", "kind"]);
    assert!(st.is_column_hidden("kind"));
    assert_eq!(st.column_width("name"), Some(180.0));
}

#[test]
fn granular_clear_methods_coordinate_focus_and_preserve_orthogonal_state() {
    let mut st = TableState::new();
    let ids = ["r0", "r1", "r2", "r3"];

    // clear_row_anchor drops only the range anchor; Shift-click starts a fresh 1-row range.
    st.click_row(ids.len(), 1, true, Mods::default(), |i| ids[i].into());
    st.clear_row_anchor();
    assert_eq!(st.row_anchor(), None);
    assert_eq!(st.row_cursor(), Some("r1"));
    assert!(st.is_row_selected("r1"));
    assert_eq!(st.focused_row(), Some(1));

    st.click_row(ids.len(), 3, true, Mods { shift: true, ..Mods::default() }, |i| ids[i].into());
    assert_eq!(st.selected_row_count(), 1);
    assert!(st.is_row_selected("r3"));
    assert_eq!(st.row_anchor(), Some("r3"));

    // clear_row_cursor clears cursor, anchor, and focused_row when no active cell exists, keeping selected rows.
    st.clear_row_cursor();
    assert_eq!(st.row_cursor(), None);
    assert_eq!(st.row_anchor(), None);
    assert_eq!(st.focused_row(), None);
    assert!(st.is_row_selected("r3"));

    // With both row cursor and active cell present, clearing one preserves focused_row until the other clears.
    st.click_row(ids.len(), 1, false, Mods::default(), |i| ids[i].into());
    st.press_cell(CellCoord::new(2, 1), Mods::default());
    assert!(st.is_cell_dragging());

    st.clear_row_cursor();
    assert_eq!(st.row_cursor(), None);
    assert_eq!(st.row_anchor(), None);
    assert_eq!(st.active_cell(), Some(CellCoord::new(2, 1)));
    assert_eq!(st.focused_row(), Some(2));

    st.clear_cell_selection();
    assert_eq!(st.active_cell(), None);
    assert!(!st.is_cell_dragging());
    assert_eq!(st.focused_row(), None);

    // clear_cell_selection retains focused_row while row_cursor is still set; clear_row_selection then clears it.
    st.click_row(ids.len(), 1, false, Mods::default(), |i| ids[i].into());
    st.press_cell(CellCoord::new(1, 0), Mods::default());
    st.clear_cell_selection();
    assert_eq!(st.active_cell(), None);
    assert!(!st.is_cell_dragging());
    assert_eq!(st.row_cursor(), Some("r1"));
    assert_eq!(st.focused_row(), Some(1));

    st.clear_row_selection();
    assert_eq!(st.selected_row_count(), 0);
    assert_eq!(st.row_cursor(), None);
    assert_eq!(st.row_anchor(), None);
    assert_eq!(st.focused_row(), None);

    // clear_row_selection keeps active 2D cell and focused_row intact when a cell is active.
    st.click_row(ids.len(), 0, false, Mods::default(), |i| ids[i].into());
    st.press_cell(CellCoord::new(2, 0), Mods::default());
    st.clear_row_selection();
    assert_eq!(st.selected_row_count(), 0);
    assert_eq!(st.row_cursor(), None);
    assert_eq!(st.active_cell(), Some(CellCoord::new(2, 0)));
    assert_eq!(st.focused_row(), Some(2));
}

#[test]
fn runtime_reset_selection_clears_row_focus_active_descendant_and_shift_anchor() {
    struct App {
        table: TableState,
        rows: Vec<&'static str>,
        rendered_focused: RefCell<BTreeMap<usize, bool>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        Table::new("grid")
            .label("Items")
            .role(TableRole::Grid)
            .container(col().size(240.0, 200.0))
            .column(TableColumnSpec::new("name", "Name"))
            .column(TableColumnSpec::new("size", "Size"))
            .row_count(s.rows.len())
            .estimated_row_height(24.0)
            .multi_select(true)
            .state(|a: &App| &a.table, |a: &mut App| &mut a.table)
            .row_id(|a: &App, i| Cow::Borrowed(a.rows[i]))
            .render_header(|h| row().size(100.0, 24.0).child(text(h.column.label.clone())))
            .render_row(|a: &App, r| {
                a.rendered_focused.borrow_mut().insert(r.index, r.focused);
                row()
                    .size(200.0, 24.0)
                    .child(r.cell(row().size(80.0, 24.0).child(text(r.id.to_owned())), 0))
                    .child(r.cell(row().size(80.0, 24.0).child(text(r.index.to_string())), 1))
            })
            .build(&s.table)
    }

    fn click_row_area(rt: &mut Runtime<App>, key: &str, mods: Mods) {
        let (x, y) = row_click_point(rt, key);
        rt.physical_input(PhysicalInput::Modifiers(mods));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(0.016);
    }

    let mut rt = Runtime::new(
        App {
            table: TableState::new(),
            rows: vec!["r0", "r1", "r2", "r3", "r4"],
            rendered_focused: RefCell::new(BTreeMap::new()),
        },
        view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    click_row_area(&mut rt, "grid-row-r1", Mods::default());
    assert_eq!(rt.state.table.focused_row(), Some(1));
    assert_eq!(rt.state.rendered_focused.borrow().get(&1), Some(&true));
    assert_eq!(
        find_a11y(&rt.accessibility_json(), "grid").expect("grid")["activeDescendant"],
        "grid-cell-1-0"
    );

    rt.update(|s, _| {
        s.rendered_focused.borrow_mut().clear();
        s.table.reset_selection();
    });
    rt.frame(0.016);

    assert!(!rt.state.rendered_focused.borrow().is_empty());
    assert!(rt.state.rendered_focused.borrow().values().all(|&f| !f));
    assert!(find_a11y(&rt.accessibility_json(), "grid").expect("grid").get("activeDescendant").is_none());

    // Shift-click after reset_selection starts a fresh 1-row selection on r3.
    click_row_area(&mut rt, "grid-row-r3", Mods { shift: true, ..Mods::default() });
    assert_eq!(rt.state.table.selected_row_count(), 1);
    assert!(rt.state.table.is_row_selected("r3"));
    assert_eq!(rt.state.table.row_cursor(), Some("r3"));
    assert_eq!(rt.state.table.row_anchor(), Some("r3"));
}

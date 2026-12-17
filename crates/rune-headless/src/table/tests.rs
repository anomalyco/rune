use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{
    Cx, Direction, El, Env, GrowthSpec, Key, KeyEvent, Mods, PhysicalInput, Runtime, ScrollSpec,
    Spring, col, edge, row, text,
};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, k: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == k {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, k))
}

#[test]
fn table_state_sort_visibility_order_widths_and_selection() {
    let mut st = TableState::new();
    assert_eq!(st.sort(), None);
    assert_eq!(st.toggle_sort("name"), SortDir::Ascending);
    assert_eq!(st.sort_for("name"), Some(SortDir::Ascending));
    assert_eq!(st.toggle_sort("name"), SortDir::Descending);
    assert_eq!(st.cycle_sort("name"), None);
    assert_eq!(st.cycle_sort("size"), Some(SortDir::Ascending));

    let cols = ["name", "kind", "size"];
    st.hide_column("kind");
    assert!(st.is_column_hidden("kind"));
    assert_eq!(st.visible_column_indices(&cols), vec![0, 2]);
    assert!(st.reorder_visible(&cols, 1, 0));
    assert_eq!(st.visible_column_indices(&cols), vec![2, 0]);
    assert!(st.toggle_column_visibility("kind"));
    assert_eq!(st.visible_column_indices(&cols), vec![2, 0, 1]);

    // Column width clamping & reset.
    assert_eq!(st.set_column_width("name", 5000.0, 60.0, 400.0), 400.0);
    assert_eq!(st.column_width("name"), Some(400.0));
    st.reset_column_width("name");
    assert_eq!(st.column_width("name"), None);

    // Multi-row click with Shift range extension.
    let ids = ["r0", "r1", "r2", "r3"];
    st.click_row(ids.len(), 1, true, Mods::default(), |i| ids[i].into());
    st.click_row(ids.len(), 3, true, Mods { shift: true, ..Mods::default() }, |i| ids[i].into());
    assert!(st.is_row_selected("r1"));
    assert!(st.is_row_selected("r2"));
    assert!(st.is_row_selected("r3"));
    assert!(!st.is_row_selected("r0"));

    // Keyboard cell navigation (LTR + RTL).
    let coord = st
        .handle_cell_key(&KeyEvent { key: Key::Right, mods: Mods::default() }, Direction::Ltr, 4, 3, 2)
        .expect("right");
    assert_eq!(coord, CellCoord::new(0, 1));
    assert_eq!(st.focused_row(), Some(0));
    let coord_down = st
        .handle_cell_key(&KeyEvent { key: Key::Down, mods: Mods::default() }, Direction::Ltr, 4, 3, 2)
        .expect("down");
    assert_eq!(coord_down, CellCoord::new(1, 1));
    assert_eq!(st.focused_row(), Some(1));
}

#[test]
fn headless_virtualized_table_builder_wires_aria_sort_and_keys() {
    struct App {
        table: TableState,
        rows: Vec<(&'static str, &'static str)>,
        last_sort: Option<(String, Option<SortDir>)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        Table::new("items")
            .label("Inventory")
            .role(TableRole::Grid)
            .container(col().size(320.0, 160.0))
            .column(TableColumnSpec::new("name", "Name").sortable(true).resizable(true))
            .column(TableColumnSpec::new("qty", "Qty").sortable(true))
            .row_count(s.rows.len())
            .estimated_row_height(24.0)
            .state(|a: &App| &a.table, |a: &mut App| &mut a.table)
            .row_id(|a: &App, i| Cow::Borrowed(a.rows[i].0))
            .render_header(|h| row().size(120.0, 24.0).child(text(h.column.label.clone())))
            .render_row(|a: &App, r| {
                row()
                    .size(240.0, 24.0)
                    .child(aria_cell(text(a.rows[r.index].1), true, Some(1), None))
            })
            .on_sort(|a: &mut App, col_id, dir, _| a.last_sort = Some((col_id.to_owned(), dir)))
            .build(&s.table)
    }

    let mut rt = Runtime::new(
        App {
            table: TableState::new(),
            rows: vec![("a", "Apples"), ("b", "Bananas"), ("c", "Cherries")],
            last_sort: None,
        },
        view,
        (340.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let a11y = rt.accessibility_json();
    let grid = find_a11y(&a11y, "items").expect("grid");
    assert_eq!(grid["role"], "grid");
    assert_eq!(grid["rowCount"], 4); // 1 header + 3 body rows
    assert_eq!(grid["columnCount"], 2);
    let col_name = find_a11y(&a11y, "items-col-name").expect("name header");
    assert_eq!(col_name["role"], "column-header");
    assert_eq!(col_name["columnIndex"], 1);
    let r0 = find_a11y(&a11y, "items-row-a").expect("row a");
    assert_eq!(r0["role"], "row");
    assert_eq!(r0["rowIndex"], 2);

    // Click the sortable "Name" header -> sorts ascending and exposes aria-sort="ascending".
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("items-col-name"))
        .expect("header rect")
        .rect;
    let (cx, cy) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);

    assert_eq!(rt.state.last_sort, Some(("name".into(), Some(SortDir::Ascending))));
    let a11y2 = rt.accessibility_json();
    assert_eq!(find_a11y(&a11y2, "items-col-name").expect("name")["sort"], "ascending");
}

#[test]
fn headless_virtualized_table_builder_default_and_explicit_growth() {
    let custom = GrowthSpec {
        spring: Spring::new(0.18, 0.0),
        edge: edge::FAST_FEATHER,
    };
    assert_ne!(custom, GrowthSpec::default());
    assert_eq!(Table::new("tbl").growth_spec(), GrowthSpec::default());
    assert_eq!(Table::new("tbl").growth(custom).growth_spec(), custom);

    struct Empty {
        table: TableState,
    }
    let mut empty_rt = Runtime::new(
        Empty { table: TableState::new() },
        |s, _| Table::new("empty").build(&s.table),
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    empty_rt.frame(0.0);
    assert_eq!(
        find_a11y(&empty_rt.accessibility_json(), "empty").expect("empty grid")["role"],
        "grid"
    );

    struct App {
        key: &'static str,
        growth: Option<GrowthSpec>,
        table: TableState,
        rows: Vec<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut builder = Table::new(s.key)
            .label("Catalog")
            .container(col().size(320.0, 160.0))
            .column(TableColumnSpec::new("name", "Name"))
            .row_count(s.rows.len())
            .estimated_row_height(24.0)
            .state(|a: &App| &a.table, |a: &mut App| &mut a.table)
            .row_id(|a: &App, i| Cow::Borrowed(a.rows[i].as_str()))
            .render_header(|h| row().size(120.0, 24.0).child(text(h.column.label.clone())))
            .render_row(|_: &App, r| row().size(240.0, 24.0).child(text(r.id.to_owned())));
        if let Some(spec) = s.growth {
            builder = builder.growth(spec);
        }
        builder.build(&s.table)
    }

    for (key, growth) in [("default-tbl", None), ("custom-tbl", Some(custom))] {
        let rows: Vec<String> = (0..200).map(|i| format!("r{i}")).collect();
        let mut rt = Runtime::new(
            App { key, growth, table: TableState::new(), rows },
            view,
            (340.0, 180.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let a11y = rt.accessibility_json();
        let grid = find_a11y(&a11y, key).expect("grid");
        assert_eq!(grid["role"], "grid");
        assert_eq!(grid["rowCount"], 201);
        let first_key = format!("{key}-row-r0");
        let r0 = find_a11y(&a11y, &first_key).expect("first row");
        assert_eq!(r0["role"], "row");
        assert_eq!(r0["rowIndex"], 2);

        let rows_key = format!("{key}-rows");
        let row_prefix = format!("{key}-row-");
        let elems = rt.elements();
        assert!(elems.iter().any(|e| e.key.as_deref() == Some(rows_key.as_str())));
        let mounted = elems
            .iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(row_prefix.as_str())))
            .count();
        assert!(mounted > 0 && mounted < 200, "expected virtualized window for {key}, got {mounted}");
    }
}

fn has_a11y_state(v: &rune::rune_json::Value, state: &str) -> bool {
    v["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
}

fn center_of<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = rect_of(rt, key).unwrap_or_else(|| panic!("missing element {key}"));
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

#[test]
fn virtualized_grid_keyboard_navigation_reveals_active_row() {
    struct App {
        table: TableState,
        rows: Vec<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        Table::new("grid")
            .label("Spreadsheet")
            .role(TableRole::Grid)
            .container(col().size(320.0, 144.0))
            .column(TableColumnSpec::new("a", "A"))
            .column(TableColumnSpec::new("b", "B"))
            .column(TableColumnSpec::new("c", "C"))
            .row_count(s.rows.len())
            .estimated_row_height(24.0)
            .page_rows(10)
            .state(|a: &App| &a.table, |a: &mut App| &mut a.table)
            .row_id(|a: &App, i| Cow::Borrowed(a.rows[i].as_str()))
            .render_header(|h| row().size(100.0, 24.0).child(text(h.column.label.clone())))
            .render_row(|_: &App, r| {
                row()
                    .size(300.0, 24.0)
                    .child(r.cell(row().size(100.0, 24.0).child(text(format!("{}-a", r.id))), 0))
                    .child(r.cell(row().size(100.0, 24.0).child(text(format!("{}-b", r.id))), 1))
                    .child(r.cell(row().size(100.0, 24.0).child(text(format!("{}-c", r.id))), 2))
            })
            .build(&s.table)
    }

    let assert_row_visible = |rt: &Runtime<App>, row_key: &str| {
        let vp = rect_of(rt, "grid-viewport").expect("viewport rect");
        let rr = rect_of(rt, row_key).unwrap_or_else(|| panic!("{row_key} should be mounted"));
        assert!(
            rr[1] >= vp[1] - 1.0 && rr[1] + rr[3] <= vp[1] + vp[3] + 1.0,
            "{row_key} rect {rr:?} should lie inside viewport {vp:?}"
        );
    };

    let rows: Vec<String> = (0..200).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(
        App { table: TableState::new(), rows },
        view,
        (340.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(rect_of(&rt, "grid-row-r0").is_some());
    assert!(rect_of(&rt, "grid-row-r199").is_none());
    assert_eq!(rt.scroll_offset_f64("grid-viewport").expect("viewport").1, 0.0);

    rt.update(|_, tx| tx.focus("grid", true));
    rt.frame(0.0);

    // Press Down past the initially visible rows -> active row stays scrolled into view.
    for _ in 0..15 {
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.table.active_cell(), Some(CellCoord::new(15, 0)));
    assert!(rt.scroll_offset_f64("grid-viewport").expect("viewport").1 > 0.0);
    assert_row_visible(&rt, "grid-row-r15");

    // PageDown jumps further down into previously unmounted rows and reveals them.
    for _ in 0..3 {
        rt.key(KeyEvent { key: Key::PageDown, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.table.active_cell(), Some(CellCoord::new(45, 0)));
    assert_row_visible(&rt, "grid-row-r45");

    // Real macOS Cmd+End ({ cmd: true, logo: true }) jumps to (199, 2), mounts/reveals it, and updates activeDescendant.
    rt.key(KeyEvent {
        key: Key::End,
        mods: Mods { cmd: true, logo: true, ..Mods::default() },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.table.active_cell(), Some(CellCoord::new(199, 2)));
    assert_row_visible(&rt, "grid-row-r199");
    let a11y = rt.accessibility_json();
    assert_eq!(find_a11y(&a11y, "grid").expect("grid")["activeDescendant"], "grid-cell-199-2");

    // Real Windows/Linux Ctrl+Home ({ cmd: true, ctrl: true }) returns to (0, 0) and scrolls back to the top.
    rt.key(KeyEvent {
        key: Key::Home,
        mods: Mods { cmd: true, ctrl: true, ..Mods::default() },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.table.active_cell(), Some(CellCoord::new(0, 0)));
    assert_row_visible(&rt, "grid-row-r0");
}

#[test]
fn handle_cell_key_and_reveal_scrolls_non_virtual_grid_body() {
    struct App {
        table: TableState,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let mut body = col().w_full();
        for i in 0..30 {
            body = body.child(
                row().key(format!("plain-row-{i}")).size(240.0, 24.0).child(text(format!("Row {i}"))),
            );
        }
        aria_table(col().key("plain-grid").size(240.0, 96.0).focusable(true), TableRole::Grid, Some("Plain"), Some(30), Some(2))
            .on_key(|s: &mut App, ev, tx| {
                s.table
                    .handle_cell_key_and_reveal(
                        ev,
                        tx.key_direction(),
                        30,
                        2,
                        8,
                        Some("plain-grid"),
                        |i| format!("plain-row-{i}"),
                        tx,
                    )
                    .is_some()
            })
            .child(
                col()
                    .key("plain-vp")
                    .w_full()
                    .grow(1.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(body),
            )
    }

    let mut rt = Runtime::new(App { table: TableState::new() }, view, (260.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("plain-grid", true));
    rt.frame(0.0);

    for _ in 0..2 {
        rt.key(KeyEvent { key: Key::PageDown, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.table.active_cell(), Some(CellCoord::new(16, 0)));
    assert!(rt.scroll_offset_f64("plain-vp").expect("plain-vp").1 > 0.0);
    let vp = rect_of(&rt, "plain-vp").expect("plain-vp rect");
    let rr = rect_of(&rt, "plain-row-16").expect("plain-row-16 rect");
    assert!(rr[1] >= vp[1] - 1.0 && rr[1] + rr[3] <= vp[1] + vp[3] + 1.0);
}

#[test]
fn row_render_state_exposes_active_and_selected_cell_ranges_and_aria() {
    type RowCellSnapshot = (Option<usize>, Option<(usize, usize)>, Option<RangeInclusive<usize>>);

    struct App {
        table: TableState,
        rows: Vec<&'static str>,
        seen: Rc<RefCell<BTreeMap<usize, RowCellSnapshot>>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let seen = Rc::clone(&s.seen);
        Table::new("sheet")
            .label("Budget")
            .role(TableRole::Grid)
            .container(col().size(320.0, 200.0))
            .column(TableColumnSpec::new("c0", "C0"))
            .column(TableColumnSpec::new("c1", "C1"))
            .column(TableColumnSpec::new("c2", "C2"))
            .row_count(s.rows.len())
            .estimated_row_height(24.0)
            .state(|a: &App| &a.table, |a: &mut App| &mut a.table)
            .row_id(|a: &App, i| Cow::Borrowed(a.rows[i]))
            .render_header(|h| row().size(90.0, 24.0).child(text(h.column.label.clone())))
            .render_row(move |_: &App, r| {
                seen.borrow_mut().insert(
                    r.index,
                    (r.active_col(), r.selected_cols(), r.selected_col_range()),
                );
                row()
                    .size(270.0, 24.0)
                    .child(r.cell(row().size(90.0, 24.0).child(text(format!("{}-0", r.id))), 0))
                    .child(r.cell(row().size(90.0, 24.0).child(text(format!("{}-1", r.id))), 1))
                    .child(r.cell(row().size(90.0, 24.0).child(text(format!("{}-2", r.id))), 2))
            })
            .build(&s.table)
    }

    let seen = Rc::new(RefCell::new(BTreeMap::new()));
    let mut rt = Runtime::new(
        App {
            table: TableState::new(),
            rows: vec!["r0", "r1", "r2", "r3", "r4", "r5"],
            seen: Rc::clone(&seen),
        },
        view,
        (340.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("sheet", true));
    rt.frame(0.0);

    // Move to (1, 1), then Shift-extend to (2, 2) -> rectangle rows 1..=2, cols 1..=2.
    let plain = Mods::default();
    let shift = Mods { shift: true, ..plain };
    for ev in [
        KeyEvent { key: Key::Down, mods: plain },
        KeyEvent { key: Key::Right, mods: plain },
        KeyEvent { key: Key::Down, mods: shift },
        KeyEvent { key: Key::Right, mods: shift },
    ] {
        rt.key(ev);
        rt.frame(0.016);
    }

    let snap = seen.borrow();
    assert_eq!(snap.get(&0), Some(&(None, None, None)));
    assert_eq!(snap.get(&1), Some(&(None, Some((1, 2)), Some(1..=2))));
    assert_eq!(snap.get(&2), Some(&(Some(2), Some((1, 2)), Some(1..=2))));
    assert_eq!(snap.get(&3), Some(&(None, None, None)));
    drop(snap);

    let a11y = rt.accessibility_json();
    let grid = find_a11y(&a11y, "sheet").expect("sheet grid");
    assert_eq!(grid["activeDescendant"], "sheet-cell-2-2");

    for key in ["sheet-cell-1-1", "sheet-cell-1-2", "sheet-cell-2-1", "sheet-cell-2-2"] {
        let cell = find_a11y(&a11y, key).unwrap_or_else(|| panic!("missing {key}"));
        assert_eq!(cell["role"], "grid-cell");
        assert!(has_a11y_state(cell, "selected"), "{key} should be selected: {cell}");
    }
    for key in ["sheet-cell-0-0", "sheet-cell-1-0", "sheet-cell-2-0"] {
        let cell = find_a11y(&a11y, key).unwrap_or_else(|| panic!("missing {key}"));
        assert_eq!(cell["role"], "grid-cell");
        assert!(has_a11y_state(cell, "unselected"), "{key} should be unselected: {cell}");
    }
}

#[test]
fn cell_pointer_press_shift_click_and_drag_select_rectangles() {
    struct App {
        table: TableState,
        rows: Vec<&'static str>,
        picked: Vec<CellCoord>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        Table::new("sheet")
            .label("Grid")
            .role(TableRole::Grid)
            .container(col().size(320.0, 200.0))
            .column(TableColumnSpec::new("c0", "C0"))
            .column(TableColumnSpec::new("c1", "C1"))
            .column(TableColumnSpec::new("c2", "C2"))
            .row_count(s.rows.len())
            .estimated_row_height(24.0)
            .state(|a: &App| &a.table, |a: &mut App| &mut a.table)
            .row_id(|a: &App, i| Cow::Borrowed(a.rows[i]))
            .on_cell_select(|a: &mut App, coord, _| a.picked.push(coord))
            .render_header(|h| row().size(90.0, 24.0).child(text(h.column.label.clone())))
            .render_row(|_: &App, r| {
                row()
                    .size(270.0, 24.0)
                    .child(r.cell(row().size(90.0, 24.0).child(text(format!("{}-0", r.id))), 0))
                    .child(r.cell(row().size(90.0, 24.0).child(text(format!("{}-1", r.id))), 1))
                    .child(r.cell(row().size(90.0, 24.0).child(text(format!("{}-2", r.id))), 2))
            })
            .build(&s.table)
    }

    let mut rt = Runtime::new(
        App {
            table: TableState::new(),
            rows: vec!["r0", "r1", "r2", "r3", "r4", "r5"],
            picked: Vec::new(),
        },
        view,
        (340.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Plain click places active & anchor on (1, 0) and focuses the grid root.
    let (x0, y0) = center_of(&rt, "sheet-cell-1-0");
    rt.pointer_move(x0, y0);
    rt.pointer_down(x0, y0);
    rt.pointer_up(x0, y0);
    rt.frame(0.016);
    assert_eq!(rt.state.table.cells().active, Some(CellCoord::new(1, 0)));
    assert_eq!(rt.state.table.cells().anchor, Some(CellCoord::new(1, 0)));
    assert_eq!(rt.state.table.focused_row(), Some(1));
    assert_eq!(rt.state.picked, vec![CellCoord::new(1, 0)]);

    // Keyboard arrow moves from the pointer-selected cell to (1, 1).
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.016);
    assert_eq!(rt.state.table.cells().active, Some(CellCoord::new(1, 1)));
    assert_eq!(rt.state.table.cells().anchor, Some(CellCoord::new(1, 1)));

    // Shift-click on (3, 2) extends from the keyboard anchor (1, 1) into a rectangle.
    let (x1, y1) = center_of(&rt, "sheet-cell-3-2");
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_move(x1, y1);
    rt.pointer_down(x1, y1);
    rt.pointer_up(x1, y1);
    rt.frame(0.016);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(0.016);
    assert_eq!(rt.state.table.cells().anchor, Some(CellCoord::new(1, 1)));
    assert_eq!(rt.state.table.cells().active, Some(CellCoord::new(3, 2)));
    assert_eq!(rt.state.table.cells().range(), Some((CellCoord::new(1, 1), CellCoord::new(3, 2))));
    assert!(rt.state.table.is_cell_selected(CellCoord::new(2, 1)));
    assert!(!rt.state.table.is_cell_selected(CellCoord::new(2, 0)));

    let a11y = rt.accessibility_json();
    assert_eq!(find_a11y(&a11y, "sheet").expect("sheet")["activeDescendant"], "sheet-cell-3-2");
    assert!(has_a11y_state(find_a11y(&a11y, "sheet-cell-2-2").expect("cell 2-2"), "selected"));

    // Press on (0, 2) and drag over (2, 0) draws the normalized rectangle (0, 0)..=(2, 2).
    let (xd0, yd0) = center_of(&rt, "sheet-cell-0-2");
    let (xd1, yd1) = center_of(&rt, "sheet-cell-2-0");
    rt.pointer_move(xd0, yd0);
    rt.pointer_down(xd0, yd0);
    rt.frame(0.016);
    assert_eq!(rt.state.table.cells().anchor, Some(CellCoord::new(0, 2)));
    assert_eq!(rt.state.table.cells().active, Some(CellCoord::new(0, 2)));

    rt.pointer_move(xd1, yd1);
    rt.frame(0.016);
    assert_eq!(rt.state.table.cells().anchor, Some(CellCoord::new(0, 2)));
    assert_eq!(rt.state.table.cells().active, Some(CellCoord::new(2, 0)));
    assert_eq!(rt.state.table.cells().range(), Some((CellCoord::new(0, 0), CellCoord::new(2, 2))));

    rt.pointer_up(xd1, yd1);
    rt.frame(0.016);
    assert!(!rt.state.table.is_cell_dragging());

    // Moving over another cell after release must not alter the rectangle.
    let (x_after, y_after) = center_of(&rt, "sheet-cell-4-1");
    rt.pointer_move(x_after, y_after);
    rt.frame(0.016);
    assert_eq!(rt.state.table.cells().active, Some(CellCoord::new(2, 0)));
    assert_eq!(rt.state.table.cells().anchor, Some(CellCoord::new(0, 2)));
}

#[test]
fn custom_cell_key_stays_consistent_with_active_descendant_and_reveal() {
    struct App {
        table: TableState,
        rows: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .child(
                Table::new("cgrid")
                    .label("Custom")
                    .role(TableRole::Grid)
                    .container(col().size(240.0, 96.0))
                    .column(TableColumnSpec::new("a", "A"))
                    .column(TableColumnSpec::new("b", "B"))
                    .row_count(s.rows.len())
                    .estimated_row_height(24.0)
                    .state(|a: &App| &a.table, |a: &mut App| &mut a.table)
                    .row_id(|a: &App, i| Cow::Borrowed(a.rows[i]))
                    .render_header(|h| row().size(100.0, 24.0).child(text(h.column.label.clone())))
                    .render_row(|_: &App, r| {
                        row()
                            .size(200.0, 24.0)
                            .child(r.cell(
                                row().key(format!("custom-{}-0", r.id)).size(100.0, 24.0).child(text("A")),
                                0,
                            ))
                            .child(r.cell(
                                row().key(format!("custom-{}-1", r.id)).size(100.0, 24.0).child(text("B")),
                                1,
                            ))
                    })
                    .build(&s.table),
            )
            .child(
                Table::new("ctbl")
                    .label("Static")
                    .role(TableRole::Table)
                    .container(col().size(240.0, 72.0))
                    .column(TableColumnSpec::new("a", "A"))
                    .row_count(1)
                    .estimated_row_height(24.0)
                    .render_row(|_: &App, r| {
                        row().size(200.0, 24.0).child(r.cell(
                            row().key("static-custom-cell").size(100.0, 24.0).child(text("S")),
                            0,
                        ))
                    })
                    .build(&s.table),
            )
    }

    let mut rt = Runtime::new(
        App { table: TableState::new(), rows: vec!["r0", "r1", "r2", "r3", "r4"] },
        view,
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("cgrid", true));
    rt.frame(0.0);

    rt.key(KeyEvent {
        key: Key::End,
        mods: Mods { cmd: true, ctrl: true, ..Mods::default() },
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    let a11y = rt.accessibility_json();
    assert_eq!(
        find_a11y(&a11y, "cgrid").expect("cgrid")["activeDescendant"],
        "cgrid-cell-4-1"
    );
    let active_cell = find_a11y(&a11y, "cgrid-cell-4-1").expect("canonical active cell");
    assert_eq!(active_cell["role"], "grid-cell");
    assert!(has_a11y_state(active_cell, "selected"));
    assert!(find_a11y(&a11y, "static-custom-cell").is_some());
}

#[test]
fn table_row_render_state_preserves_struct_literal_backwards_compatibility() {
    let state = TableRowRenderState {
        index: 2,
        row_index: 4,
        id: "r2",
        selected: true,
        focused: false,
        nesting: None,
    };
    let TableRowRenderState { index, row_index, id, selected, focused, nesting } = state;
    assert_eq!((index, row_index, id, selected, focused, nesting), (2, 4, "r2", true, false, None));
    assert_eq!(state.active_col(), None);
    assert_eq!(state.selected_cols(), None);
    assert_eq!(state.selected_col_range(), None);
    assert_eq!(state.cells(), CellSelection::default());
    assert!(!state.is_cell_active(0));
    assert!(!state.is_cell_selected(0));
}

#[test]
fn multi_select_row_clicks_support_shift_cmd_shift_and_default_ids() {
    struct App {
        table: TableState,
        rows: Vec<&'static str>,
        use_row_id: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut tbl = Table::new("multi")
            .label("Items")
            .container(col().size(240.0, 200.0))
            .column(TableColumnSpec::new("name", "Name"))
            .row_count(s.rows.len())
            .estimated_row_height(24.0)
            .multi_select(true)
            .state(|a: &App| &a.table, |a: &mut App| &mut a.table)
            .render_header(|h| row().size(200.0, 24.0).child(text(h.column.label.clone())))
            .render_row(|_: &App, r| row().size(200.0, 24.0).child(text(r.id.to_owned())));
        if s.use_row_id {
            tbl = tbl.row_id(|a: &App, i| Cow::Borrowed(a.rows[i]));
        }
        tbl.build(&s.table)
    }

    fn click_row(rt: &mut Runtime<App>, key: &str, mods: Mods) {
        let (x, y) = center_of(rt, key);
        rt.physical_input(PhysicalInput::Modifiers(mods));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        rt.frame(0.016);
    }

    fn selected_sorted(st: &TableState) -> Vec<&str> {
        let mut out: Vec<&str> = st.selected_rows().iter().map(String::as_str).collect();
        out.sort_unstable();
        out
    }

    let plain = Mods::default();
    let shift = Mods { shift: true, ..plain };
    let cmd = Mods { cmd: true, ..plain };
    let cmd_shift = Mods { cmd: true, shift: true, ..plain };

    let mut rt = Runtime::new(
        App {
            table: TableState::new(),
            rows: vec!["r0", "r1", "r2", "r3", "r4", "r5"],
            use_row_id: true,
        },
        view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Plain click on r1 selects {r1} and anchors at r1.
    click_row(&mut rt, "multi-row-r1", plain);
    assert_eq!(selected_sorted(&rt.state.table), ["r1"]);
    assert_eq!(rt.state.table.focused_row(), Some(1));

    // Shift-click on r3 extends range from anchor r1 -> {r1, r2, r3}.
    click_row(&mut rt, "multi-row-r3", shift);
    assert_eq!(selected_sorted(&rt.state.table), ["r1", "r2", "r3"]);
    assert_eq!(rt.state.table.focused_row(), Some(3));

    // Cmd+Shift-click on r4 extends from anchor r1 -> {r1, r2, r3, r4} (must not wipe to {r4}).
    click_row(&mut rt, "multi-row-r4", cmd_shift);
    assert_eq!(selected_sorted(&rt.state.table), ["r1", "r2", "r3", "r4"]);
    assert_eq!(rt.state.table.focused_row(), Some(4));

    let a11y = rt.accessibility_json();
    for id in ["r1", "r2", "r3", "r4"] {
        let n = find_a11y(&a11y, &format!("multi-row-{id}")).expect("selected row");
        assert!(has_a11y_state(n, "selected"), "{id} must be aria-selected: {n}");
    }
    for id in ["r0", "r5"] {
        let n = find_a11y(&a11y, &format!("multi-row-{id}")).expect("unselected row");
        assert!(!has_a11y_state(n, "selected"), "{id} must not be aria-selected: {n}");
    }

    // Cmd-click toggles r2 off and moves anchor to r2; reverse Shift-click on r0 selects {r0..=r2}.
    click_row(&mut rt, "multi-row-r2", cmd);
    assert_eq!(selected_sorted(&rt.state.table), ["r1", "r3", "r4"]);
    click_row(&mut rt, "multi-row-r0", shift);
    assert_eq!(selected_sorted(&rt.state.table), ["r0", "r1", "r2"]);
    assert_eq!(rt.state.table.focused_row(), Some(0));

    // Default numeric IDs (no row_id callback) also support Shift-click ranges.
    let mut rt_num = Runtime::new(
        App {
            table: TableState::new(),
            rows: vec!["r0", "r1", "r2", "r3", "r4", "r5"],
            use_row_id: false,
        },
        view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt_num.frame(0.0);
    click_row(&mut rt_num, "multi-row-1", plain);
    click_row(&mut rt_num, "multi-row-4", shift);
    assert_eq!(selected_sorted(&rt_num.state.table), ["1", "2", "3", "4"]);

    // Reordering or shrinking live rows before a queued Shift-click fires (prior to next frame)
    // must resolve against the rendered snapshot rather than panicking OOB or mis-indexing.
    let mut rt_mut = Runtime::new(
        App {
            table: TableState::new(),
            rows: vec!["r0", "r1", "r2", "r3", "r4", "r5"],
            use_row_id: true,
        },
        view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt_mut.frame(0.0);
    click_row(&mut rt_mut, "multi-row-r1", plain);
    let (x4, y4) = center_of(&rt_mut, "multi-row-r4");
    rt_mut.physical_input(PhysicalInput::Modifiers(shift));
    rt_mut.frame(0.016);
    rt_mut.update(|a, _| a.rows.reverse());
    rt_mut.pointer_move(x4, y4);
    rt_mut.pointer_down(x4, y4);
    rt_mut.pointer_up(x4, y4);
    rt_mut.frame(0.016);
    rt_mut.physical_input(PhysicalInput::Modifiers(plain));
    rt_mut.frame(0.016);
    assert_eq!(selected_sorted(&rt_mut.state.table), ["r1", "r2", "r3", "r4"]);

    // After reverse, r1 sits at rendered index 4 and r0 at rendered index 5; truncating live
    // rows to 2 before the queued Shift-click fires must not panic out of bounds.
    rt_mut.settle_all();
    rt_mut.frame(0.0);
    click_row(&mut rt_mut, "multi-row-r1", plain);
    let (x0, y0) = center_of(&rt_mut, "multi-row-r0");
    rt_mut.physical_input(PhysicalInput::Modifiers(shift));
    rt_mut.frame(0.016);
    rt_mut.update(|a, _| a.rows.truncate(2));
    rt_mut.pointer_move(x0, y0);
    rt_mut.pointer_down(x0, y0);
    rt_mut.pointer_up(x0, y0);
    rt_mut.frame(0.016);
    rt_mut.physical_input(PhysicalInput::Modifiers(plain));
    rt_mut.frame(0.016);
    assert_eq!(selected_sorted(&rt_mut.state.table), ["r0", "r1"]);
}

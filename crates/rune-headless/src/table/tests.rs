use std::borrow::Cow;

use rune::{Cx, Direction, El, Env, GrowthSpec, Key, KeyEvent, Mods, Runtime, Spring, col, edge, row, text};

use super::*;

fn find_a11y<'a>(v: &'a serde_json::Value, k: &str) -> Option<&'a serde_json::Value> {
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
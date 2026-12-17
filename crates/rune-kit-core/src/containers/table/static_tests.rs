//! Unit and headless runtime tests for static (`role="table"`), row-header (`role="rowheader"`),
//! and `Table::new_static` / `Table::role(TableRole::Table)` configurations.

use std::borrow::Cow;

use rune::{Align, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::{Cell, SortDir, Table, TableColumn, TableRole, TableState};
use crate::Kit;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?
        .as_array()?
        .iter()
        .find_map(|c| find_a11y(c, key))
}

fn find_a11y_path<'a>(v: &'a rune::rune_json::Value, keys: &[&str]) -> Option<&'a rune::rune_json::Value> {
    let (&first, rest) = keys.split_first()?;
    let node = find_a11y(v, first)?;
    if rest.is_empty() { Some(node) } else { find_a11y_path(node, rest) }
}

fn has_state(v: &rune::rune_json::Value, state: &str) -> bool {
    v.get("states")
        .and_then(|s| s.as_array())
        .is_some_and(|arr| arr.iter().any(|s| s.as_str() == Some(state)))
}

fn any_a11y(v: &rune::rune_json::Value, pred: &impl Fn(&rune::rune_json::Value) -> bool) -> bool {
    if pred(v) {
        return true;
    }
    v.get("children")
        .and_then(|c| c.as_array())
        .is_some_and(|arr| arr.iter().any(|c| any_a11y(c, pred)))
}

#[test]
fn static_table_emits_table_role_row_headers_cells_and_no_grid_chrome() {
    struct Metric {
        id: &'static str,
        name: &'static str,
        label: Option<&'static str>,
        value: &'static str,
        note: &'static str,
    }
    struct App {
        rows: Vec<Metric>,
    }

    assert!(!TableColumn::new("a", "A").is_row_header());
    assert!(TableColumn::new("a", "A").row_header(true).is_row_header());

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(480.0, 200.0).child(
            Table::new_static(|s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].id))
                .key("metrics")
                .name("Metrics")
                .column(TableColumn::new("metric", "Metric").row_header(true).flex(1.0))
                .column(TableColumn::new("value", "Value").width(100.0).align(Align::End))
                .column(TableColumn::new("note", "Note").width(120.0))
                .cell(|s: &App, i, col| match col {
                    "metric" => {
                        let c = Cell::text(s.rows[i].name);
                        match s.rows[i].label {
                            Some(lbl) => c.label(lbl),
                            None => c,
                        }
                    }
                    "value" => Cell::text(s.rows[i].value).mono(),
                    _ => Cell::text(s.rows[i].note).muted(),
                })
                .build(s, &k)
                .h(200.0),
        )
    }

    let app = App {
        rows: vec![
            Metric { id: "r0", name: "Latency", label: None, value: "12 ms", note: "p99" },
            Metric { id: "r1", name: "Err", label: Some("Error rate"), value: "0.1%", note: "ok" },
        ],
    };
    let mut rt = Runtime::new(app, view, (480.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let els = rt.elements();
    let tree = rt.accessibility_json();

    let root_el = els.iter().find(|e| e.key.as_deref() == Some("metrics")).expect("metrics root");
    assert!(!root_el.focusable, "static TableRole::Table must not be focusable");
    assert!(els.iter().all(|e| e.key.as_deref() != Some("resize")), "static table suppresses dead resize handles");
    assert!(
        !any_a11y(&tree, &|n| matches!(n.get("role").and_then(|r| r.as_str()), Some("splitter" | "separator"))),
        "static table must emit zero splitter/separator nodes"
    );

    let root_a11y = find_a11y(&tree, "metrics").expect("metrics a11y");
    assert_eq!(root_a11y["role"], "table");
    assert_eq!(root_a11y["name"], "Metrics");
    assert!(root_a11y.get("activeDescendant").is_none());

    // Rows in role="table" must omit aria-selected (neither selected nor unselected).
    for row_key in ["r0", "r1"] {
        let row_a11y = find_a11y(&tree, row_key).expect(row_key);
        assert_eq!(row_a11y["role"], "row");
        assert!(!has_state(row_a11y, "selected"), "{row_key} must not carry selected state");
        assert!(!has_state(row_a11y, "unselected"), "{row_key} must not carry unselected state");
    }

    // Row header without Cell::label derives name from text child with zero duplicate-name echo.
    let rh0_el = els.iter().find(|e| e.path.ends_with("r0/metric")).expect("r0/metric el");
    assert_eq!(rh0_el.role, "rowheader");
    assert_eq!(rh0_el.label, None, "unset Cell::label must not echo visible text onto rowheader");
    let rh0_a11y = find_a11y_path(&tree, &["r0", "metric"]).expect("r0/metric a11y");
    assert_eq!(rh0_a11y["role"], "row-header");
    assert_eq!(rh0_a11y["name"], "Latency");
    assert_eq!(rh0_a11y["columnIndex"], 1);

    // Row header with explicit Cell::label overrides the accessible name cleanly.
    let rh1_el = els.iter().find(|e| e.path.ends_with("r1/metric")).expect("r1/metric el");
    assert_eq!(rh1_el.label.as_deref(), Some("Error rate"));
    let rh1_a11y = find_a11y_path(&tree, &["r1", "metric"]).expect("r1/metric a11y");
    assert_eq!(rh1_a11y["role"], "row-header");
    assert_eq!(rh1_a11y["name"], "Error rate");

    // Regular columns under TableRole::Table emit role="cell" (never "gridcell").
    let val0_a11y = find_a11y_path(&tree, &["r0", "value"]).expect("r0/value a11y");
    assert_eq!(val0_a11y["role"], "cell");
    assert_eq!(val0_a11y["name"], "12 ms");
    let note0_a11y = find_a11y_path(&tree, &["r0", "note"]).expect("r0/note a11y");
    assert_eq!(note0_a11y["role"], "cell");
}

#[test]
fn stateful_table_with_static_role_omits_grid_selection_but_supports_sorting() {
    struct Row {
        id: &'static str,
        score: u32,
    }
    struct App {
        rows: Vec<Row>,
        table: TableState,
        sorts: Vec<(String, SortDir)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(420.0, 180.0).child(
            Table::new(
                |s: &App| &s.table,
                |s: &mut App| &mut s.table,
                |s: &App| s.rows.len(),
                |s: &App, i| Cow::Borrowed(s.rows[i].id),
            )
            .role(TableRole::Table)
            .name("Scores")
            .column(TableColumn::new("name", "Name").row_header(true).flex(1.0).sortable())
            .column(TableColumn::new("score", "Score").width(90.0).align(Align::End).sortable())
            .cell(|s: &App, i, col| match col {
                "name" => Cell::text(s.rows[i].id),
                _ => Cell::text(s.rows[i].score.to_string()).mono(),
            })
            .on_sort(|s: &mut App, col, dir, _| {
                s.sorts.push((col.to_owned(), dir));
                s.rows.sort_by(|a, b| match col {
                    "score" => dir.apply(a.score.cmp(&b.score)),
                    _ => dir.apply(a.id.cmp(b.id)),
                });
            })
            .build(s, &k)
            .h(180.0),
        )
    }

    let mut table = TableState::new();
    table.select("beta");
    let app = App {
        rows: vec![Row { id: "beta", score: 20 }, Row { id: "alpha", score: 50 }],
        table,
        sorts: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (420.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let els = rt.elements();
    let tree = rt.accessibility_json();
    let root_el = els.iter().find(|e| e.key.as_deref() == Some("table")).expect("table root");
    assert!(!root_el.focusable);
    let root_a11y = find_a11y(&tree, "table").expect("table a11y");
    assert_eq!(root_a11y["role"], "table");
    assert!(root_a11y.get("activeDescendant").is_none());

    let beta_row = find_a11y(&tree, "beta").expect("beta row");
    assert!(!has_state(beta_row, "selected"));
    assert!(!has_state(beta_row, "unselected"));
    assert_eq!(find_a11y_path(&tree, &["beta", "name"]).unwrap()["role"], "row-header");
    assert_eq!(find_a11y_path(&tree, &["beta", "score"]).unwrap()["role"], "cell");

    // Clicking the sortable Score header still sorts via TableState + on_sort.
    let score_hdr = els.iter().find(|e| e.path.ends_with("header/score")).expect("score header").rect;
    let (cx, cy) = (score_hdr[0] + score_hdr[2] * 0.5, score_hdr[1] + score_hdr[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    assert_eq!(rt.state.table.sort(), Some(("score", SortDir::Ascending)));
    assert_eq!(rt.state.sorts, vec![("score".to_owned(), SortDir::Ascending)]);
    assert_eq!(rt.state.rows[0].id, "beta");

    rt.frame(1.0);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0);
    assert_eq!(rt.state.table.sort(), Some(("score", SortDir::Descending)));
    assert_eq!(rt.state.rows[0].id, "alpha");
}

#[test]
fn static_wide_table_disables_column_windowing_so_all_columns_stay_mounted() {
    struct App {
        rows: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut t = Table::new_static(|s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i]))
            .key("wide-static")
            .scroll_wide(true)
            .virtual_columns(true);
        for c in 0..12 {
            t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(100.0));
        }
        col().size(300.0, 140.0).child(
            t.cell(|s: &App, i, col| Cell::text(format!("{}:{col}", s.rows[i])))
                .build(s, &k)
                .h(140.0),
        )
    }

    let mut rt = Runtime::new(App { rows: vec!["r0", "r1"] }, view, (300.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();

    for c in 0..12 {
        assert!(
            els.iter().any(|e| e.path.ends_with(&format!("header/c{c}"))),
            "wide stateless table must mount header column c{c}"
        );
        assert!(
            els.iter().any(|e| e.path.ends_with(&format!("r0/c{c}"))),
            "wide stateless table must mount body column c{c}"
        );
    }
    assert!(
        els.iter().all(|e| !e.key.as_deref().is_some_and(|k| k.starts_with("spacer-"))),
        "wide stateless table must not emit column windowing spacers"
    );
}

#[test]
fn stateful_table_key_override_keeps_keyboard_scroll_reveal_in_sync() {
    struct App {
        rows: Vec<String>,
        table: TableState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(360.0, 160.0).child(
            Table::new(
                |s: &App| &s.table,
                |s: &mut App| &mut s.table,
                |s: &App| s.rows.len(),
                |s: &App, i| Cow::Borrowed(s.rows[i].as_str()),
            )
            .key("custom-grid")
            .column(TableColumn::new("name", "Name").flex(1.0))
            .cell(|s: &App, i, _| Cell::text(&s.rows[i]))
            .build(s, &k)
            .h(160.0),
        )
    }

    let app = App {
        rows: (0..40).map(|i| format!("row-{i}")).collect(),
        table: TableState::new(), // TableState::key stays default "table" while Table::key is "custom-grid"
    };
    let mut rt = Runtime::new(app, view, (360.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| tx.focus("custom-grid", false));
    rt.frame(0.0);
    let scroll_before = rt.scroll_offset_f64("custom-grid/viewport").expect("custom viewport scroll").1;
    assert_eq!(scroll_before, 0.0);

    rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.table.cursor(), Some("row-39"));
    let scroll_after = rt.scroll_offset_f64("custom-grid/viewport").expect("custom viewport scroll").1;
    assert!(
        scroll_after > 100.0,
        "End key must scroll custom-keyed table viewport to reveal row-39: before={scroll_before} after={scroll_after}"
    );
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("row-39")),
        "row-39 must be mounted after keyboard reveal on custom-keyed table"
    );
}
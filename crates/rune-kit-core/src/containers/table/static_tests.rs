//! Unit and headless runtime tests for static (`role="table"`), row-header (`role="rowheader"`),
//! and `Table::new_static` / `Table::role(TableRole::Table)` configurations.

use std::borrow::Cow;

use rune::{Align, Cx, El, Env, Runtime, col};

use super::{Cell, SortDir, Table, TableColumn, TableRole, TableState};
use crate::Kit;

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?
        .as_array()?
        .iter()
        .find_map(|c| find_a11y(c, key))
}

fn find_a11y_path<'a>(v: &'a serde_json::Value, keys: &[&str]) -> Option<&'a serde_json::Value> {
    let (&first, rest) = keys.split_first()?;
    let node = find_a11y(v, first)?;
    if rest.is_empty() { Some(node) } else { find_a11y_path(node, rest) }
}

fn has_state(v: &serde_json::Value, state: &str) -> bool {
    v.get("states")
        .and_then(|s| s.as_array())
        .is_some_and(|arr| arr.iter().any(|s| s.as_str() == Some(state)))
}

fn any_a11y(v: &serde_json::Value, pred: &impl Fn(&serde_json::Value) -> bool) -> bool {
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
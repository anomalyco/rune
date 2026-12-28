//! Headless runtime tests for opt-in per-row memoization via [`Table::row_version`].

use std::borrow::Cow;
use std::cell::{Cell as StdCell, RefCell};

use rune::{Color, Cx, El, Env, Runtime, col};

use super::{Cell, SortDir, Table, TableColumn, TableRowNesting, TableState};
use crate::Kit;

const W: f32 = 600.0;
const H: f32 = 320.0;

struct Row {
    id: String,
    name: String,
    value: u32,
    rev: u64,
    height: Option<f32>,
    expanded: Option<bool>,
}

struct App {
    rows: Vec<Row>,
    table: TableState,
    use_memo: bool,
    zebra: bool,
    dark: bool,
    tint: bool,
    with_heights: bool,
    with_nesting: bool,
    tick: u64,
    built_rows: RefCell<Vec<usize>>,
    decorated_rows: RefCell<Vec<usize>>,
    selected_log: Vec<String>,
}

impl App {
    fn new(count: usize, use_memo: bool) -> Self {
        let rows = (0..count)
            .map(|i| Row {
                id: format!("r{i}"),
                name: format!("Item {i}"),
                value: 1_000 + i as u32,
                rev: 0,
                height: None,
                expanded: None,
            })
            .collect();
        Self {
            rows,
            table: TableState::new().key("memo-tbl"),
            use_memo,
            zebra: false,
            dark: false,
            tint: false,
            with_heights: false,
            with_nesting: false,
            tick: 0,
            built_rows: RefCell::new(Vec::new()),
            decorated_rows: RefCell::new(Vec::new()),
            selected_log: Vec::new(),
        }
    }

    fn take_built(&self) -> Vec<usize> {
        let mut v = std::mem::take(&mut *self.built_rows.borrow_mut());
        v.sort_unstable();
        v.dedup();
        v
    }

    fn take_decorated(&self) -> Vec<usize> {
        let mut v = std::mem::take(&mut *self.decorated_rows.borrow_mut());
        v.sort_unstable();
        v
    }
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let mut k = Kit::neutral(s.dark);
    if s.tint {
        k.c.text_base = Color { r: 0.9, g: 0.1, b: 0.2, a: 1.0 };
    }
    let mut t = Table::new(
        |s: &App| &s.table,
        |s: &mut App| &mut s.table,
        |s: &App| s.rows.len(),
        |s: &App, i| Cow::Borrowed(s.rows[i].id.as_str()),
    )
    .name("Rows")
    .zebra(s.zebra)
    .cursor_outline(true)
    .column(TableColumn::new("name", "Name").flex(1.0).sortable())
    .column(TableColumn::new("value", "Value").width(90.0).sortable())
    .cell(|s: &App, i, col_id| {
        s.built_rows.borrow_mut().push(i);
        match col_id {
            "name" => Cell::text(&s.rows[i].name),
            _ => Cell::text(s.rows[i].value.to_string()),
        }
    })
    .row(|s: &App, i, r| {
        s.decorated_rows.borrow_mut().push(i);
        r
    })
    .on_select(|s: &mut App, id, _| s.selected_log.push(id.to_owned()));
    if s.use_memo {
        t = t.row_version(|s: &App, i| s.rows[i].rev);
    }
    if s.with_heights {
        t = t.virtual_row_heights(|s: &App, i| s.rows[i].height);
    }
    if s.with_nesting {
        t = t.row_nesting(|s: &App, i| match s.rows[i].expanded {
            Some(open) => TableRowNesting::branch(0, open),
            None => TableRowNesting::leaf(0),
        });
    }
    col().size(W, H).child(t.build(s, &k).grow(1.0).min_h(0.0))
}

fn settle<S: 'static>(rt: &mut Runtime<S>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn commit_rebuilt<S: 'static>(rt: &mut Runtime<S>, f: impl FnOnce(&mut S)) -> usize {
    let before = rt.frame_damage().commit;
    rt.update(|s, _| f(s));
    rt.frame(1.0 / 60.0);
    let d = rt.frame_damage();
    if d.commit == before { 0 } else { d.rebuilt.len() }
}

fn has_text<S: 'static>(rt: &Runtime<S>, needle: &str) -> bool {
    rt.elements().iter().any(|e| !e.exiting && e.text.as_deref() == Some(needle))
}

fn row_fill<S: 'static>(rt: &Runtime<S>, key: &str) -> Color {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.role == "row" && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing row {key}"))
        .fill
}

#[test]
fn row_version_keeps_unchanged_rows_and_rebuilds_only_changed_row() {
    let mut rt = Runtime::new(App::new(200, true), view, (W, H), Env::new(false, 1.0));
    settle(&mut rt, 10);
    // Warm-up commit so deferred virtual_rows overscan finishes mounting before measuring hits.
    commit_rebuilt(&mut rt, |s| s.tick += 1);
    settle(&mut rt, 4);
    let initial = rt.state.take_built();
    rt.state.take_decorated();
    assert!(initial.len() > 5 && initial.len() < 200, "expected virtualized window, got {}", initial.len());

    // Unrelated state change keeps every mounted row.
    let memo_idle = commit_rebuilt(&mut rt, |s| s.tick += 1);
    assert_eq!(rt.state.take_built(), Vec::<usize>::new(), "unrelated commit must keep all mounted rows");
    assert_eq!(rt.state.take_decorated(), Vec::<usize>::new(), "unrelated commit must skip row decorator");
    assert!(rt.state.table.built_row_window(200).is_some(), "memo hits must still record built_row_window");

    // Off-screen row mutation keeps every mounted row.
    let memo_off = commit_rebuilt(&mut rt, |s| {
        s.rows[190].value += 500;
        s.rows[190].rev += 1;
    });
    assert!(rt.state.take_built().is_empty(), "off-screen change must keep all mounted rows");
    assert!(rt.state.take_decorated().is_empty());

    // Visible row mutation rebuilds only that row and updates its rendered text.
    let memo_on = commit_rebuilt(&mut rt, |s| {
        s.rows[2].value = 9_999;
        s.rows[2].rev += 1;
    });
    assert_eq!(rt.state.take_built(), vec![2]);
    assert_eq!(rt.state.take_decorated(), vec![2]);
    assert!(has_text(&rt, "9999"), "updated cell text should be mounted");

    // Without row_version, every mounted row still rebuilds on each commit.
    let mut plain = Runtime::new(App::new(200, false), view, (W, H), Env::new(false, 1.0));
    settle(&mut plain, 10);
    commit_rebuilt(&mut plain, |s| s.tick += 1);
    settle(&mut plain, 4);
    plain.state.take_built();
    let plain_off = commit_rebuilt(&mut plain, |s| {
        s.rows[190].value += 500;
        s.rows[190].rev += 1;
    });
    let plain_built = plain.state.take_built();
    assert!(plain_built.len() > 5, "default Table must still rebuild mounted rows");
    assert!(memo_idle < plain_off, "memo idle ({memo_idle}) should rebuild fewer nodes than plain ({plain_off})");
    assert!(memo_off * 2 < plain_off, "memo off-screen ({memo_off}) should be far smaller than plain ({plain_off})");
    assert!(memo_on * 2 < plain_off, "memo single-row ({memo_on}) should be far smaller than plain ({plain_off})");
}

#[test]
fn row_version_invalidates_on_table_state_layout_and_theme_changes() {
    let mut app = App::new(60, true);
    app.table = TableState::new().key("memo-tbl").multi_select(true);
    app.with_heights = true;
    app.with_nesting = true;
    app.rows[0].expanded = Some(false);

    let mut rt = Runtime::new(app, view, (W, H), Env::new(false, 1.0));
    settle(&mut rt, 10);
    commit_rebuilt(&mut rt, |s| s.tick += 1);
    settle(&mut rt, 4);
    let mounted = rt.state.take_built().len();
    assert!(mounted > 5);

    // Selection changes rebuild only the affected rows (a deselected row may reuse its cached
    // unselected subtree from the cold memo cache, so also verify its rendered fill).
    let unselected_fill = row_fill(&rt, "r1");
    commit_rebuilt(&mut rt, |s| s.table.select("r1"));
    assert_eq!(rt.state.take_built(), vec![1]);
    settle(&mut rt, 60);
    let selected_fill = row_fill(&rt, "r1");
    assert!(selected_fill.a > unselected_fill.a + 0.01, "selected row should show selection fill: {selected_fill:?}");

    commit_rebuilt(&mut rt, |s| s.table.select("r3"));
    let moved = rt.state.take_built();
    assert!(moved.contains(&3) && moved.iter().all(|&i| i == 1 || i == 3), "unexpected rebuilt rows: {moved:?}");
    settle(&mut rt, 60);
    let r1_after = row_fill(&rt, "r1");
    let r3_after = row_fill(&rt, "r3");
    assert!((r1_after.a - unselected_fill.a).abs() < 1e-3, "deselected row must drop selection fill: got {r1_after:?}, selected was {selected_fill:?}");
    assert!((r3_after.a - selected_fill.a).abs() < 1e-3, "newly selected row must show selection fill: got {r3_after:?}, expected {selected_fill:?}");

    // Clearing the multi-select cursor without changing selection rebuilds only the cursor row.
    commit_rebuilt(&mut rt, |s| s.table.clear_cursor());
    assert_eq!(rt.state.take_built(), vec![3]);

    // Per-row height override rebuilds only that row.
    commit_rebuilt(&mut rt, |s| s.rows[4].height = Some(40.0));
    assert_eq!(rt.state.take_built(), vec![4]);

    // Per-row tree nesting change rebuilds only that row.
    commit_rebuilt(&mut rt, |s| s.rows[0].expanded = Some(true));
    assert_eq!(rt.state.take_built(), vec![0]);

    // Swapping two rows without bumping rev rebuilds both (index/aria-rowindex/press handler).
    commit_rebuilt(&mut rt, |s| s.rows.swap(0, 1));
    assert_eq!(rt.state.take_built(), vec![0, 1]);

    // Clicking the swapped row at index 0 selects the new row ("r1"), and clicking an untouched
    // memo-reused row at index 2 selects "r2".
    for expected in ["r1", "r2"] {
        let row_el = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.role == "row" && e.key.as_deref() == Some(expected))
            .unwrap_or_else(|| panic!("missing row {expected}"));
        let (x, y) = (row_el.rect[0] + 40.0, row_el.rect[1] + row_el.rect[3] * 0.5);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt, 2);
        assert_eq!(rt.state.selected_log.last().map(String::as_str), Some(expected));
    }
    rt.state.take_built();

    // Sort, column width, column order, column visibility, zebra, and theme invalidate mounted rows.
    commit_rebuilt(&mut rt, |s| s.table.set_sort("name", SortDir::Descending));
    assert!(rt.state.take_built().len() >= 5, "sort change must rebuild mounted rows");

    commit_rebuilt(&mut rt, |s| s.table.set_column_width("value", 140.0));
    assert!(rt.state.take_built().len() >= 5, "column width change must rebuild mounted rows");

    commit_rebuilt(&mut rt, |s| s.table.set_column_order(["value", "name"]));
    assert!(rt.state.take_built().len() >= 5, "column order change must rebuild mounted rows");

    commit_rebuilt(&mut rt, |s| s.table.hide_column("value"));
    assert!(rt.state.take_built().len() >= 5, "hiding a column must rebuild mounted rows");
    assert!(!has_text(&rt, "1002"), "hidden column cell must be removed");

    commit_rebuilt(&mut rt, |s| s.table.show_column("value"));
    assert!(has_text(&rt, "1002"), "shown column cell must return");
    rt.state.take_built();

    commit_rebuilt(&mut rt, |s| s.zebra = true);
    assert!(rt.state.take_built().len() >= 5, "zebra toggle must rebuild mounted rows");

    commit_rebuilt(&mut rt, |s| s.dark = true);
    assert!(rt.state.take_built().len() >= 5, "theme dark/light flip must rebuild mounted rows");

    commit_rebuilt(&mut rt, |s| s.tint = true);
    assert!(rt.state.take_built().len() >= 5, "theme color token change must rebuild mounted rows");

    // Back to steady state: zero rebuilds.
    commit_rebuilt(&mut rt, |s| s.tick += 1);
    assert!(rt.state.take_built().is_empty());
}

#[test]
fn row_version_isolates_sibling_tables_and_skips_absent_opt_state() {
    struct DualApp {
        t1: TableState,
        t2: TableState,
        rev1: u64,
        rev2: u64,
        b1: StdCell<usize>,
        b2: StdCell<usize>,
        opt_calls: StdCell<usize>,
    }

    fn dual_view(s: &DualApp, _: &mut Cx<DualApp>) -> El {
        let k = Kit::neutral(false);
        let first = Table::new(
            |s: &DualApp| &s.t1,
            |s: &mut DualApp| &mut s.t1,
            |_| 2,
            |_, i| Cow::Owned(format!("r{i}")),
        )
        .column(TableColumn::new("c", "C"))
        .cell(|s: &DualApp, i, _| {
            s.b1.set(s.b1.get() + 1);
            Cell::text(format!("first-{i}-{}", s.rev1))
        })
        .row_version(|s: &DualApp, i| if i == 0 { s.rev1 } else { 0 })
        .build(s, &k)
        .h(120.0);

        let second = Table::new(
            |s: &DualApp| &s.t2,
            |s: &mut DualApp| &mut s.t2,
            |_| 2,
            |_, i| Cow::Owned(format!("r{i}")),
        )
        .column(TableColumn::new("c", "C"))
        .cell(|s: &DualApp, i, _| {
            s.b2.set(s.b2.get() + 1);
            Cell::text(format!("second-{i}-{}", s.rev2))
        })
        .row_version(|s: &DualApp, i| if i == 0 { s.rev2 } else { 0 })
        .build(s, &k)
        .h(120.0);

        let absent = Table::new_opt(
            |_: &DualApp| None,
            |_: &mut DualApp| None,
            |_: &DualApp| panic!("len must not run when state is absent"),
            |_: &DualApp, _| -> Cow<'_, str> { panic!("row_id must not run when state is absent") },
        )
        .key("absent")
        .column(TableColumn::new("c", "C"))
        .row_version(|s: &DualApp, _| {
            s.opt_calls.set(s.opt_calls.get() + 1);
            0u64
        })
        .build(s, &k)
        .h(60.0);

        col().size(W, H).child(first).child(second).child(absent)
    }

    let app = DualApp {
        t1: TableState::new().key("t1"),
        t2: TableState::new().key("t2"),
        rev1: 0,
        rev2: 0,
        b1: StdCell::new(0),
        b2: StdCell::new(0),
        opt_calls: StdCell::new(0),
    };
    let mut rt = Runtime::new(app, dual_view, (W, H), Env::new(false, 1.0));
    settle(&mut rt, 4);
    assert!(has_text(&rt, "first-0-0"));
    assert!(has_text(&rt, "second-0-0"));
    assert_eq!(rt.state.opt_calls.get(), 0);
    rt.state.b1.set(0);
    rt.state.b2.set(0);

    commit_rebuilt(&mut rt, |s| s.rev1 = 1);
    assert_eq!(rt.state.b1.get(), 1);
    assert_eq!(rt.state.b2.get(), 0);
    assert!(has_text(&rt, "first-0-1"));
    assert!(has_text(&rt, "second-0-0"));
    assert_eq!(rt.state.opt_calls.get(), 0);
}

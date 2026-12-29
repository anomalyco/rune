//! Unit and headless runtime tests for clearing `TableState` selection, cursor, and range anchor
//! without losing column widths, order, visibility, sort, or scroll state.

use std::borrow::Cow;

use rune::runtime::ElementInfo;
use rune::{Align, Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime, col};

use super::{Cell, SortDir, Table, TableColumn, TableState};
use crate::Kit;

const W: f32 = 520.0;
const H: f32 = 240.0;

struct App {
    rows: Vec<String>,
    table: TableState,
    selected: Vec<String>,
    opened: Vec<String>,
    reset_on_select: bool,
}

impl App {
    fn new(n: usize, multi: bool) -> Self {
        Self {
            rows: (0..n).map(|i| format!("f{i}")).collect(),
            table: TableState::new().multi_select(multi),
            selected: Vec::new(),
            opened: Vec::new(),
            reset_on_select: false,
        }
    }
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    col().size(W, H).child(
        Table::new(
            |s: &App| &s.table,
            |s: &mut App| &mut s.table,
            |s: &App| s.rows.len(),
            |s: &App, i| Cow::Borrowed(s.rows[i].as_str()),
        )
        .name("Files")
        .column(TableColumn::new("name", "Name").flex(1.0).min(100.0).sortable())
        .column(
            TableColumn::new("size", "Size")
                .width(100.0)
                .min(60.0)
                .max(220.0)
                .align(Align::End)
                .sortable(),
        )
        .column(TableColumn::new("kind", "Kind").width(80.0))
        .cell(|s: &App, i, col| match col {
            "name" => Cell::text(&s.rows[i]),
            "size" => Cell::text(format!("{i}")).mono(),
            _ => Cell::text("rs").muted(),
        })
        .on_select(|s: &mut App, id, _| {
            s.selected.push(id.to_owned());
            if s.reset_on_select {
                s.table.reset_selection();
            }
        })
        .on_open(|s: &mut App, id, _| s.opened.push(id.to_owned()))
        .build(s, &k)
        .h(H),
    )
}

fn runtime(app: App) -> Runtime<App> {
    let mut rt = Runtime::new(app, view, (W, H), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn find_el(rt: &Runtime<App>, pred: impl Fn(&ElementInfo) -> bool) -> ElementInfo {
    rt.elements().into_iter().find(pred).expect("expected matching element")
}

fn header_rect(rt: &Runtime<App>, id: &str) -> [f32; 4] {
    find_el(rt, |e| e.role == "columnheader" && e.key.as_deref() == Some(id)).rect
}

fn press(rt: &mut Runtime<App>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn click_row(rt: &mut Runtime<App>, key: &str, mods: Mods) {
    let r = find_el(rt, |e| !e.exiting && e.role == "row" && e.key.as_deref() == Some(key)).rect;
    let (x, y) = (r[0] + 24.0, r[1] + r[3] * 0.5);
    rt.physical_input(PhysicalInput::Modifiers(mods));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(0.0);
}

fn find_grid(v: &rune::rune_json::Value) -> Option<&rune::rune_json::Value> {
    if v["role"] == "grid" {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(find_grid)
}

fn has_row_outline(rt: &Runtime<App>, key: &str) -> bool {
    let r = find_el(rt, |e| !e.exiting && e.role == "row" && e.key.as_deref() == Some(key)).rect;
    let nodes = rt.spatial_nodes();
    rt.instances.iter().any(|i| {
        let off = nodes.get(usize::from(i.spatial_id())).map_or([0.0; 2], |n| n.offset);
        i.kind() == Some(rune::render::Kind::Rect)
            && (i.params[0] - 1.0).abs() < 0.01
            && i.fill == [0.0; 4]
            && i.border[3] > 0.0
            && (i.rect[0] + off[0] - r[0]).abs() < 0.5
            && (i.rect[1] + off[1] - r[1]).abs() < 0.5
            && (i.rect[2] - r[2]).abs() < 0.5
            && (i.rect[3] - r[3]).abs() < 0.5
    })
}

#[test]
fn reset_selection_clears_cursor_a11y_and_outline_while_preserving_columns_and_scroll() {
    let mut app = App::new(40, true);
    app.table.set_column_width("size", 150.0);
    app.table.set_sort("size", SortDir::Descending);
    app.table.set_column_order(["size", "name", "kind"]);
    app.table.hide_column("kind");
    app.table.select("f5");

    let mut rt = runtime(app);
    rt.update(|_, tx| tx.scroll_to_instant("table/viewport", 0.0, 112.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let size_before = header_rect(&rt, "size");
    let name_before = header_rect(&rt, "name");
    let scroll_before = rt.scroll_offset_f64("table/viewport").expect("viewport scroll");
    assert!(scroll_before.1 > 100.0);
    assert_eq!(rt.state.table.cursor(), Some("f5"));
    assert_eq!(rt.state.table.anchor(), Some("f5"));
    assert!(has_row_outline(&rt, "f5"));
    assert_eq!(find_grid(&rt.accessibility_json()).expect("grid")["activeDescendant"], "f5");

    rt.update(|s, _| s.table.reset_selection());
    rt.frame(0.0);

    assert_eq!(rt.state.table.selected_len(), 0);
    assert_eq!(rt.state.table.cursor(), None);
    assert_eq!(rt.state.table.anchor(), None);
    assert!(!has_row_outline(&rt, "f5"));
    assert!(find_grid(&rt.accessibility_json()).expect("grid").get("activeDescendant").is_none());

    assert_eq!(rt.state.table.column_width("size"), Some(150.0));
    assert_eq!(rt.state.table.sort(), Some(("size", SortDir::Descending)));
    assert_eq!(rt.state.table.column_order(), ["size", "name", "kind"]);
    assert!(rt.state.table.is_column_hidden("kind"));
    assert_eq!(header_rect(&rt, "size"), size_before);
    assert_eq!(header_rect(&rt, "name"), name_before);
    assert_eq!(rt.scroll_offset_f64("table/viewport"), Some(scroll_before));
}

#[test]
fn home_enter_and_shift_click_after_reset_selection() {
    let mut rt = runtime(App::new(10, true));
    click_row(&mut rt, "f1", Mods::default());
    assert_eq!(rt.state.table.cursor(), Some("f1"));
    assert_eq!(rt.state.table.anchor(), Some("f1"));

    rt.update(|s, tx| {
        s.table.reset_selection();
        s.selected.clear();
        s.opened.clear();
        tx.focus("table", false);
    });
    rt.frame(0.0);

    // Enter with no cursor does not fire on_open.
    press(&mut rt, Key::Enter);
    assert!(rt.state.opened.is_empty());

    // Home selects f0 and fires on_select once; repeated Home/Up do not duplicate.
    press(&mut rt, Key::Home);
    assert_eq!(rt.state.table.cursor(), Some("f0"));
    assert!(rt.state.table.is_selected("f0"));
    assert_eq!(rt.state.selected, ["f0"]);

    press(&mut rt, Key::Home);
    press(&mut rt, Key::Up);
    assert_eq!(rt.state.selected, ["f0"]);

    // Shift-click after reset_selection starts a fresh 1-row selection rather than extending from f0.
    rt.update(|s, _| s.table.reset_selection());
    rt.frame(0.0);
    click_row(&mut rt, "f4", Mods { shift: true, ..Mods::default() });
    assert_eq!(rt.state.table.selected_len(), 1);
    assert!(rt.state.table.is_selected("f4"));
    assert_eq!(rt.state.table.cursor(), Some("f4"));
    assert_eq!(rt.state.table.anchor(), Some("f4"));
}

#[test]
fn clear_selection_retains_cursor_and_home_reselects_firing_on_select() {
    let mut app = App::new(8, true);
    app.table.select("f0");
    let mut rt = runtime(app);

    rt.update(|s, tx| {
        s.table.clear_selection();
        tx.focus("table", false);
    });
    rt.frame(0.0);

    assert_eq!(rt.state.table.selected_len(), 0);
    assert_eq!(rt.state.table.cursor(), Some("f0"));
    assert_eq!(rt.state.table.anchor(), Some("f0"));
    assert!(has_row_outline(&rt, "f0"));
    assert_eq!(find_grid(&rt.accessibility_json()).expect("grid")["activeDescendant"], "f0");

    press(&mut rt, Key::Home);
    assert!(rt.state.table.is_selected("f0"));
    assert_eq!(rt.state.selected, ["f0"]);

    press(&mut rt, Key::Home);
    press(&mut rt, Key::Up);
    assert_eq!(rt.state.selected, ["f0"]);
}

#[test]
fn clear_cursor_and_clear_anchor_act_independently() {
    let mut st = TableState::new().multi_select(true);
    st.select("f2");
    st.clear_cursor();
    assert_eq!(st.cursor(), None);
    assert_eq!(st.anchor(), Some("f2"));
    assert!(st.is_selected("f2"));

    let mut app = App::new(6, true);
    app.table.select("f1");
    let mut rt = runtime(app);
    rt.update(|s, _| s.table.clear_anchor());
    rt.frame(0.0);

    assert_eq!(rt.state.table.cursor(), Some("f1"));
    assert_eq!(rt.state.table.anchor(), None);
    assert!(rt.state.table.is_selected("f1"));

    click_row(&mut rt, "f4", Mods { shift: true, ..Mods::default() });
    assert_eq!(rt.state.table.selected_len(), 1);
    assert!(rt.state.table.is_selected("f4"));
    assert_eq!(rt.state.table.anchor(), Some("f4"));
}

#[test]
fn reset_selection_inside_on_select_survives_mem_take() {
    let mut app = App::new(6, true);
    app.reset_on_select = true;
    let mut rt = runtime(app);

    click_row(&mut rt, "f2", Mods::default());
    assert_eq!(rt.state.selected, ["f2"]);
    assert_eq!(rt.state.table.selected_len(), 0);
    assert_eq!(rt.state.table.cursor(), None);
    assert_eq!(rt.state.table.anchor(), None);

    rt.update(|_, tx| tx.focus("table", false));
    rt.frame(0.0);
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.selected, ["f2", "f0"]);
    assert_eq!(rt.state.table.selected_len(), 0);
    assert_eq!(rt.state.table.cursor(), None);
    assert_eq!(rt.state.table.anchor(), None);
}

#[test]
fn escape_with_orphaned_cursor_clears_stale_cursor_and_anchor() {
    let mut rt = runtime(App::new(6, true));
    click_row(&mut rt, "f0", Mods::default());
    click_row(&mut rt, "f3", Mods { shift: true, ..Mods::default() });
    assert_eq!(rt.state.table.selected_len(), 4);
    assert_eq!(rt.state.table.cursor(), Some("f3"));
    assert_eq!(rt.state.table.anchor(), Some("f0"));

    rt.update(|s, tx| {
        s.rows.retain(|id| id != "f3");
        tx.focus("table", false);
    });
    rt.frame(0.0);

    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.table.selected_len(), 0);
    assert_eq!(rt.state.table.cursor(), None);
    assert_eq!(rt.state.table.anchor(), None);
    assert!(find_grid(&rt.accessibility_json()).expect("grid").get("activeDescendant").is_none());
}

#[test]
fn escape_when_sole_selected_row_removed_clears_stale_selection_cursor_and_anchor() {
    let mut rt = runtime(App::new(5, false));
    click_row(&mut rt, "f2", Mods::default());
    rt.update(|_, tx| tx.focus("table", false));
    rt.frame(0.0);

    // Live single-selected row is preserved on Escape.
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.table.selected_len(), 1);
    assert_eq!(rt.state.table.cursor(), Some("f2"));
    assert_eq!(rt.state.table.anchor(), Some("f2"));

    // Once that sole selected row is removed, Escape purges the orphaned cursor and anchor.
    rt.update(|s, tx| {
        s.rows.retain(|id| id != "f2");
        tx.focus("table", false);
    });
    rt.frame(0.0);

    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.table.selected_len(), 0);
    assert_eq!(rt.state.table.cursor(), None);
    assert_eq!(rt.state.table.anchor(), None);
    assert!(find_grid(&rt.accessibility_json()).expect("grid").get("activeDescendant").is_none());
}

#[test]
fn escape_when_table_emptied_clears_stale_selection_cursor_and_anchor() {
    let mut rt = runtime(App::new(4, false));
    click_row(&mut rt, "f1", Mods::default());
    assert_eq!(rt.state.table.cursor(), Some("f1"));
    assert_eq!(rt.state.table.anchor(), Some("f1"));

    rt.update(|s, tx| {
        s.rows.clear();
        tx.focus("table", false);
    });
    rt.frame(0.0);

    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.table.selected_len(), 0);
    assert_eq!(rt.state.table.cursor(), None);
    assert_eq!(rt.state.table.anchor(), None);
    assert!(find_grid(&rt.accessibility_json()).expect("grid").get("activeDescendant").is_none());
}

#[test]
fn non_finite_column_width_and_viewport_reports_settle_as_live_only() {
    let mut rt = Runtime::new(
        TableState::new(),
        |_: &TableState, _| col(),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);

    // First report inserts normalized 0.0; subsequent NaN/Inf/non-positive reports stay live_only.
    let mut commits = rt.stats.commits;
    rt.update(|st, tx| st.report_column_width("name", f32::NAN, false, tx));
    rt.frame(0.0);
    assert_eq!(rt.state.laid_out.get("name"), Some(&0.0));
    assert_eq!(rt.stats.commits, commits + 1);
    commits = rt.stats.commits;

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -12.0, -0.0, 0.0] {
        rt.update(|st, tx| st.report_column_width("name", bad, false, tx));
        rt.frame(0.0);
        assert_eq!(rt.state.laid_out.get("name"), Some(&0.0));
        assert_eq!(rt.stats.commits, commits, "repeated {bad} width must settle as live_only");
    }

    rt.update(|st, tx| st.report_column_width("name", 120.0, false, tx));
    rt.frame(0.0);
    assert_eq!(rt.state.laid_out.get("name"), Some(&120.0));
    assert_eq!(rt.stats.commits, commits + 1);
    commits = rt.stats.commits;

    rt.update(|st, tx| st.report_column_width("name", f32::NAN, false, tx));
    rt.frame(0.0);
    assert_eq!(rt.state.laid_out.get("name"), Some(&0.0));
    assert_eq!(rt.stats.commits, commits + 1);
    commits = rt.stats.commits;

    rt.update(|st, tx| st.report_column_width("name", f32::NAN, false, tx));
    rt.frame(0.0);
    assert_eq!(rt.stats.commits, commits, "second NaN column width must not trigger redraw");

    // Viewport defaults are (0.0, 28.0); non-finite/non-positive reports normalize and stay live_only.
    for (x, w, h, rh) in [
        (f32::NAN, f32::INFINITY, f32::NAN, f32::NAN),
        (f32::NEG_INFINITY, -4.0, f32::INFINITY, f32::NEG_INFINITY),
        (0.0, 100.0, -5.0, 0.0),
    ] {
        rt.update(|st, tx| st.update_viewport(x, w, h, rh, tx));
        rt.frame(0.0);
        assert_eq!((rt.state.viewport, rt.state.row_height), (0.0, 28.0));
        assert_eq!(rt.stats.commits, commits, "normalized default viewport must stay live_only");
    }

    rt.update(|st, tx| st.update_viewport(0.0, 100.0, 240.0, 32.0, tx));
    rt.frame(0.0);
    assert_eq!((rt.state.viewport, rt.state.row_height), (240.0, 32.0));
    assert_eq!(rt.stats.commits, commits + 1);
    commits = rt.stats.commits;

    rt.update(|st, tx| st.update_viewport(0.0, 100.0, f32::NAN, f32::NAN, tx));
    rt.frame(0.0);
    assert_eq!((rt.state.viewport, rt.state.row_height), (0.0, 28.0));
    assert_eq!(rt.stats.commits, commits + 1);
    commits = rt.stats.commits;

    rt.update(|st, tx| st.update_viewport(0.0, 100.0, f32::NAN, f32::NAN, tx));
    rt.frame(0.0);
    assert_eq!(rt.stats.commits, commits, "repeated NaN viewport must not trigger redraw");
}

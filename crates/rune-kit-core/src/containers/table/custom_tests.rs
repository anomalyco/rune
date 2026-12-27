//! Deterministic unit and headless runtime tests for custom column headers
//! ([`Table::header_cell`], [`Table::header_el`]) and variable/auto per-row heights
//! ([`Table::virtual_row_heights`], [`Table::virtual_row_heights_version`],
//! [`Table::auto_row_height`]).

use std::borrow::Cow;
use std::cell::{Cell as StdCell, RefCell};
use std::collections::HashSet;

use rune::runtime::ElementInfo;
use rune::{Align, Cx, El, Env, Runtime, col, el, text};

use super::render::{RowHeight, resolve_row_height};
use super::{Cell, SortDir, Table, TableColumn, TableState, TableStyle};
use crate::{Kit, Select};

fn step<S: 'static>(rt: &mut Runtime<S>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn find_all<S: 'static>(rt: &Runtime<S>, pred: impl Fn(&ElementInfo) -> bool) -> Vec<ElementInfo> {
    rt.elements().into_iter().filter(pred).collect()
}

fn find_one<S: 'static>(rt: &Runtime<S>, pred: impl Fn(&ElementInfo) -> bool) -> ElementInfo {
    find_all(rt, pred).into_iter().next().expect("expected matching element")
}

fn a11y_find<'a>(node: &'a rune::rune_json::Value, pred: &dyn Fn(&rune::rune_json::Value) -> bool) -> Option<&'a rune::rune_json::Value> {
    if pred(node) {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|child| a11y_find(child, pred))
}

#[test]
fn resolve_row_height_covers_default_fixed_auto_and_non_finite() {
    assert_eq!(resolve_row_height(None, false, 28.0), RowHeight::Fixed(28.0));
    assert_eq!(resolve_row_height(None, true, 28.0), RowHeight::Auto { min: 28.0 });
    assert_eq!(resolve_row_height(Some(Some(48.0)), false, 28.0), RowHeight::Fixed(48.0));
    assert_eq!(resolve_row_height(Some(Some(18.0)), false, 28.0), RowHeight::Fixed(18.0));
    assert_eq!(resolve_row_height(Some(Some(-12.0)), false, 28.0), RowHeight::Fixed(0.0));
    assert_eq!(resolve_row_height(Some(None), false, 28.0), RowHeight::Auto { min: 28.0 });
    assert_eq!(resolve_row_height(Some(Some(f32::NAN)), false, 28.0), RowHeight::Auto { min: 28.0 });
    assert_eq!(resolve_row_height(Some(Some(f32::INFINITY)), false, 28.0), RowHeight::Auto { min: 28.0 });
    assert_eq!(resolve_row_height(Some(Some(f32::NEG_INFINITY)), false, 28.0), RowHeight::Auto { min: 28.0 });
    assert_eq!(resolve_row_height(Some(Some(40.0)), true, 28.0), RowHeight::Auto { min: 40.0 });
    assert_eq!(resolve_row_height(Some(None), true, 28.0), RowHeight::Auto { min: 28.0 });
}

struct HeaderApp {
    rows: Vec<String>,
    table: TableState,
    clicks: Vec<String>,
    menus: Vec<String>,
    seen_header_cols: RefCell<Vec<String>>,
    select_open: bool,
    mapped: String,
    use_header_el: bool,
    standalone_header: bool,
}

impl HeaderApp {
    fn new() -> Self {
        Self {
            rows: vec!["r0".into(), "r1".into()],
            table: TableState::new(),
            clicks: Vec::new(),
            menus: Vec::new(),
            seen_header_cols: RefCell::new(Vec::new()),
            select_open: false,
            mapped: "Latitude".into(),
            use_header_el: false,
            standalone_header: false,
        }
    }
}

fn header_view(s: &HeaderApp, _: &mut Cx<HeaderApp>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let style = TableStyle { header_height: 36.0, ..TableStyle::from_kit(&k) };
    let mut t = Table::new(
        |s: &HeaderApp| &s.table,
        |s: &mut HeaderApp| &mut s.table,
        |s: &HeaderApp| s.rows.len(),
        |s: &HeaderApp, i| Cow::Borrowed(s.rows[i].as_str()),
    )
    .style(style)
    .column(TableColumn::new("c0", "Column 0").width(150.0))
    .column(TableColumn::new("c1", "Column 1").width(140.0).sortable())
    .column(TableColumn::new("c2", "Column 2").width(150.0).align(Align::End).sortable())
    .header_cell(|s: &HeaderApp, col, k| {
        s.seen_header_cols.borrow_mut().push(col.to_owned());
        match col {
            "c0" => Some(
                el().key("c0-btn")
                    .role("button")
                    .label("Map c0")
                    .size(64.0, 22.0)
                    .child(text("Map c0"))
                    .on_press(|s: &mut HeaderApp| s.clicks.push("c0".into())),
            ),
            "c2" => Some(
                Select::new("c2-map", &["Latitude", "Longitude"])
                    .label("Map Column 2")
                    .current(Some(&s.mapped))
                    .open(s.select_open)
                    .on_toggle(|s: &mut HeaderApp| s.select_open = !s.select_open)
                    .on_choose(|s: &mut HeaderApp, v, _| {
                        s.mapped = v.to_owned();
                        s.select_open = false;
                    })
                    .build_trigger(k)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            ),
            _ => None,
        }
    })
    .cell(|s: &HeaderApp, i, col| Cell::text(format!("{}:{col}", s.rows[i])))
    .on_header_secondary_press(|s: &mut HeaderApp, col, _, _| s.menus.push(col.to_owned()));

    if s.use_header_el {
        t = t
            .header_el("c0", text("Replaced").key("old-el"))
            .header_el(
                "c0",
                el().key("c0-override")
                    .role("button")
                    .label("Override c0")
                    .size(72.0, 22.0)
                    .on_press(|s: &mut HeaderApp| s.clicks.push("override".into())),
            );
    }

    Select::new("c2-map", &["Latitude", "Longitude"])
        .current(Some(&s.mapped))
        .open(s.select_open)
        .on_toggle(|s: &mut HeaderApp| s.select_open = !s.select_open)
        .on_choose(|s: &mut HeaderApp, v, _| {
            s.mapped = v.to_owned();
            s.select_open = false;
        })
        .build_overlay(&k, &mut layer);

    let body = if s.standalone_header { t.header(s, &k) } else { t.build(s, &k).h(200.0) };
    col().size(480.0, 200.0).child(body).children(layer)
}

#[test]
fn header_cell_renders_custom_and_falls_back_to_default_preserving_a11y_and_chrome() {
    let mut rt = Runtime::new(HeaderApp::new(), header_view, (480.0, 200.0), Env::new(true, 1.0));
    step(&mut rt, 2);

    // Custom header omits .a11y_hidden(); default header keeps its title hidden under columnheader.
    let a11y = rt.accessibility_json();
    let c0_hdr = a11y_find(&a11y, &|n| n["role"] == "column-header" && n["key"] == "c0")
        .expect("c0 columnheader in a11y tree");
    assert_eq!(c0_hdr["name"], "Column 0");
    assert!(
        a11y_find(c0_hdr, &|n| n["key"] == "c0-btn" && n["role"] == "button").is_some(),
        "custom header control must remain accessible"
    );
    assert!(
        a11y_find(c0_hdr, &|n| n["key"] == "resize" && n["name"] == "Resize Column 0").is_some(),
        "resize handle must remain on custom header"
    );

    let c1_hdr = a11y_find(&a11y, &|n| n["role"] == "column-header" && n["key"] == "c1")
        .expect("c1 columnheader in a11y tree");
    assert_eq!(c1_hdr["name"], "Column 1");
    assert!(
        a11y_find(c1_hdr, &|n| n["key"] == "title").is_none(),
        "default header title fallback stays a11y_hidden"
    );

    // Clicking the custom button invokes its own press handler.
    let btn = find_one(&rt, |e| e.key.as_deref() == Some("c0-btn"));
    rt.pointer_down(btn.rect[0] + 10.0, btn.rect[1] + 10.0);
    rt.pointer_up(btn.rect[0] + 10.0, btn.rect[1] + 10.0);
    rt.frame(0.0);
    assert_eq!(rt.state.clicks, vec!["c0"]);

    // Secondary press on custom header still invokes on_header_secondary_press.
    let c0_el = find_one(&rt, |e| e.role == "columnheader" && e.key.as_deref() == Some("c0"));
    rt.secondary_down(c0_el.rect[0] + 120.0, c0_el.rect[1] + 18.0);
    rt.secondary_up(c0_el.rect[0] + 120.0, c0_el.rect[1] + 18.0);
    rt.frame(0.0);
    assert_eq!(rt.state.menus, vec!["c0"]);

    // Non-sortable custom column omits sort chevron even if sort is set programmatically.
    rt.update(|s, _| s.table.set_sort("c0", SortDir::Ascending));
    rt.frame(0.0);
    assert!(
        find_all(&rt, |e| e.path.contains("/header/c0/") && e.key.as_deref() == Some("sort")).is_empty(),
        "non-sortable custom header must not draw a sort chevron"
    );

    // Default fallback sortable column retains its sort chevron.
    rt.update(|s, _| s.table.set_sort("c1", SortDir::Ascending));
    rt.frame(0.0);
    assert_eq!(
        find_all(&rt, |e| e.path.contains("/header/c1/") && e.key.as_deref() == Some("sort")).len(),
        1,
        "default fallback sortable header must draw its sort chevron"
    );

    // Sortable custom column keeps the sort chevron (and keeps the icon hidden from a11y).
    rt.update(|s, _| s.table.set_sort("c2", SortDir::Descending));
    rt.frame(0.0);
    assert_eq!(
        find_all(&rt, |e| e.path.contains("/header/c2/") && e.key.as_deref() == Some("sort")).len(),
        1,
        "sortable custom header must retain its sort chevron"
    );
    let a11y_sorted = rt.accessibility_json();
    let c2_hdr = a11y_find(&a11y_sorted, &|n| n["role"] == "column-header" && n["key"] == "c2")
        .expect("c2 columnheader");
    assert_eq!(c2_hdr["sort"], "descending");
    assert!(a11y_find(c2_hdr, &|n| n["key"] == "sort").is_none(), "decorative sort icon stays a11y_hidden");
    assert!(
        a11y_find(c2_hdr, &|n| n["key"] == "c2-map-trigger").is_some(),
        "Select trigger inside header_cell stays accessible"
    );
}

#[test]
fn header_el_overrides_header_cell_and_works_in_standalone_header() {
    let mut app = HeaderApp::new();
    app.use_header_el = true;
    app.standalone_header = true;
    let mut rt = Runtime::new(app, header_view, (480.0, 200.0), Env::new(true, 1.0));
    step(&mut rt, 1);

    assert!(find_all(&rt, |e| e.key.as_deref() == Some("old-el")).is_empty(), "later header_el replaces earlier");
    assert!(find_all(&rt, |e| e.key.as_deref() == Some("c0-btn")).is_empty(), "header_el overrides header_cell");
    let ov = find_one(&rt, |e| e.key.as_deref() == Some("c0-override"));
    rt.pointer_down(ov.rect[0] + 8.0, ov.rect[1] + 8.0);
    rt.pointer_up(ov.rect[0] + 8.0, ov.rect[1] + 8.0);
    rt.frame(0.0);
    assert_eq!(rt.state.clicks, vec!["override"]);
    assert!(
        !rt.state.seen_header_cols.borrow().iter().any(|c| c == "c0"),
        "header_cell must not run for a column overridden by header_el"
    );
    assert!(
        rt.state.seen_header_cols.borrow().iter().any(|c| c == "c2"),
        "header_cell still runs for other columns in standalone Table::header"
    );
}

struct LazyColApp {
    table: TableState,
    called: RefCell<HashSet<String>>,
}

fn lazy_col_view(s: &LazyColApp, _: &mut Cx<LazyColApp>) -> El {
    let k = Kit::neutral(true);
    let mut t = Table::new(
        |s: &LazyColApp| &s.table,
        |s: &mut LazyColApp| &mut s.table,
        |_| 2,
        |_, i| Cow::Owned(format!("r{i}")),
    )
    .scroll_wide(true)
    .virtual_columns(true);
    for c in 0..30 {
        t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(100.0));
    }
    col().size(300.0, 160.0).child(
        t.header_cell(|s: &LazyColApp, col, _| {
            s.called.borrow_mut().insert(col.to_owned());
            Some(text(col.to_owned()).key(format!("hdr-{col}")))
        })
        .cell(|_, i, col| Cell::text(format!("{i}:{col}")))
        .build(s, &k)
        .h(160.0),
    )
}

#[test]
fn header_cell_is_lazy_under_virtual_columns_and_skips_hidden_columns() {
    let mut table = TableState::new();
    table.hide_column("c0");
    let app = LazyColApp { table, called: RefCell::new(HashSet::new()) };
    let mut rt = Runtime::new(app, lazy_col_view, (300.0, 160.0), Env::new(true, 1.0));
    step(&mut rt, 2);
    rt.update(|s, _| s.called.borrow_mut().clear());
    rt.frame(0.0);

    let called = rt.state.called.borrow();
    assert!(!called.contains("c0"), "hidden column must not invoke header_cell");
    assert!(called.contains("c1"), "visible column must invoke header_cell");
    assert!(!called.contains("c29"), "far-offscreen column must not invoke header_cell");
    assert!(called.len() < 15, "expected virtualized header subset, got {} calls", called.len());
}

struct RowHeightApp {
    ids: Vec<String>,
    heights: Vec<Option<f32>>,
    content_heights: Vec<f32>,
    table: TableState,
    use_heights: bool,
    version: Option<u64>,
    auto_height: bool,
    height_calls: StdCell<usize>,
    tick: u64,
}

impl RowHeightApp {
    fn new(n: usize) -> Self {
        Self {
            ids: (0..n).map(|i| format!("r{i}")).collect(),
            heights: vec![None; n],
            content_heights: vec![16.0; n],
            table: TableState::new(),
            use_heights: false,
            version: None,
            auto_height: false,
            height_calls: StdCell::new(0),
            tick: 0,
        }
    }
}

fn row_height_view(s: &RowHeightApp, _: &mut Cx<RowHeightApp>) -> El {
    let k = Kit::neutral(true);
    let _tick = s.tick;
    let mut t = Table::new(
        |s: &RowHeightApp| &s.table,
        |s: &mut RowHeightApp| &mut s.table,
        |s: &RowHeightApp| s.ids.len(),
        |s: &RowHeightApp, i| Cow::Borrowed(s.ids[i].as_str()),
    )
    .column(TableColumn::new("id", "ID").width(80.0))
    .column(TableColumn::new("body", "Body").flex(1.0))
    .virtual_overscan(0.5, 0.25)
    .auto_row_height(s.auto_height)
    .cell(|s: &RowHeightApp, i, col| match col {
        "id" => Cell::text(&s.ids[i]),
        _ => Cell::el(el().key(format!("box-{i}")).size(120.0, s.content_heights[i])),
    });
    if s.use_heights {
        t = t.virtual_row_heights(|s: &RowHeightApp, i| {
            s.height_calls.set(s.height_calls.get() + 1);
            s.heights[i]
        });
    }
    if let Some(v) = s.version {
        t = t.virtual_row_heights_version(v);
    }
    col().size(360.0, 200.0).child(t.build(s, &k).h(200.0))
}

#[test]
fn default_uniform_row_height_is_unchanged() {
    let mut app = RowHeightApp::new(10);
    app.content_heights[1] = 80.0;
    let mut rt = Runtime::new(app, row_height_view, (360.0, 200.0), Env::new(true, 1.0));
    step(&mut rt, 2);

    let r0 = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r0"));
    let r1 = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r1"));
    let r2 = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r2"));
    assert_eq!(r0.rect[3], 28.0);
    assert_eq!(r1.rect[3], 28.0, "default fixed-height table keeps uniform style.row_height");
    assert_eq!(r1.rect[1], r0.rect[1] + 28.0);
    assert_eq!(r2.rect[1], r1.rect[1] + 28.0);
}

#[test]
fn virtual_row_heights_applies_variable_heights_and_syncs_scroll_extent() {
    let mut app = RowHeightApp::new(60);
    app.use_heights = true;
    let mut expected_total = 0.0f32;
    for i in 0..60 {
        let h = match i % 3 {
            0 => 24.0,
            1 => 44.0,
            _ => 68.0,
        };
        app.heights[i] = Some(h);
        expected_total += h;
    }
    let mut rt = Runtime::new(app, row_height_view, (360.0, 200.0), Env::new(true, 1.0));
    step(&mut rt, 2);

    let r0 = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r0"));
    let r1 = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r1"));
    let r2 = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r2"));
    assert!((r0.rect[3] - 24.0).abs() < 0.5);
    assert!((r1.rect[3] - 44.0).abs() < 0.5);
    assert!((r2.rect[3] - 68.0).abs() < 0.5);
    assert!((r1.rect[1] - (r0.rect[1] + 24.0)).abs() < 0.5);
    assert!((r2.rect[1] - (r1.rect[1] + 44.0)).abs() < 0.5);

    // Offscreen row 50 is not mounted yet, yet total `rows` extent equals the exact sum.
    assert!(find_all(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r50")).is_empty());
    let rows_box = find_one(&rt, |e| e.key.as_deref() == Some("rows"));
    assert!(
        (rows_box.rect[3] - expected_total).abs() < 1.0,
        "expected total height {expected_total}, got {}",
        rows_box.rect[3]
    );

    // Reveal row 50 via TableState::reveal: mounts at exact height inside the viewport.
    rt.update(|s, tx| s.table.reveal("r50", tx));
    step(&mut rt, 4);
    let r50 = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r50"));
    let vp = find_one(&rt, |e| e.key.as_deref() == Some("viewport"));
    assert!((r50.rect[3] - 68.0).abs() < 0.5);
    assert!(
        r50.rect[1] >= vp.rect[1] - 1.0 && r50.rect[1] + r50.rect[3] <= vp.rect[1] + vp.rect[3] + 1.0,
        "revealed r50 {:?} must lie inside viewport {:?}",
        r50.rect,
        vp.rect
    );
}

#[test]
fn version_skips_offscreen_row_key_rescan_until_bumped() {
    struct App {
        ids: Vec<String>,
        table: TableState,
        version: u64,
        key_calls: StdCell<usize>,
        tick: u64,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let _tick = s.tick;
        let t = Table::new(
            |s: &App| &s.table,
            |s: &mut App| &mut s.table,
            |s: &App| s.ids.len(),
            |s: &App, i| {
                s.key_calls.set(s.key_calls.get() + 1);
                Cow::Borrowed(s.ids[i].as_str())
            },
        )
        .version(s.version)
        .column(TableColumn::new("id", "ID").flex(1.0))
        .virtual_overscan(0.5, 0.25)
        .cell(|s: &App, i, _| Cell::text(&s.ids[i]));
        col().size(360.0, 200.0).child(t.build(s, &k).h(200.0))
    }
    let app = App {
        ids: (0..200).map(|i| format!("r{i}")).collect(),
        table: TableState::new(),
        version: 1,
        key_calls: StdCell::new(0),
        tick: 0,
    };
    let mut rt = Runtime::new(app, view, (360.0, 200.0), Env::new(true, 1.0));
    step(&mut rt, 2);

    rt.state.key_calls.set(0);
    rt.update(|s, _| s.tick += 1);
    step(&mut rt, 1);
    let steady_calls = rt.state.key_calls.get();
    assert!(steady_calls < 40, "unchanged Table::version must skip full 200-row key scan (got {steady_calls})");

    rt.state.key_calls.set(0);
    rt.update(|s, _| {
        s.ids.swap(0, 1);
        s.version = 2;
    });
    step(&mut rt, 2);
    assert!(rt.state.key_calls.get() >= 200, "bumping Table::version must rescan all 200 row keys");
}

#[test]
fn virtual_row_heights_version_skips_offscreen_rescan_until_bumped() {
    let mut app = RowHeightApp::new(200);
    app.use_heights = true;
    app.version = Some(1);
    for i in 0..200 {
        app.heights[i] = Some(if i % 2 == 0 { 30.0 } else { 50.0 });
    }
    let mut rt = Runtime::new(app, row_height_view, (360.0, 200.0), Env::new(true, 1.0));
    step(&mut rt, 2);

    // Unrelated view rebuild with unchanged version must skip scanning all 200 offscreen rows.
    rt.state.height_calls.set(0);
    rt.update(|s, _| s.tick += 1);
    step(&mut rt, 1);
    let steady_calls = rt.state.height_calls.get();
    assert!(
        steady_calls < 40,
        "unchanged virtual_row_heights_version must skip full 200-row scan (got {steady_calls})"
    );

    // Mutate all row heights and bump version: triggers full rescan and updates layout height.
    rt.state.height_calls.set(0);
    rt.update(|s, _| {
        s.heights.fill(Some(40.0));
        s.version = Some(2);
    });
    step(&mut rt, 2);
    assert!(
        rt.state.height_calls.get() >= 200,
        "bumping virtual_row_heights_version must rescan all 200 rows"
    );
    let rows_box = find_one(&rt, |e| e.key.as_deref() == Some("rows"));
    assert!((rows_box.rect[3] - 8000.0).abs() < 1.0, "got {}", rows_box.rect[3]);
    let r0 = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r0"));
    assert!((r0.rect[3] - 40.0).abs() < 0.5);
}

#[test]
fn virtual_row_heights_mixed_some_and_none_auto_measures_none_rows() {
    let mut app = RowHeightApp::new(4);
    app.use_heights = true;
    app.heights = vec![Some(52.0), None, None, Some(20.0)];
    app.content_heights = vec![12.0, 12.0, 76.0, 12.0];
    let mut rt = Runtime::new(app, row_height_view, (360.0, 300.0), Env::new(true, 1.0));
    step(&mut rt, 2);

    let h_of = |id: &str| find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some(id)).rect[3];
    assert!((h_of("r0") - 52.0).abs() < 0.5, "Some(52) fixes row to 52");
    assert!((h_of("r1") - 28.0).abs() < 0.5, "None with short content uses min_h(style.row_height)");
    assert!((h_of("r2") - 76.0).abs() < 0.5, "None with tall content grows to fit");
    assert!((h_of("r3") - 20.0).abs() < 0.5, "Some(20) honors height below style.row_height");

    // Enabling auto_row_height alongside Some(h) treats Some(h) as a min_h floor instead of clamping.
    rt.update(|s, _| {
        s.auto_height = true;
        s.content_heights[0] = 74.0;
        s.content_heights[3] = 10.0;
    });
    step(&mut rt, 2);
    let h_of2 = |id: &str| find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some(id)).rect[3];
    assert!((h_of2("r0") - 74.0).abs() < 0.5, "auto_row_height + Some(52) grows to 74");
    assert!((h_of2("r3") - 20.0).abs() < 0.5, "auto_row_height + Some(20) preserves 20 floor");
}

struct WrapApp {
    table: TableState,
    notes: Vec<String>,
}

fn wrap_view(s: &WrapApp, _: &mut Cx<WrapApp>) -> El {
    let k = Kit::neutral(true);
    col().size(400.0, 260.0).child(
        Table::new(
            |s: &WrapApp| &s.table,
            |s: &mut WrapApp| &mut s.table,
            |s: &WrapApp| s.notes.len(),
            |_, i| Cow::Owned(format!("w{i}")),
        )
        .scroll_wide(true)
        .frozen_columns(1)
        .auto_row_height(true)
        .column(TableColumn::new("id", "ID").width(60.0))
        .column(TableColumn::new("note", "Note").width(120.0).min(60.0).max(500.0))
        .cell(|s: &WrapApp, i, col| match col {
            "id" => Cell::text(format!("#{i}")),
            _ => Cell::el(text(&s.notes[i]).wrap().shrink().min_w(0.0)),
        })
        .build(s, &k)
        .h(260.0),
    )
}

#[test]
fn auto_row_height_measures_wrapped_content_reflows_on_resize_and_stretches_frozen_cells() {
    let app = WrapApp {
        table: TableState::new(),
        notes: vec![
            "ok".into(),
            "Validation error: elevation out of range; latitude missing hemisphere suffix; longitude truncated during CSV import preview.".into(),
        ],
    };
    let mut rt = Runtime::new(app, wrap_view, (400.0, 260.0), Env::new(true, 1.0));
    step(&mut rt, 3);

    let w0 = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("w0"));
    let w1_narrow = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("w1"));
    assert!((w0.rect[3] - 28.0).abs() < 0.5, "short row stays at style.row_height");
    assert!(w1_narrow.rect[3] > 50.0, "wrapped row must grow past style.row_height, got {}", w1_narrow.rect[3]);

    // Frozen sibling cell stretches to match the wrapped row height so its opaque fill covers it.
    let frozen_id = find_one(&rt, |e| e.role == "gridcell" && e.path.ends_with("/w1/id"));
    assert!(
        (frozen_id.rect[3] - w1_narrow.rect[3]).abs() < 0.5,
        "frozen cell height {} must match row height {}",
        frozen_id.rect[3],
        w1_narrow.rect[3]
    );

    // Widening the wrapped column lets the row shrink back down dynamically.
    rt.update(|s, _| s.table.set_column_width("note", 480.0));
    step(&mut rt, 3);
    let w1_wide = find_one(&rt, |e| e.role == "row" && e.key.as_deref() == Some("w1"));
    assert!(
        w1_wide.rect[3] < w1_narrow.rect[3],
        "widening column must reduce wrapped row height ({} -> {})",
        w1_narrow.rect[3],
        w1_wide.rect[3]
    );
}

#[test]
fn sub_slop_header_reorder_pointer_moves_do_not_rebuild_table_view() {
    struct ReorderApp {
        table: TableState,
        builds: StdCell<usize>,
        moves: Vec<(usize, usize)>,
    }
    fn view(s: &ReorderApp, _: &mut Cx<ReorderApp>) -> El {
        s.builds.set(s.builds.get() + 1);
        let k = Kit::neutral(true);
        col().size(480.0, 200.0).child(
            Table::new(
                |s: &ReorderApp| &s.table,
                |s: &mut ReorderApp| &mut s.table,
                |_| 2,
                |_, i| Cow::Owned(format!("r{i}")),
            )
            .column(TableColumn::new("a", "Alpha").width(150.0))
            .column(TableColumn::new("b", "Beta").width(150.0))
            .column(TableColumn::new("c", "Gamma").width(150.0))
            .cell(|_, i, col| Cell::text(format!("{i}:{col}")))
            .on_reorder(|s: &mut ReorderApp, from, to, _| s.moves.push((from, to)))
            .build(s, &k)
            .h(200.0),
        )
    }

    let mut rt = Runtime::new(
        ReorderApp { table: TableState::new(), builds: StdCell::new(0), moves: Vec::new() },
        view,
        (480.0, 200.0),
        Env::new(true, 1.0),
    );
    step(&mut rt, 4);

    let alpha = find_one(&rt, |e| e.role == "columnheader" && e.key.as_deref() == Some("a"));
    let (x, y) = (alpha.rect[0] + alpha.rect[2] * 0.5, alpha.rect[1] + alpha.rect[3] * 0.5);

    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    step(&mut rt, 2);
    assert!(rt.state.table.holding_column());
    assert_eq!(rt.state.table.dragged_column(), None);

    // Moves within the 4 pt reorder slop call tx.live_only() with zero view rebuilds or commits.
    rt.check_live_only(false);
    let (builds0, commits0, skips0) = (rt.state.builds.get(), rt.stats.commits, rt.live_only_events());
    for dx in [1.0, 2.5, 4.0, -2.0] {
        rt.pointer_move(x + dx, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.builds.get(), builds0, "sub-slop move dx={dx} must not rebuild view");
        assert_eq!(rt.stats.commits, commits0, "sub-slop move dx={dx} must not commit");
        assert_eq!(rt.state.table.dragged_column(), None, "sub-slop move dx={dx} must not start drag");
    }
    assert!(rt.live_only_events() > skips0, "sub-slop moves must take the tx.live_only fast path");

    // Re-enable debug live_only verification to confirm no stale-view warnings fire.
    rt.check_live_only(true);
    rt.frame(0.3);
    rt.pointer_move(x + 3.0, y);
    rt.frame(0.3);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // Crossing the slop arms the drag and rebuilds to lift the header.
    let builds1 = rt.state.builds.get();
    rt.pointer_move(x + 24.0, y);
    step(&mut rt, 2);
    assert_eq!(rt.state.table.dragged_column(), Some((0, 24.0)));
    assert!(rt.state.builds.get() > builds1);

    rt.pointer_up(x + 24.0, y);
    step(&mut rt, 2);
    assert!(!rt.state.table.holding_column());
    assert_eq!(rt.state.table.dragged_column(), None);
    assert!(rt.state.moves.is_empty());
}
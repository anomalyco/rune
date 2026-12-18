//! Headless runtime and unit tests for [`Table::on_column_resize_end`], [`TableState::is_resizing`],
//! [`TableState::resizing_columns`], [`Table::fit_on_double_click`], [`Table::on_column_fit_with`],
//! [`Table::measure_column_fit`], [`TableColumn::header_fit_width`], and [`Cell::fit_width`].

use std::borrow::Cow;
use std::cell::Cell as StdCell;
use std::rc::Rc;

use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row};

use super::fit::{direct_sample_row_range, resolve_anchor_index, sample_row_range};
use super::{Cell, ColumnFit, SortDir, Table, TableColumn, TableRowNesting, TableState, TableStyle};
use crate::{Badge, Kit};

fn find_all<S: 'static>(rt: &Runtime<S>, pred: impl Fn(&ElementInfo) -> bool) -> Vec<ElementInfo> {
    rt.elements().into_iter().filter(pred).collect()
}

fn handle_rect<S: 'static>(rt: &Runtime<S>, label: &str) -> [f32; 4] {
    find_all(rt, |e| e.label.as_deref() == Some(label))
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing resize handle {label}"))
        .rect
}

fn double_click_handle<S: 'static>(rt: &mut Runtime<S>, label: &str) {
    let h = handle_rect(rt, label);
    let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }
    rt.frame(0.0);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
}

fn assert_close(got: f32, want: f32, msg: &str) {
    assert!((got - want).abs() < 0.5, "{msg}: got {got}, want {want}");
}

struct DragApp {
    table: TableState,
    resize_ends: Vec<Vec<(String, f32)>>,
}

fn drag_view(s: &DragApp, _: &mut Cx<DragApp>) -> El {
    let k = Kit::neutral(true);
    col().size(600.0, 240.0).child(
        Table::new(
            |s: &DragApp| &s.table,
            |s: &mut DragApp| &mut s.table,
            |_: &DragApp| 4,
            |_: &DragApp, i| Cow::Owned(format!("r{i}")),
        )
        .column(TableColumn::new("num", "#").label("Row").width(48.0).min(48.0))
        .column(TableColumn::new("host", "Host").flex(1.0).min(80.0))
        .column(TableColumn::new("path", "Path").flex(2.0).min(80.0))
        .column(TableColumn::new("time", "Time").width(72.0).min(48.0).max(120.0))
        .cell(|_: &DragApp, i, col| Cell::text(format!("{col}-{i}")))
        .on_column_resize_end(|s: &mut DragApp, cols, _| {
            s.resize_ends.push(cols.iter().map(|&(id, w)| (id.to_owned(), w)).collect());
        })
        .build(s, &k)
        .h(240.0),
    )
}

fn drag_runtime() -> Runtime<DragApp> {
    let mut rt = Runtime::new(
        DragApp { table: TableState::new(), resize_ends: Vec::new() },
        drag_view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

#[test]
fn resize_end_and_active_resizing_queries_cover_paired_and_single_drags() {
    let mut rt = drag_runtime();
    assert!(!rt.state.table.is_resizing());
    assert_eq!(rt.state.table.resizing_columns(), None);

    // 1. Interior paired drag ("host" <-> "path").
    let h = handle_rect(&rt, "Resize Host");
    let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_down(x, y);
    rt.frame(0.0);
    assert!(rt.state.table.is_resizing());
    assert_eq!(rt.state.table.resizing_columns(), Some(("host", Some("path"))));
    assert!(rt.state.resize_ends.is_empty());

    rt.pointer_move(x + 25.0, y);
    rt.frame(0.0);
    rt.pointer_move(x + 50.0, y);
    rt.frame(0.0);
    assert!(rt.state.table.is_resizing());
    assert!(rt.state.resize_ends.is_empty(), "on_column_resize_end must not fire during Phase::Move");

    rt.pointer_up(x + 50.0, y);
    rt.frame(0.0);
    assert!(!rt.state.table.is_resizing());
    assert_eq!(rt.state.table.resizing_columns(), None);
    assert_eq!(rt.state.resize_ends.len(), 1);
    let pair = &rt.state.resize_ends[0];
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[0].0, "host");
    assert_eq!(pair[1].0, "path");
    assert_eq!(Some(pair[0].1), rt.state.table.column_width("host"));
    assert_eq!(Some(pair[1].1), rt.state.table.column_width("path"));

    // 2. Trailing single-column drag ("time" alone).
    let th = handle_rect(&rt, "Resize Time");
    let (tx, ty) = (th[0] + th[2] * 0.5, th[1] + th[3] * 0.5);
    rt.pointer_down(tx, ty);
    rt.frame(0.0);
    assert!(rt.state.table.is_resizing());
    assert_eq!(rt.state.table.resizing_columns(), Some(("time", None)));

    rt.pointer_move(tx + 30.0, ty);
    rt.frame(0.0);
    assert_eq!(rt.state.resize_ends.len(), 1);

    rt.pointer_up(tx + 30.0, ty);
    rt.frame(0.0);
    assert!(!rt.state.table.is_resizing());
    assert_eq!(rt.state.table.resizing_columns(), None);
    assert_eq!(rt.state.resize_ends.len(), 2);
    assert_eq!(rt.state.resize_ends[1].len(), 1);
    assert_eq!(rt.state.resize_ends[1][0].0, "time");
    assert_close(rt.state.resize_ends[1][0].1, 102.0, "single trailing column committed width");
}

#[test]
fn resize_end_skips_cancel_stationary_clamped_and_return_to_origin_drags() {
    let mut rt = drag_runtime();

    // 1. Escape cancellation restores widths and never fires on_column_resize_end.
    let h = handle_rect(&rt, "Resize Host");
    let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 40.0, y);
    rt.frame(0.0);
    assert!(rt.state.table.is_resizing());
    assert!(rt.state.table.column_width("host").is_some());

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    rt.pointer_up(x + 40.0, y);
    rt.frame(0.0);
    assert!(!rt.state.table.is_resizing());
    assert_eq!(rt.state.table.column_width("host"), None);
    assert_eq!(rt.state.table.column_width("path"), None);
    assert!(rt.state.resize_ends.is_empty(), "Escape cancel must not fire on_column_resize_end");

    // 2. Stationary click without movement never fires on_column_resize_end.
    rt.frame(1.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(rt.state.resize_ends.is_empty(), "stationary click must not fire on_column_resize_end");

    // 3. Dragging leftward when already at min width (48.0) is a clamped no-op.
    let nh = handle_rect(&rt, "Resize Row");
    let (nx, ny) = (nh[0] + nh[2] * 0.5, nh[1] + nh[3] * 0.5);
    rt.frame(1.0);
    rt.pointer_down(nx, ny);
    rt.frame(0.0);
    rt.pointer_move(nx - 40.0, ny);
    rt.frame(0.0);
    rt.pointer_up(nx - 40.0, ny);
    rt.frame(0.0);
    assert_eq!(rt.state.table.column_width("num"), None);
    assert!(rt.state.resize_ends.is_empty(), "clamped no-op drag must not fire on_column_resize_end");

    // 4. Dragging out and returning to the starting x restores width and never fires.
    let th = handle_rect(&rt, "Resize Time");
    let (tx, ty) = (th[0] + th[2] * 0.5, th[1] + th[3] * 0.5);
    rt.frame(1.0);
    rt.pointer_down(tx, ty);
    rt.frame(0.0);
    rt.pointer_move(tx + 30.0, ty);
    rt.frame(0.0);
    assert!(rt.state.table.column_width("time").is_some());
    rt.pointer_move(tx, ty);
    rt.frame(0.0);
    rt.pointer_up(tx, ty);
    rt.frame(0.0);
    assert_eq!(rt.state.table.column_width("time"), None);
    assert!(rt.state.resize_ends.is_empty(), "drag-and-return must not fire on_column_resize_end");
}

#[test]
fn fit_on_double_click_fits_without_truncation_across_scales_and_second_click_is_live_only() {
    const LONG_ITEM: &str = "Very long diagnostic telemetry payload identifier 0123456789";
    const WIDE_HDR: &str = "Synchronization Latency Percentile";

    struct FitApp {
        table: TableState,
        resize_ends: Vec<Vec<(String, f32)>>,
    }

    fn view(s: &FitApp, _: &mut Cx<FitApp>) -> El {
        let k = Kit::neutral(true);
        col().size(900.0, 220.0).child(
            Table::new(
                |s: &FitApp| &s.table,
                |s: &mut FitApp| &mut s.table,
                |_: &FitApp| 3,
                |_: &FitApp, i| Cow::Owned(format!("row-{i}")),
            )
            .scroll_wide(true)
            .column(TableColumn::new("item", "Item").width(60.0).min(48.0).max(500.0).sortable())
            .column(TableColumn::new("hdr", WIDE_HDR).width(64.0).min(48.0).max(500.0).sortable())
            .column(TableColumn::new("capped", "Cap").width(60.0).min(48.0).max(110.0))
            .cell(|_: &FitApp, i, col| match col {
                "item" => Cell::text(["Short", LONG_ITEM, "Medium entry"][i]),
                "hdr" => Cell::text(["4 ms", "12 ms", "7 ms"][i]).mono(),
                _ => Cell::text("This value is intentionally far wider than the 110 pt column max"),
            })
            .fit_on_double_click(true)
            .on_column_resize_end(|s: &mut FitApp, cols, _| {
                s.resize_ends.push(cols.iter().map(|&(id, w)| (id.to_owned(), w)).collect());
            })
            .build(s, &k)
            .h(220.0),
        )
    }

    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut table = TableState::new();
        table.set_sort("hdr", SortDir::Ascending);
        let mut rt = Runtime::new(
            FitApp { table, resize_ends: Vec::new() },
            view,
            (900.0, 220.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let before_item = find_all(&rt, |e| e.text.as_deref() == Some(LONG_ITEM));
        assert_eq!(before_item.len(), 1, "scale={scale}: long item mounted");
        assert!(before_item[0].text_cut, "scale={scale}: narrow column should truncate initially");

        // 1. Fit body-dominated column ("item").
        double_click_handle(&mut rt, "Resize Item");
        let item_w = rt.state.table.column_width("item").expect("fitted item width");
        assert!(item_w > 60.0, "scale={scale}: item column grew to fit content");
        assert_eq!(rt.state.resize_ends.len(), 1);
        assert_eq!(rt.state.resize_ends[0], vec![("item".to_owned(), item_w)]);
        let after_item = find_all(&rt, |e| e.text.as_deref() == Some(LONG_ITEM));
        assert!(!after_item[0].text_cut, "scale={scale}: fitted item must not truncate (w={item_w})");

        // 2. Fit header-dominated sorted column ("hdr") including sort chevron width.
        rt.frame(1.0);
        double_click_handle(&mut rt, &format!("Resize {WIDE_HDR}"));
        let hdr_el = find_all(&rt, |e| e.text.as_deref() == Some(WIDE_HDR));
        assert_eq!(hdr_el.len(), 1, "scale={scale}: sorted header title mounted");
        assert!(!hdr_el[0].text_cut, "scale={scale}: sorted header with chevron must not truncate");

        // 3. Fit max-clamped column ("capped").
        rt.frame(1.0);
        double_click_handle(&mut rt, "Resize Cap");
        assert_eq!(rt.state.table.column_width("capped"), Some(110.0), "scale={scale}: fit clamps to max");

        // 4. Second double-click on already-fitted column stays live_only with no resize_end.
        if scale == 1.0 {
            rt.frame(1.0);
            rt.check_live_only(false);
            let skips_before = rt.live_only_events();
            let ends_before = rt.state.resize_ends.len();
            double_click_handle(&mut rt, "Resize Item");
            assert!(
                rt.live_only_events() > skips_before,
                "2nd double-click at unchanged fitted width must call tx.live_only()"
            );
            assert_eq!(rt.state.resize_ends.len(), ends_before);
            assert_eq!(rt.state.table.column_width("item"), Some(item_w));

            rt.check_live_only(true);
            rt.frame(0.5);
            double_click_handle(&mut rt, "Resize Item");
            assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
        }
    }
}

#[test]
fn tree_indent_spanned_skip_and_explicit_fit_width_hints() {
    const LEAF_TEXT: &str = "Deep leaf node entry";

    // Column header_fit_width validation and getter.
    assert_eq!(TableColumn::new("x", "X").header_fit_width_override(), None);
    assert_eq!(TableColumn::new("x", "X").header_fit_width(-10.0).header_fit_width_override(), Some(0.0));
    assert_eq!(
        TableColumn::new("x", "X")
            .header_fit_width(132.0)
            .header_fit_width(f32::NAN)
            .header_fit_width(f32::INFINITY)
            .header_fit_width_override(),
        Some(132.0)
    );

    struct TreeFitApp {
        table: TableState,
        fits: Vec<(String, ColumnFit)>,
    }

    fn build_tree_table() -> Table<TreeFitApp> {
        Table::new(
            |s: &TreeFitApp| &s.table,
            |s: &mut TreeFitApp| &mut s.table,
            |_: &TreeFitApp| 3,
            |_: &TreeFitApp, i| Cow::Owned(format!("t-{i}")),
        )
        .scroll_wide(true)
        .column(TableColumn::new("name", "Name").width(64.0).min(48.0).max(500.0))
        .column(TableColumn::new("badge", "B").width(60.0).min(48.0).max(500.0).header_fit_width(132.0))
        .cell(|_: &TreeFitApp, i, col| match col {
            "name" => match i {
                0 => Cell::text("Root"),
                1 => Cell::text("W".repeat(200)),
                _ => Cell::text(LEAF_TEXT),
            },
            _ => match i {
                0 => Cell::el(el().size(90.0, 16.0)).fit_width(90.0),
                1 => Cell::el(el().size(999.0, 16.0)).fit_width(999.0),
                _ => Cell::el(el().size(156.0, 16.0)).fit_width(156.0).fit_width(f32::NAN),
            },
        })
        .row_nesting(|_: &TreeFitApp, i| match i {
            0 => TableRowNesting::branch(0, true),
            1 => TableRowNesting::leaf(0).span_columns(true),
            _ => TableRowNesting::leaf(3),
        })
        .tree_column("name")
        .tree_indent(18.0)
        .fit_on_double_click(true)
        .on_column_fit_with(|s: &mut TreeFitApp, col, fit, _| {
            s.fits.push((col.to_owned(), fit));
        })
    }

    let k = Kit::neutral(true);
    let pad = 2.0 * TableStyle::from_kit(&k).cell_pad;
    let app = TreeFitApp { table: TableState::new(), fits: Vec::new() };
    let nested_table = build_tree_table();

    assert_eq!(nested_table.measure_column_fit(&app, &k, "missing"), None);

    let badge_fit = nested_table.measure_column_fit(&app, &k, "badge").expect("badge fit");
    assert_eq!(badge_fit.sampled_rows, 2, "spanned row 1 must be skipped");
    assert_eq!(badge_fit.header, pad + 132.0);
    assert_eq!(badge_fit.content, pad + 156.0);
    assert_eq!(badge_fit.natural, pad + 156.0);
    assert_eq!(badge_fit.suggested, pad + 156.0);
    assert_eq!(badge_fit.width(), badge_fit.suggested);

    let name_fit = nested_table.measure_column_fit(&app, &k, "name").expect("name fit");
    assert_eq!(name_fit.sampled_rows, 2, "spanned row 1 must be skipped on tree column too");
    assert!(name_fit.content < 400.0, "200-char spanned row must not inflate tree column: {name_fit:?}");
    let leaf_text_w = rune::text::measure(LEAF_TEXT, &[], TableStyle::from_kit(&k).font, None).0.ceil();
    assert_eq!(name_fit.content, pad + 3.0 * 18.0 + 20.0 + leaf_text_w);

    fn view(s: &TreeFitApp, _: &mut Cx<TreeFitApp>) -> El {
        let k = Kit::neutral(true);
        col().size(700.0, 200.0).child(build_tree_table().build(s, &k).h(200.0))
    }

    let mut rt = Runtime::new(app, view, (700.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    double_click_handle(&mut rt, "Resize Name");
    assert_eq!(rt.state.fits.len(), 1);
    assert_eq!(rt.state.fits[0], ("name".to_owned(), name_fit));
    assert_eq!(rt.state.table.column_width("name"), Some(name_fit.suggested));
    let leaf_el = find_all(&rt, |e| e.text.as_deref() == Some(LEAF_TEXT));
    assert_eq!(leaf_el.len(), 1);
    assert!(!leaf_el[0].text_cut, "nested depth-3 leaf must not truncate after fit");
}

#[test]
fn mid_drag_right_neighbor_hide_or_reorder_restores_without_corrupting_or_firing_resize_end() {
    let mut rt = drag_runtime();

    // 1. Hide original right neighbor ("path") mid-drag so "time" becomes adjacent to "host".
    let h = handle_rect(&rt, "Resize Host");
    let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_down(x, y);
    rt.frame(0.0);
    rt.pointer_move(x + 40.0, y);
    rt.frame(0.0);
    assert!(rt.state.table.is_resizing());
    assert_eq!(rt.state.table.resizing_columns(), Some(("host", Some("path"))));
    assert!(rt.state.table.column_width("host").is_some());
    assert!(rt.state.table.column_width("path").is_some());

    rt.update(|s, _| s.table.hide_column("path"));
    rt.frame(0.0);

    rt.pointer_move(x + 55.0, y);
    rt.frame(0.0);
    rt.pointer_up(x + 55.0, y);
    rt.frame(0.0);
    assert!(!rt.state.table.is_resizing());
    assert_eq!(rt.state.table.resizing_columns(), None);
    assert_eq!(rt.state.table.column_width("host"), None, "left column width must restore on mismatch");
    assert_eq!(rt.state.table.column_width("path"), None, "original right width must restore on mismatch");
    assert_eq!(rt.state.table.column_width("time"), None, "replacement right neighbor must stay untouched");
    assert!(rt.state.resize_ends.is_empty(), "mid-drag hide mismatch must not fire on_column_resize_end");

    // 2. Reorder original right neighbor ("path") away mid-drag immediately before Phase::Up.
    rt.update(|s, _| s.table.show_column("path"));
    rt.frame(0.0);
    rt.frame(1.0);
    let h = handle_rect(&rt, "Resize Host");
    let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_down(x, y);
    rt.frame(0.0);
    rt.pointer_move(x + 30.0, y);
    rt.frame(0.0);
    assert!(rt.state.table.column_width("host").is_some());
    assert!(rt.state.table.column_width("path").is_some());

    rt.update(|s, _| s.table.set_column_order(["num", "host", "time", "path"]));
    rt.frame(0.0);
    // Release directly without another Phase::Move.
    rt.pointer_up(x + 30.0, y);
    rt.frame(0.0);
    assert!(!rt.state.table.is_resizing());
    assert_eq!(rt.state.table.resizing_columns(), None);
    assert_eq!(rt.state.table.column_width("host"), None);
    assert_eq!(rt.state.table.column_width("path"), None);
    assert_eq!(rt.state.table.column_width("time"), None);
    assert!(rt.state.resize_ends.is_empty(), "mid-drag reorder mismatch must not fire on_column_resize_end");
}

#[test]
fn virtual_100k_rows_fits_visible_window_on_same_frame_in_bounded_cell_and_row_id_calls() {
    const TARGET_ROW: usize = 50_005;
    const TARGET_TEXT: &str = "row-50005-extraordinarily-wide-virtual-telemetry-payload-value";

    struct BigApp {
        table: TableState,
        cell_calls: Rc<StdCell<usize>>,
        row_id_calls: Rc<StdCell<usize>>,
        fit_calls_at_hook: Option<usize>,
        row_id_calls_at_hook: Option<usize>,
        fits: Vec<(String, ColumnFit)>,
    }

    fn build_big_table(
        cell_calls: Rc<StdCell<usize>>,
        row_id_calls: Rc<StdCell<usize>>,
    ) -> Table<BigApp> {
        Table::new(
            |s: &BigApp| &s.table,
            |s: &mut BigApp| &mut s.table,
            |_: &BigApp| 100_000,
            move |_: &BigApp, i| {
                row_id_calls.set(row_id_calls.get() + 1);
                Cow::Owned(format!("r-{i}"))
            },
        )
        .column(TableColumn::new("msg", "Message").width(80.0).min(48.0).max(600.0))
        .column(TableColumn::new("val", "Value").width(80.0))
        .cell(move |_: &BigApp, i, col| {
            cell_calls.set(cell_calls.get() + 1);
            if col == "msg" && i == TARGET_ROW {
                Cell::text(TARGET_TEXT)
            } else {
                Cell::text("ok")
            }
        })
        .fit_on_double_click(true)
        .on_column_fit_with(|s: &mut BigApp, col, fit, _| {
            s.fit_calls_at_hook = Some(s.cell_calls.get());
            s.row_id_calls_at_hook = Some(s.row_id_calls.get());
            s.fits.push((col.to_owned(), fit));
        })
    }

    fn view(s: &BigApp, _: &mut Cx<BigApp>) -> El {
        let k = Kit::neutral(true);
        col().size(700.0, 240.0).child(
            build_big_table(s.cell_calls.clone(), s.row_id_calls.clone())
                .build(s, &k)
                .h(240.0),
        )
    }

    let mut rt = Runtime::new(
        BigApp {
            table: TableState::new(),
            cell_calls: Rc::new(StdCell::new(0)),
            row_id_calls: Rc::new(StdCell::new(0)),
            fit_calls_at_hook: None,
            row_id_calls_at_hook: None,
            fits: Vec::new(),
        },
        view,
        (700.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let k = Kit::neutral(true);
    let style = TableStyle::from_kit(&k);
    let want_min = 2.0 * style.cell_pad + rune::text::measure(TARGET_TEXT, &[], style.font, None).0.ceil();

    rt.update(move |_, tx| tx.scroll_to_instant("table/viewport", 0.0, 50_000.0 * style.row_height));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Direct `measure_column_fit` on a scrolled 100k-row table centers on the built window
    //    midpoint (inside the visible viewport) and fits row 50,005 in O(window) work.
    rt.state.cell_calls.set(0);
    rt.state.row_id_calls.set(0);
    let direct_fit = build_big_table(rt.state.cell_calls.clone(), rt.state.row_id_calls.clone())
        .measure_column_fit(&rt.state, &k, "msg")
        .expect("direct measure_column_fit");
    assert!(direct_fit.sampled_rows <= 128, "direct sample must stay <= 128, got {}", direct_fit.sampled_rows);
    assert!(rt.state.cell_calls.get() <= 128, "direct cell calls must stay <= 128");
    assert_eq!(rt.state.row_id_calls.get(), 0, "direct measure_column_fit needs zero row_id probes");
    assert!(
        direct_fit.suggested >= want_min,
        "direct measure_column_fit ({}) must cover scrolled row 50,005 ({want_min})",
        direct_fit.suggested
    );

    // 2. Double-click fit resolves anchor and commits on the same frame with bounded cell & row_id calls.
    rt.state.cell_calls.set(0);
    rt.state.row_id_calls.set(0);
    let h = handle_rect(&rt, "Resize Message");
    let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }
    rt.frame(0.0);

    assert_eq!(rt.state.fits.len(), 1, "double-click must fit on the same frame");
    let (ref col_id, fit) = rt.state.fits[0];
    assert_eq!(col_id, "msg");
    assert!(fit.sampled_rows <= 128, "expected O(window) sample, got {}", fit.sampled_rows);
    let hook_calls = rt.state.fit_calls_at_hook.expect("fit hook ran");
    let hook_row_ids = rt.state.row_id_calls_at_hook.expect("row_id count recorded");
    assert!(hook_calls <= 200, "fit measurement must use <= 200 cell calls, got {hook_calls}");
    assert!(hook_row_ids <= 512, "double-click fit anchor lookup must use <= 512 row_id calls, got {hook_row_ids}");
    let total_calls = rt.state.cell_calls.get();
    assert!(total_calls <= 200, "same-frame fit + render must stay <= 200 cell calls, got {total_calls}");
    assert_eq!(rt.state.table.column_width("msg"), Some(fit.suggested));
    assert!(
        fit.suggested >= want_min,
        "fitted width {} must cover row 50,005 ({want_min})",
        fit.suggested
    );
    let target_el = find_all(&rt, |e| e.text.as_deref() == Some(TARGET_TEXT));
    assert_eq!(target_el.len(), 1, "row 50,005 mounted in viewport");
    assert!(!target_el[0].text_cut, "row 50,005 must not truncate on the same frame after fit");
}

#[test]
fn anchor_lookup_never_scans_unbounded_and_tiny_row_height_clamps_without_overflow() {
    // Large-overscan interior window (2,001 rows): anchor near estimated top resolves quickly,
    // while a miss stays strictly bounded (<= 512 row_id probes) without truncating built_window.
    let probes = StdCell::new(0usize);
    let hit = resolve_anchor_index("r-49965", Some((49_000, 51_000)), 100_000, None, 80.0 * 28.0, 28.0, 8.0, &|i| {
        probes.set(probes.get() + 1);
        Cow::Owned(format!("r-{i}"))
    });
    assert_eq!(hit, Some(49_965));
    assert!(probes.get() <= 20, "near-viewport anchor should resolve quickly, got {}", probes.get());

    probes.set(0);
    let miss = resolve_anchor_index("missing", Some((49_000, 51_000)), 100_000, None, 80.0 * 28.0, 28.0, 8.0, &|i| {
        probes.set(probes.get() + 1);
        Cow::Owned(format!("r-{i}"))
    });
    assert_eq!(miss, None);
    assert!(probes.get() <= 512, "large-overscan anchor miss must probe <= 512 rows, got {}", probes.get());

    probes.set(0);
    let miss_no_window = resolve_anchor_index("missing", None, 100_000, None, 240.0, 28.0, 2.0, &|i| {
        probes.set(probes.get() + 1);
        Cow::Owned(format!("r-{i}"))
    });
    assert_eq!(miss_no_window, None);
    assert!(probes.get() <= 512, "unbuilt anchor miss must probe <= 512 rows, got {}", probes.get());

    // Live scroll_row resolves anchor 200 immediately even when eager overscan retains 0..720!
    probes.set(0);
    assert_eq!(
        resolve_anchor_index("r-200", Some((0, 719)), 5_000, Some(200), 80.0 * 28.0, 28.0, 8.0, &|i| {
            probes.set(probes.get() + 1);
            Cow::Owned(format!("r-{i}"))
        }),
        Some(200)
    );
    assert_eq!(probes.get(), 1, "live scroll_row=200 hits anchor 200 on probe #1");
    let direct_retained = direct_sample_row_range(5_000, Some((0, 719)), 80.0 * 28.0, 28.0, 8.0);
    assert_eq!(direct_retained, 0..720, "direct measure_column_fit samples entire mounted window <= 1024");

    // Asymmetric overscan (vis=80, overscan=8.0 -> ov=640): exact viewport top at anchor=0
    // (0..720), partially-clipped top anchor=200 (0..920), and near-bottom anchor=4920 (4280..5000).
    for (anchor, win, count) in [
        (0usize, (0usize, 719usize), 5_000usize),
        (200, (0, 919), 5_000),
        (4_920, (4_280, 4_999), 5_000),
    ] {
        probes.set(0);
        let key = format!("r-{anchor}");
        assert_eq!(
            resolve_anchor_index(&key, Some(win), count, None, 80.0 * 28.0, 28.0, 8.0, &|i| {
                probes.set(probes.get() + 1);
                Cow::Owned(format!("r-{i}"))
            }),
            Some(anchor)
        );
        assert!(probes.get() <= 2, "anchor={anchor} must resolve immediately, got {} probes", probes.get());
        let fallback = sample_row_range(count, None, None, Some(win), 80.0 * 28.0, 28.0, 8.0);
        assert!(fallback.contains(&anchor), "anchor={anchor} must be inside fallback {fallback:?}");
        assert!(fallback.len() <= 128);
    }

    // Tiny positive row_height values saturate/clamp cleanly without usize::MAX overflow.
    for tiny in [f32::MIN_POSITIVE, 1e-30, 1e-12] {
        let r = sample_row_range(100_000, None, None, Some((49_980, 50_024)), 240.0, tiny, 2.0);
        assert!(r.len() <= 128, "tiny row_height={tiny}: len={}", r.len());
        assert!(r.contains(&50_002), "tiny row_height={tiny}: range {r:?} must cover visible rows");
    }
}

#[test]
fn asymmetric_large_overscan_fits_row_zero_and_scrolled_anchor_200_within_bounded_probes() {
    const WIDE_TEXT: &str = "asymmetric-overscan-edge-regression-wide-telemetry-payload-value";

    struct EdgeApp {
        table: TableState,
        table_h: f32,
        wide_row: usize,
        row_id_calls: Rc<StdCell<usize>>,
        hook_row_ids: Option<usize>,
        fits: Vec<(String, ColumnFit)>,
    }

    fn build_edge_table(wide_row: usize, row_id_calls: Rc<StdCell<usize>>) -> Table<EdgeApp> {
        Table::new(
            |s: &EdgeApp| &s.table,
            |s: &mut EdgeApp| &mut s.table,
            |_: &EdgeApp| 5_000,
            move |_: &EdgeApp, i| {
                row_id_calls.set(row_id_calls.get() + 1);
                Cow::Owned(format!("e-{i}"))
            },
        )
        .virtual_overscan(8.0, 0.25)
        .column(TableColumn::new("msg", "Message").width(80.0).min(48.0).max(600.0))
        .column(TableColumn::new("val", "Value").width(80.0))
        .cell(move |_: &EdgeApp, i, col| {
            if col == "msg" && i == wide_row {
                Cell::text(WIDE_TEXT)
            } else {
                Cell::text("x")
            }
        })
        .fit_on_double_click(true)
        .on_column_fit_with(|s: &mut EdgeApp, col, fit, _| {
            s.hook_row_ids = Some(s.row_id_calls.get());
            s.fits.push((col.to_owned(), fit));
        })
    }

    fn edge_view(s: &EdgeApp, _: &mut Cx<EdgeApp>) -> El {
        let k = Kit::neutral(true);
        col().size(700.0, s.table_h).child(
            build_edge_table(s.wide_row, s.row_id_calls.clone())
                .build(s, &k)
                .h(s.table_h),
        )
    }

    let k = Kit::neutral(true);
    let style = TableStyle::from_kit(&k);
    // 80 visible rows + header so 8x overscan mounts ~720 rows at row 0 and ~920 rows at row 200.
    let table_h = style.header_height + 80.0 * style.row_height;
    let want_min = 2.0 * style.cell_pad + rune::text::measure(WIDE_TEXT, &[], style.font, None).0.ceil();

    for target_anchor in [0usize, 200usize] {
        let mut rt = Runtime::new(
            EdgeApp {
                table: TableState::new(),
                table_h,
                wide_row: target_anchor,
                row_id_calls: Rc::new(StdCell::new(0)),
                hook_row_ids: None,
                fits: Vec::new(),
            },
            edge_view,
            (700.0, table_h),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        if target_anchor > 0 {
            let y = target_anchor as f32 * style.row_height;
            rt.update(move |_, tx| tx.scroll_to_instant("table/viewport", 0.0, y));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
        }

        // 1. Direct `measure_column_fit` estimates viewport top from overscan and fits `target_anchor`.
        rt.state.row_id_calls.set(0);
        let direct = build_edge_table(target_anchor, rt.state.row_id_calls.clone())
            .measure_column_fit(&rt.state, &k, "msg")
            .expect("direct asymmetric overscan fit");
        assert_eq!(rt.state.row_id_calls.get(), 0);
        assert!(
            direct.suggested >= want_min,
            "anchor={target_anchor}: direct measure_column_fit ({}) must cover wide row ({want_min})",
            direct.suggested
        );

        // 2. Double-click fit resolves `target_anchor` within <= 512 row_id probes on the same frame.
        rt.state.row_id_calls.set(0);
        let h = handle_rect(&rt, "Resize Message");
        let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
        for _ in 0..2 {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        }
        rt.frame(0.0);

        assert_eq!(rt.state.fits.len(), 1, "anchor={target_anchor}: fit ran on same frame");
        let hook_probes = rt.state.hook_row_ids.expect("fit hook ran");
        assert!(
            hook_probes <= 512,
            "anchor={target_anchor}: lookup must use <= 512 row_id probes, got {hook_probes}"
        );
        assert!(
            rt.state.fits[0].1.suggested >= want_min,
            "anchor={target_anchor}: double-click fit ({}) must cover wide row ({want_min})",
            rt.state.fits[0].1.suggested
        );
        let row_el = find_all(&rt, |e| e.text.as_deref() == Some(WIDE_TEXT));
        assert_eq!(row_el.len(), 1, "anchor={target_anchor}: wide row mounted in viewport");
        assert!(!row_el[0].text_cut, "anchor={target_anchor}: wide row must not truncate after fit");
    }
}

#[test]
fn element_cells_measure_intrinsic_width_and_fit_measure_override() {
    const SHORT_BADGE: &str = "OK";
    const WIDE_BADGE: &str = "Awaiting verification";

    struct ElFitApp {
        table: TableState,
        cell_calls: Rc<StdCell<usize>>,
        measure_calls: Rc<StdCell<usize>>,
        fits: Vec<(String, ColumnFit)>,
    }

    let build_table = || {
        Table::new(
            |s: &ElFitApp| &s.table,
            |s: &mut ElFitApp| &mut s.table,
            |_: &ElFitApp| 3,
            |_: &ElFitApp, i| Cow::Owned(format!("e-{i}")),
        )
        .scroll_wide(true)
        .column(TableColumn::new("status", "S").label("Status").width(60.0).min(48.0).max(500.0))
        .column(TableColumn::new("row_el", "R").width(60.0).min(48.0).max(500.0))
        .column(TableColumn::new("composed", "C").width(60.0).min(48.0).max(500.0))
        .column(TableColumn::new("clamped_w", "M").width(60.0).min(48.0).max(500.0))
        .column(TableColumn::new("blank", "B").width(60.0).min(48.0).max(500.0))
        .column(TableColumn::new("explicit", "E").width(60.0).min(48.0).max(500.0))
        .column(TableColumn::new("custom", "X").width(60.0).min(48.0).max(500.0))
        .column(TableColumn::new("clamped", "N").width(60.0).min(48.0).max(500.0))
        .fit_measure(|s: &ElFitApp, i, col| {
            s.measure_calls.set(s.measure_calls.get() + 1);
            match col {
                "custom" if i == 0 => Some(142.0),
                "custom" if i == 1 => Some(f32::NAN),
                "clamped" => Some(-10.0),
                _ => None,
            }
        })
        .cell(|s: &ElFitApp, i, col_id| {
            s.cell_calls.set(s.cell_calls.get() + 1);
            let k = Kit::neutral(true);
            match col_id {
                "status" => Cell::el(
                    Badge::new(if i == 1 { WIDE_BADGE } else { SHORT_BADGE }).build(&k),
                ),
                // 12 pad + (12 + 4 gap + (30 + 4 mx)) = 62; pinned & hidden children excluded.
                "row_el" => Cell::el(
                    row()
                        .w_full()
                        .px(6.0)
                        .gap(4.0)
                        .child(el().w(12.0))
                        .child(el().w(200.0).pin(Some(0.0), None, None, None))
                        .child(el().w(200.0).hidden(true))
                        .child(el().w(30.0).mx(2.0)),
                ),
                // 8 pad + max(90, 40) = 98.
                "composed" => Cell::el(col().px(4.0).child(el().w(90.0)).child(el().w(40.0))),
                // max_w clamps explicit width to 75.
                "clamped_w" => Cell::el(el().w(200.0).max_w(75.0)),
                "blank" => Cell::el(el()),
                "explicit" => Cell::el(el().w(200.0)).fit_width(64.0),
                "custom" => Cell::el(el().w(match i {
                    0 => 300.0,
                    1 => 88.0,
                    _ => 50.0,
                })),
                _ => Cell::el(el().w(250.0)),
            }
        })
        .fit_on_double_click(true)
        .on_column_fit_with(|s: &mut ElFitApp, col, fit, _| {
            s.fits.push((col.to_owned(), fit));
        })
    };

    let k = Kit::neutral(true);
    let pad = 2.0 * TableStyle::from_kit(&k).cell_pad;
    let app = ElFitApp {
        table: TableState::new(),
        cell_calls: Rc::new(StdCell::new(0)),
        measure_calls: Rc::new(StdCell::new(0)),
        fits: Vec::new(),
    };
    let table = build_table();

    let want_badge = pad + Badge::new(WIDE_BADGE).measure_width(&k).ceil();
    let status_fit = table.measure_column_fit(&app, &k, "status").expect("status fit");
    assert_close(status_fit.content, want_badge, "status badge intrinsic width");
    assert_close(status_fit.suggested, want_badge, "status badge suggested width");

    let row_fit = table.measure_column_fit(&app, &k, "row_el").expect("row_el fit");
    assert_eq!(row_fit.content, pad + 62.0);

    let composed_fit = table.measure_column_fit(&app, &k, "composed").expect("composed fit");
    assert_eq!(composed_fit.content, pad + 98.0);

    let clamped_w_fit = table.measure_column_fit(&app, &k, "clamped_w").expect("clamped_w fit");
    assert_eq!(clamped_w_fit.content, pad + 75.0);

    let blank_fit = table.measure_column_fit(&app, &k, "blank").expect("blank fit");
    assert_eq!(blank_fit.content, 0.0);

    let explicit_fit = table.measure_column_fit(&app, &k, "explicit").expect("explicit fit");
    assert_eq!(explicit_fit.content, pad + 64.0);

    // fit_measure returning Some(142.0) skips calling `cell` for row 0; NaN falls back to cell.
    app.cell_calls.set(0);
    let custom_fit = table.measure_column_fit(&app, &k, "custom").expect("custom fit");
    assert_eq!(app.cell_calls.get(), 2, "row 0 skipped cell() via fit_measure");
    assert_eq!(custom_fit.content, pad + 142.0);

    app.cell_calls.set(0);
    let clamped_fit = table.measure_column_fit(&app, &k, "clamped").expect("clamped fit");
    assert_eq!(app.cell_calls.get(), 0, "clamped negative values still skip cell()");
    assert_eq!(clamped_fit.content, pad);

    // Missing TableState under new_opt skips fit_measure.
    let missing_calls = Rc::new(StdCell::new(0usize));
    let mc = missing_calls.clone();
    let opt_table = Table::new_opt(
        |_: &ElFitApp| None,
        |_: &mut ElFitApp| None,
        |_: &ElFitApp| 3,
        |_: &ElFitApp, i| Cow::Owned(format!("e-{i}")),
    )
    .column(TableColumn::new("custom", "X").width(60.0))
    .fit_measure(move |_, _, _| {
        mc.set(mc.get() + 1);
        100.0f32
    });
    assert_eq!(opt_table.measure_column_fit(&app, &k, "custom").unwrap().sampled_rows, 0);
    assert_eq!(missing_calls.get(), 0);

    // Double-click fit in headless Runtime widens the badge column without truncation.
    fn view(s: &ElFitApp, _: &mut Cx<ElFitApp>) -> El {
        let k = Kit::neutral(true);
        col().size(900.0, 200.0).child(
            Table::new(
                |s: &ElFitApp| &s.table,
                |s: &mut ElFitApp| &mut s.table,
                |_: &ElFitApp| 3,
                |_: &ElFitApp, i| Cow::Owned(format!("e-{i}")),
            )
            .scroll_wide(true)
            .column(
                TableColumn::new("status", "S").label("Status").width(60.0).min(48.0).max(500.0),
            )
            .cell(|_: &ElFitApp, i, _| {
                let k = Kit::neutral(true);
                Cell::el(Badge::new(if i == 1 { WIDE_BADGE } else { SHORT_BADGE }).build(&k))
            })
            .fit_on_double_click(true)
            .on_column_fit_with(|s: &mut ElFitApp, col, fit, _| {
                s.fits.push((col.to_owned(), fit));
            })
            .build(s, &k)
            .h(200.0),
        )
    }
    let mut rt = Runtime::new(app, view, (900.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    double_click_handle(&mut rt, "Resize Status");
    assert_eq!(rt.state.fits.len(), 1);
    assert_close(rt.state.fits[0].1.suggested, want_badge, "double-click badge fit");
    assert_eq!(rt.state.table.column_width("status"), Some(rt.state.fits[0].1.suggested));
    let badge_text = find_all(&rt, |e| e.text.as_deref() == Some(WIDE_BADGE));
    assert_eq!(badge_text.len(), 1);
    assert!(!badge_text[0].text_cut, "wide badge must not truncate after fit");
}

#[test]
fn intrinsic_width_preserves_signed_negative_margins_in_row_and_column() {
    let measure = |e: &El| rune::el::layout::intrinsic_width_with(e, &mut |_, _, _| 0.0);

    // Overlapping avatar row: 8 pad + (24 + (24 - 8) + (24 - 8)) = 64.
    let avatars = row().px(4.0).child(el().w(24.0)).child(el().w(24.0).ml(-8.0)).child(el().w(24.0).ml(-8.0));
    assert_eq!(measure(&avatars), 64.0);

    // Child whose negative margin exceeds its own width offsets the row sum rather than clamping to 0.
    let offset_row = row().child(el().w(10.0).ml(-20.0)).child(el().w(30.0));
    assert_eq!(measure(&offset_row), 20.0);

    // Mixed negative left and positive right margin sum signed: 20 + (-4 + 10) = 26.
    let mixed = row().child(el().w(20.0).ml(-4.0).mr(10.0));
    assert_eq!(measure(&mixed), 26.0);

    // Row with net-negative child width clamps final inner width to 0, preserving container chrome.
    let neg_padded = row().px(6.0).child(el().w(10.0).ml(-20.0));
    assert_eq!(measure(&neg_padded), 12.0);
    let neg_bare = row().child(el().w(10.0).ml(-20.0));
    assert_eq!(measure(&neg_bare), 0.0);

    // Column / block takes max of signed child outer widths, floored at 0.
    let neg_col = col().px(4.0).child(el().w(50.0).ml(-10.0)).child(el().w(30.0));
    assert_eq!(measure(&neg_col), 48.0);
    let all_neg_col = col().child(el().w(10.0).mx(-20.0));
    assert_eq!(measure(&all_neg_col), 0.0);
    let recovered_col = col().child(el().w(10.0).mx(-20.0)).child(el().w(25.0));
    assert_eq!(measure(&recovered_col), 25.0);

    // Non-finite margin sides are ignored (treated as 0).
    let nan_margin = row().child(el().w(16.0).ml(f32::NAN).mr(f32::NEG_INFINITY));
    assert_eq!(measure(&nan_margin), 16.0);
}
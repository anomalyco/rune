//! Table: `Table::frozen_trailing_columns` — standalone and virtualized trailing pinning,
//! two-axis top-trailing corner composition, z-order / hit-testing / inward divider shadow,
//! narrow-viewport trailing-over-leading precedence and header rule paint order, resize/hide,
//! `auto_row_height`, `Direction::Rtl` mirroring, and ARIA 1-based `columnIndex` parity.

use std::borrow::Cow;
use std::cell::Cell as StdCell;
use std::rc::Rc;

use rune::render::KIND_RECT;
use rune::runtime::ElementInfo;
use rune::{Cx, Direction, El, Env, Runtime, col, el, text};
use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
use rune::rune_json::Value;

use crate::support::find_all as find;

const W: f32 = 800.0;
const H: f32 = 360.0;
const COL_W: f32 = 100.0;

fn headers<S>(rt: &Runtime<S>) -> Vec<ElementInfo> {
    find(rt, |e| e.role == "columnheader")
}

fn header<S>(rt: &Runtime<S>, id: &str) -> ElementInfo {
    find(rt, |e| e.role == "columnheader" && e.key.as_deref() == Some(id))
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing columnheader {id}"))
}

fn cells_for<S>(rt: &Runtime<S>, col_id: &str) -> Vec<ElementInfo> {
    find(rt, |e| e.role == "gridcell" && e.key.as_deref() == Some(col_id))
}

fn find_a11y<'a>(v: &'a Value, role: &str, key: &str) -> Option<&'a Value> {
    if v["role"] == role && v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, role, key))
}

fn any_a11y_key(v: &Value, prefix: &str) -> bool {
    if v["key"].as_str().is_some_and(|k| k.starts_with(prefix)) {
        return true;
    }
    v["children"].as_array().is_some_and(|kids| kids.iter().any(|c| any_a11y_key(c, prefix)))
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) {
    for i in 0..max_frames {
        let anim = rt.frame(1.0 / 60.0);
        if i >= 3 && !anim {
            break;
        }
    }
}

fn rect_close(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|k| (a[k] - b[k]).abs() < 0.5)
}

#[test]
fn standalone_and_virtualized_trailing_pinning_corner_and_zero_rebuilds() {
    struct App {
        table: TableState,
        rows: usize,
        cols: usize,
        lead: usize,
        trail: usize,
        virtual_cols: bool,
        views: Rc<StdCell<usize>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let k = Kit::neutral(true);
        let mut t = Table::new(
            |s: &App| &s.table,
            |s: &mut App| &mut s.table,
            |s: &App| s.rows,
            |_: &App, i| Cow::Owned(format!("r{i}")),
        )
        .name("Trailing")
        .zebra(true)
        .scroll_wide(true)
        .virtual_columns(s.virtual_cols)
        .frozen_columns(s.lead)
        .frozen_trailing_columns(s.trail)
        .virtual_overscan(0.5, 0.25);
        for c in 0..s.cols {
            t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(COL_W));
        }
        let tbl = t.cell(|_: &App, i, col| Cell::text(format!("r{i}:{col}"))).build(s, &k);
        col().size(W, H).child(tbl.h(H))
    }

    // 1. Standalone (virtual_columns = false): all 16 cols mount, last 2 stay pinned right.
    let mut rt_std = Runtime::new(
        App {
            table: TableState::new().key("std"),
            rows: 30,
            cols: 16,
            lead: 0,
            trail: 2,
            virtual_cols: false,
            views: Rc::new(StdCell::new(0)),
        },
        view,
        (W, H),
        Env::new(true, 1.0),
    );
    settle(&mut rt_std, 10);
    assert_eq!(headers(&rt_std).len(), 16);
    for sx in [0.0f32, 400.0, 800.0] {
        rt_std.update(move |_, tx| tx.scroll_to_x("std/viewport", sx));
        settle(&mut rt_std, 8);
        let h14 = header(&rt_std, "c14");
        let h15 = header(&rt_std, "c15");
        assert!((h14.rect[0] - 600.0).abs() < 0.5 && h14.fill.a >= 0.99, "sx={sx} h14={:?}", h14.rect);
        assert!((h15.rect[0] - 700.0).abs() < 0.5 && h15.fill.a >= 0.99, "sx={sx} h15={:?}", h15.rect);
        for fc in ["c14", "c15"] {
            let fh = header(&rt_std, fc);
            for cell in cells_for(&rt_std, fc) {
                assert!((cell.rect[0] - fh.rect[0]).abs() < 0.5 && cell.fill.a >= 0.99);
            }
        }
    }

    // 2. Virtualized + frozen_columns(1) + frozen_trailing_columns(2) across scroll_x = 0, 4000, max.
    let views = Rc::new(StdCell::new(0));
    let mut rt = Runtime::new(
        App {
            table: TableState::new().key("virt"),
            rows: 200,
            cols: 80,
            lead: 1,
            trail: 2,
            virtual_cols: true,
            views: Rc::clone(&views),
        },
        view,
        (W, H),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 10);
    assert!(headers(&rt).len() <= 24, "bounded headers: {}", headers(&rt).len());

    // Small within-band horizontal scroll: zero live_only warnings, then zero view rebuilds.
    rt.wheel_xy(400.0, 180.0, -40.0, 0.0);
    settle(&mut rt, 60);
    assert!(rt.live_only_warnings().is_empty(), "warnings: {:?}", rt.live_only_warnings());
    rt.check_live_only(false);
    let views_before_band = views.get();
    rt.wheel_xy(400.0, 180.0, -40.0, 0.0);
    settle(&mut rt, 60);
    assert_eq!(views.get(), views_before_band, "within-band horizontal scroll triggers 0 rebuilds");

    let max_scroll = 80.0 * COL_W - W;
    for sx in [0.0f32, 4000.0, max_scroll] {
        rt.update(move |_, tx| tx.scroll_to_x("virt/viewport", sx));
        settle(&mut rt, 10);
        assert!(headers(&rt).len() <= 24, "sx={sx} bounded headers: {}", headers(&rt).len());
        let h0 = header(&rt, "c0");
        let h78 = header(&rt, "c78");
        let h79 = header(&rt, "c79");
        assert!(h0.rect[0].abs() < 0.5 && h0.fill.a >= 0.99);
        assert!((h78.rect[0] - 600.0).abs() < 0.5 && h78.fill.a >= 0.99);
        assert!((h79.rect[0] - 700.0).abs() < 0.5 && h79.fill.a >= 0.99);
        for fc in ["c0", "c78", "c79"] {
            let fh = header(&rt, fc);
            let fcells = cells_for(&rt, fc);
            assert!(!fcells.is_empty());
            for cell in &fcells {
                assert!((cell.rect[0] - fh.rect[0]).abs() < 0.5 && cell.fill.a >= 0.99);
            }
        }
        if (sx - 4000.0).abs() < 1.0 {
            let h43 = header(&rt, "c43");
            assert!((h43.rect[0] - 300.0).abs() < 0.5, "c43 aligned at 300 pt: {:?}", h43.rect);
            assert!(!headers(&rt).iter().any(|h| h.key.as_deref() == Some("c10")));
        }
    }

    // 3. Vertical scroll while scrolled horizontally: 0 view rebuilds & two-axis top-right corner.
    rt.update(|_, tx| tx.scroll_to_x("virt/viewport", 4000.0));
    settle(&mut rt, 10);
    let views_before_v = views.get();
    rt.wheel_xy(400.0, 180.0, 0.0, -900.0);
    settle(&mut rt, 90);
    assert_eq!(views.get(), views_before_v, "vertical scroll triggers 0 view rebuilds");
    let corner_tr = header(&rt, "c79");
    let corner_tl = header(&rt, "c0");
    assert!((corner_tr.rect[0] - 700.0).abs() < 0.5 && corner_tr.rect[1].abs() < 0.5, "top-right corner: {:?}", corner_tr.rect);
    assert!(corner_tl.rect[0].abs() < 0.5 && corner_tl.rect[1].abs() < 0.5, "top-left corner: {:?}", corner_tl.rect);
    assert!(rt.live_only_warnings().is_empty(), "warnings: {:?}", rt.live_only_warnings());
}

#[test]
fn z_order_hit_testing_inward_divider_shadow_and_narrow_viewport_rule_order() {
    struct HitApp {
        table: TableState,
        cols: usize,
        lead: usize,
        trail: usize,
        vp_w: f32,
        cell_hits: Vec<String>,
        sort_hits: Vec<String>,
    }

    fn view(s: &HitApp, _: &mut Cx<HitApp>) -> El {
        let k = Kit::neutral(true);
        let mut t = Table::new(
            |s: &HitApp| &s.table,
            |s: &mut HitApp| &mut s.table,
            |_: &HitApp| 6,
            |_: &HitApp, i| Cow::Owned(format!("r{i}")),
        )
        .scroll_wide(true)
        .frozen_columns(s.lead)
        .frozen_trailing_columns(s.trail)
        .on_sort(|s: &mut HitApp, col, _, _| s.sort_hits.push(col.to_owned()));
        for c in 0..s.cols {
            t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(COL_W).sortable());
        }
        let tbl = t
            .cell(|_: &HitApp, _i, col| {
                let cid = col.to_owned();
                Cell::el(el().w_full().h_full().on_press(move |s: &mut HitApp| s.cell_hits.push(cid.clone())))
            })
            .build(s, &k);
        col().size(s.vp_w, 240.0).child(tbl.h(240.0))
    }

    // 1. Wide viewport (500 pt, 10 cols = 1000 pt, max_scroll = 500): hit-testing & inward -1.0 shadow.
    let mut rt = Runtime::new(
        HitApp { table: TableState::new().key("hit"), cols: 10, lead: 1, trail: 2, vp_w: 500.0, cell_hits: Vec::new(), sort_hits: Vec::new() },
        view,
        (500.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 8);
    rt.update(|_, tx| tx.scroll_to_x("hit/viewport", 150.0));
    settle(&mut rt, 8);

    // Click inside trailing frozen c9 (x = 430) over scrolled middle c5: trailing wins both body & header.
    let h9 = header(&rt, "c9");
    let row0 = find(&rt, |e| e.role == "row" && e.key.as_deref() == Some("r0")).remove(0);
    let hdr_y = h9.rect[1] + h9.rect[3] * 0.5;
    let row0_y = row0.rect[1] + row0.rect[3] * 0.5;
    rt.pointer_down(430.0, row0_y);
    rt.pointer_up(430.0, row0_y);
    rt.pointer_down(430.0, hdr_y);
    rt.pointer_up(430.0, hdr_y);
    settle(&mut rt, 4);
    assert_eq!(rt.state.cell_hits, vec!["c9"]);
    assert_eq!(rt.state.sort_hits, vec!["c9"]);

    // Inward -1.0 pt divider shadow on innermost trailing c8 (none on outer c9); fades out at max_scroll.
    let h8 = header(&rt, "c8");
    let h8_sh = rt.presented_pose(&h8.path).expect("c8 hdr pose").shadows().to_vec();
    assert_eq!(h8_sh.len(), 1, "c8 header draws 1 inward divider shadow: {h8_sh:?}");
    assert_eq!(h8_sh[0].x, -1.0);
    assert!(h8_sh[0].color.a > 0.0);
    let c8_cell = cells_for(&rt, "c8").remove(0);
    let c8_sh = rt.presented_pose(&c8_cell.path).expect("c8 cell pose").shadows().to_vec();
    assert_eq!(c8_sh.len(), 1);
    assert_eq!(c8_sh[0].x, -1.0);
    assert!(rt.presented_pose(&h9.path).expect("c9 hdr pose").shadows().is_empty(), "outer trailing col has no divider");

    rt.update(|_, tx| tx.scroll_to_x("hit/viewport", 500.0));
    settle(&mut rt, 8);
    assert!(rt.presented_pose(&header(&rt, "c8").path).expect("c8 pose at max").shadows().is_empty(), "divider fades at max_scroll");
    assert!(rt.presented_pose(&cells_for(&rt, "c8")[0].path).expect("c8 cell at max").shadows().is_empty());

    // 2. Narrow viewport (160 pt, 6 cols = 600 pt): trailing c5 [60..160] wins over leading c0 [0..100],
    //    and header bottom `rule` paints above both frozen header cells.
    let mut nrt = Runtime::new(
        HitApp { table: TableState::new().key("nar"), cols: 6, lead: 1, trail: 1, vp_w: 160.0, cell_hits: Vec::new(), sort_hits: Vec::new() },
        view,
        (160.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut nrt, 8);
    let nh0 = header(&nrt, "c0");
    let nh5 = header(&nrt, "c5");
    assert!(nh0.rect[0].abs() < 0.5 && (nh5.rect[0] - 60.0).abs() < 0.5);
    let nrow0 = find(&nrt, |e| e.role == "row" && e.key.as_deref() == Some("r0")).remove(0);
    let ny = nrow0.rect[1] + nrow0.rect[3] * 0.5;
    let nhy = nh0.rect[1] + nh0.rect[3] * 0.5;

    // Overlap x = 80 hits trailing c5; non-overlap x = 30 hits leading c0.
    for (x, y) in [(80.0, ny), (80.0, nhy), (30.0, ny), (30.0, nhy)] {
        nrt.pointer_down(x, y);
        nrt.pointer_up(x, y);
    }
    settle(&mut nrt, 4);
    assert_eq!(nrt.state.cell_hits, vec!["c5", "c0"]);
    assert_eq!(nrt.state.sort_hits, vec!["c5", "c0"]);

    let c0_idx = nrt.instances.iter().position(|i| i.params[1] == KIND_RECT && rect_close(i.rect, nh0.rect) && i.fill[3] >= 0.99).expect("c0 fill");
    let c5_idx = nrt.instances.iter().position(|i| i.params[1] == KIND_RECT && rect_close(i.rect, nh5.rect) && i.fill[3] >= 0.99).expect("c5 fill");
    let rule_idx = nrt.instances.iter().position(|i| i.params[1] == KIND_RECT && (i.rect[3] - 1.0).abs() < 0.05 && (i.rect[1] - (nh0.rect[3] - 1.0)).abs() < 0.5 && i.rect[2] >= 159.5).expect("header bottom rule");
    assert!(c0_idx < c5_idx && c5_idx < rule_idx, "paint order c0({c0_idx}) < c5({c5_idx}) < rule({rule_idx})");
}

#[test]
fn resize_hide_auto_row_height_rtl_and_accessibility_index_parity() {
    struct FlexApp {
        table: TableState,
        cols: usize,
        lead: usize,
        trail: usize,
        virtual_cols: bool,
        auto_height: bool,
        rtl: bool,
        vp_w: f32,
        notes: Vec<String>,
    }

    fn view(s: &FlexApp, _: &mut Cx<FlexApp>) -> El {
        let k = Kit::neutral(true);
        let mut t = Table::new(
            |s: &FlexApp| &s.table,
            |s: &mut FlexApp| &mut s.table,
            |s: &FlexApp| s.notes.len(),
            |_: &FlexApp, i| Cow::Owned(format!("r{i}")),
        )
        .name("Parity")
        .scroll_wide(true)
        .virtual_columns(s.virtual_cols)
        .frozen_columns(s.lead)
        .frozen_trailing_columns(s.trail)
        .auto_row_height(s.auto_height);
        for c in 0..s.cols {
            t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(COL_W).min(60.0).max(240.0));
        }
        let auto_h = s.auto_height;
        let tbl = t
            .cell(move |s: &FlexApp, i, col| {
                if auto_h && col == "c1" {
                    Cell::el(text(&s.notes[i]).wrap().shrink().min_w(0.0))
                } else {
                    Cell::text(format!("{i}:{col}"))
                }
            })
            .build(s, &k);
        let root = col().size(s.vp_w, 260.0).child(tbl.h(260.0));
        if s.rtl { root.dir(Direction::Rtl) } else { root }
    }

    // 1. Resize (programmatic + drag) and hide_column recompute trailing insets and divider.
    let mut rt = Runtime::new(
        FlexApp {
            table: TableState::new().key("rh"),
            cols: 8,
            lead: 0,
            trail: 2,
            virtual_cols: false,
            auto_height: false,
            rtl: false,
            vp_w: 500.0,
            notes: vec!["a".into(), "b".into()],
        },
        view,
        (500.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 8);
    rt.update(|s, _| s.table.set_column_width("c7", 140.0));
    settle(&mut rt, 30);
    assert!((header(&rt, "c7").rect[0] - 360.0).abs() < 0.5 && (header(&rt, "c6").rect[0] - 260.0).abs() < 0.5);
    assert!((cells_for(&rt, "c6")[0].rect[0] - 260.0).abs() < 0.5);

    let h6 = header(&rt, "c6").rect;
    let edge = h6[0] + h6[2] - 2.0;
    let mid_y = h6[1] + h6[3] * 0.5;
    rt.pointer_down(edge, mid_y);
    rt.pointer_move(edge - 20.0, mid_y);
    rt.pointer_up(edge - 20.0, mid_y);
    settle(&mut rt, 30);
    assert!((header(&rt, "c6").rect[2] - 80.0).abs() < 1.0 && (header(&rt, "c7").rect[2] - 160.0).abs() < 1.0);
    assert!((header(&rt, "c7").rect[0] - 340.0).abs() < 1.0 && (header(&rt, "c6").rect[0] - 260.0).abs() < 1.0);

    rt.update(|s, _| s.table.hide_column("c7"));
    settle(&mut rt, 30);
    let h6_end = header(&rt, "c6");
    let h5_end = header(&rt, "c5");
    assert!((h6_end.rect[0] + h6_end.rect[2] - 500.0).abs() < 1.0, "c6 now flush with right edge: {:?}", h6_end.rect);
    assert!((h5_end.rect[0] + h5_end.rect[2] - h6_end.rect[0]).abs() < 1.0, "c5 pins beside c6");
    assert_eq!(rt.presented_pose(&h5_end.path).expect("c5 pose").shadows()[0].x, -1.0);

    // 2. auto_row_height stretches trailing frozen cell to wrapped row height with opaque fill.
    let mut art = Runtime::new(
        FlexApp {
            table: TableState::new().key("auto"),
            cols: 5,
            lead: 0,
            trail: 1,
            virtual_cols: false,
            auto_height: true,
            rtl: false,
            vp_w: 320.0,
            notes: vec![
                "ok".into(),
                "Long wrapped diagnostic line that must expand row height past default so trailing frozen cells stretch cleanly.".into(),
            ],
        },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut art, 8);
    let r1 = find(&art, |e| e.role == "row" && e.key.as_deref() == Some("r1")).remove(0);
    assert!(r1.rect[3] > 50.0, "wrapped row grew: {:?}", r1.rect);
    let trail_r1 = find(&art, |e| e.role == "gridcell" && e.path.ends_with("/r1/c4")).remove(0);
    assert!((trail_r1.rect[3] - r1.rect[3]).abs() < 0.5 && trail_r1.fill.a >= 0.99);
    assert!((trail_r1.rect[0] - 220.0).abs() < 0.5);

    // 3. Direction::Rtl mirrors trailing frozen columns to physical left and flips divider shadow to +1.0.
    let mut rrt = Runtime::new(
        FlexApp {
            table: TableState::new().key("rtl"),
            cols: 10,
            lead: 1,
            trail: 2,
            virtual_cols: false,
            auto_height: false,
            rtl: true,
            vp_w: 500.0,
            notes: vec!["a".into(), "b".into()],
        },
        view,
        (500.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rrt, 8);
    assert!((header(&rrt, "c0").rect[0] - 400.0).abs() < 0.5, "RTL lead pins right");
    assert!((header(&rrt, "c8").rect[0] - 100.0).abs() < 0.5 && header(&rrt, "c9").rect[0].abs() < 0.5, "RTL trail pins left");
    let rtl_sh = rrt.presented_pose(&header(&rrt, "c8").path).expect("rtl c8 pose").shadows().to_vec();
    assert_eq!(rtl_sh.len(), 1);
    assert_eq!(rtl_sh[0].x, 1.0, "RTL mirrors -1.0 trailing divider shadow to +1.0");
    rrt.update(|_, tx| tx.scroll_to_instant("rtl/viewport", 500.0, 0.0));
    settle(&mut rrt, 6);
    assert!(rrt.presented_pose(&header(&rrt, "c8").path).expect("rtl c8 at end").shadows().is_empty());

    // 4. accessibility_json() 1-based columnIndex parity with virtual_columns + frozen_trailing_columns.
    let mut a11y_rt = Runtime::new(
        FlexApp {
            table: TableState::new().key("a11y"),
            cols: 40,
            lead: 1,
            trail: 2,
            virtual_cols: true,
            auto_height: false,
            rtl: false,
            vp_w: 600.0,
            notes: (0..10).map(|i| format!("row {i}")).collect(),
        },
        view,
        (600.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut a11y_rt, 8);
    a11y_rt.update(|_, tx| tx.scroll_to_x("a11y/viewport", 1500.0));
    settle(&mut a11y_rt, 8);
    let a11y = a11y_rt.accessibility_json();
    assert!(!any_a11y_key(&a11y, "__rune_sp_"));
    let grid = find_a11y(&a11y, "grid", "a11y").expect("grid");
    assert_eq!((&grid["rowCount"], &grid["columnCount"]), (&Value::from(11), &Value::from(40)));
    for (col_key, idx) in [("c0", 1), ("c18", 19), ("c38", 39), ("c39", 40)] {
        let hdr = find_a11y(&a11y, "column-header", col_key).unwrap_or_else(|| panic!("missing header {col_key}"));
        assert_eq!(hdr["columnIndex"], idx);
    }
    let a_row = find_a11y(&a11y, "row", "r0").expect("r0 row");
    for (col_key, idx) in [("c0", 1), ("c18", 19), ("c38", 39), ("c39", 40)] {
        let cell = find_a11y(a_row, "grid-cell", col_key).unwrap_or_else(|| panic!("missing cell {col_key}"));
        assert_eq!(cell["columnIndex"], idx);
    }
}

#[test]
fn rtl_virtual_columns_with_leading_and_trailing_frozen_mounts_visible_cells_at_all_offsets() {
    struct RtlVirtApp {
        table: TableState,
        views: Rc<StdCell<usize>>,
    }

    fn view(s: &RtlVirtApp, _: &mut Cx<RtlVirtApp>) -> El {
        s.views.set(s.views.get() + 1);
        let k = Kit::neutral(true);
        let mut t = Table::new(
            |s: &RtlVirtApp| &s.table,
            |s: &mut RtlVirtApp| &mut s.table,
            |_: &RtlVirtApp| 10,
            |_: &RtlVirtApp, i| Cow::Owned(format!("r{i}")),
        )
        .name("RtlVirt")
        .scroll_wide(true)
        .virtual_columns(true)
        .frozen_columns(1)
        .frozen_trailing_columns(2);
        for c in 0..40 {
            t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(COL_W));
        }
        let tbl = t.cell(|_: &RtlVirtApp, i, col| Cell::text(format!("{i}:{col}"))).build(s, &k);
        col().size(600.0, 260.0).dir(Direction::Rtl).child(tbl.h(260.0))
    }

    let views = Rc::new(StdCell::new(0));
    let mut rt = Runtime::new(
        RtlVirtApp { table: TableState::new().key("rtl-virt"), views: Rc::clone(&views) },
        view,
        (600.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 10);

    let assert_col_at = |rt: &Runtime<RtlVirtApp>, col_id: &str, want_x: f32, opaque: bool, label: &str| {
        let h = header(rt, col_id);
        assert!((h.rect[0] - want_x).abs() < 0.5, "{label} header {col_id}: got {:?}, want x={want_x}", h.rect);
        if opaque {
            assert!(h.fill.a >= 0.99, "{label} header {col_id} opaque fill");
        }
        let cells = cells_for(rt, col_id);
        assert!(!cells.is_empty(), "{label} body cells for {col_id} must be mounted");
        for cell in &cells {
            assert!((cell.rect[0] - want_x).abs() < 0.5, "{label} cell {col_id}: got {:?}, want x={want_x}", cell.rect);
            if opaque {
                assert!(cell.fill.a >= 0.99, "{label} cell {col_id} opaque fill");
            }
        }
    };

    // 1. RTL start (offset = 0, total = 4000, viewport = 600): c0 right, c1..c3 visible middle, c38..c39 left.
    assert!(headers(&rt).len() <= 20, "RTL start bounded headers: {}", headers(&rt).len());
    assert_col_at(&rt, "c0", 500.0, true, "rtl start");
    assert_col_at(&rt, "c1", 400.0, false, "rtl start");
    assert_col_at(&rt, "c2", 300.0, false, "rtl start");
    assert_col_at(&rt, "c3", 200.0, false, "rtl start");
    assert_col_at(&rt, "c38", 100.0, true, "rtl start");
    assert_col_at(&rt, "c39", 0.0, true, "rtl start");
    assert!(!headers(&rt).iter().any(|h| h.key.as_deref() == Some("c35")), "offscreen end col c35 unmounted at RTL start");
    assert_eq!(rt.presented_pose(&header(&rt, "c38").path).expect("rtl start c38 pose").shadows()[0].x, 1.0);
    assert!(rt.live_only_warnings().is_empty(), "warnings: {:?}", rt.live_only_warnings());

    // 2. RTL intermediate (offset = 1500): c16..c18 visible middle at 400/300/200, c0/c38/c39 pinned.
    rt.update(|_, tx| tx.scroll_to_x("rtl-virt/viewport", 1500.0));
    settle(&mut rt, 10);
    assert!(headers(&rt).len() <= 20, "RTL mid bounded headers: {}", headers(&rt).len());
    assert_col_at(&rt, "c0", 500.0, true, "rtl mid");
    assert_col_at(&rt, "c16", 400.0, false, "rtl mid");
    assert_col_at(&rt, "c17", 300.0, false, "rtl mid");
    assert_col_at(&rt, "c18", 200.0, false, "rtl mid");
    assert_col_at(&rt, "c38", 100.0, true, "rtl mid");
    assert_col_at(&rt, "c39", 0.0, true, "rtl mid");
    assert!(!headers(&rt).iter().any(|h| h.key.as_deref() == Some("c2")), "offscreen start col c2 unmounted at RTL mid");
    assert!(!headers(&rt).iter().any(|h| h.key.as_deref() == Some("c35")), "offscreen end col c35 unmounted at RTL mid");

    // Small within-band RTL wheel scroll (+40 pt moves content right -> logical offset 1540) triggers 0 rebuilds.
    rt.wheel_xy(300.0, 130.0, 40.0, 0.0);
    settle(&mut rt, 60);
    assert!(rt.live_only_warnings().is_empty(), "warnings: {:?}", rt.live_only_warnings());
    rt.check_live_only(false);
    let views_before = views.get();
    rt.wheel_xy(300.0, 130.0, 40.0, 0.0);
    settle(&mut rt, 60);
    assert_eq!(views.get(), views_before, "within-band RTL scroll triggers 0 view rebuilds");

    // 3. RTL maximum (offset = 3400): c35..c37 visible middle at 400/300/200, c38/c39 at rest (no stuck shadow).
    rt.update(|_, tx| tx.scroll_to_x("rtl-virt/viewport", 3400.0));
    settle(&mut rt, 10);
    assert!(headers(&rt).len() <= 20, "RTL max bounded headers: {}", headers(&rt).len());
    assert_col_at(&rt, "c0", 500.0, true, "rtl max");
    assert_col_at(&rt, "c35", 400.0, false, "rtl max");
    assert_col_at(&rt, "c36", 300.0, false, "rtl max");
    assert_col_at(&rt, "c37", 200.0, false, "rtl max");
    assert_col_at(&rt, "c38", 100.0, true, "rtl max");
    assert_col_at(&rt, "c39", 0.0, true, "rtl max");
    assert!(!headers(&rt).iter().any(|h| h.key.as_deref() == Some("c2")), "offscreen start col c2 unmounted at RTL max");
    assert!(!headers(&rt).iter().any(|h| h.key.as_deref() == Some("c17")), "offscreen mid col c17 unmounted at RTL max");
    assert!(rt.presented_pose(&header(&rt, "c38").path).expect("rtl max c38 pose").shadows().is_empty());
    assert!(rt.live_only_warnings().is_empty(), "warnings: {:?}", rt.live_only_warnings());
}

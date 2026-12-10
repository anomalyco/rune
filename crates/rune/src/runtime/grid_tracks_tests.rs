//! `El::grid_columns` and `El::grid_place`: columns by a minimum and a share, cells across
//! columns and rows, a spanning cell's height shared among its rows (CSS grid, as Blink lays it).
use super::*;
use crate::{Cx, El, Env, GridTrack, col, el};

fn rect(rt: &Runtime<()>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}")).rect
}

fn run(view: fn(&(), &mut Cx<()>) -> El) -> Runtime<()> {
    let mut rt = Runtime::new((), view, (500.0, 400.0), Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    rt
}

/// Each column its share of the width, none under its minimum, a fixed one its width.
#[test]
fn columns_take_their_share_above_their_minimum() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            el().key("grid").w(400.0).grid_columns(&[GridTrack::new(200.0, 1.0), GridTrack::new(0.0, 1.0), GridTrack::fixed(40.0)])
                .child(el().key("a").h(10.0))
                .child(el().key("b").h(10.0))
                .child(el().key("c").h(10.0)),
        )
    }
    let rt = run(view);
    // 360 to share: 180 each, but the first's minimum is 200, so the second has the rest.
    let (a, b, c) = (rect(&rt, "a"), rect(&rt, "b"), rect(&rt, "c"));
    assert_eq!([a[2], b[2], c[2]], [200.0, 160.0, 40.0]);
    assert_eq!([a[0], b[0], c[0]], [0.0, 200.0, 360.0]);
}

/// A cell over two rows that needs more height than theirs shares it out between them, as a
/// table's merged cell does: the row under it starts halfway down, not after a tall first row.
#[test]
fn a_cell_over_two_rows_shares_its_height_among_them() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            el().key("grid").w(200.0).grid_columns(&[GridTrack::fixed(100.0), GridTrack::fixed(100.0)])
                .child(el().key("tall").h(100.0).grid_place(0, 1, 0, 2))
                .child(el().key("first").h(20.0).grid_place(1, 1, 0, 1))
                .child(el().key("second").h(20.0).grid_place(1, 1, 1, 1)),
        )
    }
    let rt = run(view);
    assert_eq!(rect(&rt, "tall")[1], 0.0);
    assert_eq!(rect(&rt, "first")[1], 0.0);
    assert_eq!(rect(&rt, "second")[1], 50.0, "rows of 50 and 50, not 100 and 20");
    assert_eq!(rect(&rt, "grid")[3], 100.0);
}

/// A cell over two columns is as wide as both; one placed past the last row adds rows.
#[test]
fn a_cell_over_two_columns_is_as_wide_as_both() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            el().key("grid").w(300.0).grid_columns(&[GridTrack::new(0.0, 1.0), GridTrack::new(0.0, 2.0)])
                .child(el().key("head").h(10.0).grid_place(0, 2, 0, 1))
                .child(el().key("left").h(10.0).grid_place(0, 1, 1, 1))
                .child(el().key("right").h(10.0).grid_place(1, 1, 1, 1))
                .child(el().key("later").h(10.0).grid_place(1, 0, 4, 0)),
        )
    }
    let rt = run(view);
    assert_eq!(rect(&rt, "head")[2], 300.0);
    assert_eq!([rect(&rt, "left")[2], rect(&rt, "right")[2]], [100.0, 200.0]);
    let later = rect(&rt, "later");
    assert_eq!((later[0], later[2]), (100.0, 200.0), "a span under 1 is 1");
    assert!(later[1] >= 20.0, "below the rows before it: {later:?}");
}

/// Each row takes its share of the height, none under its minimum, a fixed one its height.
#[test]
fn rows_take_their_share_above_their_minimum() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            el().key("grid").w(200.0).h(400.0).grid_rows(&[
                GridTrack::new(200.0, 1.0),
                GridTrack::new(0.0, 1.0),
                GridTrack::fixed(40.0),
            ])
                .child(el().key("a").w(10.0))
                .child(el().key("b").w(10.0))
                .child(el().key("c").w(10.0)),
        )
    }
    let rt = run(view);
    // 360 to share: 180 each, but the first's minimum is 200, so the second has the rest.
    let (a, b, c) = (rect(&rt, "a"), rect(&rt, "b"), rect(&rt, "c"));
    assert_eq!([a[3], b[3], c[3]], [200.0, 160.0, 40.0]);
    assert_eq!([a[1], b[1], c[1]], [0.0, 200.0, 360.0]);
}

/// Combining `grid_columns` and `equal_rows` (including in-place `set_*` twins) lays out a 2D grid.
#[test]
fn equal_rows_and_two_dimensional_grid_with_span() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut g = el().key("grid").w(300.0).h(180.0)
            .grid_columns(&[GridTrack::fixed(100.0), GridTrack::new(0.0, 1.0)]);
        g.set_equal_rows(3);
        let mut g2 = el().key("grid2").w(100.0).h(100.0);
        g2.set_grid_rows(&[GridTrack::fixed(30.0), GridTrack::new(0.0, 1.0)]);
        col()
            .child(
                g.child(el().key("side").grid_place(0, 1, 0, 2))
                    .child(el().key("top").grid_place(1, 1, 0, 1))
                    .child(el().key("mid").grid_place(1, 1, 1, 1))
                    .child(el().key("bot").grid_place(0, 2, 2, 1)),
            )
            .child(g2.child(el().key("r0")).child(el().key("r1")))
    }
    let rt = run(view);
    assert_eq!(rect(&rt, "side"), [0.0, 0.0, 100.0, 120.0]);
    assert_eq!(rect(&rt, "top"), [100.0, 0.0, 200.0, 60.0]);
    assert_eq!(rect(&rt, "mid"), [100.0, 60.0, 200.0, 60.0]);
    assert_eq!(rect(&rt, "bot"), [0.0, 120.0, 300.0, 60.0]);
    assert_eq!(rect(&rt, "r0")[3], 30.0);
    assert_eq!(rect(&rt, "r1")[3], 70.0);
}

/// `auto_fit_rows` collapses empty trailing tracks while `auto_fill_rows` keeps them.
#[test]
fn auto_fit_and_auto_fill_rows_behave_symmetrically() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut fill_in_place = el().key("fill_ip").w(80.0).h(300.0);
        fill_in_place.set_auto_fill_rows(100.0);
        let mut fit_in_place = el().key("fit_ip").w(80.0).h(300.0);
        fit_in_place.set_auto_fit_rows(100.0);
        crate::row()
            .child(
                el().key("fit").w(80.0).h(300.0).auto_fit_rows(100.0)
                    .child(el().key("fit0"))
                    .child(el().key("fit1")),
            )
            .child(
                el().key("fill").w(80.0).h(300.0).auto_fill_rows(100.0)
                    .child(el().key("fill0"))
                    .child(el().key("fill1")),
            )
            .child(fit_in_place.child(el().key("fip0")).child(el().key("fip1")))
            .child(fill_in_place.child(el().key("lip0")).child(el().key("lip1")))
    }
    let rt = run(view);
    assert_eq!([rect(&rt, "fit0")[3], rect(&rt, "fit1")[3]], [150.0, 150.0]);
    assert_eq!([rect(&rt, "fill0")[3], rect(&rt, "fill1")[3]], [100.0, 100.0]);
    assert_eq!([rect(&rt, "fip0")[3], rect(&rt, "fip1")[3]], [150.0, 150.0]);
    assert_eq!([rect(&rt, "lip0")[3], rect(&rt, "lip1")[3]], [100.0, 100.0]);
}

/// `El::grid_auto_flow` drives column flow as well as sparse vs dense backfill (`RowDense`,
/// `ColumnDense`).
#[test]
fn grid_auto_flow_column_and_dense_packing_place_items_at_exact_cells() {
    use crate::{GridAutoFlow, el};
    use taffy::geometry::Line;
    use taffy::style::GridPlacement;
    use taffy::style_helpers::span;

    fn span_cols(mut e: El, n: u16) -> El {
        e.style.modify_cold(|s| s.grid_column = Line { start: GridPlacement::Auto, end: span(n) });
        e
    }
    fn span_rows(mut e: El, n: u16) -> El {
        e.style.modify_cold(|s| s.grid_row = Line { start: GridPlacement::Auto, end: span(n) });
        e
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let row_grid = |key: &str, flow: GridAutoFlow, prefix: &str| {
            el().key(key).w(200.0)
                .grid_columns(&[GridTrack::fixed(100.0), GridTrack::fixed(100.0)])
                .grid_rows(&[GridTrack::fixed(30.0), GridTrack::fixed(30.0), GridTrack::fixed(30.0)])
                .grid_auto_flow(flow)
                .child(el().key(format!("{prefix}_a")))
                .child(span_cols(el().key(format!("{prefix}_wide")), 2))
                .child(el().key(format!("{prefix}_fill")))
        };
        let col_grid = |key: &str, flow: GridAutoFlow, prefix: &str| {
            el().key(key).size(300.0, 100.0)
                .grid_columns(&[GridTrack::fixed(100.0), GridTrack::fixed(100.0), GridTrack::fixed(100.0)])
                .grid_rows(&[GridTrack::fixed(50.0), GridTrack::fixed(50.0)])
                .grid_auto_flow(flow)
                .child(el().key(format!("{prefix}_a")))
                .child(span_rows(el().key(format!("{prefix}_tall")), 2))
                .child(el().key(format!("{prefix}_fill")))
        };
        col()
            .child(row_grid("rg_sparse", GridAutoFlow::Row, "rs"))
            .child(row_grid("rg_dense", GridAutoFlow::RowDense, "rd"))
            .child(col_grid("cg_sparse", GridAutoFlow::Column, "cs"))
            .child(col_grid("cg_dense", GridAutoFlow::ColumnDense, "cd"))
    }

    let rt = run(view);
    let rel = |grid_k: &str, child_k: &str| {
        let g = rect(&rt, grid_k);
        let c = rect(&rt, child_k);
        [c[0] - g[0], c[1] - g[1], c[2], c[3]]
    };

    assert_eq!(rel("rg_sparse", "rs_wide"), [0.0, 30.0, 200.0, 30.0]);
    assert_eq!(rel("rg_sparse", "rs_fill"), [0.0, 60.0, 100.0, 30.0]);
    assert_eq!(rel("rg_dense", "rd_wide"), [0.0, 30.0, 200.0, 30.0]);
    assert_eq!(rel("rg_dense", "rd_fill"), [100.0, 0.0, 100.0, 30.0]);

    assert_eq!(rel("cg_sparse", "cs_tall"), [100.0, 0.0, 100.0, 100.0]);
    assert_eq!(rel("cg_sparse", "cs_fill"), [200.0, 0.0, 100.0, 50.0]);
    assert_eq!(rel("cg_dense", "cd_tall"), [100.0, 0.0, 100.0, 100.0]);
    assert_eq!(rel("cg_dense", "cd_fill"), [0.0, 50.0, 100.0, 50.0]);
}

/// Mutating `align_content`, `justify_items`, `justify_self`, or `grid_auto_flow` on a memo
/// placeholder root invalidates `memo_reuse` and updates layout immediately.
#[test]
fn memo_reuse_invalidates_when_align_content_justify_or_grid_auto_flow_changes() {
    use crate::{AlignContent, GridAutoFlow, JustifyItems, JustifySelf, memo, row};

    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");

    struct S {
        ac: AlignContent,
        ji: JustifyItems,
        js: JustifySelf,
        flow: GridAutoFlow,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().w(300.0)
            .child(
                memo("m_ac", 0u64, || {
                    row().key("wrap").size(100.0, 100.0).flex_wrap()
                        .child(el().key("w0").size(40.0, 20.0))
                        .child(el().key("w1").size(40.0, 20.0))
                        .child(el().key("w2").size(40.0, 20.0))
                })
                .align_content(s.ac),
            )
            .child(
                memo("m_ji", 0u64, || {
                    el().key("jgrid").w(200.0).equal_columns(2)
                        .child(el().key("ja").size(40.0, 20.0))
                        .child(el().key("jb").size(40.0, 20.0))
                })
                .justify_items(s.ji),
            )
            .child(
                el().key("jsgrid").w(200.0).equal_columns(2).justify_items(JustifyItems::Start)
                    .child(memo("m_js", 0u64, || el().key("js_item").size(40.0, 20.0)).justify_self(s.js)),
            )
            .child(
                memo("m_flow", 0u64, || {
                    el().key("fgrid").size(200.0, 100.0)
                        .grid_columns(&[GridTrack::fixed(100.0), GridTrack::fixed(100.0)])
                        .grid_rows(&[GridTrack::fixed(50.0), GridTrack::fixed(50.0)])
                        .child(el().key("f0"))
                        .child(el().key("f1"))
                })
                .grid_auto_flow(s.flow),
            )
    }

    let mut rt = Runtime::new(
        S {
            ac: AlignContent::Normal,
            ji: JustifyItems::Normal,
            js: JustifySelf::Auto,
            flow: GridAutoFlow::Row,
        },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    let target = |rt: &Runtime<S>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().target
    };
    let rel_y = |rt: &Runtime<S>, parent: &str, child: &str| target(rt, child)[1] - target(rt, parent)[1];
    let rel_x = |rt: &Runtime<S>, parent: &str, child: &str| target(rt, child)[0] - target(rt, parent)[0];

    // Frame 1 matches each memo's built root style so all four commit into the flattened memo cache.
    rt.frame(0.0);
    assert_eq!(rel_y(&rt, "wrap", "w2"), 50.0);
    assert_eq!(rel_x(&rt, "jgrid", "ja"), 0.0);
    assert_eq!(rel_x(&rt, "jsgrid", "js_item"), 0.0);
    assert_eq!((rel_x(&rt, "fgrid", "f1"), rel_y(&rt, "fgrid", "f1")), (100.0, 0.0));

    // Frame 2 mutates only the post-memo placeholder root styles; memo reuse must invalidate.
    rt.update(|s, _| {
        s.ac = AlignContent::End;
        s.ji = JustifyItems::End;
        s.js = JustifySelf::Center;
        s.flow = GridAutoFlow::Column;
    });
    rt.frame(0.0);
    assert_eq!(rel_y(&rt, "wrap", "w2"), 80.0);
    assert_eq!(rel_x(&rt, "jgrid", "ja"), 60.0);
    assert_eq!(rel_x(&rt, "jsgrid", "js_item"), 30.0);
    assert_eq!((rel_x(&rt, "fgrid", "f1"), rel_y(&rt, "fgrid", "f1")), (0.0, 50.0));

    // Frame 3 restores defaults cleanly.
    rt.update(|s, _| {
        s.ac = AlignContent::Normal;
        s.ji = JustifyItems::Normal;
        s.js = JustifySelf::Auto;
        s.flow = GridAutoFlow::Row;
    });
    rt.frame(0.0);
    assert_eq!(rel_y(&rt, "wrap", "w2"), 50.0);
    assert_eq!(rel_x(&rt, "jgrid", "ja"), 0.0);
    assert_eq!(rel_x(&rt, "jsgrid", "js_item"), 0.0);
    assert_eq!((rel_x(&rt, "fgrid", "f1"), rel_y(&rt, "fgrid", "f1")), (100.0, 0.0));
}

/// `[auto, 1fr]` columns size column 0 to its widest child and give remaining width to column 1
/// (for both `El::grid_columns` and in-place `El::set_grid_columns`).
#[test]
fn intrinsic_auto_and_fr_columns_size_to_widest_child_and_give_rest_to_fr() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut in_place = el().key("ip").w(300.0);
        in_place.set_grid_columns(&[GridTrack::auto(), GridTrack::fr(1.0)]);
        col()
            .child(
                el().key("grid").w(300.0).grid_columns(&[GridTrack::auto(), GridTrack::fr(1.0)])
                    .child(el().key("l0").size(60.0, 20.0))
                    .child(el().key("v0").h(20.0))
                    .child(el().key("l1").size(120.0, 20.0))
                    .child(el().key("v1").h(20.0)),
            )
            .child(
                in_place
                    .child(el().key("ip0").size(90.0, 20.0))
                    .child(el().key("ip1").h(20.0)),
            )
    }
    let rt = run(view);
    assert_eq!(rect(&rt, "l0"), [0.0, 0.0, 60.0, 20.0]);
    assert_eq!(rect(&rt, "v0"), [120.0, 0.0, 180.0, 20.0]);
    assert_eq!(rect(&rt, "l1"), [0.0, 20.0, 120.0, 20.0]);
    assert_eq!(rect(&rt, "v1"), [120.0, 20.0, 180.0, 20.0]);

    let g = rect(&rt, "ip");
    let ip0 = rect(&rt, "ip0");
    let ip1 = rect(&rt, "ip1");
    assert_eq!([ip0[0] - g[0], ip0[2]], [0.0, 90.0]);
    assert_eq!([ip1[0] - g[0], ip1[2]], [90.0, 210.0]);
}

/// `min_content`, `max_content`, and `fit_content(max)` resolve intrinsic track widths and clamp
/// `fit_content` between `min-content` and `max-content`.
#[test]
fn intrinsic_min_content_max_content_and_fit_content_columns() {
    fn wrapped_chips(key: &str) -> El {
        crate::row().key(key).flex_wrap()
            .child(el().size(50.0, 20.0))
            .child(el().size(50.0, 20.0))
            .child(el().size(50.0, 20.0))
    }
    fn grid_case(gkey: &str, c0: &str, c1: &str, track: GridTrack) -> El {
        el().key(gkey).w(300.0).grid_columns(&[track, GridTrack::fr(1.0)])
            .child(wrapped_chips(c0))
            .child(el().key(c1).h(20.0))
    }
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .child(grid_case("g_min", "min_c0", "min_c1", GridTrack::min_content()))
            .child(grid_case("g_max", "max_c0", "max_c1", GridTrack::max_content()))
            .child(grid_case("g_fit_mid", "fm_c0", "fm_c1", GridTrack::fit_content(100.0)))
            .child(grid_case("g_fit_hi", "fh_c0", "fh_c1", GridTrack::fit_content(200.0)))
            .child(grid_case("g_fit_lo", "fl_c0", "fl_c1", GridTrack::fit_content(30.0)))
    }
    let rt = run(view);
    for (c0, c1, w0, h0) in [
        ("min_c0", "min_c1", 50.0, 60.0),
        ("max_c0", "max_c1", 150.0, 20.0),
        ("fm_c0", "fm_c1", 100.0, 40.0),
        ("fh_c0", "fh_c1", 150.0, 20.0),
        ("fl_c0", "fl_c1", 50.0, 60.0),
    ] {
        let r0 = rect(&rt, c0);
        let r1 = rect(&rt, c1);
        assert_eq!((r0[0], r0[2], r0[3]), (0.0, w0, h0), "{c0}: {r0:?}");
        assert_eq!((r1[0], r1[2]), (w0, 300.0 - w0), "{c1}: {r1:?}");
    }
}

/// Intrinsic `grid_rows`, `GridTrack::minmax` with intrinsic bounds, `fr` vs `minmax(0, fr)`,
/// non-finite sanitization, and `El`/`Node` size budgets.
#[test]
fn intrinsic_grid_rows_minmax_and_sanitization() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 144, "Node must remain 144 bytes");
    assert_eq!(GridTrack::default(), GridTrack::fixed(0.0));
    assert_eq!(GridTrack::fixed(40.0), GridTrack::new(40.0, 0.0));
    assert_ne!(GridTrack::auto(), GridTrack::fixed(0.0));
    assert_ne!(GridTrack::fr(1.0), GridTrack::new(0.0, 1.0));

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .child(
                el().key("rgrid").size(200.0, 200.0)
                    .grid_rows(&[GridTrack::auto(), GridTrack::fr(1.0), GridTrack::min_content()])
                    .child(el().key("r0").h(40.0))
                    .child(el().key("r1"))
                    .child(el().key("r2").h(30.0)),
            )
            .child(
                el().key("mm_small").w(300.0)
                    .grid_columns(&[GridTrack::minmax(GridTrack::fixed(80.0), GridTrack::max_content()), GridTrack::fr(1.0)])
                    .child(el().key("mms0").size(40.0, 20.0))
                    .child(el().key("mms1").h(20.0)),
            )
            .child(
                el().key("mm_big").w(300.0)
                    .grid_columns(&[GridTrack::minmax(GridTrack::fixed(80.0), GridTrack::max_content()), GridTrack::fr(1.0)])
                    .child(el().key("mmb0").size(120.0, 20.0))
                    .child(el().key("mmb1").h(20.0)),
            )
            .child(
                el().key("zero_fr").w(100.0)
                    .grid_columns(&[GridTrack::new(0.0, 1.0), GridTrack::fixed(70.0)])
                    .child(el().size(50.0, 20.0))
                    .child(el().key("zf1").h(20.0)),
            )
            .child(
                el().key("min_fr").w(100.0)
                    .grid_columns(&[GridTrack::minmax(GridTrack::min_content(), GridTrack::fr(1.0)), GridTrack::fixed(70.0)])
                    .child(el().size(50.0, 20.0))
                    .child(el().key("mf1").h(20.0)),
            )
            .child(
                el().key("auto_fr").w(100.0)
                    .grid_columns(&[GridTrack::fr(1.0), GridTrack::fixed(70.0)])
                    .child(el().size(50.0, 20.0))
                    .child(el().key("af1").h(20.0)),
            )
            .child(
                el().key("san").w(200.0)
                    .grid_columns(&[
                        GridTrack::fit_content(-10.0),
                        GridTrack::fit_content(f32::NAN),
                        GridTrack::fr(-2.0),
                        GridTrack::fr(f32::INFINITY),
                        GridTrack::minmax(GridTrack::fixed(-5.0), GridTrack::fr(f32::NAN)),
                    ])
                    .child(el().key("s0").h(10.0))
                    .child(el().key("s1").h(10.0))
                    .child(el().key("s2").h(10.0))
                    .child(el().key("s3").h(10.0))
                    .child(el().key("s4").h(10.0)),
            )
    }

    let rt = run(view);
    let rg = rect(&rt, "rgrid");
    assert_eq!((rect(&rt, "r0")[1] - rg[1], rect(&rt, "r0")[3]), (0.0, 40.0));
    assert_eq!((rect(&rt, "r1")[1] - rg[1], rect(&rt, "r1")[3]), (40.0, 130.0));
    assert_eq!((rect(&rt, "r2")[1] - rg[1], rect(&rt, "r2")[3]), (170.0, 30.0));

    assert_eq!((rect(&rt, "mms1")[0], rect(&rt, "mms1")[2]), (80.0, 220.0));
    assert_eq!((rect(&rt, "mmb1")[0], rect(&rt, "mmb1")[2]), (120.0, 180.0));

    assert_eq!(rect(&rt, "zf1")[0], 30.0, "minmax(0, 1fr) shrinks below content");
    assert_eq!(rect(&rt, "mf1")[0], 50.0, "minmax(min-content, 1fr) respects content min");
    assert_eq!(rect(&rt, "af1")[0], 50.0, "1fr (= minmax(auto, 1fr)) respects content min");

    for key in ["s0", "s1", "s2", "s3", "s4"] {
        let r = rect(&rt, key);
        assert!(r.iter().all(|v| v.is_finite()), "non-finite layout for {key}: {r:?}");
    }
}

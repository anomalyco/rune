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

#![forbid(unsafe_code)]

use crate::prelude::*;
use crate::{
    BaselineLayoutStore, CompactStyle, DetailedGridInfo, DetailedGridItemsInfo, DetailedGridTracksInfo, LayoutStore,
    SlotId,
};
use taffy::geometry::Size;
use taffy::style::{AvailableSpace, Display, FlexDirection, RepetitionCount, Style};
use taffy::tree::{Baselines, LayoutOutput};

fn layout_compact(store: &mut LayoutStore, grid_style: CompactStyle, count: usize, width: f32) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut kids = Vec::with_capacity(count);
    for i in 0..count {
        let cm = store.begin_children();
        let mut cs = CompactStyle::rune_base(FlexDirection::Column);
        cs.set_height(length(60.0));
        let (slot, _) = store.sync_node(10 + i as u64, (i + 1) as u32, cs, None, false, cm, false);
        kids.push(slot);
    }
    for &k in &kids {
        store.push_child(k);
    }
    let (root, _) = store.sync_node(1, 0, grid_style, None, false, mark, false);
    store.finish_flatten();
    store.compute_layout(
        root,
        Size { width: AvailableSpace::Definite(width), height: AvailableSpace::Definite(400.0) },
        |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO),
    );
    (root, kids)
}

fn layout_baseline(store: &mut BaselineLayoutStore, grid_style: CompactStyle, count: usize, width: f32) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut kids = Vec::with_capacity(count);
    for i in 0..count {
        let cm = store.begin_children();
        let mut cs = CompactStyle::rune_base(FlexDirection::Column);
        cs.set_height(length(60.0));
        let (slot, _) = store.sync_node(10 + i as u64, (i + 1) as u32, cs, None, false, cm, false);
        kids.push(slot);
    }
    for &k in &kids {
        store.push_child(k);
    }
    let (root, _) = store.sync_node(1, 0, grid_style, None, false, mark, false);
    store.finish_flatten();
    store.compute_layout(
        root,
        Size { width: AvailableSpace::Definite(width), height: AvailableSpace::Definite(400.0) },
        |inputs, _, style| LayoutOutput::from_outer_size(crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO).size),
    );
    (root, kids)
}

#[test]
fn auto_fit_and_auto_fill_columns_round_trip_and_match_baseline() {
    for (count, apply) in [
        (RepetitionCount::AutoFit, CompactStyle::set_auto_fit_columns as fn(&mut CompactStyle, f32)),
        (RepetitionCount::AutoFill, CompactStyle::set_auto_fill_columns as fn(&mut CompactStyle, f32)),
    ] {
        let mut cs = CompactStyle::rune_base(FlexDirection::Row);
        apply(&mut cs, 240.0);
        let expected = Style {
            display: Display::Grid,
            grid_template_columns: vec![repeat(count, vec![minmax(length(240.0), fr(1.0))])],
            ..CompactStyle::rune_base(FlexDirection::Row).to_style()
        };
        assert_eq!(cs.display(), Display::Grid);
        assert_eq!(cs.to_style(), expected);
        assert_eq!(CompactStyle::from_style(expected.clone()), cs);
        assert!(cs == expected);

        for bad in [0.0, -24.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut fb = CompactStyle::rune_base(FlexDirection::Row);
            apply(&mut fb, bad);
            assert_eq!(fb.display(), Display::Grid);
            assert_eq!(fb.to_style().grid_template_columns, vec![fr(1.0)]);
        }

        // Scroll wrapper extraction keeps grid display and auto-repeat tracks on the inner style.
        let mut wrapped = cs.clone();
        wrapped.set_width(length(980.0));
        let outer = wrapped.take_box_placement();
        assert_eq!(outer.display(), Display::Flex);
        assert_eq!(wrapped.display(), Display::Grid);
        assert_eq!(wrapped.to_style().grid_template_columns, expected.grid_template_columns);
    }

    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();
    for (mode_fit, items) in [(true, 5usize), (true, 2), (false, 2)] {
        for width in [980.0_f32, 500.0, 1200.0, 180.0] {
            let mut style = CompactStyle::rune_base(FlexDirection::Row);
            style.set_width(length(width));
            style.set_gap(12.0, 12.0);
            if mode_fit {
                style.set_auto_fit_columns(240.0);
            } else {
                style.set_auto_fill_columns(240.0);
            }
            let (cr, ck) = layout_compact(&mut comp, style.clone(), items, width);
            let (br, bk) = layout_baseline(&mut base, style, items, width);
            assert_eq!(comp.box_layout(cr), base.box_layout(br), "root mismatch at w={width}");
            for i in 0..items {
                assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "child {i} mismatch at w={width}");
            }
        }
    }
}

fn layout_compact_rows(
    store: &mut LayoutStore,
    grid_style: CompactStyle,
    count: usize,
    width: f32,
    height: f32,
) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut kids = Vec::with_capacity(count);
    for i in 0..count {
        let cm = store.begin_children();
        let cs = CompactStyle::rune_base(FlexDirection::Column);
        let (slot, _) = store.sync_node(10 + i as u64, (i + 1) as u32, cs, None, false, cm, false);
        kids.push(slot);
    }
    for &k in &kids {
        store.push_child(k);
    }
    let (root, _) = store.sync_node(1, 0, grid_style, None, false, mark, false);
    store.finish_flatten();
    store.compute_layout(
        root,
        Size { width: AvailableSpace::Definite(width), height: AvailableSpace::Definite(height) },
        |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO),
    );
    (root, kids)
}

fn layout_baseline_rows(
    store: &mut BaselineLayoutStore,
    grid_style: CompactStyle,
    count: usize,
    width: f32,
    height: f32,
) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut kids = Vec::with_capacity(count);
    for i in 0..count {
        let cm = store.begin_children();
        let cs = CompactStyle::rune_base(FlexDirection::Column);
        let (slot, _) = store.sync_node(10 + i as u64, (i + 1) as u32, cs, None, false, cm, false);
        kids.push(slot);
    }
    for &k in &kids {
        store.push_child(k);
    }
    let (root, _) = store.sync_node(1, 0, grid_style, None, false, mark, false);
    store.finish_flatten();
    store.compute_layout(
        root,
        Size { width: AvailableSpace::Definite(width), height: AvailableSpace::Definite(height) },
        |inputs, _, style| LayoutOutput::from_outer_size(crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO).size),
    );
    (root, kids)
}

#[test]
fn auto_fit_and_auto_fill_rows_round_trip_and_match_baseline() {
    for (count, apply) in [
        (RepetitionCount::AutoFit, CompactStyle::set_auto_fit_rows as fn(&mut CompactStyle, f32)),
        (RepetitionCount::AutoFill, CompactStyle::set_auto_fill_rows as fn(&mut CompactStyle, f32)),
    ] {
        let mut cs = CompactStyle::rune_base(FlexDirection::Column);
        apply(&mut cs, 100.0);
        let expected = Style {
            display: Display::Grid,
            grid_template_rows: vec![repeat(count, vec![minmax(length(100.0), fr(1.0))])],
            ..CompactStyle::rune_base(FlexDirection::Column).to_style()
        };
        assert_eq!(cs.display(), Display::Grid);
        assert_eq!(cs.to_style(), expected);
        assert_eq!(CompactStyle::from_style(expected.clone()), cs);
        assert!(cs == expected);

        for bad in [0.0, -24.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut fb = CompactStyle::rune_base(FlexDirection::Column);
            apply(&mut fb, bad);
            assert_eq!(fb.display(), Display::Grid);
            assert_eq!(fb.to_style().grid_template_rows, vec![fr(1.0)]);
        }

        let mut wrapped = cs.clone();
        wrapped.set_height(length(600.0));
        let outer = wrapped.take_box_placement();
        assert_eq!(outer.display(), Display::Flex);
        assert_eq!(wrapped.display(), Display::Grid);
        assert_eq!(wrapped.to_style().grid_template_rows, expected.grid_template_rows);
    }

    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();
    for (mode_fit, items) in [(true, 5usize), (true, 2), (false, 2)] {
        for height in [980.0_f32, 500.0, 1200.0, 180.0] {
            let mut style = CompactStyle::rune_base(FlexDirection::Column);
            style.set_width(length(200.0));
            style.set_height(length(height));
            style.set_gap(12.0, 12.0);
            if mode_fit {
                style.set_auto_fit_rows(240.0);
            } else {
                style.set_auto_fill_rows(240.0);
            }
            let (cr, ck) = layout_compact_rows(&mut comp, style.clone(), items, 200.0, height);
            let (br, bk) = layout_baseline_rows(&mut base, style, items, 200.0, height);
            assert_eq!(comp.box_layout(cr), base.box_layout(br), "root mismatch at h={height}");
            for i in 0..items {
                assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "child {i} mismatch at h={height}");
            }
        }
    }

    // With h=300 and min_height=100 (3 tracks fit) and 2 children:
    // auto-fit collapses the empty 3rd track (2 rows of 150); auto-fill preserves it (2 rows of 100).
    let mut fit_style = CompactStyle::rune_base(FlexDirection::Column);
    fit_style.set_width(length(120.0));
    fit_style.set_height(length(300.0));
    fit_style.set_auto_fit_rows(100.0);
    let (_, fit_kids) = layout_compact_rows(&mut comp, fit_style, 2, 120.0, 300.0);
    assert_eq!(comp.box_layout(fit_kids[0]).h, 150.0);
    assert_eq!(comp.box_layout(fit_kids[1]).y, 150.0);
    assert_eq!(comp.box_layout(fit_kids[1]).h, 150.0);

    let mut fill_style = CompactStyle::rune_base(FlexDirection::Column);
    fill_style.set_width(length(120.0));
    fill_style.set_height(length(300.0));
    fill_style.set_auto_fill_rows(100.0);
    let (_, fill_kids) = layout_compact_rows(&mut comp, fill_style, 2, 120.0, 300.0);
    assert_eq!(comp.box_layout(fill_kids[0]).h, 100.0);
    assert_eq!(comp.box_layout(fill_kids[1]).y, 100.0);
    assert_eq!(comp.box_layout(fill_kids[1]).h, 100.0);
}

#[test]
fn equal_rows_and_grid_rows_round_trip_sanitize_and_match_baseline() {
    let mut eq0 = CompactStyle::rune_base(FlexDirection::Row);
    eq0.set_equal_rows(0);
    assert_eq!(eq0.display(), Display::Grid);
    assert_eq!(eq0.to_style().grid_template_rows, vec![fr(1.0)]);

    let mut eq3 = CompactStyle::rune_base(FlexDirection::Row);
    eq3.set_equal_rows(3);
    assert_eq!(eq3.to_style().grid_template_rows, vec![fr(1.0); 3]);
    assert_eq!(CompactStyle::from_style(eq3.to_style()), eq3);

    let mut sanitized = CompactStyle::rune_base(FlexDirection::Row);
    sanitized.set_grid_rows(&[
        (40.0, 0.0),
        (80.0, 1.0),
        (-10.0, 2.0),
        (f32::NAN, -3.0),
        (f32::INFINITY, f32::NAN),
        (12.0, f32::INFINITY),
    ]);
    assert_eq!(
        sanitized.to_style().grid_template_rows,
        vec![
            length(40.0),
            minmax(length(80.0), fr(1.0)),
            minmax(length(0.0), fr(2.0)),
            length(0.0),
            length(0.0),
            length(12.0),
        ]
    );

    // Setting columns and rows in either order preserves both axes.
    let mut a = CompactStyle::rune_base(FlexDirection::Row);
    a.set_width(length(300.0));
    a.set_height(length(240.0));
    a.set_grid_columns(&[(100.0, 0.0), (0.0, 1.0)]);
    a.set_grid_rows(&[(40.0, 0.0), (0.0, 2.0)]);

    let mut b = CompactStyle::rune_base(FlexDirection::Row);
    b.set_width(length(300.0));
    b.set_height(length(240.0));
    b.set_grid_rows(&[(40.0, 0.0), (0.0, 2.0)]);
    b.set_grid_columns(&[(100.0, 0.0), (0.0, 1.0)]);
    assert_eq!(a, b);
    assert_eq!(CompactStyle::from_style(a.to_style()), a);

    let mut wrapped = a.clone();
    let outer = wrapped.take_box_placement();
    assert_eq!(outer.display(), Display::Flex);
    assert_eq!(wrapped.display(), Display::Grid);
    assert_eq!(wrapped.to_style().grid_template_columns, a.to_style().grid_template_columns);
    assert_eq!(wrapped.to_style().grid_template_rows, a.to_style().grid_template_rows);

    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();
    let (cr, ck) = layout_compact_rows(&mut comp, a.clone(), 4, 300.0, 240.0);
    let (br, bk) = layout_baseline_rows(&mut base, a, 4, 300.0, 240.0);
    assert_eq!(comp.box_layout(cr), base.box_layout(br));
    for i in 0..4 {
        assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "cell {i}");
    }
    assert_eq!((comp.box_layout(ck[0]).w, comp.box_layout(ck[0]).h), (100.0, 40.0));
    assert_eq!((comp.box_layout(ck[1]).x, comp.box_layout(ck[1]).w), (100.0, 200.0));
    assert_eq!((comp.box_layout(ck[2]).y, comp.box_layout(ck[2]).h), (40.0, 200.0));
    assert_eq!((comp.box_layout(ck[3]).x, comp.box_layout(ck[3]).y), (100.0, 40.0));
}

#[test]
fn detailed_grid_info_reports_tracks_items_and_clears_when_stale() {
    let mut grid_style = CompactStyle::rune_base(FlexDirection::Row);
    grid_style.set_width(length(310.0));
    grid_style.set_height(length(150.0));
    grid_style.set_gap(10.0, 10.0);
    grid_style.set_grid_columns(&[(100.0, 0.0), (0.0, 1.0)]);
    grid_style.set_grid_rows(&[(40.0, 0.0), (0.0, 1.0)]);

    let placements = [(0, 1, 0, 2), (1, 1, 0, 1), (1, 1, 1, 1)];
    let sync_pair = |comp: &mut LayoutStore, base: &mut BaselineLayoutStore, root_style: CompactStyle, count: usize| {
        comp.begin_commit();
        let cm = comp.begin_children();
        let mut ckids = Vec::with_capacity(count);
        for (i, &(c, cs, r, rs)) in placements.iter().take(count).enumerate() {
            let lm = comp.begin_children();
            let mut st = CompactStyle::rune_base(FlexDirection::Column);
            st.set_grid_place(c, cs, r, rs);
            let (slot, _) = comp.sync_node(100 + i as u64, (i + 1) as u32, st, None, false, lm, false);
            ckids.push(slot);
        }
        for k in ckids {
            comp.push_child(k);
        }
        let (cr, _) = comp.sync_node(1, 0, root_style.clone(), None, false, cm, false);
        comp.finish_flatten();

        base.begin_commit();
        let bm = base.begin_children();
        let mut bkids = Vec::with_capacity(count);
        for (i, &(c, cs, r, rs)) in placements.iter().take(count).enumerate() {
            let lm = base.begin_children();
            let mut st = CompactStyle::rune_base(FlexDirection::Column);
            st.set_grid_place(c, cs, r, rs);
            let (slot, _) = base.sync_node(100 + i as u64, (i + 1) as u32, st, None, false, lm, false);
            bkids.push(slot);
        }
        for k in bkids {
            base.push_child(k);
        }
        let (br, _) = base.sync_node(1, 0, root_style, None, false, bm, false);
        base.finish_flatten();
        (cr, br)
    };

    let room = Size { width: AvailableSpace::Definite(310.0), height: AvailableSpace::Definite(150.0) };
    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();
    let (cr, br) = sync_pair(&mut comp, &mut base, grid_style.clone(), 3);
    assert!(comp.detailed_grid_info(cr).is_none());
    assert!(base.detailed_grid_info(br).is_none());

    comp.compute_layout(cr, room, |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO));
    base.compute_layout(br, room, |inputs, _, style| {
        LayoutOutput::from_outer_size(crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO).size)
    });

    let c_info: &DetailedGridInfo = comp.detailed_grid_info(cr).expect("compact grid info");
    let b_info: &DetailedGridInfo = base.detailed_grid_info(br).expect("baseline grid info");
    assert_eq!(c_info, b_info);

    let cols: &DetailedGridTracksInfo = &c_info.columns;
    let rows: &DetailedGridTracksInfo = &c_info.rows;
    assert_eq!(cols.explicit_tracks, 2);
    assert_eq!(rows.explicit_tracks, 2);
    assert_eq!(cols.positions, vec![Line { start: 0.0, end: 100.0 }, Line { start: 110.0, end: 310.0 }]);
    assert_eq!(rows.positions, vec![Line { start: 0.0, end: 40.0 }, Line { start: 50.0, end: 150.0 }]);
    assert_eq!(
        c_info.items,
        vec![
            DetailedGridItemsInfo { row_start: 1, row_end: 3, column_start: 1, column_end: 2 },
            DetailedGridItemsInfo { row_start: 1, row_end: 2, column_start: 2, column_end: 3 },
            DetailedGridItemsInfo { row_start: 2, row_end: 3, column_start: 2, column_end: 3 },
        ]
    );

    // Transitioning away from Display::Grid clears stale grid info in both stores.
    let (cr, br) = sync_pair(&mut comp, &mut base, CompactStyle::rune_base(FlexDirection::Row), 3);
    assert!(comp.detailed_grid_info(cr).is_none());
    assert!(base.detailed_grid_info(br).is_none());

    // Restoring grid and then removing all children clears stale grid info.
    let (cr, br) = sync_pair(&mut comp, &mut base, grid_style.clone(), 2);
    comp.compute_layout(cr, room, |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO));
    base.compute_layout(br, room, |inputs, _, style| {
        LayoutOutput::from_outer_size(crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO).size)
    });
    assert!(comp.detailed_grid_info(cr).is_some());
    assert!(base.detailed_grid_info(br).is_some());

    let (cr, br) = sync_pair(&mut comp, &mut base, grid_style.clone(), 0);
    assert!(comp.detailed_grid_info(cr).is_none());
    assert!(base.detailed_grid_info(br).is_none());

    // In-place style replacement away from Display::Grid also clears stale grid info.
    let (cr, br) = sync_pair(&mut comp, &mut base, grid_style, 1);
    comp.compute_layout(cr, room, |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO));
    base.compute_layout(br, room, |inputs, _, style| {
        LayoutOutput::from_outer_size(crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO).size)
    });
    assert!(comp.detailed_grid_info(cr).is_some());
    assert!(base.detailed_grid_info(br).is_some());

    comp.set_style_and_mark_ancestors(cr, CompactStyle::rune_base(FlexDirection::Column), std::iter::empty());
    base.set_style_and_mark_ancestors(br, CompactStyle::rune_base(FlexDirection::Column), std::iter::empty());
    assert!(comp.detailed_grid_info(cr).is_none());
    assert!(base.detailed_grid_info(br).is_none());
}

#[test]
fn contain_round_trips_collapses_inline_and_suppresses_baseline() {
    let mut cs = CompactStyle::rune_base(FlexDirection::Row);
    assert_eq!(cs.contain(), Contain::NONE);
    assert_eq!(cs.heap_bytes(), 0);
    cs.set_contain(Contain::NONE);
    assert_eq!(cs.heap_bytes(), 0);

    for flag in [Contain::LAYOUT, Contain::PAINT, Contain::CONTENT] {
        cs.set_contain(flag);
        assert_eq!(cs.contain(), flag);
        assert!(cs.heap_bytes() > 0);
        let expected = Style {
            contain: flag,
            ..CompactStyle::rune_base(FlexDirection::Row).to_style()
        };
        assert_eq!(cs.to_style(), expected);
        assert_eq!(CompactStyle::from_style(expected.clone()), cs);
        assert!(cs == expected);

        let mut wrapped = cs.clone();
        let outer = wrapped.take_box_placement();
        assert_eq!(outer.contain(), Contain::NONE);
        assert_eq!(wrapped.contain(), flag);
    }

    cs.set_contain(Contain::NONE);
    assert_eq!(cs.contain(), Contain::NONE);
    assert_eq!(cs.heap_bytes(), 0);

    // Layout containment suppresses the container's baseline; paint-only containment keeps it.
    let measure_baseline = |contain: Contain| -> Option<f32> {
        let mut store = LayoutStore::new();
        store.begin_commit();
        let mark = store.begin_children();
        let lm = store.begin_children();
        let (leaf, _) = store.sync_node(2, 1, CompactStyle::rune_base(FlexDirection::Row), Some(1), false, lm, false);
        store.push_child(leaf);
        let mut root_style = CompactStyle::rune_base(FlexDirection::Row);
        root_style.set_contain(contain);
        let (root, _) = store.sync_node(1, 0, root_style, None, false, mark, false);
        store.finish_flatten();
        store.compute_layout(
            root,
            Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent },
            |_, _, _| {
                let mut out = LayoutOutput::from_outer_size(Size { width: 40.0, height: 20.0 });
                out.baselines = Baselines::from_first(Some(14.5));
                out
            },
        );
        store.first_baseline(root)
    };

    assert_eq!(measure_baseline(Contain::NONE), Some(14.5));
    assert_eq!(measure_baseline(Contain::PAINT), Some(14.5));
    assert_eq!(measure_baseline(Contain::LAYOUT), None);
    assert_eq!(measure_baseline(Contain::CONTENT), None);
}

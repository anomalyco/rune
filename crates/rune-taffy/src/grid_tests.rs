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

    // Default mode skips DetailedGridInfo when the grid has no out-of-flow children.
    comp.compute_layout(cr, room, |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO));
    assert!(comp.detailed_grid_info(cr).is_none());

    // Inspector opt-in invalidates warm layouts automatically and retains DetailedGridInfo.
    comp.set_retain_grid_info(true);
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

fn layout_compact_custom(
    store: &mut LayoutStore,
    root_style: CompactStyle,
    children: &[CompactStyle],
    room: Size<AvailableSpace>,
) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut kids = Vec::with_capacity(children.len());
    for (i, cs) in children.iter().enumerate() {
        let cm = store.begin_children();
        let (slot, _) = store.sync_node(10 + i as u64, (i + 1) as u32, cs.clone(), None, false, cm, false);
        kids.push(slot);
    }
    for &k in &kids {
        store.push_child(k);
    }
    let (root, _) = store.sync_node(1, 0, root_style, None, false, mark, false);
    store.finish_flatten();
    store.compute_layout(root, room, |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO));
    (root, kids)
}

fn layout_baseline_custom(
    store: &mut BaselineLayoutStore,
    root_style: CompactStyle,
    children: &[CompactStyle],
    room: Size<AvailableSpace>,
) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut kids = Vec::with_capacity(children.len());
    for (i, cs) in children.iter().enumerate() {
        let cm = store.begin_children();
        let (slot, _) = store.sync_node(10 + i as u64, (i + 1) as u32, cs.clone(), None, false, cm, false);
        kids.push(slot);
    }
    for &k in &kids {
        store.push_child(k);
    }
    let (root, _) = store.sync_node(1, 0, root_style, None, false, mark, false);
    store.finish_flatten();
    store.compute_layout(root, room, |inputs, _, style| {
        LayoutOutput::from_outer_size(crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO).size)
    });
    (root, kids)
}

#[test]
fn align_content_justify_items_justify_self_and_grid_auto_flow_round_trip_and_match_baseline() {
    // 1. align_content stays inline (0 heap bytes) and syncs with cold extra when present.
    let mut ac = CompactStyle::rune_base(FlexDirection::Row);
    assert_eq!(ac.align_content(), AlignContent::NORMAL);
    assert_eq!(ac.heap_bytes(), 0);
    for val in [
        AlignContent::START,
        AlignContent::END,
        AlignContent::FLEX_START,
        AlignContent::FLEX_END,
        AlignContent::CENTER,
        AlignContent::STRETCH,
        AlignContent::SPACE_BETWEEN,
        AlignContent::SPACE_EVENLY,
        AlignContent::SPACE_AROUND,
        AlignContent::NORMAL,
    ] {
        ac.set_align_content(val);
        assert_eq!(ac.align_content(), val);
        assert_eq!(ac.heap_bytes(), 0);
        let expected = Style { align_content: val, ..CompactStyle::rune_base(FlexDirection::Row).to_style() };
        assert_eq!(ac.to_style(), expected);
        assert_eq!(CompactStyle::from_style(expected.clone()), ac);
        assert!(ac == expected);
    }

    // Mutating align_content after spilling to cold extra keeps both inline byte and Box<Style> in sync.
    let mut cold_ac = CompactStyle::rune_base(FlexDirection::Row);
    cold_ac.set_equal_columns(2);
    cold_ac.set_align_content(AlignContent::CENTER);
    assert_eq!(cold_ac.align_content(), AlignContent::CENTER);
    assert_eq!(cold_ac.to_style().align_content, AlignContent::CENTER);
    let mut cold_ac_other = cold_ac.clone();
    cold_ac_other.set_align_content(AlignContent::END);
    assert_ne!(cold_ac, cold_ac_other);

    // 2. justify_items, justify_self, and grid_auto_flow round-trip, collapse back to 0 heap bytes,
    // and split cleanly across take_box_placement.
    let mut ji = CompactStyle::rune_base(FlexDirection::Row);
    ji.set_justify_items(JustifyItems::NORMAL);
    assert_eq!(ji.heap_bytes(), 0);
    ji.set_justify_items(JustifyItems::CENTER);
    assert_eq!(ji.justify_items(), JustifyItems::CENTER);
    assert!(ji.heap_bytes() > 0);
    assert_ne!(ji, CompactStyle::rune_base(FlexDirection::Row));
    let mut ji_wrap = ji.clone();
    let ji_outer = ji_wrap.take_box_placement();
    assert_eq!(ji_outer.justify_items(), JustifyItems::NORMAL);
    assert_eq!(ji_wrap.justify_items(), JustifyItems::CENTER);
    ji.set_justify_items(JustifyItems::NORMAL);
    assert_eq!(ji.heap_bytes(), 0);
    assert_eq!(ji, CompactStyle::rune_base(FlexDirection::Row));

    let mut js = CompactStyle::rune_base(FlexDirection::Row);
    js.set_justify_self(None);
    assert_eq!(js.heap_bytes(), 0);
    js.set_justify_self(Some(JustifySelf::END));
    assert_eq!(js.justify_self(), Some(JustifySelf::END));
    assert!(js.heap_bytes() > 0);
    assert_ne!(js, CompactStyle::rune_base(FlexDirection::Row));
    let mut js_wrap = js.clone();
    let js_outer = js_wrap.take_box_placement();
    assert_eq!(js_outer.justify_self(), Some(JustifySelf::END));
    assert_eq!(js_wrap.justify_self(), None);
    js.set_justify_self(None);
    assert_eq!(js.heap_bytes(), 0);
    assert_eq!(js, CompactStyle::rune_base(FlexDirection::Row));

    let mut flow = CompactStyle::rune_base(FlexDirection::Row);
    flow.set_grid_auto_flow(GridAutoFlow::Row);
    assert_eq!(flow.heap_bytes(), 0);
    for f in [GridAutoFlow::Column, GridAutoFlow::RowDense, GridAutoFlow::ColumnDense] {
        flow.set_grid_auto_flow(f);
        assert_eq!(flow.grid_auto_flow(), f);
        assert!(flow.heap_bytes() > 0);
        let expected = Style { grid_auto_flow: f, ..CompactStyle::rune_base(FlexDirection::Row).to_style() };
        assert_eq!(flow.to_style(), expected);
        assert_eq!(CompactStyle::from_style(expected.clone()), flow);
        assert!(flow == expected);
        let mut fw = flow.clone();
        let f_outer = fw.take_box_placement();
        assert_eq!(f_outer.grid_auto_flow(), GridAutoFlow::Row);
        assert_eq!(fw.grid_auto_flow(), f);
    }
    flow.set_grid_auto_flow(GridAutoFlow::Row);
    assert_eq!(flow.heap_bytes(), 0);
    assert_eq!(flow, CompactStyle::rune_base(FlexDirection::Row));

    // 3. Wrapped flex align_content matches BaselineLayoutStore with exact coordinates.
    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();
    let room = Size { width: AvailableSpace::Definite(200.0), height: AvailableSpace::Definite(200.0) };
    let mut item = CompactStyle::rune_base(FlexDirection::Row);
    item.set_width(length(40.0));
    item.set_height(length(20.0));
    let flex_kids = vec![item.clone(), item.clone(), item.clone(), item];
    for (mode, y0, y1) in [
        (AlignContent::STRETCH, 0.0, 50.0),
        (AlignContent::START, 0.0, 20.0),
        (AlignContent::END, 60.0, 80.0),
        (AlignContent::CENTER, 30.0, 50.0),
        (AlignContent::SPACE_BETWEEN, 0.0, 80.0),
        (AlignContent::SPACE_AROUND, 15.0, 65.0),
        (AlignContent::SPACE_EVENLY, 20.0, 60.0),
    ] {
        let mut parent = CompactStyle::rune_base(FlexDirection::Row);
        parent.set_width(length(100.0));
        parent.set_height(length(100.0));
        parent.set_flex_wrap(FlexWrap::Wrap);
        parent.set_align_content(mode);
        let (cr, ck) = layout_compact_custom(&mut comp, parent.clone(), &flex_kids, room);
        let (br, bk) = layout_baseline_custom(&mut base, parent, &flex_kids, room);
        assert_eq!(comp.box_layout(cr), base.box_layout(br), "{mode:?} root");
        for i in 0..4 {
            assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "{mode:?} child {i}");
        }
        assert_eq!(comp.box_layout(ck[0]).y, y0, "{mode:?} line 1");
        assert_eq!(comp.box_layout(ck[2]).y, y1, "{mode:?} line 2");
    }

    // 4. Grid justify_items & justify_self match BaselineLayoutStore.
    let mut grid = CompactStyle::rune_base(FlexDirection::Row);
    grid.set_width(length(200.0));
    grid.set_equal_columns(2);
    grid.set_justify_items(JustifyItems::END);
    let mut c0 = CompactStyle::rune_base(FlexDirection::Row);
    c0.set_width(length(40.0));
    c0.set_height(length(20.0));
    let mut c1 = c0.clone();
    c1.set_justify_self(Some(JustifySelf::START));
    let mut c2 = c0.clone();
    c2.set_justify_self(Some(JustifySelf::CENTER));
    let mut c3 = CompactStyle::rune_base(FlexDirection::Row);
    c3.set_height(length(20.0));
    c3.set_justify_self(Some(JustifySelf::STRETCH));
    let grid_kids = [c0, c1, c2, c3];
    let (cr, ck) = layout_compact_custom(&mut comp, grid.clone(), &grid_kids, room);
    let (br, bk) = layout_baseline_custom(&mut base, grid, &grid_kids, room);
    assert_eq!(comp.box_layout(cr), base.box_layout(br));
    for i in 0..4 {
        assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "justify child {i}");
    }
    assert_eq!((comp.box_layout(ck[0]).x, comp.box_layout(ck[0]).w), (60.0, 40.0));
    assert_eq!((comp.box_layout(ck[1]).x, comp.box_layout(ck[1]).w), (100.0, 40.0));
    assert_eq!((comp.box_layout(ck[2]).x, comp.box_layout(ck[2]).w), (30.0, 40.0));
    assert_eq!((comp.box_layout(ck[3]).x, comp.box_layout(ck[3]).w), (100.0, 100.0));

    // 5. Grid auto flow: Row vs RowDense and Column vs ColumnDense backfill holes identically to baseline.
    let mut wide_span = CompactStyle::rune_base(FlexDirection::Row);
    wide_span.modify_cold(|s| s.grid_column = Line { start: GridPlacement::Auto, end: span(2) });
    let row_kids = [
        CompactStyle::rune_base(FlexDirection::Row),
        wide_span,
        CompactStyle::rune_base(FlexDirection::Row),
    ];
    for (flow_mode, fill_xy) in [(GridAutoFlow::Row, (0.0, 80.0)), (GridAutoFlow::RowDense, (100.0, 0.0))] {
        let mut g = CompactStyle::rune_base(FlexDirection::Row);
        g.set_width(length(200.0));
        g.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
        g.set_grid_rows(&[(40.0, 0.0), (40.0, 0.0), (40.0, 0.0)]);
        g.set_grid_auto_flow(flow_mode);
        let (cr, ck) = layout_compact_custom(&mut comp, g.clone(), &row_kids, room);
        let (br, bk) = layout_baseline_custom(&mut base, g, &row_kids, room);
        assert_eq!(comp.box_layout(cr), base.box_layout(br), "{flow_mode:?} root");
        for i in 0..3 {
            assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "{flow_mode:?} child {i}");
        }
        assert_eq!((comp.box_layout(ck[2]).x, comp.box_layout(ck[2]).y), fill_xy, "{flow_mode:?} fill");
    }

    let mut tall_span = CompactStyle::rune_base(FlexDirection::Row);
    tall_span.modify_cold(|s| s.grid_row = Line { start: GridPlacement::Auto, end: span(2) });
    let col_kids = [
        CompactStyle::rune_base(FlexDirection::Row),
        tall_span,
        CompactStyle::rune_base(FlexDirection::Row),
    ];
    let col_room = Size { width: AvailableSpace::Definite(300.0), height: AvailableSpace::Definite(100.0) };
    for (flow_mode, fill_xy) in [(GridAutoFlow::Column, (200.0, 0.0)), (GridAutoFlow::ColumnDense, (0.0, 50.0))] {
        let mut g = CompactStyle::rune_base(FlexDirection::Row);
        g.set_width(length(300.0));
        g.set_height(length(100.0));
        g.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0), (100.0, 0.0)]);
        g.set_grid_rows(&[(50.0, 0.0), (50.0, 0.0)]);
        g.set_grid_auto_flow(flow_mode);
        let (cr, ck) = layout_compact_custom(&mut comp, g.clone(), &col_kids, col_room);
        let (br, bk) = layout_baseline_custom(&mut base, g, &col_kids, col_room);
        assert_eq!(comp.box_layout(cr), base.box_layout(br), "{flow_mode:?} root");
        for i in 0..3 {
            assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "{flow_mode:?} child {i}");
        }
        assert_eq!((comp.box_layout(ck[2]).x, comp.box_layout(ck[2]).y), fill_xy, "{flow_mode:?} fill");
    }
}

#[test]
fn intrinsic_grid_tracks_round_trip_and_match_baseline() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(core::mem::size_of::<CompactStyle>(), 48);
    assert!(core::mem::size_of::<CompactStyle>() <= 48);

    let cols = [
        auto(),
        min_content(),
        max_content(),
        fit_content(length(100.0)),
        fr(1.0),
        minmax(MinTrackSizingFunction::min_content(), MaxTrackSizingFunction::fr(2.0)),
    ];
    let rows = [auto(), fr(1.0), min_content()];

    let mut a = CompactStyle::rune_base(FlexDirection::Row);
    a.set_grid_column_tracks(&cols);
    a.set_grid_row_tracks(&rows);

    let mut b = CompactStyle::rune_base(FlexDirection::Row);
    b.set_grid_row_tracks(&rows);
    b.set_grid_column_tracks(&cols);
    assert_eq!(a, b);
    assert_eq!(a.display(), Display::Grid);
    assert_eq!(CompactStyle::from_style(a.to_style()), a);
    assert_eq!(
        a.to_style().grid_template_columns,
        cols.into_iter().map(GridTemplateComponent::Single).collect::<Vec<_>>()
    );
    assert_eq!(
        a.to_style().grid_template_rows,
        rows.into_iter().map(GridTemplateComponent::Single).collect::<Vec<_>>()
    );

    let mut wrapped = a.clone();
    let outer = wrapped.take_box_placement();
    assert_eq!(outer.display(), Display::Flex);
    assert_eq!(wrapped.display(), Display::Grid);
    assert_eq!(wrapped.to_style().grid_template_columns, a.to_style().grid_template_columns);
    assert_eq!(wrapped.to_style().grid_template_rows, a.to_style().grid_template_rows);

    // `[auto, 1fr]` columns size col 0 to its widest child and give remaining width to col 1.
    let mut grid = CompactStyle::rune_base(FlexDirection::Row);
    grid.set_width(length(300.0));
    grid.set_grid_column_tracks(&[auto(), fr(1.0)]);

    let mut c0 = CompactStyle::rune_base(FlexDirection::Row);
    c0.set_width(length(60.0));
    c0.set_height(length(20.0));
    let mut c1 = CompactStyle::rune_base(FlexDirection::Row);
    c1.set_height(length(20.0));
    let mut c2 = CompactStyle::rune_base(FlexDirection::Row);
    c2.set_width(length(120.0));
    c2.set_height(length(20.0));
    let mut c3 = CompactStyle::rune_base(FlexDirection::Row);
    c3.set_height(length(20.0));

    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();
    let room = Size { width: AvailableSpace::Definite(300.0), height: AvailableSpace::Definite(200.0) };
    let kids = [c0, c1, c2, c3];
    let (cr, ck) = layout_compact_custom(&mut comp, grid.clone(), &kids, room);
    let (br, bk) = layout_baseline_custom(&mut base, grid, &kids, room);
    assert_eq!(comp.box_layout(cr), base.box_layout(br));
    for i in 0..4 {
        assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "cell {i}");
    }
    assert_eq!((comp.box_layout(ck[0]).x, comp.box_layout(ck[0]).w), (0.0, 60.0));
    assert_eq!((comp.box_layout(ck[1]).x, comp.box_layout(ck[1]).w), (120.0, 180.0));
    assert_eq!((comp.box_layout(ck[2]).x, comp.box_layout(ck[2]).w), (0.0, 120.0));
    assert_eq!((comp.box_layout(ck[3]).x, comp.box_layout(ck[3]).w), (120.0, 180.0));

    // `[auto, 1fr, min-content]` rows distribute vertical space identically to baseline.
    let mut rgrid = CompactStyle::rune_base(FlexDirection::Row);
    rgrid.set_width(length(200.0));
    rgrid.set_height(length(200.0));
    rgrid.set_grid_row_tracks(&[auto(), fr(1.0), min_content()]);
    let mut r0 = CompactStyle::rune_base(FlexDirection::Row);
    r0.set_height(length(40.0));
    let r1 = CompactStyle::rune_base(FlexDirection::Row);
    let mut r2 = CompactStyle::rune_base(FlexDirection::Row);
    r2.set_height(length(30.0));
    let rkids = [r0, r1, r2];
    let (cr, ck) = layout_compact_custom(&mut comp, rgrid.clone(), &rkids, room);
    let (br, bk) = layout_baseline_custom(&mut base, rgrid, &rkids, room);
    assert_eq!(comp.box_layout(cr), base.box_layout(br));
    for i in 0..3 {
        assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "row {i}");
    }
    assert_eq!((comp.box_layout(ck[0]).y, comp.box_layout(ck[0]).h), (0.0, 40.0));
    assert_eq!((comp.box_layout(ck[1]).y, comp.box_layout(ck[1]).h), (40.0, 130.0));
    assert_eq!((comp.box_layout(ck[2]).y, comp.box_layout(ck[2]).h), (170.0, 30.0));
}
#[test]
fn expand_explicit_axis_fifty_column_repeat_and_mixed_tracks_match_baseline_bit_exact() {
    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();

    // 1. 50-column `repeat(50, minmax(12px, 1fr))` with 100 items and gaps.
    let repeat_grid = CompactStyle::from_style(Style {
        display: Display::Grid,
        size: Size { width: length(1200.0), height: auto() },
        gap: Size { width: length(4.0), height: length(6.0) },
        grid_template_columns: vec![repeat(RepetitionCount::Count(50), vec![minmax(length(12.0), fr(1.0))])],
        grid_template_rows: vec![repeat(RepetitionCount::Count(2), vec![length(24.0)])],
        ..Style::DEFAULT
    });
    let mut kids = Vec::with_capacity(100);
    for i in 0..100 {
        let mut cell = CompactStyle::rune_base(FlexDirection::Column);
        cell.set_height(length(18.0 + (i % 5) as f32));
        kids.push(cell);
    }
    let room = Size {
        width: AvailableSpace::Definite(1200.0),
        height: AvailableSpace::Definite(400.0),
    };
    let (cr, ck) = layout_compact_custom(&mut comp, repeat_grid.clone(), &kids, room);
    let (br, bk) = layout_baseline_custom(&mut base, repeat_grid, &kids, room);
    assert!(comp.scratch.heap_bytes() > 0, "50-column repeat grid must use fast scratch path");
    assert_eq!(comp.box_layout(cr), base.box_layout(br));
    for i in 0..kids.len() {
        assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "repeat50 cell {i}");
    }

    // 2. Mixed explicit columns and rows combining single tracks and multi-track repeats.
    let mixed_grid = CompactStyle::from_style(Style {
        display: Display::Grid,
        size: Size { width: length(900.0), height: auto() },
        gap: Size { width: length(5.0), height: length(3.0) },
        grid_template_columns: vec![
            length(20.0),
            repeat(RepetitionCount::Count(10), vec![fr(1.0), length(16.0)]),
            length(40.0),
            repeat(RepetitionCount::Count(5), vec![auto()]),
        ],
        grid_template_rows: vec![
            length(18.0),
            repeat(RepetitionCount::Count(2), vec![length(22.0), auto()]),
        ],
        ..Style::DEFAULT
    });
    let mut mkids = Vec::with_capacity(54);
    for i in 0..54 {
        let mut cell = CompactStyle::rune_base(FlexDirection::Row);
        cell.set_width(length(14.0 + (i % 7) as f32 * 3.0));
        cell.set_height(length(12.0 + (i % 4) as f32 * 2.0));
        mkids.push(cell);
    }
    let mroom = Size {
        width: AvailableSpace::Definite(900.0),
        height: AvailableSpace::Definite(400.0),
    };
    let (cr2, ck2) = layout_compact_custom(&mut comp, mixed_grid.clone(), &mkids, mroom);
    let (br2, bk2) = layout_baseline_custom(&mut base, mixed_grid, &mkids, mroom);
    assert_eq!(comp.box_layout(cr2), base.box_layout(br2));
    for i in 0..mkids.len() {
        assert_eq!(comp.box_layout(ck2[i]), base.box_layout(bk2[i]), "mixed cell {i}");
    }
}

#[test]
fn css_grid_hook_registers_from_setters_and_matches_baseline_with_oof() {
    let mut grid = CompactStyle::rune_base(FlexDirection::Row);
    grid.set_width(length(320.0));
    grid.set_height(length(140.0));
    grid.set_grid_columns(&[(80.0, 0.0), (0.0, 1.0)]);
    grid.set_grid_rows(&[(40.0, 0.0), (0.0, 1.0)]);
    assert!(
        crate::view::css_grid_hook_registered(),
        "CSS Grid setters must register CSS_GRID_HOOK"
    );

    let mut c0 = CompactStyle::rune_base(FlexDirection::Column);
    c0.set_height(length(40.0));
    let mut c1 = CompactStyle::rune_base(FlexDirection::Column);
    c1.set_height(length(40.0));
    let mut c2 = CompactStyle::rune_base(FlexDirection::Column);
    c2.set_height(length(60.0));
    let mut oof = CompactStyle::rune_base(FlexDirection::Row);
    oof.set_absolute_inset(taffy::geometry::Rect {
        left: length(10.0),
        top: length(12.0),
        right: auto(),
        bottom: auto(),
    });
    oof.set_width(length(50.0));
    oof.set_height(length(20.0));
    let kids = [c0, c1, c2, oof];

    let room = Size {
        width: AvailableSpace::Definite(320.0),
        height: AvailableSpace::Definite(140.0),
    };
    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();
    let (cr, ck) = layout_compact_custom(&mut comp, grid.clone(), &kids, room);
    let (br, bk) = layout_baseline_custom(&mut base, grid, &kids, room);

    assert_eq!(comp.box_layout(cr), base.box_layout(br));
    for i in 0..kids.len() {
        assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "hooked grid child {i}");
    }
    assert!(
        comp.last_computed_nodes() > kids.len(),
        "CSS_GRID_HOOK must propagate computed_nodes back to LayoutStore (got {})",
        comp.last_computed_nodes()
    );
}

#[test]
fn block_layout_hook_registers_from_set_display_and_matches_baseline() {
    for mode in [Display::Block, Display::FlowRoot] {
        let mut container = CompactStyle::rune_base(FlexDirection::Row);
        container.set_width(length(240.0));
        container.set_display(mode);
        assert_eq!(container.display(), mode);
        assert!(
            crate::view::block_layout_hook_registered(),
            "CompactStyle::set_display({mode:?}) must register BLOCK_LAYOUT_HOOK"
        );

        let mut c0 = CompactStyle::rune_base(FlexDirection::Column);
        c0.set_display(Display::Block);
        c0.set_height(length(28.0));
        c0.set_margin_bottom(10.0);
        let mut c1 = CompactStyle::rune_base(FlexDirection::Column);
        c1.set_display(Display::Block);
        c1.set_height(length(36.0));
        c1.set_margin_top(14.0);
        let kids = [c0, c1];
        let room = Size {
            width: AvailableSpace::Definite(240.0),
            height: AvailableSpace::Definite(200.0),
        };
        let mut comp = LayoutStore::new();
        let mut base = BaselineLayoutStore::new();
        let (cr, ck) = layout_compact_custom(&mut comp, container.clone(), &kids, room);
        let (br, bk) = layout_baseline_custom(&mut base, container, &kids, room);

        assert_eq!(comp.box_layout(cr), base.box_layout(br), "{mode:?} root");
        for i in 0..kids.len() {
            assert_eq!(comp.box_layout(ck[i]), base.box_layout(bk[i]), "{mode:?} child {i}");
        }
        assert!(
            comp.last_computed_nodes() > kids.len(),
            "BLOCK_LAYOUT_HOOK must propagate computed_nodes (got {})",
            comp.last_computed_nodes()
        );
    }
}

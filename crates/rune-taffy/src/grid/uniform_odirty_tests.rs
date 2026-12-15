#![forbid(unsafe_code)]

use taffy::tree::LayoutOutput;

use crate::prelude::*;
use crate::store::rect_bits;
use crate::view::{grid_oof_scanned_children, reset_grid_oof_scanned_children};
use crate::{BaselineLayoutStore, LayoutStore};

use super::{
    reset_uniform_grid_hits, uniform_grid_cache_hits, uniform_grid_hits,
    uniform_grid_incremental_hits, uniform_grid_validated_children,
};

fn assert_box_bit_eq(a: BoxLayout, b: BoxLayout, label: &str) {
    assert_eq!(
        a.x.to_bits(),
        b.x.to_bits(),
        "{label}.x ({} vs {})",
        a.x,
        b.x
    );
    assert_eq!(
        a.y.to_bits(),
        b.y.to_bits(),
        "{label}.y ({} vs {})",
        a.y,
        b.y
    );
    assert_eq!(
        a.w.to_bits(),
        b.w.to_bits(),
        "{label}.w ({} vs {})",
        a.w,
        b.w
    );
    assert_eq!(
        a.h.to_bits(),
        b.h.to_bits(),
        "{label}.h ({} vs {})",
        a.h,
        b.h
    );
    assert_eq!(
        a.inset.map(f32::to_bits),
        b.inset.map(f32::to_bits),
        "{label}.inset ({:?} vs {:?})",
        a.inset,
        b.inset
    );
}

fn layout_baseline_flat(
    store: &mut BaselineLayoutStore,
    grid_style: CompactStyle,
    kids: &[CompactStyle],
    room: Size<AvailableSpace>,
) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut slots = Vec::with_capacity(kids.len());
    for (i, cs) in kids.iter().enumerate() {
        let cm = store.begin_children();
        let (slot, _) = store.sync_node(
            10 + i as u64,
            (i + 1) as u32,
            cs.clone(),
            None,
            false,
            cm,
            false,
        );
        slots.push(slot);
    }
    for &s in &slots {
        store.push_child(s);
    }
    let (root, _) = store.sync_node(1, 0, grid_style, None, false, mark, false);
    store.finish_flatten();
    store.compute_layout(root, room, |inputs, _, style| {
        LayoutOutput::from_outer_size(
            crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO).size,
        )
    });
    (root, slots)
}

fn sync_flat_grid(
    store: &mut LayoutStore,
    grid_style: CompactStyle,
    kids: &[(u64, CompactStyle)],
    children_dirty: bool,
    room: Size<AvailableSpace>,
) -> (SlotId, Vec<SlotId>) {
    store.begin_commit();
    let mark = store.begin_children();
    let mut slots = Vec::with_capacity(kids.len());
    let mut any_dirty = children_dirty;
    for (i, (k, cs)) in kids.iter().enumerate() {
        let cm = store.begin_children();
        let (slot, d) = store.sync_node(*k, (i + 1) as u32, cs.clone(), None, false, cm, false);
        any_dirty |= d;
        slots.push(slot);
    }
    for &s in &slots {
        store.push_child(s);
    }
    let (root, _) = store.sync_node(1, 0, grid_style, None, false, mark, any_dirty);
    store.finish_flatten();
    store.compute_layout(root, room, |inputs, _, style| {
        crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO)
    });
    (root, slots)
}

fn assert_grid_matches_cold(
    comp: &mut LayoutStore,
    cr: SlotId,
    ck: &[SlotId],
    grid_style: CompactStyle,
    kids: &[(u64, CompactStyle)],
    room: Size<AvailableSpace>,
    label: &str,
) {
    let mut cold = LayoutStore::new();
    let (cold_r, cold_k) = sync_flat_grid(&mut cold, grid_style.clone(), kids, true, room);
    let mut base = BaselineLayoutStore::new();
    let styles: Vec<CompactStyle> = kids.iter().map(|(_, s)| s.clone()).collect();
    let (br, bk) = layout_baseline_flat(&mut base, grid_style, &styles, room);
    assert_box_bit_eq(
        comp.box_layout(cr),
        cold.box_layout(cold_r),
        &format!("{label}-cold-root"),
    );
    assert_box_bit_eq(
        comp.box_layout(cr),
        base.box_layout(br),
        &format!("{label}-base-root"),
    );
    assert_eq!(
        comp.first_baseline(cr).map(f32::to_bits),
        cold.first_baseline(cold_r).map(f32::to_bits),
        "{label}-baseline"
    );
    let comp_ov = comp
        .cached_root_scrollable_overflow(cr, room)
        .expect("comp root must hold cached PerformLayout entry");
    let cold_ov = cold
        .cached_root_scrollable_overflow(cold_r, room)
        .expect("cold root must hold cached PerformLayout entry");
    assert_eq!(
        rect_bits(comp_ov),
        rect_bits(cold_ov),
        "{label}-scrollable-overflow ({comp_ov:?} vs {cold_ov:?})"
    );
    for i in 0..ck.len() {
        assert_box_bit_eq(
            comp.box_layout(ck[i]),
            cold.box_layout(cold_k[i]),
            &format!("{label}-cold-cell-{i}"),
        );
        assert_box_bit_eq(
            comp.box_layout(ck[i]),
            base.box_layout(bk[i]),
            &format!("{label}-base-cell-{i}"),
        );
    }
}

#[test]
fn odirty_uniform_grid_4000_cells_2_mutated_matches_cold_solve_bit_for_bit() {
    crate::register_css_grid_layout();
    let cols = 50usize;
    let rows = 80usize;
    let cell_count = cols * rows;
    let mut grid_style = CompactStyle::rune_base(FlexDirection::Column);
    grid_style.set_grid_columns(&[(64.0, 0.0); 50]);
    grid_style.set_gap(2.0, 2.0);
    grid_style.set_pad_top(4.0);
    grid_style.set_pad_bottom(8.0);
    let make_cell = |pad_x: f32, w: f32| {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(w));
        s.set_height(length(28.0));
        s.set_pad_left(pad_x);
        s.set_pad_right(pad_x);
        s
    };
    let room = Size {
        width: AvailableSpace::Definite(3300.0),
        height: AvailableSpace::Definite(2500.0),
    };
    let mut kids: Vec<(u64, CompactStyle)> = (0..cell_count)
        .map(|i| (100 + i as u64, make_cell(4.0, 64.0)))
        .collect();
    let mut comp = LayoutStore::new();

    reset_uniform_grid_hits();
    reset_grid_oof_scanned_children();
    let (r0, k0) = sync_flat_grid(&mut comp, grid_style.clone(), &kids, true, room);
    assert_eq!(uniform_grid_hits(), 1);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_eq!(uniform_grid_validated_children(), cell_count as u64);
    assert_eq!(grid_oof_scanned_children(), cell_count as u64);
    assert_grid_matches_cold(
        &mut comp,
        r0,
        &k0,
        grid_style.clone(),
        &kids,
        room,
        "4000-cold",
    );

    // Mutate 2 of 4,000 cells across 10 consecutive frames; verify O(dirty) validation, O(dirty)
    // OOF scan skip, and full box + baseline + scrollable-overflow parity on EVERY frame.
    for frame in 0..10usize {
        let a = frame % 5;
        let b = 2000 + frame;
        kids[a].1 = make_cell(if frame % 2 == 0 { 6.0 } else { 4.0 }, 60.0);
        kids[b].1 = make_cell(if frame % 2 == 0 { 7.0 } else { 4.0 }, 62.0);
        reset_uniform_grid_hits();
        reset_grid_oof_scanned_children();
        let (rf, kf) = sync_flat_grid(&mut comp, grid_style.clone(), &kids, false, room);
        assert_eq!(
            uniform_grid_incremental_hits(),
            1,
            "frame {frame} must hit incremental path"
        );
        assert!(
            uniform_grid_validated_children() <= 4,
            "frame {frame} validated {} children (expected <= 4)",
            uniform_grid_validated_children()
        );
        assert!(
            grid_oof_scanned_children() <= 4,
            "frame {frame} OOF-scanned {} children (expected <= 4, not {cell_count})",
            grid_oof_scanned_children()
        );
        assert_eq!(uniform_grid_cache_hits(), 0);
        assert_grid_matches_cold(
            &mut comp,
            rf,
            &kf,
            grid_style.clone(),
            &kids,
            room,
            &format!("4000-warm-{frame}"),
        );
    }
}

#[test]
fn odirty_uniform_grid_overflow_sole_extremum_shrink_falls_back_bit_exact() {
    crate::register_css_grid_layout();
    let mut grid_style = CompactStyle::from_style(Style {
        display: Display::Grid,
        gap: Size {
            width: length(4.0),
            height: length(4.0),
        },
        ..Style::DEFAULT
    });
    grid_style.set_grid_columns(&[(40.0, 0.0); 3]);

    let cell_style = || {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(40.0));
        s.set_height(length(24.0));
        s
    };
    let leaf_style = |w: f32, h: f32| {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(w));
        s.set_height(length(h));
        s
    };
    let room = Size {
        width: AvailableSpace::Definite(300.0),
        height: AvailableSpace::Definite(300.0),
    };

    let build = |store: &mut LayoutStore, leaf_dims: &[(f32, f32)]| -> (SlotId, Vec<SlotId>) {
        store.begin_commit();
        let rm = store.begin_children();
        let mut cells = Vec::with_capacity(leaf_dims.len());
        let mut any_dirty = false;
        for (i, &(lw, lh)) in leaf_dims.iter().enumerate() {
            let lm = store.begin_children();
            let (ls, ld) = store.sync_node(
                1000 + i as u64,
                (1 + i * 2 + 1) as u32,
                leaf_style(lw, lh),
                None,
                false,
                lm,
                false,
            );
            let cm = store.begin_children();
            store.push_child(ls);
            let (cs, cd) = store.sync_node(
                100 + i as u64,
                (1 + i * 2) as u32,
                cell_style(),
                None,
                false,
                cm,
                ld,
            );
            any_dirty |= cd;
            cells.push(cs);
        }
        for &c in &cells {
            store.push_child(c);
        }
        let (root, _) = store.sync_node(1, 0, grid_style.clone(), None, false, rm, any_dirty);
        store.finish_flatten();
        store.compute_layout(root, room, |inputs, _, style| {
            crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO)
        });
        (root, cells)
    };

    // 3x3 grid: cell 2 (col 2, row 0) is the sole rightmost extremum (overflows to +150);
    // cell 6 (col 0, row 2) is the sole bottommost extremum (overflows to +150).
    let mut dims = vec![(20.0, 20.0); 9];
    dims[2] = (150.0, 20.0);
    dims[6] = (20.0, 150.0);

    let mut comp = LayoutStore::new();
    let (r0, _) = build(&mut comp, &dims);
    let mut cold0 = LayoutStore::new();
    let (cr0, _) = build(&mut cold0, &dims);
    let ov0 = comp.cached_root_scrollable_overflow(r0, room).unwrap();
    let cov0 = cold0.cached_root_scrollable_overflow(cr0, room).unwrap();
    assert_eq!(
        rect_bits(ov0),
        rect_bits(cov0),
        "initial sole extremum overflow"
    );
    assert!(ov0.right > 200.0 && ov0.bottom > 180.0);

    // Shrink the sole rightmost extremum cell (150 -> 100): must detect shrink and fall back!
    dims[2] = (100.0, 20.0);
    reset_uniform_grid_hits();
    let (r1, _) = build(&mut comp, &dims);
    assert_eq!(
        uniform_grid_incremental_hits(),
        0,
        "shrinking sole rightmost extremum must fall back to full uniform scan"
    );
    assert_eq!(uniform_grid_hits(), 1);
    let mut cold1 = LayoutStore::new();
    let (cr1, _) = build(&mut cold1, &dims);
    let ov1 = comp.cached_root_scrollable_overflow(r1, room).unwrap();
    let cov1 = cold1.cached_root_scrollable_overflow(cr1, room).unwrap();
    assert_eq!(
        rect_bits(ov1),
        rect_bits(cov1),
        "shrunk right overflow must match cold solve"
    );
    assert!(ov1.right < ov0.right);

    // Shrink the sole bottommost extremum cell (150 -> 100): must also fall back and match cold!
    dims[6] = (20.0, 100.0);
    reset_uniform_grid_hits();
    let (r2, _) = build(&mut comp, &dims);
    assert_eq!(
        uniform_grid_incremental_hits(),
        0,
        "shrinking sole bottommost extremum must fall back to full uniform scan"
    );
    let mut cold2 = LayoutStore::new();
    let (cr2, _) = build(&mut cold2, &dims);
    let ov2 = comp.cached_root_scrollable_overflow(r2, room).unwrap();
    let cov2 = cold2.cached_root_scrollable_overflow(cr2, room).unwrap();
    assert_eq!(
        rect_bits(ov2),
        rect_bits(cov2),
        "shrunk bottom overflow must match cold solve"
    );
    assert!(ov2.bottom < ov1.bottom);
}

#[test]
fn odirty_uniform_grid_descendant_mutation_and_two_pass_compute_size_perform_layout() {
    crate::register_css_grid_layout();
    // Outer Flex column with align_items: Start forces Taffy to call ComputeSize then PerformLayout
    // on the nested uniform grid child.
    let outer_style = CompactStyle::from_style(Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        align_items: Some(AlignItems::Start),
        ..Style::DEFAULT
    });
    let mut grid_style = CompactStyle::rune_base(FlexDirection::Column);
    grid_style.set_grid_columns(&[(60.0, 0.0); 10]);
    grid_style.set_gap(2.0, 2.0);
    let cell_style = || {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(60.0));
        s.set_height(length(28.0));
        s
    };
    let leaf_style = |w: f32| {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(w));
        s.set_height(length(14.0));
        s
    };
    let room = Size {
        width: AvailableSpace::Definite(800.0),
        height: AvailableSpace::Definite(600.0),
    };

    let build =
        |store: &mut LayoutStore, leaf_ws: &[f32]| -> (SlotId, SlotId, Vec<SlotId>, Vec<SlotId>) {
            store.begin_commit();
            let gm = store.begin_children();
            let mut cells = Vec::with_capacity(leaf_ws.len());
            let mut leaves = Vec::with_capacity(leaf_ws.len());
            let mut grid_dirty = false;
            for (i, &w) in leaf_ws.iter().enumerate() {
                let lm = store.begin_children();
                let (ls, ld) = store.sync_node(
                    10_000 + i as u64,
                    (2 + i * 2 + 1) as u32,
                    leaf_style(w),
                    None,
                    false,
                    lm,
                    false,
                );
                let cm = store.begin_children();
                store.push_child(ls);
                let (cs, cd) = store.sync_node(
                    100 + i as u64,
                    (2 + i * 2) as u32,
                    cell_style(),
                    None,
                    false,
                    cm,
                    ld,
                );
                grid_dirty |= cd;
                cells.push(cs);
                leaves.push(ls);
            }
            for &c in &cells {
                store.push_child(c);
            }
            let (grid, gd) = store.sync_node(2, 1, grid_style.clone(), None, false, gm, grid_dirty);
            let om = store.begin_children();
            store.push_child(grid);
            let (outer, _) = store.sync_node(1, 0, outer_style.clone(), None, false, om, gd);
            store.finish_flatten();
            store.compute_layout(outer, room, |inputs, _, style| {
                crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO)
            });
            (outer, grid, cells, leaves)
        };

    let mut ws = vec![30.0f32; 100];
    let mut comp = LayoutStore::new();
    let _ = build(&mut comp, &ws);

    // Mutate ONLY 1 grandchild leaf (cell 37's style is completely untouched!):
    ws[37] = 48.0;
    reset_uniform_grid_hits();
    reset_grid_oof_scanned_children();
    let (o1, g1, c1, l1) = build(&mut comp, &ws);
    assert!(
        uniform_grid_incremental_hits() >= 1,
        "two-pass ComputeSize + PerformLayout with 1 dirty grandchild must hit O(dirty)"
    );
    assert!(
        uniform_grid_validated_children() <= 3,
        "validated {} children across two-pass solve (expected <= 3, not 100)",
        uniform_grid_validated_children()
    );
    assert!(
        grid_oof_scanned_children() <= 3,
        "OOF-scanned {} children across two-pass solve (expected <= 3, not 100)",
        grid_oof_scanned_children()
    );

    let mut cold = LayoutStore::new();
    let (co, cg, cc, cl) = build(&mut cold, &ws);
    assert_box_bit_eq(comp.box_layout(o1), cold.box_layout(co), "two-pass-outer");
    assert_box_bit_eq(comp.box_layout(g1), cold.box_layout(cg), "two-pass-grid");
    assert_eq!(comp.box_layout(l1[37]).w.to_bits(), 48.0f32.to_bits());
    for i in 0..ws.len() {
        assert_box_bit_eq(
            comp.box_layout(c1[i]),
            cold.box_layout(cc[i]),
            &format!("tp-cell-{i}"),
        );
        assert_box_bit_eq(
            comp.box_layout(l1[i]),
            cold.box_layout(cl[i]),
            &format!("tp-leaf-{i}"),
        );
    }
}

#[test]
fn odirty_uniform_grid_container_slot_recycle_and_reuse() {
    crate::register_css_grid_layout();
    let make_grid = |cols: usize, cw: f32| {
        let mut g = CompactStyle::rune_base(FlexDirection::Column);
        let tracks = vec![(cw, 0.0); cols];
        g.set_grid_columns(&tracks);
        g.set_gap(2.0, 2.0);
        g
    };
    let make_cell = |w: f32, h: f32| {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(w));
        s.set_height(length(h));
        s
    };
    let room = Size {
        width: AvailableSpace::Definite(400.0),
        height: AvailableSpace::Definite(400.0),
    };
    let mut comp = LayoutStore::new();

    // Commit 1: mount grid under key 50 -> caches UniformGridCache on its SlotId.
    let g1 = make_grid(4, 50.0);
    let kids1: Vec<(u64, CompactStyle)> =
        (0..8).map(|i| (100 + i, make_cell(50.0, 20.0))).collect();
    comp.begin_commit();
    let m1 = comp.begin_children();
    for (i, (k, cs)) in kids1.iter().enumerate() {
        let cm = comp.begin_children();
        let (s, _) = comp.sync_node(*k, (i + 1) as u32, cs.clone(), None, false, cm, false);
        comp.push_child(s);
    }
    let (grid_slot1, _) = comp.sync_node(50, 0, g1, None, false, m1, true);
    comp.finish_flatten();
    comp.compute_layout(grid_slot1, room, |inp, _, st| {
        crate::compute_leaf_layout(inp, st, |_, _| Size::ZERO)
    });

    // Commit 2: unmount key 50 and its children so grid_slot1 is freed and uniform_grids cleaned.
    comp.begin_commit();
    let m2 = comp.begin_children();
    let (placeholder, _) = comp.sync_node(999, 0, CompactStyle::default(), None, false, m2, false);
    comp.finish_flatten();
    comp.compute_layout(placeholder, room, |inp, _, st| {
        crate::compute_leaf_layout(inp, st, |_, _| Size::ZERO)
    });

    // Commit 3: mount a brand-new grid under key 60 (reusing popped SlotId from free list).
    let g2 = make_grid(3, 70.0);
    let kids2: Vec<(u64, CompactStyle)> =
        (0..6).map(|i| (200 + i, make_cell(70.0, 32.0))).collect();
    reset_uniform_grid_hits();
    comp.begin_commit();
    let m3 = comp.begin_children();
    let mut slots2 = Vec::new();
    for (i, (k, cs)) in kids2.iter().enumerate() {
        let cm = comp.begin_children();
        let (s, _) = comp.sync_node(*k, (i + 1) as u32, cs.clone(), None, false, cm, false);
        slots2.push(s);
        comp.push_child(s);
    }
    let (grid_slot2, _) = comp.sync_node(60, 0, g2.clone(), None, false, m3, true);
    comp.finish_flatten();
    comp.compute_layout(grid_slot2, room, |inp, _, st| {
        crate::compute_leaf_layout(inp, st, |_, _| Size::ZERO)
    });
    assert_eq!(
        uniform_grid_incremental_hits(),
        0,
        "recycled slot must run cold uniform solve"
    );
    assert_eq!(uniform_grid_hits(), 1);
    assert_grid_matches_cold(
        &mut comp,
        grid_slot2,
        &slots2,
        g2,
        &kids2,
        room,
        "recycled-slot",
    );
}

#[test]
fn odirty_uniform_grid_invalidates_on_exotic_mutations_and_roundtrips() {
    crate::register_css_grid_layout();
    let mut grid_style = CompactStyle::rune_base(FlexDirection::Column);
    grid_style.set_grid_columns(&[(60.0, 0.0); 4]);
    grid_style.set_gap(4.0, 4.0);
    let base_cell = || {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(60.0));
        s.set_height(length(28.0));
        s
    };
    let room = Size {
        width: AvailableSpace::Definite(400.0),
        height: AvailableSpace::Definite(400.0),
    };
    let mut kids: Vec<(u64, CompactStyle)> =
        (0..12).map(|i| (100 + i as u64, base_cell())).collect();
    let mut comp = LayoutStore::new();
    let (r0, k0) = sync_flat_grid(&mut comp, grid_style.clone(), &kids, true, room);
    assert_grid_matches_cold(
        &mut comp,
        r0,
        &k0,
        grid_style.clone(),
        &kids,
        room,
        "exotic-init",
    );

    let exotic: [(&str, Style); 4] = [
        (
            "display-none",
            Style {
                display: Display::None,
                size: Size {
                    width: length(60.0),
                    height: length(28.0),
                },
                ..Style::DEFAULT
            },
        ),
        (
            "position-absolute",
            Style {
                position: taffy::style::Position::Absolute,
                size: Size {
                    width: length(60.0),
                    height: length(28.0),
                },
                ..Style::DEFAULT
            },
        ),
        (
            "grid-span-2",
            Style {
                size: Size {
                    width: length(60.0),
                    height: length(28.0),
                },
                grid_column: Line {
                    start: auto(),
                    end: span(2),
                },
                ..Style::DEFAULT
            },
        ),
        (
            "auto-row-height-mismatch",
            Style {
                size: Size {
                    width: length(60.0),
                    height: length(40.0),
                },
                ..Style::DEFAULT
            },
        ),
    ];

    for (name, bad) in exotic {
        kids[3].1 = CompactStyle::from_style(bad);
        reset_uniform_grid_hits();
        let (rb, kb) = sync_flat_grid(&mut comp, grid_style.clone(), &kids, false, room);
        assert_eq!(
            uniform_grid_incremental_hits(),
            0,
            "{name} must invalidate incremental path"
        );
        assert_grid_matches_cold(&mut comp, rb, &kb, grid_style.clone(), &kids, room, name);

        kids[3].1 = base_cell();
        reset_uniform_grid_hits();
        let (rr, kr) = sync_flat_grid(&mut comp, grid_style.clone(), &kids, false, room);
        assert_eq!(
            uniform_grid_incremental_hits(),
            0,
            "{name}-restore must run full solve"
        );
        assert_eq!(
            uniform_grid_hits(),
            1,
            "{name}-restore must re-enter uniform fast path"
        );
        assert_grid_matches_cold(
            &mut comp,
            rr,
            &kr,
            grid_style.clone(),
            &kids,
            room,
            &format!("{name}-restore"),
        );
    }
}

#[test]
fn odirty_uniform_grid_invalidates_on_resize_gap_count_reorder_and_overflow() {
    crate::register_css_grid_layout();
    let make_grid = |gap: f32, width: f32| {
        let mut g = CompactStyle::from_style(Style {
            display: Display::Grid,
            size: Size {
                width: length(width),
                height: auto(),
            },
            justify_content: AlignContent::SPACE_BETWEEN,
            gap: Size {
                width: length(gap),
                height: length(gap),
            },
            ..Style::DEFAULT
        });
        g.set_grid_columns(&[(50.0, 0.0); 4]);
        g
    };
    let make_cell = |pad: f32| {
        let mut s = CompactStyle::rune_base(FlexDirection::Row);
        s.set_width(length(50.0));
        s.set_height(length(24.0));
        s.set_pad_left(pad);
        s
    };
    let room = Size {
        width: AvailableSpace::Definite(500.0),
        height: AvailableSpace::Definite(800.0),
    };
    let mut g = make_grid(4.0, 320.0);
    let mut kids: Vec<(u64, CompactStyle)> =
        (0..80).map(|i| (100 + i as u64, make_cell(2.0))).collect();
    let mut comp = LayoutStore::new();
    let _ = sync_flat_grid(&mut comp, g.clone(), &kids, true, room);

    g = make_grid(4.0, 400.0);
    reset_uniform_grid_hits();
    let (r1, k1) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&mut comp, r1, &k1, g.clone(), &kids, room, "resize");

    g = make_grid(10.0, 400.0);
    reset_uniform_grid_hits();
    let (r2, k2) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&mut comp, r2, &k2, g.clone(), &kids, room, "gap");

    kids.push((999, make_cell(2.0)));
    reset_uniform_grid_hits();
    let (r3, k3) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&mut comp, r3, &k3, g.clone(), &kids, room, "add");

    kids.pop();
    reset_uniform_grid_hits();
    let (r4, k4) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&mut comp, r4, &k4, g.clone(), &kids, room, "remove");

    kids.swap(1, 6);
    reset_uniform_grid_hits();
    let (r5, k5) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&mut comp, r5, &k5, g.clone(), &kids, room, "reorder");

    for item in kids.iter_mut().take(65) {
        item.1 = make_cell(5.0);
    }
    reset_uniform_grid_hits();
    let (r6, k6) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(
        uniform_grid_incremental_hits(),
        0,
        "> 64 dirty must fall back to full uniform solve"
    );
    assert_eq!(uniform_grid_hits(), 1);
    assert_grid_matches_cold(&mut comp, r6, &k6, g, &kids, room, "dirty-overflow-65");
}

#![forbid(unsafe_code)]

use taffy::tree::LayoutOutput;

use crate::prelude::*;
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
    comp: &LayoutStore,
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
    let (r0, k0) = sync_flat_grid(&mut comp, grid_style.clone(), &kids, true, room);
    assert_eq!(uniform_grid_hits(), 1);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_eq!(uniform_grid_validated_children(), cell_count as u64);
    assert_grid_matches_cold(&comp, r0, &k0, grid_style.clone(), &kids, room, "4000-cold");

    // Mutate only 2 of 4,000 cells (including order 0) across 30 frames to verify O(dirty) holds.
    for frame in 0..30usize {
        let a = frame % 5;
        let b = 2000 + frame;
        kids[a].1 = make_cell(if frame % 2 == 0 { 6.0 } else { 4.0 }, 60.0);
        kids[b].1 = make_cell(if frame % 2 == 0 { 7.0 } else { 4.0 }, 62.0);
        reset_uniform_grid_hits();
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
        assert_eq!(uniform_grid_cache_hits(), 0);
        if frame == 0 || frame == 29 {
            assert_grid_matches_cold(
                &comp,
                rf,
                &kf,
                grid_style.clone(),
                &kids,
                room,
                &format!("4000-warm-{frame}"),
            );
        }
    }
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
        &comp,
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
        assert_grid_matches_cold(&comp, rb, &kb, grid_style.clone(), &kids, room, name);

        // Mutate cell 3 back to uniform: must run full uniform solve and restore all cell positions.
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
            &comp,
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

    // 1. Container resize (changes SPACE_BETWEEN offsets)
    g = make_grid(4.0, 400.0);
    reset_uniform_grid_hits();
    let (r1, k1) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&comp, r1, &k1, g.clone(), &kids, room, "resize");

    // 2. Gap change
    g = make_grid(10.0, 400.0);
    reset_uniform_grid_hits();
    let (r2, k2) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&comp, r2, &k2, g.clone(), &kids, room, "gap");

    // 3. Child add & remove
    kids.push((999, make_cell(2.0)));
    reset_uniform_grid_hits();
    let (r3, k3) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&comp, r3, &k3, g.clone(), &kids, room, "add");

    kids.pop();
    reset_uniform_grid_hits();
    let (r4, k4) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&comp, r4, &k4, g.clone(), &kids, room, "remove");

    // 4. Child reorder (two reused slots swapped with children_dirty = false)
    kids.swap(1, 6);
    reset_uniform_grid_hits();
    let (r5, k5) = sync_flat_grid(&mut comp, g.clone(), &kids, false, room);
    assert_eq!(uniform_grid_incremental_hits(), 0);
    assert_grid_matches_cold(&comp, r5, &k5, g.clone(), &kids, room, "reorder");

    // 5. > 64 dirty children overflowing MAX_UNIFORM_GRID_DIRTY (65 mutated cells)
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
    assert_grid_matches_cold(&comp, r6, &k6, g, &kids, room, "dirty-overflow-65");
}

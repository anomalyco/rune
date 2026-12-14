#![forbid(unsafe_code)]

use core::mem::size_of;

use crate::prelude::*;
use crate::store::RetainedSlot;
use crate::{
    BoxLayout, CacheOverflowPool, CompactCache, CompactStyle, DetailedGridInfo, LayoutStore, NO_OVERFLOW, SlotId,
};
use taffy::geometry::Point;
use taffy::tree::{
    AxisStaticPosition, Baselines, ClearState, CollapsibleMarginSet, LayoutInput, LayoutOutput, OofCandidate,
    OofCandidates, RequestedAxis, RunMode, SizingMode,
};

#[test]
fn retained_slot_and_compact_cache_size_locks() {
    assert!(size_of::<RetainedSlot>() <= 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(size_of::<RetainedSlot>(), 152);
    assert_eq!(size_of::<CompactCache>(), 64);
    assert_eq!(size_of::<BoxLayout>(), 32);
}

#[test]
fn compact_cache_one_inline_and_slab_overflow_parity() {
    let make_measure_input = |w: f32| LayoutInput {
        run_mode: RunMode::ComputeSize,
        sizing_mode: SizingMode::InherentSize,
        axis: RequestedAxis::Both,
        known_dimensions: Size { width: Some(w), height: None },
        known_dimensions_are_definite: Size { width: true, height: true },
        parent_size: Size::NONE,
        available_space: Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent },
        vertical_margins_are_collapsible: Line::FALSE,
    };
    let make_out = |w: f32| LayoutOutput::from_outer_size(Size { width: w, height: w * 2.0 });

    let mut pool = CacheOverflowPool::new();
    let mut ov1 = NO_OVERFLOW;
    let mut c1 = CompactCache::new();

    // Slot 0 stays inline with zero pool allocation.
    c1.store(&mut ov1, &mut pool, &make_measure_input(0.0), make_out(0.0));
    assert_eq!(ov1, NO_OVERFLOW);
    assert_eq!(pool.live_count(), 0);
    assert_eq!(pool.heap_bytes(), 0);
    assert_eq!(c1.get(ov1, &pool, &make_measure_input(0.0)), Some(make_out(0.0)));

    // Updating slot 0 in place stays inline.
    c1.store(&mut ov1, &mut pool, &make_measure_input(0.0), make_out(0.5));
    assert_eq!(ov1, NO_OVERFLOW);
    assert_eq!(c1.get(ov1, &pool, &make_measure_input(0.0)), Some(make_out(0.5)));

    // Slots 1..9 allocate one recycled slab entry and match taffy::Cache second-chance eviction.
    for w in 1..9 {
        c1.store(&mut ov1, &mut pool, &make_measure_input(w as f32), make_out(w as f32));
    }
    assert_ne!(ov1, NO_OVERFLOW);
    assert_eq!(pool.live_count(), 1);
    assert!(pool.heap_bytes() > 0);
    for w in 1..9 {
        assert_eq!(c1.get(ov1, &pool, &make_measure_input(w as f32)), Some(make_out(w as f32)));
    }

    // Store 9.0 evicts slot 0; touch 1.0 so 10.0 skips 1.0 and evicts 2.0.
    c1.store(&mut ov1, &mut pool, &make_measure_input(9.0), make_out(9.0));
    assert_eq!(c1.get(ov1, &pool, &make_measure_input(1.0)), Some(make_out(1.0)));
    c1.store(&mut ov1, &mut pool, &make_measure_input(10.0), make_out(10.0));
    assert_eq!(c1.get(ov1, &pool, &make_measure_input(1.0)), Some(make_out(1.0)));
    assert_eq!(c1.get(ov1, &pool, &make_measure_input(2.0)), None);

    // Collapsible margins in ComputeSize are never cached.
    let mut collapse = make_out(99.0);
    collapse.top_margin = CollapsibleMarginSet::from_margin(8.0);
    c1.store(&mut ov1, &mut pool, &make_measure_input(99.0), collapse);
    assert_eq!(c1.get(ov1, &pool, &make_measure_input(99.0)), None);

    // Cold PerformLayout fields round-trip via slab and release when overwritten by a plain final output.
    let mut ov2 = NO_OVERFLOW;
    let mut c2 = CompactCache::new();
    let final_in = LayoutInput {
        run_mode: RunMode::PerformLayout,
        sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Both,
        known_dimensions: Size { width: Some(200.0), height: None },
        known_dimensions_are_definite: Size { width: true, height: true },
        parent_size: Size { width: Some(400.0), height: Some(300.0) },
        available_space: Size { width: AvailableSpace::Definite(400.0), height: AvailableSpace::Definite(300.0) },
        vertical_margins_are_collapsible: Line::FALSE,
    };
    let mut cold_out = LayoutOutput::from_sizes_and_baselines(
        Size { width: 200.0, height: 60.0 },
        Rect { left: -4.0, top: -2.0, right: 210.0, bottom: 64.0 },
        Baselines { first: Some(14.0), last: Some(48.0) },
    );
    let mut oof = OofCandidates::new();
    oof.push(OofCandidate {
        node: NodeId::new(42),
        order: 1,
        position: Position::Absolute,
        static_position: Point {
            x: AxisStaticPosition::from_alignment(AlignSelf::FLEX_START, Line { start: 0.0, end: 200.0 }, false),
            y: AxisStaticPosition::from_alignment(AlignSelf::FLEX_START, Line { start: 0.0, end: 60.0 }, false),
        },
    });
    cold_out.oof_candidates = oof;
    c2.store(&mut ov2, &mut pool, &final_in, cold_out.clone());
    assert_ne!(ov2, NO_OVERFLOW);
    assert_eq!(pool.live_count(), 2);
    assert_eq!(c2.get(ov2, &pool, &final_in), Some(cold_out));
    assert_eq!(c2.final_first_baseline(), Some(14.0));

    // Overwriting with a non-cold PerformLayout while no overflow measures exist releases ov2.
    let plain_out = LayoutOutput::from_sizes_and_baselines(
        Size { width: 200.0, height: 60.0 },
        Rect { left: 0.0, top: 0.0, right: 200.0, bottom: 60.0 },
        Baselines::from_first(Some(12.0)),
    );
    c2.store(&mut ov2, &mut pool, &final_in, plain_out.clone());
    assert_eq!(ov2, NO_OVERFLOW);
    assert_eq!(pool.live_count(), 1);
    assert_eq!(c2.get(ov2, &pool, &final_in), Some(plain_out));

    // Clearing c1 releases ov1 back to the slab free list; next alloc recycles without growing entries.
    assert!(matches!(c1.clear(&mut ov1, &mut pool), ClearState::Cleared));
    assert_eq!(ov1, NO_OVERFLOW);
    assert_eq!(pool.live_count(), 0);
    assert!(matches!(c1.clear(&mut ov1, &mut pool), ClearState::AlreadyEmpty));

    let cap_before = pool.capacity();
    c1.store(&mut ov1, &mut pool, &make_measure_input(1.0), make_out(1.0));
    c1.store(&mut ov1, &mut pool, &make_measure_input(2.0), make_out(2.0));
    assert_ne!(ov1, NO_OVERFLOW);
    assert_eq!(pool.live_count(), 1);
    assert_eq!(pool.capacity(), cap_before, "slab should recycle freed overflow slots");
}

struct BuiltScene {
    root: SlotId,
    grid: SlotId,
    leaf: SlotId,
    border_box: SlotId,
    wrapper: SlotId,
    abs_child: SlotId,
    slots: Vec<SlotId>,
}

fn sync_rich_scene(store: &mut LayoutStore, filler_count: usize) -> BuiltScene {
    store.begin_commit();
    let mut slots = Vec::new();
    slots.push(SlotId(0));

    // Grid container with 2 children.
    let grid_mark = store.begin_children();
    for i in 0..2u64 {
        let m = store.begin_children();
        let mut cell = CompactStyle::rune_base(FlexDirection::Column);
        cell.set_height(length(24.0));
        let idx = slots.len() as u32;
        let (s, _) = store.sync_node(100 + i, idx, cell, None, false, m, false);
        slots.push(s);
        store.push_child(s);
    }
    let mut grid_style = CompactStyle::rune_base(FlexDirection::Row);
    grid_style.set_equal_columns(2);
    grid_style.set_width(length(240.0));
    let grid_idx = slots.len() as u32;
    let (grid, _) = store.sync_node(10, grid_idx, grid_style, None, false, grid_mark, false);
    slots.push(grid);

    // Measured leaf node with baseline.
    let leaf_mark = store.begin_children();
    let leaf_idx = slots.len() as u32;
    let (leaf, _) = store.sync_node(
        20,
        leaf_idx,
        CompactStyle::rune_base(FlexDirection::Row),
        Some(0xDEAD_BEEF),
        false,
        leaf_mark,
        false,
    );
    slots.push(leaf);

    // Box with border + padding (exercises INSET_SIDE / resolved_insets).
    let border_mark = store.begin_children();
    let mut border_style = CompactStyle::rune_base(FlexDirection::Row);
    border_style.set_width(length(120.0));
    border_style.set_height(length(40.0));
    border_style.set_padding_all(6.0);
    border_style.set_border([2.0, 3.0, 4.0, 5.0]);
    let border_idx = slots.len() as u32;
    let (border_box, _) = store.sync_node(30, border_idx, border_style, None, false, border_mark, false);
    slots.push(border_box);

    // Position::Static wrapper with Position::Absolute child (bubbles OofCandidates into CacheOverflow).
    let abs_mark = store.begin_children();
    let mut abs_style = CompactStyle::rune_base(FlexDirection::Row);
    abs_style.set_position_absolute();
    abs_style.set_absolute_inset(Rect {
        left: auto(),
        right: length(12.0),
        top: length(8.0),
        bottom: auto(),
    });
    abs_style.set_width(length(64.0));
    abs_style.set_height(length(28.0));
    let abs_idx = slots.len() as u32;
    let (abs_child, _) = store.sync_node(41, abs_idx, abs_style, None, false, abs_mark, false);
    slots.push(abs_child);

    let wrap_mark = store.begin_children();
    store.push_child(abs_child);
    let wrap_style = CompactStyle::from_style(Style {
        display: Display::Flex,
        position: Position::Static,
        padding: Rect { left: length(4.0), right: length(4.0), top: length(4.0), bottom: length(4.0) },
        size: Size { width: length(180.0), height: length(32.0) },
        ..Style::DEFAULT
    });
    let wrap_idx = slots.len() as u32;
    let (wrapper, _) = store.sync_node(40, wrap_idx, wrap_style, None, false, wrap_mark, false);
    slots.push(wrapper);

    // Filler nodes to control slot occupancy vs capacity.
    let mut filler_slots = Vec::with_capacity(filler_count);
    for i in 0..filler_count {
        let m = store.begin_children();
        let mut fs = CompactStyle::rune_base(FlexDirection::Row);
        fs.set_width(length(40.0));
        fs.set_height(length(10.0));
        let idx = slots.len() as u32;
        let (s, _) = store.sync_node(1_000 + i as u64, idx, fs, Some(5_000 + i as u64), false, m, false);
        slots.push(s);
        filler_slots.push(s);
    }

    let root_mark = store.begin_children();
    store.push_child(grid);
    store.push_child(leaf);
    store.push_child(border_box);
    store.push_child(wrapper);
    for s in filler_slots {
        store.push_child(s);
    }
    let mut root_style = CompactStyle::rune_base(FlexDirection::Column);
    root_style.set_width(length(400.0));
    root_style.set_height(length(600.0));
    root_style.set_padding_all(8.0); // exercises INSET_INLINE_PAD
    let (mut root, _) = store.sync_node(1, 0, root_style, None, false, root_mark, false);
    slots[0] = root;
    store.end_commit(&mut root, |me, s| slots[me as usize] = s);

    BuiltScene {
        root,
        grid: slots[grid_idx as usize],
        leaf: slots[leaf_idx as usize],
        border_box: slots[border_idx as usize],
        wrapper: slots[wrap_idx as usize],
        abs_child: slots[abs_idx as usize],
        slots,
    }
}

fn solve_scene(store: &mut LayoutStore, root: SlotId) {
    let room = Size {
        width: AvailableSpace::Definite(400.0),
        height: AvailableSpace::Definite(600.0),
    };
    store.compute_layout(root, room, |inputs, ctx, style| {
        let mut out = crate::compute_leaf_layout(inputs, style, |_, _| Size {
            width: 55.0 + (ctx.unwrap_or(0) % 7) as f32,
            height: 18.0,
        });
        out.baselines = Baselines::from_first(Some(13.5));
        out
    });
}

#[test]
fn trim_active_and_idle_rest_remap_all_side_tables_and_shrink_on_two_x_slack() {
    let mut store = LayoutStore::with_capacity(256);
    store.set_retain_grid_info(true);

    // Commit 1: 220 live nodes fill capacity=256.
    let s1 = sync_rich_scene(&mut store, 212);
    assert_eq!(store.live_count(), 220);
    solve_scene(&mut store, s1.root);

    // Commit 2: drop to 80 live nodes (256 > 80 * 2, but 80 * 4 > 256 so compact_if_sparse skipped).
    let mut s2 = sync_rich_scene(&mut store, 72);
    assert_eq!(store.live_count(), 80);
    solve_scene(&mut store, s2.root);
    assert!(store.needs_compact(), "256 capacity for 80 live nodes exceeds 2x threshold");

    let pre_root_box = store.box_layout(s2.root);
    let pre_grid_box = store.box_layout(s2.grid);
    let pre_leaf_box = store.box_layout(s2.leaf);
    let pre_border_box = store.box_layout(s2.border_box);
    let pre_abs_box = store.box_layout(s2.abs_child);
    let pre_grid_cols = store.detailed_grid_info(s2.grid).unwrap().columns.positions.clone();
    let pre_baseline = store.first_baseline(s2.leaf);
    let pre_stats = store.storage_stats();
    assert!(store.has_cached_layout(s2.wrapper));
    assert_eq!(pre_root_box.inset, [8.0, 8.0, 8.0, 8.0]);
    assert_eq!(pre_border_box.inset, [11.0, 8.0, 9.0, 10.0]);
    assert_eq!(store.measure_hash(20), Some(Some(0xDEAD_BEEF)));
    assert!(pre_stats.cold_cache_bytes > 0, "oof_candidates should populate cache_overflows");
    assert!(pre_stats.cold_aux_bytes > 0, "grid_infos + measures + resolved_insets should be counted");

    let grid_node_idx = store.mounted_node_index(10).unwrap();
    let leaf_node_idx = store.mounted_node_index(20).unwrap();
    let border_node_idx = store.mounted_node_index(30).unwrap();
    let wrap_node_idx = store.mounted_node_index(40).unwrap();
    let abs_node_idx = store.mounted_node_index(41).unwrap();

    // Active trim (`idle_rest = false`): compacts slots below 2x threshold while preserving warm cache.
    store.trim(false, Some(&mut s2.root), |me, slot| s2.slots[me as usize] = slot);
    let grid_slot = s2.slots[grid_node_idx];
    let leaf_slot = s2.slots[leaf_node_idx];
    let border_slot = s2.slots[border_node_idx];
    let wrap_slot = s2.slots[wrap_node_idx];
    let abs_slot = s2.slots[abs_node_idx];

    let active_stats = store.storage_stats();
    assert!(active_stats.slot_capacity <= 160, "expected <= 2x live cap, got {}", active_stats.slot_capacity);
    assert!(!store.needs_compact(), "active trim should be idempotent");
    assert!(store.has_cached_layout(s2.root));
    assert!(store.has_cached_layout(grid_slot));
    assert!(store.has_cached_layout(leaf_slot));
    assert!(store.has_cached_layout(wrap_slot));
    assert_eq!(store.box_layout(s2.root), pre_root_box);
    assert_eq!(store.box_layout(grid_slot), pre_grid_box);
    assert_eq!(store.box_layout(leaf_slot), pre_leaf_box);
    assert_eq!(store.box_layout(border_slot), pre_border_box);
    assert_eq!(store.box_layout(abs_slot), pre_abs_box);
    assert_eq!(store.detailed_grid_info(grid_slot).unwrap().columns.positions, pre_grid_cols);
    assert_eq!(store.measure_hash(20), Some(Some(0xDEAD_BEEF)));
    assert_eq!(store.first_baseline(leaf_slot), pre_baseline);

    // Re-solving with unchanged inputs hits the preserved warm root cache (0 nodes computed).
    solve_scene(&mut store, s2.root);
    assert_eq!(store.last_computed_nodes(), 0, "active trim must preserve warm layout cache");

    // Marking only leaf dirty re-solves root + leaf while wrapper's remapped oof_candidates still positions abs_slot.
    store.mark_dirty_and_ancestors(leaf_slot, [s2.root]);
    solve_scene(&mut store, s2.root);
    assert_eq!(store.box_layout(abs_slot), pre_abs_box);

    // Drop to 45 live nodes (120 > 45 * 2 = 90, while 45 * 4 = 180 > 120 so end_commit skips compaction)
    // and run idle rest trim.
    let mut s3 = sync_rich_scene(&mut store, 37);
    assert_eq!(store.live_count(), 45);
    solve_scene(&mut store, s3.root);
    assert!(store.needs_compact(), "120 capacity for 45 live nodes exceeds 2x threshold");
    let pre_idle_stats = store.storage_stats();
    assert!(pre_idle_stats.cold_cache_bytes > 0);

    let g3_idx = store.mounted_node_index(10).unwrap();
    let l3_idx = store.mounted_node_index(20).unwrap();
    let b3_idx = store.mounted_node_index(30).unwrap();
    let w3_idx = store.mounted_node_index(40).unwrap();
    let a3_idx = store.mounted_node_index(41).unwrap();
    let pre_idle_grid_box = store.box_layout(s3.grid);
    let pre_idle_border_box = store.box_layout(s3.border_box);
    let pre_idle_abs_box = store.box_layout(s3.abs_child);

    store.trim(true, Some(&mut s3.root), |me, slot| s3.slots[me as usize] = slot);
    let g3 = s3.slots[g3_idx];
    let l3 = s3.slots[l3_idx];
    let b3 = s3.slots[b3_idx];
    let w3 = s3.slots[w3_idx];
    let a3 = s3.slots[a3_idx];

    let idle_stats = store.storage_stats();
    assert!(idle_stats.slot_capacity <= 45, "idle_rest trim should compact slots to live count");
    assert!(idle_stats.total_retained_bytes < pre_idle_stats.total_retained_bytes);
    assert!(store.has_cached_layout(w3), "idle_rest keeps cold_final to preserve dirty propagation");
    assert_eq!(store.box_layout(g3), pre_idle_grid_box);
    assert_eq!(store.box_layout(b3), pre_idle_border_box);
    assert_eq!(store.box_layout(a3), pre_idle_abs_box);
    assert_eq!(store.detailed_grid_info(g3).unwrap().columns.positions, pre_grid_cols);
    assert_eq!(store.measure_hash(20), Some(Some(0xDEAD_BEEF)));
    assert_eq!(store.first_baseline(l3), Some(13.5));

    // Measure-only overflow entries (no cold_final) are released completely on idle rest.
    let mut mstore = LayoutStore::new();
    mstore.begin_commit();
    let lm = mstore.begin_children();
    let (leaf, _) = mstore.sync_node(
        2,
        1,
        CompactStyle::rune_base(FlexDirection::Row),
        Some(9),
        false,
        lm,
        false,
    );
    let rm = mstore.begin_children();
    mstore.push_child(leaf);
    let (mut mroot, _) = mstore.sync_node(1, 0, CompactStyle::rune_base(FlexDirection::Row), None, false, rm, false);
    mstore.end_commit(&mut mroot, |_, _| {});
    for avail_w in [
        AvailableSpace::Definite(300.0),
        AvailableSpace::Definite(200.0),
        AvailableSpace::MaxContent,
    ] {
        mstore.compute_layout(
            mroot,
            Size { width: avail_w, height: AvailableSpace::Definite(100.0) },
            |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size { width: 80.0, height: 20.0 }),
        );
    }
    assert!(mstore.storage_stats().cold_cache_bytes > 0, "multi-width probes allocate measure overflow");
    mstore.trim(true, Some(&mut mroot), |_, _| {});
    assert_eq!(mstore.storage_stats().cold_cache_bytes, 0, "measure-only overflow pool drops to 0 on idle rest");
    assert!(mstore.has_cached_layout(leaf));
}

#[test]
fn trim_in_place_preserves_slot_ids_and_keeps_zero_capacity_empty() {
    let mut zero = LayoutStore::with_capacity(0);
    zero.trim_in_place(true);
    let zstats = zero.storage_stats();
    assert_eq!(zstats.slot_capacity, 0);
    assert_eq!(zstats.total_retained_bytes, 0);

    let mut store = LayoutStore::with_capacity(256);
    let s1 = sync_rich_scene(&mut store, 180);
    solve_scene(&mut store, s1.root);
    let s2 = sync_rich_scene(&mut store, 60);
    solve_scene(&mut store, s2.root);

    let pre_abs = store.box_layout(s2.abs_child);
    let pre_border = store.box_layout(s2.border_box);
    assert!(store.storage_stats().cold_cache_bytes > 0);

    store.trim_in_place(true);
    assert!(store.mounted_style(1, s2.root).is_some());
    assert!(store.mounted_style(10, s2.grid).is_some());
    assert_eq!(store.box_layout(s2.abs_child), pre_abs);
    assert_eq!(store.box_layout(s2.border_box), pre_border);
    assert_eq!(store.measure_hash(20), Some(Some(0xDEAD_BEEF)));
}

#[test]
fn storage_stats_accounts_for_by_key_side_tables_and_overflow_pool() {
    let empty = LayoutStore::with_capacity(0).storage_stats();
    assert_eq!(empty.total_retained_bytes, 0);

    let mut store = LayoutStore::with_capacity(64);
    store.set_retain_grid_info(true);
    let scene = sync_rich_scene(&mut store, 20);
    solve_scene(&mut store, scene.root);

    let stats = store.storage_stats();
    assert_eq!(stats.live_nodes, 28);
    assert_eq!(
        stats.bytes_per_slot,
        size_of::<RetainedSlot>() + size_of::<u32>() + size_of::<u64>()
    );
    #[cfg(target_pointer_width = "64")]
    assert_eq!(stats.bytes_per_slot, 164);

    let min_inline = stats.slot_capacity * size_of::<RetainedSlot>()
        + stats.sparse_capacity * (size_of::<(u64, u32)>() + 1);
    assert!(
        stats.inline_buffer_bytes >= min_inline,
        "inline_buffer_bytes ({}) must include slot array + by_key bucket bytes ({})",
        stats.inline_buffer_bytes,
        min_inline
    );
    assert!(stats.cold_cache_bytes > 0, "cold_cache_bytes must account for cache_overflows");
    assert!(
        stats.cold_aux_bytes >= size_of::<DetailedGridInfo>(),
        "cold_aux_bytes ({}) must account for grid_infos, measures, and resolved_insets",
        stats.cold_aux_bytes
    );
    assert_eq!(
        stats.total_retained_bytes,
        stats.inline_buffer_bytes + stats.cold_style_bytes + stats.cold_cache_bytes + stats.cold_aux_bytes
    );
}

#[test]
fn idle_rest_preserves_cold_final_dirty_propagation_to_root() {
    let mut store = LayoutStore::new();
    store.begin_commit();

    let abs_mark = store.begin_children();
    let mut abs_style = CompactStyle::rune_base(FlexDirection::Row);
    abs_style.set_position_absolute();
    abs_style.set_width(length(40.0));
    abs_style.set_height(length(16.0));
    let (abs_child, _) = store.sync_node(3, 2, abs_style, None, false, abs_mark, false);

    let leaf_mark = store.begin_children();
    let (leaf, _) = store.sync_node(4, 3, CompactStyle::rune_base(FlexDirection::Row), Some(1), false, leaf_mark, false);

    let wrap_mark = store.begin_children();
    store.push_child(abs_child);
    store.push_child(leaf);
    let wrap_style = CompactStyle::from_style(Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        position: Position::Static,
        ..Style::DEFAULT
    });
    let (wrapper, _) = store.sync_node(2, 1, wrap_style, None, false, wrap_mark, false);

    let root_mark = store.begin_children();
    store.push_child(wrapper);
    let mut root_style = CompactStyle::rune_base(FlexDirection::Column);
    root_style.set_width(length(400.0));
    root_style.set_height(length(300.0));
    let (mut root, _) = store.sync_node(1, 0, root_style, None, false, root_mark, false);
    store.end_commit(&mut root, |_, _| {});

    let room = Size { width: AvailableSpace::Definite(400.0), height: AvailableSpace::Definite(300.0) };
    let mut leaf_h = 20.0_f32;
    store.compute_layout(root, room, |inputs, _, style| {
        crate::compute_leaf_layout(inputs, style, |_, _| Size { width: 100.0, height: leaf_h })
    });
    assert_eq!(store.box_layout(wrapper).h, 20.0);
    assert!(store.has_cached_layout(wrapper));
    assert!(store.has_cached_layout(root));

    // Idle rest must NOT empty `wrapper` underneath warm `root`.
    store.trim_in_place(true);
    assert!(store.has_cached_layout(wrapper));
    assert!(store.has_cached_layout(root));

    // Descendant dirtying propagates through `wrapper` all the way to `root` without `mark_all_dirty()`.
    leaf_h = 90.0;
    store.mark_dirty_and_ancestors(leaf, [wrapper, root]);
    assert!(!store.has_cached_layout(wrapper));
    assert!(!store.has_cached_layout(root));

    store.compute_layout(root, room, |inputs, _, style| {
        crate::compute_leaf_layout(inputs, style, |_, _| Size { width: 100.0, height: leaf_h })
    });
    assert_eq!(store.box_layout(wrapper).h, 90.0);
}

#[test]
fn trim_and_trim_in_place_preserve_mutated_bit_and_can_reuse_guard() {
    let mut store = LayoutStore::with_capacity(256);
    let s1 = sync_rich_scene(&mut store, 212);
    solve_scene(&mut store, s1.root);
    let mut s2 = sync_rich_scene(&mut store, 72);
    solve_scene(&mut store, s2.root);

    let border_node_idx = store.mounted_node_index(30).unwrap();
    let leaf_node_idx = store.mounted_node_index(20).unwrap();

    // Mutate border_box between commits (like `live_size` / `content_height` probes).
    let mut next_border = store.style(s2.border_box).clone();
    next_border.set_width(length(150.0));
    store.set_style_and_mark_ancestors(s2.border_box, next_border, [s2.root]);

    // All trim variants must keep `MUTATED_BIT` and remap `mutated_slots`.
    store.trim_in_place(false);
    store.trim_in_place(true);
    store.trim(false, Some(&mut s2.root), |me, slot| s2.slots[me as usize] = slot);
    let border_after = s2.slots[border_node_idx];
    let leaf_after = s2.slots[leaf_node_idx];

    store.begin_commit();
    assert!(!store.can_reuse(30, border_after), "MUTATED_BIT must survive trim_in_place and trim");
    assert!(store.can_reuse(20, leaf_after), "unmutated sibling remains reusable");
    // Re-sync key 30 with its already-mutated style (so sync_node does not push a new mutated_slots
    // entry) and end_commit: only the remapped mutated_slots entry can clear MUTATED_BIT on border_after.
    let kept_style = store.style(border_after).clone();
    let bm = store.begin_children();
    let (b_synced, _) = store.sync_node(30, 1, kept_style, None, false, bm, false);
    assert_eq!(b_synced, border_after);
    let rm = store.begin_children();
    store.push_child(b_synced);
    let r_style = store.style(s2.root).clone();
    let (mut next_root, _) = store.sync_node(1, 0, r_style, None, false, rm, false);
    let mut b_after_commit = b_synced;
    store.end_commit(&mut next_root, |me, slot| {
        if me == 1 {
            b_after_commit = slot;
        }
    });

    store.begin_commit();
    assert!(store.can_reuse(30, b_after_commit), "remapped mutated_slots must clear on end_commit");
    store.finish_flatten();
}

#[test]
fn preserve_inline_inset_and_remap_oof_candidates_after_compaction() {
    // Part A: `preserve_inline_inset` retains prior laid-out inset across style mutation and handles -0.0 / negative padding.
    let mut istore = LayoutStore::new();
    istore.begin_commit();
    let ma = istore.begin_children();
    let mut sa = CompactStyle::rune_base(FlexDirection::Row);
    sa.set_width(length(100.0));
    sa.set_height(length(50.0));
    sa.set_padding_all(10.0);
    let (a, _) = istore.sync_node(2, 1, sa, None, false, ma, false);

    let mb = istore.begin_children();
    let sb = CompactStyle::from_style(Style {
        display: Display::Flex,
        size: Size { width: length(80.0), height: length(40.0) },
        padding: Rect { left: length(8.0), top: length(-0.0), right: length(-4.0), bottom: length(3.0) },
        ..Style::DEFAULT
    });
    let (b, _) = istore.sync_node(3, 2, sb, None, false, mb, false);

    let mr = istore.begin_children();
    istore.push_child(a);
    istore.push_child(b);
    let (mut r, _) = istore.sync_node(1, 0, CompactStyle::rune_base(FlexDirection::Column), None, false, mr, false);
    istore.end_commit(&mut r, |_, _| {});

    let iroom = Size { width: AvailableSpace::Definite(200.0), height: AvailableSpace::Definite(200.0) };
    istore.compute_layout(r, iroom, |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO));
    assert_eq!(istore.box_layout(a).inset, [10.0, 10.0, 10.0, 10.0]);
    let b_inset_bits = istore.box_layout(b).inset.map(f32::to_bits);
    assert_eq!(b_inset_bits[0], 8.0_f32.to_bits());
    assert_eq!(b_inset_bits[1], 0.0_f32.to_bits());
    assert_eq!(b_inset_bits[3], 3.0_f32.to_bits());

    // Mutate inline padding on `a` without re-solving: prior laid-out inset must stay intact.
    let mut sa2 = istore.style(a).clone();
    sa2.set_padding_all(2.0);
    istore.set_style_and_mark_ancestors(a, sa2, [r]);
    assert_eq!(istore.box_layout(a).inset, [10.0, 10.0, 10.0, 10.0]);
    istore.compute_layout(r, iroom, |inputs, _, style| crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO));
    assert_eq!(istore.box_layout(a).inset, [2.0, 2.0, 2.0, 2.0]);

    // Part B: widening containing block after compaction re-positions absolute child via remapped oof_candidates.
    let mut store = LayoutStore::with_capacity(256);
    let s1 = sync_rich_scene(&mut store, 212);
    solve_scene(&mut store, s1.root);
    let mut s2 = sync_rich_scene(&mut store, 72);
    solve_scene(&mut store, s2.root);
    let before_abs = store.box_layout(s2.abs_child);

    let wrap_idx = store.mounted_node_index(40).unwrap();
    let abs_idx = store.mounted_node_index(41).unwrap();
    store.trim(false, Some(&mut s2.root), |me, slot| s2.slots[me as usize] = slot);
    let wrap_slot = s2.slots[wrap_idx];
    let abs_slot = s2.slots[abs_idx];
    assert!(store.has_cached_layout(wrap_slot), "wrapper keeps warm cached oof_candidates");

    // Update abs_child's right inset (12 -> 42) and dirty only abs_child + root so wrapper hits
    // its warm cache and bubbles its remapped oof_candidates to root's OOF positioning pass.
    let mut moved_abs = store.style(abs_slot).clone();
    moved_abs.set_absolute_inset(Rect {
        left: auto(),
        right: length(42.0),
        top: length(8.0),
        bottom: auto(),
    });
    store.set_style_and_mark_ancestors(abs_slot, moved_abs, [s2.root]);
    assert!(store.has_cached_layout(wrap_slot));

    solve_scene(&mut store, s2.root);
    assert!(
        store.last_computed_nodes() <= 3,
        "wrapper and siblings must hit warm cache (computed={})",
        store.last_computed_nodes()
    );
    let after_abs = store.box_layout(abs_slot);
    assert!(
        (after_abs.x - (before_abs.x - 30.0)).abs() < 0.01,
        "abs_child must shift -30px via remapped oof_candidates: before={} after={}",
        before_abs.x,
        after_abs.x
    );
}

#[test]
fn trim_compacts_interior_dead_holes_above_25_percent_and_256_slots() {
    let mut store = LayoutStore::new();
    let sync_with_holes = |store: &mut LayoutStore, middle_count: usize, tail_count: usize| -> (SlotId, Vec<SlotId>) {
        store.begin_commit();
        let total = 1 + middle_count + tail_count;
        let mut slots = vec![SlotId(0); total];
        let mut children = Vec::with_capacity(middle_count + tail_count);
        for i in 0..middle_count {
            let me = (1 + i) as u32;
            let key = 10_000 + i as u64;
            let m = store.begin_children();
            let mut st = CompactStyle::rune_base(FlexDirection::Row);
            st.set_width(length(20.0));
            st.set_height(length(2.0));
            let (s, _) = store.sync_node(key, me, st, None, false, m, false);
            slots[me as usize] = s;
            children.push(s);
        }
        for i in 0..tail_count {
            let me = (1 + middle_count + i) as u32;
            let key = 20_000 + i as u64;
            let m = store.begin_children();
            let mut st = CompactStyle::rune_base(FlexDirection::Row);
            st.set_width(length(24.0 + (i % 5) as f32));
            st.set_height(length(3.0));
            let (s, _) = store.sync_node(key, me, st, None, false, m, false);
            slots[me as usize] = s;
            children.push(s);
        }
        let rm = store.begin_children();
        for c in children {
            store.push_child(c);
        }
        let mut rst = CompactStyle::rune_base(FlexDirection::Column);
        rst.set_width(length(300.0));
        rst.set_height(length(400.0));
        let (mut root, _) = store.sync_node(1, 0, rst, None, false, rm, false);
        slots[0] = root;
        store.end_commit(&mut root, |me, slot| slots[me as usize] = slot);
        (root, slots)
    };

    let room = Size {
        width: AvailableSpace::Definite(300.0),
        height: AvailableSpace::Definite(400.0),
    };
    let (root1, _) = sync_with_holes(&mut store, 450, 1100);
    store.compute_layout(root1, room, |inputs, _, style| {
        crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO)
    });
    assert_eq!(store.live_count(), 1551);

    // Drop 450 interior nodes leaving 1101 live nodes: 450/1551 = 29% interior dead holes
    // (>= 256) triggers `needs_compact()` even though capacity (2048) <= 2 * 1101.
    let (mut root2, mut slots2) = sync_with_holes(&mut store, 0, 1100);
    store.compute_layout(root2, room, |inputs, _, style| {
        crate::compute_leaf_layout(inputs, style, |_, _| Size::ZERO)
    });
    assert_eq!(store.live_count(), 1101);
    assert!(store.needs_compact(), "450 interior dead holes (>25% of 1551, >=256) must trigger needs_compact()");

    let pre_root = store.box_layout(root2);
    let pre_first = store.box_layout(slots2[1]);
    let pre_mid = store.box_layout(slots2[550]);
    let pre_last = store.box_layout(slots2[1100]);
    let cap_before = store.storage_stats().slot_capacity;

    // Active trim compacts the 450 interior holes and remaps all live SlotIds cleanly.
    store.trim(false, Some(&mut root2), |me, slot| slots2[me as usize] = slot);
    let active_cap = store.storage_stats().slot_capacity;
    assert!(
        active_cap <= 1101 + 1101 / 4 && active_cap < cap_before,
        "active trim must compact >25% interior holes: before={cap_before} after={active_cap}"
    );
    assert!(!store.needs_compact(), "compacted store clears needs_compact()");
    assert_eq!(store.box_layout(root2), pre_root);
    assert_eq!(store.box_layout(slots2[1]), pre_first);
    assert_eq!(store.box_layout(slots2[550]), pre_mid);
    assert_eq!(store.box_layout(slots2[1100]), pre_last);

    // Idle rest shrinks further to exact live count and stays idempotent.
    store.trim(true, Some(&mut root2), |me, slot| slots2[me as usize] = slot);
    let idle_cap = store.storage_stats().slot_capacity;
    assert_eq!(idle_cap, 1101);
    let bytes_once = store.storage_stats().total_retained_bytes;
    store.trim(true, Some(&mut root2), |me, slot| slots2[me as usize] = slot);
    assert_eq!(store.storage_stats().total_retained_bytes, bytes_once);
    assert_eq!(store.box_layout(root2), pre_root);
    assert_eq!(store.box_layout(slots2[1100]), pre_last);

    // Purely trailing dead suffix must NOT trigger full renumbering compaction (`needs_compact`
    // stays false when capacity <= 2x live); `trim_in_place(true)` truncates it without moving SlotIds.
    let mut trail_store = LayoutStore::new();
    let sync_trailing = |store: &mut LayoutStore, head_count: usize, trailing_count: usize| -> (SlotId, Vec<SlotId>) {
        store.begin_commit();
        let total = 1 + head_count + trailing_count;
        let mut slots = vec![SlotId(0); total];
        let mut children = Vec::with_capacity(head_count + trailing_count);
        for i in 0..head_count {
            let me = (1 + i) as u32;
            let m = store.begin_children();
            let (s, _) = store.sync_node(10_000 + i as u64, me, CompactStyle::rune_base(FlexDirection::Row), None, false, m, false);
            slots[me as usize] = s;
            children.push(s);
        }
        for i in 0..trailing_count {
            let me = (1 + head_count + i) as u32;
            let m = store.begin_children();
            let (s, _) = store.sync_node(20_000 + i as u64, me, CompactStyle::rune_base(FlexDirection::Row), None, false, m, false);
            slots[me as usize] = s;
            children.push(s);
        }
        let rm = store.begin_children();
        for c in children {
            store.push_child(c);
        }
        let (mut root, _) = store.sync_node(1, 0, CompactStyle::rune_base(FlexDirection::Column), None, false, rm, false);
        slots[0] = root;
        store.end_commit(&mut root, |me, slot| slots[me as usize] = slot);
        (root, slots)
    };
    // Mount head + root first so root occupies slot 1100, then append 450 trailing nodes at
    // slots 1101..1551 and drop them so all 450 dead slots sit strictly in the trailing suffix.
    let _ = sync_trailing(&mut trail_store, 1100, 0);
    let _ = sync_trailing(&mut trail_store, 1100, 450);
    let (troot, tslots) = sync_trailing(&mut trail_store, 1100, 0);
    assert_eq!(trail_store.live_count(), 1101);
    assert!(!trail_store.needs_compact(), "purely trailing dead slots must not trigger full renumbering");
    trail_store.trim_in_place(true);
    assert_eq!(trail_store.storage_stats().slot_capacity, 1101);
    assert!(trail_store.mounted_style(1, troot).is_some());
    assert!(trail_store.mounted_style(10_000, tslots[1]).is_some());
}

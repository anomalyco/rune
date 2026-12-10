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
    assert_eq!(size_of::<RetainedSlot>(), 160);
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
    // Reserve node_idx 0 for root.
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
    let a3_idx = store.mounted_node_index(41).unwrap();
    let pre_idle_grid_box = store.box_layout(s3.grid);
    let pre_idle_border_box = store.box_layout(s3.border_box);
    let pre_idle_abs_box = store.box_layout(s3.abs_child);

    store.trim(true, Some(&mut s3.root), |me, slot| s3.slots[me as usize] = slot);
    let g3 = s3.slots[g3_idx];
    let l3 = s3.slots[l3_idx];
    let b3 = s3.slots[b3_idx];
    let a3 = s3.slots[a3_idx];

    let idle_stats = store.storage_stats();
    assert_eq!(idle_stats.cold_cache_bytes, 0, "idle_rest trim must release cache_overflows");
    assert!(idle_stats.slot_capacity <= 45, "idle_rest trim should compact slots to live count");
    assert!(idle_stats.total_retained_bytes < pre_idle_stats.total_retained_bytes);
    assert_eq!(store.box_layout(g3), pre_idle_grid_box);
    assert_eq!(store.box_layout(b3), pre_idle_border_box);
    assert_eq!(store.box_layout(a3), pre_idle_abs_box);
    assert_eq!(store.detailed_grid_info(g3).unwrap().columns.positions, pre_grid_cols);
    assert_eq!(store.measure_hash(20), Some(Some(0xDEAD_BEEF)));
    assert_eq!(store.first_baseline(l3), Some(13.5));

    // Layout still computes identically after idle rest stripped overflow caches.
    store.mark_all_dirty();
    solve_scene(&mut store, s3.root);
    assert_eq!(store.box_layout(a3), pre_idle_abs_box);
    assert_eq!(store.box_layout(b3), pre_idle_border_box);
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
    assert_eq!(store.storage_stats().cold_cache_bytes, 0);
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
    let scene = sync_rich_scene(&mut store, 20);
    solve_scene(&mut store, scene.root);

    let stats = store.storage_stats();
    assert_eq!(stats.live_nodes, 28);
    assert_eq!(stats.bytes_per_slot, size_of::<RetainedSlot>() + size_of::<u32>());
    #[cfg(target_pointer_width = "64")]
    assert_eq!(stats.bytes_per_slot, 164);

    let min_inline = stats.slot_capacity * stats.bytes_per_slot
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
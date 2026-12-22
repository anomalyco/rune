//! Unit tests for `CulledColumnCache` interval tracking, invalidation hooks, and fallbacks.

use crate::cache::NO_OVERFLOW;
use crate::flex::cull::ScrollCullTarget;
use crate::prelude::*;
use crate::scratch::{AUTO_HEIGHT_MASK, HEIGHT_MONO_SHIFT};
use crate::solver::leaf::compute_leaf_layout;

use super::cull::{
    MAX_CULL_COLUMN_CACHES, first_overflow_row_y, insert_cleared_run, keep_two_largest,
    remove_cleared_index, runs_contain,
};
use super::{LayoutStore, UNMOUNTED};

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn add_node(
    st: &mut LayoutStore,
    key: u64,
    idx: u32,
    style: LayoutStyle,
    measure: Option<u64>,
    kids: &[SlotId],
) -> SlotId {
    let m = st.begin_children();
    for &k in kids {
        st.push_child(k);
    }
    st.sync_node(key, idx, style, measure, false, m, false).0
}

fn uniform_row_style(h: f32) -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_width(percent(1.0));
    s.set_height(length(h));
    s.set_pad_left(8.0);
    s.set_pad_right(8.0);
    s.set_gap(6.0, 0.0);
    s
}

fn build_viewport_list(
    count: u32,
    root_w: f32,
    row_h: f32,
) -> (LayoutStore, SlotId, SlotId, SlotId, Vec<SlotId>) {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut rows = Vec::with_capacity(count as usize);
    for i in 0..count {
        let leaf = add_node(
            &mut st,
            10_000 + i as u64,
            1_000 + i,
            uniform_row_style(10.0),
            None,
            &[],
        );
        let row = add_node(
            &mut st,
            1_000 + i as u64,
            10 + i,
            uniform_row_style(row_h),
            None,
            &[leaf],
        );
        rows.push(row);
    }
    let mut list_s = LayoutStyle::rune_base(FlexDirection::Column);
    list_s.set_width(percent(1.0));
    let list = add_node(&mut st, 3, 2, list_s, None, &rows);
    let mut vp_s = LayoutStyle::rune_base(FlexDirection::Column);
    vp_s.set_width(percent(1.0));
    vp_s.set_grow(1.0);
    vp_s.set_min_height(length(0.0));
    vp_s.set_overflow(Overflow::Clip, Overflow::Scroll);
    let vp = add_node(&mut st, 2, 1, vp_s, None, &[list]);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_size(Size::new(length(root_w), length(200.0)));
    let root = add_node(&mut st, 1, 0, root_s, None, &[vp]);
    st.finish_flatten();
    (st, root, vp, list, rows)
}

fn solve_culled(
    st: &mut LayoutStore,
    root: SlotId,
    vp: SlotId,
    list: SlotId,
    scroll_y: f32,
    pins: Vec<u32>,
) {
    st.set_scroll_cull_targets(vec![ScrollCullTarget::new(
        list, vp, scroll_y, 0.0, false, pins,
    )]);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.scroll_cull_targets()[0].result.is_some());
}

fn cache_entry(st: &LayoutStore, list: SlotId) -> Option<super::CulledColumnCache> {
    st.cull_column_caches
        .iter()
        .copied()
        .find(|e| e.list_slot == list.0)
}

#[test]
fn cleared_run_interval_algebra() {
    let mut runs = [(0u32, 0u32); 2];
    assert!(runs_contain(runs, 5, 5));
    assert!(!runs_contain(runs, 0, 1));

    insert_cleared_run(&mut runs, 1, 50);
    assert_eq!(runs, [(1, 50), (0, 0)]);
    insert_cleared_run(&mut runs, 60, 100);
    assert_eq!(runs, [(1, 50), (60, 100)]);
    assert!(runs_contain(runs, 10, 40));
    assert!(runs_contain(runs, 60, 100));
    assert!(!runs_contain(runs, 49, 61));

    // Adjacent and overlapping inserts merge into one interval.
    insert_cleared_run(&mut runs, 50, 60);
    assert_eq!(runs, [(1, 100), (0, 0)]);
    insert_cleared_run(&mut runs, 95, 120);
    assert_eq!(runs, [(1, 120), (0, 0)]);

    // Removing an interior index splits; a second split retains the two largest runs.
    remove_cleared_index(&mut runs, 50);
    assert_eq!(runs, [(1, 50), (51, 120)]);
    remove_cleared_index(&mut runs, 10);
    assert_eq!(runs, [(11, 50), (51, 120)]);
    remove_cleared_index(&mut runs, 11);
    assert_eq!(runs, [(12, 50), (51, 120)]);
    remove_cleared_index(&mut runs, 119);
    assert_eq!(runs, [(12, 50), (51, 119)]);

    // Inserting a third disjoint interval drops the smallest.
    insert_cleared_run(&mut runs, 200, 210);
    assert_eq!(runs, [(12, 50), (51, 119)]);
    insert_cleared_run(&mut runs, 200, 400);
    assert_eq!(runs, [(51, 119), (200, 400)]);

    assert_eq!(keep_two_largest([(0, 0); 3], 0), [(0, 0); 2]);

    // `first_overflow_row_y` crossing `border_top` for both scroll and non-scroll containers.
    // Rows at y = 0, 10, 20, 30 (ch = 10, border_top = 25): first with (y - 25) + 10 > 0 is y = 20.
    assert_eq!(
        first_overflow_row_y(0.0, 0.0, 0.0, 10.0, 4, 0.0, 30.0, 25.0, 10.0, true),
        Some(20.0)
    );
    assert_eq!(
        first_overflow_row_y(0.0, 0.0, 0.0, 10.0, 4, 0.0, 30.0, 25.0, 10.0, false),
        Some(0.0)
    );
    assert_eq!(
        first_overflow_row_y(0.0, 0.0, 0.0, 10.0, 2, 0.0, 10.0, 25.0, 10.0, true),
        None
    );
}

#[test]
fn cache_invalidates_on_mutations_and_trims() {
    let (mut st, root, vp, list, rows) = build_viewport_list(80, 960.0, 20.0);
    assert!(st.cull_column_caches.is_empty());
    assert_eq!(st.cull_column_caches.capacity(), 0);

    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    let entry = cache_entry(&st, list).expect("cache populated");
    assert!(entry.all_same);
    assert_eq!(entry.materializing_slot, UNMOUNTED);
    assert_eq!(entry.cleared_runs[0].1, 80);

    // 1. Root style resize preserves the list cache and updates width via Fast path A.
    let mut wide_root = st.style(root).clone();
    wide_root.set_size(Size::new(length(1280.0), length(200.0)));
    st.set_style_and_mark_ancestors(root, wide_root, []);
    assert!(cache_entry(&st, list).is_some());
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert_eq!(st.box_layout(rows[70]).w, 1280.0);

    // 2. Child style mutation via `set_style_and_mark_ancestors` invalidates the list cache.
    st.set_style_and_mark_ancestors(rows[50], uniform_row_style(24.0), [list, vp, root]);
    assert!(cache_entry(&st, list).is_none());
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(!cache_entry(&st, list).expect("re-populated").all_same);

    // 3. `restore_style_after_subtree` on child invalidates and restores uniformity.
    st.restore_style_after_subtree(rows[50], uniform_row_style(20.0));
    assert!(cache_entry(&st, list).is_none());
    st.mark_dirty_and_ancestors(list, [vp, root]);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).expect("uniform again").all_same);

    // 4. Parent style mutation invalidates.
    let mut list_s = st.style(list).clone();
    list_s.set_gap(0.0, 2.0);
    st.set_style_and_mark_ancestors(list, list_s, [vp, root]);
    assert!(cache_entry(&st, list).is_none());
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).is_some());

    // 5. `mark_dirty_and_ancestors` preserves eligibility (only clears layout caches).
    st.mark_dirty_and_ancestors(list, [vp, root]);
    assert!(cache_entry(&st, list).is_some());

    // 6. External `compute_subtree_layout` on a culled row clears `cleared_runs` via `cache_store`.
    let before = cache_entry(&st, list).expect("cached");
    assert!(before.cleared_runs[0].0 < before.cleared_runs[0].1);
    st.compute_subtree_layout(
        rows[65],
        Size::new(
            AvailableSpace::Definite(200.0),
            AvailableSpace::Definite(20.0),
        ),
        def_leaf,
    );
    assert!(st.has_cached_layout(rows[65]));
    assert_eq!(
        cache_entry(&st, list).expect("entry kept").cleared_runs,
        [(0, 0); 2]
    );
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(!st.has_cached_layout(rows[65]));
    assert_eq!(st.cache_overflow[rows[65].0 as usize], NO_OVERFLOW);

    // 7. `sync_node` single-child style change in partial commit invalidates; abort also clears.
    st.begin_partial_commit([rows[40]]);
    let cm = st.begin_children();
    for cid in st.child_ids(rows[40]).collect::<Vec<_>>() {
        st.push_child(SlotId::from_node(cid));
    }
    st.sync_node(1_040, 50, uniform_row_style(30.0), None, false, cm, false);
    assert!(cache_entry(&st, list).is_none());
    st.abort_partial_commit();
    assert!(st.cull_column_caches.is_empty());

    // 8. Re-populate and verify `abort_partial_commit` clears even without a row style change.
    st.mark_dirty_and_ancestors(list, [vp, root]);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).is_some());
    st.begin_partial_commit([rows[40]]);
    st.abort_partial_commit();
    assert!(st.cull_column_caches.is_empty());

    // 9. `sync_node` child `measure_changed` invalidates.
    st.mark_dirty_and_ancestors(list, [vp, root]);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).is_some());
    st.begin_partial_commit([rows[39]]);
    let cm = st.begin_children();
    for cid in st.child_ids(rows[39]).collect::<Vec<_>>() {
        st.push_child(SlotId::from_node(cid));
    }
    st.sync_node(
        1_039,
        49,
        uniform_row_style(20.0),
        Some(777),
        false,
        cm,
        false,
    );
    assert!(cache_entry(&st, list).is_none());
    st.finish_partial_commit();

    // 10. `sync_node` child reorder / remove (`kids_changed`) and `clear_slot` invalidate.
    st.mark_dirty_and_ancestors(list, [vp, root]);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).is_some());
    st.begin_partial_commit([list]);
    let lm = st.begin_children();
    for &r in rows.iter().rev() {
        st.push_child(r);
    }
    let ls = st.style(list).clone();
    st.sync_node(3, 2, ls, None, false, lm, false);
    assert!(cache_entry(&st, list).is_none());
    st.finish_partial_commit();

    // 11. `splice_parked_subtree` clears `cull_column_caches`.
    st.mark_dirty_and_ancestors(list, [vp, root]);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).is_some());
    st.begin_partial_commit([]);
    let mut nodes = [(99_001u64, SlotId(0))];
    let styles = [uniform_row_style(10.0)];
    let child_ends = [0u32];
    st.splice_parked_subtree(
        &mut nodes,
        9000,
        &styles,
        &[],
        &child_ends,
        &[],
        None,
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    assert!(st.cull_column_caches.is_empty());
    st.abort_partial_commit();

    // 12. `detach_slot_for_park` via `stage_park_slots` invalidates.
    st.mark_dirty_and_ancestors(list, [vp, root]);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).is_some());
    st.begin_commit();
    st.stage_park_slots(&[rows[60]], |_| true, |_| false);
    assert!(cache_entry(&st, list).is_none());
    st.commit_staged_park_slots(&[rows[60]]);
    st.release_parked_slots([(1_060, rows[60])]);
    st.finish_flatten();

    // 13. `trim_in_place(true)` drops cache and releases backing capacity (`storage_stats` reflects it).
    let (mut st, root, vp, list, _rows) = build_viewport_list(80, 400.0, 20.0);
    let aux_before = st.storage_stats().cold_aux_bytes;
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(st.cull_column_caches.capacity() > 0);
    assert!(
        st.storage_stats().cold_aux_bytes
            >= aux_before + core::mem::size_of::<super::CulledColumnCache>()
    );
    st.trim_in_place(true);
    assert!(st.cull_column_caches.is_empty());
    assert_eq!(st.cull_column_caches.capacity(), 0);

    // 14. `compact_if_sparse` clears caches when slot compaction runs.
    let (mut st, root, vp, list, _rows) = build_viewport_list(80, 400.0, 20.0);
    st.reserve(2048);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).is_some());
    st.compact_if_sparse(|_, _| {});
    assert!(st.cull_column_caches.is_empty());

    // 14b. Removing a single child row via `clear_slot` in `finish_partial_commit` invalidates.
    let (mut st, root, vp, list, rows) = build_viewport_list(80, 400.0, 20.0);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).is_some());
    st.begin_partial_commit([rows[79]]);
    st.finish_partial_commit();
    assert!(cache_entry(&st, list).is_none());

    // 14c. `compact_children_arena` clears `cull_column_caches` when child spans relocate.
    let (mut st, root, vp, list, _rows) = build_viewport_list(80, 400.0, 20.0);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(cache_entry(&st, list).is_some());
    st.compact_children_arena();
    assert!(st.cull_column_caches.is_empty());

    // 15. `clear()` clears `cull_column_caches`.
    let (mut st, root, vp, list, _rows) = build_viewport_list(80, 400.0, 20.0);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert!(!st.cull_column_caches.is_empty());
    st.clear();
    assert!(st.cull_column_caches.is_empty());
}

#[test]
fn cache_eviction_and_fallbacks_preserve_invariants() {
    // 1. Cap at `MAX_CULL_COLUMN_CACHES` without evicting an actively materializing entry.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let dummy = add_node(&mut st, 1, 0, uniform_row_style(20.0), None, &[]);
    st.finish_flatten();
    for i in 0..(MAX_CULL_COLUMN_CACHES as u32 + 4) {
        let key = super::CullCacheKey {
            list_slot: i,
            child_start: 0,
            count: 64,
            whole_rows: false,
            gap_bits: 0,
            inset_top_bits: 0,
            inset_h_bits: 0,
            inset_left_bits: 0,
            inner_w_bits: Some(400.0f32.to_bits()),
            align_items: AlignItems::STRETCH,
        };
        st.upsert_cull_column_cache(&key, false, true, dummy.0, 1280.0);
        if i == 0 {
            st.note_cull_child_materializing(0, 99, 0);
        }
    }
    assert_eq!(st.cull_column_caches.len(), MAX_CULL_COLUMN_CACHES);
    assert!(
        st.cull_column_caches
            .iter()
            .any(|e| e.list_slot == 0 && e.materializing_slot == 99)
    );
    st.clear_scroll_cull_targets();
    assert!(
        st.cull_column_caches
            .iter()
            .all(|e| e.materializing_slot == UNMOUNTED)
    );

    // 2. `hidden_cleared_count > 0` fallback still writes boxes and clears culled caches.
    let (mut st, root, vp, list, rows) = build_viewport_list(80, 400.0, 20.0);
    st.set_hidden_cleared(rows[50].0 as usize);
    assert_eq!(st.hidden_cleared_count(), 1);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert_eq!(st.hidden_cleared_count(), 0);
    assert_eq!(st.box_layout(rows[50]).y, 1000.0);
    assert!(st.caches[rows[50].0 as usize].is_empty());

    // 3. `PartialFlattening` fallback keeps `prev_boxes` append-only and rolls back cleanly.
    let (mut st, root, vp, list, rows) = build_viewport_list(80, 400.0, 20.0);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    st.clear_box_written();
    let old_w = st.box_layout(rows[60]).w;
    st.begin_partial_commit([]);
    let mut wide = st.style(root).clone();
    wide.set_size(Size::new(length(700.0), length(200.0)));
    st.set_style_and_mark_ancestors(root, wide, []);
    solve_culled(&mut st, root, vp, list, 0.0, vec![]);
    assert_eq!(st.box_layout(rows[60]).w, 700.0);
    assert_eq!(st.prev_box_layout(rows[60]).w, old_w);
    st.abort_partial_commit();
    assert!(!st.is_box_written(rows[60]));
}

#[cfg(feature = "css-grid")]
#[test]
fn uniform_grids_present_forces_fallback_subtree_clear() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut cell_s = LayoutStyle::rune_base(FlexDirection::Row);
    cell_s.set_align_self(Some(AlignSelf::START));
    cell_s.set_justify_self(Some(AlignSelf::START));
    let mut cells = Vec::new();
    for i in 0..16u32 {
        cells.push(add_node(
            &mut st,
            50_000 + i as u64,
            5_000 + i,
            cell_s.clone(),
            None,
            &[],
        ));
    }
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_size(Size::new(length(160.0), length(40.0)));
    gs.set_grid_columns(&[(10.0, 0.0); 16]);
    gs.set_grid_rows(&[(40.0, 0.0)]);
    let grid = add_node(&mut st, 5, 4, gs, None, &cells);

    let mut rows = Vec::new();
    for i in 0..80u32 {
        rows.push(add_node(
            &mut st,
            1_000 + i as u64,
            10 + i,
            uniform_row_style(20.0),
            None,
            &[],
        ));
    }
    let mut list_s = LayoutStyle::rune_base(FlexDirection::Column);
    list_s.set_size(Size::new(length(400.0), length(200.0)));
    list_s.set_overflow(Overflow::Clip, Overflow::Scroll);
    let list = add_node(&mut st, 3, 2, list_s, None, &rows);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_size(Size::new(length(600.0), length(400.0)));
    root_s.set_align_items(AlignItems::FLEX_START);
    let root = add_node(&mut st, 1, 0, root_s, None, &[grid, list]);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(!st.uniform_grids.is_empty());
    assert!(st.has_cached_layout(rows[70]));
    st.mark_dirty_and_ancestors(list, [root]);
    st.set_scroll_cull_targets(vec![ScrollCullTarget::new(
        list,
        list,
        0.0,
        0.0,
        false,
        vec![],
    )]);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(!st.has_cached_layout(rows[70]));
    assert_eq!(st.box_layout(rows[70]).y, 1400.0);
    // Fallback leaves `cleared_runs` empty rather than claiming uniform-grid subtrees were skipped.
    assert_eq!(
        cache_entry(&st, list).expect("cached").cleared_runs,
        [(0, 0); 2]
    );
}

#[test]
fn height_mono_persists_across_resize_and_invalidates_on_mutations() {
    let fixed = |dir: FlexDirection, w: f32, h: f32| {
        let mut s = LayoutStyle::rune_base(dir);
        s.set_size(Size::new(length(w), length(h)));
        s
    };
    let sync = |st: &mut LayoutStore, key: u64, s: LayoutStyle, kids: &[(SlotId, bool)]| {
        let m = st.begin_children();
        let mut dirty = false;
        for &(k, d) in kids {
            st.push_child(k);
            dirty |= d;
        }
        let (id, self_d) = st.sync_node(key, key as u32, s, None, false, m, dirty);
        (id, self_d || dirty)
    };
    let build = |st: &mut LayoutStore,
                 root_w: f32,
                 g_wrap: FlexWrap,
                 t_wrap: FlexWrap,
                 extra_wrap: bool,
                 leaf_aspect: Option<f32>,
                 leaf_mt: f32,
                 oof_pos: Position| {
        st.begin_commit();
        let mut g0s = fixed(FlexDirection::Row, 80.0, 20.0);
        g0s.set_aspect_ratio(leaf_aspect);
        g0s.set_margin_top(leaf_mt);
        let g0 = sync(st, 10, g0s, &[]);
        let g1 = sync(st, 11, fixed(FlexDirection::Row, 80.0, 20.0), &[]);
        let mut g_s = LayoutStyle::rune_base(FlexDirection::Column);
        g_s.set_flex_wrap(g_wrap);
        let g = sync(st, 12, g_s, &[g0, g1]);

        let t_kids: Vec<_> =
            (0..4u64).map(|i| sync(st, 20 + i, fixed(FlexDirection::Row, 40.0, 30.0), &[])).collect();
        let mut t_s = LayoutStyle::rune_base(FlexDirection::Row);
        t_s.set_flex_wrap(t_wrap);
        t_s.set_flex_shrink(1.0);
        t_s.set_min_width(length(0.0));
        let t = sync(st, 25, t_s, &t_kids);

        let oof_child = sync(st, 26, LayoutStyle::rune_base(FlexDirection::Column), &[]);
        let mut oof_wrap_s = LayoutStyle::rune_base(FlexDirection::Column);
        oof_wrap_s.set_flex_wrap(FlexWrap::Wrap);
        oof_wrap_s.set_position(oof_pos);
        let oof = sync(st, 27, oof_wrap_s, &[oof_child]);

        let mut c_kids = vec![g, t, oof];
        if extra_wrap {
            let ek = sync(st, 28, fixed(FlexDirection::Row, 10.0, 10.0), &[]);
            let mut es = LayoutStyle::rune_base(FlexDirection::Row);
            es.set_flex_wrap(FlexWrap::Wrap);
            c_kids.push(sync(st, 29, es, &[ek]));
        }
        let mut c_s = LayoutStyle::rune_base(FlexDirection::Row);
        c_s.set_flex_shrink(1.0);
        c_s.set_order(1);
        let c = sync(st, 30, c_s, &c_kids);
        let p = sync(st, 1, fixed(FlexDirection::Column, root_w, 500.0), &[c]);
        st.finish_flatten();
        (p.0, c.0, g0.0, g.0, oof.0)
    };

    let hm = |st: &LayoutStore, s: SlotId| st.scratch.height_mono[s.0 as usize] >> HEIGHT_MONO_SHIFT;
    let mut st = LayoutStore::new();
    let (p, c, _, g, oof) =
        build(&mut st, 200.0, FlexWrap::NoWrap, FlexWrap::NoWrap, false, None, 0.0, Position::Absolute);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 1);
    assert_eq!(hm(&st, g), 1);
    assert_eq!(hm(&st, oof), 0, "OOF child is skipped");

    // Resizing root width (without mutating `c` or descendants) keeps `height_mono[c] == 1`.
    let (p, c, _, _, _) =
        build(&mut st, 240.0, FlexWrap::NoWrap, FlexWrap::NoWrap, false, None, 0.0, Position::Absolute);
    assert_eq!(hm(&st, c), 1);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 1);

    // Non-idle `trim_in_place(false)` preserves warm memo entries.
    st.trim_in_place(false);
    assert_eq!(hm(&st, c), 1);

    // Promoting a skipped `Position::Absolute` (memo == 0) `Wrap` child to `Relative` must still
    // walk up and invalidate `c` (not stop at `oof`'s 0 entry).
    let (p, c, _, _, _) =
        build(&mut st, 200.0, FlexWrap::NoWrap, FlexWrap::NoWrap, false, None, 0.0, Position::Relative);
    assert_eq!(hm(&st, c), 0);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 2);

    // `aspect_ratio`, negative `margin_top`, and inserting a `Wrap` grandchild each invalidate `c`.
    let (p, c, g0, g, _) =
        build(&mut st, 200.0, FlexWrap::NoWrap, FlexWrap::NoWrap, false, None, 0.0, Position::Absolute);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 1);

    let mut ar_s = fixed(FlexDirection::Row, 80.0, 20.0);
    ar_s.set_aspect_ratio(Some(1.0));
    st.set_style_and_mark_ancestors(g0, ar_s, [g, c, p]);
    assert_eq!(hm(&st, c), 0);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 2);

    let (p, c, _, _, _) =
        build(&mut st, 200.0, FlexWrap::NoWrap, FlexWrap::NoWrap, false, None, 0.0, Position::Absolute);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 1);

    let (p, c, _, _, _) =
        build(&mut st, 200.0, FlexWrap::NoWrap, FlexWrap::NoWrap, false, None, -10.0, Position::Absolute);
    assert_eq!(hm(&st, c), 0);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 2);

    let (p, c, _, _, _) =
        build(&mut st, 200.0, FlexWrap::NoWrap, FlexWrap::NoWrap, false, None, 0.0, Position::Absolute);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 1);

    let (p, c, _, _, _) =
        build(&mut st, 200.0, FlexWrap::NoWrap, FlexWrap::NoWrap, true, None, 0.0, Position::Absolute);
    assert_eq!(hm(&st, c), 0);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 2);

    // Mutating `G` and `T` from `NoWrap` -> `Wrap` switches cached `1` -> `2` and yields `h == 120.0`.
    let (p, c, _, _, _) =
        build(&mut st, 200.0, FlexWrap::NoWrap, FlexWrap::NoWrap, false, None, 0.0, Position::Absolute);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 1);
    let (p, c, _, _, _) =
        build(&mut st, 200.0, FlexWrap::Wrap, FlexWrap::Wrap, false, None, 0.0, Position::Absolute);
    assert_eq!(hm(&st, c), 0);
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 2);
    assert_eq!(st.box_layout(c).h, 120.0);

    // `abort_partial_commit` and `trim_in_place(true)` clear `height_mono`.
    st.begin_partial_commit([p]);
    st.abort_partial_commit();
    assert!(st.scratch.height_mono.is_empty());
    st.mark_all_dirty();
    st.compute_layout(p, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hm(&st, c), 2);
    st.trim_in_place(true);
    assert!(st.scratch.height_mono.is_empty());
    assert_eq!(st.scratch.height_mono.capacity(), 0);
}

#[test]
fn auto_height_memo_persists_and_invalidates_preserving_height_mono() {
    let col_full = || {
        let mut s = LayoutStyle::rune_base(FlexDirection::Column);
        s.set_width(percent(1.0));
        s
    };
    let leaf_style = |h: f32| {
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_size(Size::new(length(60.0), length(h)));
        s
    };
    let build = |st: &mut LayoutStore, root_w: f32, extra_leaf: bool| {
        st.begin_commit();
        let leaf_a = add_node(st, 10, 10, leaf_style(20.0), None, &[]);
        let mut a_kids = vec![leaf_a];
        if extra_leaf {
            a_kids.push(add_node(st, 11, 11, leaf_style(10.0), None, &[]));
        }
        let mid_a = add_node(st, 12, 12, col_full(), None, &a_kids);
        let outer_a = add_node(st, 13, 13, col_full(), None, &[mid_a]);
        let leaf_b = add_node(st, 20, 20, leaf_style(20.0), None, &[]);
        let mid_b = add_node(st, 21, 21, col_full(), None, &[leaf_b]);
        let outer_b = add_node(st, 22, 22, col_full(), None, &[mid_b]);
        let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
        root_s.set_size(Size::new(length(root_w), length(500.0)));
        root_s.set_justify_content(JustifyContent::FLEX_START);
        let root = add_node(st, 1, 1, root_s, None, &[outer_a, outer_b]);
        st.finish_flatten();
        (root, outer_a, mid_a, leaf_a, outer_b, mid_b)
    };
    let ah = |st: &LayoutStore, s: SlotId| st.scratch.height_mono[s.0 as usize] & AUTO_HEIGHT_MASK;
    let hm = |st: &LayoutStore, s: SlotId| st.scratch.height_mono[s.0 as usize] >> HEIGHT_MONO_SHIFT;
    let target = |list: SlotId, vp: SlotId| ScrollCullTarget::new(list, vp, 0.0, 0.0, false, vec![]);

    let mut st = LayoutStore::new();
    let (root, outer_a, mid_a, _, outer_b, _) = build(&mut st, 200.0, false);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    let ok_bits = ah(&st, outer_a);
    assert_ne!(ok_bits, 0);
    assert_eq!(ah(&st, mid_a), ok_bits);
    assert_eq!(ah(&st, outer_b), ok_bits);

    // Persists across `clear_transient()` and root-width resize.
    st.scratch.clear_transient();
    assert_eq!(ah(&st, outer_a), ok_bits);
    assert_eq!(ah(&st, mid_a), ok_bits);
    let (root, outer_a, mid_a, leaf_a, outer_b, mid_b) = build(&mut st, 240.0, false);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(ah(&st, outer_a), ok_bits);
    assert_eq!(ah(&st, mid_a), ok_bits);

    // `set_scroll_cull_targets` clears bits `0..6` on target + ancestor while preserving bits `6..8`.
    st.scratch.height_mono[outer_a.0 as usize] |= 1 << HEIGHT_MONO_SHIFT;
    st.scratch.height_mono[mid_a.0 as usize] |= 2 << HEIGHT_MONO_SHIFT;
    st.set_scroll_cull_targets(vec![target(mid_a, mid_a)]);
    assert_eq!(ah(&st, mid_a), 0);
    assert_eq!(ah(&st, outer_a), 0);
    assert_eq!(hm(&st, outer_a), 1);
    assert_eq!(hm(&st, mid_a), 2);
    assert_eq!(ah(&st, outer_b), ok_bits);

    // Re-layout records ineligible bits while preserving `height_mono`; clearing targets resets them.
    st.mark_all_dirty();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_ne!(ah(&st, mid_a), 0);
    assert_ne!(ah(&st, mid_a), ok_bits);
    assert_eq!(hm(&st, outer_a), 1);
    assert_eq!(hm(&st, mid_a), 2);

    // Swapping targets invalidates both removed (`mid_a`) and incoming (`mid_b`) chains.
    st.set_scroll_cull_targets(vec![target(mid_b, mid_b)]);
    assert_eq!(ah(&st, mid_a), 0);
    assert_eq!(ah(&st, outer_a), 0);
    assert_eq!(ah(&st, mid_b), 0);
    assert_eq!(ah(&st, outer_b), 0);
    assert_eq!(hm(&st, outer_a), 1);
    assert_eq!(hm(&st, mid_a), 2);

    // `take_scroll_cull_targets` and `clear_scroll_cull_targets` (incl. `vp_slot`) clear bits `0..6`.
    st.mark_all_dirty();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(ah(&st, mid_a), ok_bits);
    assert_eq!(st.take_scroll_cull_targets().len(), 1);
    assert_eq!(ah(&st, mid_b), 0);
    assert_eq!(ah(&st, outer_b), 0);
    st.set_scroll_cull_targets(vec![target(mid_b, mid_a)]);
    assert_eq!(ah(&st, mid_a), 0);
    assert_eq!(ah(&st, outer_a), 0);
    assert_eq!(hm(&st, outer_a), 1);
    st.mark_all_dirty();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    st.clear_scroll_cull_targets();
    assert_eq!(ah(&st, mid_a), 0);
    assert_eq!(ah(&st, outer_a), 0);
    assert_eq!(hm(&st, mid_a), 2);

    // Style and child mutations clear all 8 packed bits on the mutated chain.
    st.mark_all_dirty();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(ah(&st, outer_a), ok_bits);
    st.set_style_and_mark_ancestors(leaf_a, leaf_style(30.0), [mid_a, outer_a, root]);
    assert_eq!(st.scratch.height_mono[mid_a.0 as usize], 0);
    assert_eq!(st.scratch.height_mono[outer_a.0 as usize], 0);

    st.mark_all_dirty();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    st.scratch.height_mono[outer_a.0 as usize] |= 1 << HEIGHT_MONO_SHIFT;
    let (_, outer_a, mid_a, _, _, _) = build(&mut st, 240.0, true);
    assert_eq!(st.scratch.height_mono[mid_a.0 as usize], 0);
    assert_eq!(st.scratch.height_mono[outer_a.0 as usize], 0);
}

#![forbid(unsafe_code)]

use core::mem::size_of;

use taffy::geometry::{Point, Rect, Size};
use taffy::tree::Layout;

use super::*;

#[test]
fn dense_and_sparse_key_index_sync_across_mount_growth_rekey_unmount_and_trim() {
    let mut store = LayoutStore::with_capacity(16);

    // 1. Mount dense sequential keys 0..200: sparse_by_key stays completely empty.
    store.begin_commit();
    let mut slots = Vec::new();
    for k in 0..200u64 {
        let m = store.begin_children();
        let (s, _) = store.sync_node(k, k as u32, CompactStyle::default(), Some(k + 1), false, m, false);
        slots.push((k, s));
    }
    store.finish_flatten();

    assert_eq!(store.live_count(), 200);
    assert_eq!(store.sparse_by_key.len(), 0);
    assert_eq!(store.storage_stats().sparse_capacity, 0);
    assert_eq!(store.dense_live, 200);
    for &(k, s) in &slots {
        assert_eq!(store.mounted_node_index(k), Some(k as usize));
        assert_eq!(store.measure_hash(k), Some(Some(k + 1)));
        assert!(store.mounted_style(k, s).is_some());
    }

    // 2. Mount high sparse keys (including u64::MAX - 5) and a boundary key strictly above the
    //    current dense_key_cap() so it genuinely starts in sparse_by_key, then grow dense_cap past it.
    let boundary_key = store.dense_key_cap() as u64 + 64;
    let sparse_keys = [u64::MAX - 5, u64::MAX, 1_000_000, boundary_key];
    store.begin_commit();
    for &(k, _) in &slots {
        let m = store.begin_children();
        let _ = store.sync_node(k, k as u32, CompactStyle::default(), Some(k + 1), false, m, false);
    }
    let mut sparse_slots = Vec::new();
    for (i, &sk) in sparse_keys.iter().enumerate() {
        let m = store.begin_children();
        let idx = 200 + i as u32;
        let (s, _) = store.sync_node(sk, idx, CompactStyle::default(), Some(sk), false, m, false);
        sparse_slots.push((sk, s, idx));
    }
    store.finish_flatten();
    assert_eq!(store.live_count(), 204);
    assert!(store.dense_by_key.len() <= store.dense_key_cap());
    assert!(
        store.sparse_by_key.contains_key(&boundary_key),
        "boundary key {boundary_key} must start in sparse_by_key"
    );
    for &(sk, s, idx) in &sparse_slots {
        assert_eq!(store.mounted_node_index(sk), Some(idx as usize));
        assert_eq!(store.measure_hash(sk), Some(Some(sk)));
        assert!(store.mounted_style(sk, s).is_some());
    }

    // Grow past 300 nodes so dense_cap exceeds boundary_key, while keeping boundary_key & u64::MAX - 5 live.
    store.begin_commit();
    for k in 0..320u64 {
        let m = store.begin_children();
        let _ = store.sync_node(k, k as u32, CompactStyle::default(), Some(k + 1), false, m, false);
    }
    for (i, &sk) in sparse_keys.iter().enumerate() {
        let m = store.begin_children();
        let idx = 320 + i as u32;
        let _ = store.sync_node(sk, idx, CompactStyle::default(), Some(sk), false, m, false);
    }
    store.finish_flatten();
    assert_eq!(store.live_count(), 324);
    assert!(store.dense_key_cap() as u64 > boundary_key);
    assert_eq!(store.mounted_node_index(boundary_key), Some(323));
    assert_eq!(store.mounted_node_index(u64::MAX - 5), Some(320));

    // Rekey a dense key to a sparse key and a sparse key to a dense key.
    let s_dense = SlotId(store.key_get(10).unwrap());
    let s_sparse = SlotId(store.key_get(u64::MAX - 5).unwrap());
    store.begin_commit();
    let rekeys = [
        (10u64, u64::MAX - 99, s_dense, 0u32),
        (u64::MAX - 5, 10u64, s_sparse, 1u32),
    ];
    store.rekey_and_reuse_batch(rekeys.into_iter());
    let mb = store.begin_children();
    let (mut s_boundary, _) = store.sync_node(
        boundary_key,
        2,
        CompactStyle::default(),
        Some(boundary_key),
        false,
        mb,
        false,
    );
    store.finish_flatten();
    assert_eq!(store.live_count(), 3);
    assert_eq!(store.mounted_node_index(10), Some(1));
    assert_eq!(store.mounted_node_index(u64::MAX - 99), Some(0));
    assert_eq!(store.mounted_node_index(boundary_key), Some(2));
    assert_eq!(store.mounted_node_index(u64::MAX - 5), None);
    assert_eq!(store.mounted_node_index(0), None);

    // Compact via trim(false) & verify stats accounting + lookups after compaction.
    assert!(store.needs_compact());
    let mut remapped = [s_dense, s_sparse, s_boundary];
    store.trim(false, Some(&mut s_boundary), |me, new_s| remapped[me as usize] = new_s);
    assert_eq!(remapped[2], s_boundary);
    assert_eq!(store.live_count(), 3);
    assert!(store.mounted_style(u64::MAX - 99, remapped[0]).is_some());
    assert!(store.mounted_style(10, remapped[1]).is_some());
    assert!(store.mounted_style(boundary_key, remapped[2]).is_some());

    let stats = store.storage_stats();
    assert_eq!(stats.live_nodes, 3);
    assert!(
        stats.inline_buffer_bytes >= store.dense_by_key.capacity() * size_of::<u32>(),
        "storage_stats must account for dense_by_key capacity"
    );

    // Idle trim preserves live mappings and shrinks dense_by_key cleanly.
    store.trim(true, Some(&mut s_boundary), |me, new_s| remapped[me as usize] = new_s);
    assert_eq!(store.live_count(), 3);
    assert!(store.mounted_style(u64::MAX - 99, remapped[0]).is_some());
    assert!(store.mounted_style(10, remapped[1]).is_some());
    assert!(store.mounted_style(boundary_key, remapped[2]).is_some());

    // Unmount everything -> idle rest releases both dense_by_key and sparse_by_key to 0.
    store.begin_commit();
    store.finish_flatten();
    assert_eq!(store.live_count(), 0);
    store.trim(true, None, |_, _| {});
    assert_eq!(store.dense_by_key.capacity(), 0);
    assert_eq!(store.sparse_by_key.capacity(), 0);
    assert_eq!(store.storage_stats().total_retained_bytes, 0);
}

#[test]
fn set_box_layout_skips_mark_box_written_when_rect_and_inset_bits_are_unchanged() {
    let mut store = LayoutStore::new();
    store.begin_commit();

    // Slot A: zero inset (`INSET_ZERO`)
    let st_zero = CompactStyle::default();
    let ma = store.begin_children();
    let (sa, _) = store.sync_node(1, 0, st_zero, None, false, ma, false);

    // Slot B: inline length padding (`INSET_INLINE_PAD`)
    let mut st_pad = CompactStyle::default();
    st_pad.set_padding_all(8.0);
    let mb = store.begin_children();
    let (sb, _) = store.sync_node(2, 1, st_pad, None, false, mb, false);

    // Slot C: padding + border (`INSET_SIDE`)
    let mut st_border = CompactStyle::default();
    st_border.set_padding_all(4.0);
    st_border.set_border([2.0, 2.0, 2.0, 2.0]);
    let mc = store.begin_children();
    let (sc, _) = store.sync_node(3, 2, st_border, None, false, mc, false);
    store.finish_flatten();

    // Fresh store reports written until first `clear_box_written()`.
    assert!(store.is_box_written(sa));
    assert!(store.is_box_written(sb));
    assert!(store.is_box_written(sc));

    let lay_a = Layout {
        location: Point { x: 10.0, y: 20.0 },
        size: Size { width: 100.0, height: 40.0 },
        ..Layout::default()
    };
    let lay_b = Layout {
        location: Point { x: 0.0, y: 60.0 },
        size: Size { width: 120.0, height: 50.0 },
        padding: Rect { left: 8.0, right: 8.0, top: 8.0, bottom: 8.0 },
        ..Layout::default()
    };
    let lay_c = Layout {
        location: Point { x: 0.0, y: 110.0 },
        size: Size { width: 120.0, height: 50.0 },
        padding: Rect { left: 4.0, right: 4.0, top: 4.0, bottom: 4.0 },
        border: Rect { left: 2.0, right: 2.0, top: 2.0, bottom: 2.0 },
        ..Layout::default()
    };

    store.set_box_layout(sa.0 as usize, &lay_a);
    store.set_box_layout(sb.0 as usize, &lay_b);
    store.set_box_layout(sc.0 as usize, &lay_c);
    store.clear_box_written();
    assert!(!store.is_box_written(sa));
    assert!(!store.is_box_written(sb));
    assert!(!store.is_box_written(sc));

    // Writing bit-identical layouts must NOT mark any slot written.
    store.set_box_layout(sa.0 as usize, &lay_a);
    store.set_box_layout(sb.0 as usize, &lay_b);
    store.set_box_layout(sc.0 as usize, &lay_c);
    assert!(!store.is_box_written(sa), "unchanged INSET_ZERO must stay clean");
    assert!(!store.is_box_written(sb), "unchanged INSET_INLINE_PAD must stay clean");
    assert!(!store.is_box_written(sc), "unchanged INSET_SIDE must stay clean");

    // Changing a single bit in rect (0.0 -> -0.0 on location.x) marks written.
    let mut lay_b_neg0 = lay_b;
    lay_b_neg0.location.x = -0.0;
    store.set_box_layout(sb.0 as usize, &lay_b_neg0);
    assert!(store.is_box_written(sb), "sign-bit change on rect must mark written");
    assert!(!store.is_box_written(sa));
    assert!(!store.is_box_written(sc));

    // Changing inset value in INSET_SIDE marks written.
    let mut lay_c_inset = lay_c;
    lay_c_inset.border.right = 3.0;
    store.set_box_layout(sc.0 as usize, &lay_c_inset);
    assert!(store.is_box_written(sc), "inset value change must mark written");

    // Changing inset mode from INSET_SIDE -> INSET_ZERO marks written.
    store.clear_box_written();
    let mut lay_c_zero = lay_c_inset;
    lay_c_zero.padding = Rect { left: 0.0, right: 0.0, top: 0.0, bottom: 0.0 };
    lay_c_zero.border = Rect { left: 0.0, right: 0.0, top: 0.0, bottom: 0.0 };
    store.set_box_layout(sc.0 as usize, &lay_c_zero);
    assert!(store.is_box_written(sc), "INSET_SIDE -> INSET_ZERO must mark written");

    // Changing location.x on INSET_ZERO marks written.
    store.clear_box_written();
    let mut lay_a_moved = lay_a;
    lay_a_moved.location.x = 12.0;
    store.set_box_layout(sa.0 as usize, &lay_a_moved);
    assert!(store.is_box_written(sa), "moved rect must mark written");

    // Newly mounted slot with 0x0 box still starts marked written on mount.
    store.clear_box_written();
    store.begin_commit();
    let md = store.begin_children();
    let (sd, _) = store.sync_node(4, 3, CompactStyle::default(), None, false, md, false);
    assert!(store.is_box_written(sd), "newly mounted slot must be marked written");
    store.set_box_layout(sd.0 as usize, &Layout::default());
    assert!(store.is_box_written(sd), "newly mounted 0x0 slot remains marked written");
    store.finish_flatten();
}
#[test]
fn trim_in_place_demotes_surviving_high_dense_key_to_sparse_and_shrinks_dense_vec() {
    assert_eq!(LayoutStore::with_capacity(512).dense_key_cap(), 1024);
    let mut store = LayoutStore::with_capacity(1024);
    assert_eq!(store.dense_key_cap(), 2048);

    // Commit 1: mount key 1500 at SlotId(0) plus 200 trailing dense keys so key 1500 lives in
    // `dense_by_key` (`1500 < 2048`) with `dense_by_key.len() == 1501` and `sparse_by_key` empty.
    store.begin_commit();
    let m_hi = store.begin_children();
    let (s_hi, _) = store.sync_node(1500, 0, CompactStyle::default(), Some(1500), false, m_hi, false);
    assert_eq!(s_hi, SlotId(0));
    for k in 0..200u64 {
        let m = store.begin_children();
        let _ = store.sync_node(k, (k + 1) as u32, CompactStyle::default(), None, false, m, false);
    }
    store.finish_flatten();
    assert_eq!(store.dense_by_key.len(), 1501);
    assert!(store.sparse_by_key.is_empty());

    // Commit 2: unmount all trailing keys, leaving only key 1500 at SlotId(0).
    store.begin_commit();
    let m_hi = store.begin_children();
    let (s_hi2, _) = store.sync_node(1500, 0, CompactStyle::default(), Some(1500), false, m_hi, false);
    assert_eq!(s_hi2, SlotId(0));
    store.finish_flatten();
    assert_eq!(store.live_count(), 1);

    // `trim_in_place(true)` truncates trailing dead slots, shrinks `slots.capacity()` to 1
    // (`dense_key_cap() == 256`), demotes surviving key 1500 into `sparse_by_key`, and drops
    // `dense_by_key` to 0 capacity without renumbering SlotId(0).
    store.trim_in_place(true);
    assert_eq!(store.live_count(), 1);
    assert_eq!(store.dense_live, 0);
    assert_eq!(store.dense_by_key.capacity(), 0);
    assert_eq!(store.sparse_by_key.get(&1500), Some(&0));
    assert_eq!(store.mounted_node_index(1500), Some(0));
    assert_eq!(store.measure_hash(1500), Some(Some(1500)));
    assert!(store.mounted_style(1500, SlotId(0)).is_some());
}

#[test]
fn sync_node_hinted_handles_valid_stale_reused_oob_zero_and_sparse_hints_identically() {
    let mut hinted = LayoutStore::with_capacity(64);
    let mut plain = LayoutStore::with_capacity(64);

    let st_a = CompactStyle::rune_base(taffy::style::FlexDirection::Row);
    let mut st_b = CompactStyle::rune_base(taffy::style::FlexDirection::Column);
    st_b.set_padding_all(8.0);

    // Commit 1: mount keys 0 (zero-key edge case), 1, 2 (dense), and 99_999 (sparse).
    hinted.begin_commit();
    plain.begin_commit();
    let mut slots_h = Vec::new();
    let mut slots_p = Vec::new();
    for (idx, &k) in [0u64, 1, 2, 99_999].iter().enumerate() {
        let mh = hinted.begin_children();
        let (sh, dh) = hinted.sync_node_hinted(k, None, idx as u32, st_a.clone(), Some(k + 10), false, mh, false);
        let mp = plain.begin_children();
        let (sp, dp) = plain.sync_node(k, idx as u32, st_a.clone(), Some(k + 10), false, mp, false);
        assert_eq!((sh, dh), (sp, dp));
        slots_h.push(sh);
        slots_p.push(sp);
    }
    hinted.finish_flatten();
    plain.finish_flatten();

    // Commit 2: unmount key 1 (so `slots_h[1]` enters `free`), keep 0, 2, 99_999 using valid hints
    // (including key 0 and sparse key 99_999), and pass an OOB hint (`SlotId(9999)`) for a new key 3
    // that recycles `slots_h[1]`.
    hinted.begin_commit();
    plain.begin_commit();
    for (idx, (k, hint, style)) in [
        (0u64, Some(slots_h[0]), st_a.clone()),
        (2u64, Some(slots_h[2]), st_b.clone()),
        (99_999u64, Some(slots_h[3]), st_a.clone()),
        (3u64, Some(SlotId(9999)), st_a.clone()),
    ]
    .into_iter()
    .enumerate()
    {
        let mh = hinted.begin_children();
        let (sh, dh) = hinted.sync_node_hinted(k, hint, idx as u32, style.clone(), Some(k + 10), false, mh, false);
        let mp = plain.begin_children();
        let (sp, dp) = plain.sync_node(k, idx as u32, style, Some(k + 10), false, mp, false);
        assert_eq!((sh, dh), (sp, dp));
    }
    hinted.finish_flatten();
    plain.finish_flatten();

    // Commit 3: `slots_h[1]` is now owned by key 3 (reused!). Passing stale hint `Some(slots_h[1])`
    // for key 2 (actually at `slots_h[2]`), stale hint `Some(slots_h[0])` for key 99_999, and
    // stale hint `Some(slots_h[2])` for key 0 must fall back to key_get with exact parity.
    hinted.begin_commit();
    plain.begin_commit();
    for (idx, (k, hint)) in [
        (0u64, Some(slots_h[2])),
        (2u64, Some(slots_h[1])),
        (3u64, Some(slots_h[1])),
        (99_999u64, Some(slots_h[0])),
        (1u64, Some(slots_h[1])), // remounted key 1 whose old slot now belongs to key 3
    ]
    .into_iter()
    .enumerate()
    {
        let mh = hinted.begin_children();
        let (sh, dh) = hinted.sync_node_hinted(k, hint, idx as u32, st_a.clone(), Some(k + 20), false, mh, false);
        let mp = plain.begin_children();
        let (sp, dp) = plain.sync_node(k, idx as u32, st_a.clone(), Some(k + 20), false, mp, false);
        assert_eq!((sh, dh), (sp, dp));
    }
    hinted.finish_flatten();
    plain.finish_flatten();
    assert_eq!(hinted.live_count(), plain.live_count());
    for k in [0u64, 1, 2, 3, 99_999] {
        assert_eq!(hinted.mounted_node_index(k), plain.mounted_node_index(k));
        assert_eq!(hinted.measure_hash(k), plain.measure_hash(k));
    }
}

#[test]
fn quarter_octave_store_growth_stays_monotonic_amortized_and_capped_at_163840() {
    use super::slot::reserve_quarter_octave;

    let mut v: Vec<RetainedSlot> = Vec::new();
    let mut prev_cap = 0usize;
    let mut total_copied = 0usize;
    let mut cap_at_150k = 0usize;
    for i in 0..200_000usize {
        reserve_quarter_octave(&mut v, 1);
        let cap = v.capacity();
        assert!(cap >= prev_cap);
        if cap > prev_cap {
            total_copied += i;
            prev_cap = cap;
        }
        v.push(RetainedSlot::empty());
        if v.len() == 150_003 {
            cap_at_150k = v.capacity();
        }
    }
    assert!(cap_at_150k >= 150_003 && cap_at_150k <= 163_840, "cap_at_150k = {cap_at_150k}");
    assert!(total_copied <= 200_000 * 8, "amortized copies = {total_copied}");

    let mut store = LayoutStore::new();
    store.begin_commit();
    let style = CompactStyle::default();
    for k in 0..150_003u64 {
        let m = store.begin_children();
        let _ = store.sync_node(k, k as u32, style.clone(), None, false, m, false);
    }
    store.finish_flatten();
    assert!(store.slots.capacity() <= 163_840, "slots cap = {}", store.slots.capacity());
    assert!(store.node_idx.capacity() <= 163_840, "node_idx cap = {}", store.node_idx.capacity());
    assert!(store.slot_keys.capacity() <= 163_840, "slot_keys cap = {}", store.slot_keys.capacity());
    assert!(store.curr_live_slots.capacity() <= 163_840, "live cap = {}", store.curr_live_slots.capacity());
    assert!(store.dense_by_key.capacity() <= 163_840, "dense cap = {}", store.dense_by_key.capacity());
    assert_eq!(store.dense_key_cap(), store.slots.capacity().saturating_mul(2).max(256));
}

#[test]
fn key_map_usable_cap_matches_hashbrown_and_shrink_is_idempotent() {
    let boundaries = [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 14, 15, 16, 28, 29, 56, 57, 64, 112, 128];
    for k in boundaries {
        let u32_map: KeyMap<u32> = KeyMap::with_capacity_and_hasher(k, Default::default());
        let inset_map: KeyMap<[f32; 4]> = KeyMap::with_capacity_and_hasher(k, Default::default());
        let expected = tables::key_map_usable_cap(k);
        assert_eq!(u32_map.capacity(), expected, "KeyMap<u32>::with_capacity({k})");
        assert_eq!(inset_map.capacity(), expected, "KeyMap<[f32; 4]>::with_capacity({k})");
    }
    assert_eq!(tables::key_map_usable_cap(usize::MAX), usize::MAX);
    assert_eq!(tables::key_map_usable_cap(usize::MAX / 8 + 1), usize::MAX);
    let max_non_overflow = usize::MAX / 8;
    let expected_max_non_overflow = (((max_non_overflow * 8) / 7).next_power_of_two() / 8) * 7;
    assert_eq!(tables::key_map_usable_cap(max_non_overflow), expected_max_non_overflow);

    for k in [0usize, 1, 3, 4, 7, 8, 14, 15, 28, 29] {
        // Idle rest shrinks oversized table once to exact usable cap; second call does not reallocate.
        let mut idle_map: KeyMap<u32> = KeyMap::with_capacity_and_hasher(256, Default::default());
        for i in 0..k {
            idle_map.insert(i as u64, i as u32);
        }
        tables::shrink_key_map(&mut idle_map, true, 8);
        let cap_idle = idle_map.capacity();
        assert_eq!(cap_idle, tables::key_map_usable_cap(k), "idle shrink for len={k}");
        let ptr_idle = idle_map.get_key_value(&0).map(|(key, _)| core::ptr::from_ref(key));
        tables::shrink_key_map(&mut idle_map, true, 8);
        assert_eq!(idle_map.capacity(), cap_idle);
        assert_eq!(
            idle_map.get_key_value(&0).map(|(key, _)| core::ptr::from_ref(key)),
            ptr_idle,
            "second idle shrink_key_map(len={k}) must not reallocate"
        );

        // Active trim keeps 2x headroom floored at active_floor; second call does not reallocate.
        let mut active_map: KeyMap<u32> = KeyMap::with_capacity_and_hasher(256, Default::default());
        for i in 0..k {
            active_map.insert(i as u64, i as u32);
        }
        tables::shrink_key_map(&mut active_map, false, 8);
        let expected_active = if k == 0 { 0 } else { tables::key_map_usable_cap((k * 2).max(8)) };
        assert_eq!(active_map.capacity(), expected_active, "active shrink for len={k}");
        let ptr_active = active_map.get_key_value(&0).map(|(key, _)| core::ptr::from_ref(key));
        tables::shrink_key_map(&mut active_map, false, 8);
        assert_eq!(active_map.capacity(), expected_active);
        assert_eq!(
            active_map.get_key_value(&0).map(|(key, _)| core::ptr::from_ref(key)),
            ptr_active,
            "second active shrink_key_map(len={k}) must not reallocate"
        );
    }
}

#[test]
fn storage_stats_dedups_shared_cold_styles_with_stack_fast_path_and_reusable_scratch() {
    let make_styles = |count: usize| -> Vec<CompactStyle> {
        (0..count)
            .map(|i| {
                let mut s = CompactStyle::default();
                s.set_margin_left((i + 1) as f32);
                assert!(s.heap_bytes() > 0);
                s
            })
            .collect()
    };
    let mount_pairs = |store: &mut LayoutStore, styles: &[CompactStyle]| {
        store.begin_commit();
        for (i, st) in styles.iter().enumerate() {
            let m0 = store.begin_children();
            let _ = store.sync_node((i * 2) as u64, (i * 2) as u32, st.clone(), None, false, m0, false);
            let m1 = store.begin_children();
            let _ = store.sync_node(
                (i * 2 + 1) as u64,
                (i * 2 + 1) as u32,
                st.clone(),
                None,
                false,
                m1,
                false,
            );
        }
        store.finish_flatten();
    };

    // <= 32 distinct shared Rc<ColdStyle> pointers deduplicate purely on the stack (0 scratch cap).
    let styles_small = make_styles(12);
    let expected_small: usize = styles_small.iter().map(CompactStyle::heap_bytes).sum();
    let mut store = LayoutStore::new();
    mount_pairs(&mut store, &styles_small);
    let s1 = store.storage_stats();
    assert_eq!(s1.cold_style_bytes, expected_small);
    assert_eq!(store.seen_styles_scratch.borrow().capacity(), 0);
    let s2 = store.storage_stats();
    assert_eq!(s2, s1);
    assert_eq!(store.seen_styles_scratch.borrow().capacity(), 0);

    // > 32 distinct shared Rc<ColdStyle> pointers spill once into reusable scratch and stabilize.
    let styles_large = make_styles(48);
    let expected_large: usize = styles_large.iter().map(CompactStyle::heap_bytes).sum();
    mount_pairs(&mut store, &styles_large);
    let l1 = store.storage_stats();
    assert_eq!(l1.cold_style_bytes, expected_large);
    assert!(store.seen_styles_scratch.borrow().is_empty());
    let spill_cap = store.seen_styles_scratch.borrow().capacity();
    assert_eq!(spill_cap, tables::key_map_usable_cap(48));
    assert!(l1.cold_aux_bytes >= tables::hash_set_bytes(&store.seen_styles_scratch.borrow()));
    let l2 = store.storage_stats();
    assert_eq!(l2, l1);
    assert_eq!(store.seen_styles_scratch.borrow().capacity(), spill_cap);

    // Dropping back to <= 32 shared styles releases the scratch table to 0 capacity.
    mount_pairs(&mut store, &styles_small);
    let back = store.storage_stats();
    assert_eq!(back.cold_style_bytes, expected_small);
    assert_eq!(store.seen_styles_scratch.borrow().capacity(), 0);

    // Unmounting all nodes + idle rest clears any spilled scratch so retained bytes drop to 0.
    mount_pairs(&mut store, &styles_large);
    let _ = store.storage_stats();
    assert!(store.seen_styles_scratch.borrow().capacity() > 0);
    store.begin_commit();
    store.finish_flatten();
    store.trim(true, None, |_, _| {});
    assert_eq!(store.seen_styles_scratch.borrow().capacity(), 0);
    assert_eq!(store.storage_stats().total_retained_bytes, 0);
}

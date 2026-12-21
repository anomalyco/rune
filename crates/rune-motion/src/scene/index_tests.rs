use super::*;

#[test]
fn scene_index_dense_sparse_updates_removes_and_exact_heap_bytes() {
    let mut idx = SceneIndex::new();
    assert!(idx.is_empty());
    assert_eq!(idx.len(), 0);
    assert_eq!(idx.estimated_bytes(), 0);
    assert_eq!(idx.get(&0), None);
    assert_eq!(idx.remove(&0), None);

    // Inserting huge sparse IDs must NEVER blow up `dense`.
    let huge_a = u64::MAX - 5;
    let huge_b = u64::MAX;
    let high_c = 1u64 << 40;
    assert_eq!(idx.insert(huge_a, 11), None);
    assert_eq!(idx.insert(huge_b, 22), None);
    assert_eq!(idx.insert(high_c, 33), None);
    assert_eq!(idx.dense.len(), 0, "huge sparse IDs must not allocate dense storage");
    assert_eq!(idx.dense.capacity(), 0);
    assert_eq!(idx.dense_live, 0);
    assert_eq!(idx.sparse.len(), 3);
    assert_eq!(idx.len(), 3);
    assert_eq!(idx.get(&huge_a).copied(), Some(11));
    assert_eq!(idx.get(&huge_b).copied(), Some(22));
    assert_eq!(idx.get(&high_c).copied(), Some(33));

    // Sequential dense IDs resolve in `dense` without spilling to `sparse`.
    for k in 0..512u64 {
        assert_eq!(idx.insert(k, (k as u32) + 100), None);
    }
    assert_eq!(idx.dense_live, 512);
    assert_eq!(idx.sparse.len(), 3);
    assert_eq!(idx.len(), 515);
    for k in 0..512u64 {
        assert_eq!(idx.get(&k).copied(), Some((k as u32) + 100));
    }

    // Overwriting existing dense and sparse entries preserves exact counts.
    assert_eq!(idx.insert(42, 999), Some(142));
    assert_eq!(idx.insert(huge_a, 777), Some(11));
    assert_eq!(idx.dense_live, 512);
    assert_eq!(idx.sparse.len(), 3);
    assert_eq!(idx.len(), 515);
    assert_eq!(idx.get(&42).copied(), Some(999));
    assert_eq!(idx.get(&huge_a).copied(), Some(777));

    // Verify exact `estimated_bytes()` formula.
    let expected_bytes = idx.dense.capacity() * core::mem::size_of::<u32>()
        + idx.sparse.capacity() * (core::mem::size_of::<(u64, u32)>() + 1);
    assert_eq!(idx.estimated_bytes(), expected_bytes);

    // Removing and re-inserting both dense and sparse keys stays synchronized.
    assert_eq!(idx.remove(&42), Some(999));
    assert_eq!(idx.remove(&42), None);
    assert_eq!(idx.remove(&huge_a), Some(777));
    assert_eq!(idx.remove(&huge_a), None);
    assert_eq!(idx.dense_live, 511);
    assert_eq!(idx.sparse.len(), 2);
    assert_eq!(idx.len(), 513);
    assert_eq!(idx.insert(42, 555), None);
    assert_eq!(idx.insert(huge_a, 666), None);
    assert_eq!(idx.dense_live, 512);
    assert_eq!(idx.sparse.len(), 3);
    assert_eq!(idx.len(), 515);

    // Clear resets counts and lookups cleanly.
    idx.clear();
    assert!(idx.is_empty());
    assert_eq!(idx.len(), 0);
    assert_eq!(idx.dense_live, 0);
    assert_eq!(idx.get(&0), None);
    assert_eq!(idx.get(&huge_b), None);
    idx.shrink_to_live();
    assert_eq!(idx.estimated_bytes(), 0);
    assert_eq!(idx.dense.capacity(), 0);
    assert_eq!(idx.sparse.capacity(), 0);
}

#[test]
fn scene_index_promotes_sparse_keys_when_dense_grows_and_demotes_high_keys_on_shrink() {
    let mut idx = SceneIndex::new();
    // With `len == 0`, `dense_cap == 256`, so key 300 starts in `sparse`.
    assert_eq!(idx.insert(300, 1234), None);
    assert_eq!(idx.dense.len(), 0);
    assert_eq!(idx.sparse.len(), 1);
    assert_eq!(idx.get(&300).copied(), Some(1234));

    // Growing dense past 300 must promote key 300 out of `sparse` with zero double-counting.
    for k in 0..320u64 {
        if k == 300 {
            assert_eq!(idx.insert(k, 5678), Some(1234));
        } else {
            assert_eq!(idx.insert(k, k as u32), None);
        }
    }
    assert_eq!(idx.sparse.len(), 0, "key 300 must be promoted out of sparse once covered by dense");
    assert_eq!(idx.dense_live, 320);
    assert_eq!(idx.len(), 320);
    assert_eq!(idx.get(&300).copied(), Some(5678));

    // Grow to 1,200 sequential keys, then remove 0..1199 so only 1 high key (1199) survives.
    for k in 320..1_200u64 {
        assert_eq!(idx.insert(k, k as u32), None);
    }
    assert!(idx.dense.capacity() >= 1_200);
    for k in 0..1_199u64 {
        assert_eq!(idx.remove(&k), Some(if k == 300 { 5678 } else { k as u32 }));
    }
    assert_eq!(idx.len(), 1);
    assert_eq!(idx.dense_live, 1);

    // `shrink_to_live` demotes surviving high key `1199 >= dense_cap(256)` into `sparse` and
    // releases `dense` down to 0 bytes so 1 high ID never pins a large dense vector at rest.
    idx.shrink_to_live();
    assert_eq!(idx.len(), 1);
    assert_eq!(idx.dense_live, 0);
    assert_eq!(idx.dense.len(), 0);
    assert_eq!(idx.dense.capacity(), 0);
    assert_eq!(idx.sparse.len(), 1);
    assert_eq!(idx.get(&1_199).copied(), Some(1_199));

    // Second shrink is completely idempotent.
    let bytes_after_first = idx.estimated_bytes();
    idx.shrink_to_live();
    assert_eq!(idx.estimated_bytes(), bytes_after_first);
    assert_eq!(idx.get(&1_199).copied(), Some(1_199));
}

#[test]
fn scene_shrink_to_live_demotes_surviving_high_node_id_in_active_and_resting_trees() {
    // Resting-only scene: 1,000 sequential resting nodes, unmount 0..999 leaving only NodeId(999).
    let mut resting_scene = Scene::new();
    for k in 0..1_000u64 {
        resting_scene.insert_lazy_resting(
            NodeId(k),
            None,
            None,
            Rect::new(k as f32, 0.0, 20.0, 10.0),
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
    }
    resting_scene.frame_at(0.0);
    let peak_bytes = resting_scene.estimated_bytes();
    for k in 0..999u64 {
        resting_scene.unmount(NodeId(k));
    }
    resting_scene.frame_at(0.1);
    resting_scene.frame_at(0.2);
    assert_eq!(resting_scene.len(), 1);
    assert_eq!(resting_scene.materialized_len(), 0);

    resting_scene.shrink_to_live();
    assert_eq!(resting_scene.index.dense.capacity(), 0, "surviving high resting ID must not pin dense");
    assert_eq!(resting_scene.index.sparse.len(), 1);
    assert_eq!(resting_scene.presented(NodeId(999)).expect("surviving resting node").rect.x, 999.0);
    let rested_bytes = resting_scene.estimated_bytes();
    assert!(rested_bytes < peak_bytes / 4, "rested={rested_bytes} vs peak={peak_bytes}");
    resting_scene.shrink_to_live();
    assert_eq!(resting_scene.estimated_bytes(), rested_bytes, "second shrink_to_live is idempotent");

    // Active scene with swap-remove/unmount + huge sparse ID.
    let mut active_scene = Scene::new();
    let sparse_id = NodeId(u64::MAX - 5);
    active_scene.insert(sparse_id, NodeSpec::new(Rect::new(5.0, 7.0, 30.0, 12.0)), Mount::Initial);
    assert_eq!(active_scene.index.dense.capacity(), 0);
    for k in 0..500u64 {
        active_scene.insert(NodeId(k), NodeSpec::new(Rect::new(0.0, k as f32, 40.0, 10.0)), Mount::Initial);
    }
    active_scene.frame_at(0.0);
    for k in 0..499u64 {
        active_scene.unmount(NodeId(k));
    }
    active_scene.frame_at(0.1);
    active_scene.shrink_to_live();
    assert_eq!(active_scene.len(), 2);
    assert_eq!(active_scene.index.dense.capacity(), 0, "both NodeId(499) and sparse_id demote to sparse");
    assert_eq!(active_scene.index.sparse.len(), 2);
    assert_eq!(active_scene.presented(NodeId(499)).expect("499 survives").rect.y, 499.0);
    assert_eq!(active_scene.presented(sparse_id).expect("sparse_id survives").rect.x, 5.0);
    let active_bytes = active_scene.estimated_bytes();
    active_scene.shrink_to_live();
    assert_eq!(active_scene.estimated_bytes(), active_bytes);
}

#[test]
fn resting_world_pose_and_child_world_pose_match_eager_across_deep_chains_and_promoted_parents() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    lazy.set_pixel_scale(1.5);
    eager.set_pixel_scale(1.5);

    // Build a 40-deep nested chain (exceeding the 32-slot inline stack to exercise overflow too).
    const DEPTH: usize = 40;
    let mut parent_id: Option<NodeId> = None;
    let mut parent_slot: Option<u32> = None;
    for d in 0..DEPTH {
        let id = NodeId((d + 1) as u64);
        let frame = Rect::new((d as f32) * 1.25 + 0.5, (d as f32) * 3.75 + 0.25, 200.0 - d as f32, 24.0);
        let slot = lazy.insert_lazy_resting(
            id,
            parent_id,
            parent_slot,
            frame,
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        let mut spec = NodeSpec::new(frame);
        if let Some(pid) = parent_id {
            spec = spec.parent(pid);
        }
        eager.insert(id, spec, Mount::Initial);
        parent_id = Some(id);
        parent_slot = Some(slot);
    }

    // Before first frame, all queries must return None.
    for d in 0..DEPTH {
        let id = NodeId((d + 1) as u64);
        assert_eq!(lazy.exact_scroll_pose(id), None);
        assert_eq!(lazy.resting_child_world_pose(id, (d > 0).then_some(NodeId(d as u64)), (0.0, 0.0)), None);
    }

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.resting_len(), DEPTH);

    let mut prev_origin = (0.0f64, 0.0f64);
    for d in 0..DEPTH {
        let id = NodeId((d + 1) as u64);
        let pid = (d > 0).then_some(NodeId(d as u64));
        let expected_pose = eager.exact_scroll_pose(id).expect("eager scroll pose");
        let lazy_pose = lazy.exact_scroll_pose(id).expect("lazy scroll pose");
        assert_eq!(lazy_pose, expected_pose, "depth {d}: exact_scroll_pose");

        let child_pose = lazy
            .resting_child_world_pose(id, pid, prev_origin)
            .expect("resting_child_world_pose");
        assert_eq!(child_pose, expected_pose, "depth {d}: resting_child_world_pose");

        // Mismatched parent_id falls back cleanly to exact_scroll_pose.
        let fallback_pose = lazy
            .resting_child_world_pose(id, Some(NodeId(999_999)), (12345.0, 67890.0))
            .expect("fallback pose");
        assert_eq!(fallback_pose, expected_pose, "depth {d}: mismatched parent fallback");

        assert_eq!(lazy.presented(id), eager.presented(id), "depth {d}: presented");
        assert_eq!(lazy.exact_rect(id), eager.exact_rect(id), "depth {d}: exact_rect");
        assert_eq!(lazy.rest(id), eager.rest(id), "depth {d}: rest");
        prev_origin = (lazy.exact_x_f64(id).unwrap(), lazy.exact_y_f64(id).unwrap());
    }

    // Promote an intermediate ancestor (depth 10) by animating its frame while deeper descendants
    // stay resting until promoted, and verify still + moving parent parity.
    let promoted = NodeId(10);
    let new_frame = Rect::new(50.0, 80.0, 190.0, 24.0);
    lazy.set_frame(promoted, new_frame, Spring::SMOOTH);
    eager.set_frame(promoted, new_frame, Spring::SMOOTH);
    lazy.frame_at(0.05);
    eager.frame_at(0.05);

    let mut prev_origin_mid = (0.0f64, 0.0f64);
    for d in 0..DEPTH {
        let id = NodeId((d + 1) as u64);
        let pid = (d > 0).then_some(NodeId(d as u64));
        let expected_pose = eager.exact_scroll_pose(id).expect("mid eager pose");
        assert_eq!(lazy.exact_scroll_pose(id), Some(expected_pose), "mid depth {d}: exact_scroll_pose");
        assert_eq!(
            lazy.resting_child_world_pose(id, pid, prev_origin_mid),
            Some(expected_pose),
            "mid depth {d}: resting_child_world_pose"
        );
        assert_eq!(lazy.rest(id), eager.rest(id), "mid depth {d}: rest");
        assert_eq!(lazy.exact_rest_with_y_f64(id), eager.exact_rest_with_y_f64(id), "mid depth {d}: exact_rest_with_y_f64");
        prev_origin_mid = (lazy.exact_x_f64(id).unwrap(), lazy.exact_y_f64(id).unwrap());
    }

    // Settle and verify depth-1 active parent + resting child after adding a new resting child.
    lazy.frame_at(5.0);
    eager.frame_at(5.0);
    let leaf = NodeId(500);
    let leaf_frame = Rect::new(12.5, 7.25, 30.0, 14.0);
    lazy.insert_lazy_resting(
        leaf,
        Some(promoted),
        lazy.slot_of(promoted),
        leaf_frame,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    eager.insert(leaf, NodeSpec::new(leaf_frame).parent(promoted), Mount::Initial);
    lazy.frame_at(5.016);
    eager.frame_at(5.016);

    assert_eq!(lazy.resting_len(), 1, "new child of settled active parent stays resting");
    let p_origin = (lazy.exact_x_f64(promoted).unwrap(), lazy.exact_y_f64(promoted).unwrap());
    assert_eq!(lazy.exact_scroll_pose(leaf), eager.exact_scroll_pose(leaf));
    assert_eq!(lazy.resting_child_world_pose(leaf, Some(promoted), p_origin), eager.exact_scroll_pose(leaf));
    assert_eq!(lazy.presented(leaf), eager.presented(leaf));
    assert_eq!(lazy.rest(leaf), eager.rest(leaf));
}

#[test]
fn scene_index_interleaved_sparse_even_and_dense_odd_ids_promote_geometrically() {
    const N: u64 = 2_048;
    const BASE: u64 = 16_384;
    const LOW: u64 = 4_096;
    let mut idx = SceneIndex::new();

    // 1. Insert N sparse even IDs well above dense_cap (max 4*N = 8,192 < BASE).
    for i in 0..N {
        let k = BASE + i * 2;
        assert_eq!(idx.insert(k, (k as u32) ^ 0x55AA), None);
    }
    assert_eq!(idx.dense.len(), 0);
    assert_eq!(idx.sparse.len(), N as usize);
    assert_eq!(idx.promote_scans, 0);

    // 2. Insert LOW sequential IDs (0..LOW) below sparse_min_key (BASE): zero sparse scans.
    for k in 0..LOW {
        assert_eq!(idx.insert(k, k as u32), None);
    }
    assert_eq!(idx.dense.len(), LOW as usize);
    assert_eq!(idx.dense_live, LOW as usize);
    assert_eq!(idx.sparse.len(), N as usize);
    assert_eq!(idx.promote_scans, 0, "low dense inserts below sparse_min_key must not scan sparse");

    // 3. Insert N intervening odd IDs crossing every sparse even key. Geometric doubling promotes
    //    covered sparse entries in O(log N) scans rather than O(N^2).
    for i in 0..N {
        let k = BASE + i * 2 + 1;
        assert_eq!(idx.insert(k, (k as u32) ^ 0xAA55), None);
    }
    assert!(
        idx.promote_scans >= 1 && idx.promote_scans <= 16,
        "expected O(log N) geometric sparse promotions for N={N}, got {}",
        idx.promote_scans
    );

    // 4. Adversarial boundary creep: insert sparse even + odd IDs just above current dense_cap
    //    while dense_cap grows linearly (+4/insert) below 2 * dense.len(). Must not trigger
    //    repeated O(|sparse|) scans on every insert.
    const CREEP_BASE: u64 = 33_000;
    const CREEP_N: u64 = 512;
    let scans_before_creep = idx.promote_scans;
    for i in 0..CREEP_N {
        let even = CREEP_BASE + i * 4;
        assert_eq!(idx.insert(even, (even as u32) ^ 0x1357), None);
    }
    for i in 0..CREEP_N {
        let odd = CREEP_BASE + i * 4 + 1;
        assert_eq!(idx.insert(odd, (odd as u32) ^ 0x2468), None);
    }
    assert!(
        idx.promote_scans - scans_before_creep <= 4,
        "boundary creep must not scan sparse linearly: delta={}",
        idx.promote_scans - scans_before_creep
    );

    // Verify exact counts, disjointness, and every lookup across all phases.
    let expected_total = (LOW + N * 2 + CREEP_N * 2) as usize;
    assert_eq!(idx.len(), expected_total);
    assert_eq!(idx.dense_live + idx.sparse.len(), expected_total);
    for &sk in idx.sparse.keys() {
        assert!(
            sk >= idx.dense.len() as u64,
            "disjointness violated: sparse key {sk} < dense.len() {}",
            idx.dense.len()
        );
    }
    for k in 0..LOW {
        assert_eq!(idx.get(&k).copied(), Some(k as u32));
    }
    for i in 0..N {
        let even = BASE + i * 2;
        let odd = even + 1;
        assert_eq!(idx.get(&even).copied(), Some((even as u32) ^ 0x55AA));
        assert_eq!(idx.get(&odd).copied(), Some((odd as u32) ^ 0xAA55));
    }
    for i in 0..CREEP_N {
        let even = CREEP_BASE + i * 4;
        let odd = even + 1;
        assert_eq!(idx.get(&even).copied(), Some((even as u32) ^ 0x1357));
        assert_eq!(idx.get(&odd).copied(), Some((odd as u32) ^ 0x2468));
    }
}

#[test]
fn resting_root_negative_zero_normalizes_to_positive_zero_bit_identically() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let id = NodeId(1);
    let neg_zero_frame = Rect::new(-0.0, -0.0, 40.0, 20.0);
    lazy.insert_lazy_resting(
        id,
        None,
        None,
        neg_zero_frame,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    eager.insert(id, NodeSpec::new(neg_zero_frame), Mount::Initial);
    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    assert_eq!(lazy.exact_x_f64(id).unwrap().to_bits(), eager.exact_x_f64(id).unwrap().to_bits());
    assert_eq!(lazy.exact_y_f64(id).unwrap().to_bits(), eager.exact_y_f64(id).unwrap().to_bits());
    assert_eq!(lazy.exact_x_f64(id).unwrap().to_bits(), 0.0f64.to_bits());
    assert_eq!(lazy.exact_y_f64(id).unwrap().to_bits(), 0.0f64.to_bits());

    let (lr, ly, la) = lazy.exact_scroll_pose(id).unwrap();
    let (er, ey, ea) = eager.exact_scroll_pose(id).unwrap();
    assert_eq!(lr.x.to_bits(), er.x.to_bits());
    assert_eq!(lr.y.to_bits(), er.y.to_bits());
    assert_eq!(ly.to_bits(), ey.to_bits());
    assert_eq!(la.to_bits(), ea.to_bits());

    let (cr, cy, ca) = lazy.resting_child_world_pose(id, None, (0.0, 0.0)).unwrap();
    assert_eq!(cr.x.to_bits(), er.x.to_bits());
    assert_eq!(cr.y.to_bits(), er.y.to_bits());
    assert_eq!(cy.to_bits(), ey.to_bits());
    assert_eq!(ca.to_bits(), ea.to_bits());

    let lp = lazy.presented(id).unwrap();
    let ep = eager.presented(id).unwrap();
    assert_eq!(lp.rect.x.to_bits(), ep.rect.x.to_bits());
    assert_eq!(lp.rect.y.to_bits(), ep.rect.y.to_bits());
}

#[test]
fn sparse_sort_helpers_preserve_order_duplicates_and_key_ties() {
    let mut empty: [u32; 0] = [];
    sparse::sort_u32(&mut empty);
    let mut one = [7u32];
    sparse::sort_u32(&mut one);
    assert_eq!(one, [7]);
    let mut sorted_u32 = [1u32, 2, 2, 5];
    sparse::sort_u32(&mut sorted_u32);
    assert_eq!(sorted_u32, [1, 2, 2, 5]);
    let mut unsorted_u32 = [5u32, 1, 2, 1];
    sparse::sort_u32(&mut unsorted_u32);
    assert_eq!(unsorted_u32, [1, 1, 2, 5]);

    // Identity bijection: both sorted fast path and unsorted identity-skip path.
    let id_order = [0u32, 1, 2, 3, 4];
    let mut id_sorted = [0u32, 2, 2, 4];
    sparse::sort_slots_by_order(&mut id_sorted, &id_order, &id_order);
    assert_eq!(id_sorted, [0, 2, 2, 4]);
    let mut id_unsorted = [4u32, 1, 3, 1, 0];
    sparse::sort_slots_by_order(&mut id_unsorted, &id_order, &id_order);
    assert_eq!(id_unsorted, [0, 1, 1, 3, 4]);

    // Non-identity bijection: order = [3, 0, 4, 1, 2].
    let order = [3u32, 0, 4, 1, 2];
    let order_pos = [1u32, 3, 4, 0, 2];
    sparse::sort_slots_by_order(&mut empty, &order_pos, &order);
    let mut single_slot = [2u32];
    sparse::sort_slots_by_order(&mut single_slot, &order_pos, &order);
    assert_eq!(single_slot, [2]);
    let mut perm_sorted = [3u32, 0, 0, 4, 2];
    sparse::sort_slots_by_order(&mut perm_sorted, &order_pos, &order);
    assert_eq!(perm_sorted, [3, 0, 0, 4, 2]);
    let mut perm_unsorted = [2u32, 4, 1, 3, 0, 4];
    sparse::sort_slots_by_order(&mut perm_unsorted, &order_pos, &order);
    assert_eq!(perm_unsorted, [3, 0, 4, 4, 1, 2]);

    // `sort_slots_by_u64_keys` breaks equal-key ties by ascending slot index (inline and heap).
    let keys_small = [10u64, 5, 10, 5, 20];
    let mut tie_inline = [3u32, 1, 2, 0, 0, 4];
    sparse::sort_slots_by_u64_keys(&mut tie_inline, &keys_small);
    assert_eq!(tie_inline, [1, 3, 0, 0, 2, 4]);
    let mut sorted_inline = [1u32, 3, 0, 0, 2, 4];
    sparse::sort_slots_by_u64_keys(&mut sorted_inline, &keys_small);
    assert_eq!(sorted_inline, [1, 3, 0, 0, 2, 4]);

    let keys_heap: Vec<u64> = (0..48u64).map(|i| i / 4).collect();
    let mut heap_slots: Vec<u32> = (0..48u32).rev().collect();
    sparse::sort_slots_by_u64_keys(&mut heap_slots, &keys_heap);
    let expected_heap: Vec<u32> = (0..48u32).collect();
    assert_eq!(heap_slots, expected_heap);
    sparse::sort_slots_by_u64_keys(&mut heap_slots, &keys_heap);
    assert_eq!(heap_slots, expected_heap);
}

#[test]
fn intern_tables_preserve_ids_across_lookup_promotion_and_compaction() {
    let mut visuals = VisualTable::new();
    let mut transitions = TransitionTable::new();
    assert_eq!(visuals.intern_fresh(NodeId(0), Corners::ZERO, Color::TRANSPARENT), VisualId::DEFAULT);
    let neg_zero = visuals.intern_fresh(NodeId(1), Corners([-0.0, 0.0, 0.0, 0.0]), Color::TRANSPARENT);
    assert_ne!(neg_zero, VisualId::DEFAULT);

    // Cross both `LINEAR_SCAN_LIMIT` (32) and the first hash-table capacity boundary (56).
    let mut vids = Vec::with_capacity(64);
    let mut tids = Vec::with_capacity(64);
    for i in 1..=64u32 {
        let r = Corners::all(i as f32);
        let c = Color::rgba(i as f32 / 64.0, 0.25, 0.5, 1.0);
        let t = Transition::offset(i as f32, 0.0);
        vids.push(visuals.intern(NodeId(u64::from(i)), r, c));
        tids.push(transitions.intern(NodeId(u64::from(i)), t));
    }
    assert_eq!(visuals.len(), 66);
    assert_eq!(transitions.len(), 64);
    for i in 1..=64u32 {
        let r = Corners::all(i as f32);
        let c = Color::rgba(i as f32 / 64.0, 0.25, 0.5, 1.0);
        let t = Transition::offset(i as f32, 0.0);
        assert_eq!(visuals.intern(NodeId(1000 + u64::from(i)), r, c), vids[(i - 1) as usize]);
        assert_eq!(transitions.intern(NodeId(1000 + u64::from(i)), t), tids[(i - 1) as usize]);
    }
    assert_eq!(visuals.intern_fresh(NodeId(2000), Corners::ZERO, Color::TRANSPARENT), VisualId::DEFAULT);

    // Compact shared entries across active and resting nodes (exercising inline and heap remap).
    let mut scene = Scene::new();
    let frame = Rect::new(0.0, 0.0, 16.0, 16.0);
    for i in 0..80u64 {
        let r = Corners::all((i % 70 + 1) as f32);
        let c = Color::rgba(0.1, 0.2, (i % 70 + 1) as f32 / 70.0, 1.0);
        let t = Transition::offset((i % 70 + 1) as f32, 0.0);
        scene.insert(NodeId(i), NodeSpec::new(frame).radius(r).fill(c).transition(t), Mount::Initial);
        scene.insert_lazy_resting(NodeId(1000 + i), None, None, frame, 1.0, r, c, Some(t), false, 0.0);
    }
    for i in 0..20u64 {
        scene.unmount(NodeId(i));
        scene.unmount(NodeId(1000 + i));
    }
    // 70 custom entries > `REMAP_INLINE` (64) with 120 live nodes exercises heap remap.
    scene.shrink_to_live();
    assert_eq!((scene.visuals.len(), scene.transitions.len()), (61, 60));
    for i in 20..25u64 {
        scene.unmount(NodeId(i));
        scene.unmount(NodeId(1000 + i));
    }
    // <= 64 entries now exercises the stack-backed inline remap path and idempotency.
    scene.shrink_to_live();
    assert_eq!((scene.visuals.len(), scene.transitions.len()), (56, 55));
    let bytes = scene.estimated_bytes();
    scene.shrink_to_live();
    assert_eq!((scene.visuals.len(), scene.transitions.len(), scene.estimated_bytes()), (56, 55, bytes));
    scene.frame_at(0.0);
    for i in 25..80u64 {
        let expected_r = Corners::all((i % 70 + 1) as f32);
        let expected_c = Color::rgba(0.1, 0.2, (i % 70 + 1) as f32 / 70.0, 1.0);
        let expected_t = Transition::offset((i % 70 + 1) as f32, 0.0);
        let slot = scene.slot(NodeId(i)).expect("active node slot");
        assert_eq!(scene.node_transition(slot), expected_t);
        let active = scene.presented(NodeId(i)).expect("active node presented");
        assert_eq!((active.radius, active.fill), (expected_r, expected_c));
        let resting = scene.presented(NodeId(1000 + i)).expect("resting node presented");
        assert_eq!((resting.radius, resting.fill), (expected_r, expected_c));
    }
}

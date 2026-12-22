use std::cell::Cell;

use rune_core::rest_hooks::{hash_usable_cap, run_thread_rest_hooks, run_thread_trim_hooks};
use rune_motion::NodeId;

use super::super::scan::{
    SCAN_DELTA_REST_EPOCH, SCAN_DELTA_SCRATCH, SCAN_MAX_CAP, SCAN_TRIM_CAP, ScanDeltaScratch,
    TAG_BOTH, TAG_NEW, TAG_OLD, TreeScanSummary, scan_pool, with_scan_delta_scratch,
};
use super::{
    UNKEYED_ABS_MAX_CAP, UNKEYED_OLD_BY_ID_MAX_CAP, UNKEYED_OLD_PARENT_MAX_CAP,
    UNKEYED_REST_EPOCH, UNKEYED_SCRATCH, UNKEYED_TRIM_CAP, UnkeyedScratch, fill_old_parent_map,
    unkeyed_pool, with_unkeyed_scratch,
};
use crate::el::Visual;
use crate::runtime::anchor::layout::deferred::{
    PlaceScratch, park_place_scratch_for_test, place_rest_epoch, place_scratch_stats,
    recycle_clean_text_spans, seed_all_place_vecs_for_test, take_place_scratch_for_test,
    with_place_scratch_borrowed_for_test,
};
use crate::runtime::selection::selectable::virtual_selection::order::{
    INVALID_PREORDER_RANK_KEY, PREORDER_RANK_TRIM_CAP, preorder_rank_cache_stats,
    preorder_rank_for_test, seed_preorder_rank_cache_for_test,
    with_preorder_rank_cache_borrowed_for_test,
};
use crate::runtime::types::{self, Node};

fn run_on_fresh_thread(f: fn()) {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(f).join().expect("fresh thread finished");
    #[cfg(target_arch = "wasm32")]
    f();
}

fn bare_node(id: u64, parent: Option<usize>) -> Node {
    Node {
        id: NodeId(id), path: types::NodePath::empty(), key: types::NodeKey::NONE,
        handlers: Default::default(), cold: types::NodeColdSlot::NONE, vis: Visual::default(),
        taffy: rune_layout::SlotId::default(), epoch: 1u32, flags: types::NodeFlags::default(),
        parent_idx: types::ParentIdx::from_option(parent), role_tag: crate::el::RoleTag::GROUP,
        vis_flags: crate::el::VisualFlags::default(), hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
        motion_idx: types::NodeTables::DEFAULT_MOTION, geom_flags: types::NodeGeomFlags::ZERO,
        layout_flags: types::NodeLayoutFlags::default(), lang_idx: types::NodeTables::NO_LANG,
    }
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13u32; x ^= x >> 7u32; x ^= x << 17u32;
    *state = x;
    x
}

fn reference_two_vec_merge(streams: [&[usize]; 7]) -> Vec<(usize, u64)> {
    let [removed, parked, inserted, unparked, updated, undo_updated, exiting] = streams;
    let mut rem = Vec::new();
    for s in [removed, parked, updated, undo_updated, exiting] { rem.extend_from_slice(s); }
    rem.sort_unstable();
    rem.dedup();
    let mut ins = Vec::new();
    for s in [inserted, unparked, updated, undo_updated, exiting] { ins.extend_from_slice(s); }
    ins.sort_unstable();
    ins.dedup();
    let (mut out, mut ir, mut ii) = (Vec::new(), 0usize, 0usize);
    while ir < rem.len() || ii < ins.len() {
        match (rem.get(ir).copied(), ins.get(ii).copied()) {
            (Some(r), Some(i)) if r < i => { ir += 1usize; out.push((r, TAG_OLD)); }
            (Some(r), Some(i)) if i < r => { ii += 1usize; out.push((i, TAG_NEW)); }
            (Some(r), Some(_)) => { ir += 1usize; ii += 1usize; out.push((r, TAG_BOTH)); }
            (Some(r), None) => { ir += 1usize; out.push((r, TAG_OLD)); }
            (None, Some(i)) => { ii += 1usize; out.push((i, TAG_NEW)); }
            (None, None) => break,
        }
    }
    out
}

fn collect_coalesced(sc: &mut ScanDeltaScratch) -> Vec<(usize, u64)> {
    let mut out = Vec::new();
    sc.for_each_coalesced(|s, tag| out.push((s, tag)));
    out
}

fn scan_stats() -> Option<(usize, usize)> {
    SCAN_DELTA_SCRATCH
        .try_with(|c| { let s = c.try_borrow().ok()?; let v = s.as_ref()?; Some((v.entries.len(), v.entries.capacity())) })
        .ok()
        .flatten()
}

fn scan_epoch() -> u64 { SCAN_DELTA_REST_EPOCH.try_with(Cell::get).unwrap_or(0u64) }

fn unkeyed_stats() -> Option<[(usize, usize); 3]> {
    UNKEYED_SCRATCH.try_with(|c| {
        let s = c.try_borrow().ok()?;
        let v = s.as_ref()?;
        Some([(v.old_by_id.len(), v.old_by_id.capacity()), (v.old_parent_map.len(), v.old_parent_map.capacity()), (v.abs_parents.len(), v.abs_parents.capacity())])
    }).ok().flatten()
}

fn unkeyed_epoch() -> u64 { UNKEYED_REST_EPOCH.try_with(Cell::get).unwrap_or(0u64) }

#[test]
fn scan_delta_coalescing_edge_cases_and_large_slots() {
    let mut sc = ScanDeltaScratch::default();
    assert!(collect_coalesced(&mut sc).is_empty());
    for tag in [TAG_OLD, TAG_NEW, TAG_BOTH] {
        sc.entries.clear();
        sc.push_tagged(4usize, tag);
        assert_eq!(collect_coalesced(&mut sc).as_slice(), [(4usize, tag)].as_slice());
    }
    sc.entries.clear();
    for (slot, tag) in [
        (9usize, TAG_NEW), (2usize, TAG_OLD), (9usize, TAG_OLD), (0usize, TAG_BOTH),
        (2usize, TAG_OLD), (5usize, TAG_NEW), (5usize, TAG_BOTH), (9usize, TAG_NEW),
    ] {
        sc.push_tagged(slot, tag);
    }
    assert_eq!(
        collect_coalesced(&mut sc).as_slice(),
        [(0usize, TAG_BOTH), (2usize, TAG_OLD), (5usize, TAG_BOTH), (9usize, TAG_BOTH)].as_slice(),
    );
    // High-bit 32-bit slots must stay distinct from low slots on 32-bit `wasm32`.
    let (hi30, hi32) = ((1usize << 30usize) + 7usize, u32::MAX as usize);
    sc.entries.clear();
    for (slot, tag) in [(hi32, TAG_NEW), (hi30, TAG_OLD), (hi32, TAG_OLD), (7usize, TAG_NEW)] {
        sc.push_tagged(slot, tag);
    }
    assert_eq!(
        collect_coalesced(&mut sc).as_slice(),
        [(7usize, TAG_NEW), (hi30, TAG_OLD), (hi32, TAG_BOTH)].as_slice(),
    );
    #[cfg(target_pointer_width = "64")]
    {
        let (hi40, hi62) = ((1usize << 40usize) + 3usize, (u64::MAX >> 2u32) as usize);
        sc.entries.clear();
        for (slot, tag) in [(hi62, TAG_OLD), (hi40, TAG_BOTH), (hi62, TAG_NEW)] {
            sc.push_tagged(slot, tag);
        }
        assert_eq!(collect_coalesced(&mut sc).as_slice(), [(hi40, TAG_BOTH), (hi62, TAG_BOTH)].as_slice());
    }
}

#[test]
fn scan_delta_coalescing_randomized_parity_vs_two_vec_merge() {
    let mut seed = 0x51A7_9E37_79B9_7F4Au64;
    let mut sc = ScanDeltaScratch::default();
    for case in 0usize..128usize {
        let universe = [4usize, 19usize, 64usize, 257usize][case % 4usize];
        let base = if case % 8usize == 7usize { 1usize << 30usize } else { 0usize };
        let mut gen_vec = || -> Vec<usize> {
            let len = (xorshift64(&mut seed) % 24u64) as usize;
            (0usize..len).map(|_| ((xorshift64(&mut seed) as usize) % universe) + base).collect()
        };
        let (rem, park, ins, unpark, upd, undo_upd, exit) =
            (gen_vec(), gen_vec(), gen_vec(), gen_vec(), gen_vec(), gen_vec(), gen_vec());
        let expected = reference_two_vec_merge([&rem, &park, &ins, &unpark, &upd, &undo_upd, &exit]);
        sc.entries.clear();
        for &s in rem.iter().chain(&park) { sc.push_tagged(s, TAG_OLD); }
        for &s in ins.iter().chain(&unpark) { sc.push_tagged(s, TAG_NEW); }
        for &s in upd.iter().chain(&undo_upd).chain(&exit) { sc.push_tagged(s, TAG_BOTH); }
        assert_eq!(collect_coalesced(&mut sc), expected, "mismatch on case {case}");
    }
}

fn assert_unkeyed_parent_map_and_empty_scan() {
    run_thread_rest_hooks();
    let mut tree = types::TreeState::new();
    for (id, parent) in [(1u64, None), (20u64, Some(0usize)), (30u64, Some(0usize)), (20u64, Some(0usize))] {
        tree.push_node_for_test(bare_node(id, parent));
    }
    tree.sync_topo();
    let (mut old_scratch, mut undo, mut delta) =
        (types::OldTreeScratch::default(), types::CommitUndo::default(), types::CommitDelta::default());
    tree.save_commit_scalars(&mut undo);
    undo.record_updated_node(1usize, bare_node(20u64, Some(0usize)));
    tree.remove_slot(2usize, &mut undo, &mut delta);
    tree.remove_slot(3usize, &mut undo, &mut delta);
    old_scratch.populate(tree.slot_cap(), &undo, &delta.inserted);
    let cap_before = {
        let old = tree.old_tree_view(&old_scratch, &undo);
        with_unkeyed_scratch(|sc| {
            sc.old_parent_map.reserve(64usize);
            let cap = sc.old_parent_map.capacity();
            sc.old_parent_map.insert(NodeId(999u64), 77usize);
            fill_old_parent_map(&old, &mut sc.old_parent_map);
            assert_eq!(sc.old_parent_map.len(), 2usize);
            assert!(!sc.old_parent_map.contains_key(&NodeId(999u64)));
            assert_eq!(sc.old_parent_map.get(&NodeId(20u64)).copied(), Some(1usize));
            assert_eq!(sc.old_parent_map.get(&NodeId(30u64)).copied(), Some(2usize));
            assert_eq!(sc.old_parent_map.capacity(), cap);
            fill_old_parent_map(&old, &mut sc.old_parent_map);
            assert_eq!(sc.old_parent_map.capacity(), cap);
            cap
        })
    };
    old_scratch.reset(&undo);
    let stats = unkeyed_stats().expect("unkeyed parked");
    assert_eq!(stats[1].0, 0usize);
    assert!(stats[1].1 >= cap_before && stats[1].1 <= hash_usable_cap(UNKEYED_OLD_PARENT_MAX_CAP));

    // A `topo_changed`-only delta pushes zero tagged entries and leaves `SCAN_DELTA_SCRATCH` unparked.
    let mut summary = TreeScanSummary::default();
    undo.clear();
    delta.clear();
    tree.save_commit_scalars(&mut undo);
    delta.topo_changed.push(1usize);
    old_scratch.populate(tree.slot_cap(), &undo, &delta.inserted);
    {
        let old = tree.old_tree_view(&old_scratch, &undo);
        summary.apply_delta(&old, &tree, &delta, true);
    }
    old_scratch.reset(&undo);
    assert!(scan_stats().is_none());
    run_thread_rest_hooks();
}

fn assert_scan_and_unkeyed_tls_lifecycle() {
    run_thread_rest_hooks();
    let (id_max, parent_max, u_trim) = (
        hash_usable_cap(UNKEYED_OLD_BY_ID_MAX_CAP),
        hash_usable_cap(UNKEYED_OLD_PARENT_MAX_CAP),
        hash_usable_cap(UNKEYED_TRIM_CAP),
    );
    with_scan_delta_scratch(|s| { s.entries.reserve(SCAN_MAX_CAP + 128usize); s.push_tagged(3usize, TAG_OLD); });
    with_unkeyed_scratch(|s| {
        s.old_by_id.reserve(id_max + 64usize);
        s.old_parent_map.reserve(parent_max + 64usize);
        s.abs_parents.reserve(UNKEYED_ABS_MAX_CAP + 64usize);
        s.old_by_id.insert(NodeId(1u64), 0usize);
        s.old_parent_map.insert(NodeId(2u64), 1usize);
        s.abs_parents.push(3usize);
    });
    let sw = scan_stats().expect("scan warm");
    assert!(sw.0 == 0usize && sw.1 > SCAN_TRIM_CAP && sw.1 <= SCAN_MAX_CAP);
    let uw = unkeyed_stats().expect("unkeyed warm");
    assert_eq!([uw[0].0, uw[1].0, uw[2].0], [0usize, 0usize, 0usize]);
    assert!(uw[0].1 > u_trim && uw[0].1 <= id_max);
    assert!(uw[1].1 > u_trim && uw[1].1 <= parent_max);
    assert!(uw[2].1 > UNKEYED_TRIM_CAP && uw[2].1 <= UNKEYED_ABS_MAX_CAP);

    let (se, ue) = (scan_epoch(), unkeyed_epoch());
    run_thread_trim_hooks();
    assert_eq!((scan_epoch(), unkeyed_epoch()), (se.wrapping_add(1u64), ue.wrapping_add(1u64)));
    let st = scan_stats().expect("scan trimmed");
    let ut = unkeyed_stats().expect("unkeyed trimmed");
    assert!(st.1 > 0usize && st.1 <= SCAN_TRIM_CAP);
    assert!(ut[0].1 > 0usize && ut[0].1 <= u_trim && ut[1].1 > 0usize && ut[1].1 <= u_trim);
    assert!(ut[2].1 > 0usize && ut[2].1 <= UNKEYED_TRIM_CAP);
    run_thread_trim_hooks();
    assert_eq!((scan_stats(), unkeyed_stats()), (Some(st), Some(ut)));

    with_scan_delta_scratch(|o| {
        o.push_tagged(1usize, TAG_OLD);
        with_scan_delta_scratch(|i| { assert!(i.entries.is_empty()); i.push_tagged(2usize, TAG_NEW); });
        assert_eq!(o.entries.len(), 1usize);
    });
    with_unkeyed_scratch(|o| {
        o.abs_parents.push(4usize);
        with_unkeyed_scratch(|i| { assert!(i.abs_parents.is_empty()); i.abs_parents.push(5usize); });
        assert_eq!(o.abs_parents.as_slice(), [4usize].as_slice());
    });
    SCAN_DELTA_SCRATCH.try_with(|c| {
        let _h = c.try_borrow_mut().expect("scan borrow");
        with_scan_delta_scratch(|s| s.push_tagged(6usize, TAG_BOTH));
        run_thread_trim_hooks();
        run_thread_rest_hooks();
    }).expect("scan TLS");
    UNKEYED_SCRATCH.try_with(|c| {
        let _h = c.try_borrow_mut().expect("unkeyed borrow");
        with_unkeyed_scratch(|s| s.abs_parents.push(7usize));
        run_thread_trim_hooks();
        run_thread_rest_hooks();
    }).expect("unkeyed TLS");

    run_thread_rest_hooks();
    assert!(scan_stats().is_none() && unkeyed_stats().is_none());
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_scan_delta_scratch(|s| { s.entries.reserve(16usize); hook(); });
        with_unkeyed_scratch(|s| { s.old_parent_map.reserve(16usize); hook(); });
        assert!(scan_stats().is_none() && unkeyed_stats().is_none());
    }
    let (mut s_stale, mut u_stale) = (ScanDeltaScratch::default(), UnkeyedScratch::default());
    s_stale.entries.reserve(8usize);
    u_stale.old_by_id.reserve(8usize);
    scan_pool().park(s_stale, scan_epoch().wrapping_sub(1u64));
    unkeyed_pool().park(u_stale, unkeyed_epoch().wrapping_sub(1u64));
    assert!(scan_stats().is_none() && unkeyed_stats().is_none());
}

fn assert_place_and_preorder_tls_lifecycle() {
    run_thread_rest_hooks();
    { let mut g = take_place_scratch_for_test(); seed_all_place_vecs_for_test(&mut g, 64usize); }
    let (lens, caps) = place_scratch_stats().expect("place warm");
    assert!(lens == [0usize; 8] && caps.iter().all(|&c| c >= 64usize));

    { let mut g = take_place_scratch_for_test(); g.deferred.reserve(5000usize); }
    let (_, shrunk) = place_scratch_stats().expect("place shrunk");
    assert!(shrunk[0] <= 16usize && shrunk[1..].iter().all(|&c| c <= 8usize));

    { let mut g = take_place_scratch_for_test(); seed_all_place_vecs_for_test(&mut g, 64usize); }
    let pe = place_rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(place_rest_epoch(), pe.wrapping_add(1u64));
    let (_, pt) = place_scratch_stats().expect("place trimmed");
    assert!(pt[0] > 0usize && pt[0] <= 16usize && pt[1..].iter().all(|&c| c > 0usize && c <= 8usize));
    run_thread_trim_hooks();
    assert_eq!(place_scratch_stats().map(|(_, c)| c), Some(pt));

    {
        let mut o = take_place_scratch_for_test();
        o.span_y.push(11usize);
        { let mut i = take_place_scratch_for_test(); assert!(i.span_y.is_empty()); i.span_y.push(22usize); }
        assert_eq!(o.span_y.as_slice(), [11usize].as_slice());
    }
    with_place_scratch_borrowed_for_test(|| {
        let mut g = take_place_scratch_for_test();
        g.moved_roots.push(3usize);
        recycle_clean_text_spans(vec![(0usize, 1usize)]);
    }).expect("place borrow");

    run_thread_rest_hooks();
    assert!(place_scratch_stats().is_none());
    let mut big_spans = Vec::with_capacity(5000usize);
    big_spans.push((0usize, 2usize));
    recycle_clean_text_spans(big_spans);
    let (rl, rc) = place_scratch_stats().expect("recycled parked");
    assert!(rl[0] == 0usize && rc[0] > 0usize && rc[0] <= 16usize);
    let mut bigger_spans = Vec::with_capacity(64usize);
    bigger_spans.push((3usize, 4usize));
    recycle_clean_text_spans(bigger_spans);
    assert!(place_scratch_stats().expect("replaced").1[0] >= 64usize);
    run_thread_rest_hooks();
    assert!(place_scratch_stats().is_none());
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        { let mut g = take_place_scratch_for_test(); g.span_y.reserve(16usize); hook(); }
        assert!(place_scratch_stats().is_none());
    }
    let mut p_stale = PlaceScratch::new();
    p_stale.span_y.reserve(16usize);
    park_place_scratch_for_test(p_stale, place_rest_epoch().wrapping_sub(1u64));
    assert!(place_scratch_stats().is_none());

    let mut tree = types::TreeState::new();
    for (id, parent) in [(1u64, None), (2u64, Some(0usize)), (3u64, Some(0usize)), (4u64, Some(1usize))] {
        tree.push_node_for_test(bare_node(id, parent));
    }
    tree.sync_topo();
    let rank2 = tree.walk_present().chain(tree.exiting_slots()).position(|s| s == 2usize).expect("slot 2");
    assert_eq!(preorder_rank_for_test(&tree, 2usize), rank2);
    let (key, len, cap) = preorder_rank_cache_stats().expect("rank stats");
    assert!(key.4 && len == 4usize && cap >= 4usize);
    run_thread_trim_hooks();
    assert_eq!(preorder_rank_cache_stats().map(|(k, l, _)| (k, l)), Some((key, 4usize)));

    let mut exact = Vec::with_capacity(PREORDER_RANK_TRIM_CAP);
    if exact.capacity() == PREORDER_RANK_TRIM_CAP {
        exact.extend_from_slice(&[0u32, 1u32, 2u32, 3u32]);
        seed_preorder_rank_cache_for_test(key, exact);
        run_thread_trim_hooks();
        assert_eq!(preorder_rank_cache_stats().expect("exact kept").0, key);
    }
    let mut oversized = Vec::with_capacity(PREORDER_RANK_TRIM_CAP + 1usize);
    oversized.extend_from_slice(&[0u32, 1u32, 99u32, 2u32]);
    seed_preorder_rank_cache_for_test(key, oversized);
    assert_eq!(preorder_rank_for_test(&tree, 2usize), 99usize);
    run_thread_trim_hooks();
    assert_eq!(preorder_rank_cache_stats(), Some((INVALID_PREORDER_RANK_KEY, 0usize, 0usize)));
    assert_eq!(preorder_rank_for_test(&tree, 2usize), rank2);

    let mut small = Vec::with_capacity(32usize);
    small.extend_from_slice(&[0u32, 1u32, 77u32, 2u32]);
    seed_preorder_rank_cache_for_test(key, small);
    run_thread_rest_hooks();
    assert_eq!(preorder_rank_cache_stats(), Some((INVALID_PREORDER_RANK_KEY, 0usize, 0usize)));
    assert_eq!(
        with_preorder_rank_cache_borrowed_for_test(|| {
            run_thread_trim_hooks();
            run_thread_rest_hooks();
            preorder_rank_for_test(&tree, 2usize)
        }),
        Some(rank2),
    );

    #[cfg(panic = "unwind")]
    {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        run_thread_rest_hooks();
        let scan_p = catch_unwind(AssertUnwindSafe(|| with_scan_delta_scratch(|s| { s.entries.reserve(16usize); panic!("s"); })));
        let unkeyed_p = catch_unwind(AssertUnwindSafe(|| with_unkeyed_scratch(|s| { s.abs_parents.reserve(16usize); panic!("u"); })));
        let place_p = catch_unwind(AssertUnwindSafe(|| { let mut g = take_place_scratch_for_test(); g.span_y.reserve(16usize); panic!("p"); }));
        assert!(scan_p.is_err() && unkeyed_p.is_err() && place_p.is_err());
        assert!(scan_stats().is_none() && unkeyed_stats().is_none() && place_scratch_stats().is_none());
    }
    run_thread_rest_hooks();
}

#[test]
fn unkeyed_parent_map_reuse_and_empty_scan_delta() {
    run_on_fresh_thread(assert_unkeyed_parent_map_and_empty_scan);
}

#[test]
fn tls_rest_trim_reentrancy_and_epoch_lifecycle() {
    run_on_fresh_thread(assert_scan_and_unkeyed_tls_lifecycle);
    run_on_fresh_thread(assert_place_and_preorder_tls_lifecycle);
}

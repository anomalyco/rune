use super::*;
use crate::runtime::paint::keep::topo as keep_topo;
use crate::runtime::types::{CommitDelta, SlotTopo, TOPO_NONE, TreeState};

fn link(fc: u32, lc: u32, ps: u32, ns: u32) -> SlotTopo {
    SlotTopo {
        first_child: fc,
        last_child: lc,
        prev_sibling: ps,
        next_sibling: ns,
    }
}

fn swap_topos(keep: &mut PaintKeep) {
    std::mem::swap(&mut keep.cur_topo, &mut keep.prev_topo);
    std::mem::swap(&mut keep.cur_topo_gen, &mut keep.prev_topo_gen);
    std::mem::swap(&mut keep.cur_topo_parked_gen, &mut keep.prev_topo_parked_gen);
}

#[test]
fn note_commit_delta_tracks_same_topo_and_merges_dirty_slots() {
    let mut keep = PaintKeep::default();
    keep.cur_nodes_gen = Some(1);

    let d1 = CommitDelta { updated: vec![2, 5, 99], ..Default::default() };
    keep.note_commit_delta(1, 2, 16, &d1, 7);
    assert!(keep.same_topo.matches(1, 2, 16));
    assert!(keep.same_topo.clean_spans.is_empty());
    assert_eq!(keep.dirty_slots.len(), 16);
    assert_eq!(keep.dirty_slots.get(2).copied(), Some(true));
    assert_eq!(keep.dirty_slots.get(5).copied(), Some(true));
    assert_eq!(keep.dirty_slots.get(3).copied(), Some(false));

    // A second commit before painting extends the chain and merges dirty slots.
    let d2 = CommitDelta { updated: vec![9], ..Default::default() };
    keep.note_commit_delta(2, 3, 16, &d2, 7);
    assert!(keep.same_topo.matches(1, 3, 16));
    assert!(keep.same_topo.matches(2, 3, 16));
    assert_eq!(keep.dirty_slots.get(2).copied(), Some(true));
    assert_eq!(keep.dirty_slots.get(9).copied(), Some(true));

    // Painting generation 3 starts a fresh window on the next commit.
    keep.cur_nodes_gen = Some(3);
    let d3 = CommitDelta { updated: vec![1], ..Default::default() };
    keep.note_commit_delta(3, 4, 16, &d3, 7);
    assert!(keep.same_topo.matches(3, 4, 16));
    assert!(!keep.same_topo.matches(1, 4, 16));
    assert_eq!(keep.dirty_slots.get(1).copied(), Some(true));
    assert_eq!(keep.dirty_slots.get(2).copied(), Some(false));
    assert_eq!(keep.dirty_slots.get(9).copied(), Some(false));

    // Changing slot_cap resets base_gen and resizes dirty_slots.
    let d4 = CommitDelta { updated: vec![20], ..Default::default() };
    keep.note_commit_delta(4, 5, 24, &d4, 7);
    assert!(keep.same_topo.matches(4, 5, 24));
    assert!(!keep.same_topo.matches(3, 5, 24));
    assert!(!keep.same_topo.matches(4, 5, 16));
    assert_eq!(keep.dirty_slots.len(), 24);
    assert_eq!(keep.dirty_slots.get(20).copied(), Some(true));
    assert_eq!(keep.dirty_slots.get(1).copied(), Some(false));

    keep.on_identity_nodes_gen(5, 6);
    assert!(keep.same_topo.matches(4, 6, 24));
}

#[test]
fn note_commit_delta_clears_same_topo_on_structural_change() {
    let cases = [
        ("inserted", CommitDelta { inserted: vec![4], ..Default::default() }),
        ("removed", CommitDelta { removed: vec![4], ..Default::default() }),
        ("topo_changed", CommitDelta { topo_changed: vec![4], ..Default::default() }),
        ("parked", CommitDelta { parked: vec![4], ..Default::default() }),
        ("unparked", CommitDelta { unparked: vec![4], ..Default::default() }),
    ];
    for (label, delta) in cases {
        let mut keep = PaintKeep::default();
        keep.cur_nodes_gen = Some(1);
        keep.note_commit_delta(1, 2, 12, &CommitDelta::default(), 0);
        assert!(keep.same_topo.matches(1, 2, 12), "{label}: setup");
        keep.note_commit_delta(2, 3, 12, &delta, 0);
        assert!(!keep.same_topo.matches(1, 3, 12), "{label}: must clear same_topo");
        assert!(!keep.same_topo.matches(2, 3, 12), "{label}: must clear same_topo");
        assert_eq!(keep.dirty_slots.get(4).copied(), Some(true), "{label}: dirty slot");
    }
}

#[test]
fn patch_cur_topo_handles_parked_unparked_removed_inserted_and_unsynced() {
    use crate::runtime::types::CommitUndo;

    let mut tree = TreeState::new();
    let mut undo = CommitUndo::default();
    let mut setup = CommitDelta::default();
    for slot in 0..5 {
        tree.insert_slot(slot, test_node((slot + 1) as u64, None, false), None, &mut undo, &mut setup);
    }
    for child in 1..5 {
        tree.attach_child_tail(0, child, &mut undo, &mut setup);
    }
    tree.set_root_slot(Some(0));
    tree.stage_park_subtree(&[2], &[2], &mut undo, &mut setup); // parked
    tree.remove_slot(4, &mut undo, &mut setup); // removed
    assert_eq!(tree.topo[0], link(1, 3, TOPO_NONE, TOPO_NONE));
    assert_eq!(tree.topo[1], link(TOPO_NONE, TOPO_NONE, TOPO_NONE, 3));
    assert_eq!(tree.topo[2], SlotTopo::EMPTY);
    assert_eq!(tree.topo[3], link(TOPO_NONE, TOPO_NONE, 1, TOPO_NONE)); // unparked
    assert_eq!(tree.topo[4], SlotTopo::EMPTY);

    let mut cur = vec![link(9, 9, 9, 9); 5];
    let delta = CommitDelta {
        topo_changed: vec![0],
        inserted: vec![1],
        parked: vec![2],
        unparked: vec![3],
        removed: vec![4],
        updated: Vec::new(),
    };
    // Unsynced tree fails closed.
    tree.nodes_changed();
    assert!(!keep_topo::patch_cur_topo(&mut cur, &tree, &delta));

    tree.mark_topo_synced();
    cur = vec![link(9, 9, 9, 9); 3];
    assert!(keep_topo::patch_cur_topo(&mut cur, &tree, &delta));
    assert_eq!(cur, tree.topo);

    // Re-insertion after removal in the same delta restores `src[slot]`.
    tree.insert_slot(4, test_node(6, None, false), None, &mut undo, &mut setup);
    tree.attach_child_tail(0, 4, &mut undo, &mut setup);
    tree.nodes_changed();
    tree.mark_topo_synced();
    let reinsert = CommitDelta { removed: vec![4], inserted: vec![4], ..Default::default() };
    assert!(keep_topo::patch_cur_topo(&mut cur, &tree, &reinsert));
    assert_eq!(cur[4], tree.topo[4]);
}

#[test]
fn sync_cur_topo_patches_across_two_frame_swap_and_falls_back() {
    use crate::runtime::types::CommitUndo;

    let mut tree = TreeState::new();
    let mut undo = CommitUndo::default();
    let mut setup = CommitDelta::default();
    tree.ensure_slot_len(4);
    tree.insert_slot(0, test_node(1, None, false), None, &mut undo, &mut setup);
    tree.insert_slot(1, test_node(2, None, false), None, &mut undo, &mut setup);
    tree.attach_child_tail(0, 1, &mut undo, &mut setup);
    tree.set_root_slot(Some(0));
    tree.mark_topo_synced();
    let g0 = tree.nodes_gen();

    let mut keep = PaintKeep::default();
    keep.cur_topo = tree.topo.clone();
    keep.cur_topo_gen = Some(g0);
    keep.prev_topo = tree.topo.clone();
    keep.prev_topo_gen = Some(g0);
    keep.cur_nodes_gen = Some(g0);

    // Frame N-1: G0 -> G1 inserts slot 2.
    tree.insert_slot(2, test_node(3, None, false), None, &mut undo, &mut setup);
    tree.attach_child_tail(0, 2, &mut undo, &mut setup);
    tree.nodes_changed();
    let g1 = tree.nodes_gen();
    tree.mark_topo_synced();
    let d01 = CommitDelta { topo_changed: vec![0, 1], inserted: vec![2], ..Default::default() };
    keep.note_commit_delta(g0, g1, 4, &d01, 0);
    swap_topos(&mut keep);
    keep_topo::sync_cur_topo(&mut keep, &tree, g1);
    assert!(keep.pending_topo.last_patched);
    assert_eq!(keep.cur_topo_gen, Some(g1));
    assert_eq!(keep.cur_topo, tree.topo);
    assert_eq!(keep.prev_topo_gen, Some(g0));
    keep.cur_nodes_gen = Some(g1);

    // Frame N: G1 -> G2 parks slot 1 and updates slot 0/2; cur_topo holds G0 after swap.
    tree.stage_park_subtree(&[1], &[1], &mut undo, &mut setup);
    tree.nodes_changed();
    let g2 = tree.nodes_gen();
    tree.mark_topo_synced();
    let d12 = CommitDelta { topo_changed: vec![0, 2], parked: vec![1], ..Default::default() };
    keep.note_commit_delta(g1, g2, 4, &d12, 0);
    swap_topos(&mut keep);
    assert_eq!(keep.cur_topo_gen, Some(g0));
    keep_topo::sync_cur_topo(&mut keep, &tree, g2);
    assert!(keep.pending_topo.last_patched);
    assert_eq!(keep.cur_topo_gen, Some(g2));
    assert_eq!(keep.cur_topo, tree.topo);
    keep.cur_nodes_gen = Some(g2);

    // Frame N+1: no commit; cur_topo holds G1 and patches to G2 via retained prev epoch.
    swap_topos(&mut keep);
    assert_eq!(keep.cur_topo_gen, Some(g1));
    keep_topo::sync_cur_topo(&mut keep, &tree, g2);
    assert!(keep.pending_topo.last_patched);
    assert_eq!(keep.cur_topo_gen, Some(g2));
    assert_eq!(keep.cur_topo, tree.topo);

    // Frame N+2: updated-only commit G2 -> G3 plus identity gen bump G3 -> G3b.
    tree.nodes_changed();
    let g3 = tree.nodes_gen();
    tree.mark_topo_synced();
    keep.note_commit_delta(g2, g3, 4, &CommitDelta { updated: vec![2], ..Default::default() }, 0);
    tree.nodes_changed();
    let g3b = tree.nodes_gen();
    tree.mark_topo_synced();
    keep.on_identity_nodes_gen(g3, g3b);
    swap_topos(&mut keep);
    keep_topo::sync_cur_topo(&mut keep, &tree, g3b);
    assert!(keep.pending_topo.last_patched);
    assert_eq!(keep.cur_topo_gen, Some(g3b));
    assert_eq!(keep.cur_topo, tree.topo);

    // Gap (no note_commit_delta) and truncation fall back to full copy.
    tree.remove_slot(2, &mut undo, &mut setup);
    tree.truncate_slots_for_test(3);
    let g4 = tree.nodes_gen();
    assert_eq!(tree.topo[0], SlotTopo::EMPTY);
    tree.mark_topo_synced();
    swap_topos(&mut keep);
    keep_topo::sync_cur_topo(&mut keep, &tree, g4);
    assert!(!keep.pending_topo.last_patched);
    assert_eq!(keep.cur_topo_gen, Some(g4));
    assert_eq!(keep.cur_topo, tree.topo);

    // Unsynced tree clears cur_topo and cur_topo_gen.
    tree.nodes_changed();
    let g5 = tree.nodes_gen();
    keep_topo::sync_cur_topo(&mut keep, &tree, g5);
    assert!(keep.cur_topo.is_empty());
    assert_eq!(keep.cur_topo_gen, None);
}

#[test]
fn sync_cur_topo_refreshes_after_free_parked_slot_clears_non_empty_topo() {
    use crate::runtime::types::CommitUndo;

    let mut tree = TreeState::new();
    let mut undo = CommitUndo::default();
    let mut delta = CommitDelta::default();
    tree.insert_slot(0, test_node(1, None, false), None, &mut undo, &mut delta);
    tree.insert_slot(1, test_node(2, None, false), None, &mut undo, &mut delta);
    tree.insert_slot(2, test_node(3, None, false), None, &mut undo, &mut delta);
    tree.insert_slot(3, test_node(4, None, false), None, &mut undo, &mut delta);
    tree.attach_child_tail(0, 1, &mut undo, &mut delta);
    tree.attach_child_tail(1, 2, &mut undo, &mut delta);
    tree.attach_child_tail(0, 3, &mut undo, &mut delta);
    tree.set_root_slot(Some(0));
    // Park multi-node subtree [1, 2] (slot 1 keeps non-empty first_child/last_child) and leaf [3].
    tree.stage_park_subtree(&[1], &[1, 2], &mut undo, &mut delta);
    tree.stage_park_subtree(&[3], &[3], &mut undo, &mut delta);
    tree.nodes_changed();
    tree.mark_topo_synced();
    let g0 = tree.nodes_gen();
    let p0 = tree.parked_topo_gen();

    let mut keep = PaintKeep::default();
    keep.cur_topo = tree.topo.clone();
    keep.cur_topo_gen = Some(g0);
    keep.cur_topo_parked_gen = p0;
    keep.prev_topo = tree.topo.clone();
    keep.prev_topo_gen = Some(g0);
    keep.prev_topo_parked_gen = p0;
    keep.cur_nodes_gen = Some(g0);

    // Freeing a single-node parked slot whose topo is already EMPTY must not bump parked_topo_gen.
    assert_eq!(tree.topo[3], SlotTopo::EMPTY);
    tree.free_parked_slot(3);
    assert_eq!(tree.parked_topo_gen(), p0);

    // Freeing a multi-node parked subtree clears slot 1's non-empty topo and bumps parked_topo_gen.
    assert_ne!(tree.topo[1], SlotTopo::EMPTY);
    tree.free_parked_slot(1);
    tree.free_parked_slot(2);
    let p1 = tree.parked_topo_gen();
    assert_ne!(p1, p0);

    // Same-gen post-commit paint refreshes cur_topo despite matching nodes_gen.
    keep_topo::sync_cur_topo(&mut keep, &tree, g0);
    assert!(!keep.pending_topo.last_patched);
    assert_eq!(keep.cur_topo_parked_gen, p1);
    assert_eq!(keep.cur_topo, tree.topo);

    // Simulate rest() clearing prev_topo while cur_topo still holds stale (G0, p0).
    keep.cur_topo[1] = link(2, 2, TOPO_NONE, TOPO_NONE);
    keep.cur_topo_parked_gen = p0;
    keep.prev_topo.clear();
    keep.prev_topo_gen = None;
    keep.pending_topo.clear();

    // Commit G0 -> G1 (empty topo delta): stale cur_topo moves to prev_topo; empty prev_topo copies.
    tree.nodes_changed();
    tree.mark_topo_synced();
    let g1 = tree.nodes_gen();
    keep.note_commit_delta(g0, g1, 4, &CommitDelta { updated: vec![0], ..Default::default() }, 0);
    swap_topos(&mut keep);
    keep_topo::sync_cur_topo(&mut keep, &tree, g1);
    assert_eq!(keep.cur_topo_parked_gen, p1);
    assert_eq!(keep.cur_topo, tree.topo);
    keep.cur_nodes_gen = Some(g1);

    // Commit G1 -> G2 (empty topo delta): stale (G0, p0) rotates back in; must copy, not panic.
    tree.nodes_changed();
    tree.mark_topo_synced();
    let g2 = tree.nodes_gen();
    keep.note_commit_delta(g1, g2, 4, &CommitDelta { updated: vec![0], ..Default::default() }, 0);
    swap_topos(&mut keep);
    keep_topo::sync_cur_topo(&mut keep, &tree, g2);
    assert!(!keep.pending_topo.last_patched);
    assert_eq!(keep.cur_topo_parked_gen, p1);
    assert_eq!(keep.cur_topo, tree.topo);
    keep.cur_nodes_gen = Some(g2);

    // Commit G2 -> G3: both buffers are at p1, so incremental patching resumes.
    tree.nodes_changed();
    tree.mark_topo_synced();
    let g3 = tree.nodes_gen();
    keep.note_commit_delta(g2, g3, 4, &CommitDelta { updated: vec![0], ..Default::default() }, 0);
    swap_topos(&mut keep);
    keep_topo::sync_cur_topo(&mut keep, &tree, g3);
    assert!(keep.pending_topo.last_patched);
    assert_eq!(keep.cur_topo_parked_gen, p1);
    assert_eq!(keep.cur_topo, tree.topo);
}
fn test_node(id: u64, parent: Option<usize>, raised: bool) -> Node {
    let mut node = Node::tombstone();
    node.id = NodeId(id);
    node.set_parent(parent);
    node.vis_flags.set(crate::el::VisualFlags::RAISE, raised);
    node
}

#[test]
fn prepare_deferred_recs_handles_sparse_slots_stamp_cap_change_and_oob() {
    let sentinel_rec = |id: u64| PaintRec { id: NodeId(id), ..PaintRec::default() };
    let sentinel_shift = |base: u64| shift::ShiftRec { inh_base: base, ..shift::ShiftRec::default() };
    let mut k = PaintKeep::default();

    // Sparse slots: live_n (4) < slot (12, 5, 14) < slot_cap (16).
    k.recs = vec![sentinel_rec(77); 16];
    k.shift = vec![sentinel_shift(55); 16];
    assert!(super::super::cold::prepare_deferred_recs(&mut k, Some(&[0, 12, 5, 14]), 10, 4, 16));
    assert_eq!(k.deferred_recs_stamp, Some((10, 4, 16)));
    assert_eq!(k.deferred_recs, vec![5]);
    assert!(!k.deferred_recs_all);
    assert_eq!(k.recs[5].id, NodeId(u64::MAX));
    for s in [0, 12, 14, 15] {
        assert_eq!(k.recs[s].id, NodeId(77), "non-deferred slot {s} must stay untouched");
    }
    assert_eq!(k.shift[5].inh_base, 55);

    // Cached-stamp hit clears only cached deferred slot.
    k.recs[5] = sentinel_rec(88);
    k.recs[12] = sentinel_rec(99);
    assert!(super::super::cold::prepare_deferred_recs(&mut k, Some(&[0, 12, 5, 14]), 10, 4, 16));
    assert_eq!(k.recs[5].id, NodeId(u64::MAX));
    assert_eq!(k.recs[12].id, NodeId(99));

    // Changing slot_cap with identical (layer_order_gen, live_n) invalidates the cached stamp.
    k.recs = vec![sentinel_rec(66); 20];
    k.shift = vec![sentinel_shift(55); 20];
    assert!(super::super::cold::prepare_deferred_recs(&mut k, Some(&[0, 18, 17, 19]), 10, 4, 20));
    assert_eq!(k.deferred_recs_stamp, Some((10, 4, 20)));
    assert_eq!(k.deferred_recs, vec![17]);
    assert_eq!(k.recs[17].id, NodeId(u64::MAX));
    assert_eq!(k.recs[5].id, NodeId(66));

    // Out-of-bounds slot 268 with recs.len() == 192 fails closed (both before and after deferred_recs_all).
    for bad_order in [
        [0u32, 10, 268].as_slice(),
        [100u32, 90, 80, 70, 60, 50, 40, 30, 20, 268].as_slice(),
    ] {
        k.recs = vec![sentinel_rec(42); 192];
        k.shift = vec![sentinel_shift(99); 192];
        k.deferred_recs = vec![3];
        k.deferred_recs_all = false;
        k.deferred_recs_stamp = Some((10, 4, 20));
        assert!(!super::super::cold::prepare_deferred_recs(&mut k, Some(bad_order), 11, bad_order.len(), 192));
        assert!(k.recs.iter().all(|r| r.id == NodeId(u64::MAX)));
        assert!(k.shift.iter().all(|s| s.inh_base == 0));
        assert!(k.deferred_recs.is_empty());
        assert!(!k.deferred_recs_all);
        assert_eq!(k.deferred_recs_stamp, None);
    }

    // Mismatched recs.len() != slot_cap and order.len() != live_n fail closed.
    k.recs = vec![sentinel_rec(11); 10];
    k.shift = vec![sentinel_shift(22); 10];
    assert!(!super::super::cold::prepare_deferred_recs(&mut k, Some(&[0, 12, 5, 14]), 12, 4, 16));
    assert!(k.recs.iter().all(|r| r.id == NodeId(u64::MAX)));
    assert!(k.shift.iter().all(|s| s.inh_base == 0));
    assert_eq!(k.deferred_recs_stamp, None);

    k.recs = vec![sentinel_rec(11); 16];
    k.shift = vec![sentinel_shift(22); 16];
    assert!(!super::super::cold::prepare_deferred_recs(&mut k, Some(&[0, 12, 5, 14]), 13, 5, 16));
    assert!(k.recs.iter().all(|r| r.id == NodeId(u64::MAX)));
    assert!(k.shift.iter().all(|s| s.inh_base == 0));
    assert_eq!(k.deferred_recs_stamp, None);

    // None clears cached deferred state without touching recs.
    k.recs = vec![sentinel_rec(33); 4];
    assert!(super::super::cold::prepare_deferred_recs(&mut k, Some(&[0, 3, 2, 1]), 14, 4, 4));
    assert_eq!(k.deferred_recs_stamp, Some((14, 4, 4)));
    assert!(super::super::cold::prepare_deferred_recs(&mut k, None, 0, 0, 0));
    assert!(k.deferred_recs.is_empty());
    assert!(!k.deferred_recs_all);
    assert_eq!(k.deferred_recs_stamp, None);
}

#[test]
fn unmark_after_skips_lifted_and_unopened_stale_recs_but_updates_painted_sparse_descendants() {
    let mut tree = TreeState::new();
    let _root = tree.push_node_for_test(test_node(1, None, false)); // 0
    let _low_painted = tree.push_node_for_test(test_node(2, Some(4), false)); // 1 (recycled < owner)
    let _low_anchor = tree.push_node_for_test(test_node(3, Some(4), false)); // 2 (lifted anchor < owner)
    let _lifted_child = tree.push_node_for_test(test_node(4, Some(6), false)); // 3 (inside raised 6, < owner)
    let owner = tree.push_node_for_test(test_node(5, Some(0), false)); // 4
    let _high_anchor = tree.push_node_for_test(test_node(6, Some(4), false)); // 5 (lifted anchor > owner)
    let _raised_lo = tree.push_node_for_test(test_node(7, Some(4), true)); // 6 (raised, < hi)
    let _unrelated = tree.push_node_for_test(test_node(8, Some(0), false)); // 7 (sibling of owner, > owner)
    let hole = tree.push_node_for_test(test_node(9, Some(0), false)); // 8 (freed hole)
    let _high_painted = tree.push_node_for_test(test_node(10, Some(4), false)); // 9 (sparse high, < hi)
    let _raised_hi = tree.push_node_for_test(test_node(11, Some(4), true)); // 10 (raised, >= hi)
    let _unopened_hi = tree.push_node_for_test(test_node(12, Some(4), false)); // 11 (unopened, >= hi)
    tree.sync_topo();
    let _ = tree.free_slot(hole);
    tree.sync_topo();
    assert!(tree.topo_is_synced());
    assert_eq!((tree.live_len(), tree.slot_cap()), (11, 12));

    let seed_keep = || {
        let mut k = PaintKeep::default();
        k.recs = vec![PaintRec::default(); 12];
        k.hi = 10;
        k.has_lifted = true;
        k.rec_extras = vec![[11, 777], [9, 5], [13, 888], [17, 555]];
        k.recs[1] = PaintRec { id: NodeId(2), inst_start: 4, inst_len: 1, ..PaintRec::default() };
        k.recs[1].set_keep(true);
        // Stale Frame T-2 RANGE_GLYPHS records on unopened/lifted slots pointing at earlier rec_extras.
        for s in [2, 5] {
            k.recs[s] = PaintRec {
                id: NodeId(s as u64 + 1), inst_start: 0, inst_len: INST_LEN_OVERFLOW, range_mask: RANGE_GLYPHS,
                extra_base_and_slot: PaintRec::pack_extra_base_and_slot(999, 0), ..PaintRec::default()
            };
        }
        k.recs[3] = PaintRec {
            id: NodeId(4), inst_start: 20, inst_len: 4, range_mask: RANGE_GLYPHS,
            extra_base_and_slot: PaintRec::pack_extra_base_and_slot(0, 0), ..PaintRec::default()
        };
        k.recs[6] = PaintRec {
            id: NodeId(7), inst_start: 15, inst_len: 3, range_mask: RANGE_GLYPHS,
            extra_base_and_slot: PaintRec::pack_extra_base_and_slot(0, 0), ..PaintRec::default()
        };
        k.recs[7] = PaintRec {
            id: NodeId(8), inst_start: 4, inst_len: 1, range_mask: RANGE_GLYPHS,
            extra_base_and_slot: PaintRec::pack_extra_base_and_slot(3, 0), ..PaintRec::default()
        };
        k.recs[7].set_keep(true);
        k.recs[9] = PaintRec {
            id: NodeId(10), inst_start: 3, inst_len: 2, range_mask: RANGE_GLYPHS,
            extra_base_and_slot: PaintRec::pack_extra_base_and_slot(1, 0), ..PaintRec::default()
        };
        k.recs[9].set_keep(true);
        // inst_end <= start (1 <= 2) keeps the post-hi test assert valid while still corrupting rec_extras[2] if visited.
        for s in [10, 11] {
            k.recs[s] = PaintRec {
                id: NodeId(s as u64 + 1), inst_start: 0, inst_len: 1, range_mask: RANGE_GLYPHS,
                extra_base_and_slot: PaintRec::pack_extra_base_and_slot(2, 0), ..PaintRec::default()
            };
        }
        k
    };
    let check = |k: &PaintKeep, label: &str| {
        assert_eq!(k.rec_extras[0], [11, 777], "{label}: lifted subtree touched earlier rec_extras");
        assert_eq!(k.rec_extras[2], [13, 888], "{label}: slots at/past hi touched earlier rec_extras");
        assert_eq!(k.rec_extras[3], [17, 555], "{label}: unrelated sibling rec_extras mutated");
        assert_eq!((k.recs[2].inst_len, k.recs[5].inst_len), (INST_LEN_OVERFLOW, INST_LEN_OVERFLOW), "{label}: lifted anchors");
        assert_eq!((k.recs[3].inst_start, k.recs[6].inst_start), (20, 15), "{label}: raised subtree");
        assert_eq!((k.recs[7].inst_start, k.recs[7].inst_len, k.recs[7].keep()), (4, 1, true), "{label}: unrelated sibling");
        assert_eq!((k.recs[1].inst_start, k.recs[1].inst_len, k.recs[1].keep()), (3, 1, false), "{label}: low painted");
        assert_eq!((k.recs[9].inst_start, k.recs[9].inst_len, k.recs[9].keep()), (2, 2, false), "{label}: high painted");
        assert_eq!(k.rec_extras[1], [9, 4], "{label}: high painted rec_extras");
    };

    let mut synced = seed_keep();
    unmark_after(&tree, &mut synced, owner, 2, 0, 1.0, &[2, 5]);
    check(&synced, "synced");

    tree.nodes_changed();
    assert!(!tree.topo_is_synced());
    let mut unsynced = seed_keep();
    unmark_after(&tree, &mut unsynced, owner, 2, 0, 1.0, &[2, 5]);
    check(&unsynced, "unsynced");
}

#[test]
fn invalidate_and_rest_clear_deferred_recs_and_lifted_stamp() {
    let seed = |k: &mut PaintKeep| {
        k.deferred_recs = vec![2, 4];
        k.deferred_recs_all = true;
        k.deferred_recs_stamp = Some((9, 5, 12));
        k.lifted_stamp = Some((9, 12, true));
    };
    let assert_cleared = |k: &PaintKeep, label: &str| {
        assert!(k.deferred_recs.is_empty(), "{label}: deferred_recs");
        assert!(!k.deferred_recs_all, "{label}: deferred_recs_all");
        assert_eq!(k.deferred_recs_stamp, None, "{label}: deferred_recs_stamp");
        assert_eq!(k.lifted_stamp, None, "{label}: lifted_stamp");
    };
    let mut k = PaintKeep::default();
    seed(&mut k);
    k.invalidate();
    assert_cleared(&k, "invalidate");
    for idle in [false, true] {
        seed(&mut k);
        k.rest_with_side_tables(0, 0, [0; 5], 0, (0, 0, 0, 0), idle);
        assert_cleared(&k, if idle { "rest(idle)" } else { "rest(active)" });
    }
}

#[test]
fn clear_dead_keep_slots_handles_dense_sparse_multiword_and_mismatched_kept_lens() {
    use super::super::buffers::clear_dead_keep_slots;

    let make_rec = |s: usize| PaintRec {
        id: NodeId(s as u64 + 10),
        own: s as u64 + 1,
        inh: s as u64 + 2,
        epoch: s as u32 + 3,
        parent_slot: s as u32,
        subtree_len: 4,
        inst_start: s as u32 * 5 + 1,
        extra_base_and_slot: 7,
        inst_len: 9,
        range_mask: RANGE_HITS,
        flags: 3,
    };
    let make_shift = |s: usize| shift::ShiftRec {
        inh_base: s as u64 + 100,
        origin_id: s as u32 + 1,
        bounds: [1.0, 2.0, 3.0, 4.0],
        cull: [5.0, 6.0, 7.0, 8.0],
        flags: 0x55,
        contain: 2,
        extra_flags: 1,
    };
    let rec_key = |r: PaintRec| {
        (
            r.id,
            r.own,
            r.inh,
            r.epoch,
            r.parent_slot,
            r.subtree_len,
            r.inst_start,
            r.extra_base_and_slot,
            r.inst_len,
            r.range_mask,
            r.flags,
        )
    };
    let shift_key = |sr: shift::ShiftRec| {
        (
            sr.inh_base,
            sr.origin_id,
            sr.bounds.map(f32::to_bits),
            sr.cull.map(f32::to_bits),
            sr.flags,
            sr.contain,
            sr.extra_flags,
        )
    };
    let def_rec = rec_key(PaintRec::default());
    let def_shift = shift_key(shift::ShiftRec::default());

    // Dense table (`live_len == slot_cap`) returns immediately in O(1) without touching entries.
    let mut recs: Vec<PaintRec> = (0..70).map(make_rec).collect();
    let mut shift: Vec<shift::ShiftRec> = (0..70).map(make_shift).collect();
    clear_dead_keep_slots(&[0], 70, 70, 70, 70, &mut recs, &mut shift);
    for s in 0..70 {
        assert_eq!(rec_key(recs[s]), rec_key(make_rec(s)), "dense slot {s} rec mutated");
        assert_eq!(shift_key(shift[s]), shift_key(make_shift(s)), "dense slot {s} shift mutated");
    }

    // Empty kept ranges and zero-cap tables are no-ops.
    clear_dead_keep_slots(&[], 0, 70, 0, 0, &mut recs, &mut shift);
    assert_eq!(rec_key(recs[0]), rec_key(make_rec(0)));
    assert_eq!(shift_key(shift[0]), shift_key(make_shift(0)));
    clear_dead_keep_slots(&[], 0, 0, 10, 10, &mut recs, &mut shift);

    // Sparse multi-word (> 64 slots) with dead holes in word 0, word 1, and a missing word 2 tail,
    // plus mismatched `kept_recs` / `kept_shift` in both directions.
    let slot_cap = 140usize;
    let live_slots = [0usize, 1, 17, 63, 64, 95, 127];
    let mut alive_bits = [0u64; 2]; // omits word 2 (slots 128..140) so tail words default to dead
    for &s in &live_slots {
        alive_bits[s >> 6] |= 1u64 << (s & 63);
    }
    let is_live = |s: usize| live_slots.contains(&s);

    for (kept_recs, kept_shift) in [(66usize, 135usize), (135usize, 66usize), (140usize, 140usize)] {
        let mut recs: Vec<PaintRec> = (0..slot_cap).map(make_rec).collect();
        let mut shift: Vec<shift::ShiftRec> = (0..slot_cap).map(make_shift).collect();
        clear_dead_keep_slots(
            &alive_bits,
            live_slots.len(),
            slot_cap,
            kept_recs,
            kept_shift,
            &mut recs,
            &mut shift,
        );
        for s in 0..slot_cap {
            let want_rec = if s < kept_recs && !is_live(s) { def_rec } else { rec_key(make_rec(s)) };
            let want_shift = if s < kept_shift && !is_live(s) { def_shift } else { shift_key(make_shift(s)) };
            assert_eq!(
                rec_key(recs[s]),
                want_rec,
                "kept=({kept_recs},{kept_shift}) slot {s} rec mismatch"
            );
            assert_eq!(
                shift_key(shift[s]),
                want_shift,
                "kept=({kept_recs},{kept_shift}) slot {s} shift mismatch"
            );
        }
    }
}

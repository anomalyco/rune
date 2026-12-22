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
    let mut tree = TreeState::new();
    tree.ensure_slot_len(5);
    tree.topo[0] = link(1, 3, TOPO_NONE, TOPO_NONE);
    tree.topo[1] = link(TOPO_NONE, TOPO_NONE, TOPO_NONE, 3);
    tree.topo[2] = SlotTopo::EMPTY; // parked
    tree.topo[3] = link(TOPO_NONE, TOPO_NONE, 1, TOPO_NONE); // unparked
    tree.topo[4] = SlotTopo::EMPTY; // removed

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
    tree.topo[4] = link(TOPO_NONE, TOPO_NONE, 3, TOPO_NONE);
    let reinsert = CommitDelta { removed: vec![4], inserted: vec![4], ..Default::default() };
    assert!(keep_topo::patch_cur_topo(&mut cur, &tree, &reinsert));
    assert_eq!(cur[4], tree.topo[4]);
}

#[test]
fn sync_cur_topo_patches_across_two_frame_swap_and_falls_back() {
    let mut tree = TreeState::new();
    tree.ensure_slot_len(4);
    tree.topo[0] = link(1, 1, TOPO_NONE, TOPO_NONE);
    tree.mark_topo_synced();
    let g0 = tree.nodes_gen();

    let mut keep = PaintKeep::default();
    keep.cur_topo = tree.topo.clone();
    keep.cur_topo_gen = Some(g0);
    keep.prev_topo = tree.topo.clone();
    keep.prev_topo_gen = Some(g0);
    keep.cur_nodes_gen = Some(g0);

    // Frame N-1: G0 -> G1 inserts slot 2.
    tree.nodes_changed();
    let g1 = tree.nodes_gen();
    tree.topo[0] = link(1, 2, TOPO_NONE, TOPO_NONE);
    tree.topo[1] = link(TOPO_NONE, TOPO_NONE, TOPO_NONE, 2);
    tree.topo[2] = link(TOPO_NONE, TOPO_NONE, 1, TOPO_NONE);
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
    tree.nodes_changed();
    let g2 = tree.nodes_gen();
    tree.topo[0] = link(2, 2, TOPO_NONE, TOPO_NONE);
    tree.topo[1] = SlotTopo::EMPTY;
    tree.topo[2] = link(TOPO_NONE, TOPO_NONE, TOPO_NONE, TOPO_NONE);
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
    tree.truncate_slots_for_test(3);
    let g4 = tree.nodes_gen();
    tree.topo[0] = SlotTopo::EMPTY;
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

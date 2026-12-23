use rune_layout::SlotId;

use super::super::slots::{AliveBitsRevIter, mask_tail_bits};
use super::super::{CommitDelta, CommitUndo, Node, NodeId, TreeState};
use crate::el::{RoleTag, Visual, VisualFlags};
use crate::runtime::types::{
    NodeColdSlot, NodeFlags, NodeGeomFlags, NodeKey, NodeLayoutFlags, NodePath, NodeTables,
    ParentIdx,
};

fn bare_node(id: u64) -> Node {
    Node {
        id: NodeId(id),
        path: NodePath::empty(),
        key: NodeKey::NONE,
        handlers: Default::default(),
        cold: NodeColdSlot::NONE,
        vis: Visual::default(),
        taffy: SlotId(0),
        epoch: 0,
        flags: NodeFlags::default(),
        parent_idx: ParentIdx::from_option(None),
        role_tag: RoleTag::GROUP,
        vis_flags: VisualFlags::default(),
        hover_within_idx: NodeTables::NO_HOVER_WITHIN,
        motion_idx: NodeTables::DEFAULT_MOTION,
        geom_flags: NodeGeomFlags::ZERO,
        layout_flags: NodeLayoutFlags::default(),
        lang_idx: NodeTables::NO_LANG,
    }
}

#[test]
fn rollback_undo_preserves_parked_bits_when_parked_bits_shorter_than_slots() {
    let mut tree = TreeState::new();
    let mut undo = CommitUndo::default();
    let mut delta = CommitDelta::default();

    // Commit 0: build slots 0..=20 (1 bitset word) with a 3-node subtree at 10 -> {11, 12}.
    for s in 0..=20usize {
        tree.insert_slot(s, bare_node(100 + s as u64), None, &mut undo, &mut delta);
    }
    for s in 1..=20usize {
        if s != 11 && s != 12 {
            tree.attach_child_tail(0, s, &mut undo, &mut delta);
        }
    }
    tree.attach_child_tail(10, 11, &mut undo, &mut delta);
    tree.attach_child_tail(10, 12, &mut undo, &mut delta);
    tree.set_root_slot(Some(0));
    tree.mark_topo_synced();
    undo.clear();
    delta.clear();

    // Commit 1: park subtree [10, 11, 12] while `slots.len() == 21`, so `parked_bits.len() == 1`.
    tree.save_commit_scalars(&mut undo);
    tree.stage_park_subtree(&[10], &[10, 11, 12], &mut undo, &mut delta);
    tree.parked_node_mut(10).set_parent(None);
    tree.mark_topo_synced();
    #[cfg(debug_assertions)]
    tree.debug_verify_parked_topo();
    undo.clear();
    delta.clear();

    // Commit 2: grow `slots` to 70 (`70.div_ceil(64) == 2`, `70 & 63 == 6`) without parking
    // any slot >= 64, leaving `parked_bits.len() == 1 < alive.len()`.
    tree.save_commit_scalars(&mut undo);
    for s in 21..70usize {
        tree.insert_slot(s, bare_node(100 + s as u64), None, &mut undo, &mut delta);
        tree.attach_child_tail(0, s, &mut undo, &mut delta);
    }
    tree.mark_topo_synced();
    #[cfg(debug_assertions)]
    tree.debug_verify_parked_topo();
    undo.clear();
    delta.clear();
    assert_eq!(tree.slots.len(), 70);
    assert_eq!(tree.parked_bits.len(), 1);
    assert_eq!(tree.parked_count(), 3);

    // Tentative commit: insert a new slot beyond `saved_len == 70`, then roll back.
    // `saved_len & 63 == 6` must not mask word 0 of `parked_bits` (which holds parked slots 10..=12).
    tree.save_commit_scalars(&mut undo);
    tree.insert_slot(70, bare_node(999), None, &mut undo, &mut delta);
    tree.attach_child_tail(0, 70, &mut undo, &mut delta);
    tree.rollback_undo(&mut undo);
    delta.clear();

    assert_eq!(tree.slots.len(), 70);
    assert_eq!(tree.parked_bits.len(), 1);
    assert_eq!(tree.parked_count(), 3);
    for s in [10, 11, 12] {
        assert!(!tree.is_alive(s) && tree.is_parked(s), "slot {s} should remain parked");
    }
    let mut buf = Vec::new();
    assert!(tree.collect_parked_slots(&[SlotId(10)], 3, &mut buf));
    assert_eq!(buf, vec![SlotId(10), SlotId(11), SlotId(12)]);
    #[cfg(debug_assertions)]
    tree.debug_verify_parked_topo();

    // Also check the full-length case: when a tentative commit grows `parked_bits` into word 1
    // (or beyond) and rolls back, tail bits >= `saved_len` are still cleared while slots 10..=12 stay parked.
    tree.save_commit_scalars(&mut undo);
    tree.insert_slot(70, bare_node(1000), None, &mut undo, &mut delta);
    tree.attach_child_tail(0, 70, &mut undo, &mut delta);
    tree.stage_park_subtree(&[70], &[70], &mut undo, &mut delta);
    tree.rollback_undo(&mut undo);
    delta.clear();

    assert_eq!(tree.slots.len(), 70);
    assert_eq!(tree.parked_count(), 3);
    for s in [10, 11, 12] {
        assert!(!tree.is_alive(s) && tree.is_parked(s), "slot {s} should remain parked after tail trim");
    }
    #[cfg(debug_assertions)]
    tree.debug_verify_parked_topo();
}

#[test]
fn truncate_slots_for_test_preserves_parked_bits_when_shorter_than_target_len() {
    let mut tree = TreeState::new();
    let mut undo = CommitUndo::default();
    let mut delta = CommitDelta::default();

    for s in 0..=20usize {
        tree.insert_slot(s, bare_node(200 + s as u64), None, &mut undo, &mut delta);
    }
    for s in 1..=20usize {
        if s != 11 && s != 12 {
            tree.attach_child_tail(0, s, &mut undo, &mut delta);
        }
    }
    tree.attach_child_tail(10, 11, &mut undo, &mut delta);
    tree.attach_child_tail(10, 12, &mut undo, &mut delta);
    tree.set_root_slot(Some(0));
    tree.mark_topo_synced();
    undo.clear();
    delta.clear();

    tree.save_commit_scalars(&mut undo);
    tree.stage_park_subtree(&[10], &[10, 11, 12], &mut undo, &mut delta);
    tree.parked_node_mut(10).set_parent(None);
    tree.mark_topo_synced();
    undo.clear();
    delta.clear();

    // Grow past 64 slots without growing `parked_bits`, then truncate to 70 (`70 & 63 == 6`).
    for s in 21..80usize {
        tree.insert_slot(s, bare_node(200 + s as u64), None, &mut undo, &mut delta);
        tree.attach_child_tail(0, s, &mut undo, &mut delta);
    }
    undo.clear();
    delta.clear();

    tree.truncate_slots_for_test(70);
    assert_eq!(tree.slots.len(), 70);
    assert_eq!(tree.parked_bits.len(), 1);
    assert_eq!(tree.parked_count(), 3);
    for s in [10, 11, 12] {
        assert!(!tree.is_alive(s) && tree.is_parked(s), "slot {s} lost on truncate_slots_for_test");
    }
    #[cfg(debug_assertions)]
    tree.debug_verify_parked_topo();
}

#[test]
fn mask_tail_bits_and_rev_iter_handle_short_bitsets() {
    let mut short = [u64::MAX];
    mask_tail_bits(&mut short, 70);
    assert_eq!(short, [u64::MAX], "interior word must not be masked when slice is shorter");

    let mut full = [u64::MAX, u64::MAX];
    mask_tail_bits(&mut full, 70);
    assert_eq!(full, [u64::MAX, (1u64 << 6) - 1], "tail word must be masked to rem bits");

    let mut exact = [u64::MAX];
    mask_tail_bits(&mut exact, 64);
    assert_eq!(exact, [u64::MAX], "multiple of 64 must not mask");

    let mut empty: [u64; 0] = [];
    mask_tail_bits(&mut empty, 70);

    let short_bits = [(1u64 << 10) | (1u64 << 2)];
    let got: Vec<usize> = AliveBitsRevIter::new(&short_bits, 70).collect();
    assert_eq!(got, vec![10, 2], "reverse bitset iter must not mask interior word");

    let full_bits = [(1u64 << 10) | (1u64 << 2), (1u64 << 10) | (1u64 << 3)];
    let got_full: Vec<usize> = AliveBitsRevIter::new(&full_bits, 70).collect();
    assert_eq!(got_full, vec![67, 10, 2], "reverse bitset iter must still mask tail word");
}

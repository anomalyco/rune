use crate::geometry::{Affine, Rect};
use crate::model::{Node, NodeId, TreeId, TreeInfo, UpdateKind};
use crate::roles::Role;
use crate::tree::{A11yTree, BridgeChangeHandler, ChangeFlags, DetachMode, NodeRef};

#[derive(Default)]
struct PatchLog {
    added: Vec<NodeId>,
    removed: Vec<NodeId>,
    updated: Vec<(NodeId, Option<Rect>, Option<Affine>, Option<Rect>, Option<Affine>, ChangeFlags)>,
}

impl BridgeChangeHandler for PatchLog {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.added.push(node.id());
    }
    fn node_updated(&mut self, old: &NodeRef<'_>, new: &NodeRef<'_>, flags: ChangeFlags) {
        self.updated.push((
            new.id(),
            old.data().bounds(),
            old.data().transform().copied(),
            new.data().bounds(),
            new.data().transform().copied(),
            flags,
        ));
    }
    fn focus_moved(&mut self, _old: Option<&NodeRef<'_>>, _new: Option<&NodeRef<'_>>) {}
    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.removed.push(node.id());
    }
}

fn seed_tree() -> A11yTree {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(10), NodeId(11)]);
    let mut plain = Node::new(Role::GenericContainer);
    plain.set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0));
    let mut described = Node::new(Role::GenericContainer);
    described.set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0));
    described.set_description("keeps NodeMore");
    let mut tree = A11yTree::new(
        crate::model::TreeUpdate {
            nodes: vec![(NodeId(1), root), (NodeId(10), plain), (NodeId(11), described)],
            tree: Some(TreeInfo::new(NodeId(1))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());
    assert!(tree.entry(NodeId(10)).unwrap().node.more_ref().is_none());
    assert!(tree.entry(NodeId(11)).unwrap().node.more_ref().is_some());
    tree
}

#[test]
fn patch_geometry_prunes_empty_node_more_and_tracks_stats_and_handler() {
    let mut tree = seed_tree();
    let base_bytes = tree.tracked_node_heap_bytes();
    let r0 = Rect::new(0.0, 0.0, 100.0, 40.0);
    let r1 = Rect::new(0.0, 0.0, 120.0, 40.0);
    let tf1 = Affine::translate((24.0, 8.0));

    // None -> Some allocates `NodeMore`, updates stats, and fires BOUNDS_OR_TRANSFORM.
    let mut log = PatchLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            assert_eq!(tx.patch_geometry(NodeId(999), Some(r1), None, 1, 2), None);
            assert_eq!(tx.patch_geometry(NodeId(10), Some(r0), None, 5, 2), Some(false));
            assert_eq!(tx.patch_geometry(NodeId(10), Some(r1), Some(tf1), 11, 2), Some(true));
            assert_eq!(tx.patch_geometry(NodeId(11), Some(r1), Some(tf1), 12, 2), Some(true));
        },
        &mut log,
    );
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());
    assert!(tree.tracked_node_heap_bytes() > base_bytes);
    assert!(tree.entry(NodeId(10)).unwrap().node.more_ref().is_some());
    assert_eq!(tree.entry(NodeId(10)).unwrap().print, 11);
    assert_eq!(tree.entry(NodeId(10)).unwrap().pass, 2);
    assert_eq!(log.updated.len(), 2);
    assert!(log.updated.contains(&(NodeId(10), Some(r0), None, Some(r1), Some(tf1), ChangeFlags::BOUNDS_OR_TRANSFORM)));

    // Some -> None prunes `NodeMore` back to `None` on plain node, preserves it on described node.
    let mut log2 = PatchLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            assert_eq!(tx.patch_geometry(NodeId(10), None, None, 21, 3), Some(true));
            assert_eq!(tx.patch_geometry(NodeId(11), Some(r0), None, 22, 3), Some(true));
        },
        &mut log2,
    );
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());
    assert_eq!(tree.tracked_node_heap_bytes(), base_bytes);
    assert!(tree.entry(NodeId(10)).unwrap().node.more_ref().is_none());
    assert_eq!(tree.entry(NodeId(10)).unwrap().node.bounds(), None);
    assert_eq!(tree.entry(NodeId(10)).unwrap().node.transform(), None);
    assert!(tree.entry(NodeId(11)).unwrap().node.more_ref().is_some());
    assert_eq!(tree.entry(NodeId(11)).unwrap().node.description(), Some("keeps NodeMore"));
    assert_eq!(tree.entry(NodeId(11)).unwrap().node.transform(), None);
    let bounds_and_flags = ChangeFlags::BOUNDS_OR_TRANSFORM.union(ChangeFlags::ROLE_OR_FLAGS);
    assert!(log2.updated.contains(&(NodeId(10), Some(r1), Some(tf1), None, None, bounds_and_flags)));
    assert!(log2.updated.contains(&(
        NodeId(11),
        Some(r1),
        Some(tf1),
        Some(r0),
        None,
        ChangeFlags::BOUNDS_OR_TRANSFORM,
    )));

    // None -> Some bounds also flips HAS_BOUNDS and includes ROLE_OR_FLAGS without allocating NodeMore.
    let mut log3 = PatchLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            assert_eq!(tx.patch_geometry(NodeId(10), Some(r0), None, 31, 4), Some(true));
        },
        &mut log3,
    );
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());
    assert!(tree.entry(NodeId(10)).unwrap().node.more_ref().is_none());
    assert_eq!(log3.updated, vec![(NodeId(10), None, None, Some(r0), None, bounds_and_flags)]);
}

#[test]
fn patch_geometry_preserves_earliest_override_and_unions_flags() {
    let mut tree = seed_tree();
    let r0 = Rect::new(0.0, 0.0, 100.0, 40.0);
    let r1 = Rect::new(10.0, 0.0, 110.0, 40.0);
    let r2 = Rect::new(20.0, 0.0, 120.0, 40.0);
    let mut log = PatchLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            // Double patch in one tx preserves r0 as pre-tx state.
            assert_eq!(tx.patch_geometry(NodeId(10), Some(r1), None, 1, 2), Some(true));
            assert_eq!(tx.patch_geometry(NodeId(10), Some(r2), None, 2, 2), Some(true));
            // Upsert label then patch geometry unions TEXT_OR_VALUE | BOUNDS_OR_TRANSFORM.
            let mut upd = Node::new(Role::GenericContainer);
            upd.set_bounds(r0);
            upd.set_description("keeps NodeMore");
            upd.set_label("Renamed");
            let _ = tx.upsert(NodeId(11), upd, 3, 2, false);
            assert_eq!(tx.patch_geometry(NodeId(11), Some(r1), None, 4, 2), Some(true));
            // Inserted-in-same-tx node stays in `added`, not `updated`.
            let fresh = Node::new(Role::Button);
            let _ = tx.upsert(NodeId(12), fresh, 5, 2, false);
            assert_eq!(tx.patch_geometry(NodeId(12), Some(r2), None, 6, 2), Some(true));
        },
        &mut log,
    );
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());
    assert_eq!(log.added, vec![NodeId(12)]);
    assert_eq!(tree.entry(NodeId(12)).unwrap().node.bounds(), Some(r2));
    assert_eq!(log.updated.len(), 2);
    assert!(log.updated.contains(&(NodeId(10), Some(r0), None, Some(r2), None, ChangeFlags::BOUNDS_OR_TRANSFORM)));
    assert!(log.updated.contains(&(
        NodeId(11),
        Some(r0),
        None,
        Some(r1),
        None,
        ChangeFlags::TEXT_OR_VALUE.union(ChangeFlags::BOUNDS_OR_TRANSFORM),
    )));
}

#[test]
fn apply_full_with_prints_drops_iterator_before_callbacks() {
    use core::cell::Cell;

    struct SentinelIter<'a, I> {
        inner: I,
        dropped: &'a Cell<bool>,
    }
    impl<I: Iterator> Iterator for SentinelIter<'_, I> {
        type Item = I::Item;
        fn next(&mut self) -> Option<Self::Item> {
            self.inner.next()
        }
    }
    impl<I> Drop for SentinelIter<'_, I> {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }
    struct DropCheck<'a> {
        dropped: &'a Cell<bool>,
        callbacks: usize,
    }
    impl BridgeChangeHandler for DropCheck<'_> {
        fn node_added(&mut self, _: &NodeRef<'_>) {
            assert!(self.dropped.get(), "iterator must drop before node_added");
            self.callbacks += 1;
        }
        fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>, _: ChangeFlags) {
            assert!(self.dropped.get(), "iterator must drop before node_updated");
            self.callbacks += 1;
        }
        fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {
            assert!(self.dropped.get(), "iterator must drop before focus_moved");
            self.callbacks += 1;
        }
        fn node_removed(&mut self, _: &NodeRef<'_>) {
            assert!(self.dropped.get(), "iterator must drop before node_removed");
            self.callbacks += 1;
        }
    }

    let dropped = Cell::new(false);
    let mut tree = A11yTree::empty();
    let iter = SentinelIter {
        inner: [(NodeId(1), Node::new(Role::Window), 1u64)].into_iter(),
        dropped: &dropped,
    };
    let mut handler = DropCheck { dropped: &dropped, callbacks: 0 };
    tree.apply_full_with_prints(
        TreeInfo::new(NodeId(1)),
        TreeId::ROOT,
        NodeId(1),
        1,
        iter,
        &mut handler,
    );
    assert!(dropped.get());
    assert_eq!(handler.callbacks, 1);
}

fn stats_tuple(tree: &A11yTree) -> (usize, usize, usize) {
    (tree.stats.heap_bytes, tree.stats.suppressed_text_runs, tree.stats.text_runs)
}

fn assert_stats_sum_exact(tree: &A11yTree) {
    let mut sum = crate::tree::NodeStats::default();
    for entry in tree.nodes.values() {
        sum.add(crate::tree::NodeStats::of(&entry.node));
    }
    assert_eq!(stats_tuple(tree), (sum.heap_bytes, sum.suppressed_text_runs, sum.text_runs));
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());
}

fn assert_stats_exact(tree: &A11yTree) {
    assert_stats_sum_exact(tree);
    let cloned: Vec<(NodeId, Node)> =
        tree.nodes.iter().map(|(&id, entry)| (id, entry.node.clone())).collect();
    let fresh = A11yTree::new(
        crate::model::TreeUpdate {
            nodes: cloned,
            tree: Some(TreeInfo::new(tree.root_id)),
            tree_id: TreeId::ROOT,
            focus: tree.root_id,
            kind: UpdateKind::Full,
        },
        true,
    );
    assert_eq!(stats_tuple(tree), stats_tuple(&fresh));
}

#[test]
fn patch_geometry_stats_match_fresh_tree_across_transform_transitions() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(10), NodeId(11), NodeId(12), NodeId(13), NodeId(14), NodeId(15)]);
    let mut plain = Node::new(Role::GenericContainer);
    plain.set_bounds(Rect::new(0.0, 0.0, 10.0, 10.0));
    let mut described = Node::new(Role::GenericContainer);
    described.set_description("meta");
    let mut run = Node::new(Role::TextRun);
    run.set_value("hi");
    let mut suppressed = Node::new(Role::GenericContainer);
    suppressed.set_text_runs_suppressed();
    let mut empty_more = Node::new(Role::GenericContainer);
    empty_more.set_description("tmp");
    empty_more.clear_description();
    let mut cleared_rels = Node::new(Role::GenericContainer);
    cleared_rels.set_controls([NodeId(10), NodeId(11)]);
    cleared_rels.clear_controls();
    let mut tree = A11yTree::new(
        crate::model::TreeUpdate {
            nodes: vec![
                (NodeId(1), root),
                (NodeId(10), plain),
                (NodeId(11), described),
                (NodeId(12), run),
                (NodeId(13), suppressed),
                (NodeId(14), empty_more),
                (NodeId(15), cleared_rels),
            ],
            tree: Some(TreeInfo::new(NodeId(1))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    assert_stats_sum_exact(&tree);
    let r1 = Rect::new(4.0, 8.0, 50.0, 20.0);
    let r2 = Rect::new(12.0, 16.0, 60.0, 24.0);
    let tf1 = Affine::translate((3.0, 5.0));
    let tf2 = Affine::scale(2.0);
    let mut log = PatchLog::default();

    // Pre-existing empty `NodeMore` (including cleared relation vec capacity) is reclaimed on `None -> None`.
    let before_14 = tree.tracked_node_heap_bytes();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| assert_eq!(tx.patch_geometry(NodeId(14), Some(r1), None, 1, 2), Some(true)),
        &mut log,
    );
    let reclaimed_14 = before_14 - tree.tracked_node_heap_bytes();
    assert!(reclaimed_14 > 0);
    assert!(tree.entry(NodeId(14)).unwrap().node.more_ref().is_none());
    assert_stats_sum_exact(&tree);

    let before_15 = tree.tracked_node_heap_bytes();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| assert_eq!(tx.patch_geometry(NodeId(15), Some(r1), None, 2, 2), Some(true)),
        &mut log,
    );
    let reclaimed_15 = before_15 - tree.tracked_node_heap_bytes();
    assert!(reclaimed_15 > reclaimed_14);
    assert!(tree.entry(NodeId(15)).unwrap().node.more_ref().is_none());
    assert_stats_exact(&tree);

    let steps: &[(NodeId, Option<Rect>, Option<Affine>)] = &[
        (NodeId(10), Some(r1), None),
        (NodeId(10), None, None),
        (NodeId(11), Some(r1), None),
        (NodeId(12), Some(r2), None),
        (NodeId(13), Some(r1), None),
        (NodeId(10), Some(r1), Some(tf1)),
        (NodeId(10), Some(r2), Some(tf2)),
        (NodeId(10), Some(r2), None),
        (NodeId(11), Some(r2), Some(tf1)),
        (NodeId(11), Some(r1), Some(tf2)),
        (NodeId(11), None, None),
    ];
    for (step, &(id, bounds, tf)) in steps.iter().enumerate() {
        tree.transact(
            UpdateKind::Incremental,
            DetachMode::Explicit,
            NodeId(1),
            |tx| assert_eq!(tx.patch_geometry(id, bounds, tf, step as u64 + 3, 2), Some(true)),
            &mut log,
        );
        assert_stats_exact(&tree);
    }
    assert!(tree.entry(NodeId(10)).unwrap().node.more_ref().is_none());
    assert!(tree.entry(NodeId(11)).unwrap().node.more_ref().is_some());
}

#[test]
fn updated_text_runs_partition_before_non_text_runs_without_duplicates() {
    for len in 0usize..=6 {
        for bits in 0u32..(1 << len) {
            let orig: Vec<(NodeId, ChangeFlags)> =
                (0..len).map(|i| (NodeId(i as u64), ChangeFlags(i as u32 + 1))).collect();
            let mut items = orig.clone();
            let mut expected: Vec<(NodeId, ChangeFlags)> =
                orig.iter().copied().filter(|&(id, _)| (bits >> id.0) & 1 == 1).collect();
            expected.extend(orig.iter().copied().filter(|&(id, _)| (bits >> id.0) & 1 == 0));
            let already_partitioned = expected == orig;
            let mut scratch = Vec::new();
            let mut probes = 0usize;
            super::partition_text_runs_first(&mut items, &mut scratch, |id| {
                probes += 1;
                (bits >> id.0) & 1 == 1
            });
            assert_eq!(probes, len);
            assert_eq!(items, expected);
            assert!(scratch.is_empty());
            if already_partitioned {
                assert_eq!(scratch.capacity(), 0);
            }
        }
    }

    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(10), NodeId(11), NodeId(12), NodeId(22)]);
    let mut box_node = Node::new(Role::GenericContainer);
    box_node.set_bounds(Rect::new(0.0, 0.0, 10.0, 10.0));
    let mut input = Node::new(Role::TextInput);
    input.set_children([NodeId(20), NodeId(21)]);
    let mut tree = A11yTree::new(
        crate::model::TreeUpdate {
            nodes: vec![
                (NodeId(1), root),
                (NodeId(10), box_node),
                (NodeId(11), input),
                (NodeId(12), Node::new(Role::Button)),
                (NodeId(20), Node::new(Role::TextRun)),
                (NodeId(21), Node::new(Role::TextRun)),
                (NodeId(22), Node::new(Role::TextRun)),
            ],
            tree: Some(TreeInfo::new(NodeId(1))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let r1 = Rect::new(1.0, 2.0, 30.0, 12.0);
    let r2 = Rect::new(2.0, 3.0, 40.0, 14.0);

    // No-TextRun update plus brand-new TextRun stays out of `updated`.
    let mut log = PatchLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            assert_eq!(tx.patch_geometry(NodeId(10), Some(r1), None, 1, 2), Some(true));
            assert_eq!(tx.patch_geometry(NodeId(10), Some(r2), None, 2, 2), Some(true));
            assert_eq!(tx.patch_geometry(NodeId(12), Some(r1), None, 3, 2), Some(true));
            assert!(tx.upsert(NodeId(30), Node::new(Role::TextRun), 4, 2, false).inserted);
            assert_eq!(tx.patch_geometry(NodeId(30), Some(r1), None, 4, 2), Some(true));
        },
        &mut log,
    );
    assert_eq!(log.added, vec![NodeId(30)]);
    let no_run_ids: Vec<NodeId> = log.updated.iter().map(|u| u.0).collect();
    assert_eq!(no_run_ids, vec![NodeId(10), NodeId(12)]);
    assert!(!tree.tx.updated_has_text_run);

    // Mixed: non-TextRun first, duplicate TextRun update, role promotion, demotion, and reparent.
    let mut log = PatchLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            let mut next_box = Node::new(Role::GenericContainer);
            next_box.set_bounds(r2);
            next_box.set_children([NodeId(21)]);
            assert!(tx.upsert(NodeId(10), next_box, 5, 3, false).changed);
            let mut next_run = Node::new(Role::TextRun);
            next_run.set_label("abc");
            assert!(tx.upsert(NodeId(20), next_run, 6, 3, false).changed);
            assert_eq!(tx.patch_geometry(NodeId(20), Some(r1), None, 7, 3), Some(true));
            let mut next_input = Node::new(Role::TextInput);
            next_input.set_children([NodeId(20)]);
            assert!(tx.upsert(NodeId(11), next_input, 8, 3, false).changed);
            assert!(tx.upsert(NodeId(12), Node::new(Role::TextRun), 9, 3, false).changed);
            assert_eq!(tx.patch_geometry(NodeId(12), Some(r1), None, 10, 3), Some(true));
            assert_eq!(tx.patch_geometry(NodeId(22), Some(r1), None, 11, 3), Some(true));
            assert!(tx.upsert(NodeId(22), Node::new(Role::Button), 12, 3, false).changed);
        },
        &mut log,
    );
    let ids: Vec<NodeId> = log.updated.iter().map(|u| u.0).collect();
    assert_eq!(ids, vec![NodeId(20), NodeId(12), NodeId(21), NodeId(10), NodeId(11), NodeId(22)]);
    let run20 = log.updated.iter().find(|u| u.0 == NodeId(20)).unwrap();
    let expected20 = ChangeFlags::TEXT_OR_VALUE
        .union(ChangeFlags::BOUNDS_OR_TRANSFORM)
        .union(ChangeFlags::ROLE_OR_FLAGS);
    assert_eq!(run20.5, expected20);
    let run21 = log.updated.iter().find(|u| u.0 == NodeId(21)).unwrap();
    assert_eq!(run21.5, ChangeFlags::RELATIONS_OR_META);
    assert!(!tree.tx.updated_has_text_run);

    // All-TextRun update emits each once and clears `updated_has_text_run`.
    let mut log = PatchLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            assert_eq!(tx.patch_geometry(NodeId(20), Some(r2), None, 13, 4), Some(true));
            assert_eq!(tx.patch_geometry(NodeId(21), Some(r2), None, 14, 4), Some(true));
        },
        &mut log,
    );
    let all_ids: Vec<NodeId> = log.updated.iter().map(|u| u.0).collect();
    assert_eq!(all_ids, vec![NodeId(20), NodeId(21)]);
    assert!(!tree.tx.updated_has_text_run);

    // Non-TextRun updated, removed, and reinserted as TextRun in the same tx must still partition.
    let mut log = PatchLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            assert_eq!(tx.patch_geometry(NodeId(10), Some(r1), None, 15, 5), Some(true));
            assert_eq!(tx.patch_geometry(NodeId(22), Some(r1), None, 16, 5), Some(true));
            assert!(tx.remove_known(NodeId(22)));
            assert!(tx.upsert(NodeId(22), Node::new(Role::TextRun), 17, 5, false).inserted);
        },
        &mut log,
    );
    let reinsert_ids: Vec<NodeId> = log.updated.iter().map(|u| u.0).collect();
    assert_eq!(reinsert_ids, vec![NodeId(22), NodeId(10)]);
    assert!(!tree.tx.updated_has_text_run);
}

#[test]
fn record_removed_preserves_old_parent_and_skips_fresh_nodes() {
    #[derive(Default)]
    struct RemovedLog(Vec<(NodeId, Option<NodeId>)>);
    impl BridgeChangeHandler for RemovedLog {
        fn node_added(&mut self, _: &NodeRef<'_>) {}
        fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>, _: ChangeFlags) {}
        fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
        fn node_removed(&mut self, node: &NodeRef<'_>) {
            self.0.push((node.id(), node.parent_id()));
        }
    }

    let mut tree = seed_tree();
    let mut log = RemovedLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Auto,
        NodeId(1),
        |tx| {
            let mut root = Node::new(Role::Window);
            root.set_children([NodeId(11)]);
            assert!(tx.upsert(NodeId(1), root, 1, 2, false).changed);
            assert!(tx.upsert(NodeId(99), Node::new(Role::Button), 2, 2, false).inserted);
            assert!(tx.remove_known(NodeId(99)));
            assert_eq!(tx.patch_geometry(NodeId(11), None, None, 3, 2), Some(true));
            assert!(tx.remove_known(NodeId(11)));
        },
        &mut log,
    );
    assert!(log.0.contains(&(NodeId(10), Some(NodeId(1)))));
    assert!(log.0.contains(&(NodeId(11), Some(NodeId(1)))));
    assert!(!log.0.iter().any(|&(id, _)| id == NodeId(99)));
    assert_stats_exact(&tree);
}

#[test]
fn updated_preserves_label_before_button_order_with_text_run() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(10), NodeId(20)]);
    let mut button = Node::new(Role::Button);
    button.set_children([NodeId(11)]);
    button.set_bounds(Rect::new(0.0, 0.0, 40.0, 20.0));
    let mut label = Node::new(Role::Label);
    label.set_label("Old");
    let mut run = Node::new(Role::TextRun);
    run.set_value("Run");
    let mut tree = A11yTree::new(
        crate::model::TreeUpdate {
            nodes: vec![
                (NodeId(1), root),
                (NodeId(10), button),
                (NodeId(11), label),
                (NodeId(20), run),
            ],
            tree: Some(TreeInfo::new(NodeId(1))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let mut log = PatchLog::default();
    tree.transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            let mut next_label = Node::new(Role::Label);
            next_label.set_label("New");
            assert!(tx.upsert(NodeId(11), next_label, 1, 2, false).changed);
            assert_eq!(
                tx.patch_geometry(NodeId(10), Some(Rect::new(10.0, 0.0, 50.0, 20.0)), None, 2, 2),
                Some(true),
            );
            let mut next_run = Node::new(Role::TextRun);
            next_run.set_value("Run2");
            assert!(tx.upsert(NodeId(20), next_run, 3, 2, false).changed);
        },
        &mut log,
    );
    let ids: Vec<NodeId> = log.updated.iter().map(|u| u.0).collect();
    assert_eq!(ids, vec![NodeId(20), NodeId(11), NodeId(10)]);
    assert!(tree.tx.non_text_runs.is_empty());
    assert!(!tree.tx.updated_has_text_run);

    let prev_cap = tree.tx.non_text_runs.capacity();
    let prev_heap = tree.heap_bytes();
    tree.tx.non_text_runs.reserve(512);
    let grown_cap = tree.tx.non_text_runs.capacity();
    assert!(grown_cap >= 512);
    assert_eq!(
        tree.heap_bytes() - prev_heap,
        (grown_cap - prev_cap) * core::mem::size_of::<(NodeId, ChangeFlags)>(),
    );
    tree.tx.shrink_if_oversized();
    assert!(tree.tx.non_text_runs.capacity() < grown_cap);
}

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

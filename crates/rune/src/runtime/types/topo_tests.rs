use super::{
    CommitDelta, CommitUndo, Node, NodeFlags, NodeGeomFlags, NodeKey, NodePath, NodeSlot,
    NodeTables, ParentIdx, SlotTopo, TOPO_NONE, TreeState, rebuild_topo,
};
use crate::{Color, Cx, El, Env, OverlayTarget, Runtime, Transition, col, el};
use rune_layout::SlotId;
use rune_motion::NodeId;

fn node_with_parent(id: u64, parent: Option<usize>) -> Node {
    Node {
        id: NodeId(id),
        path: NodePath::empty(),
        key: NodeKey::NONE,
        handlers: Default::default(),
        cold: Default::default(),
        vis: crate::el::Visual::default(),
        taffy: SlotId(0),
        epoch: 0,
        flags: NodeFlags::default(),
        parent_idx: ParentIdx::from_option(parent),
        role_tag: crate::el::RoleTag::GROUP,
        vis_flags: crate::el::VisualFlags::default(),
        layout_flags: Default::default(),
        hover_within_idx: NodeTables::NO_HOVER_WITHIN,
        motion_idx: NodeTables::DEFAULT_MOTION,
        geom_flags: NodeGeomFlags::ZERO,
        lang_idx: NodeTables::NO_LANG,
    }
}

fn tree_from_parents(parents: &[Option<usize>], present_count: usize) -> TreeState {
    let mut tree = TreeState::new();
    for (i, &p) in parents.iter().enumerate() {
        let slot = tree.push_node_for_test(node_with_parent((i + 1) as u64, p));
        if i >= present_count {
            tree.set_slot_exiting_for_test(slot, true);
        }
    }
    tree.sync_topo();
    tree
}

#[test]
fn slot_topo_layout_and_default() {
    assert_eq!(std::mem::size_of::<SlotTopo>(), 16);
    assert_eq!(
        SlotTopo::default(),
        SlotTopo {
            first_child: TOPO_NONE,
            last_child: TOPO_NONE,
            prev_sibling: TOPO_NONE,
            next_sibling: TOPO_NONE,
        }
    );
    let slot: NodeSlot = 7usize;
    assert_eq!(slot, 7);
}

#[test]
fn empty_and_single_node_trees() {
    let mut empty = TreeState::new();
    assert_eq!(empty.topo.capacity(), 0);
    assert_eq!(empty.root_slot(), None);
    assert!(empty.exiting_slots().is_empty());
    assert!(!empty.is_present(0));
    assert!(!empty.is_exiting(0));
    assert_eq!(empty.get_node(0).map(|n| n.id), None);
    assert_eq!(empty.parent_of(0), None);
    assert_eq!(empty.first_child(0), None);
    assert_eq!(empty.last_child(0), None);
    assert_eq!(empty.next_sibling(0), None);
    assert_eq!(empty.prev_sibling(0), None);
    assert!(empty.children(0).next().is_none());
    assert!(empty.children_rev(0).next().is_none());
    assert!(empty.walk_preorder(0).next().is_none());
    assert!(empty.walk_preorder_skip(0).next().is_none());
    assert!(empty.walk_present().next().is_none());
    assert!(!empty.contains_descendant(0, 0));
    assert_eq!(empty.subtree_skip_next(0), None);
    empty.sync_topo();
    assert_eq!(empty.topo.capacity(), 0);

    let mut single = tree_from_parents(&[None], 1);
    assert_eq!(single.root_slot(), Some(0));
    assert!(single.exiting_slots().is_empty());
    assert!(single.is_present(0) && !single.is_exiting(0));
    assert_eq!(single.node(0).id, NodeId(1));
    assert_eq!(single.node_mut(0).id, NodeId(1));
    assert_eq!(single.get_node(0).map(|n| n.id), Some(NodeId(1)));
    assert_eq!(single.topo().len(), 1);
    assert_eq!(single.parent_of(0), None);
    assert_eq!(single.first_child(0), None);
    assert_eq!(single.last_child(0), None);
    assert_eq!(single.walk_preorder(0).collect::<Vec<_>>(), vec![0]);
    assert_eq!(single.walk_present().collect::<Vec<_>>(), vec![0]);
    assert!(single.contains_descendant(0, 0));
    assert!(!single.contains_descendant(0, 1));
    assert_eq!(single.subtree_skip_next(0), None);
}

#[test]
fn deep_and_wide_trees_without_recursion() {
    let depth = 200usize;
    let deep_parents: Vec<Option<usize>> = (0..depth)
        .map(|i| if i == 0 { None } else { Some(i - 1) })
        .collect();
    let deep = tree_from_parents(&deep_parents, depth);
    assert_eq!(
        deep.walk_preorder(0).collect::<Vec<_>>(),
        (0..depth).collect::<Vec<_>>()
    );
    assert_eq!(
        deep.walk_preorder(100).collect::<Vec<_>>(),
        (100..depth).collect::<Vec<_>>()
    );
    assert!(deep.contains_descendant(0, depth - 1));
    assert!(!deep.contains_descendant(depth - 1, 0));
    assert_eq!(deep.subtree_skip_next(depth - 1), None);

    let width = 16usize;
    let mut wide_parents = vec![None];
    wide_parents.extend(std::iter::repeat_n(Some(0), width));
    let wide = tree_from_parents(&wide_parents, width + 1);
    assert_eq!(wide.first_child(0), Some(1));
    assert_eq!(wide.last_child(0), Some(width));
    assert_eq!(wide.prev_sibling(1), None);
    assert_eq!(wide.next_sibling(width), None);
    for c in 1..=width {
        assert_eq!(wide.parent_of(c), Some(0));
        assert_eq!(wide.prev_sibling(c), (c > 1).then_some(c - 1));
        assert_eq!(wide.next_sibling(c), (c < width).then_some(c + 1));
    }
    assert_eq!(
        wide.children(0).collect::<Vec<_>>(),
        (1..=width).collect::<Vec<_>>()
    );
    assert_eq!(
        wide.children_rev(0).collect::<Vec<_>>(),
        (1..=width).rev().collect::<Vec<_>>()
    );
}

#[test]
fn preorder_walk_skip_cursor_descendants_and_subtree_skip() {
    // 0 -> [1 -> [2, 3 -> [4]], 5 -> [6], 7]
    let parents = [
        None,
        Some(0),
        Some(1),
        Some(1),
        Some(3),
        Some(0),
        Some(5),
        Some(0),
    ];
    let tree = tree_from_parents(&parents, parents.len());
    assert_eq!(
        tree.walk_preorder(0).collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4, 5, 6, 7]
    );
    // Subtree walk must never escape `root`.
    assert_eq!(tree.walk_preorder(1).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
    assert_eq!(tree.walk_preorder(5).collect::<Vec<_>>(), vec![5, 6]);
    assert_eq!(tree.walk_preorder(7).collect::<Vec<_>>(), vec![7]);

    // `contains_descendant`: self, child, grandchild, sibling, root, OOB.
    assert!(tree.contains_descendant(1, 1));
    assert!(tree.contains_descendant(1, 3));
    assert!(tree.contains_descendant(1, 4));
    assert!(tree.contains_descendant(0, 4));
    assert!(!tree.contains_descendant(1, 5));
    assert!(!tree.contains_descendant(4, 0));
    assert!(!tree.contains_descendant(0, 99));
    assert!(!tree.contains_descendant(99, 0));
    assert!(!tree.contains_descendant(99, 99));

    // `subtree_skip_next`: mid-sibling, last-child (with uncle), last-child of tree, root, OOB.
    assert_eq!(tree.subtree_skip_next(1), Some(5));
    assert_eq!(tree.subtree_skip_next(2), Some(3));
    assert_eq!(tree.subtree_skip_next(3), Some(5));
    assert_eq!(tree.subtree_skip_next(4), Some(5));
    assert_eq!(tree.subtree_skip_next(5), Some(7));
    assert_eq!(tree.subtree_skip_next(6), Some(7));
    assert_eq!(tree.subtree_skip_next(7), None);
    assert_eq!(tree.subtree_skip_next(0), None);
    assert_eq!(tree.subtree_skip_next(99), None);

    // Skip at root.
    let mut cur = tree.walk_preorder_skip(0);
    assert_eq!(cur.next(), Some(0));
    cur.skip_subtree(0);
    assert_eq!(cur.next(), None);

    // Skip at mid-sibling (`1`) and leaf (`6`).
    let mut cur = tree.walk_preorder_skip(0);
    let mut visited = Vec::new();
    while let Some(s) = cur.next() {
        visited.push(s);
        if s == 1 || s == 6 {
            cur.skip_subtree(s);
        }
    }
    assert_eq!(visited, vec![0, 1, 5, 6, 7]);

    // Skip ancestor (`1`) while inside its child (`2`), scoped to root `0`.
    let mut cur = tree.walk_preorder_skip(0);
    assert_eq!(cur.next(), Some(0));
    assert_eq!(cur.next(), Some(1));
    assert_eq!(cur.next(), Some(2));
    cur.skip_subtree(1);
    assert_eq!(cur.next(), Some(5));

    // Scoped subtree cursor never escapes `1`.
    let mut cur = tree.walk_preorder_skip(1);
    assert_eq!(cur.next(), Some(1));
    cur.skip_subtree(1);
    assert_eq!(cur.next(), None);

    // `next_skipping_children`.
    let mut cur = tree.walk_preorder_skip(0);
    assert_eq!(cur.next(), Some(0));
    assert_eq!(cur.next(), Some(1));
    assert_eq!(cur.next_skipping_children(), Some(5));
    assert_eq!(cur.next(), Some(6));
    assert_eq!(cur.next_skipping_children(), Some(7));
    assert_eq!(cur.next_skipping_children(), None);

    // `skip_subtree` on a strict ancestor of `root` (with a following sibling `5`) must not escape.
    let mut cur = tree.walk_preorder_skip(3);
    assert_eq!(cur.next(), Some(3));
    cur.skip_subtree(1);
    assert_eq!(cur.next(), None);

    // `skip_subtree` before the first `next()` exhausts cleanly for `root` and strict ancestors.
    let mut cur = tree.walk_preorder_skip(3);
    cur.skip_subtree(3);
    assert_eq!(cur.next(), None);
    let mut cur = tree.walk_preorder_skip(3);
    cur.skip_subtree(1);
    assert_eq!(cur.next(), None);

    // `skip_subtree(ancestor)` followed by `next_skipping_children()` must not rewind.
    let mut cur = tree.walk_preorder_skip(0);
    assert_eq!(cur.next(), Some(0));
    assert_eq!(cur.next(), Some(1));
    assert_eq!(cur.next(), Some(2));
    cur.skip_subtree(1);
    assert_eq!(cur.next_skipping_children(), Some(5));

    // `contains_descendant` terminates cleanly on a 2-node parent cycle (`0 -> 1 -> 0`).
    let mut cyclic = TreeState::new();
    cyclic.push_node_for_test(node_with_parent(1, Some(1)));
    cyclic.push_node_for_test(node_with_parent(2, Some(0)));
    cyclic.push_node_for_test(node_with_parent(3, None));
    assert!(cyclic.contains_descendant(0, 1));
    assert!(cyclic.contains_descendant(1, 0));
    assert!(!cyclic.contains_descendant(2, 0));
    assert!(!cyclic.contains_descendant(0, 2));
}

#[test]
fn multi_root_exiting_tail_bfs_and_non_preorder_trees() {
    // Present: 0 -> [1 -> [2], 3]. Exiting: 4 (child of non-last 1), 5 (orphaned root).
    let parents = [None, Some(0), Some(1), Some(0), Some(1), None];
    let tree = tree_from_parents(&parents, 4);
    assert_eq!(tree.exiting_slots().collect::<Vec<_>>(), vec![4, 5]);
    assert!(tree.is_present(3) && !tree.is_exiting(3));
    assert!(!tree.is_present(4) && tree.is_exiting(4));
    assert!(!tree.is_present(5) && tree.is_exiting(5));
    assert!(!tree.is_present(6) && !tree.is_exiting(6));
    assert_eq!(tree.children(1).collect::<Vec<_>>(), vec![2, 4]);
    assert_eq!(
        tree.walk_preorder(0).collect::<Vec<_>>(),
        vec![0, 1, 2, 4, 3]
    );
    assert_eq!(tree.walk_present().collect::<Vec<_>>(), vec![0, 1, 2, 3]);
    assert_eq!(tree.walk_preorder(5).collect::<Vec<_>>(), vec![5]);
    assert_eq!(tree.prev_sibling(5), None);
    assert_eq!(tree.next_sibling(5), None);

    // Non-preorder (`F_NON_PREORDER`): `[root(None), leaf(2), branch(0)]`.
    let non_pre = tree_from_parents(&[None, Some(2), Some(0)], 3);
    assert_eq!(non_pre.walk_preorder(0).collect::<Vec<_>>(), vec![0, 2, 1]);
    assert_eq!(non_pre.walk_present().collect::<Vec<_>>(), vec![0, 2, 1]);

    // BFS-ordered topological slice: `[root(None), a(0), b(0), a_child(1)]`.
    let bfs = tree_from_parents(&[None, Some(0), Some(0), Some(1)], 4);
    assert_eq!(bfs.walk_preorder(0).collect::<Vec<_>>(), vec![0, 1, 3, 2]);
}

#[test]
fn runtime_commit_portal_exit_prune_rest_and_release_hidden_sync() {
    const LAYER: OverlayTarget = OverlayTarget::new("topo-test-layer");

    struct State {
        show_exit: bool,
        show_host: bool,
        alt_fill: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut left = col().key("left").size(40.0, 40.0).child(
            el().key("owner")
                .size(10.0, 10.0)
                .portal(LAYER, el().key("pop").size(16.0, 16.0)),
        );
        if s.show_exit {
            left = left.child(
                el().key("bye")
                    .size(10.0, 10.0)
                    .fill(Color::BLACK)
                    .transition(Transition::opacity()),
            );
        }
        let mut root = col().key("root").size(200.0, 120.0).child(left).child(
            el().key("right").size(40.0, 40.0).fill(if s.alt_fill {
                Color::WHITE
            } else {
                Color::BLACK
            }),
        );
        if s.show_host {
            root = root.child(
                el().key("host")
                    .size(80.0, 60.0)
                    .overlay_target(LAYER)
                    .transition(Transition::opacity()),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State {
            show_exit: true,
            show_host: true,
            alt_fill: false,
        },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.tree.has_portal);
    let n0 = rt.tree.live_len();
    assert_eq!(rt.tree.present_count(), n0);
    assert_eq!(rt.tree.topo().len(), rt.tree.slot_cap());
    let mut present0: Vec<_> = rt.tree.walk_present().collect();
    assert_eq!(present0.len(), n0);
    present0.sort_unstable();
    assert_eq!(present0, (0..n0).collect::<Vec<_>>());
    assert!(rt.tree.retained_bytes(false) >= rt.tree.topo.capacity() * size_of::<SlotTopo>());

    // Steady-state non-commit frame preserves `nodes_gen` and `topo` allocation untouched.
    let gen0 = rt.tree.nodes_gen();
    let ptr0 = rt.tree.topo.as_ptr();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.tree.nodes_gen(), gen0);
    assert_eq!(rt.tree.topo.as_ptr(), ptr0);

    // Same-topology commit advances `topo_gen` without rebuilding (`same_id_topo`).
    rt.update(|s, tx| {
        s.alt_fill = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.tree.nodes_gen(), gen0);
    assert_eq!(rt.tree.topo().len(), rt.tree.slot_cap());
    assert_eq!(rt.tree.topo.as_ptr(), ptr0);

    // Trigger exiting child under non-last branch `left` + exiting portal host.
    let bye_id = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("bye"))
        .unwrap()
        .id;
    rt.update(|s, _| {
        s.show_exit = false;
        s.show_host = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.tree.exiting_slots().is_empty());
    let pl = rt.tree.present_count();
    assert_eq!(pl + rt.tree.exiting_count(), rt.tree.live_len());
    let present: Vec<_> = rt.tree.walk_present().collect();
    assert_eq!(present.len(), pl);
    assert!(present.iter().all(|&s| rt.tree.is_present(s)));
    let bye_slot = rt
        .tree
        .slot_of_id(bye_id)
        .expect("bye should be exiting");
    assert!(rt.tree.is_exiting(bye_slot) && !rt.tree.is_present(bye_slot));
    assert!(!present.contains(&bye_slot));

    // Advance until `bye` finishes exiting and `prune_exited` frees the exiting slots.
    for _ in 0..300 {
        rt.frame(1.0 / 60.0);
        if rt.tree.exiting_slots().is_empty() {
            break;
        }
    }
    rt.prune_exited();
    assert_eq!(rt.tree.present_count(), rt.tree.live_len());
    assert!(rt.tree.exiting_slots().is_empty());
    assert_eq!(rt.tree.topo().len(), rt.tree.slot_cap());

    // External unmount of an interior container orphans its remaining child into a second root;
    // `topo` must stay synchronized.
    let left_id = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("left"))
        .unwrap()
        .id;
    rt.scene.unmount(left_id);
    rt.prune_exited();
    assert_eq!(rt.tree.present_count(), rt.tree.live_len());
    assert_eq!(rt.tree.topo().len(), rt.tree.slot_cap());

    // `rest()` shrinks oversized `topo` capacity back down toward the `64` floor.
    rt.core_mut().tree.topo.reserve_exact(4096);
    assert!(rt.tree.topo.capacity() >= 4096);
    let bytes_bloated = rt.tree.retained_bytes(false);
    rt.rest();
    assert!(rt.tree.topo.capacity() <= 256);
    assert!(rt.tree.retained_bytes(false) < bytes_bloated);

    // `release_hidden()` keeps `topo` synchronized across its `nodes_gen` bump.
    rt.core_mut().release_hidden();
    assert_eq!(rt.tree.topo().len(), rt.tree.slot_cap());

    // Rebuilding into an empty slice clears `topo` without panicking.
    let mut scratch = vec![SlotTopo::EMPTY; 4];
    rebuild_topo(&[], &mut scratch);
    assert!(scratch.is_empty());
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "prev_sibling")]
fn debug_verify_topo_catches_corrupted_sibling_link() {
    let mut tree = tree_from_parents(&[None, Some(0), Some(0)], 3);
    tree.topo[2].prev_sibling = TOPO_NONE;
    super::debug_verify_topo(
        tree.slots_slice(),
        tree.alive_bits(),
        tree.exiting_slots_slice(),
        tree.root_slot(),
        tree.present_count(),
        tree.live_len(),
        &tree.topo,
    );
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "requires last yielded slot or ancestor")]
fn skip_subtree_before_first_next_rejects_descendant() {
    let tree = tree_from_parents(&[None, Some(0), Some(1)], 3);
    let mut cur = tree.walk_preorder_skip(1);
    cur.skip_subtree(2);
}

#[test]
fn subtree_end_preorder_fast_path_matches_is_descendant() {
    let reference = |tree: &TreeState, root: usize| {
        (root + 1..tree.live_len())
            .take_while(|&j| tree.is_descendant(j, root))
            .last()
            .unwrap_or(root)
    };
    let cases: &[(&[Option<usize>], usize, bool)] = &[
        (&[], 0, true),
        (&[None], 1, true),
        (&[None, Some(0), Some(1), Some(2), Some(1), Some(0), Some(5)], 7, true),
        // Exiting nodes trailing after present slots with parents inside and outside a subtree.
        (&[None, Some(0), Some(1), Some(1), Some(0)], 3, true),
        // Non-contiguous preorder slices (multiple roots and BFS order).
        (&[None, None, Some(0)], 3, true),
        (&[None, Some(0), Some(0), Some(1)], 4, true),
        // Non-preorder (`F_NON_PREORDER`) falls back to `is_descendant`.
        (&[None, Some(2), Some(0)], 3, false),
    ];
    for &(parents, present_count, preorder) in cases {
        let mut tree = tree_from_parents(parents, present_count);
        tree.input_indices.forget();
        for root in 0..=parents.len() {
            assert_eq!(tree.subtree_end(root), reference(&tree, root));
        }
        tree.input_indices.preorder = preorder;
        let nodes_gen = tree.nodes_gen();
        let slot_cap = tree.slot_cap();
        let ptr = tree.slots_slice().as_ptr();
        tree.input_indices.mark_fresh(nodes_gen, slot_cap, ptr);
        for root in 0..=parents.len() {
            assert_eq!(
                tree.subtree_end(root),
                reference(&tree, root),
                "preorder={preorder} root={root} parents={parents:?}"
            );
        }
    }
}

#[test]
fn sparse_out_of_order_siblings_preserve_authoritative_topo_order() {
    let mut tree = TreeState::new();
    let mut undo = CommitUndo::default();
    let mut delta = CommitDelta::default();
    tree.insert_slot(0, node_with_parent(1, None), None, &mut undo, &mut delta);
    tree.set_root_slot(Some(0));
    tree.insert_slot(5, node_with_parent(2, None), None, &mut undo, &mut delta);
    tree.insert_slot(2, node_with_parent(3, None), None, &mut undo, &mut delta);
    tree.insert_slot(7, node_with_parent(4, None), None, &mut undo, &mut delta);
    tree.insert_slot(4, node_with_parent(5, None), None, &mut undo, &mut delta);
    tree.insert_slot(3, node_with_parent(6, None), None, &mut undo, &mut delta);
    tree.attach_child_tail(0, 5, &mut undo, &mut delta);
    tree.attach_child_tail(0, 2, &mut undo, &mut delta);
    tree.attach_child_tail(0, 7, &mut undo, &mut delta);
    tree.attach_child_tail(5, 4, &mut undo, &mut delta);
    tree.attach_child_tail(0, 3, &mut undo, &mut delta);
    tree.set_slot_exiting_for_test(3, true);
    tree.mark_topo_synced();

    assert_eq!(tree.slot_cap(), 8);
    assert_eq!(tree.live_len(), 6);
    assert_eq!(tree.present_count(), 5);
    assert_eq!(tree.exiting_count(), 1);
    assert!(!tree.is_alive(1) && !tree.is_alive(6));
    assert_eq!(tree.children(0).collect::<Vec<_>>(), vec![5, 2, 7, 3]);
    assert_eq!(tree.children_rev(0).collect::<Vec<_>>(), vec![3, 7, 2, 5]);
    assert_eq!(tree.walk_preorder(0).collect::<Vec<_>>(), vec![0, 5, 4, 2, 7, 3]);
    assert_eq!(tree.walk_present().collect::<Vec<_>>(), vec![0, 5, 4, 2, 7]);
    assert_eq!(tree.subtree_skip_next(5), Some(2));
    assert_eq!(tree.subtree_skip_next(4), Some(2));
    assert_eq!(tree.subtree_skip_next(2), Some(7));
    assert_eq!(tree.subtree_skip_next(7), Some(3));
    assert_eq!(tree.subtree_skip_next(3), None);
}

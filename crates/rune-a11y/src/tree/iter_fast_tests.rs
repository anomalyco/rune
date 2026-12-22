//! Inline-stack, depth-spill, interleaved-schedule, and edge-guard tests for [`super`].

#![forbid(unsafe_code)]

use rune_core::fx::FxHashMap;

use crate::filter::FilterResult;
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::Role;
use crate::tree::{A11yTree, NodeEntry, NodeRef, TreeView};

use super::{FilteredChildrenCore, FilteredSiblingsCore, InlineFrames};

fn make_node(role: Role, children: impl Into<Vec<NodeId>>) -> Node {
    let mut node = Node::new(role);
    node.set_children(children);
    node
}

fn build_tree(nodes: Vec<(NodeId, Node)>) -> A11yTree {
    A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    )
}

fn role_filter(node: &NodeRef<'_>) -> FilterResult {
    match node.role() {
        Role::GenericContainer => FilterResult::ExcludeNode,
        Role::Group => FilterResult::ExcludeSubtree,
        _ => FilterResult::Include,
    }
}

fn collect_ids<'a>(iter: impl Iterator<Item = NodeRef<'a>>) -> Vec<NodeId> {
    iter.map(|node| node.id()).collect()
}

fn drain_pop<T>(frames: &mut InlineFrames<T>) -> Vec<T> {
    let mut out = Vec::new();
    while let Some(val) = frames.pop() {
        out.push(val);
    }
    assert!(frames.is_empty());
    assert!(frames.last_mut().is_none());
    out
}

fn assert_inline_invariant<T>(frames: &InlineFrames<T>, expected_len: usize) {
    let expected_inline = u8::try_from(expected_len.min(2)).unwrap();
    assert_eq!(frames.inline_len, expected_inline);
    assert_eq!(frames.spill.len(), expected_len.saturating_sub(2));
    assert_eq!(frames.is_empty(), expected_len == 0);
}

fn drain_schedule<'a>(
    mut iter: impl DoubleEndedIterator<Item = NodeRef<'a>>,
    len: usize,
    mask: u32,
) -> Vec<NodeId> {
    let mut out = Vec::with_capacity(len);
    for step in 0..len {
        let item = if (mask & (1u32 << step)) != 0 {
            iter.next_back()
        } else {
            iter.next()
        };
        if let Some(node) = item {
            out.push(node.id());
        }
    }
    assert!(iter.next().is_none());
    assert!(iter.next_back().is_none());
    out
}

fn expected_schedule(expected: &[NodeId], mask: u32) -> Vec<NodeId> {
    let mut lo = 0usize;
    let mut hi = expected.len();
    let mut out = Vec::with_capacity(expected.len());
    for step in 0..expected.len() {
        if (mask & (1u32 << step)) != 0 {
            hi -= 1;
            out.push(expected[hi]);
        } else {
            out.push(expected[lo]);
            lo += 1;
        }
    }
    out
}

#[test]
fn inline_frames_push_pop_last_mut_and_reverse_across_boundaries() {
    for len in 0usize..=12usize {
        let mut frames: InlineFrames<usize> = InlineFrames::new();
        assert_inline_invariant(&frames, 0);
        for i in 0..len {
            frames.push(i);
            assert_inline_invariant(&frames, i + 1);
            if i < 2 {
                assert_eq!(frames.spill.capacity(), 0);
            }
        }
        if let Some(top) = frames.last_mut() {
            assert_eq!(*top, len - 1);
            *top += 100;
        }
        if let Some(top) = frames.last_mut() {
            assert_eq!(*top, len + 99);
            *top -= 100;
        }
        let popped = drain_pop(&mut frames);
        let expected_lifo: Vec<usize> = (0..len).rev().collect();
        assert_eq!(popped, expected_lifo);

        let mut rev_frames: InlineFrames<usize> = InlineFrames::new();
        for i in 0..len {
            rev_frames.push(i);
        }
        rev_frames.reverse();
        assert_inline_invariant(&rev_frames, len);
        if len <= 2 {
            assert_eq!(rev_frames.spill.capacity(), 0);
        }
        let expected_fifo: Vec<usize> = (0..len).collect();
        assert_eq!(drain_pop(&mut rev_frames), expected_fifo);

        let mut owned: InlineFrames<String> = InlineFrames::new();
        for i in 0..len {
            owned.push(format!("f{i}"));
        }
        owned.reverse();
        let expected_owned: Vec<String> = (0..len).map(|i| format!("f{i}")).collect();
        assert_eq!(drain_pop(&mut owned), expected_owned);
    }
}

#[test]
fn inline_frames_spill_back_to_inline_and_clear() {
    let mut frames: InlineFrames<usize> = InlineFrames::new();
    for i in 0usize..5usize {
        frames.push(i);
    }
    assert_eq!(frames.pop(), Some(4usize));
    assert_eq!(frames.pop(), Some(3usize));
    assert_eq!(frames.pop(), Some(2usize));
    assert_inline_invariant(&frames, 2);
    assert_eq!(frames.pop(), Some(1usize));
    assert_inline_invariant(&frames, 1);

    if let Some(top) = frames.last_mut() {
        *top = 10usize;
    }
    frames.push(20usize);
    assert_inline_invariant(&frames, 2);
    frames.reverse();
    assert_eq!(frames.pop(), Some(10usize));

    frames.push(30usize);
    frames.push(40usize);
    frames.push(50usize);
    frames.reverse();
    assert_eq!(drain_pop(&mut frames), [20usize, 30usize, 40usize, 50usize]);

    for count in [1usize, 2usize, 5usize] {
        for i in 0..count {
            frames.push(i);
        }
        frames.clear();
        assert_inline_invariant(&frames, 0);
        assert!(frames.slots[0].is_none());
        assert!(frames.slots[1].is_none());
        assert!(frames.pop().is_none());
        assert!(frames.last_mut().is_none());
        frames.push(7usize);
        assert_eq!(frames.pop(), Some(7usize));
    }
}

#[test]
fn empty_and_excluded_parents_leave_children_stacks_empty() {
    let empty_tree = build_tree(vec![(NodeId(0), Node::new(Role::Window))]);
    let root = empty_tree.root();
    let mut core = FilteredChildrenCore::new(root);
    assert!(core.front_stack.is_empty());
    assert!(core.back_stack.is_empty());
    assert_eq!(core.front_stack.spill.capacity(), 0);
    assert_eq!(core.back_stack.spill.capacity(), 0);
    assert!(core.next_front(&role_filter).is_none());
    assert!(core.next_back(&role_filter).is_none());

    let excluded_tree = build_tree(vec![
        (
            NodeId(0),
            make_node(Role::Window, [NodeId(1), NodeId(2), NodeId(4)]),
        ),
        (NodeId(1), Node::new(Role::GenericContainer)),
        (NodeId(2), make_node(Role::Group, [NodeId(3)])),
        (NodeId(3), Node::new(Role::Button)),
        (NodeId(4), make_node(Role::GenericContainer, [NodeId(5)])),
        (NodeId(5), Node::new(Role::GenericContainer)),
    ]);
    let mut it = excluded_tree.root().filtered_children(role_filter);
    assert!(it.next_back().is_none());
    assert!(it.next().is_none());
}

#[test]
fn nested_exclude_levels_one_through_six_preserve_order_and_inline_cap() {
    for depth in 1u64..=6u64 {
        let mut nodes = vec![
            (NodeId(0), make_node(Role::Window, [NodeId(1)])),
            (NodeId(300), Node::new(Role::Button)),
        ];
        for level in 1u64..=depth {
            let inner = if level < depth {
                NodeId(level + 1)
            } else {
                NodeId(300)
            };
            nodes.push((
                NodeId(level),
                make_node(
                    Role::GenericContainer,
                    [
                        NodeId(100 + level),
                        NodeId(400 + level),
                        inner,
                        NodeId(200 + level),
                    ],
                ),
            ));
            nodes.push((NodeId(100 + level), Node::new(Role::Button)));
            nodes.push((NodeId(200 + level), Node::new(Role::Button)));
            nodes.push((
                NodeId(400 + level),
                make_node(Role::Group, [NodeId(500 + level)]),
            ));
            nodes.push((NodeId(500 + level), Node::new(Role::Button)));
        }
        let tree = build_tree(nodes);
        let left: Vec<NodeId> = (1u64..=depth).map(|k| NodeId(100 + k)).collect();
        let right: Vec<NodeId> = (1u64..=depth).rev().map(|k| NodeId(200 + k)).collect();
        let mut expected = left.clone();
        expected.push(NodeId(300));
        expected.extend_from_slice(&right);
        let expected_rev: Vec<NodeId> = expected.iter().copied().rev().collect();

        assert_eq!(collect_ids(tree.root().filtered_children(role_filter)), expected);
        assert_eq!(
            collect_ids(tree.root().filtered_children(role_filter).rev()),
            expected_rev
        );

        if depth == 1 {
            let mut child_core = FilteredChildrenCore::new(tree.root());
            while child_core.next_front(&role_filter).is_some() {}
            assert_eq!(child_core.front_stack.spill.capacity(), 0);
            assert_eq!(child_core.back_stack.spill.capacity(), 0);
        }

        let center = tree.node_by_id(NodeId(300)).unwrap();
        let sib_core = FilteredSiblingsCore::new(center, true, &role_filter);
        if depth <= 2 {
            assert_eq!(sib_core.stack.spill.capacity(), 0);
        } else {
            assert!(!sib_core.stack.spill.is_empty());
        }
        let right_rev: Vec<NodeId> = right.iter().copied().rev().collect();
        let left_rev: Vec<NodeId> = left.iter().copied().rev().collect();
        assert_eq!(
            collect_ids(center.following_filtered_siblings(role_filter)),
            right
        );
        assert_eq!(
            collect_ids(center.following_filtered_siblings(role_filter).rev()),
            right_rev
        );
        assert_eq!(
            collect_ids(center.preceding_filtered_siblings(role_filter)),
            left_rev
        );
        assert_eq!(
            collect_ids(center.preceding_filtered_siblings(role_filter).rev()),
            left
        );
    }
}

fn build_interleave_tree(
    ids: &[NodeId],
    before: Option<NodeId>,
    after: Option<NodeId>,
) -> A11yTree {
    let n = ids.len();
    let mut nodes = vec![
        (NodeId(50), make_node(Role::Group, [NodeId(51)])),
        (NodeId(51), Node::new(Role::Button)),
        (NodeId(60), Node::new(Role::GenericContainer)),
    ];
    for &id in ids {
        nodes.push((id, Node::new(Role::Button)));
    }
    if let Some(anchor) = before {
        nodes.push((anchor, Node::new(Role::Button)));
        let mut w3 = vec![anchor];
        w3.extend_from_slice(&ids[..1usize.min(n)]);
        let mut w2 = vec![NodeId(13)];
        w2.extend_from_slice(&ids[1usize.min(n)..2usize.min(n)]);
        let mut w1 = vec![NodeId(12)];
        w1.extend_from_slice(&ids[2usize.min(n)..3usize.min(n)]);
        let mut w0 = vec![NodeId(11), NodeId(60)];
        w0.extend_from_slice(&ids[3usize.min(n)..]);
        nodes.extend([
            (NodeId(13), make_node(Role::GenericContainer, w3)),
            (NodeId(12), make_node(Role::GenericContainer, w2)),
            (NodeId(11), make_node(Role::GenericContainer, w1)),
            (NodeId(10), make_node(Role::GenericContainer, w0)),
            (NodeId(0), make_node(Role::Window, [NodeId(10), NodeId(50)])),
        ]);
    } else if let Some(anchor) = after {
        nodes.push((anchor, Node::new(Role::Button)));
        let mut w3 = ids[n.saturating_sub(1)..].to_vec();
        w3.push(anchor);
        let mut w2 = ids[n.saturating_sub(2)..n.saturating_sub(1)].to_vec();
        w2.push(NodeId(13));
        let mut w1 = ids[n.saturating_sub(3)..n.saturating_sub(2)].to_vec();
        w1.push(NodeId(12));
        let mut w0 = ids[..n.saturating_sub(3)].to_vec();
        w0.extend([NodeId(60), NodeId(11)]);
        nodes.extend([
            (NodeId(13), make_node(Role::GenericContainer, w3)),
            (NodeId(12), make_node(Role::GenericContainer, w2)),
            (NodeId(11), make_node(Role::GenericContainer, w1)),
            (NodeId(10), make_node(Role::GenericContainer, w0)),
            (NodeId(0), make_node(Role::Window, [NodeId(50), NodeId(10)])),
        ]);
    } else {
        let a = n / 3;
        let b = (2 * n) / 3;
        let w2 = ids[..a].to_vec();
        let mut w1 = vec![NodeId(12)];
        w1.extend_from_slice(&ids[a..b]);
        let mut w0 = vec![NodeId(11), NodeId(60)];
        w0.extend_from_slice(&ids[b..]);
        nodes.extend([
            (NodeId(12), make_node(Role::GenericContainer, w2)),
            (NodeId(11), make_node(Role::GenericContainer, w1)),
            (NodeId(10), make_node(Role::GenericContainer, w0)),
            (NodeId(0), make_node(Role::Window, [NodeId(10), NodeId(50)])),
        ]);
    }
    build_tree(nodes)
}

#[test]
fn all_interleaved_schedules_for_zero_through_seven_items() {
    for n in 0usize..=7usize {
        let ids: Vec<NodeId> = (0..n)
            .map(|i| NodeId(100 + u64::try_from(i).unwrap()))
            .collect();
        let rev_ids: Vec<NodeId> = ids.iter().copied().rev().collect();
        let child_tree = build_interleave_tree(&ids, None, None);
        let fwd_tree = build_interleave_tree(&ids, Some(NodeId(90)), None);
        let prev_tree = build_interleave_tree(&ids, None, Some(NodeId(91)));
        let fwd_anchor = fwd_tree.node_by_id(NodeId(90)).unwrap();
        let prev_anchor = prev_tree.node_by_id(NodeId(91)).unwrap();

        for mask in 0u32..(1u32 << n) {
            let want = expected_schedule(&ids, mask);
            let want_prev = expected_schedule(&rev_ids, mask);
            assert_eq!(
                drain_schedule(child_tree.root().filtered_children(role_filter), n, mask),
                want
            );
            assert_eq!(
                drain_schedule(
                    fwd_anchor.following_filtered_siblings(role_filter),
                    n,
                    mask
                ),
                want
            );
            assert_eq!(
                drain_schedule(
                    prev_anchor.preceding_filtered_siblings(role_filter),
                    n,
                    mask
                ),
                want_prev
            );
        }
    }
}

#[test]
fn dag_shared_child_and_duplicate_edges_are_rejected() {
    let tree = build_tree(vec![
        (
            NodeId(0),
            make_node(
                Role::Window,
                [NodeId(99), NodeId(1), NodeId(1), NodeId(2), NodeId(0)],
            ),
        ),
        (
            NodeId(1),
            make_node(Role::GenericContainer, [NodeId(10), NodeId(20)]),
        ),
        (
            NodeId(2),
            make_node(Role::GenericContainer, [NodeId(20), NodeId(30)]),
        ),
        (NodeId(10), Node::new(Role::Button)),
        (NodeId(20), Node::new(Role::Button)),
        (NodeId(30), Node::new(Role::Button)),
    ]);
    assert_eq!(
        tree.node_by_id(NodeId(20)).unwrap().parent_id(),
        Some(NodeId(2))
    );
    let expected = [NodeId(10), NodeId(20), NodeId(30)];
    for mask in 0u32..8u32 {
        assert_eq!(
            drain_schedule(tree.root().filtered_children(role_filter), 3, mask),
            expected_schedule(&expected, mask)
        );
    }
    let first_wrap = tree.node_by_id(NodeId(1)).unwrap();
    let second_wrap = tree.node_by_id(NodeId(2)).unwrap();
    assert_eq!(collect_ids(first_wrap.filtered_children(role_filter)), [NodeId(10)]);
    assert_eq!(
        collect_ids(first_wrap.filtered_children(role_filter).rev()),
        [NodeId(10)]
    );
    assert_eq!(
        collect_ids(second_wrap.filtered_children(role_filter)),
        [NodeId(20), NodeId(30)]
    );
    let n10 = tree.node_by_id(NodeId(10)).unwrap();
    let n30 = tree.node_by_id(NodeId(30)).unwrap();
    assert_eq!(
        collect_ids(n10.following_filtered_siblings(role_filter)),
        [NodeId(20), NodeId(30)]
    );
    assert_eq!(
        collect_ids(n30.preceding_filtered_siblings(role_filter)),
        [NodeId(20), NodeId(10)]
    );
}

fn delta_view<'a>(
    live: &'a A11yTree,
    overrides: &'a FxHashMap<NodeId, Option<NodeEntry>>,
    parent_overrides: &'a FxHashMap<NodeId, Option<(NodeId, usize)>>,
) -> TreeView<'a> {
    TreeView::Delta {
        live,
        overrides,
        parent_overrides,
        root_id: NodeId(0),
        focus_id: NodeId(0),
        is_host_focused: false,
    }
}

#[test]
fn detached_and_stale_parent_indices_stop_safely() {
    let tree = build_tree(vec![
        (NodeId(0), make_node(Role::Window, [NodeId(1), NodeId(4)])),
        (
            NodeId(1),
            make_node(Role::GenericContainer, [NodeId(2), NodeId(3)]),
        ),
        (NodeId(2), Node::new(Role::Button)),
        (NodeId(3), Node::new(Role::Button)),
        (NodeId(4), Node::new(Role::Button)),
        (NodeId(7), make_node(Role::GenericContainer, [NodeId(8)])),
        (NodeId(8), Node::new(Role::Button)),
    ]);
    let detached = tree.node_by_id(NodeId(7)).unwrap();
    assert!(collect_ids(detached.following_filtered_siblings(role_filter)).is_empty());
    assert!(collect_ids(detached.preceding_filtered_siblings(role_filter)).is_empty());
    assert!(collect_ids(detached.filtered_children(role_filter)).is_empty());

    let overrides: FxHashMap<NodeId, Option<NodeEntry>> = FxHashMap::default();
    let bad_parents = [
        Some((NodeId(1), 99usize)),
        Some((NodeId(1), 1usize)),
        Some((NodeId(999), 0usize)),
        None,
    ];
    for bad_parent in bad_parents {
        let mut po = FxHashMap::default();
        po.insert(NodeId(2), bad_parent);
        let view = delta_view(&tree, &overrides, &po);
        let start = view.node_by_id(NodeId(2)).unwrap();
        assert!(collect_ids(start.following_filtered_siblings(role_filter)).is_empty());
        assert!(collect_ids(start.preceding_filtered_siblings(role_filter)).is_empty());
    }

    let mut po_ancestor = FxHashMap::default();
    po_ancestor.insert(NodeId(1), Some((NodeId(0), 99usize)));
    let view_anc = delta_view(&tree, &overrides, &po_ancestor);
    let n2 = view_anc.node_by_id(NodeId(2)).unwrap();
    let n3 = view_anc.node_by_id(NodeId(3)).unwrap();
    assert_eq!(
        collect_ids(n2.following_filtered_siblings(role_filter)),
        [NodeId(3)]
    );
    assert_eq!(
        collect_ids(n3.preceding_filtered_siblings(role_filter)),
        [NodeId(2)]
    );

    let mut po_child = FxHashMap::default();
    po_child.insert(NodeId(3), Some((NodeId(0), 0usize)));
    let view_child = delta_view(&tree, &overrides, &po_child);
    let root = view_child.node_by_id(NodeId(0)).unwrap();
    let n2c = view_child.node_by_id(NodeId(2)).unwrap();
    assert_eq!(
        collect_ids(n2c.following_filtered_siblings(role_filter)),
        [NodeId(4)]
    );
    assert_eq!(
        collect_ids(root.filtered_children(role_filter)),
        [NodeId(2), NodeId(4)]
    );
    assert_eq!(
        collect_ids(root.filtered_children(role_filter).rev()),
        [NodeId(4), NodeId(2)]
    );
}

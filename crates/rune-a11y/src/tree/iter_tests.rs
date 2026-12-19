//! Double-ended and interleaved iteration tests for [`super::FilteredSiblings`].

#![forbid(unsafe_code)]

use crate::filter::FilterResult;
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::Role;
use crate::tree::{A11yTree, NodeRef};

fn build_tree() -> A11yTree {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);

    let mut wrapper = Node::new(Role::GenericContainer);
    wrapper.set_children([NodeId(30), NodeId(31), NodeId(32)]);

    let mut hidden_sub = Node::new(Role::Group);
    hidden_sub.set_children([NodeId(40)]);

    let mut b1 = Node::new(Role::Button);
    b1.set_author_id("skip");

    A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), Node::new(Role::Button)),
                (NodeId(2), b1),
                (NodeId(3), wrapper),
                (NodeId(30), Node::new(Role::Button)),
                (NodeId(31), Node::new(Role::Button)),
                (NodeId(32), Node::new(Role::Button)),
                (NodeId(4), hidden_sub),
                (NodeId(40), Node::new(Role::Button)),
                (NodeId(5), Node::new(Role::Button)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    )
}

fn sibling_filter(node: &NodeRef<'_>) -> FilterResult {
    match node.role() {
        Role::GenericContainer => FilterResult::ExcludeNode,
        Role::Group => FilterResult::ExcludeSubtree,
        _ if node.author_id() == Some("skip") => FilterResult::ExcludeNode,
        _ => FilterResult::Include,
    }
}

#[test]
fn following_and_preceding_siblings_interleave_next_and_next_back() {
    let tree = build_tree();
    let first = tree.node_by_id(NodeId(1)).unwrap();

    let forward: Vec<NodeId> = first
        .following_filtered_siblings(sibling_filter)
        .map(|n| n.id())
        .collect();
    assert_eq!(forward, [NodeId(30), NodeId(31), NodeId(32), NodeId(5)]);

    let reverse: Vec<NodeId> = first
        .following_filtered_siblings(sibling_filter)
        .rev()
        .map(|n| n.id())
        .collect();
    assert_eq!(reverse, [NodeId(5), NodeId(32), NodeId(31), NodeId(30)]);

    let mut it = first.following_filtered_siblings(sibling_filter);
    assert_eq!(it.next().map(|n| n.id()), Some(NodeId(30)));
    assert_eq!(it.next_back().map(|n| n.id()), Some(NodeId(5)));
    assert_eq!(it.next().map(|n| n.id()), Some(NodeId(31)));
    assert_eq!(it.next_back().map(|n| n.id()), Some(NodeId(32)));
    assert_eq!(it.next().map(|n| n.id()), None);
    assert_eq!(it.next_back().map(|n| n.id()), None);

    let last = tree.node_by_id(NodeId(5)).unwrap();
    let mut prev = last.preceding_filtered_siblings(sibling_filter);
    assert_eq!(prev.next_back().map(|n| n.id()), Some(NodeId(1)));
    assert_eq!(prev.next().map(|n| n.id()), Some(NodeId(32)));
    assert_eq!(prev.next().map(|n| n.id()), Some(NodeId(31)));
    assert_eq!(prev.next_back().map(|n| n.id()), Some(NodeId(30)));
    assert_eq!(prev.next().map(|n| n.id()), None);
    assert_eq!(prev.next_back().map(|n| n.id()), None);
}

#[test]
fn boundary_siblings_are_empty_in_both_directions() {
    let tree = build_tree();
    let last = tree.node_by_id(NodeId(5)).unwrap();
    let mut following = last.following_filtered_siblings(sibling_filter);
    assert_eq!(following.next_back().map(|n| n.id()), None);
    assert_eq!(following.next().map(|n| n.id()), None);

    let first = tree.node_by_id(NodeId(1)).unwrap();
    let mut preceding = first.preceding_filtered_siblings(sibling_filter);
    assert_eq!(preceding.next_back().map(|n| n.id()), None);
    assert_eq!(preceding.next().map(|n| n.id()), None);
}

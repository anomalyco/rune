use crate::geometry::{Point, Rect};
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Role, TextDirection, TextSelection};
use crate::tree::{A11yTree, TreeView};

use super::{InnerPosition, WeakPosition};

fn mk_tree(nodes: Vec<(NodeId, Node)>) -> A11yTree {
    A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        true,
    )
}

fn text_run(value: &str) -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_value(value);
    run.set_character_lengths(
        value
            .chars()
            .map(|c| c.len_utf8() as u8)
            .collect::<Vec<_>>(),
    );
    run
}

#[test]
fn empty_document_supports_text_ranges_without_leaking_siblings() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(2), NodeId(3), NodeId(4)]);
    let mut doc = Node::new(Role::Document);
    doc.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
    doc.set_text_direction(TextDirection::LeftToRight);
    let mut sib = Node::new(Role::Label);
    sib.set_children([NodeId(5)]);
    let tree = mk_tree(vec![
        (NodeId(0), root),
        (NodeId(1), doc),
        (NodeId(2), Node::new(Role::TextInput)),
        (NodeId(3), Node::new(Role::Label)),
        (NodeId(4), sib),
        (NodeId(5), text_run("out")),
    ]);
    let d = tree.node_by_id(NodeId(1)).unwrap();
    assert!(d.supports_text_ranges());
    assert!(!tree.node_by_id(NodeId(2)).unwrap().supports_text_ranges());
    assert!(!tree.node_by_id(NodeId(3)).unwrap().supports_text_ranges());
    let r = d.document_range();
    assert!(r.is_degenerate() && r.text().is_empty() && r.bounding_boxes().is_empty());
    assert!(d.document_start().is_document_start() && d.document_start().is_document_end());
    assert_eq!(
        d.document_start().forward_to_character_start(),
        d.document_end()
    );
    assert_eq!(
        d.document_start().backward_to_character_start(),
        d.document_start()
    );
    assert_eq!(
        d.text_position_at_point(Point::new(50.0, 10.0)),
        d.document_end()
    );
    assert!(
        d.line_range_from_index(0).unwrap().is_degenerate() && d.line_range_from_index(1).is_none()
    );
    let weak = r.downgrade();
    assert!(weak.upgrade(&tree).is_some());
    let mut root2 = Node::new(Role::Window);
    root2.set_children([NodeId(1)]);
    let mut doc2 = Node::new(Role::Document);
    doc2.set_children([NodeId(6)]);
    let populated = mk_tree(vec![
        (NodeId(0), root2),
        (NodeId(1), doc2),
        (NodeId(6), text_run("hi")),
    ]);
    assert!(weak.upgrade(&populated).is_none());
}

#[test]
fn empty_document_anchor_round_trips_through_clamped_upgrade_and_text_selection() {
    let anchor = WeakPosition {
        node: NodeId(1),
        character_index: 0,
    };
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut doc = Node::new(Role::Document);
    doc.set_text_direction(TextDirection::LeftToRight);
    doc.set_text_selection(TextSelection {
        anchor,
        focus: anchor,
    });
    let tree = mk_tree(vec![(NodeId(0), root), (NodeId(1), doc)]);

    let view = TreeView::Live(&tree);
    let upgraded = InnerPosition::clamped_upgrade(view, NodeId(1), anchor)
        .expect("empty document anchor at index 0 must upgrade");
    assert_eq!(
        (upgraded.node.id(), upgraded.character_index),
        (NodeId(1), 0)
    );
    assert!(
        InnerPosition::clamped_upgrade(
            view,
            NodeId(1),
            WeakPosition {
                node: NodeId(1),
                character_index: 1
            }
        )
        .is_none(),
        "non-zero index on empty document anchor must be rejected like upgrade()",
    );
    assert!(InnerPosition::clamped_upgrade(view, NodeId(0), anchor).is_none());

    let d = tree.node_by_id(NodeId(1)).unwrap();
    let sel = d
        .text_selection()
        .expect("empty document selection must round-trip");
    assert!(sel.is_degenerate());
    assert!(sel.text().is_empty());
    assert_eq!(
        (sel.start(), sel.end()),
        (d.document_start(), d.document_end())
    );
    assert_eq!(d.text_selection_anchor(), Some(d.document_start()));
    assert_eq!(d.text_selection_focus(), Some(d.document_end()));

    // Once a TextRun is inserted, the empty-document root anchor is invalidated.
    let mut root2 = Node::new(Role::Window);
    root2.set_children([NodeId(1)]);
    let mut doc2 = Node::new(Role::Document);
    doc2.set_children([NodeId(2)]);
    doc2.set_text_selection(TextSelection {
        anchor,
        focus: anchor,
    });
    let populated = mk_tree(vec![
        (NodeId(0), root2),
        (NodeId(1), doc2),
        (NodeId(2), text_run("hi")),
    ]);
    assert!(
        InnerPosition::clamped_upgrade(TreeView::Live(&populated), NodeId(1), anchor).is_none()
    );
    assert!(
        populated
            .node_by_id(NodeId(1))
            .unwrap()
            .text_selection()
            .is_none()
    );
}

#[test]
fn empty_root_web_area_supports_text_ranges_and_anchor_upgrade() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let web = Node::new(Role::RootWebArea);
    let tree = mk_tree(vec![(NodeId(0), root), (NodeId(1), web)]);
    let node = tree.node_by_id(NodeId(1)).unwrap();
    assert!(node.supports_text_ranges());
    let r = node.document_range();
    assert!(r.is_degenerate() && r.text().is_empty());
    let weak = r.downgrade();
    assert!(weak.upgrade(&tree).is_some());

    let mut root2 = Node::new(Role::Window);
    root2.set_children([NodeId(1)]);
    let mut web2 = Node::new(Role::RootWebArea);
    web2.set_children([NodeId(2)]);
    let populated = mk_tree(vec![
        (NodeId(0), root2),
        (NodeId(1), web2),
        (NodeId(2), text_run("hi")),
    ]);
    assert!(weak.upgrade(&populated).is_none());
}

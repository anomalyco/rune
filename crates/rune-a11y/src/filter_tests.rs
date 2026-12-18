use crate::filter::{FilterResult, common_filter, is_clipped_by_scroll_parent};
use crate::{
    A11yTree, Affine, Node, NodeId, Point, Rect, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

fn make_tree(root: NodeId, nodes: Vec<(NodeId, Node)>) -> A11yTree {
    A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(root)),
            tree_id: TreeId::ROOT,
            focus: root,
            kind: UpdateKind::Full,
        },
        false,
    )
}

fn bounded(role: Role, y0: f64, y1: f64) -> Node {
    let mut n = Node::new(role);
    n.set_bounds(Rect::new(0.0, y0, 100.0, y1));
    n
}

fn five_rows(base: u64, role: Role) -> (Vec<NodeId>, Vec<(NodeId, Node)>) {
    let ids: Vec<NodeId> = (0..5).map(|i| NodeId(base + i)).collect();
    let ys = [
        (-40.0, -20.0),
        (-20.0, 0.0),
        (0.0, 20.0),
        (20.0, 40.0),
        (40.0, 60.0),
    ];
    let nodes = ids
        .iter()
        .zip(ys)
        .map(|(&id, (y0, y1))| (id, bounded(role, y0, y1)))
        .collect();
    (ids, nodes)
}

#[test]
fn common_filter_keeps_distant_clipped_rows_only_inside_document_subtrees() {
    let mut nodes = Vec::new();

    // 1. Direct clipping Role::Document keeps all five rows.
    let (doc_ids, doc_rows) = five_rows(10, Role::Paragraph);
    let mut doc = bounded(Role::Document, 0.0, 20.0);
    doc.set_clips_children();
    doc.set_children(doc_ids.clone());
    nodes.push((NodeId(1), doc));
    nodes.extend(doc_rows);

    // 2. Role::Document wrapping a clipping Role::ScrollView keeps all five rows.
    let (nested_ids, nested_rows) = five_rows(20, Role::Paragraph);
    let mut nested_scroll = bounded(Role::ScrollView, 0.0, 20.0);
    nested_scroll.set_clips_children();
    nested_scroll.set_children(nested_ids.clone());
    let mut outer_doc = bounded(Role::Document, 0.0, 20.0);
    outer_doc.set_children([NodeId(3)]);
    nodes.push((NodeId(2), outer_doc));
    nodes.push((NodeId(3), nested_scroll));
    nodes.extend(nested_rows);

    // 3. Clipping Role::RootWebArea keeps all five rows.
    let (web_ids, web_rows) = five_rows(30, Role::Paragraph);
    let mut web = bounded(Role::RootWebArea, 0.0, 20.0);
    web.set_clips_children();
    web.set_children(web_ids.clone());
    nodes.push((NodeId(4), web));
    nodes.extend(web_rows);

    // 4. Role::Document -> Role::Terminal -> clipping ScrollView keeps the 1-item buffer.
    let (term_ids, term_rows) = five_rows(40, Role::Paragraph);
    let mut term_scroll = bounded(Role::ScrollView, 0.0, 20.0);
    term_scroll.set_clips_children();
    term_scroll.set_children(term_ids.clone());
    let mut term = bounded(Role::Terminal, 0.0, 20.0);
    term.set_children([NodeId(7)]);
    let mut term_doc = bounded(Role::Document, 0.0, 20.0);
    term_doc.set_children([NodeId(6)]);
    nodes.push((NodeId(5), term_doc));
    nodes.push((NodeId(6), term));
    nodes.push((NodeId(7), term_scroll));
    nodes.extend(term_rows);

    // 5. Plain clipping ScrollView containing Role::Document cards keeps the 1-item buffer.
    let (card_ids, card_rows) = five_rows(50, Role::Document);
    let mut plain_scroll = bounded(Role::ScrollView, 0.0, 20.0);
    plain_scroll.set_clips_children();
    plain_scroll.set_children(card_ids.clone());
    nodes.push((NodeId(8), plain_scroll));
    nodes.extend(card_rows);

    // 6. Hidden rows and rows inside hidden wrappers stay excluded inside Role::Document.
    let mut hidden_row = bounded(Role::Paragraph, -80.0, -60.0);
    hidden_row.set_hidden();
    let mut hidden_wrap = Node::new(Role::GenericContainer);
    hidden_wrap.set_hidden();
    hidden_wrap.set_children([NodeId(62)]);
    let hidden_child = bounded(Role::Paragraph, 80.0, 100.0);
    let mut wrap_vis = Node::new(Role::GenericContainer);
    wrap_vis.set_children([NodeId(63)]);
    let wrapped_offscreen = bounded(Role::Paragraph, 120.0, 140.0);
    let mut doc_hidden = bounded(Role::Document, 0.0, 20.0);
    doc_hidden.set_clips_children();
    doc_hidden.set_children([NodeId(60), NodeId(61), NodeId(64)]);
    nodes.extend([
        (NodeId(9), doc_hidden),
        (NodeId(60), hidden_row),
        (NodeId(61), hidden_wrap),
        (NodeId(62), hidden_child),
        (NodeId(63), wrapped_offscreen),
        (NodeId(64), wrap_vis),
    ]);

    let mut root = Node::new(Role::Window);
    root.set_children([
        NodeId(1),
        NodeId(2),
        NodeId(4),
        NodeId(5),
        NodeId(8),
        NodeId(9),
    ]);
    nodes.push((NodeId(0), root));

    let tree = make_tree(NodeId(0), nodes);
    for id in doc_ids.iter().chain(&nested_ids).chain(&web_ids) {
        assert_eq!(
            common_filter(&tree.node_by_id(*id).unwrap()),
            FilterResult::Include,
            "{id:?}"
        );
    }
    // `is_clipped_by_scroll_parent` itself remains unchanged (used directly by Android).
    assert!(is_clipped_by_scroll_parent(
        &tree.node_by_id(NodeId(10)).unwrap(),
        &|_| FilterResult::Include
    ));
    assert!(is_clipped_by_scroll_parent(
        &tree.node_by_id(NodeId(14)).unwrap(),
        &|_| FilterResult::Include
    ));

    let expected_buf = [
        FilterResult::ExcludeSubtree,
        FilterResult::Include,
        FilterResult::Include,
        FilterResult::Include,
        FilterResult::ExcludeSubtree,
    ];
    for (&id, want) in term_ids.iter().zip(expected_buf) {
        assert_eq!(
            common_filter(&tree.node_by_id(id).unwrap()),
            want,
            "term {id:?}"
        );
    }
    for (&id, want) in card_ids.iter().zip(expected_buf) {
        assert_eq!(
            common_filter(&tree.node_by_id(id).unwrap()),
            want,
            "card {id:?}"
        );
    }
    assert_eq!(
        common_filter(&tree.node_by_id(NodeId(60)).unwrap()),
        FilterResult::ExcludeSubtree
    );
    assert_eq!(
        common_filter(&tree.node_by_id(NodeId(62)).unwrap()),
        FilterResult::ExcludeSubtree
    );
    assert_eq!(
        common_filter(&tree.node_by_id(NodeId(63)).unwrap()),
        FilterResult::Include
    );
}

#[test]
fn hit_test_ignores_clipped_offscreen_document_rows_overlapping_earlier_sibling() {
    let mut root = bounded(Role::Window, 0.0, 200.0);
    root.set_children([NodeId(1), NodeId(2)]);
    let header = bounded(Role::Button, 0.0, 40.0);

    // Viewport is y=40..100 in window space; scrolled by -200, local viewport is y=240..300.
    // Row 0 sits at local y=200..220 (window y=0..20), overlapping `header` while clipped out.
    let mut doc = bounded(Role::Document, 240.0, 300.0);
    doc.set_clips_children();
    doc.set_transform(Affine::translate((0.0, -200.0)));
    doc.set_children([NodeId(3), NodeId(4)]);
    let row_clipped = bounded(Role::Button, 200.0, 220.0);
    let row_visible = bounded(Role::Button, 240.0, 260.0);

    let tree = make_tree(
        NodeId(0),
        vec![
            (NodeId(0), root),
            (NodeId(1), header),
            (NodeId(2), doc),
            (NodeId(3), row_clipped),
            (NodeId(4), row_visible),
        ],
    );
    assert_eq!(
        common_filter(&tree.node_by_id(NodeId(3)).unwrap()),
        FilterResult::Include
    );
    assert_eq!(
        tree.root()
            .node_at_point(Point::new(10.0, 10.0), &common_filter)
            .map(|n| n.id()),
        Some(NodeId(1)),
    );
    assert_eq!(
        tree.root()
            .node_at_point(Point::new(10.0, 50.0), &common_filter)
            .map(|n| n.id()),
        Some(NodeId(4)),
    );
}

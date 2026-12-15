use crate::filter::{FilterResult, common_filter, common_filter_with_root_exception};
use crate::geometry::{Affine, Point, Rect};
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Action, Role};
use crate::tree::{A11yTree, BridgeChangeHandler, ChangeFlags, NodeRef};

#[derive(Default)]
struct Log {
    added: Vec<NodeId>,
    updated: Vec<(NodeId, ChangeFlags)>,
    removed: Vec<NodeId>,
    focus_moves: Vec<(Option<NodeId>, Option<NodeId>)>,
}

impl BridgeChangeHandler for Log {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.added.push(node.id());
    }
    fn node_updated(&mut self, _old: &NodeRef<'_>, new: &NodeRef<'_>, flags: ChangeFlags) {
        self.updated.push((new.id(), flags));
    }
    fn focus_moved(&mut self, old: Option<&NodeRef<'_>>, new: Option<&NodeRef<'_>>) {
        self.focus_moves
            .push((old.map(NodeRef::id), new.map(NodeRef::id)));
    }
    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.removed.push(node.id());
    }
}

fn full_update(root: NodeId, focus: NodeId, nodes: Vec<(NodeId, Node)>) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus,
        kind: UpdateKind::Full,
    }
}

#[test]
fn node_inline_size_stays_within_128_bytes() {
    #[cfg(target_pointer_width = "64")]
    assert!(core::mem::size_of::<Node>() <= 128);
}

#[test]
fn focus_only_and_incremental_updates_preserve_exact_old_and_new_views() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(2)]);
    let mut b1 = Node::new(Role::Button);
    b1.set_label("Save");
    b1.set_bounds(Rect::new(0.0, 0.0, 80.0, 30.0));
    b1.add_action(Action::Focus);
    let mut b2 = Node::new(Role::Button);
    b2.set_label("Cancel");
    b2.set_bounds(Rect::new(90.0, 0.0, 170.0, 30.0));
    b2.add_action(Action::Focus);

    let mut tree = A11yTree::new(
        full_update(NodeId(0), NodeId(1), vec![(NodeId(0), root), (NodeId(1), b1), (NodeId(2), b2)]),
        true,
    );
    assert_eq!(tree.focus().map(|n| n.id()), Some(NodeId(1)));

    // O(1) FocusOnly update
    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: Vec::new(),
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
            kind: UpdateKind::FocusOnly,
        },
        &mut log,
    );
    assert!(log.added.is_empty() && log.updated.is_empty() && log.removed.is_empty());
    assert_eq!(log.focus_moves, vec![(Some(NodeId(1)), Some(NodeId(2)))]);
    assert_eq!(tree.focus().map(|n| n.id()), Some(NodeId(2)));

    // Incremental label update + subtree removal
    struct LabelCheck(Option<String>, Option<String>);
    impl BridgeChangeHandler for LabelCheck {
        fn node_added(&mut self, _: &NodeRef<'_>) {}
        fn node_updated(&mut self, old: &NodeRef<'_>, new: &NodeRef<'_>, flags: ChangeFlags) {
            if new.id() == NodeId(2) {
                assert!(flags.contains(ChangeFlags::TEXT_OR_VALUE));
                self.0 = old.label();
                self.1 = new.label();
            }
        }
        fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
        fn node_removed(&mut self, _: &NodeRef<'_>) {}
    }

    let mut root2 = Node::new(Role::Window);
    root2.set_children([NodeId(2)]);
    let mut b2_new = Node::new(Role::Button);
    b2_new.set_label("Close");
    b2_new.set_bounds(Rect::new(90.0, 0.0, 170.0, 30.0));
    let mut check = LabelCheck(None, None);
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(0), root2), (NodeId(2), b2_new)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
            kind: UpdateKind::Incremental,
        },
        &mut check,
    );
    assert_eq!(check.0.as_deref(), Some("Cancel"));
    assert_eq!(check.1.as_deref(), Some("Close"));
    assert!(tree.node_by_id(NodeId(1)).is_none(), "detached child must be pruned");
}

#[test]
fn scrolled_only_reports_bounds_and_scroll_flags_and_hit_tests_through_transform() {
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
    root.set_children([NodeId(1)]);
    let mut scroller = Node::new(Role::ScrollView);
    scroller.set_clips_children();
    scroller.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
    scroller.set_transform(Affine::translate((0.0, -40.0)));
    scroller.set_scroll_y(40.0);
    scroller.set_children([NodeId(2)]);
    let mut item = Node::new(Role::Button);
    item.set_bounds(Rect::new(10.0, 50.0, 110.0, 80.0));

    let mut tree = A11yTree::new(
        full_update(
            NodeId(0),
            NodeId(0),
            vec![(NodeId(0), root), (NodeId(1), scroller.clone()), (NodeId(2), item)],
        ),
        true,
    );
    assert_eq!(
        tree.root().node_at_point(Point::new(20.0, 20.0), &common_filter).map(|n| n.id()),
        Some(NodeId(2)),
    );

    scroller.set_transform(Affine::translate((0.0, -60.0)));
    scroller.set_scroll_y(60.0);
    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), scroller)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::ScrolledOnly,
        },
        &mut log,
    );
    assert_eq!(log.updated.len(), 1);
    assert!(log.updated[0].1.contains(ChangeFlags::BOUNDS_OR_TRANSFORM));
    assert!(log.updated[0].1.contains(ChangeFlags::NUMERIC_OR_SCROLL));
}

#[test]
fn common_filter_keeps_one_offscreen_scroll_buffer_and_root_exception() {
    let mut root = Node::new(Role::GenericContainer);
    root.set_children([NodeId(1)]);
    let mut scroll = Node::new(Role::ScrollView);
    scroll.set_clips_children();
    scroll.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
    scroll.set_children([NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6)]);
    let mk = |y0: f64, y1: f64| {
        let mut n = Node::new(Role::Button);
        n.set_bounds(Rect::new(0.0, y0, 100.0, y1));
        n
    };
    let tree = A11yTree::new(
        full_update(
            NodeId(0),
            NodeId(0),
            vec![
                (NodeId(0), root),
                (NodeId(1), scroll),
                (NodeId(2), mk(-40.0, -20.0)),
                (NodeId(3), mk(-20.0, 0.0)),
                (NodeId(4), mk(0.0, 20.0)),
                (NodeId(5), mk(20.0, 40.0)),
                (NodeId(6), mk(40.0, 60.0)),
            ],
        ),
        false,
    );
    assert_eq!(common_filter(&tree.node_by_id(NodeId(0)).unwrap()), FilterResult::ExcludeNode);
    assert_eq!(
        common_filter_with_root_exception(&tree.node_by_id(NodeId(0)).unwrap()),
        FilterResult::Include
    );
    assert_eq!(common_filter(&tree.node_by_id(NodeId(2)).unwrap()), FilterResult::ExcludeSubtree);
    assert_eq!(common_filter(&tree.node_by_id(NodeId(3)).unwrap()), FilterResult::Include);
    assert_eq!(common_filter(&tree.node_by_id(NodeId(4)).unwrap()), FilterResult::Include);
    assert_eq!(common_filter(&tree.node_by_id(NodeId(5)).unwrap()), FilterResult::Include);
    assert_eq!(common_filter(&tree.node_by_id(NodeId(6)).unwrap()), FilterResult::ExcludeSubtree);
}

#[cfg(feature = "accesskit-compat")]
#[test]
fn ak_compat_round_trips_nodes_and_action_requests() {
    use crate::ak_compat::{from_ak_action_request, to_ak_tree_update};
    use crate::{ActionData, CustomAction};

    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(2)]);
    let mut btn = Node::new(Role::Button);
    btn.set_label("Submit");
    btn.set_author_id("submit");
    btn.add_action(Action::Click);
    btn.add_action(Action::CustomAction);
    btn.set_custom_actions([CustomAction { id: 7, description: "Pin".into() }]);

    let ak_update = to_ak_tree_update(full_update(
        NodeId(1),
        NodeId(2),
        vec![(NodeId(1), root), (NodeId(2), btn)],
    ));
    assert_eq!(ak_update.nodes.len(), 2);
    assert_eq!(ak_update.nodes[1].1.label(), Some("Submit"));
    assert_eq!(ak_update.nodes[1].1.custom_actions().len(), 1);
    assert_eq!(ak_update.nodes[1].1.custom_actions()[0].id, 7);

    let req = from_ak_action_request(accesskit::ActionRequest {
        action: accesskit::Action::CustomAction,
        target_tree: accesskit::TreeId::ROOT,
        target_node: accesskit::NodeId(2),
        data: Some(accesskit::ActionData::CustomAction(7)),
    });
    assert_eq!(req.action, Action::CustomAction);
    assert_eq!(req.target_tree, TreeId::ROOT);
    assert_eq!(req.target_node, NodeId(2));
    assert_eq!(req.data, Some(ActionData::CustomAction(7)));
}
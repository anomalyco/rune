use std::cell::RefCell;
use std::ptr;
use std::rc::Rc;

use rune_objc::{Retained, Weak, sel};

use crate::{
    A11yTree, Action, ActionHandler, ActionRequest, Node, NodeId, Role, TreeId, TreeInfo,
    TreeUpdate, UpdateKind,
};

use super::super::context::{ActionHandlerWrapper, Context};
use super::PlatformNode;

struct RecordingActions(Rc<RefCell<Vec<ActionRequest>>>);

impl ActionHandler for RecordingActions {
    fn do_action(&mut self, request: ActionRequest) {
        self.0.borrow_mut().push(request);
    }
}

fn make_context(nodes: Vec<(NodeId, Node)>) -> (Rc<Context>, Rc<RefCell<Vec<ActionRequest>>>) {
    let actions = Rc::new(RefCell::new(Vec::new()));
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        true,
    );
    let ctx = Context::new(
        Weak::default(),
        tree,
        Rc::new(ActionHandlerWrapper::new(RecordingActions(Rc::clone(&actions)))),
    );
    (ctx, actions)
}

fn platform_node(ctx: &Rc<Context>, target: NodeId) -> Retained<PlatformNode> {
    let id = {
        let tree = ctx.read_tree();
        tree.node_by_id(target)
            .map(|n| n.id())
            .unwrap_or_else(|| panic!("missing node {target:?}"))
    };
    ctx.get_or_create_platform_node(id)
}

fn node_id_of(node: &PlatformNode, ctx: &Rc<Context>) -> NodeId {
    let tree = ctx.read_tree();
    tree.locate_node(node.ivars().node_id).unwrap().0
}

fn drain_actions(actions: &Rc<RefCell<Vec<ActionRequest>>>) -> Vec<(NodeId, Action)> {
    actions
        .borrow_mut()
        .drain(..)
        .map(|req| (req.target_node, req.action))
        .collect()
}

fn assert_disclosed_rows(ctx: &Rc<Context>, id: u64, expected: Option<&[u64]>) {
    let node = platform_node(ctx, NodeId(id));
    let raw = node.disclosed_rows();
    match expected {
        Some(ids) => {
            assert!(
                node.is_selector_allowed(sel!(accessibilityDisclosedRows)),
                "node {id} should allow accessibilityDisclosedRows"
            );
            let rows = raw.unwrap_or_else(|| panic!("node {id} missing AXDisclosedRows"));
            assert_eq!(
                rows.count(),
                ids.len(),
                "node {id} AXDisclosedRows count mismatch"
            );
            for (i, &want_id) in ids.iter().enumerate() {
                let actual = rows.object_at_index(i).expect("row index in bounds");
                let want = platform_node(ctx, NodeId(want_id));
                assert!(
                    ptr::eq(actual.as_ptr(), want.as_objc_ptr()),
                    "node {id} AXDisclosedRows[{i}] mismatch: expected NodeId({want_id}) ({want:p}), got {actual:p}"
                );
            }
        }
        None => {
            assert!(
                !node.is_selector_allowed(sel!(accessibilityDisclosedRows)),
                "node {id} must not allow accessibilityDisclosedRows"
            );
            assert!(raw.is_none(), "node {id} must return nil AXDisclosedRows");
        }
    }
}

fn assert_disclosed_by_row(ctx: &Rc<Context>, id: u64, expected: Option<u64>) {
    let node = platform_node(ctx, NodeId(id));
    let raw = node.disclosed_by_row();
    match expected {
        Some(parent) => {
            assert!(
                node.is_selector_allowed(sel!(accessibilityDisclosedByRow)),
                "node {id} should allow accessibilityDisclosedByRow"
            );
            let actual = node_id_of(
                &raw.unwrap_or_else(|| panic!("node {id} missing AXDisclosedByRow")),
                ctx,
            );
            assert_eq!(actual, NodeId(parent), "node {id} AXDisclosedByRow mismatch");
        }
        None => {
            assert!(
                !node.is_selector_allowed(sel!(accessibilityDisclosedByRow)),
                "node {id} must not allow accessibilityDisclosedByRow"
            );
            assert!(raw.is_none(), "node {id} must return nil AXDisclosedByRow");
        }
    }
}

#[test]
fn expandable_items_block_click_selection_while_plain_items_allow_it() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(10), NodeId(20), NodeId(30)]);

    let mut tree = Node::new(Role::Tree);
    tree.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6), NodeId(7)]);

    let mut branch_closed = Node::new(Role::TreeItem);
    branch_closed.set_expanded(false);
    branch_closed.set_selected(false);
    branch_closed.add_action(Action::Click);
    branch_closed.add_action(Action::Expand);

    let mut branch_open = Node::new(Role::TreeItem);
    branch_open.set_expanded(true);
    branch_open.set_selected(true);
    branch_open.add_action(Action::Click);
    branch_open.add_action(Action::Collapse);

    let mut leaf_plain = Node::new(Role::TreeItem);
    leaf_plain.set_selected(false);
    leaf_plain.add_action(Action::Click);

    let mut leaf_disabled = Node::new(Role::TreeItem);
    leaf_disabled.set_selected(false);
    leaf_disabled.set_disabled();
    leaf_disabled.add_action(Action::Click);

    let mut leaf_unclickable = Node::new(Role::TreeItem);
    leaf_unclickable.set_selected(false);

    let mut leaf_unselectable = Node::new(Role::TreeItem);
    leaf_unselectable.add_action(Action::Click);

    let mut listbox = Node::new(Role::ListBox);
    listbox.set_children(vec![NodeId(11), NodeId(12)]);
    let mut opt_plain = Node::new(Role::ListBoxOption);
    opt_plain.set_selected(false);
    opt_plain.add_action(Action::Click);
    let mut opt_expandable = Node::new(Role::ListBoxOption);
    opt_expandable.set_expanded(false);
    opt_expandable.set_selected(false);
    opt_expandable.add_action(Action::Click);
    opt_expandable.add_action(Action::Expand);

    let mut list = Node::new(Role::List);
    list.set_children(vec![NodeId(21), NodeId(22)]);
    let mut li_plain = Node::new(Role::ListItem);
    li_plain.set_selected(false);
    li_plain.add_action(Action::Click);
    let mut li_expandable = Node::new(Role::ListItem);
    li_expandable.set_expanded(true);
    li_expandable.set_selected(false);
    li_expandable.add_action(Action::Click);
    li_expandable.add_action(Action::Collapse);

    let mut tablist = Node::new(Role::TabList);
    tablist.set_children(vec![NodeId(31), NodeId(32)]);
    let mut tab_plain = Node::new(Role::Tab);
    tab_plain.set_selected(false);
    tab_plain.add_action(Action::Click);
    let mut tab_expandable = Node::new(Role::Tab);
    tab_expandable.set_expanded(false);
    tab_expandable.set_selected(false);
    tab_expandable.add_action(Action::Click);
    tab_expandable.add_action(Action::Expand);

    let (ctx, actions) = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), tree),
        (NodeId(2), branch_closed),
        (NodeId(3), branch_open),
        (NodeId(4), leaf_plain),
        (NodeId(5), leaf_disabled),
        (NodeId(6), leaf_unclickable),
        (NodeId(7), leaf_unselectable),
        (NodeId(10), listbox),
        (NodeId(11), opt_plain),
        (NodeId(12), opt_expandable),
        (NodeId(20), list),
        (NodeId(21), li_plain),
        (NodeId(22), li_expandable),
        (NodeId(30), tablist),
        (NodeId(31), tab_plain),
        (NodeId(32), tab_expandable),
    ]);

    for id in [2u64, 3, 5, 6, 7, 12, 22, 31, 32] {
        let node = platform_node(&ctx, NodeId(id));
        assert!(
            !node.is_selector_allowed(sel!(setAccessibilitySelected:)),
            "node {id} must not allow setAccessibilitySelected:"
        );
        assert!(
            !node.is_selector_allowed(sel!(accessibilityPerformPick)),
            "node {id} must not allow accessibilityPerformPick"
        );
        node.set_selected(true);
        node.set_selected(false);
        assert!(!node.pick(), "node {id} pick must return false");
    }
    assert!(drain_actions(&actions).is_empty());

    // Tabs remain excluded from AXSelected by `NodeWrapper::is_item_like`.
    for id in [31u64, 32] {
        let node = platform_node(&ctx, NodeId(id));
        assert!(!node.is_selector_allowed(sel!(isAccessibilitySelected)));
    }

    // Expandable tree rows still read AXSelected and accept explicit press/disclosure actions.
    let closed = platform_node(&ctx, NodeId(2));
    let open = platform_node(&ctx, NodeId(3));
    assert!(closed.is_selector_allowed(sel!(isAccessibilitySelected)));
    assert!(open.is_selector_allowed(sel!(isAccessibilitySelected)));
    assert!(!closed.is_selected());
    assert!(open.is_selected());
    assert!(closed.is_selector_allowed(sel!(accessibilityPerformPress)));
    assert!(closed.is_selector_allowed(sel!(setAccessibilityDisclosed:)));
    assert!(open.is_selector_allowed(sel!(setAccessibilityDisclosed:)));
    closed.set_disclosed(true);
    open.set_disclosed(false);
    assert!(closed.press());
    assert_eq!(
        drain_actions(&actions),
        vec![
            (NodeId(2), Action::Expand),
            (NodeId(3), Action::Collapse),
            (NodeId(2), Action::Click),
        ]
    );

    // Plain selectable, clickable non-tab items still dispatch Click on selection and pick.
    for id in [4u64, 11, 21] {
        let node = platform_node(&ctx, NodeId(id));
        assert!(node.is_selector_allowed(sel!(setAccessibilitySelected:)));
        assert!(node.is_selector_allowed(sel!(accessibilityPerformPick)));
        node.set_selected(false);
        node.set_selected(true);
        assert!(node.pick());
        assert_eq!(
            drain_actions(&actions),
            vec![(NodeId(id), Action::Click), (NodeId(id), Action::Click)],
            "node {id} should dispatch Click for setAccessibilitySelected: and pick"
        );
    }
}

fn tree_item(level: Option<usize>, expanded: Option<bool>) -> Node {
    let mut node = Node::new(Role::TreeItem);
    if let Some(level) = level {
        node.set_level(level);
    }
    if let Some(expanded) = expanded {
        node.set_expanded(expanded);
    }
    node
}

fn grid_row(level: Option<usize>, expanded: Option<bool>) -> Node {
    let mut node = Node::new(Role::Row);
    if let Some(level) = level {
        node.set_level(level);
    }
    if let Some(expanded) = expanded {
        node.set_expanded(expanded);
    }
    node
}

#[test]
fn flat_tree_exposes_disclosed_rows_and_disclosed_by_row() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(20), NodeId(21), NodeId(22)]);

    let mut tree = Node::new(Role::Tree);
    tree.set_children((2..=10).map(NodeId).collect::<Vec<_>>());

    let mut btn = Node::new(Role::Button);
    btn.set_expanded(true);

    let (ctx, _) = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), tree),
        (NodeId(2), tree_item(Some(0), Some(true))),
        (NodeId(3), tree_item(Some(1), None)),
        (NodeId(4), tree_item(Some(1), Some(false))),
        (NodeId(5), tree_item(Some(2), None)),
        (NodeId(6), tree_item(Some(1), Some(true))),
        (NodeId(7), tree_item(Some(2), None)),
        (NodeId(8), tree_item(Some(0), None)),
        (NodeId(9), tree_item(Some(1), None)),
        (NodeId(10), tree_item(Some(0), Some(true))),
        (NodeId(20), tree_item(Some(0), Some(true))),
        (NodeId(21), tree_item(Some(1), None)),
        (NodeId(22), btn),
    ]);

    assert_disclosed_rows(&ctx, 1, None);
    assert_disclosed_by_row(&ctx, 1, None);

    assert_disclosed_rows(&ctx, 2, Some(&[3, 4, 6]));
    assert_disclosed_by_row(&ctx, 2, None);

    assert_disclosed_rows(&ctx, 3, None);
    assert_disclosed_by_row(&ctx, 3, Some(2));

    assert_disclosed_rows(&ctx, 4, Some(&[]));
    assert_disclosed_by_row(&ctx, 4, Some(2));

    // Row 5 sits under collapsed branch 4, so neither 2 nor 4 discloses it.
    assert_disclosed_rows(&ctx, 5, None);
    assert_disclosed_by_row(&ctx, 5, None);

    assert_disclosed_rows(&ctx, 6, Some(&[7]));
    assert_disclosed_by_row(&ctx, 6, Some(2));

    assert_disclosed_rows(&ctx, 7, None);
    assert_disclosed_by_row(&ctx, 7, Some(6));

    // Row 8 is a leaf, so indented row 9 has no disclosing parent.
    assert_disclosed_rows(&ctx, 8, None);
    assert_disclosed_by_row(&ctx, 8, None);
    assert_disclosed_rows(&ctx, 9, None);
    assert_disclosed_by_row(&ctx, 9, None);

    // Expanded trailing branch without children returns an empty array.
    assert_disclosed_rows(&ctx, 10, Some(&[]));
    assert_disclosed_by_row(&ctx, 10, None);

    // Orphan rows outside any Tree and expandable non-row buttons stay safe.
    assert_disclosed_rows(&ctx, 20, Some(&[]));
    assert_disclosed_by_row(&ctx, 20, None);
    assert_disclosed_rows(&ctx, 21, None);
    assert_disclosed_by_row(&ctx, 21, None);
    assert_disclosed_rows(&ctx, 22, None);
    assert_disclosed_by_row(&ctx, 22, None);
}

#[test]
fn nested_tree_groups_isolation_and_skipped_levels() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(60)]);

    let mut outer = Node::new(Role::Tree);
    outer.set_children(vec![NodeId(2)]);
    let mut n2 = tree_item(None, Some(true));
    n2.set_children(vec![NodeId(3), NodeId(6)]);
    let mut n3 = tree_item(None, Some(true));
    n3.set_children(vec![NodeId(30), NodeId(5)]);
    let mut group = Node::new(Role::Group);
    group.set_children(vec![NodeId(4)]);
    let mut inner = Node::new(Role::Tree);
    inner.set_children(vec![NodeId(50)]);
    let mut n50 = tree_item(None, Some(true));
    n50.set_children(vec![NodeId(51)]);
    let mut n6 = tree_item(None, Some(false));
    n6.set_children(vec![NodeId(7)]);

    // Skipped level sequence 0 -> 2 -> 1 -> 2.
    let mut skipped = Node::new(Role::Tree);
    skipped.set_children(vec![NodeId(61), NodeId(62), NodeId(63), NodeId(64)]);

    let (ctx, _) = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), outer),
        (NodeId(2), n2),
        (NodeId(3), n3),
        (NodeId(30), group),
        (NodeId(4), tree_item(None, None)),
        (NodeId(5), inner),
        (NodeId(50), n50),
        (NodeId(51), tree_item(None, None)),
        (NodeId(6), n6),
        (NodeId(7), tree_item(None, None)),
        (NodeId(60), skipped),
        (NodeId(61), tree_item(Some(0), Some(true))),
        (NodeId(62), tree_item(Some(2), None)),
        (NodeId(63), tree_item(Some(1), Some(true))),
        (NodeId(64), tree_item(Some(2), None)),
    ]);

    assert_disclosed_rows(&ctx, 2, Some(&[3, 6]));
    assert_disclosed_rows(&ctx, 3, Some(&[4]));
    assert_disclosed_by_row(&ctx, 3, Some(2));
    assert_disclosed_by_row(&ctx, 4, Some(3));
    assert_disclosed_rows(&ctx, 6, Some(&[]));
    assert_disclosed_by_row(&ctx, 6, Some(2));
    assert_disclosed_by_row(&ctx, 7, None);

    // Nested outline stays isolated from the enclosing Tree.
    assert_disclosed_rows(&ctx, 50, Some(&[51]));
    assert_disclosed_by_row(&ctx, 50, None);
    assert_disclosed_by_row(&ctx, 51, Some(50));

    // Both level-2 (no level-1 ancestor) and level-1 are direct children of level-0.
    assert_disclosed_rows(&ctx, 61, Some(&[62, 63]));
    assert_disclosed_by_row(&ctx, 62, Some(61));
    assert_disclosed_by_row(&ctx, 63, Some(61));
    assert_disclosed_rows(&ctx, 63, Some(&[64]));
    assert_disclosed_by_row(&ctx, 64, Some(63));
}

#[test]
fn treegrid_disclosure_relations_and_none_level_guards() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(20), NodeId(30)]);

    let mut tg = Node::new(Role::TreeGrid);
    tg.set_children(vec![NodeId(2), NodeId(4)]);
    let mut thead = Node::new(Role::RowGroup);
    thead.set_children(vec![NodeId(3)]);
    let mut tbody = Node::new(Role::RowGroup);
    tbody.set_children((5..=14).map(NodeId).collect::<Vec<_>>());

    // Leading unleveled expanded row before a level-1 row (guards against `None < Some(1)`).
    let mut malformed = Node::new(Role::TreeGrid);
    malformed.set_children(vec![NodeId(21), NodeId(22)]);

    // Mismatched `Row` children directly inside a `Tree` have no matching row container.
    let mut mismatched = Node::new(Role::Tree);
    mismatched.set_children(vec![NodeId(31), NodeId(32)]);

    let (ctx, _) = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), tg),
        (NodeId(2), thead),
        (NodeId(3), grid_row(None, None)),
        (NodeId(4), tbody),
        (NodeId(5), grid_row(Some(0), Some(true))),
        (NodeId(6), grid_row(Some(1), None)),
        (NodeId(7), grid_row(Some(1), Some(false))),
        (NodeId(8), grid_row(Some(2), None)),
        (NodeId(9), grid_row(Some(1), Some(true))),
        (NodeId(10), grid_row(Some(2), None)),
        (NodeId(11), grid_row(Some(0), Some(true))),
        (NodeId(12), grid_row(None, Some(true))),
        (NodeId(13), grid_row(Some(1), None)),
        (NodeId(14), grid_row(Some(0), None)),
        (NodeId(20), malformed),
        (NodeId(21), grid_row(None, Some(true))),
        (NodeId(22), grid_row(Some(1), None)),
        (NodeId(30), mismatched),
        (NodeId(31), grid_row(Some(0), Some(true))),
        (NodeId(32), grid_row(Some(1), None)),
    ]);

    assert_disclosed_rows(&ctx, 3, None);
    assert_disclosed_by_row(&ctx, 3, None);

    assert_disclosed_rows(&ctx, 5, Some(&[6, 7, 9]));
    assert_disclosed_by_row(&ctx, 5, None);
    assert_disclosed_by_row(&ctx, 6, Some(5));
    assert_disclosed_rows(&ctx, 7, Some(&[]));
    assert_disclosed_by_row(&ctx, 7, Some(5));
    assert_disclosed_by_row(&ctx, 8, None);
    assert_disclosed_rows(&ctx, 9, Some(&[10]));
    assert_disclosed_by_row(&ctx, 9, Some(5));
    assert_disclosed_by_row(&ctx, 10, Some(9));

    // Unleveled row 12 stops both forward and backward disclosure traversal.
    assert_disclosed_rows(&ctx, 11, Some(&[]));
    assert_disclosed_rows(&ctx, 12, Some(&[]));
    assert_disclosed_by_row(&ctx, 12, None);
    assert_disclosed_by_row(&ctx, 13, None);
    assert_disclosed_by_row(&ctx, 14, None);

    assert_disclosed_rows(&ctx, 21, Some(&[]));
    assert_disclosed_by_row(&ctx, 21, None);
    assert_disclosed_by_row(&ctx, 22, None);

    assert_disclosed_rows(&ctx, 31, Some(&[]));
    assert_disclosed_by_row(&ctx, 32, None);
}

use accesskit::{Action, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate};

use super::IosTreeState;

fn rect_node(role: Role, label: Option<&str>, children: Vec<NodeId>, click: bool) -> Node {
    let mut n = Node::new(role);
    n.set_bounds(Rect::new(0.0, 0.0, 100.0, 24.0));
    if let Some(l) = label {
        n.set_label(l);
    }
    if !children.is_empty() {
        n.set_children(children);
    }
    if click {
        n.add_action(Action::Click);
    }
    n
}

#[test]
fn deep_subtree_memoizes_interactive_descendants_linearly_and_preserves_leaves() {
    const DEPTH: u64 = 400;
    const BASE: u64 = 100; // Stay well clear of reserved ANNOUNCER (NodeId(3)).
    let root = NodeId(BASE);
    let top_id = NodeId(BASE + 1);

    // 1. Deep chain under an actionable ListItem above static leaf text: none has an interactive
    //    descendant, so the outermost actionable ListItem folds its whole subtree into one leaf.
    let mut nodes = Vec::with_capacity(DEPTH as usize + 2);
    let leaf_id = NodeId(BASE + DEPTH + 1);
    nodes.push((leaf_id, rect_node(Role::Label, Some("Leaf caption"), vec![], false)));
    for d in (BASE + 1..=BASE + DEPTH).rev() {
        let child = if d == BASE + DEPTH { leaf_id } else { NodeId(d + 1) };
        let (role, label, click) = if d == BASE + 1 {
            (Role::ListItem, Some("Row"), true)
        } else {
            (Role::GenericContainer, None, false)
        };
        nodes.push((NodeId(d), rect_node(role, label, vec![child], click)));
    }
    nodes.push((root, rect_node(Role::Window, None, vec![top_id], false)));

    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
    });
    assert_eq!(state.elements().len(), 1);
    assert_eq!(state.elements()[0].node_id, top_id);

    // Verify `has_interactive_descendant_cached` memoizes every visited node as `Some(false)`.
    let mut cache = rustc_hash::FxHashMap::default();
    let top = state.nodes.get(&top_id.0).unwrap();
    assert!(!state.has_interactive_descendant_cached(top_id.0, top, &mut cache));
    assert_eq!(cache.len(), DEPTH as usize + 1);
    assert!(cache.values().all(|v| *v == Some(false)));

    // 2. Replace the deepest leaf with an interactive Button: every ancestor ListItem now sees
    //    `Some(true)` in O(N) total and yields the deep Button as the interactive element.
    let mut nodes2 = Vec::with_capacity(DEPTH as usize + 2);
    nodes2.push((leaf_id, rect_node(Role::Button, Some("Deep action"), vec![], true)));
    for d in (BASE + 1..=BASE + DEPTH).rev() {
        let child = if d == BASE + DEPTH { leaf_id } else { NodeId(d + 1) };
        nodes2.push((NodeId(d), rect_node(Role::ListItem, None, vec![child], true)));
    }
    nodes2.push((root, rect_node(Role::Window, None, vec![top_id], false)));

    let _ = state.apply_update(&TreeUpdate {
        nodes: nodes2,
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
    });
    assert_eq!(state.elements().len(), 1);
    assert_eq!(state.elements()[0].node_id, leaf_id);
}

#[test]
fn cyclic_tree_updates_terminate_without_poisoning_interactive_descendant_cache() {
    let root = NodeId(100);
    let a = NodeId(101);
    let b = NodeId(102);

    // Case 1: Non-interactive cycle A <-> B terminates cleanly without stack overflow.
    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![
            (root, rect_node(Role::Window, None, vec![a], false)),
            (a, rect_node(Role::Heading, Some("Header A"), vec![b], false)),
            (b, rect_node(Role::GenericContainer, None, vec![a], false)),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
    });
    assert_eq!(state.elements().len(), 1);
    assert_eq!(state.elements()[0].node_id, a);

    // Case 2: Cycle A (Button) -> B (Heading) -> A (Button): neither A nor B may get a poisoned
    // `Some(false)` entry when B queries `has_interactive_descendant_cached`.
    let mut state2 = IosTreeState::default();
    let _ = state2.apply_update(&TreeUpdate {
        nodes: vec![
            (root, rect_node(Role::Window, None, vec![a, b], false)),
            (a, rect_node(Role::Button, Some("Btn A"), vec![b], true)),
            (b, rect_node(Role::Heading, Some("Heading B"), vec![a], false)),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
    });
    let mut cache = rustc_hash::FxHashMap::default();
    let node_b = state2.nodes.get(&b.0).unwrap();
    assert!(state2.has_interactive_descendant_cached(b.0, node_b, &mut cache));
}

//! Unit tests for Linux AT-SPI2 `keyshortcuts` attribute and `Action` key bindings.

use std::sync::{Arc, Mutex};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Action, ActionHandler, ActionRequest, CustomAction, Role};

use super::adapter::{EventSink, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext};
use super::node::PlatformNode;
use super::wire::WindowBounds;

struct NoopActions;

impl ActionHandler for NoopActions {
    fn do_action(&mut self, _request: ActionRequest) {}
}

fn build_adapter(nodes: Vec<(NodeId, Node)>) -> TreeAdapter {
    let app_context = AppContext::new(None);
    TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::new(Mutex::new(Vec::new()))),
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoopActions)),
    )
}

fn find_platform_node(adapter: &TreeAdapter, id: NodeId, key: &str) -> Option<PlatformNode> {
    let node = adapter.platform_node(id);
    if node.accessible_id().ok().as_deref() == Some(key) {
        return Some(node);
    }
    let children: Vec<NodeId> = node.map_children(|c| c).ok()?;
    for child in children {
        if let Some(found) = find_platform_node(adapter, child, key) {
            return Some(found);
        }
    }
    None
}

fn node_by_key(adapter: &TreeAdapter, key: &str) -> PlatformNode {
    find_platform_node(adapter, adapter.root_id(), key)
        .unwrap_or_else(|| panic!("missing node with author_id {key:?}"))
}

#[test]
fn atspi_exposes_keyshortcuts_and_action_key_binding_only_for_primary_click() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)]);

    let mut btn = Node::new(Role::Button);
    btn.set_author_id("btn");
    btn.set_label("Save");
    btn.set_keyboard_shortcut("  Ctrl+S  ");
    btn.add_action(Action::Click);
    btn.add_action(Action::CustomAction);
    btn.set_custom_actions(vec![CustomAction { id: 1, description: "Pin".into() }]);

    let mut row = Node::new(Role::Article);
    row.set_author_id("row");
    row.set_label("Item");
    row.set_keyboard_shortcut("Ctrl+K");
    row.add_action(Action::CustomAction);
    row.set_custom_actions(vec![CustomAction { id: 2, description: "Open".into() }]);

    let mut blank = Node::new(Role::Button);
    blank.set_author_id("blank");
    blank.set_label("Blank");
    blank.set_keyboard_shortcut("   \t ");
    blank.add_action(Action::Click);

    let mut plain = Node::new(Role::Button);
    plain.set_author_id("plain");
    plain.set_label("Plain");
    plain.add_action(Action::Click);

    let adapter = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), btn),
        (NodeId(2), row),
        (NodeId(3), blank),
        (NodeId(4), plain),
    ]);

    let btn_node = node_by_key(&adapter, "btn");
    assert_eq!(btn_node.attributes().unwrap().get("keyshortcuts").map(String::as_str), Some("Ctrl+S"));
    assert_eq!(btn_node.action_key_binding(0).unwrap(), "Ctrl+S");
    assert_eq!(btn_node.action_key_binding(1).unwrap(), "");
    assert_eq!(btn_node.action_key_binding(-1).unwrap(), "");
    let btn_actions = btn_node.actions().unwrap();
    assert_eq!(btn_actions.len(), 2);
    assert_eq!((btn_actions[0].localized_name.as_str(), btn_actions[0].key_binding.as_str()), ("click", "Ctrl+S"));
    assert_eq!((btn_actions[1].localized_name.as_str(), btn_actions[1].key_binding.as_str()), ("Pin", ""));

    let row_node = node_by_key(&adapter, "row");
    assert_eq!(row_node.attributes().unwrap().get("keyshortcuts").map(String::as_str), Some("Ctrl+K"));
    assert_eq!(row_node.action_key_binding(0).unwrap(), "");
    let row_actions = row_node.actions().unwrap();
    assert_eq!(row_actions.len(), 1);
    assert_eq!((row_actions[0].localized_name.as_str(), row_actions[0].key_binding.as_str()), ("Open", ""));

    for key in ["blank", "plain"] {
        let node = node_by_key(&adapter, key);
        assert!(!node.attributes().unwrap().contains_key("keyshortcuts"), "{key} should omit keyshortcuts");
        assert_eq!(node.action_key_binding(0).unwrap(), "");
        assert_eq!(node.actions().unwrap()[0].key_binding, "");
    }
}

//! Unit tests for Linux AT-SPI2 `Role::Mark` and `mark="true"` text attributes.

use std::sync::{Arc, Mutex};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{ActionHandler, ActionRequest, Role, TextPosition, TextSelection};

use super::adapter::{EventSink, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext};
use super::wire::{AtspiRole, WindowBounds};

struct NoopActions;
impl ActionHandler for NoopActions {
    fn do_action(&mut self, _request: ActionRequest) {}
}

#[test]
fn mark_role_and_highlighted_runs_expose_atspi_semantics() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(20)]);

    let mut mark = Node::new(Role::Mark);
    mark.set_label("match");

    let mut para = Node::new(Role::Label);
    para.set_value("Hi world!");
    para.set_children(vec![NodeId(10), NodeId(11), NodeId(12)]);
    let mut r0 = Node::new(Role::TextRun);
    r0.set_value("Hi ");
    r0.set_character_lengths(vec![1; 3]);
    r0.set_next_on_line(NodeId(11));
    let mut r1 = Node::new(Role::TextRun);
    r1.set_value("world");
    r1.set_character_lengths(vec![1; 5]);
    r1.set_previous_on_line(NodeId(10));
    r1.set_next_on_line(NodeId(12));
    r1.set_is_highlighted();
    let mut r2 = Node::new(Role::TextRun);
    r2.set_value("!");
    r2.set_character_lengths(vec![1]);
    r2.set_previous_on_line(NodeId(11));

    let mut lf = Node::new(Role::MultilineTextInput);
    lf.set_value("Hi world ok");
    lf.set_children(vec![NodeId(21)]);
    lf.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(20), character_index: 0 },
        focus: TextPosition { node: NodeId(20), character_index: 0 },
    });
    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name("\x1frune-lines");
    lbox.set_author_id("77:0");
    lbox.set_children(vec![NodeId(22), NodeId(23)]);
    let (mut seg0, mut seg1) = (Node::new(Role::GenericContainer), Node::new(Role::GenericContainer));
    for (seg, span) in [(&mut seg0, "0:3"), (&mut seg1, "3:8")] {
        seg.set_class_name("\x1frune-line");
        seg.set_author_id(span);
    }
    seg0.set_next_on_line(NodeId(23));
    seg1.set_previous_on_line(NodeId(22));
    seg1.set_is_highlighted();

    let app_context = AppContext::new(None);
    let adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::new(Mutex::new(Vec::new()))),
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), mark),
                (NodeId(2), para),
                (NodeId(10), r0),
                (NodeId(11), r1),
                (NodeId(12), r2),
                (NodeId(20), lf),
                (NodeId(21), lbox),
                (NodeId(22), seg0),
                (NodeId(23), seg1),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoopActions)),
    );

    let mark_node = adapter.platform_node(NodeId(1));
    assert_eq!(mark_node.role().unwrap(), AtspiRole::Mark);
    assert_eq!(AtspiRole::Mark as u32, 127);
    assert_eq!(mark_node.attributes().unwrap().get("xml-roles").map(String::as_str), Some("mark"));

    let para_node = adapter.platform_node(NodeId(2));
    assert_eq!(para_node.text_attribute_value(0, "mark").unwrap(), "");
    assert_eq!(para_node.text_attribute_value(4, "mark").unwrap(), "true");
    assert_eq!(para_node.text_attribute_value(8, "mark").unwrap(), "");
    let (attrs, s, e) = para_node.text_attribute_run(4, false).unwrap();
    assert_eq!((s, e, attrs.get("mark").map(String::as_str)), (3, 8, Some("true")));

    let long_node = adapter.platform_node(NodeId(20));
    assert_eq!(long_node.text_attribute_value(0, "mark").unwrap(), "");
    assert_eq!(long_node.text_attribute_value(4, "mark").unwrap(), "true");
    assert_eq!(long_node.text_attribute_value(9, "mark").unwrap(), "");
    let (lattrs, ls, le) = long_node.text_attribute_run(4, false).unwrap();
    assert_eq!((ls, le, lattrs.get("mark").map(String::as_str)), (3, 8, Some("true")));
}

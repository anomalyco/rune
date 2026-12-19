//! AT-SPI2 `Value.Text`, `valuetext` object attribute, and `accessible-value` notification tests.

use std::sync::{Arc, Mutex};

use rune_dbus::{Interface as DbusInterface, Value as DbusValue};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{ActionHandler, ActionRequest, Role};

use super::adapter::{EventSink, TestSignal, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext};
use super::interfaces::ValueInterface;
use super::wire::{Event, Interface, ObjectEvent, Property, WindowBounds};

struct NoOpActionHandler;
impl ActionHandler for NoOpActionHandler {
    fn do_action(&mut self, _request: ActionRequest) {}
}

fn build_adapter(nodes: Vec<(NodeId, Node)>) -> (TreeAdapter, Arc<Mutex<Vec<TestSignal>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::clone(&log)),
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );
    (adapter, log)
}

#[test]
fn value_text_exports_on_value_interface_and_attributes_for_range_controls_only() {
    let mk = |role, f: fn(&mut Node)| {
        let mut n = Node::new(role);
        f(&mut n);
        n
    };
    let mut root = Node::new(Role::Window);
    root.set_children((1..=11).map(NodeId).collect::<Vec<_>>());
    let mut editable_unbounded_spin = Node::new(Role::SpinButton);
    editable_unbounded_spin.set_value("42");
    editable_unbounded_spin.set_children(vec![NodeId(20)]);
    let mut run = Node::new(Role::TextRun);
    run.set_value("42");
    run.set_character_lengths(vec![1, 1]);

    let (adapter, _) = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), mk(Role::Slider, |n| { n.set_numeric_value(14.917); n.set_value("0:14 of 2:00"); })),
        (NodeId(2), mk(Role::Slider, |n| n.set_numeric_value(50.0))),
        (NodeId(3), mk(Role::Slider, |n| { n.set_numeric_value(50.0); n.set_value(""); })),
        (NodeId(4), mk(Role::ProgressIndicator, |n| n.set_value("Step 2 of 4"))),
        (NodeId(5), mk(Role::Slider, |n| { n.set_numeric_value(f64::NAN); n.set_value("Mixed"); })),
        (NodeId(6), mk(Role::SpinButton, |n| n.set_value("empty"))),
        (NodeId(7), editable_unbounded_spin),
        (NodeId(8), mk(Role::TextInput, |n| n.set_value("hello"))),
        (NodeId(9), mk(Role::PasswordInput, |n| { n.set_numeric_value(1.0); n.set_value("s3cr3t"); })),
        (NodeId(10), mk(Role::Label, |n| n.set_value("caption"))),
        (NodeId(11), mk(Role::ComboBox, |n| n.set_value("Dark"))),
        (NodeId(20), run),
    ]);
    let pn = |id| adapter.platform_node(NodeId(id));
    let vt_attr = |id| pn(id).attributes().unwrap().get("valuetext").cloned();
    let vt_prop = |id| ValueInterface::new(pn(id)).get_property("Text").unwrap().unwrap();

    assert_eq!(vt_attr(1).as_deref(), Some("0:14 of 2:00"));
    assert_eq!(vt_prop(1), DbusValue::Str("0:14 of 2:00".into()));
    assert_eq!(vt_attr(2), None);
    assert_eq!(vt_prop(2), DbusValue::Str(String::new()));
    assert_eq!(vt_attr(3), None);
    assert_eq!(vt_prop(3), DbusValue::Str(String::new()));

    assert!(!pn(4).interfaces().unwrap().contains(Interface::Value));
    assert_eq!(vt_attr(4).as_deref(), Some("Step 2 of 4"));
    assert!(!pn(5).interfaces().unwrap().contains(Interface::Value));
    assert_eq!(vt_attr(5).as_deref(), Some("Mixed"));
    assert!(!pn(6).interfaces().unwrap().contains(Interface::Value));
    assert_eq!(vt_attr(6).as_deref(), Some("empty"));

    for id in [7, 8, 9, 10, 11] {
        assert_eq!(vt_attr(id), None, "node {id} must not emit valuetext");
        assert_eq!(pn(id).value_text().unwrap(), "", "node {id} must not expose value_text");
    }
}

#[test]
fn value_text_only_changes_emit_accessible_value_property_change() {
    let mk_slider = |v: f64, text: Option<&str>| {
        let mut n = Node::new(Role::Slider);
        n.set_numeric_value(v);
        if let Some(t) = text { n.set_value(t); }
        n
    };
    let mk_prog = |text: Option<&str>| {
        let mut n = Node::new(Role::ProgressIndicator);
        if let Some(t) = text { n.set_value(t); }
        n
    };
    let mk_input = |text: &str| {
        let mut n = Node::new(Role::TextInput);
        n.set_value(text);
        n
    };
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
    let (mut adapter, log) = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), mk_slider(14.0, Some("0:14 of 2:00"))),
        (NodeId(2), mk_prog(Some("Step 1"))),
        (NodeId(3), mk_input("a")),
    ]);
    let take_value_events = |log: &Arc<Mutex<Vec<TestSignal>>>| -> Vec<String> {
        log.lock().unwrap().drain(..).filter_map(|sig| match sig {
            TestSignal::Event(Event::Object { event: ObjectEvent::PropertyChanged(Property::Value(v)), .. }) => Some(format!("num:{v}")),
            TestSignal::Event(Event::Object { event: ObjectEvent::PropertyChanged(Property::ValueText(t)), .. }) => Some(format!("text:{t}")),
            _ => None,
        }).collect()
    };
    let mut apply = |nodes: Vec<(NodeId, Node)>| {
        log.lock().unwrap().clear();
        adapter.update(TreeUpdate {
            nodes,
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        });
        take_value_events(&log)
    };

    assert_eq!(apply(vec![(NodeId(1), mk_slider(14.0, Some("0:14 of 3:00")))]), vec!["num:14"]);
    assert_eq!(apply(vec![(NodeId(1), mk_slider(15.0, Some("0:15 of 3:00")))]), vec!["num:15"]);
    assert!(apply(vec![(NodeId(1), mk_slider(15.0, Some("0:15 of 3:00")))]).is_empty());
    assert_eq!(apply(vec![(NodeId(1), mk_slider(15.0, None))]), vec!["num:15"]);
    assert_eq!(apply(vec![(NodeId(2), mk_prog(Some("Step 2")))]), vec!["text:Step 2"]);
    assert_eq!(apply(vec![(NodeId(2), mk_prog(None))]), vec!["text:"]);
    assert!(apply(vec![(NodeId(3), mk_input("ab"))]).is_empty());
}

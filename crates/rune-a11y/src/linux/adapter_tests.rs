//! Adapter cache lifecycle, `CacheInterface`, AT-SPI2 D-Bus wire encoding, and `Interface`
//! dispatch tests (runnable without a live D-Bus daemon).

use std::sync::{Arc, Mutex, OnceLock};

use rune_dbus::{
    DbusDecode, DbusEncode, Decoder, EncodeBody, EncodedBody, Encoder, Interface as DbusInterface,
    Message, MessageFlags, ObjectPath, TryRecv, Value,
};

use crate::geometry::Rect;
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{ActionHandler, ActionRequest, Role};

use super::adapter::{Adapter, EventSink, TestSignal, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext, Message as ContextMessage};
use super::interfaces::{
    ApplicationInterface, CacheInterface, DocumentInterface, ImageInterface,
    NodeAccessibleInterface, RootAccessibleInterface, ValueInterface,
};
use super::node::PlatformRoot;
use super::wire::{
    AtspiAction, AtspiRect, AtspiRole, CacheEvent, CacheItem, CoordType, DocumentTextSelection,
    Event, EventBody, Granularity, Interface, InterfaceSet, Layer, NodeIdOrRoot, ObjectAddress,
    ObjectEvent, ObjectId, RelationType, ScrollType, State, StateSet, WindowBounds, WindowEvent,
};

struct NoOpActionHandler;
impl ActionHandler for NoOpActionHandler {
    fn do_action(&mut self, _request: ActionRequest) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheOp {
    Added(NodeId),
    Removed(NodeId),
}

fn with_children(role: Role, children: &[NodeId]) -> Node {
    let mut node = Node::new(role);
    node.set_children(children.to_vec());
    node
}

fn build_adapter(initial: TreeUpdate) -> (TreeAdapter, Arc<Mutex<Vec<TestSignal>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::clone(&log)),
        initial,
        false,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );
    (adapter, log)
}

fn cache_ops(log: &Arc<Mutex<Vec<TestSignal>>>) -> Vec<CacheOp> {
    log.lock()
        .unwrap()
        .iter()
        .filter_map(|sig| match sig {
            TestSignal::Event(Event::Cache(CacheEvent::Added(id))) => Some(CacheOp::Added(*id)),
            TestSignal::Event(Event::Cache(CacheEvent::Removed(id))) => Some(CacheOp::Removed(*id)),
            _ => None,
        })
        .collect()
}

fn initial_tree() -> TreeUpdate {
    TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
            (NodeId(1), Node::new(Role::Button)),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    }
}

fn update(nodes: Vec<(NodeId, Node)>) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Incremental,
    }
}

fn sig_of<T: DbusEncode>() -> String {
    let mut s = String::new();
    T::write_signature(&mut s);
    s
}

fn encode_single<T: DbusEncode>(v: &T) -> Vec<u8> {
    let mut enc = Encoder::new();
    v.encode(&mut enc).unwrap();
    enc.into_bytes()
}

#[test]
fn no_cache_events_on_construction() {
    let (_adapter, log) = build_adapter(initial_tree());
    assert!(cache_ops(&log).is_empty());
}

#[test]
fn add_node_emits_one_added() {
    let (mut adapter, log) = build_adapter(initial_tree());
    log.lock().unwrap().clear();
    adapter.update(update(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
        (NodeId(2), Node::new(Role::Button)),
    ]));
    assert_eq!(cache_ops(&log), vec![CacheOp::Added(NodeId(2))]);
}

#[test]
fn remove_node_emits_removed_for_same_id() {
    let (mut adapter, log) = build_adapter(initial_tree());
    adapter.update(update(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
        (NodeId(2), Node::new(Role::Button)),
    ]));
    let added_id = match cache_ops(&log).as_slice() {
        [CacheOp::Added(id)] => *id,
        other => panic!("expected exactly one Added, got {other:?}"),
    };
    log.lock().unwrap().clear();
    adapter.update(update(vec![(
        NodeId(0),
        with_children(Role::Window, &[NodeId(1)]),
    )]));
    assert_eq!(cache_ops(&log), vec![CacheOp::Removed(added_id)]);
}

#[test]
fn subtree_add_emits_added_per_node() {
    let (mut adapter, log) = build_adapter(initial_tree());
    log.lock().unwrap().clear();
    adapter.update(update(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
        (NodeId(2), with_children(Role::Group, &[NodeId(3), NodeId(4)])),
        (NodeId(3), Node::new(Role::Button)),
        (NodeId(4), Node::new(Role::Button)),
    ]));
    let ops = cache_ops(&log);
    assert_eq!(ops.len(), 3);
    assert!(ops.iter().all(|op| matches!(op, CacheOp::Added(_))));
}

#[test]
fn subtree_remove_emits_removed_per_node() {
    let (mut adapter, log) = build_adapter(initial_tree());
    adapter.update(update(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
        (NodeId(2), with_children(Role::Group, &[NodeId(3), NodeId(4)])),
        (NodeId(3), Node::new(Role::Button)),
        (NodeId(4), Node::new(Role::Button)),
    ]));
    log.lock().unwrap().clear();
    adapter.update(update(vec![(
        NodeId(0),
        with_children(Role::Window, &[NodeId(1)]),
    )]));
    let ops = cache_ops(&log);
    assert_eq!(ops.len(), 3);
    assert!(ops.iter().all(|op| matches!(op, CacheOp::Removed(_))));
}

#[test]
fn filter_transition_into_tree_emits_added() {
    let mut hidden = Node::new(Role::Button);
    hidden.set_hidden();
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
            (NodeId(1), Node::new(Role::Button)),
            (NodeId(2), hidden),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    log.lock().unwrap().clear();
    adapter.update(update(vec![(NodeId(2), Node::new(Role::Button))]));
    assert_eq!(cache_ops(&log), vec![CacheOp::Added(NodeId(2))]);
}

#[test]
fn filter_transition_out_of_tree_emits_removed() {
    let (mut adapter, log) = build_adapter(initial_tree());
    assert!(log.lock().unwrap().iter().any(|sig| matches!(
        sig,
        TestSignal::RegisterInterfaces { id, interfaces }
            if *id == NodeId(1) && interfaces.contains(Interface::Accessible)
    )));
    log.lock().unwrap().clear();
    let mut hidden = Node::new(Role::Button);
    hidden.set_hidden();
    adapter.update(update(vec![(NodeId(1), hidden)]));
    assert_eq!(cache_ops(&log), vec![CacheOp::Removed(NodeId(1))]);
    assert!(log.lock().unwrap().iter().any(|sig| matches!(
        sig,
        TestSignal::UnregisterInterfaces { id, interfaces }
            if *id == NodeId(1) && interfaces.contains(Interface::Accessible)
    )));
}

const BUS_NAME: &str = ":1.0";

fn root_addr() -> ObjectAddress {
    ObjectId::Root.to_address(BUS_NAME)
}

fn desktop_addr() -> ObjectAddress {
    ObjectAddress::new(":1.1", ObjectPath::from_static("/org/a11y/atspi/accessible/root"))
}

fn cache_iface(initial: TreeUpdate) -> (TreeAdapter, CacheInterface) {
    let app_context = AppContext::new(None);
    let adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::new(Mutex::new(Vec::new()))),
        initial,
        false,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );
    let root = adapter.platform_root();
    let desktop = Arc::new(OnceLock::new());
    desktop.set(desktop_addr()).unwrap();
    (adapter, CacheInterface::new(BUS_NAME.to_owned(), root, desktop))
}

#[test]
fn cache_get_items_prepends_application_root_and_parents_window() {
    let (_adapter, iface) = cache_iface(initial_tree());
    let items = iface.items().unwrap();
    let [app, window, button] = items.as_slice() else {
        panic!("expected application root, window, and button");
    };
    assert_eq!(app.object, root_addr());
    assert_eq!(app.app, root_addr());
    assert_eq!(app.parent, desktop_addr());
    assert_eq!(app.index, -1);
    assert_eq!(app.children, 1);
    assert_eq!(app.role, AtspiRole::Application);
    assert!(app.ifaces.contains(Interface::Application));

    assert_eq!(window.parent, root_addr());
    assert_eq!(window.index, 0);
    assert!(window.object.path.as_str().starts_with("/org/a11y/atspi/accessible/"));
    assert_eq!(window.object.bus_name, BUS_NAME);
    assert_eq!(button.parent, window.object);
}

#[test]
fn cache_excludes_hidden_children_and_indexes_multiple_adapters() {
    let mut hidden = Node::new(Role::Button);
    hidden.set_hidden();
    let (_a, iface) = cache_iface(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
            (NodeId(1), Node::new(Role::Button)),
            (NodeId(2), hidden),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    let items = iface.items().unwrap();
    let [app_root, window, _visible_button] = items.as_slice() else {
        panic!("expected application root, window, and visible button only");
    };
    assert_eq!(app_root.children, 1);
    assert_eq!(window.children, 1);

    let app_context = AppContext::new(None);
    let _a0 = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::new(Mutex::new(Vec::new()))),
        initial_tree(),
        false,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );
    let _a1 = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::new(Mutex::new(Vec::new()))),
        initial_tree(),
        false,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );
    let multi = CacheInterface::new(
        BUS_NAME.to_owned(),
        PlatformRoot::new(&app_context),
        Arc::new(OnceLock::new()),
    );
    let multi_items = multi.items().unwrap();
    assert_eq!(multi_items[0].children, 2);
    let mut window_indices: Vec<i32> = multi_items
        .iter()
        .filter(|item| item.parent == root_addr())
        .map(|item| item.index)
        .collect();
    window_indices.sort();
    assert_eq!(window_indices, vec![0, 1]);
}

#[test]
fn wire_types_match_atspi2_dbus_signatures_and_byte_layout() {
    // StateSet: two u32 words matching AT-SPI2 bit layout (Focusable = 11, Focused = 12, Indeterminate = 32).
    assert_eq!(sig_of::<StateSet>(), "au");
    assert_eq!(encode_single(&StateSet::empty()), &[8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        encode_single(&(StateSet::from(State::Focusable) | StateSet::from(State::Focused))),
        &[8, 0, 0, 0, 0, 24, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        encode_single(&StateSet::from(State::Indeterminate)),
        &[8, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]
    );

    // InterfaceSet: array of D-Bus interface strings (`as`).
    assert_eq!(sig_of::<InterfaceSet>(), "as");
    let iface_bytes = encode_single(&InterfaceSet::new(Interface::Accessible));
    let mut dec = Decoder::new(&iface_bytes, false, &[]);
    let decoded_ifaces = Vec::<String>::decode(&mut dec).unwrap();
    assert_eq!(decoded_ifaces, vec!["org.a11y.atspi.Accessible"]);

    // Object paths follow `/org/a11y/atspi/accessible/{adapter}/{node.0}`.
    let node_path = ObjectId::Node { adapter: 7, node: NodeId(42) }.path();
    assert_eq!(node_path.as_str(), "/org/a11y/atspi/accessible/7/42");
    assert_eq!(ObjectId::Root.path().as_str(), "/org/a11y/atspi/accessible/root");
    assert_eq!(ObjectAddress::null().path.as_str(), "/org/a11y/atspi/null");

    // Exact AT-SPI2 compound signatures.
    assert_eq!(sig_of::<ObjectAddress>(), "(so)");
    assert_eq!(sig_of::<AtspiRect>(), "(iiii)");
    assert_eq!(sig_of::<AtspiAction>(), "(sss)");
    assert_eq!(sig_of::<CacheItem>(), "((so)(so)(so)iiassusau)");
    assert_eq!(sig_of::<EventBody<'_>>(), "(siiva{sv})");
    assert_eq!(<EventBody<'_> as EncodeBody>::body_signature().as_str(), "siiva{sv}");
    assert_eq!(sig_of::<DocumentTextSelection>(), "((so)i(so)ib)");
    assert_eq!(sig_of::<CoordType>(), "u");
    assert_eq!(sig_of::<Granularity>(), "u");
    assert_eq!(sig_of::<ScrollType>(), "u");
    assert_eq!(sig_of::<Layer>(), "u");
    assert_eq!(sig_of::<AtspiRole>(), "u");
    assert_eq!(sig_of::<RelationType>(), "u");

    // Verify Socket.Embed 1-tuple request body has signature `(so)` and return decodes as `ObjectAddress`.
    let plug = (":1.5", ObjectPath::from_static("/org/a11y/atspi/accessible/root"));
    let call_msg = Message::method_call(
        1,
        Some("org.a11y.atspi.Registry"),
        "/org/a11y/atspi/accessible/root",
        Some("org.a11y.atspi.Socket"),
        "Embed",
        MessageFlags::NONE,
        &(plug,),
    )
    .unwrap();
    assert_eq!(call_msg.header.signature.as_str(), "(so)");

    let reply_body = EncodedBody::encode(&(desktop_addr(),)).unwrap();
    let reply_msg = Message::method_return_encoded(2, 1, Some(":1.5"), reply_body);
    assert_eq!(reply_msg.header.signature.as_str(), "(so)");
    let decoded_desktop: ObjectAddress = reply_msg.decode_body().unwrap();
    assert_eq!(decoded_desktop, desktop_addr());
}

#[test]
fn atspi_interfaces_expose_pascal_case_properties_and_skip_unsupported_in_get_all() {
    let mut slider = Node::new(Role::Slider);
    slider.set_label("Volume");
    slider.set_numeric_value(0.5);
    slider.set_min_numeric_value(0.0);
    slider.set_max_numeric_value(1.0);
    let (adapter, _log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
            (NodeId(1), slider),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });

    // ApplicationInterface Id read/write through &self (re-entrant Socket.Embed target).
    let app_iface = ApplicationInterface(adapter.platform_root());
    assert_eq!(app_iface.get_property("AtspiVersion").unwrap().unwrap(), Value::Str("2.1".into()));
    assert_eq!(app_iface.get_property("Id").unwrap().unwrap(), Value::I32(-1));
    app_iface.set_property("Id", Value::I32(77)).unwrap().unwrap();
    assert_eq!(app_iface.get_property("Id").unwrap().unwrap(), Value::I32(77));

    // RootAccessibleInterface properties.
    let desktop = Arc::new(OnceLock::new());
    desktop.set(desktop_addr()).unwrap();
    let root_iface = RootAccessibleInterface::new(BUS_NAME.to_owned(), adapter.platform_root(), desktop);
    assert_eq!(root_iface.get_property("ChildCount").unwrap().unwrap(), Value::I32(1));

    // NodeAccessibleInterface & ValueInterface properties.
    let node_iface = NodeAccessibleInterface::new(BUS_NAME.to_owned(), adapter.platform_node(NodeId(1)));
    assert_eq!(node_iface.get_property("Name").unwrap().unwrap(), Value::Str("Volume".into()));

    let val_iface = ValueInterface::new(adapter.platform_node(NodeId(1)));
    assert_eq!(val_iface.get_property("CurrentValue").unwrap().unwrap(), Value::F64(0.5));
    assert_eq!(val_iface.get_property("Text").unwrap().unwrap(), Value::Str(String::new()));
    assert!(val_iface.set_property("Text", Value::Str("50%".into())).is_none());
    val_iface.set_property("CurrentValue", Value::F64(0.75)).unwrap().unwrap();

    // ImageInterface & DocumentInterface omit NotSupported properties from GetAll.
    let img_iface = ImageInterface::new(adapter.platform_node(NodeId(1)));
    assert!(img_iface.get_property("ImageLocale").unwrap().is_err());
    let mut img_props = rune_dbus::VarDict::new();
    img_iface.get_all_properties(&mut img_props);
    assert!(img_props.contains_key("ImageDescription"));
    assert!(!img_props.contains_key("ImageLocale"));

    let doc_iface = DocumentInterface::new(adapter.platform_node(NodeId(1)));
    assert!(doc_iface.get_property("PageCount").unwrap().is_err());
    let mut doc_props = rune_dbus::VarDict::new();
    doc_iface.get_all_properties(&mut doc_props);
    assert!(doc_props.is_empty());

    // Introspect XML advertises readwrite properties and AT-SPI2 methods.
    let mut app_xml = String::new();
    app_iface.introspect_xml(&mut app_xml);
    assert!(app_xml.contains(r#"<property name="Id" type="i" access="readwrite"/>"#));
    assert!(app_xml.contains(r#"<property name="ToolkitName" type="s" access="read"/>"#));

    let mut val_xml = String::new();
    val_iface.introspect_xml(&mut val_xml);
    assert!(val_xml.contains(r#"<property name="CurrentValue" type="d" access="readwrite"/>"#));
    assert!(val_xml.contains(r#"<property name="MinimumValue" type="d" access="read"/>"#));
    assert!(val_xml.contains(r#"<property name="Text" type="s" access="read"/>"#));

    let mut node_xml = String::new();
    node_iface.introspect_xml(&mut node_xml);
    assert!(node_xml.contains(r#"<method name="GetChildren">"#));
    assert!(node_xml.contains(r#"<property name="Name" type="s" access="read"/>"#));
}

#[test]
fn focusing_previously_filtered_node_registers_interfaces_before_focus_signal() {
    let mut hidden_target = Node::new(Role::GenericContainer);
    hidden_target.set_label("Container");
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
            (NodeId(1), Node::new(Role::Button)),
            (NodeId(2), hidden_target),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });
    adapter.update_window_focus_state(true);
    log.lock().unwrap().clear();

    adapter.update(TreeUpdate {
        nodes: Vec::new(),
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(2),
        kind: UpdateKind::FocusOnly,
    });

    let signals = log.lock().unwrap();
    let reg_pos = signals.iter().position(|sig| {
        matches!(sig, TestSignal::RegisterInterfaces { id, interfaces } if *id == NodeId(2) && interfaces.contains(Interface::Accessible))
    });
    let focus_pos = signals.iter().position(|sig| {
        matches!(
            sig,
            TestSignal::Event(Event::Object {
                target: super::wire::NodeIdOrRoot::Node(id),
                event: super::wire::ObjectEvent::StateChanged(State::Focused, true),
            }) if *id == NodeId(2)
        )
    });
    assert!(reg_pos.is_some(), "focused GenericContainer must register its D-Bus interfaces");
    assert!(focus_pos.is_some(), "focused GenericContainer must emit StateChanged(Focused, true)");
    assert!(reg_pos.unwrap() < focus_pos.unwrap(), "interfaces must register BEFORE focus signal");
}

#[test]
fn reparenting_cell_into_row_emits_parent_change_and_registers_table_cell_interface() {
    let mut cell = Node::new(Role::Cell);
    cell.set_column_index(0);
    let mut row = Node::new(Role::Row);
    row.set_row_index(0);
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
            (NodeId(1), cell),
            (NodeId(2), with_children(Role::Table, &[NodeId(3)])),
            (NodeId(3), row),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    assert!(!adapter.platform_node(NodeId(1)).interfaces().unwrap().contains(Interface::TableCell));
    log.lock().unwrap().clear();

    let mut row2 = Node::new(Role::Row);
    row2.set_row_index(0);
    row2.set_children(vec![NodeId(1)]);
    adapter.update(update(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(2)])),
        (NodeId(3), row2),
    ]));

    assert!(adapter.platform_node(NodeId(1)).interfaces().unwrap().contains(Interface::TableCell));
    let signals = log.lock().unwrap();
    assert!(signals.iter().any(|sig| matches!(
        sig,
        TestSignal::RegisterInterfaces { id, interfaces } if *id == NodeId(1) && interfaces.contains(Interface::TableCell)
    )));
    assert!(signals.iter().any(|sig| matches!(
        sig,
        TestSignal::Event(Event::Object {
            target: super::wire::NodeIdOrRoot::Node(id),
            event: super::wire::ObjectEvent::PropertyChanged(super::wire::Property::Parent(
                super::wire::NodeIdOrRoot::Node(parent)
            )),
        }) if *id == NodeId(1) && *parent == NodeId(3)
    )));
}

#[test]
fn dropping_tree_adapter_unregisters_interfaces_and_removes_cache_entries() {
    let mut hidden = Node::new(Role::Button);
    hidden.set_hidden();
    let (adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
            (NodeId(1), Node::new(Role::Button)),
            (NodeId(2), hidden),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    log.lock().unwrap().clear();
    drop(adapter);

    let signals = log.lock().unwrap();
    let removed_cache: Vec<NodeId> = signals
        .iter()
        .filter_map(|sig| match sig {
            TestSignal::Event(Event::Cache(CacheEvent::Removed(id))) => Some(*id),
            _ => None,
        })
        .collect();
    let unregistered: Vec<NodeId> = signals
        .iter()
        .filter_map(|sig| match sig {
            TestSignal::UnregisterInterfaces { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(removed_cache, vec![NodeId(1), NodeId(0)]);
    assert_eq!(unregistered, vec![NodeId(1), NodeId(0)]);
}

#[test]
fn pending_adapter_ignores_incremental_update_until_initial_tree() {
    let (mut adapter, rx) = Adapter::new_pending_for_test(NoOpActionHandler);
    assert!(adapter.is_pending_for_test());
    assert!(matches!(rx.try_recv(), TryRecv::Empty));

    // Incremental update with `tree: None` while Pending must not panic or emit messages.
    adapter.update_if_active(|| update(vec![(NodeId(1), Node::new(Role::Button))]));
    assert!(adapter.is_pending_for_test());
    assert!(matches!(rx.try_recv(), TryRecv::Empty));

    // Full initial tree promotes Pending -> Active and registers the initial tree.
    adapter.update_if_active(initial_tree);
    assert!(adapter.is_active_for_test());
    let mut saw_register = false;
    while let TryRecv::Item(msg) = rx.try_recv() {
        if matches!(msg, ContextMessage::RegisterInterfaces { .. }) {
            saw_register = true;
        }
    }
    assert!(saw_register, "promoting Pending -> Active must register initial tree interfaces");

    // Subsequent incremental updates now apply against the active tree.
    adapter.update_if_active(|| {
        update(vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
            (NodeId(2), Node::new(Role::Button)),
        ])
    });
    let mut saw_cache_add = false;
    while let TryRecv::Item(msg) = rx.try_recv() {
        if matches!(msg, ContextMessage::EmitCacheAdd { .. }) {
            saw_cache_add = true;
        }
    }
    assert!(saw_cache_add, "active adapter must emit cache add for incremental child");
}

fn bounded(role: Role, y0: f64, y1: f64) -> Node {
    let mut node = Node::new(role);
    node.set_bounds(Rect::new(0.0, y0, 100.0, y1));
    node
}

fn text_run(value: &str) -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_value(value);
    run.set_character_lengths(value.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    run
}

fn text_changes(log: &Arc<Mutex<Vec<TestSignal>>>) -> Vec<(NodeId, bool, i32, i32, String)> {
    log.lock()
        .unwrap()
        .iter()
        .filter_map(|sig| match sig {
            TestSignal::Event(Event::Object {
                target: NodeIdOrRoot::Node(id),
                event: ObjectEvent::TextInserted { start_index, length, content },
            }) => Some((*id, true, *start_index, *length, content.clone())),
            TestSignal::Event(Event::Object {
                target: NodeIdOrRoot::Node(id),
                event: ObjectEvent::TextRemoved { start_index, length, content },
            }) => Some((*id, false, *start_index, *length, content.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn hiding_and_unhiding_generic_container_retires_and_reregisters_descendant_interfaces() {
    let mut already_hidden = Node::new(Role::Button);
    already_hidden.set_hidden();
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
            (NodeId(1), with_children(Role::GenericContainer, &[NodeId(2)])),
            (NodeId(2), with_children(Role::Group, &[NodeId(3), NodeId(4)])),
            (NodeId(3), Node::new(Role::Button)),
            (NodeId(4), already_hidden),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    log.lock().unwrap().clear();

    let mut hidden_wrap = with_children(Role::GenericContainer, &[NodeId(2)]);
    hidden_wrap.set_hidden();
    adapter.update(update(vec![(NodeId(1), hidden_wrap)]));
    assert_eq!(cache_ops(&log), vec![CacheOp::Removed(NodeId(3)), CacheOp::Removed(NodeId(2))]);
    {
        let signals = log.lock().unwrap();
        let defunct: Vec<NodeId> = signals
            .iter()
            .filter_map(|sig| match sig {
                TestSignal::Event(Event::Object {
                    target: NodeIdOrRoot::Node(id),
                    event: ObjectEvent::StateChanged(State::Defunct, true),
                }) => Some(*id),
                _ => None,
            })
            .collect();
        let unregistered: Vec<NodeId> = signals
            .iter()
            .filter_map(|sig| match sig {
                TestSignal::UnregisterInterfaces { id, interfaces }
                    if interfaces.contains(Interface::Accessible) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(defunct, vec![NodeId(3), NodeId(2)]);
        assert_eq!(unregistered, vec![NodeId(3), NodeId(2)]);
        assert!(!signals.iter().any(|sig| matches!(sig, TestSignal::RegisterInterfaces { .. })));
    }

    log.lock().unwrap().clear();
    adapter.update(update(vec![(
        NodeId(1),
        with_children(Role::GenericContainer, &[NodeId(2)]),
    )]));
    assert_eq!(cache_ops(&log), vec![CacheOp::Added(NodeId(2)), CacheOp::Added(NodeId(3))]);
    let signals = log.lock().unwrap();
    let registered: Vec<NodeId> = signals
        .iter()
        .filter_map(|sig| match sig {
            TestSignal::RegisterInterfaces { id, interfaces }
                if interfaces.contains(Interface::Accessible) =>
            {
                Some(*id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(registered, vec![NodeId(2), NodeId(3)]);
    assert!(!signals.iter().any(|sig| matches!(sig, TestSignal::UnregisterInterfaces { .. })));
}

#[test]
fn scrolling_clips_children_container_registers_unclipped_and_unregisters_clipped_subtrees() {
    let make_scroll = |y0: f64, y1: f64, children: &[NodeId]| {
        let mut scroll = bounded(Role::ScrollView, y0, y1);
        scroll.set_clips_children();
        scroll.set_children(children.to_vec());
        scroll
    };
    let mut item2 = bounded(Role::Group, 0.0, 20.0);
    item2.set_children(vec![NodeId(12)]);
    let mut item5 = bounded(Role::Group, 60.0, 80.0);
    item5.set_children(vec![NodeId(15)]);
    let items = [NodeId(2), NodeId(3), NodeId(4), NodeId(5)];
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(6)])),
            (NodeId(1), make_scroll(0.0, 20.0, &items)),
            (NodeId(2), item2),
            (NodeId(12), Node::new(Role::Button)),
            (NodeId(3), bounded(Role::Button, 20.0, 40.0)),
            (NodeId(4), bounded(Role::Button, 40.0, 60.0)),
            (NodeId(5), item5),
            (NodeId(15), Node::new(Role::Button)),
            (NodeId(6), bounded(Role::Button, 0.0, 20.0)),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    log.lock().unwrap().clear();

    // Scroll from y=0..20 to y=60..80: 4/5/15 enter, 2/12/3 leave (with one-item scroll buffer).
    adapter.update(update(vec![(NodeId(1), make_scroll(60.0, 80.0, &items))]));
    assert_eq!(
        cache_ops(&log),
        vec![
            CacheOp::Added(NodeId(4)),
            CacheOp::Added(NodeId(5)),
            CacheOp::Added(NodeId(15)),
            CacheOp::Removed(NodeId(12)),
            CacheOp::Removed(NodeId(2)),
            CacheOp::Removed(NodeId(3)),
        ]
    );
    {
        let signals = log.lock().unwrap();
        let pos = |pred: &dyn Fn(&TestSignal) -> bool| signals.iter().position(pred).unwrap();
        let reg = |id| pos(&|s| matches!(s, TestSignal::RegisterInterfaces { id: i, .. } if *i == id));
        let unreg = |id| pos(&|s| matches!(s, TestSignal::UnregisterInterfaces { id: i, .. } if *i == id));
        let added = |id| pos(&|s| matches!(s, TestSignal::Event(Event::Cache(CacheEvent::Added(i))) if *i == id));
        let removed = |id| pos(&|s| matches!(s, TestSignal::Event(Event::Cache(CacheEvent::Removed(i))) if *i == id));
        let child_add = |id| pos(&|s| matches!(s, TestSignal::Event(Event::Object { target: NodeIdOrRoot::Node(NodeId(1)), event: ObjectEvent::ChildAdded(_, i) }) if *i == id));
        let child_rem = |id| pos(&|s| matches!(s, TestSignal::Event(Event::Object { target: NodeIdOrRoot::Node(NodeId(1)), event: ObjectEvent::ChildRemoved(i) }) if *i == id));
        assert!(reg(NodeId(4)) < added(NodeId(4)) && added(NodeId(4)) < child_add(NodeId(4)));
        assert!(reg(NodeId(5)) < added(NodeId(5)) && added(NodeId(15)) < child_add(NodeId(5)));
        assert!(child_rem(NodeId(2)) < removed(NodeId(12)) && removed(NodeId(2)) < unreg(NodeId(2)));
        assert!(child_rem(NodeId(3)) < removed(NodeId(3)) && removed(NodeId(3)) < unreg(NodeId(3)));
    }

    // Scroll back while also updating items 3 and 4 directly: deduplicates add/remove signals.
    log.lock().unwrap().clear();
    let mut btn3 = bounded(Role::Button, 20.0, 40.0);
    btn3.set_label("Row 3");
    let mut btn4 = bounded(Role::Button, 40.0, 60.0);
    btn4.set_label("Row 4");
    adapter.update(update(vec![
        (NodeId(1), make_scroll(0.0, 20.0, &items)),
        (NodeId(3), btn3),
        (NodeId(4), btn4),
    ]));
    let ops = cache_ops(&log);
    assert_eq!(ops.len(), 6);
    assert_eq!(ops.iter().filter(|&&op| op == CacheOp::Added(NodeId(3))).count(), 1);
    assert_eq!(ops.iter().filter(|&&op| op == CacheOp::Removed(NodeId(4))).count(), 1);

    // Reparenting an already-included button into the clipping container must not re-add it.
    log.lock().unwrap().clear();
    let with_reparented = [NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6)];
    adapter.update(update(vec![
        (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
        (NodeId(1), make_scroll(0.0, 20.0, &with_reparented)),
    ]));
    assert!(!cache_ops(&log).contains(&CacheOp::Added(NodeId(6))));
    assert!(!log.lock().unwrap().iter().any(|s| matches!(s, TestSignal::RegisterInterfaces { id, .. } if *id == NodeId(6))));
}

#[test]
fn text_input_empty_to_non_empty_and_clear_emit_text_inserted_and_removed_safely() {
    let mut pw_empty = Node::new(Role::PasswordInput);
    pw_empty.set_value("raw-secret");
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
            (NodeId(1), Node::new(Role::TextInput)),
            (NodeId(2), pw_empty),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    log.lock().unwrap().clear();

    adapter.update(update(vec![
        (NodeId(1), with_children(Role::TextInput, &[NodeId(10)])),
        (NodeId(10), text_run("hi")),
    ]));
    assert_eq!(text_changes(&log), vec![(NodeId(1), true, 0, 2, "hi".to_string())]);

    log.lock().unwrap().clear();
    adapter.update(update(vec![(NodeId(1), Node::new(Role::TextInput))]));
    assert_eq!(text_changes(&log), vec![(NodeId(1), false, 0, 2, "hi".to_string())]);

    // Empty-to-empty input updates without text runs stay silent and never read raw `value()`.
    log.lock().unwrap().clear();
    let mut raw_only = Node::new(Role::TextInput);
    raw_only.set_value("ignored");
    adapter.update(update(vec![(NodeId(1), raw_only)]));
    assert!(text_changes(&log).is_empty());

    // PasswordInput masks distinct text-run characters and never leaks raw `value()`.
    log.lock().unwrap().clear();
    adapter.update(update(vec![
        (NodeId(2), with_children(Role::PasswordInput, &[NodeId(20)])),
        (NodeId(20), text_run("ab")),
    ]));
    assert_eq!(text_changes(&log), vec![(NodeId(2), true, 0, 2, "\u{2022}\u{2022}".to_string())]);

    log.lock().unwrap().clear();
    let mut pw_cleared = Node::new(Role::PasswordInput);
    pw_cleared.set_value("raw-secret-2");
    adapter.update(update(vec![(NodeId(2), pw_cleared)]));
    assert_eq!(text_changes(&log), vec![(NodeId(2), false, 0, 2, "\u{2022}\u{2022}".to_string())]);

    log.lock().unwrap().clear();
    let mut pw_raw_only = Node::new(Role::PasswordInput);
    pw_raw_only.set_value("raw-secret-3");
    adapter.update(update(vec![(NodeId(2), pw_raw_only)]));
    assert!(text_changes(&log).is_empty());
}

#[test]
fn focused_initial_activation_registers_all_descendants_before_window_created_and_activates_window() {
    let child_ids: Vec<NodeId> = (1..=80).map(NodeId).collect();
    let mut root = with_children(Role::Window, &child_ids);
    root.set_label("Main Window");
    let mut nodes = Vec::with_capacity(81);
    nodes.push((NodeId(0), root));
    nodes.extend(child_ids.iter().map(|&id| (id, Node::new(Role::Button))));

    let log = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let _adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::clone(&log)),
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(42),
            kind: UpdateKind::Full,
        },
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );

    let signals = log.lock().unwrap();
    assert_eq!(signals.len(), 86);
    let registered: Vec<NodeId> = signals[..81]
        .iter()
        .map(|sig| match sig {
            TestSignal::RegisterInterfaces { id, interfaces } => {
                assert!(interfaces.contains(Interface::Accessible));
                *id
            }
            other => panic!("expected RegisterInterfaces before window creation, got {other:?}"),
        })
        .collect();
    assert_eq!(registered, (0..=80).map(NodeId).collect::<Vec<_>>());
    assert!(matches!(
        &signals[81],
        TestSignal::Event(Event::Object {
            target: NodeIdOrRoot::Root,
            event: ObjectEvent::ChildAdded(0, NodeId(0)),
        })
    ));
    assert!(matches!(
        &signals[82],
        TestSignal::Event(Event::Window {
            target: NodeId(0),
            name,
            event: WindowEvent::Activated,
        }) if name == "Main Window"
    ));
    assert!(matches!(
        &signals[83],
        TestSignal::Event(Event::Object {
            target: NodeIdOrRoot::Node(NodeId(0)),
            event: ObjectEvent::StateChanged(State::Active, true),
        })
    ));
    assert!(matches!(
        &signals[84],
        TestSignal::Event(Event::Object {
            target: NodeIdOrRoot::Root,
            event: ObjectEvent::ActiveDescendantChanged(NodeId(0)),
        })
    ));
    assert!(matches!(
        &signals[85],
        TestSignal::Event(Event::Object {
            target: NodeIdOrRoot::Node(NodeId(42)),
            event: ObjectEvent::StateChanged(State::Focused, true),
        })
    ));

    // Non-window roots register interfaces and focus without emitting window creation/activation.
    let dialog_log = Arc::new(Mutex::new(Vec::new()));
    let dialog_app = AppContext::new(None);
    let _dialog = TreeAdapter::new(
        next_adapter_id(),
        &dialog_app,
        EventSink::Test(Arc::clone(&dialog_log)),
        TreeUpdate {
            nodes: vec![
                (NodeId(0), with_children(Role::Dialog, &[NodeId(1)])),
                (NodeId(1), Node::new(Role::Button)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );
    let dialog_signals = dialog_log.lock().unwrap();
    assert_eq!(dialog_signals.len(), 3);
    assert!(matches!(
        &dialog_signals[2],
        TestSignal::Event(Event::Object {
            target: NodeIdOrRoot::Node(NodeId(1)),
            event: ObjectEvent::StateChanged(State::Focused, true),
        })
    ));
}

#[cfg(test)]
#[path = "adapter_subtree_tests.rs"]
mod adapter_subtree_tests;

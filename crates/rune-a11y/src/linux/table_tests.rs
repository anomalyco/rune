//! Unit tests for Linux AT-SPI2 `org.a11y.atspi.Table` resolution, D-Bus wire encoding,
//! interface advertisement (`Table` / `Grid` / `TreeGrid`), spanning cells, nested-table
//! scoping, and row selection actions.

use std::sync::{Arc, Mutex};

use rune_dbus::{Decoder, EncodedBody, Interface as DbusInterface, Value};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Action, ActionHandler, ActionRequest, Role};

use super::adapter::{EventSink, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext};
use super::interfaces::TableInterface;
use super::node::PlatformNode;
use super::wire::{Error, Interface, InterfaceSet, ObjectAddress, ObjectId, WindowBounds};

struct CaptureActions {
    actions: Arc<Mutex<Vec<ActionRequest>>>,
}

impl ActionHandler for CaptureActions {
    fn do_action(&mut self, request: ActionRequest) {
        self.actions.lock().unwrap().push(request);
    }
}

fn build_adapter(nodes: Vec<(NodeId, Node)>) -> (TreeAdapter, Arc<Mutex<Vec<ActionRequest>>>) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let adapter = TreeAdapter::new(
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
        Arc::new(ActionHandlerMutex::new(CaptureActions {
            actions: Arc::clone(&actions),
        })),
    );
    (adapter, actions)
}

fn make_cell(
    role: Role,
    label: &str,
    row: usize,
    col: usize,
    row_span: Option<usize>,
    col_span: Option<usize>,
) -> Node {
    let mut n = Node::new(role);
    n.set_label(label);
    n.set_row_index(row);
    n.set_column_index(col);
    if let Some(rs) = row_span {
        n.set_row_span(rs);
    }
    if let Some(cs) = col_span {
        n.set_column_span(cs);
    }
    n
}

fn call_empty(iface: &TableInterface, member: &str) -> EncodedBody {
    let mut dec = Decoder::new(&[], false, &[]);
    iface.dispatch(member, &mut dec).expect(member)
}

fn call_i32(iface: &TableInterface, member: &str, a: i32) -> EncodedBody {
    let encoded = EncodedBody::encode(&(a,)).expect("encode i32");
    let mut dec = Decoder::new(&encoded.bytes, false, &[]);
    iface.dispatch(member, &mut dec).expect(member)
}

fn call_i32_pair(iface: &TableInterface, member: &str, a: i32, b: i32) -> EncodedBody {
    let encoded = EncodedBody::encode(&(a, b)).expect("encode ii");
    let mut dec = Decoder::new(&encoded.bytes, false, &[]);
    iface.dispatch(member, &mut dec).expect(member)
}

#[test]
fn table_interface_advertised_for_table_grid_and_treegrid_only() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)]);
    let (adapter, _) = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), Node::new(Role::Table)),
        (NodeId(2), Node::new(Role::Grid)),
        (NodeId(3), Node::new(Role::TreeGrid)),
        (NodeId(4), Node::new(Role::Button)),
    ]);

    for id in [NodeId(1), NodeId(2), NodeId(3)] {
        let ifaces = adapter.platform_node(id).interfaces().unwrap();
        assert!(
            ifaces.contains(Interface::Table),
            "{id:?} must advertise Table"
        );
    }
    let btn = adapter.platform_node(NodeId(4));
    assert!(!btn.interfaces().unwrap().contains(Interface::Table));
    assert_eq!(btn.table_n_rows(), Err(Error::UnsupportedInterface));

    // Verify wire string in InterfaceSet encoding.
    let encoded = EncodedBody::encode(&(InterfaceSet::new(Interface::Table),)).unwrap();
    let mut dec = Decoder::new(&encoded.bytes, false, &[]);
    let len = dec.read_u32().unwrap();
    assert!(len > 0);
    assert_eq!(Interface::Table.as_dbus_name(), "org.a11y.atspi.Table");
}

#[test]
fn table_queries_spans_headers_nested_scoping_and_selection() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2)]);

    let mut caption = Node::new(Role::Label);
    caption.set_label("Inventory");

    let mut table = Node::new(Role::Grid);
    table.set_labelled_by(vec![NodeId(1)]);
    table.set_row_count(3);
    table.set_column_count(3);
    table.set_children(vec![NodeId(10), NodeId(20), NodeId(30)]);

    let mut r0 = Node::new(Role::Row);
    r0.set_row_index(0);
    r0.set_children(vec![NodeId(11), NodeId(12), NodeId(13)]);

    let mut r1 = Node::new(Role::Row);
    r1.set_row_index(1);
    r1.set_selected(false);
    r1.add_action(Action::Click);
    r1.set_children(vec![NodeId(21), NodeId(22)]);

    let mut r2 = Node::new(Role::Row);
    r2.set_row_index(2);
    r2.set_selected(true);
    r2.add_action(Action::Click);
    r2.set_children(vec![NodeId(31)]);

    // Cell (1, 1) spans 2 rows x 2 cols and contains a nested table that must stay isolated.
    let mut merged = make_cell(Role::GridCell, "Merged", 1, 1, Some(2), Some(2));
    merged.set_children(vec![NodeId(100)]);
    let mut nested = Node::new(Role::Table);
    nested.set_children(vec![NodeId(101)]);
    let mut nested_row = Node::new(Role::Row);
    nested_row.set_children(vec![NodeId(102)]);
    let nested_cell = make_cell(Role::Cell, "Inner", 0, 0, None, None);

    let (adapter, actions) = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), caption),
        (NodeId(2), table),
        (NodeId(10), r0),
        (
            NodeId(11),
            make_cell(Role::ColumnHeader, "Item", 0, 0, None, None),
        ),
        (
            NodeId(12),
            make_cell(Role::ColumnHeader, "Price", 0, 1, None, None),
        ),
        (
            NodeId(13),
            make_cell(Role::ColumnHeader, "Qty", 0, 2, None, None),
        ),
        (NodeId(20), r1),
        (
            NodeId(21),
            make_cell(Role::RowHeader, "Apples", 1, 0, None, None),
        ),
        (NodeId(22), merged),
        (NodeId(30), r2),
        (
            NodeId(31),
            make_cell(Role::RowHeader, "Pears", 2, 0, None, None),
        ),
        (NodeId(100), nested),
        (NodeId(101), nested_row),
        (NodeId(102), nested_cell),
    ]);

    let pn: PlatformNode = adapter.platform_node(NodeId(2));
    assert_eq!(pn.table_n_rows().unwrap(), 3);
    assert_eq!(pn.table_n_columns().unwrap(), 3);
    assert_eq!(pn.table_caption().unwrap(), Some(NodeId(1)));
    assert_eq!(pn.table_summary().unwrap(), None);

    // Coordinates & nested-table isolation (nested cell at 0,0 must not shadow outer Item header).
    assert_eq!(pn.table_accessible_at(0, 0).unwrap(), Some(NodeId(11)));
    assert_eq!(pn.table_accessible_at(1, 1).unwrap(), Some(NodeId(22)));
    assert_eq!(pn.table_accessible_at(2, 2).unwrap(), Some(NodeId(22)));
    assert_eq!(pn.table_accessible_at(-1, 0).unwrap(), None);
    assert_eq!(pn.table_accessible_at(0, 99).unwrap(), None);

    // Flat index <-> row/col and extents for merged cell.
    let idx = pn.table_index_at(2, 2).unwrap();
    assert_eq!(idx, pn.table_index_at(1, 1).unwrap());
    assert_eq!(pn.table_row_at_index(idx).unwrap(), 1);
    assert_eq!(pn.table_column_at_index(idx).unwrap(), 1);
    assert_eq!(pn.table_row_extent_at(2, 2).unwrap(), 2);
    assert_eq!(pn.table_column_extent_at(2, 2).unwrap(), 2);
    assert_eq!(pn.table_index_at(-1, 0).unwrap(), -1);
    assert_eq!(pn.table_row_at_index(-1).unwrap(), -1);
    assert_eq!(pn.table_column_at_index(999).unwrap(), -1);
    assert_eq!(pn.table_row_extent_at(9, 9).unwrap(), 0);
    assert_eq!(pn.table_column_extent_at(-1, -1).unwrap(), 0);
    assert_eq!(
        pn.table_row_column_extents_at_index(idx).unwrap(),
        (true, 1, 1, 2, 2, false)
    );
    assert_eq!(
        pn.table_row_column_extents_at_index(999).unwrap(),
        (false, -1, -1, 0, 0, false)
    );

    // Headers and fallback descriptions.
    assert_eq!(pn.table_column_header(1).unwrap(), Some(NodeId(12)));
    assert_eq!(pn.table_row_header(2).unwrap(), Some(NodeId(31)));
    assert_eq!(pn.table_column_header(-1).unwrap(), None);
    assert_eq!(pn.table_row_description(1).unwrap(), "Apples");
    assert_eq!(pn.table_column_description(1).unwrap(), "Price");
    assert_eq!(pn.table_row_description(99).unwrap(), "");

    // Row/cell selection and actions.
    assert_eq!(pn.table_selected_rows().unwrap(), vec![2]);
    assert_eq!(pn.table_n_selected_rows().unwrap(), 1);
    assert!(pn.table_is_row_selected(2).unwrap());
    assert!(!pn.table_is_row_selected(1).unwrap());
    assert!(pn.table_is_selected(2, 0).unwrap());
    assert!(pn.table_is_selected(2, 2).unwrap());
    assert!(!pn.table_is_selected(1, 0).unwrap());
    assert!(pn.table_selected_columns().unwrap().is_empty());
    assert!(!pn.table_is_column_selected(0).unwrap());
    assert!(!pn.table_add_column_selection(0).unwrap());
    assert!(!pn.table_remove_column_selection(0).unwrap());

    // Already-selected row returns true without clicking; unselected selectable row clicks.
    assert!(pn.table_add_row_selection(2).unwrap());
    assert!(actions.lock().unwrap().is_empty());
    assert!(pn.table_add_row_selection(1).unwrap());
    assert_eq!(actions.lock().unwrap().len(), 1);
    assert_eq!(actions.lock().unwrap()[0].action, Action::Click);
    assert!(pn.table_remove_row_selection(2).unwrap());
    assert_eq!(actions.lock().unwrap().len(), 2);
    assert!(!pn.table_add_row_selection(0).unwrap());

    // Nested table infers its own 1x1 dimensions when row_count/column_count are unset.
    let nested_pn = adapter.platform_node(NodeId(100));
    assert_eq!(nested_pn.table_n_rows().unwrap(), 1);
    assert_eq!(nested_pn.table_n_columns().unwrap(), 1);
    assert_eq!(
        nested_pn.table_accessible_at(0, 0).unwrap(),
        Some(NodeId(102))
    );

    // D-Bus property and wire-dispatch checks (exact AT-SPI2 signatures).
    let iface = TableInterface::new(":1.42".to_string(), pn);
    assert_eq!(iface.name(), "org.a11y.atspi.Table");
    assert_eq!(iface.get_property("NRows").unwrap().unwrap(), Value::I32(3));
    assert_eq!(
        iface.get_property("NColumns").unwrap().unwrap(),
        Value::I32(3)
    );
    assert_eq!(
        iface.get_property("NSelectedRows").unwrap().unwrap(),
        Value::I32(1)
    );
    assert_eq!(
        iface.get_property("NSelectedColumns").unwrap().unwrap(),
        Value::I32(0)
    );
    let cap_val = iface.get_property("Caption").unwrap().unwrap();
    let want_cap = ObjectId::Node {
        adapter: adapter.id(),
        node: NodeId(1),
    }
    .to_address(":1.42");
    assert_eq!(cap_val, Value::from(want_cap));
    assert_eq!(
        iface.get_property("Summary").unwrap().unwrap(),
        Value::from(ObjectAddress::null())
    );
    assert_eq!(
        iface.expected_method_signature("GetAccessibleAt"),
        Some("ii")
    );
    assert_eq!(
        iface.expected_method_signature("GetRowColumnExtentsAtIndex"),
        Some("i")
    );
    assert_eq!(iface.expected_method_signature("GetSelectedRows"), Some(""));

    let ext_body = call_i32(&iface, "GetRowColumnExtentsAtIndex", idx);
    assert_eq!(ext_body.signature.as_str(), "biiiib");
    let acc_body = call_i32_pair(&iface, "GetAccessibleAt", 0, 0);
    assert_eq!(acc_body.signature.as_str(), "(so)");
    let rows_body = call_empty(&iface, "GetSelectedRows");
    assert_eq!(rows_body.signature.as_str(), "ai");
}

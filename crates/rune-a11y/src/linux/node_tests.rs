//! Node-level AT-SPI2 tests: item-first `size_of_set`, heading `level`, `aria-current`,
//! custom actions + `do_action`, scoped `TableCell` headers/spans, and `invalid:spelling`.

use std::sync::{Arc, Mutex};

use rune_dbus::{Interface as DbusInterface, Value};

use crate::geometry::Rect;
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{
    Action, ActionData, ActionHandler, ActionRequest, AriaCurrent, CustomAction, Role,
    TextPosition, TextSelection,
};
use crate::tree::{A11yTree, NodeRef};

use super::adapter::{EventSink, TestSignal, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext};
use super::interfaces::ValueInterface;
use super::node::PlatformNode;
use super::wire::{Error, Event, Interface, NodeIdOrRoot, ObjectEvent, Property, WindowBounds};
use super::wrapper::NodeWrapper;

struct CaptureActions {
    actions: Arc<Mutex<Vec<ActionRequest>>>,
}

impl ActionHandler for CaptureActions {
    fn do_action(&mut self, request: ActionRequest) {
        self.actions.lock().unwrap().push(request);
    }
}

fn build_adapter_with_actions(
    nodes: Vec<(NodeId, Node)>,
) -> (TreeAdapter, Arc<Mutex<Vec<ActionRequest>>>) {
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

fn build_adapter(nodes: Vec<(NodeId, Node)>) -> TreeAdapter {
    build_adapter_with_actions(nodes).0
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

fn header_keys(adapter: &TreeAdapter, ids: Vec<NodeId>) -> Vec<String> {
    ids.into_iter()
        .map(|id| adapter.platform_node(id).accessible_id().unwrap())
        .collect()
}

fn make_cell(
    role: Role,
    key: &str,
    row: Option<usize>,
    col: Option<usize>,
    row_span: Option<usize>,
    col_span: Option<usize>,
) -> Node {
    let mut n = Node::new(role);
    n.set_author_id(key);
    if let Some(r) = row {
        n.set_row_index(r);
    }
    if let Some(c) = col {
        n.set_column_index(c);
    }
    if let Some(rs) = row_span {
        n.set_row_span(rs);
    }
    if let Some(cs) = col_span {
        n.set_column_span(cs);
    }
    n
}

fn find_ref<'a>(node: NodeRef<'a>, key: &str) -> Option<NodeRef<'a>> {
    if node.author_id() == Some(key) {
        return Some(node);
    }
    node.children().find_map(|c| find_ref(c, key))
}

#[test]
fn item_size_of_set_overrides_container_without_leaking_onto_containers() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(6), NodeId(8), NodeId(10)]);

    let mut tree = Node::new(Role::Tree);
    tree.set_author_id("tree");
    tree.set_size_of_set(2);
    tree.set_children(vec![NodeId(2), NodeId(3)]);

    let mut level1 = Node::new(Role::TreeItem);
    level1.set_author_id("level1");
    level1.set_level(0);
    level1.set_position_in_set(0);
    level1.set_size_of_set(2);

    let mut level2 = Node::new(Role::TreeItem);
    level2.set_author_id("level2");
    level2.set_level(1);
    level2.set_position_in_set(2);
    level2.set_size_of_set(3);

    let mut listbox = Node::new(Role::ListBox);
    listbox.set_author_id("listbox");
    listbox.set_size_of_set(4);
    listbox.set_children(vec![NodeId(7)]);

    let mut option = Node::new(Role::ListBoxOption);
    option.set_author_id("option");
    option.set_position_in_set(1);

    let mut treegrid = Node::new(Role::TreeGrid);
    treegrid.set_author_id("treegrid");
    treegrid.set_size_of_set(2);
    treegrid.set_children(vec![NodeId(9)]);

    let mut row = Node::new(Role::Row);
    row.set_author_id("row");
    row.set_level(1);
    row.set_position_in_set(0);
    row.set_size_of_set(5);

    let mut group = Node::new(Role::Group);
    group.set_author_id("group");
    group.set_size_of_set(3);

    let update = TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), tree),
            (NodeId(2), level1),
            (NodeId(3), level2),
            (NodeId(6), listbox),
            (NodeId(7), option),
            (NodeId(8), treegrid),
            (NodeId(9), row),
            (NodeId(10), group),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    };
    let t = A11yTree::new(update, false);
    let attrs = |key: &str| {
        let node = find_ref(t.root(), key).unwrap();
        NodeWrapper(&node).attributes()
    };

    assert_eq!(attrs("tree").get("setsize"), None);
    assert_eq!(attrs("level1").get("setsize").map(String::as_str), Some("2"));
    assert_eq!(attrs("level2").get("setsize").map(String::as_str), Some("3"));
    assert_eq!(attrs("level2").get("posinset").map(String::as_str), Some("3"));
    assert_eq!(attrs("listbox").get("setsize"), None);
    assert_eq!(attrs("option").get("setsize").map(String::as_str), Some("4"));
    assert_eq!(attrs("treegrid").get("setsize"), None);
    assert_eq!(attrs("row").get("setsize").map(String::as_str), Some("5"));
    assert_eq!(attrs("group").get("setsize"), None);
}

#[test]
fn a_heading_reports_its_level_and_aria_default_and_other_roles_none() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)]);
    let mut h1 = Node::new(Role::Heading);
    h1.set_author_id("h1");
    h1.set_level(0);
    let mut h6 = Node::new(Role::Heading);
    h6.set_author_id("h6");
    h6.set_level(5);
    let mut plain = Node::new(Role::Heading);
    plain.set_author_id("plain");
    let mut item = Node::new(Role::TreeItem);
    item.set_author_id("item");
    item.set_level(1);

    let t = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), h1),
                (NodeId(2), h6),
                (NodeId(3), plain),
                (NodeId(4), item),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    let attrs = |key: &str| {
        let node = t.root().children().find(|c| c.author_id() == Some(key)).unwrap();
        NodeWrapper(&node).attributes()
    };
    assert_eq!(attrs("h1").get("level").map(String::as_str), Some("1"));
    assert_eq!(attrs("h6").get("level").map(String::as_str), Some("6"));
    assert_eq!(attrs("plain").get("level").map(String::as_str), Some("2"));
    assert_eq!(attrs("item").get("level"), None);
}

#[test]
fn aria_current_maps_to_atspi_current_attribute_and_omits_false() {
    let cases = [
        ("none", None, None),
        ("false", Some(AriaCurrent::False), None),
        ("page", Some(AriaCurrent::Page), Some("page")),
        ("step", Some(AriaCurrent::Step), Some("step")),
        ("location", Some(AriaCurrent::Location), Some("location")),
        ("date", Some(AriaCurrent::Date), Some("date")),
        ("time", Some(AriaCurrent::Time), Some("time")),
        ("true", Some(AriaCurrent::True), Some("true")),
    ];
    let mut root = Node::new(Role::Window);
    root.set_children((1..=cases.len()).map(|i| NodeId(i as u64)).collect::<Vec<_>>());
    let mut nodes = vec![(NodeId(0), root)];
    for (idx, (key, cur, _)) in cases.iter().enumerate() {
        let mut n = Node::new(Role::Link);
        n.set_author_id(*key);
        if let Some(cur) = *cur {
            n.set_aria_current(cur);
        }
        nodes.push((NodeId((idx + 1) as u64), n));
    }
    let t = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    for (key, _, expected) in cases {
        let node = t.root().children().find(|c| c.author_id() == Some(key)).unwrap();
        let attrs = NodeWrapper(&node).attributes();
        assert_eq!(attrs.get("current").map(String::as_str), expected, "mismatch for {key}");
    }
}

#[test]
fn custom_actions_exposed_and_dispatched_on_atspi_action_interface() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2)]);

    let mut row = Node::new(Role::Article);
    row.set_author_id("row");
    row.add_action(Action::CustomAction);
    row.set_custom_actions(vec![
        CustomAction { id: 10, description: "Open".into() },
        CustomAction { id: 20, description: "More".into() },
    ]);

    let mut btn = Node::new(Role::Button);
    btn.set_author_id("btn");
    btn.add_action(Action::Click);
    btn.add_action(Action::CustomAction);
    btn.set_custom_actions(vec![
        CustomAction { id: 30, description: "Pin".into() },
    ]);

    let (adapter, actions) = build_adapter_with_actions(vec![
        (NodeId(0), root),
        (NodeId(1), row),
        (NodeId(2), btn),
    ]);

    let row_node = node_by_key(&adapter, "row");
    assert!(row_node.interfaces().unwrap().contains(Interface::Action));
    assert_eq!(row_node.n_actions().unwrap(), 2);
    assert_eq!(row_node.action_name(0).unwrap(), "Open");
    assert_eq!(row_node.action_name(1).unwrap(), "More");
    assert_eq!(row_node.action_name(2).unwrap(), "");
    assert!(row_node.do_action(1).unwrap());
    assert!(!row_node.do_action(2).unwrap());

    let btn_node = node_by_key(&adapter, "btn");
    assert_eq!(btn_node.n_actions().unwrap(), 2);
    assert_eq!(btn_node.action_name(0).unwrap(), "click");
    assert_eq!(btn_node.action_name(1).unwrap(), "Pin");
    assert_eq!(btn_node.action_name(-1).unwrap(), "");
    assert!(btn_node.do_action(0).unwrap());
    assert!(btn_node.do_action(1).unwrap());

    let recorded = actions.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].action, Action::CustomAction);
    assert_eq!(recorded[0].data, Some(ActionData::CustomAction(20)));
    assert_eq!(recorded[1].action, Action::Click);
    assert_eq!(recorded[2].action, Action::CustomAction);
    assert_eq!(recorded[2].data, Some(ActionData::CustomAction(30)));
}

#[test]
fn table_cell_headers_resolve_regular_table_and_exclude_self() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut table = Node::new(Role::Table);
    table.set_author_id("table");
    table.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);

    let mut r0 = Node::new(Role::Row);
    r0.set_children(vec![NodeId(10), NodeId(11), NodeId(12)]);
    let mut r1 = Node::new(Role::Row);
    r1.set_children(vec![NodeId(20), NodeId(21), NodeId(22)]);
    let mut r2 = Node::new(Role::Row);
    r2.set_children(vec![NodeId(30), NodeId(31), NodeId(32)]);

    let adapter = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), table),
        (NodeId(2), r0),
        (NodeId(3), r1),
        (NodeId(4), r2),
        (NodeId(10), make_cell(Role::ColumnHeader, "h_item", Some(0), Some(0), None, None)),
        (NodeId(11), make_cell(Role::ColumnHeader, "h_price", Some(0), Some(1), None, None)),
        (NodeId(12), make_cell(Role::ColumnHeader, "h_qty", Some(0), Some(2), None, None)),
        (NodeId(20), make_cell(Role::RowHeader, "r_apples", Some(1), Some(0), None, None)),
        (NodeId(21), make_cell(Role::Cell, "c_apple_price", Some(1), Some(1), None, None)),
        (NodeId(22), make_cell(Role::Cell, "c_apple_qty", Some(1), Some(2), None, None)),
        (NodeId(30), make_cell(Role::RowHeader, "r_pears", Some(2), Some(0), None, None)),
        (NodeId(31), make_cell(Role::GridCell, "c_pear_price", Some(2), Some(1), None, None)),
        (NodeId(32), make_cell(Role::GridCell, "c_pear_qty", Some(2), Some(2), None, None)),
    ]);

    let table_node = node_by_key(&adapter, "table");
    let apple_price = node_by_key(&adapter, "c_apple_price");
    assert!(apple_price.interfaces().unwrap().contains(Interface::TableCell));
    assert_eq!(apple_price.table_cell_table().unwrap(), Some(table_node.id()));
    assert_eq!(
        header_keys(&adapter, apple_price.table_cell_column_header_cells().unwrap()),
        vec!["h_price"]
    );
    assert_eq!(
        header_keys(&adapter, apple_price.table_cell_row_header_cells().unwrap()),
        vec!["r_apples"]
    );

    let pear_qty = node_by_key(&adapter, "c_pear_qty");
    assert_eq!(
        header_keys(&adapter, pear_qty.table_cell_column_header_cells().unwrap()),
        vec!["h_qty"]
    );
    assert_eq!(
        header_keys(&adapter, pear_qty.table_cell_row_header_cells().unwrap()),
        vec!["r_pears"]
    );

    let h_price = node_by_key(&adapter, "h_price");
    assert!(h_price.table_cell_column_header_cells().unwrap().is_empty());
    assert!(h_price.table_cell_row_header_cells().unwrap().is_empty());

    let r_apples = node_by_key(&adapter, "r_apples");
    assert_eq!(
        header_keys(&adapter, r_apples.table_cell_column_header_cells().unwrap()),
        vec!["h_item"]
    );
    assert!(r_apples.table_cell_row_header_cells().unwrap().is_empty());
}

#[test]
fn table_cell_headers_resolve_spanned_headers_and_merged_cells() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut table = Node::new(Role::Table);
    table.set_author_id("table");
    table.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6), NodeId(7)]);

    let mut r0 = Node::new(Role::Row);
    r0.set_children(vec![NodeId(10), NodeId(11)]);
    let mut r1 = Node::new(Role::Row);
    r1.set_children(vec![NodeId(12), NodeId(13)]);
    let mut r2 = Node::new(Role::Row);
    r2.set_children(vec![NodeId(20), NodeId(21), NodeId(22)]);
    let mut r3 = Node::new(Role::Row);
    r3.set_children(vec![NodeId(23)]);
    let mut r4 = Node::new(Role::Row);
    r4.set_children(vec![NodeId(30), NodeId(31)]);
    let mut r5 = Node::new(Role::Row);
    r5.set_children(vec![NodeId(32)]);

    let adapter = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), table),
        (NodeId(2), r0),
        (NodeId(3), r1),
        (NodeId(4), r2),
        (NodeId(5), r3),
        (NodeId(6), r4),
        (NodeId(7), r5),
        (NodeId(10), make_cell(Role::ColumnHeader, "corner", Some(0), Some(0), Some(2), None)),
        (NodeId(11), make_cell(Role::ColumnHeader, "sales", Some(0), Some(1), None, Some(2))),
        (NodeId(12), make_cell(Role::ColumnHeader, "q1", Some(1), Some(1), None, None)),
        (NodeId(13), make_cell(Role::ColumnHeader, "q2", Some(1), Some(2), None, None)),
        (NodeId(20), make_cell(Role::RowHeader, "region_east", Some(2), Some(0), Some(2), None)),
        (NodeId(21), make_cell(Role::Cell, "east_q1", Some(2), Some(1), None, None)),
        (NodeId(22), make_cell(Role::Cell, "east_q2", Some(2), Some(2), None, None)),
        (NodeId(23), make_cell(Role::Cell, "east_total", Some(3), Some(1), None, Some(2))),
        (NodeId(30), make_cell(Role::RowHeader, "west_a", Some(4), Some(0), None, None)),
        (NodeId(31), make_cell(Role::Cell, "west_merged", Some(4), Some(1), Some(2), None)),
        (NodeId(32), make_cell(Role::RowHeader, "west_b", Some(5), Some(0), None, None)),
    ]);

    let east_q1 = node_by_key(&adapter, "east_q1");
    assert_eq!(header_keys(&adapter, east_q1.table_cell_column_header_cells().unwrap()), vec!["sales", "q1"]);
    assert_eq!(header_keys(&adapter, east_q1.table_cell_row_header_cells().unwrap()), vec!["region_east"]);

    let east_total = node_by_key(&adapter, "east_total");
    assert_eq!(east_total.table_cell_position().unwrap(), (3, 1));
    assert_eq!(east_total.table_cell_span().unwrap(), (1, 2));
    assert_eq!(header_keys(&adapter, east_total.table_cell_column_header_cells().unwrap()), vec!["sales", "q1", "q2"]);
    assert_eq!(header_keys(&adapter, east_total.table_cell_row_header_cells().unwrap()), vec!["region_east"]);

    let west_merged = node_by_key(&adapter, "west_merged");
    assert_eq!(header_keys(&adapter, west_merged.table_cell_column_header_cells().unwrap()), vec!["sales", "q1"]);
    assert_eq!(header_keys(&adapter, west_merged.table_cell_row_header_cells().unwrap()), vec!["west_a", "west_b"]);

    let sales = node_by_key(&adapter, "sales");
    assert!(sales.table_cell_column_header_cells().unwrap().is_empty());
    let q1 = node_by_key(&adapter, "q1");
    assert_eq!(header_keys(&adapter, q1.table_cell_column_header_cells().unwrap()), vec!["sales"]);
    let region_east = node_by_key(&adapter, "region_east");
    assert_eq!(header_keys(&adapter, region_east.table_cell_column_header_cells().unwrap()), vec!["corner"]);
    assert!(region_east.table_cell_row_header_cells().unwrap().is_empty());
}

#[test]
fn table_cell_headers_do_not_cross_nested_tables() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut outer = Node::new(Role::Grid);
    outer.set_author_id("outer_grid");
    outer.set_children(vec![NodeId(2), NodeId(3)]);

    let mut or0 = Node::new(Role::Row);
    or0.set_children(vec![NodeId(10), NodeId(11)]);
    let mut or1 = Node::new(Role::Row);
    or1.set_children(vec![NodeId(12), NodeId(13)]);

    let mut outer_host = make_cell(Role::GridCell, "outer_host", Some(1), Some(1), None, None);
    outer_host.set_children(vec![NodeId(100)]);

    let mut inner = Node::new(Role::TreeGrid);
    inner.set_author_id("inner_treegrid");
    inner.set_children(vec![NodeId(101), NodeId(102)]);

    let mut ir0 = Node::new(Role::Row);
    ir0.set_children(vec![NodeId(110), NodeId(111)]);
    let mut ir1 = Node::new(Role::Row);
    ir1.set_children(vec![NodeId(112), NodeId(113)]);

    let adapter = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), outer),
        (NodeId(2), or0),
        (NodeId(3), or1),
        (NodeId(10), make_cell(Role::ColumnHeader, "outer_c0", Some(0), Some(0), None, None)),
        (NodeId(11), make_cell(Role::ColumnHeader, "outer_c1", Some(0), Some(1), None, None)),
        (NodeId(12), make_cell(Role::RowHeader, "outer_r1", Some(1), Some(0), None, None)),
        (NodeId(13), outer_host),
        (NodeId(100), inner),
        (NodeId(101), ir0),
        (NodeId(102), ir1),
        (NodeId(110), make_cell(Role::ColumnHeader, "inner_c0", Some(0), Some(0), None, None)),
        (NodeId(111), make_cell(Role::ColumnHeader, "inner_c1", Some(0), Some(1), None, None)),
        (NodeId(112), make_cell(Role::RowHeader, "inner_r1", Some(1), Some(0), None, None)),
        (NodeId(113), make_cell(Role::GridCell, "inner_val", Some(1), Some(1), None, None)),
    ]);

    let outer_cell = node_by_key(&adapter, "outer_host");
    assert_eq!(header_keys(&adapter, outer_cell.table_cell_column_header_cells().unwrap()), vec!["outer_c1"]);
    assert_eq!(header_keys(&adapter, outer_cell.table_cell_row_header_cells().unwrap()), vec!["outer_r1"]);

    let inner_cell = node_by_key(&adapter, "inner_val");
    assert_eq!(header_keys(&adapter, inner_cell.table_cell_column_header_cells().unwrap()), vec!["inner_c1"]);
    assert_eq!(header_keys(&adapter, inner_cell.table_cell_row_header_cells().unwrap()), vec!["inner_r1"]);
}

#[test]
fn table_cell_headers_handle_missing_explicit_indices_and_non_table_cells() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(50), NodeId(51)]);
    let mut table = Node::new(Role::Table);
    table.set_author_id("implicit_table");
    table.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);

    let mut r0 = Node::new(Role::Row);
    r0.set_children(vec![NodeId(10), NodeId(11)]);
    let mut r1 = Node::new(Role::Row);
    r1.set_children(vec![NodeId(20), NodeId(21), NodeId(22)]);
    let mut r2 = Node::new(Role::Row);
    r2.set_children(vec![NodeId(30), NodeId(31)]);

    let mut v3 = make_cell(Role::Cell, "v3", None, None, None, None);
    v3.set_children(vec![NodeId(32)]);
    let mut inner_btn = Node::new(Role::Button);
    inner_btn.set_author_id("inner_btn");

    let mut outside_btn = Node::new(Role::Button);
    outside_btn.set_author_id("outside_btn");
    let orphan_cell = make_cell(Role::Cell, "orphan_cell", Some(0), Some(0), None, None);

    let adapter = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), table),
        (NodeId(2), r0),
        (NodeId(3), r1),
        (NodeId(4), r2),
        (NodeId(10), make_cell(Role::ColumnHeader, "h_cat", None, None, None, None)),
        (NodeId(11), make_cell(Role::ColumnHeader, "h_vals", None, None, None, Some(2))),
        (NodeId(20), make_cell(Role::RowHeader, "r_group", None, None, Some(2), None)),
        (NodeId(21), make_cell(Role::Cell, "v1", None, None, None, None)),
        (NodeId(22), make_cell(Role::Cell, "v2", None, None, None, None)),
        (NodeId(30), v3),
        (NodeId(31), make_cell(Role::Cell, "v4", None, None, None, None)),
        (NodeId(32), inner_btn),
        (NodeId(50), outside_btn),
        (NodeId(51), orphan_cell),
    ]);

    let v1_node = node_by_key(&adapter, "v1");
    assert_eq!(header_keys(&adapter, v1_node.table_cell_column_header_cells().unwrap()), vec!["h_vals"]);
    assert_eq!(header_keys(&adapter, v1_node.table_cell_row_header_cells().unwrap()), vec!["r_group"]);

    let v3_node = node_by_key(&adapter, "v3");
    assert_eq!(header_keys(&adapter, v3_node.table_cell_column_header_cells().unwrap()), vec!["h_vals"]);
    assert_eq!(header_keys(&adapter, v3_node.table_cell_row_header_cells().unwrap()), vec!["r_group"]);

    for key in ["inner_btn", "outside_btn", "orphan_cell"] {
        let n = node_by_key(&adapter, key);
        assert!(n.table_cell_column_header_cells().unwrap().is_empty(), "{key}");
        assert!(n.table_cell_row_header_cells().unwrap().is_empty(), "{key}");
    }
    assert_eq!(node_by_key(&adapter, "orphan_cell").table_cell_table().unwrap(), None);
}

#[test]
fn text_attribute_value_reports_invalid_spelling_for_misspelled_and_clean_runs() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2)]);

    let mut short_field = Node::new(Role::MultilineTextInput);
    short_field.set_author_id("short_field");
    short_field.set_value("Hello wrnog world");
    short_field.set_children(vec![NodeId(10), NodeId(11), NodeId(12)]);
    short_field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(10), character_index: 0 },
        focus: TextPosition { node: NodeId(10), character_index: 0 },
    });

    let make_run = |text: &str, x0: f64, is_err: bool, prev: Option<NodeId>, next: Option<NodeId>| {
        let mut run = Node::new(Role::TextRun);
        run.set_value(text);
        let lengths: Vec<u8> = text.chars().map(|c| c.len_utf8() as u8).collect();
        let positions: Vec<f32> = (0..lengths.len()).map(|k| k as f32 * 8.0).collect();
        let widths: Vec<f32> = vec![8.0; lengths.len()];
        run.set_bounds(Rect::new(x0, 0.0, x0 + lengths.len() as f64 * 8.0, 16.0));
        run.set_character_lengths(lengths);
        run.set_character_positions(positions);
        run.set_character_widths(widths);
        run.set_word_starts(vec![0]);
        if is_err {
            run.set_is_spelling_error();
        }
        if let Some(p) = prev {
            run.set_previous_on_line(p);
        }
        if let Some(n) = next {
            run.set_next_on_line(n);
        }
        run
    };

    let mut long_field = Node::new(Role::MultilineTextInput);
    long_field.set_author_id("long_field");
    long_field.set_value("Hello wrnog world");
    long_field.set_children(vec![NodeId(20)]);
    long_field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(2), character_index: 0 },
        focus: TextPosition { node: NodeId(2), character_index: 0 },
    });
    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name("\x1frune-lines");
    lbox.set_author_id("1234:0");
    lbox.set_children(vec![NodeId(21), NodeId(22), NodeId(23)]);

    let make_long_seg =
        |start: usize, end: usize, x0: f64, is_err: bool, prev: Option<NodeId>, next: Option<NodeId>| {
            let mut ln = Node::new(Role::GenericContainer);
            ln.set_class_name("\x1frune-line");
            ln.set_author_id(format!("{start}:{end}"));
            let len = end - start;
            ln.set_bounds(Rect::new(x0, 0.0, x0 + len as f64 * 8.0, 16.0));
            ln.set_character_lengths(vec![1; len]);
            ln.set_character_positions((0..len).map(|k| k as f32 * 8.0).collect::<Vec<_>>());
            ln.set_character_widths(vec![8.0; len]);
            if is_err {
                ln.set_is_spelling_error();
            }
            if let Some(p) = prev {
                ln.set_previous_on_line(p);
            }
            if let Some(n) = next {
                ln.set_next_on_line(n);
            }
            ln
        };

    let adapter = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), short_field),
        (NodeId(10), make_run("Hello ", 0.0, false, None, Some(NodeId(11)))),
        (NodeId(11), make_run("wrnog", 48.0, true, Some(NodeId(10)), Some(NodeId(12)))),
        (NodeId(12), make_run(" world", 88.0, false, Some(NodeId(11)), None)),
        (NodeId(2), long_field),
        (NodeId(20), lbox),
        (NodeId(21), make_long_seg(0, 6, 0.0, false, None, Some(NodeId(22)))),
        (NodeId(22), make_long_seg(6, 11, 48.0, true, Some(NodeId(21)), Some(NodeId(23)))),
        (NodeId(23), make_long_seg(11, 17, 88.0, false, Some(NodeId(22)), None)),
    ]);

    for key in ["short_field", "long_field"] {
        let field = node_by_key(&adapter, key);
        assert_eq!(field.text_attribute_value(0, "invalid").unwrap(), "", "{key} clean start");
        assert_eq!(field.text_attribute_value(5, "invalid").unwrap(), "", "{key} clean end");
        assert_eq!(field.text_attribute_value(6, "invalid").unwrap(), "spelling", "{key} misspelled start");
        assert_eq!(field.text_attribute_value(10, "invalid").unwrap(), "spelling", "{key} misspelled end");
        assert_eq!(field.text_attribute_value(11, "invalid").unwrap(), "", "{key} trailing clean");
        assert_eq!(field.text_attribute_value(17, "invalid").unwrap(), "", "{key} doc end");
        assert!(matches!(field.text_attribute_value(99, "invalid"), Err(Error::IndexOutOfRange)));
    }
}
#[test]
fn locale_and_language_text_attribute_reflect_node_and_runs() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut field = Node::new(Role::MultilineTextInput);
    field.set_author_id("lang_field");
    field.set_language("en");
    field.set_value("Hi monde");
    field.set_children(vec![NodeId(10), NodeId(11)]);
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(10), character_index: 0 },
        focus: TextPosition { node: NodeId(10), character_index: 0 },
    });

    let mut r0 = Node::new(Role::TextRun);
    r0.set_value("Hi ");
    r0.set_character_lengths(vec![1; 3]);
    r0.set_character_positions(vec![0.0, 8.0, 16.0]);
    r0.set_character_widths(vec![8.0; 3]);
    r0.set_bounds(Rect::new(0.0, 0.0, 24.0, 16.0));
    r0.set_next_on_line(NodeId(11));

    let mut r1 = Node::new(Role::TextRun);
    r1.set_value("monde");
    r1.set_language("fr");
    r1.set_character_lengths(vec![1; 5]);
    r1.set_character_positions(vec![0.0, 8.0, 16.0, 24.0, 32.0]);
    r1.set_character_widths(vec![8.0; 5]);
    r1.set_bounds(Rect::new(24.0, 0.0, 64.0, 16.0));
    r1.set_previous_on_line(NodeId(10));

    let adapter = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), field),
        (NodeId(10), r0),
        (NodeId(11), r1),
    ]);
    let node = node_by_key(&adapter, "lang_field");
    assert_eq!(node.locale().unwrap(), "en");
    assert_eq!(node.default_text_attributes().unwrap().get("language").map(String::as_str), Some("en"));
    assert_eq!(node.text_attribute_value(0, "language").unwrap(), "en");
    assert_eq!(node.text_attribute_value(3, "language").unwrap(), "fr");
    let (attrs, start, end) = node.text_attributes(3).unwrap();
    assert_eq!(attrs.get("language").map(String::as_str), Some("fr"));
    assert_eq!((start, end), (3, 8));
}

#[test]
fn locale_and_language_attribute_respect_empty_reset_under_ancestor() {
    let mut root = Node::new(Role::Window);
    root.set_language("fr");
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);

    let mut inh = Node::new(Role::Label);
    inh.set_author_id("inh");

    let mut clr = Node::new(Role::Label);
    clr.set_author_id("clr");
    clr.set_language("");

    let mut field = Node::new(Role::MultilineTextInput);
    field.set_author_id("fld");
    field.set_value("Hi ok");
    field.set_children(vec![NodeId(10), NodeId(11)]);
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(10), character_index: 0 },
        focus: TextPosition { node: NodeId(10), character_index: 0 },
    });

    let mut r0 = Node::new(Role::TextRun);
    r0.set_value("Hi ");
    r0.set_character_lengths(vec![1; 3]);
    r0.set_character_positions(vec![0.0, 8.0, 16.0]);
    r0.set_character_widths(vec![8.0; 3]);
    r0.set_bounds(Rect::new(0.0, 0.0, 24.0, 16.0));
    r0.set_next_on_line(NodeId(11));

    let mut r1 = Node::new(Role::TextRun);
    r1.set_value("ok");
    r1.set_language("");
    r1.set_character_lengths(vec![1; 2]);
    r1.set_character_positions(vec![0.0, 8.0]);
    r1.set_character_widths(vec![8.0; 2]);
    r1.set_bounds(Rect::new(24.0, 0.0, 40.0, 16.0));
    r1.set_previous_on_line(NodeId(10));

    let adapter = build_adapter(vec![
        (NodeId(0), root),
        (NodeId(1), inh),
        (NodeId(2), clr),
        (NodeId(3), field),
        (NodeId(10), r0),
        (NodeId(11), r1),
    ]);
    assert_eq!(node_by_key(&adapter, "inh").locale().unwrap(), "fr");
    assert_eq!(node_by_key(&adapter, "clr").locale().unwrap(), "");
    let fld = node_by_key(&adapter, "fld");
    assert_eq!(fld.text_attribute_value(0, "language").unwrap(), "fr");
    assert_eq!(fld.text_attribute_value(3, "language").unwrap(), "");
    assert!(!fld.text_attributes(3).unwrap().0.contains_key("language"));
}

#[test]
fn overflow_non_finite_value_and_readonly_or_disabled_guards() {
    let mk = |role, f: fn(&mut Node)| {
        let mut n = Node::new(role);
        f(&mut n);
        n
    };
    let mut root = Node::new(Role::Window);
    root.set_children((1..=14).map(NodeId).collect::<Vec<_>>());
    let (adapter, actions) = build_adapter_with_actions(vec![
        (NodeId(0), root),
        (NodeId(1), mk(Role::ListItem, |n| n.set_position_in_set(usize::MAX))),
        (NodeId(2), mk(Role::ListItem, |n| n.set_position_in_set(0))),
        (NodeId(3), mk(Role::Heading, |n| n.set_level(usize::MAX))),
        (NodeId(4), Node::new(Role::Heading)),
        (NodeId(5), mk(Role::Slider, |n| {
            n.set_numeric_value(f64::NAN);
            n.set_min_numeric_value(f64::NEG_INFINITY);
            n.set_max_numeric_value(f64::INFINITY);
            n.set_numeric_value_step(f64::NAN);
        })),
        (NodeId(6), mk(Role::Slider, |n| n.set_numeric_value(f64::INFINITY))),
        (NodeId(7), Node::new(Role::Button)),
        (NodeId(8), mk(Role::Slider, |n| {
            n.set_numeric_value(5.0);
            n.set_min_numeric_value(0.0);
            n.set_max_numeric_value(10.0);
            n.set_numeric_value_step(0.5);
        })),
        (NodeId(9), mk(Role::Slider, |n| { n.set_numeric_value(5.0); n.set_read_only(); })),
        (NodeId(10), mk(Role::Slider, |n| { n.set_numeric_value(5.0); n.set_disabled(); })),
        (NodeId(11), mk(Role::ProgressIndicator, |n| n.set_numeric_value(0.5))),
        (NodeId(12), Node::new(Role::TextInput)),
        (NodeId(13), mk(Role::TextInput, Node::set_read_only)),
        (NodeId(14), mk(Role::TextInput, Node::set_disabled)),
    ]);
    let pn = |id| adapter.platform_node(NodeId(id));

    assert!(!pn(1).attributes().unwrap().contains_key("posinset"));
    assert_eq!(pn(2).attributes().unwrap().get("posinset").map(String::as_str), Some("1"));
    assert_eq!(pn(3).attributes().unwrap().get("level").map(String::as_str), Some("9"));
    assert_eq!(pn(4).attributes().unwrap().get("level").map(String::as_str), Some("2"));

    assert!(!pn(5).interfaces().unwrap().contains(Interface::Value));
    assert_eq!(pn(5).current_value(), Ok(0.0));
    assert_eq!(pn(5).minimum_value(), Ok(f64::MIN));
    assert_eq!(pn(5).maximum_value(), Ok(f64::MAX));
    assert_eq!(pn(5).minimum_increment(), Ok(0.0));
    assert_eq!(pn(5).set_current_value(5.0), Err(Error::UnsupportedInterface));

    assert!(!pn(6).interfaces().unwrap().contains(Interface::Value));
    assert_eq!(pn(6).set_current_value(5.0), Err(Error::UnsupportedInterface));
    assert_eq!(pn(7).set_current_value(5.0), Err(Error::UnsupportedInterface));
    assert_eq!(pn(7).set_current_value(f64::NAN), Err(Error::UnsupportedInterface));

    assert!(pn(8).interfaces().unwrap().contains(Interface::Value));
    assert_eq!(pn(8).current_value(), Ok(5.0));
    assert_eq!(pn(8).minimum_value(), Ok(0.0));
    assert_eq!(pn(8).maximum_value(), Ok(10.0));
    assert_eq!(pn(8).minimum_increment(), Ok(0.5));
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(pn(8).set_current_value(bad), Ok(()));
    }
    assert_eq!(pn(9).set_current_value(7.5), Ok(()));
    assert_eq!(pn(10).set_current_value(7.5), Ok(()));
    assert_eq!(pn(11).set_current_value(0.8), Ok(()));
    assert_eq!(pn(13).set_text_contents("x"), Ok(false));
    assert_eq!(pn(14).set_text_contents("x"), Ok(false));
    assert!(actions.lock().unwrap().is_empty());

    assert_eq!(pn(8).set_current_value(7.5), Ok(()));
    assert_eq!(pn(12).set_text_contents("ok"), Ok(true));
    let recorded = actions.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].action, Action::SetValue);
    assert_eq!(recorded[0].data, Some(ActionData::NumericValue(7.5)));
    assert_eq!(recorded[1].action, Action::SetValue);
    assert_eq!(recorded[1].data, Some(ActionData::Value("ok".into())));
}

#[test]
fn selection_out_of_range_returns_false_on_live_container() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2)]);
    let mut list = Node::new(Role::ListBox);
    list.set_children(vec![NodeId(10), NodeId(11)]);
    let mut opt0 = Node::new(Role::ListBoxOption);
    opt0.set_selected(true);
    opt0.add_action(Action::Click);
    let mut opt1 = Node::new(Role::ListBoxOption);
    opt1.set_selected(false);
    opt1.add_action(Action::Click);

    let (adapter, actions) = build_adapter_with_actions(vec![
        (NodeId(0), root),
        (NodeId(1), list),
        (NodeId(2), Node::new(Role::Button)),
        (NodeId(10), opt0),
        (NodeId(11), opt1),
    ]);
    let list_node = adapter.platform_node(NodeId(1));
    let plain_node = adapter.platform_node(NodeId(2));

    assert_eq!(list_node.select_child(0), Ok(true));
    assert_eq!(list_node.select_child(1), Ok(true));
    assert_eq!(list_node.select_child(5), Ok(false));
    assert_eq!(list_node.select_child(usize::MAX), Ok(false));
    assert_eq!(list_node.is_child_selected(0), Ok(true));
    assert_eq!(list_node.is_child_selected(1), Ok(false));
    assert_eq!(list_node.is_child_selected(5), Ok(false));
    assert_eq!(list_node.deselect_child(1), Ok(true));
    assert_eq!(list_node.deselect_child(0), Ok(true));
    assert_eq!(list_node.deselect_child(5), Ok(false));
    assert_eq!(list_node.deselect_selected_child(0), Ok(true));
    assert_eq!(list_node.deselect_selected_child(1), Ok(false));
    assert_eq!(list_node.deselect_selected_child(5), Ok(false));
    assert_eq!(actions.lock().unwrap().len(), 3);

    assert_eq!(plain_node.select_child(0), Err(Error::UnsupportedInterface));
    assert_eq!(plain_node.deselect_selected_child(0), Err(Error::UnsupportedInterface));
    assert_eq!(plain_node.is_child_selected(0), Err(Error::UnsupportedInterface));
    assert_eq!(plain_node.deselect_child(0), Err(Error::UnsupportedInterface));

    drop(adapter);
    assert_eq!(list_node.select_child(5), Err(Error::Defunct));
    assert_eq!(list_node.deselect_selected_child(5), Err(Error::Defunct));
    assert_eq!(list_node.is_child_selected(5), Err(Error::Defunct));
    assert_eq!(list_node.deselect_child(5), Err(Error::Defunct));
}

#[test]
fn value_text_exports_on_value_interface_attributes_and_notifies_text_only_changes() {
    let mk = |role, num: Option<f64>, text: Option<&str>| {
        let mut n = Node::new(role);
        if let Some(v) = num { n.set_numeric_value(v); }
        if let Some(t) = text { n.set_value(t); }
        n
    };
    let mut root = Node::new(Role::Window);
    root.set_children((1..=8).map(NodeId).collect::<Vec<_>>());
    let log = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let nodes = vec![
        (NodeId(0), root),
        (NodeId(1), mk(Role::Slider, Some(14.917), Some("0:14 of 2:00"))),
        (NodeId(2), mk(Role::Slider, Some(0.5), None)),
        (NodeId(3), mk(Role::Slider, Some(0.5), Some(""))),
        (NodeId(4), mk(Role::Slider, Some(f64::NAN), Some("Mixed"))),
        (NodeId(5), mk(Role::SpinButton, Some(2.0), Some("March"))),
        (NodeId(6), mk(Role::TextInput, None, Some("hello"))),
        (NodeId(7), mk(Role::PasswordInput, Some(1.0), Some("raw-secret"))),
        (NodeId(8), mk(Role::Label, Some(1.0), Some("Title"))),
    ];
    let init = TreeUpdate { nodes, tree: Some(TreeInfo::new(NodeId(0))), tree_id: TreeId::ROOT, focus: NodeId(0), kind: UpdateKind::Full };
    let handler = Arc::new(ActionHandlerMutex::new(CaptureActions { actions: Arc::new(Mutex::new(Vec::new())) }));
    let mut adapter = TreeAdapter::new(next_adapter_id(), &app_context, EventSink::Test(Arc::clone(&log)), init, true, WindowBounds::default(), handler);
    let attr = |a: &TreeAdapter, id| a.platform_node(NodeId(id)).attributes().unwrap().remove("valuetext");
    let text = |a: &TreeAdapter, id| a.platform_node(NodeId(id)).value_text().unwrap();

    for (id, want_attr, want_text) in [
        (1, Some("0:14 of 2:00"), "0:14 of 2:00"),
        (2, None, ""),
        (3, None, ""),
        (4, None, ""),
        (5, Some("March"), "March"),
        (6, None, ""),
        (7, None, ""),
        (8, None, ""),
    ] {
        assert_eq!(attr(&adapter, id).as_deref(), want_attr, "valuetext mismatch for node {id}");
        assert_eq!(text(&adapter, id), want_text, "value_text mismatch for node {id}");
    }
    let iface1 = ValueInterface::new(adapter.platform_node(NodeId(1)));
    assert_eq!(iface1.get_property("Text").unwrap().unwrap(), Value::Str("0:14 of 2:00".into()));
    assert!(iface1.set_property("Text", Value::Str("x".into())).is_none());
    let iface2 = ValueInterface::new(adapter.platform_node(NodeId(2)));
    assert_eq!(iface2.get_property("Text").unwrap().unwrap(), Value::Str("".into()));

    let take_values = || -> Vec<(NodeId, f64)> {
        log.lock().unwrap().drain(..).filter_map(|sig| match sig {
            TestSignal::Event(Event::Object { target: NodeIdOrRoot::Node(id), event: ObjectEvent::PropertyChanged(Property::Value(v)) }) => Some((id, v)),
            _ => None,
        }).collect()
    };
    let patch = |a: &mut TreeAdapter, node| {
        a.update(TreeUpdate { nodes: vec![(NodeId(1), node)], tree: None, tree_id: TreeId::ROOT, focus: NodeId(0), kind: UpdateKind::Incremental });
    };
    log.lock().unwrap().clear();
    patch(&mut adapter, mk(Role::Slider, Some(14.917), Some("0:15 of 2:00")));
    assert_eq!(take_values(), vec![(NodeId(1), 14.917)]);
    assert_eq!(attr(&adapter, 1).as_deref(), Some("0:15 of 2:00"));
    patch(&mut adapter, mk(Role::Slider, Some(14.917), Some("")));
    assert_eq!(take_values(), vec![(NodeId(1), 14.917)]);
    assert_eq!(attr(&adapter, 1), None);
    patch(&mut adapter, mk(Role::Slider, Some(14.917), None));
    assert!(take_values().is_empty());
    patch(&mut adapter, mk(Role::Slider, Some(20.0), Some("0:20 of 2:00")));
    assert_eq!(take_values(), vec![(NodeId(1), 20.0)]);

    let pn1 = adapter.platform_node(NodeId(1));
    drop(adapter);
    assert_eq!(pn1.value_text(), Err(Error::Defunct));
}

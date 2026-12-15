//! Unit tests for UIA `IGridProvider`, `IGridItemProvider`, `ITableProvider`, and
//! `ITableItemProvider` spans and header associations.

use std::sync::Arc;

use windows::{
    Win32::{
        Foundation::HWND,
        System::{
            Com::SAFEARRAY,
            Ole::{SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
            Variant::VT_BSTR,
        },
        UI::Accessibility::*,
    },
    core::{BSTR, Error, IUnknown, Interface},
};

use crate::{A11yTree, ActionRequest, Node, NodeId, NodeRef, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind};

use super::context::{ActionHandlerNoMut, Context, WindowHandle};
use super::table_scroll::ranges_overlap;
use super::util::element_not_available;

struct DummyActionHandler;

impl ActionHandlerNoMut for DummyActionHandler {
    fn do_action(&self, _request: ActionRequest) {}
}

fn make_context(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
    let update = TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    };
    let tree = A11yTree::new(update, false);
    Context::new(
        WindowHandle(HWND::default()),
        tree,
        Arc::new(DummyActionHandler),
        false,
    )
}

fn find_id(context: &Arc<Context>, key: &str) -> NodeId {
    fn find(node: NodeRef<'_>, key: &str) -> Option<NodeId> {
        if node.author_id() == Some(key) {
            return Some(node.id());
        }
        node.children().find_map(|c| find(c, key))
    }
    let tree = context.read_tree();
    find(tree.root(), key).unwrap_or_else(|| panic!("missing node {key}"))
}

fn provider_for(context: &Arc<Context>, key: &str) -> IRawElementProviderSimple {
    let id = find_id(context, key);
    context.get_or_create_platform_node(id).unwrap().into_interface()
}

fn unpack_provider_ids(sa: *mut SAFEARRAY) -> Vec<String> {
    assert!(!sa.is_null(), "SAFEARRAY pointer must not be null");
    let mut ids = Vec::new();
    // SAFETY: `sa` is a 1D `VT_UNKNOWN` SAFEARRAY returned by `safe_array_from_com_slice`.
    let result = unsafe {
        let lbound = SafeArrayGetLBound(sa, 1);
        let ubound = SafeArrayGetUBound(sa, 1);
        let items_res = lbound.and_then(|lb| {
            ubound.and_then(|ub| {
                for i in lb..=ub {
                    let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
                    SafeArrayGetElement(sa, &i, std::ptr::from_mut(&mut raw).cast())?;
                    assert!(!raw.is_null(), "SAFEARRAY element {i} must not be null");
                    let unk = IUnknown::from_raw(raw);
                    let simple: IRawElementProviderSimple = unk.cast()?;
                    let val = simple.GetPropertyValue(UIA_AutomationIdPropertyId)?;
                    assert_eq!(val.vt(), VT_BSTR);
                    let bstr: &BSTR = &val.Anonymous.Anonymous.Anonymous.bstrVal;
                    ids.push(bstr.to_string());
                }
                Ok(())
            })
        });
        let destroy_res = SafeArrayDestroy(sa);
        items_res.and(destroy_res)
    };
    result.expect("unpack provider SAFEARRAY");
    ids
}

fn cell_node(
    role: Role,
    key: &str,
    row: Option<usize>,
    col: usize,
    row_span: Option<usize>,
    col_span: Option<usize>,
) -> Node {
    let mut n = Node::new(role);
    n.set_author_id(key);
    if let Some(r) = row {
        n.set_row_index(r);
    }
    n.set_column_index(col);
    if let Some(rs) = row_span {
        n.set_row_span(rs);
    }
    if let Some(cs) = col_span {
        n.set_column_span(cs);
    }
    n
}

#[test]
fn regular_table_exposes_table_and_table_item_patterns_and_headers() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut table = Node::new(Role::Table);
    table.set_author_id("table");
    table.set_row_count(3);
    table.set_column_count(3);
    table.set_children(vec![NodeId(2), NodeId(3)]);

    let mut thead = Node::new(Role::RowGroup);
    thead.set_children(vec![NodeId(4)]);
    let mut tbody = Node::new(Role::RowGroup);
    tbody.set_children(vec![NodeId(5), NodeId(6)]);

    let mut row0 = Node::new(Role::Row);
    row0.set_row_index(0);
    row0.set_children(vec![NodeId(10), NodeId(11), NodeId(12)]);
    let mut row1 = Node::new(Role::Row);
    row1.set_row_index(1);
    row1.set_children(vec![NodeId(13), NodeId(14), NodeId(15)]);
    let mut row2 = Node::new(Role::Row);
    row2.set_row_index(2);
    row2.set_children(vec![NodeId(16), NodeId(17), NodeId(18)]);

    let context = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), table),
        (NodeId(2), thead),
        (NodeId(3), tbody),
        (NodeId(4), row0),
        (NodeId(5), row1),
        (NodeId(6), row2),
        (NodeId(10), cell_node(Role::ColumnHeader, "ch_item", None, 0, None, None)),
        (NodeId(11), cell_node(Role::ColumnHeader, "ch_qty", None, 1, None, None)),
        (NodeId(12), cell_node(Role::ColumnHeader, "ch_price", None, 2, None, None)),
        (NodeId(13), cell_node(Role::RowHeader, "rh_apples", None, 0, None, None)),
        (NodeId(14), cell_node(Role::Cell, "c_apples_qty", None, 1, None, None)),
        (NodeId(15), cell_node(Role::Cell, "c_apples_price", None, 2, None, None)),
        (NodeId(16), cell_node(Role::RowHeader, "rh_bananas", None, 0, None, None)),
        (NodeId(17), cell_node(Role::Cell, "c_bananas_qty", None, 1, None, None)),
        (NodeId(18), cell_node(Role::Cell, "c_bananas_price", None, 2, None, None)),
    ]);

    let table_el = provider_for(&context, "table");
    // SAFETY: in-process COM provider call in unit test.
    let table_pat: ITableProvider = unsafe { table_el.GetPatternProvider(UIA_TablePatternId) }
        .unwrap()
        .cast()
        .unwrap();
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(table_el.GetPatternProvider(UIA_TableItemPatternId), Err(Error::empty()));
        assert_eq!(table_pat.RowOrColumnMajor().unwrap(), RowOrColumnMajor_RowMajor);
        assert_eq!(
            unpack_provider_ids(table_pat.GetColumnHeaders().unwrap()),
            vec!["ch_item", "ch_qty", "ch_price"]
        );
        assert_eq!(
            unpack_provider_ids(table_pat.GetRowHeaders().unwrap()),
            vec!["rh_apples", "rh_bananas"]
        );
    }

    let cell_el = provider_for(&context, "c_apples_qty");
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(cell_el.GetPatternProvider(UIA_TablePatternId), Err(Error::empty()));
        let cell_pat: ITableItemProvider = cell_el
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(unpack_provider_ids(cell_pat.GetColumnHeaderItems().unwrap()), vec!["ch_qty"]);
        assert_eq!(unpack_provider_ids(cell_pat.GetRowHeaderItems().unwrap()), vec!["rh_apples"]);

        let cell2_pat: ITableItemProvider = provider_for(&context, "c_bananas_price")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(unpack_provider_ids(cell2_pat.GetColumnHeaderItems().unwrap()), vec!["ch_price"]);
        assert_eq!(unpack_provider_ids(cell2_pat.GetRowHeaderItems().unwrap()), vec!["rh_bananas"]);

        let ch_pat: ITableItemProvider = provider_for(&context, "ch_qty")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert!(unpack_provider_ids(ch_pat.GetColumnHeaderItems().unwrap()).is_empty());
        assert!(unpack_provider_ids(ch_pat.GetRowHeaderItems().unwrap()).is_empty());

        let rh_pat: ITableItemProvider = provider_for(&context, "rh_apples")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(unpack_provider_ids(rh_pat.GetColumnHeaderItems().unwrap()), vec!["ch_item"]);
        assert!(unpack_provider_ids(rh_pat.GetRowHeaderItems().unwrap()).is_empty());
    }
}

#[test]
fn spanning_headers_and_spanning_cells_match_overlapping_ranges() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut grid = Node::new(Role::Grid);
    grid.set_author_id("grid");
    grid.set_row_count(4);
    grid.set_column_count(3);
    grid.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);

    let mut r0 = Node::new(Role::Row);
    r0.set_children(vec![NodeId(10), NodeId(11)]);
    let mut r1 = Node::new(Role::Row);
    r1.set_children(vec![NodeId(12), NodeId(13)]);
    let mut r2 = Node::new(Role::Row);
    r2.set_children(vec![NodeId(14), NodeId(15), NodeId(16)]);
    let mut r3 = Node::new(Role::Row);
    r3.set_children(vec![NodeId(17)]);

    let context = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), grid),
        (NodeId(2), r0),
        (NodeId(3), r1),
        (NodeId(4), r2),
        (NodeId(5), r3),
        (NodeId(10), cell_node(Role::ColumnHeader, "ch_metric", Some(0), 0, Some(2), None)),
        (NodeId(11), cell_node(Role::ColumnHeader, "ch_q1", Some(0), 1, None, Some(2))),
        (NodeId(12), cell_node(Role::ColumnHeader, "ch_jan", Some(1), 1, None, None)),
        (NodeId(13), cell_node(Role::ColumnHeader, "ch_feb", Some(1), 2, None, None)),
        (NodeId(14), cell_node(Role::RowHeader, "rh_sales", Some(2), 0, Some(2), None)),
        (NodeId(15), cell_node(Role::GridCell, "c_jan", Some(2), 1, None, None)),
        (NodeId(16), cell_node(Role::GridCell, "c_feb", Some(2), 2, None, None)),
        (NodeId(17), cell_node(Role::GridCell, "c_total", Some(3), 1, None, Some(2))),
    ]);

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let grid_pat: ITableProvider = provider_for(&context, "grid")
            .GetPatternProvider(UIA_TablePatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(
            unpack_provider_ids(grid_pat.GetColumnHeaders().unwrap()),
            vec!["ch_metric", "ch_q1", "ch_jan", "ch_feb"]
        );
        assert_eq!(unpack_provider_ids(grid_pat.GetRowHeaders().unwrap()), vec!["rh_sales"]);

        let c_jan: ITableItemProvider = provider_for(&context, "c_jan")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(unpack_provider_ids(c_jan.GetColumnHeaderItems().unwrap()), vec!["ch_q1", "ch_jan"]);
        assert_eq!(unpack_provider_ids(c_jan.GetRowHeaderItems().unwrap()), vec!["rh_sales"]);

        let c_feb: ITableItemProvider = provider_for(&context, "c_feb")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(unpack_provider_ids(c_feb.GetColumnHeaderItems().unwrap()), vec!["ch_q1", "ch_feb"]);
        assert_eq!(unpack_provider_ids(c_feb.GetRowHeaderItems().unwrap()), vec!["rh_sales"]);

        let c_total: ITableItemProvider = provider_for(&context, "c_total")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(
            unpack_provider_ids(c_total.GetColumnHeaderItems().unwrap()),
            vec!["ch_q1", "ch_jan", "ch_feb"]
        );
        assert_eq!(unpack_provider_ids(c_total.GetRowHeaderItems().unwrap()), vec!["rh_sales"]);

        let ch_jan: ITableItemProvider = provider_for(&context, "ch_jan")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(unpack_provider_ids(ch_jan.GetColumnHeaderItems().unwrap()), vec!["ch_q1"]);

        let ch_q1: ITableItemProvider = provider_for(&context, "ch_q1")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert!(unpack_provider_ids(ch_q1.GetColumnHeaderItems().unwrap()).is_empty());

        // GridItem span & Grid::GetItem verification.
        let total_gi: IGridItemProvider = provider_for(&context, "c_total")
            .GetPatternProvider(UIA_GridItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(total_gi.Row().unwrap(), 3);
        assert_eq!(total_gi.Column().unwrap(), 1);
        assert_eq!(total_gi.RowSpan().unwrap(), 1);
        assert_eq!(total_gi.ColumnSpan().unwrap(), 2);

        let gp: IGridProvider = provider_for(&context, "grid")
            .GetPatternProvider(UIA_GridPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(gp.RowCount().unwrap(), 4);
        assert_eq!(gp.ColumnCount().unwrap(), 3);
        let covered = gp.GetItem(3, 2).unwrap();
        let val = covered.GetPropertyValue(UIA_AutomationIdPropertyId).unwrap();
        assert_eq!((*val.Anonymous.Anonymous.Anonymous.bstrVal).to_string(), "c_total");
    }
}

#[test]
fn treegrid_nested_table_and_non_table_nodes() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(20), NodeId(30), NodeId(31)]);

    let mut outer = Node::new(Role::TreeGrid);
    outer.set_author_id("outer_treegrid");
    outer.set_row_count(2);
    outer.set_column_count(2);
    outer.set_children(vec![NodeId(2), NodeId(3)]);

    let mut outer_r0 = Node::new(Role::Row);
    outer_r0.set_children(vec![NodeId(4)]);
    let mut outer_r1 = Node::new(Role::Row);
    outer_r1.set_children(vec![NodeId(5), NodeId(6)]);

    let mut outer_cell = cell_node(Role::Cell, "outer_cell", Some(1), 1, None, None);
    outer_cell.set_children(vec![NodeId(10)]);

    let mut inner = Node::new(Role::Table);
    inner.set_author_id("inner_table");
    inner.set_row_count(2);
    inner.set_column_count(2);
    inner.set_children(vec![NodeId(11), NodeId(12)]);

    let mut inner_r0 = Node::new(Role::Row);
    inner_r0.set_children(vec![NodeId(13)]);
    let mut inner_r1 = Node::new(Role::Row);
    inner_r1.set_children(vec![NodeId(14), NodeId(15)]);

    let mut uncounted_table = Node::new(Role::Table);
    uncounted_table.set_author_id("uncounted_table");
    uncounted_table.set_children(vec![NodeId(21)]);

    let mut button = Node::new(Role::Button);
    button.set_author_id("btn");

    let context = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), outer),
        (NodeId(2), outer_r0),
        (NodeId(3), outer_r1),
        (NodeId(4), cell_node(Role::ColumnHeader, "outer_ch", Some(0), 1, None, None)),
        (NodeId(5), cell_node(Role::RowHeader, "outer_rh", Some(1), 0, None, None)),
        (NodeId(6), outer_cell),
        (NodeId(10), inner),
        (NodeId(11), inner_r0),
        (NodeId(12), inner_r1),
        (NodeId(13), cell_node(Role::ColumnHeader, "inner_ch", Some(0), 1, None, None)),
        (NodeId(14), cell_node(Role::RowHeader, "inner_rh", Some(1), 0, None, None)),
        (NodeId(15), cell_node(Role::Cell, "inner_cell", Some(1), 1, None, None)),
        (NodeId(20), uncounted_table),
        (NodeId(21), cell_node(Role::Cell, "uncounted_cell", Some(0), 0, None, None)),
        (NodeId(30), button),
        (NodeId(31), cell_node(Role::Cell, "orphan_cell", Some(0), 0, None, None)),
    ]);

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let outer_pat: ITableProvider = provider_for(&context, "outer_treegrid")
            .GetPatternProvider(UIA_TablePatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(unpack_provider_ids(outer_pat.GetColumnHeaders().unwrap()), vec!["outer_ch"]);
        assert_eq!(unpack_provider_ids(outer_pat.GetRowHeaders().unwrap()), vec!["outer_rh"]);

        let inner_pat: ITableProvider = provider_for(&context, "inner_table")
            .GetPatternProvider(UIA_TablePatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(unpack_provider_ids(inner_pat.GetColumnHeaders().unwrap()), vec!["inner_ch"]);
        assert_eq!(unpack_provider_ids(inner_pat.GetRowHeaders().unwrap()), vec!["inner_rh"]);

        let inner_cell_pat: ITableItemProvider = provider_for(&context, "inner_cell")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(unpack_provider_ids(inner_cell_pat.GetColumnHeaderItems().unwrap()), vec!["inner_ch"]);
        assert_eq!(unpack_provider_ids(inner_cell_pat.GetRowHeaderItems().unwrap()), vec!["inner_rh"]);

        for key in ["uncounted_table", "uncounted_cell", "btn", "orphan_cell"] {
            let el = provider_for(&context, key);
            assert_eq!(el.GetPatternProvider(UIA_TablePatternId), Err(Error::empty()));
            assert_eq!(el.GetPatternProvider(UIA_TableItemPatternId), Err(Error::empty()));
        }
    }
}

#[test]
fn disconnected_context_returns_element_not_available() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut table = Node::new(Role::Table);
    table.set_author_id("t");
    table.set_row_count(1);
    table.set_column_count(1);
    table.set_children(vec![NodeId(2)]);

    let context = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), table),
        (NodeId(2), cell_node(Role::Cell, "c", Some(0), 0, None, None)),
    ]);

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let table_pat: ITableProvider = provider_for(&context, "t")
            .GetPatternProvider(UIA_TablePatternId)
            .unwrap()
            .cast()
            .unwrap();
        let cell_pat: ITableItemProvider = provider_for(&context, "c")
            .GetPatternProvider(UIA_TableItemPatternId)
            .unwrap()
            .cast()
            .unwrap();

        context.mark_disconnected();

        assert_eq!(table_pat.RowOrColumnMajor(), Err(element_not_available()));
        assert_eq!(table_pat.GetColumnHeaders(), Err(element_not_available()));
        assert_eq!(table_pat.GetRowHeaders(), Err(element_not_available()));
        assert_eq!(cell_pat.GetColumnHeaderItems(), Err(element_not_available()));
        assert_eq!(cell_pat.GetRowHeaderItems(), Err(element_not_available()));
    }
}

#[test]
fn ranges_overlap_handles_edge_spans_without_overflow() {
    assert!(ranges_overlap(1, 1, 1, 1));
    assert!(!ranges_overlap(1, 1, 0, 1));
    assert!(!ranges_overlap(1, 1, 2, 1));
    assert!(ranges_overlap(1, 2, 2, 2));
    assert!(!ranges_overlap(1, 2, 3, 2));
    assert!(ranges_overlap(usize::MAX, 2, usize::MAX, 1));
    assert!(ranges_overlap(0, 0, 0, 1));
}
#[test]
fn grid_get_item_stops_at_nested_uncounted_table() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut outer = Node::new(Role::Table);
    outer.set_author_id("outer");
    outer.set_row_count(2);
    outer.set_column_count(2);
    outer.set_children(vec![NodeId(2)]);

    // Nested table WITHOUT row_count/column_count placed inside outer table:
    // its cell at (1, 1) must NOT leak into outer's IGridProvider::GetItem(1, 1).
    let mut nested_uncounted = Node::new(Role::Table);
    nested_uncounted.set_author_id("nested_uncounted");
    nested_uncounted.set_children(vec![NodeId(3)]);

    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), outer),
        (NodeId(2), nested_uncounted),
        (NodeId(3), cell_node(Role::Cell, "nested_cell", Some(1), 1, None, None)),
    ]);

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let gp: IGridProvider = provider_for(&ctx, "outer")
            .GetPatternProvider(UIA_GridPatternId)
            .unwrap()
            .cast()
            .unwrap();
        assert_eq!(gp.GetItem(1, 1), Err(windows::Win32::Foundation::E_INVALIDARG.into()));
    }
}

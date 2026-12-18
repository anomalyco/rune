//! Unit tests for UIA `IGridProvider`, `IGridItemProvider`, `ITableProvider`, and
//! `ITableItemProvider` spans and header associations.

use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::Arc;

use rune_core::com::{BStr, ComPtr, HResult, IUnknown};
use rune_win32::Win32::{
    System::{
        Com::SAFEARRAY,
        Ole::{SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Variant::VT_BSTR,
    },
    UI::Accessibility::*,
};

use super::com::{
    IGridItemProvider, IGridProvider, IRawElementProviderSimple, ITableItemProvider,
    ITableProvider, test_client,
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
        WindowHandle(ptr::null_mut()),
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

fn provider_for(context: &Arc<Context>, key: &str) -> ComPtr<IRawElementProviderSimple> {
    let id = find_id(context, key);
    context.get_or_create_platform_node(id).unwrap().into_simple()
}

fn bstr_from_variant(val: &rune_core::com::Variant) -> String {
    assert_eq!(val.vt(), VT_BSTR);
    // SAFETY: `vt()` was verified to be `VT_BSTR`; `ManuallyDrop` borrows without freeing.
    let bstr = ManuallyDrop::new(unsafe { BStr::from_raw(val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal) });
    bstr.to_string_lossy()
}

fn unpack_provider_ids(sa: *mut SAFEARRAY) -> Vec<String> {
    assert!(!sa.is_null(), "SAFEARRAY pointer must not be null");
    let mut ids = Vec::new();
    // SAFETY: `sa` is a 1D `VT_UNKNOWN` SAFEARRAY returned by `safe_array_from_com_slice`.
    let result = unsafe {
        let (mut lb, mut ub) = (0i32, -1i32);
        let items_res = HResult(SafeArrayGetLBound(sa, 1, &mut lb))
            .ok()
            .and_then(|()| HResult(SafeArrayGetUBound(sa, 1, &mut ub)).ok())
            .and_then(|()| {
                for i in lb..=ub {
                    let mut raw: *mut core::ffi::c_void = ptr::null_mut();
                    HResult(SafeArrayGetElement(sa, &i, ptr::from_mut(&mut raw).cast())).ok()?;
                    let unk = ComPtr::<IUnknown>::from_raw(raw)
                        .expect("SAFEARRAY element must not be null");
                    let simple: ComPtr<IRawElementProviderSimple> = unk.cast()?;
                    let val = test_client::get_property_value(&simple, UIA_AutomationIdPropertyId)?;
                    ids.push(bstr_from_variant(&val));
                }
                Ok(())
            });
        let destroy_res = HResult(SafeArrayDestroy(sa)).ok();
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
    let table_pat: ComPtr<ITableProvider> = unsafe { test_client::get_pattern_provider(&table_el, UIA_TablePatternId) }
        .unwrap()
        .unwrap()
        .cast()
        .unwrap();
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert!(test_client::get_pattern_provider(&table_el, UIA_TableItemPatternId).unwrap().is_none());
        assert_eq!(test_client::row_or_column_major(&table_pat).unwrap(), RowOrColumnMajor_RowMajor);
        assert_eq!(
            unpack_provider_ids(test_client::get_column_headers(&table_pat).unwrap()),
            vec!["ch_item", "ch_qty", "ch_price"]
        );
        assert_eq!(
            unpack_provider_ids(test_client::get_row_headers(&table_pat).unwrap()),
            vec!["rh_apples", "rh_bananas"]
        );
    }

    let cell_el = provider_for(&context, "c_apples_qty");
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert!(test_client::get_pattern_provider(&cell_el, UIA_TablePatternId).unwrap().is_none());
        let cell_pat: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&cell_el, UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(unpack_provider_ids(test_client::get_column_header_items(&cell_pat).unwrap()), vec!["ch_qty"]);
        assert_eq!(unpack_provider_ids(test_client::get_row_header_items(&cell_pat).unwrap()), vec!["rh_apples"]);

        let cell2_pat: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "c_bananas_price"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(unpack_provider_ids(test_client::get_column_header_items(&cell2_pat).unwrap()), vec!["ch_price"]);
        assert_eq!(unpack_provider_ids(test_client::get_row_header_items(&cell2_pat).unwrap()), vec!["rh_bananas"]);

        let ch_pat: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "ch_qty"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert!(unpack_provider_ids(test_client::get_column_header_items(&ch_pat).unwrap()).is_empty());
        assert!(unpack_provider_ids(test_client::get_row_header_items(&ch_pat).unwrap()).is_empty());

        let rh_pat: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "rh_apples"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(unpack_provider_ids(test_client::get_column_header_items(&rh_pat).unwrap()), vec!["ch_item"]);
        assert!(unpack_provider_ids(test_client::get_row_header_items(&rh_pat).unwrap()).is_empty());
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
        let grid_pat: ComPtr<ITableProvider> = test_client::get_pattern_provider(&provider_for(&context, "grid"), UIA_TablePatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(
            unpack_provider_ids(test_client::get_column_headers(&grid_pat).unwrap()),
            vec!["ch_metric", "ch_q1", "ch_jan", "ch_feb"]
        );
        assert_eq!(unpack_provider_ids(test_client::get_row_headers(&grid_pat).unwrap()), vec!["rh_sales"]);

        let c_jan: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "c_jan"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(unpack_provider_ids(test_client::get_column_header_items(&c_jan).unwrap()), vec!["ch_q1", "ch_jan"]);
        assert_eq!(unpack_provider_ids(test_client::get_row_header_items(&c_jan).unwrap()), vec!["rh_sales"]);

        let c_feb: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "c_feb"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(unpack_provider_ids(test_client::get_column_header_items(&c_feb).unwrap()), vec!["ch_q1", "ch_feb"]);
        assert_eq!(unpack_provider_ids(test_client::get_row_header_items(&c_feb).unwrap()), vec!["rh_sales"]);

        let c_total: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "c_total"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(
            unpack_provider_ids(test_client::get_column_header_items(&c_total).unwrap()),
            vec!["ch_q1", "ch_jan", "ch_feb"]
        );
        assert_eq!(unpack_provider_ids(test_client::get_row_header_items(&c_total).unwrap()), vec!["rh_sales"]);

        let ch_jan: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "ch_jan"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(unpack_provider_ids(test_client::get_column_header_items(&ch_jan).unwrap()), vec!["ch_q1"]);

        let ch_q1: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "ch_q1"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert!(unpack_provider_ids(test_client::get_column_header_items(&ch_q1).unwrap()).is_empty());

        // GridItem span & Grid::GetItem verification.
        let total_gi: ComPtr<IGridItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "c_total"), UIA_GridItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(test_client::grid_row(&total_gi).unwrap(), 3);
        assert_eq!(test_client::grid_column(&total_gi).unwrap(), 1);
        assert_eq!(test_client::grid_row_span(&total_gi).unwrap(), 1);
        assert_eq!(test_client::grid_column_span(&total_gi).unwrap(), 2);

        let gp: ComPtr<IGridProvider> = test_client::get_pattern_provider(&provider_for(&context, "grid"), UIA_GridPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(test_client::grid_row_count(&gp).unwrap(), 4);
        assert_eq!(test_client::grid_column_count(&gp).unwrap(), 3);
        let covered = test_client::grid_get_item(&gp, 3, 2).unwrap().unwrap();
        let val = test_client::get_property_value(&covered, UIA_AutomationIdPropertyId).unwrap();
        assert_eq!(bstr_from_variant(&val), "c_total");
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
        let outer_pat: ComPtr<ITableProvider> = test_client::get_pattern_provider(&provider_for(&context, "outer_treegrid"), UIA_TablePatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(unpack_provider_ids(test_client::get_column_headers(&outer_pat).unwrap()), vec!["outer_ch"]);
        assert_eq!(unpack_provider_ids(test_client::get_row_headers(&outer_pat).unwrap()), vec!["outer_rh"]);

        let inner_pat: ComPtr<ITableProvider> = test_client::get_pattern_provider(&provider_for(&context, "inner_table"), UIA_TablePatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(unpack_provider_ids(test_client::get_column_headers(&inner_pat).unwrap()), vec!["inner_ch"]);
        assert_eq!(unpack_provider_ids(test_client::get_row_headers(&inner_pat).unwrap()), vec!["inner_rh"]);

        let inner_cell_pat: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "inner_cell"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(unpack_provider_ids(test_client::get_column_header_items(&inner_cell_pat).unwrap()), vec!["inner_ch"]);
        assert_eq!(unpack_provider_ids(test_client::get_row_header_items(&inner_cell_pat).unwrap()), vec!["inner_rh"]);

        for key in ["uncounted_table", "uncounted_cell", "btn", "orphan_cell"] {
            let el = provider_for(&context, key);
            assert!(test_client::get_pattern_provider(&el, UIA_TablePatternId).unwrap().is_none());
            assert!(test_client::get_pattern_provider(&el, UIA_TableItemPatternId).unwrap().is_none());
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
        let table_pat: ComPtr<ITableProvider> = test_client::get_pattern_provider(&provider_for(&context, "t"), UIA_TablePatternId)
            .unwrap().unwrap().cast().unwrap();
        let cell_pat: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&provider_for(&context, "c"), UIA_TableItemPatternId)
            .unwrap().unwrap().cast().unwrap();

        context.mark_disconnected();

        assert_eq!(test_client::row_or_column_major(&table_pat), Err(element_not_available()));
        assert_eq!(test_client::get_column_headers(&table_pat), Err(element_not_available()));
        assert_eq!(test_client::get_row_headers(&table_pat), Err(element_not_available()));
        assert_eq!(test_client::get_column_header_items(&cell_pat), Err(element_not_available()));
        assert_eq!(test_client::get_row_header_items(&cell_pat), Err(element_not_available()));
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
        let gp: ComPtr<IGridProvider> = test_client::get_pattern_provider(&provider_for(&ctx, "outer"), UIA_GridPatternId)
            .unwrap().unwrap().cast().unwrap();
        assert_eq!(test_client::grid_get_item(&gp, 1, 1).unwrap_err(), HResult::E_INVALIDARG);
    }
}

#[test]
fn markdown_shaped_table_exposes_table_grid_and_item_patterns_through_wrappers() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut table = Node::new(Role::Table);
    table.set_author_id("md_table");
    table.set_row_count(3);
    table.set_column_count(2);
    table.set_children(vec![NodeId(2)]);

    let mut scroll = Node::new(Role::ScrollView);
    scroll.set_children(vec![NodeId(3), NodeId(4)]);

    let mut th = Node::new(Role::Row);
    th.set_row_index(0);
    th.set_children(vec![NodeId(10), NodeId(11)]);

    let mut body_wrap = Node::new(Role::GenericContainer);
    body_wrap.set_children(vec![NodeId(5), NodeId(6)]);

    let mut r0 = Node::new(Role::Row);
    r0.set_row_index(1);
    r0.set_children(vec![NodeId(12), NodeId(13)]);

    let mut r1 = Node::new(Role::Row);
    r1.set_row_index(2);
    r1.set_children(vec![NodeId(14), NodeId(15)]);

    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), table),
        (NodeId(2), scroll),
        (NodeId(3), th),
        (NodeId(4), body_wrap),
        (NodeId(5), r0),
        (NodeId(6), r1),
        (NodeId(10), cell_node(Role::ColumnHeader, "h0", None, 0, None, None)),
        (NodeId(11), cell_node(Role::ColumnHeader, "h1", None, 1, None, None)),
        (NodeId(12), cell_node(Role::Cell, "c00", None, 0, None, None)),
        (NodeId(13), cell_node(Role::Cell, "c01", None, 1, None, None)),
        (NodeId(14), cell_node(Role::Cell, "c10", None, 0, None, None)),
        (NodeId(15), cell_node(Role::Cell, "c11", None, 1, None, None)),
    ]);

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let t_el = provider_for(&ctx, "md_table");
        let tp: ComPtr<ITableProvider> = test_client::get_pattern_provider(&t_el, UIA_TablePatternId).unwrap().unwrap().cast().unwrap();
        let gp: ComPtr<IGridProvider> = test_client::get_pattern_provider(&t_el, UIA_GridPatternId).unwrap().unwrap().cast().unwrap();
        assert_eq!((test_client::grid_row_count(&gp).unwrap(), test_client::grid_column_count(&gp).unwrap()), (3, 2));
        assert_eq!(unpack_provider_ids(test_client::get_column_headers(&tp).unwrap()), vec!["h0", "h1"]);

        for (key, row, col, hdr) in [
            ("h0", 0, 0, None),
            ("h1", 0, 1, None),
            ("c00", 1, 0, Some("h0")),
            ("c01", 1, 1, Some("h1")),
            ("c10", 2, 0, Some("h0")),
            ("c11", 2, 1, Some("h1")),
        ] {
            let el = provider_for(&ctx, key);
            let gi: ComPtr<IGridItemProvider> = test_client::get_pattern_provider(&el, UIA_GridItemPatternId).unwrap().unwrap().cast().unwrap();
            let ti: ComPtr<ITableItemProvider> = test_client::get_pattern_provider(&el, UIA_TableItemPatternId).unwrap().unwrap().cast().unwrap();
            assert_eq!((test_client::grid_row(&gi).unwrap(), test_client::grid_column(&gi).unwrap()), (row, col), "{key}");
            let want: Vec<&str> = hdr.into_iter().collect();
            assert_eq!(unpack_provider_ids(test_client::get_column_header_items(&ti).unwrap()), want, "{key}");
        }
    }
}

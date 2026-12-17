#![allow(unsafe_code, dead_code, unused_imports, clippy::undocumented_unsafe_blocks)]

use std::cell::RefCell;
use std::rc::Rc;

use rune_objc::foundation::{NSArray, NSInteger};
use rune_objc::{BOOL, Retained, Sel, Weak, from_objc_bool, msg_send, objc_bool, sel};

use crate::{
    A11yTree, Action, ActionData, ActionHandler, ActionRequest, Node, NodeId, Rect, Role,
    ScrollUnit, TextDirection, TextPosition, TextSelection, TreeId, TreeInfo, TreeUpdate,
    UpdateKind,
};

use super::super::context::{ActionHandlerWrapper, Context};
use super::PlatformNode;






struct RecordingActions(Rc<RefCell<Vec<ActionRequest>>>);

impl ActionHandler for RecordingActions {
    fn do_action(&mut self, request: ActionRequest) {
        self.0.borrow_mut().push(request);
    }
}

fn make_context(update: TreeUpdate) -> (Rc<Context>, Rc<RefCell<Vec<ActionRequest>>>) {
    let actions = Rc::new(RefCell::new(Vec::new()));
    let tree = A11yTree::new(update, true);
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

fn allowed(node: &PlatformNode, selector: Sel) -> bool {
    // SAFETY: macOS test invoking `isAccessibilitySelectorAllowed:` on test-thread PlatformNode.
    let ok: BOOL = unsafe { msg_send![node, isAccessibilitySelectorAllowed: selector] };
    from_objc_bool(ok)
}

fn ax_index(node: &PlatformNode) -> NSInteger {
    // SAFETY: macOS test invoking `accessibilityIndex` on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityIndex] }
}

fn ax_disclosure_level(node: &PlatformNode) -> NSInteger {
    // SAFETY: macOS test invoking `accessibilityDisclosureLevel` on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityDisclosureLevel] }
}

fn ax_disclosed(node: &PlatformNode) -> bool {
    // SAFETY: macOS test invoking `isAccessibilityDisclosed` on test-thread PlatformNode.
    let ok: BOOL = unsafe { msg_send![node, isAccessibilityDisclosed] };
    from_objc_bool(ok)
}

fn set_ax_disclosed(node: &PlatformNode, disclosed: bool) {
    // SAFETY: macOS test invoking `setAccessibilityDisclosed:` on test-thread PlatformNode.
    unsafe {
        let () = msg_send![node, setAccessibilityDisclosed: objc_bool(disclosed)];
    }
}

fn ax_expanded(node: &PlatformNode) -> bool {
    // SAFETY: macOS test invoking `isAccessibilityExpanded` on test-thread PlatformNode.
    let ok: BOOL = unsafe { msg_send![node, isAccessibilityExpanded] };
    from_objc_bool(ok)
}

fn ax_rows(node: &PlatformNode) -> Option<Retained<NSArray>> {
    // SAFETY: macOS test invoking `accessibilityRows` returning `+0` `NSArray *` or nil.
    let raw: *mut NSArray = unsafe { msg_send![node, accessibilityRows] };
    // SAFETY: `raw` is null or a valid `+0` `NSArray *` returned above.
    unsafe { Retained::retain_raw(raw) }
}

fn ax_visible_rows(node: &PlatformNode) -> Option<Retained<NSArray>> {
    // SAFETY: macOS test invoking `accessibilityVisibleRows` returning `+0` `NSArray *` or nil.
    let raw: *mut NSArray = unsafe { msg_send![node, accessibilityVisibleRows] };
    // SAFETY: `raw` is null or a valid `+0` `NSArray *` returned above.
    unsafe { Retained::retain_raw(raw) }
}

fn ax_selected_rows(node: &PlatformNode) -> Option<Retained<NSArray>> {
    // SAFETY: macOS test invoking `accessibilitySelectedRows` returning `+0` `NSArray *` or nil.
    let raw: *mut NSArray = unsafe { msg_send![node, accessibilitySelectedRows] };
    // SAFETY: `raw` is null or a valid `+0` `NSArray *` returned above.
    unsafe { Retained::retain_raw(raw) }
}

fn ax_column_header_ui_elements(node: &PlatformNode) -> Option<Retained<NSArray>> {
    // SAFETY: macOS test invoking `accessibilityColumnHeaderUIElements` returning `+0` `NSArray *` or nil.
    let raw: *mut NSArray = unsafe { msg_send![node, accessibilityColumnHeaderUIElements] };
    // SAFETY: `raw` is null or a valid `+0` `NSArray *` returned above.
    unsafe { Retained::retain_raw(raw) }
}

fn ax_row_header_ui_elements(node: &PlatformNode) -> Option<Retained<NSArray>> {
    // SAFETY: macOS test invoking `accessibilityRowHeaderUIElements` returning `+0` `NSArray *` or nil.
    let raw: *mut NSArray = unsafe { msg_send![node, accessibilityRowHeaderUIElements] };
    // SAFETY: `raw` is null or a valid `+0` `NSArray *` returned above.
    unsafe { Retained::retain_raw(raw) }
}

fn ax_header(node: &PlatformNode) -> Option<Retained<PlatformNode>> {
    // SAFETY: macOS test invoking `accessibilityHeader` returning `+0` `PlatformNode *` or nil.
    let raw: *mut PlatformNode = unsafe { msg_send![node, accessibilityHeader] };
    // SAFETY: `raw` is null or a valid `+0` `PlatformNode *` returned above.
    unsafe { Retained::retain_raw(raw) }
}

fn node_id_of(node: &PlatformNode, ctx: &Rc<Context>) -> NodeId {
    let tree = ctx.read_tree();
    tree.locate_node(node.ivars().node_id).unwrap().0
}

fn row_ids(rows: &NSArray, ctx: &Rc<Context>) -> Vec<NodeId> {
    let tree = ctx.read_tree();

    (0..rows.count())
        .map(|i| {
            let r = rows.object_at_index(i).expect("row index in bounds");
            // SAFETY: Every element returned by `PlatformNode` row selectors is a `PlatformNode`.
            let node = unsafe { &*r.as_ptr().cast::<PlatformNode>() };
            tree.locate_node(node.ivars().node_id).unwrap().0
        })
        .collect()
}


#[test]
fn outline_rows_answer_index_disclosure_level_disclosing_and_visible_rows() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(10), NodeId(11), NodeId(12), NodeId(13)]);

    let mut tree = Node::new(Role::Tree);
    tree.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);

    let mut r0 = Node::new(Role::TreeItem);
    r0.set_level(0);
    r0.set_expanded(true);
    r0.set_selected(true);
    r0.add_action(Action::Collapse);

    let mut r1 = Node::new(Role::TreeItem);
    r1.set_level(1);

    let mut r2 = Node::new(Role::TreeItem);
    r2.set_level(1);
    r2.set_expanded(false);
    r2.add_action(Action::Expand);

    let mut r3 = Node::new(Role::TreeItem);
    r3.set_level(0);

    let mut heading = Node::new(Role::Heading);
    heading.set_level(1);

    let mut disclosure_btn = Node::new(Role::Button);
    disclosure_btn.set_expanded(true);

    let plain_btn = Node::new(Role::Button);

    let mut orphan_item = Node::new(Role::TreeItem);
    orphan_item.set_level(0);

    let (ctx, actions) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), tree),
            (NodeId(2), r0),
            (NodeId(3), r1),
            (NodeId(4), r2),
            (NodeId(5), r3),
            (NodeId(10), heading),
            (NodeId(11), disclosure_btn),
            (NodeId(12), plain_btn),
            (NodeId(13), orphan_item),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(2),
        kind: UpdateKind::Full,
    });

    let outline = platform_node(&ctx, NodeId(1));
    assert!(allowed(&outline, sel!(accessibilityRows)));
    assert!(allowed(&outline, sel!(accessibilityVisibleRows)));
    assert!(allowed(&outline, sel!(accessibilitySelectedRows)));
    assert!(!allowed(&outline, sel!(accessibilityIndex)));
    assert!(!allowed(&outline, sel!(accessibilityDisclosureLevel)));
    assert!(!allowed(&outline, sel!(isAccessibilityDisclosed)));
    assert!(!allowed(&outline, sel!(isAccessibilityExpanded)));

    let all_rows = ax_rows(&outline).expect("AXRows");
    let vis_rows = ax_visible_rows(&outline).expect("AXVisibleRows");
    let sel_rows = ax_selected_rows(&outline).expect("AXSelectedRows");
    let expected = vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)];
    assert_eq!(row_ids(&all_rows, &ctx), expected);
    assert_eq!(row_ids(&vis_rows, &ctx), expected);
    assert_eq!(row_ids(&sel_rows, &ctx), vec![NodeId(2)]);

    // Row 0: expanded top-level branch (level 0, index 0).
    let n0 = platform_node(&ctx, NodeId(2));
    assert!(allowed(&n0, sel!(accessibilityIndex)));
    assert!(allowed(&n0, sel!(accessibilityDisclosureLevel)));
    assert!(allowed(&n0, sel!(isAccessibilityDisclosed)));
    assert!(allowed(&n0, sel!(setAccessibilityDisclosed:)));
    assert!(!allowed(&n0, sel!(isAccessibilityExpanded)));
    assert!(!allowed(&n0, sel!(accessibilityVisibleRows)));
    assert_eq!(ax_index(&n0), 0);
    assert_eq!(ax_disclosure_level(&n0), 0);
    assert!(ax_disclosed(&n0));

    // Row 1: leaf child (level 1, index 1) — not disclosing, not expanded.
    let n1 = platform_node(&ctx, NodeId(3));
    assert!(allowed(&n1, sel!(accessibilityIndex)));
    assert!(allowed(&n1, sel!(accessibilityDisclosureLevel)));
    assert!(!allowed(&n1, sel!(isAccessibilityDisclosed)));
    assert!(!allowed(&n1, sel!(setAccessibilityDisclosed:)));
    assert!(!allowed(&n1, sel!(isAccessibilityExpanded)));
    assert_eq!(ax_index(&n1), 1);
    assert_eq!(ax_disclosure_level(&n1), 1);

    // Row 2: collapsed child branch (level 1, index 2).
    let n2 = platform_node(&ctx, NodeId(4));
    assert!(allowed(&n2, sel!(isAccessibilityDisclosed)));
    assert!(allowed(&n2, sel!(setAccessibilityDisclosed:)));
    assert!(!allowed(&n2, sel!(isAccessibilityExpanded)));
    assert_eq!(ax_index(&n2), 2);
    assert_eq!(ax_disclosure_level(&n2), 1);
    assert!(!ax_disclosed(&n2));

    // Row 3: top-level leaf (level 0, index 3).
    let n3 = platform_node(&ctx, NodeId(5));
    assert_eq!(ax_index(&n3), 3);
    assert_eq!(ax_disclosure_level(&n3), 0);

    // Setting AXDisclosing dispatches Collapse / Expand only on state change.
    set_ax_disclosed(&n0, true);
    assert!(actions.borrow().is_empty());
    set_ax_disclosed(&n0, false);
    set_ax_disclosed(&n2, true);
    let recorded: Vec<(NodeId, Action)> = actions
        .borrow()
        .iter()
        .map(|r| (r.target_node, r.action))
        .collect();
    assert_eq!(
        recorded,
        vec![(NodeId(2), Action::Collapse), (NodeId(4), Action::Expand)]
    );

    // Heading with level does NOT claim AXDisclosureLevel or AXIndex.
    let h = platform_node(&ctx, NodeId(10));
    assert!(!allowed(&h, sel!(accessibilityDisclosureLevel)));
    assert!(!allowed(&h, sel!(accessibilityIndex)));
    assert!(!allowed(&h, sel!(isAccessibilityDisclosed)));
    assert!(!allowed(&h, sel!(isAccessibilityExpanded)));

    // Non-row expandable button claims AXExpanded, not AXDisclosing.
    let db = platform_node(&ctx, NodeId(11));
    assert!(allowed(&db, sel!(isAccessibilityExpanded)));
    assert!(ax_expanded(&db));
    assert!(!allowed(&db, sel!(isAccessibilityDisclosed)));
    assert!(!allowed(&db, sel!(accessibilityIndex)));
    assert!(!allowed(&db, sel!(accessibilityDisclosureLevel)));

    // Plain button claims none of these selectors.
    let pb = platform_node(&ctx, NodeId(12));
    assert!(!allowed(&pb, sel!(isAccessibilityExpanded)));
    assert!(!allowed(&pb, sel!(isAccessibilityDisclosed)));
    assert!(!allowed(&pb, sel!(accessibilityIndex)));
    assert!(!allowed(&pb, sel!(accessibilityDisclosureLevel)));
    assert!(!allowed(&pb, sel!(accessibilityVisibleRows)));

    // Orphan TreeItem outside any Tree has no AXIndex.
    let orphan = platform_node(&ctx, NodeId(13));
    assert!(!allowed(&orphan, sel!(accessibilityIndex)));
    assert!(allowed(&orphan, sel!(accessibilityDisclosureLevel)));
}

#[test]
fn clipped_outline_filters_visible_rows_by_viewport_and_hidden_state() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut scroll = Node::new(Role::ScrollView);
    scroll.set_clips_children();
    scroll.set_bounds(Rect::new(0.0, 0.0, 200.0, 40.0));
    scroll.set_children(vec![NodeId(2)]);

    let mut tree = Node::new(Role::Tree);
    tree.set_bounds(Rect::new(0.0, -20.0, 200.0, 80.0));
    tree.set_children(vec![NodeId(3), NodeId(4), NodeId(5), NodeId(6), NodeId(7)]);

    let row_at = |y0: f64, y1: f64| {
        let mut n = Node::new(Role::TreeItem);
        n.set_level(0);
        n.set_bounds(Rect::new(0.0, y0, 200.0, y1));
        n
    };
    let r_above = row_at(-20.0, 0.0);
    let r_vis1 = row_at(0.0, 20.0);
    let mut r_hidden_focused = row_at(10.0, 30.0);
    r_hidden_focused.set_hidden();
    let r_vis2 = row_at(20.0, 40.0);
    let r_below = row_at(40.0, 60.0);

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), scroll),
            (NodeId(2), tree),
            (NodeId(3), r_above),
            (NodeId(4), r_vis1),
            (NodeId(5), r_hidden_focused),
            (NodeId(6), r_vis2),
            (NodeId(7), r_below),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(5),
        kind: UpdateKind::Full,
    });

    let outline = platform_node(&ctx, NodeId(2));
    let all = ax_rows(&outline).expect("AXRows");
    assert_eq!(
        row_ids(&all, &ctx),
        vec![NodeId(3), NodeId(4), NodeId(5), NodeId(6), NodeId(7)]
    );
    let vis = ax_visible_rows(&outline).expect("AXVisibleRows");
    assert_eq!(row_ids(&vis, &ctx), vec![NodeId(4), NodeId(6)]);
}

#[test]
fn treegrid_and_table_rows_expose_index_level_disclosing_and_visible_rows() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(20)]);

    let mut tg = Node::new(Role::TreeGrid);
    tg.set_children(vec![NodeId(2), NodeId(3)]);

    let mut header = Node::new(Role::Row);
    header.set_children(vec![NodeId(4)]);
    let hdr_cell = Node::new(Role::ColumnHeader);

    let mut body = Node::new(Role::RowGroup);
    body.set_children(vec![NodeId(5), NodeId(6)]);

    let mut row1 = Node::new(Role::Row);
    row1.set_level(0);
    row1.set_expanded(true);
    row1.set_selected(true);

    let mut row2 = Node::new(Role::Row);
    row2.set_level(1);
    row2.set_row_index(42);

    let mut list = Node::new(Role::ListBox);
    list.set_children(vec![NodeId(21)]);
    let opt = Node::new(Role::ListBoxOption);

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), tg),
            (NodeId(2), header),
            (NodeId(3), body),
            (NodeId(4), hdr_cell),
            (NodeId(5), row1),
            (NodeId(6), row2),
            (NodeId(20), list),
            (NodeId(21), opt),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(5),
        kind: UpdateKind::Full,
    });

    let grid = platform_node(&ctx, NodeId(1));
    assert!(allowed(&grid, sel!(accessibilityRows)));
    assert!(allowed(&grid, sel!(accessibilityVisibleRows)));
    assert_eq!(
        row_ids(&ax_rows(&grid).unwrap(), &ctx),
        vec![NodeId(2), NodeId(5), NodeId(6)]
    );
    assert_eq!(
        row_ids(&ax_selected_rows(&grid).unwrap(), &ctx),
        vec![NodeId(5)]
    );

    let hdr = platform_node(&ctx, NodeId(2));
    assert_eq!(ax_index(&hdr), 0);
    assert!(!allowed(&hdr, sel!(accessibilityDisclosureLevel)));
    assert!(!allowed(&hdr, sel!(isAccessibilityDisclosed)));

    let r1 = platform_node(&ctx, NodeId(5));
    assert_eq!(ax_index(&r1), 1);
    assert_eq!(ax_disclosure_level(&r1), 0);
    assert!(allowed(&r1, sel!(isAccessibilityDisclosed)));
    assert!(ax_disclosed(&r1));

    // Explicit virtual row_index overrides mounted position.
    let r2 = platform_node(&ctx, NodeId(6));
    assert_eq!(ax_index(&r2), 42);
    assert_eq!(ax_disclosure_level(&r2), 1);
    assert!(!allowed(&r2, sel!(isAccessibilityDisclosed)));

    // ListBox exposes AXVisibleRows with its options.
    let lb = platform_node(&ctx, NodeId(20));
    assert!(allowed(&lb, sel!(accessibilityVisibleRows)));
    assert_eq!(row_ids(&ax_visible_rows(&lb).unwrap(), &ctx), vec![NodeId(21)]);
}

#[test]
fn nested_tree_items_compute_preorder_index_and_implicit_depth() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut tree = Node::new(Role::Tree);
    tree.set_children(vec![NodeId(2), NodeId(5)]);
    let mut a = Node::new(Role::TreeItem);
    a.set_children(vec![NodeId(3)]);
    let mut a1 = Node::new(Role::TreeItem);
    a1.set_children(vec![NodeId(4)]);
    let a1a = Node::new(Role::TreeItem);
    let b = Node::new(Role::TreeItem);

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), tree),
            (NodeId(2), a),
            (NodeId(3), a1),
            (NodeId(4), a1a),
            (NodeId(5), b),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(2),
        kind: UpdateKind::Full,
    });

    let outline = platform_node(&ctx, NodeId(1));
    assert_eq!(
        row_ids(&ax_rows(&outline).unwrap(), &ctx),
        vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)]
    );
    assert_eq!(
        (ax_index(&platform_node(&ctx, NodeId(2))), ax_disclosure_level(&platform_node(&ctx, NodeId(2)))),
        (0, 0)
    );
    assert_eq!(
        (ax_index(&platform_node(&ctx, NodeId(3))), ax_disclosure_level(&platform_node(&ctx, NodeId(3)))),
        (1, 1)
    );
    assert_eq!(
        (ax_index(&platform_node(&ctx, NodeId(4))), ax_disclosure_level(&platform_node(&ctx, NodeId(4)))),
        (2, 2)
    );
    assert_eq!(
        (ax_index(&platform_node(&ctx, NodeId(5))), ax_disclosure_level(&platform_node(&ctx, NodeId(5)))),
        (3, 0)
    );
}

#[test]
fn table_cells_expose_column_and_row_headers_and_table_ax_header() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(20), NodeId(30), NodeId(40), NodeId(41)]);

    let mut table = Node::new(Role::Table);
    table.set_children(vec![NodeId(2), NodeId(6), NodeId(10)]);

    let mut hdr_row = Node::new(Role::Row);
    hdr_row.set_children(vec![NodeId(3), NodeId(4), NodeId(5)]);
    let col_h0 = Node::new(Role::ColumnHeader);
    let col_h1 = Node::new(Role::ColumnHeader);
    let col_h2 = Node::new(Role::ColumnHeader);

    let mut row1 = Node::new(Role::Row);
    row1.set_children(vec![NodeId(7), NodeId(8), NodeId(9)]);
    let row_h1 = Node::new(Role::RowHeader);
    let cell_1_1 = Node::new(Role::Cell);
    let cell_1_2 = Node::new(Role::Cell);

    let mut row2 = Node::new(Role::Row);
    row2.set_children(vec![NodeId(11), NodeId(12), NodeId(13)]);
    let row_h2 = Node::new(Role::RowHeader);
    let cell_2_1 = Node::new(Role::Cell);
    let cell_2_2 = Node::new(Role::Cell);

    let mut headerless = Node::new(Role::Table);
    headerless.set_children(vec![NodeId(21)]);
    let mut hl_row = Node::new(Role::Row);
    hl_row.set_children(vec![NodeId(22)]);
    let hl_cell = Node::new(Role::Cell);

    let mut layout_table = Node::new(Role::GenericContainer);
    layout_table.set_children(vec![NodeId(31)]);
    let mut lt_row = Node::new(Role::GenericContainer);
    lt_row.set_children(vec![NodeId(32)]);
    let lt_cell = Node::new(Role::GenericContainer);

    let orphan_cell = Node::new(Role::Cell);
    let plain_btn = Node::new(Role::Button);

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), table),
            (NodeId(2), hdr_row),
            (NodeId(3), col_h0),
            (NodeId(4), col_h1),
            (NodeId(5), col_h2),
            (NodeId(6), row1),
            (NodeId(7), row_h1),
            (NodeId(8), cell_1_1),
            (NodeId(9), cell_1_2),
            (NodeId(10), row2),
            (NodeId(11), row_h2),
            (NodeId(12), cell_2_1),
            (NodeId(13), cell_2_2),
            (NodeId(20), headerless),
            (NodeId(21), hl_row),
            (NodeId(22), hl_cell),
            (NodeId(30), layout_table),
            (NodeId(31), lt_row),
            (NodeId(32), lt_cell),
            (NodeId(40), orphan_cell),
            (NodeId(41), plain_btn),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(8),
        kind: UpdateKind::Full,
    });

    let t = platform_node(&ctx, NodeId(1));
    assert!(allowed(&t, sel!(accessibilityHeader)));
    assert!(allowed(&t, sel!(accessibilityColumnHeaderUIElements)));
    assert!(allowed(&t, sel!(accessibilityRowHeaderUIElements)));
    assert_eq!(node_id_of(&ax_header(&t).expect("AXHeader"), &ctx), NodeId(2));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&t).unwrap(), &ctx),
        vec![NodeId(3), NodeId(4), NodeId(5)]
    );
    assert_eq!(
        row_ids(&ax_row_header_ui_elements(&t).unwrap(), &ctx),
        vec![NodeId(7), NodeId(11)]
    );

    let c11 = platform_node(&ctx, NodeId(8));
    assert!(allowed(&c11, sel!(accessibilityColumnHeaderUIElements)));
    assert!(allowed(&c11, sel!(accessibilityRowHeaderUIElements)));
    assert!(!allowed(&c11, sel!(accessibilityHeader)));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&c11).unwrap(), &ctx),
        vec![NodeId(4)]
    );
    assert_eq!(
        row_ids(&ax_row_header_ui_elements(&c11).unwrap(), &ctx),
        vec![NodeId(7)]
    );

    let c22 = platform_node(&ctx, NodeId(13));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&c22).unwrap(), &ctx),
        vec![NodeId(5)]
    );
    assert_eq!(
        row_ids(&ax_row_header_ui_elements(&c22).unwrap(), &ctx),
        vec![NodeId(11)]
    );

    // Header cells exclude themselves on their own axis while keeping cross-axis headers.
    let ch1 = platform_node(&ctx, NodeId(4));
    assert!(allowed(&ch1, sel!(accessibilityColumnHeaderUIElements)));
    assert!(allowed(&ch1, sel!(accessibilityRowHeaderUIElements)));
    assert!(!allowed(&ch1, sel!(accessibilityHeader)));
    assert_eq!(row_ids(&ax_column_header_ui_elements(&ch1).unwrap(), &ctx), vec![]);
    assert_eq!(row_ids(&ax_row_header_ui_elements(&ch1).unwrap(), &ctx), vec![]);

    let rh1 = platform_node(&ctx, NodeId(7));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&rh1).unwrap(), &ctx),
        vec![NodeId(3)]
    );
    assert_eq!(row_ids(&ax_row_header_ui_elements(&rh1).unwrap(), &ctx), vec![]);

    // Headerless table does not advertise AXHeader.
    let ht = platform_node(&ctx, NodeId(20));
    assert!(!allowed(&ht, sel!(accessibilityHeader)));
    assert!(ax_header(&ht).is_none());
    assert_eq!(row_ids(&ax_column_header_ui_elements(&ht).unwrap(), &ctx), vec![]);
    let hlc = platform_node(&ctx, NodeId(22));
    assert!(allowed(&hlc, sel!(accessibilityColumnHeaderUIElements)));
    assert_eq!(row_ids(&ax_column_header_ui_elements(&hlc).unwrap(), &ctx), vec![]);

    // Non-table nodes, layout tables, rows, and orphan cells reject all header selectors.
    for id in [NodeId(2), NodeId(30), NodeId(32), NodeId(40), NodeId(41)] {
        let n = platform_node(&ctx, id);
        assert!(!allowed(&n, sel!(accessibilityColumnHeaderUIElements)));
        assert!(!allowed(&n, sel!(accessibilityRowHeaderUIElements)));
        assert!(!allowed(&n, sel!(accessibilityHeader)));
        assert!(ax_column_header_ui_elements(&n).is_none());
        assert!(ax_row_header_ui_elements(&n).is_none());
        assert!(ax_header(&n).is_none());
    }
}

#[test]
fn merged_column_and_row_header_spans_resolve_cleanly() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut grid = Node::new(Role::Grid);
    grid.set_children(vec![NodeId(2), NodeId(10)]);

    let mut thead = Node::new(Role::RowGroup);
    thead.set_children(vec![NodeId(3), NodeId(7)]);

    let mut hdr0 = Node::new(Role::Row);
    hdr0.set_children(vec![NodeId(4), NodeId(5), NodeId(6)]);
    let mut col_region = Node::new(Role::ColumnHeader);
    col_region.set_row_span(2);
    let mut col_quarter = Node::new(Role::ColumnHeader);
    col_quarter.set_column_span(2);
    let mut col_notes = Node::new(Role::ColumnHeader);
    col_notes.set_row_span(2);

    let mut hdr1 = Node::new(Role::Row);
    hdr1.set_children(vec![NodeId(8), NodeId(9)]);
    let col_rev = Node::new(Role::ColumnHeader);
    let col_cost = Node::new(Role::ColumnHeader);

    let mut tbody = Node::new(Role::RowGroup);
    tbody.set_children(vec![NodeId(11), NodeId(16)]);

    let mut body0 = Node::new(Role::Row);
    body0.set_children(vec![NodeId(12), NodeId(13), NodeId(14), NodeId(15)]);
    let mut row_emea = Node::new(Role::RowHeader);
    row_emea.set_row_span(2);
    let c_2_1 = Node::new(Role::GridCell);
    let c_2_2 = Node::new(Role::GridCell);
    let c_2_3 = Node::new(Role::GridCell);

    let mut body1 = Node::new(Role::Row);
    body1.set_children(vec![NodeId(17), NodeId(18)]);
    let mut c_3_merged = Node::new(Role::GridCell);
    c_3_merged.set_column_span(2);
    let c_3_3 = Node::new(Role::GridCell);

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), grid),
            (NodeId(2), thead),
            (NodeId(3), hdr0),
            (NodeId(4), col_region),
            (NodeId(5), col_quarter),
            (NodeId(6), col_notes),
            (NodeId(7), hdr1),
            (NodeId(8), col_rev),
            (NodeId(9), col_cost),
            (NodeId(10), tbody),
            (NodeId(11), body0),
            (NodeId(12), row_emea),
            (NodeId(13), c_2_1),
            (NodeId(14), c_2_2),
            (NodeId(15), c_2_3),
            (NodeId(16), body1),
            (NodeId(17), c_3_merged),
            (NodeId(18), c_3_3),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(13),
        kind: UpdateKind::Full,
    });

    // Dedicated header RowGroup is exposed as AXHeader.
    let g = platform_node(&ctx, NodeId(1));
    assert!(allowed(&g, sel!(accessibilityHeader)));
    assert_eq!(node_id_of(&ax_header(&g).expect("AXHeader"), &ctx), NodeId(2));

    // Data cells under merged column header receive both super-header and sub-header.
    let n13 = platform_node(&ctx, NodeId(13));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&n13).unwrap(), &ctx),
        vec![NodeId(5), NodeId(8)]
    );
    assert_eq!(
        row_ids(&ax_row_header_ui_elements(&n13).unwrap(), &ctx),
        vec![NodeId(12)]
    );

    let n14 = platform_node(&ctx, NodeId(14));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&n14).unwrap(), &ctx),
        vec![NodeId(5), NodeId(9)]
    );
    assert_eq!(
        row_ids(&ax_row_header_ui_elements(&n14).unwrap(), &ctx),
        vec![NodeId(12)]
    );

    // Merged data cell in row 3 resolves spanned row header and every overlapping column header.
    let n17 = platform_node(&ctx, NodeId(17));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&n17).unwrap(), &ctx),
        vec![NodeId(5), NodeId(8), NodeId(9)]
    );
    assert_eq!(
        row_ids(&ax_row_header_ui_elements(&n17).unwrap(), &ctx),
        vec![NodeId(12)]
    );

    let n18 = platform_node(&ctx, NodeId(18));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&n18).unwrap(), &ctx),
        vec![NodeId(6)]
    );
    assert_eq!(
        row_ids(&ax_row_header_ui_elements(&n18).unwrap(), &ctx),
        vec![NodeId(12)]
    );

    // Sub-header points up to its ancestor super-header without creating a cycle back down.
    let rev = platform_node(&ctx, NodeId(8));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&rev).unwrap(), &ctx),
        vec![NodeId(5)]
    );
    let quarter = platform_node(&ctx, NodeId(5));
    assert_eq!(row_ids(&ax_column_header_ui_elements(&quarter).unwrap(), &ctx), vec![]);

    // Row header resolves its column header and excludes itself from row headers.
    let emea = platform_node(&ctx, NodeId(12));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&emea).unwrap(), &ctx),
        vec![NodeId(4)]
    );
    assert_eq!(row_ids(&ax_row_header_ui_elements(&emea).unwrap(), &ctx), vec![]);
}

#[test]
fn treegrid_virtual_indices_and_nested_table_headers_stay_scoped() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut tg = Node::new(Role::TreeGrid);
    tg.set_children(vec![NodeId(2)]);

    // Mixed RowGroup containing both header and body rows must fall back to the header Row.
    let mut all_group = Node::new(Role::RowGroup);
    all_group.set_children(vec![NodeId(3), NodeId(6)]);

    let mut hdr_row = Node::new(Role::Row);
    hdr_row.set_row_index(0);
    hdr_row.set_children(vec![NodeId(4), NodeId(5)]);
    let mut tg_h0 = Node::new(Role::ColumnHeader);
    tg_h0.set_column_index(0);
    let mut tg_h1 = Node::new(Role::ColumnHeader);
    tg_h1.set_column_index(1);

    let mut body_row = Node::new(Role::Row);
    body_row.set_row_index(100);
    body_row.set_children(vec![NodeId(7), NodeId(8)]);
    let mut tg_rh = Node::new(Role::RowHeader);
    tg_rh.set_column_index(0);
    let mut tg_cell = Node::new(Role::GridCell);
    tg_cell.set_column_index(1);
    tg_cell.set_children(vec![NodeId(9)]);

    let mut inner_table = Node::new(Role::Table);
    inner_table.set_children(vec![NodeId(10), NodeId(12)]);
    let mut inner_hdr_row = Node::new(Role::Row);
    inner_hdr_row.set_children(vec![NodeId(11)]);
    let inner_ch = Node::new(Role::ColumnHeader);
    let mut inner_body_row = Node::new(Role::Row);
    inner_body_row.set_children(vec![NodeId(13)]);
    let inner_cell = Node::new(Role::Cell);

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), tg),
            (NodeId(2), all_group),
            (NodeId(3), hdr_row),
            (NodeId(4), tg_h0),
            (NodeId(5), tg_h1),
            (NodeId(6), body_row),
            (NodeId(7), tg_rh),
            (NodeId(8), tg_cell),
            (NodeId(9), inner_table),
            (NodeId(10), inner_hdr_row),
            (NodeId(11), inner_ch),
            (NodeId(12), inner_body_row),
            (NodeId(13), inner_cell),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(8),
        kind: UpdateKind::Full,
    });

    let outer = platform_node(&ctx, NodeId(1));
    assert_eq!(node_id_of(&ax_header(&outer).expect("AXHeader"), &ctx), NodeId(3));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&outer).unwrap(), &ctx),
        vec![NodeId(4), NodeId(5)]
    );

    let outer_cell = platform_node(&ctx, NodeId(8));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&outer_cell).unwrap(), &ctx),
        vec![NodeId(5)]
    );
    assert_eq!(
        row_ids(&ax_row_header_ui_elements(&outer_cell).unwrap(), &ctx),
        vec![NodeId(7)]
    );

    let inner = platform_node(&ctx, NodeId(9));
    assert_eq!(node_id_of(&ax_header(&inner).expect("inner AXHeader"), &ctx), NodeId(10));
    let inner_c = platform_node(&ctx, NodeId(13));
    assert_eq!(
        row_ids(&ax_column_header_ui_elements(&inner_c).unwrap(), &ctx),
        vec![NodeId(11)]
    );
    assert_eq!(row_ids(&ax_row_header_ui_elements(&inner_c).unwrap(), &ctx), vec![]);
}

#[test]
fn action_selectors_drop_tree_borrow_before_reentrant_action_handler() {
    super::super::adapter::tests::on_main();
}

fn action_selectors_drop_tree_borrow_before_reentrant_action_handler_on_main() {
    use std::cell::Cell;
    use rune_objc::foundation::{NSNumber, NSObject};
    use rune_objc::{AnyObject, NSString};
    use super::super::adapter::Adapter;
    use super::super::ns_string;
    use super::super::roles::{SCROLL_DOWN_BY_PAGE_ACTION, SCROLL_TO_VISIBLE_ACTION};

    struct Reentrant(Rc<RefCell<Option<Adapter>>>, Rc<RefCell<Vec<Action>>>, Rc<Cell<usize>>);
    impl ActionHandler for Reentrant {
        fn do_action(&mut self, req: ActionRequest) {
            self.1.borrow_mut().push(req.action);
            let mut slot = self.0.borrow_mut();
            let adapter = slot.as_mut().expect("adapter");
            let n = self.2.get();
            let mut root = Node::new(Role::Window);
            root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);
            root.set_label(format!("tick-{n}"));
            let ev_u = adapter.update_if_active(|| TreeUpdate {
                nodes: vec![(NodeId(0), root)], tree: None, tree_id: TreeId::ROOT, focus: NodeId(3), kind: UpdateKind::Incremental,
            });
            assert!(ev_u.is_some());
            drop(ev_u);
            let ev_f = adapter.update_view_focus_state(n % 2 == 0);
            assert!(ev_f.is_some());
            drop(ev_f);
            self.2.set(n + 1);
        }
    }

    let (slot, actions, reentered) = (Rc::new(RefCell::new(None)), Rc::new(RefCell::new(Vec::new())), Rc::new(Cell::new(0)));
    let mut adapter = Adapter::new_for_test(
        true,
        Reentrant(Rc::clone(&slot), Rc::clone(&actions), Rc::clone(&reentered)),
    );
    assert!(adapter.activate_placeholder());

    let (mut root, mut slider, mut btn, mut tree, mut branch, mut leaf, mut scroll) = (
        Node::new(Role::Window), Node::new(Role::Slider), Node::new(Role::Button),
        Node::new(Role::Tree), Node::new(Role::TreeItem), Node::new(Role::TreeItem),
        Node::new(Role::ScrollView),
    );
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);
    slider.add_action(Action::Increment); slider.add_action(Action::Decrement);
    btn.add_action(Action::Focus); btn.add_action(Action::Click);
    tree.set_children(vec![NodeId(6), NodeId(7)]);
    branch.set_expanded(false); branch.add_action(Action::Expand);
    leaf.set_selected(false); leaf.add_action(Action::Click);
    scroll.set_scroll_y(0.0); scroll.set_scroll_y_min(0.0); scroll.set_scroll_y_max(400.0);
    scroll.add_action(Action::ScrollIntoView); scroll.add_action(Action::ScrollDown);

    let init_ev = adapter.update_if_active(|| TreeUpdate {
        nodes: vec![
            (NodeId(0), root), (NodeId(1), Node::new(Role::TextInput)), (NodeId(2), slider),
            (NodeId(3), btn), (NodeId(4), tree), (NodeId(5), scroll),
            (NodeId(6), branch), (NodeId(7), leaf),
        ],
        tree: Some(TreeInfo::new(NodeId(0))), tree_id: TreeId::ROOT, focus: NodeId(3), kind: UpdateKind::Full,
    });
    assert!(init_ev.is_some());
    drop(init_ev);

    let ctx = adapter.context_for_test().expect("active context");
    *slot.borrow_mut() = Some(adapter);
    let (text_el, slider_el, btn_el, branch_el, leaf_el, scroll_el) = (
        platform_node(&ctx, NodeId(1)), platform_node(&ctx, NodeId(2)),
        platform_node(&ctx, NodeId(3)), platform_node(&ctx, NodeId(6)),
        platform_node(&ctx, NodeId(7)), platform_node(&ctx, NodeId(5)),
    );
    let (s, num) = (NSString::from_str("hello"), NSNumber::new_f64(7.0));
    let (s_arg, num_arg): (*const AnyObject, *const AnyObject) =
        (s.as_objc_ptr(), num.as_objc_ptr().cast_const());
    let unsupported = NSObject::new();
    let bad_arg: *const AnyObject = unsupported.as_objc_ptr().cast_const();
    unsafe {
        let () = msg_send![&*text_el, setAccessibilityValue: s_arg];
        let () = msg_send![&*slider_el, setAccessibilityValue: num_arg];
        let () = msg_send![&*text_el, setAccessibilityValue: bad_arg];
        let () = msg_send![&*btn_el, setAccessibilityFocused: objc_bool(true)];
        let ok: BOOL = msg_send![&*btn_el, accessibilityPerformPress]; assert!(from_objc_bool(ok));
        let ok: BOOL = msg_send![&*slider_el, accessibilityPerformIncrement]; assert!(from_objc_bool(ok));
        let ok: BOOL = msg_send![&*slider_el, accessibilityPerformDecrement]; assert!(from_objc_bool(ok));
        let () = msg_send![&*leaf_el, setAccessibilitySelected: objc_bool(true)];
        let () = msg_send![&*branch_el, setAccessibilityDisclosed: objc_bool(true)];
        let ok: BOOL = msg_send![&*leaf_el, accessibilityPerformPick]; assert!(from_objc_bool(ok));
        let () = msg_send![&*scroll_el, accessibilityPerformAction: ns_string!(SCROLL_TO_VISIBLE_ACTION)];
        let () = msg_send![&*scroll_el, accessibilityPerformAction: ns_string!(SCROLL_DOWN_BY_PAGE_ACTION)];
    }
    *slot.borrow_mut() = None;
    assert_eq!(reentered.get(), 11);
    assert_eq!(*actions.borrow(), vec![
        Action::SetValue, Action::SetValue, Action::Focus, Action::Click, Action::Increment,
        Action::Decrement, Action::Click, Action::Expand, Action::Click,
        Action::ScrollIntoView, Action::ScrollDown,
    ]);
}

#[test]
fn action_selector_catches_panicking_handler() {
    struct PanickingActions;
    impl ActionHandler for PanickingActions {
        fn do_action(&mut self, _req: ActionRequest) {
            panic!("handler failure");
        }
    }
    let (mut root, mut btn) = (Node::new(Role::Window), Node::new(Role::Button));
    root.set_children(vec![NodeId(1)]);
    btn.add_action(Action::Click);
    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![(NodeId(0), root), (NodeId(1), btn)],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let ctx = Context::new(
        Weak::default(),
        tree,
        Rc::new(ActionHandlerWrapper::new(PanickingActions)),
    );
    let btn_el = platform_node(&ctx, NodeId(1));
    let ok: BOOL = unsafe { msg_send![&*btn_el, accessibilityPerformPress] };
    assert!(!from_objc_bool(ok));
}

super::super::adapter::tests::register_main_thread_tests! {
    action_selectors_drop_tree_borrow_before_reentrant_action_handler => action_selectors_drop_tree_borrow_before_reentrant_action_handler_on_main,
}

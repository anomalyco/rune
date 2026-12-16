//! Unit tests for UIA `IScrollProvider`, `PartialScrollOffset`, two-axis `ActionBatchHandler`,
//! finite overflow math, and scroll property-change notifications.

use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::com::{ComPtr, Variant as ComVariant};
use windows_sys::Win32::{
    System::Variant::{VT_BOOL, VT_R8},
    UI::Accessibility::*,
};

use super::com::{IRawElementProviderSimple, IScrollProvider, test_client};

use crate::{
    A11yTree, Action, ActionData, ActionRequest, Node, NodeId, NodeRef, Point, Rect, Role,
    ScrollUnit, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::context::{
    ActionBatchHandler, ActionHandlerNoMut, Context, PartialScrollOffset, ScrollOffsetHandler,
    WindowHandle,
};
use super::table_scroll::{offset_for_percent, scroll_percent, scroll_view_size};
use super::util::{
    QueuedEvent, element_not_available, element_not_enabled, invalid_arg, invalid_operation,
};
use super::wrapper::NodeWrapper;

struct RecordingActions(Arc<Mutex<Vec<ActionRequest>>>);

impl ActionHandlerNoMut for RecordingActions {
    fn do_action(&self, request: ActionRequest) {
        self.0.lock().unwrap().push(request);
    }
}

fn make_context(nodes: Vec<(NodeId, Node)>) -> (Arc<Context>, Arc<Mutex<Vec<ActionRequest>>>) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    let ctx = Context::new(
        WindowHandle(ptr::null_mut()),
        tree,
        Arc::new(RecordingActions(Arc::clone(&actions))),
        false,
    );
    (ctx, actions)
}

fn make_context_with_partial(
    nodes: Vec<(NodeId, Node)>,
) -> (
    Arc<Context>,
    Arc<Mutex<Vec<ActionRequest>>>,
    Arc<Mutex<Vec<PartialScrollOffset>>>,
) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let partials = Arc::new(Mutex::new(Vec::new()));
    let partials_cb = Arc::clone(&partials);
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    let ctx = Context::new_with_handlers(
        WindowHandle(ptr::null_mut()),
        tree,
        Arc::new(RecordingActions(Arc::clone(&actions))),
        Some(ScrollOffsetHandler::new(move |offset| {
            partials_cb.lock().unwrap().push(offset);
        })),
        None,
        false,
    );
    (ctx, actions, partials)
}

fn make_context_with_batch(
    nodes: Vec<(NodeId, Node)>,
) -> (
    Arc<Context>,
    Arc<Mutex<Vec<ActionRequest>>>,
    Arc<Mutex<Vec<Vec<ActionRequest>>>>,
) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let batches = Arc::new(Mutex::new(Vec::new()));
    let batches_cb = Arc::clone(&batches);
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    let ctx = Context::new_with_handlers(
        WindowHandle(ptr::null_mut()),
        tree,
        Arc::new(RecordingActions(Arc::clone(&actions))),
        None,
        Some(ActionBatchHandler::new(move |requests| {
            batches_cb.lock().unwrap().push(requests);
        })),
        false,
    );
    (ctx, actions, batches)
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

fn scroll_pattern(context: &Arc<Context>, key: &str) -> ComPtr<IScrollProvider> {
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::get_pattern_provider(&provider_for(context, key), UIA_ScrollPatternId) }
        .unwrap_or_else(|e| panic!("{key} must expose UIA_ScrollPatternId: {e:?}"))
        .unwrap_or_else(|| panic!("{key} must return non-null IScrollProvider"))
        .cast()
        .expect("cast to IScrollProvider")
}

fn variant_f64(val: &ComVariant) -> f64 {
    assert_eq!(val.vt(), VT_R8);
    // SAFETY: `vt()` was verified to be `VT_R8`.
    unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.dblVal }
}

fn variant_bool(val: &ComVariant) -> bool {
    assert_eq!(val.vt(), VT_BOOL);
    // SAFETY: `vt()` was verified to be `VT_BOOL`.
    unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.boolVal != 0 }
}

#[test]
fn scroll_view_exposes_properties_and_dispatches_scroll_and_set_scroll_percent() {
    let mut root = Node::new(Role::Window);
    root.set_children((1..=9).map(NodeId).collect::<Vec<_>>());

    let mut pane = Node::new(Role::ScrollView);
    pane.set_author_id("pane");
    pane.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
    pane.set_scroll_y(200.0);
    pane.set_scroll_y_min(0.0);
    pane.set_scroll_y_max(800.0);
    pane.add_action(Action::ScrollUp);
    pane.add_action(Action::ScrollDown);
    pane.add_action(Action::SetScrollOffset);

    let mut strip = Node::new(Role::ScrollView);
    strip.set_author_id("strip");
    strip.set_bounds(Rect::new(0.0, 0.0, 300.0, 100.0));
    strip.set_scroll_y(0.0);
    strip.set_scroll_y_min(0.0);
    strip.set_scroll_y_max(0.0);
    strip.set_scroll_x(300.0);
    strip.set_scroll_x_min(0.0);
    strip.set_scroll_x_max(600.0);
    strip.add_action(Action::ScrollUp);
    strip.add_action(Action::ScrollDown);
    strip.add_action(Action::ScrollLeft);
    strip.add_action(Action::ScrollRight);
    strip.add_action(Action::SetScrollOffset);

    let mut board = Node::new(Role::ScrollView);
    board.set_author_id("board");
    board.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
    board.set_scroll_x(50.0);
    board.set_scroll_x_min(0.0);
    board.set_scroll_x_max(200.0);
    board.set_scroll_y(100.0);
    board.set_scroll_y_min(0.0);
    board.set_scroll_y_max(400.0);
    board.add_action(Action::ScrollUp);
    board.add_action(Action::ScrollDown);
    board.add_action(Action::ScrollLeft);
    board.add_action(Action::ScrollRight);
    board.add_action(Action::SetScrollOffset);

    let mut fits = Node::new(Role::ScrollView);
    fits.set_author_id("fits");
    fits.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
    fits.set_scroll_y(0.0);
    fits.set_scroll_y_min(0.0);
    fits.set_scroll_y_max(0.0);
    fits.add_action(Action::ScrollUp);
    fits.add_action(Action::ScrollDown);
    fits.add_action(Action::SetScrollOffset);

    let mut disabled = Node::new(Role::ScrollView);
    disabled.set_author_id("disabled");
    disabled.set_disabled();
    disabled.set_scroll_y(0.0);
    disabled.set_scroll_y_min(0.0);
    disabled.set_scroll_y_max(400.0);
    disabled.add_action(Action::ScrollDown);
    disabled.add_action(Action::SetScrollOffset);

    let mut list = Node::new(Role::ListBox);
    list.set_author_id("list");
    list.set_bounds(Rect::new(0.0, 0.0, 150.0, 100.0));
    list.set_scroll_y(0.0);
    list.set_scroll_y_min(0.0);
    list.set_scroll_y_max(300.0);
    list.add_action(Action::ScrollDown);
    list.add_action(Action::SetScrollOffset);

    let mut button = Node::new(Role::Button);
    button.set_author_id("btn");

    let mut ro_proxy = Node::new(Role::GenericContainer);
    ro_proxy.set_author_id("ro_proxy");
    ro_proxy.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
    ro_proxy.set_scroll_y(25.0);
    ro_proxy.set_scroll_y_min(0.0);
    ro_proxy.set_scroll_y_max(400.0);

    let mut ro_scrollview = Node::new(Role::ScrollView);
    ro_scrollview.set_author_id("ro_scrollview");
    ro_scrollview.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
    ro_scrollview.set_scroll_y(25.0);
    ro_scrollview.set_scroll_y_min(0.0);
    ro_scrollview.set_scroll_y_max(400.0);

    let (context, actions) = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), pane),
        (NodeId(2), strip),
        (NodeId(3), board),
        (NodeId(4), fits),
        (NodeId(5), disabled),
        (NodeId(6), list),
        (NodeId(7), button),
        (NodeId(8), ro_proxy),
        (NodeId(9), ro_scrollview),
    ]);

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        for key in ["btn", "fits", "ro_proxy", "ro_scrollview"] {
            assert!(
                test_client::get_pattern_provider(&provider_for(&context, key), UIA_ScrollPatternId)
                    .unwrap()
                    .is_none(),
                "{key} must not expose UIA_ScrollPatternId"
            );
        }

        let pane_pat = scroll_pattern(&context, "pane");
        assert!(!test_client::horizontally_scrollable(&pane_pat).unwrap());
        assert!(test_client::vertically_scrollable(&pane_pat).unwrap());
        assert_eq!(test_client::horizontal_scroll_percent(&pane_pat).unwrap(), UIA_ScrollPatternNoScroll);
        assert_eq!(test_client::vertical_scroll_percent(&pane_pat).unwrap(), 25.0);
        assert_eq!(test_client::horizontal_view_size(&pane_pat).unwrap(), 100.0);
        assert_eq!(test_client::vertical_view_size(&pane_pat).unwrap(), 20.0);

        test_client::scroll(&pane_pat, ScrollAmount_NoAmount, ScrollAmount_LargeIncrement).unwrap();
        test_client::scroll(&pane_pat, ScrollAmount_NoAmount, ScrollAmount_SmallDecrement).unwrap();
        test_client::scroll(&pane_pat, ScrollAmount_NoAmount, ScrollAmount_NoAmount).unwrap();
        assert_eq!(test_client::scroll(&pane_pat, ScrollAmount_SmallIncrement, ScrollAmount_NoAmount), Err(invalid_operation()));
        assert_eq!(test_client::scroll(&pane_pat, ScrollAmount_NoAmount, 99), Err(invalid_arg()));
        test_client::set_scroll_percent(&pane_pat, UIA_ScrollPatternNoScroll, 75.0).unwrap();
        assert_eq!(test_client::set_scroll_percent(&pane_pat, 50.0, UIA_ScrollPatternNoScroll), Err(invalid_operation()));
        assert_eq!(test_client::set_scroll_percent(&pane_pat, UIA_ScrollPatternNoScroll, 101.0), Err(invalid_arg()));
        assert_eq!(test_client::set_scroll_percent(&pane_pat, UIA_ScrollPatternNoScroll, f64::NAN), Err(invalid_arg()));

        let strip_pat = scroll_pattern(&context, "strip");
        assert!(test_client::horizontally_scrollable(&strip_pat).unwrap());
        assert!(!test_client::vertically_scrollable(&strip_pat).unwrap());
        assert_eq!(test_client::horizontal_scroll_percent(&strip_pat).unwrap(), 50.0);
        assert_eq!(test_client::vertical_scroll_percent(&strip_pat).unwrap(), UIA_ScrollPatternNoScroll);
        assert!((test_client::horizontal_view_size(&strip_pat).unwrap() - (300.0 / 900.0 * 100.0)).abs() < 1e-9);
        assert_eq!(test_client::vertical_view_size(&strip_pat).unwrap(), 100.0);
        test_client::scroll(&strip_pat, ScrollAmount_LargeIncrement, ScrollAmount_NoAmount).unwrap();
        assert_eq!(test_client::scroll(&strip_pat, ScrollAmount_SmallIncrement, ScrollAmount_SmallIncrement), Err(invalid_operation()));
        test_client::set_scroll_percent(&strip_pat, 100.0, UIA_ScrollPatternNoScroll).unwrap();

        let board_pat = scroll_pattern(&context, "board");
        assert!(test_client::horizontally_scrollable(&board_pat).unwrap());
        assert!(test_client::vertically_scrollable(&board_pat).unwrap());
        assert_eq!(test_client::horizontal_scroll_percent(&board_pat).unwrap(), 25.0);
        assert_eq!(test_client::vertical_scroll_percent(&board_pat).unwrap(), 25.0);
        assert_eq!(test_client::horizontal_view_size(&board_pat).unwrap(), 50.0);
        assert_eq!(test_client::vertical_view_size(&board_pat).unwrap(), 20.0);
        test_client::scroll(&board_pat, ScrollAmount_SmallDecrement, ScrollAmount_LargeIncrement).unwrap();
        test_client::set_scroll_percent(&board_pat, 50.0, UIA_ScrollPatternNoScroll).unwrap();
        test_client::set_scroll_percent(&board_pat, UIA_ScrollPatternNoScroll, 50.0).unwrap();
        test_client::set_scroll_percent(&board_pat, UIA_ScrollPatternNoScroll, UIA_ScrollPatternNoScroll).unwrap();

        let disabled_pat = scroll_pattern(&context, "disabled");
        assert_eq!(test_client::scroll(&disabled_pat, ScrollAmount_NoAmount, ScrollAmount_LargeIncrement), Err(element_not_enabled()));
        assert_eq!(test_client::set_scroll_percent(&disabled_pat, UIA_ScrollPatternNoScroll, 50.0), Err(element_not_enabled()));

        let list_pat = scroll_pattern(&context, "list");
        assert!(test_client::vertically_scrollable(&list_pat).unwrap());
        assert_eq!(test_client::vertical_view_size(&list_pat).unwrap(), 25.0);

        let recorded = actions.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                ActionRequest {
                    action: Action::ScrollDown,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                },
                ActionRequest {
                    action: Action::ScrollUp,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Item)),
                },
                ActionRequest {
                    action: Action::SetScrollOffset,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: Some(ActionData::SetScrollOffset(Point::new(0.0, 600.0))),
                },
                ActionRequest {
                    action: Action::ScrollRight,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(2),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                },
                ActionRequest {
                    action: Action::SetScrollOffset,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(2),
                    data: Some(ActionData::SetScrollOffset(Point::new(600.0, 0.0))),
                },
                ActionRequest {
                    action: Action::ScrollLeft,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Item)),
                },
                ActionRequest {
                    action: Action::ScrollDown,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                },
                ActionRequest {
                    action: Action::SetScrollOffset,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: Some(ActionData::SetScrollOffset(Point::new(100.0, 100.0))),
                },
                ActionRequest {
                    action: Action::SetScrollOffset,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: Some(ActionData::SetScrollOffset(Point::new(100.0, 200.0))),
                },
            ]
        );

        context.mark_disconnected();
        assert_eq!(test_client::vertical_scroll_percent(&pane_pat), Err(element_not_available()));
        assert_eq!(test_client::scroll(&pane_pat, ScrollAmount_NoAmount, ScrollAmount_LargeIncrement), Err(element_not_available()));
        assert_eq!(test_client::set_scroll_percent(&pane_pat, UIA_ScrollPatternNoScroll, 50.0), Err(element_not_available()));
    }
}

#[test]
fn set_scroll_percent_partial_handler_leaves_noscroll_axis_untouched() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut board = Node::new(Role::ScrollView);
    board.set_author_id("board");
    board.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
    board.set_scroll_x(50.0);
    board.set_scroll_x_min(0.0);
    board.set_scroll_x_max(200.0);
    board.set_scroll_y(100.0);
    board.set_scroll_y_min(0.0);
    board.set_scroll_y_max(400.0);
    board.add_action(Action::ScrollUp);
    board.add_action(Action::ScrollDown);
    board.add_action(Action::ScrollLeft);
    board.add_action(Action::ScrollRight);
    board.add_action(Action::SetScrollOffset);

    let (ctx, actions, partials) =
        make_context_with_partial(vec![(NodeId(0), root), (NodeId(1), board)]);
    let pat = scroll_pattern(&ctx, "board");

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        test_client::set_scroll_percent(&pat, 50.0, UIA_ScrollPatternNoScroll).unwrap();
        test_client::set_scroll_percent(&pat, UIA_ScrollPatternNoScroll, 50.0).unwrap();
        test_client::set_scroll_percent(&pat, 25.0, 75.0).unwrap();
    }

    assert_eq!(
        *partials.lock().unwrap(),
        vec![
            PartialScrollOffset {
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                x: Some(100.0),
                y: None,
            },
            PartialScrollOffset {
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                x: None,
                y: Some(200.0),
            },
        ]
    );
    assert_eq!(
        *actions.lock().unwrap(),
        vec![ActionRequest {
            action: Action::SetScrollOffset,
            target_tree: TreeId::ROOT,
            target_node: NodeId(1),
            data: Some(ActionData::SetScrollOffset(Point::new(50.0, 300.0))),
        }]
    );
}

#[test]
fn two_axis_scroll_dispatches_single_atomic_batch_via_batch_handler() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut board = Node::new(Role::ScrollView);
    board.set_author_id("board");
    board.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
    board.set_scroll_x(50.0);
    board.set_scroll_x_min(0.0);
    board.set_scroll_x_max(200.0);
    board.set_scroll_y(100.0);
    board.set_scroll_y_min(0.0);
    board.set_scroll_y_max(400.0);
    board.add_action(Action::ScrollUp);
    board.add_action(Action::ScrollDown);
    board.add_action(Action::ScrollLeft);
    board.add_action(Action::ScrollRight);

    let (ctx, actions, batches) =
        make_context_with_batch(vec![(NodeId(0), root), (NodeId(1), board)]);
    let pat = scroll_pattern(&ctx, "board");

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        test_client::scroll(&pat, ScrollAmount_SmallDecrement, ScrollAmount_LargeIncrement).unwrap();
        test_client::scroll(&pat, ScrollAmount_NoAmount, ScrollAmount_SmallIncrement).unwrap();
        test_client::scroll(&pat, ScrollAmount_NoAmount, ScrollAmount_NoAmount).unwrap();
    }

    assert_eq!(
        *batches.lock().unwrap(),
        vec![vec![
            ActionRequest {
                action: Action::ScrollLeft,
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                data: Some(ActionData::ScrollUnit(ScrollUnit::Item)),
            },
            ActionRequest {
                action: Action::ScrollDown,
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
            },
        ]]
    );
    assert_eq!(
        *actions.lock().unwrap(),
        vec![ActionRequest {
            action: Action::ScrollDown,
            target_tree: TreeId::ROOT,
            target_node: NodeId(1),
            data: Some(ActionData::ScrollUnit(ScrollUnit::Item)),
        }]
    );
}

#[test]
fn scroll_view_size_avoids_finite_overflow() {
    assert_eq!(scroll_view_size(Some(1e308), 0.0, 1e308), 50.0);
    assert!((scroll_view_size(Some(1e308), -1e308, 1e308) - (100.0 / 3.0)).abs() < 1e-12);
    assert!((scroll_view_size(Some(f64::MAX), -f64::MAX, f64::MAX) - (100.0 / 3.0)).abs() < 1e-12);
    assert_eq!(scroll_view_size(Some(1e308), 0.0, 1.0), 100.0);
    assert_eq!(scroll_view_size(None, 0.0, 100.0), 0.0);
    assert_eq!(scroll_view_size(Some(0.0), 0.0, 100.0), 0.0);
    assert_eq!(scroll_percent(0.0, -1e308, 1e308), 50.0);
    assert_eq!(scroll_percent(0.0, -f64::MAX, f64::MAX), 50.0);
    assert_eq!(offset_for_percent(50.0, -1e308, 1e308), 0.0);
    assert_eq!(offset_for_percent(25.0, -1e308, 1e308), -5e307);

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut huge = Node::new(Role::ScrollView);
    huge.set_author_id("huge");
    huge.set_bounds(Rect::new(0.0, 0.0, 1e308, 1e308));
    huge.set_scroll_y(0.0);
    huge.set_scroll_y_min(0.0);
    huge.set_scroll_y_max(1e308);
    huge.add_action(Action::ScrollDown);
    let (ctx, _) = make_context(vec![(NodeId(0), root), (NodeId(1), huge)]);
    let pat = scroll_pattern(&ctx, "huge");
    // SAFETY: in-process COM provider call in unit test.
    assert_eq!(unsafe { test_client::vertical_view_size(&pat) }.unwrap(), 50.0);
}

#[test]
fn scroll_offset_and_bounds_updates_enqueue_uia_property_changes() {
    let make_tree = |y: f64, y_max: f64, x: Option<(f64, f64)>| {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut pane = Node::new(Role::ScrollView);
        pane.set_author_id("pane");
        pane.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
        pane.set_scroll_y(y);
        pane.set_scroll_y_min(0.0);
        pane.set_scroll_y_max(y_max);
        pane.add_action(Action::ScrollUp);
        pane.add_action(Action::ScrollDown);
        pane.add_action(Action::ScrollLeft);
        pane.add_action(Action::ScrollRight);
        pane.add_action(Action::SetScrollOffset);
        if let Some((x_pos, x_max)) = x {
            pane.set_scroll_x(x_pos);
            pane.set_scroll_x_min(0.0);
            pane.set_scroll_x_max(x_max);
        }
        A11yTree::new(
            TreeUpdate {
                nodes: vec![(NodeId(0), root), (NodeId(1), pane)],
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
                kind: UpdateKind::Full,
            },
            false,
        )
    };

    fn diff_trees(t0: &A11yTree, t1: &A11yTree) -> Vec<QueuedEvent> {
        let (ctx, _) = make_context(vec![(NodeId(0), Node::new(Role::Window))]);
        let element = ctx.get_or_create_platform_node(NodeId(1)).unwrap().into_simple();
        let old_node = t0.node_by_id(NodeId(1)).unwrap();
        let new_node = t1.node_by_id(NodeId(1)).unwrap();
        let mut old_buf = Vec::new();
        let mut new_buf = Vec::new();
        let mut old_wrap = NodeWrapper { node: &old_node, string_buffer: &mut old_buf };
        let mut new_wrap = NodeWrapper { node: &new_node, string_buffer: &mut new_buf };
        let mut queue = Vec::new();
        new_wrap.enqueue_property_changes(&mut queue, &ctx, &element, &mut old_wrap);
        queue
    }

    fn prop(queue: &[QueuedEvent], id: UIA_PROPERTY_ID) -> Option<(&ComVariant, &ComVariant)> {
        queue.iter().find_map(|ev| match ev {
            QueuedEvent::PropertyChanged { property_id, old_value, new_value, .. }
                if *property_id == id =>
            {
                Some((old_value, new_value))
            }
            _ => None,
        })
    }

    let t_vert = make_tree(0.0, 400.0, None);
    let t_dual = make_tree(200.0, 800.0, Some((100.0, 200.0)));
    let queue = diff_trees(&t_vert, &t_dual);

    let (oy, ny) = prop(&queue, UIA_ScrollVerticalScrollPercentPropertyId).unwrap();
    assert_eq!((variant_f64(oy), variant_f64(ny)), (0.0, 25.0));

    let (ox, nx) = prop(&queue, UIA_ScrollHorizontalScrollPercentPropertyId).unwrap();
    assert_eq!((variant_f64(ox), variant_f64(nx)), (UIA_ScrollPatternNoScroll, 50.0));

    let (ov, nv) = prop(&queue, UIA_ScrollVerticalViewSizePropertyId).unwrap();
    assert!((variant_f64(ov) - (200.0 / 600.0 * 100.0)).abs() < 1e-9);
    assert_eq!(variant_f64(nv), 20.0);

    let (ohv, nhv) = prop(&queue, UIA_ScrollHorizontalViewSizePropertyId).unwrap();
    assert_eq!((variant_f64(ohv), variant_f64(nhv)), (100.0, 50.0));

    let (ohs, nhs) = prop(&queue, UIA_ScrollHorizontallyScrollablePropertyId).unwrap();
    assert!(!variant_bool(ohs) && variant_bool(nhs));

    let t_horiz = make_tree(0.0, 0.0, Some((0.0, 200.0)));
    let queue = diff_trees(&t_horiz, &t_dual);

    let (ovs, nvs) = prop(&queue, UIA_ScrollVerticallyScrollablePropertyId).unwrap();
    assert!(!variant_bool(ovs) && variant_bool(nvs));

    let (oy, ny) = prop(&queue, UIA_ScrollVerticalScrollPercentPropertyId).unwrap();
    assert_eq!((variant_f64(oy), variant_f64(ny)), (UIA_ScrollPatternNoScroll, 25.0));

    let (ov, nv) = prop(&queue, UIA_ScrollVerticalViewSizePropertyId).unwrap();
    assert_eq!((variant_f64(ov), variant_f64(nv)), (100.0, 20.0));
}
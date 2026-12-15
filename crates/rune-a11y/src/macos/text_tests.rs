#![allow(unsafe_code, dead_code, unused_imports, clippy::undocumented_unsafe_blocks)]

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{ClassType, DefinedClass, MainThreadMarker, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::{NSArray, NSAttributedString, NSDictionary, NSInteger, NSNumber, NSObject, NSRange, NSString, ns_string};

use crate::{
    A11yTree, Action, ActionData, ActionHandler, ActionRequest, Node, NodeId, Rect, Role,
    ScrollUnit, TextDirection, TextPosition, TextSelection, TreeId, TreeInfo, TreeUpdate,
    UpdateKind,
};

use super::super::super::context::{ActionHandlerWrapper, Context};
use crate::macos::roles::{
    SCROLL_DOWN_BY_PAGE_ACTION, SCROLL_LEFT_BY_PAGE_ACTION, SCROLL_RIGHT_BY_PAGE_ACTION,
    SCROLL_TO_VISIBLE_ACTION, SCROLL_UP_BY_PAGE_ACTION, axis_can_scroll,
};
use super::super::PlatformNode;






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
        // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { MainThreadMarker::new_unchecked() },
    );
    (ctx, actions)
}


fn platform_node(ctx: &Rc<Context>, target: NodeId) -> Retained<PlatformNode> {
    let id = {
        let tree = ctx.tree.borrow();
        tree.node_by_id(target).map(|n| n.id())
            .unwrap_or_else(|| panic!("missing node {target:?}"))
    };
    ctx.get_or_create_platform_node(id)
}

fn allowed(node: &PlatformNode, selector: Sel) -> bool {
    let ok: Bool = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, isAccessibilitySelectorAllowed: selector] };
    ok.as_bool()
}

fn ax_index(node: &PlatformNode) -> NSInteger {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityIndex] }
}

fn ax_disclosure_level(node: &PlatformNode) -> NSInteger {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityDisclosureLevel] }
}

fn ax_disclosed(node: &PlatformNode) -> bool {
    let ok: Bool = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, isAccessibilityDisclosed] };
    ok.as_bool()
}

fn set_ax_disclosed(node: &PlatformNode, disclosed: bool) {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe {
        let () = msg_send![node, setAccessibilityDisclosed: Bool::new(disclosed)];
    }
}

fn ax_expanded(node: &PlatformNode) -> bool {
    let ok: Bool = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, isAccessibilityExpanded] };
    ok.as_bool()
}

fn ax_rows(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityRows] }
}

fn ax_visible_rows(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityVisibleRows] }
}

fn ax_selected_rows(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilitySelectedRows] }
}

fn ax_column_header_ui_elements(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityColumnHeaderUIElements] }
}

fn ax_row_header_ui_elements(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityRowHeaderUIElements] }
}

fn ax_header(node: &PlatformNode) -> Option<Retained<PlatformNode>> {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityHeader] }
}

fn node_id_of(node: &PlatformNode, ctx: &Rc<Context>) -> NodeId {
    let tree = ctx.tree.borrow();
    tree.locate_node(node.ivars().node_id).unwrap().0
}

fn row_ids(rows: &NSArray<PlatformNode>, ctx: &Rc<Context>) -> Vec<NodeId> {
    let tree = ctx.tree.borrow();

    (0..rows.len())
        .map(|i| {
            let r = rows.objectAtIndex(i);
            tree.locate_node(r.ivars().node_id).unwrap().0
        })
        .collect()
}


fn ax_role(node: &PlatformNode) -> String {
    let role: Retained<NSAccessibilityRole> = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityRole] };
    role.to_string()
}

fn ax_subrole(node: &PlatformNode) -> Option<String> {
    let subrole: Option<Retained<NSAccessibilitySubrole>> =
        // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilitySubrole] };
    subrole.map(|s| s.to_string())
}

fn ax_role_description(node: &PlatformNode) -> Option<String> {
    let desc: Option<Retained<NSString>> =
        // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityRoleDescription] };
    desc.map(|s| s.to_string())
}

fn ax_title(node: &PlatformNode) -> Option<String> {
    let title: Option<Retained<NSString>> = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityTitle] };
    title.map(|s| s.to_string())
}

#[test]
fn feed_exposes_group_role_application_group_subrole_and_feed_role_description() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(3), NodeId(4)]);

    let mut feed = Node::new(Role::Feed);
    feed.set_label("Posts");
    feed.set_children(vec![NodeId(2)]);

    let mut article = Node::new(Role::Article);
    article.set_label("Post 0");

    let mut custom_feed = Node::new(Role::Feed);
    custom_feed.set_label("Updates");
    custom_feed.set_role_description("news stream");

    let mut group = Node::new(Role::Group);
    group.set_label("Plain group");

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), feed),
            (NodeId(2), article),
            (NodeId(3), custom_feed),
            (NodeId(4), group),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });

    let feed_node = platform_node(&ctx, NodeId(1));
    assert!(allowed(&feed_node, sel!(accessibilityRole)));
    assert!(allowed(&feed_node, sel!(accessibilitySubrole)));
    assert!(allowed(&feed_node, sel!(accessibilityRoleDescription)));
    assert_eq!(ax_role(&feed_node), // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { NSAccessibilityGroupRole }.to_string());
    assert_eq!(ax_subrole(&feed_node).as_deref(), Some("AXApplicationGroup"));
    assert_eq!(ax_role_description(&feed_node).as_deref(), Some("feed"));
    assert_eq!(ax_title(&feed_node).as_deref(), Some("Posts"));

    let custom_node = platform_node(&ctx, NodeId(3));
    assert_eq!(ax_role(&custom_node), // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { NSAccessibilityGroupRole }.to_string());
    assert_eq!(ax_subrole(&custom_node).as_deref(), Some("AXApplicationGroup"));
    assert_eq!(ax_role_description(&custom_node).as_deref(), Some("news stream"));

    let group_node = platform_node(&ctx, NodeId(4));
    assert_eq!(ax_role(&group_node), // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { NSAccessibilityGroupRole }.to_string());
    assert_eq!(ax_subrole(&group_node).as_deref(), Some("AXApplicationGroup"));
    assert_ne!(ax_role_description(&group_node).as_deref(), Some("feed"));
}

fn ax_action_names(node: &PlatformNode) -> Vec<String> {
    let names: Retained<NSArray<NSString>> =
        // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityActionNames] };
    (0..names.len())
        .map(|i| names.objectAtIndex(i).to_string())
        .collect()
}

fn perform_ax_action(node: &PlatformNode, action: &NSString) {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe {
        let () = msg_send![node, accessibilityPerformAction: action];
    }
}

#[test]
fn scroll_area_exposes_and_performs_ax_scroll_by_page_actions() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![
        NodeId(1),
        NodeId(2),
        NodeId(3),
        NodeId(4),
        NodeId(5),
        NodeId(6),
    ]);

    // Vertical-only scroll viewport.
    let mut pane = Node::new(Role::ScrollView);
    pane.set_scroll_y(0.0);
    pane.set_scroll_y_min(0.0);
    pane.set_scroll_y_max(400.0);
    pane.add_action(Action::ScrollUp);
    pane.add_action(Action::ScrollDown);
    pane.add_action(Action::SetScrollOffset);

    // Horizontal-only scroll viewport (scroll_y range 0..=0 mirrors Rune's scroll_x()).
    let mut strip = Node::new(Role::ScrollView);
    strip.set_scroll_y(0.0);
    strip.set_scroll_y_min(0.0);
    strip.set_scroll_y_max(0.0);
    strip.set_scroll_x(0.0);
    strip.set_scroll_x_min(0.0);
    strip.set_scroll_x_max(600.0);
    strip.add_action(Action::ScrollUp);
    strip.add_action(Action::ScrollDown);
    strip.add_action(Action::ScrollLeft);
    strip.add_action(Action::ScrollRight);
    strip.add_action(Action::SetScrollOffset);

    // Two-axis scroll viewport that also supports ScrollIntoView.
    let mut board = Node::new(Role::ScrollView);
    board.set_scroll_y(20.0);
    board.set_scroll_y_min(0.0);
    board.set_scroll_y_max(400.0);
    board.set_scroll_x(10.0);
    board.set_scroll_x_min(0.0);
    board.set_scroll_x_max(600.0);
    board.add_action(Action::ScrollIntoView);
    board.add_action(Action::ScrollUp);
    board.add_action(Action::ScrollDown);
    board.add_action(Action::ScrollLeft);
    board.add_action(Action::ScrollRight);

    // Unbounded scroll node (scroll action without explicit min/max).
    let mut unbounded = Node::new(Role::ScrollView);
    unbounded.add_action(Action::ScrollDown);

    // Disabled scroll viewport and non-scrollable button.
    let mut disabled = Node::new(Role::ScrollView);
    disabled.set_disabled();
    disabled.set_scroll_y(0.0);
    disabled.set_scroll_y_min(0.0);
    disabled.set_scroll_y_max(400.0);
    disabled.add_action(Action::ScrollDown);

    let button = Node::new(Role::Button);

    let (ctx, actions) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), pane),
            (NodeId(2), strip),
            (NodeId(3), board),
            (NodeId(4), unbounded),
            (NodeId(5), disabled),
            (NodeId(6), button),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });

    let pane_el = platform_node(&ctx, NodeId(1));
    assert_eq!(
        ax_action_names(&pane_el),
        vec![SCROLL_UP_BY_PAGE_ACTION, SCROLL_DOWN_BY_PAGE_ACTION]
    );
    perform_ax_action(&pane_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));
    perform_ax_action(&pane_el, ns_string!(SCROLL_UP_BY_PAGE_ACTION));
    perform_ax_action(&pane_el, ns_string!(SCROLL_LEFT_BY_PAGE_ACTION));
    perform_ax_action(&pane_el, ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION));

    let strip_el = platform_node(&ctx, NodeId(2));
    assert_eq!(
        ax_action_names(&strip_el),
        vec![SCROLL_LEFT_BY_PAGE_ACTION, SCROLL_RIGHT_BY_PAGE_ACTION]
    );
    perform_ax_action(&strip_el, ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION));
    perform_ax_action(&strip_el, ns_string!(SCROLL_LEFT_BY_PAGE_ACTION));
    perform_ax_action(&strip_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

    let board_el = platform_node(&ctx, NodeId(3));
    assert_eq!(
        ax_action_names(&board_el),
        vec![
            SCROLL_TO_VISIBLE_ACTION,
            SCROLL_UP_BY_PAGE_ACTION,
            SCROLL_DOWN_BY_PAGE_ACTION,
            SCROLL_LEFT_BY_PAGE_ACTION,
            SCROLL_RIGHT_BY_PAGE_ACTION,
        ]
    );
    perform_ax_action(&board_el, ns_string!(SCROLL_TO_VISIBLE_ACTION));
    perform_ax_action(&board_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));
    perform_ax_action(&board_el, ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION));

    let unbounded_el = platform_node(&ctx, NodeId(4));
    assert_eq!(ax_action_names(&unbounded_el), vec![SCROLL_DOWN_BY_PAGE_ACTION]);
    perform_ax_action(&unbounded_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

    let disabled_el = platform_node(&ctx, NodeId(5));
    assert!(ax_action_names(&disabled_el).is_empty());
    perform_ax_action(&disabled_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

    let button_el = platform_node(&ctx, NodeId(6));
    assert!(ax_action_names(&button_el).is_empty());
    perform_ax_action(&button_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

    let page = Some(ActionData::ScrollUnit(ScrollUnit::Page));
    assert_eq!(
        *actions.borrow(),
        vec![
            ActionRequest {
                action: Action::ScrollDown,
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                data: page.clone(),
            },
            ActionRequest {
                action: Action::ScrollUp,
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                data: page.clone(),
            },
            ActionRequest {
                action: Action::ScrollRight,
                target_tree: TreeId::ROOT,
                target_node: NodeId(2),
                data: page.clone(),
            },
            ActionRequest {
                action: Action::ScrollLeft,
                target_tree: TreeId::ROOT,
                target_node: NodeId(2),
                data: page.clone(),
            },
            ActionRequest {
                action: Action::ScrollIntoView,
                target_tree: TreeId::ROOT,
                target_node: NodeId(3),
                data: None,
            },
            ActionRequest {
                action: Action::ScrollDown,
                target_tree: TreeId::ROOT,
                target_node: NodeId(3),
                data: page.clone(),
            },
            ActionRequest {
                action: Action::ScrollRight,
                target_tree: TreeId::ROOT,
                target_node: NodeId(3),
                data: page.clone(),
            },
            ActionRequest {
                action: Action::ScrollDown,
                target_tree: TreeId::ROOT,
                target_node: NodeId(4),
                data: page,
            },
        ]
    );
}

#[test]
fn scroll_page_actions_reject_single_non_finite_bound() {
    assert!(!axis_can_scroll(Some(f64::NAN), None));
    assert!(!axis_can_scroll(None, Some(f64::NAN)));
    assert!(!axis_can_scroll(Some(f64::INFINITY), None));
    assert!(!axis_can_scroll(None, Some(f64::NEG_INFINITY)));
    assert!(!axis_can_scroll(Some(0.0), Some(f64::NAN)));
    assert!(!axis_can_scroll(Some(f64::NAN), Some(100.0)));
    assert!(!axis_can_scroll(Some(0.0), Some(0.0)));
    assert!(!axis_can_scroll(Some(5.0), Some(4.0)));
    assert!(axis_can_scroll(Some(0.0), None));
    assert!(axis_can_scroll(None, Some(100.0)));
    assert!(axis_can_scroll(None, None));
    assert!(axis_can_scroll(Some(0.0), Some(100.0)));

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);

    // Only scroll_y_min supplied as NaN (no max): must not expose or perform scroll actions.
    let mut nan_y_min = Node::new(Role::ScrollView);
    nan_y_min.set_scroll_y_min(f64::NAN);
    nan_y_min.add_action(Action::ScrollUp);
    nan_y_min.add_action(Action::ScrollDown);

    // Only scroll_x_max supplied as +inf (no min): must not expose or perform scroll actions.
    let mut inf_x_max = Node::new(Role::ScrollView);
    inf_x_max.set_scroll_x_max(f64::INFINITY);
    inf_x_max.add_action(Action::ScrollLeft);
    inf_x_max.add_action(Action::ScrollRight);

    // Single finite bound remains scrollable.
    let mut finite_min_only = Node::new(Role::ScrollView);
    finite_min_only.set_scroll_y_min(0.0);
    finite_min_only.add_action(Action::ScrollDown);

    let (ctx, actions) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), nan_y_min),
            (NodeId(2), inf_x_max),
            (NodeId(3), finite_min_only),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });

    let nan_el = platform_node(&ctx, NodeId(1));
    assert!(ax_action_names(&nan_el).is_empty());
    perform_ax_action(&nan_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

    let inf_el = platform_node(&ctx, NodeId(2));
    assert!(ax_action_names(&inf_el).is_empty());
    perform_ax_action(&inf_el, ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION));

    let ok_el = platform_node(&ctx, NodeId(3));
    assert_eq!(ax_action_names(&ok_el), vec![SCROLL_DOWN_BY_PAGE_ACTION]);
    perform_ax_action(&ok_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

    assert_eq!(
        *actions.borrow(),
        vec![ActionRequest {
            action: Action::ScrollDown,
            target_tree: TreeId::ROOT,
            target_node: NodeId(3),
            data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
        }]
    );
}

fn ax_attributed_string_for_range(
    node: &PlatformNode,
    range: NSRange,
) -> Option<Retained<NSAttributedString>> {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityAttributedStringForRange: range] }
}

fn ax_style_range_for_index(node: &PlatformNode, index: NSInteger) -> NSRange {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityStyleRangeForIndex: index] }
}

fn ax_range_for_line(node: &PlatformNode, line: NSInteger) -> NSRange {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityRangeForLine: line] }
}

fn ax_line_for_index(node: &PlatformNode, index: NSInteger) -> NSInteger {
    // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityLineForIndex: index] }
}

fn attr_bool_at(
    attr_str: &NSAttributedString,
    key: &NSString,
    index: usize,
) -> (Option<bool>, NSRange) {
    let mut eff = NSRange::new(0, 0);
    let val: Option<Retained<AnyObject>> = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe {
        msg_send![
            attr_str,
            attribute: key,
            atIndex: index,
            effectiveRange: &mut eff as *mut NSRange
        ]
    };
    let flag = val.map(|obj| {
        let is_number: Bool = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![&*obj, isKindOfClass: NSNumber::class()] };
        assert!(is_number.as_bool(), "expected NSNumber attribute");
        let number = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { &*(&*obj as *const AnyObject).cast::<NSNumber>() };
        number.as_bool()
    });
    (flag, eff)
}

#[test]
fn long_and_elided_fields_expose_spelling_attributes_and_preserve_visual_lines() {
    use crate::TextPosition;

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(20)]);

    // Windowed long field whose first visual line is split around misspelled "wrnog".
    let long_val = "Hello wrnog world\nnext line";
    let mut long_field = Node::new(Role::MultilineTextInput);
    long_field.set_value(long_val);
    long_field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(1), character_index: 6 },
        focus: TextPosition { node: NodeId(1), character_index: 11 },
    });
    long_field.set_children(vec![NodeId(2)]);

    let mut long_box = Node::new(Role::GenericContainer);
    long_box.set_class_name("\x1frune-lines");
    long_box.set_author_id("1234:0");
    long_box.set_children(vec![NodeId(3), NodeId(4), NodeId(5), NodeId(6)]);

    let mut seg0 = Node::new(Role::GenericContainer);
    seg0.set_class_name("\x1frune-line");
    seg0.set_author_id("0:6");
    seg0.set_next_on_line(NodeId(4));

    let mut seg1 = Node::new(Role::GenericContainer);
    seg1.set_class_name("\x1frune-line");
    seg1.set_author_id("6:11");
    seg1.set_previous_on_line(NodeId(3));
    seg1.set_next_on_line(NodeId(5));
    seg1.set_is_spelling_error();

    let mut seg2 = Node::new(Role::GenericContainer);
    seg2.set_class_name("\x1frune-line");
    seg2.set_author_id("11:18");
    seg2.set_previous_on_line(NodeId(4));

    let mut seg3 = Node::new(Role::GenericContainer);
    seg3.set_class_name("\x1frune-line");
    seg3.set_author_id("18:27");

    // Elided field: visible "wrnog" is marked; hidden "anotherr" past ellipsis stays clean.
    let elided_val = "wrnog visible extra filler before anotherr hidden";
    let mut elided_field = Node::new(Role::TextInput);
    elided_field.set_value(elided_val);
    elided_field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(20), character_index: 0 },
        focus: TextPosition { node: NodeId(20), character_index: 0 },
    });
    elided_field.set_children(vec![NodeId(21)]);

    let mut elided_box = Node::new(Role::GenericContainer);
    elided_box.set_class_name("\x1frune-lines");
    elided_box.set_author_id("5678:0");
    elided_box.set_children(vec![NodeId(22), NodeId(23)]);

    let mut eseg0 = Node::new(Role::GenericContainer);
    eseg0.set_class_name("\x1frune-line");
    eseg0.set_author_id("0:5");
    eseg0.set_next_on_line(NodeId(23));
    eseg0.set_is_spelling_error();

    let mut eseg1 = Node::new(Role::GenericContainer);
    eseg1.set_class_name("\x1frune-line");
    eseg1.set_author_id("5:49");
    eseg1.set_previous_on_line(NodeId(22));

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), long_field),
            (NodeId(2), long_box),
            (NodeId(3), seg0),
            (NodeId(4), seg1),
            (NodeId(5), seg2),
            (NodeId(6), seg3),
            (NodeId(20), elided_field),
            (NodeId(21), elided_box),
            (NodeId(22), eseg0),
            (NodeId(23), eseg1),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });

    let marked_key = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { NSAccessibilityMarkedMisspelledTextAttribute };
    let misspelled_key = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { NSAccessibilityMisspelledTextAttribute };

    let lf = platform_node(&ctx, NodeId(1));
    let attr = ax_attributed_string_for_range(&lf, NSRange::new(0, 18))
        .expect("long-field attributed string");
    let plain: Retained<NSString> = // SAFETY: macOS test calling AppKit/objc2 selector on test-thread PlatformNode.
    unsafe { msg_send![&*attr, string] };
    assert_eq!(plain.to_string(), "Hello wrnog world\n");

    let (m0, r0) = attr_bool_at(&attr, marked_key, 0);
    assert_eq!((m0, r0.location, r0.length), (None, 0, 6));
    let (m1, r1) = attr_bool_at(&attr, marked_key, 6);
    assert_eq!((m1, r1.location, r1.length), (Some(true), 6, 5));
    let (s1, sr1) = attr_bool_at(&attr, misspelled_key, 6);
    assert_eq!((s1, sr1.location, sr1.length), (Some(true), 6, 5));
    let (m2, r2) = attr_bool_at(&attr, marked_key, 11);
    assert_eq!((m2, r2.location, r2.length), (None, 11, 7));

    let style_clean = ax_style_range_for_index(&lf, 2);
    assert_eq!((style_clean.location, style_clean.length), (0, 6));
    let style_err = ax_style_range_for_index(&lf, 7);
    assert_eq!((style_err.location, style_err.length), (6, 5));
    let style_tail = ax_style_range_for_index(&lf, 14);
    assert_eq!((style_tail.location, style_tail.length), (11, 16));

    // Visual-line queries stay unified across spelling-split segments.
    let line0 = ax_range_for_line(&lf, 0);
    assert_eq!((line0.location, line0.length), (0, 18));
    let line1 = ax_range_for_line(&lf, 1);
    assert_eq!((line1.location, line1.length), (18, 9));
    assert_eq!(ax_line_for_index(&lf, 14), 0);
    assert_eq!(ax_line_for_index(&lf, 20), 1);

    let ef = platform_node(&ctx, NodeId(20));
    let eattr = ax_attributed_string_for_range(&ef, NSRange::new(0, elided_val.len()))
        .expect("elided-field attributed string");
    let (em0, er0) = attr_bool_at(&eattr, marked_key, 0);
    assert_eq!((em0, er0.location, er0.length), (Some(true), 0, 5));
    let (es0, _) = attr_bool_at(&eattr, misspelled_key, 0);
    assert_eq!(es0, Some(true));
    let (em1, er1) = attr_bool_at(&eattr, marked_key, 34);
    assert_eq!((em1, er1.location, er1.length), (None, 5, 44));
}
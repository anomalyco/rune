#![allow(unsafe_code, dead_code, unused_imports, clippy::undocumented_unsafe_blocks)]

use std::cell::RefCell;
use std::rc::Rc;

use std::ptr;

use rune_objc::app_kit::{
    NSAccessibilityGroupRole, NSAccessibilityMarkedMisspelledTextAttribute,
    NSAccessibilityMisspelledTextAttribute,
};
use rune_objc::foundation::{NSArray, NSAttributedString, NSInteger, NSNumber, NSRange};
use rune_objc::{
    AnyObject, BOOL, NSString, Retained, Sel, Weak, class, from_objc_bool, msg_send, objc_bool, sel,
};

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
use crate::macos::ns_string;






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

fn ax_role(node: &PlatformNode) -> String {
    // SAFETY: macOS test invoking `accessibilityRole` returning a non-null `NSString *`.
    let role: *const AnyObject = unsafe { msg_send![node, accessibilityRole] };
    assert!(!role.is_null(), "accessibilityRole returned nil");
    // SAFETY: `role` was checked non-null and is a valid `NSString *`.
    unsafe { NSString::read_ptr(role) }
}

fn ax_subrole(node: &PlatformNode) -> Option<String> {
    // SAFETY: macOS test invoking `accessibilitySubrole` returning `NSString *` or nil.
    let subrole: *const AnyObject = unsafe { msg_send![node, accessibilitySubrole] };
    (!subrole.is_null()).then(|| {
        // SAFETY: `subrole` is checked non-null and is a valid `NSString *`.
        unsafe { NSString::read_ptr(subrole) }
    })
}

fn ax_role_description(node: &PlatformNode) -> Option<String> {
    // SAFETY: macOS test invoking `accessibilityRoleDescription` returning `NSString *` or nil.
    let desc: *const AnyObject = unsafe { msg_send![node, accessibilityRoleDescription] };
    (!desc.is_null()).then(|| {
        // SAFETY: `desc` is checked non-null and is a valid `NSString *`.
        unsafe { NSString::read_ptr(desc) }
    })
}

fn ax_title(node: &PlatformNode) -> Option<String> {
    // SAFETY: macOS test invoking `accessibilityTitle` returning `NSString *` or nil.
    let title: *const AnyObject = unsafe { msg_send![node, accessibilityTitle] };
    (!title.is_null()).then(|| {
        // SAFETY: `title` is checked non-null and is a valid `NSString *`.
        unsafe { NSString::read_ptr(title) }
    })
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
    // SAFETY: `NSAccessibilityGroupRole` is a non-null immutable AppKit `NSString *` static.
    assert_eq!(ax_role(&feed_node), unsafe { NSString::read_ptr(NSAccessibilityGroupRole) });
    assert_eq!(ax_subrole(&feed_node).as_deref(), Some("AXApplicationGroup"));
    assert_eq!(ax_role_description(&feed_node).as_deref(), Some("feed"));
    assert_eq!(ax_title(&feed_node).as_deref(), Some("Posts"));

    let custom_node = platform_node(&ctx, NodeId(3));
    // SAFETY: `NSAccessibilityGroupRole` is a non-null immutable AppKit `NSString *` static.
    assert_eq!(ax_role(&custom_node), unsafe { NSString::read_ptr(NSAccessibilityGroupRole) });
    assert_eq!(ax_subrole(&custom_node).as_deref(), Some("AXApplicationGroup"));
    assert_eq!(ax_role_description(&custom_node).as_deref(), Some("news stream"));

    let group_node = platform_node(&ctx, NodeId(4));
    // SAFETY: `NSAccessibilityGroupRole` is a non-null immutable AppKit `NSString *` static.
    assert_eq!(ax_role(&group_node), unsafe { NSString::read_ptr(NSAccessibilityGroupRole) });
    assert_eq!(ax_subrole(&group_node).as_deref(), Some("AXApplicationGroup"));
    assert_ne!(ax_role_description(&group_node).as_deref(), Some("feed"));

    let no_fallback = || unreachable!("fallback must not run");
    let feed_desc = feed_node.resolve_role_description(no_fallback).map(|s| s.to_string());
    assert_eq!(feed_desc.as_deref(), Some("feed"));
    let custom_desc = custom_node.resolve_role_description(no_fallback).map(|s| s.to_string());
    assert_eq!(custom_desc.as_deref(), Some("news stream"));
    let mut tree_unlocked = false;
    let fallback_desc = group_node.resolve_role_description(|| {
        tree_unlocked = ctx.tree.try_write().is_some();
        Some(NSString::from_str("fallback"))
    });
    assert!(tree_unlocked, "role_description fallback must run outside the tree read lock");
    assert_eq!(fallback_desc.map(|s| s.to_string()).as_deref(), Some("fallback"));
    drop(ctx);
    assert!(group_node.resolve_role_description(no_fallback).is_none());
}

fn ax_action_names(node: &PlatformNode) -> Vec<String> {
    // SAFETY: macOS test invoking `accessibilityActionNames` returning `+0` `NSArray *`.
    let raw: *mut NSArray = unsafe { msg_send![node, accessibilityActionNames] };
    // SAFETY: `raw` is null or a valid `+0` `NSArray *` returned above.
    let names = unsafe { Retained::retain_raw(raw) }.expect("accessibilityActionNames returned nil");
    (0..names.count())
        .map(|i| {
            let item = names.object_at_index(i).expect("action index in bounds");
            // SAFETY: Every element returned by `accessibilityActionNames` is a live `NSString`.
            unsafe { NSString::read_ptr(item.as_ptr()) }
        })
        .collect()
}

fn perform_ax_action(node: &PlatformNode, action: *const AnyObject) {
    // SAFETY: macOS test invoking `accessibilityPerformAction:` on test-thread PlatformNode.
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
    // SAFETY: macOS test invoking `accessibilityAttributedStringForRange:` returning `+0` or nil.
    let raw: *mut NSAttributedString =
        unsafe { msg_send![node, accessibilityAttributedStringForRange: range] };
    // SAFETY: `raw` is null or a valid `+0` `NSAttributedString *` returned above.
    unsafe { Retained::retain_raw(raw) }
}

fn ax_style_range_for_index(node: &PlatformNode, index: NSInteger) -> NSRange {
    // SAFETY: macOS test invoking `accessibilityStyleRangeForIndex:` on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityStyleRangeForIndex: index] }
}

fn ax_range_for_line(node: &PlatformNode, line: NSInteger) -> NSRange {
    // SAFETY: macOS test invoking `accessibilityRangeForLine:` on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityRangeForLine: line] }
}

fn ax_line_for_index(node: &PlatformNode, index: NSInteger) -> NSInteger {
    // SAFETY: macOS test invoking `accessibilityLineForIndex:` on test-thread PlatformNode.
    unsafe { msg_send![node, accessibilityLineForIndex: index] }
}

fn attr_bool_at(
    attr_str: &NSAttributedString,
    key: *const AnyObject,
    index: usize,
) -> (Option<bool>, NSRange) {
    let mut eff = NSRange::new(0, 0);
    // SAFETY: `attr_str` is a valid `NSAttributedString`; `key` is a valid `NSString *`.
    let raw: *mut AnyObject = unsafe {
        msg_send![
            attr_str,
            attribute: key,
            atIndex: index,
            effectiveRange: &raw mut eff
        ]
    };
    // SAFETY: `raw` is null or a valid `+0` Objective-C attribute value returned above.
    let val = unsafe { Retained::retain_raw(raw) };
    let flag = val.map(|obj| {
        // SAFETY: `obj` is a live Objective-C object responding to `isKindOfClass:`.
        let is_number: BOOL =
            unsafe { msg_send![&obj, isKindOfClass: ptr::from_ref(class!(NSNumber))] };
        assert!(from_objc_bool(is_number), "expected NSNumber attribute");
        // SAFETY: Verified `NSNumber` via `isKindOfClass:` above.
        let number = unsafe { &*obj.as_ptr().cast::<NSNumber>() };
        number.bool_value()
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

    // SAFETY: `NSAccessibilityMarkedMisspelledTextAttribute` is an immutable AppKit string static.
    let marked_key = unsafe { NSAccessibilityMarkedMisspelledTextAttribute };
    // SAFETY: `NSAccessibilityMisspelledTextAttribute` is an immutable AppKit string static.
    let misspelled_key = unsafe { NSAccessibilityMisspelledTextAttribute };

    let lf = platform_node(&ctx, NodeId(1));
    let attr = ax_attributed_string_for_range(&lf, NSRange::new(0, 18))
        .expect("long-field attributed string");
    assert_eq!(attr.string().to_string(), "Hello wrnog world\n");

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

#[test]
fn overflowing_ns_range_returns_none_and_dispatches_zero_actions() {
    use rune_objc::NSRect;

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);

    let mut field = Node::new(Role::TextInput);
    field.set_children(vec![NodeId(2)]);
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(2), character_index: 0 },
        focus: TextPosition { node: NodeId(2), character_index: 0 },
    });

    let mut run = Node::new(Role::TextRun);
    run.set_value("Hello world");
    run.set_character_lengths(vec![1; "Hello world".len()]);

    let (ctx, actions) = make_context(TreeUpdate {
        nodes: vec![(NodeId(0), root), (NodeId(1), field), (NodeId(2), run)],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });
    let el = platform_node(&ctx, NodeId(1));

    for range in [
        NSRange::new(5, usize::MAX - 2),
        NSRange::new(5, usize::MAX - 4),
        NSRange::new(usize::MAX, 1),
    ] {
        {
            let tree = ctx.read_tree();
            let node = tree.node_by_id(NodeId(1)).unwrap();
            assert!(super::from_ns_range(&node, range).is_none());
        }
        let raw: *mut AnyObject =
            unsafe { msg_send![&*el, accessibilityStringForRange: range] };
        assert!(raw.is_null());
        assert!(ax_attributed_string_for_range(&el, range).is_none());
        let rect: NSRect = unsafe { msg_send![&*el, accessibilityFrameForRange: range] };
        assert_eq!(rect, NSRect::default());
        unsafe {
            let () = msg_send![&*el, setAccessibilitySelectedTextRange: range];
        }
        assert!(actions.borrow().is_empty());
    }

    let ok_raw: *mut AnyObject =
        unsafe { msg_send![&*el, accessibilityStringForRange: NSRange::new(0, 5)] };
    let ok_s = (!ok_raw.is_null()).then(|| unsafe { NSString::read_ptr(ok_raw.cast_const()) });
    assert_eq!(ok_s.as_deref(), Some("Hello"));
    unsafe {
        let () = msg_send![&*el, setAccessibilitySelectedTextRange: NSRange::new(0, 5)];
    }
    assert_eq!(actions.borrow().len(), 1);
}

#[test]
fn set_selected_text_range_reentrant_action_handler_avoids_borrow_mut_error() {
    super::super::super::adapter::tests::on_main();
}

fn set_selected_text_range_reentrant_action_handler_on_main() {
    use std::cell::Cell;
    use super::super::super::adapter::Adapter;

    struct ReentrantTextActions {
        adapter: Rc<RefCell<Option<Adapter>>>,
        actions: Rc<RefCell<Vec<ActionRequest>>>,
        reentered: Rc<Cell<usize>>,
    }
    impl ActionHandler for ReentrantTextActions {
        fn do_action(&mut self, request: ActionRequest) {
            self.actions.borrow_mut().push(request);
            let mut slot = self.adapter.borrow_mut();
            let adapter = slot.as_mut().expect("adapter installed");
            let n = self.reentered.get();
            let mut root = Node::new(Role::Window);
            root.set_children(vec![NodeId(1), NodeId(10)]);
            root.set_label(format!("text-tick-{n}"));
            let ev_u = adapter.update_if_active(|| TreeUpdate {
                nodes: vec![(NodeId(0), root)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Incremental,
            });
            assert!(ev_u.is_some());
            drop(ev_u);
            let ev_f = adapter.update_view_focus_state(n % 2 == 0);
            assert!(ev_f.is_some());
            drop(ev_f);
            self.reentered.set(n + 1);
        }
    }

    let adapter_slot = Rc::new(RefCell::new(None));
    let actions = Rc::new(RefCell::new(Vec::new()));
    let reentered = Rc::new(Cell::new(0usize));
    let mut adapter = Adapter::new_for_test(
        true,
        ReentrantTextActions {
            adapter: Rc::clone(&adapter_slot),
            actions: Rc::clone(&actions),
            reentered: Rc::clone(&reentered),
        },
    );
    assert!(adapter.activate_placeholder());

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(10)]);

    let mut run_field = Node::new(Role::TextInput);
    run_field.set_children(vec![NodeId(2)]);
    run_field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(2), character_index: 0 },
        focus: TextPosition { node: NodeId(2), character_index: 0 },
    });
    let mut run = Node::new(Role::TextRun);
    run.set_value("Hello world");
    run.set_character_lengths(vec![1; "Hello world".len()]);

    let mut long_field = Node::new(Role::MultilineTextInput);
    long_field.set_value("Hello world");
    long_field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(10), character_index: 0 },
        focus: TextPosition { node: NodeId(10), character_index: 0 },
    });
    long_field.set_children(vec![NodeId(11)]);
    let mut long_box = Node::new(Role::GenericContainer);
    long_box.set_class_name("\x1frune-lines");
    long_box.set_author_id("99:0");
    long_box.set_children(vec![NodeId(12)]);
    let mut seg = Node::new(Role::GenericContainer);
    seg.set_class_name("\x1frune-line");
    seg.set_author_id("0:11");

    let init_ev = adapter.update_if_active(|| TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), run_field),
            (NodeId(2), run),
            (NodeId(10), long_field),
            (NodeId(11), long_box),
            (NodeId(12), seg),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });
    assert!(init_ev.is_some());
    drop(init_ev);

    let ctx = adapter.context_for_test().expect("active context");
    *adapter_slot.borrow_mut() = Some(adapter);

    let run_el = platform_node(&ctx, NodeId(1));
    let long_el = platform_node(&ctx, NodeId(10));
    unsafe {
        let () = msg_send![&*run_el, setAccessibilitySelectedTextRange: NSRange::new(1, 4)];
        let () = msg_send![&*long_el, setAccessibilitySelectedTextRange: NSRange::new(1, 4)];
    }

    *adapter_slot.borrow_mut() = None;
    assert_eq!(reentered.get(), 2);
    assert_eq!(
        *actions.borrow(),
        vec![
            ActionRequest {
                action: Action::SetTextSelection,
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                data: Some(ActionData::SetTextSelection(TextSelection {
                    anchor: TextPosition { node: NodeId(2), character_index: 1 },
                    focus: TextPosition { node: NodeId(2), character_index: 5 },
                })),
            },
            ActionRequest {
                action: Action::SetTextSelection,
                target_tree: TreeId::ROOT,
                target_node: NodeId(10),
                data: Some(ActionData::SetTextSelection(TextSelection {
                    anchor: TextPosition { node: NodeId(10), character_index: 1 },
                    focus: TextPosition { node: NodeId(10), character_index: 5 },
                })),
            },
        ]
    );
}

fn ax_attribute_value(node: &PlatformNode, attr: *const AnyObject) -> Option<String> {
    let raw: *mut AnyObject = unsafe { msg_send![node, accessibilityAttributeValue: attr] };
    (!raw.is_null()).then(|| unsafe { NSString::read_ptr(raw.cast_const()) })
}

fn attr_str_at(
    attr_str: &NSAttributedString,
    key: *const AnyObject,
    index: usize,
) -> (Option<String>, NSRange) {
    let mut eff = NSRange::new(0, 0);
    let raw: *mut AnyObject = unsafe {
        msg_send![attr_str, attribute: key, atIndex: index, effectiveRange: &raw mut eff]
    };
    let val = unsafe { Retained::retain_raw(raw) }.map(|obj| {
        let is_str: BOOL =
            unsafe { msg_send![&obj, isKindOfClass: ptr::from_ref(class!(NSString))] };
        assert!(from_objc_bool(is_str), "expected NSString attribute");
        unsafe { NSString::read_ptr(obj.as_ptr().cast_const()) }
    });
    (val, eff)
}

fn ascii_run(val: &str, lang: Option<&str>, misspelled: bool) -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_value(val);
    run.set_character_lengths(vec![1; val.len()]);
    if let Some(tag) = lang { run.set_language(tag); }
    if misspelled { run.set_is_spelling_error(); }
    run
}

fn style_span(node: &PlatformNode, index: NSInteger) -> (usize, usize) {
    let r = ax_style_range_for_index(node, index);
    (r.location, r.length)
}

#[test]
fn ax_language_selector_inheritance_and_empty_reset() {
    use crate::{AriaCurrent, tree::NoopChangeHandler};

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
    let plain = Node::new(Role::Label);
    let mut aria = Node::new(Role::Label);
    aria.set_aria_current(AriaCurrent::Page);
    let mut group = Node::new(Role::Group);
    group.set_language("fr");
    group.set_children(vec![NodeId(4), NodeId(5)]);
    let child = Node::new(Role::Label);
    let mut reset = Node::new(Role::Group);
    reset.set_language("");
    reset.set_children(vec![NodeId(6), NodeId(7)]);
    let reset_child = Node::new(Role::Label);
    let mut override_child = Node::new(Role::Label);
    override_child.set_language("de");

    let nodes = vec![
        (NodeId(0), root), (NodeId(1), plain), (NodeId(2), aria), (NodeId(3), group),
        (NodeId(4), child), (NodeId(5), reset), (NodeId(6), reset_child), (NodeId(7), override_child),
    ];
    let (ctx, _) = make_context(TreeUpdate {
        nodes, tree: Some(TreeInfo::new(NodeId(0))), tree_id: TreeId::ROOT,
        focus: NodeId(0), kind: UpdateKind::Full,
    });
    let (lang_key, attr_sel) = (ns_string!("AXLanguage"), sel!(accessibilityAttributeValue:));
    let [p, a, g, c, r, rc, oc] = [1, 2, 3, 4, 5, 6, 7].map(|id| platform_node(&ctx, NodeId(id)));
    assert!(!allowed(&p, attr_sel) && ax_attribute_value(&p, lang_key).is_none());
    assert!(allowed(&a, attr_sel) && ax_attribute_value(&a, lang_key).is_none());
    assert_eq!(ax_attribute_value(&a, ns_string!("AXARIACurrent")).as_deref(), Some("page"));
    assert!(allowed(&g, attr_sel) && ax_attribute_value(&g, lang_key).as_deref() == Some("fr"));
    assert!(allowed(&c, attr_sel) && ax_attribute_value(&c, lang_key).as_deref() == Some("fr"));
    assert!(!allowed(&r, attr_sel) && ax_attribute_value(&r, lang_key).is_none());
    assert!(!allowed(&rc, attr_sel) && ax_attribute_value(&rc, lang_key).is_none());
    assert!(allowed(&oc, attr_sel) && ax_attribute_value(&oc, lang_key).as_deref() == Some("de"));

    let mut plain_ja = Node::new(Role::Label);
    plain_ja.set_language("ja");
    let mut child_reset = Node::new(Role::Label);
    child_reset.set_language("");
    ctx.write_tree().apply_update(TreeUpdate {
        nodes: vec![(NodeId(1), plain_ja), (NodeId(4), child_reset)],
        tree: None, tree_id: TreeId::ROOT, focus: NodeId(0), kind: UpdateKind::Incremental,
    }, &mut NoopChangeHandler);
    assert!(allowed(&p, attr_sel) && ax_attribute_value(&p, lang_key).as_deref() == Some("ja"));
    assert!(!allowed(&c, attr_sel) && ax_attribute_value(&c, lang_key).is_none());
}

#[test]
fn attributed_string_and_style_range_expose_ax_language_and_split_runs() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(20)]);
    let sel_at = |node| TextSelection {
        anchor: TextPosition { node, character_index: 0 },
        focus: TextPosition { node, character_index: 0 },
    };

    let mut field = Node::new(Role::TextInput);
    field.set_language("en");
    field.set_value("Hi monde! ok");
    field.set_children(vec![NodeId(10), NodeId(11), NodeId(12), NodeId(13)]);
    field.set_text_selection(sel_at(NodeId(10)));
    let (mut r0, mut r1) = (ascii_run("Hi ", None, false), ascii_run("monde", Some("fr"), false));
    let (mut r2, mut r3) = (ascii_run("! ", Some("fr"), true), ascii_run("ok", Some(""), false));
    r0.set_next_on_line(NodeId(11));
    r1.set_previous_on_line(NodeId(10));
    r1.set_next_on_line(NodeId(12));
    r2.set_previous_on_line(NodeId(11));
    r2.set_next_on_line(NodeId(13));
    r3.set_previous_on_line(NodeId(12));

    let mut lf = Node::new(Role::MultilineTextInput);
    lf.set_language("en");
    lf.set_value("Hi monde ok");
    lf.set_text_selection(sel_at(NodeId(20)));
    lf.set_children(vec![NodeId(21)]);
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
    seg1.set_language("fr");

    let nodes = vec![
        (NodeId(0), root), (NodeId(1), field), (NodeId(10), r0), (NodeId(11), r1),
        (NodeId(12), r2), (NodeId(13), r3), (NodeId(20), lf), (NodeId(21), lbox),
        (NodeId(22), seg0), (NodeId(23), seg1),
    ];
    let (ctx, _) = make_context(TreeUpdate {
        nodes, tree: Some(TreeInfo::new(NodeId(0))), tree_id: TreeId::ROOT,
        focus: NodeId(1), kind: UpdateKind::Full,
    });
    let lang_key = ns_string!("AXLanguage");
    let marked_key = unsafe { NSAccessibilityMarkedMisspelledTextAttribute };
    let misspelled_key = unsafe { NSAccessibilityMisspelledTextAttribute };

    let el = platform_node(&ctx, NodeId(1));
    let attr = ax_attributed_string_for_range(&el, NSRange::new(0, 12)).expect("attributed text");
    assert_eq!(attr.string().to_string(), "Hi monde! ok");
    let (l0, e0) = attr_str_at(&attr, lang_key, 0);
    assert_eq!((l0.as_deref(), e0.location, e0.length), (Some("en"), 0, 3));
    assert_eq!(attr_str_at(&attr, lang_key, 3).0.as_deref(), Some("fr"));
    assert_eq!(attr_str_at(&attr, lang_key, 8).0.as_deref(), Some("fr"));
    let (m2, mr2) = attr_bool_at(&attr, marked_key, 8);
    assert_eq!((m2, mr2.location, mr2.length), (Some(true), 8, 2));
    assert_eq!(attr_bool_at(&attr, misspelled_key, 8).0, Some(true));
    let (l3, e3) = attr_str_at(&attr, lang_key, 10);
    assert_eq!((l3, e3.location, e3.length), (None, 10, 2));
    assert_eq!((style_span(&el, 1), style_span(&el, 4)), ((0, 3), (3, 5)));
    assert_eq!((style_span(&el, 8), style_span(&el, 10)), ((8, 2), (10, 2)));

    let long_el = platform_node(&ctx, NodeId(20));
    let lattr = ax_attributed_string_for_range(&long_el, NSRange::new(0, 11)).expect("long text");
    assert_eq!(attr_str_at(&lattr, lang_key, 0).0.as_deref(), Some("en"));
    assert_eq!(attr_str_at(&lattr, lang_key, 3).0.as_deref(), Some("fr"));
    assert_eq!(attr_str_at(&lattr, lang_key, 8).0.as_deref(), Some("en"));
    assert_eq!((style_span(&long_el, 1), style_span(&long_el, 4), style_span(&long_el, 9)), ((0, 3), (3, 5), (8, 3)));
}

super::super::super::adapter::tests::register_main_thread_tests! {
    set_selected_text_range_reentrant_action_handler_avoids_borrow_mut_error => set_selected_text_range_reentrant_action_handler_on_main,
}
